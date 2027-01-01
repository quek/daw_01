//! アレンジのグループの行に出る、子のクリップの帯を、実ポインタで掴む・選ぶ・運ぶ。

use common::model::{Clip, ClipKey, LaneRef, LauncherLayout};
use daw_gui::app::AppEvent;
use daw_gui::event_launcher::LauncherRow;
use daw_gui::event_tabs::TabEvent;
use daw_gui::state::LauncherFocus;
use daw_ui_core::{FrameInput, PointerFrame};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey};

use crate::gpu;
use crate::mixer_launcher_input::Grid;
use crate::mixer_launcher_visual::{H, W, render};

const NONE: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, logo: false };
const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };
const ALT: Modifiers = Modifiers { alt: true, ..NONE };

/// `(トラック, 開始拍, 長さ)` を並べたもの。
type Placed = Vec<(u32, f64, f64)>;

/// 子 2 本 (トラック 2 / 3) のクリップ。0〜6 拍は 2 つが半端に重なり、8〜12 拍は揃っている。
const BEFORE: [(u32, f64, f64); 4] = [(2, 0.0, 4.0), (2, 8.0, 4.0), (3, 2.0, 4.0), (3, 8.0, 4.0)];

/// トラック 1 をグループにして、子に [`BEFORE`] のクリップを置く。
fn grouped(collapsed: bool) -> Grid {
    let mut g = Grid::open();
    g.app.edit_song(|song| {
        for id in [2, 3] {
            song.track_by_id_mut(id).unwrap().parent_group_id = Some(1);
        }
        for (i, (track, start_beat, length_beats)) in (10..).zip(BEFORE) {
            let clip = Clip { id: i, start_beat, length_beats, content_id: track - 1, ..Clip::default() };
            let t = song.track_by_id_mut(track).unwrap();
            t.next_clip_id = 20;
            t.clips.push(clip);
        }
    });
    if collapsed {
        g.app.cur.view.look.collapsed_groups.insert(1);
    }
    g.app.cur.view.look.launcher_layout = LauncherLayout::Both;
    g.app.cur.view.look.arrange_track_row_h = 24.0; // 子の行まで見えるように
    g.app.cur.view.look.arrange_zoom_x = 4.0; // レーンは 160px しか無い
    g.frame(PointerFrame::default());
    g
}

impl Grid {
    /// グループの行の `beat` 拍 (行の中央から `dy`)。
    fn bar(&mut self, beat: f32, dy: f32) -> (f32, f32) {
        let scene = self.frame(PointerFrame::default());
        let pane = self.app.cur.peph.launcher_pane_rect;
        // インスペクタにもトラックの名前が出るので、アレンジの見出しの列だけを見る。
        let heads = scene.iter_glyphs().filter(|g| &*g.text == "T1" && g.left > pane.x - 160.0);
        let y = heads.map(|g| g.top + 6.0).min_by(f32::total_cmp).expect("アレンジの見出し");
        (pane.x + pane.w + beat * self.app.cur.view.look.arrange_zoom_x, y + dy)
    }

    fn placed(&self) -> Placed {
        let song = self.app.cur.song_doc.song();
        let of = |t: &common::model::Track| t.clips.iter().map(|c| (t.id, c.start_beat, c.length_beats)).collect::<Vec<_>>();
        let mut out: Placed = song.tracks.iter().flat_map(of).collect();
        out.sort_by(|a, b| a.partial_cmp(b).unwrap());
        out
    }

    /// 選択範囲 `(開始, 終わり, トラック)`。
    fn range(&self) -> Option<(f64, f64, Vec<u32>)> {
        let sel = self.app.cur.selection.time.as_ref()?;
        Some((sel.start_beat, sel.end_beat, sel.track_row_ids().collect()))
    }

    fn drag(&mut self, from: (f32, f32), to: (f32, f32), modifiers: Modifiers) {
        self.press(from, NONE);
        self.hold(to, modifiers);
        self.release(to);
    }
}

