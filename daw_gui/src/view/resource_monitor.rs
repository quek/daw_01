//! resource monitor 詳細パネル (r.md #3): status bar クリックで開閉する floating window。 全体指標
//! (DSP / system CPU / FPS / メモリ / xrun / buffer) + トラック別・プラグイン別の CPU 内訳。
//!
//! 編集履歴 window と同じ **true-floating** (`Ui::reserve_floating_region` / `Ui::with_floating_region`):
//! 開いたまま背後を操作できる。 幅は固定、 高さは内容で決まり、 タイトルバードラッグで移動、 位置は app_config。
//! 閉じるのは ✕ / Esc / status bar のもう 1 度のクリック。

use daw_ui_core::{DragKind, Edit, Ui};
use daw_ui_renderer::{Color, Rect};
use crate::theme::Theme;

use crate::app::{resolve_plugin_name, AppData, AppEvent};
use crate::view::floating_window::{self, PANEL_TOP, TITLE_H};

const ROW_H: f32 = 18.0;
const PANEL_W: f32 = 360.0;
/// タイトルバー右端のボタン (Clear xr / ✕) の領域の幅。
const TITLE_BUTTONS_W: f32 = 100.0;
/// floating window としての id (`reserve_floating_region` / `with_floating_region` の対)。
const REGION_ID: &str = "resource_panel";

/// DSP / CPU load (0..1) を緑→黄→赤で色分け。 閾値は `metrics_bridge` の SSoT、
/// 色は meter ramp (色相固定・明度可変) の SSoT。
///
/// ステータスバーの常駐バッジ (`view::status_bar`) もこの 1 実装を呼ぶ
/// (旧実装は status_bar 側に 1 文字違わない複製があった)。
#[must_use]
pub fn load_color(theme: &Theme, load: f32) -> Color {
    if load >= common::metrics_bridge::LOAD_DANGER {
        theme.core.meter_red
    } else if load >= common::metrics_bridge::LOAD_WARN {
        theme.core.meter_yellow
    } else {
        theme.core.meter_green
    }
}

/// 内容 (全体指標 + track/plugin 行数) から大きさを決め、 保存位置 (未配置なら右上) に置く。
/// reserve / draw の両方が同じ基準として使う。
fn panel_rect(app: &AppData, screen: Rect) -> Rect {
    let n_tracks = app.cur.song_doc.song().tracks.len();
    let n_plugins: usize = app
        .cur.song_doc.song()
        .tracks
        .iter()
        .map(|t| {
            t.plugins()
                .filter(|d| app.cur.pipc.loaded_devices.contains_key(&d.id))
                .count()
        })
        .sum();
    let header_h = 28.0;
    let overall_h = ROW_H * 4.0;
    let list_h = ROW_H * (n_tracks + n_plugins) as f32;
    let ph = (header_h + overall_h + 16.0 + list_h + 12.0).min(screen.h - PANEL_TOP - 16.0);
    let [x, y] = app.ui_prefs.resource_panel_pos.unwrap_or([screen.x + screen.w - PANEL_W - 16.0, PANEL_TOP]);
    floating_window::clamp_to_screen(Rect { x, y, w: PANEL_W, h: ph }, screen, PANEL_W, ph)
}

/// build_root の **背景 widget 描画より前** に呼ぶ (pointer の占有予約)。
pub fn reserve(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    if app.ui_ephemeral.resource_panel_open {
        ui.reserve_floating_region(REGION_ID, panel_rect(app, screen));
    }
}

/// build_root の **末尾近く** (背景描画の後 = z-order 最前面) に呼ぶ。
pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    if app.ui_ephemeral.resource_panel_open {
        ui.with_floating_region(REGION_ID, |ui| draw_window(app, ui, screen));
    }
}

fn draw_window(app: &AppData, ui: &mut Ui<'_, AppData>, screen: Rect) {
    let committed = panel_rect(app, screen);
    let mut rect = committed;
    // ---- タイトルバードラッグ = 移動 (右のボタンの領域は除外) ----
    let title_drag = Rect { w: PANEL_W - TITLE_BUTTONS_W, h: TITLE_H, ..committed };
    if let Some(d) = ui.take_drag_in_rect("resmon_move", title_drag) {
        let moved = Rect { x: committed.x + d.delta.0, y: committed.y + d.delta.1, ..committed };
        rect = floating_window::clamp_to_screen(moved, screen, committed.w, committed.h);
        if matches!(d.kind, DragKind::Released) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.ui_prefs.resource_panel_pos = Some([rect.x, rect.y]);
                app.persist_app_config();
            }));
        }
    }
    draw_contents(app, ui, rect);
}

