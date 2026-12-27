//! arrangement widget の入力ビュー構築 (S4b: 旧 `arrangement_view.rs` の mirror
//! 構築 + label / lane 派生を widget 内へ移設)。
//!
//! `AppData` (`song_doc` / `selection` / `ui_prefs` / `ui_ephemeral`) から widget が
//! 描画・hit-test に使うビュー構造体 ([`BuiltArrangement`]) を **直接** 組み立てる。
//! 旧設計は `ui/` の汎用 widget が `common::model` を触れないため mirror 型 +
//! `make_edit` 翻訳層を挟んでいたが、 widget が `daw_gui` に移ったので model 直読。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use daw_ui_renderer::{Color, Rect};

use crate::app::{AppData, MAX_ARRANGE_LANE_H_PX, MIN_ARRANGE_LANE_H_PX};
use crate::view::snap;
use crate::view::track_color;

use super::{
    ArrangementAutomationClip, ArrangementAutomationLane, ArrangementAutomationPoint,
    ArrangementMasterRow, ArrangementStyle, ArrangementTrack, ArrangementView,
    AutomationClipKey, AutomationPointKey, ClipThumbnail, ClipView, ClipKey,
    ClipEventFade, SectionView, TrackKind, pixel_snapped_scroll_beat, view_len_beats,
};

/// Arranger レーン上に確保する ruler の高さ (px)。draw() の RULER_H と一致。
pub(super) const RULER_H: f32 = 20.0;
/// Arranger レーン (曲のパート帯) の高さ (px)。ルーラー直下に確保。
const SECTION_LANE_H: f32 = 18.0;

/// `arrangement()` が受け取る、`AppData` から派生した 1 フレーム分のビュー。
/// 旧 `Ui::arrangement(tracks, sections, view, selected_*, style, master_row, make_edit)`
/// の全入力を 1 struct に束ねたもの。
pub(super) struct BuiltArrangement {
    /// `docs/plan_project_tabs.md` §5.6: retained state (drag session / hover) の id に
    /// 混ぜるタブの住所。タブごとに独立させ、切替で他タブのドラッグ状態が混ざらない。
    pub project: common::protocol::ProjectKey,
    pub tracks: Vec<ArrangementTrack>,
    pub sections: Vec<SectionView>,
    pub view: ArrangementView,
    pub style: ArrangementStyle,
    pub selected_clips: Vec<ClipKey>,
    /// 選択の SSoT (時間範囲)。描画はこれを帯として出す。
    pub time_selection: Option<common::model::TimeSelection>,
    pub selected_tracks: Vec<u32>,
    pub selected_automation_clips: Vec<AutomationClipKey>,
    pub selected_automation_points: Vec<AutomationPointKey>,
    pub master_row: ArrangementMasterRow,
    /// r.md #87: クリップランチャー帯の 1 フレーム分のビュー。
    pub launcher: super::launcher::LauncherView,
    /// r.md #157: コードトラックの帯の高さ (隠していれば 0) とビュー。
    pub chord_lane_h: f32,
    pub chord: super::run::chord_lane::ChordLaneView,
    /// カメラのレーンの帯の高さ (隠していれば 0)。
    pub camera_lane_h: f32,
}

/// ruler より下・lanes より上に積む帯 (Arranger 帯 + コードトラックの帯 + カメラのレーン) の高さ。
/// lanes の高さを式で出す所 (`tracks_visible` / `lane_h_bounds`) はこれを引く。
fn head_bands_h(app: &AppData) -> f32 {
    SECTION_LANE_H + super::run::chord_lane::lane_h(app) + super::run::camera_lane::lane_h(app)
}

