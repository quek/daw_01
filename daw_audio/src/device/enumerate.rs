//! この PC のオーディオデバイスの列挙 (`AudioCommand::ListAudioDevices`)。デバイスは開かない。
//!
//! - OS 標準: cpal の出力 / 入力デバイス ([`system_host`])。id は cpal の `DeviceId` の文字列 (`<host>:<id>`):
//!   Windows = `wasapi:<endpoint id>`、Linux = `pipewire:<node.name>` か `alsa:<PCM 名>`。
//! - ASIO: registry に登録されたドライバー (load しない)。id は CLSID の文字列。

use common::audio_device::{AudioDeviceEntry, AudioDeviceList, AudioDeviceRef};
use cpal::traits::{DeviceTrait, HostTrait};

/// 出力か入力か (一覧のどちらに載せるか)。
#[derive(Clone, Copy)]
enum Flow {
    Output,
    Input,
}

/// OS 標準のデバイスを扱う cpal の host。
///
/// Linux は cpal の既定 (PipeWire が居れば PipeWire、無ければ ALSA) のうち、**PipeWire に載せる出力が無ければ ALSA**
/// (PipeWire が動いていても出力先の無い環境 — WSLg、`docs/linux.md`)。PipeWire のデスクトップで ALSA を使うと、一覧に
/// ALSA の PCM 名 (`front:` / `surround40:` / `hw:` …) がカードごとに十数行並び、その大半は PipeWire がデバイスを
/// 持っているので開けない (2026-12-12)。
pub fn system_host() -> cpal::Host {
    let host = cpal::default_host();
    #[cfg(target_os = "linux")]
    if host.id() == cpal::HostId::PipeWire
        && system_entries(host.output_devices().ok(), None, Flow::Output).is_empty()
    {
        // 絞り込み ([`is_listed`]) が cpal の変更で外れても、ここへ来る。黙って ALSA に戻さない。
        tracing::warn!("PipeWire has no output device to list; using ALSA");
        if let Ok(alsa) = cpal::host_from_id(cpal::HostId::Alsa) {
            return alsa;
        }
    }
    host
}

/// cpal の PipeWire の host が「OS の既定」として返す仮のデバイスなら、その表示名 (cpal の
/// `host/pipewire/device.rs` の `sink_default` / `output_default` / `input_default`。指している先の名前は cpal から
/// 取れない)。
#[cfg(target_os = "linux")]
fn pipewire_default_name(id: &cpal::DeviceId) -> Option<&'static str> {
    match (id.host(), id.id()) {
        (cpal::HostId::PipeWire, "sink_default" | "output_default") => Some("PipeWire の既定の出力"),
        (cpal::HostId::PipeWire, "input_default") => Some("PipeWire の既定の入力"),
        _ => None,
    }
}

/// デバイスの表示名。
///
/// ALSA は PCM 名を添える: cpal の名前はカードの名前 (`Lyra 2, USB Audio`) で、同じカードの PCM (`front:` /
/// `surround40:` / `hw:` …) がどれも同じ名前になる。
#[cfg(target_os = "linux")]
fn display_name(id: &cpal::DeviceId, desc: &cpal::DeviceDescription) -> String {
    match (pipewire_default_name(id), id.host()) {
        (Some(name), _) => name.to_string(),
        (None, cpal::HostId::Alsa) if desc.name() != id.id() => format!("{} ({})", desc.name(), id.id()),
        _ => desc.name().to_string(),
    }
}

#[cfg(not(target_os = "linux"))]
fn display_name(_id: &cpal::DeviceId, desc: &cpal::DeviceDescription) -> String {
    desc.name().to_string()
}

/// 一覧に載せるデバイスか。
///
/// PipeWire の host は、sink / source のほかに、既定を指す仮のデバイス ([`pipewire_default_name`] — 一覧の
/// 「既定のデバイス」と重なる) と他のアプリの stream のノードも返す。cpal は PipeWire の `media.class` を出さないので、
/// 見えるもので絞る:
/// - 出力は sink。cpal が `Duplex` にするのは sink だけ (monitor を録れるという意味。アプリの出力 stream は `Output`)。
/// - 入力は source。アプリの入力 stream と向きでは区別できないので、PipeWire の factory が作ったノード
///   (`driver` = `factory.name` を持つ) だけを載せる。**クライアントが作った仮想の source は載らない**
///   (既定の入力にすれば「既定のデバイス」で使える)。sink の monitor も載せない (出力と同じ名前が入力に並ぶ)。
#[cfg(target_os = "linux")]
fn is_listed(id: &cpal::DeviceId, desc: &cpal::DeviceDescription, flow: Flow) -> bool {
    if id.host() != cpal::HostId::PipeWire {
        return true;
    }
    match flow {
        Flow::Output => desc.direction() == cpal::DeviceDirection::Duplex && pipewire_default_name(id).is_none(),
        Flow::Input => desc.direction() == cpal::DeviceDirection::Input && desc.driver().is_some(),
    }
}

