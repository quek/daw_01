//! r.md #162: **右ドラッグでノートを消す**。
//!
//! 右ボタンを押した位置のノート (左クリックで掴むのと同じ 1 つ、[`note_hit`]) と、押したまま
//! ポインタが通ったノートを集め、離したときに 1 回の `DeleteNotes` で消す (undo 1 回)。
//! 通り道は「前フレームの位置 → 今フレームの位置」 の線分で取るので、速いドラッグでも間の
//! ノートを取りこぼさない。 集めたノートはそのフレームから描画・当たり判定の両方から外す
//! (`run` が caller の `notes` から抜く)。 commit-by-release なので、押したまま Esc
//! (`cancel::dispatch`) で session を捨てれば何も起きない。
//!
//! 対象は左クリックで掴めるノートと同じ: ロック中クリップのノートは外す ([`note_hit_in`] と
//! 同じ規則)、 グリッドの外に隠れている部分は通っても当たらない。 ただしクリップの窓の外に隠れたノートは、
//! 左クリックで選んであるときだけ消せる ([`NoteStyle::inert`])。 通った後に曲の側で動いた / 消えた
//! (Undo など) ノートは対象から外れる ([`drop_outdated_drags`])。

use super::*;
use crate::app::{AppData, AppEvent};

/// 消しゴムの session。 右 press で張り、 右 release で 1 件の `DeleteNotes` を発行して閉じる。
#[derive(Clone, Debug)]
pub(super) struct EraseSession {
    /// 通ったノートと、通ったときの [`Note::place`]。
    passed: HashMap<NoteKey, (f64, f64, u8)>,
    /// 押した位置。 release フレームの位置が press 位置へ巻き戻っているか (winit) の判定に使う。
    press: (f32, f32),
    /// 前フレームのポインタ位置 (通り道の線分の始点)。
    last: (f32, f32),
}

impl EraseSession {
    /// 通った後に曲の側で動いた / 消えたノートを、消す対象から外す。
    pub(super) fn forget_outdated(&mut self, now: &HashMap<NoteKey, &Note>) {
        self.passed.retain(|id, place| now.get(id).is_some_and(|n| n.place() == *place));
    }
}

/// 1 フレーム分の消しゴム。 通ったノートを `notes` から抜く (このフレームの描画・当たり判定から消える)。
pub(super) fn run(
    ui: &mut Ui<'_, AppData>,
    wid: WidgetId,
    notes: &mut Vec<Note>,
    view: PianoRollView,
    grid: Rect,
    resize_handle_px: f32,
) {
    let pointer = ui.pointer();
    // 張れるのはグリッドの上だけ (鍵盤 / ルーラー / velocity / コード帯は対象外)。 歌詞の入力中・
    // 左ボタンのドラッグ中・ popup が開いている間 (その press は popup を閉じるためのもの) は張らない。
    let may_start = !pointer.primary_pressed && !ui.has_open_popups();
    let press = if may_start { ui.take_secondary_press_in_rect(grid) } else { None };
    let released = pointer.secondary_just_released;
    let state: &mut PianoRollState = ui.widget_state(wid);
    let lyric_editing = state.lyric_editing.is_some();
    // 離したのを受け取れなかった (浮動窓の上で離した / 離したフレームにピアノロールが描かれなかった)。
    // 残すと、ボタンを押していないホバーで消し続ける。
    let missed_release = !pointer.secondary_pressed && !released;
    // 右ドラッグ中に左の編集 (移動 / velocity / 作成) や歌詞の入力 (L) が始まったら、そちらに譲る
    // (続けると、いま編集しているノートまで通り道に入って消える)。
    if missed_release || pointer.primary_just_pressed || lyric_editing {
        state.erase = None;
    }
    if let Some(p) = press
        && state.erase.is_none()
        && !lyric_editing
    {
        let hit = note_hit(notes, view, grid, p.0, p.1, resize_handle_px).map(|(id, _)| id);
        let passed = notes.iter().filter(|n| Some(n.id) == hit && !n.style.inert).map(|n| (n.id, n.place())).collect();
        state.erase = Some(EraseSession { passed, press: p, last: p });
    }
    let Some(session) = state.erase.as_mut() else {
        return;
    };
    // release フレームの位置は press 位置へ巻き戻っていることがある (winit。 note drag の
    // `last_mouse` と同じ)。 巻き戻った線分は間のノートを消してしまうので、そのときだけ伸ばさない。
    if let Some(pos) = pointer.pos
        && pos != session.last
        && !(released && pos == session.press)
    {
        sweep(notes, view, grid, session.last, pos, &mut session.passed);
        session.last = pos;
    }
    if !session.passed.is_empty() {
        notes.retain(|n| !session.passed.contains_key(&n.id));
    }
    if released
        && let Some(done) = state.erase.take()
        && !done.passed.is_empty()
    {
        let ids: Vec<NoteKey> = done.passed.into_keys().collect();
        ui.push_edit(Edit::mutate(move |app: &mut AppData| {
            app.handle_event(AppEvent::DeleteNotes(ids));
        }));
    }
}

/// 線分 `a → b` が触れたノートを `passed` に足す。 当たりはノートの見えている矩形 (グリッドで切った部分)。
fn sweep(
    notes: &[Note],
    view: PianoRollView,
    grid: Rect,
    a: (f32, f32),
    b: (f32, f32),
    passed: &mut HashMap<NoteKey, (f64, f64, u8)>,
) {
    // `notes` は start_beat 昇順 (`note_hit` と同じ前提)。 見えている拍の範囲だけ走査する。
    let view_end = view.start_beat + view.len_beats;
    let s_idx = notes.partition_point(|n| n.start_beat + n.len_beats < view.start_beat);
    let e_idx = s_idx + notes[s_idx..].partition_point(|n| n.start_beat <= view_end);
    for n in &notes[s_idx..e_idx] {
        if n.style.locked || n.style.inert || passed.contains_key(&n.id) {
            continue;
        }
        if segment_touches_rect(a, b, note_to_rect(n, view, grid).intersect(grid)) {
            passed.insert(n.id, n.place());
        }
    }
}

/// 右端・下端を外す幅 (px)。 `Rect::contains` (= hover / `note_hit`) と同じ半開区間にする:
/// 隣り合うノート (A の終わり == B の始まり) の境界の列をなぞったとき、A まで消さない。
const HALF_OPEN_EPS: f32 = 1e-3;

/// 線分 `a → b` が矩形 `r` (右端・下端を含まない) に触れるか。 Liang–Barsky の clip で、
/// 端点が中にある場合も含む。 空の矩形には触れない。
fn segment_touches_rect(a: (f32, f32), b: (f32, f32), r: Rect) -> bool {
    if r.w <= HALF_OPEN_EPS || r.h <= HALF_OPEN_EPS {
        return false;
    }
    let (right, bottom) = (r.x + r.w - HALF_OPEN_EPS, r.y + r.h - HALF_OPEN_EPS);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0_f32, 1.0_f32);
    for (p, q) in [(-dx, a.0 - r.x), (dx, right - a.0), (-dy, a.1 - r.y), (dy, bottom - a.1)] {
        if p.abs() <= f32::EPSILON {
            // この軸に平行: 範囲の外なら一度も入らない。
            if q < 0.0 {
                return false;
            }
        } else if p < 0.0 {
            t0 = t0.max(q / p);
        } else {
            t1 = t1.min(q / p);
        }
        if t0 > t1 {
            return false;
        }
    }
    true
}
