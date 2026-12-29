//! ランチャー帯の描画と、caller 向け rect の収集。
//!
//! **cached を張らない。** 帯に出るセルは「見えている行 × 見えている列」だけで数十個、
//! しかも走行状態 (どのセルを握っているか / 進捗) が毎フレーム変わりうるので、
//! cache key を作るコストのほうが大きい (アレンジ本体は数千クリップなので事情が逆)。
//!
//! 標識 (▶ / 停止 / 録音 / 進捗) のインクは **必ず実効背景から導く**。
//! セルの塗りはユーザー着色の可変背景なので、固定トークンを置くと必ずどちらかの
//! 極性で沈む (memory `feedback_ui_indicator_contrast_on_variable_bg`)。
//! 進捗 / 数字はチップを 1 枚敷いてから ([`indicator_on`])、セルのボタン (▶ / ■ / ●) は
//! **平常時はチップ無しで塗りの上に直接** ([`bare_indicator`] — Bitwig と同じく枠を
//! 出さず、中身のノート / 波形をセル全幅に描く)、hover / 押下 / 点滅のときだけ
//! チップを敷いて沈める。どちらもインクは合成後の背景から選ぶので沈まない。

use super::*;

use super::cell_face::{CellBody, CellDraw, CellFace, draw_filled_cell, queued_for_cell};
use super::parts::*;

/// このフレームのポインタ状態 (どこに乗っているか / 何を押しているか)。
///
/// hover は **押せる場所の判定 ([`press::zone_at`]) をそのまま通す**ので、光る場所と
/// 効く場所が構造的に一致する (「光ったのに効かない」/「効くのに光らない」が
/// 起きない)。
#[derive(Clone, Copy, Default)]
pub(super) struct LauncherFeedback {
    pub hover: Option<press::Zone>,
    /// 押されたままのボタン (離すまで出しっぱなし)。
    pub held: Option<LauncherButton>,
    /// 予約中の標識を光らせるフレームか。
    ///
    /// **位相は壁時計ではなく拍から取る** (`dispatch`)。量子化の待ちは音楽的な
    /// 長さなので、点滅もテンポに乗っているほうが「あと何拍か」が体で分かる。
    /// 壁時計だとテンポと無関係に瞬いて、カウントダウンの数字と噛み合わない。
    pub blink: bool,
}

impl LauncherFeedback {
    /// `btn` に対応する押下中フラグ。
    #[must_use]
    fn is_held(self, btn: LauncherButton) -> bool {
        self.held == Some(btn)
    }

    /// セル `key` の上のポインタの状態。
    #[must_use]
    fn touch(self, key: LauncherCellKey) -> CellTouch {
        CellTouch {
            launch_hover: self.hover == Some(press::Zone::CellLaunch(key)),
            body_hover: self.hover == Some(press::Zone::CellBody(key)),
            held: self.is_held(LauncherButton::Cell(key)),
        }
    }
}

