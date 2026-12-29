// r.md #156: オーディオ入力の録音を実プロセスで一周させる。`tests/launch/audio_rec_smoke.rs` が段ごとに呼ぶ:
//
//   target/debug/daw_gui --script daw_gui/tests/scripts/audio_rec.js --arg stage=<段> ...
//
// 成功 = exit 0、失敗 = throw して exit 1 (観測値は例外メッセージに載せる)。
// 操作は GUI と同じ `AppEvent` の経路 (`daw.app*` / `daw.setTrackInput` 等) を通す。headless には
// テレメトリの poller が居ないので、engine の transport は `daw.appTick()` で GUI に観測させる。
// デバイスは合成デバイス (`daw.setAudioDevice({driver: "synthetic"})`) だけを開く。音は出ない。
//
// 段:
//   old      版 45 のプロジェクトを開いただけでは dirty にならない
//   ramp     入力設定 → モニター (オフ / 自動 / オン) → 書き出し → count-in 付きの録音 → undo / redo →
//            保存して開き直して再生。入力は RAMP (ch ごとに振幅の違うのこぎり波)
//   loop     ループ録音: 後の周が前の周を上書きする
//   loopback 位置の補正: 鳴らしたクリックを LOOPBACK で録り、録れた位置が曲の位置と一致する
//   ahead    先読みのまま、モニターの音が聞こえる
//   cutoff   録音中にデバイスを切り替える / タブを閉じる: 録れた所までがクリップになる
//   bake     録っている間に別のクリップを焼く (Bounce / Glue): 録音は焼き始めで終わってクリップになり、再生は続く。
//            ほかのタブで焼いたときも同じ
//   returns  ランチャーが止めている / セルを鳴らしているトラックへ count-in 付きで録る: 録音の始まりで録るトラックだけが
//            アレンジへ返り、止めてから再生すると録ったクリップが鳴る
//   transposed 移調 +2 の曲で録って書き出す (録ったとおりの高さで鳴ることは Rust 側が見る)
//
// 共通の引数: dir=<書いてよいフォルダ>、renderAhead=0|1 (先読み。省略 = 環境設定のまま)、
// bufferFrames=<合成デバイスのバッファ長。省略 = 既定>、sampleRate=<合成デバイスのレート。省略 = 48000>

// デバイスのレート (= engine のレート = 録音の WAV のレート)。曲は 120 BPM なので 1 拍 = SR / 2 フレーム。
// (`| 0` で整数にする — `Number("44100")` は小数の型になり、`setAudioDevice` が整数として読めず無視する。)
const SR = Number(daw.scriptArgs.sampleRate || 48000) | 0;
const FRAMES_PER_BEAT = SR / 2;

function check(cond, msg) {
  if (!cond) {
    throw new Error("r.md #156 audio rec FAILED: " + msg);
  }
}

function activeTab() {
  return JSON.parse(daw.tabsJson()).find((t) => t.active);
}

function rec() {
  return JSON.parse(daw.audioRecStateJson());
}

function song() {
  return JSON.parse(daw.inspectSongJson());
}

// engine の transport を GUI に観測させながら待つ (GUI の poller と同じ 30ms 刻み)。
function tickFor(ms) {
  for (let t = 0; t < ms; t += 30) {
    daw.sleepMs(30);
    daw.appTick();
  }
}

function tickUntil(cond, timeoutMs, what) {
  for (let t = 0; t < timeoutMs; t += 30) {
    daw.sleepMs(30);
    daw.appTick();
    if (cond()) return;
  }
  throw new Error(
    "r.md #156 audio rec FAILED: " + what + " — rec=" + daw.audioRecStateJson() +
      " transport=" + JSON.stringify(daw.transportState()),
  );
}

// 合成デバイスを開く。先読みの on / off は引数どおりにして、実際に替わったことまで見る。
function openSynthetic(device) {
  daw.sleepMs(1000);
  if (daw.scriptArgs.renderAhead !== undefined) {
    daw.appSetRenderAhead(daw.scriptArgs.renderAhead === "1");
  }
  const spec = { driver: "synthetic", device: device, sampleRate: SR };
  if (daw.scriptArgs.bufferFrames !== undefined) {
    spec.bufferFrames = Number(daw.scriptArgs.bufferFrames) | 0;
  }
  const info = daw.setAudioDevice(spec);
  check(
    info !== null && info.driver === "synthetic" && info.fallbackReason === null && info.sampleRate === SR,
    "合成デバイスが開けていない: " + JSON.stringify(info),
  );
  check(
    spec.bufferFrames === undefined || info.bufferFrames === spec.bufferFrames,
    "バッファ長が替わっていない: " + JSON.stringify(info),
  );
  check(info.activeInputs.count === 4, "入力 4 ch が開いていない: " + JSON.stringify(info));
  daw.sleepMs(500);
  if (daw.scriptArgs.renderAhead !== undefined) {
    const ahead = JSON.parse(daw.perfJson()).renderAhead;
    check(ahead === (daw.scriptArgs.renderAhead === "1"), "先読みが替わっていない: renderAhead=" + ahead);
  }
  return info;
}

