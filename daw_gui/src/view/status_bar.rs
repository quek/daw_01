//! 画面下端のステータスバー: ファイルパス / MIDI 入力 / status_message +
//! resource monitor (r.md #3) の常駐メーター (DSP / CPU / FPS / xrun)。

use daw_ui_core::{Edit, ToggleButtonStyle, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::event_browser::BrowserEvent;
use crate::view::resource_monitor::load_color;

/// 常駐リソースメーターのバッジ幅。 左側テキストの clip 幅を先に決めるため、
/// 描画側とここで同じ値を使う (定数 1 つを共有 = 値の二重化を作らない)。
const RESMON_BADGE_W: f32 = 248.0;
/// 読み込み待ちの Bounce / Glue の「キャンセル」ボタン幅。
const RENDER_WAIT_CANCEL_W: f32 = 72.0;

pub fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) {
    // ステータスバーはクロームのバー類 (= transport / menu bar と同じ層)。
    // 上に乗る文字はこの面 (パレット自身のクローム) の上なのでテーマ従属の
    // `text` / `text_dim` でよい (極性固定インクは不要)。
    let p = &app.theme.core;
    ui.panel("status_bg", area, p.header, 0.0);

    let pad = 12.0;
    let line_y = area.y + (area.h - 11.0) * 0.5;

    // 画面ごとの書き出しには、フォルダの場所 (ユーザー名が入りうる) と操作の通知、この機械の負荷を映さない。
    let capturing = app.ui_ephemeral.capturing_screen;
    let meters = app.ui_prefs.resource_monitor_enabled && !capturing;

    // 左側テキストが使える右端。 常駐メーターが出ているならその手前まで
    // (下の描画より先に決めておく — 待受表示と MIDI/file 行の両方を clip したい)。
    let meters_left = if meters {
        area.x + area.w - RESMON_BADGE_W - pad - 8.0
    } else {
        area.x + area.w - pad
    };

    // ----- 変調ソースの待受表示 (r.md #78) -----
    // ◉ 中は「次に触ったツマミ」に繋がるので、 待受中であることが常に見えて
    // いなければ事故になる。 ラックの ◉ ボタンはカーソルトラック所有のソース
    // しか出ないため、 トラックを移ると消える = 唯一の表示にできない。
    //
    // ソース色は暗いテーマ前提のパレットなので、 **文字には使わない**。
    // 色は小さなチップ (塗り矩形) だけに載せ、 文字はテーマの `text` に固定する
    // (明/暗どちらの背景でも読める)。
    let mut left_x = draw_browser_button(app, ui, area);
    if let Some((color, name)) = app.armed_mod_source_label() {
        let chip = 10.0;
        ui.panel(
            "status_mod_arm_chip",
            Rect { x: left_x, y: area.y + (area.h - chip) * 0.5, w: chip, h: chip },
            crate::view::track_color::to_renderer(color),
            2.0,
        );
        left_x += chip + 6.0;
        let text = format!("{name} 待受中 \u{2014} 触ったツマミに繋がります (Esc で解除)");
        // 幅は「実測」と「メーターまでの残り」の小さい方。 素の label_at は clip も
        // 省略もしないので、 狭い窓では常駐メーターに重なって双方読めなくなる。
        let w = ui.measure_text(&text, 11.0).min((meters_left - left_x).max(0.0));
        ui.label_at_clipped(
            "status_mod_arm",
            &text,
            Rect { x: left_x, y: line_y, w, h: 11.0 * 1.2 },
            11.0,
            p.text,
        );
        // 続く MIDI / file 行を待受表示の右へずらす (重ねない)。
        left_x += w + 16.0;
    }
    left_x = draw_render_wait(app, ui, area, left_x, meters_left, line_y);

    let midi = app.midi.devices.input_label();
    let left = format!(
        "MIDI: {} \u{2502} file: {}",
        if midi.is_empty() { "(none)" } else { midi.as_str() },
        app.cur.song_doc.file_path
            .as_ref()
            .map(|path| match path.file_name() {
                Some(name) if capturing => name.to_string_lossy().into_owned(),
                _ => path.display().to_string(),
            })
            .unwrap_or_else(|| "(unsaved)".to_string()),
    );
    // 旧 dim グレーはコントラスト不足だったため primary (= 他 view と同じ
    // body text) に統一。MIDI/file ラベルの可読性を上げる。
    // 待受表示が出ると開始位置が右へずれるので、 常駐メーターの手前で切る
    // (長いファイルパスがメーターに重なるのを防ぐ)。
    //
    // 幅の配分: MIDI/file 行は実測幅、 status_message はその直後から常駐メーター
    // まで。 旧実装は message を窓幅の 55% 固定位置から出していたので、 file 行と
    // の間に大きな空白が残る一方で message の右端がメーターに切られて読めなかった
    // (ユーザー報告)。 両方が入らないときは message に残り幅の半分を必ず残し、
    // file 行を省略記号で切る (message は操作の結果 = 今読む必要がある側)。
    let avail = (meters_left - left_x).max(0.0);
    let gap = 16.0;
    let message = if capturing { "" } else { app.ui_ephemeral.status_message.as_str() };
    let left_w_natural = ui.measure_text(&left, 11.0);
    let left_w = if message.is_empty() {
        left_w_natural.min(avail)
    } else {
        let msg_w_natural = ui.measure_text(message, 11.0);
        let msg_reserve = msg_w_natural.min(avail * 0.5);
        left_w_natural.min((avail - gap - msg_reserve).max(0.0))
    };
    ui.label_at_clipped(
        "status_left",
        &left,
        Rect { x: left_x, y: line_y, w: left_w, h: 11.0 * 1.2 },
        11.0,
        p.text,
    );
    let message_x = left_x + left_w + gap;

    // ----- 常駐リソースメーター (r.md #3) -----
    // 右端に DSP load (peak) / system CPU / FPS / xrun を色付きで常駐表示し、
    // クリックで詳細パネルを開閉する。 app_config で on/off (デフォルト on)。
    // 右端は上で決めた `meters_left` と同じ (同じ値を 2 度計算しない)。
    let left_limit = meters_left;
    if meters {
        let m = &app.ipc.metrics;
        let badge_w = RESMON_BADGE_W;
        let badge_x = area.x + area.w - badge_w - pad;
        let badge_y = area.y + 3.0;
        let badge_h = area.h - 6.0;
        // バッジを 2 領域に分ける。 左 (DSP/CPU/FPS) = クリックで詳細パネル開閉、
        // 右 (xrun) = クリックで xrun カウンタをクリア (パネルを開かずに直接)。
        // 背景の薄いボタン面が「クリックできる」アフォーダンスを兼ねる。
        let main_w = 170.0;
        ui.button_at(
            "resmon_badge",
            "",
            Rect { x: badge_x, y: badge_y, w: main_w, h: badge_h },
            || Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::ToggleResourcePanel)),
        );
        ui.button_at(
            "resmon_xrun_clear",
            "",
            Rect { x: badge_x + main_w, y: badge_y, w: badge_w - main_w, h: badge_h },
            || {
                Edit::mutate(|app: &mut AppData| {
                    if let Some(mb) = &app.ipc.shm.metrics {
                        mb.reset_xrun();
                    }
                    app.ipc.metrics.xrun_count = 0;
                })
            },
        );
        // button 面の上に色分けラベルを重ねる (描画順 = 後勝ちで前面)。
        let mut mx = badge_x + 8.0;
        ui.label_at(
            "resmon_dsp",
            &format!("DSP {:>3.0}%", (m.dsp_load_peak * 100.0).min(999.0)),
            mx,
            line_y,
            11.0,
            load_color(&app.theme, m.dsp_load_peak),
        );
        mx += 62.0;
        ui.label_at(
            "resmon_cpu",
            &format!("CPU {:>3.0}%", m.system_cpu.min(999.0)),
            mx,
            line_y,
            11.0,
            load_color(&app.theme, m.system_cpu / 100.0),
        );
        mx += 62.0;
        ui.label_at(
            "resmon_fps",
            &format!("{:>2.0}fps", m.fps.min(999.0)),
            mx,
            line_y,
            11.0,
            p.text,
        );
        mx += 46.0;
        ui.label_at(
            "resmon_xrun",
            &format!("xr {}", m.xrun_count.min(9999)),
            mx,
            line_y,
            11.0,
            if m.xrun_count > 0 {
                app.theme.daw.record
            } else {
                p.text_dim
            },
        );
        debug_assert!(
            (left_limit - (badge_x - 8.0)).abs() < 0.01,
            "meters_left と badge 実配置がずれている (幅の定数が二重化した)"
        );
    }

    if !message.is_empty() {
        // メーターと被らない **幅** で status_message を出す。 旧実装は開始位置
        // だけを見て label_at (clip も ellipsis も無し) を撃っていたため、 長い
        // 日本語メッセージ (例:「ここには貼り付けできません (…)」= 377px) が
        // DSP / CPU / fps ラベルの上に重なって双方読めなくなっていた。
        // 開始位置は MIDI/file 行の直後 (`message_x`、 上で幅配分済み)。
        if message_x < left_limit {
            ui.label_at_clipped(
                "status_message",
                message,
                Rect {
                    x: message_x,
                    y: line_y,
                    w: (left_limit - message_x).max(0.0),
                    h: 11.0 * 1.2,
                },
                11.0,
                // 成功 / 通知の文字は「正常」の状態色 (`daw.play` は塗り用で、淡いテーマでは文字にすると濁る)。
                app.theme.core.adapt_text_on(app.theme.core.header, app.theme.core.meter_green),
            );
        }
    }
}

