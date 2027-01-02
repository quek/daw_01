//! Clip / ClipContent とその content variant (midi/audio/video/image) + source/event/Note (字幕は [`super::text_content`])
//!
//! arch-refactor #9 (god-file budget) で model.rs から分割。pure code movement で
//! 挙動・serialize 形式は不変。sibling 型は `use super::*` 経由で参照する。

use std::path::Path;

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use super::*;

/// Clip の最小長 (拍) = 1/32 拍 = 128 分音符 1 つ。端 drag の trim / stretch はこの値まで縮められる。
///
/// グリッドの最も細かい選択肢 ("1/128") と同じ長さ。これより大きいと、グリッドを 1/128 に
/// しても 1 マスまで縮められない (以前は 1/16 拍 = 64 分音符で止まっていた)。
///
/// r.md #68: **drag preview と commit の共通下限**。widget 側 (`arrangement` の
/// resize preview) と handler 側 (`AppData::resize_clip`) が別々のリテラルを持って
/// いると、最小長付近でゴーストと確定結果がずれる (snap off = Alt drag のときだけ
/// 露呈する類のずれ)。両方ここを参照する。
pub const MIN_CLIP_LEN_BEATS: f64 = 1.0 / 32.0;

/// Note の最小長 (拍) = 1/32 拍 = 128 分音符 1 つ。ピアノロールの端 drag / 新規ノート作成は
/// この値まで縮められる。[`MIN_CLIP_LEN_BEATS`] と同じく、グリッドの最も細かい選択肢に合わせる。
///
/// r.md #68 同件: [`MIN_CLIP_LEN_BEATS`] と同じ理由で **preview と commit の共通下限**。
/// widget 側 (`piano_roll` の resize preview) が `0.05`、確定する側が `0.0625` と割れていたため、
/// snap off (Alt) で 1/16 未満まで縮めるとゴーストより長く確定していた。
/// `ResizeLeft` ではさらに悪く、start は見えたとおりに確定するのに長さだけ伸ばされる
/// ので、**固定していたはずの右端が動く**。
pub const MIN_NOTE_LEN_BEATS: f64 = 1.0 / 32.0;

/// 映像 / アニメーション画像 event の再生速度 ([`VideoEvent::speed`] / [`ImageEvent::speed`]) の
/// 有効範囲。 伸縮 ([`VideoEvent::apply_time_stretch`]) と再生側の読み出し
/// ([`event_speed_or_unity`]) が同じ範囲を見る。
pub const EVENT_SPEED_MIN: f64 = 1.0 / 1024.0;
pub const EVENT_SPEED_MAX: f64 = 1024.0;

/// serde の既定: 等速 (速度を持たない旧プロジェクトはこれで開く)。
fn unity_speed() -> f64 {
    1.0
}

/// `skip_serializing_if` 用: 等速ちょうどか (伸縮していない event は速度を書かない)。
fn is_unity_speed(v: &f64) -> bool {
    *v == 1.0
}

/// 保存値の速度を再生に使える値にする: 非有限 / 0 以下は等速、それ以外は有効範囲へ収める。
#[must_use]
pub fn event_speed_or_unity(speed: f64) -> f64 {
    if speed.is_finite() && speed > 0.0 {
        speed.clamp(EVENT_SPEED_MIN, EVENT_SPEED_MAX)
    } else {
        1.0
    }
}

/// テンポで伸びたクリップが次のクリップの頭で止まった記録 (規則は `tempo_rescale` の module doc)。**クリップの右端が `end` に
/// ある間だけ効く**ので、右端を動かす編集はこれを触らなくてよい。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct TempoStop {
    /// 止めた右端 (content-local 拍)。
    pub end: f64,
    /// その先に隠れている長さ (拍)。
    pub hidden: f64,
}

impl TempoStop {
    /// 外から来た記録 (ファイル / クリップボード) のうち、使えるもの。
    #[must_use]
    pub fn sanitized(self) -> Option<Self> {
        (self.end.is_finite() && self.hidden.is_finite() && self.hidden > 0.0).then_some(self)
    }
}

/// A clip is a free-time container of notes positioned along the song
/// timeline. `start_beat` and `length_beats` define where the clip lives;
/// the actual notes are stored in `Song.clip_contents` keyed by
/// `content_id` so multiple clips can share the same source (REAPER
/// pooled MIDI / linked clip model).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct Clip {
    /// Stable id within the owning track. `0` is "未採番" sentinel —
    /// reassigned by `Track::ensure_clip_ids` when loading. Persists across
    /// move and resize.
    #[serde(default)]
    pub id: u32,
    pub start_beat: f64,
    pub length_beats: f64,
    /// Reference into `Song.clip_contents`. `0` is the "未採番" sentinel —
    /// reassigned by `Song::ensure_clip_contents` when loading. Multiple
    /// clips with the same `content_id` share notes (linked clips).
    #[serde(default)]
    pub content_id: ContentId,
    /// v32 (`docs/plan_clip_content_window.md`): clip の左端が content の
    /// **どの拍に当たるか** (content-local 拍)。REAPER item の `SOFFS` /
    /// Ableton の clip start marker と同じ量。
    ///
    /// clip は共有 content への「窓」であり、見せる範囲は
    /// `[content_offset_beats, content_offset_beats + length_beats)`。左端 trim は
    /// content を書き換えず **この値を進める**ので、`content_id` を共有する linked
    /// clip の開始・終了は完全に独立する (r.md #44)。左端を外へ伸ばすと負になり得る
    /// (= 先頭に空白が付く、content 側は無傷)。
    ///
    /// content-local 拍 ↔ song-absolute 拍の換算は [`Clip::content_origin_beat`]
    /// / [`Clip::content_to_song_beat`] / [`Clip::song_to_content_beat`] だけを通すこと
    /// (`clip.start_beat + <content-local>` を直に書くと offset を落とす)。
    /// v31 以前は 0 に forward-migrate (= 従来の挙動と同一)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub content_offset_beats: f64,
    /// v60: 元の速さで読む event (Raw と切れ目の無い Slice) の、見えている頭の素材の位置 (event の昇順。規則は `raw_heads` の
    /// module doc)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_heads: Vec<RawHead>,
    /// v18 (`docs/plan_track_clip_color.md`): per-clip color override
    /// (RGB, opaque). `None` ⇒ inherit the owning track's effective color
    /// (the default; resetting to `None` is the Ableton-style "match track
    /// color"). `Some(rgb)` ⇒ explicit per-clip override. Read only by
    /// `daw_gui` (arrangement clip fill). v17 files forward-migrate to
    /// `None` (= inherit).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    /// 隣のクリップとの**クロスフェードを掛けた印** (`> 0` = 掛けた。 `xfade_lead_beats` は先頭側、
    /// `xfade_tail_beats` は末尾側)。 値は掛けたときに窓の外へ張り出した量 (拍) で、端を動かしたり隣を差し替えたり
    /// した後も残る。 実際に鳴らす量は、いま境界で向かい合っているランプから決める ([`super::Song::crossfade_overhang`])。
    ///
    /// クリップ同士は重ならない (`Track::clips` の不変条件) ので、境界で音を途切れさせない
    /// には**鳴らす範囲だけ**を境界の向こうへ伸ばす必要がある
    /// (`docs/plan_range_selection.md` §6.5)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub xfade_lead_beats: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub xfade_tail_beats: f64,
    /// v21 (`docs/plan_pakupaku.md`): 口パク自動生成 clip の印。`true` ⇒ この
    /// clip は vocal の notes+歌詞+`mouth_map` から導出された派生物で、再生成時に
    /// 口 track 上の `auto_lipsync == true` clip は全削除 → 再構築される
    /// (手編集は保持しない)。ユーザが手で置いた clip は `false` だが、新しい生成物を
    /// 置く範囲にあれば上書きされる (`docs/plan_pakupaku.md` §3 の 8)。
    /// v20 files forward-migrate to `false`。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub auto_lipsync: bool,
    /// この `auto_lipsync` clip を生成した **口パク配置ルールの世代**
    /// ([`crate::lipsync::PLACEMENT_GEN`])。`0` = 世代を持たない旧 file。
    ///
    /// r.md #39: 口パク event は project に永続化される派生データで、再生成は
    /// 入力 (notes / text / bpm / mouth_map …) の fingerprint が変わったときだけ走る。
    /// 配置ルール自体を変えると、入力が同じままなので **開いても再生成されず旧
    /// タイミングが残る** (talk が音声より ~100ms 遅れたまま)。合成 WAV 側が
    /// `voicevox_cache::CACHE_SCHEMA_VERSION` で世代を切っているのと対になる仕組みで、
    /// load 時に古い世代の clip を見つけたら一度だけ再生成する。
    /// `auto_lipsync == false` の手置き clip では常に 0 (意味を持たない)。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub lipsync_gen: u32,
    /// clip 全体のミュート (= MIDI / audio / video / image / 字幕 / 歌唱
    /// すべての content type 共通の clip-level mute の SSoT)。`true` で再生・書き出しから
    /// この clip を除外し、GUI は dim + 斜線ハッチで「ミュート中」を表示する。`q`
    /// ショートカット (選択 clip / カーソル直下 clip を toggle) と各 content inspector の
    /// "Mute" トグルがここを唯一の source として読み書きする。`Track.muted` とは独立で、
    /// 再生時は `track.muted || clip.muted` で合成される。v26 以前の per-event mute は
    /// `project::migrate_per_event_mute_to_clip_mute` で本フラグへ畳み込まれる。v26 以前は
    /// `false` に forward-migrate。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// この clip の VOICEVOX 歌唱声 = `/frame_synthesis` の speaker
    /// (= `/singers` の歌唱 style id)。clip 単位で独立・焼き込み (前の clip の
    /// 声を後で変えても後続に波及しない)。`0` = 未採番 (= 合成時に
    /// `voicevox::DEFAULT_SINGER_ID` へフォールバック)。vocal track 上の MIDI
    /// clip でのみ意味を持つ (他 content type では未使用)。旧プロジェクトは
    /// `project::load` の migration で旧トラック声を焼き込む。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub speaker_id: u32,
    /// 表示用キャラ名 (例: "中国うさぎ")。`/singers` 未取得でも
    /// inspector が現在の声を出せるよう焼き込む。空なら一覧取得後に
    /// `speaker_id` から逆引きして埋める。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub singer_name: String,
    /// 表示用スタイル名 (例: "ノーマル" / "へろへろ")。同上。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub style_name: String,
    /// (talk) VOICEVOX 読み上げの全体スケール (話速/音高/抑揚/音量)。
    /// `ClipContent::Text` clip が VOICEVOX デバイス付きトラックに居るときだけ意味を
    /// 持つ (`docs/plan_voicevox_talk.md`)。`None` = 全既定。声 (talk style) は
    /// `Clip::speaker_id` を流用する。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub talk: Option<TalkParams>,
    /// v48 (r.md #159): この clip の素材が **置かれた時点のコード** の記録 (コードトラックへの追従の基準、箱の系統と組)。
    /// コードの箱を書き換えたときだけ書く ([`ClipChordBasis`] の doc)。content ではなく clip に持つ — linked clip
    /// は同じノートを別の位置 (別の箱の下) で鳴らすので、記録はクリップごとに違う。
    #[serde(default, skip_serializing_if = "ClipChordBasis::is_empty")]
    pub chord_basis: ClipChordBasis,
    /// v55: **字幕** の窓の両端の fade ([`Self::window_fade`])。字幕の中身 ([`TextContent`]) は時間軸を持たないので、
    /// fade はクリップの窓に付く。時間軸を持つ content (audio / video / image) の fade は content の event が持ち、
    /// ここは見ない — 種類を問わず読み書きする口は [`Self::fades`] / [`Song::set_clip_fade`]。
    #[serde(default, skip_serializing_if = "ClipFade::is_default")]
    pub fade: ClipFade,
    /// v55 (r.md #132 残件、2026-09-15 ユーザー決定): **分割でできた続きの片** (種類を問わず同じ規則で立てる)。
    /// 読むのは字幕の読み上げ ([`Self::reading`]) だけ — 1 つの文は最初の片だけが 1 回読み、続きの片はその間も
    /// 字幕を切れ目なく出し続ける (ノートの後ろの片を長音「ー」にするのと同じ考え方)。片を単独で動かしても、
    /// 最初の片を消しても、続きの片は読み上げを始めない。結合 (`J`) で前の片とつなぐと元の 1 つに戻る。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub continuation: bool,
    /// v58: テンポを上げて伸びた Raw の音声クリップが、次のクリップの頭で止まったときの記録 ([`TempoStop`])。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tempo_stop: Option<TempoStop>,
}

