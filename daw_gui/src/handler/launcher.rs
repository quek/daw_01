//! handler::launcher — r.md #87 クリップランチャーの **発火 / 行の主導権 / 列 (シーン) の CRUD**。
//!
//! セル側の CRUD とローンチ設定は [`crate::handler::launcher_cells`]。
//! `AppEvent::Launcher(..)` の唯一の dispatcher が [`AppData::handle_launcher_event`]。
//!
//! ## 何を `Song` に書き、何を書かないか (計画書 §1.4)
//!
//! | いつ | `Song` | dirty |
//! |---|---|---|
//! | ユーザーがセル / シーンを撃つ・行を止める・アレンジへ返す | **書き換える** | 立てる |
//! | フォローアクションで次のセルへ移る | 書き換えない (engine の走行状態) | 立てない |
//!
//! 走行位置を保存しないので、書き出しは常に「範囲の先頭で `RowPlayback` を一斉に
//! 撃った」状態から始まり、そこからフォローアクションが決定的に進む
//! (= 同じプロジェクトなら同じファイル、Q9)。
//!
//! 編集は全て [`AppData::edit_song`] チョークポイントを通す (不変条件 5)。
//! `edit_song_checked` を使うのは「同じセルをもう一度撃った」ときに **空の
//! undo step を積まない**ため (押すたびに履歴が伸びると undo が使い物にならない)。

use common::model::{ClipKey, LaunchQuantize, RowPlayback, MASTER_TRACK_ID};

use crate::event_launcher::{
    LauncherAudioCommand, LauncherCellKey, LauncherEvent, LauncherRow,
};
use crate::state::{AppData, HeldPress, LauncherFocus};
use crate::widgets::select_modifier::SelectModifier;

/// engine が publish した行の状態 → 主導権。`LAUNCHER_STATE_ARRANGER` と未知の値 (= 世代違いの子プロセス) は
/// アレンジ — 光らせないほうが、無関係なセルを光らせるより誤解が小さい。**写し方はこの 1 本** (面ごとに match を
/// 書くと、どれか 1 本だけ状態の追加に追従しない)。
#[must_use]
pub fn playback_of_snapshot(snap: &common::audio_bridge::LauncherRowSnapshot) -> RowPlayback {
    use common::audio_bridge::{LAUNCHER_STATE_PLAYING, LAUNCHER_STATE_STOPPED};
    match snap.state {
        LAUNCHER_STATE_PLAYING => RowPlayback::Launcher { clip_id: snap.playing_clip_id },
        LAUNCHER_STATE_STOPPED => RowPlayback::LauncherStopped,
        _ => RowPlayback::Arranger,
    }
}

/// 行のいまの走行状態 ([`AppData::launcher_row_live`])。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LauncherRowLive {
    /// 鳴っているセル (engine の走行状態 > Song の「撃った状態」)。
    pub playback: RowPlayback,
    /// 量子化の境界を待っている予約 (クリップ id, 発火までの残り拍)。クリップ id は
    /// `LAUNCHER_QUEUED_STOP` / `_ARRANGER` のこともある。
    pub queued: Option<(u32, f64)>,
    /// 鳴っているセルの進捗 (0..1)。鳴っていなければ `None`。
    pub progress: Option<f32>,
}

impl AppData {
    // ------------------------------------------------------------------
    // グローバル設定 / MIDI bind 表 / engine への送信 — **差し替え点**
    // ------------------------------------------------------------------

    /// グローバルローンチ量子化 (トランスポートの dropdown、既定 = 1 小節)。
    ///
    /// **SSoT は `Song`** — セルの量子化が `Global` のとき「いつ鳴り始めるか」が
    /// これで決まり、書き出す音が変わるので曲の一部 (計画書 Q9 / Q10)。
    #[must_use]
    pub fn global_launch_quantize(&self) -> LaunchQuantize {
        self.cur.song_doc.song().global_launch_quantize
    }

    /// [`Self::global_launch_quantize`] の setter。`Song` を書き換えて (= `*` が立つ)
    /// engine へも即座に伝える (`LoadSong` を待たずに次の発火から効かせるため)。
    pub fn set_global_launch_quantize(&mut self, q: LaunchQuantize) {
        if self.global_launch_quantize() == q {
            return;
        }
        // `Song` を書き換えれば epoch が上がり、runner の frame flush が `LoadSong` で
        // engine へ届ける。**専用コマンドを持たない** — 同じ値の経路を 2 本持つと
        // どちらが効いたか分からなくなる (SSoT)。次の発火から効けば十分な粒度。
        self.edit_song(|song| song.global_launch_quantize = q);
    }

    /// MIDI → ランチャー操作の binding。**表は `Song.midi_bindings` 1 本**で、
    /// 連続値のパラメータ (CC) と同じ場所に載る。
    #[must_use]
    pub fn launcher_bindings(&self) -> Vec<common::model::MidiBinding> {
        self.cur.song_doc
            .song()
            .midi_bindings
            .iter()
            .filter(|b| b.target.is_launcher())
            .cloned()
            .collect()
    }

    /// 同じ `(channel, input)` の既存 binding を置き換えて 1 件足す
    /// (`handle_midi_control_change` の Learn と同じ replace 規約)。
    /// **パラメータ側の bind とも重複させない** — 同じ入力が 2 つの意味を持つと、
    /// どちらが効くかが表の順序で決まってしまう。
    pub fn add_launcher_binding(&mut self, b: common::model::MidiBinding) {
        self.edit_song(|song| {
            song.midi_bindings
                .retain(|e| !(e.channel == b.channel && e.input == b.input));
            song.midi_bindings.push(b);
        });
    }

    /// ランチャー宛の bind だけを消す (パラメータ側は残す)。
    pub fn clear_launcher_bindings(&mut self) {
        self.edit_song(|song| song.midi_bindings.retain(|b| !b.target.is_launcher()));
    }

    /// 押された MIDI 入力がランチャー宛なら、撃つもの (まだ撃たない)。`Some` の入力は **音源へ流さない**
    /// (パッドで撃ったノートが楽器も鳴らすのを防ぐ)。
    ///
    /// 1. Learn 待ちなら割り当てる (撃つものは無い)
    /// 2. 割り当てに当たれば、その操作
    /// 3. どちらでもなければ `None` (通常の MIDI 経路へ)
    pub(crate) fn launcher_events_for(
        &mut self,
        channel: u8,
        input: common::model::MidiBindInput,
    ) -> Option<Vec<LauncherEvent>> {
        if let Some(target) = self.cur.launcher.learn_target.take() {
            self.add_launcher_binding(common::model::MidiBinding {
                channel,
                input,
                legacy_controller: None,
                target,
            });
            self.ui_ephemeral.status_message = format!(
                "MIDI 割り当て: {input:?} (ch {channel}) → {}",
                target.launcher_label().unwrap_or("")
            );
            return Some(Vec::new());
        }
        let targets: Vec<common::model::BindingTarget> = self
            .cur.song_doc
            .song()
            .midi_bindings
            .iter()
            .filter(|b| b.target.is_launcher() && b.matches(channel, input))
            .map(|b| b.target)
            .collect();
        (!targets.is_empty()).then(|| targets.into_iter().filter_map(|t| self.launcher_event_of(t)).collect())
    }

