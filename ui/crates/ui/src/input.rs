//! 入力状態 — `AppEvent` を蓄積してフレーム毎に Ui に渡す形にする。

use std::collections::VecDeque;
use std::path::PathBuf;

use daw_ui_platform::{AppEvent, ElementState, KeyEvent, Modifiers, MouseButton, PhysicalPosition, ScrollDelta};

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
    /// ボタンの変化の後に pointer が動いてから届いた event が、次のフレームへ持ち越されている
    /// ([`InputAccumulator`] の doc)。`UiHost::frame` はこれが立っていると次のフレームを起こす。
    pub input_backlog: bool,
    /// このフレームの時刻。widget の弾道やクリックの間隔はこれで測る (`Ui::now`)。`None` = 今。実時間で進まない
    /// 描画 (動画の書き出し) は、出すコマの時刻を渡す。
    pub now: Option<std::time::Instant>,
}

/// 連続フレームをまたいで保持する入力状態。
///
/// **ボタンの変化 (press / release) は、それが起きた位置と同じフレームに載せる。** 変化が積まれた
/// 後に pointer が動いたら (位置の違う移動 / 窓から出た)、その event から先は **種類を問わず全部**
/// `backlog` に順に溜め、次の `take_input` で取り出した後に取り込み直す。描画が重いと「離す → 別の場所へ
/// 動かす」が同じフレームに入り、1 つの `pos` に畳むと release のフレームが離した後の位置を
/// 指す。ドラッグ系 widget はそこを「離した位置」として値を確定するので、離した後の移動まで
/// ドラッグ量に足されていた (数値欄のドラッグで変調の深さが下限に張り付いた)。
///
/// - 動いていなければ分けない: 同じ位置の press + release (速いクリック) は今まで通り 1 フレーム。
///   連打で backlog が伸びて入力が遅れ続けることもない。
/// - 持ち越し始めたらキー / IME / 修飾キー / file drag も持ち越す: pointer より後に押したキーが、
///   pointer より前のフレームで (古い選択やフォーカスに) 効かないように順序を保つ。
/// - 持ち越し中の連続した移動は最後の 1 つに畳む (backlog の長さはボタンの変化の数で決まる)。
///
/// **修飾キーも同じ**: フレームの修飾キーは 1 つ (`PointerFrame::modifiers`) で、ショートカット・
/// Ctrl+クリック・Ctrl+ホイールはそれで読む。押したキー / ボタンの変化 / ホイールが積まれた後に
/// 修飾キーが変わったら、そこから先を持ち越す。畳むと「Ctrl を押す → Tab → Ctrl を離す」が
/// 1 フレームに入ったとき、Tab が Ctrl なしで照合される (Ctrl+Tab がランチャーの Tab になった)。
///
/// **Ctrl / Alt / Logo を押したまま続けて打ったキーは、1 フレームに 1 つ**。ショートカットは選択や clipboard を
/// 変え、変更はフレームの末尾で効く。同じフレームに載せると、次のショートカットが前の結果を見ずに走る
/// (「Ctrl+C → Ctrl+V」はその前に写したものを貼り、続けた Ctrl+Z は 1 回ぶんしか戻らなかった)。
/// 文字の入力は分けない (描画が重いと遅れていく)。
///
/// bool は primary / secondary の press / release transition + 押下中 (`PointerFrame` と同じ
/// canonical な pointer state) と file drag の有無で、`struct_excessive_bools` は allow。
#[allow(clippy::struct_excessive_bools)]
#[derive(Debug, Default)]
pub struct InputAccumulator {
    cur_pos: Option<(f32, f32)>,
    primary_pressed: bool,
    pending_just_pressed: bool,
    pending_just_released: bool,
    pending_secondary_just_pressed: bool,
    pending_secondary_just_released: bool,
    secondary_pressed: bool,
    pending_keys: Vec<KeyEvent>,
    pending_ime: Vec<ImeEvent>,
    /// 直近の `AppEvent::ModifiersChanged` で受け取った修飾キー状態。
    /// フレームをまたいで持続する (next ModifiersChanged まで現状維持)。
    modifiers: Modifiers,
    /// このフレーム内に蓄積されたスクロール量 (物理 px、`take_input` で reset)。
    accumulated_scroll: (f32, f32),
    /// M8 Phase 32: このフレームに drop された file 群 (`take_input` で `FrameInput::file_drop` に
    /// 移される)。winit は file を 1 つずつ通知するのでここで蓄積。
    pending_file_drops: Vec<PathBuf>,
    /// `pending_file_drops` の drop 位置 (drop event が運ぶか、直近の drag の位置)。
    pending_file_drop_pos: Option<(f32, f32)>,
    /// OS の file drag が窓の上にある間 true (フレーム間で持続)。
    file_drag_active: bool,
    /// file drag の最後の位置。pointer とは別に持つ (drag 中は OS が pointer を握る)。
    file_drag_pos: Option<(f32, f32)>,
    /// このフレームのボタンの変化の後に pointer が動いてから届いた event (型の doc)。
    backlog: VecDeque<AppEvent>,
}

