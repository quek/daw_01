//! handler::midi — MIDI 入力 / learn / binding / step & realtime 録音
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use common::model::MidiBindInput;

use crate::handler::transport::PlayOutcome;
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::note_ops::NoteKey;
use common::protocol::{AudioCommand};

/// 触った param を MIDI で動かす的 (`BindingTarget`)。bind 先の型が無い住所は `None`。
///
/// **`_` で受けない** — 住所が増えたとき、Learn できるかをここで決め忘れない (r.md #129 §7.9:
/// 旧実装は `_ => {}` に内蔵 device と Tempo が落ち、黙って armed track の Volume に bind していた)。
fn learnable_binding(
    track_id: u32,
    target: &common::model::AutomationTarget,
) -> Option<common::model::BindingTarget> {
    use common::model::{AutomationTarget as T, BindingTarget as B, TrackBuiltinParam as P};
    match *target {
        T::PluginParam { device_id, param_id, .. } => {
            Some(B::PluginParam { device_id, param_id, legacy_device_index: None, legacy_track: None })
        }
        T::TrackBuiltin(P::Volume) => Some(B::TrackVolume(track_id)),
        T::TrackBuiltin(P::Pan) => Some(B::TrackPan(track_id)),
        // 内蔵 device と master Limiter も plugin と同じ正式な的。
        T::NativeParam { device_id, param } => Some(B::NativeParam { device_id, param }),
        T::MasterLimiter(p) => Some(B::MasterLimiter(p)),
        T::SongTempo => Some(B::SongTempo),
        T::SongTranspose => Some(B::SongTranspose),
        T::TrackBuiltin(
            P::Mute
            | P::SendGain { .. }
            | P::ChainGain { .. }
            | P::ChainPan { .. }
            | P::ParallelOutGain { .. }
            | P::ParallelSplitFreq { .. }
            | P::ParallelSelect { .. }
            | P::DeviceMix { .. },
        )
        | T::SongTimeSigNumerator
        | T::ImageBuiltin(_)
        | T::TextBuiltin(_)
        | T::GroupTransform(_)
        | T::ModSourceParam { .. }
        | T::ModRoutingDepth { .. } => None,
    }
}

impl AppData {
    // -------- Clip / note / midi -------------------------------------------

    /// Phase 7 B4 Step D (2026-05-13): MIDI input note_on dispatcher。
    /// 録音実体が走っていれば arm 録音 path、 そうでなければステップ入力 (スイッチが入っていて止まっているときだけ書く。
    /// [`Self::step_input_cursor`])。
    ///
    /// r.md #51: どちらの場合も **先にモニターへ流す**。録音待機トラックは
    /// transport 状態に関わらず入力を発音する (一般的なインプットモニター) ので、
    /// 弾いた音が耳で確認できる。旧実装はこの経路が無く、Rec を押して弾いても
    /// 音が一切鳴らなかった。
    ///
    /// 記録するかどうかは `recording.live` (= engine の観測値) だけで決める。
    /// 「録音したい」意思 (`requested`) で判定すると、停止中 / count-in 中 /
    /// 読み込み待ちで録音の開始を預かっている間に、凍ったプレイヘッドへノートが積み上がる。
    ///
    /// r.md #87: **ランチャーの binding が最優先で、当たったらノートを飲む**。
    /// パッドで撃ったノートがトラックの音源も鳴らしてしまうと、セルを 1 つ撃つ
    /// たびに余計な音が出る。Learn 待ちのときも同じくここで消費する。
    pub(crate) fn handle_midi_note_on(&mut self, channel: u8, pitch: u8, velocity: u8, at_ns: u64) {
        // 同じ演奏が 2 つの入力から届いたか (モニターと録音は、それぞれの台帳で 1 回に畳む)。
        let again = self.midi.held.get(&(channel, MidiBindInput::Note(pitch))).is_some_and(|h| !h.taken && h.press.project == self.cur.key);
        if self.press_midi(channel, MidiBindInput::Note(pitch), at_ns) {
            return;
        }
        // r.md #157: 弾いた和音をコードに (帯の録音 / ポップアップの Instrument Input)。
        self.chord_capture_note_on(pitch);
        self.monitor_note_on(pitch, velocity);
        self.record_cell_note_on(&self.midi_armed_track_ids(), pitch, velocity, at_ns);
        if self.cur.recording.live {
            self.record_midi_note_on(pitch, velocity);
        } else if !again {
            self.step_input_note_on(pitch, velocity);
        }
    }

    pub(crate) fn handle_midi_note_off(&mut self, channel: u8, pitch: u8, at_ns: u64) {
        self.release_midi(channel, MidiBindInput::Note(pitch), at_ns);
    }

    /// 鍵 / CC を押した。先にランチャーへ回し、受けたら `true`。
    ///
    /// 離しが届かないままもう一度押されたなら、前の押しはここで終わる。ただし、このタブで弾いている音を弾き直した
    /// だけなら続ける (同じ演奏が 2 つの入力から届くことがある。モニターと録音は 1 回に畳む)。
    fn press_midi(&mut self, channel: u8, input: MidiBindInput, at_ns: u64) -> bool {
        let project = self.cur.key;
        let events = self.launcher_events_for(channel, input);
        let taken = events.is_some();
        let playing = self.midi.held.get(&(channel, input)).is_some_and(|h| !h.taken && h.press.project == project);
        if taken || !playing {
            self.release_midi(channel, input, at_ns);
        }
        let press = match (events, input) {
            (Some(events), _) => self.launch(events),
            (None, MidiBindInput::Note(pitch)) => HeldPress::note(project, pitch, true),
            (None, MidiBindInput::ControlChange(_)) => HeldPress::launcher(project, []),
        };
        self.midi.held.insert((channel, input), HeldMidi { taken, press });
        taken
    }

    /// 離した (押したのを見ていない入力なら何もしない)。ランチャーが受けた押しだったら `true`。
    pub(crate) fn release_midi(&mut self, channel: u8, input: MidiBindInput, at_ns: u64) -> bool {
        let Some(HeldMidi { taken, press }) = self.midi.held.remove(&(channel, input)) else {
            return false;
        };
        self.release(press.released_at(at_ns));
        taken
    }

    /// 弾いた 1 音を終える: モニターを消し、録音中なら長さを確定する (MIDI 入力と仮想鍵盤の共通口)。
    pub(crate) fn end_played_note(&mut self, pitch: u8, chord: bool, at_ns: u64) {
        if chord {
            // r.md #157: 弾いた和音は、全部の鍵が離れたところで確定する。
            self.chord_capture_note_off(pitch);
        }
        self.monitor_note_off(pitch);
        self.cur.recording.cell_takes.note_off(pitch, at_ns);
        if self.cur.recording.live {
            self.record_midi_note_off(pitch);
        }
    }

