//! `PROTOCOL_FINGERPRINT` の焼き込み (`docs/plan_arch_refactor.md` §3)。
//!
//! wire (Unix domain socket の bincode / shmem の repr(C) レイアウト) を渡る型を定義
//! する source file 群の content hash (FNV-1a 64bit) を計算し、
//! `DAW_PROTOCOL_FINGERPRINT` 環境変数として `protocol.rs` へ渡す。
//! Hello handshake で照合することで「ビルド世代の混在」(= 片方だけ rebuild
//! した実行ファイルが decode 失敗 → 無音 → respawn loop) を接続時に明示検出する。
//!
//! content hash なので、これらのファイルに変更が無い再ビルドでは値が変わらず
//! 誤検知しない。逆にコメント 1 字の変更でも値は変わるが、それは「安全側に
//! 倒れて rebuild を促す」だけで運用上の害はない。

use std::fs;

/// wire を渡る型を定義するファイル群。ここに列挙し忘れると「protocol を
/// 変えたのに fingerprint が変わらない」型の穴になるので、protocol.rs から
/// 参照される型を新しいファイルへ切り出したら必ず追加すること。
const WIRE_SOURCES: &[&str] = &[
    "src/wire.rs",
    "src/protocol.rs",
    // 本体の中のエディタの専用の口 (daw_plugin_host の wl-shell ↔ daw_gui)。
    "../editor_wire/src/lib.rs",
    // 書き出しの前段が書き daw_gui が読む、画面の表示値の記録 (`.live`) と、その中の変調の値。
    "src/live_sidecar.rs",
    "src/mod_plane.rs",
    "src/model.rs",
    // model.rs から切り出した `Section` (Song.sections として LoadSong の wire を渡る)。
    // 帯を動かすロジック (section_ops.rs) は wire に載らないので登録しない。
    "src/model/sections.rs",
    // カメラのレーン (Song.camera)。中身は wire に載せない (手書き bincode が 0 byte) が、その形をここで見張る。
    "src/model/camera.rs",
    // r.md #157: コードトラックの型 (Song.chords / Song.audio_chords / Track.follow_chords として
    // LoadSong の wire を渡る)。編集ロジック (chord_ops.rs) と評価 (chord_follow.rs) は登録しない。
    "src/model/chords.rs",
    // model.rs から切り出した `PluginInstance` と blob を除外する手書き bincode
    // (Track.devices / master_fx_chain の要素として LoadSong の wire を渡る)。
    "src/model/plugin_instance.rs",
    "src/plugin_preset.rs",
    "src/model/track.rs",
    // r.md #156: TrackInput / MonitorMode (Track.input / Track.monitor として LoadSong の wire を渡る)。
    "src/model/track_input.rs",
    // r.md #110: Device / Parallel / ParallelChain (Track.devices / master_fx_chain の要素として
    // LoadSong の wire を渡る)。
    "src/model/device.rs",
    // r.md #129: 内蔵 device (Device::Native として LoadSong、値は SetNativeDevice の wire を渡る)。
    // 規則だけのファイル (native/chain_rules.rs / param_range.rs / param_address.rs) は登録しない。
    "src/model/native.rs",
    "src/model/native/comp.rs",
    "src/model/native/eq.rs",
    "src/model/native/bus_comp.rs",
    "src/model/native/tone_eq.rs",
    // r.md #134 / #135: 内蔵 Reverb / Delay の値 (NativeParams の variant として wire を渡る)。
    "src/model/native/reverb.rs",
    "src/model/native/delay.rs",
    "src/model/native/auto_filter.rs",
    "src/model/native_param.rs",
    // master のフェーダー後 Limiter (Song.master_limiter / SetMasterLimiter)。
    "src/model/master_limiter.rs",
    "src/model/modulation.rs",
    "src/model/content.rs",
    "src/model/note_feel.rs",
    // 字幕の中身 (ClipContent::Text) と、クリップの窓の端に付く fade (Clip::fade)。
    "src/model/text_content.rs",
    "src/model/automation.rs",
    // model.rs から切り出した `IdAllocators` (Song.ids として wire を渡る)。
    "src/model/ids.rs",
    // v35 (r.md #87): MidiBinding / MidiBindInput / BindingTarget。
    "src/model/midi_bind.rs",
    // r.md #87 (クリップランチャー): Scene / SessionClip / LaunchSettings / FollowAction /
    // RowPlayback。Song に載って `LoadSong` の wire を渡るので登録必須 (不変条件 7)。
    "src/model/session.rs",
    "src/loudness_report.rs",
    // r.md #156: オーディオ入力の録音の指示と結果 (StartAudioTakes / AudioTakesFinished)。
    "src/audio_take.rs",
    // セルへの録音の指示・途中経過・結果 (StartCellTake / CellTakeProgress / CellTakeFinished)。
    "src/cell_take.rs",
    // Song.scale_changes が持つ型 (Scale / KeySignature 等) の定義。model.rs から
    // 参照され `LoadSong` の wire に載るのに未登録だった (r.md #54 レビューで発覚)。
    "src/scale.rs",
    "src/plugin_metadata.rs",
    "src/plugin_format.rs",
    "src/port_config.rs",
    "src/process_data.rs",
    "src/audio_bridge.rs",
    // 伸びる telemetry 面 (repr(C) の shmem、docs/plan_unbounded_tracks.md §3)。
    "src/audio_bridge/plane.rs",
    "src/metrics_bridge.rs",
    // per-plugin 計測の伸びる面 (repr(C) の shmem、docs/plan_unbounded_tracks.md §4)。
    "src/metrics_bridge/plugins.rs",
    "src/scope_bridge.rs",
    // r.md #129: device 単位のサンプルリング (EQ Par のスペクトラム、repr(C) の shmem)。
    "src/device_scope_bridge.rs",
    // 鳴っている FM4 の中身 (repr(C) の shmem) と、その配列の長さを決める表。
    "src/fm4_view.rs",
    "src/fm4.rs",
    // Global Sampler の音声リング (docs/plan_global_sampler.md §3.1)。
    "src/sampler_ring.rs",
    "src/worker_bridge.rs",
    "src/plugin_ref.rs",
    // r.md #156: オーディオデバイスの設定・一覧・情報 (`OpenDevice` / `DeviceInfo` / `AudioDevices` として wire を渡る)。
    "src/audio_device.rs",
    // r.md #132 残件: ARA の persistent id の読み替え表 (`SetupAraDocument.archive_ids` として wire を渡る)。
    "src/ara_ids.rs",
];

fn main() {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325; // FNV-1a offset basis
    for path in WIRE_SOURCES {
        println!("cargo:rerun-if-changed={path}");
        let bytes = fs::read(path).unwrap_or_else(|e| panic!("build.rs: read {path}: {e}"));
        for b in path.as_bytes().iter().chain(bytes.iter()) {
            hash ^= u64::from(*b);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3); // FNV prime
        }
    }
    println!("cargo:rustc-env=DAW_PROTOCOL_FINGERPRINT={hash:016x}");
}
