//! 歌詞以外の欄 (セリフ・名前・数値) に打ちかけの字と、保存・タブの切り替え・終了のキー。

use super::*;

/// 1 つ目のトラックに、セリフ `text` のクリップを置いて選んだ画面。`dir` に保存済み。
fn talk(text: &str, dir: &std::path::Path) -> Screen {
    let mut s = Screen::vocal("あ", 1, EditorTab::Clip);
    s.app.cur.song_doc.file_path = Some(dir.join("song.daw"));
    s.app.edit_song(|song| {
        let content = common::model::TextContent { text: text.into(), ..Default::default() };
        let content_id = song.alloc_content(ClipContent::Text(content), String::new());
        song.tracks[0].clips = vec![Clip { id: CLIP.clip_id, content_id, length_beats: 16.0, ..Clip::default() }];
    });
    s.app.set_clip_selection(vec![CLIP]);
    s.settle();
    s
}

fn body(s: &Screen) -> String {
    let Some(ClipContent::Text(t)) = s.app.cur.song_doc.song().content_by_key(CLIP) else { panic!("text") };
    t.text.clone()
}

/// インスペクタの (左の列の) 欄の中の `text` を押す。同じ字の見出しがその上にある。
fn click_field(s: &mut Screen, text: &str) {
    let at = s.find(text).into_iter().rfind(|at| at.0 < 300.0).unwrap_or_else(|| panic!("インスペクタに「{text}」が無い"));
    s.click(at);
    assert!(s.host.focused_widget().is_some(), "「{text}」の欄が開かない");
}

/// 打ちかけのセリフは保存に入り、欄は開いたまま続きを打てる。変換中の字は入らず、変換も続く。
#[test]
fn 打ちかけのセリフは保存に入り続けて打てる() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = talk("こんにちは", dir.path());
    click_field(&mut s, "こんにちは");
    s.key(PhysicalKey::Char('X'));
    s.key_with(PhysicalKey::Char('S'), CTRL);
    assert_eq!(body(&s), "x");
    s.key(PhysicalKey::Char('Y'));
    s.compose(ImeEvent::Preedit { text: "そら".into(), cursor: None });
    s.key_with(PhysicalKey::Char('S'), CTRL);
    assert_eq!(body(&s), "xy", "変換中の字は入らない");
    s.compose(ImeEvent::Commit("空".into()));
    s.key(PhysicalKey::Backspace);
    s.key(PhysicalKey::Backspace);
    s.key(PhysicalKey::Enter);
    assert_eq!(body(&s), "x");
}

/// 打ちかけのセリフは、終了のキーなら保存するかを聞く前に、タブを替えるキーなら替わる前のタブの曲に入る。
#[test]
fn 打ちかけのセリフは終了とタブの切り替えでも残る() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = talk("こんにちは", dir.path());
    s.app.cur.song_doc.mark_saved();
    click_field(&mut s, "こんにちは");
    s.key(PhysicalKey::Char('X'));
    s.key_with(PhysicalKey::Char('Q'), CTRL);
    assert_eq!(body(&s), "x");
    assert!(!s.app.shutdown.is_shutting_down(), "保存するかを聞かずに終わった");

    let mut s = talk("こんにちは", dir.path());
    let tab = s.app.cur.key;
    s.app.handle_event(AppEvent::New);
    s.app.switch_tab(tab);
    s.settle();
    click_field(&mut s, "こんにちは");
    s.key(PhysicalKey::Char('X'));
    s.key_with(PhysicalKey::Tab, CTRL);
    assert_ne!(s.app.cur.key, tab, "前提: タブが替わる");
    s.app.switch_tab(tab);
    assert_eq!(body(&s), "x");
}

/// ほかに変更のある曲を窓の ✕ で終え、確認で「保存して終了」を選ぶと、打ちかけのセリフも保存に入る。
#[test]
fn 確認で保存を選ぶと打ちかけのセリフも入る() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = talk("こんにちは", dir.path());
    click_field(&mut s, "こんにちは");
    s.key(PhysicalKey::Char('X'));
    s.app.handle_event(AppEvent::Quit(crate::shutdown::QuitRequest::USER));
    assert!(s.app.ui_ephemeral.dirty_guard.is_some(), "前提: 保存するかを聞く");
    s.settle();
    s.key(PhysicalKey::Char('Y'));
    assert!(s.app.ui_ephemeral.dirty_guard.is_none(), "前提: 保存を選んだ");
    assert_eq!(body(&s), "x");
}

/// クリップの名前・トラックの改名・画面のいちばん上の BPM の欄も、打ちかけの字が保存に入る。
#[test]
fn 名前と数値の欄も保存に入る() {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Screen::vocal("あ", 1, EditorTab::Clip);
    s.app.cur.song_doc.file_path = Some(dir.path().join("song.daw"));
    let content_id = s.app.cur.song_doc.song().clip_by_key(CLIP).unwrap().content_id;
    let name = crate::state::RenameTarget::Clip(CLIP);
    s.app.handle_event(AppEvent::BeginRename { target: name, surface: crate::state::RenameSurface::Header });
    s.app.handle_event(AppEvent::RenameTextChanged { target: name, text: "なまえ".into() });
    s.app.handle_event(AppEvent::CommitRename(name));
    s.settle();
    click_field(&mut s, "なまえ");
    s.key(PhysicalKey::Char('X'));
    s.key_with(PhysicalKey::Char('S'), CTRL);
    assert_eq!(s.app.cur.song_doc.song().content_name(content_id), "x");
    s.key(PhysicalKey::Enter);

    let target = crate::state::RenameTarget::Track(CLIP.track_id);
    s.app.handle_event(AppEvent::BeginRename { target, surface: crate::state::RenameSurface::Header });
    s.settle();
    s.key(PhysicalKey::Char('Y'));
    s.key_with(PhysicalKey::Char('S'), CTRL);
    assert_eq!(s.app.cur.song_doc.song().tracks[0].name, "y");
    assert!(s.app.cur.peph.inline_rename.is_none(), "改名の欄は Enter と同じに閉じる");

    let bpm = s.find("120.0");
    s.click(bpm[0]);
    s.key(PhysicalKey::Char('9'));
    s.key(PhysicalKey::Char('0'));
    s.key_with(PhysicalKey::Char('S'), CTRL);
    assert!((s.app.cur.song_doc.song().bpm - 90.0).abs() < 1e-3, "{}", s.app.cur.song_doc.song().bpm);
}
