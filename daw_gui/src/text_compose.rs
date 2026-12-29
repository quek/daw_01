//! Text overlay composite helpers (`docs/plan_text_overlay.md` §4 P3).
//!
//! Mirrors `image_compose` for `ClipContent::Text`. Walks the song
//! bottom-up, finds every subtitle clip at the playhead beat,
//! resolves the 23 `TextBuiltinParam` track-level automation lanes
//! against the subtitle's own values, and emits one `ActiveTextFrame` per
//! visible text.
//!
//! Caller (preview window + render_video) takes the `ActiveTextFrame`
//! list and pushes one `daw_ui_renderer::GlyphArea` per entry; gui_01
//! handles the offscreen-composite + outline / shadow / rotation /
//! blur passes (M14 Phase 78). daw_01 stays out of glyphon and just
//! supplies the per-frame description.

use std::sync::Arc;

use common::model::{AutomationTarget, Song, TextAlign, TextBuiltinParam, TextContent, Track};

use crate::launcher_time::RowTimeline;

/// One subtitle clip active at the current playhead. Shares the
/// `z_index` numbering with `ActiveVideoFrame` / `ActiveImageFrame`
/// so caller can interleave all three by ascending `z_index` and
/// gui_01's call-order interleave gives the top track the front.
#[derive(Debug, Clone, PartialEq)]
pub struct ActiveTextFrame {
    /// Display string (single line, UTF-8). Already `Arc<str>` so the
    /// caller hands it straight to `GlyphArea.text` (also `Arc<str>`)
    /// with a refcount bump instead of a fresh allocation per frame.
    pub text: Arc<str>,
    /// System font name (`""` = renderer default).
    pub font_family: Arc<str>,
    /// Project-resolution px (= 1920x1080 で 48.0 なら 48 px)。
    /// `FontSize` lane が effective ならその値、 さもなくば字幕の `font_size_px`。
    pub font_size_px: f32,
    /// PiP rect (image と同 idiom、 normalized 0..=1)。 caller が
    /// project resolution の letterbox box 内 px に展開。
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Per-clip alpha = resolved opacity × fade envelope。
    pub alpha: f32,
    /// rect 中心 (= `(x + w/2, y + h/2)` 単位 norm) を旋回中心とする
    /// 2D 回転 (radians, clockwise positive)。 NaN / ±Infinity は
    /// gui_01 renderer 側で 0.0 に正規化される。
    pub rotation_radians: f32,
    /// Horizontal alignment (vertical は単一行 text で center 固定)。
    pub align: TextAlign,
    /// Fill color RGBA (0..=1)。
    pub fill_color: [f32; 4],
    /// Outline color RGBA + width (px)。 `outline_width_px == 0.0` で無効。
    pub outline_color: [f32; 4],
    pub outline_width_px: f32,
    /// Drop shadow color RGBA + offset (px) + blur (px)。
    /// `shadow_color[3] == 0.0` で無効。
    pub shadow_color: [f32; 4],
    pub shadow_offset_px: (f32, f32),
    pub shadow_blur_px: f32,
    /// Bottom-up draw order。 caller がこれで video / image / text を
    /// interleave して higher track を front に置く。
    pub z_index: u32,
    /// この字幕の owning track id。トラック合成画へ
    /// 振り分ける（同一トラックの動画 / PiP / テキストを 1 枚へ）ために使う。
    pub owning_track_id: u32,
    /// この字幕を持つクリップ (`owning_track_id` 上)。配置編集のクリックで選ぶのに使う。
    pub clip_id: u32,
    /// 歌詞の字幕 (`TextContent::lyric_track`) の、先頭から歌い終えた文字数 (カラオケの wipe)。
    /// 歌った所は塗り色、まだの所は塗り色を暗くした色で描く (`group_compose::push_text_glyph`)。
    pub sung_chars: Option<f32>,
}

