//! VOICEVOX の **永続コンテンツアドレスキャッシュ** (合成 WAV と query 応答 JSON)。
//!
//! キーは **合成の入力の全部** — 歌唱フレーズ WAV は `build_sing_query_with(phrase.notes,
//! bpm, carry_in)` が作る query JSON + singer_id + 塊の長さ、読み上げ WAV は `(text,
//! speaker_id, TalkParams)`、`/sing_frame_audio_query` 応答は **楽譜 JSON** + 歌い方。
//! どれにもエンジンの版が付く ([`EngineInfo`])。入力が同じなら 2 回目以降は HTTP を丸ごと
//! スキップする (応答そのものは同じ入力でも毎回少し違う — クエリの乱数と、ソングの歌声。
//! どれも同じ楽譜の歌なので、最初に得たものを使い続ける)。
//!
//! per-user global (`~/.local/share/daw_01/voicevox_cache/`、
//! [`crate::app_dirs::AppDirs::voicevox_cache_dir`]) に置くので:
//!
//! - プロジェクトを開き直しても再合成しない
//! - 同じフレーズはプロジェクト跨ぎで再利用される (コンテンツアドレスの利点)
//! - **daw_gui (口パクの音素) と daw_plugin_host (塊 query / 合成 WAV) の両方**が
//!   同じ root を env ベースで解決して共有できる。これがこのモジュールを
//!   `daw_plugin_host` から `common` へ移した理由 (daw_gui は plugin host に依存しない)。
//!
//! 値は VOICEVOX が返した bytes を**そのまま** `<hex>.wav` / `<hex>.json` に保存する
//! (再エンコードなし、単体で再生 / 検査でき debug しやすい)。応答に手を入れるのは使う側
//! — 鍵空間を 2 プロセスで共有しているので、どちらが置いても同じ中身にする。例外は歌唱フレーズの
//! JSON で、その WAV を作ったクエリ = 塊の応答から切り出したもの ([`key_for_sing_phrase`])。
//!
//! `note_offsets` は notes から決定的に再計算できるのでキャッシュしない
//! (= note_id 非依存・安定キー)。
//!
//! ## 2 プロセス同時 prune のレース
//!
//! put は tmp + rename なので安全だが、`prune` の read_dir → remove は daw_gui と
//! daw_plugin_host で並走し得る。最悪「今書いたばかりのエントリを他方が消す」= 次回
//! miss して再合成、で終わる (致命ではない)。ロックは張らない。

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::app_dirs::AppDirs;
use crate::model::TalkParams;
use crate::voicevox_engine_info::EngineInfo;
use crate::voicevox_phrase::Phrase;

/// 安定 64-bit キー。 `DefaultHasher` は固定キー (0,0) の SipHash-1-3 なので
/// **プロセス間で安定** (randomize されるのは `RandomState` の方)。 Rust の
/// toolchain 更新で稀にアルゴリズムが変わり得るが、 その場合も「キーが変わる =
/// cache miss = 再合成 1 回」 で graceful に劣化するだけ (= 破損しない)。
pub type CacheKey = u64;

/// キャッシュ値の種別 = 拡張子。**GC の予算には両方を数える**
/// (旧実装は `.wav` しか見ておらず、JSON を足すと上限の外で無制限に増えた)。
/// プロセス内の計算専用で IPC を渡らない。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CacheKind {
    /// 合成 WAV (`<hex>.wav`)。
    Wav,
    /// クエリの JSON (`<hex>.json`): `/sing_frame_audio_query` / `/audio_query` の応答と、歌唱フレーズを合成したクエリ。
    Json,
}

impl CacheKind {
    fn ext(self) -> &'static str {
        match self {
            CacheKind::Wav => "wav",
            CacheKind::Json => "json",
        }
    }
}

/// ディスクキャッシュ総量の上限。 超えたら mtime 最古から削除する (bounded growth)。
/// 48kHz mono の歌唱で 1 分 ≈ 5.5 MB (PCM16 WAV)、 1 GiB で約 3 時間ぶん。
const MAX_CACHE_BYTES: u64 = 1024 * 1024 * 1024;

