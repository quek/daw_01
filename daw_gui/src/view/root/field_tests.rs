//! 入力欄の確定と取り消し (画面全体を本番のキー定義で動かす。Esc は、欄を描く前に画面側の処理が読むため)。

use super::*;

use common::model::{Clip, ClipContent, Device, EditorTab, MidiContent, Note, PluginInstance};
use common::port_config::PortConfig;
use daw_ui_core::{FrameInput, PointerFrame, UiHost};
use daw_ui_platform::{ElementState, KeyEvent, PhysicalKey, Modifiers};
use daw_ui_renderer::{Primitive, Scene};

use crate::app::{ClipKey, NoteKey};

const SCREEN: PhysicalSize = PhysicalSize { width: 1600, height: 900 };
const CLIP: ClipKey = ClipKey { track_id: 1, clip_id: 10 };

/// 動かしている画面。
struct Screen {
    app: AppData,
    host: UiHost<AppData>,
}

impl Screen {
    /// 歌声トラック 1 本に、本文 `text` と 1 拍ずつのノート `notes` 個のクリップを置き、エディタのタブ `tab` を見せる。
    fn vocal(text: &str, notes: u32, tab: EditorTab) -> Self {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            let note = |id: u32| Note { id, start_beat: f64::from(id - 1), duration_beats: 1.0, pitch: 60, ..Note::default() };
            let content = MidiContent { notes: (1..=notes).map(note).collect(), next_note_id: notes + 1, ..MidiContent::default() };
            let content_id = song.alloc_content(ClipContent::Midi(content), String::new());
            song.tracks.push(crate::app::track_with(|t| {
                t.id = CLIP.track_id;
                let ports = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
                t.devices = vec![Device::Plugin(PluginInstance::with_ports(
                    common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
                    common::plugin_format::PluginFormat::Builtin,
                    ports,
                ))];
                t.clips = vec![Clip { id: CLIP.clip_id, content_id, length_beats: 16.0, ..Clip::default() }];
            }));
        });
        app.set_clip_selection(vec![CLIP]);
        app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetClipText { clip: CLIP, text: text.into() }));
        app.show_editor_tab(tab);
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        *host.shortcut_map_mut() = crate::view::shortcuts::daw_shortcut_map();
        Self { app, host }
    }

    fn frame(&mut self, input: FrameInput) -> Scene {
        let mut scene = Scene::new();
        self.host.set_palette(self.app.theme.core.clone());
        self.host.frame(&mut self.app, &mut scene, SCREEN, input, |app, ui| build_root(app, ui, SCREEN));
        scene
    }

    /// 描いた字のうち `text` ちょうどのもの (上から) の位置。
    fn find(&mut self, text: &str) -> Vec<(f32, f32)> {
        let scene = self.frame(FrameInput::default());
        let mut at: Vec<(f32, f32)> = scene
            .primitives
            .iter()
            .filter_map(|p| match p {
                Primitive::Glyph(g) if &*g.text == text => Some((g.left + 2.0, g.top + g.line_height * 0.5)),
                _ => None,
            })
            .collect();
        at.sort_by(|a, b| a.1.total_cmp(&b.1));
        at
    }

    fn click(&mut self, at: (f32, f32)) {
        let pointer = PointerFrame { pos: Some(at), ..PointerFrame::default() };
        for pointer in [
            pointer,
            PointerFrame { primary_just_pressed: true, primary_pressed: true, ..pointer },
            PointerFrame { primary_just_released: true, ..pointer },
            pointer,
        ] {
            self.frame(FrameInput { pointer, ..FrameInput::default() });
        }
    }

    /// 欄の中の `text` を押す。
    fn click_text(&mut self, text: &str) {
        let at = self.find(text);
        assert_eq!(at.len(), 1, "「{text}」は画面に 1 つ: {at:?}");
        self.click(at[0]);
    }

    fn key(&mut self, physical_key: PhysicalKey) {
        self.key_with(physical_key, Modifiers::default());
    }

    fn key_with(&mut self, physical_key: PhysicalKey, modifiers: Modifiers) {
        let text = if let PhysicalKey::Char(c) = physical_key { Some(c.to_ascii_lowercase().to_string()) } else { None };
        let key = KeyEvent { state: ElementState::Pressed, text, physical_key, repeat: false };
        let pointer = PointerFrame { modifiers, ..PointerFrame::default() };
        self.frame(FrameInput { keyboard: vec![key], pointer, ..FrameInput::default() });
        self.frame(FrameInput::default());
    }

    /// 何も無い所 (下の帯) を押す。
    fn click_away(&mut self) {
        self.click((800.0, 890.0));
    }

    fn lyric_text(&self) -> String {
        let song = self.app.cur.song_doc.song();
        let Some(ClipContent::Midi(c)) = song.content_by_key(CLIP) else { panic!("midi") };
        c.lyric_text.clone()
    }
}

