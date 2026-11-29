//! MIDI の入出力を 1 本のスレッド (`midi-hub`) に集める。
//!
//! - **列挙**: 1 秒ごとにポートを列挙し、ON の入力 / コントローラーを開き、消えた / OFF にしたものを閉じる
//!   (起動中の抜き差しはこれで拾う。winmm には抜き差しの通知が無い)。一覧が変わったときだけ
//!   [`MidiEvent::Devices`] を GUI へ送る。
//! - **送信**: コントローラーへの送信 (LED) もここで行う。winmm の SysEx 送信は終わるまで待つので、GUI
//!   スレッドで送ると描画が止まる。
//! - **優先度クラス**: winmm の MIDI 入力の open は **プロセスの優先度クラスを HIGH に上げる** (実測
//!   2026-09-21: 起動時 NORMAL → open の直後に 0x80)。GUI プロセスの全スレッドがオーディオ側の通常優先度
//!   スレッドより上に来てしまうので、open の前後で変わっていたら戻す。人が意図して上げた値 (IFEO 等) は
//!   open 前から HIGH なので触らない。出力の open も同じ口を通す (入力だけとは確かめていないので)。
//!
//! 開けなかったポートは [`RETRY_INTERVAL`] ごとに開き直す (winmm の入力は 1 つのアプリしか開けないので、
//! 「他のアプリが使っている」は普通に起きて、そのアプリを閉じれば開ける)。1 秒ごとには試さない (失敗のログと
//! 優先度クラスの往復を積まない)。ポートが消えたとき / 設定を変えたときはすぐ試す。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use winit::event_loop::EventLoopProxy;

use super::ports::{self, ControllerPorts};
use super::{ControllerStatus, InputStatus, MidiDevices};
use crate::app::AppEvent;
use crate::event_midi::MidiEvent;
use crate::surface::ControllerKind;

/// 列挙の間隔。
const RESCAN_INTERVAL: Duration = Duration::from_secs(1);
/// 開けなかったポートを開き直す間隔。
const RETRY_INTERVAL: Duration = Duration::from_secs(15);
/// 終了時に、コントローラーを Standalone へ戻し終えるのを待つ上限。
const SHUTDOWN_WAIT: Duration = Duration::from_millis(500);
const CLIENT_NAME: &str = "daw_01";

/// OFF にしたもの (名前の集合)。これに無いものは ON。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Disabled {
    pub inputs: BTreeSet<String>,
    pub controllers: BTreeSet<String>,
}

/// GUI → hub。
enum Command {
    SetDisabled(Disabled),
    Send { controller: Arc<str>, messages: Vec<Vec<u8>> },
    /// コントローラーを Standalone に戻して全部閉じ、スレッドを抜ける。終わったら `done` へ送る。
    Shutdown { done: Sender<()> },
}

/// hub スレッドの持ち手。
pub struct MidiHub {
    tx: Sender<Command>,
    thread: Option<JoinHandle<()>>,
}

impl MidiHub {
    pub fn spawn(proxy: EventLoopProxy<AppEvent>, disabled: Disabled) -> std::io::Result<Self> {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("midi-hub".into())
            .spawn(move || Hub::new(proxy, disabled).run(&rx))?;
        Ok(Self { tx, thread: Some(thread) })
    }

    pub fn set_disabled(&self, disabled: Disabled) {
        let _ = self.tx.send(Command::SetDisabled(disabled));
    }

    /// `messages` を順に送る (空なら何もしない)。
    pub fn send(&self, controller: Arc<str>, messages: Vec<Vec<u8>>) {
        if messages.is_empty() {
            return;
        }
        let _ = self.tx.send(Command::Send { controller, messages });
    }

    /// コントローラーを Standalone へ戻して閉じる。[`SHUTDOWN_WAIT`] まで待つ (アプリの終了を止めない)。
    pub fn shutdown(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        let (done_tx, done_rx) = mpsc::channel();
        if self.tx.send(Command::Shutdown { done: done_tx }).is_ok()
            && done_rx.recv_timeout(SHUTDOWN_WAIT).is_ok()
        {
            let _ = thread.join();
        } else {
            tracing::warn!("midi-hub did not finish within the shutdown wait");
        }
    }
}

