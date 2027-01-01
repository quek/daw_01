//! handler::clip_events — クリップの中身 (音声 / 画像の event・字幕) と fade の編集 + フォントピッカー。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::launcher_time::RowTimeline;
use crate::note_ops::{NoteLookup, edit_notes};
use crate::state::inspector_view::ClipBandKind;
use crate::text_compose::{ActiveTextFrame, active_text_sources_at};
use common::model::{ClipContent, EVENT_GAIN_DB, EventFade};

impl AppData {
    /// `target` clip の `reversed` 値を読む (Inspector の欄と同じ片から)。 audio でない / 見えている event が無いなら
    /// `false`。 メニューの toggle 用。
    pub(crate) fn is_clip_audio_event_reversed(&self, target: ClipKey) -> bool {
        self.audio_first_event(target, |e| e.reversed).unwrap_or(false)
    }

    /// `AudioEvent.reversed` を更新 (`docs/plan_audio_clip.md` §3.8)。
    /// audio_editor で event を選択中ならその event、 さもなくば窓に見えている片
    /// (ひと続きは 1 つの take として逆にする、`handler::clip_window`)。 聞こえる立ち上がりが変わるので、切れ目のある音は
    /// 探し直す。
    ///
    /// 端を縮めたクリップでは、先に窓の端で切って、見えている所だけを裏返す (隠した所の音が見えている所へ来ない)。
    pub(crate) fn set_clip_audio_event_reversed(&mut self, targets: &[ClipKey], reversed: bool) {
        for &key in targets {
            self.cut_at_audio_range(key, |e| e.reversed != reversed);
        }
        let turns = |&key: &ClipKey| {
            let (content, events) = self.audio_edit_targets(key)?;
            let all = self.cur.song_doc.song().clip_contents.get(&content)?.audio_events()?;
            Some(events.iter().any(|&i| all[i].reversed != reversed))
        };
        let turned: Vec<ClipKey> = targets.iter().copied().filter(|key| turns(key) == Some(true)).collect();
        self.edit_song_checked(|song| song.cut_audio_at_windows(&turned));
        if self.mutate_audio_event_mapping(targets, |e| e.reversed != reversed, |e| e.reversed = reversed) {
            for &target in targets {
                self.detect_onsets_for_clip(target, |e| !e.onsets.is_empty());
            }
        }
    }

    /// `targets` の clip が **全て** muted なら `true` (空なら `false`)。`q` の
    /// toggle 方向決定用 (全 muted → unmute、 1 つでも非 muted → 全 mute)。
    pub fn all_clips_muted(&self, targets: &[ClipKey]) -> bool {
        !targets.is_empty()
            && targets.iter().all(|t| {
                self.cur.song_doc.song()
                    .track_by_id(t.track_id)
                    .and_then(|tr| tr.clip_by_id(t.clip_id))
                    .is_some_and(|c| c.muted)
            })
    }

    /// `notes` が **全て** muted なら `true` (空 / 消えたノートが混ざれば `false`)。
    /// `q` の note mute toggle 方向決定用 (複数クリップ跨ぎで判定)。
    pub fn all_notes_muted(&self, notes: &[NoteKey]) -> bool {
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        !notes.is_empty() && notes.iter().all(|&key| lookup.get(key).is_some_and(|n| n.note.muted))
    }

    /// clip-level mute (`Clip.muted`) を設定する。MIDI / audio / video / image /
    /// 字幕 / 歌唱すべての content type 共通の単一 SSoT。`q` ショートカット (`SetClipsMuted`)、
    /// インスペクタのクリップの帯の「ミュート」(`DiscreteClipEdit::Muted`、全種類で 1 本)、単発の
    /// `SetClipMuted` event がすべてここを経由する。変更があれば
    /// `flush_song_sync` で daw_audio へ LoadSong flush し、再生・書き出しに反映する
    /// (is_dirty もそこで立つ)。
    pub(crate) fn set_clip_muted(&mut self, target: ClipKey, muted: bool) {
        self.edit_song_checked(|song| {
            if let Some(track) = song.track_by_id_mut(target.track_id)
                && let Some(clip) = track.clip_by_id_mut(target.clip_id)
                && clip.muted != muted
            {
                clip.muted = muted;
                true
            } else {
                false
            }
        });
    }

