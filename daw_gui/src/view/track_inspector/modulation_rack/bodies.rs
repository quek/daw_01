//! ラックの **種別ごとの本体描画** (展開したときの中身)。
//!
//! 親モジュールがヘッダ行 / 振り分け / routing 行を描き、 ここは LFO / Random /
//! MSEG / Steps / EnvelopeFollower それぞれの canvas とコントロールだけを持つ。
//! いずれの `draw_*_body` も **`(次の y, ドラッグ中か)`** を返し、 ドラッグ中フラグは
//! 呼び側が 1 本に集約して **1 ドラッグ = 1 undo step** の bracket を張る
//! (`ScrubGesture::ModRack`)。
//!
//! widget id は **すべて安定 id (`ModSource::id`)**。 位置 index で採番すると、
//! ソースを消したり並べ替えたりした瞬間にドラッグ状態 / テキストバッファ / 開いて
//! いる dropdown popup が別ソースの欄へ乗り移る (不変条件 1)。

use common::model::{AutomationTarget, ModParam};
use daw_ui_core::widgets::knob::KNOB_UNITS_PER_PX;
use daw_ui_core::{
    Edit, MsegAction, MsegNode, ScrubCurve, ScrubableNumberFormat, ScrubableNumberStyle, Ui,
};
use daw_ui_renderer::Rect;

use common::modulators::ModTime;

use crate::app::{AppData, AppEvent, ModSourceRow};

use super::preview::{Series, owner_track_voices};
use crate::view::track_inspector::{scrub_style, toggle_audio_style};

use super::{
    GAP, MOD_BAND_DEFAULT, MOD_CANVAS_H, MOD_HZ_W, MOD_RATE_DROPDOWN_W, ModBodyCtx, ROW_H,
    ROW_PITCH,
};

// ラベルについて: ラックのツマミは **1 文字〜数文字の記号**で呼ぶ (`φ` / `w` / `A` /
// `R` / `G` / `HP` / `LP` / `Smooth` / `slew`)。 インスペクタの実効幅は 256px しかなく、
// `ModParam::label()` の全名 (`位相` / `なめらかさ` / `Attack` …) を並べると 1 行に
// 収まらない。 **`label()` は「幅のある場所」 の SSoT** — オートメーションレーン名と
// `automation_target_label` — で、 ここはその短縮表示という関係。 どちらかを直すときは
// 両方を見ること (ラックだけ変えると、 レーン名と呼び名が食い違う)。

/// モジュレーターのツマミ 1 本の記述 ([`mod_param_field`] の引数)。
pub(super) struct ModParamField<'a> {
    pub(super) sid: u32,
    pub(super) param: ModParam,
    pub(super) rect: Rect,
    /// dblclick リセット先 (plain 単位)。
    pub(super) default_plain: f64,
    /// 値の後ろに出す単位 (`"Hz"` / `"ms"` / `"\u{00d7}"`)。恒等 0..=1 の欄は空。
    pub(super) unit: &'static str,
    /// 値を書き戻す `Edit` を作る (種別ごとに撃つ event が違うので caller が渡す)。
    pub(super) on_change: &'a dyn Fn(f64) -> Edit<AppData>,
}

/// この欄が **値そのものを編集できるか**。
///
/// 速さ (`ModParam::Rate`) の欄は両モードで出すが、音価同期のときは
/// 「今の実効の速さ」を見せる読み取り専用になる (直接 Hz を打つのは Hz モードだけ)。
/// 読み取り専用でも ◉ 待受中の深さドラッグは通るので、音価同期の LFO の速さも
/// ここから変調先にできる (r.md #89)。
fn param_is_read_only(cx: &ModBodyCtx<'_>, sid: u32, param: ModParam) -> bool {
    use common::model::ModRateMode;
    param == ModParam::Rate
        && cx
            .app
            .cur.song_doc
            .song()
            .mod_sources
            .iter()
            .find(|m| m.id == sid)
            .and_then(|m| m.kind.rate())
            .is_some_and(|r| r.mode != ModRateMode::Free)
}