    /// 割り当て先を、いまの曲で撃つものに解く。行 / セルが消えていれば `None`
    /// (パッドの物理位置は残るので、消えた宛先で落ちてはいけない)。
    fn launcher_event_of(&self, target: common::model::BindingTarget) -> Option<LauncherEvent> {
        use common::model::BindingTarget as T;
        use LauncherEvent as E;
        Some(match target {
            T::LaunchCell { track_id, scene_id } => {
                let row = LauncherRow::Track(track_id);
                if self.cur.song_doc.song().track_is_pure_group(track_id) {
                    self.cur.song_doc.song().scene_index(scene_id)?;
                    return Some(E::LaunchGroup { group: track_id, scene_id, pressed: true, immediate: false });
                }
                if let Some(cell) = self.cell_in_row_at_scene(row, scene_id) {
                    return Some(E::LaunchCell { cell, pressed: true, immediate: false });
                }
                // **列が実在して、そこが空セル**のときだけ停止 (Q11)。
                // 列ごと消えている割り当ては何もしない — 「消した列のパッドを
                // 押したら関係ない行が止まる」のは事故でしかない。
                self.cur.song_doc.song().scene_index(scene_id)?;
                E::StopRow { row, immediate: false }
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
        let press = HeldPress::launch(self.cur.key, &events);
        if !events.is_empty() {
            self.send_atomic(|app| {
                for event in events {
                    app.handle_launcher_event(event);
                }
            });
        }
        press
    }

    /// ランチャー操作を engine へ送る **唯一の口**。
    ///
    /// 行 ([`LauncherRow`]) を protocol の宛先 `(track_id, lane_id)` へ直す。
    /// `lane_id == 0` がトラック行 (安定 id、アーキ不変条件 1)。
    fn launcher_row_ids(row: LauncherRow) -> (u32, u32) {
        match row {
            LauncherRow::Track(id) => (id, 0),
            LauncherRow::Lane(k) => (k.track, k.lane),
        }
    }

    /// r.md #131: 行が実効的に有効なトラックのものか (マスター行は常に有効)。無効な行のセルは撃てない。
    #[must_use]
    pub fn launcher_row_enabled(&self, row: LauncherRow) -> bool {
        self.cur.song_doc.song().track_effectively_enabled(Self::launcher_row_ids(row).0)
    }

    pub(crate) fn send_launcher_audio(&self, cmd: LauncherAudioCommand) {
        use common::protocol::AudioCommand as A;
        let a = match cmd {
            LauncherAudioCommand::LaunchCell { row, clip_id, pressed, immediate } => {
                let (track_id, lane_id) = Self::launcher_row_ids(row);
                A::LaunchCell { project: self.pk(), track_id, lane_id, clip_id, pressed, immediate }
            }
            LauncherAudioCommand::LaunchCellFrom { row, clip_id, phase_beats } => {
                let (track_id, lane_id) = Self::launcher_row_ids(row);
                A::LaunchCellFrom { project: self.pk(), track_id, lane_id, clip_id, phase_beats }
            }
            LauncherAudioCommand::RephaseRows { phase_beats } => {
                A::RephaseLauncherRows { project: self.pk(), phase_beats }
            }
            LauncherAudioCommand::LaunchScene { scene_id, pressed, immediate } => {
                A::LaunchScene { project: self.pk(), scene_id, pressed, immediate }
            }
            LauncherAudioCommand::StopRow { row, immediate } => {
                let (track_id, lane_id) = Self::launcher_row_ids(row);
                A::StopRow { project: self.pk(), track_id, lane_id, immediate }
            }
            LauncherAudioCommand::StopAllRows { immediate } => A::StopAllRows { project: self.pk(), immediate },
            LauncherAudioCommand::SwitchRowToArranger { row } => {
                let (track_id, lane_id) = Self::launcher_row_ids(row);
                A::SwitchRowToArranger { project: self.pk(), track_id, lane_id }
            }
            LauncherAudioCommand::SwitchAllToArranger => A::SwitchAllToArranger { project: self.pk() },
        };
        self.send_audio(a);
    }

    // ------------------------------------------------------------------
    // dispatcher
    // ------------------------------------------------------------------

    /// `AppEvent::Launcher(..)` の本体。
    pub fn handle_launcher_event(&mut self, ev: LauncherEvent) {
        use LauncherEvent as E;
        match ev {
            // ---- 発火 ----
            E::LaunchCell { cell, pressed, immediate } => self.launch_cell(cell, pressed, immediate),
            E::LaunchGroup { group, scene_id, pressed, immediate } => {
                self.launch_group(group, scene_id, pressed, immediate);
            }
            E::PlayFromCellBeat { cell, phase_beats } => self.play_from_cell_beat(cell, phase_beats),
            E::LaunchScene { scene_id, pressed, immediate } => {
                self.launch_scene(scene_id, pressed, immediate)
            }
            E::StopRow { row, immediate } => self.stop_launcher_row(row, immediate),
            E::StopAllRows { immediate } => self.stop_all_launcher_rows(immediate),
            E::RowToArranger { row } => self.row_to_arranger(row),
            E::AllToArranger => self.all_rows_to_arranger(),
            E::SetGlobalQuantize(q) => self.set_global_launch_quantize(q),
            E::SetFollowActionsEnabled(on) => self.request_follow_actions_enabled(on),

            // ---- 表示 ----
            E::SetLayout(l) => self.cur.view.look.launcher_layout = l,
            E::CycleLayout => {
                self.cur.view.look.launcher_layout = self.cur.view.look.launcher_layout.cycle();
            }

            // ---- 選択とフォーカス ----
            E::SelectCell { cell, modifier, pane } => self.select_launcher_cell(cell, modifier, pane),
            E::SelectScene { scene_id, modifier } => self.select_scene(scene_id, modifier),
            E::OpenCellEditor(cell) => self.open_cell_editor(cell),
            E::SelectSlot { row, scene_index, modifier, pane } => {
                self.select_launcher_slot(LauncherFocus { row, scene_index }, modifier, pane);
            }
            E::SetHover { pane, at } => {
                self.cur.launcher.hover[pane as usize] =
                    at.map(|(row, scene_index)| LauncherFocus { row, scene_index });
            }
            E::MoveFocus { dx, dy, extend } => self.move_launcher_focus(dx, dy, extend),
            E::LaunchFocused => self.launch_focused_cell(),

            // ---- 列 (シーン) ----
            E::AddScene => self.add_scene(),
            E::AddSceneAt(index) => self.add_scene_at(index),
            E::DeleteScenes(ids) => self.delete_scenes(&ids),
            E::DuplicateScenes { scene_ids, unique } => self.duplicate_scenes(&scene_ids, unique),
            E::MoveScene { scene_id, to_index } => self.move_scene(scene_id, to_index),
            E::SetSceneColor { scene_id, color } => self.set_scene_color(scene_id, color),
            E::CaptureScene => self.capture_scene(),
            E::SetSceneFollow { scene_ids, edit } => self.set_scene_follow(&scene_ids, edit),

            // ---- セル (launcher_cells.rs) ----
            E::CreateCell { row, scene_index } => self.create_launcher_cell(row, scene_index),
            E::CreateTextCell { row, scene_index } => self.create_text_cell(row, scene_index),
            E::DeleteCells(cells) => self.delete_launcher_cells(&cells),
            E::DuplicateCells { cells, unique } => self.duplicate_launcher_cells(&cells, unique),
            E::MoveCells { moves, mode } => self.move_launcher_cells(&moves, mode),
            E::DropClipsToCells { drops, mode } => self.drop_clips_to_cells(&drops, mode),
            E::DropCellsToArranger { drops, mode } => self.drop_cells_to_arranger(&drops, mode),
            E::DropSceneToArranger { scene_id, to_start_beat, mode } => {
                self.drop_scene_to_arranger(scene_id, to_start_beat, mode);
            }
            E::SetLaunchSettings { cells, edit } => self.set_launch_settings(&cells, edit),
            E::SetCellLength { cells, beats } => self.set_cell_length(&cells, beats),
            E::SetCellLoop { cell, start, end } => self.set_cell_loop(cell, start, end),

            // ---- MIDI ----
            E::StartLearn(target) => {
                self.cur.launcher.learn_target = Some(target);
                self.ui_ephemeral.status_message =
                    format!("MIDI Learn: 次のノート / CC を「{}」に割り当てます", target.launcher_label().unwrap_or(""));
            }
            E::CancelLearn => self.cur.launcher.learn_target = None,
            E::ClearBindings => {
                self.clear_launcher_bindings();
                self.ui_ephemeral.status_message = "ランチャーの MIDI 割り当てを消しました".into();
            }
        }
    }

    // ------------------------------------------------------------------
    // 行の主導権
    // ------------------------------------------------------------------

    /// 行の現在の主導権。行が実在しなければ [`RowPlayback::Arranger`]。
    #[must_use]
    pub fn row_playback(&self, row: LauncherRow) -> RowPlayback {
        let song = self.cur.song_doc.song();
        match row {
            LauncherRow::Track(id) => song.track_by_id(id).map_or(RowPlayback::Arranger, |t| t.launcher),
            LauncherRow::Lane(k) => song
                .automation_lane_by_key(k.track, k.lane)
                .map_or(RowPlayback::Arranger, |l| l.launcher),
        }
    }

    /// 行の**走行中**の主導権 (engine 観測値。届いていなければ `Song` の値)。
    /// 「いま何が鳴っているか」で判断すべきものはこれを読む
    /// (`Song` 側は「ユーザーが最後に撃った起点」で、走行中の遷移を含まない)。
    #[must_use]
    pub fn running_playback(&self, row: LauncherRow) -> RowPlayback {
        let (track_id, lane_id) = Self::launcher_row_ids(row);
        match self.launcher_running_row(track_id, lane_id) {
            Some(s) => playback_of_snapshot(&s),
            None => self.row_playback(row),
        }
    }

    /// 行の主導権を書く。再生状態なので undo にも `*` にも入れない
    /// (`edit_playback`、計画書 §1.3)。戻り値 = 実際に書き換わったか。
    fn set_row_playback(&mut self, row: LauncherRow, next: RowPlayback) -> bool {
        self.edit_playback(|song| match row {
            LauncherRow::Track(id) => song.track_by_id_mut(id).is_some_and(|t| {
                let changed = t.launcher != next;
                t.launcher = next;
                changed
            }),
            LauncherRow::Lane(k) => song
                .automation_lane_by_key_mut(k.track, k.lane)
                .is_some_and(|l| {
                    let changed = l.launcher != next;
                    l.launcher = next;
                    changed
                }),
        })
    }

    /// セルを撃つ / 離す。
    ///
    /// `Song` に書くのは **「ユーザーが最後に撃った状態」** だけ。押下の解釈は
    /// セルの [`LaunchMode`](common::model::LaunchMode) に従う:
    /// - `Trigger` / `Repeat` — 押下で発火、離しても `Song` は変えない
    ///   (`Repeat` の「押している間の撃ち直し」 は engine の仕事)
    /// - `Gate` — 離すと停止
    /// - `Toggle` — 鳴っているセルをもう一度押すと停止
    ///
    /// `immediate` = 量子化を待たず今すぐ (r.md #126)。
    pub fn launch_cell(&mut self, cell: LauncherCellKey, pressed: bool, immediate: bool) {
        if let Some(launch) = self.press_cell(cell, pressed, immediate) {
            self.send_launches(pressed, vec![launch]);
        }
    }

    /// グループ `group` のまとめセルを撃つ / 離す ([`LauncherEvent::LaunchGroup`])。子孫ごとの解釈は 1 つずつ撃ったときと
    /// 同じで、engine へは 1 つに括って送る (停止中に撃っても全部が同じ拍から鳴る)。無効なトラックは触らない。
    pub fn launch_group(&mut self, group: u32, scene_id: u32, pressed: bool, immediate: bool) {
        let rows = self.group_launch_rows(group);
        // 撃つセルが 1 つも無い列は「全部止める」(まとめセルの ■)。再生は始めない。
        if !rows.iter().any(|r| self.cell_in_row_at_scene(*r, scene_id).is_some()) {
            if pressed {
                self.stop_launcher_row(LauncherRow::Track(group), immediate);
            }
            return;
        }
        let mut launches = Vec::new();
        for row in rows {
            if let Some(cell) = self.cell_in_row_at_scene(row, scene_id) {
                launches.extend(self.press_cell(cell, pressed, immediate));
            } else if pressed {
                self.set_row_playback(row, RowPlayback::LauncherStopped);
                launches.push(LauncherAudioCommand::StopRow { row, immediate });
            }
        }
        self.send_launches(pressed, launches);
    }

    /// グループ `group` のまとめセルが撃つ行: 孫まで含む子孫のトラックの行。無効なトラックは除く
    /// (レーンの行は、トラックのセルの ▶ と同じく含めない)。
    fn group_launch_rows(&self, group: u32) -> Vec<LauncherRow> {
        self.cur
            .song_doc
            .song()
            .group_cell_tracks(group)
            .map(|t| LauncherRow::Track(t.id))
            .filter(|r| self.launcher_row_enabled(*r))
            .collect()
    }

    /// 行 `row` を止める / 返す操作が効く行。純粋なグループなら子孫の全部に、グループ自身 (入れ子のグループも) を足す:
    /// グループも画像・映像・字幕のクリップと、グループになる前のセルを持ち、シーンや「全部止める」はその行も握る。
    /// ほかはその行だけ。
    fn rows_driven_by(&self, row: LauncherRow) -> Vec<LauncherRow> {
        let song = self.cur.song_doc.song();
        match row {
            LauncherRow::Track(group) if song.track_is_pure_group(group) => song
                .tracks
                .iter()
                .filter(|t| song.track_is_within(t.id, group))
                .map(|t| LauncherRow::Track(t.id))
                .filter(|r| self.launcher_row_enabled(*r))
                .collect(),
            _ => vec![row],
        }
    }

    /// グループ `group` の止める操作が効く行のどれかがセルを鳴らしているか (Launchpad の Stop Clip の LED)。
    #[must_use]
    pub fn group_is_playing_cells(&self, group: u32) -> bool {
        self.rows_driven_by(LauncherRow::Track(group)).into_iter().any(|r| self.running_playback(r).playing_clip_id().is_some())
    }

    /// 純粋なグループの行の状態 (■ と返すボタンの点灯・点滅)。ボタンが効く行 ([`Self::rows_driven_by`]) から決める: どれかを
    /// ランチャーが握っていれば返すボタンが灯り、止める / 返す予約がどれかにあれば点滅する。
    #[must_use]
    pub fn group_row_live(&self, group: u32) -> LauncherRowLive {
        use common::audio_bridge::{LAUNCHER_QUEUED_ARRANGER, LAUNCHER_QUEUED_STOP};
        let mut out = LauncherRowLive { playback: RowPlayback::Arranger, queued: None, progress: None };
        for row in self.rows_driven_by(LauncherRow::Track(group)) {
            let live = self.launcher_row_live(row.track_id(), 0, self.row_playback(row), |_| None);
            if live.playback.is_launcher() {
                out.playback = RowPlayback::LauncherStopped;
            }
            let queued = live.queued.filter(|(id, _)| [LAUNCHER_QUEUED_STOP, LAUNCHER_QUEUED_ARRANGER].contains(id));
            out.queued = out.queued.or(queued);
        }
        out
    }

    /// セルを撃った / 離したことを `Song` へ書き、engine へ送る命令を返す (無効なトラックなら `None`)。送るのは
    /// [`Self::send_launches`] — transport を動かす前の「再生中か」で全部のセルを解釈するために分けてある。
    fn press_cell(&mut self, cell: LauncherCellKey, pressed: bool, immediate: bool) -> Option<LauncherAudioCommand> {
        use common::model::LaunchMode;
        let row = cell.row();
        // r.md #131: 無効トラックのセルは発火できない (engine 側も行の集合に居ない)。
        if !self.launcher_row_enabled(row) {
            return None;
        }
        let clip_id = cell.clip_id();
        let mode = self.launch_settings_of(cell).map_or(LaunchMode::Trigger, |s| s.mode);
        // Toggle の判定は **いま鳴っているセル** で行う。`Song` 側 (= 最後に撃った
        // 起点) だけで見ると、フォローアクションで別のセルへ移った後に engine と
        // 判断が食い違い、「鳴っているセルをもう一度押したのに止まらない」になる。
        //
        // **停止中は「鳴っている」ではない。** ランチャーの走行状態は停止で消えない
        // (計画書 §0) ので、Space で止めた行の publish は `Cell` のまま残る。それを
        // そのまま Toggle の「もう一度押した」と読むと、停止 → ▶ が停止予約になり
        // その行だけ 1 回鳴らない。engine の `press_cell` も同じ値
        // (`FireAt::is_playing` = transport 要求を消費する前の `playing`) で判断する
        // ので、**両側を同時に直さないと** GUI が書いた `LauncherStopped` を
        // `sync_saved_rows` が後から適用してセルが消える。
        let playing_this = self.cur.transport.is_playing
            && self.running_playback(row) == RowPlayback::Launcher { clip_id };
        // Gate の離しは **その行がまだこのセルを起点にしているとき**だけ止める。
        // 間に別のセルを撃った行を止めてしまうと、engine (`release_cell` の
        // `held_clip_id` ガード) と `Song` が食い違い、停止 → 再生で音が変わる。
        let holds_this = self.row_playback(row) == RowPlayback::Launcher { clip_id };
        let next = match (mode, pressed) {
            (LaunchMode::Gate, false) if holds_this => Some(RowPlayback::LauncherStopped),
            (LaunchMode::Gate, false) => None,
            (LaunchMode::Toggle, true) if playing_this => Some(RowPlayback::LauncherStopped),
            (_, true) => Some(RowPlayback::Launcher { clip_id }),
            (_, false) => None,
        };
        if let Some(next) = next {
            self.set_row_playback(row, next);
        }
        Some(LauncherAudioCommand::LaunchCell { row, clip_id, pressed, immediate })
    }

    /// 発火を engine へ送る。`start` なら停止中の transport も走らせる ([`Self::ensure_transport_rolling`])。
    ///
    /// **再生を始めるときは、発火と同じ buffer で効かせる** (`send_atomic`)。別々に届いて間に
    /// 1 buffer 挟まると、engine は再生開始の buffer で発火を知らず、次の buffer で受けた発火を
    /// 「小節頭を過ぎた」として次の量子化境界まで待たせる (稀に 1 小節鳴らない)。
    /// 1 つの操作で複数を撃つときも同じ (割れると、即時の発火が 1 buffer ずれる)。再生中の 1 件は括らない。
    fn send_launches(&mut self, start: bool, launches: Vec<LauncherAudioCommand>) {
        let start = start && !self.cur.transport.is_playing;
        if start || launches.len() > 1 {
            self.send_atomic(|app| {
                if start {
                    app.ensure_transport_rolling();
                }
                for launch in launches {
                    app.send_launcher_audio(launch);
                }
            });
        } else {
            for launch in launches {
                self.send_launcher_audio(launch);
            }
        }
    }

    /// ピアノロールの `f`: **全体を `phase_beats` (セルの `start_beat` からの拍) から再生**
    /// ([`LauncherEvent::PlayFromCellBeat`])。
    ///
    /// 1. song の playhead を **相対 seek** する ([`Self::cell_beat_to_song_beat`]:
    ///    `cell` が今 song 上のどこで鳴っているかを基準に、同じ周回の中でその拍に当たる
    ///    song 位置へ)。アレンジは今いる場所の近くに留まり、アレンジ主導の行はこれで
    ///    動く。`cell` が鳴っていなければ基準が無いので seek しない (停止中ならホームから
    ///    再生を始めるだけ)。
    /// 2. `cell` をその拍から撃つ。`Song` へは [`Self::launch_cell`] の押下と同じ
    ///    「このセルを撃った」だけを書く (走行位置は engine が持つ、計画書 §1.4)。
    ///    [`LaunchMode`](common::model::LaunchMode) は見ない — 「ここから鳴らせ」に
    ///    押下 / 離しの対は無いので、Toggle で鳴っているセルを止めたり Gate で握ったり
    ///    しない (engine の `launch_cell_from` も同じ)。
    /// 3. セルを鳴らしている他の全行も同じ拍へ揃える (engine の `rephase_running`。
    ///    停止中の行は鳴らさない)。`Song` 側の「最後に撃った状態」は変わらないので書かない。
    ///
    /// 1 の seek / 再生開始と 2 / 3 は **1 つの括りで** engine へ届ける (`send_atomic`)。再生が
    /// 読み込み待ちで預かりになったら (`TransportState::pending_play`) 2 / 3 も一緒に預け、
    /// 再発火した `Play` と同じ括りで送る — 先に送ると、後から届く `Play` の撃ち直し (reseed) が
    /// 位相を捨て、セルは次の境界で頭から鳴る。
    pub fn play_from_cell_beat(&mut self, cell: LauncherCellKey, phase_beats: f64) {
        let row = cell.row();
        let clip_id = cell.clip_id();
        if !self.launcher_row_enabled(row) {
            return;
        }
        self.set_row_playback(row, RowPlayback::Launcher { clip_id });
        let seek = self.cell_beat_to_song_beat(cell, phase_beats);
        // seek / 再生開始 / セルの頭出し / 他行の揃えを、同じ buffer で効かせる。頭出しと揃えの
        // 2 つだけ (再生中で `cell` が鳴っていない) でも括る — 割れると、先に鳴り出した `cell` を
        // 次の buffer の揃えがもう一度撃ち直す。
        self.send_atomic(|app| {
            match seek {
                Some(song_beat) => app.action_play_from_cursor(song_beat),
                None => app.ensure_transport_rolling(),
            }
            if app.cur.transport.pending_play.is_some() {
                app.cur.transport.pending_play_cell_from = Some((cell, phase_beats));
                return;
            }
            app.send_play_from_cell(cell, phase_beats);
        });
    }

    /// [`Self::play_from_cell_beat`] の 2 / 3 を engine へ送る。**呼び出しは `send_atomic` の中で** —
    /// 2 つが別の buffer に割れると、鳴り出したセルを揃えがもう一度撃ち直す。
    pub(crate) fn send_play_from_cell(&self, cell: LauncherCellKey, phase_beats: f64) {
        let (row, clip_id) = (cell.row(), cell.clip_id());
        self.send_launcher_audio(LauncherAudioCommand::LaunchCellFrom { row, clip_id, phase_beats });
        self.send_launcher_audio(LauncherAudioCommand::RephaseRows { phase_beats });
    }

    /// 鳴っているセル `cell` の「セル内の拍 `phase_beats`」に当たる song の拍。
    ///
    /// 今の周回を基準にする: `song 拍 = 今の playhead - 今のセル内位相 + 目的の位相`
    /// (目的の位相はループ長で折り返し、ワンショットは末尾で切る — engine の
    /// `CellRef::phase_from` と同じ規則)。位相は engine の publish (`launch_beat`) から
    /// 映像 / 編集面と同じ式 ([`crate::launcher_time::cell_phase`]) で解く。
    /// セルが鳴っていない (行が publish されていない / 別のセル / 停止中) なら `None`。
    #[must_use]
    fn cell_beat_to_song_beat(&self, cell: LauncherCellKey, phase_beats: f64) -> Option<f64> {
        let (track_id, lane_id) = Self::launcher_row_ids(cell.row());
        let snap = self.launcher_running_row(track_id, lane_id)?;
        if snap.state != common::audio_bridge::LAUNCHER_STATE_PLAYING
            || snap.playing_clip_id != cell.clip_id()
        {
            return None;
        }
        let (len, looping) = cell_loop_of(self.cur.song_doc.song(), cell)?;
        let playhead = self.cur.transport.playhead_beat?;
        let now = crate::launcher_time::cell_phase(snap.launch_beat, playhead, len, looping)?;
        let want = if !len.is_finite() || len <= 0.0 || !phase_beats.is_finite() {
            0.0
        } else if looping {
            phase_beats.rem_euclid(len)
        } else {
            phase_beats.clamp(0.0, len)
        };
        Some(playhead - now + want)
    }

    /// 列 (シーン) を撃つ。
    ///
    /// - その列に **セルがある行** はそのセルを鳴らす (= ランチャーが主導権を奪う)
    /// - その列にセルが無く、**既にランチャーが握っている行**は停止する
    ///   (空セル = 停止、Q11)
    ///
    /// **全行がランチャーへ移る** (Bitwig: シーンを撃つと全トラックが Launcher
    /// 制御になる)。列にセルが無い行が「アレンジのまま鳴り続ける」ことは無い —
    /// 撃った直後にアレンジの音とセルの音が混ざるのを避けるため。
    pub fn launch_scene(&mut self, scene_id: u32, pressed: bool, immediate: bool) {
        if pressed {
            let mut plan: Vec<(LauncherRow, RowPlayback)> = Vec::new();
            // シーンを撃つと **全行がランチャーへ移る** (Bitwig: triggering a scene
            // shifts all tracks to Launcher control)。その列にセルが無い行は停止
            // (計画書 Q11 「空セル = 停止」)。アレンジ主導のまま残すと、シーンを撃った
            // 直後にアレンジの音とセルの音が混ざって鳴る。
            // r.md #131: 無効トラックの行は触らない (engine の列の発火も掴まない)。
            for row in self.all_launcher_rows().into_iter().filter(|r| self.launcher_row_enabled(*r)) {
                let next = match self.cell_in_row_at_scene(row, scene_id) {
                    Some(cell) => RowPlayback::Launcher { clip_id: cell.clip_id() },
                    None => RowPlayback::LauncherStopped,
                };
                plan.push((row, next));
            }
            // 1 event = 1 undo step (`edit_song` の ambient scope が squash する)。
            for (row, next) in plan {
                self.set_row_playback(row, next);
            }
            // 列の連鎖の起点も同時に確定する (行の起点と対、§1.4)。実体の無い列
            // (`scene_id == 0` = 全行停止) は「起点なし」なのでそのまま 0 が入る。
            self.set_last_launched_scene(scene_id);
        } else {
            self.release_scene(scene_id);
        }
        // 実体の無い列 (`scene_id == 0`) を撃つのは「全行停止」なので、**これで
        // 再生を始めない** — 止めるつもりの操作が再生の開始になってしまう。
        let launch = LauncherAudioCommand::LaunchScene { scene_id, pressed, immediate };
        self.send_launches(pressed && scene_id != 0, vec![launch]);
    }

    /// 列の **離し**。engine の `release_scene` → `release_cell` と同じ解釈を
    /// `Song` 側にも書く: その列の [`LaunchMode::Gate`](common::model::LaunchMode::Gate)
    /// のセルを起点にしている行は停止へ落ちる。書かないと「起点」だけ鳴りっぱなしの
    /// まま残り、停止 → 再生と書き出しが **離したはずのセルから始まる** (§1.4 / Q9)。
    ///
    /// 「まだその起点か」で絞るのは engine が `held_clip_id` で見ている条件と同じ —
    /// 間に別のセルを撃った行は、列の離しの対象ではない。走行位置ではなく起点
    /// (`Song`) で見るのは、フォローアクションで音が次のセルへ移っても
    /// **押しているのは最初に撃ったセル**だから (走行位置は `Song` に無い)。
    fn release_scene(&mut self, scene_id: u32) {
        let stop: Vec<LauncherRow> = self
            .all_launcher_rows()
            .into_iter()
            .filter(|row| self.scene_cell_is_held_gate(*row, scene_id))
            .collect();
        for row in stop {
            self.set_row_playback(row, RowPlayback::LauncherStopped);
        }
    }

    /// 行 `row` の列 `scene_id` のセルが **Gate** で、かつその行の起点が
    /// まだそのセルか ([`Self::release_scene`] の絞り込み条件)。
    fn scene_cell_is_held_gate(&self, row: LauncherRow, scene_id: u32) -> bool {
        let Some(cell) = self.cell_in_row_at_scene(row, scene_id) else {
            return false;
        };
        self.launch_settings_of(cell).map(|s| s.mode) == Some(common::model::LaunchMode::Gate)
            && self.row_playback(row) == (RowPlayback::Launcher { clip_id: cell.clip_id() })
    }

    /// 停止中にセル / シーンを撃ったら、その操作自体が再生の開始になる
    /// (Live / Bitwig と同じ — ▶ を押したのに何も鳴らない状態を作らない)。
    ///
    /// ランチャーの走行は transport の拍 (`playhead_beats`) で進むので、停止した
    /// ままでは engine が行を解いても音にならない。撃った瞬間に鳴り出すこと
    /// (量子化待ちに落ちないこと) は engine 側が担保する — `process_buffer` が
    /// **transport 要求を消費する前**の `playing` を発火拍の解決に渡す。
    ///
    /// 再生位置は Space と同じく**ホーム**へ頭出しし、セルはそこから Launch の量子化に
    /// 従って鳴る (engine の `FireAt::beat` — ホームが小節頭ならその場、途中なら次の
    /// 小節頭まで待つ。アレンジの再生と同じ格子)。止まっていた位置から走らせると
    /// 「どこで止めたか」で鳴り出す拍が変わり、Space の頭出しと食い違う。
    fn ensure_transport_rolling(&mut self) {
        if !self.cur.transport.is_playing {
            self.start_transport(None, crate::state::PlayFrom::Home);
        }
    }

    /// 行の Stop Clips: ランチャーが握ったまま無音にする (アレンジへは戻さない)。
    /// `immediate` = 量子化を待たず今すぐ (r.md #126)。
    /// 純粋なグループの行なら、子孫の行を全部同時に止める ([`Self::rows_driven_by`])。
    pub fn stop_launcher_row(&mut self, row: LauncherRow, immediate: bool) {
        let mut stops = Vec::new();
        for row in self.rows_driven_by(row) {
            self.set_row_playback(row, RowPlayback::LauncherStopped);
            stops.push(LauncherAudioCommand::StopRow { row, immediate });
        }
        self.send_launches(false, stops);
    }

    /// 全行の Stop Clips。
    ///
    /// 列の連鎖の起点も降ろす — 残すと、engine の `seed_from_song` が停止 → 再生 /
    /// 書き出しのたびにその列のフォローアクションを arm し直し、**全部止めたはずの
    /// 行が勝手に鳴り出す** (§1.4 / Q9 の「聴こえている通りに書き出す」が破れる)。
    pub fn stop_all_launcher_rows(&mut self, immediate: bool) {
        for row in self.all_launcher_rows() {
            self.set_row_playback(row, RowPlayback::LauncherStopped);
        }
        self.set_last_launched_scene(0);
        self.send_launcher_audio(LauncherAudioCommand::StopAllRows { immediate });
    }

    /// 行をアレンジ主導へ戻す (Switch Playback to Arranger)。純粋なグループの行なら、子孫の行を全部同時に戻す。
    pub fn row_to_arranger(&mut self, row: LauncherRow) {
        let mut switches = Vec::new();
        for row in self.rows_driven_by(row) {
            self.set_row_playback(row, RowPlayback::Arranger);
            switches.push(LauncherAudioCommand::SwitchRowToArranger { row });
        }
        self.send_launches(false, switches);
    }

    /// 全行をアレンジ主導へ戻す (帯の返す列の上端)。
    /// 列の連鎖の起点も降ろす ([`Self::stop_all_launcher_rows`] と同じ理由)。
    pub fn all_rows_to_arranger(&mut self) {
        for row in self.all_launcher_rows() {
            self.set_row_playback(row, RowPlayback::Arranger);
        }
        self.set_last_launched_scene(0);
        self.send_launcher_audio(LauncherAudioCommand::SwitchAllToArranger);
    }

    /// 列の連鎖の起点 (`Song.last_launched_scene_id`) を書く。
    ///
    /// **ユーザーが撃った列だけ**を書く (`0` = 起点なし)。フォローアクションで
    /// 移った先は engine の走行状態にしか無く、ここへ書いてはいけない — 書くと
    /// 「何秒鳴らしてから書き出したか」で出力が変わり、Q9 の再現性が壊れる
    /// (計画書 §1.4、`Song::last_launched_scene_id` の doc)。
    fn set_last_launched_scene(&mut self, scene_id: u32) -> bool {
        self.edit_playback(|song| {
            if song.last_launched_scene_id == scene_id {
                return false;
            }
            song.last_launched_scene_id = scene_id;
            true
        })
    }

    // ------------------------------------------------------------------
    // 行の並び (キーボード移動と一括操作の順序)
    // ------------------------------------------------------------------

    /// セルを持ちうる **全部の行** (曲の構造そのもの)。
    ///
    /// 集合の定義は engine の `for_each_launcher_row` と同じ — 「通常トラック行 +
    /// オートメーションレーン行 + マスター行 (`song_lanes`)」から、テンポ / 拍子
    /// レーンだけを [`AutomationTarget::accepts_launcher_cells`](common::model::AutomationTarget::accepts_launcher_cells)
    /// で外す。外さないと、シーン発火 / 全停止がそこへ `RowPlayback` を書いて
    /// `*` が立つのに engine は無視する (= 押しても音が変わらない編集が積まれる)。
    ///
    /// [`Self::launcher_rows`] と違って **表示の折りたたみを一切見ない**。
    /// シーン発火 / 全停止 / 全行アレンジ復帰 / Capture は「いま画面に出ている行」
    /// ではなく曲の全行に効かなければならない — グループを畳んだだけで子トラックが
    /// シーン発火から外れたり、畳んだ行がランチャーに握られたまま「アレンジに戻す」
    /// で戻らなくなったりする (ボタンは点灯し続けるのに押しても直らない)。
    #[must_use]
    pub fn all_launcher_rows(&self) -> Vec<LauncherRow> {
        all_rows_of(self.cur.song_doc.song())
    }

    /// r.md #87: poller が 30Hz で読んだ engine の**走行状態**を取り込む。
    ///
    /// 丸ごと入れ替える (差分適用しない) — engine 側は毎 buffer 全行を publish し
    /// 直すので、部分更新にすると「消えた行」が残る。`Song` には一切書かない
    /// (計画書 §1.4 — 書くとフォローアクションのたびに `*` が立ち、書き出しの
    /// 再現性も壊れる)。
    pub(crate) fn on_launcher_rows_tick(
        &mut self,
        rows: Vec<(u64, common::audio_bridge::LauncherRowSnapshot)>,
    ) {
        self.cur.launcher.running = rows;
    }

    /// クリップ編集面が出すプレイヘッド拍 (ピアノロールの軸へは [`Self::pianoroll_playhead_beat`])。
    ///
    /// **ランチャーのセルを開いているときは「セルの中のどこを鳴らしているか」**。
    /// セルは自分の時間軸で走る (`start_beat` は契約上 0) ので、song の playhead を
    /// そのまま出すと編集面の外を指してしまい **線が 1 本も見えない**。位相は映像側と
    /// 同じ [`crate::launcher_time::cell_phase`] で解く (音・絵・編集面で式が 1 本)。
    ///
    /// アレンジのクリップは従来どおり song の playhead。鳴っていないセルは `None`。
    #[must_use]
    pub fn editor_playhead_beat(&self, target: ClipKey) -> Option<f64> {
        let song = self.cur.song_doc.song();
        let Some(track) = song.track_by_id(target.track_id) else {
            return self.cur.transport.playhead_beat;
        };
        let Some(cell) = track.session_clip_by_id(target.clip_id) else {
            // アレンジのクリップ。
            return self.cur.transport.playhead_beat;
        };
        let snap = self.launcher_running_row(target.track_id, 0)?;
        if snap.state != common::audio_bridge::LAUNCHER_STATE_PLAYING
            || snap.playing_clip_id != target.clip_id
        {
            return None;
        }
        let playhead = self.cur.transport.playhead_beat?;
        let phase = crate::launcher_time::cell_phase(
            snap.launch_beat,
            playhead,
            cell.clip.length_beats,
            cell.launch.looping,
        )?;
        Some(cell.clip.start_beat + phase)
    }

    /// ピアノロールの軸でのプレイヘッド拍。[`Self::editor_playhead_beat`] のセルの拍はループの頭からの位相なので、
    /// ループの頭 (content の拍) を足す。
    #[must_use]
    pub fn pianoroll_playhead_beat(&self, target: ClipKey) -> Option<f64> {
        let beat = self.editor_playhead_beat(target)?;
        let song = self.cur.song_doc.song();
        let in_content = |c: &common::model::Clip| song.editor_origin_beat(target) + c.song_to_content_beat(beat);
        Some(song.clip_by_key(target).map_or(beat, in_content))
    }

    /// r.md #121: クリップ編集面の ruler に描くホーム (Space が再生を始める位置)。
    /// アレンジのクリップは song の拍そのもの。 ランチャーのセルは自分の時間軸で回る
    /// (= song の拍を写すと無意味な位置を指す) ので `None`。
    #[must_use]
    pub fn editor_home_beat(&self, target: ClipKey) -> Option<f64> {
        let song = self.cur.song_doc.song();
        if song.is_session_clip(target) {
            return None;
        }
        self.cur.transport.home_beat}

    /// 行の走行状態 (engine 観測値)。`None` = engine がその行を publish していない
    /// (= 停止中 / まだ届いていない) ので、呼び側は `Song.launcher` へ倒す。
    /// r.md #87: 走行状態を映像側の形 ([`crate::launcher_time::RunningRow`]) へ直す。
    ///
    /// **プレビューと動画書き出しはこれを通す** — 通さないと `Song.launcher`
    /// (= 撃った起点) だけで解くことになり、フォローアクションで音が次のセルへ
    /// 移っても絵が前のセルのままになる。engine が publish していない行は
    /// 表に載らず、`RowTimeline` 側が `Song` へ倒す。
    #[must_use]
    pub fn launcher_running_rows(&self) -> Vec<crate::launcher_time::RunningRow> {
        use crate::launcher_time::{RowId, RunningRow};
        self.cur.launcher
            .running
            .iter()
            .map(|(key, snap)| {
                #[allow(clippy::cast_possible_truncation)]
                let track = (*key >> 32) as u32;
                #[allow(clippy::cast_possible_truncation)]
                let lane = (*key & 0xFFFF_FFFF) as u32;
                RunningRow {
                    row: if lane == 0 { RowId::track(track) } else { RowId::lane(track, lane) },
                    state: playback_of_snapshot(snap),
                    launch_beat: snap.launch_beat,
                }
            })
            .collect()
    }

    #[must_use]
    pub fn launcher_running_row(
        &self,
        track_id: u32,
        lane_id: u32,
    ) -> Option<common::audio_bridge::LauncherRowSnapshot> {
        let want = (u64::from(track_id) << 32) | u64::from(lane_id);
        self.cur.launcher.running.iter().find(|(k, _)| *k == want).map(|(_, s)| *s)
    }

    /// 行のいまの走行状態 (鳴っているセル / 予約 / 進捗)。ランチャー帯・Mixer の格子・Launchpad の LED が
    /// **同じこの 1 本**で決める (面ごとに解くと、どれか 1 面だけ前のセルを光らせ続ける)。
    ///
    /// `Song` が持つのは「ユーザーが最後に撃った状態」= 再生の起点だけ (`song_playback`) で、**フォローアクション
    /// で移った先は engine の走行状態にしか出ない** (計画書 §1.4)。engine が publish していない行 (停止中 / まだ
    /// 届いていない) は `song_playback` をそのまま使う — 起動直後や再生前でも「撃ってあるセル」が正しく光る。
    ///
    /// `cell_len(clip_id)` = そのセルの (長さ拍, ループするか)。進捗を毎フレーム滑らかに解くのに使う。
    #[must_use]
    pub fn launcher_row_live(
        &self,
        track_id: u32,
        lane_id: u32,
        song_playback: common::model::RowPlayback,
        cell_len: impl Fn(u32) -> Option<(f64, bool)>,
    ) -> LauncherRowLive {
        use common::audio_bridge::LAUNCHER_STATE_PLAYING;
        let Some(snap) = self.launcher_running_row(track_id, lane_id) else {
            return LauncherRowLive { playback: song_playback, queued: None, progress: None };
        };
        let playhead = self.cur.transport.playhead_beat;
        // 予約 (量子化境界待ち)。**残り拍は engine の発火拍から引くだけ** — GUI 側で境界を解き直すと、
        // グローバル量子化を迂回するシーンのフォローアクション由来の予約で必ず食い違う。
        let queued = playhead
            .filter(|_| snap.queued_clip_id != 0)
            .map(|ph| (snap.queued_clip_id, snap.queued_at_beat - ph))
            .filter(|(_, remaining)| remaining.is_finite());
        let playback = playback_of_snapshot(&snap);
        // **進捗は engine の 30Hz スカラーではなく、撃った拍から毎フレーム解く** (publish は 30Hz なので、
        // そのまま描くと進捗バーがカクつく)。位相の式は映像 / クリップ編集面と同じ 1 本 (`cell_phase`)。
        // 解けないとき (長さ 0 / まだ届いていない) だけ publish 値へ倒す。
        let progress = (snap.state == LAUNCHER_STATE_PLAYING)
            .then(|| {
                let smooth = playhead.and_then(|ph| {
                    let (len, looping) = cell_len(snap.playing_clip_id)?;
                    let phase = crate::launcher_time::cell_phase(snap.launch_beat, ph, len, looping)?;
                    #[allow(clippy::cast_possible_truncation)]
                    (len > 0.0).then(|| (phase / len) as f32)
                });
                smooth.unwrap_or(snap.progress)
            })
            .filter(|p| p.is_finite())
            .map(|p| p.clamp(0.0, 1.0));
        LauncherRowLive { playback, queued, progress }
    }

    /// 面 `pane` の表示順の行。`song.tracks` 順に「トラック行 → 展開中のオートメーションレーン行」、
    /// マスターのレーン (`song_lanes`) は帯なら先頭・Mixer なら末尾 ([`LauncherPane`])。畳んだグループの
    /// 子孫と、畳んだレーン帯 / 隠したレーンは含まない (レーンの判定は [`Self::shown_launcher_lanes`] の 1 本)。
    /// Mixer の列の並び (`view::mixer_columns`)、矢印キーの移動、Shift+click / Shift+矢印の長方形
    /// (`launcher_range`) はこれで組む。
    ///
    /// **画面に出ている行だけ**なので、使ってよいのは「見えているものを対象にする操作」だけ。曲全体に効く操作
    /// (コピーの相対座標を含む) は [`Self::all_launcher_rows`]。
    ///
    /// マスターの **トラック行自体は含まない** — マスターはクリップを持たない
    /// (`Song` に `master_launcher` が無い) ので、セルを置ける行にならない。
    ///
    /// [`LauncherPane`]: crate::event_launcher::LauncherPane
    #[must_use]
    pub fn launcher_rows_in(&self, pane: crate::event_launcher::LauncherPane) -> Vec<LauncherRow> {
        use crate::event_launcher::LauncherPane;
        // Mixer は毎フレーム並べるので、トラックごとに id で引き直さない (祖先は id → 親の表、レーンは手元のトラック)。
        let song = self.cur.song_doc.song();
        let parent: std::collections::HashMap<u32, Option<u32>> =
            song.tracks.iter().map(|t| (t.id, t.parent_group_id)).collect();
        let master = || self.shown_launcher_lanes(MASTER_TRACK_ID, &song.song_lanes).map(LauncherRow::Lane);
        let mut rows: Vec<LauncherRow> = Vec::new();
        if pane == LauncherPane::Band {
            rows.extend(master());
        }
        for track in &song.tracks {
            if self.under_collapsed_group(track.parent_group_id, |id| parent.get(&id).copied().flatten()) {
                continue;
            }
            rows.push(LauncherRow::Track(track.id));
            rows.extend(self.shown_launcher_lanes(track.id, &track.automation_lanes).map(LauncherRow::Lane));
        }
        if pane == LauncherPane::Mixer {
            rows.extend(master());
        }
        rows
    }

    /// トラックのオートメーションレーンをアレンジで開いているか (`track_id == MASTER_TRACK_ID` はマスター行)。
    #[must_use]
    pub fn automation_lanes_expanded(&self, track_id: u32) -> bool {
        if track_id == MASTER_TRACK_ID {
            self.cur.view.look.master_row_automation_expanded
        } else {
            self.cur.view.look.expanded_automation_tracks.contains(&track_id)
        }
    }

    /// トラック `track_id` のレーン `lanes` (マスターなら `Song::song_lanes`) のうち、アレンジでいま **行として開いている**
    /// オートメーションレーンで、ランチャーのセルを持てるもの。レーンを畳んだトラック / 隠したレーン /
    /// テンポ・拍子のレーン (`AutomationTarget::accepts_launcher_cells`) は出さない。畳んだグループの配下かは
    /// 見ない (トラックを並べる側が除く)。
    ///
    /// ランチャーの行 ([`Self::launcher_rows_in`] = 帯のキーボードの焦点 / Mixer の格子のレーンの列) が共有する
    /// 1 本。アレンジの行は同じ 2 つの状態 ([`Self::automation_lanes_expanded`] と `hidden_automation_lanes`) から
    /// `view_build` が組む。
    pub fn shown_launcher_lanes<'a>(
        &'a self,
        track_id: u32,
        lanes: &'a [common::model::AutomationLane],
    ) -> impl Iterator<Item = common::model::AutomationLaneKey> + 'a {
        let lanes = if self.automation_lanes_expanded(track_id) { lanes } else { &[] };
        lanes
            .iter()
            .filter(|l| l.target.accepts_launcher_cells())
            .map(move |l| common::model::AutomationLaneKey { track: track_id, lane: l.id })
            .filter(|k| !self.cur.view.look.hidden_automation_lanes.contains(k))
    }

    /// 列 id の表示順リスト。
    #[must_use]
    pub fn scene_ids(&self) -> Vec<u32> {
        self.cur.song_doc.song().scenes.iter().map(|s| s.id).collect()
    }

    /// シーン見出しの click による列選択 (無修飾 = 置換 / Ctrl = トグル / Shift = 範囲)。
    ///
    /// **セルの選択は落とす。** 列とセルはインスペクタの同じ面 (ローンチ) を使うので、
    /// 両方が非空だと「セルの設定」と「列の設定」が同時に出て、どちらを触っているのか
    /// 分からなくなる (`SelectionState::selected_scene_ids` の doc)。
    ///
    /// 範囲は表示順の連続区間 (トラック / セクションと同じ 1 次元の面)。
    pub fn select_scene(&mut self, scene_id: u32, modifier: SelectModifier) {
        let order = self.scene_ids();
        if !order.contains(&scene_id) {
            return;
        }
        let anchor = self.cur.selection.scene_anchor;
        let next = modifier.resolve(&self.cur.selection.selected_scene_ids, scene_id, || {
            let a = anchor?;
            crate::widgets::select_modifier::range_ordered(&order, a, scene_id)
        });
        self.cur.selection.selected_scene_ids = next;
        if modifier.updates_anchor() {
            self.cur.selection.scene_anchor = Some(scene_id);
        }
        if self.cur.selection.selected_scene_ids.is_empty() {
            // 空になったら、自分が立てたタグだけ降ろす (`select_track` と同じ作法)。
            // 残すと `edit_surface` が「タグはあるが面は空」で `None` を返し続け、
            // Delete が無反応になる。
            if self.cur.selection.last_edit_select == Some(crate::app::EditSurface::Scenes) {
                self.cur.selection.last_edit_select = None;
            }
            return;
        }
        // **直近確定面を列へ移す** ([[feedback_selection_action_last_wins]])。
        // これを書かないと、列を選んでも `last_edit_select` が前の面 (アレンジの
        // 範囲など) を指したままになり、続く Delete がそちらを消す。
        self.cur.selection.last_edit_select = Some(crate::app::EditSurface::Scenes);
        // 列を選んだらセル側は空にする (上記の排他)。
        self.drop_cell_selection();
    }

    /// 行 `row` の列 `scene_id` にあるセル。
    #[must_use]
    pub fn cell_in_row_at_scene(&self, row: LauncherRow, scene_id: u32) -> Option<LauncherCellKey> {
        let song = self.cur.song_doc.song();
        let clip_id = match row {
            LauncherRow::Track(id) => song.track_by_id(id)?.session_clip(scene_id)?.clip.id,
            LauncherRow::Lane(k) => {
                song.automation_lane_by_key(k.track, k.lane)?.session_clip(scene_id)?.clip.id
            }
        };
        Some(crate::handler::launcher_cells::cell_key_in_row(row, clip_id))
    }

    // ------------------------------------------------------------------
    // キーボードのフォーカス移動
    // ------------------------------------------------------------------

    /// 矢印キー = **選択そのもの**を隣の位置へ移す (焦点と選択は 1 つ、[`Self::select_launcher_slot`])。
    /// `dx` / `dy` は画面の向き (右 / 下が正) で、(行, シーン) への読み替えは矢印を受ける面
    /// ([`Self::launcher_key_pane`]) の向き。`extend` (Shift) は Shift+click と同じ規則で範囲を広げる。
    /// 焦点が無ければ左上 (先頭行 × 先頭列) に着く (最初の 1 押しで左上を飛ばさない)。動かしたら、そのとき見えている
    /// 面が焦点を追ってスクロールする (`LauncherUiState::focus_reveal_pending`)。
    ///
    /// 列は **実シーン数 + 1** まで歩ける — 末尾の空きプレースホルダ列に
    /// セルを置ける (置いた瞬間に `Song::ensure_scene_at` で実体化する) ように
    /// するため。それより右 (帯の右の空き列 / Mixer の格子の空き行) を押して焦点を置いたときは、その位置から
    /// シーンの向きへは左 (上) にだけ歩け、行の向きに動いても列は保つ。行が 1 つも無ければ何もしない。
    pub fn move_launcher_focus(&mut self, dx: i32, dy: i32, extend: bool) {
        use crate::event_launcher::LauncherPane;
        let pane = self.launcher_key_pane();
        let rows = self.launcher_rows_in(pane);
        if rows.is_empty() {
            return;
        }
        let at = match self.launcher_focus() {
            Some(focus) => {
                let (d_row, d_scene) = pane.row_scene_delta(dx, dy);
                // 末尾プレースホルダの index (それより右に置いた焦点はそこを上限にする)。
                let max_scene = self.cur.song_doc.song().scenes.len().max(focus.scene_index);
                // 行が畳まれていて表示リストに無いときは、**列は保ったまま**先頭行へ寄せる
                // (列まで 0 に戻すと、グループを畳んだ瞬間にフォーカスが左上へ飛ぶ)。
                let row_i = rows.iter().position(|r| *r == focus.row).unwrap_or(0);
                let next_row = (row_i as i64 + i64::from(d_row)).clamp(0, rows.len() as i64 - 1) as usize;
                let next_scene = (focus.scene_index as i64 + i64::from(d_scene)).clamp(0, max_scene as i64) as usize;
                LauncherFocus { row: rows[next_row], scene_index: next_scene }
            }
            None => LauncherFocus { row: rows[0], scene_index: 0 },
        };
        let modifier = if extend { SelectModifier::RangeFromAnchor } else { SelectModifier::Single };
        self.select_launcher_slot(at, modifier, pane);
        for pane in [LauncherPane::Band, LauncherPane::Mixer] {
            // 見えていない面は追わない (後で開いた瞬間に、利用者のスクロールを焦点へ飛ばさない)。
            self.cur.launcher.focus_reveal_pending[pane as usize] = self.launcher_pane_shown(pane);
        }
    }

    /// 焦点の位置 (矢印の起点 / `Enter` が撃つ所 / 選択と同じ枠を描く所)。焦点と選択は 1 つなので、**クリップのあるセルの
    /// 上の焦点は、そのセルが選択に入っている間だけ**有効 — Ctrl+click で外した / 列を消して位置がずれた後に、選んで
    /// いないセルを見えない焦点のまま `Enter` で撃たない。無効なら最後に選んだセルの位置 (無ければ `None`)。
    /// 空セル (と、まとめセルを持つグループの行) の上の焦点は、選択集合が空でも有効。ただし最後に選んだ面がランチャーの
    /// 間だけ (ほかの面を選んだ後は枠も出ていない)。
    #[must_use]
    pub fn launcher_focus(&self) -> Option<LauncherFocus> {
        let selected = &self.cur.selection.selected_launcher_cells;
        match self.cur.launcher.focus {
            Some(f)
                if self.launcher_cell_at(f).map_or_else(
                    || self.cur.selection.last_edit_select == Some(crate::app::EditSurface::LauncherCells),
                    |c| selected.contains(&c),
                ) =>
            {
                Some(f)
            }
            _ => selected.last().and_then(|&c| self.launcher_slot_of(c)),
        }
    }

    /// 位置 `at` に**見えている**セル (空セル / 実体の無いプレースホルダ列より右なら `None`)。純粋なグループの行は
    /// まとめセルを出すので、グループになる前に置いたセルが残っていても `None`。
    #[must_use]
    pub fn launcher_cell_at(&self, at: LauncherFocus) -> Option<LauncherCellKey> {
        let scene = self.cur.song_doc.song().scenes.get(at.scene_index)?;
        self.shown_cell_in_row(at.row, scene.id)
    }

    /// 行 `row` のシーン `scene_id` に**見えている**セル ([`Self::launcher_cell_at`] の、列を id で引く形)。
    #[must_use]
    pub fn shown_cell_in_row(&self, row: LauncherRow, scene_id: u32) -> Option<LauncherCellKey> {
        let pure_group = matches!(row, LauncherRow::Track(id) if self.cur.song_doc.song().track_is_pure_group(id));
        if pure_group { None } else { self.cell_in_row_at_scene(row, scene_id) }
    }

    /// セル `cell` の位置 (列の引けない孤児セルなら `None`)。
    #[must_use]
    pub fn launcher_slot_of(&self, cell: LauncherCellKey) -> Option<LauncherFocus> {
        let scene_index = self.scene_of_cell(cell).and_then(|id| self.cur.song_doc.song().scene_index(id))?;
        Some(LauncherFocus { row: cell.row(), scene_index })
    }

    /// ポインタのあるランチャーの面を、焦点を最後に置いた面にする (ポインタの下のセルを相手にするキーの直後に、矢印の
    /// 向きと F2 の入力欄をその面に合わせる)。
    pub(crate) fn focus_hovered_launcher_pane(&mut self) {
        if let Some((pane, _)) = self.cur.launcher.hovered() {
            self.cur.launcher.focus_pane = pane;
        }
    }

    /// 矢印キーを受ける面: 焦点を最後に置いた面 (焦点が無ければポインタのある面) が見えていればその面、見えていなければもう片方の見えている面
    /// (Mixer の格子を閉じたら、見えている帯の向きで動く)。どちらも見えていなければ置いた面のまま
    /// (そのときは矢印がランチャーに来ない — `launcher_keys::launcher_is_target`)。
    #[must_use]
    pub fn launcher_key_pane(&self) -> crate::event_launcher::LauncherPane {
        let launcher = &self.cur.launcher;
        let hovered = launcher.hovered().filter(|_| self.launcher_focus().is_none());
        let placed = hovered.map_or(launcher.focus_pane, |(pane, _)| pane);
        if !self.launcher_pane_shown(placed) && self.launcher_pane_shown(placed.other()) {
            placed.other()
        } else {
            placed
        }
    }

    /// キーボードの焦点を **選択と同じ枠で描く**位置 (両面が描く)。ランチャーのセル面が直近に確定した面
    /// (`last_edit_select`) のときだけ — 別の面 (アレンジの範囲 / ノート …) を選んだ後まで残すと、選択が 2 か所に
    /// 見える。描くのは空セル (と、まとめセルを持つグループの行) の上だけで、クリップのあるセルは選択集合の枠が受け持つ。
    #[must_use]
    pub fn launcher_focus_ring(&self) -> Option<LauncherFocus> {
        (self.cur.selection.last_edit_select == Some(crate::app::EditSurface::LauncherCells))
            .then(|| self.launcher_focus())
            .flatten()
    }

    /// `Enter`: フォーカス中のセルを撃つ。空セルならその行を止める (= 空セルは停止。実体の無いプレースホルダ列とその右も
    /// 同じ空セル — 帯の ■ と同じく、止めるのに要るのは行だけ)。グループの行は、まとめセルの記号を押したのと同じ。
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
        match (self.launcher_cell_at(focus), focus.row) {
            (Some(cell), _) => self.launch_cell(cell, true, false),
            (None, LauncherRow::Track(group)) if song.track_is_pure_group(group) => {
                // 実体の無い列 (0) には子のセルも無いので、止める。
                let scene_id = song.scenes.get(focus.scene_index).map_or(0, |s| s.id);
                self.launch_group(group, scene_id, true, false);
            }
            (None, row) => self.stop_launcher_row(row, false),
        }
    }

