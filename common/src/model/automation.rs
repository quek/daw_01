//! Automation (target / builtin param / curve / point / lane / clip key)
//!
//! arch-refactor #9 (god-file budget) で model.rs から分割。pure code movement で
//! 挙動・serialize 形式は不変。sibling 型は `use super::*` 経由で参照する。

use bincode::{Decode, Encode};
use serde::{Deserialize, Serialize};

use super::*;

/// Phase 5 Step 5.1 (`docs/plan_automation.md` §10、 gui_01 #034): master row
/// 由来の automation lane を identify する sentinel track id。 widget crate
/// (`daw_ui_core::arrangement::MASTER_TRACK_ID`) と同値で mirror、 grep で
/// 両 crate を追跡可能にする。 `AutomationLaneKey { track: MASTER_TRACK_ID,
/// lane }` で master lane を表現、 EditRequest dispatch 側で
/// `track == MASTER_TRACK_ID` で `Song.song_lanes` か `Track.automation_lanes`
/// かを分岐する規約。 値は `u32::MAX` (= 通常 track id が 2^32 - 1 まで到達
/// する現実的なシナリオは無い)。
pub const MASTER_TRACK_ID: u32 = u32::MAX;

/// What an `AutomationLane` automates.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum AutomationTarget {
    /// Built-in track parameter (volume / pan / mute / send).
    TrackBuiltin(TrackBuiltinParam),
    /// Plugin parameter on this track. `device_id` は安定 device id
    /// (`PluginInstance::id`)。`param_id` is the CLAP `clap_id` / VST3
    /// `ParamID` (both `u32`); the format is recovered by resolving
    /// `device_id` in the track's `devices` chain.
    PluginParam {
        /// v29: 安定 device id。`0` は未解決 sentinel (ensure_ids が写像)。
        #[serde(default)]
        device_id: u64,
        param_id: u32,
        /// v28 以前 migration 用 (deserialize 専用)。旧 save は chain 内 positional
        /// index、または旧 `slot: PluginSlot` (load 時 JSON 前処理
        /// `project::migrate_legacy_device_chains` が index へ解決) を持つ。
        /// `Song::ensure_ids` の remap pass が安定 device_id へ写像。
        #[serde(default, rename = "device_index", skip_serializing)]
        legacy_device_index: Option<u32>,
    },
    /// r.md #129: 内蔵 device ([`super::NativeDevice`]) のパラメーター。`device_id` は安定 device id
    /// (`serde(default)` を付けない — 型付き model に未解決参照を作らない)。置き場は plugin と同じ
    /// (その device を持つトラック、master fx chain なら song 側、`Song::param_stores`)。
    NativeParam { device_id: u64, param: super::NativeParamId },
    /// r.md #129: master のフェーダー後 Limiter。置き場は song 側 (`MASTER_TRACK_ID`)。
    MasterLimiter(super::MasterLimiterParam),
    /// Song-wide parameters. Lanes targeting these only make sense on
    /// a designated "master" track. M5 scope.
    SongTempo,
    SongTimeSigNumerator,
    /// v41 (r.md #130): グローバルトランスポーズ (半音、[`Song::transpose`] の基準値を上書き / 変調する)。
    /// 評価の SSoT は [`crate::transpose::transpose_in_clip`]。
    SongTranspose,
    /// v14: image track 上の PiP 数値 (x / y / w / h / opacity)。 lane
    /// の時間軸は track-global beats、 値域 0.0..=1.0。 image clip が
    /// 存在する時間範囲だけ lane 値が画像 PiP rect / opacity に適用さ
    /// れる (= `ImageEvent.field` を override)。 同 track の全 image
    /// clip が同一 lane で駆動される (`docs/plan_image_automation.md`
    /// §1.1 / §1.2)。
    ImageBuiltin(ImageBuiltinParam),
    /// v16 (`docs/plan_text_overlay.md` §2.3): text overlay の各 field を
    /// automation。 計 23 lane (位置 4 + 形 3 + fill RGBA + outline RGBA + width +
    /// shadow RGBA + offset xy + blur)。 image と同じく track-level、 text clip が
    /// 存在する時間範囲だけ lane 値が `TextContent.<field>` を override。
    TextBuiltin(TextBuiltinParam),
    /// v19 (`docs/plan_tachie_group_transform.md` §4.3): 親グループトラックの
    /// 2D affine + opacity を automation する。`TrackBuiltin` (volume/pan) と同じ
    /// **クリップ非依存のトラックレベルパラメータ** — image/text clip の有無に
    /// 関係なく、グループが子を描画している間ずっと適用される。純粋に visual で
    /// daw_audio は評価しない (`daw_audio/src/automation.rs` の `_ => continue`)。
    GroupTransform(GroupTransformParam),
    /// r.md #89: **モジュレーター自身のツマミ**。`source_id` = [`crate::model::ModSource::id`]。
    /// レーン / routing の置き場はそのソースの `owner_track_id`
    /// (`MASTER_TRACK_ID` なら song 側)。
    ///
    /// `target` だけから track/song を決める**全域関数を作ってはならない** — master fx chain の
    /// [`Self::PluginParam`] は Track ではないので同じ写像に乗らない
    /// (`daw_audio/src/automation.rs` の `MASTER_TRACK_ID` 分岐)。置き場の解決は
    /// 「対象の `ModSource` を引いてその `owner_track_id` を返す」限定述語で行う。
    ModSourceParam {
        source_id: u32,
        param: ModParam,
    },
    /// r.md #89: **変調 1 本の深さ** (Bitwig の modulation scaling)。
    /// `routing_id` = [`crate::model::ModRouting::id`]。置き場はその routing と同じ。
    ModRoutingDepth {
        routing_id: u32,
    },
}

