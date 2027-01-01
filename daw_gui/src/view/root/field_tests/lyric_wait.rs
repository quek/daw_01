//! 焼き込み (Bounce / Glue) の間に打った歌詞。書けるようになるまで欄に残り、終わったら曲に入る。

use super::*;

use crate::app_types::BounceMode;

const OTHER: ClipKey = ClipKey { track_id: 1, clip_id: 11 };
const BUSY: &str = "焼き込み・書き出しが終わるまで、歌詞は書けません";

/// 本文 `text` の [`CLIP`] と、その後ろに別の歌 [`OTHER`] を置いた画面。
fn screen(dir: &std::path::Path, text: &str, tab: EditorTab) -> Screen {
    let mut s = Screen::vocal(text, 4, tab);
    s.app.edit_song(|song| {
        let note = Note { id: 1, start_beat: 0.0, duration_beats: 1.0, pitch: 60, ..Note::default() };
        let content = MidiContent { notes: vec![note], next_note_id: 2, lyric_text: "ら".into(), ..MidiContent::default() };
        let content_id = song.alloc_content(ClipContent::Midi(content), String::new());
        song.tracks[0].clips.push(Clip { id: OTHER.clip_id, start_beat: 16.0, content_id, length_beats: 4.0, ..Clip::default() });
    });
    s.load_voicevox(dir);
    s.settle();
    s
}

impl Screen {
    /// 選んだクリップの Bounce を頼み、最初の 1 つを焼き始める所まで進める。
    fn bake(&mut self, clips: &[ClipKey], mode: BounceMode) {
        self.app.set_clip_selection(clips.to_vec());
        self.app.bounce_clips(clips[0], mode);
        self.synthesized();
    }

    /// 歌の合成が終わった知らせ。
    fn synthesized(&mut self) {
        let device = self.app.cur.song_doc.song().tracks[0].devices[0].id();
        self.app.vocal_synth_ready(device, self.app.cur.pipc.vocal_synth_request, true);
        assert!(self.app.cur.pipc.pending_clip_fx_bounce.is_some(), "焼いている: {}", self.app.ui_ephemeral.status_message);
        self.settle();
    }

    /// いま焼いている 1 つを焼き終える。
    fn baked(&mut self) {
        let tabs = self.app.tabs.parked.iter().chain([&self.app.cur]);
        let (project, p) = tabs.filter_map(|t| Some((t.key, t.pipc.pending_clip_fx_bounce.clone()?))).next().expect("焼いている");
        self.app.handle_event(AppEvent::Audio(common::protocol::AudioEvent::BounceClipFxComplete {
            project,
            path: p.out_path,
            source_track: p.source.track_id,
            source_clip: p.source.clip_id,
            error: None,
            frames: 100,
        }));
        self.settle();
    }

    fn status(&self) -> &str {
        &self.app.ui_ephemeral.status_message
    }

    fn waiting(&self) -> bool {
        self.app.has_waiting_lyric()
    }

    fn undo(&mut self) {
        self.key_with(PhysicalKey::Char('Z'), CTRL);
    }
}

/// 帯で打って Enter・Tab・Shift+Enter を押しても、欄は打った字ごと残り、理由が出る。焼き終わってから Enter で入る。
#[test]
fn 帯の_enter_は欄を離れない() {
    let dir = tempfile::tempdir().unwrap();
    for (key, mods) in [(PhysicalKey::Enter, Modifiers::default()), (PhysicalKey::Enter, SHIFT), (PhysicalKey::Tab, Modifiers::default())] {
        let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
        s.click_strip("さ");
        s.bake(&[OTHER], BounceMode::WithFx);
        s.key(PhysicalKey::Char('X'));
        s.key_with(key, mods);
        assert_eq!((s.lyric_text().as_str(), s.editing(), s.waiting(), s.status()), ("あさ", true, false, BUSY));
        s.key(PhysicalKey::Char('Y'));
        s.baked();
        assert_eq!((s.lyric_text().as_str(), s.editing()), ("あさ", true), "打っている間は、終わっても書かない");
        s.key(PhysicalKey::Enter);
        assert_eq!((s.lyric_text().as_str(), s.editing()), ("あxyさ", false));
    }
}