    /// `notes` の `Note.muted` を一括設定する。linked clip は content (= notes) を共有するので
    /// mute も linked clip 間で共有される。変更は edit_song の epoch bump を runner の
    /// frame flush が host へ LoadSong する (sequencer が muted note を skip して再生・
    /// 書き出しから除外)。
    pub(crate) fn set_notes_muted(&mut self, notes: &[NoteKey], muted: bool) {
        // 所属クリップごとに分配し、各クリップの
        // 当該 note の mute を設定する (locked クリップは for_each_note_clip_group が除外)。
        self.for_each_note_clip_group(
            notes.iter().map(|&key| (key, ())),
            |app, r, items| {
                app.edit_song_checked(|song| {
                    let Some(clip_notes) =
                        song.notes_in_clip_mut(r)
                    else {
                        return false;
                    };
                    let mut c = false;
                    edit_notes(clip_notes, items, |n, ()| {
                        c |= n.muted != muted;
                        n.muted = muted;
                    });
                    c
                });
            },
        );
    }

    /// `AudioEvent.stretch_mode` を更新。 `compile_audio_schedule` が
    /// 次の LoadSong で再 compile し、 Repitch の場合は pitch_ratio の
    /// 再計算が走る。 Phase 1 で再生に効くのは Raw / Repitch のみ。
    pub(crate) fn set_clip_audio_event_stretch_mode(
        &mut self,
        targets: &[ClipKey],
        mode: common::model::StretchMode,
    ) {
        self.mutate_audio_event_mapping(targets, |e| e.stretch_mode != mode, |e| e.stretch_mode = mode);
        // B1 (r.md #8): Slice へ切替時、 onsets 未検出の event に transient 検出を
        // 走らせ slice の trigger 位置を埋める (検出済 / 非 Slice は何もしない)。
        if mode == common::model::StretchMode::Slice {
            for &target in targets {
                self.detect_onsets_for_clip(target, |e| e.onsets.is_empty());
            }
        }
    }

    /// B12 (r.md #8): 選択 audio clip の transient を検出し beat grid (16th) に snap
    /// した warp markers を生成する (auto-warp、 Ableton 流)。 onset は B1 と同じ
    /// `detect_onsets`、 grid 整列は純関数 `warp_markers_from_onsets`。 warp が効くよう
    /// 該当 event を `Stretch` mode に切替える。 transient が無い event は触らない。 OFF-RT。 buffer 未 decode の event は skip。
    pub(crate) fn auto_warp_clip(&mut self, target: ClipKey) {
        let Some(mut found) = self.warp_to_grid(target) else { return };
        if found.is_empty() {
            self.ui_ephemeral.status_message = "Auto-Warp: 0 event を beat grid に整列".to_string();
            return;
        }
        // 範囲の端で切ったら、片の番号が変わるので求め直す。
        if self.audio_range().is_some_and(|(key, span)| key == target && self.cur.song_doc.song().audio_span_crosses(key, span)) {
            self.cut_at_audio_range(target, |_| true);
            found = self.warp_to_grid(target).unwrap_or_default();
        }

        // 書き戻し (warp 有効な take は Stretch mode へ) + engine 再 sync。
        let warped = found.len();
        let changed = self.edit_song(move |song| {
            let content = song.clip_by_key(target).map(|c| c.content_id).and_then(|id| song.clip_contents.get_mut(&id));
            let Some(common::model::ClipContent::Audio(a)) = content else {
                return false;
            };
            for (run, markers) in found {
                common::model::edit_run(&mut a.events, &run, |ev| {
                    ev.stretch_mode = common::model::StretchMode::Stretch;
                    ev.beat_markers = markers;
                });
            }
            true
        });
        if changed == Some(true) {
            self.ui_ephemeral.status_message = format!("Auto-Warp: {warped} event を beat grid に整列");
        }
    }

