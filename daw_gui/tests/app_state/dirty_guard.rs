//! 未保存変更がある状態で「タブを破棄する操作」 (終了 / タブを閉じる) をしようと
//! したときの保存確認ガードの回帰テスト。`docs/plan_project_tabs.md` §5.2: New / Open は
//! タブを置き換えない (新しいタブに開く) のでガードを通らない。
//!
//! 検証する状態機械 (`AppData`):
//! - `AppEvent::Quit` / `request_guarded_action`: dirty なら確認モーダルを開く /
//!   clean なら即操作実行
//! - `DirtyGuardDiscard`: 保存せず操作実行 (終了 / タブを閉じる)
//! - `DirtyGuardCancel`: 操作取りやめ (プロジェクト維持)
//! - `DirtyGuardSave` (同期): plugin 無し project は即保存 → 操作実行
//! - `DirtyGuardSave` (非同期): plugin 有り project は plugin state 取得
//!   (`AllStatesReceived`) を待ってから保存 → 操作実行

use common::protocol::{PluginCommand, PluginEvent};
use tokio::sync::mpsc::UnboundedReceiver;

use daw_gui::app::{AppData, AppEvent, DirtyGuardAction};
use daw_gui::event_tabs::TabEvent;
use daw_gui::shutdown::QuitRequest;
use daw_gui::state::file_dialog::STILL_OPEN;
use daw_gui::state::ui_ephemeral::GuardAfterSave;

use super::support::{self, load_instrument};

/// 旧 dirty_guard.rs 独立バイナリ時代のシグネチャを保つ thin adapter。
/// audio_rx をここで drop する (= closed channel で走る) のも旧挙動の保存。
fn build_app() -> (AppData, UnboundedReceiver<PluginCommand>) {
    let (app, _audio_rx, plugin_rx, _dispatcher) = support::build_app();
    (app, plugin_rx)
}

/// 保存先の選択を開いた形にする (実物の画面は開かない)。`None` = 開いたままだと知らせた。
fn press_save_as(app: &mut AppData) -> Option<u64> {
    let key = app.pk();
    app.ui_ephemeral.save_as_dialog.press(key, &mut app.ui_ephemeral.status_message)
}

// ---------------------------------------------------------------------------
// 終了 (Quit) ケース — 旧 close_confirm テストを DirtyGuard へ移行。
// ---------------------------------------------------------------------------

#[test]
fn save_without_plugins_saves_synchronously_then_quits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Quit(QuitRequest::USER));

    app.handle_event(AppEvent::DirtyGuardSave);

    assert!(path.exists(), "project file written: {}", path.display());
    assert!(!app.cur.song_doc.is_dirty(), "is_dirty cleared after save");
    assert!(app.shutdown.is_shutting_down(), "sync save quits immediately");
    assert!(app.ui_ephemeral.dirty_guard.is_none(), "modal closed");
    assert!(app.ui_ephemeral.guard_after_save.is_none(), "no async wait needed");
}

#[test]
fn save_with_plugins_waits_for_states_then_quits() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    load_instrument(&mut app);
    assert!(
        app.cur.pipc.pending_state_queue.is_empty(),
        "queue empty after plugin load"
    );
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::Quit(QuitRequest::USER));

    // 「保存して終了」: plugin 有りなので save は非同期 (state 取得待ち)。
    app.handle_event(AppEvent::DirtyGuardSave);
    assert!(!app.shutdown.is_shutting_down(), "must wait for plugin states before quitting");
    assert_eq!(
        app.ui_ephemeral.guard_after_save,
        Some(GuardAfterSave { project: app.pk(), action: DirtyGuardAction::Quit(QuitRequest::USER) }),
        "marked to quit after async save"
    );
    assert!(app.ui_ephemeral.dirty_guard.is_none(), "modal closed");
    assert!(!path.exists(), "not saved yet (awaiting states)");

    // plugin state 到着 → 保存実行 → 終了確定。
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));

    assert!(path.exists(), "project saved after states arrive");
    assert!(!app.cur.song_doc.is_dirty(), "is_dirty cleared after async save");
    assert!(app.shutdown.is_shutting_down(), "quits after async save completes");
    assert!(app.ui_ephemeral.guard_after_save.is_none(), "async-quit intent cleared");
}

