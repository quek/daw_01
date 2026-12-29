# プラグインホストの直しの計画 (束 1〜4)

[plugin_spec_review.md](plugin_spec_review.md) の食い違いのうち、束 1〜4 を直す順と commit の分け方。番号は同じ文書の番号で、
中身・直し方・確かめ方はそちらが正本。ここには順番と、そこに無い判断だけを書く (2026-12-29)。

**状態: 未着手。** ユーザーがどこまで直すかを決めてから始める。

## 決まっていること

- 1 項目 1 commit。テストは同じ commit に入れる。
- `main` への取り込みは 4 回に分ける。

| 回 | 中身 | 取り込む前に要ること |
|---|---|---|
| 1 | 束 1 と、束 3 の 15 | 次の起動で全プラグインの走査が走ることをユーザーに伝える |
| 2 | 束 2 | なし |
| 3 | 束 3 の残り | なし |
| 4 | 束 4 | 響きを待つ上限をユーザーに決めてもらう (着手の前) |

12・15・37 は走査の結果が変わる。`PORT_PROBE_VERSION` (`common/src/plugin_db.rs`) を上げると、次の起動で自動の走査が走り、
入っているプラグインを全部読み込む。上げるのを 1 回で済ませるため、3 つを 1 回目にまとめる。

## 順番

### 束 1: エディタ

1. **32** 大きさを変えたら、`getSize` の答えによらず `onSize` を呼ぶ。
2. **14** `IRunLoop` の登録の持ち主を、画面ごとから DSO ごとに変え、画面を閉じたときに捨てるのをやめる。
3. **13** `setHostContext` を渡す。登録の持ち主が DSO にあること (2 番) が前提。
4. **12** 走査でも、別の部品の controller を作ってエディタの有無を調べる。
5. **36** ほかの窓から戻ったとき、focus を中の窓へ渡す。
6. **37** LV2 の UI の説明ファイルを読んでから、必須の機能と大きさ固定を見る。

12 を先に直すと、隠れている 32・14・13 が表に出る (SDK 3.8 + VSTGUI 4.15 のエディタは plugin host ごと落ちる)。順番を入れ替えない。
5 と 6 は独立。

### 束 2: 消える・戻る

1. **5** 窓の編集の列をやめ、param ごとに最後の値だけを持つ表にする。
2. **3** 処理の並びに居ないプラグインへ、保存の前に編集を届ける。1 番の表を使う。
3. **4** LV2 の窓の値を、書いた時点で保存の元にも入れる。
4. **18** `lv2:enabled` を、窓から書けて保存されるポートにする。
5. **16** LV2 の窓の操作と `StateChanged` を、未保存の判定に入れる。
6. **38** LV2 の save / restore の失敗を、失敗として返す。
7. **39** VST3 の画面側 (controller) の設定も保存する。形は下の節。

### 束 3: 鳴らない

1. **26** `noteId` が -1 のノートを 0 番にしない。
2. **47** 鍵が -1 の note-off を、鳴っているノートの控えから探して止める。
3. **11** CLAP の出力の `CLAP_EVENT_MIDI` をノートに直す。
4. **10** CLAP のノートを受けない port には `CLAP_EVENT_MIDI` で送る。
5. **15** LV2 の楽器の判定。1 回目の取り込みに入れるので、束 1 と一緒に作る。

### 束 4: 書き出しの終わり

1. **25** 書き出し中であることを VST3 の準備の段階で伝え、終わったら戻す。activate に渡す最小の長さは
   `MIN_BLOCK_FRAMES` (1) のまま変えない (`97337b35`)。
2. **8 の前半** プラグインと内蔵のディレイ・リバーブの、響きの長さを daw_audio に集める。IPC の型が増える (3 exe を揃えてビルド)。
3. **8 の後半** 終わりの決め方を変える。形は下の節。

## 短いブロック (1〜63 フレーム) の影響

