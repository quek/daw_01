//! 保存・終了・タブを閉じる操作が、plugin host の様子・いましていること・タブの並びの**どの組み合わせでも**守ること:
//! 1. ファイルの設定は新しい。古いなら、そのことが画面か次の起動に必ず出る。
//! 2. 曲は残る。
//! 3. 確認は、1 つのタブについて 1 度で済む。
//! 4. いつかは終わる (待ったままにならない)。
//!
//! 場合を 1 つずつ書くと、直すたびに隣の場合が漏れる。全部を掛けて回す。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use common::protocol::{PluginCommand, PluginEvent, ProjectKey, SlotState};
use daw_gui::app::{AppData, AppEvent, ExportStage};
use daw_gui::app_types::PendingStateRequest;
use daw_gui::event_device::DeviceEvent;
use daw_gui::event_tabs::TabEvent;
use daw_gui::handler::glue::PendingGlueBake;
use daw_gui::shutdown::QuitRequest;
use daw_gui::state::loudness::LoudnessPhase;
use daw_gui::state::ui_ephemeral::GuardAfterSave;
use tokio::sync::mpsc::UnboundedReceiver;

use super::support::{build_app, drain, select_track_single, send_plugin_loaded};

const BEFORE: [u8; 1] = [1];
/// 窓で変えた後の設定。
const NOW: [u8; 1] = [7];
const BPM: f32 = 133.0;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Act {
    Quit(Answer),
    Close(Answer),
    Save,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Answer {
    Save,
    Discard,
    Cancel,
}

/// その間に、このタブでしていること。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Doing {
    Nothing,
    Exporting,
    Analysing,
    Baking,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Host {
    Answers,
    Hangs,
    /// 操作の前から、呼び出しから戻らないと分かっている。
    KnownToHang,
    /// 設定を途中まで返して、残りを答えない。
    HangsHalfway,
    /// この plugin だけが `process()` から戻らず、答えられない。
    OneIsStuck,
    /// 操作の前に落ちている。
    Gone,
    /// 最初の返事を待っている間に落ちる。
    DiesAsked,
    /// 保存のための返事を待っている間に落ちる。
    DiesSaving,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Edit {
    SongAndReported,
    SongAndUnreported,
    /// 曲は変えず、変更を報告しない plugin の窓だけを触った。
    OnlyUnreported,
}

/// もう 1 つの、変更のあるタブ。
#[derive(Debug, Clone, Copy, PartialEq)]
enum Other {
    None,
    Left,
    Right,
}

#[derive(Debug, Clone, Copy)]
struct Case {
    act: Act,
    doing: Doing,
    host: Host,
    has_file: bool,
    edit: Edit,
    other: Other,
    /// 操作の前に、自動保存が設定を頼んでいる。
    autosaving: bool,
}

struct World {
    app: AppData,
    rx: UnboundedReceiver<PluginCommand>,
    devices: HashMap<ProjectKey, u64>,
    /// 確認が出たタブ (出た順)。
    asked: Vec<ProjectKey>,
    main: ProjectKey,
    path: PathBuf,
}

fn settings_in(path: &Path) -> Option<(f32, Option<Vec<u8>>)> {
    let song = common::project::load_project(path).ok()?.song;
    let state = song.tracks[0].plugins().next().and_then(|p| p.state.as_ref().map(|s| s.to_vec()));
    Some((song.bpm, state))
}

impl World {
    /// 読み込み済みの plugin (設定は [`BEFORE`]) と、変更のあるタブを、アクティブなタブに作る。
    fn fill_tab(&mut self, path: Option<&Path>, edit: Edit) -> ProjectKey {
        let (key, device) = self.load_synth(path);
        self.answer(&BEFORE, 0);
        if edit != Edit::OnlyUnreported {
            self.app.edit_song(|song| song.bpm = BPM);
        }
        if edit == Edit::SongAndReported {
            self.app.handle_event(AppEvent::Plugin(PluginEvent::PluginStateChanged { device: self.app.dev(device) }));
        }
        key
    }

    /// アクティブなタブに plugin を載せ、`path` に保存を頼む (まだ何も答えていない)。
    fn load_synth(&mut self, path: Option<&Path>) -> (ProjectKey, u64) {
        let track_id = self.app.cur.song_doc.song().tracks[0].id;
        select_track_single(&mut self.app, 0);
        self.app.handle_event(AppEvent::OpenPluginPicker { chain: None });
        self.app.handle_event(AppEvent::SelectPluginFromDb { id: "test.synth".into(), keep_open: false, open_gui: true });
        send_plugin_loaded(&mut self.app, track_id, 0, "test.synth", None);
        let key = self.app.pk();
        let device = self.app.cur.song_doc.song().tracks[0].plugins().next().expect("synth").id;
        self.devices.insert(key, device);
        if let Some(path) = path {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            self.app.cur.song_doc.file_path = Some(path.to_path_buf());
            self.app.handle_event(AppEvent::Save);
        }
        (key, device)
    }

    fn new(dir: &Path, case: Case) -> Self {
        let (mut app, _audio, rx, _d) = build_app();
        app.ui_prefs.app_dirs = Some(common::app_dirs::AppDirs::under(dir.join("data")));
        let path = dir.join("proj").join("proj.daw");
        let main = app.pk();
        let mut w = Self { app, rx, devices: HashMap::new(), asked: Vec::new(), main, path };
        let other = dir.join("other").join("other.daw");
        if case.other == Other::Left {
            w.fill_tab(Some(&other), Edit::SongAndReported);
            w.app.handle_event(AppEvent::Tab(TabEvent::New));
        }
        let path = w.path.clone();
        w.main = w.fill_tab(case.has_file.then_some(path.as_path()), case.edit);
        if case.other == Other::Right {
            w.app.handle_event(AppEvent::Tab(TabEvent::New));
            w.fill_tab(Some(&other), Edit::SongAndReported);
            w.app.handle_event(AppEvent::Tab(TabEvent::Switch(w.main)));
        }
        w.set_doing(case.doing);
        if case.autosaving {
            w.app.for_each_tab(|app| {
                app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
                app.maybe_autosave();
            });
        }
        if case.host == Host::KnownToHang {
            w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostStuck { device: None }));
        }
        if case.host == Host::Gone {
            w.kill_host();
            w.set_doing(case.doing);
        }
        w
    }

    fn set_doing(&mut self, doing: Doing) {
        self.app.with_project(self.main, |app| {
            app.cur.transport.export_stage = (doing == Doing::Exporting).then_some(ExportStage::AudioRender { done: 0, total: 0 });
            app.cur.loudness.phase = if doing == Doing::Analysing { LoudnessPhase::Running } else { LoudnessPhase::Idle };
            let sel = common::model::TimeSelection { start_beat: 0.0, end_beat: 1.0, lanes: Vec::new() };
            app.cur.pipc.pending_glue_bake =
                (doing == Doing::Baking).then(|| PendingGlueBake { sel, jobs: Vec::new(), current: 0, label: "" });
        });
    }

    fn kill_host(&mut self) {
        self.app.handle_event(AppEvent::Plugin(PluginEvent::ChildDisconnected));
    }

    fn answer(&mut self, data: &[u8], editor_touch: u64) {
        self.reply(Host::Answers, data, editor_touch);
    }

    /// 出ている `RequestAllStates` に、`host` の様子で答える。
    fn reply(&mut self, host: Host, data: &[u8], editor_touch: u64) {
        // 答えると、次の要求が出ることがある。
        let mut answered = 0;
        while let Ok(msg) = self.rx.try_recv() {
            answered += 1;
            assert!(answered < 1000, "返事を受け取れない間に、頼み続けている");
            let PluginCommand::RequestAllStates { project, request } = msg else { continue };
            let unanswered = host == Host::OneIsStuck;
            let entry = SlotState {
                sound: 0,
                device_id: self.devices[&project],
                data: (!unanswered).then(|| data.to_vec()),
                controller_state: None,
                param_keys: vec![],
                ara_archive: None,
                error: unanswered.then(|| "応答していません".into()),
                unanswered,
                editor_touch,
                window_edits: Default::default(),
            };
            let entries = vec![entry];
            self.app.handle_event(AppEvent::Plugin(match host {
                Host::HangsHalfway => PluginEvent::PluginStatesSoFar { project, request, entries },
                _ => PluginEvent::AllPluginStates { project, request, entries },
            }));
        }
    }

    fn waits(&mut self, for_save: bool) -> bool {
        let key = self.main;
        let wanted = |r: &PendingStateRequest| !for_save || matches!(r, PendingStateRequest::Save { .. });
        self.app.with_project(key, |app| app.cur.pipc.pending_state_queue.iter().any(wanted)) == Some(true)
    }

    /// 確認に答える。保存先を選ぶ画面は、開いた後の形だけを作る (本物は開かない)。
    fn answer_modal(&mut self, answer: Answer) {
        self.asked.push(self.app.pk());
        match answer {
            Answer::Discard => self.app.handle_event(AppEvent::DirtyGuardDiscard),
            Answer::Cancel => self.app.handle_event(AppEvent::DirtyGuardCancel),
            Answer::Save if self.app.cur.song_doc.file_path.is_some() => self.app.handle_event(AppEvent::DirtyGuardSave),
            Answer::Save => {
                let action = self.app.ui_ephemeral.dirty_guard.take().expect("asked");
                let project = self.app.pk();
                let ui = &mut self.app.ui_ephemeral;
                let request = ui.save_as_dialog.press(project, &mut ui.status_message).expect("dialog");
                ui.guard_after_save = Some(GuardAfterSave { project, action });
                std::fs::create_dir_all(self.path.parent().unwrap()).unwrap();
                let path = Some(self.path.clone());
                self.app.handle_event(AppEvent::SaveAsResolved { request, path, overwrite_asked: false });
            }
        }
    }

    /// 落ち着くまで進める。していることは、しばらく続いてから終わる。
    fn run(&mut self, case: Case) {
        let answer = match case.act {
            Act::Quit(answer) | Act::Close(answer) => answer,
            Act::Save => Answer::Save,
        };
        let hangs = matches!(case.host, Host::Hangs | Host::KnownToHang | Host::HangsHalfway);
        let far = Instant::now() + Duration::from_secs(120);
        for round in 0..16 {
            if self.app.shutdown.is_shutting_down() || (self.app.tab(self.main).is_none() && !matches!(case.act, Act::Quit(_))) {
                return;
            }
            if self.app.ui_ephemeral.dirty_guard.is_some() {
                self.answer_modal(answer);
            }
            let gone = self.app.ipc.plugin_tx.is_none();
            let dies = match case.host {
                Host::DiesAsked => self.waits(false),
                Host::DiesSaving => self.waits(true),
                _ => false,
            };
            if dies && !gone {
                self.kill_host();
            } else if !matches!(case.host, Host::Hangs | Host::KnownToHang) && !gone {
                self.reply(case.host, &NOW, 1);
            }
            if round == 5 {
                self.set_doing(Doing::Nothing);
            }
            // 何でもない event (Tick の代わり)。
            self.app.handle_event(AppEvent::AssetDecodeTick { project: self.main });
            if hangs {
                if case.host == Host::HangsHalfway && self.app.ipc.plugin_tx.is_some() {
                    // 時間切れの前に、途中までは答えている。
                    self.reply(case.host, &NOW, 1);
                }
                for key in self.app.tabs.order.clone().into_iter().rev() {
                    self.app.with_project(key, |app| app.poll_state_roundtrip_watchdog(far));
                }
            }
        }
    }
}