    /// 録音待機トラックへ入力ノートを送って発音させる (r.md #51)。
    ///
    /// 既存の鍵盤プレビュー経路 (`AudioCommand::PreviewNoteOn` →
    /// engine の `pending_preview`) をそのまま使う。 engine は次の dispatch の
    /// frame 0 に注入するので、再生中でも停止中でも鳴る。
    fn monitor_note_on(&mut self, pitch: u8, velocity: u8) {
        for track_id in self.midi_armed_track_ids() {
            self.monitor_note_on_track(track_id, pitch, velocity);
        }
    }

    /// 1 トラックへの発音 (台帳 `monitor_notes` に控える)。 MIDI 入力は録音待機
    /// トラック全部、 仮想鍵盤 (r.md #113) はカーソルトラック 1 本にこれを呼ぶ。
    /// r.md #130: 鳴らすのは移調込みの鍵盤 (`send_preview_on`)、台帳はその鍵盤を持つ。
    pub(crate) fn monitor_note_on_track(&mut self, track_id: u32, pitch: u8, velocity: u8) {
        // 同じ鍵の重複 on (auto-repeat / 取りこぼした off) は 1 回に畳む。
        if self.cur.recording.monitor_notes.contains_key(&(track_id, pitch)) {
            return;
        }
        if let Some(key) = self.send_preview_on(track_id, pitch, velocity) {
            self.cur.recording.monitor_notes.insert((track_id, pitch), key);
        }
    }

    /// モニター発音の消音。 arm を外した後に来た note-off でも確実に止められる
    /// よう、armed の集合ではなく **鳴らした台帳** を引いて off を送る (鍵盤も台帳の値)。
    pub(crate) fn monitor_note_off(&mut self, pitch: u8) {
        let sounding: Vec<(u32, u8)> = self
            .cur.recording
            .monitor_notes
            .iter()
            .filter(|((_, p), _)| *p == pitch)
            .map(|(&(t, _), &key)| (t, key))
            .collect();
        for (track_id, key) in sounding {
            self.cur.recording.monitor_notes.remove(&(track_id, pitch));
            self.send_preview_off(track_id, key);
        }
    }

    /// 鳴らしているモニター音を全て止める (arm 変更 / 停止 / 曲の入れ替え)。
    pub(crate) fn silence_monitor_notes(&mut self) {
        for ((track_id, _), key) in std::mem::take(&mut self.cur.recording.monitor_notes) {
            self.send_preview_off(track_id, key);
        }
    }

    /// 録音待機 (`Track::armed`) で、入力がそのトラックで効く (`common::model::InputRules::effective_input`) トラック
    /// id。録音を始めてよいか (録音先があるか) の判定。音声の書き先は `request_audio_takes` が同じ規則で決める。
    /// r.md #131: 実効的に無効なトラックは宛先にしない (待機のまま無効な group へ移した場合も)。
    pub(crate) fn armed_track_ids(&self) -> Vec<u32> {
        self.armed_tracks_where(|_| true)
    }

    /// MIDI 入力の録音・モニターの宛先: 録音待機で、効く入力が MIDI のトラック。入力の帯が「未選択」と出す
    /// トラック (MIDI を録れない) や、音声入力を選んだトラックには MIDI を録らない / 鳴らさない。
    pub(crate) fn midi_armed_track_ids(&self) -> Vec<u32> {
        self.armed_tracks_where(common::model::TrackInput::is_midi)
    }

    fn armed_tracks_where(&self, input: impl Fn(&common::model::TrackInput) -> bool) -> Vec<u32> {
        let song = self.cur.song_doc.song();
        let rules = common::model::InputRules::new(song);
        song.tracks
            .iter()
            .filter(|t| t.armed && song.track_effectively_enabled(t.id))
            .filter(|t| rules.effective_input(t).is_some_and(|i| input(&i)))
            .map(|t| t.id)
            .collect()
    }

    /// MIDI Learn button (transport) が bind する target を決める (B2 / r.md #8、
    /// touch + learn)。 直近に触った param (`last_touched_param`) が bind 可能
    /// (PluginParam / 内蔵 device の param / master Limiter / Tempo / track Volume / Pan) なら
    /// それを優先、 無ければ選択 track の Volume に fallback (transport の Learn ボタンの
    /// ラベルがどちらを learn するかを出す)。
    pub fn midi_learn_binding_target(
        &self,
        armed_track: Option<u32>,
    ) -> Option<common::model::BindingTarget> {
        self.cur
            .peph
            .last_touched_param
            .as_ref()
            .and_then(|tp| learnable_binding(tp.track_id, &tp.target))
            .or_else(|| armed_track.map(common::model::BindingTarget::TrackVolume))
    }

