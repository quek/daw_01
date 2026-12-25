# DAW の画面そのものを MV にする

2026-12-21 にユーザーと確定した方針。映像トラックの合成結果 (立ち絵・画像・字幕・動画・映像効果) を
DAW 本体の画面に透過で重ね、その画面をオフラインで書き出して MV にする。Reaper 風の動画編集で MV を
作る代わりに、DAW を操作している画面ごと見せる。

## 1. 確定した見せ方

| 項目 | 決定 |
|---|---|
| 書き出し | オフライン。プロジェクトの fps で DAW 画面を 1 コマずつ描いてエンコードする。実時間の画面録画は OBS で足りるので作らない |
| 画面の状態 | 最初は書き出しを始めた時点の画面で固定する (再生ヘッドとスクロールの追従だけ動く)。後で「カメラ」レーン (§5) へ広げる |
| 重ねるもの | 今の映像トラックをそのまま使う (Transform・opacity・オートメーション)。DAW 画面がキャンバス。Video Preview 窓は残す |
| 解像度 | 書き出しではプロジェクトの解像度で DAW 画面を描き直し、UI はその大きさに並び直す。編集中は「書き出しと同じ大きさで表示」に切り替えられる |
| 編集中の操作 | 重ねた絵へのクリックは素通しにする。ショートカットで「配置編集モード」に入ると枠とハンドルが出てドラッグで直せる。表示の出し入れもショートカット |
| 可視化 | ソノグラム・波形 (流れる表示) とスペクトラム・オシロ (その瞬間の表示)。映像トラックに置ける新しいクリップの種類。映す音は可視化ごとにトラックかマスター (エフェクトとフェーダーの後) |
| 歌詞 | 漢字の歌詞が正本。ノートのかな歌詞はそこから流し込む。字幕はフレーズ 1 行のカラオケ風 |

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
- 書き出し: 音声の freewheel が同じ `ScopeTap` の書き先を `export_vis::VisRecorder` に差し、WAV と同じ窓で
  記録して `.vis` sidecar (`common::vis_sidecar`) を WAV の隣に書く。動画の後段は `VisExport` が出力
  フレームの時刻で sidecar を引き、live と同じ `VisRenderer` で描く。
- 書き出しの先頭でも絵は続きから始まる: 可視化が遡る分だけ範囲の直前を先に書き出し、その記録を継ぎ足す (`visualizer_lead_range`)。

### P5 — 漢字の歌詞 (モデル) (2026-12-22 実装)

- `MidiContent.lyric_text` (本文、表示の正本) と `lyric_readings` (ルビの無い漢字の並び → ひらがな。
  VOICEVOX から取った値を保存し、engine が無くても対応を引ける)。規則は `common::lyric_text`:
  1 行 = 1 フレーズ、かなは 1 モーラ (拗音込み)、漢字の並びは直後のルビ `明日(あした)` / `（）` か表の読み、
  `ー` はメリスマ、空白・句読点はノートを取らない。
- 読みは `voicevox_client::query_reading` (`/audio_query` の既定 talk 声、talk query と同じディスクキャッシュ)。
  送り仮名で読みが変わるので直後のかなも付けて聞き、返った読みの末尾から外す (`ReadingQuery`)。
- 対応は前から 1 モーラ = 1 ノート (時刻順、同時刻は高い音が先)。読みの分からない漢字に当たったらそこで
  止め (`Alignment::unresolved`)、先を割り当てない。余ったノート / モーラは `extra_notes` / `extra_morae`。
- 流し込みは本文を置いたとき (`LyricEvent::SetClipText`) と読みが届いたとき (`ReadingsLoaded`)。ノートを
  足し引きしただけでは流し直さない (本文の不一致は P6 のパネルが印で見せる)。
- 書き戻し: ノートのかなを直したら (`SetNoteLyrics`)、かなのかたまりは本文のかなを、漢字の読みの一部は
  ルビを書き換える (ルビが無ければ今の読みで付ける)。`write_back_all`。