/// 守れていないことを返す。
fn broken(case: Case) -> Vec<String> {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), case);
    let mut out = Vec::new();
    match case.act {
        Act::Quit(_) => w.app.handle_event(AppEvent::Quit(QuitRequest::USER)),
        Act::Close(_) => w.app.handle_event(AppEvent::Tab(TabEvent::Close(w.main))),
        Act::Save if case.has_file => w.app.handle_event(AppEvent::Save),
        Act::Save => return out,
    }
    w.run(case);
    let mut times = HashMap::new();
    w.asked.iter().for_each(|key| *times.entry(*key).or_insert(0) += 1);
    if times.values().any(|n| *n > 1) {
        out.push(format!("同じタブについて {times:?} 回聞いた"));
    }
    if w.app.ui_ephemeral.dirty_guard.is_some() {
        out.push("聞いたまま".into());
    }
    let screen = w.app.ui_ephemeral.status_message.clone();
    let quits = w.app.shutdown.is_shutting_down();
    let edited_song = case.edit != Edit::OnlyUnreported;
    let file = settings_in(&w.path);
    let told = |text: &str| text.contains("最後に受け取った設定で保存") && text.contains("Test Synth");

    // 曲。保存しないと答えたときと、聞くまでもなく閉じたときのほかは、開いているか、書いてあるか、次の起動で開く。
    let discarded = matches!(case.act, Act::Quit(Answer::Discard) | Act::Close(Answer::Discard));
    let open = !quits && w.app.with_project(w.main, |app| !edited_song || app.cur.song_doc.song().bpm == BPM) == Some(true);
    w.app.poll_shutdown();
    let mut next_screen = String::new();
    let mut held = None;
    if quits {
        let (mut next, _audio, _rx, _d) = build_app();
        next.ui_prefs.app_dirs = w.app.ui_prefs.app_dirs.clone();
        next.ui_ephemeral.recovery_candidates =
            common::recovery::scan_recovery_files(&next.ui_prefs.app_dirs.as_ref().unwrap().recovery_dir());
        next.reopen_held_over_docs();
        next_screen = next.ui_ephemeral.status_message.clone();
        if next.cur.song_doc.song().all_plugins().next().is_some() && next.cur.song_doc.file_path.is_none() {
            let state = next.cur.song_doc.song().tracks[0].plugins().next().and_then(|p| p.state.as_ref().map(|s| s.to_vec()));
            held = Some((next.cur.song_doc.song().bpm, state));
        }
    }
    let bpm = if edited_song { BPM } else { 120.0 };
    let kept = file.iter().chain(&held).any(|(b, _)| *b == bpm);
    if !open && !kept && !discarded {
        out.push("曲を失った".into());
    }
    match case.act {
        Act::Quit(Answer::Cancel) if quits && !w.asked.is_empty() => out.push("取りやめたのに終わった".into()),
        Act::Quit(Answer::Save | Answer::Discard) if !quits => out.push(format!("終わらない: {screen}")),
        // 書き出し / 解析中のタブは閉じられない。
        Act::Close(Answer::Discard) if w.app.tab(w.main).is_some() && matches!(case.doing, Doing::Nothing | Doing::Baking) => out.push(format!("閉じない: {screen}")),
        _ => {}
    }

    // 設定。host が前から居なければ、曲を変えていないタブは比べる相手が無く、そのまま終わる (落ちたときに知らせてある)。
    let unknowable = case.host == Host::Gone && !edited_song;
    let asked = w.asked.contains(&w.main);
    let wrote = match case.act {
        Act::Save | Act::Quit(Answer::Save) => true,
        Act::Close(Answer::Save) => asked,
        _ => held.is_some(),
    };
    if w.app.tab(w.main).is_none() && !asked && !unknowable {
        out.push("変わったことを見つけずに閉じた".into());
    }
    if wrote && !discarded && !unknowable {
        let state = held.as_ref().or(file.as_ref()).and_then(|(_, s)| s.clone());
        let new = state.as_deref() == Some(&NOW[..]);
        let seen = if quits { &next_screen } else { &screen };
        if !new && !told(seen) {
            out.push(format!("設定が古い ({state:?}) のに知らせない: {seen:?}"));
        }
        if case.host == Host::Answers && told(seen) {
            out.push(format!("host は答えるのに、古いと言う: {seen:?}"));
        }
        if matches!(case.host, Host::Answers | Host::HangsHalfway) && !new {
            out.push("答えた設定を書いていない".into());
        }
        if !new && !quits && w.app.with_project(w.main, |app| app.cur.song_doc.is_dirty()) == Some(false) {
            out.push("設定が古いのに保存済みに見える".into());
        }
    }
    if screen.contains("操作を中止しました") {
        out.push(format!("何も中止していないのに、中止したと言う: {screen}"));
    }
    let rendering = matches!(case.doing, Doing::Exporting | Doing::Analysing);
    let unasked = case.has_file && !edited_song && rendering && !case.autosaving && matches!(case.host, Host::Answers | Host::Hangs | Host::KnownToHang | Host::HangsHalfway | Host::OneIsStuck);
    if case.act == Act::Quit(Answer::Cancel) && unasked && w.app.with_project(w.main, |app| app.cur.song_doc.is_dirty()) == Some(true) {
        out.push("取りやめたのに、未保存の印が残った".into());
    }
    let gone = matches!(case.host, Host::Gone | Host::DiesAsked | Host::DiesSaving);
    if case.act == Act::Close(Answer::Save) && gone && !rendering && case.doing == Doing::Nothing && w.app.tab(w.main).is_some() {
        out.push(format!("host が居ないので、保存しても閉じられない: {screen}"));
    }
    if screen.contains("持ち越せません") && case.has_file && case.other == Other::None {
        out.push(format!("保存済みの曲に、持ち越しの話をした: {screen}"));
    }
    out
}