impl AutomationTarget {
    /// このレーン行に**ランチャーのセルを置けるか** (r.md #87 Q4 の例外)。
    ///
    /// [`Self::SongTempo`] / [`Self::SongTimeSigNumerator`] / [`Self::SongTranspose`] だけが `false`。理由:
    ///
    /// 1. **循環になる。** ローンチ量子化の境界は `TempoMap` 由来の小節グリッドで解く
    ///    (`docs/plan_rmd_87_clip_launcher.md` §2.2)。テンポ / 拍子がランチャー駆動だと
    ///    「グリッド ← テンポ ← どのセルが鳴っているか ← グリッド」と自分に戻る。
    /// 2. **GUI と engine で時間軸が食い違う。** [`crate::automation::evaluate_song_tempo`]
    ///    は GUI 側の拍 ↔ サンプル換算 (ルーラー / 波形レイアウト / 書き出し範囲) の
    ///    土台でもある。engine だけが知る走行状態に依存させると、同じ拍が 2 つの
    ///    別の時刻を指す。
    /// 3. **移調 (r.md #130) はオフラインでも曲の拍で解く。** VOICEVOX 歌唱のメタデータと SMF 書き出しは
    ///    [`crate::transpose::TransposeCurve`] でアレンジのカーブを引く (engine の走行状態を知らない) ので、
    ///    セルで動かすと「歌声と伴奏で違う移調」になる。
    ///
    /// **GUI (セルを描かない / 落とせない / 作れない) と engine (行として登録しない) の
    /// 両方がこの 1 本を引くこと** — 片方だけで弾くと、もう片方に置けてしまったセルが
    /// 「保存はされるのに永久に鳴らない」形で残る。[`crate::model::Song::normalize_session`]
    /// が load 時の掃除も同じ判定で行う。
    #[must_use]
    pub fn accepts_launcher_cells(&self) -> bool {
        !matches!(self, Self::SongTempo | Self::SongTimeSigNumerator | Self::SongTranspose)
    }
}

/// Built-in track parameter selector for `AutomationTarget::TrackBuiltin`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum TrackBuiltinParam {
    Volume,
    Pan,
    Mute,
    /// Aux send level (線形振幅、フェーダーと同じ範囲と目盛) for the send with stable id
    /// `send_id` inside this track's `sends`. v29 で positional `send_idx`
    /// から安定 id に移行 — 旧 file の index は `legacy_send_idx` に載り
    /// `Song::ensure_ids` が id へ写像する。See `Send` /
    /// `docs/plan_routing_graph.md`.
    SendGain {
        #[serde(default)]
        send_id: u32,
        /// v28 以前 migration 用 (deserialize 専用)。
        #[serde(default, rename = "send_idx", skip_serializing)]
        legacy_send_idx: Option<u8>,
    },
    /// r.md #110: Parallel 内 chain の gain (linear、`0.0..=MAX_TRACK_GAIN`)。住所は
    /// 安定 `ParallelChain::id`。レーンは chain を持つ track (master なら song lanes)。
    ChainGain { chain_id: u64 },
    /// r.md #110: Parallel 内 chain の pan (`-1.0..=1.0`)。
    ChainPan { chain_id: u64 },
    /// r.md #110: Parallel の出力 trim (linear、`0.0..=MAX_TRACK_GAIN`)。住所は安定
    /// `Parallel::id`。レーンは Parallel を持つ track (master なら song lanes)。
    ParallelOutGain { parallel_id: u64 },
    /// r.md #112: Parallel の帯域分割クロスオーバー周波数 (Hz、値域は `SPLIT_FREQ_RANGE`、
    /// 対数)。住所は安定 `Parallel::id` + どちらの境界か。`Split::Frequency3` でない
    /// Parallel に残った lane は何にも効かない (dangling、削除で消える)。
    ParallelSplitFreq { parallel_id: u64, edge: super::SplitEdge },
    /// r.md #114: Selector のアクティブ chain の位置 (`0..=1`、 chain `k = floor(v · n)`、
    /// `Split::select_index` が SSoT)。 住所は安定 `Parallel::id`。 基準値は
    /// `Parallel::select_pos` (アクティブ chain の中央)。 `Split::Selector` でない Parallel に
    /// 残った lane は何にも効かない (dangling、削除で消える)。
    ParallelSelect { parallel_id: u64 },
    /// r.md #151: device (plugin / 内蔵 / Parallel) の Mix = 原音との混ぜ具合 (`0..=1`)。住所は安定
    /// `Device::id`。レーンは device を持つ track (master なら song lanes)。
    DeviceMix { device_id: u64 },
}

