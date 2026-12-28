//! 歌と読み上げの合成を回す thread — 仕事の受け取り・状態の報告・エンジンの確かめ直し。
//!
//! 描くのは [`super::voicevox_render`]、HTTP は [`super::voicevox_synth`]。ここが持つのは「いつ・どのエンジンで
//! 描いて、いつ鳴らすか」だけ。持ち主は plugin の main half ([`SynthWorker`])。
//!
//! ## エンジンは後から立ち上がる
//!
//! プロジェクトを開いた直後は、エンジンがまだ応答しない。その間は最後に応答したエンジンの版でキャッシュを引き、
//! ある分だけ鳴らす ([`Engine::identify`])。全部揃っていれば描き終えたことにして、応答が来たら版を確かめる
//! ([`Drawer::recheck`])。足りなければ、応答が来るまで描き直す。
//!
//! ## 鳴っている歌を途中で無音にしない
//!
//! 同じ版のエンジンで描いている間は、描けたところから鳴らす。鳴っている歌を描いたのが別の版なら、キャッシュを
//! 使い回せず全フレーズが描き直しになるので、**全部描けてから**差し替える。
//!
//! ## 止めても仕事は残る
//!
//! プラグインの起こし直し (`deactivate` → `activate`。音のデバイスを変えたときなど) の間に描いていた仕事は、
//! [`Queue`] に戻して次に起こした thread が描く。捨てると、次に編集するまで歌が途中までしか鳴らない。

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use arc_swap::ArcSwapOption;

use common::plugin_metadata::NoteMetadata;
use common::protocol::{VocalSynthFailure, VocalSynthProgress};

use super::voicevox::{Drawn, StatusFn, SynthResult, TalkSynthSpec};
use super::voicevox_render::{MemoryCache, PhraseRenderState, PhraseRenderer, SynthJob, clear_published};
use super::voicevox_synth::{Engine, EngineLink, Unfinished, answers};
use crate::plugin_instance::SynthProgress;

/// エンジンに届かなかった後、同じ入力をもう一度描くまでの間。
const RETRY_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 1500 });

/// 前の版で描けた歌を、いまのエンジンで確かめるまでの間 (応答が無ければ、この間隔で聞き直す)。
const RECHECK_INTERVAL: Duration = Duration::from_millis(if cfg!(test) { 50 } else { 5000 });

/// エンジンに頼む前に、入力が落ち着くのを待つ間。頼んだ計算は取り消せない (0.27 のクエリは 1 本に数秒) ので、BPM の
/// スクラブや矢印キーの連打の途中の値では頼まない。
const QUIET_BEFORE_ASKING: Duration = Duration::from_millis(200);

struct Queue {
    /// まだ描いていない最新の入力。連続した flush は最後の 1 件だけ描く。
    next: Option<Arc<SynthJob>>,
    /// 最後に応答したエンジンの版で描き終えた入力 (いまのエンジンの版は、まだ聞けていない)。
    unverified: Option<Arc<SynthJob>>,
    /// この時刻までは手を付けない。
    not_before: Instant,
    /// オフライン描画中 (書き出し / bounce)。この間は、確かめ直しで音を差し替えない。
    offline: bool,
    shutdown: bool,
}

impl Queue {
    /// いま描いているものが、もう要らないか。`redraw` = 鳴っている歌の描き直し。
    fn abandons(&self, redraw: bool) -> bool {
        self.shutdown || self.next.is_some() || (redraw && self.offline)
    }
}

enum Work {
    Draw(Arc<SynthJob>),
    Recheck(Arc<SynthJob>),
}

/// 持ち主と thread が共有するもの。
struct Shared {
    link: EngineLink,
    queue: Mutex<Queue>,
    /// `queue` が変わったら起こす。
    wake: Condvar,
    /// thread が、動いている間ずっと握る。
    drawer: Mutex<Drawer>,
    /// [`SynthWorker::submit`] のたびに +1 する世代。
    queued_gen: Arc<AtomicU64>,
    /// 描き終えた世代。
    done_gen: Arc<AtomicU64>,
    /// 再生ヘッド優先ヒント (`f64::to_bits`。`f64::NAN` = 未設定)。合成順序の決定で読む。
    /// **再合成はトリガしない。**
    priority_beats: AtomicU64,
    /// audio half が読む合成結果。
    result: Arc<ArcSwapOption<SynthResult>>,
    /// audio half と共有する RT quiescence epoch (publish の retire 判定)。
    rt_epoch: Arc<AtomicU64>,
    report: StatusFn,
}

