//! トラック inspector のモジュレーションラックの **枠**。
//!
//! LFO / Random / MSEG / Steps / EnvelopeFollower の各ソースを折りたたみ行で並べ、
//! 名前の行のすぐ下に割り当て先 (depth / polarity / remove)、その下に展開した中身を出す。 親モジュール
//! `track_inspector` の `draw()` から scroll viewport 末尾に 1 回だけ呼ばれる
//! (`draw_modulation_rack`)。
//!
//! **展開したときの中身は種別ごとに [`bodies`] へ割る。** 全種別を 1 つの `match` に
//! 書くと `draw_modulation_rack` だけが太り、 種別を足すたびにサイズ budget
//! (1 ファイル 1,000 実コード行 / 1 関数 300 行 / インデント 6 段) を押し上げる
//! (不変条件 9)。

mod bodies;
mod bodies_lfo;
mod preview;

use daw_ui_core::{Edit, MsegEditorStyle, ScrubableNumberFormat, ScrubableNumberStyle, Ui};
use daw_ui_renderer::Rect;

use crate::app::{AppData, AppEvent};
use crate::event_inspector::InspectorEvent;
use crate::state::ModRackHover;
use crate::state::inspector_view::InspectorBand;
use crate::view::disclosure::{RevealAxis, disclosure_glyph};

use bodies::{draw_follower_body, draw_mseg_body, draw_random_body, draw_steps_body};
use bodies_lfo::{draw_adsr_body, draw_lfo_body};

// 数値 field の base style は inspector 全体で共有するので親モジュールから借りる
// (ラベル色は `app.theme.core.text` を直接読む)。
use super::scrub_style;

/// 行の高さ (px) と、 次の行までの送り (px)。 ラック全体で共通。
const ROW_H: f32 = 20.0;
const ROW_PITCH: f32 = 22.0;
/// rate dropdown の幅 (px)。
const MOD_RATE_DROPDOWN_W: f32 = 52.0;
/// Hz スクラバの幅 (px)。 `"0.0123"` + 単位 `"Hz"` が font 11 で収まる幅。
const MOD_HZ_W: f32 = 66.0;
/// 隣り合うコントロールの間隔 (px)。
const GAP: f32 = 6.0;

/// 帯域フィルタを ON にしたときの初期値。 キック抽出の定番帯域 (30–200Hz)。
const MOD_BAND_DEFAULT: common::model::BandFilter =
    common::model::BandFilter { hp_hz: 30.0, lp_hz: 200.0 };



/// モジュレーター用グラフィカルエディタの色味。
///
/// 面 (`inset_bg`) / カーブ (`curve`) / ノード (`handle_active`) は ui-core の
/// [`MsegEditorStyle::from_palette`] のまま。 ラック固有なのはグリッドの濃度と、
/// 操作中アフォーダンス / 再生位置カーソルの 4 色だけ。
fn mod_editor_style(theme: &crate::theme::Theme) -> MsegEditorStyle {
    MsegEditorStyle {
        // automation の最弱段 (`grid_line_faint`) より濃い中間段。 canvas が窪み 1 枚
        // しか無いので、 これ以上薄いと波形の縦位置 (0 / 0.5 / 1) が読めなくなる。
        grid: theme.core.grid_line.with_alpha(0.06),
        // node の hover (淡黄) / drag (珊瑚) は curve エディタ固有の操作中アフォーダンス。
        node_hover_color: theme.daw.node_hover,
        node_drag_color: theme.daw.node_drag,
        // 曲げの手がかりは線の上に乗るので、線と同じ色の半透明版で揃える。
        bend_color: theme.core.curve.with_alpha(0.7),
        // ライブカーソルは transport の再生位置そのものなので playhead と同色。
        cursor_color: theme.daw.playhead.with_alpha(0.85),
        ..MsegEditorStyle::from_palette(&theme.core)
    }
}

/// グラフィカルエディタのカーブ描画高さ (px)。
const MOD_CANVAS_H: f32 = 96.0;

