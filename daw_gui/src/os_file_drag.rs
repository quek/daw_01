//! r.md #141: daw_01 の中のドラッグを **OS のファイルドラッグ** に切り替えて、別プロセスの窓 (daw_plugin_host が出す
//! プラグインのエディタ窓 / ファイラ) へ素材ファイルを渡す。受け取る側から見るとファイラから落とされたのと同じデータになる。
//!
//! ドラッグ本体は winit の `start_drag` (`view/runner/os_file_drag.rs`) で、ここは押下の状態だけを持つ: いつ始めるか
//! ([`should_start_drag`]) と、「窓の外で押している」([`cursor_over_foreign_window`]。プラグインの窓の上の操作の推定にも使う)。

/// 本体窓の外 (= 他の窓の上) で主ボタンが押されているか。winit は押している間の pointer の位置を窓の外でも
/// 届けるので、runner が窓の内外と押下をここへ書く (`set_main_pointer_*`)。プラグインのエディタ (別の toplevel) の上の押下は
/// plugin_host が `EditorPointer` で知らせる (`set_editor_pointer`)。
mod pointer {
    use std::sync::atomic::{AtomicBool, Ordering};

    static MAIN_DOWN: AtomicBool = AtomicBool::new(false);
    /// この押下でまだ OS のドラッグを始めていない。
    static MAIN_FRESH: AtomicBool = AtomicBool::new(false);
    static MAIN_OUTSIDE: AtomicBool = AtomicBool::new(false);
    static EDITOR_DOWN: AtomicBool = AtomicBool::new(false);

    pub fn set_main_down(down: bool) {
        MAIN_DOWN.store(down, Ordering::Relaxed);
        MAIN_FRESH.store(down, Ordering::Relaxed);
    }

    pub fn take_fresh_press() -> bool {
        MAIN_FRESH.swap(false, Ordering::Relaxed)
    }

    pub fn set_main_outside(outside: bool) {
        MAIN_OUTSIDE.store(outside, Ordering::Relaxed);
    }

    pub fn set_editor(down: bool) {
        EDITOR_DOWN.store(down, Ordering::Relaxed);
    }

    pub fn primary_down() -> bool {
        MAIN_DOWN.load(Ordering::Relaxed) || EDITOR_DOWN.load(Ordering::Relaxed)
    }

    pub fn over_foreign() -> bool {
        (MAIN_DOWN.load(Ordering::Relaxed) && MAIN_OUTSIDE.load(Ordering::Relaxed)) || EDITOR_DOWN.load(Ordering::Relaxed)
    }
}

/// runner が本体窓の主ボタンの押下を知らせる。
pub fn set_main_pointer_down(down: bool) {
    pointer::set_main_down(down);
}

/// runner が pointer が本体窓の外にあるかを知らせる (押している間は窓の外の位置も届く)。
pub fn set_main_pointer_outside(outside: bool) {
    pointer::set_main_outside(outside);
}

/// plugin_host (入れ子の compositor) が、プラグインのエディタの上で主ボタンが押されているかを知らせる。
pub fn set_editor_pointer(down: bool) {
    pointer::set_editor(down);
}

/// アレンジのクリップ / セルのドラッグを、いま OS のドラッグにするか。
///
/// 動かし始めに 1 度だけ true (1 回の押下につき): 押している間の pointer は本体窓のもので、上に重なったプラグインの
/// エディタの上にいても本体窓の中の位置しか届かず、出たことを知る手段が無い (docs/plan_wayland_native.md §16 決定 5)。
/// winit の `start_drag` は keyboard focus のある seat を使うので、エディタから本体窓へ focus が移るのを待つ
/// (`main_focused`)。
pub fn should_start_drag(main_focused: bool) -> bool {
    main_focused && pointer::take_fresh_press()
}

/// カーソルの下が **自分以外の窓** で、かつ実際のマウスの主ボタンが押されているか。
///
/// 見るのは実ボタン (runner と plugin_host が知らせたもの) なので、headless (`--script`) や widget テストが
/// 合成した操作では true にならない。
pub fn cursor_over_foreign_window() -> bool {
    pointer::over_foreign()
}

/// 実際のマウスの主ボタンが押されているか。
pub fn primary_button_down() -> bool {
    pointer::primary_down()
}