/// モジュレーターのツマミ 1 本を描く。 **値もレンジも SSoT を引き、 そのまま変調先になる。**
///
/// - 値 = `common::mod_graph::param_plain` (ラック / レーンの既定値 / 変調の base が同じ 1 本)。
/// - レンジと対数 / 恒等の別 = `common::automation::mod_param_range`。 `plain_to_norm` が
///   同じ 1 本を引くので、 **ツマミの端と変調の端が必ず一致する** (片方に数値を写すと、
///   深さ 1.0 の変調がツマミの端に届かない / 届く前に飽和する形で静かに壊れる)。
/// - 変調は既存の per-control idiom (`build_mod` → `Modulation`) をそのまま渡すだけ。
///   ◉ で待受中は press+drag が depth 編集に切り替わる (bespoke な widget は作らない)。
///
/// 戻り値 = ドラッグ / 数値入力中か。
pub(super) fn mod_param_field(ui: &mut Ui<'_, AppData>, cx: &ModBodyCtx<'_>, f: ModParamField<'_>) -> bool {
    // widget には必ずレンジを渡す (`None` だと範囲の外の値がモデルへ入り、 変調の色帯と live tick も描かれない)。
    let range = common::automation::mod_param_range(f.param);
    let log = matches!(range, common::model::ParamRange::Log { .. });
    let style = ScrubableNumberStyle {
        range: Some(range.display_range()),
        curve: if log { ScrubCurve::Log } else { ScrubCurve::Linear },
        unit: f.unit,
        read_only: param_is_read_only(cx, f.sid, f.param),
        // 対数欄は正規化領域の units_per_pixel なので、 何桁またいでもつまみと同じ幅で全域が動く。
        // 恒等 0..=1 の欄は従来の細かい感度を保つ。
        sensitivity: if log { KNOB_UNITS_PER_PX } else { 0.006 },
        ..scrub_style(&cx.app.theme)
    };
    let fmt = if log {
        ScrubableNumberFormat::Significant { digits: 3 }
    } else {
        ScrubableNumberFormat::Decimal(2)
    };
    // 読み取り専用の速さ (音価同期) は、いま鳴っている段の速さを見せる。
    let base = match cx.app.live_mod_rate(&cx.live, f.sid) {
        Some(rate) if style.read_only => rate.base_hz(f64::from(cx.app.cur.song_doc.song().bpm)),
        _ => cx.app.mod_param_plain_value(f.sid, f.param),
    };
    // 置き場は「そのソースが属するトラック」。 target だけから決める全域関数は作らない。
    let track_id = cx
        .app
        .cur.song_doc
        .song()
        .mod_source_owner(f.sid)
        .unwrap_or(common::model::MASTER_TRACK_ID);
    let target = AutomationTarget::ModSourceParam { source_id: f.sid, param: f.param };
    let mb = crate::view::native_device::ParamOwner::resolve(cx.app.cur.song_doc.song(), track_id).map(|owner| {
        crate::view::modulation::build_mod(cx.app, target.clone(), base, crate::view::modulation::PLAIN_IDENT, owner)
    });
    let resp = ui.scrubable_number_at(
        ("inspector_mod_param", f.sid, f.param),
        f.rect,
        base,
        f.default_plain,
        fmt,
        &style,
        f.on_change,
        None,
        mb.as_ref().map(crate::view::modulation::ModBuild::modulation),
    );
    // 深さドラッグの立ち下がりが **◉ を解除する唯一の口** (`ScrubGesture::ModDepth` →
    // `connect_armed_mod_source_to`)。 他の全 per-control 呼び出し元と同じ idiom。
    //
    // **`mod_dragging` を `any_mod_drag` (= `ScrubGesture::ModRack`) に混ぜないこと** —
    // gesture の所有者は 1 度に 1 本で `open()` が既存を必ず `close()` するので、 同じ
    // フレームで両方 active にすると後勝ちで ModDepth が即 close され、 ドラッグの初回
    // フレームで arm が外れて以降の深さが追従しなくなる。
    crate::view::modulation::push_mod_depth_bracket(
        ui,
        cx.app,
        crate::app::ParamSurface::Rack,
        track_id,
        &target,
        resp.mod_dragging,
    );
    resp.dragging || resp.editing_text
}

/// rate ドロップダウン (tempo 同期 division + 絶対周波数)。pick で `EditModSource::Rate` を emit。
///
/// **末尾は `"Hz"`** (旧 `"Free"`)。 retrigger トグルの `"Free"` (= FreeRun) と語が衝突し、
/// LFO では 22px 上下に並んで「どちらの Free か」 が読めなかった。 意味が違う 2 つに
/// 別の名前を与える (r.md #88-5)。
///
/// 出すのは `live` (いま鳴っている段)、書くのは `rate` (設定) から。
fn mod_rate_control(
    ui: &mut Ui<'_, AppData>,
    rect: Rect,
    rate: &common::model::ModRate,
    live: &common::model::ModRate,
    sid: u32,
) {
    use common::model::{MOD_DIVISION_LABELS, ModRate, ModRateMode};
    let mut labels = MOD_DIVISION_LABELS.to_vec();
    labels.push("Hz");
    let sel = match live.mode {
        ModRateMode::Sync => live.division(),
        ModRateMode::Free => MOD_DIVISION_LABELS.len(),
    };
    if let Some(picked) = ui.dropdown(("inspector_mod_rate", sid), rect, &labels, sel) {
        // r.md #88 Q5: 拍と Hz の値は **両方保持**する。 切り替えても値が消えない。
        let base = *rate;
        let new_rate = if picked < MOD_DIVISION_LABELS.len() {
            ModRate { mode: ModRateMode::Sync, ..base.with_division(picked as f64) }
        } else {
            ModRate { mode: ModRateMode::Free, ..base }
        };
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::EditModSource {
                id: sid,
                edit: crate::app::ModSourceEdit::Rate(new_rate),
            });
        }));
    }
}

/// プレビューに描く cycle_pos の範囲 (= 何ステップ/周期分を横幅いっぱいに見せるか)。
/// **Random は 1 周期 = 1 ステップ** なので、 1 だと「a→b の 1 区間」 しか出ず坂に見える。
/// 8 ステップ並べてランダムらしさ (Smooth で階段⇄波) を見せる。 LFO / Steps は 1 周期で
/// 1 波形/全シーケンスが収まるので 1。
fn preview_cycles(kind: &common::model::ModSourceKind) -> f64 {
    match kind {
        common::model::ModSourceKind::Random(_) => 8.0,
        _ => 1.0,
    }
}

