//! 画面の書き出しに映すプラグインエディタの絵 (`docs/plan_daw_screen_mv.md` §5.6)。
//!
//! プラグインの画面は実時間でしか動かないので、音声の段で 1 コマぶんずつ音を進めさせながら絵を撮り ([`EditorCapture`])、
//! 画面の段でコマの番号から引く ([`EditorReel`])。撮るのは、エディタが映る区間とその直前だけ。残りの区間は待たせない。

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use common::audio_bridge::AudioBridgeHandle;
use common::protocol::{DeviceAddr, ProjectKey};
use daw_ui_platform::WinitWindow;
use daw_ui_renderer::{Renderer, TextureHandle, WindowPixels, WindowTexture};
use image::{ExtendedColorType, ImageEncoder as _};

use crate::editor_link;
use crate::state::editor_panel::{EditorPanel, EditorPicture};

/// 区間の前に、実時間で走らせておく長さ (メーターやアナライザーが、いきなり途中から始まらないように)。
const RUN_UP_SECS: f64 = 0.5;
/// 開いたばかりのエディタの、最初の絵を待つ上限。
const FIRST_PICTURE: Duration = Duration::from_secs(10);
/// 音が進んだかを見に行く間。
const POLL: Duration = Duration::from_millis(1);
/// プラグインの画面が音に追いつくのを待つ上限。超えたら、以後は確かめずに進む。
const CATCH_UP: Duration = Duration::from_secs(5);
/// 圧縮して書くスレッドの数と、溜めておける絵の数 (溢れたら、音ごと待たせる)。
const WRITERS: usize = 3;
const QUEUED: usize = 4;
/// 一時フォルダの名前の頭 (後ろに pid が付く)。
const DIR_PREFIX: &str = "daw01_editors_";

/// 同じエディタが映り続ける区間 (書き出しのコマの番号)。
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub frames: Range<u64>,
    pub devices: Vec<DeviceAddr>,
}

/// コマごとに映るエディタを、区間にまとめる。
#[must_use]
pub fn spans<'a>(total: u64, devices_at: impl Fn(u64) -> &'a [DeviceAddr]) -> Vec<Span> {
    let mut out: Vec<Span> = Vec::new();
    for n in 0..total {
        let devices = devices_at(n);
        match out.last_mut() {
            Some(s) if s.frames.end == n && s.devices == devices => s.frames.end = n + 1,
            _ if devices.is_empty() => {}
            _ => out.push(Span { frames: n..n + 1, devices: devices.to_vec() }),
        }
    }
    out
}

/// 撮れた絵 1 枚。`frame` から、次の絵のコマまで映る。
#[derive(Debug, Clone)]
struct Still {
    frame: u64,
    path: PathBuf,
    size: (u32, u32),
    opaque: bool,
}

/// 撮り終えた絵の束。捨てると一時フォルダごと消える。
#[derive(Debug)]
pub struct EditorReel {
    stills: BTreeMap<DeviceAddr, Vec<Still>>,
    /// 絵が来なかったので映らないエディタ。
    pub missing: Vec<DeviceAddr>,
    _dir: tempfile::TempDir,
}

/// 撮るのをやめる印。立った後は、音の枠 (`export_limit`) に二度と触らない: 次の書き出しが使い始めているかもしれない。
#[derive(Debug, Default)]
struct Stop(Mutex<bool>);

impl Stop {
    fn set(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = true;
    }

    fn is_set(&self) -> bool {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 立っていなければ `f` を行う (行っている間は立たない)。立っていれば `None`。
    fn unless_set<R>(&self, f: impl FnOnce() -> R) -> Option<R> {
        let stopped = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        (!*stopped).then(f)
    }
}

/// 撮っている間。捨てると撮るのをやめるが、音は待ったままになるので、捨てる側が `CancelExport` を送る。
pub struct EditorCapture {
    /// 映るエディタ。
    pub devices: BTreeSet<u64>,
    stop: Arc<Stop>,
    failed: Arc<OnceLock<String>>,
    thread: Option<JoinHandle<Result<EditorReel, String>>>,
}

impl std::fmt::Debug for EditorCapture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("EditorCapture")
    }
}