    /// 編集が効く片のひと続きごとの、立ち上がりを拍の格子に揃える warp marker (立ち上がりの無いひと続きは入らない)。
    /// 調べられる音が無ければ `None`。
    #[allow(clippy::type_complexity)]
    fn warp_to_grid(&self, target: ClipKey) -> Option<Vec<(Vec<usize>, Vec<common::model::BeatMarker>)>> {
        let (content_id, targets) = self.audio_edit_targets(target)?;
        let mut found = Vec::new();
        let mut heard = false;
        // warp marker の拍は take の座標なので、ひと続きの片には take 全体で 1 組を掛けて片同士で揃える。
        for (run, e) in self.audio_runs(content_id, &targets)? {
            let Some(buf) = self.cur.media.audio_source_cache.get(e.source_id) else {
                continue;
            };
            let (start, end, length_beats) = (e.source_start_frames, e.source_end_frames, e.take_length_beats());
            let source_len = end.saturating_sub(start);
            let mono = buf.downmix_mono(start.min(buf.frames) as usize, end.min(buf.frames) as usize);
            if mono.is_empty() || source_len == 0 || length_beats <= 0.0 {
                continue;
            }
            let onsets = common::onset::detect_onsets(&mono, buf.sample_rate, 0.5);
            let markers = common::audio_render::warp_markers_from_onsets(&onsets, start, source_len, length_beats, 4);
            heard = true;
            // anchor 2 件のみ = transient 無し → いまの並びのまま (テンポの動く所で録った音の印も消さない)。
            if markers.len() > 2 {
                found.push((run, markers));
            }
        }
        heard.then_some(found)
    }

    /// content `content_id` の audio event `targets` を、窓の中でひと続きの片ごとに (index 列, つないだ event)。
    fn audio_runs(
        &self,
        content_id: common::model::ContentId,
        targets: &[usize],
    ) -> Option<Vec<(Vec<usize>, common::model::AudioEvent)>> {
        let events = self.cur.song_doc.song().clip_contents.get(&content_id)?.audio_events()?;
        Some(
            common::model::piece_runs(events, targets)
                .into_iter()
                .filter_map(|run| common::model::joined_run(events, &run).map(|e| (run, e)))
                .collect(),
        )
    }

    /// B1 (r.md #8): Slice 切替時に GUI decoded buffer から transient を検出して
    /// `AudioEvent.onsets` (= slice trigger 位置、 `slice_sample_at` の contract に一致) を埋める。 探すのは `wants` の
    /// event だけ (Slice 切替では、前に見つけた切れ目を残す)。 OFF-RT (buffer を 1 回
    /// scan)。 buffer 未 decode の event は skip (= 空 onsets で Raw 等価のまま)。
    fn detect_onsets_for_clip(&mut self, target: ClipKey, wants: impl Fn(&common::model::AudioEvent) -> bool) {
        let Some((content_id, targets)) = self.audio_edit_targets(target) else {
            return;
        };
        // Phase A: 検出対象のひと続きの片と source range を集める (immutable borrow)。
        let Some(runs) = self.audio_runs(content_id, &targets) else {
            return;
        };

        // Phase B: decoded buffer を mono downmix して OFF-RT 検出。
        let mut results: Vec<(Vec<usize>, Vec<u64>)> = Vec::new();
        for (run, e) in runs.into_iter().filter(|(_, e)| wants(e)) {
            if let Some(onsets) = self.heard_onsets(&e) {
                results.push((run, onsets));
            }
        }
        if results.is_empty() {
            return;
        }

        // Phase C: onsets を書き戻し audio engine へ再 sync (mutable borrow)。
        let _ = self.edit_song(move |song| {
            if let Some(common::model::ClipContent::Audio(a)) = song.clip_contents.get_mut(&content_id) {
                for (run, onsets) in results {
                    common::model::edit_run(&mut a.events, &run, |e| e.onsets = onsets);
                }
            }
        });
    }

    /// `e` の素材の窓を、鳴らす向きに読んだときの立ち上がり (読み始めからの frame)。 buffer 未 decode なら `None`。
    fn heard_onsets(&self, e: &common::model::AudioEvent) -> Option<Vec<u64>> {
        let buf = self.cur.media.audio_source_cache.get(e.source_id)?;
        let mut mono = buf.downmix_mono(
            e.source_start_frames.min(buf.frames) as usize,
            e.source_end_frames.min(buf.frames) as usize,
        );
        if e.reversed {
            mono.reverse();
        }
        (!mono.is_empty()).then(|| common::onset::detect_onsets(&mono, buf.sample_rate, 0.5))
    }

    pub(crate) fn set_clip_audio_event_gain_db(&mut self, target: ClipKey, gain_db: f32) {
        let gain_db = gain_db.clamp(*EVENT_GAIN_DB.start(), *EVENT_GAIN_DB.end());
        self.mutate_audio_events_in_clip(target, |e| e.gain_db = gain_db);
    }

