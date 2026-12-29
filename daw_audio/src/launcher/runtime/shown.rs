//! 行の走行状態を表示へ出す形。live はブロックごとの写し ([`LauncherBlock`]) を telemetry へ publish し、画面ごとの
//! 書き出しは [`LauncherRuntime::shown_rows`] を記録する。

use common::audio_bridge as ab;

use super::*;

/// 表示に出す 1 行の状態。
#[derive(Debug, Clone, Copy)]
struct ShownRow {
    key: RowKey,
    phase: RowPhase,
    queued: Option<(QueueTarget, f64)>,
    /// セルへ録っている行の、録り始めた拍。
    recording_since: f64,
}

impl ShownRow {
    fn of(r: &RowRuntime, takes: &CellTakes) -> Self {
        let recording_since = match r.phase {
            RowPhase::Recording { clip_id } => takes.start_beat(r.key, clip_id).unwrap_or_default(),
            _ => 0.0,
        };
        Self { key: r.key, phase: r.phase, queued: r.queued.map(|q| (q.target, q.at_beat)), recording_since }
    }

    fn snapshot(&self, beat: f64) -> ab::LauncherRowSnapshot {
        let (state, playing_clip_id, progress, launch_beat) = match self.phase {
            RowPhase::Arranger => (ab::LAUNCHER_STATE_ARRANGER, 0, 0.0, 0.0),
            RowPhase::Silent => (ab::LAUNCHER_STATE_STOPPED, 0, 0.0, 0.0),
            RowPhase::Recording { clip_id } => (ab::LAUNCHER_STATE_RECORDING, clip_id, 0.0, self.recording_since),
            RowPhase::Cell { clip_id, loop_len, cell_start_beat, launch_beat, .. } => {
                let p = match self.phase.effective_beat(beat) {
                    Some(b) if loop_len > 0.0 => {
                        #[allow(clippy::cast_possible_truncation)]
                        let v = ((b - cell_start_beat) / loop_len) as f32;
                        v.clamp(0.0, 1.0)
                    }
                    _ => 0.0,
                };
                // r.md #87: `launch_beat` も出す。進捗は 30Hz でしか届かないので、
                // 映像側はこれを起点に自分のフレーム時刻から位相を解き直す
                // (= 音と同じ式・同じ滑らかさ。計画書 §3.6)。
                (ab::LAUNCHER_STATE_PLAYING, clip_id, p, launch_beat)
            }
        };
        let queued_clip_id = match self.queued.map(|q| q.0) {
            Some(QueueTarget::Cell(id) | QueueTarget::Record(id) | QueueTarget::FinishRecord(id)) => id,
            Some(QueueTarget::Stop) => ab::LAUNCHER_QUEUED_STOP,
            Some(QueueTarget::Arranger) => ab::LAUNCHER_QUEUED_ARRANGER,
            None => 0,
        };
        // **発火拍もそのまま渡す。** GUI のカウントダウンはこれを引くだけで、量子化境界を GUI 側で解き直さない
        // (シーンのフォローアクション由来の予約はグローバル量子化を迂回するので、解き直すと必ず食い違う)。
        let queued_at_beat = self.queued.map_or(0.0, |q| q.1);
        ab::LauncherRowSnapshot { state, playing_clip_id, queued_clip_id, queued_at_beat, progress, launch_beat }
    }
}

/// 1 ブロックぶんの写し。ブロックを重ねて流すと走行状態は先のブロックまで進んでいるので、手が読む供給元も表示も、
/// ブロックごとの写しから出す。
#[derive(Debug, Default)]
pub struct LauncherBlock {
    pub rows: RowSourceTable,
    shown: Vec<ShownRow>,
}

impl LauncherBlock {
    #[must_use]
    pub fn with_capacity(rows: usize, groups: usize) -> Self {
        Self { rows: RowSourceTable::with_capacity(rows, groups), shown: Vec::with_capacity(rows) }
    }

    /// 走行状態を publish する (表示専用、`Song` には入れない)。
    ///
    /// `beat` は **同時に publish する再生位置と同じ瞬間の song 拍**を渡すこと。GUI は publish 値 (`launch_beat`) と
    /// 再生位置を組にして位相を解くので、2 つが別の時間軸を指した 1 フレームは `cell_phase` が `None` を返し、
    /// **ランチャー行の映像 / 画像 / 字幕とピアノロールの再生線がまるごと消える**。
    pub fn publish(&self, bridge: &ab::TelemetryPlane, beat: f64) {
        for (slot, row) in self.shown.iter().enumerate() {
            bridge.set_launcher_row(slot, row.key.packed(), &row.snapshot(beat));
        }
        bridge.clear_launcher_rows_from(self.shown.len());
    }
}

impl LauncherRuntime {
    /// 今の行の状態を `block` へ写す ([`LauncherBlock::publish`] が表示へ出す)。ブロックの末尾の transport へ進めた
    /// (ループの折返しも済ませた) 後に呼ぶ。RT 安全: 容量内の写しだけ。
    pub fn snapshot_shown(&self, block: &mut LauncherBlock) {
        block.shown.clear();
        let room = block.shown.capacity();
        block.shown.extend(self.rows.iter().take(room).map(|r| ShownRow::of(r, &self.takes)));
    }

    /// 拍 `beat` での今の行の状態を、[`LauncherBlock::publish`] と同じ値で。
    pub fn shown_rows(&self, beat: f64) -> impl Iterator<Item = (u64, ab::LauncherRowSnapshot)> + '_ {
        self.rows.iter().map(|r| ShownRow::of(r, &self.takes)).map(move |row| (row.key.packed(), row.snapshot(beat)))
    }
}
