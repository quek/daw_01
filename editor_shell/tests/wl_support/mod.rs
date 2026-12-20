//! `make test-wayland` の検査の共通部品 (editor_shell と daw_plugin_host の検査が `#[path]` で読む)。
//! 検査は `scripts/wl_headless.sh` の私設 sway headless の中で回る前提 (`scripts/test_wayland.sh`)。
#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

/// 私設の sway headless の中でなければ落とす (skip で緑にしない)。
pub fn require_headless() {
    let wl = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    assert!(
        wl.starts_with('/')
            && std::env::var_os("SWAYSOCK").is_some()
            && std::env::var_os("WL_HEADLESS_DIR").is_some(),
        "私設の sway headless の外で回っている (make test-wayland から回す)。WAYLAND_DISPLAY={wl:?}"
    );
}

/// `cond` が Some を返すまで最大 `timeout` 待つ。
pub fn wait_for<T>(timeout: Duration, mut cond: impl FnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + timeout;
    loop {
        if let Some(v) = cond() {
            return Some(v);
        }
        if Instant::now() > end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// sway の窓の木 (swaymsg -t get_tree)。
pub fn sway_tree() -> serde_json::Value {
    let out = Command::new("swaymsg")
        .args(["-r", "-t", "get_tree"])
        .output()
        .expect("swaymsg");
    serde_json::from_slice(&out.stdout).expect("swaymsg の JSON")
}

/// 木から条件に合う view (nodes と floating_nodes を辿る) を集める。
pub fn find_views(
    tree: &serde_json::Value,
    pred: &dyn Fn(&serde_json::Value) -> bool,
) -> Vec<serde_json::Value> {
    let mut out = Vec::new();
    let mut stack = vec![tree];
    while let Some(n) = stack.pop() {
        if n.get("pid").is_some() && pred(n) {
            out.push(n.clone());
        }
        for key in ["nodes", "floating_nodes"] {
            if let Some(children) = n.get(key).and_then(|c| c.as_array()) {
                stack.extend(children.iter());
            }
        }
    }
    out
}

/// title が一致する view を待つ。
pub fn wait_view_titled(title: &str, timeout: Duration) -> serde_json::Value {
    wait_for(timeout, || {
        find_views(&sway_tree(), &|n| n["name"] == title).pop()
    })
    .unwrap_or_else(|| panic!("title={title:?} の view が出ない: {}", sway_tree()))
}

/// view の画面上の矩形 (x, y, w, h)。
pub fn rect(view: &serde_json::Value) -> (i64, i64, i64, i64) {
    let r = &view["rect"];
    (
        r["x"].as_i64().unwrap(),
        r["y"].as_i64().unwrap(),
        r["width"].as_i64().unwrap(),
        r["height"].as_i64().unwrap(),
    )
}

/// 画面の 1 px (grim の PPM)。
pub fn pixel(x: i64, y: i64) -> [u8; 3] {
    let out = Command::new("grim")
        .args(["-t", "ppm", "-g", &format!("{x},{y} 1x1"), "-"])
        .output()
        .expect("grim");
    assert!(
        out.status.success(),
        "grim が失敗: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let px = &out.stdout[out.stdout.len() - 3..];
    [px[0], px[1], px[2]]
}

/// 0xRRGGBB を [r, g, b] に。
pub fn rgb(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

/// 画面を PNG で WL_HEADLESS_DIR の外 (CARGO_TARGET_TMPDIR) に残す (失敗の調査と目視の sign-off 用)。
pub fn screenshot(name: &str) -> std::path::PathBuf {
    let dir = std::path::PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("wayland");
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join(format!("{name}.png"));
    let _ = Command::new("grim").arg(&path).status();
    path
}

/// stdout を 1 行ずつ受ける子プロセス。
pub struct Proc {
    pub child: Child,
    rx: mpsc::Receiver<String>,
    pub seen: Vec<String>,
}

impl Proc {
    pub fn spawn(cmd: &mut Command) -> Self {
        let mut child = cmd.stdout(Stdio::piped()).spawn().expect("spawn");
        let stdout = child.stdout.take().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Self {
            child,
            rx,
            seen: Vec::new(),
        }
    }

    /// `prefix` で始まる行を最大 `timeout` 待って返す。
    pub fn expect(&mut self, prefix: &str, timeout: Duration) -> String {
        let end = Instant::now() + timeout;
        loop {
            let left = end.saturating_duration_since(Instant::now());
            match self.rx.recv_timeout(left) {
                Ok(line) => {
                    self.seen.push(line.clone());
                    if line.starts_with(prefix) {
                        return line;
                    }
                }
                Err(_) => panic!("{prefix:?} で始まる行が来ない。来た行: {:?}", self.seen),
            }
        }
    }

    /// 終わるのを最大 `timeout` 待って終了コードを返す。
    pub fn wait_exit(&mut self, timeout: Duration) -> Option<i32> {
        let st = wait_for(timeout, || self.child.try_wait().ok().flatten())?;
        st.code()
    }
}

impl Drop for Proc {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// `es_vptr` (editor_shell の bin) を走らせる。
pub fn vptr(bin: &str, ops: &[String]) {
    let mut out = String::new();
    let mut child = Command::new(bin)
        .args(ops)
        .stderr(Stdio::piped())
        .spawn()
        .expect("es_vptr");
    let _ = child.stderr.take().unwrap().read_to_string(&mut out);
    assert!(child.wait().unwrap().success(), "es_vptr が失敗: {out}");
}

/// pid の子プロセスのうち、名前 (comm) が `name` のもの。
pub fn child_pids(pid: u32, name: &str) -> Vec<u32> {
    let out = Command::new("pgrep")
        .args(["-P", &pid.to_string(), "-x", name])
        .output()
        .expect("pgrep");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.trim().parse().ok())
        .collect()
}

/// pid が生きているか。
pub fn alive(pid: u32) -> bool {
    std::path::Path::new(&format!("/proc/{pid}")).exists()
        && !std::fs::read_to_string(format!("/proc/{pid}/stat")).is_ok_and(|s| s.contains(") Z "))
}
