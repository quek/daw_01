//! `.vstpreset` のファイル (SDK `source/vst/vstpresetfile.h` の「VST 3 Preset File Format Definition」)。
//!
//! ```text
//! "VST3" | version i32 | class id 32 文字 | 目次の位置 i64 | …中身… | "List" | 数 i32 | (id 4 文字 | 位置 i64 | 長さ i64)*
//! ```

use std::fs::File;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};

const HEADER: usize = 48;
/// プリセット 1 つの大きさの上限。
const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_CHUNKS: usize = 128;

#[derive(Debug, PartialEq)]
pub struct Vst3Preset {
    pub class_id: String,
    pub component: Vec<u8>,
    pub controller: Option<Vec<u8>>,
}

impl Vst3Preset {
    pub fn read(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        File::open(path)?.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        anyhow::ensure!(bytes.len() as u64 <= MAX_BYTES, "the preset file is too large");
        Self::parse(&bytes).context("not a VST3 preset file")
    }

    fn parse(bytes: &[u8]) -> Option<Self> {
        let class_id = class_id(bytes)?;
        let list = bytes.get(number(bytes, HEADER - 8)?..)?;
        let count = i32::from_le_bytes(*list.strip_prefix(b"List")?.first_chunk()?);
        let count = usize::try_from(count).ok()?.min(MAX_CHUNKS);
        let entries = list.get(8..)?.as_chunks::<20>().0.iter().take(count);
        let chunk = |id: &[u8; 4]| {
            let entry = entries.clone().find(|e| e.starts_with(id))?;
            let at = number(entry, 4)?;
            bytes.get(at..at.checked_add(number(entry, 12)?)?).map(<[u8]>::to_vec)
        };
        Some(Self { class_id, component: chunk(b"Comp")?, controller: chunk(b"Cont") })
    }
}

/// ファイルの頭だけを読んで、どのプラグインの物か。
pub fn class_id_of(path: &Path) -> Option<String> {
    let mut head = [0; HEADER];
    File::open(path).ok()?.read_exact(&mut head).ok()?;
    class_id(&head)
}

fn class_id(bytes: &[u8]) -> Option<String> {
    let id = bytes.strip_prefix(b"VST3")?.get(4..36)?;
    id.iter().all(u8::is_ascii_hexdigit).then(|| String::from_utf8_lossy(id).to_ascii_uppercase())
}

/// `at` からの i64。
fn number(bytes: &[u8], at: usize) -> Option<usize> {
    usize::try_from(i64::from_le_bytes(*bytes.get(at..)?.first_chunk()?)).ok()
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub(crate) fn file(class_id: &str, chunks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let mut out = [b"VST3".as_slice(), &1i32.to_le_bytes(), class_id.as_bytes(), &[0; 8]].concat();
        let mut list = [b"List".as_slice(), &(chunks.len() as i32).to_le_bytes()].concat();
        for (id, body) in chunks {
            list.extend([id.as_slice(), &(out.len() as i64).to_le_bytes(), &(body.len() as i64).to_le_bytes()].concat());
            out.extend(*body);
        }
        let at = (out.len() as i64).to_le_bytes();
        out[40..48].copy_from_slice(&at);
        out.extend(list);
        out
    }

    #[test]
    fn 中身を取り出し_壊れたファイルは断る() {
        let id = "0123456789abcdef0123456789ABCDEF";
        let good = file(id, &[(b"Info", b"<xml>"), (b"Cont", b"view"), (b"Comp", b"sound")]);
        let read = Vst3Preset::parse(&good).unwrap();
        assert_eq!((read.class_id.as_str(), &*read.component, read.controller.as_deref()), (&*id.to_uppercase(), &b"sound"[..], Some(&b"view"[..])));
        assert_eq!(Vst3Preset::parse(&file(id, &[(b"Cont", b"view")])), None);
        for cut in 0..good.len() {
            assert_eq!(Vst3Preset::parse(&good[..cut]), None, "{cut}");
        }
        // 位置と長さが、ファイルの外や負を指す。
        let list = usize::try_from(i64::from_le_bytes(*good[40..].first_chunk().unwrap())).unwrap();
        for (at, value) in [(40, -1), (40, i64::MAX), (list + 8 + 44, i64::MAX), (list + 8 + 52, i64::MAX), (list + 8 + 52, -1)] {
            let mut bad = good.clone();
            bad[at..at + 8].copy_from_slice(&value.to_le_bytes());
            assert_eq!(Vst3Preset::parse(&bad), None, "{at} {value}");
        }
    }
}