function track(id, name, clips) {
  return {
    id: id,
    name: name,
    volume: 1.0,
    pan: 0.0,
    muted: false,
    solo: false,
    clips: clips,
    next_clip_id: clips.length + 1,
  };
}

// 録音先の空のトラック 1 本の曲。
function loadRecSong() {
  daw.appLoadSongJson(
    JSON.stringify({ bpm: 120.0, time_sig: [4, 4], length_beats: 16.0, tracks: [track(1, "Rec", [])], next_track_id: 2 }),
  );
}

// 録音を始めて `ms` だけ録り、止めて、クリップが置かれるまで待つ。録音中の最後の状態を返す。
function recordFor(ms) {
  daw.appRecord();
  tickUntil(() => rec().live, 8000, "録音が始まらない");
  tickFor(ms);
  const last = rec();
  check(last.live, "録音が途中で止まった: " + JSON.stringify(last));
  daw.appStop();
  tickUntil(
    () => {
      const s = rec();
      return !s.requested && s.pendingTakes === 0 && s.region === null;
    },
    8000,
    "録音が閉じない (クリップが置かれない)",
  );
  return last;
}

// トラック 1 のクリップを始まりの順に、素材と一緒に並べる。
// 録音するトラック (先頭) のクリップ。空の `clips` は JSON に出ないので、無ければ空の配列。
function firstTrackClips(s) {
  return s.tracks[0].clips || [];
}

// 曲が持つオーディオ素材 (`Song.media.audio_sources`)。
function audioSources(s) {
  return (s.media && s.media.audio_sources) || {};
}

function recordedClips(s) {
  return firstTrackClips(s)
    .map((clip) => {
      const events = s.clip_contents[String(clip.content_id)].events;
      check(events.length === 1, "クリップの中の event が 1 つでない: " + JSON.stringify(events));
      return { clip: clip, event: events[0], source: audioSources(s)[String(events[0].source_id)] };
    })
    .sort((a, b) => a.clip.start_beat - b.clip.start_beat);
}

function dbNear(db, want) {
  return db !== null && Math.abs(db - want) < 0.5;
}

// ---- 段 "old": 版 45 のプロジェクトを開いただけでは dirty にならない ----------------
function stageOld() {
  daw.appOpenProject(daw.scriptArgs.old);
  // 開いた後の正規化・asset decode・engine への同期が一巡するまで。
  tickFor(1000);
  const tab = activeTab();
  check(tab.path !== null && tab.path.endsWith("old.daw"), "開けていない: " + JSON.stringify(tab));
  check(!tab.dirty, "開いただけで dirty になった: " + JSON.stringify(tab));
  const t = song().tracks[0];
  // 旧ファイルの入力は MIDI、モニターは自動 (どちらも既定値なので書き出されない)。
  check(t.name === "Old", "トラックが読めていない: " + JSON.stringify(t.name));
  check(t.input === undefined || t.input === "Midi", "入力が MIDI でない: " + JSON.stringify(t.input));
  check(t.monitor === undefined || t.monitor === "Auto", "モニターが自動でない: " + JSON.stringify(t.monitor));
}

// ---- 段 "ramp" -------------------------------------------------------------------
// RAMP の入力 ch 0 は振幅 0.5 (= -6.02 dBFS)、ch 1 は 0.25。
const RAMP_DB = -6.02;