/// modulation rack の header 行左端に置く開閉 disclosure ボタンの幅 (px)。
const MOD_DISCLOSURE_W: f32 = 16.0;
/// disclosure ボタンと、 その右に来る名前 / track dropdown / routing ラベルの間隔 (px)。
const MOD_DISCLOSURE_GAP: f32 = 2.0;
/// 行左端 (`lx`) から名前 / routing ラベル左端までの距離 (px)。
/// **disclosure ボタンの実寸から導出する** — 旧実装は `18.0` を header の名前起点・
/// routing 行の x・同じ行の幅の項の 3 か所に手写ししていて、 ボタン幅を変えると
/// routing 行だけ黙ってずれた (r.md #74)。
const MOD_NAME_INSET: f32 = MOD_DISCLOSURE_W + MOD_DISCLOSURE_GAP;










/// 種別ごとの本体描画 (`draw_*_body`) が共有する面と時刻。 可変なのは呼び出し側の
/// y カーソルだけなので、 それだけを引数で受け渡す。
struct ModBodyCtx<'a> {
    app: &'a AppData,
    /// canvas 系 (signal_preview / mseg_editor / step_grid) のスタイル。
    editor: MsegEditorStyle,
    area: Rect,
    pad: f32,
    /// 行左端。
    lx: f32,
    /// 行の幅 (= canvas 幅)。
    row_w: f32,
    /// ライブカーソル用 transport 位置。 `beat` と `secs` は同じ tempo map の 1 点。
    beat: f64,
    secs: f64,
    /// 輪 / tier / 入力辺の **唯一の判定者** (`mod_graph::build_plan` の結果)。
    /// GUI は読むだけで、 自前で輪や tier を判定しない。
    plan: &'a common::mod_graph::ModPlan,
    /// 再生中の値を引く文脈 (1 フレームに 1 度だけ組む)。
    live: crate::handler::view_model::LiveParamScope,
}

/// プレビューの transport 位置 `(beat, secs)` を **engine / export と同じ写像** で出す。
///
/// engine は `song_secs = playhead / sample_rate`、 `playhead_beats` は bpm の積分
/// (`daw_audio/src/engine.rs`)、 export も同じ組
/// (`samples_to_beats` → `playhead / sample_rate`)。 GUI だけが秒を
/// `beat * 60 / bpm` で自作していて、 テンポカーブのある曲では 3 経路の値が割れていた
/// (r.md #88-7)。 ここで engine と同じテンポ表から秒を引けば、 GUI の `(beat, secs)` も
/// 同じ tempo map の 1 点になる。
fn mod_preview_pos(app: &AppData) -> (f64, f64) {
    let beat = app.cur.transport.playhead_beat.unwrap_or(0.0);
    (beat, song_secs_at_beat(app, beat))
}

/// `beat` を engine と同じテンポ表で song 秒へ落とす。描画は毎フレーム走るので、編集世代ごとに
/// キャッシュした表を引く ([`AppData::song_beat_to_seconds`])。
fn song_secs_at_beat(app: &AppData, beat: f64) -> f64 {
    if !beat.is_finite() {
        return 0.0;
    }
    app.song_beat_to_seconds(beat)
}

