//! handler::launcher_press — セルの場所を押した意味 (`docs/plan_session_cell_recording.md` §2.1) と、押しの離し。
//!
//! 画面の ▶ / ■ / ●・Enter・MIDI の割り当て・Launchpad のパッドは、どれも場所を [`AppData::press_slot`] へ渡す。何が起きるかは
//! [`AppData::slot_press`] だけが決める。

use common::model::{InputRules, RowPlayback, TrackInput};

use crate::event_launcher::{LauncherAudioCommand, LauncherCellKey, LauncherEvent, LauncherRow};
use crate::state::cell_take::TakePlace;
use crate::state::{AppData, HeldPress, LauncherFocus};

/// 場所を押すと起きること。
#[derive(Debug, Clone, PartialEq)]
enum SlotPress {
    /// ここへの録音 (`CellTake::id`) を取り消す / 終える。
    Take(u64),
    /// セルを撃つ。
    Cell(LauncherCellKey),
    /// トラックのこの入力の録音を始める。
    Record(u32, TrackInput),
    /// 録音待機なのに録れないトラック: 行を止めず、理由を出す。
    Refuse(String),
    /// 行を止める。
    Stop,
}

impl AppData {
    fn slot_press(&self, row: LauncherRow, scene_index: usize) -> SlotPress {
        let song = self.cur.song_doc.song();
        if let LauncherRow::Track(track) = row
            && let Some(take) = self.cur.recording.cell_takes.at(song, track, scene_index)
        {
            return SlotPress::Take(take.id);
        }
        if let Some(cell) = self.launcher_cell_at(LauncherFocus { row, scene_index }) {
            return SlotPress::Cell(cell);
        }
        self.empty_press(row)
    }

    /// 行 `row` の空の場所を押すと起きること。
    fn empty_press(&self, row: LauncherRow) -> SlotPress {
        let song = self.cur.song_doc.song();
        let LauncherRow::Track(id) = row else { return SlotPress::Stop };
        if !song.track_by_id(id).is_some_and(|t| t.armed) || !crate::handler::launcher_cells::row_accepts_cells(song, row) {
            return SlotPress::Stop;
        }
        self.cell_record_input(id).map_or_else(SlotPress::Refuse, |input| SlotPress::Record(id, input))
    }

    /// トラック `id` の空の場所を押すと録音が始まるか (Launchpad の空きパッドの赤)。
    pub(super) fn empty_cell_records(&self, id: u32) -> bool {
        matches!(self.empty_press(LauncherRow::Track(id)), SlotPress::Record(..))
    }

    /// 録音待機のトラック `id` の空セルに録れる入力。録れなければ、その理由。
    fn cell_record_input(&self, id: u32) -> Result<TrackInput, String> {
        let song = self.cur.song_doc.song();
        let name = song.track_display_name(id);
        if !song.track_effectively_enabled(id) {
            return Err(format!("無効なトラックには録音できません: {name}"));
        }
        let input = song.track_by_id(id).and_then(|t| InputRules::new(song).effective_input(t));
        let input = input.ok_or_else(|| format!("このトラックでは録れないため録音しません: {name}"))?;
        if !self.track_input_available(input) {
            return Err(format!("入力がデバイスに無いため録音しません: {name} ({})", input.label()));
        }
        Ok(input)
    }

    /// セルの場所を押した。離しは [`Self::held_press`]。`immediate` は、撃つ・止めるときだけ効く (録音の始まりと終わりは、いつも
    /// 小節の区切り)。
    pub(crate) fn press_slot(&mut self, row: LauncherRow, scene_index: usize, immediate: bool) {
        match self.slot_press(row, scene_index) {
            SlotPress::Take(id) => self.press_cell_take(id),
            SlotPress::Cell(cell) => self.launch_cell(cell, true, immediate),
            SlotPress::Record(track, input) => self.start_cell_take(track, scene_index, input),
            SlotPress::Refuse(why) => self.ui_ephemeral.status_message = why,
            SlotPress::Stop => self.stop_launcher_row(row, immediate),
        }
    }

    /// 押しで撃つ `events` の離し。**撃つ前に呼ぶ** (場所を押して何が起きるかは、撃つと変わる)。
    pub(crate) fn held_press(&self, events: &[LauncherEvent]) -> HeldPress {
        let release = |event: &LauncherEvent| match *event {
            LauncherEvent::PressSlot { row, scene_index, .. } => match self.slot_press(row, scene_index) {
                SlotPress::Cell(cell) => Some(LauncherEvent::LaunchCell { cell, pressed: false, immediate: false }),
                _ => None,
            },
            _ => event.release(),
        };
        HeldPress::launcher(self.cur.key, events.iter().filter_map(release))
    }

