//! バイパス中のプラグイン: 鳴り止むまで裏で回し (出力は捨てる)、鳴り止んだら休ませる。
//!
//! いきなり止めると、溜めた音 (ディレイの繰り返し・残響) がプラグインの中に残り、バイパスを解いたときに、止めた時の続きが
//! 鳴る。休ませるときと、鳴り止む前に解いたときは、プラグインに溜めた音を捨てさせる ([`RUN_REST`] / [`RUN_FRESH`])。それでも
//! 捨てないプラグインと、捨てさせる口の無い LV2 は、回しておくことで古い音が残らない。

use common::process_data::{EventKind, ProcessData, RUN_REST};

use super::execute::{dispatch_bounded, set_pd_transport};
use super::program::{ProgramCtx, mute_aux_outs, usable_plugin};
use super::voices::VoiceTable;
use crate::sequencer::TimedNoteEvent;

/// 無音がこれだけ続いたら、鳴り止んだとみなす (秒)。ディレイの繰り返しの間隔より長く。
const QUIET_SECS: u64 = 5;
/// 鳴り止まないプラグインを回す上限 (秒)。
const MAX_SECS: u64 = 30;
/// これより小さければ無音とみなす (-60 dB)。
const SILENT: f32 = 0.001;

/// プラグインの中に、溜めた音があるか。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Life {
    /// 無い (まだ回していない・休ませた)。
    #[default]
    Resting,
    /// 鳴らしている。
    Playing,
    /// バイパス中で、鳴り止むのを待っている。`frames` = 回した長さ、`quiet` = 続いている無音 (どちらもサンプル)。
    Ringing { frames: u64, quiet: u64 },
}

/// バイパス中の 1 ブロック。ここへ来た `notes` のうち、note-off だけを渡す。
pub(super) fn ring_out(device_id: u64, voices: &mut VoiceTable, life: &mut Life, notes: &[TimedNoteEvent], path: u64, ctx: &ProgramCtx<'_>) {
    let now = ctx.buffer_secs();
    voices.skip(path, now, notes);
    let (frames, quiet) = match *life {
        Life::Resting => return mute_aux_outs(ctx, device_id),
        Life::Playing => (0, 0),
        Life::Ringing { frames, quiet } => (frames, quiet),
    };
    let Some((entry, lease, ws)) = usable_plugin(ctx, device_id) else { return mute_aux_outs(ctx, device_id) };
    let pd = entry.plugin_ref.data_mut();
    pd.prepare();
    pd.frames = ctx.frames;
    pd.sample_rate = ctx.sample_rate;
    let rate = u64::from(ctx.sample_rate);
    if quiet >= QUIET_SECS * rate || frames >= MAX_SECS * rate {
        pd.run = RUN_REST;
        if dispatch_bounded(lease, ws, entry) {
            *life = Life::Resting;
        }
        return;
    }
    set_pd_transport(pd, ctx.song, &ctx.plugin_transport(0));
    let n = u64::from(ctx.frames);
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
        return;
    }
    for ev in &pd.events_out[..(pd.n_events_out as usize).min(pd.events_out.len())] {
        if ev.kind == EventKind::NoteEnd {
            voices.note_end(ev.note_id, ev.key, now);
        }
    }
    *life = Life::Ringing { frames: frames + n, quiet: if is_silent(pd) { quiet + n } else { 0 } };
    pd.aux_out_active.fill(0);
}

/// 直前のブロックの出力が、パラアウトも含めて無音か。
fn is_silent(pd: &ProcessData) -> bool {
    let aux = pd.buffer_aux_out.iter().zip(&pd.aux_out_active).filter(|(_, active)| **active != 0).map(|(buf, _)| buf);
    let mut channels = std::iter::once(&pd.buffer_out).chain(aux).flatten();
    channels.all(|ch| ch[..pd.frames as usize].iter().all(|x| x.abs() < SILENT))
}
