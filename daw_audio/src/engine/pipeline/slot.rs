//! 描き溜める 1 ブロックぶんの器。

use super::*;
use crate::launcher::BlockTakes;
use common::mod_plane::Wrapped;

/// 可視化 device の音を、聞こえる時まで slot に置く。
pub(super) struct ScopeCapture {
    bufs: Box<[UnsafeCell<[f32; 2 * MAX_FRAMES]>]>,
    frames: [AtomicU32; MAX_DEVICE_SCOPES],
}

// SAFETY: 番号 `k` へ書く手は 1 つ (device id は曲に 1 つ)。読むのはブロックが終わった後の進行役だけ。
unsafe impl Sync for ScopeCapture {}

impl ScopeCapture {
    pub(super) fn new() -> Self {
        Self {
            bufs: (0..MAX_DEVICE_SCOPES).map(|_| UnsafeCell::new([0.0; 2 * MAX_FRAMES])).collect(),
            frames: std::array::from_fn(|_| AtomicU32::new(0)),
        }
    }

    pub(super) fn clear(&self) {
        for f in &self.frames {
            f.store(0, Ordering::Relaxed);
        }
    }

    /// slot の見出しを `watch` に揃え (r.md #129 §11.2、変わった slot だけ)、溜めた音を出す (ブロックが終わった後だけ)。
    pub(super) fn flush(&self, ds: &mut DeviceScopeCtx<'_>, project: ProjectKey, watch: &[u64; MAX_DEVICE_SCOPES]) {
        for (k, (header, &id)) in ds.headers.iter_mut().zip(watch).enumerate() {
            if *header != (project, id) {
                ds.bridge.set_slot(k, project, id);
                *header = (project, id);
            }
        }
        for (k, (buf, frames)) in self.bufs.iter().zip(&self.frames).enumerate() {
            let n = frames.load(Ordering::Acquire) as usize;
            if n > 0 {
                // SAFETY: 型の doc。
                let (l, r) = unsafe { &*buf.get() }.split_at(MAX_FRAMES);
                ds.bridge.write_block(k, &l[..n], &r[..n]);
            }
        }
    }
}

impl ScopeSink for ScopeCapture {
    fn write_block(&self, k: usize, l: &[f32], r: &[f32]) {
        let Some(buf) = self.bufs.get(k) else { return };
        let n = l.len().min(r.len()).min(MAX_FRAMES);
        // SAFETY: 型の doc。
        let (dl, dr) = unsafe { &mut *buf.get() }.split_at_mut(MAX_FRAMES);
        dl[..n].copy_from_slice(&l[..n]);
        dr[..n].copy_from_slice(&r[..n]);
        self.frames[k].store(n as u32, Ordering::Release);
    }
}

/// ブロック 1 つの器と、その観測値。
pub(super) struct BlockSlot {
    pub(super) outs: Vec<TrackOut>,
    pub(super) l: Vec<f32>,
    pub(super) r: Vec<f32>,
    pub(super) meters: MasterMeters,
    pub(super) mods: ModBlock,
    pub(super) launcher: LauncherBlock,
    pub(super) takes: BlockTakes,
    /// 計画した曲の索引 (`outs` の行の並び)。出し終えたら手放す。
    pub(super) index: Option<Arc<SongIndex>>,
    /// `(トラックの id, ノート)`。
    pub(super) previews: Vec<(u32, NoteTransition)>,
    pub(super) live_notes: LiveNotes,
    pub(super) live: LiveTracks,
    pub(super) scope: ScopeCapture,
    pub(super) scope_watch: [u64; MAX_DEVICE_SCOPES],
    pub(super) cancelled: AtomicBool,
    /// 出す順番 (`RenderCtx::due`)。
    pub(super) due: u32,
    /// 手を流した (曲があり count-in でない)。
    pub(super) rendered: bool,
    pub(super) frames: usize,
    pub(super) playing: bool,
    /// 頭の位置。
    pub(super) playhead: u64,
    pub(super) beat: f64,
    /// 末尾の位置 (ループの折返しを含む) = 画面へ出す位置。
    pub(super) end_playhead: u64,
    pub(super) end_beat: f64,
    /// 末尾まで描いた拍 (折り返す前)。次に続くブロックの `beat` と同じ値。
    pub(super) tail_beat: f64,
    pub(super) preroll: u64,
    pub(super) bpm: f32,
    /// クリックを鳴らす。`click_at` = count-in の数え始めからの、頭の位置。
    pub(super) click: bool,
    pub(super) click_at: u64,
    /// 計画したときの master の遅延補償と拍子。
    pub(super) latency: u32,
    pub(super) time_sig: (u8, u8),
    /// 頭の時点の [`Pipeline::tempo_epoch`] と、ランチャーが跳んだ量の累計。
    pub(super) tempo_epoch: u64,
    pub(super) jumped: f64,
    pub(super) wrapped: Wrapped,
    /// 頭の時点の [`Pipeline::rest`]。
    pub(super) rest: usize,
    /// 末尾の後の、同じ回の残り (frames)。`0` = 回の最後のブロック。
    pub(super) left: usize,
    /// その場で描くとき (pool が無い) の、この回の入力の中の位置。
    pub(super) input_at: usize,
    /// 末尾で位置が跳ぶ (ループの折返し / count-in の終わり)。
    pub(super) cut: bool,
    /// このブロックで曲末に着いて止まる。
    pub(super) ends: bool,
    /// `ends` のとき: 走り出した位置がもう曲末かその後ろだった (`ProjectTelemetry::stopped_past_end`)。
    pub(super) past_end: bool,
    pub(super) flush_notes: FlushNotes,
    pub(super) clear_ledger: bool,
    /// シークして最初のブロック: 前の位置で鳴りかけのクリックを捨ててから出す。
    pub(super) drop_click: bool,
    /// 巻き戻しの前に残した、最後の 1 回のブロック。
    pub(super) last: bool,
    /// 頭の時点の、fade-out の `(進んだ frames, 長さ)`。
    pub(super) fade_out: Option<(usize, usize)>,
    pub(super) fade_in: bool,
    /// 計画したときの [`Pipeline::opened`]。
    pub(super) opened: u64,
}

