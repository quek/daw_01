"""録画 (rec.mp4) と録音 (rec.wav) に、キャプション・ミキサー場面の拡大インセット・タイトルを重ねて
<WORK>/daw_01_demo.mp4 を作る。

  compose.py <WORK>

DEMO_AV_SEC: 録音が録画より先行する秒数 (既定 0.035)。再生ボタンを押したフレームと、録音の
無音が明けた時刻の差で測る (これまでの実測は 31〜37 ms)。
"""
import os
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
S = sys.argv[1]
marks = {}
for line in open(f"{S}/demo.marks"):
    w = line.split(" ", 2)
    if w[0] != "CAP":
        marks[w[0]] = float(w[1])
V0 = marks["VREC"]
T0 = (marks["START"] - V0) / 1000 + 1.0  # 起動と曲の読み込みは切り捨てる
AV = float(os.environ.get("DEMO_AV_SEC", "0.035"))
END = (marks["CAPOFF"] - V0) / 1000 - T0 + 0.4
zon = (marks["ZOOMON"] - V0) / 1000 - T0
zoff = (marks["ZOOMOFF"] - V0) / 1000 - T0
os.makedirs(f"{S}/cap", exist_ok=True)
out = subprocess.run([sys.executable, "-I", f"{HERE}/make_caps.py", S, str(V0), str(T0)],
                     capture_output=True, text=True, check=True).stdout
ncap = sum(1 for line in out.splitlines() if line.startswith("cap"))
ov = open(f"{S}/cap/overlay.txt").read()
f = [
    "[0:v]setpts=PTS-STARTPTS,fade=t=in:st=0:d=0.4[base0];",
    # インセット: 先頭 3 ch の Comp / EQ / 帯を 1.6 倍で右上に
    "[base0]split[bm][bz];",
    "[bz]crop=420:420:360:240,scale=672:672:flags=lanczos,pad=678:678:3:3:color=0x78AAE6[zin];",
    f"[bm][zin]overlay=1225:95:enable='between(t,{zon:.3f},{zoff:.3f})'[base];",
    ov,
    f"[vcap]fade=t=out:st={END - 0.8:.3f}:d=0.8,format=yuv420p,fps=30[vmain];",
]
t = ncap + 1
f += [
    f"[{t}:v]fps=30,format=yuv420p,fade=t=in:st=0:d=0.4,fade=t=out:st=2.5:d=0.5[vtitle];",
    f"[{t + 1}:a]asetpts=PTS-STARTPTS,afade=t=out:st={END - 0.8:.3f}:d=0.8[amain];",
    f"[{t + 2}:a]atrim=0:3,asetpts=PTS-STARTPTS[atitle];",
    "[vtitle][atitle][vmain][amain]concat=n=2:v=1:a=1[v][a]",
]
open(f"{S}/cap/filter.txt", "w").write("\n".join(f))
args = ["ffmpeg", "-v", "error", "-y", "-ss", f"{T0}", "-t", f"{END:.3f}", "-i", f"{S}/rec.mp4"]
for i in range(ncap):
    args += ["-loop", "1", "-t", f"{END:.3f}", "-i", f"{S}/cap/c{i}.png"]
args += ["-loop", "1", "-t", "3", "-i", f"{S}/cap/title.png"]
args += ["-ss", f"{T0 - AV:.3f}", "-t", f"{END:.3f}", "-i", f"{S}/rec.wav"]
args += ["-f", "lavfi", "-t", "3", "-i", "anullsrc=r=48000:cl=stereo"]
args += ["-/filter_complex", f"{S}/cap/filter.txt", "-map", "[v]", "-map", "[a]",
         "-c:v", "libx264", "-crf", "20", "-preset", "medium", "-c:a", "aac", "-b:a", "192k",
         "-movflags", "+faststart", f"{S}/daw_01_demo.mp4"]
subprocess.run(args, check=True)