/// generator の形: 周期位置 `from` から [`preview_cycles`] 周ぶんの `n+1` 点と、包絡が開く前に出ている値。
///
/// r.md #116: LFO の Delay / Fade In は起点からの経過時間で効く包絡であって、波形の形ではない。包絡が終わった後の形を
/// 描く (Live / Bitwig の表示と同じ)。
fn generator_shape(kind: &common::model::ModSourceKind, n: usize, from: f64) -> (Series, f32) {
    use common::modulators::{GenParams, eval_generator};
    let Some(retrig) = kind.retrigger() else {
        return (Series::new(), 0.0);
    };
    let config = GenParams::from_config(kind, 0.0, ModTime::default(), &retrig);
    let at = |cycle_pos: f64, elapsed_beats: f64| {
        eval_generator(kind, GenParams { cycle_pos, elapsed_beats, ..config }).unwrap_or(0.0)
    };
    let line = (0..=n)
        .map(|i| {
            let f = i as f32 / n as f32;
            (f, at(from + f64::from(f) * preview_cycles(kind), f64::INFINITY))
        })
        .collect();
    (line, at(0.0, f64::NEG_INFINITY))
}

/// このソースを評価する時刻。 `Note` 起点は **鳴っているボイスごとに 1 つ** (Bitwig の per-voice 表示。鳴っていなければ
/// 無し)、それ以外は再生位置の 1 つ。
fn source_times(cx: &ModBodyCtx<'_>, src: &ModSourceRow) -> Vec<ModTime> {
    if src.kind.retrigger() == Some(common::model::RetriggerMode::Note) {
        return owner_track_voices(cx.app, src.id)
            .map(|v| ModTime::at_note(cx.beat, cx.secs, v.on_beat, v.on_secs, v.off_secs))
            .collect();
    }
    let node = cx.plan.nodes.iter().find(|n| n.source_id == src.id);
    vec![ModTime { anchor_secs: node.map_or(0.0, |n| n.anchor_secs), ..ModTime::new(cx.beat, cx.secs) }]
}

/// LFO / Random のプレビュー: `(線, 薄く重ねる系列, カーソル)`。
///
/// - LFO は 1 周期を固定表示する (Jitter は 1 周ごとに形が違うので、いま鳴っている 1 周)。包絡 (Delay / Fade In) で
///   縮んでいる間は、その振幅の波形を薄く重ねる。カーソルの点は **実際の出力値** で、線か薄い線の上に来る。
/// - Random は毎回違う値なので、いま鳴っている所を中心に窓を取ってスクロールさせる。
fn generator_preview(cx: &ModBodyCtx<'_>, src: &ModSourceRow) -> (Series, Vec<Series>, Vec<(f32, f32)>) {
    use common::model::ModSourceKind as K;
    let kind = &src.kind;
    let (Some(rate), Some(retrig)) = (cx.app.live_mod_rate(&cx.live, src.id), kind.retrigger()) else {
        return (Series::new(), Vec::new(), Vec::new());
    };
    let times = source_times(cx, src);
    let cycle = |t: ModTime| common::modulators::cycle_pos(&rate, t, &retrig);
    let span = preview_cycles(kind);
    // 1 周ごとに違う形は、最後に鳴ったノートのいまの所を描く。
    let newest = times.iter().copied().max_by(|a, b| a.anchor_beat.total_cmp(&b.anchor_beat)).map_or(0.0, cycle);
    let from = match kind {
        K::Random(_) => (newest - span * 0.5).max(0.0),
        K::Lfo(c) if c.jitter > 0.0 => newest.floor(),
        _ => 0.0,
    };
    let (line, start) = generator_shape(kind, 160, from);
    let mut cursors = Vec::with_capacity(times.len());
    let mut envelopes = Vec::new();
    for t in times {
        let x = match kind {
            K::Random(_) => ((cycle(t) - from) / span).clamp(0.0, 1.0),
            _ => cycle(t).rem_euclid(1.0),
        };
        #[allow(clippy::cast_possible_truncation)]
        cursors.push((x as f32, common::modulators::generator_scalar_at_rate(kind, Some(rate), t).unwrap_or(0.0)));
        if let K::Lfo(c) = kind {
            let env = common::modulators::lfo_fade_env(c, common::modulators::elapsed_beats(t, &retrig));
            if env < 1.0 {
                envelopes.push(line.iter().map(|&(x, v)| (x, start + (v - start) * env)).collect());
            }
        }
    }
    (line, envelopes, cursors)
}

/// 系列 `s` (x 昇順) の `x` における値 (線形補間)。 クロス変調窓のカーソルの点を線に乗せる。
fn series_value_at(s: &Series, x: f32) -> f32 {
    let Some(i) = s.iter().position(|&(sx, _)| sx >= x) else {
        return s.last().map_or(0.0, |&(_, y)| y);
    };
    if i == 0 {
        return s[0].1;
    }
    let ((x0, y0), (x1, y1)) = (s[i - 1], s[i]);
    let f = if x1 > x0 { (x - x0) / (x1 - x0) } else { 0.0 };
    y0 + (y1 - y0) * f
}

/// rate dropdown + (Hz のとき) 対数 Hz スクラバを描く。 Hz drag 中は true を返す。
///
/// Hz 欄は **対数目盛 + 単位 "Hz" + 有効数字 3 桁** (設計正本 Q6、 Vital 準拠)。
/// 旧実装は線形 `sensitivity 0.05` の `0.01..=50` で、 (a) 全域に約 1000px のドラッグが
/// 要り、 (b) `Decimal(2)` なので下端 2 桁が `"0.00"` に潰れ、 (c) 単位表示が無く
/// 兄弟欄 (`φ` / `w` / `Smooth`) と非対称だった (r.md #88-1/2)。
pub(super) fn mod_rate_full(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    x: f32,
    y: f32,
    rate: &common::model::ModRate,
    sid: u32,
) -> bool {
    use common::model::ModRate;
    let live = cx.app.live_mod_rate(&cx.live, sid).unwrap_or(*rate);
    mod_rate_control(ui, Rect { x, y, w: MOD_RATE_DROPDOWN_W, h: ROW_H }, rate, &live, sid);
    // r.md #89: **速さ欄は両モードで常に出す。** 音価モードでは「今の実効の速さ」を
    // 読み取り専用で見せる欄になり、そこを ◉ 待受中にドラッグすれば変調が乗る。
    // ここを Hz モードのときだけ出していた頃は、音価同期の LFO の速さを ◉ で
    // 掴む場所がどこにも無かった (Q1 で決めた「音価から連続に外れる」が作れない)。
    // 音価に戻しても `hz` は残る (`ModRate` が両方持つ) ので、 `..base` で他方を保つ。
    let base = *rate;
    mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::Rate,
            rect: Rect { x: x + MOD_RATE_DROPDOWN_W + 4.0, y, w: MOD_HZ_W, h: ROW_H },
            default_plain: 1.0,
            unit: "Hz",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::EditModSource {
                        id: sid,
                        edit: crate::app::ModSourceEdit::Rate(ModRate { hz: v as f32, ..base }),
                    });
                })
            },
        },
    )
}

