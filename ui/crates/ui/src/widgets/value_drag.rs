//! 値つまみ (knob / fader / slider) が共有するドラッグの 1 本: press → 相対移動 → release / Esc / ダブルクリック。
//!
//! 値はどれも `0.0..=1.0` の正規化ドメイン。widget ごとに違うのは **つかめる範囲・向き・感度・吸着** だけなので、
//! それを [`ValueDragSpec`] で渡す。描画と `Edit` の発行は widget 側が [`ValueDrag`] を読んで行う。
//!
//! - ダブルクリック (~300ms × 5px 以内の 2 回目 press) で `default_value` に戻る
//! - Ctrl + ドラッグで感度 1/10。途中で押し離ししても値が跳ねないよう基準を取り直す
//! - Esc で press 時の値へ戻す (daw_01 r.md #127)
//! - 開いている popup の下ではつかまない。描かれていない間に離されたドラッグは続けない
//! - [`ModEdit`] があるとき (変調の割り当て待ち) は base でなく depth を動かす (base は非破壊、daw_01 #109 / #110)

use std::time::Instant;

use crate::id::WidgetId;
use crate::ui::Ui;
use crate::widgets::clamp_opt;
use crate::widgets::scrubable_number::ModEdit;

/// ダブルクリック判定の時間しきい値 (ms)。
pub(crate) const DOUBLE_CLICK_MS: u128 = 300;
/// ダブルクリック判定の位置しきい値 (px)。
pub(crate) const DOUBLE_CLICK_PX: f32 = 5.0;
/// Ctrl + ドラッグ時の感度倍率 (1/10)。
pub const FINE_DRAG_SCALE: f32 = 0.1;
/// depth-edit gesture を「実 drag」 と見なす最小移動量 (px、 軸方向)。 これ未満の press→release は
/// micro-jitter として depth Edit を発火させず `mod_dragging` も立てない (scrubable_number #107 と同義)。
/// base の drag の遊びは widget ごと ([`ValueDragSpec::slop_px`])。
const DRAG_THRESHOLD_PX: f32 = 4.0;

/// 値が増える向き。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DragAxis {
    /// 上へ動かすと増える (knob / 縦 fader)。
    Up,
    /// 右へ動かすと増える (slider)。
    Right,
}

impl DragAxis {
    /// 増える向きを正にした座標 (px)。
    fn coord(self, (px, py): (f32, f32)) -> f32 {
        match self {
            Self::Up => -py,
            Self::Right => px,
        }
    }
}

/// 零点吸着 (detent) の写像。 ドラッグ座標 (raw) と値の間に「`target` で平らな区間」を挟む
/// piecewise-linear 写像で、 `plateau` がその区間の幅 (値単位、 target の左右へ半分ずつ)。
///
/// Ardour は incremental な motion delta から pixel を食う実装 (`_dead_zone_delta` に蓄積) だが、
/// ここは **anchor からの絶対 delta** で値を出すので、 同じ体感を **状態を持たない純関数**
/// で作る (蓄積器が要らず、 mid-drag の再 anchor / release と干渉しない)。 `plateau == 0` で
/// 恒等写像 (= detent 無効) に退化する。
#[derive(Debug, Clone, Copy)]
pub(crate) struct Detent {
    pub target: f64,
    pub plateau: f64,
}

impl Detent {
    /// 値 → raw ドラッグ座標 ([`Self::value_of`] の逆写像)。 `value_of(raw_of(v)) == v` なので
    /// **掴んだ瞬間に値が跳ねない**。 ちょうど target 上の値は plateau の中心に置く (= どちら
    /// 向きにも半幅ぶん粘る = 対称)。
    pub fn raw_of(self, value: f64) -> f64 {
        let half = self.plateau * 0.5;
        if value < self.target {
            value - half
        } else if value > self.target {
            value + half
        } else {
            self.target
        }
    }

    /// raw ドラッグ座標 → 値。 `target ± plateau/2` の区間は `target` に張り付き、 外側は
    /// 平行移動 (傾き 1 のまま) なので連続。
    pub fn value_of(self, raw: f64) -> f64 {
        let half = self.plateau * 0.5;
        if raw < self.target - half {
            raw + half
        } else if raw > self.target + half {
            raw - half
        } else {
            self.target
        }
    }
}

/// フレーム間で保持するドラッグの状態。
#[derive(Debug, Default)]
pub(crate) struct ValueDragState {
    anchor: Option<DragAnchor>,
    /// 直近のクリック (ダブルクリック判定用)。
    last_click: Option<ClickRecord>,
    /// drag 開始時の base 値 (Esc で戻す先 / release で「動いたか」を見る基準)。
    initial_value: Option<f32>,
    /// press からの最大移動量 (px、軸方向)。 depth gesture の閾値に使う。
    distance: f32,
    /// base の drag が遊びを越えて動き出したか。 越えるまでは値を出さない。
    moved: bool,
}

