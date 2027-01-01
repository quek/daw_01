//! Beat 単位の grid snap 計算。
//!
//! piano_roll / arrangement widget の drag overlay と commit 値を grid に吸着させるため
//! の純データ型 + 純関数。drag は `view.snap.snap_delta_at_pivot(...)` (掴んだ端の絶対位置で
//! 吸着)、点の位置は `snap_beat(...)` を 1 行呼ぶだけで grid 吸着が効く。
//!
//! デフォルト = `Adaptive` ON (DAW UI の業界標準。Cubase / Live と一致)。
//! 「絶対 snap させたくない」場面では `SnapConfig::OFF` を明示的に渡す。
//!
//! # 単位の semantics
//!
//! `"1/N"` → 拍の換算は [`crate::note_value`] が唯一の持ち主 (このファイルは式を持たない)。
//! `Bars { count }` だけが拍子依存の別概念で、[`crate::note_value::beats_per_bar`] を使う。
//! 4/4 の場合 `Straight { div: 1 }` と `Bars { count: 1 }` は同値、それ以外の拍子では分岐する。

use crate::note_value::{NoteKind, NoteValue};

/// snap mode。`Off` 以外で `enabled = true` のとき `snap_beat` が `raw` を round する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SnapMode {
    Off,
    /// `4/div` 拍 (= div 分音符、 div=4 → 1/4 note = 1 beat、 div=16 → 1/16 note = 0.25 beat)。
    /// DAW 業界標準 (Cubase / Live / Reaper) の "1/N" label 解釈と一致。
    Straight { div: u32 },
    /// `6/div` 拍 (= div 分音符の付点、 div=4 → 1/4. = 1.5 beat、 div=8 → 1/8. = 0.75 beat)。
    /// 付点係数 = 1.5、 base = `Straight` と共通の `4/div` 拍。
    Dotted { div: u32 },
    /// `(8/3)/div` 拍 (= div 分音符の 3 連符、 div=4 → 1/4T = 0.6667 beat)。
    /// 三連係数 = 2/3、 base = `Straight` と共通の `4/div` 拍。
    Triplet { div: u32 },
    /// (M14 Phase 61c / daw_01 #011) `count` bar 単位 snap。 1 bar の拍数は `SnapConfig.time_sig`
    /// から `numerator * 4 / denominator` で計算 (4/4 → 4 拍、 3/4 → 3 拍、 6/8 → 3 拍)。
    /// `count = 0` は `Off` 同等 (`beat_unit` が `None` を返す、 defensive)。
    /// 1/2 bar 等の分数 bar は表現不可 (実需要が出たら fraction Bars を別途検討)。
    Bars { count: u32 },
    /// zoom (px/beat) と拍子に応じて単位を自動選択 ([`adaptive_unit_beats`])。表示グリッドも
    /// 同じ関数の値で線を打つ (daw_gui `GridLines::Unit`) ので「見えている線 = 吸着位置」。
    Adaptive,
}

/// snap 設定。`mode` + `enabled` + `min_beat_unit` (snap unit の下限) + `time_sig` で表現。
///
/// `Eq` は `min_beat_unit: f64` を含むので derive 不可、`PartialEq` のみ。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SnapConfig {
    pub mode: SnapMode,
    pub enabled: bool,
    pub min_beat_unit: f64,
    /// (M14 Phase 61c / daw_01 #011) `Bars` mode の 1 bar 拍数計算用。
    /// `(numerator, denominator)`、 default `(4, 4)`。 caller (`PianoRollView` /
    /// `ArrangementView` を組む側) は既に `view.time_sig` を持つので、 SnapConfig 組み立て時に
    /// 同じ source から 1 行で渡す (二重持ちは caller 責務、 ずれても 1 frame 遅延のみで実害小)。
    /// `Bars` 以外の mode では使われない。
    pub time_sig: (u8, u8),
}

/// 押して離すまでの移動 (px) がこれ未満なら、動かしたのではなくクリックの手ぶれ。
pub const CLICK_SLOP_PX: f32 = 4.0;

/// `Adaptive` の zoom 閾値。`zoom_x * unit >= MIN_VISIBLE_GRID_PX` を満たす最も細かい unit を選ぶ。
const MIN_VISIBLE_GRID_PX: f64 = 12.0;
/// `Adaptive` の梯子で小節を倍にしていく上限 (bar × 2^16)。これより粗くはならない。
const MAX_BAR_DOUBLINGS: u32 = 16;