/// rate 行の総幅 (dropdown + 間隔 + Hz 欄)。 隣に何かを置く行 (MSEG / Steps) が
/// **この 1 か所から** 次の x を出す (手写しした定数がずれて欄が重なるのを止める)。
const MOD_RATE_FULL_W: f32 = MOD_RATE_DROPDOWN_W + 4.0 + MOD_HZ_W;

/// retrigger トグル: Free ⇄ 「再生位置を起点に restart」 (FromBeat{playhead})。
pub(super) fn mod_retrigger_toggle(
    ui: &mut Ui<'_, AppData>,
    rect: Rect,
    retrig: &common::model::RetriggerMode,
    sid: u32,
    playhead_beat: f64,
) {
    use common::model::RetriggerMode;
    // r.md #117: `Free` → `⟲here` → `Note` の循環 (Q2 = 1)。
    let (label, next) = match retrig {
        RetriggerMode::FreeRun => ("Free", RetriggerMode::FromBeat { anchor_beat: playhead_beat }),
        RetriggerMode::FromBeat { .. } => ("\u{27f2}here", RetriggerMode::Note),
        RetriggerMode::Note => ("Note", RetriggerMode::FreeRun),
    };
    ui.button_at(("inspector_mod_retrig", sid), label, rect, move || {
        Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::EditModSource {
                id: sid,
                edit: crate::app::ModSourceEdit::Retrigger(next),
            });
        })
    });
}

/// ソースの **周期位置** (未ラップ、 cycles)。 `Note` 起点は鳴っているノートごとに 1 つ。 MSEG のカーソルと Steps の
/// 点灯段がこれを引く。
///
/// 速さが変調されている間、 閉形式の `cycle_pos` は engine の積分位相と食い違うので、窓と同じ walk で積分位相を読む
/// (`preview::cross_mod_phase`)。ノート起点は積分せず、いまの刻みで解けたつまみ × ノートの頭からの時間
/// (`preview::note_params_now`)。
fn source_cycles(cx: &ModBodyCtx<'_>, src: &ModSourceRow) -> Vec<f64> {
    let (Some(rate), Some(retrig)) = (cx.app.live_mod_rate(&cx.live, src.id), src.kind.retrigger()) else {
        return Vec::new();
    };
    if retrig == common::model::RetriggerMode::Note
        && is_moved(cx, src.id)
        && let Some(params) = super::preview::note_params_now(cx.app, cx.plan, src.id, cx.beat, cx.secs)
    {
        return source_times(cx, src).into_iter().map(|t| params.cycles(t)).collect();
    }
    if is_cross_modulated(cx, src.id)
        && retrig != common::model::RetriggerMode::Note
        && let Some(p) = super::preview::cross_mod_phase(cx.app, cx.plan, src.id, cx.beat, cx.secs)
    {
        return vec![p];
    }
    source_times(cx, src).into_iter().map(|t| common::modulators::cycle_pos(&rate, t, &retrig)).collect()
}

/// このソースに変調が掛かっているか (plan の入力辺が 1 本でもあるか)。
fn is_cross_modulated(cx: &ModBodyCtx<'_>, sid: u32) -> bool {
    cx.plan
        .nodes
        .iter()
        .find(|n| n.source_id == sid)
        .is_some_and(|n| !n.in_edges.is_empty())
}

/// このソースのつまみを、変調かレーンが動かしているか。
fn is_moved(cx: &ModBodyCtx<'_>, sid: u32) -> bool {
    use common::mod_graph::LaneSlot;
    let slot = cx.plan.slot_of(sid);
    let by_lane = |to: LaneSlot| matches!(to, LaneSlot::Param { slot: at, .. } if Some(at) == slot);
    is_cross_modulated(cx, sid) || cx.plan.lanes.iter().any(|l| by_lane(l.to))
}

/// プレビューの 2 系列 `(前景, 薄く重ねる基準)` とカーソル位置を出す。
///
/// **クロス変調が掛かっているソース** (= plan の入力辺が 1 本でもある) は、 周期的で
/// なくなるので固定窓では今鳴っている形を描けない。 再生位置中心の時間窓へ倒し、
/// 変調前の形を薄く重ねる (r.md #89 Q8)。 掛かっていなければ従来どおり 1 周期を固定表示
/// (基準系列は空 = 描かない)。
pub(super) fn preview_series(
    cx: &ModBodyCtx<'_>,
    src: &ModSourceRow,
) -> (Series, Vec<Series>, Vec<(f32, f32)>) {
    if is_cross_modulated(cx, src.id) {
        let (fg, ghost) =
            super::preview::cross_mod_window(cx.app, cx.plan, src.id, cx.beat, cx.secs);
        let cursor = super::preview::cross_mod_cursor(cx.app, cx.plan, src.id, cx.secs)
            .map(|x| (x, series_value_at(&fg, x)));
        (fg, vec![ghost], cursor.into_iter().collect())
    } else {
        generator_preview(cx, src)
    }
}