    /// Phase 7 B1-M Step 2 (2026-05-13): MIDI Learn 経路 + 通常 lookup 経路。
    /// `midi_learn_target` Some なら新規 binding 追加 (= 同じ
    /// `(channel, controller)` 既存 entry は replace、 1 度の CC 受信で None
    /// に戻る)、 None なら `Song.midi_bindings` を lookup して match した
    /// 全 target に値を送る。 channel = 16 は any-channel match。
    pub(crate) fn handle_midi_control_change(
        &mut self,
        channel: u8,
        controller: u8,
        value: u8,
    ) {
        // r.md #87: ランチャーの binding / Learn が先。CC でセルを撃つときは、値で「押下」「離す」とみなす。
        //
        // ただし **パラメータの MIDI Learn 待ちのときは、ランチャーへ回さない** — 既存の
        // ランチャー割り当てがある CC を Learn に使うと、ここで消費されて
        // Learn が永久に完了しなくなる。
        let at_ns = common::mono_time::now_ns();
        let input = MidiBindInput::ControlChange(controller);
        let launcher_learn = self.cur.launcher.learn_target.is_some();
        let pressed = value >= crate::midi::CC_PRESSED;
        let taken = if self.cur.recording.midi_learn_target.is_some() {
            // ここからはつまみ。押して撃ったものがあれば離し、上げたままなら次の値で撃たない。
            self.release_midi(channel, input, at_ns);
            if pressed {
                let press = HeldPress::launcher(self.cur.key, []);
                self.midi.held.insert((channel, input), HeldMidi { taken: false, press });
            }
            false
        } else if !pressed {
            // 撃った押しの離しは、つまみの値にしない (パッドを離すたびに、見えているタブのパラメータが 0 になる)。
            // Learn は押下だけを合図にする (離した側で bind すると、押した瞬間に何が起きたか分からない)。
            self.release_midi(channel, input, at_ns) || launcher_learn
        } else if self.midi.held.contains_key(&(channel, input)) && !launcher_learn {
            // 押したまま値が動いただけ (途中でタブや曲を替えても)。毎回「押下」にすると `Toggle` が往復する。
            false
        } else {
            self.press_midi(channel, input, at_ns)
        };
        if taken {
            return;
        }
        if let Some(target) = self.cur.recording.midi_learn_target.take() {
            // r.md #129: 束縛先が解決しない (Learn を押した後に device が消えた等) なら bind しない。積むと
            // enforce が同じ編集の中で消し、既存の同じ CC の binding だけが消えるか、中身の無い undo step と
            // `*` が残る。規則は enforce と同じ `Song::binding_target_resolves`。
            if !self.cur.song_doc.song().binding_target_resolves(&target) {
                self.ui_ephemeral.status_message =
                    "MIDI Learn: 対象が削除されたので bind しませんでした".into();
                return;
            }
            // Learn mode: 既存 同 (channel, controller) を retain で除外 +
            // 新 binding push (同じ binding を Learn し直しただけなら変化なし)。 status_message は
            // 次 frame の通常 status に上書きされるが「bind 完了」 を一瞬表示。
            self.edit_song_checked(move |song| {
                let before = song.midi_bindings.clone();
                song.midi_bindings.retain(|b| {
                    !(b.input == common::model::MidiBindInput::cc(controller)
                        && b.channel == channel)
                });
                song.midi_bindings.push(common::model::MidiBinding {
                    channel,
                    input: common::model::MidiBindInput::cc(controller),
                    legacy_controller: None,
                    target,
                });
                song.midi_bindings != before
            });
            self.ui_ephemeral.status_message =
                format!("MIDI bind: CC {controller} (ch {channel}) → {target:?}");
            return;
        }
        // 通常 lookup: 該当 binding 全てに値送信 (= 同 CC を複数 target に
        // bind する usage を許容)。 channel = 16 は any-channel match。
        let targets: Vec<common::model::BindingTarget> = self
            .cur.song_doc.song()
            .midi_bindings
            .iter()
            .filter(|b| {
                b.input == common::model::MidiBindInput::cc(controller)
                    && (b.channel == channel || b.channel == 16)
            })
            .map(|b| b.target)
            .collect();
        if !targets.is_empty() {
            // ツマミを回すと CC は数十通続けて届く。1 通 = 1 undo step にすると履歴が溢れて
            // それ以前の編集が捨てられるので、途切れるまでを 1 step に畳む。
            self.cur.song_doc.use_stream_scope(crate::state::StreamGesture::MidiCc);
        }
        for target in targets {
            self.apply_midi_value_to_target(target, value);
        }
    }

    /// Phase 7 B1-M Step 2: CC 値 (0..127) を target に適用。 normalization は
    /// target ごとに違う (= TrackVolume は 0..1、 TrackPan は -1..1、
    /// SongTempo は 60..180 BPM linear、 内蔵 device / Limiter は `target_range` の値域)。
    /// 既存 setter (set_track_volume / set_track_pan / song.bpm + IPC / ノブと同じ
    /// `apply_native_edit`) を経由するので audio engine 反映も automatic。
    pub(crate) fn apply_midi_value_to_target(
        &mut self,
        target: common::model::BindingTarget,
        value: u8,
    ) {
        // r.md #87: ランチャー宛の bind は「押した / 離した」で効くので、
        // ここ (連続値の反映) では何もしない (`Self::press_midi` が撃つ)。
        if target.is_launcher() {
            return;
        }
        let v_norm = f32::from(value.min(127)) / 127.0;
        match target {
            common::model::BindingTarget::TrackVolume(track_id) => {
                self.set_track_volume(track_id, v_norm.clamp(0.0, 1.0));
            }
            common::model::BindingTarget::TrackPan(track_id) => {
                let pan = (v_norm * 2.0 - 1.0).clamp(-1.0, 1.0);
                self.set_track_pan(track_id, pan);
            }
            common::model::BindingTarget::SongTempo => {
                // CC 0..127 → 60..180 BPM linear。 Raw audio clip を秒固定スケール
                // (r.md #7)。Raw clip があれば LoadSong (decode 再利用で軽量) で
                // 再生 window を追従、無ければ軽量 SetSongBpm で即時更新。
                let bpm = (60.0 + v_norm * 120.0).clamp(1.0, 400.0);
                let old_bpm = self.cur.song_doc.song().bpm;
                self.edit_song(|song| song.bpm = bpm);
                if !self.rescale_raw_clips_for_bpm_change(old_bpm, bpm) {
                    self.send_audio(AudioCommand::SetSongBpm { project: self.pk(), bpm });
                }
                // plugin host 側の BPM 消費者 (VOICEVOX metadata / ARA / lipsync)
                // は edit_song の epoch bump を runner の frame flush が拾って追従する
                // (旧 pending_host_sync coalesce を epoch 一本化で置換)。
            }
            // r.md #130: CC 0..127 → -24..=+24 半音 (値域の SSoT は `target_range`)。transport の欄と同じ口。
            common::model::BindingTarget::SongTranspose => {
                let range = common::automation::target_range(&common::model::AutomationTarget::SongTranspose, None);
                #[allow(clippy::cast_possible_truncation)]
                let semitones = common::transpose::quantize_transpose(range.from_norm(f64::from(v_norm))) as i8;
                self.set_song_transpose(semitones);
            }
            common::model::BindingTarget::PluginParam {
                device_id,
                param_id,
                ..
            } => {
                // B2 (r.md #8): CC → plugin param。 param range で CC 0..1 を実
                // value_real (min..max) に変換し、 inspector のつまみと同じ
                // `set_plugin_param` で更新 → host へ再
                // sync して音に反映。 range 未取得 (host が PluginParamList 未送)
                // は 0..1 を plain とみなす best-effort。
                // r.md #71 (プラグインのコピー / 移動): binding も param range も
                // 安定 device_id でアドレスするので、 ここに座標の逆引きは無い
                // (device が消えていれば `set_plugin_param` 側で早期 return)。
                let target = common::model::AutomationTarget::PluginParam {
                    device_id,
                    param_id,
                    legacy_device_index: None,
                };
                let value_real = match self.plugin_param_range(&target) {
                    Some((min, max)) => min + f64::from(v_norm) * (max - min),
                    None => f64::from(v_norm),
                };
                self.set_plugin_param(device_id, param_id, value_real);
                // set_plugin_param が edit_song で epoch を bump するので、
                // 毎 CC の full LoadSong flood は runner の frame flush (flush_song_sync)
                // が 1 frame 1 回へ構造的に coalesce する (旧 pending_host_sync 置換)。
            }
            // r.md #129 (§7.9): ノブと同じ口 (自動 ON と値 IPC) を通す。On は 64 で切り替える。
            common::model::BindingTarget::NativeParam { device_id, param } => {
                if let common::model::NativeParamId::On(_) = param {
                    self.set_devices_bypassed(&[device_id], value < 64);
                } else {
                    let target = common::model::AutomationTarget::NativeParam { device_id, param };
                    #[allow(clippy::cast_possible_truncation)]
                    let plain = common::automation::target_range(&target, None).from_norm(f64::from(v_norm)) as f32;
                    self.apply_native_edit(device_id, &crate::event_native::NativeEdit::param(param, plain));
                }
            }
            common::model::BindingTarget::MasterLimiter(p) => {
                use crate::event_native::MasterLimiterEdit;
                let edit = match p {
                    common::model::MasterLimiterParam::On => MasterLimiterEdit::On(value >= 64),
                    #[allow(clippy::cast_possible_truncation)]
                    common::model::MasterLimiterParam::Ceiling => {
                        MasterLimiterEdit::Ceiling(p.range().from_norm(f64::from(v_norm)) as f32)
                    }
                };
                self.apply_master_limiter_edit(edit);
            }
            // r.md #87: ランチャー宛は冒頭の `is_launcher()` で弾いてある
            // (押した / 離したで効くので連続値の経路には来ない)。
            // **`_` で受けない** — ランチャー操作が増えたときにここで気付けるように。
            common::model::BindingTarget::LaunchCell { .. }
            | common::model::BindingTarget::LaunchScene { .. }
            | common::model::BindingTarget::StopLauncherRow { .. }
            | common::model::BindingTarget::StopAllLauncherRows
            | common::model::BindingTarget::SwitchRowToArranger { .. }
            | common::model::BindingTarget::SwitchAllToArranger
            | common::model::BindingTarget::ToggleFollowActions => {}
        }
    }

