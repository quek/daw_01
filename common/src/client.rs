//! 子プロセス側の pipe 接続 + handshake (`docs/plan_arch_refactor.md` §3)。
//!
//! channel は宛先別に型付けされる: daw_audio は `AudioEvent` を送り
//! `AudioCommand` を受ける、daw_plugin_host は `PluginEvent` を送り
//! `PluginCommand` を受ける。Hello には [`PROTOCOL_FINGERPRINT`] を載せ、
//! 親 (daw_gui) がビルド世代の一致を検証する。

use anyhow::Result;
use crate::ipc::ChildStream;

use crate::audio_device::{AudioDeviceConfig, AudioDeviceInfo};
use crate::protocol::{
    AudioCommand, AudioEvent, AudioSession, PluginCommand, PluginEvent, PROTOCOL_FINGERPRINT,
};
use crate::wire::{read_msg, write_msg};

/// 子 (daw_audio / daw_plugin_host) の `main` の頭で 1 回: 終了シグナル (SIGTERM / SIGINT / SIGHUP) では終わらない。
///
/// 子の寿命は daw_gui が決める (正常終了は `Shutdown`、daw_gui が死んだら PDEATHSIG — daw_gui の `job`)。ログアウト
/// では systemd がセッションの全プロセスへ一斉に SIGTERM を送る (`systemd.kill(5)`) ので、ここで死ぬと daw_gui が
/// 終了シーケンスで plugin の状態を集める前に plugin_host が居なくなる。`SIG_IGN` ではなく何もしない handler に
/// するのは、handler は exec で既定に戻る (sigaction(2)) から — プラグインが起こすプロセスにまで終了シグナルを
/// 無視させない。Windows は何もしない (終了は daw_gui の Job Object と `Shutdown`)。
pub fn outlive_session_signals() {
    #[cfg(unix)]
    {
        extern "C" fn ignore(_signal: libc::c_int) {}
        for signal in [libc::SIGTERM, libc::SIGINT, libc::SIGHUP] {
            // SAFETY: zeroed の sigaction に何もしない handler と空の mask を入れて登録するだけ。
            let failed = unsafe {
                let mut sa: libc::sigaction = std::mem::zeroed();
                sa.sa_sigaction = ignore as extern "C" fn(libc::c_int) as libc::sighandler_t;
                sa.sa_flags = libc::SA_RESTART;
                libc::sigemptyset(&raw mut sa.sa_mask);
                libc::sigaction(signal, &raw const sa, std::ptr::null_mut()) != 0
            };
            if failed {
                tracing::warn!(signal, error = %std::io::Error::last_os_error(), "failed to install a signal handler");
            }
        }
    }
}

/// daw_audio: pipe を開き Hello (fingerprint) を送って `AudioCommand::Ack` を待つ。
///
/// 続きは [`read_open_device`] → (デバイスを開く) → [`send_device_info`] → [`read_audio_session`]。
pub async fn perform_audio_handshake(pipe_name: &str) -> Result<ChildStream> {
    let mut client = crate::ipc::connect(pipe_name).await?;

    let hello = AudioEvent::Hello {
        pid: std::process::id(),
        protocol_fingerprint: PROTOCOL_FINGERPRINT,
    };
    write_msg(&mut client, &hello).await?;
    tracing::info!(?hello, "sent Hello");

    let ack: AudioCommand = read_msg(&mut client).await?;
    anyhow::ensure!(
        ack == AudioCommand::Ack,
        "expected Ack from parent, got {:?}",
        ack
    );
    tracing::info!("received Ack from parent");
    Ok(client)
}

/// daw_plugin_host: pipe を開き Hello (fingerprint) を送って
/// `PluginCommand::Ack` を待つ。
pub async fn perform_plugin_handshake(pipe_name: &str) -> Result<ChildStream> {
    let mut client = crate::ipc::connect(pipe_name).await?;

    let hello = PluginEvent::Hello {
        pid: std::process::id(),
        protocol_fingerprint: PROTOCOL_FINGERPRINT,
    };
    write_msg(&mut client, &hello).await?;
    tracing::info!(?hello, "sent Hello");

    let ack: PluginCommand = read_msg(&mut client).await?;
    anyhow::ensure!(
        ack == PluginCommand::Ack,
        "expected Ack from parent, got {:?}",
        ack
    );
    tracing::info!("received Ack from parent");
    Ok(client)
}

fn validate_session(s: &AudioSession) -> Result<()> {
    anyhow::ensure!(
        s.sample_rate > 0
            && s.max_frames > 0
            && s.max_frames <= crate::audio_bridge::MAX_FRAMES
            && s.channels > 0,
        "invalid audio session: {s:?}"
    );
    Ok(())
}

/// daw_audio: 次のメッセージが `AudioCommand::OpenDevice` であることを期待して読む (r.md #156: 開くデバイスは
/// handshake で届く)。2 つ目は「実物のデバイスを開いてよいか」。
pub async fn read_open_device(client: &mut ChildStream) -> Result<(AudioDeviceConfig, bool)> {
    match read_msg::<_, AudioCommand>(client).await? {
        AudioCommand::OpenDevice { config, real_devices } => {
            tracing::info!(?config, real_devices, "received audio device config");
            Ok((config, real_devices))
        }
        other => anyhow::bail!("expected OpenDevice, got {:?}", other),
    }
}

/// daw_audio: 開いたデバイスを親へ報告する (親はこの `sample_rate` で session を作る)。
pub async fn send_device_info(client: &mut ChildStream, info: &AudioDeviceInfo) -> Result<()> {
    write_msg(client, &AudioEvent::DeviceInfo(Box::new(info.clone()))).await
}

/// daw_audio: 次のメッセージが `AudioCommand::Session` であることを期待して
/// 読む。
pub async fn read_audio_session(client: &mut ChildStream) -> Result<AudioSession> {
    match read_msg::<_, AudioCommand>(client).await? {
        AudioCommand::Session(s) => {
            tracing::info!(?s, "received audio session");
            validate_session(&s)?;
            Ok(s)
        }
        other => anyhow::bail!("expected Session, got {:?}", other),
    }
}

/// daw_plugin_host: 次のメッセージが `PluginCommand::Session` であることを
/// 期待して読む。
pub async fn read_plugin_session(client: &mut ChildStream) -> Result<AudioSession> {
    match read_msg::<_, PluginCommand>(client).await? {
        PluginCommand::Session(s) => {
            tracing::info!(?s, "received audio session");
            validate_session(&s)?;
            Ok(s)
        }
        other => anyhow::bail!("expected Session, got {:?}", other),
    }
}
