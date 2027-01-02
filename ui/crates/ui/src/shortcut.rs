//! M8 Phase 30: keyboard shortcut。
//!
//! `Shortcut::parse("Ctrl+Shift+Z")` で文字列から構築できる。`ShortcutMap` に
//! `name -> Shortcut` を登録し、フレーム頭で keyboard_events と照合してマッチした
//! `name` を `Ui::pending_shortcuts` に積む。widget は `Ui::take_shortcut(name)` で
//! 1 度だけ消費する (pull 型)。
//!
//! global / context-sensitive の両立 (M14 Phase 57 で整備):
//! `Ui::set_typing_focus(true)` (text_input が focus 中に呼ぶ) が立った **次の**
//! フレームから、`ShortcutMap::is_typing_only(name)` が true な name は shortcut layer で
//! 消費されず、`keyboard_events` に残って focused widget に届く。これで「text_input focused 中に Delete 打鍵 → piano_roll の note 削除に
//! 流れてしまう」誤反応を防ぐ。undo/redo も欄の中の文字に効く (入力中の Ctrl+Z で曲の編集が
//! 戻らない)。tab navigation / escape / 保存は、典型テキストエディタでも global なので除外。
//!
//! **typing-only / repeatable は binding の属性であって library の知識ではない**
//! (daw_01 r.md #67)。 旧実装は `is_typing_only_shortcut(name)` という自由関数が
//! `"piano_roll.edit_lyric"` / `"daw.goto_timeline_home"` のような **アプリ固有の name** を
//! ハードコードしていた (= 汎用 UI library がドメイン知識を持つ SSoT 違反)。 いまは
//! [`ShortcutMap::set_typing_only`] / [`ShortcutMap::set_repeatable`] で **登録側が宣言** し、
//! library は宣言を引くだけになっている。例外は [`ShortcutMap::with_default_bindings`] の標準名 (`undo` / `redo` /
//! `tab_next` など) で、library の動作が名前に付いている。

use daw_ui_platform::{ElementState, KeyEvent, Modifiers, PhysicalKey};

/// `Shortcut::try_parse` の失敗内容。`spec` 全体と `reason` (短い説明) を保持する。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutParseError {
    pub spec: String,
    pub reason: String,
}

impl std::fmt::Display for ShortcutParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Shortcut::parse: {} in {:?}", self.reason, self.spec)
    }
}

impl std::error::Error for ShortcutParseError {}

/// shortcut spec (key + 修飾)。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Shortcut {
    pub key: PhysicalKey,
    pub mods: Modifiers,
}

impl Shortcut {
    #[must_use]
    pub fn new(key: PhysicalKey, mods: Modifiers) -> Self {
        Self { key, mods }
    }

    /// `"Ctrl+Shift+Z"` のような文字列を Shortcut に解釈する。
    /// 解釈不能な spec は `panic!` する (const literal / `with_default_bindings` のような
    /// 起動時 hard-coded spec 想定 = 起動時に検出されるべき)。
    ///
    /// runtime 由来の spec (ユーザ preference / config file / プラグイン入力) を
    /// 解釈する場合は `try_parse` を使うこと (panic を避けて Result で返す)。
    ///
    /// 受理する modifier トークン (大小無視):
    /// `Ctrl`, `Control`, `Shift`, `Alt`, `Super`, `Cmd`, `Logo`, `Win`
    ///
    /// 受理する key トークン:
    /// - 1 文字 alphabet: `Z` / `z` (大文字に正規化)
    /// - 1 桁数字: `0`..=`9`
    /// - 印字可能記号 (M9 P0-1): `/`, `;`, `,`, `.`, `-`, `=`, `[`, `]`, `\`, `'`, `` ` ``
    ///   (`+` は delimiter のため受理しない)
    /// - 特殊: `Esc` / `Escape`, `Enter` / `Return`, `Space`, `Tab`, `Backspace` / `BS`,
    ///   `Delete` / `Del`, `Home`, `End`, `PageUp`, `PageDown`, `Insert` / `Ins`,
    ///   `Up` / `ArrowUp`, `Down` / `ArrowDown`, `Left` / `ArrowLeft`, `Right` / `ArrowRight`
    /// - ファンクション: `F1` ..= `F24`
    #[must_use]
    pub fn parse(spec: &str) -> Self {
        Self::try_parse(spec).unwrap_or_else(|e| panic!("{e}"))
    }

