# DAW の画面そのものを MV にする

2026-12-21 にユーザーと確定した方針。映像トラックの合成結果 (立ち絵・画像・字幕・動画・映像効果) を
DAW 本体の画面に透過で重ね、その画面をオフラインで書き出して MV にする。Reaper 風の動画編集で MV を
作る代わりに、DAW を操作している画面ごと見せる。

## 1. 確定した見せ方

| 項目 | 決定 |
|---|---|
| 書き出し | オフライン。プロジェクトの fps で DAW 画面を 1 コマずつ描いてエンコードする。実時間の画面録画は OBS で足りるので作らない |
| 画面の状態 | 最初は書き出しを始めた時点の画面で固定する (再生ヘッドとスクロールの追従だけ動く)。「カメラ」レーンへ広げる設計は §5 |
| 重ねるもの | 今の映像トラックをそのまま使う (Transform・opacity・オートメーション)。DAW 画面がキャンバス。Video Preview 窓は残す |
| 解像度 | 書き出しではプロジェクトの解像度で DAW 画面を描き直し、UI はその大きさに並び直す。編集中は「書き出しと同じ大きさで表示」に切り替えられる |
| 編集中の操作 | 重ねた絵へのクリックは素通しにする。ショートカットで「配置編集モード」に入ると枠とハンドルが出てドラッグで直せる。表示の出し入れもショートカット |
| 可視化 | ソノグラム・波形 (流れる表示) とスペクトラム・オシロ (その瞬間の表示)。映像トラックに置ける新しいクリップの種類。映す音は可視化ごとにトラックかマスター (エフェクトとフェーダーの後) |
| 歌詞 | 漢字の歌詞の本文が正本。ノートは字を持たず、歌うかなは本文から求める。字幕はフレーズ 1 行のカラオケ風 |

## 2. 今の作り (2026-12-22 時点)

- 合成の SSoT は `group_compose::composite_and_place` で、preview (`view/preview_window.rs`) と書き出し
  (`render_video.rs`) が共用する。GPU への依存は `video_fx::VideoFxRenderer` trait (window の `Renderer` と
  `OffscreenRenderer` の両方が実装) で抽象化されている。
- preview は自分の窓と wgpu Device を持つ。動画フレーム (`frame_textures`) と画像 (`image_textures`) の
  texture はその Device にある。画像は main の Renderer にもサムネイル用に upload 済み (`drain_image_uploads`)。
- main 窓は `UiHost::frame_with_fonts` で `state.scene` を組み、`Renderer::render` で描く
  (`view/runner.rs` `render_frame`)。
- 書き出しの音は `AudioCommand::ExportWav` の freewheel。動画側が live の shmem を読めないものは sidecar
  (`.modenv` / `.launcher`) に焼く。
- 音の取り出しは `scope_bridge` (master) と `device_scope_bridge` (device 単位、16 slot) の shmem リング。

## 3. キャンバスの座標

- 位置は今と同じ正規化座標 (0〜1)。基準の箱 (`project_box`) は、**UI の領域にプロジェクトの縦横比で
  収めた箱** とする (preview の letterbox と同じ計算)。こうすると書き出し (UI = プロジェクト解像度 = 箱が
  画面全体) と編集中で相対位置が一致する。
- 「書き出しと同じ大きさで表示」を ON にすると、UI 自体をプロジェクト解像度で組んで窓に縮小表示し、
  箱 = UI 全体になる。OFF のとき、窓の縦横比がプロジェクトと違えば、箱の外の UI には絵が乗らない。

## 4. 段階

各段階は動く状態で commit する。

### P1 — 本体の画面に重ねて描く (2026-12-22 実装)

- preview から「合成の状態」(`frame_textures` / `image_textures` / `track_composites` / `master_fx` /
  `fx_engine` / `project_resolution`) を `VideoCompositor` に切り出す。描き先は `VideoFxRenderer`。
  preview と main 窓がそれぞれ 1 つ持つ (texture は Device ごとに別)。
- main 窓は `ui.frame` の後に、合成結果を `state.scene` の最前面へ push する。入力は UI に届くので、
  クリックは構造的に素通しになる。
- 動画フレームの upload 先を preview と main の両方にする (preview が閉じていても main で出る)。
- 表示の出し入れは `Shift+F12` (View メニュー「映像を画面に重ねる」、`AppConfig::screen_overlay_visible` に保存、
  既定は OFF)。script からは `daw.appSetScreenOverlayVisible(on)`。
- 実装: `daw_gui/src/video_compositor.rs` (`FramePlan` / `build_frame_plan` / `VideoCompositor`)。runner は
  `drive_video_plan` で plan を組み、`sync_screen_overlay` で合成の資源を作る / 捨て、`render_frame` で UI の後に描く。

### P2 — 配置編集モード (2026-12-22 実装)

- `Alt+F12` (View メニュー「映像の配置を編集」、script は `daw.appSetPlacementEdit(on)`) で入る / 出る。入ると
  重ね表示も ON にする。session-only (`UiEphemeral::placement_edit`)。
- モード中は本体の窓のマウスボタンを全部配置編集が受ける (何も無い所のクリックで下の UI を動かさない)。
  pointer の移動とホイールは UI にも流す。キー (ショートカット) はふだんどおり。
- 選択中クリップ (画像 / 字幕) のハンドル → 選択中トラックの Transform の枠 → 下にある絵の順に当てる。
  絵をクリックすると、画像 / 字幕ならそのクリップ、動画 / Transform 配置のトラックならそのトラックを選ぶ。
  同じ当たり判定をプレビュー窓でも使う (プレビュー窓でも絵のクリックで選べるようになった)。
- 角のドラッグは対角の隅を動かさない。画像は縦横比を保ち、字幕の枠は自由に変わる。Shift を押している間は反対になる。
  画像の既定はインスペクタの「縦横比 固定」(`AppConfig::aspect_locked`、既定 ON) で、幅 / 高さの欄にも効く。
  Transform の枠と拡大 X / Y の欄も同じ設定に従う (`placement_edit::scale_uniformly`)。
  「元に戻す」は歪んだ画像を画像本来の比率に戻す (中心は動かさない)。
- 実装: `daw_gui/src/placement_edit.rs` (`PlacementEditor` / 当たり判定 / ドラッグ / 枠の描画)。選択枠は
  `FramePlan::selection` に載り、プレビューと本体が同じ値を描く。
