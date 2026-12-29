//! オーディオデバイスの層 (r.md #156、設計は `docs/plan_audio_io.md`)。
//!
//! - [`control`][]: 制御スレッド。デバイスを開く・止める・起こす・開き直すのは全部そこ。
//! - backend 2 種 ([`system`] = OS 標準 / [`synthetic`] = 合成): 自分の形式の buffer を
//!   f32 に直して [`callback`] (engine の入口。全 backend 共通) を呼ぶだけ。
//! - [`input`]: RT でデバイスの入力 ch の音を読む口 (録音の取り出しと、描画の中のモニター)。
//! - [`clock`]: デバイスのフレームと時刻の対応 (録音の印)。
//! - [`monitor`]: 別デバイスの入力を渡す ring。
//! - [`enumerate`]: この PC のデバイスの列挙 (開かない)。

pub mod callback;
pub mod clock;
pub mod control;
pub mod enumerate;
pub mod input;
pub mod monitor;
mod synthetic;
mod system;

use std::sync::{Arc, OnceLock};

use common::audio_device::{AudioDeviceConfig, AudioDeviceInfo, AudioDriverKind};
use common::metrics_bridge::MetricsBridgeHandle;

use callback::CallbackSlot;

/// metrics 面の置き場。デバイスは session (shmem の名前) が届く前に開くので、開いた時点では空で、
/// engine を置くときに入る。RT からは `get` で読む (ロックしない)。
pub type MetricsCell = Arc<OnceLock<Arc<MetricsBridgeHandle>>>;

/// backend がデバイスを開くときに借りるもの。
pub struct OpenCtx {
    pub slot: CallbackSlot,
    pub metrics: MetricsCell,
    /// 実物のデバイスを開いてよいか (`AudioCommand::OpenDevice`)。
    pub real_devices: bool,
}

/// 開いているデバイス。**制御スレッドの上でだけ触る**。drop でデバイスを閉じる。
pub enum Backend {
    System(system::SystemDevice),
    Synthetic(synthetic::SyntheticDevice),
}

/// [`Backend::poll`] が見つけた変化。
pub enum Change {
    None,
    /// `AudioDeviceInfo` の中身 (レイテンシなど) が変わった。stream はそのまま。
    Info,
    /// ドライバーが開き直しを求めた (理由)。
    Reopen(String),
    /// デバイスが使えなくなった (理由)。
    Lost(String),
}

impl Backend {
    /// コールバックを動かす / 止める (アイドル park と終了)。
    pub fn set_running(&mut self, run: bool) {
        match self {
            Self::System(d) => d.set_running(run),
            Self::Synthetic(d) => d.set_running(run),
        }
    }

    /// デバイス側の変化を拾う (制御スレッドが周期的に呼ぶ)。`info` は今のデバイス情報で、変わった分を直す。
    pub fn poll(&mut self, info: &mut AudioDeviceInfo) -> Change {
        match self {
            Self::System(d) => d.poll(info),
            Self::Synthetic(d) => d.poll(),
        }
    }
}

/// 設定のデバイスを開く (まだ鳴らさない)。**必ず何かを開いて返す**: 設定どおりに開けなければ OS 標準の既定の
/// 出力へ戻し、それも無ければ音の出ない合成デバイスで engine だけ動かす ([`OpenCtx::real_devices`] が false なら、既定も
/// 戻る先もはじめから合成デバイス)。戻した理由は
/// `AudioDeviceInfo::fallback_reason` に入れる (保存された設定は daw_gui のもので、ここでは変えない)。
pub fn open(config: &AudioDeviceConfig, ctx: &OpenCtx) -> (Backend, AudioDeviceInfo) {
    let reason = match open_configured(config, ctx) {
        Ok(opened) => return opened,
        Err(reason) => reason,
    };
    tracing::warn!(%reason, "audio device did not open as configured; falling back");
    let reason = if config.is_os_default() || !ctx.real_devices {
        reason
    } else {
        match system::open(&AudioDeviceConfig::default(), ctx) {
            Ok((device, mut info)) => {
                info.fallback_reason = Some(reason);
                return (Backend::System(device), info);
            }
            Err(e) => format!("{reason} / OS 標準の既定デバイスも開けません: {e}"),
        }
    };
    match open_null(ctx) {
        Ok((backend, mut info)) => {
            info.fallback_reason = Some(reason);
            (backend, info)
        }
        // スレッドも作れない。デバイスなしで返す (engine は描かないが、プロセスは生きて理由を伝える)。
        Err(e) => {
            tracing::error!(error = %e, "no audio device at all");
            (
                Backend::Synthetic(synthetic::SyntheticDevice::dead()),
                AudioDeviceInfo { fallback_reason: Some(reason), ..Default::default() },
            )
        }
    }
}

/// 音の出ない合成デバイス。
fn open_null(ctx: &OpenCtx) -> Result<(Backend, AudioDeviceInfo), String> {
    let config = AudioDeviceConfig::synthetic(common::audio_device::synthetic::NULL);
    synthetic::open(&config, ctx).map(|(d, info)| (Backend::Synthetic(d), info))
}

fn open_configured(config: &AudioDeviceConfig, ctx: &OpenCtx) -> Result<(Backend, AudioDeviceInfo), String> {
    if !ctx.real_devices && config.driver != AudioDriverKind::Synthetic {
        return if config.is_os_default() {
            open_null(ctx)
        } else {
            Err("検証用の起動は実物のデバイスを開きません (開くなら --realtime)".to_string())
        };
    }
    match config.driver {
        AudioDriverKind::System => system::open(config, ctx).map(|(d, info)| (Backend::System(d), info)),
        AudioDriverKind::Synthetic => synthetic::open(config, ctx).map(|(d, info)| (Backend::Synthetic(d), info)),
    }
}
