//! Image overlay composite helpers (`docs/plan_image_overlay.md` §P3).
//!
//! OS-neutral (= image clips have no decoder dependency; the `image`
//! crate handles import in `import_image.rs`, and the per-source GPU
//! texture is uploaded once at import time). This module provides:
//!
//! - [`ActiveImageFrame`] — what the composite pass needs to draw one
//!   image layer at the current playhead.
//! - [`active_image_sources_at`] — pure function that walks the song,
//!   collects all currently-active image events, and returns them
//!   bottom-up so the caller can interleave them with video layers
//!   from `video_playback::active_sources_at` by `z_index`.

use common::model::{
    AutomationLane, AutomationTarget, ImageBuiltinParam, ImageEvent, ImageSourceId, Song, TimedEvent,
    Track,
};

use crate::launcher_time::RowTimeline;

/// One image event active at the current playhead. Mirrors
/// `video_playback::ActiveVideoFrame` so the caller can merge video +
/// image layers in a single composite pass by sorting on `z_index`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActiveImageFrame {
    /// Which image to sample. The preview / render path reads
    /// `AppData::image_texture_cache[source_id]` to get the GPU
    /// handle. Missing entries are skipped silently (= not yet
    /// uploaded, first frame after import).
    pub image_source_id: ImageSourceId,
    /// v19 (`docs/plan_tachie_group_transform.md` §5.1): この frame を出した
    /// track の id。立ち絵 group 合成で frame を `parent_group_id` ごとに
    /// 仕分ける（= 親 group の visual transform 対象か判定する）ために使う。
    pub owning_track_id: u32,
    /// この画像を持つクリップ (`owning_track_id` 上)。配置編集のクリックで選ぶのに使う。
    pub clip_id: u32,
    /// PiP rect in normalized 0-1 preview coordinates. `(x, y)` is
    /// the top-left of the image's bounding box; `(w, h)` is its
    /// dimensions. `(0.0, 0.0, 1.0, 1.0)` fills the preview;
    /// `(0.7, 0.0, 0.3, 0.3)` lands a 30% × 30% rect in the top-right
    /// corner. Out-of-range values (= negative w/h, x+w > 1) are
    /// tolerated by the composite pass (= they may render outside the
    /// preview, the runner clips to the surface).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Per-event alpha = `opacity × fade_envelope(clip_local)`. Range
    /// `0.0..=1.0`. Caller multiplies this into the textured-quad
    /// alpha (= standard "src over dst" blend).
    pub alpha: f32,
    /// v15 (`docs/plan_image_automation.md` rotation): rect 中心を旋回
    /// 中心とする 2D 回転 (radians、 clockwise positive)。 lane override
    /// が effective なら lane 値、 さもなくば `ImageEvent.rotation_radians`。
    /// `0.0` = axis-aligned。 gui_01 #047 (`TexturedQuad.rotation_radians`)
    /// landing 後に preview / render passes が wire する。
    pub rotation_radians: f32,
    /// r.md #98: `ImageEvent.flip_h` / `flip_v` をそのまま運ぶ (lane override
    /// 無し)。 適用は `group_compose::flip_uv` (preview / export 共通)。
    pub flip_h: bool,
    pub flip_v: bool,
    /// イベント開始からの経過秒 (テンポ自動化があれば積分した実時間) × `ImageEvent::speed`。アニメーション
    /// 画像 (GIF / APNG / WebP) のフレーム選択に使う
    /// (`image_frames::ImageTextures::handle_at`)。静止画では無視される。
    pub anim_secs: f64,
    /// Bottom-up draw order, same numbering as
    /// `video_playback::ActiveVideoFrame::z_index`. The runner sorts
    /// all (video + image) frames by `z_index` ascending before
    /// pushing to the composite scene so call-order interleave
    /// places higher tracks on top.
    pub z_index: u32,
}