/// 掴んだ拍に重なる子のクリップと、そこから重なりでつながるものを、それぞれの行のまままとめて動かす。重ならないクリップは
/// 残る。畳んで見えない子も、帯のどの高さを掴んでも同じ。
#[test]
fn 帯を掴むと重なる子のクリップがまとめて動く() {
    for (collapsed, dy) in [(false, -6.0), (false, 6.0), (true, -6.0), (true, 6.0)] {
        let case = format!("畳む = {collapsed}, dy = {dy}");
        let mut g = grouped(collapsed);
        let (from, to) = (g.bar(5.0, dy), g.bar(21.0, dy));
        g.press(from, NONE);
        let scene = g.hold(to, NONE);
        assert!(!g.ghosts(&scene, false).is_empty(), "{case}: ゴースト");
        g.release(to);
        let moved = vec![(2, 8.0, 4.0), (2, 16.0, 4.0), (3, 8.0, 4.0), (3, 18.0, 4.0)];
        assert_eq!(g.placed(), moved, "{case}");
        assert_eq!(g.range(), Some((16.0, 22.0, vec![2, 3])), "{case}");

        // 動かした先の塊は、いまの範囲と同じ。もう一度掴んでも同じだけ動く。
        let (from, to) = (g.bar(17.0, dy), g.bar(29.0, dy));
        g.drag(from, to, NONE);
        assert_eq!(g.placed(), vec![(2, 8.0, 4.0), (2, 28.0, 4.0), (3, 8.0, 4.0), (3, 30.0, 4.0)], "{case}");
        for _ in 0..2 {
            g.app.handle_event(AppEvent::Undo);
        }
        assert_eq!(g.placed(), BEFORE, "{case}: 1 回の移動は 1 手");
    }
}

/// 縦に外れた所で離しても行は変わらない。曲の頭より前へは行かない。Esc で取り消す。
#[test]
fn 帯は横にだけ動く() {
    let mut g = grouped(false);
    let (from, to) = (g.bar(9.0, 0.0), g.bar(25.0, 72.0));
    g.drag(from, to, NONE);
    assert_eq!(g.placed(), vec![(2, 0.0, 4.0), (2, 24.0, 4.0), (3, 2.0, 4.0), (3, 24.0, 4.0)]);
    assert_eq!(g.app.cur.song_doc.song().tracks.len(), 4, "トラックは増えない");

    let mut g = grouped(false);
    let (from, to) = (g.bar(3.0, 0.0), g.bar(0.2, 0.0));
    g.drag(from, to, NONE);
    assert_eq!(g.placed(), BEFORE);

    let (from, to) = (g.bar(3.0, 0.0), g.bar(19.0, 0.0));
    g.press(from, NONE);
    g.hold(to, NONE);
    let esc = KeyEvent { physical_key: PhysicalKey::Escape, state: ElementState::Pressed, repeat: false, text: None };
    let pointer = PointerFrame { pos: Some(to), primary_pressed: true, ..PointerFrame::default() };
    g.input(FrameInput { pointer, keyboard: vec![esc], ..FrameInput::default() });
    g.release(to);
    assert_eq!(g.placed(), BEFORE, "Esc");
}

/// Ctrl ならリンクした写しを置く。
#[test]
fn 帯を_ctrl_で運ぶと写しになる() {
    for collapsed in [false, true] {
        let mut g = grouped(collapsed);
        let (from, to) = (g.bar(3.0, 0.0), g.bar(19.0, 0.0));
        g.drag(from, to, CTRL);
        let mut want = BEFORE.to_vec();
        want.extend([(2, 16.0, 4.0), (3, 18.0, 4.0)]);
        want.sort_by(|a, b| a.partial_cmp(b).unwrap());
        assert_eq!(g.placed(), want);
        let song = g.app.cur.song_doc.song();
        assert!(song.track_by_id(3).unwrap().clips.iter().all(|c| c.content_id == 2), "リンク");
    }
}

