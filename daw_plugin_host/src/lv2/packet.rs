//! 可変長のメッセージを SPSC の byte ring (rtrb) で運ぶ: `4 byte の長さ + 本体`。worker の依頼 / 応答
//! (`super::worker`) と、UI ⇄ DSP の atom (`super::ui`、`port + LV2_Atom` の形 — [`write_port_atom`] /
//! [`read_port_atom`]) が使う。どちらの端も確保もロックもしない (audio thread で使う)。

use lv2_sys::LV2_Atom;

const LEN: usize = std::mem::size_of::<u32>();

/// `parts` を連結したものを 1 つ積む。入らなければ積まずに `false`。packet は 1 回の commit で見えるようになる。
pub fn write(tx: &mut rtrb::Producer<u8>, parts: &[&[u8]]) -> bool {
    let n: usize = parts.iter().map(|p| p.len()).sum();
    let Ok(len) = u32::try_from(n) else {
        return false;
    };
    let Ok(mut chunk) = tx.write_chunk(LEN + n) else {
        return false;
    };
    let (a, b) = chunk.as_mut_slices();
    let mut dst = Split { a, b, at: 0 };
    dst.put(&len.to_ne_bytes());
    for p in parts {
        dst.put(p);
    }
    chunk.commit_all();
    true
}

/// 1 つ取り出して `out` の先頭に写し、長さを返す。`out` より大きい packet は読み捨てて次へ進む (届かない —
/// 呼び側は ring と同じ大きさの `out` を用意すれば起きない)。packet は 1 回の commit で積まれるので、長さが
/// 見えれば本体も揃っている。
pub fn read(rx: &mut rtrb::Consumer<u8>, out: &mut [u8]) -> Option<usize> {
    loop {
        let size = {
            let mut len = [0u8; LEN];
            let head = rx.read_chunk(LEN).ok()?;
            let (a, b) = head.as_slices();
            copy_split(a, b, 0, &mut len);
            u32::from_ne_bytes(len) as usize
        };
        let chunk = rx.read_chunk(LEN + size).ok()?;
        if size <= out.len() {
            let (a, b) = chunk.as_slices();
            copy_split(a, b, LEN, &mut out[..size]);
        }
        chunk.commit_all();
        if size <= out.len() {
            return Some(size);
        }
    }
}

/// UI ⇄ DSP の atom を 1 つ積む: `port` + `LV2_Atom` (size / type) + 本体。
pub fn write_port_atom(tx: &mut rtrb::Producer<u8>, port: u32, type_: u32, body: &[u8]) -> bool {
    let Ok(size) = u32::try_from(body.len()) else {
        return false;
    };
    write(tx, &[&port.to_ne_bytes(), &size.to_ne_bytes(), &type_.to_ne_bytes(), body])
}

/// [`write_port_atom`] で積んだものを 1 つ。`words` に読み、`(port, atom)` を返す — `atom` は `LV2_Atom` + 本体で、
/// **8 byte 境界に置く** (`atom.h`: atom は 64 bit 境界)。`port` の 4 byte の後ろが境界に来るよう 4 byte ずらして読む。
/// `words` は ring と同じ大きさ + 8 byte にしておく (読み捨てが起きない)。
pub fn read_port_atom<'a>(rx: &mut rtrb::Consumer<u8>, words: &'a mut [u64]) -> Option<(u32, &'a [u8])> {
    let bytes = words_as_bytes_mut(words);
    loop {
        let n = read(rx, &mut bytes[4..])?;
        if n >= LEN + std::mem::size_of::<LV2_Atom>() {
            let port = u32::from_ne_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
            return Some((port, &bytes[8..4 + n]));
        }
    }
}

/// u64 の配列 (8 byte 境界の buffer) を byte 列として見る。
pub fn words_as_bytes_mut(words: &mut [u64]) -> &mut [u8] {
    // SAFETY: 同じ領域を同じ長さの byte 列として見るだけ (u8 の align は u64 より緩い)。
    unsafe { std::slice::from_raw_parts_mut(words.as_mut_ptr().cast::<u8>(), std::mem::size_of_val(words)) }
}

/// ring の 2 つに割れた領域へ、順に書き込む。
struct Split<'a> {
    a: &'a mut [u8],
    b: &'a mut [u8],
    at: usize,
}

impl Split<'_> {
    fn put(&mut self, src: &[u8]) {
        let mut src = src;
        if self.at < self.a.len() {
            let k = src.len().min(self.a.len() - self.at);
            self.a[self.at..self.at + k].copy_from_slice(&src[..k]);
            self.at += k;
            src = &src[k..];
        }
        if !src.is_empty() {
            let off = self.at - self.a.len();
            self.b[off..off + src.len()].copy_from_slice(src);
            self.at += src.len();
        }
    }
}

/// ring の 2 つに割れた読み出し `(a, b)` の、先頭から `skip` byte 目以降を `out` へ写す (`out` の長さぶん)。
fn copy_split(a: &[u8], b: &[u8], skip: usize, out: &mut [u8]) {
    let mut written = 0;
    if skip < a.len() {
        let k = out.len().min(a.len() - skip);
        out[..k].copy_from_slice(&a[skip..skip + k]);
        written = k;
    }
    let rest = out.len() - written;
    if rest > 0 {
        let off = skip.saturating_sub(a.len());
        out[written..].copy_from_slice(&b[off..off + rest]);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packets_round_trip_across_the_ring_wrap() {
        let (mut tx, mut rx) = rtrb::RingBuffer::<u8>::new(32);
        let mut out = [0u8; 32];
        // 何周もさせて、長さと本体が ring の分かれ目をまたいでも崩れないこと (部品に分けて積んでも 1 つ)。
        for i in 0..50u8 {
            let body = [i, i.wrapping_add(1), i.wrapping_add(2)];
            assert!(write(&mut tx, &[&body[..1], &body[1..]]));
            assert_eq!(read(&mut rx, &mut out), Some(3));
            assert_eq!(&out[..3], &body);
        }
        assert_eq!(read(&mut rx, &mut out), None);
        // 入らない大きさは積まない。
        assert!(!write(&mut tx, &[&[0u8; 40]]));
        assert_eq!(read(&mut rx, &mut out), None);
        // 受け手の buffer より大きいものは読み捨てて次を返す。
        let mut small = [0u8; 2];
        assert!(write(&mut tx, &[&[1, 2, 3]]));
        assert!(write(&mut tx, &[&[9]]));
        assert_eq!(read(&mut rx, &mut small), Some(1));
        assert_eq!(small[0], 9);
    }

    #[test]
    fn port_atom_comes_back_8_byte_aligned() {
        let (mut tx, mut rx) = rtrb::RingBuffer::<u8>::new(64);
        let mut words = [0u64; 9];
        for round in 0..6u8 {
            assert!(write_port_atom(&mut tx, 7, 42, &[round, 2, 3]));
            let (port, atom) = read_port_atom(&mut rx, &mut words).unwrap();
            assert_eq!(port, 7);
            assert_eq!(atom.as_ptr() as usize % 8, 0);
            assert_eq!(&atom[..4], &3u32.to_ne_bytes());
            assert_eq!(&atom[4..8], &42u32.to_ne_bytes());
            assert_eq!(&atom[8..], &[round, 2, 3]);
        }
    }
}
