# クリップの内容ウィンドウ (r.md #44)

リンクしたクリップ (= `content_id` 共有) でも **開始・終了は clip ごとに独立** という
`plan_clip_share_clone.md` §2.1 の仕様
(「共有可能な clip 内容 … length は持たない (各 clip 側の length_beats が表示範囲を決める)」)
を、モデルと再生の両側で成立させる。

## 1. いまの壊れ方

| # | 事象 | 場所 |
|---|---|---|
| A | audio clip の端 trim が **共有 content を直接書き換える** (`source_start/end_frames` / `event_length_beats`)。 リンク相手の波形と再生範囲まで変わる | `daw_gui/src/handler/clips.rs` `resize_clip` の trim 経路 |
| B | audio engine が **clip 窓で gate していない**。 鳴る範囲は content の event 長だけで決まり、`clip.length_beats` は無視される | `daw_audio/src/audio_clip_renderer.rs` `compile` / `render_audio_events` |
| C | 左端 trim が content を **絶対時間に留めない** (MIDI は clip ごと右へずれる)。 audio だけ「source を head-chop する」補償で辻褄を合わせていた | 同 `resize_clip` / `trim_audio_event` |

A + B の合成で「リンクしたクリップの開始・終了が共有されている」ように見える。
MIDI / 映像 / 画像 / 字幕は clip 窓で gate 済みなので A の影響を受けない。

## 2. 最終形 — clip は content への「窓」

REAPER の item (`POSITION` / `LENGTH` / `SOFFS`)、Ableton の clip start/end marker と同じモデル。

```
content (共有・不変)     |----[a]----[b]----[c]----|      content-local 拍
clip 1  window                |=========|                  offset=2, length=5
clip 2  window                          |=======|          offset=7, length=4
song                    ---------------------------------> song-absolute 拍
```

- `Clip.content_offset_beats` (新規、既定 0) = **clip の左端が content のどの拍に当たるか**。
- `Clip::content_origin_beat()` = `start_beat - content_offset_beats`
  = content-local 拍 0 が置かれる song-absolute 拍。**content ↔ song の唯一の換算口**。
- clip が見せる content の窓 = `[content_offset_beats, content_offset_beats + length_beats)`。
- **trim は clip 側 3 フィールド (`start_beat` / `length_beats` / `content_offset_beats`) だけを
  書き換える。content には一切触れない。**
  - 右端 trim: `length_beats` のみ
  - 左端 trim: `start_beat += δ`, `length_beats -= δ`, `content_offset_beats += δ`
  - 左端を外へ伸ばすと `content_offset_beats` は負になり得る (= 先頭に無音/空白が付く)。
    content を壊さないので、伸ばし直せば元の中身がそのまま復帰する。
  - 例外は 2 つ (`ClipContent::follow_window`)。字幕は時間軸を持たず、窓が見えている間ずっと出る。
    - 絵 (画像 / 映像): 端を動かす前に窓いっぱいに出ていた絵は、動かした後も窓いっぱいに出る。
    - 端に付いた fade: 中身を見ているのがそのクリップだけなら、端と一緒に動く。共有している中身では窓だけが縮み、
      隠れた fade は線からも音からも消える (リンク先の fade は残る)。そこへ fade を付け直すと、見えている端に付く —
      隠れた端がリンク先に見えているなら、付ける前に自分の中身を持つ (`Song::edit_clip_fades`)。
- `AutomationClip` も同一フィールドを持つ (`Clip` と同形なので対称に扱う)。

Stretch (Shift+端 drag) は content を書き換える操作なので従来どおり共有時は fork する (伸び縮みする中身の無い字幕は
trim と同じ)。

端を動かす口は `common/src/model/clip_edges.rs` の `Song::trim_clip` / `stretch_clip` / `extend_clip_to` だけ。隣の
クリップを削るのも、絵と fade を端に合わせるのも、ここが一度に行う。例外は、ノートを置いたときに窓を空きへ広げる
`Song::land_notes` (`common/src/model/note_landing.rs`、[plan_note_ownership.md](plan_note_ownership.md)): 空きの中で止めて
あるので窓の値だけを書き、隣は削らない。

## 3. 再生・描画の gate