#[test]
fn 設定を受け取れなくても_曲を失わず_古いことは必ず知らせ_1_度聞けば済む() {
    use Answer::*;
    let mut cases = Vec::new();
    for act in [Act::Quit(Save), Act::Quit(Discard), Act::Quit(Cancel), Act::Close(Save), Act::Close(Discard), Act::Close(Cancel), Act::Save] {
        for doing in [Doing::Nothing, Doing::Exporting, Doing::Analysing, Doing::Baking] {
            for host in [Host::Answers, Host::Hangs, Host::KnownToHang, Host::HangsHalfway, Host::OneIsStuck, Host::Gone, Host::DiesAsked, Host::DiesSaving] {
                for has_file in [true, false] {
                    for edit in [Edit::SongAndReported, Edit::SongAndUnreported, Edit::OnlyUnreported] {
                        for other in [Other::None, Other::Left, Other::Right] {
                            for autosaving in [false, true] {
                                cases.push(Case { act, doing, host, has_file, edit, other, autosaving });
                            }
                        }
                    }
                }
            }
        }
    }
    // ファイルを読み書きするので、並べて回す。
    let per_thread = cases.len().div_ceil(8);
    let failures: Vec<String> = std::thread::scope(|scope| {
        let check = |cases: &[Case]| {
            let broken = cases.iter().map(|case| (case, broken(*case))).filter(|(_, broken)| !broken.is_empty());
            broken.map(|(case, broken)| format!("{case:?}: {}", broken.join(" / "))).collect::<Vec<_>>()
        };
        let running: Vec<_> = cases.chunks(per_thread).map(|cases| scope.spawn(move || check(cases))).collect();
        running.into_iter().flat_map(|t| t.join().expect("no panic")).collect()
    });
    let shown = failures.iter().take(40).cloned().collect::<Vec<_>>().join("\n");
    assert!(failures.is_empty(), "{} / {} 通りで守れていない\n{shown}", failures.len(), cases.len());
}