/// 帯で打ったまま外を押すと、打った字が見えたまま待ち、焼き終わると曲に入る。取り消し 1 回で戻る。
#[test]
fn 帯で打って外を押した字は_焼き終わると入る() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
    s.click_strip("さ");
    s.bake(&[OTHER], BounceMode::WithFx);
    s.key(PhysicalKey::Char('X'));
    s.click_away();
    assert_eq!((s.lyric_text().as_str(), s.waiting()), ("あさ", true), "{}", s.status());
    assert!(s.status().contains("焼き込み・書き出しが終わったら"), "{}", s.status());

    // 押せば続きを打てる。打っている間に焼き終わっても、欄は閉じない。
    s.click_text("あxさ");
    assert!(!s.waiting());
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('Y'));
    s.click_away();
    assert!(s.waiting() && !s.find("あxさy").is_empty());

    // 別のタブやエディタを閉じている間でも入る。
    s.app.show_editor_tab(EditorTab::Lyrics);
    s.settle();
    assert!(s.waiting());
    let tracks = s.app.cur.song_doc.song().tracks.len();
    s.baked();
    assert_eq!((s.lyric_text().as_str(), s.editing(), s.waiting()), ("あxさy", false, false), "{}", s.status());
    s.undo();
    let after = (s.lyric_text(), s.app.cur.song_doc.song().tracks.len());
    assert_eq!(after, ("あさ".to_string(), tracks + 1), "取り消しは歌詞だけに効く");
}

/// 押し直しただけ (打たない) の欄も、焼き終わった後に打った字を失わない。
#[test]
fn 待っている欄を押し直しただけでも_打った字は残る() {
    let dir = tempfile::tempdir().unwrap();
    for (tab, line) in [(EditorTab::Clip, "あxさ"), (EditorTab::Lyrics, "xあさ")] {
        let mut s = screen(dir.path(), "あさ", tab);
        if tab == EditorTab::Clip { s.click_strip("さ") } else { s.click_row("あさ") }
        if tab == EditorTab::Lyrics {
            s.key(PhysicalKey::Home);
        }
        s.bake(&[OTHER], BounceMode::WithFx);
        s.key(PhysicalKey::Char('X'));
        s.click_away();
        s.click_row(line);
        assert!(!s.waiting());
        s.baked();
        assert!(!s.find(line).is_empty(), "打った字が見えたまま");
        s.click_away();
        assert_eq!(s.lyric_text(), line);
    }
}

/// 待っている字は Esc で取り消せる。後から曲へ入らない。
#[test]
fn 待っている字を_esc_で取り消す() {
    let dir = tempfile::tempdir().unwrap();
    for tab in [EditorTab::Clip, EditorTab::Lyrics] {
        for back in [false, true] {
            let mut s = screen(dir.path(), "あさ", tab);
            if tab == EditorTab::Clip { s.click_strip("さ") } else { s.click_row("あさ") }
            s.key(PhysicalKey::Home);
            s.bake(&[OTHER], BounceMode::WithFx);
            s.key(PhysicalKey::Char('X'));
            s.click_away();
            assert!(s.waiting());
            if back {
                s.click_row("xあさ");
            }
            s.key(PhysicalKey::Escape);
            assert!(!s.waiting() && !s.editing() && s.app.cur.peph.lyric_sheet.is_empty(), "{tab:?} {back}");
            s.baked();
            assert_eq!(s.lyric_text(), "あさ", "{tab:?} {back}");
        }
    }
}

/// 歌詞タブで何行打っても、全部が打った行に入り、取り消し 1 回で戻る。空にした行・足した行があってもずれない。
#[test]
fn 歌詞タブで待っている行は_全部自分の行に入る() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ\nひる\nよる", EditorTab::Lyrics);
    s.bake(&[OTHER], BounceMode::WithFx);
    s.click_row("あさ");
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('X'));
    s.key(PhysicalKey::Enter);
    assert_eq!((s.waiting(), s.status()), (false, BUSY), "Enter では離れない");
    s.click_row("ひる");
    s.key(PhysicalKey::Backspace);
    s.key(PhysicalKey::Backspace);
    for _ in 0..2 {
        s.key(PhysicalKey::Home);
        s.key(PhysicalKey::Delete);
    }
    // 打っていない行からの Enter は、書けない間も次の行へ移る。終わりに足す行も待つ。
    s.click_row("よる");
    s.key(PhysicalKey::Enter);
    s.key(PhysicalKey::Char('Z'));
    s.click_row("よる");
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('Y'));
    s.click_away();
    assert_eq!(s.lyric_text(), "あさ\nひる\nよる");
    assert!(!s.find("あさx").is_empty() && !s.find("よるy").is_empty() && !s.find("z").is_empty(), "打った字が見えたまま");
    s.baked();
    assert_eq!((s.lyric_text().as_str(), s.waiting()), ("あさx\nよるy\nz", false));
    s.undo();
    assert_eq!(s.lyric_text(), "あさ\nひる\nよる");
}

