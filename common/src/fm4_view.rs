//! 鳴っている FM4 の中身 (ボイスごとのエンベロープと、最後に弾いた音の音色) を画面へ返す共有メモリ。
//!
//! daw_gui が作る。読む側が、見たい device を枠の見出しに書き、daw_plugin_host の FM4 は、見出しに自分がいるときだけ
//! 1 buffer に 1 回書く — 誰も見ていなければ、音の側の費用は見出しを見るだけ。枠は読む側ごとに分かれている:
//! - 画面: daw_gui が FM4 を**描いたフレームだけ**要求し ([`Fm4ViewBridge::request`])、テレメトリのポーラが読む
//!   ([`Fm4ViewReader`])。
//! - 画面ごとの動画の書き出し: daw_audio が、音を描く間だけ要求して 1 ブロックごとに読む ([`Fm4ViewRecorder`])。
//!
//! 書き込みは固定長の atomic store だけ (確保・ロック・I/O なし)。中身は seqlock で組にして読む。

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering, fence};

use anyhow::Result;
use bincode::{Decode, Encode};

use crate::fm4::{ALGORITHMS, ENVS, FILTER_TYPES, OPS};
use crate::protocol::ProjectKey;
use crate::shmem::NamedShmem;

/// 同時に描ける FM4 の画面の数 (溢れた画面には、つまみの値どおりの図だけが出る)。
pub const SCREEN_SLOTS: usize = 16;
/// 1 回の書き出しで録れる FM4 の数 (溢れたものは、書き出した絵で図が動かない)。
pub const RECORD_SLOTS: usize = 48;
/// 前から順に、画面の枠・書き出しの枠。
const SLOTS: usize = SCREEN_SLOTS + RECORD_SLOTS;
/// 1 枠に載るボイス数 (FM4 の同時発音数)。
pub const MAX_VOICES: usize = 16;
/// 読み手が「もう書かれていない」(バイパス・engine の休止) とみなすまでの、続けて新着が無い回数。
const STALE_READS: u32 = 5;
const READ_RETRIES: usize = 8;

/// 音色 1 つ (波形とフィルターの曲線を描ける最小の組)。
#[derive(Debug, Clone, Copy, PartialEq, Default, Encode, Decode)]
pub struct Sound {
    /// 0 始まり。
    pub algorithm: usize,
    /// オペレーターの高さの、鍵の高さに対する比。
    pub ratio: [f32; OPS],
    /// オペレーターの大きさ (エンベロープ込み、0..=1)。
    pub amp: [f32; OPS],
    /// 0..=1。
    pub feedback: f32,
    /// [`FILTER_TYPES`] の添字。
    pub filter: usize,
    pub steep: bool,
    /// Cutoff の目盛 (エンベロープ・鍵盤への追従込み、0..=100)。
    pub cutoff: f32,
    /// [`crate::fm4::filter_damping`] の値。
    pub damping: f32,
}

/// ボイス 1 つのエンベロープ (添字 = `fm4::env_param` の `env`)。
#[derive(Debug, Clone, Copy, PartialEq, Default, Encode, Decode)]
pub struct VoiceView {
    pub env: [f32; ENVS],
    /// 頂点に着いてからの時間 (Decay の長さ = 1、上限は [`shown_decay`])。Sustain の手前では `env` がほとんど動かず、
    /// `env` からは時間が分からない。
    pub decayed: [f32; ENVS],
    /// 離した瞬間の値 (`released` のときだけ意味を持つ)。
    pub released_from: [f32; ENVS],
    /// attack 中のエンベロープ (bit = 添字)。
    pub attacking: u8,
    pub released: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Default, Encode, Decode)]
pub struct Fm4View {
    /// 最後に弾いた音の音色 (`n_voices == 0` なら意味を持たない)。
    pub sound: Sound,
    pub voices: [VoiceView; MAX_VOICES],
    pub n_voices: usize,
}

impl Fm4View {
    #[must_use]
    pub fn voices(&self) -> &[VoiceView] {
        &self.voices[..self.n_voices.min(MAX_VOICES)]
    }
}

/// 頂点に着いてからの時間 `t` (Decay の長さ `secs` 秒 = 1) を、図の点がリリースの始まりへ着くまでで止める。着いた後も
/// 進めると、絵が変わらないのに描き直し続ける。Decay が短いほど、着くまでの `t` は大きい。
#[must_use]
pub fn shown_decay(t: f32, secs: f32) -> f32 {
    t.min((1.0 / secs).max(4.0))
}

