//! 口パク (lip-sync) 生成ロジック。docs/plan_pakupaku.md §6。
//!
//! VOICEVOX の phoneme 列 (各 `frame_length` 付き) を、口形状画像の区間の列へ変換する純粋関数。
//! REAPER `pakupaku.lua` の挙動を移植する:
//!   - 子音は次の母音の口形状を借用 (pau / cl で打ち切り、無ければ閉口)
//!   - cl (促音) / pau (ポーズ) は閉口
//!   - 連続同形はマージ (1 つの長い区間にまとめる)
//!   - phoneme 列の frame 0 を音声 WAV の先頭と同じ位置に置き ([`open_mouth_spans`])、声が鳴っている間は口も動かす
//!   - 全部の声を重ね終えた後に、立ち絵が出ている間の隙間を閉口で埋める ([`fill_mouth_timeline`])
//!
//! 副作用なし・純粋関数なので unit test しやすい。実際の HTTP 取得は
//! `daw_gui::voicevox_client`、生成先 clip への適用は `daw_gui::handler::voicevox`。

use std::collections::BTreeSet;

use crate::model::{
    BEAT_EPS, Clip, ClipContent, ImageSourceId, LaunchQuantize, LaunchSettings, MouthMap, MouthShape, Note, Song, Track,
    at_or_after,
};
use crate::voicevox::{Phoneme, REST_PHONEME, frames_to_beats};

/// 口パク **配置ルール** の世代。生成した clip に [`crate::model::Clip::lipsync_gen`]
/// として焼き込み、load 時にこれより古い clip を見つけたら一度だけ再生成する。
///
/// **同じ入力から違う口ができる変更をしたら必ず +1 する。** 入力
/// (notes / text / bpm / mouth_map) が同じでも出力が変わる変更は fingerprint では
/// 検出できないため (合成 WAV 側の `CACHE_SCHEMA_VERSION` と対になる仕組み)。
///
/// - 1: r.md #39 — anchor を「phoneme 列 frame 0 が来る位置」に統一し、talk の
///   先頭 pau (prePhonemeLength 由来 ~96ms) を廃止
/// - 2: 声が鳴っている間は口も動かす — 読み上げは、クリップが終わっても立ち絵が映っている間は切らない / ミュートした
///   クリップと note では動かさない
/// - 3: 歌の口を、声と同じフレーズの、声を作ったクエリの音素で動かす (別に聞いた音素とは子音の長さが違った)。フレーズを
///   クリップごとに割るのもやめたので、クリップの境目で息継ぎの閉じ口と伸ばす母音が声と揃う
pub const PLACEMENT_GEN: u32 = 3;

/// phoneme 文字列が母音 (a/i/u/e/o/N) なら対応する口形状。子音 / cl / pau は
/// `None`。REAPER の VOWELS セット (撥音 N を含む) と同じ判定。
fn vowel_shape(phoneme: &str) -> Option<MouthShape> {
    match phoneme {
        "a" => Some(MouthShape::A),
        "i" => Some(MouthShape::I),
        "u" => Some(MouthShape::U),
        "e" => Some(MouthShape::E),
        "o" => Some(MouthShape::O),
        "N" => Some(MouthShape::N),
        _ => None,
    }
}

fn is_pause(phoneme: &str) -> bool {
    phoneme == REST_PHONEME || phoneme == "cl"
}

/// `phonemes[i]` が実際に表示すべき口形状。母音/撥音はそのまま、cl/pau は閉口、
/// 子音は次の母音を先読みして借用する (pau/cl に当たったら打ち切り = 閉口、
/// 末尾まで母音が無ければ閉口)。REAPER `pakupaku.lua` の effective_phoneme 同等。
fn effective_shape(phonemes: &[Phoneme], i: usize) -> MouthShape {
    let p = phonemes[i].phoneme.as_str();
    if let Some(s) = vowel_shape(p) {
        return s;
    }
    if is_pause(p) {
        return MouthShape::Closed;
    }
    // 子音: 次の母音の口形状を借用。
    for next in &phonemes[i + 1..] {
        if let Some(s) = vowel_shape(&next.phoneme) {
            return s;
        }
        if is_pause(&next.phoneme) {
            break;
        }
    }
    MouthShape::Closed
}