impl EditorCapture {
    /// 音声の書き出しを頼む前に呼ぶ (`fps` = 書き出しのフレームレート)。
    pub fn start(bridge: Arc<AudioBridgeHandle>, project: ProjectKey, spans: Vec<Span>, fps: f64) -> Result<Self, String> {
        let dir = tempfile::Builder::new()
            .prefix(&format!("{DIR_PREFIX}{}_", std::process::id()))
            .tempdir()
            .map_err(|e| format!("エディタの絵を置く一時フォルダを作れません: {e}"))?;
        bridge.find_project(project).ok_or("音声エンジンの準備ができていません")?.arm_export();
        let stop = Arc::new(Stop::default());
        let failed = Arc::new(OnceLock::new());
        let devices = spans.iter().flat_map(|s| &s.devices).map(|d| d.device_id).collect();
        let for_thread = (stop.clone(), failed.clone());
        let thread = std::thread::Builder::new()
            .name("editor-capture".into())
            .spawn(move || {
                remove_leftovers(DIR_PREFIX);
                let (stop, failed) = for_thread;
                let clock = Clock { bridge: &bridge, project, stop: &stop, last: Instant::now(), fps, confirm: true };
                run(clock, &spans, dir, &failed)
            })
            .map_err(|e| format!("エディタの絵を撮るスレッドを起こせません: {e}"))?;
        Ok(Self { devices, stop, failed, thread: Some(thread) })
    }

    /// 撮るのに失敗していれば、その理由。
    #[must_use]
    pub fn failure(&self) -> Option<&str> {
        self.failed.get().map(String::as_str)
    }

    /// 撮るのをやめさせる (待たない)。
    pub fn stop(&self) {
        self.stop.set();
    }

    /// 音声の書き出しが終わった: 撮れた絵を受け取る。
    pub fn finish(mut self) -> Result<EditorReel, String> {
        let thread = self.thread.take().ok_or("エディタの絵を撮っていません")?;
        // 音が途中で終わっていれば (失敗・最後の端数)、もう来ない時刻を待っている。
        self.stop.set();
        thread.join().map_err(|_| "エディタの絵を撮るスレッドが落ちました".to_owned())?
    }
}

impl Drop for EditorCapture {
    fn drop(&mut self) {
        self.stop.set();
    }
}

/// 前に落ちた daw_gui が一時フォルダに残したもの (`<prefix><pid>` で始まる名前) を消す。
pub(crate) fn remove_leftovers(prefix: &str) {
    let Ok(entries) = std::fs::read_dir(std::env::temp_dir()) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let pid = name.to_str().and_then(|n| n.strip_prefix(prefix)?.split(['_', '.', '-']).next()?.parse::<u32>().ok());
        if pid.is_some_and(|pid| !Path::new(&format!("/proc/{pid}")).exists()) {
            let path = entry.path();
            let _ = if path.is_dir() { std::fs::remove_dir_all(path) } else { std::fs::remove_file(path) };
        }
    }
}

/// 音の進み。落とすと、残りを待たせずに進めさせる (`stop` が立っていれば音はもう終わっているか中止済みで、同じ枠を次の
/// 書き出しが使い始めているかもしれないので触らない)。
struct Clock<'a> {
    bridge: &'a AudioBridgeHandle,
    project: ProjectKey,
    stop: &'a Stop,
    last: Instant,
    fps: f64,
    /// 画面が追いついたかを確かめているか ([`CATCH_UP`])。
    confirm: bool,
}

impl Clock<'_> {
    /// 音をコマ `n` の時刻まで進めさせて、着くのを待つ。`None` = 中止された。
    fn advance(&self, n: u64) -> Option<()> {
        let at = n as f64 / self.fps;
        loop {
            let t = self.bridge.find_project(self.project)?;
            if t.export_reached() >= at {
                return Some(());
            }
            self.stop.unless_set(|| t.set_export_limit(at))?;
            std::thread::sleep(POLL);
        }
    }

    /// プラグインの画面が、進めた音に追いつくのを待つ (画面のスレッドが止まっていれば、音のほうを待たせる)。
    fn catch_up(&mut self) -> Option<()> {
        if !self.confirm {
            return Some(());
        }
        let Some(seq) = editor_link::catch_up() else { return Some(()) };
        let since = Instant::now();
        while !editor_link::caught_up(seq) {
            if self.stop.is_set() {
                return None;
            }
            if since.elapsed() > CATCH_UP {
                tracing::warn!("エディタの画面が応えないので、音に追いついたかを確かめずに撮る");
                self.confirm = false;
                break;
            }
            std::thread::sleep(POLL);
        }
        Some(())
    }

    /// 1 コマ進める。前のコマから、実時間でも 1 コマぶん空ける (その間にプラグインが描く)。画面が追いついてからは、
    /// 描いた絵が届くまでに半コマは空ける。
    fn step(&mut self, n: u64) -> Option<()> {
        self.advance(n)?;
        self.catch_up()?;
        let frame = Duration::from_secs_f64(1.0 / self.fps);
        std::thread::sleep(frame.saturating_sub(self.last.elapsed()).max(frame / 2));
        self.last = Instant::now();
        Some(())
    }
}