function stageRamp() {
  // 曲: トラック 1 = 録音先 (空)、トラック 2 = 1 拍だけの空の MIDI クリップ (曲末を 1 拍目に置く)。
  const base = {
    bpm: 120.0,
    time_sig: [4, 4],
    length_beats: 16.0,
    tracks: [track(1, "Rec", []), track(2, "End", [{ id: 1, start_beat: 0.0, length_beats: 1.0, content_id: 10 }])],
    next_track_id: 3,
    clip_contents: { "10": { notes: [] } },
    next_content_id: 11,
  };

  // -- デバイスに無い入力は録音しない (OS 標準の既定は入力を開かない) --
  daw.sleepMs(1000);
  daw.appLoadSongJson(JSON.stringify(base));
  daw.sleepMs(300);
  daw.setTrackInput(1, "mono", 0);
  daw.toggleTrackArmed(1);
  daw.appRecord();
  tickFor(300);
  let st = rec();
  check(st.requested && st.pendingTakes === 0 && st.region === null, "無い入力を録ろうとした: " + JSON.stringify(st));
  check(st.status.indexOf("入力がデバイスに無い") >= 0, "無い入力の理由が出ていない: " + JSON.stringify(st));
  daw.appStop();
  tickUntil(() => !rec().requested, 5000, "録音が閉じない");
  check(firstTrackClips(song()).length === 0, "無い入力でクリップができた");
  daw.toggleTrackArmed(1);

  const info = openSynthetic("ramp");
  check(info.inputLatencyFrames === 0 && info.outputLatencyFrames === 0, "RAMP のレイテンシが 0 でない");

  // -- 入力 --
  daw.setTrackInput(1, "stereo", 0);
  daw.sleepMs(300);
  const input = song().tracks[0].input;
  check(JSON.stringify(input) === JSON.stringify({ AudioStereo: { left: 0 } }), "入力: " + JSON.stringify(input));

  // -- モニター (止まったまま)。自動 = 録音待機の間だけ、オン = 常に、オフ = 流さない --
  check(daw.masterPeakDbfs(300) === null, "自動・待機なしで入力が聞こえる");
  check(daw.trackPeak(1, 300) === 0, "自動・待機なしでトラックのメーターが振れる");
  daw.toggleTrackArmed(1);
  daw.sleepMs(300);
  let db = daw.masterPeakDbfs(300);
  check(dbNear(db, RAMP_DB), "自動・待機中に入力が聞こえない: " + db);
  daw.setTrackMonitor(1, "off");
  daw.sleepMs(300);
  check(daw.masterPeakDbfs(300) === null, "オフなのに入力が聞こえる");
  // 入力メーター: モニターがオフでも、録音待機のトラックのメーターには入力レベルが出る。
  // メーターはバッファ 1 枚 (128 フレーム) ごとの山で、のこぎり波 (周期 1000 フレーム、ch 0 の振幅 0.5) の頂点を
  // 含む 1 枚を読みに行けるとは限らない。ch 1 の振幅 (0.25) より上で、ch 0 の振幅を超えないことを見る。
  const meter = daw.trackPeak(1, 600);
  check(meter > 0.3 && meter <= 0.5 + 1e-4, "オフ・待機中の入力メーター: " + meter);
  daw.toggleTrackArmed(1);
  daw.setTrackMonitor(1, "on");
  daw.sleepMs(300);
  db = daw.masterPeakDbfs(300);
  check(dbNear(db, RAMP_DB), "オン・待機なしで入力が聞こえない: " + db);

  // -- 書き出しに入力音は入らない (モニターがオンのまま書き出す。中身は Rust 側が見る) --
  daw.exportWavRange(daw.scriptArgs.dir + "/export.wav", 0.0, 4.0, 60000);
  daw.sleepMs(300);
  db = daw.masterPeakDbfs(300);
  check(dbNear(db, RAMP_DB), "書き出しの後、モニターが戻らない: " + db);

  // -- 録音 (count-in 1 小節 = 2 秒。モニターはオフ、録音待機) --
  daw.setTrackMonitor(1, "off");
  daw.toggleTrackArmed(1);
  daw.setCountInBars(1);
  daw.sleepMs(300);
  daw.appRecord();
  tickFor(600);
  st = rec();
  // count-in の間は録音が始まっていない: 頼んだ録音は待っていて、帯はまだ伸びない。
  check(
    st.requested && !st.live && st.pendingTakes === 1 && st.region !== null && st.region.span === null,
    "count-in の間の状態: " + JSON.stringify(st),
  );
  tickUntil(() => rec().live, 8000, "count-in が明けない");
  tickFor(1300);
  st = rec();
  // 曲末 (1 拍) を越えても録音は続く。帯は録り始めからプレイヘッドまで (Tick の刻みぶんの粗さ)。engine が
  // 知らせた区間の頭は正確に拍 0 で、描くときはこちらを帯の頭に使う。
  check(st.live, "曲末で録音が止まった: " + JSON.stringify(st));
  check(st.region.span !== null && st.region.span[0] < 0.2 && st.region.span[1] > 2.0, "帯: " + JSON.stringify(st));
  check(
    st.region.segment !== null && st.region.segment.startBeat === 0 && st.region.segment.fileFrame === 0,
    "録音中の区間: " + JSON.stringify(st),
  );
  // 帯の中の波形: 山が届いていて、高さは入力の振幅 0.5 (= 255 段階の 128)。
  const peaks = st.region.peaks;
  check(
    peaks.length === 1 && peaks[0].trackId === 1 && peaks[0].count > 50 && Math.abs(peaks[0].max - 128) <= 1,
    "録音中の波形: " + JSON.stringify(st),
  );
  daw.appStop();
  tickUntil(
    () => {
      const s = rec();
      return !s.requested && s.pendingTakes === 0 && s.region === null;
    },
    8000,
    "録音が閉じない (クリップが置かれない)",
  );

  // -- クリップ: 拍 0 から、録った長さぶん。素材は 32-bit float ステレオ・デバイスのレート --
  let s = song();
  let clips = recordedClips(s);
  check(clips.length === 1, "クリップが 1 つでない: " + JSON.stringify(s.tracks[0].clips));
  const c = clips[0];
  daw.log("RAMP_CLIP=" + JSON.stringify(c));
  check(c.clip.start_beat === 0, "クリップの始まりが拍 0 でない: " + c.clip.start_beat);
  check(c.source.sample_rate === SR && c.source.channels === 2, "素材の形式: " + JSON.stringify(c.source));
  check(c.source.frames > SR && c.source.frames < SR * 4, "録れた長さ: " + c.source.frames);
  check(
    c.event.source_start_frames === 0 && c.event.source_end_frames === c.source.frames && c.event.stretch_mode === "Stretch",
    "event: " + JSON.stringify(c.event),
  );
  check(
    Math.abs(c.clip.length_beats - c.source.frames / FRAMES_PER_BEAT) < 1e-6,
    "クリップの長さ: " + c.clip.length_beats,
  );
  // 止めた位置まで録れている (録音は拍 0 から)。
  const stopped = daw.transportState();
  daw.log("RAMP_STOP=" + JSON.stringify(stopped));
  check(c.source.frames === stopped.playhead, "録れた長さ " + c.source.frames + " が止めた位置 " + stopped.playhead + " と違う");

  // -- undo で消え、redo で戻る (録音 1 回 = 1 step) --
  daw.appUndo();
  s = song();
  check(firstTrackClips(s).length === 0, "undo でクリップが消えない");
  check(Object.keys(audioSources(s)).length === 0, "undo で素材が残った");
  daw.appRedo();
  check(firstTrackClips(song()).length === 1, "redo でクリップが戻らない");

  // -- 保存して開き直しても鳴る --
  const project = daw.scriptArgs.dir + "/proj/rec.daw";
  daw.appSaveAs(project);
  tickFor(500);
  let tab = activeTab();
  check(tab.path !== null && !tab.dirty, "保存できていない: " + JSON.stringify(tab));
  // いまのタブを閉じてから開く (同じプロジェクトを開いたままだと、そのタブへ切り替わるだけ)。
  daw.newTab();
  daw.switchTab(0);
  daw.closeTab();
  daw.appOpenProject(project);
  tickFor(1500);
  tab = activeTab();
  check(tab.path !== null && tab.path.endsWith("rec.daw") && !tab.dirty, "開き直せていない: " + JSON.stringify(tab));
  s = song();
  clips = recordedClips(s);
  check(clips.length === 1 && clips[0].source.frames === c.source.frames, "開き直したクリップ: " + JSON.stringify(clips));
  check(JSON.stringify(s.tracks[0].input) === JSON.stringify({ AudioStereo: { left: 0 } }), "入力が保存されていない");
  check(s.tracks[0].monitor === "Off", "モニターが保存されていない: " + JSON.stringify(s.tracks[0].monitor));
  daw.appPlay();
  tickFor(300);
  db = daw.masterPeakDbfs(500);
  daw.appStop();
  tickFor(300);
  // モニターはオフなので、聞こえているのは録ったクリップ (RAMP の振幅 0.5)。
  check(dbNear(db, RAMP_DB), "開き直したプロジェクトで録音が鳴らない: " + db);
}

