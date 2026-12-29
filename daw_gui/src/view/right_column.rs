//! 右カラム (インスペクタとマスターパネルの間) を、上から **アレンジ / Mixer / エディタ** の段に分ける。
//! 開閉と高さは `ProjectView::panels` (`common::model::PanelLayout`)、開閉の操作は `handler::panels`。
//!
//! - Mixer とエディタは独立に開閉する (Bitwig / Live と同じく、クリップを開いても Mixer は残る)。
//! - 段の高さは右カラムに対する割合で持ち、アレンジは残りを使う。高さが足りないときは **エディタが先に取り**、
//!   アレンジが最小まで縮んでから Mixer が縮む (エディタを開いても、アレンジに縮む余地がある間は Mixer の
//!   フェーダーは動かない)。
//! - Mixer の EQ / Comp の帯・Sends の行・クリップの格子を開いたぶんは、Mixer の段を上へ伸ばして足す
//!   (`mixer_strips::extra_head_height`。同じ条件でフェーダー / メーターの位置と長さは開閉で変わらない)。
//! - 境目のドラッグ: アレンジの下の境目はアレンジとその下の段 (Mixer があれば Mixer) で高さを分け合い、
//!   アレンジの最小の高さの半分より上まで引くと **アレンジを畳む** (ランチャー帯の境目を端まで引くのと同じ
//!   作法。最小までの間はアレンジを最小で止める)。畳んでいる間も境目は右カラムの上端に残り、引き下ろせば戻る。
//!   Mixer とエディタの境目は 2 つで分け合う (アレンジは動かない)。高さは掴んだときの段から解くので、畳むまで
//!   引いても覚えている高さは変わらない。
//! - アレンジを畳んでいる間、アレンジにしか出ないもの (範囲 / クリップ / セクション / コードの選択、クリップ名の
//!   改名) はキーの宛先にしない (`AppData::edit_surface` / root の F2)。

use common::model::PanelLayout;
use daw_ui_core::{Edit, Orientation, Ui, WidgetId};
use daw_ui_renderer::{Color, Rect, RectCommand};

use crate::app::AppData;

/// 段の境目の太さ (px、`split_view` と同じ)。
const HANDLE_H: f32 = 6.0;
/// 境目の当たり判定を上下に広げる幅 (px、`split_view` と同じ)。
const HANDLE_HIT_PAD: f32 = 4.0;
/// アレンジの最小の高さ (右カラムに対する割合)。これより小さくなるところまで引くと畳む。
const MIN_ARRANGEMENT_FRAC: f32 = 0.15;
/// Mixer / エディタの段の最小の高さ (px)。
const MIN_TIER_H: f32 = 60.0;

/// このフレームの段の rect (閉じている段は高さ 0)。
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Tiers {
    /// 右カラム全体。
    column: Rect,
    pub arrangement: Rect,
    pub mixer: Rect,
    pub editor: Rect,
    /// アレンジとその下の段の境目 (下の段が無ければ `None`)。アレンジを畳んでいるときは右カラムの上端。
    top_handle: Option<Rect>,
    /// Mixer とエディタの境目 (両方開いているときだけ)。
    mid_handle: Option<Rect>,
    /// 境目をドラッグしている (`[上, 中]`、描き分け用)。
    dragging: [bool; 2],
}

