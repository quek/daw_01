//! r.md #12 / #15 の回帰テスト (clip rename の dirty セマンティクス)。
//!
//! - #12: リネーム前後で名前が同じなら **dirty マークを付けない**
//!   (クリップ名の確定 `rename_clip_to` が `edit_song` を一切呼ばず早期 return する)。
//! - #15: 空文字は「名前をクリア」として通す (旧挙動は空文字を無視して
//!   元の名前に張り付いていた)。 クリア後は共有名が消え、 再度 dirty 化する。
//!
//! dirty 状態 (`SongDoc::is_dirty`) は JS script レイヤーに getter が無いので
//! ここ (handler レイヤー) で検証する。 名前自体の挙動 (空白を落とす / clear / 再リネーム) も見る。

use daw_gui::app::AppEvent;
use daw_gui::app_types::ClipKey;
use daw_gui::state::{RenameSurface, RenameTarget};

use super::support;

/// track0 に content_name 付き clip を 1 つ用意し、 保存済みベースライン
/// (clean) にして返す。 clip は非 Text (clip_contents エントリ無し = content_name
/// 経路)。 戻り値は index ベースの `ClipKey` (track 0 / clip 0)。
fn app_with_named_clip(name: &str) -> (daw_gui::app::AppData, ClipKey) {
    let (mut app, _a, _p, _d) = support::build_app();
    app.edit_song(|song| {
        let cid = song.alloc_content_id();
        song.set_content_name(cid, name.to_string());
        song.tracks[0].clips = vec![common::model::Clip {
            id: 1,
            start_beat: 0.0,
            length_beats: 4.0,
            content_id: cid,
            ..Default::default()
        }];
    });
    // 保存済みベースライン = clean。 以後の rename が dirty 化するかを観測する。
    app.cur.song_doc.mark_saved();
    assert!(!app.cur.song_doc.is_dirty(), "fixture starts clean");
    let track_id = app.cur.song_doc.song().tracks[0].id;
    (app, ClipKey { track_id, clip_id: 1 })
}

fn begin(target: ClipKey) -> AppEvent {
    AppEvent::BeginRename { target: RenameTarget::Clip(target), surface: RenameSurface::Header }
}

fn rename(app: &mut daw_gui::app::AppData, target: ClipKey, new_name: &str) {
    app.handle_event(begin(target));
    app.handle_event(AppEvent::RenameTextChanged { target: RenameTarget::Clip(target), text: new_name.to_string() });
    app.handle_event(AppEvent::CommitRename(RenameTarget::Clip(target)));
}

fn clip0_name(app: &daw_gui::app::AppData) -> String {
    let cid = app.cur.song_doc.song().tracks[0].clips[0].content_id;
    app.cur.song_doc.song().content_name(cid).to_string()
}

/// #12: 未編集のまま確定 (begin で seed された現在名をそのまま commit) しても
/// no-op。 production の「Rename をクリックしたが何もタイプせず確定」経路。
#[test]
fn commit_without_editing_is_not_dirty() {
    let (mut app, target) = app_with_named_clip("Chorus");

    // Changed を送らず (= edit buffer は begin の seed のまま) commit。
    app.handle_event(begin(target));
    app.handle_event(AppEvent::CommitRename(RenameTarget::Clip(target)));

    assert!(!app.cur.song_doc.is_dirty(), "no-op commit is not dirty (r.md #12)");
    assert_eq!(clip0_name(&app), "Chorus");
}

/// 別名に変えたときは従来どおり dirty 化する (no-op ガードの誤爆防止)。
#[test]
fn rename_to_different_name_is_dirty() {
    let (mut app, target) = app_with_named_clip("Verse A");

    rename(&mut app, target, "  Bridge  ");

    assert!(app.cur.song_doc.is_dirty(), "a real rename dirties");
    assert_eq!(clip0_name(&app), "Bridge", "前後の空白は落とす");
}