/// [`Ui::signal_preview`] へ渡す比較系列の借用列。
pub(super) fn series_refs(s: &[Series]) -> Vec<&[(f32, f32)]> {
    s.iter().map(Vec::as_slice).collect()
}

/// Random 本体 (プレビュー / Smooth / rate / 引き直し / retrigger)。
pub(super) fn draw_random_body(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    src: &ModSourceRow,
    c: &common::model::RandomConfig,
    mut y: f32,
) -> (f32, bool) {
    use crate::app::ModSourceEdit as E;
    let (sid, lx, p) = (src.id, cx.lx, &cx.app.theme.core);
    let mut drag = false;

    let (fg, ghosts, cursors) = preview_series(cx, src);
    ui.signal_preview(
        ("inspector_rand_prev", sid),
        Rect { x: lx, y, w: cx.row_w, h: MOD_CANVAS_H },
        &fg,
        &series_refs(&ghosts),
        &cursors,
        cx.editor,
    );
    y += MOD_CANVAS_H + 4.0;

    // row A: Stepped↔Smooth morph (0=階段/S&H, 1=滑らか) + rate(+Hz)
    ui.label_at(("inspector_rand_sm_lbl", sid), "Smooth", lx, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::RandomSmooth,
            rect: Rect { x: lx + 48.0, y, w: 44.0, h: ROW_H },
            default_plain: 1.0,
            unit: "",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::EditModSource {
                        id: sid,
                        edit: E::RandomSmooth(v as f32),
                    });
                })
            },
        },
    );
    drag |= mod_rate_full(ui, cx, lx + 96.0, y, &c.rate, sid);
    y += ROW_PITCH;

    // row B: 「別の乱数パターンを引き直す」 ボタン (raw seed は内部値なので隠す) + retrig
    ui.button_at(
        ("inspector_rand_reroll", sid),
        "\u{21bb} Randomize",
        Rect { x: lx, y, w: 100.0, h: ROW_H },
        move || {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::EditModSource { id: sid, edit: E::RerollSeed });
            })
        },
    );
    mod_retrigger_toggle(
        ui,
        Rect { x: lx + 108.0, y, w: 56.0, h: ROW_H },
        &c.retrigger,
        sid,
        cx.beat,
    );
    (y + ROW_PITCH, drag)
}

/// MSEG 本体 (curve エディタ / play_mode / rate / retrigger)。
pub(super) fn draw_mseg_body(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    src: &ModSourceRow,
    c: &common::model::MsegConfig,
    mut y: f32,
) -> (f32, bool) {
    use crate::app::ModSourceEdit as E;
    let (sid, lx) = (src.id, cx.lx);

    let nodes: Vec<MsegNode> = c.points.iter().map(|p| MsegNode { time: p.time, value: p.value }).collect();
    let phase = |cycle| common::modulators::mseg_phase(c.play_mode, cycle);
    let phases: Vec<f32> = source_cycles(cx, src).into_iter().map(phase).collect();
    let mut drag = ui.mseg_editor(
        ("inspector_mseg_canvas", sid),
        Rect { x: lx, y, w: cx.row_w, h: MOD_CANVAS_H },
        &nodes,
        |t| common::modulators::mseg_sample(&c.points, t),
        &phases,
        cx.editor,
        move |act| {
            Edit::mutate(move |app: &mut AppData| {
                let edit = match act {
                    MsegAction::Move { index, time, value } => {
                        E::MsegMovePoint { index, time, value }
                    }
                    MsegAction::Add { time, value } => E::MsegAddPoint { time, value },
                    MsegAction::Bend { segment, through } => E::MsegBend { segment, through },
                    MsegAction::Delete { index } => E::MsegRemovePoint(index),
                };
                app.handle_event(AppEvent::EditModSource { id: sid, edit });
            })
        },
    );
    y += MOD_CANVAS_H + 4.0;

    // controls: play_mode + rate(+Hz) + retrig
    let pmodes = ["1shot", "Loop", "Ping"];
    let psel = match c.play_mode {
        common::model::MsegPlayMode::OneShot => 0,
        common::model::MsegPlayMode::Loop => 1,
        common::model::MsegPlayMode::PingPong => 2,
    };
    if let Some(pick) = ui.dropdown(
        ("inspector_mseg_play", sid),
        Rect { x: lx, y, w: 56.0, h: ROW_H },
        &pmodes,
        psel,
    ) {
        let pm = match pick {
            0 => common::model::MsegPlayMode::OneShot,
            1 => common::model::MsegPlayMode::Loop,
            _ => common::model::MsegPlayMode::PingPong,
        };
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::EditModSource { id: sid, edit: E::MsegPlayMode(pm) });
        }));
    }
    // retrig の x は rate 行の実寸から出す (手写しの定数だと Hz 欄と重なる)。
    let rate_x = lx + 62.0;
    drag |= mod_rate_full(ui, cx, rate_x, y, &c.rate, sid);
    mod_retrigger_toggle(
        ui,
        Rect { x: rate_x + MOD_RATE_FULL_W + GAP, y, w: 56.0, h: ROW_H },
        &c.retrigger,
        sid,
        cx.beat,
    );
    (y + ROW_PITCH, drag)
}

