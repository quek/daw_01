//! ブラウザの一覧の行を、分類・検索語・開いたフォルダから組む (`docs/plan_browser.md` §3)。状態は変えない。

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use common::fm4_presets::Category;
use common::plugin_preset::PluginPreset;

use crate::app_types::{PluginCategory, PluginPickEntry};
use crate::browser_index::{FileKind, Find, KindSet, NodeId, Placed, natural_cmp, place_name, search};
use crate::plugin_presets::Listed;
use crate::sample_facts::{Facts, Order, Wants};
use crate::state::browser::{BrowserPrefs, COLLECTIONS, Group, ItemId, Label, Row, RowId};
use crate::state::fm4_preset::Entry as Fm4Entry;
use crate::track_preset_store::PresetEntry;

/// 検索で出すファイルの上限 (先頭ほどよく当たっている)。
const MAX_HITS: usize = 2_000;

pub const DEVICE_CATEGORIES: [PluginCategory; 4] =
    [PluginCategory::Instrument, PluginCategory::Fx, PluginCategory::MidiFx, PluginCategory::Video];

#[must_use]
pub fn category_label(category: PluginCategory) -> &'static str {
    match category {
        PluginCategory::Instrument => "楽器",
        PluginCategory::Fx | PluginCategory::Native => "オーディオ FX",
        PluginCategory::MidiFx => "MIDI FX",
        PluginCategory::Video => "映像 FX",
    }
}

/// 一覧の材料。
pub struct Sources<'a> {
    pub prefs: &'a BrowserPrefs,
    pub devices: &'a [PluginPickEntry],
    /// 種類の順。
    pub fm4: Vec<Fm4Entry<'a>>,
    pub track_presets: &'a [PresetEntry],
    /// プラグインごとの、自分で持つプリセット (プラグインの名前の順)。
    pub plugin_presets: Vec<OfPlugin<'a>>,
    /// 走査の済んだ場所 (足した順)。
    pub places: Vec<Placed<'a>>,
    /// 開いている曲の素材 (名前、ファイル)。
    pub project: Vec<(String, PathBuf)>,
}

/// 1 つのプラグインのプリセット。
#[derive(Debug, Clone, Copy)]
pub struct OfPlugin<'a> {
    pub plugin: &'a PluginPickEntry,
    /// フォルダの順。
    pub presets: &'a [Listed],
}

impl<'a> OfPlugin<'a> {
    /// `presets` ([`crate::plugin_presets::arrange`] の並び) を、使えるプラグインごとに分ける。
    #[must_use]
    pub fn split(presets: &'a [Listed], devices: &'a [PluginPickEntry]) -> Vec<Self> {
        let by_plugin = presets.chunk_by(|a, b| a.preset.plugin_id == b.preset.plugin_id);
        let usable = |id: &str| devices.iter().find(|e| e.id == id && e.unreadable.is_none());
        let mut out: Vec<Self> = by_plugin.filter_map(|presets| Some(Self { plugin: usable(&presets[0].preset.plugin_id)?, presets })).collect();
        out.sort_by(|a, b| natural_cmp(&a.plugin.name, &b.plugin.name));
        out
    }
}

#[derive(Debug, Default)]
pub struct Built {
    pub rows: Vec<Row>,
    /// 多すぎて出していない数。
    pub hidden: usize,
}

/// その分類が見せるファイルの種類。ファイルを見せない分類は `None`。
fn files_of(label: &Label) -> Option<KindSet> {
    Some(match label {
        Label::All | Label::Place(_) => KindSet::ALL,
        Label::Samples => KindSet::of(&[FileKind::Audio]),
        Label::Midi => KindSet::of(&[FileKind::Midi]),
        Label::Visuals => KindSet::of(&[FileKind::Video, FileKind::Image]),
        Label::Collection(_) | Label::Devices(_) | Label::Presets | Label::ThisProject => return None,
    })
}

#[must_use]
pub fn build(src: &Sources<'_>, view: &View<'_>) -> Built {
    let mut out = Out { src, view, built: Built::default() };
    if view.is_tree() {
        out.browse(view.label);
    } else {
        out.find(view.label, view.query);
        out.arrange();
    }
    out.built
}