/// hit したエントリの mtime を「今」に進める間隔。毎 hit で書くと 1 ジョブで数百回の
/// FS 書き込みになるので、mtime が既に十分新しいときは触らない (粗い LRU で足りる)。
const TOUCH_INTERVAL: Duration = Duration::from_secs(3600);

/// 前回 `prune` してから書いた bytes 数。これが [`PRUNE_INTERVAL_BYTES`] を超えたときだけ
/// GC する (プロセス内の合算で十分)。
static BYTES_SINCE_PRUNE: AtomicU64 = AtomicU64::new(u64::MAX);

/// GC を走らせる間隔 (前回からの書き込み量)。
///
/// `prune` は `read_dir` + 全エントリ `metadata()` の全走査なので、**put のたびに
/// 呼ぶと重い**。r.md #75 で put の粒度が「曲に 1 回」から「フレーズに 1 回」
/// (5 分の曲で 200 回超) になり、1 GiB のキャッシュでは数千ファイルの stat を
/// 毎フレーズ繰り返すことになった。上限を 64 MiB だけ超過し得るが、
/// [`MAX_CACHE_BYTES`] は 1 GiB なので実害は無い。
///
/// 初期値 `u64::MAX` なので **プロセス最初の put では必ず prune する**
/// (前回終了時に上限を超えたまま終わっていても、そこで畳まれる)。
const PRUNE_INTERVAL_BYTES: u64 = 64 * 1024 * 1024;

/// キャッシュキーの世代。**合成結果の中身を決める定義を変えたら必ず +1 する**
/// (query 文字列や scales に現れない変更 — engine へ注入するパラメータ、WAV の
/// 後処理など — は key に自然には反映されないため)。旧 wav を黙って掴んで
/// 「直したのに変わらない」という誤診に直結する (r.md #39)。エンジンの更新はここではなく
/// [`EngineInfo::version`] がキーに入る。
///
/// - 1: 初期
/// - 2: r.md #39 — talk に `prePhonemeLength = 0` を注入 (先頭無音を消す)
/// - 3: r.md #75 — 塊クエリ + フレーズ単位 frame_synthesis へ分割 (合成内容の定義が変わる)
/// - 4: フレーズの余白に掛かる隣のフレーズの声を無音にして合成する + エンジンの版と歌い方をキーに足した
const CACHE_SCHEMA_VERSION: u32 = 4;

/// どのキーにも入る共通部分: 種類 (鍵空間) + 世代 + エンジンの版。
fn hasher(space: &str, engine: &EngineInfo) -> DefaultHasher {
    let mut h = DefaultHasher::new();
    space.hash(&mut h);
    CACHE_SCHEMA_VERSION.hash(&mut h);
    engine.version.hash(&mut h);
    h
}

/// 歌唱 **フレーズ** のキー
/// = `hash("sing-phrase", schema, engine, フレーズ単体の楽譜, 前後の休符, 歌手, 歌い方, chunk_secs)`。
///
/// 同じキーに 2 つ置く: 合成した WAV ([`CacheKind::Wav`]) と、その WAV を作ったクエリ ([`CacheKind::Json`])。口パクは
/// 後者の音素で口を動かす — 別に聞き直すと、応答が毎回少し違うぶん声とずれる。
///
/// 楽譜 ([`Phrase::score`]) はフレーズ先頭起点の相対 frame 列 + 解決後の歌詞 + pitch。よって他フレーズの編集・クリップの
/// 移動 / 分割 / 複製・トラック名変更では変わらない (近くの隣との休符 [`Phrase::rests`] が変わるときだけ変わる)。
///
/// **`chunk_secs` を混ぜるのは、それが合成結果を実際に変える入力だから**
/// (30 秒の塊は全体 1 クエリ基準で 4.12 dB ばらつくのに対し 60 秒は 2.30 dB)。
/// 混ぜないと「設定つまみを動かしても全フレーズが cache hit して音が 1 サンプルも
/// 変わらない」= このモジュールの doc が禁じている「直したのに変わらない」誤診に
/// なる。混ぜた結果、設定変更は**曲全体の再合成**を意味する (それが正しい挙動。旧値の
/// エントリは別キーで残るので、戻せば即座に鳴る)。
///
/// 一方 **「その塊に他のどのフレーズが同居していたか」(塊の構成) は意図的にキーへ
/// 入れない**。入れると 1 音の編集で塊内の全フレーズが miss し、この設計の目的
/// (「1 音直す = 1 フレーズだけ再合成」) が消える。構成差で音量がどれだけ動くかは
/// pad 0.5 s のとき最大 0.67 dB / σ 0.31 dB (= 全体 1 クエリを 2 回投げ直したときの
/// ノイズ下限 0.86 dB と同オーダー)。
///
/// **エンジンが返した FrameAudioQuery のスライスをキーにしてはいけない**
/// (`/sing_frame_audio_query` は非決定的 = max|Δf0| 31.7 Hz。毎回 miss する)。
#[must_use]
pub fn key_for_sing_phrase(engine: &EngineInfo, phrase: &Phrase, bpm: f32, chunk_secs: f32) -> CacheKey {
    let mut h = hasher("sing-phrase", engine);
    phrase.score(bpm).json.hash(&mut h);
    phrase.rests.hash(&mut h);
    phrase.speaker_id.hash(&mut h);
    engine.teacher_for(phrase.speaker_id).hash(&mut h);
    // f32 は Hash を実装しないので bit pattern を hash。
    chunk_secs.to_bits().hash(&mut h);
    h.finish()
}