/// ラベル + load バー (幅 = load、 色 = `load_color`) + % 数値の 1 行。
/// バーの溝はパネル面に彫り込む窪みなので `inset_bg`、 文字は溝ではなく
/// パネル面の上に乗るのでテーマ従属の `text` / `text_dim`。
fn load_row(
    theme: &Theme,
    ui: &mut Ui<'_, AppData>,
    id: &str,
    label: &str,
    indent: f32,
    load: f32,
    row: Rect,
) {
    let p = &theme.core;
    let text_y = row.y + (row.h - 11.0) * 0.5;
    ui.label_at((id, 0u8), label, row.x + indent, text_y, 11.0, p.text);
    let bar_x = row.x + row.w * 0.46;
    let bar_w = row.w * 0.40;
    let bar_h = 8.0;
    let bar_y = row.y + (row.h - bar_h) * 0.5;
    ui.panel(
        (id, 1u8),
        Rect { x: bar_x, y: bar_y, w: bar_w, h: bar_h },
        p.inset_bg,
        2.0,
    );
    let fill_w = bar_w * load.clamp(0.0, 1.0);
    if fill_w > 0.0 {
        ui.panel(
            (id, 2u8),
            Rect { x: bar_x, y: bar_y, w: fill_w, h: bar_h },
            load_color(theme, load),
            2.0,
        );
    }
    ui.label_at(
        (id, 3u8),
        &format!("{:>3.0}%", (load * 100.0).min(999.0)),
        bar_x + bar_w + 6.0,
        text_y,
        11.0,
        p.text_dim,
    );
}

