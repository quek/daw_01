//! 統一クリップボード envelope。
//!
//! cut/copy/paste の全対象 (ノート / オートメーションの点 / オーディオイベント /
//! クリップ / トラック) を 1 つの型タグ付き envelope に入れ、OS クリップボードへ
//! JSON text として書く (`Ui::set_clipboard_text` / `Ui::take_clipboard_paste`)。
//! paste 側は trial-decode をやめ、`ClipboardPayload` の variant で分岐する。
//!
//! `source_project_id` は copy 元の `Song.project_id`、`source_session` は copy 元の文書の開き方
//! (`SongDoc::id_session`)。paste 時に **両方** が現在の文書と一致すれば (`AppData::paste_source`)
//! clip/track は **リンク共有** (content_id 流用、id の参照を保つ)、不一致なら inline payload から
//! **独立コピー** (新 content_id 採番、外の id は捨てる) する。project id だけでは足りない — 保存せずに
//! 閉じた / Revert した / Save As で分けた版は、同じ project id のまま採番が戻って同じ id が別の物を指す。
//!
//! 外部 (他アプリ / 改竄) clipboard text を信用しないため、deserialize 後に
//! 値域を sanitize する (NaN/Inf/範囲外を model に入れない)。

use common::model::MediaManifest;
use std::collections::HashMap;

use common::model::{
    AudioEvent, AutomationClip, AutomationContent, AutomationCurve, AutomationLaneKey, Clip, ClipChordBasis,
    ClipContent, ClipFade, ClipWindow, ContentId, Note, ParamRange, Song, TempoStop, Track,
};
use serde::{Deserialize, Serialize};

/// daw_01 clipboard を他アプリ text と区別するマーカー兼 format version。
/// 形式を破壊変更したら version を上げる (古い clipboard は magic 不一致で no-op)。
///
/// r.md #71 (プラグインのコピー / 移動) で `ClipboardPayload::Devices` を足したが
/// **version は据え置く**。 serde の externally-tagged enum に variant を足すと
/// 新 build が書いた clipboard を旧 build は deserialize できないが、
/// [`ClipboardEnvelope::from_json`] は `serde_json::from_str(..).ok()?` なので
/// **decode 失敗は `None` = 静かな no-op** に落ちる (magic 一致で誤爆はしない)。
/// version を上げると逆に「旧 build が書いた clipboard を新 build が読めない」を
/// 新規に作ってしまう。
pub const CLIPBOARD_MAGIC: &str = "daw_01.clipboard.v1";

/// r.md #71 (プラグインのコピー / 移動): 1 回のコピーで OS クリップボードへ載せる
/// blob の総量上限 (base64 前の生バイト)。
///
/// `PluginInstance.state` / `ara_archive` は `#[serde(with = "base64_opt")]` なので
/// **base64 テキストとして OS クリップボードへ流れる**。 サンプラー系の state は
/// 数十 MB になり得るが、 OS クリップボードはテキストの通り道であって、
/// そこを運ぶ場所ではない。 **超える分は運ばずに落とし、 status_message で何を
/// 落としたか明示する** — 黙って切ると「貼ったら音色が違う」の原因が見えなくなる。
/// 大きい state ごと運びたいときはドラッグ&ドロップ / 複製 (どちらもプロセス内で
/// `Arc` を clone するだけ) を使う。
pub const CLIPBOARD_BLOB_BUDGET: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClipboardEnvelope {
    pub magic: String,
    /// copy 元の `Song.project_id`。`source_session` と両方同一なら clip/track paste はリンク共有。
    pub source_project_id: u64,
    /// copy 元の文書の開き方 (`SongDoc::id_session`)。旧 JSON (欠けている) は 0 = どの開き方とも一致しない。
    #[serde(default)]
    pub source_session: u64,
    pub payload: ClipboardPayload,
    /// `payload` の content が参照する媒体 (音源 / 映像 / 画像) の写し (パスは絶対)。
    /// 別プロジェクトへ貼るとき `Song::import_media` で取り込む。`Time` は同じ曲にだけ貼るので空。旧 JSON との
    /// 互換のため serde default。
    #[serde(default, skip_serializing_if = "MediaManifest::is_empty")]
    pub media: MediaManifest,
    /// `ClipboardPayload::Clips` に付いてくるオートメーション。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub automation: Option<FollowingAutomation>,
}

/// 範囲のクリップと一緒に写したオートメーション。範囲の移動 / 複製と同じく、元のトラックへ貼ったときだけ付いていく
/// (別のトラックのレーンは別の対象のもので、対応付けようがない)。レーンが同じなので、値はそのまま運ぶ。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct FollowingAutomation {
    /// 写しの一番上の行 (`ClipCopy::track_offset == 0`) だったトラック。
    pub top_track: u32,
    /// 写した範囲の長さ。
    pub span_beats: f64,
    /// レーンごとの、範囲に詰めた片 (拍は範囲の先頭から)。
    pub lanes: Vec<(AutomationLaneKey, Vec<AutomationClip>)>,
    /// 片が見せている中身と、その名前。貼るときに元の中身が残っていなければ、これから作る。
    pub contents: HashMap<ContentId, (ClipContent, String)>,
}

impl FollowingAutomation {
    /// `lanes` = 範囲 `[start, end)` に詰めた片 (曲の拍)。片が無ければ `None`。
    #[must_use]
    pub fn of(
        song: &Song,
        top_track: u32,
        (start, end): (f64, f64),
        mut lanes: Vec<(AutomationLaneKey, Vec<AutomationClip>)>,
    ) -> Option<Self> {
        let mut contents = HashMap::new();
        for clip in lanes.iter_mut().flat_map(|(_, clips)| clips) {
            clip.start_beat -= start;
            if let Some(content) = song.clip_contents.get(&clip.content_id) {
                let name = song.clip_content_names.get(&clip.content_id).cloned().unwrap_or_default();
                contents.insert(clip.content_id, (content.clone(), name));
            }
        }
        (!lanes.is_empty()).then_some(Self { top_track, span_beats: end - start, lanes, contents })
    }