impl SnapConfig {
    /// デフォルト snap (Adaptive ON、`min_beat_unit = 1/128`、 `time_sig = (4, 4)`)。
    /// `Default::default()` と同値。
    pub const DEFAULT: Self = Self {
        mode: SnapMode::Adaptive,
        enabled: true,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };

    /// 明示的に snap を切る。caller が「絶対 snap させたくない」場面で渡す。
    pub const OFF: Self = Self {
        mode: SnapMode::Off,
        enabled: false,
        min_beat_unit: 1.0 / 128.0,
        time_sig: (4, 4),
    };

    /// `alt_pressed` (一時無効化) / `enabled = false` / `mode == Off` のいずれかで `false`。
    #[must_use]
    pub fn is_active(&self, alt_pressed: bool) -> bool {
        if alt_pressed || !self.enabled {
            return false;
        }
        !matches!(self.mode, SnapMode::Off)
    }

    /// 1 bar の拍数 (`numerator * 4 / denominator`: 4/4 → 4、 3/4 → 3、 6/8 → 3)。
    #[must_use]
    pub fn beats_per_bar(&self) -> f64 {
        crate::note_value::beats_per_bar(self.time_sig)
    }

    /// 現在の snap mode + zoom から 1 unit の長さ (拍) を返す。
    /// `min_beat_unit` で floor。snap が無効 (alt / disabled / Off) なら `None`。
    /// zoom が 0 / 負 / 非有限のときは `MIN_VISIBLE_GRID_PX` 計算が破綻するので `None`。
    /// `Bars { count: 0 }` も `None` (defensive、 caller の dropdown 等で 0 が漏れた場合)。
    #[must_use]
    pub fn beat_unit(&self, zoom_x_px_per_beat: f32) -> Option<f64> {
        if !self.is_active(false) {
            return None;
        }
        let raw_unit = match self.mode {
            SnapMode::Off => return None,
            // "1/N" → 拍の換算は `common::note_value` が唯一の持ち主。
            SnapMode::Straight { div } => NoteValue::new(div, NoteKind::Straight).beats(),
            SnapMode::Triplet { div } => NoteValue::new(div, NoteKind::Triplet).beats(),
            SnapMode::Dotted { div } => NoteValue::new(div, NoteKind::Dotted).beats(),
            // (M14 Phase 61c / daw_01 #011) Bars: 1 bar = `time_sig.0 * 4 / time_sig.1` 拍。
            // count = 0 は None で skip。 time_sig の各成分は 0 防御で max(1)。
            SnapMode::Bars { count } => {
                if count == 0 {
                    return None;
                }
                self.beats_per_bar() * f64::from(count)
            }
            SnapMode::Adaptive => adaptive_unit_beats(zoom_x_px_per_beat, self.beats_per_bar()),
        };
        let unit = raw_unit.max(self.min_beat_unit);
        if unit > 0.0 && unit.is_finite() {
            Some(unit)
        } else {
            None
        }
    }

    /// **スナップの ON / OFF に依らない**、選んでいる分割 1 つ分の長さ (拍)。
    ///
    /// グリッドはスナップを切っても画面に出ている (選んでいる分割は変わらない) ので、
    /// 「グリッド 1 つ分」を使う操作 (ノートのナッジ / `Shift+E` のグリッド分割) はこれを読む。
    /// トグル 1 つで量が変わってしまわないようにするため。 分割が選ばれていない
    /// (`mode == Off`) / 計算できないときは `None`。
    #[must_use]
    pub fn grid_unit(&self, zoom_x_px_per_beat: f32) -> Option<f64> {
        Self { enabled: true, ..*self }.beat_unit(zoom_x_px_per_beat)
    }

    /// raw beat 値を snap unit に round。
    /// `alt_pressed` / `enabled = false` / `mode == Off` / unit 計算失敗のとき `raw` をそのまま返す。
    #[must_use]
    pub fn snap_beat(&self, raw: f64, alt_pressed: bool, zoom_x_px_per_beat: f32) -> f64 {
        if alt_pressed {
            return raw;
        }
        match self.beat_unit(zoom_x_px_per_beat) {
            Some(unit) => round_to_grid(raw, unit),
            None => raw,
        }
    }

    /// `raw` を含むマスの左の線 (`raw` 以下で最大の grid 線)。クリックした場所に物を置くとき用:
    /// [`Self::snap_beat`] の最寄り丸めだと、マスの右半分を押すと隣のマスに置かれる。
    #[must_use]
    pub fn snap_beat_to_cell_start(&self, raw: f64, alt_pressed: bool, zoom_x_px_per_beat: f32) -> f64 {
        if alt_pressed {
            return raw;
        }
        match self.beat_unit(zoom_x_px_per_beat) {
            // px → beat の換算誤差で、線の真上が 1 つ前のマスに落ちないよう僅かに右へ寄せる。
            Some(unit) => (raw / unit + 1e-4).floor() * unit,
            None => raw,
        }
    }

