//! handler::quantize — 選択ノートの始まり / 選択したオートメーションの点を格子へ寄せる
//! (ピアノロールのツールバーの「Quantize」・`Ctrl+U`・点の右クリック「格子に揃える」)。
//!
//! 格子は **曲の拍 0 を原点にした** 絶対位置 ([`common::snap::round_to_grid`])。clip が格子の上から
//! 始まらなくても / content のオフセットがあっても、曲の上で格子に載る (ドラッグのスナップと同じ)。
//! ランチャーのセルのノートは content の拍 0 が原点 (= ピアノロールに見えている格子)、点はループの頭が原点。
//! 格子の幅は送り手が決めて event に載せる ([`AppData::note_quantize_grid`] /
//! [`AppData::automation_point_quantize_grid`]) — 分割はスナップの ON / OFF に依らない (`SnapConfig::grid_unit`)。
use crate::note_ops::NoteRef;
use crate::state::*;
use crate::app_types::*;

use common::snap::{quantize_content_beat_in_window, round_to_grid};

/// ノート `n` の始まりを、見せているクリップの原点で `grid_beats` 拍の格子へ寄せた拍 (content-local)。
fn note_grid_beat(n: &NoteRef<'_>, grid_beats: f64) -> f64 {
    quantize_content_beat_in_window(n.note.start_beat, n.origin, grid_beats, n.clip.content_window())
}

impl AppData {
    /// ピアノロールで選んでいる分割 1 つ分 (拍)。スナップ OFF でも同じ値 (`Adaptive` はピアノロールのズーム)。
    #[must_use]
    pub fn note_quantize_grid(&self) -> Option<f64> {
        crate::view::snap::piano_roll_snap_config(self).grid_unit(self.pianoroll_zoom_x())
    }

    /// オートメーションの点の格子 (拍) = 点のドラッグと同じアレンジのスナップ設定の分割 1 つ分。
    /// `zoom_x` は `Adaptive` の段を決める、点が描かれている面の px/拍。
    #[must_use]
    pub fn automation_point_quantize_grid(&self, zoom_x: f32) -> Option<f64> {
        crate::view::snap::arrange_snap_config(self).grid_unit(zoom_x)
    }

    /// `Ctrl+U` の宛先: 編集面 ([`Self::edit_surface`] — 最後に選んだ面) がノートならノート、
    /// オートメーションの点なら点を寄せる event。それ以外の面 / 分割が決まらないときは `None`。
    /// `point_zoom_x` = 点の `Adaptive` の段を決める、ポインタが乗っている面の px/拍 (Automation Editor の上なら
    /// エディタの、それ以外はアレンジの — 右クリックの「格子に揃える」と同じ格子)。
    #[must_use]
    pub fn quantize_selection_event(
        &self,
        surface: Option<EditSurface>,
        point_zoom_x: f32,
    ) -> Option<crate::event::AppEvent> {
        use crate::event::AppEvent;
        match surface? {
            EditSurface::Notes => Some(AppEvent::QuantizeSelectedNotes { grid_beats: self.note_quantize_grid()? }),
            EditSurface::AutomationPoints => Some(AppEvent::QuantizeSelectedAutomationPoints {
                grid_beats: self.automation_point_quantize_grid(point_zoom_x)?,
            }),
            _ => None,
        }
    }

