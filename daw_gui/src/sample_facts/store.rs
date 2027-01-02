//! 聴いた結果を残すファイル。素材 1 つが決まった長さの 1 件で、後から書いたものが勝つ。
//!
//! 追記だけで育て、古くなった件が半分を超えたら開くときに詰める。途中で切れた最後の 1 件は捨てる (次に聴き直すだけ)。

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use super::sound::SoundFacts;
use super::{Key, Shape, TagSet};

/// 聴き方 ([`super::sound`]) か書式を変えたら上げる (古いファイルは捨てて聴き直す)。
const VERSION: u16 = 1;
const MAGIC: &[u8; 6] = b"DAWSMP";
const HEAD: usize = 8;
const ROW: usize = 56;

pub type Id = [u8; 16];

#[must_use]
pub fn id_of(path: &Path) -> Id {
    use std::os::unix::ffi::OsStrExt;
    let hash = Sha256::digest(path.as_os_str().as_bytes());
    std::array::from_fn(|i| hash[i])
}

/// ファイルが前に聴いたときと同じかを見分ける印。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stamp {
    modified: i64,
    len: u64,
}

impl Stamp {
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(path).ok()?;
        Some(Self { modified: meta.mtime().wrapping_mul(1_000_000_000).wrapping_add(meta.mtime_nsec()), len: meta.len() })
    }
}

/// `facts` が `None` = 読めなかった (変わるまで読み直さない)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Heard {
    pub stamp: Stamp,
    pub facts: Option<SoundFacts>,
}

pub struct Store {
    rows: HashMap<Id, Heard>,
    /// 追記する先。作れなければ、この起動の間だけ覚える。
    file: Option<File>,
}

impl Store {
    #[must_use]
    pub fn open(path: Option<PathBuf>) -> Self {
        let Some(path) = path else { return Self { rows: HashMap::new(), file: None } };
        let bytes = std::fs::read(&path).unwrap_or_default();
        let body = bytes.strip_prefix(head().as_slice());
        let (rows, written) = body.map_or_else(|| (HashMap::new(), 0), |body| (body.as_chunks::<ROW>().0.iter().map(decode).collect(), body.len()));
        let rows: HashMap<Id, Heard> = rows;
        let fits = body.is_some() && written % ROW == 0 && written / ROW <= rows.len() * 2;
        let file = (if fits { Ok(()) } else { rewrite(&path, &rows) })
            .and_then(|()| std::fs::OpenOptions::new().append(true).open(&path))
            .inspect_err(|e| tracing::warn!(error = %e, path = %path.display(), "sample facts are not saved"))
            .ok();
        Self { rows, file }
    }

    #[must_use]
    pub fn get(&self, id: &Id) -> Option<&Heard> {
        self.rows.get(id)
    }

    pub fn put(&mut self, new: &[(Id, Heard)]) {
        let bytes: Vec<u8> = new.iter().flat_map(|(id, heard)| encode(id, heard)).collect();
        if let Some(Err(e)) = self.file.as_mut().map(|f| f.write_all(&bytes)) {
            tracing::warn!(error = %e, "sample facts are no longer saved");
            self.file = None;
        }
        self.rows.extend(new.iter().copied());
    }
}

fn head() -> [u8; HEAD] {
    let mut out = [0; HEAD];
    out[..6].copy_from_slice(MAGIC);
    out[6..].copy_from_slice(&VERSION.to_le_bytes());
    out
}

fn rewrite(path: &Path, rows: &HashMap<Id, Heard>) -> io::Result<()> {
    let mut bytes = head().to_vec();
    for (id, heard) in rows {
        bytes.extend(encode(id, heard));
    }
    common::atomic_file::write_replace(path, &bytes)
}

