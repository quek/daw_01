//! 遅延線 (音とつまみの値)。長さは確保するとき (off-RT) に決まり、RT は変えない。

/// 遅延線の使い方 1 つ: どの線で何サンプル遅らせるか。op が持つ。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Delay {
    /// 線の置き場 (`Schedule::delay_lines` / `ChainProgram::delay_lines`) の index。
    pub line: u32,
    /// 線の長さ。
    pub frames: u32,
}

impl Delay {
    /// `frames` だけ遅らせる線を `lines` に確保し、`keys` に状態移送の鍵 `key` を並べる (off-RT)。
    /// 遅らせないなら線を置かず `None`。
    pub fn alloc<K>(lines: &mut Vec<DelayLine>, keys: &mut Vec<K>, key: K, frames: u32) -> Option<Self> {
        (frames > 0).then(|| {
            let line = lines.len() as u32;
            lines.push(DelayLine::new(frames as usize));
            keys.push(key);
            Self { line, frames }
        })
    }

    pub fn line(self, lines: &mut [DelayLine]) -> Option<&mut DelayLine> {
        lines.get_mut(self.line as usize)
    }

    /// `l` / `r` をその場で遅らせる。
    pub fn run(self, lines: &mut [DelayLine], l: &mut [f32], r: &mut [f32]) {
        if let Some(line) = self.line(lines) {
            line.step_in_place(l, r);
        }
    }
}

/// 遅延線: 入れた物が、長さぶん後に出る。既定はステレオの音で、出てくるまでは無音。
pub struct DelayLine<T = (f32, f32)> {
    /// 直近に入れた物 (長さ = 遅延)。`next` が最古。
    past: Vec<T>,
    next: usize,
}

impl DelayLine {
    /// `frames` (> 0) サンプル遅らせる線。
    #[must_use]
    pub fn new(frames: usize) -> Self {
        Self::filled(frames, (0.0, 0.0))
    }

    /// 1 サンプル入れ、長さぶん前の音を返す。
    #[inline]
    pub fn tick(&mut self, l: f32, r: f32) -> (f32, f32) {
        self.push((l, r))
    }

    /// `l` / `r` をその場で遅らせる。
    pub fn step_in_place(&mut self, l: &mut [f32], r: &mut [f32]) {
        for (l, r) in l.iter_mut().zip(r) {
            (*l, *r) = self.tick(*l, *r);
        }
    }

    /// 入れるだけ (出てくる音は使わない)。
    pub fn feed(&mut self, l: &[f32], r: &[f32]) {
        for (l, r) in l.iter().zip(r) {
            self.push((*l, *r));
        }
    }
}

impl<T: Copy> DelayLine<T> {
    /// `frames` (> 0) 個遅らせる線。それまでは `value` が出る。
    #[must_use]
    pub fn filled(frames: usize, value: T) -> Self {
        debug_assert!(frames > 0, "遅らせないなら線を置かない");
        Self { past: vec![value; frames], next: 0 }
    }

    pub fn len(&self) -> usize {
        self.past.len()
    }

    /// 中身を全部 `value` にする。
    pub fn fill(&mut self, value: T) {
        self.past.fill(value);
    }

    /// 次に出てくる物。
    pub fn oldest(&self) -> T {
        self.past[self.next]
    }

    /// 最後に入れた物。
    pub fn newest(&self) -> T {
        self.past[self.next.checked_sub(1).unwrap_or(self.past.len() - 1)]
    }

    /// 1 つ入れ、長さぶん前の物を返す。
    #[inline]
    pub fn push(&mut self, value: T) -> T {
        let out = std::mem::replace(&mut self.past[self.next], value);
        self.next = if self.next + 1 == self.past.len() { 0 } else { self.next + 1 };
        out
    }

    /// 再 compile 跨ぎの状態移送 (RT 上、確保も解放もしない)。`self` は一色に満ちたもの (音なら無音)。長さが同じなら中身を
    /// 交換する。違えば、`old` の過去のうち新しい方から入るだけを写す (無音のまま始めると、新しい遅れの長さぶん音が途切れる)。
    pub fn adopt(&mut self, old: &mut Self) {
        let (len, old_len) = (self.past.len(), old.past.len());
        if len == old_len {
            std::mem::swap(self, old);
            return;
        }
        let n = len.min(old_len);
        // `old` を古い順に読むと `past[next..]` → `past[..next]`。その最後の `n` 個を、この線の最後に置く。
        let (newer, older) = old.past.split_at(old.next);
        let tail = newer.len().min(n);
        self.past[len - tail..].copy_from_slice(&newer[newer.len() - tail..]);
        self.past[len - n..len - tail].copy_from_slice(&older[older.len() - (n - tail)..]);
        self.next = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `input` を線へ通した出力 (右は左の符号違い)。
    fn through(line: &mut DelayLine, input: &[f32]) -> Vec<f32> {
        let (mut l, mut r) = (input.to_vec(), input.iter().map(|x| -x).collect::<Vec<_>>());
        line.step_in_place(&mut l, &mut r);
        assert!(l.iter().zip(&r).all(|(l, r)| *l == -r));
        l
    }

    #[test]
    fn 入れた音が長さぶん後に出る() {
        let mut line = DelayLine::new(3);
        assert_eq!(through(&mut line, &[1.0, 2.0]), [0.0, 0.0]);
        assert_eq!(through(&mut line, &[3.0, 4.0, 5.0, 6.0]), [0.0, 1.0, 2.0, 3.0]);
    }

    /// 走っている途中で長さが変わっても、手元にある過去は途切れずに出る。
    #[test]
    fn 長さが変わっても手元の過去は続きから出る() {
        for (len, want) in [(3, [4.0, 5.0, 6.0, 7.0, 8.0]), (5, [0.0, 0.0, 4.0, 5.0, 6.0]), (2, [5.0, 6.0, 7.0, 8.0, 9.0])] {
            let mut old = DelayLine::new(3);
            through(&mut old, &[1.0, 2.0, 3.0, 4.0, 5.0, 6.0]);
            let mut line = DelayLine::new(len);
            line.adopt(&mut old);
            assert_eq!(through(&mut line, &[7.0, 8.0, 9.0, 10.0, 11.0]), want, "長さ {len}");
        }
    }
}