    // ------------------------------------------------------------------
    // 列 (シーン) の CRUD
    // ------------------------------------------------------------------

    /// 末尾に列を 1 つ足す。
    pub fn add_scene(&mut self) {
        self.edit_song(|song| song.push_scene());
    }

    /// 列を削除する。**その列のセルも一緒に消える** (`normalize_session` が
    /// 孤児セルを捨てる規則と同じことを、削除の場で明示的に行う)。
    /// 削除で鳴らすものが無くなった行は [`RowPlayback::LauncherStopped`] へ落ちる
    /// (アレンジへは戻さない — 戻すとアレンジのクリップが黙って鳴り出す)。
    pub fn delete_scenes(&mut self, ids: &[u32]) {
        if ids.is_empty() {
            return;
        }
        let ids = ids.to_vec();
        self.edit_song_checked(|song| {
            let before = song.scenes.len();
            song.scenes.retain(|s| !ids.contains(&s.id));
            if song.scenes.len() == before {
                return false;
            }
            // 消えた列を狙う MIDI 割り当ても落とす。残すと「パッドを押したら
            // 無関係な行が止まる」 (空セル = 停止の規則に落ちる) 動きになる。
            song.midi_bindings.retain(|b| !binding_targets_scene(b.target, &ids));
            // セルの掃除と主導権の落とし込み、dangling な Jump の始末は
            // モデル側の正規化が SSoT。
            song.normalize_session();
            true
        });
        self.prune_launcher_selection();
    }