    /// 表示順で `scene_index` 番目の、まだ無い列のシーンか、グループ `group` のまとめセルを撃った。実体が無いので撃つセルは無く、行を
    /// 全部止める (再生は始めない)。そこへ録っている行だけは、録り終えてループへ移る (§2.2)。
    pub(crate) fn launch_beyond(&mut self, group: Option<u32>, scene_index: usize, immediate: bool) {
        let place = TakePlace::at(self.cur.song_doc.song(), scene_index);
        if let Some(group) = group {
            return self.launch_group(group, place, true, immediate);
        }
        let (mut launches, mut takes) = (Vec::new(), Vec::new());
        for row in self.all_launcher_rows().into_iter().filter(|r| self.launcher_row_enabled(*r)).collect::<Vec<_>>() {
            if let Some(take) = self.take_in_row_at(row, place) {
                takes.push(take);
            } else {
                self.set_row_playback(row, RowPlayback::LauncherStopped);
                launches.push(LauncherAudioCommand::StopRow { row, immediate });
            }
        }
        self.set_last_launched_scene(0);
        launches.extend(self.continue_cell_takes(&takes));
        self.send_launches(false, launches);
    }

    /// 場所 `place` へ録っている、行 `row` の動いている録音。
    pub(super) fn take_in_row_at(&self, row: LauncherRow, place: TakePlace) -> Option<u64> {
        let LauncherRow::Track(track) = row else { return None };
        self.cur.recording.cell_takes.active_in(track, place).map(|t| t.id)
    }

    /// 行への最後の操作が録音か。主導権 (`Song`) は録り終えるまで前のセルを指したままなので、これも見ないと、前のセルの離しが
    /// 録音の行を止める。
    pub(super) fn row_is_taken(&self, row: LauncherRow) -> bool {
        matches!(row, LauncherRow::Track(track) if self.cur.recording.cell_takes.owner(track).is_some())
    }

    /// 割り当て先を、いまの曲で撃つものに解く。行 / セルが消えていれば `None`
    /// (パッドの物理位置は残るので、消えた宛先で落ちてはいけない)。
    pub(super) fn launcher_event_of(&self, target: common::model::BindingTarget) -> Option<LauncherEvent> {
        use common::model::BindingTarget as T;
        use LauncherEvent as E;
        Some(match target {
            T::LaunchCell { track_id, scene_id } => {
                let row = LauncherRow::Track(track_id);
                if self.cur.song_doc.song().track_is_pure_group(track_id) {
                    self.cur.song_doc.song().scene_index(scene_id)?;
                    return Some(E::LaunchGroup { group: track_id, scene_id, pressed: true, immediate: false });
                }
                // 列ごと消えている割り当ては何もしない — 「消した列のパッドを押したら関係ない行が止まる」のは事故でしかない。
                let scene_index = self.cur.song_doc.song().scene_index(scene_id)?;
                E::PressSlot { row, scene_index, immediate: false }
            }
            T::LaunchScene { scene_id } => E::LaunchScene { scene_id, pressed: true, immediate: false },
            T::StopLauncherRow { track_id } => E::StopRow { row: LauncherRow::Track(track_id), immediate: false },
            T::StopAllLauncherRows => E::StopAllRows { immediate: false },
            T::SwitchRowToArranger { track_id } => E::RowToArranger { row: LauncherRow::Track(track_id) },
            T::SwitchAllToArranger => E::AllToArranger,
            // r.md #161: 押すたびに切り替える (トランスポートのボタンと同じ口)。
            T::ToggleFollowActions => E::SetFollowActionsEnabled(!self.follow_actions_enabled()),
            _ => return None,
        })
    }

    /// 1 つの押しで撃つものを全部撃つ。同じ buffer で効かせる: 別々に届くと、停止中に押した 2 つ目以降のセルが
    /// 再生開始に乗り遅れ、次の量子化境界まで鳴らない。
    pub(crate) fn launch(&mut self, events: Vec<LauncherEvent>) -> HeldPress {
        let press = self.held_press(&events);
        if !events.is_empty() {
            self.send_atomic(|app| {
                for event in events {
                    app.handle_launcher_event(event);
                }
            });
        }
        press
    }

    /// `Enter`: 焦点の場所を押す ([`Self::press_slot`]。実体の無いプレースホルダ列とその右も同じ)。グループの行は、まとめセルの記号を押したのと同じ。
    /// 行を畳んで焦点がどの面にも見えていない間は、何もしない。
    ///
    /// キーボードには「離す」が無いので **押下だけ**を送る。`Gate` のセルは
    /// 離すまで鳴り続けるが、これは Live のキーボード発火と同じ扱い。
    pub fn launch_focused_cell(&mut self) {
        let Some(focus) = self.launcher_focus() else {
            return;
        };
        use crate::event_launcher::LauncherPane;
        let shown = [LauncherPane::Band, LauncherPane::Mixer]
            .into_iter()
            .any(|p| self.launcher_pane_shown(p) && self.launcher_rows_in(p).contains(&focus.row));
        if !shown {
            return;
        }
        let song = self.cur.song_doc.song();
        match focus.row {
            LauncherRow::Track(group) if song.track_is_pure_group(group) => {
                self.launch_group(group, TakePlace::at(song, focus.scene_index), true, false);
            }
            row => self.press_slot(row, focus.scene_index, false),
        }
    }
}
