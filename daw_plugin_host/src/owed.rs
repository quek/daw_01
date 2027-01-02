//! プラグインに頼まれた仕事と周期の仕事を、`process()` の中に居ない間に行う。
//!
//! 頼みは印だけ付け ([`Owed`])、plugin-main の周回が、入ってよくなったところで行う ([`crate::process_watch`])。待っている間も
//! 周回は進む。
//!
//! CLAP の `on_main_thread()` の中でまた `request_callback` を頼む plugin (終わり待ちやタイマーの代わり) があるので、続けて
//! 呼ぶ間は [`GAP`] 空ける (plugin-main が 1 コアを使い切らないように)。

use std::time::{Duration, Instant};

use common::protocol::{DeviceAddr, RenderMode};

use crate::plugin_instance::IdleRate;
use crate::process_watch::Reach;
use crate::{InstanceRecord, PluginHost, editor_window, main_watch};

const GAP: Duration = Duration::from_millis(2);

/// 1 つの plugin に、まだしていない仕事。param の聞き直しは `InstanceRecord::rescan`、作り直しは `restarts` が持つ。
#[derive(Default)]
pub(crate) struct Owed {
    /// CLAP `request_callback` → `on_main_thread()`。
    pub callback: bool,
    /// 最後に `on_main_thread()` を呼び終えた時刻。
    called: Option<Instant>,
    /// 書き出しの間かの伝え直し。
    pub render_mode: Option<RenderMode>,
    /// 遅れの聞き直し。
    pub latency: bool,
    /// 鍵盤の名前の取り直し。`true` = 変わっていなくても送る。
    pub key_names: Option<bool>,
    /// 文字を聞かれた param の値。
    pub texts: Vec<(u32, f64)>,
    /// plugin が頼んだ窓の大きさ。
    pub resize: Option<(u32, u32)>,
    idle: bool,
    ara: bool,
}

impl Owed {
    /// 次に行う時刻 (`None` = 何も無い)。
    fn due(&self, now: Instant) -> Option<Instant> {
        let rest = self.render_mode.is_some() || self.latency || self.key_names.is_some() || self.resize.is_some() || self.idle || self.ara || !self.texts.is_empty();
        let callback = || self.callback.then(|| self.called.map_or(now, |at| at + GAP));
        if rest { Some(now) } else { callback() }
    }
}

impl InstanceRecord {
    /// plugin のコードに、待たずに入ってよいか。
    pub(crate) fn is_reachable(&self) -> bool {
        self.plugin.audio_half().watch().reach() == Reach::Open
    }
}

impl PluginHost {
    /// 溜まっている仕事を、入ってよい plugin の分だけ行う。`gap` = `on_main_thread()` を続けて呼ぶ間を空ける。
    pub(crate) fn run_owed(&mut self, now: Instant, gap: bool) {
        let due = |(&d, rec): (&DeviceAddr, &InstanceRecord)| (rec.owed.due(now)? <= now || !gap).then_some(d);
        for device in self.instances.iter().filter_map(due).collect::<Vec<_>>() {
            self.run_owed_of(device, now, gap);
        }
    }