const RELEASED: u32 = 1 << 8;

/// [`Sound`] の置き場 (実数は bit 列)。
#[repr(C)]
struct SoundCell {
    algorithm: AtomicU32,
    filter: AtomicU32,
    steep: AtomicU32,
    feedback: AtomicU32,
    cutoff: AtomicU32,
    damping: AtomicU32,
    ratio: [AtomicU32; OPS],
    amp: [AtomicU32; OPS],
}

/// [`VoiceView`] の置き場。
#[repr(C)]
struct VoiceCell {
    /// 下位 8 bit = `attacking`、[`RELEASED`]。
    flags: AtomicU32,
    env: [AtomicU32; ENVS],
    decayed: [AtomicU32; ENVS],
    released_from: [AtomicU32; ENVS],
}

#[repr(C)]
struct Slot {
    /// 見出し (書くのは読む側)。`device_id` 0 = 空き。
    project: AtomicU64,
    device_id: AtomicU64,
    /// 中身の seqlock (奇数 = 書き込み中)。書くたびに進むので、書かれているかの脈も兼ねる。
    generation: AtomicU64,
    /// 中身を書いた FM4 (見出しを替えた直後に、前の device の中身を見せない)。
    from_project: AtomicU64,
    from_device: AtomicU64,
    sound: SoundCell,
    n_voices: AtomicU32,
    voices: [VoiceCell; MAX_VOICES],
}

impl Slot {
    fn wants(&self, project: ProjectKey, device_id: u64) -> bool {
        self.device_id.load(Ordering::Acquire) == device_id && self.project.load(Ordering::Relaxed) == project.0
    }

    /// 空いている枠の見出しを書く。
    fn assign(&self, project: ProjectKey, device_id: u64) {
        self.project.store(project.0, Ordering::Relaxed);
        // 同じ device が取り直しても、前に使っていたときの中身は見せない。
        self.from_device.store(0, Ordering::Relaxed);
        self.device_id.store(device_id, Ordering::Release);
    }

    fn release(&self) {
        // 空きには書かない (RT 側が読む cache line を奪わない)。
        if self.device_id.load(Ordering::Relaxed) != 0 {
            self.device_id.store(0, Ordering::Release);
        }
    }
}

const SIZE: usize = std::mem::size_of::<[Slot; SLOTS]>();

pub struct Fm4ViewBridge {
    shmem: NamedShmem,
    /// 前の [`Self::sweep`] の後に [`Self::request`] された枠 (daw_gui だけが使う)。
    requested: AtomicU32,
}

// SAFETY: 写像された領域は atomic だけを持ち、読み手はどの値にも耐える ([`load_view`] が範囲に収める)。
unsafe impl Send for Fm4ViewBridge {}
unsafe impl Sync for Fm4ViewBridge {}

impl Fm4ViewBridge {
    pub fn create(os_id: &str) -> Result<Self> {
        let shmem = NamedShmem::create(os_id, SIZE)?;
        // SAFETY: 作ったばかりの `SIZE` バイトの領域で、まだ誰とも共有していない。
        unsafe { std::ptr::write_bytes(shmem.as_ptr(), 0, SIZE) };
        Ok(Self { shmem, requested: AtomicU32::new(0) })
    }

    pub fn open(os_id: &str) -> Result<Self> {
        Ok(Self { shmem: NamedShmem::open(os_id, SIZE)?, requested: AtomicU32::new(0) })
    }

    /// 書き出しの枠の読み手 (daw_audio) として開く。前の読み手が書き出しの途中で落ちていれば、残っている見出しを空ける。
    pub fn open_for_recording(os_id: &str) -> Result<Self> {
        let bridge = Self::open(os_id)?;
        bridge.record_slots().iter().for_each(Slot::release);
        Ok(bridge)
    }

    fn slots(&self) -> &[Slot; SLOTS] {
        // SAFETY: create / open が `SIZE` 以上の写像を検証済み。写像はページ境界に揃い、要素は atomic だけなので
        // どのビット列も有効。
        unsafe { &*self.shmem.as_ptr().cast::<[Slot; SLOTS]>() }
    }

    fn screen_slots(&self) -> &[Slot] {
        &self.slots()[..SCREEN_SLOTS]
    }

