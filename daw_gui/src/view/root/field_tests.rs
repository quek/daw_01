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
        let mut screen = Self { app, host };
        screen.settle();
        screen
    }

    /// 曲やクリップを替えた直後は、エディタの大きさを測って表示を合わせる。落ち着くまで回す。
    fn settle(&mut self) {
        for _ in 0..3 {
            self.frame(FrameInput::default());
        }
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

const SHIFT: Modifiers = Modifiers { ctrl: false, shift: true, alt: false, logo: false };
const CTRL: Modifiers = Modifiers { ctrl: true, shift: false, alt: false, logo: false };

impl Screen {
    /// 歌詞の帯の字 `text` を押す (同じ字がノートの上にもある。帯はその上)。
    fn click_strip(&mut self, text: &str) {
        let at = self.find(text);
        self.click(*at.first().unwrap_or_else(|| panic!("帯に「{text}」が無い")));
    }

    fn editing(&self) -> bool {
        self.app.cur.peph.lyric_strip.edit.is_some()
    }
}

/// 帯の字を押すと、その字の前にカーソルが来る。Enter で書き、Esc で捨て、外を押すと書く。
#[test]
fn 歌詞の帯で行を直す() {
    let x = PhysicalKey::Char('X');
    let mut s = Screen::vocal("あさ\nひる\nよる", 6, EditorTab::Clip);
    s.click_strip("さ");
    assert!(s.editing());
    s.key(x);
    s.key(PhysicalKey::Enter);
    assert_eq!((s.lyric_text().as_str(), s.editing()), ("あxさ\nひる\nよる", false));

    s.click_strip("ひ");
    s.key(x);
    s.key(PhysicalKey::Escape);
    s.key(PhysicalKey::Enter);
    assert_eq!((s.lyric_text().as_str(), s.editing()), ("あxさ\nひる\nよる", false));

    s.click_strip("ひ");
    s.key(x);
    s.click_away();
    assert_eq!((s.lyric_text().as_str(), s.editing()), ("あxさ\nxひる\nよる", false));

    // 書いた直後の取り消しは、書いたことに効く。触っただけの欄は何も書かない。
    let depth = s.app.cur.song_doc.history_current();
    s.click_strip("よ");
    s.key(PhysicalKey::Enter);
    assert_eq!(s.app.cur.song_doc.history_current(), depth);
    s.key_with(PhysicalKey::Char('Z'), CTRL);
    assert_eq!(s.lyric_text(), "あxさ\nひる\nよる");
}

/// 打ったまま別の行を押すと、書いてからその行が開く。前の行が伸びても、押した行がずれない。
#[test]
fn 歌詞の帯で打ったまま別の行を押す() {
    let mut s = Screen::vocal("あさ\nひる\nよる", 6, EditorTab::Clip);
    s.click_strip("あ");
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Char('X'));
    s.click_strip("よ");
    s.key(PhysicalKey::Char('Y'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "xxあさ\nひる\nyよる");
}

/// Tab で書いて次の行へ、Shift+Tab で前の行へ。分ける・つなぐも歌詞タブと同じに効く。
#[test]
fn 歌詞の帯で行を渡る() {
    let x = PhysicalKey::Char('X');
    let mut s = Screen::vocal("あさ\nひる\nよる", 6, EditorTab::Clip);
    s.click_strip("あ");
    s.key(x);
    s.key(PhysicalKey::Tab);
    s.key(x);
    s.key(PhysicalKey::Tab);
    s.key_with(PhysicalKey::Tab, SHIFT);
    s.key(PhysicalKey::Char('Y'));
    s.key(PhysicalKey::Tab);
    s.key(PhysicalKey::Tab);
    assert_eq!((s.lyric_text().as_str(), s.editing()), ("xあさ\nyxひる\nよる", false), "最後の行の次は無い");

    s.click_strip("さ");
    s.key_with(PhysicalKey::Enter, SHIFT);
    assert_eq!(s.lyric_text(), "xあ\nさ\nyxひる\nよる");
    s.key(PhysicalKey::Backspace);
    assert_eq!(s.lyric_text(), "xあさ\nyxひる\nよる");
    s.key(PhysicalKey::End);
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.key(x);
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "xあさ\nx\nyxひる\nよる", "行の終わりで分けると、間に足せる");
}

