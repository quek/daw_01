//! r.md #87 クリップランチャー — **行ごとの実効拍とイベント源**の解決
//! (`docs/plan_rmd_87_clip_launcher.md` §2.1 / §3.6)。
//!
//! ランチャーは「もう 1 本のタイムライン」ではなく **行ごとに時間軸の供給元を
//! 切り替える機構**なので、「今この瞬間に何を映すか」を解く側は
//! *song の playhead + `track.clips`* を直に見てはいけない。行の主導権
//! ([`RowPlayback`]) を見て
//!
//! ```text
//! Arranger        : 拍 = song の playhead     / 源 = track.clips (lane.clips)
//! Launcher(cell)  : 拍 = セル内の位相         / 源 = その 1 セル
//! LauncherStopped : 何も映さない (オートメーションはレーン既定値)
//! ```
//!
//! を解く。この 1 本を [`RowTimeline::track_scan`] / [`RowTimeline::lane_scan`] /
//! [`RowTimeline::lane_value`] として出し、**映像 (`video_playback`) / 画像
//! (`image_compose`) / 字幕 (`text_compose`) / グループ変換 (`group_compose`) /
//! 映像効果 (`video_fx`) / 動画書き出し (`render_video`) が全部ここを通る**。
//! 各所へ写すと「音は次のループに入ったのに絵が前のループのまま」で出る。
//!
//! # 実効拍の式 (計画書 §2.1 と厳密に一致させること)
//!
//! ```text
//! effective_beat = launch_beat + ((playhead_beats - launch_beat) mod loop_len)
//! ```
//!
//! ここで返す [`RowScan::clip_beat`] は **`effective_beat - launch_beat`** =
//! セル内の位相。式が引き算 1 つぶんズレて見えるのは座標系の違いだけで、指す
//! 瞬間は同一 — daw_audio 側はセルを「`launch_beat` に置かれたクリップ」として
//! 描くのに対し、`SessionClip.clip.start_beat` は **常に 0** (セルは撃った瞬間が
//! 原点で song-absolute な配置を持たない、`common::model::session` の契約) なので、
//! GUI 側はセルのタイムライン (原点 0) で走査する。テンポ写像 (拍 → 秒) だけは
//! song-absolute が要るので [`RowScan::song_beat`] を使う。
//!
//! [`RowScan::clip_beat`] は正確には `セルの start_beat + 位相` で、契約どおり
//! `start_beat == 0` なら位相そのもの ([`RowTimeline::cell_scan`] の doc)。
//!
//! # 起点 (`launch_beat`) をどこから取るか
//!
//! 走行中のセル位置は `Song` に入らない (計画書 §1.4 — 保存すると「何秒鳴らして
//! から書き出したか」で出力が変わり、Q9 の再現性が壊れる)。だから起点は
//! **走行状態 ([`RunningRow`]) が持ち**、それを [`RowTimeline::with_running`] へ
//! 差す。走行状態に載っていない行だけが `Song` 起点の決定的解決へ倒れる:
//!
//! - プレビュー ([`RowTimeline::preview`]) … 走行状態 = 実行中の engine が
//!   shmem へ publish した表 (`AppData::launcher_running_rows`)。倒れ先の起点は
//!   曲頭 (拍 0)。
//! - 動画書き出し (`render_video`) … 走行状態 = 音声書き出しが焼いた sidecar
//!   ([`common::launcher_sidecar::LauncherSidecar`])。倒れ先の起点は書き出し
//!   範囲の先頭 (計画書 Q9 / §2.5「範囲の先頭で今の `Track.launcher` を一斉に
//!   撃った」)。
//!
//! **走行状態を差さない書き出し経路を新設しないこと** — フォローアクションの
//! 遷移を決めているのは `daw_audio::launcher::LauncherRuntime` だけなので、
//! 起点だけで解くと「音は Scene2 へ移ったのに絵は Scene1 を延々ループ」になる。

use std::collections::HashMap;

use common::model::{
    AutomationClip, AutomationLane, AutomationTarget, Clip, EventFade, LAUNCH_EPSILON_BEATS, LOOP_EDGE_BEATS, RowPlayback,
    SessionAutomationClip, SessionClip, Song, Track,
};
use common::tempo_map::TempoMap;

/// 半開区間の終わりへ「着く直前」とみなす幅 (拍)。
const JUST_BEFORE_BEATS: f64 = 1e-9;

/// 行の identity。行 = arrangement の 1 行と 1:1 で、トラック行と展開した
/// オートメーションレーン行の両方がある (計画書 Q4)。
///
/// マスター行のレーン (`Song.song_lanes`) は
/// `track = common::model::MASTER_TRACK_ID`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct RowId {
    pub track: u32,
    /// `None` = トラック行 / `Some(lane_id)` = オートメーションレーン行。
    pub lane: Option<u32>,
}

impl RowId {
    #[must_use]
    pub fn track(track: u32) -> Self {
        Self { track, lane: None }
    }

    #[must_use]
    pub fn lane(track: u32, lane: u32) -> Self {
        Self { track, lane: Some(lane) }
    }
}