/// v16 (`docs/plan_text_overlay.md` §2.3): text overlay の各 field
/// selector。 計 23 variants で `TextContent` の全描画属性 + 位置 + 形を
/// automation 可能。 lane の値は plain (= `TextContent` の field と同単位)、
/// normalize 経路 (= UI 表示の 0..=1) は `common::automation::target_range` が
/// target ごとに定義 (Color channel は 0..=1 そのまま、 size / outline width /
/// shadow offset / blur は px の値域)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum TextBuiltinParam {
    /// 位置 / サイズ (normalized 0..=1、 image と同 idiom)
    X, Y, W, H,
    /// 形 (Opacity / Rotation は image と同 idiom、 FontSize は px)
    Opacity, Rotation, FontSize,
    /// 塗り色 RGBA (各 channel 0..=1)
    FillR, FillG, FillB, FillA,
    /// アウトライン RGBA + Width (px)
    OutlineR, OutlineG, OutlineB, OutlineA, OutlineWidth,
    /// ドロップシャドウ RGBA + Offset XY + Blur (px)
    ShadowR, ShadowG, ShadowB, ShadowA, ShadowOffsetX, ShadowOffsetY, ShadowBlur,
}

/// v14: image track の PiP 数値 field selector (`docs/plan_image_automation
/// .md` §2.1)。 `AutomationTarget::ImageBuiltin` の payload。 v15 で
/// `Rotation` を追加 (= 2D 回転、 radians 単位)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum ImageBuiltinParam {
    /// PiP rect 左上 X (normalized 0..=1)。
    X,
    /// PiP rect 左上 Y (normalized 0..=1)。
    Y,
    /// PiP rect width (normalized 0..=1)。
    W,
    /// PiP rect height (normalized 0..=1)。
    H,
    /// 透明度 (0..=1)。 fade envelope と multiply、 さらに ImageEvent.
    /// opacity と multiply される (lane 経路 = override、 fade は重畳)。
    Opacity,
    /// v15: 2D 回転 (radians、 rect 中心が旋回中心、 clockwise positive)。
    /// 実用範囲 `-π..=π`、 範囲外は描画時に modulo 2π で正規化。 normalize
    /// 0..=1 は `(plain + π) / (2π)` mapping (Pan -1..=1 と同 idiom)。
    Rotation,
}

/// v19 (`docs/plan_tachie_group_transform.md` §4.3): `AutomationTarget::
/// GroupTransform` の field selector。`ImageBuiltinParam` と同じ Copy tag enum。
/// 目盛は [`crate::automation::target_range`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode)]
pub enum GroupTransformParam {
    X,
    Y,
    Rotation,
    ScaleX,
    ScaleY,
    AnchorX,
    AnchorY,
    Opacity,
}

/// Per-segment interpolation between two adjacent automation points.
/// The `curve` is an *incoming* attribute on a point — i.e. the curve
/// describing the line from the previous point to *this* one. The
/// first point's `curve` is unused.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize, Encode, Decode,
)]
pub enum AutomationCurve {
    /// Step jump. The previous point's value holds until this point,
    /// then snaps to the new value.
    Hold,
    /// Straight line from the previous point to this one.
    #[default]
    Linear,
    /// 弧 ([`crate::curve::arc`])。`bend` が正なら前半が緩く後半が急、負ならその逆
    /// (`-MAX_BEND..=MAX_BEND`、`0` で直線)。
    Arc { bend: f32 },
    /// S 字 ([`crate::curve::s_curve`])。`bend` が正なら両端が緩く、負なら中ほどが緩い。
    SCurve { bend: f32 },
}

impl AutomationCurve {
    /// 区間を時間で `u` (0..=1) まで進んだとき、前の点から次の点へ高さで進んだ割合。高さは対象の目盛の上で測る
    /// ([`ParamRange::between`](super::ParamRange::between))。
    #[inline]
    #[must_use]
    pub fn shape(self, u: f64) -> f64 {
        match self {
            // 次の点で一気に変わる (その点から先は次の区間)。
            Self::Hold => 0.0,
            Self::Linear => u,
            Self::Arc { bend } => crate::curve::arc(u, bend),
            Self::SCurve { bend } => crate::curve::s_curve(u, bend),
        }
    }

    /// 区間を時間の `u` で 2 つに割ったときの、前と後の形。S 字の一部は S 字では表せないので、割れるのは真ん中だけ
    /// (他の所で割るなら、先に真ん中で割る。[`crate::automation::add_point_on_line`])。
    #[must_use]
    pub(crate) fn split(self, u: f64) -> (Self, Self) {
        match self {
            Self::Hold | Self::Linear => (self, self),
            Self::Arc { bend } => {
                let (before, after) = crate::curve::split(bend, u);
                (Self::Arc { bend: before }, Self::Arc { bend: after })
            }
            Self::SCurve { bend } => {
                debug_assert!((u - 0.5).abs() < 1e-6, "S 字は真ん中でしか割れない: {u}");
                (Self::Arc { bend }, Self::Arc { bend: -bend })
            }
        }
    }