#[derive(Debug, Clone, Copy)]
struct DragAnchor {
    /// 押下 / 再 anchor 時の座標 ([`DragAxis::coord`])。
    coord: f32,
    /// 押下 / 再 anchor 時の基準値。 base gesture は値、 depth gesture は depth (= `ModEdit::current_depth`)。
    value: f64,
    /// 押下 / 再 anchor 時の Ctrl 状態。
    ctrl: bool,
    /// depth-edit で始まったか。 gesture 途中で固定 (arm 変化に不追従)。
    depth_drag: bool,
}

impl DragAnchor {
    /// anchor からの移動量を値 / depth の delta に変換する。
    fn delta(&self, coord: f32, units_per_px: f32) -> f64 {
        let scale = if self.ctrl { FINE_DRAG_SCALE } else { 1.0 };
        f64::from((coord - self.coord) * units_per_px * scale)
    }
}

#[derive(Debug, Clone, Copy)]
struct ClickRecord {
    when: Instant,
    pos: (f32, f32),
}

/// widget ごとの違い。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ValueDragSpec {
    /// つかめるか (press の位置が当たっているか)。
    pub grabs: bool,
    pub axis: DragAxis,
    /// base の感度 (値 / px)。 depth も `ModEdit::depth_sensitivity` が無ければこれ。
    pub units_per_px: f32,
    /// 今の値 (0..=1)。
    pub value: f32,
    /// ダブルクリックで戻る値、かつ吸着先 (0..=1)。
    pub default_value: f32,
    /// `default_value` に張り付く総移動量 (px、 0 = 吸着なし)。 Ctrl 中も同じ px で抜けられる
    /// (Ardour / x42 robtk とも modifier で deadzone を縮めない)。
    pub detent_px: f64,
    /// base の drag が動き出すまでの遊び (px、 0 = 無し)。 越えた分だけ動くので値は跳ねない。
    pub slop_px: f32,
}

/// 1 フレームぶんの結果。
#[derive(Debug, Clone, Copy)]
pub(crate) struct ValueDrag {
    /// 描く値: リセット > base drag > 入力値。
    pub displayed_value: f32,
    /// 描く depth (depth gesture 中だけ動く)。
    pub displayed_depth: f64,
    /// base の drag 中 (depth gesture とは排他)。
    pub dragging: bool,
    /// depth の drag 中 (閾値を超えてから)。
    pub mod_dragging: bool,
    /// depth gesture がこのフレームの press をつかんだ。
    pub grabbed_depth_press: bool,
    /// 発行する base の値。
    pub emit_value: Option<f32>,
    /// 発行する depth。
    pub emit_depth: Option<f64>,
}