    fn record_slots(&self) -> &[Slot] {
        &self.slots()[SCREEN_SLOTS..]
    }

    // ---- daw_gui の UI スレッド ----------------------------------------------

    /// このフレームに `device_id` の画面を描いた。
    pub fn request(&self, project: ProjectKey, device_id: u64) {
        let slots = self.screen_slots();
        let Some(k) = slots.iter().position(|s| s.wants(project, device_id)).or_else(|| {
            let k = slots.iter().position(|s| s.device_id.load(Ordering::Relaxed) == 0)?;
            slots[k].assign(project, device_id);
            Some(k)
        }) else {
            return;
        };
        self.requested.fetch_or(1 << k, Ordering::Relaxed);
    }

    /// フレームの終わり: 描かれなかった device の枠を空ける。
    pub fn sweep(&self) {
        let requested = self.requested.swap(0, Ordering::Relaxed);
        for (k, s) in self.screen_slots().iter().enumerate() {
            if requested & (1 << k) == 0 {
                s.release();
            }
        }
    }

    // ---- daw_plugin_host の RT スレッド ---------------------------------------

    /// **RT**。`device_id` を読む側がいれば、`view` の値を書く (いなければ `view` は呼ばれない)。
    pub fn publish(&self, project: ProjectKey, device_id: u64, view: impl FnOnce() -> Fm4View) {
        // 書き出しの枠は前から詰めて使う ([`Fm4ViewRecorder::new`])。
        let recording = self.record_slots().iter().take_while(|s| s.device_id.load(Ordering::Acquire) != 0);
        let mut wanted = self.screen_slots().iter().chain(recording).filter(|s| s.wants(project, device_id)).peekable();
        if wanted.peek().is_none() {
            return;
        }
        let view = view();
        wanted.for_each(|slot| write_slot(slot, project, device_id, &view));
    }
}

fn write_slot(slot: &Slot, project: ProjectKey, device_id: u64, view: &Fm4View) {
    // 見出しを替えた瞬間だけは書き手が 2 つになりうる。そのとき読んだ中身は混ざりうるが、値は範囲に収まり
    // ([`load_view`])、次の書き込みで直る。奇数で始まっても、終わりは必ず偶数。
    let g = slot.generation.load(Ordering::Relaxed);
    slot.generation.store(g.wrapping_add(1) | 1, Ordering::Relaxed);
    fence(Ordering::Release);
    slot.from_project.store(project.0, Ordering::Relaxed);
    slot.from_device.store(device_id, Ordering::Relaxed);
    store_view(slot, view);
    slot.generation.store((g | 1).wrapping_add(1), Ordering::Release);
}

fn store_f32s<const N: usize>(to: &[AtomicU32; N], from: [f32; N]) {
    for (w, v) in to.iter().zip(from) {
        w.store(v.to_bits(), Ordering::Relaxed);
    }
}

#[allow(clippy::cast_possible_truncation)]
fn store_view(slot: &Slot, view: &Fm4View) {
    let (cell, s) = (&slot.sound, &view.sound);
    cell.algorithm.store(s.algorithm as u32, Ordering::Relaxed);
    cell.filter.store(s.filter as u32, Ordering::Relaxed);
    cell.steep.store(u32::from(s.steep), Ordering::Relaxed);
    cell.feedback.store(s.feedback.to_bits(), Ordering::Relaxed);
    cell.cutoff.store(s.cutoff.to_bits(), Ordering::Relaxed);
    cell.damping.store(s.damping.to_bits(), Ordering::Relaxed);
    store_f32s(&cell.ratio, s.ratio);
    store_f32s(&cell.amp, s.amp);
    slot.n_voices.store(view.voices().len() as u32, Ordering::Relaxed);
    for (cell, v) in slot.voices.iter().zip(view.voices()) {
        cell.flags.store(u32::from(v.attacking) | if v.released { RELEASED } else { 0 }, Ordering::Relaxed);
        store_f32s(&cell.env, v.env);
        store_f32s(&cell.decayed, v.decayed);
        store_f32s(&cell.released_from, v.released_from);
    }
}

/// 他プロセスが書いた値なので、使える範囲に収める。目に見えない差 (0.1% 未満) は落とす — 収束の末尾で、絵が
/// 変わらないのに描き直し続けないため。
fn load_f32(w: &AtomicU32, max: f32) -> f32 {
    const VISIBLE_BITS: u32 = !((1 << 13) - 1);
    let v = f32::from_bits(w.load(Ordering::Relaxed) & VISIBLE_BITS);
    if v.is_finite() { v.clamp(0.0, max) } else { 0.0 }
}