// ---------------------------------------------------------------------------
// `docs/plan_project_tabs.md` §5.2: New / Open はタブを置き換えないのでガードを通らない。
// 破壊操作はタブを閉じる (`TabEvent::Close`) で、終了と同じガードを通る。
// ---------------------------------------------------------------------------

#[test]
fn new_opens_a_new_tab_without_guard_even_when_dirty() {
    let (mut app, _rx) = build_app();
    let path = std::path::PathBuf::from("C:/some/proj.daw");
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    let first = app.pk();

    app.handle_event(AppEvent::New);

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "New never asks (Q4)");
    assert_eq!(app.tabs.len(), 2, "New adds a tab");
    assert_ne!(app.pk(), first, "the new tab is active");
    assert!(app.cur.song_doc.file_path.is_none(), "fresh Untitled");
    assert!(!app.cur.song_doc.is_dirty(), "fresh project is clean");
    let old = app.tab(first).expect("first tab still open");
    assert_eq!(old.song_doc.file_path, Some(path), "old tab kept its file");
    assert!(old.song_doc.is_dirty(), "old tab keeps its unsaved edits");
}

#[test]
fn open_recent_into_dirty_tab_opens_a_new_tab() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("other.daw");
    let (mut app, _rx) = build_app();
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.normalize(|_| {});
    let first = app.pk();

    app.handle_event(AppEvent::OpenRecent(proj.clone()));

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "Open never asks (Q4)");
    assert_eq!(app.tabs.len(), 2, "opened into a new tab");
    assert_ne!(app.pk(), first);
    assert_eq!(app.cur.song_doc.file_path.as_ref(), Some(&proj));
    assert!(app.tab(first).unwrap().song_doc.is_dirty(), "old tab untouched");
}

#[test]
fn open_recent_into_pristine_tab_replaces_it() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("other.daw");
    let (mut app, _rx) = build_app();
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    let first = app.pk();

    app.handle_event(AppEvent::OpenRecent(proj.clone()));

    assert_eq!(app.tabs.len(), 1, "pristine Untitled is replaced, not kept");
    assert_eq!(app.pk(), first);
    assert_eq!(app.cur.song_doc.file_path.as_ref(), Some(&proj));
}

#[test]
fn open_recent_of_an_already_open_file_switches_to_its_tab() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("other.daw");
    let (mut app, _rx) = build_app();
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.handle_event(AppEvent::OpenRecent(proj.clone()));
    let opened = app.pk();
    app.handle_event(AppEvent::New);
    assert_ne!(app.pk(), opened);

    app.handle_event(AppEvent::OpenRecent(proj.clone()));

    assert_eq!(app.pk(), opened, "switched back instead of opening twice");
    assert_eq!(app.tabs.len(), 2, "no third tab");
}

#[test]
fn dirty_close_tab_discard_closes_it_and_leaves_untitled() {
    let (mut app, _rx) = build_app();
    app.cur.song_doc.file_path = Some(std::path::PathBuf::from("C:/some/proj.daw"));
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));

    app.handle_event(AppEvent::DirtyGuardDiscard);

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "modal closed after discard");
    assert_eq!(app.tabs.len(), 1, "last tab closed → one Untitled remains (Q5)");
    assert_ne!(app.pk(), key, "the closed tab is gone");
    assert!(app.cur.song_doc.file_path.is_none(), "fresh Untitled");
    assert!(!app.cur.song_doc.is_dirty(), "fresh project is clean");
}