/// #69: 歌詞のある MIDI クリップも、名前の無い所から名前が付き、付け直せる (歌詞は変わらない)。
#[test]
fn a_clip_with_lyrics_can_be_named_and_renamed() {
    let (mut app, target) = app_with_named_clip("");
    app.edit_song(|song| {
        let midi = common::model::MidiContent { lyric_text: "あかねに".into(), ..Default::default() };
        song.tracks[0].clips[0].content_id = song.alloc_content(common::model::ClipContent::Midi(midi), String::new());
    });
    assert_eq!(clip0_name(&app), "");

    for name in ["サビ", "ベル"] {
        rename(&mut app, target, name);
        assert_eq!(clip0_name(&app), name);
    }
    let cid = app.cur.song_doc.song().tracks[0].clips[0].content_id;
    let common::model::ClipContent::Midi(midi) = &app.cur.song_doc.song().clip_contents[&cid] else { panic!("MIDI") };
    assert_eq!(midi.lyric_text, "あかねに");
}

/// #15: 空文字は共有名をクリアする (元の名前に張り付かない) + dirty 化する。
#[test]
fn rename_to_empty_clears_name_and_dirties() {
    let (mut app, target) = app_with_named_clip("Bridge");

    rename(&mut app, target, "");

    assert!(app.cur.song_doc.is_dirty(), "clearing a name is a real change (r.md #15)");
    assert_eq!(clip0_name(&app), "", "empty commit clears the shared name (r.md #15)");
    // 共有名 map からキー自体が消えている (空文字 sentinel を残さない)。
    let cid = app.cur.song_doc.song().tracks[0].clips[0].content_id;
    assert!(
        !app.cur.song_doc.song().clip_content_names.contains_key(&cid),
        "cleared name removes the map entry entirely"
    );

    // クリアした後にも付けられ、空白だけでも消える。
    rename(&mut app, target, "Outro");
    assert_eq!(clip0_name(&app), "Outro");
    rename(&mut app, target, "   ");
    assert_eq!(clip0_name(&app), "", "空白だけは空文字と同じ");
}

/// #15 + #12: 既にクリア済み (名前 "") の clip を空文字で確定しても no-op。
#[test]
fn empty_rename_on_already_empty_is_not_dirty() {
    let (mut app, target) = app_with_named_clip("Bridge");
    rename(&mut app, target, ""); // クリア (dirty)
    app.cur.song_doc.mark_saved(); // 新ベースライン = clean
    assert_eq!(clip0_name(&app), "");

    rename(&mut app, target, ""); // 既に空 → no-op

    assert!(
        !app.cur.song_doc.is_dirty(),
        "empty rename on an already-cleared name is a no-op (r.md #12)"
    );
}

/// リンクしたクリップ (中身を共有 = 名前も共有) の片方を改名中にもう片方の改名を始めると、前の改名が確定してから
/// 新しい入力欄の初期値を読む。先に読むと確定前の名前が初期値になり、そのまま確定すると前の改名が元に戻る。
#[test]
fn linked_clip_rename_reads_the_initial_text_after_committing_the_previous_one() {
    let (mut app, x) = app_with_named_clip("Old");
    app.edit_song(|song| {
        let linked = common::model::Clip { id: 2, start_beat: 8.0, ..song.tracks[0].clips[0].clone() };
        song.tracks[0].clips.push(linked);
    });
    let y = ClipKey { clip_id: 2, ..x };

    app.handle_event(begin(x));
    app.handle_event(AppEvent::RenameTextChanged { target: RenameTarget::Clip(x), text: "Foo".into() });
    app.handle_event(begin(y));
    assert_eq!(clip0_name(&app), "Foo", "前の改名は打った名前で確定する");
    let initial = app.cur.peph.inline_rename.as_ref().map(|r| r.text.as_str());
    assert_eq!(initial, Some("Foo"), "リンク先の初期値は確定後の名前");
}
