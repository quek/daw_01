//! Launchpad Pro MK3 でセッションを操作する smoke test (`docs/plan_midi_devices_launchpad.md`)。
//!
//! `tests/scripts/launchpad_session.js` を `daw_gui --script` で headless 実行する。JS は仮想の Launchpad を
//! つなぎ、DAW ポートから届くのと同じバイト列でパッド / ボタンを押して、Song (セルの主導権 / ノート / セル) と
//! LED (送るはずだったもの) と再生状態を assert する (exit code 0 で pass)。daw_audio まで起こすので、
//! パッドから撃った操作が engine への送信まで通る。

use crate::script;

#[test]
fn launchpad_session_via_script() {
    script::run("launchpad_session.js", &[]);
}