    /// 外部の clipboard から来た写しを使える値にする。
    #[must_use]
    pub fn sanitized(mut self) -> Option<Self> {
        self.lanes.iter_mut().for_each(|(_, clips)| clips.retain_mut(ClipWindow::sanitize));
        self.lanes.retain(|(_, clips)| !clips.is_empty());
        self.contents.values_mut().for_each(|(content, _)| sanitize_content(content));
        (self.span_beats.is_finite() && !self.lanes.is_empty()).then_some(self)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClipboardPayload {
    Notes(Vec<Note>),
    AutomationPoints(Vec<CopiedPoint>),
    AudioEvents(Vec<AudioEvent>),
    Clips(Vec<ClipCopy>),
    AutomationClips(Vec<AutomationClipCopy>),
    Tracks(TracksCopy),
    /// r.md #87 (クリップランチャー): ランチャーのセル。
    /// アレンジのクリップ (`Clips`) とは **貼り先の座標系が違う** ので別 variant に
    /// する — アレンジは (トラック, 拍)、ランチャーは (行, 列) で、同じ payload に
    /// 押し込むと「拍」に列番号を入れる類の嘘が要る。
    LauncherCells(Vec<LauncherCellCopy>),
    /// r.md #71 (プラグインのコピー / 移動): チェーンから選んだプラグイン。
    Devices(Vec<DeviceCopy>),
    /// 全トラック縦断の **時間ごと** の写し (`docs/plan_time_ops.md`)。
    /// `Clips` (選んだ行だけ、貼り先はポインタ下) と違い、貼り先は範囲選択の先頭で、
    /// 貼るときに `span_beats` の時間を差し込んでから元のトラック / レーンへ戻す。
    Time(Box<common::model::TimeRangeCopy>),
    /// r.md #157: コードトラックの箱。位置は最も早い箱を 0 とした相対、id は 0 (貼るときに振る)。
    Chords(Vec<common::model::ChordEvent>),
}

impl ClipboardPayload {
    /// payload が運ぶ content (媒体の写しを組むため)。`Time` は同じ曲にだけ
    /// 貼るので空。
    #[must_use]
    pub fn clip_contents(&self) -> Vec<&ClipContent> {
        match self {
            ClipboardPayload::Clips(c) => c.iter().map(|cc| &cc.content).collect(),
            ClipboardPayload::Tracks(t) => {
                t.tracks.iter().flat_map(|tc| tc.contents.iter().map(|ce| &ce.content)).collect()
            }
            ClipboardPayload::LauncherCells(cells) => cells
                .iter()
                .filter_map(|c| match &c.cell {
                    LauncherCellPayload::Track(cc) => Some(&cc.content),
                    LauncherCellPayload::Lane(_) => None,
                })
                .collect(),
            ClipboardPayload::Notes(_)
            | ClipboardPayload::AutomationPoints(_)
            | ClipboardPayload::AudioEvents(_)
            | ClipboardPayload::AutomationClips(_)
            | ClipboardPayload::Devices(_)
            | ClipboardPayload::Chords(_)
            | ClipboardPayload::Time(_) => Vec::new(),
        }
    }

    /// payload が使う素材の写し。`song` = 写し元、`project_dir` = そのフォルダ (パスを絶対にする)。
    #[must_use]
    pub fn media_manifest(&self, song: &common::model::Song, project_dir: Option<&std::path::Path>) -> MediaManifest {
        let mut media = song.media_manifest_with(self.clip_contents(), self.mouth_images());
        media.absolutize(project_dir);
        media
    }

    /// payload が content を経由せずに指す画像 (トラックの口パクの割り当て)。
    fn mouth_images(&self) -> Vec<common::model::ImageSourceId> {
        let ClipboardPayload::Tracks(t) = self else { return Vec::new() };
        let maps = t.tracks.iter().filter_map(|tc| tc.track.mouth_map.as_ref());
        maps.flat_map(common::model::MouthMap::all_ids).filter(|id| *id != 0).collect()
    }

    /// payload が運ぶ audio event の全部 (写した take の Melodyne の編集を取っておくため)。
    #[must_use]
    pub fn audio_events(&self) -> Vec<&AudioEvent> {
        fn from_contents(contents: Vec<&ClipContent>) -> Vec<&AudioEvent> {
            contents.into_iter().filter_map(ClipContent::audio_events).flatten().collect()
        }
        match self {
            ClipboardPayload::AudioEvents(events) => events.iter().collect(),
            ClipboardPayload::Time(copy) => from_contents(copy.contents.values().map(|(c, _)| c).collect()),
            _ => from_contents(self.clip_contents()),
        }
    }
}

/// セル群をアレンジのクリップに写す: 行 = 相対行、同じ行のセルは左の列から順に
/// 長さぶん右へ並べる (重ねない)。オートメーションレーンのセルは落とす。
pub fn clips_from_cells(cells: &[LauncherCellCopy]) -> Vec<ClipCopy> {
    let mut order: Vec<usize> = (0..cells.len()).collect();
    order.sort_by_key(|&i| (cells[i].row_offset, cells[i].scene_offset));
    let mut out = Vec::new();
    let mut prev_row: Option<i64> = None;
    let mut next_beat = 0.0_f64;
    for i in order {
        let LauncherCellPayload::Track(cc) = &cells[i].cell else { continue };
        if prev_row != Some(cells[i].row_offset) {
            prev_row = Some(cells[i].row_offset);
            next_beat = 0.0;
        }
        let mut c = ClipCopy::clone(cc);
        c.track_offset = cells[i].row_offset;
        c.start_beat = next_beat;
        next_beat += c.length_beats.max(0.0);
        out.push(c);
    }
    out
}

/// アレンジのクリップ群をセルの並びに写す: 行 = 元のトラック相対、列 = 同じトラック内の
/// 開始拍順 (左から 0, 1, 2, ...)。ローンチ設定は既定。
/// 行の無い余白へ落としたときの、各クリップの **新しいトラックの並び順**
/// (`docs/plan_project_tabs.md` §5.6)。
///
/// `track_offset` の相異なる値を昇順に並べた順位。**間の空き行は詰める** —
/// 運んできた 2 本が元のタブで離れていても、作るのは 2 本だけで、間に空の
/// トラックは作らない (ユーザーが頼んでいないものを残さない)。
///
/// ゴースト (`widgets::arrangement::xfer_ghost`) と着地 (`view::capture_drop`) が
/// この 1 本を共有する — 別々に数えると見えている行と落ちる行がずれる。
#[must_use]
pub fn dense_row_ranks(clips: &[ClipCopy]) -> Vec<usize> {
    let mut rows: Vec<i64> = clips.iter().map(|c| c.track_offset).collect();
    rows.sort_unstable();
    rows.dedup();
    clips
        .iter()
        .map(|c| rows.iter().position(|r| *r == c.track_offset).unwrap_or(0))
        .collect()
}

pub fn cells_from_clips(clips: &[ClipCopy]) -> Vec<LauncherCellCopy> {
    let mut order: Vec<usize> = (0..clips.len()).collect();
    order.sort_by(|&a, &b| {
        (clips[a].track_offset, clips[a].start_beat)
            .partial_cmp(&(clips[b].track_offset, clips[b].start_beat))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut out = Vec::with_capacity(clips.len());
    let mut prev_row: Option<i64> = None;
    let mut col: i64 = 0;
    for i in order {
        let c = &clips[i];
        if prev_row == Some(c.track_offset) {
            col += 1;
        } else {
            col = 0;
            prev_row = Some(c.track_offset);
        }
        out.push(LauncherCellCopy {
            row_offset: c.track_offset,
            scene_offset: col,
            cell: LauncherCellPayload::Track(Box::new(c.clone())),
            launch: common::model::LaunchSettings::default(),
        });
    }
    out
}

/// 正規化済み device。`order` は選択群内の相対順 (上から 0,1,2...) で、貼り付けで
/// 相対順を保つ。`device.id` は読み込むときに **0 に落とす** (貼り先で必ず新採番する)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DeviceCopy {
    pub order: usize,
    /// コピー元の所属トラック。貼り付け先が同じなら ARA アーカイブを引き継ぐ
    /// (別トラックなら捨てて解析し直す — persistent id (`common::ara_ids`) が
    /// 元トラックのクリップの content を指すため)。
    pub source_track: u32,
    /// plugin か Parallel (中身ごと)。 r.md #110。
    pub device: common::model::Device,
}

/// コピーしたオートメーションの点。`time_beat` は選択群の最早を 0 とした相対拍。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CopiedPoint {
    pub time_beat: f64,
    /// コピー元のレーンでの高さ (0..=1、[`ParamRange::height`])。貼り付け先のレーンの目盛で値に戻す。
    ///
    /// v56 より前の `value_norm` とは、音量とグループの X / Y の目盛が違う (同じ数でも別の値を指す)。
    pub height: f64,
    pub curve: AutomationCurve,
}

/// 正規化済みクリップ。`track_offset` は選択群の最上段トラックを 0 とした相対
/// トラック index、`start_beat` は最早クリップ start を 0 とした相対拍。
/// `content` は cross-project 独立復元用に inline、`content_id` は同一プロジェクト
/// リンク共有用。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ClipCopy {
    pub track_offset: i64,
    pub start_beat: f64,
    pub length_beats: f64,
    pub color: Option<[f32; 3]>,
    // `auto_lipsync` (口パクの自動生成 clip か) は **運ばない**。 clipboard は
    // ユーザーが明示的に置き直す内容を運ぶものなので、 paste した clip は
    // 派生データではなくユーザーの持ち物になる。 運んでしまうと口 track に
    // auto clip が 2 本並び、「高々 1 本」 (r.md #17) の不変条件が壊れて
    // **開くたびに畳み直し = `*`** が付いた (r.md #9)。
    /// clip-level mute。 paste 先 clip へ引き継ぐ。 旧 clipboard JSON
    /// との互換のため serde default (`false`)。
    #[serde(default)]
    pub muted: bool,
    /// source プロジェクトでの content_id (同一プロジェクト paste でリンク共有)。
    pub content_id: ContentId,
    /// r.md #44: clip が content のどこを見せていたか (`Clip::content_offset_beats`)。
    /// これを運ばないと、左端を trim した clip を copy&paste しただけで窓が先頭へ
    /// 戻ってしまう。旧 clipboard JSON との互換のため serde default (`0.0`)。
    #[serde(default)]
    pub content_offset_beats: f64,
    /// content payload (別プロジェクト paste で独立復元)。
    pub content: ClipContent,
    /// 共有名 (`Song.clip_content_names` 由来)。
    pub name: Option<String>,
    /// per-clip VOICEVOX 声。 paste 先 clip へ引き継ぐ。 旧 clipboard
    /// JSON との互換のため serde default (0 / 空)。
    #[serde(default)]
    pub speaker_id: u32,
    #[serde(default)]
    pub singer_name: String,
    #[serde(default)]
    pub style_name: String,
    /// (talk) per-clip 読み上げスケール。 paste 先 clip へ引き継ぐ。 旧 clipboard
    /// JSON との互換のため serde default (`None`)。
    #[serde(default)]
    pub talk: Option<common::model::TalkParams>,
    /// r.md #159: 素材の置いた時点のコードの記録 (`Clip::chord_basis`、箱の系統と組)。貼るときの規則は
    /// [`ClipChordBasis::pasted`] (同じ id 空間なら運ぶ。note id / take は content の写しで保たれる)。旧 clipboard
    /// JSON との互換のため serde default (空)。
    #[serde(default)]
    pub chord_basis: ClipChordBasis,
    /// 字幕クリップの fade と、読み上げない続きの片か (`Clip::fade` / `Clip::continuation`)。
    #[serde(default)]
    pub fade: ClipFade,
    #[serde(default)]
    pub continuation: bool,
    /// テンポで止まったクリップの記録 (`Clip::tempo_stop`)。
    #[serde(default)]
    pub tempo_stop: Option<TempoStop>,
}

impl ClipCopy {
    /// クリップ `clip` の写し (content は `content`、共有名は `name`)。位置 (`track_offset` / `start_beat`) は
    /// 呼び出し側が選択群の基準から決める。clipboard へ載せる口はここだけ (載せるフィールドを経路ごとに写さない)。
    #[must_use]
    pub fn of(clip: &Clip, content: ClipContent, name: Option<String>, track_offset: i64, start_beat: f64) -> Self {
        Self {
            track_offset,
            start_beat,
            length_beats: clip.length_beats,
            color: clip.color,
            muted: clip.muted,
            content_id: clip.content_id,
            // r.md #44: trim で決まった「content のどこを見せるか」も運ぶ。
            content_offset_beats: clip.content_offset_beats,
            content,
            name,
            speaker_id: clip.speaker_id,
            singer_name: clip.singer_name.clone(),
            style_name: clip.style_name.clone(),
            talk: clip.talk,
            chord_basis: clip.chord_basis.clone(),
            fade: clip.fade,
            continuation: clip.continuation,
            tempo_stop: clip.tempo_stop,
        }
    }