    /// [`split`](Self::split) の逆: この形の区間に `next` の形の区間が続くとき、間の点を消して 1 つにした区間の形。
    /// 弧どうしなら曲がりを足し (S 字の半分どうしなら S 字)、それ以外は `next` の形になる。
    #[must_use]
    pub(crate) fn joined(self, next: Self) -> Self {
        let arc = |curve: Self| match curve {
            Self::Linear => Some(0.0),
            Self::Arc { bend } => Some(bend),
            Self::Hold | Self::SCurve { .. } => None,
        };
        let (Some(a), Some(b)) = (arc(self), arc(next)) else { return next };
        let bend = crate::curve::join(a, b);
        if a != 0.0 && bend.abs() < a.abs() * 1e-4 {
            Self::SCurve { bend: a }
        } else if bend == 0.0 {
            Self::Linear
        } else {
            Self::Arc { bend }
        }
    }
}

/// One control point inside an `AutomationContent`. Ordered by
/// `time_beat` ascending; insertion code MUST keep this invariant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AutomationPoint {
    /// content 内で安定な id (`AutomationContent::next_point_id` から採る)。`0` は採番前で、読み込むときに採番する。
    /// 選択も編集も、並び順の番号ではなくこれで点を指す ([`AutomationPointKey`])。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub id: u32,
    /// 中身の拍。クリップはこの中身の `content_offset_beats` から `length_beats` ぶんを見せる窓なので、窓の外の点も
    /// 負の拍の点もある (クリップを左へ伸ばせば見える)。
    pub time_beat: f64,
    /// Plain (non-normalized) value in the target's native units. For
    /// volume that's the linear amplitude, for a
    /// CLAP plugin parameter it's `min_value..=max_value`. Sent to the
    /// plugin as is.
    pub value: f64,
    /// Interpolation strategy for the line *into* this point from the
    /// previous one. The first point's curve is meaningless.
    pub curve: AutomationCurve,
}

impl Default for AutomationPoint {
    fn default() -> Self {
        Self {
            id: 0,
            time_beat: 0.0,
            value: 0.0,
            curve: AutomationCurve::Linear,
        }
    }
}

/// Phase 4 (`docs/plan_automation.md` §6): automation recording mode
/// selected from the transport bar 4-way toggle. Bitwig / Ableton Live
/// / Reaper の慣例に従う。 session-only (project 保存対象外、 起動時
/// `Read`)。 書き方の正本は `daw_gui::handler::automation_record`。
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode,
)]
pub enum RecordingMode {
    /// Curve を読むだけ (default)。
    #[default]
    Read,
    /// knob を動かしてから離すまで書き、離すと元の curve に戻る (Bitwig / Live `Touch`)。
    Touch,
    /// knob を動かしてから、離しても、再生を止めるまで書き続ける。
    Latch,
    /// [`Self::Latch`] と同じ。
    Write,
}

/// 点を時刻の昇順に並べる。同じ拍の点は元の順のまま (縦に切り立った段の、上と下が入れ替わらないように)。
pub fn sort_automation_points(points: &mut [AutomationPoint]) {
    points.sort_by(|a, b| a.time_beat.total_cmp(&b.time_beat));
}

/// `ClipContent::Automation` payload. The actual curve sits inside the
/// shared content store (`Song.clip_contents`) so multiple
/// `AutomationClip`s with the same `content_id` share the curve
/// (linked-clip pattern, mirroring MIDI clips).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AutomationContent {
    /// Sorted by `AutomationPoint::time_beat` ascending.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub points: Vec<AutomationPoint>,
    /// v29: `AutomationPoint::id` の per-content allocator。`0` は sentinel。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub next_point_id: u32,
}

impl AutomationContent {
    /// `(拍, 値, 曲線)` の列から作る。拍の順に並べ、id を採番する。
    pub fn from_points(points: impl IntoIterator<Item = (f64, f64, AutomationCurve)>) -> Self {
        let mut content = Self::default();
        for (time_beat, value, curve) in points {
            let id = content.alloc_point_id();
            content.points.push(AutomationPoint { id, time_beat, value, curve });
        }
        sort_automation_points(&mut content.points);
        content
    }

    /// `index` の点を消し、前後の区間を 1 つにつなぐ (線の上に足した点なら、足す前の線に戻る)。
    pub fn remove_point(&mut self, index: usize) {
        let gone = self.points.remove(index);
        if index > 0 && let Some(next) = self.points.get_mut(index) {
            next.curve = gone.curve.joined(next.curve);
        }
    }