/// モジュレーションラックを **スクロール viewport の top-down
/// フロー** で描く (旧: 下端 pinned・2 個 cap)。各ソースは折りたたみ行で、
/// クリックで大きなグラフィカルエディタに展開する (`app.cur.peph.expanded_mod_sources`、 複数同時可)。
/// 戻り値は `(描画後の y, Q の宛先 = ポインタ下のモジュレーター / routing 行, 足したばかりのモジュレーターの上下の y)`。 見出しと追加メニューは
/// モジュレーションの帯 (r.md #158、 [`draw_add_source_menu`])、 hover の公開は `track_inspector::draw` の末尾。
#[allow(clippy::too_many_lines)]
pub(super) fn draw_modulation_rack(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    area: Rect,
    pad: f32,
    mut y: f32,
) -> (f32, Option<ModRackHover>, Option<(f32, f32)>) {
    use common::model::ModSourceKind as K;

    let p = &app.theme.core;
    let lx = area.x + pad;
    let row_w = area.w - pad * 2.0;
    let mod_sources = app.mod_source_display();
    // ライブカーソル用の transport 位置。 beat と秒は **同じ tempo map の 1 点**
    // ([`mod_preview_pos`])。
    let (beat, secs) = mod_preview_pos(app);
    // 輪 (⟳) と位置依存 (audio tier) の **判定はここではしない**。
    // `mod_graph::build_plan` が唯一の判定者で、 GUI / engine / export が同じ 1 本を
    // 引く規約 (片側だけで判定すると、 バッジが出ていないのに音が位置依存になる /
    // その逆が起きる)。 バッジは plan を読むだけ。
    //
    // `anchor_secs` は `FromBeat` の anchor の秒換算。 バッジ (`in_cycle` / `tier`) は
    // 読まないが、 **この plan はプレビューの評価入力でもある** (`preview::MovedSource`
    // → `mod_graph::tick`)。 0 で埋めると Hz モードの ⟲here がプレビュー上だけ
    // FreeRun として描かれるので、 transport 位置と同じ写像で解決する。
    let plan = common::mod_graph::build_plan(app.cur.song_doc.song(), 0, |anchor_beat| {
        song_secs_at_beat(app, anchor_beat)
    });
    let cx = ModBodyCtx {
        app,
        plan: &plan,
        editor: mod_editor_style(&app.theme),
        area,
        pad,
        lx,
        row_w,
        beat,
        secs,
        live: app.live_param_scope(),
    };

    let mod_track_choices = app.mod_source_track_choices();
    let mod_track_labels: Vec<&str> = mod_track_choices.iter().map(|(_, l)| l.as_str()).collect();
    let mut any_mod_drag = false;
    // r.md #115: ポインタ下のモジュレーター / routing 行 (Q のバイパス対象)。 行の矩形は
    // 描いた順に確定するので、 ここで一緒に判定して最後に 1 回 mirror する。
    let pointer_pos = ui.pointer().pos;
    let mut hover: Option<ModRackHover> = None;
    let mut reveal = None;
    let hit = |r: Rect| pointer_pos.is_some_and(|(px, py)| r.contains(px, py));

    for src in &mod_sources {
        let sid = src.id;
        let expanded = app.cur.peph.expanded_mod_sources.contains(&sid);
        let block_top = y;
        // バイパス中は名前を text_dim にしてメーターの位置に「オフ」の札 (Rack の行の bypass と同じ見せ方、
        // r.md #158 仕様 10: disabled の text_faint で薄くすると「使えない部品」に見える)。
        let ink = if src.enabled { p.text } else { p.text_dim };

        // --- header row: [▶/▼][name/track] [meter] [arm] [×] ---
        //
        // widget id は **すべて安定 id `sid`**。 位置 index で採番すると、 ソースを
        // 消したり並べ替えたりした瞬間にドラッグ状態 / テキストバッファ / 開いている
        // dropdown popup が別ソースの欄へ乗り移る (不変条件 1)。
        let rm_rect = Rect { x: area.x + area.w - pad - 20.0, y, w: 20.0, h: 20.0 };
        let meter_w = 50.0;
        let meter_x = rm_rect.x - 4.0 - meter_w;
        if src.enabled {
            let filled = ((src.scalar.clamp(0.0, 1.0) * 6.0).round() as usize).min(6);
            let meter: String = "\u{25ae}".repeat(filled) + &"\u{25af}".repeat(6 - filled);
            ui.label_at(("inspector_mod_src_meter", sid), &meter, meter_x, y + 4.0, 11.0, ink);
        } else {
            let tag_x = meter_x + (meter_w - super::chain_list::off_tag_w(ui)) * 0.5;
            super::chain_list::draw_off_tag(app, ui, ("mod_src", sid), tag_x, y, ROW_H);
        }
        let arm_w = 24.0;
        let arm_x = meter_x - 4.0 - arm_w;
        let node = plan.nodes.iter().find(|n| n.source_id == sid);
        let badge_w = draw_mod_badges(ui, &app.theme, sid, node, arm_x - 4.0, y);
        let armed = app.cur.peph.armed_mod_source == Some(sid);
        ui.button_at(
            ("inspector_mod_src_arm", sid),
            if armed { "\u{25c9}" } else { "\u{25cb}" },
            Rect { x: arm_x, y, w: arm_w, h: 20.0 },
            move || {
                Edit::mutate(move |app: &mut AppData| {
                    let next = if app.cur.peph.armed_mod_source == Some(sid) { None } else { Some(sid) };
                    app.handle_event(AppEvent::SetArmedModSource(next));
                })
            },
        );
        // 展開トグル。 rack 行は縦積みで中身は下に開く → 開示軸は Block
        // (r.md #74 で全 disclosure の glyph を `view::disclosure` へ一本化した。
        // 旧実装はここだけ小三角 ▸/▾ を使っていて、 同じ意味のマークが 2 系統
        // 存在していた)。 ▸/▾ と ▶/▼ は既定フォントで advance が同一 (0.527 em)
        // なので、 族を変えても行のレイアウトは 1px も動かない。r.md #158: 枠の無い glyph だけ (帯の見出し /
        // Rack の Parallel・chain の行の開閉と同じ形)。当たりは glyph の列 (`MOD_DISCLOSURE_W`) の行の高さ。
        let glyph_hit = Rect { x: lx, y, w: MOD_DISCLOSURE_W, h: 20.0 };
        let inside = !ui.has_open_popups() && ui.pointer().pos.is_some_and(|(px, py)| glyph_hit.contains(px, py));
        if ui.primary_click(daw_ui_core::WidgetId::ROOT.child(("inspector_mod_src_expand", sid)), inside).clicked {
            ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                // multi-expand: 既に開いていれば閉じる、 でなければ追加 (複数同時可)。
                if !app.cur.peph.expanded_mod_sources.insert(sid) {
                    app.cur.peph.expanded_mod_sources.remove(&sid);
                }
            }));
        }
        let glyph_ink = if inside && ui.hovers(glyph_hit) { p.text } else if expanded { p.accent_text_on(p.panel) } else { p.text_dim };
        ui.label_at(
            ("inspector_mod_src_expand", sid),
            disclosure_glyph(!expanded, RevealAxis::Block),
            lx + 3.0,
            y + (20.0 - 9.0 * 1.2) * 0.5,
            9.0,
            glyph_ink,
        );
        let name_x = lx + MOD_NAME_INSET;
        // バッジが出ている分だけ名前 / track dropdown を詰める (行は太らせない)。
        let name_rect =
            Rect { x: name_x, y, w: (arm_x - 4.0 - badge_w - name_x).max(40.0), h: 20.0 };
        if let K::EnvelopeFollower { tap, .. } = &src.kind {
            let current = tap.map(|t| t.source);
            let sel = mod_track_choices
                .iter()
                .position(|(src, _)| *src == current)
                .unwrap_or(0);
            if let Some(picked) =
                ui.dropdown(("inspector_mod_src_track", sid), name_rect, &mod_track_labels, sel)
                && let Some(&(src, _)) = mod_track_choices.get(picked)
            {
                ui.push_edit(Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SetModSourceTap { id: sid, source: src });
                }));
            }
        } else {
            ui.label_at(
                ("inspector_mod_src_kind", sid),
                src.kind.short_label(),
                name_rect.x,
                y + 4.0,
                12.0,
                ink,
            );
        }
        ui.button_at(("inspector_mod_src_rm", sid), "\u{00d7}", rm_rect, move || {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::RemoveModSource { id: sid });
            })
        });
        y += 22.0;

        // --- このソースの割り当て先を、◉ のある header 行のすぐ下に並べる (畳んでも見える) ---
        //
        // 押した ◉ と、つまみを動かして増えた行が隣り合う。本体の下に置くと、開いている間は離れる。
        // r.md #78: 対象が**どのトラックにあっても**ここに並ぶ (`mod_source_routings`)。
        // ◉ は他トラックのツマミにも効くので、 ソース所有トラック以外の routing が
        // 実際に作れる。 旧実装はカーソルトラックの routing しか描かなかったため、
        // それらはどこにも出ず削除できない孤児になっていた。
        let mut over_route = None;
        for row in app.mod_source_routings(sid) {
            if hit(Rect { x: lx, y, w: row_w, h: ROW_PITCH }) {
                over_route = Some(ModRackHover::Routing(row.id));
            }
            let g = RoutingRowGeom { area, pad, lx, y };
            any_mod_drag |= draw_routing_row(ui, app, g, &row, sid);
            y += ROW_PITCH;
        }
        if expanded {
            // --- 展開: グラフィカルエディタ + 種別別コントロール ---
            //
            // 種別ごとに `draw_*_body` へ割る。 1 つの `match` に全種別を書くと
            // `draw_modulation_rack` だけが太り続け、 種別を足すたびにサイズ budget
            // (1 関数 300 実コード行 / インデント 6 段) を押し上げる (不変条件 9)。
            let (next_y, drag) = match &src.kind {
                K::EnvelopeFollower { tap, follower } => {
                    draw_follower_body(ui, &cx, sid, tap.as_ref(), follower, y)
                }
                K::Lfo(c) => draw_lfo_body(ui, &cx, src, c, y),
                K::Random(c) => draw_random_body(ui, &cx, src, c, y),
                K::Mseg(c) => draw_mseg_body(ui, &cx, src, c, y),
                K::Steps(c) => draw_steps_body(ui, &cx, src, c, y),
                K::Adsr(c) => draw_adsr_body(ui, &cx, src, c, y),
            };
            y = next_y;
            any_mod_drag |= drag;
        }
        // 割り当て先の行の外 (ヘッダ行 / 展開した本体) は、このモジュレーター。
        if hit(Rect { x: lx, y: block_top, w: row_w, h: y - block_top }) {
            hover = over_route.or(Some(ModRackHover::Source(sid)));
        }
        if app.cur.peph.reveal_mod_source == Some(sid) {
            reveal = Some((block_top, y));
        }
        y += 4.0;
    }

    // drag-end edge で sync (scrub 中は dirty のみ)。
    //
    // **同じ edge で undo も bracket する** — ラックの数値欄は毎フレーム
    // `EditModSource` / `SetModRoutingDepth` (= `edit_song`) を撃つので、束ねないと
    // 1 ドラッグで数十 undo step が積まれ `UNDO_LIMIT` を溢れさせる。ラック内で
    // 同時にドラッグできる欄は 1 つなので、集約フラグ 1 本で足りる。
    crate::view::scrub_gesture::push(
        ui,
        app,
        crate::app::ScrubGesture::ModRack,
        any_mod_drag,
    );

    (y, hover, reveal)
}