/// 鍵盤プレビューの 1 音の WAV のキー = `hash("key-preview", schema, engine, score_json, singer_id, 歌い方)`。
///
/// `score_json` は 1 音だけの楽譜 (高さ・長さ・歌詞を含む) なので、それらを変えれば鍵も変わる。
/// フレーズ WAV ([`key_for_sing_phrase`]) と鍵空間を分けるのは、あちらが塊クエリの切り出しを合成したもので、
/// こちらは 1 音を単体でクエリしたものだから (同じ楽譜でも音が違う)。
#[must_use]
pub fn key_for_key_preview(engine: &EngineInfo, score_json: &str, singer_id: u32) -> CacheKey {
    let mut h = hasher("key-preview", engine);
    score_json.hash(&mut h);
    singer_id.hash(&mut h);
    engine.teacher_for(singer_id).hash(&mut h);
    h.finish()
}

/// `/sing_frame_audio_query` **応答 JSON** のキー
/// = `hash("sing-query", schema, engine, teacher, score_json)`。`teacher` は問い合わせに渡す
/// 歌い方 ([`EngineInfo::teacher_for`]) — 音程・音量・音素の長さが変わる。
#[must_use]
pub fn key_for_sing_query(engine: &EngineInfo, teacher: u32, score_json: &str) -> CacheKey {
    let mut h = hasher("sing-query", engine);
    teacher.hash(&mut h);
    score_json.hash(&mut h);
    h.finish()
}

/// (talk) `/audio_query` **応答 JSON** のキー = `hash("talk-query", schema, engine, text, speaker_id)`。
/// 応答は `(text, speaker)` の純粋関数で、speed / pitch 等は応答へ後から patch するので
/// 鍵に混ぜない (= 話速を変えても query は再取得しない)。
#[must_use]
pub fn key_for_talk_query(engine: &EngineInfo, text: &str, speaker_id: u32) -> CacheKey {
    let mut h = hasher("talk-query", engine);
    text.hash(&mut h);
    speaker_id.hash(&mut h);
    h.finish()
}

/// (talk) 合成 WAV のキー = `hash("talk", schema, engine, pre, text, speaker_id, scales)`。 talk wav は
/// `/audio_query` + params patch + `/synthesis` の決定的な結果。patch で注入する
/// `prePhonemeLength` は text / scales に現れないので明示的に混ぜる (これが無いと
/// 先頭無音付きの旧 wav が hit して修正が効かない — r.md #39)。
#[must_use]
pub fn key_for_talk(
    engine: &EngineInfo,
    text: &str,
    speaker_id: u32,
    scales: &TalkParams,
) -> CacheKey {
    let mut h = hasher("talk", engine);
    crate::voicevox::TALK_PRE_PHONEME_LENGTH.to_bits().hash(&mut h);
    text.hash(&mut h);
    speaker_id.hash(&mut h);
    // f32 は Hash を実装しないので bit pattern を hash (NaN は VOICEVOX scale に
    // 来ないが、 来ても安定キーになる)。
    scales.speed_scale.to_bits().hash(&mut h);
    scales.pitch_scale.to_bits().hash(&mut h);
    scales.intonation_scale.to_bits().hash(&mut h);
    scales.volume_scale.to_bits().hash(&mut h);
    h.finish()
}

