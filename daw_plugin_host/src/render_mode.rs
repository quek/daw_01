//! 書き出し・焼き込みの間かを、全 plugin に伝える ([`common::protocol::PluginCommand::SetRenderMode`])。

use std::time::Instant;

use common::protocol::{DeviceAddr, PluginEvent, RenderMode};

use crate::{InstanceRecord, PluginHost, process_watch};

impl PluginHost {
    /// 焼き込みを終えたと答える ([`common::protocol::PluginCommand::ReleaseFromBake`])。焼き込みの間と、終える処理の中で頼まれた作り直しは、
    /// 再生が戻る前に済ませる (戻ってから外すと、その音が抜ける)。周回が、頼みの知らせを受け取ってから呼ぶ。
    pub(crate) fn finish_bake_release(&mut self) {
        let Some(request) = self.bake_released.take() else { return };
        self.run_due_restarts(Instant::now());
        self.emit(PluginEvent::BakeReleased { request });
    }

    pub(crate) fn set_render_mode(&mut self, mode: RenderMode) {
        if mode == RenderMode::Realtime {
            // 描く間に処理が来なかった plugin の、届いていない編集。activate し直す前に渡さないと、編集の前の遅れを聞く。
            let pending = |(d, rec): (&DeviceAddr, &InstanceRecord)| rec.plugin.unprocessed_edits().is_some().then_some(*d);
            for device in self.instances.iter().filter_map(pending).collect::<Vec<_>>() {
                let (events, _) = self.flush_edits(device, Instant::now());
                events.into_iter().for_each(|e| self.emit(e));
            }
        }
        // 固まっている plugin に伝えるのは、戻ってきてから。
        let stuck = |(&d, rec): (&DeviceAddr, &InstanceRecord)| (!rec.plugin.audio_half().watch().settle_or_give_up()).then_some(d);
        let stuck: Vec<DeviceAddr> = self.instances.iter().filter_map(stuck).collect();
        self.rendering = mode == RenderMode::Offline;
        process_watch::set_rendering(self.rendering);
        for (device, rec) in &mut self.instances {
            rec.owed.render_mode = stuck.contains(device).then_some(mode);
        }
        for device in self.instances.keys().copied().filter(|d| !stuck.contains(d)).collect::<Vec<_>>() {
            self.apply_render_mode(device, mode);
        }
        tracing::info!(?mode, "render mode broadcast to all plugins");
    }

    pub(crate) fn apply_render_mode(&mut self, device: DeviceAddr, mode: RenderMode) {
        let _call = crate::main_watch::calling(Some(device));
        let restart = self.instances.get_mut(&device).is_some_and(|rec| rec.plugin.set_render_mode(mode));
        // 描く plugin は、この後の初期化 (`ReinitAllPlugins` / `ReinitDevices`) で書き出しの側になる。終わりには初期化が
        // 無いので、ここで戻す。
        if restart && mode == RenderMode::Realtime {
            _ = self.reactivate_attached(device);
        }
    }
}
