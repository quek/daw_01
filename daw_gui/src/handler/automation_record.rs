//! オートメーションの録音: 再生しながら動かしたつまみの動きを、レーンのクリップの中身へ書いていく。
//!
//! - 掴んだだけでは録らない。値が動いてから、離す (Touch) か止める (Latch / Write) まで書く。
//! - 通った所の点は消して書き換え、通っていない所の線は元のまま残す ([`RecordingPass`])。線の無かった所は、動かす前の
//!   値のまま。
//! - 書いている間にレーンを止める (Q)・消す・Undo すると、そこで録り終える。
//! - 1 回の録音は、離した後の続きまで、掴んだ操作と同じ 1 undo step。
//! - プレビューで絵を動かしたときは、録音モードに関わらず書く。停止中なら、プレイヘッドの点をその値にする。
//! - カウントインの間は、曲の位置が止まっているので、停止中と同じに扱う。

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use common::automation::{ROTATION, add_point_on_line, evaluate_clip, target_range};
use common::model::{
    AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationLaneKey, AutomationPoint,
    AutomationTarget, ClipContent, ParamRange, RecordingMode,
};
use common::protocol::AudioCommand;

use crate::app::{AppData, ParamSurface};
use crate::handler::param_value::param_owner;

/// 録っているパラメータ: 触った面のトラックと対象。
pub type RecordingKey = (u32, AutomationTarget);

/// 点を打つ間隔 (拍)。
const MIN_STEP_BEATS: f64 = 1.0 / 64.0;
/// 間引きで許すずれ (レーンの高さに対する割合)。
const TOLERANCE: f64 = 0.0025;
/// 同じ高さとみなす差。
const SAME_HEIGHT: f64 = 1e-6;
/// 同じ拍とみなす差。
const SAME_BEAT: f64 = 1e-6;
/// 刻み (約 1/30 秒ごと) の届く間隔の揺れとして見込む時間。
const TICK_SLACK: Duration = Duration::from_millis(150);
/// 頭出しの後、engine がそこへ着くのを待つ時間。
const SEEK_WAIT: Duration = Duration::from_millis(300);

/// パラメータ 1 つの録音の状態。あるのは、動けば書く間 (動き出すのを待っている間を含む) だけ。
#[derive(Debug, Clone)]
pub struct ParamRecording {
    /// 前の刻みのプレイヘッド (曲の拍)・時刻・値。値は、まだ知らなければ `None` (一度も報告していないプラグイン)。
    beat: f64,
    seen: Instant,
    value: Option<f64>,
    /// 触る前に、線の無い所で鳴っていた値 (レーンの既定値。レーンが無ければつまみの値)。
    rest: Option<f64>,
    /// 触ってから値が動いたか。動くまでは録らない (掴んだだけでレーンの線を上書きしない)。
    moved: bool,
    /// 絵のパラメータなら、値を読むクリップ。録っている間に別の絵を選んでも、掴んだ絵の値を書く。
    picture: Option<u32>,
    /// 書いているレーンの行を、もうアレンジへ返したか (録っている間に撃ったセルは、人の操作なのでそのまま)。
    returned: bool,
    pass: Option<RecordingPass>,
}

/// 1 つの中身の上を、左から右へ書き換えながら進む線。
///
/// 通った所の点は消し、いま居る所には元の線へ戻る点を置く。だからどこで終わっても、通っていない所の線は元のまま。
#[derive(Debug, Clone)]
struct RecordingPass {
    /// 書いているクリップ。
    clip: u32,
    /// いま居る所 (中身の拍)。
    at: f64,
    /// 書いた線の先端の点。
    tip: u32,
    /// 元の線へ戻る点 (先端と同じ高さの間は置かない)。
    back: Option<u32>,
    /// `at` での元の線の値。
    original: f64,
    /// 値が段でしか変わらない対象か ([`AppData::moves_in_steps`])。
    in_steps: bool,
    /// 間引きの起点 (拍, 高さ) と、そこから次の点へ引いてよい傾きの範囲。この範囲で引けば、間引いた点はどれも線から
    /// [`TOLERANCE`] より離れない。
    anchor: (f64, f64),
    slopes: (f64, f64),
}

/// 値の高さ (目盛の下端 0 〜 上端 1)。目盛の外の値も端に丸めない。
fn height(range: ParamRange, value: f64) -> f64 {
    let (lo, hi) = range.display_range();
    range.progress(lo, hi, value).unwrap_or(0.0)
}

/// 録った点と点の間の形。
fn joint(in_steps: bool) -> AutomationCurve {
    if in_steps { AutomationCurve::Hold } else { AutomationCurve::Linear }
}

impl RecordingPass {
    /// `at` で値 `value` から書き始める。空の中身は、値 `rest` の平らな線とみなす。`opens` = `at` がクリップの頭
    /// (手前に聞こえる所が無い)。
    fn start(
        clip: u32,
        content: &mut AutomationContent,
        (range, in_steps): (ParamRange, bool),
        (at, value): (f64, f64),
        rest: f64,
        opens: bool,
    ) -> Self {
        if content.points.is_empty() {
            let id = content.alloc_point_id();
            content.points.push(AutomationPoint { id, time_beat: at, value: rest, curve: joint(in_steps) });
        }
        let original = evaluate_clip(content, range, at);
        if !content.points.iter().any(|p| p.time_beat == at) {
            add_point_on_line(content, range, at);
        }
        // `at` に並ぶ点のうち、残すのは手前の線の終わり (先頭) だけ。
        let left_end = content.points.partition_point(|p| p.time_beat < at);
        let after = content.points.partition_point(|p| p.time_beat <= at);
        content.points.drain((left_end + 1).min(after)..after);
        let reuse = content.points.get(left_end).is_some_and(|p| {
            p.time_beat == at
                && ((opens && left_end == 0 && at <= 0.0)
                    || (height(range, p.value) - height(range, value)).abs() <= SAME_HEIGHT)
        });
        let tip = if reuse {
            content.points[left_end].value = value;
            content.points[left_end].id
        } else {
            let id = content.alloc_point_id();
            let ix = content.points.partition_point(|p| p.time_beat <= at);
            content.points.insert(ix, AutomationPoint { id, time_beat: at, value, curve: AutomationCurve::Hold });
            id
        };
        Self {
            clip,
            at,
            tip,
            back: None,
            original,
            in_steps,
            anchor: (at, height(range, value)),
            slopes: (f64::NEG_INFINITY, f64::INFINITY),
        }
    }

    /// `to` まで進み、そこでの値 `value` へ線を引く。先端の点が無いか、手で動かされていたら、何もせず `false`。
    fn advance(&mut self, content: &mut AutomationContent, range: ParamRange, (to, value): (f64, f64)) -> bool {
        let Some(tip) = content.points.iter().position(|p| p.id == self.tip && p.time_beat == self.at) else {
            return false;
        };
        self.pass_original(content, range, tip, to);

        let slope = |anchor: (f64, f64), height: f64| (height - anchor.1) / (to - anchor.0);
        let new_height = height(range, value);
        let tip_height = height(range, content.points[tip].value);
        let tip_stays = self.at <= self.anchor.0
            || if self.in_steps {
                tip_height != self.anchor.1
            } else {
                !(self.slopes.0..=self.slopes.1).contains(&slope(self.anchor, new_height))
            };
        let tip = if tip_stays {
            self.anchor = (self.at, tip_height);
            self.slopes = (f64::NEG_INFINITY, f64::INFINITY);
            self.tip = content.alloc_point_id();
            let next = AutomationPoint { id: self.tip, time_beat: to, value, curve: joint(self.in_steps) };
            content.points.insert(tip + 1, next);
            tip + 1
        } else {
            let point = &mut content.points[tip];
            (point.time_beat, point.value) = (to, value);
            tip
        };
        self.slopes.0 = self.slopes.0.max(slope(self.anchor, new_height - TOLERANCE));
        self.slopes.1 = self.slopes.1.min(slope(self.anchor, new_height + TOLERANCE));

        if (height(range, self.original) - new_height).abs() > SAME_HEIGHT {
            let id = self.back.unwrap_or_else(|| content.alloc_point_id());
            self.back = Some(id);
            let back = AutomationPoint { id, time_beat: to, value: self.original, curve: AutomationCurve::Hold };
            content.points.insert(tip + 1, back);
        }
        self.at = to;
        true
    }

    /// 元の線を `to` まで通り過ぎる: 通った所の点を消し、残りの線を `to` から始まる形に切る。
    fn pass_original(&mut self, content: &mut AutomationContent, range: ParamRange, tip: usize, to: f64) {
        if content.points.get(tip + 1).is_some_and(|p| Some(p.id) == self.back) {
            content.points.remove(tip + 1);
        }
        // 切る区間の左端として、いま居る所の元の値を仮に置く。
        let here = AutomationPoint { id: 0, time_beat: self.at, value: self.original, curve: AutomationCurve::Hold };
        content.points.insert(tip + 1, here);
        let cut = add_point_on_line(content, range, to);
        self.original = content.points[cut].value;
        content.points.drain(tip + 1..=cut);
    }
}

impl AppData {
    /// 握っているパラメータ・録音モード・再生の状態が変わったので、録音の状態を合わせる: 書かなくなったものを閉じ、書く
    /// 状態になったものは動き出すのを待ち、いま書いているレーンを engine へ伝える。
    pub(crate) fn update_param_recordings(&mut self) {
        let recordings = &self.cur.recording.param_recordings;
        let ended = recordings.iter().filter(|(key, r)| {
            !self.writes(key, self.moved_value(key, r).is_some()) || self.lost_its_place(key, r)
        });
        for key in ended.map(|(key, _)| key.clone()).collect::<Vec<_>>() {
            self.close_param_recording(&key);
        }
        let held = self.cur.recording.active_param_gestures.keys();
        let new = held.filter(|key| self.writes(key, false) && !self.cur.recording.param_recordings.contains_key(key));
        for key in new.cloned().collect::<Vec<_>>() {
            let picture = self.picture_clip(key.0, &key.1);
            let value = self.recorded_value(&key, picture);
            let lane = self.recording_lane(&key).and_then(|(_, lane)| lane);
            let start = ParamRecording {
                beat: self.cur.transport.playhead_beat.unwrap_or(0.0),
                seen: Instant::now(),
                value,
                rest: lane.map(|l| l.default_value).or(value),
                moved: false,
                picture,
                returned: false,
                pass: None,
            };
            self.cur.recording.param_recordings.insert(key, start);
        }
        self.sync_recording_lanes_with_audio();
    }

