//! Audio clip renderer.
//!
//! Defines the data structures the live audio thread reads every buffer
//! to mix audio events into per-track scratch buffers. PR2 stood up
//! the types + an empty default so `EngineShared::audio_clip_renderer`
//! has a wait-free snapshot to `load()` from day one; PR6 added the
//! schedule compiler + Raw / Repitch render loop on top.
//!
//! VOICEVOX vocal output is NOT rendered here: vocal clips are MIDI-shaped
//! (lyrics + notes) and play through the builtin VOICEVOX instrument plugin
//! inside daw_plugin_host (PR-V4 — 旧 `SetGeneratedAudio` wire 経路と
//! engine 側 vocal block は撤去済み)。 this module only handles
//! `AudioContent` (imported / bounced WAV) events.
//!
//! Spec: `docs/plan_audio_clip.md` §6 / §9.3.

use std::collections::HashMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use common::audio_render::{
    fade_envelope, pitch_factor, sample_rate_ratio, stretch_ratio_for, tempo_follow_ratio,
};
use common::model::{
    AudioSourceId, Clip, ClipContent, FadeCurve, FadeEdge, Song, StretchMode, TimedEvent,
    clamp_semitones, FORMANT_SEMITONES_LIMIT, PITCH_SEMITONES_LIMIT,
};

use crate::pitch_map::PitchMap;
use crate::stretch_engine::StretchEngine;

/// Decoded sample buffer for a single `AudioSource`. Planar storage
/// (`samples[channel][frame_idx]`). Shared via `Arc` between the IPC
/// receive loop, the decode worker, and the audio render thread —
/// the audio thread only ever clones the `Arc`, never the bytes.
pub struct AudioSourceBuffer {
    /// **このバッファの同一性**: decode 元の解決済み絶対パス。
    ///
    /// `AudioClipRenderer::sources` の key である `AudioSourceId` は
    /// **Song スコープの名前**でしかない (`IdAllocators::next_audio_source_id`
    /// は project ごとに 1 から再採番される)。id 一致だけで前 renderer の
    /// バッファを再利用すると、別 project を開いたとき **前の project の音源が
    /// 鳴る**。再利用の可否はこの origin の一致で判定する (= キャッシュの
    /// 同一性はキャッシュされた値自身が持つ)。
    pub origin: std::path::PathBuf,
    pub sample_rate: u32,
    pub channels: u16,
    pub frames: u64,
    pub samples: Vec<Vec<f32>>,
}

/// One playable event flattened from an `AudioEvent` for the render
/// loop。
///
/// Phase 5 follow-up (audio clip tempo follow): beat-domain で trigger /
/// end / fade を保持し、 render loop で `playhead_beats` + `current_bpm`
/// から per-buffer sample 換算する。 これにより SongTempo curve に追随して
/// audio clip が:
/// - **trigger 位置が beat 単位で固定** (= 過去 tempo 履歴に依存しない)
/// - **Repitch: 再生速度が tempo 比 (current_bpm/nominal_bpm) でスケール**、
///   pitch も同時に変わる (vinyl 流)
/// - **Stretch: スペクトル time-stretch が tempo に追従** (pitch / formant を
///   独立に持つ、 `crate::stretch_engine::StretchEngine`。 r.md #40 で granular
///   OLA から置換 — granular は原理的にピッチとフォルマントを分離できない)
/// - **Slice: onset slicing が tempo に追従** (`slice_sample_at`、 onset 自動検出は
///   r.md #8 B1)
/// - **Raw: native rate 再生**、 BPM 変更時は clip 窓を秒固定で再スケール (r.md #7)
pub struct RenderedEvent {
    pub track_idx: usize,
    /// r.md #87: この event を出したのが **ランチャーのセル**なら、そのセルの
    /// `clip.id`。アレンジのクリップは `0`。`render_audio_events` は行の供給元に
    /// 応じてこの値で選り分ける (旧 `clip_idx` は `track.clips` の positional index で、
    /// 書かれるだけで一度も読まれていなかった = アーキ不変条件 1 の負債)。
    pub cell_clip_id: u32,
    /// **event の時間写像の起点** = take の頭の song 拍 (source 読み出し / slice の trigger /
    /// warp marker / fade のランプはここが 0 点、`AudioEvent::take_head_beats`)。
    /// 分割の片は同じ起点を共有するので、片を並べると分割前と同じ写像で鳴る。
    /// clip の窓 / event の窓による crop は `start_beat` / [`gate_start_beat`](Self::gate_start_beat)
    /// 側で行い、この値は動かさない (動かすと warp / slice / spectral の写像がずれる)。
    pub origin_beat: f64,
    /// event の **見えている** 最初の song 拍 (= この event が音を出し始める位置。 分割していない
    /// event では `origin_beat` と同じ)。
    pub start_beat: f64,
    /// Exclusive end song-beat (見えている末尾)。
    pub end_beat: f64,
    /// r.md #44: この event を含む clip の窓 (song-absolute 拍) の開始。
    /// `[gate_start_beat, gate_end_beat)` の外は 1 sample も出力しない。
    /// linked clip は content を共有するので、鳴る範囲を決めるのは content ではなく
    /// **この窓** (= clip ごとに独立した開始・終了)。
    pub gate_start_beat: f64,
    /// clip の窓の終端 (exclusive、song-absolute 拍)。
    pub gate_end_beat: f64,
    pub source_id: AudioSourceId,
    pub source_start_frames: u64,
    pub source_end_frames: u64,
    pub gain_lin: f32,
    pub pan: f32,
    /// **時間軸**の SR 換算比 (= `source_sr / engine_sr`)。 出力 sample を source
    /// frame へ写す全経路 (Raw/Repitch の stride、 Stretch の中間ストリーム間隔、
    /// slice の trigger 写像) に掛かる。 pitch とは独立。
    pub sr_ratio: f64,
    /// **ピッチ軸**の比 (= `2^(semitones/12)`)。 tape 系 (Raw / Repitch) は source を
    /// 読む速度そのものに掛かる (長さも変わる)。 Slice は slice の **内部読み出し**に
    /// だけ掛かり **配置**には掛からない (= 長さを変えずに移調)。 Stretch は
    /// スペクトルエンジンが `pitch_semitones` を直接受けるのでこの比は使わない。
    pub pitch_factor: f64,
    /// 移調量 (半音、clamp 済)。 Stretch (スペクトル経路) はこちらを使う
    /// (`pitch_factor` は tape / slice 用)。
    pub pitch_semitones: f32,
    /// スペクトル包絡 (フォルマント) の移調量 (半音、clamp 済)。 r.md #40。
    /// `0.0` かつ tape / slice mode なら DSP は完全バイパスされる。
    pub formant_semitones: f32,
    /// r.md #130: この event がグローバルトランスポーズで **0 以外に移調されうる**か (compile 時に確定:
    /// トラックが追従し、かつ曲の移調が 0 以外になりうる `Song::transpose_can_be_nonzero`)。r.md #157: コードトラックに
    /// 追従するトラックの event も立つ (`Song::chord_follow_can_apply` && トラックのモードが Off 以外)。
    /// tape / slice の event でもスペクトルエンジンを用意しておく条件で、実際に移調するかは render 時の
    /// 移動量で決まる (移調だけの event は 0 の間は従来どおり完全バイパス。追従する event は [`Self::follows_chords`])。
    pub transposable: bool,
    /// r.md #157: トラックがコードトラックに追従する (立っていれば `transposable` も立つ)。移動量がコードの箱ごとに
    /// 0 と 0 以外を行き来するので、tape / slice でも移動量 0 の間も**エンジンを通し続ける** ([`render_uses_engine`])。
    pub follows_chords: bool,
    /// 発音の安定キー (= `AudioEvent.source_id`)。 stretch engine が「同じ発音の続きか」 を
    /// 判定するのに使う (= positional index を使わない、アーキ不変条件 #1)。 編集で schedule を
    /// 組み直しても値が変わらないので、無関係な編集で発音中の clip が re-prime されない。
    ///
    /// clip / event の id を混ぜず素材の id だけなのは、**分割の片が前の片のストリームを引き継ぐ**ため
    /// (r.md #132 残件: 片ごとに prime し直すと切り口でスペクトル処理の履歴が切れる。 クリップの分割で
    /// 片が別の clip になっても同じ)。 同じ素材を同じトラックで重ねて鳴らしても (linked clip / 複製)、
    /// エンジンの引き当て (`acquire_engine`) は出力位置と写像の連続で見分けるので取り違えない
    /// (pool はトラックごと)。
    pub stream_key: u64,
    /// この event はスペクトルエンジンを要るか (compile 時に確定)。
    /// **どのエンジンを使うかは持たない** — pool は `stream_key` で引く
    /// (位置インデックスを持たせると、無関係な clip の追加/削除で貪欲彩色の
    /// 色が玉突きして発音中の clip が別エンジンに移り、`sms_output_seek` の
    /// 内部 `reset` = OLA テール破棄でプツッと鳴る。 アーキ不変条件 #1)。
    pub needs_engine: bool,
    /// 主役の楽器の直後から流す (`AudioEvent::after_instrument`)。[`ClipRenderState::after_instrument`] へ描く。
    pub after_instrument: bool,
    /// source の native 長 / event の配置長 の比
    /// (= `native_secs / event_secs`、 nominal bpm 基準)。 `1.0` で「source を
    /// そのまま」 (= trim、 native rate)。 `< 1.0` で event slot の方が長い → source
    /// を引き伸ばす (slow)、 `> 1.0` で詰める (fast)。 Repitch は pitch にも乗る
    /// (tape)、 Stretch はスペクトル経路で pitch 保持、 Slice は slice 配置にのみ作用、
    /// **Raw は無視** (= Raw は時間操作しない定義、 trim/cut)。 compile 時に
    /// off-RT で除算して確定し、 render loop では掛けるだけ (RT 安全)。
    pub stretch_ratio: f64,
    /// compile 時に使われた base bpm。 Repitch mode の tempo ratio (= current
    /// / nominal) 計算に使う。 SongTempo curve が無い song は `song.bpm` と
    /// 一致するが、 ある song でも nominal は constant `song.bpm` (= base)。
    pub nominal_bpm: f32,
    pub fade_in_beats: f64,
    pub fade_out_beats: f64,
    pub fade_in_curve: FadeCurve,
    pub fade_out_curve: FadeCurve,
    /// fade-in のランプが始まる take-local 拍 (= `take_head_beats - fade_in_lead_beats`、分割して
    /// いない event では 0)。
    pub fade_in_start_beats: f64,
    /// fade-out のランプが終わる take-local 拍 (= head + length + `fade_out_trail_beats`)。
    pub fade_out_end_beats: f64,
    pub reversed: bool,
    pub stretch_mode: StretchMode,
    /// Phase 5 follow-up (StretchMode::Slice): source 内の transient sample
    /// 位置 (`AudioEvent.onsets` の clone)。 Slice mode の render path で、
    /// 各 slice は native rate で再生され、 slice の trigger 位置は
    /// `onsets[i] / tempo_ratio` で出力 sample 位置にマップされる。 Slice 以外
    /// の mode では参照されない。 通常 ~10..100 件の小さな Vec。
    pub onsets: Vec<u64>,
    /// Warp markers (`AudioEvent.beat_markers` の clone、 `locked_beat` 昇順・
    /// dedup 済)。 Stretch mode のスペクトル render が `warp_source_frame` で
    /// 非一様タイムストレッチに使う (r.md #8 B12)。 < 2 件なら uniform stretch。
    pub beat_markers: Vec<common::model::BeatMarker>,
    /// r.md #159: クリップの「置いた時点のコード」の記録を曲の拍へ写したもの (アレンジの event でトラックが追従する
    /// ときだけ、`Song::audio_event_basis`。`crate::pitch_map::PitchMap::audio_semitones` が引く)。
    pub chord_basis: common::model::AudioEventBasis,
}

/// Wait-free snapshot of "what audio events should the audio thread
/// mix on the next buffer." Built off the audio thread (in
/// `compile_audio_schedule` — PR6) and published via `ArcSwap`. The
/// audio thread `load()`s a snapshot and reads it for the duration of
/// one buffer; new edits land via `store()` on the next callback.
pub struct AudioClipRenderer {
    /// `start_beat` の昇順 (安定ソート)。
    pub schedule: Vec<RenderedEvent>,
    /// `AudioSourceId → decoded buffer`. The render loop clones the
    /// `Arc` once per active event — no hashmap lookup beyond that.
    pub sources: HashMap<AudioSourceId, Arc<AudioSourceBuffer>>,
    /// r.md #40: track index → その track が必要とする
    /// [`crate::stretch_engine::StretchEngine`] の数 (= `engine_slot` の最大値+1
    /// = beat 区間が重なる Stretch / formant≠0 event の最大同時数)。
    /// **RT では確保できない**ので、off-thread の publish 側がこれを見て不足分の
    /// エンジンを作り `TrackScratch::stretch_engines` へ配送する。
    pub engines_per_track: Vec<u16>,
    /// track index → その track の event (schedule 順)。描画は自分の track の event だけを、playhead より前に
    /// 終わった event を二分探索で飛ばして見る (schedule 全体を track ごと・buffer ごとに舐めない)。
    track_events: Vec<TrackEvents>,
}

/// 1 track の event の並び (schedule 順 = `start_beat` 昇順)。
#[derive(Default)]
struct TrackEvents {
    /// schedule 上の位置。
    order: Vec<u32>,
    /// 各 event の `start_beat` (有限、schedule 順なので昇順)。
    starts: Vec<f64>,
    /// 各 event の `end_beat` の木 (NaN は +∞ = 飛ばさない側)。
    ends: common::song_index::EndTree,
}

impl AudioClipRenderer {
    pub fn empty() -> Self {
        Self {
            schedule: Vec::new(),
            sources: HashMap::new(),
            engines_per_track: Vec::new(),
            track_events: Vec::new(),
        }
    }

    /// `schedule` (`start_beat` 昇順) から描画の器を組む (off-thread)。stretch engine の必要数と track ごとの並びを求める。
    pub fn new(mut schedule: Vec<RenderedEvent>, sources: HashMap<AudioSourceId, Arc<AudioSourceBuffer>>) -> Self {
        let engines_per_track = count_engines_per_track(&mut schedule);
        let mut track_events: Vec<TrackEvents> = Vec::new();
        let mut ends: Vec<Vec<f64>> = Vec::new();
        for (i, ev) in schedule.iter().enumerate() {
            if track_events.len() <= ev.track_idx {
                track_events.resize_with(ev.track_idx + 1, TrackEvents::default);
                ends.resize_with(ev.track_idx + 1, Vec::new);
            }
            let t = &mut track_events[ev.track_idx];
            t.order.push(u32::try_from(i).unwrap_or(u32::MAX));
            t.starts.push(ev.start_beat);
            ends[ev.track_idx].push(ev.end_beat);
        }
        for (t, ends) in track_events.iter_mut().zip(&ends) {
            t.ends = common::song_index::EndTree::build(ends);
        }
        Self { schedule, sources, engines_per_track, track_events }
    }
}

impl Default for AudioClipRenderer {
    fn default() -> Self {
        Self::empty()
    }
}

// ---------------------------------------------------------------------------
// Phase 1 PR6: schedule compilation + WAV decode + render loop
// ---------------------------------------------------------------------------

/// Decode an audio file into a planar `AudioSourceBuffer`. Delegates format
/// handling to `common::audio_decode` (symphonia), so daw_audio plays back
/// every format the GUI can import — WAV / AIFF / FLAC / MP3 / OGG / M4A
/// (r.md #19). File-backed sources are decoded **independently per process**
/// (no bulk PCM crosses the IPC wire — arch invariant #2 / §6.1 / §8.3); this
/// is the audio engine's copy of that decode.
pub fn decode_audio(path: &Path) -> Result<AudioSourceBuffer> {
    let decoded = common::audio_decode::decode_audio_file(path)
        .map_err(|e| anyhow::anyhow!("decode {}: {e}", path.display()))?;
    Ok(AudioSourceBuffer {
        origin: path.to_path_buf(),
        sample_rate: decoded.sample_rate,
        channels: decoded.channels,
        frames: decoded.frames,
        samples: decoded.samples,
    })
}

/// Build an `AudioClipRenderer` snapshot from the current Song. Walks
/// `Song.audio_sources` (decoding file-backed entries via `common::audio_decode`), then
/// flattens every `ClipContent::Audio` event in every track into the
/// schedule. Sorted by `start_frame` ascending so the render loop can
/// short-circuit once `start_frame >= buf_end`.
///
/// **Source reuse (r.md #7 decode 再設計 A):** `prev` is the live renderer
/// (or `None`). Any source already decoded there is `Arc`-cloned instead of
/// re-decoded, so a re-compile from a BPM change / edit / scrub does **zero**
/// WAV decoding and never stalls the caller.
///
/// **`decode_missing` (B):** when `true`, sources absent from `prev` are
/// decoded synchronously (used by the background decode worker and offline
/// export). When `false`, they are skipped — their events drop out of the
/// schedule (= momentarily silent) until the worker fills them in. This is the
/// fast, non-blocking path the IPC receive loop takes on `LoadSong`.
///
/// PR-V4: `AudioSourcePath::Generated` 経路 (= 旧 VOICEVOX `SetGenerated
/// Audio` 経由で渡される generated buffer の参照) は廃止。 VOICEVOX 合成
/// は builtin instrument plugin (`PluginFormat::Builtin`) 内で完結する。
/// 既存 project が `AudioSourcePath::Generated` を含んで読まれた場合は
/// warn ログ + skip (= silent な audio として再生される)。
pub fn compile_audio_schedule(
    song: &Song,
    prev: Option<&AudioClipRenderer>,
    project_dir: Option<&Path>,
    engine_sample_rate: u32,
    decode_missing: bool,
) -> AudioClipRenderer {
    let mut sources: HashMap<AudioSourceId, Arc<AudioSourceBuffer>> = HashMap::new();
    if engine_sample_rate == 0 || song.bpm <= 0.0 {
        return AudioClipRenderer::empty();
    }
    // Phase 5 follow-up (audio clip tempo follow): schedule は beat-domain で
    // 保持するので、 compile-time に samples_per_beat 換算は不要。 fade /
    // 範囲は beat のまま、 nominal_bpm = song.bpm を per-event に控える。
    // r.md #131: 実効的に無効なトラックのクリップは schedule に載せず、それだけが参照する素材は常駐させない。
    let enabled = song.effectively_enabled_mask();
    let parked = sources_only_on_disabled_tracks(song, &enabled);

    // -- Resolve every AudioSource into a decoded buffer ----------------------
    for (&id, source) in song.media.audio_sources.iter().filter(|(id, _)| !parked.contains(id)) {
        // 解決 (= decode 元、かつキャッシュ再利用の同一性) は [`has_undecoded_sources`] と同じ
        // `AudioSourcePath::resolve` — ここがズレると「再利用もされず decode も予約されない源」が生まれて恒久的に無音になる。
        let Some(abs) = source.path.resolve(project_dir) else {
            // 解決できないのは 2 通りだけ: (a) `project_dir` 未設定の
            // `ProjectRelative`、(b) `Generated` (PR-V4 で廃止 — VOICEVOX は
            // builtin plugin 経由)。どちらも decode 対象外なので skip する。
            // IPC 受信ループ上なので `unreachable!` 等で panic させない
            // (audio プロセスごと落ちる)。
            tracing::warn!(
                source_id = id,
                path = ?source.path,
                "audio source path unresolved (project_dir unset or Generated); skipping"
            );
            continue;
        };
        // (A) reuse an already-decoded buffer from the live renderer — ただし
        //     **同じファイルを decode したものに限る** (r.md #7 decode 再設計 A)。
        //     `AudioSourceId` は Song スコープの名前で、project ごとに 1 から
        //     再採番される。id 一致だけで再利用すると、別 project を開いたときに
        //     前 project の音源が id 衝突でそのまま鳴る (しかも
        //     `has_undecoded_sources` が false になり decode も走らない)。
        //     同一 project 内の再 compile (BPM 変更 / 編集 / scrub) では origin が
        //     一致するので、従来どおり decode ゼロで済む。
        if let Some(prev) = prev
            && let Some(buf) = prev.sources.get(&id)
            && buf.origin == abs
        {
            sources.insert(id, Arc::clone(buf));
            continue;
        }
        // (B) not cached: decode now only if asked. Otherwise leave it out — its
        //     events drop from the schedule until a later full compile fills it.
        if !decode_missing {
            continue;
        }
        match decode_audio(&abs) {
            Ok(buf) => {
                sources.insert(id, Arc::new(buf));
            }
            Err(e) => {
                tracing::error!(error = ?e, path = %abs.display(), "decode failed");
            }
        }
    }

    // -- Flatten every audio clip's events into RenderedEvent ----------------
    let mut schedule: Vec<RenderedEvent> = Vec::new();
    // r.md #130: 移調が 0 のままの曲はエンジンを 1 基も増やさない。
    let may_transpose = song.transpose_can_be_nonzero();
    let follows = song.follows_transpose_mask();
    // r.md #157: コードトラックに追従するトラックも移動されうる (箱もスイッチも無い曲は 1 基も増やさない)。
    let chords_apply = song.chord_follow_can_apply();
    // r.md #159: 記録を曲の拍へ写す写像は compile で 1 回だけ作る (event ごとに作らない)。
    let chord_tempo = chords_apply.then(|| common::audio_render::TempoMap::from_song(song));
    for (track_idx, track) in song.tracks.iter().enumerate().filter(|&(i, _)| enabled[i]) {
        let follows_chords = chords_apply && !song.track_chord_follow(track.id).is_off();
        let chord_tempo = chord_tempo.as_ref().filter(|_| follows_chords);
        let transposable = (may_transpose && follows[track_idx]) || follows_chords;
        // 隣接の突き合わせ表は張り出しを要求するクリップがあるトラックだけ作る (要求ゼロが普通)。
        let neighbors = track
            .clips
            .iter()
            .any(|c| c.xfade_lead_beats > 0.0 || c.xfade_tail_beats > 0.0)
            .then(|| ClipNeighbors::of(&track.clips));
        for clip in &track.clips {
            let xfade = neighbors.as_ref().map_or((0.0, 0.0), |n| n.crossfade(song, clip));
            push_clip_events(
                &mut schedule,
                song,
                &sources,
                track_idx,
                clip,
                engine_sample_rate,
                ClipPlacement { cell_clip_id: 0, xfade, transposable, follows_chords, chord_tempo },
            );
        }
        // r.md #87: ランチャーのセルも同じ schedule に載せる。`clip.start_beat` は
        // 0 なので窓は `[0, length)` = セル自身の座標になり、行の実効拍を渡すだけで
        // 鳴る。走査時は `cell_clip_id` で選り分けるので、アレンジ行には漏れない。
        for cell in &track.session_clips {
            let id = cell.clip.id;
            // セルは隣接という概念が無い (グリッドに時間軸が無い) ので張り出しゼロ。
            push_clip_events(
                &mut schedule,
                song,
                &sources,
                track_idx,
                &cell.clip,
                engine_sample_rate,
                ClipPlacement { cell_clip_id: id, xfade: (0.0, 0.0), transposable, follows_chords, chord_tempo: None },
            );
        }
    }
    schedule.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    let renderer = AudioClipRenderer::new(schedule, sources);
    tracing::info!(
        n_events = renderer.schedule.len(),
        n_sources = renderer.sources.len(),
        engine_sr = engine_sample_rate,
        bpm = song.bpm,
        n_engines = renderer.engines_per_track.iter().map(|&n| usize::from(n)).sum::<usize>(),
        "compiled audio schedule"
    );
    renderer
}

