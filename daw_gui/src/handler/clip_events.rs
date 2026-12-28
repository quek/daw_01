//! handler::clip_events — クリップの中身 (音声 / 画像の event・字幕) と fade の編集 + フォントピッカー。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::launcher_time::RowTimeline;
use crate::state::inspector_view::ClipBandKind;
use crate::text_compose::{ActiveTextFrame, active_text_sources_at};
use common::model::{EventFade, TimedEvent};

impl AppData {
    /// `target` clip の編集が効く最初の片の `reversed` 値を読む (`handler::clip_window`)。 audio で
    /// ない / 見えている event が無いなら `false`。 メニューの toggle 用。
    pub(crate) fn is_clip_audio_event_reversed(&self, target: ClipKey) -> bool {
        self.audio_edit_targets(target)
            .and_then(|t| self.clip_edit_anchor(t, common::model::ClipContent::audio_events, None))
            .is_some_and(|(e, _)| e.reversed)
    }

    /// `AudioEvent.reversed` を更新 (`docs/plan_audio_clip.md` §3.8)。
    /// audio_editor で event を選択中ならその event、 さもなくば窓に見えている片
    /// (ひと続きは 1 つの take として逆にする、`handler::clip_window`)。
    pub(crate) fn set_clip_audio_event_reversed(&mut self, target: ClipKey, reversed: bool) {
        self.mutate_audio_event_mapping_in_clip(target, |e| e.reversed != reversed, |e| e.reversed = reversed);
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

    /// clip 内 `notes` (index) が **全て** muted なら `true` (空 / 非 MIDI は `false`)。
    /// `q` の note mute toggle 方向決定用。
    pub fn all_notes_muted(&self, notes: &[u32]) -> bool {
        // `notes` は packed note id。各 id を所属クリップへ decode し、 そのクリップの
        // 当該 note が muted か見る (toggle 方向 = 「全部 muted なら unmute」 を複数クリップ跨ぎで判定)。
        if notes.is_empty() {
            return false;
        }
        let shown = self.shown_pianoroll_clips();
        notes.iter().all(|&id| {
            let Some((r, local)) = Self::decode_note_id_in(&shown, id) else {
                return false;
            };
            self.cur.song_doc.song()
                .track_by_id(r.track_id)
                .and_then(|t| t.clip_by_id(r.clip_id))
                .and_then(|c| self.cur.song_doc.song().clip_notes(c).get(local).map(|n| n.muted))
                .unwrap_or(false)
        })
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

    /// clip の `ClipContent::Midi` 内 note (index 指定) の `Note.muted` を一括設定する。
    /// `selected_notes` と同じ index 空間。linked clip は content (= notes) を共有するので
    /// mute も linked clip 間で共有される。変更は edit_song の epoch bump を runner の
    /// frame flush が host へ LoadSong する (sequencer が muted note を skip して再生・
    /// 書き出しから除外)。
    pub(crate) fn set_notes_muted(&mut self, notes: &[u32], muted: bool) {
        // `notes` は packed note id。所属クリップごとに分配し、各クリップの
        // 当該 note の mute を設定する (locked クリップは for_each_note_clip_group が除外)。
        self.for_each_note_clip_group(
            notes.iter().map(|&id| (id, ())),
            |app, _slot, r, items| {
                app.edit_song_checked(|song| {
                    let Some(clip_notes) =
                        song.notes_in_clip_mut(r)
                    else {
                        return false;
                    };
                    let mut c = false;
                    for &(local, ()) in items {
                        if let Some(n) = clip_notes.get_mut(local)
                            && n.muted != muted
                        {
                            n.muted = muted;
                            c = true;
                        }
                    }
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
        target: ClipKey,
        mode: common::model::StretchMode,
    ) {
        self.mutate_audio_event_mapping_in_clip(target, |e| e.stretch_mode != mode, |e| e.stretch_mode = mode);
        // B1 (r.md #8): Slice へ切替時、 onsets 未検出の event に transient 検出を
        // 走らせ slice の trigger 位置を埋める (検出済 / 非 Slice は何もしない)。
        if mode == common::model::StretchMode::Slice {
            self.detect_onsets_for_clip(target);
        }
    }

    /// B12 (r.md #8): 選択 audio clip の transient を検出し beat grid (16th) に snap
    /// した warp markers を生成する (auto-warp、 Ableton 流)。 onset は B1 と同じ
    /// `detect_onsets`、 grid 整列は純関数 `warp_markers_from_onsets`。 warp が効くよう
    /// 該当 event を `Stretch` mode に切替える。 transient が無い event は markers 空
    /// (= uniform stretch のまま)。 OFF-RT。 buffer 未 decode の event は skip。
    pub(crate) fn auto_warp_clip(&mut self, target: ClipKey) {
        let Some((content_id, targets)) = self.audio_edit_targets(target) else {
            return;
        };
        // Phase A: 窓の中でひと続きの片ごとに、source range + **take** の配置 beat 長 (immutable borrow)。
        // warp marker の拍は take の座標なので、ひと続きの片には take 全体で 1 組を掛けて片同士で揃える。
        let Some(runs) = self.audio_runs(content_id, &targets) else {
            return;
        };

        // Phase B: onset 検出 → grid snap warp markers (OFF-RT)。
        let mut results: Vec<(Vec<usize>, Vec<common::model::BeatMarker>)> = Vec::new();
        for (run, e) in runs {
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
            // anchor 2 件のみ = transient 無し → 空で uniform stretch を維持。
            results.push((run, if markers.len() > 2 { markers } else { Vec::new() }));
        }
        if results.is_empty() {
            return;
        }

        // Phase C: 書き戻し (warp 有効な take は Stretch mode へ) + engine 再 sync。
        let warped = results.iter().filter(|(_, m)| !m.is_empty()).count();
        let changed = self.edit_song(move |song| {
            let Some(common::model::ClipContent::Audio(a)) = song.clip_contents.get_mut(&content_id) else {
                return false;
            };
            for (run, markers) in results {
                common::model::edit_run(&mut a.events, &run, |ev| {
                    if !markers.is_empty() {
                        ev.stretch_mode = common::model::StretchMode::Stretch;
                    }
                    ev.beat_markers = markers;
                });
            }
            true
        });
        if changed == Some(true) {
            self.ui_ephemeral.status_message = format!("Auto-Warp: {warped} event を beat grid に整列");
        }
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
    /// `AudioEvent.onsets` (= slice trigger 位置、 `source_start_frames` 起点 0
    /// base、 `slice_sample_at` の contract に一致) を埋める。 既に onsets を持つ
    /// event は前回検出 / 将来の user 編集を尊重して skip。 OFF-RT (buffer を 1 回
    /// scan)。 buffer 未 decode の event は skip (= 空 onsets で Raw 等価のまま)。
    pub(crate) fn detect_onsets_for_clip(&mut self, target: ClipKey) {
        let Some((content_id, targets)) = self.audio_edit_targets(target) else {
            return;
        };
        // Phase A: 検出対象 (onsets 空) のひと続きの片と source range を集める (immutable borrow)。
        let Some(runs) = self.audio_runs(content_id, &targets) else {
            return;
        };

        // Phase B: decoded buffer を mono downmix して OFF-RT 検出。
        let mut results: Vec<(Vec<usize>, Vec<u64>)> = Vec::new();
        for (run, e) in runs.into_iter().filter(|(_, e)| e.onsets.is_empty()) {
            let Some(buf) = self.cur.media.audio_source_cache.get(e.source_id) else {
                continue;
            };
            let mono = buf.downmix_mono(
                e.source_start_frames.min(buf.frames) as usize,
                e.source_end_frames.min(buf.frames) as usize,
            );
            if mono.is_empty() {
                continue;
            }
            results.push((run, common::onset::detect_onsets(&mono, buf.sample_rate, 0.5)));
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

    pub(crate) fn set_clip_audio_event_gain_db(&mut self, target: ClipKey, gain_db: f32) {
        let gain_db = gain_db.clamp(-80.0, 24.0);
        self.mutate_audio_events_in_clip(target, |e| e.gain_db = gain_db);
    }

    pub(crate) fn set_clip_audio_event_pan(&mut self, target: ClipKey, pan: f32) {
        let pan = pan.clamp(-1.0, 1.0);
        self.mutate_audio_events_in_clip(target, |e| e.pan = pan);
    }

    pub(crate) fn set_clip_audio_event_pitch_semitones(&mut self, target: ClipKey, semitones: f32) {
        // 範囲の SSoT は `common::model::PITCH_SEMITONES_LIMIT`
        // (inspector の range / 貼り付け sanitize も同じ定数を引く)。
        let semitones =
            common::model::clamp_semitones(semitones, common::model::PITCH_SEMITONES_LIMIT);
        self.mutate_audio_event_mapping_in_clip(
            target,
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
    pub(crate) fn edit_run_fade(&mut self, target: ClipEventRef, f: impl FnOnce(EventFade) -> EventFade) {
        self.edit_song_checked(|song| song.set_clip_fade(target.clip, target.event as usize, f));
    }

    /// 種類 `kind` の帯のフェードの欄から: クリップ `target` の fade を `f` で書き換える。 音声 / 画像は編集が効く片の
    /// ひと続きごと、字幕はクリップの窓に 1 つ。 宛先には選んでいるクリップが全部来るので、`kind` でないものには
    /// 効かせない (帯の「… だけに効く」)。
    pub(crate) fn edit_clip_fades(&mut self, target: ClipKey, kind: ClipBandKind, f: impl Fn(EventFade) -> EventFade) {
        match kind {
            ClipBandKind::Audio => self.mutate_audio_events_in_clip(target, |e| e.set_fade(&f(e.fade()))),
            ClipBandKind::Image => self.mutate_image_events_in_clip(target, |e| e.set_fade(&f(e.fade()))),
            ClipBandKind::Text if self.clip_text(target).is_some() => {
                self.edit_run_fade(ClipEventRef { clip: target, event: 0 }, f);
            }
            // フェードの欄の無い種類。
            ClipBandKind::Text | ClipBandKind::Midi | ClipBandKind::Video | ClipBandKind::Automation => {}
        }
    }

    // -------- Image event editors (`docs/plan_image_overlay.md` §4 P4) ----

    pub(crate) fn set_clip_image_event_x(&mut self, target: ClipKey, value: f32) {
        let value = value.clamp(0.0, 1.0);
        self.mutate_image_events_in_clip(target, |e| e.x = value);
    }

    pub(crate) fn set_clip_image_event_y(&mut self, target: ClipKey, value: f32) {
        let value = value.clamp(0.0, 1.0);
        self.mutate_image_events_in_clip(target, |e| e.y = value);
    }

    pub(crate) fn set_clip_image_event_w(&mut self, target: ClipKey, value: f32) {
        let value = value.clamp(0.0, 1.0);
        self.mutate_image_events_in_clip(target, |e| e.w = value);
    }

    pub(crate) fn set_clip_image_event_h(&mut self, target: ClipKey, value: f32) {
        let value = value.clamp(0.0, 1.0);
        self.mutate_image_events_in_clip(target, |e| e.h = value);
    }

    /// discrete トグル/ドロップダウンを選択全クリップへ一括適用。
    /// 1 イベント = 1 undo snapshot (is_undoable)、 ここで per-clip setter を
    /// ループする。 各 setter は variant-safe なので種別違いは no-op。
    pub(crate) fn broadcast_discrete_clip_edit(&mut self, targets: &[ClipKey], edit: DiscreteClipEdit) {
        for &t in targets {
            match edit {
                DiscreteClipEdit::Reversed(v) => self.set_clip_audio_event_reversed(t, v),
                // inspector の "Mute" トグルも clip-level `Clip.muted` に一本化。
                DiscreteClipEdit::Muted(v) => self.set_clip_muted(t, v),
                DiscreteClipEdit::StretchMode(m) => {
                    self.set_clip_audio_event_stretch_mode(t, m);
                }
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
            let (_, _, fit_w, fit_h) = crate::app_types::aspect_fit_pip_rect(res, size);
            let scale = if e.w > 0.0 { (e.w / fit_w).min(1.0 / fit_w.max(fit_h)) } else { 1.0 };
            let (w, h) = (fit_w * scale, fit_h * scale);
            e.x = (e.x + (e.w - w) * 0.5).clamp(0.0, 1.0 - w);
            e.y = (e.y + (e.h - h) * 0.5).clamp(0.0, 1.0 - h);
            (e.w, e.h) = (w, h);
        });
    }

    pub(crate) fn set_clip_image_event_opacity(&mut self, target: ClipKey, value: f32) {
        let value = value.clamp(0.0, 1.0);
        self.mutate_image_events_in_clip(target, |e| e.opacity = value);
    }

    pub(crate) fn set_clip_image_event_rotation_radians(&mut self, target: ClipKey, value: f32) {
        // -π..=π で wrap して保存。 lane override 経由でも同じ wrap が
        // composite で適用される (= preview 表示は modulo 2π)。
        let two_pi = std::f32::consts::TAU;
        let wrapped =
            ((value + std::f32::consts::PI).rem_euclid(two_pi)) - std::f32::consts::PI;
        self.mutate_image_events_in_clip(target, |e| e.rotation_radians = wrapped);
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
        self.cur.peph.font_picker = Some(FontPickerState { targets, preview: None });
        self.ui_ephemeral.font_picker_query.clear();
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
        self.ui_ephemeral.font_picker_families = families;
        self.ui_ephemeral.font_picker_loading = false;
        self.refresh_font_picker_visible();
    }

    pub(crate) fn refresh_font_picker_visible(&mut self) {
        let query = self.ui_ephemeral.font_picker_query.trim();
        let mut visible: Vec<String> = Vec::new();
        // query が空のときだけ先頭に「デフォルト」行 (`""`) を出す。
        if query.is_empty() {
            visible.push(String::new());
            visible.extend(self.ui_ephemeral.font_picker_families.iter().cloned());
        } else {
            visible.extend(
                self.ui_ephemeral.font_picker_families
                    .iter()
                    .filter(|f| crate::fuzzy::subsequence_match(f, query))
                    .cloned(),
            );
        }
        self.ui_ephemeral.font_picker_visible = visible;
        self.ui_ephemeral.font_picker_cursor = 0;
    }

    pub(crate) fn move_font_picker_cursor(&mut self, delta: i32) {
        let len = self.ui_ephemeral.font_picker_visible.len();
        if len == 0 {
            return;
        }
        self.ui_ephemeral.font_picker_cursor =
            (self.ui_ephemeral.font_picker_cursor as i32 + delta).clamp(0, len as i32 - 1) as usize;
        self.preview_font_at_cursor();
    }

    pub(crate) fn hover_font_in_picker(&mut self, idx: usize) {
        // 既に cursor がそこなら no-op (= hover 中の毎フレーム連発を抑止)。
        if idx >= self.ui_ephemeral.font_picker_visible.len() || self.ui_ephemeral.font_picker_cursor == idx {
            return;
        }
        self.ui_ephemeral.font_picker_cursor = idx;
        self.preview_font_at_cursor();
    }

    fn preview_font_at_cursor(&mut self) {
        let family = self.ui_ephemeral.font_picker_visible.get(self.ui_ephemeral.font_picker_cursor);
        if let (Some(picker), Some(family)) = (self.cur.peph.font_picker.as_mut(), family) {
            picker.preview = Some(family.as_str().into());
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
        if let Some(FontPickerState { targets, preview: Some(family) }) = &self.cur.peph.font_picker {
            let content_id = |key: ClipKey| song.clip_by_key(key).map(|c| c.content_id);
            let changing: Vec<_> = targets.iter().filter_map(|&key| content_id(key)).collect();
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
