//! 上部 menu bar (File / Edit / View / Help)。root.rs から分離 (r.md #96、サイズ budget)。
//! 各 item は `AppEvent` を push するだけで、状態は持たない。

use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::event_launcher::LauncherEvent;
use crate::view::{push_event, shortcuts};

/// r.md #87: View メニューに出すランチャー帯の見せ方 3 項目 (計画書 Q5-b)。
/// 並びは `LauncherLayout::cycle` の巡回順と揃える (メニューとキーで順序が
/// 食い違うと「Tab を何回押せばどれになるか」が読めない)。
const LAUNCHER_LAYOUT_MENU: &[(&str, common::model::LauncherLayout)] = &[
    ("ランチャーとアレンジ (両方)", common::model::LauncherLayout::Both),
    ("ランチャーのみ", common::model::LauncherLayout::LauncherOnly),
    ("アレンジのみ", common::model::LauncherLayout::ArrangerOnly),
];

/// `AppEvent` を 1 つ投げるだけの menu item。 `shortcut` はその item と同じ event を
/// 発火するキーバインドの名前 (`shortcuts.rs` の `ShortcutDef.name`) で、 右端の hint は
/// そこから引く。 ラベルにキーを直書きしない (定義を変えたら hint だけ古くなる)。
fn event_item<'a>(
    m: &mut daw_ui_core::widgets::menu::MenuBuilder<'a, AppData>,
    label: &'a str,
    shortcut: &str,
    event: AppEvent,
) {
    m.item_with(daw_ui_core::MenuItemSpec {
        label,
        on_click: Box::new(move |ui| push_event(ui, event)),
        enabled: true,
        shortcut_hint: shortcuts::shortcut_hint(shortcut),
    });
}

/// r.md #96: View メニューの右カラムの段の開閉 (「ミキサー」= `B` / 「エディタ」= `Alt+B` / 「アレンジを畳む」=
/// `Ctrl+Alt+B` と同じ経路)。閉じている段は画面から消えるので、マウスだけで戻す口をここに置く。
/// `draw` の中に直接書かないのは `add_launcher_layout_items` と同じ理由 (不変条件 9)。
fn add_panel_items<'a>(m: &mut daw_ui_core::widgets::menu::MenuBuilder<'a, AppData>) {
    event_item(m, "ミキサー", "daw.toggle_mixer_panel", AppEvent::ToggleMixerPanel);
    event_item(m, "ミキサーのセッションビュー", "", AppEvent::Launcher(LauncherEvent::ToggleMixerGrid));
    event_item(m, "エディタ", "daw.toggle_editor_panel", AppEvent::ToggleEditorPanel);
    event_item(m, "アレンジを畳む", "daw.toggle_arrangement_collapsed", AppEvent::ToggleArrangementCollapsed);
    // Global Sampler / MIDI Capture (`docs/plan_global_sampler.md`): エディタの段の
    // タブ。見せていれば閉じ、それ以外はそのタブで開く (キーは割り当てない = hint 無し)。
    event_item(m, "Sampler", "daw.toggle_sampler_panel", AppEvent::Sampler(crate::event_sampler::SamplerEvent::TogglePanel));
    event_item(m, "MIDI Capture", "daw.toggle_midi_capture_panel", AppEvent::Sampler(crate::event_sampler::SamplerEvent::ToggleMidiCapturePanel));
}

/// r.md #87: View メニューの「両方 / ランチャーのみ / アレンジのみ」 3 項目。
///
/// `draw` の中に直接書かないのは不変条件 9 (インデント 6 段) のため
/// — メニュー構築は `menu_bar → menu → item → push_edit → handle_event` で
/// 既に 5 段あり、そこにループを足すと即座に超える。
fn add_launcher_layout_items<'a>(m: &mut daw_ui_core::widgets::menu::MenuBuilder<'a, AppData>) {
    for (label, layout) in LAUNCHER_LAYOUT_MENU {
        let layout = *layout;
        // 巡回キー (`Tab`) のヒントは 3 項目に共通なので、代表して
        // 「両方」の行にだけ出す。
        let hint = (layout == common::model::LauncherLayout::Both)
            .then(|| crate::view::shortcuts::shortcut_hint("daw.cycle_launcher_layout"))
            .flatten();
        m.item_with(daw_ui_core::MenuItemSpec {
            label,
            on_click: Box::new(move |ui| set_launcher_layout(ui, layout)),
            enabled: true,
            shortcut_hint: hint,
        });
    }
}

/// レイアウトを直接その状態にする (巡回順の SSoT は `LauncherLayout::cycle`)。
fn set_launcher_layout(ui: &mut Ui<'_, AppData>, layout: common::model::LauncherLayout) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Launcher(LauncherEvent::SetLayout(layout)));
    }));
}

