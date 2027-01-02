//! handler::browser — ブラウザ (`docs/plan_browser.md`) の開閉・分類・検索・選択・場所・コレクション。曲へ入れるのは
//! [`super::browser_insert`]、試聴は [`super::browser_preview`]。
//!
//! 場所の走査は別スレッドでする (大きなフォルダや、繋がらない NAS で画面を止めない)。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common::model::{AudioSourcePath, Song};

use crate::app_types::{FileDialogKind, FileDialogMode};
use crate::browser_index::{FileKind, FolderIndex, NodeId, Placed, scan};
use crate::browser_rows::{OfPlugin, Sources, build};
use crate::event::AppEvent;
use crate::event_browser::BrowserEvent as Ev;
use crate::folder_watch::FolderWatch;
use crate::sample_facts::sound::SoundFacts;
use crate::sample_facts::worker::{Listener, Place};
use crate::sample_facts::{Facts, Key, Order, Tempo, Wants};
use crate::state::AppData;
use crate::state::browser::{COLLECTIONS, KeyChoice, Label, RowId, RowsKey, Scan, Spot, TempoChoice, clamp_w};
use crate::widgets::select_modifier::SelectModifier;

/// 見てきた分類を覚えておく数。
const MAX_HISTORY: usize = 64;

impl AppData {
    pub(crate) fn handle_browser_event(&mut self, ev: Ev) {
        match ev {
            Ev::Toggle => self.set_browser_open(!self.ui_prefs.browser.open),
            Ev::Find => {
                self.set_browser_open(true);
                self.show_browser_label(Label::All);
                self.ui_ephemeral.browser.focus_search = true;
            }
            // ドラッグ中は状態だけ変え、離したときに保存する (インスペクタの幅と同じ)。
            Ev::SetWidth { w, commit } => {
                self.ui_prefs.browser.w = clamp_w(w);
                if commit {
                    self.persist_app_config();
                }
            }
            Ev::SetPreviewHeight { h, commit } => {
                self.ui_prefs.browser.preview_h = crate::state::browser::clamp_preview_h(h);
                if commit {
                    self.persist_app_config();
                }
            }
            Ev::Show(label) => self.show_browser_label(label),
            Ev::Go(by) => self.go_browser_history(by),
            Ev::SetQuery(query) => {
                self.ui_ephemeral.browser.query = query;
                // 選択も空にして、打ったらすぐ Enter / ↓ で一番上から選べるように。試聴はまだしない。
                self.restart_browser_list();
            }
            Ev::ClearQuery => {
                self.ui_ephemeral.browser.focus_search = true;
                self.handle_browser_event(Ev::SetQuery(String::new()));
            }
            Ev::SetFilter(filter) => {
                self.ui_ephemeral.browser.filter = filter;
                self.restart_browser_list();
                if filter.key == Some(KeyChoice::Song) && self.browser_wants().key.is_none() {
                    self.ui_ephemeral.status_message = "曲のキーが決まっていないので、キーでは絞っていません (上の Key で選べます)".into();
                }
            }
            Ev::SetOrder(order) => {
                self.ui_ephemeral.browser.order = order;
                self.restart_browser_list();
            }
            Ev::Shuffle => {
                let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
                self.handle_browser_event(Ev::SetOrder(Order::Random(now.as_nanos() as u64)));
            }
            Ev::Heard { root, index, facts, left } => self.on_samples_heard(&root, &index, &facts, left),
            Ev::Refresh => self.refresh_browser_rows(),
            Ev::Focus(on) => self.ui_ephemeral.browser.focused = on,
            Ev::SearchFocused => self.ui_ephemeral.browser.focus_search = false,
            Ev::Click { row, at, modifier } => self.click_browser_row(Spot { row, at }, modifier),
            Ev::PointAt { row, at } => {
                let b = &mut self.ui_ephemeral.browser;
                b.focused = true;
                if b.selected.contains(&row) {
                    return;
                }
                if let Some(at) = b.index_of(&Spot { row, at }) {
                    self.choose_browser_row(at);
                }
            }
            Ev::Move(by) => self.move_browser_cursor(by),
            Ev::Inward => self.browser_inward(),
            Ev::Outward => self.browser_outward(),
            Ev::Activate => self.activate_browser_selection(),
            Ev::AddSelected(dest) => {
                let items = self.ui_ephemeral.browser.selected_items();
                self.insert_browser_items(&items, dest);
            }
            Ev::Drop { items, dest } => {
                // 落とした先で続けて編集する。
                self.ui_ephemeral.browser.focused = false;
                self.insert_browser_items(&items, dest);
            }
            Ev::ToggleTag(n) => self.toggle_browser_tag(n),
            Ev::ClearTags => self.edit_browser_tags(|_| 0),
            Ev::BeginRenameCollection(n) => {
                let name = self.ui_prefs.browser.collections.get(usize::from(n)).cloned();
                self.ui_ephemeral.browser.renaming = name.map(|name| (n, name));
            }
            Ev::SetCollectionName(new) => {
                if let Some((_, name)) = &mut self.ui_ephemeral.browser.renaming {
                    *name = new;
                }
            }
            Ev::CommitCollectionName => {
                if let Some((n, name)) = self.ui_ephemeral.browser.renaming.take()
                    && !name.trim().is_empty()
                    && let Some(slot) = self.ui_prefs.browser.collections.get_mut(usize::from(n))
                {
                    *slot = name.trim().to_string();
                    self.persist_app_config();
                }
            }
            Ev::CancelRenameCollection => self.ui_ephemeral.browser.renaming = None,
            Ev::PickPlaces => {
                let dialog = rfd::FileDialog::new().set_title("ブラウザに足すフォルダ");
                self.spawn_file_dialog(dialog, FileDialogMode::PickFolders, FileDialogKind::AddBrowserPlaces);
            }
            Ev::AddPlaces(paths) => self.add_browser_places(paths),
            Ev::RemovePlace(root) => self.remove_browser_place(&root),
            Ev::Rescan => self.scan_browser_places(),
            Ev::Scanned { request, root, index, facts } => self.on_browser_scanned(request, root, index, facts),
            Ev::PlaceChanged { request, root } => {
                let places = &self.ui_ephemeral.browser.places;
                if places.get(&root).and_then(|p| p.watch.as_ref()).is_some_and(|w| w.request == request) {
                    self.scan_browser_place(root);
                }
            }
            Ev::PresetAuditioned(done) => self.on_preset_auditioned(done),
            Ev::PluginPresets { presets, done } => self.on_plugin_presets(presets, done),
            Ev::OpenFolder(path) => open_in_file_manager(path),
            Ev::TogglePreview => self.toggle_browser_preview(),
            Ev::SeekPreview(secs) => self.play_browser_preview(secs),
            Ev::SetAutoPreview(on) => {
                self.ui_prefs.browser.auto_preview = on;
                self.persist_app_config();
            }
            Ev::SetSyncPreview(on) => {
                self.ui_prefs.browser.sync_preview = on;
                self.persist_app_config();
                // 鳴らしているループは、いまの選び方で鳴らし直す。
                let on = self.ui_ephemeral.browser.preview.as_ref().filter(|p| p.is_on() && p.kind == FileKind::Audio);
                if on.is_some_and(|p| self.loop_bpm_near_song(&p.path).is_some()) {
                    self.play_browser_preview(0.0);
                }
            }
            Ev::SetPreviewVolume { volume, commit } => self.set_browser_preview_volume(volume, commit),
            Ev::PreviewPicture { request, picture } => self.on_browser_picture_loaded(request, picture),
            Ev::PreviewLoaded { request, content } => self.on_browser_preview_loaded(request, content),
        }
    }

