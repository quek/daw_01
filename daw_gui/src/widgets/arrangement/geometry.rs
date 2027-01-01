//! S4b Phase D: arrangement widget の幾何 / hit-test helper 群 (レイアウト・座標変換・
//! automation lane hit-test)。 型・session は `use super::*` で親から継承する。

use super::*;
use super::span::beat_span_x;

/// M14 Phase 63n-1 (#028): visible track 群の prefix sum row top (`tops.len() == visible_tracks.len() + 1`)。
/// `tops[i]` = i 番目 track 上端 = (i-1) 番目 track 下端、 `tops[i+1] - tops[i]` で i 番目の expanded
/// 高さ (= `track_row_height(visible_tracks[i], track_row_h)`)。 lane 0 個 = `tops[i] = lanes_y -
/// track_top + i * track_row_h` と等価 (= 既存挙動完全互換)。 描画 / hit-test 全箇所が共有する SSoT。
#[must_use]
pub fn visible_track_row_tops(
    visible_tracks: &[ArrangementTrack],
    lanes_y: f32,
    track_top: f32,
    track_row_h: f32,
) -> Vec<f32> {
    let mut tops = Vec::with_capacity(visible_tracks.len() + 1);
    let mut y = lanes_y - track_top;
    tops.push(y);
    for t in visible_tracks {
        y += track_row_height(t, track_row_h);
        tops.push(y);
    }
    tops
}

/// r.md #63: visible track 群 (先頭に master 行が prepend 済) が縦に積む行を **描画順** に列挙する。
///
/// `visible_track_row_tops` が track 単位の prefix sum なのに対し、 こちらは track 行と展開中の
/// automation lane 行を 1 行ずつ展開する。 高さの計算元は同じ (`effective_track_row_h` +
/// `visible_automation_lanes` の `height_px`) なので、 `tops[i+1] - tops[i]` と
/// 「track i の行群の高さ合計」 は常に一致する。
///
/// `content_top` は content 空間 (先頭行の上端 = `0.0`、 縦スクロール `track_top` を含まない)。
/// 画面 y に直すのは caller の責務 (`lanes.y - track_top + content_top`)。
#[must_use]
pub fn arrangement_row_layout(
    visible_tracks: &[ArrangementTrack],
    track_row_h: f32,
) -> Vec<ArrangementRow> {
    let lane_rows: usize = visible_tracks.iter().map(|t| visible_automation_lanes(t).count()).sum();
    let mut rows = Vec::with_capacity(visible_tracks.len() + lane_rows);
    let mut y = 0.0f32;
    for t in visible_tracks {
        let h = effective_track_row_h(t, track_row_h);
        rows.push(ArrangementRow { key: ArrangementRowKey::Track(t.id), content_top: y, height: h });
        y += h;
        for (_, lane) in visible_automation_lanes(t) {
            let lh = f32::from(lane.height_px);
            rows.push(ArrangementRow {
                key: ArrangementRowKey::Lane(common::model::AutomationLaneKey {
                    track: t.id,
                    lane: lane.id,
                }),
                content_top: y,
                height: lh,
            });
            y += lh;
        }
    }
    rows
}

/// r.md #53: 水平スクロールの原点をデバイスピクセル境界に載せる。**時間軸で唯一の丸め点**。
///
/// 追従スクロール (`FollowMode::Scroll`) は playhead を連続値で追うので、素のままだと
/// 全クリップの x が毎フレーム任意の小数になる。1px 幅の枠線はサブピクセル位相によって
/// 「1 列くっきり ↔ 2 列に分かれてにじむ」を往復するので、これが左右エッジのチラつきに
/// 見える (`rect.wgsl` の AA を直しても、位相が動き続ける限り鮮鋭度は脈動する)。
///
/// ブラウザの合成器 (Firefox bug 1451439 / Chromium の RenderingIndependentScrollOffsets)
/// も Ardour の canvas も、**共有される平行移動を 1 箇所だけ丸める** ことでこれを避ける。
/// ここがその 1 箇所で、描画も hit-test も必ずこの戻り値を経由する。
///
/// **各アイテムの端は丸めない**。端ごとに丸めると幅が 1px 揺れるうえ、line で描く
/// グリッド線と rect で描くクリップ枠で丸め規則が分裂する (= Firefox 1451439 の
/// root cause そのもの)。原点だけ整数にすれば、スクロール中の全要素は整数ピクセルの
/// **剛体平行移動**になり、各要素のサブピクセル位相は固定される。
///
/// モデル側 (`ui_prefs.arrange_scroll_beat`) は連続値のまま保つ (追従の計算と表示の
/// 丸めを混ぜない)。
/// `lanes_w` / `zoom` から `clip_to_rect` と**同一の** `beat_to_px` を導くので、
/// 呼び出し側 (view_build / file drop の逆変換) は必ずここを通す。
#[must_use]
pub fn pixel_snapped_scroll_beat(scroll_beat: f64, lanes_w: f32, zoom: f32) -> f64 {
    let beat_to_px = f64::from(lanes_w) / view_len_beats(lanes_w, zoom).max(1e-6);
    if !beat_to_px.is_finite() || beat_to_px <= 0.0 {
        return scroll_beat;
    }
    (scroll_beat * beat_to_px).round() / beat_to_px
}

/// `ArrangementView::len_beats` (= lanes 幅に収まる拍数)。`clip_to_rect` の
/// `beat_to_px = lanes.w / len_beats` と対で 1 つの写像を成す。
#[must_use]
pub fn view_len_beats(lanes_w: f32, zoom: f32) -> f64 {
    f64::from(lanes_w / zoom)
}

/// (track_row_top, track_row_h, clip) → screen rect (lanes 範囲、horizontal clip 形状)。
/// M14 Phase 63n-1 (#028): row_top は caller が `tops[visible_idx]` で渡す前提
/// (lane 込みの prefix sum)。 `track_row_h` は **MIDI/Audio clip 行の高さのみ** (= `view.track_row_h`、
/// lane 高さは含まない)。
#[must_use]
pub fn clip_to_rect(
    track_row_top: f32,
    track_row_h: f32,
    clip: &ClipView,
    view: ArrangementView,
    lanes: Rect,
) -> Rect {
    let beat_to_px = f64::from(lanes.w) / view.len_beats.max(1e-6);
    let (x, w) = beat_span_x(lanes.x, clip.start_beat - view.start_beat, clip.len_beats, beat_to_px, lanes);
    let h = (track_row_h - CLIP_V_PAD_PX * 2.0).max(2.0);
    Rect { x, y: track_row_top + CLIP_V_PAD_PX, w, h }
}

/// 行の中で clip 矩形が上下に空ける余白 (px)。 track 行の clip (`clip_to_rect`) と
/// automation lane の clip (`ArrangementStyle::automation_clip_v_pad_px` の既定) の SSoT。
/// 両者が違うと、 `X` で全行を同じ高さに敷き詰めたとき automation clip だけ上下に
/// 余白が残って細く見える (旧 6 px、 ユーザー報告)。
pub const CLIP_V_PAD_PX: f32 = 2.0;

