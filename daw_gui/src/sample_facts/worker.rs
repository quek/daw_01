//! 空いている間に素材を聴いて回るスレッド。索引をもらうたびに、前に聴いたものはすぐ返し、まだのものと変わったものを聴く。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
use std::time::{Duration, Instant};

use common::audio_decode::DecodeError;

use super::sound::{SoundFacts, listen};
use super::store::{Heard, Id, Stamp, Store, id_of};
use crate::browser_index::{FolderIndex, NodeId};
use crate::dispatcher::BackgroundDispatcher;
use crate::event::AppEvent;
use crate::event_browser::BrowserEvent;

/// 1 度に並べて聴く数。
const THREADS: usize = 4;
/// 聴いた結果を画面へ渡す間隔 (渡すたびに一覧を組み直す)。
const REPORT: Duration = Duration::from_secs(3);

/// 場所 1 つの索引。同じ場所のものが後から来たら、前のはやめる。
pub struct Place {
    pub root: PathBuf,
    /// `None` = 場所が外された。
    pub index: Option<Arc<FolderIndex>>,
}

/// 聴くスレッドへの口。捨てると止まる。
#[derive(Debug)]
pub struct Listener {
    places: Sender<Place>,
    /// 再生・録音・書き出しの間は聴かない。
    rest: Arc<AtomicBool>,
}

impl Listener {
    #[must_use]
    pub fn start(store: Option<PathBuf>, out: Arc<dyn BackgroundDispatcher>) -> Self {
        let (places, inbox) = channel();
        let rest = Arc::new(AtomicBool::new(false));
        let resting = Arc::clone(&rest);
        let spawned = std::thread::Builder::new().name("samples".into()).spawn(move || {
            run_when_idle();
            Ears { store: Store::open(store), inbox, rest: resting, out, queue: VecDeque::new() }.run();
        });
        if let Err(e) = spawned {
            tracing::warn!(error = %e, "samples are not analysed");
        }
        Self { places, rest }
    }

    pub fn send(&self, place: Place) {
        let _ = self.places.send(place);
    }

    pub fn rest(&self, on: bool) {
        self.rest.store(on, Ordering::Relaxed);
    }
}

/// CPU もディスクも、ほかに使う人がいないときだけ使う (この先で起こすスレッドにも引き継がれる)。
pub(crate) fn run_when_idle() {
    const IOPRIO_WHO_PROCESS: libc::c_int = 1;
    const IOPRIO_IDLE: libc::c_int = 3 << 13;
    // SAFETY: どちらもこのスレッドの優先度だけを変える。渡すポインタは呼び出しの間だけ生きる局所変数。
    unsafe {
        let param: libc::sched_param = std::mem::zeroed();
        libc::sched_setscheduler(0, libc::SCHED_IDLE, &raw const param);
        libc::syscall(libc::SYS_ioprio_set, IOPRIO_WHO_PROCESS, 0, IOPRIO_IDLE);
    }
}

struct Work {
    place: PathBuf,
    index: Arc<FolderIndex>,
    /// まだ聴いていないもの。
    new: VecDeque<NodeId>,
    /// 前に聴いたもの (変わっていないかを見る)。
    known: VecDeque<NodeId>,
    /// 聴いて、まだ知らせていない分。
    fresh: Vec<(NodeId, SoundFacts)>,
}

struct Ears {
    store: Store,
    inbox: Receiver<Place>,
    rest: Arc<AtomicBool>,
    out: Arc<dyn BackgroundDispatcher>,
    queue: VecDeque<Work>,
}

