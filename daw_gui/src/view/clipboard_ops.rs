//! Ctrl+C / Ctrl+X / Ctrl+V / D (複製) — **編集面ごとの** クリップボード操作。
//!
//! `root.rs` から分けてあるのは不変条件 9 (サイズ budget) のため。 root.rs は
//! 「画面を割って sub view を呼ぶ」 + 「shortcut を AppEvent に変換する」 だけを持ち、
//! 「どの面の何を、 どこへ貼るのか」 の規則はここ 1 か所に集める。
//!
//! **対象面の解決は `AppData::edit_surface` (last-selection-wins) 1 本**
//! ([[feedback_selection_action_last_wins]])。 copy / cut / delete / paste / 複製が
//! 同じ面を見るので、 「アレンジでクリップを選び直した直後の Ctrl+C が
//! ノートをコピーする」 類のズレが構造的に起きない。
use daw_ui_core::{Edit, Ui};

use crate::app::{AppData, AppEvent, EditSurface, InsertAt};
use crate::event_clipboard::{CellPasteDest, ClipPasteDest, ClipboardEvent, PasteContent, PasteOrigin};
use crate::event_device::DeviceEvent;

/// `ev` を `handle_event` に通す `Edit` (Song を変える操作は必ずこれを通す)。
fn clipboard_edit(ev: ClipboardEvent) -> Edit<AppData> {
    Edit::mutate(move |app: &mut AppData| app.handle_event(AppEvent::Clipboard(ev)))
}

/// Ctrl+C: 対象面の選択を clipboard envelope にして OS clipboard へ。トラックだけは
/// plugin state 収集が非同期なので `AppData::copy_tracks` 経由 (結果は
/// `pending_clipboard_write` から flush される)。
pub(crate) fn copy_for_surface(app: &AppData, ui: &mut Ui<'_, AppData>, surface: Option<EditSurface>) {
    let Some(surface) = surface else {
        return;
    };
    if app.selection_lacks_scale(surface) {
        ui.push_edit(Edit::mutate(AppData::say_unknown_scale));
        return;
    }
    // r.md #87: 選択が **ランチャーのセル** (`EditSurface::LauncherCells`) なら
    // セルとしてコピーする。貼り先の座標系が (トラック, 拍) ではなく (行, 列) なので
    // payload がアレンジのクリップと別 (`copy_launcher_cells_clip` は面タグを見るので
    // 別の面を選んでいるときは `None` を返す)。
    if let Some((json, count)) = app.copy_launcher_cells_clip() {
        finish_copy(ui, json, format!("コピー: {count} セル"));
        return;
    }
    if let Some((json, count, label)) = synced_copy(app, surface) {
        finish_copy(ui, json, format!("コピー: {count} {label}"));
        return;
    }
    if matches!(surface, EditSurface::Tracks) {
        ui.push_edit(clipboard_edit(ClipboardEvent::CopyTracks(app.cur.selection.selected_track_ids.clone())));
    }
    if matches!(surface, EditSurface::Devices) {
        ui.push_edit(clipboard_edit(ClipboardEvent::CopyDevices(app.live_device_ids())));
    }
}

/// 同期で取れる面の選択を clipboard envelope にする (`(json, 件数, 面の名前)`)。copy と cut が
/// 同じ規則を見る。セル面は呼び側が先に `copy_launcher_cells_clip` で捌く。
fn synced_copy(app: &AppData, surface: EditSurface) -> Option<(String, usize, &'static str)> {
    match surface {
        EditSurface::AudioEvents => app.copy_events_clip().map(|(j, c)| (j, c, "イベント")),
        EditSurface::Notes => app.copy_notes_clip().map(|(j, c)| (j, c, "ノート")),
        EditSurface::AutomationPoints => app
            .copy_points_clip()
            .map(|(j, c)| (j, c, "オートメーションポイント")),
        // 範囲: 形のまま (前後の空白込みで) コピーする。
        EditSurface::TimeRange => app.copy_time_selection_clip().map(|(j, c)| (j, c, "範囲")),
        // r.md #157: コードトラックの箱。
        EditSurface::Chords => app.copy_chords_clip().map(|(j, c)| (j, c, "コード")),
        // セル面は呼び側の頭で捌き済 (`copy_launcher_cells_clip`)。ここへ来るのは
        // 「面はセルだが実在するセルが 1 つも無い」ときだけなので何もしない —
        // アレンジのクリップの copy へ落とすと、帯を触っていたつもりの `Ctrl+C` が
        // 黙って別の面のものを載せる。
        EditSurface::LauncherCells => None,
        EditSurface::AutomationClips => app
            .copy_automation_clips_clip()
            .map(|(j, c)| (j, c, "オートメーションクリップ")),
        // r.md #71 (プラグインのコピー / 移動): device の copy は **最新 plugin state が
        // 要るので非同期** (トラック copy と同じ round-trip 待ち)。 ここでは `None` に
        // 落とし、実処理は呼び側の `matches!` ブロックが `&mut AppData` 越しに呼ぶ。
        // 列 (シーン) は clipboard の payload を持たない (列そのものを他所へ
        // 貼る意味が無く、中身はセル面のコピーで運べる) ので `None`。
        EditSurface::Tracks
        | EditSurface::Sections
        | EditSurface::Scenes
        | EditSurface::Shots
        | EditSurface::Devices => None,
    }
}

