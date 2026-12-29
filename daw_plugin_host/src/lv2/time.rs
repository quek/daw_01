//! LV2 の transport (`time.ttl` の `time:Position` を atom の Object で送る)。
//!
//! 一次情報: `time.ttl` (Position の性質と型: `time:frame` Long / `time:speed` Float / `time:bar` Long /
//! `time:barBeat` Float / `time:beat` Double / `time:beatUnit` Int / `time:beatsPerBar` Float /
//! `time:beatsPerMinute` Float)、`atom.h` (Object = id + otype の後に Property = key + context + 値の atom、
//! それぞれ 8 byte 境界)。
//!
//! いつ送るか: jalv (`jack.c` — transport の状態が変わったとき) と Ardour (速度 / 位置 / テンポが前の周期から
//! 外れたとき) と同じく、**連続していないときだけ** 送る — 最初の buffer、再生 / 停止、テンポ / 拍子の変更、
//! 位置の飛び (seek / ループの折り返し / ランチャーのセル)。その間はプラグインが自分で進める (`time.ttl`:
//! 位置は「the host … sends a position only when it changes non-linearly」の前提で外挿する)。
//!
//! 値は CLAP / VST3 と同じ [`TransportBlock`] (この行の時間軸の拍) から作る。

use lv2_sys::LV2_URID;

use crate::plugin_instance::TransportContext;
use crate::process_scaffold::TransportBlock;

use super::world::{UridMapper, Urids};

/// `time:Position` の Object の本体 (atom header を除く) の最大長。id/otype 8 + 性質 8 個 × 24。
pub const POSITION_BODY_MAX: usize = 8 + 8 * 24;

#[derive(Clone, Copy)]
pub struct TimeUrids {
    pub atom_object: LV2_URID,
    position: LV2_URID,
    frame: LV2_URID,
    speed: LV2_URID,
    bar: LV2_URID,
    bar_beat: LV2_URID,
    beat: LV2_URID,
    beat_unit: LV2_URID,
    beats_per_bar: LV2_URID,
    bpm: LV2_URID,
    atom_long: LV2_URID,
    atom_float: LV2_URID,
    atom_int: LV2_URID,
    atom_double: LV2_URID,
}

impl TimeUrids {
    pub fn new(urid: &UridMapper, common: &Urids) -> Self {
        let m = |u: &[u8]| urid.map_bytes(u);
        Self {
            atom_object: common.atom_object,
            position: m(lv2_sys::LV2_TIME__Position),
            frame: m(lv2_sys::LV2_TIME__frame),
            speed: m(lv2_sys::LV2_TIME__speed),
            bar: m(lv2_sys::LV2_TIME__bar),
            bar_beat: m(lv2_sys::LV2_TIME__barBeat),
            beat: m(lv2_sys::LV2_TIME__beat),
            beat_unit: m(lv2_sys::LV2_TIME__beatUnit),
            beats_per_bar: m(lv2_sys::LV2_TIME__beatsPerBar),
            bpm: m(lv2_sys::LV2_TIME__beatsPerMinute),
            atom_long: common.atom_long,
            atom_float: common.atom_float,
            atom_int: common.atom_int,
            atom_double: common.atom_double,
        }
    }
}

/// 前の buffer の transport (次の buffer がそこから連続しているかを見る)。
#[derive(Clone, Copy, PartialEq)]
struct Last {
    frame: i64,
    playing: bool,
    bpm: f64,
    num: u16,
    denom: u16,
}

/// 「送るべきか」を決め、送るなら `time:Position` の本体を書く。audio thread で使う (確保なし)。
#[derive(Default)]
pub struct TransportTracker {
    last: Option<Last>,
    frames: u32,
    sample_rate: f64,
}

impl TransportTracker {
    /// activate のたび (sample rate が変わりうる / 次の buffer は必ず送る)。
    pub fn reset(&mut self, sample_rate: f64) {
        self.last = None;
        self.frames = 0;
        self.sample_rate = sample_rate;
    }

    /// この buffer の頭で Position を送るなら、本体を `out` に書いて長さを返す。
    pub fn update(&mut self, t: &TransportContext, frames: u32, u: &TimeUrids, out: &mut [u8; POSITION_BODY_MAX]) -> Option<usize> {
        let tb = TransportBlock::derive(t, self.sample_rate);
        let now = Last { frame: tb.pos_samples, playing: tb.is_playing, bpm: tb.bpm, num: tb.tsig_num, denom: tb.tsig_denom };
        let continuous = self.last.is_some_and(|prev| {
            let advance = if prev.playing { i64::from(self.frames) } else { 0 };
            // 拍 → sample の丸めで 1 sample ずれうる。
            (now.frame - (prev.frame + advance)).abs() <= 1 && Last { frame: now.frame, ..prev } == now
        });
        self.last = Some(now);
        self.frames = frames;
        if continuous {
            return None;
        }
        Some(write_position(&tb, u, out))
    }
}

