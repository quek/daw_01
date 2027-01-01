// アレンジのクリップを、本体の中に出したプラグインのエディタへ落とす検査の daw_gui 側 (harness: daw_gui/tests/wayland/
// editor_in_main.rs)。`--arg plugin=<JSON: {format, path, id}>` を本体の中に出し、クリップの位置が変わるたびに log へ出す。
const p = JSON.parse(daw.scriptArgs.plugin);
const event = {
  source_id: 1, event_start_in_clip_beats: 0.0, event_length_beats: 3.0, source_start_frames: 0, source_end_frames: 4800,
  gain_db: 0.0, pan: 0.0, pitch_semitones: 0.0, formant_semitones: 0.0, stretch_mode: "Raw",
  fade_in_beats: 0.0, fade_out_beats: 0.0, fade_in_curve: "Linear", fade_out_curve: "Linear", reversed: false, muted: false,
};
const START = 2;
daw.appLoadSongJson(JSON.stringify({
  bpm: 120.0, time_sig: [4, 4], length_beats: 32.0,
  tracks: [{ id: 1, name: "Audio", volume: 1.0, pan: 0.0, muted: false, solo: false, next_clip_id: 10,
    devices: [{ id: 1, plugin_id: p.id, format: p.format }],
    clips: [{ id: 1, name: "drag me", start_beat: START, length_beats: 3.0, content_id: 1 }],
    session_clips: [{ scene_id: 1, clip: { id: 9, name: "cell", start_beat: 0.0, length_beats: 3.0, content_id: 1 } }] }],
  scenes: [{ id: 1 }],
  next_track_id: 2, clip_contents: { "1": { events: [event] } }, next_content_id: 2,
  audio_sources: { "1": { path: { Absolute: daw.scriptArgs.wav }, sample_rate: 48000, channels: 1, frames: 4800 } },
  next_audio_source_id: 2,
}));
daw.setSlotPlugin(1, 0, p.format.toLowerCase(), p.path, p.id);
daw.waitForPluginLoaded(1, 0, 15000);
daw.setEditorInMain(1, 0, true);
daw.openSlotGui(1, 0);
daw.sleepMs(1500);
let last = null;
for (;;) {
  const at = JSON.parse(daw.inspectSongJson()).tracks[0].clips.map((c) => c.start_beat - START).join(",");
  if (at !== last) daw.log("CLIP_MOVED=" + at);
  last = at;
  daw.sleepMs(100);
}