impl Drop for Clock<'_> {
    fn drop(&mut self) {
        if let Some(t) = self.bridge.find_project(self.project) {
            self.stop.unless_set(|| t.set_export_limit(f64::INFINITY));
        }
    }
}

type Job = (PathBuf, WindowPixels);

/// 撮っている間の帳簿。
struct Shooter<'a> {
    clock: Clock<'a>,
    dir: &'a Path,
    jobs: mpsc::SyncSender<Job>,
    failed: &'a OnceLock<String>,
    stills: BTreeMap<DeviceAddr, Vec<Still>>,
    /// 最後に撮った絵の番号。
    taken: BTreeMap<DeviceAddr, u64>,
    /// 絵が来なかったエディタ (もう待たない)。
    missing: BTreeSet<DeviceAddr>,
}

fn run(clock: Clock<'_>, spans: &[Span], dir: tempfile::TempDir, failed: &OnceLock<String>) -> Result<EditorReel, String> {
    let (jobs, rx) = mpsc::sync_channel::<Job>(QUEUED);
    let rx = Mutex::new(rx);
    let (stills, missing) = std::thread::scope(|s| {
        for _ in 0..WRITERS {
            s.spawn(|| write_all(&rx, failed));
        }
        let mut shooter = Shooter {
            clock,
            dir: dir.path(),
            jobs,
            failed,
            stills: BTreeMap::new(),
            taken: BTreeMap::new(),
            missing: BTreeSet::new(),
        };
        let mut next = 0;
        for span in spans {
            if shooter.shoot_span(span, next).is_none() {
                break;
            }
            next = span.frames.end;
        }
        // 書き手は `jobs` が閉じると終わる。音は、書き手より先に進めてよい。
        (shooter.stills, shooter.missing)
    });
    if let Some(e) = failed.get() {
        return Err(e.clone());
    }
    let count = stills.values().map(Vec::len).sum::<usize>();
    tracing::info!(count, spans = spans.len(), "エディタの絵を撮るのを終えた");
    Ok(EditorReel { stills, missing: missing.into_iter().collect(), _dir: dir })
}

impl Shooter<'_> {
    /// 区間を撮る (`next` = 前の区間の終わり)。`None` = 中止された / 失敗した。
    fn shoot_span(&mut self, span: &Span, next: u64) -> Option<()> {
        let run_up = (RUN_UP_SECS * self.clock.fps).ceil() as u64;
        let from = span.frames.start.saturating_sub(run_up).max(next);
        self.clock.advance(from)?;
        self.wait_first_pictures(&span.devices)?;
        for n in from..span.frames.end {
            self.clock.step(n)?;
            if n >= span.frames.start {
                span.devices.iter().try_for_each(|&device| self.shoot(device, n))?;
            }
            // 本体の窓が隠れていても、次の絵を描かせる。
            editor_link::frame_drawn();
        }
        Some(())
    }

    /// 絵が揃うのを待つ。揃わないエディタは映さずに進む。
    fn wait_first_pictures(&mut self, devices: &[DeviceAddr]) -> Option<()> {
        let since = Instant::now();
        loop {
            let late = |d: &&DeviceAddr| !self.missing.contains(d) && editor_link::picture_of(**d).is_none();
            let late: Vec<DeviceAddr> = devices.iter().filter(late).copied().collect();
            if late.is_empty() {
                return Some(());
            }
            if since.elapsed() > FIRST_PICTURE {
                tracing::warn!(?late, "エディタの絵が来ないので、映さずに書き出す");
                self.missing.extend(late);
                return Some(());
            }
            if self.clock.stop.is_set() {
                return None;
            }
            editor_link::frame_drawn();
            std::thread::sleep(POLL * 10);
        }
    }

    /// いまの絵が前に撮ったものと違えば、コマ `n` の絵として残す。
    fn shoot(&mut self, device: DeviceAddr, n: u64) -> Option<()> {
        if self.failed.get().is_some() {
            return None;
        }
        let Some((serial, picture)) = editor_link::picture_of(device) else { return Some(()) };
        if self.taken.insert(device, serial) == Some(serial) {
            return Some(());
        }
        match shoot(&picture, self.dir.join(format!("{}_{n}.png", device.device_id)), n) {
            Ok((still, job)) => {
                self.stills.entry(device).or_default().push(still);
                self.jobs.send(job).ok()
            }
            Err(e) => {
                let _ = self.failed.set(e);
                None
            }
        }
    }
}

