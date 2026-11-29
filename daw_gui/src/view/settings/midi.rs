//! 設定 window の「MIDI」ページ (`docs/plan_midi_devices_launchpad.md`): 入力デバイスの ON / OFF と、
//! コントローラー (Launchpad) をセッションの操作に使うか。
//!
//! - 一覧は hub が 1 秒ごとに列挙したもの (`app.midi.devices`)。つないだ / 抜いた機器はページを開いたままでも
//!   出入りする。
//! - **チェックを替えた瞬間に効く** (「適用」ボタンは無い。オーディオのページと同じ)。保存するのは OFF だけ。

use daw_ui_core::{Edit, Ui};

use super::page::Page;
use crate::app::{AppData, AppEvent};
use crate::event_midi::MidiEvent;

pub(super) fn draw(ui: &mut Ui<'_, AppData>, pg: &mut Page<'_>) {
    let app = pg.app;
    let devices = &app.midi.devices;

    pg.heading(ui, "midi_inputs", "入力デバイス", true);
    if app.midi.hub.is_none() {
        let rect = pg.full_row();
        pg.value(ui, "midi_no_hub", rect, "MIDI 機器を開いていません", true);
    } else if devices.inputs.is_empty() {
        let rect = pg.full_row();
        pg.value(ui, "midi_no_inputs", rect, "MIDI 入力デバイスがつながっていません", true);
    }
    for input in &devices.inputs {
        let rect = pg.full_row();
        let on = !app.midi.disabled.inputs.contains(&input.name);
        let label = match &input.error {
            Some(e) if on => format!("{} — 開けませんでした ({e})", input.name),
            _ => input.name.clone(),
        };
        let name = input.name.clone();
        ui.checkbox_at(("settings_midi_input", input.name.as_str()), rect, on, &label, move |enabled| {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::Midi(MidiEvent::SetInputEnabled { name, enabled }));
            })
        });
    }
    pg.hint(
        ui,
        "midi_inputs_hint",
        "つないだ機器は自動でここに出て、最初は ON です。ON の機器の演奏はどれも同じに扱います (演奏 / 録音 / MIDI Learn)。",
    );

    pg.heading(ui, "midi_controllers", "コントローラー", false);
    if devices.controllers.is_empty() {
        let rect = pg.full_row();
        pg.value(ui, "midi_no_controllers", rect, "コントローラーはつながっていません", true);
    }
    for c in &devices.controllers {
        let rect = pg.full_row();
        let on = !app.midi.disabled.controllers.contains(&*c.id);
        // 同じ機種を 2 台つないでいたら、どちらの行かをポート名で分ける。
        let twins = devices.controllers.iter().filter(|o| o.kind == c.kind).count() > 1;
        let name = if twins { format!("{} ({})", c.kind.label(), c.id) } else { c.kind.label().to_string() };
        let label = match &c.error {
            Some(e) if on => format!("{name} をセッションの操作に使う — 開けませんでした ({e})"),
            _ => format!("{name} をセッションの操作に使う"),
        };
        let id = c.id.to_string();
        ui.checkbox_at(("settings_midi_controller", &*c.id), rect, on, &label, move |enabled| {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::Midi(MidiEvent::SetControllerEnabled { id, enabled }));
            })
        });
    }
    pg.hint(
        ui,
        "midi_controllers_hint",
        "対応しているのは Novation Launchpad Pro MK3 です。8×8 のパッドが、縦の列 = Mixer の並びのトラック、横の行 = \
         シーンに並びます。矢印で受け持つ範囲を動かせます。",
    );
}
