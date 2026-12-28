//! MIDI の入出力を 1 本のスレッド (`midi-hub`) に集める。
//!
//! - **列挙**: 1 秒ごとにポートを列挙し、ON の入力 / コントローラーを開き、消えた / OFF にしたものを閉じる
//!   (起動中の抜き差しはこれで拾う)。一覧が変わったときだけ [`MidiEvent::Devices`] を GUI へ送る。列挙の合間に
//!   抜いて挿し直したものは、一覧では見分けられないので、消えた知らせ ([`UnplugWatch`]) で閉じて開き直す。
//! - **送信**: コントローラーへの送信 (LED) もここで行う。長い SysEx の送信は終わるまで待つことがあるので、GUI
//!   スレッドで送ると描画が止まる。
//!
//! 開けなかったポートは [`RETRY_INTERVAL`] ごとに開き直す (他のアプリが使っているなどで開けないことが
//! あり、後から開けるようになる)。1 秒ごとには試さない (失敗のログを積まない)。ポートが消えたとき / 設定を変えたときはすぐ試す。

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use midir::{Ignore, MidiInput, MidiInputConnection, MidiOutput, MidiOutputConnection};
use crate::app_event_sender::AppEventSender;

use super::dispatch::{HeldInputs, dispatch, release};
use super::ports::{self, CLIENT_NAME, ControllerPorts};
use super::unplug::UnplugWatch;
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
    pub fn spawn(proxy: AppEventSender, disabled: Disabled) -> std::io::Result<Self> {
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
    proxy: AppEventSender,
    disabled: Disabled,
    /// `None` = 購読できなかった (列挙の合間の抜き差しは拾えない)。
    unplug: Option<UnplugWatch>,
    inputs: HashMap<String, MidiInputConnection<HeldInputs>>,
    controllers: HashMap<Arc<str>, OpenController>,
    /// 開けなかったもの (名前 → (理由, 失敗した時刻))。[`RETRY_INTERVAL`] 経つか、ポートが消えるか、設定が
    /// 変わると消す (= 次の列挙で開き直す)。
    failed: HashMap<String, (String, Instant)>,
    reported: Option<MidiDevices>,
}

impl Hub {
    fn new(proxy: AppEventSender, disabled: Disabled) -> Self {
        let unplug = UnplugWatch::open()
            .inspect_err(|e| tracing::warn!(error = %e, "cannot watch ALSA announcements; quick replugs will be missed"))
            .ok();
        Self {
            proxy,
            disabled,
            unplug,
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

    /// 送れなかったら、そのコントローラーを閉じる。次の列挙で開き直し、GUI は `ControllerConnected` で LED を全部送り直す。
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
        // 列挙より先に読む (後だと、この列挙で開き直した分まで消えたことになる)。
        let unplugged = self.unplug.as_ref().map(UnplugWatch::take).unwrap_or_default();
        let (in_raw, out_raw) = (list_names_in(), list_names_out());
        let plan = ports::plan(&in_raw, &out_raw);
        let present: HashSet<&str> = plan
            .inputs
            .iter()
            .map(String::as_str)
            .chain(plan.controllers.iter().map(|c| c.name.as_str()))
            .collect();
        // 消えたポートの失敗は忘れる (挿し直したら開き直す)。
        self.failed.retain(|name, _| present.contains(name.as_str()) && !unplugged.contains(name));

        let want_inputs: HashSet<&str> =
            plan.inputs.iter().map(String::as_str).filter(|n| !self.disabled.inputs.contains(*n)).collect();
        let closed = |name: &str| !want_inputs.contains(name) || unplugged.contains(name);
        for (name, input) in self.inputs.extract_if(|name, _| closed(name)) {
            tracing::info!(port_name = %name, "closed MIDI input");
            let (_, held) = input.close();
            release(held, &self.proxy);
        }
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
            .map(|c| c.name.as_str())
            .filter(|n| !self.disabled.controllers.contains(*n))
            .collect();
        let closed = |id: &str| !want_controllers.contains(id) || unplugged.contains(id);
        for (id, mut c) in self.controllers.extract_if(|id, _| closed(id)) {
            // OFF にした (ポートが残っている) ときは Standalone へ戻す。抜かれたときは送っても届かない。
            if present.contains(&*id) {
                for m in c.kind.exit_messages() {
                    let _ = c.output.send(&m);
                }
            }
            tracing::info!(controller = %id, "closed MIDI controller");
        }
        for ports in &plan.controllers {
            let name = ports.name.as_str();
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
        let id: Arc<str> = Arc::from(ports.name.as_str());
        match open_controller_ports(ports, &id, self.proxy.clone()) {
            Ok((input, mut output)) => {
                for m in ports.kind.init_messages() {
                    if let Err(e) = output.send(&m) {
                        tracing::warn!(controller = %id, error = %e, "failed to initialise MIDI controller");
                    }
                }
                tracing::info!(controller = %id, kind = ?ports.kind, "opened MIDI controller");
                self.failed.remove(&ports.name);
                self.controllers.insert(Arc::clone(&id), OpenController { kind: ports.kind, _input: input, output });
                let _ = self.proxy.send_event(AppEvent::Midi(MidiEvent::ControllerConnected(id)));
            }
            Err(e) => self.record_failure(&ports.name, e),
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
                    id: Arc::from(c.name.as_str()),
                    kind: c.kind,
                    open: self.controllers.contains_key(c.name.as_str()),
                    error: self.failed.get(&c.name).map(|(e, _)| e.clone()),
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
fn open_input(name: &str, proxy: AppEventSender) -> Result<MidiInputConnection<HeldInputs>, String> {
    let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    input.ignore(Ignore::None);
    let port = input_port(&input, name)?;
    input
        .connect(&port, "daw_01-input", move |_stamp, msg, held| dispatch(msg, held, &proxy), HeldInputs::new())
        .map_err(|e| e.to_string())
}

fn open_controller_ports(
    ports: &ControllerPorts,
    id: &Arc<str>,
    proxy: AppEventSender,
) -> Result<(MidiInputConnection<()>, MidiOutputConnection), String> {
    let mut input = MidiInput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    input.ignore(Ignore::None);
    let in_port = input_port(&input, &ports.name)?;
    let output = MidiOutput::new(CLIENT_NAME).map_err(|e| e.to_string())?;
    let out_port = find_port(&output.ports(), |p| output.port_name(p).unwrap_or_default(), &ports.name)
        .ok_or_else(|| format!("port '{}' disappeared", ports.name))?;
    let id = Arc::clone(id);
    let input = input
        .connect(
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
        .map_err(|e| e.to_string())?;
    let output = output.connect(&out_port, "daw_01-controller-out").map_err(|e| e.to_string())?;
    Ok((input, output))
}