/// `AppData` から widget 入力を組み立てる (旧 `arrangement_view::draw` L106-568)。
#[allow(clippy::too_many_lines)]
pub(super) fn build(app: &AppData, area: Rect) -> BuiltArrangement {
    // Phase 6 review perf (E11): depth / refcount を 1 度だけ batch 計算。
    let n_tracks = app.cur.song_doc.song().tracks.len();
    let mut id_to_parent: HashMap<u32, Option<u32>> = HashMap::with_capacity(n_tracks);
    for t in &app.cur.song_doc.song().tracks {
        id_to_parent.insert(t.id, t.parent_group_id);
    }
    let compute_depth = |track_id: u32| -> u8 {
        let mut cursor = id_to_parent.get(&track_id).copied().flatten();
        let mut depth: u8 = 0;
        let mut hops = 0u8;
        while let Some(pid) = cursor {
            depth = depth.saturating_add(1);
            hops = hops.saturating_add(1);
            if hops > 32 {
                break;
            }
            cursor = id_to_parent.get(&pid).copied().flatten();
        }
        depth
    };
    let refcount_by_content = app.content_refcounts();

    // gui_01 #068 / r.md #91 連動ハイライト: {選択 clip / automation clip / ランチャーセル} ∪
    // {前フレーム hover の clip / automation clip / セル} の content_id (refcount>=2)。
    // アレンジのクリップ・automation clip・ランチャー帯のセルは同じ content を共有し得るので、
    // 集合は 1 つ (どの面で触っても、同じ content を持つものが全部の面で光る)。
    let active_groups = active_share_groups(app, &refcount_by_content);

    // D3/D4: track/clip 名の `Arc<str>` キャッシュ (song_epoch 世代キー)。
    let labels = app.arrangement_labels();
    let lane_build_data = LaneBuildData {
        song: app.cur.song_doc.song(),
        refcount_by_content: &refcount_by_content,
        lane_height_overrides: &app.cur.view.look.automation_lane_row_overrides,
        hidden_lanes: &app.cur.view.look.hidden_automation_lanes,
        content_names: &labels.content_names,
        active_groups: &active_groups,
        lane_h_bounds: lane_h_bounds(area, head_bands_h(app)),
    };
    // r.md #131: 実効的に無効なトラック (行を沈め、clip を灰色にする)。
    let enabled = app.cur.song_doc.song().effectively_enabled_mask();
    // r.md #130: 移調に実効的に追従するか (追従しないトラックはヘッダに印)。
    let follows = app.cur.song_doc.song().follows_transpose_mask();
    let live_scope = app.live_param_scope();
    let volume_target = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume);
    let tracks: Vec<ArrangementTrack> = app
        .cur.song_doc
        .song()
        .tracks
        .iter()
        .enumerate()
        .map(|(track_idx, t)| ArrangementTrack {
            id: t.id,
            disabled: !enabled[track_idx],
            kind: if t.clips.iter().any(|c| {
                matches!(
                    app.cur.song_doc.song().clip_contents.get(&c.content_id),
                    Some(common::model::ClipContent::Video(_))
                        | Some(common::model::ClipContent::Image(_))
                        | Some(common::model::ClipContent::Text(_))
                )
            }) {
                TrackKind::Video
            } else {
                TrackKind::Audio
            },
            name: labels
                .track_names
                .get(&t.id)
                .cloned()
                .unwrap_or_else(|| Arc::from(t.display_name(track_idx).as_ref())),
            muted: t.muted,
            solo: t.solo,
            armed: t.armed,
            // r.md #21: `ArrangementTrack.volume` は **amp ドメイン** (struct doc「1.0 で unity」、
            // master 行 synthesize_master_track も 1.0、 consumer の run.rs は `amp_to_frac(t.volume)`
            // で frac 位置に直す)。 ここで amp_to_frac すると run.rs 側と合わせて **二重変換** になり、
            // +6dB へ上げたフェーダーが release で 0dB 位置へ部分的に戻っていた (drag 中は mouse frac
            // 直描画なので露呈せず、 停止中の静的表示だけがずれる = 「スケールが違う」 症状)。 amp を素通し。
            // 再生中はレーンの値 = 聴こえている音量。フェーダーは相対移動なので、静的な値を渡すとつかんだ瞬間に飛ぶ。
            volume: app.live_lane_value(&live_scope, crate::view::native_device::ParamOwner::of_track(t), &volume_target, t.volume),
            // mixer strip (`TrackMixEntry.peak_l_raw`) と同じ表示値 (弾道済み) を同じ index で引く。
            peak: app
                .cur.transport
                .live
                .track_peak_display
                .get(track_idx)
                .copied()
                .unwrap_or((0.0, 0.0)),
            clips: t
                .clips
                .iter()
                .map(|c| {
                    let content = app.cur.song_doc.song().clip_contents.get(&c.content_id);
                    ClipView {
                        id: c.id,
                        start_beat: c.start_beat,
                        len_beats: c.length_beats,
                        // r.md #68: 中身 (波形 / MIDI / fade / thumbnail) の x 写像は
                        // `start_beat - content_offset_beats` (= content 原点) を原点に、
                        // ビューのズーム 1 本で決まる (`geometry::content_map`)。
                        content_offset_beats: c.content_offset_beats,
                        name: labels
                            .clip_labels
                            .get(&ClipKey { track_id: t.id, clip_id: c.id })
                            .cloned()
                            .unwrap_or_else(|| clip_display_label(c, app.cur.song_doc.song())),
                        color: Some(clip_color_for(
                            track_color::to_renderer(track_color::effective_clip_color(t, c)),
                            enabled[track_idx],
                        )),
                        share_group_color: if refcount_by_content
                            .get(&c.content_id)
                            .copied()
                            .unwrap_or(0)
                            >= 2
                        {
                            Some(content_id_to_hue(c.content_id))
                        } else {
                            None
                        },
                        in_active_group: active_groups.contains(&c.content_id),
                        muted: c.muted,
                        // r.md #38: fade は content 種別に依らず全 event ぶん渡す
                        // (音声だけ / first event だけ だった旧実装を置換)。
                        // r.md #68: 座標系は **content-local のまま素通し**。 r.md #44 で
                        // 窓ローカルへ畳んでいたが、 それだと中身の原点が窓と一緒に動き、
                        // 端 drag の preview が「クリップ幅 ÷ クリップ長」 のスケールに頼る
                        // ことになる。 窓の offset は `ClipView::content_offset_beats` が持ち、
                        // 換算は `geometry::content_map` 1 本に集約した。
                        // r.md #132 残件: 窓に見えている片だけ、ひと続きの片は 1 つとして (掴み所は
                        // ひと続きの外側の端)。 `event_index` はひと続きの先頭の event。
                        fades: content.map_or_else(Vec::new, |ct| {
                            ct.window_fades(c.content_window())
                                .into_iter()
                                .map(|(i, fade)| ClipEventFade {
                                    event_index: u32::try_from(i).unwrap_or(u32::MAX),
                                    fade,
                                })
                                .collect()
                        }),
                        thumbnail: clip_thumbnail(app, content),
                    }
                })
                .collect(),
            parent_id: t.parent_group_id,
            depth: compute_depth(t.id),
            collapsed: app.cur.view.look.collapsed_groups.contains(&t.id),
            automation_lanes_collapsed: !app.automation_lanes_expanded(t.id),
            automation_lanes: build_arrangement_automation_lanes(
                t,
                lane_build_data,
                &|tgt| app.plugin_param_range(tgt),
                &|tgt| labels.lane_node_label(tgt),
            ),
            row_h: app.cur.view.look.track_row_overrides.get(&t.id).copied(),
            color: Some(track_color::to_renderer(track_color::effective_track_color(t))),
            marks: super::header::TrackMarks::of(app, t, follows[track_idx]),
        })
        .collect();

    // **アレンジのクリップ選択だけ** (時間範囲からの導出)。ランチャーのセル選択は
    // 別の面なので混ぜない — 帯へは `LauncherView::selected` が別口で運ぶ
    // (混ぜたときに何が壊れるかは同フィールドの doc)。 `selected_clip_refs()` は
    // セル選択中にセルの key を返すので、 ここだけはアレンジ限定の導出を使う。
    let selected_clips: Vec<ClipKey> = app
        .arrangement_selected_clip_refs()
        .into_iter()
        .map(|k| ClipKey { track_id: k.track_id, clip_id: k.clip_id })
        .collect();

    let selected_tracks: Vec<u32> = app.cur.selection.selected_track_ids.clone();

    let zoom = app.cur.view.look.arrange_zoom_x.max(1.0);
    let row_h = app.cur.view.look.arrange_track_row_h.max(1.0);
    // r.md #87: アレンジのレーンの幅は **ランチャー帯を引いた残り**。 ここが帯を
    // 引き忘れると、 描画と hit-test は自分同士では揃うのに `view.len_beats` の分母
    // だけ広く、 `arrange_zoom_x` の 1 拍あたり px と実際の描画が食い違う (auto-fit が
    // 毎回わずかに外す形で出る)。 帯幅の式は `resolve_pane_w_raw` の 1 本だけ。
    let launcher_pane_w = super::launcher::layout::resolve_pane_w_raw(
        app.cur.view.look.launcher_layout,
        app.cur.view.look.launcher_width,
        (area.w - app.cur.view.look.arrange_header_w).max(1.0),
        app.cur.song_doc.song().any_launcher_owned_row(),
    );
    let lanes_w = (area.w - app.cur.view.look.arrange_header_w - launcher_pane_w).max(1.0);
    let loop_range = app.cur.transport.loop_region.range();
    let data_generation = data_generation(&tracks);

    // r.md #53: 表示原点はデバイスピクセル境界に載せる (`clip_to_rect` が使うのと同じ
    // `beat_to_px` で丸めるので、スクロール中は全アイテムが整数 px の剛体平行移動になる)。
    let scroll_beat_raw = app.cur.view.look.arrange_scroll_beat;
    let view = ArrangementView {
        start_beat: pixel_snapped_scroll_beat(scroll_beat_raw, lanes_w, zoom),
        scroll_beat_raw,
        len_beats: view_len_beats(lanes_w, zoom),
        zoom_range: app.arrange_zoom_range(),
        track_top: app.cur.view.look.arrange_track_top,
        // r.md #63: 分母は「行が実際に描かれる高さ」 = ruler と Arranger 帯を除いた lanes 高さ。
        // ここは heavy cache キーにしか使わないが、 `area.h - RULER_H` のままだと同じ誤式の
        // 3 つ目のコピーとして残り、 次に誰かが「lanes の高さ」 としてコピーする種になる。
        tracks_visible: ((area.h - RULER_H - head_bands_h(app)) / row_h).max(1.0),
        track_row_h: row_h,
        header_w: app.cur.view.look.arrange_header_w,
        ruler_h: RULER_H,
        playhead_beat: app.cur.transport.playhead_beat,
        home_beat: app.cur.transport.home_beat,
        loop_range,
        data_generation,
        bpm: app.cur.song_doc.song().bpm,
        time_sig: app.cur.song_doc.song().time_sig,
        snap: snap::arrange_snap_config(app),
        arranger_lane_h: SECTION_LANE_H,
        automation_follows_clips: app.ui_prefs.automation_follows_clips,
    };

    // r.md #48: style の色は **いま有効なテーマ** から組む (`const STYLE` / `Default` は
    // runtime パレットを読めない)。ここで上書きするのは色ではない寸法と、意図的に描画を
    // 止める 1 色だけ。
    let style = ArrangementStyle {
        track_text_size: 11.0,
        master_row_label_size: 11.0,
        indent_px: 8.0,
        ..ArrangementStyle::from_theme(&app.theme)
    };

    // `selected_clips` と同じく **時間範囲からの導出**で、**アレンジ側だけ**
    // (レーン行のセルは混ぜない)。 明示リスト `selection.selected_automation_clips` は
    // 常にこの部分集合 (根拠は `arrangement_selected_automation_clip_refs` の doc)。
    let selected_automation_clips: Vec<AutomationClipKey> = app
        .arrangement_selected_automation_clip_refs()
        .into_iter()
        .map(|k| AutomationClipKey { track: k.track, lane: k.lane, clip: k.clip })
        .collect();

    let selected_automation_points: Vec<AutomationPointKey> = app
        .cur.selection
        .selected_automation_points
        .iter()
        .map(|k| AutomationPointKey {
            clip: AutomationClipKey { track: k.track_id, lane: k.lane_id, clip: k.clip_id },
            point_idx: k.point_idx,
        })
        .collect();

    // master row: Song.song_lanes → automation lane 群。
    let master_row_lanes = build_arrangement_lanes_from_slice(
        &app.cur.song_doc.song().song_lanes,
        common::model::MASTER_TRACK_ID,
        lane_build_data,
        &|tgt| app.plugin_param_range(tgt),
        &|tgt| labels.lane_node_label(tgt),
    );
    let master_row = ArrangementMasterRow {
        automation_lanes_collapsed: !app.automation_lanes_expanded(common::model::MASTER_TRACK_ID),
        automation_lanes: master_row_lanes,
        peak: {
            let [l, r] = app.cur.transport.live.master_meter.peak;
            (l, r)
        },
        height_px_override: None,
    };

    let sections: Vec<SectionView> = app
        .cur.song_doc
        .song()
        .sections
        .iter()
        .map(|s| SectionView {
            id: s.id,
            name: labels
                .section_names
                .get(&s.id)
                .cloned()
                .unwrap_or_else(|| Arc::from(s.name.as_str())),
            color: s.color,
            start_beat: s.start_beat,
            len_beats: s.len_beats,
            selected: app.cur.selection.selected_section_ids.contains(&s.id),
        })
        .collect();

    let launcher = super::launcher::build::build(
        app,
        &tracks,
        &master_row.automation_lanes,
        super::launcher::build::CellShares { refcounts: &refcount_by_content, active_groups: &active_groups },
    );

    BuiltArrangement {
        project: app.pk(),
        tracks,
        sections,
        view,
        style,
        selected_clips,
        time_selection: app.cur.selection.time.clone(),
        selected_tracks,
        selected_automation_clips,
        selected_automation_points,
        master_row,
        launcher,
        chord_lane_h: super::run::chord_lane::lane_h(app),
        chord: super::run::chord_lane::build_view(app),
        camera_lane_h: super::run::camera_lane::lane_h(app),
    }
}