    /// id が `id` の点の番号。
    #[must_use]
    pub fn index_of(&self, id: u32) -> Option<usize> {
        self.points.iter().position(|p| p.id == id)
    }

    /// 新規 automation point 用の安定 id を採番する。
    pub fn alloc_point_id(&mut self) -> u32 {
        super::ids::take_next_id(&mut self.next_point_id)
    }
}

/// One automation lane attached to a `Track`. Each lane targets one
/// parameter (`AutomationTarget`) and contains a list of clips holding
/// the actual point data plus a `default_value` used everywhere the
/// clips don't cover (gaps, before the first clip, after the last,
/// or whenever `enabled = false`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AutomationLane {
    /// Stable id within the owning track. `0` is the "未採番" sentinel —
    /// reassigned by `Track::ensure_lane_ids` on load.
    #[serde(default)]
    pub id: u32,
    pub target: AutomationTarget,
    /// Constant value used outside any clip and whenever
    /// `enabled = false`. Two-way bound to the track inspector knob:
    /// twisting the knob edits this field, and editing this field
    /// updates the knob display. Stored in the target's plain units
    /// (same convention as `AutomationPoint::value`).
    pub default_value: f64,
    /// When `false` the entire lane is bypassed: the target is driven
    /// purely by `default_value` and the curve is rendered greyed-out
    /// in the arrangement (Bitwig "Disable Automation" / Reaper
    /// "Bypass envelope").
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Lane row height in pixels. Default 60. User-resizable in
    /// Phase 1+.
    #[serde(default = "default_lane_height_px")]
    pub height_px: u16,
    /// レーンの色上書き (`docs/plan_track_clip_color.md` 「オートメーションクリップ」)。
    /// `None` = 対象種別ごとの識別色 (Volume は青、Pan は緑 …、view 層が導出)。
    /// トラックの `Track::color` に当たる: `AutomationClip::color == None` の clip は
    /// この実効色を継承する。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
    /// Automation clips placed along the track timeline.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub clips: Vec<AutomationClip>,
    /// Per-lane stable id allocator for `AutomationClip`. `0` is the
    /// sentinel; valid allocations start at `1`.
    #[serde(default)]
    pub next_clip_id: u32,
    /// v35 (r.md #87 クリップランチャー): この**オートメーションレーン行**のセル。
    /// トラック行と完全に同じ規則で、`clip.id` は `next_clip_id` の `clips` と同じ
    /// id 空間から採る (再利用禁止)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub session_clips: Vec<SessionAutomationClip>,
    /// v35 (r.md #87): このレーン行の主導権。空セルのシーンを撃つと
    /// [`RowPlayback::LauncherStopped`] になり、レーンは `default_value` を出す
    /// (`docs/plan_rmd_87_clip_launcher.md` Q11)。
    #[serde(default, skip_serializing_if = "RowPlayback::is_arranger")]
    pub launcher: RowPlayback,
    // NOTE: モジュレーション routing は lane を離れ `Track.mod_routings` /
    // `Song.song_mod_routings` に移動した (`docs/plan_modulation_routing_redesign.md`)。
    // 旧 file の `mod_routings` キーは serde の unknown-field 無視で読み捨てられる。
}

fn default_lane_height_px() -> u16 {
    60
}

impl AutomationLane {
    pub fn new(target: AutomationTarget, default_value: f64) -> Self {
        Self {
            id: 0,
            target,
            default_value,
            enabled: true,
            height_px: default_lane_height_px(),
            color: None,
            clips: Vec::new(),
            next_clip_id: 1,
            session_clips: Vec::new(),
            launcher: RowPlayback::Arranger,
        }
    }

    /// v35 (r.md #87): arrangement (`clips`) と launcher (`session_clips`) の
    /// **全 AutomationClip**。数え落とすと保存時に GC でセルの中身が消えるので、
    /// content の参照数え上げ / GC / id 採番はこの 1 本を通す
    /// ([`Track::all_clips`](crate::model::Track::all_clips) と同じ契約)。
    pub fn all_clips(&self) -> impl Iterator<Item = &AutomationClip> {
        self.clips.iter().chain(self.session_clips.iter().map(|s| &s.clip))
    }

    /// [`Self::all_clips`] の可変版。
    pub fn all_clips_mut(&mut self) -> impl Iterator<Item = &mut AutomationClip> {
        self.clips
            .iter_mut()
            .chain(self.session_clips.iter_mut().map(|s| &mut s.clip))
    }

    /// `beat` を含むアレンジのクリップ。
    #[must_use]
    pub fn clip_at(&self, beat: f64) -> Option<&AutomationClip> {
        crate::automation::clip_covering(&self.clips, beat)
    }

    /// `beat` の周りの、クリップの無い範囲 (前のクリップの終わり 〜 次のクリップの頭。前が無ければ 0、次が無ければ無限大)。
    #[must_use]
    pub fn gap_at(&self, beat: f64) -> (f64, f64) {
        let spans = self.clips.iter().map(|c| (c.start_beat, c.start_beat + c.length_beats));
        spans.fold((0.0, f64::INFINITY), |(from, to), (start, end)| {
            if super::at_or_after(beat, end) { (from.max(end), to) } else { (from, to.min(start)) }
        })
    }

