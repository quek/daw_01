//! VOICEVOX — HTTP を持たない共有部分 (config const / Phoneme 型 / sing query builder /
//! urlencoding / 歌詞のモーラ分割)。
//!
//! arch-refactor S5-2 で reqwest を要する HTTP を 2 プロセスへ分離した:
//! - 声の一覧・口パクの音素・読みの問い合わせ = **daw_gui**
//!   (`daw_gui::voicevox_client`)
//! - 歌と読み上げの合成 = **daw_plugin_host**
//!   (`daw_plugin_host::builtin::voicevox_synth`)
//!
//! ここに残るのは、その双方が使う純粋部分だけ。どの版のエンジンか・どの歌い方で歌わせるかは
//! [`crate::voicevox_engine_info`]。

use std::time::Duration;

use crate::model::Note;

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Engine REST API endpoint。voicevox_engine module (daw_gui) からも参照する。
pub const VOICEVOX_URL: &str = "http://localhost:50021";

/// 歌と読み上げの計算を頼む HTTP 1 本の timeout。計算は 1 本数秒だが、エンジンは頼まれた順に 1 本ずつしか計算せず、立ち上げた
/// 直後の 1 本はモデルの読み込みも待つ。
pub const ENGINE_WORK_TIMEOUT: Duration = Duration::from_secs(120);

/// 自分の歌い方を持たない歌手 (ハミング) に使う歌い方 = `/sing_frame_audio_query` の speaker (歌声は
/// `/frame_synthesis` の speaker で別に選ぶ)。6000 = 波音リツ。公式エディタの既定と同じ。
/// 直接は使わず [`crate::voicevox_engine_info::EngineInfo::teacher_for`] で選ぶ。
pub const DEFAULT_SINGING_TEACHER: u32 = 6000;
/// frame_synthesis の既定 singer (声未指定時)。3061 = 中国うさぎ ノーマル。
pub const DEFAULT_SINGER_ID: u32 = 3061;

/// クリップの声 `speaker_id` を歌手に解く (`0` = 声未指定 = 既定の歌手)。
#[must_use]
pub fn singer_or_default(speaker_id: u32) -> u32 {
    if speaker_id != 0 { speaker_id } else { DEFAULT_SINGER_ID }
}

/// (talk) `/audio_query` + `/synthesis` の既定 talk speaker (Text clip 声未指定時)。
/// 歌唱 sing style とは別 id 空間 (`/speakers`)。3 = ずんだもん ノーマル。
pub const DEFAULT_TALK_SPEAKER_ID: u32 = 3;

/// `DEFAULT_SINGER_ID` の表示用キャラ名 / スタイル名 (声未設定・旧 project migration 用)。
pub const DEFAULT_SINGER_NAME: &str = "中国うさぎ";
pub const DEFAULT_STYLE_NAME: &str = "ノーマル";
/// VOICEVOX frame rate (24000 Hz / 256 samples)。口パク (`crate::lipsync`) の frame_length →
/// beat 変換、talk phoneme の秒 → frame 変換 (daw_gui client) でも参照する。
pub const FRAME_RATE: f64 = 93.75;
/// 単体 query ([`build_sing_query`]) の前後に置く無音の frame 数 (立ち上がりと余韻の入る所)。フレーズの配置は
/// [`sing_head_beat`] 経由でこの値を差し引く。エンジンへ投げる塊 query の端は
/// [`crate::voicevox_phrase::PHRASE_PAD_FRAMES`]。
pub const REST_FRAMES: u32 = 10;
/// 休符 (無音) の音素名。
pub const REST_PHONEME: &str = "pau";

/// (talk) `/audio_query` 応答の `prePhonemeLength` に **必ず上書きする** 値 (秒)。
///
/// engine 既定 (0.1s) のままだと合成 WAV の先頭に無音が入り、しかもその長さは
/// `speedScale` で割られる (話速 0.5 → 202.7ms / 1.0 → 96.0ms / 1.5 → 64.0ms)。
/// 「クリップ位置 = 発話開始」を話速に依らず保つため 0 にして無音を **推定せず消す**。
/// 合成側 (`daw_plugin_host::builtin::voicevox_synth::talk_synthesis_body`) と口パク側
/// (`daw_gui::voicevox_client::parse_talk_phonemes`) が同じ値を見る SSoT
/// (r.md #39)。`postPhonemeLength` は余韻なので engine 既定のまま。
pub const TALK_PRE_PHONEME_LENGTH: f64 = 0.0;

// ---------------------------------------------------------------------------
// frame ↔ beat / sample 変換 (FRAME_RATE を持つここが SSoT)
// ---------------------------------------------------------------------------

/// VOICEVOX frame 数 → beats。`beats = frames / FRAME_RATE * bpm / 60`。
#[must_use]
pub fn frames_to_beats(frames: f64, bpm: f32) -> f64 {
    frames / FRAME_RATE * f64::from(bpm) / 60.0
}

/// VOICEVOX frame 数 → 合成 WAV の sample 数 (1 frame = `sample_rate / FRAME_RATE` sample)。
#[must_use]
pub fn frames_to_samples(frames: f64, sample_rate: u32) -> f64 {
    frames / FRAME_RATE * f64::from(sample_rate)
}

/// (talk) `prePhonemeLength` 由来の先頭無音の frame 数。engine は秒を frame に
/// 丸めてから合成するので、実際の無音長は `round(pre / speed * FRAME_RATE)` frame。
/// 配置 (plugin_host) と口パク (daw_gui) が同じ量を差し引くための SSoT。
/// [`TALK_PRE_PHONEME_LENGTH`] が 0 の現行設定では常に 0。
#[must_use]
pub fn talk_pre_silence_frames(speed_scale: f32) -> u32 {
    let speed = f64::from(speed_scale).max(0.01);
    (TALK_PRE_PHONEME_LENGTH / speed * FRAME_RATE).round().max(0.0) as u32
}

// ---------------------------------------------------------------------------
// Phoneme (lip-sync 用、docs/plan_pakupaku.md §5)
// ---------------------------------------------------------------------------

