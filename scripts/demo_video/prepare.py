"""デモ用プロジェクトの用意 (run.sh から呼ぶ)。

  prepare.py stress-song <dir>              65 トラック・513 クリップ・2 万ノートの曲を <dir>/stress_song.js に書く
  prepare.py stress-view <stress.daw> <snow.daw>   保存した大量トラックの曲の view を、雪と同じ画面割りにする
  prepare.py snow <snow.daw>                雪のコピーに「間奏」シーンとフォローアクションを足す
"""
import copy
import json
import math
import sys

MATS = ["m0_chords", "m1_kick", "m2_hat", "m3_snare", "m4_bass", "m5_pad", "m6_sweep", "m7_arp"]


def stress_song(d):
    fr = 16 * 48000
    clip = 32.0
    song = {"bpm": 120.0, "time_sig": [4, 4], "length_beats": 256.0, "tracks": [], "clip_contents": {}, "audio_sources": {}}
    for i, m in enumerate(MATS):
        song["audio_sources"][str(i + 1)] = {"path": {"Absolute": f"{d}/{m}.wav"}, "sample_rate": 48000,
                                             "channels": 2 if i == 0 else 1, "frames": fr}
        song["clip_contents"][str(i + 1)] = {"type": "Audio", "events": [{
            "source_id": i + 1, "event_start_in_clip_beats": 0.0, "event_length_beats": clip,
            "source_start_frames": 0, "source_end_frames": fr, "gain_db": 0.0, "pan": 0.0,
            "pitch_semitones": 0.0, "formant_semitones": 0.0, "stretch_mode": "Raw",
            "fade_in_beats": 0.0, "fade_out_beats": 0.0, "fade_in_curve": "Linear", "fade_out_curve": "Linear",
            "reversed": False, "muted": False}]}
    n = 20000
    notes = []
    for k in range(n):
        b = k * 256.0 / n
        p = 60 + 24 * math.sin(b * 0.7) * math.cos(b * 0.13) + 6 * math.sin(k * 1.7)
        notes.append({"id": k + 1, "start_beat": round(b, 4), "duration_beats": 0.25,
                      "pitch": int(max(24, min(108, p))), "velocity": 90})
    song["clip_contents"]["100"] = {"type": "Midi", "notes": notes, "next_note_id": n + 1}
    song["tracks"].append({"id": 1, "name": "20000 notes", "volume": 1.0, "pan": 0.0, "muted": False, "solo": False,
                           "clips": [{"id": 1, "name": "20000 notes", "start_beat": 0.0, "length_beats": 256.0, "content_id": 100}],
                           "next_clip_id": 2})
    tid = 1
    for t in range(64):
        tid += 1
        m = t % 8
        clips = [{"id": c + 1, "name": MATS[m][3:], "start_beat": c * clip, "length_beats": clip, "content_id": m + 1}
                 for c in range(8)]
        song["tracks"].append({"id": tid, "name": f"Audio {t + 1:02d} {MATS[m][3:]}", "volume": 1.0 if t == 0 else 0.0,
                               "pan": 0.0, "muted": False, "solo": False, "clips": clips, "next_clip_id": 9})
    song["next_track_id"] = tid + 1
    song["next_content_id"] = 101
    song["next_audio_source_id"] = 9
    with open(f"{d}/stress_song.js", "w") as f:
        f.write("const STRESS_SONG = " + json.dumps(song, ensure_ascii=False) + ";\n")


def stress_view(stress_path, snow_path):
    d = json.load(open(stress_path))
    snow = json.load(open(snow_path))["view"]
    v = d["view"]
    for k in ("arrange_header_w", "launcher_layout", "launcher_width", "launcher_scene_col_w", "panels"):
        v[k] = copy.deepcopy(snow[k])
    v["panels"]["mixer_frac"] = 0.22
    v["panels"]["editor_frac"] = 0.30
    v["arrange_track_row_h"] = 30.0  # 16 だとクリップの中身の高さが 0 になって波形が出ない
    v["arrange_zoom_x"] = 3.0
    v["arrange_follow"] = "Off"
    json.dump(d, open(stress_path, "w"), ensure_ascii=False)


def snow(path):
    d = json.load(open(path))
    s = d["song"]
    s["scenes"] = [
        {"id": 1, "name": "歌", "follow": {"enabled": True, "a": "Next", "b": "NoAction", "chance_a": 100,
                                          "linked": False, "time_beats": 16.0, "multiplier": 1}},
        {"id": 2, "name": "間奏", "follow": {"enabled": True, "a": "Previous", "b": "NoAction", "chance_a": 100,
                                            "linked": False, "time_beats": 8.0, "multiplier": 1}},
    ]
    # 間奏 = 歌のセルを Vox と口パク以外だけ複製 (映像のセルは残して画が消えないようにする)
    for t in s["tracks"]:
        cells = t.get("session_clips") or []
        if not cells or t["name"] in ("Vox", "口パク"):
            continue
        c = copy.deepcopy(cells[0])
        c["scene_id"] = 2
        c["clip"]["id"] = t["next_clip_id"]
        t["next_clip_id"] += 1
        cells.append(c)
    s["ids"]["next_scene_id"] = max(s["ids"]["next_scene_id"], 3)
    d["view"]["launcher_width"] = 270.0  # シーン 2 列が見える幅
    json.dump(d, open(path, "w"), ensure_ascii=False)


cmd = sys.argv[1]
if cmd == "stress-song":
    stress_song(sys.argv[2])
elif cmd == "stress-view":
    stress_view(sys.argv[2], sys.argv[3])
elif cmd == "snow":
    snow(sys.argv[2])
else:
    sys.exit(f"unknown command {cmd}")