- 目印: モード中はキャンバス (書き出される範囲) の外周を描く。キャンバスいっぱいの Transform の枠は窓の縁に
  重なって見えにくい (ハンドルも縁)。

### P3 — 画面の書き出し (2026-12-22 実装)

- 入口: File → Export Screen Video... (映像の書き出し設定を「DAW の画面ごと書き出す」入りで開く)。
  Export Video... の設定にも同じチェックがある。音は今までどおり先に `ExportWav` (sidecar 込み) で書き、
  終わったら `AppData::start_video_stage` が画面ごとなら `TransportState::screen_export_request` を置く。
- runner (`view/runner/screen_export.rs`) が要求を拾い、event loop の 1 周 (`about_to_wait`) ごとに 60ms ぶん書き出しを進める
  (窓のフレームには乗せない。省電力や窓が隠れている間に止まるため)。
  1 フレーム = 書き出し用の `UiHost` (窓のものと別) でプロジェクト解像度の UI を組む → 映像トラックの絵を
  上に重ねる → 窓の `Renderer::composite_scene_to_texture` → `Renderer::read_texture_rgba` (daw-ui に追加。
  BGRA の surface は RGBA へ並べ替え) → `EncoderWorker`。UI が窓の device に上げた texture (サムネイル等) を
  そのまま描けるので窓の renderer を使う。1080p で約 35 fps。
- 映像トラックの絵は MP4 書き出しと同じ `export_layers::VideoLayers` (同期 decode・sidecar の変調 /
  ランチャー)。MP4 書き出しもこれと `EncoderWorker` に載せ替えた (絵の出方を 2 本に割らない)。
- 再生位置は各フレームの時刻に置き、`is_playing` を立てて `follow_playhead` を通す (追従スクロールは live と
  同じ経路)。終わったら再生位置 / 再生中か / アレンジの横スクロールを戻す。書き出し中の窓は、いま書いた
  フレームの縮小と進捗の modal だけ (`ui_ephemeral.capturing_screen` の間は書き出しの UI に modal を描かない)。
- 書き出しサイズで表示: View → 書き出しサイズで表示 (`Ctrl+F12`、session-only)。窓の UI もプロジェクト解像度
  で組み、合成した 1 枚 (popup は別の 1 枚) を窓に収める。pointer は UI の座標へ写し、IME の位置は窓へ戻す
  (`view/runner/export_view.rs`)。
- 未対応: メーター / スペクトラム等の UI は書き出し中は動かない (live の値しか無い)。動く絵が要るなら P4 の可視化を置く。

### P4 — 可視化 (ソノグラム・波形・スペクトラム・オシロ) (2026-12-22 実装)

- **映像効果の device にした** (当初案の `ClipContent` ではなく)。`common::video_fx` の
  `VideoFxCategory::Visualize` に 4 種 (`builtin.video.vis_{sonogram,waveform,spectrum,oscilloscope}`)。
  param (色相・彩度・明るさ・時間幅・周波数の上下・背景の不透明度・ゲイン) は他の映像効果と同じく
  インスペクタの param パネルで触り、オートメーション / 変調が効く。置き場所は Transform で動かす
  (絵はトラックの合成画の下 1/4 の帯 `visualizer::VIS_DEST`)。理由: param 面・自動化・配置を既存の
  映像効果の仕組みがそのまま持っている。
- 映す音: 置いたトラックの post-fader。param 0「Master を映す」(lane の既定値、自動化は見ない) が on なら
  master のバス (master fx の前の和)。engine は compile で可視化 device ごとに `NodeOp::ScopeTap` を
  schedule の末尾に積み、`device_scope_bridge` の slot へ書く (内蔵 device の scope と同じ口。
  `ScopeSink` で書き先を差し替えられる)。GUI は可視化 device の id を常に `SetDeviceScopes` に入れる。
- live: UI スレッドが slot を直接読み (`visualizer::VisLive`、device ごとの mono 履歴 30 秒)、
  `build_frame_plan` が CPU で BGRA を描いて `PlanItem::Vis` に入れる。窓ごとの texture へは
  `VideoCompositor::sync_visualizers` が上げる。
- 書き出し: 音声の freewheel が同じ `ScopeTap` の書き先を `export_taps::ExportTaps` に差し、`export_vis::VisRecorder` が
  その音の WAV に載る位置で記録して `.vis` sidecar (`common::vis_sidecar`) を WAV の隣に書く。動画の後段は `VisExport` が出力
  フレームの時刻で sidecar を引き、live と同じ `VisRenderer` で描く。
- 書き出しの先頭でも絵は続きから始まる: 可視化が遡る分だけ範囲の直前を先に書き出し、その記録を継ぎ足す (`visualizer_lead_range`)。

### P5 — 漢字の歌詞 (モデル) (2026-12-22 実装)

- `MidiContent.lyric_text` (本文、表示の正本) と `lyric_readings` (ルビの無い漢字の並び → ひらがな。
  VOICEVOX から取った値を保存し、engine が無くても対応を引ける)。規則は `common::lyric_text`:
  1 行 = 1 フレーズ、かなは 1 モーラ (拗音込み)、漢字の並びは直後のルビ `明日(あした)` / `（）` か表の読み、
  `ー` はメリスマ、空白・句読点はノートを取らない。
- 読みは `VoicevoxClient::reading` (`/audio_query` の既定 talk 声、talk query と同じディスクキャッシュ)。
  送り仮名で読みが変わるので直後のかなも付けて聞き、返った読みの末尾から外す (`ReadingQuery`)。
- 届いた読みは本文から決まる派生データなので、取り消しの段にせず、履歴の中の曲にも書く (`SongDoc::write_derived`)。段にすると、
  取り消しで読みだけが消えて聞き直されず、自動で聞き直すと今度はやり直しが消える。
- 聞けなかった読みは、聞けるようになったら聞き直す (`AppData::resume_lyric_readings`): 書き出し・焼き込みの間に届いたものは
  終わったとき、エンジンが応答しなかったものは声の一覧か歌の合成が通ったとき、ほかのタブが聞いている漢字はその答えが返ったとき、
  取り消し・やり直しで戻った本文の漢字はそのとき。
  エンジンが断った漢字は、同じことを聞いても断られるので、歌詞を直す・取り消す・曲を開き直すまで聞かない。