    /// `parse` の Result 版。runtime 由来の spec を panic させずに解釈する。
    ///
    /// `Err(ShortcutParseError)` のケース:
    /// - `+` 区切りで空トークン (`"Ctrl++Z"`, `"+Z"` 等)
    /// - key トークンを 2 つ以上含む (`"A+B"` 等、modifier は除く)
    /// - key トークンが 1 つもない (`"Ctrl+Shift"` 等)
    /// - 受理されない key トークン (`"Ctrl+Foo"` 等)
    ///
    /// # Errors
    /// 上記のケースで `ShortcutParseError` を返す。
    pub fn try_parse(spec: &str) -> Result<Self, ShortcutParseError> {
        let mut mods = Modifiers::empty();
        let mut key: Option<PhysicalKey> = None;
        for part in spec.split('+') {
            let p = part.trim();
            if p.is_empty() {
                return Err(ShortcutParseError {
                    spec: spec.to_string(),
                    reason: "empty token".to_string(),
                });
            }
            let lower = p.to_ascii_lowercase();
            match lower.as_str() {
                "ctrl" | "control" => mods.ctrl = true,
                "shift" => mods.shift = true,
                "alt" => mods.alt = true,
                "super" | "cmd" | "logo" | "win" => mods.logo = true,
                _ => {
                    if key.is_some() {
                        return Err(ShortcutParseError {
                            spec: spec.to_string(),
                            reason: "multiple keys".to_string(),
                        });
                    }
                    key = Some(parse_key_token(p).map_err(|reason| ShortcutParseError {
                        spec: spec.to_string(),
                        reason,
                    })?);
                }
            }
        }
        let key = key.ok_or_else(|| ShortcutParseError {
            spec: spec.to_string(),
            reason: "no key".to_string(),
        })?;
        Ok(Self { key, mods })
    }

    /// `KeyEvent` (Pressed) と現在の修飾キー状態に対してマッチするか。
    #[must_use]
    pub fn matches(&self, ev: &KeyEvent, current_mods: Modifiers) -> bool {
        if !matches!(ev.state, ElementState::Pressed) {
            return false;
        }
        if !current_mods.matches(self.mods) {
            return false;
        }
        ev.physical_key == self.key
    }
}

fn parse_key_token(p: &str) -> Result<PhysicalKey, String> {
    let lower = p.to_ascii_lowercase();
    // 特殊キー (長いものから検査)
    match lower.as_str() {
        "esc" | "escape" => return Ok(PhysicalKey::Escape),
        "enter" | "return" => return Ok(PhysicalKey::Enter),
        "space" => return Ok(PhysicalKey::Space),
        "tab" => return Ok(PhysicalKey::Tab),
        "bs" | "backspace" => return Ok(PhysicalKey::Backspace),
        "del" | "delete" => return Ok(PhysicalKey::Delete),
        "home" => return Ok(PhysicalKey::Home),
        "end" => return Ok(PhysicalKey::End),
        "pageup" | "pgup" => return Ok(PhysicalKey::PageUp),
        "pagedown" | "pgdn" => return Ok(PhysicalKey::PageDown),
        "ins" | "insert" => return Ok(PhysicalKey::Insert),
        "up" | "arrowup" => return Ok(PhysicalKey::ArrowUp),
        "down" | "arrowdown" => return Ok(PhysicalKey::ArrowDown),
        "left" | "arrowleft" => return Ok(PhysicalKey::ArrowLeft),
        "right" | "arrowright" => return Ok(PhysicalKey::ArrowRight),
        _ => {}
    }
    // F1..=F24
    if let Some(n_str) = lower.strip_prefix('f')
        && let Ok(n) = n_str.parse::<u8>()
        && (1..=24).contains(&n)
    {
        return Ok(PhysicalKey::F(n));
    }
    // 1 文字 alphabet → Char(uppercased)
    if p.chars().count() == 1 {
        let c = p.chars().next().expect("len 1");
        if c.is_ascii_alphabetic() {
            return Ok(PhysicalKey::Char(c.to_ascii_uppercase()));
        }
        if c.is_ascii_digit() {
            // '0' = 0x30
            return Ok(PhysicalKey::Digit(c as u8 - b'0'));
        }
        // M9 P0-1: 印字可能記号 11 種 (`+` は delimiter のため除く)
        if matches!(c, '/' | ';' | ',' | '.' | '-' | '=' | '[' | ']' | '\\' | '\'' | '`') {
            return Ok(PhysicalKey::Char(c));
        }
    }
    Err(format!("unknown key token {p:?}"))
}

