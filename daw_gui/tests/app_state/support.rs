//! app_state 配下の全サブモジュールが共有する fixture。
//! 旧 5 ファイルがほぼ verbatim 重複していたものの一本化。

use std::sync::Arc;

use common::model::{Clip, ClipContent, ClipKey, LaneRef};
use common::plugin_db::{PluginDatabase, PluginEntry};
use common::plugin_format::PluginFormat;
use common::protocol::{AudioCommand, PluginCommand, PluginEvent};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event_split::{SplitAt, SplitJoinEvent, SplitSurface};
use daw_gui::widgets::select_modifier::SelectModifier;

/// [`build_app`] の 1 本目のトラックの id。
const FIRST_TRACK: u32 = 1;

fn entry(id: &str, name: &str, instrument: bool, path: &str) -> PluginEntry {
    PluginEntry {
        id: id.into(),
        format: PluginFormat::Clap,
        name: name.into(),
        vendor: "Test".into(),
        version: "1.0".into(),
        features: vec![if instrument { "instrument" } else { "audio-effect" }.into()],
        path: path.into(),
        descriptor_index: 0,
        has_note_input: instrument,
        has_note_output: false,
        has_audio_output: true,
        // instrument: audio を生成するだけ → 入力なし。effect: 加工する → 入力あり。
        has_audio_input: !instrument,
        has_video_input: false,
        has_video_output: false,
        // 外部 CLAP/VST3 の既定は「エディタ窓を持つ」。チェーン行のボタンが
        // 窓を開く経路 (`ToggleSlotGui`) を通るのはこの値が true のときだけ。
        has_embedded_gui: true,
    }
}

/// テスト用 plugin_db。旧 5 ファイルが個別に持っていた entry の和集合
/// (synth / bitcrush / delay / fx)。各テストは id 指定 (`SelectPluginFromDb`)
/// で選ぶだけなので、使わない entry が余分に居ても不干渉 (entry 数や順序を
/// assert するテストはこの統合バイナリには無い)。`path` は実在不要
/// (production の plugin loader に通すわけではない)。
pub fn make_plugin_db() -> Arc<PluginDatabase> {
    Arc::new(PluginDatabase::new(
        vec![
            entry("test.synth", "Test Synth", true, "C:/fake/synth.clap"),
            entry("test.bitcrush", "Test Bitcrush", false, "C:/fake/bitcrush.clap"),
            entry("test.delay", "Test Delay", false, "C:/fake/delay.clap"),
            entry("test.fx", "Test FX", false, "C:/fake/fx.clap"),
        ],
        None,
        0,
    ))
}

/// AppData を test 用 dispatcher 込みで構築。dispatcher は trait 抽象に
/// なっているので winit EventLoop は不要。戻り値は最富形 — 使わない receiver
/// は呼び出し側 (各モジュールの thin adapter) が drop する。旧実装でも
/// audio_rx 即 drop (= closed channel) で全テストが通っており、AppData は
/// closed channel への send エラーを許容する。
pub fn build_app() -> (
    AppData,
    UnboundedReceiver<AudioCommand>,  // audio_rx
    UnboundedReceiver<PluginCommand>, // plugin_rx
    Arc<RecordingDispatcher>,
) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let event_dispatcher_dyn: Arc<dyn BackgroundDispatcher> = event_dispatcher.clone();
    let app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        Some(make_plugin_db()),
        event_dispatcher_dyn,
        job_dispatcher,
        None,
        // app_dirs: None = 永続化なし。 実 ~/.local/share/daw_01/recent*.json を汚染しない。
        None,
        48_000, // (A1 r.md #8) test sample rate
    );
    (app, audio_rx, plugin_rx, event_dispatcher)
}

/// `rx` から現在キューにある全メッセージを取り出す。 試験 assertion 用。
pub fn drain<T>(rx: &mut UnboundedReceiver<T>) -> Vec<T> {
    let mut v = Vec::new();
    while let Ok(msg) = rx.try_recv() {
        v.push(msg);
    }
    v
}