/// r.md #68: clip の **中身** (波形 / MIDI ノート / fade / thumbnail) の
/// 「content-local 拍 → 画面 x」 写像。
///
/// **クリップの表示幅を分母に入れない**のがこの型の存在意義。 旧実装は
/// `clip_rect.w / clip_len_beats` (= 表示幅 ÷ クリップ長) をスケールにしていたため、
/// 端 drag のゴーストが中身を `len_new / len_old` 倍に描き、 トリムなのに
/// time-stretch した絵になっていた (r.md #68 の報告そのもの)。 縮尺は
/// **ビューのズーム 1 本** (`clip_to_rect` と同じ `lanes.w / view.len_beats`) で決まり、
/// クリップ矩形は中身を切り抜く**窓**にすぎない。
///
/// 原点は clip の **content 原点** (`start_beat - content_offset_beats`、
/// `common::model::Clip::content_origin_beat` と同じ量)。 トリム (start と offset が
/// 同量動く) でも time-stretch (`Song::stretch_clip` が offset を同じ倍率で写す) でも
/// 不変なので、 「長さがどう変わっても中身は動かない」 が式として成り立つ。
///
/// automation lane (`draw_automation_lane`) は元からこの形なので、 これで
/// arrangement 内の時間写像が 1 つに揃う。
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ContentMap {
    /// content-local 拍 0 の画面 x。**f64** で持つ: 高倍率では原点が画面から ±1e8 px 離れ、f32 で
    /// 持つと 8 px 刻みに丸まって、そこからの和 (画面内の x) まで数 px ずれる。
    pub origin_x: f64,
    /// 1 拍あたりの px。 clip 長には一切依存しない。
    pub px_per_beat: f64,
}

impl ContentMap {
    /// content-local 拍 → 画面 x。
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn x(self, content_beat: f64) -> f32 {
        self.x_f64(content_beat) as f32
    }

    /// [`Self::x`] の f64 版。画面外へ大きくはみ出す端を丸める前に切り詰める側が使う。
    #[must_use]
    pub(super) fn x_f64(self, content_beat: f64) -> f64 {
        self.origin_x + content_beat * self.px_per_beat
    }

    /// 拍長 → px 幅 (位置に依らない = 中身の密度が一定であることの表明)。
    #[must_use]
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn w(self, beats: f64) -> f32 {
        (beats * self.px_per_beat) as f32
    }
}

/// r.md #68: clip の content 原点を基準にした [`ContentMap`]。
/// `beat_to_px` は `clip_to_rect` と **同一の式**なので、 中身は必ずルーラーの
/// グリッドに載る (旧実装のインセット混入による 2px ずれも同時に消える)。
#[must_use]
#[allow(clippy::cast_possible_truncation)]
pub(super) fn content_map(clip: &ClipView, view: ArrangementView, lanes: Rect) -> ContentMap {
    let px_per_beat = f64::from(lanes.w) / view.len_beats.max(1e-6);
    let origin_beat = clip.start_beat - clip.content_offset_beats;
    ContentMap {
        origin_x: f64::from(lanes.x) + (origin_beat - view.start_beat) * px_per_beat,
        px_per_beat,
    }
}

/// 端 drag (`ResizeLeft` / `ResizeRight`) の preview `(start, len)`。
///
/// **overlay の矩形 / ゴーストの中身 / release commit の 3 箇所がこの 1 本を通る**。
/// 以前は同じ式が `draw::drag_preview_geometry` (ゴースト矩形) と `release.rs`
/// (確定) に写経されていて、片方の clamp を直すと preview ≠ commit に割れる構造
/// だった (r.md #68 の `min_len` 不一致がまさにそれ)。
///
/// `Move` は端を動かさないので anchor をそのまま返す。`min_len` より短いクリップの下限は、もとの長さ (縮める向きに引いて
/// 伸びることはない)。曲の頭より前へは出ない。
#[must_use]
pub(super) fn resize_preview_start_len(
    anchor_start: f64,
    anchor_len: f64,
    kind: ClipDragKind,
    beat_delta: f64,
    min_len: f64,
) -> (f64, f64) {
    let floor = min_len.min(anchor_len);
    match kind {
        ClipDragKind::Move => (anchor_start, anchor_len),
        ClipDragKind::ResizeRight => (anchor_start, (anchor_len + beat_delta).max(floor)),
        ClipDragKind::ResizeLeft => {
            let delta = beat_delta.max(-anchor_start).min(anchor_len - floor);
            (anchor_start + delta, anchor_len - delta)
        }
    }
}

/// 一緒に端を引くクリップ 1 つの、いまの `(start, len)`。`room` = 伸ばせる範囲 (仲間どうしは互いの手前で止まり、食い合わない)。
pub(super) fn resize_within(
    (start, len): (f64, f64),
    kind: ClipDragKind,
    beat_delta: f64,
    min_len: f64,
    room: (f64, f64),
) -> (f64, f64) {
    let (new_start, new_len) = resize_preview_start_len(start, len, kind, beat_delta, min_len);
    let (from, to) = (new_start.max(room.0), (new_start + new_len).min(room.1));
    (from, to - from)
}

/// 内部 helper: cursor 位置がこの clip のどの zone (Move / ResizeLeft / ResizeRight)
/// に該当するかを返す。`clip_hit` から呼ばれる。
///
/// 判定範囲 (x 方向): clip rect の左右 edge から **内外** ±`edge` px (= 8px 幅のハンドル帯)。
/// y 方向は clip rect 内のみ (拡張なし、隣接 track row との衝突回避)。
///
/// 短 clip (`r.w <= edge * 2.0`) は rect 内では Move 強制 (左右 edge 領域が重なって
/// 判別不能なため)、rect 外側のみ ResizeLeft / ResizeRight として扱う。
#[allow(clippy::too_many_arguments)]
pub(super) fn clip_zone_at(
    track_row_top: f32,
    track_row_h: f32,
    clip: &ClipView,
    view: ArrangementView,
    lanes: Rect,
    cx: f32,
    cy: f32,
    edge: f32,
) -> Option<ClipDragKind> {
    let r = clip_to_rect(track_row_top, track_row_h, clip, view, lanes);
    // y は clip rect 内のみ (Rect::contains の半開区間と整合)
    if cy < r.y || cy >= r.y + r.h {
        return None;
    }
    // x の拡張範囲 [r.x - edge, r.x + r.w + edge) 外は不参加
    if cx < r.x - edge || cx >= r.x + r.w + edge {
        return None;
    }
    let in_rect = cx >= r.x && cx < r.x + r.w;
    let near_left = cx < r.x + edge;
    let near_right = cx >= r.x + r.w - edge;
    let short_clip = r.w <= edge * 2.0;

    Some(if short_clip && in_rect {
        ClipDragKind::Move
    } else if near_left && (!in_rect || cx - r.x < edge) {
        ClipDragKind::ResizeLeft
    } else if near_right && (!in_rect || (r.x + r.w) - cx < edge) {
        ClipDragKind::ResizeRight
    } else {
        ClipDragKind::Move
    })
}