impl Clip {
    /// content-local 拍 0 が置かれる song-absolute 拍
    /// (= `start_beat - content_offset_beats`)。
    ///
    /// **content ↔ song の換算はここを唯一の口にすること。**
    /// `clip.start_beat + <content-local 拍>` を直に書くと、左端 trim した clip で
    /// `content_offset_beats` を落として位置がずれる (r.md #44)。
    #[must_use]
    #[inline]
    pub fn content_origin_beat(&self) -> f64 {
        self.start_beat - self.content_offset_beats
    }

    /// content-local 拍 (note / event の `start_beat` 等) → song-absolute 拍。
    #[must_use]
    #[inline]
    pub fn content_to_song_beat(&self, content_beat: f64) -> f64 {
        self.content_origin_beat() + content_beat
    }

    /// song-absolute 拍 → content-local 拍 (clip 内容の座標系)。
    #[must_use]
    #[inline]
    pub fn song_to_content_beat(&self, song_beat: f64) -> f64 {
        // クリップの頭が窓の頭 (`content_offset_beats`) にちょうど写る形で足す ([`super::ClipWindow::trim_to`] と同じ式)。
        self.content_offset_beats + (song_beat - self.start_beat)
    }

    /// この clip が見せる content の窓 `[offset, offset + length)` (content-local 拍)。
    /// 再生・描画はこの窓の外の note / event を出さない。
    #[must_use]
    #[inline]
    pub fn content_window(&self) -> (f64, f64) {
        (
            self.content_offset_beats,
            self.content_offset_beats + self.length_beats,
        )
    }

    /// テンポで止まって隠れている長さ (拍、止まっていなければ 0)。
    #[must_use]
    pub fn tempo_hidden_beats(&self) -> f64 {
        let end = self.content_window().1;
        self.tempo_stop.filter(|stop| same_beat(stop.end, end)).map_or(0.0, |stop| stop.hidden)
    }

    /// 中身の編集で event の頭を左へ動かせる限界 (content-local 拍)。 content の頭 (0)、窓の左端を外へ伸ばしたクリップでは
    /// その左端。
    #[must_use]
    pub fn leftmost_beat(&self) -> f64 {
        self.content_offset_beats.min(0.0)
    }

    /// この clip の song-absolute な占有範囲 `[start, start + length)`。
    #[must_use]
    #[inline]
    pub fn song_window(&self) -> (f64, f64) {
        (self.start_beat, self.start_beat + self.length_beats)
    }

    /// content-local 拍 `beat` に始まる note を **この clip が鳴らすか** =
    /// 始まりが窓 `[offset, offset + length)` に入るか。
    ///
    /// **発音の窓の門の SSoT** ([`Self::sounding_note_len`] / [`Self::windowed_note_len`] もここを通る)。
    /// 1 か所でも窓を見ないと、分割の片 (同じ content を別の窓で見る) を動かしたときに、窓の外に
    /// 隠れている前後の片まで鳴らす。
    #[must_use]
    #[inline]
    pub fn window_has_onset(&self, beat: f64) -> bool {
        let (lo, hi) = self.content_window();
        super::beat_in_span(beat, lo, hi)
    }

    /// note がこの clip の窓に **見えている長さ** (拍)。 始まりが窓の外なら `None`、窓の末尾を越える note は末尾で切る
    /// (sequencer が note-off を clip の末尾で出すのと同じ姿)。 ミュートは見ない。
    #[must_use]
    pub fn windowed_note_len(&self, note: &Note) -> Option<f64> {
        self.window_has_onset(note.start_beat)
            .then(|| note.duration_beats.min(self.content_window().1 - note.start_beat).max(0.0))
    }

    /// note がこの clip で **実際に鳴る長さ** (拍)。 鳴らないもの — 窓の外に始まる note、ミュートしたクリップ / note —
    /// は `None`。
    ///
    /// **「このクリップが鳴らす note」の SSoT**。 sequencer・VOICEVOX へ渡す歌唱の一覧・口パク・コードの検出が同じ門を
    /// 通る (合成した歌は再生位置から通しで読まれるので、ミュートした note が一覧に載っていると、sequencer が note-on を
    /// 止めても歌う)。
    #[must_use]
    pub fn sounding_note_len(&self, note: &Note) -> Option<f64> {
        if self.muted || note.muted {
            return None;
        }
        self.windowed_note_len(note).filter(|&len| len > 0.0)
    }
}

/// Shared content referenced by one or more `Clip`s via
/// `Clip.content_id`. Stored on `Song.clip_contents`.
///
/// ファイルでは明示の `type` タグで種類を見分ける (v30、arch-refactor §10)。タグの無い v29 までのファイルには、読み込みの
/// 前処理 (`crate::project::migrate_legacy_song`) がタグを付ける。bincode (IPC) はタグを見ず variant の番号を使う。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
#[serde(tag = "type")]
pub enum ClipContent {
    Midi(MidiContent),
    Audio(AudioContent),
    Automation(AutomationContent),
    /// v12 (`docs/plan_video.md` §2.2): video clip payload.
    Video(VideoContent),
    /// v13 (`docs/plan_image_overlay.md` §2.2): image overlay (PiP)
    /// clip payload.
    Image(ImageContent),
    /// 字幕 1 つ (title / 字幕 / credits、`docs/plan_text_overlay.md`)。他の種類と違って event の列を持たない
    /// ([`super::text_content`] の module doc)。
    Text(TextContent),
}

/// fade を掛ける端: 区間の左端 (fade-in) / 右端 (fade-out)。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FadeEdge {
    In,
    Out,
}