    /// ステップ入力をするか: スイッチが入っていて、止まっている (再生も、録音も、その開始待ちもしていない) 間だけ。録音を待っている
    /// 最中 (count-in / 読み込み待ち) の音を拾うと、意図しない位置にノートが置かれる。
    fn step_input_active(&self) -> bool {
        let (rec, transport) = (&self.cur.recording, &self.cur.transport);
        let recording = rec.live || rec.requested || rec.ended_by_render || rec.cell_takes.any_active();
        rec.step_input && !recording && !transport.is_playing && transport.pending_play.is_none()
    }

    /// ステップ入力の書き先 (書かない間は `None`): 貼り付けと同じ、ピアノロールの対象のクリップ (凡例で選ぶ) と、その中で次に書く拍
    /// (中身の拍)。窓の中を進み、書き先が替わったときと窓の終わりまで来たときは、窓の頭から。書く位置とモニターの寄せる位置
    /// (`AppData::live_input_landing`) が同じこれを通す (戻し方をずらさない)。
    pub(crate) fn step_input_cursor(&self) -> Option<(crate::app::ClipKey, f64)> {
        if !self.step_input_active() {
            return None;
        }
        let target = self.pianoroll_target_clip()?;
        let song = self.cur.song_doc.song();
        let clip = song.clip_by_key(target)?;
        let (start, end) = clip.content_window();
        let next = self.cur.recording.step_run.as_ref().filter(|run| run.clip == target).map(|run| run.next(song.clip_notes(clip)));
        let next = next.filter(|beat| *beat >= start && *beat + common::model::MIN_NOTE_LEN_BEATS <= end);
        Some((target, next.unwrap_or(start)))
    }

    /// ステップ入力: [`Self::step_input_cursor`] へ決まった長さのノートを 1 つ書き、その分だけ進む。書かない間は何もしない。
    pub(crate) fn step_input_note_on(&mut self, pitch: u8, velocity: u8) {
        let Some((target, cursor)) = self.step_input_cursor() else {
            if self.step_input_active() {
                self.ui_ephemeral.status_message = "ステップ入力: ノートを書くクリップを開いていません".into();
            }
            return;
        };
        // r.md #64: ロック中トラックへはステップ入力でも書けない (鉛筆 / 貼り付けと同じ扱い)。
        // MIDI **録音** (armed track への書込み) は piano roll の編集面ではないので対象外。
        if self.reject_write_if_pianoroll_locked(target) {
            return;
        }
        let step = self.cur.recording.step_size_beats;
        // r.md #159 Q2: 書く音はモニターと同じ口 (`live_input_key` — 最寄りのコード音 / スケールで追従するトラックの
        // アレンジは書く位置 (カーソル) のコードへ寄せる、セルは弾いた音のまま)。書いたノートに記録は無いので、再生は
        // 書いた音のまま = 聴いた音 = 書いた音 = 再生の音。
        let pitch = self.live_input_key(target.track_id, pitch);
        let note = common::model::Note { start_beat: cursor, duration_beats: step, pitch, velocity, ..Default::default() };
        if let Some(id) = self.write_step_note(target, note) {
            let run = self.cur.recording.step_run.take().filter(|run| run.clip == target);
            let mut run = run.unwrap_or_else(|| crate::state::StepRun::starting_at(target, cursor));
            // 窓の終わりを越える分は切って書いてある。
            let song = self.cur.song_doc.song();
            let written = song.clip_by_key(target).and_then(|clip| song.clip_notes(clip).iter().find(|n| n.id == id));
            run.wrote(id, written.map_or(cursor + step, |n| n.start_beat + n.duration_beats));
            self.cur.recording.step_run = Some(run);
        }
    }

    /// `tracks` のうち、セルへ録っているものに、時刻 `at_ns` に弾いた音を溜める (`docs/plan_session_cell_recording.md` §6.1)。
    /// 書く音程はモニターと同じ口で寄せる。
    pub(crate) fn record_cell_note_on(&mut self, tracks: &[u32], played: u8, velocity: u8, at_ns: u64) {
        for &track in tracks {
            if self.cur.recording.cell_takes.records_track(track) {
                let pitch = self.live_input_key(track, played);
                self.cur.recording.cell_takes.note_on(track, played, pitch, velocity, at_ns);
            }
        }
    }

    /// Phase 7 B4 Step D: 録音中の note_on 処理。 armed track 全てに対して
    /// playhead 位置の MIDI clip (無ければ新規作成 / 末尾近ければ延長) に
    /// 仮 length 0.05 beat の note を push + active_notes に start_beat
    /// 記録 (= note_off で length 上書き)。 既存 clip の content_id 共有
    /// (linked clip) の場合、 sibling にも自動反映 (= ContentId 共有の意図、
    /// 録音書き込みでも同じ動作、 不都合なら別 phase で「録音前に
    /// make_unique」 を検討)。
    pub(crate) fn record_midi_note_on(&mut self, pitch: u8, velocity: u8) {
        let tracks = self.midi_armed_track_ids();
        self.record_midi_note_on_tracks(&tracks, pitch, velocity);
    }