/// copy 成立時の共通後始末 (clipboard へ書いて、写した take の Melodyne の編集を取っておかせ、`status` を出す)。
fn finish_copy(ui: &mut Ui<'_, AppData>, json: String, status: String) {
    ui.set_clipboard_text(json.clone());
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.snapshot_ara_for_clipboard(&json);
        app.ui_ephemeral.status_message = status;
    }));
}

/// Ctrl+X: copy (clipboard へ) + 対象の削除を 1 undo step。clipboard 書込は undo 対象外、
/// 削除イベントが自前で undo snapshot を積む。トラックは `AppData::cut_tracks` で
/// 非同期に copy+削除。
pub(crate) fn cut_for_surface(app: &AppData, ui: &mut Ui<'_, AppData>, surface: Option<EditSurface>) {
    let Some(surface) = surface else {
        return;
    };
    if app.selection_lacks_scale(surface) {
        ui.push_edit(Edit::mutate(AppData::say_unknown_scale));
        return;
    }
    // r.md #87: セルの cut は「セルとしてコピー + セル削除」。 削除は
    // `DeleteCells` (アレンジのクリップは触らない) を使う。
    if let Some((json, count)) = app.copy_launcher_cells_clip() {
        ui.set_clipboard_text(json.clone());
        let cells = app.selected_launcher_cells();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            // 消す前に写した時点の Melodyne の編集を取っておかせる (copy と同じ)。
            app.snapshot_ara_for_clipboard(&json);
            app.handle_event(AppEvent::Launcher(
                crate::event_launcher::LauncherEvent::DeleteCells(cells.clone()),
            ));
            app.ui_ephemeral.status_message = format!("カット: {count} セル");
        }));
        return;
    }
    if let Some((json, count, label)) = synced_copy(app, surface) {
        ui.set_clipboard_text(json.clone());
        let del = match surface {
            EditSurface::AudioEvents => AppEvent::DeleteAudioEditorSelection,
            EditSurface::Notes => AppEvent::DeleteSelectedNotes,
            EditSurface::AutomationPoints => AppEvent::DeleteAutomationPoints { points: app.live_automation_points() },
            EditSurface::TimeRange => AppEvent::Clipboard(ClipboardEvent::CutTimeSelection),
            EditSurface::Chords => AppEvent::Chord(crate::event_chord::ChordTrackEvent::Delete { ids: app.live_chord_ids() }),
            EditSurface::AutomationClips => AppEvent::DeleteAutomationClips {
                keys: app.cur.selection.selected_automation_clips.clone(),
            },
            _ => return,
        };
        let label = label.to_string();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.snapshot_ara_for_clipboard(&json);
            app.handle_event(del);
            app.ui_ephemeral.status_message = format!("カット: {count} {label}");
        }));
        return;
    }
    if matches!(surface, EditSurface::Tracks) {
        ui.push_edit(clipboard_edit(ClipboardEvent::CutTracks(app.cur.selection.selected_track_ids.clone())));
    }
    // r.md #71: device の cut は clipboard 書き込みと削除を `cut_devices` が
    // 1 undo step にまとめる (上の `del` match には足さない)。
    if matches!(surface, EditSurface::Devices) {
        ui.push_edit(clipboard_edit(ClipboardEvent::CutDevices(app.live_device_ids())));
    }
}