/// 段の rect を決める。`mixer_extra` = Mixer の段へ上に足す高さ (px、`mixer_strips::extra_head_height`)。
pub(crate) fn layout(rect: Rect, p: &PanelLayout, mixer_extra: f32) -> Tiers {
    let bottom = Rect { y: rect.y + rect.h, h: 0.0, ..rect };
    let none = Tiers {
        column: rect,
        arrangement: rect,
        mixer: bottom,
        editor: bottom,
        top_handle: None,
        mid_handle: None,
        dragging: [false; 2],
    };
    let h = rect.h.max(0.0);
    let both = p.mixer_open && p.editor_open;
    let usable = h - HANDLE_H * if both { 2.0 } else { 1.0 };
    // 下の段が無い / 境目すら置けないほど低い右カラムは、アレンジだけ (境目を右カラムの外へはみ出させない)。
    if !(p.mixer_open || p.editor_open) || usable <= 0.0 {
        return Tiers { column: rect, ..none };
    }
    let collapsed = p.arrangement_hidden();
    let room = (usable - if collapsed { 0.0 } else { MIN_ARRANGEMENT_FRAC * h }).max(0.0);
    let want_editor = if p.editor_open { p.editor_frac * h } else { 0.0 };
    let want_mixer = if p.mixer_open { p.mixer_frac * h + mixer_extra } else { 0.0 };
    // エディタが先に取る (Mixer は最小の高さだけ残す)。Mixer は残りから。
    let min_mixer = if p.mixer_open { MIN_TIER_H.min(room) } else { 0.0 };
    let mut editor_h = want_editor.min(room - min_mixer).max(0.0);
    let mut mixer_h = want_mixer.min(room - editor_h).max(0.0);
    if collapsed {
        // アレンジのぶんは一番上の段 (Mixer があれば Mixer) が使う。
        let spare = (usable - mixer_h - editor_h).max(0.0);
        if p.mixer_open {
            mixer_h += spare;
        } else {
            editor_h += spare;
        }
    }
    let arrangement_h = (usable - mixer_h - editor_h).max(0.0);
    let mut y = rect.y;
    let mut take = |len: f32| {
        let r = Rect { y, h: len, ..rect };
        y += len;
        r
    };
    let arrangement = take(arrangement_h);
    let top_handle = Some(take(HANDLE_H));
    let mixer = if p.mixer_open { take(mixer_h) } else { bottom };
    let mid_handle = both.then(|| take(HANDLE_H));
    let editor = if p.editor_open { take(editor_h) } else { bottom };
    Tiers { column: rect, arrangement, mixer, editor, top_handle, mid_handle, dragging: [false; 2] }
}

/// 境目のドラッグを取り、このフレームに描く段を返す。**段の中身より先に呼ぶ** (`split_view` と同じ順 — 境目の
/// press を中身の widget に先に取らせない)。ドラッグ中は掴んだ位置から解いた段で描く (Edit の適用を待つ
/// 1 フレームの遅れを見せない)。境目そのものは中身の後に [`draw_handles`] で描く。
pub(crate) fn begin(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) -> Tiers {
    let p = app.cur.view.look.panels;
    let extra = if p.mixer_open { crate::view::mixer_strips::extra_head_height(app) } else { 0.0 };
    let tiers = layout(rect, &p, extra);
    let origin_id = WidgetId::ROOT.child(b"right_column_drag_origin");
    let origin = ui.widget_state::<DragOrigin>(origin_id).0;
    let mut next = p;
    let mut dragging = [false; 2];
    let mut started = None;
    for (i, handle) in [tiers.top_handle, tiers.mid_handle].into_iter().enumerate() {
        // 境目が無いフレームも (空の rect で) 呼ぶ — ドラッグの途中で段が閉じて境目が消えても離しを見て掴みを
        // 終える。呼ばないと掴みが残り、次に境目が出たとき押していないのに付いてくる。
        let hit = handle.map_or(Rect { x: 0.0, y: 0.0, w: 0.0, h: 0.0 }, |h| hit_rect(h, rect));
        let drag = ui.resize_handle(HANDLE_IDS[i], hit, Orientation::Vertical);
        // 当たり判定は隣の段に少し食い込む。境目のダブルクリックを、下にあるセルに渡さない。
        let _ = ui.take_double_click_in_rect(hit);
        let Some(d) = drag else {
            continue;
        };
        let Some(handle) = handle.filter(|_| !d.released) else {
            continue;
        };
        dragging[i] = true;
        // 段の高さは **掴んだときの段** から解く (同じドラッグの途中で書き換わった値から解くと、畳むまで引いた
        // ときに覚える高さが「最後に引いた位置」になる)。動かさずに押しただけなら何も変えない。
        let start = origin.unwrap_or(DragStart { panels: p, handle_top: handle.y, pad: handle.y - hit.y });
        started = Some(start);
        // `handle_origin` は掴んだときの当たり判定の上端に付いて動く。境目の上端はそこから掴んだときの距離だけ下
        // (畳んでいる間の当たり判定は右カラムの上端で切るので、今フレームの距離とは限らない)。
        let handle_top = d.handle_origin.1 + start.pad;
        next = if (handle_top - start.handle_top).abs() < 0.5 {
            start.panels
        } else if i == 0 {
            drag_top(rect, start.panels, extra, handle_top)
        } else {
            drag_mid(rect, start.panels, extra, handle_top)
        };
    }
    ui.widget_state::<DragOrigin>(origin_id).0 = started;
    let tiers = if next == p {
        tiers
    } else {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.cur.view.look.panels = next));
        layout(rect, &next, extra)
    };
    Tiers { dragging, ..tiers }
}