impl Ears {
    fn run(mut self) {
        let mut told = Instant::now();
        loop {
            if self.queue.is_empty() {
                let Ok(place) = self.inbox.recv() else { return };
                self.take(place);
            }
            loop {
                match self.inbox.try_recv() {
                    Ok(place) => self.take(place),
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => return,
                }
            }
            if self.rest.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(300));
                continue;
            }
            let Some(mut work) = self.queue.pop_front() else { continue };
            self.step(&mut work);
            let done = work.new.is_empty() && work.known.is_empty();
            if done || told.elapsed() >= REPORT {
                let fresh = std::mem::take(&mut work.fresh);
                self.tell(&work, fresh);
                told = Instant::now();
            }
            if !done {
                self.queue.push_front(work);
            }
        }
    }

    fn take(&mut self, place: Place) {
        // 途中の分は、もう store にある。
        self.queue.retain(|w| w.place != place.root);
        let Some(index) = place.index else { return };
        let (mut new, mut known, mut facts) = (VecDeque::new(), VecDeque::new(), Vec::new());
        for id in index.sounds() {
            let heard = self.store.get(&id_of(&index.path(id)));
            if heard.is_some() { &mut known } else { &mut new }.push_back(id);
            facts.extend(heard.and_then(|h| Some((id, h.facts?))));
        }
        let work = Work { place: place.root, index, new, known, fresh: Vec::new() };
        self.tell(&work, facts);
        self.queue.push_back(work);
    }

    /// 次の何本かを聴く。
    fn step(&mut self, work: &mut Work) {
        let mut jobs: Vec<(NodeId, PathBuf, Id, Stamp)> = Vec::new();
        // 変わっていないものを飛ばすだけの所は、まとめて進める。
        let began = Instant::now();
        while jobs.len() < THREADS * 4 && began.elapsed() < Duration::from_millis(200) {
            let Some(id) = work.new.pop_front().or_else(|| work.known.pop_front()) else { break };
            let path = work.index.path(id);
            let (key, Some(stamp)) = (id_of(&path), Stamp::of(&path)) else { continue };
            if self.store.get(&key).is_none_or(|h| h.stamp != stamp) {
                jobs.push((id, path, key, stamp));
            }
        }
        let share = jobs.len().div_ceil(THREADS).max(1);
        let rest = &*self.rest;
        let heard: Vec<(NodeId, Id, Option<Heard>)> = std::thread::scope(|s| {
            let hands: Vec<_> = jobs
                .chunks(share)
                .map(|jobs| s.spawn(|| jobs.iter().map(|(id, path, key, stamp)| (*id, *key, hear(path, *stamp, rest))).collect::<Vec<_>>()))
                .collect();
            hands.into_iter().filter_map(|h| h.join().ok()).flatten().collect()
        });
        let mut rows: Vec<(Id, Heard)> = Vec::new();
        for (id, key, heard) in heard {
            let Some(heard) = heard else {
                work.new.push_front(id);
                continue;
            };
            work.fresh.extend(heard.facts.map(|facts| (id, facts)));
            rows.push((key, heard));
        }
        if !rows.is_empty() {
            self.store.put(&rows);
        }
    }

    fn tell(&self, work: &Work, facts: Vec<(NodeId, SoundFacts)>) {
        let ev = BrowserEvent::Heard { root: work.place.clone(), index: Arc::clone(&work.index), facts, left: work.new.len() };
        self.out.send(AppEvent::Browser(ev));
    }
}

/// `None` = 途中で休むことになった (後で聴き直す)。
fn hear(path: &std::path::Path, stamp: Stamp, rest: &AtomicBool) -> Option<Heard> {
    // 壊れたファイルで decoder が落ちても、ほかの素材は聴く。
    let heard = std::panic::catch_unwind(|| listen(path, &|| !rest.load(Ordering::Relaxed)));
    if matches!(heard, Ok(Err(DecodeError::Cancelled))) {
        return None;
    }
    Some(Heard { stamp, facts: heard.ok().and_then(Result::ok) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dispatcher::RecordingDispatcher;

    fn write_hit(path: &std::path::Path, secs: f32) {
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut out = hound::WavWriter::create(path, spec).unwrap();
        for i in 0..(secs * 48_000.0) as usize {
            let t = i as f32 / 48_000.0;
            out.write_sample(((-t * 20.0).exp() * (t * 380.0).sin() * 20_000.0) as i16).unwrap();
        }
        out.finalize().unwrap();
    }

    /// 2 度目の起動では残してあったものがすぐ届き、変わったファイルだけを聴き直す。
    #[test]
    fn what_was_heard_is_kept_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("素材");
        std::fs::create_dir(&root).unwrap();
        write_hit(&root.join("a.wav"), 0.5);
        write_hit(&root.join("b.wav"), 0.5);
        std::fs::write(root.join("broken.wav"), b"RIFF????").unwrap();
        // (1 件ずつの知らせの大きさ、最後の長さの並び)
        let hear_all = || {
            let sent = RecordingDispatcher::new();
            let listener = Listener::start(Some(dir.path().join("facts")), sent.clone());
            let index = Arc::new(crate::browser_index::scan(&root, &mut |_| true).unwrap());
            let mut facts = index.named_facts();
            listener.send(Place { root: root.clone(), index: Some(Arc::clone(&index)) });
            let (mut sizes, limit) = (Vec::new(), Instant::now() + Duration::from_secs(20));
            loop {
                assert!(Instant::now() < limit, "聴き終わらない");
                std::thread::sleep(Duration::from_millis(5));
                for ev in sent.drain() {
                    let AppEvent::Browser(BrowserEvent::Heard { facts: heard, .. }) = ev else { continue };
                    index.hear(&mut facts, &heard);
                    sizes.push(heard.len());
                }
                // 残してあった分と、聴いた分。
                if sizes.len() == 2 {
                    let secs: Vec<Option<f32>> = index.sounds().map(|id| crate::browser_index::Placed { index: &index, facts: &facts }.facts(id).secs).collect();
                    return (sizes, secs);
                }
            }
        };
        assert_eq!(hear_all(), (vec![0, 2], vec![Some(0.5), Some(0.5), None]));
        write_hit(&root.join("b.wav"), 0.75);
        assert_eq!(hear_all(), (vec![2, 1], vec![Some(0.5), Some(0.75), None]));
        assert_eq!(hear_all(), (vec![2, 0], vec![Some(0.5), Some(0.75), None]));
    }
}