/// VOICEVOX の永続ディスクキャッシュ。 1 (キー, 種別) = 1 ファイル
/// (`<dir>/<hex>.<ext>`)。 read は lock-free (ファイルを開いて読むだけ)、 write は
/// temp + atomic rename なので、 複数プロセス / 複数 synth thread が同時に触っても
/// 安全 (同キー並行 write は last-writer-wins)。
#[derive(Debug, Clone)]
pub struct VoiceVoxDiskCache {
    /// `None` = 置き場所が決まらない (いつも miss し、置いても捨てる)。
    dir: Option<PathBuf>,
}

impl VoiceVoxDiskCache {
    /// 任意ディレクトリをキャッシュ root にする (test 用 = tempdir 注入)。
    pub fn at(dir: impl Into<PathBuf>) -> Self {
        Self { dir: Some(dir.into()) }
    }

    /// per-user のキャッシュ ([`AppDirs::voicevox_cache_dir`])。
    #[must_use]
    pub fn in_dirs(dirs: Option<&AppDirs>) -> Self {
        Self { dir: dirs.map(AppDirs::voicevox_cache_dir) }
    }

    fn path_for(&self, key: CacheKey, kind: CacheKind) -> Option<PathBuf> {
        Some(self.dir.as_ref()?.join(format!("{key:016x}.{}", kind.ext())))
    }

    /// `key` の中身を `parse` で読む。無ければ `None`。
    ///
    /// **読めない中身は、無いものとして扱う**。壊れた中身を信じると永久に直らない (次も同じものを読むので、エンジンに
    /// 頼み直さない)。無いことにすれば、頼み直した側の [`Self::put`] が上書きする。
    #[must_use]
    pub fn load<T>(
        &self,
        key: CacheKey,
        kind: CacheKind,
        parse: impl FnOnce(&[u8]) -> anyhow::Result<T>,
    ) -> Option<T> {
        parse(&self.get(key, kind)?)
            .inspect_err(|e| tracing::warn!(error = %e, ?kind, "voicevox cache: 読めない中身を無視する"))
            .ok()
    }

    /// キャッシュから bytes を取得。 無ければ `None`。 読み取り失敗
    /// (権限 / 破損) も `None` 扱い (= miss して再合成へ graceful fallback)。
    ///
    /// hit したら mtime を「今」へ進める (粗い LRU。[`TOUCH_INTERVAL`] より新しければ
    /// 触らない)。これが無いと実質 FIFO になり、フレーズ単位で小さいエントリが大量に
    /// 増える設計では「Undo で戻したら即鳴る」が成立しなくなる。
    ///
    /// 声は、同じ鍵のクエリ (それを作ったもの。口パクが読む) も一緒に進める。開くたびに読まれるのは声だけなので、
    /// 進めないと使い続けている曲のクエリだけが先に消え、口が声と別に聞いた音素になる。
    fn get(&self, key: CacheKey, kind: CacheKind) -> Option<Vec<u8>> {
        let path = self.path_for(key, kind)?;
        let bytes = std::fs::read(&path).ok()?;
        touch_if_stale(&path);
        if kind == CacheKind::Wav
            && let Some(query) = self.path_for(key, CacheKind::Json)
        {
            touch_if_stale(&query);
        }
        Some(bytes)
    }

    /// bytes をキャッシュへ保存。 temp + atomic rename。 失敗は握り潰す
    /// (= キャッシュは最適化であって、 書けなくても合成自体は成功しているため)。
    /// 書き込み後に総量上限を超えていれば古いものを GC する。
    pub fn put(&self, key: CacheKey, kind: CacheKind, bytes: &[u8]) {
        if let Err(e) = self.put_inner(key, kind, bytes) {
            tracing::debug!(error = ?e, "voicevox cache: put 失敗 (無視)");
            return;
        }
        // GC は毎 put ではなく **書いた量が [`PRUNE_INTERVAL_BYTES`] を超えたとき**に
        // 走らせる (`prune` はディレクトリ全走査なので、フレーズ単位の put で毎回
        // 呼ぶと合成時間に効いてくる)。
        let written = BYTES_SINCE_PRUNE
            .fetch_add(bytes.len() as u64, Ordering::Relaxed)
            .saturating_add(bytes.len() as u64);
        if written >= PRUNE_INTERVAL_BYTES {
            BYTES_SINCE_PRUNE.store(0, Ordering::Relaxed);
            self.prune();
        }
    }