impl FadeEdge {
    /// 区間 `(頭, 末尾)` の、この端の拍。
    #[must_use]
    pub fn of(self, span: (f64, f64)) -> f64 {
        match self {
            Self::In => span.0,
            Self::Out => span.1,
        }
    }
}

/// r.md #38: 1 event 分の fade 情報を content 種別に依らず表す値型。
///
/// audio / video / image の event が共通で持つ「clip 内のどこに、 どれだけの
/// 長さで居て、 その両端にどんな fade が掛かっているか」。 字幕は event を持たないので、クリップの窓全体が
/// 1 つの区間になる ([`Clip::window_fade`])。 アレンジ画面の fade 描画・
/// hit-test・drag と、 fade の編集 setter がこの型 1 つを見る。
///
/// **event の fade は clip 長ではなく `len_beats` (= event 長) に対して掛かる**。 音側
/// (`daw_audio::audio_clip_renderer`) / 映像 (`video_playback`) / 画像
/// (`image_compose`) が全部 event 長基準で適用しているので、
/// 描画も clamp もここに揃える (r.md #38 以前は描画と clamp だけが clip 長基準で、
/// clip より短い event では絵・音・編集可能範囲が三者三様にずれていた)。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EventFade {
    /// clip 先頭からの event 開始位置 (拍)。
    pub start_in_clip_beats: f64,
    /// event の長さ (拍)。 fade 長の上限でもある。
    pub len_beats: f64,
    pub fade_in_beats: f64,
    pub fade_out_beats: f64,
    pub fade_in_curve: FadeCurve,
    pub fade_out_curve: FadeCurve,
    /// fade-in のランプが event の左端より何拍**前**から始まっているか (`0` = 端から始まる通常の
    /// fade)。 分割の切り口がランプの途中に来たとき、後ろの片がランプの続きを持つ
    /// (`event_window::event_piece`)。
    pub fade_in_lead_beats: f64,
    /// fade-out のランプが event の右端より何拍**後**で終わるか (`fade_in_lead_beats` の対)。
    pub fade_out_trail_beats: f64,
}

impl EventFade {
    /// 区間 `(頭, 末尾)` (content-local 拍)。
    #[must_use]
    pub fn span(&self) -> (f64, f64) {
        (self.start_in_clip_beats, self.start_in_clip_beats + self.len_beats)
    }

    /// event-local 拍 `local` (= event の左端から) の fade ゲイン (`0..=1`)。 event より前と、fade-out の
    /// ランプが終わった後は `0`。
    ///
    /// **拍領域の fade envelope の SSoT** — 映像 (`video_playback`) / 画像 (`image_compose`) /
    /// 字幕 (`text_compose`) / アレンジ画面の描画が通る。 音 (`audio_clip_renderer`) は同じ
    /// ランプを sample 領域で評価する。 ランプは event の端より外 (`*_lead_beats` /
    /// `*_trail_beats`) から始まり / 終わりうる。
    #[must_use]
    pub fn gain_at(&self, local: f64) -> f32 {
        if local < 0.0 {
            return 0.0;
        }
        let mut gain = 1.0_f32;
        let into_in = local + self.fade_in_lead_beats;
        if self.fade_in_beats > 0.0 && into_in < self.fade_in_beats {
            #[allow(clippy::cast_possible_truncation)]
            let progress = (into_in / self.fade_in_beats) as f32;
            gain *= crate::audio_render::fade_curve_at(progress, self.fade_in_curve);
        }
        let remaining = self.len_beats + self.fade_out_trail_beats - local;
        if self.fade_out_beats > 0.0 && remaining < self.fade_out_beats {
            #[allow(clippy::cast_possible_truncation)]
            let progress = (remaining / self.fade_out_beats) as f32;
            gain *= crate::audio_render::fade_curve_at(progress, self.fade_out_curve);
        }
        gain.clamp(0.0, 1.0)
    }

    /// 端 `edge` の fade を **その端から** `beats` 拍で掛け直す: 長さは区間の長さまで、分割の片が持っていたランプの
    /// 張り出しは捨てる。 ユーザーの fade 編集 (Inspector / アレンジの fade の角とそのゴースト / Auto-Fade) は全部
    /// ここを通る。
    #[must_use]
    pub fn with_beats(self, edge: FadeEdge, beats: f64) -> Self {
        let beats = beats.clamp(0.0, self.len_beats.max(0.0));
        match edge {
            FadeEdge::In => Self { fade_in_beats: beats, fade_in_lead_beats: 0.0, ..self },
            FadeEdge::Out => Self { fade_out_beats: beats, fade_out_trail_beats: 0.0, ..self },
        }
    }

    /// 拍の軸を `factor` 倍した fade (位置・長さ・ランプ)。
    #[must_use]
    pub fn scaled(self, factor: f64) -> Self {
        Self {
            start_in_clip_beats: self.start_in_clip_beats * factor,
            len_beats: self.len_beats * factor,
            fade_in_beats: self.fade_in_beats * factor,
            fade_out_beats: self.fade_out_beats * factor,
            fade_in_lead_beats: self.fade_in_lead_beats * factor,
            fade_out_trail_beats: self.fade_out_trail_beats * factor,
            ..self
        }
    }

    /// 端 `edge` のカーブを替える (長さと張り出しはそのまま)。
    #[must_use]
    pub fn with_curve(self, edge: FadeEdge, curve: FadeCurve) -> Self {
        match edge {
            FadeEdge::In => Self { fade_in_curve: curve, ..self },
            FadeEdge::Out => Self { fade_out_curve: curve, ..self },
        }
    }

    /// 頭 (位置と fade-in) は自分、尻 (終わりの拍と fade-out) は `tail` の区間 = 隣り合う 2 つをつないだ 1 つ。
    #[must_use]
    pub fn with_tail(self, tail: &Self) -> Self {
        Self { len_beats: tail.span().1 - self.start_in_clip_beats, ..self }.with_edge(FadeEdge::Out, tail)
    }

    /// 端 `edge` のランプ (長さ・カーブ・張り出し) を `from` のものにする。
    #[must_use]
    pub fn with_edge(self, edge: FadeEdge, from: &Self) -> Self {
        match edge {
            FadeEdge::In => Self {
                fade_in_beats: from.fade_in_beats,
                fade_in_curve: from.fade_in_curve,
                fade_in_lead_beats: from.fade_in_lead_beats,
                ..self
            },
            FadeEdge::Out => Self {
                fade_out_beats: from.fade_out_beats,
                fade_out_curve: from.fade_out_curve,
                fade_out_trail_beats: from.fade_out_trail_beats,
                ..self
            },
        }
    }

    /// 端 `edge` のカーブ。
    #[must_use]
    pub fn curve(&self, edge: FadeEdge) -> FadeCurve {
        match edge {
            FadeEdge::In => self.fade_in_curve,
            FadeEdge::Out => self.fade_out_curve,
        }
    }

    /// 端 `edge` のランプの (長さ, 区間の外へ張り出している分)。
    #[must_use]
    pub fn ramp(&self, edge: FadeEdge) -> (f64, f64) {
        match edge {
            FadeEdge::In => (self.fade_in_beats, self.fade_in_lead_beats),
            FadeEdge::Out => (self.fade_out_beats, self.fade_out_trail_beats),
        }
    }

    /// 端 `edge` のランプのうち区間の中に見えている長さ (拍) = 掴む正方形の位置。
    #[must_use]
    pub fn visible_beats(&self, edge: FadeEdge) -> f64 {
        let (beats, outside) = self.ramp(edge);
        (beats - outside).clamp(0.0, self.len_beats.max(0.0))
    }

    /// 端 `edge` から区間の内側へ `inward` 拍の位置でのランプの進度 (0 = 無音側の端、1 = フル)。 fade が無ければ 0。
    /// 分割の片の端はランプの途中にありうる (張り出し) ので、端でも 0 とは限らない。
    #[must_use]
    pub fn progress(&self, edge: FadeEdge, inward: f64) -> f32 {
        let (beats, outside) = self.ramp(edge);
        if beats <= 0.0 {
            return 0.0;
        }
        #[allow(clippy::cast_possible_truncation)]
        let progress = ((outside + inward) / beats).clamp(0.0, 1.0) as f32;
        progress
    }
}

impl Default for ClipContent {
    fn default() -> Self {
        ClipContent::Midi(MidiContent::default())
    }
}

impl ClipContent {
    /// v29: 要素 (note / audio・video event / automation point) の安定 id を採番する。未採番 (0) と **重複 id** を振り直し、
    /// ほかの id は変えない — 重複を残すと、id で引く編集がどちらの要素を指すか決まらない (device id と同じ規則)。
    /// Image の event は選択集合も錨も持たないため対象外 (字幕は要素の列そのものを持たない)。
    pub fn ensure_element_ids(&mut self) {
        let (ids, next): (Vec<&mut u32>, &mut u32) = match self {
            ClipContent::Midi(m) => (m.notes.iter_mut().map(|n| &mut n.id).collect(), &mut m.next_note_id),
            ClipContent::Audio(a) => (a.events.iter_mut().map(|e| &mut e.id).collect(), &mut a.next_event_id),
            ClipContent::Automation(a) => (a.points.iter_mut().map(|p| &mut p.id).collect(), &mut a.next_point_id),
            ClipContent::Video(v) => (v.events.iter_mut().map(|e| &mut e.id).collect(), &mut v.next_event_id),
            ClipContent::Image(_) | ClipContent::Text(_) => return,
        };
        // 振る前に「既存の最大 id + 1」まで進める (counter が遅れているファイルで、振った id が実在の要素と重ならない)。
        let max = ids.iter().map(|id| **id).max().unwrap_or(0);
        *next = (*next).max(max.saturating_add(1));
        let mut seen = std::collections::HashSet::with_capacity(ids.len());
        for id in ids {
            if *id == 0 || !seen.insert(*id) {
                *id = super::ids::take_next_id(next);
            }
        }
    }