    /// 貼るクリップ (id は 0 = 置く側が採番、content は `content_id`)。clipboard から戻す口はここだけ。
    /// `same_project` (同じ id 空間、`AppData::paste_source`) でなければコードの記録を捨てる ([`Self::chord_basis`])。
    #[must_use]
    pub fn to_clip(&self, start_beat: f64, content_id: ContentId, same_project: bool) -> Clip {
        Clip {
            id: 0,
            start_beat,
            length_beats: self.length_beats,
            content_id,
            content_offset_beats: self.content_offset_beats,
            // 新規クリップにクロスフェードの張り出しは無い。
            xfade_lead_beats: 0.0,
            xfade_tail_beats: 0.0,
            color: self.color,
            // paste した clip は派生データではなくユーザーの持ち物 (`auto_lipsync` は運ばない — 上の doc)。
            auto_lipsync: false,
            lipsync_gen: 0,
            muted: self.muted,
            speaker_id: self.speaker_id,
            singer_name: self.singer_name.clone(),
            style_name: self.style_name.clone(),
            talk: self.talk,
            chord_basis: self.chord_basis.clone().pasted(same_project),
            fade: self.fade,
            continuation: self.continuation,
            tempo_stop: self.tempo_stop,
        }
    }
}

/// 正規化済みオートメーションクリップ (= lane 内の 1 curve clip)。`lane_offset` は写した一番上のレーンから
/// 何本下か、`start_beat` は選択群の最早クリップ start を 0 とした相対拍、`length_beats` は clip 長。`points` は
/// **中身の拍 + target 非依存 normalized 値** (`CopiedPoint` を流用、 paste 先 lane の
/// `norm_to_plain` で復元) なので、 異なる target の lane に貼っても curve の形を保てる
/// (= automation point copy と同じ Bitwig 流)。
///
/// `source_content_id` は copy 元の `content_id`。 同一 content を共有していた linked clip
/// 群を **paste 後も互いにリンク** させる dedup キーとしてのみ使う (= song の content を
/// そのまま流用はしない。 automation 値は target 依存なので、 リンク復元は常に inline
/// `points` から独立採番する)。 これは MIDI clip paste (`ClipCopy`) が同一プロジェクトで
/// content_id を流用してソースとリンクするのと異なり、 REAPER / Ableton の envelope
/// copy 同様「コピー元から切り離した独立コピー」 を作る方針。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationClipCopy {
    #[serde(default)]
    pub lane_offset: usize,
    /// 写した元のレーン (ランチャーのセルの写しでは `None`)。
    #[serde(default)]
    pub source_lane: Option<AutomationLaneKey>,
    pub start_beat: f64,
    pub length_beats: f64,
    /// copy 元 content_id (linked group の内部リンク保持用 dedup キー)。
    pub source_content_id: ContentId,
    /// 中身の拍 + normalized 値の curve 点列 (窓の外の点も運ぶ。空 = default_value 引きずりの空 clip)。
    pub points: Vec<CopiedPoint>,
    /// 窓の左端が中身のどの拍か (`AutomationClip::content_offset_beats`)。旧 clipboard JSON は窓の拍で点を運んで
    /// いたので、無ければ 0。
    #[serde(default)]
    pub content_offset_beats: f64,
    /// 共有名 (`Song.clip_content_names` 由来)。
    pub name: Option<String>,
    /// per-clip 色上書き (`AutomationClip::color`)。paste 先へ引き継ぐ。
    /// 旧 clipboard JSON との互換のため serde default (`None`)。
    #[serde(default)]
    pub color: Option<[f32; 3]>,
}

