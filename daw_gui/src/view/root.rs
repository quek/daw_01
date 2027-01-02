//! ルート view: 画面全体を Transport / Inspector / 右カラム (アレンジ / Mixer / エディタの段、
//! `view::right_column`) / マスターパネル / StatusBar に分割し、各 sub view を呼ぶ。Plugin picker / help は
//! modal overlay。
//!
//! build_root の末尾で `Ui::take_shortcut` を順に消費し、AppEvent (or
//! `Ui::request_undo` 等) に変換する。global shortcut の dispatch はここに集約。

use daw_ui_core::{Edit, Ui, WidgetId};
use daw_ui_platform::PhysicalSize;
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, EditSurface};
use crate::event_launcher::LauncherPane;
use crate::event::NudgeStep;
use crate::event_device::DeviceEvent;
use crate::event_launcher::{LauncherCellKey, LauncherEvent};
use crate::state::{RenameSurface, RenameTarget};
use crate::view::{
    about, arrangement_view, browser, bypass_toggle, clipboard_ops, device_windows, dirty_guard_modal, editor_panel, export_overlay,
    export_range_modal, right_column,
    shutdown_overlay,
    font_picker, load_overlay, loudness_report, master_panel, menu_bar, mixer_strips, plugin_picker, push_event,
    recovery_modal,
    resource_monitor,
    settings, shortcuts_help, snap, split_keys, status_bar, tab_strip, track_inspector, track_picker,
    transport, undo_history, virtual_keyboard, voicevox_overlay,
};
use crate::event_tabs::TabEvent;

pub const MENU_H: f32 = 24.0;
pub const TRANSPORT_H: f32 = 44.0;
pub const STATUS_H: f32 = 24.0;
/// インスペクタの既定幅 (r.md #158 で可変 360〜640 になり、隠せるようになった。r.md #129 Q1/Q2 の
/// 「固定 360px」を置き換える)。実際の幅は `track_inspector::panel_width` (テストは窓幅の計算にこれを使う)。
pub const INSPECTOR_DEFAULT_W: f32 = crate::handler::inspector_view::INSPECTOR_DEFAULT_W;

pub fn build_root<'a>(app: &'a AppData, ui: &mut Ui<'a, AppData>, screen: PhysicalSize) {
    let sw = screen.width as f32;
    let sh = screen.height as f32;

    // 全画面背景 = アプリの床。 全 panel がこの上に浮いて見える (`Palette::is_dark`
    // の判定基準でもあるので、 テーマ切替はまずここが変わる)。
    ui.panel(
        "root_bg",
        Rect { x: 0.0, y: 0.0, w: sw, h: sh },
        app.theme.core.window_bg,
        0.0,
    );

    // 重ねて出している入力欄 (改名など)。予約の順が重なりの下からなので、窓より先に。
    crate::view::inline_field::reserve(ui);
    // r.md #29: 編集履歴 window が開いていれば、 その rect 分だけ背後の pointer を
    // 占有する予約を **背景 widget 描画より前** に行う (= window の上の click が
    // アレンジ等に漏れず、 window の外は通常操作できる true floating)。 本体描画は
    // build_root 末尾で `undo_history::draw`。
    // r.md #54: 解析の走査中は他の floating window を出さない (暗転の下に窓を残さない)。
    // 入力は、レポート窓が画面全体を「他の窓も全部遮る」予約で取るので、どの窓にも届かない
    // (編集履歴の行を click すると走査中に Song が飛ぶ)。
    //
    // **予約の順 = 窓の重なりの下から上** (daw-ui の `floating` module)。build_root 末尾の `draw` の順と
    // 揃えること — ずれると、見えている窓と click を受ける窓が食い違う。
    let floating_ok = !app.loudness_in_progress();
    if floating_ok {
        // 内蔵シンセの画面とプラグインのエディタ (他の窓より下)。
        crate::view::device_windows::reserve(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
        // resource monitor (r.md #3) の詳細パネル。
        resource_monitor::reserve(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
        undo_history::reserve(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
        // r.md #48: 設定 window も同じ true-floating 機構 (背景を暗転しないので、
        // テーマを選んだ瞬間に背後の全画面が切り替わるのを見ながら選べる)。
        settings::reserve(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
        // r.md #113: 仮想鍵盤ウィンドウも同じ true-floating 機構。
        virtual_keyboard::reserve(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
    }
    // r.md #54: ラウドネスレポート window。走査中は **画面全体** を予約して
    // 背景を丸ごと inert にする (暗転と入力遮断が同じ 1 つの根拠から出る)。
    loudness_report::reserve(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });

    // ----- レイアウト計算 -----
    let menu_rect = Rect { x: 0.0, y: 0.0, w: sw, h: MENU_H };
    // `docs/plan_project_tabs.md` §5.3: タブ帯は 2 タブ以上のときだけ高さを持つ。
    let tab_h = tab_strip::height(app);
    let tab_rect = Rect { x: 0.0, y: MENU_H, w: sw, h: tab_h };
    let transport_rect = Rect { x: 0.0, y: MENU_H + tab_h, w: sw, h: TRANSPORT_H };
    let header_h = MENU_H + tab_h + TRANSPORT_H;
    let center_bottom_rect = Rect {
        x: 0.0,
        y: header_h,
        w: sw,
        h: (sh - header_h - STATUS_H).max(0.0),
    };
    let status_rect = Rect {
        x: 0.0,
        y: sh - STATUS_H,
        w: sw,
        h: STATUS_H,
    };

    // §5.6: 閉じたタブの retained widget state を捨てる (id は ProjectKey 入りなので、
    // 残しても別タブに混ざることは無いが、閉じたタブぶんが溜まり続ける)。
    if !app.ui_ephemeral.retained_state_to_drop.is_empty() {
        for key in &app.ui_ephemeral.retained_state_to_drop {
            ui.remove_widget_state(crate::widgets::arrangement::arrangement_state_id(*key));
            ui.remove_widget_state(crate::widgets::piano_roll::piano_roll_state_id(*key));
        }
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.ui_ephemeral.retained_state_to_drop.clear()));
    }
    menu_bar::draw(app, ui, menu_rect);
    if tab_h > 0.0 {
        tab_strip::draw(app, ui, tab_rect);
    }
    // ここから先はプロジェクトの部品。タブを替えるか別のファイルを開くと、同じ id の部品が別の文書のものになる。
    let document = app.cur.song_doc.id_session();
    let shown: &mut Option<u64> = ui.widget_state(WidgetId::ROOT.child("shown_document"));
    if shown.replace(document).is_some_and(|last| last != document) {
        ui.drop_ongoing_input();
    }
    give_escape_to_field(app, ui);
    dispatch_file_keys(app, ui);
    // 保存するかを聞くダイアログが出るフレームで、打ちかけの字を曲に入れておく (窓の ✕ はキーを通らない)。
    if app.ui_ephemeral.dirty_guard.is_some() && !ui.is_modal_open("dirty_guard") {
        commit_typed_field(app, ui);
    }
    transport::draw(app, ui, transport_rect);

    // inspector を左カラムにフル高さで配置し、 その右 (右カラム) を上から アレンジ / Mixer / エディタ の段に
    // 分ける (`view::right_column`)。
    // r.md #50: 右端にマスターパネルを切り出してから、残りを inspector + 右カラムに配る。**アレンジと
    // Mixer / エディタの全部の右**に常駐させるので、切り出すのは center_bottom 帯の全高。
    // r.md #158: インスペクタは右端ドラッグで幅を変え、`I` で隠せる (隠すと 0 = 右の領域が広がる)。
    // ブラウザはさらに左端 (開いているときだけ。残りをインスペクタから右で分ける)。
    let browser_w = browser::panel_width(app).min(center_bottom_rect.w);
    let browser_rect = Rect { w: browser_w, ..center_bottom_rect };
    let center_bottom_rect = Rect { x: browser_w, w: center_bottom_rect.w - browser_w, ..center_bottom_rect };
    let inspector_w = track_inspector::panel_width(app).min(center_bottom_rect.w);
    let master_w = master_panel::panel_width(app).min((center_bottom_rect.w - inspector_w).max(0.0));
    let master_rect = Rect {
        x: center_bottom_rect.x + center_bottom_rect.w - master_w,
        y: center_bottom_rect.y,
        w: master_w,
        h: center_bottom_rect.h,
    };
    let inspector_rect = Rect {
        x: center_bottom_rect.x,
        y: center_bottom_rect.y,
        w: inspector_w,
        h: center_bottom_rect.h,
    };
    let right_rect = Rect {
        x: center_bottom_rect.x + inspector_w,
        y: center_bottom_rect.y,
        w: (center_bottom_rect.w - inspector_w - master_w).max(0.0),
        h: center_bottom_rect.h,
    };

    // inspector はフル高の左カラム。 global shortcut を消費する widget では
    // ないので右カラムの段より前に描いてよい。
    browser::draw(app, ui, browser_rect);
    track_inspector::draw(app, ui, inspector_rect);

    // 押したままの ▶ / 鍵盤を、離したフレームで離す (押した部品を描かないフレームも)。
    crate::view::mouse_hold::release(ui);
    // 右カラムを上から アレンジ / Mixer / エディタ の段に分ける (`view::right_column`)。境目の press を段の中身より
    // 先に取るので、段を描く前に呼ぶ。閉じている段は高さ 0 = `dispatch_shortcuts` の「pointer がその段の上か」が
    // 必ず偽になり、その段の文脈のショートカットが誤発火しない。
    let tiers = right_column::begin(app, ui, right_rect);
    // gui_01 widget (piano_roll 等) は `take_shortcut` を消費する側面があるため、先に root レベルで shortcut を
    // 捌いて広域の挙動を確定させる。widget 描画時には消費済みになり、widget 内蔵の同名 shortcut handler は no-op
    // に縮退する。
    crate::view::fm4::preset::take_keys(app, ui);
    browser::take_keys(app, ui);
    dispatch_shortcuts(app, ui, tiers.mixer, tiers.editor, inspector_rect);
    crate::widgets::arrangement::launcher::carry::set_mixer_area(ui, tiers.mixer);
    crate::widgets::arrangement::launcher::carry_out::run(app, ui, tiers.arrangement.h > 0.0);
    // アレンジを畳んでいる間は描かない (高さ 0)。描かない間は、アレンジの widget が毎フレーム書き直していた
    // ポインタ直下の状態 / 帯の rect を空にする (古い値でキーの宛先がもう見えない場所を指さないように)。
    if tiers.arrangement.h > 0.0 {
        arrangement_view::draw(app, ui, tiers.arrangement);
    } else if !app.arrangement_pointer_state_is_clear() {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.clear_arrangement_pointer_state()));
    }
    if tiers.mixer.h > 0.0 {
        // Mixer の格子の境目のドラッグは段の高さの割合を書くので、分母の右カラムの高さを渡す。段の外 (下の境目 /
        // エディタ) へはみ出して描かず、押せもしない (段が格子と帯より低いと、シーンの列や枠がはみ出す)。
        ui.with_clip_rect(tiers.mixer, |ui| {
            ui.with_hit_clip(tiers.mixer, |ui| mixer_strips::draw(app, ui, tiers.mixer, right_rect.h));
        });
    } else {
        // 格子の境目を掴んだまま Mixer が閉じても、離しを見て掴みを終える。
        crate::view::mixer_launcher::forget_boundary_drag(ui);
        if !app.mixer_pointer_state_is_clear() {
            ui.push_edit(Edit::mutate(|app: &mut AppData| app.clear_mixer_pointer_state()));
        }
    }
    if tiers.editor.h > 0.0 {
        editor_panel::draw(app, ui, tiers.editor);
    }
    crate::widgets::piano_roll::lyric_strip::close_if_unseen(app, ui);
    crate::view::lyric_sheet_tab::close_if_unseen(app, ui);
    right_column::draw_handles(ui, &tiers);

    // r.md #50: マスターパネル (右端フル高)。段の後に描くのは、
    // 段の境目の hit 判定より手前で pointer を受けたいから。
    master_panel::draw(app, ui, master_rect);
    // 色ピッカー: 開く場所はアレンジのヘッダ / クリップのほか、Mixer のトラックのメニュー・格子のシーンの列・
    // インスペクタにもあるので、アレンジの描画の中ではなく段を全部描いた後に重ねる (アレンジを畳んでいても出る)。
    crate::view::color_picker_overlay::render(app, ui);
    // r.md #157: コードのポップアップ (コードの帯の箱の直下)。アレンジを畳んでいる間も呼ぶ (帯が無いので閉じる)。
    crate::view::chord_popup::draw(app, ui);
    crate::view::note_shape_panel::draw(app, ui);
    crate::view::fm4::preset::draw(app, ui);

    status_bar::draw(app, ui, status_rect);

    // Undo 履歴 window (r.md #29): inline な true-floating window の本体描画
    // (背景描画の後 = z-order 最前面)。 pointer 占有予約は build_root 冒頭の
    // `undo_history::reserve`。
    // r.md #54: 走査中は描かない (reserve と対) — 暗転の下に操作可能な窓を残さない。
    if !app.loudness_in_progress() {
        crate::view::device_windows::draw(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
    } else {
        crate::view::device_windows::release_input(app, ui);
    }
    // 作業用の窓。画面ごとの書き出しには映さない (`docs/plan_daw_screen_mv.md` §5.3)。
    let tool_windows = !app.ui_ephemeral.capturing_screen;
    if tool_windows && !app.loudness_in_progress() {
        resource_monitor::draw(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
        undo_history::draw(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });

        // 設定 window (r.md #48): 同上、 背景描画の後 = z-order 最前面。
        settings::draw(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
        // 仮想鍵盤 window (r.md #113): 同上。 key grab の横取り分もここで消費する。
        virtual_keyboard::draw(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
    }

    // ラウドネスレポート window (r.md #54): 同上。走査中はここで暗転も描く。
    if tool_windows {
        loudness_report::draw(app, ui, Rect { x: 0.0, y: 0.0, w: sw, h: sh });
    }

    // 書き出す絵に、modal や知らせは映さない (画面の段で終了しようとしたときの確認は、窓の側が出す)。
    if app.ui_ephemeral.capturing_screen {
        return;
    }

    // Modal: plugin picker。draw 関数内で modal の open/close を app.ui_ephemeral.is_plugin_picker_open
    // と同期させる (常時呼び、内部で is_modal_open / open_modal を管理)。
    plugin_picker::draw(app, ui, screen);

    // Modal: font picker (Text クリップのフォント選択)。`peph.font_picker` の有無と同期。
    font_picker::draw(app, ui, screen);

    // 非ブロック overlay: プロジェクトロードの進捗。
    load_overlay::draw(app, ui, screen);

    // 非ブロック overlay: VOICEVOX wav 合成 / 口パク生成の進行状態。
    voicevox_overlay::draw(app, ui, screen);

    // Modal: send 宛先トラックピッカー。app.cur.peph.send_picker == Some(..) のとき開く。
    track_picker::draw(app, ui, screen);

    // Modal: トラックプリセットの保存 / 一覧。
    crate::view::track_preset_dialog::draw(app, ui);

    // Modal: recovery (起動時 or Open 時に検出された autosave 候補)。
    // app.ui_ephemeral.show_recovery_modal を internal で監視するため常時呼び。
    recovery_modal::draw(app, ui, screen);

    // Modal: 未保存変更のあるタブを閉じる / 終了するときの「保存する / 保存しない /
    // キャンセル」 確認。 app.ui_ephemeral.dirty_guard を監視。
    dirty_guard_modal::draw(app, ui, screen);

    // Modal: 書き出し範囲ピッカー。app.ui_ephemeral.export_range_picker == Some の
    // とき開く。 export 実行前なので export_overlay より前に描いてよい。
    export_range_modal::draw(app, ui, screen);

    // Modal: r.md #157「コードを抽出…」。app.cur.chord_tools.extract_dialog == Some のとき開く。
    crate::view::chord_extract_modal::draw(app, ui, screen);

    // Overlay: WAV / Video export 中の進捗 + Cancel。app.cur.transport.export_stage を監視。
    export_overlay::draw(app, ui, screen);

    // Overlay: F1 ショートカット / マウス操作一覧。app.ui_prefs.is_help_open と
    // 同期。最前面に出すため他の modal / overlay より後に描く。
    shortcuts_help::draw(app, ui, screen);

    // Overlay: ヘルプ > バージョン情報 (r.md #60)。app.ui_prefs.is_about_open と同期。
    about::draw(app, ui, screen);

    // Modal: r.md #165 開いたときに読み込めなかったプラグイン / ファイルの一覧。app.cur.load_report を監視。
    // ほかの dialog が開いている間は出さないので、それらより **後に** 描く (同じフレームに開いた dialog にも譲る)。
    // 復元の確認と同時に揃ったときは復元の確認が先 (復元を選べば、この一覧は復元した方の結果で作り直される)。
    crate::view::load_report_modal::draw(app, ui, screen);

    // r.md #61: Overlay:「終了処理中…」。子プロセスがプラグインを畳んで exit
    // するのを待っている間だけ出す。**最後に描く** — 終了に入ったら他の
    // modal / overlay より前面で、下の操作を全部塞ぐ。
    // (バージョン情報を開いたまま終了しても、終了オーバーレイが手前に来る。)
    shutdown_overlay::draw(app, ui, screen);

    // r.md #71 (プラグインのコピー / 移動): 運んでいる最中に「何を掴んでいるか」を
    // 見せる。view の最後に描くので常に最前面。運搬そのものは daw-ui の drag payload が
    // 持っているので、ここは表示だけ (状態を持たない)。
    draw_device_drag_preview(app, ui);
    // Global Sampler / MIDI Capture の範囲を運んでいる最中のチップ (同じ理由で最後)。
    crate::view::sampler_tab::draw_drag_chip(app, ui);
    browser::drag::draw_chip(app, ui);
    // ランチャーのセルを、置けない所へ運んでいる間のゴースト。
    crate::widgets::arrangement::launcher::carry::end_frame(app, ui);
    // 部品の説明とタブのパスの吹き出し (隣の部品の上に出るので最後)。
    crate::view::hint::draw(app, ui);
    // §5.6: タブをまたいで運んでいるクリップ / トラックのチップ。
    draw_project_xfer_preview(app, ui);
}

/// `docs/plan_project_tabs.md` §5.6: 別のタブへ運んでいる最中に「何を掴んでいるか」を見せる。
fn draw_project_xfer_preview(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(p) = ui.drag_payload::<crate::app_types::ProjectTransferPayload>(
        crate::app_types::PROJECT_XFER_DRAG_KIND,
    ) else {
        return;
    };
    let Some((px, py)) = ui.pointer().pos else {
        return;
    };
    let label = match &p.envelope.payload {
        crate::clipboard::ClipboardPayload::Clips(c) => format!("クリップ {} (別タブへ)", c.len()),
        crate::clipboard::ClipboardPayload::Tracks(t) => format!("トラック {} (別タブへ)", t.tracks.len()),
        crate::clipboard::ClipboardPayload::LauncherCells(c) => format!("セル {} (別タブへ)", c.len()),
        _ => "別タブへ".to_string(),
    };
    let core = &app.theme.core;
    let w = ui.measure_text(&label, 11.0) + 16.0;
    let chip = Rect { x: px + 12.0, y: py + 12.0, w, h: 22.0 };
    ui.panel_with_border("project_xfer_chip", chip, core.panel_raised, core.accent_line_on(core.panel_raised), 1.0, 3.0);
    ui.label_at("project_xfer_label", &label, chip.x + 8.0, chip.y + 5.0, 11.0, core.text);
}

/// `F2`: シーンを選んだところならシーン、clip (オートメーションのクリップも) が選択されていれば clip rename、
/// そうでなければ (track header のみ選択 / フォーカス時) cursor track の名前を rename。どちらも単一対象
/// (clip は選択の代表 = [`renaming_clip`]、track は cursor_track_index)。track header の
/// double-click が効かない場面でも F2 で確実に rename を開始できる。
///
/// 入力欄は見えている面にだけ出す: カーソルが Mixer の上ならトラック名は Mixer の strip に。対象がスクロールの外なら、
/// 面が見える所まで送る (`launcher::reveal::rename_to_reveal`)。アレンジを畳んでいる間は、アレンジにしか
/// 出ないクリップ名を改名せず、トラック名は Mixer に出す (Mixer も閉じていれば何もしない — 見えない改名は Esc まで
/// Delete / コピー / 貼り付けを止める)。
fn dispatch_rename_key(app: &AppData, ui: &mut Ui<'_, AppData>, edit_surface: Option<EditSurface>, mixer_active: bool) {
    if !ui.take_shortcut("daw.rename_clip") {
        return;
    }
    let arrangement = app.arrangement_shown();
    // 「ランチャーのみ」では、アレンジのクリップの場所が掴み代の幅しか残らない。
    let clips_shown = arrangement && app.cur.view.look.launcher_layout != common::model::LauncherLayout::LauncherOnly;
    // シーンが最後に選んだものなら、その見出しに (ポインタのある面。見出しが無ければもう片方)。
    if edit_surface == Some(EditSurface::Scenes) {
        let panes = if mixer_active { [LauncherPane::Mixer, LauncherPane::Band] } else { [LauncherPane::Band, LauncherPane::Mixer] };
        let shown = panes.into_iter().find(|p| app.launcher_pane_shown(*p));
        if let (Some(pane), Some(&id)) = (shown, app.cur.selection.selected_scene_ids.last()) {
            let (target, surface) = (RenameTarget::Scene(id), pane.surface());
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::BeginRename { target, surface })));
        }
        return;
    }
    // セルを選んでいれば、最後に触った面 (見えていなければもう片方) のセルに入力欄を出す。
    if app.has_live_launcher_cells() {
        let last = app.cur.launcher.focus_pane;
        let shown = [last, last.other()].into_iter().find(|p| app.launcher_pane_shown(*p));
        if let (Some(pane), Some(target)) = (shown, renaming_clip(app, edit_surface)) {
            let surface = pane.surface();
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::BeginRename { target, surface })));
            return;
        }
    } else if clips_shown && let Some(target) = renaming_clip(app, edit_surface) {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::BeginRename { target, surface: RenameSurface::Header });
        }));
        return;
    }
    let Some(track_id) = app.cursor_track_id() else {
        return;
    };
    let surface = if mixer_active || !arrangement { RenameSurface::Mixer } else { RenameSurface::Header };
    if surface == RenameSurface::Mixer && !app.cur.view.look.panels.mixer_open {
        return;
    }
    let target = RenameTarget::Track(track_id);
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::BeginRename { target, surface })));
}