impl InputAccumulator {
    pub fn new() -> Self {
        Self::default()
    }

    /// 受け取った中で最新の修飾キー (まだフレームへ渡していない分も含む)。フレームを通さず platform の event を
    /// 直接さばくホスト側のドラッグが使う。
    #[must_use]
    pub fn latest_modifiers(&self) -> Modifiers {
        self.backlog
            .iter()
            .rev()
            .find_map(|ev| if let AppEvent::ModifiersChanged(m) = ev { Some(*m) } else { None })
            .unwrap_or(self.modifiers)
    }

    /// プラットフォームから受け取ったイベントを取り込む。
    pub fn ingest(&mut self, ev: &AppEvent) {
        if !self.backlog.is_empty()
            || (self.has_button_transition() && self.moves_pointer(ev))
            || (self.reads_modifiers() && self.changes_modifiers(ev))
            || (self.has_key_press() && self.is_next_chord(ev))
        {
            self.defer(ev);
            return;
        }
        match ev {
            AppEvent::PointerMoved(PhysicalPosition { x, y }) => {
                self.cur_pos = Some((*x as f32, *y as f32));
            }
            AppEvent::PointerLeft => {
                self.cur_pos = None;
            }
            AppEvent::PointerInput { button: MouseButton::Left, state } => match state {
                ElementState::Pressed => {
                    if !self.primary_pressed {
                        self.pending_just_pressed = true;
                    }
                    self.primary_pressed = true;
                }
                ElementState::Released => {
                    if self.primary_pressed {
                        self.pending_just_released = true;
                    }
                    self.primary_pressed = false;
                }
            },
            AppEvent::PointerInput { button: MouseButton::Right, state } => match state {
                ElementState::Pressed => {
                    if !self.secondary_pressed {
                        self.pending_secondary_just_pressed = true;
                    }
                    self.secondary_pressed = true;
                }
                ElementState::Released => {
                    if self.secondary_pressed {
                        self.pending_secondary_just_released = true;
                    }
                    self.secondary_pressed = false;
                }
            },
            AppEvent::Scroll(delta) => {
                let (dx, dy) = match delta {
                    ScrollDelta::Lines { x, y } => (x * LINE_HEIGHT_PX, y * LINE_HEIGHT_PX),
                    ScrollDelta::Pixels { x, y } => (*x as f32, *y as f32),
                };
                self.accumulated_scroll.0 += dx;
                self.accumulated_scroll.1 += dy;
            }
            AppEvent::Keyboard(key) => {
                // フレーム間蓄積。order を保つために push 順で並べる。
                self.pending_keys.push(key.clone());
            }
            AppEvent::ImePreedit { text, cursor } => {
                self.pending_ime.push(ImeEvent::Preedit {
                    text: text.clone(),
                    cursor: *cursor,
                });
            }
            AppEvent::ImeCommit(text) => {
                self.pending_ime.push(ImeEvent::Commit(text.clone()));
            }
            AppEvent::ModifiersChanged(m) => {
                self.modifiers = *m;
            }
            AppEvent::FileDragEntered { pos } => {
                self.file_drag_active = true;
                if let Some(p) = pos {
                    self.file_drag_pos = Some((p.x as f32, p.y as f32));
                }
            }
            AppEvent::FileDragMoved { pos } => {
                self.file_drag_pos = Some((pos.x as f32, pos.y as f32));
            }
            AppEvent::FileDragDropped { paths, pos } => {
                if let Some(p) = pos {
                    self.file_drag_pos = Some((p.x as f32, p.y as f32));
                }
                self.pending_file_drop_pos = self.file_drag_pos;
                self.pending_file_drops.extend(paths.iter().cloned());
                self.file_drag_active = false;
                self.file_drag_pos = None;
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
                if self.primary_pressed {
                    self.pending_just_released = true;
                }
                self.primary_pressed = false;
                if self.secondary_pressed {
                    self.pending_secondary_just_released = true;
                }
                self.secondary_pressed = false;
            }
            _ => {}
        }
    }

    /// `ev` が pointer の位置を変えるか (ボタンの変化の後なら次のフレームへ持ち越す起点)。
    fn moves_pointer(&self, ev: &AppEvent) -> bool {
        match ev {
            AppEvent::PointerMoved(PhysicalPosition { x, y }) => self.cur_pos != Some((*x as f32, *y as f32)),
            AppEvent::PointerLeft => self.cur_pos.is_some(),
            _ => false,
        }
    }