- 対応は前から 1 モーラ = 1 ノート (時刻順、同時刻は高い音が先)。読みの分からない漢字に当たったらそこで
  止め (`Alignment::unresolved`)、先を割り当てない。余ったノート / モーラは `extra_notes` / `extra_morae`。
- ノートは歌う字を持たない (2026-12-29 ユーザー決定)。歌うかなは、使う所で本文とノートの並びから求める (`Alignment::sung`)。
  本文が足りないノートは歌詞なし (「ら」)、読みの分からない漢字から先は、読みが届くまで歌わない。過不足は P6 のパネルが印で見せる。
- かなの直後の括弧もルビ (`迷う(お)`)。その音の数だけ手前のかなに付き、続くかなより多ければ前の漢字までまとめる
  (`迷う(まよお)`)。ルビは書いたとおりに歌う。間に空白があればルビにせず、中も歌う。
- 版 58 までのノートごとのかなは、開くときに本文にする (`common/src/project/lyric_migration.rs`)。は・へ・う のように読み替えの
  掛かる字は、読みの表に字のままの読みを入れて、歌い方を変えない。
- script: `daw.appSetClipLyricText(trackId, clipId, text)` / `daw.appClipLyricsJson(trackId, clipId)`。

### P6 — 歌詞シートのパネルとピアノロール (2026-12-22 実装)

- エディタの段に「歌詞」タブ (`EditorTab::Lyrics`、`view::lyric_sheet_tab`)。歌声トラックを dropdown で選び
  (選ぶとトラックの選択が移る。既定はカーソルのトラック、歌声でなければ最初の歌声トラック)、クリップを曲順に、
  続けてランチャーのセルを列の並び順に、中身ごと 1 回 (リンクは「リンク ×n」。アレンジにもセルにもあればアレンジの側) 並べる。
  セルの見出しは小節の代わりに列の名前 (`vocab::scene_title`、2026-12-29 ユーザー決定)。
- 入力欄は本文の 1 行 = 1 欄 (daw-ui の text_input は 1 行なので、1 行 = 1 フレーズの書式にそのまま合わせた)。
  Enter / 外クリックで確定、空にして確定するとその行を消す。Enter は次の行の欄へ移り、終わりの行の次には空の欄が開く
  (書くと行を足す。打たずに離れれば消える。歌詞の無いクリップだけは空の欄をいつも出す。2027-01-01 ユーザー決定)。
  Tab / Shift+Tab は、クリップをまたいで次 / 前の欄へ移る (空の欄は開かず、端では動かない)。
- 合わない印: 見出しに「ノートが n 足りません / 余っています」「読みの分からない漢字があります」(赤)、行の右に
  流れるかな (ノートの無いモーラは `[は]`、読み待ちは「読み待ち: 漢字」、赤)。波線ではなく文字色と括弧で出す。
- ピアノロール: 歌詞の行を、歌うノートの真上の帯に出す ([plan_lyric_strip.md](plan_lyric_strip.md))。ノートの中には歌うかなを出し、読みを待っているノートには「…」を出す。
- 未対応: 入力欄のカーソル行のノートを PR / アレンジャーで光らせる (後回し)。

### P7 — 歌詞の字幕 (2026-12-22 実装)

- 新しいクリップ種は作らず、**字幕 (Text クリップ) の出どころ**を選ぶ: `TextContent.lyric_track: Option<u32>`。
  インスペクタの字幕の帯「歌詞」で「(本文)」か歌声トラックを選ぶ。見た目 (フォント・位置・塗り・縁・影・
  フェード・自動化) は字幕のものをそのまま使う。歌詞の字幕は読み上げない (`Clip::reading`)。
- 出す行 (`common::lyric_karaoke::karaoke_at`): 歌声トラックでいま鳴っているクリップ (`RowTimeline::track_scan`、
  ランチャーの行も同じ) の本文から、歌い出しの 1 拍前 (`LEAD_BEATS`) に来た最後の行。歌い終えて 1 拍
  (`HOLD_BEATS`) で消す。前の行をまだ歌っている間は次の行に替えない (続けて歌うフレーズ)。クリップの端でも
  前後のクリップを見て先に出し・少し残す。ルビと `ー` は出さない。
- wipe: かたまり (かな 1 字 / 漢字の並び) ごとに、受けたノートの最初の頭〜最後の終わりで線形に塗る。
  `ー` のノートは直前のかたまりの区間を伸ばす。歌った所 = 塗り色、まだの所 = 塗り色を暗くした色 (×0.45)。
- 描画: daw-ui renderer の `GlyphArea.highlight` (先頭 n 文字 = 小数可 を別の色)。renderer が実 glyph の位置で
  境目を測り、clip で 2 枚 (塗った側 / 残り) に割ってから plain / effect (縁・影) の各 path に流す
  (`pipelines::prepare_text_effects`)。回転した字幕では境目が回転前の縦線になる。
- 本文とノート: ノートを足す・録音する・消す・移す・割る・結合する操作は本文を直さず、ノートは本文を前から歌う
  (過不足は歌詞タブが赤で示す。[plan_note_ownership.md](plan_note_ownership.md) §3)。Glue は本文を曲順に行で続ける
  (1 つを割った片どうしなら 1 回)。

## 5. カメラのレーンと、本体の中のプラグインエディタ (2026-12-25 設計、実装の状況は §5.8)

見せ方は 2026-12-25 にユーザーと確定した。実装の形はコードと依存ライブラリのソースを読んで決め、レビュー (46 件) を反映した。
前提は動かして確かめた (§5.7)。

### 5.1 確定した見せ方