    /// 表示順 `index` の位置に列を実体化する。プレースホルダ列を右クリックして
    /// 「シーンを追加」したときの口 (押した列にそのまま生える)。
    pub fn add_scene_at(&mut self, index: usize) {
        self.edit_song_checked(|song| {
            let before = song.scenes.len();
            song.ensure_scene_at(index);
            song.scenes.len() != before
        });
    }

    /// 列を表示順で `to_index` へ動かす (見出しのドラッグ)。
    pub fn move_scene(&mut self, scene_id: u32, to_index: usize) {
        self.edit_song_checked(|song| {
            let Some(from) = song.scene_index(scene_id) else {
                return false;
            };
            let to = to_index.min(song.scenes.len().saturating_sub(1));
            if from == to {
                return false;
            }
            let s = song.scenes.remove(from);
            song.scenes.insert(to, s);
            true
        });
    }

    /// 列の色。
    pub fn set_scene_color(&mut self, scene_id: u32, color: [f32; 3]) {
        self.edit_song_checked(|song| {
            let Some(i) = song.scene_index(scene_id) else {
                return false;
            };
            let next = Some(color);
            if song.scenes[i].color == next {
                return false;
            }
            song.scenes[i].color = next;
            true
        });
    }

    /// 列 (シーン) のフォローアクション編集。セル側 ([`Self::set_launch_settings`]) と
    /// 同じ [`LaunchEdit`](crate::event_launcher::LaunchEdit) を使う
    /// (シーンは `follow` しか持たないので、それ以外の variant は無視される)。
    pub fn set_scene_follow(&mut self, scene_ids: &[u32], edit: crate::event_launcher::LaunchEdit) {
        if scene_ids.is_empty() {
            return;
        }
        let ids = scene_ids.to_vec();
        self.edit_song_checked(|song| {
            let mut changed = false;
            for scene in song.scenes.iter_mut().filter(|s| ids.contains(&s.id)) {
                let before = scene.follow.clone();
                edit.apply_follow(&mut scene.follow);
                changed |= scene.follow != before;
            }
            changed
        });
    }