/// `L` は、選んだノートが歌う字の前にカーソルを置いて開く。歌う字の無いノートなら本文の終わり。
#[test]
fn 歌詞の帯を_l_で開く() {
    for (note, want) in [(4, "あさ\nひxる"), (5, "あさ\nひるx")] {
        let mut s = Screen::vocal("あさ\nひる", 5, EditorTab::Clip);
        s.app.handle_event(AppEvent::SetNoteSelection(vec![NoteKey { clip: CLIP, note }]));
        s.key(PhysicalKey::Char('L'));
        s.key(PhysicalKey::Char('X'));
        s.key(PhysicalKey::Enter);
        assert_eq!(s.lyric_text(), want);
    }
}

/// 歌詞が 1 つも無いクリップは、帯の空いた所を押すと書ける。ノートの足りない字 (赤) も、押せばその場で直せる。
#[test]
fn 歌詞の無いクリップと_ノートの足りない歌詞() {
    let mut s = Screen::vocal("", 1, EditorTab::Clip);
    let heading = *s.find("歌詞").last().unwrap();
    s.click((heading.0 + 120.0, heading.1));
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "x");

    let mut s = Screen::vocal("あさ\nひる", 1, EditorTab::Clip);
    s.click_strip("る");
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさ\nひxる");
}

/// 打ったまま、キーで欄が見えなくなる操作をしても、打った字は曲に入る。
#[test]
fn 歌詞の帯が見えなくなっても_打った字は残る() {
    let typing = || {
        let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Clip);
        s.click_strip("ひ");
        s.key(PhysicalKey::Char('X'));
        s
    };
    let mut s = typing();
    s.app.show_editor_tab(EditorTab::Lyrics);
    s.frame(FrameInput::default());
    assert_eq!((s.lyric_text().as_str(), s.editing()), ("あさ\nxひる", false));

    // 別のプロジェクトのタブ。
    let mut s = typing();
    s.key_with(PhysicalKey::Char('N'), CTRL);
    s.key_with(PhysicalKey::Tab, CTRL);
    assert_eq!(s.lyric_text(), "あさ\nxひる");
}

/// 開いていない隣のクリップの行を押すと、そのクリップも開いて、その行が直せる。描く先は元のクリップのまま。
#[test]
fn 隣のクリップの行を帯から直す() {
    let mut s = Screen::vocal("あさ", 2, EditorTab::Clip);
    let next = ClipKey { clip_id: 11, ..CLIP };
    s.app.edit_song(|song| {
        let notes = [1, 2].map(|id| Note { id, start_beat: f64::from(id - 1), duration_beats: 1.0, pitch: 60, ..Note::default() }).into();
        let content = MidiContent { notes, lyric_text: "よる".into(), ..MidiContent::default() };
        let content_id = song.alloc_content(ClipContent::Midi(content), String::new());
        song.tracks[0].clips[0].length_beats = 4.0;
        song.tracks[0].clips.push(Clip { id: 11, content_id, start_beat: 4.0, length_beats: 4.0, ..Clip::default() });
    });
    s.settle();
    s.click_strip("よ");
    assert_eq!(s.app.shown_pianoroll_clips(), [CLIP, next]);
    assert_eq!(s.app.pianoroll_target_clip(), Some(CLIP));
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Enter);
    let Some(ClipContent::Midi(c)) = s.app.cur.song_doc.song().content_by_key(next) else { panic!("midi") };
    assert_eq!((c.lyric_text.as_str(), s.lyric_text().as_str()), ("xよる", "あさ"));
}

