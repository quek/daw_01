//! 入力状態 — `AppEvent` を蓄積してフレーム毎に Ui に渡す形にする。

use std::collections::VecDeque;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use daw_ui_platform::{AppEvent, ElementState, KeyEvent, Modifiers, MouseButton, PhysicalKey, PhysicalPosition, ScrollDelta};

use crate::ui::{KeyReader, UiHost};

/// マウスホイール 1 line を何 px に換算するか (慣用される値)。
pub const LINE_HEIGHT_PX: f32 = 40.0;

/// M8 Phase 32: OS から drop された file 群と drop 直前の cursor 座標。
///
/// `PointerFrame` は `Copy` を維持するため、`Vec<PathBuf>` を含むこちらは別 field
/// (`FrameInput::file_drop` / `Ui::file_drop`) として扱う。
#[derive(Debug, Clone, Default)]
pub struct DroppedFiles {
    pub paths: Vec<PathBuf>,
    pub position: (f32, f32),
}

/// 1 フレーム分のポインタ入力スナップショット。
///
/// 6 つの bool flag (primary / secondary の press / release / 押下中) は canonical な
/// pointer event 表現で、`Modifiers` と同じく否定する意図ではないので allow する。
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Clone, Copy, Default)]
pub struct PointerFrame {
    pub pos: Option<(f32, f32)>,
    /// このフレーム内で「押下された」(pressed transition があった)。
    pub primary_just_pressed: bool,
    /// このフレーム内で「離された」(released transition があった)。
    pub primary_just_released: bool,
    /// 現在押下中 (左ボタン)。
    pub primary_pressed: bool,
    /// このフレーム内で右ボタンが押下された (context menu トリガ用)。
    pub secondary_just_pressed: bool,
    /// このフレーム内で右ボタンが離された。
    pub secondary_just_released: bool,
    /// 現在押下中 (右ボタン)。 右ドラッグの session を持つ widget と、「ボタンを押したまま Esc =
    /// ドラッグのキャンセル」 (daw_01 r.md #127 / #162) の判定が読む。
    pub secondary_pressed: bool,
    /// このフレーム内で中ボタン (ホイール) が押下された ([`crate::Ui::take_middle_drag_in_rect`])。
    pub middle_just_pressed: bool,
    /// このフレーム内で中ボタンが離された。
    pub middle_just_released: bool,
    /// 現在押下中 (中ボタン)。
    pub middle_pressed: bool,
    /// 現在の修飾キー状態 (Ctrl / Shift / Alt / Logo)。Ctrl+drag による高精度モードなどに使う。
    pub modifiers: Modifiers,
    /// このフレーム内に蓄積されたスクロール量 (物理 px)。
    /// 符号は winit の慣行に従い「`y > 0` = wheel を上方向に回した = コンテンツが上に流れる」。
    /// scroll_area は `state.offset.y -= scroll_delta.1` のように offset を更新する。
    pub scroll_delta: (f32, f32),
}

/// IME (input method editor) のイベント。focused widget が処理する。
#[derive(Debug, Clone)]
pub enum ImeEvent {
    /// 変換中の preedit テキスト (画面に下線付きで表示)。`cursor` は preedit 内の選択範囲。
    Preedit { text: String, cursor: Option<(usize, usize)> },
    /// 確定テキスト。focused widget は cursor 位置にこの文字列を挿入する。
    Commit(String),
}

/// 1 フレーム分の入力一式。`UiHost::frame` に渡す。
#[derive(Debug, Default)]
pub struct FrameInput {
    pub pointer: PointerFrame,
    pub keyboard: Vec<KeyEvent>,
    pub ime: Vec<ImeEvent>,
    /// M8 Phase 32: このフレームで OS から drop された file 群 (None = drop なし)。
    /// `Ui::take_file_drop_in_rect(rect)` で widget が消費する。
    pub file_drop: Option<DroppedFiles>,
    /// M8 Phase 32: 現在 hover 中の file 一覧 (None = hover なし)。
    /// drop target highlight に使う。consume されない (read-only)。
    pub file_hover: Option<(f32, f32)>,
    /// 続けて次のフレームが要る ([`InputAccumulator`] の doc): 次へ回した event が残っているか、このフレームに操作が
    /// あった。`UiHost::frame` はこれが立っていると次のフレームを起こす。
    pub input_backlog: bool,
    /// このフレームの時刻。widget の弾道やクリックの間隔はこれで測る (`Ui::now`)。`None` = 今。実時間で進まない
    /// 描画 (動画の書き出し) は、出すコマの時刻を渡す。
    pub now: Option<std::time::Instant>,
}