    /// 録っているものを、すべてここで録り終える (Undo / Redo の前。続きを書くと、戻した線をまた上書きする)。
    pub(crate) fn end_param_recordings(&mut self) {
        for key in self.cur.recording.param_recordings.keys().cloned().collect::<Vec<_>>() {
            self.close_param_recording(&key);
        }
        self.sync_recording_lanes_with_audio();
    }

    /// 頭出しした: 録っているものは、そこから続ける。
    pub(crate) fn recordings_follow_seek(&mut self, beat: f64) {
        let now = Instant::now();
        for r in self.cur.recording.param_recordings.values_mut() {
            (r.beat, r.seen, r.pass) = (beat, now, None);
        }
        self.cur.recording.automation_seek = Some((beat, now));
    }

    /// 頭出しした先へ engine がまだ着いていないか。それまでに届く刻みは、前の位置のもの。
    fn still_seeking(&mut self, playhead: f64) -> bool {
        let Some((target, since)) = self.cur.recording.automation_seek else {
            return false;
        };
        let waited = since.elapsed();
        let waiting = self.cur.transport.is_playing
            && waited < SEEK_WAIT
            && self.played_since(target, playhead, waited).is_none();
        if !waiting {
            self.cur.recording.automation_seek = None;
        }
        waiting
    }

    /// 録音の編集を、パラメータを掴んだ操作の undo step に入れる。間に別の編集が挟まれば、新しい step になる。
    fn join_recording_step(&mut self) {
        if let Some(step) = self.cur.recording.automation_step {
            self.cur.song_doc.rejoin_step(step);
        }
    }

    /// 録り終えた。最後の刻みの後の動きと、刻みの間に終わった操作をここで書く。内蔵シンセのつまみは、動かすとレーンの
    /// 既定値も動くので、録っていない所の音を変えないよう、動かす前へ戻す。
    fn close_param_recording(&mut self, key: &RecordingKey) {
        let Some(mut last) = self.cur.recording.param_recordings.remove(key) else {
            return;
        };
        self.join_recording_step();
        if self.cur.transport.song_advances()
            && !self.lost_its_place(key, &last)
            && let Some(value) = self.moved_value(key, &last)
            && (last.pass.is_none() || last.value != Some(value))
        {
            let played = (last.beat, self.playhead_now(&last));
            self.write_played(key, &mut last, &[played], value);
        }
        if let AutomationTarget::PluginParam { device_id, param_id, .. } = key.1
            && let Some((owner, Some(_))) = self.recording_lane(key)
            && let Some(rest) = last.rest.filter(|_| last.returned)
        {
            self.edit_song_checked(|song| song.set_own_param(owner, device_id, param_id, rest));
        }
    }

    /// 録っている値。`picture` = 絵のパラメータの値を読むクリップ。出所が無い (束縛先が居ない / プラグインが未報告) なら
    /// `None`。
    fn recorded_value(&self, key: &RecordingKey, picture: Option<u32>) -> Option<f64> {
        match picture {
            Some(clip) => self.picture_clip_value(key.0, clip, &key.1),
            None => self.target_plain_value(key.0, &key.1),
        }
    }

    /// 掴んでいる `target` (`track_id` の面) へ値が届いた。つまみは、再生中はレーンの線の値を指して待っているので、置いて
    /// あった値と同じ値が届いても、いま鳴っている線の値と違えば動いている。
    pub(crate) fn recorded_value_arrived(&mut self, track_id: u32, target: &AutomationTarget) {
        if self.cur.recording.param_recordings.values().all(|r| r.moved) || !self.cur.transport.song_advances() {
            return;
        }
        let doc = &self.cur.song_doc;
        let Some(owner) = param_owner(doc, target, track_id) else { return };
        let mut keys = self.cur.recording.param_recordings.keys();
        let key = keys.find(|key| key.1 == *target && param_owner(doc, target, key.0) == Some(owner)).cloned();
        let Some(key) = key else { return };
        let picture = self.cur.recording.param_recordings[&key].picture;
        let Some(value) = self.recorded_value(&key, picture) else { return };
        let sounding = f64::from(self.live_param_value(owner, target, value as f32));
        let range = self.target_scale(target);
        if (height(range, sounding) - height(range, value)).abs() > SAME_HEIGHT
            && let Some(r) = self.cur.recording.param_recordings.get_mut(&key)
        {
            r.moved = true;
        }
    }

    /// 触ってから動いていれば、いまの値。次の刻みがまだ来ていない動きも数える。
    fn moved_value(&self, key: &RecordingKey, r: &ParamRecording) -> Option<f64> {
        self.recorded_value(key, r.picture).filter(|value| r.moved || r.value != Some(*value))
    }

    /// 書いていたレーンが止められたか消された、または書いていたクリップが消されたか。
    fn lost_its_place(&self, key: &RecordingKey, r: &ParamRecording) -> bool {
        let Some(pass) = &r.pass else {
            return false;
        };
        let lane = self.recording_lane(key).and_then(|(_, lane)| lane);
        lane.is_none_or(|lane| !lane.enabled || lane.clip_by_id(pass.clip).is_none())
    }

    /// `key` の動きを書く状態か (`moved` = 触ってから動いた)。プレビューで動かしているものは、録音モードにも再生にも
    /// 関わらず書く。Latch / Write は、動かしたものを離した後も停止まで書く。カウントインの間は、握っているものの動きを覚える
    /// だけ (明けたら、覚えた値で曲の頭から録る。明ける前に離せば録らない)。
    fn writes(&self, key: &RecordingKey, moved: bool) -> bool {
        let rec = &self.cur.recording;
        let transport = &self.cur.transport;
        let held = rec.active_param_gestures.get(key);
        let by_mode = match rec.recording_mode {
            RecordingMode::Read => false,
            RecordingMode::Touch => held.is_some(),
            RecordingMode::Latch | RecordingMode::Write => held.is_some() || (moved && transport.song_advances()),
        };
        held == Some(&ParamSurface::VideoPreview) || (transport.is_playing && by_mode)
    }

    /// `key` の動きを書くレーン (まだ無ければ `None`) と、その持ち主 (tempo / master fx の device は `song_lanes`、持ち主の
    /// 決まらない住所は触った面のトラック)。束縛先が居なければ `None`。
    fn recording_lane(&self, key: &RecordingKey) -> Option<(u32, Option<&AutomationLane>)> {
        let owner = param_owner(&self.cur.song_doc, &key.1, key.0)?;
        let (lanes, _) = self.cur.song_doc.song().param_stores(owner)?;
        Some((owner, lanes.iter().find(|l| l.target == key.1)))
    }

    /// 録音の 1 刻み。
    pub(crate) fn record_automation_tick(&mut self, playhead: f64) {
        self.update_param_recordings();
        if self.still_seeking(playhead) || self.cur.recording.param_recordings.is_empty() {
            return;
        }
        self.join_recording_step();
        for key in self.cur.recording.param_recordings.keys().cloned().collect::<Vec<_>>() {
            if let Some(last) = self.cur.recording.param_recordings.remove(&key)
                && let Some(next) = self.record_param(&key, last, playhead)
            {
                self.cur.recording.param_recordings.insert(key, next);
            }
        }
        // 動き始めたパラメータは、ここから engine もつまみの値で鳴らす。
        self.sync_recording_lanes_with_audio();
    }

    /// `key` の 1 刻み。`None` = ここで終わる。
    fn record_param(&mut self, key: &RecordingKey, mut last: ParamRecording, playhead: f64) -> Option<ParamRecording> {
        let Some(value) = self.recorded_value(key, last.picture) else {
            // まだ値を知らないだけなら待つ。知っていた値が消えたなら (device の削除など) 終わる。
            return last.value.is_none().then_some(last);
        };
        let changed = last.value != Some(value);
        let mut here = ParamRecording {
            beat: playhead,
            seen: Instant::now(),
            value: Some(value),
            rest: last.rest.or(Some(value)),
            moved: last.moved || changed,
            pass: None,
            ..last
        };
        if !self.cur.transport.song_advances() {
            if changed && self.cur.recording.active_param_gestures.get(key) == Some(&ParamSurface::VideoPreview) {
                self.set_key_at_playhead(key, here.rest.unwrap_or(value), (playhead, value));
            }
            return Some(here);
        }
        // 動き始めたこの刻みから書く (それまでの値はレーンの線であって、つまみの値ではない)。
        if !last.moved {
            return Some(here);
        }
        let Some(spans) = self.played_since(last.beat, playhead, last.seen.elapsed()) else {
            return Some(here);
        };
        if spans.iter().map(|(from, to)| to - from).sum::<f64>() < MIN_STEP_BEATS {
            return Some(last);
        }
        self.write_played(key, &mut last, &spans, value);
        (here.pass, here.returned) = (last.pass, last.returned);
        Some(here)
    }

    /// 鳴った区間 `spans` に、前の値から `value` までの線を書く。前の刻みまで動いていなかったなら、始めから `value`。
    fn write_played(&mut self, key: &RecordingKey, last: &mut ParamRecording, spans: &[(f64, f64)], value: f64) {
        let rest = last.rest.unwrap_or(value);
        let mut from_value = last.value.filter(|_| last.moved).unwrap_or(value);
        for &(from, to) in spans {
            let (from, to) = ((from, from_value), (to, value));
            if let Some((beat, edge)) = turn_past_the_edge(&key.1, from, to) {
                self.write_recorded_line(key, rest, from, (beat, edge), &mut last.pass);
                last.pass = None;
                self.write_recorded_line(key, rest, (beat, -edge), to, &mut last.pass);
            } else {
                self.write_recorded_line(key, rest, from, to, &mut last.pass);
            }
            from_value = value;
        }
        if !last.returned
            && last.pass.is_some()
            && let Some((track, Some(lane))) = self.recording_lane(key)
        {
            let lane = AutomationLaneKey { track, lane: lane.id };
            self.return_recorded_lane(lane);
            last.returned = true;
        }
    }

    /// 前の刻みから今までに鳴った区間 (ループの折り返しをまたいだら 2 つ)。頭出しなどで位置が跳んでいたら `None`。
    fn played_since(&self, from: f64, to: f64, elapsed: Duration) -> Option<Vec<(f64, f64)>> {
        // 画面が固まっていた間のぶんは、経過時間で見込む。
        let reach = self.beats_in(to, elapsed + TICK_SLACK);
        if to >= from {
            return (to - from <= reach).then(|| vec![(from, to)]);
        }
        let (start, end) = self.looped_span()?;
        let tail = (end - from).max(0.0);
        (to >= start && tail + to - start <= reach).then(|| vec![(end - tail, end), (start, to)])
    }