    fn set_browser_open(&mut self, open: bool) {
        if self.ui_prefs.browser.open == open {
            return;
        }
        self.ui_prefs.browser.open = open;
        self.persist_app_config();
        if open {
            self.browser_shown();
        } else {
            self.stop_browser_preview();
            let b = &mut self.ui_ephemeral.browser;
            b.focused = false;
            b.renaming = None;
        }
    }

    /// 開いたとき (開いたまま起動したときも)。場所とプリセットを読むのは最初の 1 度だけ。
    pub(crate) fn browser_shown(&mut self) {
        let b = &mut self.ui_ephemeral.browser;
        if !std::mem::replace(&mut b.loaded, true) {
            if !b.places_read {
                self.read_browser_places();
            }
            self.read_browser_presets();
        }
        self.refresh_browser_rows();
    }

    /// キーを一覧が受け取っている (見えていて、最後に押したのがブラウザ)。
    #[must_use]
    pub fn browser_has_keys(&self) -> bool {
        self.ui_ephemeral.browser.focused && crate::view::browser::panel_width(self) > 0.0
    }

    /// 分類を替える。検索語はそのまま (「kick」と打ってから分類だけ替えられる)。
    fn show_browser_label(&mut self, label: Label) {
        let b = &mut self.ui_ephemeral.browser;
        if b.label != label {
            b.back.push((std::mem::replace(&mut b.label, label), b.query.clone()));
            if b.back.len() > MAX_HISTORY {
                b.back.remove(0);
            }
            b.forward.clear();
            self.restart_browser_list();
        }
    }