`7665f3eb` と `ab9e3b75` から、再生では曲のループの端と count-in の終わりでブロックを割るので、デバイスの 1 回に `process()` が 2 回以上
走り、片方が 1〜63 フレームになりうる。書き出しは今までどおり `max_frames` ずつ描き、端数は最後の 1 回だけ (`daw_audio/src/export.rs`)。

| 項目 | 影響 | 直すときにすること |
|---|---|---|
| 25 | 動かし直す道でも最小の長さを渡す | `processMode` だけを変え、`MIN_BLOCK_FRAMES` を渡すのは残す |
| 5 | 1 回に載らない編集を次のブロックへ回すので、次が 1 フレームのことがある | 回した分は offset 0 に置く。1 フレームのブロックで残りが出ることをテストに入れる |
| 3 | 止まっているプラグインを保存の前に 1 回処理させる | CLAP は 1 フレームでも規格上は足りる。LSP の形の見本で値が移ることを確かめて長さを決める (VST3 は `numSamples` = 0) |
| 4 | LV2 の窓への値の通知が、デバイスの 1 回に 2 回以上起きうる。直すまでは、つまみが古い値へ戻る機会が増えうる | テストで、短いブロックを挟んでも古い値が窓へ行かないことを見る |
| 10・11 | 影響なし。ブロックの外の時刻のノートは、daw_audio が最後のサンプルに丸めている (`take_notes`) | 11 で MIDI から直したノートも同じ道を通す |
| 8 | ループの端では割らないので影響なし。最後の端数だけ短い | 無音の長さはブロックの数でなくフレーム数で数える (今と同じ) |

ほかの項目は、エディタ・走査・保存・ノートの番号の話で、ブロックの長さによらない。束 5 以降は、着手するときに同じ点を見る。
どれもコードを読んだ結論で、動かしてはいない。

## 39: 新しく保存した曲を、古い版でも失わずに開けるか

**できる。** controller の設定を `PluginInstance::state` に混ぜず、別の欄に分けて置く。

表の「直し方」は、`state` の bytes を「印 + component の分 + controller の分」の入れ物に変える案だった。これだと古い版が入れ物を
そのまま `IComponent::setState` に渡し、VST3 の設定を失うおそれがある。この案は採らない。

- `PluginInstance` に `controller_state: Option<Arc<[u8]>>` を足す (`serde(default, skip_serializing_if, with = "base64_opt")`、
  `ara_archive` と同じ作り)。`state` は今までどおり component の bytes だけ。
- `CURRENT_VERSION` は上げない。直す移行が無く、古い版は知らない欄を読み飛ばす (`PluginInstance` と、それを包む `Device::Plugin` に
  `deny_unknown_fields` は無い)。版を上げると、`load_project` がその曲を開くのを断る。

| 開き方 | 結果 |
|---|---|
| 新しい版で保存 → 古い版で開く | 開ける。音の設定は揃う。画面側の設定だけ既定に戻る (今と同じ) |
| それを古い版で保存し直す | 画面側の設定だけが消える。音の設定は残る |
| 古い版で保存 → 新しい版で開く | 今までどおり |

別の変更で `CURRENT_VERSION` が上がっていれば、古い版は「新しい版の daw_01 で保存されています」と出して開かない。その場合も曲は失わない。
この表はコードを読んだ結論で、実際に古い版の exe で開くことは、直すときに確かめる。

触る所:

- 運ぶ道: `SlotState`、読み込みの `initial_state` と並ぶ欄、`PluginInstance` の手書きの bincode (`LoadSong` には載せない。不変条件 2)。
- 書き戻し: `PluginStateWriteBack` (`daw_gui/src/handler/history.rs`)。取得に失敗したら前の値を残す。
- デバイスのコピー: `device_relocate.rs` の大きさの上限の計算と、上限を超えたときに落とす順 (`state` より先に落とす)。
- 復元の順: `component.setState` → `controller.setComponentState` → `controller.setState`。
- component と controller が同じ部品なら何も保存しない。`kNotImplemented` と空も保存しない。
- 未保存の判定 (`PluginStateDigest`) には入れない。開いていたタブなど見方の設定なので、それだけで「保存しますか」を出さない。

