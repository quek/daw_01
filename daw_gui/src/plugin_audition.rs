//! プラグインのプリセットを鳴らした WAV を、別のプロセス (`daw_plugin_host::audition`) に作らせる (ブラウザの試聴)。
//!
//! プロセスは初めて頼んだときに起こし、しばらく頼みが無ければ終える。落ちたら次の頼みで起こし直す。頼みが溜まったら、いちばん
//! 新しい 1 つだけを作る (ほかは、もう選ばれていない)。
//!
//! 別のプラグインのプリセットを選び直したのに、前のプラグインがまだ読み込んでいれば、待たずに新しいプロセスで作る。前のプロセスは殺さず
//! 裏で終わらせる ([`leave`]): 初回の準備でファイルを書いている途中かもしれない。

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak, mpsc};
use std::time::{Duration, Instant};

use common::child_group;
use common::plugin_preset::{AUDITION_MARK, AuditionDone, AuditionError, AuditionRequest};

use crate::dispatcher::JobDispatcher;

/// 1 つの音を待つ長さ。初めて読み込むときに準備の長いプラグインがある。
const LIMIT: Duration = Duration::from_secs(60);
/// 別のプラグインの頼みが待っているときに、いまの頼みを待つ長さと、裏で終わるのを待っているプロセスの数の上限。
const OVERTAKE: Duration = Duration::from_millis(700);
const MAX_LEFT: usize = 2;
/// 頼みが無いまま、読み込んだプラグインを残しておく長さ。
const IDLE: Duration = Duration::from_secs(120);
/// プラグインが自分で畳み終わるのを待つ長さ (`shutdown::DRAIN_TIMEOUT` より短く)。
const CLOSING: Duration = Duration::from_secs(3);
const POLL: Duration = Duration::from_millis(20);

#[derive(Debug)]
pub struct Auditioner {
    /// 閉じると、プロセスも終わる。
    requests: Option<mpsc::Sender<AuditionRequest>>,
    /// プロセスを待っているスレッドが持つ。
    closing: Weak<AtomicBool>,
}

impl Auditioner {
    pub fn start(job: Arc<dyn JobDispatcher>, done: impl Fn(AuditionDone) + Send + 'static) -> Self {
        let (tx, rx) = mpsc::channel();
        let closing = Arc::new(AtomicBool::new(false));
        let this = Self { requests: Some(tx), closing: Arc::downgrade(&closing) };
        std::thread::spawn(move || Worker { rx, job, host: None, closing }.serve(&done));
        this
    }

    pub fn ask(&self, request: AuditionRequest) {
        if let Some(tx) = &self.requests {
            let _ = tx.send(request);
        }
    }

    /// 以後は頼めない。プラグインを畳み始める。
    pub fn close(&mut self) {
        self.requests = None;
        if let Some(closing) = self.closing.upgrade() {
            closing.store(true, Ordering::Release);
        }
    }

    /// [`Self::close`] の後: プロセスが全部終わったか。
    #[must_use]
    pub fn has_closed(&self) -> bool {
        self.closing.strong_count() == 0
    }
}

/// 1 つの頼みの行方。
enum Outcome {
    Done(Result<(), AuditionError>),
    /// 新しい頼みに譲った。
    Overtaken(AuditionRequest),
    Closed,
}

struct Worker {
    rx: mpsc::Receiver<AuditionRequest>,
    job: Arc<dyn JobDispatcher>,
    host: Option<Host>,
    closing: Arc<AtomicBool>,
}

impl Worker {
    fn serve(mut self, done: &impl Fn(AuditionDone)) {
        let mut next = None;
        loop {
            let request = match next.take().map_or_else(|| self.rx.recv_timeout(IDLE), Ok) {
                Ok(request) => self.rx.try_iter().last().unwrap_or(request),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    self.host = None;
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            };
            // 前の頼みで、もうできているかもしれない。
            let outcome = if request.out.exists() { Outcome::Done(Ok(())) } else { self.make(&request) };
            match outcome {
                Outcome::Done(made) => {
                    let error = made.err();
                    if let Some(e) = &error {
                        tracing::warn!(error = ?e, plugin = %request.plugin_id, addr = ?request.addr, "preset could not be auditioned");
                    }
                    done(AuditionDone { request: request.request, error });
                }
                Outcome::Overtaken(newer) => next = Some(newer),
                Outcome::Closed => return,
            }
        }
    }