/// 口パクの生成結果が置かれる**入れ物**。 口の区間の拍はその入れ物の座標で数える
/// ([`Clip::content_to_song_beat`] がそのまま使える — セルの `start_beat` は常に 0)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LipsyncContainer {
    /// 口 track のアレンジ (`Track::clips` の 1 本の `auto_lipsync` clip)。 song 絶対拍。
    Arrangement,
    /// 口 track の列 `scene_id` のセル (`Track::session_clips`)。 撃った瞬間が 0 の位相拍。
    Scene(u32),
}

/// 声 1 つ (歌のフレーズ 1 つ / 読み上げ 1 つ) の口をどこへ置くか。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouthPlacement {
    pub container: LipsyncContainer,
    /// **phoneme 列の frame 0** が来る拍 (`container` の座標)。 音声 WAV の先頭が来る位置と同一 (r.md #39: 合成 buffer /
    /// phoneme 列 / 曲位置を「先頭を揃える」1 本の契約で結ぶ)。 歌はフレーズの最初の note の
    /// `voicevox_phrase::PHRASE_PAD_FRAMES` 手前、読み上げはクリップの頭 − `voicevox::talk_pre_silence_frames` 相当。
    pub head_beat: f64,
    /// これより後ろに口を置かない拍。 セルはループの終わり (声もそこで頭へ戻る)、アレンジは声と立ち絵の遅い方の
    /// 終わり。
    pub end_beat: f64,
    /// ソース track の並び順 index (小さい = 上 = 重なったら勝つ、`docs/plan_voicevox_talk.md`)。
    pub priority: u32,
}

/// phoneme 列 → **開いている口**の区間 `(開始拍, 終わりの拍, 画像)` (start 昇順・非重複、`place.container` の座標)。
///
/// `phonemes` は query の生出力 (先頭/末尾の pau 込み、frame 0 起点) で、`place.head_beat` から frame_length を積む
/// だけ。 ここで先頭 pau を引く等の経路別補正は **しない** (多重 SSoT を作らない)。
///
/// 閉じ口は載せない — 複数の声が同じ口を使うとき、上の声の閉じ口が下の声の開き口を潰すため。 隙間は全部を重ね
/// 終えた後に [`fill_mouth_timeline`] が敷く。
#[must_use]
pub fn open_mouth_spans(
    phonemes: &[Phoneme],
    mouth_map: &MouthMap,
    bpm: f32,
    place: &MouthPlacement,
) -> Vec<(f64, f64, ImageSourceId)> {
    let closed = mouth_map.resolve(MouthShape::Closed);
    let mut spans = Vec::new();
    let mut cursor = place.head_beat;
    for (i, p) in phonemes.iter().enumerate() {
        let start = cursor;
        cursor += frames_to_beats(f64::from(p.frame_length), bpm);
        let image = mouth_map.resolve(effective_shape(phonemes, i));
        if image != closed {
            push_coalesced(&mut spans, start.max(0.0), cursor.min(place.end_beat), image);
        }
    }
    spans
}

/// `out` の末尾へ `(s, e, img)` を push する。 末尾が同一 image で連続 (端が
/// 一致) していれば区間を延長して 1 本に coalesce する。 長さ ≈ 0 は捨てる。
fn push_coalesced(out: &mut Vec<(f64, f64, u32)>, s: f64, e: f64, img: u32) {
    if at_or_after(s, e) {
        return;
    }
    if let Some(last) = out.last_mut()
        && last.2 == img
        && (s - last.1).abs() <= 1e-6
    {
        last.1 = e;
        return;
    }
    out.push((s, e, img));
}