    /// Borrow the notes slice if this is a `Midi` variant. `Audio` /
    /// `Automation` / `Video` variants return `None`. Used by
    /// `Song::clip_notes` and other helpers that previously read
    /// `clip.notes` directly.
    pub fn notes(&self) -> Option<&[Note]> {
        match self {
            ClipContent::Midi(m) => Some(m.notes.as_slice()),
            ClipContent::Audio(_)
            | ClipContent::Automation(_)
            | ClipContent::Video(_)
            | ClipContent::Image(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// `Midi` の中身 (歌詞の本文を含む)。他は `None`。
    pub fn midi_mut(&mut self) -> Option<&mut MidiContent> {
        match self {
            ClipContent::Midi(m) => Some(m),
            _ => None,
        }
    }

    /// Mutably borrow the notes vec for a `Midi` variant. Other
    /// variants return `None`.
    pub fn notes_mut(&mut self) -> Option<&mut Vec<Note>> {
        match self {
            ClipContent::Midi(m) => Some(&mut m.notes),
            ClipContent::Audio(_)
            | ClipContent::Automation(_)
            | ClipContent::Video(_)
            | ClipContent::Image(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// Borrow the audio events slice if this is an `Audio` variant.
    pub fn audio_events(&self) -> Option<&[AudioEvent]> {
        match self {
            ClipContent::Audio(a) => Some(a.events.as_slice()),
            ClipContent::Midi(_)
            | ClipContent::Automation(_)
            | ClipContent::Video(_)
            | ClipContent::Image(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// Mutably borrow the events vec for an `Audio` variant.
    pub fn audio_events_mut(&mut self) -> Option<&mut Vec<AudioEvent>> {
        match self {
            ClipContent::Audio(a) => Some(&mut a.events),
            ClipContent::Midi(_)
            | ClipContent::Automation(_)
            | ClipContent::Video(_)
            | ClipContent::Image(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// Borrow the automation point slice if this is an `Automation`
    /// variant. Other variants return `None`.
    pub fn automation_points(&self) -> Option<&[AutomationPoint]> {
        match self {
            ClipContent::Automation(a) => Some(a.points.as_slice()),
            ClipContent::Midi(_)
            | ClipContent::Audio(_)
            | ClipContent::Video(_)
            | ClipContent::Image(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// Borrow the video events slice if this is a `Video` variant. v12
    /// (`docs/plan_video.md` §2.2).
    pub fn video_events(&self) -> Option<&[VideoEvent]> {
        match self {
            ClipContent::Video(v) => Some(v.events.as_slice()),
            ClipContent::Midi(_)
            | ClipContent::Audio(_)
            | ClipContent::Automation(_)
            | ClipContent::Image(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// Borrow the image events slice if this is an `Image` variant. v13
    /// (`docs/plan_image_overlay.md` §2.2).
    pub fn image_events(&self) -> Option<&[ImageEvent]> {
        match self {
            ClipContent::Image(i) => Some(i.events.as_slice()),
            ClipContent::Midi(_)
            | ClipContent::Audio(_)
            | ClipContent::Automation(_)
            | ClipContent::Video(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// Mutably borrow the events vec for an `Image` variant. v13.
    pub fn image_events_mut(&mut self) -> Option<&mut Vec<ImageEvent>> {
        match self {
            ClipContent::Image(i) => Some(&mut i.events),
            ClipContent::Midi(_)
            | ClipContent::Audio(_)
            | ClipContent::Automation(_)
            | ClipContent::Video(_)
            | ClipContent::Text(_) => None,
        }
    }

    /// 字幕 1 つの中身 (`Text` 以外は `None`)。
    pub fn text(&self) -> Option<&TextContent> {
        match self {
            ClipContent::Text(t) => Some(t),
            _ => None,
        }
    }

    /// [`Self::text`] の可変版。
    pub fn text_mut(&mut self) -> Option<&mut TextContent> {
        match self {
            ClipContent::Text(t) => Some(t),
            _ => None,
        }
    }
}

/// MIDI clip content — a bag of notes positioned in clip-local beats.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct MidiContent {
    /// Notes are in arbitrary order — readers that care about time
    /// order must sort by `Note::start_beat`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<Note>,
    /// v29: `Note::id` の per-content allocator。`0` は sentinel、`1` から。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub next_note_id: u32,
    /// `docs/plan_daw_screen_mv.md` P5: 歌詞の本文 (漢字かな交じり、表示の正本)。書式は
    /// [`crate::lyric_text`] (1 行 = 1 フレーズ、ルビ `明日(あした)`、メリスマ `ー`)。どのノートがどの字を
    /// 歌うかは、ここから都度求める ([`crate::lyric_text::Alignment::sung`])。空 = 本文なし。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub lyric_text: String,
    /// 本文の漢字の読み (ルビの無い漢字の並び → ひらがな)。VOICEVOX の `/audio_query` から取った値を
    /// 保存しておく (engine が無くても漢字とノートの対応を引けるように。ルビが優先)。
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub lyric_readings: std::collections::BTreeMap<String, String>,
}

impl MidiContent {
    /// 新規 note 用の安定 id を採番する。
    pub fn alloc_note_id(&mut self) -> u32 {
        super::ids::take_next_id(&mut self.next_note_id)
    }
}

/// Audio clip content — an ordered list of audio events that play
/// within the clip. Bitwig "Clip ⊃ Audio Events" hierarchy
/// ([docs/plan_audio_clip.md](../../docs/plan_audio_clip.md)). Events
/// can overlap (mixed) or sit side by side; clip-internal layout is
/// defined by each event's `event_start_in_clip_beats` /
/// `event_length_beats`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AudioContent {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<AudioEvent>,
    /// v29: `AudioEvent::id` の per-content allocator。`0` は sentinel。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub next_event_id: u32,
}

impl AudioContent {
    /// 新規 audio event 用の安定 id を採番する。
    pub fn alloc_event_id(&mut self) -> u32 {
        super::ids::take_next_id(&mut self.next_event_id)
    }
}

/// Stable id for an entry in `Song.audio_sources`. `0` is the "未採番"
/// sentinel — `Song::ensure_source_ids` reassigns it on load.
pub type AudioSourceId = u32;

/// Reference to an imported audio file (WAV / FLAC / generated). Path
/// resolution is governed by `AudioSourcePath`. Sample buffers are NOT
/// stored on the model — each process (GUI / audio engine) decodes the
/// file independently from the path.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AudioSource {
    pub path: AudioSourcePath,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    /// BPM detected from WAV cue chunks / ACID metadata. Used by
    /// `StretchMode::Repitch` / `Stretch` to translate to project BPM.
    /// `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub original_bpm: Option<f32>,
    /// MIDI key the loop was recorded at — relevant for sample-based
    /// instruments. `None` when unknown.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub root_key: Option<u8>,
}

/// Path resolution strategy for an `AudioSource`. Normal imports
/// produce `ProjectRelative` after copying the file into
/// `<project_dir>/samples/<basename>_<hash8>.<ext>`. `Absolute` is
/// reserved for the unsaved-project import-cache fallback (and a
/// future "link to external sample" mode). `Generated` is used by
/// VOICEVOX and other in-memory synthesised audio with no file on
/// disk; the `id` is the `ContentId` the renderer keys the generated
/// buffer by. (It used to be carried over IPC as
/// `MainToChild::SetGeneratedAudio`; both that enum and that wire
/// route are gone — see `daw_audio/src/audio_clip_renderer.rs`.)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub enum AudioSourcePath {
    ProjectRelative(PathBuf),
    Absolute(PathBuf),
    Generated { id: u64 },
}

impl AudioSourcePath {
    /// ディスク上の絶対パス。`ProjectRelative` は `project_dir` (保存済みプロジェクトのフォルダ) が要る。ファイルを
    /// 持たない `Generated` と、フォルダの無い `ProjectRelative` は `None`。
    #[must_use]
    pub fn resolve(&self, project_dir: Option<&Path>) -> Option<PathBuf> {
        match self {
            Self::Absolute(abs) => Some(abs.clone()),
            Self::ProjectRelative(rel) => project_dir.map(|dir| dir.join(rel)),
            Self::Generated { .. } => None,
        }
    }
}

/// Stable id for an entry in `Song.video_sources`. `0` is the "未採番"
/// sentinel — `Song::ensure_source_ids` reassigns it on load.
/// v12 (`docs/plan_video.md` §2.3).
pub type VideoSourceId = u32;

/// Reference to an imported video file (mp4 / mov / mkv / webm). Path
/// resolution mirrors `AudioSource` — normal imports copy the file into
/// `<project_dir>/samples/<basename>_<hash8>.<ext>` and store
/// `ProjectRelative`. The decoded frames are NOT stored on the model:
/// each frame is decoded on demand by `daw_gui`'s video worker thread
/// from the path (= same SSoT pattern as `AudioSource`). The audio
/// stream is extracted to a sibling `.wav` at import time and exposed
/// via `audio_source_id` for the auto-generated pair audio track. v12
/// (`docs/plan_video.md` §2.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct VideoSource {
    pub path: VideoSourcePath,
    /// Native pixel width / height as reported by the decoder. Project
    /// preview scales these to `Song.video_resolution`.
    pub width: u32,
    pub height: u32,
    /// Frames per second as reported by the decoder (= source FPS, not
    /// project FPS)。 **メタデータ専用** (import 時に記録、 情報表示・診断用)。
    /// フレーム選択は frame index でなく source の microsecond timestamp
    /// (`VideoEvent.source_*_micros` → MF / libav の **time-based seek**) で行い、
    /// decoder が PTS で正しいフレームを返すため、 VFR ソースでもフレームタイミングは
    /// 正しい (= この nominal FPS には依存しない)。 出力 export の刻みは別途
    /// `Song.video_framerate` (constant output FPS) を使う。
    /// (r.md #8 A7: コードを辿ると frame timing は時間ベースで VFR-correct。 旧
    /// 「MVP assumes CFR」 コメントは誤解だったので訂正。)
    pub framerate: f32,
    /// Total duration in microseconds (= libav `AV_TIME_BASE` units).
    pub duration_micros: u64,
    /// FFmpeg codec name (`"h264"` / `"hevc"` / `"vp9"` / `"av1"` etc.).
    /// Free-form string; consumers use it only for display and
    /// diagnostics.
    pub codec: String,
    /// AudioSource holding the audio stream extracted from the video at
    /// import time. `None` when the source video had no audio stream or
    /// extraction was skipped. The audio is NOT played back through this
    /// link — `daw_audio` plays from `AudioEvent.source_id` in the
    /// auto-generated pair audio track. This back-reference exists for
    /// diagnostics and future "re-extract audio" operations.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_source_id: Option<AudioSourceId>,
}

/// Path resolution strategy for a `VideoSource`. Mirrors
/// `AudioSourcePath` minus the `Generated` variant — video frames are
/// always backed by an on-disk file. v12 (`docs/plan_video.md` §2.3).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub enum VideoSourcePath {
    ProjectRelative(PathBuf),
    Absolute(PathBuf),
}

impl VideoSourcePath {
    /// ディスク上の絶対パス ([`AudioSourcePath::resolve`] と同じ規則)。
    #[must_use]
    pub fn resolve(&self, project_dir: Option<&Path>) -> Option<PathBuf> {
        match self {
            Self::Absolute(abs) => Some(abs.clone()),
            Self::ProjectRelative(rel) => project_dir.map(|dir| dir.join(rel)),
        }
    }
}

/// One playable audio event inside an `AudioContent`. Maps a slice of
/// an `AudioSource` (`source_*_frames`) to a position in the clip
/// (`event_start_in_clip_beats` + `event_length_beats`) and applies
/// per-event playback parameters (gain / pan / pitch / fade / stretch).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AudioEvent {
    /// v29: content 内で安定な event id (`AudioContent.next_event_id` 採番、
    /// `0` = 未採番 sentinel)。選択・undo 後の選択復元は positional index
    /// でなくこの id でアドレスする。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub id: u32,
    pub source_id: AudioSourceId,
    pub event_start_in_clip_beats: f64,
    pub event_length_beats: f64,
    pub source_start_frames: u64,
    pub source_end_frames: u64,
    /// v42 (r.md #132 残件): **take の窓**。 event の時間写像 (source の読み出し位置 / 伸縮率 /
    /// slice の trigger / warp marker / テンポ追従の起点) は「take」 = 分割する前の 1 つの event の
    /// 上で決まり、event はその一部を見せる窓。 `take_head_beats` は見えている先頭が take の頭から
    /// 何拍後か、`take_tail_beats` は見えている末尾から take の終わりまで何拍か。 負なら、素材が見えている所より
    /// 後に始まる / 先に終わる (そこは無音。 元の速さで読む音を、伸縮する mode に替えたときにできる)。
    ///
    /// take の長さ ([`AudioEvent::take_length_beats`] = head + length + tail) に `source_*_frames`
    /// の窓が写り、`onsets` / `beat_markers` も take の座標で持つ。 **分割は窓を割るだけ**で
    /// 写像に触らないので、片を並べた再生・描画は分割前と一致する (クリップの
    /// `content_offset_beats` と同じ窓モデルを event の中に持ち込んだもの)。 分割していない
    /// event は両方 0 (= 旧版の「event = take」そのもの、v41 以前はこれで読める)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub take_head_beats: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub take_tail_beats: f64,
    /// v42 (r.md #132 残件): **take の安定 id** (content 内)。 `0` = この event 自身が take
    /// (= [`Self::id`])、それ以外は分割の片が継いだ元の event の take。 読み出しは
    /// [`AudioEvent::take_key`] 1 本。 ARA の audio modification (= Melodyne の編集の単位) は
    /// content と take で 1 つ ([`crate::ara_ids`]) なので、片同士は同じ編集を共有し、分割しても
    /// 編集が続く。 片の中身の比較 (Glue でつなげるか) にも入る。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub take_id: u32,
    /// v43: この event の take を **写して作った元の take** (近い順、`TAKE_ORIGIN_DEPTH` まで)。 ARA の audio
    /// modification (content と take と素材ごと) を document に新しく作るとき、その編集を写して始める元の候補
    /// (`crate::ara_ids`)。 複製 (独立コピー / 貼り付け / 複製) が付け ([`AudioEvent::record_copied_from`])、分割の片は
    /// 継ぐ。 別のプロジェクトから来た take は元のプロジェクトの [`TakeOrigin::project_id`] で指す。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub take_origins: Vec<TakeOrigin>,

    /// 音量 (dB)。有効範囲は [`EVENT_GAIN_DB`]。
    pub gain_db: f32,
    pub pan: f32,
    /// 移調量 (半音)。有効範囲は [`PITCH_SEMITONES_LIMIT`]。
    pub pitch_semitones: f32,
    /// **スペクトル包絡 (フォルマント) の移調量 (半音)** — 「声質」を音程と
    /// 独立に動かすつまみ。有効範囲は [`FORMANT_SEMITONES_LIMIT`]。r.md #40。
    ///
    /// mode ごとの意味 (`0` の意味が mode で違うのが肝):
    ///
    /// | mode | `0` の意味 | `F` の意味 |
    /// |---|---|---|
    /// | [`StretchMode::Stretch`] | **原音のフォルマントを保持** (= 移調しても声質が変わらない) | 原音の包絡を `F` 半音動かす |
    /// | `Raw` / `Repitch` / `Slice` | 完全バイパス (= テープ挙動そのまま、出力は 1 サンプルも変わらない) | テープ結果の包絡を `F` 半音動かす |
    ///
    /// Stretch だけ「0 = 保持」なのは、スペクトル方式の定義が音程と包絡の分離
    /// だから (Ableton Complex Pro の Formants=100%、Bitwig Elastique Pro、
    /// Cubase VariAudio、Melodyne と同じ流儀)。テープ系で「0 = 未処理」なのは、
    /// Repitch の存在意義がテープ挙動そのものだから (Ableton Re-Pitch に
    /// フォルマント制御が無いのと同じ理由)。
    ///
    /// **時間軸には一切効かない** ので、波形描画
    /// (`common::audio_render::audible_source_span`) には現れない。
    pub formant_semitones: f32,

    pub stretch_mode: StretchMode,

    pub fade_in_beats: f64,
    pub fade_out_beats: f64,
    pub fade_in_curve: FadeCurve,
    pub fade_out_curve: FadeCurve,
    /// v42: fade ランプの張り出し ([`EventFade::fade_in_lead_beats`] / `fade_out_trail_beats`)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fade_in_lead_beats: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fade_out_trail_beats: f64,

    pub reversed: bool,
    pub muted: bool,
    /// この音はトラックの **主役の楽器の出力を焼いたもの** — チェーンの頭ではなく、音声入力も持つ楽器
    /// ([`super::after_instrument_index`]) の直後から流す (頭から流すと楽器の音声入力に入り、元の音にならない)。
    /// 焼き込み ([`super::BakeRoute`]) だけが立てる。そういう楽器の居ないトラックでは頭から流れる。
    /// device id ではなく印なのは、content がトラックの複製・貼り付け先と共有されるため (id は元のトラックの
    /// device を指すので、写した先の楽器に入ってしまう)。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub after_instrument: bool,

    /// Auto-detected transient frame positions (`source_start_frames` 起点、
    /// `StretchMode::Slice` の slice trigger 位置)。 Slice 切替時に daw_gui が
    /// `common::onset::detect_onsets` で検出して埋める (r.md #8 B1)。 空 = 未検出で
    /// source 全体が 1 slice (= Raw 等価)。 trigger の拍は **take** の頭から数える
    /// (`take_head_beats`)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub onsets: Vec<u64>,
    /// 伸び縮みさせて読む mode (Stretch / Repitch / onset のある Slice) の warp marker。 `locked_beat` は **take** の頭から数えた拍
    /// (`take_head_beats`、分割していない event では event-local と同じ)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beat_markers: Vec<BeatMarker>,
}

impl Default for AudioEvent {
    fn default() -> Self {
        Self {
            id: 0,
            source_id: 0,
            event_start_in_clip_beats: 0.0,
            event_length_beats: 0.0,
            source_start_frames: 0,
            source_end_frames: 0,
            take_head_beats: 0.0,
            take_tail_beats: 0.0,
            take_id: 0,
            take_origins: Vec::new(),
            gain_db: 0.0,
            pan: 0.0,
            pitch_semitones: 0.0,
            formant_semitones: 0.0,
            // 新規 audio clip は既定で tempo 追従 (= MIDI clip と同じく
            // project bpm 変更に拍を固定して伸縮、 ピッチ保持の granular)。
            // ワンショット等で追従させたくない場合は inspector の
            // stretch-mode セレクタで Raw に切り替える (= Bitwig Raw /
            // Ableton Warp-off 相当)。 enum `StretchMode::#[default]` は
            // Raw のまま (= このフィールドの deserialize default には
            // 使われず、 保存済みプロジェクトの mode は格納値を維持)。
            stretch_mode: StretchMode::Stretch,
            fade_in_beats: 0.0,
            fade_out_beats: 0.0,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_lead_beats: 0.0,
            fade_out_trail_beats: 0.0,
            reversed: false,
            muted: false,
            after_instrument: false,
            onsets: Vec::new(),
            beat_markers: Vec::new(),
        }
    }
}

/// 写して作った take の元 1 つ ([`AudioEvent::take_origins`])。 元の take の ARA audio modification の persistent
/// id は `crate::ara_ids::origin_modification_id`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub struct TakeOrigin {
    /// 元の take が居たプロジェクト (`Song::project_id`)。
    pub project_id: u64,
    pub content: ContentId,
    /// 元の take の id (`AudioEvent::take_key`)。
    pub take: u32,
    /// 元の event の素材 (別のプロジェクトへ貼ると素材の id は取り込みで変わるので、元の側の id を持つ)。
    pub source: AudioSourceId,
}

/// [`AudioEvent::pitch_semitones`] の絶対値上限 (半音)。Bitwig の audio event
/// pitch range (±96) に合わせる。
///
/// **setter / clipboard sanitize / inspector の range はここだけを見ること**。
/// r.md #40 以前は setter が ±96、貼り付け sanitize が ±48 と割れていて、
/// コピー&ペーストするだけで値が静かに切られていた。
pub const PITCH_SEMITONES_LIMIT: f32 = 96.0;

/// [`AudioEvent::gain_db`] の範囲 (dB)。setter / inspector / 貼り付けの検査が引く。
pub const EVENT_GAIN_DB: std::ops::RangeInclusive<f32> = -80.0..=24.0;

/// [`AudioEvent::formant_semitones`] の絶対値上限 (半音)。±4 oct は Melodyne の
/// フォルマントツール (cent 単位で数千 cent) の実用域を包含する。
pub const FORMANT_SEMITONES_LIMIT: f32 = 48.0;

/// 有限値かつ `±limit` に収める。非有限 (NaN / Inf) は `0.0`。
/// pitch / formant の clamp を書く場所を 1 つにするための helper。
#[must_use]
pub fn clamp_semitones(value: f32, limit: f32) -> f32 {
    if value.is_finite() {
        value.clamp(-limit, limit)
    } else {
        0.0
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, Encode, Decode)]
pub enum StretchMode {
    #[default]
    Raw,
    Repitch,
    Stretch,
    Slice,
}

/// fade の線の形 (進度 0 = 無音 → 1 = フル)。式は [`crate::audio_render::fade_curve_at`]。
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, Encode, Decode)]
pub enum FadeCurve {
    #[default]
    Linear,
    /// 進度の 2 乗。
    Exponential,
    SCurve,
    /// 線を引いて曲げた形 ([`crate::curve::arc`])。`bend` が負ならふくらみ、正ならへこむ。
    Arc { bend: f32 },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct BeatMarker {
    /// Position inside the source file (sample frames). With `StretchMode::Repitch` the transpose is applied on top of the placement,
    /// so the frame lands at the beat only when the event is not transposed.
    pub source_frame: u64,
    /// Position inside the event's **take** (take-local beats, v42
    /// [`AudioEvent::take_head_beats`]) where the source frame is locked to land.
    /// Equal to the event-local beat for an event that has not been split.
    pub locked_beat: f64,
}

/// 元の速さで読む音声の event と映像の event が、content の 1 点で読む素材の位置 ([`Clip::raw_heads`])。
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct RawHead {
    /// [`AudioEvent::id`] / [`VideoEvent::id`]。
    pub event: u32,
    /// content の拍 (合わせた後は、見えている頭)。
    pub beat: f64,
    /// 素材の位置 (音声は frame、映像はマイクロ秒)。逆再生は、そこから手前へ読む。
    pub frame: f64,
    /// どこで測ったか。曲を開き直すと、いまの場所で測り直せるので、運ぶ間の印だけを書く。
    #[serde(default, skip_serializing_if = "RawPlace::is_known_from_the_clip")]
    pub place: RawPlace,
}

/// [`RawHead`] を測った場所と、そこで 1 秒に進んだ frame。編集の後で、前に続いていた片か・縮んだ分で何 frame 進んだかを、測った時の
/// 場所のテンポで見るために持つ。
#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub enum RawPlace {
    /// 覚えていない (いまの場所とみなす)。
    #[default]
    Unknown,
    /// アレンジの、曲の拍 `at`。
    Song { at: f64, rate: f64 },
    /// ランチャーのセルの、content の拍 `at`。
    Cell { at: f64, rate: f64 },
    /// クリップボードで運んでいる間。`follows` = 写した所で、同じ take の隣の片の続きだった。置くと消える。
    Carried { follows: bool },
}

impl RawPlace {
    fn is_known_from_the_clip(&self) -> bool {
        !matches!(self, Self::Carried { .. })
    }
}

// =============================================================================
// Video (v12, docs/plan_video.md §2.2)
// =============================================================================

/// Video clip content — an ordered list of video events that play within
/// the clip. Mirrors the Bitwig-style `Clip ⊃ Event` hierarchy used by
/// `AudioContent`; each `VideoEvent` maps a slice of a `VideoSource` to a
/// position in the clip. Events on the same clip can overlap (= the
/// preview composite alpha-blends them per #043 wgpu pipeline) or sit
/// side by side (= split clip).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct VideoContent {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<VideoEvent>,
    /// v60: [`VideoEvent::id`] の per-content allocator。`0` は sentinel。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub next_event_id: u32,
}

impl VideoContent {
    /// `events` (id は付け直す) を並べた中身。
    #[must_use]
    pub fn of(events: Vec<VideoEvent>) -> Self {
        let mut content = Self { events, next_event_id: 0 };
        for i in 0..content.events.len() {
            content.events[i].id = content.alloc_event_id();
        }
        content
    }

    /// 新しい event の安定 id を採番する。
    pub fn alloc_event_id(&mut self) -> u32 {
        super::ids::take_next_id(&mut self.next_event_id)
    }
}

/// One playable video event inside a `VideoContent`. Maps a slice of a
/// `VideoSource` (`source_*_micros`) to a position in the clip
/// (`event_start_in_clip_beats` + `event_length_beats`) and applies
/// per-event playback parameters (mute / fade).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct VideoEvent {
    /// v60: content 内で安定な id (クリップの錨 [`Clip::raw_heads`] が指す)。`0` = 未採番
    /// ([`ClipContent::ensure_element_ids`] が振る)。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub id: u32,
    pub source_id: VideoSourceId,
    /// Clip-local beat at which the event starts.
    pub event_start_in_clip_beats: f64,
    /// Duration of the event in clip-local beats = **how long the event is
    /// visible**, not a time-stretch factor.
    ///
    /// r.md #68: the source advances in **real time × [`Self::speed`]** —
    /// `source_micros = source_start_micros + elapsed_real_micros * speed`, clamped to
    /// `source_end_micros` (`daw_gui::video_playback::active_video_frames` /
    /// `render_video`). Lengthening the event by a plain trim therefore does *not*
    /// slow the footage down; it freezes on the last frame once the source range is
    /// exhausted, and shortening it simply cuts playback early. Only the clip
    /// time-stretch (Shift + edge drag, [`Self::apply_time_stretch`]) changes the speed.
    pub event_length_beats: f64,
    /// Source-relative start position in microseconds (libav
    /// `AV_TIME_BASE` units).
    pub source_start_micros: u64,
    pub source_end_micros: u64,

    /// v42 (r.md #132 残件): 見えている先頭が **take** (= 分割する前の 1 つの event) の頭から
    /// 何拍後か。 source の時刻は take の頭からの実時間で進む
    /// (`source_micros = source_start_micros + 実時間(take の頭 → 今) × speed`) ので、分割の片は
    /// source の範囲を配り直さずにこれだけを進める ([`AudioEvent::take_head_beats`] と同じ窓モデル)。
    /// 左端を頭より前へ伸ばすと負になり、伸ばした分は最初のコマで止まる。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub take_head_beats: f64,
    /// r.md #152: **再生速度** (source の進みが実時間の何倍か)。 `1.0` = 等速、`0.5` = 半分の速さ。
    /// クリップの time-stretch (Shift + 端 drag) が書く — 長さを `k` 倍にすると速度は `1/k` 倍に
    /// なり、同じ source の範囲が新しい長さに収まる ([`Self::apply_time_stretch`])。 audio の伸縮率が
    /// 「source 窓 ÷ take の長さ」から決まるのに対し、映像は event が source より長くてよい
    /// (尻で止まる) ので、率を値として持つ。 読み出しは [`Self::playback_speed`] を通す。
    /// 速度を持たない旧プロジェクトは `1.0` で開く。
    #[serde(default = "unity_speed", skip_serializing_if = "is_unity_speed")]
    pub speed: f64,

    /// When `true` the event renders as a solid clear color (= black
    /// frame, no `VideoSource` decode). Useful for "blank" placeholders
    /// without removing the event.
    pub muted: bool,
    pub fade_in_beats: f64,
    pub fade_out_beats: f64,
    pub fade_in_curve: FadeCurve,
    pub fade_out_curve: FadeCurve,
    /// v42: fade ランプの張り出し ([`EventFade::fade_in_lead_beats`] / `fade_out_trail_beats`)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fade_in_lead_beats: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fade_out_trail_beats: f64,
}

impl Default for VideoEvent {
    fn default() -> Self {
        Self {
            id: 0,
            source_id: 0,
            event_start_in_clip_beats: 0.0,
            event_length_beats: 0.0,
            source_start_micros: 0,
            source_end_micros: 0,
            take_head_beats: 0.0,
            speed: 1.0,
            muted: false,
            fade_in_beats: 0.0,
            fade_out_beats: 0.0,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_lead_beats: 0.0,
            fade_out_trail_beats: 0.0,
        }
    }
}

// =============================================================================
// Image overlay / PiP (v13, docs/plan_image_overlay.md §2)
// =============================================================================

/// Stable id for an imported image source. `0` is the "未採番" sentinel.
/// v13 (`docs/plan_image_overlay.md` §2.1).
pub type ImageSourceId = u32;

/// Reference to an imported image file (PNG / JPEG / WebP / static
/// BMP / TIFF / TGA / GIF-static). Path resolution mirrors
/// `VideoSource` — normal imports copy the file into
/// `<project_dir>/images/<basename>_<hash8>.<ext>` and store
/// `ProjectRelative`. The decoded BGRA8 buffer is NOT stored on the
/// model: each image is decoded once at import time (= the `image`
/// crate returns a `RgbaImage`, daw_gui reorders to BGRA8 + uploads
/// to a GPU `TextureHandle` cached on the preview window for the
/// lifetime of the project). v13 (`docs/plan_image_overlay.md` §2.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct ImageSource {
    pub path: ImageSourcePath,
    /// import 元ファイルの元の名前 (拡張子込み、 sanitize / content-hash
    /// 前)。 inspector / 口パク mapping ドロップダウン等、 image source を
    /// 直接列挙する UI の表示用 SSoT。 on-disk `path` は content addressing
    /// のため `<sanitized_stem>_<hash8>.<ext>` に変形され、 日本語名は
    /// `_` に潰れて区別不能になるので、 元名はここに別途保持する。 v21
    /// 以前の `.daw` は未保持なので `#[serde(default)]` で空文字になり、
    /// consumer は空なら `path.file_name()` に fallback する。
    #[serde(default)]
    pub name: String,
    /// Native pixel width / height as reported by the decoder. PiP
    /// rect (`ImageEvent.x/y/w/h`) is normalized so width/height are
    /// only used for aspect-fit fallback and metadata display.
    pub width: u32,
    pub height: u32,
    /// `image::ImageFormat` debug string (`"Png"` / `"Jpeg"` /
    /// `"WebP"` / etc.). Free-form, consumer uses for diagnostics
    /// only.
    pub format: String,
}

impl ImageSource {
    /// UI に出す名前: import 元の名前 (`name`)、無ければ (v21 以前のファイル) on-disk の file 名。
    #[must_use]
    pub fn display_name(&self) -> std::borrow::Cow<'_, str> {
        if !self.name.is_empty() {
            return std::borrow::Cow::Borrowed(&self.name);
        }
        let (ImageSourcePath::ProjectRelative(path) | ImageSourcePath::Absolute(path)) = &self.path;
        path.file_name().map_or(std::borrow::Cow::Borrowed("?"), std::ffi::OsStr::to_string_lossy)
    }
}

/// Path resolution strategy for an `ImageSource`. Mirrors
/// `VideoSourcePath`. v13 (`docs/plan_image_overlay.md` §2.1).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub enum ImageSourcePath {
    ProjectRelative(PathBuf),
    Absolute(PathBuf),
}

impl ImageSourcePath {
    /// ディスク上の絶対パス ([`AudioSourcePath::resolve`] と同じ規則)。
    #[must_use]
    pub fn resolve(&self, project_dir: Option<&Path>) -> Option<PathBuf> {
        match self {
            Self::Absolute(abs) => Some(abs.clone()),
            Self::ProjectRelative(rel) => project_dir.map(|dir| dir.join(rel)),
        }
    }
}

/// Image clip content — an ordered list of image events that display
/// within the clip. Mirrors `VideoContent`'s shape so the existing
/// clip / event UX (Split / Glue / drag move / trim / fade in/out)
/// applies uniformly. Multiple events on the same clip can overlap
/// (= the preview composite alpha-blends them, top-event-wins by
/// emit order) or sit side by side (= splittable PiP montage).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct ImageContent {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<ImageEvent>,
}

/// One playable image event inside an `ImageContent`. Maps an
/// `ImageSource` to a position in the clip
/// (`event_start_in_clip_beats` + `event_length_beats`) and a PiP
/// rect in normalized 0-1 preview coordinates.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct ImageEvent {
    pub source_id: ImageSourceId,
    /// Clip-local beat at which the event starts.
    pub event_start_in_clip_beats: f64,
    /// Duration of the event in clip-local beats. The source has no
    /// inherent duration — the user freely extends the event by
    /// drag-trim (an animated GIF / APNG / WebP loops for as long as
    /// the event lasts, phase-anchored by [`Self::take_head_beats`]).
    pub event_length_beats: f64,
    /// v55: 見えている先頭が、アニメーション画像 (GIF / APNG / WebP) の頭から何拍後か
    /// ([`VideoEvent::take_head_beats`] と同じ窓モデル)。 分割の片は続きのコマから始まり、左端を外へ伸ばすと
    /// 負になる (頭から逆にたどった続きが映る)。 静止画では何にも効かない。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub take_head_beats: f64,
    /// r.md #152: アニメーション画像 (GIF / APNG / WebP) の **再生速度** (`1.0` = 等速)。
    /// クリップの time-stretch (Shift + 端 drag) が書く ([`Self::apply_time_stretch`]、
    /// [`VideoEvent::speed`] と同じ意味)。 静止画では何にも効かない。 読み出しは
    /// [`Self::playback_speed`] を通す。 速度を持たない旧プロジェクトは `1.0` で開く。
    #[serde(default = "unity_speed", skip_serializing_if = "is_unity_speed")]
    pub speed: f64,

    /// PiP rect in normalized preview-window coordinates. `(0.0, 0.0)`
    /// is the top-left corner of the preview window, `(1.0, 1.0)` is
    /// the bottom-right. `(x, y)` is the top-left of the image's
    /// rect, `(w, h)` is its width / height. Example:
    /// `(0.0, 0.0, 1.0, 1.0)` fills the entire preview; `(0.7, 0.0,
    /// 0.3, 0.3)` lands a 30%×30% logo in the top-right corner.
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,

    /// Overall transparency (0.0 = fully transparent, 1.0 = fully
    /// opaque). Multiplied with the fade envelope (= the image
    /// crossfades and the user-set base opacity stack).
    ///
    /// **JSON disambiguation required field** — see struct doc.
    pub opacity: f32,

    /// v15 (`docs/plan_image_automation.md` rotation): rect 中心を旋回
    /// 中心とする 2D 回転 (radians、 clockwise positive)。 `0.0` =
    /// 軸並行 (互換)、 `±π` = 180°、 範囲は実用上 `-π..=π` で wrap。
    /// gui_01 #047 で `TexturedQuad.rotation_radians` が landing 次第
    /// preview / render passes に wire される。 lane override も同単位。
    #[serde(default)]
    pub rotation_radians: f32,

    /// r.md #98: 左右反転 (Flip Horizontal)。 texture のピクセルは触らず
    /// UV の x を反転してサンプルする (`group_compose::flip_uv`)。 回転と
    /// 組み合わせたときは **反転 → 回転** (rect 中心基準) の順 — shader が
    /// UV を回転前の corner で計算するので、 反転した画を rect ごと剛体回転
    /// する Resolve / Premiere の Flip Horizontal と同じ見え方になる。
    #[serde(default)]
    pub flip_h: bool,
    /// r.md #98: 上下反転 (Flip Vertical)。 順序・実装は `flip_h` と同じ
    /// (UV の y を反転)。
    #[serde(default)]
    pub flip_v: bool,

    pub muted: bool,
    pub fade_in_beats: f64,
    pub fade_out_beats: f64,
    pub fade_in_curve: FadeCurve,
    pub fade_out_curve: FadeCurve,
    /// v42: fade ランプの張り出し ([`EventFade::fade_in_lead_beats`] / `fade_out_trail_beats`)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fade_in_lead_beats: f64,
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub fade_out_trail_beats: f64,
}

impl Default for ImageEvent {
    fn default() -> Self {
        Self {
            source_id: 0,
            event_start_in_clip_beats: 0.0,
            event_length_beats: 0.0,
            take_head_beats: 0.0,
            speed: 1.0,
            // PiP rect defaults to "full screen" so a freshly-dropped
            // image immediately shows something visible; the user can
            // shrink/move it in the inspector or preview drag handle.
            x: 0.0,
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
            fade_in_lead_beats: 0.0,
            fade_out_trail_beats: 0.0,
        }
    }
}

/// 口形状クラス (lip-sync, v21、`docs/plan_pakupaku.md`)。VOICEVOX phoneme を
/// この 7 種へ畳む。母音 a/i/u/e/o、撥音 N (ん)、閉口 Closed (cl 促音 / pau
/// ポーズ / 子音で続く母音が無い場合 / 未割当時の fallback)。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode,
)]
pub enum MouthShape {
    A,
    I,
    U,
    E,
    O,
    N,
    Closed,
}

/// 口形状 → `ImageSourceId` のマッピング (lip-sync, v21)。`0` = 未割当
/// sentinel。口 track (= vocal の `lipsync_target_track` が指す image track) に
/// `Track.mouth_map` として持たせる。各 slot には通常の image import で
/// `Song.image_sources` に登録した口画像の id を割り当てる (id 参照のみを保持し、
/// 画像実体はプール 1 箇所が SSoT)。
#[derive(
    Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, Encode, Decode,
)]
pub struct MouthMap {
    pub a: ImageSourceId,
    pub i: ImageSourceId,
    pub u: ImageSourceId,
    pub e: ImageSourceId,
    pub o: ImageSourceId,
    pub n: ImageSourceId,
    pub closed: ImageSourceId,
}

