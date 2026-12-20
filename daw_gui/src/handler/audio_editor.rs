//! handler::audio_editor — Audio Editor の view + event 編集 + auto fade/crossfade
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use std::path::PathBuf;
use common::model::{AudioEvent, TimedEvent};
use crate::import_audio;

impl AppData {
    /// audio clip ダブルクリックで Audio Editor を開く。 `target` が
    /// 非 audio (MIDI / Vocal / 範囲外) なら silent no-op。 エディタの段を
    /// クリップのタブ (= 通常 Piano Roll、 audio_editor_clip is Some なら
    /// audio_editor view に切り替わる) で開く (Mixer はそのまま)。
    pub(crate) fn open_audio_editor(&mut self, target: ClipKey) {
        if !self.is_audio_clip(target) {
            return;
        }
        // 同じタブを取り合う Automation Editor とは排他。
        self.close_automation_editor();
        // 別 clip を開くときは前 clip の event 選択 (クリップ内 index) が stale に
        // なるので clear する (同 clip の再 open は選択を保持)。 = close / undo と同方針。
        if self.cur.peph.audio_editor_clip != Some(target) {
            self.set_audio_event_selection(&[]);
        }
        self.cur.peph.audio_editor_clip = Some(target);
        self.show_editor_tab(common::model::EditorTab::Clip);
        // per-clip 記憶。 初回 (entry 無し) のクリップだけ「全体表示」の初期 view を
        // 入れる。 既に記憶があればその view を復元 (= map をそのまま読む)。
        let Some(key) = self.live_clip_key(target) else { return };
        if !self.cur.view.audio_editor_views.contains_key(&key) {
            // r.md #44: view は content-local 軸なので、初期 view は clip の窓
            // (`[content_offset_beats, +length_beats)`) をそのまま全体表示する。
            let (start_beat, len_beats) = self
                .cur.song_doc.song()
                .track_by_id(target.track_id)
                .and_then(|t| t.clip_by_id(target.clip_id))
                .map_or((0.0, 0.0), |c| (c.content_offset_beats, c.length_beats));
            self.cur.view.audio_editor_views.insert(
                key,
                common::model::AudioEditorViewState {
                    start_beat,
                    len_beats: len_beats.max(0.0),
                },
            );
        }
    }

    pub(crate) fn close_audio_editor(&mut self) {
        // view 状態は `audio_editor_views` に残す (= 次回 open で復元)。
        self.cur.peph.audio_editor_clip = None;
        self.set_audio_event_selection(&[]);
        self.cur.peph.audio_editor_hover_beat_in_clip = None;
        // 面そのものが消えたので last-wins タグも降ろす。 残すと
        // 「閉じた audio editor の面」 を指したまま `edit_surface` が空判定で
        // 落ちるだけの死んだタグになり、 Delete が None に倒れて効かなくなる。
        if self.cur.selection.last_edit_select == Some(EditSurface::AudioEvents) {
            self.cur.selection.last_edit_select = None;
        }
    }

    /// Audio Editor の編集対象を指す **安定 `ClipKey`**。 track / clip の Vec が
    /// 詰まる編集の **直前** に退避しておき、 編集後に
    /// [`Self::reanchor_audio_editor`] へ渡す。
    pub(crate) fn audio_editor_target_key(&self) -> Option<common::model::ClipKey> {
        self.cur.peph
            .audio_editor_clip
            .and_then(|r| self.live_clip_key(r))
    }

    /// `ui_ephemeral.audio_editor_clip` は安定 id (`ClipKey`) なので、トラック削除 /
    /// undo / redo / load で Vec が詰まっても**別のクリップを指すことはない**
    /// (index 時代はここが黙ってずれ、エディタ上の Delete が無関係なクリップの
    /// イベントを消していた)。残る失敗は「対象そのものが消える / 種別が変わる」で、
    /// それをここで畳む。
    ///
    /// 編集前に退避した key (`audio_editor_target_key`) で引き直し、同じクリップが
    /// 生きていて **まだ audio なら開いたまま**、消えた / audio でなくなった /
    /// そもそも key が取れなかったなら閉じる。
    pub(crate) fn reanchor_audio_editor(&mut self, key: Option<common::model::ClipKey>) {
        if self.cur.peph.audio_editor_clip.is_none() {
            return;
        }
        let Some(key) = key else {
            self.close_audio_editor();
            return;
        };
        let still_audio = self
            .clip_at(key)
            .map(|c| c.content_id)
            .and_then(|cid| self.cur.song_doc.song().clip_contents.get(&cid))
            .is_some_and(|c| matches!(c, common::model::ClipContent::Audio(_)));
        match self.live_clip_key(key) {
            Some(r) if still_audio => self.cur.peph.audio_editor_clip = Some(r),
            _ => self.close_audio_editor(),
        }
    }

