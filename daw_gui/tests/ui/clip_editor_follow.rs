//! クリップのタブを見ている間は、クリックで下の編集面 (ピアノロール / Audio Editor / Automation Editor) もその中身の物に
//! 替わる。画面全体を描いて、実ポインタと実キーで確かめる。

use common::model::{
    AudioContent, AutomationClip, AutomationClipKey, AutomationContent, AutomationLane, AutomationTarget, Clip,
    ClipContent, ClipKey, EditorTab, LaneRef, LauncherLayout, PanelLayout, SessionClip, TrackBuiltinParam,
};
use daw_gui::app::AppEvent;
use daw_gui::event_audio_editor::AudioEditorEvent;
use daw_ui_core::PointerFrame;
use daw_ui_platform::{Modifiers, PhysicalKey};

use crate::mixer_launcher_input::Grid;

const NONE: Modifiers = Modifiers { ctrl: false, shift: false, alt: false, logo: false };
const CTRL: Modifiers = Modifiers { ctrl: true, ..NONE };

const AUDIO_A: ClipKey = ClipKey { track_id: 1, clip_id: 10 };
const AUDIO_B: ClipKey = ClipKey { track_id: 1, clip_id: 11 };
const MIDI: ClipKey = ClipKey { track_id: 2, clip_id: 12 };
const AUTOMATION: AutomationClipKey = AutomationClipKey { track: 3, lane: 1, clip: 1 };

/// トラック 1 に音声のクリップ 2 つと音声のセル、2 に MIDI のクリップ、3 にオートメーションのクリップ。
/// 下の段はクリップのタブ。
fn open() -> Grid {
    let mut g = Grid::open();
    g.app.edit_song(|song| {
        let audio = || ClipContent::Audio(AudioContent { events: Vec::new(), next_event_id: 1 });
        let a = song.alloc_content(audio(), "arrA".into());
        let b = song.alloc_content(audio(), "arrB".into());
        let w = song.alloc_content(audio(), "cellW".into());
        let m = song.alloc_content(ClipContent::Midi(Default::default()), "arrM".into());
        let points = song.alloc_content(ClipContent::Automation(AutomationContent::default()), "autoA".into());
        let clip = |id, content_id, start_beat| Clip { id, content_id, start_beat, length_beats: 4.0, ..Clip::default() };
        let t = song.track_by_id_mut(1).unwrap();
        t.clips = vec![clip(AUDIO_A.clip_id, a, 0.0), clip(AUDIO_B.clip_id, b, 8.0)];
        t.session_clips.push(SessionClip { scene_id: 1, clip: clip(13, w, 0.0), launch: Default::default() });
        t.next_clip_id = 20;
        let t = song.track_by_id_mut(2).unwrap();
        t.clips = vec![clip(MIDI.clip_id, m, 0.0)];
        t.next_clip_id = 20;
        let t = song.track_by_id_mut(3).unwrap();
        t.automation_lanes.push(AutomationLane {
            id: 1,
            height_px: 60,
            clips: vec![AutomationClip {
                id: 1,
                name: "autoA".into(),
                start_beat: 0.0,
                length_beats: 8.0,
                content_id: points,
                content_offset_beats: 0.0,
                color: None,
            }],
            next_clip_id: 2,
            ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 0.5)
        });
    });
    let look = &mut g.app.cur.view.look;
    look.expanded_automation_tracks.insert(3);
    look.launcher_layout = LauncherLayout::Both;
    look.mixer_launcher_open = true;
    look.arrange_zoom_x = 16.0;
    look.chord_band.visible = false;
    look.panels = PanelLayout { mixer_open: false, editor_open: true, editor_tab: EditorTab::Clip, ..Default::default() };
    g.frame(PointerFrame::default());
    g
}