/// 見出しの右端の追加メニュー `[+ ▾]` (モジュレーションの帯の見出しに置く、r.md #158)。種別を選ぶと
/// カーソルのトラックにソースを足し、帯を畳んでいれば同じ Edit の中で開く。
pub(super) fn draw_add_source_menu(ui: &mut Ui<'_, AppData>, rect: Rect) {
    // 先頭は現在の選択として表示されるラベル。 dropdown widget が右端に
    // シェブロンを描くので、 ここに `\u{25be}` を入れると下矢印が二重になる → "+" のみ。
    let add_labels = ["+", "Follow", "LFO", "Random", "MSEG", "Steps", "ADSR"];
    if let Some(picked) = ui.dropdown("inspector_mod_add_src", rect, &add_labels, 0)
        && picked > 0
    {
        let tag = match picked {
            1 => crate::app::ModSourceKindTag::Follower,
            2 => crate::app::ModSourceKindTag::Lfo,
            3 => crate::app::ModSourceKindTag::Random,
            4 => crate::app::ModSourceKindTag::Mseg,
            5 => crate::app::ModSourceKindTag::Steps,
            _ => crate::app::ModSourceKindTag::Adsr,
        };
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::AddModSource { kind: tag });
            if !app.inspector_band_open(InspectorBand::Modulation) {
                app.handle_event(AppEvent::Inspector(InspectorEvent::ToggleBand(InspectorBand::Modulation)));
            }
        }));
    }
}