/// `F2` が改名するクリップ。トラックのクリップとオートメーションのクリップの両方が選択に入っていれば、オートメーションの
/// クリップを最後に選んだときだけそちら。クリップを選んだ後でトラックを押したなら、残っているオートメーションの選択は見ない。
fn renaming_clip(app: &AppData, edit_surface: Option<EditSurface>) -> Option<RenameTarget> {
    let clip = || app.selected_clip_ref().map(RenameTarget::Clip);
    let automation = || {
        let key = if app.cur.selection.track_pressed { None } else { app.selected_automation_clip_ref() };
        key.map(RenameTarget::AutomationClip)
    };
    if edit_surface == Some(EditSurface::AutomationClips) { automation().or_else(clip) } else { clip().or_else(automation) }
}

/// 右カラムの段の開閉キー: `B` = Mixer (r.md #96、Bitwig の B と同キー) / `Alt+B` = エディタ / `Ctrl+Alt+B` =
/// アレンジを畳む (`handler::panels`)。
fn dispatch_panel_keys(ui: &mut Ui<'_, AppData>) {
    let keys = [
        ("daw.toggle_mixer_panel", AppEvent::ToggleMixerPanel),
        ("daw.toggle_editor_panel", AppEvent::ToggleEditorPanel),
        ("daw.toggle_arrangement_collapsed", AppEvent::ToggleArrangementCollapsed),
    ];
    for (name, event) in keys {
        if ui.take_shortcut(name) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
        }
    }
}

/// 運搬中の device ラベル (D-6)。 波形やクリップ色の上に出るので、 背景に依存しない
/// 暗いチップ + 明るい文字でコントラストを保証する
/// (`[[feedback_ui_indicator_contrast_on_variable_bg]]`)。
fn draw_device_drag_preview(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let Some(p) = ui.drag_payload::<crate::app::DeviceDragPayload>(crate::app::DEVICE_DRAG_KIND)
    else {
        return;
    };
    let label = format!("デバイス {}", p.device_ids.len());
    drag_chip(app, ui, &label);
}

/// 運んでいるものの名前を、ポインタの横に出す (最前面に描く)。
pub(crate) fn drag_chip(app: &AppData, ui: &mut Ui<'_, AppData>, label: &str) {
    let Some((px, py)) = ui.pointer().pos else { return };
    let core = &app.theme.core;
    let w = (ui.measure_text(label, 11.0) + 16.0).min(280.0);
    let chip = Rect { x: px + 12.0, y: py + 12.0, w, h: 22.0 };
    ui.panel_with_border("drag_chip", chip, core.panel_raised, core.accent_line_on(core.panel_raised), 1.0, 3.0);
    ui.label_at_clipped("drag_chip_label", label, Rect { x: chip.x + 8.0, y: chip.y + 5.0, w: w - 12.0, h: 14.0 }, 11.0, core.text);
}

