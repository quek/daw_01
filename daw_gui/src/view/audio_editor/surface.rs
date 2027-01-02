//! Audio Editor の波形の面の座標 (中身の拍 ↔ 画面) と、片の矩形。描画と操作が同じものを見る。

use common::audio_render::{TempoMap, WaveSpan};
use common::model::{AudioContent, AudioEvent, Clip, ClipKey, TimedEvent};
use common::snap::SnapConfig;
use daw_ui_renderer::Rect;

use crate::app::AppData;

/// 片の上端の、掴んで動かす帯の高さ。波形はこの下に描く。
pub(super) const STRIP_H: f32 = 12.0;
/// 片の両端の、掴んで長さを変える帯の幅。
pub(super) const GRIP_W: f32 = 6.0;

/// 表示している範囲と、その中身。
#[derive(Clone, Copy)]
pub(super) struct Surface<'a> {
    pub app: &'a AppData,
    pub target: ClipKey,
    pub clip: &'a Clip,
    pub audio: &'a AudioContent,
    /// 波形の面 (帯を含む)。幅いっぱいが `start .. start + len` (中身の拍)。
    pub area: Rect,
    pub start: f64,
    pub len: f64,
    pub snap: SnapConfig,
}

/// 画面に出ている片 1 つ。
#[derive(Clone, Copy)]
pub(super) struct Piece {
    pub rect: Rect,
    /// 左 / 右が表示範囲の外へ続いているか。
    pub cut: (bool, bool),
}

impl Piece {
    /// 掴んで動かす帯。
    pub(super) fn strip(&self) -> Rect {
        Rect { h: STRIP_H.min(self.rect.h), ..self.rect }
    }

    /// 波形を描く所。
    pub(super) fn wave(&self) -> Rect {
        let h = self.strip().h;
        Rect { y: self.rect.y + h, h: self.rect.h - h, ..self.rect }
    }

    /// 左右の端の帯。短い片と、表示範囲の外へ続いている側には無い。
    pub(super) fn grips(&self) -> (Option<Rect>, Option<Rect>) {
        let r = self.rect;
        let shown = |cut: bool| !cut && r.w >= GRIP_W * 3.0;
        let grip = |x: f32| Rect { x, w: GRIP_W, ..r };
        (shown(self.cut.0).then(|| grip(r.x)), shown(self.cut.1).then(|| grip(r.x + r.w - GRIP_W)))
    }
}

impl Surface<'_> {
    /// 縦の線 (再生位置・予告・印) を切り抜く面。面の端に乗る線が半分にならないように、左右へ少し広い。
    pub(super) fn line_clip(&self) -> Rect {
        Rect { x: self.area.x - 2.0, w: self.area.w + 4.0, ..self.area }
    }

    pub(super) fn beats_per_px(&self) -> f64 {
        (self.len / f64::from(self.area.w)).max(1e-9)
    }

    pub(super) fn beat_at(&self, x: f32) -> f64 {
        self.start + f64::from(x - self.area.x) * self.beats_per_px()
    }

    /// f64 のまま (高倍率で端が画面から遠いと、f32 に入れた時点で丸まり波形が横にずれる)。
    pub(super) fn x_exact(&self, beat: f64) -> f64 {
        f64::from(self.area.x) + (beat - self.start) / self.beats_per_px()
    }

    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn x_of(&self, beat: f64) -> f32 {
        self.x_exact(beat) as f32
    }

    /// 横の倍率 (px / 拍)。
    #[allow(clippy::cast_possible_truncation)]
    pub(super) fn zoom_x(&self) -> f32 {
        (1.0 / self.beats_per_px()) as f32
    }

    /// 中身の拍 `a` から `b` まで引いた範囲を、画面のグリッド (曲の拍) に合わせる ([`SnapConfig::snap_range`])。
    pub(super) fn snap_range(&self, a: f64, b: f64, moved: bool, alt: bool) -> (f64, f64) {
        let song = |beat: f64| self.clip.content_to_song_beat(beat);
        let (start, end) = self.snap.snap_range(song(a), song(b), moved, alt, self.zoom_x());
        let origin = song(0.0);
        (start - origin, end - origin)
    }

    /// 中身の拍 `pivot` を `raw` 動かすときの、グリッドに合わせた動き。
    pub(super) fn snap_delta(&self, pivot: f64, raw: f64, alt: bool) -> f64 {
        self.snap.snap_delta_at_pivot(self.clip.content_to_song_beat(pivot), raw, alt, self.zoom_x())
    }

    pub(super) fn piece(&self, event: &AudioEvent) -> Option<Piece> {
        let (left, right) = (self.area.x, self.area.x + self.area.w);
        let (a, b) = (self.x_of(event.start()), self.x_of(event.end()));
        let (x0, x1) = (a.clamp(left, right), b.clamp(left, right));
        // 倍率の丸めで端が画面の端を僅かに越えても、そこで片が終わっている。
        let cut = (a < left - 0.5, b > right + 0.5);
        (x1 > x0).then(|| Piece { rect: Rect { x: x0, w: (x1 - x0).max(2.0), ..self.area }, cut })
    }

    /// 画面に出ている片 (描く順)。
    pub(super) fn pieces(&self) -> impl DoubleEndedIterator<Item = (usize, &AudioEvent, Piece)> {
        self.audio.events.iter().enumerate().filter_map(|(i, e)| Some((i, e, self.piece(e)?)))
    }

    /// `x` にある片。重なっていれば、上に描いた方。
    pub(super) fn event_at(&self, x: f32) -> Option<(usize, &AudioEvent)> {
        self.pieces().rev().find(|(_, _, p)| p.rect.contains(x, self.area.y)).map(|(i, e, _)| (i, e))
    }

    /// 片の中の、画面に出ている warp marker の `(番号, x)`。marker の拍は take の頭から (分割の片では、見えている頭より手前が 0)。
    pub(super) fn markers(&self, event: &AudioEvent) -> Vec<(usize, f32)> {
        let Some(Piece { rect, .. }) = self.piece(event) else { return Vec::new() };
        let head = event.take_start_in_clip_beats();
        let xs = event.beat_markers.iter().map(|m| self.x_of(head + m.locked_beat)).enumerate();
        xs.filter(|&(_, x)| x >= rect.x - 0.5 && x <= rect.x + rect.w + 0.5).collect()
    }

    pub(super) fn tempo(&self) -> TempoMap<'static> {
        // SongTempo の automation 込みで、engine と同じ tempo の写像。
        if self.app.cur.song_doc.song().is_session_clip(self.target) { self.app.cell_wave_tempo() } else { self.app.wave_tempo() }
    }

    /// `event` の「鳴る拍 → 素材の範囲」(engine と同じ写像)。
    pub(super) fn wave_spans(&self, event: &AudioEvent, sample_rate: u32, tempo: &TempoMap<'_>, out: &mut Vec<WaveSpan>) {
        let at = self.clip.content_to_song_beat(event.start());
        common::audio_render::event_wave_spans(event, sample_rate, tempo, at, self.clip.raw_anchor(event), out);
    }
}