    /// 開いている `clip` を Audio Editor が見せる範囲 `(start, len)` (content-local 拍)。
    /// 描画・スクロール・再生追従が共有する (保存値はクリップが縮むと窓の外を指しうるので、
    /// 読むたびに clamp する)。
    ///
    /// r.md #44: 座標系は **content-local** (event の `event_start_in_clip_beats` と同じ軸)。
    /// クリップが見せる範囲は `[content_offset_beats, +length_beats)` なので view もそこに収める。
    /// 表示状態が未設定 (`len_beats == 0`) ならクリップ全体。
    pub(crate) fn audio_editor_view(&self, clip: &common::model::Clip) -> (f64, f64) {
        let v = self.audio_editor_view_state();
        let total = clip.length_beats.max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS);
        let len = if v.len_beats > 0.0 { v.len_beats.clamp(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS, total) } else { total };
        let min_start = clip.content_offset_beats;
        (v.start_beat.clamp(min_start, min_start + (total - len).max(0.0)), len)
    }

    /// Audio Editor 水平 scroll: 表示幅はそのままで左端を窓の中へ clamp して書く。
    /// `audio_editor_clip` が None / clip が解決できない場合は no-op。
    pub(crate) fn set_audio_editor_scroll(&mut self, new_start: f64) {
        let Some(target) = self.cur.peph.audio_editor_clip else { return };
        let Some(key) = self.live_clip_key(target) else { return };
        let Some(clip) = self.clip_at(target) else { return };
        let (_, len) = self.audio_editor_view(clip);
        let min_start = clip.content_offset_beats;
        let max_start = min_start + (clip.length_beats.max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS) - len).max(0.0);
        self.cur.view.audio_editor_views.entry(key).or_default().start_beat = new_start.clamp(min_start, max_start);
    }

    /// Audio Editor zoom: `view_start_beat` + `view_len_beats` を一括設定。
    /// `view_len` は `[MIN_AUDIO_EDITOR_VIEW_LEN_BEATS, clip.length]`、
    /// `view_start` は `[0, clip.length - view_len]` で clamp。
    pub(crate) fn set_audio_editor_zoom(&mut self, new_start: f64, new_len: f64) {
        let Some(target) = self.cur.peph.audio_editor_clip else { return };
        let Some(key) = self.live_clip_key(target) else { return };
        let Some((min_start, total)) = self
            .cur.song_doc.song()
            .track_by_id(target.track_id)
            .and_then(|t| t.clip_by_id(target.clip_id))
            .map(|c| (c.content_offset_beats, c.length_beats.max(0.0)))
        else {
            return;
        };
        let len = new_len.clamp(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS, total.max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS));
        let max_start = min_start + (total - len).max(0.0);
        let entry = self.cur.view.audio_editor_views.entry(key).or_default();
        entry.start_beat = new_start.clamp(min_start, max_start);
        entry.len_beats = len;
    }

    /// PR-D 段階 1: Audio Editor で開いている clip + 選択中 event を
    /// Duplicate (= 同 source の event を直後に複製、 spec §3.10.2 の
    /// `Ctrl+D`)。 audio_editor_clip と audio_editor_selected_event の
    /// どちらかが None なら no-op。 新 event は src.event_start +
    /// src.event_length_beats の位置に配置、 同 source / 同パラメータ。
    /// clip.length_beats は新 event の終端を超えないように自動拡張。
    /// selection は新 event index に進む。
    pub(crate) fn duplicate_audio_editor_event(&mut self) {
        let Some(target) = self.cur.peph.audio_editor_clip else {
            return;
        };
        let Some(idx) = self.audio_editor_anchor_event() else {
            return;
        };
        let Some(Some(insert_at)) = self.edit_song(|song| {
            let content_id = song.clip_by_key(target)?.content_id;
            let Some(common::model::ClipContent::Audio(audio)) =
                song.clip_contents.get_mut(&content_id)
            else {
                return None;
            };
            let src = audio.events.get(idx).cloned()?;
            let new_start = src.event_start_in_clip_beats + src.event_length_beats;
            let mut new_event = src.clone();
            // 複製した take は元の take の Melodyne の編集から始める (id / take を採り直す前に記録する)。
            new_event.record_copied_from(song.project_id, content_id);
            new_event.event_start_in_clip_beats = new_start;
            // clone は src の非 0 `id` も複製する。 per-content 一意 id 不変条件
            // (invariant #1) を守るため新規採番する — さもないと同 content に同 id の
            // event が 2 つでき (`ensure_element_ids` も既存非 0 id は再採番しないので
            // save/reload で残存)、 id addressing が壊れる。
            new_event.id = audio.alloc_event_id();
            // 複製は元とは別の take (以後は ARA の編集を共有しない、`AudioContent::adopt_events` と同じ規則)。
            new_event.take_id = 0;
            let insert_at = idx + 1;
            if insert_at >= audio.events.len() {
                audio.events.push(new_event);
            } else {
                audio.events.insert(insert_at, new_event);
            }
            // clip.length_beats を必要に応じて拡張 (= 新 event の右端を含むよう
            // に)。 元 length より長くなる場合のみ更新。
            let needed = new_start + src.event_length_beats;
            // r.md #44: `needed` は content-local。 clip の窓の末尾
            // (`content_offset_beats + length_beats`) を基準に伸ばす。
            if let Some(clip) = song.clip_by_key_mut(target)
                && needed > clip.content_offset_beats + clip.length_beats
            {
                clip.length_beats = needed - clip.content_offset_beats;
            }
            Some(insert_at)
        }) else {
            return;
        };
        self.set_audio_event_selection(&[insert_at]);
        if self.cur.peph.clip_edit_buffer_target == Some(target) {
            self.resync_clip_audio_event_edit_buffers(target);
        }
    }

    /// PR-D 段階 3: Audio Editor で event の clip 内位置を変更 (= 中央
    /// drag 移動)。 `event_start_in_clip_beats` を `new_start_beats`
    /// (clamp 0..) に設定。 範囲外 / 非 audio clip / event_idx 範囲外
    /// なら no-op。 clip.length_beats は新 event 終端を含むよう自動拡張。
    pub(crate) fn set_audio_event_start(
        &mut self,
        target: ClipKey,
        event_idx: usize,
        new_start_beats: f64,
    ) {
        let changed = self.edit_song_checked(|song| {
            let Some(track) = song.track_by_id_mut(target.track_id) else {
                return false;
            };
            let Some(clip) = track.clip_by_id_mut(target.clip_id) else {
                return false;
            };
            let content_id = clip.content_id;
            let Some(common::model::ClipContent::Audio(audio)) =
                song.clip_contents.get_mut(&content_id)
            else {
                return false;
            };
            let Some(event) = audio.events.get_mut(event_idx) else {
                return false;
            };
            let new_start = new_start_beats.max(0.0);
            event.event_start_in_clip_beats = new_start;
            let needed = new_start + event.event_length_beats;
            // r.md #44: `needed` は content-local。 clip の窓の末尾
            // (`content_offset_beats + length_beats`) を基準に伸ばす。
            if let Some(clip) = song.clip_by_key_mut(target)
                && needed > clip.content_offset_beats + clip.length_beats
            {
                clip.length_beats = needed - clip.content_offset_beats;
            }
            true
        });
        if changed && self.cur.peph.clip_edit_buffer_target == Some(target) {
            self.resync_clip_audio_event_edit_buffers(target);
        }
    }

    /// PR-D 段階 3: Audio Editor で event 端 trim (= 左右端 drag)。
    ///
    /// **窓を動かすだけ** (`AudioEvent::trim_left` / `trim_right`): 見えている音は 1 frame も
    /// 動かず、隠れていた take の頭 / 尻が現れる / 隠れる (分割の片を伸ばし戻すと切った先の音が
    /// そのまま戻る)。 take の外まで伸ばすときだけ、take の伸縮率のまま source を伸ばす (source
    /// ファイルの範囲 0..total_frames まで)。 伸縮率が決まらない退化した take は source の native
    /// rate (bpm = song.bpm) で換算する。 event_length_beats > 0 を保つ clamp 込み。
    pub(crate) fn set_audio_event_trim(
        &mut self,
        target: ClipKey,
        event_idx: usize,
        side: AudioEventTrimSide,
        delta_beats: f64,
    ) {
        let bpm = self.cur.song_doc.song().bpm.max(1.0) as f64;
        // source 情報を先に snapshot (= 後の mut borrow と分離)。
        let (sr_hz, total_frames) = {
            let Some(track) = self.cur.song_doc.song().track_by_id(target.track_id) else {
                return;
            };
            let Some(clip) = track.clip_by_id(target.clip_id) else {
                return;
            };
            let Some(common::model::ClipContent::Audio(audio)) =
                self.cur.song_doc.song().clip_contents.get(&clip.content_id)
            else {
                return;
            };
            let Some(event) = audio.events.get(event_idx) else {
                return;
            };
            let Some(audio_source) = self.cur.song_doc.song().media.audio_sources.get(&event.source_id) else {
                return;
            };
            (audio_source.sample_rate as f64, audio_source.frames)
        };
        let native_frames_per_beat = 60.0 / bpm * sr_hz;

        let changed = self.edit_song_checked(|song| {
            let Some(track) = song.track_by_id_mut(target.track_id) else {
                return false;
            };
            let Some(clip) = track.clip_by_id_mut(target.clip_id) else {
                return false;
            };
            let content_id = clip.content_id;
            let Some(common::model::ClipContent::Audio(audio)) =
                song.clip_contents.get_mut(&content_id)
            else {
                return false;
            };
            let Some(event) = audio.events.get_mut(event_idx) else {
                return false;
            };

            const MIN_LEN_BEATS: f64 = 1e-4;
            // delta_beats > 0 で右へ、 < 0 で左へ (左端は右へ = 縮める、右端は右へ = 伸ばす)。
            match side {
                AudioEventTrimSide::Left => {
                    event.trim_left(delta_beats, native_frames_per_beat, total_frames, MIN_LEN_BEATS);
                }
                AudioEventTrimSide::Right => {
                    event.trim_right(delta_beats, native_frames_per_beat, total_frames, MIN_LEN_BEATS);
                }
            }

            let needed = event.event_start_in_clip_beats + event.event_length_beats;
            // r.md #44: `needed` は content-local。 clip の窓の末尾
            // (`content_offset_beats + length_beats`) を基準に伸ばす。
            if let Some(clip) = song.clip_by_key_mut(target)
                && needed > clip.content_offset_beats + clip.length_beats
            {
                clip.length_beats = needed - clip.content_offset_beats;
            }
            true
        });
        if changed && self.cur.peph.clip_edit_buffer_target == Some(target) {
            self.resync_clip_audio_event_edit_buffers(target);
        }
    }

    /// PR-D 段階 3: Audio Editor の空白領域 file drop で新 event 追加。
    /// `import_audio::import_one` で decode + audio source 登録、 既存
    /// audio clip に新 event を `position_in_clip_beats` (clamp 0..) に
    /// 配置。 失敗時は status_message にエラー、 selection は新 event に
    /// 移す。 clip.length_beats は新 event 終端を含むよう自動拡張。
    pub(crate) fn add_audio_event_from_file(
        &mut self,
        target: ClipKey,
        path: PathBuf,
        position_in_clip_beats: f64,
    ) {
        if !self.is_audio_clip(target) {
            self.ui_ephemeral.status_message = "Audio Editor: 対象 clip が audio ではないため event 追加できません".into();
            return;
        }
        let Some(dest) = self.media_dest(crate::media_dest::MediaPool::Samples, "Audio event 追加")
        else {
            return;
        };
        let imported = match import_audio::import_one(&path, &dest) {
            Ok(i) => i,
            Err(e) => {
                self.ui_ephemeral.status_message = format!("Audio event 追加 失敗: {}: {e}", path.display());
                return;
            }
        };
        let bpm = self.cur.song_doc.song().bpm;
        let length_beats =
            frames_to_beats(imported.buffer.frames, imported.buffer.sample_rate, bpm);
        let display_name = imported.display_name.clone();

        let Some(source_id) = self.edit_song(|song| {
            let source_id = song.alloc_audio_source_id();
            song.media.audio_sources.insert(source_id, imported.source);
            source_id
        }) else {
            return;
        };
        self.cur.media.audio_source_cache
            .insert(source_id, imported.buffer.clone());

        let position = position_in_clip_beats.max(0.0);
        let source_end_frames = imported.buffer.frames;
        let Some(Some(new_idx)) = self.edit_song(|song| {
            let content_id = song.clip_by_key(target)?.content_id;
            let Some(common::model::ClipContent::Audio(audio)) =
                song.clip_contents.get_mut(&content_id)
            else {
                return None;
            };
            let mut new_event = AudioEvent {
                source_id,
                event_start_in_clip_beats: position,
                event_length_beats: length_beats,
                source_start_frames: 0,
                source_end_frames,
                ..AudioEvent::default()
            };
            // 安定 id を採番する (`AudioEvent::default()` は 0 sentinel)。 波形の LOD
            // キャッシュ等が id でアドレスするので、 同一 content 内で衝突させない。
            new_event.id = audio.alloc_event_id();
            audio.events.push(new_event);
            let new_idx = audio.events.len() - 1;
            let needed = position + length_beats;
            // r.md #44: `needed` は content-local。 clip の窓の末尾
            // (`content_offset_beats + length_beats`) を基準に伸ばす。
            if let Some(clip) = song.clip_by_key_mut(target)
                && needed > clip.content_offset_beats + clip.length_beats
            {
                clip.length_beats = needed - clip.content_offset_beats;
            }
            Some(new_idx)
        }) else {
            return;
        };
        self.set_audio_event_selection(&[new_idx]);
        if self.cur.peph.clip_edit_buffer_target == Some(target) {
            self.resync_clip_audio_event_edit_buffers(target);
        }
        self.ui_ephemeral.status_message = format!("Audio event 追加: {display_name}");
    }

    /// Audio Editor の event 選択集合を `indices` で置き換える。 重複を
    /// 除いて格納 (anchor = last なので最後に追加された index が代表)。
    /// 範囲外 index は use 時に `.get` で無視されるのでここでは除外しない
    /// (= n_events を知るための再 resolve を避ける)。 view state、 非 undoable。
    pub(crate) fn set_audio_editor_event_selection(&mut self, indices: Vec<usize>) {
        let mut seen = std::collections::HashSet::new();
        let deduped: Vec<usize> = indices.into_iter().filter(|i| seen.insert(*i)).collect();
        self.set_audio_event_selection(&(deduped));
        if !self.selected_audio_event_indices().is_empty() {
            self.cur.selection.last_edit_select = Some(EditSurface::AudioEvents);
        }
    }

    /// Audio Editor で選択中の全 event を削除 (= Delete key、 複数選択
    /// 対応)。 高い index から `remove` して shift を回避。 削除後は
    /// selection を clear。 events が空になっても content は保持。
    pub(crate) fn delete_audio_editor_selection(&mut self) {
        let Some(target) = self.cur.peph.audio_editor_clip else {
            return;
        };
        let Some(content_id) = self
            .cur.song_doc.song()
            .track_by_id(target.track_id)
            .and_then(|t| t.clip_by_id(target.clip_id))
            .map(|c| c.content_id)
        else {
            return;
        };
        let mut indices: Vec<usize> = self.selected_audio_event_indices();
        indices.sort_unstable();
        indices.dedup();
        if indices.is_empty() {
            return;
        }
        let removed = self.edit_song_checked(move |song| {
            let Some(common::model::ClipContent::Audio(audio)) =
                song.clip_contents.get_mut(&content_id)
            else {
                return false;
            };
            for &i in indices.iter().rev() {
                if i < audio.events.len() {
                    audio.events.remove(i);
                }
            }
            true
        });
        if !removed {
            return;
        }
        self.set_audio_event_selection(&[]);
        if self.cur.peph.clip_edit_buffer_target == Some(target) {
            self.resync_clip_audio_event_edit_buffers(target);
        }
    }

    /// 全選択 audio clip に短 fade を一括適用 (`docs/plan_audio_clip
    /// .md` §3.5 Auto-Fade)。 fade 長は 4 ms 相当 (= `0.004 * bpm / 60`
    /// beats)、 既存値は上書き。 audio 以外の clip (MIDI / Vocal) と
    /// `selected_clip` がない場合は no-op。
    ///
    /// 掛けるのは **各クリップの窓に見えている片** で、窓の中でひと続きの片はその外側の端にだけ付く
    /// (`handler::clip_window`) — 分割直後に掛けても、分割前に掛けてから分割したのと同じ。 content を
    /// 共有する反対側のクリップ (分割の片) には効かない。
    pub(crate) fn auto_fade_selected_clips(&mut self) {
        let bpm = self.cur.song_doc.song().bpm.max(1.0) as f64;
        let auto_fade_beats = 0.004 * bpm / 60.0; // 4 ms 相当
        let mut applied = 0usize;
        // borrow checker: target list を先に固める。
        let targets: Vec<ClipKey> = self.selected_clip_refs();
        for target in targets {
            let Some(shown) = self.clip_shown_targets(target, common::model::ClipContent::audio_events) else {
                continue;
            };
            if shown.1.is_empty() {
                continue;
            }
            // r.md #38: fade の上限はひと続きの event 長 (音は event 長基準で fade を掛ける)。
            // 既に同じ fade なら履歴に残さない (`edit_event_runs`) が、掛かっているクリップとして数える。
            self.edit_event_runs(shown, common::model::ClipContent::audio_events_mut, |event| {
                let fade_beats = auto_fade_beats.min(event.event_length_beats.max(0.0));
                event.set_edge_fade_in(fade_beats);
                event.set_edge_fade_out(fade_beats);
            });
            applied += 1;
        }
        if applied > 0 {
            // edit buffer (Inspector) も追従させる。
            if let Some(target) = self.cur.peph.clip_edit_buffer_target {
                self.resync_clip_audio_event_edit_buffers(target);
            }
            self.ui_ephemeral.status_message = format!("Auto-Fade: {applied} 個のクリップに 4 ms fade を適用");
        } else {
            self.ui_ephemeral.status_message = "Auto-Fade: 選択中の audio clip がありません".into();
        }
    }

    /// Auto-Crossfade — **隣接する audio クリップの境界**にクロスフェードを掛ける。
    ///
    /// クリップ同士は重ならない (`Track::clips` の不変条件) ので、境界で音を途切れ
    /// させないには **鳴らす範囲だけ**を境界の向こうへ伸ばす。 何を鳴らし合い、ランプを
    /// どこに置くかは窓の定義から決める (`Song::crossfade_adjacent` の doc が正本): 窓の端に
    /// 接する片の take の続きを、両側で揃えた 1 本の区間だけ重ねる (`docs/plan_range_selection.md`
    /// §6.5)。 張り出しは再生側が**隣が実在するときだけ**使うので、後でクリップを動かしても
    /// 音が漏れない。
    ///
    /// Live の「隣接クリップに自動で 4ms が付く」 (§6.8) は入れていない — フェードは
    /// ユーザーが明示的に掛けたときだけ付く。
    pub(crate) fn auto_crossfade_selected_clips(&mut self) {
        // クロスフェード長 (拍)。 4 ms 相当を拍へ換算 (Auto-Fade と同じ尺度)。
        let bpm = f64::from(self.cur.song_doc.song().bpm.max(1.0));
        let xfade_beats = (0.004 * bpm / 60.0).max(1e-4);
        let song = self.cur.song_doc.song();
        let mut entries: Vec<(ClipKey, f64, f64)> = self
            .selected_clip_refs()
            .into_iter()
            .filter_map(|key| {
                let clip = song.clip_by_key(key)?;
                matches!(song.clip_contents.get(&clip.content_id)?, common::model::ClipContent::Audio(_))
                    .then(|| (key, clip.start_beat, clip.start_beat + clip.length_beats))
            })
            .collect();
        if entries.len() < 2 {
            self.ui_ephemeral.status_message =
                "Auto-Crossfade: 隣接判定には audio clip が 2 つ以上必要です".into();
            return;
        }
        entries.sort_by(|a, b| a.0.track_id.cmp(&b.0.track_id).then(a.1.total_cmp(&b.1)));
        // **隣接** = 同じトラックで端が触れている (重なりは不変条件で存在しない)。
        let pairs: Vec<(ClipKey, ClipKey)> = entries
            .windows(2)
            .filter(|w| w[0].0.track_id == w[1].0.track_id && (w[1].1 - w[0].2).abs() <= 1e-6)
            .map(|w| (w[0].0, w[1].0))
            .collect();
        if pairs.is_empty() {
            self.ui_ephemeral.status_message =
                "Auto-Crossfade: 隣接しているペアがありません".into();
            return;
        }
        let mut applied = 0usize;
        self.edit_song_checked(|song| {
            let mut changed = false;
            for (prev, next) in pairs {
                let done = song.crossfade_adjacent(prev, next, xfade_beats);
                applied += usize::from(done.applied);
                changed |= done.changed;
            }
            changed
        });
        if let Some(target) = self.cur.peph.clip_edit_buffer_target {
            self.resync_clip_audio_event_edit_buffers(target);
        }
        self.ui_ephemeral.status_message = if applied == 0 {
            "Auto-Crossfade: 境界で鳴っている片がありません".into()
        } else {
            format!("Auto-Crossfade: {applied} ペアの境界にクロスフェードを掛けました")
        };
    }
}
