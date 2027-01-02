//! プラグインのファイルを、使い捨ての子プロセスで 1 つずつ読む。
//!
//! 読むだけで落ちるプラグインや、戻ってこないプラグインがある。`--scan-plugins` は自分では読まず、`--scan-files` で起こした子に
//! ファイルの並びを渡す。子は 1 つ読むごとに答えるので、子が落ちるか [`LIMIT`] を過ぎれば、どのファイルのせいかが分かる。その
//! ファイルを飛ばして、続きから起こし直す。
//!
//! 子は自分の process group の主なので、親が片付ける間もなく死ぬと、プラグインが起こした孫が残る。子は、親だけが書き口を持つ
//! stdin が閉じたら、自分の group ごと終わる ([`end_with_parent`])。

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use common::child_group;
use common::plugin_format::PluginFormat;
use common::unreadable_plugin::ScanProblem;
use serde::Serialize;
use serde::de::DeserializeOwned;

/// 子の起動の引数 (プラグインの列挙 / プリセットの列挙)。
pub(crate) const MODE: &str = "--scan-files";
pub(crate) const PRESET_MODE: &str = "--scan-preset-files";
/// 1 つのファイルを読むのを待つ長さ。
pub(crate) const LIMIT: Duration = Duration::from_secs(15);
/// 子の答えの行の印。プラグインが stdout に書いた物と見分ける。
const MARK: &str = "daw01-scan ";

/// 読むファイル 1 つ。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Candidate {
    pub format: PluginFormat,
    /// `.clap` / `.vst3` のパス。
    pub path: PathBuf,
    /// 読み込むファイル (VST3 の bundle では中の DSO)。
    pub file: PathBuf,
}

type Outcome<T> = Result<Vec<T>, ScanProblem>;

/// 全部、`mode` の子に読ませる。返すのは渡した順。
pub(crate) fn read_all<T: DeserializeOwned>(mode: &str, files: Vec<Candidate>, limit: Duration) -> Result<Vec<(Candidate, Outcome<T>)>> {
    let mut left = VecDeque::from(files);
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let mut child = Reader::start(mode, &left)?;
        let mut answered = false;
        while !left.is_empty() {
            let outcome = child.next::<T>(limit);
            if answered && matches!(outcome, Err(ScanProblem::Crashed | ScanProblem::Hung)) {
                // 前に読んだプラグインの残り物のせいかもしれない。新しい子で読み直して決める。
                break;
            }
            answered = matches!(outcome, Ok(_) | Err(ScanProblem::Failed(_)));
            out.extend(left.pop_front().map(|file| (file, outcome)));
            if !answered {
                break;
            }
        }
    }
    Ok(out)
}

/// 子プロセス 1 つ。落とすと、プラグインが起こした子孫ごと殺す。
struct Reader {
    child: Child,
    /// 開いている間、子は続ける。
    _alive: Option<ChildStdin>,
    /// 何番目のファイルの答えかと、その中身。
    answers: mpsc::Receiver<(usize, String)>,
    /// 次に答える番のファイル。
    turn: usize,
}

impl Reader {
    fn start(mode: &str, files: &VecDeque<Candidate>) -> Result<Self> {
        let parent = libc::pid_t::try_from(std::process::id()).context("pid")?;
        // SAFETY: 局所の sigset_t を空にするだけ。
        let empty = unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            set
        };
        let mut command = Command::new(std::env::current_exe().context("current_exe")?);
        command.arg(mode).stdin(Stdio::piped()).stdout(Stdio::piped());
        // SAFETY: async-signal-safe な呼び出しだけ。このスレッドは子より長く生きる ([`read_all`] の中で落とす)。
        unsafe { command.pre_exec(move || child_group::enter(parent, &empty)) };
        let mut child = command.spawn().context("failed to start the scan worker")?;
        let (tx, rx) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || forward_answers(stdout, &tx));
        }
        let mut stdin = child.stdin.take();
        if let Some(stdin) = &mut stdin {
            // 子がもう死んでいれば届かない。それは `next` で分かる。
            let files: Vec<_> = files.iter().map(|c| (c.format, &c.path, &c.file)).collect();
            let _ = stdin.write_all(format!("{}\n", serde_json::to_string(&files)?).as_bytes());
        }
        Ok(Self { child, _alive: stdin, answers: rx, turn: 0 })
    }

    /// 次のファイルの答え。
    fn next<T: DeserializeOwned>(&mut self, limit: Duration) -> Outcome<T> {
        const POLL: Duration = Duration::from_millis(20);
        let deadline = Instant::now() + limit;
        loop {
            // 終わったかを先に見る: 終わる前に書いた分は、もうパイプにある。
            let exited = child_group::has_exited(&self.child).unwrap_or(true);
            match self.answers.recv_timeout(if exited { DRAIN } else { POLL }) {
                Ok((turn, answer)) if turn == self.turn => {
                    self.turn += 1;
                    return serde_json::from_str(&answer).unwrap_or_else(|e| Err(ScanProblem::Failed(e.to_string())));
                }
                // このファイルの答えが、プラグインの書いた物に紛れて失われた。
                Ok(_) => return Err(ScanProblem::Crashed),
                Err(_) if exited => return Err(ScanProblem::Crashed),
                Err(mpsc::RecvTimeoutError::Disconnected) => std::thread::sleep(POLL),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if Instant::now() >= deadline {
                return Err(ScanProblem::Hung);
            }
        }
    }
}