fn shoot(picture: &WindowTexture, path: PathBuf, frame: u64) -> Result<(Still, Job), String> {
    let mut pixels = editor_link::read(picture)?;
    if pixels.opaque {
        // 不定のアルファは圧縮の邪魔になる (映すときは見ない)。
        pixels.bgra.iter_mut().skip(3).step_by(4).for_each(|a| *a = 255);
    }
    Ok((Still { frame, path: path.clone(), size: pixels.size, opaque: pixels.opaque }, (path, pixels)))
}

fn write_all(jobs: &Mutex<mpsc::Receiver<Job>>, failed: &OnceLock<String>) {
    loop {
        let job = jobs.lock().unwrap_or_else(PoisonError::into_inner).recv();
        let Ok((path, pixels)) = job else { return };
        if failed.get().is_none()
            && let Err(e) = write(&path, &pixels)
        {
            let _ = failed.set(format!("エディタの絵を書けません ({}): {e}", path.display()));
        }
    }
}

/// 値を変えない PNG (B, G, R, A の並びのまま入れる)。
fn write(path: &Path, pixels: &WindowPixels) -> Result<(), image::ImageError> {
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let file = std::io::BufWriter::new(std::fs::File::create(path)?);
    PngEncoder::new_with_quality(file, CompressionType::Fast, FilterType::Up).write_image(
        &pixels.bgra,
        pixels.size.0,
        pixels.size.1,
        ExtendedColorType::Rgba8,
    )
}

/// 画面の段: 撮った絵を、コマに合わせて本体の画面へ貼れるようにする。
#[derive(Default)]
pub struct ReelPlayer {
    reel: Option<EditorReel>,
    shown: BTreeMap<DeviceAddr, Shown>,
}

struct Shown {
    index: usize,
    texture: Arc<WindowTexture>,
    handle: TextureHandle,
}

impl ReelPlayer {
    #[must_use]
    pub fn new(reel: Option<EditorReel>) -> Self {
        Self { reel, shown: BTreeMap::new() }
    }

    /// コマ `n` に映るエディタ。
    pub fn at(
        &mut self,
        n: u64,
        renderer: &mut Renderer<WinitWindow>,
    ) -> Result<std::collections::HashMap<DeviceAddr, EditorPanel>, String> {
        let mut panels = std::collections::HashMap::new();
        for (device, stills) in self.reel.iter().flat_map(|r| &r.stills) {
            let Some(index) = stills.partition_point(|s| s.frame <= n).checked_sub(1) else { continue };
            let still = &stills[index];
            if self.shown.get(device).is_none_or(|s| s.index != index) {
                let pixels = image::open(&still.path).map_err(|e| format!("撮ったエディタの絵を読めません: {e}"))?;
                let old = self.shown.remove(device);
                let shown = load(still, pixels.into_rgba8().into_raw(), index, old, renderer)?;
                self.shown.insert(*device, shown);
            }
            if let Some(s) = self.shown.get(device) {
                let picture = EditorPicture { texture: s.handle, size: still.size };
                panels.insert(*device, EditorPanel { xid: 0, picture, popups: Vec::new() });
            }
        }
        Ok(panels)
    }

    pub fn release(&mut self, renderer: &mut Renderer<WinitWindow>) {
        for s in std::mem::take(&mut self.shown).into_values() {
            renderer.destroy_texture(s.handle);
        }
    }
}

fn load(
    still: &Still,
    bgra: Vec<u8>,
    index: usize,
    old: Option<Shown>,
    renderer: &mut Renderer<WinitWindow>,
) -> Result<Shown, String> {
    let (texture, handle) = match old {
        Some(s) if s.texture.size() == still.size => (s.texture, s.handle),
        old => {
            if let Some(s) = old {
                renderer.destroy_texture(s.handle);
            }
            let texture = editor_link::new_picture(still.size).ok_or("エディタの絵の texture を作れません")?;
            let handle = renderer.import_texture(texture.texture().clone()).ok_or("GPU が失われました")?;
            (Arc::new(texture), handle)
        }
    };
    editor_link::write(&texture, &WindowPixels { size: still.size, opaque: still.opaque, bgra });
    Ok(Shown { index, texture, handle })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spans_join_only_neighbours_with_the_same_editors() {
        let device = |id| DeviceAddr::new(ProjectKey(1), id);
        let both = [device(7), device(8)];
        let at = |n: u64| match n {
            2..4 | 6 | 9 => &both[..1],
            4..6 => &both[..],
            _ => &[],
        };
        let got: Vec<_> = spans(12, at).into_iter().map(|s| (s.frames, s.devices.len())).collect();
        assert_eq!(got, [(2..4, 1), (4..6, 2), (6..7, 1), (9..10, 1)]);
    }
}