    /// `ev` が修飾キーの状態を変えるか。
    fn changes_modifiers(&self, ev: &AppEvent) -> bool {
        matches!(ev, AppEvent::ModifiersChanged(m) if *m != self.modifiers)
    }

    /// このフレームに、今の修飾キーと組みで読まれる入力 (押したキー / ボタンの変化 / ホイール) が積まれているか。
    fn reads_modifiers(&self) -> bool {
        self.has_button_transition() || self.accumulated_scroll != (0.0, 0.0) || self.has_key_press()
    }

    fn has_key_press(&self) -> bool {
        self.pending_keys.iter().any(|k| k.state == ElementState::Pressed)
    }

    /// `ev` が、Ctrl / Alt / Logo を押したまま新しく押したキーか (押しっぱなしの repeat は数えない)。
    fn is_next_chord(&self, ev: &AppEvent) -> bool {
        (self.modifiers.ctrl || self.modifiers.alt || self.modifiers.logo)
            && matches!(ev, AppEvent::Keyboard(k) if k.state == ElementState::Pressed && !k.repeat)
    }

    /// 次のフレームへ持ち越す。続けて来た移動は最後の 1 つだけ残す (途中の位置はどのフレームにも載らない)。
    fn defer(&mut self, ev: &AppEvent) {
        if matches!(ev, AppEvent::PointerMoved(_))
            && let Some(last @ AppEvent::PointerMoved(_)) = self.backlog.back_mut()
        {
            *last = ev.clone();
            return;
        }
        self.backlog.push_back(ev.clone());
    }

    fn has_button_transition(&self) -> bool {
        self.pending_just_pressed
            || self.pending_just_released
            || self.pending_secondary_just_pressed
            || self.pending_secondary_just_released
    }

    /// pointer / keyboard / ime / file drop をまとめて取り出す。`UiHost::frame` への引数として渡す。
    /// フレームに載せる分を全部取り出してリセットしてから、持ち越していた event を取り込み直す
    /// (また区切りが来ればそこで止まる)。取り込み直すのは必ず取り出した後: 先にすると、持ち越した
    /// キー / IME / file drop が今のフレームの側に載る。
    ///
    /// **1 フレームに 1 回だけ呼ぶ**。持ち越した event は呼ぶたびに次の snapshot へ進むので、2 回
    /// 呼ぶと持ち越した press / release が 2 回目の側に載り、1 回目を読んだ処理が見落とす。
    pub fn take_input(&mut self) -> FrameInput {
        let pointer = PointerFrame {
            pos: self.cur_pos,
            primary_just_pressed: self.pending_just_pressed,
            primary_just_released: self.pending_just_released,
            primary_pressed: self.primary_pressed,
            secondary_just_pressed: self.pending_secondary_just_pressed,
            secondary_just_released: self.pending_secondary_just_released,
            secondary_pressed: self.secondary_pressed,
            modifiers: self.modifiers,
            scroll_delta: self.accumulated_scroll,
        };
        self.pending_just_pressed = false;
        self.pending_just_released = false;
        self.pending_secondary_just_pressed = false;
        self.pending_secondary_just_released = false;
        self.accumulated_scroll = (0.0, 0.0);
        let file_drop = if self.pending_file_drops.is_empty() {
            None
        } else {
            let position = self.pending_file_drop_pos.take().or(pointer.pos).unwrap_or((0.0, 0.0));
            Some(DroppedFiles {
                paths: std::mem::take(&mut self.pending_file_drops),
                position,
            })
        };
        let file_hover = if self.file_drag_active {
            self.file_drag_pos.or(pointer.pos)
        } else {
            None
        };
        let input = FrameInput {
            pointer,
            keyboard: std::mem::take(&mut self.pending_keys),
            ime: std::mem::take(&mut self.pending_ime),
            file_drop,
            file_hover,
            // 取り込み直す分は、まだどのフレームにも載っていない (次のフレームが要る)。
            input_backlog: !self.backlog.is_empty(),
            now: None,
        };
        for ev in std::mem::take(&mut self.backlog) {
            self.ingest(&ev);
        }
        input
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_ui_platform::PhysicalKey;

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

        let f1 = acc.take_input();
        assert_eq!(f1.pointer.pos, Some((10.0, 10.0)));
        assert!(f1.pointer.primary_just_pressed && f1.pointer.primary_pressed);
        assert!(f1.input_backlog);

        let f2 = acc.take_input();
        assert_eq!(f2.pointer.pos, Some((30.0, 10.0)), "release のフレームは離した位置");
        assert!(f2.pointer.primary_just_released && !f2.pointer.primary_pressed);
        assert!(f2.input_backlog);

        let f3 = acc.take_input();
        assert_eq!(f3.pointer.pos, Some((300.0, 300.0)));
        assert!(!f3.pointer.primary_just_pressed && !f3.pointer.primary_just_released);
        assert!(!f3.input_backlog);
    }