/// Walk the song bottom-up and return one `ActiveTextFrame` per subtitle
/// clip that is active now. Muted clips, clips with alpha == 0
/// (= opacity × fade resolves to 0), and clips on muted tracks are
/// dropped. Mirrors `image_compose::active_image_sources_at`.
///
/// v35 (r.md #87): 「どのクリップを、どの拍で見るか」は
/// [`RowTimeline::track_scan`] が、オートメーションレーンの値は
/// [`RowTimeline::param_value`] が行ごとに解く — 映像 / 画像と**同じ 1 本**。
pub fn active_text_sources_at(
    song: &Song,
    rows: &RowTimeline<'_>,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> Vec<ActiveTextFrame> {
    let bpm = song.bpm as f64;
    if bpm <= 0.0 {
        return Vec::new();
    }
    let mut out: Vec<ActiveTextFrame> = Vec::new();
    let mut z_index: u32 = 0;
    for track in song.tracks.iter().rev() {
        // 自身の mute だけでなく、 グループ親の mute / solo (audio と同じ
        // effective-mute) で silenced な track は text overlay も無効化する
        // (`Song::track_visually_silenced` が SSoT、 preview / render 共通)。
        if song.track_visually_silenced(track.id) {
            continue;
        }
        // (talk/v26) テキストオーバーレイ表示は字幕デバイスでゲートする
        // (`docs/plan_voicevox_talk.md` §2)。字幕 (`builtin.video.subtitle`) device を
        // 持つトラックの `ClipContent::Text` だけが画面に出る。VOICEVOX device のみの
        // トラック上の Text は「読み上げるが映さない」= ここで skip される。
        if !track.has_subtitle_device() {
            continue;
        }
        // r.md #87: ランチャーが握っていて無音の行は 1 枚も出さない。
        let Some(scan) = rows.track_scan(track) else {
            continue;
        };
        let mut track_emitted = false;
        for clip in scan.clips {
            let local = scan.clip_beat - clip.start_beat;
            if clip.muted || local < 0.0 || local >= clip.length_beats {
                continue;
            }
            let Some(content) = song.clip_contents.get(&clip.content_id).and_then(|c| c.text()) else {
                continue;
            };
            // P7: 歌詞の字幕は本文の代わりに、歌声トラックでいま歌っている行を出す (無ければ何も出さない)。
            let (text, sung_chars) = match content.lyric_track {
                None => (Arc::from(content.text.as_str()), None),
                Some(tid) => match lyric_line_at(song, rows, tid) {
                    Some(k) => (Arc::from(k.text.as_str()), Some(k.sung_chars)),
                    None => continue,
                },
            };
            let resolved = resolve_text_fields(track, song, rows, content, mod_plane);
            // 字幕は窓の間ずっと出るので、fade は窓の頭からの拍で読む (映像 / 画像 / 音と同じ式)。
            let alpha = resolved.opacity * scan.fade_gain(&clip.window_fade(), local);
            if alpha <= 0.0 {
                continue;
            }
            out.push(ActiveTextFrame {
                text,
                font_family: Arc::from(content.font_family.as_str()),
                font_size_px: resolved.font_size_px,
                x: resolved.x,
                y: resolved.y,
                w: resolved.w,
                h: resolved.h,
                alpha,
                rotation_radians: resolved.rotation_radians,
                align: content.align,
                fill_color: resolved.fill_color,
                outline_color: resolved.outline_color,
                outline_width_px: resolved.outline_width_px,
                shadow_color: resolved.shadow_color,
                shadow_offset_px: resolved.shadow_offset_px,
                shadow_blur_px: resolved.shadow_blur_px,
                z_index,
                owning_track_id: track.id,
                clip_id: clip.id,
                sung_chars,
            });
            track_emitted = true;
        }
        if track_emitted {
            z_index += 1;
        }
    }
    out
}