impl Shared {
    /// ロックの中では値を出し入れするだけ (panic しない) なので、poison は見ない。
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 前の thread が panic で落ちていても、続きから使う (どの field も、1 つずつ正しい)。
    fn drawer(&self) -> MutexGuard<'_, Drawer> {
        self.drawer.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `f` で `queue` を変えて thread を起こす。
    fn change(&self, f: impl FnOnce(&mut Queue)) {
        f(&mut self.queue());
        self.wake.notify_all();
    }

    /// いま鳴っているもの。
    fn playing(&self) -> Option<Drawn> {
        self.result.load().as_ref().map(|r| r.drawn.clone()) // arch-lint: allow-arcswap-load (off-RT)
    }

    /// 次の仕事を待つ。`None` = 止められた。
    fn next_work(&self) -> Option<Work> {
        let mut q = self.queue();
        while !q.shutdown {
            let wait = q.not_before.saturating_duration_since(Instant::now());
            if !wait.is_zero() {
                q = self.wake.wait_timeout(q, wait).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            if let Some(job) = q.next.take() {
                return Some(Work::Draw(job));
            }
            if let Some(job) = &q.unverified {
                return Some(Work::Recheck(Arc::clone(job)));
            }
            q = self.wake.wait(q).unwrap_or_else(PoisonError::into_inner);
        }
        None
    }

    /// 描き終えられなかった job を戻し、`after` だけ間を空ける (より新しい入力が来ていれば捨てる)。
    fn put_back(&self, job: Arc<SynthJob>, after: Duration) {
        let mut q = self.queue();
        if q.next.is_none() {
            q.next = Some(job);
            q.not_before = Instant::now() + after;
        }
    }

    /// 前の版で描き終えた job を、後で確かめる (より新しい入力が来ていれば捨てる)。
    fn recheck_later(&self, job: Arc<SynthJob>) {
        let mut q = self.queue();
        if q.next.is_none() {
            q.unverified = Some(job);
            q.not_before = Instant::now() + RECHECK_INTERVAL;
        }
    }

    /// `job` を最後に、入力が落ち着くのを待つ ([`QUIET_BEFORE_ASKING`])。
    fn wait_for_quiet(&self, job: &SynthJob, redraw: bool) -> Result<(), Unfinished> {
        let rest = (job.submitted + QUIET_BEFORE_ASKING).saturating_duration_since(Instant::now());
        let waited = self.wake.wait_timeout_while(self.queue(), rest, |q| !q.abandons(redraw));
        let abandoned = waited.unwrap_or_else(PoisonError::into_inner).0.abandons(redraw);
        if abandoned { Err(Unfinished::Abandoned) } else { Ok(()) }
    }
}

/// 合成 thread の持ち主 (plugin-main half が 1 つ持つ)。
pub(super) struct SynthWorker {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl SynthWorker {
    pub(super) fn new(
        link: EngineLink,
        result: Arc<ArcSwapOption<SynthResult>>,
        rt_epoch: Arc<AtomicU64>,
        report: StatusFn,
    ) -> Self {
        let queue = Queue {
            next: None,
            unverified: None,
            not_before: Instant::now(),
            offline: false,
            shutdown: false,
        };
        let shared = Shared {
            link,
            queue: Mutex::new(queue),
            wake: Condvar::new(),
            drawer: Mutex::default(),
            queued_gen: Arc::default(),
            done_gen: Arc::default(),
            // `f64::NAN` = 未設定 (トランスポートを一度も動かしていない)。
            priority_beats: AtomicU64::new(f64::NAN.to_bits()),
            result,
            rt_epoch,
            report,
        };
        Self { shared: Arc::new(shared), thread: None }
    }