    fn put_inner(&self, key: CacheKey, kind: CacheKind, bytes: &[u8]) -> std::io::Result<()> {
        let (Some(dir), Some(final_path)) = (&self.dir, self.path_for(key, kind)) else {
            return Ok(());
        };
        std::fs::create_dir_all(dir)?;
        // 既存ファイルがあっても **上書きする**。`put` が呼ばれるのは miss の後だけ
        // (= 呼び出し側が HTTP で取り直した直後) なので、そこに残っているファイルは
        // 「壊れていて decode できなかったもの」か「並行して同じ鍵へ書いた誰か」。
        // 旧実装はここで早期 return していたため、**壊れたエントリを二度と直せなかった**
        // (しかも `get` が読めてしまう限り mtime が touch され続けて prune の対象にも
        // ならず、そのフレーズだけ毎回 HTTP で再合成し続ける)。
        // 同キー並行 put は last-writer-wins (どちらも同じ入力への答えなので、どちらが残ってもよい)。
        crate::atomic_file::write_replace(&final_path, bytes)
    }

    /// 総量が [`MAX_CACHE_BYTES`] を超えていたら mtime 最古から削除して収める。
    fn prune(&self) {
        self.prune_to(MAX_CACHE_BYTES);
    }

    /// 予算 `budget` bytes に収まるまで mtime 最古から削除する。
    /// **`.wav` と `.json` の両方**を数える (片方だけ数えると、数えない側が上限の外で
    /// 無制限に増える)。書いている途中でプロセスが終わって残った一時ファイルも片付ける。
    pub fn prune_to(&self, budget: u64) {
        let Some(entries) = self.dir.as_ref().and_then(|dir| std::fs::read_dir(dir).ok()) else {
            return;
        };
        // (mtime, size, path)。
        let mut files: Vec<(SystemTime, u64, PathBuf)> = Vec::new();
        let mut total: u64 = 0;
        for ent in entries.flatten() {
            let path = ent.path();
            let Ok(meta) = ent.metadata() else { continue };
            let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
            match path.extension().and_then(|e| e.to_str()) {
                Some("wav" | "json") => {
                    total += meta.len();
                    files.push((mtime, meta.len(), path));
                }
                // 書くのは一瞬なので、古いものは誰も書いていない。
                Some("partial") if older_than(mtime, TOUCH_INTERVAL) => {
                    let _ = std::fs::remove_file(&path);
                }
                _ => {}
            }
        }
        if total <= budget {
            return;
        }
        files.sort_by_key(|(mtime, _, _)| *mtime); // 古い順
        for (_, len, path) in files {
            if total <= budget {
                break;
            }
            if std::fs::remove_file(&path).is_ok() {
                total = total.saturating_sub(len);
            }
        }
    }
}

/// 時計が戻って未来になっている時刻は、古いとはみなさない。
fn older_than(mtime: SystemTime, age: Duration) -> bool {
    SystemTime::now().duration_since(mtime).is_ok_and(|a| a > age)
}