/// クリックは塊の全部を選ぶ (Ctrl で広げる)。範囲の一部しか選んでいなければ、掴んだときに動くのは塊の全部。全部に掛かって
/// いれば、その範囲が動く。
#[test]
fn 帯のクリックで選びその範囲を動かす() {
    for collapsed in [false, true] {
        let mut g = grouped(collapsed);
        let (first, second) = (g.bar(5.0, 0.0), g.bar(9.0, 0.0));
        g.click(first, NONE);
        assert_eq!(g.range(), Some((0.0, 6.0, vec![2, 3])));
        assert_eq!(g.app.arrangement_selected_clip_refs().len(), 2);
        g.click(second, NONE);
        assert_eq!(g.range(), Some((8.0, 12.0, vec![2, 3])));
        g.click(first, CTRL);
        assert_eq!(g.range(), Some((0.0, 12.0, vec![2, 3])));

        let to = g.bar(21.0, 0.0);
        g.drag(first, to, NONE);
        let want: Placed = BEFORE.iter().map(|&(t, s, l)| (t, s + 16.0, l)).collect();
        assert_eq!(g.placed(), want, "選んだ範囲ごと");

        let mut g = grouped(collapsed);
        g.app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 2, clip_id: 10 }]));
        g.drag(first, to, NONE);
        assert_eq!(g.placed(), vec![(2, 8.0, 4.0), (2, 16.0, 4.0), (3, 8.0, 4.0), (3, 18.0, 4.0)], "一部だけの選択");
    }
}

/// クリップのタブを見ている間は、帯のクリックで下の編集面も指したクリップの物に替わる。
#[test]
fn 帯のクリックで下の編集面も替わる() {
    let mut g = grouped(true);
    let voice = ClipKey { track_id: 2, clip_id: 19 };
    g.app.edit_song(|song| {
        let audio = common::model::AudioContent { events: Vec::new(), next_event_id: 1 };
        let content_id = song.alloc_content(common::model::ClipContent::Audio(audio), "声".into());
        let clip = Clip { id: voice.clip_id, content_id, length_beats: 4.0, ..Clip::default() };
        let cell = common::model::SessionClip { scene_id: 1, clip, launch: Default::default() };
        song.track_by_id_mut(voice.track_id).unwrap().session_clips.push(cell);
    });
    g.app.cur.view.look.panels =
        common::model::PanelLayout { mixer_open: false, editor_open: true, ..Default::default() };
    g.app.handle_event(AppEvent::OpenAudioEditor(voice));
    let pos = g.bar(5.0, 0.0);
    assert_eq!(g.app.cur.peph.audio_editor_clip, Some(voice));
    g.click(pos, NONE);
    assert_eq!(g.app.cur.peph.audio_editor_clip, None, "指したのは MIDI なのでピアノロール");
}

/// ダブルクリックは、指した帯のクリップを開く (グループの行に鳴らないクリップを作らない)。
#[test]
fn 帯のダブルクリックで子のクリップを開く() {
    for (dy, track_id, clip_id) in [(-6.0, 2, 10), (6.0, 3, 12)] {
        let mut g = grouped(true);
        let pos = g.bar(3.0, dy);
        for _ in 0..2 {
            g.press(pos, NONE);
            g.release(pos);
        }
        assert_eq!(g.placed(), BEFORE, "新しいクリップは出来ない");
        assert!(g.app.cur.view.look.panels.editor_open);
        assert_eq!(g.app.arrangement_selected_clip_refs(), [ClipKey { track_id, clip_id }]);
    }
}

/// 畳んだ子を含む選択は、ほかの行のクリップの見出しや、Shift+クリックでも、見えない子ごと扱う。
#[test]
fn 見えない子を含む選択はほかの行から扱っても残らない() {
    let setup = || {
        let mut g = grouped(true);
        g.app.edit_song(|song| {
            let t = song.track_by_id_mut(4).unwrap();
            t.clips.push(Clip { id: 40, start_beat: 0.0, length_beats: 6.0, content_id: 1, ..Clip::default() });
            t.next_clip_id = 41;
        });
        let bar = g.bar(3.0, 0.0);
        g.click(bar, NONE);
        assert_eq!(g.range(), Some((0.0, 6.0, vec![2, 3])));
        // 畳んでいるので、T4 の行はグループのすぐ下。
        (g, (bar.0, bar.1 + 24.0 - 4.0))
    };
    let (mut g, t4) = setup();
    g.click(t4, CTRL);
    assert_eq!(g.range(), Some((0.0, 6.0, vec![2, 3, 4])));
    let to = (t4.0 + 16.0 * 4.0, t4.1);
    g.press(t4, NONE);
    let scene = g.hold(to, NONE);
    let on_group = |r: &daw_ui_renderer::Rect| r.h < 12.0 && r.y < t4.1 - 8.0;
    assert_eq!(g.ghosts(&scene, false).iter().filter(|r| on_group(r)).count(), 2, "見えない子のゴースト");
    g.release(to);
    let moved = vec![(2, 8.0, 4.0), (2, 16.0, 4.0), (3, 8.0, 4.0), (3, 18.0, 4.0), (4, 16.0, 6.0)];
    assert_eq!(g.placed(), moved);
    assert_eq!(g.range(), Some((16.0, 22.0, vec![2, 3, 4])));

    let (mut g, t4) = setup();
    g.click(t4, Modifiers { shift: true, ..NONE });
    let (start, end, mut tracks) = g.range().unwrap();
    tracks.sort_unstable();
    assert_eq!((start, end, tracks), (0.0, 6.0, vec![1, 2, 3, 4]), "Shift は帯から");
}