/// 1 クリップ (アレンジのクリップ or ランチャーのセル) の audio event を
/// `schedule` へ平坦化する。
///
/// r.md #87: **セルもアレンジのクリップと完全に同じ算術**で載る — 窓は
/// `clip.song_window()`、event の起点は `content_to_song_beat`。違うのは
/// `cell_clip_id` (0 = アレンジ、それ以外 = そのセルの `clip.id`) だけで、
/// `render_audio_events` が行の供給元に応じてこれで選り分ける。
///
/// `compile_audio_schedule` の二重ループから切り出したのは、そこへセル用の
/// ループを入れ子で足すと `scripts/arch_lint_baseline.txt` の FN-NESTING 天井
/// (`compile_audio_schedule 7/5`) を即座に超えるため (不変条件 9)。
/// 1 クリップを schedule へ載せるときの「置かれ方」。
///
/// `cell_clip_id` は 0 = アレンジのクリップ、それ以外 = そのランチャーセルの `clip.id`。
/// `xfade` は隣接クリップとのクロスフェードで窓の外へ鳴らし進める量 `(先頭側, 末尾側)` (拍)
/// で、**境界の両側にランプがあるときだけ**非ゼロで渡ってくる ([`ClipNeighbors::crossfade`])。
/// `transposable` / `follows_chords` はトラックの event が移動されうるか / コードに追従するか
/// ([`RenderedEvent::transposable`] / [`RenderedEvent::follows_chords`])。`chord_tempo` は記録を曲の拍へ写す写像
/// (追従するアレンジのクリップだけ。セルは記録を読まないので `None`)。
#[derive(Clone, Copy)]
struct ClipPlacement<'t> {
    cell_clip_id: u32,
    xfade: (f64, f64),
    transposable: bool,
    follows_chords: bool,
    chord_tempo: Option<&'t common::audio_render::TempoMap<'t>>,
}