    fn run_owed_of(&mut self, device: DeviceAddr, now: Instant, gap: bool) {
        let _call = main_watch::calling(Some(device));
        // 1 つ行う間に次の block へ入りうるので、毎回見直す。
        let ready = |host: &mut Self, take: &mut dyn FnMut(&mut Owed) -> bool| {
            host.instances.get_mut(&device).is_some_and(|rec| rec.is_reachable() && take(&mut rec.owed))
        };
        let mut mode = None;
        if ready(self, &mut |o| { mode = o.render_mode.take(); mode.is_some() }) && let Some(mode) = mode {
            self.apply_render_mode(device, mode);
        }
        if ready(self, &mut |o| o.callback && (!gap || o.called.is_none_or(|at| at + GAP <= now)) && std::mem::take(&mut o.callback))
            && let Some(rec) = self.instances.get_mut(&device)
        {
            rec.plugin.on_main_thread();
            rec.owed.called = Some(Instant::now());
        }
        if ready(self, &mut |o| std::mem::take(&mut o.latency)) {
            self.requery_latency_and_emit(device);
        }
        let mut names = None;
        if ready(self, &mut |o| { names = o.key_names.take(); names.is_some() }) && let Some(even_if_unchanged) = names {
            self.send_key_names(device, even_if_unchanged);
        }
        let mut values = Vec::new();
        if ready(self, &mut |o| { values = std::mem::take(&mut o.texts); !values.is_empty() }) {
            self.tell_param_texts(device, values);
        }
        let mut size = None;
        if ready(self, &mut |o| { size = o.resize.take(); size.is_some() }) && let Some((w, h)) = size {
            // GUI がまだ無ければ何もしない (次に開くとき、plugin の `get_size` を読んで正しい大きさで作る)。
            if let Some(win) = self.instances.get(&device).and_then(|rec| rec.editor.as_ref()) {
                let outcome = editor_window::plugin_requested_resize(win.window_id(), w, h);
                if outcome != editor_window::PluginResizeOutcome::Applied {
                    tracing::debug!(?device, w, h, ?outcome, "deferred plugin resize not applied");
                }
            }
        }
        if ready(self, &mut |o| std::mem::take(&mut o.idle)) && let Some(rec) = self.instances.get_mut(&device) {
            rec.plugin.idle();
        }
        if ready(self, &mut |o| std::mem::take(&mut o.ara)) && let Some(rec) = self.instances.get(&device) {
            rec.plugin.notify_ara_model_updates();
        }
    }

    /// 溜まっている仕事を、次に行えるかを見る時刻。
    pub(crate) fn next_owed(&self) -> Option<Instant> {
        let now = Instant::now();
        let next = |rec: &InstanceRecord| {
            let due = rec.owed.due(now).or((rec.rescan.is_some() || (rec.refit_params && !self.rendering)).then_some(now))?;
            match rec.plugin.audio_half().watch().reach() {
                Reach::Open => Some(due),
                Reach::Held(recheck) => Some(due.max(now + recheck)),
                Reach::Gone => None,
            }
        };
        self.instances.values().filter_map(next).min()
    }

    /// 周期の仕事の時刻が来た。
    pub(crate) fn owe_idle(&mut self) {
        for rec in self.instances.values_mut() {
            rec.owed.idle = rec.plugin.idle_rate() != IdleRate::None;
        }
        self.flush_stalled_edits();
    }

    /// ARA の document の、溜まった解析の知らせ。
    pub(crate) fn owe_ara_updates(&mut self) {
        for rec in self.instances.values_mut() {
            rec.owed.ara = rec.plugin.has_ara_session();
        }
    }