    /// 列 (`scene_id`) にあるこのレーン行のセル。
    #[must_use]
    pub fn session_clip(&self, scene_id: u32) -> Option<&SessionAutomationClip> {
        self.session_clips.iter().find(|s| s.scene_id == scene_id)
    }

    /// 列 `cell.scene_id` にセルを置く (既にあれば置き換え + 主導権の引き継ぎ)。
    /// トラック行の [`Track::put_session_clip`](super::Track::put_session_clip) と同じ契約。
    pub fn put_session_clip(&mut self, cell: SessionAutomationClip) {
        let new_id = cell.clip.id;
        let replaced: Option<u32> = self
            .session_clips
            .iter()
            .find(|c| c.scene_id == cell.scene_id)
            .map(|c| c.clip.id);
        self.session_clips.retain(|c| c.scene_id != cell.scene_id);
        self.session_clips.push(cell);
        if let Some(old) = replaced
            && self.launcher == (RowPlayback::Launcher { clip_id: old })
        {
            self.launcher = RowPlayback::Launcher { clip_id: new_id };
        }
    }

    /// Allocate a new stable clip id within this lane.
    ///
    /// **既に使われている id は返さない** ([`crate::model::Track::alloc_clip_id`] と同じ規則) —
    /// counter が実在クリップより遅れていると、採番が既存 id と衝突して分割断片が
    /// 別のクリップを上書きする。
    pub fn alloc_clip_id(&mut self) -> u32 {
        let id = self.next_free_clip_id();
        self.next_clip_id = id.saturating_add(1);
        id
    }

    /// 実在 id と衝突しない次の clip id (counter が遅れていても安全)。
    fn next_free_clip_id(&self) -> u32 {
        let max_used = self.all_clips().map(|c| c.id).max().unwrap_or(0);
        self.next_clip_id.max(1).max(max_used.saturating_add(1))
    }

    /// Re-assign stable ids to all clips inside the lane. Idempotent.
    /// v35 (r.md #87): `clips` と `session_clips` は同じ id 空間なので 1 回の走査で
    /// 採番する (`Track::ensure_clip_ids` と同契約 — 未採番と重複を採り直す冪等操作)。
    pub fn ensure_clip_ids(&mut self) {
        let mut next = self.next_clip_id.max(1);
        for clip in self.all_clips() {
            if clip.id != 0 {
                next = next.max(clip.id.saturating_add(1));
            }
        }
        let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for clip in self.all_clips_mut() {
            if clip.id == 0 || !seen.insert(clip.id) {
                clip.id = next;
                seen.insert(next);
                next = next.saturating_add(1);
            }
        }
        self.next_clip_id = next.max(1);
    }

    pub fn clip_index_by_id(&self, clip_id: u32) -> Option<usize> {
        self.clips.iter().position(|c| c.id == clip_id)
    }

    /// id で clip を引く。**アレンジの `clips` とセッションのセル両方**を探す
    /// ([`Track::clip_by_id`](crate::model::Track::clip_by_id) と同じ `all_clips` 契約 —
    /// 2 つは同じ id 空間なので曖昧にならない)。アレンジ側だけを見たいときは
    /// [`Self::clip_index_by_id`]。
    pub fn clip_by_id(&self, clip_id: u32) -> Option<&AutomationClip> {
        self.all_clips().find(|c| c.id == clip_id)
    }

    pub fn clip_by_id_mut(&mut self, clip_id: u32) -> Option<&mut AutomationClip> {
        self.all_clips_mut().find(|c| c.id == clip_id)
    }
}

/// One automation clip inside an `AutomationLane`. Same shape as `Clip`
/// (id / start / length / shared content via `content_id`) — the
/// payload variant just happens to be `ClipContent::Automation`. Two
/// `AutomationClip`s sharing a `content_id` are linked (REAPER pooled
/// MIDI / linked-clip pattern), mirroring MIDI/Audio clips.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, Encode, Decode)]
pub struct AutomationClip {
    /// Stable id within the owning lane. `0` is the sentinel —
    /// reassigned by `AutomationLane::ensure_clip_ids` on load.
    #[serde(default)]
    pub id: u32,
    /// **Legacy field**: v20+ は `Song.clip_content_names[content_id]` が
    /// SSoT。 `Clip.name` と同じく load 時に map へ drain される。
    /// 空なら serialize されない。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
    pub start_beat: f64,
    pub length_beats: f64,
    /// Reference into `Song.clip_contents`. `0` is the "未採番" sentinel
    /// (reassigned by `Song::ensure_clip_contents` on load). Multiple
    /// clips with the same `content_id` share their curve. The
    /// referenced `ClipContent` MUST be the `Automation` variant —
    /// loaders log a warning and treat foreign variants as empty.
    #[serde(default)]
    pub content_id: ContentId,
    /// v32: clip の左端が curve のどの拍に当たるか。意味・不変条件は
    /// [`Clip::content_offset_beats`](crate::model::Clip::content_offset_beats)
    /// と完全に同一 (`AutomationClip` は `Clip` と同形なので窓も対称)。
    #[serde(default, skip_serializing_if = "is_zero_f64")]
    pub content_offset_beats: f64,
    /// per-clip の色上書き (`docs/plan_track_clip_color.md` 「オートメーションクリップ」)。
    /// `None` = レーン識別色 (対象種別ごとの固定色) を継承、`Some(rgb)` = 明示上書き。
    /// 意味・伝播規則は [`Clip::color`](crate::model::Clip::color) と同一
    /// (SET は content 共有クリップ全体へ伝播、複製 / 分割は引き継ぐ)。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<[f32; 3]>,
}