/// 欄を開いた直後の取り消しは曲に効き、欄は同じ行に付いて行く。
#[test]
fn 歌詞の帯を開いたまま取り消す() {
    let (x, z) = (PhysicalKey::Char('X'), PhysicalKey::Char('Z'));
    // 前の行が縮む。
    let mut s = Screen::vocal("あ\nひる\nよる", 6, EditorTab::Clip);
    s.click_strip("あ");
    for _ in 0..9 {
        s.key(x);
    }
    s.key(PhysicalKey::Tab);
    s.key_with(z, CTRL);
    s.key(x);
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あ\nxひる\nよる");

    // 分けたのを戻すと、分けた所にカーソルが戻る。
    let mut s = Screen::vocal("あさ\nひる", 6, EditorTab::Clip);
    s.click_strip("さ");
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.key_with(z, CTRL);
    s.key(x);
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あxさ\nひる");

    // 終わりで分けて開いた空の行。
    let mut s = Screen::vocal("あさ\nひる", 6, EditorTab::Clip);
    s.click_strip("さ");
    s.key(PhysicalKey::End);
    s.key(x);
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.key_with(z, CTRL);
    s.key(x);
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさ\nx\nひる");
}

/// 空の行に書いてすぐ次の行を押すと、押した行が開く。
#[test]
fn 歌詞の帯で足した行の次を押す() {
    // 欄は次の行の頭を覆うので、見えている終わりの方を押す。
    let mut s = Screen::vocal("あさ\nひるまのそら", 8, EditorTab::Clip);
    s.click_strip("さ");
    s.key(PhysicalKey::End);
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.key(PhysicalKey::Char('X'));
    s.click_strip("ら");
    s.key(PhysicalKey::Home);
    s.key(PhysicalKey::Char('Y'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさ\nx\nyひるまのそら");
}

/// 打っている途中で保存しても、戻した字は戻したとおりに入る。
#[test]
fn 歌詞の帯で保存してから字を戻す() {
    let mut s = Screen::vocal("あさ", 2, EditorTab::Clip);
    s.click_strip("さ");
    s.key(PhysicalKey::Char('X'));
    s.app.write_typed_lyric();
    assert_eq!(s.lyric_text(), "あxさ");
    s.key(PhysicalKey::Backspace);
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさ");
}

/// 割った片をまたいで Tab で渡ると、その行を歌うノートのある片に移る。最後の行の次は無い。
#[test]
fn 割った片の行を_tab_で渡る() {
    let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Clip);
    let next = ClipKey { clip_id: 11, ..CLIP };
    s.app.edit_song(|song| {
        let first = &mut song.tracks[0].clips[0];
        let whole = first.length_beats;
        first.length_beats = 2.0;
        let rest = Clip { id: 11, start_beat: first.start_beat + 2.0, content_offset_beats: first.content_offset_beats + 2.0, length_beats: whole - 2.0, ..first.clone() };
        song.tracks[0].clips.push(rest);
    });
    s.settle();
    s.click_strip("あ");
    s.key(PhysicalKey::Tab);
    assert_eq!(s.app.cur.peph.lyric_strip.edit.as_ref().map(|e| e.clip), Some(next));
    s.key(PhysicalKey::Tab);
    assert!(!s.editing());
}

/// 割った片の間に別の歌詞のクリップがあれば、Tab は歌う順に渡る。Shift+Tab は逆に。
#[test]
fn 割った片の間のクリップにも_tab_で入る() {
    let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Clip);
    let keys = [10, 11, 12].map(|clip_id| ClipKey { clip_id, ..CLIP });
    s.app.edit_song(|song| {
        let notes = vec![Note { id: 1, duration_beats: 1.0, pitch: 60, ..Note::default() }];
        let between = song.alloc_content(ClipContent::Midi(MidiContent { notes, lyric_text: "よ".into(), ..MidiContent::default() }), String::new());
        let id = song.tracks[0].clips[0].content_id;
        let Some(ClipContent::Midi(c)) = song.clip_contents.get_mut(&id) else { panic!("midi") };
        c.notes.iter_mut().skip(2).for_each(|n| n.start_beat += 2.0);
        let clips = &mut song.tracks[0].clips;
        clips[0].length_beats = 2.0;
        let rest = Clip { id: 12, start_beat: 4.0, content_offset_beats: 4.0, ..clips[0].clone() };
        clips.extend([Clip { id: 11, content_id: between, start_beat: 2.0, length_beats: 2.0, ..Clip::default() }, rest]);
    });
    s.app.set_clip_selection(keys.to_vec());
    s.settle();
    s.app.open_lyric_edit(keys[0], common::lyric_lines::LinePlace::Line(0), 0);
    s.settle();
    for (shift, want) in [(false, Some(keys[1])), (false, Some(keys[2])), (true, Some(keys[1])), (true, Some(keys[0])), (true, None)] {
        s.key_with(PhysicalKey::Tab, if shift { SHIFT } else { Modifiers::default() });
        assert_eq!(s.app.cur.peph.lyric_strip.edit.as_ref().map(|e| e.clip), want);
    }
}