fn plain(act: Act, host: Host) -> Case {
    Case { act, doing: Doing::Nothing, host, has_file: true, edit: Edit::SongAndReported, other: Other::None, autosaving: false }
}

fn requests(w: &mut World) -> usize {
    drain(&mut w.rx).iter().filter(|m| matches!(m, PluginCommand::RequestAllStates { .. })).count()
}

fn give_up(w: &mut World) {
    w.app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(120));
}

/// 書き出し / 解析の間は、返事を捨てるので頼まない。終わってから頼み、待つ長さもそこから数える。間に捨てた返事は「答えない」に
/// 数えず、頼み直す。
#[test]
fn 書き出しの間は設定を頼まず_捨てた返事は頼み直す() {
    let dir = tempfile::tempdir().unwrap();
    for doing in [Doing::Exporting, Doing::Analysing] {
        let mut w = World::new(dir.path(), plain(Act::Save, Host::Answers));
        w.set_doing(doing);
        w.app.handle_event(AppEvent::Save);
        give_up(&mut w);
        assert_eq!(requests(&mut w), 0, "{doing:?}: 頼まない");
        w.set_doing(Doing::Nothing);
        w.app.handle_event(AppEvent::AssetDecodeTick { project: w.main });
        w.app.poll_state_roundtrip_watchdog(Instant::now() + Duration::from_secs(20));
        assert!(w.waits(true), "{doing:?}: 頼んでから 30 秒は待つ");
        w.set_doing(doing);
        w.answer(&NOW, 1);
        w.set_doing(Doing::Nothing);
        give_up(&mut w);
        assert!(w.waits(true), "{doing:?}: 返事を捨てたのはこちら");
        w.app.handle_event(AppEvent::AssetDecodeTick { project: w.main });
        w.answer(&NOW, 1);
        assert_eq!(settings_in(&w.path), Some((BPM, Some(NOW.to_vec()))), "{doing:?}");
        assert!(!w.app.cur.song_doc.is_dirty(), "{doing:?}");
    }
}