fn write_position(tb: &TransportBlock, u: &TimeUrids, out: &mut [u8; POSITION_BODY_MAX]) -> usize {
    let mut w = Writer { out, at: 0 };
    // LV2_Atom_Object_Body: id (0 = blank) / otype。
    w.u32(0);
    w.u32(u.position);
    // 拍は `beatUnit` の音符で数える (`time.ttl`)。曲の拍は四分音符。テンポだけは四分音符の速さのまま渡す (Ardour と同じ。
    // JUCE と LSP は、受けた値を曲のテンポとして使う)。
    let units = f64::from(tb.tsig_denom) / 4.0;
    #[allow(clippy::cast_possible_truncation)]
    let bar_beat = ((tb.pos_beats - tb.bar_start_beats) * units) as f32;
    w.prop(u.frame, u.atom_long, &tb.pos_samples.to_ne_bytes());
    w.prop(u.speed, u.atom_float, &(if tb.is_playing { 1.0f32 } else { 0.0 }).to_ne_bytes());
    #[allow(clippy::cast_possible_truncation)]
    w.prop(u.bar, u.atom_long, &(tb.bar_number as i64).to_ne_bytes());
    w.prop(u.bar_beat, u.atom_float, &bar_beat.to_ne_bytes());
    w.prop(u.beat, u.atom_double, &(tb.pos_beats * units).to_ne_bytes());
    w.prop(u.beat_unit, u.atom_int, &i32::from(tb.tsig_denom).to_ne_bytes());
    w.prop(u.beats_per_bar, u.atom_float, &f32::from(tb.tsig_num).to_ne_bytes());
    #[allow(clippy::cast_possible_truncation)]
    w.prop(u.bpm, u.atom_float, &(tb.bpm as f32).to_ne_bytes());
    w.at
}

struct Writer<'a> {
    out: &'a mut [u8; POSITION_BODY_MAX],
    at: usize,
}

impl Writer<'_> {
    fn u32(&mut self, v: u32) {
        self.out[self.at..self.at + 4].copy_from_slice(&v.to_ne_bytes());
        self.at += 4;
    }

    /// `LV2_Atom_Property_Body` (key / context / 値の atom) を 8 byte 境界まで詰めて書く。
    fn prop(&mut self, key: LV2_URID, type_: LV2_URID, value: &[u8]) {
        self.u32(key);
        self.u32(0);
        self.u32(value.len() as u32);
        self.u32(type_);
        self.out[self.at..self.at + value.len()].copy_from_slice(value);
        let padded = value.len().next_multiple_of(8);
        self.out[self.at + value.len()..self.at + padded].fill(0);
        self.at += padded;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(pos_beats: f64, playing: bool, bpm: f32) -> TransportContext {
        TransportContext {
            bpm,
            sample_rate: 48_000,
            song_pos_beats: pos_beats,
            song_pos_samples: (pos_beats * 60.0 / f64::from(bpm) * 48_000.0).round() as i64,
            tsig_num: 4,
            tsig_denom: 4,
            is_playing: playing,
            is_looping: false,
            loop_start_beats: 0.0,
            loop_end_beats: 0.0,
            row: common::process_data::RowTransport { pos_beats, ..Default::default() },
            pin_to_song: false,
        }
    }

    /// 拍は `beatUnit` の音符で数える: 6/8 の 4 拍目 (四分音符) は、2 小節目の 3 つ目の八分音符。
    #[test]
    fn beats_are_counted_in_the_beat_unit() {
        let m = UridMapper::new();
        let u = TimeUrids::new(&m, &Urids::new(&m));
        let mut out = [0u8; POSITION_BODY_MAX];
        let c = TransportContext { tsig_num: 6, tsig_denom: 8, ..ctx(4.0, true, 120.0) };
        write_position(&TransportBlock::derive(&c, 48_000.0), &u, &mut out);
        // 頭の 8 byte の後に、値が 8 byte の property (24 byte ずつ) が並ぶ。
        let value = |i: usize| -> [u8; 8] { out[8 + 24 * i + 16..][..8].try_into().unwrap() };
        assert_eq!(i64::from_ne_bytes(value(2)), 1, "bar");
        assert_eq!(f32::from_ne_bytes(value(3)[..4].try_into().unwrap()), 2.0, "barBeat");
        assert_eq!(f64::from_ne_bytes(value(4)), 8.0, "beat");
    }

    /// 送るのは「連続していない」buffer だけ (module doc の規則を、実際に進む位置で確かめる)。
    #[test]
    fn position_is_sent_only_on_discontinuities() {
        let m = UridMapper::new();
        let u = TimeUrids::new(&m, &Urids::new(&m));
        let mut t = TransportTracker::default();
        t.reset(48_000.0);
        let mut out = [0u8; POSITION_BODY_MAX];
        // 120 BPM / 48 kHz: 1 拍 = 24000 frame。480 frame = 0.02 拍。
        let step = 480.0 / 24_000.0;
        assert!(t.update(&ctx(0.0, true, 120.0), 480, &u, &mut out).is_some(), "first buffer");
        assert!(t.update(&ctx(step, true, 120.0), 480, &u, &mut out).is_none(), "rolling on");
        assert!(t.update(&ctx(2.0 * step, true, 120.0), 480, &u, &mut out).is_none());
        assert!(t.update(&ctx(8.0, true, 120.0), 480, &u, &mut out).is_some(), "seek");
        assert!(t.update(&ctx(8.0 + step, true, 140.0), 480, &u, &mut out).is_some(), "tempo change");
        assert!(t.update(&ctx(8.0 + step, false, 140.0), 480, &u, &mut out).is_some(), "stop");
        assert!(t.update(&ctx(8.0 + step, false, 140.0), 480, &u, &mut out).is_none(), "stopped stays");
    }
}