#[cfg(not(target_os = "linux"))]
fn is_listed(_id: &cpal::DeviceId, _desc: &cpal::DeviceDescription, _flow: Flow) -> bool {
    true
}

/// cpal のデバイスの住所 (安定 id + 表示名)。id が取れないデバイスは選べないので `None`。
pub fn system_device_ref(device: &cpal::Device) -> Option<AudioDeviceRef> {
    listed_device_ref(device, None)
}

/// [`system_device_ref`]。`flow` を渡すと、その一覧に載せないデバイス ([`is_listed`]) も `None`。
fn listed_device_ref(device: &cpal::Device, flow: Option<Flow>) -> Option<AudioDeviceRef> {
    let id = device.id().ok()?;
    let name = match device.description() {
        Ok(desc) if flow.is_some_and(|flow| !is_listed(&id, &desc, flow)) => return None,
        Ok(desc) => display_name(&id, &desc),
        Err(_) => id.to_string(),
    };
    Some(AudioDeviceRef { id: id.to_string(), name })
}

/// OS の既定の入力デバイス。一覧に載る入力が 1 つも無ければ `None`: PipeWire の host は source が無くても既定を指す
/// 仮のデバイス ([`pipewire_default_name`]) を返し、開けてしまう (コールバックは来ない)。
pub fn default_input(host: &cpal::Host) -> Option<cpal::Device> {
    let any_listed = host.input_devices().ok()?.any(|d| listed_device_ref(&d, Some(Flow::Input)).is_some());
    host.default_input_device().filter(|_| any_listed)
}

/// id (`system_device_ref` の `id`) から cpal のデバイスを引く。見つからなければ `None`。
pub fn find_system_device(host: &cpal::Host, id: &str) -> Option<cpal::Device> {
    let id: cpal::DeviceId = id.parse().ok()?;
    host.device_by_id(&id)
}

fn system_entries(
    devices: Option<impl Iterator<Item = cpal::Device>>,
    default: Option<cpal::Device>,
    flow: Flow,
) -> Vec<AudioDeviceEntry> {
    let default_id = default.and_then(|d| d.id().ok()).map(|id| id.to_string());
    devices
        .into_iter()
        .flatten()
        .filter_map(|d| listed_device_ref(&d, Some(flow)))
        .map(|device| AudioDeviceEntry { is_default: Some(&device.id) == default_id.as_ref(), device })
        .collect()
}

/// ASIO ドライバーの CLSID の文字列 (`{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}`、大文字)。
#[cfg(all(windows, target_pointer_width = "64"))]
pub fn clsid_string(clsid: &windows::core::GUID) -> String {
    format!("{{{clsid:?}}}").to_ascii_uppercase()
}

#[cfg(all(windows, target_pointer_width = "64"))]
fn asio_entries() -> Vec<AudioDeviceEntry> {
    crate::asio::registry::enumerate()
        .into_iter()
        .map(|d| AudioDeviceEntry {
            device: AudioDeviceRef { id: clsid_string(&d.clsid), name: d.name },
            is_default: false,
        })
        .collect()
}

#[cfg(not(all(windows, target_pointer_width = "64")))]
fn asio_entries() -> Vec<AudioDeviceEntry> {
    Vec::new()
}

/// 一覧を作る (数十 ms かかりうるので RT スレッドから呼ばない)。
pub fn list() -> AudioDeviceList {
    let host = system_host();
    AudioDeviceList {
        system_outputs: system_entries(host.output_devices().ok(), host.default_output_device(), Flow::Output),
        system_inputs: system_entries(host.input_devices().ok(), host.default_input_device(), Flow::Input),
        asio_drivers: asio_entries(),
    }
}