fn load_view(slot: &Slot) -> Fm4View {
    let cell = &slot.sound;
    let sound = Sound {
        algorithm: (cell.algorithm.load(Ordering::Relaxed) as usize).min(ALGORITHMS - 1),
        filter: (cell.filter.load(Ordering::Relaxed) as usize).min(FILTER_TYPES.len() - 1),
        steep: cell.steep.load(Ordering::Relaxed) != 0,
        feedback: load_f32(&cell.feedback, 1.0),
        cutoff: load_f32(&cell.cutoff, 100.0),
        damping: load_f32(&cell.damping, 2.0),
        ratio: std::array::from_fn(|op| load_f32(&cell.ratio[op], 64.0)),
        amp: std::array::from_fn(|op| load_f32(&cell.amp[op], 1.0)),
    };
    let n_voices = (slot.n_voices.load(Ordering::Relaxed) as usize).min(MAX_VOICES);
    let mut voices = [VoiceView::default(); MAX_VOICES];
    for (v, cell) in voices.iter_mut().zip(&slot.voices).take(n_voices) {
        let flags = cell.flags.load(Ordering::Relaxed);
        *v = VoiceView {
            env: std::array::from_fn(|e| load_f32(&cell.env[e], 1.0)),
            decayed: std::array::from_fn(|e| load_f32(&cell.decayed[e], f32::MAX)),
            released_from: std::array::from_fn(|e| load_f32(&cell.released_from[e], 1.0)),
            attacking: (flags & 0xff) as u8,
            released: flags & RELEASED != 0,
        };
    }
    Fm4View { sound, voices, n_voices }
}

/// 組で読めた中身と、そのときの世代。書き込み中に当たり続けたら `None`。
fn read_slot(slot: &Slot, project: ProjectKey, device_id: u64) -> Option<(u64, Fm4View)> {
    for _ in 0..READ_RETRIES {
        let g = slot.generation.load(Ordering::Acquire);
        if g & 1 != 0 {
            continue;
        }
        let own = slot.from_device.load(Ordering::Relaxed) == device_id
            && slot.from_project.load(Ordering::Relaxed) == project.0;
        let view = if own { load_view(slot) } else { Fm4View::default() };
        fence(Ordering::Acquire);
        if slot.generation.load(Ordering::Relaxed) == g {
            return Some((g, view));
        }
    }
    None
}

/// 画面の枠の、単一の読み手 (daw_gui のポーラ)。
#[derive(Default)]
pub struct Fm4ViewReader {
    /// 枠ごとの (最後に見た世代、続けて新着が無い回数)。
    seen: [(u64, u32); SCREEN_SLOTS],
    /// 前回返したもの (タブを替えたら、替えた先の古い表示を消すため必ず返し直す)。
    last: Option<(ProjectKey, Vec<(u64, Fm4View)>)>,
}

impl Fm4ViewReader {
    /// 鳴っている `project` の FM4 を `(device id, 中身)` で返す。前回返したものと同じなら `None` (鳴り止んだら空を
    /// 1 回だけ返す = 無音の間は画面を描き直させない)。
    pub fn read(&mut self, bridge: &Fm4ViewBridge, project: ProjectKey) -> Option<Vec<(u64, Fm4View)>> {
        let last = self.last.take().filter(|(p, _)| *p == project).map(|(_, views)| views);
        let mut now = Vec::new();
        for (slot, seen) in bridge.screen_slots().iter().zip(&mut self.seen) {
            let device_id = slot.device_id.load(Ordering::Acquire);
            if device_id == 0 || slot.project.load(Ordering::Relaxed) != project.0 {
                continue;
            }
            // 組で読めなければ前回のまま (書き手が途中で死んでいれば、新着なしとして消える)。
            let (generation, view) = read_slot(slot, project, device_id).unwrap_or_else(|| {
                let before = last.iter().flatten().find(|(id, _)| *id == device_id);
                (seen.0, before.map_or_else(Fm4View::default, |(_, view)| *view))
            });
            *seen = (generation, if seen.0 == generation { seen.1.saturating_add(1) } else { 0 });
            if view.n_voices > 0 && seen.1 < STALE_READS {
                now.push((device_id, view));
            }
        }
        let news = (last.as_ref() != Some(&now)).then(|| now.clone());
        self.last = Some((project, now));
        news
    }
}