    /// Capture: **いま鳴っているセル**を新しい列として取り込む。
    ///
    /// 末尾に列を 1 つ作り、`RowPlayback::Launcher` の行のセルを **リンク複製**
    /// (同じ `content_id` を共有) してその列に置く。 再生は止めない / 主導権も
    /// 動かさない — 「今の音をシーンとして保存する」だけの操作なので、
    /// 押した瞬間に音が変わらないことを優先する。
    ///
    /// 取り込む中身は [`Self::running_playback`] (= engine の観測値) で決める。
    /// `Song` 側 (= ユーザーが最後に撃った起点) を読むと、フォローアクションで
    /// 別のセルへ移った後の Capture が **鳴っていないセル**を取り込む
    /// (§1.4: 遷移先は `Song` に書かれない)。engine が publish していない行は
    /// `running_playback` が `Song` へ倒すので、停止中の挙動は変わらない。
    pub fn capture_scene(&mut self) {
        let sources: Vec<LauncherCellKey> = self
            .all_launcher_rows()
            .into_iter()
            .filter_map(|row| {
                let clip_id = self.running_playback(row).playing_clip_id()?;
                Some(crate::handler::launcher_cells::cell_key_in_row(row, clip_id))
            })
            .collect();
        if sources.is_empty() {
            self.ui_ephemeral.status_message =
                "取り込むセルがありません (鳴っているセルがない)".into();
            return;
        }
        self.edit_song(|song| {
            let scene_id = song.push_scene();
            for cell in &sources {
                clone_cell_into_scene(song, *cell, scene_id);
            }
        });
    }
}

