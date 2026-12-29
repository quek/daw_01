// アレンジのクリップを OS のファイルドラッグで運ぶ検査の daw_gui 側 (harness: daw_gui/tests/wayland/wayland_dnd.rs)。
// 1 クリップの song を開き、クリップの位置が変わるたびに log へ出す。止めるのは harness。
const event = {
  source_id: 1, event_start_in_clip_beats: 0.0, event_length_beats: 4.0, source_start_frames: 0, source_end_frames: 4800,
  gain_db: 0.0, pan: 0.0, pitch_semitones: 0.0, formant_semitones: 0.0, stretch_mode: "Raw",
  fade_in_beats: 0.0, fade_out_beats: 0.0, fade_in_curve: "Linear", fade_out_curve: "Linear", reversed: false, muted: false,
};
daw.appLoadSongJson(JSON.stringify({
  bpm: 120.0, time_sig: [4, 4], length_beats: 32.0,
  tracks: [{ id: 1, name: "Audio", volume: 1.0, pan: 0.0, muted: false, solo: false, next_clip_id: 2,
    clips: [{ id: 1, name: "drag me", start_beat: 0.0, length_beats: 4.0, content_id: 1 }] }],
  next_track_id: 2, clip_contents: { "1": { events: [event] } }, next_content_id: 2,
  audio_sources: { "1": { path: { Absolute: daw.scriptArgs.wav }, sample_rate: 48000, channels: 1, frames: 4800 } },
  next_audio_source_id: 2,
}));
let last = null;
for (;;) {
  const at = JSON.parse(daw.inspectSongJson()).tracks[0].clips.map((c) => c.start_beat).join(",");
  if (at !== last) daw.log("CLIP_AT=" + at);
  last = at;
  daw.sleepMs(100);
}
