//! クリップの右クリックメニューと改名の入力欄。**アレンジのクリップ (トラック / レーン) / ランチャー帯のセル / Mixer の格子のセルが
//! この 1 本を使う** — 面ごとに項目を並べると、片方にだけ項目が増える (レーンのクリップを別に並べていた頃は、改名が漏れた)。
//!
//! どの面に何を出すかは [`ClipMenuItem::available`] が正本。セルに出さないものと理由:
//! - Auto-Crossfade: 隣り合うクリップの境界に掛ける操作で、セルには時間軸上の隣が無い。
//! - 鳴る音で確定: セルは撃った位置のコードで鳴るので、書き込む音が決まらない (`ChordFollowEvent::FreezePitch`)。
//! - コードを抽出: 結果を置く曲の位置がセルには無い。

use common::model::{AutomationClipKey, ClipKey};
use daw_ui_core::{Edit, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent, ColorPickerTarget};
use crate::event_launcher::{LauncherCellKey, LauncherEvent, LauncherPane};
use crate::state::{RenameSurface, RenameTarget};
use crate::widgets::select_modifier::SelectModifier;

/// 右クリックしたもの。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum ClipMenuTarget {
    /// アレンジのクリップ。
    Arranged(ClipKey),
    /// アレンジのオートメーションクリップ。
    ArrangedLane(AutomationClipKey),
    /// ランチャーのセル (トラック行 / オートメーションレーン行)。
    Cell(LauncherCellKey),
}

impl ClipMenuTarget {
    /// トラックのクリップとしての住所 (オートメーションは `None`)。
    fn clip(self) -> Option<ClipKey> {
        match self {
            Self::Arranged(k) | Self::Cell(LauncherCellKey::Track(k)) => Some(k),
            Self::ArrangedLane(_) | Self::Cell(LauncherCellKey::Lane(_)) => None,
        }
    }

    fn rename_target(self) -> RenameTarget {
        match self {
            Self::Arranged(k) | Self::Cell(LauncherCellKey::Track(k)) => RenameTarget::Clip(k),
            Self::ArrangedLane(k) | Self::Cell(LauncherCellKey::Lane(k)) => RenameTarget::AutomationClip(k),
        }
    }
}

/// メニュー項目。並び順は [`ClipMenuItem::ALL`] が正本。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClipMenuItem {
    Open,
    Rename,
    Color,
    LaneColor,
    MakeUnique,
    Reverse,
    AutoFade,
    AutoCrossfade,
    BounceInPlace,
    BounceWithFx,
    ExtractChords,
    FreezePitch,
    Delete,
}

impl ClipMenuItem {
    const ALL: [Self; 13] = [
        Self::Open,
        Self::Rename,
        Self::Color,
        Self::LaneColor,
        Self::MakeUnique,
        Self::Reverse,
        Self::AutoFade,
        Self::AutoCrossfade,
        Self::BounceInPlace,
        Self::BounceWithFx,
        Self::ExtractChords,
        Self::FreezePitch,
        Self::Delete,
    ];

    fn label(self) -> &'static str {
        match self {
            Self::Open => "エディタで開く",
            Self::Rename => "名前を変更",
            Self::Color => "色...",
            Self::LaneColor => "レーン色に戻す",
            Self::MakeUnique => "独立化",
            Self::Reverse => "Reverse",
            Self::AutoFade => "Auto-Fade",
            Self::AutoCrossfade => "Auto-Crossfade",
            Self::BounceInPlace => "Bounce In Place",
            Self::BounceWithFx => "Bounce (with FX)",
            Self::ExtractChords => "コードを抽出…",
            Self::FreezePitch => "鳴る音で確定",
            Self::Delete => "削除",
        }
    }

    /// `target` に出すか。中身の種類 (MIDI / オーディオ …) では項目を省かない (対象外なら handler が理由を status に出す)。
    fn available(self, target: ClipMenuTarget) -> bool {
        match self {
            Self::Open | Self::Rename | Self::Color | Self::MakeUnique | Self::Delete => true,
            // 上書きした色を外す。トラックのクリップでは、トラックのメニューの「クリップ色をトラックに揃える」。
            Self::LaneColor => target.clip().is_none(),
            // オートメーションのクリップは音を持たない。
            Self::Reverse | Self::AutoFade | Self::BounceInPlace | Self::BounceWithFx => {
                target.clip().is_some()
            }
            Self::AutoCrossfade | Self::ExtractChords | Self::FreezePitch => matches!(target, ClipMenuTarget::Arranged(_)),
        }
    }
}

/// `rect` の右クリックで `target` のメニューを出す。`surface` = メニューを出した面 (改名の入力欄をその面に出す)。
///
/// popup の id は面と安定 id から作る (`track_header_menu::menu` と同じ理由)。
pub(crate) fn menu(ui: &mut Ui<'_, AppData>, target: ClipMenuTarget, surface: RenameSurface, rect: Rect) {
    let id = ("clip_menu", surface, target);
    let open_at = ui.take_secondary_click_in_rect(rect);
    if open_at.is_none() && !ui.is_context_menu_open(id) {
        return;
    }
    let items: Vec<ClipMenuItem> = ClipMenuItem::ALL.into_iter().filter(|i| i.available(target)).collect();
    let labels: Vec<&str> = items.iter().map(|i| i.label()).collect();
    ui.context_menu_at(id, open_at, &labels, |idx, ui| {
        if let Some(&item) = items.get(idx) {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| apply(app, item, target, surface, rect)));
        }
    });
}

/// `target` を `surface` の面で改名中なら `rect` に入力欄を重ねる。
pub(crate) fn draw_rename_input(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    target: ClipMenuTarget,
    surface: RenameSurface,
    rect: Rect,
) {
    crate::view::rename_input::draw(app, ui, target.rename_target(), surface, rect);
}