/// 届いた入力を溜め、フレームの頭で [`Self::take_input`] が 1 フレームぶんを組む。
///
/// 描画が重いと「離す → 別の場所へ動かす → キーを押す」がまとめて届くので、**1 つのフレームに畳むと結果が変わる所で区切り、
/// その event から先は種類を問わず全部、次のフレームへ回す** (順序は変わらない)。区切るのは次の 4 つ。
///
/// **ボタンの変化 (press / release) の後に pointer が動いた** (位置の違う移動 / 窓から出た)。1 つの `pos` に畳むと
/// release のフレームが離した後の位置を指す。ドラッグ系 widget はそこを「離した位置」として値を確定するので、離した後の
/// 移動までドラッグ量に足されていた (数値欄のドラッグで変調の深さが下限に張り付いた)。動いていなければ分けない: 同じ
/// 位置の press + release (速いクリック) は 1 フレームに載る。
///
/// **1 つずつ読むキー (`KeyReader::Single`) の前か後に pointer が動いた**。カーソルの下に効くもの (貼り付け / 分割 / ソロ)
/// は、前のフレームで描いたときのカーソルの下と、このフレームの位置の両方を読む。畳むと、動かす前の所に効いた。
///
/// **押したキー / ボタンの変化 / ホイールの後に修飾キーが変わった**。フレームの修飾キーは 1 つ
/// (`PointerFrame::modifiers`) で、ショートカット・Ctrl+クリック・Ctrl+ホイールはそれで読む。畳むと「Ctrl を押す → Tab →
/// Ctrl を離す」の Tab が Ctrl なしで照合される (Ctrl+Tab がランチャーの Tab になった)。
///
/// **操作の後に次の操作が来た**。操作 = ボタンの変化 (離すのは、押したのと同じ操作) と、届いた順に全部読む所
/// (`KeyReader::InOrder`) へ行くもの以外の、新しく押したキー (押しっぱなしの繰り返しは数えない)。
/// - 操作が変えた選択や clipboard は、次のフレームから見える。畳むと次の操作が前の結果を見ずに走る (「Ctrl+C → Ctrl+V」は
///   その前に写したものを貼り、クリップをクリックしてすぐの Delete は前に選んでいたほうを消した)。同じキーの続きを回数で
///   読む所 (`KeyReader::Counted`) だけは畳む。
/// - クリックは 1 回ずつ別のフレームに載る。フレームは「押した / 離した」の有無しか持たないので、畳むとまとめて届いた
///   ダブルクリックが 1 回のクリックになった。連打が描画より速い間は遅れるが、押した分は全部届く。
/// - **キーと IME は、操作の次の 1 フレームにも載せない**。誰に配るかは前のフレームに描いた欄と popup で決まり、操作が
///   開いた / 閉じた欄は、次のフレームを描いて初めて決まる。載せると、開いた欄に続けて打った字がショートカットになり、
///   Enter で欄が閉じた次のキーは消えた (使う側が欄ごとに手当てすることは無い)。
/// - 操作は、先に打った字 (キーでも IME でも) とも分ける。字の後の Enter やクリックは、その字で変わった欄と一覧に効く。
/// - IME は、先に押したキーとも分ける (欄は 1 フレームに届いた分を IME → キーの順に読む)。
///
/// **IME の作る押しっぱなし**: 入力中の IME は繰り返しを「離す + 押す」で送り、`repeat` の印が無い。離してすぐの押下
/// ([`HELD_GAP`]) は、欄がそれを押し直しと取り違えると困るキー (`UiHost::joins_or_splits_lines`) のときだけ、繰り返しとして渡す。
/// 描画が止まっている間に本当に押し直した分も、まとめて届いて同じに見えるので、ほかのキーは押した数だけ効くままにする。
#[derive(Debug, Default)]
pub struct InputAccumulator {
    /// 最後に渡したフレームの pointer。位置・押したままのボタン・修飾キーは、次のフレームへ続く。
    last: PointerFrame,
    /// 最後に渡したフレームに操作があったか (次の 1 フレームにはキーを載せない)。
    settling: bool,
    /// OS の file drag が窓の上にある間 true (フレーム間で持続)。
    file_drag_active: bool,
    /// file drag の最後の位置。pointer とは別に持つ (drag 中は OS が pointer を握る)。
    file_drag_pos: Option<(f32, f32)>,
    /// まだフレームに載せていない event (届いた順)。
    queue: VecDeque<Queued>,
    /// 最後に届いたキーの event が「離した」なら、そのキーと時刻。
    released: Option<(PhysicalKey, Instant)>,
}

/// 同じキーを離してから押すまでがこれより短ければ、IME の作る繰り返しかもしれない (指で押し直すと 30ms より長い)。
const HELD_GAP: Duration = Duration::from_millis(20);

#[derive(Debug)]
struct Queued {
    ev: AppEvent,
    /// 同じキーを離してすぐの押下か ([`HELD_GAP`])。
    held: bool,
}

impl From<AppEvent> for Queued {
    fn from(ev: AppEvent) -> Self {
        Self { ev, held: false }
    }
}