/// ランチャー帯を描き、`response.launcher` の rect 群を埋める。
///
/// `run.rs` では `header::draw_rows` の **後**に呼ぶ (帯はヘッダ / レーンと x が
/// 排他なので z の競合は無いが、行の減光だけはアレンジのクリップの上に乗る)。
pub(crate) fn dispatch(
    ui: &mut Ui<'_, AppData>,
    app: &AppData,
    f: &ArrangementFrame<'_>,
    sessions: &LauncherSessions,
    // アレンジのクリップドラッグ。帯の上へ持ってきたときの着地プレビューに要る
    // (帯とレーンは別 session なので、帯側は自分の session だけでは何も知れない)。
    clip_drag: Option<&ClipDragSession>,
    // オートメーションクリップのドラッグ (レーン行のセルへの着地プレビュー)。
    automation_clip_drag: Option<&AutomationClipDragSession>,
    response: &mut ArrangementResponse,
) {
    // `docs/plan_project_tabs.md` §5.6: **別のタブから** 運んできている payload。
    // アレンジ側 (`xfer_ghost`) は帯に描けない (帯はこの後に描かれて上書きする) ので、
    // 帯の着地プレビューは帯自身の描画パス = ここで出す。
    let xfer = ui.drag_payload::<crate::app_types::ProjectTransferPayload>(
        crate::app_types::PROJECT_XFER_DRAG_KIND,
    );
    response.launcher.pane_rect = f.launcher.pane;
    response.launcher.grid_rect = f.launcher.grid;
    response.launcher.col_w = f.launcher.col_w;
    response.launcher.scroll_scene = f.launcher.scroll_scene;
    if f.launcher.pane.w <= 0.0 {
        return;
    }
    // 押下 / hover / 点滅位相は 1 度だけ解いて、全部の描画関数へ同じ値を配る。
    // hover の判定は press と **同じ `zone_at`** を通す (光る場所 = 効く場所)。
    let fb = LauncherFeedback {
        hover: f.hover_pos.and_then(|(x, y)| press::zone_at(f, x, y)),
        held: sessions.live_held_button,
        blink: app
            .cur.transport
            .playhead_beat
            .is_none_or(|b| b.rem_euclid(1.0) < 0.5),
    };
    let song = app.cur.song_doc.song();
    if f.launcher.collapsed {
        // つかみ代だけまで畳んだ状態。格子は描かないが、**ランチャー主導の行の減光は
        // 出す** — 帯を隠していても「この行はアレンジを鳴らしていない」は要る情報。
        // 同じ理由で、ランチャー主導の行があるあいだは **「アレンジへ返す」列だけ残す**
        // (`resolve_pane_w_raw` がそのぶん帯を広げる)。減光された行を見て「なぜ鳴らない」
        // と思ったとき、戻す手段が同じ場所に無いと帯を開くしかない。
        ui.heavy(("arrangement_launcher", &f.id), |hctx| {
            chrome(hctx, f);
            dim_launcher_rows(hctx, f);
            if f.launcher.return_col.w > 0.0 {
                return_col_only(hctx, f, fb);
            }
            // 運んでいる途中で `Tab` を押して帯を畳んでも、アレンジへは落とせる。
            drag_overlays(hctx, f, song, sessions, clip_drag, automation_clip_drag);
        });
        return;
    }
    let tempo_map = common::audio_render::TempoMap::from_song(song);
    let out = &mut response.launcher;
    ui.heavy(("arrangement_launcher", &f.id), |hctx| {
        chrome(hctx, f);
        dim_launcher_rows(hctx, f);
        head_row(hctx, f, fb, out);
        grid_rows(hctx, app, &tempo_map, f, fb, out);
        drag_overlays(hctx, f, song, sessions, clip_drag, automation_clip_drag);
        if let Some(p) = xfer.as_ref() {
            super::xfer::overlays(hctx, f, p);
        }
    });
}

// ============================================================
// 背景
// ============================================================

/// 帯の下地 (見出し行 = クローム面 / 格子 = レーン面 / 停止列・返す列 = クローム面)。
fn chrome(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>) {
    let l = &f.launcher;
    let style = f.style;
    push_filled_rect(hctx, Rect { x: l.pane.x, y: l.pane.y, w: l.pane.w, h: l.head.h }, style.header_bg);
    push_filled_rect(
        hctx,
        Rect { x: l.pane.x, y: l.grid.y, w: l.pane.w, h: l.grid.h },
        style.bg,
    );
    push_filled_rect(hctx, l.stop_col, style.header_bg);
    push_filled_rect(hctx, l.return_col, style.header_bg);
    // 帯の右端 (= 幅を変えるつかみ代) を 1px の縦線で示す。
    push_filled_rect(
        hctx,
        Rect { x: l.pane.x + l.pane.w - 1.0, y: l.pane.y, w: 1.0, h: l.pane.h },
        style.lane_line,
    );
}