/// 範囲に入っているマスターのテンポも、帯を掴んで一緒に動く。グループ自身のクリップやテンポは、セルになれないので
/// ゴーストも出ない。
#[test]
fn 帯で範囲を運ぶとマスターのレーンも付いて行く() {
    use common::model::{AutomationClip, AutomationLane, AutomationTarget, ClipContent, MASTER_TRACK_ID, TimeSelection};
    let mut g = grouped(false);
    g.app.edit_song(|song| {
        let content_id = song.alloc_content(ClipContent::Automation(Default::default()), String::new());
        let mut lane = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
        let id = lane.alloc_clip_id();
        lane.clips.push(AutomationClip { id, length_beats: 6.0, content_id, ..AutomationClip::default() });
        song.song_lanes.clear();
        song.push_lane(MASTER_TRACK_ID, lane);
        let t = song.track_by_id_mut(1).unwrap();
        for (id, start_beat) in [(30, 12.0), (31, 14.0)] {
            t.clips.push(Clip { id, start_beat, length_beats: 1.0, content_id: 1, ..Clip::default() });
        }
        t.next_clip_id = 32;
    });
    let tempo = |g: &Grid| g.app.cur.song_doc.song().song_lanes[0].clips[0].start_beat;
    let lane = common::model::AutomationLaneKey { track: MASTER_TRACK_ID, lane: g.app.cur.song_doc.song().song_lanes[0].id };
    let lanes = [1, 2, 3, MASTER_TRACK_ID].map(LaneRef::Track).into_iter().chain([LaneRef::Automation(lane)]).collect();
    g.app.cur.selection.time = TimeSelection::new(0.0, 16.0, lanes);

    let from = g.bar(5.0, 0.0);
    let to = g.at(0, 2, 40.0);
    g.press(from, NONE);
    let scene = g.hold(to, NONE);
    let in_group = g.ghosts(&scene, false).into_iter().filter(|r| r.x < g.origin.0 + 80.0).count();
    assert_eq!(in_group, 1, "グループの列は、まとめセルの分だけ");
    let back = g.bar(21.0, 0.0);
    g.hold(back, NONE);
    g.release(back);
    assert!((tempo(&g) - 16.0).abs() < 1e-6, "テンポ");
    assert!(g.placed().iter().all(|(_, start, _)| *start >= 16.0), "{:?}", g.placed());
}

/// ピアノロールのノートを選んでいても、Ctrl+クリックは塊のクリップを選ぶ (ノートの範囲を広げない)。
#[test]
fn ノートを選んでいても帯の_ctrl_クリックはクリップを選ぶ() {
    let mut g = grouped(true);
    let first = ClipKey { track_id: 2, clip_id: 10 };
    g.app.handle_event(AppEvent::SelectClip { target: first, additive: false });
    g.app.show_piano_roll();
    g.app.cur.view.look.panels.mixer_open = false; // アレンジの行が見えるように
    g.app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 1.0,
        lanes: vec![LaneRef::KeyTrack { clip: first, pitch: 60 }],
    });
    let pos = g.bar(9.0, 0.0);
    g.click(pos, CTRL);
    assert!(g.app.cur.selection.time.as_ref().unwrap().lanes.iter().all(|l| matches!(l, LaneRef::Track(_))));
    assert_eq!(g.app.arrangement_selected_clip_refs().len(), 4);
}

