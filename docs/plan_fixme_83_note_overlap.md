# FIXME #83 — MIDI ノートを重ねない (Bitwig / Ableton 流)

## ゴール

同一ピッチの MIDI ノートが時間的に重ならない不変条件を、ノート編集の全経路で常時強制する。
異なるピッチは自由に重なれる (= 和音)。Ableton / Bitwig 同様、トグルは設けず常時 ON。

## 一次情報 (調査済)

- **同一ピッチのみ**対象。MIDI 仕様上、同一 note/ch で NoteOff 前の 2 つ目の NoteOn は invalid
  (Ardour manual)。異なるピッチは和音として共存。
- **last-note-wins**: 後から置いた / 編集したノートが勝ち、既存を切り詰める
  (REAPER manual "last note … is always preferred"、Ableton manual)。
- **末尾重なり** (loser が winner より前に始まる) → loser の末尾を winner 開始位置でトリム。
- **完全被覆** → loser 削除。
- **長いノートの中央に短いノート** → トリム (切り詰め)。**auto-split しない** (split は別操作)。
  全 DAW 共通 (Ableton / REAPER / Ardour)。
- **先頭重なり** (winner が loser の先頭を覆い、loser が winner より後ろまで伸びる) →
  **loser の後半を残す** (開始を winner 終端へ前送り)。REAPER 流の最も非破壊的な挙動。
  ※ Ableton は丸ごと削除するが、ユーザー判断で「後半を残す」を採用 (2026-06-21)。
- **録音 (リアルタイム MIDI overdub) には適用しない**。Ableton / Bitwig も overdub は別系統で
  重なりを残す。本機能はエディタ操作のみ。

## 比べる相手 (2026-12-28)

曲の中のノートは、**一緒に見えている所だけ**を比べる (`resolve_visible_overlaps`、`common/src/model/note_overlap.rs`)。同じ中身を
見せるクリップが複数あるとき (リンクした写し・割った片)、どのクリップの窓でも重なって見えないノートどうしは切らない。全長で
比べると、割った片の片方を直しただけで、もう片方でだけ鳴るノートが切れる。全長で比べる `resolve_note_overlaps` は、まだ曲に
置いていないノートの並び (クリップの結合) にだけ使う。勝ち負けと切り方は下のとおりで、どちらも同じ。

## SSoT: 解消は 1 つの純関数に集約

```rust
/// 同一ピッチの重なりを解消し、不変条件を強制する。
/// winners = 直前に追加/移動/サイズ変更/コピーされたノートの id (`Note::id`。衝突時に勝つ側)。
fn resolve_note_overlaps(notes: &mut Vec<Note>, winners: &[u32])
```

### アルゴリズム

1. **Phase B (winner 同士)**: pitch ごとに start 昇順に並べ、隣接する winner が重なれば
   前のノートの末尾を後のノート開始位置でトリム (後勝ち)。長さ 0 になれば削除。
   → 時間量子化・ピッチ量子化・glue でのみ発生 (move/copy 等は並進なので不変)。
2. **Phase A (winner → loser)**: 各 winner (開始の早い順) について同一ピッチの loser を走査し:
   - 完全被覆 → loser 削除
   - loser が winner より前に始まる → loser 末尾を winner 開始でトリム (末尾重なり + 中央挿入 = truncate-not-split)
   - それ以外 (loser 先頭が覆われ後半が残る) → loser 開始を winner 終端へ前送り、後半を残す
   - トリム結果が ε 以下になれば削除
3. **削除適用**: 消えると決めたノートを取り除く。

ノートは content の中で一意な安定 id (`Note::id`) で指すので、消えたノートがあっても残りの指し先は変わらない
(参照の付け替えは無い)。widget は commit-by-release なので各操作で解消は 1 回。notes は content_id 単位所有 = linked clip
全 sibling に自動反映 (SSoT)。

## 適用箇所

書く口は 3 つ: ノートを置く `Song::plan_note_landing` → `Song::land_notes` (描く・動かす・写す・貼る・伸縮する・D・カーソルキー・
ステップ入力)、中身を書き換える `Song::rewrite_notes` (クオンタイズ・クリップの逆再生・音階へ寄せる・消す・結合)、新しい中身を作るクリップの結合。
下の表は導入したときの関数名で、勝つノートと選択の決まりは今も同じ。カーソルキーは押し始めの姿から置き直すので、通り過ぎただけの
ノートは切れない (`handler::note_nudge`)。

| 関数 | winners | 終わった後の選択 |
|---|---|---|
| `add_note` | 新しいノート | 新しいノート |
| `set_note_positions` (move) | 動かしたノート | 選んでいたノートのまま |
| `set_note_spans` (端ドラッグの長さ変更・伸縮) | 長さを変えたノート | 選んでいたノートのまま |
| `copy_notes` (Ctrl+drag) | 複製 | 複製 |
| `duplicate_selected_notes` (D) | 複製 | 複製 (範囲を後ろへ送る) |
| `paste_notes_at` | 貼ったノート | 貼ったノート |
| `step_input_note_on` | 新しいノート | 新しいノート |
| `quantize_selected_notes` / `quantize_clip_notes` (時間) | 動かしたノート | 選んでいたノートのまま |
| `quantize_pitches_to_scale` | 音程を変えたノート | 選んでいたノートのまま |
| `action_glue_selected_clips` | 合成 note 全部 | (note selection 無し) |

**適用しない**: `record_midi_note_on/off` (録音 overdub は対象外)、`set_note_lane_values` /
`set_note_lyrics` / `set_clip_voice` 等 (位置・長さ・ピッチを変えない)、
`Song::stretch_clip` / `Song::split_clip` / `Song::split_clips_at` (線形写像・分割で新たな重なりを生まない)。

## テスト (純関数、`mod note_overlap_tests`)

`fn note(start, dur, pitch)` ヘルパーで Vec<Note> を組み `resolve_note_overlaps` を直接検証:
完全被覆=削除 / 末尾重なり=トリム / 先頭重なり=後半残す / 中央挿入=truncate-not-split (note 数不変) /
異ピッチ不干渉 / 隣接は不干渉 / winner 同士の量子化衝突 / 同位置 winner の dedup。