// ---- 段 "loop": ループ録音 --------------------------------------------------------
function stageLoop() {
  openSynthetic("ramp");
  loadRecSong();
  daw.sleepMs(300);
  daw.setTrackInput(1, "mono", 1);
  daw.setTrackMonitor(1, "off");
  daw.toggleTrackArmed(1);
  // 2 拍 (1 秒) のループを 2 周半。
  daw.setLoop(0.0, 2.0);
  daw.sleepMs(300);
  const last = recordFor(2500);
  // 折り返すたびに帯は折り返し先から伸び直す。いまの区間は 3 周目 (WAV の 2 周ぶんより後ろが、拍 0 から)。
  check(last.region.span[0] < 0.2 && last.region.span[1] < 2.1, "折り返した後の帯: " + JSON.stringify(last));
  check(
    last.region.segment.startBeat === 0 && last.region.segment.fileFrame >= 2 * SR,
    "折り返した後の区間: " + JSON.stringify(last),
  );

  // 後の周が前の周を上書きする: 最後の周 (途中まで) が頭から、その後ろに 1 つ前の周の残り。
  const s = song();
  const clips = recordedClips(s);
  daw.log("LOOP_CLIPS=" + JSON.stringify(clips));
  check(clips.length === 2, "クリップが 2 つでない: " + JSON.stringify(s.tracks[0].clips));
  const [head, tail] = clips;
  check(head.clip.start_beat === 0, "最後の周が拍 0 から始まっていない: " + head.clip.start_beat);
  check(
    Math.abs(tail.clip.start_beat - (head.clip.start_beat + head.clip.length_beats)) < 1e-6,
    "2 つのクリップが隣り合っていない: " + JSON.stringify([head.clip, tail.clip]),
  );
  // ループの端は 1 buffer の粒度で折り返す (engine の折り返しと同じ)。
  const end = tail.clip.start_beat + tail.clip.length_beats;
  check(end >= 2.0 && end < 2.1, "前の周の終わり: " + end);
  check(head.event.source_id === tail.event.source_id, "2 つのクリップの素材が別");
  check(Object.keys(audioSources(s)).length === 1, "素材が 1 つでない");
  // 最後の周は WAV の 3 周目 (1 周 = 2 拍 = SR フレーム。2 周ぶんより後ろ)、残りは 2 周目。
  check(head.event.source_start_frames >= 2 * SR, "最後の周の素材位置: " + head.event.source_start_frames);
  check(
    tail.event.source_start_frames >= SR && tail.event.source_end_frames <= head.event.source_start_frames,
    "前の周の素材位置: " + JSON.stringify(tail.event),
  );
  check(head.source.sample_rate === SR, "素材のレート: " + JSON.stringify(head.source));
  // undo 1 回で、録った全部の周が消える。
  daw.appUndo();
  check(firstTrackClips(song()).length === 0, "undo で全部の周が消えない");
}