/// Ctrl+V: clipboard envelope を種別で分岐し、**ポインタが合う面の上**でのみマウス位置に
/// 貼る。合わなければ no-op + status (再生ヘッドへの fallback はしない)。
pub(crate) fn paste_from_clipboard(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    text: &str,
    is_pianoroll_active: bool,
) {
    let Some(env) = crate::clipboard::ClipboardEnvelope::from_json(text) else {
        return; // 他アプリ text / 旧 format → 黙って無視
    };
    // 同じ id 空間の写しかは project id と文書の開き方の両方で決める (違えば別プロジェクトとして貼る)。
    let source_project_id = app.paste_source(env.source());
    // 別プロジェクトからの貼り付けで取り込む媒体の写し (音源 / 映像 / 画像)。
    let media = env.media;
    let automation = env.automation.and_then(crate::clipboard::FollowingAutomation::sanitized);
    let peph = &app.cur.peph;
    // ポインタの下にある automation lane と拍 (点 / オートメーションクリップの貼り先)。
    let lane_at = peph.arrange_hovered_automation_lane.zip(peph.arrangement_hover_beat);
    use crate::clipboard::ClipboardPayload as P;
    // 貼り先 (ポインタが合う面) が無ければ `None` = 貼らずに理由を出す。
    let content = match env.payload {
        P::Notes(mut notes) => {
            common::model::sanitize_notes(&mut notes);
            let at = if is_pianoroll_active && peph.audio_editor_clip.is_none() { peph.pianoroll_hover_beat } else { None };
            at.map(|at| PasteContent::Notes { notes, at })
        }
        P::AudioEvents(mut copy) => {
            common::model::sanitize_audio_events(&mut copy.events);
            let at = if is_pianoroll_active && peph.audio_editor_clip.is_some() {
                peph.audio_editor_hover_beat_in_clip
            } else {
                None
            };
            at.map(|at| PasteContent::AudioEvents { copy, source_project_id, media, at })
        }
        // Automation Editor の上ならそのクリップへ (セルはレーンの時間軸に居ないので
        // レーン + 拍では指せない)。
        P::AutomationPoints(points) => {
            let points = crate::clipboard::sanitize_points(points);
            match app.automation_editor_hover() {
                Some((clip, at)) => Some(PasteContent::AutomationPointsIntoClip { points, clip, at }),
                None => lane_at.map(|(lane, at)| PasteContent::AutomationPoints { points, lane, at }),
            }
        }
        P::Clips(clips) => {
            let track_at = if !is_pianoroll_active && peph.arrange_hovered_automation_lane.is_none() {
                peph.arrange_hovered_track.zip(peph.arrangement_hover_beat)
            } else {
                None
            };
            track_at.map(|(track, at)| PasteContent::Clips {
                clips: crate::clipboard::sanitize_clips(clips),
                automation,
                source_project_id,
                media,
                dest: ClipPasteDest::Track(app.clip_paste_track(track, env.top_track, source_project_id)),
                at,
            })
        }
        // automation clip は「マウス下の automation lane」へ、 hover 拍を基準に貼る
        // (= automation point paste と同じく lane + beat が揃ったときのみ)。
        P::AutomationClips(clips) => lane_at.map(|(lane, at)| PasteContent::AutomationClips {
            clips: crate::clipboard::sanitize_automation_clips(clips),
            source_project_id,
            lane,
            at,
        }),
        // r.md #87: 貼り先は **ポインタが乗っているセル** (行 × 列)。
        // ランチャーの上にポインタが無ければ貼らない (アレンジの paste と
        // 同じ規約 — 再生ヘッドや先頭列への fallback はしない)。
        P::LauncherCells(cells) => app.cur.launcher.hovered().map(|(_, dest)| PasteContent::LauncherCells {
            cells: crate::clipboard::sanitize_launcher_cells(cells),
            source_project_id,
            media,
            dest: CellPasteDest::Cell(dest),
        }),
        P::Tracks(payload) => {
            // アレンジならポインタの下の行の上、Mixer なら下の列の左。
            let hovered = peph.arrange_hovered_track.or(peph.mixer_hovered_column);
            let above = if is_pianoroll_active { None } else { hovered };
            above.map(|above| PasteContent::Tracks {
                payload: crate::clipboard::sanitize_tracks(payload),
                source_project_id,
                media,
                above,
            })
        }
        // r.md #71 (プラグインのコピー / 移動): 貼り先は「いまインスペクタに
        // 出ているチェーン」。 挿入位置は **選んでいるプラグインの直前**、
        // 選択が無ければ末尾 (Ableton 流)。
        P::Devices(devices) => app.cursor_track_id().map(|dest_track| PasteContent::Devices {
            devices: crate::clipboard::sanitize_devices(devices),
            source_project_id,
            dest_track,
        }),
        // r.md #157: コードの箱は **ポインタがコードの帯の上にあるとき** だけ、その拍 (snap 済み) に貼る。
        P::Chords(chords) => {
            let lane = peph.chord_band.lane;
            let at = ui.pointer().pos.filter(|&(x, y)| lane.rect.h > 0.0 && lane.rect.contains(x, y)).map(|(x, _)| {
                let snap = crate::view::snap::arrange_snap_config(app);
                snap.snap_beat(lane.beat_of(x).max(0.0), false, app.cur.view.look.arrange_zoom_x).max(0.0)
            });
            match at {
                Some(at) => ui.push_edit(Edit::mutate(move |app: &mut AppData| app.place_chords_at(at, chords))),
                None => paste_noop(ui),
            }
            return;
        }
        // 時間ごとの写しは、 素の Ctrl+V でも Paste Time として貼る
        // (貼り先は範囲選択の先頭 = ポインタ位置ではない。 `paste_time` と同じ経路)。
        P::Time(copy) => {
            if let Some(copy) = copy.sanitized() {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::PasteTime { copy: Box::new(copy), source_project_id });
                }));
            }
            return;
        }
    };
    match content {
        Some(content) => ui.push_edit(clipboard_edit(ClipboardEvent::Paste { content, origin: PasteOrigin::Clipboard })),
        None => paste_noop(ui),
    }
}

