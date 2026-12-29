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
    /// 離したら `releases` を送る、ランチャーの押し ([`AppData::held_press`])。
    pub fn launcher(project: ProjectKey, releases: impl IntoIterator<Item = LauncherEvent>) -> Self {
        Self { project, releases: releases.into_iter().map(AppEvent::Launcher).collect() }
    }

    /// `pitch` を弾いた押し (`chord` は [`MidiEvent::EndPlayedNote`])。
    pub fn note(project: ProjectKey, pitch: u8, chord: bool) -> Self {
        Self { project, releases: vec![AppEvent::Midi(MidiEvent::EndPlayedNote { pitch, chord, at_ns: None })] }
    }

    /// 時刻 `at` に離した (弾いた音の長さが、届くまでの遅れで伸びないように)。
    pub fn released_at(mut self, at: u64) -> Self {
        for event in &mut self.releases {
            if let AppEvent::Midi(MidiEvent::EndPlayedNote { at_ns, .. }) = event {
                *at_ns = Some(at);
            }
        }
        self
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