impl AutomationClipCopy {
    /// レーンのクリップ (アレンジ / セル) の写し。値は目盛 `scale` の上の高さで運ぶ。
    pub fn of(song: &Song, clip: &AutomationClip, scale: ParamRange, start_beat: f64) -> Self {
        let points = song.clip_contents.get(&clip.content_id).and_then(ClipContent::automation_points).unwrap_or_default();
        let copied = |p: &common::model::AutomationPoint| CopiedPoint {
            time_beat: p.time_beat,
            height: scale.height(p.value),
            curve: p.curve,
        };
        Self {
            lane_offset: 0,
            source_lane: None,
            start_beat,
            length_beats: clip.length_beats,
            source_content_id: clip.content_id,
            points: points.iter().map(copied).collect(),
            content_offset_beats: clip.content_offset_beats,
            name: song.clip_content_names.get(&clip.content_id).cloned(),
            color: clip.color,
        }
    }

    /// 目盛 `scale` のレーンで使う中身を、名前ごと `song` へ登録する。
    pub fn add_content(&self, song: &mut Song, scale: ParamRange) -> ContentId {
        let plain = |p: &CopiedPoint| (p.time_beat, scale.value_at_height(p.height), p.curve);
        let content = AutomationContent::from_points(self.points.iter().map(plain));
        song.alloc_content(ClipContent::Automation(content), self.name.clone().unwrap_or_default())
    }

    /// `content_id` を見せる新しいクリップ (id は置く側が採番する)。
    pub fn to_clip(&self, start_beat: f64, content_id: ContentId) -> AutomationClip {
        AutomationClip {
            start_beat,
            length_beats: self.length_beats,
            content_id,
            content_offset_beats: self.content_offset_beats,
            color: self.color,
            ..AutomationClip::default()
        }
    }
}

/// r.md #87: ランチャーのセル 1 つ。位置は **選択群の左上を (0, 0) とした相対
/// (行, 列)** で運ぶ (貼り先はポインタ下のセル)。中身はアレンジのクリップと
/// 同じ [`ClipCopy`] / [`AutomationClipCopy`] をそのまま使う — セルは
/// 「アレンジと同じ中身を別の入れ物に置いたもの」 なので、正規化の規則を
/// 二重に持たない。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LauncherCellCopy {
    /// 選択群の最上段行を 0 とした相対行 index。
    pub row_offset: i64,
    /// 選択群の最左列を 0 とした相対列 index。
    pub scene_offset: i64,
    pub cell: LauncherCellPayload,
    /// セルのローンチ設定 (量子化 / モード / ループ / レガート / フォロー)。
    pub launch: common::model::LaunchSettings,
}

/// [`LauncherCellCopy`] の中身。トラック行のセルとオートメーションレーン行の
/// セルで型が違う (それぞれ `Clip` / `AutomationClip`)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum LauncherCellPayload {
    Track(Box<ClipCopy>),
    Lane(AutomationClipCopy),
}

/// r.md #87: トラックまるごとのコピー 1 回ぶん。`tracks` に加えて **コピー元の
/// 列の並び** (`scenes`) を運ぶ。
///
/// `Track::session_clips` の `scene_id` は **プロジェクトごとの id 空間**
/// (設計正本 §1.1 の「Scene は Song 内で安定 id」) なので、別プロジェクトへ
/// そのまま持ち込むと意味の違う列を指す。貼り先の列を決められるのは
/// 「元で何列目だったか」だけなので、id → 表示 index を解く表をコピー側で
/// 1 度だけ載せる (トラックごとに持たせると同じ表が N 本に複製される)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TracksCopy {
    pub tracks: Vec<TrackCopy>,
    /// コピー元 `Song.scenes` の id を **表示順**に並べたもの。`0` は
    /// 「解けない列」の sentinel ([`sanitize_tracks`] が重複を潰すのに使う)。
    #[serde(default)]
    pub scenes: Vec<u32>,
    /// `tracks` に帰属するモジュレーター (`Song.mod_sources` の写し)。別プロジェクトへ貼るときだけ使う
    /// (同じプロジェクトでは元のモジュレーターを指したまま)。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mod_sources: Vec<common::model::ModSource>,
}

/// 正規化済みトラックまるごと。`track` は raw (旧 legacy field は skip_serializing で
/// 落ちる)。`order` は選択群内の相対順 (上から 0,1,2...) で、paste で相対順を保つ。
/// `contents` は track の clips / automation lanes / **ランチャーのセル** が参照する
/// content payload を cross-project 独立復元のため同梱する
/// (数え上げは `Track::all_clips` / `AutomationLane::all_clips` を通すこと)。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackCopy {
    pub order: usize,
    pub track: Track,
    pub contents: Vec<ContentEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ContentEntry {
    pub content_id: ContentId,
    pub content: ClipContent,
    pub name: Option<String>,
}

impl ClipboardEnvelope {
    /// copy 元の `(Song.project_id, SongDoc::id_session)` (貼る側は `AppData::paste_source` で同じ id 空間かを決める)。
    #[must_use]
    pub fn source(&self) -> (u64, u64) {
        (self.source_project_id, self.source_session)
    }

    /// `source` = copy 元の `(Song.project_id, SongDoc::id_session)` (`AppData::clipboard_source`)。
    pub fn new(source: (u64, u64), payload: ClipboardPayload) -> Self {
        let (source_project_id, source_session) = source;
        Self {
            magic: CLIPBOARD_MAGIC.to_string(),
            source_project_id,
            source_session,
            payload,
            media: MediaManifest::default(),
            automation: None,
        }
    }

    /// 媒体の写しを載せる (`AppData::envelope_with_media` が呼ぶ)。
    #[must_use]
    pub fn with_media(mut self, media: MediaManifest) -> Self {
        self.media = media;
        self
    }

    /// envelope を JSON 文字列へ。OS clipboard に書く。
    pub fn to_json(&self) -> Option<String> {
        serde_json::to_string(self).ok()
    }

    /// OS clipboard から取った text を envelope として decode。magic 不一致 /
    /// decode 失敗 (= 他アプリの text) は `None` で no-op。
    ///
    /// r.md #129 (§6.6): 版は上げない方針 (上の [`CLIPBOARD_MAGIC`] の doc) なので、旧ビルドで
    /// コピーしたトラック (`Track.strip` / `TrackBuiltin(Strip*)` のレーン) がそのまま来る。型へ
    /// decode する前に JSON のまま組み込み native へ移す — 移さないと strip の設定が黙って消えるか、
    /// 旧 target のレーンで decode に失敗して貼り付けが no-op になる。移行はプロジェクトの load と
    /// 同じ関数 (`common::project::migrate_strips_in_track_value`、新形式のトラックには何もしない)。
    /// v54 までの字幕 (1 クリップに何枚でも) は移さない = 貼り付けが no-op になる (元の曲は開けば移る)。
    ///
    /// v56 より前のビルドでコピーしたオートメーションの点と曲線、MSEG も同じ (直すには元のレーンの目盛が要る。
    /// [`CopiedPoint::height`])。
    pub fn from_json(text: &str) -> Option<Self> {
        let mut value: serde_json::Value = serde_json::from_str(text).ok()?;
        if value.get("magic").and_then(serde_json::Value::as_str) != Some(CLIPBOARD_MAGIC) {
            return None;
        }
        migrate_legacy_tracks(&mut value);
        let params = legacy_device_params(&value);
        let mut envelope: Self = serde_json::from_value(value).ok()?;
        if let ClipboardPayload::Devices(copy) = &mut envelope.payload {
            for (device, params) in copy.iter_mut().zip(params) {
                put_legacy_params(&mut device.device, &params);
            }
        }
        Some(envelope)
    }
}