    /// thread を起こす (動いていれば何もしない)。残っている仕事があれば続きから描く。
    pub(super) fn start(&mut self) {
        if self.thread.as_ref().is_some_and(|t| !t.is_finished()) {
            return;
        }
        self.shared.change(|q| q.shutdown = false);
        let shared = Arc::clone(&self.shared);
        match std::thread::Builder::new().name("voicevox-builtin-synth".into()).spawn(move || run(&shared)) {
            Ok(handle) => self.thread = Some(handle),
            // spawn 失敗で plugin-main を panic で落とさない (次の `submit` でまた起こす)。
            Err(e) => tracing::error!(error = ?e, "VoicevoxBuiltin: 合成 thread を起こせない"),
        }
    }

    /// 新しい入力を渡す (前の入力がまだ描けていなければ捨てる)。thread が止まっていれば起こす。
    pub(super) fn submit(
        &mut self,
        bpm: f32,
        chunk_secs: f32,
        entries: Vec<NoteMetadata>,
        talk: Vec<TalkSynthSpec>,
    ) {
        let submitted = Instant::now();
        let generation = self.shared.queued_gen.fetch_add(1, Ordering::SeqCst) + 1;
        let job = Arc::new(SynthJob { bpm, chunk_secs, entries, talk, generation, submitted });
        self.shared.change(|q| (q.next, q.unverified, q.not_before) = (Some(job), None, submitted));
        self.start();
    }

    pub(super) fn set_offline(&self, offline: bool) {
        self.shared.change(|q| q.offline = offline);
    }

    /// 再生ヘッド優先ヒント。atomic store だけなので、トランスポート中に毎 tick 来ても無害。
    pub(super) fn set_priority_beats(&self, playhead_beats: f64) {
        self.shared.priority_beats.store(playhead_beats.to_bits(), Ordering::SeqCst);
    }

    pub(super) fn progress(&self) -> SynthProgress {
        SynthProgress {
            target: self.shared.queued_gen.load(Ordering::SeqCst),
            done: Arc::downgrade(&self.shared.done_gen),
            heartbeat: answers(),
        }
    }

    #[cfg(test)]
    pub(super) fn result_for_test(&self) -> Option<Arc<SynthResult>> {
        self.shared.result.load_full() // arch-lint: allow-arcswap-load (test)
    }