/// 1px に満たないクリップも、描いてある所で掴める。
#[test]
fn 引いた画面の短いクリップも掴める() {
    let mut g = grouped(true);
    g.app.edit_song(|song| {
        song.track_by_id_mut(3).unwrap().clips.clear();
        let t = song.track_by_id_mut(2).unwrap();
        t.clips.truncate(1);
        (t.clips[0].start_beat, t.clips[0].length_beats) = (4.25, 0.25);
    });
    g.app.cur.view.look.arrange_zoom_x = 2.0;
    let pos = g.bar(4.5, 0.0);
    g.click(pos, NONE);
    assert_eq!(g.range(), Some((4.25, 4.5, vec![2])));
}

/// 右クリックのメニューが帯の上に開いている間は、下の帯を掴まない。
#[test]
fn メニューの下の帯は掴まない() {
    let mut g = grouped(true);
    let pos = g.bar(3.0, 0.0);
    for just in [true, false] {
        g.frame(PointerFrame { pos: Some(pos), secondary_just_pressed: just, secondary_just_released: !just, ..PointerFrame::default() });
    }
    g.frame(PointerFrame { pos: Some(pos), ..PointerFrame::default() });
    assert!(g.app.cur.peph.clip_create_menu.is_some(), "メニューが開いている");
    g.drag((pos.0 + 4.0, pos.1 + 4.0), (pos.0 + 68.0, pos.1 + 4.0), NONE);
    // メニューの項目 (ここにクリップを作る) は働いてよい。
    let children: Placed = g.placed().into_iter().filter(|(track, ..)| *track != 1).collect();
    assert_eq!(children, BEFORE);
}

/// 帯の無い拍と Alt は、いままでどおり範囲。グループ自身のクリップは帯より先に当たる。
#[test]
fn 帯の外と_alt_は範囲でグループ自身のクリップが手前() {
    let mut g = grouped(true);
    let (from, to) = (g.bar(13.0, 0.0), g.bar(20.0, 0.0));
    g.drag(from, to, NONE);
    assert_eq!(g.placed(), BEFORE);
    assert_eq!(g.range().map(|r| r.2), Some(vec![1, 2, 3]), "中のトラックも入る");

    let (from, to) = (g.bar(1.0, 0.0), g.bar(5.0, 0.0));
    g.press(from, ALT);
    g.hold(to, ALT);
    g.release(to);
    assert_eq!(g.placed(), BEFORE);
    assert_eq!(g.range().map(|r| r.2), Some(vec![1, 2, 3]), "Alt");

    g.app.edit_song(|song| {
        let t = song.track_by_id_mut(1).unwrap();
        t.clips.push(Clip { id: 30, start_beat: 0.0, length_beats: 4.0, content_id: 1, ..Clip::default() });
        t.next_clip_id = 31;
    });
    g.app.handle_event(AppEvent::SetClipSelection(Vec::new()));
    let (from, to) = (g.bar(2.0, -5.0), g.bar(18.0, -5.0));
    g.drag(from, to, NONE);
    let mut want = BEFORE.to_vec();
    want.insert(0, (1, 16.0, 4.0));
    assert_eq!(g.placed(), want, "グループ自身のクリップだけが動く");
}

/// グループの行の上で引いた範囲は、中のトラックのクリップごと写る・複製される・消える。塊の一部だけの範囲も、その中を掴めば
/// 範囲で切った中身が動く。
#[test]
fn グループの行で引いた範囲を写す() {
    for collapsed in [false, true] {
        let case = format!("畳む = {collapsed}");
        let ranged = || {
            let mut g = grouped(collapsed);
            let (from, to) = (g.bar(16.0, 0.0), g.bar(8.0, 0.0));
            g.drag(from, to, NONE);
            assert_eq!(g.range(), Some((8.0, 16.0, vec![1, 2, 3])), "{case}");
            g
        };
        let mut want = BEFORE.to_vec();
        want.extend([(2, 24.0, 4.0), (3, 24.0, 4.0)]);
        want.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let mut g = ranged();
        let (from, to) = (g.bar(9.0, 0.0), g.bar(25.0, 0.0));
        g.drag(from, to, CTRL);
        assert_eq!(g.placed(), want, "{case}: Ctrl+ドラッグ");
        assert_eq!(g.range(), Some((24.0, 32.0, vec![1, 2, 3])), "{case}");
        g.app.handle_event(AppEvent::Undo);
        assert_eq!(g.placed(), BEFORE, "{case}: 1 手");

        let mut g = ranged();
        g.app.handle_event(AppEvent::Range(daw_gui::event_range::RangeEvent::Duplicate { unique: false }));
        assert_eq!(g.placed().iter().filter(|c| c.1 == 16.0).count(), 2, "{case}: 複製");
        let mut g = ranged();
        g.app.handle_event(AppEvent::DeleteTimeSelection);
        assert_eq!(g.placed(), [BEFORE[0], BEFORE[2]], "{case}: 削除");

        // Ctrl+C して、同じグループの行の 24 拍に貼る: 子はそれぞれ元のトラックへ。
        let mut g = ranged();
        let (from, to) = (g.bar(14.0, 0.0), g.bar(24.0, 0.0));
        g.key_at(from, PhysicalKey::Char('C'), CTRL);
        g.key_at(to, PhysicalKey::Char('V'), CTRL);
        assert_eq!(g.placed(), want, "{case}: 貼り付け");

        // 塊 (0〜6 拍) の一部。
        let mut g = grouped(collapsed);
        g.app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 4.0, lanes: [1, 2, 3].map(LaneRef::Track).to_vec() });
        let (from, to) = (g.bar(3.0, 0.0), g.bar(19.0, 0.0));
        g.drag(from, to, CTRL);
        let copies: Placed = g.placed().into_iter().filter(|c| c.1 >= 16.0).collect();
        assert_eq!(copies, [(2, 16.0, 4.0), (3, 18.0, 2.0)], "{case}: 範囲で切る");
    }
}