| 項目 | 決定 |
|---|---|
| カメラのレーン | 曲に 1 本。アレンジ上部にセクション / コードの帯と並べ、隠せる |
| ショット | 画面の見た目の状態一式。開始時刻だけを持ち、次のショットまで続く。最初のショットより前は最初のショット。1 つも無ければ書き出し開始時の画面で固定 (今まで通り。エディタは本体の中に出しているものだけ映す) |
| 移り方 | カットだけ。動きが要るときは、ショットに移り方の長さを足す |
| 手元の画面 | 「カメラ」ON の間だけ従う (既定 OFF)。手で動かすと外れ、次の再生 / シークで戻る。OFF で ON の前の画面に戻る |
| 横スクロール | ショットごとに 連続 / ページ / OFF。手のスクロールでは変わらない |
| 操作の記録 | 記録モードは作らない。再生中もショートカットで現在時刻に置ける |
| 書き出し中の live 表示 | DAW が描くものは内蔵エフェクト内も含めて動かす |
| プラグインエディタ | DAW の画面の一部として、本体の中に浮かぶパネルで開き、操作もできる。クリップ等の素材は作らない。既定の開き先 (本体の中 / 別の窓) は設定で選び、エディタごとに行き来できる。既定は本体の中 (2026-12-26) |
| エディタの大きさ | 角のドラッグ = プラグイン自身のリサイズ (非対応なら枠を動かさず知らせる)。`Ctrl` + 角のドラッグ = 縦横比を保った絵の拡大縮小 (2026-12-26 に入れ替え)。インスペクタに数値の欄 |
| 重なり順 | DAW の画面 → エディタ → プラグインのメニュー → 映像の重ね絵 |
| ショットとエディタ | 開閉・位置・大きさ・重なり順をショットが覚える。別の窓に出していても、書き出しでは本体の中に描く。位置と大きさは見方 (`*` を付けない) |
| カメラ ON と別の窓のエディタ | 窓はそのまま残し、本体の中にも同じ絵を映す (書き出しと同じ見た目を確かめる)。操作は窓の側で行う |
| 書き出しの時間 | エディタが映る区間は、その長さ以上の実時間が余計にかかる |

### 5.2 ショットのデータ

- `Song.camera: CameraTrack { shots: Vec<Shot> }`、`Shot { id, start_beat, name, look: ShotLook }`。開始時刻順、同じ時刻には 1 つ。
  編集は `edit_song` だけを通す。`.daw` の版を上げる。wire には空で載せる (engine は使わない。`PluginInstance` の
  手書き Encode が先例)。型のファイルは `WIRE_SOURCES` に足す。
- **入れる**: アレンジの縦横・行高・折り畳み・レーンの表示、`PanelLayout`、インスペクタ / マスターパネルの開閉と幅、Rack、Mixer の
  開閉と scroll、ランチャー、帯の表示、クリップのエディタの対象と見方、表示の対象を決める選択、内蔵シンセの窓とエディタ。
  選択は時間範囲 (ショットの頭からの差 × アレンジの行) とセルで持つ。エディタの中のノートや点の選択は、そのクリップの行と範囲に均す。
- **入れない**: ループ、試聴、snap、新規ノート長 (聴き方・道具)、テーマ (アプリの設定)、メニュー・hover・drag (一時状態)。
- **px を解像度から切り離す**: 横は左端の拍 + 可視拍数、ピアノロールの縦は上端の音高 + 可視半音数、アレンジの縦は先頭行の id +
  行内の割合、行高はレーン領域に対する割合。インスペクタ等の幅は文字が固定 px なので px のまま。内蔵シンセの窓は大きさが
  固定なので位置だけ。Mixer の横は先頭の列のトラック id + 列内の割合。
- **エディタの配置**は、正規化した左上 + 拡大率 + 重なり順を device id ごとに持つ。別の窓の `plugin_editor_windows` とは分ける (窓の
  座標は入れ子の X のもので、画面上の位置ではない)。本体の中に出したことの無いエディタは、インスペクタの右隣から順にずらした初期値を使う。
- Mixer の横とインスペクタの縦の scroll は `UiHost` の中にあり、書き出しから見えないので `ScreenLook` に持ち、`UiHost` へは毎フレーム書く。マスターパネルと
  歌詞シートの縦の scroll は入れない。
- ショットに無いエディタは映さない (一覧ごと置き換える)。
- 指す track / device / clip が消えても剪定せず、適用時に無いものを飛ばす (Undo で戻る)。
- **左端は絶対拍ではなく、ショットの頭からの差** (`L - t0`) で持つ。頭と一緒に動くものを指している限り、時間操作では `t0` だけが動く。
- **エディタの対象**は、置いた時点でクリップがショットの頭を含んでいれば「このトラックの、ショットの頭にあるクリップ」(track id だけ。
  オートメーションはレーンの key)、含んでいなければ `ClipKey` で持つ。適用時に引くので、分割 / Glue / 複製 / 移動で id を付け替える
  補償コードが要らない (不変条件 1)。
- **時間操作** (範囲の削除 / 挿入 / 複製 / 貼り付け、セクションの移動 / 複製) では、ショットを「区間ごとに一定の値」とみなし、
  境界で割って後続の見た目を保つ。割った後ろの片の差は「割る時刻に見えていた左端 - 割る時刻」で作り直す (ページの区切りが保たれる)。
  操作の前に、最初のショットが拍 0 に無ければその写しを拍 0 に置く (先頭の区間の見た目を守る)。頭から離れた所を指す選択・開いている
  クリップ・追従しない左端は、指すものと一緒に動くように差を直す (`Shot::ripple`)。別のプロジェクトへはショットを貼らない。
- ショットは `song_end_beat` に入れない (曲を延ばさない)。

### 5.3 適用

- `apply_shot_look` (見た目) と `place_shot(beat)` (横の位置) を live と書き出しで共用する。live は `drive_camera` が窓のフレームの頭で 1 回回す。追従は時刻だけの式 (`v` = 可視拍数、`t0` = ショットの頭、`L` = 保存した左端):
  連続 = `max(0, t - v/2)`、OFF = `L`、ページ = 基準 + `floor((t - 基準)/v) * v`。ページの基準は、`t0` が `[L, L+v)` にあれば `L`、
  無ければ `t0`。頭から数えると、区切りの直前に再生ヘッドが画面の外へ出るため。左端は 0 で下限を切る。最初のショットより前も実際の
  `t` で式を回す (止めると再生ヘッドが映らない)。
- 式は (方式, 位置, 基準, 可視幅, 範囲) の純関数 1 本にし、クリップのエディタにも使う (方式は共通、位置は窓の中の拍、ページの基準は
  常に保存した左端)。鳴っていないセルと窓の外では動かさない。