/// 書き出しの枠の、単一の読み手 (daw_audio の書き出しのスレッド。書き出しはエンジン全体で 1 本)。生きている間だけ、
/// 録る FM4 に中身を書かせる。
pub struct Fm4ViewRecorder {
    bridge: Arc<Fm4ViewBridge>,
    project: ProjectKey,
    /// 枠の順。
    recorded: Vec<Recorded>,
}

/// 録っている FM4 1 台。
struct Recorded {
    device_id: u64,
    /// 最後に見た世代。
    seen: u64,
    /// 最後に渡した中身。
    last: Fm4View,
}

impl Fm4ViewRecorder {
    #[must_use]
    pub fn new(bridge: Arc<Fm4ViewBridge>, project: ProjectKey, devices: &[u64]) -> Self {
        if devices.len() > RECORD_SLOTS {
            tracing::warn!(devices = devices.len(), RECORD_SLOTS, "録りきれない FM4 は、書き出した絵で図が動かない");
        }
        let recorded = bridge.record_slots().iter().zip(devices).map(|(slot, &device_id)| {
            slot.assign(project, device_id);
            Recorded { device_id, seen: slot.generation.load(Ordering::Relaxed), last: Fm4View::default() }
        });
        let recorded = recorded.collect();
        Self { bridge, project, recorded }
    }

    /// 1 ブロックを描き終えた後の中身を、前のブロックから変わった device だけ渡す。
    pub fn read(&mut self, mut changed: impl FnMut(u64, Fm4View)) {
        for (slot, r) in self.bridge.record_slots().iter().zip(&mut self.recorded) {
            // このブロックで書かなかった FM4 (バイパス等) は鳴っていない。
            let news = read_slot(slot, self.project, r.device_id).filter(|(generation, _)| *generation != r.seen);
            let view = news.map_or_else(Fm4View::default, |(generation, view)| {
                r.seen = generation;
                view
            });
            if view != r.last {
                r.last = view;
                changed(r.device_id, view);
            }
        }
    }
}

impl Drop for Fm4ViewRecorder {
    fn drop(&mut self) {
        self.bridge.record_slots().iter().for_each(Slot::release);
    }
}