/// lanes 内 cursor 位置から hit する (ClipKey, ClipDragKind) を返す。
///
/// resize handle は clip rect の左右 edge から **内外** ±`resize_handle_px` の範囲
/// (= 8px 幅のハンドル帯)。短 clip (`r.w <= resize_handle_px * 2`) は rect 内は Move 強制、
/// rect 外側のみ resize 判定。
///
/// 隣接 clip (A.right == B.left) では両者の resize ハンドル帯が共有境界付近で重なる。
/// このとき **cursor が rect 内部に在る clip (in-rect) を、外側拡張ハンドル
/// (outer-extension) しか当たらない clip より無条件で優先**する。これにより A の右端を
/// 掴みたいのに B の左端 resize に奪われる問題 (#101) を解消。同 tier (両方 in-rect = overlap、
/// または両方 outer = 微小 gap) は resize edge への水平距離が近い方を採用し、同距離なら
/// 後勝ち (描画順で前面) を踏襲する。piano_roll の [`note_hit_in`](super::piano_roll) と構造同一。
#[must_use]
pub fn clip_hit(
    visible_tracks: &[ArrangementTrack],
    tops: &[f32],
    view: ArrangementView,
    lanes: Rect,
    cx: f32,
    cy: f32,
    resize_handle_px: f32,
) -> Option<(ClipKey, ClipDragKind)> {
    if !lanes.contains(cx, cy) {
        return None;
    }
    let visible_idx = track_index_from_y(cy, tops)?;
    let track = visible_tracks.get(visible_idx)?;
    let row_top = tops[visible_idx];
    // 描画 (draw_clips) と同じ per-track 実効行高で判定する。 global
    // `view.track_row_h` のままだと、 行を太らせた track のクリップ下部が
    // 「描画されているのに掴めない」 (marquee 起動 / dblclick で重複生成) になる。
    let row_h = effective_track_row_h(track, view.track_row_h);
    let mut hit: Option<(ClipKey, ClipDragKind)> = None;
    let mut hit_inside = false;
    let mut hit_edge_dist = f32::INFINITY;
    for clip in &track.clips {
        let Some(kind) =
            clip_zone_at(row_top, row_h, clip, view, lanes, cx, cy, resize_handle_px)
        else {
            continue;
        };
        let r = clip_to_rect(row_top, row_h, clip, view, lanes);
        let inside = cx >= r.x && cx < r.x + r.w;
        // resize edge への水平距離 (Move は当該 cursor 位置 = 距離 0 扱い)。
        let edge_x = match kind {
            ClipDragKind::ResizeLeft => r.x,
            ClipDragKind::ResizeRight => r.x + r.w,
            ClipDragKind::Move => cx,
        };
        let dist = (cx - edge_x).abs();
        // in-rect は outer に無条件で勝つ。同 tier は近い edge 優先 (同距離は後勝ち)。
        let better = if inside == hit_inside {
            dist <= hit_edge_dist
        } else {
            inside
        };
        if better {
            hit = Some((ClipKey { track_id: track.id, clip_id: clip.id }, kind));
            hit_inside = inside;
            hit_edge_dist = dist;
        }
    }
    hit
}

/// M14 Phase 127 (daw_01 #105): section の Arranger レーン内 rect (`clip_to_rect` の section 版)。
/// レーンは track row のような縦分割を持たないので高さは arranger レーン全高。 時間→x は ruler /
/// clips と同じ `beat_to_px` mapping を共有 (ruler / playhead / loop band と縦に揃う)。
pub(super) fn section_to_rect(section: &SectionView, view: ArrangementView, arranger: Rect) -> Rect {
    section_rect_from(section.start_beat, section.len_beats, view, arranger)
}

/// M14 Phase 127 (#105): `(start_beat, len_beats)` から Arranger レーン内 rect を計算 (`section_to_rect`
/// と drag preview 描画が共有、 preview のために temp `SectionView` を作らずに済む)。
pub(super) fn section_rect_from(start_beat: f64, len_beats: f64, view: ArrangementView, arranger: Rect) -> Rect {
    let beat_to_px = f64::from(arranger.w) / view.len_beats.max(1e-6);
    let (x, w) = beat_span_x(arranger.x, start_beat - view.start_beat, len_beats, beat_to_px, arranger);
    Rect { x, y: arranger.y, w, h: arranger.h }
}

/// M14 Phase 127 (#105): section rect 上の cursor x がどの zone (Move / ResizeLeft / ResizeRight) かを返す。
/// `clip_zone_at` の x ロジックと同一 (resize handle は rect 左右 edge から内外 ±`edge`、 短 section は
/// rect 内 Move 強制 / 外側のみ resize)。 y は arranger レーン全高なので呼び出し側の `arranger.contains`
/// で既に保証され、 ここでは x のみ判定する。
pub(super) fn section_zone_at(r: Rect, cx: f32, edge: f32) -> Option<ClipDragKind> {
    if cx < r.x - edge || cx >= r.x + r.w + edge {
        return None;
    }
    let in_rect = cx >= r.x && cx < r.x + r.w;
    let near_left = cx < r.x + edge;
    let near_right = cx >= r.x + r.w - edge;
    let short = r.w <= edge * 2.0;
    Some(if short && in_rect {
        ClipDragKind::Move
    } else if near_left && (!in_rect || cx - r.x < edge) {
        ClipDragKind::ResizeLeft
    } else if near_right && (!in_rect || (r.x + r.w) - cx < edge) {
        ClipDragKind::ResizeRight
    } else {
        ClipDragKind::Move
    })
}

/// M14 Phase 127 (#105): Arranger レーン内 cursor 位置から hit する `(section id, ClipDragKind)` を返す。
/// `clip_hit` と同じ **2-tier in-rect 優先** (隣接 section の共有境界では内側 section を、 外側拡張ハンドル
/// しか当たらない section より無条件優先、 同 tier は resize edge への水平距離が近い方、 同距離は後勝ち)。
/// section は arranger レーン全高なので y は `arranger.contains` のみで判定する。
#[must_use]
pub(super) fn section_hit(
    sections: &[SectionView],
    arranger: Rect,
    view: ArrangementView,
    cx: f32,
    cy: f32,
    resize_handle_px: f32,
) -> Option<(u32, ClipDragKind)> {
    if arranger.h <= 0.0 || !arranger.contains(cx, cy) {
        return None;
    }
    let mut hit: Option<(u32, ClipDragKind)> = None;
    let mut hit_inside = false;
    let mut hit_edge_dist = f32::INFINITY;
    for s in sections {
        let r = section_to_rect(s, view, arranger);
        let Some(kind) = section_zone_at(r, cx, resize_handle_px) else {
            continue;
        };
        let inside = cx >= r.x && cx < r.x + r.w;
        let edge_x = match kind {
            ClipDragKind::ResizeLeft => r.x,
            ClipDragKind::ResizeRight => r.x + r.w,
            ClipDragKind::Move => cx,
        };
        let dist = (cx - edge_x).abs();
        let better = if inside == hit_inside {
            dist <= hit_edge_dist
        } else {
            inside
        };
        if better {
            hit = Some((s.id, kind));
            hit_inside = inside;
            hit_edge_dist = dist;
        }
    }
    hit
}