impl InputAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// 受け取った中で最新の修飾キー (まだフレームへ渡していない分も含む)。フレームを通さず platform の event を
    /// 直接さばくホスト側のドラッグが使う。
    #[must_use]
    pub fn latest_modifiers(&self) -> Modifiers {
        self.queue
            .iter()
            .rev()
            .find_map(|q| if let AppEvent::ModifiersChanged(m) = q.ev { Some(m) } else { None })
            .unwrap_or(self.last.modifiers)
    }

    /// プラットフォームから受け取ったイベントを溜める。続けて来た移動は最後の 1 つだけ残す (途中の位置はどのフレームにも
    /// 載らない)。focus が外れたら、まだ載せていない押下のうち押したままのキーを離す: 窓の外で離した分は届かないので、後から
    /// 載った押下で仮想鍵盤の音が鳴り続ける (もう載せた分は、受け取った側が focus の喪失で離す)。
    pub fn ingest(&mut self, ev: &AppEvent) {
        self.ingest_at(ev, Instant::now());
    }

    fn ingest_at(&mut self, ev: &AppEvent, now: Instant) {
        if matches!(ev, AppEvent::PointerMoved(_))
            && let Some(Queued { ev: last @ AppEvent::PointerMoved(_), .. }) = self.queue.back_mut()
        {
            *last = ev.clone();
            return;
        }
        if matches!(ev, AppEvent::Focus(false)) {
            let mut down: Vec<PhysicalKey> = Vec::new();
            for q in &self.queue {
                if let AppEvent::Keyboard(k) = &q.ev {
                    down.retain(|held| *held != k.physical_key);
                    down.extend((k.state == ElementState::Pressed).then_some(k.physical_key));
                }
            }
            self.queue.extend(down.into_iter().map(|physical_key| {
                AppEvent::Keyboard(KeyEvent { state: ElementState::Released, text: None, physical_key, repeat: false }).into()
            }));
        }
        let mut held = false;
        if let AppEvent::Keyboard(k) = ev {
            let released = self.released.take();
            if k.state == ElementState::Released {
                self.released = Some((k.physical_key, now));
            } else {
                held = released.is_some_and(|(key, at)| key == k.physical_key && now.duration_since(at) < HELD_GAP);
            }
        }
        self.queue.push_back(Queued { ev: ev.clone(), held });
    }

    /// 溜めた event から 1 フレームぶん (区切る所は型の doc) を取り出す。`UiHost::frame` への引数として渡す。`ui` は
    /// その渡す先で、次のキーを誰が読むかを答える。
    ///
    /// **1 フレームに 1 回だけ呼ぶ**。呼ぶたびに次のフレームぶんへ進むので、2 回呼ぶと 1 回目を読んだ処理が、2 回目の側に
    /// 載った press / release を見落とす。
    pub fn take_input<M: ?Sized + 'static>(&mut self, ui: &UiHost<M>) -> FrameInput {
        let PointerFrame { pos, primary_pressed, secondary_pressed, middle_pressed, modifiers, .. } = self.last;
        let mut frame = FrameInput {
            pointer: PointerFrame { pos, primary_pressed, secondary_pressed, middle_pressed, modifiers, ..PointerFrame::default() },
            ..FrameInput::default()
        };
        while let Some(mut next) = self.queue.pop_front() {
            if let AppEvent::Keyboard(k) = &mut next.ev {
                k.repeat |= next.held && ui.joins_or_splits_lines(k.physical_key, frame.pointer.modifiers);
            }
            if self.starts_next_frame(&frame, &next.ev, ui) {
                self.queue.push_front(next);
                break;
            }
            self.apply(&mut frame, next.ev);
        }
        let pointer = frame.pointer;
        if self.file_drag_active {
            frame.file_hover = self.file_drag_pos.or(pointer.pos);
        }
        self.settling = has_button_transition(&pointer)
            || frame.keyboard.iter().any(|k| is_new_press(k) && ui.key_reader(k, pointer.modifiers) != KeyReader::InOrder);
        frame.input_backlog = self.settling || !self.queue.is_empty();
        self.last = pointer;
        frame
    }

    /// `ev` から先を、組みかけの `frame` の次へ回すか (区切る所は型の doc)。
    fn starts_next_frame<M: ?Sized + 'static>(&self, frame: &FrameInput, ev: &AppEvent, ui: &UiHost<M>) -> bool {
        let p = &frame.pointer;
        let reader = |k: &KeyEvent| ui.key_reader(k, p.modifiers);
        let single = |k: &KeyEvent| is_new_press(k) && reader(k) == KeyReader::Single;
        let last_key = frame.keyboard.iter().rev().find(|k| k.is_press());
        let composed = !frame.ime.is_empty();
        match ev {
            _ if moves_pointer(p, ev) => has_button_transition(p) || frame.keyboard.iter().any(single),
            AppEvent::ModifiersChanged(m) if *m != p.modifiers => {
                has_button_transition(p) || p.scroll_delta != (0.0, 0.0) || last_key.is_some()
            }
            AppEvent::PointerInput { state, .. } => {
                composed || last_key.is_some() || (*state == ElementState::Pressed && has_button_transition(p))
            }
            AppEvent::ImePreedit { .. } | AppEvent::ImeCommit(_) => self.settling || last_key.is_some(),
            AppEvent::Keyboard(next) if is_new_press(next) => {
                self.settling
                    || has_button_transition(p)
                    || (p.pos != self.last.pos && single(next))
                    || (composed && reader(next) != KeyReader::InOrder)
                    || last_key.is_some_and(|last| match reader(last) {
                        KeyReader::InOrder => reader(next) != KeyReader::InOrder,
                        KeyReader::Counted => last.physical_key != next.physical_key,
                        KeyReader::Single => true,
                    })
            }
            // 押しっぱなしの続きは分けない。ただし行をつないだ後の分は、つないだ先の欄のもの。
            AppEvent::Keyboard(next) => {
                let ended = |last: &KeyEvent| ui.joins_line(last) || single(last) && last.physical_key != next.physical_key;
                next.is_press() && (self.settling || last_key.is_some_and(ended))
            }
            _ => false,
        }
    }

    /// 溜めた event を 1 つ、組みかけの `frame` に載せる。
    fn apply(&mut self, frame: &mut FrameInput, ev: AppEvent) {
        let p = &mut frame.pointer;
        match ev {
            AppEvent::PointerMoved(to) => p.pos = Some(px(to)),
            AppEvent::PointerLeft => p.pos = None,
            AppEvent::PointerInput { button: MouseButton::Left, state } => match state {
                ElementState::Pressed => {
                    p.primary_just_pressed |= !p.primary_pressed;
                    p.primary_pressed = true;
                }
                ElementState::Released => {
                    p.primary_just_released |= p.primary_pressed;
                    p.primary_pressed = false;
                }
            },
            AppEvent::PointerInput { button: MouseButton::Right, state } => match state {
                ElementState::Pressed => {
                    p.secondary_just_pressed |= !p.secondary_pressed;
                    p.secondary_pressed = true;
                }
                ElementState::Released => {
                    p.secondary_just_released |= p.secondary_pressed;
                    p.secondary_pressed = false;
                }
            },
            AppEvent::PointerInput { button: MouseButton::Middle, state } => match state {
                ElementState::Pressed => {
                    p.middle_just_pressed |= !p.middle_pressed;
                    p.middle_pressed = true;
                }
                ElementState::Released => {
                    p.middle_just_released |= p.middle_pressed;
                    p.middle_pressed = false;
                }
            },
            AppEvent::Scroll(delta) => {
                let (dx, dy) = match delta {
                    ScrollDelta::Lines { x, y } => (x * LINE_HEIGHT_PX, y * LINE_HEIGHT_PX),
                    ScrollDelta::Pixels { x, y } => (x as f32, y as f32),
                };
                p.scroll_delta.0 += dx;
                p.scroll_delta.1 += dy;
            }
            AppEvent::Keyboard(key) => frame.keyboard.push(key),
            AppEvent::ImePreedit { text, cursor } => frame.ime.push(ImeEvent::Preedit { text, cursor }),
            AppEvent::ImeCommit(text) => frame.ime.push(ImeEvent::Commit(text)),
            AppEvent::ModifiersChanged(m) => p.modifiers = m,
            AppEvent::FileDragEntered { pos } => {
                self.file_drag_active = true;
                self.file_drag_pos = pos.map(px).or(self.file_drag_pos);
            }
            AppEvent::FileDragMoved { pos } => self.file_drag_pos = Some(px(pos)),
            AppEvent::FileDragDropped { paths, pos } => {
                self.file_drag_active = false;
                let dragged = self.file_drag_pos.take();
                if !paths.is_empty() {
                    let drop = frame.file_drop.get_or_insert_default();
                    drop.paths.extend(paths);
                    drop.position = pos.map(px).or(dragged).or(p.pos).unwrap_or_default();
                }
            }
            AppEvent::FileDragLeft => {
                self.file_drag_active = false;
                self.file_drag_pos = None;
            }
            AppEvent::Focus(false) => {
                // (review) focus 喪失 (Alt+Tab 等) 時、 押していたボタンの Release が
                // 届くとは限らない。 押下状態を残すと (a) release-event 依存の drag
                // (fader / knob / scrub / scroll 等) が貼り付いたまま、 (b) 復帰後の
                // 最初の press が `!primary_pressed` gate で just_pressed に
                // ならず初回クリックが失われる。 押下中なら合成 release を
                // 積んでから状態を落とす (egui 等と同じ対処)。
                p.primary_just_released |= p.primary_pressed;
                p.primary_pressed = false;
                p.secondary_just_released |= p.secondary_pressed;
                p.secondary_pressed = false;
                p.middle_just_released |= p.middle_pressed;
                p.middle_pressed = false;
            }
            _ => {}
        }
    }
}