/// 「保存して終了」「保存して閉じる」の返事を待つ間に ✕ を押しても、もう聞かず、待つ長さも延びず、そのまま終わる。
#[test]
fn 保存を待つ間に終了を押しても_聞き直さずに終わる() {
    for (event, again) in [(Act::Quit(Answer::Save), 2), (Act::Close(Answer::Save), 1)] {
        let dir = tempfile::tempdir().unwrap();
        let mut w = World::new(dir.path(), plain(event, Host::Hangs));
        w.app.handle_event(if event == Act::Quit(Answer::Save) {
            AppEvent::Quit(QuitRequest::USER)
        } else {
            AppEvent::Tab(TabEvent::Close(w.main))
        });
        w.answer_modal(Answer::Save);
        assert_eq!(requests(&mut w), 1);
        for _ in 0..again {
            w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        }
        assert_eq!(requests(&mut w), 0, "頼み直さない");
        assert!(w.app.ui_ephemeral.dirty_guard.is_none(), "聞き直さない");
        give_up(&mut w);
        assert!(w.app.shutdown.is_shutting_down(), "{event:?}: {}", w.app.ui_ephemeral.status_message);
        assert_eq!(settings_in(&w.path).unwrap().0, BPM);
    }
}

/// `process()` から戻らない plugin の返事を待つ間に曲を変えても、その変更まで書いてから終わる。
#[test]
fn 答えない物があっても_待つ間に変えた曲を書いてから終わる() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), plain(Act::Quit(Answer::Save), Host::OneIsStuck));
    w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    w.answer_modal(Answer::Save);
    w.app.edit_song(|song| song.bpm = 99.0);
    w.reply(Host::OneIsStuck, &NOW, 1);
    assert!(w.app.shutdown.is_shutting_down(), "{}", w.app.ui_ephemeral.status_message);
    assert_eq!(settings_in(&w.path), Some((99.0, Some(BEFORE.to_vec()))));
}

/// 2 つ目の plugin (`test.fx`) を載せる。
fn load_fx(w: &mut World) -> u64 {
    let track = w.app.cur.song_doc.song().tracks[0].id;
    w.app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    w.app.handle_event(AppEvent::SelectPluginFromDb { id: "test.fx".into(), keep_open: false, open_gui: false });
    send_plugin_loaded(&mut w.app, track, 1, "test.fx", None);
    let fx = w.app.cur.song_doc.song().tracks[0].plugins().nth(1).expect("fx").id;
    reply_both(w, fx, |_| {});
    fx
}

fn asked_states(w: &mut World) -> Option<(ProjectKey, u64)> {
    drain(&mut w.rx).into_iter().find_map(|m| if let PluginCommand::RequestAllStates { project, request } = m { Some((project, request)) } else { None })
}

fn state(device_id: u64, data: Option<&[u8]>) -> SlotState {
    SlotState {
        sound: 0,
        device_id,
        data: data.map(<[u8]>::to_vec),
        controller_state: None,
        param_keys: vec![],
        ara_archive: None,
        error: data.is_none().then(|| "取れません".into()),
        unanswered: false,
        editor_touch: 1,
        window_edits: Default::default(),
    }
}

/// 出ている要求に、2 つとも答える。`fx_answer` で 2 つ目の答えを変える。
fn reply_both(w: &mut World, fx: u64, fx_answer: impl Fn(&mut Vec<SlotState>)) {
    while let Some((project, request)) = asked_states(w) {
        let mut entries = vec![state(w.devices[&project], Some(&NOW)), state(fx, Some(&NOW))];
        fx_answer(&mut entries);
        w.app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries }));
    }
}

fn changed(w: &mut World, device_id: u64) {
    let device = common::protocol::DeviceAddr::new(w.main, device_id);
    w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginStateChanged { device }));
}

/// 固まった物があっても、答えた物の設定を取れていなければ、「保存して終了」は終わらずに知らせる (待てば取れる)。
#[test]
fn 答えた物の設定が取れなければ_固まった物があっても終わらない() {
    for fx_fails in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut w = World::new(dir.path(), plain(Act::Quit(Answer::Save), Host::Answers));
        let fx = load_fx(&mut w);
        changed(&mut w, fx);
        w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        w.answer_modal(Answer::Save);
        reply_both(&mut w, fx, |entries| {
            entries[0] = SlotState { unanswered: true, ..state(entries[0].device_id, None) };
            if fx_fails {
                entries[1] = state(fx, None);
            }
        });
        assert_eq!(w.app.shutdown.is_shutting_down(), !fx_fails, "{}", w.app.ui_ephemeral.status_message);
        assert!(!fx_fails || w.app.cur.song_doc.is_dirty());
    }
}

/// 「保存して終了」で古い設定のまま保存したタブも、ほかのタブの確認の間に窓で変えたら、もう一度聞く。host が落ちただけなら聞かない
/// (古いままなのは、もう知らせることになっている)。
#[test]
fn 古い設定で保存したタブを_その後に変えたら聞き直す() {
    for (changes, dies) in [(false, false), (true, false), (false, true)] {
        let dir = tempfile::tempdir().unwrap();
        let mut w = World::new(dir.path(), Case { other: Other::Right, ..plain(Act::Quit(Answer::Save), Host::OneIsStuck) });
        w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        for _ in 0..4 {
            if w.app.ui_ephemeral.dirty_guard.is_some() && w.app.pk() == w.main {
                w.answer_modal(Answer::Save);
            }
            w.reply(Host::OneIsStuck, &NOW, 1);
        }
        assert!(w.app.ui_ephemeral.dirty_guard.is_some() && w.app.pk() != w.main, "もう 1 つのタブを聞いている");
        assert_eq!(w.asked, [w.main]);
        if changes {
            let device = w.devices[&w.main];
            changed(&mut w, device);
        }
        if dies {
            w.kill_host();
        }
        w.answer_modal(Answer::Discard);
        assert_eq!(w.app.shutdown.is_shutting_down(), !changes);
        assert_eq!(w.app.ui_ephemeral.dirty_guard.is_some() && w.app.pk() == w.main, changes, "{}", w.app.ui_ephemeral.status_message);
    }
}