/// cursor が strictly どの section 帯の **内側** (in-rect) にあるかを返す。 `section_hit` と
/// 違い resize handle の外側拡張 (`±resize_handle_px`) を **一切含めない**。 dblclick rename / 右クリック
/// メニューは「帯そのもの」 を対象にする **point gesture** で、 帯の外側 (隣の空きレーン) で発火しては
/// いけない (帯のすぐ隣の空白を dblclick すると隣 section の rename になっていた bug)。 Move/Resize の
/// **drag** は掴みやすさのため引き続き `section_hit` の拡張ハンドルを使う。 section は昇順・非交差前提、
/// 共有境界 (`A.right == B.left`) は半開区間 `[x, x+w)` で右 section に属す (= 1 点に高々 1 section)。
#[must_use]
pub(super) fn section_at_inrect(
    sections: &[SectionView],
    arranger: Rect,
    view: ArrangementView,
    cx: f32,
    cy: f32,
) -> Option<u32> {
    if arranger.h <= 0.0 || !arranger.contains(cx, cy) {
        return None;
    }
    sections.iter().find_map(|s| {
        let r = section_to_rect(s, view, arranger);
        (cx >= r.x && cx < r.x + r.w).then_some(s.id)
    })
}

/// clip / section の drag zone (`ClipDragKind`) を cursor 形状へ写す共通マップ
/// (中央 Move → `Move`、 端 Resize → `EwResize`)。 clip drag / clip hover / section drag / section hover の
/// 4 経路が同じ写像を共有する (= 端を掴んでリサイズできることを ↔ カーソルで discoverable にする)。
pub(super) fn drag_kind_cursor(kind: ClipDragKind) -> CursorIcon {
    match kind {
        ClipDragKind::Move => CursorIcon::Move,
        ClipDragKind::ResizeLeft | ClipDragKind::ResizeRight => CursorIcon::EwResize,
    }
}

/// M14 Phase 127 (#105): 拍子から 1 bar の拍数を返す ([`common::note_value::beats_per_bar`])。
/// アレンジの小節グリッドは `1.0` 拍以上に floor する。
pub(super) fn beats_per_bar(time_sig: (u8, u8)) -> f64 {
    common::note_value::beats_per_bar(time_sig).max(1.0)
}

/// y 座標から **visible track index** を計算 (M14 Phase 63n-1: prefix-sum 化)。
/// `tops` は `visible_track_row_tops` の戻り値 (= len = visible_tracks.len() + 1、 prefix sum
/// of expanded heights)。 `tops` は画面の y なので、
/// レーン領域の上端やスクロール量は渡さない。
/// `tops.len() < 2` または y が範囲外なら `None`。
#[must_use]
pub fn track_index_from_y(y: f32, tops: &[f32]) -> Option<usize> {
    if tops.len() < 2 {
        return None;
    }
    if y < tops[0] {
        return None;
    }
    // tops は単調増加。 y が tops[i] <= y < tops[i+1] となる i を返す。
    // partition_point(|&t| t <= y) - 1 = i (binary search で O(log N))。
    let i = tops.partition_point(|&t| t <= y);
    if i == 0 || i > tops.len() - 1 {
        return None;
    }
    Some(i - 1)
}

// `LoopBandHit` / `loop_band_hit_kind` は M14 Phase 69 (#041) で
// `crate::widgets::ruler_ops` に extract (piano_roll と共有)。

#[inline]
pub(super) fn px_to_beat(px: f32, lanes_x: f32, lanes_w: f32, view: ArrangementView) -> f64 {
    let beat_per_px = view.len_beats / f64::from(lanes_w.max(1.0));
    view.start_beat + f64::from(px - lanes_x) * beat_per_px
}

/// M14 Phase 63n-5 (#030): lane height drag で raw px (= anchor_h + dy) を `[min, max]` に clamp して
/// `u16` に丸める。 round で整数化 (= drag 中の 0.5 px 揺れで height がカクつかないよう)、 min/max が
/// 逆転していたら max を min 以上に補正 (style 異常入力に対する safety、 panic しない)。
#[inline]
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn clamp_height_px(raw: f32, min: u16, max: u16) -> u16 {
    let lo = f32::from(min);
    let hi = f32::from(max).max(lo);
    raw.round().clamp(lo, hi) as u16
}

/// M14 Phase 63n-6 (#031): lane 高さ drag の **実効 max** = `min(MAX_ARRANGE_LANE_H_PX, lanes.h.round())`。
/// 「最大は画面いっぱいまで」 (= lane が描画 pane より高くならない) を runtime clamp で表現。
/// `lanes.h` が定数を超えても定数が absolute cap として作用 (= 異常入力 safety)。
/// `lanes.h` が極端に小さい (= overflow scroll 中で pane が下限未満等) 場合は下限以上に
/// なるよう clamp_height_px 側で補正されるため、 ここでは `lanes.h.round() as u16` を返すだけで OK。
#[inline]
#[must_use]
pub(super) fn effective_lane_max_height(lanes: Rect) -> u16 {
    MAX_ARRANGE_LANE_H_PX.min(lane_pane_cap_px(lanes.h))
}

/// 「レーンは描画 pane より高くならない」 の pane 側の項 (px)。
///
/// **drag 時だけでなく、保存済み高さを表示に解決するときも通す**
/// (`view_build`)。ここを drag だけに掛けていたので、drag のあとで pane が
/// 縮む (Mixer / エディタの段を開く / 窓を小さくする / 別プロジェクトを開く) と、
/// pane より高いレーンが 1 本でビューポートを占有して **全トラックが画面外へ
/// 押し出される**。上限は pane 高そのものなので、pane が変われば追従する。
#[inline]
#[must_use]
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
pub(super) fn lane_pane_cap_px(lanes_h: f32) -> u16 {
    let pane = lanes_h.round().max(0.0) as u32; // u16 overflow 防止に u32 経由
    u16::try_from(pane).unwrap_or(u16::MAX)
}

/// M14 Phase 101 (daw_01 #072): track header drag を reorder に昇格させる最小移動量 (px)。
/// これ未満は click (= トラック選択) 扱い。 pending_drop (commit) と reorder_overlay (描画) が
/// **同じ閾値**を使うことで preview と commit の発火条件が一致する。
pub(super) const REORDER_DRAG_THRESHOLD_PX: f32 = 16.0;

/// clip press を「click か drag か」で分ける jitter slop (px、 manhattan `|dx|+|dy|`)。 これ未満の
/// 移動で release すると Move は短 click (= 選択切替) に demote される (run.rs の `demote`)。 mouse
/// jitter を ignore しつつ「ちょっとずらす」 操作は drag として扱う程度の小ささ。 旧実装の 16px 閾値は
/// 過剰で、 release で元位置 (= grid 上) に戻る「grid に飛ぶ」 symptom の主因だった。
pub(super) const CLIP_CLICK_DRAG_SLOP_PX: f32 = common::snap::CLICK_SLOP_PX;

/// M14 Phase 127 (daw_01 #105): section resize / create の **sanity floor** 拍 (= 異常入力で len が
/// 0 / 負にならない最小値)。 実用 clamp (隣接帯への食い込み防止 / 重複正規化) は caller の
/// `normalize_sections` が行うので、 widget はこの floor のみ (既存「widget は snap + sanity floor、
/// 実 clamp は caller」 規約どおり)。
pub(super) const SECTION_MIN_LEN_BEATS: f64 = 1.0 / 16.0;