// ---------------------------------------------------------------------------
// video / image clip のサムネイル (SSoT)
// ---------------------------------------------------------------------------

/// video / image content の **先頭 event** のサムネイル (GPU texture 上げ済みのものだけ)。
///
/// r.md #68: thumbnail も「中身」 なので、 それが表す event の content-local 開始拍を
/// 添える (widget は content 原点基準で置き、 矩形で切り抜く = 端 drag しても絵が動かない)。
///
/// r.md #94: アレンジのクリップ ([`ClipView::thumbnail`]) とランチャーのセル
/// ([`super::launcher::LauncherCellView::thumbnail`]) の両方がここを通る。 texture の
/// 供給元 (`ui_ephemeral.video_texture_cache` / `image_texture_cache`) は source 単位で
/// project 全体に共有されているので、 セッションビューにしか居ないクリップも同じ cache
/// を引く (decode の work-list は `begin_asset_decode` が `media.*_sources` を全件回す =
/// クリップの居場所に依らない)。 decode 待ちなら `None` (= fill だけ描かれる)。
pub(super) fn clip_thumbnail(
    app: &AppData,
    content: Option<&common::model::ClipContent>,
) -> Option<ClipThumbnail> {
    let media = &app.cur.song_doc.song().media;
    content
        .and_then(|ct| ct.video_events())
        .and_then(|events| events.first())
        .and_then(|ev| {
            let texture = *app.cur.peph.video_texture_cache.get(&ev.source_id)?;
            let src = media.video_sources.get(&ev.source_id)?;
            Some(ClipThumbnail {
                texture,
                width: src.width,
                height: src.height,
                start_in_content_beats: ev.event_start_in_clip_beats,
            })
        })
        .or_else(|| {
            let events = content?.image_events()?;
            let ev = events.first()?;
            let texture = *app.cur.peph.image_texture_cache.get(&ev.source_id)?;
            let src = media.image_sources.get(&ev.source_id)?;
            Some(ClipThumbnail {
                texture,
                width: src.width,
                height: src.height,
                start_in_content_beats: ev.event_start_in_clip_beats,
            })
        })
}