- カメラが従っている間と、ショットのある書き出しでは `follow_playhead` を呼ばない (左端を書くのは `place_shot` だけ)。手の
  スクロールで外れた後は、いつもの手動スクロールと同じく `arrange_follow` が Off になる (しないと、動かした先から引き戻される)。新しいショットの追従方式は直前のショットから継ぎ、無ければ `FollowMode` の既定。
- look 全体を書くのは**効いているショットが替わったとき** (と復帰、ON にしたとき、そのショットの編集) だけ。tick ごとに書くのは追従の左端だけ。
- 状態は Off / Following / Detached (タブごと、保存しない)。
  - 離脱は「最後に適用して書いた画面 (`ScreenState` + `SidePanels`) と今の画面が違う」で判定する。帯でショットを選ぶのは画面の選択ではないので離脱しない。**ユーザーによる選択の変更も離脱** (直後のカットで編集対象が替わると、
    Delete 等が別のものに当たる)。Undo や削除に伴う選択の変化は、比較の基準を取り直す。
  - 適用を止める間: ドラッグ中 / 文字入力中 / メニューや modal が開いている間 / **録音中** (仮想鍵盤の宛先が移って録音が欠けるため)。
    解けたら、その時刻のショットを 1 回適用する。
  - 適用のきっかけは Following のときだけ効く。Detached から戻すのはシークと再生開始、それに `C` で置いたとき (今の画面 = そのショット)。
  - 復帰はシークと再生開始。ON の間は `reveal_beat_in_arrange` (Home / End) を呼ばない (呼ぶと必ず離脱に落ちる)。
  - 適用のきっかけ: 再生 tick / シーク / レーン領域の変化 / ショットの編集 / Undo・Redo。
- インスペクタとマスターパネルの開閉・幅は `ui_prefs` (アプリの設定) にある。上書き層は作らず、値を直接書き換えて元の値を base に
  退避し、`app_config` の保存と別タブへの切り替えでは base を使う。適用と解除のたびに `sync_meter_control` を呼ぶ (解析器が止まったままになる)。
- **base は `ProjectState::view_base` に 1 つだけ**持つ (サイドパネルは全タブ共通なので `UiPrefs::side_base`)。無ければ採り、使う側 (カメラ ON / 書き出し) が居なくなったら戻す。書き出しの後片付けは元のタブへ
  当てる。カメラ ON のまま書き出したら base は残し、始めたときの画面 (`ScreenExport::screen`) に戻して当て直す。別のファイルを開くときは捨てて Off に戻す。
- **保存**: ON の間と**書き出し中**は元の見方 (base) を退避し、`snapshot_view_state` は look の項目を base から取る。
  書き出し中も autosave が走るため、退避しないとショットの画面が保存される。
- 書き出しの 1 コマ目とカットの直後は、前フレームの rect に依存する値 (`last_arrange_lanes_size` 等) が落ち着くまで捨てフレームを
  描く (上限つき、達したらログ)。
- 書き出しに描かない窓: 履歴 / 設定 / ラウドネス / 仮想鍵盤 / リソースモニターの内訳と、modal・進捗・知らせの類の全部。画面の段で
  終了しようとしたときの確認は、窓の側に出す。

### 5.4 書き出し中の live 表示

- 今の 2 段 (音 → 画面) を保つ。1 段にまとめると、描画と encode の遅さがエディタの動きに混ざる。
- マスターの表示は WAV から `MasterAnalyzer` で作る。トラック peak / GR / Limiter GR / ボイス / ランチャー行 / 変調は sidecar `.live` に
  id と **WAV のサンプル 0 からの位置**で記録する (engine の位置のままだと、プラグイン遅延のぶん音とずれる)。
- EQ のスペクトラムはサンプルを記録して daw_gui の解析器で描く。録るのは「どれかのショットがインスペクタに出すトラックの EQ 全部」
  (音の段は画面を組む前なので、見えている行からは決められない)。書き出しの `DeviceScopeTap` は 16 枠の固定をやめて slice にし、
  記録はメモリに溜めず順にファイルへ書く。
- 論理時刻: `FrameInput.now` / `Ui::now()` を足し、`ui/` の `Instant::now` を置き換える。`level_meter` の peak は描画回数ではなく
  dt で減衰させる (マスター行も同じ widget)。書き出しはコマごとに `frame_now` も論理時刻に置き、捨てフレームでは進めない (dt = 0)。
- 書き出しの表示値は `ScreenExport` が 1 つの構造体で持ち、event loop へ戻るたびに `AppData` と入れ替える。30Hz の poller が
  live の値を送り続けるので、入れ替えないと記録値が上書きされる。
- 内蔵シンセ FM4 の図 (点・波形・配線の明るさ) も `.live` に録る (2026-12-28)。中身は daw_plugin_host が共有メモリ
  (`common::fm4_view`) に書いているので、書き出しの engine が**自分専用の枠**に「この FM4 を見たい」と頼み、1 ブロックごとに
  読んで書く (`Fm4ViewRecorder`)。画面の枠を借りると、画面が毎フレーム要求を整理して録音中の枠を消す。録るのは EQ と同じく
  「どれかのショットに映りうる FM4 全部」(`ScreenDevices`)。位置はほかの表示値と同じく、その音が WAV に載る所 (列の
  頭から FM4 までの遅れを引く。先の遅れは WAV の側で頭から切り落とされる)。中身は変わったときだけ来るので、頭のコマに掛かるブロックまでのものは頭にも置く。検査は
  `daw_gui/tests/wayland/screen_export_camera.rs` の `fm4_moves_with_the_exported_sound`。

### 5.5 本体の中のエディタ

- compositor は daw_plugin_host の `editor_shell` に残す (`plan_wayland_native.md` §4.1)。**専用の Unix socket** で wl-shell と daw_gui が
  直接、絵 (fd)・入力・カーソル・popup の配置を運ぶ。今の IPC は fd を運べず、plugin-main を通すとプラグインの描画中に入力が詰まる。
  開閉・リサイズ・置き場所は今まで通り `PluginCommand` / `PluginEvent`。