/// VOICEVOX が返す 1 phoneme とその長さ (VOICEVOX frame 単位、`FRAME_RATE` = 93.75fps)。
/// `phoneme` は `"a"`/`"i"`/.../`"N"`/`"cl"`/`"pau"` や子音記号。client (daw_gui) が
/// `sing_frame_audio_query` / `audio_query` 応答から組み、`crate::lipsync` が beat へ配置する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Phoneme {
    pub phoneme: String,
    pub frame_length: u32,
}

// ---------------------------------------------------------------------------
// Query builder (sing) — フレーズ分割 / 塊 query / フレーズの配置とキャッシュ鍵 / 鍵盤プレビューが共用
// ---------------------------------------------------------------------------

/// 重なり解決後に query へ載る note 1 件の **絶対 frame 位置**
/// (query 先頭 = frame 0、先頭 rest 込み)。プロセス内の計算専用で IPC を渡らない
/// (`common/build.rs` の `WIRE_SOURCES` に voicevox.rs は入っていない)。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NotePlacement {
    /// 入力 `notes` 内の index。
    pub index: usize,
    /// 音が始まる絶対 frame。
    pub start_frame: i64,
    /// 音が終わる絶対 frame (排他)。重なり切り詰め後の実値。
    pub end_frame: i64,
}

/// [`build_sing_query`] の出力。
///
/// `notes` の frame 位置は合成 WAV / phoneme 列の実位置そのもので、sample 位置は
/// [`frames_to_samples`] で得られる。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SingQuery {
    /// `POST /sing_frame_audio_query` に渡す JSON body。
    pub json: String,
    /// query 内の出現順 (= start_frame 昇順)。歌詞・長さ・重なりの都合で
    /// query に載らなかった note は含まれない。
    pub notes: Vec<NotePlacement>,
    /// 末尾まで歌詞解決したあとの「持ち越し母音」。長音符「ー」を
    /// フレーズ / 塊をまたいで解決するため、次の query 構築へ引き渡す。
    pub carry_out: Option<char>,
}

/// query に載せる note の最短 (frame)。
///
/// 1 frame の note か休符の次に子音が来ると、エンジンは子音の長さを 0 に丸めて音素の数と合わなくなり、**楽譜全体を 500 で
/// 落とす** (`_calc_phoneme_lengths`。0.25.2 と 0.27.0 で確かめた。2 frame なら通る)。
const MIN_NOTE_FRAMES: i64 = 2;
/// 休符にする隙間の最短 (frame)。これより短い隙間は、手前の note を次の頭まで伸ばして埋める — 次の note の子音が入らないので、
/// 休符にしても子音が潰れるだけ (音の長さが少し短い MIDI を取り込むと、note のたびにできる)。
pub(crate) const MIN_REST_FRAMES: i64 = 3;

/// query に載る (= 実際に歌われる) note か。長さ 0 / pitch 0 は VOICEVOX に渡せない。
fn is_sung(n: &Note) -> bool {
    n.duration_beats > 0.0 && n.pitch > 0
}

/// 単体 query の **frame 0** が来る beat。[`build_sing_query`] は基準 note (query に載る最初の
/// note) の [`REST_FRAMES`] 手前から書き出すので、この beat を先頭に置けば
/// 揃う (r.md #39: 「buffer index = 曲位置」の単一契約)。
#[must_use]
pub fn sing_head_beat(base_beat: f64, bpm: f32) -> f64 {
    base_beat - frames_to_beats(f64::from(REST_FRAMES), bpm)
}

/// 基準 note からの拍オフセット → VOICEVOX frame **位置**。
///
/// 位置変換なので **下限クランプを持たない**。旧 `seconds_to_frames` は長さ用の
/// `.max(1.0)` を位置変換にも適用しており、先頭 note の位置 0 が 1 に化けて
/// 2 音目以降が丸ごと 1 frame (= 10.7ms) 早まっていた (r.md #39 原因 1)。
/// 長さの下限は [`place_sing_notes`] が担う。
///
/// 丸める前に計算誤差を落とす。落とさないと、ちょうど .5 frame に乗る位置が最後の 1 桁で上下に割れ、つながった三連符の間に
/// 1 frame の隙間ができたり、クリップを動かしただけで長さが変わって歌い直しになったりする。
pub(crate) fn beat_offset_to_frame(beat_offset: f64, seconds_per_beat: f64) -> i64 {
    let frames = beat_offset * seconds_per_beat * FRAME_RATE;
    ((frames * 1e6).round() / 1e6).round() as i64
}