/// 計画書 Q6: **ランチャーが主導権を持つ行は、アレンジ側のクリップを減光する。**
///
/// クリップ 1 つずつではなく **行の帯**をまとめて沈める (`Palette::row_dim_ink` は
/// 「行を沈める overlay」そのもののトークン)。主導権がランチャーにある行では
/// アレンジのタイムラインが鳴っていないので、その行のクリップもグリッドも
/// 再生ヘッドも等しく「いま鳴っていないもの」で、区別して残す理由が無い。
fn dim_launcher_rows(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>) {
    if f.lanes.w <= 0.0 {
        return;
    }
    let ink = hctx.palette().row_dim_ink;
    let lanes = f.lanes;
    hctx.with_clip_rect(lanes, |hctx| {
        for row in &f.rows {
            if !f.launcher_view.rows.get(&row.key).is_some_and(LauncherRowView::launcher_owns) {
                continue;
            }
            let top = layout::row_screen_top(f, row);
            if top + row.height < lanes.y || top > lanes.y + lanes.h {
                continue;
            }
            push_filled_rect(
                hctx,
                Rect { x: lanes.x, y: top, w: lanes.w, h: row.height },
                ink,
            );
        }
    });
}

// ============================================================
// 見出し行 (シーン + グローバルボタン)
// ============================================================

fn head_row(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    fb: LauncherFeedback,
    out: &mut LauncherResponse,
) {
    let l = &f.launcher;
    let p = hctx.palette();
    // グローバル停止 / グローバル「アレンジへ返す」。停止列 / 返す列の上端に置く
    // (各行のボタンの真上 = 「この列を全部」という読み方が視線どおり)。
    let bg = f.style.header_bg;
    let stop_hit = Rect { x: l.stop_col.x, y: l.head.y, w: l.stop_col.w, h: l.head.h };
    let stop_ind =
        interactive_indicator(p, bg, fb.hover == Some(press::Zone::GlobalStop), false).on_chrome(p);
    push_stop_glyph(hctx, square_in(stop_hit, 10.0), stop_ind);
    global_return_button(hctx, f, fb);

    if l.scene_head.w <= 0.0 {
        return;
    }
    let scene_head = l.scene_head;
    let (first, last) = l.visible_cols();
    hctx.with_clip_rect(scene_head, |hctx| {
        for i in first..last {
            // 実体のある列はそのまま、無い列は placeholder を組んで **必ず描く**。
            // 描かないと、シーンが 0 個のプロジェクトで見出し行が丸ごと空になり
            // 「名前も ▶ も無い」ように見える。
            let placeholder;
            let scene = match f.launcher_view.scenes.get(i) {
                Some(s) => s,
                None => {
                    // 色は付けない (= 見出しのクローム面と同色にして
                    // 「まだ実体が無い列」を色ストライプの不在で示す)。
                    placeholder = LauncherSceneView::placeholder(i, f.style.header_bg);
                    &placeholder
                }
            };
            let r = Rect {
                x: l.col_x(i) + 1.0,
                y: scene_head.y + 1.0,
                w: (l.col_w - 2.0).max(2.0),
                h: (scene_head.h - 2.0).max(2.0),
            };
            if r.x + r.w < scene_head.x || r.x > scene_head.x + scene_head.w {
                continue;
            }
            // **返す rect は見出し帯でクリップする。** 未クリップのまま返すと、
            // 右端の部分表示列の rect がグローバル「アレンジへ返す」ボタンや
            // つかみ代の上まで伸び、そこを右クリックするとシーンのメニューが出る
            // (描画は clip されているので見た目と食い違う)。
            let hit = r.intersect(scene_head);
            if hit.w <= 1.0 {
                continue;
            }
            #[allow(clippy::cast_possible_truncation)]
            out.scene_rects.push((scene.id, i as u32, hit));
            draw_scene_head(hctx, r, scene, f.style, fb);
        }
    });
}