/// 保存の途中か、諦めて保存した後に host が居なくなっても、もう答えていた物の変更はファイルに入っている。失ったと言わず、未保存にも
/// 残さない。諦めた後に host がまた動いたら、その後の変更は受け取っていない。
#[test]
fn 途中まで答えて落ちたら_答えた物は失ったと言わない() {
    for (gives_up, back) in [(false, false), (true, false), (true, true)] {
        途中まで答えて落ちる(gives_up, back);
    }
}

fn 途中まで答えて落ちる(gives_up: bool, back: bool) {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), plain(Act::Save, Host::Answers));
    let fx = load_fx(&mut w);
    let synth = w.devices[&w.main];
    w.app.handle_event(AppEvent::Device(DeviceEvent::ToggleSlotGui { device_id: fx }));
    changed(&mut w, synth);
    changed(&mut w, fx);
    w.app.handle_event(AppEvent::Save);
    let (project, request) = asked_states(&mut w).expect("頼んでいる");
    w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginStatesSoFar { project, request, entries: vec![state(fx, Some(&NOW))] }));
    if gives_up {
        give_up(&mut w);
    }
    if back {
        w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostBack));
    }
    w.kill_host();
    let status = &w.app.ui_ephemeral.status_message;
    assert!(status.contains("Test Synth") && status.contains("Test FX") == back, "{status}");
    let edits = &w.app.cur.song_doc.plugin_edits;
    assert!(edits.is_unsaved(synth) && edits.is_unsaved(fx) == back);
}

/// 固まった物の答えを待つ間は、その名前と残りの秒数を出す。戻れば普段の文に戻る。画面は、秒が変わったときだけ描き直す。
#[test]
fn 固まった物を待つ間は_名前と残りの秒数を出す() {
    const WAITS: &str = " (Test Synth の答えを待っています。あと ";
    let shown = |w: &World, act| match act {
        Act::Save => w.app.saving_note().unwrap_or_default(),
        _ => w.app.ui_ephemeral.status_message.clone(),
    };
    for (act, note) in [(Act::Save, "保存中…"), (Act::Quit(Answer::Save), "プラグインに未保存の変更が無いか確認しています…")] {
        let dir = tempfile::tempdir().unwrap();
        let mut w = World::new(dir.path(), Case { edit: Edit::OnlyUnreported, ..plain(act, Host::Hangs) });
        let device = Some(common::protocol::DeviceAddr::new(w.main, w.devices[&w.main]));
        let tick = AppEvent::Tick { project: w.main, samples: 0, beat: 0.0, preroll: 0, playing: false, recording_live: false };
        w.app.handle_event(if act == Act::Save { AppEvent::Save } else { AppEvent::Quit(QuitRequest::USER) });
        w.app.handle_event(tick.clone());
        assert_eq!(shown(&w, act), note, "名指しの前");
        w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostStuck { device }));
        w.app.handle_event(tick.clone());
        let first = shown(&w, act);
        assert!(first.starts_with(&format!("{note}{WAITS}")) && first.ends_with(" 秒)"), "{first}");

        let mut redrawn = 0;
        let until = Instant::now() + Duration::from_millis(1500);
        while Instant::now() < until {
            let before = w.app.tick_visual_fingerprint();
            w.app.handle_event(tick.clone());
            redrawn += u32::from(w.app.tick_visual_fingerprint() != before);
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!((1..=2).contains(&redrawn), "{redrawn} 回");
        assert!(shown(&w, act).starts_with(&format!("{note}{WAITS}")) && shown(&w, act) != first);

        w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostBack));
        assert_eq!(shown(&w, act), note, "戻った");
        w.app.handle_event(AppEvent::Plugin(PluginEvent::PluginHostStuck { device }));
        give_up(&mut w);
        assert!(!shown(&w, act).contains("待っています"), "{}", shown(&w, act));
    }
}

fn error_answer(w: &mut World, editor_touch: u64) {
    for msg in drain(&mut w.rx) {
        let PluginCommand::RequestAllStates { project, request } = msg else { continue };
        let entry = SlotState {
            sound: 0,
            device_id: w.devices[&project],
            data: None,
            controller_state: None,
            param_keys: vec![],
            ara_archive: None,
            error: Some("broken".into()),
            unanswered: false,
            editor_touch,
            window_edits: Default::default(),
        };
        w.app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project, request, entries: vec![entry] }));
    }
}