/// 書けない間でも、打っていない欄の Enter は次の行の、見えている字の終わりへ移る。間に待っている空の行は消えず、行を分けるキーは
/// 理由を出して欄に残る。
#[test]
fn 書けない間の_enter() {
    let dir = tempfile::tempdir().unwrap();
    let x = PhysicalKey::Char('X');
    let mut s = screen(dir.path(), "あさ\nひる\nよる", EditorTab::Lyrics);
    s.click_row("あさ");
    s.key(PhysicalKey::End);
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.bake(&[OTHER], BounceMode::WithFx);
    s.key(PhysicalKey::Char('Z'));
    s.click_row("よる");
    s.key(PhysicalKey::End);
    s.key(x);
    s.click_row("ひる");
    s.key_with(PhysicalKey::Enter, SHIFT);
    assert_eq!(s.status(), BUSY);
    s.key(PhysicalKey::Enter);
    assert!(!s.find("z").is_empty(), "待っている行は見えたまま");
    s.key(PhysicalKey::Char('Y'));
    s.click_away();
    s.baked();
    assert_eq!((s.lyric_text().as_str(), s.waiting()), ("あさ\nz\nひる\nよるxy", false), "{}", s.status());
}

/// 歌詞タブの Tab / Shift+Tab は、クリップをまたいで次 / 前の欄の終わりへ移る。打った字は確定し、行が増減してもずれない。端では動かない。
#[test]
fn 歌詞タブを_tab_で渡る() {
    let dir = tempfile::tempdir().unwrap();
    let (tab, x, y, back) = (PhysicalKey::Tab, PhysicalKey::Char('X'), PhysicalKey::Char('Y'), PhysicalKey::Backspace);
    let mut s = screen(dir.path(), "あさ\nひる\nよる", EditorTab::Lyrics);
    s.click_row("あさ");
    s.key(PhysicalKey::End);
    s.key_with(tab, SHIFT);
    s.key(x);
    s.key(tab);
    s.key(x);
    s.key(tab);
    s.key(tab);
    s.key(y);
    assert_eq!(s.lyric_text(), "あさx\nひるx\nよる");
    s.key(tab);
    s.key(x);
    s.key_with(tab, SHIFT);
    assert_eq!(text_of(&s, OTHER), "らyx", "終わりの欄では動かない");
    // 空にした行は消え、その次へ移る。
    s.key_with(tab, SHIFT);
    s.key(back);
    s.key(back);
    s.key(back);
    s.key(tab);
    s.key(x);
    s.key_with(tab, SHIFT);
    assert_eq!(s.lyric_text(), "あさx\nよるx");
    // 間に開いた空の行と、終わりの空の行からも。
    s.key_with(PhysicalKey::Enter, SHIFT);
    s.key(y);
    s.key(tab);
    s.key(y);
    s.key(PhysicalKey::Enter);
    assert_eq!(s.lyric_text(), "あさx\ny\nよるxy");
    s.key(tab);
    s.key(x);
    s.click_away();
    assert_eq!((s.lyric_text().as_str(), text_of(&s, OTHER).as_str()), ("あさx\ny\nよるxy", "らyxx"));
    // まとめて届いても、押した分だけ進む。
    s.click_row("あさx");
    s.type_at_once(&[(tab, ElementState::Pressed), (tab, ElementState::Released), (tab, ElementState::Pressed)]);
    s.settle();
    s.key(x);
    s.click_away();
    assert_eq!(s.lyric_text(), "あさx\ny\nよるxyx");

    // 空の行だけが残ると本文は空になるが、欄は開いたまま。
    let mut s = screen(dir.path(), "\nひる", EditorTab::Lyrics);
    s.click_row("ひる");
    s.key(PhysicalKey::End);
    s.key(back);
    s.key(back);
    s.key_with(tab, SHIFT);
    s.key(x);
    s.click_away();
    assert_eq!(s.lyric_text(), "x");

    // 曲に書けない間は、打った欄では理由を出して残り、打っていない欄からは移る。
    let mut s = screen(dir.path(), "あさ\nひる\nよる", EditorTab::Lyrics);
    s.bake(&[OTHER], BounceMode::WithFx);
    s.click_row("あさ");
    s.key(tab);
    s.key(x);
    s.key(tab);
    assert_eq!(s.status(), BUSY);
    s.key(x);
    s.click_away();
    s.baked();
    assert_eq!(s.lyric_text(), "あさ\nひるxx\nよる");
}