    /// エディタ窓が開いている instance の鍵盤の名前を取り直す ([`crate::key_names::POLL_MS`] ごと)。
    pub(crate) fn owe_key_names_of_open_editors(&mut self) {
        for rec in self.instances.values_mut().filter(|rec| rec.editor.is_some()) {
            rec.owed.key_names.get_or_insert(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::{Cell, RefCell};
    use std::ffi::{c_char, c_void};
    use std::path::Path;

    use clap_sys::plugin::clap_plugin;
    use common::plugin_format::PluginFormat;
    use common::protocol::{PluginCommand, ProjectKey};
    use tokio::sync::mpsc::UnboundedReceiver;

    use super::*;
    use crate::host_notify::{HostNotify, Rescan};
    use crate::unprocessed_edits_tests::{HOST, PLUGIN, clap_module};

    thread_local! {
        static CALLS: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        /// `on_main_thread()` の中で、あと何回また頼むか。
        static CHAIN: Cell<u32> = const { Cell::new(0) };
    }

    fn called(name: &'static str) {
        CALLS.with_borrow_mut(|c| c.push(name));
    }

    unsafe extern "C" fn on_main_thread(_: *const clap_plugin) {
        called("main");
        let host = HOST.get();
        let left = CHAIN.get();
        CHAIN.set(left.saturating_sub(1));
        unsafe { if left > 0 { ((*host).request_callback.unwrap())(host) } else { ((*host).request_restart.unwrap())(host) } }
    }

    unsafe extern "C" fn activate(_: *const clap_plugin, _: f64, _: u32, _: u32) -> bool {
        called("activate");
        true
    }

    unsafe extern "C" fn extension(_: *const clap_plugin, _: *const c_char) -> *const c_void {
        called("extension");
        std::ptr::null()
    }

    static PLAIN: clap_plugin =
        clap_plugin { activate: Some(activate), on_main_thread: Some(on_main_thread), get_extension: Some(extension), ..PLUGIN };

    fn host_with(device: DeviceAddr) -> (PluginHost, UnboundedReceiver<HostNotify>) {
        let path = Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"));
        let (mut host, _events, notes) = crate::tests::test_host_with_notify();
        let module = clap_module(&PLAIN);
        host.modules.seed(path, None, Some(&module));
        host.handle_command(PluginCommand::SetSlotPlugin {
            device,
            format: PluginFormat::Clap,
            path: path.to_path_buf(),
            plugin_id: "fake.clap".into(),
            initial_state: None,
            controller_state: None,
            param_keys: vec![],
            preset: None,
            wired_inputs: 0,
            generation: 1,
        });
        assert!(host.is_attached(device), "前提: 載った");
        CALLS.take();
        (host, notes)
    }

    /// 焼き込みを終える前は、`on_main_thread()` の中で頼み直した分も、間を空けずに済ませる。
    #[test]
    fn everything_asked_in_a_chain_is_done_before_playback_resumes() {
        let (mut host, mut notes) = host_with(DeviceAddr::new(ProjectKey(1), 7_871));
        CHAIN.set(2);
        unsafe { ((*HOST.get()).request_callback.unwrap())(HOST.get()) };
        host.handle_command(PluginCommand::ReleaseFromBake { request: 1 });
        host.take_all_notifies(&mut notes);
        host.finish_bake_release();
        let mut calls = CALLS.take();
        calls.retain(|c| *c != "extension");
        assert_eq!(calls, ["main", "main", "main", "activate"]);
        host.shutdown();
    }

    /// 固まった plugin へは、何を頼まれても入らない。戻ってきたら、溜まった分を行う。
    #[test]
    fn a_plugin_stuck_in_process_is_not_entered_until_it_comes_out() {
        let device = DeviceAddr::new(ProjectKey(1), 7_872);
        let (mut host, _notes) = host_with(device);
        let half = host.instances[&device].plugin.audio_half();
        half.watch().enter();
        for note in [
            HostNotify::MainThreadCallback(device),
            HostNotify::LatencyChanged(device),
            HostNotify::ParamsRescan(device, Rescan::List),
        ] {
            host.handle_notify(note);
        }
        host.handle_command(PluginCommand::RefreshKeyNames { device });
        host.handle_command(PluginCommand::SetRenderMode(RenderMode::Offline));
        host.handle_command(PluginCommand::SetRenderMode(RenderMode::Realtime));
        let turn = |host: &mut PluginHost| {
            host.run_owed(Instant::now(), true);
            host.run_due_rescans(Instant::now());
        };
        turn(&mut host);
        assert!(CALLS.take().is_empty());
        assert!(host.next_owed().is_some_and(|at| at > Instant::now()), "空回りしない");
        half.watch().leave();
        turn(&mut host);
        // 書き出しの向き・遅れに付く余韻・鍵盤の名前。
        assert_eq!(CALLS.take(), ["extension", "main", "extension", "extension"]);
        assert_eq!(host.next_owed(), None);
        host.shutdown();
    }
}
