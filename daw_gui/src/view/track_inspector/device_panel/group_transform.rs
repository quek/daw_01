//! 立ち絵グループの 2D affine + opacity (`docs/plan_tachie_group_transform.md` §5.5)。
//!
//! `device_panel/mod.rs` が順に呼ぶセクションの 1 つ (contract は同 mod の doc)。
use super::super::*;
use super::PanelCtx;
use crate::automation_value::automation_value_display;
use crate::event::ImageAxis;
use common::model::{GroupTransform, GroupTransformParam};

pub(super) fn draw_group_transform(app: &AppData, ui: &mut Ui<'_, AppData>, ctx: PanelCtx) -> f32 {
    let mut y = ctx.y;
    let device_id = ctx.device_id;
    // ---- Group Transform section (`docs/plan_tachie_group_transform.md` §5.5) --
    // cursor track が visual group のとき、立ち絵全体の 2D affine + opacity を
    // 数値編集 + per-param「A」automate トグルで expose。image inspector と同
    // idiom (ラベル左・値右の欄 + A 列)。group は表示 clip を持たないので clip 選択ではなく track 選択が
    // トリガ（§5.5）。純 audio バスには出ない（§5.6 group_has_visual_content）。見出しは描かない (行の名前と同じ)。
    if let Some((track_id, gt)) = app.inspector_group_transform(device_id) {
        let c = ctx.cols();
        // 変調の持ち主 (このグループのトラック) はパネルにつき 1 回だけ解決する。
        let owner = crate::view::native_device::ParamOwner::resolve(app.cur.song_doc.song(), track_id);

        let locked = app.ui_prefs.aspect_locked;
        for param in GroupTransformParam::ALL {
            use GroupTransformParam as G;
            let g_target = AutomationTarget::GroupTransform(param);
            let display = automation_value_display(&g_target, None);
            let shown = |t: &GroupTransform| (display.to_display)(f64::from(t.param(param)));
            let value = shown(&gt);
            let (sensitivity, label) = match param {
                G::X => (0.004, vocab::FIELD_X),
                G::Y => (0.004, vocab::FIELD_Y),
                G::Rotation => (1.0, vocab::FIELD_ROTATION),
                G::ScaleX => (0.01, vocab::FIELD_SCALE_X),
                G::ScaleY => (0.01, vocab::FIELD_SCALE_Y),
                G::AnchorX => (0.004, vocab::FIELD_ANCHOR_X),
                G::AnchorY => (0.004, vocab::FIELD_ANCHOR_Y),
                G::Opacity => (0.004, vocab::FIELD_OPACITY),
            };
            // 位置のずれは、レーンの目盛の外へも置ける。
            let range = (!matches!(param, G::X | G::Y)).then_some(display.range);
            form::label(ui, app, (device_id, param, "group_label"), label, &c, y);
            let style = ScrubableNumberStyle { sensitivity, range, ..scrub_style(&app.theme) };
            // per-control modulation (docs/plan_modulation_routing_redesign.md §6):
            // 立ち絵を音でドラッグ変調する Bitwig 流。全 8 param を対象 (Rotation は
            // deg↔rad、ScaleX/Y は log space を `build_mod` が到達値ベースで吸収)。
            let g_domain = if matches!(param, G::Rotation) {
                mod_widget::PLAIN_ROTATION
            } else {
                mod_widget::PLAIN_IDENT
            };
            let g_mod_build = owner.map(|o| build_mod(app, g_target.clone(), value, g_domain, o));
            let g_modulation = g_mod_build.as_ref().map(|m| m.modulation());
            let resp = ui.scrubable_number_at(
                (device_id, param, "group_scrub"),
                c.value(y),
                value,
                shown(&GroupTransform::default()),
                display.format,
                &style,
                move |v| set_group_field_edit(track_id, param, (display.from_display)(v) as f32, locked),
                None,
                g_modulation,
            );
            // modulation depth ドラッグの falling edge で host 再同期 (audio target の
            // depth 反映用。visual group transform は compose が即読みするので視覚は即時)。
            mod_widget::push_mod_depth_bracket(
                ui,
                app,
                crate::app::ParamSurface::Rack,
                track_id,
                &g_target,
                resp.mod_dragging,
            );
            // drag / text 編集を undo 1 step に bracket
            // (`view::scrub_gesture` が寿命ごと持つ 1 本、所有者は Transform device の Par)。
            crate::view::scrub_gesture::push(
                ui,
                app,
                crate::app::ScrubGesture::GroupTransform { device_id, param },
                resp.dragging || resp.editing_text,
            );
            form::auto_toggle(ui, app, (device_id, param, "group_auto"), &c, y, track_id, g_target);
            y += layout::FORM_ROW_PITCH;
            if param == G::ScaleY {
                // 元の比率 = 拡大 X と Y が同じ。X に揃える。
                y = form::aspect_row(ui, app, (device_id, "group"), &c, y, || {
                    set_group_field_edit(track_id, G::ScaleY, gt.scale_x, false)
                });
            }
        }
    }
    y
}

/// group transform の 1 param 値変更 `Edit` (`value` は model の単位)。
/// `locked` なら拡大 X と Y は比率を保って一緒に変わる。
fn set_group_field_edit(track_id: u32, param: GroupTransformParam, value: f32, locked: bool) -> Edit<AppData> {
    use GroupTransformParam as G;
    let axis = match param {
        G::ScaleX if locked => Some(ImageAxis::Width),
        G::ScaleY if locked => Some(ImageAxis::Height),
        _ => None,
    };
    Edit::mutate(move |app: &mut AppData| {
        app.handle_event(match axis {
            Some(axis) => AppEvent::ScaleGroupTransform { track_id, axis, value },
            None => AppEvent::SetGroupTransformField { track_id, param, value },
        });
    })
}
