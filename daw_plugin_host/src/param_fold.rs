//! 変調の口が無い param (VST3 と LV2 の全部、CLAP の MODULATABLE でない物) に、レーンの値と変調を 1 本の値の列へ畳む。
//! どの点も「その時刻のレーンの値 + その時刻の変調」で、同じ時刻には 1 点だけ。変調前の値を混ぜると、点の間を直線で
//! つなぐプラグインでは値が往復し、最後の点だけを読むプラグインでは変調が消える。

/// 変調中の param の台帳。engine は変調中の param を毎 buffer 送ってくるので、来なくなった param = 変調が外れた。
/// プラグインに残った最後の変調を戻すために使う。
///
/// 印 (`seen` = 最後に変調が来た buffer の番号) は param ごとの表の側に置き、変調の event を捌くときに引いた行へ
/// そのまま書く (台帳のために引き直さない)。変調が無い間の費用は空の列を 1 回見るだけ。
pub struct ModLedger {
    epoch: u64,
    /// 直前の buffer で変調が来ていた param (`seen` がその番号)。
    active: Vec<u32>,
}

impl Default for ModLedger {
    fn default() -> Self {
        // 1 buffer に届く param は `MAX_PARAM_MODS` 以下。直前の分と今の分が同時に居る。
        Self { epoch: 1, active: Vec::with_capacity(2 * common::process_data::MAX_PARAM_MODS) }
    }
}

impl ModLedger {
    /// buffer の頭。`seen` の初期値 0 はどの buffer の番号にも、その 1 つ前にも一致しない。
    pub fn begin(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    /// 今の buffer の番号。
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// `param_id` に変調が来る。戻り値 = 直前の buffer には来ていなかった (掛かり始め)。
    #[inline]
    pub fn mark(&mut self, param_id: u32, seen: &mut u64) -> bool {
        let starts = *seen != self.epoch && *seen + 1 != self.epoch;
        if starts {
            self.active.push(param_id);
        }
        *seen = self.epoch;
        starts
    }

    /// 今の buffer に来る変調を全部 [`Self::mark`] した後、event を捌く前。`still(param, 今の番号)` は「今の buffer でも
    /// 来るか」を返し、来なければ変調を外す。
    pub fn settle(&mut self, mut still: impl FnMut(u32, u64) -> bool) {
        let epoch = self.epoch;
        self.active.retain(|&id| still(id, epoch));
    }

    /// 表から消えた param を忘れる。
    pub fn retain(&mut self, kept: impl Fn(u32) -> bool) {
        self.active.retain(|&id| kept(id));
    }
}

/// 1 つの param の、レーンの値と変調。
#[derive(Debug, Clone, Copy, Default)]
pub struct FoldedParam {
    /// 変調を畳む前の値。
    pub base: f64,
    /// いまの変調 (param の単位)。engine は値の変わった刻みだけを送るので、次が来るまで掛け続ける。
    offset: f64,
    /// 最後に変調が来た buffer ([`ModLedger`] の印)。
    mod_epoch: u64,
    /// [`ParamBoard`](crate::param_board::ParamBoard) の行。
    pub row: usize,
    /// 最後に積んだ点の (buffer, 時刻, 置き場)。
    last: Option<(u64, u32, usize)>,
}

impl FoldedParam {
    pub fn new(base: f64, row: usize) -> Self {
        Self { base, row, ..Self::default() }
    }

    /// 今の buffer に変調が来る ([`ModLedger::mark`])。
    #[inline]
    pub fn mark(&mut self, param_id: u32, ledger: &mut ModLedger) {
        if ledger.mark(param_id, &mut self.mod_epoch) {
            self.offset = 0.0;
        }
    }

    /// `epoch` の buffer に変調が来るか。
    pub fn is_modulated(&self, epoch: u64) -> bool {
        self.mod_epoch == epoch
    }

    /// 変調の量 (param の単位)。
    pub fn set_offset(&mut self, offset: f64) {
        self.offset = offset;
    }

    /// プラグインに渡す値。`held` = ユーザーが窓で掴んでいる (r.md #140: 変調を掛けず、手の値をそのまま鳴らす)。
    pub fn value(&self, epoch: u64, held: bool, (min, max): (f64, f64)) -> f64 {
        if held || !self.is_modulated(epoch) { self.base } else { (self.base + self.offset).clamp(min, max) }
    }

    /// `time` の点の置き場。同じ時刻の点がもうあれば、その場所 (書き換える)。無ければ `next` (足す)。
    pub fn place(&mut self, epoch: u64, time: u32, next: usize) -> usize {
        match self.last {
            Some((e, t, at)) if (e, t) == (epoch, time) => at,
            _ => {
                self.last = Some((epoch, time, next));
                next
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn 畳んだ値は範囲に収め_変調が来ない間と掴んでいる間は元の値() {
        let mut ledger = ModLedger::default();
        let mut p = FoldedParam::new(0.9, 0);
        let epoch = ledger.begin();
        p.mark(1, &mut ledger);
        p.set_offset(0.5);
        assert_eq!((p.value(epoch, false, (0.0, 1.0)), p.value(epoch, true, (0.0, 1.0))), (1.0, 0.9));
        let epoch = ledger.begin();
        assert_eq!(p.value(epoch, false, (0.0, 1.0)), 0.9);
    }
}
