//! `AppData` からランチャー帯の 1 フレーム分のビュー ([`LauncherView`]) を組む。
//!
//! `view_build::build` の末尾から呼ばれ、既に組み終わった widget 側のトラック /
//! マスターレーンを受け取る (色・深さ・アーム状態を 2 度導出しないため)。

use super::*;

use crate::event_launcher::LauncherRow;
use crate::handler::launcher_cells::row_accepts_cells;
use crate::view::track_color;

/// セルの共有表示 (`⇌` / 連動ハイライト) を解く表。どちらも 1 フレームに 1 度だけ組んで配る
/// ([`view_build::content_refcounts`](crate::widgets::arrangement::view_build::content_refcounts) /
/// [`view_build::active_share_groups`](crate::widgets::arrangement::view_build::active_share_groups))。
#[derive(Clone, Copy)]
pub(crate) struct CellShares<'a> {
    /// content ごとの参照数。
    pub refcounts: &'a HashMap<common::model::ContentId, usize>,
    /// r.md #91: 連動ハイライトの対象 content (アレンジと同じ集合)。
    pub active_groups: &'a HashSet<common::model::ContentId>,
}

/// `view_build::build` の末尾で呼ぶ。
///
/// `tracks` / `master_lanes` は **既に組んだ widget 側のビュー** (色 / 深さ /
/// アーム状態の SSoT)。ここでは model 側の `session_clips` / `launcher` を
/// 行キーに紐付け直すだけで、色や深さを別式で作り直さない。
pub(in crate::widgets::arrangement) fn build(
    app: &AppData,
    tracks: &[ArrangementTrack],
    master_lanes: &[ArrangementAutomationLane],
    shares: CellShares<'_>,
) -> LauncherView {
    let song = app.cur.song_doc.song();
    let mut rows: HashMap<ArrangementRowKey, LauncherRowView> = HashMap::new();

    // マスター行そのものはクリップを持たない (`song_lanes` = オートメーションのみ)。
    // 行としては並ぶので空の行ビューを置く (格子の行が欠けると縦位置がズレて見える)。
    rows.insert(
        ArrangementRowKey::Track(MASTER_TRACK_ID),
        LauncherRowView {
            playback: RowPlayback::Arranger,
            armed: false,
            group: None,
            // マスターのトラック行はセルも主導権も持たない。
            launchable: false,
            takes_cells: false,
            cells: HashMap::new(),
            takes: TakeViews::new(),
        },
    );
    for lane in master_lanes {
        let Some(ml) = song.song_lanes.iter().find(|l| l.id == lane.id) else {
            continue;
        };
        let key = common::model::AutomationLaneKey { track: MASTER_TRACK_ID, lane: lane.id };
        rows.insert(ArrangementRowKey::Lane(key), lane_row(app, ml, key, shares));
    }

    let disabled = app.disabled_track_ids();
    for t in tracks {
        let Some(mt) = song.tracks.iter().find(|mt| mt.id == t.id) else {
            continue;
        };
        // まとめセルを描くのは **純粋な group だけ**。パラアウトを展開した楽器兼バスは子を持つが
        // 自分の楽器を鳴らすので、普通のトラックと同じく自分のセルを描く (`row_accepts_cells` と
        // 同じ 1 本の判定)。その下に普通の子トラックを入れても、親行からのまとめ発火は無い。
        let group = song.track_is_pure_group(t.id).then(|| group_columns(app, t.id, &disabled));
        let rgb = track_color::effective_track_color(&app.ui_prefs.track_color_rules, mt);
        let cells: HashMap<u32, LauncherCellView> = mt
            .session_clips
            .iter()
            // グループになる前のセルが残っていても、鳴らず、見えない。載せると、まとめセルの代わりに掴める。
            .filter(|_| group.is_none())
            .map(|sc| (sc.scene_id, track_cell_view(app, rgb, sc, !t.disabled, shares)))
            .collect();
        rows.insert(
            ArrangementRowKey::Track(t.id),
            LauncherRowView {
                playback: mt.launcher,
                armed: t.armed,
                group,
                launchable: true,
                takes_cells: row_accepts_cells(song, LauncherRow::Track(t.id)),
                cells,
                takes: app.cell_take_views(t.id),
            },
        );
        for lane in &t.automation_lanes {
            let Some(ml) = mt.automation_lanes.iter().find(|l| l.id == lane.id) else {
                continue;
            };
            let key = common::model::AutomationLaneKey { track: t.id, lane: lane.id };
            rows.insert(ArrangementRowKey::Lane(key), lane_row(app, ml, key, shares));
        }
    }

    // engine の走行状態を最後に被せる (`Song` は「撃った起点」しか持たないので、
    // フォローアクションで移った先はこちらにしか出ない)。
    let (progress, queued) = apply_running(app, &mut rows);
    let (rings, reveal) = launchpad_rings(app);

    LauncherView {
        scenes: super::scene_head::scene_views(app),
        rows,
        layout: app.cur.view.look.launcher_layout,
        width: app.cur.view.look.launcher_width,
        col_w: app.cur.view.look.launcher_scene_col_w,
        scroll_scene: app.cur.view.look.launcher_scroll_scene,
        progress,
        queued,
        selected: app.cur.selection.selected_launcher_cells.clone(),
        rings,
        ring_reveal: (app.midi.ring_reveal_gen, reveal),
        focus: app.launcher_focus_ring().map(|f| (arrangement_row_key(f.row), f.scene_index)),
        focus_reveal: app.cur.launcher.focus_reveal_pending[crate::event_launcher::LauncherPane::Band as usize],
    }
}