/// Live §6.11 "…Time" (docs/plan_time_ops.md) のショートカット。 範囲選択の時間
/// そのものを全トラック縦断で動かす — 面 (surface) は見ない、 時間区間だけを見る。
/// `root::dispatch_shortcuts` から 1 行で呼ぶ (巨大 match を太らせない)。
pub(crate) fn dispatch_time_shortcuts(app: &AppData, ui: &mut Ui<'_, AppData>) {
    if ui.take_shortcut("daw.copy_time") {
        copy_time(app, ui);
    }
    if ui.take_shortcut("daw.paste_time") {
        paste_time(ui);
    }
    for (name, ev) in [
        ("daw.cut_time", AppEvent::CutTime),
        ("daw.duplicate_time", AppEvent::DuplicateTime),
        ("daw.delete_time", AppEvent::DeleteTime),
        ("daw.insert_silence", AppEvent::InsertSilence),
    ] {
        if ui.take_shortcut(name) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(ev)));
        }
    }
}

/// Ctrl+Shift+C / Edit メニュー (Live "Copy Time"): 範囲選択の時間ごとの写しを clipboard へ載せる。
/// 曲も範囲選択も変えない。
pub(crate) fn copy_time(app: &AppData, ui: &mut Ui<'_, AppData>) {
    if let Some((json, copy)) = app.copy_time_clip() {
        finish_copy(ui, json, format!("時間をコピー: {:.2} 拍", copy.span_beats));
    } else {
        // 範囲が無い理由を status に出す。
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            let _ = app.time_ops_range();
        }));
    }
}

/// Ctrl+Shift+V / Edit メニュー (Live §6.11 "Paste Time"): clipboard の時間ごとの写しを
/// 範囲選択の先頭に差し込む。 時間の写しが載っていなければ (空 / 他アプリの text / クリップ …)
/// 貼らずに、時間の写し方を status に出す。
pub(crate) fn paste_time(ui: &mut Ui<'_, AppData>) {
    let env = ui.read_clipboard_text().and_then(|text| crate::clipboard::ClipboardEnvelope::from_json(&text));
    match env.map(|env| (env.source(), env.payload)) {
        Some((source, crate::clipboard::ClipboardPayload::Time(copy))) => {
            // 外部入力 (OS clipboard) なので値域を検証してから (他の payload の sanitize_* と同じ)。
            let Some(copy) = copy.sanitized() else { return };
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                // 同じ id 空間の写しかは project id と文書の開き方の両方で決める (`AppData::paste_source`)。
                let source_project_id = app.paste_source(source);
                app.handle_event(AppEvent::PasteTime { copy: Box::new(copy), source_project_id });
            }));
        }
        _ => ui.push_edit(Edit::mutate(|app: &mut AppData| {
            let key = |name| crate::view::shortcuts::shortcut_hint(name).unwrap_or_default();
            app.ui_ephemeral.status_message = format!(
                "clipboard に時間の写しがありません ({} で時間をコピーするか、{} でカットしてから)",
                key("daw.copy_time"),
                key("daw.cut_time"),
            );
        })),
    }
}

