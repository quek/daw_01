//! ブラウザの「場所」(ユーザーが足したフォルダ) の索引と検索 (`docs/plan_browser.md` §3)。画面も `AppData` も知らない。
//!
//! 走査は別スレッドで全部を 1 度に読む。索引に載るのは daw_01 が使えるファイルと、それを持つフォルダだけ。

use std::cmp::Ordering;
use std::collections::HashSet;
use std::ops::Range;
use std::path::{Path, PathBuf};

use crate::sample_facts::names::{self, Meaning, NameFacts};
use crate::sample_facts::sound::SoundFacts;
use crate::sample_facts::{Facts, Order, Wants};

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
            (ext == "daw" && !common::recovery::is_autosave_file(path)).then_some(Self::Project)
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
    /// 名前から分かること (音声と MIDI)。
    named: NameFacts,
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

    /// 音声のファイル。
    pub fn sounds(&self) -> impl Iterator<Item = NodeId> + '_ {
        self.nodes.iter().enumerate().filter(|(_, n)| n.kind == Some(FileKind::Audio)).map(|(i, _)| NodeId(i as u32))
    }

    /// 名前だけからの見立て (索引の並び)。
    #[must_use]
    pub fn named_facts(&self) -> Vec<Facts> {
        self.nodes.iter().map(|n| Facts::of(&n.named, None)).collect()
    }

    /// 読み直した索引の見立て。前の索引 `old` にもあったファイルは、聴いた結果を引き継ぐ (聴き直すまで空に戻さない)。
    #[must_use]
    pub fn facts_after(&self, old: Option<(&Self, &[Facts])>) -> Vec<Facts> {
        let mut facts = self.named_facts();
        let Some((old, known)) = old else { return facts };
        let heard: std::collections::HashMap<(&str, &str), Facts> =
            old.nodes.iter().zip(known).filter(|(_, f)| f.secs.is_some()).map(|(n, f)| ((&*n.key, &*n.name), *f)).collect();
        for (node, slot) in self.nodes.iter().zip(&mut facts) {
            if let Some(f) = heard.get(&(&*node.key, &*node.name)) {
                *slot = *f;
            }
        }
        facts
    }

    /// 中身を聴いた結果を、見立ての並び `facts` に入れる。
    pub fn hear(&self, facts: &mut [Facts], heard: &[(NodeId, SoundFacts)]) {
        for (id, sound) in heard {
            if let (Some(slot), Some(node)) = (facts.get_mut(id.0 as usize), self.nodes.get(id.0 as usize)) {
                *slot = Facts::of(&node.named, Some(sound));
            }
        }
    }

    /// `path` のファイルかフォルダ。
    #[must_use]
    pub fn find(&self, path: &Path) -> Option<NodeId> {
        let mut at = NodeId::ROOT;
        for part in path.strip_prefix(&self.root).ok()? {
            let name = part.to_str()?;
            at = self.children(at, KindSet::ALL).find(|&id| self.name(id) == name)?;
        }
        Some(at)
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

/// `root` を読む。`enter` は各フォルダを読む直前に呼び、false を返したら途中でやめて `None`。無いフォルダは空の索引。
pub fn scan(root: &Path, enter: &mut dyn FnMut(&Path) -> bool) -> Option<FolderIndex> {
    let name = place_name(root);
    let node = |key: String, name: String, parent, kind: Option<FileKind>| Node {
        key: key.into(),
        name: name.into(),
        parent,
        kind,
        children: 0..0,
        holds: kind.map_or(KindSet::default(), |k| KindSet::of(&[k])),
        named: NameFacts::default(),
    };
    let mut nodes = vec![node(String::new(), name, 0, None)];
    let mut dirs: std::collections::VecDeque<(u32, PathBuf, u32)> = [(0, root.to_path_buf(), 0)].into();
    let mut seen = HashSet::new();
    let mut truncated = false;
    while let Some((at, path, depth)) = dirs.pop_front() {
        if !folder_id(&path).is_some_and(|id| seen.insert(id)) {
            continue;
        }
        if depth >= MAX_DEPTH {
            truncated = true;
            continue;
        }
        if !enter(&path) {
            return None;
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
    let mut index = FolderIndex { root: root.to_path_buf(), nodes, truncated };
    for id in (0..index.nodes.len() as u32).map(NodeId) {
        if matches!(index.kind(id), Some(FileKind::Audio | FileKind::Midi)) {
            let named = names::read(&format!("{}/{}/{}", index.name(NodeId::ROOT), index.folder(id), index.name(id)));
            index.nodes[id.0 as usize].named = named;
        }
    }
    Some(index)
}

/// サイドバーに出す場所の名前。
#[must_use]
pub fn place_name(root: &Path) -> String {
    root.file_name().map_or_else(|| root.to_string_lossy().into_owned(), |n| n.to_string_lossy().into_owned())
}

/// 検索の当たり具合。小さいほど上。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Rank {
    /// 名前に無く、フォルダ名か見立てだけに当たった語の数。
    path_only: usize,
    /// 名前の、語の頭から始まらない当たりの数。
    mid_word: usize,
    /// 名前の頭から始まらない。
    inside: bool,
}

fn rank(key: &str, facts: &Facts, words: &[(String, Meaning)]) -> Option<Rank> {
    if !words.iter().all(|(w, meaning)| key.contains(w.as_str()) || meaning.fits(facts)) {
        return None;
    }
    let name = key.rsplit('/').next().unwrap_or(key);
    let (mut path_only, mut mid_word) = (0, 0);
    for (w, _) in words {
        let mut found = name.match_indices(w.as_str()).peekable();
        if found.peek().is_none() {
            path_only += 1;
        } else if !found.any(|(at, _)| !name[..at].chars().next_back().is_some_and(char::is_alphanumeric)) {
            mid_word += 1;
        }
    }
    let inside = !words.first().is_some_and(|(w, _)| name.starts_with(w.as_str()));
    Some(Rank { path_only, mid_word, inside })
}

/// 検索する場所と、その見立て (索引の並び)。
#[derive(Debug, Clone, Copy)]
pub struct Placed<'a> {
    pub index: &'a FolderIndex,
    pub facts: &'a [Facts],
}

impl Placed<'_> {
    #[must_use]
    pub fn facts(&self, id: NodeId) -> Facts {
        self.facts.get(id.0 as usize).copied().unwrap_or_default()
    }
}