    /// `a` から `b` まで (どちら向きでも) 引いた範囲。左端はマスの左の線 ([`Self::snap_beat_to_cell_start`])、右端は最寄りの線で、
    /// 短くても 1 マス (ノートを描くときと同じ)。`moved` = クリックの遊び ([`CLICK_SLOP_PX`]) を越えて動かしたか。越えるまでは
    /// 幅ゼロ (ただのクリック)。吸着が無ければ引いたまま。
    #[must_use]
    pub fn snap_range(&self, a: f64, b: f64, moved: bool, alt_pressed: bool, zoom_x_px_per_beat: f32) -> (f64, f64) {
        let (lo, hi) = (a.min(b), a.max(b));
        let Some(unit) = self.beat_unit(zoom_x_px_per_beat).filter(|_| !alt_pressed) else { return (lo, hi) };
        let start = self.snap_beat_to_cell_start(lo, false, zoom_x_px_per_beat);
        (start, if moved { round_to_grid(hi, unit).max(start + unit) } else { start })
    }

    /// drag の移動量を **絶対位置で** snap する: 掴んだ端 `pivot` を `raw_delta` だけ動かした
    /// 位置を grid に吸着させ、その差分を返す。複数選択は全 anchor にこの差分を足す
    /// (anchor 0 が grid に乗り、相対関係は保たれる)。delta 自体を丸めると、既に grid から
    /// ずれた anchor は離してもずれたまま残る (ui/CLAUDE.md「絶対位置 snap」)。
    ///
    /// 吸着が効いている間は、押した所から [`CLICK_SLOP_PX`] 動くまで元のまま: クリックしただけ・元の所へ戻しただけで、
    /// grid から外れた物を寄せない。吸着が無ければ、どんなに小さな動きもそのまま効く。
    #[must_use]
    pub fn snap_delta_at_pivot(
        &self,
        pivot: f64,
        raw_delta: f64,
        alt_pressed: bool,
        zoom_x_px_per_beat: f32,
    ) -> f64 {
        let moved_px = raw_delta * f64::from(zoom_x_px_per_beat);
        if self.is_active(alt_pressed) && moved_px.abs() < f64::from(CLICK_SLOP_PX) {
            return 0.0;
        }
        self.snap_beat(pivot + raw_delta, alt_pressed, zoom_x_px_per_beat) - pivot
    }
}

