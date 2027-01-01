//! handler::arrange_zoom — アレンジ (とクリップエディタ) の横ズームの範囲 (px / 拍) と、決めた拍・行を画面いっぱいに
//! 収めるズーム (`Z` の横と縦 / ホイールボタンのドラッグ)。
//!
//! 横の上限は「1 サンプルが [`ARRANGE_MAX_PX_PER_SAMPLE`] px」 を、曲で一番遅いテンポ (1 拍が最も多くの
//! サンプルを持つ所) と engine のサンプルレートで px / 拍 に直した値。テンポカーブがあっても
//! 曲のどこでもサンプル単位まで寄れる (速い所ではそれより少し寄れる)。

use common::model::{AutomationLaneKey, LaneRef};

use crate::app_types::{
    ARRANGE_MAX_PX_PER_SAMPLE, ARRANGE_ZOOM_MIN, MIN_ARRANGE_ROW_H, MIN_AUDIO_EDITOR_VIEW_LEN_BEATS,
};
use crate::state::AppData;
use crate::widgets::arrangement::ArrangementRowKey;

/// これより狭いアレンジにはズームを合わせない (px)。
const MIN_CANVAS_PX: f32 = 16.0;

impl AppData {
    /// アレンジの横ズームが取れる範囲 `(min, max)` (px / 拍)。ホイール / 状態の復元 / Fit / Z が
    /// すべてここで clamp する。
    #[must_use]
    pub fn arrange_zoom_range(&self) -> (f32, f32) {
        let secs_per_beat = match self.tempo_map_cached().as_ref() {
            Some(m) => m.max_seconds_per_beat(),
            None => 60.0 / f64::from(self.cur.song_doc.song().bpm.max(1.0)),
        };
        let samples_per_beat = secs_per_beat * f64::from(self.ipc.sample_rate.max(1));
        #[allow(clippy::cast_possible_truncation)]
        let max = (samples_per_beat * ARRANGE_MAX_PX_PER_SAMPLE) as f32;
        (ARRANGE_ZOOM_MIN, max.max(ARRANGE_ZOOM_MIN))
    }

    /// クリップエディタ (Audio / Automation Editor) が幅 `width_px` で寄れる限界の表示幅 (拍)。
    /// アレンジのズーム上限 ([`Self::arrange_zoom_range`]) と同じ px / 拍 になる幅。
    #[must_use]
    pub fn clip_editor_min_view_len(&self, width_px: f32) -> f64 {
        let max_px_per_beat = f64::from(self.arrange_zoom_range().1);
        (f64::from(width_px) / max_px_per_beat).max(MIN_AUDIO_EDITOR_VIEW_LEN_BEATS)
    }

    /// アレンジに見えている拍数。幅は前フレームの描画値 (まだ描いていなければ 0)。
    #[must_use]
    pub fn arrange_visible_beats(&self) -> f64 {
        f64::from(self.cur.peph.last_arrange_lanes_size.0 / self.cur.view.look.arrange_zoom_x.max(f32::MIN_POSITIVE))
    }

    /// `zoom` を [`Self::arrange_zoom_range`] に収める。
    #[must_use]
    pub fn clamp_arrange_zoom(&self, zoom: f32) -> f32 {
        let (lo, hi) = self.arrange_zoom_range();
        zoom.clamp(lo, hi)
    }

    /// `start..end` 拍をアレンジの幅いっぱいに映す。寄れる限界を超えるなら限界のまま真ん中に、引ける限界を超えるなら
    /// 頭から映す。
    fn show_arrange_beats(&mut self, start: f64, end: f64) {
        let lanes_w = self.cur.peph.last_arrange_lanes_size.0;
        #[allow(clippy::cast_possible_truncation)]
        let zoom = self.clamp_arrange_zoom((f64::from(lanes_w) / (end - start)) as f32);
        self.cur.view.look.arrange_zoom_x = zoom;
        let visible = f64::from(lanes_w / zoom);
        let margin = (visible - (end - start)).max(0.0) * 0.5;
        self.cur.view.look.arrange_scroll_beat = (start - margin).max(0.0);
    }