/// 曲の **全行** (トラック行 + セルを置けるオートメーションレーン行) を
/// アレンジと同じ順で返す ([`AppData::all_launcher_rows`] の Song 版。
/// `edit_song` の中から引くときはこちら)。
pub(crate) fn all_rows_of(song: &common::model::Song) -> Vec<LauncherRow> {
    let mut rows = Vec::new();
    for lane in song.song_lanes.iter().filter(|l| l.target.accepts_launcher_cells()) {
        rows.push(LauncherRow::Lane(common::model::AutomationLaneKey {
            track: MASTER_TRACK_ID,
            lane: lane.id,
        }));
    }
    for track in &song.tracks {
        rows.push(LauncherRow::Track(track.id));
        for lane in track.automation_lanes.iter().filter(|l| l.target.accepts_launcher_cells()) {
            rows.push(LauncherRow::Lane(common::model::AutomationLaneKey {
                track: track.id,
                lane: lane.id,
            }));
        }
    }
    rows
}

/// セルのループ長 (拍) と、ループするか。セルが無ければ `None`。
#[must_use]
pub(crate) fn cell_loop_of(song: &common::model::Song, cell: LauncherCellKey) -> Option<(f64, bool)> {
    match cell {
        LauncherCellKey::Track(k) => song
            .track_by_id(k.track_id)
            .and_then(|t| t.session_clip_by_id(k.clip_id))
            .map(|c| (c.clip.length_beats, c.launch.looping)),
        LauncherCellKey::Lane(k) => song
            .automation_lane_by_key(k.track, k.lane)
            .and_then(|l| l.session_clips.iter().find(|c| c.clip.id == k.clip))
            .map(|c| (c.clip.length_beats, c.launch.looping)),
    }
}