#[test]
fn dirty_close_tab_cancel_keeps_tab() {
    let (mut app, _rx) = build_app();
    let path = std::path::PathBuf::from("C:/some/proj.daw");
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));

    app.handle_event(AppEvent::DirtyGuardCancel);

    assert!(app.ui_ephemeral.dirty_guard.is_none(), "modal closed after cancel");
    assert_eq!(app.pk(), key, "tab kept");
    assert_eq!(app.cur.song_doc.file_path, Some(path));
    assert!(app.cur.song_doc.is_dirty(), "cancel does not discard or save");
}

#[test]
fn dirty_close_tab_save_then_closes() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));

    // 「保存して閉じる」: plugin 無しなので同期保存 → 閉じる。
    app.handle_event(AppEvent::DirtyGuardSave);

    assert!(path.exists(), "project saved before closing");
    assert!(app.ui_ephemeral.dirty_guard.is_none(), "modal closed");
    assert!(app.ui_ephemeral.guard_after_save.is_none(), "no async wait needed");
    assert_ne!(app.pk(), key, "tab closed after save");
    assert!(app.cur.song_doc.file_path.is_none(), "Untitled remains");
}

#[test]
fn close_others_asks_per_dirty_tab_in_order() {
    let (mut app, _rx) = build_app();
    let a = app.pk();
    app.cur.song_doc.normalize(|_| {}); // a: dirty
    app.handle_event(AppEvent::New);
    let b = app.pk();
    app.cur.song_doc.normalize(|_| {}); // b: dirty
    app.handle_event(AppEvent::New);
    let c = app.pk(); // c: clean, active

    app.handle_event(AppEvent::Tab(TabEvent::CloseOthers(c)));

    assert_eq!(app.pk(), a, "switched to the first dirty tab to ask");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![a, b])));
    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert_eq!(app.pk(), b, "then the second dirty tab");
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![b])));
    app.handle_event(AppEvent::DirtyGuardCancel);
    assert_eq!(app.tabs.order, vec![b, c], "cancel stops the sequence; b survives");
}

#[test]
fn second_guarded_action_ignored_while_modal_open() {
    let (mut app, _rx) = build_app();
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![key])));

    // モーダル表示中に別のガード操作が来ても、 最初の判断待ちを維持する。
    app.handle_event(AppEvent::Tab(TabEvent::CloseAll));
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "modal stays on the first action while awaiting user decision"
    );
}

// ---------------------------------------------------------------------------
// レビュー指摘の回帰テスト (非同期保存との競合 / クラッシュ leak)。
// ---------------------------------------------------------------------------

/// blocker: 手動保存 (plugin state 待ちで非同期) が in-flight の最中にタブを閉じると、
/// 旧コードはモーダルを出し、 「保存して続行」 で 2 個目の Save を積み、
/// 保存完了 → 空 song に差し替わった後に dangling な 2 個目 Save が
/// **旧 path へ空プロジェクトを上書き**してデータを破壊した。 修正後は閉じるのを
/// 保存完了まで保留し、 実プロジェクトを保存してから閉じる。
#[test]
fn close_tab_during_in_flight_save_preserves_old_project() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    load_instrument(&mut app); // plugin あり → 保存は非同期 (state 待ち)。
    // 識別用に追加トラックを入れ、 「空 New ではない」 ことを後で検証する。
    let extra = app.cur.song_doc.song().tracks[0].clone();
    app.edit_song(|song| song.tracks.push(extra));
    let real_track_count = app.cur.song_doc.song().tracks.len();
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();

    // 手動 Ctrl+S → plugin state 待ちの非同期保存が in-flight。
    app.handle_event(AppEvent::Save);
    assert!(
        !app.cur.pipc.pending_state_queue.is_empty(),
        "manual save in flight (state request queued)"
    );

    // 保存中に閉じる。 モーダルは出さず、 queue drain まで保留する。
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert!(app.ui_ephemeral.dirty_guard.is_none(), "no modal opened mid-save");
    assert_eq!(
        app.cur.pipc.guard_pending_action,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "close deferred until the state queue drains"
    );

    // plugin state 到着 → 実プロジェクトを保存 → queue drain → 再評価で閉じる。
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));

    let saved = common::project::load(&path).expect("project saved to disk");
    assert_eq!(
        saved.tracks.len(),
        real_track_count,
        "real project saved intact, NOT overwritten by an empty New"
    );
    assert_ne!(app.pk(), key, "tab closed after the save completed");
    assert!(app.cur.song_doc.file_path.is_none(), "Untitled remains");
    assert!(app.cur.pipc.guard_pending_action.is_none(), "deferred action consumed");
    assert!(app.ui_ephemeral.guard_after_save.is_none(), "no save-after intent left");
    assert!(
        app.cur.pipc.pending_state_queue.is_empty(),
        "no dangling save left in the queue"
    );
}