/// 空の欄を開いたまま、下の行をダブルクリックすると、その行の語を選ぶ (空の欄が消えて行がずれるのは、その後)。
#[test]
fn 空の欄から下の行をダブルクリックする() {
    let dir = tempfile::tempdir().unwrap();
    for mods in [SHIFT, Modifiers::default()] {
        let mut s = screen(dir.path(), "あさ\nひる", EditorTab::Lyrics);
        let set = crate::event_lyrics::LyricEvent::SetClipText { clip: OTHER, text: "はる\nなつ".into() };
        s.app.handle_event(AppEvent::Lyrics(set));
        s.click_row(if mods.shift { "あさ" } else { "ひる" });
        s.key(PhysicalKey::End);
        s.key_with(PhysicalKey::Enter, mods);
        let (at, below) = (s.find("はる")[0], s.find("なつ")[0]);
        s.click(at);
        s.click(at);
        s.key(PhysicalKey::Char('X'));
        s.click_away();
        assert_eq!((text_of(&s, OTHER).as_str(), s.lyric_text().as_str()), ("x\nなつ", "あさ\nひる"), "{mods:?}");
        assert!(s.find("なつ")[0].1 < below.1 - 20.0, "空の欄は消えた");
    }
}

/// 帯で打って待っている字は歌詞タブにも見え、続きを打てる。違う行を打てば、両方とも入る。
#[test]
fn 帯と歌詞タブの両方で待つ() {
    let dir = tempfile::tempdir().unwrap();
    for (row, text) in [("ひる", "あxさ\nyひる"), ("あxさ", "yあxさ\nひる")] {
        let mut s = screen(dir.path(), "あさ\nひる", EditorTab::Clip);
        s.click_strip("さ");
        s.bake(&[OTHER], BounceMode::WithFx);
        s.key(PhysicalKey::Char('X'));
        s.click_away();
        s.app.show_editor_tab(EditorTab::Lyrics);
        s.settle();
        s.click_row(row);
        s.key(PhysicalKey::Home);
        s.key(PhysicalKey::Char('Y'));
        s.click_away();
        s.baked();
        assert_eq!((s.lyric_text().as_str(), s.waiting()), (text, false), "{}", s.status());
    }
}

/// 待っている間に別のプロジェクトへ移っても、元の曲の、打った行に入る。
#[test]
fn 別のプロジェクトへ移っても_元の曲に入る() {
    let dir = tempfile::tempdir().unwrap();
    for tab in [EditorTab::Clip, EditorTab::Lyrics] {
        for left in [false, true] {
            let mut s = screen(dir.path(), "あさ", tab);
            let song_tab = s.app.cur.key;
            if tab == EditorTab::Clip { s.click_strip("さ") } else { s.click_row("あさ") }
            s.key(PhysicalKey::Home);
            s.bake(&[OTHER], BounceMode::WithFx);
            s.key(PhysicalKey::Char('X'));
            if left {
                s.click_away();
            }
            s.key_with(PhysicalKey::Char('N'), CTRL);
            assert_ne!(s.app.cur.key, song_tab);
            s.settle();
            s.baked();
            assert_ne!(s.app.cur.key, song_tab, "裏のタブのまま");
            s.app.switch_tab(song_tab);
            s.settle();
            assert_eq!((s.lyric_text().as_str(), s.waiting(), s.editing()), ("xあさ", false, false), "{tab:?} {left}");
        }
    }
}

/// そのクリップ自身をその場で焼いたら、書く先が無いので入れずに知らせる。別のトラックに焼いたなら、元のクリップに入る。
#[test]
fn 打っているクリップ自身を焼く() {
    let dir = tempfile::tempdir().unwrap();
    for mode in [BounceMode::InPlace, BounceMode::WithFx] {
        let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
        s.click_strip("さ");
        s.bake(&[CLIP], mode);
        s.key(PhysicalKey::Char('X'));
        s.click_away();
        assert!(s.waiting());
        s.baked();
        assert!(!s.waiting() && !s.editing());
        if mode == BounceMode::InPlace {
            assert!(matches!(s.app.cur.song_doc.song().content_by_key(CLIP), Some(ClipContent::Audio(_))), "{}", s.status());
            assert!(s.status().contains("「あxさ」は、書く行が無くなった"), "{}", s.status());
        } else {
            assert_eq!(s.lyric_text(), "あxさ");
        }
    }
}