/// 空きから引いた範囲の左端は、マス (1 拍) の左の線、右端は最寄りの線。動かさないクリックは選択を外す。
#[test]
fn 範囲の左端はマスの左の線() {
    let mut g = grouped(false);
    for (from, to, want) in [(15.75, 20.75, (15.0, 21.0)), (20.75, 15.75, (15.0, 21.0)), (15.75, 21.25, (15.0, 21.0))] {
        let (from, to) = (g.bar(from, 24.0), g.bar(to, 24.0));
        g.drag(from, to, NONE);
        assert_eq!(g.range(), Some((want.0, want.1, vec![2])), "{from:?} から {to:?}");
    }
    let pos = g.bar(15.75, 24.0);
    g.click(pos, NONE);
    assert_eq!(g.range(), None, "クリック");
    // 最初のマスの左半分から、左端の外まで (マスを広げて、左隣の境界の掴み代を避ける)。
    g.app.cur.view.look.arrange_zoom_x = 23.0;
    g.app.edit_song(|song| song.track_by_id_mut(2).unwrap().clips.clear());
    let (from, to) = (g.bar(0.45, 24.0), g.bar(-0.1, 24.0));
    g.drag(from, to, NONE);
    assert_eq!(g.range(), Some((0.0, 1.0, vec![2])), "左端の外");
}

/// 選んでいるクリップの端を引くと、選んでいるクリップ全部の端が同じだけ動く。同じトラックの仲間どうしは、互いの手前で止まる。
/// 選んでいないクリップの端なら、それだけ。
#[test]
fn 選んだクリップの端をまとめて引く() {
    let all = || [(2, 10), (2, 11), (3, 12), (3, 13)].map(|(track_id, clip_id)| ClipKey { track_id, clip_id }).to_vec();
    let mut g = grouped(false);
    g.app.handle_event(AppEvent::SetClipSelection(all()));
    let (from, to) = (g.bar(11.8, 24.0), g.bar(15.8, 24.0));
    g.press(from, NONE);
    let scene = g.hold(to, NONE);
    let edge = g.bar(16.0, 0.0).0;
    let ghosts = scene.iter_rects().filter(|r| r.fill.a > 0.0 && r.fill.a < 1.0 && (r.rect.x + r.rect.w - edge).abs() < 1.5);
    let mut rows: Vec<i32> = ghosts.map(|r| r.rect.y.round() as i32).collect();
    rows.sort_unstable();
    rows.dedup();
    assert_eq!(rows.len(), 2, "伸びた先のゴーストが 2 行とも出る");
    g.release(to);
    assert_eq!(g.placed(), vec![(2, 0.0, 8.0), (2, 8.0, 8.0), (3, 2.0, 6.0), (3, 8.0, 8.0)], "右端");
    assert_eq!(g.range(), Some((0.0, 16.0, vec![2, 3])), "選択も付いて行く");
    g.app.handle_event(AppEvent::Undo);
    assert_eq!(g.placed(), BEFORE, "1 手");

    g.app.handle_event(AppEvent::SetClipSelection(vec![all()[1], all()[3]]));
    let (from, to) = (g.bar(8.2, 24.0), g.bar(4.2, 24.0));
    g.drag(from, to, NONE);
    assert_eq!(g.placed(), vec![(2, 0.0, 4.0), (2, 4.0, 8.0), (3, 2.0, 2.0), (3, 4.0, 8.0)], "左端。選んでいない隣は上書き");

    let mut g = grouped(false);
    g.app.handle_event(AppEvent::SetClipSelection(vec![all()[0], all()[2]]));
    let (from, to) = (g.bar(11.8, 24.0), g.bar(15.8, 24.0));
    g.drag(from, to, NONE);
    assert_eq!(g.placed(), vec![(2, 0.0, 4.0), (2, 8.0, 8.0), (3, 2.0, 4.0), (3, 8.0, 4.0)], "選んでいないクリップ");
}