    fn go_browser_history(&mut self, by: i32) {
        let b = &mut self.ui_ephemeral.browser;
        let (from, to) = if by < 0 { (&mut b.back, &mut b.forward) } else { (&mut b.forward, &mut b.back) };
        let Some((label, query)) = from.pop() else { return };
        to.push((std::mem::replace(&mut b.label, label), std::mem::replace(&mut b.query, query)));
        self.restart_browser_list();
    }

    /// 見るものが変わったので、選択を空にして頭から見せる。
    fn restart_browser_list(&mut self) {
        let b = &mut self.ui_ephemeral.browser;
        b.selected.clear();
        (b.cursor, b.anchor, b.reveal) = (None, None, true);
        self.refresh_browser_rows();
    }

    // ---- 行 ----

    fn browser_rows_key(&self) -> RowsKey {
        let b = &self.ui_ephemeral.browser;
        let project = (b.label == Label::ThisProject).then(|| (self.cur.key, self.cur.song_doc.sync_epoch()));
        let heard = if matches!(b.label, Label::Devices(_) | Label::Presets) { 0 } else { b.heard };
        let (label, query, wants) = (b.label.clone(), b.query.clone(), self.browser_wants());
        RowsKey { label, query, generation: b.generation, heard, project, wants, order: b.order }
    }

    /// 絞り込みを、いまの曲のテンポとキーで数にする。
    fn browser_wants(&self) -> Wants {
        let filter = self.ui_ephemeral.browser.filter;
        let song = self.cur.song_doc.song();
        let song_key = || {
            let now = song.scale_at(self.cur.transport.playhead_beat.unwrap_or(0.0))?;
            let third = |semitones: u16| now.scale.pitch_class_mask() & 1 << semitones != 0;
            Some(Key { tonic: now.root % 12, minor: (third(3) != third(4)).then(|| third(3)) })
        };
        Wants {
            tag: filter.tag,
            shape: filter.shape,
            tempo: filter.tempo.map(|t| match t {
                TempoChoice::Song => Tempo::Near(song.bpm),
                TempoChoice::Between(from, to) => Tempo::Between(from, to),
            }),
            // 曲にキーが無ければ、絞らない。
            key: filter.key.and_then(|k| match k {
                KeyChoice::Song => song_key(),
                KeyChoice::Tonic(tonic) => Some(Key { tonic, minor: None }),
            }),
        }
    }