/// 歌声トラック `track_id` のクリップの本文の、いま出す行 (`common::lyric_karaoke`)。いま鳴っているクリップを
/// 先に見て、無ければ歌い出しの少し前 / 歌い終えた少し後のクリップも見る (クリップの端でも先に出し、
/// 少し残す)。歌い終えて残しているだけの行より、これから歌う行を優先する。ランチャーが握る行もアレンジ行も同じ
/// [`RowTimeline::track_scan`] で見る (映像 / 字幕と同じ 1 本)。
fn lyric_line_at(song: &Song, rows: &RowTimeline<'_>, track_id: u32) -> Option<common::lyric_karaoke::KaraokeLine> {
    use common::lyric_karaoke::{HOLD_BEATS, LEAD_BEATS};
    let track = song.tracks.iter().find(|t| t.id == track_id)?;
    let scan = rows.track_scan(track)?;
    let b = scan.clip_beat;
    let inside = |c: &&common::model::Clip| b >= c.start_beat && b < c.start_beat + c.length_beats;
    let near = |c: &&common::model::Clip| b >= c.start_beat - LEAD_BEATS && b < c.start_beat + c.length_beats + HOLD_BEATS;
    let line = |clip: &'_ common::model::Clip| {
        let common::model::ClipContent::Midi(content) = song.clip_contents.get(&clip.content_id)? else {
            return None;
        };
        let sung_to = scan.settled(b, clip.start_beat + clip.length_beats);
        common::lyric_karaoke::karaoke_at(clip, content, clip.song_to_content_beat(b), clip.song_to_content_beat(sung_to))
    };
    let clips = scan.clips.iter().filter(inside).chain(scan.clips.iter().filter(|c| !inside(c) && near(c)));
    let mut lines: Vec<_> = clips.filter_map(|clip| Some((clip, line(clip)?))).collect();
    let singing = lines.first().is_some_and(|(clip, line)| inside(clip) && !clip.muted && !line.done);
    // クリップの並びは時刻順とは限らないので、これから歌う行は始まりのいちばん早いものを選ぶ。
    let next = lines.iter().enumerate().filter(|(_, (clip, line))| !singing && !clip.muted && !line.done);
    let next = next.min_by(|a, b| a.1.0.start_beat.total_cmp(&b.1.0.start_beat));
    // 残しているだけの行どうしなら、最後に歌ったもの (ミュートしたクリップは歌っていない)。
    let left = || {
        let done = lines.iter().enumerate().filter(|(_, (_, line))| line.done);
        done.max_by(|(_, (a, _)), (_, (b, _))| b.muted.cmp(&a.muted).then(a.start_beat.total_cmp(&b.start_beat)))
    };
    let next = next.or_else(|| if singing { None } else { left() }).map_or(0, |(i, _)| i);
    (next < lines.len()).then(|| lines.swap_remove(next).1)
}

/// `common::model::TextAlign` を gui_01 renderer の `HAlign` へ写す
/// **唯一の変換点**。 preview (`preview_window`) と export (`render_video`) の
/// 双方がこれを使う。 揃え計算は box (`GlyphArea.box_width` + `align_h`) を渡して
/// レンダラが実 glyph 幅で行うので、 daw_01 側に文字幅推定は持たない (旧
/// `char_count * 0.55` 推定を撤去、 CJK ずれ + preview/export 二重手書きの解消)。
pub fn halign_for(align: TextAlign) -> daw_ui_renderer::HAlign {
    match align {
        TextAlign::Left => daw_ui_renderer::HAlign::Left,
        TextAlign::Center => daw_ui_renderer::HAlign::Center,
        TextAlign::Right => daw_ui_renderer::HAlign::Right,
    }
}

/// All 14 lane-overridable fields resolved against `track`'s
/// `TextBuiltinParam` lanes. `opacity` is returned separately because
/// the caller multiplies it into the fade envelope before storing the
/// composite alpha.
struct ResolvedText {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    opacity: f32,
    rotation_radians: f32,
    font_size_px: f32,
    fill_color: [f32; 4],
    outline_color: [f32; 4],
    outline_width_px: f32,
    shadow_color: [f32; 4],
    shadow_offset_px: (f32, f32),
    shadow_blur_px: f32,
}