## 8: 書き出しの終わりの決め方

今: 曲の終わりから最長 10 秒描き、-60 dB 未満が 0.5 秒続いたら止める (`daw_audio/src/export.rs`)。間の空くディレイは、次の繰り返しが
来る前に止まる。

### ほかの DAW (2026-12-29 に確認)

| DAW | 終わりの決め方 | 出典 |
|---|---|---|
| Logic Pro (Mac) | 「Include Audio Tail」を選ぶと、響きが入るまで必要なだけ延ばす。音を出し続けるプラグインでは長くなりすぎるので選ばないよう注意がある | <https://support.apple.com/guide/logicpro/lgcp785a41c3/mac> |
| Logic Pro の範囲の焼き込み | 「Add Effects Tail to File」で、信号が無くなるまで続ける | <https://support.apple.com/guide/logicpro/lgcp8ae5826e/mac> |
| REAPER | 延ばす長さをミリ秒で指定する (`RENDER_TAILMS`)。7.31 から新しいプロジェクトでは既定で切。7.37 で頭と終わりの無音の切り詰めが付いた | <https://www.reaper.fm/sdk/reascript/reascripthelp.html>、<https://www.reaper.fm/whatsnew.txt> |
| Ableton Live | 普通の書き出しでは、最後のクリップより後ろの響きは入らない。「Render as Loop」なら頭に重ねる | <https://www.ableton.com/en/manual/managing-files-and-sets/> |
| Bitwig | 書き出す範囲を自分で決める。このページに響きの扱いの記述は無い | <https://www.bitwig.com/userguide/latest/exporting_audio/> |
| Ardour | 既定は曲の始まりの印から終わりの印まで。プラグインが答える響きの長さは、見つけた範囲ではリージョンのエフェクトだけが使う | <https://manual.ardour.org/exporting/export-dialog/>、[audioregion.cc](https://github.com/Ardour/ardour/blob/9aee1938315bc6c327a846d9d1268e89ff49e190/libs/ardour/audioregion.cc) |
| Tracktion Engine | 範囲を指定した書き出しは最長 10 秒延ばし、-70 dB 以下のブロックが 1 つ来たら止める。間の空くディレイでは今の daw_01 と同じく切れる作り | [tracktion_NodeRenderContext.cpp](https://github.com/Tracktion/tracktion_engine/blob/f222a3b23ccf4d3ffd4abe1c5eea9ae5e75b76d2/modules/tracktion_engine/playback/graph/tracktion_NodeRenderContext.cpp) |
| LMMS | 曲の長さに 1 小節足す (ループ用の書き出しでは足さない) | [Song.cpp](https://github.com/LMMS/lmms/blob/1fe6e87832bfc8fd207c6442345515dd048bb7ca/src/core/Song.cpp) |

Cubase と Studio One は、公式の文書で確かめられなかった。

「範囲どおりに切る」「決めた長さを足す」「音が消えるまで描く」の 3 通りがある。daw_01 は今も 3 つ目なので、形は変えず、止める条件を直す。

### 直した後の形 (案)

- 最後に音が出てから、つながりに沿って足した響きの長さが過ぎるまでは止めない。長さを答えないもの (LV2 など) があれば 5 秒待つ。
- 待った分の無音は、最後に音のあった所 + 0.5 秒で切り詰める。響きの無い曲の長さは今とほぼ同じになる。
- 上限で切れるときは、短くフェードアウトする。

**未決: 響きを待つ上限。**

1. 30 秒に延ばす (推奨)。10 秒を超えるリバーブも入る。音を出し続けるプラグインがある曲は、WAV が今より 20 秒長くなる。
2. 10 秒のまま。
3. 書き出しの画面で選べるようにする。