/// r.md #71 (プラグインのコピー / 移動): 選択中の device を **各 device の直後**に
/// 複製する (D / Alt+D / 右クリックメニューの「複製」)。
///
/// リンク / 独立の区別は device には無い (プラグインインスタンスは共有できない) ので、
/// D と Alt+D はどちらもここへ来る。
pub(crate) fn duplicate_devices(app: &AppData, ui: &mut Ui<'_, AppData>) {
    let ids = app.live_device_ids();
    if ids.is_empty() {
        return;
    }
    // 挿入位置 = 選択の末尾 device の直後 (その device が居る chain の中)。
    let Some((dest, dest_index)) = ids
        .last()
        .and_then(|&id| app.cur.song_doc.song().find_device(id))
        .map(|(chain, i)| (chain, i as u32 + 1))
    else {
        return;
    };
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Device(DeviceEvent::RelocateDevices(crate::app::RelocateDevices {
            device_ids: ids,
            dest,
            dest_index: InsertAt::Index(dest_index),
            copy: true,
        })));
    }));
}

fn paste_noop(ui: &mut Ui<'_, AppData>) {
    ui.push_edit(Edit::mutate(|app: &mut AppData| {
        app.ui_ephemeral.status_message =
            "ここには貼り付けできません (貼り先の上にカーソルを置いてください)".to_string();
    }));
}