impl MouthMap {
    /// その口形状に割り当てられた id (未割当なら `0`)。
    pub fn get(&self, shape: MouthShape) -> ImageSourceId {
        match shape {
            MouthShape::A => self.a,
            MouthShape::I => self.i,
            MouthShape::U => self.u,
            MouthShape::E => self.e,
            MouthShape::O => self.o,
            MouthShape::N => self.n,
            MouthShape::Closed => self.closed,
        }
    }

    /// 描画に使う id を解決する。slot が未割当 (`0`) なら閉口へ fallback し、
    /// 閉口も未割当なら `0` (= 描画なし) を返す。
    pub fn resolve(&self, shape: MouthShape) -> ImageSourceId {
        let id = self.get(shape);
        if id != 0 { id } else { self.closed }
    }

    /// 全 slot の id (未割当の `0` も含む、 順序は a/i/u/e/o/n/closed)。
    pub fn all_ids(&self) -> impl Iterator<Item = ImageSourceId> {
        [self.a, self.i, self.u, self.e, self.o, self.n, self.closed].into_iter()
    }

    /// 割当済みの slot の id を `f` で張り替える (未割当の `0` はそのまま)。
    pub fn remap_ids(&mut self, mut f: impl FnMut(ImageSourceId) -> ImageSourceId) {
        for id in [&mut self.a, &mut self.i, &mut self.u, &mut self.e, &mut self.o, &mut self.n, &mut self.closed] {
            if *id != 0 {
                *id = f(*id);
            }
        }
    }

