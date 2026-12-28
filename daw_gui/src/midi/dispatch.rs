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

/// 入力が閉じた (抜いた / OFF にした)。押したままのものは、もう離しが届かないので、ここで離す。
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
                AppEvent::MidiNoteOff { channel, pitch }
            } else {
                held.insert((channel, MidiBindInput::Note(pitch)));
                AppEvent::MidiNoteOn { channel, pitch, velocity }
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
            let _ = proxy.send_event(AppEvent::MidiNoteOff { channel, pitch });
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
            // CC 120 / 123 は「全ノート消音」。MIDI Capture の押しっぱなしも閉じる。
            if controller == 120 || controller == 123 {
                let _ = proxy.send_event(AppEvent::Sampler(SamplerEvent::MidiAllNotesOff {
                    at_ns: crate::state::sampler::wall_clock_ns(),
                    channel,
                }));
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