impl AutomationClip {
    /// content-local 拍 0 が置かれる song-absolute 拍。
    /// 意味は [`Clip::content_origin_beat`](crate::model::Clip::content_origin_beat) と同じ。
    #[must_use]
    pub fn content_origin_beat(&self) -> f64 {
        self.start_beat - self.content_offset_beats
    }

    /// content-local 拍 → song-absolute 拍。
    #[must_use]
    pub fn content_to_song_beat(&self, content_beat: f64) -> f64 {
        self.content_origin_beat() + content_beat
    }

    /// song-absolute 拍 → content-local 拍。
    #[must_use]
    pub fn song_to_content_beat(&self, song_beat: f64) -> f64 {
        self.content_offset_beats + (song_beat - self.start_beat)
    }

    /// この clip が見せる content の窓 `[offset, offset + length)` (content-local 拍)。
    #[must_use]
    pub fn content_window(&self) -> (f64, f64) {
        (
            self.content_offset_beats,
            self.content_offset_beats + self.length_beats,
        )
    }

    /// `beat` (`start_beat` と同じ座標の拍) がこの clip の中か。終わりちょうどは次の clip のもの。
    #[inline]
    #[must_use]
    pub fn covers(&self, beat: f64) -> bool {
        self.length_beats > 0.0 && beat >= self.start_beat && beat < self.start_beat + self.length_beats
    }
}

// ---------------------------------------------------------------------------
// Stable address keys (gui_01 #028 §11.2 と 1:1 対応)
// ---------------------------------------------------------------------------
//
// 編集のイベント (`AppEvent::MoveAutomationPoints` / `DropAutomationClips` 等) と選択が使う、「どの track のどの lane の
// どの clip / point」を指すキー。どれも安定 id なので、並べ替えや undo を跨いでも同じものを指す。

/// Address of a regular (MIDI / Audio / Video / Image / Text) clip inside the
/// song: owning `Track::id` + `Clip::id`. Index 非依存なので track 並べ替え /
/// undo を跨いでも同じ clip を指す (= 選択 SSoT 用)。 フィールド名を
/// `track_id` / `clip_id` にしてあるのは、 index ベースの
/// `ClipRef { track, clip }` (daw_gui) と取り違えた誤用 (`key.track as usize`
/// で index 化する事故) を compile error で弾くため。 gui_01::ClipKey
/// (widget 層、 serde/bincode 無し) とは別物。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode,
)]
pub struct ClipKey {
    pub track_id: u32,
    pub clip_id: u32,
}

/// Address of an `AutomationLane` inside the song.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, Encode, Decode,
)]
pub struct AutomationLaneKey {
    pub track: u32,
    pub lane: u32,
}

/// Address of an `AutomationClip` (= one clip inside one lane).
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Encode, Decode,
)]
pub struct AutomationClipKey {
    pub track: u32,
    pub lane: u32,
    pub clip: u32,
}

impl AutomationClipKey {
    /// Drop the clip part to address the owning lane.
    #[inline]
    pub fn lane_key(self) -> AutomationLaneKey {
        AutomationLaneKey {
            track: self.track,
            lane: self.lane,
        }
    }
}

/// 点 1 つの住所。中身を共有しているクリップでは、どのクリップの上の点かも区別する。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct AutomationPointKey {
    pub clip: AutomationClipKey,
    /// [`AutomationPoint::id`]。
    pub point: u32,
}

impl crate::model::ClipWindow for AutomationClip {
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
}

impl super::Song {
    /// クリップと、その中身。
    #[must_use]
    pub fn automation_clip(&self, key: AutomationClipKey) -> Option<(&AutomationClip, &AutomationContent)> {
        let clip = self.automation_lane_by_key(key.track, key.lane)?.clip_by_id(key.clip)?;
        match self.clip_contents.get(&clip.content_id)? {
            ClipContent::Automation(content) => Some((clip, content)),
            _ => None,
        }
    }

    /// [`Self::automation_clip`] の中身の可変版。
    pub fn automation_content_mut(&mut self, key: AutomationClipKey) -> Option<&mut AutomationContent> {
        let id = self.automation_clip(key)?.0.content_id;
        match self.clip_contents.get_mut(&id)? {
            ClipContent::Automation(content) => Some(content),
            _ => None,
        }
    }