// ---- 段 "loopback": 位置の補正 ----------------------------------------------------
// トラック 2 のクリック (WAV の `click` フレーム目に 1 サンプル) を鳴らし、LOOPBACK で戻ってきた音をトラック 1 に
// 録る。入出力のレイテンシ (と先読み) を正しく引けていれば、録れた WAV の同じフレームにクリックがある。
function stageLoopback() {
  const info = openSynthetic("loopback");
  check(
    info.inputLatencyFrames === 64 && info.outputLatencyFrames === 128 + info.bufferFrames,
    "LOOPBACK のレイテンシの申告: " + JSON.stringify(info),
  );
  const click = {
    source_id: 1,
    event_start_in_clip_beats: 0.0,
    event_length_beats: 4.0,
    source_start_frames: 0,
    source_end_frames: 96000,
    gain_db: 0.0,
    pan: 0.0,
    pitch_semitones: 0.0,
    formant_semitones: 0.0,
    stretch_mode: "Raw",
    fade_in_beats: 0.0,
    fade_out_beats: 0.0,
    fade_in_curve: "Linear",
    fade_out_curve: "Linear",
    reversed: false,
    muted: false,
  };
  daw.appLoadSongJson(
    JSON.stringify({
      bpm: 120.0,
      time_sig: [4, 4],
      length_beats: 16.0,
      tracks: [
        track(1, "Rec", []),
        track(2, "Click", [{ id: 1, start_beat: 0.0, length_beats: 4.0, content_id: 1 }]),
      ],
      next_track_id: 3,
      clip_contents: { "1": { events: [click] } },
      next_content_id: 2,
      audio_sources: { "1": { path: { Absolute: daw.scriptArgs.wav }, sample_rate: 48000, channels: 1, frames: 96000 } },
      next_audio_source_id: 2,
    }),
  );
  // クリックの WAV の decode が engine に届くまで。
  daw.sleepMs(1000);
  daw.setTrackInput(1, "stereo", 0);
  // 録った音を出力へ戻さない (戻すと LOOPBACK で回り続ける)。
  daw.setTrackMonitor(1, "off");
  daw.toggleTrackArmed(1);
  daw.sleepMs(300);
  recordFor(1500);

  const s = song();
  const clips = recordedClips(s);
  check(clips.length === 1, "クリップが 1 つでない: " + JSON.stringify(s.tracks[0].clips));
  daw.log("LOOPBACK_CLIP=" + JSON.stringify(clips[0]));
  check(clips[0].clip.start_beat === 0, "クリップの始まりが拍 0 でない: " + clips[0].clip.start_beat);
  // 中身は Rust 側が見る (保存して bundle の samples/ に入った WAV を開く)。
  daw.appSaveAs(daw.scriptArgs.dir + "/proj/loopback.daw");
  tickFor(500);
  const tab = activeTab();
  check(tab.path !== null && !tab.dirty, "保存できていない: " + JSON.stringify(tab));
}

// ---- 段 "ahead": 先読みのまま、モニターの音が聞こえる ------------------------------
// 引数: renderAhead=1 (先読み on で始める)。
function stageAhead() {
  const renderAhead = () => JSON.parse(daw.perfJson()).renderAhead;
  daw.sleepMs(1000);
  loadRecSong();
  openSynthetic("ramp");
  check(renderAhead() === true, "前提: 先読みで描いている");
  daw.setTrackInput(1, "stereo", 0);
  daw.sleepMs(500);
  check(renderAhead() === true, "モニターしていないのに先読みをやめた");
  // 自動 + 録音待機 = モニターが効く。そのトラックだけ先読みせず、ほかは先読みを続ける。
  daw.toggleTrackArmed(1);
  daw.sleepMs(500);
  check(renderAhead() === true, "モニター中に先読みをやめた");
  const db = daw.masterPeakDbfs(300);
  check(dbNear(db, RAMP_DB), "モニターの音が聞こえない: " + db);
  daw.setTrackMonitor(1, "off");
  daw.sleepMs(500);
  check(daw.masterPeakDbfs(300) === null, "モニターをやめても聞こえる");
}