/// handler の行キー → widget の行キー (`view::launcher_bridge::row_of` の逆)。
pub(crate) fn arrangement_row_key(row: LauncherRow) -> ArrangementRowKey {
    match row {
        LauncherRow::Track(id) => ArrangementRowKey::Track(id),
        LauncherRow::Lane(k) => ArrangementRowKey::Lane(k),
    }
}

/// つないでいる Launchpad の受け持ち範囲と、最後に動いた枠 (列 = Mixer に見えているストリップの順、
/// `AppData::surface_track_ids`)。
fn launchpad_rings(app: &AppData) -> (Vec<LauncherRingView>, Option<LauncherRingView>) {
    if app.midi.launchpads.is_empty() {
        return (Vec::new(), None);
    }
    let tracks = app.surface_track_ids();
    let scene_count = app.cur.song_doc.song().scenes.len();
    let size = crate::surface::launchpad::SIZE;
    let view = |ring: crate::surface::launchpad::Ring| {
        let ring = ring.clamped(tracks.len(), scene_count);
        LauncherRingView {
            tracks: tracks.iter().skip(ring.track).take(size).copied().collect(),
            first_scene: ring.scene,
            scenes: scene_count.min(size),
        }
    };
    let rings = app.midi.launchpads.iter().map(|lp| view(lp.ring)).collect();
    (rings, Some(view(app.midi.ring_reveal)))
}

/// グループ `group` のまとめセル。帯と Mixer の格子が共有する 1 本。`disabled` = 実効的に無効なトラック (灰色)。
pub(crate) fn group_columns(app: &AppData, group: u32, disabled: &HashSet<u32>) -> GroupColumns {
    let song = app.cur.song_doc.song();
    let mut out = GroupColumns::new();
    for t in song.group_cell_tracks(group) {
        let rgb = track_color::effective_track_color(&app.ui_prefs.track_color_rules, t);
        for sc in &t.session_clips {
            let column = out.entry(sc.scene_id).or_default();
            column.stripes.push(track_cell_color(rgb, sc, !disabled.contains(&t.id)));
        }
    }
    for sc in song.group_launch_tracks(group).flat_map(|t| &t.session_clips) {
        out.entry(sc.scene_id).or_default().launches = true;
    }
    for scene_id in app.recorded_scenes_under(group) {
        out.entry(scene_id).or_default().launches = true;
    }
    out
}

/// トラックのセルの塗り (`track_rgb` = トラックの実効色。無効なトラックは灰色)。
fn track_cell_color(track_rgb: [f32; 3], sc: &common::model::SessionClip, enabled: bool) -> Color {
    crate::widgets::arrangement::view_build::clip_color_for(
        track_color::to_renderer(track_color::effective_clip_color(track_rgb, &sc.clip)),
        enabled,
    )
}

/// トラック行のセル 1 個のビュー。ランチャー帯 ([`build`]) と Mixer の格子 (`view::mixer_launcher`) が
/// 共有する 1 本 (面ごとに組むと、名前・色・共有マークのどれかが片方だけ古い式で残る)。
/// `track_rgb` = トラックの実効色、`enabled` = トラックが実効的に有効か (r.md #142: 無効トラックのセルはアレンジのクリップと同じく灰色)。
pub(crate) fn track_cell_view(
    app: &AppData,
    track_rgb: [f32; 3],
    sc: &common::model::SessionClip,
    enabled: bool,
    shares: CellShares<'_>,
) -> LauncherCellView {
    let song = app.cur.song_doc.song();
    LauncherCellView {
        clip_id: sc.clip.id,
        name: crate::widgets::arrangement::view_build::clip_display_label(&sc.clip, song),
        color: track_cell_color(track_rgb, sc, enabled),
        muted: sc.clip.muted,
        linked: is_shared(shares.refcounts, sc.clip.content_id),
        in_active_group: shares.active_groups.contains(&sc.clip.content_id),
        follow: sc.launch.follow.enabled,
        content_offset_beats: sc.clip.content_offset_beats,
        len_beats: sc.clip.length_beats,
        looping: sc.launch.looping,
        line: None,
        // r.md #94: アレンジのクリップと同じ resolver (供給元は project 共有の
        // texture cache なので、セッションだけに居るクリップにも同じ絵が出る)。
        thumbnail: crate::widgets::arrangement::view_build::clip_thumbnail(
            app,
            song.clip_contents.get(&sc.clip.content_id),
        ),
    }
}