/// 境目の `resize_handle` の id (`[上, 中]`)。
const HANDLE_IDS: [&str; 2] = ["right_column_top", "right_column_mid"];

/// 境目を掴んだときの段と境目の上端 (ドラッグの間だけ持つ)。
#[derive(Default)]
struct DragOrigin(Option<DragStart>);

#[derive(Debug, Clone, Copy)]
struct DragStart {
    panels: PanelLayout,
    handle_top: f32,
    /// 掴んだときの当たり判定の上端から境目の上端までの距離。
    pad: f32,
}

/// アレンジの下の境目の上端を `handle_top` へ動かしたときの段 (`start` = 掴んだときの段)。アレンジの最小の高さの
/// 半分より上まで引いたら畳む (高さの記憶は掴んだときのまま — 戻したとき元の高さで開く)。最小までの間はアレンジを
/// 最小で止める (最小のときに少しぶれただけで畳まない)。それ以外は境目の下の段 (Mixer があれば Mixer) が伸び
/// 縮みし、もう一方の段 (エディタ) の高さは変えない。
fn drag_top(rect: Rect, start: PanelLayout, extra: f32, handle_top: f32) -> PanelLayout {
    let h = rect.h.max(1.0);
    let min_arrangement = MIN_ARRANGEMENT_FRAC * h;
    let arrangement_h = handle_top - rect.y;
    if arrangement_h < min_arrangement * 0.5 {
        return PanelLayout { arrangement_collapsed: true, ..start };
    }
    let shown = PanelLayout { arrangement_collapsed: false, ..start };
    let both = start.mixer_open && start.editor_open;
    // 動かない方の段 (Mixer の下のエディタ) の高さは、畳んでいない配置での高さ。
    let other_h = if both { layout(rect, &shown, extra).editor.h } else { 0.0 };
    let usable = h - HANDLE_H * if both { 2.0 } else { 1.0 };
    let below_h = (usable - arrangement_h.max(min_arrangement) - other_h).max(MIN_TIER_H);
    let mut q = shown;
    if start.mixer_open {
        q.mixer_frac = (below_h - extra) / h;
    } else {
        q.editor_frac = below_h / h;
    }
    q.sanitized()
}

/// Mixer とエディタの境目の上端を `handle_top` へ動かしたときの段 (`start` = 掴んだときの段)。2 つで高さを
/// 分け合う (アレンジは動かない)。アレンジを畳んでいる間は Mixer が残りを全部使うので、エディタの高さだけを覚える。
fn drag_mid(rect: Rect, start: PanelLayout, extra: f32, handle_top: f32) -> PanelLayout {
    let h = rect.h.max(1.0);
    let base = layout(rect, &start, extra);
    let total = base.mixer.h + base.editor.h;
    let min = MIN_TIER_H.min(total * 0.5);
    let mixer_h = (handle_top - base.mixer.y).clamp(min, (total - min).max(min));
    let mut q = PanelLayout { editor_frac: (total - mixer_h) / h, ..start };
    if !start.arrangement_hidden() {
        q.mixer_frac = (mixer_h - extra) / h;
    }
    q.sanitized()
}

/// 境目の当たり判定 (上下に広げる。右カラムの上端より上 = トランスポートには食い込ませない)。
fn hit_rect(handle: Rect, column: Rect) -> Rect {
    let y = (handle.y - HANDLE_HIT_PAD).max(column.y);
    Rect { y, h: handle.y + handle.h + HANDLE_HIT_PAD - y, ..handle }
}