/// blocker (2nd review): 閉じるは **Save 以外**の plugin-state round-trip
/// (Deferred edit = DeleteTrack/Cut/Ungroup/RemoveDevice、 Copy) が in-flight の間も
/// 走らせてはいけない。 走らせると round-trip 完了処理 (track_id ベースの削除等) が
/// 閉じた後の別 project に誤適用される。 初版は `is_async_save_pending` (Save のみ)
/// で gate していて漏れていた。 修正後は pending_state_queue 全体で gate し、 drain 後に
/// 最新 dirty 状態で再評価する。
#[test]
fn close_tab_during_deferred_edit_defers_then_reevaluates() {
    let (mut app, _rx) = build_app();
    load_instrument(&mut app); // plugin あり → DeleteTracks は deferred round-trip。
    // 削除対象に 2 本目のトラックを用意 (id は必ず採番し直す — clone のまま push すると
    // 同 id が 2 本並び、 安定 id での削除が意図しない方を指す)。
    let extra = app.cur.song_doc.song().tracks[0].clone();
    let target_id = app
        .edit_song(|song| {
            let id = song.alloc_track_id();
            let mut t = extra;
            t.id = id;
            song.tracks.push(t);
            id
        })
        .expect("edit_song");
    let key = app.pk();

    // DeleteTracks → Deferred(DeleteTracks) を enqueue (= state round-trip in flight)。
    // 削除自体は完了時に実行されるので、 この時点では song 未変更。
    app.handle_event(AppEvent::DeleteTracks(vec![target_id]));
    assert!(
        !app.cur.pipc.pending_state_queue.is_empty(),
        "deferred delete round-trip in flight"
    );

    // round-trip 中に閉じる。 Song を捨てず、 モーダルも出さず保留する。
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert!(
        app.ui_ephemeral.dirty_guard.is_none(),
        "no modal while a deferred round-trip is in flight"
    );
    assert_eq!(
        app.cur.pipc.guard_pending_action,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "close deferred until the whole state queue drains (not just Save)"
    );

    // round-trip 完了 → 削除実行で project が dirty 化 → drain 後に閉じるを再評価
    // → dirty なので確認モーダルを開く (= 黙って捨てない)。
    app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));
    assert!(app.cur.pipc.guard_pending_action.is_none(), "deferred guard consumed");
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "re-evaluated to a save-confirm dialog after the delete applied"
    );
    assert_eq!(app.pk(), key, "tab still open");
}

/// ガードモーダル表示中の手動保存は無視する (= 余分な Save を queue に積まない)。
/// plugin 無しなら action_save は同期実行されファイルが書かれてしまうので、
/// gate が効いていればファイルは作られない。
#[test]
fn manual_save_ignored_while_guard_modal_open() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app(); // plugin 無し → 保存は同期。
    app.cur.song_doc.file_path = Some(path.clone());
    app.cur.song_doc.normalize(|_| {});
    let key = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Close(key))); // dirty → モーダル。
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![key])));

    app.handle_event(AppEvent::Save);

    assert!(!path.exists(), "manual Save gated while the guard modal is open");
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "modal still awaiting the user's decision"
    );
}

