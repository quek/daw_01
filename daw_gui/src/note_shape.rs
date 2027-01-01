//! 選んだノートの「ストラム」と「ヒューマナイズ」の計算 (ピアノロールのツールバーの Strum / Humanize)。
//!
//! 書くのは **鳴るときのずれ** ([`common::model::NoteFeel`]) だけで、書いた位置と強さは変えない。和音も書いた位置で見分けるので、
//! 何度でも掛け直せ、量 0 で元の鳴り方に戻る。いまの量は、ノートが持つずれから読む。
//! 操作と履歴は `handler::note_shape`、パネルは `view::note_shape_panel`。

use common::model::NoteFeel;

use crate::note_ops::NoteKey;

/// 書いた始まりがこの拍数までしか離れていない隣どうしは、同じ和音 (手弾きのばらつき)。
const CHORD_GAP_BEATS: f64 = 1.0 / 16.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteShapeKind {
    Strum,
    Humanize,
}

/// 掛け方と量。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NoteShape {
    /// 和音の音を 1 つずつ `step_ms` ずつ遅らせる。`from_top` = 上の音から鳴らす。音の終わりは変えない。
    Strum { step_ms: u32, from_top: bool },
    /// 始まりを前後 `timing_ms` まで、強さを上下 `velocity` まで散らす (いちばん大きくずれるノートがその量)。
    Humanize { timing_ms: u32, velocity: u8 },
}

impl NoteShape {
    pub const MAX_STRUM_MS: u32 = 500;
    pub const MAX_TIMING_MS: u32 = 50;
    pub const MAX_VELOCITY: u8 = 40;
}

/// ヒューマナイズの散らし方 (-1..=1)。量を掛けるとずれになる。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Scatter {
    pub timing: f64,
    pub velocity: f64,
}

/// 掛ける相手のノート 1 つ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shapee {
    /// 持ち主の中身を代表するクリップ (リンクしたクリップのどれで選んでも同じ) と、ノートの id。
    pub key: NoteKey,
    pub pitch: u8,
    /// 書いた始まり (中身の拍)。
    pub start: f64,
    /// そこのテンポでの 1 ms の拍数。
    pub beats_per_ms: f64,
    pub feel: NoteFeel,
}

impl Shapee {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    fn ms(&self, beats: f64) -> u32 {
        (beats.abs() / self.beats_per_ms).round() as u32
    }
}

/// 同じ中身で一緒に始まる音の組 (添字、低い音から)。1 音だけの組もある。
fn chords(notes: &[Shapee]) -> Vec<Vec<usize>> {
    let clip = |i: usize| (notes[i].key.clip.track_id, notes[i].key.clip.clip_id);
    let mut order: Vec<usize> = (0..notes.len()).collect();
    order.sort_by(|&a, &b| clip(a).cmp(&clip(b)).then(notes[a].start.total_cmp(&notes[b].start)));
    let groups = order.chunk_by(|&a, &b| clip(a) == clip(b) && notes[b].start - notes[a].start <= CHORD_GAP_BEATS);
    let by_pitch = |g: &[usize]| {
        let mut chord = g.to_vec();
        chord.sort_by_key(|&i| notes[i].pitch);
        chord
    };
    groups.map(by_pitch).collect()
}

/// ストラムで変わるものがあるか: 和音か、和音から離れても残っている遅れ。
#[must_use]
pub fn can_strum(notes: &[Shapee]) -> bool {
    notes.iter().any(|n| n.feel.strum != 0.0) || chords(notes).iter().any(|c| c.len() > 1)
}

/// いま掛かっているストラムの `(1 音ごとの ms, 上の音から)`。掛かっていなければ `None`。和音から離れた音に残っている遅れは、
/// 掛かっている和音が無いときだけ、その音の遅れをそのまま返す。
#[must_use]
pub fn strum_of(notes: &[Shapee]) -> Option<(u32, bool)> {
    let (together, alone): (Vec<_>, Vec<_>) = chords(notes).into_iter().partition(|c| c.len() > 1);
    let of_chord = |chord: Vec<usize>| {
        let (low, high) = (&notes[chord[0]], &notes[chord[chord.len() - 1]]);
        let from_top = low.feel.strum > high.feel.strum;
        let last = if from_top { low } else { high };
        #[allow(clippy::cast_precision_loss)]
        let steps = (chord.len() - 1).max(1) as f64;
        (last.ms(last.feel.strum / steps), from_top)
    };
    let largest = |chords: Vec<Vec<usize>>| chords.into_iter().map(of_chord).filter(|s| s.0 > 0).max_by_key(|s| s.0);
    largest(together).or_else(|| largest(alone))
}

