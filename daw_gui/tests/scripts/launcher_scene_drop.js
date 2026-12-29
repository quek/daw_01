// 列 (シーン) をアレンジへ落とした後の音が、その列を撃ったときの音と同じかを、書き出して比べる。
// harness: daw_gui/tests/launch/launcher_scene_drop_smoke.rs (音源の WAV を --arg wav= で渡し、書き出した
// <output>.<case>.scene.wav (撃った状態) と <output>.<case>.arranger.wav (落としてアレンジ主導へ返した状態) を突き合わせる)。
//
// どの case も、列の長さを決める 8 拍の無音のセルと、確かめたいセルを 1 つ持つ (120 BPM、列は 1 本):
//   raw / stretch  3 拍のループ → 3 + 3 + 2。8 拍で割り切れないので最後の 1 つは途中で切れる
//   once           ループを切った 3 拍のセル → 1 回だけ鳴って止まる
//   notes          内蔵 FM シンセの 2 拍のループ。ノートはセルの終わりより長く伸びていて、周の切れ目で鳴り直す
//   automation     音量のレーンの 3 拍のループ (行には 8 拍のオーディオ)

const { wav, output } = daw.scriptArgs;
const LONGEST = 8.0;
const FM4 = "builtin://daw_01.fm4";
const FRAMES_PER_BEAT = Number(daw.scriptArgs.sr) / 2;

function audio(beats, stretchMode) {
  return {
    type: "Audio",
    events: [{
      source_id: 1, event_start_in_clip_beats: 0.0, event_length_beats: beats,
      source_start_frames: 0, source_end_frames: beats * FRAMES_PER_BEAT, stretch_mode: stretchMode,
      gain_db: 0.0, pan: 0.0, pitch_semitones: 0.0, formant_semitones: 0.0, reversed: false, muted: false,
      fade_in_beats: 0.0, fade_out_beats: 0.0, fade_in_curve: "Linear", fade_out_curve: "Linear",
    }],
  };
}
function cell(id, beats, contentId, looping) {
  return { scene_id: 1, clip: { id, start_beat: 0.0, length_beats: beats, content_id: contentId }, launch: { looping } };
}
function track(id, cells) {
  return {
    id, name: "T" + id, volume: 1.0, pan: 0.0, muted: false, solo: false, clips: [], next_clip_id: 10,
    session_clips: cells, launcher: { Launcher: { clip_id: cells[0].clip.id } },
  };
}
function song(tested, contents) {
  return {
    bpm: 120.0, time_sig: [4, 4], length_beats: 32.0,
    tracks: [track(1, [cell(1, LONGEST, 1, true)]), tested], next_track_id: 3,
    scenes: [{ id: 1 }], next_scene_id: 2,
    clip_contents: { 1: { type: "Midi", notes: [] }, ...contents }, next_content_id: 10,
    audio_sources: { 1: { path: { Absolute: wav }, sample_rate: Number(daw.scriptArgs.sr), channels: 2, frames: Number(daw.scriptArgs.frames) } },
    next_audio_source_id: 2,
  };
}

const synth = track(2, [cell(1, 2.0, 2, true)]);
synth.devices = [{
  plugin_id: FM4, format: "Builtin", state: null,
  ports: { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true },
}];
const faded = track(2, [cell(1, LONGEST, 2, true)]);
faded.automation_lanes = [{
  id: 1, target: { TrackBuiltin: "Volume" }, default_value: 0.0, clips: [], next_clip_id: 2,
  session_clips: [cell(1, 3.0, 3, true)], launcher: { Launcher: { clip_id: 1 } },
}];
const cases = {
  raw: song(track(2, [cell(1, 3.0, 2, true)]), { 2: audio(3.0, "Raw") }),
  stretch: song(track(2, [cell(1, 3.0, 2, true)]), { 2: audio(3.0, "Stretch") }),
  once: song(track(2, [cell(1, 3.0, 2, false)]), { 2: audio(3.0, "Raw") }),
  notes: song(synth, {
    2: { type: "Midi", notes: [
      { id: 1, start_beat: 0.0, duration_beats: 0.5, pitch: 57, velocity: 100 },
      { id: 2, start_beat: 1.0, duration_beats: 4.0, pitch: 64, velocity: 100 },
    ], next_note_id: 3 },
  }),
  automation: song(faded, {
    2: audio(LONGEST, "Raw"),
    3: { type: "Automation", points: [
      { time_beat: 0.0, value: 1.0, curve: "Linear" }, { time_beat: 3.0, value: 0.0, curve: "Linear" },
    ] },
  }),
};

for (const [name, json] of Object.entries(cases)) {
  daw.appLoadSongJson(JSON.stringify(json));
  if (name === "notes") {
    daw.setSlotPlugin(2, 0, "builtin", FM4, FM4);
    daw.waitForPluginLoaded(2, 0, 30000);
  }
  daw.exportWavRange(`${output}.${name}.scene.wav`, 0.0, LONGEST, 60000);
  daw.appDropSceneToArranger(1, 0.0);
  daw.appAllToArranger();
  daw.exportWavRange(`${output}.${name}.arranger.wav`, 0.0, LONGEST, 60000);
}