    /// 積んだ行 (`last_arrange_rows`) の `first..=last` を、アレンジの高さいっぱいに映す。
    ///
    /// レーンの行の高さは据え置き、残りをトラックの行で割る (Ardour `Editor::fit_tracks` の `child_heights` と同じ)。
    /// それでトラックの行が等分より低くなる (レーンが高すぎる) か、トラックの行が無いなら、全部の行で等分する —
    /// レーンだけで画面が埋まっていると、広げたい行が最小の高さまで縮む。
    fn show_arrange_rows(&mut self, first: usize, last: usize) {
        let lanes_h = self.cur.peph.last_arrange_lanes_size.1;
        let rows = self.cur.peph.last_arrange_rows.clone();
        let span = &rows[first..=last];
        let lane_keys: Vec<AutomationLaneKey> = span
            .iter()
            .filter_map(|r| match r.key {
                ArrangementRowKey::Lane(k) => Some(k),
                ArrangementRowKey::Track(_) => None,
            })
            .collect();
        let lanes_px: f32 =
            span.iter().filter(|r| matches!(r.key, ArrangementRowKey::Lane(_))).map(|r| r.height).sum();
        let tracks = span.len() - lane_keys.len();
        #[allow(clippy::cast_precision_loss)]
        let (share, tracks_f) = (lanes_h / span.len() as f32, tracks as f32);
        let keep_lanes = tracks > 0 && (lanes_h - lanes_px) / tracks_f >= share;
        let mut lanes_px = lanes_px;
        if !keep_lanes {
            // レーンの行高は整数 px。余りは上のレーンから 1 px ずつ (トラックの行があれば、そちらが吸う)。
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let px = share.max(MIN_ARRANGE_ROW_H).min(f32::from(u16::MAX)) as u16;
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]
            let spare =
                if tracks == 0 { (lanes_h - f32::from(px) * lane_keys.len() as f32).max(0.0) as usize } else { 0 };
            lanes_px = 0.0;
            for (i, key) in lane_keys.iter().enumerate() {
                let px = px.saturating_add(u16::from(i < spare));
                lanes_px += f32::from(px);
                self.cur.view.look.automation_lane_row_overrides.insert(*key, px);
            }
            // 前のズームで広げた行も覚えておく (次の `Z` が全部戻す)。
            let fill = &mut self.cur.peph.zoom_lane_fill;
            fill.retain(|k| !lane_keys.contains(k));
            fill.extend(lane_keys);
        }
        if tracks == 0 {
            // 上の行の高さは変わらない。
            self.cur.view.look.arrange_track_top = span[0].content_top.max(0.0);
            return;
        }
        // 上限は設けない (viewport の高さそのものが実質の上限、fit と同じ)。
        let row_h = ((lanes_h - lanes_px) / tracks_f).max(MIN_ARRANGE_ROW_H);
        self.cur.view.look.track_row_overrides.clear();
        self.cur.view.look.arrange_track_row_h = row_h;
        // 新しい行高で数え直した、先頭の行より上の高さの合計。
        self.cur.view.look.arrange_track_top = rows[..first]
            .iter()
            .map(|r| if matches!(r.key, ArrangementRowKey::Track(_)) { row_h } else { r.height })
            .sum();
    }

    /// アレンジの `beats` 拍と、`rows` (上端と下端の行) を画面いっぱいに映す (ホイールボタンのドラッグ)。`None` の向きは
    /// 動かさない。`X` の 1 回で両方戻る。
    pub(crate) fn zoom_arrange_to_area(
        &mut self,
        beats: Option<(f64, f64)>,
        rows: Option<(ArrangementRowKey, ArrangementRowKey)>,
    ) {
        let (w, h) = self.cur.peph.last_arrange_lanes_size;
        let at = |key| self.cur.peph.last_arrange_rows.iter().position(|r| r.key == key);
        let beats = beats.filter(|(start, end)| end > start && w >= MIN_CANVAS_PX);
        let rows = rows.and_then(|(a, b)| at(a).zip(at(b))).filter(|_| h >= MIN_CANVAS_PX);
        if beats.is_none() && rows.is_none() {
            return;
        }
        self.cancel_follow_on_manual_view_change();
        let before = self.capture_arrange_view();
        self.cur.peph.arrange_zoom_history.push(before);
        if let Some((start, end)) = beats {
            self.show_arrange_beats(start, end);
        }
        if let Some((a, b)) = rows {
            self.show_arrange_rows(a.min(b), a.max(b));
        }
    }

    /// `Z` 1 段目: 対象面 (`automation`) の選択素材の拍を幅いっぱいに横ズームする。適用したら `true`、選択無し /
    /// canvas 過小なら `false` (view 不変)。
    ///
    /// **横だけ。行高には他人の分まで触らない**: `automation_lane_row_overrides` には縦ズームが広げた行だけでなく
    /// fit (`X`) が縮めた行高も同居するので、捨てるのは自分が広げた行 (`zoom_lane_fill`) だけ。map ごと捨てると、
    /// 1 回目の Z でレーンだけ急に高くなる (実機で報告)。
    pub(crate) fn zoom_arrange_horizontal(&mut self, automation: bool) -> bool {
        let Some((start, end)) = self.arrange_selection_beat_span(automation) else {
            return false;
        };
        if self.cur.peph.last_arrange_lanes_size.0 < MIN_CANVAS_PX {
            return false;
        }
        for key in std::mem::take(&mut self.cur.peph.zoom_lane_fill) {
            self.cur.view.look.automation_lane_row_overrides.remove(&key);
        }
        let before = self.capture_arrange_view();
        self.cur.peph.arrange_zoom_history.push(before);
        // 選んだものが幅の ~92% を占めるように余白を取る (短いものでも拡大しすぎないよう、最小 0.5 拍)。
        let pad = ((end - start) * 0.04).max(0.5);
        self.show_arrange_beats(start - pad, end + pad);
        true
    }

    /// `Z` 2 段目: 選んだ行を高さいっぱいに縦ズームする。適用したら `true`、対象が見えている行に無い / canvas 過小なら
    /// `false` (view 不変)。
    pub(crate) fn zoom_arrange_vertical(&mut self, automation: bool) -> bool {
        if self.cur.peph.last_arrange_lanes_size.1 < MIN_CANVAS_PX {
            return false;
        }
        let Some((first, last)) = self.selected_lane_span(automation).or_else(|| self.selected_track_span(automation)) else {
            return false;
        };
        let before = self.capture_arrange_view();
        self.cur.peph.arrange_zoom_history.push(before);
        self.show_arrange_rows(first, last);
        true
    }

    /// オートメーションのレーンだけを選んでいるとき (クリップを選んだ / レーンの上に範囲を引いた)、それらの行の範囲
    /// (`last_arrange_rows` の両端)。別のトラックのレーンにまたがり、間にトラックの行が挟まるなら、最後に選んだレーン
    /// だけ。トラックの行も選んでいる / 行が見えていないなら `None`。
    fn selected_lane_span(&self, automation: bool) -> Option<(usize, usize)> {
        let keys: Vec<AutomationLaneKey> = if automation {
            self.cur.selection.selected_automation_clips.iter().map(|k| k.lane_key()).collect()
        } else {
            let lanes = &self.cur.selection.time.as_ref()?.lanes;
            lanes.iter().map(|l| if let LaneRef::Automation(k) = l { Some(*k) } else { None }).collect::<Option<_>>()?
        };
        let rows = &self.cur.peph.last_arrange_rows;
        let at = |key: &AutomationLaneKey| rows.iter().position(|r| r.key == ArrangementRowKey::Lane(*key));
        let (first, last) = (keys.iter().filter_map(at).min()?, keys.iter().filter_map(at).max()?);
        if rows[first..=last].iter().all(|r| matches!(r.key, ArrangementRowKey::Lane(_))) {
            return Some((first, last));
        }
        keys.iter().rev().find_map(at).map(|i| (i, i))
    }

    /// 対象面 (`automation`) の選択素材が乗っているトラック群の行の範囲 (`last_arrange_rows` の両端)。
    ///
    /// 上端は最初のトラックの行、下端は最後のトラックが開いているレーンの行まで。選択と選択の間に挟まる選んでいない
    /// トラックの行も入る (画面上そこに居るので収める対象)。マスターのレーンのクリップは master 行に対応する。
    /// 選択無し / どれも見えている行に居ないなら `None`。
    fn selected_track_span(&self, automation: bool) -> Option<(usize, usize)> {
        let tracks: Vec<u32> = if automation {
            self.cur.selection.selected_automation_clips.iter().map(|k| k.track).collect()
        } else {
            self.cur.selection.time.as_ref()?.track_ids().collect()
        };
        let rows = &self.cur.peph.last_arrange_rows;
        let first = rows.iter().position(|r| matches!(r.key, ArrangementRowKey::Track(id) if tracks.contains(&id)))?;
        let last = rows.iter().rposition(|r| tracks.contains(&r.key.lane_ref().track_id()))?;
        Some((first, last))
    }
}