    /// `tracks` (録音待機のもの) へ note_on を書き込む。 MIDI 入力は録音待機トラック
    /// 全部、 仮想鍵盤 (r.md #113) は「カーソルトラックが録音待機なら 1 本」 で呼ぶ。
    pub(crate) fn record_midi_note_on_tracks(&mut self, tracks: &[u32], pitch: u8, velocity: u8) {
        let playhead =
            self.cur.transport.playhead_beat.unwrap_or(0.0);
        if playhead < 0.0 {
            return;
        }
        // 押している台帳は **弾いた鍵盤** で引く (下)。 寄せた音程は書いたノートの側にある — 寄せた音程で引くと、
        // 押している間に転調 / コードの箱の境界を越えたときに note_off が別の鍵で引いて見つからず、2 つの鍵が
        // 同じ音へ寄ると台帳が上書きされた。
        let played = pitch;
        for &track_id in tracks {
            // Phase 7 B5 (`docs/plan_scale.html` §5.2) の Snap Live Input と r.md #159 Q2 (最寄りのコード音 / スケールで
            // 追従するトラックはコードへ寄せる) を、モニターと同じ口で通す (聴いた音 = 録れた音 = 再生の音)。
            // step input は別 path (`step_input_note_on`) なので Snap Live Input は録音時のみ。
            let pitch = self.live_input_key(track_id, played);
            // 別の鍵が同じ音へ寄って押されたまま (Snap Live Input / コードへ寄せた 2 つの鍵) なら、新しいノートを書かずに
            // そのノートを一緒に押さえる (同じ音程の重なったノートを作らない)。長さは最後に離した鍵で決まる。
            if let Some(held) = self.held_recorded_note(track_id, pitch) {
                self.cur.recording.midi_recording_active_notes.insert((track_id, played), held);
                continue;
            }
            self.ensure_midi_clip_at_playhead(track_id, playhead);
            let Some(key) = self.find_midi_clip_at_playhead(track_id, playhead) else {
                continue;
            };
            // r.md #44: note は content-local なので、原点 (= clip 開始 - 窓 offset)
            // を引いて local 化する。
            let Some(clip_origin) =
                self.cur.song_doc.song().clip_by_key(key).map(common::model::Clip::content_origin_beat)
            else {
                continue;
            };
            let local_start = playhead - clip_origin;
            let written = self.edit_song(|song| {
                let content = midi_content_in_clip_mut(song, key)?;
                // v29: 録音で入る note も allocator で安定 id を採番。
                let note_id = content.alloc_note_id();
                content.notes.push(common::model::Note {
                    id: note_id,
                    start_beat: local_start,
                    duration_beats: 0.05,
                    pitch,
                    velocity,
                    muted: false,
                    probability: common::model::FULL_NOTE_PROBABILITY,
                });
                // 歌詞の本文があれば、録った分だけ後ろのノートの歌う字もずれる (`docs/plan_note_ownership.md` §3)。
                Some((note_id, !content.lyric_text.is_empty()))
            });
            // r.md #51: 採番した id を控える。 note_off はこの id でノートを
            // 確定するので、同じ位置に同じ高さのノートが複数あっても取り違えない
            // (不変条件 1 — 位置照合で参照を貼り直さない)。 書き込みが拒否された
            // (書き出し中) 場合は id が無いので、note_off も何もしない。
            if let Some(Some((note_id, sings))) = written {
                self.cur.recording
                    .midi_recording_active_notes
                    .insert((track_id, played), (playhead, NoteKey { clip: key, note: note_id }));
                self.cur.recording.holds_singing |= sings && self.cur.recording.requested;
            }
        }
    }

    /// トラック `track_id` で押されたまま録っているノートのうち、書いた音程が `pitch` のもの (台帳の値)。音程は書いた
    /// ノートの側を読む (台帳に写さない — 押している間に消された / 音程を変えられたノートに相乗りしない)。
    fn held_recorded_note(&self, track_id: u32, pitch: u8) -> Option<(f64, NoteKey)> {
        let song = self.cur.song_doc.song();
        self.cur.recording.midi_recording_active_notes.iter().filter(|((t, _), _)| *t == track_id).find_map(|(_, &(start, key))| {
            let clip = song.clip_by_key(key.clip)?;
            // id は content の中で一意 (`alloc_note_id`) なので、id で引いた時点で止める。録ったノートは末尾へ足すので、
            // 押しているノートは後ろにある (長いテイクでも打鍵ごとに全ノートを読まない)。
            let held = song.clip_notes(clip).iter().rev().find(|n| n.id == key.note);
            held.is_some_and(|n| n.pitch == pitch).then_some((start, key))
        })
    }

    /// Phase 7 B4 Step D: 録音中の note_off 処理。 `active_notes` から
    /// `(弾いた拍, ノートの住所)` を取り出し、 `length = playhead - start` で確定する。
    /// 台帳は弾いた鍵盤 `pitch` で引く (note_on が Snap Live Input / コードへ寄せた音程はノートの側にある)。
    pub(crate) fn record_midi_note_off(&mut self, pitch: u8) {
        let playhead =
            self.cur.transport.playhead_beat.unwrap_or(0.0);
        // 押している台帳を引く (arm を外した / カーソルを移した後の note_off でも、
        // 書き込んだトラックのノートを確定できる)。
        let held: Vec<(u32, u8)> = self
            .cur.recording
            .midi_recording_active_notes
            .keys()
            .filter(|(_, p)| *p == pitch)
            .copied()
            .collect();
        for key in held {
            let Some((start, note)) = self.cur.recording.midi_recording_active_notes.remove(&key)
            else {
                continue;
            };
            self.finalize_recorded_note(note, start, playhead);
        }
    }

    /// 押していたノートの長さを確定する (r.md #51)。 note_off と、録音セッションの
    /// クローズ (= 鍵盤を押したまま止めた場合) の共通口。
    ///
    /// ノートは **id で引く**。旧実装は `start_beat` と pitch の値照合で
    /// 探し直していたため、同じ位置に同じ高さのノートが 2 本あると常に 1 本目に
    /// 当たり、2 本目以降が仮の長さ (0.05 拍) のまま残った (不変条件 1)。
    fn finalize_recorded_note(&mut self, key: NoteKey, start: f64, end: f64) {
        let length = (end - start).max(0.05);
        self.edit_song(|song| {
            // 押していたノートは末尾近くにある (`held_recorded_note` と同じ理由で後ろから引く)。
            if let Some(notes) = song.notes_in_clip_mut(key.clip)
                && let Some(n) = notes.iter_mut().rev().find(|n| n.id == key.note)
            {
                n.duration_beats = length;
            }
        });
    }

