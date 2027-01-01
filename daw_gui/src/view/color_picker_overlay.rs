//! color_picker overlay (gui_01 #058): `color_picker_target` が `Some` の間、開いた場所
//! (header / clip / inspector swatch の rect) に picker を重ね、`picked` を対象種別ごとの
//! `Set*Color` イベントへ流す。対象は [`ColorPickerTarget`] (track / clip / automation clip /
//! section / scene)。`arrangement_view.rs` から切り出し (不変条件 9 のサイズ budget)。

use daw_ui_core::{ColorPickerStyle, Edit, Ui};
use daw_ui_renderer::Color;

use crate::app::{AppData, AppEvent, ColorPickerTarget};
use crate::event_device::DeviceEvent;
use crate::view::track_color;

/// v18 (`docs/plan_track_clip_color.md`, gui_01 #058): `color_picker_target` が
/// `Some` の間、保存した anchor (開いた場所 = header / clip / inspector swatch の
/// rect) に color_picker overlay を描画する。`picked` は live で
/// `SetTrackColor`/`SetClipColor` に流す (open 中 widget 側は `current` を無視
/// するので flicker しない)、`dismissed` で target を `None` に戻す。対象 track /
/// clip が削除された (= 現在色を引けない) ときは picker を閉じる。
pub(crate) fn render(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let (Some(target), Some(anchor)) = (app.cur.peph.color_picker_target, app.cur.peph.color_picker_anchor)
    else {
        return;
    };
    let style = ColorPickerStyle::from_palette(&app.theme.core);
    let palette = track_color::palette_colors();
    let rules = &app.ui_prefs.track_color_rules;

    // 対象の現在色を引く。対象が消えていれば picker を閉じる。
    let current: Option<Color> = match target {
        ColorPickerTarget::Track(track_id) => app
            .cur.song_doc.song()
            .track_by_id(track_id)
            .map(|t| track_color::to_renderer(track_color::effective_track_color(rules, t))),
        ColorPickerTarget::Clip(clip_ref) => app
            .cur.song_doc.song()
            .track_by_id(clip_ref.track_id)
            .and_then(|t| {
                t.clip_by_id(clip_ref.clip_id).map(|c| {
                    track_color::to_renderer(track_color::effective_clip_color(track_color::effective_track_color(rules, t), c))
                })
            }),
        ColorPickerTarget::AutomationClip(k) => app
            .cur.song_doc
            .song()
            .automation_lane_by_key(k.track, k.lane)
            .and_then(|lane| {
                lane.clip_by_id(k.clip).map(|c| {
                    track_color::to_renderer(track_color::effective_automation_clip_color(lane, c))
                })
            }),
        ColorPickerTarget::AutomationLane(k) => app
            .cur.song_doc
            .song()
            .automation_lane_by_key(k.track, k.lane)
            .map(|lane| track_color::to_renderer(track_color::effective_lane_color(lane))),
        ColorPickerTarget::Section(id) => app
            .cur.song_doc.song()
            .sections
            .iter()
            .find(|s| s.id == id)
            .map(|s| track_color::to_renderer(s.color)),
        // r.md #87: ランチャーの列。未設定のときは列見出しと同じ既定色を初期値に見せる
        // (`track_color::effective_scene_color`、トラック色と同流儀で id から導く)。
        ColorPickerTarget::Scene(id) => {
            app.cur.song_doc.song().scenes.iter().find(|s| s.id == id).map(|s| {
                track_color::to_renderer(track_color::effective_scene_color(s))
            })
        }
        // r.md #110: Parallel chain。 未設定は中立色 (text_dim) を初期値に見せる。
        ColorPickerTarget::ParallelChain(id) => app.cur.song_doc.chain_by_id(id).map(|(_, c)| {
            c.color.map_or(app.theme.core.text_dim, track_color::to_renderer)
        }),
        // Parallel 自体 (括弧の帯)。 未設定は chain と同じ中立色。
        ColorPickerTarget::Parallel(id) => app.cur.song_doc.parallel_by_id(id).map(|r| {
            r.color.map_or(app.theme.core.text_dim, track_color::to_renderer)
        }),
        // r.md #157: 未設定の箱は帯と同じ既定色 (`chord_box_fill`) を初期値に見せる。
        ColorPickerTarget::Chord(id) => app
            .cur.song_doc
            .song()
            .chord_by_id(id)
            .map(|c| crate::widgets::chord_colors::chord_box_fill(&app.theme.core, c)),
        ColorPickerTarget::TrackColorRule(id) => {
            rules.rows().iter().find(|r| r.id == id).map(|r| track_color::to_renderer(r.rule.color))
        }
    };

    let Some(current) = current else {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.close_color_picker()));
        return;
    };

    let r = ui.color_picker(("arr_color_picker", target_id_hash(target)), anchor, current, &palette, &style);
    if let Some(c) = r.picked {
        let rgb = track_color::from_renderer(c);
        ui.push_edit(Edit::mutate(move |app: &mut AppData| match target {
            ColorPickerTarget::Track(track) => {
                app.handle_event(AppEvent::SetTrackColor { track_ids: vec![track], color: Some(rgb) });
            }
            ColorPickerTarget::Clip(clip_ref) => {
                app.handle_event(AppEvent::SetClipColor { target: clip_ref, color: Some(rgb) });
            }
            ColorPickerTarget::AutomationClip(k) => {
                app.handle_event(AppEvent::SetAutomationClipColor { target: k, color: Some(rgb) });
            }
            ColorPickerTarget::AutomationLane(k) => {
                app.handle_event(AppEvent::SetAutomationLaneColor { lane: k, color: Some(rgb) });
            }
            ColorPickerTarget::Section(id) => {
                app.handle_event(AppEvent::SetSectionColor { id, color: rgb });
            }
            // r.md #87: ランチャーの列。
            ColorPickerTarget::Scene(scene_id) => {
                app.handle_event(AppEvent::Launcher(
                    crate::event_launcher::LauncherEvent::SetSceneColor { scene_id, color: rgb },
                ));
            }
            ColorPickerTarget::ParallelChain(chain_id) => {
                app.handle_event(AppEvent::Device(DeviceEvent::SetParallelChainColor { chain_id, color: Some(rgb) }));
            }
            ColorPickerTarget::Parallel(parallel_id) => {
                app.handle_event(AppEvent::Device(DeviceEvent::SetParallelColor { parallel_id, color: Some(rgb) }));
            }
            ColorPickerTarget::Chord(id) => app.set_selected_chord_color(id, Some(rgb)),
            ColorPickerTarget::TrackColorRule(id) => app.preview_track_color_rules(|r| r.set_color(id, rgb)),
        }));
    }
    if r.dismissed {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.close_color_picker()));
    }
}