// ---------------------------------------------------------------------------
// clip の表示の導出 (共有の判定 / 色 / 名前、SSoT)
// ---------------------------------------------------------------------------

/// content ごとの参照数 (共有マーク `⇌` / 連動ハイライトの判定の元)。全クリップを走査するので、組むのは
/// Song の編集世代ごとに 1 度だけ (`AppData::content_refcounts` のキャッシュ)。アレンジ / ランチャー帯 /
/// Mixer の格子は毎フレームそこから引き、セル 1 個ごとには数え直さない。
///
/// r.md #87: 参照数え上げは **`all_clips()` を通す** (arrangement + launcher の両方)。
/// 片方を数え落とすと共有マーク (`⇌`) がランチャーを跨いだ共有で出ないし、同じ
/// 数え落としが GC 側では「セルの中身が黙って消える」に化ける
/// (`common/src/model/track.rs::all_clips` の doc)。
pub(crate) fn content_refcounts(song: &common::model::Song) -> HashMap<common::model::ContentId, usize> {
    let mut refcount_by_content: HashMap<common::model::ContentId, usize> = HashMap::new();
    let lanes = song.tracks.iter().flat_map(|t| &t.automation_lanes).chain(&song.song_lanes);
    let ids = song
        .tracks
        .iter()
        .flat_map(|t| t.all_clips().map(|c| c.content_id))
        .chain(lanes.flat_map(|l| l.all_clips().map(|c| c.content_id)));
    for id in ids {
        *refcount_by_content.entry(id).or_insert(0) += 1;
    }
    refcount_by_content
}

/// gui_01 #068 / r.md #91: 連動ハイライトの対象 content 集合。
///
/// {選択中のアレンジ clip} ∪ {選択中の automation clip} ∪ {選択中のランチャーセル} ∪
/// {前フレームにポインタが乗っていた clip / automation clip / セル} の `content_id` のうち、
/// 共有されているもの (refcount >= 2) だけ。アレンジ・automation lane・ランチャー帯の
/// どの面で触っても、同じ content を持つものが全部の面で光る (集合は 1 つ)。
///
/// hover 源は `ui_ephemeral.arrange_hover_content` 1 本 (`arrangement_view` が 3 面の hover を
/// 解決して 1 フレーム遅れで持つ)。選択は各面の選択集合をここで content へ解く。
pub(crate) fn active_share_groups(
    app: &AppData,
    refcount_by_content: &HashMap<common::model::ContentId, usize>,
) -> HashSet<common::model::ContentId> {
    let sel = &app.cur.selection;
    if sel.time.is_none()
        && sel.selected_automation_clips.is_empty()
        && sel.selected_launcher_cells.is_empty()
        && app.cur.peph.arrange_hover_content.is_none()
    {
        return HashSet::new();
    }
    let song = app.cur.song_doc.song();
    let is_shared =
        |cid: common::model::ContentId| refcount_by_content.get(&cid).copied().unwrap_or(0) >= 2;
    let mut set = HashSet::new();
    let mut add = |cid: common::model::ContentId| {
        if is_shared(cid) {
            set.insert(cid);
        }
    };
    // content を引く口は `clip_by_id` (= `all_clips` 契約: アレンジのクリップもセルも同じ id 空間)。
    let track_clip_content = |k: ClipKey| {
        song.track_by_id(k.track_id)
            .and_then(|t| t.clip_by_id(k.clip_id))
            .map(|c| c.content_id)
    };
    let lane_clip_content = |k: common::model::AutomationClipKey| {
        song.automation_lane_by_key(k.track, k.lane)
            .and_then(|l| l.clip_by_id(k.clip))
            .map(|c| c.content_id)
    };
    for r in app.selected_clip_refs() {
        if let Some(cid) = track_clip_content(r) {
            add(cid);
        }
    }
    for k in &sel.selected_automation_clips {
        if let Some(cid) = lane_clip_content(*k) {
            add(cid);
        }
    }
    for cell in &sel.selected_launcher_cells {
        let cid = match *cell {
            crate::event_launcher::LauncherCellKey::Track(k) => track_clip_content(k),
            crate::event_launcher::LauncherCellKey::Lane(k) => lane_clip_content(k),
        };
        if let Some(cid) = cid {
            add(cid);
        }
    }
    if let Some(cid) = app.cur.peph.arrange_hover_content {
        add(cid);
    }
    set
}

/// r.md #131: clip の表示色。実効的に無効なトラックの clip は **灰色** (輝度を保った無彩色 — 明るい clip は明るい灰、
/// 暗い clip は暗い灰のままなので、ラベル / 波形の極性判定 `clip_effective_fill` 以降はそのまま効く)。
pub(crate) fn clip_color_for(color: Color, track_enabled: bool) -> Color {
    if track_enabled {
        return color;
    }
    let l = daw_ui_core::color::relative_luminance(color.r, color.g, color.b);
    Color::rgba(l, l, l, color.a)
}