/// 束 B が publish する **走行状態**の 1 行分 (計画書 §1.4 — `Song` には入らない
/// 表示専用データ)。
///
/// まだ配線が無いので既定は空スライス。差すときは
/// [`RowTimeline::with_running`] へ渡す (それ以外の呼び側は 1 行も変わらない)。
///
/// **表に載っていない行は `Song` 側 (`Track.launcher` / `AutomationLane.launcher`) へ
/// フォールバックする**ので、差分 publish でも全行 publish でも同じ結果になる。
/// `state` が [`RowPlayback`] そのものなのはそのため — 「アレンジへ返した行」を
/// 表に載せても正しく解ける (`Option<clip_id>` だと `None` が停止と区別できない)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RunningRow {
    pub row: RowId,
    /// いまの主導権。走行中のフォローアクション遷移はここに出る。
    pub state: RowPlayback,
    /// [`RowPlayback::Launcher`] のとき、そのセルを撃った song-absolute 拍。
    /// 他の状態では無視される。
    pub launch_beat: f64,
}

impl From<common::launcher_sidecar::LauncherRowState> for RunningRow {
    /// 動画書き出しの入口 — 音声書き出しが焼いた sidecar の 1 行を走行状態へ直す
    /// (r.md #87 §3.6)。`lane_id == 0` がトラック行という規約は
    /// `common::launcher_sidecar::LauncherRowState` / `daw_audio::launcher::RowKey` と
    /// 共通で、その対応表はここ 1 本だけが持つ。
    fn from(s: common::launcher_sidecar::LauncherRowState) -> Self {
        Self {
            row: if s.lane_id == 0 {
                RowId::track(s.track_id)
            } else {
                RowId::lane(s.track_id, s.lane_id)
            },
            state: s.playback,
            launch_beat: s.launch_beat,
        }
    }
}

/// 1 行を解いた結果 = 「どのクリップ列を、どの拍で走査するか」。
///
/// アレンジ行では `clips = &track.clips` / `clip_beat = song の playhead` なので
/// **従来と 1 bit も変わらない**。ランチャー行では `clips` が 1 要素 (そのセル)、
/// `clip_beat` がセル内の位相になる。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowScan<'a, C> {
    /// 走査するクリップ列。ランチャー行では長さ 1。
    pub clips: &'a [C],
    /// クリップ / イベントの窓判定と content 座標への換算に使う拍。
    /// アレンジ行では song の playhead、ランチャー行では
    /// `セルの start_beat (契約上 0) + 位相`。
    pub clip_beat: f64,
    /// テンポ写像 (拍 → 秒) に使う song-absolute 拍。アレンジ行では
    /// `clip_beat` と同値、ランチャー行では `launch_beat + 位相`
    /// (= 計画書 §2.1 の `effective_beat`)。
    pub song_beat: f64,
    /// フェードとオートメーションの値と歌詞の塗りを、`clip_beat` より何拍先で読むか ([`RowTimeline::settling_at`]。ふだんは 0)。
    pub ahead_beats: f64,
}

impl<C> RowScan<'_, C> {
    /// `clips` の座標系の拍 0 が置かれる song-absolute 拍。アレンジ行では `0.0`、
    /// ランチャー行では `launch_beat - セルの start_beat` (契約上 `start_beat == 0`
    /// なので `launch_beat`)。イベントの絶対拍を出すときに使う
    /// (`song_origin() + clip.start_beat + event.event_start_in_clip_beats` が
    /// アレンジ行でもランチャー行でも正しい絶対拍になる)。
    #[must_use]
    #[inline]
    pub fn song_origin(&self) -> f64 {
        self.song_beat - self.clip_beat
    }
}

impl<C> RowScan<'_, C> {
    /// 終わりが `end` の区間の中で、値を読む拍 (`at` = いまの拍。同じ座標系)。
    pub(crate) fn settled(&self, at: f64, end: f64) -> f64 {
        (at + self.ahead_beats).min(end - JUST_BEFORE_BEATS).max(at)
    }

    /// `fade` の、区間の頭から `local` 拍の濃さ。
    #[must_use]
    pub fn fade_gain(&self, fade: &EventFade, local: f64) -> f32 {
        if self.ahead_beats > 0.0 { fade.gain_at(self.settled(local, fade.len_beats)) } else { fade.gain_at(local) }
    }
}

impl RowScan<'_, Clip> {
    /// クリップ `clip` の中身の拍 `from` (content-local) から、いま見ている拍までの実時間 (秒)。素材の時刻 (映像 /
    /// アニメ画像のコマ) はこれで進む。
    ///
    /// テンポの動く曲 (`tempo_map`) では曲の拍で積分し、一定なら `bpm` で割る。content-local の拍を曲の拍へ写すのは
    /// [`Clip::content_to_song_beat`] だけ (`clip.start_beat + from` と書くと、左端を切ったクリップで起点がずれる)。
    #[must_use]
    pub fn secs_since(&self, clip: &Clip, from: f64, tempo_map: Option<&TempoMap>, bpm: f64) -> f64 {
        match tempo_map {
            Some(m) => {
                m.beat_to_seconds(self.song_beat) - m.beat_to_seconds(self.song_origin() + clip.content_to_song_beat(from))
            }
            None => (clip.song_to_content_beat(self.clip_beat) - from) * 60.0 / bpm,
        }
    }
}