/// Steps 本体 (step grid / 段数 / 進行方向 / rate / slew / retrigger)。
pub(super) fn draw_steps_body(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    src: &ModSourceRow,
    c: &common::model::StepsConfig,
    mut y: f32,
) -> (f32, bool) {
    use crate::app::ModSourceEdit as E;
    let (sid, lx, p) = (src.id, cx.lx, &cx.app.theme.core);

    let current: Vec<usize> =
        source_cycles(cx, src).into_iter().map(|cp| common::modulators::steps_active_index(c, cp)).collect();
    let mut drag = ui.step_grid(
        ("inspector_steps_grid", sid),
        Rect { x: lx, y, w: cx.row_w, h: MOD_CANVAS_H },
        &c.values,
        &current,
        cx.editor,
        move |steps| {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::EditModSource { id: sid, edit: E::StepValues(steps) });
            })
        },
    );
    y += MOD_CANVAS_H + 4.0;

    // row A: [-][+] count + dir + rate(+Hz)
    let n = c.values.len();
    ui.button_at(
        ("inspector_steps_dec", sid),
        "\u{2212}",
        Rect { x: lx, y, w: 22.0, h: ROW_H },
        move || {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::EditModSource {
                    id: sid,
                    edit: E::StepsCount(n.saturating_sub(1)),
                });
            })
        },
    );
    ui.button_at(
        ("inspector_steps_inc", sid),
        "+",
        Rect { x: lx + 26.0, y, w: 22.0, h: ROW_H },
        move || {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::EditModSource { id: sid, edit: E::StepsCount(n + 1) });
            })
        },
    );
    ui.label_at(("inspector_steps_n", sid), &format!("{n}"), lx + 52.0, y + 4.0, 10.0, p.text);
    let dirs = ["Fwd", "Bwd", "Ping"];
    let dsel = match c.direction {
        common::model::StepsDirection::Forward => 0,
        common::model::StepsDirection::Backward => 1,
        common::model::StepsDirection::PingPong => 2,
    };
    if let Some(pick) = ui.dropdown(
        ("inspector_steps_dir", sid),
        Rect { x: lx + 74.0, y, w: 50.0, h: ROW_H },
        &dirs,
        dsel,
    ) {
        let dir = match pick {
            0 => common::model::StepsDirection::Forward,
            1 => common::model::StepsDirection::Backward,
            _ => common::model::StepsDirection::PingPong,
        };
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::EditModSource { id: sid, edit: E::StepsDirection(dir) });
        }));
    }
    drag |= mod_rate_full(ui, cx, lx + 130.0, y, &c.rate, sid);
    y += ROW_PITCH;

    // row B: slew + retrig
    ui.label_at(("inspector_steps_sl_lbl", sid), "slew", lx, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::StepsSlew,
            rect: Rect { x: lx + 32.0, y, w: 44.0, h: ROW_H },
            default_plain: 0.0,
            unit: "",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::EditModSource {
                        id: sid,
                        edit: E::StepsSlew(v as f32),
                    });
                })
            },
        },
    );
    mod_retrigger_toggle(
        ui,
        Rect { x: lx + 82.0, y, w: 56.0, h: ROW_H },
        &c.retrigger,
        sid,
        cx.beat,
    );
    (y + ROW_PITCH, drag)
}