/// widget の heavy cache 無効化キー (描画内容そのものを hash)。
/// 使われるのは `run.rs` の `viewport_key` の 1 成分としてのみ。
///
/// r.md #58 同件: **hover 由来で毎フレーム変わる値を混ぜない**。 特に
/// `ClipView::in_active_group` — これは hover したリンクグループを強調するためだけの
/// 値で、 読むのは cached **外**の `draw_active_group_overlay` だけ。 混ぜると、
/// リンククリップにマウスを乗せるたびにアレンジ全体 (グリッド + 全クリップ + 全
/// オートメーションレーン) の heavy cache が捨てられて再構築される。
/// widget 側は `fold_arrangement_clip_hash_ignores_in_active_group` で同じ契約を
/// テスト固定しているが、 caller がここで迂回していた (2026-08-16 に是正)。
pub(super) fn data_generation(tracks: &[ArrangementTrack]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    tracks.len().hash(&mut h);
    for (i, t) in tracks.iter().enumerate() {
        i.hash(&mut h);
        t.id.hash(&mut h);
        t.name.hash(&mut h);
        (t.muted, t.solo, t.armed).hash(&mut h);
        // 音量は混ぜない: 読むのは cache の外で描くヘッダだけで、再生中は毎フレーム変わり得る。
        t.parent_id.hash(&mut h);
        t.depth.hash(&mut h);
        (t.collapsed, t.automation_lanes_collapsed).hash(&mut h);
        t.clips.len().hash(&mut h);
        for c in &t.clips {
            c.id.hash(&mut h);
            c.name.hash(&mut h);
            c.muted.hash(&mut h);
            c.share_group_color.map(f32::to_bits).hash(&mut h);
            if let Some(col) = c.color {
                [col.r, col.g, col.b, col.a].map(f32::to_bits).hash(&mut h);
            }
        }
        for lane in &t.automation_lanes {
            lane.label.hash(&mut h);
            [lane.color.r, lane.color.g, lane.color.b].map(f32::to_bits).hash(&mut h);
            for ac in &lane.clips {
                ac.id.hash(&mut h);
                ac.name.hash(&mut h);
                if let Some(col) = ac.color {
                    [col.r, col.g, col.b, col.a].map(f32::to_bits).hash(&mut h);
                }
            }
        }
    }
    h.finish()
}

/// gui_01 #019: 共有 clip 群の識別用 hue 計算。golden ratio で `[0.0, 1.0)` 一様分布。
fn content_id_to_hue(content_id: common::model::ContentId) -> f32 {
    const GOLDEN_RATIO_CONJUGATE: f32 = 0.618_034;
    (content_id as f32 * GOLDEN_RATIO_CONJUGATE).fract()
}

/// text clip の widget display label (32 文字 cap、非 Text / 空は `None`)。
///
/// 本文は **クリップの窓に見えている最初の字幕** から読む — Inspector の本文と rename の確定先
/// (`handler::clip_window`、窓に見えている片だけに効く) と同じ片。 content の先頭を読むと、分割の片の
/// クリップで本文を変えてもラベルが別の片の本文のまま残る。
fn text_clip_label(
    clip: &common::model::Clip,
    contents: &HashMap<common::model::ContentId, common::model::ClipContent>,
) -> Option<String> {
    let events = contents.get(&clip.content_id)?.text_events()?;
    let ev = events.get(*common::model::shown_indices(events, clip.content_window()).first()?)?;
    if ev.text.is_empty() {
        return None;
    }
    const MAX_CHARS: usize = 32;
    let total = ev.text.chars().count();
    if total <= MAX_CHARS {
        Some(ev.text.clone())
    } else {
        let mut head: String = ev.text.chars().take(MAX_CHARS).collect();
        head.push('…');
        Some(head)
    }
}

/// MIDI ノート歌詞を start_beat 昇順で連結 (32 文字 cap)。歌詞無し / 非 MIDI は `None`。
fn lyric_clip_label(
    clip: &common::model::Clip,
    contents: &HashMap<common::model::ContentId, common::model::ClipContent>,
) -> Option<String> {
    let notes = contents.get(&clip.content_id)?.notes()?;
    let mut with_lyric: Vec<(f64, &str)> = notes
        .iter()
        .filter_map(|n| n.lyric.as_deref().map(|l| (n.start_beat, l)))
        .filter(|(_, l)| !l.is_empty())
        .collect();
    if with_lyric.is_empty() {
        return None;
    }
    with_lyric.sort_by(|a, b| a.0.total_cmp(&b.0));
    const MAX_CHARS: usize = 32;
    let mut out = String::new();
    let mut count = 0usize;
    for (_, lyric) in with_lyric {
        for ch in lyric.chars() {
            if count >= MAX_CHARS {
                out.push('…');
                return Some(out);
            }
            out.push(ch);
            count += 1;
        }
    }
    Some(out)
}

/// クリップの表示名を導出する (SSoT)。**明示名優先**で Text 本文 → content_name →
/// MIDI 歌詞 → 空 の順で解決する (詳細は旧 arrangement_view の doc 参照)。
pub(crate) fn clip_display_label(clip: &common::model::Clip, song: &common::model::Song) -> Arc<str> {
    if let Some(t) = text_clip_label(clip, &song.clip_contents) {
        return Arc::from(t);
    }
    let explicit = song.content_name(clip.content_id);
    if !explicit.is_empty() {
        return Arc::from(explicit);
    }
    if let Some(l) = lyric_clip_label(clip, &song.clip_contents) {
        return Arc::from(l);
    }
    Arc::from("")
}

// ---------------------------------------------------------------------------
// automation lane の派生
// ---------------------------------------------------------------------------

/// 表示に使うレーン行高の `(min, max)`。
///
/// min は track 行と同じ `MIN_ARRANGE_ROW_H` (= `MIN_ARRANGE_LANE_H_PX`)。 `X` (fit) が
/// 全行を同じ高さに敷き詰めるので、 lane 行だけ別の下限を持つと fit の値が押し戻されて
/// lane 行が他より高くなる。 max は **レーンが描かれるペインの高さ**
/// (`geometry::lane_pane_cap_px`) と絶対上限の小さい方。min を下回らせないのは、ペインが
/// 極端に小さいフレーム (起動直後 / 帯を畳んだ瞬間) で全レーンが 0 px に潰れないようにするため。
fn lane_h_bounds(area: Rect, head_bands_h: f32) -> (u16, u16) {
    let lanes_h = (area.h - RULER_H - head_bands_h).max(0.0);
    let min = MIN_ARRANGE_LANE_H_PX;
    let max = MAX_ARRANGE_LANE_H_PX.min(super::geometry::lane_pane_cap_px(lanes_h)).max(min);
    (min, max)
}