impl<M: ?Sized + 'static> Ui<'_, M> {
    /// ドラッグを 1 フレーム進める。 press をつかんだら `wid` を所有者として名乗る ([`crate::click`])。
    pub(crate) fn value_drag(
        &mut self,
        wid: WidgetId,
        spec: &ValueDragSpec,
        mod_edit: Option<&ModEdit<'_, M>>,
    ) -> ValueDrag {
        let pointer = self.pointer;
        let ValueDragSpec { axis, value, default_value, .. } = *spec;
        let depth_mode = mod_edit.is_some();
        let current_depth = mod_edit.map_or(0.0, |e| e.current_depth);
        let depth_range = mod_edit.and_then(|e| e.depth_range);
        let depth_units_per_px = mod_edit.and_then(|e| e.depth_sensitivity).unwrap_or(spec.units_per_px);
        let coord = pointer.pos.map(|p| axis.coord(p));
        let grabbed = pointer.primary_just_pressed && pointer.pos.is_some()
            && spec.grabs
            && !self.pointer_blocked_by_modal_popup();
        // 生の pointer で見る (他の窓や modal の下では `self.pointer` が隠れる)。
        let raw = self.pointer_raw;
        let button_idle = !raw.primary_pressed && !raw.primary_just_pressed && !raw.primary_just_released;
        // 値を raw 座標へ写してから delta を足し、 値へ戻す (plateau の中は `default_value` に張り付く)。
        let base_at = |anchor: &DragAnchor, coord: f32| -> f32 {
            let scale = if anchor.ctrl { f64::from(FINE_DRAG_SCALE) } else { 1.0 };
            let detent = Detent {
                target: f64::from(default_value),
                plateau: spec.detent_px * f64::from(spec.units_per_px) * scale,
            };
            let raw = detent.raw_of(anchor.value) + anchor.delta(coord, spec.units_per_px);
            #[allow(clippy::cast_possible_truncation)]
            let v = detent.value_of(raw) as f32;
            v.clamp(0.0, 1.0)
        };

        let mut reset_fired = false;
        let mut cancel_restore: Option<f32> = None;
        // (press 時の値, 離した位置の値)
        let mut released: Option<(f32, f32)> = None;
        let mut release_depth: Option<f64> = None;
        let drag_cancel = self.drag_cancel_requested();
        let now = self.now;
        let state: &mut ValueDragState = self.widget_state(wid);

        // 描かれていない間に離された (release を見ていない) drag は続けない (`take_drag_in_rect` と同じ)。
        if button_idle {
            state.anchor = None;
        }

        if drag_cancel && let Some(anchor) = state.anchor.take() {
            let init = state.initial_value.take();
            state.distance = 0.0;
            // depth gesture は anchor を捨てるだけ (最終確定発火をしない)。
            if !anchor.depth_drag && state.moved {
                cancel_restore = init;
            }
        }

        if grabbed && let Some(pos) = pointer.pos {
            let is_double = state.last_click.is_some_and(|c| {
                now.duration_since(c.when).as_millis() < DOUBLE_CLICK_MS
                    && (c.pos.0 - pos.0).hypot(c.pos.1 - pos.1) < DOUBLE_CLICK_PX
            });
            state.distance = 0.0;
            state.moved = false;
            if is_double && !depth_mode {
                // リセット。 drag は始めない。 3 連クリックの誤動作防止のため last_click も消す。
                // depth-edit 中は base を触らないので、 ここへ来ず通常 press として扱う。
                state.last_click = None;
                state.anchor = None;
                state.initial_value = None;
                reset_fired = true;
            } else {
                state.last_click = Some(ClickRecord { when: now, pos });
                state.anchor = Some(DragAnchor {
                    coord: axis.coord(pos),
                    value: if depth_mode { current_depth } else { f64::from(value) },
                    ctrl: pointer.modifiers.ctrl,
                    depth_drag: depth_mode,
                });
                state.initial_value = Some(value);
            }
        }

        if let (Some(anchor), Some(coord)) = (state.anchor.as_mut(), coord) {
            // Ctrl を押し離ししたら基準を取り直す (しないと累積 delta 全体に新しい感度が掛かって跳ねる)。
            if pointer.modifiers.ctrl != anchor.ctrl {
                anchor.coord = coord;
                anchor.value = if anchor.depth_drag { current_depth } else { f64::from(value) };
                anchor.ctrl = pointer.modifiers.ctrl;
            }
            let delta = coord - anchor.coord;
            state.distance = state.distance.max(delta.abs());
            if !anchor.depth_drag && !state.moved && delta.abs() > spec.slop_px {
                state.moved = true;
                anchor.coord += spec.slop_px.copysign(delta);
            }
        }

        if pointer.primary_just_released {
            let init = state.initial_value.take();
            let distance = std::mem::take(&mut state.distance);
            match state.anchor.take() {
                Some(anchor) if anchor.depth_drag => {
                    // per-frame は anchor が無くなる release frame で fire しないため、 最終位置から
                    // depth を 1 度確定する。
                    if distance >= DRAG_THRESHOLD_PX && let Some(coord) = coord {
                        let depth = anchor.value + anchor.delta(coord, depth_units_per_px);
                        release_depth = Some(clamp_opt(depth, depth_range));
                    }
                }
                // 入力値 (`value`) は使わない: 再生中のレーンの値が渡っていると、それを書いてしまう。
                Some(anchor) if state.moved => {
                    released = init.zip(coord.map(|c| base_at(&anchor, c)));
                }
                _ => {}
            }
        }
        let (anchor, distance, moved) = (state.anchor, state.distance, state.moved);

        if grabbed {
            self.claim_press(wid);
        }

        let base_anchor = anchor.filter(|a| !a.depth_drag);
        let depth_anchor = anchor.filter(|a| a.depth_drag);
        let displayed_value = if reset_fired {
            default_value
        } else if let Some((_, last)) = released {
            last
        } else if let (Some(anchor), Some(coord)) = (base_anchor.filter(|_| moved), coord) {
            base_at(&anchor, coord)
        } else {
            value
        };

        // `mod_dragging` と同じ閾値で gate する: caller は `mod_dragging` の立ち上がりで undo を束ねるので、
        // 立つ前に depth を出すとその値が束ねる外で別の step になる。
        let mod_dragging = depth_anchor.is_some() && distance >= DRAG_THRESHOLD_PX;
        let displayed_depth = match (depth_anchor.filter(|_| mod_dragging), coord) {
            (Some(anchor), Some(coord)) => {
                clamp_opt(anchor.value + anchor.delta(coord, depth_units_per_px), depth_range)
            }
            _ => current_depth,
        };

        // 発行する値。 release frame は離した位置の値を 1 度だけ出す (動かさず離したら何も出さない)。
        let changed = |from: f32, to: f32| ((from - to).abs() > f32::EPSILON).then_some(to);
        let emit_value = if let Some(init) = cancel_restore {
            changed(value, init)
        } else if let Some((init, last)) = released {
            changed(init, last).or(changed(value, last))
        } else {
            changed(value, displayed_value)
        };
        let emit_depth = release_depth
            .or(depth_anchor.map(|_| displayed_depth))
            .filter(|d| (d - current_depth).abs() > f64::EPSILON);

        ValueDrag {
            displayed_value,
            displayed_depth,
            dragging: base_anchor.is_some(),
            mod_dragging,
            grabbed_depth_press: grabbed && depth_mode,
            emit_value,
            emit_depth,
        }
    }
}