impl BlockSlot {
    pub(super) fn new(max_frames: usize) -> Self {
        Self {
            outs: Vec::new(),
            l: vec![0.0; max_frames],
            r: vec![0.0; max_frames],
            meters: MasterMeters::new(),
            mods: ModBlock::default(),
            launcher: LauncherBlock::default(),
            takes: BlockTakes::default(),
            index: None,
            previews: Vec::with_capacity(MAX_PREVIEWS),
            live_notes: LiveNotes::with_capacity(MAX_PREVIEWS),
            live: LiveTracks::default(),
            scope: ScopeCapture::new(),
            scope_watch: [0; MAX_DEVICE_SCOPES],
            cancelled: AtomicBool::new(false),
            due: 0,
            rendered: false,
            frames: 0,
            playing: false,
            playhead: 0,
            beat: 0.0,
            end_playhead: 0,
            end_beat: 0.0,
            tail_beat: 0.0,
            preroll: 0,
            bpm: 120.0,
            click: false,
            click_at: 0,
            latency: 0,
            time_sig: (4, 4),
            tempo_epoch: 0,
            jumped: 0.0,
            wrapped: Wrapped::default(),
            rest: 0,
            left: 0,
            input_at: 0,
            cut: false,
            ends: false,
            past_end: false,
            flush_notes: FlushNotes::Keep,
            clear_ledger: false,
            drop_click: false,
            last: false,
            fade_out: None,
            fade_in: false,
            opened: 0,
        }
    }

    pub(super) fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// 音の中身を無音にする (メーターと tap も)。
    pub(super) fn silence(&mut self) {
        let n = self.frames;
        self.l[..n].fill(0.0);
        self.r[..n].fill(0.0);
        self.outs.iter_mut().for_each(TrackOut::silence);
    }

    /// `from` フレーム目から、長さ `len` のフェードの `at` フレーム目以降を掛けて無音へ落とす。
    pub(super) fn fade_tail(&mut self, from: usize, at: usize, len: usize) {
        let n = self.frames;
        for (k, (l, r)) in self.l[from..n].iter_mut().zip(&mut self.r[from..n]).enumerate() {
            let g = 1.0 - ((at + k) as f32 / len as f32).min(1.0);
            *l *= g;
            *r *= g;
        }
    }

    /// 頭から [`FADE_MS`] で立ち上げる。
    pub(super) fn fade_head(&mut self, sample_rate: u32) {
        let len = (sample_rate as usize * FADE_MS / 1000).clamp(1, self.frames.max(1));
        for (k, (l, r)) in self.l[..len].iter_mut().zip(&mut self.r[..len]).enumerate() {
            let g = k as f32 / len as f32;
            *l *= g;
            *r *= g;
        }
    }
}

/// ブロックの番号 → 器の番号。
pub(super) fn slot_index(seq: u64) -> usize {
    (seq % BLOCK_SLOTS as u64) as usize
}