// ---- 段 "cutoff": 録音中にデバイスを切り替える / タブを閉じる ------------------------
function stageCutoff() {
  openSynthetic("ramp");
  loadRecSong();
  daw.sleepMs(300);
  daw.setTrackInput(1, "stereo", 0);
  daw.setTrackMonitor(1, "off");
  daw.toggleTrackArmed(1);
  daw.sleepMs(300);
  daw.appSaveAs(daw.scriptArgs.dir + "/proj/cut.daw");
  tickFor(300);

  // 録音中にデバイスを切り替える (daw_audio を起こし直す)。
  daw.appRecord();
  tickUntil(() => rec().live, 8000, "録音が始まらない");
  tickFor(1300);
  daw.setAudioDevice({ driver: "synthetic", device: "ramp", sampleRate: SR, bufferFrames: 256 });
  const st = rec();
  check(!st.requested && st.pendingTakes === 0 && st.region === null, "録音が閉じていない: " + JSON.stringify(st));
  check(st.status.indexOf("録れた所まで") >= 0, "知らせが無い: " + st.status);
  const cut = recordedClips(song());
  // 音切れを挟むとクリップは分かれる。どのクリップも同じ WAV の続きで、録れた分が頭から終わりまで欠けずに入っている。
  let [beat, frame] = [0, 0];
  for (const c of cut) {
    check(Math.abs(c.clip.start_beat - beat) < 0.1 && c.event.source_start_frames === frame, "クリップ: " + JSON.stringify(cut));
    check(c.event.source_id === cut[0].event.source_id, "WAV が 1 つでない: " + JSON.stringify(cut));
    [beat, frame] = [c.clip.start_beat + c.clip.length_beats, c.event.source_end_frames];
  }
  check(cut.length > 0 && frame === cut[0].source.frames, "録れた分が残っていない: " + JSON.stringify(cut));
  check(cut[0].source.frames > SR, "録れた長さ: " + cut[0].source.frames);
  daw.appSave();
  tickFor(300);

  // 録音中にタブを閉じる: クリップになってから聞く。
  daw.sleepMs(500);
  daw.appSeek(8.0);
  daw.appRecord();
  tickUntil(() => rec().live, 8000, "2 回目の録音が始まらない");
  tickFor(600);
  daw.appCloseTab();
  const modal = () => JSON.parse(daw.appCloseGuardJson()).modal;
  check(modal() === null, "録り終える前に聞いた");
  tickUntil(() => modal() === "close", 2500, "保存するかを聞かない");
  check(rec().pendingTakes === 0, "録音が残っている: " + daw.audioRecStateJson());
  check(Object.keys(audioSources(song())).length === 2, "2 回目の録音: " + JSON.stringify(audioSources(song())));
}

// ---- 段 "bake": 録っている間に焼き始めると、録音はそこで終わる ----------------------
// 引数: wav=<焼くクリップの WAV (48 kHz mono)>、wavFrames=<その長さ>。トラック 1 にオーディオ、トラック 2 に MIDI (鍵を押したまま) を録る。
// `otherTab` なら、焼くクリップは別のタブの曲にある。
function stageBake() {
  for (const otherTab of [false, true]) bakeWhileRecording(otherTab);
}

