//! ブラウザの「場所」(ユーザーが足したフォルダ) の索引と検索 (`docs/plan_browser.md` §3)。画面も `AppData` も知らない。
//!
//! 走査は別スレッドで全部を 1 度に読む。索引に載るのは daw_01 が使えるファイルと、それを持つフォルダだけ。

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

/// 1 つの場所に載せる数の上限。
const MAX_NODES: usize = 300_000;
/// 走査する深さの上限。
const MAX_DEPTH: u32 = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum FileKind {
    Audio,
    Midi,
    Video,
    Image,
    /// daw_01 のプロジェクト。
    Project,
}

impl FileKind {
    /// 拡張子から決める。使えないファイルは `None`。
    #[must_use]
    pub fn of(path: &Path) -> Option<Self> {
        let ext = path.extension()?.to_str()?.to_ascii_lowercase();
        // mp4 は音声の取り込みも受けるので、動画を先に見る (取り込みの `import_files` と同じ順)。
        if crate::midi_import::looks_like_midi(path) {
            Some(Self::Midi)
        } else if crate::import_video::looks_like_video(path) {
            Some(Self::Video)
        } else if crate::import_image::is_supported_extension(path) {
            Some(Self::Image)
        } else if common::audio_decode::SUPPORTED_AUDIO_EXTENSIONS.contains(&ext.as_str()) {
            Some(Self::Audio)
        } else {
            (ext == "daw").then_some(Self::Project)
        }
    }
}

/// [`FileKind`] の集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct KindSet(u8);

impl KindSet {
    pub const ALL: Self = Self(u8::MAX);

    #[must_use]
    pub fn of(kinds: &[FileKind]) -> Self {
        Self(kinds.iter().fold(0, |bits, k| bits | 1 << *k as u8))
    }

    #[must_use]
    pub fn meets(self, other: Self) -> bool {
        self.0 & other.0 != 0
    }

    fn add(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

#[derive(Debug, PartialEq)]
struct Node {
    /// 場所からの相対パス (小文字、`/` 区切り)。検索の対象。
    key: Box<str>,
    name: Box<str>,
    parent: u32,
    /// `None` = フォルダ。
    kind: Option<FileKind>,
    children: Range<u32>,
    /// 自分と中身の種類。
    holds: KindSet,
}

/// 場所 1 つの索引。子は親の後ろに、兄弟どうし続けて並ぶ。
#[derive(Debug, PartialEq)]
pub struct FolderIndex {
    pub root: PathBuf,
    nodes: Vec<Node>,
    /// 上限に当たって、全部は載っていない。
    pub truncated: bool,
}

/// 索引の中の 1 件。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NodeId(u32);

impl NodeId {
    pub const ROOT: Self = Self(0);
}

impl FolderIndex {
    #[must_use]
    pub fn name(&self, id: NodeId) -> &str {
        &self.nodes[id.0 as usize].name
    }

    #[must_use]
    pub fn kind(&self, id: NodeId) -> Option<FileKind> {
        self.nodes[id.0 as usize].kind
    }

    #[must_use]
    pub fn path(&self, id: NodeId) -> PathBuf {
        let mut names = Vec::new();
        let mut at = id.0;
        while at != 0 {
            let node = &self.nodes[at as usize];
            names.push(&*node.name);
            at = node.parent;
        }
        let mut path = self.root.clone();
        path.extend(names.into_iter().rev());
        path
    }

    /// 入っているフォルダの、場所からの相対パス (場所の直下なら空)。
    #[must_use]
    pub fn folder(&self, id: NodeId) -> String {
        let mut names = Vec::new();
        let mut at = self.nodes[id.0 as usize].parent;
        while at != 0 {
            let node = &self.nodes[at as usize];
            names.push(&*node.name);
            at = node.parent;
        }
        names.reverse();
        names.join("/")
    }

    /// `id` の中身のうち、`kinds` のどれかを持つもの (フォルダが先、名前の自然順)。
    pub fn children(&self, id: NodeId, kinds: KindSet) -> impl Iterator<Item = NodeId> + '_ {
        let range = self.nodes[id.0 as usize].children.clone();
        range.filter(move |&i| self.nodes[i as usize].holds.meets(kinds)).map(NodeId)
    }

    /// `kinds` のファイルを 1 つでも持つか。
    #[must_use]
    pub fn holds(&self, kinds: KindSet) -> bool {
        self.nodes[0].holds.meets(kinds)
    }
}

fn entries(dir: &Path) -> Vec<(String, Option<FileKind>)> {
    let Ok(read) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut out: Vec<(String, Option<FileKind>)> = read
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().into_string().ok().filter(|n| !n.starts_with('.'))?;
            let kind = e.file_type().ok()?;
            let kind = if kind.is_symlink() { std::fs::metadata(e.path()).ok()?.file_type() } else { kind };
            if kind.is_dir() {
                return Some((name, None));
            }
            // パイプやデバイスは、開くと返ってこないことがある。
            FileKind::of(Path::new(&name)).filter(|_| kind.is_file()).map(|k| (name, Some(k)))
        })
        .collect();
    out.sort_by(|a, b| a.1.is_some().cmp(&b.1.is_some()).then_with(|| natural_cmp(&a.0, &b.0)));
    out
}

