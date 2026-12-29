//! クリップとセルを運ぶ規則の表: 掴む物 (アレンジのクリップ / 帯のセル / Mixer のセル) × 行き先 (アレンジ / 帯 / Mixer と、別の
//! タブの同じ 3 つ) × 指す行 (トラック / レーン / グループ / グループの子 / マスター / マスターのレーン) を、実ポインタで全部通す。
//!
//! どの組でも、掴んだ物は指した行にだけ入り (置けない行なら、何も起きない)、運ばなかった物は元の所に残る。

use std::collections::HashMap;

use common::model::{AutomationLaneKey, ClipContent, LaneRef, LauncherLayout, MASTER_TRACK_ID, Song, TimeSelection};
use common::protocol::ProjectKey;
use daw_gui::app::AppEvent;
use daw_gui::event_launcher::{LauncherCellKey, LauncherPane, LauncherRow};
use daw_gui::event_tabs::TabEvent;
use daw_gui::state::SelectionState;
use daw_gui::widgets::arrangement::{ArrangementRow, ArrangementRowKey};
use daw_ui_core::{FrameInput, PointerFrame};
use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey};

use crate::mixer_launcher_input::Grid;
use crate::mixer_launcher_visual::{H, W};

const T1: LauncherRow = LauncherRow::Track(1);
const T2: LauncherRow = LauncherRow::Track(2);
const T3: LauncherRow = LauncherRow::Track(3);
/// 純粋なグループ (子は 5)。
const GROUP: LauncherRow = LauncherRow::Track(4);
const CHILD: LauncherRow = LauncherRow::Track(5);
const L1: LauncherRow = lane(1);
const L2: LauncherRow = lane(2);
const MASTER: LauncherRow = LauncherRow::Track(MASTER_TRACK_ID);
const MASTER_LANE: LauncherRow = lane(MASTER_TRACK_ID);
const POINTED: [LauncherRow; 9] = [T1, L1, T2, L2, T3, GROUP, CHILD, MASTER, MASTER_LANE];

/// どの行も空いているシーンと拍 (掴む物は、どれもシーン 0 と拍 0 から 4)。
const TO_SCENE: usize = 2;
const TO_BEAT: f32 = 10.0;
/// 拍の幅 (px)。
const ZOOM: f32 = 10.0;

const fn lane(track: u32) -> LauncherRow {
    LauncherRow::Lane(AutomationLaneKey { track, lane: 1 })
}