/// M14 Phase 101 (daw_01 #072): track header drag&drop の **drop 解決結果**。
/// `pending_drop` (実適用 = `SetTrackParent` 発行) と `reorder_overlay` (描画プレビュー) が
/// **同一の** `resolve_track_drop` を通して得る単一真実源。 これにより「プレビューと実結果が
/// 食い違う」 (旧 blank-drop の症状) が構造的に起き得ない。
///
/// 設計 (daw_01 docs/plan_group_track.md §8.4 改訂版): **Y で gap (挿入行間)、 X でネスト深さ** を
/// 決める。 可視行 R(=above) と R+1(=below) の間の gap では合法深さが連続区間 `[min_d, max_d]` に
/// なり、 各深さ `d` が一意の `(parent, anchor_after)` に対応する。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ReorderDrop {
    /// 挿入する gap (visible 行間) の index、 `0..=visible_tracks.len()`。 indicator の Y に使う
    /// (`tops[gap]`)。 gap g は visible 行 `g-1` (above) と `g` (below) の間。
    pub(super) gap: usize,
    /// 選択された nest 深さ (`[min_d, max_d]` に clamp 済)。 indicator 線の左 indent
    /// (`header_left + depth * indent_px`) に使う。
    pub(super) depth: u8,
    /// reparent 先 group の id (`None` = top-level)。 `SetTrackParent.parent`。 `depth > 0` のとき
    /// 必ず group container なので indicator の group-header hilight 対象でもある。
    pub(super) parent: Option<u32>,
    /// `SetTrackParent.anchor_after` — full `tracks` Vec 上で source 群を挿入する直前 track id
    /// (`None` = 先頭)。 **source 自身は除外** する (caller は source を remove してから anchor_after を
    /// 探すため、 anchor が source だと見つからず末尾 append してしまう罠を回避)。 gap の full-Vec
    /// 挿入位置 (= below の full index、 なければ末尾) の直前にある最初の非 source track。
    pub(super) anchor_after: Option<u32>,
    /// この gap に**落とせる深さがある**か。 `false` は合法深さ区間のどの深さでも依存 (親子 / サイドチェイン /
    /// send) が循環する gap (例: group の先頭の子の直前 = 子にしかなれない位置で、 その group が source に
    /// 依存している)。 プレビューは指標線と group 行の強調を出さず、 確定は `(parent, anchor_after)` を
    /// そのまま出して handler (`Song::move_tracks`) が同じ規則で拒否し status を出す (= Song は変わらない)。
    pub(super) droppable: bool,
}

/// M14 Phase 101 (daw_01 #072): reorder drag の描画プレビューに必要な geometry (すべて screen px、
/// `resolve_track_drop` の結果から事前計算)。 描画 closure はこれを読むだけ (press_tops 等を closure に
/// capture しないで済む)。 indicator 線・深さインデント・group header hilight が **commit と同じ
/// 解決結果**から導出されるので「プレビューと実結果がズレる」 ことが構造的に起きない。
#[derive(Clone, Copy, Debug)]
pub(super) struct ReorderOverlay {
    /// drop indicator 横線。 落とせる深さが無い gap (`ReorderDrop::droppable == false`) では `None`
    /// (= 指標線を出さない。 ghost row は出す)。
    pub(super) drop: Option<DropIndicator>,
    /// drag 中の半透明 ghost row の中心 Y (= `last_mouse_y`)。
    pub(super) drag_center_y: f32,
    /// reparent 先 parent が group のとき、 hilight する group header の row rect (Cubase の
    /// 緑矢印に相当する肯定フィードバック)。 top-level drop (`parent == None`) と、 落とせる深さが無い gap では
    /// `None`。
    pub(super) highlight_row: Option<Rect>,
}

/// reorder drop indicator 横線の位置 (screen px)。
#[derive(Clone, Copy, Debug)]
pub(super) struct DropIndicator {
    /// 横線の Y (= gap の screen top、 `press_tops[gap]`)。
    pub(super) y: f32,
    /// 横線の **左端 X** (= `header_left + depth * indent_px`)。 線の indent 量が深さ
    /// プレビューそのもの (flush-left = top-level、 1 段右 = その group の子)。
    pub(super) indent_x: f32,
}

/// M14 Phase 101 (daw_01 #072): `mouse_y` を visible 行間の **gap index** (`0..=N`) に写像する。
/// `tops` は `visible_track_row_tops` の出力 (len = `N+1`、 単調増加、 lane 込みの prefix sum)。
/// row R 内では中央線より上で gap=R (R の前)、 下で gap=R+1 (R の後)。 最上端より上で 0、
/// 最下端 (`tops[N]`) 以下で N (= 末尾 = 「一番下へ」)。 可変行高 (lane 展開) に追従する。
pub(super) fn gap_from_y(tops: &[f32], mouse_y: f32) -> usize {
    let n = tops.len().saturating_sub(1); // 行数
    if n == 0 {
        return 0;
    }
    if mouse_y < tops[0] {
        return 0;
    }
    if mouse_y >= tops[n] {
        return n;
    }
    // tops[r] <= mouse_y < tops[r+1] となる行 r。 partition_point = 「<= の個数」 = r+1。
    let r = tops.partition_point(|&t| t <= mouse_y).saturating_sub(1).min(n - 1);
    let mid = (tops[r] + tops[r + 1]) * 0.5;
    if mouse_y < mid {
        r
    } else {
        r + 1
    }
}

/// M14 Phase 101 (daw_01 #072): `start` から `parent_id` chain を上へ辿り、 `depth == target_depth`
/// の祖先 id を返す。 `target_depth == start.depth` なら `start` 自身 (= group の最初の子として nest
/// するケース)。 `target_depth > start.depth` は `None` (上へ辿っても深くはなれない)。 hop 上限は
/// `depth: u8` の全域 (= 最大 255 段) を覆う 256 + cycle 防御 (循環参照は 256 hop で打ち切り None)。
pub(super) fn ancestor_at_depth(
    start: &ArrangementTrack,
    target_depth: u8,
    tracks: &[ArrangementTrack],
) -> Option<u32> {
    let mut cur = start;
    for _ in 0..256 {
        if cur.depth <= target_depth {
            return (cur.depth == target_depth).then_some(cur.id);
        }
        let pid = cur.parent_id?;
        cur = tracks.iter().find(|t| t.id == pid)?;
    }
    None
}