impl Drop for MidiHub {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct OpenController {
    kind: ControllerKind,
    _input: MidiInputConnection<()>,
    output: MidiOutputConnection,
}

struct Hub {
    proxy: EventLoopProxy<AppEvent>,
    disabled: Disabled,
    inputs: HashMap<String, MidiInputConnection<()>>,
    controllers: HashMap<Arc<str>, OpenController>,
    /// 開けなかったもの (名前 → (理由, 失敗した時刻))。[`RETRY_INTERVAL`] 経つか、ポートが消えるか、設定が
    /// 変わると消す (= 次の列挙で開き直す)。
    failed: HashMap<String, (String, Instant)>,
    reported: Option<MidiDevices>,
}

impl Hub {
    fn new(proxy: EventLoopProxy<AppEvent>, disabled: Disabled) -> Self {
        Self {
            proxy,
            disabled,
            inputs: HashMap::new(),
            controllers: HashMap::new(),
            failed: HashMap::new(),
            reported: None,
        }
    }

    fn run(mut self, rx: &Receiver<Command>) {
        self.rescan();
        // 列挙は「前の列挙から 1 秒」で回す。コマンドが来るたびに待ちを数え直すと、LED を送り続けている間
        // (フェーダーを動かしている / 再生中のフォローアクション) は抜き差しを拾えなくなる。
        let mut next_scan = Instant::now() + RESCAN_INTERVAL;
        loop {
            match rx.recv_timeout(next_scan.saturating_duration_since(Instant::now())) {
                Ok(Command::SetDisabled(d)) => {
                    self.disabled = d;
                    self.failed.clear();
                    self.rescan();
                    next_scan = Instant::now() + RESCAN_INTERVAL;
                }
                Ok(Command::Send { controller, messages }) => self.send(&controller, &messages),
                Ok(Command::Shutdown { done }) => {
                    self.release_all();
                    let _ = done.send(());
                    return;
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => {
                    self.release_all();
                    return;
                }
            }
            if Instant::now() >= next_scan {
                self.rescan();
                next_scan = Instant::now() + RESCAN_INTERVAL;
            }
        }
    }

    /// 送れなかったら (抜いてすぐ挿し直した = 名前は同じでも古い接続は死んでいる、など) そのコントローラーを
    /// 閉じる。次の列挙で開き直し、GUI は `ControllerConnected` で LED を全部送り直す。
    fn send(&mut self, controller: &str, messages: &[Vec<u8>]) {
        let Some(c) = self.controllers.get_mut(controller) else {
            return;
        };
        for m in messages {
            if let Err(e) = c.output.send(m) {
                tracing::warn!(controller, error = %e, "failed to send to MIDI controller; reopening");
                self.controllers.remove(controller);
                return;
            }
        }
    }

    /// コントローラーを Standalone へ戻して、全部閉じる。
    fn release_all(&mut self) {
        for (id, mut c) in self.controllers.drain() {
            for m in c.kind.exit_messages() {
                if let Err(e) = c.output.send(&m) {
                    tracing::warn!(controller = %id, error = %e, "failed to release MIDI controller");
                }
            }
        }
        self.inputs.clear();
    }

    fn rescan(&mut self) {
        let (in_raw, out_raw) = (list_names_in(), list_names_out());
        let plan = ports::plan(&in_raw, &out_raw);
        let present: HashSet<&str> = plan
            .inputs
            .iter()
            .map(String::as_str)
            .chain(plan.controllers.iter().map(|c| c.input_name.as_str()))
            .collect();
        // 消えたポートの失敗は忘れる (挿し直したら開き直す)。
        self.failed.retain(|name, _| present.contains(name.as_str()));

        let want_inputs: HashSet<&str> =
            plan.inputs.iter().map(String::as_str).filter(|n| !self.disabled.inputs.contains(*n)).collect();
        self.inputs.retain(|name, _| {
            let keep = want_inputs.contains(name.as_str());
            if !keep {
                tracing::info!(port_name = %name, "closed MIDI input");
            }
            keep
        });
        for name in &plan.inputs {
            if want_inputs.contains(name.as_str()) && !self.inputs.contains_key(name) && self.may_open(name) {
                match open_input(name, self.proxy.clone()) {
                    Ok(conn) => {
                        tracing::info!(port_name = %name, "opened MIDI input");
                        self.failed.remove(name);
                        self.inputs.insert(name.clone(), conn);
                    }
                    Err(e) => self.record_failure(name, e),
                }
            }
        }

        let want_controllers: HashSet<&str> = plan
            .controllers
            .iter()
            .map(|c| c.input_name.as_str())
            .filter(|n| !self.disabled.controllers.contains(*n))
            .collect();
        let closing: Vec<Arc<str>> =
            self.controllers.keys().filter(|id| !want_controllers.contains(&***id)).cloned().collect();
        for id in closing {
            if let Some(mut c) = self.controllers.remove(&id) {
                // OFF にした (ポートが残っている) ときは Standalone へ戻す。抜かれたときは送っても届かない。
                if present.contains(&*id) {
                    for m in c.kind.exit_messages() {
                        let _ = c.output.send(&m);
                    }
                }
                tracing::info!(controller = %id, "closed MIDI controller");
            }
        }
        for ports in &plan.controllers {
            let name = ports.input_name.as_str();
            if want_controllers.contains(name) && !self.controllers.contains_key(name) && self.may_open(name) {
                self.open_controller(ports);
            }
        }
        self.report(&plan);
    }

    /// 開いてみてよいか (失敗していない / 前の失敗から [`RETRY_INTERVAL`] 経った)。
    fn may_open(&self, name: &str) -> bool {
        self.failed.get(name).is_none_or(|(_, at)| at.elapsed() >= RETRY_INTERVAL)
    }

    /// 開けなかった。ログは理由が変わったときだけ warn (同じ理由で開き直しに失敗し続けても積まない)。
    fn record_failure(&mut self, name: &str, error: String) {
        if self.failed.get(name).is_some_and(|(e, _)| *e == error) {
            tracing::debug!(port_name = %name, error = %error, "still cannot open MIDI port");
        } else {
            tracing::warn!(port_name = %name, error = %error, "failed to open MIDI port");
        }
        self.failed.insert(name.to_string(), (error, Instant::now()));
    }

    fn open_controller(&mut self, ports: &ControllerPorts) {
        let id: Arc<str> = Arc::from(ports.input_name.as_str());
        match open_controller_ports(ports, &id, self.proxy.clone()) {
            Ok((input, mut output)) => {
                for m in ports.kind.init_messages() {
                    if let Err(e) = output.send(&m) {
                        tracing::warn!(controller = %id, error = %e, "failed to initialise MIDI controller");
                    }
                }
                tracing::info!(controller = %id, kind = ?ports.kind, "opened MIDI controller");
                self.failed.remove(&ports.input_name);
                self.controllers.insert(Arc::clone(&id), OpenController { kind: ports.kind, _input: input, output });
                let _ = self.proxy.send_event(AppEvent::Midi(MidiEvent::ControllerConnected(id)));
            }
            Err(e) => self.record_failure(&ports.input_name, e),
        }
    }

    fn report(&mut self, plan: &ports::PortPlan) {
        let devices = MidiDevices {
            inputs: plan
                .inputs
                .iter()
                .map(|name| InputStatus {
                    name: name.clone(),
                    open: self.inputs.contains_key(name),
                    error: self.failed.get(name).map(|(e, _)| e.clone()),
                })
                .collect(),
            controllers: plan
                .controllers
                .iter()
                .map(|c| ControllerStatus {
                    id: Arc::from(c.input_name.as_str()),
                    kind: c.kind,
                    open: self.controllers.contains_key(c.input_name.as_str()),
                    error: self.failed.get(&c.input_name).map(|(e, _)| e.clone()),
                })
                .collect(),
        };
        if self.reported.as_ref() != Some(&devices) {
            self.reported = Some(devices.clone());
            let _ = self.proxy.send_event(AppEvent::Midi(MidiEvent::Devices(devices)));
        }
    }
}

fn list_names_in() -> Vec<String> {
    let Ok(input) = MidiInput::new(CLIENT_NAME) else {
        return Vec::new();
    };
    input.ports().iter().map(|p| input.port_name(p).unwrap_or_default()).collect()
}

fn list_names_out() -> Vec<String> {
    let Ok(output) = MidiOutput::new(CLIENT_NAME) else {
        return Vec::new();
    };
    output.ports().iter().map(|p| output.port_name(p).unwrap_or_default()).collect()
}

/// `name` ([`ports::unique_names`] で付け直した名前) のポートを、いまの列挙から探す。
fn find_port<P: Clone>(ports: &[P], name_of: impl Fn(&P) -> String, name: &str) -> Option<P> {
    let raw: Vec<String> = ports.iter().map(name_of).collect();
    let i = ports::unique_names(&raw).iter().position(|n| n == name)?;
    ports.get(i).cloned()
}

fn input_port(input: &MidiInput, name: &str) -> Result<midir::MidiInputPort, String> {
    find_port(&input.ports(), |p| input.port_name(p).unwrap_or_default(), name)
        .ok_or_else(|| format!("port '{name}' disappeared"))
}

/// 演奏用の入力を開く。
fn open_input(name: &str, proxy: EventLoopProxy<AppEvent>) -> Result<MidiInputConnection<()>, String> {
    let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    input.ignore(Ignore::None);
    let port = input_port(&input, name)?;
    keep_priority_class(|| {
        input.connect(&port, "daw_01-input", move |_stamp, msg, ()| super::dispatch::dispatch(msg, &proxy), ())
    })
    .map_err(|e| e.to_string())
}

fn open_controller_ports(
    ports: &ControllerPorts,
    id: &Arc<str>,
    proxy: EventLoopProxy<AppEvent>,
) -> Result<(MidiInputConnection<()>, MidiOutputConnection), String> {
    let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    input.ignore(Ignore::None);
    let in_port = input_port(&input, &ports.input_name)?;
    let output = MidiOutput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    let out_port = find_port(&output.ports(), |p| output.port_name(p).unwrap_or_default(), &ports.output_name)
        .ok_or_else(|| format!("port '{}' disappeared", ports.output_name))?;
    let id = Arc::clone(id);
    let input = keep_priority_class(|| {
        input.connect(
            &in_port,
            "daw_01-controller-in",
            move |_stamp, msg, ()| {
                let _ = proxy.send_event(AppEvent::Midi(MidiEvent::ControllerInput {
                    controller: Arc::clone(&id),
                    bytes: msg.to_vec(),
                }));
            },
            (),
        )
    })
    .map_err(|e| e.to_string())?;
    let output =
        keep_priority_class(|| output.connect(&out_port, "daw_01-controller-out")).map_err(|e| e.to_string())?;
    Ok((input, output))
}

/// `open` の前後でプロセスの優先度クラスが変わっていたら戻す (module doc)。
fn keep_priority_class<R>(open: impl FnOnce() -> R) -> R {
    #[cfg(windows)]
    {
        use windows::Win32::System::Threading::{
            GetCurrentProcess, GetPriorityClass, PROCESS_CREATION_FLAGS, SetPriorityClass,
        };
        // SAFETY: 自プロセスの擬似ハンドルに対する問い合わせ / 設定だけ。
        let before = unsafe { GetPriorityClass(GetCurrentProcess()) };
        let r = open();
        let after = unsafe { GetPriorityClass(GetCurrentProcess()) };
        if after != before {
            let restored = unsafe { SetPriorityClass(GetCurrentProcess(), PROCESS_CREATION_FLAGS(before)) };
            tracing::info!(
                before = format!("{before:#x}"),
                after = format!("{after:#x}"),
                restored = restored.is_ok(),
                "MIDI input open changed the process priority class; restored"
            );
        }
        r
    }
    #[cfg(not(windows))]
    {
        open()
    }
}