    pub(crate) fn set_clip_audio_event_pan(&mut self, target: ClipKey, pan: f32) {
        let pan = pan.clamp(-1.0, 1.0);
        self.mutate_audio_events_in_clip(target, |e| e.pan = pan);
    }

    pub(crate) fn set_clip_audio_event_pitch_semitones(&mut self, targets: &[ClipKey], semitones: f32) {
        // 範囲の SSoT は `common::model::PITCH_SEMITONES_LIMIT`
        // (inspector の range / 貼り付け sanitize も同じ定数を引く)。
        let semitones =
            common::model::clamp_semitones(semitones, common::model::PITCH_SEMITONES_LIMIT);
        self.mutate_audio_event_mapping(
            targets,
            |e| e.pitch_semitones != semitones,
            |e| e.pitch_semitones = semitones,
        );
    }

    /// r.md #40: スペクトル包絡 (フォルマント) の移調量。 `0` の意味は
    /// stretch mode で変わる (`common::model::AudioEvent::formant_semitones` の表)。
    pub(crate) fn set_clip_audio_event_formant_semitones(
        &mut self,
        target: ClipKey,
        semitones: f32,
    ) {
        let semitones =
            common::model::clamp_semitones(semitones, common::model::FORMANT_SEMITONES_LIMIT);
        self.mutate_audio_events_in_clip(target, |e| e.formant_semitones = semitones);
    }

    /// r.md #38: クリップの **fade 1 つ** を content 種別に依らず書き換える ([`common::model::Song::set_clip_fade`]。
    /// 音声 / 映像 / 画像は `target.event` を含む窓の中のひと続き、字幕はクリップの窓)。
    pub(crate) fn edit_run_fade(&mut self, target: ClipEventRef, f: impl Fn(EventFade) -> EventFade) {
        self.edit_song_checked(|song| song.set_clip_fade(target.clip, target.event as usize, f));
    }

    /// 種類 `kind` の帯のフェードの欄から: クリップ `target` の fade を `f` で書き換える
    /// ([`common::model::Song::edit_clip_fades`])。 音声 / 画像は編集が効く片のひと続きごと、字幕はクリップの窓に 1 つ。
    /// 宛先には選んでいるクリップが全部来るので、`kind` でないものには効かせない (帯の「… だけに効く」)。
    pub(crate) fn edit_clip_fades(&mut self, target: ClipKey, kind: ClipBandKind, f: impl Fn(EventFade) -> EventFade) {
        let targets = match kind {
            ClipBandKind::Audio => {
                if self.audio_range_fades(target).iter().any(|fade| f(*fade) != *fade) {
                    self.cut_at_audio_range(target, |_| true);
                }
                self.audio_edit_targets(target).map(|(_, targets)| targets)
            }
            ClipBandKind::Image => self.clip_shown_targets(target, ClipContent::image_events).map(|(_, targets)| targets),
            ClipBandKind::Text => self.clip_text(target).map(|_| Vec::new()),
            // フェードの欄の無い種類。
            ClipBandKind::Midi | ClipBandKind::Video | ClipBandKind::Automation => None,
        };
        if let Some(targets) = targets {
            self.edit_song_checked(|song| song.edit_clip_fades(target, &targets, f));
        }
    }

    // -------- Image event editors (`docs/plan_image_overlay.md` §4 P4) ----

    /// discrete トグル/ドロップダウンを選択全クリップへ一括適用。
    /// 1 イベント = 1 undo snapshot (is_undoable)、 ここで per-clip setter を
    /// ループする。 各 setter は variant-safe なので種別違いは no-op。
    pub(crate) fn broadcast_discrete_clip_edit(&mut self, targets: &[ClipKey], edit: DiscreteClipEdit) {
        // 時間写像を変える編集は、全部のクリップを 1 度に。
        match edit {
            DiscreteClipEdit::Reversed(v) => return self.set_clip_audio_event_reversed(targets, v),
            DiscreteClipEdit::StretchMode(m) => return self.set_clip_audio_event_stretch_mode(targets, m),
            _ => {}
        }
        for &t in targets {
            match edit {
                // inspector の "Mute" トグルも clip-level `Clip.muted` に一本化。
                DiscreteClipEdit::Muted(v) => self.set_clip_muted(t, v),
                DiscreteClipEdit::Reversed(_) | DiscreteClipEdit::StretchMode(_) => {}
                DiscreteClipEdit::FadeCurve(kind, edge, c) => self.edit_clip_fades(t, kind, |f| f.with_curve(edge, c)),
                DiscreteClipEdit::ImageNativeAspect => self.restore_clip_image_aspect(t),
                DiscreteClipEdit::ImageFlipH(v) => self.set_clip_image_event_flip_h(t, v),
                DiscreteClipEdit::ImageFlipV(v) => self.set_clip_image_event_flip_v(t, v),
                DiscreteClipEdit::TextAlign(a) => self.mutate_clip_text(t, |text| text.align = a),
            }
        }
    }

