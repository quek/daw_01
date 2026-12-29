# r.md #156 — オーディオ入出力 (デバイスの選択 + オーディオ入力の録音)

この文書はデバイス層の正本。設定画面は `daw_gui/src/view/settings*`、録音は録音側の module doc が持つ。

## 0. 決定事項 (2026-11-21 にユーザーが確定)

| # | 決定 |
|---|---|
| 1 | 範囲は出力 + オーディオ入力の録音。オーディオ設定画面も作る |
| 2 | デバイスは cpal で開く (PipeWire か ALSA。どちらを使うかは [linux.md](linux.md)「音」) |
| 3 | 設定 window は「左にカテゴリ (オーディオ / VOICEVOX / テーマ)、右にページ」。移動・リサイズ可、外クリックで閉じない、背後を操作できる、位置と開閉を app_config に永続 |
| 4 | オーディオのページ: デバイス (入力と出力を別々に)、使う入力 ch・出力 ch、サンプルレート、バッファサイズ、レイテンシ表示、先読み |
| 5 | 設定は選んだ瞬間に切り替える (「適用」ボタン無し。再生中なら止まる) |
| 6 | トラックごとに「入力」を 1 つ: MIDI (既定) / オーディオ入力 (モノ / ステレオ)。R を点けて録音するとその区間にクリップができ、WAV は `samples/` に入る |
| 7 | 「入力」はトラックインスペクタ上部のドロップダウン (編集面は 1 か所) |
| 8 | モニターは オフ / 自動 / オン の 3 択。自動 (既定) = R が点いている間だけ聞こえる |

## 1. 全体の形

```
daw_gui  ── AudioDeviceConfig ─▶ daw_audio (handshake: Hello → Ack → OpenDevice → DeviceInfo → Session)
                                   └ device::control (制御スレッド。デバイスに触るのはここだけ)
                                       └ Backend: system (cpal) / synthetic
                                           └ コールバック ─▶ device::callback::run ─▶ EngineCallback
                                                              (OutputStage・InputTap・時計)
```

- 型は `common/src/audio_device.rs` (望み = `AudioDeviceConfig`、実際 = `AudioDeviceInfo`、一覧 = `AudioDeviceList`)。
  GUI の state は `AppData::audio_device`、操作は `AppEvent::AudioDevice`。
- **engine のレートと入力 ch の範囲は、daw_audio のプロセスの間は変えない。** だから切り替えは 1 本:
  設定を保存して **daw_audio を起こし直す** (`AppData::reopen_audio_device` → `restart_audio_child`)。古い方が
  デバイスを手放して終わるのを有界に待ってから次を起こす (同じデバイスを二重に開かない)。
  その間 GUI は止まる。
- レートが変わったら、plugin host に `PluginCommand::SetSessionSampleRate` を送り、全 plugin を新しいレートで
  activate し直す (plugin host は起こし直さない = plugin の状態は残る)。

## 2. 描画の入口は 1 つ (`device::callback`)

どの backend も、自分の形式の buffer を「入力 = planar f32」「出力 = stereo interleave f32」に直して
`callback::run` を呼ぶだけ。描画 (先読みを含む)・録音の取り出し・`mute_output`・RT スケジューリングの確認・`MAX_FRAMES` を超える
コールバックの分割は `EngineCallback` に 1 回だけ書いてある。

- `EngineCallback` は stream の外 (`CallbackSlot`) に置く。stream を組み直しても、描き手・描き溜め・録音の
  取り出し口・時計がそのまま続く。backend は `try_lock` で借り、置かれていない間は無音を出す。
- 出力は常に stereo。デバイスのどの組へ置くか (`output_first_channel`) は backend の仕事で、他の ch は無音。
- 録音の取り出し (`InputTap::capture`) は描画の後に呼ぶ。入力の無いデバイスでも毎回呼ぶ (時刻だけ進む)。

## 3. 時計と入力の渡し方 (`device::input` / `device::monitor`)

- 時計は 1 つ: **コールバックに届いたフレームの通し番号** (`device_frame`)。stream が止まっている間は進まない。
- 描画には「このブロックの先頭がデバイスへ渡る時点の通し番号」(`DeviceIo::out_frame`) を渡す。入力とモニターは
  ブロックを出す回に扱うので、先読みしていても同じ物差しになる。