function bakeWhileRecording(otherTab) {
  if (!otherTab) openSynthetic("ramp");
  const frames = Number(daw.scriptArgs.wavFrames) | 0;
  const beats = frames / 24000;
  const event = {
    source_id: 1,
    event_start_in_clip_beats: 0.0,
    event_length_beats: beats,
    source_start_frames: 0,
    source_end_frames: frames,
    gain_db: 0.0,
    pan: 0.0,
    pitch_semitones: 0.0,
    formant_semitones: 0.0,
    stretch_mode: "Raw",
    fade_in_beats: 0.0,
    fade_out_beats: 0.0,
    fade_in_curve: "Linear",
    fade_out_curve: "Linear",
    reversed: false,
    muted: false,
  };
  const bakes = {
    Bounce: () => daw.dispatchBounceInPlace(JSON.stringify({ track_id: 3, clip_id: 1 })),
    Glue: () => {
      daw.setTimeSelection(0.0, beats, JSON.stringify([3]));
      daw.dispatchGlue();
    },
  };
  const bakeClip = [{ id: 1, start_beat: 0.0, length_beats: beats, content_id: 1 }];
  for (const [name, bake] of Object.entries(bakes)) {
    const what = name + (otherTab ? " (別のタブ)" : "");
    const load = (tracks) => daw.appLoadSongJson(
      JSON.stringify({
        bpm: 120.0,
        time_sig: [4, 4],
        length_beats: beats,
        tracks: tracks,
        next_track_id: 4,
        clip_contents: { "1": { events: [event] }, "2": { notes: [], next_note_id: 1 } },
        next_content_id: 3,
        audio_sources: { "1": { path: { Absolute: daw.scriptArgs.wav }, sample_rate: 48000, channels: 1, frames: frames } },
        next_audio_source_id: 2,
      }),
    );
    if (otherTab) {
      daw.newTab();
      load([track(3, "Bake", bakeClip)]);
      daw.sleepMs(1500);
      daw.switchTab(0);
    }
    load([
      track(1, "Rec", []),
      track(2, "Keys", [{ id: 1, start_beat: 0.0, length_beats: 32.0, content_id: 2 }]),
      track(3, "Bake", otherTab ? [] : bakeClip),
    ]);
    daw.sleepMs(1500);
    daw.setTrackInput(1, "mono", 0);
    daw.setTrackMonitor(1, "off");
    daw.toggleTrackArmed(1);
    daw.toggleTrackArmed(2);
    // 鍵盤の音は、選んだトラックに入る。
    daw.setSelection(JSON.stringify([{ track_id: 2, clip_id: 1 }]));
    daw.appSeek(0);
    daw.sleepMs(300);
    daw.appRecord();
    tickUntil(() => rec().live, 8000, what + ": 録音が始まらない");
    tickFor(600);
    daw.virtualKeyboardKey("Z", true);
    tickFor(900);
    const at = daw.transportState().playhead / FRAMES_PER_BEAT;
    if (otherTab) daw.switchTab(1);
    bake();
    const started = rec();
    check(!started.requested && started.status.indexOf("録音を終えました") >= 0, what + ": 焼き始め " + JSON.stringify(started));
    // 焼いている間に鍵を離す。
    tickFor(60);
    daw.virtualKeyboardKey("Z", false);
    tickUntil(
      () => {
        const s = rec();
        return s.pendingTakes === 0 && s.region === null && /完了|結合しました/.test(s.status);
      },
      60000,
      what + ": 焼き終わらない / 録音がクリップにならない",
    );
    check(rec().status.indexOf("録音を終えました") >= 0, what + ": 焼き終わりの文 " + rec().status);
    if (otherTab) {
      check(rec().status.indexOf("「Untitled」の録音") >= 0, what + ": どの曲の録音か " + rec().status);
      daw.switchTab(0);
      tickUntil(() => rec().pendingTakes === 0 && rec().region === null, 8000, what + ": 録音がクリップにならない");
      check(!rec().requested, what + ": Rec が点いたまま " + JSON.stringify(rec()));
    }
    // 再生は続く。
    const after = daw.transportState();
    tickFor(300);
    check(after.playing && daw.transportState().playhead > after.playhead, what + ": 再生が止まった " + JSON.stringify(after));
    daw.appStop();
    tickFor(200);

    const s = song();
    const clips = recordedClips(s);
    const note = s.clip_contents[String(s.tracks[1].clips[0].content_id)].notes[0];
    daw.log("BAKE " + what + " at=" + at + " clips=" + JSON.stringify(clips) + " note=" + JSON.stringify(note));
    check(clips.length === 1 && clips[0].clip.start_beat === 0, what + ": 録音のクリップ " + JSON.stringify(clips));
    const end = clips[0].clip.length_beats;
    check(end >= at - 0.05 && end < at + 1.0, what + ": 録音の終わり " + end + " (焼き始め " + at + ")");
    check(
      Math.abs(clips[0].source.frames / FRAMES_PER_BEAT - end) < 1e-6,
      what + ": 録れた長さ " + JSON.stringify(clips[0]),
    );
    check(Math.abs(note.start_beat + note.duration_beats - at) < 0.5, what + ": 押したままの音 " + JSON.stringify(note));
    if (otherTab) {
      daw.switchTab(1);
      daw.closeTab();
      tickFor(300);
    }
  }
}