/// トラック 1 本のアレンジのクリップを、終わりの拍の順と頭の拍の順に (NaN は載せない)。隣接の突き合わせを
/// クリップ数の二乗にしない。
struct ClipNeighbors<'a> {
    ends: Vec<(f64, &'a Clip)>,
    starts: Vec<(f64, &'a Clip)>,
}

impl<'a> ClipNeighbors<'a> {
    fn of(clips: &'a [Clip]) -> Self {
        let sorted = |edge: fn(&Clip) -> f64| {
            let mut v: Vec<(f64, &Clip)> = clips.iter().map(|c| (edge(c), c)).filter(|(b, _)| !b.is_nan()).collect();
            v.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            v
        };
        Self { ends: sorted(|c| c.song_window().1), starts: sorted(|c| c.start_beat) }
    }

    /// `edges` のうち、拍 `beat` にある `own` 以外のクリップ。
    fn at(edges: &[(f64, &'a Clip)], beat: f64, own: &Clip) -> Option<&'a Clip> {
        let lo = edges.partition_point(|&(b, _)| b - beat <= -EDGE_EPS);
        edges[lo..].iter().take_while(|&&(b, _)| b - beat < EDGE_EPS).map(|&(_, c)| c).find(|c| c.id != own.id)
    }

    /// 隣とのクロスフェードで、`clip` を窓の外へ鳴らし進める量 `(頭の手前, 末尾の先)`。
    ///
    /// 鳴らすのは、**境界で向かい合うランプが両側に残っているときだけ**。`Clip::xfade_*` は掛けた印で、端を動かす・隣を
    /// 差し替える・fade を掛け直すなどの後も残る。印だけを見ると、覆うランプの無い所で隣と二重に鳴る。
    fn crossfade(&self, song: &Song, clip: &Clip) -> (f64, f64) {
        let (start, end) = clip.song_window();
        let lead = (clip.xfade_lead_beats > 0.0)
            .then(|| facing_ramps(song, Self::at(&self.ends, start, clip)?, clip))
            .flatten()
            .map_or(0.0, |(_, lead)| lead);
        let tail = (clip.xfade_tail_beats > 0.0)
            .then(|| facing_ramps(song, clip, Self::at(&self.starts, end, clip)?))
            .flatten()
            .map_or(0.0, |(tail, _)| tail);
        (lead, tail)
    }
}

/// 同じ端とみなす拍の差。
const EDGE_EPS: f64 = 1e-6;

/// 接している `prev` と `next` の境界を、`prev` の fade-out と `next` の fade-in が一緒に覆っていれば、境界の先・手前へ
/// 張り出している長さ `(prev の先, next の手前)`。
fn facing_ramps(song: &Song, prev: &Clip, next: &Clip) -> Option<(f64, f64)> {
    let ramp = |clip: &Clip, edge: FadeEdge| {
        let ClipContent::Audio(audio) = song.clip_contents.get(&clip.content_id)? else { return None };
        let (window_start, window_end) = clip.content_window();
        audio.events.iter().find_map(|e| {
            let fade = e.fade();
            let off = match edge {
                FadeEdge::In => fade.span().0 - window_start,
                FadeEdge::Out => fade.span().1 - window_end,
            };
            Some(fade.ramp(edge)).filter(|r| off.abs() < EDGE_EPS && r.0 > 0.0)
        })
    };
    let ((out_beats, trail), (in_beats, lead)) = (ramp(prev, FadeEdge::Out)?, ramp(next, FadeEdge::In)?);
    // 素材の足りない側は張り出さない。そのときは、相手のランプと同じ区間を覆っているはず。
    let same_span = (out_beats - in_beats).abs() < EDGE_EPS && (trail + lead - out_beats).abs() < EDGE_EPS;
    ((trail > 0.0 && lead > 0.0) || same_span).then_some((trail, lead))
}

fn push_clip_events(
    schedule: &mut Vec<RenderedEvent>,
    song: &Song,
    sources: &HashMap<AudioSourceId, Arc<AudioSourceBuffer>>,
    track_idx: usize,
    clip: &common::model::Clip,
    engine_sample_rate: u32,
    placement: ClipPlacement<'_>,
) {
    let ClipPlacement { cell_clip_id, xfade, transposable, follows_chords, chord_tempo } = placement;
    let Some(content) = song.clip_contents.get(&clip.content_id) else {
        return;
    };
    let ClipContent::Audio(audio) = content else {
        return;
    };
    // muted clip は全 audio event を schedule から除外する
    // (per-event `event.muted` とは独立。clip-level mute の SSoT)。
    if clip.muted {
        return;
    }
    // r.md #44: clip は content への窓。 窓 (`[start_beat, +length_beats)`) の
    // 外にはみ出す event 部分は鳴らさない。 event 自身の時間写像
    // (`start_beat` 起点の source 読み出し / fade) は **一切動かさず**、
    // 出力範囲だけを交差させる (source 窓を切り詰めると warp marker /
    // slice onset / spectral stretch の写像が壊れるため)。
    let (window_start, window_end) = clip.song_window();
    // クリップ同士は重ならないので、境界で音を途切れさせないには **鳴らす範囲だけ**
    // を隣の側へ伸ばす (`docs/plan_range_selection.md` §6.5)。 伸ばした区間は
    // event の fade ランプが覆うので、境界を挟んで左が下がり右が上がる。
    let (clip_gate_start, clip_gate_end) = (window_start - xfade.0, window_end + xfade.1);
    for event in &audio.events {
        let Some(buffer) = sources.get(&event.source_id) else {
            continue;
        };
        let visible_start = clip.content_to_song_beat(event.event_start_in_clip_beats);
        let visible_end = visible_start + event.event_length_beats;
        // 始点が有限で長さが正の event だけ (NaN の始点・長さは比較を素通りして、描画で位置の無い音になっていた)。
        if !visible_start.is_finite() || visible_end.partial_cmp(&visible_start) != Some(std::cmp::Ordering::Greater) {
            continue;
        }
        // **窓に見えている** event だけを載せる。 張り出し (クロスフェード) の区間に居る別の片は鳴らさない —
        // content を共有する隣のクリップ (分割の片) がその片を鳴らすので、載せると 2 回鳴る。
        if visible_end <= window_start || visible_start >= window_end {
            continue;
        }
        // 張り出しで鳴らすのは、窓の端に接する片の **take の続き** (隠れている頭 / 尻)。 窓の端を跨いで
        // いる片は元から窓の外に続きがあるので、伸ばすのは take の中に限る (`Song::crossfade_adjacent`)。
        let event_start_beat = if xfade.0 > 0.0 && visible_start <= window_start + 1e-9 {
            visible_start.min((window_start - xfade.0).max(visible_start - event.take_head_beats.max(0.0)))
        } else {
            visible_start
        };
        let event_end_beat = if xfade.1 > 0.0 && visible_end >= window_end - 1e-9 {
            visible_end.max((window_end + xfade.1).min(visible_end + event.take_tail_beats.max(0.0)))
        } else {
            visible_end
        };
        // 時間軸 (SR 比) と ピッチ軸 (semitone) は直交した 2 量として持ち、
        // どちらをどこに掛けるかは render loop が mode ごとに決める
        // (旧 `pitch_ratio_for` は mode 分岐でピッチ比を捨てており、
        // Raw / Stretch / Slice で inspector のピッチが無反応だった)。
        let sr_ratio = sample_rate_ratio(buffer.sample_rate, engine_sample_rate);
        let pitch_semitones =
            clamp_semitones(event.pitch_semitones, PITCH_SEMITONES_LIMIT);
        let formant_semitones =
            clamp_semitones(event.formant_semitones, FORMANT_SEMITONES_LIMIT);
        let pitch_factor = pitch_factor(pitch_semitones);
        // clip time-stretch 量 = source native 長 / **take** の配置長
        // (秒で比較、 engine SR に依らない)。 nominal bpm 基準で固定し、
        // tempo-follow (current/nominal) とは render loop で乗算合成する。
        // trim では source 窓と event 長が lockstep するので比 ≈ 1.0。 分割の片は
        // take の長さを共有するので、片ごとに伸縮率が変わらない。
        let stretch_ratio = stretch_ratio_for(
            event.source_window_frames(),
            buffer.sample_rate,
            event.take_length_beats(),
            song.bpm,
        );
        let gain_lin = common::dsp::db_to_amp(event.gain_db);
        if event.muted {
            continue;
        }
        // Phase 5 follow-up (StretchMode::Slice) bug fix: onsets が
        // sort 済の不変条件は model に明示されておらず、 user / import
        // 経路次第で未 sort のまま入る可能性がある。 audio thread の
        // `slice_sample_at` は `partition_point` 前提で sorted を期待
        // するので、 compile 時 (off-RT) に一度 sort し直して保証する。
        let mut onsets_sorted = event.onsets.clone();
        onsets_sorted.sort_unstable();
        onsets_sorted.dedup();
        // B12 (r.md #8): warp markers を locked_beat 昇順 + dedup して保持
        // (warp_source_frame は sorted・non-degenerate を前提)。
        let mut warp_markers = event.beat_markers.clone();
        warp_markers.sort_by(|a, b| a.locked_beat.total_cmp(&b.locked_beat));
        warp_markers.dedup_by(|a, b| (a.locked_beat - b.locked_beat).abs() < 1e-9);
        schedule.push(RenderedEvent {
            track_idx,
            cell_clip_id,
            origin_beat: clip.content_to_song_beat(event.take_start_in_clip_beats()),
            start_beat: event_start_beat,
            end_beat: event_end_beat,
            gate_start_beat: clip_gate_start,
            gate_end_beat: clip_gate_end,
            source_id: event.source_id,
            source_start_frames: event.source_start_frames,
            source_end_frames: event.source_end_frames,
            gain_lin,
            pan: event.pan.clamp(-1.0, 1.0),
            sr_ratio,
            pitch_factor,
            pitch_semitones,
            formant_semitones,
            transposable,
            follows_chords,
            // 素材の安定 id で発音を識別する (`RenderedEvent::stream_key` の doc)。
            stream_key: u64::from(event.source_id),
            // 判定は schedule 完成後 (`count_engines_per_track`)。
            needs_engine: false,
            after_instrument: event.after_instrument,
            stretch_ratio,
            nominal_bpm: song.bpm,
            fade_in_beats: event.fade_in_beats.max(0.0),
            fade_out_beats: event.fade_out_beats.max(0.0),
            fade_in_curve: event.fade_in_curve,
            fade_out_curve: event.fade_out_curve,
            fade_in_start_beats: event.take_head_beats - event.fade_in_lead_beats,
            fade_out_end_beats: event.take_head_beats + event.event_length_beats + event.fade_out_trail_beats,
            reversed: event.reversed,
            stretch_mode: event.stretch_mode,
            onsets: onsets_sorted,
            beat_markers: warp_markers,
            chord_basis: chord_tempo.map(|t| song.audio_event_basis(t, clip, event)).unwrap_or_default(),
        });
    }
}

/// 1 track が同時に持てる stretch engine の数。1 個あたり ~1 MB (STFT 120 ms /
/// 2ch) 使うので、`MAX_GRANULAR_EVENTS_PER_TRACK` (256) 相当を確保すると破綻する。
/// 「1 track で **同時に鳴っている** エンジンを要る event (Stretch / formant≠0 / 移動されうる) の数」が上限なので、
/// クロスフェード込みでも実用上 2〜4。32 は十分な余裕。溢れた event はエンジン
/// 無しに degrade する (`render_audio_events` の fallback を参照)。
pub const MAX_STRETCH_ENGINES_PER_TRACK: usize = 32;

/// この event はスペクトルエンジンを要るか。
/// - `Stretch`: 常に要る (時間伸縮 + 移調 + フォルマントを一括で担う)
/// - tape / slice: `formant_semitones != 0` か、移動されうる (r.md #130 の移調 / r.md #157 のコードへの追従、
///   長さと位置を変えずに音程だけ動かす) ときだけ。フォルマント 0 / 移動量 0 の間は (追従する event を除き)
///   完全バイパスで、出力が 1 サンプルも変わらないことを保証する ([`render_uses_engine`])
fn needs_stretch_engine(ev: &RenderedEvent) -> bool {
    ev.stretch_mode == StretchMode::Stretch || ev.formant_semitones != 0.0 || ev.transposable
}

/// この buffer で `ev` を実際にエンジンで描くか (`needs_engine` は容量計画、こちらは描画時の判定)。
/// tape / slice はフォルマントも移動量も 0 ならエンジンを通さない (= 完全バイパス)。ただしコードに追従する event は
/// **いつも**通す — 移動量が箱ごとに 0 と 0 以外を行き来し、素通し ↔ エンジンの切り替えのたびに波形が途切れていた
/// (エンジンの出力は素の波形と位相が揃わない。0 → 0 以外は prime し直しにもなる)。エンジンの中で移動量を変えるのは
/// 連続 (`StretchEngine::render` の移調はストリームの途中で変えられる)。
fn render_uses_engine(ev: &RenderedEvent, shift: i32) -> bool {
    ev.needs_engine
        && (ev.stretch_mode == StretchMode::Stretch || ev.formant_semitones != 0.0 || ev.follows_chords || shift != 0)
}

/// 接する 2 つの発音を同時発音として数える隙間 (拍)。前の event の終わりと後ろの event の頭が同じ buffer に落ちると、
/// その buffer では両方がエンジンを要る (前は終わりまで、後ろは頭から)。1 基を共有させると後ろはその buffer だけ
/// エンジン無しで鳴り (移動量のある tape / slice は移調されない音、Stretch は伸縮だけの degrade)、次の buffer で
/// prime し直して途切れていた。1 buffer (最大 `MAX_FRAMES` = 1024 frame) は 44.1 kHz なら 2,500 BPM 未満で 1 拍より短い。
const ENGINE_HANDOFF_GUARD_BEATS: f64 = 1.0;

/// 各 event の `needs_engine` を確定し、track index → **必要エンジン数**
/// (= 同時に鳴りうる、エンジンを要る event の最大数。接する別の発音も同時に数える: [`ENGINE_HANDOFF_GUARD_BEATS`])
/// を返す。off-RT (compile 時) 専用。
///
/// 数だけを出し、**どの event がどのエンジンを使うかは決めない**。 区間グラフの
/// 貪欲彩色は「使う色数 = 最大同時発音数」で最適だが、**event 集合が変わると
/// 既存 event の色も動く** (例: A[0,2)→0, B[4,8)→0 の間に C[3,5) を足すと B が
/// slot1 へ玉突きする)。 色を永続 pool の位置として使うと、その瞬間に発音中の
/// clip が別エンジンへ移って再 prime = 内部 `reset` (上流ヘッダ自身が
/// 「full reset はクリックが出る」 と TODO に明記) になる。 引き当ては RT 側で
/// `stream_key` で行い、ここは容量計画だけを担う。
fn count_engines_per_track(schedule: &mut [RenderedEvent]) -> Vec<u16> {
    // track index → 「現在鳴っている event の (end_beat, 発音キー, take の頭)」 の集合 (同時発音数の計測)。
    let mut per_track: HashMap<usize, Vec<(f64, u64, f64)>> = HashMap::new();
    let mut max_track = 0usize;
    for ev in schedule.iter_mut() {
        max_track = max_track.max(ev.track_idx);
        ev.needs_engine = needs_stretch_engine(ev);
        if !ev.needs_engine {
            continue;
        }
        let live = per_track.entry(ev.track_idx).or_default();
        // r.md #44: 同時発音の判定は **実際に鳴る区間** (= event span ∩ clip の窓)。
        // 窓で切られて短くなった event に素の span を使うと過大に数えてしまう。
        let audible_start = ev.start_beat.max(ev.gate_start_beat);
        let audible_end = ev.end_beat.min(ev.gate_end_beat);
        // 既に終わっている枠を再利用 (= 同時発音数を数える貪欲彩色と同型)。接する別の発音は再利用しない
        // (`ENGINE_HANDOFF_GUARD_BEATS`)。同じ take の続き (分割の片) は RT でストリームごと引き継ぐ
        // (`StretchEngine::continues`) ので 1 基でよい。
        let reusable = |&(end, key, origin): &(f64, u64, f64)| {
            end + ENGINE_HANDOFF_GUARD_BEATS <= audible_start
                || (end <= audible_start && key == ev.stream_key && origin == ev.origin_beat)
        };
        let slot = (audible_end, ev.stream_key, ev.origin_beat);
        match live.iter().position(reusable) {
            Some(i) => live[i] = slot,
            None if live.len() < MAX_STRETCH_ENGINES_PER_TRACK => live.push(slot),
            // 上限超過: RT で引き当てに失敗し、エンジン無しで degrade する。
            None => {}
        }
    }
    let mut per_track_counts = vec![0u16; if schedule.is_empty() { 0 } else { max_track + 1 }];
    for (track, live) in per_track {
        if let Some(slot) = per_track_counts.get_mut(track) {
            *slot = u16::try_from(live.len()).unwrap_or(u16::MAX);
        }
    }
    per_track_counts
}

/// エンジンに頼む出力の位置: 発音キーと、`el_start` (event の take 頭からの sample) で `u` 座標系
/// (`du` / その位置の `u`) がどこにあるか ([`StretchEngine::continues`] の引数)。
#[derive(Clone, Copy)]
struct StreamAt {
    key: u64,
    el_start: u64,
    du: f64,
    u: f64,
}

/// pool から `at` の発音に対応するエンジンを **安定キーと出力位置で**引き当てる (RT)。
///
/// 1. その発音の **続き** を出せるエンジン (同じキーで出力位置と写像が連続)。 この buffer で既に
///    使われていても取る — 分割の前の片が buffer の途中で鳴り終えたエンジンを後ろの片がそのまま
///    引き継ぐ (続きとして連続しているので、同じ buffer で別の発音と取り合っていない)
/// 2. 同じキーで、直前の buffer に鳴っていなかったエンジン (= この発音の止まっていたストリーム。
///    今も鳴っている同じ素材の別の発音からは奪わない)
/// 3. 空きエンジン (まだどの発音も持っていない)
/// 4. 直前の buffer に鳴っていなかったエンジン (= 鳴り終わった発音の使い回し)
/// 5. この buffer で誰にも取られていないエンジン (取られた発音は次に鳴るとき prime し直す)
///
/// 無関係な編集で pool の並びが変わっても同じ実体に戻るので、発音中に prime し直さない。
/// `stamp` は buffer ごとの連番で、同じ buffer 内で 2 つの発音が同じエンジンを
/// 掴むのを防ぐ。 どれも取れなければ `None` (= degrade)。
/// RT-safe: 線形探索のみ (pool は最大 32)。
fn acquire_engine(engines: &mut [StretchEngine], at: StreamAt, stamp: u64) -> Option<&mut StretchEngine> {
    let free = |e: &StretchEngine| !e.is_claimed(stamp);
    let idle = |e: &StretchEngine| free(e) && !e.was_claimed_before(stamp);
    let pick = engines
        .iter()
        .position(|e| e.continues(at.key, at.el_start, at.du, at.u))
        .or_else(|| engines.iter().position(|e| e.stream_key() == Some(at.key) && idle(e)))
        .or_else(|| engines.iter().position(|e| e.stream_key().is_none() && free(e)))
        .or_else(|| engines.iter().position(idle))
        .or_else(|| engines.iter().position(free))?;
    let engine = engines.get_mut(pick)?;
    engine.claim(stamp);
    Some(engine)
}

/// Does `song` reference any file-backed `AudioSource` that `renderer` has not
/// decoded yet? `true` ⇒ the background decode worker must run a full compile to
/// fill them in. `Generated` sources are excluded (never decoded here).
///
/// 「decode 済み」の判定は `compile_audio_schedule` の再利用条件と**同一**
/// (id 一致 **かつ** origin 一致) でなければならない。id だけで見ると、別
/// project の同 id バッファが「decode 済み」に見えて decode が予約されず、
/// 前 project の音が鳴り続ける。
pub fn has_undecoded_sources(
    song: &Song,
    renderer: &AudioClipRenderer,
    project_dir: Option<&Path>,
) -> bool {
    // r.md #131: 無効トラックだけが参照する素材は decode しない (`compile_audio_schedule` と同じ除外)。
    let parked = sources_only_on_disabled_tracks(song, &song.effectively_enabled_mask());
    song.media.audio_sources.iter().filter(|(id, _)| !parked.contains(id)).any(|(id, source)| {
        let Some(abs) = source.path.resolve(project_dir) else {
            // Generated (廃止) / project_dir 未設定の ProjectRelative は
            // そもそも decode 対象外なので「未 decode」に数えない。
            return false;
        };
        renderer
            .sources
            .get(id)
            .is_none_or(|buf| buf.origin != abs)
    })
}

/// r.md #131: **実効的に無効なトラックのクリップ (アレンジ / セル) からしか参照されない** 音声素材の id。
/// どのクリップにも参照されない素材は含めない (従来どおり decode する — 無効化と無関係な挙動を変えない)。
fn sources_only_on_disabled_tracks(song: &Song, enabled: &[bool]) -> std::collections::HashSet<AudioSourceId> {
    let mut on_enabled = std::collections::HashSet::new();
    let mut on_disabled = std::collections::HashSet::new();
    for (track, &on) in song.tracks.iter().zip(enabled) {
        let set = if on { &mut on_enabled } else { &mut on_disabled };
        for clip in track.all_clips() {
            if let Some(ClipContent::Audio(audio)) = song.clip_contents.get(&clip.content_id) {
                set.extend(audio.events.iter().map(|e| e.source_id));
            }
        }
    }
    on_disabled.retain(|id| !on_enabled.contains(id));
    on_disabled
}

/// 1 track が同時に積分できる tape の読み位置の数 (= 同時に鳴る Raw / Repitch の発音の数)。
/// 溢れた発音は積分無し (= 毎 sample `event_local × ratio` で再計算) に degrade する。
pub const MAX_TAPE_STREAMS_PER_TRACK: usize = 64;

/// E5 (r.md #8): tape (Raw / Repitch) の **読み位置の積分器** 1 本 = 1 つの発音ぶん。
///
/// contiguous 再生では ratio を積分し (tempo automation で ratio が変わっても位置が跳ばない)、
/// 不連続では再 anchor する ([`repitch_source_pos`])。 track ごとの pool
/// (`TrackScratch::repitch_accum`) から **発音キーと出力位置の連続** で引き当てる
/// ([`acquire_tape_cursor`]) — event の並び順の位置で持たないので、track の event 数に上限が無く、
/// 分割の後ろの片は前の片の積分をそのまま引き継ぐ (切り口で丸め直さない)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TapeCursor {
    /// 積分している発音の [`RenderedEvent::stream_key`] (`u64::MAX` = 空き)。
    key: u64,
    /// 最後に読んだ event-local sample (take の頭から、`u64::MAX` = まだ読んでいない)。
    last_el: u64,
    /// 積分した source 位置。
    pos: f64,
    /// 最後に使った buffer の連番 (`ClipRenderState::render_seq`)。
    stamp: u64,
}

impl TapeCursor {
    /// 空き。
    pub const IDLE: Self = Self { key: u64::MAX, last_el: u64::MAX, pos: 0.0, stamp: u64::MAX };
}

/// pool から、`key` の発音が event-local sample `el_start` から読む積分器を引き当てて位置を返す (RT)。
///
/// 1. その発音の **続き** (同じキーで、最後に読んだ次の sample から) — この buffer で既に使われていても
///    取る (分割の前の片が buffer の途中で鳴り終えた位置から後ろの片が続ける)
/// 2. 直前の buffer にも使われていない積分器 (鳴り終わった発音の使い回し)
/// 3. この buffer で使われていない積分器
///
/// 続きでなければ空にして渡す (最初の sample で再 anchor)。 取れなければ `None` (= 積分無し)。
/// RT-safe: 線形探索のみ (pool は `MAX_TAPE_STREAMS_PER_TRACK`)。
fn acquire_tape_cursor(cursors: &mut [TapeCursor], key: u64, el_start: u64, stamp: u64) -> Option<usize> {
    let continues = |c: &TapeCursor| c.key == key && c.last_el != u64::MAX && c.last_el.wrapping_add(1) == el_start;
    let pick = cursors
        .iter()
        .position(continues)
        .or_else(|| cursors.iter().position(|c| c.stamp != stamp && c.stamp != stamp.wrapping_sub(1)))
        .or_else(|| cursors.iter().position(|c| c.stamp != stamp))?;
    let cursor = cursors.get_mut(pick)?;
    if !continues(cursor) {
        *cursor = TapeCursor { key, ..TapeCursor::IDLE };
    }
    cursor.stamp = stamp;
    Some(pick)
}

/// E5 sibling (r.md #8): Repitch (tape) mode の連続 source 位置を 1 sample ぶん進める。
/// contiguous 再生 (`event_local == last + 1`) では `ratio` を積分 (= 位置が連続) し、 tempo
/// automation で ratio が変わっても絶対位置が跳ばない。 不連続 (seek / schedule 変化 / 初回
/// `last == u64::MAX`) では現 ratio で `event_local × ratio` に再 anchor する。 Raw mode は ratio
/// 一定なので積分値は `event_local × ratio` に一致し従来挙動と byte 同一。
fn repitch_source_pos(state: &mut TapeCursor, event_local: u64, ratio: f64) -> f64 {
    if state.last_el != u64::MAX && state.last_el.wrapping_add(1) == event_local {
        state.pos += ratio;
    } else {
        state.pos = event_local as f64 * ratio;
    }
    state.last_el = event_local;
    state.pos
}

/// `render_audio_events` が使う per-track の **可変** 状態への参照束。
/// 実体は `TrackScratch` にあり (= RT で確保しない)、export は自前の
/// `TrackScratch` 配列を使うので live / offline で同じ経路を通る (不変条件 #6)。
pub struct ClipRenderState<'a> {
    /// tape (Raw / Repitch) mode の読み位置の積分器の pool ([`TapeCursor`]、発音キーと出力位置の
    /// 連続で引き当てる)。 E5 (r.md #8): tempo 変化で `event_local × ratio` の絶対位置が跳ぶ click を
    /// 防ぐため、contiguous 再生では ratio を積分する。
    pub repitch_accum: &'a mut [TapeCursor],
    /// r.md #40: per-track の stretch engine pool (添字 = `RenderedEvent::engine_slot`)。
    /// off-thread で確保され `TrackScratch` に配送される。
    pub engines: &'a mut [StretchEngine],
    /// エンジン経路の per-event 出力バッファ (`MAX_FRAMES`)。 fade / gain / pan を
    /// 掛ける前の素の DSP 出力を受ける。
    pub event_l: &'a mut [f32],
    pub event_r: &'a mut [f32],
    /// buffer ごとに増える連番。 同じ buffer 内で 2 つの発音が同じエンジンを
    /// 掴むのを防ぐ (`acquire_engine`)。 実体は `TrackScratch` にある。
    pub render_seq: &'a mut u64,
    /// [`RenderedEvent::after_instrument`] の event の行き先 (`track_l/r` と同じ長さ、`ChainProgram::after_instrument`)。
    /// `None` = 音声入力も持つ楽器が居ない → 他の event と同じバスへ足す。
    pub after_instrument: Option<(&'a mut [f32], &'a mut [f32])>,
}

/// Mix every audio event for `track_idx` into `track_l/track_r` for the
/// frame range `[playhead .. playhead+frames)`. Called from
/// `process_track_owned` after the track buffers are zeroed and before
/// the audio FX chain. Adds (`+=`) to the existing buffer so the
/// instrument plugin's audio output is preserved (= Bitwig Hybrid Track:
/// audio clip output bypasses the instrument and joins the FX chain
/// input alongside it, see §13 Q6).
#[allow(clippy::too_many_arguments)]
pub fn render_audio_events<'p>(
    renderer: &AudioClipRenderer,
    track_idx: usize,
    // r.md #87: この行が今どこから鳴っているか。`0` = アレンジのクリップ列、
    // それ以外 = そのセル 1 つ (`RenderedEvent::cell_clip_id` と一致する event だけ描く)。
    cell_clip_id: u32,
    track_l: &mut [f32],
    track_r: &mut [f32],
    playhead_beats: f64,
    current_bpm: f32,
    sample_rate: u32,
    frames: u32,
    // r.md #130: この行の移調量 (半音、追従しないトラックは 0)。**長さと位置を変えずに**音程だけを動かす —
    // Stretch はスペクトルエンジンの移調に足し、tape / slice は素の出力をエンジンで移調する (テープ式に
    // 読む速度を変えると鳴る長さが変わるため)。波形の描画 (`event_wave_spans`) は長さが変わらないので影響しない。
    // r.md #157: コードトラックへの追従の移動量も同じ経路に足す (`PitchMap::audio_semitones`、buffer ごとの今の位置)。
    pitch: impl Into<PitchMap<'p>>,
    state: &mut ClipRenderState<'_>,
) {
    let pitch: PitchMap<'p> = pitch.into();
    if frames == 0 || current_bpm <= 0.0 || sample_rate == 0 {
        return;
    }
    // pool 争奪の解決用 (同 buffer 内で 2 発音が同じエンジンを掴まないように)。
    *state.render_seq = state.render_seq.wrapping_add(1);
    let render_seq = *state.render_seq;
    let n = frames as usize;
    let samples_per_beat = f64::from(sample_rate) * 60.0 / f64::from(current_bpm);
    let buf_end_beats =
        playhead_beats + f64::from(frames) / samples_per_beat;

    let Some(events) = renderer.track_events.get(track_idx) else {
        return;
    };
    // この buffer の終端より前に始まり (`start_beat` 昇順の二分探索)、playhead より後に終わる event だけを並び順に
    // 辿る (終点の木。この buffer より前に終わった event は、早い長い event があっても舐めない)。
    let before_end = events.starts.partition_point(|s| *s < buf_end_beats);
    for order_idx in events.ends.reaching(before_end, |end| end > playhead_beats) {
        let Some(event) = events.order.get(order_idx).and_then(|&i| renderer.schedule.get(i as usize)) else {
            continue;
        };
        // r.md #87: 行の供給元と違う出どころの event は描かない。
        if event.cell_clip_id != cell_clip_id {
            continue;
        }
        if event.end_beat <= playhead_beats {
            continue;
        }
        let (track_l, track_r) = match &mut state.after_instrument {
            Some((l, r)) if event.after_instrument => (&mut **l, &mut **r),
            _ => (&mut *track_l, &mut *track_r),
        };
        let Some(buffer) = renderer.sources.get(&event.source_id) else {
            continue;
        };
        if buffer.samples.is_empty() {
            continue;
        }

        // Compute the beat-domain overlap of [event.start_beat, event.end_beat)
        // with the buffer's beat range, then convert to per-buffer sample
        // offsets using `samples_per_beat` (= current_bpm based)。
        //
        // r.md #44: さらに **clip の窓** (`gate_*`) とも交差させる。 event の
        // 時間写像 (`event.start_beat` 起点) は動かさないので、窓の内側だけが
        // 鳴り、窓の外は無音になる (= clip の開始・終了が linked clip ごとに独立)。
        let render_start_beat = event
            .start_beat
            .max(playhead_beats)
            .max(event.gate_start_beat);
        let render_end_beat = event.end_beat.min(buf_end_beats).min(event.gate_end_beat);
        if render_end_beat <= render_start_beat {
            continue;
        }
        // 範囲の両端も event の起点も同じ規則 (`boundary_frame`) で frame に写す。切り捨てると buffer 末尾まで続く
        // 音の最後の 1 sample が書かれずに残り (buffer 周期のクリック)、起点は誤差の符号で 1 sample 前後する。
        let frame = |beat: f64| common::timing::boundary_frame(beat - playhead_beats, samples_per_beat);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let buf_off_start = frame(render_start_beat).max(0.0) as usize;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let buf_off_end_raw = frame(render_end_beat).max(0.0) as usize;
        let buf_off_end = buf_off_end_raw.min(n);
        if buf_off_end <= buf_off_start {
            continue;
        }

        // Phase 5 follow-up (audio clip tempo follow) / r.md #6: source 進度 =
        // 手動 stretch_ratio × tempo 追従比 (current_bpm / nominal_bpm)。 この 2 つを
        // 掛けると clip は拍数固定のまま tempo に追従して伸縮する (= MIDI 流)。
        // Repitch / Slice は instant bpm を使う (= pitch / slice trigger の追随性優先)。
        // Stretch は **beat 領域**で写像するのでここは通らない (下記
        // `src_frames_per_beat` — tempo に依らない量なので LP smoothing 自体が不要に
        // なった。 r.md #40 で granular を退役させたときに smoothed bpm 経路ごと撤去)。
        // nominal_bpm は per-event の compile時 song.bpm なので、 base bpm を変えても
        // 追従する (= 旧実装の Stretch は current/song.bpm 駆動で追従しなかった)。
        let nominal_bpm = f64::from(event.nominal_bpm);
        let follow_instant =
            tempo_follow_ratio(event.stretch_ratio, f64::from(current_bpm), nominal_bpm);
        // 「出力 sample → source frame」 の **時間軸** 換算 (= SR 比)。 退化値
        // (0 / 負 / NaN) は 1.0 に倒す defensive (source が止まって drone 化しない)。
        // ※ この下の mode 別合成 (time_stride / read_stride) は、 波形描画側の
        // `common::audio_render::event_wave_spans` と同じ写像でなければならない
        // (= 描いた波形と鳴る音が一致する条件)。 片方だけ変えると
        // 下の `wave_span_binding_tests` (実レンダリング出力と span 列の突き合わせ)
        // が落ちる。
        let time_stride = if event.sr_ratio > 0.0 { event.sr_ratio } else { 1.0 };
        // source を **読む** 速度 = 時間軸 × ピッチ軸。 slice はこれを slice の
        // 内部読み出しにだけ使い、 配置には `time_stride` を使うので、 移調しても
        // 長さが変わらない。
        let read_stride = if event.pitch_factor > 0.0 {
            time_stride * event.pitch_factor
        } else {
            time_stride
        };
        let effective_pitch_ratio = match event.stretch_mode {
            // Repitch (tape 式) は clip 長 stretch + tempo 追従が再生速度に乗る
            // (= pitch も一緒に変わる、 vinyl 流)。 Raw は stretch_ratio / tempo を
            // 無視 (= 時間操作しない定義、 native rate で trim/cut) が、 ピッチ指定は
            // tape として効く (= Ableton Warp-off + Transpose 相当)。
            StretchMode::Repitch => read_stride * follow_instant,
            _ => read_stride,
        };

        // beat-domain fade を per-buffer の current_bpm で sample 換算する (tempo 変化で
        // fade duration もスケールする)。 ランプの端は take の頭から数える。
        let ramps = FadeRamps::new(event, samples_per_beat);
        // **時間写像の起点** (= take の頭) の buffer 内 sample offset (playhead_beats 基準)。
        // source の読み出し・slice の trigger・fade は全部ここからの sample 数 (`event_local`) で
        // 決まるので、分割の片は分割前と同じ `event_local` で同じ音を読む。 通常 |.| <
        // 1 buffer worth of samples (= 数千)、 cast overflow 心配なし。
        // 念のため `clamp` で i64 全範囲に収める (= 異常な beat 値で NaN /
        // Inf になる事故を防ぐ defensive)。
        #[allow(clippy::cast_possible_truncation)]
        let event_start_offset_in_buf = frame(event.origin_beat).clamp(i64::MIN as f64, i64::MAX as f64) as i64;
        let source_len = event
            .source_end_frames
            .saturating_sub(event.source_start_frames);

        // Channel layout: planar samples[ch][frame].
        let l_plane: &[f32] = buffer
            .samples
            .first()
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        let r_plane: &[f32] = if buffer.channels >= 2 {
            buffer
                .samples
                .get(1)
                .map(Vec::as_slice)
                .unwrap_or(l_plane)
        } else {
            l_plane
        };

        // トラックと同じ pan 則 (中央 0 dB の等パワー則、SSoT は `common::audio_render::pan_gains`)。
        let (pan_l, pan_r) = common::audio_render::pan_gains(event.pan);

        // --- 出力範囲を event-local に揃える ------------------------------
        // event_local = i - event_start_offset_in_buf。 負の区間 (= event 開始前)
        // は鳴らさないので、開始 offset をここで前詰めする。
        #[allow(clippy::cast_sign_loss)]
        let first_i = buf_off_start.max(event_start_offset_in_buf.max(0) as usize);
        if first_i >= buf_off_end {
            continue;
        }
        #[allow(clippy::cast_sign_loss)]
        let el_start = (first_i as i64 - event_start_offset_in_buf) as u64;
        let count = (buf_off_end - first_i).min(state.event_l.len()).min(state.event_r.len());

        // r.md #40: この event に割り当てられたスペクトルエンジン。
        // - `Stretch`: 時間伸縮 + 移調 + フォルマントを 1 段で担う (granular を置換)
        // - tape / slice + formant≠0: 素の DSP 出力に **フォルマントだけ**掛ける後段
        //
        // `None` = formant 0 / 移動量 0 の tape / slice (= 完全バイパスで出力が 1 サンプルも
        // 変わらない。コードに追従する event は除く) か、pool 上限超過 / 配送待ちの degrade。 degrade した Stretch は
        // 下の tape 経路を **ピッチ比なし**の伸縮率で通るので、長さと拍同期は保たれ、
        // 伸縮率 1.0 近傍 (= 大多数) では正しい出力と一致する。
        // この buffer の先頭出力サンプルに対応する take-local beat。 playhead_beats は engine が
        // 積分した真の拍位置なので、buffer を跨いでも tempo が変わっても連続。
        let first_beat = playhead_beats + first_i as f64 / samples_per_beat - event.origin_beat;
        let stretch_map = stretch_u_of(event, buffer.sample_rate, first_beat, el_start, samples_per_beat);
        // エンジンの `u` 座標系: Stretch は source 位置 (du = SR 比)、tape / slice は出力 sample (du = 1)。
        let at = if event.stretch_mode == StretchMode::Stretch {
            StreamAt { key: event.stream_key, el_start, du: time_stride, u: stretch_map(el_start) }
        } else {
            StreamAt { key: event.stream_key, el_start, du: 1.0, u: el_start as f64 }
        };
        // compile 時に移調されうると決まった event だけが移調 / 追従を受ける (容量計画と食い違う値は捨てる)。
        let transpose = if event.transposable {
            let pos = if event.stretch_mode == StretchMode::Stretch { at.u } else { el_start as f64 * effective_pitch_ratio };
            let source_frame = crate::pitch_map::event_source_frame(event, pos);
            pitch.audio_semitones(event, source_frame, first_beat + event.origin_beat)
        } else {
            0
        };
        let engine = if render_uses_engine(event, transpose) {
            acquire_engine(state.engines, at, render_seq)
        } else {
            None
        };

        if let Some(engine) = engine {
            let out_l = &mut state.event_l[..count];
            let out_r = &mut state.event_r[..count];
            match event.stretch_mode {
                StretchMode::Stretch => {
                    engine.render(
                        event.stream_key,
                        clamp_semitones(event.pitch_semitones + transpose as f32, PITCH_SEMITONES_LIMIT),
                        event.formant_semitones,
                        // formant 0 でも「移調中はスペクトル包絡を据え置く」。
                        // これが r.md #40 の依頼そのもの (= Ableton Complex Pro の
                        // Formants=100% / Cubase VariAudio / Melodyne 流)。
                        true,
                        el_start,
                        time_stride,
                        stretch_map,
                        |u| {
                            source_frame_lerp(
                                l_plane,
                                r_plane,
                                event.source_start_frames,
                                event.source_end_frames,
                                buffer.frames,
                                source_len,
                                u,
                                event.reversed,
                            )
                            .unwrap_or((0.0, 0.0))
                        },
                        out_l,
                        out_r,
                    );
                }
                mode => {
                    // テープ / slice の素の出力を 1:1 (`du = 1`) で食わせ、スペクトル包絡と
                    // 移動量 (r.md #130 の移調 + r.md #157 の追従) だけを動かす。1:1 なので長さは変わらない。
                    // 移調 0 ならエンジンは `formantMultiplier != 1` で包絡処理だけを走らせ、移調中は
                    // Stretch と同じく包絡を据え置く (チップマンク化させない)。コードに追従する event は
                    // 移動量 0 の間もエンジンを通るので、包絡の据え置きを 0 を跨ぐたびに切り替えず、いつも据え置く
                    // (移動量 0 では据え置きは素通しと同じ包絡になる)。
                    // 積分器はエンジンが次に食わせる位置 (先読みの続き) から引き当て、borrow 衝突を
                    // 避けるためコピーして使い、後で書き戻す。
                    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                    let fetch_from = engine.next_fetch_u(at.key, at.el_start, at.du, at.u) as u64;
                    let cursor = acquire_tape_cursor(state.repitch_accum, event.stream_key, fetch_from, render_seq);
                    let mut accum = cursor.and_then(|c| state.repitch_accum.get(c).copied());
                    engine.render(
                        event.stream_key,
                        transpose as f32,
                        event.formant_semitones,
                        transpose != 0 || event.follows_chords,
                        el_start,
                        1.0,
                        |el| el as f64,
                        |u| {
                            #[allow(clippy::cast_sign_loss, clippy::cast_possible_truncation)]
                            let event_local = u as u64;
                            if mode == StretchMode::Slice {
                                slice_sample_at(
                                    event_local,
                                    follow_instant,
                                    time_stride,
                                    read_stride,
                                    l_plane,
                                    r_plane,
                                    event.source_start_frames,
                                    event.source_end_frames,
                                    buffer.frames,
                                    &event.onsets,
                                    event.reversed,
                                )
                            } else {
                                tape_sample_at(
                                    event_local,
                                    effective_pitch_ratio,
                                    l_plane,
                                    r_plane,
                                    event.source_start_frames,
                                    event.source_end_frames,
                                    buffer.frames,
                                    source_len,
                                    event.reversed,
                                    accum.as_mut(),
                                )
                            }
                        },
                        out_l,
                        out_r,
                    );
                    if let (Some(value), Some(slot)) = (accum, cursor.and_then(|c| state.repitch_accum.get_mut(c))) {
                        *slot = value;
                    }
                }
            }

            // fade / gain / pan は DSP 経路に依らず同じ順序で掛ける
            // (= 従来の per-sample ループと同一の演算)。
            for k in 0..count {
                let env = ramps.gain(el_start + k as u64) * event.gain_lin;
                if env == 0.0 {
                    continue;
                }
                let i = first_i + k;
                track_l[i] += out_l[k] * env * pan_l;
                track_r[i] += out_r[k] * env * pan_r;
            }
            continue;
        }

        // --- エンジン不要 / 不在: 従来の per-sample テープ経路 ---------------
        // formant 0 の Raw / Repitch / Slice はここを通り、出力は r.md #40 前と
        // **1 サンプルも変わらない**。
        let mut repitch_state = acquire_tape_cursor(state.repitch_accum, event.stream_key, el_start, render_seq)
            .and_then(|c| state.repitch_accum.get_mut(c));
        // degrade した Stretch は「ピッチ比を掛けない伸縮率」で読む (= 長さと拍
        // 同期は保たれる)。 伸縮率 1.0 (= clip が project tempo と一致) では
        // 正しい出力と一致するので、実用上ほぼ無害。
        let tape_ratio = if event.stretch_mode == StretchMode::Stretch {
            time_stride * follow_instant
        } else {
            effective_pitch_ratio
        };

        for i in buf_off_start..buf_off_end {
            // event_local = take の頭からの sample offset。 i は buffer 内 offset、 buffer 開始は
            // playhead_beats、 take の頭は buf 内 offset `event_start_offset_in_buf`。
            // よって `event_local = i - event_start_offset_in_buf` (= 負 / 範囲外なら skip)。
            let event_local_signed = i as i64 - event_start_offset_in_buf;
            if event_local_signed < 0 {
                continue;
            }
            #[allow(clippy::cast_sign_loss)]
            let event_local = event_local_signed as u64;

            // Fade envelope (in × out)。 beat-domain fade → samples 換算済のランプを per-sample 比較。
            let env = ramps.gain(event_local) * event.gain_lin;
            if env == 0.0 {
                continue;
            }

            // stretch_mode ごとに source sample 取得経路を分岐する。
            // - Raw / Repitch: 直接 source を読む (linear interp、 Repitch は
            //   effective_pitch_ratio に tempo_ratio 込み)
            // - Slice: transient slicing。 onset (event.onsets) を slice trigger に
            //   slice_sample_at が tempo 追従再生 (= onset 自動検出は r.md #8 B1 で実装)
            // - Stretch: 本来はスペクトル経路。 ここに来るのは engine 不在の
            //   degrade だけで、`tape_ratio` (ピッチ比なしの伸縮率) で読む。
            let (s_l, s_r) = if event.stretch_mode == StretchMode::Slice {
                slice_sample_at(
                    event_local,
                    // slice 配置にも clip 長 stretch + tempo 追従を合成 (instant)。
                    follow_instant,
                    time_stride,
                    read_stride,
                    l_plane,
                    r_plane,
                    event.source_start_frames,
                    event.source_end_frames,
                    buffer.frames,
                    &event.onsets,
                    event.reversed,
                )
            } else {
                tape_sample_at(
                    event_local,
                    tape_ratio,
                    l_plane,
                    r_plane,
                    event.source_start_frames,
                    event.source_end_frames,
                    buffer.frames,
                    source_len,
                    event.reversed,
                    repitch_state.as_deref_mut(),
                )
            };

            track_l[i] += s_l * env * pan_l;
            track_r[i] += s_r * env * pan_r;
        }
    }
}

/// event の fade を 1 buffer の sample 領域 (current_bpm) に写したランプ。 位置は **take の頭**
/// からの sample 数で持つ — 分割の片はランプの端を take の座標で共有するので、切り口を跨いだ
/// ランプも分割前と同じゲインになる (`AudioEvent::fade_in_lead_beats`)。
struct FadeRamps {
    /// fade-in のランプが始まる sample (take の頭から)。
    in_start: i64,
    in_len: u64,
    in_curve: FadeCurve,
    /// fade-out のランプが終わる sample (take の頭から、exclusive)。
    out_end: i64,
    out_len: u64,
    out_curve: FadeCurve,
}

impl FadeRamps {
    fn new(event: &RenderedEvent, samples_per_beat: f64) -> Self {
        // ランプの端は発音の端と同じ規則 (`boundary_frame`) で写す: 浮動小数の誤差で整数のすぐそばに
        // 来た値を整数へ吸着するので、片ごとに足し直したランプの端 (head + length + trail) が
        // 分割前の端と同じ sample に落ちる。
        #[allow(clippy::cast_possible_truncation)]
        let at = |beats: f64| common::timing::boundary_frame(beats, samples_per_beat).clamp(i64::MIN as f64, i64::MAX as f64) as i64;
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let len = |beats: f64| (beats * samples_per_beat).max(0.0) as u64;
        Self {
            in_start: at(event.fade_in_start_beats),
            in_len: len(event.fade_in_beats),
            in_curve: event.fade_in_curve,
            out_end: at(event.fade_out_end_beats),
            out_len: len(event.fade_out_beats),
            out_curve: event.fade_out_curve,
        }
    }

    /// take の頭から `event_local` sample 目の fade ゲイン (in × out)。 RT: 確保・分岐の山なし。
    #[inline]
    fn gain(&self, event_local: u64) -> f32 {
        #[allow(clippy::cast_possible_wrap)]
        let el = event_local as i64;
        #[allow(clippy::cast_sign_loss)]
        let into_in = el.saturating_sub(self.in_start).max(0) as u64;
        #[allow(clippy::cast_sign_loss)]
        let tail = self.out_end.saturating_sub(el).saturating_sub(1).max(0) as u64;
        fade_envelope(into_in, self.in_len, self.in_curve) * fade_envelope(tail, self.out_len, self.out_curve)
    }
}

/// Stretch (スペクトル経路) の時間写像: 出力 sample `el` (take の頭から) → source 位置 `u`
/// (source 窓の頭から)。 `first_beat` は `el_start` に対応する take-local 拍。
///
/// 写像は **beat 領域**で持つ。 「1 拍あたり消費する source frame 数」 =
/// `source_sr * 60 / nominal_bpm * stretch_ratio` は **tempo に依らない**ので、tempo automation でも
/// source 位置が跳ばず (= 旧 granular の grain lock-in ring と LP smoothed bpm が不要になった)、かつ
/// 拍にロックしたまま追従する。 波形描画側 (`event_wave_spans` の `nominal_fpb * stretch`) と同一の量で、
/// 「描いた波形 = 鳴る音」 が保たれる。 warp marker は source frame を take の拍に pin するので、
/// 戻り値の絶対 source frame を窓の起点へ寄せる。
fn stretch_u_of(
    event: &RenderedEvent,
    source_sample_rate: u32,
    first_beat: f64,
    el_start: u64,
    samples_per_beat: f64,
) -> impl Fn(u64) -> f64 + '_ {
    let nominal_bpm = f64::from(event.nominal_bpm);
    let src_frames_per_beat = if nominal_bpm > 0.0 {
        f64::from(source_sample_rate) * 60.0 / nominal_bpm * event.stretch_ratio
    } else {
        0.0
    };
    let warped = event.beat_markers.len() >= 2;
    move |el: u64| -> f64 {
        #[allow(clippy::cast_precision_loss)]
        let beat = first_beat + el.saturating_sub(el_start) as f64 / samples_per_beat;
        if warped && let Some(sf) = common::audio_render::warp_source_frame(beat, &event.beat_markers) {
            #[allow(clippy::cast_precision_loss)]
            return sf - event.source_start_frames as f64;
        }
        beat * src_frames_per_beat
    }
}