    /// playhead 位置に armed track 用 MIDI clip があれば何もしない、 末尾
    /// 直近 (= 1 beat 以内) なら延長、 それ以外なら新規 clip を playhead
    /// 位置に作成 (length 4 beat、 ContentId 新規採番 + clip_contents 登録)。
    pub(crate) fn ensure_midi_clip_at_playhead(
        &mut self,
        track_id: u32,
        playhead: f64,
    ) {
        self.edit_song_checked(|song| {
            let Some(track_idx) = song.track_index_by_id(track_id) else {
                return false;
            };
            // 既存 clip 内ならそのまま。
            if song.tracks[track_idx].clips.iter().any(|c| {
                playhead >= c.start_beat && playhead < c.start_beat + c.length_beats
            }) {
                return false;
            }
            // 末尾の直近 1 beat 以内なら延長。延長先に居た次のクリップは上書き規則で削る (録音も例外にしない、
            // `docs/plan_range_selection.md` §6.3)。
            let ended = |c: &&common::model::Clip| (0.0..=1.0).contains(&(playhead - c.song_window().1));
            if let Some(clip_id) = song.tracks[track_idx].clips.iter().find(ended).map(|c| c.id) {
                return song.trim_clip(ClipKey { track_id, clip_id }, |c| c.length_beats = playhead - c.start_beat + 4.0);
            }
            // 新規 clip 作成。
            let cid = song.alloc_content_id();
            song.clip_contents.insert(
                cid,
                common::model::ClipContent::Midi(common::model::MidiContent {
                    notes: vec![],
                    next_note_id: 1,
                    ..Default::default()
                }),
            );
            let clip = common::model::Clip { start_beat: playhead, length_beats: 4.0, content_id: cid, ..Default::default() };
            song.place_clip(track_id, clip);
            true
        });
        // content_name は **明示 rename 専用**。 ここで自動名
        // ("Recorded N") を入れると、 後でノートに歌詞が付いたとき明示名優先
        // ルールで歌詞を隠してしまう (= ⑤⑦ の再来)。 生成クリップは
        // `create_clip` と同様 **無名** で作り、 表示名は歌詞 / 本文から導出する
        // (`clip_display_label`)。 名前が要るならユーザーが rename する。
    }

    /// playhead が clip 範囲 `[start_beat, start_beat + length_beats)` に
    /// 含まれる MIDI clip の (track_idx, clip_idx) を返す。 無ければ None。
    pub(crate) fn find_midi_clip_at_playhead(
        &self,
        track_id: u32,
        playhead: f64,
    ) -> Option<ClipKey> {
        let track = self.cur.song_doc.song().track_by_id(track_id)?;
        let clip = track.clips.iter().find(|c| {
            playhead >= c.start_beat
                && playhead < c.start_beat + c.length_beats
        })?;
        Some(ClipKey { track_id, clip_id: clip.id })
    }

    /// Phase 7 B4 Step C/D: Record toggle button click。
    ///
    /// 録音中なら **パンチアウト** (録音だけ終わり再生は続く)、そうでなければ開始。
    /// 参照 DAW 5 製品すべてが Rec 再押下でトランスポートを止めない
    /// (Cubase:「To stop recording and continue playback, click Record」)。
    /// 止めたいときは停止 (スペース / ■)。
    pub(crate) fn toggle_midi_recording(&mut self) {
        if self.cur.recording.requested {
            self.close_recording_session();
        } else {
            self.start_recording();
        }
    }

    /// 録音を開始する (r.md #51)。
    ///
    /// - **停止中**: `start_transport` で Space と同じくホームからトランスポートごと
    ///   走らせる。count-in の設定があればここで消費する。書き出し中は `play()` と同じ
    ///   理由で断られ、録音も始まらない。
    /// - **再生中 (パンチイン)**: トランスポートには触らない。count-in も使わない
    ///   (Cubase の count-in は「停止状態から録音を始めたとき」の機能) ので、
    ///   曲が途切れず、ホーム (`home_beat`) も動かない。
    pub(crate) fn start_recording(&mut self) {
        if self.cur.recording.requested {
            return;
        }
        if self.cur.pipc.guard_pending_action.is_some() {
            self.ui_ephemeral.status_message = "このタブを閉じる途中なので、録音を始められません".into();
            return;
        }
        // 録音先が無いまま走り出すと、何も記録されないのに再生だけ始まって
        // 「録れているつもり」になる。トラックの arm 状態を勝手に変えるのではなく、
        // 理由を出して始めない。
        // r.md #157: 帯の録音待機も録音先 (弾いた和音がコードの箱になる)。
        if self.armed_track_ids().is_empty() && !self.cur.chord_tools.record_armed {
            self.ui_ephemeral.status_message =
                "録音待機 (R) のトラックがありません".into();
            return;
        }
        self.cur.recording.midi_recording_active_notes.clear();
        // ensure-synced: count-in の preroll (bpm→sample) と Play は engine の
        // 現 song を前提にする。 録音開始直前の編集が未 flush なら先に届ける
        // (epoch 未変化なら no-op)。
        self.flush_song_sync();

        if self.cur.transport.is_playing {
            // パンチイン: 走っているものに乗るだけ。
            self.send_start_recording();
        } else {
            let count_in = self.arm_count_in();
            // `StartRecording` + `Play` の送信は start_transport が順序込みで行う。
            let request = PlayRequest { from: PlayFrom::Home, record: true, count_in };
            if self.start_transport(request) == PlayOutcome::Refused {
                // 書き出し中。 status_message は start_transport が出している。
                self.restore_metronome();
                return;
            }
        }
        // r.md #50 の積算ラウドネスのリセットはここに要らない — 録音の開始も
        // `start_transport` を通るので、あちらの 1 箇所で畳まれる。パンチイン
        // (既に走っている transport に乗る) では畳まないのが正しい。
        self.cur.recording.requested = true;
        self.cur.recording.ended_by_render = false;
        // 録音 take 全体を 1 undo step に bracket する (r.md #51)。 これが無いと
        // note-on / note-off の song 編集が別々の step になり、8 音録ると
        // Ctrl+Z を 16 回押すことになる。 take の最中に触ったツマミ / 数値欄 / 色の bracket は take の step に入る。
        self.cur.song_doc.begin_gesture(crate::state::GestureOwner::RecordingTake);
    }

    /// 停止中に録音を始めるときの count-in の長さ (samples、0 = 無し)。あるなら、数えるのが聞こえるようにメトロノームを点ける
    /// (消えていたときだけ。元に戻すのは [`Self::restore_metronome`])。上部の Rec とセルへの録音が共有する。
    pub(crate) fn arm_count_in(&mut self) -> u64 {
        let count_in = self.count_in_samples();
        if count_in > 0 && !self.cur.transport.metronome_enabled {
            self.cur.recording.metronome_enabled_pre_recording = Some(false);
            self.handle_event(AppEvent::SetMetronomeEnabled(true));
        }
        count_in
    }