    /// 動かずに押して離す (速いクリック) は今まで通り 1 フレームに載る。連打しても溜まらない。
    #[test]
    fn click_without_move_stays_in_one_frame() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&moved(5.0, 5.0));
        for _ in 0..3 {
            acc.ingest(&left(ElementState::Pressed));
            acc.ingest(&left(ElementState::Released));
        }
        let f = acc.take_input();
        assert!(f.pointer.primary_just_pressed && f.pointer.primary_just_released);
        assert!(!f.pointer.primary_pressed);
        assert!(!f.input_backlog);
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
        assert_eq!(acc.backlog.len(), 3, "移動 50 回は 1 つに畳む");

        let f1 = acc.take_input();
        assert_eq!(f1.pointer.pos, Some((5.0, 5.0)));
        assert!(!f1.pointer.modifiers.ctrl, "後から押した Ctrl は click のフレームに付かない");
        assert!(f1.keyboard.is_empty(), "後から押したキーは click のフレームに載らない");
        assert!(f1.input_backlog);

        let f2 = acc.take_input();
        assert_eq!(f2.pointer.pos, Some((149.0, 100.0)));
        assert!(f2.pointer.modifiers.ctrl);
        assert_eq!(f2.keyboard.len(), 1);
        assert!(!f2.input_backlog);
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

        let f1 = acc.take_input();
        assert!(f1.pointer.modifiers.ctrl, "Tab は Ctrl を押したまま照合される");
        assert_eq!(f1.keyboard.len(), 2);
        assert!(f1.input_backlog);

        let f2 = acc.take_input();
        assert!(!f2.pointer.modifiers.ctrl);
        assert!(f2.keyboard.is_empty());
        assert!(!f2.input_backlog);
    }

    /// Ctrl+ホイールの直後に Ctrl を離しても、そのホイールは Ctrl つきのフレームに載る。
    #[test]
    fn modifier_release_after_scroll_goes_to_next_frame() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&ctrl(true));
        acc.ingest(&AppEvent::Scroll(ScrollDelta::Lines { x: 0.0, y: -1.0 }));
        acc.ingest(&ctrl(false));
        let f1 = acc.take_input();
        assert!(f1.pointer.modifiers.ctrl);
        assert!(f1.pointer.scroll_delta.1 < 0.0);
        assert!(!acc.take_input().pointer.modifiers.ctrl);
    }

    /// Ctrl を押したまま続けて打ったキーは 1 つずつ別のフレームに載る (次のショートカットが前の結果を見る)。
    /// 押しっぱなしの repeat と、修飾キーなしの文字は分けない。
    #[test]
    fn chords_in_a_row_get_their_own_frames() {
        let press = |k| key(PhysicalKey::Char(k), ElementState::Pressed);
        let repeat = AppEvent::Keyboard(KeyEvent {
            state: ElementState::Pressed,
            text: None,
            physical_key: PhysicalKey::Char('V'),
            repeat: true,
        });
        let frames = |events: &[AppEvent]| {
            let mut acc = InputAccumulator::new();
            for ev in events {
                acc.ingest(ev);
            }
            let mut frames = Vec::new();
            loop {
                let f = acc.take_input();
                frames.push(f.keyboard.iter().map(|k| k.physical_key).collect::<Vec<_>>());
                if !f.input_backlog {
                    return frames;
                }
            }
        };
        let (c, v) = (PhysicalKey::Char('C'), PhysicalKey::Char('V'));
        let release_c = key(c, ElementState::Released);
        let chords = frames(&[ctrl(true), press('C'), release_c, press('V'), repeat.clone(), repeat, press('C')]);
        assert_eq!(chords, [vec![c, c], vec![v, v, v], vec![c]]);
        assert_eq!(frames(&[press('C'), press('V')]), [vec![c, v]]);
    }

    /// 修飾キーを先に押してからキーを押すのは、今まで通り 1 フレーム。
    #[test]
    fn modifier_press_before_key_stays_in_one_frame() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&ctrl(true));
        acc.ingest(&key(PhysicalKey::Tab, ElementState::Pressed));
        let f = acc.take_input();
        assert!(f.pointer.modifiers.ctrl);
        assert_eq!(f.keyboard.len(), 1);
        assert!(!f.input_backlog);
    }

    /// ボタンの変化が無ければ移動は今まで通り 1 フレームに畳む (持ち越さない)。
    #[test]
    fn moves_without_transition_coalesce() {
        let mut acc = InputAccumulator::new();
        acc.ingest(&moved(1.0, 1.0));
        acc.ingest(&moved(2.0, 2.0));
        let f = acc.take_input();
        assert_eq!(f.pointer.pos, Some((2.0, 2.0)));
        assert!(!f.input_backlog);
    }
}
