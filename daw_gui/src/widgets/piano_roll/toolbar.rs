//! ピアノロールの上の帯のボタン。1 段に入らなければ、次の段へ折り返す (隠れて押せないボタンを作らない)。

use super::*;
use super::run::snap_toggle_style;
use super::view_build::TOOLBAR_H;
use crate::app::{AppData, AppEvent};
use crate::handler::note_shape::NoteShapeEvent;
use crate::note_shape::NoteShapeKind;
use crate::view::snap::SNAP_LABELS;

const PAD: f32 = 6.0;
const BUTTON_H: f32 = 18.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Item {
    Snap,
    SnapUnit,
    Quantize,
    Strum,
    Humanize,
    Fit,
    Fold,
    SnapDraw,
    Chord,
    /// 「鳴る音で確定」: 追従するトラックのクリップを開いているときだけ。
    Freeze,
    StepInput,
}

/// `(ボタン, 幅, 左の隙間)`。
fn items(freeze: bool) -> impl Iterator<Item = (Item, f32, f32)> {
    [
        (Item::Snap, 60.0, PAD),
        (Item::SnapUnit, 90.0, PAD),
        // "Quantize" = 8 字 * 12 * 0.527 = 50.6px + 余白。
        (Item::Quantize, 66.0, PAD),
        (Item::Strum, 50.0, PAD),
        (Item::Humanize, 70.0, PAD),
        (Item::Fit, 50.0, PAD),
        (Item::Fold, 50.0, PAD * 2.0),
        (Item::SnapDraw, 100.0, PAD),
        (Item::Chord, 60.0, PAD),
        (Item::Freeze, 84.0, 4.0),
        (Item::StepInput, 78.0, PAD),
    ]
    .into_iter()
    .filter(move |(item, ..)| freeze || *item != Item::Freeze)
}

/// 帯の左上を原点にした、幅 `width` の帯の中の並び。
fn place(width: f32, freeze: bool) -> Vec<(Item, Rect)> {
    let (mut x, mut row) = (0.0, 0.0);
    items(freeze)
        .map(|(item, w, gap)| {
            if x > 0.0 && x + gap + w + PAD > width {
                (x, row) = (0.0, row + 1.0);
            }
            let left = if x > 0.0 { x + gap } else { PAD };
            x = left + w;
            (item, Rect { x: left, y: row * TOOLBAR_H + (TOOLBAR_H - BUTTON_H) * 0.5, w, h: BUTTON_H })
        })
        .collect()
}

/// 幅 `width` の帯の高さ。
pub(super) fn height(app: &AppData, width: f32) -> f32 {
    place(width, app.can_freeze_shown_pitch()).last().map_or(TOOLBAR_H, |(_, r)| r.y + (TOOLBAR_H + BUTTON_H) * 0.5)
}

pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    ui.panel("pr_toolbar_bg", rect, app.theme.core.header, 0.0);
    // 帯より広いボタンの、見えない所は押せない。
    ui.with_hit_clip(rect, |ui| {
        for (item, at) in place(rect.w, app.can_freeze_shown_pitch()) {
            draw_item(app, ui, item, Rect { x: rect.x + at.x, y: rect.y + at.y, ..at });
        }
    });
}

fn open_shape(ui: &mut Ui<'_, AppData>, label: &str, anchor: Rect, kind: NoteShapeKind) {
    ui.button_at(("pr_shape", label), label, anchor, || {
        Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::NoteShape(NoteShapeEvent::Open { kind, anchor })))
    });
}

fn draw_item(app: &AppData, ui: &mut Ui<'_, AppData>, item: Item, rect: Rect) {
    let send = |ev: AppEvent| Edit::mutate(move |app: &mut AppData| app.handle_event(ev));
    let style = &snap_toggle_style(&app.theme.core);
    match item {
        Item::Snap => {
            ui.toggle_button_at("pr_snap_toggle", "Snap", rect, app.cur.view.pianoroll_snap_enabled, style, |new| {
                send(AppEvent::SetPianoRollSnapEnabled(new))
            });
        }
        Item::SnapUnit => {
            if let Some(idx) = ui.dropdown("pr_snap_unit", rect, SNAP_LABELS, app.cur.view.pianoroll_snap_choice as usize) {
                #[allow(clippy::cast_possible_truncation)]
                ui.push_edit(send(AppEvent::SetPianoRollSnapChoice(idx as u8)));
            }
        }
        // 選択ノートの始まりを左の分割へ寄せる (Ctrl+U と同じ。スナップ OFF でも選んでいる分割)。
        Item::Quantize => {
            ui.button_at("pr_quantize", "Quantize", rect, || {
                Edit::mutate(|app: &mut AppData| {
                    if let Some(grid_beats) = app.note_quantize_grid() {
                        app.handle_event(AppEvent::QuantizeSelectedNotes { grid_beats });
                    }
                })
            });
        }
        // 真下に量を決める小さなパネルを開く (`view::note_shape_panel`)。
        Item::Strum => open_shape(ui, "Strum", rect, NoteShapeKind::Strum),
        Item::Humanize => open_shape(ui, "Humanize", rect, NoteShapeKind::Humanize),
        Item::Fit => {
            ui.button_at("pr_fit", "Fit", rect, || send(AppEvent::FitPianoRollToClip));
        }
        // スケールの外の行を隠す (`docs/plan_scale.html` §4.4)。スケールの無い曲でも入れられる (見た目は変わらない)。
        Item::Fold => {
            ui.toggle_button_at("pr_fold_to_scale", "Fold", rect, app.cur.view.look.piano_roll_fold, style, |_| {
                send(AppEvent::ToggleFoldToScale)
            });
        }
        // 描くノートの音程をスケールへ寄せる (同 §5.1)。
        Item::SnapDraw => {
            ui.toggle_button_at("pr_snap_on_draw", "Snap Draw", rect, app.cur.view.snap_on_draw, style, |_| {
                send(AppEvent::ToggleSnapOnDraw)
            });
        }
        // 色分けと構成音のガイド (見方の都合なので dirty は立てない)。
        Item::Chord => {
            ui.toggle_button_at("pr_chord_guide", "Chord", rect, app.cur.view.look.piano_roll_chord_guide, style, |on| {
                Edit::mutate(move |app: &mut AppData| app.cur.view.look.piano_roll_chord_guide = on)
            });
        }
        // 選んだノートだけ (無ければ表示中のクリップの鳴るノート全部) の書いた音を、薄い枠の位置へ書き換える。
        Item::Freeze => {
            ui.toggle_button_at("pr_freeze_pitch", "鳴る音で確定", rect, false, style, |_| {
                Edit::mutate(|app: &mut AppData| app.freeze_shown_pitch())
            });
        }
        Item::StepInput => step_input::draw_toggle(app, ui, rect, style),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// どの幅でも、ボタンは重ならず、帯からはみ出さない。
    #[test]
    fn 狭ければ折り返す() {
        for freeze in [false, true] {
            assert_eq!(place(2000.0, freeze).last().unwrap().1.y, 3.0, "広ければ 1 段");
            for width in (120..900).step_by(7).map(|w| w as f32) {
                let placed = place(width, freeze);
                assert_eq!(placed.len(), if freeze { 11 } else { 10 });
                for (i, (item, r)) in placed.iter().enumerate() {
                    assert!(r.x >= PAD && r.x + r.w + PAD <= width, "{item:?} {width}");
                    assert!(placed[..i].iter().all(|(_, o)| o.y < r.y || o.x + o.w < r.x), "{item:?} {width}");
                }
            }
        }
    }
}