    /// 選択ノートの始まりを `grid_beats` 拍の格子へ寄せる (長さは変えない)。重なりは
    /// `edit_clip_notes` が寄せた側を勝者として解消し、選択も追従する。
    /// クリップごとに `edit_song` を呼ぶが、1 event = 1 undo step (`SongDoc::event_scope`)。
    ///
    /// 格子の原点と窓は **ノートを選んだクリップ** のもの (点と同じ規則 — content を共有する別のクリップから
    /// 選んだノートはそのクリップの原点で寄せる)。窓の中にあったノートは窓の外へ出さない。どのノートも既に
    /// 格子の上なら何も編集しない (undo step も `*` も積まない)。
    pub(crate) fn quantize_selected_notes(&mut self, grid_beats: f64) {
        if !(grid_beats.is_finite() && grid_beats > 0.0) {
            return;
        }
        // ノートごとの `(今の拍, 寄せた拍)` (選んだクリップで計算する。content ごとに畳むのは
        // `for_each_note_clip_group` — 同じノートを 2 つのクリップから選んでいたら表示順で先のクリップ)。
        let targets: Vec<(NoteKey, (f64, f64))> =
            self.selected_notes().map(|n| (n.key, (n.note.start_beat, note_grid_beat(&n, grid_beats)))).collect();
        if targets.is_empty() {
            self.ui_ephemeral.status_message = "Quantize: ノートを選んでください".into();
            return;
        }
        let mut moved = false;
        self.keep_note_selection(|app| {
            app.for_each_note_clip_group(targets, |app, r, items| {
                let off_grid = items.into_iter().filter(|(_, (from, to))| from != to);
                let moves: Vec<(u32, f64)> = off_grid.map(|(id, (_, to))| (id, to)).collect();
                if !moves.is_empty() {
                    moved = true;
                    app.edit_clip_notes(r, moves, |n, start| n.start_beat = start);
                }
            });
        });
        // 押しても何も動かないときに、効いていないのか揃っているのかが分かるように。
        if !moved {
            self.ui_ephemeral.status_message = "Quantize: 選んだノートは既に格子の上です".into();
        }
    }

    /// クリップ `key` の窓の中のノート **全部** の始まりを `grid_beats` 拍の格子へ寄せる (Launchpad の
    /// Quantise + パッド)。寄せ方は [`Self::quantize_selected_notes`] と同じ (クリップの原点からの格子、窓の外へ
    /// 出さない、重なりは寄せた側が勝つ)。どのノートも既に格子の上なら何も編集しない。
    pub(crate) fn quantize_clip_notes(&mut self, key: crate::app_types::ClipKey, grid_beats: f64) {
        if !(grid_beats.is_finite() && grid_beats > 0.0) {
            return;
        }
        let to_grid = |n: NoteRef<'_>| {
            let to = note_grid_beat(&n, grid_beats);
            (to != n.note.start_beat).then_some((n.key.note, to))
        };
        let moves: Vec<(u32, f64)> =
            NoteRef::in_clip(self.cur.song_doc.song(), key).filter(|n| !n.is_hidden()).filter_map(to_grid).collect();
        if !moves.is_empty() {
            self.keep_note_selection(|app| app.edit_clip_notes(key, moves, |n, start| n.start_beat = start));
        }
    }

    /// 選択したオートメーションの点の時刻を `grid_beats` 拍の格子へ寄せる (ドラッグでの格子合わせと同じ: 曲の上の位置を
    /// 最寄りの線へ。クリップの窓からは出さない)。content を共有する別のクリップから選んだ点は、選んだ側のクリップの
    /// 位置で寄せる。
    pub(crate) fn quantize_selected_automation_points(&mut self, grid_beats: f64) {
        if !(grid_beats.is_finite() && grid_beats > 0.0) {
            return;
        }
        let song = self.cur.song_doc.song();
        // 同じ点を 2 つのクリップから選んでいたら、先の 1 つ。
        let mut seen = std::collections::HashSet::new();
        let to_grid = |key: &common::model::AutomationPointKey| {
            let (clip, p) = song.automation_point(*key)?;
            let beat = round_to_grid(clip.content_to_song_beat(p.time_beat), grid_beats) - clip.start_beat;
            let time_beat = beat.clamp(0.0, clip.length_beats);
            seen.insert((clip.content_id, p.id)).then_some(MoveAutomationPointEntry { key: *key, time_beat, value: p.value })
        };
        let moves: Vec<_> = self.live_automation_points().iter().filter_map(to_grid).collect();
        if moves.is_empty() {
            self.ui_ephemeral.status_message = "格子に揃える: 点を選んでください".into();
        } else if !self.move_automation_points(&moves) {
            self.ui_ephemeral.status_message = "格子に揃える: 選んだ点は既に格子の上です".into();
        }
    }
}