/// ヘッダ行の右寄せバッジ。 **判定はしない** — `mod_graph::build_plan` が出した
/// [`ModNode`] を読んで描くだけ (輪 → `\u{27f3}` / audio tier → 「位置依存」)。
///
/// `right` から左へ積み、 **消費した幅** を返す (呼び側が名前欄をその分詰める)。
/// 暗いチップ + `ink_for` の自動コントラスト文字なので、 ライト / ダークどちらの
/// テーマでも読める (色を直書きすると片方のテーマで沈む)。
fn draw_mod_badges(
    ui: &mut Ui<'_, AppData>,
    theme: &crate::theme::Theme,
    sid: u32,
    node: Option<&common::mod_graph::ModNode>,
    right: f32,
    y: f32,
) -> f32 {
    let Some(node) = node else { return 0.0 };
    let mut labels: Vec<&'static str> = Vec::new();
    if node.in_cycle {
        // 輪の 1 箇所が 1 制御刻み前の値で回っている (r.md #89 Q2)。
        labels.push("\u{27f3}");
    }
    if node.tier == common::mod_graph::ModTier::Audio {
        // 速さの鎖にフォロワーが居る = 位相が「どこから再生したか」に依存する (Q7)。
        labels.push("位置依存");
    }
    if labels.is_empty() {
        return 0.0;
    }
    let p = &theme.core;
    let chip = p.inset_bg;
    let ink = p.ink_for(chip);
    const FONT: f32 = 9.0;
    const PAD: f32 = 4.0;
    let mut x = right;
    let mut used = 0.0;
    for (i, label) in labels.iter().enumerate() {
        let w = ui.measure_text(label, FONT) + PAD * 2.0;
        x -= w;
        ui.push_rect(daw_ui_renderer::RectCommand {
            rect: Rect { x, y: y + 3.0, w, h: 14.0 },
            fill: chip,
            border: daw_ui_renderer::Color::TRANSPARENT,
            border_width: 0.0,
            radius: [3.0; 4],
            clip_rect: None,
        });
        ui.label_at(("inspector_mod_badge", sid, i), label, x + PAD, y + 4.0, FONT, ink);
        used += w + 3.0;
        x -= 3.0;
    }
    used
}

