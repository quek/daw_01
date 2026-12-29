// 画面の書き出しで、メーター・GR・スペクトラムが音に合わせて動く (`docs/plan_daw_screen_mv.md` §5.4、P11)。
// `daw_gui --script <this> --gui --mute --arg out=<dir> --arg wav=<wav>` で実行 (窓が要る)。絵の検査は
// tests/wayland/screen_export_camera.rs。
const { out, wav } = daw.scriptArgs;
const event = {
  id: 1, source_id: 1, event_start_in_clip_beats: 0, event_length_beats: 8, source_start_frames: 0, source_end_frames: 192000,
  gain_db: 0, pan: 0, pitch_semitones: 0, formant_semitones: 0, stretch_mode: "Raw", fade_in_beats: 0, fade_out_beats: 0,
  fade_in_curve: "Linear", fade_out_curve: "Linear", reversed: false, muted: false,
};
const clips = [{ id: 1, start_beat: 0, length_beats: 8, content_id: 1 }];
daw.appLoadSongJson(JSON.stringify({
  bpm: 120, time_sig: [4, 4], length_beats: 8,
  tracks: [{ id: 1, name: "Audio", volume: 1, pan: 0, muted: false, solo: false, clips, next_clip_id: 2 }],
  next_track_id: 2,
  clip_contents: { "1": { type: "Audio", next_event_id: 2, events: [event] } }, next_content_id: 2,
  audio_sources: { "1": { path: { Absolute: wav }, sample_rate: 48000, channels: 1, frames: 192000 } }, next_audio_source_id: 2,
}));
daw.sleepMs(1000);
daw.appSetScreenLayout(JSON.stringify({ inspector: true, masterPanel: true, mixer: true, editor: false, track: 1, pars: true }));
daw.sleepMs(400);
daw.appPutShot(0, "off");
// 手元は別の画面にしておく (スペクトラムを録る EQ は、ショットから決まる)。
daw.appSetScreenLayout(JSON.stringify({ inspector: false, masterPanel: false }));
for (const name of ["a", "b"]) {
  daw.appExportVideo(`${out}/${name}.mp4`, 0, 8, 1600, 900, 30, true);
  let s;
  for (let i = 0; i < 1200; i++) {
    daw.sleepMs(50);
    s = JSON.parse(daw.appExportStateJson());
    if (!s.running) break;
  }
  if (s.running) throw new Error(`screen_export_live FAILED: 書き出しが終わらない — ${JSON.stringify(s)}`);
  daw.log(`${name}: ${s.status}`);
}
