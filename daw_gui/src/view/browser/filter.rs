//! 検索欄の下の 1 行: 種類・形・BPM・キーでの絞り込みと、並び順。いつも同じ所に出す (絞っても一覧が動かない)。

use daw_ui_core::Ui;
use daw_ui_renderer::Rect;

use super::{PAD, send};
use crate::app::AppData;
use crate::event_browser::BrowserEvent as Ev;
use crate::sample_facts::{Order, Shape, Tag};
use crate::state::browser::{Filter, KeyChoice, TempoChoice};

pub(super) const H: f32 = 26.0;
const FONT: f32 = 10.5;
const GAP: f32 = 3.0;
const BUTTON_W: f32 = 20.0;

const TEMPOS: [(&str, TempoChoice); 7] = [
    ("曲に近い", TempoChoice::Song),
    ("〜90", TempoChoice::Between(0.0, 90.0)),
    ("90〜110", TempoChoice::Between(90.0, 110.0)),
    ("110〜125", TempoChoice::Between(110.0, 125.0)),
    ("125〜135", TempoChoice::Between(125.0, 135.0)),
    ("135〜150", TempoChoice::Between(135.0, 150.0)),
    ("150〜", TempoChoice::Between(150.0, f32::INFINITY)),
];

/// 絞り込みの行の中の配置。
pub struct FilterLayout {
    /// 種類 / 形 / BPM / キー / 並び順。
    pub boxes: [Rect; 5],
    pub shuffle: Rect,
    /// 絞り込みを全部外す (絞っているときだけ)。
    pub clear: Rect,
}

#[must_use]
pub fn layout(rect: Rect) -> FilterLayout {
    const SHARES: [f32; 5] = [1.15, 0.85, 0.85, 0.85, 1.2];
    let h = rect.h - 4.0;
    let clear = Rect { x: rect.x + rect.w - PAD - BUTTON_W, w: BUTTON_W, h, ..rect };
    let shuffle = Rect { x: clear.x - GAP - BUTTON_W, ..clear };
    let mut x = rect.x + PAD;
    let unit = (shuffle.x - x - GAP * 5.0) / SHARES.iter().sum::<f32>();
    let boxes = SHARES.map(|share| {
        let at = Rect { x, y: rect.y, w: (unit * share).floor().max(1.0), h };
        x += at.w + GAP;
        at
    });
    FilterLayout { boxes, shuffle, clear }
}

pub(super) fn draw(app: &AppData, ui: &mut Ui<'_, AppData>, rect: Rect) {
    let (b, p) = (&app.ui_ephemeral.browser, &app.theme.core);
    let (f, l) = (b.filter, layout(rect));
    let pick = |ui: &mut Ui<'_, AppData>, n: usize, items: &[&str], now: usize, hint: &'static str| {
        let at = l.boxes[n];
        let picked = ui.dropdown_with_font(("browser_filter", n), at, items, now, FONT);
        if n < 4 && now > 0 {
            ui.panel(("browser_filter_on", n), Rect { x: at.x + 2.0, y: at.y + at.h - 2.0, w: at.w - 4.0, h: 2.0 }, p.accent, 1.0);
        }
        crate::view::hint::show(ui, at, hint);
        picked
    };
    let place = |found: Option<usize>| found.map_or(0, |i| i + 1);

    let tags: Vec<&str> = std::iter::once("種類").chain(Tag::ALL.iter().map(|t| t.label())).collect();
    let now = place(f.tag.and_then(|t| Tag::ALL.iter().position(|x| *x == t)));
    if let Some(i) = pick(ui, 0, &tags, now, "音の種類で絞る (いちばん上で解除)") {
        send(ui, Ev::SetFilter(Filter { tag: i.checked_sub(1).map(|i| Tag::ALL[i]), ..f }));
    }
    let shapes = [Shape::Loop, Shape::OneShot];
    let now = place(shapes.iter().position(|s| f.shape == Some(*s)));
    if let Some(i) = pick(ui, 1, &["形", shapes[0].label(), shapes[1].label()], now, "ループか単発かで絞る (いちばん上で解除)") {
        send(ui, Ev::SetFilter(Filter { shape: i.checked_sub(1).map(|i| shapes[i]), ..f }));
    }
    let tempos: Vec<&str> = std::iter::once("BPM").chain(TEMPOS.iter().map(|t| t.0)).collect();
    let now = place(f.tempo.and_then(|t| TEMPOS.iter().position(|x| x.1 == t)));
    if let Some(i) = pick(ui, 2, &tempos, now, "テンポで絞る。「曲に近い」は倍と半分も含む (いちばん上で解除)") {
        send(ui, Ev::SetFilter(Filter { tempo: i.checked_sub(1).map(|i| TEMPOS[i].1), ..f }));
    }
    let keys: Vec<&str> = ["キー", "曲に合う"].into_iter().chain((0..12).map(common::scale::pitch_class_name)).collect();
    let now = match f.key {
        None => 0,
        Some(KeyChoice::Song) => 1,
        Some(KeyChoice::Tonic(t)) => usize::from(t) + 2,
    };
    if let Some(i) = pick(ui, 3, &keys, now, "キーで絞る。「曲に合う」は平行調も含む (いちばん上で解除)") {
        let key = match i {
            0 => None,
            1 => Some(KeyChoice::Song),
            _ => Some(KeyChoice::Tonic(i as u8 - 2)),
        };
        send(ui, Ev::SetFilter(Filter { key, ..f }));
    }
    let now = match b.order {
        Order::Best => 0,
        Order::Name => 1,
        Order::Bpm => 2,
        Order::Length => 3,
        Order::Random(_) => 4,
    };
    if let Some(i) = pick(ui, 4, &["合う順", "名前", "BPM", "長さ", "ランダム"], now, "並び順。「合う順」は検索によく当たった順") {
        send(ui, [Ev::SetOrder(Order::Best), Ev::SetOrder(Order::Name), Ev::SetOrder(Order::Bpm), Ev::SetOrder(Order::Length), Ev::Shuffle][i].clone());
    }

    if ui.button_at_clicked_sized("browser_shuffle", "", l.shuffle, FONT) {
        send(ui, Ev::Shuffle);
    }
    draw_dice(ui, l.shuffle, if matches!(b.order, Order::Random(_)) { p.accent_line_on(p.control) } else { p.text });
    crate::view::hint::show(ui, l.shuffle, "ばらばらに並べ直す (押すたびに違う並び)");
    if f != Filter::default() {
        if ui.button_at_clicked_sized("browser_filter_clear", "×", l.clear, 13.0) {
            send(ui, Ev::SetFilter(Filter::default()));
        }
        crate::view::hint::show(ui, l.clear, "絞り込みを全部外す  [Esc]");
    }
}

/// さいころの 5 の目。
fn draw_dice(ui: &mut Ui<'_, AppData>, button: Rect, ink: daw_ui_renderer::Color) {
    let (cx, cy) = (button.x + button.w * 0.5, button.y + button.h * 0.5);
    for (n, (dx, dy)) in [(-1.0, -1.0), (1.0, -1.0), (0.0, 0.0), (-1.0, 1.0), (1.0, 1.0)].into_iter().enumerate() {
        let (x, y) = (cx + dx * 4.0 - 1.25, cy + dy * 4.0 - 1.25);
        ui.panel(("browser_dice", n), Rect { x, y, w: 2.5, h: 2.5 }, ink, 1.25);
    }
}
