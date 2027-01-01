//! S4b Phase D: arrangement widget の heavy (cached + overlay) 描画パス。
//! `arrangement()` の `ui.heavy(...)` closure body と、 その手前の cache key 構築 /
//! per-frame capture 整備。
//!
//! 旧実装は 36 個の per-frame capture を明示引数で受けていた (37 引数)。 現在は
//! フレーム不変の地形を `&ArrangementFrame`、 overlay 群を `&Overlays`、 このフェーズ
//! だけが必要とする owned 値を `&HeavyInput` にまとめて **4 引数**。

use super::*;

/// heavy 描画フェーズ。 cache key の構築 → `HeavyInput` の組み立て → `ui.heavy` の dispatch。
///
/// **`ui.heavy` / `hctx.cached` のクロージャに `'static` 境界は無い**
/// (`ui/crates/ui/src/widgets/heavy.rs` の `heavy` / `cached` の署名)。 `&ArrangementFrame` は
/// `ui` から一切借りていないのでそのまま持ち込める。 旧実装が `Arc::from(visible_tracks.clone())`
/// の毎フレーム deep clone と prefix-sum の 3 重計算をしていたのは、 この境界を誤読していたため。
///
/// **outer `app` を必要とする唯一のフェーズ** (`wave_tempo` と `content_build` 系)。
///
/// `LiveSessions` は受け取らない。 このフェーズが session から必要とするものは
/// **すべて `Overlays` に入っている** (旧実装の heavy 引数も overlay 由来の 10 個だけで、
/// live session を直接読む箇所は 1 つも無かった)。 受け取っても使わない引数を置くと
/// 「ここから session を読んでよい」 という誤ったシグナルになる。
pub(super) fn dispatch(
    ui: &mut Ui<'_, AppData>,
    app: &AppData,
    f: &ArrangementFrame<'_>,
    overlays: &Overlays,
    response: &ArrangementResponse,
) {
    // §5.6: 別タブから運んできている payload (着地プレビューを描く)。
    let xfer_payload = ui.drag_payload::<crate::app_types::ProjectTransferPayload>(
        crate::app_types::PROJECT_XFER_DRAG_KIND,
    );
    // ---- 描画 (heavy + cached + 動的 overlay) ----
    // M10 Phase 50: pending_reorder_hash を viewport_key に入れて、release frame の optimistic
    // preview で cache miss を強制 (新順序での再描画を 1 frame 遅延なく行う)。
    // tuple Hash 実装は 12 要素まで → nested tuple で 13 要素分を表現。
    // M13 Phase 55: bpm / time_sig を 3 つ目の nested tuple で追加し v2 に bump。
    // M14 Phase 61b (#011): clip 個別の (id, start_beat, len_beats) 変化を widget 側で hash
    // して 4 つ目の outer 要素 internal_clip_hash として viewport_key に追加 + v3 に bump。
    // M14 Phase 63c (#016): selected_tracks を fold して selection 変化での cache miss を保証
    // (旧 `selected_track.unwrap_or(u32::MAX)` の単一 u32 に対し、 multi-select は集合 hash)。
    // 加えて parent_id / depth / collapsed の構成変化は data_generation で caller 責務 (group
    // 構成変化は track 構成変化と同義、 caller が data_generation を bump する前提)。
    // (review) fold は caller slice でなく **visible_tracks** (= collapsed subtree
    // 除外 + synthetic master prepend 済み) を対象にする。 旧実装は master row
    // (song_lanes) が hash 対象外で、 テンポ等の master automation 編集・折り畳み・
    // 高さ変更が cached 層で stale になっていた (cached は master 行も描く)。
    let internal_clip_hash = hash_inputs((fold_arrangement_clip_hash(&f.visible_tracks), group_bars::cache_key(f)));
    let selected_tracks_hash: u64 =
        f.selected_tracks.iter().fold(0xCBF2_9CE4_8422_2325_u64, |a, &x| {
            a.wrapping_mul(0x100_0000_01B3).wrapping_add(u64::from(x))
        });
    // ドラッグ中のクリップの線は cached の層が描かない (`lane_line` / `fade`)。変わるのはドラッグの始めと終わりだけ。
    let faded = overlays.fade.map(|d| [d.clip.track_id, d.clip.clip_id]);
    let edited_hash = overlays
        .edited_clips
        .iter()
        .flat_map(|e| [e.key.track, e.key.lane, e.key.clip])
        .chain(faded.into_iter().flatten())
        .fold(0xCBF2_9CE4_8422_2325_u64, |a, x| a.wrapping_mul(0x100_0000_01B3).wrapping_add(u64::from(x)));
    // 線の打ち方。 Adaptive snap は線 = 吸着単位 (`GridLines::Unit`: ズームインで拍より細かい線、
    // ズームアウトで小節線の間引き)。 固定 snap はアレンジでは 2 段のまま (#100: 3 段目は
    // ピアノロール限定)。 cached 層が描くので線の集合を決める key を viewport_key に入れる。
    let grid_lines = GridLines::from_snap(
        &f.view.snap,
        f.zoom_x_px_per_beat,
        None,
        f.style.sub_line,
        f.style.sub_line_width_px,
    );
    let viewport_key = (
        (
            b"arrangement_widget_v9" as &[u8],
            f.rect.w.to_bits(),
            f.rect.h.to_bits(),
            f.view.start_beat.to_bits(),
            f.view.len_beats.to_bits(),
            f.view.track_top.to_bits(),
            f.view.track_row_h.to_bits(),
            f.view.tracks_visible.to_bits(),
            f.view.header_w.to_bits(),
            f.view.ruler_h.to_bits(),
            f.view.data_generation,
            selected_tracks_hash,
        ),
        overlays.reorder_hash,
        (f.view.bpm.to_bits(), u32::from(f.view.time_sig.0), u32::from(f.view.time_sig.1)),
        internal_clip_hash,
        // (review) cached primitives は絶対座標で再生されるため、 widget の
        // 位置 (rect.x/y) と arranger lane 高さ (lanes.y のオフセット成分) も
        // key に含める — 「サイズ不変で位置 / lane 高さだけ変わる」 layout
        // 変化で旧座標に描かれるのを correct-by-construction で防ぐ。
        // r.md #157: コードトラックとカメラの帯も lanes.y を下げるので head の帯の高さの和を入れる。
        (f.rect.x.to_bits(), f.rect.y.to_bits(), (f.view.arranger_lane_h + f.chord_rect.h + f.camera_rect.h).to_bits()),
        edited_hash,
        grid_lines.cache_key(),
    );

    // M14 Phase 63n-3 (#028) / 63c (#016) / 63n-8 (#033): heavy 用 selection 集合。
    // 旧実装はこれを 4 本 + `selected_tracks_for_heavy` の計 5 本 clone していたが、
    // borrow で足りるもの (`selected_tracks`) は `f` から直接読む。
    let selected_clip_set: HashSet<ClipKey> = f.selected_clips.iter().copied().collect();
    let selected_automation_clip_set: HashSet<AutomationClipKey> =
        f.selected_automation_clips.iter().copied().collect();
    let selected_automation_point_set: HashSet<AutomationPointKey> =
        f.selected_automation_points.iter().copied().collect();

    // M13 Phase 55: ruler / lanes grid を library `time_ruler` / `bar_beat_grid` に統合。
    // beat 単位の view を sample 単位の `ViewportState1D` に変換 (sample_rate = 48k で
    // 比例定数は打ち消されるので BarBeat 表示には影響しない)。
    let mapping = TimeMapping {
        sample_rate: 48_000.0,
        tempo_bpm: f64::from(f.view.bpm.max(1.0)),
        time_sig: (f.view.time_sig.0.max(1), f.view.time_sig.1.max(1)),
        display: TimeDisplay::BarBeat,
    };
    let spb = mapping.samples_per_beat();
    let sample_viewport =
        ViewportState1D::new(f.view.start_beat * spb, f.view.len_beats.max(1e-6) * spb);
    // r.md #48: 汎用 widget の style はパレットから組む (`Default` は「いまどのテーマで
    // 描いているか」 を知れないので廃止された)。色は arrangement の style が SSoT なので
    // 上書きし、間引き閾値だけパレット既定を引き継ぐ。
    let palette = ui.palette();
    let grid_style = BarBeatGridStyle {
        bar_color: f.style.bar_line,
        beat_color: f.style.beat_line,
        bar_line_width: f.style.bar_line_width_px,
        beat_line_width: f.style.beat_line_width_px,
        // M14 Phase 63m (daw_01 #027): zoom 連動の beat 線間引き (default 4px)。
        ..BarBeatGridStyle::from_palette(palette)
    };
    let ruler_style = TimeRulerStyle {
        bg: f.style.ruler_bg,
        tick_color: f.style.bar_line,
        label_color: f.style.ruler_label_color,
        bar_tick_height: 12.0,
        beat_tick_height: 5.0,
        // M14 Phase 63m (daw_01 #027): zoom 連動の label / beat tick 間引き (default 60 / 4 px)。
        ..TimeRulerStyle::from_palette(palette)
    };

    // S4b Phase C / r.md #68: 波形 / MIDI プレビューの中身を model + audio cache から
    // 1 フレーム分だけ集める (`Arc<AudioSourceBuffer>` は refcount clone で安価)。
    // visible clip のみ。 座標は **content-local 拍** で、 画面 x への
    // 換算は widget 側の `content_map` (content 原点 + ビューのズーム) が 1 本で行う。
    // SongTempo automation を持つ曲だけ曲線評価になる (無ければ定数 = 従来と同コスト)。
    // base とゴーストで **同じ写像** を使う (engine と同じ `event_wave_spans` の入力)。
    let tempo_map = app.wave_tempo();
    let clip_content = content_build::build_clip_content(app, &tempo_map, &f.visible_tracks);
    // r.md #68: Shift + 端 drag (= time-stretch) のときだけ、 ゴーストの中身を
    // commit と同じ `ClipContent::apply_time_stretch` + `event_wave_spans` で組み直す (Slice 配置 /
    // Raw→Stretch 昇格まで含めてプレビュー = 確定結果)。 隠れた余韻を見せる右への伸ばしも同じ。 他のトリム / 移動では確定後の
    // 中身が base と同一なので空 = 描画側が `clip_content` をそのまま使う。
    let stretch_ghost_content = content_build::build_stretch_ghost_content(
        app,
        &tempo_map,
        &f.visible_tracks,
        overlays.clip.as_ref(),
        overlays.clip_min_len,
    );

    let heavy = HeavyInput {
        viewport_key_hash: hash_inputs(viewport_key),
        xfer: xfer_payload,
        // 旧 `id_for_inner`。 heavy closure が `'static` を要求すると誤読して id を hash 化
        // していた名残だが、 hash 値そのものは `bar_beat_grid` / `time_ruler` の widget id に
        // 使われているので値は 1 bit も変えない。
        id_hash: hash_inputs(f.id),
        // r.md #58: フェードの掴む正方形を出す clip。 `response.hovered_clip` は
        // `cursor::hover` で **このフレーム中に** 確定済みなので、 caller 側ミラー
        // (`app.cur.peph.arrangement_hover_clip`、 1 フレーム遅れ) ではなくこちらを使う。
        // **`viewport_key` にも `fold_arrangement_clip_hash` にも入れないこと。**
        hovered_clip: response.hovered_clip,
        // r.md #73: Alt hover 中の「曲げられる区間」。 `hovered_clip` と同じく
        // `cursor::hover` がこのフレーム中に確定させた値を heavy へ渡す
        // (`render_arrangement_heavy` は response を受け取らないので、
        // **response に足しただけでは強調が描けない**)。 cache キーには入れない。
        hovered_segment: response.hovered_automation_segment,
        clip_content,
        stretch_ghost_content,
        selected_clip_set,
        selected_automation_clip_set,
        selected_automation_point_set,
        mapping,
        sample_viewport,
        grid_style,
        grid_lines,
        ruler_style,
    };

    ui.heavy(("arrangement_inner", &f.id), |hctx| {
        render_arrangement_heavy(hctx, app, f, &heavy, overlays);
    });
}