    /// 幅 / 高さを `value` にし、もう片方も同じ倍率で変える。どちらかが 0..1 を外れる倍率にはしない。
    /// 大きさが潰れていて (0) 比率の分からない画像は、`axis` だけを変える。
    pub(crate) fn scale_clip_image(&mut self, target: ClipKey, axis: crate::event::ImageAxis, value: f32) {
        self.mutate_image_events_in_clip(target, |e| {
            let (w, h) = (e.w, e.h);
            let side = match axis {
                crate::event::ImageAxis::Width => &mut e.w,
                crate::event::ImageAxis::Height => &mut e.h,
            };
            if w <= 0.0 || h <= 0.0 {
                *side = value.clamp(0.0, 1.0);
                return;
            }
            let scale = (value / *side).max(crate::placement_edit::min_scale(w, h)).min(1.0 / w.max(h));
            (e.w, e.h) = (w * scale, h * scale);
        });
    }

    /// 高さを、今の幅に対する画像本来の縦横比に合わせる (画面からはみ出すなら幅ごと縮める)。中心は動かさない。
    pub(crate) fn restore_clip_image_aspect(&mut self, target: ClipKey) {
        let song = self.cur.song_doc.song();
        let res = song.video_resolution;
        let sizes: std::collections::HashMap<_, _> =
            song.media.image_sources.iter().map(|(id, s)| (*id, (s.width, s.height))).collect();
        self.mutate_image_events_in_clip(target, |e| {
            let Some(&size) = sizes.get(&e.source_id) else { return };
            // 画面に収めた形 = 元の縦横比での (幅, 高さ)。それを今の幅へ揃える。
            let (_, _, fit_w, fit_h) = crate::aspect_fit::image_box(res, size);
            let scale = if e.w > 0.0 { (e.w / fit_w).min(1.0 / fit_w.max(fit_h)) } else { 1.0 };
            let (w, h) = (fit_w * scale, fit_h * scale);
            e.x = (e.x + (e.w - w) * 0.5).clamp(0.0, 1.0 - w);
            e.y = (e.y + (e.h - h) * 0.5).clamp(0.0, 1.0 - h);
            (e.w, e.h) = (w, h);
        });
    }

    /// r.md #98: 左右反転。 image clip 以外は `mutate_image_events_in_clip` が no-op。
    pub(crate) fn set_clip_image_event_flip_h(&mut self, target: ClipKey, value: bool) {
        self.mutate_image_events_in_clip(target, |e| e.flip_h = value);
    }

    /// r.md #98: 上下反転。 `set_clip_image_event_flip_h` と同じ。
    pub(crate) fn set_clip_image_event_flip_v(&mut self, target: ClipKey, value: bool) {
        self.mutate_image_events_in_clip(target, |e| e.flip_v = value);
    }

    /// 字幕クリップ `target` の字幕 (文と見た目) を `f` で書き換える。 枠の drag / Inspector / font picker /
    /// 改名のどれもここを通り、値が変わらなければ履歴にも dirty にも残さない。 content を共有するリンクした
    /// クリップには一緒に効く (fade と「ここから読む」はクリップごと)。
    pub(crate) fn mutate_clip_text(&mut self, target: ClipKey, f: impl FnOnce(&mut common::model::TextContent)) {
        let Some(content_id) = self.cur.song_doc.song().clip_by_key(target).map(|c| c.content_id) else {
            return;
        };
        self.edit_song_checked(|song| {
            let Some(text) = song.clip_contents.get_mut(&content_id).and_then(|c| c.text_mut()) else {
                return false;
            };
            let before = text.clone();
            f(text);
            *text != before
        });
    }