/// 開き口区間 `open_spans` (song-absolute、 start 昇順・非重複) を、 `range`
/// 全体を隙間なく覆う `(start, end, image_id)` 列にする。 open span 同士の隙間と、
/// `range` 先頭 / 末尾の余りは `closed_id` (閉じ口) で埋める
/// (r.md #18: 歌もセリフも無い間は閉じ口を置く → 口が消えない)。
///
/// `closed_id == 0` (閉じ口が未割当) のときは埋めず、 `range` にクランプした
/// open span だけを返す (= 従来どおり隙間は口なし)。 隣接する同一 image は
/// 1 区間に coalesce する。 返す区間は `range` 内で非重複・start 昇順。
#[must_use]
pub fn fill_mouth_timeline(
    open_spans: &[(f64, f64, u32)],
    range: (f64, f64),
    closed_id: u32,
) -> Vec<(f64, f64, u32)> {
    let (r0, r1) = range;
    if at_or_after(r0, r1) {
        return Vec::new();
    }
    let mut out: Vec<(f64, f64, u32)> = Vec::new();
    let mut cursor = r0;
    for &(s, e, img) in open_spans {
        let s = s.max(r0);
        let e = e.min(r1);
        if at_or_after(s, e) {
            continue;
        }
        // 直前 open span との隙間を閉じ口で埋める (closed_id == 0 なら空けたまま)。
        if closed_id != 0 && !at_or_after(cursor, s) {
            push_coalesced(&mut out, cursor, s, closed_id);
        }
        // open span 本体 (直前区間と重ならないよう cursor 以降にクランプ)。
        push_coalesced(&mut out, s.max(cursor), e, img);
        cursor = cursor.max(e);
    }
    // range 末尾の余りを閉じ口で埋める。
    if closed_id != 0 && !at_or_after(cursor, r1) {
        push_coalesced(&mut out, cursor, r1, closed_id);
    }
    out
}

/// (talk) 複数ソーストラックの口パク mouth event 区間を、上位トラック優先で重なり
/// なく統合する (`docs/plan_voicevox_talk.md`)。入力は `(start, end, image_id, 優先順位)` — 小さいほど優先。
/// 戻り値は start 昇順・非重複の `(start, end, image_id)`。上位が claim した時間帯は
/// 下位が埋めず、隙間 (どのソースも clip を持たない時間) は event 無し。これで Vox
/// (歌唱) と Talk (読み上げ) が同じ口 track を共有でき、重なりは上のトラックが勝つ。
#[must_use]
pub fn merge_lipsync_events_by_priority(mut events: Vec<(f64, f64, u32, u32)>) -> Vec<(f64, f64, u32)> {
    // 上 (priority 小) → 下、同 priority 内は start 昇順。上位から claim させる。
    events.sort_by(|a, b| a.3.cmp(&b.3).then(a.0.total_cmp(&b.0)));
    let mut claimed: Vec<(f64, f64)> = Vec::new(); // start 昇順 (重なりうる)
    let mut out: Vec<(f64, f64, u32)> = Vec::new();
    for (s, e, img, _prio) in events {
        if at_or_after(s, e) {
            continue;
        }
        // [s, e] から既 claim を引いた未 claim 部分だけ emit。
        let mut cursor = s;
        for &(cs, ce) in &claimed {
            if ce <= cursor {
                continue;
            }
            if cs >= e {
                break;
            }
            if cs > cursor {
                out.push((cursor, cs.min(e), img));
            }
            cursor = cursor.max(ce);
            if cursor >= e {
                break;
            }
        }
        if cursor < e {
            out.push((cursor, e, img));
        }
        claimed.push((s, e));
        claimed.sort_by(|a, b| a.0.total_cmp(&b.0));
    }
    // start 昇順に並べ、隣接同 image をマージ。
    out.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut merged: Vec<(f64, f64, u32)> = Vec::with_capacity(out.len());
    for (s, e, img) in out {
        push_coalesced(&mut merged, s, e, img);
    }
    merged
}

/// 口 track `mouth` に、**古い配置ルール** ([`PLACEMENT_GEN`]) で作った生成物があるか。
///
/// r.md #39: 口パク event は project に永続化される派生データで、通常の再生成トリガは
/// 入力 fingerprint の差分だけ。配置ルール自体を変えると入力が同じままなので、この世代
/// チェックが「開いたときに一度だけ作り直す」唯一のトリガになる。現行世代しか無い
/// project では `false` (= 何もしない → dirty-on-open しない、r.md #9)。
///
/// r.md #87: 走査は [`Track::all_clips`] — 数えているのは口パクの**生成物**で、
/// アレンジの clip とランチャーのセルの**両方**に生える
/// (列ごとの口パクセル、[`MouthCellShape`])。`clips` だけを見ると、
/// セルにだけ口パクがある project の
/// 世代更新が黙って効かない (時間軸を扱う関数ではないので `all_clips` が正しい側)。
#[must_use]
pub fn has_outdated_lipsync(mouth: &Track) -> bool {
    mouth.all_clips().any(|c| c.auto_lipsync && c.lipsync_gen < PLACEMENT_GEN)
}

