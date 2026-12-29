//! 実物の Launchpad Pro MK3 の検査 (`#[ignore]`。つないでいるときだけ名指しで回す):
//!
//! ```text
//! cargo test -p daw_gui --features script --test real -- --ignored real_launchpad --nocapture
//! ```
//!
//! daw_gui は起動しない。hub と同じ振り分け (`midi::ports::plan`) で DAW 用のポートを見つけ、つないだときに送る
//! もの (`ControllerKind::init_messages`) を送って、本体が **Session の画面 (layout 0) になった** と知らせてくるか
//! を見る (Programmer's Reference p.7「view が替わると select layout を送る」)。LED も 1 度送るので、
//! 回している間は 8×8 が左から虹色に点き、最後に Standalone へ戻る。

use std::sync::mpsc;
use std::time::{Duration, Instant};

use daw_gui::midi::ports;
use daw_gui::surface::launchpad::protocol::{self, Frame, Input, LED_COUNT, Led};
use midir::{Ignore, MidiInput, MidiOutput};

fn names_in(input: &MidiInput) -> Vec<String> {
    input.ports().iter().map(|p| input.port_name(p).unwrap_or_default()).collect()
}

#[test]
#[ignore = "実物の Launchpad Pro MK3 が要る"]
fn launchpad_pro_mk3_enters_daw_session_mode() {
    let mut input = MidiInput::new("daw_01-test").expect("MidiInput");
    input.ignore(Ignore::None);
    let output = MidiOutput::new("daw_01-test").expect("MidiOutput");
    let in_names = names_in(&input);
    let out_names: Vec<String> = output.ports().iter().map(|p| output.port_name(p).unwrap_or_default()).collect();
    let plan = ports::plan(&in_names, &out_names);
    println!("inputs: {:?}\ncontrollers: {:?}", plan.inputs, plan.controllers);
    let c = plan.controllers.first().expect("Launchpad Pro MK3 の DAW ポートが見つからない (つないでいるか)");

    let in_port = input.ports()[ports::unique_names(&in_names).iter().position(|n| *n == c.name).unwrap()].clone();
    let unique_out = ports::unique_names(&out_names);
    let out_port = output.ports()[unique_out.iter().position(|n| *n == c.name).unwrap()].clone();

    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let _conn_in = input
        .connect(&in_port, "daw_01-test-in", move |_, msg, ()| {
            let _ = tx.send(msg.to_vec());
        }, ())
        .expect("open DAW input");
    let mut out = output.connect(&out_port, "daw_01-test-out").expect("open DAW output");

    for m in c.kind.init_messages() {
        out.send(&m).expect("send init");
    }
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut layout = None;
    while Instant::now() < deadline {
        if let Ok(msg) = rx.recv_timeout(Duration::from_millis(50)) {
            println!("<- {msg:02X?}");
            if let Some(Input::Layout(l)) = protocol::parse(&msg) {
                layout = Some(l);
                break;
            }
        }
    }

    // 8×8 を左から虹色に (RGB の SysEx)、右下だけ緑の脈動、その左を点滅。
    let mut frame: Frame = [Led::Off; LED_COUNT];
    for row in 0..8 {
        for col in 0..8 {
            let hue = col as f32 / 8.0;
            let rgb = [
                (127.0 * (1.0 - hue)) as u8,
                (127.0 * (1.0 - (hue - 0.5).abs() * 2.0)) as u8,
                (127.0 * hue) as u8,
            ];
            frame[usize::from(protocol::pad(row, col))] = Led::Rgb(rgb);
        }
    }
    frame[usize::from(protocol::pad(7, 7))] = Led::Pulse(protocol::palette::GREEN);
    frame[usize::from(protocol::pad(7, 6))] = Led::Flash { base: [127, 0, 0], color: protocol::palette::GREEN };
    for m in protocol::diff_messages(None, &frame) {
        out.send(&m).expect("send LED");
    }
    std::thread::sleep(Duration::from_secs(3));
    for m in c.kind.exit_messages() {
        out.send(&m).expect("send exit");
    }
    assert_eq!(layout, Some(0), "DAW モードに入れて Session を選んだのに、本体が Session の画面を知らせてこない");
}