fn draw_scene_head(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    r: Rect,
    scene: &LauncherSceneView,
    style: &ArrangementStyle,
    fb: LauncherFeedback,
) {
    let p = hctx.palette();
    // 色ストライプ (左端 3px) — 列の identity。塗り全面ではなく帯にするのは、
    // 見出しの文字がクローム面の上に乗ったままになるようにするため。
    push_filled_rect(hctx, Rect { w: 3.0, ..r }, p.adapt_on(style.header_bg, scene.color));
    let btn = layout::head_launch_button_rect(Rect { x: r.x + 3.0, w: (r.w - 3.0).max(2.0), ..r });
    let ind = interactive_indicator(
        p,
        style.header_bg,
        fb.hover == Some(press::Zone::SceneLaunch(scene.id)),
        fb.is_held(LauncherButton::Scene(scene.id)),
    )
    .on_chrome(p);
    push_launch_glyph(hctx, btn, ind, scene.follow);
    let label = Rect {
        x: btn.x + btn.w + 2.0,
        y: r.y,
        w: (r.w - (btn.x + btn.w + 2.0 - r.x)).max(0.0),
        h: r.h,
    };
    if label.w > 8.0 {
        hctx.push_text(GlyphArea {
            text: scene.name.clone(),
            left: label.x,
            top: label.y + (label.h - style.track_text_size * 1.2) * 0.5,
            font_size: style.track_text_size,
            line_height: style.track_text_size * 1.2,
            color: style.track_text_color,
            clip_rect: Some(label),
            ..GlyphArea::default()
        });
    }
    // 選択中の列は枠で示す。**セルの選択枠と同じ語彙**にするので、
    // 「いまインスペクタが何を出しているか」が帯の上だけで読める。
    if scene.selected {
        push_selection_ring(hctx, r, style, CELL_RADIUS, None);
    }
}

// ============================================================
// 格子 (行 × 列)
// ============================================================

fn grid_rows(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    app: &AppData,
    tempo_map: &common::audio_render::TempoMap,
    f: &ArrangementFrame<'_>,
    fb: LauncherFeedback,
    out: &mut LauncherResponse,
) {
    let l = &f.launcher;
    let band = Rect { x: l.pane.x, y: l.grid.y, w: l.pane.w, h: l.grid.h };
    hctx.with_clip_rect(band, |hctx| {
        for row in &f.rows {
            if !layout::row_visible(f, row) {
                continue;
            }
            let top = layout::row_screen_top(f, row);
            let Some(view) = f.launcher_view.rows.get(&row.key) else {
                continue;
            };
            // 行の y 帯は **セルを置けない行も含めて**返す (`LauncherResponse::row_bands`
            // の doc)。格子で上下をクリップするので、シーン見出しやアレンジ側へは
            // はみ出さない。
            let y0 = top.max(l.grid.y);
            let y1 = (top + row.height).min(l.grid.y + l.grid.h);
            if y1 > y0 {
                out.row_bands.push((
                    row.key,
                    Rect { x: l.grid.x, y: y0, w: l.grid.w, h: y1 - y0 },
                ));
            }
            // 行下端の区切り (アレンジのレーンと同じ語彙)。
            push_filled_rect(
                hctx,
                Rect {
                    x: l.pane.x,
                    y: top + row.height - f.style.lane_line_width_px,
                    w: l.pane.w,
                    h: f.style.lane_line_width_px,
                },
                f.style.lane_line,
            );
            // マスター行はクリップを持たない (`song_lanes` = オートメーションのみ) ので、
            // セルも停止 / 返すボタンも出さない。行としては並ぶ (縦位置を欠かさない)。
            // テンポ / 拍子レーン行 (`launchable == false`) も同じ — engine が行として
            // 登録しないので、押せるものを出すと「押しても何も起きない」だけになる
            // (`AutomationTarget::accepts_launcher_cells` の doc: GUI は描かない /
            // 落とせない / 作れない)。
            if row.key == ArrangementRowKey::Track(MASTER_TRACK_ID) || !view.launchable {
                continue;
            }
            row_buttons(hctx, f, fb, row.key, top, row.height, view);
            // **セルは格子の中だけに描く。** 帯全体でクリップすると、右端の
            // 部分表示列が「アレンジへ返す」ボタンと幅ドラッグのつかみ代を
            // 塗りつぶし、見えている場所 (セル) と押せる場所 (返す列 /
            // スプリッタ) が最大 28px ズレる。
            let grid_band = Rect { x: l.grid.x, y: l.grid.y, w: l.grid.w, h: l.grid.h };
            hctx.with_clip_rect(grid_band, |hctx| {
                row_cells(hctx, app, tempo_map, f, fb, row, top, view, out);
            });
        }
    });
}