/// どれかのトラックが口パクの出力先に選んでいる口 track の id。
#[must_use]
pub fn lipsync_targets(song: &Song) -> BTreeSet<u32> {
    song.tracks.iter().filter_map(|t| t.lipsync_target_track).collect()
}

/// 口 track (`mouth_track_id`) が属する立ち絵 group の「body が映っている」
/// 時間範囲 (song-absolute beats) を返す。 = 同じ group (親 = 口 track の
/// `parent_group_id`) に属する track 群 — group track 自身と直下の子 — が持つ
/// **`auto_lipsync` でない Image clip** の `start..end` の和。
///
/// 口 track が group に属さない、 または body となる Image clip が 1 つも無ければ
/// `None`。 r.md #18 (option 1「立ち絵が映っている間ずっと閉じ口」) で、 閉じ口を
/// 敷き詰める範囲を決めるのに使う。 生成物である口 clip (`auto_lipsync`) は body に
/// 含めない (自己参照を避ける)。 subtitle 等の Text clip も body ではないので除く。
#[must_use]
pub fn tachie_body_range(song: &Song, mouth_track_id: u32) -> Option<(f64, f64)> {
    let group_id = song.track_by_id(mouth_track_id)?.parent_group_id?;
    let mut lo = f64::INFINITY;
    let mut hi = f64::NEG_INFINITY;
    for t in &song.tracks {
        // 同じ立ち絵 group = group track 自身、 またはその直下の子 (siblings)。
        if t.id != group_id && t.parent_group_id != Some(group_id) {
            continue;
        }
        for c in &t.clips {
            if c.auto_lipsync {
                continue;
            }
            if matches!(
                song.clip_contents.get(&c.content_id),
                Some(ClipContent::Image(_))
            ) {
                lo = lo.min(c.start_beat);
                hi = hi.max(c.start_beat + c.length_beats);
            }
        }
    }
    (hi - lo > BEAT_EPS).then_some((lo, hi))
}

// ===========================================================================
// r.md #87 — ランチャーのセルで歌ったときの口パク
//
// 設計は `docs/plan_rmd_87_clip_launcher.md` §3.7。アレンジでは「歌唱トラックの歌
// → 立ち絵トラックに 1 本の `auto_lipsync` Image clip」だが、セルは song 絶対位置を
// 持たない (`SessionClip::clip` の契約: `start_beat` は常に 0) ので、同じ形を
// **列 (`Scene`) ごとの口パクセル**として作る。撃つ契機はシーン発火で、そのとき
// 歌唱セルと同じ列の口パクセルが一緒に撃たれる。
// ===========================================================================

/// `clip` に声があるか (= 口パクの入力になるか)。
///
/// 門は音と同じ [`Clip::sounding_note_len`] / [`Clip::reading`]: ミュートしたもの、分割の片 (同じ content を別の窓で
/// 見る) の窓の外に隠れている前後の片では、声が出ないので口も動かさない。
fn has_voice(song: &Song, clip: &Clip) -> bool {
    let Some(content) = song.clip_contents.get(&clip.content_id) else {
        return false;
    };
    let sings = |n: &Note| n.pitch > 0 && clip.sounding_note_len(n).is_some();
    content.notes().is_some_and(|notes| notes.iter().any(sings)) || clip.reading(content).is_some()
}

/// 口 track を出力先にするソーストラック (並び順 = 口パクの優先度)。
fn lipsync_sources(song: &Song, mouth_track_id: u32) -> impl Iterator<Item = &Track> {
    song.tracks
        .iter()
        .filter(move |t| is_lipsync_source(song, t, mouth_track_id))
}

/// `track` が口 track `mouth_track_id` の口パクの入力か: 出力先がそこで、実効的に有効 (r.md #131 — 無効なトラックは
/// 歌わないので口も動かさない。VOICEVOX にも問い合わせない)。
#[must_use]
pub fn is_lipsync_source(song: &Song, track: &Track, mouth_track_id: u32) -> bool {
    track.lipsync_target_track == Some(mouth_track_id) && song.track_effectively_enabled(track.id)
}

/// 列 `scene_id` の口パクセルの形 = 長さと発火設定。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MouthCellShape {
    /// セルの長さ (= ループ周期)。
    pub len_beats: f64,
    pub quantize: LaunchQuantize,
    pub looping: bool,
    pub legato: bool,
}