/// tape 系 (Raw / Repitch、および engine 不在で degrade した Stretch) の
/// 1 サンプル読み出し。 `ratio` は「出力 1 sample あたり進む source frame 数」。
///
/// E5 (r.md #8): `state` を渡すと source 位置を **積分**する。 contiguous 再生
/// (`event_local == last + 1`) では ratio を足し込み、tempo automation で ratio が
/// 変わっても絶対位置が跳ばない (= click 防止)。 不連続 (seek / schedule 変化 /
/// 初回) では現 ratio で `event_local × ratio` に再 anchor する。 `None` は
/// 従来どおり毎回 `event_local × ratio` (= ratio 一定なら積分値と一致)。
///
/// 範囲外 (負 / source 窓外 / buffer 外) は `(0.0, 0.0)`。
/// RT 安全: 確保なし・panic なし。
#[inline]
#[allow(clippy::too_many_arguments)]
fn tape_sample_at(
    event_local: u64,
    ratio: f64,
    l_plane: &[f32],
    r_plane: &[f32],
    source_start: u64,
    source_end: u64,
    buffer_frames: u64,
    source_len: u64,
    reversed: bool,
    state: Option<&mut TapeCursor>,
) -> (f32, f32) {
    let source_pos = match state {
        Some(state) => repitch_source_pos(state, event_local, ratio),
        None => event_local as f64 * ratio,
    };
    let source_pos = if reversed {
        source_len as f64 - 1.0 - source_pos
    } else {
        source_pos
    };
    // NaN も弾く (退化 ratio の伝播)。
    if source_pos < 0.0 || source_pos.is_nan() {
        return (0.0, 0.0);
    }
    let i0 = source_pos.floor() as i64;
    let frac = (source_pos - i0 as f64) as f32;
    if i0 < 0 {
        return (0.0, 0.0);
    }
    #[allow(clippy::cast_sign_loss)]
    let abs_idx0 = source_start + i0 as u64;
    let abs_idx1 = abs_idx0 + 1;
    if abs_idx0 >= source_end || abs_idx0 >= buffer_frames {
        return (0.0, 0.0);
    }
    let s_l0 = l_plane.get(abs_idx0 as usize).copied().unwrap_or(0.0);
    let s_r0 = r_plane.get(abs_idx0 as usize).copied().unwrap_or(0.0);
    let s_l1 = l_plane.get(abs_idx1 as usize).copied().unwrap_or(s_l0);
    let s_r1 = r_plane.get(abs_idx1 as usize).copied().unwrap_or(s_r0);
    (s_l0 + (s_l1 - s_l0) * frac, s_r0 + (s_r1 - s_r0) * frac)
}

/// event-local な **小数** source 位置 `pos_in_event` (= `source_start` 起点の
/// source frame) から linear interpolation で 1 frame 取り出す。 Stretch /
/// slice が source SR ≠ engine SR で小数進度になるため、 整数 index 直読では
/// 1 frame 単位の量子化ノイズが乗る (44.1k→48k は毎 sample 位相がずれる)。
/// 範囲外 (負 / NaN / source 窓外 / buffer 外) は `None`。
/// RT 安全: 確保なし・panic なし (`slice::get` で境界を吸収)。
#[inline]
#[allow(clippy::too_many_arguments)]
fn source_frame_lerp(
    l_plane: &[f32],
    r_plane: &[f32],
    source_start: u64,
    source_end: u64,
    buffer_frames: u64,
    source_len: u64,
    pos_in_event: f64,
    reversed: bool,
) -> Option<(f32, f32)> {
    // NaN / Inf (退化した ratio の伝播) も含めて弾く。
    if !pos_in_event.is_finite() || pos_in_event < 0.0 || pos_in_event >= source_len as f64 {
        return None;
    }
    // reversed は source 窓の末尾から手前へ読む (小数位置のまま反転)。
    let abs = source_start as f64
        + if reversed {
            (source_len - 1) as f64 - pos_in_event
        } else {
            pos_in_event
        };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let i0 = abs.floor() as u64;
    #[allow(clippy::cast_possible_truncation)]
    let frac = (abs - i0 as f64) as f32;
    if i0 >= source_end || i0 >= buffer_frames {
        return None;
    }
    let l0 = l_plane.get(i0 as usize).copied().unwrap_or(0.0);
    let r0 = r_plane.get(i0 as usize).copied().unwrap_or(0.0);
    // 次 frame が窓外なら補間せず l0/r0 を保持 (= 端で 0 に落ちない)。
    let i1 = i0 + 1;
    let (l1, r1) = if i1 < source_end && i1 < buffer_frames {
        (
            l_plane.get(i1 as usize).copied().unwrap_or(l0),
            r_plane.get(i1 as usize).copied().unwrap_or(r0),
        )
    } else {
        (l0, r0)
    };
    Some((l0 + (l1 - l0) * frac, r0 + (r1 - r0) * frac))
}

/// Phase 5 follow-up (StretchMode::Slice): transient-based slice 再生。
/// `onsets` (= source 内 transient sample 位置) で分割した slice を、 各 slice
/// の trigger beat 位置で出力に流す。 slice は **native rate で再生** (= pitch
/// 保持、 source 整数 index 直読)、 slice の trigger 位置は
/// `onsets[i] / tempo_ratio` で出力 sample 位置にマップされる (= 拍子に
/// ロック)。
///
/// MVP scope (Ableton / Live 流の Slice mode):
/// - tempo 上昇 (= ratio > 1): slice が出力上で詰まる → 1 つ前の slice が
///   終了前に次 slice が triggered (= cut)。 出力に「gap が無く詰まる」 感
/// - tempo 下降 (= ratio < 1): slice 間に gap が出る (= silence)。 transient
///   は kept、 slice 末尾の余韻が伸びる
/// - onsets が空: source 全体を 1 slice として再生 (= Raw に近い挙動)
/// - linear interp 無し (= 整数 index 直読、 grain 内 native rate のため
///   aliasing 影響小)
/// - reversed: source 末尾から読む (= slice 内 source position を反転)
///
/// RT 安全: heap 確保なし、 onsets slice の binary search のみ。
#[allow(clippy::too_many_arguments)]
fn slice_sample_at(
    event_local: u64,
    tempo_ratio: f64,
    // **時間軸** の換算比 (= `source_sr / engine_sr`)。 slice の **trigger 位置の
    // 写像** に効く。 落とすと source SR ≠ engine SR で slice 境界が出力上でずれる。
    time_stride: f64,
    // slice **内部** の読み進み (= `time_stride × pitch_factor`)。 移調すると slice
    // 本体が速く / 遅くなる (= Ableton Beats mode の Transpose と同じで、 trigger
    // グリッドは動かず slice の鳴る長さだけ変わる)。
    read_stride: f64,
    l_plane: &[f32],
    r_plane: &[f32],
    source_start: u64,
    source_end: u64,
    buffer_frames: u64,
    onsets: &[u64],
    reversed: bool,
) -> (f32, f32) {
    let source_len = source_end.saturating_sub(source_start);
    if source_len == 0 {
        return (0.0, 0.0);
    }

    // onsets が空 / 不足の場合は source 全体を 1 slice (= event 頭で 1 回 trigger、
    // 以降 native rate 再生)。 slice の定義どおり時間伸縮はしない (伸ばした分の
    // 余りは無音、 縮めた分は cut)。
    if onsets.is_empty() {
        return source_frame_lerp(
            l_plane,
            r_plane,
            source_start,
            source_end,
            buffer_frames,
            source_len,
            event_local as f64 * read_stride,
            reversed,
        )
        .unwrap_or((0.0, 0.0));
    }

    // 出力 sample 位置 event_local が含まれる slice を探す。 出力 sample →
    // source frame の写像率 `map_rate` (= 時間軸の伸縮 × SR 比) で両空間を往復する:
    // slice i の trigger 出力位置 = `onsets[i] / map_rate`。 binary search で
    // 「`onsets[i] / map_rate <= event_local` を満たす最大 i」 を求める
    // (map_rate > 0 なら monotonically increasing)。
    let map_rate = tempo_ratio * time_stride;
    if !map_rate.is_finite() || map_rate <= 0.0 {
        return (0.0, 0.0);
    }
    // event_local * map_rate に対応する onsets index を比較で探す
    // (= `onsets[i] <= event_local * map_rate` を満たす最大 i)。
    let threshold = (event_local as f64 * map_rate) as u64;
    // partition_point: onsets[i] <= threshold な要素数 = i のとき返る。 i-1
    // が「該当 slice index」 (= i == 0 なら slice 開始前で silence)。
    let count = onsets.partition_point(|&o| o <= threshold);
    if count == 0 {
        // event_local が onsets[0] / map_rate より前 (= まだ最初の slice 前)
        // の場合は silence。 これは onsets[0] > 0 のときのみ起き、 通常は
        // onsets[0] = 0 で event 開始と同時に最初の slice が triggered。
        return (0.0, 0.0);
    }
    let slice_idx = count - 1;
    let slice_source_start = onsets[slice_idx];
    let slice_source_end = onsets
        .get(slice_idx + 1)
        .copied()
        .unwrap_or(source_len);
    // slice trigger 出力位置 (sample 単位): `onsets[i] / map_rate` の floor。
    // 整数化で 1 sample 単位の誤差。
    let slice_trigger_output = (slice_source_start as f64 / map_rate) as u64;
    if event_local < slice_trigger_output {
        return (0.0, 0.0);
    }
    // slice 内 elapsed。 出力上の sample 数に read_stride を掛けて source frame
    // へ写す (= slice 本体は native rate 再生、 移調時のみその比で速くなる)。
    let slice_local = event_local - slice_trigger_output;
    let source_pos_in_event = slice_source_start as f64 + slice_local as f64 * read_stride;
    if source_pos_in_event >= slice_source_end as f64 {
        // slice 末尾を越えた (= tempo 下降で gap、 silence で次 slice 待ち)
        return (0.0, 0.0);
    }
    source_frame_lerp(
        l_plane,
        r_plane,
        source_start,
        source_end,
        buffer_frames,
        source_len,
        source_pos_in_event,
        reversed,
    )
    .unwrap_or((0.0, 0.0))
}

/// clip 再生の外形仕様 (時間写像 / 長さ / mode 別のピッチの効き方 / フォルマント
/// 配線) を、live と export が共有する `render_audio_events` 越しに検証する。
///
/// r.md #40 で Stretch の DSP を granular からスペクトル方式へ置き換えたので、
/// grain 内部挙動 (hop / lock-in ring) に依存していた旧テストは廃し、
/// **外から観測できる契約**だけを固定する。DSP そのものの性質 (移調で包絡が
/// 動かない等) は `crate::stretch_engine` 側のテストが担う。
#[cfg(test)]
mod render_tests {
    use super::*;

    /// 隣接の突き合わせ表は、全クリップを舐めて `|境界 - 拍| < 1e-6` を探すのと同じ答えを返す
    /// (自分自身は数えない / 誤差の内外 / NaN の境界)。
    #[test]
    fn 隣接の突き合わせは全クリップを舐めた答えと同じ() {
        let clip = |id: u32, start_beat: f64, length_beats: f64| Clip { id, start_beat, length_beats, ..Clip::default() };
        let clips = vec![
            clip(1, 4.0, 4.0),
            clip(2, 0.0, 4.0),
            clip(3, 8.0 + 5e-7, 2.0),
            clip(4, 8.0 - 2e-6, 1.0),
            clip(5, f64::NAN, 1.0),
            clip(6, 12.0, 0.0),
        ];
        let n = ClipNeighbors::of(&clips);
        for c in &clips {
            let (s0, e0) = c.song_window();
            let prev = clips.iter().any(|o| o.id != c.id && (o.start_beat + o.length_beats - s0).abs() < 1e-6);
            let next = clips.iter().any(|o| o.id != c.id && (o.start_beat - e0).abs() < 1e-6);
            assert_eq!(ClipNeighbors::at(&n.ends, s0, c).is_some(), prev, "prev of {}", c.id);
            assert_eq!(ClipNeighbors::at(&n.starts, e0, c).is_some(), next, "next of {}", c.id);
        }
    }

    const ENGINE_SR: u32 = 48_000;
    const BPM: f32 = 120.0;
    /// 4 拍 @ 120 BPM = 2 秒 (= 1 秒素材の 2 倍に stretch)。
    const LEN_BEATS: f64 = 4.0;