/// mtime が [`TOUCH_INTERVAL`] より古ければ「今」へ進める (粗い LRU)。
/// 失敗は握り潰す (キャッシュは最適化)。
fn touch_if_stale(path: &std::path::Path) {
    // mtime が読めない (= 状態不明) ときは touch を試みる側に倒す。
    let mtime = std::fs::metadata(path).and_then(|m| m.modified()).ok();
    if mtime.is_some_and(|m| !older_than(m, TOUCH_INTERVAL)) {
        return;
    }
    if let Ok(f) = std::fs::File::options().write(true).open(path) {
        let _ = f.set_modified(SystemTime::now());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// テスト用ディレクトリ名のユニーク化カウンタ。
    static TMP_SEQ: AtomicU64 = AtomicU64::new(0);

    fn tempdir() -> PathBuf {
        // テスト隔離用の一意ディレクトリ (std::env::temp_dir 下)。 Date/random を
        // 使わず、 テスト名 + atomic seq で衝突回避。
        let seq = TMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("vvcache_test_{pid}_{seq}"));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn engine(version: &str, sing_styles: &[u32]) -> EngineInfo {
        EngineInfo {
            version: crate::voicevox_engine_info::EngineVersion {
                engine: version.into(),
                cores: vec!["0.17.0".into()],
            },
            sing_styles: sing_styles.to_vec(),
        }
    }

    /// 1 音だけのフレーズ。
    fn phrase(pitch: u8, speaker_id: u32) -> Phrase {
        let note = crate::plugin_metadata::NoteMetadata {
            note_id: 0,
            start_beat: 0.0,
            duration_beats: 1.0,
            pitch,
            velocity: 100,
            lyric: "ら".into(),
            clip_id: 0,
            speaker_id,
            cell_base_beat: 0.0,
        };
        crate::voicevox_phrase::split_into_phrases(&[note], 120.0).remove(0)
    }

    /// 歌を変える入力は、どれも鍵を変える。混ぜ忘れると「直したのに音が変わらない」になる (塊の長さの設定など)。
    #[test]
    fn the_phrase_key_covers_everything_that_changes_the_song() {
        let e = engine("0.27.0", &[6000]);
        let key = |p: &Phrase, bpm, chunk_secs| key_for_sing_phrase(&e, p, bpm, chunk_secs);
        let base = key(&phrase(60, 3061), 120.0, 60.0);
        assert_eq!(base, key(&phrase(60, 3061), 120.0, 60.0));
        assert_ne!(base, key(&phrase(62, 3061), 120.0, 60.0), "高さ");
        assert_ne!(base, key(&phrase(60, 6000), 120.0, 60.0), "歌手");
        assert_ne!(base, key(&phrase(60, 3061), 90.0, 60.0), "テンポ");
        assert_ne!(base, key(&phrase(60, 3061), 120.0, 30.0), "塊の長さ");
        assert_ne!(base, key(&Phrase { rests: [5, 47], ..phrase(60, 3061) }, 120.0, 60.0), "近い隣との休符");
        // 置き場所だけの違いでは変わらない。
        let moved = Phrase { start_beat: 8.0, end_beat: 9.0, ..phrase(60, 3061) };
        assert_eq!(base, key(&moved, 120.0, 60.0));
    }

    /// エンジンの版・歌い方のどちらが変わっても、古い歌を掴まない (掴むと、エンジンを更新しても歌が変わらない)。
    #[test]
    fn every_key_changes_with_the_engine_and_the_teacher() {
        let q = r#"{"notes":[{"key":60,"frame_length":40,"lyric":"ら"}]}"#;
        let scales = TalkParams::default();
        let keys = |e: &EngineInfo| {
            [
                key_for_sing_phrase(e, &phrase(60, 6001), 120.0, 60.0),
                key_for_key_preview(e, q, 6001),
                key_for_sing_query(e, e.teacher_for(6001), q),
                key_for_talk_query(e, "こんにちは", 3),
                key_for_talk(e, "こんにちは", 3, &scales),
            ]
        };
        let now = engine("0.27.0", &[6000, 6001]);
        let old = engine("0.25.2", &[6000, 6001]);
        assert!(keys(&now).iter().zip(keys(&old)).all(|(a, b)| *a != b));
        // 6001 が自分の歌い方を持つかどうか。読み上げは歌い方を持たない。
        let borrowed = engine("0.27.0", &[6000]);
        let changed: Vec<bool> = keys(&now).iter().zip(keys(&borrowed)).map(|(a, b)| *a != b).collect();
        assert_eq!(changed, [true, true, true, false, false]);
    }

    #[test]
    fn key_talk_sensitive_to_text_and_scales() {
        let e = engine("0.27.0", &[6000]);
        let s = TalkParams::default();
        assert_eq!(key_for_talk(&e, "こんにちは", 3, &s), key_for_talk(&e, "こんにちは", 3, &s));
        assert_ne!(key_for_talk(&e, "こんにちは", 3, &s), key_for_talk(&e, "さようなら", 3, &s));
        let s2 = TalkParams { speed_scale: 1.5, ..s };
        assert_ne!(key_for_talk(&e, "こんにちは", 3, &s), key_for_talk(&e, "こんにちは", 3, &s2));
        // talk query は (text, speaker) だけ = 話速を変えても再取得しない。
        assert_eq!(key_for_talk_query(&e, "こんにちは", 3), key_for_talk_query(&e, "こんにちは", 3));
        assert_ne!(key_for_talk_query(&e, "こんにちは", 3), key_for_talk_query(&e, "こんにちは", 5));
    }

    #[test]
    fn put_then_get_roundtrips() {
        let dir = tempdir();
        let cache = VoiceVoxDiskCache::at(&dir);
        let key = 0xdead_beefu64;
        assert!(cache.get(key, CacheKind::Wav).is_none());
        let wav = vec![1u8, 2, 3, 4, 5];
        cache.put(key, CacheKind::Wav, &wav);
        assert_eq!(cache.get(key, CacheKind::Wav), Some(wav));
        // 種別が違えば別ファイル (同じキーでも混ざらない)。
        assert!(cache.get(key, CacheKind::Json).is_none());
        cache.put(key, CacheKind::Json, b"{}");
        assert_eq!(cache.get(key, CacheKind::Json), Some(b"{}".to_vec()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn put_replaces_a_broken_entry() {
        // `put` は miss の直後にしか呼ばれない = そこに残っているファイルは壊れている
        // (decode できなかった) か、並行して書かれた同一内容。**必ず上書きする**。
        // 旧実装は「既存なら早期 return」だったため、一度壊れたエントリは二度と直らず、
        // そのフレーズだけ毎回 HTTP で再合成し続けていた。
        let dir = tempdir();
        let cache = VoiceVoxDiskCache::at(&dir);
        let key = 7u64;
        let load = || {
            cache.load(key, CacheKind::Wav, |bytes| {
                anyhow::ensure!(!bytes.is_empty(), "空の WAV");
                Ok(bytes.to_vec())
            })
        };
        // 壊れた (= 読めない) エントリを模して 0 byte を置く。無いものとして扱われる。
        cache.put(key, CacheKind::Wav, &[]);
        assert_eq!(load(), None);
        // 再合成した正しい bytes で置き換わる。
        cache.put(key, CacheKind::Wav, &[2, 2, 2]);
        assert_eq!(load(), Some(vec![2, 2, 2]));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prune_counts_json_toward_budget() {
        // 旧実装は `.wav` しか収集しなかったので、JSON を足すと上限の外で無制限に
        // 増えた。予算注入 (`prune_to`) で `.json` も削除対象になることを固定する。
        let dir = tempdir();
        let cache = VoiceVoxDiskCache::at(&dir);
        for k in 0..8u64 {
            cache.put(k, CacheKind::Json, &[0u8; 1024]);
        }
        // 8 KiB 置いてから 3 KiB 予算で prune → 半分以上消える。
        cache.prune_to(3 * 1024);
        let left = (0..8u64)
            .filter(|k| cache.get(*k, CacheKind::Json).is_some())
            .count();
        assert!(left <= 3, "json も予算に数えて削除される: 残り {left}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn get_touches_mtime_for_lru() {
        // 古い mtime を人工的に付けてから get → 「今」に進む (= LRU 化)。
        // 進まないと実質 FIFO で、フレーズ単位の細かいエントリでは
        // 「Undo で戻したら即鳴る」が成立しない。
        let dir = tempdir();
        let cache = VoiceVoxDiskCache::at(&dir);
        let key = 42u64;
        let old = SystemTime::now() - Duration::from_secs(60 * 60 * 24 * 30);
        // 声を読むと、それを作ったクエリも進む (片方だけ消えない)。
        let paths = [CacheKind::Wav, CacheKind::Json].map(|kind| {
            cache.put(key, kind, &[9u8; 16]);
            let path = cache.path_for(key, kind).unwrap();
            std::fs::File::options().write(true).open(&path).unwrap().set_modified(old).unwrap();
            path
        });
        assert!(cache.get(key, CacheKind::Wav).is_some());
        for path in paths {
            let after = std::fs::metadata(&path).unwrap().modified().unwrap();
            assert!(after > old + Duration::from_secs(1), "get が mtime を進める: {after:?} {path:?}");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