/// r.md #67: カーソルキーで選択ノートを動かす / 伸縮する / 音程を変える。
///
/// **対象面が `Notes` のときだけ消費する**。 面の解決は copy / cut / delete と同じ
/// [`AppData::edit_surface`] (last-selection-wins) なので、「アレンジでクリップを選び直した
/// 直後に矢印を押してもノートは動かない」 が既存規則どおりに保証され、 マウス位置にも依存しない。
/// ノートを 1 つも選んでいなければ `edit_surface` が `Notes` を返さないので何も起きない。
///
/// 各キーは [`Ui::take_shortcut_count`] で **届いた回数ぶん** 取り出す。 矢印は repeatable
/// 宣言なので押しっぱなしで 1 フレームに複数回積まれることがあり、 1 回しか消費しないと
/// 移動量がフレームレート次第で目減りする。
///
/// 修飾キーの規約 (daw_01 全体と共通): 無修飾 = 位置 / Ctrl = そのノート自身の量 (長さ) /
/// Shift = 大きいステップ / Alt = スナップ一時無効。
/// 範囲がアクティブなときの矢印キー (`docs/plan_range_selection.md` §3.2)。
///
/// - 素の ←→ … **範囲内の素材**をグリッド 1 つ分ナッジ (Live §6.9)
/// - `Alt`+←→ … 同じくナッジ、ただしスナップ無効 (微小量)
/// - `Shift`+←→ … 範囲の右端を伸縮
///
/// ノート面と同じ 12 本のバインドを**面で振り分ける**だけなので、キー割り当ては増えない。
fn dispatch_range_nudge(app: &AppData, ui: &mut Ui<'_, AppData>, surface: Option<EditSurface>) {
    if !matches!(surface, Some(EditSurface::TimeRange)) {
        return;
    }
    // グリッド 1 つ分 (スナップ OFF なら 1 拍)。 Alt 版は微小量。
    let snap = crate::view::snap::arrange_snap_config(app);
    let grid = snap.beat_unit(app.cur.view.look.arrange_zoom_x).unwrap_or(1.0);
    const FINE: f64 = 1.0 / 64.0;
    let takes: [(&'static str, f64, bool); 6] = [
        ("daw.nudge_note_left", -grid, false),
        ("daw.nudge_note_right", grid, false),
        ("daw.nudge_note_left_fine", -FINE, false),
        ("daw.nudge_note_right_fine", FINE, false),
        ("daw.nudge_note_left_bar", -grid, true),
        ("daw.nudge_note_right_bar", grid, true),
    ];
    // ↑↓ = 範囲をレーン方向へ伸ばす。
    for (name, dir) in [("daw.nudge_note_up", -1_i32), ("daw.nudge_note_down", 1_i32)] {
        let n = ui.take_shortcut_count(name).min(64);
        for _ in 0..n {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.extend_time_selection_lanes(dir);
            }));
        }
    }
    for (name, delta, is_resize) in takes {
        let n = ui.take_shortcut_count(name).min(64);
        if n == 0 {
            continue;
        }
        #[allow(clippy::cast_precision_loss)]
        let total = delta * n as f64;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if is_resize {
                // 範囲の右端だけ (選択の変更、Song は触らない)。
                app.resize_time_selection(total);
            } else {
                app.handle_event(AppEvent::Range(crate::event_range::RangeEvent::Nudge { delta_beats: total }));
            }
        }));
    }
}

fn dispatch_note_nudge(ui: &mut Ui<'_, AppData>, surface: Option<EditSurface>) {
    if !matches!(surface, Some(EditSurface::Notes)) {
        return;
    }
    // 1 フレームに積める repeat 数の上限。 OS のリピート速度 (最速でも ~30/s) に対して
    // 十分過大なので実用上ここに当たることは無いが、 `dir * n` の符号反転で i32 が
    // オーバーフローしない (= debug で panic しない) ことを構造的に保証する。
    const MAX_REPEATS_PER_FRAME: usize = 64;
    let take = |ui: &mut Ui<'_, AppData>, name: &'static str| -> i32 {
        i32::try_from(ui.take_shortcut_count(name).min(MAX_REPEATS_PER_FRAME)).unwrap_or(0)
    };
    // (shortcut 名, 発行する event を作る関数)。`steps` の符号が方向。
    let time: [(&'static str, NudgeStep, i32); 6] = [
        ("daw.nudge_note_left", NudgeStep::Grid, -1),
        ("daw.nudge_note_right", NudgeStep::Grid, 1),
        ("daw.nudge_note_left_bar", NudgeStep::Bar, -1),
        ("daw.nudge_note_right_bar", NudgeStep::Bar, 1),
        ("daw.nudge_note_left_fine", NudgeStep::Fine, -1),
        ("daw.nudge_note_right_fine", NudgeStep::Fine, 1),
    ];
    for (name, step, dir) in time {
        let n = take(ui, name);
        if n > 0 {
            let steps = dir * n;
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::NudgeSelectedNoteTime { step, steps });
            }));
        }
    }
    for (name, dir) in [("daw.nudge_note_shorter", -1), ("daw.nudge_note_longer", 1)] {
        let n = take(ui, name);
        if n > 0 {
            let steps = dir * n;
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::NudgeSelectedNoteLength {
                    step: NudgeStep::Grid,
                    steps,
                });
            }));
        }
    }
    let pitch: [(&'static str, bool, i32); 4] = [
        ("daw.nudge_note_up", false, 1),
        ("daw.nudge_note_down", false, -1),
        ("daw.nudge_note_octave_up", true, 1),
        ("daw.nudge_note_octave_down", true, -1),
    ];
    for (name, octave, dir) in pitch {
        let n = take(ui, name);
        if n > 0 {
            let steps = dir * n;
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::NudgeSelectedNotePitch { octave, steps });
            }));
        }
    }
}

/// `f` キーが発火するイベント。カーソル直下の拍を現在の snap 設定で吸着し
/// (`alt` = 一時 snap 解除)、どこで押したかで 2 通りに解決する:
///
/// - **エディタの段 (Piano Roll / Audio Editor) で開いているのがランチャーのセル** — 全体を「カーソルの拍から」
///   ([`LauncherEvent::PlayFromCellBeat`]: そのセルをその拍から撃ち、鳴っている他の
///   全行も同じ拍へ揃え、song も seek)。song の seek だけでは足りない — セルは
///   `start_beat = 0` の自分の時間軸で走り、seek は engine が位相を平行移動して吸収する
///   (`on_transport_jump`) ので、再生位置が動かない。編集面の拍から
///   ループの頭を引いたものがセル内の位相。
/// - **それ以外** (アレンジのクリップ / アレンジ面) — song-absolute 拍へ seek して再生
///   ([`AppEvent::PlayFromCursor`])。停止中 play() / 再生中 seek 継続は handler 側。
///
/// grid 外 (hover が `None`) なら何もしない。
fn play_from_cursor_event(app: &AppData, alt: bool, is_pianoroll_active: bool) -> Option<AppEvent> {
    if !is_pianoroll_active {
        let raw = app.cur.peph.arrangement_hover_beat_raw?;
        let beat = snap::arrange_snap_config(app).snap_beat(
            raw,
            alt,
            app.cur.view.look.arrange_zoom_x.max(1.0),
        );
        return Some(AppEvent::PlayFromCursor { beat });
    }
    // エディタの段が Audio Editor なら、その hover (content-local 拍) を song 拍へ戻す。
    // 吸着は Audio Editor のドラッグと同じ (エディタのスナップ設定 + 表示倍率)。
    let (target, beat) = match app.cur.peph.audio_editor_clip {
        Some(key) => {
            let raw = app.clip_at(key)?.content_to_song_beat(app.cur.peph.audio_editor_hover_beat_in_clip?);
            let zoom = app.cur.peph.audio_editor_zoom_x.max(1.0);
            (Some(key), snap::editor_snap_config(app).snap_beat(raw, alt, zoom))
        }
        None => {
            let raw = app.cur.peph.pianoroll_hover_beat_song_raw?;
            let beat = snap::editor_snap_config(app).snap_beat(raw, alt, app.pianoroll_zoom_x());
            (app.pianoroll_target_clip(), beat)
        }
    };
    let cell = target.filter(|k| app.cur.song_doc.song().is_session_clip(*k));
    Some(match cell {
        Some(key) => AppEvent::Launcher(LauncherEvent::PlayFromCellBeat {
            cell: LauncherCellKey::Track(key),
            phase_beats: {
                // ループの頭は、Audio Editor の軸では `start_beat`、ピアノロールの軸では窓の頭。
                let clip = app.clip_at(key)?;
                let head =
                    if app.cur.peph.audio_editor_clip.is_some() { clip.start_beat } else { clip.content_offset_beats };
                // ループの外は鳴らないので、頭から。
                if (head..head + clip.length_beats).contains(&beat) { beat - head } else { 0.0 }
            },
        }),
        None => AppEvent::PlayFromCursor { beat },
    })
}

/// Automation Editor の上の `f`: アレンジのクリップは song 拍へ seek、セルはそのセルを途中から撃つ
/// ([`play_from_cursor_event`] のピアノロールと同じ分け方)。本体の外なら何もしない。
fn play_from_automation_editor_event(
    app: &AppData,
    key: common::model::AutomationClipKey,
) -> Option<AppEvent> {
    let (_, beat) = app.automation_editor_hover()?;
    if app.automation_editor_is_cell(key) {
        return Some(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat {
            cell: LauncherCellKey::Lane(key),
            phase_beats: beat,
        }));
    }
    let clip_start = app
        .cur.song_doc.song()
        .automation_lane_by_key(key.track, key.lane)?
        .clip_by_id(key.clip)?
        .start_beat;
    Some(AppEvent::PlayFromCursor { beat: clip_start + beat })
}

/// 映像の見え方: Video Preview 窓 (F12) / 本体の画面への重ね表示 (Shift+F12) / 配置編集モード (Alt+F12) /
/// 画面の映像効果 (Ctrl+Shift+F12)
/// (`docs/plan_daw_screen_mv.md`)。
fn video_view_shortcuts(ui: &mut Ui<'_, AppData>) {
    use crate::event_video_view::VideoViewEvent as V;
    on_shortcut(ui, "daw.toggle_preview_window", AppEvent::VideoView(V::TogglePreviewWindow));
    on_shortcut(ui, "daw.toggle_screen_overlay", AppEvent::VideoView(V::ToggleScreenOverlay));
    on_shortcut(ui, "daw.toggle_placement_edit", AppEvent::VideoView(V::TogglePlacementEdit));
    on_shortcut(ui, "daw.toggle_export_size_view", AppEvent::VideoView(V::ToggleExportSizeView));
    on_shortcut(ui, "daw.toggle_screen_fx_view", AppEvent::VideoView(V::ToggleScreenFxView));
}

/// カメラのレーン。F9 / F10 はプラグインのエディタの窓からも届く別名。
fn camera_shortcuts(ui: &mut Ui<'_, AppData>) {
    use crate::event_camera::CameraEvent as C;
    for name in ["daw.put_shot", "daw.put_shot_global"] {
        on_shortcut(ui, name, AppEvent::Camera(C::PutShot { beat: None }));
    }
    for name in ["daw.toggle_camera", "daw.toggle_camera_global"] {
        on_shortcut(ui, name, AppEvent::Camera(C::ToggleCamera));
    }
    on_shortcut(ui, "daw.toggle_camera_lane", AppEvent::Camera(C::ToggleLane));
}

/// `name` の shortcut が届いた回数だけ `event` を発火する (`dispatch_shortcuts` で最も多い形)。undo / redo の続け打ちと、
/// プラグイン窓から転送されたキーは、1 フレームにまとめて届くことがある。
fn on_shortcut(ui: &mut Ui<'_, AppData>, name: &'static str, event: AppEvent) {
    for _ in 0..ui.take_shortcut_count(name) {
        push_event(ui, event.clone());
    }
}

/// T: カーソルのトラック (master を含む) へ足す plugin picker を開く。挿す先の有無は handler が見る。
/// 改名中 (入力欄が画面外へ出ると typing lock が外れる)、マウスで何かを掴んでいる間、メニューが開いている間は開かない。
fn add_plugin_shortcut(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let pressed = ui.take_shortcut("daw.add_plugin");
    if pressed && !app.cur.inline_rename_active() && !ui.pointer().primary_pressed && !ui.has_open_popups() {
        ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::OpenPluginPicker { chain: None })));
    }
}