    /// count-in の長さ (samples)。 0 = count-in 無し。
    fn count_in_samples(&self) -> u64 {
        let bars = self.cur.recording.count_in_bars;
        if bars == 0 {
            return 0;
        }
        let beats_per_bar = f64::from(self.cur.song_doc.song().time_sig.0.max(1));
        let preroll_beats = f64::from(bars) * beats_per_bar;
        let sr = f64::from(self.ipc.sample_rate);
        let bpm = f64::from(self.cur.song_doc.song().bpm.max(1.0));
        (preroll_beats * 60.0 / bpm * sr).round().max(0.0) as u64
    }

    /// r.md #52: count-in の残り小節数 (1 起算)。 count-in 中でなければ `None`。
    ///
    /// transport の Rec ボタンが `●` の代わりにこの数字を出す (2 → 1 と減り、
    /// engine が `recording_live` を上げたら赤い `●` に戻る)。 端数の小節は「まだ
    /// 残っている」ので切り上げる (= 1 小節目の途中なら 1)。
    ///
    /// 分母は [`Self::count_in_samples`] を割り戻す (= 送った preroll と同じ式)。
    /// 総量を別フィールドに複製しないのは、それが engine の持つ値の二重管理に
    /// なるため。count-in 中に BPM を変えると 1 小節ぶん数字がずれ得るが、
    /// `clamp(1, bars)` で範囲は保たれ、次の count-in で解消する。
    pub(crate) fn count_in_remaining_bars(&self) -> Option<u64> {
        let bars = u64::from(self.cur.recording.count_in_bars);
        let remaining = self.cur.transport.preroll_remaining;
        if bars == 0 || remaining == 0 {
            return None;
        }
        let per_bar = self.count_in_samples() / bars;
        if per_bar == 0 {
            return None;
        }
        Some(remaining.div_ceil(per_bar).clamp(1, bars))
    }

    /// count-in のために点けたメトロノームを元へ戻す (点けていなければ何もしない)。
    pub(crate) fn restore_metronome(&mut self) {
        if let Some(prev) = self.cur.recording.metronome_enabled_pre_recording.take()
            && prev != self.cur.transport.metronome_enabled
        {
            self.handle_event(AppEvent::SetMetronomeEnabled(prev));
        }
    }

    /// 録音セッションを閉じる (r.md #51)。 パンチアウト・停止・書き出し・焼き込み (Bounce / Glue) の始まり・
    /// 曲の入れ替え・子プロセス crash の **共通の出口**で、冪等。
    ///
    /// トランスポートは止めない — パンチアウトは再生を続けるのが参照 DAW 共通の
    /// 挙動で、停止は `stop()` の仕事。
    pub(crate) fn close_recording_session(&mut self) {
        if !self.cur.recording.requested {
            return;
        }
        self.cur.recording.requested = false;
        self.cur.recording.live = false;
        self.cur.recording.fired_before_recording.clear();
        // 読み込み待ちで預かった再生は、録音なしで走らせる (残すと、Rec が消えたまま後から録音が始まる)。
        if let Some(play) = &mut self.cur.transport.pending_play {
            play.record = false;
        }
        // 押しっぱなしのノートは、ここで長さを確定する。放置すると仮の長さ
        // (0.05 拍) のまま残り、録り終わりの音だけ極端に短くなる。
        let playhead = self.cur.transport.playhead_beat.unwrap_or(0.0);
        let held: Vec<(f64, NoteKey)> = self.cur.recording.midi_recording_active_notes.drain().map(|(_, held)| held).collect();
        for (start, note) in held {
            self.finalize_recorded_note(note, start, playhead);
        }
        if std::mem::take(&mut self.cur.recording.holds_singing) {
            self.sync_vocal_metadata();
        }
        // r.md #157: 押したままの和音も、ここでコードの箱にする。
        self.end_chord_recording(playhead);
        // engine 側の曲末 auto-stop の抑止を解除する。数えている途中なら、count-in も打ち切って曲に入る (セルの録音が
        // 待っていれば、数え終わるまで待つ)。
        self.send_audio(AudioCommand::StopRecording { project: self.pk() });
        self.settle_count_in();
        self.end_recorded_rows();
        // 録音 take の undo bracket を閉じる。
        self.cur.song_doc.end_gesture(crate::state::GestureOwner::RecordingTake);
    }
}

#[cfg(test)]
mod tests {
    use common::model::{Clip, ClipContent, ClipKey, MidiContent, Note, Track};

    /// ステップ入力は見えている頭から書き、書き先が替わったらそのクリップの頭から、窓の終わりまで来たら頭へ戻る。クリップは
    /// 伸びず、終わりを越える分は切る。
    #[test]
    fn ステップ入力はクリップごとに見えている頭から書く() {
        let mut app = crate::test_support::headless_app();
        let [a, b] = [1, 2].map(|clip_id| ClipKey { track_id: 1, clip_id });
        app.edit_song(|song| {
            song.tracks.clear();
            // a は左へ 2 拍伸ばしたクリップ (中身の -2〜1.5 拍)、b は頭を 1 拍詰めたクリップ (1〜5 拍)。
            let clips = [(1, 4.0, 3.5, -2.0), (2, 8.0, 4.0, 1.0)].map(|(id, start_beat, length_beats, content_offset_beats)| {
                let content_id = song.alloc_content(ClipContent::Midi(MidiContent { next_note_id: 1, ..Default::default() }), String::new());
                Clip { id, start_beat, length_beats, content_offset_beats, content_id, ..Clip::default() }
            });
            song.tracks.push(Track { id: 1, clips: clips.to_vec(), next_clip_id: 3, ..Track::default() });
        });
        app.cur.recording.step_input = true;
        app.cur.recording.step_size_beats = 1.0;
        let notes = |app: &crate::app::AppData, key| {
            let song = app.cur.song_doc.song();
            let notes: Vec<&Note> = song.clip_notes(song.clip_by_key(key).expect("clip")).iter().collect();
            notes.iter().map(|n| (n.start_beat, n.duration_beats)).collect::<Vec<_>>()
        };
        app.set_clip_selection(vec![a]);
        for _ in 0..3 {
            app.step_input_note_on(60, 100);
        }
        assert_eq!(notes(&app, a), [(-2.0, 1.0), (-1.0, 1.0), (0.0, 1.0)]);
        app.set_clip_selection(vec![b]);
        app.step_input_note_on(60, 100);
        assert_eq!(notes(&app, b), [(1.0, 1.0)], "書き先が替わったら、その頭から");
        app.set_clip_selection(vec![a]);
        for pitch in [62, 62, 62, 62, 64] {
            app.step_input_note_on(pitch, 100);
        }
        let all = notes(&app, a);
        assert_eq!(all[3..], [(-2.0, 1.0), (-1.0, 1.0), (0.0, 1.0), (1.0, 0.5), (-2.0, 1.0)], "終わりで切り、頭へ戻る");
        let song = app.cur.song_doc.song();
        assert_eq!(song.clip_by_key(a).expect("clip").content_window(), (-2.0, 1.5), "クリップは伸びない");
        // 最短のノートより短いクリップでも伸びない。
        app.edit_song(|song| song.clip_by_key_mut(b).expect("clip").length_beats = 0.02);
        app.set_clip_selection(vec![b]);
        app.step_input_note_on(65, 100);
        let length = app.cur.song_doc.song().clip_by_key(b).expect("clip").length_beats;
        assert_eq!((notes(&app, b).len(), length), (2, 0.02));
    }