/// index 指定でトラックを 1 本だけ単独選択する (= production のトラックヘッダ
/// click 相当)。 production は可視順を `apply_select_tracks` に渡すので、 ここでも
/// 全トラックの id 列をそのまま可視順として渡す (折り畳み無しの test song では同じ)。
pub fn select_track_single(app: &mut AppData, idx: usize) {
    let visible: Vec<u32> = app.cur.song_doc.song().tracks.iter().map(|t| t.id).collect();
    let id = visible[idx];
    app.apply_select_tracks(id, SelectModifier::Single, &visible);
}

/// 1 本目のトラックに `(開始拍, 長さ, 中身)` のクリップを並べる (id は並びの順に 1 から)。120 BPM = 1 拍 0.5 秒。
pub fn app_with_clips(clips: impl IntoIterator<Item = (f64, f64, ClipContent)>) -> AppData {
    let (mut app, _audio, _plugin, _d) = build_app();
    app.edit_song(|song| {
        song.bpm = 120.0;
        let clips = clips.into_iter().zip(1..).map(|((start_beat, length_beats, content), id)| {
            Clip { id, start_beat, length_beats, content_id: song.alloc_content(content, String::new()), ..Clip::default() }
        });
        let clips = clips.collect();
        let track = &mut song.tracks[0];
        track.clips = clips;
        track.next_clip_id = 100;
    });
    app
}

/// 1 本目のトラックのクリップ。
pub fn clip_key(clip_id: u32) -> ClipKey {
    ClipKey { track_id: FIRST_TRACK, clip_id }
}

/// 1 本目のトラックの拍 `[start_beat, end_beat)` を範囲で選ぶ。
pub fn select_range(app: &mut AppData, start_beat: f64, end_beat: f64) {
    app.handle_event(AppEvent::SetTimeSelection { start_beat, end_beat, lanes: vec![LaneRef::Track(FIRST_TRACK)] });
}

/// 1 本目のトラックのクリップ `clip_id` を拍 `beat` で割る (アレンジの `E`)。
pub fn split_clip(app: &mut AppData, clip_id: u32, beat: f64) {
    app.cur.peph.arrangement_hover_clip = Some(clip_key(clip_id));
    app.cur.peph.arrangement_hover_beat = Some(beat);
    let at = SplitAt::Cursor { snap: false };
    app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Split { surface: SplitSurface::Clips, at }));
}

/// 選んでいる範囲のクリップをつなぐ (アレンジの `J`)。
pub fn join_range(app: &mut AppData) {
    app.handle_event(AppEvent::SplitJoin(SplitJoinEvent::Join { surface: SplitSurface::Clips }));
}

/// 楽器 (test.synth) を track 0 に picker 経由でロードし、plugin_host からの
/// `SlotPluginLoaded` 応答まで fake dispatch する。
pub fn load_instrument(app: &mut AppData) {
    let track_id = app.cur.song_doc.song().tracks[0].id;
    select_track_single(app, 0);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb {
        id: "test.synth".into(),
        keep_open: false,
        open_gui: true,
    });
    // 単一デバイスチェーン: picker は末尾 append、 空チェーンなので index 0。
    fake_plugin_loaded(app, track_id, 0, "test.synth");
}

/// ヘルパ: plugin_host の `SlotPluginLoaded` を AppEvent として fake
/// dispatch。 production で plugin_host が返す内容を test がそのまま模倣する。
/// `index` は flat な device index (= 末尾 append した位置)。
///
/// v29: 応答は安定 `device_id` + 要求 `generation` の echo。 song の device
/// から id を解決し、 直前の `SetSlotPlugin` 送信で AppData が登録した
/// pending generation をそのまま返す (= production の echo と同じ)。
/// 戻り値は device_id (以後の `ClosePluginShmem` 等の assert 用)。
pub fn fake_plugin_loaded(app: &mut AppData, track_id: u32, index: u32, id: &str) -> u64 {
    fake_plugin_loaded_with_ports(app, track_id, index, id, None)
}