/// 行ごとの時間解決器。1 フレームに 1 つ作って、映像 / 画像 / 字幕 / 変換 /
/// 効果 / 書き出しの全部へ配る。確保なし (`Copy` な数値 + 借りたスライス)。
#[derive(Debug, Clone, Copy)]
pub struct RowTimeline<'a> {
    playhead_beat: f64,
    origin_beat: f64,
    running: &'a [RunningRow],
    /// いまレーンへ録っているパラメータの値 ([`Self::holding`])。
    held: Option<&'a HashMap<(u32, AutomationTarget), f64>>,
    ahead_beats: f64,
}

impl RowTimeline<'static> {
    /// 走行状態を差さない解決 — 「曲頭で `Track.launcher` を一斉に撃った」
    /// 決定的解決 (module doc「起点をどこから取るか」)。**engine が走っている
    /// 画面のプレビューは使わないこと** (`AppData::launcher_timeline` が
    /// 走行状態を差した形を作る)。用途は engine の観測値が無い場所
    /// — テストと、まだ再生していない曲の静止プレビュー。
    #[must_use]
    pub fn preview(playhead_beat: f64) -> Self {
        Self::with_running(0.0, playhead_beat, &[])
    }
}

impl<'a> RowTimeline<'a> {
    /// 束 B の走行状態を差した形。`running` に載っている行はその
    /// `launch_beat` / `clip_id` が `Song.launcher` と `origin_beat` に優先する
    /// (= フォローアクションで遷移した先まで絵が追う)。
    #[must_use]
    pub fn with_running(origin_beat: f64, playhead_beat: f64, running: &'a [RunningRow]) -> Self {
        Self { playhead_beat, origin_beat, running, held: None, ahead_beats: 0.0 }
    }

    /// `held` (持ち主と対象) は、レーンの線でなく、いま録っている値で出す ([`Self::param_value`])。
    #[must_use]
    pub fn holding(self, held: &'a HashMap<(u32, AutomationTarget), f64>) -> Self {
        Self { held: Some(held), ..self }
    }

    /// 何を映すか (クリップと素材のコマ) は再生位置のまま、フェード・オートメーションの値と歌詞の塗りだけを、拍 `end` へ着く直前まで進める。
    /// 書き出しの最後に止めて映す絵: 終わりの時刻を丸ごと描くと、そこで終わるクリップが消え、最後のコマをそのまま止めると、
    /// フェードアウトが消えきる手前で止まる。それぞれのクリップの終わりより先は読まない。
    #[must_use]
    pub fn settling_at(self, end: f64) -> Self {
        Self { ahead_beats: (end - JUST_BEFORE_BEATS - self.playhead_beat).max(0.0), ..self }
    }