/// heavy クロージャに渡す「このフレームだけの owned 値」。 `f` から借りられるもの
/// (`visible_tracks` / `tops` / `sections` / `selected_*` のスライス) は**入れない**。
pub(super) struct HeavyInput {
    pub viewport_key_hash: u64,
    /// `docs/plan_project_tabs.md` §5.6: 別タブから運んできている payload (着地プレビュー)。
    /// **`viewport_key_hash` の材料にしない** (毎フレーム動くので cache が無意味になる)。
    pub xfer: Option<std::sync::Arc<crate::app_types::ProjectTransferPayload>>,
    pub id_hash: u64,
    /// r.md #58: フェードの掴む正方形を出す clip。 `response.hovered_clip` の写し。
    /// **`viewport_key_hash` の材料にしてはいけない** (hover でアレンジ全体が再構築される)。
    pub hovered_clip: Option<ClipKey>,
    /// r.md #73: Alt hover 中に「曲げられる区間」があるならその入射側 point。
    /// Alt 強調 (overlay 層) を出す対象を決めるためだけに使う。
    /// **`viewport_key_hash` の材料にしてはいけない** (`hovered_clip` と同じ罠)。
    pub hovered_segment: Option<AutomationPointKey>,
    pub clip_content: HashMap<ClipKey, ClipContentDraw>,
    /// r.md #68: Shift + 端 drag のときだけ入る「伸縮済みの中身」。 空のときは
    /// ゴーストも `clip_content` をそのまま描く (トリム / 移動では確定後の中身が
    /// base と同一 = 中身は 1px も動かない)。
    pub stretch_ghost_content: HashMap<ClipKey, ClipContentDraw>,
    pub selected_clip_set: HashSet<ClipKey>,
    pub selected_automation_clip_set: HashSet<AutomationClipKey>,
    pub selected_automation_point_set: HashSet<AutomationPointKey>,
    pub mapping: TimeMapping,
    pub sample_viewport: ViewportState1D,
    pub grid_style: BarBeatGridStyle,
    /// 線の打ち方 (snap 設定から `GridLines::from_snap` で組んだもの)。 `viewport_key` の材料。
    pub grid_lines: GridLines,
    pub ruler_style: TimeRulerStyle,
}