    /// トラック 1 と 2 に、4 拍の空の MIDI クリップを 1 つずつ (トラック 1 の方が早い)。両方を開き、ステップ入力を入れる。
    fn two_open_clips() -> (crate::app::AppData, [ClipKey; 2]) {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            for id in [1, 2] {
                let content_id = song.alloc_content(ClipContent::Midi(MidiContent { next_note_id: 1, ..Default::default() }), String::new());
                let clip = Clip { id: 1, start_beat: f64::from(id), length_beats: 4.0, content_id, ..Clip::default() };
                song.tracks.push(Track { id, clips: vec![clip], next_clip_id: 2, ..Track::default() });
            }
        });
        let keys = [1, 2].map(|track_id| ClipKey { track_id, clip_id: 1 });
        app.set_clip_selection(keys.to_vec());
        app.cur.recording.step_input = true;
        app.cur.recording.step_size_beats = 1.0;
        (app, keys)
    }

    fn step_notes(app: &crate::app::AppData, key: ClipKey) -> Vec<(f64, u8)> {
        let song = app.cur.song_doc.song();
        song.clip_notes(song.clip_by_key(key).expect("clip")).iter().map(|n| (n.start_beat, n.pitch)).collect()
    }

    /// 書く先は凡例で選んだ対象。書けるクリップを開いていなければ、理由を出す。
    #[test]
    fn ステップ入力は凡例で選んだクリップへ書く() {
        let (mut app, [a, b]) = two_open_clips();
        app.handle_event(crate::app::AppEvent::SetPianoRollTargetClip(b));
        for pitch in [60, 62] {
            app.step_input_note_on(pitch, 100);
        }
        assert_eq!((step_notes(&app, a), step_notes(&app, b)), (vec![], vec![(0.0, 60), (1.0, 62)]));
        app.set_clip_selection(Vec::new());
        app.step_input_note_on(64, 100);
        assert!(app.ui_ephemeral.status_message.contains("クリップを開いていません"), "{}", app.ui_ephemeral.status_message);
    }

    /// 取り消すと書く所も戻り、やり直すと進む。
    #[test]
    fn ステップ入力を取り消すと_次に書く所も戻る() {
        let (mut app, [a, _]) = two_open_clips();
        let play = |app: &mut crate::app::AppData, pitch| {
            app.handle_event(crate::app::AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch, velocity: 100 });
            app.handle_event(crate::app::AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch });
        };
        for pitch in [60, 62, 64] {
            play(&mut app, pitch);
        }
        app.undo();
        app.undo();
        play(&mut app, 65);
        assert_eq!(step_notes(&app, a), [(0.0, 60), (1.0, 65)]);
        app.undo();
        app.redo();
        play(&mut app, 67);
        assert_eq!(step_notes(&app, a), [(0.0, 60), (1.0, 65), (2.0, 67)]);
        app.undo();
        app.undo();
        app.undo();
        assert_eq!(app.step_input_cursor(), Some((a, 0.0)));
    }

    /// 書いたノートを結合したり伸ばしたりしたら、その後ろから続ける。
    #[test]
    fn ステップ入力は_書いたノートのいまの終わりから続ける() {
        for join in [true, false] {
            let (mut app, [a, _]) = two_open_clips();
            for _ in 0..3 {
                app.step_input_note_on(60, 100);
            }
            app.edit_song(|song| {
                let content_id = song.clip_by_key(a).expect("clip").content_id;
                let Some(ClipContent::Midi(c)) = song.clip_contents.get_mut(&content_id) else { panic!("midi") };
                if join {
                    c.notes.truncate(1);
                    c.notes[0].duration_beats = 3.0;
                } else {
                    c.notes[2].duration_beats = 1.5;
                }
            });
            let end = if join { 3.0 } else { 3.5 };
            assert_eq!(app.step_input_cursor(), Some((a, end)), "結合 {join}");
        }
    }

    /// 書いたノートを割ったり前へ動かしたりしても、打ち終えた所から続ける。
    #[test]
    fn ステップ入力は_書き終えた所より前へ戻らない() {
        for split in [true, false] {
            let (mut app, [a, _]) = two_open_clips();
            for _ in 0..3 {
                app.step_input_note_on(60, 100);
            }
            app.edit_song(|song| {
                let content_id = song.clip_by_key(a).expect("clip").content_id;
                let Some(ClipContent::Midi(c)) = song.clip_contents.get_mut(&content_id) else { panic!("midi") };
                if split {
                    c.split_notes(|n| if n.start_beat == 2.0 { vec![2.5] } else { Vec::new() }, 0.0);
                    assert_eq!(c.notes.len(), 4, "前提: 割れた");
                } else {
                    c.notes[2].start_beat = 0.5;
                }
            });
            assert_eq!(app.step_input_cursor(), Some((a, 3.0)), "分割 {split}");
        }
    }

    /// 書いたノートを消して別の音を打ち、どちらも取り消すと、戻ったノートの後ろから続ける。
    #[test]
    fn ステップ入力は_取り消して戻ったノートの後ろから続ける() {
        let (mut app, [a, _]) = two_open_clips();
        app.step_input_note_on(60, 100);
        app.step_input_note_on(62, 100);
        app.edit_song(|song| {
            let content_id = song.clip_by_key(a).expect("clip").content_id;
            let Some(ClipContent::Midi(c)) = song.clip_contents.get_mut(&content_id) else { panic!("midi") };
            c.notes.truncate(1);
        });
        app.step_input_note_on(64, 100);
        app.undo();
        app.undo();
        assert_eq!(step_notes(&app, a), [(0.0, 60), (1.0, 62)]);
        assert_eq!(app.step_input_cursor(), Some((a, 2.0)));
    }

    /// 同じ演奏が 2 つの MIDI 入力から届いても、1 つだけ書く。
    #[test]
    fn 二つの入力から届いた同じ音は_1_つだけ書く() {
        let (mut app, [a, _]) = two_open_clips();
        for pitch in [60, 60, 62, 62] {
            app.handle_event(crate::app::AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch, velocity: 100 });
        }
        assert_eq!(step_notes(&app, a), [(0.0, 60), (1.0, 62)]);
    }
}