- X 窓ごとに「親の窓を出すか」と「daw_gui へ絵を送るか」を**別々に**持つ (窓だけ / 本体だけ / 両方 = 書き出し / どちらも無し =
  GUI を生かしたまま隠す)。buffer は利用者を数え、全員が使い終わってから 1 回だけ release する。
  - **wl-shell が最新の 1 枚を次の commit まで持つ** (自分も利用者の 1 人)。静止したエディタは新しい絵を出さないので、出し先が増えた
    とき / daw_gui の再接続 / GPU の作り直しでは、これを送り直す。
  - daw_gui へ貸すのは窓ごとに 1 枚まで。返る前に来た分は送らず、手元の最新の 1 枚だけを残して古い方を返す (daw_gui が止まると
    Xwayland が上限なしに buffer を作り続けるため)。
- message は「buffer を作る (fd、1 回だけ) / commit / 返却 / 破棄」。xid を世代の印にし、daw_gui は知らない xid の絵を捨てる (`Map` が必ず先に来る)。
  plugin-main は map の前に xid・device・出し先を wl-shell へ渡す。受け手は形式と modifier・plane 数・寸法・fd の大きさ
  (`vkGetImageMemoryRequirements` 以上) を確かめ、両端とも non-blocking にする。
- 受信・コピー・返却は専用の thread が行い、event loop は描くために起こすだけ (窓の描画に乗せると、窓が隠れたとき止まる)。
- ショットの切り替えでは GUI を破棄しない。ショットに出るエディタは、カメラ ON と書き出し開始のときに先に開いておく。
- **絵**: dmabuf を ash で import し、自前の texture へ GPU の中でコピーしてすぐ返す。wgpu 29 に dmabuf の import API は無い。遷移と
  生のコピーは encoder を分ける (混ぜると panic)。release のために `device.poll` を回す契機を持つ。
  - device は `GpuState::new` の 1 か所を `open_with_callback` + `create_device_from_hal` に替えて `VK_EXT_image_drm_format_modifier` と
    `VK_EXT_queue_family_foreign` を足す。対応が無ければ今の作り方に戻し、本体の中のエディタだけを使えなくする。
  - **入れ子の feedback は daw_gui が import できる modifier だけに絞る (必須)**。絞らないと Xwayland は圧縮つきの modifier を選び、NVIDIA では
    絵は出るが Vulkan の規則に反する (§5.7 の 1)。別の窓だけで使うエディタも非圧縮になる。
  - 同期: NVIDIA は syncobj を出さない限り Xwayland が commit の前に GPU の完了を待つ。syncobj を入れるときは本体側の acquire / release も
    同時に作る。implicit sync の GPU では、コピーの前に dmabuf の fd が POLLIN になるのを待つ。
  - shm だけの経路は試作用。Xwayland は 2D のプラグインでも dmabuf を使うので、shm だけにすると、別の窓の GL エディタまでソフト描画に
    落ちる。import できないときは、そのエディタを別の窓に戻して 1 回知らせる。
- **frame callback**: 描いた後に返す。パネルが画面外 / 本体の窓が隠れている / daw_gui が応答しないときは、50ms 待ってから wl-shell が返す。
  待たせている合図は窓 (`Win`) が持ち、窓を下ろすときに必ず流す (失うと Xwayland が次の絵を出さなくなり、出し先を替えた所で固まる)。見えていないタブのエディタへは絵を
  送らず、wl-shell の合成 (隠している間の描画) に落とす。
- **入力**: `input.rs` の注入部を窓と本体の両方から呼ぶ。入力元 (`InputSource`) を区別し、Leave は自分の focus だけを外す。
  本体の側で押したボタンは、入力元が替わるときと口が切れたときに離す (離したことは後から届くか、もう届かない)。
  パネルに focus がある間のキーは全部入れ子の seat に流し、ホストのショートカットは今の key grab に任せる。キーは evdev の番号で
  送り、自動リピートは送らない (X 側が自分で繰り返す)。
  キーを受けるのは、focus を持つ 1 枚だけ。focus は、開いたとき (使っている最中の文字の欄とほかのエディタからは奪わない) と、
  枠・角・中身・メニューを押したときに取り、外を押すまで続く。持っている間は、タイトルバーと外枠をアクセント色にする
  (本体の窓が前面でない間と、書き出しの絵では付けない)。確認の画面 (dialog) が開いている間は受けない。
  内蔵シンセ・Auto Filter の画面も同じ規則で focus を持つ (色が付き、Ctrl+W / Esc で閉じる。ほかのキーは本体が使う)。
  どの画面が持つかは、色もキーも `view::device_windows::focused` に聞く。
  NumLock・CapsLock と配列の状態も渡す (キー番号だけだと、テンキーの数字が矢印や End になる)。winit は渡さないので
  `view/wayland_seat.rs` で受ける。別の窓でも、親の `modifiers` を入れ子へ写す。
- **変換の窓 (fcitx5)**: 入力欄の位置を XIM に伝えないプラグイン (VCV Rack) では、fcitx5 が窓の左下の下 = エディタの外に出す。
  そのときだけ、最後に押した所の近くへ寄せる (`editor_shell/src/ime.rs`。別の窓でも同じ)。
- **つまみの無限ドラッグ**: カーソルを隠して `XWarpPointer` するプラグインは、Xwayland が固定 + 動きの量に読み替える。
  本体の窓も固定し、加速後と加速前の量を両方送る (winit は加速前しか渡さないので `view/wayland_seat.rs` で受ける)。
  プラグインがカーソルを戻した位置は wl-shell が覚え、放すとき (`Ask::Unlock`) に 1 回だけ渡す。固定の間は絶対位置を渡さない。
- **角と ✕**: パネルが本体の窓からはみ出しても、見える所へ寄せて出す。
- **ファイルのドロップ**: エディタの中身の上なら、プラグインへ渡る。アレンジのクリップ / セルを運んでいる間は、入る・動く・出る・落とすを
  そのまま伝え (`ToShell::Files*`)、落としたらクリップの移動は取りやめる。他のアプリからのファイルは、中身が届くのが落とした後なので、
  そのときに入ると落とすをまとめて伝える (運んでいる間、プラグインは反応しない)。ほかの浮かぶ窓の上に落としても、裏のアレンジには入らない。
- **clipboard**: 接続 B の focus に頼る中継は、パネルでは両方向とも動かない。focus が移るときに daw_gui の文字列を渡し、X 側の copy は
  daw_gui へ送る (UTF-8 の文字列だけ)。