    /// thread を止めて待つ (進行中の HTTP は待たない)。描いていた仕事と、最後の報告は残す — 起こし直しの間に
    /// 「描き終えた」と報告すると、続きがあるのに合成中の表示が消える。
    pub(super) fn stop(&mut self) {
        self.shared.change(|q| q.shutdown = true);
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for SynthWorker {
    /// 続きを描く人はもう居ない。busy のまま消えると、daw_gui の表示とクリップのスピナーが残り続ける。
    fn drop(&mut self) {
        self.stop();
        self.shared.drawer().report(&self.shared, VocalSynthProgress::default());
    }
}

fn run(shared: &Shared) {
    let mut drawer = shared.drawer();
    while let Some(work) = shared.next_work() {
        match work {
            Work::Draw(job) => drawer.draw_new(shared, job),
            Work::Recheck(job) => drawer.recheck(shared, &job),
        }
    }
}

/// thread が仕事をまたいで持つもの。thread を起こし直しても残る。
#[derive(Default)]
struct Drawer {
    /// decode 済みの声。job の始めに「今回の job のキー集合」で retain する (= 自然な GC)。
    mem: MemoryCache,
    /// 最後の報告 (同じ報告を繰り返さない)。
    last: VocalSynthProgress,
    /// エンジンは版に答えたのに、計算の返事が来なかった (固まっている / 途中で落ちた)。次の答えが来るまで立てておく。
    stalled: bool,
}

impl Drawer {
    /// 新しい入力を描く。
    ///
    /// **`done_gen` は全部描いて publish し、それを報告した後にだけ進める。** 書き出しと bounce の完了待ちは
    /// `done_gen` だけを見るので、先に進めると部分ミックスを掴み、歌えなかった理由の報告も追い越す。
    fn draw_new(&mut self, shared: &Shared, job: Arc<SynthJob>) {
        if job.entries.is_empty() && job.talk.is_empty() {
            // 旧 buffer は **retire 経由で**手放す。`store(None)` を直呼びすると arc-swap が
            // writer 側で即 drop するので、store と同時に走っていた `process()` の Guard が
            // 最後の所有者になり、audio thread 上で数十 MB の解放が起きる (r.md #75)。
            clear_published(&shared.result, &shared.rt_epoch);
            self.mem.clear();
            self.report_end(shared, None);
            shared.done_gen.store(job.generation, Ordering::SeqCst);
            return;
        }
        let abandoned = || shared.queue().abandons(false);
        let drawn = Engine::identify(&shared.link, &abandoned).and_then(|engine| {
            let rejected = self.draw(shared, &job, &engine, false)?;
            Ok((rejected, engine.confirmed()))
        });
        match drawn {
            Ok((rejected, confirmed)) => {
                self.report_end(shared, rejected);
                shared.done_gen.store(job.generation, Ordering::SeqCst);
                if !confirmed {
                    shared.recheck_later(job);
                }
            }
            Err(Unfinished::Abandoned) => shared.put_back(job, Duration::ZERO),
            Err(Unfinished::Unreachable(e)) => {
                tracing::warn!(error = %format!("{e:#}"), "VoicevoxBuiltin: エンジンに届かない。少し待って描き直す");
                let failure = VocalSynthFailure::Unreachable;
                self.report(shared, VocalSynthProgress { busy: true, failure, ..self.last.clone() });
                shared.put_back(job, RETRY_INTERVAL);
            }
        }
    }

    /// 最後に応答したエンジンの版で描いた歌を、いまのエンジンで確かめる。違う版なら描き直す。
    /// 描き終えるまで `unverified` は残す (途中で止められても、後でまた確かめる)。
    fn recheck(&mut self, shared: &Shared, job: &Arc<SynthJob>) {
        let abandoned = || shared.queue().abandons(true);
        let engine = match Engine::identify(&shared.link, &abandoned) {
            Ok(engine) if engine.confirmed() => engine,
            // まだ立ち上がっていない。歌は鳴っているので、何も報告しない。
            _ => return shared.recheck_later(Arc::clone(job)),
        };
        if shared.playing().is_none_or(|p| p.engine == *engine.info()) {
            shared.queue().unverified = None;
            return;
        }
        tracing::info!(now = ?engine.info().version, "VoicevoxBuiltin: エンジンの版が違うので歌を描き直す");
        match self.draw(shared, job, &engine, true) {
            Ok(rejected) => {
                shared.queue().unverified = None;
                self.report_end(shared, rejected);
            }
            Err(e) => {
                tracing::warn!(error = %e, "VoicevoxBuiltin: 描き直しを途中でやめた");
                shared.recheck_later(Arc::clone(job));
                self.report_end(shared, None);
            }
        }
    }

    /// `job` を `engine` で描いて鳴らす。戻り値は、エンジンに断られた最初の理由。
    ///
    /// `redraw` = 鳴っている歌の描き直し。断られた箇所があれば差し替えない (前の版で歌えていた声が消える)。
    fn draw(
        &mut self,
        shared: &Shared,
        job: &SynthJob,
        engine: &Engine,
        redraw: bool,
    ) -> Result<Option<String>, Unfinished> {
        let hint = f64::from_bits(shared.priority_beats.load(Ordering::SeqCst));
        let rt_epoch = Arc::clone(&shared.rt_epoch);
        let mut renderer = PhraseRenderer::new(engine, job, hint.is_finite().then_some(hint), rt_epoch);
        let live = renderer.live_keys();
        self.mem.retain(|key, _| live.contains(key));

        let missing = renderer.place_cached(&mut self.mem)?;
        let playing = shared.playing();
        let piecemeal = playing.as_ref().is_none_or(|p| p.engine == *engine.info());
        let mut rejected = None;
        if !missing.is_empty() {
            // 足りない分が来るまで、鳴っている歌 (ふつうは 1 つ前の編集) を残す。何も鳴っていないか、エンジンが応答せず
            // いつ来るか分からないなら、ある分だけでも鳴らす (描き直すたびに同じものは出さない)。
            let outdated = |p: Drawn| !engine.confirmed() && p != renderer.state.drawn();
            if piecemeal && playing.is_none_or(outdated) {
                renderer.state.publish_now(&shared.result);
            }
            self.report_drawing(shared, &renderer.state, engine);
            shared.wait_for_quiet(job, redraw)?;
        }
        for item in missing {
            match renderer.draw(item, &mut self.mem) {
                Ok(reason) => rejected = rejected.or(reason),
                Err(e) => {
                    if matches!(e, Unfinished::Unreachable(_)) {
                        self.stalled = engine.confirmed();
                    }
                    return Err(e);
                }
            }
            // 答えが来た = 届いている。
            self.stalled = false;
            self.report(shared, drawing(&renderer.state, VocalSynthFailure::None));
            if piecemeal {
                renderer.state.publish_if_due(&shared.result);
            }
        }
        if !(redraw && rejected.is_some()) {
            renderer.state.publish_final(&shared.result);
        }
        Ok(rejected)
    }

    /// 描き始めの報告。「接続できない」は、版に答えなかったエンジンが答えたら解く。版には答えるのに計算が届かなかったなら、
    /// 次の答えが来るまで引き継ぐ (描き直すたびに解くと数え直しになり、daw_gui がいつまでも警告を出せない)。
    /// 断られた理由は新しい入力なので引き継がない。
    fn report_drawing(&mut self, shared: &Shared, state: &PhraseRenderState, engine: &Engine) {
        let unreachable = self.last.failure == VocalSynthFailure::Unreachable
            && (self.stalled || !engine.confirmed());
        let failure =
            if unreachable { VocalSynthFailure::Unreachable } else { VocalSynthFailure::None };
        self.report(shared, drawing(state, failure));
    }

    /// 描き終えた報告。次の入力が待っている間は出さない (連続した編集の途中で表示が点滅する)。
    fn report_end(&mut self, shared: &Shared, rejected: Option<String>) {
        if shared.queue().next.is_some() {
            return;
        }
        let failure = rejected.map_or(VocalSynthFailure::None, |detail| {
            tracing::warn!(detail = %detail, "VoicevoxBuiltin: 歌えない箇所がある");
            VocalSynthFailure::Rejected { detail }
        });
        self.report(shared, VocalSynthProgress { failure, ..VocalSynthProgress::default() });
    }

    fn report(&mut self, shared: &Shared, progress: VocalSynthProgress) {
        if self.last != progress {
            self.last = progress.clone();
            (shared.report)(progress);
        }
    }
}

/// 描いている間の報告。
fn drawing(state: &PhraseRenderState, failure: VocalSynthFailure) -> VocalSynthProgress {
    VocalSynthProgress {
        busy: true,
        failure,
        pending: state.pending(),
        total: state.total(),
        pending_clips: state.pending_clips(),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::super::voicevox_fake_engine::{FakeEngine, wait_until};
    use super::*;
    use common::voicevox::OUTPUT_SAMPLE_RATE;
    use common::voicevox_cache::{CacheKind, VoiceVoxDiskCache};
    use common::voicevox_frame_query::FrameQuery;

    const BPM: f32 = 120.0;

    /// 偽のエンジンで描く合成 thread 1 つ。
    struct Bench {
        worker: SynthWorker,
        result: Arc<ArcSwapOption<SynthResult>>,
        reports: Arc<Mutex<Vec<VocalSynthProgress>>>,
    }

    impl Bench {
        fn new(fake: &FakeEngine) -> Self {
            let result: Arc<ArcSwapOption<SynthResult>> = Arc::default();
            let reports: Arc<Mutex<Vec<VocalSynthProgress>>> = Arc::default();
            let sink = Arc::clone(&reports);
            let report: StatusFn = Arc::new(move |p| sink.lock().unwrap().push(p));
            let mut worker = SynthWorker::new(fake.link(), Arc::clone(&result), Arc::default(), report);
            worker.start();
            Self { worker, result, reports }
        }

        /// 1 拍の音を 4 拍おき (= 1 音 1 フレーズ) に並べた歌を渡す。
        fn sing(&mut self, lyrics: &[&str]) {
            let note = |(i, lyric): (usize, &&str)| NoteMetadata {
                note_id: i as u32,
                clip_id: i as u32,
                start_beat: 4.0 * i as f64,
                duration_beats: 1.0,
                pitch: 60,
                velocity: 100,
                lyric: (*lyric).to_owned(),
                speaker_id: 3001,
                cell_base_beat: 0.0,
            };
            self.worker.submit(BPM, 60.0, lyrics.iter().enumerate().map(note).collect(), Vec::new());
        }

        fn done(&self) -> bool {
            let SynthProgress { target, done, .. } = self.worker.progress();
            done.upgrade().is_some_and(|d| d.load(Ordering::SeqCst) == target)
        }

        /// 各フレーズの真ん中で鳴っている音。
        fn levels(&self, phrases: usize) -> Vec<f32> {
            let Some(result) = self.result.load_full() else { return vec![0.0; phrases] }; // arch-lint: allow-arcswap-load (off-RT)
            let middle = |i: usize| ((4.0 * i as f64 + 0.5) * result.samples_per_beat) as usize;
            (0..phrases).map(|i| result.samples.get(middle(i)).copied().unwrap_or(0.0)).collect()
        }

        fn last_report(&self) -> VocalSynthProgress {
            self.reports.lock().unwrap().last().cloned().unwrap_or_default()
        }
    }

    /// 受けた計算の path (query string は除く)。
    fn endpoints(fake: &FakeEngine) -> Vec<String> {
        fake.asked().iter().map(|(path, _)| path.split('?').next().unwrap_or_default().to_owned()).collect()
    }

    const QUERY: &str = "/sing_frame_audio_query";
    const VOICE: &str = "/frame_synthesis";

    /// 完了待ちは、描き終えれば「済んだ」、描く途中で plugin が降りればすぐ「済んでいない」と返す (止まったエンジンを
    /// 待つのと同じ 60 秒を待たない)。
    #[test]
    fn the_wait_ends_when_the_voice_is_done_or_the_plugin_goes_away() {
        use common::protocol::{DeviceAddr, PluginEvent, ProjectKey};
        let wait = |bench: &Bench| {
            let (tx, rx) = std::sync::mpsc::channel();
            let device = DeviceAddr { project: ProjectKey(1), device_id: 1 };
            let emit = move |e| tx.send(e).unwrap();
            assert!(crate::plugin_instance::spawn_vocal_synth_wait(device, 7, bench.worker.progress(), emit));
            rx
        };
        let finished = |rx: std::sync::mpsc::Receiver<PluginEvent>| match rx.recv_timeout(Duration::from_secs(10)) {
            Ok(PluginEvent::VocalSynthReady { request: 7, finished, .. }) => finished,
            other => panic!("{other:?}"),
        };
        let fake = FakeEngine::start();
        let mut bench = Bench::new(&fake);
        bench.sing(&["あ"]);
        assert!(finished(wait(&bench)));
        fake.down();
        bench.sing(&["い"]);
        let rx = wait(&bench);
        drop(bench);
        assert!(!finished(rx));
    }

    /// 足りないフレーズがあっても、キャッシュにある分は鳴る。エンジンが戻れば残りも鳴る。
    #[test]
    fn cached_phrases_sound_while_the_engine_is_down() {
        let fake = FakeEngine::start();
        let mut before = Bench::new(&fake);
        before.sing(&["ら", "か"]);
        wait_until(|| before.done());
        fake.down();
        let asked = fake.asked().len();

        let mut b = Bench::new(&fake);
        b.sing(&["ら", "さ", "か"]);
        wait_until(|| b.last_report().failure == VocalSynthFailure::Unreachable);
        assert_eq!(b.levels(3), [0.25, 0.0, 0.25]);
        let report = b.last_report();
        assert_eq!((report.busy, report.pending, report.total), (true, 1, 3));
        assert_eq!(report.pending_clips, [1]);
        // 版を聞けていない間は、計算を頼まない (立ち上がったのが別の版だと、その歌を前の版の鍵で置いてしまう)。
        std::thread::sleep(4 * RETRY_INTERVAL);
        assert!(!b.done() && fake.asked().len() == asked, "{:?}", endpoints(&fake));

        fake.upgrade("a", 0.25, "");
        wait_until(|| b.done());
        assert_eq!(b.levels(3), [0.25, 0.25, 0.25]);
        assert_eq!(b.last_report(), VocalSynthProgress::default());
    }

    /// 歌えない歌詞が 1 つあっても、黙るのはそのフレーズだけ。
    #[test]
    fn a_refused_lyric_silences_only_its_phrase() {
        let fake = FakeEngine::start();
        fake.upgrade("a", 0.25, "漢");
        let mut b = Bench::new(&fake);
        b.sing(&["ら", "か", "漢", "さ", "た"]);
        wait_until(|| b.done());
        assert_eq!(b.levels(5), [0.25, 0.25, 0.0, 0.25, 0.25]);
        let failure = VocalSynthFailure::Rejected { detail: "lyricが不正です: 漢".into() };
        assert_eq!(b.last_report(), VocalSynthProgress { failure, ..VocalSynthProgress::default() });
        // 同じ楽譜を 2 度頼まない。
        let queries: Vec<String> =
            fake.asked().into_iter().filter(|(path, _)| path.starts_with(QUERY)).map(|(_, body)| body).collect();
        assert_eq!(queries.iter().collect::<std::collections::HashSet<_>>().len(), queries.len());
    }

    /// 前のエンジンで描いた歌が鳴っている間に、別の版で描き直す: 全部描けてから差し替える。
    #[test]
    fn another_engine_replaces_the_song_all_at_once() {
        let fake = FakeEngine::start();
        let mut b = Bench::new(&fake);
        b.sing(&["ら", "か"]);
        wait_until(|| b.done());
        fake.upgrade("b", 0.5, "");
        let asked = fake.asked().len();
        // クエリと 1 つめの声までは答える。
        fake.answer_only(2);
        b.sing(&["ら", "か", "さ"]);
        fake.wait_until_asked(asked + 3);
        assert_eq!(b.levels(2), [0.25, 0.25]);
        fake.release();
        wait_until(|| b.done());
        assert_eq!(b.levels(3), [0.5, 0.5, 0.5]);
    }

    /// 前のエンジンの版で鳴らし始めた歌は、応答が来たら描き直す。新しい版が歌えない箇所があれば、いまの歌を残す。
    #[test]
    fn a_song_from_the_cache_is_redrawn_by_the_answering_engine() {
        for (refused, want) in [("", [0.5, 0.5]), ("か", [0.25, 0.25])] {
            let fake = FakeEngine::start();
            let mut before = Bench::new(&fake);
            before.sing(&["ら", "か"]);
            wait_until(|| before.done());
            fake.down();
            let mut b = Bench::new(&fake);
            b.sing(&["ら", "か"]);
            wait_until(|| b.done());
            assert_eq!(b.levels(2), [0.25, 0.25]);
            let asked = fake.asked().len();
            // 書き出しの間は、読まれている buffer を差し替えない。
            b.worker.set_offline(true);
            fake.upgrade("b", 0.5, refused);
            std::thread::sleep(4 * RECHECK_INTERVAL);
            assert_eq!(fake.asked().len(), asked);
            b.worker.set_offline(false);
            wait_until(|| b.worker.shared.queue().unverified.is_none());
            assert_eq!(b.levels(2), want, "断る歌詞 {refused:?}");
            let refused_now = matches!(b.last_report().failure, VocalSynthFailure::Rejected { .. });
            assert!(!b.last_report().busy && refused_now != refused.is_empty());
        }
    }

    /// 新しい入力が来たら、順番待ちも返事待ちもやめて、そちらを描く。
    #[test]
    fn a_newer_input_leaves_the_line() {
        let fake = FakeEngine::start();
        fake.answer_only(0);
        let (mut first, mut second) = (Bench::new(&fake), Bench::new(&fake));
        first.sing(&["ら"]);
        fake.wait_until_asked(1);
        second.sing(&["か"]);
        std::thread::sleep(2 * QUIET_BEFORE_ASKING);
        second.sing(&["さ"]);
        std::thread::sleep(2 * QUIET_BEFORE_ASKING);
        fake.release();
        wait_until(|| first.done() && second.done());
        let asked = fake.asked();
        assert!(asked.iter().all(|(_, body)| !body.contains("か")), "要らなくなった楽譜を頼んだ");
        assert_eq!(asked.len(), 4, "{:?}", endpoints(&fake));
    }

    /// 続けて来る入力は、落ち着いた最後の 1 つだけ頼む。
    #[test]
    fn inputs_in_quick_succession_ask_once() {
        let fake = FakeEngine::start();
        let mut b = Bench::new(&fake);
        for lyric in ["ら", "か", "さ"] {
            b.sing(&[lyric]);
            std::thread::sleep(QUIET_BEFORE_ASKING / 4);
        }
        wait_until(|| b.done());
        let asked = fake.asked();
        assert_eq!(asked.len(), 2, "{:?}", endpoints(&fake));
        assert!(asked[0].1.contains("さ"));
    }

    /// 止めて起こし直しても、続きから描く。その間に「描き終えた」と報告しない。
    #[test]
    fn a_restart_carries_the_work_on() {
        let fake = FakeEngine::start();
        fake.answer_only(0);
        let mut b = Bench::new(&fake);
        b.sing(&["ら"]);
        fake.wait_until_asked(1);
        b.worker.stop();
        assert!(b.last_report().busy && !b.done());
        fake.release();
        b.worker.start();
        wait_until(|| b.done());
        assert_eq!(b.levels(1), [0.25]);
        // 止める前に頼んだクエリの答えを使う。
        assert_eq!(endpoints(&fake), [QUERY, VOICE]);
        assert!(!b.last_report().busy);
    }

    /// 版には答えるのに計算の返事が来ないエンジンは、次の答えが来るまで「接続できない」のまま。描き直しや編集のたびに
    /// 解くと数え直しになり、daw_gui がいつまでも警告を出せない。
    #[test]
    fn a_stalled_engine_stays_unreachable_until_it_answers() {
        let fake = FakeEngine::start();
        fake.break_off(true);
        let mut b = Bench::new(&fake);
        let unreachable = |p: &VocalSynthProgress| p.failure == VocalSynthFailure::Unreachable;
        b.sing(&["ら", "か"]);
        wait_until(|| unreachable(&b.last_report()));
        let (asked, told) = (fake.asked().len(), b.reports.lock().unwrap().len());
        fake.wait_until_asked(asked + 2);
        // 今度は切られもせず待たされ、その間に編集する。
        let asked = fake.asked().len();
        fake.answer_only(0);
        fake.wait_until_asked(asked + 1);
        b.sing(&["ら", "か", "さ"]);
        wait_until(|| b.last_report().total == 3);
        let since = |told: usize| b.reports.lock().unwrap()[told..].to_vec();
        assert!(since(told).iter().all(unreachable), "{:?}", since(told));
        let told = b.reports.lock().unwrap().len();
        fake.break_off(false);
        fake.release();
        wait_until(|| b.done());
        // 1 つめの声が届いたところで解ける。
        assert!(since(told).iter().any(|p| p.pending == 2 && !unreachable(p)), "{:?}", since(told));
    }

    /// 声と同じ鍵に、その声を作ったクエリがある (口パクが読む)。
    #[test]
    fn the_query_is_kept_beside_the_voice() {
        let fake = FakeEngine::start();
        let mut b = Bench::new(&fake);
        b.sing(&["ら"]);
        wait_until(|| b.done());
        let dir = fake.dirs().voicevox_cache_dir();
        let cache = VoiceVoxDiskCache::at(&dir);
        let voices: HashMap<String, u64> = std::fs::read_dir(&dir)
            .expect("cache")
            .flatten()
            .filter(|f| f.path().extension().is_some_and(|e| e == "wav"))
            .map(|f| (f.path().file_stem().unwrap().to_str().unwrap().to_owned(), f.metadata().unwrap().len()))
            .collect();
        assert_eq!(voices.len(), 1);
        for (stem, bytes) in voices {
            let key = u64::from_str_radix(&stem, 16).expect("key");
            let query = cache.load(key, CacheKind::Json, FrameQuery::parse).expect("声を作ったクエリ");
            let samples = query.frames() as f64 * f64::from(OUTPUT_SAMPLE_RATE) / 93.75;
            assert_eq!(bytes, 44 + 2 * samples as u64);
        }
    }
}