fn render_arrangement_heavy(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    app: &AppData,
    f: &ArrangementFrame<'_>,
    heavy: &HeavyInput,
    overlays: &Overlays,
) {
    let lanes = f.lanes;
    let ruler = f.ruler;
    let header_pane = f.header_pane;
    // M14 Phase 77 (daw_01 #048): track_top に依存する draw を scope 単位で scissor。
    // `below_ruler` は ruler 下の領域 (= header_pane ∪ lanes)、 automation lane / reorder
    // overlay 等 header と lanes をまたぐ draw 用。 ruler / loop_band / playhead は
    // track_top に依存しない static draw なので scope 外に置いて既存挙動維持。
    // r.md #87: ランチャー帯が header と lanes の間に挟まるので、幅は `f` が持つ
    // 実測値を使う (`header_pane.w + lanes.w` で再導出すると帯のぶん右端が欠ける)。
    let below_ruler = f.content_below_ruler;
    // === cached: viewport_key 一致時 skip ===
    hctx.cached(heavy.viewport_key_hash, |hctx| {
        push_filled_rect(hctx, header_pane, f.style.header_bg);
        // M14 Phase 77 (daw_01 #048): lanes scope (track row 系の y 依存 draw)。
        hctx.with_clip_rect(lanes, |hctx| {
            draw_lanes_bg(
                hctx,
                lanes,
                &f.visible_tracks,
                &f.tops,
                f.view,
                f.selected_tracks,
                f.style,
            );
            // r.md #109: オートメーションレーンの背景もグリッドより下に敷く
            // (トラック行と同じ層)。中身は下の `draw_automation_lane` がグリッドの上に描く。
            draw_automation_lane_bodies_bg(hctx, f);
            hctx.ui_mut().bar_beat_grid(
                ("arr_grid", heavy.id_hash),
                lanes,
                heavy.mapping,
                heavy.sample_viewport,
                heavy.grid_style,
                heavy.grid_lines,
            );
            group_bars::draw(hctx, f);
            draw_clips(hctx, &f.visible_tracks, &f.tops, f.view, lanes, f.style);
        });
        // M14 Phase 77 (daw_01 #048): ruler scope (static、 track_top に依存しない static
        // primitive だが defensive で wrap)。
        if f.view.ruler_h > 0.0 {
            hctx.with_clip_rect(ruler, |hctx| {
                hctx.ui_mut().time_ruler(
                    ("arr_ruler", heavy.id_hash),
                    ruler,
                    heavy.mapping,
                    heavy.sample_viewport,
                    heavy.ruler_style,
                );
            });
        }

        // M14 Phase 63n-1 (#028): automation lane 行群の描画 (track 行の下、 expand されたもののみ)。
        // 各 visible track の `automation_lanes_collapsed = false` のとき、 visible lane を上から
        // 順に積む (header = lane 左端 / body = lane 右端 = clip 描画域と同 x)。 lane の y 範囲は
        // `tops[i] + track_row_h` から `tops[i+1]` (= 次 track 上端) の間。
        // 描画は cached 内: viewport_key に lane 関連 hash が入る前提 (fold_arrangement_clip_hash
        // を後ほど lane も含むように拡張する)。 現状は clip hash で大方の変化を検出可能。
        //
        // M14 Phase 77 (daw_01 #048): below_ruler scope (header_pane + lanes を跨ぐ draw 用)。
        // automation lane の背景 fill は header_rect.x から body_rect 終端まで
        // span するので、 単独 lanes / header_pane scope では片側が切られる。
        hctx.with_clip_rect(below_ruler, |hctx| {
            for body in LaneLayout::of(f).on_screen() {
                draw_automation_lane(hctx, body, &overlays.edited_clips);
            }
        });
    });

    // === cached 外: clip content (波形 / MIDI) → selection / drag preview / playhead / loop band ===
    // S4b Phase C: clip の中身 (audio 波形 / MIDI ノート) を clip クロームの直上・selection
    // overlay の直下に、 name 帯と共有する `clip_content_inset_top` で描く (旧 app 側 rect +
    // hardcode inset 重ね描きを撤去、 inset SSoT 化)。 decode 完了で毎フレーム反映されるよう
    // cached の外で描く。
    hctx.with_clip_rect(lanes, |hctx| {
        let inset = clip_content_inset_top(f.style);
        let view_end = f.view.start_beat + f.view.len_beats;
        for (i, t) in f.visible_tracks.iter().enumerate() {
            let row_top = f.tops[i];
            let row_h = effective_track_row_h(t, f.view.track_row_h);
            if row_top + row_h < lanes.y || row_top > lanes.y + lanes.h {
                continue;
            }
            for c in &t.clips {
                let key = ClipKey { track_id: t.id, clip_id: c.id };
                let Some(content) = heavy.clip_content.get(&key) else {
                    continue;
                };
                let end = c.start_beat + c.len_beats;
                if end < f.view.start_beat || c.start_beat > view_end {
                    continue;
                }
                let r = clip_to_rect(row_top, row_h, c, f.view, lanes);
                if r.x + r.w < lanes.x || r.x > lanes.x + lanes.w {
                    continue;
                }
                let is_selected = heavy.selected_clip_set.contains(&key);
                // r.md #68: 中身の x 写像は content 原点 + ビューのズームだけ
                // (clip の表示幅は分母に入らない = 端 drag しても中身は動かない)。
                let map = content_map(c, f.view, lanes);
                match content {
                    ClipContentDraw::Audio { events } => {
                        draw_clip_waveform_inner(
                            hctx,
                            key,
                            r,
                            map,
                            events,
                            is_selected,
                            lanes,
                            inset,
                            // r.md #45: 波形色は実塗り色から auto-contrast。
                            clip_effective_fill(c, t.kind, f.style),
                            f.style,
                            "audio_clip_wf",
                        );
                    }
                    ClipContentDraw::Midi { notes } => {
                        // r.md #20: ノート色のコントラストは **実際に塗られる背景色** (ミュートなら薄めた色) で計算する。
                        // 選択でも fill は clip 本来の色のまま (draw_selection_overlay はリングのみ)
                        // なので、 旧来の is_selected → clip_selected_fill(黄) 前提は誤り
                        // (既定色=暗青 clip を選択するとノートが暗背景に暗色で描かれ消えていた)。
                        let clip_bg = clip_effective_fill(c, t.kind, f.style);
                        draw_clip_midi_inner(hctx, r, notes, map, clip_bg, f.style, lanes.x, inset);
                    }
                }
            }
        }
        // 波形の上、選択の表示より下 (選んでいても見える)。線を決めるものは上の cached の層と同じなので、鍵も同じ。
        hctx.ui_mut().heavy(("arr_fades", heavy.id_hash), |hctx| {
            hctx.cached(heavy.viewport_key_hash, |hctx| fade::draw_lines(hctx, f, overlays.fade.map(|d| d.clip)));
        });
    });

    // M14 Phase 77 (daw_01 #048): track_top に依存する overlay 群を below_ruler scope で
    // wrap。 loop_band / playhead は static (ruler / spans ruler+lanes) なので scope 外。
    hctx.with_clip_rect(below_ruler, |hctx| {
        // M14 Phase 96 (daw_01 #068): 連動ハイライトは selection overlay の **前** に描画
        // (選択中 member は黄塗りが上書き優先、 非選択の同グループ member が hue 強調の主役)。
        draw_active_group_overlay(hctx, f);
        draw_selection_overlay(
            hctx,
            &f.visible_tracks,
            &f.tops,
            &heavy.selected_clip_set,
            f.view,
            lanes,
            f.style,
        );
        // automation clip の選択も通常 clip と同じくリングのみ (fill は cached 側が clip 色で塗る)。
        // 選択変化で heavy cache は無効化しない (通常 clip と同 idiom)。
        draw_automation_selection_overlay(hctx, f, &heavy.selected_automation_clip_set);
        // 時間範囲の帯は**選択リングより後 = 手前**に描く (クリップを部分的に
        // 覆っているときに境目が見える、`docs/plan_range_selection.md` §5)。
        // ドラッグ中はプレビュー (release commit と同じ値) を、それ以外は確定した範囲を出す。
        if let Some(sel) = overlays.range_preview.as_ref().or(f.time_selection) {
            draw_time_range_overlay(hctx, &f.rows, sel, f.view, lanes, f.style);
        }
        // 選択の表示より手前、ドラッグの途中経過より奥。
        fade::draw_overlay(hctx, f, heavy.hovered_clip, overlays.fade.as_ref());
        // r.md #70: **静的 overlay 群 → 全ドラッグ ghost** の順に揃える。
        // レンダラは call order = z-order なので、 automation 面の静的 overlay (選択済 point /
        // curve handle) を ghost より後に描いていると、 掴んでいる point が静止した dot / handle に
        // 隠れる。 clip / track 並べ替え / fade と同じ「base を全部描いてから ghost」 規律へ。
        //
        lane_line::draw_overlays(
            hctx,
            f,
            &overlays.edited_clips,
            heavy.hovered_segment,
            &heavy.selected_automation_point_set,
        );
        if let Some((nd, bd, td)) = overlays.clip.as_ref() {
            draw_drag_preview(
                hctx,
                nd,
                &f.visible_tracks,
                &f.tops,
                f.view,
                lanes,
                f.style,
                *bd,
                *td,
                overlays.clip_min_len,
                &heavy.clip_content,
                &heavy.stretch_ghost_content,
            );
            group_bars::draw_ghosts(hctx, f, nd, (*bd, *td), overlays.clip_min_len);
            // 範囲と一緒に動く automation クリップの断片 (Move のみ、関数内で判定)。
            lane_clip_drag::draw_range_ghosts(hctx, f, nd, *bd, *td);
        }
        // §5.6: 別タブから運んできているクリップ / セル / トラックの着地プレビュー。
        if let Some(p) = heavy.xfer.as_ref() {
            xfer_ghost::draw(hctx, app, f, p);
        }
        if let Some(acd) = overlays.automation_clip.as_ref() {
            acd.draw_ghosts(hctx, f);
        }
    }); // end with_clip_rect(below_ruler)  for selection / drag overlays
    // loop band: drag preview がある場合は preview を描く、無ければ view.loop_range
    // M14 Phase 77: loop_band は ruler 領域、 track_top 不変なので scope 外で defensive wrap。
    if let Some(range) = overlays.loop_preview.or(f.view.loop_range) {
        draw_loop_band(
            hctx,
            range,
            f.view.start_beat,
            f.view.len_beats,
            ruler,
            f.style.loop_band,
            f.style.loop_handle,
            f.style.loop_handle_w,
        );
    }
    // M14 Phase 127 (daw_01 #105): Arranger レーン (背景 + section 帯 + drag preview)。 loop band と
    // 同じく cached 外・track scroll 非依存なので below_ruler scope の外で描画 (ruler と lanes の間)。
    if f.arranger_lane_h > 0.0 {
        draw_sections_lane(
            hctx,
            f.sections,
            overlays.section,
            f.view,
            f.arranger_rect,
            f.arranger_header_rect,
            &f.view.snap,
            f.zoom_x_px_per_beat,
            f.style,
        );
    }
    draw_transport_marks(hctx, f);

    // === M10 Phase 46 → 101 (daw_01 #072): track reorder drop indicator + preview ===
    // M14 Phase 77 (daw_01 #048): reorder overlay は header_pane + lanes を跨ぐ (横 1 行帯)
    // ので below_ruler scope で wrap (= ruler / toolbar への leak 防止)。
    //
    // M14 Phase 101 (daw_01 #072): 深さを可視化する。 (1) 着地先 group があれば header 行を
    // hilight (Cubase の緑矢印に相当)、 (2) indicator 横線の **左端を解決済み深さの indent 列に
    // 合わせる** (flush-left = top-level / 1 段右 = group の子)。 これらは `resolve_track_drop` の
    // 結果から事前計算済 (= commit と同じ着地位置を描く)。
    if let Some(ov) = overlays.reorder.as_ref() {
        hctx.with_clip_rect(below_ruler, |hctx| {
            // (1) group-header hilight (nest 先の肯定フィードバック)。
            if let Some(hl) = ov.highlight_row {
                push_filled_rect(hctx, hl, f.style.reorder_group_highlight);
            }
            // (2) 深さ連動 drop indicator 横線。 左端 = indent 列、 右端 = header + lanes。 落とせる深さが無い
            // gap (依存が循環する) では出さない。
            if let Some(drop) = ov.drop {
                let line_right = f.content_below_ruler.x + f.content_below_ruler.w;
                let line_x = drop.indent_x.min(line_right - 1.0);
                push_filled_rect(
                    hctx,
                    Rect {
                        x: line_x,
                        y: drop.y - f.style.reorder_drop_indicator_h * 0.5,
                        w: (line_right - line_x).max(1.0),
                        h: f.style.reorder_drop_indicator_h,
                    },
                    f.style.reorder_drop_indicator,
                );
            }
            // (3) dragging row 半透明複製 (header_pane 領域、last_mouse_y 中心)。
            let row_h = f.view.track_row_h;
            let drag_y = (ov.drag_center_y - row_h * 0.5)
                .clamp(header_pane.y, header_pane.y + header_pane.h - row_h);
            let alpha = f.style.reorder_drag_alpha.clamp(0.0, 1.0);
            let base_rgb = f.style.track_selected_bg;
            push_filled_rect(
                hctx,
                Rect { x: header_pane.x, y: drag_y, w: header_pane.w, h: row_h },
                Color::rgba(base_rgb.r, base_rgb.g, base_rgb.b, alpha),
            );
        });
    }
}