/// major: plugin host がクラッシュすると in-flight 保存は完了しない。 旧コードは
/// `guard_after_save` を Some のまま残し、 以後 閉じる/終了(✕) が
/// `request_guarded_action` の早期 return で恒久ロックされた。 修正後は disconnect
/// で stuck state を破棄し、 ガードが再び機能する。
///
/// (r.md #61) **終了意図だけは捨てずに聞き直す**。破棄系 (タブを閉じる) は
/// 保存が成立していない状態で捨てると未保存変更を失うので実行
/// しないが、終了は song を触らないので「保存して終了しますか」を最新状態で
/// 問い直すのが正しい (黙って消すと ✕ が効かなかったようにしか見えない)。
#[test]
fn plugin_host_disconnect_reasks_quit_and_unblocks_dirty_guard() {
    let (mut app, _rx) = build_app();
    let key = app.pk();
    // 非同期 round-trip 待ちで両方の deferred ガード state が立った状況を模す。
    app.ui_ephemeral.guard_after_save =
        Some(GuardAfterSave { project: key, action: DirtyGuardAction::Quit(QuitRequest::USER) });
    app.cur.pipc.guard_pending_action = Some(DirtyGuardAction::CloseTabs(vec![key]));
    app.cur.song_doc.normalize(|_| {});

    app.handle_event(AppEvent::Plugin(PluginEvent::ChildDisconnected));

    assert!(
        app.ui_ephemeral.guard_after_save.is_none(),
        "disconnect drops the stuck save-after action"
    );
    assert!(
        app.cur.pipc.guard_pending_action.is_none(),
        "disconnect drops the stuck queue-drain action"
    );
    assert!(
        app.cur.pipc.pending_state_queue.is_empty(),
        "stale state-request queue drained"
    );
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::Quit(QuitRequest::USER)),
        "quit intent survives the disconnect and is re-asked"
    );
    assert!(!app.shutdown.is_shutting_down(), "does not quit silently");

    // 聞き直しに答えれば、 以後ふたたびガードが開ける (= ロックされていない)。
    app.handle_event(AppEvent::DirtyGuardCancel);
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert_eq!(
        app.ui_ephemeral.dirty_guard,
        Some(DirtyGuardAction::CloseTabs(vec![key])),
        "dirty guard works again after a plugin host disconnect"
    );
}