fn apply(app: &mut AppData, item: ClipMenuItem, target: ClipMenuTarget, surface: RenameSurface, rect: Rect) {
    // メニューを開いている間に消えたクリップには何もしない (選択に効く項目が、残っている別の選択に効いてしまう)。
    let song = app.cur.song_doc.song();
    let alive = match target {
        ClipMenuTarget::Arranged(k) => song.clip_by_key(k).is_some(),
        ClipMenuTarget::ArrangedLane(k) => song.automation_clip(k).is_some(),
        ClipMenuTarget::Cell(c) => crate::handler::launcher_cells::cell_exists(song, c),
    };
    if !alive {
        return;
    }
    // 面で分かれる項目。
    match (item, target) {
        (ClipMenuItem::Open, ClipMenuTarget::Arranged(k)) => return app.open_arranged_clip(k),
        (ClipMenuItem::Open, ClipMenuTarget::ArrangedLane(k)) => {
            app.handle_event(AppEvent::SelectAutomationClips(vec![k]));
            return app.open_automation_editor(k);
        }
        (ClipMenuItem::Open, ClipMenuTarget::Cell(c)) => {
            return app.handle_event(AppEvent::Launcher(LauncherEvent::OpenCellEditor(c)));
        }
        (ClipMenuItem::Delete, _) => {
            select_if_outside(app, target, surface);
            return app.handle_event(match target {
                // Delete キーと同じ 1 本 (選択範囲を消す)。
                ClipMenuTarget::Arranged(_) => AppEvent::DeleteTimeSelection,
                ClipMenuTarget::ArrangedLane(k) => {
                    let keys = app.cur.selection.selected_automation_clips.clone();
                    // 範囲を引いて選んだだけのクリップは、範囲を消す (Delete キーと同じ)。
                    if keys.contains(&k) { AppEvent::DeleteAutomationClips { keys } } else { AppEvent::DeleteTimeSelection }
                }
                ClipMenuTarget::Cell(_) => AppEvent::Launcher(LauncherEvent::DeleteCells(app.live_launcher_cells())),
            });
        }
        (ClipMenuItem::Rename, _) => {
            return app.handle_event(AppEvent::BeginRename { target: target.rename_target(), surface });
        }
        (ClipMenuItem::Color, ClipMenuTarget::ArrangedLane(k) | ClipMenuTarget::Cell(LauncherCellKey::Lane(k))) => {
            return app.open_color_picker(ColorPickerTarget::AutomationClip(k), rect);
        }
        (ClipMenuItem::LaneColor, ClipMenuTarget::ArrangedLane(k) | ClipMenuTarget::Cell(LauncherCellKey::Lane(k))) => {
            return app.handle_event(AppEvent::SetAutomationClipColor { target: k, color: None });
        }
        (ClipMenuItem::MakeUnique, ClipMenuTarget::ArrangedLane(k) | ClipMenuTarget::Cell(LauncherCellKey::Lane(k))) => {
            return app.handle_event(AppEvent::MakeAutomationClipUnique(k));
        }
        _ => {}
    }
    // 残りはトラックのクリップにだけ出る (`available`)。
    let Some(key) = target.clip() else { return };
    let event = match item {
        ClipMenuItem::Color => return app.open_color_picker(ColorPickerTarget::Clip(key), rect),
        ClipMenuItem::MakeUnique => AppEvent::MakeClipUnique(key),
        // 右クリックしたクリップ 1 つだけ (Bitwig と同じ)。
        ClipMenuItem::Reverse => AppEvent::ToggleClipReversed(key),
        ClipMenuItem::AutoFade => {
            select_if_outside(app, target, surface);
            AppEvent::AutoFadeSelectedClips
        }
        ClipMenuItem::AutoCrossfade => {
            select_if_outside(app, target, surface);
            AppEvent::AutoCrossfadeSelectedClips
        }
        ClipMenuItem::BounceInPlace => AppEvent::BounceClipInPlace(key),
        ClipMenuItem::BounceWithFx => AppEvent::BounceClipWithFx(key),
        ClipMenuItem::ExtractChords => return app.open_chord_extract_dialog(key),
        ClipMenuItem::FreezePitch => return app.freeze_clip_pitch(key),
        ClipMenuItem::Open | ClipMenuItem::Rename | ClipMenuItem::LaneColor | ClipMenuItem::Delete => return,
    };
    app.handle_event(event);
}

/// 選択に効く項目の対象を揃える: 右クリックしたものが選択に入っていれば選択全体、入っていなければそれだけを選び直す。
fn select_if_outside(app: &mut AppData, target: ClipMenuTarget, surface: RenameSurface) {
    match target {
        ClipMenuTarget::Arranged(k) => {
            // ノートを選んでいる・ノートの選択を外しただけのときは、クリップの範囲を持っていない。
            if !app.has_clip_range() || !app.selected_clip_refs().contains(&k) {
                app.handle_event(AppEvent::SelectClip { target: k, additive: false });
            }
        }
        ClipMenuTarget::ArrangedLane(k) => {
            // 選ばれて見えるのは範囲の掛かったもの全部 (`selected_automation_clips` はその一部)。
            if !app.arrangement_selected_automation_clip_refs().contains(&k) {
                app.handle_event(AppEvent::SelectAutomationClips(vec![k]));
            }
        }
        ClipMenuTarget::Cell(c) => {
            if !app.live_launcher_cells().contains(&c) {
                app.select_launcher_cell(c, SelectModifier::Single, LauncherPane::of_surface(surface));
            }
        }
    }
}