/// `ShortcutMap` ルックアップで判定済みの shortcut name を pull して AppEvent / undo
/// 要求に変換する。`Ui::take_shortcut` は 1 度だけ消費するので、各 name について
/// この関数で一括処理する。`app` は immut で受けて、コピーや状態判定のみで使う
/// (mutation は `Ui::push_edit(Edit::mutate(...))` 経由)。
///
/// `mixer_rect` / `editor_rect` = Mixer / エディタの段 (閉じているときは高さ 0)、`inspector_rect` = インスペクタ
/// (隠しているときは幅 0。S = 表示中のトラックの solo)。マウスがエディタの段の上 +
/// クリップのタブ (Piano Roll) なら G/X/1/2/3 を piano_roll 系に流し、Mixer の段の上なら Mixer の文脈
/// (S = ポインタ直下の strip の solo / Q / F2)。それ以外は arrange 系。
fn dispatch_shortcuts(app: &AppData, ui: &mut Ui<'_, AppData>, mixer_rect: Rect, editor_rect: Rect, inspector_rect: Rect) {
    // r.md #54: 範囲ラウドネス解析の走査中は **Esc (= 中止) 以外の shortcut を
    // 一切通さない**。
    //
    // レポート窓の全画面 `reserve_floating_region` が落とすのは pointer だけで、
    // `take_shortcut` は素通りする。そのままだと Ctrl+Z / Ctrl+Y / 履歴ジャンプが
    // freewheel 走査の最中に Song を差し替え、次フレームの `flush_song_sync` が
    // 走査中の daw_audio へ `LoadSong` を、plugin_host へ `SetupAraDocument`
    // (= プラグイン再初期化) を送ってしまう (undo / redo は `edit_song` を通らない
    // ので編集ロックでも止まらない)。Ctrl+E は走査中に `ReinitAllPlugins` を撃つ。
    // 書き出しは `export_overlay` が真のモーダル (capture_keyboard) なので同じ
    // 事故が起きない — 解析だけがこの保護を欠いていた。plugin の読み込み待ちで解析の開始を
    // 待っている間も同じ (Esc = 預かった解析を捨てる)。
    if app.loudness_in_progress() {
        on_shortcut(ui, "escape", AppEvent::CancelLoudnessAnalysis);
        return;
    }
    // 編集面 arbiter (clipboard / delete / `Z` zoom / `R` loop が共有)。 関数冒頭で
    // 1 度算出し、 先頭の `R` ブロックから末尾の全選択ブロックまで全シーケンスで使う。
    // `is_pianoroll_active`: マウスがエディタの段の上 + クリップのタブを見せているか。
    let pointer = ui.pointer().pos;
    let pointer_in = |r: Rect| pointer.is_some_and(|(px, py)| r.contains(px, py));
    let clip_editor_hovered = app.cur.view.look.panels.clip_editor_shown() && pointer_in(editor_rect);
    // クリップのタブが Automation Editor なら Piano Roll の文脈ではない (ノートに効くキーを渡さない)。
    // スナップ / グリッドのキーはアレンジ側へ落ちる (この面はアレンジのスナップを使う)。
    let automation_editor_active = clip_editor_hovered.then(|| app.automation_editor_target()).flatten();
    let is_pianoroll_active = clip_editor_hovered && automation_editor_active.is_none();
    let mixer_active = pointer_in(mixer_rect);
    let surface = app.edit_surface(is_pianoroll_active);
    // `Z` 段階ズーム / `R` loop の対象面 (通常 clip / automation clip) は
    // copy / cut / delete と同じ `edit_surface` arbiter で解決する (last-selection-wins)。
    // これで「MIDI clip を選んでも残存 automation 選択へズームしてしまう」 を防ぐ。
    let zoom_automation = matches!(surface, Some(EditSurface::AutomationClips));

    // ----- Transport -----
    on_shortcut(ui, "daw.play_toggle", AppEvent::PlayToggle);
    // r.md #118: Shift+Space = 停止した位置から再生を続ける (Live)。
    on_shortcut(ui, "daw.play_continue", AppEvent::PlayContinue);
    on_shortcut(ui, "daw.toggle_loop", AppEvent::ToggleLoop);
    if ui.take_shortcut("daw.loop_selected_clip") {
        // r.md #128: ポインタが Arranger (section 帯) の上にあるときだけ、選択クリップでは
        // なく **選択アレンジパート** の範囲をループする。 クリップレーンの上では section が
        // 選択中でもクリップ側 (無ければクリップへ倒す)。
        let arranger = app.cur.peph.arrange_arranger_rect;
        let sections = ui
            .pointer()
            .pos
            .is_some_and(|(px, py)| arranger.contains(px, py))
            && !app.cur.selection.selected_section_ids.is_empty();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::LoopSelectedClipToggle {
                automation: zoom_automation,
                sections,
            })
        }));
    }
    // Ctrl+U: 最後に選んだ面 (ノート / オートメーションの点) を格子へ寄せる (last-selection-wins)。
    // 点の格子は、ポインタが Automation Editor の上ならエディタの、ほかはアレンジの (右クリックの「格子に揃える」と同じ)。
    let point_grid = match automation_editor_active.and(app.cur.peph.automation_editor_px_per_beat) {
        Some(zoom) => snap::editor_snap_config(app).grid_unit(zoom),
        None => snap::arrange_snap_config(app).grid_unit(app.cur.view.look.arrange_zoom_x),
    };
    if ui.take_shortcut("daw.quantize")
        && let Some(ev) = app.quantize_selection_event(surface, point_grid)
    {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(ev)));
    }
    // Phase 7 B5 (`docs/plan_scale.html` §5.3): Shift+P で選択 clip の
    // note pitch を最寄り in-scale に一括補正。 selected_notes が空なら
    // clip 全 note、 そうでなければ選択 note のみ。
    if ui.take_shortcut("daw.quantize_pitches_to_scale") {
        let target = if app.selected_note_ids().is_empty() {
            crate::app::QuantizePitchTarget::SelectedClipAllNotes
        } else {
            crate::app::QuantizePitchTarget::SelectedNotes
        };
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::QuantizePitchesToScale(target))
        }));
    }
    // Ableton Live's Cmd/Ctrl+G — group the selected tracks. gui_01
    // #016 で arrangement widget が track header の Shift/Ctrl クリック
    // 多重選択を実装したので、 selection は `selected_track_ids` から
    // 直接取れる。 空なら no-op。
    // inline rename 中は何もしない (面が無いので、下の else で選択中のトラックをまとめてしまう)。
    if ui.take_shortcut("daw.group_tracks") && !app.edit_keys_held() {
        // r.md #110: 直近の選択面が device (インスペクタの chain 行) なら、選んだ device を
        // Parallel にまとめる (Live の Ctrl+G と同じ文脈依存)。 それ以外は track のグループ化。
        let device_ids = app.live_device_ids();
        if surface == Some(crate::app_types::EditSurface::Devices) && !device_ids.is_empty() {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::Device(DeviceEvent::GroupDevices { device_ids }));
            }));
        } else {
            let track_ids = app.cur.selection.selected_track_ids.clone();
            if !track_ids.is_empty() {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::GroupSelectedTracks { track_ids });
                }));
            }
        }
    }
    // Alt+G — ungroup the selected group tracks (Ableton Live の
    // Cmd/Ctrl+Shift+G に相当、 本 DAW はユーザー指定で Alt+G)。
    if ui.take_shortcut("daw.ungroup_tracks") && !app.edit_keys_held() {
        let track_ids = app.cur.selection.selected_track_ids.clone();
        if !track_ids.is_empty() {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::UngroupTracks { track_ids });
            }));
        }
    }
    // Ctrl+T: 新規トラックを末尾に追加 (vocal は instrument に VOICEVOX を挿して作る)。
    on_shortcut(ui, "daw.add_track", AppEvent::AddInstrumentTrack);
    add_plugin_shortcut(app, ui);
    // PR-V4: daw.synthesize_vocal shortcut は無効化 (builtin VOICEVOX
    // plugin が自動 synth するため explicit trigger 不要)。 user が
    // shortcut を押しても sync_vocal_metadata で再 flush が走るので、
    // 「再 synth したい」 場合は notes 編集すれば trigger される。

    // ----- File (保存・終了・タブなどは `dispatch_file_keys`) -----
    on_shortcut(ui, "daw.export_wav", AppEvent::ExportWav);
    // ----- Edit -----
    // undo/redo は daw_gui の SongDoc snapshot が SSoT (AppEvent::Undo/Redo → song_doc.undo())。
    // lib 側 undo は S4a で撤去したので、ここで shortcut を拾って自前 undo に流すのが最終形。
    on_shortcut(ui, "undo", AppEvent::Undo);
    on_shortcut(ui, "redo", AppEvent::Redo);
    // r.md #29: Ctrl+Alt+Z で編集履歴パネルを開閉。
    on_shortcut(ui, "daw.toggle_undo_history", AppEvent::ToggleUndoHistory);
    // r.md #113: K で仮想鍵盤 window を開閉 (K は鍵盤の音のキーではないので、 開いている
    // 間も横取りされず閉じられる)。
    if ui.take_shortcut("daw.toggle_virtual_keyboard") {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::VirtualKeyboard(
                crate::event_virtual_keyboard::VirtualKeyboardEvent::Toggle,
            ))
        }));
    }
    // r.md #50: M (と Ctrl+Alt+M = REAPER の Master Track トグルと同キー) でマスターパネルを開閉。
    on_shortcut(ui, "daw.toggle_master_panel", AppEvent::ToggleMasterPanel);
    // r.md #158: I で画面左のインスペクタを開閉 (Logic Pro の I と同キー)。
    on_shortcut(ui, "daw.toggle_inspector", AppEvent::Inspector(crate::event_inspector::InspectorEvent::ToggleVisible));
    on_shortcut(ui, "daw.toggle_browser", AppEvent::Browser(crate::event_browser::BrowserEvent::Toggle));
    on_shortcut(ui, "daw.browser_find", AppEvent::Browser(crate::event_browser::BrowserEvent::Find));
    dispatch_panel_keys(ui);
    // r.md #54: Ctrl+L で範囲ラウドネス解析 (Tools メニューと同じイベント)。
    on_shortcut(ui, "daw.analyze_loudness", AppEvent::AnalyzeLoudness);
    // ----- Clipboard / Delete (統一 arbiter) -----
    // ポインタが乗っている編集面 → なければ選択優先順、で対象面を一意に決める
    // (grill-me 2026-06-11)。copy / cut / paste / delete が同じ arbiter を共有。
    // text_input focus 中は gui_01 が cut/copy/paste/delete を自動 suppress するので
    // typing guard は不要。
    // (`is_pianoroll_active` / `surface` / `zoom_automation` は関数冒頭で算出済 —
    // `R` loop が先頭ブロックで使うため。)

    // f キー: カーソル位置から再生 (アレンジ / アレンジのクリップは seek、ランチャーの
    // セルはそのセルを途中から撃つ)。解決は `play_from_cursor_event`。
    if ui.take_shortcut("daw.play_from_cursor")
        && let Some(ev) = automation_editor_active.map_or_else(
            || play_from_cursor_event(app, ui.pointer().modifiers.alt, is_pianoroll_active),
            |key| play_from_automation_editor_event(app, key),
        )
    {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(ev)));
    }

    // Home / End: プレイヘッドをタイムラインの端へ移動 (r.md #10)。 typing 中は
    // `typing_only` 宣言で抑止され text_input のカーソル移動になるので、
    // ここに来るのは非 typing 時のみ。 seek は handler が停止/再生とも面倒を見る。
    on_shortcut(ui, "daw.goto_timeline_home", AppEvent::GotoTimelineHome);
    on_shortcut(ui, "daw.goto_timeline_end", AppEvent::GotoTimelineEnd);

    // Alt+F: 再生追従スクロールの方式を循環 (OFF → 連続 → ページ)。
    if ui.take_shortcut("daw.cycle_arrange_follow") {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::CycleArrangeFollow);
        }));
    }
    // Alt+A: 全オートメーションレーンの表示 / 非表示 (トランスポートの A ボタンと同じ)。
    if ui.take_shortcut("daw.toggle_automation_lanes") {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::ToggleAllAutomationLanesVisible);
        }));
    }

    // handler が積んだ写し (`UiEphemeral::pending_clipboard_write`) を OS clipboard へ flush。
    if let Some(text) = app.ui_ephemeral.pending_clipboard_write.clone() {
        ui.set_clipboard_text(text.clone());
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.snapshot_ara_for_clipboard(&text);
            app.ui_ephemeral.pending_clipboard_write = None;
        }));
    }

    if ui.take_shortcut("copy") {
        clipboard_ops::copy_for_surface(app, ui, surface);
    }
    if ui.take_shortcut("cut") {
        clipboard_ops::cut_for_surface(app, ui, surface);
    }
    if ui.take_shortcut("paste")
        && !app.browser_has_keys()
        && let Some(text) = ui.take_clipboard_paste()
    {
        clipboard_ops::paste_from_clipboard(app, ui, &text, is_pianoroll_active);
    }
    if ui.take_shortcut("delete") {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.delete_current_surface(is_pianoroll_active);
        }));
    }
    clipboard_ops::dispatch_time_shortcuts(app, ui);

    dispatch_grid_and_view_keys(app, ui, is_pianoroll_active, automation_editor_active.is_some(), mixer_rect, zoom_automation);

    // ----- Track solo (S): piano roll + arrangement / mixer / inspector -----
    // S キーで「マウス直下のトラック」を solo toggle する (mixer / arrangement の
    // S ボタンと同じ切替)。 同じトラックへの素早い 2 打目 (S S) はエクスクルーシブソロ
    // (判定は `AppData::solo_key_tap`)。 対象 track は pointer の位置で決まる:
    // - piano roll active (= pointer がエディタの段の上 + クリップのタブ。 audio
    //   editor は MIDI 編集文脈ではないので除外): **編集対象 clip**
    //   (`pianoroll_target_clip` = 新規ノートの所属先・凡例の強調行) の所属 track。
    //   時間範囲選択から引くと、 ノートを選んだ瞬間 (レーンが KeyTrack に変わる) や
    //   ランチャーセル編集中に None になって効かない。
    // - mixer (= pointer が Mixer の段の上): マウス直下の列
    //   (`mixer_hovered_column`。 格子とレーンの列の上も)。 master / 列の外は None で no-op。
    // - inspector (= pointer がインスペクタの上): 表示中のトラック
    //   (`inspector_track_id` = タイトルに出ているトラック)。
    // - それ以外 (= pointer がアレンジ上): マウス直下のトラック
    //   (`arrange_hovered_track`)。 ヘッダ列でもクリップレーン上でも
    //   同じトラック行を返し、 ruler / master 行 / トラック外は None で no-op。
    //   mixer とアレンジは選択トラックではなく「カーソルがあるトラック」を solo する。
    // text_input focus 中は gui_01 が単キーを抑制するので rename / 歌詞編集中は発火しない。
    if ui.take_shortcut("daw.toggle_track_solo") {
        let target_track_id = if let Some(key) = automation_editor_active {
            // 編集しているレーンのトラック (マスター行はソロが無い)。
            (key.track != common::model::MASTER_TRACK_ID).then_some(key.track)
        } else if is_pianoroll_active {
            if app.cur.peph.audio_editor_clip.is_some() {
                None
            } else {
                app.pianoroll_target_clip()
                    .and_then(|c| app.cur.song_doc.song().track_by_id(c.track_id))
                    .map(|t| t.id)
            }
        } else if mixer_active {
            app.cur.peph.mixer_hovered_column
        } else if pointer_in(inspector_rect) {
            app.inspector_track_id(&app.inspector_selection())
        } else {
            app.cur.peph.arrange_hovered_track
        };
        if let Some(track_id) = target_track_id {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SoloKeyTap(track_id));
            }));
        }
    }

    // ----- Mute (Q) -----
    // 「選択中のものがあればそれらを、 無ければマウスカーソル直下のものを」 mute toggle。
    // 対象は文脈で決まる:
    // - piano roll active (= エディタの段がクリップのタブ + pointer がその上、 ただし
    //   audio editor を開いていない MIDI 編集文脈): note を対象。 選択 note (`selected_notes`)
    //   があればそれら、 無ければカーソル直下 note (`pianoroll_hover_note`)。
    // - それ以外 (アレンジ / audio editor): clip を対象。 audio editor 中はその clip、
    //   そうでなければ選択 clip (`selected_clips`)、 無ければカーソル直下 clip
    //   (`arrangement_hover_clip`)。
    // toggle 方向は「対象が全部 muted なら unmute、 1 つでも非 muted なら全 mute」。
    // text_input フォーカス中は gui_01 が単キーを抑制する。
    // 内蔵チャンネルストリップ (docs/plan_channel_strip.md) が Q を先取りする:
    // カーソルが Comp / EQ の上にあればそのセクションのバイパスを切り替え、
    // 下の clip / note の mute へは落とさない。
    // r.md #105: 次にインスペクタのプラグインチェーン。 対象の決め方は clip と同型 —
    // カーソルがチェーン行の上なら「選択 device があればそれら、無ければその行」、
    // チェーン外でも **最後に選んだ面が device** (last-wins、 `edit_surface` と同じ
    // タイブレーカ) なら選択 device。 どちらでもなければ clip / note へ落とす。
    // 宛先の解決と発行は `view::bypass_toggle` が持つ。
    bypass_toggle::dispatch(app, ui, mixer_active, is_pianoroll_active, automation_editor_active.map(|k| k.lane_key()));

    // ----- r.md #87: ランチャーのキー操作 (Tab / 矢印 / Enter) -----
    // **note nudge より先に**呼ぶ (矢印の取り合いをここで決める)。 対象面が
    // `Notes` のときはランチャーが矢印を取らないので、両者は排他になる。
    crate::view::launcher_keys::dispatch_launcher_keys(app, ui, surface);
    // 範囲がアクティブなら矢印は範囲操作 (ノート nudge と面で排他)。
    dispatch_range_nudge(app, ui, surface);
    // r.md #157: コードの箱を選んでいれば ↑↓ は箱の移調 (同じく面で排他)。
    crate::view::chord_menu::dispatch_keys(ui, surface);

    // ----- r.md #67: カーソルキーでノートを移動 / 伸縮 / 音程変更 -----
    dispatch_note_nudge(ui, surface);

    // ----- Ctrl+A: 文脈別全選択 (grill-me 2026-06-09 / 段階拡大 2026-09-06) -----
    // マウス位置で対象を判定する (選択前なので Delete の「非空セット」判定は
    // 使えず pointer 位置で振り分け)。 エディタの段 + audio editor 開: 全 event、
    // エディタの段 + piano roll: 全ノート、 それ以外 (アレンジ): 段階拡大。
    //   トラック行上:      そのトラック (行 + 全 lane) → 全トラック
    //   automation lane 上: 点 → lane のクリップ → そのトラック → 全トラック
    // 「そのトラック」 はマウス下の行、行の外ならカーソルトラック (選択末尾)。
    if ui.take_shortcut("select_all") && !app.browser_has_keys() {
        // **エディタの段 (audio editor / piano roll) の上が最優先。** `Ctrl+A` は選択を*作る*
        // 操作なのでポインタ位置が文脈で、 帯の helper はポインタが帯に無いときの fallback に
        // 直近確定面 (= セル面) を見る。 これを先に通すと、 セルを開いて piano roll に
        // ポインタを置いた `Ctrl+A` が帯に奪われ、 全セルが選択されて piano roll に
        // 全クリップのノートが並ぶ (実機で報告)。
        if automation_editor_active.is_some() {
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.select_all_automation_editor_points();
            }));
        } else if is_pianoroll_active && app.cur.peph.audio_editor_clip.is_some() {
            let indices = app.all_audio_event_indices();
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetAudioEditorEventSelection(indices.clone()));
            }));
        } else if is_pianoroll_active {
            // r.md #119: 段階拡大 — 1 回目はポインタの鍵盤行の全ノート、 2 回目 (または行に
            // ノートが無い) で表示中クリップの全ノート (`docs/plan_range_selection.md` §3.2)。
            let hover_pitch = app.cur.peph.pianoroll_hover_pitch;
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.select_all_pianoroll(hover_pitch);
            }));
        } else if crate::view::launcher_keys::select_all_cells_if_launcher(app, ui, surface) {
            // 帯が今の操作対象なら **ランチャーのセルを全選択**する (選択は helper が積む)。
            // 落とすと `SelectAllArrangement` に流れてアレンジの範囲が張られ、面が黙って
            // 範囲へ移る (画面は変わらないのに、次の Delete がアレンジの全クリップを消す)。
        } else if let Some(lane) = app.cur.peph.arrange_hovered_automation_lane {
            // automation lane 上: 段階拡大。
            //   1 回目 = lane の全ポイント
            //   2 回目 (全ポイント選択済 or ポイント無し) = lane の全 automation clip
            //   3 回目以降 (全 clip 選択済 or clip 無し) = そのトラック → 全トラック
            //   (`select_all_arrangement` が範囲の一致で段を決める)
            // tier2 で点とクリップが両方選択された状態になるが、 直近選択 (= clip) が
            // last-wins で copy/cut/delete の対象になる (edit_surface 参照)。
            let all_points = app.all_automation_points_in_lane(lane);
            let points_done = all_points.is_empty()
                || (app.cur.selection.selected_automation_points.len() == all_points.len() && {
                    let cur: std::collections::HashSet<_> =
                        app.cur.selection.selected_automation_points.iter().collect();
                    all_points.iter().all(|p| cur.contains(p))
                });
            if !points_done {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SelectAutomationPoints(all_points));
                }));
            } else {
                let all_clips = app.all_automation_clips_in_lane(lane);
                let clips_done = all_clips.is_empty()
                    || (app.cur.selection.selected_automation_clips.len() == all_clips.len() && {
                        let cur: std::collections::HashSet<_> =
                            app.cur.selection.selected_automation_clips.iter().collect();
                        all_clips.iter().all(|c| cur.contains(c))
                    });
                if !clips_done {
                    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                        app.handle_event(AppEvent::SelectAutomationClips(all_clips));
                    }));
                } else {
                    let track = Some(lane.track);
                    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                        app.handle_event(AppEvent::SelectAllArrangement { track });
                    }));
                }
            }
        } else {
            let track = app.cur.peph.arrange_hovered_track.or_else(|| app.cursor_track_id());
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SelectAllArrangement { track });
            }));
        }
    }

    // ----- D / Alt+D: 編集面ごとの複製 (規則は `clipboard_ops` が持つ) -------
    // Automation Editor の上ではアレンジの範囲へ流さない (見えていない面が複製される)。
    if automation_editor_active.is_none() {
        clipboard_ops::dispatch_duplicate(app, ui, is_pianoroll_active);
    }

    // ----- Clip rename (F2) -------------------------------------------------
    // text_input focus 中は gui_01 が shortcut を抑制するので rename 編集中の F2 は発火しない。
    dispatch_rename_key(app, ui, surface, mixer_active);

    // ----- Automation: A キー (gui_01 #028 §7.3) ----------------------------
    // last-touched parameter (volume / pan / lane default knob 操作で更新) の
    // lane を所有 track に追加。 既存の lane は visible / enabled = true で
    // 復活、 該当 track の automation lane 群を即時展開。 `last_touched_param`
    // が None / stale な場合は handler 内で status_message を出して no-op。
    // gui_01 が text_input focus 中は自動 skip するので、 編集中に `a` を
    // 打っても発火しない。
    if ui.take_shortcut("daw.add_automation_from_last_touched") {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::AddAutomationFromLastTouched);
        }));
    }

    // ----- Split (E / Alt+E / Shift+E) / Glue (J) -----------------------------
    // ビューで意味が分かれる (ピアノロール = ノート / それ以外 = クリップ)。 振り分けは `split_keys`。
    // 分割 / 結合も同じ (ノートでもクリップでもない面なので何もしない)。
    if automation_editor_active.is_none() {
        split_keys::dispatch(app, ui, is_pianoroll_active);
    }

    // ----- Help -----
    on_shortcut(ui, "daw.toggle_help", AppEvent::ToggleHelp);
    video_view_shortcuts(ui);
    camera_shortcuts(ui);
    // Phase 2 PR-D 段階 1: Audio Editor 開いているとき Ctrl+D で
    // 選択範囲の音を複製する (audio_editor_clip is None のときは何もしない)。
    //
    // r.md #87: ランチャーのセルを選んでいるときは **セルの複製が勝つ**
    // (計画書 §3.5 の「Ctrl+D で複製」)。 同じキーに 2 つ目の binding を
    // 宣言できない (`ShortcutMap::matches` は先勝ち) ので、take は 1 度だけ行い
    // 行き先をここで振り分ける。
    let dup_pressed = ui.take_shortcut("daw.duplicate_audio_event");
    if !crate::view::launcher_keys::duplicate_cells_if_launcher(app, ui, surface, dup_pressed)
        && dup_pressed
        && app.cur.peph.audio_editor_clip.is_some()
    {
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::DuplicateAudioEditorEvent)
        }));
    }
    // PR-D 段階 2: Audio Editor 内 event 選択 navigation (Ctrl+] / Ctrl+[)。
    // 現選択 idx を ±1 wrap-around で移動。 audio_editor が開いてないと
    // 無効、 events が空なら no-op。
    if app.cur.peph.audio_editor_clip.is_some() && ui.take_shortcut("daw.next_audio_event") {
        let next = app.next_audio_editor_event_idx(1);
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SelectAudioEditorEvent(next))
        }));
    }
    if app.cur.peph.audio_editor_clip.is_some() && ui.take_shortcut("daw.prev_audio_event") {
        let prev = app.next_audio_editor_event_idx(-1);
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SelectAudioEditorEvent(prev))
        }));
    }
    // B12 (r.md #8): 選択オーディオクリップを auto-warp (transient を拍グリッドに整列)。
    // arrangement / audio editor どちらの選択でも可 (handler が audio 以外は no-op)。
    on_shortcut(ui, "daw.auto_warp_clip", AppEvent::AutoWarpSelectedClip);
    // modal が開いている間は escape を消費しない (modal 側で close する)。
    // 優先度: track rename → clip rename → Audio Editor close → CloseHelp。
    dispatch_escape_key(app, ui);
}

