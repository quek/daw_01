//! **字幕** ([`ClipContent::Text`]) — 1 つのクリップが 1 つの字幕 (`docs/plan_text_overlay.md` §1.1)。
//!
//! 中身 ([`TextContent`]) は文と見た目だけで、**時間軸を持たない**: 字幕はクリップの窓が見えている間ずっと出る。
//! 窓の端に付くものは中身ではなくクリップが持つ — 両端の fade ([`Clip::fade`]) と、読み上げない続きの片の印
//! ([`Clip::continuation`])。中身を共有するリンクしたクリップも、出る長さ・fade・読み上げはそれぞれ独立する。
//!
//! 音声 / 映像 / 画像の content は中に event の列を持つ (Audio Editor での切り貼り・口パクの自動生成が要る) が、
//! 字幕に同じ形を持たせると、1 つずつ選べない字幕が 1 つのクリップの中に溜まる (v54 まで。結合や、分割した片の
//! 文を変えて端を伸ばすとできた)。複数の字幕は複数のクリップで表す。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use super::{Clip, ClipContent, EventFade, FadeCurve, ParamRange, TextBuiltinParam, is_zero_f64};

/// 字幕の横方向の揃え (`docs/plan_text_overlay.md` §1.5)。縦は 1 行なので枠の中央に固定。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

/// 字幕 1 つの中身 = 文と見た目 (`docs/plan_text_overlay.md` §2.2)。位置 `(x, y, w, h)` は動画の画面を `0..=1` とした
/// 枠 (画像と同じ)、px は動画の解像度が基準。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct TextContent {
    /// 表示する文 (1 行、改行なし)。VOICEVOX のトラックでは読み上げる文でもある ([`Clip::reading`])。
    pub text: String,
    /// システムのフォント名 (`""` = 既定)。見つからなければ代わりのフォントで描く。
    pub font_family: String,
    pub font_size_px: f32,
    /// 塗り色 RGBA (`0..=1`)。
    pub fill_color: [f32; 4],
    pub outline_color: [f32; 4],
    /// 縁取りの太さ (`0` = 無し)。
    pub outline_width_px: f32,
    /// 影の色 (アルファ `0` = 影なし)。
    pub shadow_color: [f32; 4],
    pub shadow_offset_px: (f32, f32),
    pub shadow_blur_px: f32,
    pub align: TextAlign,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// 全体の不透明度 (`0..=1`)。fade と掛け合わせる。
    pub opacity: f32,
    /// 枠の中心まわりの回転 (radians、時計回りが正)。
    pub rotation_radians: f32,
    /// `docs/plan_daw_screen_mv.md` P7: **歌詞の字幕**。`Some(歌声トラックの id)` なら `text` の代わりに、そのトラックで
    /// いま鳴っている歌声クリップの本文の 1 行を出し、歌った所まで色を変える (`common::lyric_karaoke`)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lyric_track: Option<u32>,
}

impl Default for TextContent {
    fn default() -> Self {
        Self {
            text: String::new(),
            font_family: String::new(),
            font_size_px: 64.0,
            fill_color: [1.0, 1.0, 1.0, 1.0],
            outline_color: [0.0, 0.0, 0.0, 1.0],
            outline_width_px: 0.0,
            shadow_color: [0.0, 0.0, 0.0, 0.5],
            shadow_offset_px: (0.0, 0.0),
            shadow_blur_px: 0.0,
            align: TextAlign::Center,
            // 中央付近の横帯。
            x: 0.0,
            y: 0.4,
            w: 1.0,
            h: 0.2,
            opacity: 1.0,
            rotation_radians: 0.0,
            lyric_track: None,
        }
    }
}