    /// 1 秒ぶんの ramp (0.0 → 1.0) 素材。 出力値がそのまま「source のどこを
    /// 読んでいるか」 を表すので、 テープ経路の時間写像を直接 assert できる。
    fn ramp_source(source_sr: u32) -> AudioSourceBuffer {
        let frames = u64::from(source_sr);
        let samples: Vec<f32> = (0..frames).map(|i| i as f32 / (frames - 1) as f32).collect();
        AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://ramp"),
            sample_rate: source_sr,
            channels: 1,
            frames,
            samples: vec![samples],
        }
    }

    /// 1 秒ぶんの 440 Hz サイン × 直線エンベロープ (0.0 → 1.0)。
    /// **スペクトル経路の時間写像を測るための素材**。 素の ramp (= ほぼ DC) は
    /// 位相ボコーダの位相ランダム化 (伸縮比 2 倍以上で作動) で値が揺れて指標に
    /// ならないが、 振幅エンベロープは解析位置にそのまま追従するので、
    /// 「出力 f 地点の音量 = source f 地点の音量」 で時間写像を直接検算できる。
    fn ramped_sine_source(source_sr: u32) -> AudioSourceBuffer {
        let frames = u64::from(source_sr);
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                let env = i as f32 / (frames - 1) as f32;
                let phase = std::f64::consts::TAU * 440.0 * i as f64 / f64::from(source_sr);
                (phase.sin() as f32) * env
            })
            .collect();
        AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://ramped-sine"),
            sample_rate: source_sr,
            channels: 1,
            frames,
            samples: vec![samples],
        }
    }

    /// `center` 周りの局所 RMS (= その地点の音量)。
    fn local_rms(x: &[f32], center: usize, half_width: usize) -> f64 {
        let lo = center.saturating_sub(half_width);
        let hi = (center + half_width).min(x.len());
        if hi <= lo {
            return 0.0;
        }
        let sum: f64 = x[lo..hi].iter().map(|v| f64::from(*v) * f64::from(*v)).sum();
        (sum / (hi - lo) as f64).sqrt()
    }

    /// 1 秒ぶんの正弦波素材 (フォルマント / 移調の配線確認用)。
    fn sine_source(source_sr: u32, freq: f64) -> AudioSourceBuffer {
        let frames = u64::from(source_sr);
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                (std::f64::consts::TAU * freq * i as f64 / f64::from(source_sr)).sin() as f32 * 0.5
            })
            .collect();
        AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://sine"),
            sample_rate: source_sr,
            channels: 1,
            frames,
            samples: vec![samples],
        }
    }

    fn render_clip(source_sr: u32, mode: StretchMode, onsets: Vec<u64>) -> Vec<f32> {
        render_clip_pitched(source_sr, mode, onsets, 0.0)
    }

    fn render_clip_pitched(
        source_sr: u32,
        mode: StretchMode,
        onsets: Vec<u64>,
        semitones: f32,
    ) -> Vec<f32> {
        render_clip_full(ramp_source(source_sr), mode, onsets, semitones, 0.0)
    }

    fn render_clip_full(
        buffer: AudioSourceBuffer,
        mode: StretchMode,
        onsets: Vec<u64>,
        semitones: f32,
        formant: f32,
    ) -> Vec<f32> {
        render_clip_stereo(buffer, mode, onsets, semitones, formant, None).0
    }

    /// clip 全長を 512 frame ずつ render して **L / R 両方**を返す。
    /// engine pool は `count_engines_per_track` が出した必要数を off-RT で確保する
    /// (= live の publish 経路 / export の walk と同じ手順)。
    /// `transpose` = r.md #130 のグローバルトランスポーズ (`Some` で event を移調されうるものとして compile し、
    /// その値を毎 buffer 渡す)。
    fn render_clip_stereo(
        buffer: AudioSourceBuffer,
        mode: StretchMode,
        onsets: Vec<u64>,
        semitones: f32,
        formant: f32,
        transpose: Option<i32>,
    ) -> (Vec<f32>, Vec<f32>) {
        let source_sr = buffer.sample_rate;
        let source_frames = buffer.frames;
        let schedule = vec![RenderedEvent {
            track_idx: 0,
            cell_clip_id: 0,
            origin_beat: 0.0,
            start_beat: 0.0,
            end_beat: LEN_BEATS,
            gate_start_beat: f64::NEG_INFINITY,
            gate_end_beat: f64::INFINITY,
            source_id: 1,
            source_start_frames: 0,
            source_end_frames: source_frames,
            gain_lin: 1.0,
            pan: 0.0,
            sr_ratio: sample_rate_ratio(source_sr, ENGINE_SR),
            pitch_factor: pitch_factor(semitones),
            pitch_semitones: semitones,
            formant_semitones: formant,
            transposable: transpose.is_some(),
            follows_chords: false,
            stream_key: 1,
            needs_engine: false,
            after_instrument: false,
            stretch_ratio: stretch_ratio_for(source_frames, source_sr, LEN_BEATS, BPM),
            nominal_bpm: BPM,
            fade_in_beats: 0.0,
            fade_out_beats: 0.0,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_start_beats: 0.0,
            fade_out_end_beats: LEN_BEATS,
            reversed: false,
            stretch_mode: mode,
            onsets,
            beat_markers: Vec::new(),
                chord_basis: Default::default(),
        }];
        let mut sources = HashMap::new();
        sources.insert(1u32, Arc::new(buffer));
        let renderer = AudioClipRenderer::new(schedule, sources);

        let n_engines = renderer.engines_per_track.first().copied().unwrap_or(0);
        let mut engines: Vec<StretchEngine> = (0..n_engines)
            .map(|_| StretchEngine::new(ENGINE_SR).expect("stretch engine"))
            .collect();

        let samples_per_beat = f64::from(ENGINE_SR) * 60.0 / f64::from(BPM);
        let total = (LEN_BEATS * samples_per_beat) as usize;
        let mut accum = vec![TapeCursor::IDLE; 4];
        let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut render_seq = 0u64;
        let mut out_l: Vec<f32> = Vec::with_capacity(total);
        let mut out_r: Vec<f32> = Vec::with_capacity(total);
        while out_l.len() < total {
            let frames = 512.min(total - out_l.len());
            let mut l = vec![0.0f32; frames];
            let mut r = vec![0.0f32; frames];
            render_audio_events(
                &renderer,
                0,
                0,
                &mut l,
                &mut r,
                out_l.len() as f64 / samples_per_beat,
                BPM,
                ENGINE_SR,
                frames as u32,
                transpose.unwrap_or(0),
                &mut ClipRenderState {
                    repitch_accum: &mut accum,
                    engines: &mut engines,
                    event_l: &mut event_l,
                    event_r: &mut event_r,
                    render_seq: &mut render_seq,
                    after_instrument: None,
                },
            );
            out_l.extend_from_slice(&l);
            out_r.extend_from_slice(&r);
        }
        // pan 中央 (equal-power × √2) は利得 1.0 に戻る前提を固定する。
        (out_l, out_r)
    }

    /// r.md #44: clip の窓 (`gate_*`) の外は 1 sample も出さない。 event 自身の
    /// 時間写像 (`start_beat` 起点の source 読み出し) は変えないので、窓の内側は
    /// gate 無しのときと **完全に同じ波形** になる。
    ///
    /// これが audio 側の「clip の開始・終了」 の実体で、旧実装は gate を持たず
    /// event 長だけが鳴る範囲を決めていた (= 共有 content を書き換えないと clip 長が
    /// 効かず、書き換えると linked clip を巻き込む、という袋小路だった)。
    #[test]
    fn clip_window_gate_mutes_outside_and_keeps_inside_identical() {
        let source = Arc::new(ramped_sine_source(ENGINE_SR));
        let source_frames = source.frames;
        let samples_per_beat = f64::from(ENGINE_SR) * 60.0 / f64::from(BPM);
        let render = |gate: (f64, f64)| -> Vec<f32> {
            let schedule = vec![RenderedEvent {
                track_idx: 0,
                cell_clip_id: 0,
                origin_beat: 0.0,
                start_beat: 0.0,
                end_beat: LEN_BEATS,
                gate_start_beat: gate.0,
                gate_end_beat: gate.1,
                source_id: 1,
                source_start_frames: 0,
                source_end_frames: source_frames,
                gain_lin: 1.0,
                pan: 0.0,
                sr_ratio: sample_rate_ratio(source.sample_rate, ENGINE_SR),
                pitch_factor: 1.0,
                pitch_semitones: 0.0,
                formant_semitones: 0.0,
                transposable: false,
                follows_chords: false,
                stream_key: 1,
                needs_engine: false,
                after_instrument: false,
                stretch_ratio: 1.0,
                nominal_bpm: BPM,
                fade_in_beats: 0.0,
                fade_out_beats: 0.0,
                fade_in_curve: FadeCurve::Linear,
                fade_out_curve: FadeCurve::Linear,
                fade_in_start_beats: 0.0,
                fade_out_end_beats: LEN_BEATS,
                reversed: false,
                stretch_mode: StretchMode::Raw,
                onsets: Vec::new(),
                beat_markers: Vec::new(),
                chord_basis: Default::default(),
            }];
            let mut sources = HashMap::new();
            sources.insert(1u32, Arc::clone(&source));
            let renderer = AudioClipRenderer::new(schedule, sources);
            let total = (LEN_BEATS * samples_per_beat) as usize;
            let mut accum = vec![TapeCursor::IDLE; 4];
            let mut engines: Vec<StretchEngine> = Vec::new();
            let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
            let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
            let mut render_seq = 0u64;
            let mut out: Vec<f32> = Vec::with_capacity(total);
            while out.len() < total {
                let frames = 512.min(total - out.len());
                let mut l = vec![0.0f32; frames];
                let mut r = vec![0.0f32; frames];
                render_audio_events(
                    &renderer,
                    0,
                    0,
                    &mut l,
                    &mut r,
                    out.len() as f64 / samples_per_beat,
                    BPM,
                    ENGINE_SR,
                    frames as u32,
                    0,
                    &mut ClipRenderState {
                        repitch_accum: &mut accum,
                        engines: &mut engines,
                        event_l: &mut event_l,
                        event_r: &mut event_r,
                        render_seq: &mut render_seq,
                        after_instrument: None,
                    },
                );
                out.extend_from_slice(&l);
            }
            out
        };

        let full = render((f64::NEG_INFINITY, f64::INFINITY));
        // 窓を [1 拍, 2 拍) に狭める (= clip を左右から trim した状態)。
        let gated = render((1.0, 2.0));
        let one = samples_per_beat as usize;
        assert!(
            gated[..one].iter().all(|s| *s == 0.0),
            "窓より前は無音でなければならない"
        );
        assert!(
            gated[2 * one..].iter().all(|s| *s == 0.0),
            "窓より後は無音でなければならない"
        );
        assert_eq!(
            &gated[one..2 * one],
            &full[one..2 * one],
            "窓の内側は gate 無しと 1 sample も違わない (= source 窓を動かしていない証拠)"
        );
    }

    /// 44.1 kHz の素材を 48 kHz の engine で、engine と同じく buffer ごとに拍を足して (`+=`) 進めながら鳴らしても、
    /// 音の途中に 1 sample も穴が空かない。拍から buffer 内の frame を切り捨てで出していた頃は、buffer 末尾まで
    /// 続く音の最後の 1 sample が 0 のまま残り、buffer 周期のクリック (48 kHz / 480 frame で 100 Hz のブザー) になっていた
    /// (実例: 振幅 1 の 808 を鳴らした曲)。
    #[test]
    fn buffer_の境界で音に穴が空かない() {
        const SOURCE_SR: u32 = 44_100;
        let frames_src = 75_853u64;
        let source = Arc::new(AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://dc"),
            sample_rate: SOURCE_SR,
            channels: 1,
            frames: frames_src,
            samples: vec![vec![0.5f32; frames_src as usize]],
        });
        let samples_per_beat = f64::from(ENGINE_SR) * 60.0 / f64::from(BPM);
        let (start, len) = (4.0, frames_src as f64 / f64::from(SOURCE_SR) * f64::from(BPM) / 60.0);
        for buffer in [256u32, 441, 480, 512, 1024] {
            let schedule = vec![RenderedEvent {
                track_idx: 0,
                cell_clip_id: 0,
                origin_beat: start,
                start_beat: start,
                end_beat: start + len,
                gate_start_beat: f64::NEG_INFINITY,
                gate_end_beat: f64::INFINITY,
                source_id: 1,
                source_start_frames: 0,
                source_end_frames: frames_src,
                gain_lin: 1.0,
                pan: 0.0,
                sr_ratio: sample_rate_ratio(SOURCE_SR, ENGINE_SR),
                pitch_factor: 1.0,
                pitch_semitones: 0.0,
                formant_semitones: 0.0,
                transposable: false,
                follows_chords: false,
                stream_key: 1,
                needs_engine: false,
                after_instrument: false,
                stretch_ratio: 1.0,
                nominal_bpm: BPM,
                fade_in_beats: 0.0,
                fade_out_beats: 0.0,
                fade_in_curve: FadeCurve::Linear,
                fade_out_curve: FadeCurve::Linear,
                fade_in_start_beats: 0.0,
                fade_out_end_beats: len,
                reversed: false,
                stretch_mode: StretchMode::Raw,
                onsets: Vec::new(),
                beat_markers: Vec::new(),
                chord_basis: Default::default(),
            }];
            let mut sources = HashMap::new();
            sources.insert(1u32, Arc::clone(&source));
            let renderer = AudioClipRenderer::new(schedule, sources);
            let (mut accum, mut engines) = (vec![TapeCursor::IDLE; 4], Vec::<StretchEngine>::new());
            let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
            let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
            let mut render_seq = 0u64;
            let mut out: Vec<f32> = Vec::new();
            let mut playhead = 0.0f64;
            let total = ((start + len + 0.5) * samples_per_beat) as usize;
            while out.len() < total {
                let mut l = vec![0.0f32; buffer as usize];
                let mut r = vec![0.0f32; buffer as usize];
                render_audio_events(
                    &renderer,
                    0,
                    0,
                    &mut l,
                    &mut r,
                    playhead,
                    BPM,
                    ENGINE_SR,
                    buffer,
                    0,
                    &mut ClipRenderState {
                        repitch_accum: &mut accum,
                        engines: &mut engines,
                        event_l: &mut event_l,
                        event_r: &mut event_r,
                        render_seq: &mut render_seq,
                        after_instrument: None,
                    },
                );
                out.extend_from_slice(&l);
                playhead += f64::from(buffer) / samples_per_beat;
            }
            // 音の頭と終わりの 1 sample (補間の端) を除いた本体は全部 0.5。
            let body = (start * samples_per_beat) as usize + 1..((start + len) * samples_per_beat) as usize - 1;
            let hole = out[body.clone()].iter().position(|s| (s - 0.5).abs() > 1e-4).map(|i| i + body.start);
            assert_eq!(hole, None, "buffer {buffer} frame: 音の途中に穴 (frame {hole:?})");
            assert!(out[..body.start - 1].iter().all(|s| *s == 0.0), "buffer {buffer}: 頭より前は無音");
        }
    }

    /// Goertzel: `freq` 成分の振幅。
    fn magnitude_at(x: &[f32], freq: f64) -> f64 {
        let w = std::f64::consts::TAU * freq / f64::from(ENGINE_SR);
        let coeff = 2.0 * w.cos();
        let (mut s1, mut s2) = (0.0f64, 0.0f64);
        for &v in x {
            let s0 = f64::from(v) + coeff * s1 - s2;
            s2 = s1;
            s1 = s0;
        }
        (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0).sqrt() / x.len() as f64
    }

    /// 素材の第 1 フォルマント (= 包絡の山) の位置。 `f0` = 200 / 400 の
    /// どちらの倍音格子にも乗る値なので、移調前後で同じ指標が使える。
    const VOWEL_F1_HZ: f64 = 800.0;

    /// 共振ピーク 2 本 (`VOWEL_F1_HZ` / 1600 Hz) を持つ合成母音。 倍音の**位置**が
    /// 音程、倍音の**振幅の山**が声質 (フォルマント) で、この 2 つが独立に動くかを
    /// render 経路で測るための素材。
    fn vowel_source(source_sr: u32, f0: f64) -> AudioSourceBuffer {
        let frames = u64::from(source_sr);
        let env = |f: f64| -> f64 {
            1.0 / (1.0 + ((f - VOWEL_F1_HZ) / 110.0).powi(2))
                + 0.45 / (1.0 + ((f - 1600.0) / 160.0).powi(2))
                + 0.02
        };
        let harmonics: Vec<(f64, f64)> = (1..=30)
            .map(|k| (f0 * f64::from(k), env(f0 * f64::from(k))))
            .filter(|(f, _)| *f < f64::from(source_sr) / 2.0 * 0.8)
            .collect();
        let norm: f64 = harmonics.iter().map(|(_, a)| a).sum::<f64>().max(1e-9);
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                let t = i as f64 / f64::from(source_sr);
                let v: f64 = harmonics
                    .iter()
                    .map(|(f, a)| a * (std::f64::consts::TAU * f * t).sin())
                    .sum();
                (v / norm * 0.8) as f32
            })
            .collect();
        AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://vowel"),
            sample_rate: source_sr,
            channels: 1,
            frames,
            samples: vec![samples],
        }
    }

    /// `f0` の倍音のうち最も強いものの周波数 = スペクトル包絡の山の位置。
    fn envelope_peak_hz(x: &[f32], f0: f64) -> f64 {
        let mut best = (0.0f64, 0.0f64);
        let mut k = 1u32;
        while (f0 * f64::from(k)) < 4000.0 {
            let f = f0 * f64::from(k);
            let m = magnitude_at(x, f);
            if m > best.1 {
                best = (f, m);
            }
            k += 1;
        }
        best.0
    }

    /// 最後に音が出ている出力 frame (= source を使い切った位置)。
    fn last_audible(out: &[f32]) -> usize {
        out.iter().rposition(|s| s.abs() > 1e-3).unwrap_or(0)
    }

    /// 出力の位置 `f` (0..1) で source の位置 `f` が鳴っている = 時間写像が正しい。
    /// 44.1 kHz 素材を 48 kHz engine で鳴らしても clip の端まで音が続く
    /// (= 「波形より音が短い」 の回帰検出)。 スペクトル経路に置き換えても
    /// **時間写像の外形は不変**であることを固定する。
    #[test]
    fn stretch_maps_output_time_to_source_time_at_any_sample_rate() {
        // 振幅 0→1 の直線エンベロープなので、 出力 f 地点の RMS は
        // `f * (1/sqrt(2))` になるはず (サイン波の RMS = 振幅/sqrt(2))。
        let full_scale = 1.0 / std::f64::consts::SQRT_2;
        for source_sr in [48_000u32, 44_100, 96_000] {
            let out = render_clip_full(
                ramped_sine_source(source_sr),
                StretchMode::Stretch,
                Vec::new(),
                0.0,
                0.0,
            );
            let total = out.len() as f64;
            for f in [0.25_f64, 0.5, 0.75, 0.95] {
                let idx = (total * f) as usize;
                let got = local_rms(&out, idx, 2_000) / full_scale;
                assert!(
                    (got - f).abs() < 0.06,
                    "source {source_sr} Hz: 出力 {f} 地点で source {f} 地点が鳴るべき、 got {got}"
                );
            }
            // 末尾がまるごと無音になっていないこと (= 「波形より音が短い」 の回帰検出)。
            let tail = local_rms(&out, (total * 0.99) as usize, 2_000) / full_scale;
            assert!(
                tail > 0.8,
                "source {source_sr} Hz: clip 末尾まで鳴るべき、 got {tail}"
            );
        }
    }

    /// テープ経路 (Raw) の時間写像は素の ramp で直接読める (= 値がそのまま
    /// source 位置)。 SR 比を落とすと source を速く消費して末尾が無音になる。
    #[test]
    fn raw_reads_source_at_native_rate_at_any_sample_rate() {
        for source_sr in [48_000u32, 44_100, 96_000] {
            let out = render_clip(source_sr, StretchMode::Raw, Vec::new());
            // Raw は伸縮しないので 1 秒素材は出力 2 秒のうち前半で鳴り終わる。
            let one_second = ENGINE_SR as usize;
            for f in [0.25_f64, 0.5, 0.75, 0.95] {
                let idx = (one_second as f64 * f) as usize;
                let got = out[idx];
                assert!(
                    (f64::from(got) - f).abs() < 0.01,
                    "source {source_sr} Hz: 出力 {f} 秒地点で source {f} 地点が鳴るべき、 got {got}"
                );
            }
        }
    }

    /// Stretch で移調しても **長さは変わらない** (= 時間伸縮と移調が直交)。
    #[test]
    fn pitch_shift_keeps_length_in_stretch_mode() {
        let plain = render_clip_pitched(48_000, StretchMode::Stretch, Vec::new(), 0.0);
        let up = render_clip_pitched(48_000, StretchMode::Stretch, Vec::new(), 12.0);
        let down = render_clip_pitched(48_000, StretchMode::Stretch, Vec::new(), -12.0);
        for (label, out) in [("+12", &up), ("-12", &down)] {
            let ratio = last_audible(out) as f64 / last_audible(&plain) as f64;
            assert!(
                (ratio - 1.0).abs() < 0.02,
                "{label} 半音でも clip 長は不変であるべき、 got {ratio}"
            );
        }
    }

    /// Stretch のピッチ指定が実際に基本周波数を動かす (= inspector 配線の確認)。
    #[test]
    fn pitch_shift_moves_the_pitch_in_stretch_mode() {
        let out = render_clip_full(
            sine_source(48_000, 440.0),
            StretchMode::Stretch,
            Vec::new(),
            12.0,
            0.0,
        );
        // 過渡を避けて中央付近を測る。
        let mid = &out[out.len() / 3..out.len() * 2 / 3];
        let m880 = magnitude_at(mid, 880.0);
        let m440 = magnitude_at(mid, 440.0);
        assert!(
            m880 > m440 * 4.0,
            "Stretch +12 半音で 880 Hz が主成分になるべき: 880={m880} 440={m440}"
        );
    }

    /// tape 系 (Raw / Repitch) と Slice は、 移調がそのまま再生速度になる
    /// (= +1 oct で source を 2 倍速で消費 → 鳴る長さが半分)。
    #[test]
    fn pitch_scales_playback_rate_in_tape_and_slice_modes() {
        for mode in [StretchMode::Raw, StretchMode::Repitch, StretchMode::Slice] {
            let plain = render_clip_pitched(48_000, mode, Vec::new(), 0.0);
            let up = render_clip_pitched(48_000, mode, Vec::new(), 12.0);
            let ratio = last_audible(&up) as f64 / last_audible(&plain) as f64;
            assert!(
                (ratio - 0.5).abs() < 0.02,
                "{mode:?}: +1 oct で 2 倍速 (= 鳴る長さ半分) になるべき、 got {ratio}"
            );
        }
    }

    /// r.md #130: グローバルトランスポーズは **どの mode でも長さと位置を変えずに** 音程だけを動かす
    /// (tape / slice のイベント移調 = 再生速度とは別の軸。テープ式に読む速度を変えると鳴る長さが変わる)。
    #[test]
    fn global_transpose_moves_the_pitch_without_changing_length_in_every_mode() {
        // tape / slice は移調 0 だとエンジンを通らない (にじみ無し) ので、終端の差はスペクトル処理の
        // にじみ (先読み幅) までを許す。テープ式に読む速度を変えていれば +1 oct で長さが半分 (24,000 sample) 変わる。
        let smear = StretchEngine::new(ENGINE_SR).expect("engine").lookahead_samples();
        for mode in [StretchMode::Raw, StretchMode::Repitch, StretchMode::Slice, StretchMode::Stretch] {
            let render = |t| render_clip_stereo(sine_source(48_000, 440.0), mode, Vec::new(), 0.0, 0.0, Some(t)).0;
            let (plain, up) = (render(0), render(12));
            let diff = (last_audible(&up) as i64 - last_audible(&plain) as i64).unsigned_abs();
            assert!(diff <= smear, "{mode:?}: 移調しても鳴る長さは不変、 終端の差 {diff} > にじみ {smear}");
            // 過渡を避けて鳴っている区間の中央を測る。移調前の音程は mode で違う (Repitch は 1 秒の素材を
            // 2 秒の event へテープ式に伸ばすので 1 oct 下) ので、移調前の主成分から 1 oct 上を見る。
            let end = last_audible(&plain);
            let (plain_mid, up_mid) = (&plain[end / 3..end * 2 / 3], &up[end / 3..end * 2 / 3]);
            let base = if magnitude_at(plain_mid, 440.0) > magnitude_at(plain_mid, 220.0) { 440.0 } else { 220.0 };
            let (m_up, m_base) = (magnitude_at(up_mid, base * 2.0), magnitude_at(up_mid, base));
            assert!(m_up > m_base * 4.0, "{mode:?}: +12 半音で {} Hz が主成分になるべき: {m_up} vs {m_base}", base * 2.0);
        }
    }

    /// r.md #130: 移調されうる event でも、移調 0 の間の tape / slice は **1 サンプルも変わらない** (エンジンを通さない)。
    #[test]
    fn transposable_tape_events_bypass_the_engine_while_transpose_is_zero() {
        for mode in [StretchMode::Raw, StretchMode::Repitch, StretchMode::Slice] {
            let plain = render_clip_stereo(ramp_source(48_000), mode, Vec::new(), 0.0, 0.0, None).0;
            let zero = render_clip_stereo(ramp_source(48_000), mode, Vec::new(), 0.0, 0.0, Some(0)).0;
            assert!(plain == zero, "{mode:?}: 移調 0 は完全バイパス");
        }
    }

    /// 2 秒の 440 Hz × 0.5 のサイン (`ids` の素材ごとに同じもの)。440 Hz は 1 秒で整数周期なので、拍 2 (= 1 秒) から
    /// 頭出しした別の素材も位相が揃う (つなぎ目で波形が途切れるなら経路のせい)。
    fn sine_sources(ids: &[u32]) -> HashMap<AudioSourceId, Arc<AudioSourceBuffer>> {
        let sine: Vec<f32> = (0..96_000).map(|i| (std::f64::consts::TAU * 440.0 * f64::from(i) / 48_000.0).sin() as f32 * 0.5).collect();
        ids.iter()
            .map(|&id| {
                let buf = AudioSourceBuffer {
                    origin: std::path::PathBuf::from(format!("test://sine-{id}")),
                    sample_rate: 48_000,
                    channels: 1,
                    frames: 96_000,
                    samples: vec![sine.clone()],
                };
                (id, Arc::new(buf))
            })
            .collect()
    }

    /// トラック 0 の `events` を 512 frame ずつ `buffers` 回描く (buffer `n` の移動量 = `shift_at(n)`)。エンジンは
    /// compile が出した必要数を用意する (live の配送と同じ)。
    fn render_track(
        events: Vec<RenderedEvent>,
        sources: HashMap<AudioSourceId, Arc<AudioSourceBuffer>>,
        shift_at: impl Fn(u64) -> i32,
        buffers: u64,
    ) -> Vec<f32> {
        let renderer = AudioClipRenderer::new(events, sources);
        let mut engines: Vec<StretchEngine> = (0..renderer.engines_per_track.first().copied().unwrap_or(0))
            .map(|_| StretchEngine::new(ENGINE_SR).expect("engine"))
            .collect();
        let spb = f64::from(ENGINE_SR) * 60.0 / f64::from(BPM);
        let (mut accum, mut seq) = (vec![TapeCursor::IDLE; 4], 0u64);
        let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut out: Vec<f32> = Vec::new();
        for buf in 0..buffers {
            let (mut l, mut r) = (vec![0.0f32; 512], vec![0.0f32; 512]);
            let state = &mut ClipRenderState {
                repitch_accum: &mut accum,
                engines: &mut engines,
                event_l: &mut event_l,
                event_r: &mut event_r,
                render_seq: &mut seq,
                after_instrument: None,
            };
            render_audio_events(&renderer, 0, 0, &mut l, &mut r, out.len() as f64 / spb, BPM, ENGINE_SR, 512, shift_at(buf), state);
            out.extend_from_slice(&l);
        }
        out
    }

    /// `out[lo..hi]` の隣り合うサンプルの差の最大 (440 Hz × 0.5 の定常は 2π·440/48k·0.5 ≈ 0.029)。
    fn max_step(out: &[f32], lo: usize, hi: usize) -> f32 {
        (lo..hi).map(|i| (out[i] - out[i - 1]).abs()).fold(0.0f32, f32::max)
    }

    fn following(mode: StretchMode, source_id: u32, start: f64, end: f64) -> RenderedEvent {
        RenderedEvent {
            source_id,
            stream_key: u64::from(source_id),
            source_end_frames: 96_000,
            transposable: true,
            follows_chords: true,
            fade_in_start_beats: start,
            fade_out_end_beats: end,
            ..test_event(mode, 0.0, start, end)
        }
    }

    /// r.md #157: コードに追従する tape / slice は移動量 0 の間もエンジンを通る — 移動量がコードの箱ごとに 0 ↔ +2 と
    /// 替わっても経路が替わらず、境界で波形が途切れない。0 の間だけ素通しにしていたときは、エンジンから素通しへ戻る
    /// 境界で隣のサンプルとの差が定常の約 18 倍 (0.52) 跳んでいた。
    #[test]
    fn chord_following_shifts_through_zero_keep_the_waveform_continuous() {
        for mode in [StretchMode::Raw, StretchMode::Repitch, StretchMode::Slice] {
            let out = render_track(vec![following(mode, 1, 0.0, LEN_BEATS)], sine_sources(&[1]), |buf| if (buf / 40) % 2 == 1 { 2 } else { 0 }, 170);
            let steady = max_step(&out, 5_000, 15_000);
            assert!(steady > 0.02, "{mode:?}: 鳴っている前提: {steady}");
            for boundary in [20_480usize, 40_960, 61_440, 81_920] {
                let at = max_step(&out, boundary - 4, boundary + 4);
                assert!(at < steady * 1.5, "{mode:?}: 境界 {boundary} で波形が途切れる: 段差 {at} (定常 {steady})");
            }
        }
    }

    /// 隣り合う別素材の 2 つの event (拍 0..2 / 2..4、つなぎ目 48,000 は buffer 93 の途中) は、後ろも頭から
    /// エンジンを通る。つなぎ目の buffer では両方がエンジンを要るので、容量計画は接する発音を同時に数える
    /// ([`ENGINE_HANDOFF_GUARD_BEATS`])。1 基を共有していたときは、後ろの頭の 128 sample が移調されない素の音で鳴り、
    /// 次の buffer で prime し直していた。移動量 0 ならつなぎ目で波形も途切れない (素材の位相が揃っている)。
    #[test]
    fn adjacent_chord_following_events_each_get_an_engine_from_their_head() {
        let raw = |i: usize| (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32 * 0.5;
        for mode in [StretchMode::Raw, StretchMode::Slice] {
            let mut schedule = vec![following(mode, 1, 0.0, 2.0), following(mode, 2, 2.0, 4.0)];
            assert_eq!(count_engines_per_track(&mut schedule), vec![2], "接する 2 つの発音は 2 基");
            let shifted = render_track(schedule, sine_sources(&[1, 2]), |_| 2, 170);
            assert!((48_000..48_128).any(|i| (shifted[i] - raw(i)).abs() > 1e-3), "{mode:?}: 後ろの頭が移調されずに鳴る");
            let flat = render_track(vec![following(mode, 1, 0.0, 2.0), following(mode, 2, 2.0, 4.0)], sine_sources(&[1, 2]), |_| 0, 170);
            let (steady, at) = (max_step(&flat, 30_000, 40_000), max_step(&flat, 47_000, 50_000));
            assert!(at < steady * 1.5, "{mode:?}: つなぎ目で波形が途切れる: 段差 {at} (定常 {steady})");
        }
        // 同じ take の続き (分割の片) は RT でストリームごと引き継ぐので 1 基のまま。
        let mut pieces = vec![following(StretchMode::Raw, 1, 0.0, 2.0), following(StretchMode::Raw, 1, 2.0, 4.0)];
        pieces[1].origin_beat = 0.0;
        assert_eq!(count_engines_per_track(&mut pieces), vec![1]);
    }

    /// Slice は「slice の trigger 位置だけが伸縮し、 slice 本体は native rate」。
    /// trigger の写像にも SR 比が要る (落とすと slice 境界が出力上でずれる)。
    #[test]
    fn slice_triggers_map_with_sample_rate_ratio() {
        let source_sr = 44_100u32;
        let onsets = vec![0u64, 22_050];
        let out = render_clip(source_sr, StretchMode::Slice, onsets);

        assert!(out[23_000] > 0.4, "slice 0 の末尾直前は鳴っている: {}", out[23_000]);
        assert!(
            out[30_000].abs() < 1e-6,
            "slice 0 終了後・slice 1 trigger 前は gap: {}",
            out[30_000]
        );
        assert!(
            out[47_900].abs() < 1e-6,
            "trigger 直前はまだ gap: {}",
            out[47_900]
        );
        let after = out[49_000];
        let expected = (22_050.0 + 1_000.0 * 44_100.0 / 48_000.0) / 44_099.0;
        assert!(
            (f64::from(after) - expected).abs() < 0.03,
            "slice 1 は素材中央から native rate で再生されるべき、 expected {expected}, got {after}"
        );
    }

    // ---- r.md #40: フォルマント ------------------------------------------

    fn test_event(mode: StretchMode, formant: f32, start: f64, end: f64) -> RenderedEvent {
        RenderedEvent {
            track_idx: 0,
            cell_clip_id: 0,
            origin_beat: start,
            start_beat: start,
            end_beat: end,
            gate_start_beat: f64::NEG_INFINITY,
            gate_end_beat: f64::INFINITY,
            source_id: 1,
            source_start_frames: 0,
            source_end_frames: 48_000,
            gain_lin: 1.0,
            pan: 0.0,
            sr_ratio: 1.0,
            pitch_factor: 1.0,
            pitch_semitones: 0.0,
            formant_semitones: formant,
            transposable: false,
            follows_chords: false,
            stream_key: 1,
            needs_engine: false,
            after_instrument: false,
            stretch_ratio: 1.0,
            nominal_bpm: BPM,
            fade_in_beats: 0.0,
            fade_out_beats: 0.0,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_start_beats: 0.0,
            fade_out_end_beats: end - start,
            reversed: false,
            stretch_mode: mode,
            onsets: Vec::new(),
            beat_markers: Vec::new(),
                chord_basis: Default::default(),
        }
    }

    /// tape / slice + `formant == 0` は **エンジンを使わない** (= DSP 完全
    /// バイパス、出力が 1 サンプルも変わらない契約)。 Stretch は常に使う。
    #[test]
    fn engine_is_required_only_where_formant_can_act() {
        let cases = [
            (StretchMode::Raw, 0.0f32, false),
            (StretchMode::Repitch, 0.0, false),
            (StretchMode::Slice, 0.0, false),
            (StretchMode::Stretch, 0.0, true),
            (StretchMode::Raw, 3.0, true),
            (StretchMode::Slice, -3.0, true),
            (StretchMode::Stretch, 3.0, true),
        ];
        for (mode, formant, want) in cases {
            let mut schedule = vec![test_event(mode, formant, 0.0, 4.0)];
            let per_track = count_engines_per_track(&mut schedule);
            assert_eq!(schedule[0].needs_engine, want, "{mode:?} formant={formant}");
            assert_eq!(per_track.first().copied().unwrap_or(0), u16::from(want));
        }
    }

    /// pool の必要数は **最大同時発音数**であって event 数ではない。
    /// これを誤ると track あたり数百 MB のエンジンを確保して破綻する。
    #[test]
    fn engine_count_is_max_concurrency_not_event_count() {
        let mut schedule = vec![
            test_event(StretchMode::Stretch, 0.0, 0.0, 4.0),
            // 重なる → 同時に 2 個要る
            test_event(StretchMode::Stretch, 0.0, 2.0, 6.0),
            // 上 2 つが終わってから → 追加は要らない
            test_event(StretchMode::Stretch, 0.0, 8.0, 12.0),
        ];
        let per_track = count_engines_per_track(&mut schedule);
        assert!(schedule.iter().all(|e| e.needs_engine));
        assert_eq!(per_track, vec![2], "同時発音数 = 2 個で足りる");
    }

    /// 必要数は上限で頭打ちになる (溢れた発音は RT の引き当て失敗で degrade)。
    #[test]
    fn engine_count_is_capped_per_track() {
        let mut schedule: Vec<RenderedEvent> = (0..MAX_STRETCH_ENGINES_PER_TRACK + 3)
            .map(|i| test_event(StretchMode::Stretch, 0.0, i as f64 * 0.01, 100.0))
            .collect();
        let per_track = count_engines_per_track(&mut schedule);
        assert_eq!(per_track, vec![MAX_STRETCH_ENGINES_PER_TRACK as u16]);
    }

    /// **アーキ不変条件 #1**: エンジンの引き当ては位置ではなく安定キー。
    /// 無関係な clip の追加で pool 内の並びが変わっても、発音中の clip は
    /// 同じエンジン実体に戻る (= 発音中に prime し直さない)。
    #[test]
    fn engine_is_reacquired_by_stable_key_not_position() {
        let mut engines: Vec<StretchEngine> = (0..3)
            .map(|_| StretchEngine::new(ENGINE_SR).expect("stretch engine"))
            .collect();
        let at = |key: u64, el: u64| StreamAt { key, el_start: el, du: 1.0, u: el as f64 };
        // 3 発音がそれぞれ別エンジンを掴む。
        for (i, key) in [10u64, 20, 30].iter().enumerate() {
            let e = acquire_engine(&mut engines, at(*key, 0), 1).expect("engine");
            // 走行中ストリームを作るため 1 サンプルだけ回す。
            let mut l = [0.0f32; 1];
            let mut r = [0.0f32; 1];
            e.render(*key, 0.0, 0.0, false, 0, 1.0, |el| el as f64, |_| (0.0, 0.0), &mut l, &mut r);
            assert_eq!(e.stream_key(), Some(*key), "{i} 番目");
        }
        // key 20 のエンジンの実体アドレスを控える。
        let addr20 = engines
            .iter()
            .position(|e| e.stream_key() == Some(20))
            .expect("key 20 のエンジン");
        // 次の buffer で順番を入れ替えて引き当てても、同じ実体に戻る。
        for key in [30u64, 20, 10] {
            let picked = engines
                .iter()
                .position(|e| e.stream_key() == Some(key))
                .expect("key に対応するエンジン");
            let e = acquire_engine(&mut engines, at(key, 1), 2).expect("engine");
            assert_eq!(e.stream_key(), Some(key));
            if key == 20 {
                assert_eq!(picked, addr20, "key 20 は同じエンジン実体に戻る");
            }
        }
    }

    /// pool が足りないときは degrade する (= 他の発音のエンジンを奪って
    /// 無限に prime し合わない)。 同じ buffer 内で二重取りしないことも固定。
    /// 例外は **続き** — 同じ buffer で前の発音が鳴り終えた位置からそのまま続く発音 (分割の後ろの片) は、
    /// 同じエンジンを引き継ぐ (取り合っていない)。 続きでない別の発音は取れない。
    #[test]
    fn engine_acquire_degrades_when_pool_is_exhausted() {
        let at = |key: u64, el: u64| StreamAt { key, el_start: el, du: 1.0, u: el as f64 };
        let mut engines: Vec<StretchEngine> =
            vec![StretchEngine::new(ENGINE_SR).expect("stretch engine")];
        let e = acquire_engine(&mut engines, at(1, 0), 7).expect("engine");
        let (mut l, mut r) = ([0.0f32; 8], [0.0f32; 8]);
        e.render(1, 0.0, 0.0, false, 0, 1.0, |el| el as f64, |_| (0.0, 0.0), &mut l, &mut r);
        assert!(
            acquire_engine(&mut engines, at(2, 0), 7).is_none(),
            "同じ buffer で 2 発音が同じエンジンを掴んではいけない"
        );
        assert!(
            acquire_engine(&mut engines, at(1, 4_000), 7).is_none(),
            "同じキーでも続きでなければ (= 同じ素材を重ねた別の発音) 取れない"
        );
        assert!(acquire_engine(&mut engines, at(1, 8), 7).is_some(), "鳴り終えた位置からの続きは引き継ぐ");
        // buffer が変われば使い回せる。
        assert!(acquire_engine(&mut engines, at(2, 0), 8).is_some());
    }

    /// フォルマントは **時間軸に効かない**: tape mode で値を入れても鳴る長さは
    /// 変わらない (= 波形描画 `audible_source_span` との一致条件)。 かつ出力は
    /// 実際に変化する (= 配線されている)。
    #[test]
    fn formant_shift_changes_timbre_without_changing_length() {
        let plain = render_clip_full(
            sine_source(48_000, 440.0),
            StretchMode::Raw,
            Vec::new(),
            0.0,
            0.0,
        );
        let shifted = render_clip_full(
            sine_source(48_000, 440.0),
            StretchMode::Raw,
            Vec::new(),
            0.0,
            12.0,
        );
        let ratio = last_audible(&shifted) as f64 / last_audible(&plain) as f64;
        // フォルマント段は STFT なので、素材の末尾が解析窓 (120 ms) のぶんだけ
        // 尾を引く。 「時間軸に効かない」 の検証としては、伸縮 (0.5x / 2x) と
        // 区別できる精度があれば十分なので窓 1 枚ぶんの余裕を持たせる。
        assert!(
            (ratio - 1.0).abs() < 0.05,
            "フォルマントは時間軸に効かない (長さ不変) はず、 got {ratio}"
        );
        // formant 0 の tape はエンジンを通らない per-sample 経路、formant≠0 は
        // STFT 経路なので、この 2 つの差は「STFT を通ったか」しか測れない
        // (= 恒真に近い)。 formant 値そのものが届いているかは、**同じ STFT 経路
        // どうし** (+12 vs -12) を比べて初めて分かる。
        let up = render_clip_full(
            sine_source(48_000, 440.0),
            StretchMode::Raw,
            Vec::new(),
            0.0,
            12.0,
        );
        let down = render_clip_full(
            sine_source(48_000, 440.0),
            StretchMode::Raw,
            Vec::new(),
            0.0,
            -12.0,
        );
        let mid_up = &up[up.len() / 3..up.len() * 2 / 3];
        let mid_down = &down[down.len() / 3..down.len() * 2 / 3];
        let diff: f64 = mid_up
            .iter()
            .zip(mid_down.iter())
            .map(|(a, b)| f64::from((a - b).abs()))
            .sum::<f64>()
            / mid_up.len() as f64;
        assert!(
            diff > 1e-3,
            "tape mode でも formant_semitones の値が engine に届くべき (配線確認)、 差 {diff}"
        );
        // 音程は動かない (倍音格子は 440 Hz のまま)。
        let m440 = magnitude_at(mid_up, 440.0);
        let m880 = magnitude_at(mid_up, 880.0);
        assert!(
            m440 > m880 * 4.0,
            "フォルマントを動かしても音程は不動: 440={m440} 880={m880}"
        );
    }

    /// **r.md #40 の主契約を render 経路で固定する**: Stretch でピッチを上げても
    /// スペクトル包絡 (= 声質) の山が動かない。
    ///
    /// エンジン層のテスト (`crate::stretch_engine`) は `compensate` を
    /// **テスト自身が渡す**ので、`render_audio_events` 側の配線
    /// (Stretch は `compensate_pitch = true`) が壊れても素通しになる。
    /// ここは依頼文そのものを render 経路で押さえる。
    #[test]
    fn stretch_pitch_preserves_the_formant_through_the_render_path() {
        let dry = render_clip_full(
            vowel_source(48_000, 200.0),
            StretchMode::Stretch,
            Vec::new(),
            0.0,
            0.0,
        );
        let up = render_clip_full(
            vowel_source(48_000, 200.0),
            StretchMode::Stretch,
            Vec::new(),
            12.0,
            0.0,
        );
        // 過渡を避けて中央付近で測る。
        let dry_mid = &dry[dry.len() / 3..dry.len() * 2 / 3];
        let up_mid = &up[up.len() / 3..up.len() * 2 / 3];

        // 音程は 1 オクターブ上がる (F0 200 → 400)。
        let m200 = magnitude_at(up_mid, 200.0);
        let m400 = magnitude_at(up_mid, 400.0);
        assert!(
            m400 > m200 * 4.0,
            "Stretch +12 半音で F0 は 400 Hz になるべき: 400={m400} 200={m200}"
        );

        // 声質 (包絡の山) は動かない。 配線が `compensate_pitch = false` に
        // 倒れると山も 1 オクターブ上がるので、この assert が落ちる。
        let dry_peak = envelope_peak_hz(dry_mid, 200.0);
        let up_peak = envelope_peak_hz(up_mid, 400.0);
        assert!(
            (dry_peak - VOWEL_F1_HZ).abs() <= 200.0,
            "素材の包絡の山は {VOWEL_F1_HZ} Hz 付近のはず: {dry_peak}"
        );
        assert!(
            (up_peak - dry_peak).abs() <= 400.0,
            "移調しても包絡の山は動かないべき: 移調前 {dry_peak} Hz → 移調後 {up_peak} Hz"
        );
    }

    /// ステレオ経路 (`sms_process` の 2ch API、`event_l`/`event_r` scratch、
    /// pan 段) が L/R を取り違えていないこと。 全テストが mono 素材 + L のみ
    /// 収集だと、shim の `StereoOut{{out_l, out_l}}` のような取り違えを
    /// 1 件も検出できない。
    #[test]
    fn stereo_channels_are_kept_separate_through_the_spectral_path() {
        // L = 440 Hz、R = 660 Hz の別内容ステレオ素材。
        let frames = 48_000u64;
        let l: Vec<f32> = (0..frames)
            .map(|i| (std::f64::consts::TAU * 440.0 * i as f64 / 48_000.0).sin() as f32 * 0.5)
            .collect();
        let r: Vec<f32> = (0..frames)
            .map(|i| (std::f64::consts::TAU * 660.0 * i as f64 / 48_000.0).sin() as f32 * 0.5)
            .collect();
        let buffer = AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://stereo"),
            sample_rate: 48_000,
            channels: 2,
            frames,
            samples: vec![l, r],
        };
        let (out_l, out_r) =
            render_clip_stereo(buffer, StretchMode::Stretch, Vec::new(), 0.0, 0.0, None);

        let mid_l = &out_l[out_l.len() / 3..out_l.len() * 2 / 3];
        let mid_r = &out_r[out_r.len() / 3..out_r.len() * 2 / 3];
        let l440 = magnitude_at(mid_l, 440.0);
        let l660 = magnitude_at(mid_l, 660.0);
        let r440 = magnitude_at(mid_r, 440.0);
        let r660 = magnitude_at(mid_r, 660.0);
        assert!(
            l440 > l660 * 4.0,
            "L は 440 Hz のまま: 440={l440} 660={l660}"
        );
        assert!(
            r660 > r440 * 4.0,
            "R は 660 Hz のまま: 660={r660} 440={r440}"
        );
    }

    /// r.md #40 の RT 不変条件の機械検査: スペクトル経路 (prime を含む) が
    /// audio thread で **確保も解放もしない**。`make test-rt` で走る
    /// (`cargo test -p daw_audio --features rt-assert`)。
    ///
    /// **Rust 側と C++ 側を別々に検査する**:
    /// - Rust: `assert_no_alloc` の `#[global_allocator]` フック。
    /// - C++: `sms_alloc_count()` (= `alloc-count` feature が global
    ///   `operator new` を置換して数える)。 Rust の allocator フックは
    ///   **C++ の確保を一切見られない** (CRT へ直行するので不可視) ため、
    ///   これが無いと vendored エンジン側の realloc 回帰を緑のまま素通しする。
    ///
    /// 落ちたら: Rust 側なら wrapper に確保が入った、C++ 側なら
    /// `sms_create` の noise warm-up がカバーしない `resize` が増えた
    /// (vendor 更新 / preset・block・interval 変更) ということ。
    #[cfg(feature = "rt-assert")]
    #[test]
    fn spectral_render_does_not_allocate_on_the_audio_thread() {
        assert_render_does_not_allocate(StretchMode::Stretch, 5.0, -3.0, (false, false), |_| 0, 4);
    }

    /// r.md #130: グローバルトランスポーズで **tape / slice の event もスペクトルエンジンを通る** 経路と、
    /// 再生中の移調の変化 (0 → +3 = 発音の途中で prime / +3 → -2 = ストリームの途中で音程を変える / -2 → 0 =
    /// バイパスへ戻る / 0 → +5 = もう一度 prime) が、どの mode でも audio thread で確保しない。r.md #157 のコードに
    /// 追従する event (移動量 0 の間もエンジンを通り続ける) も同じ移動量の列で確かめる。
    #[cfg(feature = "rt-assert")]
    #[test]
    fn transposed_render_does_not_allocate_on_the_audio_thread() {
        const STEPS: [i32; 8] = [0, 3, 3, -2, 0, 0, 5, 5];
        for mode in [StretchMode::Raw, StretchMode::Repitch, StretchMode::Slice, StretchMode::Stretch] {
            for follows_chords in [false, true] {
                assert_render_does_not_allocate(mode, 0.0, 0.0, (true, follows_chords), |buf| STEPS[buf as usize % STEPS.len()], 16);
            }
        }
    }

    /// 1 本の event を `buffers` 回 (512 frame ずつ) `assert_no_alloc` の中で描き、Rust / C++ の確保が 0 回か検査する
    /// (上の 2 本の本体)。`(transposable, follows_chords)` / `transpose_at(buf)` は r.md #130 の移調と r.md #157 の追従
    /// (buffer ごとの移動量)。
    #[cfg(feature = "rt-assert")]
    fn assert_render_does_not_allocate(
        mode: StretchMode,
        pitch: f32,
        formant: f32,
        (transposable, follows_chords): (bool, bool),
        transpose_at: impl Fn(u64) -> i32,
        buffers: u64,
    ) {
        let buffer = ramped_sine_source(48_000);
        let source_frames = buffer.frames;
        let schedule = vec![RenderedEvent {
            track_idx: 0,
            cell_clip_id: 0,
            origin_beat: 0.0,
            start_beat: 0.0,
            end_beat: LEN_BEATS,
            gate_start_beat: f64::NEG_INFINITY,
            gate_end_beat: f64::INFINITY,
            source_id: 1,
            source_start_frames: 0,
            source_end_frames: source_frames,
            gain_lin: 1.0,
            pan: 0.0,
            sr_ratio: 1.0,
            pitch_factor: 1.0,
            pitch_semitones: pitch,
            formant_semitones: formant,
            transposable,
            follows_chords,
            stream_key: 1,
            needs_engine: false,
            after_instrument: false,
            stretch_ratio: stretch_ratio_for(source_frames, 48_000, LEN_BEATS, BPM),
            nominal_bpm: BPM,
            fade_in_beats: 0.0,
            fade_out_beats: 0.0,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_start_beats: 0.0,
            fade_out_end_beats: LEN_BEATS,
            reversed: false,
            stretch_mode: mode,
            onsets: Vec::new(),
            beat_markers: Vec::new(),
            chord_basis: Default::default(),
        }];
        let mut sources = HashMap::new();
        sources.insert(1u32, Arc::new(buffer));
        let renderer = AudioClipRenderer::new(schedule, sources);
        assert_eq!(renderer.engines_per_track.first().copied(), Some(1), "{mode:?}: 前提: エンジンを 1 基使う event");

        // エンジンと scratch は off-RT で用意する (= live では publish 側が作って
        // ring で配送、export では walk の頭で積む)。
        let mut engines = vec![StretchEngine::new(48_000).expect("engine")];
        let mut accum = vec![TapeCursor::IDLE; 4];
        let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut l = vec![0.0f32; 512];
        let mut r = vec![0.0f32; 512];
        let samples_per_beat = f64::from(ENGINE_SR) * 60.0 / f64::from(BPM);

        let mut render_seq = 0u64;

        // C++ 側の確保カウンタ。 計装されていない (= feature の配線ミス) なら
        // この検査は無意味なので、まずそれ自体を弾く。
        // SAFETY: 引数なしのカウンタ読み出し。
        let cxx_before = unsafe { signalsmith_sys::sms_alloc_count() };
        assert_ne!(
            cxx_before,
            u64::MAX,
            "signalsmith-sys/alloc-count が有効になっていない              (rt-assert から有効化されるはず) — C++ 側の確保を検査できない"
        );

        // 1 回目は prime (= `sms_output_seek`) を含む発音開始、2 回目以降は定常。
        // どちらも RT で走るのでまとめて検査する。
        assert_no_alloc::assert_no_alloc(|| {
            for buf in 0..buffers {
                render_audio_events(
                    &renderer,
                    0,
                    0,
                    &mut l,
                    &mut r,
                    (buf * 512) as f64 / samples_per_beat,
                    BPM,
                    ENGINE_SR,
                    512,
                    transpose_at(buf),
                    &mut ClipRenderState {
                        repitch_accum: &mut accum,
                        engines: &mut engines,
                        event_l: &mut event_l,
                        event_r: &mut event_r,
                        render_seq: &mut render_seq,
                        after_instrument: None,
                    },
                );
            }
        });

        // SAFETY: 同上。
        let cxx_after = unsafe { signalsmith_sys::sms_alloc_count() };
        assert_eq!(
            cxx_after, cxx_before,
            "{mode:?}: vendored C++ エンジンが RT で {} 回ヒープ確保した              (warm-up がカバーしない resize が増えている)",
            cxx_after - cxx_before
        );
        // 検査した区間で実際にエンジンを通っている (素通しだけを測って緑にならない)。
        assert_eq!(engines[0].stream_key(), Some(1), "{mode:?}: エンジンで描いた buffer がある");
    }

    // ---- tape 位置積分 (E5 / r.md #8) --------------------------------------

    #[test]
    fn repitch_integrates_position_continuously_across_tempo_change() {
        let mut state = TapeCursor::IDLE;
        for el in 0..4u64 {
            let p = repitch_source_pos(&mut state, el, 1.0);
            assert!((p - el as f64).abs() < 1e-9, "ratio 1.0 で 位置 == event_local");
        }
        // event_local 4 で ratio が 2.0 に変化 (tempo automation)。 連続なので 3.0 + 2.0 = 5.0。
        // 旧実装の `event_local × ratio` なら 4×2 = 8.0 に跳ぶ (= click)。
        let p4 = repitch_source_pos(&mut state, 4, 2.0);
        assert!((p4 - 5.0).abs() < 1e-9, "連続積分 3.0+2.0=5.0 で跳ばない、 got {p4}");
        let p5 = repitch_source_pos(&mut state, 5, 2.0);
        assert!((p5 - 7.0).abs() < 1e-9, "5.0+2.0=7.0");

        // seek (event_local 不連続) → 現 ratio で再 anchor (event_local × ratio)。
        let p_seek = repitch_source_pos(&mut state, 100, 2.0);
        assert!((p_seek - 200.0).abs() < 1e-9, "seek は現 ratio で再 anchor 100×2=200");
    }

    #[test]
    fn repitch_constant_ratio_matches_legacy_formula() {
        let mut state = TapeCursor::IDLE;
        for el in 0..10u64 {
            let p = repitch_source_pos(&mut state, el, 1.5);
            assert!(
                (p - el as f64 * 1.5).abs() < 1e-9,
                "constant ratio は el×1.5、 got {p} at el={el}"
            );
        }
    }
}