impl Default for SnapConfig {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// `raw` (拍) を、曲の拍 0 を原点にした `unit` 拍の格子の最寄りの線へ丸める。スナップ
/// ([`SnapConfig::snap_beat`]) とクオンタイズ ([`quantize_content_beat`]) が共有する唯一の丸め。
#[must_use]
pub fn round_to_grid(raw: f64, unit: f64) -> f64 {
    (raw / unit).round() * unit
}

/// 範囲を引くドラッグが、クリックの遊び ([`CLICK_SLOP_PX`]) を越えて動いたか。`(beats, zoom)` = 押した所からの拍と、1 拍の px。
#[must_use]
pub fn range_drag_moved((beats, zoom): (f64, f32), dy_px: f32) -> bool {
    (beats * f64::from(zoom)).abs() + f64::from(dy_px).abs() >= f64::from(CLICK_SLOP_PX)
}

/// クオンタイズ: content-local 拍 `content_beat` (content の原点 = song 拍 `origin`、
/// `Clip::content_origin_beat`) を、**曲の拍 0 を原点にした** `unit` 拍の格子へ寄せて content-local 拍で返す。
/// clip が格子の上から始まらなくても、曲の上で格子に載る (ドラッグのスナップと同じ絶対位置)。
/// 最寄りの線が content の先頭 (local 0 — model が持てる最小位置) より前なら、先頭以降で最初の線。
#[must_use]
pub fn quantize_content_beat(content_beat: f64, origin: f64, unit: f64) -> f64 {
    let snapped = round_to_grid(origin + content_beat, unit);
    let first_line = (origin / unit).ceil() * unit;
    (snapped.max(first_line) - origin).max(0.0)
}

/// 窓の端で格子の線を引くときの許容 (格子の数で数える。浮動小数の誤差で端ちょうどの線を飛ばさない)。
const GRID_LINE_EPS: f64 = 1e-9;

/// [`quantize_content_beat`] の、clip の窓 `[w0, w1)` (content-local 拍、`Clip::content_window`) の中に
/// 留める版 (ノートの始まり用)。寄せた先が窓の前なら窓の中で最初の線、窓の終わり以降なら窓の中で最後の線へ
/// (窓の外へ出たノートは描かれも鳴りもしない)。窓の中に線が 1 本も無ければ `content_beat` のまま。
/// 窓の外から始まっていた値は窓に縛らない。左端を外へ伸ばしたクリップの中身は、負の拍もとる。
#[must_use]
pub fn quantize_content_beat_in_window(content_beat: f64, origin: f64, unit: f64, (w0, w1): (f64, f64)) -> f64 {
    let snapped = round_to_grid(origin + content_beat, unit) - origin;
    if !(content_beat >= w0 - GRID_LINE_EPS * unit && content_beat < w1) {
        return snapped;
    }
    let lo = ((origin + w0) / unit - GRID_LINE_EPS).ceil() * unit - origin;
    let hi = (((origin + w1) / unit - GRID_LINE_EPS).ceil() - 1.0) * unit - origin;
    if lo > hi {
        return content_beat;
    }
    snapped.clamp(lo, hi)
}

/// グリッド線 `phase + k * unit` (k は整数) のうち、開区間 `(start, end)` に入るものを昇順で返す。
///
/// 端ちょうどの線は含めない (そこで切っても片ができない)。 `unit` が正の有限値でない /
/// 区間が空なら空。 曲の拍 0 を原点にしたグリッドを content-local 拍で引くときは
/// `phase = -Clip::content_origin_beat()` を渡す。
#[must_use]
pub fn grid_lines_within(unit: f64, phase: f64, start: f64, end: f64) -> Vec<f64> {
    let finite = unit.is_finite() && phase.is_finite() && start.is_finite() && end.is_finite();
    if !finite || unit <= 0.0 || end <= start {
        return Vec::new();
    }
    #[allow(clippy::cast_possible_truncation)]
    let first = ((start - phase) / unit).floor() as i64;
    #[allow(clippy::cast_possible_truncation)]
    let last = ((end - phase) / unit).ceil() as i64;
    #[allow(clippy::cast_precision_loss)]
    (first..=last)
        .map(|k| phase + k as f64 * unit)
        .filter(|&b| b > start && b < end)
        .collect()
}

/// `Adaptive` の単位 (拍)。snap ([`SnapConfig::beat_unit`]) と表示グリッド (daw_gui
/// `bar_beat_grid` の `GridLines::Unit`) の両方がこの 1 関数から値を取る =
/// 「見えている線に吸着する」を構造で保証する。
///
/// 梯子 (細 → 粗): `1/128 … 1/2` 拍 → `1` 拍 → 小節を 2 で割り続けて整数拍 (> 1) になる段
/// (4/4 なら 2 拍、 6/4 なら 3 拍、 3/4 には無い) → `1 bar` → `2 bar` → `4 bar` … 。
/// `zoom * unit >= MIN_VISIBLE_GRID_PX` を満たす最も細かい段を選ぶ (どの段も満たさない極端な
/// zoom out は最粗段)。旧実装は 1 拍で止まっていたため、小節線しか見えない zoom でも 1 拍に
/// 吸着していた。
#[must_use]
pub fn adaptive_unit_beats(zoom_x_px_per_beat: f32, beats_per_bar: f64) -> f64 {
    let zoom = f64::from(zoom_x_px_per_beat.max(0.001));
    let bar = if beats_per_bar.is_finite() && beats_per_bar >= 1.0 { beats_per_bar } else { 4.0 };
    let fits = |unit: f64| zoom * unit >= MIN_VISIBLE_GRID_PX;
    // 拍以下: 1/128 → … → 1/2 → 1 (2 のべき乗なので浮動小数でも正確)。
    let mut unit = 1.0 / 128.0;
    while unit <= 1.0 {
        if fits(unit) {
            return unit;
        }
        unit *= 2.0;
    }
    // 拍と小節の間: bar / 2^k が整数拍 (> 1) になる段を、細い順に。
    let mut halves = [0.0_f64; 8];
    let mut n = 0;
    let mut d = bar / 2.0;
    while d > 1.0 + 1e-9 && n < halves.len() {
        if (d - d.round()).abs() < 1e-9 {
            halves[n] = d;
            n += 1;
        }
        d /= 2.0;
    }
    for &u in halves[..n].iter().rev() {
        if fits(u) {
            return u;
        }
    }
    // 小節以上: bar × 2^k。
    let mut u = bar;
    for _ in 0..MAX_BAR_DOUBLINGS {
        if fits(u) {
            return u;
        }
        u *= 2.0;
    }
    u
}