/// プロジェクトを保存する・離れるキーと、欄のある窓を閉じるキー。打ちかけの欄の字も入るように、**どの欄よりも先に**呼び、操作は欄の確定の後に回す。
fn dispatch_file_keys(app: &AppData, ui: &mut Ui<'_, AppData>) {
    // ラウドネスの解析中は Esc のほかを通さない (`dispatch_shortcuts` の冒頭)。
    if app.loudness_in_progress() {
        return;
    }
    let keys = [
        ("new", AppEvent::New),
        // `docs/plan_project_tabs.md` §5.3: ドラッグ中の Ctrl+Tab は handler 側がアレンジの運搬に昇格させる (Q10)。
        ("daw.tab_next", AppEvent::Tab(TabEvent::Next)),
        ("daw.tab_prev", AppEvent::Tab(TabEvent::Prev)),
        ("open", AppEvent::Open),
        ("save", AppEvent::Save),
        ("save_as", AppEvent::SaveAs),
        // r.md #61: File > 終了 / ✕ / Alt+F4 と同じ `AppEvent::Quit` に合流する。
        ("quit", AppEvent::Quit(crate::shutdown::QuitRequest::USER)),
        // r.md #48: 設定を開閉 (Edit メニュー「設定...」 と同じイベント)。
        ("daw.toggle_settings", AppEvent::ToggleSettings),
    ];
    for (name, event) in keys {
        if ui.take_shortcut(name) {
            commit_typed_field(app, ui);
            ui.push_epilogue_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
        }
    }
    dispatch_close_keys(app, ui);
}

