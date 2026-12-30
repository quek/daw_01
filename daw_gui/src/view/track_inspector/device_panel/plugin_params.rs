//! 埋め込み GUI を持たない plugin の「Par」インライン param パネル。
//!
//! `device_panel/mod.rs` が順に呼ぶセクションの 1 つ (contract は同 mod の doc)。
use super::super::*;
use super::PanelCtx;
use crate::event_device::DeviceEvent;
use crate::state::param_texts::TextSite;
use daw_ui_core::SpelledValue;

pub(super) fn draw_plugin_params(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: PanelCtx) -> f32 {
    let mut y = ctx.y;
    // ---- Plugin param panel -----------------------------------
    // 埋め込み GUI を持たない plugin (VOICEVOX builtin / GUI 無し CLAP・VST3) の
    // チェーン行「Par」ボタンで開閉。 汎用 plugin は param を scrubable_number で実レンジ編集する。
    // 値の持ち主は、内蔵なら device、外部 plugin なら PluginParam lane の default_value (`set_plugin_param`)。
    // plugin 名の見出しは描かない (行の名前と同じ)。
    if let Some(view) = app.inspector_plugin_params(ctx.device_id) {
        let device_id = view.device_id;
        let track_id = view.track_id;
        // 変調の持ち主 (device を持つトラック) はパネルにつき 1 回だけ解決し、全行で使い回す。
        let owner = crate::view::native_device::ParamOwner::resolve(app.cur.song_doc.song(), track_id);
        // 汎用 param 行 (ラベル左・値右の欄、scrubable_number で実レンジ + per-control 変調)。
        let c = ctx.cols();
        // 行は param 表の全 param ぶんある (数万の実例)。**見えている行だけ** 描き、高さは全行ぶん消費する
        // (Rack の行高 / インスペクタの content 高は変わらない、`Ui::visible_rows`)。
        let pitch = layout::FORM_ROW_PITCH;
        let rows_top = y;
        let visible = ui.visible_rows(rows_top, pitch, view.params.len());
        #[allow(clippy::cast_precision_loss)]
        let rows_end = rows_top + view.params.len() as f32 * pitch;
        for (i, row) in view.params.iter().enumerate().take(visible.end).skip(visible.start) {
            #[allow(clippy::cast_precision_loss)]
            let y = rows_top + i as f32 * pitch;
            // param 名はプラグイン由来で長さ上限が無い。ラベル列の幅で切る (値の欄に覆われて途中で消えない)。
            form::label(ui, app, (device_id, i, "pp_name"), &row.name, &c, y);
            let target = AutomationTarget::PluginParam {
                device_id,
                param_id: row.id,
                legacy_device_index: None,
            };
            let text = app.spelled(&target, row.value_real, TextSite::Base);
            if row.readonly {
                // 編集不可 param は現値をラベル表示するだけ。
                let txt = text.map_or_else(|| format!("{:.3}", row.value_real), |t| t.to_string());
                form::value_text(ui, app, (device_id, i, "pp_ro"), &txt, &c, y);
                continue;
            }
            let (min, max) = (row.min, row.max);
            #[allow(clippy::cast_possible_truncation)]
            let sens = (((max - min) / 220.0).max(0.0001)) as f32;
            let display = app.value_display(&target);
            let style = ScrubableNumberStyle {
                sensitivity: sens,
                range: Some((min, max)),
                unit: display.unit,
                ..scrub_style(&app.theme)
            };
            // 表示値 = レーンの値 (実値)。
            let domain = crate::app::ModControlDomain::Plain { to_model: |v| v, to_display: |v| v };
            let mod_build = owner.map(|o| build_mod(app, target.clone(), row.value_real, domain, o));
            let modulation = mod_build.as_ref().map(|m| m.modulation());
            let param_id = row.id;
            // 段が整数とは限らない (VST3 は 0..=1 を刻む)。
            let fmt = if row.stepped && row.value_real.fract() == 0.0 {
                ScrubableNumberFormat::Decimal(0)
            } else {
                display.format
            };
            let on_text = crate::view::automation_value_input::typed_param_edit(&target);
            let spelled = text.as_deref().map(|text| SpelledValue { text, on_text: &on_text });
            let resp = ui.scrubable_spelled_at(
                (device_id, i, "pp_scrub"),
                c.value(y),
                row.value_real,
                row.default_real,
                fmt,
                &style,
                move |v| set_plugin_param_edit(device_id, param_id, v),
                None,
                modulation,
                spelled,
            );
            // drag / text 編集 stroke を undo 1 step に bracket (`SetPluginParam` は
            // per-frame 非 undoable)。 確定値の host push は不要: scrub 中の edit_song が
            // bump した epoch を runner の frame flush が per-frame で LoadSong する
            // (sync 一本化)。 bracket の実装は inspector 共通の 1 本を通す。
            let scrub_key = crate::app::InspectorScrubField::PluginParam { device_id, param_id };
            super::super::push_scrub_bracket(
                ui,
                app,
                scrub_key,
                resp.dragging || resp.editing_text,
            );
            // オートメーションの録音 (Touch / Latch / Write) に「いま掴んでいる」を伝える。録音中の engine は、値を自分で
            // 持つ plugin へはレーンの値を送らない (plugin の窓での操作を上書きしない) ので、そちらでは録らない。
            if view.song_owns_values {
                crate::view::param_gesture::push_param_gesture(
                    ui,
                    app,
                    crate::app::ParamSurface::Rack,
                    track_id,
                    target.clone(),
                    resp.dragging,
                );
            }
            // 変調 depth ドラッグの falling edge で host 再同期。
            mod_widget::push_mod_depth_bracket(
                ui,
                app,
                crate::app::ParamSurface::Rack,
                track_id,
                &target,
                resp.mod_dragging,
            );
        }
        y = rows_end;
    }
    y
}

/// パラメータ 1 本の値変更 `Edit` (スクラブ / 数値入力の途中経過)。
/// `SetPluginParam` は per-frame 非 undoable で、 stroke の bracket は呼び出し側が持つ。
fn set_plugin_param_edit(device_id: u64, param_id: u32, value_real: f64) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Device(DeviceEvent::SetPluginParam { device_id, param_id, value_real }));
    })
}