/// `Tracks` payload の各トラックの旧 strip を組み込み native へ移す (§6.6)。組み込みに振る id は
/// payload 内のどの `id` よりも大きい値から (貼り付けで振り直すまでの間、payload の中で衝突しない)。
fn migrate_legacy_tracks(envelope: &mut serde_json::Value) {
    let Some(tracks) = envelope.pointer_mut("/payload/Tracks/tracks").and_then(serde_json::Value::as_array_mut) else {
        return;
    };
    let mut next_id = tracks.iter().map(max_id_in).max().unwrap_or(0).saturating_add(1);
    for copy in tracks {
        if let Some(track) = copy.get_mut("track") {
            common::project::migrate_strips_in_track_value(track, &mut next_id);
        }
    }
}

/// 旧ビルド (v53 まで) の `DeviceCopy.params` の 1 件: 内蔵シンセ / 映像効果のつまみの値。
#[derive(Deserialize)]
struct LegacyParam {
    /// 運ぶ device の中で何番目の plugin か (`common::model::plugins` の順)。
    plugin: usize,
    param_id: u32,
    value: f64,
}

/// `Devices` payload の device ごとの旧 `params` (無ければ空)。
fn legacy_device_params(envelope: &serde_json::Value) -> Vec<Vec<LegacyParam>> {
    let devices = envelope.pointer("/payload/Devices").and_then(serde_json::Value::as_array);
    let params = |d: &serde_json::Value| d.get("params").and_then(|p| Vec::deserialize(p).ok()).unwrap_or_default();
    devices.into_iter().flatten().map(params).collect()
}

/// 旧 `params` を plugin 自身の値へ移す (表に無い id と範囲外の値は [`sanitize_devices`] が直す)。
fn put_legacy_params(device: &mut common::model::Device, params: &[LegacyParam]) {
    let mut at = 0;
    common::model::for_each_plugin_mut(std::slice::from_mut(device), &mut |p| {
        p.param_values.extend(params.iter().filter(|c| c.plugin == at).map(|c| (c.param_id, c.value)));
        at += 1;
    });
}

/// JSON の木にある `id` フィールドの最大値 (種類を問わない上界)。
fn max_id_in(v: &serde_json::Value) -> u64 {
    match v {
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, child)| if k == "id" { child.as_u64().unwrap_or(0) } else { max_id_in(child) })
            .max()
            .unwrap_or(0),
        serde_json::Value::Array(items) => items.iter().map(max_id_in).max().unwrap_or(0),
        _ => 0,
    }
}

/// 外部 clipboard 由来の `Note` 群を sanitize (pitch 0..=127 / velocity 1..=127 / 発音確率 0..=100 /
/// start・duration が非有限のものと、長さ 0 以下は破棄)。負の start は正当 (左端を外へ伸ばしたクリップの中身)。
pub fn sanitize_notes(notes: Vec<Note>) -> Vec<Note> {
    notes
        .into_iter()
        .filter_map(|mut n| {
            if !n.start_beat.is_finite()
                || !n.duration_beats.is_finite()
                || n.duration_beats <= 0.0
            {
                return None;
            }
            n.pitch = n.pitch.min(127);
            n.velocity = n.velocity.clamp(1, 127);
            n.probability = n.probability.min(common::model::FULL_NOTE_PROBABILITY);
            Some(n)
        })
        .collect()
}

/// 外部 clipboard 由来の `AudioEvent` 群を sanitize (start / length 非有限と長さ 0 以下を破棄、
/// 負の start はクリップの左端を外へ伸ばした中身にあるので通す、source frame の前後関係・各 gain/pan/pitch を clamp)。
pub fn sanitize_audio_events(events: Vec<AudioEvent>) -> Vec<AudioEvent> {
    events
        .into_iter()
        .filter_map(|mut e| {
            if !e.event_start_in_clip_beats.is_finite()
                || !e.event_length_beats.is_finite()
                || e.event_length_beats <= 0.0
            {
                return None;
            }
            if e.source_end_frames < e.source_start_frames {
                return None;
            }
            if !e.gain_db.is_finite() {
                e.gain_db = 0.0;
            }
            e.gain_db = e.gain_db.clamp(-60.0, 24.0);
            e.pan = if e.pan.is_finite() { e.pan.clamp(-1.0, 1.0) } else { 0.0 };
            // 範囲は setter / inspector と同じ定数を引く (r.md #40 以前は
            // setter ±96 / ここ ±48 と割れていて、コピー&ペーストするだけで
            // ピッチが静かに切られていた)。
            e.pitch_semitones = common::model::clamp_semitones(
                e.pitch_semitones,
                common::model::PITCH_SEMITONES_LIMIT,
            );
            e.formant_semitones = common::model::clamp_semitones(
                e.formant_semitones,
                common::model::FORMANT_SEMITONES_LIMIT,
            );
            e.fade_in_beats = if e.fade_in_beats.is_finite() {
                e.fade_in_beats.max(0.0)
            } else {
                0.0
            };
            e.fade_out_beats = if e.fade_out_beats.is_finite() {
                e.fade_out_beats.max(0.0)
            } else {
                0.0
            };
            // 窓 (take の頭 / 尻) と fade ランプの張り出しも、非有限・負は分割していない event の 0 へ。
            for beats in [
                &mut e.take_head_beats,
                &mut e.take_tail_beats,
                &mut e.fade_in_lead_beats,
                &mut e.fade_out_trail_beats,
            ] {
                *beats = if beats.is_finite() { beats.max(0.0) } else { 0.0 };
            }
            Some(e)
        })
        .collect()
}

/// 外部 clipboard 由来の `CopiedPoint` 群を sanitize (非有限を破棄、高さを 0..=1 に clamp、時間順に並べる)。
/// 負の拍は正当 (左端を外へ伸ばしたクリップの中身)。
pub fn sanitize_points(points: Vec<CopiedPoint>) -> Vec<CopiedPoint> {
    let finite = points.into_iter().filter(|p| p.time_beat.is_finite() && p.height.is_finite());
    let mut points: Vec<CopiedPoint> =
        finite.map(|p| CopiedPoint { height: p.height.clamp(0.0, 1.0), ..p }).collect();
    points.sort_by(|a, b| a.time_beat.total_cmp(&b.time_beat));
    points
}

/// `ClipContent` 内部の値域 sanitize。Midi notes / Audio events / Automation points を
/// 既存 sanitizer や finite チェックで掃除し、字幕は描ける値にする。Video/Image は触らない。
pub fn sanitize_content(content: &mut ClipContent) {
    match content {
        ClipContent::Midi(m) => {
            let notes = std::mem::take(&mut m.notes);
            m.notes = sanitize_notes(notes);
        }
        ClipContent::Audio(a) => {
            let events = std::mem::take(&mut a.events);
            a.events = sanitize_audio_events(events);
        }
        ClipContent::Automation(a) => {
            // automation point は plain value (target 依存で値域不明) なので clamp せず、
            // 非有限な time / value を持つ点だけ落とす。
            a.points.retain(|p| p.time_beat.is_finite() && p.value.is_finite());
            common::model::sort_automation_points(&mut a.points);
        }
        ClipContent::Text(t) => t.sanitize(),
        ClipContent::Video(_) | ClipContent::Image(_) => {}
    }
}