#[cfg(test)]
mod tests {
    use common::model::{
        AutomationClip, AutomationClipKey, AutomationContent, AutomationLane, AutomationPoint, AutomationPointKey,
        AutomationTarget, Clip, ClipContent, ClipKey, ContentId, LaunchSettings, MidiContent, Note,
        SessionAutomationClip, Track, TrackBuiltinParam,
    };

    use crate::app::{AppData, AppEvent};

    const GRID: f64 = 1.0;

    use crate::note_ops::NoteKey;

    fn note(id: u32, start_beat: f64, pitch: u8) -> Note {
        Note { id, start_beat, duration_beats: 0.5, pitch, velocity: 100, ..Note::default() }
    }

    /// 曲の拍で見たノートの始まり (`key` のクリップの原点で換算)。
    fn song_starts(app: &AppData, key: ClipKey) -> Vec<f64> {
        let song = app.cur.song_doc.song();
        let clip = song.clip_by_key(key).expect("clip");
        song.clip_notes(clip).iter().map(|n| clip.content_to_song_beat(n.start_beat)).collect()
    }

    /// 格子の上から始まらず content のオフセットもあるクリップ (原点 = 曲の 1.25 拍) と、格子の上のクリップ。
    /// 両方のノートを全部選ぶ。
    fn app_with_two_midi_clips() -> (AppData, ClipKey, ClipKey) {
        let mut app = crate::test_support::headless_app();
        let (a, b) = (ClipKey { track_id: 1, clip_id: 1 }, ClipKey { track_id: 1, clip_id: 2 });
        app.edit_song(|song| {
            song.tracks.clear();
            let midi = |notes| ClipContent::Midi(MidiContent { notes, next_note_id: 3, ..Default::default() });
            song.clip_contents.insert(101, midi(vec![note(1, 1.0, 60), note(2, 2.6, 62)]));
            song.clip_contents.insert(102, midi(vec![note(1, 0.4, 64)]));
            let clip = |id, start_beat, content_offset_beats, content_id| Clip {
                id,
                start_beat,
                length_beats: 4.0,
                content_offset_beats,
                content_id,
                ..Clip::default()
            };
            song.tracks.push(Track {
                id: 1,
                clips: vec![clip(1, 1.5, 0.25, 101), clip(2, 8.0, 0.0, 102)],
                next_clip_id: 3,
                ..Track::default()
            });
        });
        app.handle_event(AppEvent::SelectClip { target: a, additive: false });
        app.handle_event(AppEvent::SelectClip { target: b, additive: true });
        app.set_note_selection(&[NoteKey::in_clip(a, [1, 2]), NoteKey::in_clip(b, [1])].concat());
        assert_eq!(app.selected_note_ids().len(), 3, "前提: 3 音とも選ばれている");
        (app, a, b)
    }

    /// クリップの位置と content のオフセットに依らず、曲の格子へ載る (clip-local の拍で丸めると
    /// 原点 1.25 拍のクリップは格子から 0.25 拍ずれたまま)。長さは変えず、2 クリップで 1 undo step。
    #[test]
    fn ノートの始まりを曲の格子へ寄せ長さは変えず_1_回の_undo_で戻る() {
        let (mut app, a, b) = app_with_two_midi_clips();
        let before = app.cur.song_doc.song().clone();

        app.handle_event(AppEvent::QuantizeSelectedNotes { grid_beats: GRID });

        assert_eq!(song_starts(&app, a), vec![2.0, 4.0], "2.25 → 2、3.85 → 4 (曲の拍)");
        assert_eq!(song_starts(&app, b), vec![8.0]);
        let song = app.cur.song_doc.song();
        let durations: Vec<f64> = [a, b]
            .iter()
            .flat_map(|k| song.clip_notes(song.clip_by_key(*k).expect("clip")).iter().map(|n| n.duration_beats))
            .collect();
        assert_eq!(durations, vec![0.5; 3], "長さは変えない");
        assert_eq!(app.selected_note_ids().len(), 3, "寄せた後も選んだまま");

        app.handle_event(AppEvent::Undo);
        assert_eq!(app.cur.song_doc.song().clip_contents, before.clip_contents, "1 回の undo で両方のクリップが戻る");
    }