impl Grid {
    /// 字が `text` の 1 つのうち、いちばん上のもの (アレンジは下の段より上にある) の少し内側。`in_lanes` = アレンジの
    /// レーンの中 / セッションビューの帯の中。
    fn name_at(&mut self, text: &str, in_lanes: bool) -> (f32, f32) {
        let scene = self.frame(PointerFrame::default());
        let pane = self.app.cur.peph.launcher_pane_rect;
        let inside = |left: f32| {
            if in_lanes { left >= pane.x + pane.w } else { left >= pane.x && left < pane.x + pane.w }
        };
        let found = scene.iter_glyphs().filter(|g| &*g.text == text && inside(g.left));
        let g = found.min_by(|a, b| a.top.total_cmp(&b.top)).unwrap_or_else(|| panic!("{text} が見えない"));
        (g.left + 3.0, g.top + 4.0)
    }

    fn clip_at_name(&mut self, text: &str, modifiers: Modifiers) {
        let pos = self.name_at(text, true);
        self.click(pos, modifiers);
    }

    /// アレンジのトラックの見出し (インスペクタにも名前が出るので、帯のすぐ左の列を見る)。
    fn header_at(&mut self, name: &str) -> (f32, f32) {
        let scene = self.frame(PointerFrame::default());
        let pane = self.app.cur.peph.launcher_pane_rect;
        let heads = scene.iter_glyphs().filter(|g| &*g.text == name && g.left > pane.x - 160.0 && g.left < pane.x);
        let g = heads.min_by(|a, b| a.top.total_cmp(&b.top)).unwrap_or_else(|| panic!("{name} の見出しが見えない"));
        (g.left + 3.0, g.top + 4.0)
    }

    /// 下の段で開いているもの: (Audio Editor, Automation Editor)。
    fn editors(&mut self) -> (Option<ClipKey>, Option<AutomationClipKey>) {
        self.frame(PointerFrame::default());
        (self.app.cur.peph.audio_editor_clip, self.app.automation_editor_target())
    }
}

#[test]
fn クリックしたクリップの中身の編集面に替わる() {
    let mut g = open();
    g.clip_at_name("arrA", NONE);
    assert_eq!(g.editors(), (Some(AUDIO_A), None), "音声は Audio Editor");
    g.clip_at_name("arrM", NONE);
    assert_eq!(g.editors(), (None, None), "MIDI はピアノロール");
    assert_eq!(g.app.selected_clip_refs(), [MIDI]);
    g.clip_at_name("autoA", NONE);
    assert_eq!(g.editors(), (None, Some(AUTOMATION)), "オートメーションは Automation Editor");
    g.clip_at_name("arrB", NONE);
    assert_eq!(g.editors(), (Some(AUDIO_B), None));
    // 音声から音声へ移っても、選択は押したクリップのまま (前のクリップの区間を選び直さない)。
    g.clip_at_name("arrA", NONE);
    assert_eq!(g.editors(), (Some(AUDIO_A), None));
    assert_eq!(g.app.selected_clip_refs(), [AUDIO_A]);
    // Ctrl で足した分も、押したクリップの編集面。
    g.clip_at_name("arrM", CTRL);
    assert_eq!(g.editors(), (None, None));

    // 閉じた後に、選ばれたままのオートメーションクリップを押すと開き直す。
    g.clip_at_name("autoA", NONE);
    g.app.close_automation_editor();
    assert_eq!(g.editors(), (None, None));
    g.clip_at_name("autoA", NONE);
    assert_eq!(g.editors(), (None, Some(AUTOMATION)));

    // 別のタブと閉じた段は替えない。
    for (editor_open, editor_tab) in [(true, EditorTab::Sampler), (false, EditorTab::Clip)] {
        let mut g = open();
        g.app.cur.view.look.panels = PanelLayout { editor_open, editor_tab, ..g.app.cur.view.look.panels };
        g.clip_at_name("arrA", NONE);
        assert_eq!(g.app.selected_clip_refs(), [AUDIO_A]);
        assert_eq!(g.editors(), (None, None), "{editor_tab:?}");
        assert_eq!(g.app.cur.view.look.panels.editor_tab, editor_tab);
        assert_eq!(g.app.cur.view.look.panels.editor_open, editor_open);
    }
}

