//! 選んだノートの「ストラム」と「ヒューマナイズ」の計算 (ピアノロールのツールバーの Strum / Humanize)。
//!
//! いつも **パネルを開いた時点のノート** から計算する (つまみを動かすたびに重ねない) ので、0 に戻せば元の形になる。
//! 操作と履歴は `handler::note_shape`、パネルは `view::note_shape_panel`。

use common::model::{MIN_NOTE_LEN_BEATS, Note};
use common::tempo_map::TempoMap;

/// 鳴り始めがこの拍数までしか離れていない隣どうしは、同じ和音 (手弾きのばらつき)。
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
    /// 始まりを前後 `timing_ms` まで、強さを上下 `velocity` まで散らす。同じ `seed` なら散り方は同じで、量だけが変わる。
    Humanize { timing_ms: u32, velocity: u8, seed: u64 },
}

impl NoteShape {
    pub const MAX_STRUM_MS: u32 = 80;
    pub const MAX_TIMING_MS: u32 = 50;
    pub const MAX_VELOCITY: u8 = 40;

    /// 何も変えない量か。
    #[must_use]
    pub fn is_neutral(self) -> bool {
        matches!(self, Self::Strum { step_ms: 0, .. } | Self::Humanize { timing_ms: 0, velocity: 0, .. })
    }
}

/// 掛ける前のノート 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct Shapee {
    pub note: Note,
    /// 中身の拍 0 の、ピアノロールの軸での拍 (ms を拍へ直すときのテンポの位置)。
    pub origin: f64,
    /// 見せているクリップの窓 (中身の拍)。ここから外へは出さない。
    pub window: (f64, f64),
}

impl Shapee {
    /// 中身の拍 `beat` から `ms` 後の拍。
    fn later(&self, beat: f64, ms: f64, tempo: &TempoMap) -> f64 {
        let at = self.origin + beat;
        beat + tempo.seconds_to_beat(tempo.beat_to_seconds(at) + ms / 1000.0) - at
    }

    /// 始まりを `start` にしても、窓の中で鳴る所。
    fn start_in_window(&self, start: f64) -> f64 {
        let (w0, w1) = self.window;
        start.min(w1 - MIN_NOTE_LEN_BEATS).max(w0)
    }
}

/// 同じ和音の音の組 (添字)。1 音だけの組は入らない。
fn chords(notes: &[Shapee]) -> Vec<Vec<usize>> {
    let start = |i: usize| notes[i].note.start_beat;
    let mut order: Vec<usize> = (0..notes.len()).collect();
    order.sort_by(|&a, &b| start(a).total_cmp(&start(b)));
    let groups = order.chunk_by(|&a, &b| start(b) - start(a) <= CHORD_GAP_BEATS);
    groups.filter(|g| g.len() > 1).map(<[usize]>::to_vec).collect()
}

#[must_use]
pub fn has_chord(notes: &[Shapee]) -> bool {
    !chords(notes).is_empty()
}

/// `notes` (1 つのクリップの中身から選んだもの) に `shape` を掛けた結果 (並びは `notes` のまま)。
#[must_use]
pub fn shaped(notes: &[Shapee], shape: NoteShape, tempo: &TempoMap) -> Vec<Note> {
    let mut out: Vec<Note> = notes.iter().map(|n| n.note.clone()).collect();
    if shape.is_neutral() {
        return out;
    }
    match shape {
        NoteShape::Strum { step_ms, from_top } => {
            for mut chord in chords(notes) {
                let first = notes[chord[0]].note.start_beat;
                chord.sort_by_key(|&i| notes[i].note.pitch);
                if from_top {
                    chord.reverse();
                }
                for (nth, i) in chord.into_iter().enumerate() {
                    #[allow(clippy::cast_precision_loss)]
                    let ms = nth as f64 * f64::from(step_ms);
                    let end = notes[i].note.start_beat + notes[i].note.duration_beats;
                    let start = notes[i].later(first, ms, tempo).min(end - MIN_NOTE_LEN_BEATS).max(first);
                    out[i].start_beat = notes[i].start_in_window(start);
                    out[i].duration_beats = (end - out[i].start_beat).max(MIN_NOTE_LEN_BEATS);
                }
            }
        }
        NoteShape::Humanize { timing_ms, velocity, seed } => {
            for (n, o) in notes.iter().zip(&mut out) {
                if timing_ms > 0 {
                    let ms = f64::from(timing_ms) * scatter(seed, n.note.id, 0);
                    o.start_beat = n.start_in_window(n.later(n.note.start_beat, ms, tempo));
                }
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let hit = (f64::from(n.note.velocity) + f64::from(velocity) * scatter(seed, n.note.id, 1)).round().clamp(1.0, 127.0) as u8;
                if velocity > 0 {
                    o.velocity = hit;
                }
            }
        }
    }
    out
}

/// -1..=1 の乱数。0 の近くが出やすい。`(seed, id, salt)` で決まる。
fn scatter(seed: u64, id: u32, salt: u64) -> f64 {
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