    /// 最後の刻みから今までに進んだはずの所。ループの終わりは越えない。
    fn playhead_now(&self, last: &ParamRecording) -> f64 {
        let played = self.beats_in(last.beat, last.seen.elapsed().min(TICK_SLACK));
        let now = last.beat + played.max(MIN_STEP_BEATS);
        self.looped_span().filter(|(_, end)| last.beat < *end).map_or(now, |(_, end)| now.min(end))
    }

    /// 拍 `at` のテンポで、`time` の間に進む拍数。
    fn beats_in(&self, at: f64, time: Duration) -> f64 {
        time.as_secs_f64() * f64::from(common::automation::evaluate_song_tempo(self.cur.song_doc.song(), at)) / 60.0
    }

    /// ループで回っている範囲。範囲が決まっていなければ、engine はクリップのある所を回る
    /// (`common::timing::effective_loop_bounds`)。
    pub(super) fn looped_span(&self) -> Option<(f64, f64)> {
        let region = self.cur.transport.loop_region;
        if !region.enabled {
            None
        } else if region.has_range() {
            Some((region.start_beat, region.end_beat))
        } else {
            common::timing::content_bounds_beats(self.cur.song_doc.song())
        }
    }

    /// 曲の拍で `from` から `to` まで、値を直線で結んで書く。クリップが無い所には作り、またぐなら分けて書く。`rest` =
    /// 線の無い所で鳴っている値。
    fn write_recorded_line(
        &mut self,
        key: &RecordingKey,
        rest: f64,
        from: (f64, f64),
        to: (f64, f64),
        pass: &mut Option<RecordingPass>,
    ) {
        let range = self.target_scale(&key.1);
        let in_steps = self.moves_in_steps(&key.1);
        let value_at = |beat: f64| {
            let w = if beat >= to.0 { 1.0 } else if in_steps { 0.0 } else { (beat - from.0) / (to.0 - from.0) };
            range.between(from.1, to.1, w)
        };
        let mut beat = from.0;
        while to.0 - beat > SAME_BEAT {
            let Some(clip) = self.recording_clip(key, rest, beat) else {
                return;
            };
            if pass.is_none() {
                self.show_recorded_lane(key);
            }
            let stop = to.0.min(clip.start_beat + clip.length_beats);
            let start_at = (clip.song_to_content_beat(beat), value_at(beat));
            let stop_at = (clip.song_to_content_beat(stop), value_at(stop));
            self.edit_song_checked(|song| {
                let Some(ClipContent::Automation(content)) = song.clip_contents.get_mut(&clip.content_id) else {
                    return false;
                };
                let goes_on = pass
                    .as_mut()
                    .filter(|p| p.clip == clip.id && (p.at - start_at.0).abs() < SAME_BEAT)
                    .is_some_and(|p| p.advance(content, range, stop_at));
                if !goes_on {
                    let opens = beat - clip.start_beat < SAME_BEAT;
                    let mut fresh =
                        RecordingPass::start(clip.id, content, (range, in_steps), start_at, rest, opens);
                    fresh.advance(content, range, stop_at);
                    *pass = Some(fresh);
                }
                true
            });
            beat = stop;
        }
    }

    /// 停止中のドラッグ: プレイヘッドの点をその値にする (無ければ足す)。
    fn set_key_at_playhead(&mut self, key: &RecordingKey, rest: f64, (playhead, value): (f64, f64)) {
        let range = self.target_scale(&key.1);
        let Some(clip) = self.recording_clip(key, rest, playhead) else {
            return;
        };
        let at = clip.song_to_content_beat(playhead);
        self.edit_song_checked(|song| {
            let Some(ClipContent::Automation(content)) = song.clip_contents.get_mut(&clip.content_id) else {
                return false;
            };
            let ix = content
                .points
                .iter()
                .rposition(|p| (p.time_beat - at).abs() < SAME_BEAT)
                .unwrap_or_else(|| add_point_on_line(content, range, at));
            content.points[ix].value = value;
            true
        });
    }

    /// `beat` を録る先のクリップ。無ければ作り (Bitwig と同じく、録れば出来る)、レーンが無ければ既定値 `rest` で作り
    /// (内蔵シンセは既定値がつまみの値そのものなので、いまの値で。録り終えたら `rest` へ戻る)、止めてあるレーンは有効に
    /// する。束縛先が居ない対象は `None`。
    pub(crate) fn recording_clip(&mut self, key: &RecordingKey, rest: f64, beat: f64) -> Option<AutomationClip> {
        let target = &key.1;
        let (owner, lane) = self.recording_lane(key)?;
        // 計算の誤差で開いただけの隙間 (並んだクリップの境目) は、次のクリップの頭とみなす。
        let clip = lane.and_then(|l| l.clip_at(beat).or_else(|| l.clip_at(beat + SAME_BEAT))).cloned();
        let (from, to) = lane.map_or((0.0, f64::INFINITY), |l| l.gap_at(beat));
        if lane.is_some_and(|l| !l.enabled) {
            self.edit_song_checked(|song| {
                let lane = song.param_stores_mut(owner).and_then(|(lanes, _)| lanes.iter_mut().find(|l| l.target == *target));
                lane.map(|l| l.enabled = true).is_some()
            });
        }
        if clip.is_some() {
            return clip;
        }
        // 束縛先が解決しないレーンを積むと、enforce が同じ編集の中で消し、空の undo step と孤児の content だけが残る。
        // 規則は enforce と同じ (`param_target_resolves`)。
        let song = self.cur.song_doc.song();
        if !song.param_target_resolves(target, owner) {
            return None;
        }
        // 頭は拍に揃える。終わりは次のクリップの頭、無ければ曲の終わり。
        let start_beat = beat.floor().max(from);
        let own = matches!(target, AutomationTarget::PluginParam { device_id, .. }
            if self.cur.song_doc.plugin_by_id(*device_id).is_some_and(|p| p.song_owns_param_values()));
        let default = if own { self.target_plain_value(key.0, target).unwrap_or(rest) } else { rest };
        let end = if to.is_finite() { to } else { common::timing::song_end_beat(song).max(start_beat + 4.0) };
        let made = self.edit_song(|song| {
            if !song.param_stores(owner)?.0.iter().any(|l| l.target == *target) {
                song.push_lane(owner, AutomationLane::new(target.clone(), default))?;
            }
            let content_id = song.alloc_content(ClipContent::Automation(AutomationContent::default()), "Rec".into());
            let lane = song.param_stores_mut(owner)?.0.iter_mut().find(|l| l.target == *target)?;
            let clip = AutomationClip { start_beat, length_beats: end - start_beat, content_id, ..AutomationClip::default() };
            let id = lane.place_clip(clip);
            lane.clip_by_id(id).cloned()
        })?;
        // 録音が開いたのであって、手で開いたのではない (カメラは外れない)。
        self.edit_look_everywhere(|look| look.expand_automation(owner));
        made
    }

    /// 隠してあるレーン (`Alt+A` / 外部プラグインの値を持つだけのもの) へ録ったら、出す。
    fn show_recorded_lane(&mut self, key: &RecordingKey) {
        let Some((track, Some(lane))) = self.recording_lane(key) else {
            return;
        };
        let lane = AutomationLaneKey { track, lane: lane.id };
        if self.cur.view.look.hidden_automation_lanes.contains(&lane) {
            self.edit_look_everywhere(|look| {
                look.hidden_automation_lanes.remove(&lane);
                look.expand_automation(track);
            });
        }
    }

    /// いまレーンへ書いているパラメータと、その値。この間、engine も画面もレーンの線でなくこの値を使う。
    pub(crate) fn values_being_recorded(&self) -> HashMap<RecordingKey, f64> {
        if !self.cur.transport.song_advances() {
            return HashMap::new();
        }
        let recordings = &self.cur.recording.param_recordings;
        recordings.iter().filter_map(|(key, r)| Some((key.clone(), self.moved_value(key, r)?))).collect()
    }

    pub(crate) fn currently_recording_lanes(&self) -> HashSet<RecordingKey> {
        self.values_being_recorded().into_keys().collect()
    }

    /// [`Self::currently_recording_lanes`] が前に送った集合と違えば engine へ送る。
    fn sync_recording_lanes_with_audio(&mut self) {
        let next = self.currently_recording_lanes();
        if next == self.cur.recording.last_sent_recording_lanes {
            return;
        }
        // 録り終えたレーンは次の buffer から線で鳴る。その線 (いま打った点) を先に届ける。
        self.flush_song_sync();
        self.send_audio(AudioCommand::SetRecordingLanes {
            project: self.pk(),
            lanes: next.iter().cloned().collect(),
        });
        self.cur.recording.last_sent_recording_lanes = next;
    }
}

/// 回転が値域の端 (±180°、同じ向き) をまたいだなら、またぐ拍と、そこへ着く端の値。近い方へ回ったとみなす。
fn turn_past_the_edge(target: &AutomationTarget, from: (f64, f64), to: (f64, f64)) -> Option<(f64, f64)> {
    use std::f64::consts::PI;
    if target_range(target, None) != ROTATION || (to.1 - from.1).abs() <= PI {
        return None;
    }
    let edge = if from.1 > to.1 { PI } else { -PI };
    let (left, right) = ((edge - from.1).abs(), (to.1 + edge).abs());
    let w = if left + right > 0.0 { left / (left + right) } else { 1.0 };
    Some((from.0 + (to.0 - from.0) * w, edge))
}

#[cfg(test)]
mod tests {
    use common::automation::lane_value_at;
    use common::model::{Clip, ImageBuiltinParam, ImageContent, ImageEvent, LoopRegion, NativeKind, TrackBuiltinParam};

    use super::*;
    use crate::app::AppEvent;

    /// 録った線と動きの、高さ (0..=1) の差として許す幅。
    const CLOSE: f64 = TOLERANCE + 5e-4;

