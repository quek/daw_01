//! CLAP の `request_callback` に応えて `on_main_thread()` を呼ぶ。
//!
//! 頼みは印だけ付け、plugin-main の周回が呼ぶ。`on_main_thread()` の中でまた頼む plugin (終わり待ちやタイマーの代わり) が
//! あるので、その場で応え続けると周回が進まない。続けて呼ぶ間も [`GAP`] 空ける (plugin-main が 1 コアを使い切らないように)。

use std::time::{Duration, Instant};

use common::protocol::DeviceAddr;

use crate::PluginHost;

const GAP: Duration = Duration::from_millis(2);

/// 1 つの plugin の頼み。
#[derive(Default)]
pub(crate) struct MainCallback {
    wanted: bool,
    /// 最後に呼び終えた時刻。
    ran: Option<Instant>,
}

impl MainCallback {
    pub(crate) fn want(&mut self) {
        self.wanted = true;
    }

    /// 次に呼ぶ時刻 (`None` = 頼まれていない)。
    fn due(&self, now: Instant) -> Option<Instant> {
        self.wanted.then(|| self.ran.map_or(now, |ran| ran + GAP))
    }
}

impl PluginHost {
    pub(crate) fn run_due_callbacks(&mut self, now: Instant) {
        let due = |(&d, rec): (&DeviceAddr, &crate::InstanceRecord)| (rec.callback.due(now)? <= now).then_some(d);
        for device in self.instances.iter().filter_map(due).collect::<Vec<_>>() {
            let Some(rec) = self.instances.get_mut(&device) else { continue };
            rec.callback.wanted = false;
            rec.plugin.on_main_thread();
            rec.callback.ran = Some(Instant::now());
        }
    }

    /// 頼まれた `on_main_thread()` を次に呼ぶ時刻。
    pub(crate) fn next_callback(&self) -> Option<Instant> {
        let now = Instant::now();
        self.instances.values().filter_map(|rec| rec.callback.due(now)).min()
    }
}