/// 打ちかけの欄に、いまの字を確定させる。歌詞の欄は打つたびに字を控えていて、[`AppData::write_typed_lyric`] が書く。
fn commit_typed_field(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let peph = &app.cur.peph;
    if peph.lyric_strip.edit.is_none() && peph.lyric_sheet.is_empty() {
        ui.commit_typing();
    }
}

/// Ctrl+W は focus のある浮かぶ画面 (プラグインのエディタの中で押したときと同じ)、無ければプロジェクトのタブを閉じる。
/// Ctrl+Shift+W は開いている画面を全部閉じる。転送対象なので、エディタの窓で押しても同じ経路に合流する (r.md #55)。
fn dispatch_close_keys(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let (one, all) = (ui.take_shortcut("daw.tab_close"), ui.take_shortcut("daw.close_all_device_windows"));
    if !one && !all {
        return;
    }
    // 画面やタブと一緒に消える欄に、打ちかけの字を確定させる。
    commit_typed_field(app, ui);
    if one {
        match device_windows::focused(app, ui.focused_floating_window()) {
            Some(device_id) => {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| app.close_device_window(device_id)));
            }
            None => push_event(ui, AppEvent::Tab(TabEvent::Close(app.pk()))),
        }
    }
    if all {
        push_event(ui, AppEvent::CloseAllDeviceWindows);
    }
}

/// Esc を自分で受ける画面が開いているか (開いている間、`Esc` の振り分けは手を出さない)。
fn escape_is_taken(app: &AppData) -> bool {
    // plugin picker / font picker / send picker / トラックプリセットは modal が close_on_escape で閉じる。
    app.ui_ephemeral.is_plugin_picker_open
        || app.cur.peph.font_picker.is_some()
        || app.cur.peph.send_picker.is_some()
        || app.ui_ephemeral.track_preset_dialog.is_some()
        // r.md #157: コードのポップアップ (`view::chord_popup`)。
        || app.cur.peph.chord_band.popup.is_some()
        // ストラム / ヒューマナイズのパネル (`view::note_shape_panel`)。
        || app.note_shape_panel().is_some()
        // 音色の一覧と保存の画面 (`view::fm4::preset`)。
        || app.cur.peph.fm4_preset.is_open()
}

/// 打っている欄があれば、Esc をその欄の取り消しに使う (選択解除や窓を閉じるのは、もう 1 回押したとき)。どの欄よりも先に呼ぶ。
/// 改名と点の値の欄は、編集中の状態を持つ [`dispatch_escape_key`] が閉じる。
fn give_escape_to_field(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let closed_by_state = app.cur.inline_rename_active() || app.cur.peph.editing_automation_point.is_some();
    if !closed_by_state && !escape_is_taken(app) && !app.loudness_in_progress() {
        ui.hand_escape_to_field();
    }
}

/// グリッド (`G` / 細かく / 粗く / 三連) と表示の寄せ (`X` / `Z`) のキー。相手はポインタの下の面で決まる: エディタの
/// 段 (Piano Roll / Audio Editor / Automation Editor) の上ならエディタのグリッド、ほかはアレンジのグリッド。
fn dispatch_grid_and_view_keys(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    is_pianoroll_active: bool,
    in_automation_editor: bool,
    mixer_rect: Rect,
    zoom_automation: bool,
) {
    // Audio Editor はポインタの下の判定では Piano Roll の側だが、寄せる表示は別。
    let audio_editor_active = is_pianoroll_active && app.cur.peph.audio_editor_clip.is_some();
    let editor_grid = is_pianoroll_active || in_automation_editor;
    let mixer_active = ui.pointer().pos.is_some_and(|(px, py)| mixer_rect.contains(px, py));
    if ui.take_shortcut("daw.toggle_snap") {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if editor_grid {
                app.handle_event(AppEvent::ToggleEditorSnap);
            } else {
                app.handle_event(AppEvent::ToggleArrangeSnap);
            }
        }));
    }
    // Mixer の格子の上の X は受けるだけで何もしない (見ていないアレンジのズームを動かさない)。
    let on_mixer_grid = mixer_active
        && ui.pointer().pos.is_some_and(|(_, y)| y < mixer_rect.y + crate::view::mixer_launcher::grid_height(app));
    if ui.take_shortcut("daw.fit_view") && !on_mixer_grid {
        // ポインタがランチャー帯 (セッションビュー) の上なら帯の全体表示 (全シーンを列幅に
        // 収め、 行も lanes 高に収める)。 `R` の Arranger 判定と同じ「ポインタ位置の rect」 流儀。
        // 帯が畳まれている (格子が零 rect) ときは帯の上でもアレンジ側へ倒す。
        let launcher_pane = app.cur.peph.launcher_pane_rect;
        let is_launcher_active = !is_pianoroll_active
            && app.cur.peph.launcher_grid_rect.w > 0.0
            && ui.pointer().pos.is_some_and(|(px, py)| launcher_pane.contains(px, py));
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if in_automation_editor {
                app.fit_automation_editor();
            } else if audio_editor_active {
                app.fit_audio_editor();
            } else if is_pianoroll_active {
                app.handle_event(AppEvent::FitPianoRollToClip);
            } else if is_launcher_active {
                // `delete_current_surface` と同じく handler を直接呼ぶ (handle_event の
                // match は FN-BUDGET 上限に張り付いており、 1 行 arm でも超過する)。
                app.fit_launcher_to_scenes();
            } else {
                // arrangement: 直前のズームに戻る (履歴が空なら全体フィット)。
                app.handle_event(AppEvent::ArrangeZoomBack);
            }
        }));
    }
    // Z: arrangement の段階ズーム (1 回目=横、 2 回目=縦)。 piano roll が active
    // (= pointer が piano roll 上) のときは clip ズーム概念が無いので発火しない。
    // text_input focus 中は gui_01 が単キーを抑制する。
    if ui.take_shortcut("daw.zoom_selected_clip") {
        let in_clip_editor = is_pianoroll_active || in_automation_editor;
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if !in_clip_editor {
                app.handle_event(AppEvent::ZoomArrangeToSelectedClip {
                    automation: zoom_automation,
                });
            }
        }));
    }
    if ui.take_shortcut("daw.narrow_grid") {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if editor_grid {
                app.handle_event(AppEvent::NarrowEditorGrid);
            } else {
                app.handle_event(AppEvent::NarrowArrangeGrid);
            }
        }));
    }
    if ui.take_shortcut("daw.widen_grid") {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if editor_grid {
                app.handle_event(AppEvent::WidenEditorGrid);
            } else {
                app.handle_event(AppEvent::WidenArrangeGrid);
            }
        }));
    }
    if ui.take_shortcut("daw.toggle_triplet") {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            if editor_grid {
                app.handle_event(AppEvent::ToggleEditorTriplet);
            } else {
                app.handle_event(AppEvent::ToggleArrangeTriplet);
            }
        }));
    }
}

/// `Esc` の振り分け (`dispatch_shortcuts` の末尾を切り出したもの)。
fn dispatch_escape_key(app: &AppData, ui: &mut Ui<'_, AppData>) {
    // クリップのタブが見えていないエディタは閉じない (見えないものを閉じて Esc を食うと、
    // 仮想鍵盤や選択解除が 1 回遅れる)。
    let tab1_shown = app.cur.view.look.panels.clip_editor_shown();
    if !escape_is_taken(app) && ui.take_shortcut("escape") {
        if app.cur.inline_rename_active() {
            // どの rename でも Esc は取消だけ (入力欄が画面外に出て自分では Esc を受けられないものも、ここで解く)。
            ui.push_edit(Edit::mutate(|app: &mut AppData| app.cur.cancel_inline_renames()));
        } else if app.cur.peph.editing_automation_point.is_some() {
            // 点の数値入力のキャンセルだけ (rename の取り消しと同じ扱い)。エディタは閉じない。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.cur.peph.editing_automation_point = None;
            }));
        } else if app.has_waiting_lyric() {
            // 焼き込みが終わるのを待っている歌詞。後から勝手に曲へ入らないよう、ほかの何よりも先に取り消せる。
            push_event(ui, AppEvent::Lyrics(crate::event_lyrics::LyricEvent::DropWaiting));
        } else if tab1_shown && app.cur.peph.audio_editor_clip.is_some() {
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::CloseAudioEditor)
            }));
        } else if tab1_shown && app.automation_editor_target().is_some() {
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.close_automation_editor();
            }));
        } else if app.cur.peph.armed_mod_source.is_some() {
            // r.md #78: 変調ソースの待受 (◉) を Esc で取り消す。 待受中は
            // 「次に触ったツマミ」に繋がるモードなので、 window を閉じるより先に
            // モードを抜ける。 ラックの ◉ ボタンはカーソルトラック所有のソース
            // しか出ず、 トラックを移ると解除する手段が無くなるため必須。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::SetArmedModSource(None));
            }));
        } else if app.virtual_keyboard.open {
            // r.md #113: 仮想鍵盤 window が開いていれば Esc で閉じる (押している音も
            // 止まる)。 他の window より先 — 開いている間は素キー shortcut が横取り
            // されるので、 いちばん早く抜けられる位置に置く。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::VirtualKeyboard(
                    crate::event_virtual_keyboard::VirtualKeyboardEvent::Toggle,
                ))
            }));
        } else if app.ui_ephemeral.resource_panel_open {
            // resource monitor (r.md #3): 詳細パネルが開いていれば Esc で閉じる
            // (rename / audio editor の後、 選択解除より優先)。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::ToggleResourcePanel)
            }));
        } else if app.ui_prefs.loudness_report_open {
            // r.md #54: レポート window が開いていれば Esc で閉じる (同順)。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::ToggleLoudnessReport)
            }));
        } else if app.ui_prefs.undo_history_open {
            // r.md #29: 編集履歴 window が開いていれば Esc で閉じる
            // (resource panel と同順、 選択解除より優先)。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::ToggleUndoHistory)
            }));
        } else if app.ui_prefs.settings_open {
            // r.md #48: 設定 window が開いていれば Esc で閉じる (同順)。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::ToggleSettings)
            }));
        } else if let Some(device_id) = device_windows::focused(app, ui.focused_floating_window())
            .or_else(|| app.shown_device_windows().next_back().map(|w| w.device_id))
        {
            // 内蔵シンセの画面とエディタは 1 枚ずつ、focus のあるもの、無ければ一番上から閉じる (同順)。
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.close_device_window(device_id)));
        } else if app.cur.selection.time.is_some()
            || !app.cur.selection.opened.clips.is_empty()
            || !app.cur.selection.selected_launcher_cells.is_empty()
            || !app.cur.selection.selected_scene_ids.is_empty()
            // 空セルに居るランチャーの焦点 (選択集合は空でも選択と同じ枠が出ている) も Esc で外す。
            || app.launcher_focus_ring().is_some()
            || !app.selected_note_ids().is_empty()
            || !app.cur.selection.selected_automation_points.is_empty()
            || !app.cur.selection.selected_automation_clips.is_empty()
        {
            // Escape で選択解除 (clip / note / automation point / clip)。
            // 死蔵だった ClearSelection / ClearNoteSelection を生かす。
            // audio editor は上の分岐で先に閉じるので、 ここに来る時点で
            // audio event 選択は対象外 (close 時に clear 済)。
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::ClearSelection);
                app.handle_event(AppEvent::ClearNoteSelection);
                app.cur.selection.selected_automation_points.clear();
                app.cur.selection.selected_automation_clips.clear();
            }));
        } else {
            ui.push_edit(Edit::mutate(|app: &mut AppData| {
                app.handle_event(AppEvent::CloseHelp)
            }));
        }
    }
}