/// 終わった子が書いた分を受け取り切るのを待つ長さ。
const DRAIN: Duration = Duration::from_millis(300);

impl Drop for Reader {
    fn drop(&mut self) {
        child_group::kill_with_descendants(&mut self.child);
    }
}

fn forward_answers(stdout: ChildStdout, tx: &mpsc::Sender<(usize, String)>) {
    let mut lines = BufReader::new(stdout);
    let mut line = Vec::new();
    while matches!(lines.read_until(b'\n', &mut line), Ok(1..)) {
        if let Some((turn, answer)) = String::from_utf8_lossy(&line).strip_prefix(MARK).and_then(|rest| rest.split_once(' '))
            && let Ok(turn) = turn.parse()
            && tx.send((turn, answer.to_owned())).is_err()
        {
            break;
        }
        line.clear();
    }
}

/// 使い捨てのプロセスは、プラグインが落ちても core を残さず、すぐ終わる。systemd-coredump が書き終えるのを待つと、混んだときは
/// 「落ちた」が「固まった」に見える。
///
/// `RLIMIT_CORE` は、`core_pattern` がパイプか socket だと無視される (kernel の `fs/coredump.c`)。dumpable でなければ、どの形でも
/// 始まらない。その代わり、ほかのプロセスからは `/proc/<pid>/cwd` などが読めなくなる。exec すると戻るので、プラグインが起こした
/// 物のために `RLIMIT_CORE` も 0 にする (systemd-coredump は見て、残さない)。
pub(crate) fn leave_no_core() -> Result<()> {
    let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    // SAFETY: 引数は定数と、局所の構造体。
    unsafe {
        anyhow::ensure!(libc::setrlimit(libc::RLIMIT_CORE, &raw const none) == 0, "setrlimit");
        anyhow::ensure!(libc::prctl(libc::PR_SET_DUMPABLE, 0) == 0, "prctl");
    }
    Ok(())
}

/// 親とのパイプを stdin から移す。プラグインが stdin を読んでも、触れないように。
pub(crate) fn take_stdin() -> Result<BufReader<File>> {
    let parent = BufReader::new(File::from(std::io::stdin().as_fd().try_clone_to_owned()?));
    let nothing = File::open("/dev/null")?;
    // SAFETY: 開いている fd を 0 番へ写すだけ。
    anyhow::ensure!(unsafe { libc::dup2(std::os::fd::AsRawFd::as_raw_fd(&nothing), 0) } == 0, "dup2");
    Ok(parent)
}

/// 子の側 ([`MODE`]): 読むファイルを受け取り、以後は親が居なくなれば終わるようにする。`main` のスレッドで呼ぶ。
pub(crate) fn receive_files() -> Result<Vec<Candidate>> {
    let mut parent = take_stdin()?;
    let mut files = String::new();
    parent.read_line(&mut files)?;
    end_with_parent(parent)?;
    let files: Vec<(PluginFormat, PathBuf, PathBuf)> = serde_json::from_str(&files)?;
    Ok(files.into_iter().map(|(format, path, file)| Candidate { format, path, file }).collect())
}

/// 親が死ぬか、この子を手放したら、プラグインが起こした子孫ごと終わる。
fn end_with_parent(mut parent: impl Read + Send + 'static) -> Result<()> {
    std::thread::Builder::new().name("parent-watch".into()).spawn(move || {
        while matches!(parent.read(&mut [0; 64]), Ok(1..)) {}
        // SAFETY: signal を送るだけ。`child_group::enter` を通っていなければ、group は起こした側の物なので触らない。
        unsafe {
            if libc::getpgrp() == libc::getpid() {
                libc::kill(0, libc::SIGKILL);
            }
        }
    })?;
    // 親の死で SIGKILL が来ると ([`child_group::enter`])、上の片付けより先に、この子だけが死ぬ。設定したのは exec したスレッド。
    // SAFETY: 引数は定数。
    anyhow::ensure!(unsafe { libc::prctl(libc::PR_SET_PDEATHSIG, 0) } == 0, "prctl");
    Ok(())
}

/// 子の側: 順に `read` で読み、1 つごとに答える。
pub(crate) fn run<T: Serialize>(files: Vec<Candidate>, read: fn(&Candidate) -> Result<Vec<T>>) -> Result<()> {
    for (turn, file) in files.into_iter().enumerate() {
        let read = std::panic::catch_unwind(|| read(&file));
        let outcome: Outcome<T> = match read {
            Ok(Ok(entries)) => Ok(entries),
            Ok(Err(e)) => Err(ScanProblem::Failed(format!("{e:#}"))),
            Err(_) => Err(ScanProblem::Failed("panic".into())),
        };
        // プラグインが改行で終わらない物を書いていても、行の頭から始める。ほかのスレッドが間に書かないように、1 度に書く。
        let answer = format!("\n{MARK}{turn} {}\n", serde_json::to_string(&outcome)?);
        let mut stdout = std::io::stdout().lock();
        stdout.write_all(answer.as_bytes())?;
        stdout.flush()?;
    }
    Ok(())
}