/// 「保存せず終了」と答えた後で取りやめたら、そのタブは未保存のままで、控えも残る。最後まで答えれば、控えは消える。
#[test]
fn 保存せず終了と答えても_取りやめれば元のまま() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), Case { other: Other::Right, ..plain(Act::Quit(Answer::Discard), Host::Answers) });
    w.app.handle_event(AppEvent::Save);
    w.answer(&BEFORE, 1);
    w.app.edit_song(|song| song.bpm = 99.0);
    w.app.cur.song_doc.last_autosave = Instant::now().checked_sub(Duration::from_secs(61)).expect("uptime > 61s");
    w.app.maybe_autosave();
    let sidecar = common::recovery::sidecar_for(&w.path);
    let written = Instant::now() + Duration::from_secs(10);
    while !sidecar.exists() && Instant::now() < written {
        std::thread::sleep(Duration::from_millis(5));
    }
    for last in [Answer::Cancel, Answer::Discard] {
        w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        assert_eq!(w.app.pk(), w.main);
        w.answer_modal(Answer::Discard);
        assert!(w.app.pk() != w.main && w.app.ui_ephemeral.dirty_guard.is_some(), "次のタブを聞く");
        w.answer_modal(last);
        if last == Answer::Cancel {
            assert_eq!(w.app.with_project(w.main, |app| app.cur.song_doc.is_dirty()), Some(true));
            assert!(sidecar.exists(), "控えも残る");
        }
    }
    assert!(w.app.shutdown.is_shutting_down() && !sidecar.exists());
}

/// 古い設定で保存した知らせの後ろに並べた「確認しています」は、次のタブの確認が済んだら消える。
#[test]
fn 確認が済んだら_確認中の知らせだけが消える() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), Case { other: Other::Right, ..plain(Act::Quit(Answer::Save), Host::Hangs) });
    let other = w.app.tabs.order.iter().copied().find(|key| *key != w.main).unwrap();
    w.app.with_project(other, |app| app.handle_event(AppEvent::Save));
    w.answer(&BEFORE, 0);
    assert_eq!(w.app.with_project(other, |app| app.cur.song_doc.is_dirty()), Some(false));
    w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    w.answer_modal(Answer::Save);
    give_up(&mut w);
    let told = w.app.ui_ephemeral.status_message.clone();
    assert!(told.contains("確認しています"), "前提: {told}");
    w.answer(&NOW, 1);
    let told = &w.app.ui_ephemeral.status_message;
    assert!(!told.is_empty() && !told.contains("確認しています") && !told.ends_with(" — "), "{told}");
}

/// 答えない host を諦めたとき、保存が 2 つ待っていても、どちらもそのタブの曲を書く。
#[test]
fn 諦めた保存は_終了がタブを切り替えても_ほかのタブを書かない() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), Case { other: Other::Right, ..plain(Act::Quit(Answer::Save), Host::Hangs) });
    w.app.edit_song(|song| song.bpm = 99.0);
    let ui = &mut w.app.ui_ephemeral;
    let request = ui.save_as_dialog.press(w.main, &mut ui.status_message).expect("dialog");
    w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    w.answer_modal(Answer::Save);
    let second = dir.path().join("proj").join("second.daw");
    w.app.handle_event(AppEvent::SaveAsResolved { request, path: Some(second.clone()), overwrite_asked: false });
    give_up(&mut w);
    assert_eq!(settings_in(&w.path).unwrap().0, 99.0);
    assert_eq!(settings_in(&second).unwrap().0, 99.0);
    let other = w.app.tabs.order.iter().copied().find(|key| *key != w.main).unwrap();
    let path = w.app.with_project(other, |app| app.cur.song_doc.file_path.clone()).flatten();
    assert_eq!(path, Some(dir.path().join("other").join("other.daw")));
}

/// 答えない plugin の基準を取り寄せている間でも、「保存せず閉じる」は 1 度で閉じる。
#[test]
fn 基準を取れない_plugin_があっても_保存せず閉じられる() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), plain(Act::Close(Answer::Discard), Host::Hangs));
    let track = w.app.cur.song_doc.song().tracks[0].id;
    let device = w.devices[&w.main];
    // 載せ直した。基準は、まだ取れていない。
    w.app.restore_tabs_after_respawn(common::protocol::ChildKind::PluginHost);
    send_plugin_loaded(&mut w.app, track, 0, "test.synth", None);
    assert_eq!(w.app.cur.song_doc.song().tracks[0].plugins().next().unwrap().id, device);
    w.app.handle_event(AppEvent::Tab(TabEvent::Close(w.main)));
    give_up(&mut w);
    w.app.handle_event(AppEvent::AssetDecodeTick { project: w.main });
    w.answer_modal(Answer::Discard);
    assert!(w.app.tab(w.main).is_none(), "{}", w.app.ui_ephemeral.status_message);
}