#[cfg(test)]
mod field_tests;
#[cfg(test)]
mod undo_event_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    use common::protocol::{AudioCommand, PluginCommand};
    use daw_ui_core::{FrameInput, UiHost};
    use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey};
    use daw_ui_renderer::Scene;
    use tokio::sync::mpsc;

    use crate::app::{ClipKey, NoteKey};
    use crate::dispatcher::{
        BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
    };

    /// テストの `dispatch_shortcuts` に渡す Mixer の段 (閉じている = 高さ 0)。`bottom_rect` はエディタの段。
    const NO_PANE: Rect = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };

    fn build_app() -> AppData {
        let (audio_tx, _audio_rx) = mpsc::unbounded_channel::<AudioCommand>();
        let (plugin_tx, _plugin_rx) = mpsc::unbounded_channel::<PluginCommand>();
        let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
        let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
        AppData::new(
            audio_tx,
            plugin_tx,
            None,
            None,
            event_dispatcher,
            job_dispatcher,
            None,
            None,
            common::audio_bridge::DEFAULT_SAMPLE_RATE,
        )
    }

    /// Esc 押下 1 フレームを `dispatch_shortcuts` に通し、 push された Edit を app に適用する。
    /// `UiHost::no_redraw()` の default binding は "escape" = Escape を含むので、
    /// Escape KeyEvent を渡すと frame 頭で "escape" shortcut が pending に積まれる。
    fn dispatch_escape(app: &mut AppData) {
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1280, height: 720 };
        let bottom_rect = Rect { x: 0.0, y: 400.0, w: 1280.0, h: 320.0 };
        let input = FrameInput {
            keyboard: vec![KeyEvent {
                state: ElementState::Pressed,
                text: None,
                physical_key: PhysicalKey::Escape, repeat: false
            }],
            ..FrameInput::default()
        };
        let edits = host.frame_to_edits(app, &mut scene, screen, input, |app, ui| {
            dispatch_shortcuts(app, ui, NO_PANE, bottom_rect, NO_PANE);
        });
        for e in edits {
            e.apply(app);
        }
    }

    /// r.md #67: 矢印キー 1 押しを 1 フレーム流し、`dispatch_shortcuts` が push した
    /// Edit を app に適用する。`daw_shortcut_map` を使うので **本番と同じキー定義**
    /// (typing_only / repeatable 含む) を通る。`repeat` 件数で auto-repeat を模す。
    fn dispatch_arrow(app: &mut AppData, physical_key: PhysicalKey, mods: Modifiers, count: usize) {
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        *host.shortcut_map_mut() = crate::view::shortcuts::daw_shortcut_map();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1280, height: 720 };
        let bottom_rect = Rect { x: 0.0, y: 400.0, w: 1280.0, h: 320.0 };
        let keyboard: Vec<KeyEvent> = (0..count)
            .map(|i| KeyEvent {
                state: ElementState::Pressed,
                text: None,
                physical_key,
                // 2 件目以降を OS auto-repeat とみなす (repeatable 宣言の検証)。
                repeat: i > 0,
            })
            .collect();
        let input = FrameInput {
            keyboard,
            pointer: daw_ui_core::PointerFrame { modifiers: mods, ..Default::default() },
            ..FrameInput::default()
        };
        let edits = host.frame_to_edits(app, &mut scene, screen, input, |app, ui| {
            dispatch_shortcuts(app, ui, NO_PANE, bottom_rect, NO_PANE);
        });
        for e in edits {
            e.apply(app);
        }
    }

    /// 素キー 1 押しを 1 フレーム流し、`dispatch_shortcuts` が push した Edit を app に
    /// 適用する。`daw_shortcut_map` (本番と同じ定義) を通る。typing 中の素キー抑止
    /// (`bare_char_key`) は daw-ui core 側のテストが担う。
    fn dispatch_char_key(app: &mut AppData, ch: char) {
        dispatch_char_key_with(app, ch, Modifiers::default());
    }

    /// [`dispatch_char_key`] の修飾キー付き。
    fn dispatch_char_key_with(app: &mut AppData, ch: char, mods: Modifiers) {
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        *host.shortcut_map_mut() = crate::view::shortcuts::daw_shortcut_map();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1280, height: 720 };
        let bottom_rect = Rect { x: 0.0, y: 400.0, w: 1280.0, h: 320.0 };
        let input = FrameInput {
            keyboard: vec![KeyEvent {
                state: ElementState::Pressed,
                text: Some(ch.to_string()),
                physical_key: PhysicalKey::Char(ch.to_ascii_uppercase()),
                repeat: false,
            }],
            pointer: daw_ui_core::PointerFrame { modifiers: mods, ..Default::default() },
            ..FrameInput::default()
        };
        let edits = host.frame_to_edits(app, &mut scene, screen, input, |app, ui| {
            dispatch_shortcuts(app, ui, NO_PANE, bottom_rect, NO_PANE);
        });
        for e in edits {
            e.apply(app);
        }
    }

    /// r.md #113: `K` は仮想鍵盤 window の開閉。 開いている間に Esc を押すと閉じる
    /// (他の window より先に)。
    #[test]
    fn k_toggles_virtual_keyboard_and_escape_closes_it() {
        let mut app = build_app();
        dispatch_char_key(&mut app, 'k');
        assert!(app.virtual_keyboard.open, "K で開く");
        dispatch_char_key(&mut app, 'k');
        assert!(!app.virtual_keyboard.open, "もう一度 K で閉じる");
        dispatch_char_key(&mut app, 'k');
        app.ui_prefs.undo_history_open = true;
        dispatch_escape(&mut app);
        assert!(!app.virtual_keyboard.open, "Esc は仮想鍵盤を先に閉じる");
        assert!(app.ui_prefs.undo_history_open, "編集履歴は次の Esc まで開いたまま");
    }

    /// `B` = Mixer / `Alt+B` = エディタ / `Ctrl+Alt+B` = アレンジを畳む。Mixer とエディタは互いを閉じない。
    #[test]
    fn b_keys_toggle_the_panels() {
        let alt = Modifiers { alt: true, ..Modifiers::default() };
        let ctrl_alt = Modifiers { ctrl: true, alt: true, ..Modifiers::default() };
        let mut app = build_app();
        app.cur.view.look.panels = common::model::PanelLayout { mixer_open: false, editor_open: false, ..Default::default() };
        let open = |app: &AppData| (app.cur.view.look.panels.mixer_open, app.cur.view.look.panels.editor_open);
        dispatch_char_key_with(&mut app, 'b', ctrl_alt);
        assert!(!app.cur.view.look.panels.arrangement_collapsed, "下の段が無ければ畳めない");
        dispatch_char_key(&mut app, 'b');
        assert_eq!(open(&app), (true, false), "B で Mixer が開く");
        dispatch_char_key_with(&mut app, 'b', alt);
        assert_eq!(open(&app), (true, true), "Alt+B でエディタも開く (Mixer は閉じない)");
        dispatch_char_key_with(&mut app, 'b', ctrl_alt);
        assert!(app.cur.view.look.panels.arrangement_hidden(), "Ctrl+Alt+B でアレンジを畳む");
        dispatch_char_key_with(&mut app, 'b', ctrl_alt);
        assert!(!app.cur.view.look.panels.arrangement_hidden(), "もう一度 Ctrl+Alt+B で戻す");
        dispatch_char_key(&mut app, 'b');
        assert_eq!(open(&app), (false, true), "B で Mixer だけ閉じる");
        // 畳んだまま下の段を全部閉じると「畳む」をやめる (次にクリップを開いたときにアレンジが消えない)。
        dispatch_char_key_with(&mut app, 'b', ctrl_alt);
        assert!(app.cur.view.look.panels.arrangement_hidden());
        dispatch_char_key_with(&mut app, 'b', alt);
        assert!(!app.cur.view.look.panels.arrangement_collapsed, "下の段が無くなったら畳む指定も外れる");
        app.handle_event(AppEvent::SelectEditorTab(common::model::EditorTab::Clip));
        assert!(!app.cur.view.look.panels.arrangement_hidden(), "クリップを開いてもアレンジは見えたまま");
    }

    /// [`app_with_selected_note`] が選んでいるノート。
    const SELECTED_NOTE: NoteKey = NoteKey { clip: ClipKey { track_id: 1, clip_id: 10 }, note: 1 };

    /// note を 1 つ持つ MIDI クリップを 1 本置き、その note を選択した状態にする。
    fn app_with_selected_note(start_beat: f64) -> AppData {
        let mut app = build_app();
        app.edit_song(move |song| {
            song.tracks.clear();
            let cid = song.alloc_content_id();
            song.clip_contents.insert(
                cid,
                common::model::ClipContent::Midi(common::model::MidiContent {
                    notes: vec![common::model::Note {
                        id: SELECTED_NOTE.note,
                        pitch: 60,
                        start_beat,
                        duration_beats: 1.0,
                        velocity: 100,
                        ..common::model::Note::default()
                    }],
                    next_note_id: SELECTED_NOTE.note + 1,
                    ..common::model::MidiContent::default()
                }),
            );
            song.tracks.push(crate::app::track_with(|t| {
                t.id = 1;
                t.clips = vec![common::model::Clip {
                    id: 10,
                    content_id: cid,
                    start_beat: 0.0,
                    length_beats: 32.0,
                    ..common::model::Clip::default()
                }];
            }));
        });
        app.set_clip_selection(vec![SELECTED_NOTE.clip]);
        app.cur.view.editor_snap_enabled = true;
        app.cur.view.editor_snap_choice = crate::view::snap::CHOICE_EDITOR_DEFAULT; // 1/16
        app.handle_event(AppEvent::SetNoteSelection(vec![SELECTED_NOTE]));
        app
    }

    fn note_start(app: &AppData) -> f64 {
        let song = app.cur.song_doc.song();
        song.clip_notes(&song.tracks[0].clips[0])[0].start_beat
    }

    /// Audio Editor の上の `f` は Audio Editor の hover から再生位置を出す (Piano Roll の hover は
    /// Audio Editor 表示中は更新されないので、それを読むと何も起きなかった)。
    #[test]
    fn play_from_cursor_on_audio_editor_uses_its_hover() {
        let mut app = app_with_selected_note(4.0);
        app.edit_song(|song| song.tracks[0].clips[0].start_beat = 8.0);
        app.cur.peph.audio_editor_clip = Some(ClipKey { track_id: 1, clip_id: 10 });
        app.cur.peph.audio_editor_hover_beat_in_clip = Some(2.5);
        assert!(app.cur.peph.pianoroll_hover_beat_song_raw.is_none());
        let ev = play_from_cursor_event(&app, /* alt: */ true, /* is_pianoroll_active: */ true);
        assert!(
            matches!(ev, Some(AppEvent::PlayFromCursor { beat }) if (beat - 10.5).abs() < 1e-9),
            "クリップ頭 8 + hover 2.5 から再生する: {ev:?}",
        );
    }

    /// キー → shortcut → AppEvent の配線 (矢印が本番のキー定義で届き、ノートが動く)。
    #[test]
    fn arrow_key_nudges_the_selected_note() {
        let mut app = app_with_selected_note(4.0);
        dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 1);
        assert!((note_start(&app) - 4.25).abs() < 1e-9, "→ で 1/16 拍 右へ: got {}", note_start(&app));
        let shift = Modifiers { shift: true, ..Modifiers::empty() };
        dispatch_arrow(&mut app, PhysicalKey::ArrowLeft, shift, 1);
        assert!((note_start(&app) - 0.25).abs() < 1e-9, "Shift+← で 1 小節 左へ: got {}", note_start(&app));
    }

    /// 押しっぱなし (auto-repeat) が **回数ぶん** 適用される。1 回しか消費しないと
    /// 移動量がフレームレート次第で目減りする (`take_shortcut_count` の検証)。
    #[test]
    fn held_arrow_applies_every_repeat_in_the_frame() {
        let mut app = app_with_selected_note(4.0);
        dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 3);
        assert!(
            (note_start(&app) - 4.75).abs() < 1e-9,
            "1 フレームに 3 回届いたら 3 ステップ動く: got {}",
            note_start(&app)
        );
    }

    /// 矢印でセルの選択が空セルへ移っても、次の矢印もランチャーが取る (焦点と選択は 1 つ)。空セルでは選択集合が空で
    /// `edit_surface` が面を返さないので、`launcher_is_target` が焦点を数えないと空セルで矢印が止まる。
    #[test]
    fn arrows_keep_moving_the_launcher_selection_through_empty_cells() {
        let mut app = app_with_selected_launcher_cell();
        for scene_index in [1, 2] {
            dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 1);
            assert_eq!(app.cur.launcher.focus.map(|f| f.scene_index), Some(scene_index), "→ で右の空セルへ");
            assert!(app.cur.selection.selected_launcher_cells.is_empty(), "空セルでは選択集合は空");
        }
    }

    /// トラック 1 本・シーン 3 本で、シーン 0 にセルを置いて帯で選んだ状態。
    fn app_with_selected_launcher_cell() -> AppData {
        use crate::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
        let mut app = build_app();
        app.edit_song(|song| {
            song.tracks.clear();
            song.tracks.push(crate::app::track_with(|t| t.id = 1));
            for _ in 0..3 {
                song.push_scene();
            }
        });
        let row = LauncherRow::Track(1);
        app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell { row, scene_index: 0 }));
        let cell = app.cell_in_row_at_scene(row, app.cur.song_doc.song().scenes[0].id).expect("セル");
        let modifier = crate::widgets::select_modifier::SelectModifier::Single;
        app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell, modifier, pane: LauncherPane::Band }));
        app
    }

    /// 空セルに居る焦点 (選択集合は空、選択と同じ枠が出ている) は Esc で外れ、矢印も離す。
    #[test]
    fn escape_releases_the_launcher_focus_on_an_empty_cell() {
        let mut app = app_with_selected_launcher_cell();
        dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 1);
        assert!(app.launcher_focus_ring().is_some(), "前提: 空セルに焦点の枠");
        dispatch_escape(&mut app);
        assert_eq!(app.launcher_focus_ring(), None, "Esc で枠が消える");
        dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 1);
        assert_eq!(app.cur.launcher.focus, None, "矢印もランチャーへ行かない");
    }

    /// 改名中は、入力欄が画面外へ出て typing lock が外れていても、矢印がランチャーのセルを動かさない。
    #[test]
    fn arrows_do_not_move_launcher_cells_while_renaming() {
        let mut app = app_with_selected_launcher_cell();
        let before = app.cur.launcher.focus;
        app.begin_rename(RenameTarget::Track(1), RenameSurface::Mixer);
        dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 1);
        assert_eq!(app.cur.launcher.focus, before);
    }

    /// r.md #132: ピアノロールの上で `Shift+E` → 本番のキー定義から `AppEvent::SplitJoin` が届き、
    /// 選択ノートがグリッド (1/16 拍) ごとに割れる。 `handle_event` を通るので 1 undo step。
    #[test]
    fn shift_e_over_piano_roll_splits_the_selected_note_at_the_grid() {
        let mut app = app_with_selected_note(4.0);
        app.show_editor_tab(common::model::EditorTab::Clip); // クリップのタブ (Piano Roll)
        let before = app.cur.song_doc.history_current();
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        *host.shortcut_map_mut() = crate::view::shortcuts::daw_shortcut_map();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1280, height: 720 };
        let bottom_rect = Rect { x: 0.0, y: 400.0, w: 1280.0, h: 320.0 };
        let input = FrameInput {
            keyboard: vec![KeyEvent {
                state: ElementState::Pressed,
                text: Some("E".to_string()),
                physical_key: PhysicalKey::Char('E'),
                repeat: false,
            }],
            pointer: daw_ui_core::PointerFrame {
                pos: Some((100.0, 500.0)), // エディタの段の中
                modifiers: Modifiers { shift: true, ..Modifiers::empty() },
                ..Default::default()
            },
            ..FrameInput::default()
        };
        let edits = host.frame_to_edits(&app, &mut scene, screen, input, |app, ui| {
            dispatch_shortcuts(app, ui, NO_PANE, bottom_rect, NO_PANE);
        });
        for e in edits {
            e.apply(&mut app);
        }
        let song = app.cur.song_doc.song();
        let spans: Vec<(f64, f64)> = song
            .clip_notes(&song.tracks[0].clips[0])
            .iter()
            .map(|n| (n.start_beat, n.duration_beats))
            .collect();
        assert_eq!(spans, vec![(4.0, 0.25), (4.25, 0.25), (4.5, 0.25), (4.75, 0.25)]);
        assert_eq!(app.cur.song_doc.history_current() - before, 1, "1 回のキー操作 = 1 undo step");
    }

    /// Ctrl+U は最後に選んだ面 (ノート / オートメーションの点) だけを格子へ寄せる (last-selection-wins)。
    /// 格子はスナップ OFF でも選んでいる分割 (ピアノロール 1/4 = 1 拍、アレンジ 1/2 = 2 拍)。
    #[test]
    fn ctrl_u_quantizes_the_last_selected_surface() {
        use common::model::{AutomationClip, AutomationContent, AutomationLane, AutomationPoint, ClipContent};
        let mut app = app_with_selected_note(4.4);
        app.cur.view.editor_snap_enabled = false;
        app.cur.view.editor_snap_choice = 1; // 1/4
        app.cur.view.arrange_snap_enabled = false;
        app.cur.view.arrange_snap_choice = 0; // 1/2
        app.cur.view.look.expanded_automation_tracks.insert(1);
        app.edit_song(|song| {
            let cid = song.alloc_content_id();
            let point = AutomationPoint { id: 1, time_beat: 4.6, value: 1.0, ..AutomationPoint::default() };
            song.clip_contents
                .insert(cid, ClipContent::Automation(AutomationContent { points: vec![point], next_point_id: 2 }));
            let target = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume);
            song.tracks[0].automation_lanes = vec![AutomationLane {
                id: 1,
                clips: vec![AutomationClip { id: 1, start_beat: 0.0, length_beats: 32.0, content_id: cid, ..AutomationClip::default() }],
                next_clip_id: 2,
                ..AutomationLane::new(target, 1.0)
            }];
        });
        let point_time = |app: &AppData| {
            let lane = &app.cur.song_doc.song().tracks[0].automation_lanes[0];
            app.cur.song_doc.song().clip_contents[&lane.clips[0].content_id].automation_points().expect("points")[0].time_beat
        };
        let ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let clip = common::model::AutomationClipKey { track: 1, lane: 1, clip: 1 };
        let point = common::model::AutomationPointKey { clip, point: 1 };

        // 点を選んだ後にノートを選び直す → ノートだけ。
        app.handle_event(AppEvent::SelectAutomationPoints(vec![point]));
        app.handle_event(AppEvent::SetNoteSelection(vec![SELECTED_NOTE]));
        dispatch_arrow(&mut app, PhysicalKey::Char('U'), ctrl, 1);
        assert!((note_start(&app) - 4.0).abs() < 1e-9, "ノートは 1 拍の格子へ: {}", note_start(&app));
        assert!((point_time(&app) - 4.6).abs() < 1e-9, "点は動かない");

        // 点を選び直す → 点だけ。
        app.handle_event(AppEvent::SelectAutomationPoints(vec![point]));
        dispatch_arrow(&mut app, PhysicalKey::Char('U'), ctrl, 1);
        assert!((point_time(&app) - 4.0).abs() < 1e-9, "点は 2 拍の格子へ: {}", point_time(&app));
        assert!((note_start(&app) - 4.0).abs() < 1e-9);
    }

    /// ノートを選んでいなければ矢印は何もしない (ユーザー決定: 再生位置移動等に割り当てない)。
    #[test]
    fn arrow_does_nothing_without_a_note_selection() {
        let mut app = app_with_selected_note(4.0);
        app.handle_event(AppEvent::ClearNoteSelection);
        app.cur.selection.last_edit_select = None;
        dispatch_arrow(&mut app, PhysicalKey::ArrowRight, Modifiers::empty(), 1);
        assert!((note_start(&app) - 4.0).abs() < 1e-9, "選択が無ければ動かない");
    }

    #[test]
    fn escape_clears_note_selection() {
        let mut app = app_with_selected_note(4.0);
        app.show_editor_tab(common::model::EditorTab::Clip);
        dispatch_escape(&mut app);
        assert!(app.selected_note_ids().is_empty());
    }

    /// ヒューマナイズのパネルを開いている間の Esc は、パネルだけを閉じる (選択は残す)。
    #[test]
    fn escape_closes_note_shape_panel_and_keeps_the_selection() {
        use crate::handler::note_shape::NoteShapeEvent;
        let mut app = app_with_selected_note(4.0);
        app.show_editor_tab(common::model::EditorTab::Clip);
        let (kind, anchor) = (crate::note_shape::NoteShapeKind::Humanize, Rect { x: 300.0, y: 10.0, w: 60.0, h: 20.0 });
        app.handle_event(AppEvent::NoteShape(NoteShapeEvent::Open { kind, anchor }));
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        let escape = KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::Escape, repeat: false };
        for (keyboard, open) in [(Vec::new(), true), (vec![escape], false)] {
            let screen = PhysicalSize { width: 1280, height: 720 };
            let input = FrameInput { keyboard, ..FrameInput::default() };
            let edits = host.frame_to_edits(&app, &mut Scene::new(), screen, input, |app, ui| {
                dispatch_shortcuts(app, ui, NO_PANE, Rect { x: 0.0, y: 400.0, w: 1280.0, h: 320.0 }, NO_PANE);
                crate::view::note_shape_panel::draw(app, ui);
            });
            for e in edits {
                e.apply(&mut app);
            }
            assert_eq!(app.note_shape_panel().is_some(), open);
        }
        assert_eq!(app.selected_note_ids(), [SELECTED_NOTE]);
    }

    #[test]
    fn escape_closes_audio_editor() {
        let mut app = build_app();
        app.show_editor_tab(common::model::EditorTab::Clip);
        app.cur.peph.audio_editor_clip = Some(ClipKey { track_id: 0, clip_id: 0 });
        dispatch_escape(&mut app);
        assert!(app.cur.peph.audio_editor_clip.is_none());
    }

    /// resource monitor (r.md #3) 詳細パネルが開いている間の Esc はパネルを
    /// 閉じ、 選択は維持する (audio editor の後、 選択解除より優先 = 2 段階で
    /// 次の Esc が選択解除に回る)。
    #[test]
    fn escape_closes_resource_panel_before_clearing_selection() {
        let mut app = app_with_selected_note(4.0);
        app.ui_ephemeral.resource_panel_open = true;
        dispatch_escape(&mut app);
        assert!(!app.ui_ephemeral.resource_panel_open, "Esc は開いている詳細パネルを閉じる");
        assert_eq!(
            app.selected_note_ids(),
            vec![SELECTED_NOTE],
            "パネルを閉じる Esc は選択を解除しない",
        );
    }

    /// r.md #48: 設定 window が開いている間の Esc は window を閉じ、選択は維持する
    /// (編集履歴 window / resource panel と同順)。 ここが抜けると Esc で閉じられず、
    /// 代わりに選択が消える。
    #[test]
    fn escape_closes_settings_window_before_clearing_selection() {
        let mut app = app_with_selected_note(4.0);
        app.ui_prefs.settings_open = true;
        dispatch_escape(&mut app);
        assert!(!app.ui_prefs.settings_open, "Esc は開いている設定 window を閉じる");
        assert_eq!(
            app.selected_note_ids(),
            vec![SELECTED_NOTE],
            "設定 window を閉じる Esc は選択を解除しない",
        );
    }

    /// `build_root` を 1 フレーム回して Edit を適用し、フレームの終わりに popup が開いているかを返す。
    fn root_frame(host: &mut UiHost<AppData>, app: &mut AppData) -> bool {
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1400, height: 1000 };
        let mut open = false;
        let edits = host.frame_to_edits(app, &mut scene, screen, FrameInput::default(), |app, ui| {
            build_root(app, ui, screen);
            open = ui.has_open_popups();
        });
        for e in edits {
            e.apply(app);
        }
        open
    }

    /// コードのポップアップを開いたままアレンジを畳むと、ポップアップは閉じる。描かれないまま開いていると、
    /// 背景の入力 (メニューバー / Mixer / マスター) と Esc が全部止まる。
    #[test]
    fn collapsing_the_arrangement_closes_the_chord_popup() {
        let mut app = build_app();
        let id = app
            .edit_song(|s| s.place_chord(common::model::ChordEvent::new(0.0, 4.0, common::model::Chord::new(0, common::model::ChordKind::Major))))
            .flatten()
            .expect("コードを置ける");
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        root_frame(&mut host, &mut app);
        app.open_chord_popup(id);
        root_frame(&mut host, &mut app);
        assert!(root_frame(&mut host, &mut app), "前提: ポップアップが開いている");

        app.handle_event(AppEvent::ToggleArrangementCollapsed);
        root_frame(&mut host, &mut app);
        let still_open = root_frame(&mut host, &mut app);
        assert!(app.cur.peph.chord_band.popup.is_none(), "畳んだらポップアップの状態も閉じる");
        assert!(!still_open, "popup が残らない (残ると背景の入力が全部止まる)");
    }

    /// アレンジを畳んでいる間、アレンジにしか出ない選択 (セクション) は Delete の宛先にならない。
    #[test]
    fn hidden_arrangement_selection_is_not_a_delete_target() {
        let mut app = build_app();
        app.edit_song(|s| {
            s.sections.push(common::model::Section { id: 1, name: "A".into(), color: [0.5; 3], start_beat: 0.0, len_beats: 4.0 });
        });
        app.cur.selection.selected_section_ids = vec![1];
        app.cur.selection.last_edit_select = Some(EditSurface::Sections);
        assert_eq!(app.edit_surface(false), Some(EditSurface::Sections), "前提: 見えている間は宛先");
        app.handle_event(AppEvent::ToggleArrangementCollapsed);
        assert_eq!(app.edit_surface(false), None, "畳んだら見えないので宛先にしない");
        app.delete_current_surface(false);
        assert_eq!(app.cur.song_doc.song().sections.len(), 1, "見えないセクションは消えない");
        app.handle_event(AppEvent::ToggleArrangementCollapsed);
        assert_eq!(app.edit_surface(false), Some(EditSurface::Sections), "戻せば同じ選択のまま宛先");
    }

    /// アレンジを畳んでいる間の F2 は、トラック名を Mixer の strip で改名する (アレンジの入力欄は描かれない)。
    #[test]
    fn f2_while_collapsed_renames_in_the_mixer() {
        let mut app = build_app();
        let track = app.cur.song_doc.song().tracks[0].id;
        app.cur.selection.selected_track_ids = vec![track];
        app.handle_event(AppEvent::ToggleArrangementCollapsed);
        assert!(app.cur.view.look.panels.arrangement_hidden(), "前提: Mixer が開いていて畳める");
        let mut host: UiHost<AppData> = UiHost::no_redraw();
        *host.shortcut_map_mut() = crate::view::shortcuts::daw_shortcut_map();
        let mut scene = Scene::new();
        let screen = PhysicalSize { width: 1400, height: 1000 };
        let input = FrameInput {
            keyboard: vec![KeyEvent { state: ElementState::Pressed, text: None, physical_key: PhysicalKey::F(2), repeat: false }],
            ..FrameInput::default()
        };
        for e in host.frame_to_edits(&app, &mut scene, screen, input, |app, ui| dispatch_shortcuts(app, ui, NO_PANE, NO_PANE, NO_PANE)) {
            e.apply(&mut app);
        }
        let r = app.cur.peph.inline_rename.as_ref().expect("F2 で改名が始まる");
        assert_eq!((r.target, r.surface), (RenameTarget::Track(track), RenameSurface::Mixer));
    }
}
