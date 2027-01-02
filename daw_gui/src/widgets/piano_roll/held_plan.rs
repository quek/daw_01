//! 掴んでいる (描いている) 間の、いま離したときの結果 (`docs/plan_note_ownership.md` §4「掴んでいる間」)。
//!
//! 計画は確定と同じ [`AppData::plan_on_roll`] で、絵・試し鳴らしがこの 1 つを見る。吸着があるので、作り直すのは
//! 行き先が変わったフレームだけ。曲か出ているクリップが変わると捨てる ([`drop_outdated_drags`])。

use super::draw::{clip_to, draw_placed_note};
use super::faint::span_rect;
use super::*;
use daw_ui_core::widgets::heavy::HeavyCtx;
use crate::app::{AppData, NotePlacement};
use crate::handler::note_place::BLOCKED;
use crate::view::value_chip;
use common::model::{NoteLanding, NoteOutcome, NoteShape};

#[derive(Debug)]
pub(super) struct HeldPlan {
    asked: NotePlacement,
    /// 置いた後の姿。`None` = 置けない。
    pub(super) landing: Option<Arc<NoteLanding>>,
    /// 置いたノート (同じ中身を見せる、開いているほかのクリップの分も)。
    placed: Vec<Note>,
    /// `placed` が、同じ中身を見せる開いていないクリップでも動く分。この画面の時間軸に居ないクリップの分は除いてある。
    closed: Vec<Note>,
    /// 画面に描く、そのほかの結果 (除き方は同じ)。
    outcome: NoteOutcome,
    /// 元と違う落ち先のクリップの、置いた後の窓。
    homes: Vec<(f64, f64)>,
    /// カーソルのそばの札。元のクリップの中で済み、ほかに何も変わらなければ `None`。
    label: Option<String>,
}

/// `asked` をいま離したときの結果。`None` = 何も置かない。
pub(super) fn plan(
    app: &AppData,
    ui: &mut Ui<'_, AppData>,
    wid: WidgetId,
    shown: &[ClipKey],
    asked: Option<NotePlacement>,
) -> Option<Arc<HeldPlan>> {
    let state: &mut PianoRollState = ui.widget_state(wid);
    if state.held.as_ref().map(|h| &h.asked) != asked.as_ref() {
        state.held = asked.map(|asked| Arc::new(HeldPlan::new(app, shown, asked)));
    }
    state.held.clone()
}

impl HeldPlan {
    fn new(app: &AppData, shown: &[ClipKey], asked: NotePlacement) -> Self {
        let song = app.cur.song_doc.song();
        let Ok(landing) = app.plan_on_roll(&asked) else {
            let label = Some(BLOCKED.to_string());
            return Self { asked, landing: None, placed: Vec::new(), closed: Vec::new(), outcome: NoteOutcome::default(), homes: Vec::new(), label };
        };
        let mut outcome = song.note_outcome(&landing);
        // 別のクリップのものになるノートの `(元, 先)`。描くノートの元は、描く先のクリップ。
        let drawn = asked.wants.first().map(common::model::NoteWant::from);
        let mut seen = HashSet::new();
        let homes = landing.placed().iter().filter_map(|p| Some((p.from.map(|from| from.clip).or(drawn)?, p.to.clip)));
        let homes: Vec<(ClipKey, ClipKey)> = homes.filter(|(from, to)| from != to && seen.insert(*to)).collect();
        let mut says: Vec<String> = Vec::new();
        if let Some(&(from, home)) = homes.first() {
            let more = if homes.len() > 1 { format!(" ほか {}", homes.len() - 1) } else { String::new() };
            says.push(format!("→ {}{more}", home_name(app, from, home)));
        }
        says.extend(app.describe_outcome(&outcome));
        if outcome.cut > 0 {
            says.push(format!("切れる / 消えるノート {}", outcome.cut));
        }
        let window = |key: &ClipKey| {
            let grown = outcome.grown.iter().find(|(k, ..)| k == key).map(|(.., now)| *now);
            grown.or_else(|| song.clip_by_key(*key).map(common::model::Clip::song_window))
        };
        let homes = homes.iter().filter_map(|(_, to)| window(to)).collect();
        // 同じ中身を見せるクリップは、別のトラックにもランチャーにも居る。この画面の時間軸に並ぶものだけを描く。
        let on_axis = |key: ClipKey| {
            let beside = || shown.iter().any(|s| s.track_id == key.track_id && !song.is_session_clip(*s));
            shown.contains(&key) || !song.is_session_clip(key) && beside()
        };
        for notes in [&mut outcome.copies, &mut outcome.lost, &mut outcome.appeared, &mut outcome.silenced] {
            notes.retain(|n| on_axis(n.key.clip));
        }
        let label = (!says.is_empty()).then(|| says.join("・"));
        let (open, closed): (Vec<&NoteShape>, Vec<&NoteShape>) = outcome.copies.iter().partition(|n| shown.contains(&n.key.clip));
        let placed = open.into_iter().chain(&outcome.placed).map(|n| placed_note(song, n)).collect();
        let closed = closed.into_iter().map(|n| placed_note(song, n)).collect();
        Self { asked, landing: Some(Arc::new(landing)), placed, closed, outcome, homes, label }
    }