/// `key=null` の rest エントリ。
fn rest_entry(id: &str, frames: i64) -> String {
    format!(r#"{{"id":"{id}","key":null,"frame_length":{frames},"lyric":""}}"#)
}

/// Builds the JSON body for `POST /sing_frame_audio_query`.
///
/// **絶対 frame 位置ベース**: まず各 note の位置 / 終端を「基準 note からの拍オフセット
/// を frame へ丸めた絶対値」で確定し、その後に frame_length 列 (rest + note の並び) へ
/// 落とす。これにより「重なった note」「1 frame 未満の note」があっても **以降の note
/// 位置が押し出されない** (旧実装は telescoping が壊れて累積ずれを起こしていた)。
///
/// 重なりは Reaper 流に **前の note を次の開始で切り詰める**。切り詰めで [`MIN_NOTE_FRAMES`] 未満に
/// なった note は落とす (押し出さずに長さを確保する方法が他に無いため)。
///
/// 残差は VOICEVOX の 93.75fps 分解能そのもの (±0.5 frame = ±5.33ms、バイアス 0) で、
/// これは VOICEVOX 本体エディタと同じ精度。
pub fn build_sing_query(notes: &[Note], bpm: f32) -> SingQuery {
    build_sing_query_with(notes, bpm, None)
}

/// 単体 query の全部入り builder。[`build_sing_query`] はこれに `carry_in = None` で
/// 委譲する (**実装は 1 本だけ**)。
///
/// 端 rest は常に [`REST_FRAMES`] — フレーズの配置 ([`sing_head_beat`]) がこの値に
/// 乗っているので、単体 query 側では**可変にしない**。塊 query
/// ([`crate::voicevox_phrase::build_chunk_query`]) だけが [`emit_sing_query`] へ別の
/// 端 rest を渡す。
///
/// `carry_in` は「フレーズ先頭で有効な持ち越し母音」。長音符「ー」だけの note は
/// 直前 note の母音へ解決されるので、フレーズに割ったときはこれを引き継がないと
/// 先頭が裸の「ー」であるフレーズが fallback の「あ」になり **歌詞が変わる**。
#[must_use]
pub fn build_sing_query_with(notes: &[Note], bpm: f32, carry_in: Option<char>) -> SingQuery {
    let placements = place_sing_notes(notes, bpm, i64::from(REST_FRAMES));
    emit_sing_query(notes, &placements, i64::from(REST_FRAMES), carry_in)
}

/// notes を `start_beat` 昇順に整列し、Reaper 流の重なり解決 (前の note を次の開始で
/// 切り詰める / 切り詰めで [`MIN_NOTE_FRAMES`] 未満に潰れたら落とす、押し出しはしない) と
/// 短い隙間の穴埋め ([`MIN_REST_FRAMES`]) を掛けて **絶対 frame 位置**を確定する。
///
/// `edge_rest_frames` は query 先頭に置く無音の長さ (= 全 placement に一律で足される
/// オフセット。隙間の有無には影響しない)。
///
/// [`build_sing_query_with`] / [`crate::voicevox_phrase::split_into_phrases`] /
/// [`crate::voicevox_phrase::build_chunk_query`] の共通前段。3 者が同じ
/// 「どの note が載るか」「どこで隙間ゼロか」を見るための SSoT。
#[must_use]
pub fn place_sing_notes(notes: &[Note], bpm: f32, edge_rest_frames: i64) -> Vec<NotePlacement> {
    // Sort notes by start_beat — `ClipContent.notes` is unordered by contract, and this
    // builder requires monotonic timing. 安定ソートなので同時刻は入力順を保つ。
    let mut sorted: Vec<(usize, &Note)> = notes
        .iter()
        .enumerate()
        .filter(|(_, n)| is_sung(n))
        .collect();
    sorted.sort_by(|a, b| {
        a.1.start_beat
            .partial_cmp(&b.1.start_beat)
            .unwrap_or(std::cmp::Ordering::Equal)
    });

    let Some(&(_, first)) = sorted.first() else {
        return Vec::new();
    };

    let seconds_per_beat = 60.0 / f64::from(bpm);
    let base_beat = first.start_beat;
    // bpm <= 0 の壊れた song では `seconds_per_beat` が inf になり frame が飽和するので、
    // 先頭 rest の加算も saturating で回す (panic させない)。
    let pos_of = |beat: f64| {
        edge_rest_frames.saturating_add(beat_offset_to_frame(beat - base_beat, seconds_per_beat))
    };

    let mut kept: Vec<NotePlacement> = Vec::with_capacity(sorted.len());
    for (idx, note) in sorted {
        let pos = pos_of(note.start_beat);
        let end = pos_of(note.start_beat + note.duration_beats);
        // 位置は f64 → i64 の飽和キャストなので、壊れた project の巨大な start_beat でも panic しないよう
        // saturating で回す。
        while let Some(prev) = kept.last_mut() {
            // 重なっていれば pos まで切り詰め、休符にならない短い隙間なら pos まで伸ばす。
            if pos.saturating_sub(prev.end_frame) < MIN_REST_FRAMES {
                prev.end_frame = pos;
            }
            if prev.end_frame.saturating_sub(prev.start_frame) >= MIN_NOTE_FRAMES {
                break;
            }
            kept.pop();
        }
        kept.push(NotePlacement {
            index: idx,
            start_frame: pos,
            end_frame: end.max(pos.saturating_add(MIN_NOTE_FRAMES)),
        });
    }
    kept
}

/// 確定済み placement 列から `/sing_frame_audio_query` の body を組む
/// (前後の端 rest + 隙間 rest の挿入、長音符「ー」の解決、JSON 文字列化)。
///
/// `placements` は **`start_frame` 昇順・区間が重ならない**こと。`index` は `notes` への
/// index で、**`notes` の並びが `placements` の順である必要は無い**
/// (塊 query は複数フレーズの placement を連結して渡す)。
///
/// 戻り値の [`SingQuery::carry_out`] は末尾時点の持ち越し母音。
pub(crate) fn emit_sing_query(
    notes: &[Note],
    placements: &[NotePlacement],
    edge_rest_frames: i64,
    carry_in: Option<char>,
) -> SingQuery {
    let mut parts: Vec<String> = Vec::with_capacity(placements.len() * 2 + 2);
    let rest = edge_rest_frames;

    // Leading rest (gives the synth a moment of silence for the attack).
    parts.push(rest_entry("rest_start", rest));

    // 長音「ー」を「直前の母音を伸ばす」で解決するため、直前ノートの母音を持ち越す。
    // フレーズ分割では前フレーズ末尾の母音が `carry_in` で入ってくる。
    let mut carried_vowel: Option<char> = carry_in;
    let mut cursor = rest;
    for (i, p) in placements.iter().enumerate() {
        if p.start_frame > cursor {
            parts.push(rest_entry(
                &format!("rest{i}"),
                p.start_frame.saturating_sub(cursor),
            ));
        }
        // 長音符「ー」は VOICEVOX の sing 合成が単独歌詞として弾く (400
        // `lyricが不正です: ー`)。直前の母音へ解決してから流す。
        let lyric = resolve_sing_lyric(notes[p.index].lyric.as_deref(), &mut carried_vowel);
        parts.push(format!(
            r#"{{"id":"note{}","key":{},"frame_length":{},"lyric":{}}}"#,
            i,
            notes[p.index].pitch,
            p.end_frame.saturating_sub(p.start_frame),
            serde_json::Value::from(lyric)
        ));
        cursor = p.end_frame;
    }

    // Trailing rest
    parts.push(rest_entry("rest_end", rest));

    SingQuery {
        json: format!(r#"{{"notes":[{}]}}"#, parts.join(",")),
        notes: placements.to_vec(),
        carry_out: carried_vowel,
    }
}

/// `notes` を順に歌詞解決したときの、末尾時点の持ち越し母音。
/// query を組まずに carry だけ先送りしたいとき (フレーズ分割器) に使う。
///
/// `notes` は **query に載る順** (= `place_sing_notes` が返した順) であること。
#[must_use]
pub fn carry_vowel_after(notes: &[Note], carry_in: Option<char>) -> Option<char> {
    let mut carried = carry_in;
    for n in notes {
        // 戻り値は捨てる (別実装にしない — 解決規則の SSoT は resolve_sing_lyric)。
        let _ = resolve_sing_lyric(n.lyric.as_deref(), &mut carried);
    }
    carried
}

/// 長音符 (prolonged sound mark、全角 U+30FC)。 歌詞に置くと「直前の母音を伸ばす」
/// (`resolve_sing_lyric`)。 歌詞の本文の無いクリップでノートを割ったときの、後ろの片の
/// 歌詞もこれ (`MidiContent::split_notes`)。
pub const PROLONGED_SOUND_MARK: char = 'ー';

/// 長音符 (prolonged sound mark)。全角 `ー` (U+30FC) と半角 `ｰ` (U+FF70)。
fn is_prolongation(ch: char) -> bool {
    matches!(ch, PROLONGED_SOUND_MARK | 'ｰ')
}

/// 仮名 1 文字の母音を **ひらがな母音** (あ/い/う/え/お) で返す。母音を持たない
/// 文字 (ん/っ/長音符/非仮名) は `None`。長音「ー」を直前の母音へ解決するために使う。
/// 濁点・半濁点・小書き・カタカナも同じ母音へ畳む (例: `ぎゃ`→`あ`, `シュ`→`う`)。
pub fn kana_vowel(ch: char) -> Option<char> {
    match ch {
        'あ' | 'か' | 'さ' | 'た' | 'な' | 'は' | 'ま' | 'や' | 'ら' | 'わ' | 'が' | 'ざ' | 'だ'
        | 'ば' | 'ぱ' | 'ぁ' | 'ゃ' | 'ゎ' | 'ア' | 'カ' | 'サ' | 'タ' | 'ナ' | 'ハ' | 'マ' | 'ヤ'
        | 'ラ' | 'ワ' | 'ガ' | 'ザ' | 'ダ' | 'バ' | 'パ' | 'ァ' | 'ャ' | 'ヮ' => Some('あ'),
        'い' | 'き' | 'し' | 'ち' | 'に' | 'ひ' | 'み' | 'り' | 'ぎ' | 'じ' | 'ぢ' | 'び' | 'ぴ'
        | 'ぃ' | 'ゐ' | 'イ' | 'キ' | 'シ' | 'チ' | 'ニ' | 'ヒ' | 'ミ' | 'リ' | 'ギ' | 'ジ' | 'ヂ'
        | 'ビ' | 'ピ' | 'ィ' | 'ヰ' => Some('い'),
        'う' | 'く' | 'す' | 'つ' | 'ぬ' | 'ふ' | 'む' | 'ゆ' | 'る' | 'ぐ' | 'ず' | 'づ' | 'ぶ'
        | 'ぷ' | 'ぅ' | 'ゅ' | 'ゔ' | 'ウ' | 'ク' | 'ス' | 'ツ' | 'ヌ' | 'フ' | 'ム' | 'ユ' | 'ル'
        | 'グ' | 'ズ' | 'ヅ' | 'ブ' | 'プ' | 'ゥ' | 'ュ' | 'ヴ' => Some('う'),
        'え' | 'け' | 'せ' | 'て' | 'ね' | 'へ' | 'め' | 'れ' | 'げ' | 'ぜ' | 'で' | 'べ' | 'ぺ'
        | 'ぇ' | 'ゑ' | 'エ' | 'ケ' | 'セ' | 'テ' | 'ネ' | 'ヘ' | 'メ' | 'レ' | 'ゲ' | 'ゼ' | 'デ'
        | 'ベ' | 'ペ' | 'ェ' | 'ヱ' => Some('え'),
        'お' | 'こ' | 'そ' | 'と' | 'の' | 'ほ' | 'も' | 'よ' | 'ろ' | 'を' | 'ご' | 'ぞ' | 'ど'
        | 'ぼ' | 'ぽ' | 'ぉ' | 'ょ' | 'オ' | 'コ' | 'ソ' | 'ト' | 'ノ' | 'ホ' | 'モ' | 'ヨ' | 'ロ'
        | 'ヲ' | 'ゴ' | 'ゾ' | 'ド' | 'ボ' | 'ポ' | 'ォ' | 'ョ' => Some('お'),
        _ => None,
    }
}

/// 歌唱クエリ用に 1 note の歌詞を解決する (歌詞の無い note は「ら」)。VOICEVOX の `sing_frame_audio_query` は
/// 各 note の歌詞に有効な 1 モーラを要求し、1 つでも違えば**楽譜全体を 400 で弾く**。だから歌詞に紛れた空白と改行は落とし、
/// 裸の長音符「ー」は発声可能な仮名へ変換する:
///
/// - 「ー」単独 (= 音を伸ばす継続 note) → 直前ノートで伸ばしている音 (`ら`→`あ`, `き`→`い`, `ん`→`ん`)。
///   直前が無い / 取れない場合は `あ` にフォールバック。
/// - 通常の歌詞 → そのまま流し、末尾仮名を伸ばしたときの音を憶える。
/// - 歌詞中に「ー」が混じる 1 note (例: `らー`) → 長音符を落として実仮名部分を返す
///   (その note 自身の frame_length が伸ばしを表現するので、母音の再掲は不要)。
fn resolve_sing_lyric(raw: Option<&str>, carried: &mut Option<char>) -> String {
    let lyric: String =
        raw.unwrap_or_default().chars().filter(|c| !c.is_whitespace() && !c.is_control()).collect();
    if lyric.is_empty() {
        *carried = Some('あ');
        return "ら".to_string();
    }
    let sung: String = lyric.chars().filter(|c| !is_prolongation(*c)).collect();
    if sung.is_empty() {
        return carried.unwrap_or('あ').to_string();
    }
    let held = |c: char| if matches!(c, 'ん' | 'ン') { Some('ん') } else { kana_vowel(c) };
    if let Some(v) = sung.chars().filter_map(held).next_back() {
        *carried = Some(v);
    }
    sung
}

// ---------------------------------------------------------------------------
// Helpers (client / synth 共用)
// ---------------------------------------------------------------------------

/// 合成 WAV の出力 sample rate。クエリの応答はエンジンの既定 (24 kHz) を言ってくるので、合成に渡す前に必ずこの値へ
/// 上書きする。
pub const OUTPUT_SAMPLE_RATE: u32 = 48_000;

/// Minimal URL-encoding for query parameters (talk の `/audio_query?text=` で使う)。
/// daw_gui (口パクの音素・読み) と daw_plugin_host (合成) が共用。
pub fn urlencoding_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            _ => {
                out.push_str(&format!("%{:02X}", b));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// 歌詞のモーラ分割
// ---------------------------------------------------------------------------

/// 歌詞テキストをモーラ単位の Vec に分割する。
///
/// VOICEVOX sing API は「1 note = 1 モーラ」 を前提とするため、 ユーザー入力
/// 「あいうえ」 を 4 note に分配する用途や、 入力検証用途に使う。
///
/// **ルール**:
///
/// - 基本: 1 char = 1 モーラ
/// - **小書き仮名** (ぁぃぅぇぉ ゃゅょ っ ァィゥェォ ャュョ ッ) は **直前の char と結合**
///   して 1 モーラ。 例: "きゃ" は 1 モーラ、 "しゅんかん" は 4 モーラ ("しゅ" / "ん"
///   / "か" / "ん")
/// - 行頭が小書き仮名 (= 結合先が無い) の場合は単独で 1 モーラ
/// - ASCII / 漢字 / 空白は 1 char = 1 モーラ (拗音判定はせず passthrough)
pub fn split_into_morae(text: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for ch in text.chars() {
        if is_small_kana(ch) && !out.is_empty() {
            out.last_mut().unwrap().push(ch);
        } else {
            out.push(ch.to_string());
        }
    }
    out
}

pub(crate) fn is_small_kana(ch: char) -> bool {
    matches!(
        ch,
        // ひらがな小書き
        'ぁ' | 'ぃ' | 'ぅ' | 'ぇ' | 'ぉ' | 'ゃ' | 'ゅ' | 'ょ' | 'っ' | 'ゎ'
        // カタカナ小書き
        | 'ァ' | 'ィ' | 'ゥ' | 'ェ' | 'ォ' | 'ャ' | 'ュ' | 'ョ' | 'ッ' | 'ヮ'
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::Note;
    use serde_json::Value;

    fn parse_query(q: &SingQuery) -> Vec<(Option<i64>, i64, String)> {
        let v: Value = serde_json::from_str(&q.json).expect("query is not valid JSON");
        v["notes"]
            .as_array()
            .expect("notes is not an array")
            .iter()
            .map(|n| {
                let key = n["key"].as_i64();
                let frame = n["frame_length"].as_i64().unwrap_or(0);
                let lyric = n["lyric"].as_str().unwrap_or("").to_string();
                (key, frame, lyric)
            })
            .collect()
    }

    #[test]
    fn empty_clip_yields_two_rests() {
        let notes: Vec<Note> = Vec::new();
        let q = build_sing_query(&notes, 120.0);
        let entries = parse_query(&q);
        assert_eq!(entries.len(), 2);
        assert!(entries.iter().all(|e| e.0.is_none()));
    }

    #[test]
    fn single_note_emits_rest_note_rest() {
        let notes = vec![Note {
            id: 0,
            start_beat: 0.0,
            duration_beats: 1.0,
            pitch: 60,
            velocity: 100,
            lyric: Some("ら".into()),
            muted: false,
            probability: 100,
        }];
        let q = build_sing_query(&notes, 120.0);
        let entries = parse_query(&q);
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].0, None);
        assert_eq!(entries[1].0, Some(60));
        assert_eq!(entries[1].2, "ら");
        assert_eq!(entries[2].0, None);
    }

    #[test]
    fn gap_between_notes_emits_rest_in_between() {
        let notes = vec![
            Note {
                id: 0,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 60,
                velocity: 100,
                lyric: Some("こ".into()),
                muted: false,
                probability: 100,
            },
            Note {
                id: 0,
                start_beat: 2.0,
                duration_beats: 1.0,
                pitch: 62,
                velocity: 100,
                lyric: Some("ん".into()),
                muted: false,
                probability: 100,
            },
        ];
        let q = build_sing_query(&notes, 120.0);
        let entries = parse_query(&q);
        // rest_start, note0, gap_rest, note1, rest_end
        assert_eq!(entries.len(), 5);
        assert_eq!(entries[1].0, Some(60));
        assert_eq!(entries[2].0, None);
        assert!(entries[2].1 > 0, "gap rest must have non-zero frame_length");
        assert_eq!(entries[3].0, Some(62));
    }

    #[test]
    fn touching_notes_emit_no_extra_rest() {
        let notes = vec![
            Note {
                id: 0,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 60,
                velocity: 100,
                lyric: Some("こ".into()),
                muted: false,
                probability: 100,
            },
            Note {
                id: 0,
                start_beat: 1.0,
                duration_beats: 1.0,
                pitch: 62,
                velocity: 100,
                lyric: Some("ん".into()),
                muted: false,
                probability: 100,
            },
        ];
        let q = build_sing_query(&notes, 120.0);
        let entries = parse_query(&q);
        // rest_start, note0, note1, rest_end — no rest between notes.
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[1].0, Some(60));
        assert_eq!(entries[2].0, Some(62));
    }

    #[test]
    fn lyric_with_quotes_is_escaped() {
        let notes = vec![Note {
            id: 0,
            start_beat: 0.0,
            duration_beats: 1.0,
            pitch: 60,
            velocity: 100,
            lyric: Some("\"a\"".into()),
            muted: false,
            probability: 100,
        }];
        let q = build_sing_query(&notes, 120.0);
        // Must remain valid JSON despite embedded quotes.
        let _: Value = serde_json::from_str(&q.json).expect("invalid JSON output");
    }

    /// 歌詞ヘルパ: pitch/duration は固定で lyric だけ変えて query を作る。
    fn note_with_lyric(start_beat: f64, lyric: &str) -> Note {
        Note {
            id: 0,
            start_beat,
            duration_beats: 1.0,
            pitch: 60,
            velocity: 100,
            lyric: Some(lyric.into()),
            muted: false,
            probability: 100,
        }
    }

    #[test]
    fn lone_prolongation_resolves_to_previous_vowel() {
        // 「ら」「ー」「ー」→ ら / あ / あ (裸の「ー」を弾かせない)。
        let notes = vec![
            note_with_lyric(0.0, "ら"),
            note_with_lyric(1.0, "ー"),
            note_with_lyric(2.0, "ー"),
        ];
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        let lyrics: Vec<&str> = entries.iter().map(|e| e.2.as_str()).collect();
        assert_eq!(lyrics, vec!["", "ら", "あ", "あ", ""]);
    }

    #[test]
    fn prolongation_uses_consonant_row_vowel() {
        // 「き」→い, 「く」→う, 「け」→え, 「こ」→お の各行を伸ばす。
        for (base, vowel) in [("き", "い"), ("く", "う"), ("け", "え"), ("こ", "お")] {
            let notes = vec![note_with_lyric(0.0, base), note_with_lyric(1.0, "ー")];
            let entries = parse_query(&build_sing_query(&notes, 120.0));
            assert_eq!(entries[2].2, vowel, "base={base} should hold vowel {vowel}");
        }
    }

    #[test]
    fn leading_prolongation_falls_back_to_a() {
        // 直前が無い先頭「ー」→ あ (フォールバック)。合成を止めないための保険。
        let notes = vec![note_with_lyric(0.0, "ー")];
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        assert_eq!(entries[1].2, "あ");
    }

    #[test]
    fn small_kana_mora_vowel_and_inline_prolongation() {
        // 拗音末尾の母音で伸ばす: 「きゃ」→あ。1 note 内混在「らー」→「ら」。
        let notes = vec![note_with_lyric(0.0, "きゃ"), note_with_lyric(1.0, "ー")];
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        assert_eq!(entries[1].2, "きゃ");
        assert_eq!(entries[2].2, "あ");

        let notes = vec![note_with_lyric(0.0, "らー")];
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        assert_eq!(entries[1].2, "ら");
    }

    #[test]
    fn no_bare_prolongation_survives_in_query() {
        // どんな並びでも出力 JSON に裸の「ー」を残さない (= 400 の根絶)。
        let notes = vec![
            note_with_lyric(0.0, "ー"), // 直前が無い → あ
            note_with_lyric(1.0, "ん"),
            note_with_lyric(2.0, "ー"), // → ん
            note_with_lyric(3.0, "そ"),
            note_with_lyric(4.0, "ー"), // → お
        ];
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        let lyrics: Vec<&str> = entries.iter().map(|e| e.2.as_str()).collect();
        assert_eq!(lyrics, ["", "あ", "ん", "ん", "そ", "お", ""]);
    }

    /// 1 音の歌詞に紛れた空白や改行で、楽譜全体が弾かれない (MIDI の歌詞は空白で区切ってあることがある)。
    #[test]
    fn stray_characters_never_reach_the_query() {
        let notes = [" さ", "し\r\n", " ", "\"", "\\"].iter().enumerate();
        let notes: Vec<Note> = notes.map(|(i, l)| note_with_lyric(i as f64, l)).collect();
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        let lyrics: Vec<&str> = entries.iter().map(|e| e.2.as_str()).collect();
        assert_eq!(lyrics, ["", "さ", "し", "ら", "\"", "\\", ""]);
    }

    #[test]
    fn unsorted_notes_are_sorted_before_emitting() {
        let notes = vec![
            Note {
                id: 0,
                start_beat: 2.0,
                duration_beats: 1.0,
                pitch: 64,
                velocity: 100,
                lyric: Some("に".into()),
                muted: false,
                probability: 100,
            },
            Note {
                id: 0,
                start_beat: 0.0,
                duration_beats: 1.0,
                pitch: 60,
                velocity: 100,
                lyric: Some("こ".into()),
                muted: false,
                probability: 100,
            },
        ];
        let q = build_sing_query(&notes, 120.0);
        let entries = parse_query(&q);
        // After sort: rest, note(60,こ), gap_rest, note(64,に), rest
        assert_eq!(entries[1].0, Some(60));
        assert_eq!(entries[3].0, Some(64));
    }

    // ---- 絶対 frame 位置 (r.md #39) -----------------------------------------

    /// pitch/lyric 固定で位置と長さだけ変える helper。
    fn note_at(start_beat: f64, duration_beats: f64) -> Note {
        Note {
            id: 0,
            start_beat,
            duration_beats,
            pitch: 60,
            velocity: 100,
            lyric: Some("ら".into()),
            muted: false,
            probability: 100,
        }
    }

    /// 各 note の理論 frame 位置 (丸め前)。`REST_FRAMES + 拍オフセット × 秒 × 93.75`。
    fn ideal_frame(start_beat: f64, base_beat: f64, bpm: f64) -> f64 {
        f64::from(REST_FRAMES) + (start_beat - base_beat) * (60.0 / bpm) * FRAME_RATE
    }

    /// `(index, start_frame)` の一覧 (旧 `note_frames` と同じ形の期待値を書くため)。
    fn starts(q: &SingQuery) -> Vec<(usize, i64)> {
        q.notes.iter().map(|p| (p.index, p.start_frame)).collect()
    }

    #[test]
    fn note_positions_are_absolute_with_no_systematic_bias() {
        // 旧実装は `seconds_to_frames` の `.max(1.0)` が先頭 note の位置 0 を 1 に
        // 化けさせ、2 音目以降が丸ごと 1 frame (10.7ms) 早まっていた (r.md #39 原因 1)。
        // 位置は絶対 frame へ丸めるだけなので、誤差は ±0.5 frame・バイアス 0 になる。
        let notes: Vec<Note> = (0..4).map(|i| note_at(f64::from(i), 1.0)).collect();
        let q = build_sing_query(&notes, 120.0);
        assert_eq!(starts(&q), vec![(0, 10), (1, 57), (2, 104), (3, 151)]);
        // 隙間ゼロで続くので、各 note の終端は次の開始と一致する (= 1 フレーズ)。
        assert_eq!(q.notes[0].end_frame, q.notes[1].start_frame);
        assert_eq!(q.notes[2].end_frame, q.notes[3].start_frame);
        for p in &q.notes {
            let ideal = ideal_frame(notes[p.index].start_beat, 0.0, 120.0);
            let frame = p.start_frame;
            assert!(
                (frame as f64 - ideal).abs() <= 0.5,
                "note {}: frame={frame} ideal={ideal}",
                p.index
            );
        }
    }

    #[test]
    fn rests_between_notes_do_not_accumulate_error() {
        // 休符を挟んでも誤差が積み上がらない (旧実装は休符ごとに更にずれた)。
        let starts_beats = [0.0, 1.5, 3.0, 4.5];
        let notes: Vec<Note> = starts_beats.iter().map(|&s| note_at(s, 1.0)).collect();
        let q = build_sing_query(&notes, 120.0);
        for p in &q.notes {
            let ideal = ideal_frame(starts_beats[p.index], 0.0, 120.0);
            let frame = p.start_frame;
            assert!(
                (frame as f64 - ideal).abs() <= 0.5,
                "note {}: frame={frame} ideal={ideal}",
                p.index
            );
            // 休符を挟むので終端は次の開始より手前 (= フレーズ境界になる)。
            assert!(p.end_frame > p.start_frame);
        }
        // 先頭 note は必ず REST_FRAMES ちょうど。
        assert_eq!(starts(&q)[0], (0, i64::from(REST_FRAMES)));
        assert!(q.notes[0].end_frame < q.notes[1].start_frame);
    }

    #[test]
    fn overlapping_notes_truncate_the_previous_without_pushing_later_ones() {
        // note0 [0,2) に note1 [1.5,2.5) が食い込む。前を切り詰めるだけで、
        // note1 の位置は絶対値のまま (旧実装は rest を入れず telescoping が壊れ、
        // 重なった分だけ以降が後ろへずれていた = r.md #39 付随 (b))。
        let notes = vec![note_at(0.0, 2.0), note_at(1.5, 1.0)];
        let q = build_sing_query(&notes, 120.0);
        assert_eq!(starts(&q), vec![(0, 10), (1, 80)]);
        let entries = parse_query(&q);
        // rest_start(10), note0(70 = 80-10), note1(47), rest_end(10)。gap rest 無し。
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[1].1, 70, "前 note が次の開始で切り詰められる");
        assert_eq!(entries[2].1, 47);
    }

    #[test]
    fn note_placements_report_truncated_end_frames() {
        // 重なる 2 note では、前の `end_frame` が次の `start_frame` へ切り詰められた
        // **実値**になる (切り出し窓を決めるのにこれが要る)。
        let notes = vec![note_at(0.0, 2.0), note_at(1.5, 1.0)];
        let placed = place_sing_notes(&notes, 120.0, i64::from(REST_FRAMES));
        assert_eq!(placed.len(), 2);
        assert_eq!(placed[0].end_frame, placed[1].start_frame);
        assert_eq!(placed[0].end_frame, 80);
        // 後ろの note は切り詰められないので理論終端のまま (1.5+1.0 拍 = 127)。
        assert_eq!(placed[1].end_frame, 127);
    }

    /// エンジンが受け付けない長さ (1 frame の note・休符) は、どんな並びでも query に載せない。位置は動かさない。
    #[test]
    fn nothing_too_short_for_the_engine_reaches_the_query() {
        let f = |frames: f64| frames_to_beats(frames, 120.0);
        // 1 frame 未満の note は 2 frame に延ばし、次の note の位置は押し出さない。
        let q = build_sing_query(&[note_at(0.0, 0.005), note_at(1.0, 1.0)], 120.0);
        assert_eq!(starts(&q), vec![(0, 10), (1, 57)]);
        assert_eq!(q.notes[0].end_frame, 12);
        // 短い隙間 (0〜2 frame) は手前の note を伸ばして埋め、3 frame からは休符にする。
        for (gap, end) in [(0.0, 30), (1.0, 31), (2.0, 32), (3.0, 30)] {
            let q = build_sing_query(&[note_at(0.0, f(20.0)), note_at(f(20.0 + gap), 1.0)], 120.0);
            assert_eq!(q.notes[0].end_frame, end, "隙間 {gap} frame");
        }
        // 次の頭で 1 frame に潰れる note は落とし、空いた所は手前の note が埋める。
        let q = build_sing_query(&[note_at(0.0, f(20.0)), note_at(f(20.0), 1.0), note_at(f(21.0), 1.0)], 120.0);
        assert_eq!(starts(&q), vec![(0, 10), (2, 31)]);
        assert_eq!(q.notes[0].end_frame, 31);
    }

    /// つながった三連符の間に、計算誤差の隙間ができない。BPM 100 の 8 分三連は 7 音目の頭がちょうど 112.5 frame で、6 音目の
    /// 終わりは最後の 1 桁だけ小さい。
    #[test]
    fn rounding_never_opens_a_gap_between_touching_notes() {
        let third = 1.0 / 3.0;
        for bpm in 60..=200u8 {
            let notes: Vec<Note> = (0..96).map(|i| note_at(f64::from(i) * third, third)).collect();
            let placed = place_sing_notes(&notes, f32::from(bpm), 0);
            assert_eq!(placed.len(), notes.len());
            assert!(placed.windows(2).all(|w| w[0].end_frame == w[1].start_frame), "BPM {bpm}");
        }
    }

    #[test]
    fn notes_starting_at_the_same_frame_drop_the_collapsed_one() {
        // 同時刻 2 note (VOICEVOX sing は単声)。切り詰めで 0 frame になる方を落とし、
        // 後続位置は保つ (押し出すと以降が全部ずれるため)。
        let notes = vec![note_at(0.0, 1.0), note_at(0.0, 2.0), note_at(2.0, 1.0)];
        let q = build_sing_query(&notes, 120.0);
        assert_eq!(starts(&q), vec![(1, 10), (2, 104)]);
    }

    #[test]
    fn unsingable_notes_do_not_set_the_base() {
        // 長さ 0 / pitch 0 は query に載らないので基準にもならない。
        let mut zero_len = note_at(0.0, 0.0);
        zero_len.pitch = 60;
        let mut no_pitch = note_at(0.5, 1.0);
        no_pitch.pitch = 0;
        let notes = vec![zero_len, no_pitch, note_at(2.0, 1.0)];
        assert_eq!(starts(&build_sing_query(&notes, 120.0)), vec![(2, 10)]);
    }

    // ---- フレーズ分割の前提 (r.md #75) --------------------------------------

    #[test]
    fn carry_vowel_flows_across_rests() {
        // 「ら」→ 休符 → 「ー」。持ち越し母音は休符をまたいで生きるので、
        // 2 つ目の note は「あ」に解決される (= フレーズを割ったら引き継ぐ必要がある)。
        let notes = vec![note_with_lyric(0.0, "ら"), note_with_lyric(2.0, "ー")];
        let entries = parse_query(&build_sing_query(&notes, 120.0));
        let lyrics: Vec<&str> = entries.iter().map(|e| e.2.as_str()).collect();
        assert_eq!(lyrics, vec!["", "ら", "", "あ", ""]);
        assert_eq!(carry_vowel_after(&notes[..1], None), Some('あ'));
    }

    #[test]
    fn carry_in_restores_prolongation_across_a_split() {
        // 「こ」「ー」を 2 つに割っても、carry_in を渡せば全体 1 本と同じ歌詞になる
        // (= フレーズ分割の要。渡さないと fallback の「あ」に化ける)。
        let notes = vec![note_with_lyric(0.0, "こ"), note_with_lyric(2.0, "ー")];
        let whole = parse_query(&build_sing_query(&notes, 120.0));
        let whole_last_lyric = whole[3].2.clone();
        assert_eq!(whole_last_lyric, "お");

        let carry = carry_vowel_after(&notes[..1], None);
        let split = parse_query(&build_sing_query_with(&notes[1..], 120.0, carry));
        assert_eq!(split[1].2, whole_last_lyric, "carry_in で同じ母音に解決される");

        // carry_in を渡さないと「あ」に落ちる (= 引き渡しが必要であることの証拠)。
        let naive = parse_query(&build_sing_query(&notes[1..], 120.0));
        assert_eq!(naive[1].2, "あ");
    }

    #[test]
    fn edge_rest_frames_shifts_every_placement_uniformly() {
        // 端 rest を変えても、全 placement が同じ差分だけ平行移動するだけで、
        // 隙間の有無 (= フレーズ境界) も落ちる note の集合も変わらない。
        // 塊 query 内のフレーズ (端 rest 0 起点) と単体 query (端 rest REST_FRAMES) の
        // 相対 frame 列が一致する、という §3.2 / §4.2 の前提。
        let notes = vec![
            note_at(0.0, 1.0),
            note_at(1.0, 1.0),   // 隙間ゼロ (同一フレーズ)
            note_at(3.0, 0.005), // 休符後、1 frame 未満
            note_at(4.0, 1.0),
        ];
        let a = place_sing_notes(&notes, 120.0, 0);
        let b = place_sing_notes(&notes, 120.0, i64::from(REST_FRAMES));
        assert_eq!(a.len(), b.len(), "落ちる note の集合が変わらない");
        for (pa, pb) in a.iter().zip(b.iter()) {
            assert_eq!(pa.index, pb.index);
            assert_eq!(pb.start_frame - pa.start_frame, i64::from(REST_FRAMES));
            assert_eq!(pb.end_frame - pa.end_frame, i64::from(REST_FRAMES));
        }
        // 隙間の有無 (= フレーズ境界) も一致する。
        let gaps = |v: &[NotePlacement]| -> Vec<bool> {
            v.windows(2).map(|w| w[0].end_frame != w[1].start_frame).collect()
        };
        assert_eq!(gaps(&a), gaps(&b));
        assert_eq!(gaps(&a), vec![false, true, true]);
    }

    #[test]
    fn sing_head_beat_is_rest_frames_before_the_base_note() {
        // 120 BPM で REST_FRAMES(10) = 0.10667s = 0.21333 拍。
        let head = sing_head_beat(4.0, 120.0);
        assert!((head - (4.0 - 10.0 / FRAME_RATE * 2.0)).abs() < 1e-12, "head={head}");
        // frames_to_beats / frames_to_samples の整合 (1 frame = sr/93.75 sample)。
        assert!((frames_to_samples(10.0, 48_000) - 5120.0).abs() < 1e-9);
    }

    #[test]
    fn talk_pre_silence_is_zero_at_every_speed() {
        // 先頭無音は「推定せず消す」= prePhonemeLength 0 (r.md #39 原因 2)。
        for speed in [0.5, 0.8, 1.0, 1.2, 1.5, 2.0] {
            assert_eq!(talk_pre_silence_frames(speed), 0, "speed={speed}");
        }
    }

    // ---- split_into_morae --------------------------------------------------

    #[test]
    fn split_kana_basic() {
        assert_eq!(split_into_morae("あいうえお"), vec!["あ", "い", "う", "え", "お"]);
    }

    #[test]
    fn split_combines_small_kana_with_previous() {
        assert_eq!(split_into_morae("きゃ"), vec!["きゃ"]);
        assert_eq!(split_into_morae("しゅんかん"), vec!["しゅ", "ん", "か", "ん"]);
        assert_eq!(split_into_morae("ちょこ"), vec!["ちょ", "こ"]);
    }

    #[test]
    fn split_combines_small_katakana() {
        assert_eq!(split_into_morae("キャラ"), vec!["キャ", "ラ"]);
    }

    #[test]
    fn split_handles_sokuon() {
        assert_eq!(split_into_morae("ばった"), vec!["ばっ", "た"]);
    }

    #[test]
    fn split_empty_string_returns_empty() {
        assert!(split_into_morae("").is_empty());
    }

    #[test]
    fn split_starts_with_small_kana() {
        assert_eq!(split_into_morae("ぁい"), vec!["ぁ", "い"]);
    }

    #[test]
    fn split_handles_ascii_passthrough() {
        assert_eq!(split_into_morae("ab漢字"), vec!["a", "b", "漢", "字"]);
    }
}