// ---- 段 "returns": 録るトラックは、録音の始まりでアレンジへ返る ------------------------
function stageReturns() {
  openSynthetic("ramp");
  // トラック 1 = オーディオを録る、2 = 鍵盤を録る (内蔵 FM シンセ)、3 = 録らない。`cells` のトラックは空のセルを鳴らし、
  // ほかはランチャーが止めている。
  const FM4 = "builtin://daw_01.fm4";
  const playback = (id) => song().tracks[id - 1].launcher || "Arranger";
  // engine の行: 0 アレンジ / 1 セル / 2 停止。
  const row = (id) => JSON.parse(daw.launcherStateJson()).rows.find((r) => r.trackId === id && r.laneId === 0).state;
  for (const cells of [[2], [1]]) {
    const what = "セルを鳴らすトラック " + cells + ": ";
    const tracks = [1, 2, 3].map((id) => {
      const t = track(id, "T" + id, id === 2 ? [{ id: 1, start_beat: 0.0, length_beats: 32.0, content_id: 1 }] : []);
      t.next_clip_id = 10;
      t.launcher = "LauncherStopped";
      if (cells.includes(id)) {
        t.session_clips = [{ scene_id: 1, clip: { id: 9, start_beat: 0.0, length_beats: 4.0, content_id: 2 } }];
        t.launcher = { Launcher: { clip_id: 9 } };
      }
      return t;
    });
    const before = tracks.map((t) => t.launcher);
    const ports = { has_note_input: true, has_note_output: false, has_audio_input: false, has_audio_output: true };
    tracks[1].devices = [{ plugin_id: FM4, format: "Builtin", state: null, ports: ports }];
    daw.appLoadSongJson(
      JSON.stringify({
        bpm: 120.0,
        time_sig: [4, 4],
        length_beats: 32.0,
        tracks: tracks,
        next_track_id: 4,
        scenes: [{ id: 1 }],
        next_scene_id: 2,
        clip_contents: { "1": { notes: [], next_note_id: 1 }, "2": { notes: [], next_note_id: 1 } },
        next_content_id: 3,
      }),
    );
    daw.setSlotPlugin(2, 0, "builtin", FM4, FM4);
    daw.waitForPluginLoaded(2, 0, 30000);
    daw.setTrackInput(1, "stereo", 0);
    daw.setTrackMonitor(1, "off");
    daw.toggleTrackArmed(1);
    daw.toggleTrackArmed(2);
    daw.setSelection(JSON.stringify([{ track_id: 2, clip_id: 1 }]));
    daw.appSeek(0);
    daw.setCountInBars(1);
    daw.sleepMs(500);

    daw.appRecord();
    tickFor(900);
    check(rec().requested && !rec().live, what + "前提: count-in の途中 " + JSON.stringify(rec()));
    check(JSON.stringify([1, 2, 3].map(playback)) === JSON.stringify(before), what + "count-in の間に受け持ちが変わった");
    check([1, 2].every((id) => row(id) !== 0), what + "count-in の間に engine が返した");
    tickUntil(() => rec().live, 8000, what + "録音が始まらない");
    check(playback(1) === "Arranger" && playback(2) === "Arranger", what + "録音が始まっても返らない");
    check(playback(3) === "LauncherStopped", what + "録っていないトラックが変わった");
    tickFor(200);
    check(row(1) === 0 && row(2) === 0 && row(3) === 2, what + "engine の行 " + daw.launcherStateJson());
    daw.virtualKeyboardKey("Z", true);
    tickFor(900);
    daw.virtualKeyboardKey("Z", false);
    tickFor(100);
    daw.appStop();
    tickUntil(() => !rec().requested && rec().pendingTakes === 0 && rec().region === null, 8000, what + "録音が閉じない");
    check(playback(1) === "Arranger" && playback(2) === "Arranger", what + "止めたら戻った");

    // 録音待機を外す (入力のメーターを混ぜない)。
    daw.toggleTrackArmed(1);
    daw.toggleTrackArmed(2);
    tickFor(1000);
    daw.appSeek(0);
    daw.appPlay();
    tickFor(300);
    const peaks = [1, 2].map((id) => daw.trackPeak(id, 700));
    daw.appStop();
    tickFor(300);
    daw.log("RETURNS " + what + JSON.stringify(peaks));
    check(peaks[0] > 0.3, what + "録ったオーディオが鳴らない " + peaks[0]);
    check(peaks[1] > 0.01, what + "録った音符が鳴らない " + peaks[1]);
  }
}

// ---- 段 "transposed" --------------------------------------------------------------
function stageTransposed() {
  openSynthetic("ramp");
  const rec = { bpm: 120.0, time_sig: [4, 4], length_beats: 16.0, tracks: [track(1, "Rec", [])], next_track_id: 2, transpose: 2 };
  daw.appLoadSongJson(JSON.stringify(rec));
  daw.sleepMs(500);
  daw.setTrackInput(1, "stereo", 0);
  daw.setTrackMonitor(1, "off");
  daw.toggleTrackArmed(1);
  daw.sleepMs(300);
  recordFor(1500);
  check(song().transpose === 2, "前提: 移調している曲");
  daw.sleepMs(500);
  daw.exportWavRange(daw.scriptArgs.dir + "/export.wav", 0.0, 2.0, 60000);
}

const stages = {
  old: stageOld,
  ramp: stageRamp,
  loop: stageLoop,
  loopback: stageLoopback,
  ahead: stageAhead,
  cutoff: stageCutoff,
  bake: stageBake,
  returns: stageReturns,
  transposed: stageTransposed,
};
const stage = stages[daw.scriptArgs.stage];
check(stage !== undefined, "unknown stage: " + daw.scriptArgs.stage);
stage();