/// r.md #41: **波形描画の写像 (`common::audio_render::event_wave_spans`) と、
/// 実レンダリング出力が一致する**ことを直接 assert する束縛テスト。
///
/// 従来この 2 つはコメント (`render_audio_events` の写像節) でしか結び付いて
/// おらず、 片方だけ変えても CI が落ちなかった。 ここで
/// 「span が張られている拍区間は span の source 写像どおりに鳴る」
/// 「span が無い拍区間は完全に無音」 を検証し、 描画と再生の乖離を構造的に
/// 検出できるようにする。
///
/// 素材は経路で使い分ける (r.md #40 でスペクトル化されたため):
/// - tape / slice (`Raw` / `Repitch` / `Slice`): **ramp** (値 = 位置)。 sample 直読
///   なので出力値がそのまま source 位置。
/// - `Stretch` (spectral): **振幅 ramp のサイン波**。 位相ボコーダは位相を
///   ランダム化するので瞬時値は指標にならないが、 振幅エンベロープは解析位置に
///   追従するので局所 RMS で source 位置を測れる (`render_tests` と同じ手法)。
#[cfg(test)]
mod wave_span_binding_tests {
    use super::*;
    use common::audio_render::{TempoMap, WaveSpan, event_wave_spans};
    use common::model::AudioEvent;

