//! Launchpad のパッドで録る (`docs/plan_session_cell_recording.md` §6.3)。

use super::*;
use crate::event_midi::MidiEvent;
use crate::surface::launchpad::protocol::{self, Led, cc, palette};

const LP: &str = "LPProMK3 DAW";
/// 録れる空きパッド。
const READY: Led = Led::Rgb([24, 0, 0]);
/// 始まり待ちと終わり待ち。
const FLASH: Led = Led::Flash { base: [0; 3], color: palette::RED };
const PULSE: Led = Led::Pulse(palette::RED);

/// トラック 1・2 と、その 2 本のグループ 3 (左から 3 列目のパッド)。列は `scenes` 個。
fn pad_bench(scenes: usize) -> Bench {
    let mut b = bench(scenes);
    b.app.edit_song(|song| {
        song.tracks.push(track_with(|t| t.id = 3));
        song.ids.next_track_id = 4;
        song.tracks.iter_mut().filter(|t| t.id != 3).for_each(|t| t.parent_group_id = Some(3));
    });
    b.app.handle_event(AppEvent::Midi(MidiEvent::ControllerConnected(LP.into())));
    b
}

impl Bench {
    fn tap(&mut self, status: u8, number: u8) {
        self.app.sync_surfaces();
        for value in [100, 0] {
            let event = MidiEvent::ControllerInput { controller: LP.into(), bytes: vec![status, number, value] };
            self.app.handle_event(AppEvent::Midi(event));
        }
    }

    fn pad(&mut self, row: usize, col: usize) {
        self.tap(0x90, protocol::pad(row, col));
    }

    /// 上から `row` 段目のパッドの、左から 4 つ。
    fn leds(&mut self, row: usize) -> [Led; 4] {
        self.app.sync_surfaces();
        let sent = self.app.midi.launchpads[0].sent.as_ref().unwrap();
        [0, 1, 2, 3].map(|col| sent.leds[usize::from(protocol::pad(row, col))])
    }
}

/// 列の無い曲でも、録れるトラックの空きパッドは暗い赤で、押すと録る。待ちは赤の点滅、録音中は脈動。グループの列にも出る。
#[test]
fn empty_pads_show_and_take_a_recording() {
    let mut b = pad_bench(0);
    b.play();
    for row in [0, 7] {
        assert_eq!(b.leds(row), [READY, READY, Led::Off, Led::Off]);
    }
    b.app.handle_event(AppEvent::ToggleTrackArmed(2));
    assert_eq!(b.leds(0), [READY, Led::Off, Led::Off, Led::Off], "録音待機でないトラック");

    b.pad(1, 0);
    let id = b.take();
    assert_eq!(b.leds(1), [FLASH, Led::Off, FLASH, Led::Off], "始まり待ち");
    b.heard(id, 1);
    assert_eq!(b.leds(1), [PULSE, Led::Off, PULSE, Led::Off], "録音中");
    assert_eq!(b.leds(0), [READY, Led::Off, Led::Off, Led::Off], "ほかの段はそのまま");
    b.app.cur.recording.cell_takes.iter_mut().for_each(|t| t.pressed_at -= super::super::REPEAT_PRESS);
    b.pad(1, 0);
    assert_eq!(b.leds(1), [FLASH, Led::Off, FLASH, Led::Off], "終わり待ち");
    b.looped(id, 4);
    assert_eq!(b.leds(1)[0], Led::Pulse(palette::GREEN), "録ったセルが鳴っている");
}

/// 録っている段のシーンのボタンとグループのパッドは、列がまだ無くても、録り終えてループに移す。
#[test]
fn the_scene_button_and_the_group_pad_finish_a_take_in_a_scene_that_does_not_exist_yet() {
    for scenes in [0, 2] {
        for (what, status, number) in [("シーン", 0xB0, protocol::scene_button(1)), ("グループ", 0x90, protocol::pad(1, 2))] {
            let mut b = pad_bench(scenes);
            b.play();
            b.pad(1, 0);
            let id = b.take();
            b.heard(id, 1);
            b.sent();
            b.tap(status, number);
            assert_eq!(records(&b.sent()), [id], "{what}、列 {scenes} 個");
            assert_eq!(b.view(1, 1).map(|v| v.0), Some(TakePhase::Finishing), "{what}、列 {scenes} 個");
        }
    }
}

/// シーンが 8 つ埋まっていても、1 段下げれば次の空き列に録れる。
#[test]
fn a_full_page_of_scenes_can_scroll_down_to_the_next_empty_one() {
    let mut b = pad_bench(8);
    b.play();
    b.tap(0xB0, cc::DOWN);
    b.pad(7, 0);
    assert_eq!(b.view(1, 8), Some((TakePhase::Waiting, None)));
}