/// `name -> Shortcut` の登録テーブル。
///
/// 登録順 (= `bind` の順) を保持し、同じ Shortcut が複数登録された場合は **先勝ち**
/// (= 先に `bind` した name が `matches` で返る)。
///
/// キーの属性 (typing-only / repeatable) も name 単位でここが持つ。 どちらも
/// **binding を宣言する側 (アプリ) が決めるもの** で、 library がアプリ固有の name を知っていては
/// いけない (daw_01 r.md #67)。
#[derive(Debug, Default, Clone)]
pub struct ShortcutMap {
    entries: Vec<(Shortcut, &'static str)>,
    /// 場面 ([`Self::bind_in`]) の割り当て。
    scoped: Vec<(&'static str, Shortcut, &'static str)>,
    /// typing 中 (前フレームに `Ui::set_typing_focus(true)`) は global 消費せず
    /// `keyboard_events` に残す name。
    typing_only: std::collections::HashSet<&'static str>,
    /// OS auto-repeat (押しっぱなし) でも shortcut として発火してよい name。
    repeatable: std::collections::HashSet<&'static str>,
}

impl ShortcutMap {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// DAW で慣用される shortcut を一括登録した map。
    ///
    /// 登録される name (シンボリック識別子):
    /// - `"undo"` = Ctrl+Z
    /// - `"redo"` = Ctrl+Shift+Z (+ Ctrl+Y も登録)
    /// - `"cut"` = Ctrl+X
    /// - `"copy"` = Ctrl+C
    /// - `"paste"` = Ctrl+V
    /// - `"select_all"` = Ctrl+A
    /// - `"save"` = Ctrl+S
    /// - `"save_as"` = Ctrl+Shift+S
    /// - `"open"` = Ctrl+O
    /// - `"new"` = Ctrl+N
    /// - `"delete"` = Delete
    /// - `"escape"` = Escape
    /// - `"enter"` = Enter (typing-only: 入力欄の確定に譲る)
    /// - `"tab_next"` = Tab
    /// - `"tab_prev"` = Shift+Tab
    ///
    /// **note**: 修飾キーなしの矢印 (`Up` / `Down` / `Left` / `Right`) は **default binding せず**。
    /// shortcut layer は frame 頭で keyboard_events から consume するため、bind すると text_input
    /// 等の内部矢印キー処理 (cursor 移動) を奪ってしまう。矢印を bind したいアプリは
    /// [`ShortcutMap::set_typing_only`] を必ず併せて宣言すること (typing 中は text_input へ譲る)。
    #[must_use]
    pub fn with_default_bindings() -> Self {
        let mut m = Self::new();
        // typing 中はテキスト編集側に譲るもの (Enter は入力欄の確定)。
        for name in ["select_all", "delete", "cut", "copy", "paste", "undo", "redo", "enter"] {
            m.set_typing_only(name);
        }
        m.bind("undo", "Ctrl+Z");
        m.bind("redo", "Ctrl+Shift+Z");
        m.bind("redo", "Ctrl+Y");
        m.bind("cut", "Ctrl+X");
        m.bind("copy", "Ctrl+C");
        m.bind("paste", "Ctrl+V");
        m.bind("select_all", "Ctrl+A");
        m.bind("save", "Ctrl+S");
        m.bind("save_as", "Ctrl+Shift+S");
        m.bind("open", "Ctrl+O");
        m.bind("new", "Ctrl+N");
        m.bind("delete", "Delete");
        m.bind("escape", "Escape");
        // `ModalStyle::close_on_enter` の dialog が取る。
        m.bind("enter", "Enter");
        m.bind("tab_next", "Tab");
        m.bind("tab_prev", "Shift+Tab");
        m
    }

