//! 窓なしの GPU の描画 ([`OffscreenRenderer`])。

use std::ops::{Deref, DerefMut};
use std::sync::{Condvar, Mutex, PoisonError};

use daw_ui_renderer::{OffscreenRenderer, RendererInitError};

/// 同時に開く device の数の上限。テストは CPU の数だけ並ぶので、絞らないと GPU の device を何十も同時に作る。
const MAX_DEVICES: usize = 4;

static OPEN: Mutex<usize> = Mutex::new(0);
static CLOSED: Condvar = Condvar::new();

struct Slot;

impl Slot {
    fn take() -> Self {
        let open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
        *CLOSED.wait_while(open, |n| *n >= MAX_DEVICES).unwrap_or_else(PoisonError::into_inner) += 1;
        Self
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        *OPEN.lock().unwrap_or_else(PoisonError::into_inner) -= 1;
        CLOSED.notify_one();
    }
}

/// 1 つのテストが使う描画。**1 つのテストで同時に 2 つ持たない** (上限で待ち合う)。
pub struct Gpu {
    renderer: OffscreenRenderer,
    /// `renderer` より後に drop する (field の宣言順)。
    _slot: Slot,
}

impl Deref for Gpu {
    type Target = OffscreenRenderer;
    fn deref(&self) -> &OffscreenRenderer {
        &self.renderer
    }
}

impl DerefMut for Gpu {
    fn deref_mut(&mut self) -> &mut OffscreenRenderer {
        &mut self.renderer
    }
}

/// 描画を作る。GPU の無い環境だけ `None` (呼び出し側は絵の検査を飛ばす)。GPU があるのに作れないときは panic する —
/// 飛ばすと、何も見ていないのに緑になる。
pub fn open(width: u32, height: u32) -> Option<Gpu> {
    let slot = Slot::take();
    match OffscreenRenderer::new(width, height) {
        Ok(renderer) => Some(Gpu { renderer, _slot: slot }),
        Err(RendererInitError::NoAdapter) => {
            eprintln!("GPU adapter が無いので、絵の検査を飛ばす");
            None
        }
        Err(e) => panic!("GPU はあるのに描画を作れない: {e}"),
    }
}