/// M14 Phase 101 (daw_01 #072): track header drag&drop の drop 解決 (純関数、 preview = commit の SSoT)。
///
/// - `tracks`: caller の **full** track Vec (master 含まず、 子は親直後の preorder 連続ブロック前提)。
/// - `visible_tracks`: collapsed 親配下を skip した可視列 (先頭に synthetic master があり得る)。
/// - `tops`: `visible_tracks` の prefix-sum row tops (len = visible+1)。
/// - `is_group_set`: 子を持つ track id 集合 (= group container)。
/// - `source`: drag 中の track id slice (anchor_after / parent 計算で除外)。 通常 1〜数件なので
///   slice の線形 `contains` で十分 (drag 中毎フレーム呼ぶため HashSet を alloc しない)。
/// - `indent_px`: 深さ 1 段の幅 (X→深さ写像の単位)。
/// - `parent_cycles`: source を親 `parent` の子にすると依存が循環するか (`Song::reparent_check` の判定を
///   caller が渡す。 確定の `Song::move_tracks` と同じ規則 = プレビューと確定で規則を二重にしない)。
/// - `mouse_y` / `mouse_x`: drag 中の最終 pointer。 `anchor_mouse_x`: 掴んだ瞬間の x (深さ基準列)。
///   深さは `mouse_x - anchor_mouse_x` の **相対** 列量で決める (絶対 x や header 左端には依存しない
///   = どこを掴んでも「右へ動かすと nest」 が成立する)。
///
/// 戻り値 `ReorderDrop` の `(parent, anchor_after)` をそのまま `SetTrackParent` に乗せれば、
/// 「Y で行・ X で深さ」 が確定する。 `gap` / `depth` は indicator 描画に使う。
#[allow(clippy::too_many_arguments)]
pub(super) fn resolve_track_drop(
    tracks: &[ArrangementTrack],
    visible_tracks: &[ArrangementTrack],
    tops: &[f32],
    is_group_set: &HashSet<u32>,
    source: &[u32],
    parent_cycles: &dyn Fn(Option<u32>) -> bool,
    indent_px: f32,
    mouse_y: f32,
    mouse_x: f32,
    anchor_mouse_x: f32,
) -> ReorderDrop {
    // gap_from_y は契約上 [0, n] を返すので追加 clamp は不要。
    let gap = gap_from_y(tops, mouse_y);
    let above: Option<&ArrangementTrack> =
        gap.checked_sub(1).and_then(|i| visible_tracks.get(i));
    let below: Option<&ArrangementTrack> = visible_tracks.get(gap);

    // 合法 nest 深さ区間 [min_d, max_d]:
    //  - max_d = depth(above) + (above が group なら 1) — above の子まで潜れる / above と sibling。
    //  - min_d = depth(below) — below の深さまで浅くできる (= 囲う group を抜ける)。 末尾は 0。
    // preorder 不変条件下で min_d <= max_d は保証されるが、 異常入力に備え min を max に clamp。
    let max_d = above.map_or(0, |a| {
        a.depth.saturating_add(u8::from(is_group_set.contains(&a.id)))
    });
    let min_d = below.map_or(0, |b| b.depth).min(max_d);

    // X → 深さ。 anchor 相対の列 offset を base=min_d (境界モデル default) に加算して区間 clamp。
    // 右へ動かすほど深く nest、 動かさなければ min_d (= メンバー間は内側 / 最終メンバー下は浅い側)。
    let indent_unit = indent_px.max(1.0);
    #[allow(clippy::cast_possible_truncation)]
    let col_offset = ((mouse_x - anchor_mouse_x) / indent_unit).round() as i32;
    let requested = (i32::from(min_d) + col_offset)
        .clamp(i32::from(min_d), i32::from(max_d))
        .max(0) as u8;

    // 深さ d の親 = above の d-1 祖先 (d==0 → top-level None)。
    // **親が source 自身になる drop は最近接の非 source 祖先へ繰り上げる** (= 自分を自分の子にする /
    // multi-select で moving 中の祖先を親にする)。 例: expanded group G を G ヘッダ直下の gap へ drag すると
    // above=G・唯一の合法深さ depth(G)+1 で parent=G=source になるが、 ユーザーの意図は「G の位置のまま」
    // なので G の親へ繰り上げる (全祖先が source なら top-level)。
    let parent_at = |d: u8| {
        let mut parent = if d == 0 { None } else { above.and_then(|a| ancestor_at_depth(a, d - 1, tracks)) };
        while let Some(pid) = parent {
            if source.contains(&pid) {
                parent = tracks.iter().find(|t| t.id == pid).and_then(|t| t.parent_id);
            } else {
                break;
            }
        }
        parent
    };
    // **落とせる深さだけに狭める** (preview = commit、 拒否は起きない)。 依存が循環する親の子孫を親にしても必ず
    // 循環する (`Song::reparent_check` の doc) ので、 落とせる深さは浅い側から連続した区間になる。 求めた深さが
    // 循環するなら浅い側の落とせる深さへ寄せる (念のため深い側も見る)。 どれも循環するなら求めた深さのまま
    // `droppable = false` (プレビューは指標を出さず、 確定は handler が同じ規則で拒否して status を出す)。
    let droppable_depth = (min_d..=requested)
        .rev()
        .chain(requested.saturating_add(1)..=max_d)
        .find(|&d| !parent_cycles(parent_at(d)));
    let depth = droppable_depth.unwrap_or(requested);
    let parent = parent_at(depth);

    // anchor_after = gap の full-Vec 挿入位置 ins の直前にある最初の非 source track (None = 先頭)。
    // ins: below の full index (= below の直前に挿入)。 below 無し (末尾 gap) は tracks.len()。
    // below が master (= synthetic、 full Vec に居ない) のときは ins=0 (= 先頭、 master は song.tracks 外)。
    // 通常 track は必ず full Vec に在る (visible_tracks は tracks ∪ {master} から作る) ので、 position が
    // None になるのは master のみ。 master を明示分岐して「正常 track が欠落したら 0」 の曖昧さを排除する。
    let ins = match below {
        None => tracks.len(),
        Some(b) if b.id == MASTER_TRACK_ID => 0,
        Some(b) => tracks.iter().position(|t| t.id == b.id).unwrap_or(0),
    };
    let anchor_after = tracks[..ins.min(tracks.len())]
        .iter()
        .rev()
        .find(|t| !source.contains(&t.id))
        .map(|t| t.id);

    ReorderDrop { gap, depth, parent, anchor_after, droppable: droppable_depth.is_some() }
}

/// track header 1 行内のレイアウト (Name button + 3 small buttons + 任意の音量フェーダー + lane disclosure)。
/// `name_rect` (= drag start zone & text area)、`buttons` (= [M, S, R]、Phase 68 で R button = Record-arm 追加。
/// Phase 47c で ↑/↓/× は drag&drop + Delete shortcut に置換され削除済)、`fader` は inner 下部に band 用の
/// 余裕がある時のみ `Some` (Phase 47b)、`lane_disc_rect` は M14 Phase 63n-2 で R button の **右** に予約された
/// lane disclosure (`+`/`-` icon) 用の rect (track_row 全体の右端、 automation_lanes が空でも常に layout に
/// 含めて名前領域を一定にする)。
pub(super) struct HeaderRowLayout {
    pub(super) name_rect: Rect,
    pub(super) buttons: [Rect; 3],
    /// 音量フェーダー (`row_h` 余裕がある時のみ Some)。
    pub(super) fader: Option<header_fader::FaderRects>,
    /// M14 Phase 63n-2 (#028): lane disclosure (`+`/`-` toggle) の hit zone + 描画 rect。
    /// `automation_lanes` が空の track でも layout 上の幅は確保 (= 名前領域が track 間で一定)、
    /// 空 lane の track では描画されないが click も反応しない (caller が `lanes.is_empty()` で判定)。
    pub(super) lane_disc_rect: Rect,
    /// ヘッダ右端の縦 L/R レベルメーター (Bitwig / Live のトラックヘッダと同じ位置)。
    /// 行高に関係なく常に確保し、 高さは inner いっぱい (名前帯 + volume band を跨ぐ)。
    /// 幅は [`HEADER_METER_W`] 固定で、 名前帯 / M·S·R / band はこの左に詰める。
    pub(super) meter_rect: Rect,
}

/// トラックヘッダ右端のレベルメーターの幅 (px)。 L / R 各 3px + 隙間 1px
/// (`stereo_bar_width` が `(w - 1) / 2` で割るので 7 → 3px ずつ)。
pub(super) const HEADER_METER_W: f32 = 7.0;