/// color_picker の widget id 用に target を一意な数値へ畳む (track / clip で衝突
/// しないよう track は最上位 bit を立てる)。
fn target_id_hash(target: ColorPickerTarget) -> u64 {
    match target {
        ColorPickerTarget::Track(id) => (1u64 << 63) | id as u64,
        ColorPickerTarget::Clip(r) => ((r.track_id as u64) << 32) | r.clip_id as u64,
        // 3 つの u32 を 60 bit に畳む (同時に開く picker は 1 つなので衝突しても実害無し)。
        ColorPickerTarget::AutomationClip(k) => {
            (1u64 << 60) | ((u64::from(k.track) << 40) ^ (u64::from(k.lane) << 20) ^ u64::from(k.clip))
        }
        ColorPickerTarget::AutomationLane(k) => {
            (1u64 << 59) | (u64::from(k.track) << 32) | u64::from(k.lane)
        }
        ColorPickerTarget::Section(id) => (1u64 << 62) | id as u64,
        ColorPickerTarget::Scene(id) => (1u64 << 61) | id as u64,
        ColorPickerTarget::ParallelChain(id) => (1u64 << 58) ^ id,
        ColorPickerTarget::Parallel(id) => (1u64 << 57) ^ id,
        ColorPickerTarget::Chord(id) => (1u64 << 56) | u64::from(id),
        ColorPickerTarget::TrackColorRule(id) => (1u64 << 55) | u64::from(id),
    }
}