/// 歌詞タブ: 分けた直後に取り消しても、カーソルは同じ所に残る。
#[test]
fn 歌詞タブで分けて取り消す() {
    let mut s = Screen::vocal("あさ\nひる", 6, EditorTab::Lyrics);
    let at = s.find("ひる")[0];
    s.click(at);
    s.key(PhysicalKey::Home);
    s.key(PhysicalKey::ArrowRight);
    s.key_with(PhysicalKey::Enter, SHIFT);
    assert_eq!(s.lyric_text(), "あさ\nひ\nる");
    s.key_with(PhysicalKey::Char('Z'), CTRL);
    assert_eq!(s.lyric_text(), "あさ\nひる");
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさ\nひxる");
}

/// 歌詞タブ: 間に足した行と同じ字の行をすぐ押しても、押した行が開く。
#[test]
fn 歌詞タブで足した行と同じ字の行を押す() {
    let mut s = Screen::vocal("あさ\nx", 6, EditorTab::Lyrics);
    let above = s.find("あさ")[0];
    s.click(above);
    s.key(PhysicalKey::End);
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.key(PhysicalKey::Char('X'));
    let last = *s.find("x").last().unwrap();
    assert!(last.1 > above.1 + 40.0, "足した行の下");
    s.click(last);
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('Y'));
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさ\nx\nxy");
}

/// 帯の上でも、グリッドの上と同じにホイールが効く。
#[test]
fn 歌詞の帯の上のホイール() {
    let mut s = Screen::vocal("あさ\nひる", 4, EditorTab::Clip);
    let at = s.find("さ")[0];
    let zoom = |s: &Screen| s.app.cur.view.look.piano_roll_views[&CLIP].zoom_x;
    let before = zoom(&s);
    let pointer = PointerFrame { pos: Some(at), scroll_delta: (0.0, 60.0), modifiers: CTRL, ..PointerFrame::default() };
    s.frame(FrameInput { pointer, ..FrameInput::default() });
    assert!(zoom(&s) > before, "{before} → {}", zoom(&s));
}

/// 描かれないうちに予約した表示合わせは、開くクリップが替わったら捨てる (替わった先の表示を上書きしない)。
#[test]
fn 予約した表示合わせは_別のクリップには効かない() {
    let mut s = Screen::vocal("あさ", 2, EditorTab::Clip);
    let mine = common::model::PianoRollViewState { zoom_x: 33.0, ..s.app.cur.view.look.piano_roll_views[&CLIP] };
    for (shown, kept) in [(ClipKey { clip_id: 99, ..CLIP }, true), (CLIP, false)] {
        s.app.cur.view.look.piano_roll_views.insert(CLIP, mine);
        s.app.cur.peph.pending_pianoroll_fit = Some(crate::state::project::PendingFit { shown: vec![shown], to_range: false });
        s.settle();
        assert!(s.app.cur.peph.pending_pianoroll_fit.is_none());
        assert_eq!((s.app.cur.view.look.piano_roll_views[&CLIP].zoom_x - 33.0).abs() < 1e-3, kept);
    }
}