/// routing 1 行の配置 (呼び側の y カーソルをそのまま渡す。右端は `area` と `pad` から)。
struct RoutingRowGeom {
    area: Rect,
    pad: f32,
    lx: f32,
    y: f32,
}

/// 割り当て先 1 行 (対象名 / depth / 極性 / 削除) を描く。
///
/// 戻り値 = depth 欄をドラッグ / 数値入力中か。呼び側が集約して
/// **1 ドラッグ = 1 undo step** の bracket を張る (束ねないと
/// `SetModRoutingDepth` が毎フレーム undo step を積む)。
fn draw_routing_row(
    ui: &mut Ui<'_, AppData>,
    app: &AppData,
    g: RoutingRowGeom,
    row: &crate::app::ModRoutingRow,
    sid: u32,
) -> bool {
    let RoutingRowGeom { area, pad, lx, y: row_y } = g;
    let p = &app.theme.core;
    // widget id は **1 本の変調の安定 id** (`ModRouting::id`)。 旧実装は全ソースを
    // 通したグローバル連番 `route_i` で、 routing を 1 本消すとそれ以降の行の depth
    // ドラッグ / テキストバッファが 1 つ隣へずれた (不変条件 1)。
    let rid = row.id;
    let rm_x = area.x + area.w - pad - 20.0;
    let pol_x = rm_x - 4.0 - 22.0;
    let depth_x = pol_x - 4.0 - 46.0;
    // この 1 本がバイパス中なら depth 欄の左に「オフ」の札 (Rack の行と同じ見せ方、r.md #158 仕様 10)。
    let mut label_right = depth_x - 4.0;
    if !row.enabled {
        label_right -= super::chain_list::off_tag_w(ui) + 4.0;
        super::chain_list::draw_off_tag(app, ui, ("mod_rt", rid), label_right + 4.0, row_y, ROW_H);
    }
    let label_x = lx + MOD_NAME_INSET;
    ui.label_at_clipped(
        ("inspector_mod_rt_lbl", rid),
        &format!("\u{2192} {}", row.label),
        // 右側の札 / depth / 極性 / × と重ねない。
        Rect { x: label_x, y: row_y + 4.0, w: (label_right - label_x).max(1.0), h: 11.0 * 1.2 },
        11.0,
        // r.md #115: 効いていない (自分かソースがバイパス中) 行は text_dim (disabled の text_faint にはしない)。
        if row.effective { p.text } else { p.text_dim },
    );
    let (t, s) = (row.track_id, sid);
    let tgt = row.target.clone();
    // r.md #89 Q9: **深さ欄も普通のツマミ**として扱う (◉ 待受中にドラッグすれば
    // 深さ自体が変調先になる)。 置き場はその変調が置かれている所そのもの
    // (`mod_routing_owner`)。 target だけから決める全域関数は作らない。
    let depth_style = ScrubableNumberStyle {
        // 深さは -1..=1。 帯 / live tick の写像に range が要る (無いと帯が出ない)。
        range: Some((-1.0, 1.0)),
        sensitivity: 0.006,
        ..scrub_style(&app.theme)
    };
    let depth_owner = app
        .cur.song_doc
        .song()
        .mod_routing_owner(row.id)
        .unwrap_or(common::model::MASTER_TRACK_ID);
    let depth_mod = crate::view::native_device::ParamOwner::resolve(app.cur.song_doc.song(), depth_owner).map(|owner| {
        crate::view::modulation::build_mod(
            app,
            common::model::AutomationTarget::ModRoutingDepth { routing_id: row.id },
            f64::from(row.depth),
            crate::view::modulation::PLAIN_IDENT,
            owner,
        )
    });
    let depth_resp = ui.scrubable_number_at(
        ("inspector_mod_rt_depth", rid),
        Rect { x: depth_x, y: row_y, w: 46.0, h: 20.0 },
        f64::from(row.depth),
        1.0,
        ScrubableNumberFormat::Decimal(2),
        &depth_style,
        move |v| {
            let tgt = tgt.clone();
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetModRoutingDepth {
                    track_id: t,
                    target: tgt,
                    source_id: s,
                    depth: v as f32,
                });
            })
        },
        None,
        depth_mod.as_ref().map(crate::view::modulation::ModBuild::modulation),
    );
    let bip = row.bipolar;
    let tgt_pol = row.target.clone();
    ui.button_at(
        ("inspector_mod_rt_pol", rid),
        if bip { "\u{00b1}" } else { "+" },
        Rect { x: pol_x, y: row_y, w: 22.0, h: 20.0 },
        move || {
            let tgt_pol = tgt_pol.clone();
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetModRoutingPolarity {
                    track_id: t,
                    target: tgt_pol,
                    source_id: s,
                    bipolar: !bip,
                });
            })
        },
    );
    let tgt_rm = row.target.clone();
    ui.button_at(
        ("inspector_mod_rt_rm", rid),
        "\u{00d7}",
        Rect { x: rm_x, y: row_y, w: 20.0, h: 20.0 },
        move || {
            let tgt_rm = tgt_rm.clone();
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::RemoveModRouting {
                    track_id: t,
                    target: tgt_rm,
                    source_id: s,
                });
            })
        },
    );
    // 深さ欄も他の per-control と同じく、 立ち下がりで ◉ を解除する
    // (`mod_param_field` と同じ理由で `any_mod_drag` には混ぜない)。
    crate::view::modulation::push_mod_depth_bracket(
        ui,
        app,
        crate::app::ParamSurface::Rack,
        depth_owner,
        &common::model::AutomationTarget::ModRoutingDepth { routing_id: row.id },
        depth_resp.mod_dragging,
    );
    depth_resp.dragging || depth_resp.editing_text
}

// =====================================================================
// 種別ごとの本体描画
// =====================================================================
//
// いずれも `(次の y, ドラッグ中か)` を返す。 ドラッグ中フラグは呼び側が 1 本に集約し、
// **1 ドラッグ = 1 undo step** の bracket を張る (`ScrubGesture::ModRack`)。






