//! 演奏用の MIDI 入力 (鍵盤 / パッド) が受けたメッセージを `AppEvent` へ流す。
//!
//! NoteOn / NoteOff は `AppEvent::MidiNoteOn` / `MidiNoteOff` (演奏 / 録音 / ステップ入力 / binding)、
//! CC は `AppEvent::MidiControlChange` (MIDI Learn)。どの入力デバイスから来たかは区別しない
//! (ON にした入力は全部同じに扱う、`docs/plan_midi_devices_launchpad.md` Q1)。
//!
//! `midir` のコールバックは別スレッドで動く。`AppEventSender` は
//! `Send + Sync + Clone` なのでそのままクロージャに渡せる。

use std::collections::HashSet;

use common::model::MidiBindInput;

use crate::app_event_sender::AppEventSender;

use crate::app::AppEvent;
use crate::event_midi::MidiEvent;
use crate::event_sampler::SamplerEvent;

/// 1 つの入力で押したままの鍵と CC (チャンネル, 入力)。
pub(super) type HeldInputs = HashSet<(u8, MidiBindInput)>;

/// `held` を全部離したことにする (入力が閉じて離しがもう届かない / 全ノート消音)。
pub(super) fn release(held: HeldInputs, proxy: &AppEventSender) {
    for (channel, input) in held {
        match input {
            MidiBindInput::Note(pitch) => dispatch(&[0x80 | channel, pitch], &mut HeldInputs::new(), proxy),
            MidiBindInput::ControlChange(controller) => {
                let _ = proxy.send_event(AppEvent::Midi(MidiEvent::ControlLost { channel, controller }));
            }
        }
    }
}

pub(super) fn dispatch(msg: &[u8], held: &mut HeldInputs, proxy: &AppEventSender) {
    let Some(&status) = msg.first() else { return };
    // 弾いた時刻もここで取る (event loop の遅延を載せない)。
    let at_ns = common::mono_time::now_ns();
    let kind = status & 0xF0;
    let channel = status & 0x0F;
    match kind {
        0x90 => {
            let (Some(&pitch), Some(&velocity)) = (msg.get(1), msg.get(2)) else {
                return;
            };
            // MIDI Capture (`docs/plan_global_sampler.md` §3.4): 演奏 / 録音 / binding
            // とは独立に、到着時刻 (wall-clock) 付きで常に溜める。コールバック
            // スレッドで時刻を取るのは event loop の遅延を載せないため。
            let _ = proxy.send_event(AppEvent::Sampler(SamplerEvent::MidiCaptured {
                at_ns: crate::state::sampler::wall_clock_ns(),
                channel,
                pitch,
                velocity: (velocity != 0).then_some(velocity),
            }));
            // r.md #87: channel も運ぶ (パッドをノートで撃つ binding が
            // 「ch 10 のノート 36」 のように channel 込みで指すため)。
            let event = if velocity == 0 {
                held.remove(&(channel, MidiBindInput::Note(pitch)));
                AppEvent::MidiNoteOff { at_ns, channel, pitch }
            } else {
                held.insert((channel, MidiBindInput::Note(pitch)));
                AppEvent::MidiNoteOn { at_ns, channel, pitch, velocity }
            };
            let _ = proxy.send_event(event);
        }
        0x80 => {
            let Some(&pitch) = msg.get(1) else { return };
            held.remove(&(channel, MidiBindInput::Note(pitch)));
            let _ = proxy.send_event(AppEvent::Sampler(SamplerEvent::MidiCaptured {
                at_ns: crate::state::sampler::wall_clock_ns(),
                channel,
                pitch,
                velocity: None,
            }));
            let _ = proxy.send_event(AppEvent::MidiNoteOff { at_ns, channel, pitch });
        }
        // Phase 7 B1-M Step 1 (2026-05-13): MIDI Control Change (CC)。 status
        // 0xB0..0xBF (= channel 0..15)、 data[0] = controller# (0..127)、
        // data[1] = value (0..127)。 GUI 側で MIDI Learn binding lookup +
        // 該当 BindingTarget へ値送信 (= 段階 1 では dummy で TrackVolume[0]
        // にだけ流す、 段階 2+ で persistable な MidiBinding 経由)。
        0xB0 => {
            let (Some(&controller), Some(&value)) = (msg.get(1), msg.get(2))
            else {
                return;
            };
            let input = (channel, MidiBindInput::ControlChange(controller));
            if value >= super::CC_PRESSED {
                held.insert(input);
            } else {
                held.remove(&input);
            }
            // CC 120 / 123 は「全ノート消音」。この入力で押しているそのチャンネルの鍵を、全部離したことにする。
            if controller == 120 || controller == 123 {
                let notes = held.extract_if(|(ch, input)| *ch == channel && matches!(input, MidiBindInput::Note(_)));
                release(notes.collect(), proxy);
            }
            let _ = proxy.send_event(AppEvent::MidiControlChange {
                channel,
                controller,
                value,
            });
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use winit::event_loop::{EventLoopProxy, EventLoopProxyProvider};

    #[derive(Debug)]
    struct NoWake;
    impl EventLoopProxyProvider for NoWake {
        fn wake_up(&self) {}
    }

    /// 全ノート消音は、そのチャンネルで押している鍵だけを、演奏と MIDI Capture の両方で離す。
    #[test]
    fn all_notes_off_lets_go_of_the_held_keys_on_that_channel() {
        for controller in [120, 123] {
            let (tx, rx) = crate::app_event_sender::channel(EventLoopProxy::new(Arc::new(NoWake)));
            let mut held = HeldInputs::new();
            for msg in [[0x90, 60, 100], [0x90, 64, 100], [0x91, 67, 100], [0xB0, 20, 127], [0x80, 64, 0]] {
                dispatch(&msg, &mut held, &tx);
            }
            while rx.try_recv().is_some() {}
            dispatch(&[0xB0, controller, 0], &mut held, &tx);
            let (mut played, mut captured) = (Vec::new(), Vec::new());
            while let Some(ev) = rx.try_recv() {
                match ev {
                    AppEvent::MidiNoteOff { channel, pitch, .. } => played.push((channel, pitch)),
                    AppEvent::Sampler(SamplerEvent::MidiCaptured { channel, pitch, velocity: None, .. }) => {
                        captured.push((channel, pitch));
                    }
                    _ => {}
                }
            }
            assert_eq!((played, captured), (vec![(0, 60)], vec![(0, 60)]), "CC {controller}");
            let left = HeldInputs::from([(1, MidiBindInput::Note(67)), (0, MidiBindInput::ControlChange(20))]);
            assert_eq!(held, left);
        }
    }
}