/// 2 つを続けて焼く間に、焼き終えた方の歌詞を打っていても、2 つ目が始まり、焼いた音は両方とも置かれる。
#[test]
fn 続けて焼く間に打っても_焼いた音は捨てられない() {
    let dir = tempfile::tempdir().unwrap();
    for left in [false, true] {
        let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
        s.bake(&[CLIP, OTHER], BounceMode::WithFx);
        assert_eq!(s.app.cur.pipc.pending_clip_fx_bounce.as_ref().unwrap().source, CLIP);
        s.app.show_editor_tab(EditorTab::Lyrics);
        s.settle();
        s.click_row("あさ");
        s.key(PhysicalKey::Home);
        s.key(PhysicalKey::Char('X'));
        if left {
            s.click_away();
        }
        s.baked();
        assert_eq!((s.lyric_text().as_str(), s.waiting()), ("あさ", left), "2 つ目の合成を待つ間も書かない");
        s.synthesized();
        s.baked();
        assert!(s.status().contains("完了") && !s.status().contains("破棄"), "{}", s.status());
        if !left {
            s.click_away();
        }
        assert_eq!((s.lyric_text().as_str(), s.waiting()), ("xあさ", false));
    }
}

/// 待っていた字が入った後の書き出しは、その字の漢字の読みを待ってから始まる。
#[test]
fn 待っていた字の読みが届いてから_次を描き始める() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
    s.click_strip("さ");
    s.bake(&[OTHER], BounceMode::WithFx);
    s.compose(ImeEvent::Commit("空".into()));
    s.click_away();
    s.baked();
    assert_eq!((s.lyric_text().as_str(), s.app.voicevox.lyric_readings_asked()), ("あ空さ", 1));
    s.app.begin_loudness_analysis(None);
    assert!(!s.app.offline_render_busy() && s.app.cur.transport.pending_render.is_some(), "読みを待つ: {}", s.status());
    let (project, queried) = (s.app.cur.key, vec!["空".to_string()]);
    let readings = vec![("空".to_string(), "そら".to_string())];
    s.app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::ReadingsLoaded { project, readings, queried, answered: true }));
    assert!(s.app.offline_render_busy(), "{}", s.status());
}

/// 焼いている間に終了・タブを閉じる操作をしたら、焼き込みをやめて、打った字を曲に入れてから保存するかを聞く。
#[test]
fn 焼いている間に閉じても_打った字を失わない() {
    let dir = tempfile::tempdir().unwrap();
    for quit in [false, true] {
        let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
        s.app.cur.song_doc.mark_saved();
        s.click_strip("さ");
        s.bake(&[OTHER], BounceMode::WithFx);
        s.key(PhysicalKey::Char('X'));
        let key = s.app.cur.key;
        if quit {
            s.app.handle_event(AppEvent::Quit(crate::shutdown::QuitRequest::USER));
        } else {
            s.app.request_close_tabs(vec![key]);
        }
        assert_eq!((s.lyric_text().as_str(), s.app.offline_render_busy()), ("あxさ", false));
        assert!(s.app.ui_ephemeral.dirty_guard.is_some(), "保存するかを聞く: {}", s.status());
    }
}

/// 別の歌声トラック 2 を足し、両方のクリップを開いて、[`CLIP`] のトラックをロックできる形にする。
fn with_second_track(s: &mut Screen) -> ClipKey {
    let other = ClipKey { track_id: 2, clip_id: 1 };
    s.app.edit_song(|song| {
        let content = MidiContent { lyric_text: "よる".into(), ..MidiContent::default() };
        let content_id = song.alloc_content(ClipContent::Midi(content), String::new());
        let mut track = song.tracks[0].clone();
        track.id = other.track_id;
        track.devices.clear();
        track.clips = vec![Clip { id: 1, content_id, length_beats: 16.0, ..Clip::default() }];
        song.tracks.push(track);
    });
    s.app.set_clip_selection(vec![CLIP, other]);
    s.settle();
    other
}

/// 歌詞タブで打ってからロックし、外を押して待たせる。
fn wait_for_lock(s: &mut Screen) {
    s.click_row("あさ");
    s.key(PhysicalKey::Home);
    s.key(PhysicalKey::Char('X'));
    s.app.cur.view.locked_pr_tracks.insert(CLIP.track_id);
    s.click_away();
    assert!(s.waiting() && s.status().contains("トラックのロックを外したら"), "{}", s.status());
    assert_eq!(s.lyric_text(), "あさ");
}