/// Save As で別の path に保存したら、元のファイルの sidecar autosave も消す — そこに写っていた未保存の作業は
/// 新しいファイルに保存された。残すと元のファイルを開いたときに「元より新しい」として、新しいファイルの内容を
/// 復元候補に出してしまう。
#[test]
fn save_as_removes_the_previous_files_sidecar() {
    let dir = tempfile::tempdir().unwrap();
    let (a, b) = (dir.path().join("a").join("a.daw"), dir.path().join("b").join("b.daw"));
    std::fs::create_dir_all(a.parent().unwrap()).unwrap();

    let (mut app, _rx) = build_app();
    common::project::save(&a, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.file_path = Some(a.clone());
    app.cur.song_doc.normalize(|_| {});
    let sidecar_a = common::recovery::sidecar_for(&a);
    common::project::save(&sidecar_a, app.cur.song_doc.song()).expect("write sidecar autosave");

    let request = press_save_as(&mut app).unwrap();
    app.handle_event(AppEvent::SaveAsResolved { request, path: Some(b.clone()), overwrite_asked: false });
    assert!(b.exists(), "Save As が書いた: {}", app.ui_ephemeral.status_message);
    assert!(!sidecar_a.exists(), "元のファイルの sidecar が残った");
}

/// 保存先の選択が開いたまま (OS の portal だけが落ちると答えは永久に来ない) もう一度押すと、1 回目は知らせ、次は
/// 開き直せる。開き直す前の画面から後で届いた答えでは保存しない。実物の画面を開く押し直しだけは番号で代える。
#[test]
fn stuck_save_as_can_be_reopened_and_the_old_answer_is_not_saved() {
    let dir = tempfile::tempdir().unwrap();
    let (old, new) = (dir.path().join("old").join("old.daw"), dir.path().join("new").join("new.daw"));
    let (mut app, _rx) = build_app();
    let first = press_save_as(&mut app).unwrap();

    app.handle_event(AppEvent::SaveAs);
    assert_eq!(app.ui_ephemeral.status_message, STILL_OPEN);
    let second = press_save_as(&mut app).expect("知らせた次は開き直せる");

    app.handle_event(AppEvent::SaveAsResolved { request: first, path: Some(old.clone()), overwrite_asked: false });
    assert!(!old.parent().unwrap().exists(), "開き直す前の画面の答えで保存した");
    assert!(app.ui_ephemeral.status_message.contains("保存していません"));
    app.handle_event(AppEvent::SaveAsResolved { request: first, path: None, overwrite_asked: false });

    app.handle_event(AppEvent::SaveAsResolved { request: second, path: Some(new.clone()), overwrite_asked: false });
    assert_eq!(app.cur.song_doc.file_path.as_ref(), Some(&new), "{}", app.ui_ephemeral.status_message);
    assert!(new.exists());
}

/// 「保存して閉じる」の保存先を待つ間にタブを切り替えても、答えで保存して閉じるのは頼んだタブ。見ているタブは
/// 保存も閉じもしない。待っている間にまた閉じようとしたら、黙って無視せずに知らせる。
#[test]
fn save_as_answer_goes_to_the_tab_that_asked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a").join("a.daw");
    let (mut app, _rx) = build_app();
    let asked = app.pk();
    app.cur.song_doc.normalize(|_| {});
    let request = press_save_as(&mut app).unwrap();

    app.handle_event(AppEvent::Tab(TabEvent::Close(asked)));
    app.handle_event(AppEvent::DirtyGuardSave);
    let waiting = Some(GuardAfterSave { project: asked, action: DirtyGuardAction::CloseTabs(vec![asked]) });
    assert_eq!(app.ui_ephemeral.guard_after_save, waiting);
    assert_eq!(app.ui_ephemeral.status_message, STILL_OPEN);

    app.handle_event(AppEvent::New);
    let other = app.pk();
    assert_ne!(other, asked);
    app.cur.song_doc.normalize(|_| {});
    app.handle_event(AppEvent::SaveAsResolved { request, path: Some(path.clone()), overwrite_asked: false });

    assert!(path.exists(), "{}", app.ui_ephemeral.status_message);
    assert_eq!(app.tabs.order, vec![other], "保存したタブだけが閉じる");
    assert!(app.cur.song_doc.file_path.is_none() && app.cur.song_doc.is_dirty(), "見ているタブは触らない");
    assert!(app.ui_ephemeral.guard_after_save.is_none());
}

/// 保存先を待っている間に別のタブを閉じようとしたら、知らせた次はそのタブの確認へ進む。待っていた方は、選択の答えで
/// 保存だけして閉じない。
#[test]
fn closing_another_tab_cancels_only_the_pending_close() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a").join("a.daw");
    let (mut app, _rx) = build_app();
    let waiting = app.pk();
    app.cur.song_doc.normalize(|_| {});
    let request = press_save_as(&mut app).unwrap();
    app.ui_ephemeral.guard_after_save =
        Some(GuardAfterSave { project: waiting, action: DirtyGuardAction::CloseTabs(vec![waiting]) });
    app.handle_event(AppEvent::New);
    let other = app.pk();
    app.cur.song_doc.normalize(|_| {});

    app.handle_event(AppEvent::Tab(TabEvent::Close(other)));
    assert_eq!(app.ui_ephemeral.status_message, STILL_OPEN);
    assert!(app.ui_ephemeral.dirty_guard.is_none());
    app.handle_event(AppEvent::Tab(TabEvent::Close(other)));
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![other])));

    app.handle_event(AppEvent::SaveAsResolved { request, path: Some(path.clone()), overwrite_asked: false });
    assert!(path.exists(), "{}", app.ui_ephemeral.status_message);
    assert_eq!(app.tabs.order, vec![waiting, other], "どちらのタブも閉じない");
}