    /// 1 つの content を、窓の始まりが格子から外れたクリップ a (start 1.15 / offset 0.25 = 原点 0.9、窓は曲の
    /// [1.15, 5.15)) と、原点の違うクリップ b (start 8.5) で見せる。ノートは local 0.3 と 0.6。
    fn app_with_linked_clips() -> (AppData, ClipKey, ClipKey) {
        let mut app = crate::test_support::headless_app();
        let (a, b) = (ClipKey { track_id: 1, clip_id: 1 }, ClipKey { track_id: 1, clip_id: 2 });
        app.edit_song(|song| {
            song.tracks.clear();
            let notes = vec![note(1, 0.3, 60), note(2, 0.6, 62)];
            song.clip_contents.insert(101, ClipContent::Midi(MidiContent { notes, next_note_id: 3, ..Default::default() }));
            let clip = |id, start_beat, content_offset_beats| Clip {
                id,
                start_beat,
                length_beats: 4.0,
                content_offset_beats,
                content_id: 101,
                ..Clip::default()
            };
            song.tracks.push(Track { id: 1, clips: vec![clip(1, 1.15, 0.25), clip(2, 8.5, 0.0)], next_clip_id: 3, ..Track::default() });
        });
        app.handle_event(AppEvent::SelectClip { target: a, additive: false });
        app.handle_event(AppEvent::SelectClip { target: b, additive: true });
        (app, a, b)
    }

    /// 格子の原点はノートを選んだクリップのもの (content を共有していても、見せている最初のクリップではない)。
    /// 窓の始まりが格子から外れたクリップでは、寄せた先が窓の前になるノートを窓の中で最初の線へ留める。
    #[test]
    fn ノートは選んだクリップの格子へ寄せ窓の外へ出さない() {
        let (mut app, a, b) = app_with_linked_clips();
        // b から選ぶ: 曲 8.8 → 9 = local 0.5 (a の原点で寄せると local 0.3 → 曲 1.2 → 1 で別の位置)。
        app.set_note_selection(&NoteKey::in_clip(b, [1]));
        app.handle_event(AppEvent::QuantizeSelectedNotes { grid_beats: GRID });
        let starts = |app: &AppData| song_starts(app, b);
        assert_eq!(starts(&app), vec![9.0, 9.1], "b の格子 (曲 8.8 → 9)");

        // a から選ぶ: local 0.6 = 曲 1.5 → 2 (窓の中)。local 0.5 = 曲 1.4 → 1 は窓 [1.15, 5.15) の前なので 2 へ。
        app.handle_event(AppEvent::SelectClip { target: a, additive: false });
        app.set_note_selection(&NoteKey::in_clip(a, [1, 2]));
        assert_eq!(app.selected_note_ids().len(), 2, "前提: 2 音とも a の窓で選ばれている");
        app.handle_event(AppEvent::QuantizeSelectedNotes { grid_beats: GRID });
        assert_eq!(song_starts(&app, a), vec![2.0, 2.0], "窓の前へ出さず、窓の中で最初の線 (曲 2) へ");
    }