/// ロック中に待たせた字があるまま閉じる・終了すると、字を曲に入れてから、保存するかを聞く。
#[test]
fn ロック中に待たせた字は_閉じても失わない() {
    for quit in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = screen(dir.path(), "あさ", EditorTab::Lyrics);
        with_second_track(&mut s);
        s.app.cur.song_doc.mark_saved();
        wait_for_lock(&mut s);
        let key = s.app.cur.key;
        if quit {
            s.app.handle_event(AppEvent::Quit(crate::shutdown::QuitRequest::USER));
        } else {
            s.app.request_close_tabs(vec![key]);
        }
        assert_eq!((s.lyric_text().as_str(), s.waiting()), ("xあさ", false));
        assert!(s.app.ui_ephemeral.dirty_guard.is_some(), "保存するかを聞く: {}", s.status());
    }
}

/// ロック中に待たせた字は、クリップを別のトラックへ動かしても、動いた先に入る。
#[test]
fn 待っている間に別のトラックへ動かしたクリップに入る() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ", EditorTab::Lyrics);
    let other = with_second_track(&mut s);
    wait_for_lock(&mut s);
    let moved = ClipKey { track_id: other.track_id, clip_id: 77 };
    s.app.edit_song(|song| {
        let clip = song.tracks[0].clips.remove(0);
        song.track_by_id_mut(2).unwrap().clips.push(Clip { id: 77, start_beat: 32.0, ..clip });
    });
    s.app.handle_event(AppEvent::SetClipSelection(vec![moved]));
    let Some(ClipContent::Midi(c)) = s.app.cur.song_doc.song().content_by_key(moved) else { panic!("midi") };
    assert_eq!((c.lyric_text.as_str(), s.app.has_waiting_lyric()), ("xあさ", false), "{}", s.app.ui_ephemeral.status_message);
}

/// 割った片の片方をその場で焼いても、同じ歌詞を持つもう片方に入る。
#[test]
fn 焼いて置き換わったクリップと同じ中身の片に入る() {
    let dir = tempfile::tempdir().unwrap();
    for left in [false, true] {
        let mut s = screen(dir.path(), "あさ", EditorTab::Lyrics);
        let rest = ClipKey { clip_id: 12, ..CLIP };
        s.app.edit_song(|song| {
            let clips = &mut song.tracks[0].clips;
            clips[0].length_beats = 2.0;
            let second = Clip { id: rest.clip_id, start_beat: 2.0, length_beats: 2.0, content_offset_beats: 2.0, ..clips[0].clone() };
            clips.push(second);
        });
        s.settle();
        s.bake(&[CLIP], BounceMode::InPlace);
        s.app.show_editor_tab(EditorTab::Lyrics);
        s.settle();
        s.click_row("あさ");
        s.key(PhysicalKey::Home);
        s.key(PhysicalKey::Char('X'));
        if left {
            s.click_away();
        }
        s.baked();
        let song = s.app.cur.song_doc.song();
        assert!(matches!(song.content_by_key(CLIP), Some(ClipContent::Audio(_))), "{}", s.status());
        let Some(ClipContent::Midi(c)) = song.content_by_key(rest) else { panic!("midi") };
        assert_eq!((c.lyric_text.as_str(), s.waiting()), ("xあさ", false), "{left} {}", s.status());
    }
}

/// 続けて焼く間にタブを移る・新しく作る・保存しても、焼き終えた音は捨てられず、待っている字は最後に入る。
#[test]
fn 続けて焼く間に保存やタブの移動をしても_焼いた音は捨てられない() {
    let dir = tempfile::tempdir().unwrap();
    for key in ['S', 'N'] {
        for left in [false, true] {
            let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
            s.bake(&[CLIP, OTHER], BounceMode::WithFx);
            s.app.show_editor_tab(EditorTab::Lyrics);
            s.settle();
            s.click_row("あさ");
            s.key(PhysicalKey::Home);
            s.key(PhysicalKey::Char('X'));
            if left {
                s.click_away();
            }
            s.baked();
            let song_tab = s.app.cur.key;
            s.key_with(PhysicalKey::Char(key), CTRL);
            if s.app.cur.key != song_tab {
                s.app.switch_tab(song_tab);
                s.settle();
            }
            assert_eq!(s.lyric_text(), "あさ", "{key} {left}: 焼いた音を置くまで書かない");
            // 保存が待つ、プラグインの中身の返事が来た扱い。
            s.app.cur.pipc.pending_state_queue.clear();
            s.synthesized();
            s.baked();
            assert!(!s.status().contains("破棄"), "{key} {left}: {}", s.status());
            s.click_away();
            assert_eq!((s.lyric_text().as_str(), s.waiting()), ("xあさ", false), "{key} {left}");
        }
    }
}