/// 列 `scene_id` に置かれているセルを全行ぶん集める (行の表示順)。
pub(crate) fn cells_in_scene(song: &common::model::Song, scene_id: u32) -> Vec<LauncherCellKey> {
    all_rows_of(song)
        .into_iter()
        .filter_map(|row| {
            let clip_id = match row {
                LauncherRow::Track(id) => song.track_by_id(id)?.session_clip(scene_id)?.clip.id,
                LauncherRow::Lane(k) => {
                    song.automation_lane_by_key(k.track, k.lane)?.session_clip(scene_id)?.clip.id
                }
            };
            Some(crate::handler::launcher_cells::cell_key_in_row(row, clip_id))
        })
        .collect()
}

/// 列 `src_id` の複製を表示順 `insert_at` に挿し、新しい列の id を返す
/// (名前 / 色 / フォローアクション + 全行のセル。`unique` なら content も採り直す)。
/// 元の列が消えていれば `None` で何もしない。
fn clone_scene_at(
    song: &mut common::model::Song,
    src_id: u32,
    insert_at: usize,
    unique: bool,
) -> Option<u32> {
    let src = song.scenes.iter().find(|s| s.id == src_id).cloned()?;
    let cells = cells_in_scene(song, src_id);
    let new_id = song.alloc_scene_id();
    song.scenes.insert(insert_at, common::model::Scene { id: new_id, ..src });
    for cell in cells {
        let Some(clip_id) = clone_cell_into_scene(song, cell, new_id) else {
            continue;
        };
        if unique {
            crate::handler::launcher_cells::make_cell_content_unique(song, cell.row(), clip_id);
        }
    }
    Some(new_id)
}