/// 保存先を選んでいる間に、そのタブへ別の曲を開いたら、後から届いた答えで開いた曲を保存しない。
#[test]
fn save_as_answer_is_dropped_when_the_tab_opened_another_project() {
    let dir = tempfile::tempdir().unwrap();
    let (opened, late) = (dir.path().join("opened.daw"), dir.path().join("late").join("late.daw"));
    let (mut app, _rx) = build_app();
    common::project::save(&opened, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.mark_saved();
    let (key, request) = (app.pk(), press_save_as(&mut app).unwrap());

    app.handle_event(AppEvent::OpenRecent(opened.clone()));
    assert_eq!(app.pk(), key, "まだ何もしていないタブは置き換わる");
    app.handle_event(AppEvent::SaveAsResolved { request, path: Some(late.clone()), overwrite_asked: false });
    assert!(!late.exists());
    assert_eq!(app.cur.song_doc.file_path.as_ref(), Some(&opened));
}

/// 実機検証で発覚: ダーティーな project を「保存せず閉じる」 で破棄して同じ file を
/// 開き直すと、 破棄したはずの未保存変更を写した autosave sidecar が残っていて
/// recovery modal (「オートセーブデータがあります」) が出てしまっていた。
/// discard 時にそのタブの autosave を消すことで、 矛盾した復元提示を防ぐ。
#[test]
fn discard_then_reopen_same_file_has_no_recovery_modal() {
    let dir = tempfile::tempdir().unwrap();
    let proj = dir.path().join("proj.daw");

    let (mut app, _rx) = build_app();
    // 実在する .daw を作る (Open でロードできるように)。
    common::project::save(&proj, app.cur.song_doc.song()).expect("write project file");
    app.cur.song_doc.file_path = Some(proj.clone());
    app.cur.song_doc.normalize(|_| {});
    // 未保存変更を写した sidecar autosave を用意 (.daw より後に書くので newer)。
    let sidecar = common::recovery::sidecar_for(&proj);
    common::project::save(&sidecar, app.cur.song_doc.song()).expect("write sidecar autosave");
    assert!(sidecar.exists(), "sidecar autosave staged");
    let key = app.pk();

    // タブを閉じる → ダーティーガード → 「保存せず閉じる」 → 同じ file を Open。
    app.handle_event(AppEvent::Tab(TabEvent::Close(key)));
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::CloseTabs(vec![key])));
    app.handle_event(AppEvent::DirtyGuardDiscard);
    app.handle_event(AppEvent::OpenRecent(proj.clone()));

    // 破棄した変更の sidecar は消え、 recovery modal も出ない。
    assert!(
        !sidecar.exists(),
        "discarded project's autosave sidecar is removed"
    );
    assert!(
        !app.ui_ephemeral.show_recovery_modal,
        "no recovery modal after discarding then reopening the same file"
    );
    assert!(
        app.ui_ephemeral.recovery_candidates.is_empty(),
        "no stale recovery candidate"
    );
    assert_eq!(
        app.cur.song_doc.file_path.as_ref(),
        Some(&proj),
        "the same project was reopened"
    );
    assert_eq!(app.tabs.len(), 1, "reopened into the pristine Untitled left by the close");
}