    /// 字幕クリップ `clip` が **頭から読み上げる** か (`Some(true)`)、前の片の読み上げの続きで読まないか
    /// ([`common::model::Clip::continuation`]、`Some(false)`)。 声にする文を持たないクリップ (字幕でない・本文が空・歌詞を
    /// 映す字幕) は `None`。 アレンジの「続き」の印と Inspector の「ここから読む」が同じこれを読む。
    pub fn clip_text_reads(&self, clip: ClipKey) -> Option<bool> {
        let clip = self.cur.song_doc.song().clip_by_key(clip)?;
        self.clip_text_of(clip).filter(|t| t.is_speakable()).map(|_| !clip.continuation)
    }

    /// 「ここから読む」 (`AppEvent::SetClipTextReads`): 字幕クリップ `clip` を、頭から読み上げる (`reads = true`) /
    /// 前の片の続きで読まない (`false`) にする。 ノートの歌詞を「ー」と書き換えられるのと同じ対称性で、分割の片に
    /// 限らずどの字幕にも効く。 読み上げの一覧と口パクの送り直しは、編集で epoch が進んだフレームの `flush_song_sync` が
    /// 担う。
    pub(crate) fn set_clip_text_reads(&mut self, clip: ClipKey, reads: bool) {
        if self.clip_text_reads(clip).is_none_or(|now| now == reads) {
            return;
        }
        self.edit_song(|song| {
            if let Some(c) = song.clip_by_key_mut(clip) {
                c.continuation = !reads;
            }
        });
    }

    pub(crate) fn set_clip_text_content(&mut self, target: ClipKey, value: String) {
        // 単一行 text のみ (`plan_text_overlay.md` §1.1)、 '\n' は除外。
        let value = value.replace(['\n', '\r'], " ");
        // (talk) Text は VOICEVOX トラックでは読み上げ原稿。新テキストでの再合成と口パクの再生成は、
        // 編集で epoch が進んだフレームの `flush_song_sync` が担う。
        self.mutate_clip_text(target, |t| t.text = value);
    }

    // -------- Font picker (`docs/plan_font_picker.md`) ---------

    /// 選んでいる字幕全部の書体を選ぶピッカーを開く (字幕を選んでいなければ開かない)。
    pub(crate) fn open_font_picker(&mut self) {
        let targets: Vec<ClipKey> =
            self.inspector_target_refs().into_iter().filter(|&key| self.clip_text(key).is_some()).collect();
        if targets.is_empty() {
            return;
        }
        self.cur.peph.font_picker = Some(FontPickerState { targets, ..FontPickerState::default() });
        self.refresh_font_picker_visible();
        // システムフォント列挙は重い (~20-860ms) ので background で 1 度だけ。
        if self.ui_ephemeral.font_picker_families.is_empty() && !self.ui_ephemeral.font_picker_loading {
            self.begin_font_load();
        }
    }