impl AppData {
    /// r.md #108: 列を丸ごと複製する。複製は **選んだ列の直後** に表示順のまま並び、
    /// 名前 / 色 / フォローアクションと全行のセルを写す。`unique` ならセルの content も
    /// 採り直す ([`Self::duplicate_launcher_cells`] と同じ規約)。複製後は新しい列が
    /// 選択になる (連打で後方に連なる = クリップの `D` と同じ手触り)。
    pub fn duplicate_scenes(&mut self, scene_ids: &[u32], unique: bool) {
        let mut made: Vec<u32> = Vec::new();
        self.edit_song_checked(|song| {
            // 表示順に並べ直す (選択集合はクリック順なので、そのまま挿すと列の
            // 順序が入れ替わる)。消えた列は落とす。
            let mut sources: Vec<(usize, u32)> = scene_ids
                .iter()
                .filter_map(|id| song.scene_index(*id).map(|i| (i, *id)))
                .collect();
            sources.sort_unstable();
            sources.dedup();
            let Some(&(last_index, _)) = sources.last() else {
                return false;
            };
            let mut insert_at = last_index + 1;
            for (_, src_id) in sources {
                if let Some(new_id) = clone_scene_at(song, src_id, insert_at, unique) {
                    insert_at += 1;
                    made.push(new_id);
                }
            }
            !made.is_empty()
        });
        if made.is_empty() {
            return;
        }
        // 列選択へ倒す手順は `select_scene` と同じ (セル面とは排他、anchor も貼り替え)。
        self.drop_cell_selection();
        self.cur.selection.scene_anchor = made.first().copied();
        self.cur.selection.selected_scene_ids = made;
        self.cur.selection.last_edit_select = Some(crate::app::EditSurface::Scenes);
    }
}

/// セル 1 つを同じ行の別の列へ **リンク複製** する (`content_id` 共有)。
/// [`AppData::capture_scene`] と `launcher_cells` の複製が共有する 1 本。
pub(crate) fn clone_cell_into_scene(
    song: &mut common::model::Song,
    cell: LauncherCellKey,
    scene_id: u32,
) -> Option<u32> {
    match cell {
        LauncherCellKey::Track(k) => {
            let track = song.track_by_id_mut(k.track_id)?;
            let src = track.session_clip_by_id(k.clip_id)?.clone();
            let id = track.alloc_clip_id();
            track.put_session_clip(common::model::SessionClip {
                scene_id,
                clip: common::model::Clip { id, start_beat: 0.0, ..src.clip },
                launch: src.launch,
            });
            Some(id)
        }
        LauncherCellKey::Lane(k) => {
            let lane = song.automation_lane_by_key_mut(k.track, k.lane)?;
            let src = lane.session_clips.iter().find(|c| c.clip.id == k.clip)?.clone();
            let id = lane.alloc_clip_id();
            lane.put_session_clip(common::model::SessionAutomationClip {
                scene_id,
                clip: common::model::AutomationClip { id, start_beat: 0.0, ..src.clip },
                launch: src.launch,
            });
            Some(id)
        }
    }
}

/// この MIDI 割り当ては消える列を狙っているか (`delete_scenes` の掃除条件)。
fn binding_targets_scene(target: common::model::BindingTarget, dead: &[u32]) -> bool {
    use common::model::BindingTarget as T;
    match target {
        T::LaunchCell { scene_id, .. } | T::LaunchScene { scene_id } => dead.contains(&scene_id),
        _ => false,
    }
}
