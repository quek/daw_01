//! 押したままのものの「離し」 (`docs/plan_project_tabs.md` §5.5)。
//!
//! MIDI 鍵盤・パッド・Launchpad・仮想鍵盤・マウスは装置に 1 つで、押している間に、見えているタブも、割り当ても、セルの
//! 位置も変わりうる。離したときに見えているものへ届けると、元のタブの音が鳴り続け、見えているタブの同じ番号のセルが
//! 止まる。どれも、押したときに [`HeldPress`] を控え、離したら [`AppData::release`] へ渡す。

use common::protocol::ProjectKey;

use crate::event::AppEvent;
use crate::event_launcher::LauncherEvent;
use crate::event_midi::MidiEvent;
use crate::state::AppData;

/// 押したままの 1 つ。
#[derive(Debug, Clone, PartialEq)]
#[must_use = "離しを届けないと、撃ったセルや弾いた音が鳴り続ける"]
pub struct HeldPress {
    /// 押したときのタブ。
    pub project: ProjectKey,
    /// 離したときに、そのタブへ送るもの。
    pub releases: Vec<AppEvent>,
}

impl HeldPress {
    /// ランチャーの操作 `launched` を撃った押し。
    pub fn launch(project: ProjectKey, launched: &[LauncherEvent]) -> Self {
        let releases = launched.iter().filter_map(LauncherEvent::release).map(AppEvent::Launcher).collect();
        Self { project, releases }
    }

    /// `pitch` を弾いた押し (`chord` は [`MidiEvent::EndPlayedNote`])。
    pub fn note(project: ProjectKey, pitch: u8, chord: bool) -> Self {
        Self { project, releases: vec![AppEvent::Midi(MidiEvent::EndPlayedNote { pitch, chord })] }
    }
}

impl AppData {
    /// 離した。閉じたタブなら何も起きない。
    pub(crate) fn release(&mut self, HeldPress { project, releases }: HeldPress) {
        if releases.is_empty() {
            return;
        }
        // 1 つの押しで撃ったものは、離しも同じ buffer で効かせる。
        self.with_project(project, |app| {
            app.send_atomic(|app| {
                for event in releases {
                    app.handle_event(event);
                }
            });
        });
    }
}