/// エンベロープフォロワー本体 (tap / A / R / mode / rectify / gain / 帯域)。
///
/// r.md #88: `gain` / `mode` / `rectify` / `band_filter` には **UI からの編集経路が
/// まったく無かった** (`event.rs` の Set 系は track / attack / release / tap_point の
/// 4 つだけ)。 変調先にできるのに素の値を触れない非対称を閉じる。
pub(super) fn draw_follower_body(
    ui: &mut Ui<'_, AppData>,
    cx: &ModBodyCtx<'_>,
    sid: u32,
    tap: Option<&common::model::AudioTap>,
    f: &common::model::FollowerConfig,
    mut y: f32,
) -> (f32, bool) {
    use common::model::{BandFilter, FollowerMode};
    let (lx, p) = (cx.lx, &cx.app.theme.core);
    let theme = &cx.app.theme;
    let right = cx.area.x + cx.area.w - cx.pad;
    let mut drag = false;

    // --- row 1: tap 点 + A / R ---
    //
    // follower は cycle を持たない → canvas は出さない。
    // 既定表示 "Post-Fdr" = 8 字 * 14 * 0.527 = 59.1px。 dropdown の文字領域は
    // w - PAD_X(8) - ARROW_W(16) なので 84px 以上必要 (旧 64px では 40px しか
    // 無く、 ▼ シェブロンに完全に重なった上で右枠を 2.3px 越えていた)。
    let tap_w = 88.0;
    const TAP_POINTS: [common::model::TapPoint; 3] = [
        common::model::TapPoint::PreFx,
        common::model::TapPoint::PostFx,
        common::model::TapPoint::PostFader,
    ];
    let tap_labels = ["Pre-FX", "Post-FX", "Post-Fdr"];
    // 入力なし (tap が `None`) は、source を選んだときに付く既定の点を出す。
    let tap_point = tap.map(|t| t.tap_point).unwrap_or_default();
    let tap_sel = TAP_POINTS.iter().position(|t| *t == tap_point).unwrap_or(2);
    if let Some(pick) = ui.dropdown(
        ("inspector_mod_src_tap", sid),
        Rect { x: lx, y, w: tap_w, h: ROW_H },
        &tap_labels,
        tap_sel,
    ) && let Some(&tp) = TAP_POINTS.get(pick)
    {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetModSourceTapPoint { id: sid, tap_point: tp });
        }));
    }
    let rest_x = lx + tap_w + GAP;
    let half = (right - rest_x - GAP) / 2.0;
    let field_w = (half - 12.0).max(20.0);
    ui.label_at(("inspector_mod_a_lbl", sid), "A", rest_x, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::FollowerAttack,
            rect: Rect { x: rest_x + 12.0, y, w: field_w, h: ROW_H },
            default_plain: 1.0,
            unit: "ms",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SetModSourceAttack { id: sid, ms: v as f32 });
                })
            },
        },
    );
    let r_x = rest_x + half + GAP;
    ui.label_at(("inspector_mod_r_lbl", sid), "R", r_x, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::FollowerRelease,
            rect: Rect { x: r_x + 12.0, y, w: field_w, h: ROW_H },
            default_plain: 100.0,
            unit: "ms",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SetModSourceRelease { id: sid, ms: v as f32 });
                })
            },
        },
    );
    y += ROW_PITCH;

    // --- row 2: 検出モード + 整流 + ゲイン + 帯域の on/off ---
    const MODES: [FollowerMode; 2] = [FollowerMode::Peak, FollowerMode::Rms];
    let mode_labels = ["Peak", "RMS"];
    let mode_sel = MODES.iter().position(|m| *m == f.mode).unwrap_or(0);
    if let Some(pick) = ui.dropdown(
        ("inspector_mod_mode", sid),
        Rect { x: lx, y, w: 52.0, h: ROW_H },
        &mode_labels,
        mode_sel,
    ) && let Some(&mode) = MODES.get(pick)
    {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::SetModSourceMode { id: sid, mode });
        }));
    }
    let toggle_style = toggle_audio_style(theme);
    // 整流 / 帯域は真偽 2 状態なので、 ラベルを差し替える button ではなく
    // **点灯する toggle** を使う (inspector 共通の on/off アフォーダンス)。
    ui.toggle_button_at(
        ("inspector_mod_rectify", sid),
        "Rect",
        Rect { x: lx + 58.0, y, w: 44.0, h: ROW_H },
        f.rectify,
        &toggle_style,
        move |next| {
            Edit::mutate(move |app: &mut AppData| {
                app.handle_event(AppEvent::SetModSourceRectify { id: sid, rectify: next });
            })
        },
    );
    ui.label_at(("inspector_mod_g_lbl", sid), "G", lx + 108.0, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::FollowerGain,
            rect: Rect { x: lx + 120.0, y, w: 52.0, h: ROW_H },
            default_plain: 1.0,
            unit: "\u{00d7}",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    app.handle_event(AppEvent::SetModSourceGain { id: sid, gain: v as f32 });
                })
            },
        },
    );
    let band_on = f.band_filter.is_some();
    ui.toggle_button_at(
        ("inspector_mod_band", sid),
        "Band",
        Rect { x: lx + 178.0, y, w: 44.0, h: ROW_H },
        band_on,
        &toggle_style,
        move |next| {
            Edit::mutate(move |app: &mut AppData| {
                let band = next.then_some(MOD_BAND_DEFAULT);
                app.handle_event(AppEvent::SetModSourceBand { id: sid, band });
            })
        },
    );
    y += ROW_PITCH;

    // --- row 3: 帯域の cutoff (ON のときだけ) ---
    //
    // OFF のとき行ごと畳む。 灰色の触れない欄を出しておくより、 「無い = 全帯域」 が
    // そのまま見えるほうが読みやすい (行を増やしすぎない)。
    let Some(band) = f.band_filter else {
        return (y, drag);
    };
    ui.label_at(("inspector_mod_hp_lbl", sid), "HP", lx, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::FollowerHpHz,
            rect: Rect { x: lx + 18.0, y, w: 64.0, h: ROW_H },
            default_plain: f64::from(MOD_BAND_DEFAULT.hp_hz),
            unit: "Hz",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    let next = BandFilter { hp_hz: v as f32, lp_hz: band.lp_hz };
                    app.handle_event(AppEvent::SetModSourceBand { id: sid, band: Some(next) });
                })
            },
        },
    );
    ui.label_at(("inspector_mod_lp_lbl", sid), "LP", lx + 90.0, y + 4.0, 10.0, p.text);
    drag |= mod_param_field(
        ui,
        cx,
        ModParamField {
            sid,
            param: ModParam::FollowerLpHz,
            rect: Rect { x: lx + 108.0, y, w: 64.0, h: ROW_H },
            default_plain: f64::from(MOD_BAND_DEFAULT.lp_hz),
            unit: "Hz",
            on_change: &move |v| {
                Edit::mutate(move |app: &mut AppData| {
                    let next = BandFilter { hp_hz: band.hp_hz, lp_hz: v as f32 };
                    app.handle_event(AppEvent::SetModSourceBand { id: sid, band: Some(next) });
                })
            },
        },
    );
    (y + ROW_PITCH, drag)
}

#[cfg(test)]
mod tests {
    use super::{ModBodyCtx, generator_preview, generator_shape, series_value_at};
    use crate::app::{AppEvent, ModSourceEdit, ModSourceKindTag};
    use common::model::{LfoConfig, LfoShape, ModRate, ModRateMode, ModSourceKind, RetriggerMode};
    use daw_ui_renderer::Rect;