/// 停止列 / 返す列の 1 行ぶんのボタン。
#[allow(clippy::too_many_arguments)]
fn row_buttons(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    fb: LauncherFeedback,
    row_key: ArrangementRowKey,
    top: f32,
    height: f32,
    view: &LauncherRowView,
) {
    let l = &f.launcher;
    // この行に「止める」/「アレンジへ返す」の予約が入っているか。予約中は点滅させる
    // — 量子化が 1 小節なら押してから最大 1 小節ぶん何も起きないので、押せたことが
    // その場で見えないと「効いていない」としか読めない。
    let queued = f.launcher_view.queued.get(&row_key).copied();
    let stop_queued = queued.is_some_and(QueuedView::is_stop);
    let stop_rect = Rect { x: l.stop_col.x, y: top, w: l.stop_col.w, h: height };
    let over = fb.hover == Some(press::Zone::RowStop(row_key));
    push_stop_button(hctx, stop_rect, f.style.header_bg, over, stop_queued && fb.blink);
    row_return_button(hctx, f, fb, row_key, top, height, view);
    // **残り拍の数字はここに出さない。** 停止列 / 返す列は 16px しか無く、
    // `2.3` (9px フォントで約 17px) が必ず切れる。数字は `row_cells` が
    // 「これから止まる当のセル」 の上に出す — 変わる対象の上に出るほうが、
    // 列の記号の下に潰れた数字を置くより読み違えが少ない。
}

/// 見出し行のグローバル「アレンジへ返す」ボタン (返す列の上端)。
fn global_return_button(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>, fb: LauncherFeedback) {
    let l = &f.launcher;
    let p = hctx.palette();
    let ret_hit = Rect { x: l.return_col.x, y: l.head.y, w: l.return_col.w, h: l.head.h };
    let ret_ind = interactive_indicator(
        p,
        f.style.header_bg,
        fb.hover == Some(press::Zone::GlobalReturn),
        false,
    )
    .on_chrome(p);
    push_return_glyph(hctx, square_in(ret_hit, 12.0), ret_ind, false, f.style);
}

/// 1 行ぶんの「アレンジへ返す」ボタン。主導権がランチャーにある行だけ点灯する
/// (Bitwig と同じ = 押して意味がある行が一目で分かる)。返す予約中は点滅。
fn row_return_button(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    fb: LauncherFeedback,
    row_key: ArrangementRowKey,
    top: f32,
    height: f32,
    view: &LauncherRowView,
) {
    let ret_queued =
        f.launcher_view.queued.get(&row_key).copied().is_some_and(QueuedView::is_arranger);
    let ret_rect = Rect { x: f.launcher.return_col.x, y: top, w: f.launcher.return_col.w, h: height };
    let over = fb.hover == Some(press::Zone::RowReturn(row_key));
    push_return_button(hctx, f.style, ret_rect, f.style.header_bg, over, view.launcher_owns(), ret_queued && fb.blink);
}