/// クリップの窓の両端に付く fade ([`Clip::fade`])。各値の意味は [`EventFade`] の同じ名前のものと同じで、位置と長さは
/// クリップの窓から決まる ([`Clip::window_fade`])。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
#[serde(default)]
pub struct ClipFade {
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub in_beats: f64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub out_beats: f64,
    pub in_curve: FadeCurve,
    pub out_curve: FadeCurve,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub in_lead_beats: f64,
    #[serde(skip_serializing_if = "is_zero_f64")]
    pub out_trail_beats: f64,
}

impl ClipFade {
    /// fade を一度も触っていないクリップ (保存しない)。
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }

    /// 外から来た値 (ファイル / クリップボード) の非有限・負を「掛かっていない」の 0 にする。
    pub fn sanitize(&mut self) {
        for beats in [&mut self.in_beats, &mut self.out_beats, &mut self.in_lead_beats, &mut self.out_trail_beats] {
            *beats = if beats.is_finite() { beats.max(0.0) } else { 0.0 };
        }
    }

    /// `fade` の長さ・曲線・張り出しだけを取り出す (位置と長さはクリップの窓が持つ)。
    #[must_use]
    pub fn of(fade: &EventFade) -> Self {
        Self {
            in_beats: fade.fade_in_beats,
            out_beats: fade.fade_out_beats,
            in_curve: fade.fade_in_curve,
            out_curve: fade.fade_out_curve,
            in_lead_beats: fade.fade_in_lead_beats,
            out_trail_beats: fade.fade_out_trail_beats,
        }
    }
}

impl TextBuiltinParam {
    pub const ALL: [Self; 23] = [
        Self::X,
        Self::Y,
        Self::W,
        Self::H,
        Self::Opacity,
        Self::Rotation,
        Self::FontSize,
        Self::FillR,
        Self::FillG,
        Self::FillB,
        Self::FillA,
        Self::OutlineR,
        Self::OutlineG,
        Self::OutlineB,
        Self::OutlineA,
        Self::OutlineWidth,
        Self::ShadowR,
        Self::ShadowG,
        Self::ShadowB,
        Self::ShadowA,
        Self::ShadowOffsetX,
        Self::ShadowOffsetY,
        Self::ShadowBlur,
    ];

    /// 値域 (枠・色・不透明度は割合、回転は radian、ほかは動画の解像度での px)。**唯一の表** — オートメーションの目盛・
    /// 書く値 ([`TextContent::set_param`])・外から来た値 ([`TextContent::sanitize`])・画面の欄が全部ここを引く。
    #[must_use]
    pub fn range(self) -> ParamRange {
        match self {
            Self::Rotation => crate::automation::ROTATION,
            Self::FontSize => ParamRange::Linear { lo: 1.0, hi: 4096.0 },
            Self::OutlineWidth | Self::ShadowBlur => ParamRange::Linear { lo: 0.0, hi: 1024.0 },
            Self::ShadowOffsetX | Self::ShadowOffsetY => ParamRange::Linear { lo: -1024.0, hi: 1024.0 },
            Self::X
            | Self::Y
            | Self::W
            | Self::H
            | Self::Opacity
            | Self::FillR
            | Self::FillG
            | Self::FillB
            | Self::FillA
            | Self::OutlineR
            | Self::OutlineG
            | Self::OutlineB
            | Self::OutlineA
            | Self::ShadowR
            | Self::ShadowG
            | Self::ShadowB
            | Self::ShadowA => ParamRange::Linear { lo: 0.0, hi: 1.0 },
        }
    }

    /// `value` をこの欄が持てる値へ揃える: 回転は `-π..π` へ折り返し、影のずれはそのまま (目盛の外へも置ける)、ほかは
    /// 値域 ([`Self::range`]) へ収める。NaN は収まらずに残る (外から来た値は [`TextContent::sanitize`] が除く)。
    #[must_use]
    pub fn fit(self, value: f32) -> f32 {
        match self {
            Self::Rotation => super::wrap_angle(value),
            Self::ShadowOffsetX | Self::ShadowOffsetY => value,
            _ => self.range().clamp(value),
        }
    }
}