/// 何をどう見るか。
#[derive(Debug, Clone, Copy)]
pub struct View<'a> {
    pub label: &'a Label,
    pub query: &'a str,
    pub wants: Wants,
    pub order: Order,
    pub expanded: &'a HashSet<RowId>,
}

impl View<'_> {
    /// 探していない間は木、探すか並べ替えるときは平らな一覧。
    fn is_tree(&self) -> bool {
        self.query.trim().is_empty() && !self.wants.any() && self.order == Order::Best
    }
}

struct Out<'a> {
    src: &'a Sources<'a>,
    view: &'a View<'a>,
    built: Built,
}

impl Out<'_> {
    fn item(&mut self, depth: u8, item: ItemId, name: &str, detail: &str, missing: Option<&'static str>) {
        let (name, detail) = (name.to_string(), detail.to_string());
        self.built.rows.push(Row { id: RowId::Item(item), depth, name, detail, expanded: None, missing, facts: None });
    }

    /// 開閉する行を足す。戻り値 = 中身も出すか。
    fn parent(&mut self, depth: u8, id: RowId, name: &str) -> bool {
        let open = self.view.expanded.contains(&id);
        let row = Row { id, depth, name: name.to_string(), detail: String::new(), expanded: Some(open), missing: None, facts: None };
        self.built.rows.push(row);
        open
    }

    fn device(&mut self, depth: u8, e: &PluginPickEntry) {
        self.item(depth, ItemId::Device(e.id.clone()), &e.name, &e.vendor, e.unreadable);
    }

    fn fm4(&mut self, depth: u8, e: &Fm4Entry<'_>, detail: &str) {
        self.item(depth, ItemId::Fm4(e.key), e.name, detail, None);
    }

    fn track_preset(&mut self, depth: u8, p: &PresetEntry) {
        self.item(depth, ItemId::TrackPreset(p.id), &p.name, &p.tracks.join("、"), None);
    }

    fn plugin_preset(&mut self, depth: u8, p: &PluginPreset, detail: &str) {
        let item = ItemId::PluginPreset { plugin_id: p.plugin_id.clone(), addr: p.addr.clone() };
        self.item(depth, item, &p.name, detail, None);
    }

    fn file(&mut self, depth: u8, path: PathBuf, name: &str, detail: &str, facts: Facts) {
        let id = RowId::Item(ItemId::File(path));
        let (name, detail) = (name.to_string(), detail.to_string());
        self.built.rows.push(Row { id, depth, name, detail, expanded: None, missing: None, facts: Some(facts) });
    }

    /// 合う・合わないを行ごとに見て、並べ替える (ファイルは [`search`] が先に選んである)。
    fn arrange(&mut self) {
        let (wants, order) = (self.view.wants, self.view.order);
        let rows = &mut self.built.rows;
        if wants.any() {
            rows.retain(|r| r.facts.is_some_and(|f| wants.allow(&f)));
        }
        match order {
            Order::Best => {}
            Order::Name => rows.sort_by(|a, b| natural_cmp(&a.name, &b.name)),
            Order::Bpm | Order::Length => {
                let measure = |r: &Row| order.measure(&r.facts.unwrap_or_default());
                rows.sort_by(|a, b| measure(a).total_cmp(&measure(b)));
            }
            Order::Random(seed) => rows.sort_by_cached_key(|r| Order::shuffled(seed, &r.id)),
        }
    }

    // ---- 検索していないとき (木) ----

    fn browse(&mut self, label: &Label) {
        match label {
            Label::All => {
                for category in DEVICE_CATEGORIES {
                    if self.parent(0, RowId::Group(Group::Devices(category)), category_label(category)) {
                        self.devices(1, category);
                    }
                }
                if self.parent(0, RowId::Group(Group::Presets), "プリセット") {
                    self.presets(1);
                }
                self.places(KindSet::ALL);
            }
            Label::Devices(category) => self.devices(0, *category),
            Label::Presets => self.presets(0),
            Label::Samples | Label::Midi | Label::Visuals => self.places(files_of(label).unwrap_or(KindSet::ALL)),
            Label::ThisProject => {
                for (name, path) in &self.src.project {
                    self.file(0, path.clone(), name, "", facts_of(&self.src.places, path));
                }
            }
            Label::Place(root) => {
                if let Some(index) = self.src.places.iter().find(|p| p.index.root == *root) {
                    self.folder(*index, NodeId::ROOT, 0, KindSet::ALL);
                }
            }
            Label::Collection(n) => self.collection(*n, None),
        }
    }

    fn devices(&mut self, depth: u8, category: PluginCategory) {
        for e in self.src.devices.iter().filter(|e| is_in(e, category)) {
            self.device(depth, e);
        }
    }

    fn presets(&mut self, depth: u8) {
        if self.parent(depth, RowId::Group(Group::Fm4), "FM シンセ") {
            for category in Category::ALL {
                let inside: Vec<Fm4Entry<'_>> = self.src.fm4.iter().filter(|e| e.category == category).copied().collect();
                if !inside.is_empty() && self.parent(depth + 1, RowId::Group(Group::Fm4Category(category)), category.label()) {
                    for e in &inside {
                        self.fm4(depth + 2, e, "");
                    }
                }
            }
        }
        if self.parent(depth, RowId::Group(Group::TrackPresets), "トラックプリセット") {
            for p in self.src.track_presets {
                self.track_preset(depth + 1, p);
            }
        }
        for OfPlugin { plugin, presets } in self.src.plugin_presets.clone() {
            let open = self.parent(depth, RowId::Group(Group::PluginPresets { plugin_id: plugin.id.clone(), folder: Vec::new() }), &plugin.name);
            if let Some(row) = self.built.rows.last_mut() {
                row.detail.clone_from(&plugin.format_label);
            }
            if open {
                self.preset_folder(depth + 1, presets, 0);
            }
        }
    }

    /// `level` 番目までのフォルダが同じ `presets` を、フォルダを先に並べる。
    fn preset_folder(&mut self, depth: u8, presets: &[Listed], level: usize) {
        let (here, inside): (Vec<_>, Vec<_>) =
            presets.chunk_by(|a, b| a.preset.folder.get(level) == b.preset.folder.get(level)).partition(|c| c[0].preset.folder.len() <= level);
        for chunk in inside {
            let first = &chunk[0].preset;
            let id = Group::PluginPresets { plugin_id: first.plugin_id.clone(), folder: first.folder[..=level].to_vec() };
            if self.parent(depth, RowId::Group(id), &first.folder[level]) {
                self.preset_folder(depth.saturating_add(1), chunk, level + 1);
            }
        }
        for p in here.into_iter().flatten() {
            self.plugin_preset(depth, &p.preset, "");
        }
    }

    fn places(&mut self, kinds: KindSet) {
        for place in &self.src.places {
            let root = &place.index.root;
            if place.index.holds(kinds) && self.parent(0, RowId::Folder(root.clone()), &place_name(root)) {
                self.folder(*place, NodeId::ROOT, 1, kinds);
            }
        }
    }

    fn folder(&mut self, place: Placed<'_>, at: NodeId, depth: u8, kinds: KindSet) {
        let index = place.index;
        for id in index.children(at, kinds) {
            let path = index.path(id);
            if index.kind(id).is_some() {
                self.file(depth, path, index.name(id), "", place.facts(id));
            } else if self.parent(depth, RowId::Folder(path), index.name(id)) {
                self.folder(place, id, depth.saturating_add(1), kinds);
            }
        }
    }

    /// コレクション `n` に入っているもの。名前で並べる。
    fn collection(&mut self, n: u8, query: Option<&str>) {
        let src = self.src;
        let bit = 1u8 << usize::from(n).min(COLLECTIONS - 1);
        let tagged = src.prefs.tagged.iter().filter(|(_, bits)| **bits & bit != 0);
        let mut items: Vec<Row> = tagged.filter_map(|(key, _)| self.row_of(ItemId::from_key(key)?)).collect();
        items.sort_by(|a, b| crate::browser_index::natural_cmp(&a.name, &b.name));
        match query {
            Some(query) => {
                let found = crate::fuzzy::search(&items, query, |r| [&r.name, &r.detail]);
                self.built.rows.extend(found.into_iter().cloned());
            }
            None => self.built.rows.extend(items),
        }
    }

    /// 住所だけから行を組む。もう無いプリセットは `None`、無いプラグインは使えない行 (また入れれば戻る)。
    fn row_of(&self, item: ItemId) -> Option<Row> {
        let (name, detail, missing) = match &item {
            ItemId::Device(id) => match self.src.devices.iter().find(|e| e.id == *id) {
                Some(e) => (e.name.clone(), e.vendor.clone(), e.unreadable),
                None => (id.clone(), String::new(), Some("見つかりません")),
            },
            ItemId::Fm4(key) => {
                let e = self.src.fm4.iter().find(|e| e.key == *key)?;
                (e.name.to_string(), format!("FM シンセ / {}", e.category.label()), None)
            }
            ItemId::TrackPreset(id) => {
                let p = self.src.track_presets.iter().find(|p| p.id == *id)?;
                (p.name.clone(), "トラックプリセット".to_string(), None)
            }
            ItemId::PluginPreset { plugin_id, addr } => {
                let of = self.src.plugin_presets.iter().find(|of| of.plugin.id == *plugin_id)?;
                let p = &of.presets.iter().find(|p| p.preset.addr == *addr)?.preset;
                (p.name.clone(), place_of(of.plugin, p), None)
            }
            ItemId::File(path) => {
                let folder = path.parent().map_or_else(String::new, place_name);
                (path.file_name()?.to_string_lossy().into_owned(), folder, None)
            }
        };
        let facts = if let ItemId::File(path) = &item { Some(facts_of(&self.src.places, path)) } else { None };
        Some(Row { id: RowId::Item(item), depth: 0, name, detail, expanded: None, missing, facts })
    }

    // ---- 検索中 (平らな一覧。デバイス、プリセット、ファイル、プラグイン自身のプリセットの順) ----

    fn find(&mut self, label: &Label, query: &str) {
        let src = self.src;
        if let Label::Collection(n) = label {
            self.collection(*n, Some(query));
            return;
        }
        if *label == Label::ThisProject {
            let hits = crate::fuzzy::search(&src.project, query, |(name, _)| [name.as_str()]);
            for (name, path) in hits {
                self.file(0, path.clone(), name, "", facts_of(&src.places, path));
            }
            return;
        }
        let only_samples = self.view.wants.any();
        if matches!(label, Label::All | Label::Devices(_)) && !only_samples {
            let devices = src.devices.iter().filter(|e| match label {
                Label::Devices(category) => is_in(e, *category),
                _ => true,
            });
            for e in crate::fuzzy::search(devices, query, |e| [&e.name, &e.vendor]) {
                self.device(0, e);
            }
        }
        if matches!(label, Label::All | Label::Presets) && !only_samples {
            for e in crate::fuzzy::search(&src.fm4, query, |e| [e.name, e.category.label()]) {
                self.fm4(0, e, &format!("FM シンセ / {}", e.category.label()));
            }
            for p in crate::fuzzy::search(src.track_presets, query, |p| [&p.name]) {
                self.track_preset(0, p);
            }
        }
        if let Some(kinds) = files_of(label) {
            self.find_files(label, query, kinds);
        }
        // 1 つのプラグインに何千もあるので、素材の後ろ。
        if matches!(label, Label::All | Label::Presets) && !only_samples {
            self.find_plugin_presets(query);
        }
    }

    fn find_plugin_presets(&mut self, query: &str) {
        let all = self.src.plugin_presets.iter().flat_map(|of| of.presets.iter().map(move |p| (of.plugin, p)));
        let all: Vec<_> = all.collect();
        let hits = crate::fuzzy::search(&all, query, |(plugin, p)| [&p.preset.name, &plugin.name, &p.words]);
        let (hits, rest) = hits.split_at(hits.len().min(MAX_HITS));
        self.built.hidden += rest.len();
        for (plugin, p) in hits {
            self.plugin_preset(0, &p.preset, &place_of(plugin, &p.preset));
        }
    }

    fn find_files(&mut self, label: &Label, query: &str, kinds: KindSet) {
        let all = &self.src.places;
        let places: Vec<Placed<'_>> = match label {
            Label::Place(root) => all.iter().filter(|p| p.index.root == *root).copied().collect(),
            // 別の場所の中にある場所は、同じファイルが 2 度出るので数えない。
            _ => all.iter().filter(|p| !is_inside_another(&p.index.root, all)).copied().collect(),
        };
        let (hits, total) = search(&places, &Find { query, kinds, wants: self.view.wants, order: self.view.order }, MAX_HITS);
        for &(at, id) in &hits {
            let (index, folder) = (places[at].index, places[at].index.folder(id));
            let detail = if folder.is_empty() { place_name(&index.root) } else { folder };
            self.file(0, index.path(id), index.name(id), &detail, places[at].facts(id));
        }
        self.built.hidden += total - hits.len();
    }
}