/// lane build の context (song + 各 lookup 表)。
#[derive(Clone, Copy)]
struct LaneBuildData<'a> {
    song: &'a common::model::Song,
    refcount_by_content: &'a HashMap<common::model::ContentId, usize>,
    lane_height_overrides: &'a HashMap<common::model::AutomationLaneKey, u16>,
    /// アレンジで隠しているレーン (`UiPrefs::hidden_automation_lanes`)。
    hidden_lanes: &'a HashSet<common::model::AutomationLaneKey>,
    content_names: &'a HashMap<common::model::ContentId, Arc<str>>,
    /// r.md #91: 連動ハイライトの対象 content 集合 (`active_share_groups`)。
    active_groups: &'a HashSet<common::model::ContentId>,
    /// 表示に使うレーン行高の上下限 `(min, max)`。max は **今のペイン高**なので、
    /// 保存済みの巨大な高さもペインに収まる (`geometry::lane_pane_cap_px` の doc)。
    lane_h_bounds: (u16, u16),
}

fn build_arrangement_automation_lanes(
    track: &common::model::Track,
    data: LaneBuildData<'_>,
    range_of: &dyn Fn(&common::model::AutomationTarget) -> Option<(f64, f64)>,
    param_name_of: &dyn Fn(&common::model::AutomationTarget) -> Option<Arc<str>>,
) -> Vec<ArrangementAutomationLane> {
    build_arrangement_lanes_from_slice(&track.automation_lanes, track.id, data, range_of, param_name_of)
}

/// model の automation point 1 つを widget の point へ写す。
///
/// r.md #73: **`value_plain` と `value_norm` を同じ model 点から両方作る** —
/// 片方から片方を再変換しないこと。`plain_to_norm_ranged` は末尾で `clamp(0, 1)` するので、
/// 窓の外に出る値 (`GroupTransform::X` 等) は norm から復元できない。
/// 曲線の評価 / hit-test / 逆算は `value_plain`、点 dot の y / drag の delta は `value_norm`。
fn widget_point(
    p: &common::model::AutomationPoint,
    target: &common::model::AutomationTarget,
    range: Option<(f64, f64)>,
    content_offset_beats: f64,
) -> ArrangementAutomationPoint {
    ArrangementAutomationPoint {
        // r.md #73: 曲線編集は安定 id で point を指す (アーキテクチャ不変条件 1)。
        id: p.id,
        // r.md #44: widget は clip の窓ローカル座標で描く
        // (curve は content-local なので窓の offset を引く)。
        time_beat: p.time_beat - content_offset_beats,
        value_norm: common::automation::plain_to_norm_ranged(target, p.value, range),
        value_plain: p.value,
        curve: p.curve,
    }
}

fn build_arrangement_lanes_from_slice(
    lanes: &[common::model::AutomationLane],
    track_id: u32,
    data: LaneBuildData<'_>,
    range_of: &dyn Fn(&common::model::AutomationTarget) -> Option<(f64, f64)>,
    param_name_of: &dyn Fn(&common::model::AutomationTarget) -> Option<Arc<str>>,
) -> Vec<ArrangementAutomationLane> {
    let LaneBuildData {
        song,
        refcount_by_content,
        lane_height_overrides,
        hidden_lanes,
        content_names,
        active_groups,
        lane_h_bounds,
    } = data;
    lanes
        .iter()
        .map(|lane| {
            let param_name = param_name_of(&lane.target);
            let display = lane_target_display(&lane.target, param_name);
            let range = range_of(&lane.target);
            let default_value_norm =
                common::automation::plain_to_norm_ranged(&lane.target, lane.default_value, range);
            let clips: Vec<ArrangementAutomationClip> = lane
                .clips
                .iter()
                .map(|c| {
                    let points: Vec<ArrangementAutomationPoint> = song
                        .clip_contents
                        .get(&c.content_id)
                        .and_then(|cc| cc.automation_points())
                        .unwrap_or(&[])
                        .iter()
                        .map(|p| widget_point(p, &lane.target, range, c.content_offset_beats))
                        .collect();
                    ArrangementAutomationClip {
                        id: c.id,
                        start_beat: c.start_beat,
                        len_beats: c.length_beats,
                        name: content_names
                            .get(&c.content_id)
                            .cloned()
                            .unwrap_or_else(|| Arc::from(song.content_name(c.content_id))),
                        points,
                        share_group_color: if refcount_by_content
                            .get(&c.content_id)
                            .copied()
                            .unwrap_or(0)
                            >= 2
                        {
                            Some(content_id_to_hue(c.content_id))
                        } else {
                            None
                        },
                        color: c.color.map(track_color::to_renderer),
                        in_active_group: active_groups.contains(&c.content_id),
                    }
                })
                .collect();
            ArrangementAutomationLane {
                id: lane.id,
                // r.md #73: 曲線を再生と同じ plain 空間で評価するために widget が持つ。
                // `range` は上の `range_of(&lane.target)` と同じもの (= point の
                // `value_norm` / `default_value_norm` と同じ写像を共有する)。
                target: lane.target.clone(),
                plugin_range: range,
                label: display.label,
                // ユーザー上書き > 対象種別の識別色 (`track_color::effective_lane_color` と同じ規則)。
                color: lane.color.map_or(display.color, track_color::to_renderer),
                enabled: lane.enabled,
                // 非表示は Song ではなく view 側 (`UiPrefs::hidden_automation_lanes`) が持つ。
                visible: !hidden_lanes.contains(&common::model::AutomationLaneKey {
                    track: track_id,
                    lane: lane.id,
                }),
                // session override → model の順で解き、**最後にペイン高で頭打ち**にする。
                height_px: lane_height_overrides
                    .get(&common::model::AutomationLaneKey { track: track_id, lane: lane.id })
                    .copied()
                    .unwrap_or(lane.height_px)
                    .clamp(lane_h_bounds.0, lane_h_bounds.1),
                default_value_norm,
                clips,
            }
        })
        .collect()
}

/// レーンの名前 (アレンジのレーンの見出しと同じ 1 本)。Mixer の格子のレーンの列の見出しが使う。
#[must_use]
pub(crate) fn lane_label(app: &AppData, target: &common::model::AutomationTarget) -> Arc<str> {
    lane_target_display(target, app.arrangement_labels().lane_node_label(target)).label
}

/// レーンの識別色 (対象種別ごとの固定色)。`AutomationClip::color == None` のときの実効色で、
/// color_picker の初期値 (`render_color_picker_overlay`) が widget と同じ 1 本から引くための口。
#[must_use]
pub fn lane_identity_color(target: &common::model::AutomationTarget) -> Color {
    lane_target_display(target, None).color
}