    /// 索引の済んだ場所 (足した順)。
    pub(crate) fn browser_places(&self) -> Vec<Placed<'_>> {
        let places = &self.ui_ephemeral.browser.places;
        let found = self.ui_prefs.browser.places.iter().filter_map(|p| places.get(p));
        found.filter_map(|p| Some(Placed { index: p.index.as_deref()?, facts: &p.facts })).collect()
    }

    /// 一覧の元が、行を作ったときから変わったか (再スキャン / 曲の編集 / タブの切り替え)。
    #[must_use]
    pub fn browser_rows_stale(&self) -> bool {
        self.ui_ephemeral.browser.rows_key.as_ref() != Some(&self.browser_rows_key())
    }

    pub(crate) fn refresh_browser_rows(&mut self) {
        let key = self.browser_rows_key();
        if self.ui_ephemeral.browser.rows_key.as_ref() == Some(&key) {
            return;
        }
        let b = &self.ui_ephemeral.browser;
        let prefs = &self.ui_prefs.browser;
        let sources = Sources {
            prefs,
            devices: &self.ui_ephemeral.plugin_picker_entries,
            fm4: crate::state::fm4_preset::entries(&self.ui_prefs.fm4_presets),
            track_presets: &b.track_presets,
            plugin_presets: OfPlugin::split(&b.plugin_presets, &self.ui_ephemeral.plugin_picker_entries),
            places: self.browser_places(),
            project: if b.label == Label::ThisProject { self.project_media() } else { Vec::new() },
        };
        let built = build(&sources, &key, &b.expanded);
        let b = &mut self.ui_ephemeral.browser;
        (b.rows, b.hidden_hits, b.rows_key) = (built.rows, built.hidden, Some(key));
        if b.selected.is_empty() && b.cursor.is_none() && b.anchor.is_none() {
            return;
        }
        let live: std::collections::HashSet<&RowId> = b.rows.iter().map(|r| &r.id).collect();
        b.selected.retain(|id| live.contains(id));
        b.cursor.take_if(|spot| !live.contains(&spot.row));
        b.anchor.take_if(|spot| !live.contains(&spot.row));
    }

    /// 開閉 / 索引 / プリセット / コレクションが変わったので、行を作り直す。
    pub(super) fn rebuild_browser_rows(&mut self) {
        self.ui_ephemeral.browser.generation += 1;
        self.refresh_browser_rows();
    }

    /// 開いている曲が使っている素材のファイル (名前順、重複なし)。
    fn project_media(&self) -> Vec<(String, PathBuf)> {
        let dir = self.project_dir();
        let mut out = media_files(self.cur.song_doc.song(), dir.as_deref());
        let mut seen = std::collections::HashSet::new();
        out.retain(|(_, path)| seen.insert(path.clone()));
        out.sort_by(|a, b| crate::browser_index::natural_cmp(&a.0, &b.0));
        out
    }

    // ---- 選択 ----

    /// `at` の行だけを選ぶ。
    fn choose_browser_row(&mut self, at: usize) {
        let b = &mut self.ui_ephemeral.browser;
        let spot = Spot { row: b.rows[at].id.clone(), at };
        b.selected = [spot.row.clone()].into();
        b.anchor = Some(spot.clone());
        b.cursor = Some(spot);
    }

    fn click_browser_row(&mut self, spot: Spot, modifier: SelectModifier) {
        let b = &mut self.ui_ephemeral.browser;
        b.focused = true;
        let Some(clicked) = b.index_of(&spot) else { return };
        if modifier == SelectModifier::Single {
            let opens = b.rows[clicked].expanded.is_some();
            self.choose_browser_row(clicked);
            if opens {
                self.toggle_browser_row(spot.row);
            } else {
                self.preview_browser_cursor();
            }
            return;
        }
        let prev: Vec<usize> = (0..b.rows.len()).filter(|&i| b.selected.contains(&b.rows[i].id)).collect();
        let anchor = b.anchor.as_ref().and_then(|a| b.index_of(a));
        let next = modifier.resolve(&prev, clicked, || anchor.map(|a| (a.min(clicked)..=a.max(clicked)).collect()));
        b.selected = next.into_iter().map(|i| b.rows[i].id.clone()).collect();
        let spot = Spot { at: clicked, ..spot };
        if modifier.updates_anchor() {
            b.anchor = Some(spot.clone());
        }
        b.cursor = Some(spot);
    }

    fn move_browser_cursor(&mut self, by: i32) {
        let b = &self.ui_ephemeral.browser;
        let Some(last) = b.rows.len().checked_sub(1) else { return };
        // まだ選んでいなければ、↓ は先頭から、↑ は末尾から。
        let next = match b.cursor_index() {
            Some(now) => now.saturating_add_signed(by as isize).min(last),
            None if by > 0 => (by as usize - 1).min(last),
            None => last,
        };
        self.choose_browser_row(next);
        self.ui_ephemeral.browser.reveal = true;
        self.ui_ephemeral.browser.focused = true;
        self.preview_browser_cursor();
    }

    fn toggle_browser_row(&mut self, row: RowId) {
        let expanded = &mut self.ui_ephemeral.browser.expanded;
        if !expanded.remove(&row) {
            expanded.insert(row);
        }
        self.rebuild_browser_rows();
    }

    fn browser_inward(&mut self) {
        let b = &self.ui_ephemeral.browser;
        let Some(row) = b.cursor_index().map(|i| &b.rows[i]) else { return };
        match row.expanded {
            Some(false) => {
                let id = row.id.clone();
                self.toggle_browser_row(id);
            }
            Some(true) => self.move_browser_cursor(1),
            None => self.toggle_browser_preview(),
        }
    }

    fn browser_outward(&mut self) {
        let b = &self.ui_ephemeral.browser;
        let Some(at) = b.cursor_index() else { return };
        let row = &b.rows[at];
        if row.expanded == Some(true) {
            let id = row.id.clone();
            self.toggle_browser_row(id);
        } else if let Some(parent) = b.rows[..at].iter().rposition(|r| r.depth < row.depth) {
            self.move_browser_cursor(parent as i32 - at as i32);
        }
    }

    fn activate_browser_selection(&mut self) {
        let b = &self.ui_ephemeral.browser;
        // 検索してすぐ Enter なら、一番よく当たったもの。
        if b.cursor.is_none() && !b.query.trim().is_empty() && !b.rows.is_empty() {
            self.move_browser_cursor(1);
        }
        let b = &self.ui_ephemeral.browser;
        if let Some(row) = b.cursor_index().map(|i| &b.rows[i]).filter(|r| r.expanded.is_some()) {
            let id = row.id.clone();
            self.toggle_browser_row(id);
            return;
        }
        let items = b.selected_items();
        self.insert_browser_items(&items, crate::event_browser::BrowserDest::Selected);
    }

    // ---- コレクション ----

    /// 選んでいるもの全部に付いていれば外し、そうでなければ全部に付ける。
    fn toggle_browser_tag(&mut self, n: u8) {
        if usize::from(n) >= COLLECTIONS {
            return;
        }
        let (bit, prefs) = (1u8 << n, &self.ui_prefs.browser);
        let all = self.browser_taggable().iter().all(|key| prefs.tagged.get(key).is_some_and(|bits| bits & bit != 0));
        self.edit_browser_tags(|bits| if all { bits & !bit } else { bits | bit });
    }

    /// 選んでいるものの保存名 (見つからないプラグインも、外せるように含む)。
    fn browser_taggable(&self) -> Vec<String> {
        let b = &self.ui_ephemeral.browser;
        b.rows.iter().filter(|r| b.selected.contains(&r.id)).filter_map(|r| r.item()?.key()).collect()
    }

    fn edit_browser_tags(&mut self, f: impl Fn(u8) -> u8) {
        for key in self.browser_taggable() {
            let tagged = &mut self.ui_prefs.browser.tagged;
            match f(tagged.get(&key).copied().unwrap_or(0)) {
                0 => drop(tagged.remove(&key)),
                bits => drop(tagged.insert(key, bits)),
            }
        }
        self.persist_app_config();
        if matches!(self.ui_ephemeral.browser.label, Label::Collection(_)) {
            self.rebuild_browser_rows();
        }
    }

    // ---- 場所 ----

    /// フォルダを足して、最後に足したものを見せる。ファイルと、もうある場所は足さない。
    pub(crate) fn add_browser_places(&mut self, paths: Vec<PathBuf>) {
        // 設定は文字で保存するので、文字にできないパスは覚えられない。
        let (folders, unnamed): (Vec<PathBuf>, Vec<PathBuf>) =
            paths.into_iter().filter(|p| p.is_dir()).partition(|p| p.to_str().is_some());
        let Some(last) = folders.last().cloned() else {
            let why = if unnamed.is_empty() { "ブラウザに足せるのはフォルダです" } else { "名前に読めない文字のあるフォルダは足せません" };
            self.ui_ephemeral.status_message = why.into();
            return;
        };
        for root in folders {
            if !self.ui_prefs.browser.places.contains(&root) {
                self.ui_prefs.browser.places.push(root.clone());
                self.scan_browser_place(root);
            }
        }
        self.persist_app_config();
        self.show_browser_label(Label::Place(last));
    }

    /// 場所を外す (ファイルは消さない)。
    fn remove_browser_place(&mut self, root: &PathBuf) {
        self.ui_prefs.browser.places.retain(|p| p != root);
        self.persist_app_config();
        let b = &mut self.ui_ephemeral.browser;
        b.places.remove(root);
        if let Some(listener) = &b.listener {
            listener.send(Place { root: root.clone(), index: None });
        }
        let gone = Label::Place(root.clone());
        let was_shown = b.label == gone;
        if was_shown {
            self.show_browser_label(Label::All);
        }
        let b = &mut self.ui_ephemeral.browser;
        b.back.retain(|(label, _)| *label != gone);
        b.forward.retain(|(label, _)| *label != gone);
        self.rebuild_browser_rows();
    }

    fn scan_browser_places(&mut self) {
        self.read_browser_places();
        self.read_browser_presets();
        self.refresh_browser_rows();
    }

    fn read_browser_places(&mut self) {
        self.ui_ephemeral.browser.places_read = true;
        for root in self.ui_prefs.browser.places.clone() {
            self.scan_browser_place(root);
        }
    }

    fn read_browser_presets(&mut self) {
        self.reload_fm4_presets();
        self.reload_browser_track_presets();
        self.scan_plugin_presets();
    }

    /// トラックプリセットの一覧を読み直す (保存・改名・削除のあとも)。まだ開いていなければ、開いたときに読む。
    pub(crate) fn reload_browser_track_presets(&mut self) {
        let b = &mut self.ui_ephemeral.browser;
        if let Some(dirs) = self.ui_prefs.app_dirs.as_ref().filter(|_| b.loaded) {
            b.track_presets = crate::track_preset_store::list(&dirs.track_presets_dir());
            b.generation += 1;
        }
    }

    fn scan_browser_place(&mut self, root: PathBuf) {
        let b = &mut self.ui_ephemeral.browser;
        let (request, cancel) = (b.next_request(), Arc::new(AtomicBool::new(false)));
        let place = b.places.entry(root.clone()).or_default();
        place.scan = Some(Scan { request, cancel: Arc::clone(&cancel) });
        let old = place.index.clone().map(|index| (index, place.facts.clone()));
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            // 読み直しは急がない (初めて読むときは、開いた人が待っている)。
            if old.is_some() {
                crate::sample_facts::worker::run_when_idle();
            }
            let send = |ev| proxy.send(AppEvent::Browser(ev));
            let keep_going = || !cancel.load(Ordering::Relaxed);
            if !root.is_dir() {
                return send(Ev::Scanned { request, root, index: None, facts: Vec::new() });
            }
            let mut watch = FolderWatch::new().inspect_err(|e| tracing::warn!(error = %e, "folders are not watched")).ok();
            let mut enter = |dir: &Path| {
                if let Some(watch) = &mut watch {
                    watch.add(dir);
                }
                keep_going()
            };
            let Some(index) = scan(&root, &mut enter) else { return };
            let facts = index.facts_after(old.as_ref().map(|(index, facts)| (&**index, &**facts)));
            drop(old);
            send(Ev::Scanned { request, root: root.clone(), index: Some(Arc::new(index)), facts });
            if watch.is_some_and(|w| w.wait(&|name| FileKind::of(name).is_some(), &keep_going)) {
                send(Ev::PlaceChanged { request, root });
            }
        });
    }

    fn on_browser_scanned(&mut self, request: u64, root: PathBuf, index: Option<Arc<FolderIndex>>, facts: Vec<Facts>) {
        let Some(place) = self.ui_ephemeral.browser.places.get_mut(&root) else { return };
        let Some(scan) = place.scan.take_if(|s| s.request == request) else { return };
        place.watch = Some(scan);
        place.unheard = index.as_ref().map_or(0, |index| {
            let heard = Placed { index, facts: &facts };
            index.sounds().filter(|id| heard.facts(*id).secs.is_none()).count()
        });
        place.facts = facts;
        place.index.clone_from(&index);
        let listener = self.ui_ephemeral.browser.listener.get_or_insert_with(|| {
            let store = self.ui_prefs.app_dirs.as_ref().map(common::app_dirs::AppDirs::sample_facts);
            Listener::start(store, self.ipc.event_proxy.clone())
        });
        listener.send(Place { root, index });
        self.rebuild_browser_rows();
    }

    fn on_samples_heard(&mut self, root: &PathBuf, index: &Arc<FolderIndex>, facts: &[(NodeId, SoundFacts)], left: usize) {
        let b = &mut self.ui_ephemeral.browser;
        // 読み直した後に届いた、前の索引の分は捨てる (番号が合わない)。
        let Some(place) = b.places.get_mut(root).filter(|p| p.index.as_ref().is_some_and(|i| Arc::ptr_eq(i, index))) else { return };
        index.hear(&mut place.facts, facts);
        place.unheard = left;
        if !facts.is_empty() {
            // 見えていれば、次のフレームで組み直す。
            b.heard += 1;
        }
    }

    /// 起動してしばらくしたら、ブラウザを開いていなくても素材を読んで聴き始める。再生・録音・書き出しの間は休む。
    pub(crate) fn listen_to_samples_when_idle(&mut self) {
        /// 起動の仕事 (曲・プラグインの読み込み) が終わっているころ。
        const AFTER: std::time::Duration = std::time::Duration::from_secs(20);
        let busy = self.transport_rolling() || self.cur.transport.export_stage.is_some();
        let b = &mut self.ui_ephemeral.browser;
        let started = *b.first_tick.get_or_insert_with(std::time::Instant::now);
        if let Some(listener) = &b.listener {
            listener.rest(busy);
        } else if !b.places_read
            && !busy
            && !self.ui_prefs.browser.places.is_empty()
            && !crate::background_run::is_verification()
            && started.elapsed() >= AFTER
        {
            self.read_browser_places();
        }
    }
}