/// Walk the song bottom-up (= `track[N-1]` first → `track[0]` last)
/// and emit one `ActiveImageFrame` per active image event.
/// Mirrors `video_playback::active_sources_at` for image clips so the
/// two are interleaved by the caller via `z_index`.
///
/// v35 (r.md #87): 「どのクリップを、どの拍で見るか」は
/// [`RowTimeline::track_scan`] が、オートメーションレーンの値は
/// [`RowTimeline::lane_value`] が行ごとに解く — 映像 / 字幕と**同じ 1 本**。
/// アレンジ主導の行は従来と完全に同一の経路になる。
///
/// Muted events and events whose fade envelope evaluates to 0 are
/// dropped from the result entirely.
///
/// `tempo_map` はテンポ自動化のある曲だけ `Some` (映像の
/// `active_sources_with_tempo` と同じ)。アニメーション画像の経過秒
/// (`anim_secs`) をテンポ積分で求め、音とずれないようにする。
pub fn active_image_sources_at(
    song: &Song,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
    tempo_map: Option<&common::tempo_map::TempoMap>,
) -> Vec<ActiveImageFrame> {
    let bpm = song.bpm as f64;
    if bpm <= 0.0 {
        return Vec::new();
    }
    let mut out: Vec<ActiveImageFrame> = Vec::new();
    // `song.tracks[0]` is the top of the arrangement; iterate `.rev()`
    // for bottom→top emit order (preview / export layer their composite
    // by emit order). The `.rev().enumerate()` index is the track's
    // position counted from the bottom, so it doubles as `z_index`:
    // bottom-most track → `0`, top track → `len-1`, monotone with the
    // real `song.tracks` index. Anchoring `z_index` to the real track
    // position (instead of a separate counter that only advanced on
    // emit) keeps it stable per track and removes the silently-packed
    // numbering the old counter produced (`[Low]`). Gaps from muted /
    // non-emitting tracks are harmless: layering is still emit-ordered,
    // `z_index` is metadata for the future multi-kind sort.
    for (idx, track) in song.tracks.iter().rev().enumerate() {
        // v16: TrackKind 廃止後は「image_events を持つ clip がある track」
        // が visual composite に参加する (= filter は content kind で行う)。
        // 自身の mute だけでなく、 グループ親の mute / solo (audio と同じ
        // effective-mute) で silenced な track は image overlay も無効化する
        // (`Song::track_visually_silenced` が SSoT、 preview / render 共通)。
        if song.track_visually_silenced(track.id) {
            continue;
        }
        let z_index = idx as u32;
        // r.md #87: ランチャーが握っていて無音の行は 1 枚も出さない。
        let Some(scan) = rows.track_scan(track) else {
            continue;
        };
        // Build the per-track `ImageBuiltin` lane index once (= a single
        // pass over `track.automation_lanes`) instead of re-`find`ing
        // each of the 6 fields for every event below (`[Mid]`).
        let lanes = ImageLaneIndex::build(track);
        for clip in scan.clips {
            // muted clip は image overlay から除外する。
            if clip.muted {
                continue;
            }
            let clip_start = clip.start_beat;
            let clip_end = clip.start_beat + clip.length_beats;
            if scan.clip_beat < clip_start || scan.clip_beat >= clip_end {
                continue;
            }
            // r.md #44: content 上の位置は clip 開始ではなく content 原点基準
            // (= 左端 trim した clip は窓の分だけ content の先を見せる)。
            let clip_local = clip.song_to_content_beat(scan.clip_beat);
            let Some(content) = song.clip_contents.get(&clip.content_id) else {
                continue;
            };
            let Some(events) = content.image_events() else {
                continue;
            };
            for event in events {
                let event_end =
                    event.event_start_in_clip_beats + event.event_length_beats;
                if clip_local < event.event_start_in_clip_beats
                    || clip_local >= event_end
                {
                    continue;
                }
                if event.muted {
                    continue;
                }
                let env = event_alpha_envelope(event, clip_local);
                // lane override (`docs/plan_image_automation.md` §3.1)。
                // track-level lane の時間軸は track-global beats、 lane
                // が無い field は ImageEvent.field をそのまま使う。
                // opacity は fade envelope と multiply (= override しても
                // fade が効く)。 rotation は lane 経路の override のみ
                // (= fade 無関係)。
                let (x, y, w, h, opacity, rotation) = resolve_image_fields(
                    &lanes,
                    song,
                    track,
                    rows,
                    event,
                    mod_plane,
                );
                let alpha = opacity * env;
                if alpha <= 0.0 {
                    continue;
                }
                // 経過秒の求め方は映像 (`video_playback::push_clip_video_frames`) と同じ:
                // テンポ自動化があれば song-absolute 拍で積分、無ければ 60/bpm。
                let event_start_song = scan.song_origin()
                    + clip.content_to_song_beat(event.event_start_in_clip_beats);
                // r.md #152: time-stretch した event は速度が 1 でない (ループは続く)。
                let anim_secs = elapsed_secs(
                    tempo_map,
                    event_start_song,
                    scan.song_beat,
                    (clip_local - event.event_start_in_clip_beats) * 60.0 / bpm,
                ) * event.playback_speed();
                out.push(ActiveImageFrame {
                    image_source_id: event.source_id,
                    owning_track_id: track.id,
                    clip_id: clip.id,
                    x,
                    y,
                    w,
                    h,
                    alpha,
                    rotation_radians: rotation,
                    flip_h: event.flip_h,
                    flip_v: event.flip_v,
                    anim_secs,
                    z_index,
                });
            }
        }
    }
    out
}