/// Resolve each lane-overridable `TextContent` field against the
/// `TextBuiltinParam` lane (if any). Every value is brought into what the
/// field can hold ([`TextBuiltinParam::fit`]).
fn resolve_text_fields(
    track: &Track,
    song: &Song,
    rows: &RowTimeline<'_>,
    text: &TextContent,
    mod_plane: common::mod_plane::ModPlaneRef<'_>,
) -> ResolvedText {
    let value = |field: TextBuiltinParam| -> f32 {
        field.fit(rows.shown_value(track, &AutomationTarget::TextBuiltin(field), song, text.param(field), mod_plane))
    };
    use TextBuiltinParam as P;
    ResolvedText {
        x: value(P::X),
        y: value(P::Y),
        w: value(P::W),
        h: value(P::H),
        opacity: value(P::Opacity),
        rotation_radians: value(P::Rotation),
        font_size_px: value(P::FontSize),
        fill_color: [P::FillR, P::FillG, P::FillB, P::FillA].map(value),
        outline_color: [P::OutlineR, P::OutlineG, P::OutlineB, P::OutlineA].map(value),
        outline_width_px: value(P::OutlineWidth),
        shadow_color: [P::ShadowR, P::ShadowG, P::ShadowB, P::ShadowA].map(value),
        shadow_offset_px: (value(P::ShadowOffsetX), value(P::ShadowOffsetY)),
        shadow_blur_px: value(P::ShadowBlur),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{Clip, ClipContent, ClipFade, ClipKey, FadeCurve};

    #[allow(clippy::too_many_arguments)]
    fn make_song_with_one_text(
        text: &str,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        opacity: f32,
        length_beats: f64,
        fade_in: f64,
        fade_out: f64,
    ) -> Song {
        let mut song = Song {
            bpm: 120.0,
            length_beats: 32.0,
            ..Song::default()
        };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Text(TextContent { text: text.into(), x, y, w, h, opacity, ..TextContent::default() }),
        );
        let track_id = song.alloc_track_id();
        let mut track = crate::app::track_with(|t| {
            t.id = track_id;
            t.name = "T".into();
            // (v26) 表示は字幕デバイスで gate される → テストトラックにも挿す。
            t.devices.push(common::model::Device::Plugin(common::model::PluginInstance::with_ports(
                common::plugin_db::SUBTITLE_ID.to_string(),
                common::plugin_format::PluginFormat::Builtin,
                common::port_config::PortConfig {
                    has_video_input: true,
                    has_video_output: true,
                    ..Default::default()
                },
            )));
        });
        let cl = track.alloc_clip_id();
        track.clips.push(Clip {
            id: cl,
            length_beats,
            content_id: cid,
            fade: ClipFade { in_beats: fade_in, out_beats: fade_out, ..ClipFade::default() },
            ..Default::default()
        });
        song.tracks.push(track);
        song
    }

    /// 頭と尻のフェードは、それぞれの曲線で効く (真ん中では曲線の違いが見えないので、1/4 の所で見る)。
    #[test]
    fn フェードは頭と尻のそれぞれの曲線で効く() {
        let mut song = make_song_with_one_text("Hi", 0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        song.tracks[0].clips[0].fade = ClipFade {
            in_beats: 2.0,
            out_beats: 2.0,
            in_curve: FadeCurve::SCurve,
            out_curve: FadeCurve::Exponential,
            ..ClipFade::default()
        };
        for (beat, want) in [(0.5, 0.146_447), (7.5, 0.0625)] {
            let frames = active_text_sources_at(&song, &RowTimeline::preview(beat), common::mod_plane::ModPlaneRef::default());
            let got = frames[0].alpha;
            assert!((got - want).abs() < 1e-3, "拍 {beat}: {got}");
        }
    }

    #[test]
    fn active_text_returns_single_layer_inside_clip() {
        let song = make_song_with_one_text("Hello", 0.1, 0.4, 0.8, 0.2, 1.0, 8.0, 0.0, 0.0);
        let frames = active_text_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default());
        assert_eq!(frames.len(), 1);
        let f = &frames[0];
        assert_eq!(&*f.text, "Hello");
        assert_eq!(f.x, 0.1);
        assert_eq!(f.y, 0.4);
        assert_eq!(f.w, 0.8);
        assert_eq!(f.h, 0.2);
        assert!((f.alpha - 1.0).abs() < 1e-6);
        assert_eq!(f.z_index, 0);
    }

    /// r.md #132 残件: 字幕を割っても、どの拍でも分割前と同じ字幕を同じ不透明度で出す — 切り口で途切れず、
    /// 切り口を跨ぐ fade のランプも続く。
    #[test]
    fn 分割した字幕は切れ目なく分割前と同じに出る() {
        let song = make_song_with_one_text("こんにちは", 0.1, 0.4, 0.8, 0.2, 0.9, 8.0, 2.75, 3.5);
        let frames = |song: &Song| -> Vec<(String, f32)> {
            (0..160)
                .map(|i| 8.0 * (f64::from(i) + 0.5) / 160.0)
                .map(|beat| {
                    let f = active_text_sources_at(song, &RowTimeline::preview(beat), common::mod_plane::ModPlaneRef::default());
                    assert_eq!(f.len(), 1, "拍 {beat} は字幕 1 枚");
                    (f[0].text.to_string(), f[0].alpha)
                })
                .collect()
        };
        let mut split = song.clone();
        let (track_id, clip_id) = (song.tracks[0].id, song.tracks[0].clips[0].id);
        assert_eq!(split.split_clip(ClipKey { track_id, clip_id }, &[2.25, 6.0]).len(), 3);
        for (i, (w, s)) in frames(&song).iter().zip(frames(&split)).enumerate() {
            assert_eq!(w.0, s.0, "#{i}");
            assert!((w.1 - s.1).abs() < 1e-5, "#{i}: 不透明度 {} / {}", w.1, s.1);
        }
    }

    #[test]
    fn active_text_returns_empty_outside_clip() {
        let song = make_song_with_one_text("Hi", 0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        let frames = active_text_sources_at(&song, &RowTimeline::preview(16.0), common::mod_plane::ModPlaneRef::default());
        assert!(frames.is_empty());
    }

    #[test]
    fn active_text_applies_opacity_multiplier() {
        let song = make_song_with_one_text("Hi", 0.0, 0.0, 1.0, 1.0, 0.5, 8.0, 0.0, 0.0);
        let frames = active_text_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default());
        assert_eq!(frames.len(), 1);
        assert!((frames[0].alpha - 0.5).abs() < 1e-6);
    }

    #[test]
    fn active_text_drops_muted_clips() {
        let mut song = make_song_with_one_text("Hi", 0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        song.tracks[0].clips[0].muted = true;
        let frames = active_text_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default());
        assert!(frames.is_empty());
    }

    #[test]
    fn active_text_inherits_default_styles() {
        // No automation lanes → `ActiveTextFrame` should mirror the
        // subtitle's default colors / sizes verbatim (= no lane override).
        let song = make_song_with_one_text(
            "T",
            0.0,
            0.4,
            1.0,
            0.2,
            1.0,
            8.0,
            0.0,
            0.0,
        );
        let frames = active_text_sources_at(&song, &RowTimeline::preview(4.0), common::mod_plane::ModPlaneRef::default());
        let f = &frames[0];
        // TextContent::default() の値 (`common::model::text_content`)。
        assert_eq!(f.font_size_px, 64.0);
        assert_eq!(f.fill_color, [1.0, 1.0, 1.0, 1.0]);
        assert_eq!(f.outline_width_px, 0.0);
        assert_eq!(f.shadow_blur_px, 0.0);
        assert_eq!(f.shadow_offset_px, (0.0, 0.0));
        assert_eq!(f.align, TextAlign::Center);
    }

    /// 歌のクリップを行の境目で割っても、次の行は割る前と同じ拍で先に出る (前のクリップは 1 行目を残しているだけなので譲る)。
    #[test]
    fn 行の境目で割っても次の行を先に出す() {
        use common::model::{MidiContent, Note};
        let mut song = make_song_with_one_text("", 0.0, 0.0, 1.0, 1.0, 1.0, 16.0, 0.0, 0.0);
        let sung = song.alloc_content_id();
        let notes = [0.0, 1.0, 2.0, 3.5, 4.5].iter().zip(1..);
        let notes = notes.map(|(&start_beat, id)| Note { id, start_beat, duration_beats: 1.0, pitch: 60, ..Note::default() }).collect();
        song.clip_contents.insert(sung, ClipContent::Midi(MidiContent { notes, lyric_text: "あいう\nえお".into(), ..Default::default() }));
        let whole = vec![Clip { id: 1, length_beats: 8.0, content_id: sung, ..Clip::default() }];
        let pieces = vec![
            Clip { length_beats: 3.5, ..whole[0].clone() },
            Clip { id: 2, start_beat: 3.5, length_beats: 4.5, content_offset_beats: 3.5, ..whole[0].clone() },
        ];
        let singer = song.alloc_track_id();
        song.tracks.push(crate::app::track_with(|t| (t.id, t.clips) = (singer, whole)));
        let line = |song: &Song, beat| lyric_line_at(song, &RowTimeline::preview(beat), singer).map(|k| (k.text, k.sung_chars));
        let beats = [2.8, 3.2, 3.6];
        let before = beats.map(|b| line(&song, b));
        assert_eq!(before[1], Some(("えお".into(), 0.0)), "前提: 割る前は先に出る");
        song.tracks.last_mut().unwrap().clips = pieces;
        assert_eq!(beats.map(|b| line(&song, b)), before);

        // 書き出しの最後に止めて映す絵は、行を替えずに、窓の終わりまで歌った所を塗る。
        let held = |song: &Song, beat, end| lyric_line_at(song, &RowTimeline::preview(beat).settling_at(end), singer).map(|k| (k.text, k.sung_chars));
        assert_eq!(line(&song, 4.4), Some(("えお".into(), 0.9)), "前提: 描いた最後のコマは塗り残す");
        assert_eq!(held(&song, 4.4, 4.5), Some(("えお".into(), 1.0)));
        assert_eq!(held(&song, 2.3, 2.5), Some(("あいう".into(), 2.5)));

        // 後ろから割って並びが前後した短い片: 間の片を飛ばして先の行を出さない。
        let piece = |id, start: f64, end: f64| Clip { id, start_beat: start, length_beats: end - start, content_offset_beats: start, content_id: sung, ..Clip::default() };
        let content = song.clip_contents.get_mut(&sung).and_then(ClipContent::midi_mut).unwrap();
        content.lyric_text = "あいうえお".into();
        for (n, (start, len)) in content.notes.iter_mut().zip([(0.0, 0.5), (1.0, 0.5), (2.0, 0.5), (3.0, 0.5), (3.5, 1.0)]) {
            (n.start_beat, n.duration_beats) = (start, len);
        }
        song.tracks.last_mut().unwrap().clips = vec![piece(1, 0.0, 3.0), piece(2, 3.5, 8.0), piece(3, 3.0, 3.5)];
        assert_eq!([2.7, 3.0].map(|b| line(&song, b)), [2.7, 3.0].map(|_| Some(("あいうえお".into(), 3.0))));
        // 短い片が 2 つとも歌い終えて残っている間、塗りは前の片の分へ戻らない。
        song.tracks.last_mut().unwrap().clips = vec![piece(1, 0.0, 3.5), piece(2, 3.5, 4.5)];
        assert_eq!([4.4, 4.45, 4.6].map(|b| line(&song, b).map(|(_, sung)| sung.ceil())), [Some(5.0); 3]);
        song.tracks.last_mut().unwrap().clips = vec![piece(1, 0.0, 3.25), piece(2, 3.25, 3.5), piece(3, 3.5, 3.75)];
        assert_eq!([3.7, 3.8, 4.2].map(|b| line(&song, b).map(|(_, sung)| sung.ceil())), [Some(5.0); 3]);
        // 後ろの片がミュートなら、歌った前の片の行が残る。
        song.tracks.last_mut().unwrap().clips = vec![piece(1, 0.0, 3.5), Clip { muted: true, ..piece(2, 3.5, 4.0) }];
        assert_eq!([3.6, 3.9, 4.2].map(|b| line(&song, b)), [3.6, 3.9, 4.2].map(|_| Some(("あいうえお".into(), 4.0))));
    }

    /// r.md #87: ランチャー主導の行は、アレンジのクリップではなくセルの字幕を出す。
    /// 映像 / 画像と同じ [`RowTimeline`] を通っていることの確認。
    #[test]
    fn ランチャー主導の行はセルの字幕を位相で出す() {
        use common::model::{Clip, LaunchSettings, RowPlayback, SessionClip};
        // アレンジ: 拍 [0, 8) で "アレンジ"。セル: 長さ 4 拍で "セル"。頭 2 拍で現れるので、位相が不透明度に出る。
        let mut song = make_song_with_one_text("アレンジ", 0.0, 0.0, 1.0, 1.0, 1.0, 8.0, 0.0, 0.0);
        let cell_content = song.alloc_content_id();
        song.clip_contents.insert(
            cell_content,
            ClipContent::Text(TextContent { text: "セル".into(), ..TextContent::default() }),
        );
        let cell_clip_id = song.tracks[0].alloc_clip_id();
        song.tracks[0].session_clips.push(SessionClip {
            scene_id: 1,
            clip: Clip {
                id: cell_clip_id,
                start_beat: 0.0,
                length_beats: 4.0,
                content_id: cell_content,
                fade: ClipFade { in_beats: 2.0, ..ClipFade::default() },
                ..Clip::default()
            },
            launch: LaunchSettings::default(),
        });
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: cell_clip_id };

        // 拍 5 → 位相 1.0 (fade の途中) / 拍 7 → 位相 3.0。アレンジ側も覆っている拍だが、行はランチャー主導。
        for (beat, alpha) in [(5.0, 0.5), (7.0, 1.0)] {
            let frames = active_text_sources_at(&song, &RowTimeline::preview(beat), common::mod_plane::ModPlaneRef::default());
            assert_eq!(frames.iter().map(|f| (&*f.text, f.alpha)).collect::<Vec<_>>(), [("セル", alpha)], "拍 {beat}");
        }
        // 行を止めるとアレンジへは戻らず、やはり何も出ない。
        song.tracks[0].launcher = RowPlayback::LauncherStopped;
        assert!(active_text_sources_at(&song, &RowTimeline::preview(5.0), common::mod_plane::ModPlaneRef::default()).is_empty());
    }
}