/// 数値の欄 ([`TextBuiltinParam`]) と field の対応表。読む [`TextContent::param`] と書く [`TextContent::set_param`] が
/// 同じこれを使う。
macro_rules! param_field {
    ($text:ident, $p:expr, $($borrow:tt)+) => {
        match $p {
            TextBuiltinParam::X => $($borrow)+ $text.x,
            TextBuiltinParam::Y => $($borrow)+ $text.y,
            TextBuiltinParam::W => $($borrow)+ $text.w,
            TextBuiltinParam::H => $($borrow)+ $text.h,
            TextBuiltinParam::Opacity => $($borrow)+ $text.opacity,
            TextBuiltinParam::Rotation => $($borrow)+ $text.rotation_radians,
            TextBuiltinParam::FontSize => $($borrow)+ $text.font_size_px,
            TextBuiltinParam::FillR => $($borrow)+ $text.fill_color[0],
            TextBuiltinParam::FillG => $($borrow)+ $text.fill_color[1],
            TextBuiltinParam::FillB => $($borrow)+ $text.fill_color[2],
            TextBuiltinParam::FillA => $($borrow)+ $text.fill_color[3],
            TextBuiltinParam::OutlineR => $($borrow)+ $text.outline_color[0],
            TextBuiltinParam::OutlineG => $($borrow)+ $text.outline_color[1],
            TextBuiltinParam::OutlineB => $($borrow)+ $text.outline_color[2],
            TextBuiltinParam::OutlineA => $($borrow)+ $text.outline_color[3],
            TextBuiltinParam::OutlineWidth => $($borrow)+ $text.outline_width_px,
            TextBuiltinParam::ShadowR => $($borrow)+ $text.shadow_color[0],
            TextBuiltinParam::ShadowG => $($borrow)+ $text.shadow_color[1],
            TextBuiltinParam::ShadowB => $($borrow)+ $text.shadow_color[2],
            TextBuiltinParam::ShadowA => $($borrow)+ $text.shadow_color[3],
            TextBuiltinParam::ShadowOffsetX => $($borrow)+ $text.shadow_offset_px.0,
            TextBuiltinParam::ShadowOffsetY => $($borrow)+ $text.shadow_offset_px.1,
            TextBuiltinParam::ShadowBlur => $($borrow)+ $text.shadow_blur_px,
        }
    };
}

impl TextContent {
    /// 数値の欄 `p` の値 (回転は radians)。
    #[must_use]
    pub fn param(&self, p: TextBuiltinParam) -> f32 {
        *param_field!(self, p, &)
    }

    /// 数値の欄 `p` へ書く。値は欄の持てる値へ揃える ([`TextBuiltinParam::fit`])。
    pub fn set_param(&mut self, p: TextBuiltinParam, value: f32) {
        *param_field!(self, p, &mut) = p.fit(value);
    }

    /// 外から来た値 (ファイル / クリップボード) を描ける値にする: 非有限は既定値に、ほかは欄の持てる値へ揃える。
    pub fn sanitize(&mut self) {
        let default = Self::default();
        for p in TextBuiltinParam::ALL {
            let value = self.param(p);
            self.set_param(p, if value.is_finite() { value } else { default.param(p) });
        }
    }

    /// (VOICEVOX のトラックで) 声にできる文か。 文の無い字幕と、歌詞の字幕は読まない。
    #[must_use]
    pub fn is_speakable(&self) -> bool {
        !self.text.is_empty() && self.lyric_track.is_none()
    }
}

impl Clip {
    /// 字幕クリップの fade を、クリップの窓 (content-local 拍) に掛かる [`EventFade`] として読む。
    #[must_use]
    pub fn window_fade(&self) -> EventFade {
        let f = self.fade;
        EventFade {
            start_in_clip_beats: self.content_offset_beats,
            len_beats: self.length_beats,
            fade_in_beats: f.in_beats,
            fade_out_beats: f.out_beats,
            fade_in_curve: f.in_curve,
            fade_out_curve: f.out_curve,
            fade_in_lead_beats: f.in_lead_beats,
            fade_out_trail_beats: f.out_trail_beats,
        }
    }