/// 同じフォルダを指すリンクの輪で、走査が終わらなくなるのを防ぐための名札。
fn folder_id(path: &Path) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}

/// `root` を読む。`keep_going` が false を返したら途中でやめて `None`。無いフォルダは空の索引。
pub fn scan(root: &Path, keep_going: &dyn Fn() -> bool) -> Option<FolderIndex> {
    let name = place_name(root);
    let node = |key: String, name: String, parent, kind: Option<FileKind>| Node {
        key: key.into(),
        name: name.into(),
        parent,
        kind,
        children: 0..0,
        holds: kind.map_or(KindSet::default(), |k| KindSet::of(&[k])),
    };
    let mut nodes = vec![node(String::new(), name, 0, None)];
    let mut dirs: std::collections::VecDeque<(u32, PathBuf, u32)> = [(0, root.to_path_buf(), 0)].into();
    let mut seen = HashSet::new();
    let mut truncated = false;
    while let Some((at, path, depth)) = dirs.pop_front() {
        if !keep_going() {
            return None;
        }
        if !folder_id(&path).is_some_and(|id| seen.insert(id)) {
            continue;
        }
        if depth >= MAX_DEPTH {
            truncated = true;
            continue;
        }
        let start = nodes.len() as u32;
        for (name, kind) in entries(&path) {
            if nodes.len() >= MAX_NODES {
                break;
            }
            let parent = &nodes[at as usize].key;
            let key = if parent.is_empty() { name.to_lowercase() } else { format!("{parent}/{}", name.to_lowercase()) };
            if kind.is_none() {
                dirs.push_back((nodes.len() as u32, path.join(&name), depth + 1));
            }
            nodes.push(node(key, name, at, kind));
        }
        nodes[at as usize].children = start..nodes.len() as u32;
        if nodes.len() >= MAX_NODES {
            truncated = true;
            break;
        }
    }
    // 子は必ず親より後ろなので、後ろから足せば 1 回で伝わる。
    for i in (1..nodes.len()).rev() {
        let (holds, parent) = (nodes[i].holds, nodes[i].parent as usize);
        nodes[parent].holds.add(holds);
    }
    Some(FolderIndex { root: root.to_path_buf(), nodes, truncated })
}