/// 外部 clipboard 由来の `ClipCopy` 群を sanitize。length_beats が非有限/<=0 のものは
/// 破棄、start_beat 非有限は 0、content 内部も sanitize する。
pub fn sanitize_clips(clips: Vec<ClipCopy>) -> Vec<ClipCopy> {
    clips
        .into_iter()
        .filter_map(|mut c| {
            if !c.length_beats.is_finite() || c.length_beats <= 0.0 {
                return None;
            }
            if !c.start_beat.is_finite() {
                c.start_beat = 0.0;
            }
            // 窓 offset は負も正当 (左端を外へ伸ばした clip) だが、非有限は先頭扱い。
            if !c.content_offset_beats.is_finite() {
                c.content_offset_beats = 0.0;
            }
            c.fade.sanitize();
            c.tempo_stop = c.tempo_stop.and_then(TempoStop::sanitized);
            sanitize_content(&mut c.content);
            Some(c)
        })
        .collect()
}

/// 外部 clipboard 由来の `AutomationClipCopy` 群を sanitize。length_beats が非有限/<=0 の
/// ものは破棄、start_beat 非有限は 0、各 curve 点は `sanitize_points` (time 非有限を破棄 +
/// 高さを 0..=1 clamp) で掃除する。
pub fn sanitize_automation_clips(clips: Vec<AutomationClipCopy>) -> Vec<AutomationClipCopy> {
    clips
        .into_iter()
        .filter_map(|mut c| {
            if !c.length_beats.is_finite() || c.length_beats <= 0.0 {
                return None;
            }
            if !c.start_beat.is_finite() {
                c.start_beat = 0.0;
            }
            if !c.content_offset_beats.is_finite() {
                c.content_offset_beats = 0.0;
            }
            c.points = sanitize_points(std::mem::take(&mut c.points));
            Some(c)
        })
        .collect()
}

/// 貼り付けの相対座標の上限 (行 / 列とも)。
const MAX_PASTE_OFFSET: i64 = 256;

/// r.md #87: 外部 clipboard 由来の `LauncherCellCopy` 群を sanitize。
/// 中身の検証は [`sanitize_clips`] / [`sanitize_automation_clips`] に委譲し
/// (規則を二重に持たない)、ここは **セル固有の 2 点**だけを見る:
/// 相対位置が現実的な範囲か、フォローアクションの値域が壊れていないか。
#[must_use]
pub fn sanitize_launcher_cells(cells: Vec<LauncherCellCopy>) -> Vec<LauncherCellCopy> {
    cells
        .into_iter()
        .filter_map(|mut c| {
            // 相対位置は選択群の広がりぶんしか出ない。桁違いの値は改竄なので捨てる
            // (`ensure_scene_at` に巨大 index を渡すと列を大量生成してしまう)。
            // 相対座標の上限。外部由来の JSON で数千列が生えるのを防ぐ
            // (現実の選択でこの値を超えることはない)。
            if !(0..MAX_PASTE_OFFSET).contains(&c.row_offset)
                || !(0..MAX_PASTE_OFFSET).contains(&c.scene_offset)
            {
                return None;
            }
            sanitize_launch(&mut c.launch);
            c.cell = match c.cell {
                LauncherCellPayload::Track(cc) => {
                    LauncherCellPayload::Track(Box::new(sanitize_clips(vec![*cc]).pop()?))
                }
                LauncherCellPayload::Lane(ac) => {
                    LauncherCellPayload::Lane(sanitize_automation_clips(vec![ac]).pop()?)
                }
            };
            Some(c)
        })
        .collect()
}

/// [`common::model::LaunchSettings`] の値域を正す。セル単体の貼り付け
/// ([`sanitize_launcher_cells`]) とトラックまるごとの貼り付け ([`sanitize_tracks`]) が
/// **同じ規則**を見るように 1 本にする (片方だけ直すと、同じ壊れた JSON でも
/// どちらの経路で入ったかで結果が変わる)。
pub fn sanitize_launch(launch: &mut common::model::LaunchSettings) {
    launch.follow.sanitize();
}

/// セルの窓と発火設定を正す。長さが使えなければ `false` (捨てる — セルの長さは **そのまま engine のループ長**になるので、
/// NaN / 0 長を素通しすると「撃った瞬間に固まる行」を外部 JSON から作れてしまう)。
fn sanitize_cell(clip: &mut impl ClipWindow, launch: &mut common::model::LaunchSettings) -> bool {
    let kept = clip.sanitize();
    // セルは「撃った瞬間」が原点 (`SessionClip::clip` の契約)。
    clip.set_window_start(0.0);
    sanitize_launch(launch);
    kept
}

/// 外部 clipboard 由来の [`TracksCopy`] を sanitize。各 clip / automation lane clip /
/// **ランチャーのセル** の length_beats を検証 (不正は破棄)、窓を正し、volume/pan を
/// clamp、content payload を sanitize する。
pub fn sanitize_tracks(mut payload: TracksCopy) -> TracksCopy {
    // 列の並びは貼り先で `Song::ensure_scene_at` に渡す index になるので、
    // 長さに上限を掛けないと 1 回の貼り付けで列が大量に生える
    // (`sanitize_launcher_cells` の相対座標上限と同じ考え方)。
    payload.scenes.truncate(MAX_PASTE_OFFSET as usize);
    // 重複した列 id は「元で何列目だったか」を一意に解けなくする。index を詰めると
    // 他のセルの着地列までずれるので、**2 度目以降を未採番 sentinel (`0`) に潰す**
    // — そこを指すセルだけが貼り付け時に落ちる。
    let mut seen_scene: std::collections::HashSet<u32> = std::collections::HashSet::new();
    for id in &mut payload.scenes {
        if *id == 0 || !seen_scene.insert(*id) {
            *id = 0;
        }
    }
    payload.mod_sources.iter_mut().for_each(common::model::ModSource::sanitize);
    for tc in &mut payload.tracks {
        tc.track.clips.retain_mut(ClipWindow::sanitize);
        // v35 (r.md #87): ランチャーのセルも同じ検査を通す。
        tc.track.session_clips.retain_mut(|s| sanitize_cell(&mut s.clip, &mut s.launch));
        for lane in &mut tc.track.automation_lanes {
            lane.clips.retain_mut(ClipWindow::sanitize);
            lane.session_clips.retain_mut(|s| sanitize_cell(&mut s.clip, &mut s.launch));
        }
        for ce in &mut tc.contents {
            sanitize_content(&mut ce.content);
        }
        tc.track.volume = if tc.track.volume.is_finite() {
            tc.track.volume.clamp(0.0, 2.0)
        } else {
            1.0
        };
        tc.track.pan = if tc.track.pan.is_finite() {
            tc.track.pan.clamp(-1.0, 1.0)
        } else {
            0.0
        };
        // r.md #129: 内蔵 device の値はフィールド単位で有限・値域内へ (NaN / inf を model に入れない)。
        common::model::for_each_native_mut(&mut tc.track.devices, &mut common::model::NativeDevice::sanitize);
        let Track { devices, automation_lanes, .. } = &mut tc.track;
        common::model::for_each_plugin_mut(devices, &mut |p| {
            if p.param_values.is_empty() {
                // 旧ビルドのコピー: 値はレーンにある。
                p.adopt_lane_values(automation_lanes);
            }
            p.complete_param_values();
        });
    }
    payload
}

