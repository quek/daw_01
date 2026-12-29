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
        self.app.has_left_lyric()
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
    s.click_row("+");
    s.click_row("よる");
    s.key(PhysicalKey::End);
    s.key(PhysicalKey::Char('Y'));
    s.click_away();
    assert_eq!(s.lyric_text(), "あさ\nひる\nよる");
    assert!(!s.find("あさx").is_empty() && !s.find("よるy").is_empty(), "打った字が見えたまま");
    s.baked();
    assert_eq!((s.lyric_text().as_str(), s.waiting()), ("あさx\nよるy", false));
    s.undo();
    assert_eq!(s.lyric_text(), "あさ\nひる\nよる");
}

/// 帯と歌詞タブの両方で、違う行を打って待つ。
#[test]
fn 帯と歌詞タブの両方で待つ() {
    let dir = tempfile::tempdir().unwrap();
    for (row, text) in [("ひる", "あxさ\nyひる"), ("あさ", "あxさ\nひる")] {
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
        // 同じ行を両方で打ったら、先に打った方が入り、もう片方は入れずに知らせる。
        assert_eq!((s.lyric_text().as_str(), s.waiting()), (text, false), "{}", s.status());
        assert_eq!(s.status().contains("「yあさ」は、書く行が無くなった"), row == "あさ", "{}", s.status());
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