struct LaneDisplay {
    label: Arc<str>,
    /// lane の **アイデンティティ色** (「どのパラメータのレーンか」 を運ぶカテゴリ色)。
    ///
    /// r.md #48: テーマ非従属 — テーマを切り替えても Volume は青、Pan は緑のままにする
    /// (ユーザーが color_picker で選ぶトラック色と同じ扱い)。薄い面の上で沈む問題は
    /// トークンを増やして解くのではなく、描画側 (`draw_automation_lane`) が
    /// `Palette::adapt_on` で **色相・彩度を保ったまま明度だけ寄せて** 解く。
    color: Color,
}

thread_local! {
    /// lane label の per-frame `Arc::from` 解消用 intern テーブル。
    static LANE_LABEL_INTERN: std::cell::RefCell<HashMap<Box<str>, Arc<str>>> =
        std::cell::RefCell::new(HashMap::new());
    /// SendGain "Send N" を安定 send id で intern。
    static SEND_LABEL_INTERN: std::cell::RefCell<HashMap<u32, Arc<str>>> =
        std::cell::RefCell::new(HashMap::new());
}

fn intern_label(s: &str) -> Arc<str> {
    LANE_LABEL_INTERN.with(|c| {
        let mut m = c.borrow_mut();
        if let Some(a) = m.get(s) {
            return a.clone();
        }
        let a: Arc<str> = Arc::from(s);
        m.insert(Box::from(s), a.clone());
        a
    })
}

fn intern_send_label(send_id: u32) -> Arc<str> {
    SEND_LABEL_INTERN.with(|c| {
        c.borrow_mut()
            .entry(send_id)
            .or_insert_with(|| Arc::from(format!("Send {send_id}")))
            .clone()
    })
}

/// 内蔵 device のレーン色 (Comp / Bus Comp / Limiter = 橙、EQ / Tone EQ = 青緑、
/// Reverb = 藤、Delay = 黄緑、Auto Filter = 桃)。
fn native_lane_color(kind: common::model::NativeKind) -> Color {
    use common::model::NativeKind as K;
    match kind {
        K::Comp | K::BusComp => Color::rgb(0.95, 0.65, 0.35),
        K::Eq | K::ToneEq => Color::rgb(0.40, 0.85, 0.80),
        K::Reverb => Color::rgb(0.70, 0.55, 0.95),
        K::Delay => Color::rgb(0.70, 0.85, 0.40),
        K::AutoFilter => Color::rgb(0.95, 0.50, 0.65),
    }
}

/// `device_param_name` (song を引いたノード名つきの名前、`ArrLabelCache::lane_node_label`) の lane ラベル。
/// 解決できない (song 無しで呼ばれた / ノードが消えた) ときは `fallback`。ノード名はユーザーが変えられる
/// ので intern しない (世代キャッシュが持つ `Arc` をそのまま使う)。
fn node_label(device_param_name: Option<Arc<str>>, fallback: impl FnOnce() -> Arc<str>) -> Arc<str> {
    device_param_name.unwrap_or_else(fallback)
}