// ---------------------------------------------------------------------------
// 「保存した時点に戻す」 (`TabEvent::Revert`)。
// ---------------------------------------------------------------------------

/// 保存済み (bpm 100、synth 入り) の曲を開いたタブ。
fn open_saved(app: &mut AppData, path: &std::path::Path) {
    load_instrument(app);
    let mut song = app.cur.song_doc.song().clone();
    song.bpm = 100.0;
    common::project::save_project(path, &song, None).unwrap();
    app.handle_event(AppEvent::Tab(TabEvent::New));
    app.handle_event(AppEvent::Tab(TabEvent::Open(path.to_path_buf())));
    assert_eq!((app.cur.song_doc.song().bpm, app.cur.song_doc.is_dirty()), (100.0, false));
}

/// 確認してから、ファイルの中身を同じ並びの位置に開き直す。やめれば変更は残る。
#[test]
fn revert_asks_then_reopens_the_saved_file_in_place() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, mut plugin_rx) = build_app();
    open_saved(&mut app, &path);
    let (first, old) = (app.tabs.order[0], app.pk());
    app.handle_event(AppEvent::Tab(TabEvent::New));
    let last = app.pk();
    app.handle_event(AppEvent::Tab(TabEvent::Switch(old)));
    app.edit_song(|song| song.bpm = 90.0);

    app.handle_event(AppEvent::Tab(TabEvent::Revert));
    assert_eq!(app.ui_ephemeral.dirty_guard, Some(DirtyGuardAction::Revert));
    app.handle_event(AppEvent::DirtyGuardCancel);
    assert_eq!((app.pk(), app.cur.song_doc.song().bpm), (old, 90.0), "やめたら変更は残る");

    while plugin_rx.try_recv().is_ok() {}
    app.handle_event(AppEvent::Tab(TabEvent::Revert));
    app.handle_event(AppEvent::DirtyGuardDiscard);
    let new = app.pk();
    assert_eq!(app.tabs.order, [first, new, last], "同じ位置");
    assert_eq!(app.cur.song_doc.song().bpm, 100.0);
    assert_eq!(app.cur.song_doc.file_path.as_deref(), Some(path.as_path()));
    assert!(!app.cur.song_doc.is_dirty() && !app.cur.song_doc.can_undo());
    assert!(app.ui_ephemeral.dirty_guard.is_none());
    let sent: Vec<_> = std::iter::from_fn(|| plugin_rx.try_recv().ok()).collect();
    let unload = sent.iter().position(|c| matches!(c, PluginCommand::UnloadProject { project } if *project == old));
    let load = sent.iter().position(|c| matches!(c, PluginCommand::SetSlotPlugin { device, .. } if device.project == new));
    assert!(unload.is_some() && unload < load, "前の中身を降ろしてから載せ直す: {sent:?}");
}

/// 保存したファイルを読めなければ、変更は捨てない。一度も保存していない曲では何も聞かない。
#[test]
fn revert_keeps_the_edits_when_there_is_nothing_to_go_back_to() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("proj.daw");
    let (mut app, _rx) = build_app();
    app.handle_event(AppEvent::Tab(TabEvent::Revert));
    assert!(app.ui_ephemeral.dirty_guard.is_none(), "保存先が無い");

    open_saved(&mut app, &path);
    let (key, order) = (app.pk(), app.tabs.order.clone());
    app.edit_song(|song| song.bpm = 90.0);
    std::fs::write(&path, "broken").unwrap();
    app.handle_event(AppEvent::Tab(TabEvent::Revert));
    app.handle_event(AppEvent::DirtyGuardDiscard);
    assert_eq!((app.pk(), &app.tabs.order), (key, &order));
    assert_eq!(app.cur.song_doc.song().bpm, 90.0);
    assert!(app.cur.song_doc.is_dirty() && app.ui_ephemeral.status_message.contains("失敗"), "{}", app.ui_ephemeral.status_message);
}
