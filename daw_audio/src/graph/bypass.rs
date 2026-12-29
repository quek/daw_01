//! バイパス中のプラグイン: 鳴り止むまで裏で回し (出力は捨てる)、鳴り止んだら休ませる。
//!
//! いきなり止めると、溜めた音 (ディレイの繰り返し・残響) がプラグインの中に残り、バイパスを解いたときに、止めた時の続きが
//! 鳴る。休ませるときと、鳴り止む前に解いたときは、プラグインに溜めた音を捨てさせる ([`RUN_REST`] / [`RUN_FRESH`])。それでも
//! 捨てないプラグインと、捨てさせる口の無い LV2 は、回しておくことで古い音が残らない。

use std::sync::atomic::{AtomicU64, Ordering};

use common::process_data::{EventKind, ProcessData, RUN_REST};

use super::execute::{dispatch_bounded, set_pd_transport};
use super::program::{ProgramCtx, mute_aux_outs, usable_plugin};
use super::voices::VoiceTable;
use crate::sequencer::TimedNoteEvent;

/// 無音がこれだけ続いたら、鳴り止んだとみなす (秒)。ディレイの繰り返しの間隔より長く。押したままのノートがある間は
/// 数えない (音を出さないアルペジエータも、そのノートで動いている)。
const QUIET_SECS: u32 = 5;
/// 鳴り止まないプラグインを回す上限 (秒)。
const MAX_SECS: u32 = 30;
/// これより小さければ無音とみなす (-60 dB)。
const SILENT: f32 = 0.001;

/// プラグインの中に、溜めた音があるか。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Life {
    /// 無い (まだ回していない・休ませた)。
    Resting,
    /// 鳴らしている。
    Playing,
    /// バイパス中で、鳴り止むのを待っている。`frames` = 回した長さ、`quiet` = 続いている無音 (どちらもサンプル)。
    Ringing { frames: u32, quiet: u32 },
}

/// 読み込んだプラグイン 1 つの [`Life`]。schedule ではなくプラグインと一緒に持つ (焼き込みの間だけ曲から外れる
/// トラックのプラグインも、溜めた音は持ったまま)。書くのは、そのブロックでそのプラグインを受け持つスレッドだけ。
#[derive(Debug, Default)]
pub struct LifeCell(AtomicU64);

impl LifeCell {
    const PLAYING: u64 = 1;
    const RINGING: u64 = 1 << 63;

    pub fn get(&self) -> Life {
        match self.0.load(Ordering::Acquire) {
            0 => Life::Resting,
            Self::PLAYING => Life::Playing,
            v => Life::Ringing { frames: ((v & !Self::RINGING) >> 32) as u32, quiet: v as u32 },
        }
    }

    pub fn set(&self, life: Life) {
        let v = match life {
            Life::Resting => 0,
            Life::Playing => Self::PLAYING,
            Life::Ringing { frames, quiet } => Self::RINGING | (u64::from(frames) << 32) | u64::from(quiet),
        };
        self.0.store(v, Ordering::Release);
    }
}

/// バイパス中の 1 ブロック。ここへ来た `notes` のうち、note-off だけを渡す。
/// `rings` が `false` の物は回さない ([`super::program::ChainOp::Bypassed`])。
pub(super) fn ring_out(device_id: u64, voices: &mut VoiceTable, rings: bool, notes: &[TimedNoteEvent], path: u64, ctx: &ProgramCtx<'_>) {
    let now = ctx.buffer_secs();
    voices.skip(path, now, notes);
    if !rings && let Some(entry) = ctx.plugin_refs.get(&device_id) {
        entry.life.set(Life::Resting);
    }
    let Some((entry, lease, ws)) = usable_plugin(ctx, device_id) else { return mute_aux_outs(ctx, device_id) };
    if !ctx.native.rings_bypassed {
        return mute_aux_outs(ctx, device_id);
    }
    let (frames, quiet) = match entry.life.get() {
        Life::Resting => return mute_aux_outs(ctx, device_id),
        Life::Playing => (0, 0),
        Life::Ringing { frames, quiet } => (frames, quiet),
    };
    let pd = entry.plugin_ref.data_mut();
    pd.prepare();
    pd.frames = ctx.frames;
    pd.sample_rate = ctx.sample_rate;
    let rate = ctx.sample_rate;
    if quiet >= QUIET_SECS * rate || frames >= MAX_SECS * rate {
        pd.run = RUN_REST;
        if dispatch_bounded(lease, ws, entry) {
            entry.life.set(Life::Resting);
        }
        return;
    }
    set_pd_transport(pd, ctx.song, &ctx.plugin_transport(0));
    let n = ctx.frames;
    if frames + n >= MAX_SECS * rate {
        // 押したままのノート。離してから休ませる。
        voices.let_go(now);
    }
    voices.hear(path, now, |v| pd.push_note_off(0, v.key, v.channel, v.note_id));
    voices.expire(now);
    for ch in &mut pd.buffer_in {
        ch[..ctx.frames as usize].fill(0.0);
    }
    if !dispatch_bounded(lease, ws, entry) {
        voices.unheard();
        // 処理に失敗し続ける plugin も、上限で休ませる。
        entry.life.set(Life::Ringing { frames: frames + n, quiet });
        return;
    }
    for ev in &pd.events_out[..(pd.n_events_out as usize).min(pd.events_out.len())] {
        if ev.kind == EventKind::NoteEnd {
            voices.note_end(ev.note_id, ev.key, now);
        }
    }
    let quiet = if voices.holds() || !is_silent(pd) { 0 } else { quiet + n };
    entry.life.set(Life::Ringing { frames: frames + n, quiet });
    pd.aux_out_active.fill(0);
}

/// 直前のブロックの出力が、パラアウトも含めて無音か。
fn is_silent(pd: &ProcessData) -> bool {
    let aux = pd.buffer_aux_out.iter().zip(&pd.aux_out_active).filter(|(_, active)| **active != 0).map(|(buf, _)| buf);
    let mut channels = std::iter::once(&pd.buffer_out).chain(aux).flatten();
    channels.all(|ch| ch[..pd.frames as usize].iter().all(|x| x.abs() < SILENT))
}