/// 畳んで見えない子も、選んでいれば一緒に端が動き、グループの帯にゴーストが出る。
#[test]
fn 見えない子の端も一緒に引く() {
    let mut g = grouped(true);
    g.app.edit_song(|song| {
        let t = song.track_by_id_mut(4).unwrap();
        t.clips.push(Clip { id: 40, start_beat: 0.0, length_beats: 12.0, content_id: 1, ..Clip::default() });
        t.next_clip_id = 41;
    });
    let lanes = [1, 2, 3, 4].map(LaneRef::Track).to_vec();
    g.app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 12.0, lanes });
    let (from, to) = (g.bar(11.8, 24.0), g.bar(15.8, 24.0));
    g.press(from, NONE);
    let scene = g.hold(to, NONE);
    let on_bars = |scene: &_, g: &Grid| g.ghosts(scene, false).iter().filter(|r| r.y < from.1 - 12.0).count();
    assert_eq!(on_bars(&scene, &g), 4, "帯のゴースト");
    let scene = g.hold((to.0, to.1 + 48.0), NONE);
    assert_eq!(on_bars(&scene, &g), 4, "縦にずれても");
    g.release(to);
    assert_eq!(g.placed(), vec![(2, 0.0, 8.0), (2, 8.0, 8.0), (3, 2.0, 6.0), (3, 8.0, 8.0), (4, 0.0, 16.0)]);
}

/// セッションビュー (帯と Mixer) へ落とすと、子はそれぞれ自分の行の、指したシーンのセルになる。離した後はまとめセルを選ぶ。
#[test]
fn 帯をセッションビューへ運ぶ() {
    for (collapsed, band) in [(false, false), (true, false), (false, true), (true, true)] {
        let case = format!("畳む = {collapsed}, 帯 = {band}");
        let mut g = grouped(collapsed);
        let from = g.bar(9.0, 0.0);
        let pane = g.app.cur.peph.launcher_pane_rect;
        // 3 つめのシーン (子のセルは無い)。
        let to = if band { (pane.x + 60.0 + 2.0 * 96.0, from.1) } else { g.at(0, 2, 40.0) };
        g.press(from, NONE);
        let scene = g.hold(to, NONE);
        assert!(!g.ghosts(&scene, false).is_empty(), "{case}: ゴースト");
        g.release(to);
        let slots: Vec<(u32, u32)> = g.cells().into_iter().map(|(track, scene, _)| (track, scene)).collect();
        assert_eq!(slots, [(2, 0), (2, 2), (3, 1), (3, 2)], "{case}");
        assert_eq!(g.placed(), vec![(2, 0.0, 4.0), (3, 2.0, 4.0)], "{case}: 運んだ分はアレンジから消える");
        assert_eq!(g.app.launcher_focus(), Some(LauncherFocus { row: LauncherRow::Track(1), scene_index: 2 }), "{case}");
    }
}