    /// この clip が (VOICEVOX のトラックで) **頭から読み上げる** 字幕。読み上げないもの — 声にできない文
    /// ([`TextContent::is_speakable`])、分割の続きの片 ([`Self::continuation`])、ミュートしたクリップ — と、字幕でない
    /// content は `None`。
    ///
    /// 読み上げのトリガ (daw_audio)・VOICEVOX へ渡す読み上げの一覧・口パクの入力が全部ここを通る (どれか 1 つでも
    /// 条件がずれると、鳴らない文の口が動いたり、切り口ごとに同じ文を読み直したりする)。
    #[must_use]
    pub fn reading<'a>(&self, content: &'a ClipContent) -> Option<&'a TextContent> {
        content.text().filter(|t| t.is_speakable() && !self.continuation && !self.muted)
    }
}

#[cfg(test)]
mod tests {
    use super::super::{ClipKey, Song, Track};
    use super::*;

    const KEY: ClipKey = ClipKey { track_id: 1, clip_id: 1 };

    /// 拍 4..12 に出る字幕クリップ 1 つ (頭 3 拍で現れ、尻 5 拍で消える)。
    fn song() -> Song {
        let mut song = Song::default();
        let text = TextContent { text: "こんにちは".into(), ..TextContent::default() };
        let content_id = song.alloc_content(ClipContent::Text(text), "字幕".into());
        let fade = ClipFade { in_beats: 3.0, out_beats: 5.0, out_curve: FadeCurve::SCurve, ..ClipFade::default() };
        let clip = Clip { id: 1, start_beat: 4.0, length_beats: 8.0, content_id, fade, ..Clip::default() };
        song.tracks = vec![Track { id: 1, clips: vec![clip], next_clip_id: 2, ..Track::default() }];
        song
    }

    fn clips(song: &Song) -> Vec<Clip> {
        let mut clips = song.tracks[0].clips.clone();
        clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        clips
    }

    fn gain(clips: &[Clip], beat: f64) -> f32 {
        let clip = clips.iter().find(|c| c.start_beat <= beat && beat < c.start_beat + c.length_beats).expect("字幕が出ている");
        clip.window_fade().gain_at(beat - clip.start_beat)
    }

    fn reads(song: &Song) -> Vec<bool> {
        clips(song).iter().map(|c| c.reading(&song.clip_contents[&c.content_id]).is_some()).collect()
    }

    #[test]
    fn a_split_subtitle_looks_the_same_is_read_once_and_has_its_own_text() {
        let mut song = song();
        let whole = clips(&song);
        let keys = song.split_clip(KEY, &[5.5, 9.0]);
        let pieces = clips(&song);
        assert_eq!(keys.iter().map(|k| k.clip_id).collect::<Vec<_>>(), pieces.iter().map(|c| c.id).collect::<Vec<_>>());
        for i in 0..160 {
            let beat = 4.0 + 8.0 * (f64::from(i) + 0.5) / 160.0;
            assert!((gain(&pieces, beat) - gain(&whole, beat)).abs() < 1e-5, "拍 {beat}");
        }
        assert_eq!(reads(&song), [true, false, false], "1 つの文は最初の片だけが読む");
        assert_eq!(pieces[0].content_id, whole[0].content_id, "先頭の片は元の中身のまま (リンクは切れない)");
        let last = pieces[2].content_id;
        song.clip_contents.get_mut(&last).unwrap().text_mut().unwrap().text = "さようなら".into();
        let texts: Vec<&str> = pieces.iter().map(|c| song.clip_contents[&c.content_id].text().unwrap().text.as_str()).collect();
        assert_eq!(texts, ["こんにちは", "こんにちは", "さようなら"]);
        assert_eq!(song.content_name(last), "字幕");
    }