    fn make(&mut self, request: &AuditionRequest) -> Outcome {
        let mut newer: Option<AuditionRequest> = None;
        loop {
            let mut host = match self.host.take().map_or_else(|| Host::start(&*self.job), Ok) {
                Ok(host) => host,
                Err(e) => return Outcome::Done(Err(AuditionError::Failed(format!("{e:#}")))),
            };
            host.ask(request);
            let result = loop {
                if let Some(result) = host.answer(request.request) {
                    break result;
                }
                match self.rx.try_recv() {
                    Ok(request) => newer = Some(request),
                    Err(mpsc::TryRecvError::Empty) => {}
                    Err(mpsc::TryRecvError::Disconnected) => return Outcome::Closed,
                }
                // 同じプラグインの新しい頼みは、同じプロセスが続けて作る (無音の音を待っていれば、そこでやめる)。
                if let Some(newer) = newer.take_if(|n| n.path == request.path) {
                    self.host = Some(host);
                    return Outcome::Overtaken(newer);
                }
                if host.waited() >= OVERTAKE
                    && Arc::strong_count(&self.closing) <= MAX_LEFT
                    && let Some(newer) = newer.take()
                {
                    leave(host, Arc::clone(&self.closing));
                    return Outcome::Overtaken(newer);
                }
            };
            let gone = matches!(result, Err(AuditionError::Crashed | AuditionError::Hung));
            let retry = result == Err(AuditionError::Crashed) && host.asked > 1;
            if !gone {
                self.host = Some(host);
            }
            // 前に鳴らしたプラグインの残り物のせいで落ちたのかもしれない。新しいプロセスで 1 度だけやり直して決める。
            if !retry {
                return newer.map_or(Outcome::Done(result), Outcome::Overtaken);
            }
        }
    }
}

/// まだ働いている `host` を、自分で終わるまで裏で待つ。アプリの終了が始まったら、長くは待たない。
fn leave(mut host: Host, closing: Arc<AtomicBool>) {
    std::thread::spawn(move || {
        host.stdin = None;
        while !host.has_exited() && host.waited() < LIMIT && !closing.load(Ordering::Acquire) {
            std::thread::sleep(POLL);
        }
        drop(host);
    });
}

/// 起こしたプロセス。落とすと終える。
struct Host {
    child: Child,
    stdin: Option<ChildStdin>,
    answers: mpsc::Receiver<AuditionDone>,
    /// 頼んだ回数。
    asked: usize,
    /// 答えを待ち始めたとき (待っていなければ `None`)。
    since: Option<Instant>,
}

impl Host {
    fn start(job: &dyn JobDispatcher) -> anyhow::Result<Self> {
        let mut child = crate::subprocess::spawn_audition(job)?;
        let (tx, answers) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || forward_answers(stdout, &tx));
        }
        Ok(Self { stdin: child.stdin.take(), child, answers, asked: 0, since: None })
    }

    fn ask(&mut self, request: &AuditionRequest) {
        self.asked += 1;
        self.since.get_or_insert_with(Instant::now);
        // もう落ちていれば届かない。それは [`Self::answer`] で分かる。
        if let (Some(stdin), Ok(line)) = (&mut self.stdin, serde_json::to_string(request)) {
            let _ = stdin.write_all(format!("{line}\n").as_bytes());
        }
    }

    fn waited(&self) -> Duration {
        self.since.map_or(Duration::ZERO, |since| since.elapsed())
    }

    fn has_exited(&self) -> bool {
        child_group::has_exited(&self.child).unwrap_or(true)
    }

    /// `request` の答え。少しだけ待って、まだなら `None`。
    fn answer(&mut self, request: u64) -> Option<Result<(), AuditionError>> {
        // 終わったかを先に見る: 終わる前に書いた答えは、もうパイプにある。
        let exited = self.has_exited();
        match self.answers.recv_timeout(if exited { DRAIN } else { POLL }) {
            Ok(done) if done.request == request => {
                self.since = None;
                return Some(done.error.map_or(Ok(()), Err));
            }
            // 譲る前の頼みの答え。
            Ok(_) => self.since = Some(Instant::now()),
            Err(_) if exited => return Some(Err(AuditionError::Crashed)),
            // プロセスはまだ居るのに、答えの口だけ閉じた。
            Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        (self.waited() >= LIMIT).then_some(Err(AuditionError::Hung))
    }
}

/// 終わったプロセスが書いた分を受け取り切るのを待つ長さ。
const DRAIN: Duration = Duration::from_millis(300);

impl Drop for Host {
    /// 頼みの口を閉じると、プラグインを畳んで自分で終わる (設定のファイルを書いている途中で切らない)。終わらなければ、プラグインが
    /// 起こした子孫ごと殺す。
    fn drop(&mut self) {
        self.stdin = None;
        let deadline = Instant::now() + CLOSING;
        while !self.has_exited() && Instant::now() < deadline {
            std::thread::sleep(POLL);
        }
        child_group::kill_with_descendants(&mut self.child);
    }
}

fn forward_answers(stdout: ChildStdout, tx: &mpsc::Sender<AuditionDone>) {
    let mut lines = BufReader::new(stdout);
    let mut line = Vec::new();
    while matches!(lines.read_until(b'\n', &mut line), Ok(1..)) {
        let done = String::from_utf8_lossy(&line).strip_prefix(AUDITION_MARK).and_then(|json| serde_json::from_str(json).ok());
        if let Some(done) = done
            && tx.send(done).is_err()
        {
            break;
        }
        line.clear();
    }
}