    pub(crate) fn begin_font_load(&mut self) {
        self.ui_ephemeral.font_picker_loading = true;
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            let families = daw_ui_core::available_font_families();
            proxy.send(AppEvent::FontFamiliesLoaded(families));
        });
    }

    pub(crate) fn on_font_families_loaded(&mut self, families: Vec<String>) {
        self.ui_ephemeral.font_picker_families = families.into_iter().map(Into::into).collect();
        self.ui_ephemeral.font_picker_loading = false;
        self.refresh_font_picker_visible();
    }

    pub(crate) fn set_font_picker_query(&mut self, query: String) {
        if let Some(picker) = &mut self.cur.peph.font_picker {
            picker.query = query;
            self.refresh_font_picker_visible();
        }
    }

    /// 一覧を絞り込み直す。検索中は先頭の行を選び、そうでなければ何も選んでいない状態に戻す。
    fn refresh_font_picker_visible(&mut self) {
        let Some(picker) = &mut self.cur.peph.font_picker else {
            return;
        };
        let families = &self.ui_ephemeral.font_picker_families;
        let query = picker.query.trim();
        picker.visible = if query.is_empty() {
            std::iter::once("".into()).chain(families.iter().cloned()).collect()
        } else {
            crate::fuzzy::search(families, query, |f| [f]).into_iter().cloned().collect()
        };
        picker.cursor = (!query.is_empty() && !picker.visible.is_empty()).then_some(0);
        picker.reveal = true;
    }

    /// フォントピッカーで強調する行: 選んだ行、まだ選んでいなければ対象の先頭の字幕がいま使っている書体の行
    /// (一覧に無ければ `None`)。
    pub fn font_picker_row(&self) -> Option<usize> {
        let picker = self.cur.peph.font_picker.as_ref()?;
        picker.cursor.or_else(|| {
            let current = self.clip_text(*picker.targets.first()?)?.font_family.as_str();
            picker.visible.iter().position(|f| **f == *current)
        })
    }

    pub(crate) fn move_font_picker_cursor(&mut self, delta: i32) {
        let row = self.font_picker_row();
        if row.is_none() && self.ui_ephemeral.font_picker_loading {
            return; // いまの書体の行がまだ並んでいない
        }
        if let Some(picker) = &mut self.cur.peph.font_picker
            && let Some(last) = picker.visible.len().checked_sub(1)
        {
            // 強調している行が無ければ、先頭の行から始める。
            picker.cursor = Some(row.map_or(0, |row| row.saturating_add_signed(delta as isize).min(last)));
            picker.reveal = true;
        }
    }

    /// マウスが乗った行 `family` を選ぶ。行の番号で受けないのは、同じフレームの検索で一覧が変わっていることがあるため。
    pub(crate) fn hover_font_in_picker(&mut self, family: &str) {
        if let Some(picker) = &mut self.cur.peph.font_picker
            && let Some(row) = picker.visible.iter().position(|f| **f == *family)
        {
            picker.cursor = Some(row);
        }
    }

    /// Enter: 選んだ行で確定する。まだ選んでいなければ書体を変えずに閉じ、検索に当たるものが無ければ何もしない。
    pub(crate) fn accept_font_picker(&mut self) {
        let Some(picker) = &self.cur.peph.font_picker else {
            return;
        };
        if let Some(family) = picker.preview().cloned() {
            self.commit_font_from_picker(&family);
        } else if !picker.visible.is_empty() {
            self.cur.peph.font_picker = None;
        }
    }

    /// 行の確定: 対象の字幕全部をその書体にして閉じる (1 undo step)。
    pub(crate) fn commit_font_from_picker(&mut self, family: &str) {
        for key in self.cur.peph.font_picker.take().map_or_else(Vec::new, |p| p.targets) {
            self.mutate_clip_text(key, |t| t.font_family = family.to_string());
        }
    }

    /// `rows` の時刻に画面へ出す字幕。 フォントピッカーで辿っている書体は、ここで対象の字幕 (と、中身を共有していて確定で
    /// 一緒に変わる字幕) にだけ仮に差し替える。
    pub fn shown_texts(&self, rows: &RowTimeline<'_>) -> Vec<ActiveTextFrame> {
        let mods = self.cur.transport.live.mod_plane.as_ref();
        let song = self.cur.song_doc.song();
        let mut frames = active_text_sources_at(song, rows, mods);
        if let Some(picker) = &self.cur.peph.font_picker
            && let Some(family) = picker.preview()
        {
            let content_id = |key: ClipKey| song.clip_by_key(key).map(|c| c.content_id);
            let changing: Vec<_> = picker.targets.iter().filter_map(|&key| content_id(key)).collect();
            for f in &mut frames {
                let key = ClipKey { track_id: f.owning_track_id, clip_id: f.clip_id };
                if content_id(key).is_some_and(|id| changing.contains(&id)) {
                    f.font_family = family.clone();
                }
            }
        }
        frames
    }

    /// audio clip 判定。 `target` が指す clip が `ClipContent::Audio` か。
    /// MIDI / Vocal / 範囲外は false。 Audio Editor の open 判定で使う。
    pub fn is_audio_clip(&self, target: ClipKey) -> bool {
        matches!(self.cur.song_doc.song().content_by_key(target), Some(common::model::ClipContent::Audio(_)))
    }

    /// ピアノロール対象 (= MIDI content) クリップか。歌唱 (VOICEVOX) クリップも
    /// MIDI content なので true (歌詞付き note としてピアノロールに出る)。範囲外 / 非 MIDI は false。
    pub fn is_midi_clip(&self, target: ClipKey) -> bool {
        matches!(self.cur.song_doc.song().content_by_key(target), Some(common::model::ClipContent::Midi(_)))
    }

}