/// サイドバーに出す場所の名前。
#[must_use]
pub fn place_name(root: &Path) -> String {
    root.file_name().map_or_else(|| root.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// 検索の当たり具合。小さいほど上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// 名前に無く、フォルダ名だけに当たった語の数。
    path_only: usize,
    /// 名前の、語の頭から始まらない当たりの数。
    mid_word: usize,
    /// 名前の頭から始まらない。
    inside: bool,
}

fn rank(key: &str, words: &[String]) -> Option<Rank> {
    if !words.iter().all(|w| key.contains(w.as_str())) {
        return None;
    }
    let name = key.rsplit('/').next().unwrap_or(key);
    let (mut path_only, mut mid_word) = (0, 0);
    for w in words {
        let mut found = name.match_indices(w.as_str()).peekable();
        if found.peek().is_none() {
            path_only += 1;
        } else if !found.any(|(at, _)| !name[..at].chars().next_back().is_some_and(char::is_alphanumeric)) {
            mid_word += 1;
        }
    }
    let inside = !words.first().is_some_and(|w| name.starts_with(w.as_str()));
    Some(Rank { path_only, mid_word, inside })
}

/// `indexes` の `kinds` のファイルから、空白で区切った語を **全部** (名前かフォルダ名に) 含むものを、よく当たった順に。
/// 先頭 `limit` 件と、当たった総数。
#[must_use]
pub fn search(indexes: &[&FolderIndex], query: &str, kinds: KindSet, limit: usize) -> (Vec<(usize, NodeId)>, usize) {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let mut hits: Vec<(Rank, &str, usize, NodeId)> = Vec::new();
    for (at, index) in indexes.iter().enumerate() {
        for (i, node) in index.nodes.iter().enumerate() {
            if node.kind.is_some_and(|k| KindSet::of(&[k]).meets(kinds))
                && let Some(rank) = rank(&node.key, &words)
            {
                hits.push((rank, &node.name, at, NodeId(i as u32)));
            }
        }
    }
    let total = hits.len();
    let order = |a: &(Rank, &str, usize, NodeId), b: &(Rank, &str, usize, NodeId)| {
        a.0.cmp(&b.0).then_with(|| natural_cmp(a.1, b.1)).then_with(|| (a.2, a.3.0).cmp(&(b.2, b.3.0)))
    };
    // 当たりが何十万件でも、並べるのは出す分だけ。
    if total > limit {
        hits.select_nth_unstable_by(limit, order);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(order);
    (hits.into_iter().map(|(_, _, at, id)| (at, id)).collect(), total)
}

/// 大文字小文字を区別せず、数字の並びは数として比べる ("Kick 2" が "Kick 10" より先)。
#[must_use]
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let (mut x, mut y) = (a.chars().flat_map(char::to_lowercase).peekable(), b.chars().flat_map(char::to_lowercase).peekable());
    loop {
        let (p, q) = match (x.peek().copied(), y.peek().copied()) {
            (Some(p), Some(q)) => (p, q),
            (p, q) => return p.is_some().cmp(&q.is_some()).then_with(|| a.cmp(b)),
        };
        let order = if p.is_ascii_digit() && q.is_ascii_digit() {
            let number = |it: &mut dyn Iterator<Item = char>| {
                let digits: String = it.collect();
                let digits = digits.trim_start_matches('0').to_string();
                (digits.len(), digits)
            };
            number(&mut std::iter::from_fn(|| x.next_if(char::is_ascii_digit)))
                .cmp(&number(&mut std::iter::from_fn(|| y.next_if(char::is_ascii_digit))))
        } else {
            x.next();
            y.next();
            p.cmp(&q)
        };
        if order != Ordering::Equal {
            return order;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn library() -> (tempfile::TempDir, FolderIndex) {
        let dir = tempfile::tempdir().unwrap();
        for file in [
            "Drums/Kick 10.wav",
            "Drums/Kick 2.wav",
            "Drums/readme.txt",
            "Drums/808/Deep Kick.flac",
            "Loops/kick loop.mid",
            "Notes/memo.txt",
            ".cache/hidden.wav",
            "snare.wav",
        ] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }
        // 自分の親を指すリンク (輪)。
        std::os::unix::fs::symlink(dir.path(), dir.path().join("Loops/back")).unwrap();
        let index = scan(dir.path(), &|| true).unwrap();
        (dir, index)
    }

    fn names(index: &FolderIndex, ids: impl Iterator<Item = NodeId>) -> Vec<&str> {
        ids.map(|id| index.name(id)).collect()
    }

    #[test]
    fn 使えるファイルを持つフォルダだけが自然順で並ぶ() {
        let (dir, index) = library();
        assert_eq!(names(&index, index.children(NodeId::ROOT, KindSet::ALL)), ["Drums", "Loops", "snare.wav"]);
        let drums = index.children(NodeId::ROOT, KindSet::ALL).next().unwrap();
        assert_eq!(names(&index, index.children(drums, KindSet::ALL)), ["808", "Kick 2.wav", "Kick 10.wav"]);
        // 種類で絞ると、その種類を持たないフォルダは消える。
        assert_eq!(names(&index, index.children(NodeId::ROOT, KindSet::of(&[FileKind::Midi]))), ["Loops"]);
        let kick = index.children(drums, KindSet::ALL).nth(1).unwrap();
        assert_eq!(index.path(kick), dir.path().join("Drums/Kick 2.wav"));
        assert!(!index.truncated);
    }

    #[test]
    fn 検索は全部の語を見て_名前に当たったものが先() {
        let (_dir, index) = library();
        let found = |query, kinds| -> Vec<&str> {
            let (hits, total) = search(&[&index], query, kinds, 100);
            assert_eq!(hits.len(), total);
            hits.into_iter().map(|(_, id)| index.name(id)).collect()
        };
        assert_eq!(found("KICK", KindSet::ALL), ["Kick 2.wav", "Kick 10.wav", "kick loop.mid", "Deep Kick.flac"]);
        assert_eq!(found("kick", KindSet::of(&[FileKind::Midi])), ["kick loop.mid"]);
        // フォルダ名にも当たる。
        assert_eq!(found("drums 2", KindSet::ALL), ["Kick 2.wav"]);
        assert_eq!(found("808", KindSet::ALL), ["Deep Kick.flac"]);
        assert!(found("kick nothing", KindSet::ALL).is_empty());
        assert_eq!(search(&[&index], "kick", KindSet::ALL, 1).1, 4, "総数は上限に関わらず数える");
    }

    #[test]
    fn 途中でやめられ_無いフォルダは空() {
        let (dir, _) = library();
        assert!(scan(dir.path(), &|| false).is_none());
        let missing = scan(&dir.path().join("nothing"), &|| true).unwrap();
        assert!(!missing.holds(KindSet::ALL));
    }
}