    /// トラック行を解く。`None` = 何も映さない
    /// ([`RowPlayback::LauncherStopped`] / ワンショット終端 / セル消失)。
    #[must_use]
    pub fn track_scan<'t>(&self, track: &'t Track) -> Option<RowScan<'t, Clip>> {
        let row = RowId::track(track.id);
        match self.row_state(row, track.launcher) {
            RowState::Arranger => Some(self.arranger_scan(&track.clips)),
            RowState::Stopped => None,
            RowState::Cell { clip_id, launch_beat } => {
                let cell: &SessionClip =
                    track.session_clips.iter().find(|c| c.clip.id == clip_id)?;
                self.cell_scan(
                    std::slice::from_ref(&cell.clip),
                    (cell.clip.start_beat, cell.clip.length_beats),
                    cell.launch.looping,
                    launch_beat,
                )
            }
        }
    }

    /// オートメーションレーン行を解く。`None` = レーン既定値を出すべき状態
    /// (計画書 Q11: セルの無いシーンを撃つとレーン既定値へ戻る)。
    #[must_use]
    pub fn lane_scan<'t>(
        &self,
        track_id: u32,
        lane: &'t AutomationLane,
    ) -> Option<RowScan<'t, AutomationClip>> {
        let row = RowId::lane(track_id, lane.id);
        match self.row_state(row, lane.launcher) {
            RowState::Arranger => Some(self.arranger_scan(&lane.clips)),
            RowState::Stopped => None,
            RowState::Cell { clip_id, launch_beat } => {
                let cell: &SessionAutomationClip =
                    lane.session_clips.iter().find(|c| c.clip.id == clip_id)?;
                self.cell_scan(
                    std::slice::from_ref(&cell.clip),
                    (cell.clip.start_beat, cell.clip.length_beats),
                    cell.launch.looping,
                    launch_beat,
                )
            }
        }
    }

    /// レーン行の**主導権を織り込んだ**値。アレンジ行なら
    /// `common::automation::lane_value_at` と完全に同値で、ランチャー行なら
    /// 供給元がそのセル 1 つに切り替わる。判定規則の SSoT は
    /// `common::automation::lane_value_over` (アレンジもセルもそこを通る)。
    #[must_use]
    pub fn lane_value(&self, track_id: u32, lane: &AutomationLane, song: &Song) -> f64 {
        match self.lane_scan(track_id, lane) {
            Some(scan) => {
                let clip = common::automation::clip_covering(scan.clips, scan.clip_beat);
                let beat = clip.map_or(scan.clip_beat, |c| match scan.ahead_beats > 0.0 {
                    true => scan.settled(scan.clip_beat, c.start_beat + c.length_beats),
                    false => scan.clip_beat,
                });
                common::automation::lane_value_in_clip(lane, clip, &song.clip_contents, beat)
            }
            None => lane.default_value,
        }
    }

    /// パラメータの今の値: レーンがあればその値 (いま録っている最中なら、録っている値)、無ければ `fixed` (つまみの値)。
    #[must_use]
    pub fn param_value(&self, track_id: u32, lane: Option<&AutomationLane>, song: &Song, fixed: f64) -> f64 {
        let Some(lane) = lane else {
            return fixed;
        };
        let held = self.held.filter(|held| !held.is_empty());
        let recorded = held.and_then(|held| held.get(&(track_id, lane.target.clone())));
        recorded.copied().unwrap_or_else(|| self.lane_value(track_id, lane, song))
    }

    /// 絵に出す、パラメータ `target` の今の値: `track` のレーンの値 (無ければ `fixed`、[`Self::param_value`]) に、
    /// `Track.mod_routings` の変調を乗せたもの (レーンが無くても掛かる)。
    #[must_use]
    pub fn shown_value(
        &self,
        track: &Track,
        target: &AutomationTarget,
        song: &Song,
        fixed: f32,
        mod_plane: common::mod_plane::ModPlaneRef<'_>,
    ) -> f32 {
        let lane = track.automation_lanes.iter().find(|l| l.target == *target);
        let base = self.param_value(track.id, lane, song, f64::from(fixed));
        common::automation::apply_modulation_with_plane(target, base, &track.mod_routings, mod_plane) as f32
    }

    /// 再生位置 (拍)。
    #[must_use]
    pub fn playhead_beat(&self) -> f64 {
        self.playhead_beat
    }

    /// `Song` の主導権に走行状態を重ねた、この行の今の状態。走行状態に載っていない
    /// 行は `Song` の主導権 + `origin_beat` で解く ([`RunningRow`] の契約)。
    fn row_state(&self, row: RowId, saved: RowPlayback) -> RowState {
        let (playback, launch_beat) = match self.running.iter().find(|r| r.row == row) {
            Some(live) => (live.state, live.launch_beat),
            None => (saved, self.origin_beat),
        };
        match playback {
            RowPlayback::Arranger => RowState::Arranger,
            RowPlayback::LauncherStopped => RowState::Stopped,
            RowPlayback::Launcher { clip_id } => RowState::Cell { clip_id, launch_beat },
        }
    }

    fn arranger_scan<'t, C>(&self, clips: &'t [C]) -> RowScan<'t, C> {
        RowScan { clips, clip_beat: self.playhead_beat, song_beat: self.playhead_beat, ahead_beats: self.ahead_beats }
    }

    /// セル 1 つぶんの [`RowScan`]。`window` はそのセルの
    /// `(start_beat, length_beats)`。
    ///
    /// `clip_beat` に `start_beat` を足しているのは、下流の窓判定が
    /// `[clip.start_beat, clip.start_beat + clip.length_beats)` で行われるため。
    /// セルの `start_beat` は常に 0 という契約 (`Song::normalize_session` が正す)
    /// なので通常は足しても同じだが、こう書くと **契約が破れていても絵が消えない**
    /// (content 座標への換算 `song_to_content_beat` が `start_beat` を打ち消すので、
    /// 結果は位相 + `content_offset_beats` のまま)。
    fn cell_scan<'t, C>(
        &self,
        clips: &'t [C],
        window: (f64, f64),
        looping: bool,
        launch_beat: f64,
    ) -> Option<RowScan<'t, C>> {
        let (start_beat, length_beats) = window;
        let phase = cell_phase(launch_beat, self.playhead_beat, length_beats, looping)?;
        Some(RowScan { clips, clip_beat: start_beat + phase, song_beat: launch_beat + phase, ahead_beats: self.ahead_beats })
    }
}

/// [`RowTimeline::row_state`] の結果。`Song` 由来と走行状態由来を 1 つの形に
/// 畳んで、トラック行とレーン行が同じ分岐を通るようにする。
#[derive(Debug, Clone, Copy, PartialEq)]
enum RowState {
    Arranger,
    Stopped,
    Cell { clip_id: u32, launch_beat: f64 },
}


