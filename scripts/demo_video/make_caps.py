"""キャプション (下中央のチップ) とタイトルカードの PNG、ffmpeg の overlay filter を <WORK>/cap に作る。

  make_caps.py <WORK> <映像 t=0 の wall ms> <切り出し開始 (映像の秒)>

フォントは DEMO_FONT (無ければ fc-match の Noto Sans CJK JP)。可変フォントなら太さを軸で選ぶ。
"""
import os
import subprocess
import sys

from PIL import Image, ImageDraw, ImageFont

S = sys.argv[1]
V0 = float(sys.argv[2])
T0 = float(sys.argv[3])
FONT = os.environ.get("DEMO_FONT") or subprocess.run(
    ["fc-match", "-f", "%{file}", "Noto Sans CJK JP"], capture_output=True, text=True, check=True).stdout
W, H = 1920, 1080


def font(size, weight):
    f = ImageFont.truetype(FONT, size, index=0)
    try:
        f.set_variation_by_axes([weight])
    except OSError:
        pass  # 可変フォントでない
    return f

fk, ft = font(30, 700), font(30, 500)

caps, end = [], None
for line in open(f"{S}/demo.marks"):
    w = line.rstrip("\n").split(" ", 2)
    if w[0] == "CAP":
        caps.append(((float(w[1]) - V0) / 1000 - T0, w[2]))
    elif w[0] == "CAPOFF":
        end = (float(w[1]) - V0) / 1000 - T0

def chip(key, text, path):
    img = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    d = ImageDraw.Draw(img)
    pad, gap = 18, 18
    kb = d.textbbox((0, 0), key, font=fk); tb = d.textbbox((0, 0), text, font=ft)
    kw, tw = kb[2] - kb[0] + 28, tb[2] - tb[0]
    bw, bh = pad + kw + gap + tw + pad + 6, 64
    x0, y0 = (W - bw) // 2, H - 150
    d.rounded_rectangle((x0, y0, x0 + bw, y0 + bh), 14, fill=(18, 20, 26, 232), outline=(120, 170, 230, 255), width=2)
    kx0, ky0 = x0 + pad, y0 + 12
    d.rounded_rectangle((kx0, ky0, kx0 + kw, ky0 + bh - 24), 8, fill=(226, 232, 240, 255))
    d.text((kx0 + 14 - kb[0], ky0 + (bh - 24 - (kb[3] - kb[1])) // 2 - kb[1]), key, font=fk, fill=(20, 24, 32, 255))
    d.text((kx0 + kw + gap - tb[0], y0 + (bh - (tb[3] - tb[1])) // 2 - tb[1]), text, font=ft, fill=(240, 243, 248, 255))
    img.save(path)

parts = []
for i, (t, txt) in enumerate(caps):
    key, text = txt.split("|", 1)
    chip(key, text, f"{S}/cap/c{i}.png")
    t1 = caps[i + 1][0] if i + 1 < len(caps) else end
    parts.append((i, max(t, 0.0), t1))

# タイトルカード
img = Image.new("RGB", (W, H), (30, 33, 40))
d = ImageDraw.Draw(img)
f1, f2 = font(96, 700), font(40, 500)
t1, t2 = "daw_01", "VOICEVOX の歌声合成を組み込んだ Rust 製 DAW"
b1, b2 = d.textbbox((0, 0), t1, font=f1), d.textbbox((0, 0), t2, font=f2)
bw = max(b1[2], b2[2]) + 160
d.rounded_rectangle(((W - bw) // 2, 380, (W + bw) // 2, 700), 18, outline=(120, 170, 230), width=3)
d.text(((W - b1[2]) // 2, 420), t1, font=f1, fill=(240, 243, 248))
d.text(((W - b2[2]) // 2, 590), t2, font=f2, fill=(200, 210, 225))
img.save(f"{S}/cap/title.png")

with open(f"{S}/cap/overlay.txt", "w") as f:
    prev = "[base]"
    for k, (i, a, b) in enumerate(parts):
        out = f"[o{k}]" if k + 1 < len(parts) else "[vcap]"
        f.write(f"{prev}[{i + 1}:v]overlay=0:0:enable='between(t,{a:.3f},{b:.3f})'{out};\n")
        prev = out
for p in parts: print("cap", p)
print("end", end)
