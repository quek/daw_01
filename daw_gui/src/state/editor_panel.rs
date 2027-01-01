//! 本体の中に出しているプラグインエディタの絵 (runner が毎フレーム書く。`crate::editor_link`)。

use daw_ui_renderer::TextureHandle;

/// X 窓 1 枚の絵。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EditorPicture {
    pub texture: TextureHandle,
    /// プラグインが描いた大きさ (px)。
    pub size: (u32, u32),
}

/// エディタ 1 つ。
#[derive(Debug, Clone, PartialEq)]
pub struct EditorPanel {
    pub xid: u32,
    pub picture: EditorPicture,
    /// 開いているメニュー (下から上)。
    pub popups: Vec<EditorPopup>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct EditorPopup {
    pub xid: u32,
    /// 親 (エディタの本体か、1 つ前のメニュー)。
    pub parent: u32,
    /// 親の左上からの位置 (プラグインの px)。
    pub at: (i32, i32),
    pub picture: EditorPicture,
}

/// 本体の中のエディタへ送った入力の状態。断りの無いものを書くのは `view::editor_input`。
#[derive(Debug, Default)]
pub struct EditorInput {
    /// 最後に知らせた pointer の X 窓と、その左上からの位置。
    pub pointer: Option<(u32, (f64, f64))>,
    /// `pointer` の X 窓の、画面での左上と倍率。
    pub origin: (f32, f32, f32),
    /// ボタンを押し始めた X 窓 (全部離すまで、pointer はこの窓のもの)。
    pub pressed: Option<u32>,
    /// 押しているボタン (evdev の番号)。
    pub buttons: Vec<u32>,
    /// pointer が、最後のフレームに入力を受けるエディタの上にあった (他の所で押したままのドラッグでも)。
    pub over: bool,
    /// 自分のファイルのドラッグが、最後のフレームに乗っていた X 窓と、その左上からの位置。
    pub files: Option<(u32, (f64, f64))>,
    /// このフレームにエディタへ送る入力 (フレームの終わりに、キーの focus の後で送る)。
    pub outbox: Vec<editor_wire::ToShell>,
    /// このフレームに変わった、左右以外のボタン (evdev の番号、押したか)。UI は扱わないので runner が書く。
    pub others: Vec<(u32, bool)>,
    /// 最後のホイールが、目盛りの無いもの (タッチパッドなど) だった (runner が書く)。
    pub smooth_wheel: bool,
}