fn px(p: PhysicalPosition) -> (f32, f32) {
    (p.x as f32, p.y as f32)
}

/// `ev` が pointer の位置を変えるか。
fn moves_pointer(now: &PointerFrame, ev: &AppEvent) -> bool {
    match ev {
        AppEvent::PointerMoved(to) => now.pos != Some(px(*to)),
        AppEvent::PointerLeft => now.pos.is_some(),
        _ => false,
    }
}

fn has_button_transition(p: &PointerFrame) -> bool {
    p.primary_just_pressed
        || p.primary_just_released
        || p.secondary_just_pressed
        || p.secondary_just_released
        || p.middle_just_pressed
        || p.middle_just_released
}

/// 新しく押したキーか (押しっぱなしの repeat は数えない)。
fn is_new_press(k: &KeyEvent) -> bool {
    k.is_press() && !k.repeat
}

#[cfg(test)]
mod tests {
    use daw_ui_platform::PhysicalSize;
    use daw_ui_renderer::{Rect, Scene};

    use super::*;
    use crate::edit::Edit;
    use crate::widgets::text_input::TextInputStyle;

    /// 入力欄に focus が無い host。shortcut は既定の表 (Ctrl+C / Ctrl+V / Ctrl+S / Delete など) と、素のキーの D。
    fn host() -> UiHost<()> {
        let mut host = UiHost::no_redraw();
        host.shortcut_map_mut().bind("duplicate", "D");
        host
    }

    /// 入力欄に打っている [`host`]。
    fn typing_host(style: &TextInputStyle) -> UiHost<()> {
        let mut host = host();
        let screen = PhysicalSize { width: 100, height: 100 };
        host.frame(&mut (), &mut Scene::new(), screen, FrameInput::default(), |(), ui| {
            let rect = Rect { x: 0.0, y: 0.0, w: 80.0, h: 20.0 };
            ui.text_input_at_focused("field", rect, "", style, |_| Edit::mutate(|()| {}));
        });
        host
    }

    fn moved(x: f64, y: f64) -> AppEvent {
        AppEvent::PointerMoved(PhysicalPosition { x, y })
    }

    fn left(state: ElementState) -> AppEvent {
        AppEvent::PointerInput { button: MouseButton::Left, state }
    }

    /// 描画が重く「押す → 動かす → 離す → 別の場所へ動かす」が 1 フレームに入っても、
    /// ボタンの変化ごとにフレームを分け、各変化のフレームはその時点の位置を指す。
    #[test]
    fn button_transitions_split_frames_at_their_own_position() {
        let mut acc = InputAccumulator::new();
        for ev in [
            moved(10.0, 10.0),
            left(ElementState::Pressed),
            moved(30.0, 10.0),
            left(ElementState::Released),
            moved(300.0, 300.0),
        ] {
            acc.ingest(&ev);
        }

        let f1 = acc.take_input(&host());
        assert_eq!(f1.pointer.pos, Some((10.0, 10.0)));
        assert!(f1.pointer.primary_just_pressed && f1.pointer.primary_pressed);
        assert!(f1.input_backlog);

        let f2 = acc.take_input(&host());
        assert_eq!(f2.pointer.pos, Some((30.0, 10.0)), "release のフレームは離した位置");
        assert!(f2.pointer.primary_just_released && !f2.pointer.primary_pressed);
        assert!(f2.input_backlog);

        let f3 = acc.take_input(&host());
        assert_eq!(f3.pointer.pos, Some((300.0, 300.0)));
        assert!(!f3.pointer.primary_just_pressed && !f3.pointer.primary_just_released);
        assert!(!f3.input_backlog);
    }