/// 曲にもう入っている字は、焼いている間に欄を抜けても待たない (Esc で「取り消した」と嘘を言わない)。
#[test]
fn 曲に入っている字は待たせない() {
    let dir = tempfile::tempdir().unwrap();
    for tab in [EditorTab::Clip, EditorTab::Lyrics] {
        let mut s = screen(dir.path(), "あさ", tab);
        if tab == EditorTab::Clip { s.click_strip("さ") } else { s.click_row("あさ") }
        s.key(PhysicalKey::Home);
        s.compose(ImeEvent::Commit("そ".into()));
        s.app.write_typed_lyric();
        s.bake(&[OTHER], BounceMode::WithFx);
        assert_eq!(s.lyric_text(), "そあさ");
        s.click_away();
        assert!(!s.waiting() && !s.editing(), "{tab:?} {}", s.status());
    }
}

/// 待っていた字は、曲に入ったら手放す: 押し直した欄が開いていても、取り消した後の保存でもう 1 度は入らない。
#[test]
fn 取り消した字は_次の保存で戻らない() {
    let dir = tempfile::tempdir().unwrap();
    for tab in [EditorTab::Clip, EditorTab::Lyrics] {
        let mut s = screen(dir.path(), "あさ", tab);
        if tab == EditorTab::Clip { s.click_strip("さ") } else { s.click_row("あさ") }
        s.key(PhysicalKey::Home);
        s.bake(&[OTHER], BounceMode::WithFx);
        s.key(PhysicalKey::Char('X'));
        s.click_away();
        s.click_row("xあさ");
        s.baked();
        s.app.write_typed_lyric();
        assert_eq!(s.lyric_text(), "xあさ");
        s.undo();
        assert_eq!(s.lyric_text(), "あさ", "{tab:?}");
        s.app.write_typed_lyric();
        s.click_away();
        assert_eq!(s.lyric_text(), "あさ", "{tab:?}");
    }
}

/// 帯で打っている最中に、そのクリップ自身の焼き込みが終わったら、打った字が入らないことを知らせる。
#[test]
fn 打っている最中に_そのクリップが焼き上がる() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
    s.click_strip("さ");
    s.bake(&[CLIP], BounceMode::InPlace);
    s.key(PhysicalKey::Char('X'));
    s.baked();
    assert!(!s.waiting() && !s.editing());
    assert!(s.status().contains("「あxさ」は、書く行が無くなった"), "{}", s.status());
}

/// 待っている間に別のクリップを開けば、帯にはそのクリップの歌詞が出る (待っているのがセルの歌詞でも)。
#[test]
fn 待っている間に別のクリップを開く() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ", EditorTab::Clip);
    let cell = ClipKey { clip_id: 20, ..CLIP };
    s.app.edit_song(|song| {
        let content = MidiContent { lyric_text: "せる".into(), ..MidiContent::default() };
        let content_id = song.alloc_content(ClipContent::Midi(content), String::new());
        let scene_id = 1;
        song.scenes = vec![common::model::Scene::new(scene_id)];
        let clip = Clip { id: cell.clip_id, content_id, length_beats: 4.0, ..Clip::default() };
        song.tracks[0].session_clips = vec![common::model::SessionClip { scene_id, clip, launch: common::model::LaunchSettings::default() }];
    });
    s.app.open_lyric_edit(cell, common::lyric_lines::LinePlace::Line(0), 0);
    s.bake(&[OTHER], BounceMode::WithFx);
    s.key(PhysicalKey::Char('X'));
    s.click_away();
    assert!(s.waiting(), "{}", s.status());
    s.app.set_clip_selection(vec![CLIP]);
    s.settle();
    assert!(s.find("xせる").is_empty() && !s.find("さ").is_empty(), "帯は開いたクリップの歌詞");
    s.baked();
    let Some(ClipContent::Midi(c)) = s.app.cur.song_doc.song().content_by_key(cell) else { panic!("midi") };
    assert_eq!(c.lyric_text, "xせる");
}

/// [`CLIP`] を 2 つの片に割って、後ろの片を返す。
fn split_in_two(s: &mut Screen) -> ClipKey {
    let rest = ClipKey { clip_id: 12, ..CLIP };
    s.app.edit_song(|song| {
        let clips = &mut song.tracks[0].clips;
        clips[0].length_beats = 2.0;
        let second = Clip { id: rest.clip_id, start_beat: 2.0, length_beats: 2.0, content_offset_beats: 2.0, ..clips[0].clone() };
        clips.push(second);
    });
    s.settle();
    rest
}