/// Ctrl+Tab で別のタブへ運ぶと、畳んで見えない子のクリップも、それぞれ別の行へ入る。
#[test]
fn 帯を別のタブへ運ぶ() {
    for collapsed in [false, true] {
        let mut g = grouped(collapsed);
        let source = g.app.pk();
        let look = g.app.cur.view.look.clone();
        g.app.handle_event(AppEvent::Tab(TabEvent::New));
        let target = g.app.pk();
        g.app.cur.view.look = look;
        g.app.edit_song(|song| {
            let track = song.tracks[0].clone();
            song.tracks = (1..=4).map(|id| common::model::Track { id, name: format!("T{id}"), ..track.clone() }).collect();
            song.ids.next_track_id = 5;
        });
        g.app.handle_event(AppEvent::Tab(TabEvent::Switch(source)));
        g.frame(PointerFrame::default());

        let from = g.bar(8.5, 0.0);
        g.press(from, NONE);
        g.hold((from.0 + 20.0, from.1), NONE);
        let pointer = PointerFrame { pos: Some(from), primary_pressed: true, modifiers: CTRL, ..PointerFrame::default() };
        let key = KeyEvent { physical_key: PhysicalKey::Tab, state: ElementState::Pressed, repeat: false, text: None };
        g.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
        g.hold(from, NONE);
        assert_eq!(g.app.pk(), target);
        g.hold(from, NONE);
        g.release(from);
        let rows: Vec<(u32, f64)> = g.placed().into_iter().map(|(track, _, len)| (track, len)).collect();
        assert_eq!(rows, [(1, 4.0), (2, 4.0)], "畳む = {collapsed}");
        g.app.handle_event(AppEvent::Tab(TabEvent::Switch(source)));
        assert_eq!(g.placed(), BEFORE, "元のタブはそのまま");
    }
}

/// 畳んだ子のクリップの色・位置・選択を変えると、次のフレームの帯も変わる (前の絵が残らない)。
#[test]
fn 畳んだ子を変えると帯も変わる() {
    let mut g = grouped(true);
    let shot = |g: &mut Grid| -> Vec<String> {
        let scene = g.frame(PointerFrame::default());
        let (_, y) = g.bar(0.0, 0.0);
        let on_row = scene.iter_rects().filter(|r| r.rect.h < 24.0 && (r.rect.y - y).abs() < 14.0);
        on_row.map(|r| format!("{:?} {:?}", r.rect, r.fill)).collect()
    };
    let mut last = shot(&mut g);
    let edits: [fn(&mut Clip); 4] =
        [|c| c.start_beat = 1.0, |c| c.length_beats = 2.0, |c| c.color = Some([1.0, 0.0, 0.5]), |c| c.muted = true];
    for (i, edit) in edits.into_iter().enumerate() {
        g.app.edit_song(|song| edit(&mut song.track_by_id_mut(2).unwrap().clips[0]));
        let now = shot(&mut g);
        assert_ne!(now, last, "{i}");
        last = now;
    }
    g.app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 2, clip_id: 10 }]));
    assert_ne!(shot(&mut g), last, "選択");
}

/// 明るい色と暗い色の帯。絵は `target/theme_shots/mixer_launcher_group_bars_*.png` に残る (目で見るため)。
#[test]
fn 帯の絵() {
    let Some(mut renderer) = gpu::open(W, H) else { return };
    for (name, collapsed, theme) in [("open", false, "dark"), ("closed", true, "dark"), ("light", true, "light")] {
        let mut g = grouped(collapsed);
        g.app.handle_event(AppEvent::SetTheme(theme.to_string()));
        g.app.edit_song(|song| {
            for (track, color) in [(2, [1.0, 0.9, 0.2]), (3, [0.02, 0.03, 0.2])] {
                song.track_by_id_mut(track).unwrap().clips.iter_mut().for_each(|c| c.color = Some(color));
            }
            let own = Clip { id: 30, start_beat: 10.0, length_beats: 6.0, content_id: 1, ..Clip::default() };
            song.track_by_id_mut(1).unwrap().clips.push(own);
            let muted = Clip { id: 31, start_beat: 2.5, length_beats: 2.0, content_id: 1, muted: true, ..Clip::default() };
            song.track_by_id_mut(1).unwrap().clips.push(muted);
        });
        g.app.cur.view.look.arrange_track_row_h = if name == "closed" { 24.0 } else { 56.0 };
        g.app.cur.view.look.arrange_zoom_x = 24.0;
        g.app.handle_event(AppEvent::SetClipSelection(vec![ClipKey { track_id: 2, clip_id: 10 }, ClipKey { track_id: 3, clip_id: 12 }]));
        render(&mut renderer, &g.app, &format!("group_bars_{name}"));
    }
}