    /// r.md #116: Fade In / Delay を付けても、 プレビューは包絡が終わった後の定常 1 周期を
    /// 描く (Free では拍が進まないので 1 周期目を描くと包絡 0 = 開始値の直線になっていた)。
    #[test]
    fn preview_draws_the_settled_cycle_past_delay_and_fade() {
        let lfo = |mode: ModRateMode, retrigger: RetriggerMode| {
            ModSourceKind::Lfo(LfoConfig {
                shape: LfoShape::Sine,
                rate: ModRate { mode, hz: 6.88, ..ModRate::default() },
                retrigger,
                delay_beats: 1.0,
                fade_in_beats: 6.54,
                ..LfoConfig::default()
            })
        };
        for (mode, retrig) in [
            (ModRateMode::Free, RetriggerMode::FreeRun),
            (ModRateMode::Free, RetriggerMode::Note),
            (ModRateMode::Sync, RetriggerMode::FreeRun),
            (ModRateMode::Sync, RetriggerMode::Note),
        ] {
            let (pts, _) = generator_shape(&lfo(mode, retrig), 64, 0.0);
            let (lo, hi) = pts.iter().fold((1.0f32, 0.0f32), |(lo, hi), &(_, v)| (lo.min(v), hi.max(v)));
            assert!(hi - lo > 0.9, "{mode:?}/{retrig:?}: 直線になっている lo={lo} hi={hi}");
            assert!((pts[0].1 - 0.5).abs() < 0.05, "{mode:?}/{retrig:?}: 位相が保たれていない {}", pts[0].1);
        }
    }

    /// カーソルの点 (いま出ている値) は、線か、包絡で縮んだ薄い線の上に乗る。1 周ごとに形が違う Jitter でも、包絡の開く前の
    /// 値が波形の頭と違う形でも。
    #[test]
    fn the_cursor_sits_on_a_drawn_line() {
        use ModSourceEdit as E;
        let cases: [(&str, &[E]); 4] = [
            ("素の LFO", &[]),
            ("Jitter", &[E::LfoJitter(0.8)]),
            ("Fade In", &[E::LfoFadeIn(8.0)]),
            ("Smooth + Fade In", &[E::LfoShape(LfoShape::Square), E::LfoSmooth(0.7), E::LfoFadeIn(8.0)]),
        ];
        for (case, edits) in cases {
            let mut app = crate::test_support::headless_app();
            app.select_track(app.cur.song_doc.song().tracks[0].id);
            app.handle_event(AppEvent::AddModSource { kind: ModSourceKindTag::Lfo });
            let id = app.mod_source_display()[0].id;
            for edit in edits {
                app.handle_event(AppEvent::EditModSource { id, edit: edit.clone() });
            }
            let src = &app.mod_source_display()[0];
            let plan = common::mod_graph::build_plan(app.cur.song_doc.song(), 0, |_| 0.0);
            for i in 0..40_u32 {
                let beat = 0.13 + f64::from(i) * 0.37;
                let cx = ModBodyCtx {
                    app: &app,
                    editor: super::super::mod_editor_style(&app.theme),
                    area: Rect { x: 0.0, y: 0.0, w: 280.0, h: 400.0 },
                    pad: 12.0,
                    lx: 12.0,
                    row_w: 256.0,
                    beat,
                    secs: app.song_beat_to_seconds(beat),
                    plan: &plan,
                    live: app.live_param_scope(),
                };
                let (line, faint, cursors) = generator_preview(&cx, src);
                let &[(x, value)] = &cursors[..] else { panic!("{case}: 点は 1 つ: {cursors:?}") };
                let near = faint.last().unwrap_or(&line);
                assert!((series_value_at(near, x) - value).abs() < 0.05, "{case} {beat} 拍: 線 {} 点 {value}", series_value_at(near, x));
            }
        }
    }

    /// 起点が Note の MSEG / Steps のカーソルは、鳴っているノートごとに、レーンで描いた速さで進む (音と同じ)。
    #[test]
    fn note_cursors_run_at_the_speed_drawn_on_the_lane() {
        use common::model::{AutomationLane, AutomationTarget, ModParam, StepsConfig};
        let mut app = crate::test_support::headless_app();
        let track = app.cur.song_doc.song().tracks[0].id;
        app.select_track(track);
        app.handle_event(AppEvent::AddModSource { kind: ModSourceKindTag::Steps });
        let id = app.mod_source_display()[0].id;
        app.edit_song(|song| {
            let rate = ModRate { mode: ModRateMode::Free, hz: 1.0, ..ModRate::default() };
            song.mod_sources[0].kind = ModSourceKind::Steps(StepsConfig { rate, retrigger: RetriggerMode::Note, ..StepsConfig::default() });
            song.push_lane(track, AutomationLane::new(AutomationTarget::ModSourceParam { source_id: id, param: ModParam::Rate }, 3.0));
        });
        for on_secs in [0.5, 1.25] {
            let voice = common::audio_bridge::VoiceSnapshot { on_secs, on_beat: on_secs * 2.0, off_secs: None };
            app.cur.transport.live.track_voices.push((track, voice));
        }
        let plan = common::mod_graph::build_plan(app.cur.song_doc.song(), 0, |_| 0.0);
        let cx = ModBodyCtx {
            app: &app,
            editor: super::super::mod_editor_style(&app.theme),
            area: Rect { x: 0.0, y: 0.0, w: 280.0, h: 400.0 },
            pad: 12.0,
            lx: 12.0,
            row_w: 256.0,
            beat: 4.0,
            secs: 2.0,
            plan: &plan,
            live: app.live_param_scope(),
        };
        let cycles = super::source_cycles(&cx, &app.mod_source_display()[0]);
        assert_eq!(cycles.len(), 2);
        for (got, want) in cycles.iter().zip([4.5, 2.25]) {
            assert!((got - want).abs() < 1e-6, "{cycles:?}");
        }
    }
}