fn text_of(s: &Screen, clip: ClipKey) -> String {
    let Some(ClipContent::Midi(c)) = s.app.cur.song_doc.song().content_by_key(clip) else { panic!("midi") };
    c.lyric_text.clone()
}

/// 何行も待っている間に元のクリップが焼かれて、同じ中身の別の片へ書くときも、どの行も自分の行に入る。
#[test]
fn 待っている行は_別の片へ書くときも_自分の行に入る() {
    let dir = tempfile::tempdir().unwrap();
    // 打つ順と、最後の行を帯の欄に戻しておくか。
    for (order, back) in [(["あさ", "よる", "ひる"], false), (["あさ", "よる", "ひる"], true), (["よる", "ひる", "あさ"], true)] {
        let mut s = screen(dir.path(), "あさ\nひる\nよる", EditorTab::Lyrics);
        let rest = split_in_two(&mut s);
        s.bake(&[CLIP], BounceMode::InPlace);
        s.app.show_editor_tab(EditorTab::Lyrics);
        s.settle();
        for line in order {
            s.click_row(line);
            s.key(PhysicalKey::Home);
            s.key(PhysicalKey::Char('X'));
        }
        s.click_away();
        if back {
            let serial = s.app.cur.peph.lyric_waiting.last().expect("待っている").serial;
            s.app.show_editor_tab(EditorTab::Clip);
            s.app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::Returned { clip: CLIP, serial }));
        }
        s.baked();
        assert_eq!((text_of(&s, rest).as_str(), s.waiting()), ("xあさ\nxひる\nxよる", false), "{order:?} {back} {}", s.status());
    }
}

/// 帯の空の行で空白だけを打っても、次に押した行の欄が開く。
#[test]
fn 空の行に空白を打ってから押した行が開く() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あ\n\nい\nう\nえ", EditorTab::Clip);
    s.app.open_lyric_edit(CLIP, common::lyric_lines::LinePlace::Line(4), 0);
    s.settle();
    s.compose(ImeEvent::Commit(" ".into()));
    s.click_strip("え");
    let edit = s.app.cur.peph.lyric_strip.edit.as_ref().expect("欄");
    let line = common::lyric_lines::line_text(&s.lyric_text(), edit.place).to_string();
    assert_eq!((s.lyric_text().as_str(), line.as_str()), ("あ\n\nい\nう\nえ", "え"));
}

/// 同じ中身のクリップが別のトラックにもあるとき、ロックで待っている字は、そちらで別の行を直しても見えたままで、そちらの帯で続きを打てる。
#[test]
fn 待っている字はリンクしたクリップからも見えて続きを打てる() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = screen(dir.path(), "あさ\nひる", EditorTab::Lyrics);
    let other = with_second_track(&mut s);
    s.app.edit_song(|song| {
        let content_id = song.clip_by_key(CLIP).unwrap().content_id;
        song.clip_by_key_mut(other).unwrap().content_id = content_id;
        let mut voice = song.tracks[0].devices[0].clone();
        let common::model::Device::Plugin(p) = &mut voice else { panic!("VOICEVOX") };
        p.id = song.alloc_device_id();
        song.tracks[1].devices.push(voice);
    });
    s.settle();
    s.click_row("あさ");
    s.key(PhysicalKey::Home);
    s.key(PhysicalKey::Char('X'));
    s.app.cur.view.locked_pr_tracks.insert(CLIP.track_id);
    s.click_away();
    assert!(s.waiting(), "{}", s.status());

    s.app.open_lyric_edit(other, common::lyric_lines::LinePlace::Line("あさ\n".len()), 0);
    s.app.show_editor_tab(EditorTab::Clip);
    s.settle();
    s.key(PhysicalKey::Char('Y'));
    s.key(PhysicalKey::Enter);
    assert_eq!((text_of(&s, other).as_str(), s.waiting()), ("あさ\nyひる", true), "{}", s.status());
    s.app.handle_event(AppEvent::SetPianoRollTargetClip(other));
    s.settle();
    s.click_text("xあさ");
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('Z'));
    s.key(PhysicalKey::Enter);
    assert_eq!((text_of(&s, other).as_str(), s.waiting()), ("xあさz\nyひる", false), "{}", s.status());
}