    /// いずれかの slot に割当がある (= 口パクを生成する意味がある)。
    pub fn is_configured(&self) -> bool {
        self.all_ids().any(|id| id != 0)
    }
}

/// A free-time note inside a clip. `start_beat` is relative to the clip
/// start; `duration_beats` is the note length. `pitch` is a MIDI key
/// (0..=127), `velocity` is 0..=127. 歌う字は持たない ([`MidiContent::lyric_text`])。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct Note {
    /// v29: content 内で安定な note id (`MidiContent.next_note_id` 採番、`0`
    /// = 未採番 sentinel — `ClipContent::ensure_element_ids` が load 時に
    /// 採番)。選択・undo 後の選択復元は positional index でなくこの id で
    /// アドレスする。linked clip は content を共有するので id も共有される。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub id: u32,
    pub start_beat: f64,
    pub duration_beats: f64,
    pub pitch: u8,
    pub velocity: u8,
    /// note 単位のミュート。`true` でこの note を再生・書き出しから除外し
    /// (歌唱 note も含む)、piano roll は dim + 斜線ハッチで「ミュート中」を表示する。`q`
    /// ショートカット (選択 note / カーソル直下 note を toggle) が読み書きする。linked clip は
    /// content (= notes) を共有するので、note mute も linked clip 間で共有される。v26 以前は
    /// `false` に forward-migrate。
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub muted: bool,
    /// r.md #163: 発音確率 (%、`0..=100`。範囲外は 100 として扱う)。再生のたび (ループの周回 /
    /// セルの周回 / 書き出し) に、note-on を出す時点で 1 回だけ振って鳴らすかを決める (daw_audio の
    /// 発音台帳 `NoteLedger::roll`)。既定 [`FULL_NOTE_PROBABILITY`] (= 必ず鳴る) は保存しない
    /// ので、v49 以前のファイルと確率を触っていないノートの見た目は変わらない。整数で持つのは、
    /// load のたびに比較が揺れて dirty が立つ類の問題を避けるため。VOICEVOX の歌唱ノートは事前合成
    /// なので対象外 (engine は歌唱トラックでは振らない)。MIDI ファイルへの書き出しには載せない。
    #[serde(default = "full_note_probability", skip_serializing_if = "is_full_note_probability")]
    pub probability: u8,
    /// 鳴るときのずれ (ストラム / ヒューマナイズ)。書いた位置と強さは変えない ([`super::NoteFeel`])。
    #[serde(default, skip_serializing_if = "super::NoteFeel::is_none")]
    pub feel: super::NoteFeel,
}