fn is_lane(row: LauncherRow) -> bool {
    row.lane_key().is_some()
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
enum Face {
    Arranger,
    Band,
    Mixer,
}
const FACES: [Face; 3] = [Face::Arranger, Face::Band, Face::Mixer];

/// 曲にある物 1 つ: (アレンジか, 行, 拍かシーン, 中身の印)。
type Item = (bool, LauncherRow, i64, i64);

/// 中身の印 = 音符の高さか、オートメーションの点の値。写すと変わる id には頼らない。
fn tag(song: &Song, content_id: u32) -> i64 {
    match &song.clip_contents[&content_id] {
        ClipContent::Midi(m) => i64::from(m.notes[0].pitch),
        #[allow(clippy::cast_possible_truncation)]
        ClipContent::Automation(a) => (a.points[0].value * 200.0).round() as i64,
        _ => panic!("この曲に無い種類"),
    }
}

fn items(song: &Song) -> Vec<Item> {
    #[allow(clippy::cast_possible_truncation)]
    let beat = |b: f64| (b * 100.0).round() as i64;
    let scene = |id: u32| song.scenes.iter().position(|s| s.id == id).expect("シーン") as i64;
    let mut out = Vec::new();
    for t in &song.tracks {
        out.extend(t.clips.iter().map(|c| (true, LauncherRow::Track(t.id), beat(c.start_beat), tag(song, c.content_id))));
        out.extend(t.session_clips.iter().map(|c| (false, LauncherRow::Track(t.id), scene(c.scene_id), tag(song, c.clip.content_id))));
    }
    let owned = song.tracks.iter().flat_map(|t| t.automation_lanes.iter().map(|l| (t.id, l)));
    for (track, l) in owned.chain(song.song_lanes.iter().map(|l| (MASTER_TRACK_ID, l))) {
        let row = LauncherRow::Lane(AutomationLaneKey { track, lane: l.id });
        out.extend(l.clips.iter().map(|c| (true, row, beat(c.start_beat), tag(song, c.content_id))));
        out.extend(l.session_clips.iter().map(|c| (false, row, scene(c.scene_id), tag(song, c.clip.content_id))));
    }
    out.sort_by_key(|i| (i.3, i.0, i.2));
    out
}

/// T1 (レーン付き)・T2 (レーン付き)・T3・グループとその子・マスターのレーン。子とグループの外の行に、アレンジの拍 0 とシーン 0 の物を
/// 1 つずつ置く。印は `base` から。
fn song(base: i64) -> Song {
    use serde_json::json;
    let mut contents = serde_json::Map::new();
    let mut next = base;
    let mut content = |lane: bool| {
        next += 1;
        let id = next - base;
        let c = if lane {
            json!({ "type": "Automation", "points": [{ "id": 1, "time_beat": 0.0, "value": next as f64 / 200.0, "curve": "Linear" }], "next_point_id": 2 })
        } else {
            json!({ "type": "Midi", "notes": [{ "id": 1, "pitch": next, "velocity": 100, "start_beat": 0.0, "duration_beats": 1.0 }], "next_note_id": 2 })
        };
        contents.insert(id.to_string(), c);
        id
    };
    let mut pair = |lane: bool| {
        let clip = |id: i64, content_id: i64| json!({ "id": id, "start_beat": 0.0, "length_beats": 4.0, "content_id": content_id });
        (json!([clip(1, content(lane))]), json!([{ "scene_id": 1, "clip": clip(2, content(lane)) }]))
    };
    let mut auto_lane = || {
        let (clips, cells) = pair(true);
        json!({ "id": 1, "target": { "TrackBuiltin": "Volume" }, "default_value": 1.0, "height_px": 24, "clips": clips, "session_clips": cells, "next_clip_id": 3 })
    };
    let mut lanes = [auto_lane(), auto_lane(), auto_lane()].into_iter();
    // テンポのレーンはセルを持てず、セッションの面の並びに入らない。
    let song_lanes = json!([{ "id": 2, "target": "SongTempo", "default_value": 120.0, "height_px": 24, "clips": [] }, lanes.next()]);
    let tracks: Vec<_> = (1..=5)
        .map(|i| {
            let (clips, cells) = if i <= 3 { pair(false) } else { (json!([]), json!([])) };
            let lanes = if i <= 2 { json!([lanes.next()]) } else { json!([]) };
            json!({ "id": i, "name": format!("T{i}"), "volume": 1.0, "pan": 0.0, "muted": false, "solo": false,
                "parent_group_id": (i == 5).then_some(4), "clips": clips, "session_clips": cells, "next_clip_id": 3, "automation_lanes": lanes })
        })
        .collect();
    let song = json!({
        "project_id": base + 1, "bpm": 120.0, "time_sig": [4, 4], "length_beats": 32.0, "tracks": tracks, "next_track_id": 6, "song_lanes": song_lanes,
        "scenes": [{ "id": 1 }, { "id": 2 }, { "id": 3 }], "next_scene_id": 4,
        "clip_contents": contents, "clip_content_names": {}, "next_content_id": 100,
    });
    let mut song: Song = serde_json::from_value(song).expect("曲");
    song.ensure_ids();
    song.ensure_clip_contents();
    song.normalize_session();
    song
}

/// 行の置かれた所 (どのタブでも同じ)。
struct Places {
    /// 帯と Mixer のセル: (面, 行, シーン) → 本体の点。
    cells: HashMap<(Face, LauncherRow, usize), (f32, f32)>,
    /// アレンジの行の上端と高さ。
    rows: HashMap<LauncherRow, (f32, f32)>,
    /// アレンジの拍 0。
    x0: f32,
}

struct Table {
    g: Grid,
    here: ProjectKey,
    other: ProjectKey,
    places: Places,
}

impl Table {
    fn open() -> Self {
        let mut g = Grid::open();
        let here = g.app.pk();
        g.app.handle_event(AppEvent::Tab(TabEvent::New));
        let other = g.app.pk();
        for (tab, base) in [(other, 40), (here, 0)] {
            g.app.handle_event(AppEvent::Tab(TabEvent::Switch(tab)));
            g.app.cur.song_doc.replace_song(song(base));
            let look = &mut g.app.cur.view.look;
            look.panels = common::model::PanelLayout { mixer_open: true, editor_open: false, mixer_frac: 0.4, ..Default::default() };
            look.mixer_launcher_open = true;
            look.launcher_layout = LauncherLayout::Both;
            look.expanded_automation_tracks = [1, 2].into();
            look.master_row_automation_expanded = true;
            (look.arrange_zoom_x, look.arrange_track_row_h) = (ZOOM, 24.0);
        }
        g.app.ui_prefs.mixer_launcher_rows = 4;
        let places = places(&mut g);
        Self { g, here, other, places }
    }

    /// 掴む前の形に戻す。戻り値 = このタブと、別のタブの中身。
    fn reset(&mut self) {
        for (tab, base) in [(self.other, 40), (self.here, 0)] {
            self.g.app.handle_event(AppEvent::Tab(TabEvent::Switch(tab)));
            self.g.app.cur.song_doc.replace_song(song(base));
            self.g.app.cur.selection = SelectionState::default();
        }
    }

    fn items_in(&mut self, tab: ProjectKey) -> Vec<Item> {
        self.g.app.handle_event(AppEvent::Tab(TabEvent::Switch(tab)));
        items(self.g.app.cur.song_doc.song())
    }

    fn select(&mut self, face: Face, rows: &[LauncherRow]) {
        let sel = &mut self.g.app.cur.selection;
        if face == Face::Arranger {
            let lanes = rows.iter().map(|r| r.lane_key().map_or(LaneRef::Track(r.track_id()), LaneRef::Automation));
            sel.time = TimeSelection::new(0.0, 4.0, lanes.collect());
        } else {
            let cell = |r: &LauncherRow| match r.lane_key() {
                Some(k) => LauncherCellKey::Lane(common::model::AutomationClipKey { track: k.track, lane: k.lane, clip: 2 }),
                None => LauncherCellKey::Track(common::model::ClipKey { track_id: r.track_id(), clip_id: 2 }),
            };
            sel.selected_launcher_cells = rows.iter().map(cell).collect();
        }
    }

    /// `face` の行 `row` の物を掴む所 (クリップは上の帯)。
    fn grab_at(&self, face: Face, row: LauncherRow) -> (f32, f32) {
        match face {
            Face::Arranger => (self.places.x0 + 2.0 * ZOOM, self.places.rows[&row].0 + 5.0),
            _ => self.places.cells[&(face, row, 0)],
        }
    }

    /// 行 `row` を指して離す所。その面に無い行なら `None`。
    fn drop_at(&self, face: Face, row: LauncherRow) -> Option<(f32, f32)> {
        match face {
            Face::Arranger => self.places.rows.get(&row).map(|(top, h)| (self.places.x0 + TO_BEAT * ZOOM, top + h * 0.5)),
            Face::Band if row == MASTER => {
                let (x, _) = self.places.cells[&(Face::Band, T1, TO_SCENE)];
                self.places.rows.get(&row).map(|(top, h)| (x, top + h * 0.5))
            }
            _ => self.places.cells.get(&(face, row, TO_SCENE)).copied(),
        }
    }

    /// `rows` を選んで `grabbed` を掴み、`to` で離す。`other` なら、途中で別のタブへ移る。戻り値 = 2 つのタブの中身。
    fn carry(&mut self, from: Face, rows: &[LauncherRow], grabbed: LauncherRow, to: (f32, f32), other: bool) -> (Vec<Item>, Vec<Item>) {
        self.reset();
        self.select(from, rows);
        let at = self.grab_at(from, grabbed);
        self.g.frame(PointerFrame { pos: Some(at), ..PointerFrame::default() });
        self.g.press(at, Modifiers::default());
        let at = (at.0 + 12.0, at.1);
        self.g.hold(at, Modifiers::default());
        if other {
            let modifiers = Modifiers { ctrl: true, ..Modifiers::default() };
            let pointer = PointerFrame { pos: Some(at), primary_pressed: true, modifiers, ..PointerFrame::default() };
            let key = KeyEvent { physical_key: PhysicalKey::Tab, state: ElementState::Pressed, repeat: false, text: None };
            self.g.input(FrameInput { pointer, keyboard: vec![key], ..FrameInput::default() });
            self.g.hold(at, Modifiers::default());
            assert_eq!(self.g.app.pk(), self.other, "タブを替えた");
        }
        self.g.hold(to, Modifiers::default());
        self.g.hold(to, Modifiers::default());
        self.g.release(to);
        self.g.frame(PointerFrame::default());
        (self.items_in(self.here), self.items_in(self.other))
    }
}

/// 全部の行の置かれた所を、ポインタを乗せて探す。
#[allow(clippy::cast_precision_loss)]
fn places(g: &mut Grid) -> Places {
    let mut found: HashMap<(Face, LauncherRow, usize), Vec<(f32, f32)>> = HashMap::new();
    g.frame(PointerFrame::default());
    for y in (0..H).step_by(6) {
        for x in (0..W).step_by(12) {
            let pos = (x as f32, y as f32);
            let pane = g.app.cur.peph.launcher_pane_rect;
            // アレンジは見ない (帯の右)。
            if y as f32 >= pane.y && (y as f32) < pane.y + pane.h && !pane.contains(pos.0, pos.1) {
                continue;
            }
            g.frame(PointerFrame { pos: Some(pos), ..PointerFrame::default() });
            for (face, pane) in [(Face::Band, LauncherPane::Band), (Face::Mixer, LauncherPane::Mixer)] {
                if let Some(at) = g.app.cur.launcher.hover[pane as usize] {
                    found.entry((face, at.row, at.scene_index)).or_default().push(pos);
                }
            }
        }
    }
    // 記号 (左の 20px) を避けて、本体の右寄りの点。
    let body = |v: &Vec<(f32, f32)>| {
        let (left, right) = v.iter().fold((f32::MAX, 0.0_f32), |(l, r), p| (l.min(p.0), r.max(p.0)));
        (left + (right - left) * 0.7, v[v.len() / 2].1)
    };
    let cells: HashMap<_, _> = found.iter().map(|(k, v)| (*k, body(v))).collect();
    let pane = g.app.cur.peph.launcher_pane_rect;
    let rows = g.app.cur.peph.last_arrange_rows.clone();
    let key = |r: &ArrangementRow| match r.key {
        ArrangementRowKey::Track(id) => LauncherRow::Track(id),
        ArrangementRowKey::Lane(k) => LauncherRow::Lane(k),
    };
    // 行 T1 の中身は 24px (点は 6px おき) なので、一番上に当たった点から 1 目盛の内側に上端がある。
    let top_of = |row| rows.iter().find(|r| key(r) == row).expect("行").content_top;
    let first = found[&(Face::Band, T1, 0)][0].1;
    let origin = (0..6).map(|d| first - d as f32).find(|y| hovered(g, (cells[&(Face::Band, T1, 0)].0, y - 1.0)) != Some(T1)).expect("上端") - top_of(T1);
    let rows = rows.iter().map(|r| (key(r), (origin + r.content_top, r.height))).collect();
    let places = Places { cells, rows, x0: pane.x + pane.w };
    for row in POINTED {
        let (top, h) = places.rows[&row];
        assert!(top + h <= pane.y + pane.h, "{row:?} がアレンジに見えている");
        for face in [Face::Band, Face::Mixer].into_iter().filter(|_| row != MASTER) {
            for scene in [0, TO_SCENE] {
                assert!(places.cells.contains_key(&(face, row, scene)), "{face:?} の {row:?} のシーン {scene}");
            }
        }
    }
    places
}

fn hovered(g: &mut Grid, pos: (f32, f32)) -> Option<LauncherRow> {
    g.frame(PointerFrame { pos: Some(pos), ..PointerFrame::default() });
    g.app.cur.launcher.hover[LauncherPane::Band as usize].map(|at| at.row)
}

/// 選んだ組・行き先の面・別のタブか・トラックを何本ずらしたか。
type Shift = (usize, Face, bool, i64);

/// まとめて選ぶ行の組。
const GROUPS: [&[LauncherRow]; 8] = [&[T1], &[T2], &[L1], &[T1, T2], &[T1, L1], &[T2, L1], &[T1, L1, T2], &[T2, MASTER_LANE]];

/// 掴む物の面ごとに、全部の組を通す。`follow` = アレンジのクリップに、そのトラックのオートメーションも付いて動く設定。
fn check(from: Face, follow: bool) {
    let mut t = Table::open();
    t.g.app.ui_prefs.automation_follows_clips = follow;
    let (here0, other0) = (items(&song(0)), items(&song(40)));
    let tag_of = |row| here0.iter().find(|i| (i.0, i.1) == (from == Face::Arranger, row)).expect("掴む物").3;
    let mut wrong = Vec::new();
    let mut tried = 0;
    // 掴んだ物を指した行に置けた組の、終わった形。まとめて選んだら、どれを掴んでも、同じだけずらせば同じ形になる。
    let mut shapes: HashMap<Shift, (LauncherRow, Vec<Item>)> = HashMap::new();
    for (n, rows) in GROUPS.iter().enumerate() {
        for &grabbed in *rows {
            for (into, other) in FACES.iter().flat_map(|f| [(*f, false), (*f, true)]) {
                for pointed in POINTED {
                    let Some(to) = t.drop_at(into, pointed) else { continue };
                    tried += 1;
                    let (here, there) = t.carry(from, rows, grabbed, to, other);
                    let name = format!("{from:?} {rows:?} の {grabbed:?} → {into:?} (別のタブ {other}) の {pointed:?}");
                    let (after, before) = if other { (&there, &other0) } else { (&here, &here0) };
                    let mut fail = |why: &str| wrong.push(format!("{name}: {why}\n    {after:?}"));
                    if other && here != here0 {
                        fail("元のタブが変わった");
                    }
                    // 選ばなかった物は動かない (付いて動くレーンのほか)。
                    let moved: Vec<i64> = rows.iter().map(|r| tag_of(*r)).collect();
                    let follows = |i: &Item| follow && i.0 && is_lane(i.1) && rows.contains(&LauncherRow::Track(i.1.track_id()));
                    if before.iter().any(|i| (other || !(moved.contains(&i.3) || follows(i))) && !after.contains(i)) {
                        fail("運ばなかった物が無くなった");
                    }
                    // 選んだ物は、同じタブなら 1 つのまま、別のタブなら増えても 1 つ。
                    let count = |tag: i64| after.iter().filter(|i| i.3 == tag).count();
                    if moved.iter().any(|tag| if other { count(*tag) > 1 } else { count(*tag) != 1 }) || after.len() > before.len() + moved.len() {
                        fail("選んだ物の数が違う");
                    }
                    let grab_tag = tag_of(grabbed);
                    let landed = after.iter().find(|i| i.3 == grab_tag && (other || !here0.contains(i)));
                    let in_arranger = from == Face::Arranger && into == Face::Arranger && !other;
                    let want = if is_lane(pointed) == is_lane(grabbed) && ![GROUP, MASTER].contains(&pointed) {
                        // オートメーションのクリップとセルは、別のタブのアレンジへ運べない。
                        let carries = !(other && is_lane(grabbed) && (from == Face::Arranger || into == Face::Arranger));
                        carries.then_some(pointed)
                    } else if in_arranger && is_lane(grabbed) {
                        // アレンジの中のオートメーションクリップは、ほかの行の上では自分のレーンの中を横に動く。
                        Some(grabbed)
                    } else if in_arranger && pointed != MASTER_LANE && is_lane(pointed) {
                        // アレンジの中のクリップは、レーンの上でも、その持ち主の行の上にいる。
                        Some(LauncherRow::Track(pointed.track_id()))
                    } else {
                        None
                    };
                    // まとめて選んだオートメーションクリップは、アレンジの中では縦に動かない。持ち主のトラックを置けなければ、一緒に残る。
                    let want = if in_arranger && is_lane(grabbed) && rows.len() > 1 {
                        let owner_stays = rows.contains(&LauncherRow::Track(grabbed.track_id()))
                            && [GROUP, MASTER].contains(&LauncherRow::Track(pointed.track_id()));
                        (!owner_stays).then_some(grabbed)
                    } else {
                        want
                    };
                    if landed.map(|i| i.1) != want {
                        fail(&format!("掴んだ物が {:?} に入った ({want:?} のはず)", landed.map(|i| i.1)));
                    }
                    // セルに置いた物は、指したシーンに居る。
                    if into != Face::Arranger && landed.is_some_and(|i| i.2 != TO_SCENE as i64) {
                        fail("掴んだ物が指したシーンに居ない");
                    }
                    // 残ったトラックのオートメーションも、元の所に残る。
                    let stayed = |i: &Item| i.0 && after.contains(i);
                    let owners = before.iter().filter(|i| in_arranger && stayed(i) && rows.contains(&i.1) && !is_lane(i.1));
                    for owner in owners {
                        if before.iter().any(|i| i.0 && is_lane(i.1) && i.1.track_id() == owner.1.track_id() && !stayed(i)) {
                            fail("残ったトラックのオートメーションだけが動いた");
                        }
                    }
                    if landed.is_none() && after != before {
                        fail("掴んだ物が動かないのに、ほかの物が動いた");
                    }
                    let pos = |row| POINTED.iter().filter(|r| !is_lane(**r)).position(|r| *r == row);
                    if let (Some(_), Some(a), Some(b)) = (landed, pos(grabbed), pos(pointed)) {
                        let key = (n, into, other, b as i64 - a as i64);
                        let first = shapes.entry(key).or_insert_with(|| (grabbed, after.clone()));
                        if first.1 != *after {
                            fail(&format!("{:?} を掴んだときと違う: {:?}", first.0, first.1));
                        }
                    }
                }
            }
        }
    }
    println!("{from:?} (付いて動く {follow}): {tried} 組");
    assert!(wrong.is_empty(), "{} / {tried} 組\n{}", wrong.len(), wrong.join("\n"));
}

#[test]
fn アレンジのクリップを運ぶ表() {
    check(Face::Arranger, false);
}

#[test]
fn アレンジのクリップをオートメーションごと運ぶ表() {
    check(Face::Arranger, true);
}

#[test]
fn 帯のセルを運ぶ表() {
    check(Face::Band, false);
}

#[test]
fn 格子のセルを運ぶ表() {
    check(Face::Mixer, false);
}

/// 範囲で選んだクリップの一部をセルへ運ぶと、その分だけがセルになり、残りはアレンジに残る。Ctrl (写し) なら元はそのまま。範囲に
/// 入っているレーンのクリップも、同じ分だけ運ぶ (`follow` = トラックに付いて動く設定でも、二重に運ばない)。
#[test]
fn 選んだ範囲の分だけをセルへ運ぶ() {
    let mut t = Table::open();
    for (follow, copy) in [(false, false), (true, false), (false, true), (true, true)] {
        t.reset();
        t.g.app.ui_prefs.automation_follows_clips = follow;
        let modifiers = Modifiers { ctrl: copy, ..Modifiers::default() };
        t.g.app.cur.selection.time = TimeSelection::new(1.0, 3.0, vec![LaneRef::Track(1), LaneRef::Automation(L1.lane_key().unwrap())]);
        let at = t.grab_at(Face::Arranger, T1);
        let to = t.places.cells[&(Face::Mixer, T1, TO_SCENE)];
        t.g.press(at, Modifiers::default());
        t.g.hold(to, modifiers);
        t.g.hold(to, modifiers);
        t.g.release(to);
        let song = t.g.app.cur.song_doc.song();
        let track = &song.tracks[0];
        let lane = &track.automation_lanes[0];
        let mut left = [track.clips.iter().map(|c| (c.start_beat, c.length_beats)).collect::<Vec<_>>(), lane.clips.iter().map(|c| (c.start_beat, c.length_beats)).collect()];
        left.iter_mut().for_each(|v| v.sort_by(|a, b| a.0.total_cmp(&b.0)));
        let want = if copy { vec![(0.0, 4.0)] } else { vec![(0.0, 1.0), (3.0, 1.0)] };
        assert_eq!(left, [want.clone(), want], "付いて動く {follow} / 写し {copy}");
        let scene = song.scenes[TO_SCENE].id;
        let cell = &track.session_clip(scene).expect("トラックのセル").clip;
        assert_eq!((cell.start_beat, cell.length_beats, cell.content_offset_beats), (0.0, 2.0, 1.0));
        assert_eq!(lane.session_clip(scene).expect("レーンのセル").clip.length_beats, 2.0);
        assert_eq!((track.session_clips.len(), lane.session_clips.len()), (2, 2), "ほかのシーンには入らない");
    }
}

/// 範囲で選んだオートメーションは、時間の重なるトラックのクリップと同じシーンへ入る (`follow` に依らず、別のトラックへ運んでも)。
/// どのクリップとも重ならないオートメーションを掴んだら、それが指したセルに入り、クリップは次のシーンへ回る。
#[test]
fn オートメーションは重なるクリップと同じシーンへ入る() {
    let mut t = Table::open();
    for (follow, (track, lane), alone) in
        [false, true].into_iter().flat_map(|f| [(T1, L1), (T2, L2)].map(|to| (f, to))).flat_map(|(f, to)| [(f, to, false), (f, to, true)])
    {
        t.reset();
        t.g.app.ui_prefs.automation_follows_clips = follow;
        // トラックは拍 0 から 4 と 4 から 8、レーンは後ろのクリップの下 (`alone` なら、その後ろの 8 から 12) だけ。
        let at = if alone { 8.0 } else { 4.0 };
        t.g.app.edit_song(|song| {
            let t1 = song.tracks.iter_mut().find(|t| t.id == 1).expect("T1");
            t1.automation_lanes[0].clips[0].start_beat = at;
            let second = common::model::Clip { id: 9, start_beat: 4.0, ..t1.clips[0].clone() };
            t1.clips.push(second);
        });
        let lanes = vec![LaneRef::Track(1), LaneRef::Automation(L1.lane_key().unwrap())];
        t.g.app.cur.selection.time = TimeSelection::new(0.0, 12.0, lanes);
        let (grab, pointed) = if alone { (L1, lane) } else { (T1, track) };
        #[allow(clippy::cast_possible_truncation)]
        let grab = (t.places.x0 + (if alone { at as f32 } else { 0.0 } + 2.0) * ZOOM, t.places.rows[&grab].0 + 5.0);
        let to = t.places.cells[&(Face::Mixer, pointed, 0)];
        t.g.frame(PointerFrame { pos: Some(grab), ..PointerFrame::default() });
        t.g.press(grab, Modifiers::default());
        t.g.hold(to, Modifiers::default());
        t.g.hold(to, Modifiers::default());
        t.g.release(to);
        let base = items(&song(0));
        let tag_of = |row| base.iter().find(|i| (i.0, i.1) == (true, row)).expect("運ぶ物").3;
        let after = items(t.g.app.cur.song_doc.song());
        let scenes = |row, tag| after.iter().filter(|i| (i.0, i.1, i.3) == (false, row, tag)).map(|i| i.2).collect::<Vec<_>>();
        let name = format!("付いて動く {follow} / {track:?} / 重ならない {alone}");
        assert_eq!(scenes(track, tag_of(T1)), if alone { [1, 2] } else { [0, 1] }, "{name}: クリップ");
        assert_eq!(scenes(lane, tag_of(L1)), [if alone { 0 } else { 1 }], "{name}: オートメーション");
        assert!(!after.iter().any(|i| i.0 && [tag_of(T1), tag_of(L1)].contains(&i.3)), "{name}: アレンジには残らない");
    }
}

/// クリップと重ならないオートメーションを掴んでセルへ運ぶと、残りは全部の行で同じだけ後へ回り、同じ拍の物は同じシーンに入る。
#[test]
fn 掴んだオートメーションと同じ拍の物は指したシーンに揃う() {
    let mut t = Table::open();
    for (far_clip, own_clip) in [(false, true), (true, true), (false, false), (true, false)] {
        t.reset();
        t.g.app.ui_prefs.automation_follows_clips = false;
        // T1 と T2 のクリップは拍 0 から 4、2 本のレーンは 8 から 12。`far_clip` なら T2 の 8 から 12 にもクリップがある。
        // `own_clip` でなければ、掴むレーンの持ち主 (T1) にはクリップが無い (グループやマスターのレーンと同じ)。
        t.g.app.edit_song(|song| {
            if !own_clip {
                song.tracks.iter_mut().filter(|t| t.id == 1).for_each(|t| t.clips.clear());
            }
            for track in song.tracks.iter_mut().filter(|t| t.id <= 2) {
                track.automation_lanes[0].clips[0].start_beat = 8.0;
                if far_clip && track.id == 2 {
                    let far = common::model::Clip { id: 9, start_beat: 8.0, ..track.clips[0].clone() };
                    track.clips.push(far);
                }
            }
        });
        let lanes = [T1, L1, T2, L2].map(|row| row.lane_key().map_or_else(
            || LaneRef::Track(if row == T1 { 1 } else { 2 }),
            LaneRef::Automation,
        ));
        t.g.app.cur.selection.time = TimeSelection::new(0.0, 12.0, lanes.to_vec());
        let grab = (t.places.x0 + 10.0 * ZOOM, t.places.rows[&L1].0 + 5.0);
        let to = t.places.cells[&(Face::Mixer, L1, 0)];
        t.g.frame(PointerFrame { pos: Some(grab), ..PointerFrame::default() });
        t.g.press(grab, Modifiers::default());
        t.g.hold(to, Modifiers::default());
        t.g.hold(to, Modifiers::default());
        t.g.release(to);
        let base = items(&song(0));
        let after = items(t.g.app.cur.song_doc.song());
        let scenes = |row| {
            let tag = base.iter().find(|i| (i.0, i.1) == (true, row)).expect("運ぶ物").3;
            after.iter().filter(|i| (i.0, i.1, i.3) == (false, row, tag)).map(|i| i.2).collect::<Vec<_>>()
        };
        let t2 = if far_clip { vec![0, 1] } else { vec![1] };
        let t1 = if own_clip { vec![1] } else { Vec::new() };
        assert_eq!([L1, L2, T1, T2].map(scenes), [vec![0], vec![0], t1, t2], "後ろのクリップ {far_clip} / 持ち主のクリップ {own_clip}");
    }
}

/// オートメーションだけの範囲も、クリップと同じ量で吸着して動く。
#[test]
fn オートメーションだけの範囲もグリッドに吸着する() {
    let mut t = Table::open();
    let mut moved = |row: LauncherRow, lanes: Vec<LaneRef>| {
        t.reset();
        t.g.app.ui_prefs.automation_follows_clips = false;
        t.g.app.cur.selection.time = TimeSelection::new(0.0, 4.0, lanes);
        let at = (t.places.x0 + 2.0 * ZOOM, t.places.rows[&row].0 + 5.0);
        let to = (at.0 + 5.3 * ZOOM, at.1);
        t.g.frame(PointerFrame { pos: Some(at), ..PointerFrame::default() });
        t.g.press(at, Modifiers::default());
        t.g.hold(to, Modifiers::default());
        t.g.hold(to, Modifiers::default());
        t.g.release(to);
        let track = &t.g.app.cur.song_doc.song().tracks;
        if is_lane(row) {
            assert_eq!(track[0].automation_lanes[0].clips[0].start_beat, track[1].automation_lanes[0].clips[0].start_beat);
            track[0].automation_lanes[0].clips[0].start_beat
        } else {
            track[0].clips[0].start_beat
        }
    };
    let clip = moved(T1, vec![LaneRef::Track(1)]);
    let lanes = moved(L1, vec![LaneRef::Automation(L1.lane_key().unwrap()), LaneRef::Automation(L2.lane_key().unwrap())]);
    assert!(clip > 0.0 && (clip - 5.3).abs() > 0.01, "前提: クリップは吸着した所へ動く ({clip})");
    assert_eq!(lanes, clip);
}

/// 同じ中身を見る 2 つのクリップの一部をまとめてセルへ運んでも、中身は共有したまま。割った音符は両方のセルとアレンジの残りに出る。
#[test]
fn リンクしたクリップの一部を運んでもリンクは切れない() {
    let mut t = Table::open();
    t.reset();
    t.g.app.edit_song(|song| {
        let content_id = song.tracks[0].clips[0].content_id;
        song.tracks[1].clips[0].content_id = content_id;
        let Some(ClipContent::Midi(m)) = song.clip_contents.get_mut(&content_id) else { panic!("MIDI") };
        // 範囲の頭を跨ぐ。
        m.notes[0].duration_beats = 2.0;
    });
    t.g.app.cur.selection.time = TimeSelection::new(1.0, 3.0, vec![LaneRef::Track(1), LaneRef::Track(2)]);
    let (at, to) = (t.grab_at(Face::Arranger, T1), t.places.cells[&(Face::Mixer, T1, TO_SCENE)]);
    t.g.press(at, Modifiers::default());
    t.g.hold(to, Modifiers::default());
    t.g.hold(to, Modifiers::default());
    t.g.release(to);
    let song = t.g.app.cur.song_doc.song();
    let scene = song.scenes[TO_SCENE].id;
    let seen = song.tracks[..2].iter().flat_map(|t| {
        let cell = t.session_clip(scene).expect("セル").clip.content_id;
        t.clips.iter().map(|c| c.content_id).chain([cell])
    });
    let seen: Vec<_> = seen.collect();
    assert_eq!(seen.len(), 6, "2 つのセルと、アレンジの残り 4 つ");
    assert!(seen.iter().all(|id| *id == seen[0]), "同じ中身を見る: {seen:?}");
    let ClipContent::Midi(m) = &song.clip_contents[&seen[0]] else { panic!("MIDI") };
    assert_eq!(m.notes.len(), 2, "音符は範囲の頭で割れる");
}

/// まとめて選んだクリップを上へ動かすと、上に行のない分は元の所に残る。残ったクリップに重なる所へは動かさない (上書きして
/// 消してしまう)。
#[test]
fn 残るクリップの上には動かさない() {
    let mut t = Table::open();
    let before = items(&song(0));
    let (top, h) = t.places.rows[&T1];
    for (beats, moves) in [(0.0, false), (TO_BEAT, true)] {
        let to = (t.places.x0 + (2.0 + beats) * ZOOM, top + h * 0.5);
        let (after, _) = t.carry(Face::Arranger, &[T1, T2], T2, to, false);
        assert_eq!(after != before, moves, "{beats}");
        assert_eq!(after.len(), before.len());
    }
}

/// トラックのセルと一緒に運んだマスターのレーンのセルは、別のタブでも同じレーンに入る。アレンジにはセルを持てないテンポのレーンが
/// 上に並ぶが、それを数えない。
#[test]
fn マスターのレーンのセルは別のタブでも同じレーンに入る() {
    let mut t = Table::open();
    let tag = items(&song(0)).iter().find(|i| (i.0, i.1) == (false, MASTER_LANE)).expect("マスターのセル").3;
    for from in [Face::Band, Face::Mixer] {
        for into in [Face::Band, Face::Mixer] {
            let to = t.drop_at(into, T3).expect("T3");
            let (_, there) = t.carry(from, &[T2, MASTER_LANE], T2, to, true);
            let landed: Vec<_> = there.iter().filter(|i| i.3 == tag).map(|i| (i.0, i.1, i.2)).collect();
            assert_eq!(landed, [(false, MASTER_LANE, TO_SCENE as i64)], "{from:?} → {into:?}");
        }
    }
}