- 描画はコールバックの中で走るので、入力はその回に取り出した物をそのまま渡す。モニターするトラックだけ、ブロックを出す回まで
  手を留めておく ([plan_anticipative_render.md](plan_anticipative_render.md) §3)。
- 入力と出力は別の stream なので、入力のコールバックから ring で渡す。時計が別なので溜まり具合で合わせる
  (`MonitorInput::take_unsynced`: 足りなければ無音、溜まり過ぎたら古い方を捨て、metrics の `input_filled_frames` /
  `input_dropped_frames` に数える)。
- 入力のフレーム D は、出力のフレーム `D − 入力レイテンシ − 出力レイテンシ` と同時に鳴っていた音。
  レイテンシは `AudioDeviceInfo` と同じ値を `DeviceIo` で RT にも渡す。

## 4. 制御スレッド (`device::control`)

**開く・止める・起こす・開き直す・閉じる** は全部この 1 本で行い、他のスレッドからは channel で頼む (待ちは有界)。
誰が stream に触るかが 1 か所に決まるので、止める側と起こす側が入れ違わない。

- 100 ms ごとに、アイドル park の要求 (`SharedState::park_requested`) への追従と、デバイス側の変化の確認
  (`Backend::poll`) をする。OS 標準の park は stream を止めず、コールバックの門を閉じて無音を書く
  ([linux.md](linux.md)「音」)。
- **デバイス起点の変更** (合成デバイスの `reopen` が通す): 制御スレッドが 300 ms 落ち着くのを待って、同じ設定で開き直す。
  開いたものが今の session (種類・レート・入力 ch) と合えばそのまま続け、`DeviceInfo` を送る。合わなければ閉じて
  `DeviceRestartRequired` を送り、daw_gui が起こし直す。10 秒に 3 回を超える要求は無視する。
- OS 標準はデバイスが抜かれる / 形式が変わると stream が止まるので、`DeviceRestartRequired` を送る。

## 5. 開けないとき

`device::open` は必ず何かを返す: 設定どおり → OS 標準の既定の出力 (入力なし) → 音の出ない合成デバイス。
戻した理由は `AudioDeviceInfo::fallback_reason` に入れ、保存された設定は変えない (機材をつなぎ直せば元に戻る)。
OS 標準で入力だけ開けないとき (入力デバイスが無い / 入力と出力のレートが違う) は、出力は設定どおりに開き、
理由だけ入れる。

## 6. backend ごとの事実

| | OS 標準 (cpal。PipeWire / ALSA) | 合成 |
|---|---|---|
| レート・バッファ | レートは OS の設定に従う (候補は空)。バッファは 2 の冪のうちデバイスの範囲と `MAX_FRAMES` に入るもの (`system.rs` の `buffer_choices`) | 44.1 / 48 / 96 kHz、64〜2048 |
| sample 形式 | cpal の整数・浮動小数。扱えない形式は開くときに断る | f32 |
| 入力 | 別デバイス・別 stream。**出力とレートが違えば開かない** (レート変換はしない) | `ramp` (ch と通し番号で決まる波形) / `loopback` (出力を申告どおり遅らせて返す) |
| レイテンシ | 観測値からの推定 (動き出してから `DeviceInfo` で更新) | `ramp` は 0、`loopback` は 入力 64 + 出力 128 + バッファ |
| 対象 | — | 検査用 (設定画面に出さない) |

- 1 回のコールバックが `MAX_FRAMES` (1024) を超えるデバイスは、割って描く。先読みは 2×`MAX_FRAMES` までの周期なら
  飢えない。それより長い周期では先読みの描き溜めが 1 回ぶんに足りず、飢えやすい (先読みを切る)。
- 合成の `reopen` はデバイス起点の開き直しを通す検査用 (動き出して 1 秒後に 1 回求める)。

## 7. 確かめ方

- `daw_gui/tests/scripts/audio_device_switch.js` (`cargo test -p daw_gui --features script --test launch audio_device_smoke::`):
  OS 標準 → 合成 → 開き直し → 存在しないデバイス → 既定。
- script の口: `daw.setAudioDevice` / `audioDevices` / `audioDeviceInfo` / `audioInputStats` /
  `setRespawnCrashedChildren` (`daw_gui/src/script/audio_device.rs`)。窓なしの script は隔離した設定で動き、
  保存された実機は開かない。
