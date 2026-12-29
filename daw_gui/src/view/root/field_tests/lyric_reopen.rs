//! 歌詞の欄で打ったまま、エディタを閉じて開き直す・元に戻す・履歴を動かす。

use super::*;

const X: PhysicalKey = PhysicalKey::Char('X');
const ALT: Modifiers = Modifiers { ctrl: false, shift: false, alt: true, logo: false };

impl Screen {
    /// エディタの段を閉じる / 開く。
    fn toggle_editor(&mut self) {
        self.key_with(PhysicalKey::Char('B'), ALT);
        self.settle();
    }
}

/// 歌詞タブで打ったままエディタを閉じると、欄もそこで終わる。開き直して Enter や欄の外を押しても、もう 1 度は書かれない。
#[test]
fn 打ったまま閉じて開き直しても_2_度は書かれない() {
    let end = |s: &mut Screen| {
        let (number, line) = (*s.find("+").last().unwrap(), s.find("ひる")[0]);
        s.click((line.0, number.1));
    };
    let blank = |s: &mut Screen| {
        s.click_text("あさ");
        s.key(PhysicalKey::End);
        s.key_with(PhysicalKey::Enter, SHIFT);
    };
    let enter = |s: &mut Screen| s.key(PhysicalKey::Enter);
    type Do<'a> = &'a dyn Fn(&mut Screen);
    let cases: [(Do, &str); 2] = [(&end, "あさ\nひる\nx"), (&blank, "あさ\nx\nひる")];
    for (open, want) in cases {
        for finish in [&enter as Do, &Screen::click_away] {
            let mut s = Screen::vocal("あさ\nひる", 6, EditorTab::Lyrics);
            open(&mut s);
            s.key(X);
            s.toggle_editor();
            assert!(s.find("ひる").is_empty(), "前提: 閉じた");
            assert_eq!(s.lyric_text(), want, "閉じたら書く");
            s.toggle_editor();
            finish(&mut s);
            assert_eq!(s.lyric_text(), want);
        }
    }
}

/// 閉じている間に取り消した字は、開き直しても戻って来ない。
#[test]
fn 閉じている間に取り消した字は_開き直しても書かれない() {
    let mut s = Screen::vocal("あさ\nひる", 6, EditorTab::Lyrics);
    s.click_text("ひる");
    s.key(PhysicalKey::End);
    s.key(X);
    s.toggle_editor();
    assert_eq!(s.lyric_text(), "あさ\nひるx");
    s.key_with(PhysicalKey::Char('Z'), CTRL);
    assert_eq!(s.lyric_text(), "あさ\nひる");
    s.toggle_editor();
    s.key(PhysicalKey::Enter);
    s.click_away();
    assert_eq!(s.lyric_text(), "あさ\nひる");
    // 打っていない欄も、閉じたら終わる。
    s.click_text("ひる");
    s.toggle_editor();
    s.app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetClipText { clip: CLIP, text: "あさ\nよる".into() }));
    s.toggle_editor();
    s.key(X);
    s.click_away();
    assert_eq!(s.lyric_text(), "あさ\nよる");
}

/// 本文にある空の行 (連の区切り) で打って消しても、空の行は残る。字のある行を空にすれば、その行は消える。
#[test]
fn 空の行で打って消しても_空の行は残る() {
    let save = |s: &mut Screen| s.app.write_typed_lyric();
    type Do<'a> = &'a dyn Fn(&mut Screen);
    for finish in [&save as Do, &Screen::click_away, &|s| s.key(PhysicalKey::Enter)] {
        let mut s = Screen::vocal("あさ\n\nひる", 6, EditorTab::Lyrics);
        let (above, below) = (s.find("あさ")[0], s.find("ひる")[0]);
        s.click((above.0, (above.1 + below.1) * 0.5));
        s.key(X);
        s.key(PhysicalKey::Backspace);
        finish(&mut s);
        assert_eq!(s.lyric_text(), "あさ\n\nひる");
        s.click_away();
        assert_eq!(s.lyric_text(), "あさ\n\nひる", "その後で抜けても");
        s.click_text("ひる");
        s.key(PhysicalKey::End);
        s.key(PhysicalKey::Backspace);
        s.key(PhysicalKey::Backspace);
        finish(&mut s);
        assert_eq!(s.lyric_text(), "あさ\n");
    }
}

/// 打ったまま編集履歴の行を押すと、押した所の歌詞になり、打った字は書き戻されない。前へ戻るなら、打った字は取り消した側に残る。
#[test]
fn 打ったまま編集履歴を押す() {
    for tab in [EditorTab::Lyrics, EditorTab::Clip] {
        for forward in [false, true] {
            let mut s = Screen::vocal("あさ", 6, tab);
            let set = |s: &mut Screen, text: &str| {
                s.app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetClipText { clip: CLIP, text: text.into() }));
            };
            set(&mut s, "あさ\nひる");
            set(&mut s, "あさ\nよる");
            s.app.undo();
            s.app.handle_event(AppEvent::ToggleUndoHistory);
            s.settle();
            if tab == EditorTab::Lyrics {
                s.click_text("ひる");
            } else {
                s.click_strip("ひ");
            }
            s.key(PhysicalKey::End);
            s.key(X);
            // 新しい順に並ぶ: 「よる」にした・「ひる」を足した・その前。
            let rows = s.find("歌詞編集");
            let (now, count) = (s.app.cur.song_doc.history_current(), s.app.cur.song_doc.history_labels().len());
            let row = count - 1 - if forward { now + 1 } else { now - 1 };
            s.click((rows[0].0, rows[0].1 + (rows[1].1 - rows[0].1) * row as f32));
            let want = if forward { "あさ\nよる" } else { "あさ" };
            s.settle();
            assert_eq!(s.lyric_text(), want, "{tab:?} {forward}");
            s.key(PhysicalKey::Enter);
            s.click_away();
            assert_eq!(s.lyric_text(), want, "{tab:?} {forward}: 後で書き戻さない");
            if !forward {
                s.app.redo();
                s.app.redo();
                assert_eq!(s.lyric_text(), "あさ\nひるx", "{tab:?}: 打った字はやり直せる");
            }
        }
    }
}