- **枠と絵は 1 エディタ 1 組**で重なり順に描く。live と書き出しは同じ描画で、書き出しでは texture の中身だけを記録した絵に差し替える。
- **popup**: 本体の窓の外へは出せないので、内側へ寄せる。倍率はエディタと同じ。popup pass ではなく base に描く (映像の重ね絵の下)。X 窓を動かすのは 1 か所だけ:
  本体だけのときは本体、窓にも出しているときは窓の側。例外は fcitx5 の変換の窓で、打つたびに元の位置へ戻るので wl-shell が置き直す。
- **送り**: どちらも待たない。相手が読まずに溜まったら、1 通だけ落とすと状態が食い違う (返却・離した・閉じた) ので、口ごと切って
  繋ぎ直す。
- エディタからトラックや外へのドラッグは最後に作る (それまでは別の窓で使う)。作るまで、入力元が本体の間は `PtrFocus::Handoff` に入らない。

### 5.6 エディタの絵の書き出し

- エディタが映る区間とその 0.5 秒前からだけ、音の段を実時間以下に抑える (残りの区間は待たせない)。撮るスレッド
  (`daw_gui/src/editor_reel.rs`) がコマごとに「コマの時刻まで音を進めさせる → 着くのを待つ →
  プラグインの画面が追いつくのを待つ (`CatchUp`: plugin-main が値を渡して描かせ、wl-shell が溜まった絵を X server に出させ、本体へ送り終えたら返事をする。保証の範囲は `ToGui::CaughtUp`) → 前のコマから 1 コマぶんの実時間を
  空ける (追いついた後も半コマは空ける) → その時点で最後に届いた絵を採る」を繰り返す。絵が変わったかは、届くたびに増える番号で見て、変わったコマだけを残す。
  画面が 5 秒応えなければ、以後は確かめずに撮る。10 秒待っても絵が来ないエディタは映さずに進み、完了の知らせに名前を出す。
- 音との口は共有メモリの `ProjectTelemetry::{export_limit, export_reached}` (WAV の頭からの秒)。待つのは
  `render_loop` の buffer の境目 (RT ではないスレッド、`WavExportKind::Video` の `paced`)。可視化の先行書き出し (`VideoLead`) では待たず、撮らない。
- 絵は PNG (値を変えない) にして一時フォルダへ書く。書くスレッドが遅れたら、撮るスレッドごと音が待つ。書けなければ理由を出して中止する。
  一時フォルダは書き出しごとに 1 つで、終われば丸ごと消し、生きていない pid の残りは次の書き出しの前に消す。
- 画面の段は、コマの番号から絵を引き (`ReelPlayer`)、`editor_panels` をそれだけに差し替えて組む。メニュー (popup) は撮らない。
- 映るエディタは、カメラ ON と書き出しの間だけ窓を出さずに開いておく (`handler/shot_editors.rs`)。要らなくなれば閉じる。
- VST3 の controller へは、オートメーション後の値 (変調前) とプラグインの出力値を返す (`daw_plugin_host/src/vst3_controller_feed.rs`)。
- buffer の途中では割らない (音が変わる)。1 buffer は 1024 サンプル (48kHz で 21.3ms) なので、60fps では動きが不均一になりうる。
  目立てば、エディタを撮る書き出しだけ小さい固定長で走らせる案を、音の差を測ったうえで比べる。

### 5.7 先に動かして確かめること

1. **[合格 2026-12-25]** Xwayland が NVIDIA (RTX 3070 / 620.85.02) で作った dmabuf を別プロセスの wgpu device に import し、自前の texture へコピーして
   正しい絵が出るか。私設の sway headless + 実 GPU で試した。
   - Surge XT (CLAP): 表示された画面と 831,600 px すべて一致。glxgears (OpenGL): 約 60fps の間、import の失敗 0。
   - 毎コマ全面の色を変える窓 (1000x700 と 2000x1400、約 6 秒ずつ): 乱れたコマ 0。
   - 1 コマの負荷 (中央値): 記録と submit の CPU が約 0.06ms、GPU の完了待ちが 0.16〜0.34ms。import は buffer ごとに 1 回で 1〜5ms (最大 7.6ms)。
   - Xwayland が選んだ圧縮つきの modifier (`0x300000000e08014`) は import できる一覧に無く、検証レイヤーが指摘した。feedback を絞ると
     `0x300000000606014` になり、指摘は 0 件。
   - 試していない: 本体の描画と同時の負荷、長時間、buffer を返す前に溜まる場合 (試作は commit ごとに ACK を待った)、NVIDIA 以外。
2. **[合格 2026-12-26]** 同じ buffer を窓と本体で使い、窓 → 本体 → 隠す → 窓 と替えても、プラグインの窓が壊れないか。
   shm (`editor_shell/tests/wayland.rs`) と実 GPU の dmabuf (`daw_gui/tests/wayland/editor_in_main.rs` を `DAW01_WL_RENDERER=gles2` で。x42 fil4 と
   Surge XT) で、2 往復して絵が出た。GPU の作り直しは試していない。
3. **[合格 2026-12-26]** 書き出しの Offline モードで絵が止まるプラグインがあるか。Surge XT (CLAP / VST3)・LSP の spectrum analyzer・
   x42 fil4・VCV Rack 2 では止まらなかった。止まるものが見つかったら、音と絵のどちらを優先するかをユーザーに聞く。
4. 負荷: エディタ 1 個と 4 個で、本体が 60fps を保つ / 音切れが別の窓のときより増えない / 操作から絵までの遅れの差が 1〜2 コマ以内。
   4 個のうち 3 個を隠した場合も測り、隠したエディタの合成の間隔を延ばせるかを決める。
   **[合格 2026-12-26]** 私設の sway + RTX 3070、1920x1080、再生中、Surge XT。1 個 / 4 個とも本体は 58〜60fps、絵の更新は別の窓のときと
   同じ頻度 (1 個 38→38、4 個 34→33 コマ/秒)、xrun はどちらも 0、絵が届いてから描き終わるまでは中央値 9ms・p99 17ms (1 コマ以内)。
   試していない: 4 個が同時に動き続ける場合 (Surge XT も LSP も、動かすのは focus のある 1 個だけだった)、音の重い曲。

### 5.8 段階

各段階は動く状態で commit する。