    /// 動かずに押して離す (速いクリック) は 1 フレームに載る。まとめて届いた連打は、1 回ずつ別のフレームに載る。
    #[test]
    fn clicks_without_move_get_one_frame_each() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&moved(5.0, 5.0));
        for _ in 0..3 {
            acc.ingest(&left(ElementState::Pressed));
            acc.ingest(&left(ElementState::Released));
        }
        for rest in [4, 2, 0] {
            let f = acc.take_input(&host());
            assert!(f.pointer.primary_just_pressed && f.pointer.primary_just_released && !f.pointer.primary_pressed);
            assert!(f.input_backlog, "続きのフレームを起こす");
            assert_eq!(acc.queue.len(), rest);
        }
    }

    /// 描画が重くて 2 回のクリックがまとめて届いても、ダブルクリックになる。
    #[test]
    fn double_click_survives_a_slow_frame() {
        let (down, up) = (left(ElementState::Pressed), left(ElementState::Released));
        let clicks = [down.clone(), up.clone(), down, up];
        for first in [4, 3] {
            let (mut acc, mut ui) = (InputAccumulator::new(), host());
            let (mut now, mut presses, mut releases) = (std::time::Instant::now(), 0, 0);
            acc.ingest(&moved(5.0, 5.0));
            for batch in [&clicks[..first], &clicks[first..]] {
                for ev in batch {
                    acc.ingest(ev);
                }
                loop {
                    let mut input = acc.take_input(&ui);
                    now += std::time::Duration::from_millis(16);
                    input.now = Some(now);
                    let more = input.input_backlog;
                    ui.frame(&mut (), &mut Scene::new(), PhysicalSize { width: 100, height: 100 }, input, |(), ui| {
                        let rect = Rect { x: 0.0, y: 0.0, w: 80.0, h: 20.0 };
                        presses += usize::from(ui.take_double_click_press_in_rect(rect).is_some());
                        releases += usize::from(ui.take_double_click_in_rect(rect).is_some());
                    });
                    if !more {
                        break;
                    }
                }
            }
            assert_eq!((presses, releases), (1, 1), "{first} 個がまとめて届く");
        }
    }

    /// ボタン・移動・窓から出る・focus の喪失・キーがどんな順でまとめて届いても、押した回数は減らず、押しっぱなしも残らない。
    #[test]
    fn no_order_of_events_loses_a_press_or_leaves_a_button_down() {
        let button = |button, state| AppEvent::PointerInput { button, state };
        let (down, up) = (ElementState::Pressed, ElementState::Released);
        let buttons = [MouseButton::Left, MouseButton::Right, MouseButton::Middle];
        let [l, r, m] = buttons;
        let kinds = [
            button(l, down),
            button(l, up),
            button(r, down),
            button(r, up),
            button(m, down),
            button(m, up),
            moved(9.0, 9.0),
            AppEvent::PointerLeft,
            AppEvent::Focus(false),
            key(PhysicalKey::Delete, down),
        ];
        let ui = host();
        for order in 0..kinds.len().pow(5) {
            let events: Vec<&AppEvent> = (0..5).map(|i| &kinds[order / kinds.len().pow(i) % kinds.len()]).collect();
            let mut acc = InputAccumulator::new();
            acc.ingest(&moved(5.0, 5.0));
            // 届いた順に 1 つずつ数えた、押した回数と、最後に押したままか ([左, 右, 中])。
            let (mut held, mut pressed) = ([false; 3], [0; 3]);
            for ev in &events {
                acc.ingest(ev);
                match ev {
                    AppEvent::PointerInput { button, state } => {
                        let i = buttons.iter().position(|b| b == button).unwrap();
                        pressed[i] += usize::from(*state == down && !held[i]);
                        held[i] = *state == down;
                    }
                    AppEvent::Focus(false) => held = [false; 3],
                    _ => {}
                }
            }
            let mut seen = [0; 3];
            loop {
                let FrameInput { pointer: p, input_backlog, .. } = acc.take_input(&ui);
                seen[0] += usize::from(p.primary_just_pressed);
                seen[1] += usize::from(p.secondary_just_pressed);
                seen[2] += usize::from(p.middle_just_pressed);
                let repressed = (p.primary_just_released && p.primary_pressed)
                    || (p.secondary_just_released && p.secondary_pressed)
                    || (p.middle_just_released && p.middle_pressed);
                assert!(!repressed, "離した後の押下は次のフレーム: {events:?}");
                if !input_backlog {
                    break;
                }
            }
            assert!(acc.queue.is_empty(), "{events:?}");
            assert_eq!((seen, [acc.last.primary_pressed, acc.last.secondary_pressed, acc.last.middle_pressed]), (pressed, held), "{events:?}");
        }
    }

    /// 持ち越し始めたら、後から押したキーも同じ順で次のフレームへ (pointer より前に効かない)。
    /// 持ち越し中の連続した移動は最後の 1 つに畳む。
    #[test]
    fn keys_after_deferred_move_follow_it() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&moved(5.0, 5.0));
        acc.ingest(&left(ElementState::Pressed));
        acc.ingest(&left(ElementState::Released));
        for i in 0..50 {
            acc.ingest(&moved(100.0 + f64::from(i), 100.0));
        }
        acc.ingest(&AppEvent::ModifiersChanged(Modifiers { ctrl: true, ..Modifiers::default() }));
        acc.ingest(&key(PhysicalKey::Escape, ElementState::Pressed));

        let f1 = acc.take_input(&host());
        assert_eq!(acc.queue.len(), 3, "移動 50 回は 1 つに畳む");
        assert_eq!(f1.pointer.pos, Some((5.0, 5.0)));
        assert!(!f1.pointer.modifiers.ctrl, "後から押した Ctrl は click のフレームに付かない");
        assert!(f1.keyboard.is_empty(), "後から押したキーは click のフレームに載らない");
        assert!(f1.input_backlog);

        let f2 = acc.take_input(&host());
        assert_eq!(f2.pointer.pos, Some((149.0, 100.0)));
        assert!(f2.keyboard.is_empty(), "クリックの結果を描き終えるまで待つ");

        let f3 = acc.take_input(&host());
        assert!(f3.pointer.modifiers.ctrl);
        assert_eq!(f3.keyboard.len(), 1);
    }

    fn ctrl(on: bool) -> AppEvent {
        AppEvent::ModifiersChanged(Modifiers { ctrl: on, ..Modifiers::default() })
    }

    fn key(k: PhysicalKey, state: ElementState) -> AppEvent {
        AppEvent::Keyboard(KeyEvent { state, text: None, physical_key: k, repeat: false })
    }

    /// 「Ctrl を押す → Tab → Ctrl を離す」が 1 フレームに入っても、Tab は Ctrl と同じフレームに載る。
    #[test]
    fn modifier_release_after_key_goes_to_next_frame() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&ctrl(true));
        acc.ingest(&key(PhysicalKey::Tab, ElementState::Pressed));
        acc.ingest(&key(PhysicalKey::Tab, ElementState::Released));
        acc.ingest(&ctrl(false));

        let f1 = acc.take_input(&host());
        assert!(f1.pointer.modifiers.ctrl, "Tab は Ctrl を押したまま照合される");
        assert_eq!(f1.keyboard.len(), 2);
        assert!(f1.input_backlog);

        let f2 = acc.take_input(&host());
        assert!(!f2.pointer.modifiers.ctrl);
        assert!(f2.keyboard.is_empty());
        assert!(!f2.input_backlog);
    }

    /// カーソルの下に効くショートカットは、カーソルを動かした次のフレームに、動かした先の位置で載る (後の移動は載せない)。
    #[test]
    fn shortcut_and_pointer_moves_do_not_share_a_frame() {
        let d = PhysicalKey::Char('D');
        let mut acc = InputAccumulator::new();
        for ev in [moved(1.0, 1.0), moved(2.0, 2.0), press(d), release(d), moved(3.0, 3.0)] {
            acc.ingest(&ev);
        }
        let ui = host();
        let frames = [(); 3].map(|()| {
            let f = acc.take_input(&ui);
            (f.pointer.pos, f.keyboard.len(), f.input_backlog)
        });
        assert_eq!(frames, [(Some((2.0, 2.0)), 0, true), (Some((2.0, 2.0)), 2, true), (Some((3.0, 3.0)), 0, false)]);

        // カーソルの位置を読まないもの (打っている文字 / 回数で読む矢印と undo / 押しっぱなしの repeat) は、動きながらでも
        // 1 フレーム。
        let (f, z, right) = (PhysicalKey::Char('F'), PhysicalKey::Char('Z'), PhysicalKey::ArrowRight);
        let mut ui = ui;
        ui.shortcut_map_mut().bind("nudge_right", "Right");
        ui.shortcut_map_mut().set_repeatable("nudge_right");
        for (mods, k, ev) in [(false, f, press(f)), (false, right, press(right)), (false, right, held(right)), (false, d, held(d)), (true, z, press(z))] {
            let events = [ctrl(mods), moved(4.0, 4.0), ev.clone(), moved(5.0, 5.0), ev, moved(6.0, 6.0)];
            assert_eq!(key_frames(&ui, &events), [vec![k, k]]);
        }
    }

    /// Ctrl+ホイールの直後に Ctrl を離しても、そのホイールは Ctrl つきのフレームに載る。
    #[test]
    fn modifier_release_after_scroll_goes_to_next_frame() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&ctrl(true));
        acc.ingest(&AppEvent::Scroll(ScrollDelta::Lines { x: 0.0, y: -1.0 }));
        acc.ingest(&ctrl(false));
        let f1 = acc.take_input(&host());
        assert!(f1.pointer.modifiers.ctrl);
        assert!(f1.pointer.scroll_delta.1 < 0.0);
        assert!(!acc.take_input(&host()).pointer.modifiers.ctrl);
    }

    /// `events` をまとめて届けたときの、フレームごとのキー (操作の次などの、キーの無いフレームは除く)。
    fn key_frames(ui: &UiHost<()>, events: &[AppEvent]) -> Vec<Vec<PhysicalKey>> {
        let mut acc = InputAccumulator::new();
        for ev in events {
            acc.ingest(ev);
        }
        let mut frames = Vec::new();
        loop {
            let f = acc.take_input(ui);
            frames.push(f.keyboard.iter().map(|k| k.physical_key).collect());
            if !f.input_backlog {
                frames.retain(|keys: &Vec<PhysicalKey>| !keys.is_empty());
                return frames;
            }
        }
    }

    fn press(k: PhysicalKey) -> AppEvent {
        key(k, ElementState::Pressed)
    }

    fn release(k: PhysicalKey) -> AppEvent {
        key(k, ElementState::Released)
    }

    /// OS が付ける押しっぱなしの繰り返し。
    fn held(k: PhysicalKey) -> AppEvent {
        AppEvent::Keyboard(KeyEvent { state: ElementState::Pressed, text: None, physical_key: k, repeat: true })
    }

    /// 続けて打ったショートカットは 1 つずつ別のフレームに載る (次のキーが前の結果を見る)。押しっぱなしの repeat は分けない。
    #[test]
    fn shortcuts_in_a_row_get_their_own_frames() {
        let [c, v, d, f] = ['C', 'V', 'D', 'F'].map(PhysicalKey::Char);
        let ui = host();
        let chords = [ctrl(true), press(c), release(c), press(v), held(v), held(v), press(c)];
        assert_eq!(key_frames(&ui, &chords), [vec![c, c], vec![v, v, v], vec![c]]);
        assert_eq!(key_frames(&ui, &[press(d), release(d), press(d)]), [vec![d, d], vec![d]]);
        assert_eq!(key_frames(&ui, &[press(f), press(f), press(d), press(f)]), [vec![f, f], vec![d], vec![f]], "F は割り当てなし");
    }

    /// 回数で読むキーは、同じキーの続きだけ 1 フレーム (分けると、描画が重いとき、指を止めた後も動き続ける)。
    #[test]
    fn counted_shortcuts_share_a_frame_while_the_key_repeats() {
        let (left, right, d) = (PhysicalKey::ArrowLeft, PhysicalKey::ArrowRight, PhysicalKey::Char('D'));
        let mut ui = host();
        for (name, spec) in [("nudge_left", "Left"), ("nudge_right", "Right")] {
            ui.shortcut_map_mut().bind(name, spec);
            ui.shortcut_map_mut().set_repeatable(name);
        }
        let events = [press(right), release(right), press(right), press(d), press(right), press(left)];
        assert_eq!(key_frames(&ui, &events), [vec![right, right, right], vec![d], vec![right], vec![left]]);
    }

    /// 仮想鍵盤の和音は 1 フレーム。Ctrl を足したキーは鍵盤に渡らず、ショートカットのまま。鍵盤を閉じるかもしれない
    /// ショートカットの後のキーは、次のフレームで誰のものかを決め直す。
    #[test]
    fn grabbed_keys_share_a_frame() {
        let [c, d, f, k] = ['C', 'D', 'F', 'K'].map(PhysicalKey::Char);
        let mut ui = host();
        ui.shortcut_map_mut().bind("toggle_keyboard", "K");
        ui.set_key_grab([c, d, f]);
        assert_eq!(key_frames(&ui, &[press(f), press(d), press(k), press(d)]), [vec![f, d], vec![k], vec![d]]);
        assert_eq!(key_frames(&ui, &[ctrl(true), press(c), press(c)]), [vec![c], vec![c]]);
    }

    /// 入力中のキー。欄の中の編集は 1 フレーム (IME は押しっぱなしを「離す + 押す」の組で繰り返し、`repeat` は立たない)。
    /// 欄の外に効くことのある矢印と Tab は同じキーの続きだけ、Enter は 1 つずつ、アプリへ届くショートカットは打っていない
    /// ときと同じ。
    #[test]
    fn typing_keys_share_a_frame_until_one_leaves_the_field() {
        let [a, s, v] = ['A', 'S', 'V'].map(PhysicalKey::Char);
        let (enter, down, right, tab) = (PhysicalKey::Enter, PhysicalKey::ArrowDown, PhysicalKey::ArrowRight, PhysicalKey::Tab);
        let mut ui = typing_host(&TextInputStyle::default());
        ui.shortcut_map_mut().set_typing_only("tab_next");
        assert_eq!(key_frames(&ui, &[ctrl(true), press(v), release(v), press(v), release(v), press(v)]), [vec![v; 5]]);
        assert_eq!(key_frames(&ui, &[press(a), press(enter), press(enter), press(a)]), [vec![a], vec![enter], vec![enter], vec![a]]);
        for k in [down, right, tab] {
            assert_eq!(key_frames(&ui, &[press(k), press(k), press(a)]), [vec![k, k], vec![a]]);
        }
        assert_eq!(key_frames(&ui, &[ctrl(true), press(s), press(s), press(v)]), [vec![s], vec![s], vec![v]]);
        // 複数行の文の 1 行: つなぐ / 足すキーの後は、次に開く欄へ (空の欄なので、カーソルは行の頭)。
        let line_of_text = Some(crate::LineOfText { first: false });
        let ui = typing_host(&TextInputStyle { line_of_text, ..TextInputStyle::default() });
        let back = PhysicalKey::Backspace;
        assert_eq!(key_frames(&ui, &[press(back), press(back), press(a)]), [vec![back], vec![back], vec![a]]);
        // 離してすぐの Backspace は、押しっぱなしの続き。
        let mut acc = InputAccumulator::new();
        let start = Instant::now();
        for (at, ev) in [(0, press(back)), (50, release(back)), (51, press(back)), (100, release(back)), (150, press(back))] {
            acc.ingest_at(&ev, start + Duration::from_millis(at));
        }
        let repeats: Vec<bool> = std::iter::from_fn(|| Some(acc.take_input(&ui)).filter(|f| f.input_backlog))
            .flat_map(|f| f.keyboard)
            .filter(KeyEvent::is_press)
            .map(|k| k.repeat)
            .collect();
        assert_eq!(repeats, [false, true, false]);
        // 確定した後に届いた分は、確定する文を消さない (Enter と同じフレームなのは「離した」の方)。
        assert_eq!(key_frames(&ui, &[press(a), press(enter), release(back), press(back)]), [vec![a], vec![enter, back], vec![back]]);
        assert_eq!(key_frames(&ui, &[ctrl(true), press(v), press(v)]), [vec![v], vec![v]]);
    }

    /// 打つ前の欄がアプリへ譲る undo / redo は、受け手が回数で読む (IME が作る押しっぱなしの繰り返しで遅れない)。
    #[test]
    fn undo_handed_over_by_a_field_shares_a_frame() {
        let [y, z] = ['Y', 'Z'].map(PhysicalKey::Char);
        let ui = typing_host(&TextInputStyle { undo_to_app_until_edited: true, ..TextInputStyle::default() });
        assert_eq!(key_frames(&ui, &[ctrl(true), press(z), press(z), press(y)]), [vec![z, z], vec![y]]);
    }

    /// 欄は IME を先に読むので、先に押したキー (確定の前の Backspace / 変換を始める前の End) は前のフレームに載せる。
    #[test]
    fn ime_goes_after_the_keys_pressed_before_it() {
        let ui = typing_host(&TextInputStyle::default());
        for ime in [AppEvent::ImeCommit("あ".into()), AppEvent::ImePreedit { text: "あ".into(), cursor: None }] {
            let mut acc = InputAccumulator::new();
            for ev in [press(PhysicalKey::Backspace), ime, press(PhysicalKey::Char('A'))] {
                acc.ingest(&ev);
            }
            let frames = [(); 2].map(|()| {
                let f = acc.take_input(&ui);
                (f.ime.len(), f.keyboard.len(), f.input_backlog)
            });
            assert_eq!(frames, [(0, 1, true), (1, 1, false)]);
        }
    }

    /// 打った字の後の操作は、キーで打っても IME で打っても次のフレーム (Enter が、字を足す前の一覧から選ばない)。
    #[test]
    fn an_operation_after_typing_goes_to_the_next_frame() {
        let ui = typing_host(&TextInputStyle::default());
        let a = PhysicalKey::Char('A');
        for typed in [press(a), AppEvent::ImeCommit("あ".into())] {
            for (operation, waits) in [(press(PhysicalKey::Enter), true), (left(ElementState::Pressed), true), (press(a), false)] {
                let mut acc = InputAccumulator::new();
                acc.ingest(&typed);
                acc.ingest(&operation);
                acc.take_input(&ui);
                assert_eq!(!acc.queue.is_empty(), waits, "{typed:?} → {operation:?}");
            }
        }
    }

    /// 載せる前に focus が外れたら、押したままのキーは、押下の後で離す (仮想鍵盤の音が鳴り続けない)。
    #[test]
    fn keys_still_queued_are_released_when_focus_is_lost() {
        let [z, x] = ['Z', 'X'].map(PhysicalKey::Char);
        let mut acc = InputAccumulator::new();
        for ev in [press(x), release(x), press(z), AppEvent::Focus(false)] {
            acc.ingest(&ev);
        }
        let mut ui = host();
        ui.set_key_grab([z, x]);
        let keys = acc.take_input(&ui).keyboard.into_iter().map(|k| (k.physical_key, k.state)).collect::<Vec<_>>();
        let (down, up) = (ElementState::Pressed, ElementState::Released);
        assert_eq!(keys, [(x, down), (x, up), (z, down), (z, up)]);
    }

    /// 操作の次のフレームにはキーと IME を載せない (pointer と修飾キーは載る)。そのフレームは、続きの入力が無くても起こす。
    #[test]
    fn keys_wait_until_the_operation_is_drawn() {
        let ui = typing_host(&TextInputStyle::default());
        let a = PhysicalKey::Char('A');
        for operation in [left(ElementState::Pressed), press(PhysicalKey::Enter)] {
            for (key, next) in [(1, press(a)), (1, held(a)), (0, AppEvent::ImeCommit("あ".into()))] {
                let mut acc = InputAccumulator::new();
                acc.ingest(&operation);
                assert!(acc.take_input(&ui).input_backlog);
                for ev in [moved(3.0, 3.0), ctrl(true), next] {
                    acc.ingest(&ev);
                }
                let drawn = acc.take_input(&ui);
                assert!(drawn.pointer.pos.is_some() && drawn.pointer.modifiers.ctrl);
                assert!(drawn.keyboard.is_empty() && drawn.ime.is_empty() && drawn.input_backlog);
                let f = acc.take_input(&ui);
                assert_eq!((f.keyboard.len(), f.ime.len()), (key, 1 - key));
            }
        }
    }

    /// 欄を開くキー・欄の中の字・確定・その次のキーがまとめて届いても、ゆっくり打ったときと同じ所に届く。
    #[test]
    fn keys_around_a_field_reach_the_field_or_the_app() {
        #[derive(Default)]
        struct Model {
            renaming: bool,
            name: String,
            duplicated: usize,
        }
        let mut host: UiHost<Model> = UiHost::no_redraw();
        host.shortcut_map_mut().bind("rename", "F2");
        host.shortcut_map_mut().bind("duplicate", "D");
        let typed = |c: char| {
            let physical_key = PhysicalKey::Char(c.to_ascii_uppercase());
            AppEvent::Keyboard(KeyEvent { state: ElementState::Pressed, text: Some(c.into()), physical_key, repeat: false })
        };
        let mut acc = InputAccumulator::new();
        for ev in [press(PhysicalKey::F(2)), typed('d'), typed('o'), press(PhysicalKey::Enter), typed('d')] {
            acc.ingest(&ev);
        }
        let mut model = Model::default();
        loop {
            let input = acc.take_input(&host);
            let more = input.input_backlog;
            let screen = PhysicalSize { width: 100, height: 100 };
            host.frame(&mut model, &mut Scene::new(), screen, input, |m, ui| {
                if ui.take_shortcut("rename") {
                    ui.push_edit(Edit::mutate(|m: &mut Model| m.renaming = true));
                }
                if ui.take_shortcut("duplicate") {
                    ui.push_edit(Edit::mutate(|m: &mut Model| m.duplicated += 1));
                }
                if m.renaming {
                    let rect = Rect { x: 0.0, y: 0.0, w: 80.0, h: 20.0 };
                    let resp = ui.text_input_at_focused("name", rect, &m.name, &TextInputStyle::default(), |new| {
                        Edit::mutate(move |m: &mut Model| m.name = new)
                    });
                    if resp.committed {
                        ui.push_edit(Edit::mutate(|m: &mut Model| m.renaming = false));
                    }
                }
            });
            if !more {
                break;
            }
        }
        assert_eq!((model.renaming, model.name.as_str(), model.duplicated), (false, "do", 1));
    }

    /// キーを押した後のボタンの変化は次のフレーム: ドラッグ中の Esc は、続けてボタンを離しても、押したままのフレームで
    /// 読まれる。
    #[test]
    fn button_change_after_a_key_goes_to_next_frame() {
        let mut acc = InputAccumulator::new();
        for ev in [left(ElementState::Pressed), press(PhysicalKey::Escape), left(ElementState::Released)] {
            acc.ingest(&ev);
        }
        let frames = [(); 4].map(|()| {
            let f = acc.take_input(&host());
            (f.pointer.primary_pressed, f.pointer.primary_just_released, f.keyboard.len())
        });
        assert_eq!(frames, [(true, false, 0), (true, false, 0), (true, false, 1), (false, true, 0)]);
    }

    /// 修飾キーを先に押してからキーを押すのは、今まで通り 1 フレーム (修飾キー自身の押下は、分ける理由にならない)。
    #[test]
    fn modifier_press_before_key_stays_in_one_frame() {
        let mut acc = InputAccumulator::new();
        for ev in [press(PhysicalKey::Other(0)), ctrl(true), press(PhysicalKey::Tab)] {
            acc.ingest(&ev);
        }
        let f = acc.take_input(&host());
        assert!(f.pointer.modifiers.ctrl);
        assert_eq!(f.keyboard.len(), 2);
    }

    /// ボタンの変化が無ければ移動は今まで通り 1 フレームに畳む (持ち越さない)。
    #[test]
    fn moves_without_transition_coalesce() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&moved(1.0, 1.0));
        acc.ingest(&moved(2.0, 2.0));
        let f = acc.take_input(&host());
        assert_eq!(f.pointer.pos, Some((2.0, 2.0)));
        assert!(!f.input_backlog);
    }
}