    /// 置いたノート ([`HeldNotes`]) のほかに変わること (落ち先・伸びる所・切れる / 鳴り出す / 鳴らなくなるノート)。
    pub(super) fn draw<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        view: PianoRollView,
        grid: Rect,
        style: &PianoRollStyle,
    ) {
        let p = hctx.palette();
        let accent = p.accent_line_on(style.bg);
        let mut band = |span: (f64, f64), alpha: f32| {
            if let Some(r) = clip_to(span_rect(span, view, grid), grid) {
                hctx.push_rect(note_rect_command(r, accent.with_alpha(alpha), 0.0));
            }
        };
        for &home in &self.homes {
            band(home, 0.10);
        }
        let px = view.len_beats / f64::from(grid.w.max(1.0));
        for &(_, was, now) in &self.outcome.grown {
            // 伸びる所と、伸びた後の端の線。
            for (part, edge) in [((now.0, was.0), now.0), ((was.1, now.1), now.1 - 2.0 * px)] {
                if part.1 - part.0 > common::model::BEAT_EPS {
                    band(part, 0.18);
                    band((edge, edge + 2.0 * px), 0.95);
                }
            }
        }
        // 下のノートの色は選べないので、地の色で消してから印を描く。鳴る所だけ: 尻の所には、隣のクリップのノートが居る
        // ことがある。
        let mut mark = |n: &NoteShape, border: Color, fill: Option<Color>| {
            let r = note_geometry_to_rect(n.start, n.sounding.unwrap_or(n.len), n.pitch, view, grid);
            let r = clip_to(r, grid)?;
            hctx.push_rect(note_rect_command(r, style.bg, style.note_border_radius_px));
            let mut cmd = note_rect_command(r, fill.unwrap_or(Color::TRANSPARENT), style.note_border_radius_px);
            (cmd.border, cmd.border_width) = (border, 1.5);
            hctx.push_rect(cmd);
            Some(r)
        };
        for n in &self.outcome.appeared {
            mark(n, accent, Some(accent.with_alpha(0.30)));
        }
        let (gone, cut) = (p.adapt_on(style.bg, p.text_dim), p.adapt_on(style.bg, p.text_error));
        let silenced: Vec<Rect> = self.outcome.silenced.iter().filter_map(|n| mark(n, gone, None)).collect();
        let lost: Vec<Rect> = self.outcome.lost.iter().filter_map(|n| mark(n, cut, None)).collect();
        for r in silenced {
            hctx.push_rect(note_rect_command(Rect { y: r.y + r.h * 0.5 - 0.5, h: 1.0, ..r }, gone, 0.0));
        }
        for r in lost {
            daw_ui_core::widgets::push_muted_hatch(hctx, r, r, cut, 5.0, 1.0);
        }
    }

    /// カーソルのそばに、結果の札を出す。置いたノートを隠さないよう、カーソルのある行より上に。
    pub(super) fn draw_label(&self, ui: &mut Ui<'_, AppData>, (x, y): (f32, f32), view: PianoRollView, grid: Rect) {
        if let Some(label) = &self.label {
            let row = grid.h / view.pitch_visible.max(1.0);
            value_chip::draw(ui, "pr_held_plan", label, (x, y - row), grid);
        }
    }
}

