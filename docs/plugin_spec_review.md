# プラグインホストを規格と突き合わせた結果

daw_plugin_host (VST3 / CLAP / LV2 を読み込んで動かす部分) を、規格の側から 1 項目ずつ見直した記録 (2026-12-29)。
**高・中は、作らないと決めた 28・31 と ARA の 40 を除いて直した (2026-12-30、43 は 2027-01-02)。** 下の「こちらの実装」と「合っているか」は、直す前の
記録。低は、111 (`97337b35`) と、130 の一覧・適用 (43 と一緒) と、直した所で一緒に片付いた物だけ。決めたことと、残っている限界は [plan_plugin_spec_fixes.md](plan_plugin_spec_fixes.md)。

- 見た要求は 464 項目に、反証の途中で見つけた 4 項目を足したもの。同じ原因の項目をまとめた結果、食い違いは 160 件 (高 16・中 32・低 112)。
- 合っていた項目と当てはまらない項目 (224 項目) は [plugin_spec_review_ok.md](plugin_spec_review_ok.md)。
- 出典は規格の公式の文書とヘッダー、参照実装のソース。パスは clone 名から始まる: clap 1.2.11、vst3_pluginterfaces 3.8.1、VST3 Developer Portal (2026-12-17 の版)、lv2、JUCE、lilv など。
- 「こちらの実装」の行番号は f6599908 の時点。

## 確かめ方と、その限り

1. 9 つの担当に分けて、規格の要求を 1 つずつ実装と比べた。
2. 食い違いは全部、別の担当が崩すつもりで確かめ直した (誤りだった指摘は取り下げた)。
3. 「合っている」とした 201 項目は、別の担当がそのうち 193 項目の実装を読み直した (7 項目は一部だけ)。判定を変えるものは無かった。残りの 8 項目は読み直していない。

「動かした」とあるのは、ほとんどが **自作の小さなプラグイン** を本物の daw_01 に読ませた結果。実物の製品で起きるという判断は、公開のソースや付属の説明ファイルを読んだもの。高のうち、実物を動かした測定があるのは次の 5 件で、どれも食い違いの一部だけを見ている。

- 10: LSP の CLAP のサンプラーが、今の送り方のノートに反応しない (自作の小さなホスト)。
- 11: LSP の trigger_midi_stereo が、ノートを MIDI の形だけで出す (自作の小さなホスト)。
- 12: Surge XT の VST3 が「エディタ無し」と判定される (daw_plugin_host の `--probe-vst3`)。
- 13: Surge XT 1.4.0 の VST3 のエディタを開閉したときの、thread と登録の数 (自作の小さなホスト)。
- 14: Surge XT 1.3.4 の VST3 では残りの画面が固まり、1.4.0 では固まらない (自作の小さなホスト)。

優先度の物差し:

- 高: いま入っているプラグインか、普及した作り方のプラグインで、ふつうの操作をしたときに、落ちる・固まる・音がおかしい・設定が失われる・エディタが開けない。
- 中: 機能が欠ける、または限られたプラグインや操作で誤動作する。
- 低: 規格とは違うが、実害が見当たらない・ごく稀・任意の機能。

## 普段の作業で何が起きるか

番号は下の一覧の番号。

| 束 | 何が起きるか | 番号 | 直す範囲 |
|---|---|---|---|
| 1 | VST3 版の Surge XT などのエディタを開けない。開けるようにすると、隠れていた「閉じると裏の仕事が止まる」「2 枚の片方を閉じると残りが固まる」「新しい部品で作られたものは開くと落ちる」が表に出るので、まとめて直す | 12, 13, 14, 32, 36, 37 | 中 |
| 2 | 作った音が消える・戻る。バイパスしたまま変えた設定が保存に入らない、解くと途中の値へ戻る、LV2 の窓での変更が確認なしに消える | 3, 4, 5, 16, 18, 38, 39 | 中 |
| 3 | ノートを打っても鳴らない。LSP の CLAP のサンプラー、MIDI エフェクトの後ろの音源、LV2 版 Surge XT の焼き込み | 10, 11, 15, 26, 47 | 小 |
| 4 | 曲の最後のディレイの繰り返しが、書き出した WAV から消える。内蔵の Delay でも起きる | 8, 25 | 中 |
| 5 | 余計な音が鳴る。バイパスを戻すと前の響きが鳴る、作り直しの間だけ直前の音が繰り返す | 1, 9 | 中 |
| 6 | 先読みのつまみを続けて動かすと、そのトラックだけ時間がずれたままになる | 2, 17 | 中 |
| 7 | オートメーションと変調が狂う。両方掛けると変調が消える、`A` で値 0 のレーンができる、6/8 で小節の頭がずれる | 6, 7, 19, 22, 23, 24, 46, 48 | 中 |
| 8 | 音が片側だけになる・サイドチェインが使えない | 27, 28, 29, 44 | 中 |
| 9 | 1 つのプラグインの不調が全体を止める。落ちるものが 1 つあると一覧が空になる、固まると保存も再生もできない | 33, 34, 35, 41, 42, 45 | 中 |
| 10 | まだ無い機能。ピッチベンド・ペダル、つまみの値の「2.3 kHz」表示、LV2 版 Surge XT のオートメーションなど | 20, 21, 30, 31, 43 | 大 |
| ARA | 音声ファイルが欠けた曲を保存すると Melodyne の編集が消える、など。Linux で動く ARA のプラグインが手元に無く、いま使う人がいない | 40 と、低の H1-02, H1-03, H1-06 | 中 |

## 食い違いの一覧 (高・中)

| # | 優先度 | 何が起きるか | 形式 | 手間 |
|---|---|---|---|---|
| [1](#item-1) | 高 | 外れた・失敗したプラグインの最後の 1 ブロックが鳴り続ける | CLAP / VST3 / LV2 | 小 |
| [2](#item-2) | 高 | 遅れの変わる設定を続けて変えると、最後の変更が捨てられ補正がずれたまま残る | CLAP / VST3 | 小 |
| [3](#item-3) | 高 | バイパス中に窓で変えたつまみが、保存に入らない | VST3 / CLAP | 中 |
| [4](#item-4) | 高 | LV2 の窓のつまみが元の値へ跳ね返り、保存にも残らない | LV2 | 小 |
| [5](#item-5) | 高 | バイパスを解くと VST3 のつまみが途中の古い値へ戻る | VST3 / LV2 | 小 |
| [6](#item-6) | 高 | 動くレーンに変調を重ねると、変調が消える・波打つ | VST3 / CLAP / LV2 | 小 |
| [7](#item-7) | 高 | つまみの今の値を聞き直さず、古い値や 0 で上書きする | CLAP / VST3 / LV2 | 中 |
| [8](#item-8) | 高 | 曲の最後のディレイの繰り返しが、書き出した WAV から消える | CLAP / VST3 / LV2 | 中 |
| [9](#item-9) | 高 | ディレイやリバーブの bypass を戻すと、止めた時の古い響きが鳴る | CLAP / VST3 / LV2 | 中 |
| [10](#item-10) | 高 | MIDI の書き方しか受けない CLAP 音源がノートで鳴らない | CLAP | 小 |
| [11](#item-11) | 高 | CLAP の MIDI エフェクトが MIDI で出したノートが消える | CLAP | 小 |
| [12](#item-12) | 高 | 普通の形の VST3 が「エディタ無し」と判定され、エディタを開けない | VST3 | 小 |
| [13](#item-13) | 高 | setHostContext を渡さず、開くと落ち、閉じると裏の仕事が止まる | VST3 | 中 |
| [14](#item-14) | 高 | 同じ VST3 のエディタ 2 枚の片方を閉じると、残りが固まる | VST3 | 小 |
| [15](#item-15) | 高 | LV2 版 Surge XT が楽器と判定されず、焼き込みが無音になる | LV2 | 小 |
| [16](#item-16) | 高 | LV2 の窓だけで変えた音色が、確認なしに閉じて消える | LV2 | 小 |
| [17](#item-17) | 中 | VST3 の遅れが変わっても動かし直さず、古い遅れのまま補正する | VST3 | 中 |
| [18](#item-18) | 中 | LSP の LV2 の窓で、バイパスのボタンが効かない | LV2 | 小 |
| [19](#item-19) | 中 | VST3 のつまみの名前や範囲が変わっても一覧が古いまま | VST3 | 小 |
| [20](#item-20) | 中 | つまみの値が「2.3 kHz」「Saw」でなく生の数字で出る | VST3 / CLAP / LV2 | 大 |
| [21](#item-21) | 中 | Surge XT の LV2 でオートメーションも変調も使えない | LV2 | 大 |
| [22](#item-22) | 中 | LV2 の更新でポートの順が変わると別のつまみが動く | LV2 | 中 |
| [23](#item-23) | 中 | 6/8 など分母が 4 でない拍子で、プラグインに伝える小節の頭がずれる | VST3 / CLAP / LV2 | 小 |
| [24](#item-24) | 中 | テンポが変わる曲で、プラグインに渡す時刻が前後に跳ぶ | VST3 / CLAP / LV2 | 中 |
| [25](#item-25) | 中 | 書き出し中であることが、VST3 の準備の段階では伝わらない | VST3 | 小 |
| [26](#item-26) | 中 | VST3 の MIDI エフェクトが出した和音が、後ろの音源で 1 音につぶれる | VST3 / CLAP | 小 |
| [27](#item-27) | 中 | 途中で出力やバスの数が変わっても古い数のまま渡す | VST3 / CLAP | 中 |
| [28](#item-28) | 中 | **作らない (2026-12-29 にユーザーが決定。モノラルのトラックが無いため)**: モノラルのエフェクトをステレオの音に挿すと右の音が消える | CLAP / LV2 / VST3 | 小 |
| [29](#item-29) | 中 | JUCE 製 LV2 のサイドチェイン入力がつなげず無音になる | LV2 | 小 |
| [30](#item-30) | 中 | LV2 では 3 本目以降の出力を別のトラックへ出せない | LV2 | 中 |
| [31](#item-31) | 中 | ピッチベンド・モジュレーション・ペダルが音源に届かない | VST3 / CLAP / LV2 | 大 |
| [32](#item-32) | 中 | JUCE の VST3 で大きさを続けて変えると中身が置いていかれる | VST3 | 小 |
| [33](#item-33) | 中 | 固まったプラグインにもタイマーを配り、全体が巻き添えで止まる | CLAP / VST3 | 中 |
| [34](#item-34) | 中 | on_main_thread 内の再要求で plugin host 全体が止まる | CLAP | 小 |
| [35](#item-35) | 中 | is_main_thread が裏のスレッドにも「main」と答える | CLAP | 小 |
| [36](#item-36) | 中 | ほかの窓から戻るとエディタの文字欄に打てなくなる | CLAP / VST3 / LV2 | 中 |
| [37](#item-37) | 中 | LV2 の UI の必須機能と「大きさ固定」を読み落とす | LV2 | 小 |
| [38](#item-38) | 中 | LV2 が設定の保存に失敗すると、曲の中の設定が空で上書きされる | LV2 | 中 |
| [39](#item-39) | 中 | VST3 の画面側の設定を保存せず、開き直すと既定に戻る | VST3 | 中 |
| [40](#item-40) | 中 | 音声ファイルが欠けた曲を保存すると、Melodyne の編集が消える | VST3 / CLAP | 中 |
| [41](#item-41) | 中 | 走査で落ちるプラグインが 1 つあると、外部プラグインが全部消える | CLAP / VST3 | 中 |
| [42](#item-42) | 中 | 読み込みで固まるプラグインがあると、保存も再生もできない | CLAP / VST3 / LV2 | 中 |
| [43](#item-43) | 中 | プリセットを DAW から選べず、ファイルの読み書きもできない | VST3 / CLAP | 大 |
| [44](#item-44) | 中 | つないでいないサイドチェインも動かすため、音が出なくなる物がある | VST3 | 中 |
| [45](#item-45) | 中 | 同じ VST3 が 2 か所にあると、優先すべき方が使われない | VST3 | 小 |
| [46](#item-46) | 中 | 段になるオートメーションが、段の手前からなだらかに動き出す | VST3 | 中 |
| [47](#item-47) | 中 | 「どの鍵でも」の note-off が鍵 0 に化け、音が鳴りっぱなしになる | CLAP | 中 |
| [48](#item-48) | 中 | プラグインの出力が多い回に、捨てたのに受け取ったと答える | CLAP | 中 |

## 高・中の中身

<a id="item-1"></a>

### 1. 外れた・失敗したプラグインの最後の 1 ブロックが鳴り続ける

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP / VST3 / LV2 ・ 直す手間 小 |
| 規格の要求 (推奨) | CLAP は、処理に失敗した回の出力を捨てるよう求める。activate / deactivate の間は process を呼べない。呼べなかった回に何を流すかは規格に無いが、前の回の音を流してよい理由は無い (この項目の大半は規格違反というより実装の不具合)。<br>`clap/include/clap/process.h:11` 「Processing failed. The output buffer must be discarded.」<br>`clap/include/clap/plugin.h:70` 「Activation and deactivation **MUST NEVER** race or overlap with "audio-thread" functions.」 |
| こちらの実装 | `daw_plugin_host/src/process_server.rs:924` 登録の無い token への依頼は、数えるだけで「完了」を返す。buffer_out に触らない<br>`daw_plugin_host/src/process_server.rs:1042-1068` process が Err / panic のときは buffer_out を書かずに「完了」を返す<br>`common/src/process_data.rs:350` prepare() は event の数を戻すだけで、buffer_out も aux_out_active も消さない<br>`daw_audio/src/graph/program.rs:1180-1210` 完了なら buffer_out をバスへ流す<br>`daw_audio/src/graph/step.rs:647` パラアウトは aux_out_active が立っていれば読む。登録の無い回はこの印も前のまま残る<br>`daw_plugin_host/src/main.rs:1077` 外れたままのプラグインは全体の再初期化 (パニック) でも飛ばす |
| 合っているか | 合っていない。プラグインを一時的に外している間 (request_restart、VST3 の kIoChanged / kReloadComponent、ARA の組み直し) と、作り直しに失敗して外れたままの間、process が Err を返す間は、最後に成功した 1 ブロックが毎回そのままトラックへ流れる。コードの注釈は「worker は無音バイパス」だが無音になっていない。パニック・書き出し・焼き込みの前の初期化は、出力を絞るか再生を止めてから行うので当たらない。応答が無くて隔離された場合も当たらない (false が返り素通しになる)。 |
| どう確かめたか | 動かした。0.5 を出し続ける自作の CLAP を daw_gui --script で再生。(1) 再生中に request_restart し、2 回目の activate を 3 秒かける: その 3 秒間トラックのピークは 0.5 のまま、activate の後 (プラグインは 0 を出す) に初めて 0 になった。(2) 2 回目の activate が false: 「plugin silenced」のログが出た後も 0.5 が続き、停止しても 0.5、全プラグインの再初期化 (パニックと同じ命令) の後も 0.5。同じプラグインを読み込み直すと 0 になった。(3) process が Err を返す場合は、H1-02 の ARA の試験で 0.7 が残るのを確かめた。VST3 / LV2 とパラアウトは同じ道を通ることを読んだだけ。 |
| 直さないと | 再生中に作り直しが起きると、作り直しの間だけ直前の約 10 ms が繰り返して「ブッ」「ブー」と鳴る (短い作り直しならごく短い)。作り直しに失敗すると、画面は「この音は出ません」なのに、停止してもパニックを押しても鳴り続け、止めるには再読込か取り外しが要る。 |
| 起きるプラグイン | 作り直しの間の繰り返し: LSP の CLAP (先読みのつまみを動かすと request_restart する。公開のソースで確認、実物は動かしていない)、遅れを変える JUCE 製の CLAP。鳴り続ける方は activate の失敗が要るので、入っているもので起きる例は見つかっていない。 |
| 直し方 | worker の「登録が無い」「Err / panic」を「処理していない」と分かる完了にし、daw_audio は隔離のときと同じ道 (出力を使わない) へ流す。パラアウトも、その回に書かれていなければ読まない。依頼の前に buffer_out と aux_out_active を消すだけでも止まる。 |
| 直した後の確かめ方 | 一定の値を出し、4 秒後に request_restart して 2 回目の activate で false を返す小さな CLAP を daw_gui --script で再生し、trackPeak が 0 になるかを見る (activate に時間をかける版も)。process_server の単体テストでも、token を外して依頼し、出力が使われないことを見られる。 |
| 決めること | 外れている間、エフェクトの手前の音を素通しにするか無音にするか (応答しなくなって隔離されたときは、今は素通し)。 |
| 元の id | H1-01, C2-04 |

<a id="item-2"></a>

### 2. 遅れの変わる設定を続けて変えると、最後の変更が捨てられ補正がずれたまま残る

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP / VST3 ・ 直す手間 小 |
| 規格の要求 (必須) | CLAP の request_restart は deactivate → activate し直す頼み。ホストは遅らせてよいが、捨ててよいとは書かれていない。遅れは activate の中でしか変えられず、変えたいプラグインはこれを呼ぶ。<br>`clap/include/clap/host.h:27-30` 「Request the host to deactivate and then reactivate the plugin. The operation may be delayed by the host.」<br>`clap/include/clap/ext/latency.h:18-20` 「The latency is only allowed to change during plugin->activate. If the plugin is activated, call host->request_restart()」<br>`clap/include/clap/ext/params.h:327-329` 「delay any change until the host calls clap_plugin->deactivate().」 |
| こちらの実装 | `daw_plugin_host/src/main.rs:111-139` 10 秒に 3 回まで<br>`daw_plugin_host/src/main.rs:1144-1153` 超えた要求は warn を出して捨て、後でやり直さない。VST3 の kIoChanged / kReloadComponent も同じ |
| 合っているか | 合っていない。作り直しのたびに要求を出し続けるプラグインへの守りとして上限は要る。しかし超えた分を捨てるので、最後の要求が実行されない。LSP の CLAP は、頼んだ印を activate か latency の問い合わせまで下ろさないので、一度捨てられると 10 秒たっても、その後に遅れがまた変わっても、自分からは頼み直さない。先読みのつまみはドラッグの途中の値ごとに遅れが変わるので、1 回のドラッグで上限を超えうる。 |
| どう確かめたか | 動かした。1 秒ごとに 5 回 request_restart する自作の CLAP では 3 回だけ作り直され、4・5 回目は「ignored: exceeded 3 restarts in 10s」。最後の要求から 16 秒待っても activate は来なかった。LSP の CLAP の頼み方 (公開の lsp-plugin-fw の wrapper.h) を写した版では、遅れを 100〜500 に変えたところ DAW が知ったのは 300 まで。500 にした時は頼みも来ず、16 秒後も 300 のまま。LSP の compressor が先読みの値から遅れを決めて知らせることは公開のソースで、つまみがあることは入っている TTL で確かめた。LSP の実物は動かしていない。 |
| 直さないと | コンプレッサーなどの先読みのつまみをドラッグすると、遅れの補正が途中の値で止まり、そのトラックだけほかとずれて鳴る (LSP の compressor の先読みなら最大 20 ms 程度)。画面には何も出ない。ほかの理由で作り直される (書き出しの前の初期化・パニック・開き直し) まで直らない。 |
| 起きるプラグイン | LSP の CLAP のうち先読みなどで遅れの変わる物 (compressor、limiter など。LV2 版は別の道なので起きない)。JUCE 製の CLAP で遅れの変わる物。Surge XT Effects は遅れがほぼ一度しか変わらないので当たりにくい。 |
| 直し方 | 上限を超えたら要求を捨てずに「待ち」の印を 1 つ立て、10 秒の窓が空いたときに 1 回だけ作り直して遅れを聞き直す。最後の要求から少し待ってまとめる形にすれば、ドラッグ中の作り直しも減る。 |
| 直した後の確かめ方 | 1 秒ごとに遅れを変えて request_restart する小さな CLAP を 5 回動かし、最後の要求の後 11 秒以内に activate が 1 回来て、最後の遅れが届くことを見る。activate のたびに要求し続ける版で、10 秒に 3 回を超えないことも見る。 |
| 元の id | C1-05, C2-07 |

<a id="item-3"></a>

### 3. バイパス中に窓で変えたつまみが、保存に入らない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ VST3 / CLAP ・ 直す手間 中 |
| 規格の要求 (必須) | VST3: 音の処理を回していない間も、active なプラグインには音の buffer 無しの process で値を流し続ける。CLAP: request_flush を受けたら process() か params.flush() のどちらかを予約して呼ぶ。<br>`vst3_dev_portal_pages/pages/FAQ/Communication.html:212` 「the host must flush parameter changes periodically by sending them to the processor via the process call (with audio buffer set to nullptr)」<br>`vst3_dev_portal_pages/pages/FAQ/Processing.html:188` 「During bypass the process is still called, but if not, for some reason, the host may call a flush」<br>`clap/include/clap/ext/params.h:371-375` 「The host will then schedule a call to either: - clap_plugin.process() - clap_plugin_params.flush()」<br>`clap/include/clap/ext/params.h:196-201` 「requires to be done via process() if the plugin is active. (CLAP_PARAM_REQUIRES_PROCESS)」 |
| こちらの実装 | `daw_audio/src/graph/program_build.rs:102` バイパス中の device (バイパスした Parallel の中も) は処理の並びに入らず、process() が呼ばれない。プラグインは active のまま、窓も開ける<br>`daw_plugin_host/src/clap_host.rs:273,351` request_process / request_flush はログだけ。params.flush を呼ぶ所は無い<br>`daw_plugin_host/src/gui_param_edits.rs:74` VST3 の performEdit は列に溜め、process() でだけ取り出す<br>`daw_plugin_host/src/main.rs:1186` 保存 (collect_all_states) は、溜まった編集を流さずに state_save を呼ぶ<br>`daw_plugin_host/src/vst3_plugin.rs:141 / clap_plugin.rs:136` 鳴らす区間の無い ARA のプラグインも process() を呼ばない |
| 合っているか | 合っていない。「pool が開いている間は毎 buffer process() を回すので flush は要らない」という実装の前提が、バイパス中は成り立たない。停止中 (再生していないだけ) は process() が回り続けるので問題ない。画面の値と処理側の値を分けて持ち、process() の中で移すプラグインでは、バイパス中の編集が処理側に入らず、保存されるのは編集前の値になる。 |
| どう確かめたか | 自作の CLAP と VST3 を daw_gui --script で動かした。(1) CLAP: バイパス中に画面の値を 0.9 にして request_flush と request_process を呼ぶと、バイパスを解くまで process も flush も来ず、その間の保存は 0.5。(2) 画面側と処理側が別の VST3: バイパス中に 0.9 まで回して保存すると 0.5。バイパスを解くとどちらも 0.9 が届いた。LSP の CLAP は動かしていないが、入っている版 (lsp-plugins 1.2.38 が使う lsp-plugin-fw 1.0.42) の公開ソースを読むと (1) と同じ作り: 窓の値は pending に置いて request_process を呼び (clap/ui_ports.h・clap/impl/ui_wrapper.h)、process() の中の sync() でだけ本体へ移し、保存は本体の値を書く (clap/ports.h)。ARA と「無音で音の出力を止めている間」は読んだだけ。 |
| 直さないと | バイパスしたプラグインの窓でつまみを変え、バイパスを解かずに曲を保存して閉じると、変えた設定が消える。あわせて、バイパス中は CLAP のつまみの操作が DAW に伝わらず、未保存の印や `A` キーの対象が動かない。 |
| 起きるプラグイン | LSP の CLAP 版ほぼ全部 (設定が消える。ソースを読んでの判断)。画面と処理が分かれた VST3 も同じ。Surge XT は値を共有する作りなので設定は消えず、DAW への通知が遅れるだけ。 |
| 直し方 | process の並びに居ない active なプラグインは、窓の編集・request_flush・request_process の後と state_save の前に、plugin-main が worker から外した状態で 1 回処理させる。VST3 は numSamples=0・numInputs/numOutputs=0 の process。CLAP は params.flush だけでは足りない: LSP の param は CLAP_PARAM_REQUIRES_PROCESS 付きで、LSP の flush は窓の値を本体へ移さない。無音を入れて process() を回し、出力の音は捨て、event は普段と同じ道に流す。 |
| 直した後の確かめ方 | 上の自作 CLAP / VST3 と同じ試験用プラグインで、バイパス → 窓の編集 → 保存した state が編集後の値になることを見る。 |
| 元の id | V1-03, V2-08, C1-01, C2-06, H1-23 |

<a id="item-4"></a>

### 4. LV2 の窓のつまみが元の値へ跳ね返り、保存にも残らない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ LV2 ・ 直す手間 小 |
| 規格の要求 (推奨) | 窓が書いた値はできるだけ早くポートの値にする。port_event は、ポートの値が変わったときに新しい値で呼ぶ。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:450-452` 「The host SHOULD set the port to the received value as soon as possible」<br>`lv2/include/lv2/ui/ui.h:186-189` 「this function should be called when the port value changes」<br>`jalv/src/jalv.c:348-350` 「Cut feedback when updating or bail early on error」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ui.rs:209-218` write_control は last_sent と列にだけ新しい値を入れ、保存と通知の元になる写し (ControlShared) は書かない<br>`daw_plugin_host/src/lv2/ui.rs:532-541` notify_controls は写しと last_sent を比べ、違えば写しの (古い) 値を窓へ送る<br>`daw_plugin_host/src/lv2/audio.rs:365-390` 写しに新しい値が入るのは次の process<br>`daw_plugin_host/src/lv2/plugin.rs:396-409` 保存する値も写しから読む |
| 合っているか | 合っていない。窓が値を書いてから次の process までの間に窓の周期処理 (16ms ごと) が来ると、古い値が窓へ送り返される。バイパス中は process が来ないので必ず起き、保存も古い値になる。バイパスしていなくても、buffer が 16ms より長いと時々起きる。 |
| どう確かめたか | 自作の LV2 (LSP の窓と同じく、自分の表示値を port_event で上書きする X11 の窓付き) を、切り離した環境の私設の画面で daw_gui --script --gui --mute で動かした。バイパス中に「今の表示 + 0.04」を 8 回書くと、毎回 16ms 後に port_event 0.6 が来て表示が 0.6 に戻り、保存した .daw の gain も 0.6 (バイパスを解くと最後に書いた 0.64 が入った)。バイパスなし・1024 frame / 48kHz では、200 回の書き込みに対して古い値へ戻された tick が 51 回。LSP は動かしていないが、入っている版のソース (lv2/ui_ports.h の UIControlPort) は notify で表示値を上書きする。 |
| 直さないと | バイパスしたまま LSP の LV2 の窓でつまみを回すと、手を止めるたびに表示が元の値へ戻り、ホイールで少しずつ動かすこともできない。その状態で保存すると変更が消える。バイパスしていなくても、buffer が 1024 だとつまみの表示がちらつき、ホイールの操作が時々取りこぼされる (LSP での見え方はソースからの推測)。 |
| 起きるプラグイン | LSP の LV2 版。Surge XT の LV2 は param を制御ポートに出していないので当たらない。 |
| 直し方 | write_control で写し (ControlShared) にも値を書き、保存と窓への通知の元を 1 つにする。列は処理側へ届ける役だけにし、溢れたら写しから全部取り込み直す (dirty を立てる)。 |
| 直した後の確かめ方 | ui_writes_float → process を挟まずに control_value と state_save を見て、新しい値になっていること。notify_controls を呼んでも port_event が古い値で来ないこと。 |
| 元の id | L2-02 |

<a id="item-5"></a>

### 5. バイパスを解くと VST3 のつまみが途中の古い値へ戻る

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ VST3 / LV2 ・ 直す手間 小 |
| 規格の要求 (必須) | performEdit で来た値は、すべて処理側へ渡す。<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html:218` 「Yes, the host must transfer the parameter change from the controller to the processor.」<br>`vst3_pluginterfaces/vst/ivstparameterchanges.h:115-118` 「containing only queues for parameters that actually did change.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Parameters+Automation/Index.html:356` 「If only some values have changed (less than 10), the plug-in should use the ... performEdit interface」<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html` 「Yes, the host must transfer the parameter change from the controller to the processor.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Parameters+Automation/Index.html` 「If only some values have changed (less than 10), the plug-in should use the Vst:: IComponentHandler::performEdit interface」 |
| こちらの実装 | `daw_plugin_host/src/gui_param_edits.rs:74-83` 列は 511 件で一杯。一杯になると、古い方ではなく新しい値を捨てる<br>`daw_plugin_host/src/gui_param_edits.rs:91-103` 1 buffer で取り出すのは 64 種類まで。残りは次へ回さず、列からも消す<br>`daw_plugin_host/src/vst3_params.rs:33` 1 buffer に載せる param も 64 種類まで。超えた分は捨てる (オートメーションと変調を合わせて数える)<br>`daw_plugin_host/src/vst3_host.rs:451-485` restartComponent(kParamValuesChanged) (窓のプリセット切り替え) でも、溜まっている古い編集を捨てない<br>`daw_plugin_host/src/gui_param_edits.rs:91` 1 回に取り出すのは 64 種類まで。超えた分は捨てる<br>`daw_plugin_host/src/gui_param_edits.rs:77` 待ち行列 (512) が一杯なら新しい方を捨てる |
| 合っているか | 合っていない。問題は 3 つ。(1) バイパス中に performEdit が 511 回を超えると最後の値が捨てられ、バイパスを解いたときに途中の値が処理側へ書かれる。(2) バイパス中につまみを触ってからプリセットを替えると、解いたときに触ったつまみだけ替える前の値に戻る。(3) 1 buffer の間に 64 種類を超えて動くと、65 個目から先は届かない。(1) と (2) は、画面と処理が値を共有する JUCE 製でも起きる: 処理側に届いた列の値をそのまま param に書くため (juce_audio_plugin_client_VST3.cpp:3722-3725, 827-834)。 |
| どう確かめたか | 自作の VST3 を daw_gui --script で動かした。JUCE と同じ値の共有の形で、バイパス中に 1000 回かけて 0.9 まで回すと、バイパス中の保存は 0.9、解いた後は画面も処理側も 0.7044 に戻り、保存も 0.7044。つまみを 0.9 にしてからプリセットで全部 0.3 にすると、解いた後にそのつまみだけ 0.9 に戻った。動作中に 100 種類を続けて performEdit すると、値を分けて持つ形では 36 個が届かないまま (0.8 秒後の保存も不一致)、共有の形では全部合っていた。Surge XT は動かしていない (プリセットの切り替えで performEdit を出すかも未確認)。 |
| 直さないと | Surge XT などの VST3 をバイパスしたまま窓で音を作り (毎秒 60 回の更新なら合計 9 秒ほど回すと 511 回を超える)、バイパスを解くと、つまみが途中の値へ勝手に戻り、保存するとその値が残る。画面と処理を分ける VST3 では、ランダム化やプリセットの切り替えの 65 個目からが音に出ない。 |
| 起きるプラグイン | Surge XT / Surge XT Effects の VST3 (JUCE の公開ソースからの判断)。64 種類の上限で音が食い違う製品は、入っている物では見つかっていない。 |
| 直し方 | 列をやめ、param ごとに最後の値だけを持つ表にする (逆向きの ControllerFeed と同じ形。溢れない)。1 buffer に載らない分は残して次の buffer で送る。kParamValuesChanged が来たら、まだ流していない編集を捨てる。 |
| 直した後の確かめ方 | 列に 1000 回書いて最後の値が出ること、100 種類を書いて数 buffer で全部出ること、kParamValuesChanged の後に古い編集が出ないことを見る単体テスト。 |
| 元の id | V2-09, V1-22 |

<a id="item-6"></a>

### 6. 動くレーンに変調を重ねると、変調が消える・波打つ

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ VST3 / CLAP / LV2 ・ 直す手間 小 |
| 規格の要求 (必須) | 値の列の各点は、前の点からの直線を表す。点の列は、プラグインに出させたい値 (レーン + 変調) の線になっていなければならない。<br>`vst3_pluginterfaces/vst/ivstparameterchanges.h:41-44` 「Every point of the value queue defines a linear section of the curve as a straight line from the previous point of a block to the new one.」<br>`vst3_pluginterfaces/vst/ivstparameterchanges.h:77-78` 「A jump in the automation curve has to be transmitted as two points: one with the old value and one with the new value at the next sample position.」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:3722-3725` 「getPointFromQueue (paramQueue, numPoints - 1)」 |
| こちらの実装 | `daw_audio/src/automation.rs:425-446` 動くレーンは 64 サンプルごとに変調前の値を送る<br>`daw_audio/src/automation.rs:466-489` 変調は、値が前の刻みから変わらなければ送らない<br>`daw_plugin_host/src/vst3_params.rs:277-302` 変調前の値も点として渡す。変調は、変調の event が来た時刻にだけ足す<br>`daw_plugin_host/src/clap_params.rs:233-245` 変調を受けない CLAP の param も同じ畳み方<br>`daw_plugin_host/src/lv2/audio.rs:392-420` LV2 も同じ。後から来たレーンの値が、変調を足した値を上書きする |
| 合っているか | 合っていない。2 つの食い違いがある。(1) 同じ時刻に「変調前」と「変調後」の 2 点が入るので、点を直線でつなぐプラグインでは値が変調前との間を往復する。(2) 変調の値が buffer の中で変わらないとき (矩形やパルスの LFO、Steps、ランダムの保持、ADSR の持続など)、変調は buffer の先頭で 1 回しか届かず、その後の刻みはレーンの値だけになる。最後の値で動くプラグインでは変調がまるごと消える。 |
| どう確かめたか | 自作の VST3 / LV2 / CLAP を daw_gui --script で再生した (1024 frame、レーンは 0.30→0.34 にゆっくり動く、変調は +0.4)。変調が一定のとき、VST3 に届いた点は (0,0.301)(0,0.701)(64,0.301)…(960,0.301)。JUCE と同じく最後の点だけを読むと 0.301〜0.305 (正しくは約 0.70〜0.74) で、変調が消えた。CLAP も同じ列、LV2 のポートの値も 0.30 のまま。レーンが動かなければ 3 形式とも変調が効いた。正弦の LFO では最後の点は変調に追従した。SDK の sampleaccurate.h で読むと、一定の +0.4 のはずが 0.301〜0.699 を往復した。 |
| 直さないと | 同じつまみに動くレーンと Steps・矩形の LFO などを同時に掛けると、Surge XT の VST3 と LSP の LV2 では変調が効かない。LSP の CLAP では変調が buffer の頭の 64 サンプルだけ効くので、雑音になりうる (音は聴いていない)。点を直線でつなぐ VST3 (SDK の SampleAccurate) では、どの波形でも値が往復して雑音になる。 |
| 起きるプラグイン | Surge XT / Surge XT Effects の VST3 (JUCE は最後の点だけを読む)、LSP の CLAP と LV2。Surge XT の CLAP は変調を別の口で受けるので起きない (公開ソースからの判断。実物では動かしていない)。 |
| 直し方 | 畳む側で、param ごとに今の変調の量を覚えておき、レーンの値が来たら「値 + 今の変調」を 1 点だけ出す。同じ時刻に変調が続くなら、変調前の値は出さずに基準値だけ進める。VST3・CLAP・LV2 の 3 か所で同じ関数を使う。 |
| 直した後の確かめ方 | ParamFold・CLAP の queue・LV2 の apply_params に「動くレーン + 先頭に 1 回だけの変調」を渡し、出てくる値が全部レーン + 変調になっていること、同じ時刻に 2 点が無いことを見る。いまの modulation_folds_over_the_automation_value_of_its_time は 2 点を正しい形としているので直す。 |
| 元の id | V2-06 |

<a id="item-7"></a>

### 7. つまみの今の値を聞き直さず、古い値や 0 で上書きする

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP / VST3 / LV2 ・ 直す手間 中 |
| 規格の要求 (必須) | 値が変わったと知らされたら (CLAP の rescan(VALUES)、VST3 の kParamValuesChanged)、ホストは値の控えを捨てて全部聞き直す。設定を復元した後も聞き直して自分の控えを合わせる。<br>`clap/include/clap/ext/params.h:310-314` 「The host will scan all the parameters value.」<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:130-134` 「The host invalidates all caches of parameter values and asks the edit controller for the current values.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/API+Documentation/Index.html` 「After restoring a state, the host rescans the parameters (asking the controller) in order to update its internal representation.」<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html` 「But it is highly recommended to implement these flags: kLatencyChanged kParamValuesChanged kParamTitlesChanged kIoChanged」<br>`clap-host/host/plugin-host.cc:999-1013` 「double value = getParamValue(info);」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:1470-1474` 「if (! inSetState && MessageManager::getInstance()->isThisTheMessageThread()) beginEdit (vstParamId);」 |
| こちらの実装 | `daw_plugin_host/src/clap_host.rs:303` rescan の flags を区別せず、一覧 (名前・範囲・既定値) の送り直しだけを頼む<br>`daw_plugin_host/src/main.rs:1100-1107` kParamValuesChanged は捨てる<br>`common/src/protocol.rs:274` PluginParamInfo に今の値の欄が無い。まとめて送る別の event も無い<br>`daw_plugin_host/src/clap_plugin.rs:893-898, daw_plugin_host/src/vst3_plugin.rs:1427` 変調の基準値を読み直すのは読み込みと設定の復元のときだけ (ここは正しい)<br>`daw_plugin_host/src/vst3_params.rs:246-314` 変調は古い基準値に足し、変調が外れたら古い基準値を書き戻す<br>`daw_gui/src/handler/ipc.rs:290-307` daw_gui の値の控えに入るのは、つまみが動いて届いた値と Par で動かした値だけ<br>`daw_gui/src/handler/param_value.rs:50-67, 224-262` `A` キーでレーンを作るときの初めの値は控えから引く。控えが無ければ 0.0<br>`daw_gui/src/handler/automation_lanes.rs:309-315, 673-681` Par の行は、レーンの値が無ければ今の値ではなく既定値を「現在の値」として出す |
| 合っているか | 合っていない。プラグインの中の値と、daw_01 が持つ 2 つの控え (daw_plugin_host の変調の基準値、daw_gui の値の控え) が食い違ったままになる。(1) 読み込み直後: daw_gui は今の値を 1 つも知らない。(2) プリセットの切り替えなどの後: 両方の控えが切り替え前のまま。(3) つまみを掴んだだけで動かさないと、VST3 の beginEdit・CLAP の GESTURE_BEGIN・LV2 の ui:touch は値を運ばないので控えが無いまま「最後に触ったつまみ」になる。CLAP で変調を受けられる (MODULATABLE) param は変調を差分で送るので、(2) の変調の害は受けない。LV2 には値の変化をまとめて知らせる口が無く、当てはまるのは (1) と (3)。 |
| どう確かめたか | 動かした。自作の CLAP と VST3 を daw_gui --script で再生した。[CLAP] 値 5 の param に深さ 0.1 の変調を掛け、途中で中の値を 9 にして rescan(VALUES) → get_value は読み込み時の 1 回だけで、変調を受けられない param には 4.0〜6.0 が届き続けた (正しくは 8.0〜10.0)。[VST3] 値を 0.5 から 0.8 に変えて restartComponent(kParamValuesChanged\|kParamTitlesChanged) → getParamNormalized は呼ばれず 0.4〜0.6 が届き続け、変調を外すと 0.500 が書き戻された (0.8 は失われた)。[レーン] 値 0.0 のレーンを足した曲で、毎 buffer 0.0 が届き、プラグインの中の値が 5 から 0 に変わった。読んだだけなのは、`A` キーで 0.0 のレーンができる所 (--script に `A` の口が無い) と Par の表示。ユーザーのプラグイン一覧 (~/.local/share/daw_01/plugin_database.json) では Surge XT / Surge XT Effects の VST3 がエディタ無しと記録されていて、いまは Par で操作する形になっている。実物のプラグインでは試していない。 |
| 直さないと | (a) Surge XT の VST3 で保存した曲を開くと、Par に鳴っている値ではなく既定値が並び、つまみを動かした瞬間に既定値の所から動いて音が跳ぶ。(b) プラグインの窓でつまみを掴んだだけで `A` を押すと、値 0 のレーンができ、再生するとつまみが 0 へ動く。中の値が書き換わるので、レーンを消しても戻らない。一度動かした後にプリセットを替えていれば、替える前の値で始まる。(c) 変調を掛けたままプリセットを替えると、前のプリセットの値を中心に揺れ、変調を外すと前の値が書き戻されて新しい音色が崩れる。 |
| 起きるプラグイン | (a) は Surge XT / Surge XT Effects の VST3 (V1-01 でエディタが開くようになれば目に触れにくくなる)。(b) は掴んだことを知らせる物すべて (JUCE の VST3 は作りから確実。Surge XT の CLAP・LV2、LSP も同じ道を通るはずだが実物では未確認)。(c) は VST3 と、MODULATABLE でない CLAP の param。Surge XT の VST3 がプリセットの切り替えを何で知らせるかは未確認で、performEdit で 1 つずつ知らせるなら (c) は起きない。 |
| 直し方 | 全 param の今の値を (id, 値) の組でまとめて daw_gui へ送る event を足し、読み込み・設定の復元・rescan(VALUES/ALL)・kParamValuesChanged・初期化し直しの後に plugin-main で読んで送る (つまみの操作とは区別し、録音や未保存の印にしない)。同じ値で変調の基準値も入れ直す (process と同時に触らないよう、worker を外した間か RT 用の受け渡しで)。続けて来る知らせは 1 周に 1 回へまとめる。Par の表示とレーンの初めの値はこの控えを使い、値が無いときの 0.0 をやめて param の既定値にする。 |
| 直した後の確かめ方 | 見本の CLAP / VST3 で、(1) 既定と違う値を持つ設定で読み込み、daw_gui の控えと Par の行の値がその値になる。(2) 中の値を変えて知らせた後、変調の中心と、変調を外した後の値が新しい値になる。(3) 値を送らず掴んだだけの param に `A` でレーンを作り、初めの値がプラグインの今の値になる。 |
| 元の id | C1-02, V1-05, V2-10, V1-04 |

<a id="item-8"></a>

### 8. 曲の最後のディレイの繰り返しが、書き出した WAV から消える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP / VST3 / LV2 ・ 直す手間 中 |
| 規格の要求 (任意) | プラグインは余韻の長さを答える (VST3 の getTailSamples、CLAP の clap.tail)。ホストはそれを書き出しの終わりを決めるのに使える。使うかどうかは自由。<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:348-352` 「This information could be used by host for offline processing, process optimization and downmix」<br>`clap/include/clap/ext/tail.h:12-15` 「Returns tail length in samples.」<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:352-353` 「This information could be used by host for offline processing, process optimization and downmix」<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:168` 「kInfiniteTail」 |
| こちらの実装 | `daw_audio/src/export.rs:781-782,1152-1167` 曲の終わりより後は、全体の音が -60 dB を下回る状態が 0.5 秒続いたら打ち切る<br>`daw_audio/src/export.rs:52` 余韻は長くても 10 秒<br>`daw_plugin_host/src (検索)` getTailSamples / clap.tail を読む所が無い<br>`daw_audio/src/export.rs:779` -60dB を下回る状態が 0.5 秒続いたら終える |
| 合っているか | 合っていない。繰り返しの合間の静けさが 0.5 秒を超えると、次の繰り返しが来る前に終わったと決める。繰り返しが 1 つも残らない。余韻の長さを使わないこと自体は規格違反ではなく、打ち切りの決め方が短すぎるのが原因。 |
| どう確かめたか | 動かした。余韻を 10 秒と答える自作の 1 秒ディレイ (VST3 と CLAP) を挿し、曲の最後に 0.1 秒の音を置いて書き出すと、WAV は 2.5 秒で終わり、繰り返しは 0 個。getTailSamples / tail.get は一度も呼ばれなかった。音を 0.75 秒に延ばして合間を 0.25 秒にすると、繰り返しは 10 秒の上限まで全部入った。daw_01 の内蔵 Delay でも同じで、400 ms なら繰り返しが入り、750 ms なら 1 つも入らなかった。 |
| 直さないと | 書き出した曲の終わりが、再生で聴いた音と違う。120 BPM の付点 4 分 (0.75 秒) や 90 BPM の 4 分 (0.67 秒) のディレイを、短い音の終わりに掛けただけで、繰り返しが全部消える。何の知らせも出ない。最後に長い残響など別の音が続いていれば起きない。10 秒を超える余韻も切れる。 |
| 起きるプラグイン | Surge XT Effects や LSP などのディレイで起きる作り (実物は動かしていない)。プラグインを使わず、内蔵 Delay だけでも起きる。 |
| 直し方 | プラグインが答える余韻と、内蔵のディレイ・リバーブの余韻を出し、つながりに沿って足した長さが過ぎるまでは静かでも打ち切らない。余韻を答えられない LV2 や、短く答えるプラグインのために、静けさを待つ長さ自体も延ばす。無限と答える物には上限を置く。 |
| 直した後の確かめ方 | 曲の最後に 0.1 秒の音と 750 ms の内蔵 Delay を置いて書き出し、最初の繰り返しが WAV に入るか見る (headless でできる)。余韻を答える自作のプラグインでも同じことを見る。 |
| 決めること | 余韻の上限 (今は 10 秒) を延ばすか。静けさを待つ長さを延ばすと、余韻の無い曲でも WAV の終わりに無音がその分付く (最後に音があった所で切り詰める手もある)。 |
| 元の id | C2-09, H1-29, V2-29 |

<a id="item-9"></a>

### 9. ディレイやリバーブの bypass を戻すと、止めた時の古い響きが鳴る

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP / VST3 / LV2 ・ 直す手間 中 |
| 規格の要求 (推奨) | process() を休ませる前に、CLAP は stop_processing、VST3 は setProcessing(false) で知らせる。プラグインはこれを機に溜めた音を消せる。<br>`clap/include/clap/plugin.h:92` 「Call stop processing before sending the plugin to sleep.」<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:333-341` 「this could be used to reset some buffers (like Delay line or Reverb)」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:3662-3665` 「if (! state) getPluginInstance().reset();」<br>`vst3_dev_portal_pages/pages/FAQ/Processing.html:188` 「During bypass the process is still called」 |
| こちらの実装 | `daw_audio/src/graph/program_build.rs:101-114` bypass 中のプラグインは処理の列から外れ、process() が呼ばれない<br>`daw_plugin_host/src/process_server.rs:923` プラグインのホストには止めたことが伝わらず、動いている扱いのまま<br>`daw_audio/src/native_dsp/mod.rs:121-122` 内蔵の device は、bypass から戻すときに状態を消している。注釈に「古い状態のまま再開すると、止めた時点の残響が鳴る」とある |
| 合っているか | 合っていない。内蔵の device では防いでいる問題が、外部のプラグインでは残っている。呼ばないこと自体はホストの自由だが、休ませたことも、時間が空いたことも伝えていない。LV2 も同じ道を通る (LV2 の規格にはこの要求は無い)。 |
| どう確かめたか | 動かした。自作の 1 秒ディレイを鳴らし、再生中に bypass、5 秒後に解除すると、入力は無音なのに、直前の音 0.2 に対して 0.14 の古い繰り返しが鳴った。VST3 も CLAP も同じ。VST3 は 30 秒空けても同じ大きさ。その間 setProcessing・stop_processing・reset は 1 度も呼ばれなかった。LV2 は読んだだけ。 |
| 直さないと | 再生しながらディレイやリバーブを bypass して聴き比べると、戻した瞬間に、何秒も前の音の続きが鳴る。 |
| 起きるプラグイン | Surge XT Effects、LSP のディレイやリバーブなど、溜めた音を持つエフェクトすべてに当たる作り (実物は動かしていない)。 |
| 直し方 | bypass 中も、出力が静まるまで無音を入れて process() を回し (出力は捨てる)、静まったら処理のスレッドで stop_processing / setProcessing(false) を呼んで休ませる。戻すときに start_processing / setProcessing(true)。静まる前に戻された場合は reset() と、setProcessing の false → true で消す。 |
| 直した後の確かめ方 | 上の自作のディレイで、bypass を解除した直後の音が無音かを見る headless の検査。 |
| 決めること | bypass 中も音が静まるまで裏で回し続けるか (その間 CPU は減らない)、すぐ止めて戻すときに消すか。 |
| 元の id | H1-22 |

<a id="item-10"></a>

### 10. MIDI の書き方しか受けない CLAP 音源がノートで鳴らない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP ・ 直す手間 小 |
| 規格の要求 (必須) | プラグインは note port ごとに、受け取れるノートの書き方 (CLAP / MIDI / MIDI_MPE / MIDI2) と好みを申告する。CLAP_EVENT_NOTE_ON/OFF を使うのは CLAP の書き方のときで、MIDI の書き方では clap_event_midi を使う。<br>`clap/include/clap/ext/note-ports.h:19-23` 「Uses clap_event_midi, no polyphonic expression」<br>`clap/include/clap/ext/note-ports.h:36-37` 「uint32_t supported_dialects;   // bitfield, see clap_note_dialect」<br>`clap/include/clap/ext/note-ports.h:67-70` 「Query which dialects the host supports」 |
| こちらの実装 | `daw_plugin_host/src/clap_plugin.rs:1640-1667` ノートは申告を見ずに必ず CLAP_EVENT_NOTE_ON/OFF で作る<br>`daw_plugin_host/src/clap_plugin.rs:1735-1750` note-ports は本数を記録するだけ。申告された書き方を読む所はどこにも無い<br>`daw_plugin_host/src/clap_host.rs:156-192` ホスト側の clap.note-ports を出していない |
| 合っているか | 合っていない。MIDI しか受けないと申告した port にも CLAP のノートだけを送る。受け側が CLAP のノートも好意で読む作りなら鳴るが、LSP は読まずに捨てる。 |
| どう確かめたか | 動かした: MIDI だけを申告し MIDI だけを読む自作の CLAP 音源にノート 4 つを渡して書き出すと、届いたのは CLAP のノート 8 件・MIDI 0 件で、出力のピークは 0.0。CLAP を申告する同じ音源では 0.3。ソースを読んだ: LSP の枠組み (GitHub の master) は CLAP_EVENT_NOTE_ON/OFF の処理が「TODO: handle note on」のまま空で、MIDI だけを読む。JUCE 用の包み・DPF・iPlug2 は MIDI だけの申告でも CLAP のノートを読むので鳴る。実物の LSP は動かしていない (別の担当の自作ホストでの測定では、note 入力を持つ LSP の 10 本すべてが CLAP のノートに無反応だった)。 実物の LSP の測定は、反証の前に、自作の小さなホストで行ったもの。 |
| 直さないと | LSP の CLAP 版のサンプラーを音源として置き、ノートを打っても鍵盤で弾いても、音が全く出ない。エラーも出ない。 |
| 起きるプラグイン | LSP の CLAP 版 10 本 (sampler_mono / stereo、multisampler_x12 / x24 / x48 と各 _do、trigger_midi_mono / stereo)。Surge XT は CLAP のノートを読むので起きない。LSP でも LV2 版は MIDI で送っているので起きない。 |
| 直し方 | 読み込みと activate の前に note port 0 の info を読む。CLAP を受けるなら今のまま、受けなければ clap_event_midi の 0x90 / 0x80 (velocity は 1〜127 に丸める) で送る。ホスト側の clap.note-ports (supported_dialects = CLAP \| MIDI、rescan) も出す。C2-02 と一緒に直す。 |
| 直した後の確かめ方 | MIDI だけを申告する小さな CLAP 音源でノートを書き出し、音が出ることと、届いた event が CLAP_EVENT_MIDI であることを見る。CLAP を申告する音源には今までどおり CLAP のノートが届くことも見る。 |
| 元の id | C2-01 |

<a id="item-11"></a>

### 11. CLAP の MIDI エフェクトが MIDI で出したノートが消える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ CLAP ・ 直す手間 小 |
| 規格の要求 (必須) | プラグインが出すノートも note port の書き方に従う。MIDI の書き方の出力 port なら CLAP_EVENT_MIDI で出てくる。<br>`clap/include/clap/ext/note-ports.h:22-26` 「Uses clap_event_midi, no polyphonic expression」<br>`clap/include/clap/events.h:118` 「CLAP_EVENT_MIDI = 10,       // raw midi event; clap_event_midi」<br>`clap/include/clap/process.h:60` 「Output event list.」 |
| こちらの実装 | `daw_plugin_host/src/clap_plugin.rs:1407-1523` NOTE_ON / OFF / END、gesture、PARAM_VALUE 以外は最後の `_ => {}` で捨てる<br>`daw_audio/src/graph/program.rs:1193-1195` note 出力の port を持つプラグインの後ろでは、流れるノートをその出力で丸ごと置き換える<br>`daw_plugin_host/src/lv2/audio.rs:514-527` LV2 では同じ MIDI をノートに直していて、CLAP だけが抜けている |
| 合っているか | 合っていない。MIDI で出たノートを捨てたうえ、元のノートも空の出力で置き換えるので、後ろの音源には何も届かない。CC などの MIDI、NOTE_CHOKE、NOTE_EXPRESSION も捨てる (NOTE_CHOKE 以外は、今の DAW に受け皿が無い)。 |
| どう確かめたか | 動かした: 受けたノートをそのまま出す自作の CLAP を内蔵 FM 音源の前に置いて書き出した。MIDI で出す版は 8 件出したのに出力のピークは 0.0、CLAP のノートで出す版は 0.2621。ソースを読んだ: JUCE 用の包み (clap-juce-extensions) はふつうの JUCE の MIDI 出力を CLAP_EVENT_MIDI だけで出す。DPF と LSP も同じ。iPlug2 と nih-plug はノートを CLAP のノートで出すので消えない。 |
| 直さないと | JUCE で作られた CLAP のアルペジエーターやコードの MIDI エフェクトを音源の前に置くと、音源が鳴らなくなる。LSP の Trigger MIDI で太鼓の音からノートを作っても、後ろの音源は鳴らない。 |
| 起きるプラグイン | LSP の CLAP 版の trigger_midi_mono / stereo と、note 出力を持つ sampler / multisampler (後ろに音源を置いたとき)。Surge XT は音源なので普通は当たらない。 |
| 直し方 | 出力の受け口で CLAP_EVENT_MIDI の 0x90 / 0x80 をノートの on / off に直す (LV2 の read_notes と同じ変換を共通化する)。NOTE_CHOKE と CC 120 / 123 は note off として扱う。CC などは V2-22 の受け皿ができてから。 |
| 直した後の確かめ方 | CLAP_EVENT_MIDI でノートを出す小さな CLAP を内蔵音源の前に置いて書き出し、音が出ることと、ノートの数が合うことを見る。velocity 0 の 0x90 が note off になることも見る。 |
| 元の id | C2-02 |

<a id="item-12"></a>

### 12. 普通の形の VST3 が「エディタ無し」と判定され、エディタを開けない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ VST3 ・ 直す手間 小 |
| 規格の要求 (必須) | component と controller は別の部品であるのが普通の形。component から controller を取れないときは、getControllerClassId の class を factory から作り、その createView でエディタを得る。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/API+Documentation/Index.html:258` 「This is the normal case, where the controller is separated from the component.」<br>`vst3_pluginterfaces/vst/ivstcomponent.h:162-164` 「Called before initializing the component to get information about the controller class.」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:1452` 「if (auto* pluginInstance = getPluginInstance())」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:1241-1250` 「if (! audioProcessor.loadFrom (other))」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:1064-1068` 走査 (--probe-vst3) は component を IEditController に cast できたときだけ createView を試し、取れなければ「無し」とする<br>`daw_plugin_host/src/vst3_plugin.rs:584-606` 本番の読み込みは getControllerClassId で controller を作る (正しい)<br>`daw_gui/src/handler/mixer.rs:747` 走査の答えをプラグインの一覧に書く<br>`daw_gui/src/handler/devices.rs:568-571` 「無し」なら窓を開かず、つまみの一覧 (Par) を開閉する<br>`daw_gui/src/handler/devices.rs:600-608` 自動で開く道も同じ値で断る<br>`daw_gui/src/chain_rows.rs:203-216` 行のボタンも同じ値で決まる |
| 合っているか | 合っていない。走査だけが別部品の controller を作らないので、その形の VST3 は全部「エディタ無し」と記録される。JUCE 製は全部、VST3 SDK の標準の作り (component と EditController を分ける) も全部これに当たる。 |
| どう確かめたか | 動かした。JUCE 9.0.7 のソースで自作したエディタ付きの VST3 と、VST3 SDK 3.8 + VSTGUI で自作したエディタ付きの VST3 (component と controller が別) を、本物の daw_plugin_host --probe-vst3 に掛けた。どちらも embed_gui=false。前者は同じ exe の --editor-selftest ではエディタが開いた。ユーザーのプラグイン一覧 (plugin_database.json。読んだだけ) でも、CLAP 203 件・LV2 200 件・残りの VST3 3 件が true で、Surge XT と Surge XT Effects の VST3 だけ false。画面で Par が出ることは、コードを読んだだけ。 実物の Surge XT の VST3 も、反証の前に --probe-vst3 に掛けて embed_gui=false を確かめている。 |
| 直さないと | VST3 版の Surge XT / Surge XT Effects などを挿すと、行のボタンが [Par] (つまみの一覧) になり、エディタを開く手段が無い。挿した直後に自動で開くこともない。同じプラグインの CLAP 版・LV2 版は開く。 |
| 起きるプラグイン | Surge XT と Surge XT Effects の VST3 版 (記録済みの値で確認)。VCV Rack 2 と Redux は component と controller が同じ object なので起きない。 |
| 直し方 | controller を得る手順 (component の cast → getControllerClassId → createInstance → initialize → setComponentHandler → connect → setComponentState) を、本番の読み込みと走査で共有の関数にする。JUCE は connect で中身を受け取るまで createView が null なので、走査でも connect まで要る。終わりの terminate も両方に。PORT_PROBE_VERSION を上げて調べ直させる。注意: この不具合が、下の「setHostContext を渡さない」「閉じる順」「resizeView の後の onSize」を JUCE・SDK 製の VST3 で隠している。直すときは、少なくとも setHostContext と一緒に出す (先にこれだけ直すと、VSTGUI 製のエディタを開いて plugin host が落ちるようになる)。 |
| 直した後の確かめ方 | component と controller を分けた小さな VST3 を tests 用に置き、probe_ports が has_embedded_gui=true を返すことを見る。実物は make test-real-vst3 の検査で Surge XT.vst3 が true になることを見る。 |
| 元の id | V1-01, V3-02 |

<a id="item-13"></a>

### 13. setHostContext を渡さず、開くと落ち、閉じると裏の仕事が止まる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ VST3 ・ 直す手間 中 |
| 規格の要求 (必須) | Linux のホストは、IRunLoop を IPlugFrame からだけでなく、IPluginFactory3::setHostContext に渡す context からも取れるようにしなければならない (エディタが閉じていてもタイマーを使えるように)。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Provide+A+Runloop+On+Linux/Index.html:186` 「The host application must call Steinberg::IPluginFactory3::setHostContext (context) for this and provide a context.」<br>`vst3_pluginterfaces/gui/iplugview.h:269-272` 「This can be done by IPlugFrame and the context which is passed to the plug-in as an argument in the method IPlugFactory3::setHostContext.」<br>`vst3_public_sdk/source/main/pluginfactory.cpp:308-330` 「InjectCreateTimerFunction (createLinuxTimer);」<br>`vst3_public_sdk/source/vst/vstguieditor.cpp:50-58` 「Steinberg::Linux::setupVSTGUIRunloop (hostContext);」<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/editorhost.cpp:151-152` 「factory.setHostContext (factoryHostContext);」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:164-173, 272-282` 「if (messageThread->isRunning()) messageThread->stop();」<br>`https://github.com/steinbergmedia/vstgui (tag vstgui4_15_1) vstgui/lib/platform/linux/x11platform.cpp:131, x11frame.cpp:644-652` 「RunLoop::get ()->registerEventHandler (...)」<br>`vst3_pluginterfaces/gui/iplugview.h:269-271` 「This can be done by IPlugFrame and the context which is passed to the plug-in as an argument」<br>`vst3_pluginterfaces/base/ipluginbase.h:455-456` 「Receives information about host」<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/editorhost.cpp:152` 「factory.setHostContext (factoryHostContext);」<br>`vst3_public_sdk/source/main/pluginfactory.cpp:297-305` 「if (!LinuxPlatformTimer::runLoop)」<br>`vst3_public_sdk/source/vst/vstguieditor.cpp:48-60` 「pf->addHostContextCallback」<br>`vst3_public_sdk/source/vst/utility/dataexchange.cpp:83-85` 「timer = owned (Timer::create (this, 1));」 |
| こちらの実装 | `daw_plugin_host/src/vst3_host.rs:45-46` setHostContext には渡さない、とその理由のコメント<br>`daw_plugin_host/src/module_cache.rs:103-110` factory を作った後に setHostContext を呼ばない<br>`daw_plugin_host/src/vst3_plugin.rs:1504 付近` エディタを開くときの IPlugFrame と、initialize の context (規格に無い口) からは IRunLoop を取れる<br>`daw_plugin_host/src/vst3_plugin.rs:1608-1636` 閉じるときは IPlugFrame の分の登録が全部無くなる<br>`daw_plugin_host/src/vst3_host.rs:39-46` 呼ばない理由を書いた注記<br>`daw_plugin_host/src/vst3_host.rs:63-65` 代わりに initialize に渡す context で IRunLoop を取れるようにしている<br>`daw_plugin_host/src/vst3_host.rs:63-65` context の Interfaces に無い<br>`daw_plugin_host/src/vst3_host.rs:106-119` 代わりの道が使う IMessage は作れる |
| 合っているか | 合っていない。渡さないことで 3 つ起きる。(1) VST3 SDK 3.8.0 以降の VSTGUI (4.15) は、run loop を setHostContext で先に受け取っている前提で、エディタを開くと null を参照して落ちる。(2) JUCE (8.0.2 以降) はエディタを開いた時点で自前の message thread を止め、閉じると登録を外すので、閉じた後は誰も message を回さない。「渡さなければ JUCE は自前の thread で動き続ける」というコメントは、エディタを 1 度も開いていない間しか正しくない。(3) SDK の Steinberg::Timer と、それを使う DataExchange の代わりの経路が作れない。 |
| どう確かめたか | 動かした (自作プラグイン + 本物の exe、私設の sway の中)。JUCE 9.0.7 製の自作 VST3 を daw_gui --script で挿し、audio thread から 2 秒ごとに setLatencySamples と triggerAsyncUpdate をさせた。開く前と開いている間は毎回届いて遅れの補正が更新された。閉じた後の 6 秒は 0.5 秒ごとの Timer が 0 回、遅れの変更 3 回が 1 度も届かず、開き直した瞬間にまとめて届いた。SDK 3.8 + VSTGUI 4.15.1 の VST3Editor を使う自作 VST3 は、エディタを開いた瞬間に daw_plugin_host が SIGSEGV (呼び出し列は IPlugView::attached → VST3Editor::open → X11::Frame → RunLoop::Impl::init)。daw_gui では plugin host が終わって立て直された。小さな自作ホストで setHostContext を渡すと、VSTGUI は開け、JUCE は閉じた後も登録が 2 つ残って動き続けた。SDK 3.8.0 が指す VSTGUI の版も同じコード (読んだだけ)。DataExchange は読んだだけ。Surge XT は動かしていない (バイナリの文字列で JUCE 8.0.18 と確認)。 |
| 直さないと | VST3 SDK 3.8 以降 + VSTGUI で作られたプラグインのエディタを開くと、plugin host ごと落ち、曲の中の全部のプラグインの音が切れて読み直しになる。JUCE 製の VST3 は、エディタを 1 度開いて閉じると、同じプラグインの全部の instance で裏の仕事が止まる (オーバーサンプリングの切り替えで遅れの補正がずれる、message thread で仕上げる読み込みが終わらないなど。個々のプラグインでの症状は推測)。エディタを開き直すと動き出す。 |
| 起きるプラグイン | Surge XT / Surge XT Effects の VST3 版 (JUCE 8.0.18) が (2) に当たる。ただし今は「エディタ無し」の不具合でエディタを開けないので、それを直すと表に出る。Redux は initialize の口で足りている。VSTGUI 4.15 製は入っていない。 |
| 直し方 | module を読んだ直後 (class を作る前) に、IHostApplication と IRunLoop を持つ context を setHostContext へ渡す。context は DSO より長く生かし、登録の持ち主は DSO に 1 つにして、instance を手放すときには捨てず DSO を畳むときに外す (前に渡すのをやめた理由『手放すと生き残りも止まる』はこれで避けられる)。走査では run loop を持たない context を渡す。process() の中で message thread を待つプラグインのために、plugin-main で process() を回す箇所 (ring_out など) を見直す。JUCE 8.0.1 以前は setHostContext から run loop を取らないので、これだけでは閉じた後に止まるのは直らない (次の「閉じる順」の行を参照)。 |
| 直した後の確かめ方 | (a) 自作の factory で setHostContext が 1 回呼ばれ、渡した context から IRunLoop が取れることの単体検査。(b) JUCE 製の VST3 のエディタを開いて閉じた後、audio thread からの遅れの変更で PluginLatencyChanged が出ることを make test-wayland で見る。(c) VSTGUI 4.15 の小さな VST3 のエディタが開くこと。 |
| 決めること | 固まった JUCE 製の 1 本を手放すと、同じプラグインのほかの instance の裏の仕事が plugin-main で固まった側のロックを待つ危険が残る。それでも全部のプラグインに渡すか (エディタを 1 度開けば今も同じ状態なので、渡すのを勧める)。 |
| 元の id | H1-10, V1-10, V3-04, V3-20 |

<a id="item-14"></a>

### 14. 同じ VST3 のエディタ 2 枚の片方を閉じると、残りが固まる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ VST3 ・ 直す手間 小 |
| 規格の要求 (参照実装の作法) | 閉じるときは removed() で子の窓を外させ、frame を外す。どちらが先かは規格に無く、見本も割れている (SDK の editorhost は setFrame(null) が先、JUCE のホストは removed() が先)。<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/editorhost.cpp:327-328` 「plugView->setFrame (nullptr);」<br>`JUCE/modules/juce_audio_processors/format_types/juce_VST3PluginFormat.cpp:271-274` 「warnOnFailure (view->removed());」<br>`JUCE 7.0.12 の juce_audio_plugin_client_VST3.cpp:205-209, 1851` 「if (auto* runLoop = getRunLoopFromFrame (plugFrame))」<br>`vst3_pluginterfaces/gui/iplugview.h:276` 「A plug-in also can register a timer which will be called repeatedly until it is unregistered.」<br>`github.com/steinbergmedia/vstgui tag vstgui4_14_3 vstgui/lib/platform/linux/x11platform.cpp:127-132` 「if (++useCount != 1) return; runLoop = inRunLoop;」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:1614-1631` setFrame(null) → removed() → その frame の登録を全部外す → view を release<br>`daw_plugin_host/src/run_loop.rs:225-235` purge: 残っている登録を外す<br>`daw_plugin_host/src/vst3_plugin.rs:1628` view を閉じるたびに、その IPlugFrame の登録を全部 purge する |
| 合っているか | 合っていない。JUCE 7.0.0〜8.0.1 は removed() の中で frame から run loop を引いて登録を外す。先に frame を null にすると外せず、JUCE は消えた登録をまだ生きていると思い続ける。そこへこちらの purge が登録を捨てる。JUCE は同じ DSO の全 instance の message を 1 つの run loop に載せるので、残った instance も止まる。editorhost は同じ順でも purge をしないので起きない。どの run loop に載るかは番地の順なので、載っている方を閉じたときだけ起きる。 |
| どう確かめたか | 動かした。JUCE 9.0.7 の VST3 の包みを 7.0.12 と同じ登録・解除の仕方に戻して自作 VST3 を作り、本物の daw_gui + daw_plugin_host (私設の sway の中) で 2 つ挿し、両方のエディタを開いて片方を閉じた。登録の載っている方を閉じると『dropped registrations still in place n=2』と出て、その後の 4.5 秒、開いたままの instance も含めて Timer が 0 回・非同期の通知も 0 回。もう片方を閉じたときと、今の JUCE の作りでは、どちらも止まらない。8.0.1 と 8.0.2 の境目はソースで確認。描画とキーの止まりは前の担当の実物 (Surge XT 1.3.4) の結果で、こちらでは見ていない。 |
| 直さないと | JUCE 7.0.0〜8.0.1 で作られた VST3 のエディタを 2 枚開いて 1 枚を閉じると、2 分の 1 ほどの割合で、残った 1 枚が描き直しも操作も受け付けなくなる。そのプラグインのエディタをどれか開き直すと戻る。 SDK 3.7 系の VSTGUI で作られた VST3 でも、先に開いた方を閉じると必ず同じことが起きる (VSTGUI 4.14.3 の自作の VST3 で確認)。 |
| 起きるプラグイン | 入っているものでは起きない (Surge XT 1.4.0 は JUCE 8.0.18)。JUCE 7 で作られた VST3 は多く出回っている。今は V1-01 で JUCE 製の VST3 のエディタが開けないので隠れている。 |
| 直し方 | 一番簡単なのは removed() → setFrame(null) の順にすること。その場合、JUCE 8.0.1 以前は、最後の 1 枚を閉じると裏の仕事が止まる (setHostContext でも直らない)。それも防ぐなら、IPlugFrame と setHostContext で同じ 1 つの run loop (持ち主は DSO) を返し、setFrame(null) を先にするのは今のまま、view ごとの purge をやめて DSO を畳むときに外す。自作ホストで、7.0.12 の作り + setFrame(null) 先 + purge 無しだと、閉じた後も動き続けることを確認した。ただし解除を忘れる view の handler を残すことになるので、handler の参照を持ち続けるだけで足りるかを確かめる。 VSTGUI は残りの 1 枚のためにわざと登録を残すので、順番だけでは直らない。登録の持ち主を DSO に 1 つにして、view を閉じたときの purge をやめる方で直す。 |
| 直した後の確かめ方 | IRunLoop を frame から引いて登録し、removed() のときも frame から引いて外す小さな VST3 を 2 つ開き、片方ずつ閉じて、残った方のタイマーが来続けることを見る。 |
| 元の id | V3-01, NEW-L2-01 |

<a id="item-15"></a>

### 15. LV2 版 Surge XT が楽器と判定されず、焼き込みが無音になる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ LV2 ・ 直す手間 小 |
| 規格の要求 (参照実装の作法) | LV2 の種別 (InstrumentPlugin など) の一覧は lv2core の spec bundle にあり、lilv は探索パスの中からそれを読む。無ければ種別を判定できない。<br>`lilv/src/world.c:1178-1180` 「lilv_world_load_specifications(world);」<br>`lilv/include/lilv/lilv.h:683-686` 「Load all plugin classes from currently loaded specifications.」 |
| こちらの実装 | `daw_plugin_host/src/plugin_paths.rs:117-131` 探索パスを自前で組む。lv2core.lv2 の置き場は入れていない<br>`daw_plugin_host/src/lv2/ports.rs:304-323` lilv の class が InstrumentPlugin か、note 入力があって音声入力が無いときだけ instrument とする<br>`daw_gui/src/handler/devices.rs:14-17` 「楽器と名乗り、音声入力も持つ」で hybrid_instrument を立てる<br>`common/src/model/bounce_ops.rs:91-115` hybrid_instrument が無いと、焼き込みは音声入力を持つ device を通さない |
| 合っているか | 合っていない。NixOS の profile (/etc/profiles/per-user/<user>/lib/lv2) には lv2core.lv2 が無いので、全プラグインの class が基底の lv2:Plugin になる。音声入力を持つ楽器は予備の判定にも掛からず audio-effect になり、hybrid_instrument も立たない。 |
| どう確かめたか | 動かした。InstrumentPlugin で音声入力も持つ自作の LV2 を --scan-plugins で走査: 探索パスが自作の物だけなら features=audio-effect、lv2-1.18.10 の lib/lv2 を足すと instrument。それぞれの一覧で曲を開き Bounce In Place を実行: 前者は焼く前 -11.6 LUFS、焼いた後は無音 (null)。後者は hybrid_instrument=true で前後とも -11.6 LUFS。実物は TTL とユーザーの plugin_database.json を読んだだけ: Surge XT は InstrumentPlugin で音声入力 2ch、LSP に InstrumentPlugin が 8 個、DB の LV2 200 件は全部 audio-effect。 |
| 直さないと | LV2 版の Surge XT や LSP の sampler が一覧で FX に並び、楽器の絞り込みに出ない。ノートの Bounce In Place / Glue をすると、そのクリップが無音になる。 |
| 起きるプラグイン | Surge XT (LV2)、LSP の sampler / multisampler 8 個 (LV2)。CLAP・VST3 版では起きない。 |
| 直し方 | lv2 の spec bundle を必ず読ませる (flake / package が場所を渡して探索パスに足す、または同梱して lilv_world_load_bundle の後に load_specifications と load_plugin_classes)。環境に左右されない形なら、plugin の rdf:type を直接見て InstrumentPlugin を判定する。直した後は一覧の作り直しが要るので、一覧の版を上げて自動で走査し直させる。 |
| 直した後の確かめ方 | spec bundle の無い探索パスに、InstrumentPlugin で音声入力も持つ小さな bundle だけを置いて走査し、features が instrument になることを見る。続けて Bounce In Place の後も音があることを --script で見る。 |
| 元の id | L1-01 |

<a id="item-16"></a>

### 16. LV2 の窓だけで変えた音色が、確認なしに閉じて消える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 高 ・ LV2 ・ 直す手間 小 |
| 規格の要求 (推奨) | プラグインは、ホストが知りえない内部状態の変化を state:StateChanged で知らせる (プラグイン側の SHOULD)。ホストがそれを受けなければ、変化を知る手段が無い。<br>`lv2/lv2/state.lv2/state.meta.ttl:380-392` 「that the host can not otherwise know about」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_LV2.cpp:764-769` 「mLV2_STATE__StateChanged」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_LV2PluginFormatImpl.h:3945-3952` 「updateHostDisplay (ChangeDetails{}.withNonParameterStateChanged (true));」<br>`lv2/lv2/state.lv2/state.ttl:56` 「state:StateChanged」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_LV2PluginFormatImpl.h:3948-3949` 「updateHostDisplay (ChangeDetails{}.withNonParameterStateChanged (true));」 |
| こちらの実装 | `daw_plugin_host/src/lv2/audio.rs:504-528` 出力の atom からは MIDI の note だけを拾う<br>`daw_plugin_host/src/lv2/plugin.rs:443-645` editor_touch を実装していない<br>`daw_plugin_host/src/plugin_instance.rs:764` 既定の editor_touch は 0<br>`daw_gui/src/handler/plugin_dirty.rs:112-118` 閉じる前の比較は editor_touch が 0 の device を見ない<br>`daw_plugin_host/src/clap_plugin.rs:873, vst3_plugin.rs:1402` CLAP と VST3 は実装している<br>`daw_plugin_host/src/lv2/ui.rs:233-234` UI から atom を送ったときは report_user_change で未保存にする<br>`daw_gui/src/handler/plugin_dirty.rs:128-134` editor_touch が 0 の device は「手が届いた」に数えない |
| 合っているか | 合っていない。変化に気付く 2 つの道が LV2 では両方とも切れている: プラグインからの知らせ (StateChanged と patch:Set) は読み捨て、閉じる前の比較は「窓に触った」印が常に 0 なので働かない。JUCE 製の窓は音の処理側を直接書き換えるため、ホストが見ている write_function も通らない。 |
| どう確かめたか | 動かした (窓は開いていない)。再生中に中身を変えて StateChanged を 1 回出す自作の LV2 で、プラグインが返す設定が変わったのに、曲は未保存にならず、タブは確認なしで閉じた。窓に触った印が 0 のままなことと、JUCE の窓が write_function を値の変更に使わないことはソースを読んで確かめた。 |
| 直さないと | LV2 の窓で音色だけを変え、ほかに何も変えずに曲を閉じると、保存を聞かれずに変更が消える。自動保存にも入らない。自分で保存すれば残る。 |
| 起きるプラグイン | Surge XT / Surge XT Effects (LV2) と、JUCE 製の LV2 全般。LSP (LV2) はつまみを write_function で書くので、つまみの変更は拾える。 |
| 直し方 | lv2/plugin.rs に editor_touch を足して editor_session.touch() を返す (CLAP・VST3 と同じ数行。これで閉じる前の比較が働く)。加えて audio.rs で StateChanged を見て旗を立て、report_user_change と同じ条件 (窓が開いていて直前に入力がある) で未保存にする。 |
| 直した後の確かめ方 | editor_session に入力を入れた LV2 で editor_touch が 0 以外になることと、窓を触った直後の StateChanged で未保存の報告が上がることを daw_plugin_host のテストで見る。 |
| 元の id | L1-02, L2-12 |

<a id="item-17"></a>

### 17. VST3 の遅れが変わっても動かし直さず、古い遅れのまま補正する

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 中 |
| 規格の要求 (必須) | kLatencyChanged を受けたら、ホストはプラグインを一度止めて動かし直し、その後で遅れを聞く。新しい値は setActive(true) の後に返ればよいことになっている。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:136-141` 「The host has to deactivate and reactivate the plug-in, then afterwards the host could ask for the current latency」<br>`vst3_public_sdk/samples/vst/hostchecker/source/hostcheckerprocessor.cpp:819` 「mLatency = mWantedLatency;」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_VST3PluginFormatImpl.h:3553-3555` 「plugin->setLatencySamples (jmax (0, (int) plugin->processor->getLatencySamples()));」<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:138` 「The host has to deactivate and reactivate the plug-in, then afterwards the host could ask for the current latency (getLatencySamples)」<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html` 「kLatencyChanged」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_VST3PluginFormatImpl.h:3555` 「plugin->setLatencySamples (jmax (0, (int) plugin->processor->getLatencySamples()));」 |
| こちらの実装 | `daw_plugin_host/src/main.rs:1115-1142` kLatencyChanged だけなら、動かし直さずに getLatencySamples を聞き直す。注釈: Melda 製が動かし直すたびに同じ印を出し、97 秒で 1 万回の作り直しになった<br>`daw_plugin_host/src/main.rs:1112` 止めずに聞き直すだけ。理由は Melda 製で起きた作り直しの繰り返し |
| 合っているか | 合っていない。わざと規格から外してある。setActive(true) の中で遅れを確定するプラグイン (SDK の hostchecker がその作り) では、聞き直しても古い値が返る。いつでも今の値を返すプラグインでは困らない。 |
| どう確かめたか | 動かした。setActive(true) で遅れを確定する自作の VST3 で、遅れを 100 → 200 → 400 に変えて restartComponent(kLatencyChanged) を呼んだ。setActive は一度も来ず、getLatencySamples だけが呼ばれ、DAW に届いた遅れは 3 回とも 100 だった。Melda 製の動きは確かめていない (注釈を読んだだけ)。 |
| 直さないと | setActive(true) で遅れを決めるプラグインで、オーバーサンプリングや先読みを変えると、補正が古い値のまま残り、そのトラックだけずれて鳴る。書き出しの前の初期化・パニック・挿し直しで直る。 |
| 起きるプラグイン | 入っているもので起きる例は見つかっていない。Surge XT は JUCE 製で、いつでも今の値を返す。VCV Rack 2 と Redux は中を見られないので不明。 |
| 直し方 | まず聞き直し、値が前と同じなら 1 回だけ動かし直して聞き直す。動かし直しの最中に来た同じ印は無視し、10 秒に 3 回の上限も掛ける。上限を超えた分は C1-05 と同じ「待ち」にする (先に C1-05 を直す)。 |
| 直した後の確かめ方 | 同じ自作の VST3 で、変更の後に setActive(0) → setActive(1) → getLatencySamples の順で呼ばれ、新しい値が届くことを見る。setActive(1) のたびに kLatencyChanged を出す版で、作り直しが上限で止まることも見る。 |
| 元の id | V2-11, V1-14 |

<a id="item-18"></a>

### 18. LSP の LV2 の窓で、バイパスのボタンが効かない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 小 |
| 規格の要求 (推奨) | 窓が入力の制御ポートへ書いた値は、できるだけ早くそのポートに入れる。lv2:enabled のポートが 0 なら、プラグインは素通しにする。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:450-452` 「The host SHOULD set the port to the received value as soon as possible」<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:454-460` 「If this value is zero, the plugin is expected to bypass all signals unmodified.」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ports.rs:69-71` lv2:enabled のポートは param に数えない<br>`daw_plugin_host/src/lv2/ui.rs:209-212` param でないポートへの書き込みは黙って捨てる<br>`daw_plugin_host/src/lv2/audio.rs:351-357` 毎 buffer、このポートへ 1.0 を書く |
| 合っているか | 合っていない。ホストがこの値を 1 に固定するのは意図した作りだが、窓からの書き込みまで捨てている。窓へも戻さないので、窓の表示は「バイパス中」のまま音は掛かり続ける。 |
| どう確かめたか | 自作の LV2 を私設の画面で動かし、窓から enabled に 0 を書いた。処理側の値は 1 のままで、port_event も来ず、保存した .daw も enabled 1.0。LSP は動かしていないが、入っている TTL の 200 個のうち 190 個 (manifest.ttl を除くと、ab_tester と oscilloscope 以外の全部) がこのポートを持ち、入っている版のソース (lv2/ui_ports.h の UIBypassPort) は窓のバイパスをこのポートへ書く。 |
| 直さないと | LSP の LV2 の窓で Bypass を押すと、ボタンは入った表示になるのに音は変わらない。保存して開き直すと、ボタンも戻っている。 |
| 起きるプラグイン | LSP の LV2 版ほぼ全部。DAW 側のバイパスは効くので、代わりの手段はある。 |
| 直し方 | lv2:enabled を、初期値 1 で、窓から書けて保存もされる制御ポートとして扱う。ホストが毎回決めるのは freeWheeling だけにする。 |
| 直した後の確かめ方 | lv2:enabled のポートに ui_writes_float で 0 を書き、process の後に処理側の値が 0、state_save にも 0 が入ることを見る。 |
| 決めること | プラグイン自身のバイパス (lv2:enabled) を Par パネルとオートメーションにも出すか。出さないなら窓からだけ切り替えられる。 |
| 元の id | L2-01 |

<a id="item-19"></a>

### 19. VST3 のつまみの名前や範囲が変わっても一覧が古いまま

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 小 |
| 規格の要求 (必須) | param の名前・既定値・段の数・flags が変わったと知らされたら (kParamTitlesChanged)、ホストは一覧の控えを捨てて getParameterInfo で聞き直す。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:143-147` 「The host invalidates all caches of parameter infos and asks the edit controller for the current infos.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Parameters+Automation/Index.html` 「The host rescans the ParameterInfos with getParameterInfo」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:1518-1524` 「if (param->updateParameterInfo()) flags \|= Vst::kParamTitlesChanged;」 |
| こちらの実装 | `daw_plugin_host/src/main.rs:1100-1107` このフラグだけなら何もせず戻る<br>`daw_plugin_host/src/editor_host.rs:316-318` 一覧を送り直す道はあり、CLAP と LV2 が使っている<br>`daw_plugin_host/src/vst3_params.rs:283-292` 基準値の表に無い param の変調は 0 を中心に計算する |
| 合っているか | 合っていない。VST3 の一覧は読み込みのときに 1 回送るだけ。CLAP の同じ知らせには応えているので、形式によって差がある。後から増えた param は基準値の表にも無い。 |
| どう確かめたか | 動かした。自作の VST3 で、名前を Before から After に、段の数を 0 から 3 に変えて restartComponent(20) を呼んだ → getParameterInfo は呼ばれず、daw_gui の一覧は最後まで Before のままだった。同じ仕掛けの CLAP では一覧が更新された。ユーザーのログを数え直すと、読み込みの途中より後に来た kParamTitlesChanged は 7 件 (1〜5 秒後が 4 件、それ以後が 3 件)。ログの近くにプラグイン名が無く、bus の数からの推測で VCV Rack 2 と Redux。 |
| 直さないと | プラグインの中で別の音色やモジュールを読み込むと名前が変わる物で、オートメーションのレーン・Par・変調の行に古い名前が出続け、どのつまみか分からない。値の送り先は id なので、音は狂わない。 |
| 起きるプラグイン | VCV Rack 2 と Redux の VST3 (ログからの推測)。Surge XT の VST3 も、マクロの名前が変われば JUCE の作りから知らせるはず (未確認)。 |
| 直し方 | RestartKind::Vst3 でこのフラグを見て emit_param_list を呼ぶ。基準値の表も、増えた param を含めて作り直す。1 行目の値の聞き直しと同じ所で行い、続けて来る知らせは 1 回にまとめる。 |
| 直した後の確かめ方 | 名前と段の数を変えて kParamTitlesChanged を出す見本の VST3 で、daw.pluginParamsJson の中身が新しくなるかを見る。 |
| 元の id | V2-12, V1-04 |

<a id="item-20"></a>

### 20. つまみの値が「2.3 kHz」「Saw」でなく生の数字で出る

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 / CLAP / LV2 ・ 直す手間 大 |
| 規格の要求 (推奨) | プラグインは値を文字にする口 (CLAP の value_to_text、VST3 の getParamStringByValue) や、選択肢の名前・単位・対数の目盛り (LV2 の scalePoint・units・logarithmic) を持ち、CLAP はホストが表示の前に必ずそれを使うよう求める。<br>`clap/include/clap/ext/params.h:274-277` 「The host should always use this to format parameter values before displaying it to the user.」<br>`clap/include/clap/ext/params.h:285-287` 「The host can use this to convert user input into a parameter value.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Parameters+Automation/Index.html` 「the host needs to know some details of the parameter's displayed GUI representation」<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:85-87` 「Parameter should be displayed as list in generic editor or automation editing.」<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:684-690` 「a user interface should provide a selector that allows the user to choose any of the scale point values by name」<br>`jalv/src/control.c:83` 「LilvScalePoints* sp = lilv_port_get_scale_points(plugin, port);」 |
| こちらの実装 | `common/src/protocol.rs:274-283` 段の数・単位・選択肢・対数・値の文字を運ぶ欄が無い<br>`daw_plugin_host/src/vst3_plugin.rs:950-1000` units と stepCount の数を捨てる。getParamStringByValue を呼ぶ所は無い<br>`daw_plugin_host/src/clap_plugin.rs:1239-1310` value_to_text / text_to_value を呼ぶ所は無い<br>`daw_plugin_host/src/lv2/ports.rs:176-206` 整数・切り替え・選択肢を「段で動く」1 つにまとめ、scalePoint・単位・対数は読まない<br>`daw_gui/src/view/track_inspector/device_panel/plugin_params.rs:59-63` Par は小数 3 桁、段のある param は 0 桁<br>`daw_gui/src/automation_value.rs:264-265` オートメーションの点とレーンの値も小数 3 桁・単位なし |
| 合っているか | 合っていない。3 形式とも値は生の数字のまま。特に VST3 の段のある param は範囲が 0〜1 なのに Par で小数 0 桁なので、3 段以上あっても 0 か 1 にしか見えない (送る値は丸めないので音は正しい)。LV2 の対数の param はレーンの縦の目盛りも直線。 |
| どう確かめたか | 一部は動かした。自作の CLAP の value_to_text と VST3 の getParamStringByValue は、読み込みから再生・停止まで一度も呼ばれなかった。自作の LV2 に付けた選択肢の名前 (LowPass / HighPass) も、運ぶ欄が無く届かない。表示の桁はコードを読んだだけ。実物の LSP の TTL には、選択肢の付いた整数の param が 3792 か所、対数が 16239 か所ある。 |
| 直さないと | オートメーションの点やレーンの値が「-6.0 dB」「Sine」ではなく 0.683 や 2.000 と出て、何の値か分からない。文字で打って入れることもできない。エディタの無い VST3 の Par では、波形の選択などがどの段でも 0 か 1 に見える。 |
| 起きるプラグイン | オートメーションの表示は、入っている外部プラグイン全部 (Surge XT、LSP、VCV Rack 2、Redux)。Par の表示は、いまエディタ無しと扱われている Surge XT / Surge XT Effects の VST3。 |
| 直し方 | 3 形式共通の口を 1 つ作る: 一覧に単位・段の数・対数を足し、段のある param は全段の文字を一覧と一緒に送る。連続の値は、見えている分だけプラグインに聞いて daw_gui が控える。入力した文字は text_to_value / getParamValueByString を通す。CLAP の rescan(TEXT) で控えを捨てる。 |
| 直した後の確かめ方 | value_to_text が「2.3 kHz」を返す見本の CLAP、段の数 3 の VST3、scalePoint の付いた LV2 で、Par とレーンの値の表示がその文字になり、段ごとに違う文字になるかを ui のテストで見る。 |
| 決めること | 段のある param は、選択肢の一覧から選ぶ形にするか、今の数値欄のまま文字だけ変えるか。オートメーションの点の表示も同じ文字にするか。LV2 の対数の param はレーンの縦の目盛りも対数にするか。 |
| 元の id | V1-07, C1-04, L1-08 |

<a id="item-21"></a>

### 21. Surge XT の LV2 でオートメーションも変調も使えない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 大 |
| 規格の要求 (任意) | patch:writable に挙がった値は、ホストが patch:Set で変え、patch:Get で今の値を聞ける。<br>`lv2/lv2/patch.lv2/patch.meta.ttl:42-49` 「it can be controlled by the host by sending a patch:Set message to the plugin instance」<br>`lv2/lv2/patch.lv2/patch.meta.ttl:285-289` 「This is used to list properties that can be changed」<br>`jalv/src/jalv.c:208-222` 「patch_writable = lilv_new_uri(world, LV2_PATCH__writable)」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_LV2.cpp:1316-1332` 「os << "\tpatch:" << header;」<br>`lv2/lv2/patch.lv2/patch.meta.ttl:286-290` 「used to list properties that can be changed, for example to allow user」<br>`jalv/src/jalv.c:204-215` 「LilvNode*         patch_writable = lilv_new_uri(world, LV2_PATCH__writable);」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_LV2PluginFormatImpl.h:3952` 「patchSetHelper.processPatchSet (event, PatchSetCallback { parameterValues });」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ports.rs:176-206` param は入力の制御ポートだけから作る。patch:writable を読む所は無い<br>`daw_plugin_host/src/lv2/audio.rs:464-478, 504-528` プラグインが出す patch:Set は UI へ回すだけで、値として読まない<br>`daw_plugin_host/src/lv2/audio.rs:504-528` プラグインが出す patch:Set は読まない (窓へ中継するだけ) |
| 合っているか | 合っていない。JUCE 製の LV2 は param を全部 patch:writable で出し、制御ポートは freeWheeling・enabled・latency の 3 つだけ。daw_01 はこの 3 つを param から外すので、一覧が 0 個になる。プラグインの窓で動かした値も patch:Set で流れるので、最後に触ったつまみにならない。 |
| どう確かめたか | 動かした。patch:writable を 1 つと制御ポートを 3 つ持つ自作の LV2 を読み込むと、一覧は制御ポートの 3 個だけだった。入っている Surge XT 1.4.0 の dsp.ttl を読むと、lv2:Parameter が 775 個 (Effects は 61 個)、入力の制御ポートは freeWheeling と enabled だけ。実物は読み込んでいない。 |
| 直さないと | Surge XT の LV2 版を挿すと、窓でつまみを動かして `A` を押してもレーンができず、変調・MIDI Learn・動きの記録もできない。音と設定の保存は動く。同じ物の CLAP 版では使える。 |
| 起きるプラグイン | Surge XT / Surge XT Effects の LV2 (JUCE 製の LV2 は全部同じ)。LSP はファイルの指定だけがこの形で、つまみは制御ポートなので使える。 |
| 直し方 | patch:writable の数値の property を param として並べ、値は制御用の atom ポートへ patch:Set で送り、プラグインの patch:Set と、読み込み後の patch:Get の返事で値を更新する。id は property の URI から決まる安定した値にし、次の行 (参照を symbol にする) と一緒に決める。 |
| 直した後の確かめ方 | patch:writable を持つ見本の LV2 で、一覧に出る・レーンの値が patch:Set で届く・プラグインの patch:Set で daw_gui の値が変わる、を見る。 |
| 決めること | 数値のつまみは今の Par パネルにそのまま出せる。ファイルを選ぶ値を出すなら、その見せ方を決める必要がある。 |
| 元の id | L1-04, L2-04 |

<a id="item-22"></a>

### 22. LV2 の更新でポートの順が変わると別のつまみが動く

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 中 |
| 規格の要求 (必須) | 曲やプリセットに保存するポートの参照は symbol で行う。index は同じ URI でも binary の間で変わりうる。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:179-184` 「persistent references to ports (for example in presets or save files) MUST use the symbol」<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:293-295` 「Anything that depends on a specific version of a plugin (including referencing ports by index) MUST refer to the plugin by both URI and version.」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ports.rs:10, 195` param の id はポートの index (コメントは「TTL が定める安定な番号」としている)<br>`common/src/model/automation.rs:30-34, common/src/model/midi_bind.rs:87-95` オートメーション・変調・MIDI Learn の行き先は、この数字で曲に保存される<br>`daw_plugin_host/src/lv2/scan.rs:56` プラグインの版は空文字で、版も控えていない |
| 合っているか | 合っていない。つまみの値そのものは lilv の state に symbol で入るので正しく戻る。曲の側の参照 (レーン・変調・MIDI Learn) だけが index。 |
| どう確かめたか | 動かした。URI が同じで alpha と beta のポートの順だけが違う 2 つの LV2 を作り、同じ曲 (alpha のレーン、値 7) を開いた → 一方では alpha に 7、もう一方では beta に 7 が届いた。手元に両方ある LSP 1.2.37 と 1.2.38 の TTL 198 個を比べると、ポートが増えたのは mixer の 6 個だけで、すでにある param の index がずれた物は無かった。 |
| 直さないと | プラグインを更新してポートの並びが変わると、曲を開いたときにレーン・変調・MIDI Learn が知らせも無く別のつまみに当たり、音が変わる。 |
| 起きるプラグイン | LV2 で制御ポートを使う物 (いまは LSP)。LSP の直近の更新では起きない。 |
| 直し方 | 曲に symbol も控え、読み込みのときに今の index へ引き直す。symbol の無い古い曲は今の index で読み、次に保存するとき symbol を足す。前の行 (patch:writable) の param の id と一緒に決める。 |
| 直した後の確かめ方 | 上と同じ 2 つの LV2 で、同じ曲のレーンの行き先がどちらでも alpha になることを見る。 |
| 元の id | L1-07 |

<a id="item-23"></a>

### 23. 6/8 など分母が 4 でない拍子で、プラグインに伝える小節の頭がずれる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 / CLAP / LV2 ・ 直す手間 小 |
| 規格の要求 (必須) | 今の小節の頭の位置と小節番号を渡す。VST3 の barPositionMusic と CLAP の bar_start は四分音符で数える。LV2 の barBeat は beatUnit の音符で数えた小節の中の位置 (0 から beatsPerBar まで)。<br>`vst3_pluginterfaces/vst/ivstprocesscontext.h:130` 「last bar start position, in quarter notes」<br>`clap/include/clap/events.h:297-298` 「start pos of the current bar / bar at song pos 0 has the number 0」<br>`clap-validator/src/plugin/process/transport.rs:91-92` 「let beats_per_bar = tsig_num as f64 * 4.0 / tsig_denom as f64;」<br>`lv2/lv2/time.lv2/time.ttl:48` 「The beat number within the bar, from 0 to time:beatsPerBar.」<br>`lv2/lv2/time.lv2/time.meta.ttl:57-59` 「Beat unit, the note value that counts as one beat.」 |
| こちらの実装 | `daw_plugin_host/src/process_scaffold.rs:174-175` 小節番号 = 拍 ÷ 分子、小節の頭 = 番号 × 分子。分母を見ない。3 形式ともこの値を使う<br>`daw_plugin_host/src/vst3_plugin.rs:269` barPositionMusic に入れる<br>`daw_plugin_host/src/clap_plugin.rs:1571` bar_start / bar_number に入れる<br>`daw_plugin_host/src/lv2/time.rs:116-125` beatUnit は分母、beatsPerBar は分子なのに、beat と barBeat は四分音符の数のまま<br>`common/src/note_value.rs:81-85` 正しい計算 beats_per_bar (分子 × 4 ÷ 分母) は既にある |
| 合っているか | 合っていない。曲の拍は四分音符が単位なので、6/8 の 1 小節は 3 拍。ところが 6 拍と数える。7/8 は 3.5 拍を 7 拍、2/2 は 4 拍を 2 拍と数える。分母が 4 の拍子は正しい。LV2 はさらに、八分音符を 1 拍と名乗りながら四分音符の数を渡す。 |
| どう確かめたか | 動かした。渡された値を記録する自作の VST3 / CLAP / LV2 を 6/8 の曲に挿して再生。VST3 は拍 6.016 で初めて barPos=6.0 になり、拍 3 では変わらなかった。CLAP も拍 6.016 で bar_start=6.0・bar_number=1。LV2 は beatUnit=8・beatsPerBar=6・bpm=120 を確認した (LV2 で曲の途中から再生したときの barBeat は、コードを読んだだけ)。 |
| 直さないと | 6/8・7/8・2/2 の曲で、小節の頭に合わせて動くプラグイン (ステップシーケンサー、アルペジオ、拍同期の LFO やゲート) が、小節の途中を頭として動く。 |
| 起きるプラグイン | 形式を問わず、小節の頭を見るプラグインすべて。入っているプラグインのどれが小節の頭を見るかは確かめていない。JUCE 製の LV2 は小節の頭も拍の位置もプラグインへ渡さない作り (juce_audio_plugin_client_LV2.cpp:395-436) なので、Surge XT の LV2 で変わるのは小節番号だけ。 |
| 直し方 | derive の小節の長さを common::note_value::beats_per_bar で出す (CLAP と VST3 はこれで直る)。LV2 は beat と barBeat に 分母 ÷ 4 を掛ける。 |
| 直した後の確かめ方 | TransportBlock::derive の単体テスト: 6/8・拍 3.0 で小節番号 1・小節の頭 3.0。7/8 と 2/2 も。LV2 は write_position の barBeat も見る。 |
| 決めること | LV2 の beatsPerMinute を、四分音符の速さのまま渡すか、分母の音符の速さに直すか。規格の文面は後者とも読めるが、Ardour はテンポの音符 (ふつう四分) の速さを渡し (libs/ardour/lv2_plugin.cc:2997)、JUCE と LSP は受けた値をそのまま曲のテンポとして使う。四分音符のままを勧める。 |
| 元の id | V2-16, C2-05, L1-09 |

<a id="item-24"></a>

### 24. テンポが変わる曲で、プラグインに渡す時刻が前後に跳ぶ

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 / CLAP / LV2 ・ 直す手間 中 |
| 規格の要求 (必須) | projectTimeSamples は曲の中の時刻をサンプルで表す。CLAP の song_pos_seconds と LV2 の time:frame も同じ意味の時刻。<br>`vst3_pluginterfaces/vst/ivstprocesscontext.h:124` 「project time in samples (always valid)」<br>`clap/include/clap/events.h:286` 「position in seconds」<br>`lv2/lv2/time.lv2/time.ttl:102` 「A time stamp in audio frames.」<br>`vst3_public_sdk/samples/vst/hostchecker/source/logevents.h:80` 「Discontinuity in projectTimeSamples detected during playback or pause.」<br>`clap/include/clap/events.h:289-290` 「tempo increment for each sample and until the next time info event」<br>`lv2/lv2/time.lv2/time.meta.ttl:33-34` 「A position is both」 |
| こちらの実装 | `daw_plugin_host/src/process_scaffold.rs:171-172` 時刻 = 拍 × 60 ÷ 今のテンポ<br>`daw_audio/src/graph/execute.rs:106,112` 拍はテンポの変化を積み上げた正しい値、テンポはその瞬間の値<br>`daw_gui/src/handler/sync.rs:207,663-692` ARA の区間の位置は 拍 × 60 ÷ 曲の基本テンポ<br>`daw_plugin_host/src/ara/session.rs:397-398` ARA に伝えるテンポも 1 つだけ<br>`daw_plugin_host/src/process_scaffold.rs:171` pos_seconds = 拍 × 60 / 今の bpm。途中のテンポ変化を積分しない<br>`daw_plugin_host/src/clap_plugin.rs:1566` tempo_inc は常に 0 |
| 合っているか | 合っていない。曲の頭からずっと今のテンポだったかのような時刻になる。テンポが変わった所で時刻が跳び、なめらかに変わる間は、テンポが上がれば時刻が後ろへ戻る。VST3 だけでなく CLAP と LV2 も同じ。 |
| どう確かめたか | 動かした。120 → 60 BPM に切り替え、その後なめらかに上げる曲を、値を記録する自作の 3 形式で再生。切り替えで時刻が 96000 サンプル (2 秒) 先へ跳び、上がっていく間は 1 回の処理 (1024 サンプル) ごとに、来るはずの時刻より約 1500 サンプル手前になった (時刻が逆に進む)。3 形式で同じ値。ARA の区間とのずれは読んだだけ。 |
| 直さないと | テンポのオートメーションがある曲で、時刻を見るプラグイン (時刻の表示、時刻に合わせた LFO、跳びを見て音を切る物) が乱れる。ARA のプラグインは、その場のテンポが曲の基本テンポと違う間、違う位置を鳴らすか無音になる。拍の位置を見るプラグインと、テンポが一定の曲では起きない。 |
| 起きるプラグイン | JUCE 製はこの値をそのまま getTimeInSamples / getTimeInSeconds に出す (juce_audio_plugin_client_VST3.cpp の getPosition)。入っているプラグインのどれがそれを使うかは確かめていない。 |
| 直し方 | 時刻を今のテンポから逆算せず、エンジンがテンポの変化を積み上げて出した時刻 (書き出しが使う beats_to_samples と同じ式) を ProcessData に載せて渡す。ランチャーのセルを鳴らす行は曲の時刻と別の時間軸なので、セルの頭からの時刻を別に決める。ARA の区間とテンポの列も同じ式にする。 |
| 直した後の確かめ方 | テンポのレーンのある曲を headless で再生し、1 回ごとの時刻の増え方が処理した長さと合うか見る。ARA は、テンポが変わった後の区間の開始と、渡す時刻が同じ式かを単体テストで見る。 |
| 元の id | V2-17, C2-13, L1-27 |

<a id="item-25"></a>

### 25. 書き出し中であることが、VST3 の準備の段階では伝わらない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 小 |
| 規格の要求 (必須) | kRealtime と kOffline を切り替えるときは、setupProcessing を呼んで知らせる。process() の processMode はそれと同じにする。<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:142-143` 「requires that the host calls IAudioProcessor::setupProcessing in order to inform the plug-in about this mode change.」<br>`vst3_public_sdk/samples/vst/hostchecker/source/processsetupcheck.cpp:36-44` 「if (data.processMode != mSetup.processMode)」<br>`vst3_public_sdk/samples/vst/hostchecker/source/logevents.h:77` 「Process mode does not match the one in ProcessSetup.」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:3655` 「setNonRealtime (newSetup.processMode == Vst::kOffline);」<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:140` 「Switching between kRealtime (or kPrefetch) and kOffline requires that the host calls」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:1274-1279` setupProcessing はいつも kRealtime<br>`daw_plugin_host/src/vst3_plugin.rs:296-300` 書き出し中は process() の値だけ kOffline<br>`daw_gui/src/handler/export.rs:271-297` 曲の書き出しとラウドネス解析: Offline にしてからプラグインを動かし直す<br>`daw_gui/src/handler/bounce.rs:241-260` Bounce と Glue: 同じ順で、焼くプラグインだけ動かし直す<br>`daw_gui/src/handler/ipc.rs:53-55` 終わりは Realtime に戻すだけで、動かし直さない<br>`daw_plugin_host/src/vst3_plugin.rs:1274` setupProcessing はいつも kRealtime<br>`daw_plugin_host/src/vst3_plugin.rs:296` 書き出しでは process の側だけ kOffline |
| 合っているか | 合っていない。書き出しの前に setupProcessing を呼び直す機会はあるのに、中身が kRealtime のまま。JUCE 製は process() のたびにも切り替えるので処理中は気付くが、準備 (prepareToPlay) は実時間のつもりで走る。 |
| どう確かめたか | 動かした。値を記録する自作の VST3 を挿して Bounce。setupProcessing は最初も Bounce 前の動かし直しも mode=0 (実時間)、描いている間の process() は mode=2 (offline) で、食い違いが記録に残った。終わりは process() だけ mode=0 に戻り、setupProcessing は呼ばれない。曲全体の書き出しは同じ部品を使うことを読んで確かめただけ。CLAP は render.set(1) → 動かし直し → render.set(0) が届き、正しい。 |
| 直さないと | 準備のときの値で、オーバーサンプリングの倍率やディスクの読み方を決める VST3 は、書き出しでも普段の品質のまま描く。ディスクから読む音源で音が抜けうるというのは推測で、確かめていない。 |
| 起きるプラグイン | 入っているものでは起きる物を確かめられていない (Surge XT は JUCE 製で、処理中は offline と分かる)。SDK の AudioEffect を使い、processSetup.processMode だけを見る VST3 で起きる。 |
| 直し方 | activate で今の offline の印を見て processMode を決める。同時に、Realtime へ戻した後も同じプラグインを動かし直す。戻りを直さないと、書き出しの後の再生で setupProcessing だけ kOffline が残り、今より悪くなる。 |
| 直した後の確かめ方 | setupProcessing と process() の processMode を記録する小さな VST3 で Bounce を走らせ、描く間は両方 kOffline、終わった後の再生では両方 kRealtime になるか見る。 |
| 元の id | V2-04, V1-34, H1-18 |

<a id="item-26"></a>

### 26. VST3 の MIDI エフェクトが出した和音が、後ろの音源で 1 音につぶれる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 / CLAP ・ 直す手間 小 |
| 規格の要求 (必須) | noteId は、番号が無いときは -1。<br>`vst3_pluginterfaces/vst/ivstevents.h:50` 「note identifier (if not available then -1)」<br>`vst3_pluginterfaces/vst/ivstevents.h:62` 「associated noteOn identifier (if not available then -1)」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_VST3Common.h:1310,1322` 「e.noteOn.noteId = -1;」<br>`vst3_public_sdk/samples/vst/common/voiceprocessor.h:185-204,249-251` 「if (voices[i].getNoteId () == noteId) return &voices[i];」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:1833-1834,1845` プラグインが出したノートの -1 を 0 に変える<br>`common/src/process_data.rs:18-22` 「番号なし」は NOTE_ID_NONE で、0 は有効な番号と決めてある<br>`daw_plugin_host/src/clap_plugin.rs:1414-1415,1434-1435` CLAP の側は NOTE_ID_NONE にしている<br>`daw_audio/src/graph/program.rs:1078-1088` 受けた番号のまま次のプラグインへ渡す |
| 合っているか | 合っていない。JUCE 製の VST3 が出すノートは全部 -1 なので、次のプラグインには全部「0 番のノート」として届く。後ろが CLAP でも同じ。CLAP で直してあるのと同じ誤りが VST3 にだけ残っている。 |
| どう確かめたか | 動かした。JUCE と同じく -1 で 3 和音を出す自作の VST3 の後ろに、SDK の VoiceProcessor と同じ決まりで声を割り当てる自作の音源を置いた。3 音とも番号 0 で届き、鳴る声は 1 つだけ。最初の 1 音を離すと全部止まった。後ろを CLAP にしても、note_id=0 が 3 つ届いた。 |
| 直さないと | JUCE 製のアルペジオや和音のプラグインの後ろに、番号で声を分ける音源を置くと、和音が 1 音になり、1 つ離すと全部止まる。 |
| 起きるプラグイン | 入っているものでは起きない見込み。Surge XT は JUCE 製で、VST3 のノートを MIDI に直して鍵の番号で扱う。VCV Rack 2 がノートを出すとき何番を付けるかは確かめていない。 |
| 直し方 | u32::try_from(note.noteId).unwrap_or(NOTE_ID_NONE) にする (CLAP の側と同じ)。note-on と note-off の 2 か所。 |
| 直した後の確かめ方 | decode_event に noteId -1 の note-on と note-off を入れ、NOTE_ID_NONE になるかの単体テスト。 |
| 元の id | V2-05 |

<a id="item-27"></a>

### 27. 途中で出力やバスの数が変わっても古い数のまま渡す

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 / CLAP ・ 直す手間 中 |
| 規格の要求 (必須) | バスの構成が変わったら、ホストはプラグインを止め、構成を聞き直し、つなぎ方を合わせてから動かし直す (VST3 の kIoChanged、CLAP の rescan)。process に渡すバスの数と ch 数は、いつも今の構成と同じでなければならない。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:123-128` 「asks the plug-in for its wanted new bus configurations, adapts its processing graph and reactivate the plug-in.」<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:188-189` 「The number of channels (numChannels) must always match the current bus arrangement.」<br>`clap/include/clap/process.h:47-49` 「they must have the same count as specified by clap_plugin_audio_ports->count()」<br>`clap/include/clap/ext/audio-ports.h:14` 「only allowed to change its ports configuration while it is deactivated」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:630-633` バスの数と ch 数は読み込みのときに 1 回だけ数える<br>`daw_plugin_host/src/clap_plugin.rs:537-540` CLAP も init の直後の 1 回だけ<br>`daw_plugin_host/src/vst3_plugin.rs:367-378, daw_plugin_host/src/clap_plugin.rs:359-371` 動かし直すときも、その古い数で buffer を作る<br>`daw_plugin_host/src/main.rs:1100-1165` kIoChanged と request_restart では止めて動かし直すが、その後に送るのは遅れの値だけ<br>`daw_plugin_host/src/main.rs:827, 912-914` 設定の復元は数えた後。daw_gui へ伝える口の数も読み込みのときの値<br>`daw_plugin_host/src/clap_host.rs:156-192` ホスト側の clap.audio-ports / clap.note-ports が無い |
| 合っているか | 合っていない。VST3 では setBusArrangements と activateBus は新しい数で呼ぶのに、process に渡すのは古い数。全部のバスを「使う」と伝えておいて一部しか渡さない形になる。CLAP も同じで、count() と違う数を渡す。数えるのは設定の復元より前なので、保存した設定で出力の数が変わるプラグインは、曲を開いた直後から食い違う (この部分は読んだだけ)。 |
| どう確かめたか | 動かした: (VST3) 再生中に kIoChanged を出し、止まった間に出力を 1 本から 3 本に増やす自作のプラグインで、setBusArrangements は 3 本で来たのに process の numOutputs は 1 のままだった。JUCE と同じ検査 (使うと言われたバスが足りなければ無音) を入れてあるので、その後のピークは 0。(CLAP) request_restart の後の deactivate で 1 本から 3 本に増やすと、process の audio_outputs_count は 1、自分の count() は 3。host の clap.audio-ports と clap.note-ports は NULL だった。 |
| 直さないと | 出力の数やサイドチェインの有無を窓の中で切り替えるマルチ出力の音源などで、増やした出力が DAW に出てこない。プラグインの作りによっては全体が無音になる。渡された数を確かめずに自分の数だけ書くプラグインなら、配列の外を触って daw_plugin_host ごと落ちる恐れがある (推測。確かめていない)。 |
| 起きるプラグイン | 入っているもので起きると分かった物は無い。Surge XT (JUCE) と LSP は出力の数を途中で変えない。VCV Rack と Redux は中を見られないので不明。 |
| 直し方 | 数えるのを activate の中 (VST3 は setBusArrangements の直後) に移し、毎回数え直して buffer を作る。数が変わったら、口の数を daw_gui と daw_audio へ送り直す。CLAP はホスト側の clap.audio-ports / clap.note-ports を出し、rescan を受ける。 |
| 直した後の確かめ方 | 途中で出力を 1 本から 3 本に増やす小さな VST3 と CLAP で、process が受けた数・ch 数が自分の申告と同じになり、daw_gui のパラアウトの口も増えることを見る。設定の復元で数が変わる版も試す。 |
| 決めること | 出力の数が減って、配線済みのパラアウトやサイドチェインの行き先が無くなったとき、配線を消すか、残しておいて戻ったら復活させるか。 |
| 元の id | V1-06, V2-01, C2-08 |

<a id="item-28"></a>

### 28. モノラルのエフェクトをステレオの音に挿すと右の音が消える

**作らない** (2026-12-29 にユーザーが決定。モノラルのトラックが無いため)。

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP / LV2 / VST3 ・ 直す手間 小 |
| 規格の要求 (任意) | port は ch 数と種類を申告する。ch 数の違う音をホストがどう混ぜるかは、規格に書かれていない。<br>`clap/include/clap/ext/audio-ports.h:49-59` 「uint32_t channel_count; ... const char *port_type;」<br>`clap/include/clap/ext/audio-ports-config.h:12-14` 「the host may scan the list of configurations and eventually select one」<br>`clap/include/clap/ext/configurable-audio-ports.h:9-10` 「lets the host configure the plugin's input and output audio ports」<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:190-192` 「Ports of this type are connected to a buffer of `float` audio samples」 |
| こちらの実装 | `daw_plugin_host/src/process_scaffold.rs:48-62` 入力は ch 番号どおりに写すので、1ch の入力には左だけが行く<br>`daw_plugin_host/src/process_server.rs:1070-1079` 出力が 1ch なら左右へ同じ音を出し、元の音と置き換える<br>`daw_plugin_host/src/process_scaffold.rs:48-61` 1 本目の入力には左だけを渡す<br>`daw_plugin_host/src/process_scaffold.rs:48-61` 1ch の入力には ch 0 (左) だけを写す<br>`daw_plugin_host/src/process_server.rs:1070-1080` 2 本目の出力が無ければ 1 本目を右にも出す |
| 合っているか | 合っていない。規格違反ではない。右の音はどこにも使われずに捨てられ、左の音が両側から出る。画面には何も出ない。3 形式とも同じ所を通る。 |
| どう確かめたか | 動かした: 入力をそのまま出す自作のモノラルのエフェクト (CLAP と LV2) に、右だけ 0.5 の音を通して書き出すと左右とも 0.0。左だけ 0.5 なら左右とも 0.5。エフェクト無しなら右は 0.5 のまま。VST3 は同じ関数を通ることを読んだだけ。 |
| 直さないと | ステレオのトラックにモノラル版のエフェクトを挿すと、右に振ってある音が黙って消え、広がりも無くなる。 |
| 起きるプラグイン | LSP のモノラル版。CLAP は 63 本 (別の担当の数)、LV2 は 1 入力 1 出力の物が 54 本 (TTL で数えた)。Surge XT は起きない。 |
| 直し方 | 決めた混ぜ方を、入力を写す共通の 1 か所に入れる。 |
| 直した後の確かめ方 | 入力をそのまま出すモノラルの小さな CLAP / LV2 に、右だけの音を通して書き出し、決めた混ぜ方どおりの大きさになるかを見る。 |
| 決めること | モノラルのエフェクトをステレオのトラックに挿したとき、(1) 左右を混ぜて (L+R)/2 を渡す、(2) 左右に 1 つずつ動かす (負荷は 2 倍で、つまみは共通)、(3) 今のまま左だけを渡して画面に印を出す、のどれにするか。 |
| 元の id | C2-10, L1-32 |

<a id="item-29"></a>

### 29. JUCE 製 LV2 のサイドチェイン入力がつなげず無音になる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 小 |
| 規格の要求 (推奨) | pg:mainInput のグループが主な入力で、ほかの入力グループは主な入力ではない。副入力は lv2:isSideChain か pg:sideChainOf で示せる。<br>`lv2/lv2/port-groups.lv2/port-groups.meta.ttl:69-71` 「this group should be considered the "main" input」<br>`lv2/lv2/port-groups.lv2/port-groups.meta.ttl:37-40` 「this port or group should be considered a "side chain" of some other port or group」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_LV2.cpp:1310-1313, 1376` 「const auto kind = isInput ? "mainInput" : "mainOutput";」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ports.rs:110-115` 音声入力を isSideChain の有無だけで分ける。グループは読まない<br>`daw_plugin_host/src/process_scaffold.rs:48-62` 主な入力の 3ch 目から後は無音で埋める<br>`daw_plugin_host/src/lv2/plugin.rs:567-569` サイドチェインの口の数も isSideChain のポートの有無だけで決める |
| 合っているか | 合っていない。JUCE の LV2 の書き出しは isSideChain も sideChainOf も書かず、グループと mainInput だけで分ける。このホストでは 2 つ目のグループが主な入力の 3・4ch 目になり、いつも無音。画面にサイドチェインの口も出ない。 |
| どう確かめたか | 動かした: 自作の LV2 で、入力 4 本を JUCE と同じグループだけの書き方にすると、読み込みの記録は audio_in=4 side_chain=0 で、3・4 本目に届いた音のピークは 0。同じ構成に isSideChain を付けると audio_in=2 side_chain=2 になった。実物の TTL を読んだ: Surge XT Effects 1.4.0 は入力 4 本で、input_group_2 が「Sidechain」、mainInput は input_group_1、isSideChain は無い。LSP は sideChainOf 44 か所のポートすべてに isSideChain が付いていて、正しく分かれる。 |
| 直さないと | Surge XT Effects の LV2 版で、サイドチェインの入力先が画面に出ない。別のトラックの声で変調する Vocoder など、サイドチェインを使う効果が使えない。 |
| 起きるプラグイン | Surge XT Effects の LV2 版。CLAP 版と VST3 版は別のバスとして読むので起きない (読んだだけ)。 |
| 直し方 | ports.rs で pg:group と pg:mainInput / pg:sideChainOf を読み、mainInput 以外の入力グループと sideChainOf の付いた物を副入力に回す。mainInput の指定が無いプラグインは今のまま。L1-06 の出力側と一緒に直す。 |
| 直した後の確かめ方 | グループだけでサイドチェインを分けた小さな LV2 で、サイドチェインの口が 1 つ出て、つないだトラックの音が 3・4 本目に届くことを見る。 |
| 元の id | L1-05 |

<a id="item-30"></a>

### 30. LV2 では 3 本目以降の出力を別のトラックへ出せない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 中 |
| 規格の要求 (任意) | 音声出力は何本あってもよく、グループと pg:mainOutput で主な出力が分かる。ホストが残りを配線しなければならないとは書かれていない。<br>`lv2/lv2/port-groups.lv2/port-groups.meta.ttl:78-79` 「Indicates that this group should be considered the "main" output.」<br>`lv2/lv2/port-groups.lv2/port-groups.meta.ttl:19-20` 「two audio ports in a group may form a stereo stream」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ports.rs:115` 音声出力は全部 main_out に入れる<br>`daw_plugin_host/src/process_server.rs:1069-1092` 主な出力として読むのは 0 と 1 だけ。残りは aux_output_buffer で読む作り<br>`daw_plugin_host/src/lv2/audio.rs:567-573` LV2 は aux_output_buffer を実装していないので、口の数は 0 のまま |
| 合っているか | 一部合っていない。パラアウトは CLAP と VST3 にはあり、LV2 にだけ無い。3 本目以降は計算されるが、読まれずに捨てられる。 |
| どう確かめたか | 動かした: 出力 6 本に 0.1〜0.6 を出す自作の LV2 を書き出すと、DAW に出たのは 1・2 本目 (0.1 と 0.2) だけ。実物の TTL で数えると、出力が 3 本以上あるのは LSP 14 本と Surge XT の計 15 本。LSP のサンプラーのソース (GitHub) では、直接出力へ書いた音は主な出力にも必ず混ぜている。 |
| 直さないと | LSP の multisampler_*_do で太鼓ごとに別のトラックへ分けることや、Surge XT の Scene A / B を別に取り出すことが LV2 版ではできない。LSP の音は主な出力に混ざって聞こえるので、消えはしない。crossover の帯域ごとの出力も取り出せない。 |
| 起きるプラグイン | Surge XT の LV2 版と、LSP の LV2 版 14 本 (multisampler の _do、crossover、spectrum_analyzer、oscilloscope、noise_generator_x4)。CLAP 版なら使える。 |
| 直し方 | main_out をグループごと (無ければ 2 本ずつ) に分け、aux_output_buffer と口の数を実装する。L1-05 と同じ所で読む。口の数の上限は主な出力を入れて 16 (MAX_AUX_OUT) なので、_x24_do と _x48_do は CLAP 版でも後ろの方が捨てられる。 |
| 直した後の確かめ方 | 出力 6 本の小さな LV2 で、パラアウトの口が出て、3・4 本目をつないだ子トラックに 0.3 と 0.4 が届くことを見る。 |
| 元の id | L1-06 |

<a id="item-31"></a>

### 31. ピッチベンド・モジュレーション・ペダルが音源に届かない

| 項目 | 内容 |
|---|---|
| 決定 | しばらく作らない (2026-12-29 にユーザーが決定。対応する機器を持っていないため。手に入れたら見直す) |
| 優先度・形式 | 中 ・ VST3 / CLAP / LV2 ・ 直す手間 大 |
| 規格の要求 (推奨) | VST3 では、CC・ピッチベンド・チャンネルの圧力を IMidiMapping (3.8.0 からは IMidiMapping2 を先に) の対応表で param の変化に直して渡し、鍵ごとの圧力は PolyPressureEvent で渡す。CLAP と LV2 では MIDI のまま渡せる。<br>`vst3_dev_portal_pages/pages/FAQ/Communication.html` 「The host will transform incoming MIDI controller data using this interface and transmit them as a normal parameter changes.」<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:659-677` 「Gets an (preferred) associated ParamID for a given Input Event Bus index, channel and MIDI Controller.」<br>`vst3_pluginterfaces/vst/ivstmidimapping2.h:123-124` 「first queries for the Vst::IMidiMapping2 interface and uses the old Vst::IMidiMapping interface as a fallback」<br>`vst3_public_sdk/samples/vst-hosting/audiohost/source/media/audioclient.cpp:380-409` 「return midiCCMapping[port][channel][data1];」<br>`clap/include/clap/events.h:57-63` 「NOTE_CHOKE is meant to choke the voice(s) … the user double-clicks the DAW's stop button」<br>`clap/include/clap/events.h:96-98` 「Represents a note expression.」<br>`lv2/lv2/midi.lv2/midi.meta.ttl:37-46` 「Note On messages with velocity 0 are not allowed」<br>`lv2/lv2/midi.lv2/midi.meta.ttl:56-57` 「the writer is responsible for writing valid」 |
| こちらの実装 | `daw_gui/src/midi/dispatch.rs:39-103` MIDI キーボードから受けるのはノートと CC だけ。ピッチベンド・圧力・音色の切り替えは捨てる<br>`daw_gui/src/handler/midi.rs:225-262` CC は DAW のつまみの割り当て (MIDI Learn) とランチャーにだけ使う<br>`daw_gui/src/midi_import.rs:478` MIDI ファイルの CC などは数えて捨てる<br>`daw_plugin_host/src/vst3_plugin.rs:1760-1819, daw_plugin_host/src/clap_plugin.rs:1640-1667, daw_plugin_host/src/lv2/audio.rs:481-502` どの形式でも、送る演奏の情報はノートの on / off だけ<br>`docs/plan_b4_midi.md:39` IMidiMapping は「別フェーズ」として作っていない<br>`daw_plugin_host/src/clap_plugin.rs:1640-1667` 送るノートの種類は ON と OFF だけ<br>`daw_gui/src/midi_import.rs:191` DAW のモデルに CC / pitch bend の受け皿が無い<br>`daw_plugin_host/src/lv2/audio.rs:481-502` note on / off だけを ch 1 で送る。velocity は 1 以上<br>`daw_plugin_host/src/lv2/audio.rs:504-528` 出力も note だけを受け取る<br>`daw_plugin_host/src/lv2/ports.rs:117-122` MIDI の入出力は最初の 1 ポートだけを使う<br>`daw_gui/src/midi/dispatch.rs:38-116` note と CC だけを扱い、CC は MIDI Learn へ。ほかの種類は捨てる |
| 合っているか | 合っていない。形式ごとの不具合ではなく、DAW 全体に CC やピッチベンドを持つ所も運ぶ道も無い。IMidiMapping を聞く所も、割り当てが変わった知らせ (kMidiCCAssignmentChanged) を受ける所も無い。 |
| どう確かめたか | 読んだだけ。入口 (キーボードと MIDI ファイル)、プロセスの間で運ぶ event の種類、3 形式の送り口を全部読み、どこにも道が無いことを確かめた。JUCE の VST3 は、対応表の param を受けると CC・ピッチベンドに戻してプラグインへ渡す作りで、送れば効くはず。 |
| 直さないと | MIDI キーボードで弾くとき、ピッチベンド・モジュレーションホイール・サステインペダル・アフタータッチが音源に効かず、録音もされない。MIDI ファイルに入っている分も鳴り方に出ない。 |
| 起きるプラグイン | 入っている音源すべて (Surge XT、Redux、VCV Rack 2、LSP のサンプラー)。 |
| 直し方 | 先に、CC などを曲のどこに持ち、プロセスの間をどう運ぶかを決める。その上で VST3 は IMidiMapping2、無ければ IMidiMapping の表を読み込みのときと kMidiCCAssignmentChanged で作って param に直す。CLAP は clap_event_midi、LV2 は MIDI の atom で渡す。CLAP は C2-01 の書き方の申告を見てから送る。 |
| 直した後の確かめ方 | 機能ができた後、CC1 を param 7 に割り当てた小さな VST3 で、CC1 を入れると param 7 の変化が届くことを見る。CLAP と LV2 では clap_event_midi / midi:MidiEvent で同じ値が届くことを見る。 |
| 決めること | CC・ピッチベンドを曲の中でどう持つか (クリップの中の線にするか、既存のオートメーションのレーンに載せるか)。最初は弾いたときに音源へ届くだけにして、録音と編集は後にするか。MIDI Learn に割り当てた CC も音源へ流すか。 |
| 元の id | V2-22, V1-11, C2-22, L1-25 |

<a id="item-32"></a>

### 32. JUCE の VST3 で大きさを続けて変えると中身が置いていかれる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 小 |
| 規格の要求 (必須) | resizeView を受けたホストは、窓を直した後、同じ呼び出しの中で onSize を呼ぶ。プラグインは onSize が来たときだけ自分の窓を直す。<br>`vst3_pluginterfaces/gui/iplugview.h:212-213` 「Afterwards the host has to call IPlugView::onSize ().」<br>`vst3_pluginterfaces/gui/iplugview.h:120` 「if newSize is different from the current size: IPlugView::onSize (newSize)」<br>`vst3_pluginterfaces/gui/iplugview.h:123` 「Please only resize the platform representation of the view when IPlugView::onSize () is called.」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:2126` 「lastReportedSize = *size = lastReportedSize.value_or (...)」 |
| こちらの実装 | `daw_plugin_host/src/editor_window.rs:721-723` 窓を直した後、view の getSize が新しい大きさを返すと onSize を呼ばない<br>`daw_plugin_host/src/editor_window.rs:713-715` 入れ物がもうその大きさなら何もしない |
| 合っているか | 合っていない。規格の「違えば呼ぶ」は、変える前の大きさとの比較。こちらは窓を直した後に getSize を聞き直して比べる。JUCE の getSize は、前の onSize の後に聞かれていないと新しい大きさを返すので、1 回おきに「もう合っている」と見て onSize を省く。JUCE は自分の X の窓を onSize でしか直さない。 |
| どう確かめたか | 動かした。JUCE 9.0.7 製の自作 VST3 (エディタの中から setSize を 6 回続ける) を本物の --editor-selftest で私設の sway の中に開き、X の窓の大きさを測った。1・3・5 回目は onSize の記録が無く、容れ物 730x455 に対し子の窓が 640x400 (広げたとき)、容れ物 640x400 に対し 821x512 (縮めたとき) のまま。2・4・6 回目は合った。 |
| 直さないと | エディタの中で画面の拡大率などを続けて変えると、1 回おきに、窓だけ新しい大きさになり、中身は前の大きさのまま残る。縮めると右と下が切れ、広げると右と下に余白が出る。もう 1 回変えるか窓の枠を引くと合う。 |
| 起きるプラグイン | Surge XT / Surge XT Effects の VST3 版 (拡大率の変更)。今は V1-01 でエディタが開けないので隠れている。 |
| 直し方 | 窓を実際に直したら getSize の答えによらず onSize を呼ぶ。再入を断る印は今のまま。省くかどうかを決めるなら、変える前の大きさと比べる。 |
| 直した後の確かめ方 | getSize が「新しい大きさ」を返す作りの小さな VST3 で resizeView を続けて 2 回呼び、毎回 onSize が来ることを見る (editor_window のテスト)。 |
| 元の id | V3-03 |

<a id="item-33"></a>

### 33. 固まったプラグインにもタイマーを配り、全体が巻き添えで止まる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP / VST3 ・ 直す手間 中 |
| 規格の要求 (参照実装の作法) | on_timer / on_fd は main thread で呼ばれる。process() から戻らないプラグインの扱いは規格に無い。手放したプラグインのコードには入らない、というこちらの決まりが CLAP で守られていない。<br>`clap/include/clap/ext/timer-support.h:12-13` 「void(CLAP_ABI *on_timer)(const clap_plugin_t *plugin, clap_id timer_id);」<br>`clap/include/clap/ext/posix-fd-support.h:24-30` 「This callback is "level-triggered".」<br>`daw_plugin_host/src/run_loop.rs:237-238` 「配り続けると、固まったスレッドが握るロックを plugin-main が待ちうる」 |
| こちらの実装 | `daw_plugin_host/src/plugin_instance.rs:717-718` LoadedPlugin::abandon の既定は何もしない。ClapPlugin は上書きしていない<br>`daw_plugin_host/src/quiesce.rs:68-83` 手放すとき abandon を呼んで record を forget する (CLAP の登録を外す Drop も走らない)<br>`daw_plugin_host/src/vst3_plugin.rs:1453-1457` VST3 だけが自分の登録を捨てる<br>`daw_plugin_host/src/run_loop.rs:282-377` 残った登録を配り続ける。固まったかどうかは見ていない |
| 合っているか | 一部合っていない。手放した後も CLAP に配り続けるのは事実。ただし、on_timer がそのロックを取る作りなら、ユーザーが外すより前 (固まった直後の 1 回目のタイマー) に plugin-main が止まるので、手放すときに登録を捨てるだけでは防げない。 |
| どう確かめたか | 動かした (自作の CLAP + 本物の exe)。process() の途中で固まり、100ms のタイマーを持つ CLAP を daw_gui --script で挿し、固まった後に別の CLAP に差し替えた。タイマーがロックを取らない版: 差し替えは 2 秒で済んだが、固まった側の on_timer はその後も 100ms ごとに呼ばれ続けた。タイマーが process() の握るロックを取る版: 固まった次のタイマー 1 回で plugin-main が止まり、差し替えも別のトラックへの読み込みも 8 秒で時間切れ、終了時は強制終了になった。daw_audio は固まりを 1 秒以内に見つけて外していたが、plugin_host は配るのを止めない。 |
| 直さないと | process() の中で固まった CLAP のタイマーが同じロックを待つと、plugin-main ごと止まり、曲の中の全部のプラグインのエディタ・読み込み・保存が返らなくなる。ロックを取らない作りなら、手放した後も裏で動き続けるだけ。固まるプラグインが前提なので稀。 |
| 起きるプラグイン | 入っているものでは起きない (固まるプラグインが無いと起きない)。 |
| 直し方 | (1) ClapPlugin に abandon を足し、run_loop::abandon(self.host.run_loop_owner()) を呼ぶ。(2) process() が上限を超えて戻らない instance の登録は、手放す前でも配らない (worker が process() の中に居る時間を見て飛ばし、戻ってきたら再開する)。同じ印で on_main_thread も止める。(1) だけだと、実害の大きい方は残る。 |
| 直した後の確かめ方 | ロックを握ったまま戻らない process() と、同じロックを取る on_timer を持つ小さな CLAP を挿し、固まった後も別のプラグインの読み込みと保存が返ることを launch の検査で見る。 |
| 元の id | C3-01, H1-07 |

<a id="item-34"></a>

### 34. on_main_thread 内の再要求で plugin host 全体が止まる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP ・ 直す手間 小 |
| 規格の要求 (推奨) | request_callback を受けたら、次に main thread が空いたときに on_main_thread を呼ぶ。main thread から呼ばれたときは、その場で呼ぶか queue に積むか (queue が好ましい)。<br>`clap/include/clap/host.h:37-39` 「usually in the host application's next available main thread time slice」<br>`clap/include/clap/host.h:45-52` 「Option 2. is the preferred implementation」<br>`clap-host/host/plugin-host.cc:846-849` 「_scheduleMainThreadCallback = false; _plugin->onMainThread();」 |
| こちらの実装 | `daw_plugin_host/src/main_loop.rs:68-72` 通知の queue が空になるまで回す<br>`daw_plugin_host/src/editor_host.rs:306-312` その中で on_main_thread() を呼ぶ<br>`daw_plugin_host/src/clap_host.rs:282-287` request_callback のたびに 1 件積む |
| 合っているか | 合っていない。queue には積むが、空になるまで抜けない loop の中で配るので、on_main_thread の中で次の request_callback を出すと、積んだ分をその場で拾い続けて loop から出ない。 |
| どう確かめたか | 動かした。on_main_thread の中で request_callback を呼び直す自作の CLAP を本物の daw_gui --script で挿すと、on_main_thread が約 1.1 秒に 200 万回呼ばれ続け、plugin_host の CPU は 98.8%。別のトラックへ挿した 2 本目の CLAP は 8 秒待っても読み込まれず、plugin の state を集める呼び出しも来なかった。 |
| 直さないと | on_main_thread の中で次の request_callback を出す CLAP (タイマー代わり・終わり待ち) を挿すと、plugin host が CPU 1 コアを使い切ったまま、ほかのプラグインの読み込み・エディタの操作・保存が全部止まる。 |
| 起きるプラグイン | 入っているものでは確かめていない。この作りの実在のプラグインも見つけていない。 |
| 直し方 | 1 周で処理する通知を、その周の頭に積まれていた件数までに区切る。同じ device の MainThreadCallback は 1 件にまとめる (旗を降ろしてから 1 回呼ぶ)。 |
| 直した後の確かめ方 | 同じ作りの小さな CLAP を挿した状態で、別のプラグインの読み込みが時間内に終わることを launch の検査で見る。 |
| 元の id | C3-02 |

<a id="item-35"></a>

### 35. is_main_thread が裏のスレッドにも「main」と答える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP ・ 直す手間 小 |
| 規格の要求 (必須) | is_main_thread は、呼んだスレッドが main thread のときだけ true を返す。main thread は、プラグインの寿命の間ずっと同じ OS のスレッド。<br>`clap/include/clap/ext/thread-check.h:72-74` 「Returns true if "this" thread is the main thread.」<br>`clap/include/clap/ext/thread-check.h:17` 「This will be the same OS thread throughout the lifetime of the plug-in.」<br>`clap-helpers/include/clap/helpers/plugin.hxx:2436-2445` 「if (_host.canUseThreadCheck() && _host.isMainThread()) { callback(); return; }」<br>`clap-host/host/plugin-host.cc:370-372` 「return g_thread_type == ThreadType::MainThread;」<br>`clap/include/clap/ext/thread-check.h:25-40` 「The host may mark any OS thread, including the main-thread as the audio-thread」 |
| こちらの実装 | `daw_plugin_host/src/clap_host.rs:254-256` !is_audio_thread() を返す<br>`daw_plugin_host/src/audio_thread.rs:20-41` audio-thread の印は process() などの間だけ (こちらは正しい)<br>`daw_plugin_host/src/clap_host.rs:254-260` is_main_thread = !is_audio_thread() |
| 合っているか | 合っていない。audio-thread でなければ、プラグインが自分で起こしたスレッドにも true と答える。拡張の実装そのものは任意 (強く勧める) だが、出す以上は正しく答えなければならない。 |
| どう確かめたか | 動かした。init の中で自分のスレッドを起こして thread-check を聞く自作の CLAP を本物の daw_gui で挿すと、別の OS スレッドからでも is_main_thread=1 が返った。clap-helpers の runOnMainThread がその答えで「その場で実行」に進むのは、ソースで確認。Surge XT の CLAP にこの関数が入っていることはバイナリの文字列で確認したが、どのスレッドから呼ぶかは確かめていない。 |
| 直さないと | clap-helpers の runOnMainThread を裏のスレッドから使う CLAP では、main thread でやるはずの処理がその裏のスレッドで動く。main thread の処理と同時に走って稀に落ちるか、そこから登録したタイマー・fd が断られて動かない。プラグイン側の検査も素通りするので、原因が見えにくい。 |
| 起きるプラグイン | Surge XT / Surge XT Effects の CLAP 版に runOnMainThread が入っている (実際に裏のスレッドから呼ぶかは未確認)。 |
| 直し方 | Host を作ったスレッドの ThreadId を Host に持たせて比べる (本番・走査・selftest とも、作るスレッドが main thread)。plugin-main が as_audio_thread の中に居る間は、今までどおり false にする。 |
| 直した後の確かめ方 | Host を作ったスレッドからは true、std::thread::spawn の中からは false、as_audio_thread の中では is_audio_thread が true になることの単体検査。 |
| 元の id | C3-03, C1-06, H1-24, C2-24 |

<a id="item-36"></a>

### 36. ほかの窓から戻るとエディタの文字欄に打てなくなる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP / VST3 / LV2 ・ 直す手間 中 |
| 規格の要求 (必須) | X11 の埋め込みは XEmbed の規格でする (CLAP の gui.h と VST3 の kPlatformTypeX11EmbedWindowID)。容れ物は、窓が使われ始めたことと、キーの入力先になったことをプラグインの窓に知らせる。<br>`clap/include/clap/ext/gui.h:62-64` 「embed using https://specifications.freedesktop.org/xembed-spec/xembed-spec-latest.html」<br>`vst3_pluginterfaces/gui/iplugview.h:76-78` 「The parent parameter in IPlugView::attached() is a X11 Window supporting XEmbed.」<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/platform/linux/window.cpp:463-478, 600-613` 「XEMBED_WINDOW_ACTIVATE」<br>`JUCE/modules/juce_gui_basics/native/juce_XWindowSystem_linux.cpp:4279-4298` 「case 4:   // XEMBED_FOCUS_IN」<br>`vst3_pluginterfaces/gui/iplugview.h:76-77` 「The parent parameter in IPlugView::attached() is a X11 Window supporting XEmbed.」<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/platform/linux/window.cpp:465-470` 「XEMBED_WINDOW_ACTIVATE」 |
| こちらの実装 | `daw_plugin_host/src/editor_window.rs:505-528` ただの X11 の窓を作り、プラグインの窓はその子になるだけ<br>`daw_plugin_host/src/editor_window.rs:631-643` 開いたとき・前に出したときの focus は容れ物の窓に付く<br>`docs/linux.md:183-186` まだ無いものとして書いてある<br>`daw_plugin_host/src/editor_window.rs:497-557` 入れ物の窓を作る。_XEMBED / _XEMBED_INFO を扱う所は daw_plugin_host に無い (検索で確認)<br>`daw_plugin_host/src/vst3_enums.rs:50` X11EmbedWindowID を渡す |
| 合っているか | 一部合っていない。XEmbed の知らせを一切送らず、X の入力 focus も容れ物の窓に置いたまま、プラグインの窓へ渡さない。JUCE は自分の窓に focus が無いとキーを捨てるので、ポインタがプラグインの上にあっても届かない。 |
| どう確かめたか | 動かした。入力欄のある JUCE 9.0.7 製の自作 VST3 を本物の --editor-selftest で私設の sway の中に開き、X の focus を見ながら XTEST でキーを送った。開いた直後は focus が容れ物にあり、ポインタが外でも上でも届かない。入力欄をクリックすると届く。別の workspace へ行って戻ると focus はまた容れ物に戻り、ポインタが上でも届かない。そこで試しに XEmbed の EMBEDDED_NOTIFY / WINDOW_ACTIVATE / FOCUS_IN を送っても届かず、XSetInputFocus で子の窓に focus を渡すと、入力欄にそのまま打てた。 |
| 直さないと | プリセット名や数値を打っている途中でほかの窓に移って戻ると、欄が選ばれているように見えても打てない。もう 1 度クリックすると打てる。エディタを開いた直後も、クリックするまでプラグインのキー操作が効かない。 |
| 起きるプラグイン | JUCE 製のプラグイン全部 (Surge XT / Surge XT Effects の CLAP・LV2。今エディタを開けるのはこの 2 形式)。どの形式も容れ物は同じ。Surge そのものでは試していない。 |
| 直し方 | 容れ物が focus を受けたら、子の窓の中で最後に focus を持っていた窓 (無ければプラグインの一番上の窓) に XSetInputFocus で渡す。あわせて、_XEMBED_INFO を持つ子には EMBEDDED_NOTIFY / WINDOW_ACTIVATE / FOCUS_IN と、離れるときの DEACTIVATE / FOCUS_OUT を送る。ホストのショートカットは容れ物の窓への passive grab で、子孫に focus があっても効くので、そのままでよい。 |
| 直した後の確かめ方 | make test-wayland で入力欄のある小さなプラグインを開き、クリック → 別の窓へ → 戻る、の後に、クリックせずに打った文字が届くことを見る。 |
| 決めること | 開いた直後からプラグインにキーを渡すか (いまはクリックするまで渡らない)。鍵盤のように文字キーで音を出す使い方と取り合うかもしれない。 |
| 元の id | C3-04, V3-10 |

<a id="item-37"></a>

### 37. LV2 の UI の必須機能と「大きさ固定」を読み落とす

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 小 |
| 規格の要求 (必須) | UI が必須とする feature をホストが持たなければ、その UI を読み込んではいけない。ui:noUserResize の UI は、ユーザーに大きさを変えさせない。どちらも UI の TTL に書かれ、UI 自身の rdfs:seeAlso の先にあることがある。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:63-66` 「the host is NOT allowed to load it unless it supports that feature」<br>`lv2/lv2/ui.lv2/ui.meta.ttl:185-190` 「it does not make sense to let the user resize the main widget, and the host should prevent that」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_LV2PluginFormatImpl.h:4465-4477` 「lilv_world_load_resource (world->get(), uiUri);」<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_LV2.cpp:1033, 1477` 「editorInstance->isResizable() ? "ui:resize" : "ui:noUserResize"」 |
| こちらの実装 | `daw_plugin_host/src/lv2/ui.rs:98-110` read は UI の seeAlso を読まずに requiredFeature / optionalFeature を引く<br>`daw_plugin_host/src/lv2/ffi.rs:89-215` lilv_world_load_resource の宣言が無い<br>`daw_plugin_host/src/lv2/scan.rs:66` 走査の「エディタがあるか」も同じ読み方 |
| 合っているか | 合っていない。lilv はプラグインの seeAlso は読むが、UI の seeAlso は頼まれないと読まない。JUCE 製の LV2 は UI の記述を ui.ttl に分けて UI の seeAlso から指すので、必須も任意も 0 件に見える。 |
| どう確かめたか | 動かした。必須にする未知の feature と noUserResize を、それぞれ ui.ttl に書いた LV2 と manifest.ttl に書いた LV2 を自作し、本物の --scan-plugins と --editor-selftest に掛けた。manifest に書いた方は「エディタ無し」・resizable=false で正しく、ui.ttl に書いた方は「エディタあり」で開いてしまい、resizable=true。Surge XT / Surge XT Effects の LV2 の ui.ttl を読むと、必須 4 件はどれもこちらが渡しているもので、noUserResize も無い。 |
| 直さないと | 大きさを変えられない JUCE 製の LV2 で、エディタの窓に大きさを変える枠が付き、引くと中身と窓が合わなくなる。こちらが持っていない機能を必須にする UI は、エディタのボタンが出るのに開けない (起きる形は UI しだい)。 |
| 起きるプラグイン | 入っているものでは起きない (Surge XT は大きさを変えられ、必須の機能も足りている)。 |
| 直し方 | ffi.rs に lilv_world_load_resource / lilv_world_unload_resource を足し、UiInfo::read の頭で UI の URI を読む (読み終えたら戻す)。走査と本番は同じ関数なので、直すのは 1 か所。 |
| 直した後の確かめ方 | 上の 4 つの TTL (バイナリは要らない) を置き、UiInfo::find の usable と resizable を見る単体検査。 |
| 元の id | L2-03 |

<a id="item-38"></a>

### 38. LV2 が設定の保存に失敗すると、曲の中の設定が空で上書きされる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ LV2 ・ 直す手間 中 |
| 規格の要求 (推奨) | LV2 の save / restore は状態の番号を返し、0 以外は失敗。lilv は save の失敗を呼び出し側へ返さず、集めた値を捨てた state を返す。<br>`lv2/include/lv2/state/state.h:97-106` 「LV2_STATE_ERR_NO_FEATURE」<br>`lilv/src/state.c:558-567` 「Error saving plugin state」<br>`lilv/src/state.c:558-567` 「state->props.n     = 0;」 |
| こちらの実装 | `daw_plugin_host/src/lv2/plugin.rs:291-319` NULL でなければ成功とみなす<br>`daw_plugin_host/src/lv2/plugin.rs:349-363` lilv_state_restore は戻り値が無く、失敗を知らないまま Ok<br>`daw_plugin_host/src/lv2/plugin.rs:256-276` sample rate を変えたときの作り直しも同じ関数を使う<br>`daw_gui/src/handler/history.rs:139-180` error が付いていれば曲の設定を残す作りだが、LV2 からは error が来ない |
| 合っているか | 合っていない。CLAP・VST3 では失敗を error として返し、曲の前の設定を守る。LV2 だけその守りが働かず、制御ポートの値だけの中身が成功として届く。 |
| どう確かめたか | 動かした。save が ERR_NO_FEATURE を返す自作の LV2 で曲を開くと、開いただけで曲の中の設定が 252 → 176 バイトに減り (内部状態が落ちた)、保存しても警告は出ず、開き直すと内部状態は見つからなかった。restore が ERR_UNKNOWN を返す場合も、読み込みは成功扱いで何も表示されなかった。 |
| 直さないと | 保存に失敗したプラグインの音色が警告なしに消え、次に開くと初期状態になる。 |
| 起きるプラグイン | 入っているものでは起きない (JUCE の save は常に成功を返す。LSP は確かめていない)。 |
| 直し方 | LV2_State_Interface を直接呼ぶか、save / restore を包む関数を渡して戻り値を控える。失敗なら Err を返す (曲の前の設定を守る仕組みはそのまま使える)。restore は、値が無いだけの ERR_NO_PROPERTY を失敗と見せるかを分けて扱う。 |
| 直した後の確かめ方 | save が失敗する小さな LV2 で state_save が Err になり、曲の前の設定が残ることを見る。restore の失敗は state_load_error に載ることを見る。 |
| 元の id | L1-03 |

<a id="item-39"></a>

### 39. VST3 の画面側の設定を保存せず、開き直すと既定に戻る

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 中 |
| 規格の要求 (必須) | 保存は component と controller の両方の getState、復元は component.setState → controller.setComponentState → controller.setState の順。<br>`vst3_dev_portal_pages/pages/FAQ/Persistence.html` 「A VST 3 plug-in has two states which are saved and reloaded: its component state and its controller state.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/API+Documentation/Index.html` 「store and restore any GUI settings that are not related to the processor (like scroll positions etc).」<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_VST3PluginFormatImpl.h:2838-2844` 「appendStateFrom (state, editController, "IEditController");」<br>`vst3_public_sdk/source/vst/vstpresetfile.cpp:505` 「verify (editController->getState (stream))」<br>`vst3_public_sdk/samples/vst/again/source/againcontroller.cpp:255-257` 「here we can save UI settings for example」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:1406-1408` component.getState だけを保存する<br>`daw_plugin_host/src/vst3_plugin.rs:1410-1430` component.setState と controller.setComponentState まで。controller.setState は呼ばない |
| 合っているか | 合っていない。IEditController の getState / setState を呼ぶ所が daw_plugin_host に無い。規格では、ここに入るのは音と関係の無い画面の設定。JUCE 製は実装しておらず (SDK の既定の kNotImplemented のまま)、component と controller が同じ物のプラグインは component 側の保存で足りる。 |
| どう確かめたか | ソースと規格のページを読んだだけ (VST3 の見本は作っていない)。 |
| 直さないと | 開いていたタブ・表示の切り替え・メモの文字などを controller 側に持つプラグインで、曲を開き直す・複製する・再読込するたびに既定へ戻る。音の設定は失わない。 |
| 起きるプラグイン | Surge XT / Surge XT Effects では起きない (JUCE 製)。VCV Rack 2 と Renoise Redux は確かめていない。 |
| 直し方 | 保存する bytes を「印 + component の分 + controller の分」の入れ物にし、印が無ければ従来どおり component だけとして読む。kNotImplemented と空は「無し」。component と controller が同じ物なら 1 回だけ。 |
| 直した後の確かめ方 | controller に独自の設定を持つ自作の COM で state_save → state_load を通し、controller の getState / setState が呼ばれて同じ bytes が戻ることを見る。印の無い古い設定がそのまま読めることも見る。 |
| 元の id | V1-02 |

<a id="item-40"></a>

### 40. 音声ファイルが欠けた曲を保存すると、Melodyne の編集が消える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 / CLAP ・ 直す手間 中 |
| 規格の要求 (参照実装の作法) | ARA の保存した状態は object ごとに取り出せる。今の document に載せられなかった object の分は、保存済みの方を残すべき (規格の決まりではなく、データを失わないための要求)。<br>`ara-sys/vendor/ARA_API/ARAInterface.h:2286-2291` 「Allows the host to specify a subset of the persistent objects in the archive to restore」 |
| こちらの実装 | `daw_plugin_host/src/ara/session.rs:430-445` 読めない WAV の clip は warn だけで飛ばす<br>`daw_plugin_host/src/ara/session.rs:685-690` 今 document にある物だけを書き出す<br>`daw_gui/src/handler/history.rs:172-180, common/src/model/plugin_instance.rs:172-175` 届いたアーカイブで、曲の中のアーカイブと目次を丸ごと置き換える<br>`daw_plugin_host/src/ara_host.rs:28-33` 作り直したときは、欠けた方を保存済みより優先する<br>`daw_plugin_host/src/ara/session.rs:573-600` 状態を戻せなかった object も warn だけで、目次には載る |
| 合っているか | 一部合っていない。元の項目は「外れた plugin を作り直したとき」に限っていたが、作り直しは要らない。WAV が読めないまま曲を開くと、その clip を除いたアーカイブがプラグインの状態の取り寄せで返り、曲の中の完全なアーカイブを置き換える。その後に保存すると、欠けた clip の編集がファイルからも消える。戻すのに失敗した object も、空の状態で上書きされる。 |
| どう確かめたか | コードを読んだだけ (ARA に対応した見本は作っていない)。状態の取り寄せが開いた直後にも曲の中身を書き換えることは、別の見本 (L1-03) で動かして確かめた。 |
| 直さないと | 素材の WAV を移した・外付けのドライブをつながずに曲を開いて保存すると、その clip の音程の編集が黙って消える。ファイルを戻しても編集は戻らない。 |
| 起きるプラグイン | 入っているものでは起きない (ARA 対応のプラグインが無い)。Melodyne などを使うときに起きる。 |
| 直し方 | 曲へ書き戻すとき、曲がまだ使っているのに今回の目次に無い id があれば、前のアーカイブも残して id ごとに引く (アーカイブを複数持てる形にする)。戻すのに失敗した object は目次から外す。ara_host.rs の優先の付け方も、同じ「id ごとに引く」にそろえる。 |
| 直した後の確かめ方 | ara::states のテストの偽の document で 2 つのうち 1 つだけを載せて書き出し、曲へ書き戻した後も、載らなかった方が元のアーカイブから引けることを見る。 |
| 元の id | H1-05 |

<a id="item-41"></a>

### 41. 走査で落ちるプラグインが 1 つあると、外部プラグインが全部消える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP / VST3 ・ 直す手間 中 |
| 規格の要求 (参照実装の作法) | 規格に走査の隔離の決まりは無い。自分のコードの説明では「1 つの壊れたプラグインが全体を止めない」としている。<br>`JUCE/modules/juce_audio_processors/scanning/juce_PluginDirectoryScanner.h:58-60` 「to store the names of any plugins that crash during」 |
| こちらの実装 | `daw_gui/src/subprocess.rs:121-137` 全部を 1 つの子プロセスで走査し (上限 120 秒)、結果は最後に 1 行で受け取る<br>`daw_plugin_host/src/plugin_scan.rs:25-99` 飛ばせるのは読み込みのエラーだけで、落ちる・固まるは防げない<br>`daw_gui/src/bootstrap.rs:1148-1172` 一覧の控えが無い起動で失敗すると、内蔵だけで始まり控えも書かない<br>`daw_gui/src/handler/mixer.rs:327-331` 手で走査し直して失敗したときは、今の一覧を残してログに書くだけ |
| 合っているか | 合っていない。daw_gui は巻き込まれないが、子の中では 1 本が落ちる・固まると、それまでに読めた物も含めて全部を失う。 |
| どう確かめたか | 動かした。正常な CLAP 2 本の間に、読み込むと abort する CLAP を 1 本置いて --scan-plugins を回すと、終了コード 134 で一覧は 0 件 (正常な 2 本も LV2 も出ない)。寝続ける CLAP でも出力は無かった。daw_gui から走査を頼むと、ログに「plugin rescan subprocess failed」と出るだけで、画面の文は空だった。 |
| 直さないと | 落ちるプラグインを 1 つ入れると、一覧の控えが無い起動では外部のプラグインが 1 つも出ず、曲の音も出ない (起動のたびに同じ)。控えがあれば、新しく入れた物が何度走査しても増えない。どちらも理由が画面に出ない。 |
| 起きるプラグイン | 入っているものでは、いまは起きない見込み (200 件以上の一覧ができている)。更新で落ちるようになれば起きる。 |
| 直し方 | 読む前にパスを書き出し、落ちたらそのファイルを飛ばして続きから起こし直す (JUCE と同じ考え)。1 本ごとの時間の上限も付ける。読めなかった物の名前と理由を一覧と一緒に返す。 |
| 直した後の確かめ方 | 落ちる CLAP と寝続ける CLAP を混ぜたフォルダで --scan-plugins を回し、正常な物が残ることと、読めなかった物の名前と理由が返ることを見る。 |
| 決めること | 読めなかったプラグインの名前と理由を、どこに・どう出すか。 |
| 元の id | H1-08 |

<a id="item-42"></a>

### 42. 読み込みで固まるプラグインがあると、保存も再生もできない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP / VST3 / LV2 ・ 直す手間 中 |
| 規格の要求 (参照実装の作法) | プラグインは main thread をすぐ返すよう強く勧められているが、守らない物があってもユーザーが曲を保存でき、先へ進めるべき。<br>`clap/include/clap/ext/thread-check.h:19-24` 「this thread needs to respond fast enough to allow responsive」 |
| こちらの実装 | `daw_gui/src/handler/project.rs:1490-1516` 状態の取り寄せは 30 秒で諦め、保存そのものを中止する<br>`daw_gui/src/handler/transport.rs:74-85` 読み込みを待つ間は再生を預かる。上限は無い<br>`daw_gui/src/handler/render_wait.rs:47-73` 書き出しも読み込みを待つ。上限は無い<br>`daw_plugin_host/src/main_loop.rs:67-80` 命令を 1 つずつ処理するので、1 本が固まると全部のプラグインの応答が止まる |
| 合っているか | 合っていない。見張りがあるのは音の処理 (process) だけで、main thread の固まりは見ていない。固まった daw_plugin_host を画面から起こし直す操作も見つからない。device の削除も同じ状態の取り寄せを通るので、削除して逃げることもできない (削除は読んだだけ)。 |
| どう確かめたか | 動かした。設定の復元から戻らない自作の CLAP を含む曲を開くと、再生は「プラグイン読み込み中... (残 1)」のまま始まらず、保存は 30 秒後に「プラグインが応答しないため保存/操作を中止しました」で終わりファイルは書かれなかった。さらに 20 秒待っても同じ。 |
| 直さないと | 1 つのプラグインが読み込みで固まる (返事待ちのダイアログ、つながらない認証など) と、曲全体の再生・保存・書き出しができない。その場の変更は自動保存に頼るしかない。 |
| 起きるプラグイン | 入っているものでは、ふつうは起きない見込み (実物は動かしていない)。読み込み中に返事を待つダイアログを出すプラグインで起きる。 |
| 直し方 | main thread の生存確認を足し、長く答えなければプラグインの名前を出して「待つ / プラグインのプロセスを起こし直す」を選べるようにする。起こし直しは、落ちたときの今の道を使える。固まった device は、起こし直した後に自動で読み込まない。保存は、応答が無ければ最後に受け取った設定で書けるようにする。 |
| 直した後の確かめ方 | 同じ見本を --script で読み込み、知らせが出ること、プロセスを起こし直せること、保存できることを見る。 |
| 決めること | 固まったと知らせるまでの秒数と見せ方。応答が無いときに、最後に受け取った設定で保存してよいか。 |
| 元の id | H1-13 |

<a id="item-43"></a>

### 43. プリセットを DAW から選べず、ファイルの読み書きもできない

| 項目 | 内容 |
|---|---|
| 決定 | 作った (2027-01-02、ブラウザの「プリセット」。[plan_browser.md](plan_browser.md) §3・§4)。書き出しと program list は無い |
| 優先度・形式 | 中 ・ VST3 / CLAP ・ 直す手間 大 |
| 規格の要求 (推奨) | VST3 では .vstpreset の読み書きの画面はホストの役目で、出荷時のプリセットは決まった場所に置かれる。CLAP は preset-discovery で一覧を、preset-load で読み込みを提供できる (任意)。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Presets+Program+Lists/Index.html` 「The host has to provide the GUI for loading and saving preset files.」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Locations+Format/Preset+Locations.html` 「Each path defined below should be scanned in the given priority, presets extracted and added to the preset list.」<br>`clap/include/clap/factory/preset-discovery.h:1-20` 「browse for presets from one central location」<br>`clap/include/clap/ext/preset-load.h:15-25` 「Loads a preset in the plugin native preset file format from a location.」 |
| こちらの実装 | `daw_plugin_host/src/plugin_scan.rs:156` CLAP の factory は plugin-factory しか聞かない<br>`daw_plugin_host/src/clap_host.rs:155-192` ホスト側の preset-load を出していない<br>`daw_plugin_host/src/vst3_plugin.rs:1410` 設定を戻す口はあるが、.vstpreset を探す・読む・書く実装は無い |
| 合っているか | 合っていない。プラグインのプリセットを選ぶ画面そのものが無い。形式ごとではなく、VST3 の program list や LV2 の preset とまとめて 1 つの機能として決めるもの。 |
| どう確かめたか | 自作の CLAP から聞くと、ホストは clap.preset-load/2 に null を返した。ほかはソースを読んだだけ。入っている物はファイルの中の文字列だけを数えた: Surge XT.clap に preset-discovery-factory/2 と preset-load/2、Surge XT Effects.clap と VCV Rack 2.clap に preset-load/2。入っている環境に .vstpreset は 0 個。 |
| 直さないと | プリセットはプラグインの窓の中でしか選べない。.vstpreset のファイルだけで音色を配るプラグインでは付属の音色を使えず、ほかの DAW で保存した .vstpreset も読めない。音や保存した設定への害は無い。 |
| 起きるプラグイン | Surge XT (CLAP) は対応しているので、作れば DAW から選べる。入っている物はどれも、自分の窓に選ぶ所を持つとみられる (確かめていない)。 |
| 直し方 | 先に見せ方を決める。その後、CLAP は走査と同じ使い捨てプロセスで一覧を集め、VST3 は class id で決まった場所を探す。読み込みは preset-load か、.vstpreset から component と controller の state を戻す (V1-02 と同じ入れ物)。 |
| 直した後の確かめ方 | 作った後: 自作の CLAP の provider が出したプリセットが一覧に出て from_location が呼ばれること、SDK の PresetFile で書いた .vstpreset を読んで getState の bytes が同じになることを見る。 |
| 決めること | プリセットの一覧をどこに出すか (device の行・専用の一覧など)。検索や分類まで作るか。.vstpreset の書き出しも要るか。 |
| 元の id | V1-08, C1-07 |

<a id="item-44"></a>

### 44. つないでいないサイドチェインも動かすため、音が出なくなる物がある

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 中 |
| 規格の要求 (推奨) | 追加の入力は、使うときだけ activateBus で動かす。初めから動かしてほしいバスには kDefaultActive が付き、無いバスは止まっているのが既定。<br>`vst3_pluginterfaces/vst/ivstcomponent.h:106-108` 「The bus should be activated by the host per default on instantiation」<br>`vst3_public_sdk/samples/vst/again/source/againsidechain.cpp:147` 「getAudioInput (1)->isActive ()」<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.0.0/Multiple+Dynamic+IO.html` 「this is only a wish, the host is allowed to not follow it」 |
| こちらの実装 | `daw_plugin_host/src/vst3_plugin.rs:1287` 全部のバスをいつも動かす。kDefaultActive を見ない<br>`daw_plugin_host/src/process_scaffold.rs:65` つないでいない入力には無音を渡す<br>`daw_plugin_host/src/vst3_plugin.rs:811` 制御電圧用のバス (kIsControlVoltage) も音声のバスと同じに扱う |
| 合っているか | 合っていない。 |
| どう確かめたか | 動かした。kDefaultActive の無い追加の入力を持ち、そのバスが動いている間は入力を掛け算する自作の VST3 (SDK 見本の AGain SideChain と同じ判断) を、何もつながずに鳴らした。activateBus(1, on) が来て、ピークは 0。同じ物で追加の入力が無い版は 0.5。制御電圧用のバスは読んだだけ。 |
| 直さないと | サイドチェイン付きのコンプレッサーなどを挿しただけで、音が消える、または圧縮が掛からない。サイドチェインに何かつなぐまで直らない。 |
| 起きるプラグイン | 入っているもので起きる例は見つかっていない (全部は調べていない)。SDK の見本と同じ書き方の VST3 と、バスが有効かを見て切り替える JUCE 製で起きる。 |
| 直し方 | 追加の入力は、つながっているときだけ動かす。つなぎ替えたら止めて動かし直す。最初は kDefaultActive に従うだけでも効く。 |
| 直した後の確かめ方 | AGain SideChain と同じ作りの VST3 を挿し、サイドチェインをつながずに音が出るか聞く。 |
| 元の id | V2-26 |

<a id="item-45"></a>

### 45. 同じ VST3 が 2 か所にあると、優先すべき方が使われない

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 小 |
| 規格の要求 (必須) | 決められた優先順 (利用者のフォルダが先) に探し、同じ ID なら先に見つけた 1 つだけを使う。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Locations+Format/Plugin+Locations.html` 「First found plug-in (for a given Processor UID) has to be used.」<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html` 「It should be only one VST 3 plug-in registered in the host at a time.」 |
| こちらの実装 | `daw_plugin_host/src/vst3_scan.rs:66` 探した順をパスの順に並べ直す<br>`daw_plugin_host/src/vst3_scan.rs:67` ID では畳まない。理由は注釈にある<br>`common/src/plugin_db.rs:212` 同じ ID なら一覧で先の方を返す<br>`daw_gui/src/handler/project.rs:1052` その 1 件のパスを読み込む |
| 合っているか | 合っていない。 |
| どう確かめたか | 動かした。同じ ID の自作の VST3 を z_user と a_global に置き、VST3_PATH で z_user を先に挙げた。走査の結果には両方が載り、a_global が先。保存した曲を開くと、後回しのはずの a_global の方が読み込まれた。~/.vst3 と nix の profile の組は、同じ決まりで /etc が先になることを読んだだけ。 |
| 直さないと | ~/.vst3 に新しい版を入れても、/etc/profiles/… に同じ物があると古い方で鳴る。一覧には同じ名前が 2 つ出て、どちらを選んでも同じ物になる。 |
| 起きるプラグイン | 今は起きていない (いまの一覧に ID の重なりは無い)。Surge XT などを ~/.vst3 にも入れると起きる。 |
| 直し方 | 探した順を保ち、同じ ID は先に見つけた方だけを残す。一覧に両方見せるなら、隠れた方のパスを添える。 |
| 直した後の確かめ方 | 自作の VST3 を 2 か所に置き、優先順の逆のパス名にして曲を開き、読まれたファイルを見る。 |
| 決めること | 同じ ID が 2 つあるとき、一覧に 1 つだけ出すか、使われない方も灰色で出すか。 |
| 元の id | V1-21 |

<a id="item-46"></a>

### 46. 段になるオートメーションが、段の手前からなだらかに動き出す

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ VST3 ・ 直す手間 中 |
| 規格の要求 (必須) | 値の段差は、古い値の点と、次のサンプルの新しい値の点の 2 つで送る。点と点の間は直線とみなされる。<br>`vst3_pluginterfaces/vst/ivstparameterchanges.h:75-78` 「A jump in the automation curve has to be transmitted as two points: one with the old value and one with the new value at the next sample position.」 |
| こちらの実装 | `daw_audio/src/automation.rs:436` 値が変わった刻みに新しい値の 1 点だけを送る<br>`daw_plugin_host/src/vst3_params.rs:285` 受けた点をそのまま渡す |
| 合っているか | 合っていない。 |
| どう確かめたか | 動かした。段のレーンを自作の VST3 に掛けると、(0, 0.0) と (704, 1.0) の 2 点だけが届き、段の直前の古い値の点は無い。SDK の補間の部品に同じ形の点 (0 と 960) を入れると、値はその間を 0.07 から 1.0 へ直線で上がった。直前に古い値の点を足すと、段まで 0 のままだった。 |
| 直さないと | ゲートや切り替えを段で書いたレーンの切れが鈍る。ずれは最大 1 buffer (1024 サンプル、48kHz で約 21ms)。 |
| 起きるプラグイン | 入っているものでは起きない見込み。Surge XT は JUCE 製で、点の間をつながず buffer の最後の値だけを使う (公開のソース)。Redux と VCV Rack 2 は不明。SDK の sampleaccurate.h を使う VST3 で起きる。 |
| 直し方 | VST3 へ渡す所で、離れた 2 点のうち段のものには、直前のサンプルに古い値の点を足す。曲線の途中の点とは分ける。 |
| 直した後の確かめ方 | 補間する自作の VST3 で段のレーンを書き出し、段の手前の波形を見る。 |
| 元の id | V2-07 |

<a id="item-47"></a>

### 47. 「どの鍵でも」の note-off が鍵 0 に化け、音が鳴りっぱなしになる

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP ・ 直す手間 中 |
| 規格の要求 (必須) | (port, channel, key, note_id) の -1 は「どれでも」。note-on の port / channel / key が -1 なのは無効で、host は拒んでよい<br>`clap/include/clap/events.h:131-134` 「-1 to indicate a wildcard. A wildcard means a voice with any value in that part of the tuple matches the message.」<br>`clap/include/clap/events.h:152-155` 「A note-on event with a '-1' for port, channel or key is invalid and can be rejected or ignored」 |
| こちらの実装 | `daw_plugin_host/src/clap_plugin.rs:1413-1439` note.key.clamp(0, 127) で -1 が 0 になる。port_index と channel は捨てる<br>`daw_plugin_host/src/process_server.rs:1149-1187` 次の plugin へは channel 0 で渡す |
| 合っているか | 合っていない。プラグインが出したノートの key を 0〜127 に丸めるため、「どれでも」を表す -1 が鍵 0 になる。対象のノートの鍵と合わないので止まらない。note-on の key=-1 は規格上無効で、拒んでよいのに鍵 0 で鳴らす。 |
| どう確かめたか | 動かした。port・channel・key を -1 にし note_id だけで note-off を出す自作の CLAP の MIDI エフェクトを、自作の音源の前に置いて書き出した。音源には key=0 の note-off が届き、音は 12.15 秒の書き出しの最後まで止まらなかった。 |
| 直さないと | この書き方で note-off を出す MIDI エフェクトを挿すと、後ろの音源の音が鳴りっぱなしになる。 |
| 起きるプラグイン | 入っているもので起きるかは未確認 (この書き方をする実物は見つけていない) |
| 直し方 | key=-1 の note-on は捨てる。-1 を含む note-off は、いま鳴っているノートの控えから note_id などが合うものを探し、その鍵で止める。 |
| 直した後の確かめ方 | 同じ MIDI エフェクトと音源を並べて書き出し、note-off の後に音が消えることを見る |
| 元の id | C2-15 |

<a id="item-48"></a>

### 48. プラグインの出力が多い回に、捨てたのに受け取ったと答える

| 項目 | 内容 |
|---|---|
| 優先度・形式 | 中 ・ CLAP ・ 直す手間 中 |
| 規格の要求 (必須) | 積めなかったら false を返す<br>`clap/include/clap/events.h:359-362` 「returns false if the event could not be pushed to the queue (out of memory?)」 |
| こちらの実装 | `daw_plugin_host/src/clap_plugin.rs:1391-1524` 容量を超えて捨てても、知らない種類を捨てても true を返す<br>`daw_plugin_host/src/clap_plugin.rs:628-635` 1 block の容量は notes 256 / touch 64 / value 256 / release 64 |
| 合っているか | 一部合っていない。容量を超えた分を黙って捨て、try_push は true を返す。プラグインは送れたと思うので送り直さない。元の所見は操作の終わり (64 個) だけを挙げていたが、値 (256 個) とノート (256 個) も同じ。戻り値を見ないプラグインには false を返すだけでは効かない。 |
| どう確かめたか | 動かした。自作の CLAP から 1 回の process で PARAM_VALUE を 600 個、GESTURE_END を 100 個出した。容量は 256 個と 64 個だが、戻り値は 700 個とも true だった。実物が一度にこの数を出すかは未確認。 |
| 直さないと | param が 256 を超えるプラグインでプリセットを替え、値を一度に全部出すと、超えた分の値が DAW の控えに入らず、つまみの表示や変調の基準が古いまま残る。操作の終わりが捨てられると、つまみを掴んだままの扱いになる。 |
| 起きるプラグイン | Surge XT の CLAP (param が 256 を超える) で起こりうる。実物では未確認 |
| 直し方 | 捨てたときは false を返す。加えて値の容量を param の数に合わせて activate の前に確保し、あふれたら全 param の今の値を読み直す (C1-02 の直しと共通)。 |
| 直した後の確かめ方 | 自作の CLAP で 1 回に容量を超える数を出し、受け取った数と true の数が同じこと、最後に全部の値が daw_gui に届くことを見る |
| 元の id | C2-16 |


## 低

実害が見当たらないか、ごく稀か、任意の機能。

| # | 形式 | 何が起きるか | 規格の要求と出典 | こちらの実装 | 合っているか | どう確かめたか / 直した後の確かめ方 | 直さないと / 起きるプラグイン | 直し方 (手間) | id |
|---|---|---|---|---|---|---|---|---|---|
| 49 | CLAP | CLAP_PROCESS_ERROR の回の出力をそのまま鳴らす | (必須) process が CLAP_PROCESS_ERROR を返した回は、出力の buffer を捨てなければならない。<br>`clap/include/clap/process.h:11-12` | `daw_plugin_host/src/clap_plugin.rs:296-307` status を Ok(status) で返すだけ<br>`daw_plugin_host/src/process_server.rs:1043` Ok(Ok(_)) => true。status を見ずに出力を写す | 合っていない。ERROR を成功と同じに扱う。プラグインが書いた物も、何も書かなかったときに残っている前の回の音も、そのままトラックへ流れる。 | 動かした。4 秒後から ERROR を返す自作の CLAP で、何も書かない版は前の 0.5 が流れ続け、0.9 を書く版はピークが 0.9 になった。ログにも何も出ない。<br>後: ERROR を返す小さな CLAP (書く版 / 書かない版) を daw_gui --script で再生し、trackPeak が 0 かを見る。 | 処理に失敗したプラグインの壊れた音か、直前の 1 ブロックの繰り返しが鳴る。失敗したことはどこにも出ない。<br>入っているものでは起きない見込み。LSP の CLAP が ERROR を返すのは、渡された port の数が宣言より多いとき (公開のソース)、clap-helpers を使う物は activate / start_processing の前に process を呼ばれたときだけで、どちらもこのホストの通常の動きでは起きない。VCV Rack は中を見られないので不明。 | status が CLAP_PROCESS_ERROR なら Err と同じ扱いにする (H1-01 の直しに乗せる)。1 度だけログに残す。 (小) | C2-03 |
| 50 | CLAP / VST3 | ARA の組み直しで activate に失敗しても知らせず、再読込でも直らない | (必須) ARA の playback region の付け外しは、プラグインが active でない間だけ行える。だからホストは deactivate → 編集 → activate し直す。activate が false なら active でなく、process を呼んではいけない。<br>`ara-sys/vendor/ARA_API/ARAInterface.h:3484-3485`<br>`clap/include/clap/plugin.h:73-74` | `daw_plugin_host/src/ara/mod.rs:66-105` run_setup_ara / run_clear_ara は、activate の失敗をログに残すだけ<br>`daw_plugin_host/src/ara_host.rs:61-69` start_processing の失敗もログだけで、登録を戻す<br>`daw_plugin_host/src/main.rs:749-756` 登録が戻っているので、再読込は「読み込み済み」と答えるだけ | 一部合っていない。規格の順番 (止める → 編集 → 動かす) は守っている。失敗したときの扱いが欠けていて、SlotPluginLost を送らない。was_active が false になるので、次にクリップを変えても activate し直さない。process は毎回 Err になるだけで、プラグインの process は呼ばれない。 | 動かした。ARA の最小の機能を持つ自作の CLAP をオーディオトラックに挿し、再生中のクリップの分割で activate に false を返させた。daw_gui に知らせは無く、process は止まったのにトラックのピークは 0.7 のまま (H1-01)。停止、もう一度の分割、再読込でも戻らず、読み込み成功と答えた。全プラグインの再初期化 (パニック・書き出しの前と同じ命令) では activate し直して戻った。VST3 は同じ関数を通ることを読んだだけ。<br>後: 同じ自作の ARA プラグインを使い、クリップの分割の後に SlotPluginLost が届き、再読込で activate し直されることを daw_gui --script で見る。 | ARA のプラグインの付いたトラックでクリップを足す・消す・分けると、まれに音が出なくなる (いまは直前の約 10 ms が鳴り続ける)。画面には何も出ず、再読込でも直らない。パニック・書き出し・開き直しで直る。<br>入っているものでは起きない (プラグインの一覧の控え 410 件に ARA の印のある物は無い)。 | run_setup_ara / run_clear_ara が activate の結果も返し、失敗なら登録を戻さず emit_lost を呼ぶ。取っておいた編集の状態 (Retired) は失敗しても返す。再読込は今の revive の道で戻せる。 (小) | H1-02 |
| 51 | CLAP | 動作中に増えたつまみへの変調が効かない | (必須) rescan(ALL) は、param の増減・最小最大・変調できるかどうかなど、ホストが知っていること全部を無効にする。<br>`clap/include/clap/ext/params.h:327-346` | `daw_plugin_host/src/clap_plugin.rs:582-597` 発音側の表 (範囲・変調できるか・読み取り専用か) を作るのは読み込みのときだけ<br>`daw_plugin_host/src/clap_params.rs:134-137` 表に無い id の変調は黙って捨てる<br>`daw_plugin_host/src/editor_host.rs:316-318` rescan で daw_gui の一覧は送り直す (ここは正しい) | 一部合っていない。daw_gui の一覧は新しくなるのに、発音側の表が最初のまま。増えた param への変調は捨てられ、範囲が変わった param の変調の深さは古い範囲で計算される。レーンの値はそのまま届く。INFO で変わるのは名前などだけで、今の扱いで足りる。 | 動かした。自作の CLAP で、停止中に param を 1 つ足し、別の 1 つの最大を 10 から 100 に変えて rescan(ALL) を呼んだ → 一覧は 3 個・最大 100 に更新されたが、足した param への変調は 0 件、範囲が変わった方の変調の量は -1.0〜1.0 のまま (正しくは -10〜10)。ユーザーのログの rescan 910 件は flags が 7 か 1 だけで、ALL (8) は 1 件も無い。<br>後: 上と同じ見本の CLAP で、足した param に変調が届き、範囲が変わった param の変調の量が 10 倍になることを見る。 | 中に部品を積むなどして param の数や範囲が動作中に変わる CLAP で、増えたつまみへ変調を掛けても動かない。範囲が変わったつまみは変調の深さが違う。<br>入っているものでは起きない (rescan(ALL) を出した記録が無い。VCV Rack 2 の CLAP は param が 1024 個で固定で、名前だけが変わる) | rescan(ALL) と初期化し直しのときに一覧を取り直し、発音側の表を作り直して、worker を外した間に差し替える。1 行目の値の聞き直しと同じ関数にまとめる。 (小) | C1-03 |
| 52 | VST3 | 既定が 5・7・9ch 以上の VST3 が無音になりうる | (必須) setBusArrangements を呼んだ後は ch 数を見直す。プラグインが断ったときも、自分で構成を変えていることがあるので getBusArrangement で聞き直す。<br>`vst3_pluginterfaces/vst/ivstcomponent.h:97-98`<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:188-189`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Workflow+Diagrams/Bus+Arrangement+Setting+Sequence.html`<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_VST3Common.h:613-618, 921-924` | `daw_plugin_host/src/vst3_plugin.rs:783-808` 頼む配置を今の ch 数だけから作る。5・7・9ch 以上はステレオを、4ch は四隅の配置を頼む<br>`daw_plugin_host/src/vst3_plugin.rs:1239-1271` 返事と getBusArrangement の値は記録に書くだけ<br>`daw_plugin_host/src/vst3_plugin.rs:630-633` ch 数は頼む前に読んだ値を使い続ける | 合っていない。ステレオを頼まれて受け入れたプラグインのバスは 2ch になるが、process には元の 16ch などを渡す。JUCE 製は、渡された ch 数が自分の数より多いと出力を全部消す。 | 動かした: 既定が 16ch でステレオも受ける自作の VST3 で、setBusArrangements にステレオが来てバスは 2ch になったのに、process の numChannels は 16 だった。JUCE と同じ検査を入れてあるので、ピークは 0。JUCE が消すことはソースを読んで確かめた。<br>後: 同じ形の小さな VST3 で、process の numChannels と getBusInfo の ch 数が同じで、音が出ることを見る。 | 既定が 5・7・9ch 以上で、ステレオも受ける VST3 を挿すと無音になる。ステレオ・モノラル・4・6・8ch では、頼む配置の ch 数が元と同じなので起きない。<br>入っているものでは起きない (Surge XT はステレオ)。 | 頼む配置は getBusArrangement の今の値を元にし、呼んだ後に getBusInfo を読み直した数で buffer を作る。直すのは V1-06 / V2-01 と同じ 1 か所。 (小) | V2-02 |
| 53 | CLAP / VST3 / LV2 | 窓を開く前にプラグインが出すダイアログが、本体の子にならない | (参照実装の作法) プラグインが返事待ちのダイアログを出したとき、ユーザーが見て押せる (規格ではなく自分の設計文書の決まり)。<br>`docs/plan_wayland_native.md:259` | `editor_shell/src/popup.rs:204-233` 親は本体の窓だけ。本体を知らされていなければ親なしで出す<br>`daw_plugin_host/src/main.rs:606-614` 本体の窓を知らせるのは、エディタを開く命令のときだけ<br>`daw_plugin_host/src/shell_link.rs:104-128` プラグインが起こす子プロセスのダイアログも、入れ子の画面へ向けてある | 一部合っていない。ダイアログ自体は入れ子の画面 (別スレッド) が出すので、main thread が塞がっていても表示と入力は通る作り。正しいのは次の 2 点だけ: エディタを 1 度も開いていない間は本体との親子関係が付かない。WM_TRANSIENT_FOR を親にするという文書の決まりは、普通の窓では実装されていない。ホストの run loop に頼って自分を描くダイアログが main thread を塞ぐと押せないのは、どのホストでも同じ。 | コードを読んだだけ。窓を出す確認はしていない (検査した環境には画面が無い)。<br>後: make test-wayland に、エディタを作らずに X の普通の窓を出して返事を待つ見本を足し、親が本体の窓になることとクリックが届くことを見る。 | 曲を開いた直後にプラグインが出したダイアログが、本体をクリックすると後ろへ回り、気付かないことがある。そのとき読み込みは終わらないように見える (H1-13)。<br>入っているものでは、ふつうの使い方では起きない見込み。VCV Rack 2 のエラーのダイアログは当てはまりうるが、読み込んでいない。 | 入れ子の画面が立ち上がったらすぐ本体の窓を知らせる。WM_TRANSIENT_FOR のある窓はその親にぶら下げるか、文書の方を今の実装に合わせる。 (小) | H1-12 |
| 54 | CLAP / VST3 / LV2 | 処理から戻らないプラグインに、効かない「再読込」を勧め続ける | (参照実装の作法) 前の process() が戻るまで同じ実体を並行に呼ばないのは正しい。そのうえで、ユーザーが先へ進める方法を示す。<br>`daw_plugin_host/src/main.rs:750-751` | `daw_plugin_host/src/main.rs:752-755` 戻っていなければ再読込を断る<br>`daw_gui/src/app_types.rs:878` 案内の文は「インスペクタの『再読込』で戻せます」だけ<br>`daw_plugin_host/src/quiesce.rs:66-84` device を消せば、固まった実体を手放す<br>`daw_gui/src/handler/render_wait.rs:240-250` off にした device は書き出しの拒否に数えない | 合っていない。断る動き自体は正しい。直らない操作を勧め続け、実際の出口 (off にする、消して入れ直す) を言わないのが問題。 | 動かした。process() から戻らない自作の CLAP で、再読込は 2 回とも約 2 秒待ってから「前の処理がまだ終わっていません」で断られ、焼き込みは「インスペクタの『再読込』で戻せます」と断られ続けた。曲の保存はできた。off にすると焼き込みは完了した。消して入れ直す道は読んだだけ。<br>後: process() が戻らない偽のプラグインで、再読込すると新しい実体に替わって音が出ること (または案内の文が変わること) を見る。 | 固まったプラグインの再読込を何度押しても直らず、書き出しもできないと思い込む。<br>入っているものでは起きない見込み。処理の中で止まるバグを持つプラグインだけ。 | まず案内の文を「戻らないときは off にするか、消して入れ直す」に変える。できれば再読込のときに固まった実体を手放し、最後に受け取った設定で新しく作る (設定が古いことは H1-04 の知らせで伝える)。 (小) | H1-16 |
| 55 | CLAP / VST3 / LV2 | 無効→有効の後で読み込みに失敗すると、音の抜けた書き出しができる | (参照実装の作法) 途中で音が出なくなったプラグインが残る間は書き出しを始めない (daw_01 自身の決まり)。<br>`daw_gui/src/handler/render_wait.rs:197-199` | `daw_gui/src/state/load_report.rs:68-72` 拒否するのは Lost と Unresponsive だけ<br>`daw_gui/src/handler/track_enable.rs:108-109` 無効にしたトラックの記録を捨てる<br>`daw_gui/src/handler/project.rs:1046-1056` 一覧に無ければ Lost を NotInstalled で上書きする<br>`daw_gui/src/handler/automation_lanes.rs:481-486` プラグインのプロセスが落ちると記録を捨てる | 一部合っていない。抜け穴は 2 つ残る: (A) 音が出なくなった後でトラックを無効 → 有効にし、読み込みに失敗したとき、(B) 走査し直してプラグインが一覧から消えた後に再読込したとき。3 つ目とされた (C) プロセスが落ちて起こし直した後に読み込めないときは、daw_audio が直後に「応答しない」と知らせるので拒否が効く。 | (C) は動かした: 起こし直した後の作成に失敗する自作の CLAP で、落ちた本人・別トラック・同じトラックの後ろの 3 通りを計 7 回試し、毎回、読み込みの失敗の後に「応答しません」が付いて焼き込みは断られた。(A)(B) はコードを読んだだけ (操作する口が script に無い)。<br>後: app_state のテストで、Lost の後に (A)(B) の操作と読み込みの失敗を流し、refuse_render が true のままか見る。 | 上の 2 つの順で操作すると、書き出した WAV からそのプラグインの音が抜ける。読み込みに失敗したことは、その時点の status とインスペクタの「未ロード」に出ている。<br>入っているものでは起きない見込み (初期化のやり直しと読み込みの両方に失敗する物だけ)。 | 「このセッションで鳴っていたのに今は載っていない」device の集合を、失敗の理由とは別に持ち、拒否はそれを見る。消すのは読み込みの成功・device の削除・曲の切り替えだけ。 (小) | H1-14 |
| 56 | CLAP / VST3 / LV2 | 再読込で今の設定を引き継げなくても、成功としか出ない | (参照実装の作法) 作り直すときに今の設定を引き継げなかったら知らせる (規格ではなく、設定を黙って失わないための要求)。<br>`daw_plugin_host/src/main.rs:748` | `daw_plugin_host/src/main.rs:782-790` 今の設定を取れなければログに書き、保存済みの設定で作る<br>`daw_plugin_host/src/main.rs:945-958` daw_gui へは設定を戻す側の失敗しか伝わらない | 合っていない。元の設定はもう取れないので戻す手段は無く、できるのは知らせることだけ。 | 動かした。初期化のやり直しに 2 回失敗し、設定の保存も失敗を返す自作の CLAP で再読込すると、読み込み成功の知らせだけが来て、新しい実体は最後につまみを動かした値を持たなかった。その後に出た「Plugin state 保存失敗」は、見本が新しい実体でも保存に失敗したためで、作り直しの知らせではない。<br>後: 保存だけ失敗する偽のプラグインで作り直し、「保存した時点の設定で読み込んだ」という知らせが載ることを見る。 | 再読込の後、最後に設定を取り寄せてからのつまみの変更だけが黙って戻る。<br>入っているものでは起きない見込み (初期化のやり直し 2 回と設定の保存が、続けて失敗したときだけ)。 | 読み込みの応答に「保存した時点の設定で読み込んだ」の印を足し、status に出す。H1-16 で固まった実体を手放して作り直すなら、そこでも同じ知らせが要るので一緒に直す。 (小) | H1-04 |
| 57 | CLAP | CLAP にトラックの名前・色・役割を伝えない | (任意) ホストが track-info を出すと、プラグインはトラックの名前・色・ch 数と、リターン / バス / マスターに居るかを聞ける (任意)。<br>`clap/include/clap/ext/track-info.h:7-9`<br>`clap/include/clap/ext/track-info.h:26-27` | `daw_plugin_host/src/clap_host.rs:155-192` clap.track-info/1 に null を返す | 合っていない。任意の機能で、出さないホストは規格に反しない。VST3 の IInfoListener と同じ種類の情報なので、作るなら一緒に渡す。 | 動かした。自作の CLAP が init の中で聞くと、clap.track-info/1 も draft/1 も null だった。入っている物は文字列を数えただけ: Surge XT / Surge XT Effects / VCV Rack 2 の CLAP に track-info の id がある (実際に使っているかは分からない)。<br>後: 自作の CLAP の init の中で get が名前と flags を返すことと、トラック名を変えると changed が呼ばれることを見る。 | リターンに置いたリバーブが原音入りで始まり、手で Mix を上げる必要がある。トラック名を出すプラグインではその欄が空になる。どちらも、この情報を使うプラグインに限る。<br>Surge XT / Surge XT Effects / VCV Rack 2 の CLAP が聞いてくる可能性はあるが、見える違いは確かめていない。 | プラグインを作る前にトラックの情報を渡し、get で返す。名前・色・役割が変わったら main thread で changed を呼ぶ。 (中) | C1-08 |
| 58 | VST3 | 作り直しの頼みに、動かし直すだけで「済んだ」と答える | (必須) 作り直し (kReloadComponent) を頼まれたら、完全に降ろして読み直す。できなければ「対応しない」と答えてよい。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:119`<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:118-121` | `daw_plugin_host/src/main.rs:1112` 止めて動かし直すだけ。物は作り直さない<br>`daw_plugin_host/src/vst3_host.rs:451` どの頼みにも成功と答える | 合っていない。 | 動かした。自作の VST3 から作り直しと鍵盤の割り当ての変更を頼むと、どちらも成功 (0) が返った。動かし直すだけであることは読んだだけ。<br>後:  | 中身を入れ替えた後に作り直しを頼むプラグインが、古い形のまま動き続ける。成功と答えるので、プラグインは別の手を打てない。<br>頼む製品は見つかっていない。 | 当面は作り直しと、扱わない頼みに kNotImplemented を返す。作り直しは後で足す。 (小) | V1-15, V2-13 |
| 59 | VST3 | ID や param の番号が変わった新版に、古い曲が引き継がれない | (任意) プラグインの新版が「この古い ID を置き換える」「param の番号はこう変わった」と示していれば、ホストはそれを使える。<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:193`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:193-202` | `daw_gui/src/handler/project.rs:1052` ID が無ければ「入っていない」とする<br>`daw_plugin_host/src/vst3_scan.rs:256` 置き換えの情報を読まない<br>`daw_plugin_host/src/main.rs:1112` param の番号が変わった知らせは何もしない | 合っていない。 | 読んだだけ。IRemapParamID・moduleinfo.json を使う所が無いことを検索で確かめた。<br>後:  | 作者が ID を変えた新版だけを入れると、前の曲のそのデバイスが「入っていない」になる。番号だけが変わったときは、オートメーションが効かなくなる。<br>起きる製品は見つかっていない。 | 走査で置き換えの情報を控え、ID が無いときに引く。番号の付け替えはその後。 (中) | V1-31, V2-14 |
| 60 | VST3 | プラグインの窓の中の MIDI Learn が働かない | (推奨) 手元のつまみ (CC) が動いたら、IMidiLearn を持つプラグインへ知らせる。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Host+Requirements/Index.html`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Host+Requirements/Index.html`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.6.12/IMidiLearn.html`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Host+Requirements/Index.html` | `daw_gui/src/midi/dispatch.rs:80` CC は DAW 自身の割り当てにだけ使う | 合っていない。 | 読んだだけ。IMidiLearn を使う所が無いことを検索で確かめた。<br>後:  | プラグインの窓で MIDI Learn を選んで手元のつまみを回しても覚えない。DAW 自身の MIDI Learn は使える。<br>JUCE の VST3 の部品は IMidiLearn を持たないので、Surge XT では起きない見込み。Redux と VCV Rack 2 は不明。 | CC をプラグインへ運ぶ道 (id V2-22) を作った後に足す。 (中) | V1-12, V2-24 |
| 61 | VST3 | プラグインが使える口を聞いても、答えが返らない | (推奨) プラグインは、ホストがどのインターフェースを使うかを聞ける。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Host+Requirements/Index.html`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.6.12/IPlugInterfaceSupport.html`<br>`vst3_pluginterfaces/vst/ivstpluginterfacesupport.h:30`<br>`vst3_public_sdk/samples/vst/hostchecker/source/logevents.h:176` | `daw_plugin_host/src/vst3_host.rs:64` 答えるのは IHostApplication と IRunLoop だけ | 合っていない。 | 動かした。自作の VST3 から聞くと、取れなかった。<br>後:  | 見える害は見つかっていない。SDK の検査用プラグイン hostchecker はエラーとして記録する。<br>Surge XT は JUCE 製で、これを聞かない。ほかは不明。 | 使っているインターフェースの一覧を返す物を足す。 (小) | V1-13 |
| 62 | VST3 | 画面の部品を持たない VST3 を読み込めない | (推奨) IEditController が得られないプラグインも扱い、音の部品がそれを兼ねていないかも先に確かめる。<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html`<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html`<br>`vst3_public_sdk/source/vst/hosting/plugprovider.cpp:158` | `daw_plugin_host/src/vst3_plugin.rs:586` 得られなければ読み込みをやめる。兼ねているかは、別の ID を聞いた後にしか見ない | 合っていない。 | 動かした。画面の部品を持たない自作の VST3 は読み込めなかった。兼ねているのに使えない ID を返す場合は読んだだけ。<br>後:  | 音は出せるはずのプラグインが「読み込めない」になる。<br>入っているものでは起きない。普通の製品は画面の部品を持つ。 | まず音の部品が兼ねているかを見る。無ければ param と窓なしで動かす。 (中) | V1-16 |
| 63 | VST3 | 部品どうしのつながりを切らずに片付ける | (推奨) connect でつないだ 2 つの部品は、terminate の前に disconnect する。<br>`vst3_pluginterfaces/vst/ivstmessage.h:81`<br>`vst3_public_sdk/source/vst/hosting/plugprovider.cpp:278`<br>`vst3_public_sdk/source/vst/vstcomponentbase.cpp:54` | `daw_plugin_host/src/vst3_plugin.rs:1093` controller、component の順に terminate。disconnect と setComponentHandler(null) は呼ばない | 一部合っていない。 | 読んだだけ。SDK の土台のクラスは terminate で自分から切り、JUCE の画面側も同じ土台を使う。JUCE の音の側は disconnect が来たときだけ相手を手放す。JUCE で実際に物が残るかは確かめていない。<br>後: JUCE で作った小さな VST3 で、挿す・消すを繰り返して部品の解放を数える。 | 見える害は見つかっていない。相手を手放さない物では、デバイスを消した後にメモリが残りうる。<br>JUCE 製 (Surge XT) で残るかは未確認。落ちる例は無い。 | terminate の前に、両方の disconnect と setComponentHandler(null) を呼ぶ。 (小) | V1-17 |
| 64 | VST3 | 読み込みに途中で失敗したとき、音の部品の後始末が抜ける | (必須) initialize が成功した部品は、手放す前に terminate を呼ぶ。<br>`vst3_pluginterfaces/base/ipluginbase.h:49`<br>`vst3_pluginterfaces/base/ipluginbase.h:40-44` | `daw_plugin_host/src/vst3_plugin.rs:571` 画面の部品の生成や initialize に失敗すると、音の部品を terminate せずに手放す | 合っていない。 | 動かした。画面の部品が無い版と、その initialize が失敗する版の自作の VST3 で、terminate が呼ばれないまま音の部品が破棄された。<br>後:  | 読み込めなかったプラグインのスレッドなどが残りうる。それで落ちるかは推測で、確かめていない。<br>入っているものでは起きない。読み込みに失敗したときだけの話。 | 途中で抜けるときも terminate を通るよう、後始末を持つ型に入れる。 (小) | V1-18 |
| 65 | VST3 | 名前を Unicode だけで登録した VST3 が一覧に出ない | (参照実装の作法) クラスの情報は Unicode 版 (IPluginFactory3) から先に聞き、無ければ古い聞き方に戻る。<br>`vst3_public_sdk/source/vst/hosting/module.cpp:139`<br>`vst3_public_sdk/source/main/pluginfactory.cpp:188`<br>`vst3_public_sdk/samples/vst/utf16name/source/utf16nameentry.cpp:44` | `daw_plugin_host/src/vst3_scan.rs:256` getClassInfo が失敗したクラスを飛ばす<br>`daw_plugin_host/src/vst3_plugin.rs:510` 読み込みの側も同じ | 合っていない。 | 動かした。Unicode でだけ答える自作の VST3 は、走査の結果に 1 件も出なかった。<br>後:  | 日本語などの名前で登録した VST3 が、入れても一覧に出ない。<br>入っているものでは起きない。SDK で Unicode の登録を使うのは見本の utf16name だけ。 | getClassInfoUnicode、getClassInfo2、getClassInfo の順に聞く。読み込みの側も揃える。 (小) | V1-19 |
| 66 | VST3 | VCV Rack 2 の作者の欄が空になる (VST3) | (参照実装の作法) クラスごとの作者名が空なら、ファイル全体の作者名 (getFactoryInfo) を使う。<br>`vst3_pluginterfaces/base/ipluginbase.h:249`<br>`vst3_public_sdk/source/vst/hosting/module.cpp:150` | `daw_plugin_host/src/vst3_scan.rs:256` クラスの作者名だけを見る。getFactoryInfo を呼ばない | 合っていない。 | 動かした。ファイル全体の作者名だけを持つ自作の VST3 で、作者名が空になった。いまのプラグインの一覧のファイルでも、VCV Rack 2 と VCV Rack 2 FX の VST3 は作者名が無い。<br>後:  | 一覧で作者が空になり、作者名では探せない。名前に VCV が入っているので「vcv」では見つかる。<br>VCV Rack 2、VCV Rack 2 FX の VST3。 | 空なら getFactoryInfo の作者名を入れる。 (小) | V1-20 |
| 67 | VST3 | VST3 の窓でホイールを回しても、オートメーションに録れない | (必須) つまみを掴んだ知らせ (beginEdit) の無い値の変更も受け、終わりは時間で判断する。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Parameters+Automation/Index.html` | `daw_gui/src/handler/param_gesture.rs:165` 掴んだ扱いを補うのは CLAP だけ。VST3 で補わない理由の注釈がある | 一部合っていない。 | 読んだだけ。値そのものは音と画面に届く。<br>後:  | beginEdit を呼ばないプラグインでは、窓での操作が Touch / Latch の録音に入らない。音は変わる。<br>起きる製品は見つかっていない。JUCE の部品は beginEdit を送れるが、呼ぶかはプラグイン次第。 | 最後の変更から決まった時間で「離した」とみなす。プリセットの切り替えと区別する方法を先に決める。 (中)<br>決めること: 掴んだ知らせの無い変更を録音に入れるか。入れると、プリセットの切り替えで全 param が録れてしまう恐れがある。 | V1-23 |
| 68 | VST3 / CLAP / LV2 | オートメーションに向かないと宣言された param にもレーンを作れる | (推奨) オートメーションできる印の無い param には、レーンを作らせない。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:73`<br>`vst3_dev_portal_pages/pages/FAQ/Hosting.html` | `daw_plugin_host/src/vst3_plugin.rs:969` 印は daw_gui まで届く<br>`daw_gui/src/handler/automation_lanes.rs:10` レーンを作るとき印を見ない<br>`daw_plugin_host/src/clap_plugin.rs:1279` CLAP の印も同じ。LV2 も印は届く | 合っていない。 | 読んだだけ。印を読む所はスクリプト用の一覧 (daw_gui/src/script/tabs.rs) だけだった。<br>後:  | 動かすと重い param にもレーンを書けて、再生中に音が途切れうる。<br>印の無い param を持つプラグインなら起きうる。音が途切れる例は確かめていない。 | レーンを作る候補から外す。既にあるレーンは残す。 (小)<br>決めること: 候補から消すか、灰色で出すか。 | V1-24 |
| 69 | VST3 | プラグイン自身のバイパスを使わず、いつも処理を止める | (任意) バイパス用の param があるプラグインは、自分でバイパスを扱える。無ければホストが処理を止める。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Parameters+Automation/Index.html`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:99` | `daw_audio/src/graph/program_build.rs:101` バイパス中のデバイスは処理しない<br>`daw_plugin_host/src/vst3_plugin.rs:950` バイパス用の param の印を daw_gui へ伝えない | 一部合っていない。 | 読んだだけ。<br>後:  | リバーブなどをバイパスした瞬間に、残っていた余韻が切れる。<br>バイパス用の param を持つ VST3。実物では確かめていない。 | 印を伝え、ある物ではその param を動かして処理は続ける。 (中)<br>決めること: DAW のバイパスを、プラグイン自身のバイパスに任せるか。任せると余韻は残るが、CPU は減らない。 | V1-25 |
| 70 | VST3 | ホストに物を作らせる口が、頼まれた型を確かめない | (参照実装の作法) IHostApplication::createInstance は、作る物と受け取る型の両方を見て、作れなければ *obj を null にする。<br>`vst3_public_sdk/source/vst/hosting/hostclasses.cpp:43`<br>`vst3_public_sdk/source/vst/hosting/hostclasses.cpp:58` | `daw_plugin_host/src/vst3_host.rs:90` 受け取る型を見ない。失敗のとき *obj に触らない | 合っていない。 | 動かした。IMessage を IAttributeList として頼むと成功が返り、違う物が渡った。知らない ID では失敗を返すが、*obj は元のままだった。<br>後:  | 間違った頼み方をするプラグインが落ちうる。<br>入っているものでは起きない。SDK と JUCE は両方に同じ ID を渡す。 | 両方を比べ、初めに *obj を null にする。 (小) | V1-28 |
| 71 | VST3 | 処理の開始に「失敗」と答えるだけの VST3 が読み込めない | (参照実装の作法) setProcessing の戻り値は当てにしない。見本のホストは見ずに進む。<br>`vst3_public_sdk/samples/vst-hosting/audiohost/source/media/audioclient.cpp:349`<br>`vst3_public_sdk/source/vst/vstaudioeffect.cpp:166`<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:343`<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:313-315`<br>`vst3_public_sdk/source/vst/vstaudioeffect.cpp:164-167` | `daw_plugin_host/src/vst3_plugin.rs:1331` 成功と「未対応」のほかは、読み込みの失敗にする<br>`daw_plugin_host/src/vst3_plugin.rs:1274` 32bit を使えるかは聞かず、setupProcessing の結果で判断する | 合っていない。 | 動かした。setProcessing(true) に kResultFalse を返すだけの自作の VST3 は、読み込みが取り消された。32bit の件は読んだだけ。<br>後:  | 音は出せるはずのプラグインが「読み込めない」になる。<br>Surge XT では起きない (JUCE はいつも成功を返す)。ほかの例は見つかっていない。 | ログに残して先へ進む。 (小) | V1-29, V2-33 |
| 72 | VST3 | 「一覧を控えるな」「降ろすな」という VST3 の印を見ない | (推奨) クラスの一覧が変わる物は控えを使わず、降ろさないでほしい物はプロセスの終わりまで残す。<br>`vst3_pluginterfaces/base/ipluginbase.h:71`<br>`vst3_pluginterfaces/base/ipluginbase.h:79` | `daw_plugin_host/src/vst3_scan.rs:256` getFactoryInfo を呼ばず、印を見ない<br>`daw_plugin_host/src/module_cache.rs:90` 最後の 1 つを消すと必ず降ろす | 合っていない。 | 読んだだけ。<br>後:  | 中身が増減するプラグイン集では、手で走査し直すまで増えた物が出ない。降ろさないでほしい物で落ちるかは推測。<br>入っているものでは起きない見込み (印の有無は確かめていない)。Waves の WaveShell が例に挙がるが未確認。 | 走査で印を控え、「降ろすな」の物は降ろさない。 (小) | V1-30 |
| 73 | VST3 | 任意のインターフェースと時刻の項目に応えていない | (任意) 右クリックのメニュー、トラック名の通知、保存の種類の通知、音が出るまでの遅れなど、ホストが選んで対応する口。<br>`vst3_pluginterfaces/vst/ivstcontextmenu.h:124`<br>`vst3_pluginterfaces/vst/ivstchannelcontextinfo.h:155`<br>`vst3_pluginterfaces/vst/ivstattributes.h:135`<br>`vst3_pluginterfaces/base/ibstream.h:72`<br>`vst3_pluginterfaces/vst/ivstprocesscontext.h:126` | `daw_plugin_host/src/vst3_host.rs:366` ホスト側で持つのは IComponentHandler、IComponentHandler2、IUnitHandler だけ<br>`daw_plugin_host/src/vst3_stream.rs:178` 保存と復元の流れは IBStream だけ<br>`daw_plugin_host/src/vst3_plugin.rs:1540` プラグイン側で使う任意の口は、表示の倍率と鍵盤の名前だけ<br>`daw_plugin_host/src/vst3_plugin.rs:266` システム時刻・映像の時刻・和音・MIDI クロックは渡さない | 合っていない。V2-21 (必要な時刻の項目を聞く) は、いつも全部渡しているので害が無い。V1-27 (大きさを聞く口) は読み込みがわずかに遅いだけ。V2-30 の「メーターが約 100ms 早く動く」は推測のまま。 | 自作の VST3 から聞き、IComponentHandler3、IUnitHandler2、IProgress、IComponentHandlerBusActivation、IComponentHandlerSystemTime、IStreamAttributes、ISizeableStream が取れないことを動かして確かめた。ほかは使う所が無いことを読んだだけ。<br>後:  | プラグインの窓の右クリックに DAW の項目が出ない。トラック名と色が窓に出ない。どれも音は変わらない。<br>JUCE 製 (Surge XT) は、右クリックのメニューとトラック名の口を使える作り。窓でどう見えるかは確かめていない。 | 必要になった物から足す。役に立つのは、トラック名の通知と右クリックのメニュー。 (大)<br>決めること: プラグインの窓の右クリックに、レーンの作成と MIDI Learn を出すか。 | V1-26, V1-27, V1-32, V1-33, V2-20, V2-21, V2-30 |
| 74 | VST3 | VST3 が持つプログラムの一覧を、DAW の側に名前で出せない | (推奨) プログラムの一覧を持つプラグインでは、ホストも一覧と今の選択を表示できるようにする。<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Presets+Program+Lists/Index.html`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:94` | `daw_plugin_host/src/vst3_units.rs:21` 一覧は鍵盤の名前のためだけに読む<br>`daw_plugin_host/src/vst3_plugin.rs:950` プログラム切り替えの印を daw_gui へ伝えない | 合っていない。 | 読んだだけ。<br>後:  | プログラムの一覧だけを持つプラグインでは、DAW の側で 0 から 1 の数字を動かして選ぶことになる。窓のある物は窓で選べる。<br>確かめていない。入っている物はどれも窓を持つ。 | 印と一覧を daw_gui へ伝え、名前で選べるようにする。 (中)<br>決めること: プログラムの一覧をどこに出すか。 | V1-09 |
| 75 | VST3 | チャンネル数を、プラグインの今の形のままでしか頼まない | (任意) ホストは使いたいチャンネルの形を提案し、プラグインは受けるか近い物に変える。<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:273-298`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.0.0/Multiple+Dynamic+IO.html` | `daw_plugin_host/src/vst3_plugin.rs:782` 今のチャンネル数と同じ形だけを頼む<br>`daw_plugin_host/src/process_scaffold.rs:48` 入力が 1 つなら左だけを渡す | 一部合っていない。 | 読んだだけ。右が消えることは id C2-10 が CLAP と LV2 で動かして確かめ、VST3 も同じ関数を通る。<br>後:  | 初めの形がモノラルで、ステレオにもなれる VST3 を挿すと、右の音が消える。<br>入っているものでは起きない見込み。Surge XT はステレオ。 | main の入出力にステレオを提案し、断られたら今の形に戻す。 (中) | V2-03 |
| 76 | VST3 | ループしても戻らないはずの時刻が、ループの頭に戻る | (必須) continousTimeSamples は、ループで戻らない時刻。渡すときだけ印を立てる。<br>`vst3_pluginterfaces/vst/ivstprocesscontext.h:127`<br>`vst3_public_sdk/samples/vst-hosting/audiohost/source/media/audioclient.cpp:268`<br>`vst3_public_sdk/samples/vst/hostchecker/source/logevents.h:82` | `daw_plugin_host/src/vst3_plugin.rs:266` 曲の位置と同じ値を入れ、有効の印を立てる | 合っていない。 | 動かした。ループの折り返しで、曲の位置が 23552 から 0 になったとき、この時刻も 0 に戻り、有効の印が立っていた。<br>後:  | この時刻で揺れなどを作るプラグインが、ループの頭で跳ぶ。<br>Surge XT では起きない (JUCE はこの時刻を使わない)。使う製品は見つかっていない。 | 再生した分だけ進む時刻を別に数えて渡す。すぐ直すなら印を立てない。 (小) | V2-18 |
| 77 | VST3 / CLAP | 録音中であることを VST3 と CLAP に伝えない | (推奨) 録音中は、時刻の情報に録音中の印を立てる。<br>`vst3_pluginterfaces/vst/ivstprocesscontext.h:104`<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:3190` | `daw_plugin_host/src/vst3_plugin.rs:278` 立てるのは再生中とループ中だけ<br>`common/src/process_data.rs` 録音中かどうかを運ぶ項目が無い | 合っていない。 | VST3 は動かした。録音を始めても印は一度も立たなかった。CLAP は印を扱う所が無いことを検索で確かめただけ。<br>後:  | 録音中だけ動きを変えるプラグイン (ルーパーなど) が、録音に気付かない。<br>起きる製品は見つかっていない。 | 録音中かどうかを process の情報に足し、VST3 と CLAP の印に写す。 (小) | V2-19 |
| 78 | VST3 | ノートごとの変調が、VST3 の音源では黙って効かない | (任意) ノートごとの音量・定位・音程などは、NoteExpressionValueEvent で渡せる。<br>`vst3_pluginterfaces/vst/ivstnoteexpression.h:114-121`<br>`vst3_pluginterfaces/vst/ivstphysicalui.h:86-96` | `daw_plugin_host/src/vst3_params.rs:278` ノートごとの変調を捨てる | 合っていない。 | 読んだだけ。<br>後:  | CLAP の音源で効くノートごとの変調が、VST3 の音源では何も言わずに効かない。<br>VST3 の音源を使い、ノートごとの変調を掛けたとき。Surge XT は CLAP 版なら効く作り (確かめていない)。 | まず画面で「VST3 では効かない」と示す。対応は、音量・定位・音程など決まった種類から。 (大)<br>決めること: 効かない組み合わせを画面でどう示すか。 | V2-23 |
| 79 | VST3 | VST3 が出す CC・ピッチベンド・チャンネルが、次の音源に届かない | (任意) プラグインはノートのほかに、CC や鍵ごとの圧力なども出せる。<br>`vst3_pluginterfaces/vst/ivstevents.h:127`<br>`vst3_pluginterfaces/vst/ivstevents.h:170` | `daw_plugin_host/src/vst3_plugin.rs:1829` ノートの on と off だけを読み、チャンネルなどは捨てる | 合っていない。 | 読んだだけ。JUCE の部品が CC やピッチベンドを VST3 の出力に変えることも、公開のソースで確かめた。<br>後:  | MIDI エフェクトの VST3 が作ったビブラートやチャンネル分けが、後ろの音源で消える。<br>MIDI を出す VST3 を、音源の前に挿したとき。入っている物では確かめていない。 | CC などを運ぶ道 (id V2-22) を作るとき、出力の側も一緒に通す。 (中) | V2-25 |
| 80 | VST3 | 17 本目からの出力と、3 チャンネル目からの音が消える | (必須) 宣言された入出力は全部、番号を合わせて渡す。<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:219-221`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.0.0/Multiple+Dynamic+IO.html` | `common/src/process_data.rs:53` 使えるのは追加の入力 2 本、追加の出力 16 本、各 2 チャンネルまで<br>`daw_plugin_host/src/process_server.rs:1068` 各バスの先頭の 2 チャンネルだけを取り出す<br>`daw_plugin_host/src/vst3_plugin.rs:811` main は最初の kMain、追加は 2 番目から後ろと数える | 一部合っていない。 | 読んだだけ。プラグインには全部のバスを渡していて、失われるのは DAW へ取り出すとき。<br>後:  | 出力の多いドラム音源などで、上限を超えた出力の音が消える。5.1ch の出力は前の左右だけが鳴る。<br>入っている物で超えるかは確かめていない。 | まず、上限を超えたことを画面に出す。本数を増やすのは要る物が出てから。 (小) | V2-27 |
| 81 | VST3 | 先に描いておく処理を、実時間の処理と伝えている | (推奨) 実時間とずらして描くときは kPrefetch と伝え、IPrefetchableSupport で断るプラグインには使わない。<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:129-132`<br>`vst3_pluginterfaces/vst/ivstprefetchablesupport.h:56-58` | `docs/plan_anticipative_render.md:53` 再生中は約 100ms 先まで描く<br>`daw_plugin_host/src/vst3_plugin.rs:296` 先に描くときも kRealtime と伝える | 一部合っていない。 | 読んだだけ。<br>後:  | 見える害は見つかっていない。外の機器と時刻を合わせるプラグインでは、ずれうる。<br>入っているものでは起きない見込み。JUCE の VST3 の部品は IPrefetchableSupport を持たない。 | 断るプラグインのあるトラックは先に描かない。 (中) | V2-28 |
| 82 | VST3 | イベントの曲の中の位置と、生の演奏の印がいつも 0 | (推奨) イベントには曲の中の位置、手で弾いた印、離す強さを入れられる。<br>`vst3_pluginterfaces/vst/ivstevents.h:146-152`<br>`vst3_public_sdk/samples/vst/hostchecker/source/eventlistcheck.cpp:51-61`<br>`vst3_pluginterfaces/vst/ivstevents.h:61` | `daw_plugin_host/src/vst3_plugin.rs:1774` 位置は 0、印は 0<br>`daw_plugin_host/src/vst3_plugin.rs:1798` 離す強さは 0<br>`daw_plugin_host/src/process_server.rs:999` 時刻で並べ替える。同じ時刻の順を保つ約束の無い方法 | 一部合っていない。 | 動かした。届いたイベントの位置と印は 0 で、同じ時刻では note-off が note-on の先に来た。並べ替えの方法だけを取り出し、時刻順に並んだ 1〜256 件で試すと、順が入れ替わった例は 0 件。<br>後:  | 見える害は見つかっていない。<br>入っているものでは起きない。位置を使う製品は見つかっていない。 | 位置と印を入れる。並べ替えは順を保つ方法にしておくと安心。 (小) | V2-31 |
| 83 | VST3 | 処理に失敗した VST3 の古い音が、繰り返し鳴り続ける | (参照実装の作法) process が失敗を返したら、出力を使わない。イベントが入らなければ、入らなかったと答える。<br>`vst3_public_sdk/samples/vst-hosting/audiohost/source/media/audioclient.cpp:282-283`<br>`vst3_public_sdk/source/vst/hosting/eventlist.cpp:65-74` | `daw_plugin_host/src/vst3_plugin.rs:322` 失敗を控えるが、成功として返す<br>`daw_plugin_host/src/process_server.rs:1068` 出力をそのまま写す。前もって消していない<br>`daw_plugin_host/src/vst3_events.rs:147` 4096 件を超えた分は捨てるが、成功と答える | 合っていない。 | 動かした。途中から失敗を返して何も書かない自作の VST3 で、その後もピークが 0.5 のままだった。大量のイベントの分は読んだだけ。<br>後: 途中から失敗を返す自作の VST3 で、トラックのピークが 0 になるか見る。 | 同じ短い音がブザーのように鳴り続け、画面には何も出ない。止めるまで続く。<br>失敗を返す場面は見つかっていない。 | 失敗したら出力を無音にし、1 度だけ知らせる。CLAP の同じ件 (A の行 C2-03) と一緒に直す。 (小) | V2-32 |
| 84 | VST3 | 動いていないオートメーションの値も、毎回プラグインへ送る | (推奨) 実際に変わった param だけを渡す。<br>`vst3_pluginterfaces/vst/ivstparameterchanges.h:117-118`<br>`vst3_pluginterfaces/vst/ivstparameterchanges.h:49-51` | `daw_audio/src/automation.rs:415` レーンのある param の値を、毎 buffer の頭に送る | 合っていない。 | 動かした。値が一定の間も、毎 buffer の頭に同じ値の点が届いた。<br>後:  | 音は変わらない。プラグインの側で値を受け取る手間が、少し増えるだけ。<br>レーンのある VST3 すべて。JUCE 製は同じ値なら何もしない。 | 前の buffer の終わりと同じ値なら送らない。再生の開始と位置の移動のときは送る。 (小) | V2-39 |
| 85 | VST3 | 使うプラグイン側の口をプラグインに教えない | (推奨) ホストは initialize の context で、どのプラグイン側 interface を使うかを答える。ヘッダは任意、portal は最低要件の一覧に載せる。<br>`vst3_pluginterfaces/vst/ivstpluginterfacesupport.h:32-33`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Host+Requirements/Index.html`<br>`vst3_public_sdk/source/vst/hosting/pluginterfacesupport.cpp:31-89` | `daw_plugin_host/src/vst3_host.rs:63-65` context の Interfaces は IHostApplication と IRunLoop だけ | 合っていない。initialize の context に IPlugInterfaceSupport が無い。ヘッダは任意、dev portal は「ホストの最低要件」に載せている。 | 読んだだけ。JUCE のプラグイン側は使っていない (検索)。SDK では HostChecker と note_expression_synth の見本が聞く。HostChecker は無いとエラー扱いの印を出す。<br>後: SDK の HostChecker を読み込み、IPlugInterfaceSupport の項を見る。 | IMidiMapping などを使うホストかを聞いて動きを変えるプラグインが、「使わない」とみなして別の動きを選びうる。実物は見つかっていない。<br>入っているものでは起きない | 使っているプラグイン側の口の一覧を返す object を context に足す。 (小) | V3-05 |
| 86 | CLAP / VST3 | プラグインの右クリックに DAW の項目が出ない | (任意) プラグインの右クリックで、ホストの項目を持つメニューを出す口。<br>`vst3_pluginterfaces/vst/ivstcontextmenu.h:51`<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_VST3PluginFormatImpl.h:574`<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:1927-1930`<br>`clap/include/clap/ext/context-menu.h:5-6` | `daw_plugin_host/src/vst3_host.rs:366` Interfaces に IComponentHandler3 が無い<br>`daw_plugin_host/src/clap_host.rs:167-191` 一覧に無い<br>`daw_plugin_host/src/clap_plugin.rs:549-580` プラグイン側の context-menu も問い合わせない | 合っていない。両形式とも、ホストのメニューを混ぜる口を持っていない。どちらも任意の口で、規格違反ではない。 | CLAP は自作プラグインで get_extension("clap.context-menu/1") が null を返すことを確かめた。VST3 は読んだだけ (JUCE のプラグイン側は口が無ければホストのメニュー無しで進む)。<br>後: エディタの中のつまみを右クリックし、ホストの項目 (オートメーションのレーンを作るなど) が出るかを見る。 | プラグインの画面のつまみを右クリックしても、DAW の項目 (オートメーションを出す、変調を付ける) が並ばない。プラグイン自身のメニューは出る。<br>Surge XT も、使うなら自分の項目だけになる (実物では見ていない) | VST3 の createContextMenu と CLAP の populate / perform を、同じ「このつまみに対する DAW の項目」の一覧につなぐ。 (中)<br>決めること: プラグインの画面のつまみの右クリックに、DAW の項目を出すか。出すなら何を並べるか (オートメーションを出す / 変調を付ける など)。 | V3-06, C3-14 |
| 87 | VST3 | VST3 にトラックの名前と色が伝わらない | (推奨) プラグインが IInfoListener を持てば、ホストはトラックの名前・色などを変わるたびに知らせる。<br>`vst3_pluginterfaces/vst/ivstchannelcontextinfo.h:50`<br>`JUCE/modules/juce_audio_plugin_client/juce_audio_plugin_client_VST3.cpp:841` | `daw_plugin_host/src/vst3_plugin.rs:579-626` load の間に IInfoListener を引く所が無い (crate 全体にも無い) | 合っていない。文は「持っていれば、ホストは呼ぶ」だが、一度も呼ばない。 | 読んだだけ。IInfoListener を引く所はソース全体に無い。JUCE は、プラグイン側が口を持ち、ホスト側も送っている。<br>後: トラック名を出すプラグイン (JUCE の updateTrackProperties を使うもの) を挿し、名前を見る。 | トラックの名前や色を画面に出すプラグインで、空か既定のままになる。音への影響は無い。<br>いま入っているものでは確かめていない (Surge XT が使うかは未確認) | controller が IInfoListener を持てば、読み込みの後と、トラックの名前・色が変わったときに setChannelContextInfos で渡す。CLAP の track-info (C1-08) と同じ所から送る。 (中) | V3-07 |
| 88 | VST3 | VST3 の画面にキーと focus を渡す口を呼ばない | (必須) ホストはキーを onKeyDown / onKeyUp で view に渡す。view は自分でキーを読んではならない。onWheel / onFocus もホストから。<br>`vst3_pluginterfaces/gui/iplugview.h:126-130`<br>`vst3_pluginterfaces/gui/iplugview.h:181-182`<br>`JUCE/modules/juce_audio_processors/format_types/juce_VST3PluginFormat.cpp:307-308` | `daw_plugin_host/src/editor_keys.rs:4-19` 渡さない理由と、ホストが先に取るキーの方針<br>`daw_plugin_host/src/editor_window.rs:737-760` 転送するキーだけ passive grab で取る | 一部合っていない。キーを渡さないのは意図的で、Linux の実際の慣習どおり。食い違いとして残るのは onFocus だけ (JUCE のホストは呼ぶ)。onWheel は X から直接届くので要らない。 | 読んだだけ。見本の editorhost と JUCE のホストもキーは渡さず、JUCE も VSTGUI も X から直接キーを読む。SDK の view の onFocus の既定は何もせず kResultFalse。<br>後: 規格どおり onKeyDown だけを読むプラグインで、文字の欄に打つ。 | 規格の文どおり、ホストからのキーだけを待つ VST3 では、エディタの中で文字を打てない。該当する実物は見つかっていない。<br>入っているものでは起きない | キーは今のままでよい。onFocus は、容れ物が focus を得た / 失ったときに呼ぶ 1 か所を足す (V3-10・C3-04 と一緒に)。 (小) | V3-08 |
| 89 | VST3 | 画面を閉じた後の中身の変更が未保存にならない | (推奨) setDirty(true) を受けたら、終わる前に保存を勧める。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:311-314` | `daw_plugin_host/src/vst3_host.rs:372-377` report_user_change へ<br>`daw_plugin_host/src/user_edit.rs:15-23` エディタが開いていて、直前 2 秒に入力があるときだけ数える | 合っていない。「開いただけ・再生しただけで未保存になる」のを避けるための意図的な絞り込み。その分、明示の申告も落ちる。 | 読んだだけ。setDirty(true) は、エディタが開いていて直前 2 秒に入力があるときだけ数える。閉じるときに中身を比べる仕組みがあり、画面で触ったプラグインの遅い変更はそこで拾う。<br>後: エディタを閉じた後に setDirty(true) を呼ぶプラグインで、曲が未保存になるかを見る。 | エディタを閉じた後に中身が変わるプラグイン (外の機器から変えたなど) では未保存の印が付かず、確認なしで閉じると失われる。稀。<br>該当する実物は確かめていない | 読み込みの直後を除き、setDirty(true) と CLAP の mark_dirty は入力の有無によらず数える案を検討する。VST3 の restartComponent や rescan は今のまま。 (小)<br>決めること: プラグインが自分から「変わった」と申告したら、操作していなくても未保存の印を付けてよいか。 | V3-11 |
| 90 | CLAP / VST3 | プラグイン側から画面を開く頼みが効かない | (必須) プラグインの求めで、次に開けるときにエディタを開く。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:316-320`<br>`clap/include/clap/ext/gui.h:229-237`<br>`clap/include/clap/ext/gui.h:31-32`<br>`clap/include/clap/ext/gui.h:206-207` | `daw_plugin_host/src/vst3_host.rs:379-382` kNotImplemented を返す<br>`daw_plugin_host/src/clap_host.rs:417-434` 通知を積んで常に true<br>`daw_plugin_host/src/editor_host.rs:292-302` 窓が無ければ何もしない。あれば容れ物を map / unmap するだけで、プラグインの gui.show / hide は呼ばず、daw_gui にも知らせない<br>`daw_gui/src/handler/devices.rs:577-598` GUI ボタンは daw_gui の「開いている」の記録で開く / 閉じるを決める | 合っていない。CLAP の request_show は、窓が無いときも true を返して何もしない。request_hide は容れ物だけを隠し、プラグインにも daw_gui にも伝えない。VST3 の requestOpenEditor は kNotImplemented を返す (任意の口で、JUCE のホストも断る)。 | CLAP は動かした。閉じた状態の request_show は true を返し、2 秒待っても画面は作られなかった。開いた状態の request_hide も true を返すが、gui.hide は呼ばれなかった。GUI ボタンが 2 回要ることと VST3 は、読んだだけ。<br>後: requestOpenEditor を呼ぶプラグインで見る。 | 外の機器のボタンなど、プラグイン側から画面を出す操作が効かない。プラグインが自分で画面を隠した後は、GUI ボタンを 2 回押さないと出てこない。<br>該当する実物は確かめていない | 閉じているときの頼みは daw_gui へ伝えて開く (または行に印を出す)。隠す頼みは、画面を閉じる処理に合流させる。 (中)<br>決めること: プラグインが頼んだら、窓を開いてよいか。それとも行に「画面を開いてほしい」の印だけを出すか。 | V3-12, C3-07 |
| 91 | VST3 | 同時に動かした 2 つの値の時刻が録音でずれうる | (推奨) startGroupEdit から finishGroupEdit までの編集を、同じ時刻として扱う。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:323-328` | `daw_plugin_host/src/vst3_host.rs:384-391` 何もせず kResultOk を返す | 合っていない。「した」と答えるのに、時刻をそろえていない。 | 読んだだけ。startGroupEdit は何もせず kResultOk を返す。VSTGUI の XY パッドはこれを呼ぶ。JUCE のホストは kResultFalse を返す。<br>後: XY パッドを動かして録音し、2 本のレーンの点の時刻を比べる。 | XY パッドを動かして録ると、2 本のレーンの点の時刻がわずかにずれることがある (推測。ずれの大きさは測っていない)。<br>いま入っているものでは起きない (JUCE は呼ばない) | start から finish まで、同じ時刻で値を記録する。しないなら kResultFalse を返す。 (小) | V3-13 |
| 92 | VST3 | プログラムの名前を変えても古い表示が残る | (推奨) notifyUnitSelection と notifyProgramListChange を受けて、ホストの表示を直す。<br>`vst3_pluginterfaces/vst/ivstunits.h:67-98` | `daw_plugin_host/src/vst3_host.rs:394-407` 選択は何もしない、プログラムの一覧の変化は鍵盤の名前だけを取り直す | 合っていない。知らせは受けているが、使うのは鍵盤の名前だけ。notifyUnitSelection は画面に使い道が無いので、何もしなくてよい。 | 読んだだけ。notifyProgramListChange で取り直すのは鍵盤の名前だけ。JUCE のプラグイン側はこの知らせを出さない (検索)。<br>後: プログラムの一覧を持つ VST3 で名前を変え、DAW のパラメータの表示を見る。 | プログラムを選ぶつまみの値の表示が、古い名前のまま残ることがある。<br>いま入っているものでは起きない | つまみの一覧の取り直し (V2-12 の直し) に合流させる。 (小) | V3-14 |
| 93 | CLAP / VST3 | 任意の口が無い (進み具合・再生の頼みなど) | (任意) どれもホストが持ってよい任意の口。無いとき、プラグインは自分の方法で動く。<br>`vst3_pluginterfaces/vst/ivstunits.h:104-127`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:341-376`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.6.8/IComponentHandlerBusActivation.html`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:738-742`<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:380-392`<br>`vst3_pluginterfaces/vst/ivsttransportcontrol.h:84-98`<br>`vst3_pluginterfaces/vst/ivstattributes.h:88-92`<br>`vst3_pluginterfaces/vst/ivstautomationstate.h:37`<br>`vst3_pluginterfaces/vst/ivstplugview.h:32-50`<br>`clap/include/clap/ext/thread-pool.h:9-11`<br>`clap/include/clap/ext/thread-pool.h:38-39`<br>`clap/include/clap/ext/event-registry.h:12-17` | `daw_plugin_host/src/vst3_host.rs:366` Interfaces に無い<br>`daw_plugin_host/src/vst3_host.rs:366` Interfaces に無い<br>`daw_plugin_host/src/vst3_plugin.rs:1287-1297` 全部の bus を最初から有効にする<br>`daw_plugin_host/src/vst3_host.rs:366` Interfaces に無い<br>`daw_plugin_host/src/vst3_host.rs:366` Interfaces に無い<br>`daw_plugin_host/src/vst3_host.rs:366` Interfaces に無い<br>`daw_plugin_host/src/vst3_stream.rs:73-75` 書き込みの stream は IBStream だけ<br>`daw_plugin_host/src/vst3_stream.rs:178-180` 読み込みの stream も同じ<br>`daw_plugin_host/src/vst3_plugin.rs:579-626` 引いていない (crate 全体にも無い)<br>`daw_plugin_host/src/vst3_plugin.rs:1554-1560` view から引くのは大きさに関わるものだけ<br>`daw_plugin_host/src/clap_host.rs:167-191` 一覧に無い<br>`daw_plugin_host/src/clap_host.rs:167-191` 一覧に無い | 合っていない。無い口: IUnitHandler2、IComponentHandlerBusActivation、IComponentHandlerSystemTime、IProgress、ITransportControl、IStreamAttributes、IAutomationState、IParameterFinder、clap.thread-pool、clap.event-registry。どれも規格が「無くてよい」としている。bus は最初から全部有効にしているので、「有効にして」の頼みは要らない。 | CLAP の thread-pool と event-registry は、自作プラグインの get_extension が null を返すことを確かめた。VST3 の分は読んだだけ (検索で 0 件)。<br>後: HostChecker (VST3) と、get_extension を順に聞く小さな CLAP で一覧を取る。 | 音や操作は壊れない。大きなサンプルの読み込みの進み具合が見えない (IProgress)、プラグインの再生ボタンで DAW が動かない (ITransportControl)、使わない出力を止められない (IComponentHandlerBusActivation)、声ごとの処理をホストのスレッドに分けられない (thread-pool) など。<br>使っている実物は確かめていない。無くても動く作りが普通 | 必要になったものから足す。先に効くのは IProgress (読み込み中の表示) と thread-pool。event-registry を足すなら、常に false と UINT16_MAX を返すだけ。 (中) | V3-15, V3-16, V3-17, V3-18, V3-19, V3-21, V3-22, V3-23, C3-13, C3-15 |
| 94 | CLAP / VST3 | Wayland や webview だけの画面は開けない | (任意) Wayland で画面を作るプラグインのための、ホストの compositor への口 (3.8.0、試し)。<br>`vst3_pluginterfaces/gui/iplugview.h:81-85`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.8.0/IWaylandHost.html`<br>`clap/include/clap/ext/draft/webview.h:18-19` | `daw_plugin_host/src/vst3_host.rs:90-121` createInstance が作るのは IMessage と IAttributeList だけ<br>`daw_plugin_host/src/vst3_enums.rs:50` X11EmbedWindowID だけを聞く<br>`docs/plan_wayland_native.md:1000-1010` 実物が出るまで待つ (P9)<br>`daw_plugin_host/src/clap_host.rs:19-21` GUI の api は x11 だけ | 合っていない。どちらも試し・草案の段階の口で、ホストの義務ではない。 | 読んだだけ。VST3 は X11EmbedWindowID だけ、CLAP は x11 だけを聞く。<br>後: WaylandSurfaceID だけを受けるプラグインを開く。 | X11 を持たず、Wayland か webview だけで画面を作るプラグインは、自分の画面を開けない。CLAP は代わりにパラメータの一覧が出る。<br>入っているものでは起きない | 実物が出てから作る (docs/plan_wayland_native.md の P9)。 (大) | V3-24, C3-16 |
| 95 | VST3 | エディタを開くたびに画面を 2 回作っている | (参照実装の作法) createView はエディタの実体を作る。1 回開くのに何回呼ぶかは規格に無い。<br>`vst3_pluginterfaces/vst/ivsteditcontroller.h:533-538`<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/editorhost.cpp:307-319` | `daw_plugin_host/src/editor_host.rs:39` gui_is_embed_supported<br>`daw_plugin_host/src/vst3_plugin.rs:1445-1451` 確認のためだけに view を 1 つ作って捨てる<br>`daw_plugin_host/src/vst3_plugin.rs:1480` 続けて本番の view を作る | 合っていない。開く直前の確認のためだけに view を 1 つ作って捨て、続けて本番の view を作る。本番の側の確認の答えはログにしか使っていない。 | 動かした。自作 VST3 を daw_gui で開くと、1 回につき createView が 2 回呼ばれた (落ちる物・落ちない物の両方)。1 回あたりの重さ (+860 ms / +130 MiB) は common/src/port_config.rs の記録で、測り直していない。<br>後: 重いエディタを開く時間を、確認の 1 回を外して比べる。 | 重いプラグインの画面が開くまで、最大で 1 秒ほど余計に待つ。<br>重い VST3 のエディタ全部。Surge XT での差は測っていない | 確認を本番の view に移し、断られたらその view を捨てて止める。 (小) | V3-25 |
| 96 | CLAP / VST3 | 前に決めた窓の大きさが既定に戻る | (必須) resizeView を受けたら同じ呼び出しの中で onSize まで済ませる。倍率を渡すと、プラグインは resizeView で新しい大きさを知らせてよい。<br>`vst3_pluginterfaces/gui/iplugview.h:114`<br>`vst3_pluginterfaces/gui/iplugviewcontentscalesupport.h:46-48`<br>`clap/include/clap/ext/gui.h:219-227` | `daw_plugin_host/src/editor_host.rs:101` attached の前に倍率 1.0 を渡す<br>`daw_plugin_host/src/vst3_host.rs:620-626` 窓がまだ無ければ列に積み、kResultTrue を返す<br>`daw_plugin_host/src/editor_host.rs:272-285` 開き終わった後の周回で適用する<br>`daw_plugin_host/src/clap_host.rs:397-405` 窓が無い (NotApplicable) と main thread からでも true<br>`daw_plugin_host/src/editor_host.rs:272-285` 後の周回で、窓があればその時点で適用、無ければ捨てる<br>`daw_plugin_host/src/clap_plugin.rs:1051` 窓の id が公開されるのは set_parent の直前 | 合っていない。窓がまだ無い間の頼みに「できた」と答えて後の周回へ回す。その間に前回の大きさを当て終えるので、後から古い頼みが上書きする。CLAP では、main thread から来た頼みに true を返すなら、その場で受け入れたことになる。 | CLAP は動かした。前回 700x500 で閉じた後、create の中で request_resize(300,201) を出すと true が返り、700x500 で開いた後に 300x201 へ戻った。VST3 は同じ待ち列を通ることを読んだだけ。<br>後: setFrame か setContentScaleFactor の中で resizeView を呼ぶプラグインで、保存した窓の大きさが戻るかを見る。 | 画面を作っている途中で大きさを頼むプラグインでは、前回の窓の大きさが戻らず、毎回既定の大きさで開く。<br>該当する実物は確かめていない。JUCE の VST3 は、倍率 1.0 の設定では頼みを出さない (読んだだけ) | 開き終わるまでに積まれた大きさの頼みは捨てる (直後に get_size を聞き直しているので失うものは無い)。 (小) | V3-26, C3-10 |
| 97 | VST3 | ホストの object の返し方が見本と細かく違う | (参照実装の作法) createInstance は cid と _iid で作る。null の id は断る。resizeView は自分の view かを確かめる (いずれも見本の動き)。<br>`vst3_pluginterfaces/vst/ivsthostapplication.h:43-45`<br>`vst3_public_sdk/source/vst/hosting/hostclasses.cpp:40-60`<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/editorhost.cpp:399-400` | `daw_plugin_host/src/vst3_host.rs:90-121` _iid を見ない。失敗のとき *obj に触らない<br>`daw_plugin_host/src/vst3_host.rs:158-164` null の AttrID を空の鍵として受ける<br>`daw_plugin_host/src/vst3_host.rs:292-295` id 未設定の getMessageID は空文字 (見本は null)<br>`daw_plugin_host/src/vst3_host.rs:251-263` getBinary の失敗で size を 0 にしない<br>`daw_plugin_host/src/vst3_host.rs:597-606` view の引数を見ない | 一部合っていない。規格の文が決めているのは createInstance の引数の意味だけで、残りは見本との違い。 | 読んだだけ。createInstance は _iid を見ず、失敗のとき *obj に触らない。ほかの違い (getMessageID の空文字、getBinary の失敗、view の引数) も書かれたとおり。<br>後: cid = IMessage、_iid = 別の id で createInstance を呼ぶ単体テスト。 | 戻り値を見ずに *obj を使うプラグインが、知らない種類を頼んだときだけ落ちうる。SDK の部品は戻り値を見る作りなので、起きるのは自前で呼ぶものだけ (推測)。<br>入っているものでは起きない | createInstance の先頭で *obj を null にし、cid と _iid の両方を比べる。ほかは直さなくてよい。 (小) | V3-27 |
| 98 | CLAP / VST3 | 相手が閉じた通信の残りをプラグインが読めない | (必須) 読めるようになった fd の handler を呼ぶ。<br>`vst3_pluginterfaces/gui/iplugview.h:273-274`<br>`vst3_public_sdk/samples/vst-hosting/editorhost/source/platform/linux/runloop.cpp:87-97`<br>`clap/include/clap/ext/posix-fd-support.h:24-27` | `daw_plugin_host/src/run_loop.rs:299-304` POLLHUP / POLLERR は 1 回知らせ、その後は poll に載せない<br>`daw_plugin_host/src/run_loop.rs:22-24` 空回りを防ぐ理由<br>`daw_plugin_host/src/run_loop.rs:22-24` POLLHUP / POLLERR は 1 回だけ知らせる、と決めている理由 (空回りを防ぐ)<br>`daw_plugin_host/src/run_loop.rs:299-304` 知らせた後 errored にする<br>`daw_plugin_host/src/run_loop.rs:263` errored の fd は poll に載せない | 合っていない。相手が閉じると、読む物が残っていても 1 回だけ知らせて poll から外す。空回りを防ぐためだが、読み切る前に外している。VST3 には登録を直す口が無いので、登録し直すまで戻らない。 | 動かした。自作 CLAP が pipe に 8000 byte 書いて閉じ、1 回に 1024 byte ずつ読むと、on_fd は 1 回 (READ と ERROR) しか来ず、6976 byte が残った。VST3 も同じ登録簿 (run_loop.rs) を通ることは読んだだけ。<br>後: pipe に 8 KiB 書いて閉じ、1 KiB ずつ読む偽のプラグインが、全部読み切るまで呼ばれることを見る単体テスト。 | 別のプロセスと pipe や socket で話すプラグインで、相手が最後の返事を書いて終わったとき、1 回に少しずつ読む作りだと残りが届かない。1 回で読み切る作りなら起きない。<br>いま入っているものでは確かめていない | POLLIN も立っている間は知らせ続け、POLLHUP / POLLERR だけになったら止める。 (小) | V3-28, C3-11 |
| 99 | VST3 | VST3 の片付けで 2 つの部品のつなぎを外さない | (参照実装の作法) component と controller をつないだら、片付けの前に外す。<br>`vst3_pluginterfaces/vst/ivstmessage.h:80-84`<br>`vst3_public_sdk/source/vst/hosting/plugprovider.cpp:276-278`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Data+Exchange/Index.html` | `daw_plugin_host/src/vst3_plugin.rs:859-882` connect だけをする<br>`daw_plugin_host/src/vst3_plugin.rs:1093-1130` Drop は controller と component の terminate だけ。disconnect を呼ぶ所は vst3 の実装に無い | 一部合っていない。connect だけを呼び、disconnect を一度も呼ばない。 | 読んだだけ。SDK の ComponentBase::terminate は、ホストが外さなかったときのために自分で相手の disconnect を呼ぶ。JUCE の controller も最後にこれを呼ぶ。<br>後: つないだまま消したときに、controller が component を触るかを見る。 | SDK と JUCE で作ったプラグインでは起きない。つなぎを自前で書き、片付けの途中で相手に知らせを送るプラグインだけが、消えた相手を触りうる (推測)。<br>入っているものでは起きない | Drop で terminate の前に、両方の disconnect を呼ぶ (見本と JUCE のホストと同じ)。 (小) | V3-29 |
| 100 | CLAP | 別窓だけの CLAP の画面を開けない | (任意) 埋め込みができないプラグインは floating の窓で出せる。その場合は create(is_floating=true) → set_transient → suggest_title → show の順。<br>`clap/include/clap/ext/gui.h:13-14`<br>`clap/include/clap/ext/gui.h:22-24`<br>`clap/include/clap/ext/gui.h:189-198` | `daw_plugin_host/src/clap_plugin.rs:982-988` is_api_supported(x11, false) だけを聞く<br>`daw_plugin_host/src/clap_plugin.rs:1861-1870` 走査のときの has_embedded_gui も同じ<br>`daw_gui/src/handler/devices.rs:566-571` 埋め込みの GUI が無ければ、窓ではなく param パネルを開く | 合っていない。floating は聞きも作りもしない。規格はプラグインに「少なくとも埋め込みを支えるべき」と求めており、ホストの義務ではない。 | 動かした。別窓だけに対応する自作 CLAP を走査すると、埋め込みができるかだけを聞き (floating=0)、embed_gui=false になった。パラメータの一覧が代わりに出ることは読んだだけ。<br>後: is_api_supported(x11,false)=false・(x11,true)=true を返す小さな CLAP を走査し、GUI ボタンの動きを見る。 | 埋め込みに対応しない CLAP は自分の画面を開けず、パラメータの一覧になる。そういう Linux の CLAP が実在するかは確かめていない。<br>入っているものでは起きない | 埋め込みが駄目なら floating を聞き、create(floating) → set_transient → suggest_title → show。 (中) | C3-05 |
| 101 | CLAP | 開いた後に変わったリサイズの可否が効かない | (推奨) resize_hints_changed を受けたら、ホストは get_resize_hints をもう一度呼ぶ。<br>`clap/include/clap/ext/gui.h:215-217` | `daw_plugin_host/src/clap_host.rs:357-359` ログに書くだけ<br>`daw_plugin_host/src/editor_window.rs:476-479` hint を読み直すのは、attach・ホストが大きさを変えるとき・リサイズ可否が変わったときだけ | 合っていない。ログに書くだけ。CLAP の見本 (clap-host) も未実装。 | 動かした。自作 CLAP が resize_hints_changed を呼んでも、get_resize_hints は呼び直されなかった。<br>後: test-wayland で、開いた後に比率 / 軸の可否を変えて resize_hints_changed を呼ぶ CLAP を使い、WM_NORMAL_HINTS が変わるかを見る。 | 開いた後に、縦横の可否や比率が変わるプラグインで、窓枠が古い制限のまま残る。次に大きさが変わるときに追いつく。<br>入っているものでは起きない | 知らせを plugin-main に回し、can_resize と get_resize_hints を読み直して窓に当てる。 (小) | C3-06 |
| 102 | CLAP | CLAP の画面を開く手順の順番が規格と違う | (推奨) 埋め込みは create → set_scale → can_resize → (前回の大きさがあれば set_size / 無ければ get_size) → set_parent → show の順。<br>`clap/include/clap/ext/gui.h:26-31`<br>`clap/include/clap/ext/gui.h:28` | `daw_plugin_host/src/editor_host.rs:46-75` create → can_resize → get_size<br>`daw_plugin_host/src/editor_host.rs:101-126` その後に set_scale → set_parent → pump → show<br>`daw_plugin_host/src/editor_host.rs:163-179` can_resize / get_size を聞き直し、前回の大きさは show の後に当てる<br>`docs/plan_wayland_native.md:1193-1235` この順にした理由 (attach の前に答えられない Arturia、VCV Rack の show) | 合っていない。set_scale が can_resize と get_size の後になる。コードの注記は規格の順を書いていて、実際と違う。 | 動かした。呼ばれた順は create → can_resize → get_size → set_scale → get_resize_hints → set_parent → show → can_resize → get_size で、前回の大きさの set_size は show の後だった。<br>後: 呼ばれた順を記録する CLAP を --editor-selftest と本体の open で開き、並びを規格と比べる。 | いま見える害は無い。倍率を 1.0 以外で渡すようにすると、最初の大きさが倍率の前の値になる。<br>害の出るものは無い | set_scale を create の直後へ移す。前回の大きさを後で当てるのは、実物に合わせた意図的な形なのでそのまま。 (小) | C3-08 |
| 103 | CLAP | 大きさ固定の CLAP に大きさの変更を命じる | (参照実装の作法) request_resize に true を返せば、ホストは set_size を呼ばなくてよい。ホストが大きさを変えるときは can_resize が true で、adjust_size を通した値を set_size に渡す。<br>`clap/include/clap/ext/gui.h:36-39`<br>`clap/include/clap/ext/gui.h:41-45`<br>`clap-helpers/include/clap/helpers/plugin.hxx:1712-1716` | `daw_plugin_host/src/editor_window.rs:721-723` request_resize の中で get_size が要求と違えば set_size を呼ぶ (can_resize は見ない)<br>`daw_plugin_host/src/editor_window.rs:1007-1009` 窓の側から変わったときも can_resize を見ずに set_size | 合っていない。規格は、request_resize に true を返したら set_size は「しなくてよい」と書いている。禁止ではないが、固定の GUI への set_size は前提に反する。 | 動かした。can_resize が false の自作 CLAP が、request_resize の途中で古い get_size を返すと、その中で set_size(700,500) が呼ばれた。clap-helpers はこれを「ホストの誤り」として報告する (ソースを読んだだけ)。<br>後: can_resize=false で、request_resize の間は古い get_size を返す CLAP を使い、set_size が呼ばれないことを見る。 | 画面の一部をたたむなど、自分から大きさを頼む固定の CLAP で、「ホストの誤り」の報告が stderr に出る。厳しい設定で作った開発版は落ちる。音や表示は変わらない。<br>Surge XT.clap は、厳しい設定ではないので報告だけ (元の担当の確認。こちらでは見直していない) | CLAP では、request_resize の中の set_size をやめるか、can_resize が true のときだけにする。 (小) | C3-09 |
| 104 | CLAP | CLAP の報告が DAW のログに残らない | (任意) ホストは clap.log を出すと、プラグインの報告 (規約違反の指摘の HOST_MISBEHAVING / PLUGIN_MISBEHAVING を含む) を受けられる。thread-safe。<br>`clap/include/clap/ext/log.h:18-21`<br>`clap/include/clap/ext/log.h:26-28` | `daw_plugin_host/src/clap_host.rs:167-191` get_extension の一覧に clap.log が無い | 合っていない。出していない (任意の口)。見本の clap-host と clap-validator は出す。 | 動かした。自作 CLAP の get_extension("clap.log") は null。clap-helpers が無いとき stderr へ書くことは、読んだだけ。<br>後: log を呼ぶ CLAP を載せ、daw_plugin_host のログに出るかを見る。 | 困ったときの調べものがしにくい。プラグインのエラーや「ホストの使い方が誤り」の指摘が、DAW のログでなく stderr に散り、走査のときは消える。<br>LSP など clap-helpers を使わないものの出方は確かめていない | clap.log を足す。audio thread からも来るので、固定長の ring に写して plugin-main で書く。LV2 の log と同じ出し方にする。 (小) | C3-12 |
| 105 | VST3 / CLAP | ARA の組み直しの後に遅れを聞き直さない | (推奨) activate し直すと遅れが変わりうるので、ホストは取り直す<br>`clap/include/clap/ext/latency.h:18-20` | `daw_plugin_host/src/ara_host.rs:18-70` 組み直しの後に requery_latency_and_emit を呼ばない<br>`daw_plugin_host/src/main.rs:1131-1141` restart と再初期化の後は取り直す | 合っていない。ほかの動かし直しは全部遅れを聞き直すのに、ARA の組み直しだけ抜けている。 | 読んだだけ。setup_ara_document と clear_ara_document は、どちらも requery_latency_and_emit を呼ばない。restart と再初期化は呼ぶ。<br>後: 組み直しの前後で遅れを変える偽の plugin で PluginLatencyChanged が出るか見る | クリップの追加で遅れが変わり、しかも自分から知らせない ARA プラグインでは、そのトラックだけ補正の分ずれて鳴る。該当する実物は確かめていない。<br>入っているものでは起きない | 組み直しに成功した後で requery_latency_and_emit(device) を呼ぶ。 (小) | H1-03 |
| 106 | ARA | プラグインの再読込で Melodyne の書き出しを 2 回する | (参照実装の作法) 同じ ARA document の書き出しは 1 回で足りる<br> | `daw_plugin_host/src/main.rs:916` ara_archive() で 1 回目<br>`daw_plugin_host/src/main.rs:921-923` keep_ara_document → AraStates::keep_document でもう 1 回<br>`daw_plugin_host/src/ara/states.rs:201-220` doc.store_archive() | 合っていない。規格の食い違いではなく、二度手間。前の作り直しの分を預かっているとき (unbuilt_ara) は 1 回で済む。 | 読んだだけ。作り直しの中で ara_archive() と keep_ara_document() が、それぞれ document 全体を書き出す。所要は測っていない。<br>後: 呼んだ回数を数える偽 Document | 外れた Melodyne を再読込するとき、書き出し 1 回ぶん余計に待つ。結果は正しい。<br>Melodyne などの ARA プラグイン。入っているかは確かめていない | 1 回目の結果を keep_document に渡す。 (小) | H1-06 |
| 107 | ホスト | 画面の無い所での走査は固まると SIGKILL でしか止まらない | (参照実装の作法) 画面の無い環境 (DISPLAY も WAYLAND_DISPLAY も無い) でも走査が終わる<br>`common/src/client.rs:16-23` | `daw_plugin_host/src/startup.rs:27-31` 走査のモードでも outlive_session_signals を呼び、その後 provide_libraries<br>`common/src/client.rs:23-40` SIGTERM / SIGINT / SIGHUP に何もしない handler<br>`daw_gui/src/subprocess.rs:73` 上限を過ぎると group ごと SIGKILL<br>`common/src/rt_thread.rs:13-19` RLIMIT_RTTIME の hard を超えたプロセスは kernel が SIGKILL する | 一部合っていない。走査の子も SIGTERM を無視するので、固まると外からは SIGKILL でしか止められず、終了コードは 137 になる。137 はプラグインの crash を意味しない。 | 動かした。init の中で 12 秒止まる自作 CLAP を走査 (--probe-clap) すると、timeout 2 の SIGTERM は効かず 12 秒後に終わり、timeout -k 2 2 では 4 秒後に 137 (SIGKILL) になった。Redux が止まる理由は、読み込まない約束なので確かめていない。<br>後: timeout を掛けずに走査を起こし、止まった時点で /proc/<pid>/task/*/wchan と gdb -p のスタックを見る (1)。dmesg / journalctl -k の OOM の行 (2)。prlimit --rttime と /proc/<pid>/sched (3)。strace -f -e trace=signal なら SIGKILL の送り手 (si_pid) が分かる | 普段は必ず画面の中で動くので起きない。CI や ssh 越しの走査だけが、1 本の固まりで全体の結果を失う (H1-08)。<br>Renoise Redux (画面が無いときだけ。未確認) | H1-08 (1 本の失敗で全部を失わない) を直せば足りる。使い捨ての走査では、終了シグナルを無視しない。 (小) | H1-09 |
| 108 | ホスト | **作らない (2026-12-29 にユーザーが決定)**: 音の抜けた WAV でも「書き出し完了」としか出ない | (参照実装の作法) 始めから読み込めていない plugin のある曲を書き出すとき、抜けた音があると分かる<br>`daw_gui/src/handler/render_wait.rs:198-199` | `daw_gui/src/handler/ipc.rs:81` 完了の文は「WAV 書き出し完了」+ 歌えなかった歌詞だけ<br>`daw_gui/src/handler/render_wait.rs:201-222` is_lost でなければ始める | 合っていない。書き出しを始めるのは意図的。知らせだけが足りない。 | 読んだだけ。始めから読み込めていないプラグインがあっても書き出しは始まり、完了の文は「WAV 書き出し完了」と、歌えなかった歌詞だけ。曲を開いたときの一覧とインスペクタには出ている。<br>後: app_state のテストで完了の status を見る | プラグインの入っていない PC で書き出すと、音の抜けた WAV ができ、完了の表示では気付けない。<br>入っていないプラグインを使う曲なら、どれでも | 完了の文に「N 個のプラグインの音は入っていません」を足す。 (小)<br>決めること: 読み込めていないプラグインがある曲の書き出し: (1) 始めて、完了の文に知らせを足す (おすすめ) (2) 始める前に確認を出す (3) 断る | H1-15 |
| 109 | ホスト | プラグイン側が落ちたまま書き出すと 1 分固まる | (参照実装の作法) plugin host が居ないときは、書き出しを始めない<br>`daw_gui/src/handler/export.rs:203-206` | `daw_gui/src/handler/export.rs:206-210` 音声エンジンの不在だけを見る<br>`daw_gui/src/handler/export.rs:293-297` ReinitAllPlugins の返事を待つ。host が居なければ届かない<br>`daw_gui/src/handler/tick.rs:100-118` 60 秒進まなければ中止<br>`daw_gui/src/handler/automation_lanes.rs:486` host が消えると外れたプラグインの記録を消す<br>`daw_gui/src/handler/export.rs:416-430` 返事待ちの間のキャンセルは旗を立てるだけ | 合っていない。始める前に見るのは音声エンジンの不在だけで、プラグイン側の不在は見ていない。 | 読んだだけ (実際には落としていない)。host が消えると外れたプラグインの記録も消えるので、書き出しを断る判定にも掛からない。send_plugin は黙って捨て、返事を待つ間はキャンセルも旗を立てるだけで効かない。<br>後: app_state のテストで plugin_tx = None にして export_wav_to を呼ぶ | プラグインのプロセスの立て直しを諦めた後に書き出すと、0% のまま 60 秒操作できず、キャンセルも効かない。最後に「音声エンジンが応答しない」という違う理由で中止する。音の抜けた WAV は出来ない。<br>どのプラグインでも。続けて落ちて立て直しを諦めた後だけ | 音声エンジンの不在を見ている所で、曲にプラグインがあり plugin_tx が無ければ、理由を出して断る。解析・Bounce・Glue も同じ入口で見る。 (小) | H1-17 |
| 110 | CLAP / VST3 | 手放した古いプラグインの頼みが新しい方に届く | (参照実装の作法) 手放した古い instance からの頼みを、同じ場所に入れ直した新しい instance に当てない<br>`clap/include/clap/host.h:26-30` | `daw_plugin_host/src/main.rs:775` callback は device の番地だけを持つ<br>`daw_plugin_host/src/quiesce.rs:68-84` 手放した plugin の Host は生きたまま | 合っていない。初期化のし直しだけでなく、大きさ・表示・閉じるの頼みも同じ道を通る。 | 読んだだけ。知らせは device の番地だけを持ち、どの実体から来たかを区別しない。<br>後: - | 固まったプラグインを手放して入れ直した後、古い側の裏のスレッドが頼みを出すと、新しい側が 1 回余計に初期化されて一瞬音が切れる。gui の closed なら、新しい側の画面が閉じる。ごく稀。<br>固まったプラグインを入れ直したときだけ | 知らせに InstanceToken を載せ、今の実体と違えば捨てる。 (小) | H1-26 |
| 111 | CLAP | **直した (`97337b35`)**: 約束した最小 64 より短いブロックを渡すことがある | (必須) process() のフレーム数は、activate で渡した [min, max] の中に収める。 / process の frames_count は activate で渡した [min, max] に入る<br>`clap/include/clap/plugin.h:61-64`<br>`clap/include/clap/plugin.h:62-63`<br>`clap/include/clap/plugin.h:62-63`<br>`clap-host/host/plugin-host.cc:571`<br>`clap/include/clap/plugin.h:62-64` | `daw_plugin_host/src/main.rs:840` activate(sr, 64, mf)<br>`daw_plugin_host/src/clean_state.rs:45` 再初期化でも 64<br>`daw_audio/src/device/system.rs:196` バッファの大きさは 2^4 = 16 フレームから選べる<br>`daw_audio/src/export.rs:1005` 書き出しの最後の 1 回は残りの長さ (1 フレームもありうる)<br>`daw_plugin_host/src/clean_state.rs:45` 作り直しも min 64<br>`daw_audio/src/export.rs:1004-1005` frames = remaining.min(max_frames) → 最後の 1 回は 1〜63 になりうる<br>`daw_audio/src/device/system.rs:190-197` buffer は 16 から選べる (デバイスの範囲に入れば)<br>`daw_plugin_host/src/main.rs:841-842` 読み込みでも 64 固定<br>`daw_audio/src/device/system.rs:192-197` 選べるバッファは 16 から<br>`daw_audio/src/device/callback.rs:90` 1024 を超える周期は等分する | 一部合っていない。activate で最小 64 を約束しているが、機器の設定で 16 や 32 を選ぶと再生のたびに割る。書き出しは範囲の後に余韻を足して 1024 ずつ回すので、半端な長さでも普通は端数が出ない。端数になるのは余韻が上限の 10 秒まで続いたときの最後の 1 回だけ。 | 動かした。自作の CLAP で最小値と実際の長さを数えた。半端な長さの書き出し 5 種では全部 1024 で、最小を割った回数は 0。余韻が 10 秒続く書き出しでは最後の 1 回が 544 だった (64 は割らない長さだが、端数の回があることは確か)。16 / 32 フレームの機器の設定で 64 を割ることは読んだだけ。<br>後: 自作の CLAP で activate の最小値を控え、process の長さが割ったら数える。機器のバッファを 32 にした合成デバイスで再生する | 小さいバッファを選んだとき、最小値を信じて作業場を決めるプラグインで音が乱れうる (推測)。規約違反を検査する層では毎回警告になる。<br>入っているものでは起きない (最小値に頼る実物は見つけていない) | 最小を 1 にする。2 か所にある値を 1 つの定数にまとめる。 「セッションビュー」の側が、最小を 1 にする変更を進めている (2026-12-29)。 (小) | C1-10, C2-11, H1-27 |
| 112 | CLAP | 自動化できない印のつまみにもオートメーションや変調を付けられる | (必須) AUTOMATABLE の立っている param だけ、オートメーションを録音・再生してよい。つまみの手動の変更はこの印に関わらず送ってよい。READONLY はホストから変えられない。<br>`clap/include/clap/ext/params.h:158-162`<br>`clap/include/clap/ext/params.h:162`<br>`clap/include/clap/ext/params.h:145-146` | `daw_plugin_host/src/clap_plugin.rs:1239` AUTOMATABLE / READONLY を PluginParamInfo.flags に入れて送る<br>`daw_gui/src/handler/automation_lanes.rs:10` レーンを足すとき、どちらの印も見ない<br>`daw_gui/src/handler/modulation.rs:334` 変調の割り当ても見ない<br>`daw_gui/src/view/track_inspector/device_panel/plugin_params.rs:34` Par パネルは READONLY を編集できない表示にする (合っている) | 合っていない。印は daw_gui まで届いているが、読むのはスクリプト用の一覧だけ。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 レーンを足す口と変調を足す口のどちらも、印 (AUTOMATABLE / READONLY / MODULATABLE) を見ていない。該当する実物は未確認。<br>後: app_state のテストで、印の無い param に A キーを押してもレーンが出来ず、理由が出ることを見る | 作り直しの要る設定にレーンを付けると、再生のたびにプラグインが再起動を求めて音が途切れうる (推測)。読み取り専用のつまみでは、付けても効かないだけで理由が分からない。<br>入っているもので起きるかは未確認 | レーンを足す口と変調を足す口で印を見て、付けられないときは理由を出す。 (小)<br>決めること: 既に曲にあるレーンや変調を、残して動かすか、止めて知らせるか | C1-11 |
| 113 | CLAP | 段のあるつまみの表示が、プラグインの読む値と 1 段ずれる | (推奨) STEPPED の値は切り捨てで整数にする。ENUM は選択肢。BYPASS はホストの bypass ボタンと 1 つにするためのもの。<br>`clap/include/clap/ext/params.h:134-136`<br>`clap/include/clap/ext/params.h:148-156`<br>`clap/include/clap/ext/params.h:203-206` | `daw_plugin_host/src/clap_plugin.rs:1239` BYPASS / ENUM / per-key・channel・port の印を写さない<br>`daw_gui/src/handler/device_window.rs:88` 整数の段として扱うのは内蔵シンセだけ (song_owns_param_values)<br>`daw_gui/src/view/track_inspector/device_panel/plugin_params.rs:61` 外部の stepped は小数を四捨五入で表示する<br>`daw_audio/src/graph/program_build.rs:102` DAW の bypass は process() を止める形で、プラグインの bypass の param とは別 | 一部合っていない。外部のプラグインの段のある param も小数のまま持って送る。プラグインは切り捨てて使うので送り方は規格どおりだが、表示は四捨五入する。選択肢の名前が出ない件は C1-04 / V1-07 と同じ。プラグイン自身のバイパスの param は、DAW のバイパスとつながっていない。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 段のある param に 2.7 を入れ、表示とプラグインが使う値 (2) が同じことを見る | 途中の値にすると、画面には 3 と出るのにプラグインは 2 で動く。プラグイン側と DAW 側の両方でバイパスを入れると、片方を外しても音が戻らないように見える。<br>段のある param を持つ CLAP 全般 (Surge XT、LSP)。実物では未確認 | 段のある外部の param も整数として扱う。選択肢の名前は C1-04 の直しで出す。 (小)<br>決めること: プラグイン自身のバイパスを、DAW のバイパスのボタンと 1 つにまとめるか | C1-12 |
| 114 | CLAP | プラグインが「参照を外して」と頼んでも無視する | (必須) params.clear は、その param への参照 (オートメーション・変調) を消す指示。<br>`clap/include/clap/ext/params.h:350-359`<br>`clap/include/clap/ext/params.h:367-369` | `daw_plugin_host/src/clap_host.rs:339` debug のログだけ。注釈は「存在しない id のイベントは plugin が無視するので不要」 | 合っていない。規格は、param への参照 (オートメーション・変調) を消してほしいという指示としている。daw_01 は意図して何もしない。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 params.clear は debug のログを書くだけ。<br>後: 自作の CLAP で clear を呼び、その param のレーンと変調が決めた扱いになることを app_state で見る | プラグインが中身を組み替えた後も、使われないレーンと変調が曲に残って値を送り続ける。同じ番号が別の意味で使い回されると、別のつまみが動く。<br>入っているもので起きるかは未確認 | レーンと変調を消さずに止め、止めたことを知らせる形が候補。 (中)<br>決めること: 頼まれたとき、レーンを消すか、止めて知らせるか、今のまま残すか | C1-13 |
| 115 | CLAP | 変調の深さを割合で保存している (規格の助言と違う) | (推奨) ホストへの助言: 変調の量は百分率ではなく plain 値の差で持つ。<br>`clap/include/clap/ext/params.h:109-115` | `common/src/model/modulation.rs:312` depth は範囲に対する割合 (正規化)<br>`daw_plugin_host/src/clap_params.rs:134` 送るときに offset × (max − min) で plain の差に直す | 一部合っていない。曲には割合で保存し、送るときに実際の値の差に直している。送る値は合っている。VST3 や内蔵の device と同じ持ち方に揃えた設計。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 params.h の該当箇所は「ホストへの助言」の節で、必須ではない。<br>後: 設計の確認だけ (自動の検査は要らない) | プラグインの更新で param の範囲が変わると、保存した曲の変調の深さが変わる。ふつうの使い方では差は出ない。<br>入っているものでは起きない | 変えなくてよい。変えるなら CLAP だけ値の差で保存する。 (中) | C1-14 |
| 116 | CLAP | 窓に触れずに起きた state の変化が、未保存の印にならない | (必須) mark_dirty を受けたら state が変わったとして保存の対象にする。param の値が変わったときも同じ。<br>`clap/include/clap/ext/state.h:37-40` | `daw_plugin_host/src/clap_host.rs:319` report_user_change<br>`daw_plugin_host/src/user_edit.rs:15` エディタが開いていて、直前 2 秒の間に入力があった報告だけを「変更」に数える | 一部合っていない。規格は mark_dirty を受けたら保存の対象にするとしている。daw_01 は、直前にユーザーが窓に触れた場合だけ数える。再生や起動時の報告で「変更あり」になるのを避けるための、意図した絞り込み。閉じるときの比較も、窓に触れた device に限る。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 保存のときは必ずプラグインから最新の state を取り直すことも確かめた。<br>後: 自作の CLAP で窓に触れずに state を変えて mark_dirty を呼び、閉じるときに比較の対象になることを見る | 外の機器やネットワークから設定が変わる種類のプラグインで、保存を促されないまま曲を閉じうる。保存の操作をすれば最新の内容が残る。<br>入っているものでは起きない (外から設定が変わるものは見当たらない) | そのままでよい。変えるなら、窓に触れていない mark_dirty も「閉じるときに比べる」対象に加える。 (小) | C1-15 |
| 117 | CLAP | 任意の CLAP 拡張のうち、対応していないものの一覧 | (任意) host は context-menu を出して、プラグインの右クリックのメニューに DAW の項目 (オートメーション・MIDI の割り当てなど) を混ぜられる。 / state-context/2 で、保存 / 読み込みがプリセット・複製・プロジェクトのどれかを伝えられる。迷えば clap.state でよい。 / host の clap.log は、プラグインの報告 (エラー・規約違反の指摘を含む) を thread-safe に受ける口。 / remote-controls/2 は、8 個ずつのつまみのページをプラグインが渡す拡張。 / param-indication/4 で、ホストはつまみに割り当てやオートメーション中の印を出すよう頼める。 / undo/4、transport-control/2、project-location/2、params-origin/1、tuning/2 など (草案) と event-registry は、あれば使う任意の拡張。草案は互換性が約束されない。 / plugin-factory の注記: ファイルの変更を見つけるのに clap_plugin_invalidation_factory を使ってよい。state-converter は別形式・旧版からの state の変換。 / 使わない port を host が切れる。切っても buffer は渡し、0 で埋めて constant_mask を立てる<br>`clap/include/clap/ext/context-menu.h:5-6`<br>`clap/include/clap/ext/state-context.h:24`<br>`clap/include/clap/ext/state-context.h:12-14`<br>`clap/include/clap/ext/log.h:5`<br>`clap/include/clap/ext/log.h:18-20`<br>`clap/include/clap/ext/remote-controls.h:6-10`<br>`clap/include/clap/ext/param-indication.h:6-10`<br>`clap/include/clap/ext/draft/undo.h:152-153`<br>`clap/include/clap/ext/event-registry.h:5`<br>`clap/include/clap/factory/plugin-factory.h:16`<br>`clap/include/clap/factory/draft/plugin-invalidation.h:26-29`<br>`clap/include/clap/factory/draft/plugin-state-converter.h:25-28`<br>`clap/include/clap/ext/audio-ports-activation.h:8-12`<br>`clap/include/clap/ext/audio-ports-activation.h:17-19` | `daw_plugin_host/src/clap_host.rs:156` "clap.context-menu/1" に null を返す<br>`daw_plugin_host/src/clap_plugin.rs:878` いつも clap.state の save<br>`daw_plugin_host/src/clap_plugin.rs:897` いつも clap.state の load<br>`daw_plugin_host/src/clap_host.rs:156` "clap.log" に null を返す<br>`daw_plugin_host/src/clap_host.rs:156` host 側 (changed / suggest_page) なし。plugin 側も聞かない<br>`daw_plugin_host/src/clap_plugin.rs:549` load の後に聞く plugin 側の拡張に含まれない<br>`daw_plugin_host/src/clap_host.rs:156` どれにも null を返す<br>`daw_plugin_host/src/plugin_scan.rs:110` get_factory に渡す id は plugin-factory だけ<br>`daw_plugin_host/src/process_scaffold.rs:67-86` 繋いでいない sidechain は 0 埋めの buffer を渡す<br>`daw_plugin_host/src/clap_plugin.rs:169-208` constant_mask は常に 0 | 合っていない。無い拡張に null を返すのは規格どおりで、違反ではない。欠けているもの: 右クリックに DAW の項目を混ぜる (context-menu)、保存の目的を伝える (state-context)、プラグインのログ (log)、8 個ずつのつまみのページ (remote-controls)、つまみに「自動化中」の印を出す (param-indication)、使わない入出力を切る (audio-ports-activation)、草案の拡張 (undo など) と草案の factory。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 ホストが返す拡張は GUI・thread-check・latency・params・note-name・state・posix-fd・timer だけで、ほかは null。プラグイン側の拡張も、この行の物は 1 つも問い合わせない。自作の CLAP でも拡張の無い状態で普通に動くことを見た。<br>後: 自作の CLAP で、対応した拡張が null でないこと、呼ばれるべき所で呼ばれることを数える | プラグインの窓のつまみを右クリックしても DAW の項目が出ない。自動化中の印が出ない。プラグインの出したエラーが DAW のログに残らない。使わない出力の計算が残って CPU を余分に使う。どれも代わりの手段があるか、見えない差。<br>Surge XT など、対応する CLAP 全般で「機能が無い」だけ | 入れるなら log (切り分けに効く。audio thread からも来るので RT では積むだけにする) と param-indication、context-menu の順。草案は規格が固まってから。 (大)<br>決めること: どれを作るか。context-menu は、右クリックにどの項目を出すか | C1-09, C1-16, C1-17, C1-18, C1-19, C1-22, C1-23, C2-18 |
| 118 | CLAP | 「記録しないで」の印の付いた値が録音されることがある | (必須) CLAP_EVENT_DONT_RECORD の付いた値はオートメーションに記録しない。<br>`clap/include/clap/events.h:34-38` | `daw_plugin_host/src/clap_plugin.rs:1391` collector は印を「変更あり」の判断にだけ使い、値はそのまま送る (印は失われる)<br>`daw_gui/src/handler/ipc.rs:291` PluginParamValueChanged は印の無い 1 種類<br>`daw_gui/src/handler/automation_record.rs:299` 掴んでいる間に届いた値を録音に使う | 合っていない。録音されるのは、つまみを掴んでいる間か、Latch / Write で書き続けている間に届いた値だけ。その間にプラグインが MIDI の CC で動いた値へ印を付けて出しても、普通の操作と同じに録られる。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 印は操作の扱いには使っているが、値と一緒に daw_gui へは運んでいない。<br>後: 操作を開いたまま印の付いた値を返し、レーンに点が増えないことを見る | Latch / Write の録音中に、プラグインの中で CC に割り当てたつまみを CC で動かすと、その動きがオートメーションにも残る。<br>入っているものでは起きない (DAW が CC をプラグインへ送らないので、いまはこの形にならない) | 値に「記録しない」の印を付けて daw_gui まで運び、録音だけが無視する。CC を送る対応 (C2-22) と一緒に。 (小) | C1-20 |
| 119 | CLAP | 初期化し直しの空回しの間に出た値の変更を受け取らない | (推奨) プラグインは値の変更を process() / flush() の出力で知らせる。ホストはそれを受け取る。<br>`clap/include/clap/ext/params.h:22-26` | `daw_plugin_host/src/clean_state.rs:52` ring_out: main thread で (as_audio_thread の印を付けて) process を回し、出力の param は読まない | 一部合っていない。パニックなどの後に残響を鳴らし切る空回しで、プラグインが出した値の変更を読まずに捨てる。thread の扱いは規格が許す形。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 自作の CLAP で空回しの間に値を出し、daw_gui の控えが新しい値になることを見る | 初期化し直しと重なった一瞬のつまみの動きが DAW の表示に入らない。次に動かせば直る。<br>入っているもので起きるかは未確認 | 空回しの後に今の値を読み直す (C1-02 の直しを 1 回呼ぶだけ)。 (小) | C1-21 |
| 120 | CLAP | ループの範囲を秒で見ると、長さ 0 に見える | (必須) HAS_SECONDS_TIMELINE を立てるなら、loop_start_seconds / loop_end_seconds も秒の軸の値<br>`clap/include/clap/events.h:294-295` | `daw_plugin_host/src/clap_plugin.rs:1542-1551` HAS_SECONDS_TIMELINE を常に立て、ループ中は IS_LOOP_ACTIVE も立てる<br>`daw_plugin_host/src/clap_plugin.rs:1569-1570` loop_start_seconds / loop_end_seconds は常に 0 | 合っていない。秒の時間軸があると申告しながら、ループの秒の 2 つを 0 のまま渡す。拍の方は正しい。 | 動かした。ループを掛けて再生し、自作の CLAP が受けた値を記録した。ループ中の印は立ち、拍の終わりは 4.0 だが、秒の始まりと終わりはどちらも 0 だった。<br>後: ループ中の値を自作の CLAP で記録し、秒が拍と対応することを見る | ループの範囲を秒で読むプラグインが、ループを長さ 0 と受け取る。<br>入っているものでは起きない (秒の方を読む実物は見つけていない) | ループの範囲も位置と同じ換算で秒にして渡す (C2-13 と一緒に)。 (小) | C2-12 |
| 121 | CLAP | 録音中・カウント中の印をプラグインへ渡さない | (推奨) IS_RECORDING / IS_WITHIN_PRE_ROLL の flag があり、block の途中の変化は CLAP_EVENT_TRANSPORT で知らせられる<br>`clap/include/clap/events.h:118`<br>`clap/include/clap/process.h:43`<br>`clap/include/clap/events.h:263-272` | `daw_plugin_host/src/clap_plugin.rs:1542-1551` 2 つの flag は立てない<br>`daw_plugin_host/src/clap_plugin.rs:1621-1638` in_events は Note / Param / ParamMod だけで、TRANSPORT は混ぜない<br>`common/src/process_data.rs:163-164` ランチャーの行のループは block の途中で折り返す | 一部合っていない。録音中とプリロール中の flag を一度も立てない。ブロックの途中でのループの折り返しや位置の跳びは、次のブロックの頭で伝わる。途中の変化を CLAP_EVENT_TRANSPORT で知らせるのは任意。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 録音中とカウント中の transport の flag を自作の CLAP で記録する | 録音と連動するプラグイン (ルーパーなど) が反応しない。折り返しの直後の 1 ブロックだけ、拍に合わせた動きが遅れる (耳に分かるかは未確認)。<br>入っているもので起きるかは未確認 | ProcessData に録音・プリロールの印を足す (VST3 の録音の印も同じ所で)。 (中) | C2-14 |
| 122 | CLAP | 音の出口が無いと言うプラグインにも、出口 1 本を渡す | (必須) audio-ports 拡張が無ければ audio port は無い<br>`clap/include/clap/ext/audio-ports.h:10` | `daw_plugin_host/src/clap_ports.rs:58-81` 拡張が無い / count・get が null / get が失敗すると、出力を stereo 1 本と仮定する<br>`daw_plugin_host/src/clap_plugin.rs:1831-1842` PortConfig のほうは 0 本と数える | 合っていない。拡張が無ければ音の port は無い、が規格。daw_01 はステレオの出力があると仮定して 1 本渡す。 | 動かした。audio-ports を持たない自作の CLAP の process に渡った出力の数は 1 だった。<br>後: 同じ自作の CLAP で、渡る出力の数が 0 になることを見る | 数の食い違いを厳しく調べるプラグインが失敗を返す恐れだけ。音には影響しない。<br>入っているものでは起きない | 拡張が無いときは 0 本にする。 (小) | C2-17 |
| 123 | CLAP / LV2 | 実時間でしか動けないプラグインも、書き出しで速く回す | (推奨) プラグインは実時間でしか動けないと申告できる。set は切り替えられたかを返す / isLive は、入出力をキャッシュせず、実時間に近い速さで run を呼ぶことを示す。<br>`clap/include/clap/ext/render.h:27-30`<br>`clap/include/clap/ext/render.h:32-34`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:558-562` | `daw_plugin_host/src/clap_plugin.rs:826-848` set だけ呼び、has_hard_realtime_requirement は読まない<br>`daw_plugin_host/src/main.rs:490-497` 戻り値を捨てる。全 instance (他タブの曲も) へ送る<br>`daw_plugin_host/src/lv2/features.rs:37, 152` 常に isLive を渡し、必須でも受け入れる<br>`daw_plugin_host/src/lv2/plugin.rs:516-523` 書き出しは実時間より速く run を回す | 合っていない。CLAP は「実時間が要る」の申告を、LV2 は isLive の約束を守る必要がある。再生中は合っているが、書き出し中は実時間より速く呼ぶ。CLAP では、書き出しの間は別タブの曲のプラグインにも書き出し用の設定が届く (害は未確認)。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 render の has_hard_realtime_requirement を問い合わせないこと、LV2 の isLive をいつでも満たすと答えること、書き出しは止まらずに回すことを確かめた。<br>後: 実時間が要ると申告する自作の CLAP と、isLive を必須にした自作の LV2 で書き出し、知らせが出ることを見る | 外の機器やネットワークと実時間でやり取りするプラグインを使った曲を書き出すと、その音が欠ける。<br>入っているものでは起きない (入っている LV2 で isLive を求めるものは 0 本。CLAP の申告は実物では未確認) | 申告のあるプラグインがあれば、書き出しの前に知らせる。 (中)<br>決めること: 注意を出して続けるか、書き出しを断るか、実時間で書き出すか | C2-19, L1-29 |
| 124 | CLAP | 同じ鍵を重ねてよいかをプラグインに確かめない | (任意) プラグインは声の数と、同じ音を重ねてよいかを申告する<br>`clap/include/clap/ext/voice-info.h:5-10`<br>`clap/include/clap/ext/voice-info.h:19-21` | `daw_audio/src/graph/voices.rs` ボイス表は NOTE_END / 10 秒の期限で管理し、voice-info を見ない<br>`daw_audio/src/sequencer.rs:395-420` 同じ key の重なったノートも、別の note_id でそのまま出す<br>`daw_plugin_host/src/clap_host.rs:156-192` clap.voice-info の host 側が無い | 一部合っていない。voice-info を読まず、重なりの申告が無いプラグインにも重ねて送る。ただし DAW は同じ高さのノートの重なりを作らせないので、残るのは MIDI エフェクトの出力や移調の結果が同じ鍵に重なるときだけ。規格は voice-info を読むことを求めていない。 | 動かした。同じ鍵を重ねた曲データを直接読ませると、ON・ON・OFF・OFF の順でそれぞれ違う note_id が付いて届いた。画面での描画・移動・取り込みでは、同じ高さの重なりを DAW が切り詰めることを読んで確かめた。<br>後: 申告の無い自作の CLAP に MIDI エフェクトで同じ鍵を重ねて送り、並びを見る | 同じ鍵に重なったとき、note_id を見ない音源で、先のノートの終わりが後のノートまで止める恐れ (推測)。<br>入っているものでは起きない (普通の打ち込みでは重ならない) | 当面は不要。直すなら、申告の無いプラグインへは重なる note-on の前に前の note-off を送る。 (中) | C2-20 |
| 125 | CLAP | 鍵盤で弾いたノートに「生の演奏」の印を付けない | (推奨) ユーザーの生の操作 (鍵盤・つまみ) の event に立てる flag<br>`clap/include/clap/events.h:30-32` | `daw_plugin_host/src/clap_plugin.rs:1653-1660` flags は常に 0<br>`daw_audio/src/engine/device_rt.rs:235-241` 鍵盤・試聴のノートは note_id なしで同じ経路に入る (見分けられる) | 合っていない。規格は、ユーザーが生で弾いた event に IS_LIVE を立てるとしている。曲のノートと区別が付かない。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 ノートの flags は常に 0。自作の CLAP で曲のノートの flags が 0 なのは見たが、鍵盤からの入力は試していない。<br>後: 鍵盤の入力を模した event を送り、受けた flags を自作の CLAP で記録する | 生の演奏だけに反応するプラグインが区別できない。困る実物は見つけていない。<br>入っているものでは起きない | 鍵盤と試聴から来たノートに印を付けて運び、flags に写す。 (小) | C2-21 |
| 126 | CLAP | 止まったままのプラグインにも遅れの長さを聞くことがある | (必須) latency.get は activate 中か active のときだけ<br>`clap/include/clap/ext/latency.h:12-14` | `daw_plugin_host/src/main.rs:406-413` requery_latency_and_emit は instance があれば聞く。active かを見ない<br>`daw_plugin_host/src/clap_plugin.rs:851-862` query_latency も active を見ない | 合っていない。latency.get は動いている間だけ呼んでよい。普段の道は守っている。外れるのは、作り直しに失敗して止まったままの instance が「遅れが変わった」と知らせてきたときだけ。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: activate に失敗した後で latency.changed を呼ぶ自作の CLAP で、get が呼ばれないことを見る | 動いている前提のプラグインが古い値を返すか、落ちる恐れ (推測。ごく稀)。<br>入っているものでは起きない (作り直しに失敗したときだけ) | query_latency の頭で、動いていなければ聞かない。 (小) | C2-23 |
| 127 | CLAP | プラグインが返す port の数を上限なしで信じる | (任意) count() の返す数に規格の上限は無い<br>`clap/include/clap/ext/audio-ports.h:69-71` | `daw_plugin_host/src/clap_ports.rs:38-50` count の返した数だけ get を回し、channel 数も含めて上限なしで確保する | 合っていない。音とノートの port の数も、1 本あたりのチャンネル数も、返った値のまま繰り返しと確保に使う。規格に上限は無く、規格違反ではない。daw_01 自身の FFI の決まり (大きさを確かめる) に反する。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 大きな数を返す自作の CLAP の読み込みが、すぐ失敗することを見る | 壊れたプラグインが大きな数を返すと、読み込みが固まるかメモリを使い切る。<br>入っているものでは起きない | ありえない数 (例えば 1024 本、1024 チャンネルを超える) は、理由を付けて読み込みを失敗にする。 (小) | C2-25 |
| 128 | LV2 | 裏方の処理の口が無い LV2 の読み込みを断ってしまう | (参照実装の作法) worker:schedule は任意の feature にも書ける。ホストは worker:interface を返さないプラグインに work を呼べないが、読み込みを断る理由にはならない。<br>`lv2/lv2/worker.lv2/worker.meta.ttl:53-55`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:517-518`<br>`jalv/src/jalv.c:1050-1056` | `daw_plugin_host/src/lv2/plugin.rs:68-72` worker:schedule を required か optional に書くだけで Worker を作る<br>`daw_plugin_host/src/lv2/worker.rs:139` worker:interface が NULL なら Err<br>`daw_plugin_host/src/lv2/plugin.rs:78-81` その Err で読み込み全体が失敗する | 合っていない。worker:schedule を書いたプラグインが worker:interface を持たないと失敗にする。規格に断る理由は無く、jalv は無いまま続ける。 | 動かした。worker:schedule を任意に書き、worker:interface を返さない自作の LV2 を読ませると、読み込みがエラーになった。<br>後: 同じ自作の LV2 が読み込めることを見る | 該当するプラグインが「読み込めない」になる。<br>入っているものでは起きない (Surge XT と LSP の 201 本に該当なし) | 警告をログに出し、裏方の処理なしで続ける。 (小) | L1-10 |
| 129 | LV2 | 自分のファイルを曲と一緒に保存する LV2 の中身が残らない | (任意) プラグインが state と一緒にファイルを作るには state:makePath が要る。ホストは save のときだけ渡してもよい。<br>`lv2/lv2/state.lv2/state.meta.ttl:319-325`<br>`lilv/src/state.c:530-531` | `daw_plugin_host/src/lv2/plugin.rs:300-303` scratch / copy / link / save のディレクトリを全部 NULL で渡すので、lilv は makePath を渡さない | 合っていない。保存先のフォルダを渡さずに lilv の保存を呼ぶので、ファイルを作るための makePath が渡らない。save が失敗したときの扱いは L1-03 と重なる。 | 動かした。自作の LV2 の save に渡された feature を記録した。mapPath と freePath はあり、makePath は無かった。<br>後: 自作の LV2 が makePath で作ったファイルが、曲を開き直した後も読めることを見る | 録音した音などをファイルで持つプラグイン (ルーパーなど) の中身が曲に残らない。<br>入っているものでは起きない (TTL で makePath を求めるものは 0 本) | 曲のフォルダに device ごとの置き場を作り、保存先として渡す。 (中)<br>決めること: 曲のコピーや別名保存のとき、このファイルも一緒に写すか | L1-11 |
| 130 | LV2 | LV2 に付属の音色 (プリセット) を選べない | (推奨) pset:Preset はどの bundle にも置け、ホストは一覧から選んで適用できる。ユーザーのプリセットは ~/.lv2 に保存する。<br>`lv2/lv2/presets.lv2/presets.meta.ttl:16-17`<br>`lv2/lv2/presets.lv2/presets.meta.ttl:60-61` | `daw_plugin_host/src/lv2/scan.rs:41-68` 走査で pset:Preset を見ない<br>`daw_plugin_host/src/lv2/plugin.rs:332-346` lilv_state_new_from_world は既定の state にだけ使う | 一部合っていない。pset:Preset の一覧も適用も保存も無い。 | TTL を数えた。Surge XT と LSP の 201 本のうち、LV2 の形のプリセットは Surge XT の「Program 0」と Surge XT Effects の「Default」の 2 個だけで、どちらも JUCE が自動で書く中身の無いもの。一覧・適用・保存のコードが無いことは読んで確かめた。<br>後: プリセットを持つ自作の LV2 を読ませ、選んだ後に値が変わることを見る | 窓を持たない LV2 では、付属の音色を選ぶ手段が無い。<br>入っているものでは起きない (Surge XT と LSP は自分の窓に音色の一覧を持つ) | lilv でプリセットを列挙して適用する。 (中)<br>決めること: プリセットの一覧をどこに出すか (CLAP / VST3 の C1-07 / V1-08 と一緒に決める) | L1-12 |
| 131 | LV2 | 使えない LV2 も一覧に出て、選んでから失敗する | (必須) ホストは instantiate の前に requiredFeature を調べ、満たせないプラグインを instantiate しない。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:528-531`<br>`lv2/include/lv2/core/lv2.h:195-198` | `daw_plugin_host/src/lv2/plugin.rs:173, 379-384` 読み込みのとき、instantiate の前に調べて断る<br>`daw_plugin_host/src/lv2/scan.rs:41-68` 走査では調べず、使えないプラグインも一覧に載せる | 合っていない。読み込む前に断ることは守っている。一覧を作る段階で同じ判定をしていない。 | 動かした。満たせない必須の feature を書いた自作の LV2 を走査すると一覧に載り、読み込むと「対応していない feature」のエラーになった。<br>後: 同じ自作の LV2 を走査し、一覧での扱いを見る | 選んでも読み込めないプラグインが一覧に並ぶ。<br>入っているものでは起きない (201 本とも必須の feature を満たせる) | 走査でも同じ判定をして、外すか理由を付ける。 (小)<br>決めること: 一覧から隠すか、使えない理由を付けて残すか | L1-13 |
| 132 | LV2 | 実は満たせる必須の feature まで「対応していない」と断る | (任意) state の feature (mapPath・freePath・makePath・threadSafeRestore) は requiredFeature に書ける。coarseBlockLength は「細切れにしないでほしい」という目安。<br>`lv2/lv2/state.lv2/state.meta.ttl:284-286`<br>`lv2/lv2/buf-size.lv2/buf-size.meta.ttl:78-80`<br>`lv2/lv2/state.lv2/state.meta.ttl:355-356` | `daw_plugin_host/src/lv2/features.rs:28-42` SUPPORTED に mapPath / freePath / threadSafeRestore / coarseBlockLength / supportsStrictBounds が無い | 合っていない。保存と読み込みのときに mapPath は渡しており、値も範囲に収めている。実際は満たしているのに、対応の一覧に載せていない。 | 動かした。mapPath と supportsStrictBounds をそれぞれ必須に書いた自作の LV2 が、どちらも読み込みを断られた。freePath・threadSafeRestore・coarseBlockLength は、対応の一覧に無いことを読んだだけ。<br>後: 各 URI を必須に書いた自作の LV2 が読み込めることを見る | これらを必須に書いた LV2 だけが読み込めない。<br>入っているものでは起きない (LSP は mapPath を任意に書いている) | 満たしている URI を対応の一覧に足し、instantiate でも渡す。 (小) | L1-14 |
| 133 | LV2 | 列でない atom を求めるポートにも event の列をつなぐ | (必須) ホストは、bufferType に書かれていない型の atom をポートに繋いではならない。<br>`lv2/lv2/atom.lv2/atom.meta.ttl:388-391` | `daw_plugin_host/src/lv2/ports.rs:240-249` bufferType を読まず、AtomPort を全部 Sequence とみなす<br>`daw_plugin_host/src/lv2/audio.rs:119-132` 入力は空の Sequence、出力は Chunk で初期化する | 合っていない。bufferType を見ずに、全部の atom のポートへ atom:Sequence をつなぐ。規格は書かれていない型をつなぐことを禁じている。 | 動かした。型を atom:Double と書いたポートを持つ自作の LV2 が、断られずに読み込まれた。つながれた中身が列であることは読んで確かめた。<br>後: 同じ自作の LV2 が断られることを見る | 該当するプラグインが、列の中身を数値として読む (推測)。<br>入っているものでは起きない (201 本の atom のポートは全部 Sequence) | Sequence を受けないポートは、任意なら何もつながず、必須なら理由を付けて断る。 (小) | L1-15 |
| 134 | LV2 | 押しボタン型の LV2 のつまみが、押したままになる | (必須) trigger の入力ポートは、run の後に lv2:default へ戻す。<br>`lv2/lv2/port-props.lv2/port-props.meta.ttl:29-30` | `daw_plugin_host/src/lv2/ports.rs:256-268` trigger を読まない<br>`daw_plugin_host/src/lv2/audio.rs:539-565` run の後に入力の値を戻さない | 合っていない。pprops:trigger のポートは、run の後にホストが既定の値へ戻す決まり。daw_01 は印を読まない。 | 自作の LV2 で、trigger のポートが普通の param として並ぶことを動かして見た。run の後に値を戻す所が無いことは読んだだけ。<br>後: trigger のポートを持つ自作の LV2 で、1 にした次の run に既定の値が渡ることを見る | リセットやタップのボタンを 1 回押すと、毎回反応し続ける。<br>入っているものでは起きない (201 本に trigger は 0 本) | 印を読み、run の後に既定の値へ戻す。画面では押しボタンにする。 (小) | L1-16 |
| 135 | LV2 | 重い計算を起こす LV2 のつまみも自動化の対象に出す | (推奨) expensive のポートは、初期設定ではオートメーションや接続の対象に出さないのが望ましい。causesArtifacts・displayPriority・rangeSteps は表示の目安。<br>`lv2/lv2/port-props.lv2/port-props.meta.ttl:70-71`<br>`lv2/lv2/port-props.lv2/port-props.meta.ttl:81-82`<br>`lv2/lv2/port-props.lv2/port-props.meta.ttl:143-145` | `daw_plugin_host/src/lv2/ports.rs:189-194` 読むのは notAutomatic と notOnGUI だけ | 合っていない。規格は、expensive のポートを初期設定では自動化や接続の対象に出さないよう勧める。daw_01 はこの印を読まない。daw_gui 側も印を見ずにレーンを作る (C1-11)。 | 動かした。expensive と書いた自作の LV2 の param が「自動化できる」と届いた。<br>後: 自作の LV2 の param の印を見る | 重い param に変調を付けると、音が途切れたり CPU が上がったりする。<br>入っているものでは起きない (201 本に expensive は 0 本) | expensive のときは自動化できる印を外す。C1-11 の直しと合わせて効く。 (小) | L1-17 |
| 136 | LV2 | 範囲を書いていない LV2 のつまみが、違う値から始まる | (推奨) lv2:minimum と maximum は無くてもよい目安で、default はホストが最初に設定する値。sampleRate は範囲 (bounds) に掛かる。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:490-491`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:498-499`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:666-667`<br>`jalv/src/control.c:70-74` | `daw_plugin_host/src/lv2/ports.rs:293-303` 範囲が無ければ 0..1 とみなし、default をその中に収める<br>`daw_plugin_host/src/lv2/ports.rs:230-236` sampleRate のとき default にも掛ける | 一部合っていない。範囲が無いと 0〜1 と決めつけ、既定の値をその中へ丸める。既定の値に標本化周波数を掛けるかは規格の文がはっきりせず、jalv は掛けない。そこは違反とは言えない。 | 動かした。範囲なし・既定 440 のポートが 1 で始まり、範囲も 0〜1 になって 440 に戻せなかった。sampleRate の印付きで既定 0.25 のポートは 12000 で始まった。<br>後: 同じ自作の LV2 が 440 で始まることを見る | 範囲を書いていないプラグインが、作者の意図と違う値で始まる。<br>入っているものでは起きない (201 本に範囲の無いもの、既定の値が範囲の外のものは 0 本) | 範囲が無ければ、既定の値を含むように広げる。 (小) | L1-18 |
| 137 | LV2 | 音声信号で動かす LV2 の入力に、既定の値でなく 0 を流す | (推奨) CV 入力は、制御ポートと同じように値の説明 (minimum / maximum / default) を持ち、ホストは param として見せてもよい。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:207-209`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:490-491` | `daw_plugin_host/src/lv2/audio.rs:584-586` CV の buffer は 0 で埋めるだけ<br>`daw_plugin_host/src/lv2/ports.rs:238-239` CV を param に出さない | 合っていない。CV の入力は制御のポートと同じように既定の値を持てるが、読んでいない。値を動かす手段も無い。 | 動かした。既定 0.5 の CV の入力を持つ自作の LV2 に 0 が届いた。<br>後: 同じ自作の LV2 に 0.5 が届くことを見る | CV で音量などを決めるプラグインが無音になりうる。<br>入っているものでは起きない (201 本に CV は 0 本) | 既定の値でバッファを埋める。余力があれば param としても出す。 (中) | L1-19 |
| 138 | LV2 | LV2 へのノートや窓からの大きなデータを、黙って捨てる | (参照実装の作法) 入力の Sequence はホストの容量の範囲で event を並べる。あふれたときの扱いは規格に決まりが無い。<br>`lv2/lv2/buf-size.lv2/buf-size.meta.ttl:118-120`<br>`lv2/lv2/resize-port.lv2/resize-port.meta.ttl:55-58` | `daw_plugin_host/src/lv2/audio.rs:136-143` 入らない event は黙って捨てる<br>`daw_plugin_host/src/lv2/ports.rs:242-248` 容量は 16 KiB と minimumSize の大きいほう | 合っていない。入力の列は 16 KiB で、あふれた event は note-off も含めて捨て、記録も残さない。規格にあふれたときの決まりは無い。ノートなら 600 個以上入るので、普通の曲では足りる。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 1 回に 1000 個のノートを渡し、届いた数とログを見る | 16 KiB を超えるデータを窓から送ると音の側に届かない。極端に多いノートでは音が止まらないことがありうる。どちらもログに手がかりが無い。<br>入っているものでは起きない (そこまで大きなデータを送る実物は未確認) | 捨てた数を数えて main 側でログに出す。note-off を捨てたときは全部の音を止める。 (小) | L1-20 |
| 139 | LV2 | LV2 の出力の大きさを、相手の入力に合わせる指定を見ない | (任意) asLargeAs の出力は、指定した入力と同じ大きさ以上の buffer に繋ぐ。resize は任意の feature。<br>`lv2/lv2/resize-port.lv2/resize-port.meta.ttl:39-42`<br>`lv2/lv2/resize-port.lv2/resize-port.meta.ttl:29-32` | `daw_plugin_host/src/lv2/ports.rs:242-248` minimumSize だけを読む | 合っていない。asLargeAs も resize も任意の指定。どのポートも 16 KiB 以上あるので、相手の入力がそれより大きいときだけ足りない。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 TTL を数えて、入っている 201 本に asLargeAs が無いことを確かめた。<br>後: asLargeAs を書いた自作の LV2 で大きさを見る | 該当するプラグインで、大きな atom の出力が欠ける。<br>入っているものでは起きない | 読み込みの最後に、指定された相手の大きさに揃える。 (小) | L1-21 |
| 140 | LV2 | LV2 の版が分からず、古い置き換え済みのものも並ぶ | (推奨) 同じ URI の版が複数あれば、新しいほうだけを読み、ユーザーに知らせるのが望ましい。micro / minor が奇数、または minor が 0 の版は開発版と分かるように示す。 / lilv は、別のプラグインに置き換えられたものを画面から隠すよう勧めている (規格本文ではなく lilv の文書)。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:297-298`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:300-302`<br>`lilv/include/lilv/lilv.h:1145-1146` | `daw_plugin_host/src/lv2/scan.rs:56` version を空にする<br>`daw_plugin_host/src/lv2/world.rs:47-58` 版の選択は lilv に任せる<br>`daw_plugin_host/src/lv2/scan.rs:27-34` lilv_plugin_is_replaced を呼ばず、全部載せる | 合っていない。同じ URI で版が複数あれば lilv が新しい方を選ぶので、選び方は合っている。規格は、版を知らせ、開発版をそれと分かるように示すことを勧める。置き換え済みを隠すのは lilv の文書の勧め。 | 版の方は動かした。版の番号を書いた自作の LV2 を走査しても、一覧に版が出なかった。201 本のうち 199 本が、開発版にあたる minorVersion 0 であることも TTL を数えて見た。置き換え済みの印 (isReplacedBy) を見ないことは読んだだけ。<br>後: 版と置き換え済みの印を書いた自作の LV2 を走査し、結果を見る | どの版を使っているか分からない。作者が置き換えた古いものも一覧に並ぶ。<br>版が出ないのは Surge XT と LSP の LV2 全部。置き換え済みは 0 本 | 版を走査の結果に入れ、置き換え済みは一覧で隠す (使っている曲のために読み込みは残す)。 (小) | L1-22, L1-23 |
| 141 | LV2 | 起動中に LV2 を更新すると、古い説明のまま読み込む | (参照実装の作法) lilv の world は読んだ時点の manifest を持つ。<br>`lilv/include/lilv/lilv.h:664-667` | `daw_plugin_host/src/lv2/world.rs:81-89` URI が見つからないときだけ bundle を読み足す<br>`daw_plugin_host/src/module_cache.rs:252-292` world を一度読んだら、プロセスが終わるまで持ち続ける | 一部合っていない。一度読んだ説明 (TTL) を DAW を閉じるまで持ち続ける。走査は別のプロセスなので新しい説明を見て、読み込みは古い説明を見る。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 自作の LV2 の TTL を読み込みの後で書き換え、載せ直して新しい方が使われることを見る | 起動中に更新したプラグインで、増えたポートがつながらないまま動き、落ちることがありうる (推測)。DAW を起動し直せば直る。<br>入っているもので起きるかは未確認 | 走査の後に説明を読み直す。使用中の instance は古い方を持ち続けてよい。 (中) | L1-24 |
| 142 | LV2 | LV2 が知らせたエラーが、画面に出ない | (推奨) Error はユーザーに見えるように示すことが望まれる。Warning と Note は見たいときに見られればよい。 / エラーはユーザーに見えるように出す。<br>`lv2/lv2/log.lv2/log.meta.ttl:40-41`<br>`lv2/lv2/log.lv2/log.meta.ttl:48-49` | `daw_plugin_host/src/lv2/features.rs:204-226` 種別ごとに tracing へ出す。画面には出さない<br>`daw_plugin_host/src/lv2/features.rs:205-207` audio thread からのログは種別を問わず捨てる<br>`daw_plugin_host/src/lv2/features.rs:198-226` 種別ごとに tracing へ書く (Error は error)。画面には出さない | 合っていない。log:Error は「ユーザーに見えるように示す」ことが望まれる。daw_01 はログに書くだけ。警告と注記はログで足りる。jalv も端末に書くだけ。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: log:Error を出す自作の LV2 を読ませ、画面の知らせに出ることを見る | ライセンスが無い、ファイルが見つからない、などをプラグインが知らせても気付けない。<br>入っているもので起きるかは未確認 | main 側で受けた Error を daw_gui へ送る。 (中)<br>決めること: どこに出すか (下の状態表示か、通知か)。続けて出たときにまとめるか | L1-26, L2-22 |
| 143 | LV2 | LV2 の位置を送る所の注釈が、規格に無い文を引用している | (参照実装の作法) コードの注釈の引用は、規格の文と一致しているべき (この確認の決まり)。<br>`lv2/lv2/time.lv2/time.meta.ttl:45-52` | `daw_plugin_host/src/lv2/time.rs:10-11` time.ttl の文として「the host … sends a position only when it changes non-linearly」を引いている | 合っていない。注釈は time.ttl の文として英文を引用しているが、その文は規格に無い。送り方は jalv の jack.c と同じで、動作は正しい。 | 規格の clone を「linearly」で検索し、0 件であることをもう一度確かめた。<br>後: 注釈の直しだけ (検査は要らない) | 動作への影響は無い。次に読む人が規格の決まりと取り違える。<br>入っているものでは起きない (注釈だけの話) | 引用を消し、jalv の行を根拠として書く。 (小) | L1-28 |
| 144 | LV2 | 再生中の LV2 と同じファイルの関数を、同時に呼ぶことがある | (必須) lv2_descriptor() や extension_data() は、同じ .so のほかの関数と同時に呼んではならない。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:74-75` | `daw_plugin_host/src/lv2/plugin.rs:74-81` 読み込みの途中で lv2_descriptor と extension_data を呼ぶ。同じ .so のほかの instance は止めない<br>`daw_plugin_host/src/lv2/ui.rs:388-431` UI にも data-access で extension_data を渡す | 一部合っていない。規格は、lv2_descriptor や extension_data を同じ .so のほかの関数と同時に呼ばないこととしている。1 つを鳴らしながら 2 つ目を読み込んだり窓を開いたりすると、文字の上では外れる。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 自作の LV2 で、run の最中に extension_data が呼ばれた回数を数える | 実害は見つけていない。実物の extension_data は決まった表を返すだけ。<br>LSP と Surge XT の LV2 で、文字の上の違反にはなる。害は見つけていない | instantiate の直後に extension_data の結果を控えて使い回す。全部の音を止める直しは勧めない。 (小) | L1-30 |
| 145 | LV2 | LV2 が必須とする設定値を渡せなくても、黙って読み込む | (必須) プラグインは opts:requiredOption で必要な option を挙げる。opts:interface は instantiate の後で option を変える口。 / opts:requiredOption に挙げられた option は、ホストが必ず値を渡す。<br>`lv2/lv2/options.lv2/options.meta.ttl:27-29`<br>`lv2/lv2/options.lv2/options.meta.ttl:47-49`<br>`lv2/lv2/options.lv2/options.meta.ttl:81-82` | `daw_plugin_host/src/lv2/features.rs:135-142` sampleRate・min/max/nominal BlockLength・sequenceSize を渡す<br>`daw_plugin_host/src/lv2/plugin.rs:379-384` requiredOption を見ない<br>`daw_plugin_host/src/lv2/plugin.rs:256-283` rate や block 長が変わると interface を使わず作り直す<br>`daw_plugin_host/src/lv2/plugin.rs:379-393` check_required_features は lv2:requiredFeature だけを見る<br>`daw_plugin_host/src/lv2/ui.rs:98-110` UI も requiredFeature だけ<br>`daw_plugin_host/src/lv2/features.rs:135-142` プラグインに渡す option は 5 個で固定 | 合っていない。ホストは requiredOption の値を必ず渡す決まり。daw_01 はこの項目を読まない。渡している設定値の型と終わりの印は正しい。 | 動かした。知らない設定値を requiredOption に書いた自作の LV2 が、何も言わずに読み込まれた。窓の側も読んでいないことは読んだだけ。<br>後: 同じ自作の LV2 が、設定値の名前を挙げて断られることを見る | プラグインが断ったとき、失敗の理由が「NULL が返った」としか出ない。<br>入っているものでは起きない (201 本に requiredOption は 0 本) | 必須の feature を調べる所で一緒に調べ、渡せないものを理由に出す。 (小) | L1-31, L2-07 |
| 146 | LV2 | LV2 の窓が使う送り方のうち、2 つを受け取らない | (推奨) port_protocol は 0 か ui:PortProtocol の URID。ui:floatProtocol は 0 と同じ意味。知らない protocol は黙って無視する。 / atom のポートの中身を丸ごと渡す protocol。<br>`lv2/include/lv2/ui/ui.h:116-121`<br>`JUCE/modules/juce_audio_processors/format_types/juce_LV2PluginFormat.cpp:270-279`<br>`lv2/lv2/atom.lv2/atom.meta.ttl:443-447`<br>`lv2/include/lv2/ui/ui.h:119-121`<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_LV2PluginFormatImpl.h:3871-3906` | `daw_plugin_host/src/lv2/ui.rs:580-592` 受けるのは protocol 0 と atom:eventTransfer だけ。他は黙って捨てる<br>`daw_plugin_host/src/lv2/world.rs:298-313` floatProtocol / atomTransfer の URID を持っていない<br>`daw_plugin_host/src/lv2/ui.rs:580-592` 知らない protocol として無視する | 合っていない。0 と同じ意味の floatProtocol を番号で明示した書き込みと、atom を丸ごと渡す atomTransfer を無視する。知らない送り方を黙って無視するのは規格どおりで、違反ではない。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 自作の LV2 の窓から 2 つの送り方で書き、値が届くことを見る | この送り方をする窓では、つまみを回しても音が変わらない。<br>入っているものでは起きない (使う実物は見つけていない) | floatProtocol は 0 と同じに扱う。atomTransfer は次の回の入力として渡す。 (小) | L2-05, L2-23 |
| 147 | LV2 | LV2 の窓の任意の機能のうち、対応していないものの一覧 | (任意) fixedSize は noUserResize と同じ (ユーザーに大きさを変えさせない) に加え、UI も自分で変えない印。 / UI が動的にポートの通知を求める口。 / UI がホストに値の入力 (ファイルの選択など) を頼む口。 / UI の実行ファイルを、使い終わってもメモリに残す印 (非推奨)。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:198-201`<br>`lv2/include/lv2/ui/ui.h:191-193`<br>`jalv/src/jalv.c:392-444`<br>`lv2/include/lv2/ui/ui.h:391-393`<br>`jalv/src/gtk/jalv_gtk.c:325-348`<br>`lv2/lv2/ui.lv2/ui.ttl:102-106`<br>`lilv/test/test_ui.c:57` | `daw_plugin_host/src/lv2/ui.rs:104-107` リサイズ可否は noUserResize の有無だけで決める<br>`daw_plugin_host/src/lv2/ui.rs:49-64` UI_SUPPORTED に fixedSize が無い<br>`daw_plugin_host/src/lv2/world.rs:240-272` fixedSize のノードが無い<br>`daw_plugin_host/src/lv2/ui.rs:49-64` UI_SUPPORTED に無い<br>`daw_plugin_host/src/lv2/ui.rs:415-429` 渡さない<br>`daw_plugin_host/src/lv2/ui.rs:45-46` URI は ui#makeResident。コメントは「ui.ttl には残る」とするが、いまの ui.ttl にあるのは makeSONameResident だけ<br>`daw_plugin_host/src/lv2/ui.rs:49-64` UI_SUPPORTED に makeSONameResident が無い<br>`daw_plugin_host/src/lv2/ui.rs:320-331` RTLD_NODELETE なので中身は満たしている | 合っていない。大きさの固定 (fixedSize)、通知の申し込み (portSubscribe)、ファイル選びの依頼 (requestValue)、メモリに残す印の新しい名前 (makeSONameResident) に対応していない。必須に書いた窓は、規格どおり開かずに断る。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 TTL を検索し、入っている 201 本に fixedSize・portSubscribe・requestValue・makeSONameResident が 1 つも無いことを確かめた。<br>後: 各 URI を必須に書いた自作の LV2 で、窓を開けると判定されることを見る | これらを必須にする窓が開かず、つまみの一覧だけになる。固定の大きさの窓を伸ばせてしまう。ファイル選びを頼むボタンが効かない。<br>入っているものでは起きない | fixedSize は大きさを変えられない印と同じに扱う。makeSONameResident は対応の一覧に足す。portSubscribe は既に全部送っているので成功を返す。requestValue は要るプラグインが出てから。 (中) | L2-06, L2-10, L2-11, L2-20 |
| 148 | LV2 | LV2 の窓へ、音の入出力の音量の山を送らない | (必須) portNotification に挙げられたポートの変化を、挙げられた protocol で必ず UI に知らせる。peakProtocol はオーディオのポートの山の値を定期に送る。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:262-263`<br>`lv2/lv2/ui.lv2/ui.meta.ttl:469-479`<br>`JUCE/modules/juce_audio_processors/format_types/juce_LV2PluginFormat.cpp:721-731` | `daw_plugin_host/src/lv2/ui.rs:532-541` portNotification を読まず、入力と出力の全ての制御ポートの変化を送る<br>`daw_plugin_host/src/lv2/audio.rs:464-479` 全ての atom 出力の event を送る<br>`daw_plugin_host/src/lv2/ui.rs` peakProtocol を扱う所は無い | 一部合っていない。portNotification に挙げられたものは知らせる決まり。制御のポートと atom は全部送るので満たす。音のポートの山 (peakProtocol) だけ送らない。jalv・suil・JUCE のホストも送らない。LSP が挙げている 844 件は制御のポートで、値は届く。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 音のポートに peakProtocol を書いた自作の LV2 で、窓に届いた数を見る | 音のポートの山をホストに頼る窓で、メーターが動かない。<br>入っているものでは起きない (LSP のメーターが届いた値で動くかは実機で未確認) | 必要になったら audio 側で山を取って送る。 (中) | L2-08 |
| 149 | LV2 | LV2 の窓への知らせがあふれると、記録も残さず捨てる | (必須) atom:eventTransfer では個々の event を必ず UI に渡す。notifyType で要るものだけを選べる。<br>`lv2/lv2/atom.lv2/atom.meta.ttl:434-436`<br>`lv2/lv2/ui.lv2/ui.meta.ttl:294-298` | `daw_plugin_host/src/lv2/audio.rs:464-479` notifyType で絞らず全 event を ring へ。入らなければ黙って捨てる (コメント「次の buffer がまた送る」)<br>`daw_plugin_host/src/lv2/ui.rs:160-186` ring は最大の atom ポートの 2 倍 + 64 byte、UI は 16ms ごとに空ける | 一部合っていない。DSP から窓へ渡す入れ物があふれた分を捨てる。値は次がまた来るが、1 度だけの応答 (ファイル名など) は来ない。jalv も入らなければ失う。notifyType を見ずに余分に送るが、害は無い。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 あふれる量を出しての確認はしていない。<br>後: atom を大量に出す自作の LV2 で、届いた数と捨てた数を数える | 書き出し中や大量の知らせのときに、窓の表示が 1 回分抜けうる。<br>入っているもので起きるかは未確認 | 捨てた数を数えてログに出す。 (小) | L2-09 |
| 150 | LV2 | 掴んで回しているつまみを、オートメーションが引き戻す | (推奨) 掴んでいる間、ホストはそのポートを automation などで動かすのを止める。<br>`lv2/include/lv2/ui/ui.h:330-331` | `daw_plugin_host/src/lv2/ui.rs:617-627` touch → begin_edit / end_edit<br>`daw_plugin_host/src/lv2/audio.rs:394-429` 変調 (Mod) は掴んでいる間止める。automation の値 (Value) は止めない<br>`daw_gui/src/handler/automation_record.rs:591-603` engine の automation が止まるのは、再生中で automation を録音しているレーンだけ | 一部合っていない。ui.h は、掴まれている間はホストが自動化を止めるのが望ましいとしている (must ではない)。3 形式とも同じ作り。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 変調は掴んでいる間止まること、録音中のレーンも止まること、再生だけのレーンは止まらないことを確かめた。<br>後: 自動化された param を自作の LV2 の窓で掴み、離すまで値が動かないことを見る | オートメーションの付いたつまみをプラグインの窓で回しても、すぐ線の値へ戻されて試せない。<br>Surge XT や LSP など、窓を持つプラグイン全般 (オートメーションを付けたつまみだけ) | 掴んでいる間は値の書き込みも止める。離したら線の値に戻す。 (中)<br>決めること: 掴んでいる間、オートメーションを止めるか (3 形式共通)。DAW によって扱いが違う | L2-13 |
| 151 | LV2 | 掴んだまま窓が消えると、変調がそのつまみに効かなくなる | (参照実装の作法) touch(true) の後に離した知らせが来ないまま UI が閉じても、値を触れる状態に戻す (規格に明文は無い)。<br>`lv2/include/lv2/ui/ui.h:330-331` | `daw_plugin_host/src/process_scaffold.rs:271-276` GestureHold::clear のコメント「activate し直したとき」<br>`daw_plugin_host/src/clap_plugin.rs:361 / vst3_plugin.rs:370` CLAP と VST3 は on_activate で clear を呼ぶ<br>`daw_plugin_host/src/lv2/audio.rs:578-592` LV2 の on_activate は呼ばない<br>`daw_plugin_host/src/lv2/ui.rs:557-569` UI の drop でも呼ばない | 合っていない。離した知らせが来ないまま窓が消えた場合の後始末が、LV2 だけ無い。規格に明文は無い。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 CLAP と VST3 は動かし始めるときに掴みの記録を消すが、LV2 は窓を閉じるときも動かし始めるときも消さない。<br>後: 自作の LV2 の窓で掴んだまま閉じ、変調の値が届くことを見る | つまみを掴んだまま窓が閉じた後、その param だけ変調が掛からない。プラグインを載せ直すまで続く。ごく稀。<br>Surge XT と LSP の LV2 で起こりうる。実物では未確認 | 窓の片付けと、動かし始めるときに、掴みの記録を消す。 (小) | L2-14 |
| 152 | LV2 | 自分で大きさを変えた LV2 の窓に、外の枠が付いてこない | (参照実装の作法) 規格は X11UI の widget が Window であることだけを決め、子窓が自分で大きさを変えた場合を決めていない。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:142-149`<br>`suil/src/x11_in_gtk3.c:113-117`<br>`suil/src/x11_in_gtk3.c:285-347` | `daw_plugin_host/src/editor_window.rs:497-557` コンテナの event mask は StructureNotify と FocusChange だけで、子窓の変化を受けない<br>`daw_plugin_host/src/lv2/ui.rs:474-478` 開いたときだけ XGetGeometry で大きさを読む<br>`daw_plugin_host/src/editor_window.rs:856-870` 窓の event の処理。ConfigureRequest を扱わない | 合っていない。ui:resize を使わず X11 の窓だけを直接変える UI には追従しない。規格に決まりは無く、JUCE のホストも同じような作り。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: make test-wayland に、自分で大きさを変える自作の窓を足す | 該当する UI で中身が切れるか、余白が残る。<br>入っているものでは起きない (Surge XT と LSP は ui:resize を使う) | 子の窓の大きさの変化を受けて、ui:resize と同じ所へ流す。 (中) | L2-15 |
| 153 | LV2 | LV2 の窓は、最初の X11 用の窓しか試さない | (任意) 1 つのプラグインに複数の UI がありうる。対応する UI を選ぶ。 / 埋め込めない UI は showInterface で自分の窓を出せる。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:43-45`<br>`jalv/src/jalv.c:621-689`<br>`lv2/include/lv2/ui/ui.h:454-456`<br>`lv2/include/lv2/ui/ui.h:458-463`<br>`suil/src/instance.c:16-20` | `daw_plugin_host/src/lv2/ui.rs:84-96` 最初の X11 UI を採る<br>`daw_plugin_host/src/lv2/plugin.rs:179` 必須 feature を満たさなければ None にする (次の候補は試さない)<br>`daw_plugin_host/src/lv2/ui.rs:1-17` module doc: 埋め込むのは X11UI だけ。Gtk / Qt の UI は Par パネルで触る (わざと)<br>`daw_plugin_host/src/lv2/ui.rs:116-125` x11_only | 合っていない。最初の X11 の UI が条件に合わないとき 2 つ目を試さない。Gtk / Qt の UI と、自分で窓を出す UI (showInterface) は、わざと外している。どちらも規格上は任意。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: X11 の UI を 2 つ持つ自作の LV2 で、2 つ目が選ばれることを見る | 古い Gtk / Qt だけの LV2 は窓が出ず、つまみの一覧で操作する。<br>入っているものでは起きない | 開ける UI が見つかるまで順に試す。showInterface は求められたら。 (中) | L2-16, L2-17 |
| 154 | LV2 | LV2 に渡していない設定値の一覧 (色・題・表示の倍率) | (推奨) ホストの背景色・文字色を RGBA32 で渡す。窓の題は渡してよい。 / options の interface を持つ UI には、option の変化を後から渡せる。 / ホストは、プラグインが挙げた option の値を知っていれば渡す。<br>`lv2/lv2/ui.lv2/ui.meta.ttl:224-227`<br>`lv2/include/lv2/ui/ui.h:469-471`<br>`JUCE/modules/juce_audio_processors/format_types/juce_LV2PluginFormat.cpp:519-531`<br>`lv2/lv2/options.lv2/options.meta.ttl:93-94`<br>`jalv/src/features.c:20-57` | `daw_plugin_host/src/lv2/ui.rs:406-411` option は sampleRate / updateRate / scaleFactor だけ<br>`daw_plugin_host/src/lv2/plugin.rs:596-599` gui_set_scale は次に開くときの値を覚えるだけで true を返す<br>`daw_plugin_host/src/editor_window.rs:87-89` EDITOR_SCALE は 1.0 固定<br>`daw_plugin_host/src/lv2/features.rs:135-142` プラグインには sampleRate, min / max / nominalBlockLength, sequenceSize<br>`daw_plugin_host/src/lv2/ui.rs:406-411` updateRate と scaleFactor は UI にだけ | 合っていない。窓へ背景色・文字色・題を、プラグイン本体へ表示の倍率を渡さない。倍率は 1.0 固定なので、後から変える口が無いことの影響も今は無い。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。 TTL を検索し、入っている 201 本の説明に backgroundColor が無いことを確かめた。x42 は今は入っていない。<br>後: 自作の LV2 で受け取った設定値の一覧を記録する | 対応する窓が DAW の配色に合わせず自分の色で出る。動作には影響しない。<br>入っているものでは起きない | 色の 2 つと題、本体への倍率を足す。倍率を変えられるようにするときに、開いた窓へ伝える口も足す。 (小)<br>決めること: プラグインの窓を DAW の配色に寄せるか | L2-18, L2-19, L2-24 |
| 155 | LV2 | 「対応している」と受け入れた印を、LV2 に渡していない | (必須) 対応する feature は、URI と data を必ず instantiate に渡す。<br>`lv2/lv2/core.lv2/lv2core.meta.ttl:525-526`<br>`lv2/lv2/ui.lv2/ui.meta.ttl:66-68`<br>`jalv/src/jalv.c:79-92` | `daw_plugin_host/src/lv2/features.rs:28-42 / 144-159` inPlaceBroken と hardRTCapable は対応と名乗るが配列に入れない<br>`daw_plugin_host/src/lv2/ui.rs:49-64 / 415-429` noUserResize と makeResident は対応と名乗るが渡さない | 合っていない。ホストが対応する feature は必ず instantiate に渡す決まり。中身の要らない印のうち、受け入れるのに渡していないものがある。 | 動かした。inPlaceBroken を必須に書いた自作の LV2 は読み込まれたが、渡された feature の一覧にその URI は無かった。ほかの印は一覧を読んだだけ。<br>後: 対応の一覧と、渡した一覧が同じことを自作の LV2 で見る | 必須の印を一覧から探すプラグインが、見つからないとして読み込みに失敗しうる。<br>入っているものでは起きない (探す実物は見つけていない) | 中身の無い feature として一覧に足す。 (小) | L2-21 |
| 156 | LV2 | LV2 の窓を開き直すと、ファイル名などが空のことがある | (参照実装の作法) 規格に義務は無い。jalv は UI を作った後に patch:Get を送り、プラグインに今の値を出させる。<br>`jalv/src/jalv.c:447-472` | `daw_plugin_host/src/lv2/ui.rs:480-484` 開いた直後に全ての制御ポートの値を送る。patch:Get は送らない | 合っていない。jalv は窓を作った後に「今の値を出して」(patch:Get) と頼む。daw_01 は制御のポートの値だけを渡す。規格の義務は無い。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 自作の LV2 で、窓を開いた後に patch:Get が届くことを見る | 自分で聞かない窓では、開き直すとファイル名などの表示が空になる。<br>入っているものでは起きない (LSP の窓は自分で聞く。ほかは未確認) | patch の message を受ける入力があれば、窓を開いた後に patch:Get を 1 つ送る。 (小) | L2-25 |
| 157 | LV2 | 中身を返さない LV2 の窓が、空のまま残る | (必須) X11UI は instantiate で widget に Window を返す。<br>`lv2/include/lv2/ui/ui.h:158-159`<br>`lv2/lv2/ui.lv2/ui.meta.ttl:142-149` | `daw_plugin_host/src/lv2/ui.rs:464-479` handle の NULL は調べるが、widget が 0 でも成功にする | 合っていない。窓の番号を返すのは UI の義務で、返さないのは UI の違反。ホストは何も言わずに空の窓を出す。JUCE のホストも確かめるだけ。 | 読んだだけ (規格の引用箇所と daw_01 の該当箇所を開いて照合した。動かしてはいない)。<br>後: 番号を返さない自作の窓を開き、失敗として知らせることを見る | 空の窓が残り、ログにも理由が出ない。ごく稀。<br>入っているものでは起きない | 番号が 0 なら理由をログに出し、開くのに失敗した扱いで閉じる。 (小) | L2-26 |
| 158 | VST3 / CLAP | FX と楽器を兼ねる VST3 が、ピッカーで楽器にしか分類されない | (任意) VST3 は subCategories、CLAP は features で種別を名乗る。「Fx\|Instrument」は、FX であり楽器としても読み込めるという意味。OnlyOfflineProcess・OnlyARA・Analyzer は、普通のインサートには向かないという印。<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:60`<br>`vst3_pluginterfaces/vst/ivstaudioprocessor.h:83-87`<br>`clap/include/clap/plugin-features.h:24-25` | `daw_plugin_host/src/vst3_scan.rs:191-211` instrument の語があれば instrument だけ、無ければ何でも audio-effect。Fx と両方あっても片方しか残さない<br>`daw_gui/src/app_types.rs:130-142` features から種別を全部拾う (CLAP で複数を名乗れば全部出る)。知らない種別は FX になる<br>`daw_gui/src/handler/mixer.rs:700-714` マスターでは FX・映像・内蔵だけを一覧に出す。`f ` の絞り込みも種別で行う | 合っていない。CLAP の側は複数の種別を持てるのに、VST3 の走査が 1 つに絞ってしまう。OnlyOfflineProcess などの印も捨てるので、普通の FX と見分けがつかない。CLAP の note-detector と analyzer は FX として出る (隠れないので害は小さい)。 | 切り離した環境で動かした。走査に要る口だけの自作 VST3 に 4 つの class (Fx\|Instrument、Fx\|Reverb、Instrument\|Synth、Fx\|OnlyOfflineProcess) を並べ、--scan-plugins の出力を見た。順に [instrument]、[audio-effect]、[instrument]、[audio-effect] だった。画面で一覧から消えることは、コードを読んで確かめた (画面は動かしていない)。<br>後: vst3_scan の単体テストで、subcategories が Fx\|Instrument のとき features に instrument と audio-effect の両方が入ることを見る。 | FX と楽器を兼ねる VST3 を、マスターに挿そうとすると一覧に出ない。通常のトラックでも `f ` で絞ると出ない (絞らなければ出るので、挿すことはできる)。<br>入っているもので起きる物は見つけていない (Surge XT・VCV Rack 2・Redux が名乗る種別は、読み込めないので確かめていない) | subcategories を \| で分けて、Instrument と Fx をそれぞれ独立に見る (両方あれば両方入れる)。どちらも無ければ今と同じ audio-effect。 (小)<br>決めること: OnlyOfflineProcess や OnlyARA を名乗る VST3 を、一覧から外すか、そのまま出すか | NEW-01 |
| 159 | LV2 | MIDI 入力が複数ある LV2 で、最初の 1 本にしかノートが届かない | (推奨) lv2:designation が lv2:control のポートは、プラグインの主となる制御の口で、命令 (MIDI など) を送るのに使う。designation は、ホストがポートの役目を知るためのもの。<br>`lv2/lv2/core.lv2/lv2core.ttl (lv2:control)`<br>`lv2/lv2/core.lv2/lv2core.meta.ttl (lv2:control)`<br>`jalv/src/jack.c:492`<br>`JUCE/modules/juce_audio_processors_headless/format_types/juce_LV2PluginFormatImpl.h:3850-3866` | `daw_plugin_host/src/lv2/ports.rs:115-121` MIDI を受ける atom 入力のうち、番号が一番小さいものだけを覚える<br>`daw_plugin_host/src/lv2/ports.rs:269-291` designation は latency・freeWheeling・enabled だけを見る。control は見ない<br>`daw_plugin_host/src/lv2/audio.rs:481-505` 覚えた 1 本にだけノートを積む | 合っていない。番号の小さい MIDI 入力が主の口でないプラグインでは、control と書かれた口にノートが届かない。jalv は MIDI を受けるポートを 1 本ずつ外へ出し、JUCE は atom の入力すべてに同じ MIDI を書くので、どちらも届く。CLAP の note port が複数ある場合も先頭だけに送る (C2-39) のと同じ作り。 | コードを読んだだけ (動かしていない)。入っている LV2 の TTL 206 個を機械で数え、MIDI を受ける入力が 2 本以上のプラグインは 0 個、lv2:control の指定は 402 か所だった (1 本しか無いので、今は結果が同じ)。<br>後: MIDI 入力を 2 本持ち、2 本目に lv2:control を付けた自作の LV2 で、ノートが 2 本目に来ることを見る。 | 該当するプラグインでは、鍵盤や曲のノートで音が出ない。<br>入っているものでは起きない | MIDI を受ける入力のうち、designation が lv2:control のものを優先し、無ければ今と同じ最初の 1 本にする。patch:Get / Set を送るようにするとき (L1-04) も同じ口を使う。 (小) | NEW-02 |
| 160 | VST3 | つまみの並べ方の XML と、画面の縮小画像を使っていない | (任意) IXmlRepresentationController は、つまみを 8 個ずつなどのページにまとめて渡す口 (任意)。bundle の Resources/Snapshots には、一覧で見せるための画面の画像を入れられる (任意)。<br>`vst3_pluginterfaces/vst/ivstrepresentation.h:78-81`<br>`vst3_dev_portal_pages/pages/Technical+Documentation/Change+History/3.6.10/UI+Snapshots.html` | `daw_plugin_host/src/vst3_plugin.rs、vst3_scan.rs` どちらも読む所が無い | 合っていない。どちらも任意なので規格違反ではない。前者は CLAP の remote-controls (C1-18) と同じ役目。 | コードを読んだだけ。daw_plugin_host の中を読み、該当する口も画像を探す処理も無いことを確かめた。<br>後: 作るなら、その機能の検査で見る。 | 機能が無いだけで、困ることは起きない。<br>入っているものでは起きない | 物理コントローラーの割り当てや、画像つきのピッカーを作るときに、CLAP の remote-controls と一緒に考える。それまでは何もしない。 (中)<br>決めること: 物理コントローラーの割り当てや、画像つきのピッカーを作るか | NEW-03 |