impl MouthCellShape {
    /// 生成する口パクセルに載せる発火設定。
    ///
    /// **フォローアクションは写さない。** `quantize` / `looping` / `legato` は
    /// 「いつ始まって何拍で回るか」= 写さないと歌と口が最初の 1 発でズレる。
    /// 対してフォローアクションは「次にどのセルへ行くか」で、口 track の行と歌の行
    /// では空セルの位置 (= Q13 のグループ) が違うため `Next` の行き先が食い違い、
    /// `Any` / `Other` は行ごとに独立に抽選される。写すと**別の歌詞の口が動く**
    /// (= 動かないより悪い)。行を歌へ従属させる形は設計正本 §3.7 の残課題。
    #[must_use]
    pub fn launch(&self) -> LaunchSettings {
        LaunchSettings {
            quantize: self.quantize,
            looping: self.looping,
            legato: self.legato,
            ..LaunchSettings::default()
        }
    }
}

/// 列 `scene_id` に置くべき口パクセルの形。置くものが無ければ `None`。
///
/// - 長さ: その列に**ソースセルがあればその最大長** (口は歌と同じ周期で回らないと
///   2 周目からズレる)。無ければ立ち絵 body セル (同じ立ち絵 group の
///   `auto_lipsync` でない Image セル) の最大長 = 立ち絵が映っている間ずっと
///   閉じ口を置く (r.md #18 のセル版)。
/// - 発火設定: いちばん上のソーストラックのセル、無ければ body セルから写す。
#[must_use]
pub fn mouth_cell_shape(song: &Song, mouth_track_id: u32, scene_id: u32) -> Option<MouthCellShape> {
    let mut voiced = lipsync_sources(song, mouth_track_id)
        .filter_map(|src| src.session_clip(scene_id))
        .filter(|cell| has_voice(song, &cell.clip));
    let voice = voiced.next().map(|lead| {
        (voiced.fold(lead.clip.length_beats, |len, cell| len.max(cell.clip.length_beats)), &lead.launch)
    });
    // 歌が無い列でも、立ち絵が映っているなら閉じ口を置く。
    let (len_beats, launch) = voice
        .filter(|(len, _)| *len > BEAT_EPS)
        .or_else(|| tachie_body_cell(song, mouth_track_id, scene_id))?;
    Some(MouthCellShape {
        len_beats,
        quantize: launch.quantize,
        looping: launch.looping,
        legato: launch.legato,
    })
}