    const ENGINE_SR: u32 = 48_000;
    const BPM: f32 = 120.0;
    /// 1 秒 (= 120 BPM で 2 拍) ぶんの素材。
    const SOURCE_FRAMES: u64 = 48_000;

    /// 値 = 位置 の ramp 素材 (tape / slice 経路用)。
    fn ramp(source_sr: u32) -> AudioSourceBuffer {
        let frames = u64::from(source_sr);
        let samples: Vec<f32> = (0..frames)
            .map(|i| i as f32 / (frames - 1) as f32)
            .collect();
        AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://wave-span-ramp"),
            sample_rate: source_sr,
            channels: 1,
            frames,
            samples: vec![samples],
        }
    }

    /// 振幅エンベロープ = 位置 のサイン波素材 (spectral 経路用)。
    fn ramped_sine(source_sr: u32) -> AudioSourceBuffer {
        let frames = u64::from(source_sr);
        let samples: Vec<f32> = (0..frames)
            .map(|i| {
                let env = i as f32 / (frames - 1) as f32;
                let phase = std::f64::consts::TAU * 440.0 * i as f64 / f64::from(source_sr);
                (phase.sin() as f32) * env
            })
            .collect();
        AudioSourceBuffer {
            origin: std::path::PathBuf::from("test://wave-span-ramped-sine"),
            sample_rate: source_sr,
            channels: 1,
            frames,
            samples: vec![samples],
        }
    }

    fn local_rms(x: &[f32], center: usize, half_width: usize) -> f64 {
        let lo = center.saturating_sub(half_width);
        let hi = (center + half_width).min(x.len());
        if hi <= lo {
            return 0.0;
        }
        let sum: f64 = x[lo..hi].iter().map(|v| f64::from(*v) * f64::from(*v)).sum();
        (sum / (hi - lo) as f64).sqrt()
    }

    fn slice_event(len_beats: f64, semis: f32, onsets: Vec<u64>) -> AudioEvent {
        AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: len_beats,
            stretch_mode: StretchMode::Slice,
            pitch_semitones: semis,
            onsets,
            ..AudioEvent::default()
        }
    }

    /// render 結果 + buffer 境界ごとの (playhead 拍, 出力 sample index)。
    /// tempo 曲線下では拍 → sample が非線形なので、 この対応表で引く。
    struct Rendered {
        out: Vec<f32>,
        marks: Vec<(f64, usize)>,
    }

    impl Rendered {
        fn index_at_beat(&self, beat: f64) -> usize {
            let i = self
                .marks
                .partition_point(|&(b, _)| b <= beat)
                .saturating_sub(1);
            let (b0, s0) = self.marks[i];
            let Some(&(b1, s1)) = self.marks.get(i + 1) else {
                return s0;
            };
            if b1 <= b0 {
                return s0;
            }
            let f = ((beat - b0) / (b1 - b0)).clamp(0.0, 1.0);
            s0 + ((s1 - s0) as f64 * f) as usize
        }
    }

    /// model の `AudioEvent` を `compile_audio_schedule` と **同じ写像** で
    /// `RenderedEvent` に落とし、 clip 全長を 512 frame ずつ render する。
    ///
    /// `tempo_song` を渡すと engine (`daw_audio::engine`) と同じく **buffer ごとに**
    /// `evaluate_song_tempo(song, playhead_beats)` で current_bpm を評価し、
    /// `playhead_beats += frames * bpm / (60*SR)` で進める。 `None` なら定数 `BPM`。
    fn render_model_event(
        event: &AudioEvent,
        buffer: AudioSourceBuffer,
        tempo_song: Option<&common::model::Song>,
    ) -> Rendered {
        let source_sr = buffer.sample_rate;
        let mut onsets = event.onsets.clone();
        onsets.sort_unstable();
        onsets.dedup();
        let mut beat_markers = event.beat_markers.clone();
        beat_markers.sort_by(|a, b| a.locked_beat.total_cmp(&b.locked_beat));
        beat_markers.dedup_by(|a, b| (a.locked_beat - b.locked_beat).abs() < 1e-9);
        let schedule = vec![RenderedEvent {
            track_idx: 0,
            cell_clip_id: 0,
            origin_beat: -event.take_head_beats,
            start_beat: 0.0,
            end_beat: event.event_length_beats,
            gate_start_beat: f64::NEG_INFINITY,
            gate_end_beat: f64::INFINITY,
            source_id: 1,
            source_start_frames: event.source_start_frames,
            source_end_frames: event.source_end_frames,
            gain_lin: 1.0,
            pan: 0.0,
            sr_ratio: sample_rate_ratio(source_sr, ENGINE_SR),
            pitch_factor: pitch_factor(event.pitch_semitones),
            pitch_semitones: event.pitch_semitones,
            formant_semitones: event.formant_semitones,
            transposable: false,
            follows_chords: false,
            stream_key: 1,
            needs_engine: false,
            after_instrument: false,
            stretch_ratio: stretch_ratio_for(
                event.source_window_frames(),
                source_sr,
                event.take_length_beats(),
                BPM,
            ),
            nominal_bpm: BPM,
            fade_in_beats: 0.0,
            fade_out_beats: 0.0,
            fade_in_curve: FadeCurve::Linear,
            fade_out_curve: FadeCurve::Linear,
            fade_in_start_beats: 0.0,
            fade_out_end_beats: event.take_length_beats(),
            reversed: event.reversed,
            stretch_mode: event.stretch_mode,
            onsets,
            beat_markers,
                chord_basis: Default::default(),
        }];
        let mut sources = HashMap::new();
        sources.insert(1u32, Arc::new(buffer));
        let renderer = AudioClipRenderer::new(schedule, sources);
        let n_engines = renderer.engines_per_track.first().copied().unwrap_or(0);
        let mut engines: Vec<StretchEngine> = (0..n_engines)
            .map(|_| StretchEngine::new(ENGINE_SR).expect("stretch engine"))
            .collect();

        let mut accum = vec![TapeCursor::IDLE; 4];
        let mut event_l = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut event_r = vec![0.0f32; common::process_data::MAX_FRAMES];
        let mut render_seq = 0u64;
        let mut r = Rendered { out: Vec::new(), marks: Vec::new() };
        let mut playhead_beats = 0.0_f64;
        let tempo_curve = tempo_song.map(common::automation::SongTempoCurve::of);
        while playhead_beats < event.event_length_beats {
            let current_bpm = match &tempo_curve {
                Some(curve) => curve.at(playhead_beats),
                None => BPM,
            };
            let frames = 512usize;
            let mut l = vec![0.0f32; frames];
            let mut rr = vec![0.0f32; frames];
            r.marks.push((playhead_beats, r.out.len()));
            render_audio_events(
                &renderer,
                0,
                0,
                &mut l,
                &mut rr,
                playhead_beats,
                current_bpm,
                ENGINE_SR,
                frames as u32,
                0,
                &mut ClipRenderState {
                    repitch_accum: &mut accum,
                    engines: &mut engines,
                    event_l: &mut event_l,
                    event_r: &mut event_r,
                    render_seq: &mut render_seq,
                    after_instrument: None,
                },
            );
            r.out.extend_from_slice(&l);
            playhead_beats += frames as f64 * f64::from(current_bpm) / (60.0 * f64::from(ENGINE_SR));
        }
        r.marks.push((playhead_beats, r.out.len()));
        r
    }

    /// span の x 方向 fraction `f` が指す source frame (widget の写像と同じ:
    /// `reversed` なら左端が `source_end`)。
    fn span_source_at(s: &WaveSpan, f: f64) -> f64 {
        let len = (s.source_end - s.source_start) as f64;
        if s.reversed {
            s.source_end as f64 - len * f
        } else {
            s.source_start as f64 + len * f
        }
    }

    fn spans_of(
        event: &AudioEvent,
        source_sr: u32,
        tempo_song: Option<&common::model::Song>,
    ) -> Vec<WaveSpan> {
        let tempo = match tempo_song {
            Some(s) => TempoMap::from_song(s),
            None => TempoMap::constant(BPM),
        };
        let mut spans = Vec::new();
        event_wave_spans(event, source_sr, &tempo, 0.0, &mut spans);
        spans
    }

    /// span の無い拍区間 (= gap / 鳴り終わり) が engine でも無音であること。
    ///
    /// `inset` / `eps` は経路で変える: sample 直読の tape / slice は境界丸めぶんの
    /// 64 sample を除けば **厳密に 0**。 spectral は解析窓 (~2880 sample) ぶんの
    /// にじみが境界に出るので、 窓幅の inset と微小振幅の許容が要る。
    fn assert_gaps_are_silent(
        r: &Rendered,
        spans: &[WaveSpan],
        len_beats: f64,
        inset: usize,
        eps: f32,
        label: &str,
    ) {
        let mut silent: Vec<(f64, f64)> = Vec::new();
        if spans[0].start_beat > 0.0 {
            silent.push((0.0, spans[0].start_beat));
        }
        for w in spans.windows(2) {
            if w[1].start_beat > w[0].end_beat {
                silent.push((w[0].end_beat, w[1].start_beat));
            }
        }
        let last_end = spans[spans.len() - 1].end_beat;
        if last_end < len_beats {
            silent.push((last_end, len_beats));
        }
        for (b0, b1) in silent {
            let lo = r.index_at_beat(b0) + inset;
            let hi = r.index_at_beat(b1).min(r.out.len()).saturating_sub(inset);
            if hi <= lo {
                continue;
            }
            for (k, v) in r.out[lo..hi].iter().enumerate() {
                assert!(
                    v.abs() < eps,
                    "{label}: {b0}..{b1} 拍は無音のはず、 out[{}] = {v}",
                    lo + k
                );
            }
        }
    }

    /// span が無い拍区間の **エネルギー**が、鳴っている区間に対して十分小さいこと
    /// (spectral 経路用)。 立ち上がり前後 `lookahead` サンプルは解析窓のにじみが
    /// 乗るので除外する。
    fn assert_gaps_are_quiet(
        r: &Rendered,
        spans: &[WaveSpan],
        len_beats: f64,
        lookahead: usize,
        label: &str,
    ) {
        let rms = |lo: usize, hi: usize| -> f64 {
            if hi <= lo {
                return 0.0;
            }
            let s: f64 = r.out[lo..hi].iter().map(|v| f64::from(*v) * f64::from(*v)).sum();
            (s / (hi - lo) as f64).sqrt()
        };
        // 基準 = 最初の span の中央付近 (確実に鳴っている区間)。
        let s0 = &spans[0];
        let mid = r.index_at_beat((s0.start_beat + s0.end_beat) * 0.5);
        let signal = rms(mid.saturating_sub(2_000), (mid + 2_000).min(r.out.len()));
        assert!(signal > 1e-3, "{label}: 基準区間が鳴っていない: {signal}");

        let mut gaps: Vec<(f64, f64)> = Vec::new();
        if spans[0].start_beat > 0.0 {
            gaps.push((0.0, spans[0].start_beat));
        }
        for w in spans.windows(2) {
            if w[1].start_beat > w[0].end_beat {
                gaps.push((w[0].end_beat, w[1].start_beat));
            }
        }
        let last_end = spans[spans.len() - 1].end_beat;
        if last_end < len_beats {
            gaps.push((last_end, len_beats));
        }
        for (b0, b1) in gaps {
            let lo = r.index_at_beat(b0) + lookahead;
            let hi = r.index_at_beat(b1).min(r.out.len()).saturating_sub(lookahead);
            if hi <= lo {
                continue;
            }
            let q = rms(lo, hi);
            assert!(
                q < signal * 0.01,
                "{label}: {b0}..{b1} 拍は無音のはず (RMS {q:.2e} vs 鳴っている区間 {signal:.2e})"
            );
        }
    }

    /// **tape / slice 経路**: 出力値そのものが source 位置 (ramp 素材)。
    fn assert_tape_render_matches_spans(
        event: &AudioEvent,
        source_sr: u32,
        tempo_song: Option<&common::model::Song>,
        label: &str,
    ) {
        let r = render_model_event(event, ramp(source_sr), tempo_song);
        let spans = spans_of(event, source_sr, tempo_song);
        assert!(!spans.is_empty(), "{label}: span が 1 本も無い");
        let src_max = (u64::from(source_sr) - 1) as f64;
        for (i, s) in spans.iter().enumerate() {
            let dur = s.end_beat - s.start_beat;
            for f in [0.25_f64, 0.5, 0.75] {
                let idx = r.index_at_beat(s.start_beat + dur * f);
                if idx >= r.out.len() {
                    continue;
                }
                let expect = (span_source_at(s, f) / src_max) as f32;
                let got = r.out[idx];
                assert!(
                    (got - expect).abs() < 0.02,
                    "{label}: span {i} ({s:?}) の {f} 地点は source {expect} が鳴るべき、 got {got}"
                );
            }
        }
        // sample 直読なので gap は厳密に 0。
        assert_gaps_are_silent(&r, &spans, event.event_length_beats, 64, 1e-6, label);
    }

    /// **spectral (Stretch) 経路**: 局所 RMS が source 位置のエンベロープに一致する。
    /// 許容は `render_tests` の同種テストと同じ「正規化 source 位置で ±0.07」。
    fn assert_spectral_render_matches_spans(
        event: &AudioEvent,
        source_sr: u32,
        tempo_song: Option<&common::model::Song>,
        label: &str,
    ) {
        let r = render_model_event(event, ramped_sine(source_sr), tempo_song);
        let spans = spans_of(event, source_sr, tempo_song);
        assert!(!spans.is_empty(), "{label}: span が 1 本も無い");
        let full_scale = 1.0 / std::f64::consts::SQRT_2;
        let src_max = (u64::from(source_sr) - 1) as f64;
        for (i, s) in spans.iter().enumerate() {
            let dur = s.end_beat - s.start_beat;
            for f in [0.35_f64, 0.6, 0.85] {
                let idx = r.index_at_beat(s.start_beat + dur * f);
                // RMS 窓 (±2000 sample) が span からはみ出す端は測らない。
                if idx < 2_000 || idx + 2_000 >= r.out.len() {
                    continue;
                }
                let expect = span_source_at(s, f) / src_max;
                let got = local_rms(&r.out, idx, 2_000) / full_scale;
                assert!(
                    (got - expect).abs() < 0.07,
                    "{label}: span {i} ({s:?}) の {f} 地点は source {expect:.3} が鳴るべき、 got {got:.3}"
                );
            }
        }
        // spectral は出力位置より `lookahead_samples()` ぶん先の入力を先読みするので、
        // 素材の立ち上がりがその幅だけ手前からスペクトルに現れる (実測: 先読み
        // 7200 sample @48k に対し ~7200 sample 手前から -90 dB 級のにじみ)。
        // 「1 サンプルも 0」 では表せないので、 **エネルギー比**で見る:
        // span 外の RMS は鳴っている区間の 1% (-40 dB) 未満。
        let lookahead = StretchEngine::new(ENGINE_SR)
            .expect("stretch engine")
            .lookahead_samples() as usize;
        assert_gaps_are_quiet(&r, &spans, event.event_length_beats, lookahead, label);
    }

    // ---- Slice (r.md #41 の本題) ----------------------------------------

    /// 伸ばした Slice clip: trigger は広がるが slice 本体は native rate → gap が空く。
    #[test]
    fn slice_spans_match_render_with_gaps() {
        let ev = slice_event(4.0, 0.0, vec![0, 12_000, 24_000, 36_000]);
        let spans = spans_of(&ev, 48_000, None);
        assert_eq!(spans.len(), 4);
        assert!(
            spans[0].end_beat < spans[1].start_beat - 1e-9,
            "伸ばした Slice は gap が空く: {spans:?}"
        );
        assert_tape_render_matches_spans(&ev, 48_000, None, "slice gap");
    }

    /// 詰めた Slice clip: 次 trigger が先に来て前 slice が cut される (gap 無し)。
    #[test]
    fn slice_spans_match_render_with_cuts() {
        let ev = slice_event(1.0, 0.0, vec![0, 12_000, 24_000, 36_000]);
        assert_tape_render_matches_spans(&ev, 48_000, None, "slice cut");
    }

    /// 移調した Slice clip: trigger は動かず slice 本体だけ速くなる → gap。
    #[test]
    fn slice_spans_match_render_when_pitched() {
        let ev = slice_event(2.0, 12.0, vec![0, 12_000, 24_000, 36_000]);
        assert_tape_render_matches_spans(&ev, 48_000, None, "slice pitch");
    }

    /// 伸縮なしの Slice clip は隙間ゼロ (= 従来の連続波形と同じ絵)。
    #[test]
    fn slice_spans_match_render_when_not_stretched() {
        let ev = slice_event(2.0, 0.0, vec![0, 12_000, 24_000, 36_000]);
        let spans = spans_of(&ev, 48_000, None);
        for w in spans.windows(2) {
            assert!(
                (w[1].start_beat - w[0].end_beat).abs() < 1e-9,
                "伸縮なしなら隙間ゼロ: {spans:?}"
            );
        }
        assert_tape_render_matches_spans(&ev, 48_000, None, "slice lockstep");
    }

    /// source SR ≠ engine SR でも span と実出力が一致する (SR 補正漏れの回帰検出)。
    #[test]
    fn slice_spans_match_render_at_other_sample_rate() {
        for source_sr in [44_100u32, 96_000] {
            let ev = AudioEvent {
                source_end_frames: u64::from(source_sr),
                ..slice_event(4.0, 0.0, vec![0, u64::from(source_sr) / 4, u64::from(source_sr) / 2])
            };
            assert_tape_render_matches_spans(&ev, source_sr, None, &format!("slice {source_sr}Hz"));
        }
    }

    // ---- tape (Raw / Repitch) --------------------------------------------

    /// tape 系 (Raw) をピッチアップすると途中で鳴り終わる。 span も同じ拍で終わる。
    #[test]
    fn raw_pitched_span_matches_render() {
        let ev = AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: 4.0,
            stretch_mode: StretchMode::Raw,
            pitch_semitones: 12.0,
            ..AudioEvent::default()
        };
        assert_tape_render_matches_spans(&ev, 48_000, None, "raw pitched");
    }

    /// Repitch (tape) の uniform 写像が実出力 (累積器 path) と一致する。
    #[test]
    fn repitch_span_matches_render() {
        for semis in [0.0_f32, 12.0, -12.0] {
            let ev = AudioEvent {
                source_start_frames: 0,
                source_end_frames: SOURCE_FRAMES,
                event_length_beats: 4.0,
                stretch_mode: StretchMode::Repitch,
                pitch_semitones: semis,
                ..AudioEvent::default()
            };
            assert_tape_render_matches_spans(&ev, 48_000, None, &format!("repitch {semis}"));
        }
    }

    /// 逆再生は窓全体を反転して読む。 span の `reversed` 写像が実出力と一致する。
    #[test]
    fn reversed_span_matches_render() {
        let ev = AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: 2.0,
            stretch_mode: StretchMode::Raw,
            reversed: true,
            ..AudioEvent::default()
        };
        assert_tape_render_matches_spans(&ev, 48_000, None, "raw reversed");

        let ev = AudioEvent { reversed: true, ..slice_event(4.0, 0.0, vec![0, 12_000, 24_000, 36_000]) };
        assert_tape_render_matches_spans(&ev, 48_000, None, "slice reversed");
    }

    // ---- Stretch (r.md #40 でスペクトル方式に置換) ------------------------

    /// **既定 mode** (`AudioEvent::default()` = `Stretch`) の uniform 写像が
    /// spectral 経路の `u_of` (= `beat × src_frames_per_beat`) と一致する。
    #[test]
    fn stretch_uniform_span_matches_render() {
        for len_beats in [2.0_f64, 4.0] {
            let ev = AudioEvent {
                source_start_frames: 0,
                source_end_frames: SOURCE_FRAMES,
                event_length_beats: len_beats,
                stretch_mode: StretchMode::Stretch,
                ..AudioEvent::default()
            };
            assert_spectral_render_matches_spans(
                &ev,
                48_000,
                None,
                &format!("stretch uniform {len_beats}拍"),
            );
        }
    }

    /// source SR ≠ engine SR でも spectral の時間写像と span が一致する。
    #[test]
    fn stretch_span_matches_render_at_other_sample_rate() {
        for source_sr in [44_100u32, 96_000] {
            let ev = AudioEvent {
                source_start_frames: 0,
                source_end_frames: u64::from(source_sr),
                event_length_beats: 4.0,
                stretch_mode: StretchMode::Stretch,
                ..AudioEvent::default()
            };
            assert_spectral_render_matches_spans(
                &ev,
                source_sr,
                None,
                &format!("stretch {source_sr}Hz"),
            );
        }
    }

    /// 移調 / フォルマントは **周波数軸だけ**の操作なので時間写像を変えない。
    /// span (= 描画) が移調前と 1 ビットも変わらないこと + 実出力の時間位置とも
    /// 一致すること。
    ///
    /// 絶対 RMS では測れない: 純サインを `compensatePitch=true` で移調すると
    /// 「元の包絡 (440 Hz にピーク) を保つ」 ため移動先の倍音が減衰し、 全体の
    /// レベルが落ちる (= フォルマント保持の定義どおりの挙動)。 そこで
    /// **RMS の profile (位置に対する比)** で時間写像だけを見る。 素材の
    /// エンベロープは位置に線形なので、 `rms(f) / rms(f_ref)` は
    /// `source_pos(f) / source_pos(f_ref)` に一致するはず。
    #[test]
    fn stretch_time_mapping_is_independent_of_pitch_and_formant() {
        let base = AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: 4.0,
            stretch_mode: StretchMode::Stretch,
            ..AudioEvent::default()
        };
        let plain = spans_of(&base, 48_000, None);
        for (semis, formant) in [(12.0_f32, 0.0_f32), (-7.0, 0.0), (0.0, 12.0), (5.0, -5.0)] {
            let label = format!("stretch pitch {semis} formant {formant}");
            let ev = AudioEvent {
                pitch_semitones: semis,
                formant_semitones: formant,
                ..base.clone()
            };
            let spans = spans_of(&ev, 48_000, None);
            assert_eq!(spans, plain, "{label}: 移調 / フォルマントで span が変わってはいけない");

            let r = render_model_event(&ev, ramped_sine(48_000), None);
            let s = &spans[0];
            let dur = s.end_beat - s.start_beat;
            let probe = |f: f64| -> f64 {
                local_rms(&r.out, r.index_at_beat(s.start_beat + dur * f), 2_000)
            };
            let (rms_lo, rms_ref) = (probe(0.35), probe(0.85));
            assert!(rms_ref > 1e-4, "{label}: 出力が無音では profile が測れない: {rms_ref}");
            let got = rms_lo / rms_ref;
            let want = span_source_at(s, 0.35) / span_source_at(s, 0.85);
            assert!(
                (got - want).abs() < 0.08,
                "{label}: 0.35 / 0.85 地点の音量比は source 位置比 {want:.3} に一致すべき、 got {got:.3}"
            );
        }
    }

    /// warp marker の区分線形写像が spectral 経路の `u_of` と一致する。
    /// **窓手前へ外挿する marker** (= auto-warp 後に左 trim した event) では、
    /// #40 の `u_of` は clamp しないので窓手前は **無音**。 描画も span を張らない
    /// (旧 granular は `.max(0.0)` で先頭 frame を保持していたので、 ここは
    /// #40 で意味論が変わった箇所)。
    #[test]
    fn stretch_warp_span_matches_render() {
        use common::model::BeatMarker;
        let ev = AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: 4.0,
            stretch_mode: StretchMode::Stretch,
            beat_markers: vec![
                BeatMarker { source_frame: 0, locked_beat: 0.0 },
                BeatMarker { source_frame: 12_000, locked_beat: 2.0 },
                BeatMarker { source_frame: 48_000, locked_beat: 4.0 },
            ],
            ..AudioEvent::default()
        };
        assert_spectral_render_matches_spans(&ev, 48_000, None, "stretch warp");

        // 左 trim 相当: marker 据え置きで source_start_frames だけ前進 → 前半 2 拍が
        // 窓手前 (u < 0) を指す = 無音。 span も 2 拍地点から始まる。
        let trimmed = AudioEvent {
            source_start_frames: 24_000,
            beat_markers: vec![
                BeatMarker { source_frame: 0, locked_beat: 0.0 },
                BeatMarker { source_frame: 48_000, locked_beat: 4.0 },
            ],
            ..ev
        };
        let spans = spans_of(&trimmed, 48_000, None);
        assert_eq!(spans.len(), 1, "窓手前は span を張らない: {spans:?}");
        assert!(
            (spans[0].start_beat - 2.0).abs() < 1e-6,
            "warp が窓に入る 2 拍地点から鳴る: {spans:?}"
        );
        assert_spectral_render_matches_spans(&trimmed, 48_000, None, "stretch warp trimmed");
    }

    // ---- tempo automation -------------------------------------------------

    /// `beat 0..len` を `start_bpm → end_bpm` の直線で結ぶ SongTempo lane を持つ song。
    fn tempo_song(start_bpm: f64, end_bpm: f64, len_beats: f64) -> common::model::Song {
        use common::model::{
            AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
            AutomationTarget, ClipContent, Song,
        };
        let mut song = Song { bpm: BPM, ..Song::default() };
        let cid = song.alloc_content_id();
        song.clip_contents.insert(
            cid,
            ClipContent::Automation(AutomationContent {
                next_point_id: 0,
                points: vec![
                    AutomationPoint { id: 0, time_beat: 0.0, value: start_bpm, curve: AutomationCurve::Linear },
                    AutomationPoint { id: 0, time_beat: len_beats, value: end_bpm, curve: AutomationCurve::Linear },
                ],
            }),
        );
        let lane_id = song.alloc_song_lane_id();
        let mut lane = AutomationLane::new(AutomationTarget::SongTempo, f64::from(BPM));
        lane.id = lane_id;
        lane.clips.push(AutomationClip {
            id: 1,
            name: "Tempo".into(),
            start_beat: 0.0,
            length_beats: len_beats,
            content_id: cid,
            content_offset_beats: 0.0,
            color: None,
        });
        lane.next_clip_id = 2;
        song.song_lanes.push(lane);
        song
    }

    /// SongTempo automation 下でも描画写像と実出力が一致する。
    /// **native rate 再生 (Raw / Slice 本体) だけ**が current_bpm に反比例するので、
    /// 描画が定数 `song.bpm` 固定だとここで落ちる。 Stretch は beat 領域写像なので
    /// tempo 曲線でも不変 (= #40 が granular の lock-in ring を捨てられた理由)。
    #[test]
    fn spans_match_render_under_tempo_automation() {
        let song = tempo_song(60.0, 60.0, 16.0);
        let ev = AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: 4.0,
            stretch_mode: StretchMode::Raw,
            ..AudioEvent::default()
        };
        assert_tape_render_matches_spans(&ev, 48_000, Some(&song), "raw @tempo curve");

        let ev = AudioEvent {
            stretch_mode: StretchMode::Slice,
            onsets: vec![0, 12_000, 24_000, 36_000],
            ..ev
        };
        assert_tape_render_matches_spans(&ev, 48_000, Some(&song), "slice @tempo curve");

        let ev = AudioEvent { stretch_mode: StretchMode::Stretch, onsets: Vec::new(), ..ev };
        assert_spectral_render_matches_spans(&ev, 48_000, Some(&song), "stretch @tempo curve");

        // ramp (60→120 BPM) でも一致する = native rate 側の区分線形化が効いている。
        let ramping = tempo_song(60.0, 120.0, 8.0);
        let ev = AudioEvent { stretch_mode: StretchMode::Raw, ..ev };
        assert_tape_render_matches_spans(&ev, 48_000, Some(&ramping), "raw @tempo ramp");
    }

    /// r.md #132 残件: 分割の片 (take の窓) でも、描いた波形と鳴る音が一致する — `event_wave_spans` が
    /// take 全体の写像を窓で切り詰めた span 列と、engine が take の頭から読む出力の突き合わせ
    /// (sample 直読の tape / slice 経路。 スペクトル経路の片は prime 直後の立ち上がりが局所 RMS を乱すので、
    /// 片の写像は `split_fidelity_tests` が分割前の出力との一致で確かめる)。
    #[test]
    fn pieces_spans_match_render() {
        use common::model::split_pieces;
        let raw = AudioEvent {
            source_start_frames: 0,
            source_end_frames: SOURCE_FRAMES,
            event_length_beats: 4.0,
            stretch_mode: StretchMode::Raw,
            // 下げると 1 秒の素材が 2.67 拍まで鳴る → 最後の片は途中で鳴り終わる (尻が無音)。
            pitch_semitones: -5.0,
            ..AudioEvent::default()
        };
        let tape = [
            ("slice gap", slice_event(4.0, 0.0, vec![0, 12_000, 24_000, 36_000])),
            ("slice reversed pitched", AudioEvent { reversed: true, ..slice_event(3.0, 5.0, vec![0, 9_000, 30_000]) }),
            ("raw pitched", raw.clone()),
            ("repitch reversed", AudioEvent { stretch_mode: StretchMode::Repitch, reversed: true, ..raw.clone() }),
        ];
        for (label, ev) in tape {
            for piece in split_pieces(&ev, [0.8, 2.1], 0.0) {
                let at = piece.event_start_in_clip_beats;
                assert_tape_render_matches_spans(&piece, 48_000, None, &format!("{label} piece @{at}"));
            }
        }
        let ramping = tempo_song(120.0, 200.0, 8.0);
        for piece in split_pieces(&AudioEvent { pitch_semitones: 0.0, ..raw }, [1.7], 0.0) {
            let at = piece.event_start_in_clip_beats;
            assert_tape_render_matches_spans(&piece, 48_000, Some(&ramping), &format!("raw @tempo ramp piece @{at}"));
        }
    }
}

