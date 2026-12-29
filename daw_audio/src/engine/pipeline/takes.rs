//! セルへの録音の台帳 (`crate::launcher`) と描き溜めをつなぐ: 出した音の範囲を伝え、捨てたブロックで起きた切り替えを戻す。

use super::*;
use crate::launcher::HeardPiece;

impl ProjectRt {
    /// ブロック `seq` の `offset` から `frames` フレームを、この回の `at` フレーム目から出した。
    pub(super) fn hear_takes(
        &mut self,
        io: crate::device::input::DeviceIo<'_>,
        seq: u64,
        (offset, frames): (usize, usize),
        at: usize,
        sample_rate: u32,
    ) {
        let slot = &self.pipe.slots[slot_index(seq)];
        let piece = HeardPiece {
            offset,
            frames,
            out_frame: io.out_frame + at as u64,
            late: u64::from(io.output_latency_frames) + u64::from(slot.latency),
            input_late: u64::from(io.input_latency_frames),
            clock: io.clock,
            sample_rate,
        };
        self.launcher.hear_takes(&slot.takes, piece);
    }

    /// `first` 以後の、これから捨てるブロックで起きた録音の切り替えを、新しい方から戻す (拍は、そのブロックを計画した時点の物なので、
    /// ランチャーの時計もそこへ戻しながら)。
    pub(super) fn undo_takes(&mut self, first: u64) {
        if self.launcher.takes_idle() {
            return;
        }
        for seq in (first..self.pipe.next).rev() {
            let slot = &mut self.pipe.slots[slot_index(seq)];
            if !slot.is_cancelled() {
                self.launcher.rewind_to(slot.jumped);
                self.launcher.undo_takes(&mut slot.takes);
            }
        }
    }
}