/// song 拍 `from_beat` → `to_beat` の実時間 (秒)。テンポ表があれば積分、
/// 無ければ定 BPM で求めた `constant_secs`。
fn elapsed_secs(
    tempo_map: Option<&common::tempo_map::TempoMap>,
    from_beat: f64,
    to_beat: f64,
    constant_secs: f64,
) -> f64 {
    match tempo_map {
        Some(m) => (m.beat_to_seconds(to_beat) - m.beat_to_seconds(from_beat)).max(0.0),
        None => constant_secs,
    }
}

/// Per-track index of the `ImageBuiltin` automation lanes, built once
/// in [`active_image_sources_at`] before walking a track's events so
/// the 6 lane lookups become array indexing instead of 6 linear
/// `find` scans of `track.automation_lanes` per event (= mirrors the
/// per-track resolve idiom of `text_compose`). Each slot is `None`
/// when the track has no lane targeting that field.
struct ImageLaneIndex<'a> {
    x: Option<&'a AutomationLane>,
    y: Option<&'a AutomationLane>,
    w: Option<&'a AutomationLane>,
    h: Option<&'a AutomationLane>,
    opacity: Option<&'a AutomationLane>,
    rotation: Option<&'a AutomationLane>,
}

impl<'a> ImageLaneIndex<'a> {
    /// Single pass over `track.automation_lanes` recording the first
    /// lane found for each `ImageBuiltinParam`. (Lane ids are unique
    /// per target in practice, so "first" is the only one.)
    fn build(track: &'a Track) -> Self {
        let mut index = ImageLaneIndex {
            x: None,
            y: None,
            w: None,
            h: None,
            opacity: None,
            rotation: None,
        };
        for lane in &track.automation_lanes {
            let AutomationTarget::ImageBuiltin(param) = lane.target else {
                continue;
            };
            let slot = match param {
                ImageBuiltinParam::X => &mut index.x,
                ImageBuiltinParam::Y => &mut index.y,
                ImageBuiltinParam::W => &mut index.w,
                ImageBuiltinParam::H => &mut index.h,
                ImageBuiltinParam::Opacity => &mut index.opacity,
                ImageBuiltinParam::Rotation => &mut index.rotation,
            };
            if slot.is_none() {
                *slot = Some(lane);
            }
        }
        index
    }
}

