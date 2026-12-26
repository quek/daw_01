//! RT worker に使わせる論理 CPU の絞り込み。

/// これより少ない論理 CPU では 1 本も空けない (音に使える分が無くなる)。
pub const MIN_CPUS_TO_SPARE: usize = 3;

/// 今のスレッド (RT worker) が使う論理 CPU から 1 本 (番号の一番大きい物) を外し、通常優先度のスレッドに残す。使える
/// CPU が [`MIN_CPUS_TO_SPARE`] 本より少なければ何もしない。`DAW_PIN_WORKERS=0` でも何もしない。
///
/// RT worker は使い切れるだけ CPU を使うので、全部の論理 CPU に載せると、重い曲で GUI や compositor が最大 1 秒近く
/// 走れない (実測は `docs/plan_anticipative_render.md`)。
pub fn spare_one_cpu() {
    if !pinning_enabled() {
        return;
    }
    // SAFETY: 局所の cpu_set_t を読み書きするだけ。pid 0 = 呼んだスレッド自身。失敗したら元の集合のまま。
    unsafe {
        let mut set: libc::cpu_set_t = std::mem::zeroed();
        let size = std::mem::size_of::<libc::cpu_set_t>();
        if libc::sched_getaffinity(0, size, &raw mut set) != 0 || (libc::CPU_COUNT(&set) as usize) < MIN_CPUS_TO_SPARE {
            return;
        }
        if let Some(last) = (0..libc::CPU_SETSIZE as usize).rev().find(|&c| libc::CPU_ISSET(c, &set)) {
            libc::CPU_CLR(last, &mut set);
            libc::sched_setaffinity(0, size, &raw const set);
        }
    }
}

/// RT worker の CPU を制限するか (`DAW_PIN_WORKERS=0` で外せる: A/B と、制限が合わない環境の逃げ道)。
#[must_use]
pub fn pinning_enabled() -> bool {
    std::env::var("DAW_PIN_WORKERS").as_deref() != Ok("0")
}