    /// `name` に `spec` で記述された shortcut を割り当てる。同 name が既登録でも追加 (multi-bind)。
    pub fn bind(&mut self, name: &'static str, spec: &str) {
        self.entries.push((Shortcut::parse(spec), name));
    }

    /// `scope` がキーを受け取っている間だけ効く割り当て。同じキーの [`Self::bind`] より先に取るので、キーが重なっていても
    /// それぞれの名前で届く (一覧を使っている間の `1` は一覧のもの、ほかの間の `1` はグリッドのもの)。いまの scope は
    /// [`crate::UiHost::set_key_scope`] が決める。
    pub fn bind_in(&mut self, scope: &'static str, name: &'static str, spec: &str) {
        self.scoped.push((scope, Shortcut::parse(spec), name));
    }

    /// `name` を **typing-only** に宣言する: 前フレームに `Ui::set_typing_focus(true)` が
    /// 立っていたフレームでは shortcut layer が消費せず `keyboard_events` に残し、
    /// focus 中の text widget に届くようにする。
    ///
    /// 立てるべきなのは「テキスト編集中は編集側の意味になるキー」。
    /// - `Ctrl+A` / `Delete` / `Ctrl+X` / `Ctrl+C` / `Ctrl+V` / `Ctrl+Z` / `Ctrl+Y` (既定 binding で宣言済)
    /// - `Home` / `End` / 矢印のような **非 char のカーソル移動キー** —
    ///   `bare_char_key` 判定に該当しないので、宣言しないと typing 中も global 発火して
    ///   text_input のカーソル移動が死ぬ。
    /// - 素キーの mode-toggle (daw_01 の `L` = 歌詞編集) — typing 中は文字として届く必要がある。
    ///
    /// 立てないもの: `Tab` / `Escape` / `Ctrl+S` 等、 典型テキスト
    /// エディタでも document 全体に効くもの。
    pub fn set_typing_only(&mut self, name: &'static str) {
        self.typing_only.insert(name);
    }

    /// `name` を **repeatable** に宣言する: OS の auto-repeat (押しっぱなし) でも
    /// shortcut として発火させる。
    ///
    /// 既定は非 repeatable。 shortcut は Delete / 複製のような **離散コマンド** に
    /// bind されるので、 repeat で連射されると「Delete 長押しでトラックが次々消える」
    /// 類の破壊的挙動になる (daw_01 r.md #43)。 連続適用が自然な nudge 系
    /// (矢印でノートを 1 グリッドずつ動かす等、 daw_01 r.md #67) だけ立てる。
    ///
    /// 1 フレームに複数回届いた repeat は [`crate::ui::Ui::take_shortcut_count`] で
    /// まとめて取り出す (取りこぼすと押しっぱなしの移動量が zoom / FPS で変わる)。
    pub fn set_repeatable(&mut self, name: &'static str) {
        self.repeatable.insert(name);
    }

    /// [`Self::set_typing_only`] で宣言済か。
    #[must_use]
    pub fn is_typing_only(&self, name: &str) -> bool {
        self.typing_only.contains(name)
    }

    /// [`Self::set_repeatable`] で宣言済か。
    #[must_use]
    pub fn allows_repeat(&self, name: &str) -> bool {
        self.repeatable.contains(name)
    }

    /// `name` の登録を全て削除。
    pub fn unbind(&mut self, name: &'static str) {
        self.entries.retain(|(_, n)| *n != name);
        self.scoped.retain(|(_, _, n)| *n != name);
    }

