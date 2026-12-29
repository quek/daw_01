//! プラグインのファイルを、使い捨ての子プロセスで 1 つずつ読む。
//!
//! 読むだけで落ちるプラグインや、戻ってこないプラグインがある。`--scan-plugins` は自分では読まず、`--scan-files` で起こした子に
//! ファイルの並びを渡す。子は 1 つ読むごとに答えるので、子が落ちるか [`LIMIT`] を過ぎれば、どのファイルのせいかが分かる。その
//! ファイルを飛ばして、続きから起こし直す。

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use common::child_group;
use common::plugin_db::PluginEntry;
use common::plugin_format::PluginFormat;
use common::unreadable_plugin::ScanProblem;

/// 子の起動の引数。
pub(crate) const MODE: &str = "--scan-files";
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

type Outcome = Result<Vec<PluginEntry>, ScanProblem>;

/// 全部読む。返すのは渡した順。
pub(crate) fn read_all(files: Vec<Candidate>, limit: Duration) -> Result<Vec<(Candidate, Outcome)>> {
    let mut left = VecDeque::from(files);
    let mut out = Vec::with_capacity(left.len());
    while !left.is_empty() {
        let mut child = Reader::start(&left)?;
        let mut answered = false;
        while !left.is_empty() {
            let outcome = child.next(limit);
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
    lines: mpsc::Receiver<String>,
}

impl Reader {
    fn start(files: &VecDeque<Candidate>) -> Result<Self> {
        let parent = libc::pid_t::try_from(std::process::id()).context("pid")?;
        // SAFETY: 局所の sigset_t を空にするだけ。
        let empty = unsafe {
            let mut set: libc::sigset_t = std::mem::zeroed();
            libc::sigemptyset(&raw mut set);
            set
        };
        let mut command = Command::new(std::env::current_exe().context("current_exe")?);
        command.arg(MODE).stdin(Stdio::piped()).stdout(Stdio::piped());
        // SAFETY: async-signal-safe な呼び出しだけ。このスレッドは子より長く生きる ([`read_all`] の中で落とす)。
        unsafe { command.pre_exec(move || child_group::enter(parent, &empty)) };
        let mut child = command.spawn().context("failed to start the scan worker")?;
        let (tx, rx) = mpsc::channel();
        if let Some(stdout) = child.stdout.take() {
            std::thread::spawn(move || forward_answers(stdout, &tx));
        }
        if let Some(mut stdin) = child.stdin.take() {
            // 子がもう死んでいれば届かない。それは `next` で分かる。
            let files: Vec<_> = files.iter().map(|c| (c.format, &c.path, &c.file)).collect();
            let _ = stdin.write_all(&serde_json::to_vec(&files)?);
        }
        Ok(Self { child, lines: rx })
    }

    /// 次のファイルの答え。
    fn next(&mut self, limit: Duration) -> Outcome {
        const POLL: Duration = Duration::from_millis(20);
        let deadline = Instant::now() + limit;
        loop {
            // 終わったかを先に見る: 終わる前に書いた分は、もうパイプにある。
            let exited = child_group::has_exited(&self.child).unwrap_or(true);
            match self.lines.recv_timeout(if exited { DRAIN } else { POLL }) {
                Ok(line) => return serde_json::from_str(&line).unwrap_or_else(|e| Err(ScanProblem::Failed(e.to_string()))),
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

fn forward_answers(stdout: ChildStdout, tx: &mpsc::Sender<String>) {
    let mut lines = BufReader::new(stdout);
    let mut line = Vec::new();
    while matches!(lines.read_until(b'\n', &mut line), Ok(1..)) {
        if let Some(answer) = String::from_utf8_lossy(&line).strip_prefix(MARK)
            && tx.send(answer.to_owned()).is_err()
        {
            break;
        }
        line.clear();
    }
}

/// 子の側 ([`MODE`]): stdin のファイルを順に読み、1 つごとに答える。
pub(crate) fn run() -> Result<()> {
    let mut files = String::new();
    std::io::stdin().read_to_string(&mut files)?;
    let files: Vec<(PluginFormat, PathBuf, PathBuf)> = serde_json::from_str(&files)?;
    for (format, path, file) in files {
        let file = Candidate { format, path, file };
        let read = std::panic::catch_unwind(|| crate::plugin_scan::read_file(&file));
        let outcome: Outcome = match read {
            Ok(Ok(entries)) => Ok(entries),
            Ok(Err(e)) => Err(ScanProblem::Failed(format!("{e:#}"))),
            Err(_) => Err(ScanProblem::Failed("panic".into())),
        };
        // プラグインが改行で終わらない物を書いていても、行の頭から始める。
        let mut stdout = std::io::stdout().lock();
        writeln!(stdout, "\n{MARK}{}", serde_json::to_string(&outcome)?)?;
        stdout.flush()?;
    }
    Ok(())
}