/// スナップの欄 (ON / OFF と間隔) は、どの編集面でも同じ所に出る。
#[test]
fn スナップの欄はどの編集面でも同じ所() {
    let mut g = open();
    g.app.cur.view.editor_snap_choice = 3; // 1/16 (アレンジの 1/4 と見分ける)
    let mut at = |clip: &str| {
        g.clip_at_name(clip, NONE);
        let scene = g.frame(PointerFrame::default());
        ["Snap", "1/16"].map(|text| {
            let found = scene.iter_glyphs().filter(|g| &*g.text == text).max_by(|a, b| a.top.total_cmp(&b.top));
            found.map(|g| (g.left, g.top)).unwrap_or_else(|| panic!("{clip}: {text} が見えない"))
        })
    };
    let midi = at("arrM");
    assert_eq!(at("arrA"), midi, "Audio Editor");
    assert_eq!(at("autoA"), midi, "Automation Editor");
}

#[test]
fn セッションビューのセルのクリックでも替わる() {
    // アレンジの帯。
    let mut g = open();
    let cell = g.name_at("cellW", false);
    g.click(cell, NONE);
    assert_eq!(g.editors(), (Some(ClipKey { track_id: 1, clip_id: 13 }), None));
    let bright = g.name_at("Bright", false);
    g.click(bright, NONE);
    assert_eq!(g.editors(), (None, None), "MIDI のセルはピアノロール");

    // ミキサーの格子 (2 本目のトラックの 1 行目が Bright)。
    let mut g = open();
    g.app.cur.view.look.panels.mixer_open = true;
    g.app.handle_event(AppEvent::OpenAudioEditor(AUDIO_A));
    let scene = g.frame(PointerFrame::default());
    let cell = scene.iter_glyphs().filter(|g| &*g.text == "Bright").max_by(|a, b| a.top.total_cmp(&b.top));
    let cell = cell.map(|g| (g.left + 3.0, g.top + 4.0)).expect("格子のセル");
    g.click(cell, NONE);
    assert_eq!(g.editors(), (None, None));
}

#[test]
fn 消したクリップの_audio_editor_は閉じる() {
    let mut g = open();
    g.clip_at_name("arrA", NONE);
    assert_eq!(g.editors(), (Some(AUDIO_A), None));
    g.app.edit_song(|song| song.track_by_id_mut(1).unwrap().clips.retain(|c| c.id != AUDIO_A.clip_id));
    g.frame(PointerFrame::default());
    assert_eq!(g.editors(), (None, None));
}

#[test]
fn audio_editor_の上のキーは波形の面に効く() {
    let mut g = open();
    g.clip_at_name("arrA", NONE);
    let title = {
        let scene = g.frame(PointerFrame::default());
        let found = scene.iter_glyphs().find(|g| g.text.starts_with("arrA  ("));
        found.map(|g| (g.left, g.top)).expect("Audio Editor の見出し")
    };
    let wave = (title.0 + 200.0, title.1 + 90.0);

    // 段を隠すと、波形の上のポインタの拍は残らない (残ると、分割がアレンジでなく波形の中で起きる)。
    g.frame(PointerFrame { pos: Some(wave), ..PointerFrame::default() });
    g.frame(PointerFrame { pos: Some(wave), ..PointerFrame::default() });
    assert!(g.app.cur.peph.audio_editor_hover_beat_in_clip.is_some());

    // G はエディタのスナップ (この面が使う方)、X は全体表示 (寄せた記憶を捨てる)。
    g.app.handle_event(AppEvent::SetAudioEditorZoom { view_start_beat: 1.0, view_len_beats: 2.0 });
    assert!(g.app.cur.view.look.audio_editor_views.contains_key(&AUDIO_A));
    let (arrange, editor) = (g.app.cur.view.arrange_snap_enabled, g.app.cur.view.editor_snap_enabled);
    g.key_at(wave, PhysicalKey::Char('G'), NONE);
    assert_eq!(g.app.cur.view.arrange_snap_enabled, arrange);
    assert_eq!(g.app.cur.view.editor_snap_enabled, !editor);
    // 見出しの行の Snap も同じ設定。
    let snap = {
        let scene = g.frame(PointerFrame::default());
        let found = scene.iter_glyphs().find(|g| &*g.text == "Snap" && (g.top - title.1).abs() < 12.0);
        found.map(|g| (g.left + 4.0, g.top + 6.0)).expect("Audio Editor の Snap")
    };
    g.click(snap, NONE);
    assert_eq!(g.app.cur.view.editor_snap_enabled, editor);
    g.key_at(wave, PhysicalKey::Char('X'), NONE);
    assert!(!g.app.cur.view.look.audio_editor_views.contains_key(&AUDIO_A));

    // S は開いているクリップのトラックのソロ。
    g.key_at(wave, PhysicalKey::Char('S'), NONE);
    let soloed: Vec<u32> = g.app.cur.song_doc.song().tracks.iter().filter(|t| t.solo).map(|t| t.id).collect();
    assert_eq!(soloed, [AUDIO_A.track_id]);

    g.app.cur.view.look.panels.editor_open = false;
    g.frame(PointerFrame::default());
    assert_eq!(g.app.audio_editor_hover(), None);
}