/// 打っている途中の Esc は、その欄だけを取り消す。打った字は残らず、選択も外れない。もう 1 回押すと、いつもの Esc。
#[test]
fn 打っている途中の_esc_は欄だけを取り消す() {
    let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Lyrics);
    let note = NoteKey { clip: CLIP, note: 1 };
    s.app.handle_event(AppEvent::SetNoteSelection(vec![note]));

    s.click_text("ひる");
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Escape);
    assert_eq!(s.app.selected_note_ids(), [note], "歌詞: 選択は残る");
    s.click_away();
    assert_eq!(s.lyric_text(), "あさ\nひる", "歌詞: 打ちかけの字は残らない");

    // 欄を描くのがショートカットの処理より先の所 (上の帯の数値) でも同じ。
    s.click_text("120.0");
    s.key(PhysicalKey::Digit(9));
    s.key(PhysicalKey::Escape);
    assert_eq!(s.app.selected_note_ids(), [note], "テンポ: 選択は残る");
    s.click_away();
    assert!((s.app.cur.song_doc.song().bpm - 120.0).abs() < 1e-6, "テンポ: 打ちかけの値は入らない");

    s.key(PhysicalKey::Escape);
    assert!(s.app.selected_note_ids().is_empty(), "打っていなければ、選択を外す");
}

/// 歌詞タブで行を空にしてすぐ下の行を押すと、上の行が消えて行が詰まる。押した行がそのまま開き、ほかの行は変わらない。
#[test]
fn 行を空にして次の行を押しても_ほかの行は変わらない() {
    let open_second = || {
        let mut s = Screen::vocal("あさ\nひる\nよる", 6, EditorTab::Lyrics);
        s.click_text("あさ");
        s.key(PhysicalKey::End);
        s.key(PhysicalKey::Backspace);
        s.key(PhysicalKey::Backspace);
        s.click_text("ひる");
        assert_eq!(s.lyric_text(), "ひる\nよる", "空にした行は消える");
        s
    };
    let mut s = open_second();
    s.click_away();
    assert_eq!(s.lyric_text(), "ひる\nよる", "触っただけ");

    let mut s = open_second();
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "ひるx\nよる", "打った字は、押した行に入る");
}

/// 歌詞タブの欄を開いたまま取り消しで本文が戻ったら、触っただけの欄はその取り消しを打ち消さない。
#[test]
fn 触っただけの欄は_ほかで変わった歌詞を戻さない() {
    let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Lyrics);
    s.click_text("ひる");
    s.app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetClipText { clip: CLIP, text: "あさ\nよる".into() }));
    s.click_away();
    assert_eq!(s.lyric_text(), "あさ\nよる");
}

/// 歌詞タブの欄で行を分ける・つなぐ・足す。続けて打った字は、移った先の行に入る。
#[test]
fn 歌詞タブの行を分けてつなぐ() {
    const SHIFT: Modifiers = Modifiers { ctrl: false, shift: true, alt: false, logo: false };
    const CTRL: Modifiers = Modifiers { ctrl: true, shift: false, alt: false, logo: false };
    const ALT: Modifiers = Modifiers { ctrl: false, shift: false, alt: true, logo: false };
    let x = PhysicalKey::Char('X');
    for split in [SHIFT, CTRL, ALT] {
        let mut s = Screen::vocal("あさ\nひる\nよる", 6, EditorTab::Lyrics);
        s.click_text("ひる");
        s.key(PhysicalKey::Home);
        s.key(PhysicalKey::ArrowRight);
        s.key_with(PhysicalKey::Enter, split);
        assert_eq!(s.lyric_text(), "あさ\nひ\nる\nよる");
        s.key(x);
        s.key(PhysicalKey::ArrowLeft);
        s.key(PhysicalKey::Backspace);
        assert_eq!(s.lyric_text(), "あさ\nひxる\nよる", "打った字ごとつなぐ");
        s.key(PhysicalKey::Enter);
        // 行の終わりで分けると、空の行が次に開く。打たなければ残らない。
        for (typed, want) in [(false, "あさ\nひxる\nよる"), (true, "あさ\nひxる\nx\nよる")] {
            s.click_text("ひxる");
            s.key(PhysicalKey::End);
            s.key_with(PhysicalKey::Enter, split);
            if typed {
                s.key(x);
            }
            s.click_away();
            assert_eq!(s.lyric_text(), want);
        }
    }
    // 分けた直後の取り消しは、分けたことに効く。
    let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Lyrics);
    s.click_text("ひる");
    s.key(PhysicalKey::Home);
    s.key(PhysicalKey::ArrowRight);
    s.key_with(PhysicalKey::Enter, SHIFT);
    assert_eq!(s.lyric_text(), "あさ\nひ\nる");
    s.key_with(PhysicalKey::Char('Z'), CTRL);
    assert_eq!(s.lyric_text(), "あさ\nひる");
}