#[allow(clippy::similar_names)]
pub(super) fn header_row_layout(row: Rect, volume_band_h: f32) -> HeaderRowLayout {
    // 横の余白は固定。縦の余白は行が低いときだけ詰める (最小 1px)。固定 4px のままだと
    // 行高の下限 (`MIN_ARRANGE_ROW_H` = 16px) で名前帯も M/S/R も 8px になり、文字が
    // 枠からはみ出していた。button が上限の高さを保てる行高 (28px 以上) では従来どおり 4px。
    const PAD_X: f32 = 4.0;
    const BTN_MAX_H: f32 = 20.0;
    let pad_y = ((row.h - BTN_MAX_H) * 0.5).clamp(1.0, 4.0);
    let outer = Rect {
        x: row.x + PAD_X,
        y: row.y + pad_y,
        w: (row.w - PAD_X * 2.0).max(2.0),
        h: (row.h - pad_y * 2.0).max(2.0),
    };
    // 右端のメーターを先に切り出し、 残りを従来の inner として配る。 メーターは
    // progressive disclosure の対象外 (行を潰してもレベルは見えるべき情報)。
    let meter_gap = 3.0_f32;
    let meter_w = HEADER_METER_W.min(outer.w);
    let meter_rect = Rect { x: outer.x + outer.w - meter_w, y: outer.y, w: meter_w, h: outer.h };
    let inner = Rect { w: (outer.w - meter_w - meter_gap).max(2.0), ..outer };
    // buttons は常に 20px max (band の有無で縮めない)。band は inner.h に余裕があるときだけ表示する。
    let btn_h = inner.h.min(BTN_MAX_H);
    let small = 22.0_f32;
    let gap = 2.0_f32;
    // Phase 68 (#040): M + S + R の 3 button (← Phase 47c の M + S 2 button 構成から R = Record-arm を追加)。
    // 並び順は業界標準の M / S / R (Bitwig / Live / Reaper と同じ、 左→右)。
    let n_btn = 3;
    // M14 Phase 63n-2 (#028): lane disclosure 用の幅を予約 (= disc_size + gap)。 R button の右に
    // 配置するため `total_right` に加算 → name_rect が縮む代わりに lane_disc が button と重ならない。
    let lane_disc_size = 12.0_f32;
    let lane_disc_extra = lane_disc_size + gap;
    #[allow(clippy::cast_precision_loss)]
    // 右側 widget は「入るぶんだけ」 出す (volume_band と同じ progressive disclosure)。
    // 旧実装は name_w を 20px フロアで潰すだけだったので、 header 幅が 110px 未満に
    // なると M/S/R と lane disclosure が header 右端をはみ出し、
    //   - R は文字が scissor 外に出て "R" が丸ごと消える
    //   - lane disclosure は描画も click 判定 (header_pane.contains) も届かず開閉不能
    //   - 一方 toggle_button_at は scissor を見ず rect.contains で hit するので、
    //     lanes 上に **不可視のクリック標的** が残ってクリップの click を奪う
    // という 3 つの症状が同時に出ていた。 入らない widget は layout から外し
    // (= 0 サイズ rect)、 描画と hit-test の両方を同時に消す。
    const MIN_NAME_W: f32 = 40.0;
    let room_right = (inner.w - MIN_NAME_W - gap).max(0.0);
    let mut shown_btns = 0usize;
    while shown_btns < n_btn
        && ((shown_btns + 1) as f32) * (small + gap) <= room_right
    {
        shown_btns += 1;
    }
    let show_lane_disc = shown_btns == n_btn
        && (n_btn as f32) * (small + gap) + lane_disc_extra <= room_right;
    let used_right = (shown_btns as f32) * (small + gap)
        + if show_lane_disc { lane_disc_extra } else { 0.0 };
    let name_w = (inner.w - used_right).max(MIN_NAME_W.min(inner.w));
    let name_rect = Rect { x: inner.x, y: inner.y, w: name_w, h: btn_h };
    let mut x_cursor = inner.x + name_w + gap;
    const ZERO_RECT: Rect = Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 };
    let mut buttons = [ZERO_RECT; 3];
    for slot in buttons.iter_mut().take(shown_btns) {
        *slot = Rect { x: x_cursor, y: inner.y, w: small, h: btn_h };
        x_cursor += small + gap;
    }
    // R button の右に lane_disc rect (= ASCII `+`/`-` icon)。 行 vertical center に揃える。
    let lane_disc_rect = if show_lane_disc {
        Rect {
            x: x_cursor,
            y: inner.y + (btn_h - lane_disc_size).max(0.0) * 0.5,
            w: lane_disc_size,
            h: lane_disc_size,
        }
    } else {
        ZERO_RECT
    };
    // band 表示条件: band_h > 0 && buttons の下に gap + band 分が収まる (progressive disclosure)。
    // 出る行高は `ArrangementStyle::track_volume_band_h` の doc。
    let band_h = volume_band_h.max(0.0);
    let band_gap = 2.0_f32;
    let btn_bottom = inner.y + btn_h;
    let fader = (band_h > 0.0 && btn_h + band_gap + band_h <= inner.h).then(|| {
        let band = Rect { y: btn_bottom + band_gap, h: band_h, ..inner };
        header_fader::FaderRects::new(band, btn_bottom, row)
    });
    HeaderRowLayout { name_rect, buttons, fader, lane_disc_rect, meter_rect }
}

/// M14 Phase 63c (#016): group disclosure アイコンの hit / 描画 rect。
/// glyph の向きは `crate::view::disclosure::disclosure_glyph`
/// (arrangement は `RevealAxis::Block`) が決める (r.md #74)。
/// `name_rect` の左端から `disclosure_w` 幅で切り出し、 indent 量 (`depth * indent_px`) は **既に
/// `name_rect.x` に反映されている前提** (caller 側の指定)。 group track でない場合は呼ばない (caller が判定)。
/// rect は `name_rect.h` を超えない正方形に近い (アイコン center 用)。
pub(super) fn disclosure_rect_for(name_rect: Rect, style: &ArrangementStyle) -> Rect {
    // disclosure 幅は indent_px と同じ (= 1 段ぶんの幅)、 name_rect の左端から削り取る。
    let w = style.indent_px.max(8.0);
    let h = name_rect.h.min(w);
    Rect {
        x: name_rect.x,
        y: name_rect.y + (name_rect.h - h) * 0.5,
        w,
        h,
    }
}

/// lane header の label / icon / field の rect 一式 (描画 + hit-test の SSoT)。
///
/// 行の中身は **label + ✕ + default 値フィールド** だけ。有効 / バイパスの切替は
/// ヘッダにボタンを置かず Q キー (ポインタ下のレーン) で行い、状態は label の減光と
/// clip の灰色化で示す。レーンの非表示は自動生成 (touch した param) だけが使い、
/// 戻すのは Alt+A。
#[derive(Clone, Copy, Debug)]
pub struct AutomationLaneHeaderLayout {
    /// パラメータ名の帯 (左端から ✕ の手前まで)。click 機能なし。
    pub label_rect: Rect,
    /// `✕` icon (lane 削除、 click で `DeleteLane`)。
    pub delete_icon_rect: Rect,
    /// default value の **数値入力フィールド** rect (旧 horizontal slider 帯を置換)。
    /// caller (daw_01) がここに `scrubable_number_at` を overlay して default 値を編集する。
    /// header 行高が icon 行 + フィールドを載せられない場合は `None` (= 極狭 lane では非表示)。
    pub default_field_rect: Option<Rect>,
}