- script: `daw.appSetClipLyricText(trackId, clipId, text)` / `daw.appClipLyricsJson(trackId, clipId)`。

### P6 — 歌詞シートのパネルとピアノロール (2026-12-22 実装)

- エディタの段に「歌詞」タブ (`EditorTab::Lyrics`、`view::lyric_sheet_tab`)。歌声トラックを dropdown で選び
  (選ぶとトラックの選択が移る。既定はカーソルのトラック、歌声でなければ最初の歌声トラック)、クリップを曲順に
  中身ごと 1 回 (リンクは「リンク ×n」) 並べる。
- 入力欄は本文の 1 行 = 1 欄 (daw-ui の text_input は 1 行なので、1 行 = 1 フレーズの書式にそのまま合わせた)。
  Enter / 外クリックで確定、空にして確定するとその行を消す、末尾の空欄に書くと行を足す。
- 合わない印: 見出しに「ノートが n 足りません / 余っています」「読みの分からない漢字があります」(赤)、行の右に
  流れるかな (ノートの無いモーラは `[は]`、読み待ちは「読み待ち: 漢字」、赤)。波線ではなく文字色と括弧で出す。
- ピアノロール: 本文のあるクリップは、漢字のかたまりの読みを受けた最初〜最後のノートの上に「漢字(読み)」を
  添える (`widgets/piano_roll/kanji.rs`、ノートの中のかなは今までどおり)。
- 未対応: 入力欄のカーソル行のノートを PR / アレンジャーで光らせる (後回し)。

### P7 — 歌詞の字幕 (2026-12-22 実装)

- 新しいクリップ種は作らず、**字幕 (Text クリップ) の出どころ**を選ぶ: `TextEvent.lyric_track: Option<u32>`。
  インスペクタの字幕の帯「歌詞」で「(本文)」か歌声トラックを選ぶ。見た目 (フォント・位置・塗り・縁・影・
  フェード・自動化) は字幕のものをそのまま使う。歌詞の字幕は読み上げない (`TextEvent::starts_reading`)。
- 出す行 (`common::lyric_karaoke::karaoke_at`): 歌声トラックでいま鳴っているクリップ (`RowTimeline::track_scan`、
  ランチャーの行も同じ) の本文から、歌い出しの 1 拍前 (`LEAD_BEATS`) に来た最後の行。歌い終えて 1 拍
  (`HOLD_BEATS`) で消す。前の行をまだ歌っている間は次の行に替えない (続けて歌うフレーズ)。クリップの端でも
  前後のクリップを見て先に出し・少し残す。ルビと `ー` は出さない。
- wipe: かたまり (かな 1 字 / 漢字の並び) ごとに、受けたノートの最初の頭〜最後の終わりで線形に塗る。
  `ー` のノートは直前のかたまりの区間を伸ばす。歌った所 = 塗り色、まだの所 = 塗り色を暗くした色 (×0.45)。
- 描画: daw-ui renderer の `GlyphArea.highlight` (先頭 n 文字 = 小数可 を別の色)。renderer が実 glyph の位置で
  境目を測り、clip で 2 枚 (塗った側 / 残り) に割ってから plain / effect (縁・影) の各 path に流す
  (`pipelines::prepare_text_effects`)。回転した字幕では境目が回転前の縦線になる。
- 本文と歌詞の同期: ノートを割ると片の数だけ本文に `ー` を足す (`lyric_text::insert_melismas`)。ノートの
  かなを直したときに本文へ書き戻すのは 1 モーラで変わったときだけ。Glue は本文を曲順に行で続ける。
  ノートの追加・削除・移動では本文を直さない (対応のずれは歌詞タブが赤で示す。流し込みは本文の編集時)。

## 5. 後回し

- カメラ レーン: 開くパネル・スクロール・ズームを時刻つきで置く。