    /// どのノートも既に格子の上なら、何も編集しない (undo step も `*` も積まない)。点も同じ。
    #[test]
    fn 既に格子の上なら_undo_step_も_dirty_も積まない() {
        let (mut app, _, _) = app_with_two_midi_clips();
        app.handle_event(AppEvent::QuantizeSelectedNotes { grid_beats: GRID });
        let depth = app.cur.song_doc.history_labels().len();
        app.cur.song_doc.mark_saved();
        app.handle_event(AppEvent::QuantizeSelectedNotes { grid_beats: GRID });
        assert_eq!(app.cur.song_doc.history_labels().len(), depth, "ノート: undo step を積まない");
        assert!(!app.cur.song_doc.is_dirty(), "ノート: * を立てない");

        let mut app = app_with_automation(vec![pt(1, 0.75)], Vec::new());
        app.handle_event(AppEvent::SelectAutomationPoints(vec![key(1, 1)]));
        let depth = app.cur.song_doc.history_labels().len();
        app.cur.song_doc.mark_saved();
        app.handle_event(AppEvent::QuantizeSelectedAutomationPoints { grid_beats: GRID });
        assert_eq!(app.cur.song_doc.history_labels().len(), depth, "点: undo step を積まない");
        assert!(!app.cur.song_doc.is_dirty(), "点: * を立てない");
    }

    const LANE_CONTENT: ContentId = 201;
    const CELL_CONTENT: ContentId = 202;

    fn pt(id: u32, time_beat: f64) -> AutomationPoint {
        AutomationPoint { id, time_beat, value: f64::from(id), ..AutomationPoint::default() }
    }

    fn key(clip: u32, point: u32) -> AutomationPointKey {
        AutomationPointKey { clip: AutomationClipKey { track: 1, lane: 1, clip }, point }
    }