/// 描いて足したノートの [`Note::velocity`]。レーンのダブルクリックが戻す先でもある。
pub const DEFAULT_NOTE_VELOCITY: u8 = 100;

/// r.md #163: [`Note::probability`] の既定値 (必ず鳴る)。
pub const FULL_NOTE_PROBABILITY: u8 = 100;

fn full_note_probability() -> u8 {
    FULL_NOTE_PROBABILITY
}

fn is_full_note_probability(p: &u8) -> bool {
    *p == FULL_NOTE_PROBABILITY
}

impl Default for Note {
    fn default() -> Self {
        Self {
            id: 0,
            start_beat: 0.0,
            duration_beats: 0.0,
            pitch: 0,
            velocity: 0,
            muted: false,
            probability: FULL_NOTE_PROBABILITY,
            feel: super::NoteFeel::default(),
        }
    }
}

// =============================================================================
// Automation
// =============================================================================
//
// See `docs/plan_automation.md` for the full design. The summary:
//
// - Each `Track` carries `automation_lanes: Vec<AutomationLane>`. A lane has a
//   `target` (track-builtin volume / pan / mute, or a plugin parameter), a
//   `default_value` used outside any clip, and a list of `AutomationClip`.
// - `AutomationClip` is positioned along the track timeline and references a
//   `ContentId` in `Song.clip_contents` — the same shared store MIDI / Audio
//   clips use, so linked / independent copy machinery transparently applies.
// - `ClipContent::Automation(AutomationContent { points })` stores the actual
//   curve data.