    /// `name` の登録を unbind してから新しい `spec` で bind し直す (preference 反映用)。
    pub fn rebind(&mut self, name: &'static str, spec: &str) {
        self.unbind(name);
        self.bind(name, spec);
    }

    /// `KeyEvent` + 現在 modifier に対して登録済 shortcut のうち先頭の name を返す (`scope` の割り当てが先)。
    #[must_use]
    pub fn matches(&self, ev: &KeyEvent, current_mods: Modifiers, scope: Option<&str>) -> Option<&'static str> {
        let own = self.scoped.iter().find(|(s, sc, _)| Some(*s) == scope && sc.matches(ev, current_mods));
        if let Some((_, _, name)) = own {
            return Some(*name);
        }
        for (sc, name) in &self.entries {
            if sc.matches(ev, current_mods) {
                return Some(*name);
            }
        }
        None
    }

    /// 登録一覧 (UI 表示や preference エクスポート用)。
    pub fn iter(&self) -> impl Iterator<Item = (&Shortcut, &&'static str)> + '_ {
        self.entries.iter().map(|(s, n)| (s, n))
    }

    /// `name` で登録された最初の shortcut の表記文字列 (menu 右端の "Ctrl+Z" 表示用)。
    #[must_use]
    pub fn display_for(&self, name: &'static str) -> Option<String> {
        let (sc, _) = self.entries.iter().find(|(_, n)| *n == name)?;
        Some(format_shortcut(*sc))
    }
}

/// `Shortcut` を表記文字列に戻す ("Ctrl+Shift+Z" 形式)。
fn format_shortcut(sc: Shortcut) -> String {
    let mut s = String::new();
    if sc.mods.ctrl {
        s.push_str("Ctrl+");
    }
    if sc.mods.shift {
        s.push_str("Shift+");
    }
    if sc.mods.alt {
        s.push_str("Alt+");
    }
    if sc.mods.logo {
        s.push_str("Cmd+");
    }
    s.push_str(&format_key(sc.key));
    s
}

fn format_key(k: PhysicalKey) -> String {
    match k {
        PhysicalKey::Escape => "Esc".into(),
        PhysicalKey::Enter => "Enter".into(),
        PhysicalKey::NumpadEnter => "NumpadEnter".into(),
        PhysicalKey::Space => "Space".into(),
        PhysicalKey::Tab => "Tab".into(),
        PhysicalKey::Backspace => "Backspace".into(),
        PhysicalKey::Delete => "Delete".into(),
        PhysicalKey::Home => "Home".into(),
        PhysicalKey::End => "End".into(),
        PhysicalKey::PageUp => "PageUp".into(),
        PhysicalKey::PageDown => "PageDown".into(),
        PhysicalKey::Insert => "Insert".into(),
        PhysicalKey::ArrowUp => "Up".into(),
        PhysicalKey::ArrowDown => "Down".into(),
        PhysicalKey::ArrowLeft => "Left".into(),
        PhysicalKey::ArrowRight => "Right".into(),
        PhysicalKey::Char(c) => c.to_string(),
        PhysicalKey::Digit(n) => char::from(b'0' + n).to_string(),
        PhysicalKey::F(n) => format!("F{n}"),
        PhysicalKey::Other(n) => format!("Other({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use daw_ui_platform::ElementState;

    fn key(physical: PhysicalKey) -> KeyEvent {
        KeyEvent {
            state: ElementState::Pressed,
            text: None,
            physical_key: physical, repeat: false
        }
    }

    /// 場面のキーは、その間だけ、同じキーのいつものものより先に取る。
    #[test]
    fn a_scope_takes_its_key_first() {
        let mut m = ShortcutMap::new();
        m.bind("grid", "1");
        m.bind_in("list", "tag", "1");
        let hit = |scope| m.matches(&key(PhysicalKey::Digit(1)), Modifiers::empty(), scope);
        assert_eq!((hit(None), hit(Some("list")), hit(Some("other"))), (Some("grid"), Some("tag"), Some("grid")));
    }

    #[test]
    fn parse_simple_alphabet() {
        let sc = Shortcut::parse("Ctrl+Z");
        assert_eq!(sc.key, PhysicalKey::Char('Z'));
        assert!(sc.mods.ctrl && !sc.mods.shift && !sc.mods.alt && !sc.mods.logo);
    }

    #[test]
    fn parse_lowercase_token_normalized() {
        let sc = Shortcut::parse("ctrl+shift+z");
        assert_eq!(sc.key, PhysicalKey::Char('Z'));
        assert!(sc.mods.ctrl && sc.mods.shift);
    }

    #[test]
    fn parse_special_keys() {
        assert_eq!(Shortcut::parse("Tab").key, PhysicalKey::Tab);
        assert_eq!(Shortcut::parse("Shift+Tab").key, PhysicalKey::Tab);
        assert_eq!(Shortcut::parse("Up").key, PhysicalKey::ArrowUp);
        assert_eq!(Shortcut::parse("ArrowDown").key, PhysicalKey::ArrowDown);
        assert_eq!(Shortcut::parse("Delete").key, PhysicalKey::Delete);
        assert_eq!(Shortcut::parse("F12").key, PhysicalKey::F(12));
        assert_eq!(Shortcut::parse("Cmd+Q").key, PhysicalKey::Char('Q'));
        assert!(Shortcut::parse("Cmd+Q").mods.logo);
    }

    #[test]
    fn shortcut_matches_pressed_with_mods() {
        let sc = Shortcut::parse("Ctrl+Z");
        let ev = key(PhysicalKey::Char('Z'));
        let mods = Modifiers { ctrl: true, ..Modifiers::empty() };
        assert!(sc.matches(&ev, mods));

        // released は match しない
        let mut released = ev.clone();
        released.state = ElementState::Released;
        assert!(!sc.matches(&released, mods));

        // 修飾不一致は match しない
        assert!(!sc.matches(&ev, Modifiers::empty()));
        let other = Modifiers { ctrl: true, shift: true, ..Modifiers::empty() };
        assert!(!sc.matches(&ev, other));
    }

    #[test]
    fn map_returns_first_match() {
        let mut m = ShortcutMap::new();
        m.bind("undo", "Ctrl+Z");
        m.bind("redo", "Ctrl+Shift+Z");
        let mods_ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let mods_ctrl_shift = Modifiers { ctrl: true, shift: true, ..Modifiers::empty() };
        assert_eq!(
            m.matches(&key(PhysicalKey::Char('Z')), mods_ctrl, None),
            Some("undo"),
        );
        assert_eq!(
            m.matches(&key(PhysicalKey::Char('Z')), mods_ctrl_shift, None),
            Some("redo"),
        );
    }

    #[test]
    fn unbind_removes_all_aliases() {
        let mut m = ShortcutMap::with_default_bindings();
        // redo は Ctrl+Shift+Z と Ctrl+Y の 2 alias 登録されている
        let mods_ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let mods_ctrl_shift = Modifiers { ctrl: true, shift: true, ..Modifiers::empty() };
        assert_eq!(
            m.matches(&key(PhysicalKey::Char('Y')), mods_ctrl, None),
            Some("redo"),
        );
        m.unbind("redo");
        assert!(m.matches(&key(PhysicalKey::Char('Y')), mods_ctrl, None).is_none());
        assert!(m.matches(&key(PhysicalKey::Char('Z')), mods_ctrl_shift, None).is_none());
    }

    #[test]
    fn rebind_replaces_keep_others() {
        let mut m = ShortcutMap::with_default_bindings();
        m.rebind("save", "Ctrl+Shift+S");
        let mods_ctrl = Modifiers { ctrl: true, ..Modifiers::empty() };
        let mods_ctrl_shift = Modifiers { ctrl: true, shift: true, ..Modifiers::empty() };
        // 旧 Ctrl+S はもう save にマッチしない
        assert!(m.matches(&key(PhysicalKey::Char('S')), mods_ctrl, None).is_none());
        // 新 Ctrl+Shift+S が save にマッチ (save_as より先勝ち or 同列)
        // ※ rebind は entries の末尾に追加される。save_as の Ctrl+Shift+S が先に登録されている。
        // よって matches は "save_as" を返す。これは「先勝ち」の仕様通り。
        let n = m.matches(&key(PhysicalKey::Char('S')), mods_ctrl_shift, None);
        assert!(n == Some("save_as") || n == Some("save"), "got {n:?}");
    }

    #[test]
    fn display_for_returns_canonical_string() {
        let mut m = ShortcutMap::new();
        m.bind("undo", "ctrl+z");
        assert_eq!(m.display_for("undo").as_deref(), Some("Ctrl+Z"));
        m.bind("redo", "Ctrl+Shift+Z");
        assert_eq!(m.display_for("redo").as_deref(), Some("Ctrl+Shift+Z"));
    }

    // -------- M9 P0-1: 記号キー受理 + try_parse --------

    #[test]
    fn parse_punctuation_keys() {
        // 11 種すべて Char(c) として解釈される (modifier なし)
        for (spec, expected_char) in [
            ("/", '/'),
            (";", ';'),
            (",", ','),
            (".", '.'),
            ("-", '-'),
            ("=", '='),
            ("[", '['),
            ("]", ']'),
            ("\\", '\\'),
            ("'", '\''),
            ("`", '`'),
        ] {
            let sc = Shortcut::parse(spec);
            assert_eq!(sc.key, PhysicalKey::Char(expected_char), "spec {spec:?}");
            assert!(sc.mods.is_empty(), "spec {spec:?} should have no modifiers");
        }
    }

    #[test]
    fn try_parse_succeeds_for_punctuation_with_modifier() {
        let sc = Shortcut::try_parse("Ctrl+Shift+/").expect("valid");
        assert_eq!(sc.key, PhysicalKey::Char('/'));
        assert!(sc.mods.ctrl && sc.mods.shift);
    }

    #[test]
    fn try_parse_returns_error_for_unknown_token() {
        let err = Shortcut::try_parse("Ctrl+Foo").expect_err("unknown token");
        assert_eq!(err.spec, "Ctrl+Foo");
        assert!(err.reason.contains("unknown key"), "got {err}");
    }

    #[test]
    fn try_parse_returns_error_for_empty_token() {
        let err = Shortcut::try_parse("Ctrl++Z").expect_err("empty token");
        assert_eq!(err.spec, "Ctrl++Z");
        assert_eq!(err.reason, "empty token");
    }

    #[test]
    fn try_parse_returns_error_for_no_key() {
        let err = Shortcut::try_parse("Ctrl+Shift").expect_err("no key");
        assert_eq!(err.spec, "Ctrl+Shift");
        assert_eq!(err.reason, "no key");
    }

    #[test]
    fn try_parse_returns_error_for_multiple_keys() {
        let err = Shortcut::try_parse("A+B").expect_err("two keys");
        assert_eq!(err.reason, "multiple keys");
    }

    #[test]
    fn parse_panics_for_unknown_token() {
        // const literal 用 path: 不正 spec は panic する
        let result = std::panic::catch_unwind(|| Shortcut::parse("Ctrl+???"));
        assert!(result.is_err(), "expected panic on unknown token");
    }

    #[test]
    fn display_for_punctuation_round_trips() {
        let mut m = ShortcutMap::new();
        m.bind("toggle_help", "Shift+/");
        assert_eq!(m.display_for("toggle_help").as_deref(), Some("Shift+/"));
        m.bind("focus_next_pane", "`");
        assert_eq!(m.display_for("focus_next_pane").as_deref(), Some("`"));
    }

    #[test]
    fn punctuation_shortcut_matches_key_event() {
        let sc = Shortcut::parse("Shift+/");
        let ev = key(PhysicalKey::Char('/'));
        let mods = Modifiers { shift: true, ..Modifiers::empty() };
        assert!(sc.matches(&ev, mods));
    }
}