/// 口 track が属する立ち絵 group の、列 `scene_id` の **body セル**
/// (`auto_lipsync` でない Image セル) の最大長と、その代表セルの発火設定。
///
/// [`tachie_body_range`] の列版。**あちらは song 絶対拍の範囲**を返すので、
/// `start_beat` が常に 0 のセルを混ぜてはいけない ([`Track::all_clips`] の契約)。
/// こちらは範囲ではなく長さ 1 つ — セルは撃った瞬間が原点なので、始まりは常に 0。
fn tachie_body_cell(
    song: &Song,
    mouth_track_id: u32,
    scene_id: u32,
) -> Option<(f64, &LaunchSettings)> {
    let group_id = song.track_by_id(mouth_track_id)?.parent_group_id?;
    let mut best: Option<(f64, &LaunchSettings)> = None;
    for t in &song.tracks {
        if t.id != group_id && t.parent_group_id != Some(group_id) {
            continue;
        }
        for cell in t.session_clips.iter().filter(|c| c.scene_id == scene_id) {
            if cell.clip.auto_lipsync || cell.clip.length_beats <= BEAT_EPS {
                continue;
            }
            if !matches!(
                song.clip_contents.get(&cell.clip.content_id),
                Some(ClipContent::Image(_))
            ) {
                continue;
            }
            if best.as_ref().is_none_or(|(len, _)| cell.clip.length_beats > *len) {
                best = Some((cell.clip.length_beats, &cell.launch));
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ph(p: &str, f: u32) -> Phoneme {
        Phoneme {
            phoneme: p.into(),
            frame_length: f,
        }
    }

    fn full_map() -> MouthMap {
        MouthMap {
            a: 1,
            i: 2,
            u: 3,
            e: 4,
            o: 5,
            n: 6,
            closed: 7,
        }
    }

    /// frame → beat (テスト用、本体と同式)。
    fn b(frames: f64, bpm: f32) -> f64 {
        frames_to_beats(frames, bpm)
    }

    fn at(head_beat: f64) -> MouthPlacement {
        MouthPlacement { container: LipsyncContainer::Arrangement, head_beat, end_beat: f64::INFINITY, priority: 0 }
    }

    /// 拍 `(開始, 終わり, 画像)` の列が `want` (frame 単位) と同じか。
    fn assert_frames(spans: &[(f64, f64, u32)], bpm: f32, want: &[(f64, f64, u32)]) {
        let want: Vec<_> = want.iter().map(|&(s, e, img)| (b(s, bpm), b(e, bpm), img)).collect();
        let same = |x: &(f64, f64, u32), y: &(f64, f64, u32)| (x.0 - y.0).abs() < 1e-6 && (x.1 - y.1).abs() < 1e-6 && x.2 == y.2;
        assert!(spans.len() == want.len() && spans.iter().zip(&want).all(|(x, y)| same(x, y)), "{spans:?} != {want:?}");
    }

    #[test]
    fn 子音は次の母音の形を借りて_1_つにつながり_閉じた口は載らない() {
        let phs = [ph("pau", 10), ph("k", 5), ph("a", 20), ph("cl", 5), ph("i", 10), ph("o", 10), ph("pau", 10)];
        let spans = open_mouth_spans(&phs, &full_map(), 120.0, &at(0.0));
        assert_frames(&spans, 120.0, &[(10.0, 35.0, 1), (40.0, 50.0, 2), (50.0, 60.0, 5)]);
    }

    /// r.md #39: `head_beat` は「phoneme 列 frame 0 が来る拍」。歌なら最初の note の先頭の pau ぶん手前を渡すので、
    /// pau の直後 = note の位置に最初の母音が来る。
    #[test]
    fn 口は声の頭から始まり_置いてよい範囲で切れる() {
        let pad = crate::voicevox_phrase::PHRASE_PAD_FRAMES as u32;
        let phs = [ph("pau", pad), ph("a", 20), ph("i", 20)];
        let first_note = 2.0;
        let head = first_note - b(f64::from(pad), 120.0);
        let spans = open_mouth_spans(&phs, &full_map(), 120.0, &at(head));
        assert!((spans[0].0 - first_note).abs() < 1e-6, "{spans:?}");
        // 入れ物の頭より前と、`end_beat` より後ろには置かない。
        let end_beat = b(25.0, 120.0);
        let spans = open_mouth_spans(&phs[1..], &full_map(), 120.0, &MouthPlacement { end_beat, ..at(-b(10.0, 120.0)) });
        assert_frames(&spans, 120.0, &[(0.0, 10.0, 1), (10.0, 25.0, 2)]);
    }

    #[test]
    fn 割り当ての無い形は閉じた口として扱う() {
        let map = MouthMap { closed: 9, i: 2, ..MouthMap::default() };
        let phs = [ph("a", 20), ph("i", 20)];
        assert_frames(&open_mouth_spans(&phs, &map, 120.0, &at(0.0)), 120.0, &[(20.0, 40.0, 2)]);
        let none = MouthMap { closed: 0, ..map };
        assert_frames(&open_mouth_spans(&phs, &none, 120.0, &at(0.0)), 120.0, &[(20.0, 40.0, 2)]);
    }

    // ---- merge_lipsync_events_by_priority ----------------------------------

    #[test]
    fn non_overlapping_sources_both_kept() {
        // 上(prio 0) [0,2) img1、下(prio 1) [3,5) img2 — 重ならない → 両方残る。
        let m = merge_lipsync_events_by_priority(vec![(0.0, 2.0, 1, 0), (3.0, 5.0, 2, 1)]);
        assert_eq!(m, vec![(0.0, 2.0, 1), (3.0, 5.0, 2)]);
    }

    #[test]
    fn overlap_upper_priority_wins() {
        // 上(prio 0) [1,3) img1、下(prio 1) [0,4) img2。重なる [1,3) は上が勝ち、
        // 下は [0,1) と [3,4) のみ残る。
        let m = merge_lipsync_events_by_priority(vec![(1.0, 3.0, 1, 0), (0.0, 4.0, 2, 1)]);
        assert_eq!(m, vec![(0.0, 1.0, 2), (1.0, 3.0, 1), (3.0, 4.0, 2)]);
    }

    #[test]
    fn adjacent_same_image_coalesced() {
        let m = merge_lipsync_events_by_priority(vec![(0.0, 1.0, 5, 0), (1.0, 2.0, 5, 1)]);
        assert_eq!(m, vec![(0.0, 2.0, 5)]);
    }

    // ---- fill_mouth_timeline (r.md #18) ------------------------------------

    #[test]
    fn fill_timeline_fills_gaps_head_and_tail_with_closed() {
        // open [2,4) img1, [6,8) img2、 range [0,10)、 closed=9。
        let filled = fill_mouth_timeline(&[(2.0, 4.0, 1), (6.0, 8.0, 2)], (0.0, 10.0), 9);
        assert_eq!(
            filled,
            vec![
                (0.0, 2.0, 9),  // 先頭埋め
                (2.0, 4.0, 1),
                (4.0, 6.0, 9),  // 中間 (歌/セリフ無し) を閉じ口で埋める
                (6.0, 8.0, 2),
                (8.0, 10.0, 9), // 末尾埋め
            ]
        );
    }

    #[test]
    fn fill_timeline_closed_unassigned_leaves_gaps() {
        // closed_id == 0 (閉じ口未割当) → 埋めず open だけ (range クランプのみ)。
        let filled = fill_mouth_timeline(&[(2.0, 4.0, 1), (6.0, 8.0, 2)], (0.0, 10.0), 0);
        assert_eq!(filled, vec![(2.0, 4.0, 1), (6.0, 8.0, 2)]);
    }

    #[test]
    fn fill_timeline_empty_open_is_all_closed() {
        // 歌もセリフも無い立ち絵 → 範囲全体を閉じ口 1 本で覆う。
        assert_eq!(fill_mouth_timeline(&[], (0.0, 4.0), 7), vec![(0.0, 4.0, 7)]);
    }

    #[test]
    fn fill_timeline_open_equal_to_closed_coalesces_whole_range() {
        // open の image が閉じ口と同じなら、 先頭埋め・本体・末尾埋めが 1 本に融合。
        assert_eq!(fill_mouth_timeline(&[(4.0, 6.0, 7)], (0.0, 10.0), 7), vec![(0.0, 10.0, 7)]);
    }

    #[test]
    fn fill_timeline_open_covers_full_range_no_closed() {
        // open が range 全体を覆う → 閉じ口は 1 つも入らない。
        assert_eq!(fill_mouth_timeline(&[(0.0, 10.0, 3)], (0.0, 10.0), 9), vec![(0.0, 10.0, 3)]);
    }

    #[test]
    fn fill_timeline_clamps_open_outside_range() {
        // range 外へはみ出す open はクランプ、 range 外は捨てる。
        let filled = fill_mouth_timeline(&[(-2.0, 3.0, 1), (8.0, 20.0, 2)], (0.0, 10.0), 9);
        assert_eq!(filled, vec![(0.0, 3.0, 1), (3.0, 8.0, 9), (8.0, 10.0, 2)]);
    }

    // ---- tachie_body_range (r.md #18) --------------------------------------

    fn img_track(id: u32, parent: Option<u32>, clips: Vec<crate::model::Clip>) -> crate::model::Track {
        crate::model::Track {
            id,
            parent_group_id: parent,
            clips,
            ..Default::default()
        }
    }

    fn img_clip(song: &mut Song, start: f64, len: f64, auto: bool) -> crate::model::Clip {
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Image(crate::model::ImageContent { events: vec![] }),
        );
        crate::model::Clip {
            id: 1,
            start_beat: start,
            length_beats: len,
            content_id: cid,
            auto_lipsync: auto,
            ..Default::default()
        }
    }

    #[test]
    fn body_range_is_union_of_group_image_clips_excluding_auto() {
        // group G(1) 直下に body image track(2) [0,8) と 口 track(3)(auto clip [0,12))。
        // body 範囲は body track の Image clip だけの和 = [0,8)。 auto_lipsync は除外。
        let mut song = Song::default();
        let body = img_clip(&mut song, 0.0, 8.0, false);
        let auto = img_clip(&mut song, 0.0, 12.0, true);
        song.tracks.push(img_track(1, None, vec![]));        // group container
        song.tracks.push(img_track(2, Some(1), vec![body])); // body 立ち絵
        song.tracks.push(img_track(3, Some(1), vec![auto])); // 口 track (auto)
        assert_eq!(tachie_body_range(&song, 3), Some((0.0, 8.0)));
    }

    #[test]
    fn body_range_none_without_group() {
        let mut song = Song::default();
        song.tracks.push(img_track(5, None, vec![]));
        assert_eq!(tachie_body_range(&song, 5), None);
    }

    // ---- 配置ルールの世代 (r.md #39) ---------------------------------------

    #[test]
    fn outdated_lipsync_generation_is_detected_and_current_is_not() {
        let mouth = |auto: bool, generation: u32| {
            let clip = img_clip(&mut Song::default(), 0.0, 8.0, auto);
            img_track(2, None, vec![Clip { lipsync_gen: generation, ..clip }])
        };
        // 旧世代 (0 = 世代を持たない旧 file) は作り直す。
        assert!(has_outdated_lipsync(&mouth(true, 0)));
        // 現行世代 → 何もしない (= 開いただけで dirty にならない、r.md #9)。
        assert!(!has_outdated_lipsync(&mouth(true, PLACEMENT_GEN)));
        // 手置きの clip は世代 0 でも対象外。
        assert!(!has_outdated_lipsync(&mouth(false, 0)));
    }

    // ---- 列の口パクセル (r.md #87) ------------------------------------------

    /// 歌 track(1, 出力先 = 口 track 9) + 口 track(9)。歌 track の列 7 に 4 拍のセルを置く。
    fn launcher_song() -> Song {
        use crate::model::{Clip, LaunchSettings, MidiContent, Note, SessionClip, Track};
        let mut song = Song::default();
        let notes = vec![Note { start_beat: 1.0, duration_beats: 1.0, pitch: 60, ..Default::default() }];
        let content = ClipContent::Midi(MidiContent { notes, next_note_id: 2, ..Default::default() });
        let content_id = song.alloc_content(content, String::new());
        song.scenes.push(crate::model::Scene::new(7));
        song.tracks = vec![
            Track {
                id: 1,
                lipsync_target_track: Some(9),
                session_clips: vec![SessionClip {
                    scene_id: 7,
                    clip: Clip { id: 10, length_beats: 4.0, content_id, ..Default::default() },
                    launch: LaunchSettings::default(),
                }],
                ..Default::default()
            },
            Track { id: 9, ..Default::default() },
        ];
        song
    }

    #[test]
    fn 列の口パクセルの長さは歌のセルに従い立ち絵セルへは伸びない() {
        use crate::model::{Clip, LaunchQuantize, LaunchSettings, SessionClip, Track};
        // 立ち絵 group G(20): body track(21) と 口 track(9)。
        let mut song = launcher_song();
        song.tracks[1].parent_group_id = Some(20);
        let body_cid = song.alloc_content_id();
        song.clip_contents
            .insert(body_cid, ClipContent::Image(crate::model::ImageContent { events: vec![] }));
        song.tracks.push(Track { id: 20, ..Default::default() });
        song.tracks.push(Track {
            id: 21,
            parent_group_id: Some(20),
            session_clips: vec![SessionClip {
                scene_id: 7,
                clip: Clip { id: 1, length_beats: 16.0, content_id: body_cid, ..Default::default() },
                launch: LaunchSettings { quantize: LaunchQuantize::Off, ..Default::default() },
            }],
            ..Default::default()
        });
        // 歌のセル (4 拍) がある列 → 口も 4 拍で回る (立ち絵の 16 拍へ伸ばすと
        // 2 周目以降で口が閉じたままになる)。
        let shape = mouth_cell_shape(&song, 9, 7).expect("歌のセルがある列");
        assert_eq!(shape.len_beats, 4.0);
        // 歌のセルを消すと、立ち絵セルの長さで閉じ口だけを敷く (r.md #18 の列版)。
        song.tracks[0].session_clips.clear();
        let shape = mouth_cell_shape(&song, 9, 7).expect("立ち絵セルがある列");
        assert_eq!(shape.len_beats, 16.0);
        assert_eq!(shape.quantize, LaunchQuantize::Off, "立ち絵セルの発火設定を写す");
        // 立ち絵セルも無い列には何も置かない。
        assert_eq!(mouth_cell_shape(&song, 9, 8), None);
    }
}