    /// Volume レーンに、原点 1.25 拍 (start 1.5 / offset 0.25) のアレンジのクリップと、offset 1 拍のセル。
    fn app_with_automation(lane_points: Vec<AutomationPoint>, cell_points: Vec<AutomationPoint>) -> AppData {
        let mut app = crate::test_support::headless_app();
        app.edit_song(move |song| {
            song.tracks.clear();
            let scene_id = song.ensure_scene_at(0);
            let content = |points| ClipContent::Automation(AutomationContent { points, next_point_id: 10 });
            song.clip_contents.insert(LANE_CONTENT, content(lane_points));
            song.clip_contents.insert(CELL_CONTENT, content(cell_points));
            let clip = |id, start_beat, content_offset_beats, content_id| AutomationClip {
                id,
                start_beat,
                length_beats: 4.0,
                content_offset_beats,
                content_id,
                ..AutomationClip::default()
            };
            song.tracks.push(Track {
                id: 1,
                automation_lanes: vec![AutomationLane {
                    id: 1,
                    clips: vec![clip(1, 1.5, 0.25, LANE_CONTENT)],
                    session_clips: vec![SessionAutomationClip {
                        scene_id,
                        clip: clip(2, 0.0, 1.0, CELL_CONTENT),
                        launch: LaunchSettings::default(),
                    }],
                    next_clip_id: 3,
                    ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0)
                }],
                ..Track::default()
            });
        });
        app.cur.view.look.expanded_automation_tracks.insert(1);
        app
    }

    fn times(app: &AppData, content: ContentId) -> Vec<(u32, f64)> {
        let song = app.cur.song_doc.song();
        let pts = song.clip_contents.get(&content).and_then(ClipContent::automation_points).expect("points");
        pts.iter().map(|p| (p.id, p.time_beat)).collect()
    }

    /// アレンジのクリップの点は曲の格子へ (local 0.5 = 曲 1.75 → 2 = local 0.75)。寄せた点が選んでいない点を
    /// 追い越しても、選んでいるのは動いた点のまま。
    #[test]
    fn アレンジのクリップの点は曲の格子へ寄せ追い越しても選択がついてくる() {
        let mut app = app_with_automation(vec![pt(1, 0.5), pt(2, 2.4), pt(3, 2.6)], Vec::new());
        app.handle_event(AppEvent::SelectAutomationPoints(vec![key(1, 1), key(1, 2)]));

        app.handle_event(AppEvent::QuantizeSelectedAutomationPoints { grid_beats: GRID });

        // 点 2: local 2.4 = 曲 3.65 → 4 = local 2.75 (選んでいない点 3 の 2.6 を追い越す)。
        assert_eq!(times(&app, LANE_CONTENT), vec![(1, 0.75), (3, 2.6), (2, 2.75)]);
        assert_eq!(app.cur.selection.selected_automation_points, vec![key(1, 1), key(1, 2)]);

        app.handle_event(AppEvent::Undo);
        assert_eq!(times(&app, LANE_CONTENT), vec![(1, 0.5), (2, 2.4), (3, 2.6)], "1 回の undo で戻る");
    }

    /// セルの点はセルの先頭からの格子 (offset 1 拍: local 1.3 = 窓の 0.3 → 0 = local 1)。窓の中の点は
    /// 窓の外へ出さない (local 4.9 = 窓の 3.9 → 4 = 窓の終わり)。
    #[test]
    fn セルの点はセルの先頭からの格子へ寄せる() {
        let mut app = app_with_automation(Vec::new(), vec![pt(1, 1.3), pt(2, 4.9)]);
        app.open_automation_editor(key(2, 1).clip);
        app.handle_event(AppEvent::SelectAutomationPoints(vec![key(2, 1), key(2, 2)]));

        app.handle_event(AppEvent::QuantizeSelectedAutomationPoints { grid_beats: GRID });

        assert_eq!(times(&app, CELL_CONTENT), vec![(1, 1.0), (2, 5.0)]);
    }

    /// 左へ伸ばしたクリップの、中身の拍 0 より手前の点も、それぞれ最寄りの線へ寄る (1 か所に集まらない)。
    #[test]
    fn 中身の頭より手前の点も最寄りの線へ寄せる() {
        let mut app = app_with_automation(vec![pt(1, -3.3), pt(2, -1.8), pt(3, 0.4)], Vec::new());
        app.edit_song(|song| {
            let clip = &mut song.tracks[0].automation_lanes[0].clips[0];
            (clip.start_beat, clip.content_offset_beats) = (4.0, -4.0);
            clip.length_beats = 8.0;
        });
        app.handle_event(AppEvent::SelectAutomationPoints(vec![key(1, 1), key(1, 2), key(1, 3)]));
        app.handle_event(AppEvent::QuantizeSelectedAutomationPoints { grid_beats: GRID });
        assert_eq!(times(&app, LANE_CONTENT), vec![(1, -3.0), (2, -2.0), (3, 0.0)]);
    }

    /// 割った片の片方だけを直しても、もう片方でだけ見える同じ高さのノートは切れない。
    #[test]
    fn 割った片の片方を寄せても_もう片方のノートは切れない() {
        let mut app = crate::test_support::headless_app();
        let [left, right] = [1, 2].map(|clip_id| ClipKey { track_id: 1, clip_id });
        app.edit_song(|song| {
            song.tracks.clear();
            let long = Note { duration_beats: 1.5, ..note(1, 3.3, 60) };
            let notes = vec![long, note(2, 4.0, 60)];
            song.clip_contents.insert(101, ClipContent::Midi(MidiContent { notes, next_note_id: 3, ..Default::default() }));
            let clip = |id, at| Clip { id, start_beat: at, length_beats: 4.0, content_offset_beats: at, content_id: 101, ..Clip::default() };
            song.tracks.push(Track { id: 1, clips: vec![clip(1, 0.0), clip(2, 4.0)], next_clip_id: 3, ..Track::default() });
        });
        app.quantize_clip_notes(left, GRID);
        let song = app.cur.song_doc.song();
        let notes = song.clip_notes(song.clip_by_key(right).expect("clip"));
        assert_eq!(notes.iter().map(|n| (n.id, n.start_beat, n.duration_beats)).collect::<Vec<_>>(), [(1, 3.0, 1.5), (2, 4.0, 0.5)]);
    }
}