pub struct Find<'a> {
    pub query: &'a str,
    pub kinds: KindSet,
    pub wants: Wants,
    pub order: Order,
}

/// `places` のファイルから、空白で区切った語を **全部** (名前・フォルダ名・見立てのどれかに) 含み、絞り込みに合うものを、
/// `order` の順に。先頭 `limit` 件と、当たった総数。
#[must_use]
pub fn search(places: &[Placed<'_>], find: &Find<'_>, limit: usize) -> (Vec<(usize, NodeId)>, usize) {
    struct Hit<'a> {
        rank: Rank,
        /// 並べ方の数 (BPM / 長さ / ばらばらの順)。
        measure: f32,
        dice: u64,
        name: &'a str,
        at: (usize, u32),
    }
    let words: Vec<(String, Meaning)> =
        find.query.split_whitespace().map(str::to_lowercase).map(|w| (Meaning::of(&w), w)).map(|(m, w)| (w, m)).collect();
    let mut hits: Vec<Hit<'_>> = Vec::new();
    for (at, place) in places.iter().enumerate() {
        for (i, node) in place.index.nodes.iter().enumerate() {
            if !node.kind.is_some_and(|k| KindSet::of(&[k]).meets(find.kinds)) {
                continue;
            }
            let facts = place.facts(NodeId(i as u32));
            if !find.wants.allow(&facts) {
                continue;
            }
            let Some(rank) = rank(&node.key, &facts, &words) else { continue };
            let (measure, dice) = match find.order {
                Order::Best | Order::Name => (0.0, 0),
                Order::Bpm | Order::Length => (find.order.measure(&facts), 0),
                Order::Random(seed) => (0.0, Order::shuffled(seed, &*node.key)),
            };
            hits.push(Hit { rank, measure, dice, name: &node.name, at: (at, i as u32) });
        }
    }
    let total = hits.len();
    let best = find.order == Order::Best;
    let order = |a: &Hit<'_>, b: &Hit<'_>| {
        let ranks = if best { a.rank.cmp(&b.rank) } else { Ordering::Equal };
        ranks
            .then_with(|| a.measure.total_cmp(&b.measure))
            .then_with(|| a.dice.cmp(&b.dice))
            .then_with(|| natural_cmp(a.name, b.name))
            .then_with(|| a.at.cmp(&b.at))
    };
    // 当たりが何十万件でも、並べるのは出す分だけ。
    if total > limit {
        hits.select_nth_unstable_by(limit, order);
        hits.truncate(limit);
    }
    hits.sort_unstable_by(order);
    (hits.into_iter().map(|h| (h.at.0, NodeId(h.at.1))).collect(), total)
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
        let index = scan(dir.path(), &mut |_| true).unwrap();
        (dir, index)
    }

    fn look(index: &FolderIndex, query: &str, kinds: KindSet, limit: usize) -> (Vec<(usize, NodeId)>, usize) {
        let facts = index.named_facts();
        search(&[Placed { index, facts: &facts }], &Find { query, kinds, wants: Wants::default(), order: Order::Best }, limit)
    }

    /// タグの語・BPM・調でも当たり、絞り込みと並べ方が効く。
    #[test]
    fn 見立てで探して並べる() {
        use crate::sample_facts::{Shape, Tag, Tempo};
        let dir = tempfile::tempdir().unwrap();
        for file in ["Loops/BD one 128bpm Am.wav", "Loops/BD two 90bpm F#m.wav", "Loops/Hat 64bpm.wav", "Shots/One Shots/BD three.wav"] {
            let path = dir.path().join(file);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, b"").unwrap();
        }
        let index = scan(dir.path(), &mut |_| true).unwrap();
        let facts = index.named_facts();
        let found = |query: &str, wants: Wants, order: Order| -> Vec<&str> {
            let (hits, _) = search(&[Placed { index: &index, facts: &facts }], &Find { query, kinds: KindSet::ALL, wants, order }, 100);
            hits.into_iter().map(|(_, id)| index.name(id)).collect()
        };
        let any = Wants::default();
        assert_eq!(found("キック ループ", any, Order::Bpm), ["BD two 90bpm F#m.wav", "BD one 128bpm Am.wav"]);
        assert_eq!(found("f#m", any, Order::Best), ["BD two 90bpm F#m.wav"]);
        assert_eq!(found("", Wants { shape: Some(Shape::OneShot), ..any }, Order::Best), ["BD three.wav"]);
        // 倍と半分も、曲のテンポに合う。
        assert_eq!(found("", Wants { tempo: Some(Tempo::Near(127.0)), ..any }, Order::Name), ["BD one 128bpm Am.wav", "Hat 64bpm.wav"]);
        let kicks = Wants { tag: Some(Tag::Kick), ..any };
        let dealt: HashSet<Vec<&str>> = (0..40).map(|seed| found("", kicks, Order::Random(seed))).collect();
        assert!(dealt.len() == 6 && dealt.iter().all(|d| d.len() == 3), "{dealt:?}");
        assert_eq!(found("", kicks, Order::Random(3)), found("", kicks, Order::Random(3)));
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
            let (hits, total) = look(&index, query, kinds, 100);
            assert_eq!(hits.len(), total);
            hits.into_iter().map(|(_, id)| index.name(id)).collect()
        };
        assert_eq!(found("KICK", KindSet::ALL), ["Kick 2.wav", "Kick 10.wav", "kick loop.mid", "Deep Kick.flac"]);
        assert_eq!(found("kick", KindSet::of(&[FileKind::Midi])), ["kick loop.mid"]);
        // フォルダ名にも当たる。
        assert_eq!(found("drums 2", KindSet::ALL), ["Kick 2.wav"]);
        assert_eq!(found("808", KindSet::ALL), ["Deep Kick.flac"]);
        assert!(found("kick nothing", KindSet::ALL).is_empty());
        assert_eq!(look(&index, "kick", KindSet::ALL, 1).1, 4, "総数は上限に関わらず数える");
    }

    #[test]
    fn 途中でやめられ_無いフォルダは空() {
        let (dir, _) = library();
        assert!(scan(dir.path(), &mut |_| false).is_none());
        let missing = scan(&dir.path().join("nothing"), &mut |_| true).unwrap();
        assert!(!missing.holds(KindSet::ALL));
    }
}