/// 外部 clipboard 由来の `DeviceCopy` 群を sanitize (`sanitize_tracks` と同じ流儀)。
/// `plugin_id` が空のものは捨て、id は必ず 0 に落とし (貼り先で新採番する)、
/// aux 参照の Vec 長だけ上限を掛ける。 aux の dangling track 参照は貼り付け時に
/// 実在判定で落とすので、 ここでは見ない。 `ports` は bool の集合で値域が無い。
pub fn sanitize_devices(devices: Vec<DeviceCopy>) -> Vec<DeviceCopy> {
    /// aux 入出力ポートの上限 (外部 clipboard が巨大 Vec を送り込むのを防ぐ)。
    const MAX_AUX_PORTS: usize = 64;
    // r.md #110: Parallel は中の plugin を全部見る。 plugin_id が空の plugin を 1 つでも
    // 含む device は丸ごと捨てる。 id (plugin / Parallel / chain) は貼り先で採番するので 0 に落とす。
    devices
        .into_iter()
        .filter(|d| {
            common::model::plugins(std::slice::from_ref(&d.device)).all(|p| !p.plugin_id.is_empty())
        })
        .map(|mut d| {
            common::model::for_each_node_id_mut(std::slice::from_mut(&mut d.device), &mut |id| *id = 0);
            common::model::for_each_plugin_mut(std::slice::from_mut(&mut d.device), &mut |p| {
                p.aux_inputs.truncate(MAX_AUX_PORTS);
                p.aux_outputs.truncate(MAX_AUX_PORTS);
                p.complete_param_values();
            });
            // r.md #129: 内蔵 device の値はフィールド単位で有限・値域内へ (NaN / inf を model に入れない)。
            common::model::for_each_native_mut(std::slice::from_mut(&mut d.device), &mut common::model::NativeDevice::sanitize);
            d
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn note(start: f64, dur: f64, pitch: u8, vel: u8) -> Note {
        Note {
            id: 0,
            start_beat: start,
            duration_beats: dur,
            pitch,
            velocity: vel,
            lyric: None,
            muted: false,
            probability: 100,
        }
    }

    #[test]
    fn envelope_roundtrip_notes() {
        let env = ClipboardEnvelope::new(
            (42, 5),
            ClipboardPayload::Notes(vec![note(0.0, 1.0, 60, 100)]),
        );
        let json = env.to_json().unwrap();
        let back = ClipboardEnvelope::from_json(&json).unwrap();
        assert_eq!(back.source_project_id, 42);
        match back.payload {
            ClipboardPayload::Notes(n) => {
                assert_eq!(n.len(), 1);
                assert_eq!(n[0].pitch, 60);
            }
            _ => panic!("wrong payload variant"),
        }
    }

    /// r.md #71 (プラグインのコピー / 移動): device payload が JSON 往復する。
    /// `state` は base64 で載るので、 中身が保たれることも見る。
    #[test]
    fn envelope_roundtrip_devices() {
        use common::plugin_format::PluginFormat;
        let mut inst =
            common::model::PluginInstance::new("test.comp".into(), PluginFormat::Clap);
        inst.state = Some(std::sync::Arc::from(&b"knob"[..]));
        let env = ClipboardEnvelope::new(
            (7, 1),
            ClipboardPayload::Devices(vec![DeviceCopy {
                order: 0,
                source_track: 3,
                device: inst.into(),
            }]),
        );
        let json = env.to_json().unwrap();
        let back = ClipboardEnvelope::from_json(&json).unwrap();
        assert_eq!(back.source_project_id, 7);
        match back.payload {
            ClipboardPayload::Devices(d) => {
                assert_eq!(d.len(), 1);
                assert_eq!(d[0].source_track, 3);
                let p = d[0].device.as_plugin().unwrap();
                assert_eq!(p.plugin_id, "test.comp");
                assert_eq!(p.state.as_deref(), Some(&b"knob"[..]));
            }
            _ => panic!("wrong payload variant"),
        }
    }

    #[test]
    fn sanitize_devices_drops_id_and_empty_id() {
        use common::plugin_format::PluginFormat;
        let dev = |plugin_id: &str, id: u64| DeviceCopy {
            order: 0,
            source_track: 1,
            device: common::model::Device::Plugin(common::model::PluginInstance {
                id,
                aux_inputs: vec![None; 200],
                aux_outputs: vec![None; 200],
                ..common::model::PluginInstance::new(plugin_id.into(), PluginFormat::Clap)
            }),
        };
        let out = sanitize_devices(vec![dev("test.comp", 99), dev("", 1)]);
        assert_eq!(out.len(), 1, "plugin_id が空の device は捨てる");
        assert_eq!(out[0].device.id(), 0, "id は貼り先で採番するので 0 に落とす");
        let p = out[0].device.as_plugin().unwrap();
        assert_eq!(p.aux_inputs.len(), 64);
        assert_eq!(p.aux_outputs.len(), 64);
    }

    /// 旧ビルド (v53 まで) でコピーした FM4 の値 (device は `params` 欄、トラックは値を持つだけのレーン) は、貼る device の値になる。
    #[test]
    fn legacy_builtin_synth_values_move_into_the_device() {
        use common::fm4::{PITCH, VOLUME};
        use common::model::{AutomationLane, AutomationTarget, Device, PluginInstance};
        let mut fm4 = PluginInstance::new(common::plugin_db::BUILTIN_ID_FM4.into(), common::plugin_format::PluginFormat::Builtin);
        fm4.id = 5;
        fm4.param_values.clear();

        let device = DeviceCopy { order: 0, source_track: 1, device: Device::Plugin(fm4.clone()) };
        let mut v = serde_json::to_value(ClipboardEnvelope::new((3, 1), ClipboardPayload::Devices(vec![device]))).unwrap();
        v["payload"]["Devices"][0]["params"] = serde_json::json!([{"plugin": 0, "param_id": VOLUME, "value": 33.0}]);
        let ClipboardPayload::Devices(devices) = ClipboardEnvelope::from_json(&v.to_string()).unwrap().payload else {
            panic!("devices")
        };
        let values = |d: &Device| d.as_plugin().expect("fm4").param_values.clone();
        let pasted = values(&sanitize_devices(devices)[0].device);
        assert_eq!((pasted[&VOLUME], pasted.len()), (33.0, common::fm4::param_table().len()));

        let track = crate::app_types::track_with(|t| {
            let target = AutomationTarget::PluginParam { device_id: 5, param_id: PITCH, legacy_device_index: None };
            t.devices = vec![Device::Plugin(fm4)];
            t.automation_lanes = vec![AutomationLane::new(target, 7.0)];
        });
        let copy = TracksCopy { tracks: vec![TrackCopy { order: 0, track, contents: Vec::new() }], scenes: Vec::new(), mod_sources: Vec::new() };
        let track = &sanitize_tracks(copy).tracks[0].track;
        assert_eq!(values(&track.devices[0])[&PITCH], 7.0);
        assert!(track.automation_lanes.is_empty());
    }

    /// R-13 (§6.6): 旧ビルドでコピーしたトラック (strip + `StripComp` のレーン) は組み込み native に
    /// 移り、レーンがその id を指す。新形式のトラックの組み込みは値も bypass も変わらない。
    #[test]
    fn legacy_track_copy_strips_become_builtin_natives_and_new_tracks_are_untouched() {
        use common::model::{
            AutomationLane, AutomationTarget, CompParam, Device, NativeDevice, NativeKind, NativeParamId, NativeParams,
            TrackBuiltinParam,
        };
        let copy_of = |track: common::model::Track| {
            ClipboardEnvelope::new(
                (3, 1),
                ClipboardPayload::Tracks(TracksCopy { tracks: vec![TrackCopy { order: 0, track, contents: Vec::new() }], scenes: Vec::new(), mod_sources: Vec::new() }),
            )
        };
        let natives = |env: &ClipboardEnvelope| -> Vec<NativeDevice> {
            let ClipboardPayload::Tracks(t) = &env.payload else { panic!("tracks") };
            let mut out = Vec::new();
            common::model::for_each_native(&t.tracks[0].track.devices, &mut |n| out.push(*n));
            out
        };

        // ---- 旧形式 ----
        let old = crate::app_types::track_with(|t| {
            t.id = 7;
            t.automation_lanes.push(AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 0.5));
        });
        let mut v = serde_json::to_value(copy_of(old)).unwrap();
        let t = &mut v["payload"]["Tracks"]["tracks"][0]["track"];
        t.as_object_mut().unwrap().remove("devices");
        t["strip"] = serde_json::json!({
            "comp": {"on": true, "threshold_db": -20.0, "ratio": 4.0, "sc_listen": true},
            "eq": {"on": false}
        });
        t["automation_lanes"][0]["target"] = serde_json::json!({"TrackBuiltin": {"StripComp": {"param": "Threshold"}}});
        let env = ClipboardEnvelope::from_json(&v.to_string()).expect("旧形式のトラックも decode できる");
        let n = natives(&env);
        assert_eq!(n.iter().map(|d| (d.kind(), d.builtin, d.bypassed)).collect::<Vec<_>>(), vec![
            (NativeKind::Comp, true, false),
            (NativeKind::Eq, true, true),
        ]);
        let NativeParams::Comp(c) = n[0].params else { panic!("comp") };
        assert_eq!((c.threshold_db, c.ratio), (-20.0, 4.0), "strip の値を保つ");
        assert!(n[0].id != 0 && n[0].id != n[1].id);
        let ClipboardPayload::Tracks(tracks) = &env.payload else { panic!("tracks") };
        assert_eq!(
            tracks.tracks[0].track.automation_lanes[0].target,
            AutomationTarget::NativeParam { device_id: n[0].id, param: NativeParamId::Comp(CompParam::Threshold) },
            "レーンは移した組み込み Comp の id を指す"
        );

        // ---- 新形式 (組み込みの値を上書きしない) ----
        let mut comp = NativeDevice::new_builtin(NativeKind::Comp, 11);
        comp.bypassed = false;
        assert!(comp.set_param(NativeParamId::Comp(CompParam::Threshold), -30.0));
        let new = crate::app_types::track_with(|t| {
            t.id = 8;
            t.devices = vec![Device::Native(comp), Device::Native(NativeDevice::new_builtin(NativeKind::Eq, 12))];
        });
        let env = ClipboardEnvelope::from_json(&copy_of(new).to_json().unwrap()).expect("decode");
        let n = natives(&env);
        assert_eq!(n[0], comp, "新形式の組み込みは値も bypass も id も変わらない");
        assert_eq!(n.len(), 2);
    }

    #[test]
    fn from_json_rejects_foreign_and_garbage() {
        // 他アプリの素の text。
        assert!(ClipboardEnvelope::from_json("hello world").is_none());
        // magic 違いの JSON。
        let bad = r#"{"magic":"other.app","source_project_id":1,"payload":{"Notes":[]}}"#;
        assert!(ClipboardEnvelope::from_json(bad).is_none());
    }

    #[test]
    fn sanitize_notes_clamps_and_drops() {
        let input = vec![
            note(0.0, 1.0, 200, 200),          // pitch/vel over → clamp
            note(-1.0, 1.0, 60, 100),          // negative start → 残す (左へ伸ばしたクリップの中身)
            note(0.0, 0.0, 60, 100),           // zero duration → drop
            note(f64::NAN, 1.0, 60, 100),      // NaN start → drop
            note(2.0, 1.0, 60, 0),             // velocity 0 → clamp to 1
        ];
        let out = sanitize_notes(input);
        assert_eq!(out.len(), 3);
        assert_eq!(out[0].pitch, 127);
        assert_eq!(out[0].velocity, 127);
        assert_eq!(out[1].start_beat, -1.0);
        assert_eq!(out[2].velocity, 1);
    }

    #[test]
    fn sanitize_clips_drops_bad_length_and_keeps_valid() {
        use common::model::ContentId;
        let mk = |len: f64, start: f64| ClipCopy {
            track_offset: 0,
            start_beat: start,
            length_beats: len,
            color: None,
            muted: false,
            content_id: 0 as ContentId,
            content_offset_beats: 0.0,
            content: ClipContent::default(),
            name: None,
            speaker_id: 0,
            singer_name: String::new(),
            style_name: String::new(),
            talk: None,
            chord_basis: common::model::ClipChordBasis::default(),
            fade: ClipFade::default(),
            continuation: false,
            tempo_stop: None,
        };
        let out = sanitize_clips(vec![
            mk(4.0, 0.0),          // valid
            mk(f64::NAN, 0.0),     // NaN length → drop
            mk(0.0, 0.0),          // zero length → drop
            mk(-1.0, 0.0),         // negative length → drop
            mk(2.0, f64::NAN),     // NaN start → kept, start reset to 0
        ]);
        assert_eq!(out.len(), 2);
        assert_eq!(out[1].start_beat, 0.0);
    }

    #[test]
    fn sanitize_automation_clips_drops_bad_and_cleans_points() {
        use common::model::ContentId;
        let pt = |t: f64, height: f64| CopiedPoint {
            time_beat: t,
            height,
            curve: AutomationCurve::Linear,
        };
        let mk = |len: f64, start: f64, pts: Vec<CopiedPoint>| AutomationClipCopy {
            lane_offset: 0,
            source_lane: None,
            start_beat: start,
            length_beats: len,
            source_content_id: 0 as ContentId,
            points: pts,
            content_offset_beats: 0.0,
            name: None,
            color: None,
        };
        let out = sanitize_automation_clips(vec![
            mk(4.0, 0.0, vec![pt(-1.0, 2.0), pt(f64::NAN, 0.5)]), // valid; point clamp + drop bad time
            mk(f64::NAN, 0.0, vec![]),                       // NaN length → drop
            mk(0.0, 0.0, vec![]),                            // zero length → drop
            mk(2.0, f64::NAN, vec![pt(0.0, 0.5)]),           // NaN start → kept, start reset to 0
        ]);
        assert_eq!(out.len(), 2);
        // first clip: out-of-range height clamped to 1.0, NaN-time point dropped.
        assert_eq!(out[0].points.len(), 1);
        assert_eq!(out[0].points[0].height, 1.0);
        // NaN start reset to 0.
        assert_eq!(out[1].start_beat, 0.0);
    }

    #[test]
    fn envelope_roundtrip_automation_clips() {
        let env = ClipboardEnvelope::new(
            (7, 1),
            ClipboardPayload::AutomationClips(vec![AutomationClipCopy {
                lane_offset: 0,
                source_lane: None,
                start_beat: 1.5,
                length_beats: 4.0,
                source_content_id: 9,
                points: vec![CopiedPoint {
                    time_beat: 0.0,
                    height: 0.25,
                    curve: AutomationCurve::Linear,
                }],
                content_offset_beats: 0.0,
                name: Some("Volume curve".to_string()),
                color: None,
            }]),
        );
        let json = env.to_json().unwrap();
        let back = ClipboardEnvelope::from_json(&json).unwrap();
        match back.payload {
            ClipboardPayload::AutomationClips(cs) => {
                assert_eq!(cs.len(), 1);
                assert_eq!(cs[0].length_beats, 4.0);
                assert_eq!(cs[0].source_content_id, 9);
                assert_eq!(cs[0].points.len(), 1);
                assert_eq!(cs[0].name.as_deref(), Some("Volume curve"));
            }
            _ => panic!("wrong payload variant"),
        }
    }

    #[test]
    fn sanitize_points_clamps_norm_and_drops_bad_time() {
        let point = |time_beat, height| CopiedPoint { time_beat, height, curve: AutomationCurve::Linear };
        // 頭より左へ伸ばしたクリップの点は、中身の拍が負になる。
        let out = sanitize_points(vec![point(-1.0, 2.0), point(f64::INFINITY, 0.5)]);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].time_beat, out[0].height), (-1.0, 1.0));
    }
}