/// 「最近開いた / 最近保存した」 ファイルを 1 click で開く menu item を 1 つ足す。
/// File メニュー先頭の直接項目 (r.md #95) と「Recently Saved ►」「Open Recent ►」
/// の各行はすべてここを通り、 open 経路 (`AppEvent::OpenRecent` → dirty guard →
/// load) は 1 本だけ。
fn recent_open_item<'a>(
    m: &mut daw_ui_core::widgets::menu::MenuBuilder<'a, AppData>,
    path: &'a std::path::Path,
) {
    // label はファイル名 (`&app` と同じ寿命で path から借りる)。
    let label = path
        .file_name()
        .and_then(std::ffi::OsStr::to_str)
        .or_else(|| path.to_str())
        .unwrap_or("(unreadable file name)");
    let path = path.to_path_buf();
    m.item(label, move |ui| push_event(ui, AppEvent::OpenRecent(path)));
}

/// File メニュー先頭に cascade なしで直接並べる「最近保存した」件数 (r.md #111)。
const RECENT_SAVED_INLINE: usize = 3;

/// 上部 menu bar (File / Edit / View) を library widget で描画。
/// `Ui<'a, AppData>` の `'a` は `&AppData` borrow 寿命と同一なので、
/// `app: &'a AppData` を明示して menu の dynamic label (= 最近のファイルの名前。
/// `app.ui_prefs.recent_files.paths` から借りる) が `'a` に乗ることを borrow checker に伝える。
pub fn draw<'a>(app: &'a AppData, ui: &mut Ui<'a, AppData>, rect: Rect) {

    // M9 P1-5 (gui_01 側 breaking 変更): on_click closure に &mut Ui が渡る形に。
    let labels_end = ui.menu_bar(rect, |mb| {
        mb.menu("File", |m| {
            // r.md #69: 「最近保存した」「最近開いた」を **File メニューの先頭**へ。
            // DAW を開いたら大抵は前回の続きをやるので、最も使う導線を一番上に置く
            // (Ableton Live / Bitwig / Studio One の起動 Hub と同じ発想)。
            // New / Open... の相対順序は変えず、2 段ずつ繰り下がるだけ。
            //
            // 空のときに項目ごと消さず disabled で残すのは、(a)「そういう機能がある」
            // と気づけること、(b) 状況で項目位置が動くと誤クリックの元になること、
            // の 2 点による。空の `sub_menu` は `h: 0` の退化 popup になるので
            // 代わりに disabled の top-level item へ差し替える。
            if app.ui_prefs.recent_saved.paths.is_empty() {
                m.item_with(daw_ui_core::MenuItemSpec {
                    label: "Recently Saved (empty)",
                    on_click: Box::new(|_ui| {}),
                    enabled: false,
                    shortcut_hint: None,
                });
            } else {
                // r.md #95 / #111: 直近に保存したファイル (= Recently Saved の先頭
                // `RECENT_SAVED_INLINE` 件) を sub menu の **さらに上**に直接開ける行として
                // 置く。cascade を開かずに 1 click で前回の続きへ戻る導線。label / path /
                // click 経路はすべて sub menu と同一 (`recent_open_item`) で、別経路を
                // 作らない。空のときはこの行を出さず、上の disabled 表示だけにする
                // (empty 表示が二重にならないように)。
                for path in app.ui_prefs.recent_saved.paths.iter().take(RECENT_SAVED_INLINE) {
                    recent_open_item(m, path);
                }
                m.sub_menu("Recently Saved", |sub| {
                    for path in &app.ui_prefs.recent_saved.paths {
                        recent_open_item(sub, path);
                    }
                });
            }
            if app.ui_prefs.recent_files.paths.is_empty() {
                m.item_with(daw_ui_core::MenuItemSpec {
                    label: "Open Recent (empty)",
                    on_click: Box::new(|_ui| {}),
                    enabled: false,
                    shortcut_hint: None,
                });
            } else {
                m.sub_menu("Open Recent", |sub| {
                    for path in &app.ui_prefs.recent_files.paths {
                        recent_open_item(sub, path);
                    }
                });
            }
            m.separator();
            event_item(m, "New", "new", AppEvent::New);
            event_item(m, "Open...", "open", AppEvent::Open);
            // `docs/plan_project_tabs.md` §5.3: タブを閉じる (Ctrl+W)。New が「新しいタブ」。
            event_item(
                m,
                "タブを閉じる",
                "daw.tab_close",
                AppEvent::Tab(crate::event_tabs::TabEvent::Close(app.pk())),
            );
            m.separator();
            event_item(m, "Save", "save", AppEvent::Save);
            event_item(m, "Save As...", "save_as", AppEvent::SaveAs);
            m.item_with(daw_ui_core::MenuItemSpec {
                label: "保存した時点に戻す...",
                on_click: Box::new(|ui| push_event(ui, AppEvent::Tab(crate::event_tabs::TabEvent::Revert))),
                enabled: app.cur.song_doc.file_path.is_some(),
                shortcut_hint: None,
            });
            m.separator();
            m.item("Import Audio...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::OpenImportAudioDialog)
                }));
            });
            m.item("Import Video...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::OpenImportVideoDialog)
                }));
            });
            m.item("Import Image...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::OpenImportImageDialog)
                }));
            });
            // r.md #66: Export MIDI と対称の取り込み導線 (D&D と同じ pipeline)。
            m.item("Import MIDI...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::OpenImportMidiDialog)
                }));
            });
            m.item("トラックプリセットを追加...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::TrackPreset(crate::event_track_preset::TrackPresetEvent::Browse { above: None }))
                }));
            });
            // Text クリップは File メニューではなく、 アレンジの空きレーン右クリック →
            // "Text クリップ" で生成する (docs/plan_text_clip_creation.md)。 text トラックは
            // 存在せず、 他 clip と同じくタイムライン上で生成する。
            m.separator();
            event_item(m, "Export WAV...", "daw.export_wav", AppEvent::ExportWav);
            m.item("Export Video...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::OpenExportMp4Dialog)
                }));
            });
            m.item("Export Screen Video...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::VideoView(crate::event_video_view::VideoViewEvent::OpenScreenExport))
                }));
            });
            m.item("Export MIDI...", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::ExportMidi)));
            });
            // r.md #61: 終了導線。旧来は ✕ / Alt+F4 しか無く、メニューにも
            // ショートカットにも終了が無かった。最下段に置くのは
            // Ardour / Cubase の File メニュー慣習どおり。
            m.separator();
            event_item(m, "終了", "quit", AppEvent::Quit(crate::shutdown::QuitRequest::USER));
        });
        mb.menu("Edit", |m| {
            event_item(m, "Undo", "undo", AppEvent::Undo);
            event_item(m, "Redo", "redo", AppEvent::Redo);
            m.item_with(daw_ui_core::MenuItemSpec {
                label: "Delete",
                on_click: Box::new(|ui| {
                    // キーボード Delete と同じ単一 arbiter (`edit_surface` → last-wins →
                    // `delete_for_surface`) を使う。 旧実装は notes + automation clip +
                    // clip を無条件連続発火する別ロジックで、 対象決定規則が 2 系統に
                    // 割れていた (SSoT 崩れ)。 menu 上の pointer は編集面に乗らないので
                    // is_pianoroll_active=false で選択集合ベースの解決になる。
                    ui.push_edit(Edit::mutate(|app: &mut AppData| {
                        app.delete_current_surface(false);
                    }));
                }),
                enabled: true,
                shortcut_hint: shortcuts::shortcut_hint("delete"),
            });
            // Live §6.11 "…Time" (docs/plan_time_ops.md): 範囲選択の時間そのものを
            // 全トラック縦断で動かす。 並びは Live の Edit メニューと同じ。
            m.separator();
            event_item(m, "時間をカット", "daw.cut_time", AppEvent::CutTime);
            m.item_with(daw_ui_core::MenuItemSpec {
                label: "時間をコピー",
                on_click: Box::new(move |ui| crate::view::clipboard_ops::copy_time(app, ui)),
                enabled: true,
                shortcut_hint: shortcuts::shortcut_hint("daw.copy_time"),
            });
            m.item_with(daw_ui_core::MenuItemSpec {
                label: "時間を貼り付け",
                on_click: Box::new(crate::view::clipboard_ops::paste_time),
                enabled: true,
                shortcut_hint: shortcuts::shortcut_hint("daw.paste_time"),
            });
            event_item(m, "時間を複製", "daw.duplicate_time", AppEvent::DuplicateTime);
            event_item(m, "時間を削除", "daw.delete_time", AppEvent::DeleteTime);
            event_item(m, "無音を挿入", "daw.insert_silence", AppEvent::InsertSilence);
            m.separator();
            // r.md #48: アプリ全体の設定 (テーマ選択)。 Ardour / Cubase が
            // Edit > Preferences なので、 DAW に慣れた人が最初に見る場所に置く。
            event_item(m, "設定...", "daw.toggle_settings", AppEvent::ToggleSettings);
        });
        mb.menu("View", |m| {
            // r.md #87: ランチャー帯とアレンジのレーンの見せ方 (Q5-b)。
            add_launcher_layout_items(m);
            m.separator();
            // r.md #29: 編集履歴パネルの開閉。 行 click でその時点へ一発 Undo/Redo。
            event_item(m, "編集履歴", "daw.toggle_undo_history", AppEvent::ToggleUndoHistory);
            // r.md #113: PC キーボードで演奏する仮想鍵盤ウィンドウ。
            event_item(
                m,
                "仮想鍵盤",
                "daw.toggle_virtual_keyboard",
                AppEvent::VirtualKeyboard(crate::event_virtual_keyboard::VirtualKeyboardEvent::Toggle),
            );
            // r.md #50: 画面右端のマスターパネル (フェーダー + 各種メーター)。
            event_item(m, "マスターパネル", "daw.toggle_master_panel", AppEvent::ToggleMasterPanel);
            // r.md #158: 画面左のトラックインスペクタ (`I`)。
            event_item(
                m,
                "インスペクタ",
                "daw.toggle_inspector",
                AppEvent::Inspector(crate::event_inspector::InspectorEvent::ToggleVisible),
            );
            event_item(m, "ブラウザ", "daw.toggle_browser", AppEvent::Browser(crate::event_browser::BrowserEvent::Toggle));
            add_panel_items(m);
            // r.md #55: Cubase の Window > Close All Plug-in Windows 相当。
            event_item(
                m,
                "プラグインウィンドウをすべて閉じる",
                "daw.close_all_device_windows",
                AppEvent::CloseAllDeviceWindows,
            );
            event_item(m, "カメラ (ショットに合わせて画面を切り替える)", "daw.toggle_camera", AppEvent::Camera(crate::event_camera::CameraEvent::ToggleCamera));
            event_item(m, "カメラのレーン", "daw.toggle_camera_lane", AppEvent::Camera(crate::event_camera::CameraEvent::ToggleLane));
            event_item(m, "Video Preview", "daw.toggle_preview_window", AppEvent::VideoView(crate::event_video_view::VideoViewEvent::TogglePreviewWindow));
            event_item(m, "映像を画面に重ねる", "daw.toggle_screen_overlay", AppEvent::VideoView(crate::event_video_view::VideoViewEvent::ToggleScreenOverlay));
            event_item(m, "映像の配置を編集", "daw.toggle_placement_edit", AppEvent::VideoView(crate::event_video_view::VideoViewEvent::TogglePlacementEdit));
            event_item(m, "書き出しサイズで表示", "daw.toggle_export_size_view", AppEvent::VideoView(crate::event_video_view::VideoViewEvent::ToggleExportSizeView));
            event_item(m, "画面の映像効果を手元でも表示", "daw.toggle_screen_fx_view", AppEvent::VideoView(crate::event_video_view::VideoViewEvent::ToggleScreenFxView));
            // resource monitor (r.md #3): status bar 常駐メーターの on/off (永続化)
            // と、 詳細パネルの開閉。
            m.item("Toggle Resource Monitor", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::ToggleResourceMonitor)
                }));
            });
            m.item("Performance Panel", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::ToggleResourcePanel)
                }));
            });
        });
        // r.md #54: 解析などの道具はここに集約する (今後の解析機能もこのメニューへ)。
        mb.menu("Tools", |m| {
            event_item(m, "ラウドネス解析...", "daw.analyze_loudness", AppEvent::AnalyzeLoudness);
            m.item("ラウドネスレポートを開く", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::ToggleLoudnessReport)
                }));
            });
        });
        // r.md #60: GPLv3 §0 は Appropriate Legal Notices を「便利かつ目立つ形で」出せと
        // 要求し、「メニュー等のリストなら目立つ項目 1 つで基準を満たす」と明記している。
        // なので奥のサブメニューではなく **トップレベルの Help メニュー**に置く。
        // ショートカット一覧 (F1) も Ardour / Cubase と同じくここへ集約した
        // (以前は View > Toggle Help にあった)。
        mb.menu("Help", |m| {
            event_item(m, "ショートカット一覧", "daw.toggle_help", AppEvent::ToggleHelp);
            m.item("バージョン情報", |ui| {
                ui.push_edit(Edit::mutate(|app: &mut AppData| {
                    app.handle_event(AppEvent::ToggleAbout)
                }));
            });
        });
    });
    draw_project_title(app, ui, rect, labels_end);
}

/// メニュー名の右の空きに `*プロジェクト名` (窓タイトルと同じ文字列) を出す。タイル型の WM
/// (タイトルバーが無い) でも、どのプロジェクトか / 未保存かを確かめられるように。
fn draw_project_title(app: &AppData, ui: &mut Ui<'_, AppData>, bar: Rect, labels_end: f32) {
    const FONT: f32 = 13.0;
    const GAP: f32 = 24.0;
    let x = labels_end + GAP;
    let w = bar.x + bar.w - x;
    if w <= 0.0 {
        return;
    }
    let h = FONT * 1.2;
    let rect = Rect { x, y: bar.y + (bar.h - h) * 0.5, w, h };
    let color = ui.palette().text;
    ui.label_at_clipped("menu_bar_project_title", &app.window_title(), rect, FONT, color);
}