    /// 点と、それが乗っているクリップ。
    #[must_use]
    pub fn automation_point(&self, key: AutomationPointKey) -> Option<(&AutomationClip, &AutomationPoint)> {
        let (clip, content) = self.automation_clip(key.clip)?;
        Some((clip, content.points.get(content.index_of(key.point)?)?))
    }

    /// 中身 `id` の値を、目盛 `from` のレーンで見えていた高さのまま、目盛 `to` のレーンの値に書き換える。
    pub fn rescale_content(&mut self, id: ContentId, from: ParamRange, to: ParamRange) {
        if let Some(ClipContent::Automation(content)) = self.clip_contents.get_mut(&id) {
            for p in &mut content.points {
                p.value = to.settled(to.from_norm(from.to_norm(p.value)));
            }
        }
    }

    /// オートメーションクリップ `key` (アレンジ / セル) が中身を共有していれば、写しを持たせて独立させる
    /// ([`Song::unshare_clip`] のレーン版)。独立させたら `true`。
    pub fn unshare_automation_clip(&mut self, key: AutomationClipKey) -> bool {
        let clip = self.automation_lane_by_key(key.track, key.lane).and_then(|l| l.clip_by_id(key.clip));
        let Some(content_id) = clip.map(|c| c.content_id).filter(|id| self.clip_content_refcount(*id) >= 2) else {
            return false;
        };
        let own = self.fork_content(content_id);
        if let Some(clip) = self.automation_lane_by_key_mut(key.track, key.lane).and_then(|l| l.clip_by_id_mut(key.clip)) {
            clip.content_id = own;
        }
        true
    }
}

impl AutomationLane {
    /// クリップをレーンに置く**唯一の口** ([`Track::place_clip`](super::Track::place_clip) と同じ規則): 掛かるクリップを
    /// 上書きし、同じ id が居れば置き直し、`id == 0` なら採番する。返り値は確定した id。
    pub fn place_clip(&mut self, mut clip: AutomationClip) -> u32 {
        if clip.id == 0 {
            clip.id = self.alloc_clip_id();
        }
        let id = clip.id;
        self.clips.retain(|c| c.id != id);
        self.carve_clip_range(clip.start_beat, clip.start_beat + clip.length_beats, None);
        self.clips.push(clip);
        id
    }

    /// `[start, end)` に掛かる automation クリップを上書き規則で削り取る
    /// ([`crate::model::carve_range`] — アレンジのクリップと同じ 1 本の実装)。
    pub fn carve_clip_range(&mut self, start: f64, end: f64, except_clip_id: Option<u32>) -> bool {
        self.with_piece_ids(|clips, alloc| crate::model::carve_range(clips, start, end, except_clip_id, alloc))
    }

    /// 片の採番を渡して `edit` を回す。片の id は実在 id と衝突させない (`Track::with_piece_ids` と同じ規則)。
    fn with_piece_ids<R>(&mut self, edit: impl FnOnce(&mut Vec<AutomationClip>, &mut dyn FnMut() -> u32) -> R) -> R {
        self.next_clip_id = self.next_free_clip_id();
        crate::model::clip_window::with_piece_ids(&mut self.clips, &mut self.next_clip_id, edit).0
    }

    /// `[start, end)` を空けて `clips` を置く。範囲で写したものの置き方: クリップの無い所 (既定値で鳴る) も写しのうち。
    pub fn fill_range(&mut self, start: f64, end: f64, clips: Vec<AutomationClip>) {
        self.carve_clip_range(start, end, None);
        for clip in clips {
            self.place_clip(clip);
        }
    }

    /// `beat` をまたぐ automation クリップを 2 つに割る (**窓を割るだけ**)。
    ///
    /// automation の point は幅を持たないので content は切らない — 窓の外の point も
    /// 補間には効くので、境界に point を挿す必要も無い。
    pub fn split_at(&mut self, beat: f64) {
        use crate::model::ClipWindow;
        self.with_piece_ids(|clips, alloc| {
            let mut rights: Vec<AutomationClip> = Vec::new();
            for c in clips.iter_mut() {
                let (start, end) = (c.start_beat, c.start_beat + c.length_beats);
                if !crate::model::cuts_span(beat, start, end) {
                    continue;
                }
                if let Some(right) = c.piece(beat, end) {
                    rights.push(AutomationClip { id: alloc(), ..right });
                }
                c.trim_to(start, beat);
            }
            clips.extend(rights);
        });
    }

    /// 既存の重なりを解消する (読み込み時の移行、冪等)。並びの**先頭側**を残す — 重なった所で鳴っていたのは
    /// 先頭側なので ([`crate::automation::lane_value_over`])、聞こえ方は変わらない。
    pub fn resolve_clip_overlaps(&mut self) -> bool {
        self.with_piece_ids(|clips, alloc| {
            clips.reverse();
            let changed = crate::model::resolve_overlaps(clips, alloc);
            clips.reverse();
            changed
        })
    }
}