/// 段の境目を描く (段の中身の後 = 上に重ねる。`split_view` の handle と同じ見た目: 掴んでいる間 / hover で色を変える)。
pub(crate) fn draw_handles(ui: &mut Ui<'_, AppData>, tiers: &Tiers) {
    for (handle, dragging) in [(tiers.top_handle, tiers.dragging[0]), (tiers.mid_handle, tiers.dragging[1])] {
        let Some(handle) = handle else { continue };
        let hover = ui.hovers(hit_rect(handle, tiers.column));
        let p = ui.palette();
        let fill = if dragging {
            p.border_focus
        } else if hover {
            p.border_hover
        } else {
            p.border
        };
        ui.push_rect(RectCommand {
            rect: handle,
            fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [1.0; 4],
            clip_rect: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::EditorTab;

    const COL: Rect = Rect { x: 0.0, y: 100.0, w: 800.0, h: 1000.0 };

    fn panels(mixer: bool, editor: bool) -> PanelLayout {
        PanelLayout {
            mixer_open: mixer,
            editor_open: editor,
            editor_tab: EditorTab::Clip,
            arrangement_collapsed: false,
            mixer_frac: 0.3,
            editor_frac: 0.4,
        }
    }

    /// 段は上から アレンジ / 境目 / Mixer / 境目 / エディタ の順に隙間なく並び、右カラムをちょうど埋める。
    fn assert_stacked(t: &Tiers) {
        let mut y = COL.y;
        for r in [Some(t.arrangement), t.top_handle, (t.mixer.h > 0.0).then_some(t.mixer), t.mid_handle, (t.editor.h > 0.0).then_some(t.editor)]
            .into_iter()
            .flatten()
        {
            assert!((r.y - y).abs() < 1e-3, "{t:?}");
            y += r.h;
        }
        assert!((y - (COL.y + COL.h)).abs() < 1e-3, "右カラムを埋める: {t:?}");
    }

    /// エディタを開くと、Mixer の高さはそのままでアレンジが縮む。
    #[test]
    fn opening_the_editor_shrinks_the_arrangement_not_the_mixer() {
        let mixer_only = layout(COL, &panels(true, false), 0.0);
        let both = layout(COL, &panels(true, true), 0.0);
        assert_stacked(&mixer_only);
        assert_stacked(&both);
        assert!((both.mixer.h - mixer_only.mixer.h).abs() < 1e-3, "Mixer の高さは変わらない");
        assert!((both.editor.h - 400.0).abs() < 1e-3);
        assert!(both.arrangement.h < mixer_only.arrangement.h);
        assert!(both.mixer.y > both.arrangement.y && both.editor.y > both.mixer.y, "上から アレンジ / Mixer / エディタ");
    }

    /// 高さが足りないときはアレンジが最小まで縮み、そこから先は Mixer が縮む (エディタは欲しい高さを取る)。
    #[test]
    fn when_short_the_mixer_gives_way_after_the_arrangement() {
        let p = PanelLayout { mixer_frac: 0.5, editor_frac: 0.4, ..panels(true, true) };
        let t = layout(COL, &p, 0.0);
        assert_stacked(&t);
        assert!((t.arrangement.h - MIN_ARRANGEMENT_FRAC * COL.h).abs() < 1e-3, "アレンジは最小: {t:?}");
        assert!((t.editor.h - 400.0).abs() < 1e-3, "エディタは欲しい高さ");
        assert!(t.mixer.h < 500.0, "Mixer が縮む");
    }

    /// 畳むとアレンジは高さ 0 で、境目は右カラムの上端に残る。下の段が無ければ畳めない。
    #[test]
    fn collapsing_hides_the_arrangement_and_keeps_the_handle_on_top() {
        let t = layout(COL, &PanelLayout { arrangement_collapsed: true, ..panels(true, true) }, 0.0);
        assert_stacked(&t);
        assert!(t.arrangement.h.abs() < 1e-3);
        assert!((t.top_handle.unwrap().y - COL.y).abs() < 1e-3);
        let none = layout(COL, &PanelLayout { arrangement_collapsed: true, ..panels(false, false) }, 0.0);
        assert_eq!(none.arrangement, COL, "下の段が無ければアレンジが全高");
    }

    /// アレンジの下の境目を最小の半分より上まで引くと畳み、高さの記憶は掴んだときのまま。最小までの間はアレンジを
    /// 最小で止める。下へ動かすと境目の下の段 (Mixer) が縮み、エディタは変えない。
    #[test]
    fn dragging_the_top_handle_to_the_top_collapses() {
        let p = panels(true, true);
        let t = layout(COL, &p, 0.0);
        let up = drag_top(COL, p, 0.0, COL.y + 20.0);
        assert!(up.arrangement_collapsed);
        assert_eq!((up.mixer_frac, up.editor_frac), (p.mixer_frac, p.editor_frac), "記憶は変えない");
        let near_min = drag_top(COL, p, 0.0, COL.y + MIN_ARRANGEMENT_FRAC * COL.h * 0.7);
        assert!(!near_min.arrangement_collapsed, "最小の半分までは畳まない");
        let held = layout(COL, &near_min, 0.0);
        assert!((held.arrangement.h - MIN_ARRANGEMENT_FRAC * COL.h).abs() < 1e-2, "アレンジは最小で止まる: {held:?}");
        let handle = t.top_handle.unwrap();
        let down = drag_top(COL, p, 0.0, handle.y + 50.0);
        assert!(!down.arrangement_collapsed);
        assert!((down.mixer_frac - (p.mixer_frac - 0.05)).abs() < 1e-4, "Mixer が 50px 縮む: {down:?}");
        assert!((down.editor_frac - p.editor_frac).abs() < 1e-6, "エディタは変えない");
    }

    /// 畳んだ状態から境目を引き下ろすと、引いた位置までアレンジが戻る。
    #[test]
    fn dragging_down_from_collapsed_restores_the_arrangement() {
        let p = PanelLayout { arrangement_collapsed: true, ..panels(true, true) };
        let next = drag_top(COL, p, 0.0, COL.y + 300.0);
        assert!(!next.arrangement_collapsed);
        let t = layout(COL, &next, 0.0);
        assert_stacked(&t);
        assert!((t.arrangement.h - 300.0).abs() < 1e-2, "{t:?}");
        assert!((t.editor.h - 400.0).abs() < 1e-2, "エディタは変えない");
    }

    /// エディタだけ開いているときは、アレンジの下の境目でエディタが伸び縮みする。
    #[test]
    fn editor_only_shares_with_the_arrangement() {
        let p = panels(false, true);
        let t = layout(COL, &p, 0.0);
        assert_stacked(&t);
        assert!(t.mid_handle.is_none() && t.mixer.h.abs() < 1e-3);
        let next = drag_top(COL, p, 0.0, t.top_handle.unwrap().y - 100.0);
        assert!((layout(COL, &next, 0.0).editor.h - 500.0).abs() < 1e-2);
    }

    /// 境目すら置けないほど低い右カラムはアレンジだけ (境目を右カラムの外へはみ出させない)。
    #[test]
    fn a_tiny_column_shows_only_the_arrangement() {
        let tiny = Rect { h: 8.0, ..COL };
        let t = layout(tiny, &panels(true, true), 0.0);
        assert_eq!(t.arrangement, tiny);
        assert!(t.top_handle.is_none() && t.mid_handle.is_none());
    }

    /// 畳んでいる間の Mixer とエディタの境目はエディタの高さだけを覚える (Mixer は残りを全部使うので、その高さを
    /// 覚えると戻したときにアレンジが最小まで潰れる)。
    #[test]
    fn dragging_the_mid_handle_while_collapsed_keeps_the_mixer_height() {
        let p = PanelLayout { arrangement_collapsed: true, ..panels(true, true) };
        let t = layout(COL, &p, 0.0);
        let next = drag_mid(COL, p, 0.0, t.mid_handle.unwrap().y + 40.0);
        assert!((next.mixer_frac - p.mixer_frac).abs() < 1e-6);
        assert!((next.editor_frac - (p.editor_frac - 0.04)).abs() < 1e-4, "{next:?}");
    }

    /// Mixer とエディタの境目は 2 つで分け合い、アレンジは動かない。
    #[test]
    fn dragging_the_mid_handle_keeps_the_arrangement() {
        let p = panels(true, true);
        let t = layout(COL, &p, 0.0);
        let handle = t.mid_handle.unwrap();
        let next = drag_mid(COL, p, 0.0, handle.y - 40.0);
        let moved = layout(COL, &next, 0.0);
        assert_stacked(&moved);
        assert!((moved.arrangement.h - t.arrangement.h).abs() < 1e-3, "アレンジは動かない");
        assert!((moved.mixer.h - (t.mixer.h - 40.0)).abs() < 1e-3);
        assert!((moved.editor.h - (t.editor.h + 40.0)).abs() < 1e-3);
    }

    /// Mixer に上へ足す高さ (EQ / Comp 等) はアレンジから取り、エディタの高さは変えない。
    #[test]
    fn mixer_extra_grows_the_mixer_upward() {
        let p = panels(true, true);
        let plain = layout(COL, &p, 0.0);
        let grown = layout(COL, &p, 80.0);
        assert_stacked(&grown);
        assert!((grown.mixer.h - (plain.mixer.h + 80.0)).abs() < 1e-3);
        assert!((grown.editor.h - plain.editor.h).abs() < 1e-3);
        assert!(((grown.mixer.y + grown.mixer.h) - (plain.mixer.y + plain.mixer.h)).abs() < 1e-3, "Mixer の下端は動かない");
    }
}