fn draw_contents(app: &AppData, ui: &mut Ui<'_, AppData>, panel: Rect) {
    let p = &app.theme.core;
    let m = &app.ipc.metrics;
    let px = panel.x;
    let py = panel.y;
    let ph = panel.h;
    let cw = PANEL_W - 16.0;

    // buffer period (μs) = per-track/plugin の処理時間 → load% の分母。
    let period_us = if m.sample_rate > 0 {
        m.buffer_frames as f32 / m.sample_rate as f32 * 1_000_000.0
    } else {
        0.0
    };
    let load_of = |us: u32| if period_us > 0.0 { us as f32 / period_us } else { 0.0 };
    // per-plugin 計測は instance token キー (poller が plugin host の計測面から読んで届ける。枠の割り当て /
    // 解放は plugin host が instance の寿命で行うので、GUI は読むだけ)。
    let plugin_us = |pid: u64| {
        app.cur
            .pipc
            .loaded_devices
            .get(&pid)
            .and_then(|d| app.ipc.plugin_us.get(&d.token))
            .copied()
            .unwrap_or(0)
    };

    // パネル背景 + タイトルバー。
    ui.panel("resmon_panel_bg", panel, p.panel, 6.0);
    ui.panel(
        "resmon_titlebar",
        Rect { x: px, y: py, w: PANEL_W, h: TITLE_H },
        p.header,
        6.0,
    );
    ui.label_at("resmon_title", "Performance", px + 12.0, py + 7.0, 13.0, p.text);
    // xrun カウンタをリセットするボタン (Ardour / Cubase の reset xruns に相当)。
    ui.button_at(
        "resmon_clear_xrun",
        "Clear xr",
        Rect { x: px + PANEL_W - 96.0, y: py + 4.0, w: 62.0, h: 18.0 },
        || {
            Edit::mutate(|app: &mut AppData| {
                if let Some(mb) = &app.ipc.shm.metrics {
                    mb.reset_xrun();
                }
                // 即時反映 (次の poll tick で bridge の 0 を読み直す)。
                app.ipc.metrics.xrun_count = 0;
            })
        },
    );
    ui.button_at(
        "resmon_close",
        "\u{2715}",
        Rect { x: px + PANEL_W - 28.0, y: py + 4.0, w: 22.0, h: 18.0 },
        || Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::ToggleResourcePanel)),
    );

    let mut y = py + 28.0;
    let row = |y: f32| Rect { x: px + 8.0, y, w: cw, h: ROW_H };

    // ---- 全体指標 ----
    load_row(
        &app.theme,
        ui,
        "resmon_o_dsp",
        &format!("DSP peak (avg {:>3.0}%)", m.dsp_load_avg * 100.0),
        0.0,
        m.dsp_load_peak,
        row(y),
    );
    y += ROW_H;
    load_row(&app.theme, ui, "resmon_o_cpu", "System CPU", 0.0, m.system_cpu / 100.0, row(y));
    y += ROW_H;
    ui.label_at(
        "resmon_o_fps",
        &format!("FPS {:.0}     RAM {:.0} MB", m.fps, m.memory_mb),
        px + 12.0,
        y + 3.0,
        11.0,
        p.text,
    );
    y += ROW_H;
    let latency_ms = if m.sample_rate > 0 {
        m.buffer_frames as f32 / m.sample_rate as f32 * 1000.0
    } else {
        0.0
    };
    ui.label_at(
        "resmon_o_buf",
        &format!(
            "xrun {}   buffer {} @ {} Hz  ({latency_ms:.1} ms)",
            m.xrun_count, m.buffer_frames, m.sample_rate
        ),
        px + 12.0,
        y + 3.0,
        11.0,
        if m.xrun_count > 0 {
            app.theme.daw.record
        } else {
            p.text_dim
        },
    );
    y += ROW_H;
    // グラフの内訳 (`daw_audio::graph::profile`)。DSP load が高いときに、それが
    // **グラフ自身の仕事**なのか **plugin_host の完了待ち**なのかはここでしか分からない
    // (直す場所が違う)。`x` は実効並列度 (同時に手の中にいた runner の平均)。
    let g = &m.graph;
    let per_buffer_ms = |ns: u64| {
        if g.buffers == 0 { 0.0 } else { ns as f64 / g.buffers as f64 / 1e6 }
    };
    ui.label_at(
        "resmon_o_graph",
        &format!(
            "callback {:.2} ms  自分 {:.2}  plugin 待ち {:.1}  並列 {:.1}x",
            per_buffer_ms(g.wall_ns),
            per_buffer_ms(g.engine_ns()),
            per_buffer_ms(g.dispatch_ns),
            g.concurrency(period_us / 1e6),
        ),
        px + 12.0,
        y + 3.0,
        11.0,
        p.text_dim,
    );
    y += ROW_H + 8.0;

    ui.panel(
        "resmon_sep",
        Rect { x: px + 8.0, y, w: cw, h: 1.0 },
        p.border,
        0.0,
    );
    y += 8.0;

    // ---- トラック別 / プラグイン別 CPU 内訳 ----
    let bottom = py + ph - ROW_H;
    'tracks: for (track_idx, track) in app.cur.song_doc.song().tracks.iter().enumerate() {
        // host に実体がある device (= `loaded_devices` に居る) だけを出す。
        // device_id そのものが計測キーなので、 chain 順との対応づけは要らない。
        let loaded: Vec<&common::model::PluginInstance> = track
            .plugins()
            .filter(|d| app.cur.pipc.loaded_devices.contains_key(&d.id))
            .collect();
        let track_us: u32 = loaded.iter().map(|d| plugin_us(d.id)).sum();
        load_row(
            &app.theme,
            ui,
            &format!("resmon_tr_{}", track.id),
            &track.display_name(track_idx),
            0.0,
            load_of(track_us),
            row(y),
        );
        y += ROW_H;
        for device in loaded {
            if y > bottom {
                break 'tracks; // パネル下端を超えたら打ち切り。
            }
            let name = resolve_plugin_name(&app.ipc.plugin_db, device);
            load_row(
                &app.theme,
                ui,
                &format!("resmon_pl_{}", device.id),
                &name,
                14.0,
                load_of(plugin_us(device.id)),
                row(y),
            );
            y += ROW_H;
        }
        if y > bottom {
            break;
        }
    }
}