/// **実効拍の式そのもの** (計画書 §2.1)。返すのは
/// `effective_beat - launch_beat` = セル内の位相で、値域は `[0, loop_len)`。
///
/// `None` を返すのは「今このセルは鳴っていない」ケース:
/// - まだ撃たれていない (`playhead < launch_beat`、[`LAUNCH_EPSILON_BEATS`] 未満の
///   下振れは「撃った瞬間」として扱う)
/// - ワンショット (`looping == false`) が終端を過ぎた
/// - 長さ 0 / 非有限 (0 除算と無限ループを下流へ流さない)
///
/// daw_audio 側 (束 B) はプロセスが別なので実装を共有できない。**境界条件
/// (ループ跨ぎ / ワンショット終端 / 停止) をここと厳密に一致させること** —
/// ズレると「音は次のループに入ったのに絵が前のループのまま」になる。
#[must_use]
pub fn cell_phase(
    launch_beat: f64,
    playhead_beat: f64,
    loop_len: f64,
    looping: bool,
) -> Option<f64> {
    if !loop_len.is_finite()
        || loop_len <= 0.0
        || !launch_beat.is_finite()
        || !playhead_beat.is_finite()
    {
        return None;
    }
    let elapsed = playhead_beat - launch_beat;
    if elapsed < -LAUNCH_EPSILON_BEATS {
        return None;
    }
    let elapsed = elapsed.max(0.0);
    if !looping {
        return (elapsed < loop_len).then_some(elapsed);
    }
    // `elapsed >= 0` かつ `loop_len > 0` なので、fmod (`%`) は厳密に
    // `[0, loop_len)` を返す (IEEE 754 の剰余は丸め誤差を持たない)。
    let phase = elapsed % loop_len;
    Some(if loop_len - phase <= LOOP_EDGE_BEATS { 0.0 } else { phase })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{
        AutomationTarget, LaunchSettings, MASTER_TRACK_ID, TrackBuiltinParam,
    };

    // ---- 式そのもの (ループ跨ぎ / ワンショット終端 / 停止) -------------------

    #[test]
    fn ループするセルは長さで巻き戻る() {
        // 4 拍のセルを拍 8 で撃った。
        let phase = |playhead| cell_phase(8.0, playhead, 4.0, true);
        assert_eq!(phase(8.0), Some(0.0), "撃った瞬間は頭");
        assert_eq!(phase(11.0), Some(3.0), "1 周目の途中");
        assert_eq!(phase(12.0), Some(0.0), "ループ境界でちょうど頭へ戻る");
        assert_eq!(phase(13.5), Some(1.5), "2 周目の途中");
        assert_eq!(phase(7.5), None, "撃つ前は鳴っていない");
    }

    #[test]
    fn ワンショットは終端で止まる() {
        let phase = |playhead| cell_phase(8.0, playhead, 4.0, false);
        assert_eq!(phase(11.5), Some(3.5), "終端の手前は鳴っている");
        assert_eq!(phase(12.0), None, "終端に達したら鳴らない");
        assert_eq!(phase(100.0), None);
    }

    #[test]
    fn 壊れた長さは鳴らさない() {
        assert_eq!(cell_phase(0.0, 4.0, 0.0, true), None, "長さ 0 で無限ループしない");
        assert_eq!(cell_phase(0.0, 4.0, -1.0, true), None);
        assert_eq!(cell_phase(0.0, 4.0, f64::NAN, true), None);
        assert_eq!(cell_phase(f64::INFINITY, 4.0, 4.0, true), None);
    }


    // ---- 行の解決 -----------------------------------------------------------

    /// arrangement クリップ 1 つ (拍 16 から 4 拍) と launcher セル 1 つ
    /// (長さ 4 拍) を持つトラック。
    fn track_with_cell() -> Track {
        let mut track = Track { id: 7, next_clip_id: 1, ..Track::default() };
        track.clips.push(Clip {
            id: 1,
            start_beat: 16.0,
            length_beats: 4.0,
            ..Clip::default()
        });
        track.session_clips.push(SessionClip {
            scene_id: 1,
            clip: Clip { id: 2, start_beat: 0.0, length_beats: 4.0, ..Clip::default() },
            launch: LaunchSettings::default(),
        });
        track
    }

    #[test]
    fn アレンジ行は従来どおり_song_の拍で_track_clips_を見る() {
        let track = track_with_cell();
        let rows = RowTimeline::preview(17.0);
        let scan = rows.track_scan(&track).expect("アレンジ行は必ず走査対象");
        assert_eq!(scan.clips.len(), 1);
        assert_eq!(scan.clips[0].id, 1, "arrangement のクリップが源");
        assert_eq!(scan.clip_beat, 17.0);
        assert_eq!(scan.song_beat, 17.0);
        assert_eq!(scan.song_origin(), 0.0);
    }

    #[test]
    fn ランチャー行はセル_1_つを位相で見る() {
        let mut track = track_with_cell();
        track.launcher = RowPlayback::Launcher { clip_id: 2 };
        // 起点 = 曲頭。4 拍セルなので拍 17 の位相は 1.0。
        let rows = RowTimeline::preview(17.0);
        let scan = rows.track_scan(&track).expect("鳴っている");
        assert_eq!(scan.clips.len(), 1, "源はそのセル 1 つだけ");
        assert_eq!(scan.clips[0].id, 2);
        assert_eq!(scan.clip_beat, 1.0);
        assert_eq!(scan.song_beat, 1.0, "起点 0 + 位相 1.0");
        assert_eq!(scan.song_origin(), 0.0);
    }

    #[test]
    fn 書き出しは範囲の先頭で一斉に撃った状態から始まる() {
        let mut track = track_with_cell();
        track.launcher = RowPlayback::Launcher { clip_id: 2 };
        // 書き出し範囲 [10, ..) の 1 拍目 → 位相 1.0、song 拍 11.0。
        let rows = RowTimeline::with_running(10.0, 11.0, &[]);
        let scan = rows.track_scan(&track).expect("鳴っている");
        assert_eq!(scan.clip_beat, 1.0);
        assert_eq!(scan.song_beat, 11.0, "テンポ写像は song-absolute で行う");
        assert_eq!(scan.song_origin(), 10.0);
        // 範囲の先頭ちょうどはセルの頭。
        let head = RowTimeline::with_running(10.0, 10.0, &[]).track_scan(&track).unwrap();
        assert_eq!(head.clip_beat, 0.0);
    }

    #[test]
    fn 停止した行は何も映さない() {
        let mut track = track_with_cell();
        track.launcher = RowPlayback::LauncherStopped;
        assert!(RowTimeline::preview(17.0).track_scan(&track).is_none());
    }

    #[test]
    fn 実在しないセルを指す主導権は何も映さない() {
        let mut track = track_with_cell();
        track.launcher = RowPlayback::Launcher { clip_id: 999 };
        assert!(RowTimeline::preview(17.0).track_scan(&track).is_none());
    }

    #[test]
    fn 走行状態を差すと起点と鳴っているセルが上書きされる() {
        let mut track = track_with_cell();
        // Song は「セル 2 を撃った」状態だが、走行中はフォローアクションで
        // 別のセルへ移り、拍 12 で撃ち直している。
        track.launcher = RowPlayback::Launcher { clip_id: 2 };
        track.session_clips.push(SessionClip {
            scene_id: 2,
            clip: Clip { id: 3, start_beat: 0.0, length_beats: 4.0, ..Clip::default() },
            launch: LaunchSettings::default(),
        });
        let running = [RunningRow {
            row: RowId::track(7),
            state: RowPlayback::Launcher { clip_id: 3 },
            launch_beat: 12.0,
        }];
        let rows = RowTimeline::with_running(0.0, 13.0, &running);
        let scan = rows.track_scan(&track).expect("走行中のセルが鳴っている");
        assert_eq!(scan.clips[0].id, 3, "Song ではなく走行状態のセル");
        assert_eq!(scan.clip_beat, 1.0);
        assert_eq!(scan.song_beat, 13.0);

        // 走行状態が「止まっている」なら Song が Launcher でも何も映さない。
        let stopped = [RunningRow {
            row: RowId::track(7),
            state: RowPlayback::LauncherStopped,
            launch_beat: 0.0,
        }];
        assert!(RowTimeline::with_running(0.0, 13.0, &stopped).track_scan(&track).is_none());

        // 表に載っていない行は Song へフォールバックする (束 B が差分 publish しても
        // 「載せなかった行が全部消える」ことにならない)。
        let other = [RunningRow {
            row: RowId::track(999),
            state: RowPlayback::LauncherStopped,
            launch_beat: 0.0,
        }];
        let fallback = RowTimeline::with_running(0.0, 17.0, &other)
            .track_scan(&track)
            .expect("Song の Launcher が生きる");
        assert_eq!(fallback.clips[0].id, 2, "Song が指すセル");
    }

    /// 範囲書き出しの 1 フレーム目は `TempoMap` の拍↔秒往復で `start_beat` を
    /// わずかに下回ることがある (実測で 1/16 拍に乗らない拍の約 6%、最大 5.7e-14 拍)。
    /// そこで「まだ撃たれていない」と判定すると **全ランチャー行が 1 フレームだけ
    /// 無地になる**。
    #[test]
    fn 撃った拍のわずかな下振れは頭として扱う() {
        let mut track = track_with_cell();
        track.launcher = RowPlayback::Launcher { clip_id: 2 };
        let rows = RowTimeline::with_running(10.0, 10.0 - 5.7e-14, &[]);
        let scan = rows.track_scan(&track).expect("1 フレーム目が消えてはいけない");
        assert_eq!(scan.clip_beat, 0.0, "セルの頭に丸める");
        // 本物の「まだ撃たれていない」(量子化予約など) は従来どおり無音。
        assert!(RowTimeline::with_running(10.0, 9.9, &[]).track_scan(&track).is_none());
    }

    /// 動画書き出しの実配線 — 音声書き出しが焼いた sidecar をフレームの拍で
    /// 差すと、**フォローアクションで移った先のセルが映る**。
    ///
    /// ここが切れていると「音は Scene2 へ移ったのに絵は Scene1 を延々ループ」に
    /// なるが、build / clippy / 既存テストは全部通ってしまう (絵が違うだけ)。
    /// `lane_id == 0` = トラック行の対応表 ([`RunningRow::from`]) も同時に見る。
    #[test]
    fn sidecar_の遷移列を差すと書き出しの絵が次のセルへ移る() {
        use common::launcher_sidecar::{LauncherRowState, LauncherSidecar};

        let mut track = track_with_cell();
        track.launcher = RowPlayback::Launcher { clip_id: 2 };
        track.session_clips.push(SessionClip {
            scene_id: 2,
            clip: Clip { id: 3, start_beat: 0.0, length_beats: 4.0, ..Clip::default() },
            launch: LaunchSettings::default(),
        });

        // engine 側の走行: 拍 10 (書き出し範囲の先頭) でセル 2、拍 14 で
        // フォローアクションがセル 3 へ移した。
        let mut sidecar = LauncherSidecar::new();
        let row = |clip_id, launch_beat| LauncherRowState {
            track_id: 7,
            lane_id: 0,
            playback: RowPlayback::Launcher { clip_id },
            launch_beat,
        };
        sidecar.push(10.0, row(2, 10.0));
        sidecar.push(14.0, row(3, 14.0));

        let mut states = Vec::new();
        let mut running = Vec::new();
        let mut scan_at = |beat: f64| {
            sidecar.sample_at(beat, &mut states);
            running.clear();
            running.extend(states.iter().copied().map(RunningRow::from));
            let rows = RowTimeline::with_running(10.0, beat, &running);
            rows.track_scan(&track).map(|s| (s.clips[0].id, s.clip_beat, s.song_beat))
        };

        assert_eq!(scan_at(11.0), Some((2, 1.0, 11.0)), "遷移前はセル 2");
        assert_eq!(scan_at(15.0), Some((3, 1.0, 15.0)), "遷移後はセル 3 (位相も撃ち直し)");
        // 遷移拍ちょうどは新しいセルの頭 (区分定数の境界は `beat` 以下で最後の遷移)。
        assert_eq!(scan_at(14.0), Some((3, 0.0, 14.0)));
        // sidecar の最初の遷移より手前は表が空 → `Song.launcher` + `origin_beat` へ倒れる
        // (= 従来の絵。単体 WAV 書き出しで `.launcher` が無いときと同じ経路)。
        assert_eq!(scan_at(9.5), None, "起点 10 より手前はまだ撃たれていない");
        assert_eq!(scan_at(10.5), Some((2, 0.5, 10.5)));
    }

    // ---- オートメーションレーン行 ------------------------------------------

    fn lane_with_cell(song: &mut Song) -> AutomationLane {
        use common::model::{AutomationContent, AutomationCurve, AutomationPoint, ClipContent};
        let mut lane =
            AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 0.25);
        lane.id = 3;
        // arrangement 側: 拍 [16, 20) で 1.0 一定。
        let arr = song.alloc_content_id();
        song.clip_contents.insert(
            arr,
            ClipContent::Automation(AutomationContent {
                points: vec![AutomationPoint {
                    id: 1,
                    time_beat: 0.0,
                    value: 1.0,
                    curve: AutomationCurve::Linear,
                }],
                next_point_id: 2,
            }),
        );
        lane.clips.push(AutomationClip {
            id: 1,
            start_beat: 16.0,
            length_beats: 4.0,
            content_id: arr,
            ..AutomationClip::default()
        });
        // セル: 長さ 4 拍で 0.75 一定。
        let cell = song.alloc_content_id();
        song.clip_contents.insert(
            cell,
            ClipContent::Automation(AutomationContent {
                points: vec![AutomationPoint {
                    id: 1,
                    time_beat: 0.0,
                    value: 0.75,
                    curve: AutomationCurve::Linear,
                }],
                next_point_id: 2,
            }),
        );
        lane.session_clips.push(SessionAutomationClip {
            scene_id: 1,
            clip: AutomationClip {
                id: 2,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cell,
                ..AutomationClip::default()
            },
            launch: LaunchSettings::default(),
        });
        lane
    }

    #[test]
    fn レーン行の値は主導権で供給元が変わる() {
        let mut song = Song::default();
        let mut lane = lane_with_cell(&mut song);

        // アレンジ行: 拍 17 は arrangement クリップの中 → 1.0。
        let rows = RowTimeline::preview(17.0);
        assert_eq!(rows.lane_value(1, &lane, &song), 1.0);
        // 窓の外は既定値。
        assert_eq!(RowTimeline::preview(4.0).lane_value(1, &lane, &song), 0.25);

        // ランチャー行: 同じ拍 17 でもセルの値が出る。
        lane.launcher = RowPlayback::Launcher { clip_id: 2 };
        assert_eq!(rows.lane_value(1, &lane, &song), 0.75);

        // 停止した行はレーン既定値 (計画書 Q11)。
        lane.launcher = RowPlayback::LauncherStopped;
        assert_eq!(rows.lane_value(1, &lane, &song), 0.25);
    }

    /// テンポ表のある曲と無い曲で、素材の時刻は同じ: 一定のテンポなら 2 つの経路が一致する (頭を切って曲頭へ寄せた
    /// クリップの、曲頭より前にある take の頭から数えても)。
    #[test]
    fn 素材の時刻はテンポ表の有無で変わらない() {
        let clip = Clip { start_beat: 0.0, length_beats: 8.0, content_offset_beats: 2.0, ..Clip::default() };
        let song = Song { bpm: 90.0, length_beats: 8.0, ..Song::default() };
        let map = TempoMap::from_song(&song);
        for scan in [
            RowScan { clips: std::slice::from_ref(&clip), clip_beat: 3.0, song_beat: 3.0, ahead_beats: 0.0 },
            RowScan { clips: std::slice::from_ref(&clip), clip_beat: 3.0, song_beat: 20.0, ahead_beats: 0.0 },
        ] {
            for (from, beats) in [(0.0, 5.0), (2.0, 3.0), (6.0, -1.0)] {
                let expected = beats * 60.0 / 90.0;
                for secs in [scan.secs_since(&clip, from, None, 90.0), scan.secs_since(&clip, from, Some(&map), 90.0)] {
                    assert!((secs - expected).abs() < 1e-9, "from {from}: {secs} / {expected}");
                }
            }
        }
    }

    /// 走行状態は **行 id** で引く。マスター行のレーン
    /// (`track = MASTER_TRACK_ID`) を止めれば、そのレーンだけ既定値へ戻る。
    #[test]
    fn 走行状態はマスター行のレーンも行_id_で引ける() {
        let mut song = Song::default();
        let mut lane = lane_with_cell(&mut song);
        lane.launcher = RowPlayback::Launcher { clip_id: 2 };
        let stopped = [RunningRow {
            row: RowId::lane(MASTER_TRACK_ID, 3),
            state: RowPlayback::LauncherStopped,
            launch_beat: 0.0,
        }];
        let rows = RowTimeline::with_running(0.0, 17.0, &stopped);
        assert_eq!(rows.lane_value(MASTER_TRACK_ID, &lane, &song), 0.25);
        // 別トラックの同じ lane id は別の行なので影響を受けない。
        assert_eq!(rows.lane_value(1, &lane, &song), 0.75);
    }

    // ---- 書き出しの最後に止めて映す絵 --------------------------------------

    /// 拍 8 で終わる窓の最後のコマ (拍 7.9)。フェードとオートメーションは消えきり、フェードの無い絵は最後のコマのまま。
    /// 窓の終わりより少し早く終わる絵 (拍 7.95。音より僅かに短い動画) も残る。
    #[test]
    fn 止めて映す絵はフェードだけを終わりまで進める() {
        use common::model::{
            AutomationContent, AutomationCurve, AutomationPoint, ClipContent, ClipFade, ImageBuiltinParam, ImageContent, ImageEvent, TextContent,
            VideoContent, VideoEvent,
        };
        let shown = |end: f64, fade: f64, lane: bool, settle: bool| {
            let mut song = Song { bpm: 120.0, ..Song::default() };
            let contents = [
                ClipContent::Video(VideoContent {
                    events: vec![VideoEvent {
                        source_id: 1,
                        event_length_beats: end,
                        source_end_micros: 9_000_000,
                        fade_out_beats: fade,
                        ..VideoEvent::default()
                    }],
                }),
                ClipContent::Image(ImageContent {
                    events: vec![ImageEvent { source_id: 1, event_length_beats: end, fade_out_beats: fade, ..ImageEvent::default() }],
                }),
                ClipContent::Text(TextContent { text: "字幕".into(), ..TextContent::default() }),
            ];
            song.tracks = contents
                .into_iter()
                .zip(1..)
                .map(|(content, id)| {
                    let content_id = song.alloc_content(content, String::new());
                    let clip = Clip { id: 1, length_beats: end, content_id, fade: ClipFade { out_beats: fade, ..ClipFade::default() }, ..Clip::default() };
                    Track { id, clips: vec![clip], next_clip_id: 2, ..Track::default() }
                })
                .collect();
            song.tracks[2].devices.push(common::model::Device::Plugin(common::model::PluginInstance::with_ports(
                common::plugin_db::SUBTITLE_ID.to_string(),
                common::plugin_format::PluginFormat::Builtin,
                common::port_config::PortConfig { has_video_input: true, has_video_output: true, ..Default::default() },
            )));
            if lane {
                // 画像の不透明度が、クリップと同じ所で終わるレーンで 1 → 0。
                let point = |id, time_beat, value| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Linear };
                let points = vec![point(1, end - 2.0, 1.0), point(2, end, 0.0)];
                let line = song.alloc_content(ClipContent::Automation(AutomationContent { points, next_point_id: 3 }), String::new());
                let mut lane = AutomationLane::new(AutomationTarget::ImageBuiltin(ImageBuiltinParam::Opacity), 1.0);
                lane.id = 1;
                lane.clips.push(AutomationClip { id: 1, start_beat: 0.0, length_beats: end, content_id: line, ..AutomationClip::default() });
                song.tracks[1].automation_lanes.push(lane);
            }
            let rows = RowTimeline::preview(7.9);
            let rows = if settle { rows.settling_at(8.0) } else { rows };
            let none = common::mod_plane::ModPlaneRef::default();
            let videos = crate::video_playback::VideoPlaybackEngine::active_sources_at(&song, &rows);
            let images = crate::image_compose::active_image_sources_at(&song, &rows, none, None);
            let texts = crate::text_compose::active_text_sources_at(&song, &rows, none);
            let alpha = |a: Option<f32>| a.unwrap_or(0.0);
            (
                [alpha(videos.first().map(|v| v.alpha)), alpha(images.first().map(|v| v.alpha)), alpha(texts.first().map(|v| v.alpha))],
                videos.first().map(|v| v.source_micros),
            )
        };
        for end in [7.95, 8.0] {
            let (faded, _) = shown(end, 2.0, false, true);
            assert!(faded.iter().all(|a| *a < 1e-6), "消えきる: {faded:?}");
            assert!(shown(end, 2.0, false, false).0.iter().all(|a| *a > 0.02), "前提: 最後のコマには薄く残る");
            assert_eq!(shown(end, 0.0, false, true), shown(end, 0.0, false, false), "フェードの無い絵は最後のコマのまま");
            assert_eq!(shown(end, 0.0, false, true).0, [1.0; 3]);
            let (by_lane, _) = shown(end, 0.0, true, true);
            assert!(by_lane[1] < 1e-6, "オートメーションで消える絵も消えきる: {by_lane:?}");
        }
    }
}