- **P8** 使い捨ての試作 (§5.7)
- **P9** ショットのデータと適用、書き出し (アレンジ・段・インスペクタ・マスターパネル。script から置く)
  (2026-12-25 実装。`common/src/model/{camera,camera_ops}.rs`、`daw_gui/src/{state,handler,script}/camera.rs`、`view/runner/screen_export.rs`、検査は `daw_gui/tests/wayland/screen_export_camera.rs`)
- **P10** カメラ ON/OFF、帯の UI、ショートカット、残りの見た目の状態
  (2026-12-25 実装。ショットが書き換える項目は `ScreenLook` / `SidePanels` の 2 つにまとめ、退避は clone、保存は base を選ぶだけ。
  `daw_gui/src/handler/{camera,camera_look}.rs`、`widgets/arrangement/run/camera_lane.rs`、検査は `daw_gui/tests/ui/camera_lane_widget.rs` と
  `tests/scripts/camera_live.js`)
- **P11** 書き出し中の live 表示
  (2026-12-26 実装。記録は `common/src/live_sidecar.rs` (WAV の隣の `.live`)、書く側は `daw_audio/src/export_live.rs`、再生する側は
  `daw_gui/src/live_replay.rs`、表示値は `state/live_readouts.rs` の 1 つの構造体で、`view/runner/screen_export.rs` が手元の値と丸ごと入れ替える。
  位置: 音を測った値は、測った場所までの経路の遅延を引いて、その音が WAV に載る位置 (`export_taps::TapLatency`。可視化の `.vis` も
  同じ)。ボイス・セル・変調は曲の位置。変調の値も記録から出す。手元の録音の帯 (Sampler / MIDI Capture) は始めたときのまま映す。
  EQ の音は 16 bit に落として、映りうる EQ のぶんだけ録る。ピークの保持などの時計は `FrameInput::now` で渡す。
  検査は `daw_gui/tests/wayland/screen_export_camera.rs` の `meters_move_with_the_exported_sound`)
- **P12** 本体の中のエディタ: 絵 (§5.7 の 2 と 4 をここで合格させる) → click / drag / wheel / キー → popup → カーソルと無限ドラッグ → 拡大縮小とリサイズ → 窓との行き来
  (2026-12-26 実装。口は crate `editor_wire`、wl-shell 側は `editor_shell/src/mirror.rs`、daw_gui 側は `src/editor_link.rs` (受信) /
  `view/device_windows.rs` (枠・絵・角) / `view/editor_input.rs` (pointer とキーの行き先) / `view/runner/editor_panels.rs` (窓の側)。検査は
  `daw_gui/tests/wayland/editor_in_main.rs` と `editor_shell/tests/wayland.rs`。角の掴み所は、プラグイン自身の角を隠さないよう枠の外側に置く。
  メニューは、エディタの外を押すか本体の窓が前面でなくなると閉じる。エディタの外へのドラッグ (プラグイン → トラック) はまだ無い)
- **P13** エディタの絵の書き出しと、ショットへの組み込み
  (2026-12-26 実装。検査は `daw_gui/tests/wayland/screen_export_editor.rs`: 値の跳ぶオートメーションで、音と絵のずれを測る)

自動の検証: P9 は私設の compositor の中で 2 ショットの短い書き出しを行い、カットの前後のコマの画素を比べる。P11 はそのテストに、指定したコマの
メーターの高さと、2 回書き出して同じ値になることを足す。P13 は値の跳ぶオートメーションをエディタごと撮り、ずれを測る。dmabuf は `wl_headless.sh` で
renderer を選べるようにして実 GPU で回す (`plan_wayland_native.md` §15 の GPU profile)。

### 5.9 仮決め (触ってから直す)

- `C` = 現在時刻に置く (同じ時刻にあれば置き換え。帯の選択は見ない)、`Shift+C` = カメラ ON/OFF、`Alt+C` = 帯の表示。選んだショットを今の
  画面で更新するのは帯の右クリック。仮想鍵盤が `C` と `Shift+C` を取るので、`F9` / `F10` を別名にする。エディタから転送するのは
  `F9` / `F10` だけ (`C` を転送すると、プラグインの文字欄で c が打てなくなる)。
- カメラ ON の間は、ショットの切り替わりで実際の選択も変わる (見えている物と編集対象を揃える)。OFF で戻る。
- 選択のハイライトは映す。プロジェクトのタブ帯は映さない。CPU 等の負荷の表示は、書き出しでは消す。
- エディタの枠 (タイトルバー) は常に見せ、書き出しにも映す。

## 6. DAW の画面にかける映像効果 (P14、2026-12-26 確定・実装)

| 項目 | 決定 |
|---|---|
| かける範囲 | DAW の画面だけ (本体の中のプラグインエディタを含む)。重ねた映像トラックの絵にはかけない |
| 置き場所 | マスターのチェーン。マスターの映像効果は常に画面にかかる。重ねた映像の全体にかけたいときは、映像トラックをまとめたグループトラックに挿す |
| 画面ごとの書き出し | 常にかかる |
| 映像だけの書き出し・Video Preview 窓 | かからない |
| 手元の画面 | 既定 OFF。`Ctrl+Shift+F12` (View →「画面の映像効果を手元でも表示」) で ON。session-only |
| ON の間の操作 | クリックの位置は元の画面のまま (歪みやミラーでは、見える位置とずれる)。メニュー等の popup にはかけない |

- マスターの映像効果は、以前は重ねた映像の全体にかかっていた。migration はしない (その曲では、かかる先が画面に変わる)。
- オートメーション・変調・並べ替え・コピーは、チェーンの映像効果と同じものがそのまま効く。
- 残像 (Echo Trails) は手元では再生中だけ。停止中とカウントイン中は曲の時間が進まず減衰しないので、かけない。
- 解決は `video_fx::resolve_master_effects`。Transform と可視化は shader ではないので外れる。
- 描画は `view/runner/screen_fx.rs` の `ScreenFx` 1 本を窓と書き出しが 1 つずつ持つ: UI の `Scene` を 1 枚に合成 → 効果 →
  1 枚で置き換え、その上に映像トラックの絵を重ねる。書き出しの値は `VideoLayers::screen_effects` が sidecar から引く。
- 検査は `daw_gui/tests/wayland/screen_fx.rs` (`make test-wayland`)。