/// 波形の上で区間を選んだまま閉じると、選択はクリップに落ちて Delete が効く。
#[test]
fn 波形を選んだまま閉じても_delete_が効く() {
    let mut g = open();
    g.clip_at_name("arrA", NONE);
    g.app.handle_event(AppEvent::AudioEditor(AudioEditorEvent::SelectRange { start: 1.0, end: 2.0 }));
    let at = g.name_at("arrB", true);
    g.key_at(at, PhysicalKey::Escape, NONE);
    assert_eq!(g.editors(), (None, None));
    g.key_at(at, PhysicalKey::Delete, NONE);
    let song = g.app.cur.song_doc.song();
    assert!(song.clip_by_key(AUDIO_A).is_none() && song.clip_by_key(AUDIO_B).is_some(), "選んだクリップだけ消える");
}

/// 選んでいるオートメーションクリップは、押し直すと Delete の宛先に戻り、手で引いた範囲で選ばれていただけでも
/// 編集面が替わる。
#[test]
fn 押し直したオートメーションクリップは宛先と編集面が付いてくる() {
    let mut g = open();
    g.clip_at_name("autoA", NONE);
    let header = g.header_at("T1");
    g.click(header, NONE);
    g.clip_at_name("autoA", NONE);
    let at = g.name_at("autoA", true);
    g.key_at(at, PhysicalKey::Delete, NONE);
    let song = g.app.cur.song_doc.song();
    assert!(song.track_by_id(1).is_some(), "見出しを触った後でも、トラックは消えない");
    assert!(song.automation_clip(AUTOMATION).is_none(), "クリップが消える");

    let mut g = open();
    let lanes = vec![LaneRef::Automation(AUTOMATION.lane_key())];
    g.app.handle_event(AppEvent::SetTimeSelection { start_beat: 0.0, end_beat: 4.0, lanes });
    assert_eq!(g.editors(), (None, None));
    g.clip_at_name("autoA", NONE);
    assert_eq!(g.editors(), (None, Some(AUTOMATION)));
}

/// 開いただけでは表示の記憶を作らない (作ると、後で伸ばしたクリップが古い長さで映る)。
#[test]
fn 開いた後に伸ばしたクリップは全体が映る() {
    let mut g = open();
    g.clip_at_name("arrA", NONE);
    g.app.edit_song(|song| {
        let clip = song.track_by_id_mut(1).unwrap().clips.iter_mut().find(|c| c.id == AUDIO_A.clip_id).unwrap();
        clip.length_beats = 6.0;
    });
    assert_eq!(g.app.audio_editor_view_state().len_beats, 0.0, "記憶なし = クリップ全体");
}