fn open_in_file_manager(path: PathBuf) {
    let folder = if path.is_dir() { Some(path) } else { path.parent().map(PathBuf::from) };
    let Some(folder) = folder else { return };
    std::thread::spawn(move || {
        if let Err(e) = std::process::Command::new("xdg-open").arg(&folder).status() {
            tracing::warn!(error = %e, folder = %folder.display(), "failed to open the folder");
        }
    });
}

/// `song` の素材のうち、ファイルのあるもの (表示名、絶対パス)。合成した歌声のようにファイルを持たないものは無い。
fn media_files(song: &Song, dir: Option<&std::path::Path>) -> Vec<(String, PathBuf)> {
    let media = &song.media;
    let audio = media.audio_sources.values().filter(|s| !matches!(s.path, AudioSourcePath::Generated { .. }));
    let file_name = |p: PathBuf| Some((p.file_name()?.to_string_lossy().into_owned(), p));
    let audio = audio.filter_map(|s| file_name(s.path.resolve(dir)?));
    let video = media.video_sources.values().filter_map(|s| file_name(s.path.resolve(dir)?));
    let image = media.image_sources.values().filter_map(|s| Some((s.display_name().into_owned(), s.path.resolve(dir)?)));
    audio.chain(video).chain(image).filter(|(_, path)| FileKind::of(path).is_some()).collect()
}