/// 無い値は 0 (BPM) / 0xff (調)。
fn encode(id: &Id, heard: &Heard) -> [u8; ROW] {
    let f = heard.facts.unwrap_or_default();
    let key = |k: Option<Key>| k.map_or(0xff, |k| k.tonic % 12 + 12 * k.minor.map_or(0, |m| 1 + u8::from(m)));
    let shape = match f.shape {
        None => 0,
        Some(Shape::Loop) => 1,
        Some(Shape::OneShot) => 2,
    };
    let mut out = [0; ROW];
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        out[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    put(id);
    put(&heard.stamp.modified.to_le_bytes());
    put(&heard.stamp.len.to_le_bytes());
    put(&f.secs.to_le_bytes());
    put(&f.marked_bpm.unwrap_or(0.0).to_le_bytes());
    put(&f.guessed_bpm.unwrap_or(0.0).to_le_bytes());
    put(&f.tags.0.to_le_bytes());
    put(&f.heard.to_le_bytes());
    put(&[shape, key(f.marked_key), key(f.guessed_key), u8::from(heard.facts.is_some())]);
    out
}

fn decode(row: &[u8; ROW]) -> (Id, Heard) {
    let mut at = 0;
    let mut take = |n: usize| {
        at += n;
        &row[at - n..at]
    };
    fn array<const N: usize>(bytes: &[u8]) -> [u8; N] {
        std::array::from_fn(|i| bytes[i])
    }
    let id = array(take(16));
    let stamp = Stamp { modified: i64::from_le_bytes(array(take(8))), len: u64::from_le_bytes(array(take(8))) };
    let mut number = || f32::from_le_bytes(array(take(4)));
    let secs = number();
    let bpm = |v: f32| (v > 0.0 && v.is_finite()).then_some(v);
    let (marked_bpm, guessed_bpm) = (bpm(number()), bpm(number()));
    let tags = TagSet(u32::from_le_bytes(array(take(4))));
    let heard = u16::from_le_bytes(array(take(2)));
    let last = take(4);
    let key = |b: u8| (b < 36).then(|| Key { tonic: b % 12, minor: [None, Some(false), Some(true)][usize::from(b / 12)] });
    let shape = [None, Some(Shape::Loop), Some(Shape::OneShot)].get(usize::from(last[0])).copied().flatten();
    let facts = SoundFacts { secs, shape, tags, marked_bpm, marked_key: key(last[1]), guessed_bpm, guessed_key: key(last[2]), heard };
    (id, Heard { stamp, facts: (last[3] != 0).then_some(facts) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sample_facts::Tag;

    #[test]
    fn rows_survive_reopening_a_torn_file_and_packing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("facts");
        let mut tags = TagSet::default();
        tags.add(Tag::Fx);
        let facts = SoundFacts {
            secs: 2.5,
            shape: Some(Shape::Loop),
            tags,
            marked_bpm: None,
            marked_key: Some(Key { tonic: 11, minor: None }),
            guessed_bpm: Some(93.5),
            guessed_key: Some(Key { tonic: 9, minor: Some(true) }),
            heard: 0x0fff,
        };
        let stamp = Stamp { modified: -5, len: 77 };
        let (a, b) = (id_of(Path::new("/a")), id_of(Path::new("/b")));
        let mut store = Store::open(Some(path.clone()));
        store.put(&[(a, Heard { stamp, facts: None }), (b, Heard { stamp, facts: None })]);
        // 後から書いたものが勝つ。
        for _ in 0..4 {
            store.put(&[(a, Heard { stamp, facts: Some(facts) })]);
        }
        drop(store);
        let mut torn = std::fs::read(&path).unwrap();
        torn.extend([1, 2, 3]);
        std::fs::write(&path, torn).unwrap();
        for _ in 0..2 {
            let store = Store::open(Some(path.clone()));
            assert_eq!(store.get(&a), Some(&Heard { stamp, facts: Some(facts) }));
            assert_eq!(store.get(&b), Some(&Heard { stamp, facts: None }));
            assert_eq!(std::fs::metadata(&path).unwrap().len() as usize, HEAD + 2 * ROW, "詰めていない");
        }
        // 別の版のファイルは読まない。
        std::fs::write(&path, b"DAWSMP\xff\xffxxxx").unwrap();
        assert!(Store::open(Some(path)).get(&a).is_none());
    }
}