/// いま掛かっているヒューマナイズの `(ms, 強さ)`。
#[must_use]
pub fn humanize_of(notes: &[Shapee]) -> (u32, u8) {
    notes.iter().fold((0, 0), |(ms, velocity), n| (ms.max(n.ms(n.feel.timing)), velocity.max(n.feel.velocity.unsigned_abs())))
}

/// `notes` に `shape` を掛けた後のずれ (並びは `notes` のまま)。`scatter` は `notes` と同じ並び。
/// ストラムは、和音から離れた音に残っている遅れを消す。
#[must_use]
pub fn shaped(notes: &[Shapee], scatter: &[Scatter], shape: NoteShape) -> Vec<NoteFeel> {
    let mut out: Vec<NoteFeel> = notes.iter().map(|n| n.feel).collect();
    match shape {
        NoteShape::Strum { step_ms, from_top } => {
            for mut chord in chords(notes) {
                if from_top {
                    chord.reverse();
                }
                for (nth, i) in chord.into_iter().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let ms = nth as f64 * f64::from(step_ms);
                    out[i].strum = ms * notes[i].beats_per_ms;
                }
            }
        }
        NoteShape::Humanize { timing_ms, velocity } => {
            for ((n, s), o) in notes.iter().zip(scatter).zip(&mut out) {
                o.timing = f64::from(timing_ms) * s.timing * n.beats_per_ms;
                #[allow(clippy::cast_possible_truncation)]
                let shift = (f64::from(velocity) * s.velocity).round() as i8;
                o.velocity = shift;
            }
        }
    }
    out
}

/// `notes` を散らす乱数。0 の近くが出やすく、いちばん大きいノートが ±1。
#[must_use]
pub fn fresh_scatter(seed: u64, notes: &[Shapee]) -> Vec<Scatter> {
    let raw = |salt: u64| -> Vec<f64> { notes.iter().map(|n| random(seed ^ u64::from(n.key.clip.clip_id), n.key.note, salt)).collect() };
    zip_scatter(&raw(0), &raw(1))
}

/// いま掛かっている散らし方。掛かっていない方 (量 0) は新しく振る。
#[must_use]
pub fn scatter_of(seed: u64, notes: &[Shapee]) -> Vec<Scatter> {
    let now: (Vec<f64>, Vec<f64>) =
        notes.iter().map(|n| (n.feel.timing / n.beats_per_ms, f64::from(n.feel.velocity))).unzip();
    let now = zip_scatter(&now.0, &now.1);
    let fresh = fresh_scatter(seed, notes);
    let (timed, hit) = (now.iter().any(|s| s.timing != 0.0), now.iter().any(|s| s.velocity != 0.0));
    let pick = |(now, fresh): (Scatter, Scatter)| Scatter {
        timing: if timed { now.timing } else { fresh.timing },
        velocity: if hit { now.velocity } else { fresh.velocity },
    };
    now.into_iter().zip(fresh).map(pick).collect()
}

/// それぞれを、いちばん大きいものが ±1 になるように揃える。
fn zip_scatter(timing: &[f64], velocity: &[f64]) -> Vec<Scatter> {
    let largest = |v: &[f64]| v.iter().fold(0.0, |m: f64, x| m.max(x.abs()));
    let unit = |x: f64, max: f64| if max > 0.0 { x / max } else { 0.0 };
    let (t, v) = (largest(timing), largest(velocity));
    timing.iter().zip(velocity).map(|(&a, &b)| Scatter { timing: unit(a, t), velocity: unit(b, v) }).collect()
}

/// -1..=1 の乱数。0 の近くが出やすい。`(seed, id, salt)` で決まる。
fn random(seed: u64, id: u32, salt: u64) -> f64 {
    let unit = |k: u64| {
        // splitmix64。
        let mut z = seed.wrapping_add((u64::from(id) << 8 | salt << 1 | k).wrapping_mul(0x9E37_79B9_7F4A_7C15));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        #[allow(clippy::cast_precision_loss)]
        let u = ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64;
        u
    };
    unit(0) + unit(1) - 1.0
}