/// ホーム印と再生位置の線。
fn draw_transport_marks(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>) {
    let (lanes, ruler) = (f.lanes, f.ruler);
    // r.md #121: ホーム印は playhead 線より奥 (同じ位置なら線が上に乗る)。
    if let Some(home) = f.view.home_beat {
        crate::widgets::ruler_ops::draw_home_marker(
            hctx,
            home,
            f.view.start_beat,
            f.view.len_beats,
            ruler,
            f.style.playhead_color,
        );
    }
    if let Some(b) = f.view.playhead_beat
        && b >= f.view.start_beat
        && b <= f.view.start_beat + f.view.len_beats
    {
        let beat_to_px = f64::from(lanes.w) / f.view.len_beats.max(1e-6);
        #[allow(clippy::cast_possible_truncation)]
        let x = lanes.x + ((b - f.view.start_beat) * beat_to_px) as f32;
        draw_playhead_line(
            hctx,
            x,
            ruler.y,
            lanes.y + lanes.h,
            f.style.playhead_color,
            f.style.playhead_width_px,
        );
    }
}

/// 曲の頭の [`draw_transport_marks`] が左へはみ出した分。左隣の帯が塗った後に呼ぶ。
pub(super) fn draw_start_marks(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let w = crate::widgets::ruler_ops::HOME_MARKER_W * 0.5;
    let strip = Rect { x: f.lanes.x - w, w, y: f.ruler.y, h: f.lanes.y + f.lanes.h - f.ruler.y };
    ui.heavy(("arrangement_start_marks", &f.id), |hctx| {
        hctx.with_clip_rect(strip, |hctx| draw_transport_marks(hctx, f));
    });
}