#[cfg(test)]
mod split_fidelity_tests;

/// `AudioSourceId` は **Song スコープの名前** (project ごとに 1 から再採番) な
/// ので、decode 済みバッファの再利用を id 一致だけで判断してはいけない。
/// 別 project を開くと id 衝突で前 project の音源が鳴り、しかも
/// `has_undecoded_sources` が false を返して decode job も積まれないため
/// 恒久的に直らなかった。再利用の同一性は `AudioSourceBuffer::origin`
/// (decode 元の解決済み絶対パス) が担う。
#[cfg(test)]
mod source_identity_tests {
    use super::*;
    use common::model::{AudioSource, AudioSourcePath};

    const ENGINE_SR: u32 = 48_000;

    fn song_with_source(rel: &str) -> Song {
        let mut song = Song::default();
        song.media.audio_sources.insert(
            1,
            AudioSource {
                path: AudioSourcePath::ProjectRelative(std::path::PathBuf::from(rel)),
                sample_rate: ENGINE_SR,
                channels: 1,
                frames: 8,
                original_bpm: None,
                root_key: None,
            },
        );
        song
    }

    fn renderer_with_cached(origin: &Path) -> AudioClipRenderer {
        let mut sources = HashMap::new();
        sources.insert(
            1u32,
            Arc::new(AudioSourceBuffer {
                origin: origin.to_path_buf(),
                sample_rate: ENGINE_SR,
                channels: 1,
                frames: 8,
                samples: vec![vec![0.5; 8]],
            }),
        );
        AudioClipRenderer::new(Vec::new(), sources)
    }

    /// 同一 project 内の再 compile (BPM 変更 / 編集 / scrub) は従来どおり
    /// decode ゼロで再利用される。
    #[test]
    fn same_origin_is_reused_without_decoding() {
        let dir = Path::new("C:/projects/A");
        let song = song_with_source("samples/kick.wav");
        let prev = renderer_with_cached(&dir.join("samples/kick.wav"));

        let out = compile_audio_schedule(&song, Some(&prev), Some(dir), ENGINE_SR, false);
        assert!(
            out.sources.contains_key(&1),
            "origin 一致なら decode_missing=false でも再利用される"
        );
        assert!(
            !has_undecoded_sources(&song, &out, Some(dir)),
            "再利用できた source は未 decode 扱いにしない"
        );
    }

    /// 別 project を開いた状況: 同じ `AudioSourceId` だが別ファイル。
    /// 前 project のバッファを掴んではならず、decode job が積まれること。
    #[test]
    fn different_origin_is_not_reused_and_is_queued_for_decode() {
        let dir_b = Path::new("C:/projects/B");
        let song_b = song_with_source("samples/snare.wav");
        // 前 project A の同 id バッファが live renderer に残っている状況。
        let prev = renderer_with_cached(Path::new("C:/projects/A/samples/kick.wav"));

        let out = compile_audio_schedule(&song_b, Some(&prev), Some(dir_b), ENGINE_SR, false);
        assert!(
            !out.sources.contains_key(&1),
            "別 project の同 id バッファを id 一致だけで再利用してはいけない"
        );
        assert!(
            has_undecoded_sources(&song_b, &out, Some(dir_b)),
            "再利用できなかった source は decode job の対象になること \
             (ここが false だと恒久的に前 project の音が鳴り続ける)"
        );
    }

    /// r.md #131: 無効トラックのクリップは schedule に載らず、**無効トラックだけ**が参照する素材は常駐も
    /// decode もしない。有効なトラックからも参照される素材 / どのクリップにも参照されない素材は従来どおり。
    #[test]
    fn 無効トラックだけが参照する素材は常駐も_decode_もしない() {
        use common::model::{AudioContent, AudioEvent, Clip, ClipContent, Track};
        let dir = Path::new("C:/projects/A");
        let mut song = song_with_source("samples/only_disabled.wav");
        for id in [2u32, 3] {
            let mut src = song.media.audio_sources[&1].clone();
            src.path = AudioSourcePath::ProjectRelative(std::path::PathBuf::from(format!("samples/{id}.wav")));
            song.media.audio_sources.insert(id, src);
        }
        song.bpm = 120.0;
        // content 10 = 素材 1 (無効トラックだけ)、content 11 = 素材 2 (両方)。素材 3 はどこからも参照しない。
        let audio = |source_id| {
            ClipContent::Audio(AudioContent {
                events: vec![AudioEvent { source_id, event_length_beats: 1.0, ..AudioEvent::default() }],
                next_event_id: 1,
            })
        };
        song.clip_contents.insert(10, audio(1));
        song.clip_contents.insert(11, audio(2));
        let clip = |id, content_id| Clip { id, content_id, length_beats: 4.0, ..Clip::default() };
        let mut off = Track { id: 1, enabled: false, ..Track::default() };
        off.clips = vec![clip(1, 10), clip(2, 11)];
        let mut on = Track { id: 2, ..Track::default() };
        on.clips = vec![clip(3, 11)];
        song.tracks = vec![off, on];

        let mut prev = renderer_with_cached(&dir.join("samples/only_disabled.wav"));
        for id in [2u32, 3] {
            let cached = renderer_with_cached(&dir.join(format!("samples/{id}.wav")));
            prev.sources.insert(id, Arc::clone(&cached.sources[&1]));
        }
        let out = compile_audio_schedule(&song, Some(&prev), Some(dir), ENGINE_SR, false);
        assert!(!out.sources.contains_key(&1), "無効トラックだけの素材は手放す");
        assert!(out.sources.contains_key(&2) && out.sources.contains_key(&3));
        assert!(out.schedule.iter().all(|e| e.track_idx == 1), "無効トラックのクリップは載らない");
        assert_eq!(out.schedule.len(), 1);
        assert!(!has_undecoded_sources(&song, &out, Some(dir)), "手放した素材を decode し直そうとしない");

        song.tracks[0].enabled = true;
        assert!(has_undecoded_sources(&song, &out, Some(dir)), "有効に戻すと decode の対象に戻る");
    }

    /// `project_dir` が未設定だと `ProjectRelative` は解決できない。decode 対象に
    /// できないので「未 decode」に数えない (数えると decode job が空回りし続ける)。
    #[test]
    fn unresolvable_project_relative_is_not_counted_as_undecoded() {
        let song = song_with_source("samples/kick.wav");
        let out = compile_audio_schedule(&song, None, None, ENGINE_SR, false);
        assert!(out.sources.is_empty());
        assert!(!has_undecoded_sources(&song, &out, None));
    }

    /// r.md #130: tape の event にスペクトルエンジンを用意するのは **移調が 0 以外になりうる曲の、追従する
    /// トラック** だけ (祖先グループで外すと子も外れる)。移調しない曲は 1 基も増やさない。
    #[test]
    fn engines_are_planned_only_for_tracks_that_can_be_transposed() {
        let dir = Path::new("C:/projects/A");
        let prev = renderer_with_cached(&dir.join("samples/kick.wav"));
        let mut song = song_with_source("samples/kick.wav");
        let event = common::model::AudioEvent {
            id: 1,
            source_id: 1,
            event_length_beats: 1.0,
            source_end_frames: 8,
            stretch_mode: StretchMode::Raw,
            ..common::model::AudioEvent::default()
        };
        // group 1 (追従しない) の子 2 / 独立した 3。子と 3 に同じ Raw の event。
        for (id, parent) in [(1, None), (2, Some(1)), (3, None)] {
            let content_id = song.alloc_content_id();
            song.clip_contents.insert(
                content_id,
                ClipContent::Audio(common::model::AudioContent { events: vec![event.clone()], next_event_id: 2 }),
            );
            let mut track = common::model::Track { id, parent_group_id: parent, ..common::model::Track::default() };
            if id != 1 {
                track.clips.push(Clip { id: 1, length_beats: 4.0, content_id, ..Clip::default() });
            }
            song.tracks.push(track);
        }
        song.tracks[0].follow_transpose = false;
        let plan = |song: &Song| {
            let out = compile_audio_schedule(song, Some(&prev), Some(dir), ENGINE_SR, false);
            let mut by_track: Vec<(usize, bool, bool)> =
                out.schedule.iter().map(|e| (e.track_idx, e.transposable, e.needs_engine)).collect();
            by_track.sort_unstable();
            by_track
        };
        assert_eq!(plan(&song), vec![(1, false, false), (2, false, false)], "移調 0 の曲はエンジンを増やさない");
        song.transpose = 2;
        assert_eq!(plan(&song), vec![(1, false, false), (2, true, true)], "追従しないグループの子は移調しない");
    }
}