/// plugin の読み込み待ちで開始を預かっている Bounce / Glue の待機表示 + 「キャンセル」。書き出し / 解析は画面を
/// 塞ぐ自前の表示 (進捗オーバーレイ / レポート窓) が出すのでここには出さない。`status_message` は後の操作で
/// 上書きされるので、待っている間ずっと見えるよう状態から描く (変調ソースの待受表示と同じ)。戻り値 = 次の要素の左端。
fn draw_render_wait(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect, left_x: f32, right: f32, line_y: f32) -> f32 {
    let Some(render) = app.cur.transport.pending_render.as_ref().filter(|r| !r.blocks_screen()) else {
        return left_x;
    };
    let p = &app.theme.core;
    let text = format!("{}: {}", render.name(), app.render_wait_label());
    let w = ui.measure_text(&text, 11.0).min((right - left_x - RENDER_WAIT_CANCEL_W - 6.0).max(0.0));
    ui.label_at_clipped("status_render_wait", &text, Rect { x: left_x, y: line_y, w, h: 11.0 * 1.2 }, 11.0, p.text);
    let button = Rect { x: left_x + w + 6.0, y: area.y + 3.0, w: RENDER_WAIT_CANCEL_W, h: area.h - 6.0 };
    if ui.button_at_clicked_sized("status_render_wait_cancel", "キャンセル", button, 11.0) {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::CancelPendingRender)));
    }
    button.x + button.w + 16.0
}

/// 左端の、ブラウザを開閉するボタン (ブラウザの真下。開閉しても動かない)。戻り値 = 続きを描ける左端。
fn draw_browser_button(app: &AppData, ui: &mut Ui<'_, AppData>, area: Rect) -> f32 {
    if app.ui_ephemeral.capturing_screen {
        return area.x + 12.0;
    }
    let rect = Rect { x: area.x + 6.0, y: area.y + 3.0, w: 64.0, h: area.h - 6.0 };
    let style = ToggleButtonStyle { font_size: 11.0, radius: 3.0, ..ToggleButtonStyle::from_palette(&app.theme.core) };
    let _ = ui.toggle_button_at("status_browser", "ブラウザ", rect, app.ui_prefs.browser.open, &style, |_| {
        Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::Browser(BrowserEvent::Toggle)))
    });
    crate::view::hint::show_shortcut(ui, rect, "daw.toggle_browser");
    rect.x + rect.w + 10.0
}
