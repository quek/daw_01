//! 曲のループの端でブロックを割る。
//!
//! 1 つのブロックは端をまたがない: 端までのブロックと、始まりからのブロックに分ける。またぐと、端を越えて描いた分だけ
//! 1 周が長くなり、次の小節の頭の音が漏れる。割った残りは同じ回 (デバイスの 1 回) の続きとして計画する
//! ([`Pipeline::rest`]) ので、ブロックの頭は回の頭とそろい続ける (モニターする入力は回ごとに届く)。

use super::*;
use common::mod_graph::{MOD_TICK_FRAMES, PhaseMark};
use common::timing::boundary_frame;

/// 端に着いたとみなす拍の誤差 (刻みごとに足した拍の、浮動小数の誤差より大きく、1 サンプルよりずっと短い)。
const BEAT_EPS: f64 = 1e-9;

impl ProjectRt {
    /// 効いているループの範囲 [sample]。
    fn loop_bounds(&self, song: Option<&Song>, sample_rate: u32) -> Option<(u64, u64)> {
        let region = self.loop_region;
        let bounds = self.song_bounds.samples;
        region.enabled.then(|| effective_loop_bounds(song, region, sample_rate, &self.tempo_map, bounds)).flatten()
    }

    /// 位置 `playhead` (transport は `head`) から描くブロックの長さ。回の残り `room` か、ループの端まで。
    ///
    /// 1 回 (`period`) より短いループは割らない: 1 回に何度も折り返すと、そのたびに曲全体を描く。
    pub(super) fn block_len(
        &self,
        song: Option<&Song>,
        head: Option<PhaseMark>,
        playhead: u64,
        room: usize,
        period: usize,
        sample_rate: u32,
    ) -> usize {
        let long_enough = |&(start, end): &(u64, u64)| end.saturating_sub(start) >= period as u64;
        let bounds = self.loop_bounds(song, sample_rate).filter(|_| self.playing).filter(long_enough);
        let Some((_, end)) = bounds else { return room };
        if !self.tempo_map.varies() {
            let left = usize::try_from(end.saturating_sub(playhead)).unwrap_or(usize::MAX);
            // 端より後ろから走り出したら、今までどおり 1 ブロック鳴らして戻る。
            return if left == 0 { room } else { left.min(room) };
        }
        let end_beat = self.loop_region.range().map(|(_, end)| end).or(self.song_bounds.end_beat);
        let (Some(head), Some(end_beat)) = (head, end_beat) else { return room };
        let left_beats = end_beat - head.beat;
        if left_beats <= BEAT_EPS || head.bpm <= 0.0 {
            return room;
        }
        // テンポは刻みの中で一定。同じ刻みに端があれば、そこがちょうど分かる。
        let by_head = boundary_frame(left_beats, f64::from(sample_rate) * 60.0 / head.bpm);
        let tick = u64::from(MOD_TICK_FRAMES);
        let in_tick = tick - playhead % tick;
        let clamp = |frames: u64| usize::try_from(frames).unwrap_or(usize::MAX).clamp(1, room);
        if by_head <= in_tick as f64 {
            return clamp(by_head as u64);
        }
        // その先のテンポはまだ決まっていない: 端に近ければ、越えない所まで刻みの境目で区切って近づく。
        let table = |beat| self.tempo_map.beat_to_samples(beat, sample_rate);
        let guess = by_head.min(table(end_beat).saturating_sub(table(head.beat)) as f64);
        if guess > room as f64 * 1.25 + tick as f64 {
            return room;
        }
        let near = playhead + (guess * 0.8) as u64;
        clamp((near - near % tick).saturating_sub(playhead).max(in_tick))
    }

    /// `head_beat` から描いて `new_ph` (拍 `end`) まで進めたブロックの後で、ループの端 / 曲末に達したか:
    /// `(ループの範囲, 端に達したか, 曲末に達したか)`。
    pub(super) fn reached_ends(
        &self,
        song: Option<&Song>,
        new_ph: u64,
        end: Option<f64>,
        sample_rate: u32,
    ) -> (Option<(u64, u64)>, Option<bool>, bool) {
        let bounds = self.loop_bounds(song, sample_rate);
        // テンポが動く曲は**鳴っている拍**で判定する。sample の端はテンポ表で換算した値で、表は変調を含まず、
        // 段差も刻みの途中で変わるとみなすので、指定した拍から外れる。
        let (at_loop_end, at_song_end) = match end.filter(|_| self.tempo_map.varies()) {
            Some(beat) => self.song_bounds.reached_at_beat(beat + BEAT_EPS, self.loop_region, bounds.is_some()),
            None => (bounds.map(|(_, end)| new_ph >= end), ended_at(self.song_bounds.samples, new_ph)),
        };
        (bounds, at_loop_end, at_song_end)
    }

    /// ループの始まり `start` へ戻る。`tail` = 端に達したブロックの末尾の拍と sample、`bpm` = そこのテンポ。
    pub(super) fn wrap_to(&mut self, song: Option<&Song>, start: u64, tail: (f64, u64), bpm: f32, sample_rate: u32) {
        let (tail_beat, tail_sample) = tail;
        self.playhead_beats = self.tempo_map.samples_to_beat(start, sample_rate);
        let wrapped = &mut self.mod_tick.wrapped;
        wrapped.beats += tail_beat - self.playhead_beats;
        wrapped.samples += tail_sample as i64 - start as i64;
        // セルの時計は、端で終わったなら**ループの長さちょうど**だけ戻す。sample へ丸めた位置の差で戻すと、1 周ごとの
        // 端数 (1 サンプル未満) が積もって、セルが曲から離れていく。割らずに端を越えて描いたとき (`block_len`) は、
        // 描いた末尾から戻す (越えた分もセルは鳴っている)。
        let one_sample = f64::from(bpm) / (60.0 * f64::from(sample_rate.max(1)));
        let jump = match self.loop_region.range() {
            Some((from, to)) if (tail_beat - to).abs() <= one_sample => from - to,
            _ => self.playhead_beats - tail_beat,
        };
        self.launcher.on_transport_jump(jump);
        self.locate_mod(song, start, sample_rate);
    }
}