impl crate::model::ClipWindow for Clip {
    fn window_id(&self) -> u32 {
        self.id
    }
    fn set_window_id(&mut self, id: u32) {
        self.id = id;
    }
    fn window_start(&self) -> f64 {
        self.start_beat
    }
    fn set_window_start(&mut self, v: f64) {
        self.start_beat = v;
    }
    fn window_len(&self) -> f64 {
        self.length_beats
    }
    fn set_window_len(&mut self, v: f64) {
        self.length_beats = v;
    }
    fn window_offset(&self) -> f64 {
        self.content_offset_beats
    }
    fn set_window_offset(&mut self, v: f64) {
        self.content_offset_beats = v;
    }
    fn cut_edges(&mut self, head: f64, tail: f64) {
        if head > 0.0 {
            self.xfade_lead_beats = 0.0;
        }
        if tail > 0.0 {
            self.xfade_tail_beats = 0.0;
        }
        self.fade = ClipFade::of(&self.window_fade().narrowed(head, tail));
    }
    fn sanitize_edges(&mut self) {
        self.sanitize_raw_heads();
        self.fade.sanitize();
        self.tempo_stop = self.tempo_stop.and_then(TempoStop::sanitized);
    }
    fn mark_continuation(&mut self) {
        self.continuation = true;
    }
}