/// host が落ちて失った変更は、起こし直した後の保存が新しい設定を受け取っても、知らせる (画面か、終了なら次の起動で)。1 度知らせたら済む。
#[test]
fn 落ちて失った変更は_起こし直した後の保存で知らせる() {
    const LOST: &str = "Test Synth: プラグインが落ちる直前の変更は、保存に入っていないかもしれません";
    for quits in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let mut w = World::new(dir.path(), plain(Act::Save, Host::Answers));
        w.kill_host();
        assert!(w.app.ui_ephemeral.status_message.contains("失われたかもしれません"), "{}", w.app.ui_ephemeral.status_message);
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        (w.app.ipc.plugin_tx, w.rx) = (Some(tx), rx);
        w.app.restore_tabs_after_respawn(common::protocol::ChildKind::PluginHost);
        let track = w.app.cur.song_doc.song().tracks[0].id;
        send_plugin_loaded(&mut w.app, track, 0, "test.synth", None);
        w.answer(&BEFORE, 0);
        assert!(w.app.cur.song_doc.is_dirty());
        if quits {
            w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
            w.answer_modal(Answer::Save);
            w.answer(&BEFORE, 0);
            assert!(w.app.shutdown.is_shutting_down());
            let recovery = w.app.ui_prefs.app_dirs.as_ref().unwrap().recovery_dir();
            let notes = common::recovery::take_quit_notes(&recovery);
            assert!(notes.len() == 1 && notes[0].contains("落ちる直前の変更"), "{notes:?}");
            continue;
        }
        w.app.handle_event(AppEvent::Save);
        w.answer(&BEFORE, 0);
        assert_eq!(w.app.ui_ephemeral.status_message, LOST);
        assert!(!w.app.cur.song_doc.is_dirty());
        w.app.ui_ephemeral.status_message.clear();
        w.app.handle_event(AppEvent::Save);
        w.answer(&BEFORE, 0);
        assert_eq!(w.app.ui_ephemeral.status_message, "");
    }
}

/// 読み込みの時から設定を返せない plugin も、窓を触った後なら、変わったかもしれないと数える: 書くが、終わらずに知らせる。
/// 答えないままなら、一度も答えていなくても、保存済みには見せない。
#[test]
fn 一度も設定を返していない_plugin_も_確かめられないと数える() {
    let dir = tempfile::tempdir().unwrap();
    for hangs in [false, true] {
        let mut w = World::new(dir.path(), Case { edit: Edit::OnlyUnreported, ..plain(Act::Save, Host::Answers) });
        w.app.handle_event(AppEvent::Tab(TabEvent::New));
        w.app.handle_event(AppEvent::Tab(TabEvent::Close(w.main)));
        w.answer(&BEFORE, 0);
        let path = dir.path().join("broken").join("broken.daw");
        (w.main, _) = w.load_synth(Some(&path));
        w.path = path;
        for _ in 0..4 {
            error_answer(&mut w, 0);
        }
        w.app.edit_song(|song| song.bpm = 99.0);
        if hangs {
            w.app.handle_event(AppEvent::Save);
            give_up(&mut w);
            assert!(w.app.cur.song_doc.is_dirty(), "保存済みに見せない");
            continue;
        }
        w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
        w.answer_modal(Answer::Save);
        error_answer(&mut w, 1);
        assert_eq!(settings_in(&w.path).unwrap().0, 99.0);
        assert!(!w.app.shutdown.is_shutting_down() && w.app.cur.song_doc.is_dirty());
        assert!(w.app.ui_ephemeral.status_message.contains("Plugin state 保存失敗"), "{}", w.app.ui_ephemeral.status_message);
    }
}

/// 次の起動の知らせを書けなければ、黙って終わらず、いま知らせて聞く。書き出しを待つ「保存して終了」も、待っていると言う。
#[test]
fn 終われない理由と_書けない知らせは_いま画面に出す() {
    let dir = tempfile::tempdir().unwrap();
    let mut w = World::new(dir.path(), plain(Act::Quit(Answer::Save), Host::Gone));
    w.app.ui_prefs.app_dirs = None;
    w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    w.answer_modal(Answer::Save);
    let told = &w.app.ui_ephemeral.status_message;
    assert!(!w.app.shutdown.is_shutting_down() && told.contains("次の起動では知らせられません"), "{told}");
    w.answer_modal(Answer::Discard);
    assert!(w.app.shutdown.is_shutting_down());

    let mut w = World::new(dir.path(), Case { doing: Doing::Exporting, ..plain(Act::Quit(Answer::Save), Host::Answers) });
    w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    w.answer_modal(Answer::Save);
    for _ in 0..2 {
        assert!(w.app.ui_ephemeral.status_message.contains("終わったら、保存して終了します"));
        w.app.ui_ephemeral.status_message.clear();
        w.app.handle_event(AppEvent::Quit(QuitRequest::USER));
    }
}

/// 取り消した操作と、書けなかったことは、続く知らせ (古い設定での保存・host の再起動) に消されない。
#[test]
fn 取り消しと書き込みの失敗は_ほかの知らせに消されない() {
    let dir = tempfile::tempdir().unwrap();
    for host in [Host::Hangs, Host::DiesSaving] {
        let end = |w: &mut World| if host == Host::Hangs { give_up(w) } else { w.kill_host() };
        let mut w = World::new(dir.path(), plain(Act::Save, host));
        let track = w.app.cur.song_doc.song().tracks[0].id;
        w.app.handle_event(AppEvent::DeleteTracks(vec![track]));
        w.app.handle_event(AppEvent::Save);
        end(&mut w);
        let told = &w.app.ui_ephemeral.status_message;
        assert!(told.contains("操作を中止しました") && told.contains("最後に受け取った設定で保存しました"), "{host:?}: {told}");
        assert!(w.app.cur.song_doc.song().tracks.iter().any(|t| t.id == track));

        let mut w = World::new(dir.path(), plain(Act::Save, host));
        w.app.cur.song_doc.file_path = Some(dir.path().join("no such dir").join("proj.daw"));
        w.app.handle_event(AppEvent::Save);
        end(&mut w);
        let told = &w.app.ui_ephemeral.status_message;
        assert!(told.contains("保存に失敗しました"), "{host:?}: {told}");
        assert!(w.app.cur.song_doc.is_dirty());
    }
}