/// 検索の結果に出す、プリセットの居場所。
fn place_of(plugin: &PluginPickEntry, p: &PluginPreset) -> String {
    std::iter::once(&plugin.name).chain(&p.folder).map(String::as_str).collect::<Vec<_>>().join(" / ")
}

fn is_in(e: &PluginPickEntry, category: PluginCategory) -> bool {
    e.categories.iter().any(|c| c.matches_filter(category))
}

fn is_inside_another(root: &Path, all: &[Placed<'_>]) -> bool {
    all.iter().any(|p| p.index.root != root && root.starts_with(&p.index.root))
}

/// `path` の見立て。場所の外のファイルは、名前だけから。
#[must_use]
pub fn facts_of(places: &[Placed<'_>], path: &Path) -> Facts {
    let known = places.iter().find_map(|p| Some(p.facts(p.index.find(path)?)));
    known.unwrap_or_else(|| Facts::of(&crate::sample_facts::names::read(&path.to_string_lossy()), None))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::fm4_preset::PresetKey;
    use common::plugin_preset::PresetAddr;
    use common::recovery::DocId;

    fn device(id: &str, name: &str, category: PluginCategory) -> PluginPickEntry {
        PluginPickEntry {
            id: id.into(),
            name: name.into(),
            vendor: "Maker".into(),
            features: Vec::new(),
            format_label: "CLAP".into(),
            categories: vec![category],
            unreadable: None,
        }
    }

    fn names(built: &Built) -> Vec<&str> {
        built.rows.iter().map(|r| r.name.as_str()).collect()
    }

    /// 場所 `outer` と、その中の `outer/inner` を両方足してある。
    fn with_sources(check: impl FnOnce(&Path, &mut BrowserPrefs, &dyn Fn(&BrowserPrefs, &Label, &str, &HashSet<RowId>) -> Built)) {
        let dir = tempfile::tempdir().unwrap();
        let inner = dir.path().join("inner");
        std::fs::create_dir(&inner).unwrap();
        std::fs::write(inner.join("piano loop.wav"), b"").unwrap();
        std::fs::write(dir.path().join("piano.mid"), b"").unwrap();
        let places: Vec<_> =
            [dir.path(), &inner].map(|p| crate::browser_index::scan(p, &mut |_| true).unwrap()).into();
        let devices = [
            device("com.a", "Alpha Piano", PluginCategory::Instrument),
            device("native.comp", "Comp", PluginCategory::Native),
            device("com.b", "Beta Verb", PluginCategory::Fx),
        ];
        let preset = [PresetEntry { id: DocId::new(), name: "ピアノ一式".into(), tracks: vec!["左".into(), "右".into()] }];
        let of_alpha = |name: &str, folder: &[&str]| PluginPreset {
            plugin_id: "com.a".into(),
            name: name.into(),
            folder: folder.iter().map(|f| f.to_string()).collect(),
            creator: String::new(),
            tags: vec!["warm".into()],
            addr: PresetAddr::Vst3 { file: name.into() },
        };
        let gone = PluginPreset { plugin_id: "com.gone".into(), ..of_alpha("使えない", &[]) };
        let listed = crate::plugin_presets::arrange(vec![of_alpha("Bass 10", &["Factory", "Bass"]), gone, of_alpha("Init", &[]), of_alpha("Bass 2", &["Factory", "Bass"])]);
        let values = [0.0];
        let fm4 = Fm4Entry { key: PresetKey::Factory(0), name: "Soft Piano", category: Category::EPiano, values: &values };
        check(dir.path(), &mut BrowserPrefs::default(), &|prefs, label, query, expanded| {
            let places = places.iter().map(|index| Placed { index, facts: &[] }).collect();
            let (fm4, project, plugin_presets) = (vec![fm4], Vec::new(), OfPlugin::split(&listed, &devices));
            build(&Sources { prefs, devices: &devices, fm4, track_presets: &preset, plugin_presets, places, project }, &View { label, query, wants: Wants::default(), order: Order::Best, expanded })
        });
    }

    #[test]
    fn 木は開いた所だけ中身を出す() {
        with_sources(|root, prefs, build| {
            let mut expanded = HashSet::new();
            let closed = build(prefs, &Label::Samples, "", &expanded);
            assert_eq!((closed.rows.len(), closed.rows[0].expanded), (2, Some(false)));
            expanded.extend([RowId::Folder(root.to_path_buf()), RowId::Folder(root.join("inner"))]);
            let open = build(prefs, &Label::Samples, "", &expanded);
            assert_eq!(open.rows.iter().map(|r| r.depth).collect::<Vec<_>>(), [0, 1, 2, 0, 1]);
            // 種類で絞った分類は、ほかの種類のファイルを出さない。
            assert!(!names(&open).contains(&"piano.mid"));
            assert!(names(&build(prefs, &Label::Place(root.into()), "", &HashSet::new())).contains(&"piano.mid"));
            // 内蔵デバイスはオーディオ FX。
            assert_eq!(names(&build(prefs, &Label::Devices(PluginCategory::Fx), "", &HashSet::new())), ["Comp", "Beta Verb"]);
        });
    }

    #[test]
    fn プラグインのプリセットはフォルダの木になり_フォルダと札でも見つかる() {
        with_sources(|_, prefs, build| {
            let group = |folder: &[&str]| {
                RowId::Group(Group::PluginPresets { plugin_id: "com.a".into(), folder: folder.iter().map(|f| f.to_string()).collect() })
            };
            let mut expanded = HashSet::from([group(&[])]);
            let closed = build(prefs, &Label::Presets, "", &expanded);
            assert_eq!(names(&closed), ["FM シンセ", "トラックプリセット", "Alpha Piano", "Factory", "Init"]);
            expanded.extend([group(&["Factory"]), group(&["Factory", "Bass"])]);
            let open = build(prefs, &Label::Presets, "", &expanded);
            assert_eq!(names(&open)[3..], ["Factory", "Bass", "Bass 2", "Bass 10", "Init"]);
            assert_eq!(names(&build(prefs, &Label::Presets, "bass warm", &HashSet::new())), ["Bass 2", "Bass 10"]);
        });
    }

    #[test]
    fn 検索は種類をまたいで平らに並べ_入れ子の場所の同じファイルは_1_度だけ() {
        with_sources(|_, prefs, build| {
            let all = build(prefs, &Label::All, "piano", &HashSet::new());
            assert_eq!(names(&all), ["Alpha Piano", "Soft Piano", "piano loop.wav", "piano.mid", "Init", "Bass 2", "Bass 10"]);
            assert_eq!(all.rows[2].detail, "inner");
            assert_eq!(names(&build(prefs, &Label::Presets, "piano", &HashSet::new())), ["Soft Piano", "Init", "Bass 2", "Bass 10"]);
        });
    }

    #[test]
    fn コレクションは種類をまたぎ_無いプラグインは使えない行で残る() {
        with_sources(|root, prefs, build| {
            for item in [ItemId::Device("com.b".into()), ItemId::Device("com.gone".into()), ItemId::File(root.join("piano.mid"))] {
                prefs.tagged.insert(item.key().unwrap(), 0b10);
            }
            prefs.tagged.insert(format!("track_preset:{}", DocId::new()), 0b10);
            let rows = build(prefs, &Label::Collection(1), "", &HashSet::new()).rows;
            let shown: Vec<_> = rows.iter().map(|r| (r.name.as_str(), r.missing.is_some())).collect();
            assert_eq!(shown, [("Beta Verb", false), ("com.gone", true), ("piano.mid", false)]);
            assert!(build(prefs, &Label::Collection(0), "", &HashSet::new()).rows.is_empty());
        });
    }
}