fn lane_target_display(
    target: &common::model::AutomationTarget,
    device_param_name: Option<Arc<str>>,
) -> LaneDisplay {
    use common::model::{AutomationTarget, ImageBuiltinParam, TrackBuiltinParam};
    match target {
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume) => LaneDisplay {
            label: intern_label("Volume"),
            color: Color::rgb(0.42, 0.78, 0.95),
        },
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan) => LaneDisplay {
            label: intern_label("Pan"),
            color: Color::rgb(0.55, 0.92, 0.55),
        },
        // r.md #110: Parallel chain の gain / pan (Volume / Pan と同じ見た目)。r.md #129 (§7.4):
        // 同じトラックに Parallel が複数あっても見分けられるよう、ラベルは chain / Parallel の名前つき
        // ("Chain 1: Gain")。
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ChainGain { .. }) => LaneDisplay {
            label: node_label(device_param_name, || intern_label("Chain Gain")),
            color: Color::rgb(0.42, 0.78, 0.95),
        },
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ChainPan { .. }) => LaneDisplay {
            label: node_label(device_param_name, || intern_label("Chain Pan")),
            color: Color::rgb(0.55, 0.92, 0.55),
        },
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ParallelOutGain { .. }) => LaneDisplay {
            label: node_label(device_param_name, || intern_label("Parallel Out")),
            color: Color::rgb(0.42, 0.78, 0.95),
        },
        // r.md #112: クロスオーバー周波数 (EQ と同じ青緑系 = 周波数の色)。
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ParallelSplitFreq { edge, .. }) => LaneDisplay {
            label: node_label(device_param_name, || {
                intern_label(&format!("Split {}", crate::automation_label::split_edge_label(*edge)))
            }),
            color: Color::rgb(0.40, 0.80, 0.75),
        },
        // r.md #114: Selector のアクティブ chain (切替 = 段階なので橙で他と分ける)。
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::ParallelSelect { .. }) => LaneDisplay {
            label: node_label(device_param_name, || intern_label("Active")),
            color: Color::rgb(0.95, 0.65, 0.35),
        },
        // r.md #151: device の Mix (ゲイン系と同じ色)。
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::DeviceMix { .. }) => LaneDisplay {
            label: node_label(device_param_name, || intern_label("Mix")),
            color: Color::rgb(0.42, 0.78, 0.95),
        },
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::Mute) => LaneDisplay {
            label: intern_label("Mute"),
            color: Color::rgb(0.92, 0.45, 0.40),
        },
        AutomationTarget::TrackBuiltin(TrackBuiltinParam::SendGain { send_id, .. }) => LaneDisplay {
            label: intern_send_label(*send_id),
            color: Color::rgb(0.85, 0.75, 0.40),
        },
        // r.md #129 (§7.4): 内蔵 device。EQ 系は青緑 / コンプ系は橙で、fx (紫) や volume (水色)
        // と一目で分かれる色に置く。色は song を引かずに種類で決める (song 無しで呼ばれる)。
        // ラベルは song を引ける側の device 名 ("Comp 2: Thr") があればそれ、無ければ
        // song 非依存の SSoT (`automation_target_display_name`)。
        AutomationTarget::NativeParam { param, .. } => LaneDisplay {
            label: node_label(device_param_name, || {
                intern_label(&crate::automation_label::automation_target_display_name(target))
            }),
            color: native_lane_color(param.kind()),
        },
        AutomationTarget::MasterLimiter(_) => LaneDisplay {
            label: intern_label(&crate::automation_label::automation_target_display_name(target)),
            color: native_lane_color(common::model::NativeKind::Comp),
        },
        AutomationTarget::PluginParam { param_id, .. } => LaneDisplay {
            label: node_label(device_param_name, || intern_label(&format!("Param {param_id}"))),
            color: Color::rgb(0.78, 0.55, 0.92),
        },
        // r.md #89: モジュレーターのツマミ / 変調の深さ。ソース名まで入った表示は
        // song を引ける側 (`AppData::automation_target_label`) が担う。
        AutomationTarget::ModSourceParam { source_id, param } => LaneDisplay {
            label: intern_label(&format!("Mod {source_id} \u{25b8} {}", param.label())),
            color: Color::rgb(0.55, 0.80, 0.95),
        },
        AutomationTarget::ModRoutingDepth { routing_id } => LaneDisplay {
            label: intern_label(&format!("Mod #{routing_id} depth")),
            color: Color::rgb(0.55, 0.80, 0.95),
        },
        AutomationTarget::SongTempo => LaneDisplay {
            label: intern_label("Tempo"),
            color: Color::rgb(0.95, 0.85, 0.55),
        },
        AutomationTarget::SongTimeSigNumerator => LaneDisplay {
            label: intern_label("Time Sig"),
            color: Color::rgb(0.95, 0.85, 0.55),
        },
        AutomationTarget::SongTranspose => LaneDisplay {
            label: intern_label("Transpose"),
            color: Color::rgb(0.95, 0.85, 0.55),
        },
        AutomationTarget::ImageBuiltin(ImageBuiltinParam::X) => LaneDisplay {
            label: intern_label("Image X"),
            color: Color::rgb(0.90, 0.65, 0.85),
        },
        AutomationTarget::ImageBuiltin(ImageBuiltinParam::Y) => LaneDisplay {
            label: intern_label("Image Y"),
            color: Color::rgb(0.90, 0.65, 0.85),
        },
        AutomationTarget::ImageBuiltin(ImageBuiltinParam::W) => LaneDisplay {
            label: intern_label("Image W"),
            color: Color::rgb(0.85, 0.65, 0.90),
        },
        AutomationTarget::ImageBuiltin(ImageBuiltinParam::H) => LaneDisplay {
            label: intern_label("Image H"),
            color: Color::rgb(0.85, 0.65, 0.90),
        },
        AutomationTarget::ImageBuiltin(ImageBuiltinParam::Opacity) => LaneDisplay {
            label: intern_label("Image Opacity"),
            color: Color::rgb(0.92, 0.78, 0.70),
        },
        AutomationTarget::ImageBuiltin(ImageBuiltinParam::Rotation) => LaneDisplay {
            label: intern_label("Image Rotation"),
            color: Color::rgb(0.75, 0.92, 0.92),
        },
        AutomationTarget::TextBuiltin(p) => {
            use common::model::TextBuiltinParam as T;
            let (label, color): (&'static str, Color) = match p {
                T::X => ("Text X", Color::rgb(0.85, 0.85, 0.65)),
                T::Y => ("Text Y", Color::rgb(0.85, 0.85, 0.65)),
                T::W => ("Text W", Color::rgb(0.80, 0.80, 0.60)),
                T::H => ("Text H", Color::rgb(0.80, 0.80, 0.60)),
                T::Opacity => ("Text Opacity", Color::rgb(0.92, 0.85, 0.60)),
                T::Rotation => ("Text Rotation", Color::rgb(0.65, 0.92, 0.92)),
                T::FontSize => ("Text Size", Color::rgb(0.88, 0.78, 0.55)),
                T::FillR => ("Text Fill R", Color::rgb(0.95, 0.55, 0.55)),
                T::FillG => ("Text Fill G", Color::rgb(0.55, 0.95, 0.55)),
                T::FillB => ("Text Fill B", Color::rgb(0.55, 0.55, 0.95)),
                T::FillA => ("Text Fill A", Color::rgb(0.85, 0.85, 0.85)),
                T::OutlineR => ("Text Out R", Color::rgb(0.85, 0.45, 0.45)),
                T::OutlineG => ("Text Out G", Color::rgb(0.45, 0.85, 0.45)),
                T::OutlineB => ("Text Out B", Color::rgb(0.45, 0.45, 0.85)),
                T::OutlineA => ("Text Out A", Color::rgb(0.75, 0.75, 0.75)),
                T::OutlineWidth => ("Text Out W", Color::rgb(0.78, 0.65, 0.55)),
                T::ShadowR => ("Text Sh R", Color::rgb(0.65, 0.40, 0.40)),
                T::ShadowG => ("Text Sh G", Color::rgb(0.40, 0.65, 0.40)),
                T::ShadowB => ("Text Sh B", Color::rgb(0.40, 0.40, 0.65)),
                T::ShadowA => ("Text Sh A", Color::rgb(0.55, 0.55, 0.55)),
                T::ShadowOffsetX => ("Text Sh X", Color::rgb(0.55, 0.45, 0.45)),
                T::ShadowOffsetY => ("Text Sh Y", Color::rgb(0.55, 0.45, 0.45)),
                T::ShadowBlur => ("Text Sh Blur", Color::rgb(0.60, 0.55, 0.50)),
            };
            LaneDisplay { label: intern_label(label), color }
        }
        AutomationTarget::GroupTransform(p) => {
            use common::model::GroupTransformParam as G;
            let (label, color): (&'static str, Color) = match p {
                G::X => ("Group X", Color::rgb(0.55, 0.85, 0.90)),
                G::Y => ("Group Y", Color::rgb(0.55, 0.85, 0.90)),
                G::Rotation => ("Group Rot", Color::rgb(0.50, 0.80, 0.95)),
                G::ScaleX => ("Group ScaleX", Color::rgb(0.45, 0.82, 0.82)),
                G::ScaleY => ("Group ScaleY", Color::rgb(0.45, 0.82, 0.82)),
                G::AnchorX => ("Group AnchorX", Color::rgb(0.60, 0.78, 0.88)),
                G::AnchorY => ("Group AnchorY", Color::rgb(0.60, 0.78, 0.88)),
                G::Opacity => ("Group Opacity", Color::rgb(0.70, 0.80, 0.92)),
            };
            LaneDisplay { label: intern_label(label), color }
        }
    }
}