    fn volume() -> AutomationTarget {
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume)
    }

    /// 音量のフェーダーの高さ (0..=1) → 値。
    fn at_height(norm: f64) -> f64 {
        common::fader::frac_to_amp(norm)
    }

    fn fader(app: &mut AppData, held: bool) {
        let (surface, track_id) = (ParamSurface::MixerStrip, app.cur.song_doc.song().tracks[0].id);
        app.handle_event(if held {
            AppEvent::ParamGestureBegin { surface, track_id, target: volume() }
        } else {
            AppEvent::ParamGestureEnd { surface, track_id, target: volume() }
        });
    }

    /// 再生中に、1 トラック目の音量のフェーダーを掴んだ所。
    fn holding_the_fader(mode: RecordingMode) -> AppData {
        let mut app = crate::test_support::headless_app();
        app.cur.recording.recording_mode = mode;
        app.cur.transport.is_playing = true;
        fader(&mut app, true);
        app
    }

    /// 1/30 秒 (120 BPM) ごとの刻みで `from` 拍から `to` 拍まで再生しながら、フェーダーを高さ `motion(拍)` に動かす。
    fn play(app: &mut AppData, (from, to): (f64, f64), motion: impl Fn(f64) -> f64) {
        let track = app.cur.song_doc.song().tracks[0].id;
        let ticks = ((to - from) * 15.0).round() as u32;
        for i in 0..=ticks {
            let beat = from + (to - from) * f64::from(i) / f64::from(ticks);
            app.handle_event(AppEvent::SetTrackVolume { track, amp: at_height(motion(beat)) as f32 });
            app.record_automation_tick(beat);
        }
    }

    fn lane(app: &AppData) -> &AutomationLane {
        app.cur.song_doc.song().tracks[0].automation_lanes.iter().find(|l| l.target == volume()).expect("レーン")
    }

    /// ランチャーが握ったレーンへ録ると、書き始めにアレンジへ返る (掴んだだけでは返らない)。録っている間に人が変えた分は戻さない。
    #[test]
    fn 録り始めたレーンはアレンジへ返る() {
        use common::model::RowPlayback;
        let mut app = holding_the_fader(RecordingMode::Touch);
        let track = app.cur.song_doc.song().tracks[0].id;
        let launch = |app: &mut AppData, launcher| {
            app.edit_song(|song| {
                let lanes = &mut song.tracks[0].automation_lanes;
                if lanes.iter().all(|l| l.target != volume()) {
                    song.push_lane(track, AutomationLane::new(volume(), at_height(0.5))).unwrap();
                }
                let lane = song.tracks[0].automation_lanes.iter_mut().find(|l| l.target == volume()).unwrap();
                lane.launcher = launcher;
            });
        };
        launch(&mut app, RowPlayback::LauncherStopped);
        app.record_automation_tick(0.5);
        app.record_automation_tick(1.0);
        assert_eq!(lane(&app).launcher, RowPlayback::LauncherStopped, "まだ動かしていない");
        play(&mut app, (1.0, 2.0), |b| 0.5 + (b - 1.0) * 0.3);
        assert_eq!(lane(&app).launcher, RowPlayback::Arranger);
        launch(&mut app, RowPlayback::LauncherStopped);
        app.recordings_follow_seek(0.0);
        play(&mut app, (0.0, 1.0), |b| 0.8 - b * 0.3);
        assert_eq!(lane(&app).launcher, RowPlayback::LauncherStopped, "録っている間に人が変えた");
    }

    /// カウントインの間につまみを動かしても、レーンは作らず、書かず、アレンジへ返さない。明けてから動かした分は録る。
    #[test]
    fn カウントインの間は書かない() {
        use common::model::RowPlayback;
        for (mode, has_lane) in [RecordingMode::Touch, RecordingMode::Latch].into_iter().flat_map(|m| [(m, false), (m, true)]) {
            let mut app = holding_the_fader(mode);
            let track = app.cur.song_doc.song().tracks[0].id;
            if has_lane {
                app.edit_song(|song| {
                    let lane = AutomationLane { launcher: RowPlayback::LauncherStopped, ..AutomationLane::new(volume(), at_height(0.5)) };
                    song.push_lane(track, lane).unwrap();
                });
            }
            let lanes = app.cur.song_doc.song().tracks[0].automation_lanes.clone();
            app.cur.transport.preroll_remaining = 48_000;
            for i in 0..10 {
                app.handle_event(AppEvent::SetTrackVolume { track, amp: at_height(0.5 + f64::from(i) * 0.03) as f32 });
                app.record_automation_tick(0.0);
            }
            fader(&mut app, false);
            app.record_automation_tick(0.0);
            assert_eq!(app.cur.song_doc.song().tracks[0].automation_lanes, lanes, "{mode:?} / レーン {has_lane}");
            app.cur.transport.preroll_remaining = 0;
            fader(&mut app, true);
            app.record_automation_tick(0.0);
            play(&mut app, (0.0, 1.0), |b| 0.3 + b * 0.3);
            assert_eq!(lane(&app).launcher, RowPlayback::Arranger, "{mode:?} / レーン {has_lane}: 明けたら録る");
            assert_eq!(lane(&app).clips.len(), 1);
        }
    }

    /// カウントインの間に動かして握ったまま録音が始まったら、その値で曲の頭から録る。明ける前に離したものは録らない。
    #[test]
    fn カウントインの間に動かして握ったままなら曲の頭から録る() {
        for (mode, released) in [RecordingMode::Touch, RecordingMode::Latch].into_iter().flat_map(|m| [(m, false), (m, true)]) {
            let mut app = holding_the_fader(mode);
            with_volume_lane(&mut app, &[(0.0, 16.0)], &[(0.0, 0.5, AutomationCurve::Hold)]);
            let track = app.cur.song_doc.song().tracks[0].id;
            app.cur.transport.preroll_remaining = 48_000;
            app.record_automation_tick(0.0);
            app.handle_event(AppEvent::SetTrackVolume { track, amp: at_height(0.8) as f32 });
            app.record_automation_tick(0.0);
            assert!(app.currently_recording_lanes().is_empty(), "まだ書いていない");
            if released {
                fader(&mut app, false);
            }
            app.cur.transport.preroll_remaining = 0;
            (0..=15).for_each(|i| app.record_automation_tick(f64::from(i) / 15.0));
            let want = if released { 0.5 } else { 0.8 };
            for beat in near(0.0..0.9) {
                assert!((plays(&app, beat) - want).abs() < 0.01, "{mode:?} / 離した {released}: {beat} 拍で {}", plays(&app, beat));
            }
        }
    }

    /// 録った線の `beat` での高さ。
    fn plays(app: &AppData, beat: f64) -> f64 {
        common::fader::amp_to_frac(lane_value_at(lane(app), &app.cur.song_doc.song().clip_contents, beat))
    }

    fn points(app: &AppData) -> Vec<AutomationPoint> {
        let contents = &app.cur.song_doc.song().clip_contents;
        lane(app).clips.iter().flat_map(|c| contents[&c.content_id].automation_points().expect("点").to_vec()).collect()
    }

    fn near(range: std::ops::Range<f64>) -> impl Iterator<Item = f64> {
        let steps = ((range.end - range.start) * 40.0) as u32;
        (0..steps).map(move |i| range.start + f64::from(i) / 40.0)
    }

    /// `clips` (曲の拍の頭と長さ) を持つ音量のレーン。どのクリップも `points` (拍、高さ、形) を持つ別々の中身。
    fn with_volume_lane(app: &mut AppData, clips: &[(f64, f64)], points: &[(f64, f64, AutomationCurve)]) {
        app.edit_song(|song| {
            let mut lane = AutomationLane::new(volume(), 1.0);
            for &(start_beat, length_beats) in clips {
                let mut content = AutomationContent::default();
                for &(time_beat, height, curve) in points {
                    let id = content.alloc_point_id();
                    content.points.push(AutomationPoint { id, time_beat, value: at_height(height), curve });
                }
                let content_id = song.alloc_content(ClipContent::Automation(content), String::new());
                let id = lane.alloc_clip_id();
                lane.clips.push(AutomationClip { id, start_beat, length_beats, content_id, ..AutomationClip::default() });
            }
            let track = song.tracks[0].id;
            song.push_lane(track, lane);
        });
    }

    /// 0.9 から 0.1 へ下がる 16 拍の線を、`mode` で再生しながら 2 拍目から 4 拍目まで高さ 0.5 に動かし、手を止めて離した所。
    /// 動かす前の線 ([`heights`]) も返す。
    fn a_flat_take_over_a_slope(mode: RecordingMode) -> (AppData, Vec<f64>) {
        let mut app = crate::test_support::headless_app();
        let slope = [(0.0, 0.9, AutomationCurve::Linear), (16.0, 0.1, AutomationCurve::Linear)];
        with_volume_lane(&mut app, &[(0.0, 16.0)], &slope);
        let before = heights(&app);
        app.cur.recording.recording_mode = mode;
        app.cur.transport.is_playing = true;
        fader(&mut app, true);
        app.record_automation_tick(2.0);
        play(&mut app, (2.0, 4.0), |_| 0.5);
        fader(&mut app, false);
        (app, before)
    }

    /// 刻みだけを進める (つまみには触らない)。
    fn run(app: &mut AppData, (from, to): (f64, f64)) {
        let ticks = ((to - from) * 15.0).round() as u32;
        for i in 1..=ticks {
            app.record_automation_tick(from + (to - from) * f64::from(i) / f64::from(ticks));
        }
    }

    fn heights(app: &AppData) -> Vec<f64> {
        near(0.0..16.0).map(|beat| plays(app, beat)).collect()
    }

    /// `now` が、`taken` の中では高さ 0.5、ほかでは `before` のままか。
    fn assert_taken(now: &[f64], before: &[f64], taken: impl Fn(f64) -> bool, case: &str) {
        for (beat, (now, was)) in near(0.0..16.0).zip(now.iter().zip(before)) {
            let want = if taken(beat) { 0.5 } else { *was };
            assert!((now - want).abs() < 1e-6, "{case}: {beat} 拍は {want} のはずが {now}");
        }
    }

    /// ゆっくり曲がる動きも、間引きで直線に潰れない: 録った線は、動かした値からどこでも許容差しか離れない。
    #[test]
    fn the_recorded_line_follows_the_motion() {
        let motion = |beat: f64| 0.5 + 0.3 * (beat * 0.8).sin();
        let mut app = holding_the_fader(RecordingMode::Touch);
        play(&mut app, (0.0, 12.0), motion);
        for beat in near(0.2..12.0) {
            assert!((plays(&app, beat) - motion(beat)).abs() < CLOSE, "{beat} 拍: {} ≠ {}", plays(&app, beat), motion(beat));
        }
        let points = points(&app);
        assert!(points.len() < 60, "180 刻みが {} 点", points.len());
        let mut ids: Vec<u32> = points.iter().map(|p| p.id).collect();
        ids.sort_unstable();
        ids.dedup();
        assert!(ids.len() == points.len() && ids[0] != 0, "点の id は重ならない: {ids:?}");
    }

    /// 通った所だけが録った値に替わり、通っていない所の線 (曲がった区間の途中でも) は元のまま。
    #[test]
    fn only_the_passed_part_is_rewritten() {
        use AutomationCurve::{Arc, Linear, SCurve};
        let line = [
            (0.0, 0.1, Linear),
            (4.0, 0.9, Arc { bend: 3.0 }),
            (8.0, 0.2, SCurve { bend: 2.0 }),
            (12.0, 0.75, Linear),
        ];
        for (from, to) in [(5.0, 7.0), (1.5, 11.0), (4.0, 8.0), (0.0, 3.0)] {
            let mut app = crate::test_support::headless_app();
            with_volume_lane(&mut app, &[(0.0, 16.0)], &line);
            let before: Vec<(f64, f64)> = near(0.0..16.0).map(|b| (b, plays(&app, b))).collect();
            app.cur.recording.recording_mode = RecordingMode::Touch;
            app.cur.transport.is_playing = true;
            fader(&mut app, true);
            // 1 刻み目で動き始める。
            let motion = |beat: f64| 0.45 + 0.05 * (beat - from);
            app.record_automation_tick(from);
            play(&mut app, (from, to), motion);
            fader(&mut app, false);
            for (beat, was) in before {
                let now = plays(&app, beat);
                if beat < from || beat >= to {
                    assert!((now - was).abs() < 1e-6, "{from}..{to}: {beat} 拍の線が {was} → {now}");
                } else {
                    assert!((now - motion(beat)).abs() < CLOSE, "{from}..{to}: {beat} 拍は {} のはずが {now}", motion(beat));
                }
            }
            assert!(points(&app).len() <= line.len() + 5, "{from}..{to}: 余計な点が残る: {:?}", points(&app));
        }
    }

    /// Latch の途中で Read にして聞いた所の線は、Latch に戻しても変わらない。
    #[test]
    fn a_pause_in_read_leaves_the_line_alone() {
        let mut app = crate::test_support::headless_app();
        with_volume_lane(&mut app, &[(0.0, 32.0)], &[(0.0, 0.1, AutomationCurve::Linear), (32.0, 0.9, AutomationCurve::Linear)]);
        app.cur.recording.recording_mode = RecordingMode::Latch;
        app.cur.transport.is_playing = true;
        fader(&mut app, true);
        play(&mut app, (0.0, 8.0), |beat| 0.5 - beat * 0.025);
        app.handle_event(AppEvent::SetRecordingMode(RecordingMode::Read));
        // 8 秒ぶん聞いたことにする (画面が固まっていた間のぶんは、経過時間で見込む)。
        for p in app.cur.recording.param_recordings.values_mut() {
            p.seen = Instant::now().checked_sub(Duration::from_secs(8)).expect("起動から 8 秒は経っている");
        }
        let before: Vec<(f64, f64)> = near(8.1..32.0).map(|b| (b, plays(&app, b))).collect();
        app.handle_event(AppEvent::SetRecordingMode(RecordingMode::Latch));
        app.record_automation_tick(24.0);
        app.record_automation_tick(24.1);
        for (beat, was) in before {
            assert!((plays(&app, beat) - was).abs() < 1e-9, "{beat} 拍の線が {was} → {}", plays(&app, beat));
        }
        play(&mut app, (25.0, 26.0), |beat| beat * 0.01);
        assert!((plays(&app, 25.5) - 0.255).abs() < CLOSE, "動かせばまた録れる: {}", plays(&app, 25.5));
    }

    /// ループの 2 周目も録れ、触っている間は前の周を上書きする。範囲を決めていなければ、クリップのある所を回る。
    #[test]
    fn a_loop_records_every_round() {
        for (start_beat, end_beat) in [(2.0, 6.0), (0.0, 0.0)] {
            let mut app = holding_the_fader(RecordingMode::Latch);
            app.edit_song(|song| {
                let content_id = song.alloc_content(ClipContent::Midi(common::model::MidiContent::default()), String::new());
                song.length_beats = 32.0;
                song.tracks[0].clips = vec![Clip { id: 1, start_beat: 2.0, length_beats: 4.0, content_id, ..Clip::default() }];
            });
            app.cur.transport.loop_region = LoopRegion { enabled: true, start_beat, end_beat };
            play(&mut app, (0.0, 5.9), |beat| 0.25 + beat * 0.05);
            play(&mut app, (2.05, 4.0), |beat| 0.9 - beat * 0.1);
            for beat in near(0.2..6.0) {
                // 折り返しの刻みは、終わりの手前から頭まで直前の値と今の値をつなぐ。
                let want = if (2.0..4.0).contains(&beat) { 0.9 - beat * 0.1 } else { 0.25 + beat * 0.05 };
                if (2.05..5.9).contains(&beat) || beat < 2.0 {
                    assert!((plays(&app, beat) - want).abs() < CLOSE, "{beat} 拍: {} ≠ {want}", plays(&app, beat));
                }
            }
        }
    }

    /// 掴んだだけでは何も書かず、画面もレーンの値のまま。動かした後は、離す (Touch) / 止める (Latch) まで書く。
    #[test]
    fn nothing_is_written_until_the_knob_moves() {
        for (mode, keeps) in [(RecordingMode::Touch, false), (RecordingMode::Latch, true)] {
            let mut app = holding_the_fader(mode);
            app.cur.song_doc.mark_saved();
            let still = common::fader::amp_to_frac(app.cur.song_doc.song().tracks[0].volume.into());
            let key = (app.cur.song_doc.song().tracks[0].id, volume());
            play(&mut app, (0.0, 2.0), |_| still);
            assert!(app.cur.song_doc.song().tracks[0].automation_lanes.is_empty() && !app.cur.song_doc.is_dirty());
            assert!(app.currently_recording_lanes().is_empty());

            app.handle_event(AppEvent::SetTrackVolume { track: key.0, amp: at_height(0.25) as f32 });
            assert!(app.currently_recording_lanes().contains(&key), "動かした瞬間からつまみの値を見せる");
            play(&mut app, (2.0, 4.0), |_| 0.25);
            fader(&mut app, false);
            assert_eq!(app.currently_recording_lanes().contains(&key), keeps, "{mode:?}");
            app.record_automation_tick(4.2);
            let last = points(&app).last().expect("録った点").time_beat;
            assert_eq!(last > 2.1, keeps, "{mode:?}: クリップは 2 拍目から: {last}");
        }
    }

    /// 1 トラック目に FM4 を挿す。
    fn with_fm4(app: &mut AppData) -> u64 {
        use common::model::{Device, PluginInstance};
        let device_id = app
            .edit_song(|song| {
                let format = common::plugin_format::PluginFormat::Builtin;
                let mut fm4 = PluginInstance::new(common::plugin_db::BUILTIN_ID_FM4.into(), format);
                fm4.id = song.alloc_device_id();
                let id = fm4.id;
                song.tracks[0].devices.insert(0, Device::Plugin(fm4));
                id
            })
            .expect("FM4");
        app.cur.pipc.plugin_params.insert(device_id, common::fm4::param_infos());
        device_id
    }

    /// FM4 の音程を掴んで録る準備。`line` = 初めから全体に平らな線があるなら、その値。
    fn holding_the_pitch(mode: RecordingMode, line: Option<f64>) -> (AppData, u64, impl Fn(&mut AppData, bool)) {
        let mut app = crate::test_support::headless_app();
        let track_id = app.cur.song_doc.song().tracks[0].id;
        let device_id = with_fm4(&mut app);
        let target = AutomationTarget::PluginParam { device_id, param_id: common::fm4::PITCH, legacy_device_index: None };
        if let Some(value) = line {
            app.edit_song(|song| {
                let content = AutomationContent::from_points([(0.0, value, AutomationCurve::Linear)]);
                let content_id = song.alloc_content(ClipContent::Automation(content), String::new());
                let mut lane = AutomationLane::new(target.clone(), 0.0);
                lane.place_clip(AutomationClip { length_beats: 16.0, content_id, ..AutomationClip::default() });
                song.push_lane(track_id, lane)
            });
        }
        app.cur.recording.recording_mode = mode;
        app.cur.transport.is_playing = true;
        let hold = move |app: &mut AppData, held: bool| {
            let (surface, target) = (ParamSurface::DeviceWindow, target.clone());
            app.handle_event(if held {
                AppEvent::ParamGestureBegin { surface, track_id, target }
            } else {
                AppEvent::ParamGestureEnd { surface, track_id, target }
            });
        };
        run(&mut app, (2.0, 4.0));
        hold(&mut app, true);
        (app, device_id, hold)
    }

    fn pitch_plays(app: &AppData, beat: f64) -> f64 {
        let song = app.cur.song_doc.song();
        let lanes = &song.tracks[0].automation_lanes;
        let lane = lanes.iter().find(|l| matches!(l.target, AutomationTarget::PluginParam { .. })).expect("レーン");
        lane_value_at(lane, &song.clip_contents, beat)
    }

    /// 置いてあった値 (0) へ戻す動きも、鳴っている線 (2) から見れば動きなので録る。線と同じ値が届いただけなら録らない。
    #[test]
    fn a_move_to_the_stored_value_is_recorded() {
        for value in [0.0, 2.0] {
            let (mut app, device_id, hold) = holding_the_pitch(RecordingMode::Touch, Some(2.0));
            if value == 2.0 {
                hold(&mut app, false);
                app.set_plugin_param(device_id, common::fm4::PITCH, 2.0);
                hold(&mut app, true);
            }
            app.set_plugin_param(device_id, common::fm4::PITCH, value);
            assert_eq!(app.currently_recording_lanes().is_empty(), value == 2.0, "{value}");
            run(&mut app, (4.0, 6.0));
            hold(&mut app, false);
            let now = [3.5, 5.0, 7.0].map(|beat| pitch_plays(&app, beat));
            assert_eq!(now, [2.0, value, 2.0]);
        }
    }

    /// さっと回して 1 刻みのうちに離しても、Latch は回した値を止めるまで録る。止めたら、録っていない所は元の値。
    #[test]
    fn a_quick_flick_holds_its_value() {
        let (mut app, device_id, hold) = holding_the_pitch(RecordingMode::Latch, None);
        app.set_plugin_param(device_id, common::fm4::PITCH, 12.0);
        app.record_automation_tick(4.0 + 1.0 / 15.0);
        hold(&mut app, false);
        run(&mut app, (4.0 + 2.0 / 15.0, 6.0));
        app.stop();
        assert_eq!([3.5, 4.3, 5.9, 90.0].map(|beat| pitch_plays(&app, beat)), [0.0, 12.0, 12.0, 0.0]);
    }

    /// 録っている途中で書き出しや Bounce を始めても、録り終えて元の値へ戻してから曲を締める。
    #[test]
    fn an_export_ends_the_take_first() {
        let opts = crate::state::transport::VideoExportOpts { resolution: (64, 64), framerate: 30.0, screen: false };
        let dir = tempfile::tempdir().expect("tempdir");
        for what in ["WAV", "動画", "Bounce"] {
            let (mut app, device_id, hold) = holding_the_pitch(RecordingMode::Latch, None);
            let track_id = app.cur.song_doc.song().tracks[0].id;
            app.cur.song_doc.file_path = Some(dir.path().join("proj.daw"));
            let clip_id = app.edit_song(|song| {
                let content_id = song.alloc_content(ClipContent::Midi(common::model::MidiContent::default()), String::new());
                song.place_clip(track_id, common::model::Clip { length_beats: 4.0, content_id, ..Default::default() })
            });
            app.set_plugin_param(device_id, common::fm4::PITCH, 12.0);
            hold(&mut app, false);
            run(&mut app, (4.0 + 1.0 / 15.0, 6.0));
            match what {
                "WAV" => app.export_wav_to("unused.wav".into(), None),
                "動画" => app.action_begin_export_mp4("unused.mp4".into(), None, opts),
                _ => app.handle_event(AppEvent::BounceClipInPlace(common::model::ClipKey { track_id, clip_id: clip_id.flatten().expect("clip") })),
            }
            assert!(app.offline_render_busy(), "前提: {what} が始まった: {}", app.ui_ephemeral.status_message);
            assert_eq!([3.5, 5.0].map(|beat| pitch_plays(&app, beat)), [0.0, 12.0], "{what}");
            // 残っていると、フレーム末に曲全体を送り直して、焼いている曲を上書きする。
            assert_eq!(app.cur.song_doc.sync_epoch(), app.cur.pipc.last_synced_epoch, "{what}: 送り残した編集");
        }
    }

    /// レーンの無い絵を動かしても、離した後も続いている録音は、絵の移動の undo step に入らない。
    #[test]
    fn a_drag_without_lanes_leaves_the_running_take_alone() {
        let y = AutomationTarget::ImageBuiltin(ImageBuiltinParam::Y);
        let mut app = holding_the_fader(RecordingMode::Latch);
        let clip = with_image(&mut app, 0.0, ImageEvent { x: 0.2, ..ImageEvent::default() }, &y);
        app.edit_song(|song| song.tracks[0].automation_lanes.retain(|l| l.target != y));
        play(&mut app, (0.0, 1.0), |beat| 0.3 + beat * 0.1);
        fader(&mut app, false);
        app.select_clip(clip, false);
        app.handle_event(AppEvent::BeginImagePiPDrag);
        app.handle_event(AppEvent::SetClipImageParam { target: clip, param: common::model::ImageBuiltinParam::X, value: 0.4 });
        app.handle_event(AppEvent::EndImagePiPDrag);
        run(&mut app, (1.0, 3.0));
        app.stop();
        app.handle_event(AppEvent::Undo);
        let x = app.picture_clip_value(clip.track_id, clip.clip_id, &AutomationTarget::ImageBuiltin(ImageBuiltinParam::X));
        assert_eq!(x, Some(f64::from(0.4_f32)), "取り消したのは、移動の後の録音だけ");
    }

    /// 録っていない所 (録り始める前・離した後・止めた後) は、動かす前と同じ値で鳴る。レーンが無かったときも、空のレーンが
    /// あったときも、つまみを回すとレーンの既定値まで動く内蔵シンセでも。
    #[test]
    fn the_rest_keeps_the_value_from_before() {
        use common::fm4::PITCH;
        for (mode, synth, had_lane) in [
            (RecordingMode::Touch, false, false),
            (RecordingMode::Touch, false, true),
            (RecordingMode::Touch, true, false),
            (RecordingMode::Touch, true, true),
            (RecordingMode::Latch, false, false),
            (RecordingMode::Latch, true, true),
        ] {
            let case = format!("{mode:?} synth={synth} had_lane={had_lane}");
            let mut app = crate::test_support::headless_app();
            let track = app.cur.song_doc.song().tracks[0].id;
            let device_id = with_fm4(&mut app);
            let target = if synth {
                AutomationTarget::PluginParam { device_id, param_id: PITCH, legacy_device_index: None }
            } else {
                volume()
            };
            let turn = |app: &mut AppData, value: f64| {
                if synth {
                    app.set_plugin_param(device_id, PITCH, value);
                } else {
                    app.handle_event(AppEvent::SetTrackVolume { track, amp: value as f32 });
                }
            };
            let before = if synth { 3.0 } else { 0.5 };
            let motion = |beat: f64| if synth { beat } else { beat / 10.0 };
            turn(&mut app, before);
            if had_lane {
                app.edit_song(|song| song.push_lane(track, AutomationLane::new(target.clone(), before)));
            }
            app.cur.recording.recording_mode = mode;
            app.cur.transport.is_playing = true;
            let surface = ParamSurface::Rack;
            app.handle_event(AppEvent::ParamGestureBegin { surface, track_id: track, target: target.clone() });
            app.record_automation_tick(5.3);
            for i in 0..=30_u32 {
                let beat = 5.4 + f64::from(i) / 15.0;
                turn(&mut app, motion(beat));
                app.record_automation_tick(beat);
            }
            app.handle_event(AppEvent::ParamGestureEnd { surface, track_id: track, target: target.clone() });
            let mut end = 7.4;
            if mode == RecordingMode::Latch {
                app.record_automation_tick(8.0);
                end = 8.0;
                app.cur.transport.is_playing = false;
                app.on_transport_stopped();
            }
            let song = app.cur.song_doc.song();
            let lane = song.tracks[0].automation_lanes.iter().find(|l| l.target == target).expect("レーン");
            let plays = |beat: f64| lane_value_at(lane, &song.clip_contents, beat);
            for beat in [0.0, 4.9, 5.1, 5.35, end + 0.01, end + 1.0, 500.0] {
                assert!((plays(beat) - before).abs() < 1e-6, "{case}: {beat} 拍は {before} のはずが {}", plays(beat));
            }
            assert!((plays(6.5) - motion(6.5)).abs() < 0.2, "{case}: 録った所 {}", plays(6.5));
            if synth {
                assert_eq!(app.target_plain_value(track, &target), Some(before), "{case}: つまみも動かす前へ戻る");
            }
            app.handle_event(AppEvent::Undo);
            if mode == RecordingMode::Touch {
                let lanes = &app.cur.song_doc.song().tracks[0].automation_lanes;
                assert_eq!((lanes.len(), lanes.iter().all(|l| l.clips.is_empty())), (usize::from(had_lane), true), "{case}");
                assert_eq!(app.target_plain_value(track, &target), Some(f64::from(before as f32)), "{case}: Undo");
            }
        }
    }

    /// 1 回の録音 (つまみの値・作ったレーン・打った点) は Undo 1 回で全部戻る。
    #[test]
    fn one_undo_takes_the_whole_take_back() {
        let mut app = crate::test_support::headless_app();
        let before = app.cur.song_doc.song().tracks[0].volume;
        app.cur.recording.recording_mode = RecordingMode::Touch;
        app.cur.transport.is_playing = true;
        fader(&mut app, true);
        play(&mut app, (0.0, 3.0), |beat| 0.1 + beat * 0.15);
        fader(&mut app, false);
        assert!(points(&app).len() >= 2);
        app.handle_event(AppEvent::Undo);
        let track = &app.cur.song_doc.song().tracks[0];
        assert_eq!((track.volume, track.automation_lanes.len()), (before, 0));
    }

    /// 離した後も続いている録音 (Latch) を Undo すると、録音が丸ごと戻り、そこで録り終える (戻した線をまた上書きしない)。
    /// Redo すれば録ったものが戻る。
    #[test]
    fn undo_takes_a_running_take_back_and_ends_it() {
        let (mut app, before) = a_flat_take_over_a_slope(RecordingMode::Latch);
        run(&mut app, (4.0, 6.0));
        let taken = heights(&app);
        assert_taken(&taken, &before, |beat| (2.0..6.0).contains(&beat), "録った線");
        app.handle_event(AppEvent::Undo);
        assert_eq!(app.cur.song_doc.song().tracks[0].volume, 1.0);
        run(&mut app, (6.0, 7.0));
        assert_eq!(heights(&app), before);
        assert!(app.currently_recording_lanes().is_empty());
        app.handle_event(AppEvent::Redo);
        assert_eq!(heights(&app), taken);
    }

    /// 録っている最中の頭出し: 飛ばした所の線は元のままで、着いた所から続ける。engine が着く前に届いた前の位置の刻みは
    /// 使わない。ループの終わりの手前から頭へ戻したときも、鳴っていない残りを書かない。
    #[test]
    fn a_seek_leaves_the_skipped_part_alone() {
        for (to, looped) in [(4.5, false), (10.0, false), (2.0, true)] {
            let (mut app, before) = a_flat_take_over_a_slope(RecordingMode::Latch);
            app.cur.transport.loop_region = LoopRegion { enabled: looped, start_beat: 2.0, end_beat: 4.5 };
            app.seek_playhead_to(to);
            app.record_automation_tick(4.06);
            run(&mut app, (to, to + 1.0));
            let taken = |beat: f64| (2.0..4.0).contains(&beat) || (to..to + 1.0).contains(&beat);
            assert_taken(&heights(&app), &before, taken, &format!("{to} 拍へ"));
        }
    }

    /// 離した後も続いている録音 (Latch) は、レーンを止める・消す・書いていたクリップを消すと終わる。勝手に戻さない。
    #[test]
    fn taking_the_lane_away_ends_the_take() {
        for case in ["止める", "消す", "クリップを消す"] {
            let (mut app, _) = a_flat_take_over_a_slope(RecordingMode::Latch);
            let track = app.cur.song_doc.song().tracks[0].id;
            let (lane_id, clip) = (lane(&app).id, lane(&app).clips[0].id);
            match case {
                "止める" => app.set_lane_enabled(track, lane_id, false),
                "消す" => app.delete_lane(track, lane_id),
                _ => {
                    let key = common::model::AutomationClipKey { track, lane: lane_id, clip };
                    app.handle_event(AppEvent::DeleteAutomationClips { keys: vec![key] });
                }
            }
            let left = app.cur.song_doc.song().tracks[0].automation_lanes.clone();
            run(&mut app, (4.0, 6.0));
            assert_eq!(app.cur.song_doc.song().tracks[0].automation_lanes, left, "{case}");
            assert!(app.currently_recording_lanes().is_empty(), "{case}");
            // もう一度掴んで動かせば、また録れる。
            fader(&mut app, true);
            app.record_automation_tick(6.0);
            play(&mut app, (6.0, 8.0), |_| 0.3);
            assert!((plays(&app, 7.0) - 0.3).abs() < 1e-6 && lane(&app).enabled, "{case}");
        }
    }

    /// 隠してあるレーンへ録ると、出てくる。
    #[test]
    fn recording_shows_a_hidden_lane() {
        let mut app = crate::test_support::headless_app();
        with_volume_lane(&mut app, &[(0.0, 16.0)], &[(0.0, 0.9, AutomationCurve::Linear)]);
        let key = AutomationLaneKey { track: app.cur.song_doc.song().tracks[0].id, lane: lane(&app).id };
        app.hide_value_lane(key.track, key.lane);
        app.cur.recording.recording_mode = RecordingMode::Touch;
        app.cur.transport.is_playing = true;
        fader(&mut app, true);
        run(&mut app, (0.0, 1.0));
        assert!(app.cur.view.look.hidden_automation_lanes.contains(&key), "掴んだだけでは出さない");
        play(&mut app, (1.0, 2.0), |_| 0.4);
        assert!(!app.cur.view.look.hidden_automation_lanes.contains(&key));
        assert!(app.cur.view.look.expanded_automation_tracks.contains(&key.track));
    }

    /// わずかな動きでも、通っていない所の線は元のまま: テンポを 120 から 120.9 にしても、離した後は 120 へ戻る。
    #[test]
    fn a_small_move_leaves_the_rest_alone() {
        use common::model::MASTER_TRACK_ID;
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            let content = AutomationContent::from_points([(0.0, 120.0, AutomationCurve::Linear)]);
            let content_id = song.alloc_content(ClipContent::Automation(content), String::new());
            let mut lane = AutomationLane::new(AutomationTarget::SongTempo, 120.0);
            lane.place_clip(AutomationClip { length_beats: 64.0, content_id, ..AutomationClip::default() });
            song.push_lane(MASTER_TRACK_ID, lane);
        });
        app.cur.recording.recording_mode = RecordingMode::Touch;
        app.cur.transport.is_playing = true;
        let (surface, track_id, target) = (ParamSurface::Transport, MASTER_TRACK_ID, AutomationTarget::SongTempo);
        app.handle_event(AppEvent::ParamGestureBegin { surface, track_id, target: target.clone() });
        run(&mut app, (31.0, 32.0));
        app.edit_song(|song| song.bpm = 120.9);
        run(&mut app, (32.0, 34.0));
        app.handle_event(AppEvent::ParamGestureEnd { surface, track_id, target });
        let song = app.cur.song_doc.song();
        for beat in near(0.0..64.0) {
            let want = if beat < 32.0 + 1.0 / 15.0 || beat >= 34.0 { 120.0 } else { f64::from(120.9_f32) };
            let now = lane_value_at(&song.song_lanes[0], &song.clip_contents, beat);
            assert!((now - want).abs() < 1e-9, "{beat} 拍: {now} ≠ {want}");
        }
    }

    /// プラグインの窓で、動かして離すまでが 1 刻みの間に済んだ操作 (スイッチ、メニュー) も録れる。値をまだ一度も報告して
    /// いなかったプラグインを、しばらく掴んでから動かしたときも。
    #[test]
    fn a_change_between_two_ticks_is_recorded() {
        use common::model::{Device, PluginInstance};
        use common::protocol::{PluginEvent, PluginParamInfo};
        for (mode, known, line) in [
            (RecordingMode::Touch, true, None),
            (RecordingMode::Touch, false, None),
            (RecordingMode::Latch, true, None),
            (RecordingMode::Latch, false, None),
            // 前に報告した値のまま、レーンの線だけが別の値を鳴らしている。
            (RecordingMode::Touch, true, Some(0.5)),
            (RecordingMode::Latch, true, Some(0.5)),
        ] {
            let mut app = crate::test_support::headless_app();
            let device_id = app
                .edit_song(|song| {
                    let mut plugin = PluginInstance::new("com.example.synth".into(), common::plugin_format::PluginFormat::Clap);
                    plugin.id = song.alloc_device_id();
                    let id = plugin.id;
                    song.tracks[0].devices.insert(0, Device::Plugin(plugin));
                    id
                })
                .expect("plugin");
            let param_id = 7;
            let info = PluginParamInfo {
                id: param_id,
                name: "Knob".into(),
                module: String::new(),
                min_value: 0.0,
                max_value: 1.0,
                default_value: 0.0,
                flags: 0,
            };
            app.cur.pipc.plugin_params.insert(device_id, vec![info]);
            let send = |app: &mut AppData, event: &dyn Fn(common::protocol::DeviceAddr) -> PluginEvent| {
                let event = event(app.dev(device_id));
                app.handle_event(AppEvent::Plugin(event));
            };
            app.cur.recording.recording_mode = mode;
            app.cur.transport.is_playing = true;
            app.cur.transport.playhead_beat = Some(4.0);
            if known {
                let value = if line.is_some() { 0.8 } else { 0.2 };
                send(&mut app, &|device| PluginEvent::PluginParamValueChanged { device, param_id, value });
            }
            let target = AutomationTarget::PluginParam { device_id, param_id, legacy_device_index: None };
            if let Some(value) = line {
                app.edit_song(|song| {
                    let track_id = song.tracks[0].id;
                    song.push_lane(track_id, AutomationLane::new(target.clone(), value))
                });
            }
            app.record_automation_tick(4.0);
            send(&mut app, &|device| PluginEvent::PluginParamTouched { device, param_id, display_name: String::new() });
            app.record_automation_tick(4.0);
            send(&mut app, &|device| PluginEvent::PluginParamValueChanged { device, param_id, value: 0.8 });
            send(&mut app, &|device| PluginEvent::PluginParamGestureEnd { device, param_id });
            run(&mut app, (4.0, 6.0));
            let song = app.cur.song_doc.song();
            let lane = song.tracks[0].automation_lanes.iter().find(|l| l.target == target).expect("録ったレーン");
            let plays = |beat: f64| lane_value_at(lane, &song.clip_contents, beat);
            let rest = line.unwrap_or(if known { 0.2 } else { 0.8 });
            match mode {
                RecordingMode::Touch => assert_eq!((plays(4.005), plays(5.0)), (0.8, rest), "known={known} {line:?}"),
                _ => assert_eq!((plays(5.0), plays(6.1)), (0.8, rest), "known={known} {line:?}"),
            }
        }
    }

    /// クリップの切れ目と隙間をまたいで録る: 隙間には新しいクリップができ、どのクリップも重ならない。計算の誤差で開いただけの
    /// 隙間には作らない。
    #[test]
    fn recording_runs_across_clips_and_gaps() {
        let mut app = crate::test_support::headless_app();
        let just_after = 8.0 + 1.01 + 16.0 * f64::EPSILON;
        let clips = [(0.0, 3.5), (8.0, 1.01), (just_after, 3.0)];
        with_volume_lane(&mut app, &clips, &[(0.0, 0.5, AutomationCurve::Linear)]);
        app.cur.recording.recording_mode = RecordingMode::Touch;
        app.cur.transport.is_playing = true;
        fader(&mut app, true);
        let motion = |beat: f64| 0.05 + beat * 0.075;
        app.record_automation_tick(1.0);
        play(&mut app, (1.0, 10.0), motion);
        for beat in near(1.1..10.0) {
            assert!((plays(&app, beat) - motion(beat)).abs() < CLOSE, "{beat} 拍: {}", plays(&app, beat));
        }
        let mut spans: Vec<(f64, f64)> = lane(&app).clips.iter().map(|c| (c.start_beat, c.length_beats)).collect();
        spans.sort_by(|a, b| a.0.total_cmp(&b.0));
        assert_eq!(spans, [(0.0, 3.5), (3.5, 4.5), (8.0, 1.01), (just_after, 3.0)]);
    }

    /// オン / オフや半音のような段の値は、変えた所で切り替わる段になり、間の値を通らない。止めてあったレーンは録ると
    /// 有効になる。
    #[test]
    fn stepped_values_are_recorded_as_steps() {
        let on = common::model::NativeParamId::On(NativeKind::Comp);
        for (transpose, steps) in [(false, [0_i8, 1, 0, 1]), (true, [0, 7, -5, 12])] {
            let mut app = crate::test_support::headless_app();
            let song = app.cur.song_doc.song();
            let comp = song.builtin_native(song.tracks[0].id, NativeKind::Comp).expect("comp").id;
            let (owner, target) = if transpose {
                (common::model::MASTER_TRACK_ID, AutomationTarget::SongTranspose)
            } else {
                (song.tracks[0].id, AutomationTarget::NativeParam { device_id: comp, param: on })
            };
            let set = |app: &mut AppData, value: i8| {
                if transpose {
                    app.handle_event(AppEvent::SetSongTranspose(value));
                } else {
                    app.edit_song(|song| song.native_by_id_mut(comp).expect("comp").set_param(on, value.into()));
                }
            };
            app.edit_song(|song| {
                song.push_lane(owner, AutomationLane { enabled: false, ..AutomationLane::new(target.clone(), 0.0) })
            });
            app.cur.recording.recording_mode = RecordingMode::Touch;
            app.cur.transport.is_playing = true;
            set(&mut app, steps[0]);
            app.handle_event(AppEvent::ParamGestureBegin { surface: ParamSurface::Rack, track_id: owner, target: target.clone() });
            for i in 0..120_u32 {
                set(&mut app, steps[[15, 60, 90].iter().filter(|turn| i >= **turn).count()]);
                app.record_automation_tick(f64::from(i) / 15.0);
            }
            let song = app.cur.song_doc.song();
            let lane = song.param_stores(owner).expect("持ち主").0.iter().find(|l| l.target == target).expect("レーン");
            assert!(lane.enabled);
            let points = song.clip_contents[&lane.clips[0].content_id].automation_points().expect("点");
            assert!(points.iter().all(|p| p.curve == AutomationCurve::Hold) && points.len() <= 5, "{points:?}");
            for (beat, step) in [(1.2, 1), (3.9, 1), (4.1, 2), (5.9, 2), (6.1, 3)] {
                assert_eq!(lane_value_at(lane, &song.clip_contents, beat), f64::from(steps[step]), "{beat} 拍");
            }
        }
    }

    /// 1 トラック目に、`at` 拍から 4 拍の画像を置き、`target` のレーンを足す。
    fn with_image(app: &mut AppData, at: f64, event: ImageEvent, target: &AutomationTarget) -> common::model::ClipKey {
        let track_id = app.cur.song_doc.song().tracks[0].id;
        let mut clip_id = 0;
        app.edit_song(|song| {
            let event = ImageEvent { event_length_beats: 4.0, ..event };
            let content = ClipContent::Image(ImageContent { events: vec![event] });
            let content_id = song.alloc_content(content, String::new());
            clip_id = song.tracks[0].alloc_clip_id();
            song.tracks[0].clips.push(Clip { id: clip_id, start_beat: at, length_beats: 4.0, content_id, ..Clip::default() });
            song.push_lane(track_id, AutomationLane::new(target.clone(), 0.5));
        });
        common::model::ClipKey { track_id, clip_id }
    }

    /// 離した後も続いている録音 (Latch) は、別の画像を選んでも、掴んだ画像の値を書き続ける。画面は、その間に映るどの画像も
    /// 書いている値の所に出す (再生し直したときと同じ所)。
    #[test]
    fn the_grabbed_picture_stays_the_source() {
        let x = AutomationTarget::ImageBuiltin(ImageBuiltinParam::X);
        let y = AutomationTarget::ImageBuiltin(ImageBuiltinParam::Y);
        let mut app = crate::test_support::headless_app();
        let grabbed = with_image(&mut app, 0.0, ImageEvent { x: 0.2, ..ImageEvent::default() }, &x);
        let other = with_image(&mut app, 4.0, ImageEvent { x: 0.7, ..ImageEvent::default() }, &y);
        app.cur.recording.recording_mode = RecordingMode::Latch;
        app.cur.transport.is_playing = true;
        app.select_clip(grabbed, false);
        app.handle_event(AppEvent::BeginImagePiPDrag);
        app.record_automation_tick(0.5);
        app.handle_event(AppEvent::SetClipImageParam { target: grabbed, param: common::model::ImageBuiltinParam::X, value: 0.4 });
        run(&mut app, (0.5, 1.5));
        app.handle_event(AppEvent::EndImagePiPDrag);
        for (selected, span) in [(other, (1.5, 3.0)), (grabbed, (3.0, 6.0)), (other, (6.0, 7.0))] {
            app.select_clip(selected, false);
            run(&mut app, span);
        }
        let song = app.cur.song_doc.song();
        let lane = song.tracks[0].automation_lanes.iter().find(|l| l.target == x).expect("レーン");
        for beat in near(1.0..7.0) {
            let now = lane_value_at(lane, &song.clip_contents, beat);
            assert!((now - f64::from(0.4_f32)).abs() < 1e-9, "{beat} 拍: {now}");
        }
        let scope = app.live_param_scope();
        let shown = app.launcher_timeline(&scope).param_value(song.tracks[0].id, Some(lane), song, 0.7);
        assert!((shown - f64::from(0.4_f32)).abs() < 1e-9, "映っている画像の X: {shown}");
    }

    /// 掴んだまま別のタブへ移ると、元のタブでは離したことになる (背景で鳴り続ける元のタブで、録り続けない)。
    #[test]
    fn leaving_a_tab_lets_go() {
        use crate::event_tabs::TabEvent;
        for preview in [false, true] {
            let mut app = crate::test_support::headless_app();
            if preview {
                let x = AutomationTarget::ImageBuiltin(ImageBuiltinParam::X);
                let clip = with_image(&mut app, 0.0, ImageEvent::default(), &x);
                app.select_clip(clip, false);
                app.handle_event(AppEvent::BeginImagePiPDrag);
            } else {
                app.cur.recording.recording_mode = RecordingMode::Touch;
                app.cur.transport.is_playing = true;
                fader(&mut app, true);
                play(&mut app, (0.0, 1.0), |beat| 0.5 - beat * 0.1);
            }
            let left = app.cur.key;
            app.handle_event(AppEvent::Tab(TabEvent::New));
            app.with_project(left, |app| {
                assert!(app.cur.recording.active_param_gestures.is_empty(), "preview={preview}");
                assert!(!app.cur.song_doc.gesture_active(), "preview={preview}: undo のまとめが開いたまま");
                assert!(app.currently_recording_lanes().is_empty(), "preview={preview}");
            });
        }
    }

    /// 再生しながら ±180° をまたいで回した絵は、同じ向きに回り続ける (またぐ所で逆向きに 1 周しない)。
    #[test]
    fn a_turn_past_the_edge_keeps_its_direction() {
        use std::f64::consts::{PI, TAU};
        let rotation = AutomationTarget::ImageBuiltin(ImageBuiltinParam::Rotation);
        for speed in [1.3, -1.3] {
            let mut app = crate::test_support::headless_app();
            let clip = with_image(&mut app, 0.0, ImageEvent::default(), &rotation);
            app.select_clip(clip, false);
            app.cur.transport.is_playing = true;
            let turned = |beat: f64| speed * beat;
            app.handle_event(AppEvent::BeginImagePiPDrag);
            for i in 0..=120_u32 {
                let beat = f64::from(i) / 15.0;
                app.handle_event(AppEvent::SetClipImageParam { target: clip, param: common::model::ImageBuiltinParam::Rotation, value: turned(beat) as f32 });
                app.record_automation_tick(beat);
            }
            app.handle_event(AppEvent::EndImagePiPDrag);
            let song = app.cur.song_doc.song();
            let lane = song.tracks[0].automation_lanes.iter().find(|l| l.target == rotation).expect("レーン");
            for beat in near(0.2..8.0) {
                let off = lane_value_at(lane, &song.clip_contents, beat) - turned(beat);
                assert!((off - TAU * (off / TAU).round()).abs() < CLOSE * TAU, "{beat} 拍: {off} ずれた");
            }
            let points = song.clip_contents[&lane.clips[0].content_id].automation_points().expect("点");
            assert!(points.iter().all(|p| p.value.abs() <= PI + 1e-6), "{points:?}");
        }
    }

    /// プレビューでトラックの枠を動かすと、レーンのある項目だけがレーンに入る: 停止中はプレイヘッドの点、再生中は線。
    /// 動かしている間の絵は、レーンの線でなく指の下にある。
    #[test]
    fn dragging_a_track_frame_writes_its_lanes() {
        use common::model::GroupTransformParam as G;
        for playing in [false, true] {
            let mut app = crate::test_support::headless_app();
            let track_id = app.cur.song_doc.song().tracks[0].id;
            let x = AutomationTarget::GroupTransform(G::X);
            app.edit_song(|song| song.push_lane(track_id, AutomationLane::new(x.clone(), 0.0)));
            app.cur.transport.is_playing = playing;
            app.cur.transport.playhead_beat = Some(2.25);
            app.record_automation_tick(2.25);
            app.handle_event(AppEvent::BeginGroupFrameDrag { track_id });
            for i in 0..=30_u8 {
                let beat = 2.25 + if playing { f64::from(i) / 15.0 } else { 0.0 };
                let to = f32::from(i) / 100.0;
                app.cur.transport.playhead_beat = Some(beat);
                app.handle_event(AppEvent::SetGroupTransformField { track_id, param: G::X, value: to });
                app.handle_event(AppEvent::SetGroupTransformField { track_id, param: G::Y, value: to });
                app.record_automation_tick(beat);
                let song = app.cur.song_doc.song();
                let scope = app.live_param_scope();
                let rows = app.launcher_timeline(&scope);
                let mods = common::mod_plane::ModPlaneRef::default();
                let shown = crate::group_compose::group_active_transform(&song.tracks[0], song, &rows, mods);
                assert!((shown.expect("変形").x - to).abs() < 1e-6, "{beat} 拍の絵: {shown:?}");
            }
            app.handle_event(AppEvent::EndGroupFrameDrag);
            let song = app.cur.song_doc.song();
            let lanes = &song.tracks[0].automation_lanes;
            assert_eq!(lanes.len(), 1, "レーンの無い項目にレーンを作らない");
            let points = song.clip_contents[&lanes[0].clips[0].content_id].automation_points().expect("点");
            // 再生中は、線の両端に元の値へ戻る点が付く。
            assert_eq!(points.len(), if playing { 4 } else { 1 }, "{points:?}");
            let last = lane_value_at(&lanes[0], &song.clip_contents, 2.25 + if playing { 2.0 - 1e-9 } else { 0.0 });
            assert!((last - 0.3).abs() < 1e-6, "{last}");
            assert!(app.currently_recording_lanes().is_empty());
        }
    }

    /// 停止中にプレビューで画像を動かすと、プレイヘッドの点だけがその位置になる (カウントインの間も)。動かしていない項目と、同じトラックの
    /// 別の画像の値は混ざらない。
    #[test]
    fn dragging_a_stopped_preview_sets_one_key() {
        for counting_in in [false, true] {
            let mut app = crate::test_support::headless_app();
            (app.cur.transport.is_playing, app.cur.transport.preroll_remaining) = (counting_in, u64::from(counting_in) * 48_000);
            let x = AutomationTarget::ImageBuiltin(ImageBuiltinParam::X);
            let y = AutomationTarget::ImageBuiltin(ImageBuiltinParam::Y);
            with_image(&mut app, 0.0, ImageEvent { x: 0.9, y: 0.3, ..ImageEvent::default() }, &x);
            let clip = with_image(&mut app, 8.0, ImageEvent { x: 0.1, y: 0.3, ..ImageEvent::default() }, &y);
            app.select_clip(clip, false);
            app.cur.transport.playhead_beat = Some(9.25);
            app.handle_event(AppEvent::BeginImagePiPDrag);
            app.record_automation_tick(9.25);
            for i in 1..=5_u8 {
                app.handle_event(AppEvent::SetClipImageParam { target: clip, param: common::model::ImageBuiltinParam::X, value: 0.1 + f32::from(i) * 0.1 });
                if i % 2 == 0 {
                    app.record_automation_tick(9.25);
                }
            }
            app.handle_event(AppEvent::EndImagePiPDrag);
            let song = app.cur.song_doc.song();
            let lanes = &song.tracks[0].automation_lanes;
            let keys = |target: &AutomationTarget| -> Vec<(f64, f64)> {
                let lane = lanes.iter().find(|l| l.target == *target).expect("レーン");
                let points = lane.clips.iter().flat_map(|c| {
                    let points = song.clip_contents[&c.content_id].automation_points().unwrap_or_default();
                    points.iter().map(|p| (p.time_beat + c.content_origin_beat(), p.value))
                });
                points.collect()
            };
            let moved = keys(&x);
            assert!(moved.len() == 1 && moved[0].0 == 9.25 && (moved[0].1 - 0.6).abs() < 1e-6, "{moved:?}");
            assert_eq!(keys(&y), [], "動かしていない項目");
        }
    }
}