/// M14 Phase 63n-2 (#028): lane header rect から icon / band の sub-rect 群を計算。
/// `draw_automation_lane` と完全同一の配置式 (描画と hit の SSoT)。 widget 内部 hit-test と
/// 外部 test の両方で使うため `pub`。
#[must_use]
pub fn automation_lane_header_layout(
    header_rect: Rect,
    style: &ArrangementStyle,
) -> Option<AutomationLaneHeaderLayout> {
    if header_rect.w < style.automation_lane_header_min_w_px {
        return None;
    }
    let pad = 4.0_f32;
    let icon_size = style.automation_lane_icon_size.max(4.0);
    // 左端のレーン色ストライプ (`track_color_strip_w`、 draw 側が `header_rect.x` に描く) の
    // 右から pad を空けて始める。 ストライプ幅を足さないと label がストライプに密着する。
    let cx = header_rect.x + style.track_color_strip_w.max(0.0) + pad;
    // r.md #37: header の中身は **上寄せ** (icon 行 → default field の top-down フロー)。
    // 旧実装は icon 行を上下中央 (`(h - icon_size) * 0.5`)、 default field を下端から
    // 逆算 (`y + h - field_h - pad`) で置いていたため、 lane を高くリサイズすると
    // 両者が上下に離れて間が空いた。
    let cy = header_rect.y + pad;
    // ✕ は右寄せ、label はその手前まで。
    let delete_x = header_rect.x + header_rect.w - pad - icon_size;
    let delete_icon_rect = Rect { x: delete_x, y: cy, w: icon_size, h: icon_size };
    let label_rect = Rect { x: cx, y: cy, w: (delete_x - pad - cx).max(0.0), h: icon_size };

    // default value 数値入力フィールド (旧スライダー帯を置換)。 caller が
    // scrubable_number_at を overlay できる読める高さ。 icon 行の直下に続けて置き、
    // header 下端に収まるときだけ Some (極狭 lane では非表示 = 従来どおり)。
    // 上寄せ化で必要 lane 高が 56px → 42px に下がるので、 従来より広い範囲で
    // default 値を編集できるようになる (= 逆算配置が奪っていた操作性の回復)。
    let field_h = style.automation_default_field_h;
    let field_y = cy + icon_size + pad;
    let field_x = cx;
    let field_w = (header_rect.w - pad * 2.0).max(0.0);
    let default_field_rect = if field_h > 0.0
        && field_w > 0.0
        && field_y + field_h + pad <= header_rect.y + header_rect.h
    {
        Some(Rect { x: field_x, y: field_y, w: field_w, h: field_h })
    } else {
        None
    };

    Some(AutomationLaneHeaderLayout {
        label_rect,
        delete_icon_rect,
        default_field_rect,
    })
}

/// M14 Phase 63n-6 (#031): track row 下端 splitter hot zone (= row body bottom edge ±`handle_px` の
/// y range × body x range) に cursor が当たっているか判定。 当たった visible track index を返す
/// (= cursor 形状切替 + caller のテストで rect 中心 px を導出する用途)。 row 高さは global なので
/// track index は意味的に「どの行で trigger したか」 のみ示す参考値で、 drag 自体は全 row 一斉。
/// splitter zone は **track row body の最下端 4 px** (= `tops[i] + track_row_h - handle .. + track_row_h`)
/// — 行の下に automation lane がある場合は「最初の lane の上端」 と一致するが、 lane splitter は
/// **lane bottom edge** を見るので排他 (= 別エッジで衝突しない)。
#[allow(clippy::too_many_arguments)]
#[must_use]
pub fn track_row_resize_splitter_at(
    visible_tracks: &[ArrangementTrack],
    tops: &[f32],
    track_row_h: f32,
    lanes_x: f32,
    lanes_w: f32,
    style: &ArrangementStyle,
    cx: f32,
    cy: f32,
) -> Option<usize> {
    let handle = style.automation_lane_resize_handle_px;
    if handle <= 0.0 || track_row_h <= 0.0 || cx < lanes_x || cx >= lanes_x + lanes_w {
        return None;
    }
    for i in 0..visible_tracks.len() {
        if i + 1 >= tops.len() {
            break;
        }
        let t = &visible_tracks[i];
        let row_top = tops[i];
        // M14 Phase 63n-6 (#031): per-track row 高さで row_bottom を計算 (override 済 track の splitter
        // zone がそのトラックの下端に追従)。
        let row_bottom = row_top + effective_track_row_h(t, track_row_h);
        if cy >= row_bottom - handle && cy < row_bottom {
            return Some(i);
        }
    }
    None
}

/// M14 Phase 117 (daw_01 #091): track header 列と lanes の境界 (`arrangement_rect.x + header_w` の縦線)
/// を中心とした header 幅 drag splitter の hot zone に cursor が当たっているか判定。 hot zone は境界
/// `±header_resize_handle_px/2` の横帯 × arrangement 全高 (ruler 行も含む縦線全長)。 `header_w <= 0`
/// (header 無し) / `handle <= 0` で常に `false`。 track header の M/S/R ボタン等とは衝突しない (header の
/// 右端 4px inner pad に splitter の header 側が収まる)。 press 振り分けで lane/row splitter の **後** に
/// 評価する (= 同時成立しうる lanes 左端の角は lane/row resize を優先) ので、 実質 cursor は header の
/// 4px pad 〜 lanes 左端 4px で `EwResize`。
#[must_use]
pub fn header_resize_splitter_at(
    arrangement_rect: Rect,
    header_w: f32,
    style: &ArrangementStyle,
    cx: f32,
    cy: f32,
) -> bool {
    let handle = style.header_resize_handle_px;
    if handle <= 0.0 || header_w <= 0.0 {
        return false;
    }
    let boundary = arrangement_rect.x + header_w;
    // r.md #87: ホットゾーンは **境界の左 (= ヘッダ側) だけ**。中心対称に張ると
    // 境界のすぐ右に置いたランチャーの停止列 (16px) の左 4px を食い、
    // 「見えているボタンの左側だけ押せない」位置依存のデッドゾーンになる
    // (帯の右端スプリッタを片側だけにしてあるのと同じ理由)。
    cx >= boundary - handle
        && cx < boundary
        && cy >= arrangement_rect.y
        && cy < arrangement_rect.y + arrangement_rect.h
}

/// r.md #35: Shift+click 範囲選択用に、 可視 automation lane 上の全 automation clip を
/// 「行 = 可視 lane 通し番号 / 時間 = clip の開始〜終了拍」 として並べる。 並び順は描画順
/// (track → lane → clip)。 MIDI clip の `clip_range_items` と同じ考え方。
#[must_use]
pub(super) fn automation_clip_range_items(
    visible_tracks: &[ArrangementTrack],
) -> Vec<RangeItem<AutomationClipKey>> {
    let mut out = Vec::new();
    let mut row: i64 = 0;
    for t in visible_tracks {
        for l in &t.automation_lanes {
            for c in &l.clips {
                out.push(RangeItem {
                    key: AutomationClipKey { track: t.id, lane: l.id, clip: c.id },
                    row,
                    start: c.start_beat,
                    end: c.start_beat + c.len_beats,
                });
            }
            row += 1;
        }
    }
    out
}