/// オートメーションレーン行のセル 1 個のビュー (曲線つき)。[`track_cell_view`] と同じく帯と Mixer の格子が共有する。
/// 色はアレンジの automation clip と同じ規則 (`track_color::effective_automation_clip_color`)、線の目盛もアレンジと同じ
/// ([`AppData::target_scale`])。
pub(crate) fn lane_cell_view(
    app: &AppData,
    lane: &common::model::AutomationLane,
    sc: &common::model::SessionAutomationClip,
    shares: CellShares<'_>,
) -> LauncherCellView {
    let song = app.cur.song_doc.song();
    let points = song.clip_contents.get(&sc.clip.content_id).and_then(common::model::ClipContent::automation_points);
    let line = points.map(|points| CellLine { range: app.target_scale(&lane.target), points: points.to_vec() });
    LauncherCellView {
        clip_id: sc.clip.id,
        name: Arc::from(song.content_name(sc.clip.content_id)),
        // per-clip 上書き > レーンの実効色 (アレンジの automation clip と同じ優先順)。
        color: track_color::to_renderer(track_color::effective_automation_clip_color(lane, &sc.clip)),
        muted: false,
        linked: is_shared(shares.refcounts, sc.clip.content_id),
        in_active_group: shares.active_groups.contains(&sc.clip.content_id),
        follow: sc.launch.follow.enabled,
        content_offset_beats: sc.clip.content_offset_beats,
        len_beats: sc.clip.length_beats,
        looping: sc.launch.looping,
        line,
        // オートメーションの content に絵は無い。
        thumbnail: None,
    }
}

/// オートメーションレーン行 1 本のセル群。
fn lane_row(
    app: &AppData,
    ml: &common::model::AutomationLane,
    key: common::model::AutomationLaneKey,
    shares: CellShares<'_>,
) -> LauncherRowView {
    let song = app.cur.song_doc.song();
    let cells: HashMap<u32, LauncherCellView> =
        ml.session_clips.iter().map(|sc| (sc.scene_id, lane_cell_view(app, ml, sc, shares))).collect();
    LauncherRowView {
        playback: ml.launcher,
        // レーン行は録音アームを持たない (空セルは常に停止 ■)。
        armed: false,
        group: None,
        // テンポ / 拍子レーンだけ `false` (engine の `for_each_launcher_row` と同じ 1 本)。
        launchable: ml.target.accepts_launcher_cells(),
        takes_cells: row_accepts_cells(song, LauncherRow::Lane(key)),
        cells,
        takes: TakeViews::new(),
    }
}

/// content `id` を 2 つ以上のクリップが参照しているか (共有マーク `⇌` の判定)。
///
/// **数え方の SSoT は `view_build::content_refcounts`** (`all_clips()` を通して arrangement と
/// launcher の両方を数える。`AppData::content_refcounts` が編集世代ごとにキャッシュ) で、ここはそれを
/// 引くだけ (セル 1 個ごとに全クリップを走査し直すと毎フレーム O(セル数 × クリップ数) になり、しかも
/// 数え方が 2 本に増えて片方だけ直すと表示が食い違う)。
fn is_shared(
    refcounts: &HashMap<common::model::ContentId, usize>,
    id: common::model::ContentId,
) -> bool {
    refcounts.get(&id).copied().unwrap_or(0) >= 2
}

/// engine が publish した**走行状態**を各行に被せ、進捗 (行 → `0..1`) と
/// 予約 (行 → [`QueuedView`]) を返す。解き方は Mixer の格子 / Launchpad と同じ
/// [`AppData::launcher_row_live`] (被せないと、音だけ次のセルへ進んでグリッドが前のセルを光らせ続ける)。
fn apply_running(
    app: &AppData,
    rows: &mut HashMap<ArrangementRowKey, LauncherRowView>,
) -> (HashMap<ArrangementRowKey, f32>, HashMap<ArrangementRowKey, QueuedView>) {
    let mut progress = HashMap::new();
    let mut queued = HashMap::new();
    for (key, row) in rows.iter_mut() {
        let (track_id, lane_id) = match key {
            ArrangementRowKey::Track(id) => (*id, 0),
            ArrangementRowKey::Lane(k) => (k.track, k.lane),
        };
        let live = if row.group.is_some() {
            app.group_row_live(track_id)
        } else {
            app.launcher_row_live(track_id, lane_id, row.playback, |id| {
                row.cells.values().find(|c| c.clip_id == id).map(|c| (c.len_beats, c.looping))
            })
        };
        row.playback = live.playback;
        if let Some((clip_id, remaining_beats)) = live.queued {
            queued.insert(*key, QueuedView { clip_id, remaining_beats });
        }
        if let Some(p) = live.progress {
            progress.insert(*key, p);
        }
    }
    (progress, queued)
}