#[must_use]
pub fn fm4_view_shmem_id(parent_pid: u32) -> String {
    format!("daw_01_fm4_view_{parent_pid}")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shmem_id(tag: &str) -> String {
        format!("daw_01_fm4_view_test_{tag}_{}", std::process::id())
    }

    fn bridge(tag: &str) -> Fm4ViewBridge {
        Fm4ViewBridge::create(&shmem_id(tag)).unwrap()
    }

    fn sounding(level: f32) -> Fm4View {
        let mut view = Fm4View { n_voices: 2, ..Fm4View::default() };
        view.sound = Sound {
            algorithm: 4,
            ratio: [1.0, 2.0, 3.0, 14.0],
            amp: [level; OPS],
            feedback: 0.25,
            filter: 1,
            steep: true,
            cutoff: 60.0,
            damping: 0.5,
        };
        view.voices[1] = VoiceView {
            env: [level; ENVS],
            decayed: [1.5; ENVS],
            released_from: [0.75; ENVS],
            attacking: 0b10010,
            released: true,
        };
        view
    }

    /// 描いている間だけ書かれ、値はそのまま届く。同じ中身・鳴り止んだ後は送り直さない。
    #[test]
    fn a_view_travels_only_while_its_panel_is_drawn() {
        let b = bridge("travel");
        let (p, mut r) = (ProjectKey(3), Fm4ViewReader::default());
        b.publish(p, 7, || panic!("描いていない device の中身を作った"));
        b.request(p, 7);
        b.sweep();
        b.publish(ProjectKey(4), 7, || panic!("別のタブの同じ id"));
        b.publish(p, 7, || sounding(0.5));
        assert_eq!(r.read(&b, p), Some(vec![(7, sounding(0.5))]));
        b.publish(p, 7, || sounding(0.5));
        assert_eq!(r.read(&b, p), None, "変わっていない");
        b.publish(p, 7, Fm4View::default);
        assert_eq!(r.read(&b, p), Some(Vec::new()), "鳴り止んだ");
        b.sweep();
        b.publish(p, 7, || panic!("描かれなくなった device の中身を作った"));
    }

    /// 書き手が止まったら (バイパス等) 点を消す。枠を引き継いだ device に、前の device の中身は見せない。
    #[test]
    fn stale_or_inherited_contents_are_not_shown() {
        let b = bridge("stale");
        let (p, mut r) = (ProjectKey(1), Fm4ViewReader::default());
        b.request(p, 7);
        b.publish(p, 7, || sounding(0.5));
        assert!(r.read(&b, p).is_some());
        let gone = (0..=STALE_READS).find_map(|_| r.read(&b, p));
        assert_eq!(gone, Some(Vec::new()));
        b.sweep();
        b.sweep();
        b.request(p, 8);
        assert_eq!(r.read(&b, p), None);
        b.publish(p, 8, || sounding(0.5));
        assert!(r.read(&b, p).is_some());
        b.sweep();
        b.sweep();
        b.request(p, 8);
        assert_eq!(r.read(&b, p), Some(Vec::new()), "開き直した画面に、閉じる前の中身を見せない");
        assert_eq!(r.read(&b, ProjectKey(2)), Some(Vec::new()), "タブを替えたら、中身が空でも返す");
    }

    /// 書き出しは画面とは別の枠で、変わったブロックだけを受け取る。終われば (途中で落ちていれば、次に開いたら) 書かせない。
    #[test]
    fn an_export_records_without_the_screen() {
        let (created, p) = (bridge("record"), ProjectKey(1));
        created.record_slots()[1].assign(p, 9);
        let b = Arc::new(Fm4ViewBridge::open_for_recording(&shmem_id("record")).unwrap());
        b.publish(p, 9, || panic!("落ちた書き出しのために中身を作った"));
        let mut r = Fm4ViewRecorder::new(Arc::clone(&b), p, &[7, 8]);
        let mut block = |sounds: &[(u64, Fm4View)]| {
            for (id, view) in sounds {
                b.publish(p, *id, || *view);
            }
            b.sweep();
            let mut got = Vec::new();
            r.read(|id, view| got.push((id, view)));
            got
        };
        assert_eq!(block(&[(7, Fm4View::default()), (8, Fm4View::default())]), [], "まだ鳴っていない");
        assert_eq!(block(&[(7, sounding(0.5)), (8, Fm4View::default())]), [(7, sounding(0.5))]);
        assert_eq!(block(&[(7, sounding(0.5)), (8, sounding(0.25))]), [(8, sounding(0.25))], "変わったものだけ");
        assert_eq!(block(&[(7, sounding(0.75))]), [(7, sounding(0.75)), (8, Fm4View::default())], "描かれなかった");
        assert_eq!(Fm4ViewReader::default().read(&b, p), Some(Vec::new()), "画面の枠には出ない");
        drop(r);
        b.publish(p, 7, || panic!("書き出しの後に中身を作った"));
    }

    /// 書き手が書き込みの途中で死んでも、点は残らない。目に見えない差では送り直さない。
    #[test]
    fn a_dead_writer_and_invisible_changes_do_not_keep_the_screen_busy() {
        let b = bridge("dead");
        let (p, mut r) = (ProjectKey(1), Fm4ViewReader::default());
        b.request(p, 7);
        b.publish(p, 7, || sounding(0.5));
        assert!(r.read(&b, p).is_some());
        b.publish(p, 7, || sounding(0.500_01));
        assert_eq!(r.read(&b, p), None, "見えない差");
        b.slots()[0].generation.fetch_add(1, Ordering::Relaxed);
        let gone = (0..=STALE_READS).find_map(|_| r.read(&b, p));
        assert_eq!(gone, Some(Vec::new()));
    }

    /// 壊れた値は範囲に収まる。
    #[test]
    fn values_from_the_other_process_are_kept_in_range() {
        let b = bridge("range");
        let p = ProjectKey(1);
        b.request(p, 7);
        let mut bad = sounding(f32::NAN);
        (bad.sound.algorithm, bad.sound.filter, bad.sound.cutoff) = (99, 99, 1e9);
        b.publish(p, 7, || bad);
        let got = Fm4ViewReader::default().read(&b, p).unwrap()[0].1;
        assert_eq!((got.sound.algorithm, got.sound.filter, got.sound.cutoff), (ALGORITHMS - 1, FILTER_TYPES.len() - 1, 100.0));
        assert_eq!(got.voices()[1].env, [0.0; ENVS]);
    }
}