/// 置いた後の姿 `n` を画面のノートにする。
fn placed_note(song: &common::model::Song, n: &NoteShape) -> Note {
    let sings = song.track_by_id(n.key.clip.track_id).is_some_and(common::model::Track::is_voicevox_vocal);
    Note {
        id: n.key,
        start_beat: n.start,
        len_beats: n.len,
        pitch: n.pitch,
        velocity: n.velocity,
        lyric: None,
        muted: false,
        sounding: n.sounding,
        onset: 0.0,
        feel: n.feel,
        probability: (!sings).then_some(n.probability),
        style: NoteStyle::default(),
    }
}

/// 掴んでいる / 描いているノートの、いま離したときの姿。グリッドと下段レーンが同じこれを描く。
pub(super) struct HeldNotes {
    pub(super) notes: Vec<Note>,
    /// 開いていないクリップの分。止まっているときと同じく、下段レーンには出さない。
    closed: Vec<Note>,
    /// Ctrl の複製か。
    copying: bool,
}

impl HeldNotes {
    /// 押しただけでまだ動いていないノートは、今の所 (`visible`) に。
    pub(super) fn new(drag: Option<&NoteDragSession>, plan: Option<&HeldPlan>, visible: &[Note]) -> Self {
        let notes = match (plan, drag) {
            (Some(plan), _) => plan.placed.clone(),
            (None, Some(nd)) => {
                let held: HashSet<NoteKey> = nd.anchors.iter().map(|a| a.id).collect();
                visible.iter().filter(|n| held.contains(&n.id)).cloned().collect()
            }
            (None, None) => Vec::new(),
        };
        let closed = plan.map(|plan| plan.closed.clone()).unwrap_or_default();
        Self { notes, closed, copying: drag.is_some_and(|nd| nd.last_ctrl) }
    }

    /// 塗りと縁の色。複製は緑系で、移動の黄と見分ける (M14 Phase 83 / daw_01 #054)。
    pub(super) fn colors(&self, style: &PianoRollStyle) -> (Color, Color) {
        if self.copying {
            (style.note_clone_ghost_fill, style.note_clone_ghost_border)
        } else {
            (style.note_selected_fill, style.note_selected_border)
        }
    }

    pub(super) fn draw<M: ?Sized + 'static>(
        &self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        view: PianoRollView,
        grid: Rect,
        style: &PianoRollStyle,
    ) {
        for n in self.closed.iter().chain(&self.notes) {
            draw_placed_note(hctx, n, view, grid, style, self.colors(style));
        }
    }
}

/// 落ち先のクリップの名前。歌うトラックで、元のクリップ `from` と声が違えば声の名前も。
fn home_name(app: &AppData, from: ClipKey, home: ClipKey) -> String {
    let song = app.cur.song_doc.song();
    let Some(clip) = song.clip_by_key(home) else { return String::new() };
    let name = app.clip_name(home, clip);
    let sings = song.track_by_id(home.track_id).is_some_and(common::model::Track::is_voicevox_vocal);
    let other = song.clip_by_key(from).is_some_and(|c| c.speaker_id != clip.speaker_id);
    if sings && other && !clip.singer_name.is_empty() {
        format!("{name} ({} {})", clip.singer_name, clip.style_name)
    } else {
        name
    }
}