/// [`fake_plugin_loaded`] に、instance が報告する port 構成 (`SlotPluginLoaded::ports`) を足したもの。
pub fn fake_plugin_loaded_with_ports(
    app: &mut AppData,
    track_id: u32,
    index: u32,
    id: &str,
    ports: Option<common::port_config::PortConfig>,
) -> u64 {
    let device_id = send_plugin_loaded(app, track_id, index, id, ports);
    answer_plugin_state_baseline(app);
    device_id
}

/// plugin host の「読み込みに失敗した」(`SlotPluginLoadFailed`) を、いま待っている要求への応答として届ける。
pub fn fake_plugin_load_failed(app: &mut AppData, device_id: u64, plugin_id: &str, reason: &str) {
    let generation = app.cur.pipc.pending_plugin_loads.get(&device_id).expect("device should be pending").generation;
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoadFailed {
        device: app.dev(device_id),
        plugin_id: plugin_id.into(),
        reason: reason.into(),
        generation,
    }));
}

/// トラック `name` を足し、picker で plugin `plugin_id` を載せて読み込ませる。本番で作ったプロジェクトと同じ port
/// 構成になる (手で組むと、開き直したときの port の解決が正当な「中身の変化」になる)。`(track_id, device_id)`。
pub fn add_track_with_plugin(app: &mut AppData, name: &str, plugin_id: &str) -> (u32, u64) {
    let base = app.cur.song_doc.song().tracks[0].clone();
    let track_id = app
        .edit_song(|song| {
            let mut t = base;
            t.id = song.alloc_track_id();
            t.name = name.into();
            t.devices.clear();
            t.clips.clear();
            let id = t.id;
            song.tracks.push(t);
            id
        })
        .expect("edit_song");
    let idx = app.cur.song_doc.song().tracks.len() - 1;
    select_track_single(app, idx);
    app.handle_event(AppEvent::OpenPluginPicker { chain: None });
    app.handle_event(AppEvent::SelectPluginFromDb { id: plugin_id.into(), keep_open: false, open_gui: false });
    let device_id = fake_plugin_loaded(app, track_id, 0, plugin_id);
    (track_id, device_id)
}

/// `SlotPluginLoaded` だけを届ける (続く「基準の state」の要求には答えない — それを見るテスト用)。
pub fn send_plugin_loaded(
    app: &mut AppData,
    track_id: u32,
    index: u32,
    id: &str,
    ports: Option<common::port_config::PortConfig>,
) -> u64 {
    let device_id = daw_gui::app::device_id_at(app.cur.song_doc.song(), track_id, index)
        .expect("fake_plugin_loaded: no device at (track_id, index)");
    let generation = app
        .cur.pipc.pending_plugin_loads
        .get(&device_id)
        .map(|load| load.generation)
        .expect("fake_plugin_loaded: SetSlotPlugin was not pending for this device");
    app.handle_event(AppEvent::Plugin(PluginEvent::SlotPluginLoaded {
        device: app.dev(device_id),
        token: common::protocol::InstanceToken(device_id),
        id: id.into(),
        name: id.into(),
        shmem_id: String::new(),
        // テストは state 復元 path をシミュレートしない (= initial_state =
        // None でロードしたのと等価)。
        state_load_error: None,
        aux_output_count: 0,
        aux_input_count: 0,
        ports,
        generation,
    }));
    device_id
}

/// r.md #160: 読み込みが確定すると、アプリは「閉じるときに比べる基準」の state を host へ取りに行く。本物の host は
/// すぐ返すので、fake もここで返す (返さないと、その往復が以後の保存 / deferred edit の前に居座る)。中身は空 =
/// 比べる相手の無い基準なので、閉じる前の比較は起きない。比較を見るテストは自分で state を返す。
pub fn answer_plugin_state_baseline(app: &mut AppData) {
    use daw_gui::app::PendingStateRequest;
    if matches!(app.cur.pipc.pending_state_queue.front(), Some(PendingStateRequest::Baseline)) {
        app.handle_event(AppEvent::Plugin(PluginEvent::AllPluginStates { project: app.pk(), request: app.awaited_state_request(), entries: Vec::new() }));
    }
}