    #[test]
    fn an_overwritten_head_is_read_from_the_new_start() {
        let mut head = song();
        head.carve_clip_range(1, 0.0, 6.0, None);
        assert_eq!(reads(&head), [true], "頭を上書きされた字幕は、残った所の頭から読む");
        let left = &clips(&head)[0];
        assert_eq!((left.start_beat, left.length_beats, left.fade.in_lead_beats), (6.0, 6.0, 2.0));
    }

    /// 真ん中を抜かれた字幕は 2 つの字幕になる: 読むのは前の片だけで、文は別々に直せる。
    #[test]
    fn a_hole_leaves_two_subtitles_with_their_own_text() {
        let over = |song: &Song| Clip { start_beat: 6.0, length_beats: 2.0, content_id: song.tracks[0].clips[0].content_id + 1, ..Clip::default() };
        type Cut<'a> = (&'a str, &'a dyn Fn(&mut Song));
        let cuts: [Cut; 3] = [
            ("範囲を削る", &|song| song.carve_clip_range(1, 6.0, 8.0, None)),
            ("上に置く", &|song| assert!(song.place_clip(1, over(song)).is_some())),
            ("読み込み時の重なりの解消", &|song| {
                let clip = Clip { id: 2, ..over(song) };
                song.tracks[0].clips.push(clip);
                assert!(song.resolve_clip_overlaps());
            }),
        ];
        for (label, cut) in cuts {
            let mut song = song();
            let whole = clips(&song)[0].content_id;
            cut(&mut song);
            let pieces: Vec<Clip> = clips(&song).into_iter().filter(|c| c.start_beat != 6.0).collect();
            let [left, right] = &pieces[..] else { panic!("{label}: {pieces:?}") };
            assert_eq!((left.start_beat, right.start_beat, left.continuation, right.continuation), (4.0, 8.0, false, true), "{label}");
            assert_eq!(left.content_id, whole, "{label}: 前の片は元の中身のまま (リンクは切れない)");
            song.clip_contents.get_mut(&right.content_id).unwrap().text_mut().unwrap().text = "さようなら".into();
            assert_eq!(song.clip_contents[&whole].text().unwrap().text, "こんにちは", "{label}");
        }
    }

    #[test]
    fn linked_subtitles_share_the_text_but_not_the_fade() {
        let mut song = song();
        let copy = Clip { id: 2, start_beat: 20.0, ..clips(&song)[0].clone() };
        song.tracks[0].clips.push(copy);
        let linked = ClipKey { clip_id: 2, ..KEY };
        assert!(song.set_clip_fade(linked, 0, |f| EventFade { fade_in_beats: 1.0, ..f }));
        assert_eq!(clips(&song).iter().map(|c| c.fade.in_beats).collect::<Vec<_>>(), [3.0, 1.0]);
    }

    /// 外から来た値は、非有限なら既定値、範囲の外なら端 (回転は折り返し、影のずれはそのまま)。
    #[test]
    fn sanitize_brings_every_param_into_range() {
        let default = TextContent::default();
        for p in TextBuiltinParam::ALL {
            let sanitized = |value: f32| {
                let mut text = default.clone();
                *param_field!(text, p, &mut) = value;
                text.sanitize();
                text.param(p)
            };
            assert_eq!(sanitized(f32::NAN), default.param(p), "{p:?}");
            let (lo, hi) = p.range().bounds();
            match p {
                TextBuiltinParam::ShadowOffsetX | TextBuiltinParam::ShadowOffsetY => assert_eq!(sanitized(5000.0), 5000.0),
                TextBuiltinParam::Rotation => assert!((sanitized(4.0) - (4.0 - std::f32::consts::TAU)).abs() < 1e-5),
                _ => assert_eq!((sanitized(-9999.0), sanitized(9999.0)), (lo as f32, hi as f32), "{p:?}"),
            }
        }
    }
}