/// 畳んだ帯に残す「アレンジへ返す」列 (グローバル + 各行)。格子は無いので行の下端線と
/// セルは描かず、押せる行 (`grid_rows` と同じ除外: マスター / 握れない行) だけ出す。
fn return_col_only(hctx: &mut HeavyCtx<'_, '_, AppData>, f: &ArrangementFrame<'_>, fb: LauncherFeedback) {
    global_return_button(hctx, f, fb);
    let l = &f.launcher;
    let band = Rect { x: l.return_col.x, y: l.grid.y, w: l.return_col.w, h: l.grid.h };
    hctx.with_clip_rect(band, |hctx| {
        for row in &f.rows {
            if !layout::row_visible(f, row) {
                continue;
            }
            let Some(view) = f.launcher_view.rows.get(&row.key) else {
                continue;
            };
            if row.key == ArrangementRowKey::Track(MASTER_TRACK_ID) || !view.launchable {
                continue;
            }
            let top = layout::row_screen_top(f, row);
            row_return_button(hctx, f, fb, row.key, top, row.height, view);
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn row_cells(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    app: &AppData,
    tempo_map: &common::audio_render::TempoMap,
    f: &ArrangementFrame<'_>,
    fb: LauncherFeedback,
    row: &ArrangementRow,
    top: f32,
    view: &LauncherRowView,
    out: &mut LauncherResponse,
) {
    let l = &f.launcher;
    let (first, last) = l.visible_cols();
    let playing = view.playing_clip_id();
    let progress = f.launcher_view.progress.get(&row.key).copied();
    // 「このセルが予約されている」は行に高々 1 件 (engine の予約は行ごとに 1 つ)。
    let queued = f.launcher_view.queued.get(&row.key).copied();
    // caller へ rect を返してよい行か。**押下側と同じ 1 本** (`row_takes_cells`) を通す
    // — グループ行の rect を返すと、`cell_overlays` の右クリックメニューと
    // `cell_drop_target` のファイル drop だけが `drop_cell_at` / `zone_at` の除外を
    // 素通りし、見えず撃てず鳴らないセルを作れてしまう。
    let takes_cells = layout::row_takes_cells(f, row.key);
    for i in first..last {
        let r = layout::cell_rect(l, top, row.height, i);
        if r.x + r.w < l.grid.x || r.x > l.grid.x + l.grid.w {
            continue;
        }
        let key = layout::cell_key(f.launcher_view, row.key, i);
        // **返す rect は格子でクリップする。** 描画は `grid_band` で切られるので
        // 見た目は正しいが、未クリップの rect は右端の部分表示列で「アレンジへ返す」
        // ボタン / つかみ代 / アレンジのレーンの上まで、縦スクロール中はシーン見出し
        // 行まで伸びる。そこを右クリックするとセルのメニューが出る
        // (`head_row` の `scene_rects` が同じ理由で既にクリップ済)。
        let hit = r.intersect(l.grid);
        if takes_cells && hit.w > 1.0 && hit.h > 1.0 {
            out.cell_rects.push((key, hit));
        }
        let cell = (view.group.is_none() && key.scene_id != 0).then(|| view.cells.get(&key.scene_id)).flatten();
        if let Some(cell) = cell {
            let is_playing = playing == Some(cell.clip_id);
            let d = CellDraw {
                rect: r,
                clip: key.clip_key(),
                touch: fb.touch(key),
                playing: is_playing,
                progress: if is_playing { progress } else { None },
                queued: queued_for_cell(queued, cell.clip_id, is_playing),
                selected: is_cell_selected(f, key),
            };
            let face = CellFace {
                app,
                tempo_map,
                style: f.style,
                grid: l.grid,
                ground: f.style.bg,
                blink: fb.blink,
                body: CellBody::BelowName,
            };
            draw_filled_cell(hctx, &face, d, cell);
            continue;
        }
        if let Some(group) = &view.group {
            draw_group_cell(hctx, f, fb.touch(key), r, group.get(&key.scene_id), i);
        } else {
            push_empty_cell(hctx, f.style, r, f.style.bg, view.armed, fb.touch(key));
        }
        // キーボードの焦点は選択と同じ枠 (焦点と選択は 1 つ)。クリップのあるセルは選択集合の枠が受け持つので、
        // ここで描くのは空セルとまとめセル (= 選択集合に入らない位置) だけ。
        if f.launcher_view.focus == Some((row.key, i)) {
            push_selection_ring(hctx, r, f.style, CELL_RADIUS, Some(l.grid));
        }
    }
}

// ============================================================
// セル
// ============================================================

/// セルが選択集合に入っているか。
///
/// 見るのは **帯が自分で運んできた集合** ([`LauncherView::selected`]) 1 本。
/// アレンジ側の `selected_clips` / `selected_automation_clips` は別の面なので
/// 覗かない (`LauncherView::selected` の doc)。
fn is_cell_selected(f: &ArrangementFrame<'_>, key: LauncherCellKey) -> bool {
    key.model_key().is_some_and(|k| f.launcher_view.selected.contains(&k))
}

/// グループトラック行の「まとめセル」。子孫のセルの色を縞にして重ね、シーン名を載せる。
fn draw_group_cell(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    touch: CellTouch,
    r: Rect,
    column: Option<&GroupColumn>,
    col: usize,
) {
    let name = f.launcher_view.scenes.get(col).map(|s| &s.name);
    let name_w = name.map_or(0.0, |n| hctx.ui_mut().measure_text(n, f.style.clip_text_size));
    let Some(ink) = push_group_cell(hctx, f.style, r, f.style.bg, column, touch, name_w) else {
        return;
    };
    let btn = layout::launch_button_rect(r, f.style);
    let x = btn.x + btn.w + 2.0;
    let label = Rect { x, w: (r.x + r.w - x - 1.0).max(0.0), ..r };
    if let Some(name) = name {
        draw_clip_label(hctx, label, name, false, ink, f.style);
    }
}

// ============================================================
// ドラッグ中の overlay
// ============================================================

fn drag_overlays(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    song: &common::model::Song,
    sessions: &LauncherSessions,
    clip_drag: Option<&ClipDragSession>,
    automation_clip_drag: Option<&AutomationClipDragSession>,
) {
    // アレンジから帯へ運んできているクリップの着地プレビュー。
    //
    // **帯側に描く口が無いと何も出ない。** アレンジのゴーストはレーンの中だけに
    // 描かれるので、ポインタが帯へ入った瞬間にプレビューが消え、「どのスロットに
    // 落ちるのか分からないまま離す」ことになっていた。着地先は release と同じ
    // `plan_clip_drops` / `plan_automation_clip_drops` から取る。
    let planned: Option<(Vec<ClipToCellDrop>, ClipCopyMode)> = match (clip_drag, automation_clip_drag) {
        (Some(nd), _) => Some((
            release::plan_clip_drops(f, nd),
            ClipCopyMode::from_modifiers(nd.last_ctrl, nd.last_shift),
        )),
        (None, Some(acd)) => Some((
            release::plan_automation_clip_drops(f, acd),
            ClipCopyMode::from_modifiers(acd.last_ctrl, acd.last_shift),
        )),
        (None, None) => None,
    };
    if let Some((drops, mode)) = planned {
        let slots: Vec<(ArrangementRowKey, u32)> =
            drops.into_iter().map(|d| (d.to_row, d.to_scene_index)).collect();
        if !slots.is_empty() {
            push_slot_ghosts(hctx, f, &slots, ghost_style(f, mode));
        }
    }
    if let Some(sd) = sessions.live_scene_drag.as_ref() {
        super::scene_drag::overlay(hctx, f, song, sd);
    }
    if let Some(cd) = sessions.live_cell_drag.as_ref() {
        let dx = cd.last_mouse.0 - cd.anchor_mouse.0;
        let dy = cd.last_mouse.1 - cd.anchor_mouse.1;
        if dx.abs() + dy.abs() < CELL_DRAG_SLOP_PX {
            return;
        }
        let style = ghost_style(f, ClipCopyMode::from_modifiers(cd.last_ctrl, cd.last_shift));
        // 格子の上ならスロットへスナップする。**着地先は commit と同じ
        // `plan_cell_moves` から取る**ので、ゴーストが乗っているスロットが
        // そのまま落ちる先になる。
        let slots: Vec<(ArrangementRowKey, u32)> = release::plan_cell_moves(f, cd)
            .into_iter()
            .map(|m| (m.to_row, m.to_scene_index))
            .collect();
        if !slots.is_empty() {
            push_slot_ghosts(hctx, f, &slots, style);
            return;
        }
        // r.md #123: アレンジのレーンの上なら、**落ちる拍・行・長さ**でゴーストを描く。
        // 着地先は commit と同じ `plan_arranger_drops` (スナップ込み) なので、ゴーストの
        // 左端がそのままクリップの開始位置になる。
        let drops = release::plan_arranger_drops(f, cd);
        if !drops.is_empty() {
            push_arranger_ghosts(hctx, f, &drops, style);
            return;
        }
        // 格子の外かつレーンの外 (= 停止列の上など)。落ちる先が無いので、カーソルに
        // 付くゴーストを出す。
        let w = (f.launcher.col_w - 2.0).max(8.0);
        let h = f.view.track_row_h.max(8.0) - 4.0;
        let ghost = Rect { x: cd.last_mouse.0 - w * 0.5, y: cd.last_mouse.1 - h * 0.5, w, h };
        push_rounded(hctx, ghost, style.0, style.1, CELL_RADIUS);
    }
}

/// アレンジのレーン上の着地先にゴーストを敷く (r.md #123)。長さは運ぶセルの `len_beats` (= 落としたクリップの長さ)。
fn push_arranger_ghosts(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    drops: &[CellToClipDrop],
    style: (Color, Color),
) {
    let ghosts = drops.iter().filter_map(|d| {
        let row = f.rows.iter().find(|r| r.key == d.to_row).copied()?;
        Some((row, d.to_start_beat, release::cell_len_beats(f, d.from)))
    });
    push_lane_ghosts(hctx, f, ghosts, style);
}

/// アレンジのレーンの `(行, 開始拍, 長さ)` にゴーストを敷く (矩形はクリップと同じ式)。
pub(super) fn push_lane_ghosts(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    ghosts: impl Iterator<Item = (ArrangementRow, f64, f64)>,
    (fill, border): (Color, Color),
) {
    let lanes = f.lanes;
    hctx.with_clip_rect(lanes, |hctx| {
        for (row, start_beat, len_beats) in ghosts {
            let body = Rect { y: layout::row_screen_top(f, &row), h: row.height, ..lanes };
            let r = automation_clip_rect(body, f.view, start_beat, len_beats, f.style);
            if r.x + r.w < lanes.x || r.x > lanes.x + lanes.w {
                continue;
            }
            push_rounded(hctx, r, fill, border, CELL_RADIUS);
        }
    });
}

/// ドラッグ中のゴーストの `(塗り, 縁)`。運び方 (移動 / リンク複製 / 独立複製) で
/// 色が変わるのはアレンジのクリップドラッグと同じ語彙。
#[must_use]
pub(in crate::widgets::arrangement) fn ghost_style(f: &ArrangementFrame<'_>, mode: ClipCopyMode) -> (Color, Color) {
    let (fill, border) = match mode {
        ClipCopyMode::Move => (f.style.clip_selected_fill, f.style.clip_selected_border),
        ClipCopyMode::CloneLinked => {
            (f.style.clip_clone_linked_fill, f.style.clip_clone_linked_border)
        }
        ClipCopyMode::CloneIndependent => {
            (f.style.clip_clone_indep_fill, f.style.clip_clone_indep_border)
        }
    };
    (fill.with_alpha(DRAG_PREVIEW_FILL_ALPHA), border)
}

/// 着地先のスロットにゴーストを敷く。
///
/// rect は **描画と当たり判定が共有する `layout::cell_rect`** から取るので、
/// ゴーストは実際のセルとぴったり重なる。見えていない行 / 列は描かない。
pub(super) fn push_slot_ghosts(
    hctx: &mut HeavyCtx<'_, '_, AppData>,
    f: &ArrangementFrame<'_>,
    slots: &[(ArrangementRowKey, u32)],
    (fill, border): (Color, Color),
) {
    let grid = f.launcher.grid;
    hctx.with_clip_rect(grid, |hctx| {
        for (row_key, col) in slots {
            let Some(row) = f.rows.iter().find(|r| r.key == *row_key) else {
                continue;
            };
            if !layout::row_visible(f, row) {
                continue;
            }
            let top = layout::row_screen_top(f, row);
            let r = layout::cell_rect(&f.launcher, top, row.height, *col as usize);
            if r.x + r.w < grid.x || r.x > grid.x + grid.w {
                continue;
            }
            push_rounded(hctx, r, fill, border, CELL_RADIUS);
        }
    });
}