/// `ImageEvent.{x,y,w,h,opacity}` + rotation を track-level `ImageBuiltin`
/// lane で override する。 lane が存在し enabled / clip カバー範囲内 /
/// point 列を持つ場合のみ lane の値、 さもなくば event の値を返す。 lane
/// 探索は呼び出し前に [`ImageLaneIndex`] へ済ませてあるので、 ここでは
/// index 参照 + `RowTimeline::lane_value` のみ。
fn resolve_image_fields(
    lanes: &ImageLaneIndex<'_>,
    song: &Song,
    track: &Track,
    rows: &RowTimeline<'_>,
    event: &ImageEvent,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> (f32, f32, f32, f32, f32, f32) {
    // docs/plan_modulation_routing_redesign.md §3.1: base = lane があれば lane 値、
    // 無ければ event の field 値。そこに `Track.mod_routings` の当該 `ImageBuiltin`
    // 変調を正規化領域で乗せる (lane 無しでも変調する)。lane も routing も無ければ
    // apply_modulation は base をそのまま返すので従来挙動 (= 無回帰)。
    let resolve = |lane: Option<&AutomationLane>,
                   param: ImageBuiltinParam,
                   fallback: f32,
                   clamp01: bool|
     -> f32 {
        let target = AutomationTarget::ImageBuiltin(param);
        // r.md #87: lane の値はレーン行の主導権で供給元が変わる (アレンジ行は
        // song 拍で `lane.clips`、ランチャー行はセル 1 つ、停止中は既定値)。
        let base = match lane {
            Some(l) => rows.lane_value(track.id, l, song),
            None => f64::from(fallback),
        };
        let v = common::automation::apply_modulation_with_plane(
            &target,
            base,
            &track.mod_routings,
            mod_plane,
        ) as f32;
        if clamp01 { v.clamp(0.0, 1.0) } else { v }
    };
    let x = resolve(lanes.x, ImageBuiltinParam::X, event.x, true);
    let y = resolve(lanes.y, ImageBuiltinParam::Y, event.y, true);
    let w = resolve(lanes.w, ImageBuiltinParam::W, event.w, true);
    let h = resolve(lanes.h, ImageBuiltinParam::H, event.h, true);
    let opacity = resolve(lanes.opacity, ImageBuiltinParam::Opacity, event.opacity, true);
    // Rotation は plain radians (clamp なし、modulo 2π wrap は下流)。
    let rotation = resolve(
        lanes.rotation,
        ImageBuiltinParam::Rotation,
        event.rotation_radians,
        false,
    );
    (x, y, w, h, opacity, rotation)
}

/// Per-event fade envelope at the given clip-local beat. Range `0.0..=1.0`.
/// 式は映像 / 字幕 / 音と共通の [`common::model::EventFade::gain_at`] (分割の片が切り口を跨ぐ
/// ランプの続きを持つのもそこが扱う)。
fn event_alpha_envelope(event: &ImageEvent, clip_local_beat: f64) -> f32 {
    event.fade().gain_at(clip_local_beat - event.event_start_in_clip_beats)
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{
        Clip, ClipContent, FadeCurve, ImageContent, ImageEvent, ImageSource, ImageSourcePath,
    };

    #[allow(clippy::too_many_arguments)]
    fn make_song_with_one_image(
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        opacity: f32,
        event_length: f64,
        fade_in: f64,
        fade_out: f64,
    ) -> Song {
        let mut song = Song {
            bpm: 120.0,
            length_beats: 32.0,
            ..Song::default()
        };
        let img_id = song.alloc_image_source_id();
        song.media.image_sources.insert(
            img_id,
            ImageSource {
                path: ImageSourcePath::Absolute("/tmp/x.png".into()),
                name: "x.png".into(),
                width: 100,
                height: 100,
                format: "Png".into(),
            },
        );
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Image(ImageContent {
                events: vec![ImageEvent {
                    source_id: img_id,
                    event_start_in_clip_beats: 0.0,
                    event_length_beats: event_length,
                    x,
                    y,
                    w,
                    h,
                    opacity,
                    rotation_radians: 0.0,
                    flip_h: false,
                    flip_v: false,
                    muted: false,
                    fade_in_beats: fade_in,
                    fade_out_beats: fade_out,
                    fade_in_curve: FadeCurve::Linear,
                    fade_out_curve: FadeCurve::Linear,
                    ..ImageEvent::default()
                }],
            }),
        );
        let track_id = song.alloc_track_id();
        let mut track = crate::app::track_with(|t| {
            t.id = track_id;
            t.name = "Img".into();
        });
        let cl = track.alloc_clip_id();
        track.clips.push(Clip {
            id: cl,
            start_beat: 0.0,
            length_beats: event_length,
            content_id: cid,
            color: None,
            auto_lipsync: false,
            ..Default::default()
        });
        song.tracks.push(track);
        song
    }

    #[test]
    fn active_image_returns_single_layer_inside_event() {
        let song = make_song_with_one_image(0.1, 0.2, 0.5, 0.5, 1.0, 8.0, 0.0, 0.0);
        let frames = active_image_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default(), None);
        assert_eq!(frames.len(), 1);
        let f = frames[0];
        assert_eq!(f.x, 0.1);
        assert_eq!(f.y, 0.2);
        assert_eq!(f.w, 0.5);
        assert_eq!(f.h, 0.5);
        assert!((f.alpha - 1.0).abs() < 1e-6);
        assert_eq!(f.z_index, 0);
    }

    #[test]
    fn active_image_returns_empty_outside_event() {
        let song = make_song_with_one_image(0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        let frames = active_image_sources_at(&song, &RowTimeline::preview(16.0), common::mod_plane::ModPlaneRef::default(), None);
        assert!(frames.is_empty());
    }

    #[test]
    fn active_image_applies_opacity_multiplier() {
        let song = make_song_with_one_image(0.0, 0.0, 1.0, 1.0, 0.5, 8.0, 0.0, 0.0);
        let frames = active_image_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default(), None);
        assert_eq!(frames.len(), 1);
        assert!((frames[0].alpha - 0.5).abs() < 1e-6);
    }

    #[test]
    fn active_image_applies_linear_fade_in() {
        // 4-beat fade-in, query at half-way → alpha = opacity * 0.5
        let song = make_song_with_one_image(0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 4.0, 0.0);
        let frames = active_image_sources_at(&song, &RowTimeline::preview(2.0), common::mod_plane::ModPlaneRef::default(), None);
        assert_eq!(frames.len(), 1);
        assert!(
            (frames[0].alpha - 0.5).abs() < 1e-6,
            "expected ~0.5, got {}",
            frames[0].alpha
        );
    }

    #[test]
    fn active_image_drops_muted_events() {
        let mut song = make_song_with_one_image(0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        // Flip the only event's `muted` flag.
        for c in song.clip_contents.values_mut() {
            if let Some(events) = c.image_events_mut() {
                events[0].muted = true;
            }
        }
        let frames = active_image_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default(), None);
        assert!(frames.is_empty());
    }

    /// r.md #87: ランチャー主導の行は、アレンジのクリップではなくセルを映す。
    /// 映像 / 字幕と同じ [`RowTimeline`] を通っていることの確認。
    #[test]
    fn ランチャー主導の行はセルの画像を位相で映す() {
        use common::model::{LaunchSettings, RowPlayback, SessionClip};
        // アレンジ: 拍 [0, 8) で x=0.1 の画像。セル: 長さ 4 拍・拍 [2, 4) だけ
        // 見える x=0.9 の画像 (= 位相が効いているかを x で見分ける)。
        let mut song = make_song_with_one_image(0.1, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        let img_id = *song.media.image_sources.keys().next().unwrap();
        let cell_content = song.alloc_content_id();
        song.clip_contents.insert(
            cell_content,
            ClipContent::Image(ImageContent {
                events: vec![ImageEvent {
                    source_id: img_id,
                    event_start_in_clip_beats: 2.0,
                    event_length_beats: 2.0,
                    x: 0.9,
                    y: 0.0,
                    w: 1.0,
                    h: 1.0,
                    opacity: 1.0,
                    rotation_radians: 0.0,
                    flip_h: false,
                    flip_v: false,
                    muted: false,
                    fade_in_beats: 0.0,
                    fade_out_beats: 0.0,
                    fade_in_curve: FadeCurve::Linear,
                    fade_out_curve: FadeCurve::Linear,
                    ..ImageEvent::default()
                }],
            }),
        );
        let cell_clip_id = song.tracks[0].alloc_clip_id();
        song.tracks[0].session_clips.push(SessionClip {
            scene_id: 1,
            clip: Clip {
                id: cell_clip_id,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cell_content,
                ..Clip::default()
            },
            launch: LaunchSettings::default(),
        });
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: cell_clip_id };

        // 拍 3 → 位相 3.0 → セルの event 窓 [2, 4) の中 → x = 0.9。
        let frames = active_image_sources_at(&song, &RowTimeline::preview(3.0), common::mod_plane::ModPlaneRef::default(), None);
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].x, 0.9, "アレンジの画像 (x=0.1) ではなくセルが出る");
        // 拍 5 → 位相 1.0 → セルの event 窓の外 → 何も出ない
        // (アレンジのクリップは拍 5 を覆っているが、行はランチャー主導)。
        assert!(active_image_sources_at(&song, &RowTimeline::preview(5.0), common::mod_plane::ModPlaneRef::default(), None).is_empty());
        // 拍 7 → 位相 3.0 (ループ 2 周目) → また出る。
        let looped = active_image_sources_at(&song, &RowTimeline::preview(7.0), common::mod_plane::ModPlaneRef::default(), None);
        assert_eq!(looped.len(), 1);
        assert_eq!(looped[0].x, 0.9);
    }
}