/// D / Alt+D — **編集面ごとの複製**。 対象面の解決は copy / cut / paste と同じ
/// `edit_surface` (last-selection-wins)。
///
/// device 面だけは D と Alt+D が同じ動作になる (**リンク / 独立の区別が device に
/// 無い** — プラグインインスタンスは共有できない)。
pub(crate) fn dispatch_duplicate(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    is_pianoroll_active: bool,
) {
// ----- Clip duplicate (gui_01 #019) -----
// D / Alt+D で選択中 clip 群をまとめて共有/独立コピー。 選択ブロック全体の
// span だけ後ろにずらして相対位置を保ったまま複製する (REAPER / Ableton の
// Ctrl+D 流、 Ctrl+drag と同じセマンティクス)。 複製は全選択になり連打で
// 後方連鎖。 selected が空なら no-op。
// shortcut は **1 度だけ** take する (take は消費するので、同じ名前を 2 回読むと
// 2 回目が必ず false になる)。
let dup_shared = ui.take_shortcut("daw.duplicate_clip_shared");
let dup_unique = ui.take_shortcut("daw.duplicate_clip_unique");
// inline rename 中は何も複製しない (Delete / Cut / Copy と同じ門 = `edit_surface` の手順 0。入力欄が画面外へ
// 出て typing lock が外れても、D が複製に化けない)。下のセル / 範囲の分岐は `edit_surface` を通らないのでここで止める。
if app.cur.inline_rename_active() {
    return;
}
// r.md #71 (プラグインのコピー / 移動): device 面は D / Alt+D で同じ動作
// (**リンク / 独立の区別は device に無い** — プラグインインスタンスは共有できない)。
// 面の判定を 2 か所に書き分けないよう、ここで 1 回だけ裁く。
let dup_devices = (dup_shared || dup_unique)
    && matches!(app.edit_surface(is_pianoroll_active), Some(EditSurface::Devices));
if dup_devices {
    duplicate_devices(app, ui);
}
// r.md #87: ランチャーのセルを選んでいるなら D / Alt+D はセルの複製
// (共有 / 独立の区別はアレンジのクリップと同じ)。 セルは `EditSurface::LauncherCells` を
// 共有するので、ここで先に裁かないと下の clip 複製が `selected_clip_refs()` の
// 空リストで無音の no-op になる。
let launcher_cells = if dup_devices { Vec::new() } else { app.selected_launcher_cells() };
if (dup_shared || dup_unique) && !launcher_cells.is_empty() {
    let unique = dup_unique;
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Launcher(
            crate::event_launcher::LauncherEvent::DuplicateCells {
                cells: launcher_cells.clone(),
                unique,
            },
        ));
    }));
    return;
}
// r.md #108: ランチャーの列 (シーン) を選んでいるなら D / Alt+D は列ごと複製。
// 列面はセル面と `SelectionState` 上で排他なので、上のセル分岐とは重ならない。
if (dup_shared || dup_unique)
    && matches!(app.edit_surface(is_pianoroll_active), Some(EditSurface::Scenes))
{
    let scene_ids = app.cur.selection.selected_scene_ids.clone();
    let unique = dup_unique;
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Launcher(
            crate::event_launcher::LauncherEvent::DuplicateScenes { scene_ids, unique },
        ));
    }));
    return;
}
// r.md #157: コードの箱を選んでいるなら D / Alt+D は箱の複製 (箱に共有 / 独立の区別は無い)。
if (dup_shared || dup_unique) && matches!(app.edit_surface(is_pianoroll_active), Some(EditSurface::Chords)) {
    ui.push_edit(Edit::mutate(|app: &mut AppData| app.duplicate_selected_chords()));
    return;
}
// オーディオエディタの波形で選んだ範囲なら D / Alt+D はその音の複製 (`Ctrl+D` と同じ。音に共有 / 独立の区別は無い)。
if (dup_shared || dup_unique)
    && is_pianoroll_active
    && !matches!(app.edit_surface(is_pianoroll_active), Some(EditSurface::Tracks))
    && matches!(app.time_selection_surface(), Some(EditSurface::AudioEvents))
{
    // 範囲に音が無くても、クリップの複製へは落とさない (面が違う)。
    ui.push_edit(Edit::mutate(|app: &mut AppData| app.handle_event(AppEvent::DuplicateAudioEditorEvent)));
    return;
}
if dup_shared && !dup_devices {
    // 対象面は copy/cut/delete と同じ last-wins (`edit_surface`)。トラック面なら
    // トラックをリンク複製 (D = 共有、 クリップ複製と同規約)。 それ以外は従来通り。
    if matches!(app.edit_surface(is_pianoroll_active), Some(EditSurface::Tracks)) {
        let ids = app.cur.selection.selected_track_ids.clone();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::DuplicateTracksShared(ids));
        }));
    } else if is_pianoroll_active
        && matches!(app.time_selection_surface(), Some(EditSurface::Notes))
    {
        // ピアノロール上で範囲が鍵盤行に掛かっているなら D = **範囲の複製**
        // (`docs/plan_range_selection.md` §6)。 範囲に音が 1 つも無くても、
        // 「クリップ全体を複製」へ落ちてはいけない (面が違う)。
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::DuplicateSelectedNotes);
        }));
    } else {
        // それ以外 (アレンジ文脈) は **範囲を 1 つ後ろへ複製**する
        // (`docs/plan_range_selection.md` §6、`AppData::duplicate_time_selection`)。 複製する対象も、
        // 送る量も、複製後の選択も範囲 1 本で決まる。 クリップ集合から外接 span を出していた旧実装は、
        // 行き先に元から居たクリップを次の D で巻き込んで雪だるまになっていた。
        duplicate_time_range(ui, false);
    }
}
if dup_unique && !dup_devices {
    // トラック面なら Alt+D = トラックを独立複製 (クリップ複製と同規約)。
    if matches!(app.edit_surface(is_pianoroll_active), Some(EditSurface::Tracks)) {
        let ids = app.cur.selection.selected_track_ids.clone();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::DuplicateTracksUnique(ids));
        }));
    } else if is_pianoroll_active
        && matches!(app.time_selection_surface(), Some(EditSurface::Notes))
    {
        // ノートに「リンク / 独立」の区別は無いので Alt+D も D と同じ (device 面と同規約)。
        ui.push_edit(Edit::mutate(|app: &mut AppData| {
            app.handle_event(AppEvent::DuplicateSelectedNotes);
        }));
    } else {
        duplicate_time_range(ui, true);
    }
}
}

/// アレンジャーの `D` / `Alt+D` = **範囲を 1 つ後ろへ複製**する (クリップと選択中の
/// automation クリップを 1 undo step で、`AppData::duplicate_time_selection`)。
fn duplicate_time_range(ui: &mut Ui<'_, AppData>, unique: bool) {
    ui.push_edit(Edit::mutate(move |app: &mut AppData| {
        app.handle_event(AppEvent::Range(crate::event_range::RangeEvent::Duplicate { unique }));
    }));
}
