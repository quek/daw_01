# 時間範囲操作 — Live §6.11 "…Time" コマンド群

範囲選択 (`docs/plan_range_selection.md`) の **時間そのもの** を全トラック縦断で動かす
コマンド群。plan_range_selection §8 で「今回は入れない」としていたものを入れる。

一次情報: Ableton Live 12 Reference Manual §6.11 "Using the …Time Commands"
(<https://www.ableton.com/en/live-manual/12/arrangement-view/>)。要点:
「全トラックに効く」「Insert Silence は insert marker に入る」(Paste Time の位置は書かれていない)
「範囲内の拍子マーカーも一緒に動く」。Copy Time は §6.11 の本文に無く、ショートカットの表 (§43.16 Arrangement View、
<https://www.ableton.com/en/live-manual/12/live-keyboard-shortcuts/>) の Cut Time と Paste Time の間に載っている。

## 1. 確定した仕様 (2026-09-06)

| コマンド | キー (Live と同じ) | 挙動 |
|---|---|---|
| 時間をカット (Cut Time) | `Ctrl+Shift+X` | 範囲の時間ごとの写しを clipboard へ載せてから、範囲の時間を全トラックから取り除いて詰める |
| 時間をコピー (Copy Time、2026-12-28 追加) | `Ctrl+Shift+C` | 範囲の時間ごとの写しを clipboard へ載せる。曲も範囲選択も変えない |
| 時間を貼り付け (Paste Time) | `Ctrl+Shift+V` | clipboard の写しを **範囲選択の先頭** に時間ごと差し込む (以降を押し出す)。貼った時間が新しい範囲選択になる |
| 時間を複製 (Duplicate Time) | `Ctrl+Shift+D` | 範囲を直後に時間ごと複製する。範囲選択は複製先へ移る (連打で繰り返せる) |
| 時間を削除 (Delete Time) | `Ctrl+Shift+Delete` | 範囲の時間を全トラックから取り除いて詰める。範囲選択は消える |
| 無音を挿入 (Insert Silence) | `Ctrl+I` | **範囲の先頭に範囲の長さぶん** の空き時間を差し込む (ダイアログ無し)。範囲選択はそのまま (= 差し込んだ空き時間) |

- **スコープは全トラック** (Live §6.11)。範囲選択のレーン集合は見ない — 時間区間だけを見る。
  clip / automation clip (トラック + master の song lane) / scale 変化点 / コードの箱 / カメラのショット /
  曲の拍を起点にするモジュレーターの起点 / セクション帯 / `length_beats` が一緒に動く。曲の外に住む再生ループ範囲と
  範囲選択も、中身に付いていく (`edit_song_rippling`)。再生位置とホーム位置は動かさない。
- **差し込み位置は範囲選択の先頭** (daw_01 は insert marker を持たない — plan_range_selection
  §2.3。範囲が無ければ status に理由を出して何もしない)。
- **clipboard の写し** は `ClipboardPayload::Time(TimeRangeCopy)`: 範囲の長さ +
  全トラックの clip / automation clip (トラック id / レーン id で宛先を引く) + content の写し +
  scale 変化点 + コードの箱 + カメラのショット + 範囲に完全に入る帯。素の `Ctrl+V` に載っていても Paste Time として貼る。
  content は共有し (linked)、元がもう無ければ写しから作る。貼り先のトラック / レーンが無い中身は貼らず、数を status に出す。
  オートメーションクリップも共有する (普通の貼り付けは独立した写しだが、時間を複製に合わせる。2026-12-28 決定)。
- **貼れるのは写した曲の中だけ** (2026-12-28 決定)。別の曲では何も変えず、理由を status に出す。同じ曲かは普通の貼り付けと
  同じ決め方 (`AppData::paste_source`) なので、閉じて開き直した曲と、別名で保存した別の版も別の曲になる。
- **写しが持つもの**: 範囲の頭で効いていた調も運ぶ。カメラのショットは、範囲の中を指していれば写しの方を、外を指していれば
  そのまま同じ所を見せる。複製の写しは、範囲の頭より前から鳴っているノートを鳴らさない (窓は、頭が中にあるノートだけを
  鳴らす)。カットは両端でノートを切ってから写すので、貼り戻せば元どおり鳴る。
- **セクション帯** (Studio One 流): 削除範囲に完全に入る帯は消え、またぐ帯は重なりぶん縮む。
  挿入点をまたぐ帯は挿入ぶん伸びる。複製 / 貼り付けで運ぶ帯は範囲に完全に入っていたものだけで、帯は重ねられないので、
  別の帯の途中へ貼ると運んだ帯は残らない。
- **境界をまたぐもの** (クリップ・オートメーション・コードの箱・カメラのショット) は、何かを動かす前に全部の境界で割る。
  跨ぐノートも割れる (削除では、後ろに残る片のために範囲の終わりだけで切る)。頭が窓の外に隠れていて鳴っていなかった
  ノートは割らない (`Song::cut_clip_contents`)。写した範囲の中へ貼っても、写しのノートは割れない
  (`Song::unshare_cut_notes`)。挿入点をまたぐクリップも割れて右半分が押し出される (Live と同じ)。調は次の変化点まで続くので
  割らず、境界から先で効いていた調を、動いた先へ置き直す。

## 2. 実装

- `common/src/model/ripple.rs` — 時間の動かし方 `Ripple` (差し込む / 取り除く / 入れ替える) と、曲をそのとおりに動かす
  唯一の口 `Song::ripple`。セクションの移動・複製・範囲ごとの削除 (`section_ops.rs`) もここを通る。
- `common/src/model/time_ops.rs` — `Song::copy_time_range` / `delete_time_range` / `cut_time_range` /
  `insert_time` / `paste_time_range` / `duplicate_time_range` と `TimeRangeCopy`。
- `daw_gui/src/handler/range_ops.rs` — `handle_time_event` から `remove_time` (削除とカット) / `duplicate_time` /
  `insert_silence` / `paste_time` へ。
- 入口: `view/shortcuts.rs` / `view/root.rs` / `view/clipboard_ops.rs::paste_time` /
  Edit メニュー (`view/menu_bar.rs`)。Copy Time は曲を変えないので event を通さず、普通のコピーと同じく view が
  その場で clipboard へ書く (`clipboard_ops::copy_time`)。
- テスト: `common/src/model/boundary_tests.rs` (時間に置くもの全種類の表)、`common/src/model/tests.rs` の
  `delete_time_range_*` / `insert_time_*` / `duplicate_time_range_*` / `paste_time_range_*`、
  `daw_gui/src/view/root/undo_event_tests.rs` の `ctrl_shift_c_*`。