| 対象 | いま | あるべき |
|---|---|---|
| MIDI (sequencer) | `note.start_beat ∈ [0, length)` | `∈ [offset, offset+length)`、絶対位置は `content_origin_beat() + note.start_beat` |
| audio (clip renderer) | gate 無し | event の**時間写像は据え置き**のまま、出力範囲を clip 窓と交差させる (`gate_start_beat` / `gate_end_beat`) |
| 映像 / 画像 | clip 範囲で gate 済 | `clip_local = playhead - start_beat + offset` に変更するだけ |
| 字幕 | clip 範囲で gate 済 | 中身に時間軸が無い (v55) ので、窓が見えている間ずっと出る |
| automation | `local = song_beat - clip.start_beat` | `song_beat_to_content(song_beat)` |

audio を「source 窓を切り詰める」のではなく「出力範囲を交差させる」形にするのが要点。
warp marker / slice onset / reverse / spectral stretch はすべて event 内部の写像に依存するので、
`source_start_frames` を動かすと壊れる (いまの `trim_audio_event` が抱えていた本質的な問題)。

## 4. 波形・プレビューの座標系

widget (`daw_gui/src/widgets/arrangement`) は **clip 窓ローカル**だけを知る。
view 組み立て側が `event.event_start_in_clip_beats - content_offset_beats` を渡すので、
widget 側の x 写像 (`clip_len_beats` で割る 1 本) は変更不要。fade の
`EventFade::start_in_clip_beats` も同じ変換を通す。

piano roll は content 全体を表示するが、ふつうの濃さで出すのは窓の中で始まる (鳴る) ノートだけ。窓の外で始まるノートと、
窓の終わりを越えた尻は薄く出し、そこに別のクリップがあればそちらのノートだけを出す
([plan_note_ownership.md](plan_note_ownership.md) §4)。拍は `Song::editor_origin_beat` (アレンジは `content_origin_beat()`、
セルは 0) から数える。

## 5. split の扱い

口は `Song::split_clips` (`common/src/model/content_split.rs`) 1 本 (`E` / `Shift+E`・セクションの境界・範囲操作の両端)。
content の要素を切り口で切ってから、**窓を片に割る**。片は同じ content を別の窓で見るので、窓の外に隠れていた素材は
失われず、切った後に端を伸ばせば続きが出る。

- 切断位置は clip-local ではなく **content-local** (`Clip::song_to_content_beat`)。右の片の `content_offset_beats` は
  切り口まで進む。
- 切り口を跨ぐ note は「元 + 『ー』」の 2 つにする (歌詞の本文があれば『ー』ではなく本文の次の字。[plan_note_ownership.md](plan_note_ownership.md) §3) (窓は発音開始が窓内の note しか鳴らさないので、切らないと右の片から
  消える)。同じ content を見るほかのクリップの鳴り方を変えないために分ける条件は、`Song::cut_clip_contents` の doc。
- 字幕は中身が 1 つの文なので、右の片は自分の中身を持つ (`Song::give_pieces_own_text`)。

## 5.1 glue の扱い

glue は複数 clip を 1 つの新 content へ焼き込む。窓の導入で、**窓の外の note / event を
含めてはいけない**(左端 trim で隠した中身が結合で復活してしまう)。
`crop_audio_event` / `crop_video_event` で窓と交差する部分だけを切り出し、
combined-local への写像も `content_origin_beat()` 基準にする。

## 6. 永続化

- `CURRENT_VERSION` 31 → 32。`content_offset_beats` は `#[serde(default)]` = 0 なので
  v31 以前はそのまま 0 で読める (= 既存 project の見た目は不変)。
- bincode derive のフィールドが増えるので **`make build` で 3 exe すべて再生成**が必要
  (`feedback_workspace_build_for_protocol_changes`)。`common/build.rs` の `WIRE_SOURCES` は
  `model/content.rs` / `model/automation.rs` を既に含むので fingerprint は自動で変わる。

## 7. 受け入れ基準

1. リンクした audio clip の片方を右端 trim → 相方の波形・再生範囲が変わらない
2. リンクした audio clip の片方を左端 trim → 相方が変わらず、自分は content が絶対時間に留まる
3. 左端を戻すと trim で隠れた中身がそのまま復帰する (content が破壊されていない)
4. MIDI clip の左端 trim でノートが右へずれない (隠れるだけ)
5. audio clip の `length_beats` を縮めると **音も**そこで切れる (いままで切れなかった)
6. v31 project を読み込んでも見た目・音が変わらない (`content_offset_beats = 0`)
