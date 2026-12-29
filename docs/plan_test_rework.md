# テストの見直し: まとめ方と、消した・まとめたもの

対象は `daw_gui` のテスト (見直し前の main 0eac7ebf で 2057 件、93 本のプログラム)。
2 節の候補 92 項目は、ユーザーが全部承認し (2026-12-29)、全部実施した。
行番号は 0eac7ebf のもの。ファイルの場所は、まとめた後の新しい場所で書いている。

## 0. 結果

| | 見直し前 | 見直し後 |
|---|---|---|
| テストのプログラム | 93 本 | 7 本 |
| その大きさの合計 | 18.14 GB | 1.34 GB |
| `src/lib.rs` を変えた後の、全テストのビルド | 17.4 秒 | 7.1 秒 |
| テストのファイルを 1 つ変えた後のビルド | 測っていない | 1.6 秒 |

件数は、作業中に main で増えた分をそろえて、消す直前の main (2c1a3455) と比べる。

| | 件数 |
|---|---|
| daw_gui、main 2c1a3455 | 2099 |
| 消した・まとめて無くなった | -120 |
| 新しく足した (`a_clip_with_lyrics_can_be_named_and_renamed`、`fold_arrangement_clip_hash_changes_on_each_clip_field`) | +2 |
| daw_gui、見直し後 | 1981 |

ほかに daw-ui-core へ 2 件足した (`compute_reorder_target_index_cases`、`apply_reorder_cases`。並べ替えの計算の持ち主がそちらなので移した)。
名前を変えて直したものが 2 件ある (`square_image_…` → `narrower_image_in_16_9_preview_pillarbox`、`validate_rejects_all_black` → `validate_rejects_mostly_black`)。

消してよいことの確かめ方は、項目で違う。

- **製品を壊して、残る側が落ちるのを見たもの**: B の全部 (60〜73) と、1、2、6、7、13、14、17、18、20〜24、27、43、49、50、55、59。
  消す側しか捕まえない壊し方が見つかったものは、残る側に確認を足し、もう一度壊して落ちるのを見た。
- **読んで確かめたもの**: ほかの全部。別々の目で 2 回読んだ。

## 1. まとめ方 (件数は変わらない)

93 本のプログラムを 7 本にする (下の 5 本と、`src/lib.rs`・`src/main.rs` の単体テストの 2 本)。

| プログラム | 入れるもの | 件数 | DAW を起動するか |
|---|---|---|---|
| `app_state` | 状態と操作だけを見るもの (描かない) | 601 | しない |
| `ui` | 画面を組んで、描画とポインタの操作を見るもの | 421 (うち目視用 1) | しない |
| `launch` | DAW 本体を起動して見るもの | 32 (うち実物の機器 1) | する |
| `real` | 実物のプラグイン・Launchpad が要るもの | 5 (うち手で回すもの 4) | する |
| `wayland` | 窓を出すもの (`make test-wayland` だけが回す) | 15 | する |

どのファイルがどこへ入るかは、最後の表。
新しいプログラムを足すと `make arch-lint` が止める。

## 2. 消す・まとめる候補

92 項目、117 件。C でまとめ先を新しいテストにした 3 件を足すと、0 節の 120 件になる。
「確かめ方」は、候補を出したときに読んで書いたもの。

| 区分 | 項目 | 減る件数 |
|---|---|---|
| A. 同じことを見ているテストが別にある | 59 | 67 |
| B. 足りない確認を残る側へ足してから消す | 14 | 14 |
| C. 1 件にまとめる (確認は減らさない) | 9 | 20 |
| D. 自明 (捕まえられる不具合が無い) | 10 | 16 |

### A. 同じことを見ているテストが別にあるので消す

**1.** `portrait_image_in_16_9_preview_pillarbox`  
場所: `daw_gui/src/app_tests.rs:524`  
理由: 縦長の画像を 16:9 に収める。正方形のテストと同じ分岐 (画像の方が縦長 → 縦いっぱい) で、x / y / w / h の 4 つの確かめ方も同じ。正方形の方を残すのは、縦横比が 1:1 と 16:9 の間に入る例がほかに無いため (分岐を「1.0 以上」に間違える不具合を捕まえる)。  
代わりに見ているもの: daw_gui/src/app_tests.rs:514::square_image_in_16_9_preview_pillarbox  
確かめ方: 縦長の側の幅の式か、中央寄せの x を壊すと、残る側の w か x の assert が落ちる。分岐を image_aspect >= 1.0 に間違えても落ちる

**2.** `envelope_roundtrip_devices`  
場所: `daw_gui/src/clipboard.rs:880`  
理由: device の封筒の JSON 往復 (r.md #71 の機能のテスト)。実際に device をコピーした JSON を読み戻して貼るテストが、中の値 (param_values) まで見ている。このテストだけの state の base64 は PluginInstance の serde の設定で、曲のファイルの保存と読み込みで同じものを見ている。  
代わりに見ているもの: daw_gui/src/handler/param_value.rs:366::copying_a_builtin_synth_carries_its_values (封筒の往復と貼り付け)、daw_gui/tests/app_state/plugin_dirty.rs:209::保存して終了は_取り直した_state_を書いて終わる (state の JSON 往復)  
確かめ方: Devices が読めなくなると、param_value.rs:393 の expect("読める") か :394 の panic!("device") が落ちる。state の base64 の書き方か読み方を壊すと、plugin_dirty.rs:225 の assert_eq!(state.as_deref(), Some(&[2u8][..])) が落ちる。

**3.** `matches_abbreviation_across_words`  
場所: `daw_gui/src/fuzzy.rs:40`  
理由: ("MTurboReverb", "murv") が当たることだけを見る。すぐ下の表のテストの 1 行目が、同じ関数・同じ引数・同じ期待値。  
代わりに見ているもの: daw_gui/src/fuzzy.rs:47::parametric_cases  
確かめ方: subsequence_match を「連続した一致だけ」に変えると、parametric_cases の assert_eq が 1 行目 (murv → true) で落ちる。

**4.** `full_scale_sine_reads_zero_db_at_its_band`  
場所: `daw_gui/src/master_meter/spectrum.rs:440`  
理由: 0 dBFS の 1 kHz が 0 dB を指すことを、既定の FFT 長だけで見る。calibration_holds_across_fft_sizes が同じ手順を全部の FFT 長で見ている。違いは許容幅だけ (0.15 と 0.2 dB)。既定の長さでの 0.15 dB の精度は、すぐ下の -20 dBFS のテストが見ている。  
代わりに見ているもの: daw_gui/src/master_meter/spectrum.rs:493::calibration_holds_across_fft_sizes、同 :454::amplitude_scales_the_reading_one_for_one  
確かめ方: 窓の振幅の補正を忘れると、calibration_holds_across_fft_sizes の (db - 0.0).abs() < 0.2 が落ちる。0.15〜0.2 dB だけのずれでも、amplitude_scales… の (db + 20).abs() < 0.15 が落ちる (dB のずれは振幅に依らない)。

**5.** `beat_to_tick_uses_ppq`  
場所: `daw_gui/src/midi_export.rs:457`  
理由: 拍 × PPQ の掛け算を 0 / 1 / 4 拍で突き合わせるだけ。1 音を書き出して読み直すテストが、拍 0 の delta 0 と、1 拍後の NoteOff の delta = PPQ を見ている。  
代わりに見ているもの: daw_gui/src/midi_export.rs:376::single_midi_track_one_note_roundtrip  
確かめ方: beat_to_tick の係数を PPQ 以外にすると、残る側の assert_eq!(off.delta.as_int(), u32::from(PPQ)) が落ちる。

**6.** `ノートを持たない歌詞トラックの歌詞も紐付く`  
場所: `daw_gui/src/midi_import.rs:1217`  
理由: メロディと Words トラックが分かれた .kar で、歌詞がメロディに付くことを見る。別のテストが、同じ Words トラック (同じヘッダ行と do / re) と同じメロディにドラムを足した構成で、メロディの歌詞が do re になることまで見ている。違いは、付け先の候補が 1 つか 2 つかだけ。  
代わりに見ているもの: daw_gui/src/midi_import.rs:1328::歌詞専用トラックの歌詞はドラムでなくメロディに回る  
確かめ方: attach_lyrics の、ノートの無いトラックの歌詞を他へ回す処理を消すと、残る側の assert_eq!((melody.lyric_text, drums.lyric_text), ("do re", "")) が、空になって落ちる。

**7.** `save_load_roundtrip`  
場所: `daw_gui/src/recent.rs:120`  
理由: RecentFiles を JSON で書いて読むだけ (中身は serde の derive)。保存の操作から recent.json を書き、recent::load で読み直して比べるテストが別にある。2 件の並びは Vec の derive の往復で、並び自体は push のテストが見ている。  
代わりに見ているもの: daw_gui/tests/app_state/recent_persistence.rs:69::save_persists_recent_into_injected_dir  
確かめ方: save が何も書かない、または load が別の欄を読むように壊すと、残る側の assert_eq!(recent.paths, vec![proj_path]) が落ちる。

**8.** `give_up_だけが強制終了扱いになる`  
場所: `daw_gui/src/shutdown.rs:192`  
理由: give_up で終わりかつ強制、finish で強制でないことを、フラグだけで見る。AppData の終了の流れのテストが、実際に give_up を呼ぶ経路 (handler/shutdown.rs:213) と普通に終わる経路の両方で同じことを確かめている。  
代わりに見ているもの: daw_gui/tests/app_state/shutdown_sequence.rs:212::動画の書き出しが閉じ終わるまで期限つきで終了を待つ、同 :195::終了待ちは監視対象が無ければ即完了する  
確かめ方: give_up で forced を立て忘れると、前者の最後の assert (is_finished() && forced()) が落ちる。finish でも forced を立ててしまうと、前者の「普段どおりに終わる」と後者の !forced() が落ちる。

**9.** `active_text_applies_linear_fade_in`  
場所: `daw_gui/src/text_compose.rs:369`  
理由: 字幕の fade in の真ん中で不透明度が 0.5 になることを見る。ランチャーのセルのテストが、同じ関数の同じ 1 行 (129 行の opacity × window_fade().gain_at(local)) を通し、fade の途中 0.5 と fade の後 1.0 の両方を見ている。  
代わりに見ているもの: daw_gui/src/text_compose.rs:460::ランチャー主導の行はセルの字幕を位相で出す  
確かめ方: 129 行から fade の掛け算を外すと、残る側の拍 5 の assert_eq (期待は ("セル", 0.5)) が 1.0 になって落ちる。

**10.** `bgra_to_rgba_handles_pure_colors`  
場所: `daw_gui/src/video_playback.rs:679`  
理由: 青・赤・緑の 1 画素を変換する。すぐ上のテストが同じ 1 画素 (4 byte、scalar の経路) を、B / G / R / A が全部違う値で見ているので、入れ替わりと alpha の固定はそこで全部分かる。  
代わりに見ているもの: daw_gui/src/video_playback.rs:671::bgra_to_rgba_swaps_channels_and_pins_alpha  
確かめ方: R と B の入れ替えを忘れる、または alpha を元の値のままにすると、残る側の assert_eq!(rgba, [30, 20, 10, 255]) が落ちる。

**11.** `bgra_to_rgba_4_pixel_block_matches_scalar`  
場所: `daw_gui/src/video_playback.rs:692`  
理由: 16 byte (SIMD 1 回分) の結果を固定値と比べる。1024 byte で SIMD と scalar が一致するテストと、scalar の結果が正しいテストの 2 つで、SIMD の結果の正しさは決まる。  
代わりに見ているもの: daw_gui/src/video_playback.rs:719::bgra_to_rgba_scalar_path_matches_simd_path_random、同 :671::bgra_to_rgba_swaps_channels_and_pins_alpha  
確かめ方: SIMD の shuffle の並びを間違えると、:719 の assert_eq!(simd_out, scalar_out) が落ちる。SIMD と scalar の両方を同じように間違えると、:671 の assert_eq が落ちる。

**12.** `view::launcher_bridge::tests::グループ行へのファイル_dropは新トラックを作らない`  
場所: `daw_gui/src/view/launcher_bridge.rs:490`  
理由: cell_drop_target がグループ行で None を返すことだけを見る。結合側が、実際に描いた帯のグループ行へ WAV を落とし、トラック・クリップ・セルのどれも増えないことを見ていて、同じ分岐を通る。  
代わりに見ているもの: daw_gui/tests/ui/import_drop_launcher.rs:255::グループ行へのdropは何も置かない  
確かめ方: 行の解決をセルの矩形で行う形に戻す (グループ行が「行なし」扱いになる) と、新トラックが生えて placement() == (2,0,0) の assert_eq が落ちる。

**13.** `view::launcher_bridge::tests::行の無い余白へのファイル_dropは新トラックになる`  
場所: `daw_gui/src/view/launcher_bridge.rs:525`  
理由: 余白で NewTrack{Bottom, scene_index} を返すことだけを見る。結合側の 2 件が、一番下に新トラックができてセルに入ること (1 列目) と、落とした列のシーンに入ること (2 列目) を見ている。  
代わりに見ているもの: daw_gui/tests/ui/import_drop_launcher.rs:179::帯の行より下の余白へのdropは新トラックのセルになる、同 :194::ランチャーのみレイアウトでも余白へのdropは新トラックのセルになる  
確かめ方: 余白で None を返す、または scene_index を None にすると placement() == (3,0,1) が落ちる。slot を Bottom 以外にすると :179 の tracks.last() のセル数の assert が、列の計算を壊すと :194 の scene_index == Some(1) が落ちる。

**14.** `view::launcher_bridge::tests::通常トラック行へのファイル_dropはその行のセルになる`  
場所: `daw_gui/src/view/launcher_bridge.rs:497`  
理由: y=30 で LauncherCell{11,0} になることを見る。すぐ下のテストの 2 つ目の assert が、同じ準備・同じ行の y=26 で同じ値を見ている。  
代わりに見ているもの: daw_gui/src/view/launcher_bridge.rs:508::行の境目に落とすとその位置に新トラックになる  
確かめ方: 通常の行で NewTrack や None を返すように壊すと、:508 の 2 つ目の assert_eq (y=26 → LauncherCell{track_id:11, scene_index:0}) が落ちる。

**15.** `view::snap::tests::bars_choice_round_trip`、`view::snap::tests::adaptive_at_idx_16`  
場所: `daw_gui/src/view/snap.rs:244 と :254` (減る数 2)  
理由: どちらも一部の番号だけの往復や値を見る。choice_round_trip が全番号の往復を見ていて、16 が Adaptive、17 以降が小節という並びは widen_crosses_through_adaptive_to_bars が見ている。  
代わりに見ているもの: daw_gui/src/view/snap.rs:235::choice_round_trip、同 :196::widen_crosses_through_adaptive_to_bars  
確かめ方: mode_to_choice の小節の番号を 1 つずらすと :235 の assert_eq が落ちる。両方の表で 16 と 17 を入れ替えると :235 は通るが、:196 の widen_choice(0) == 16 が落ちる。

**16.** `parse_talk_phonemes_ignores_response_pre_phoneme_length`  
場所: `daw_gui/src/voicevox_client.rs:321`  
理由: r.md #39 の回帰 (応答の prePhonemeLength = 0.1 を信じて先頭に pau を置く)。上のテストも応答の prePhonemeLength が 0.1 で、音素の列全体が k から始まることを見ている。このテストは speed を 3 通り回すが、応答の値を使う不具合なら speed 1.0 でも出る。  
代わりに見ているもの: daw_gui/src/voicevox_client.rs:296::parse_talk_phonemes_expands_moras_with_pauses  
確かめ方: pre_frames を応答の prePhonemeLength から作るように戻すと、残る側の assert_eq!(syms, ["k","o","pau","N","pau"]) が、先頭に pau が増えて落ちる。

**17.** `widgets::arrangement::tests::clip_hit_returns_resize_left_at_left_edge`、`widgets::arrangement::tests::clip_hit_returns_resize_right_at_right_edge`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:349 と :362` (減る数 2)  
理由: クリップの内側の左端・右端で ResizeLeft / ResizeRight が返ることを見る。隣り合う 2 クリップのテストが、内側の右端 (x=159) と内側の左端 (x=161) を、どちらのクリップを掴むかまで含めて見ている。  
代わりに見ているもの: daw_gui/src/widgets/arrangement/tests.rs:460::clip_hit_adjacent_clips_inside_clip_owns_shared_handle  
確かめ方: 内側の端の分岐を消す (内側は全部 Move) と、残る側の x=159 の ResizeRight と x=161 の ResizeLeft の assert が落ちる。

**18.** `widgets::arrangement::tests::visible_track_row_tops_with_no_lanes_matches_legacy_layout`、`widgets::arrangement::tests::visible_track_row_tops_collapsed_lane_does_not_extend_height`、`widgets::arrangement::tests::visible_track_row_tops_invisible_lane_does_not_extend_height`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:198, :235, :258` (減る数 3)  
理由: レーン無し・畳んだレーン・見えないレーンが高さに入らないことを 1 件ずつ見る。残る :285 が、見えないレーン・畳んだトラック・行高の上書きを混ぜた構成で行の一覧を全部固定し、その下端と tops の最後が等しいことも見る。:209 は展開したレーンの後ろの、レーンの無い行の位置を固定値で見る。  
代わりに見ているもの: daw_gui/src/widgets/arrangement/tests.rs:285::arrangement_row_layout_lists_track_and_expanded_lane_rows、同 :209::visible_track_row_tops_with_expanded_lane_grows_track_height  
確かめ方: visible_automation_lanes の collapsed か visible の条件を外すと、:285 の行の一覧の assert_eq が落ちる。automation_lanes_total_h だけが条件を無視するように壊すと、:285 の最後の assert_eq (下端 == tops.last()) が落ちる。レーン無しの行の高さを壊すと :209 の [0,92,124] が落ちる。

**19.** `widgets::arrangement::tests::fold_arrangement_clip_hash_stable_for_unchanged_data`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:1411`  
理由: 同じ slice を 2 回 fold して同じ値になることを見る。純関数なのでほぼ自明で、別に作った (名前の Arc は共有する) 2 つのデータの hash が等しいことを、残る側が見ている。  
代わりに見ているもの: daw_gui/src/widgets/arrangement/tests.rs:1254::fold_arrangement_clip_hash_ignores_in_active_group  
確かめ方: 呼ぶたびに変わる値 (Vec のアドレスなど) を hash に混ぜると、残る側の assert_eq が落ちる。

**20.** `widgets::piano_roll::tests::default_black_row_is_darker_than_white_row`  
場所: `daw_gui/src/widgets/piano_roll/mod.rs:1196`  
理由: 既定のテーマ 1 つで黒鍵の行が白鍵の行より暗いことを見る。すぐ下のテストが、既定の dark を含む組み込みテーマ 4 つ全部で同じ assert をしている (BUILTIN_THEMES は theme.rs:172)。  
代わりに見ているもの: daw_gui/src/widgets/piano_roll/mod.rs:1214::row_shading_and_label_polarity_hold_in_every_builtin_theme  
確かめ方: black_row_overlay を白寄りの色にすると、:1214 の行の明暗の assert が dark の回で落ちる。

**21.** `widgets::piano_roll::tests::note_hit_returns_move_in_center`  
場所: `daw_gui/src/widgets/piano_roll/mod.rs:1278`  
理由: 同じノート・同じ点 (200,102) で Move が返ることを見る。後のテストの最初の assert が同じ点で (key(0), Move) を見ている。  
代わりに見ているもの: daw_gui/src/widgets/piano_roll/mod.rs:1296::note_hit_prefers_a_sounding_note_over_a_hidden_one  
確かめ方: note_zone_at の中央の分岐を ResizeRight などに変えると、残る側の最初の assert_eq (Some((key(0), Move))) が落ちる。

**22.** `widgets::piano_roll::tests::note_hit_returns_resize_left_at_left_edge`、`widgets::piano_roll::tests::note_hit_returns_resize_right_at_right_edge`  
場所: `daw_gui/src/widgets/piano_roll/mod.rs:1305 と :1312` (減る数 2)  
理由: ノートの内側の左端・右端で ResizeLeft / ResizeRight が返ることを見る。隣り合う 2 ノートのテストが、内側の右端 (x=249) と内側の左端 (x=251) を、どちらのノートを掴むかまで含めて見ている。  
代わりに見ているもの: daw_gui/src/widgets/piano_roll/mod.rs:1430::note_hit_adjacent_notes_inside_note_owns_shared_handle  
確かめ方: note_zone_at の near_left / near_right の分岐を消す (内側は全部 Move) と、x=249 の ResizeRight と x=251 の ResizeLeft の assert が落ちる。

**23.** `widgets::piano_roll::tests::note_hover_cursor_returns_none_outside_grid`、`widgets::piano_roll::tests::note_hover_cursor_returns_none_on_empty_area`、`widgets::piano_roll::tests::note_hover_cursor_returns_ewresize_at_outer_left_handle`、`widgets::piano_roll::tests::note_hover_cursor_returns_ewresize_at_outer_right_handle`  
場所: `daw_gui/src/widgets/piano_roll/mod.rs:1355, :1362, :1456, :1463` (減る数 4)  
理由: note_hover_cursor は note_hit(..).map(種類→カーソル) だけの関数で、同じ座標の判定は note_hit のテストが 1 件ずつ見ている。種類→カーソルの対応は残る 3 件 (:1334 中央、:1341 左端、:1348 右端) が見る。しかもこの関数は製品から呼ばれていない (実際のカーソルは run.rs:687 が note_drag::grab から決める)。  
代わりに見ているもの: daw_gui/src/widgets/piano_roll/mod.rs:1319::note_hit_returns_none_outside_grid、同 :1326::note_hit_returns_none_on_empty_grid_area、同 :1384::note_hit_returns_resize_left_at_outer_left_handle、同 :1392::note_hit_returns_resize_right_at_outer_right_handle  
確かめ方: グリッドの外の判定や外側のハンドルの分岐を壊すと、同じ座標の note_hit のテストの assert が落ちる。カーソルの対応を壊すと :1334 / :1341 / :1348 が落ちる。

**24.** `widgets::select_modifier::tests::range_block_は範囲外の行を除外する`  
場所: `daw_gui/src/widgets/select_modifier.rs:254`  
理由: 範囲より下の行の要素が入らないことを見る。同じ行だけを返すテストが、同じ上限の条件 (it.row <= row_hi) を見ている。  
代わりに見ているもの: daw_gui/src/widgets/select_modifier.rs:215::range_block_は行が同じなら同じ行だけ返す  
確かめ方: range_block の row_hi の条件を外すと、残る側の [1,2,3] の assert_eq に別の行の要素が混ざって落ちる。

**25.** `widgets::time_grid::tests::ruler_label_step_is_power_of_two`  
場所: `daw_gui/src/widgets/time_grid.rs:1145`  
理由: 間引きの幅が 2 のべき乗であることを見る。残る側が 2 / 8 / 64 / 128 という値そのものを固定している。  
代わりに見ているもの: daw_gui/src/widgets/time_grid.rs:732::compute_label_step_doubles_until_threshold_met  
確かめ方: compute_label_step の倍々を +1 ずつに変えると、残る側の 8 や 64 の assert_eq が落ちる。

**26.** `widgets::time_grid::tests::compute_label_step_returns_1_when_bar_already_wide`  
場所: `daw_gui/src/widgets/time_grid.rs:726`  
理由: 小節が十分広ければ間引かないことを見る。残る側が、広い小節の目盛りを実際に描いて小節番号が 5 個出ることを見ていて、同じ計算を通る。  
代わりに見ているもの: daw_gui/src/widgets/time_grid.rs:846::ruler_no_thinning_when_bars_wide_enough  
確かめ方: compute_label_step の初期値を 2 にすると、残る側の小節番号の数 (5 個) の assert が落ちる。

**27.** `widgets::time_grid::tests::subdivision_beats_straight_sixteenth`  
場所: `daw_gui/src/widgets/time_grid.rs:1056`  
理由: 4/4 の 1 小節・0.25 拍間隔で、整数拍を除いた細分の位置を見る。残る側が同じ条件で描いた線の数 (12 本) を見ている。位置の計算は、残る三連・付点のテストも通る。  
代わりに見ているもの: daw_gui/src/widgets/time_grid.rs:1080::grid_draws_subdivision_lines  
確かめ方: subdivision_beats の整数拍を飛ばす条件を外すと 15 本になり、残る側の細分線 == 12 の assert_eq が落ちる。

**28.** `clip_rename::rename_to_same_name_is_not_dirty`  
場所: `daw_gui/tests/app_state/clip_rename.rs:58`  
理由: 同じ名前で確定したら未保存にしない、という rename_clip_to (src/handler/rename.rs) の 1 つの早期 return だけを見る。残る 2 件が同じ return を通り、空でない名前と、入力 (RenameTextChanged) を経た確定の両方を押さえている。  
代わりに見ているもの: daw_gui/tests/app_state/clip_rename.rs:73::commit_without_editing_is_not_dirty と daw_gui/tests/app_state/clip_rename.rs:114::empty_rename_on_already_empty_is_not_dirty  
確かめ方: rename_clip_to の「new_name が現在名と同じなら return」を消すと、edit_song が走って未保存になり、残る 2 件の !is_dirty() が落ちる。

**29.** `dirty_guard::dirty_close_opens_confirm_modal`  
場所: `daw_gui/tests/app_state/dirty_guard.rs:54`  
理由: 準備 (normalize で未保存にする)・操作 (Quit USER)・主張 2 つ (dirty_guard が Quit / 終了に入っていない) が残る側と同じ。残る側は、plugin host へ Shutdown を送らないことも見ている。  
代わりに見ているもの: daw_gui/tests/app_state/shutdown_sequence.rs:88::未保存なら確認モーダルを出して子には何も送らない  
確かめ方: continue_quit が未保存のタブを飛ばすと、残る側の dirty_guard の assert_eq と !is_shutting_down() が落ちる。

**30.** `dirty_guard::discard_quits_without_saving`  
場所: `daw_gui/tests/app_state/dirty_guard.rs:69`  
理由: Quit → 「保存せず終了」で、終了に入りモーダルが消えることだけを見る。残る側は同じ操作を書き出し中のタブで行い、同じ 2 つに加えて未保存の印が降りることも見る。書き出しの無い形は project_tabs.rs:268 の最後 (B を捨てて終了) も通る。  
代わりに見ているもの: daw_gui/tests/app_state/project_tabs.rs:305::quit_discard_on_an_exporting_tab_does_not_loop  
確かめ方: guard_discard が終了の続き (perform_guard_action) を呼ばないと、残る側の is_shutting_down() が落ちる。モーダルを閉じ忘れると dirty_guard.is_none() が落ちる。

**31.** `dirty_guard::dirty_close_tab_opens_guard_modal`  
場所: `daw_gui/tests/app_state/dirty_guard.rs:223`  
理由: 未保存のタブを閉じると確認が出て、まだ捨てられていない、を見る。残る 2 件はどちらも同じ操作から始まり、確認の中身 (CloseTabs([key])) と、file_path・未保存・タブが残ることをそれぞれ assert している。  
代わりに見ているもの: daw_gui/tests/app_state/dirty_guard.rs:319::second_guarded_action_ignored_while_modal_open と daw_gui/tests/app_state/dirty_guard.rs:259::dirty_close_tab_cancel_keeps_tab  
確かめ方: 未保存でも確認なしに閉じると、319 行のテストの最初の assert_eq (dirty_guard == CloseTabs([key])) と、259 行のテストの assert_eq!(app.pk(), key) が落ちる。

**32.** `modulation_arm::deleting_owner_track_removes_its_mod_source_and_routings`  
場所: `daw_gui/tests/app_state/modulation_arm.rs:222`  
理由: 所有トラックを消すとモジュレーターと、ほかのトラックの音量に繋いだ変調が消える (r.md #78)。残る側も同じ形 (B の LFO が A の音量を変調し、DeleteTracks で B を消す) で、両方が空になることに加えて、undo 1 手で戻ること・未保存の付き方まで見る。  
代わりに見ているもの: daw_gui/tests/app_state/dangling_routes.rs:92::deleting_a_track_reaps_its_modulators_in_the_same_undo_step  
確かめ方: 編集後の掃除から「所有トラックの居ないモジュレーターを消す」を外すと、残る側の assert_eq!(wired(&app), (Vec::new(), 0)) が落ちる。

**33.** `modulation_arm::plugin_knob_touch_without_arm_creates_nothing`  
場所: `daw_gui/tests/app_state/modulation_arm.rs:141`  
理由: 待受が無いときに plugin のツマミを触っても繋がらない、を見る。製品側は connect_armed_mod_source_to の「armed_mod_source が None なら return」の 1 か所。残る 2 件はどちらも待受が None の状態で同じ PluginParamTouched を送り、変調が増えないことを assert している。  
代わりに見ているもの: daw_gui/tests/app_state/modulation_arm.rs:154::second_touch_after_auto_disarm_does_not_add_another_routing と daw_gui/tests/app_state/modulation_arm.rs:267::removing_armed_source_disarms  
確かめ方: 待受が None でも最初のモジュレーターへ繋ぐ実装にすると、154 行のテストの routings_of(TRACK_B).is_empty() が落ちる。

**34.** `open_stays_clean::load_response_ports_matching_the_saved_copy_stay_clean`  
場所: `daw_gui/tests/app_state/open_stays_clean.rs:216`  
理由: 保存された port と同じ構成が報告されたら未保存にしない (r.md #9)。残る側は、保存 → 開く → 同じ ports の報告を 2 回行い、2 回目に「未保存でない」を assert している。通るのは同じ reloaded_instance と、差があるときだけ書く判定。  
代わりに見ているもの: daw_gui/tests/app_state/open_stays_clean.rs:244::a_hybrid_instrument_is_marked_on_load_and_then_stays_clean  
確かめ方: 報告された ports を中身が同じでも編集として書く (未保存にする) と、残る側の 2 回目の assert_eq!(reopen(ports), (true, false)) が落ちる。

**35.** `pending_state_queue::save_and_quit_clean_starts_shutdown`  
場所: `daw_gui/tests/app_state/pending_state_queue.rs:309`  
理由: plugin ありの「保存して終了」で、state が届いたら終了に入ることを見る。このテストは guard_after_save を手で差し込んでいるが、残る側は Quit → DirtyGuardSave の本物の道を通り、同じ 2 つの主張に加えて、待つ間は終了しないこと・ファイルが書かれること・未保存が消えることも見る。消すと /tmp に残る固定名のファイルも 1 つ減る。  
代わりに見ているもの: daw_gui/tests/app_state/dirty_guard.rs:113::save_with_plugins_waits_for_states_then_quits  
確かめ方: finish_save が guard_after_save を実行しないと、残る側の最後の is_shutting_down() と guard_after_save.is_none() が落ちる。

**36.** `range_edit::範囲の_delete_はクリップの真ん中を抜いて両端を残す`  
場所: `daw_gui/tests/app_state/range_edit.rs:102`  
理由: 1 つのクリップの真ん中を消すと両端が残る、を見る。残る側の (start=2.0) の場合が、同じ形 ([0,8) から 2〜4.5 を消す) を DeleteTimeSelection と切り取りの両方で通し、残った窓に加えて中身が変わらないことも見る。delete_current_surface が範囲の削除へ振り分けることは 93 行のテストが見ている。  
代わりに見ているもの: daw_gui/tests/app_state/range_edit.rs:127::範囲の_delete_と切り取りは中身を割らない (振り分けは daw_gui/tests/app_state/range_edit.rs:93::範囲の_delete_は境界で分割して範囲部分だけ消す)  
確かめ方: 範囲の削除が後ろの片を残さないと、127 行のテストの assert_eq!(spans(&app), left) が [(0,2),(4.5,3.5)] と合わずに落ちる。

**37.** `shutdown_sequence::recovery_ファイルは終了完了時に消す`  
場所: `daw_gui/tests/app_state/shutdown_sequence.rs:183`  
理由: 名前と説明は「recovery ファイルを消す時機」だが、本文は recovery ファイルを作っても見てもいない。確かめているのは Quit で is_draining、poll_shutdown で is_finished の 2 つだけで、どちらも残る 2 件にある。消す代わりに、名前どおりファイルを見る形へ書き直す手もある (notes を参照)。  
代わりに見ているもの: daw_gui/tests/app_state/shutdown_sequence.rs:34::終了要求は子プロセスへ停止と終了を正しい順序で送る と daw_gui/tests/app_state/shutdown_sequence.rs:195::終了待ちは監視対象が無ければ即完了する  
確かめ方: poll_shutdown が完了にしないと 195 行のテストの is_finished() が落ち、Quit が待ちの段階に入らないと 34 行のテストの is_draining() が落ちる。削除の時機を drain の開始に戻しても、いまのこのテストは落ちない。

**38.** `track_delete::header_click_after_a_clip_selection_moves_the_surface_to_tracks`  
場所: `daw_gui/tests/app_state/track_delete.rs:276`  
理由: 77 行のテストと操作が同じ (クリップを選び TimeRange を確かめ、2 本目のヘッダを click して Tracks を確かめる)。後半の「選んだトラックが消える」は、341 行のテストがヘッダの click → Delete で見ている。  
代わりに見ているもの: daw_gui/tests/app_state/track_delete.rs:77::header_click_makes_tracks_the_delete_surface と daw_gui/tests/app_state/track_delete.rs:341::repeated_delete_keeps_removing_from_the_deleted_position  
確かめ方: set_track_selection が印を Tracks にしないと、77 行のテストの assert_eq!(edit_surface, Tracks) が落ちる。選んだ id と違うトラックを消すと、341 行のテストの visible_ids が落ちる。

**39.** `track_delete::delete_reselects_the_adjacent_track_not_the_last_one`  
場所: `daw_gui/tests/app_state/track_delete.rs:306`  
理由: 4 本の 2 本目を消すと、末尾でなく繰り上がった隣が選ばれる (r.md #43)。残る側は同じ準備で Delete を 2 回続け、2 回目に消えるのが繰り上がった隣であることを、残った id で固定している。1 回目の選び直しが正しくなければ通らない。  
代わりに見ているもの: daw_gui/tests/app_state/track_delete.rs:341::repeated_delete_keeps_removing_from_the_deleted_position  
確かめ方: 削除後の選び直しを tracks.last() に変えると、2 回目の Delete が末尾を消し、残る側の assert_eq!(visible_ids, [ids[0], ids[3]]) が落ちる。

**40.** `alt_hover_on_the_line_does_not_erase_the_automation_curve`  
場所: `daw_gui/tests/ui/arr_widget.rs:2337`  
理由: r.md #73 の回帰 (Alt を押して線に載せると曲線が消える)。線の上の 1 点で、Alt の有無で線分の本数が減らないことを見る。automation_hover_visual.rs の check_alt_hover_keeps_the_curve は、実機と同じ build_root 経由で、描かれた曲線の全点について、描画の cache を使う場合と作り直す場合の両方で同じ「本数が減らない」を見ている。この部分は GPU が無くても走る。違いは区間の形 (直線か曲線か) だけ。消すと補助関数 lane_line_segment_count も要らなくなる見込み (他の使用箇所は消すときに確認)。  
代わりに見ているもの: daw_gui/tests/ui/automation_hover_visual.rs:268::alt_hover_on_the_curve_does_not_erase_it (light と選択中の版も同じ check を通る)  
確かめ方: Alt を押している間、cache 側の曲線を描かないようにすると、残る側の、線分の総数が Alt 無しの基準以上という assert (total_line_segments >= base_all) が落ちる

**41.** `header_row_click_selects_track`  
場所: `daw_gui/tests/ui/arr_widget.rs:1410`  
理由: トラック行の空きを press + release して selected_track_ids が [1] になることだけを見る。すぐ下の「外部ドラッグを落とした release では選ばない」テストの後半に、同じ準備・同じ座標の press + release で同じ assert_eq! をする対照がある。  
代わりに見ているもの: daw_gui/tests/ui/arr_widget.rs:1434::header_release_during_external_drag_does_not_select_track  
確かめ方: ヘッダのクリックからトラック選択を外すと、残る側の対照の assert_eq!(selected_track_ids, vec![1]) が落ちる

**42.** `z_横ズームは選択された_automation_clip_を対象にする`  
場所: `daw_gui/tests/app_state/automation_clip_zoom.rs:119`  
理由: オートメーションクリップ (拍 8〜12) だけを選んで Z を 1 回押し、scroll 7.5 / zoom 160 を見る。同じファイルの「z_はマウスでズームを変えた後に横ズームし直す」が、同じ準備・同じ選択で 1 回目の Z の後に zoom 160 を見て、横ズームし直した後に zoom 160 と scroll 7.5 の両方を見ている。主張はすべて含まれる。  
代わりに見ているもの: daw_gui/tests/app_state/automation_clip_zoom.rs:528::z_はマウスでズームを変えた後に横ズームし直す (scroll 7.5 は 494::z_は別_clip_を選び直すと新しい選択へ横ズームし直す の 1 回目の Z でも見ている)  
確かめ方: 横ズームの対象からオートメーションクリップの選択を外して何もしない形に戻すと、残る側の 1 回目の Z の後の assert_eq!(arrange_zoom_x, 160.0) が落ちる。余白の計算を変えると最後の assert_eq!(arrange_scroll_beat, 7.5) が落ちる

**43.** `escape_closes_the_popup`  
場所: `daw_gui/tests/ui/chord_popup.rs:213`  
理由: 既にある箱でポップアップを開き、Esc で閉じて箱が変わらないことを見る。Esc を取って閉じる所 (view/chord_popup.rs の take_shortcut("escape") → close_chord_popup) は、既にある箱でも置く前の箱でも同じ 1 本で、相手による場合分けが無い。leaving_a_draft_without_choosing_leaves_nothing が同じ Esc で閉じることを見ていて、曲の側も undo の深さと未保存の印まで見るので主張が強い。  
代わりに見ているもの: daw_gui/tests/ui/chord_popup.rs:175::leaving_a_draft_without_choosing_leaves_nothing (184 行と 191-192 行)  
確かめ方: view/chord_popup.rs の take_shortcut("escape") の分岐を消すと、184 行の assert!(popup.is_none(), "Esc で閉じる") が落ちる

**44.** `down_arrow_cycles_the_candidates`  
場所: `daw_gui/tests/ui/chord_popup.rs:226`  
理由: clicking_the_popup_background_keeps_the_arrows_on_the_popup が、同じ 2 つの箱 (G / Dm)・同じ開き方・同じ ↓・同じ 2 つの assert (箱が C になる、candidate が 0) を持ち、間にポップアップの地のクリックが 1 回入るだけ。クリックを挟まずに開いた直後の ↓ が効くことは typing_right_after_an_undo_reaches_the_field の前半が見ている。  
代わりに見ているもの: daw_gui/tests/ui/chord_popup.rs:262::clicking_the_popup_background_keeps_the_arrows_on_the_popup (276-277 行) と daw_gui/tests/ui/chord_popup.rs:242::typing_right_after_an_undo_reaches_the_field (249 行)  
確かめ方: chord_popup_cycle の「まだ選んでいなければ先頭から」を 2 つ目からに変えると、276 行と 249 行の C メジャーと、277 行の candidate == Some(0) が落ちる

**45.** `loaded_families_show_with_default_row_first`  
場所: `daw_gui/tests/ui/font_picker.rs:88`  
理由: 読み込んだ書体が「デフォルト」の行を先頭にして並ぶことを見る。同じ並びを query_filters_and_drops_default_row が絞り込みを消した後に確かめ、開いた直後の並びは enter_before_choosing_keeps_the_font が行番号で、読み込み中が終わったことは arrows_start_from_the_current_font が矢印の効きで見ている。  
代わりに見ているもの: `font_picker.rs:105::query_filters_and_drops_default_row` (並び)、`:123::enter_before_choosing_keeps_the_font` (開いた直後の並びとカーソル)、`:109` 付近の `cursor_clamps_within_visible` (一覧が 4 行)  
確かめ方: 一覧がもうあるのに、開いたときに読み込み中にしてしまうと、`arrows_start_from_the_current_font` (:141) が落ちる

**46.** `audio_drop_in_empty_space_creates_track_at_bottom`  
場所: `daw_gui/tests/app_state/import_drop_track.rs:84`  
理由: 音声 1 つを余白へ落とすと、一番下の新しいトラックに、落とした拍でクリップができる (r.md #31)。place_imported_audio は 1 件ずつ同じ道を通るので、残る側 (2 件) の 1 件目がこのテストと同じ動きをする。残る側は、元からあるトラックより下に並ぶこと・各 1 クリップ・拍・名前を見る。1 件だけの形は、本物の画面越しに import_drop_launcher.rs:281 も (トラック 3、クリップ 1) で見ている。一番上に入っていた過去の不具合そのものは、画像の 211 行のテストが残る。  
代わりに見ているもの: daw_gui/tests/app_state/import_drop_track.rs:112::audio_multi_drop_creates_one_track_per_file_at_same_beat と daw_gui/tests/ui/import_drop_launcher.rs:281::アレンジのレーンの余白へのdropは新トラックのアレンジクリップになる  
確かめ方: 新しいトラックを先頭へ入れるように戻すと並びが [a, b, 元のトラック] になり、残る側の tracks[before..] の assert_eq ([("a",1),("b",1)]) が落ちる。拍を無視すると start_beat == 2.0 が落ちる。

**47.** `arrow_moves_selection_by_one_grid_step`  
場所: `daw_gui/tests/app_state/note_nudge_lock.rs:176`  
理由: NudgeSelectedNoteTime の Grid +1 / Grid -4 (まとめて届いた分) / Bar +1 の移動量を見る。同じイベントを、本番のキーから通すテストが Grid +1 と Bar -1、1 フレームに 3 回の Grid を拍の値で見ている。左向きの Grid をまとめた場合と右向きの Bar は、同じファイルの別のテストが見ている。  
代わりに見ているもの: daw_gui/src/view/root.rs:1549::arrow_key_nudges_the_selected_note、daw_gui/src/view/root.rs:1561::held_arrow_applies_every_repeat_in_the_frame、daw_gui/tests/app_state/note_nudge_lock.rs:481::passing_through_a_clip_leaves_its_notes_alone (Grid を -24)、daw_gui/tests/app_state/note_nudge_lock.rs:288::nudge_grows_the_clip_when_notes_leave_its_window (Bar を +1)  
確かめ方: nudge_beat_unit の Grid を 0.5 拍にすると root.rs 1552 行の 4.25 が 4.5 で落ちる。steps を 1 回分しか使わないと root.rs 1564 行の 4.75 が 4.25 で落ちる。Bar を 1 拍にすると root.rs 1555 行と note_nudge_lock.rs 298 行が落ちる

**48.** `cursor_moves_down_within_bounds`  
場所: `daw_gui/tests/ui/plugin_picker_cursor.rs:95`  
理由: ピッカーを開いて Move(1) を 2 回送りカーソルが進むことを見るだけ。同じファイルの cursor_resets_to_zero_when_query_changes が、同じ準備・同じ操作の後に同じ値 2 を確かめてから本題に入る。  
代わりに見ているもの: daw_gui/tests/ui/plugin_picker_cursor.rs:125::cursor_resets_to_zero_when_query_changes  
確かめ方: src/app.rs の MovePluginPickerCursor で delta を足さないようにすると、残る側の :130 (カーソル == 2) が落ちる。

**49.** `cursor_clamps_at_lower_bound`  
場所: `daw_gui/tests/ui/plugin_picker_cursor.rs:104`  
理由: 先頭より上へ動かしても 0 で止まることを見る。large_delta_clamps_to_bounds が同じ clamp の下限を、大きな負の値で見ている。  
代わりに見ているもの: daw_gui/tests/ui/plugin_picker_cursor.rs:159::large_delta_clamps_to_bounds  
確かめ方: src/app.rs の clamp の下限 0 を外すと、負の値が usize になって残る側の :166 (カーソル == 0) が落ちる。

**50.** `cursor_clamps_at_upper_bound`  
場所: `daw_gui/tests/ui/plugin_picker_cursor.rs:114`  
理由: 末尾より下へ動かしても最後の行で止まることを見る。large_delta_clamps_to_bounds が同じ clamp の上限を見ている。  
代わりに見ているもの: daw_gui/tests/ui/plugin_picker_cursor.rs:159::large_delta_clamps_to_bounds  
確かめ方: src/app.rs の clamp の上限 len-1 を外すと、残る側の :163 (カーソル == 最後の行) が落ちる。

**51.** `cursor_starts_at_zero_when_picker_opens`  
場所: `daw_gui/tests/ui/plugin_picker_cursor.rs:86`  
理由: 開いた直後のカーソルが 0 で、行数が内蔵 + 3 であることを見る。カーソル 0 は cursor_resets_to_zero_when_picker_reopened が動かした後に開き直して見ており (初期値の 0 と区別できる分だけ強い)、行数は large_delta_clamps_to_bounds の末尾の行番号が同じ式で見ている。  
代わりに見ているもの: daw_gui/tests/ui/plugin_picker_cursor.rs:137::cursor_resets_to_zero_when_picker_reopened と daw_gui/tests/ui/plugin_picker_cursor.rs:159::large_delta_clamps_to_bounds  
確かめ方: src/handler/mixer.rs の refresh_picker_visible でカーソルを 0 に戻す行を消すと :144 が落ちる。内蔵の行が並ばなくなると :163 が落ちる。

**52.** `note_short_click_selects`  
場所: `daw_gui/tests/ui/pr_widget.rs:1097`  
理由: 60 の高さのノートを (216, y) で押して (217, y) で離し、選択が [note_key(1)] になることを見る。chord_lane_shows_readable_chord_names_under_the_ruler の中ほど (コードの無い場合、1764-1769 行) が、同じ setup_clip・同じ座標・同じ assert_eq をそのまま持っている。  
代わりに見ているもの: daw_gui/tests/ui/pr_widget.rs:1740::chord_lane_shows_readable_chord_names_under_the_ruler (assert は 1769 行)。daw_gui/tests/ui/pr_widget.rs:590::ノートをクリックしてももう片方のクリップは閉じない も、クリックしたノートだけが選ばれることを見る  
確かめ方: widgets/piano_roll/run.rs の pending_click から SelectNote を送る所を外すと、1769 行の assert_eq!(app.selected_note_ids(), vec![note_key(1)]) が空の選択で落ちる

**53.** `note_center_drag_moves_note`  
場所: `daw_gui/tests/ui/pr_widget.rs:241`  
理由: 拍 2 のノートの中央を掴んで +1 拍動かし、始まり 3.0・高さ 60 のままを見るだけ。ドラッグは掴んだノートが曲の側で変わったときだけ離す の「ノート / ほかのノートが変わる」「ノート / ほかのノートが消える」の 2 通りが、同じノート・同じ掴み方・同じ移動量で、離した後が (60, 3.0, 40) になることを完全一致で見ている。  
代わりに見ているもの: daw_gui/tests/ui/pr_widget.rs:1566::ドラッグは掴んだノートが曲の側で変わったときだけ離す (assert は 1599 行)  
確かめ方: note_drag::placement が Move で None を返すように壊すと、1599 行の assert_eq!(first(&app), dropped.unwrap_or(dragged)) が (60, 2.0, 40) ≠ (60, 3.0, 40) で落ちる

**54.** `velocity_lane_drag_sets_velocity`  
場所: `daw_gui/tests/ui/pr_widget.rs:1167`  
理由: 選んでいないノート 1 つの棒を y=590 で掴み VEL_Y_HIGH まで引いて、ベロシティが 100 を超えることを見る。velocity_lane_shows_and_grabs_the_whole_head_of_the_first_note の後半が同じ手順と同じ assert を持つ。さらに velocity_lane_drag_shows_the_value は、上端まで引いた値を 127 の完全一致で見ている。  
代わりに見ているもの: daw_gui/tests/ui/pr_widget.rs:1182::velocity_lane_shows_and_grabs_the_whole_head_of_the_first_note (1197 行) と daw_gui/tests/ui/pr_widget.rs:1202::velocity_lane_drag_shows_the_value (1219 行)  
確かめ方: レーンのドラッグを離したときの SetNoteLaneValues を送らないように壊すと、1197 行の velocity > 100 が 40 で、1219 行の assert_eq!(velocity, 127) が 40 で落ちる

**55.** `reconcile_slot_diff::matching_devices_produce_no_action`  
場所: `daw_gui/tests/app_state/reconcile_slot_diff.rs:104`  
理由: 全部一致していれば何もしない、を見る。残る側の最初の assert が同じことを (別々のトラックの 2 台で) 見ている。このテストだけが言う「登録の順が違っても一致」は、host 側が HashMap で順を持たないので、壊しようが無い。  
代わりに見ているもの: daw_gui/tests/app_state/reconcile_slot_diff.rs:175::disabled_track_devices_are_removed_and_reloaded_with_state_when_enabled (187 行)  
確かめ方: plugin_id_str の比較を逆にして一致した device まで載せ直すと、187 行の compute_slot_reconcile_actions(..).is_empty() が落ちる。

**56.** `reconcile_slot_diff::initial_state_propagates_to_load_action`  
場所: `daw_gui/tests/app_state/reconcile_slot_diff.rs:128`  
理由: Song の state が LoadDevice の initial_state に入る、を host が空の状態で見る。残る側の最後の assert_eq が、同じく host が空の状態で initial_state: Some(vec![9, 8, 7]) を戻り値全体の一致で見ている。  
代わりに見ているもの: daw_gui/tests/app_state/reconcile_slot_diff.rs:175::disabled_track_devices_are_removed_and_reloaded_with_state_when_enabled  
確かめ方: initial_state を常に None にすると、残る側の最後の assert_eq (device 700 の Some(vec![9, 8, 7])) が落ちる。

**57.** `押しっぱなしのノートは録音終了で長さが確定する`  
場所: `daw_gui/tests/app_state/record_transport.rs:352`  
理由: 鍵を押したまま Rec を押して録音を終え、長さが実際の拍になることを見る。録ったノートも歌詞の本文を前から歌う の表 (本文あり / なしの 2 通り) が、拍 3.0 で押したまま 3.5 で Rec を押して終え、そのノートが (3.0, 0.5, 0.5) になることを完全一致で見ている。どちらも close_recording_session の同じ所を通る。焼き始めで終わる場合も 焼き始めると録音を終え_押したままの音はそこまでの長さで残る が見ている。  
代わりに見ているもの: daw_gui/tests/app_state/record_transport.rs:576::録ったノートも歌詞の本文を前から歌う (611 行) と daw_gui/tests/app_state/record_transport.rs:631::焼き始めると録音を終え_押したままの音はそこまでの長さで残る (683 行)  
確かめ方: handler/midi.rs の close_recording_session から押したままのノートの finalize_recorded_note を外すと、長さが仮の 0.05 のまま残り、611 行の [.., (3.0, 0.5, 0.5)] と 683 行の [(1.0, 2.0, 2.0)] が落ちる

**58.** `invert_amount_zero_is_passthrough`  
場所: `daw_gui/tests/ui/video_fx_executor.rs:107`  
理由: 反転の量 0 が素通しになることを赤で見る。two_same_size_layers_do_not_collide が、量 0 の青が青のまま、同時に描いた量 1 が反転する、を見ている。残る側は量 0 の赤は見ない (赤の反転そのものは量 1 のテストが見る)。GPU device が 1 個減る。  
代わりに見ているもの: daw_gui/tests/ui/video_fx_executor.rs:153::two_same_size_layers_do_not_collide  
確かめ方: 効果の param を uniform に渡さず常に 1 として描くと、量 0 の側の青が黄になり、残る側の :190 が落ちる。

**59.** `talk_clip_spinner_lights_via_pending_clips`  
場所: `daw_gui/tests/app_state/voicevox_progress.rs:328`  
理由: 名前は「読み上げクリップにもスピナーが点く」(r.md #75) だが、置いているのは普通の Clip::default() で、読み上げの中身も TalkMetadata も出てこない。報告の pending_clips に入れた id が点くことだけを見ていて、300 行のテストと同じ道・同じ主張。idle で消えることと残り件数は 268 行のテストが見ている。  
代わりに見ているもの: `voicevox_progress.rs:300` (スピナーが点く)、`:268` (消える・残り件数)、`synth_status_rejected_shows_content_error_not_engine_warning` (終わったら待ちの一覧から外れる)  
確かめ方: 終わりの報告を無視すると `:268` の最後の 2 つが、一覧に残すと `synth_status_rejected…` が落ちる

### B. 先に、足りない確認を残る側へ足してから消す

**60.** `envelope_roundtrip_automation_clips`  
場所: `daw_gui/src/clipboard.rs:1127`  
理由: 手で作った写しの JSON 往復で、中身は serde の derive。残る側が、実際にコピーした JSON を読み戻して貼るところまで見ている。  
先に足す: `handler/automation_clips.rs:624::pasted_clips_are_like_the_copied_ones` に「貼ったクリップの名前が元と同じ」を足す。  
代わりに見ているもの: daw_gui/src/handler/automation_clips.rs:624::pasted_clips_are_like_the_copied_ones

**61.** `rebuild_is_idempotent`  
場所: `daw_gui/src/handler/voicevox/mouth_rebuild.rs:513`  
理由: 同じ入力での作り直しが何も変えないこと (r.md #9) を見る。「変えなかった」という返り値は残る 3 件が見ている。  
先に足す: `mouth_rebuild.rs:558` に「作り直さなかったとき、中身も前のまま」を足す。  
代わりに見ているもの: daw_gui/src/handler/voicevox/mouth_rebuild.rs:494::regenerating_the_same_mouth_still_updates_the_generation (:501、:503)、同 :558::empty_open_fills_whole_body_with_closed、同 :568::idempotent_after_load_reconstruction_with_fractional_beats

**62.** `widgets::arrangement::launcher::tests::帯の行とアレンジの行は同じ縦位置に並ぶ`  
場所: `daw_gui/src/widgets/arrangement/launcher/tests.rs:175`  
理由: 帯の行とアレンジの行の縦位置が合うことを見る。通るのは 2 つの関数だけで、残る側が同じ種類の構成を細かい固定値で見ている。  
先に足す: `arrangement/tests.rs:285` の構成の最後に行を 1 つ足し、行ごとの y を 2 つの関数で突き合わせる。  
代わりに見ているもの: daw_gui/src/widgets/arrangement/tests.rs:285::arrangement_row_layout_lists_track_and_expanded_lane_rows、同 :209::visible_track_row_tops_with_expanded_lane_grows_track_height

**63.** `dirty_guard::not_dirty_close_quits_immediately`  
場所: `daw_gui/tests/app_state/dirty_guard.rs:43`  
理由: 保存済みの曲で終了を送ると、確認なしに終了へ入ることを見る。残る側が同じ準備・同じ操作で、終了に入ったことと、子への停止と終了の順序まで見ている。  
先に足す: `shutdown_sequence.rs:34::終了要求は子プロセスへ停止と終了を正しい順序で送る` に「保存済みなら確認の窓が出ない」を足す。  
代わりに見ているもの: daw_gui/tests/app_state/shutdown_sequence.rs:34::終了要求は子プロセスへ停止と終了を正しい順序で送る

**64.** `dirty_guard::cancel_keeps_app_running`  
場所: `daw_gui/tests/app_state/dirty_guard.rs:81`  
理由: キャンセルの処理は 1 行で、終了かタブを閉じるかで分かれない。残る側が、終了に入らないことと未保存のままなことを見ている。  
先に足す: `project_tabs.rs:323::quit_cancel_on_the_second_tab_keeps_everything` に「キャンセルしたら確認の窓が消える」を足す。  
代わりに見ているもの: `project_tabs.rs:323::quit_cancel_on_the_second_tab_keeps_everything`

**65.** `state_roundtrip_watchdog::plugins_reinit_done_passes_export_gate_and_fires_export_wav`  
場所: `daw_gui/tests/app_state/state_roundtrip_watchdog.rs:312`  
理由: 書き出しの準備の返事が届くと WAV の書き出しが始まることを見る。前者は途中の状態を手で差し込み、後者は本物の操作から同じ返事を送っている。  
先に足す: `render_wait.rs:376` の確認を「WAV の書き出しの command が飛んだ」に絞り、「控えていた書き出しが空になる」も足す。前者のコメント (返事が捨てられて止まった過去の不具合) も移す。  
代わりに見ているもの: `app_state/render_wait.rs:345::plugin_が外れたら書き出しも解析も止め_理由を出す`

**66.** `track_delete::selecting_a_clip_after_a_header_click_moves_the_surface_back_to_clips`  
場所: `daw_gui/tests/app_state/track_delete.rs:253`  
理由: トラックのヘッダを押した後にクリップを選ぶと、消す対象がクリップの範囲へ移ることを見る。残る側がほぼ同じ順で動き、同じ確認をしている。  
先に足す: `track_delete.rs:201::clip_selection_never_targets_the_track_surface` で、クリップを選ぶ前にトラックのヘッダを選び、対象がトラックになっていることを確かめる。  
代わりに見ているもの: daw_gui/tests/app_state/track_delete.rs:201::clip_selection_never_targets_the_track_surface と daw_gui/tests/app_state/track_delete.rs:77::header_click_makes_tracks_the_delete_surface

**67.** `clip_label_display_smoke_via_script`  
場所: `daw_gui/tests/launch/clip_label_display_smoke.rs:16`  
理由: DAW を起動するが、見ているのは画面に出す名前を決める関数の返り値だけ。主張の 4 つのうち 3 つ (名前が歌詞より優先・無名なら歌詞・ノートごとのかなが本文になる) は、起動しないテストが見ている。残る 1 つは先に足す。  
先に足す: `app_state/clip_rename.rs` に「歌詞を持つ、名前の無い MIDI クリップを改名し、もう一度改名する」場合を足す (r.md #69 の不具合の形)。  
代わりに見ているもの: `daw_gui/src` の `clip_display_label_priority`、`common/src/project/lyric_migration.rs` と `handler/lyric_text.rs:497::古い曲と写しのかなは本文になる`、`app_state/clip_rename.rs`

**68.** `clip_rename_smoke_via_script`  
場所: `daw_gui/tests/launch/clip_rename_smoke.rs:15`  
理由: DAW を起動するが、JS の改名は 3 つの操作を AppData に渡すだけで、`app_state/clip_rename.rs` の補助関数と同じ列。無いものを先に足せば、起動 1 回と .rs / .js が 1 本ずつ減る。  
先に足す: `app_state/clip_rename.rs` に「前後の空白を落とす」「空白だけなら名前を消す」「消した後にもう一度付ける」を、`common/src/project.rs` の古い版 (v5 / v6) の読み込みのテストに「クリップの名前が残る」を足す。  
代わりに見ているもの: `app_state/clip_rename.rs` の 2 件 (`rename_to_different_name_is_dirty` / `rename_to_empty_clears_name_and_dirties`)

**69.** `consecutive_nudges_collapse_into_one_undo_step`  
場所: `daw_gui/tests/app_state/note_nudge_lock.rs:351`  
理由: 続けた ←/→ が 1 つの取り消しにまとまることを見る。残る側が、2 回押した後に取り消し 1 回で押し始めの位置と長さに戻ることを見ている。まとめ方は同じ 1 本の経路。  
先に足す: `note_nudge_lock.rs:288::nudge_grows_the_clip_when_notes_leave_its_window` に「2 回押した分の取り消しの段がちょうど 1 つ」の確認を足す。  
代わりに見ているもの: daw_gui/tests/app_state/note_nudge_lock.rs:288::nudge_grows_the_clip_when_notes_leave_its_window (300 行)

**70.** `note_right_edge_drag_resizes`  
場所: `daw_gui/tests/ui/pr_widget.rs:752`  
理由: 選んでいないノート 1 つの右端を引いて、長さだけが引いた分伸びることを見る。an_off_grid_note_edge_moves_only_when_dragged の 3 つ目の行が、同じく選んでいないノート 1 つの右端を引き、(始まり, 長さ) の両方を見ている (スナップを入れた分だけ条件が厳しい)。スナップなしの右端ドラッグは shift_edge_drag_stretches_the_whole_selection の最後の行が見ている。  
先に足す: 残る 2 件のどちらかに「端の 1〜2px 内側を掴み、スナップなしで、長さがちょうど引いた分だけ伸びる」を足す (掴んだ位置のずれを足し忘れて、端がポインタへ跳ぶ不具合)。  
代わりに見ているもの: daw_gui/tests/ui/pr_widget.rs:936::an_off_grid_note_edge_moves_only_when_dragged (944 行) と daw_gui/tests/ui/pr_widget.rs:836::shift_edge_drag_stretches_the_whole_selection (855 行)

**71.** `reconcile_slot_diff::host_extra_device_yields_remove_action`  
場所: `daw_gui/tests/app_state/reconcile_slot_diff.rs:45`  
理由: host だけに居る device は RemoveDevice になる、を純関数で見る。compute_slot_removals は device ごとに独立に判定する。残る側は戻り値全体の一致で RemoveDevice を確かめ、一致している device に触らないことは disabled_track_devices の最初の assert (187 行、2 台が一致して空) が見る。  
先に足す: `reconcile_slot_diff.rs:152::removals_come_before_loads` に、読み込み済みで一致する device を 1 つ足し、それに触らないことを見る (1 つ変わるたびに全部読み込み直す不具合)。  
代わりに見ているもの: daw_gui/tests/app_state/reconcile_slot_diff.rs:152::removals_come_before_loads と daw_gui/tests/app_state/reconcile_slot_diff.rs:175::disabled_track_devices_are_removed_and_reloaded_with_state_when_enabled

**72.** `reconcile_slot_diff::song_extra_device_yields_load_action`  
場所: `daw_gui/tests/app_state/reconcile_slot_diff.rs:61`  
理由: Song だけに居る device は LoadDevice (state なし) になる、を見る。残る側が同じ条件・同じ中身 (id / plugin_id_str / initial_state: None) を戻り値全体の一致で見ている。一致している device を送り直さないことは 187 行の assert が見る。  
先に足す: 前の項目と同じ (1 度足せば両方に効く)。  
代わりに見ているもの: daw_gui/tests/app_state/reconcile_slot_diff.rs:152::removals_come_before_loads と daw_gui/tests/app_state/reconcile_slot_diff.rs:175::disabled_track_devices_are_removed_and_reloaded_with_state_when_enabled

**73.** `toggling_the_settings_window_persists_without_dirtying_the_song`  
場所: `daw_gui/tests/app_state/theme_switch.rs:117`  
理由: 設定の窓を開いて再起動すると開いたまま戻ることを、2 か所で見ている。窓の検査は `settings_window.rs` に集まっている。  
先に足す: `settings_window.rs` 側に「既定は閉じている」「開閉で曲が未保存にならない」「開いただけで (カテゴリを押す前に) 設定ファイルへ保存される」の 3 つを移す。  
代わりに見ているもの: `settings_window.rs` の `clicking_a_category_switches_the_page_and_persists_it`

### C. 1 件にまとめる (確認は 1 つも減らさない)

**74.** `silence_reports_near_zero_correlation`、`silence_correlation_does_not_depend_on_block_length`  
場所: `daw_gui/src/master_meter/stereo.rs:358`  
理由: どちらも 48 kHz の無音を 30 秒流して相関が 0.01 未満か見る。後者の block = 1600 の回は、前者の 900 回とまったく同じ入力。前者にだけある correlation_max の確認を後者のループの中へ移せば、主張は減らない。前者の doc (分母の下限を sqrt の外に置くと +0.9 を指す) も移す。  
代わりに見ているもの: daw_gui/src/master_meter/stereo.rs:371::silence_correlation_does_not_depend_on_block_length  
確かめ方: 分母の下限を sqrt の外へ戻すと、まとめた後のテストの c.abs() < 0.01 (block = 1600 の回も) と、移した correlation_max の assert が落ちる。

**75.** `active_sources_at_returns_single_with_alpha_one_outside_fades`、`active_sources_at_maps_clip_local_beat_to_source_micros`  
場所: `daw_gui/src/video_playback.rs:744`  
理由: 同じ曲 (120 BPM、クリップは拍 4 から) の同じ拍 5.0 を 1 回計算し、片方は件数・source id・z_index 0・alpha 1.0、もう片方は件数・source id・時刻 500_000 を見る。1 回の計算で全部見られる。z_index と alpha の assert を移せば主張は減らない。  
代わりに見ているもの: daw_gui/src/video_playback.rs:588::active_sources_at_maps_clip_local_beat_to_source_micros  
確かめ方: fade の無い event の alpha を 1.0 以外にすると、移した alpha の assert が落ちる。拍→秒の換算を壊すと、元からある 500_000 の assert が落ちる。

**76.** `widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_clip_move`、`widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_clip_resize`、`widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_clip_id_swap`、`widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_share_group_color`、`widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_clip_color`、`widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_automation_clip_color`、`widgets::arrangement::tests::fold_arrangement_clip_hash_changes_on_clip_rename`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:1423` (減る数 6)  
理由: 「1 つの値だけ変えたら hash が変わる」を値ごとに 7 件で見ている。1 件の表にまとめられる。しかも今の move / resize / id_swap / share_group_color / clip_color の 5 件は、前と後を別々の clip() で作るので名前の Arc<str> のアドレスが必ず違う。hash は name.as_ptr() を混ぜる (mod.rs:1789) ので、見たい値を hash から外しても通ってしまい、検査になっていない。まとめるときに、前のデータを clone して 1 つの値だけ変える形 (:1697 の fade_curve と同じ) にすると、本来の検査になる。assert は 1 つも減らない。  
代わりに見ているもの: まとめた後の 1 件 (同じ場所。7 通りの変更を表で全部見る)  
確かめ方: fold_arrangement_clip_hash から start_beat の 1 行を消すと、clone で作った表の「位置」の行の assert_ne が落ちる (今の 7 件では落ちない)。

**77.** `widgets::arrangement::tests::compute_reorder_target_above_first_row`、`widgets::arrangement::tests::compute_reorder_target_below_last_row`、`widgets::arrangement::tests::compute_reorder_target_self_or_next_returns_anchor`、`widgets::arrangement::tests::compute_reorder_target_above_anchor_keeps_target`、`widgets::arrangement::tests::compute_reorder_target_below_anchor_offsets_by_one`、`widgets::arrangement::tests::compute_reorder_target_with_track_top_scroll`、`widgets::arrangement::tests::compute_reorder_target_zero_row_h_safe`、`widgets::arrangement::tests::apply_reorder_basic`、`widgets::arrangement::tests::apply_reorder_safe_on_oob`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:722 (apply_reorder は :989)` (減る数 7)  
理由: どれも daw-ui の reorderable_list の 2 関数に引数を渡して戻り値を見るだけ。アレンジはもうこの 2 関数を使っていない。関数のある ui/crates/ui/src/widgets/reorderable_list.rs へ移し、compute_reorder_target_index と apply_reorder の表のテスト 2 件にまとめる。assert は 1 つも減らさない。ui 側の今のテストは画面 1 枚の動きだけで、端の値 (高さ 0、範囲外) は見ていないので、消すのではなく移す。  
代わりに見ているもの: まとめた後の 2 件 (ui/crates/ui/src/widgets/reorderable_list.rs の tests)  
確かめ方: compute_reorder_target_index の「掴んだ行より後ろは 1 引く」を外すと、表の「後ろへ動かす」行の assert_eq が落ちる。apply_reorder の範囲外の確認を外すと、範囲外の行で panic して落ちる。

**78.** `drag_on_automation_clip_moves_it_instead_of_lassoing`、`a_dropped_automation_clip_can_be_dragged_again`  
場所: `daw_gui/tests/ui/arr_widget.rs:1684`  
理由: 後者の 1 周目 (拍 4 → 5、名前帯、上端から 4px) は、前者と同じ準備・同じ座標のドラッグで、開始拍が 1.0 になることも見ている。前者だけの主張は「点の選択が空のまま (投げ縄が起動しない)」の 1 つなので、それを後者へ移す。前者の doc にある r.md #109 の説明も一緒に移す。  
代わりに見ているもの: まとめた後の daw_gui/tests/ui/arr_widget.rs:1705::a_dropped_automation_clip_can_be_dragged_again  
確かめ方: 名前帯のドラッグを移動でなく範囲選択にすると、1 周目の assert_eq!(lane_clip_start, Some(1.0)) が落ちる。投げ縄を起動させると、移した selected_automation_points.is_empty() が落ちる

**79.** `空きスペース_drop_で一番下に必要な本数のトラックができる`、`取り込みは1回の_undo_で戻る`  
場所: `daw_gui/tests/app_state/import_drop_midi.rs:110 と 424`  
理由: どちらも 2 トラック (60 と 67) の SMF を作り、NEW_TRACK_BOTTOM へ取り込み、トラックが 2 本増えることを見る。後者に固有なのは最後の Undo 1 回で元の本数へ戻ることだけなので、前者の最後に Undo とその assert を足せば主張は減らない。落とす拍 (8.0 / 0.0) は undo に関係しない。  
代わりに見ているもの: まとめた後の daw_gui/tests/app_state/import_drop_midi.rs:110::空きスペース_drop_で一番下に必要な本数のトラックができる (最後に Undo して before 本へ戻る assert を足す)  
確かめ方: 取り込みがトラックごとに別の undo の段を積むように壊すと、足した「1 回の Undo で取り込み前に戻る」の assert が before + 1 で落ちる

**80.** `停止中にセルを撃つと再生が始まる`、`同時に効かせる_transport_と発火は括って送る`  
場所: `daw_gui/tests/app_state/launcher_wiring.rs:1059`  
理由: 後者の最初の場合が、前者と同じ準備 (1 トラック 1 シーン 1 セル、停止中) で同じ LaunchCell を送り、括りの中に transport 1 件・合計 2 件があることを見ている。前者だけの主張は、transport が SeekTo でなく Play であることと、発火が LaunchCell の pressed: true であること。後者の最初の場合へこの 2 つの assert を移せば準備が 1 つ減る。  
代わりに見ているもの: まとめた後の daw_gui/tests/app_state/launcher_wiring.rs:1173::同時に効かせる_transport_と発火は括って送る  
確かめ方: 停止中の発火で Play を送らないようにすると、最初の場合の件数 (1, 2) の assert_eq! と、移した Play の assert が落ちる

**81.** `empty_marquee_plain_is_replace`、`範囲ドラッグは修飾キーに関係なく引き直す`  
場所: `daw_gui/tests/ui/pr_widget.rs:1113 と 1132`  
理由: どちらも (150,100) から (300,400) へ空きをドラッグし、囲んだノート 1 だけの選択になることを見る。違いは修飾キー (なし / Shift / Ctrl) だけ。後者の繰り返しの表に no_mods() を足せば 1 件になる。前者は先に存在しない id 999 を選ばせているので「元の選択を置き換える」を実際には確かめられていないが、まとめた後は実在するノート 2 を選んだ状態から始まるので強くなる。  
代わりに見ているもの: まとめた後の daw_gui/tests/ui/pr_widget.rs:1132::範囲ドラッグは修飾キーに関係なく引き直す (表は なし / Shift / Ctrl の 3 行。なしを最初に置き、毎回ノート 2 を選び直してから引く)  
確かめ方: 修飾なしの範囲ドラッグが前の選択に足すように壊すと、まとめた側の「なし」の行の assert_eq!(selected_note_ids, [note_key(1)]) が [1, 2] で落ちる

**82.** `wheel_over_keyboard_scrolls_pitch`、`wheel_over_keyboard_matches_grid`  
場所: `daw_gui/tests/ui/pr_widget.rs:1631 と 1649`  
理由: 前者は鍵盤の上のホイールで +2、後者は鍵盤の上と grid の上で同じ量になることを見る。両方の場所 (x=20 と x=200) で「前 + 2」を見る 1 件の表にすれば、両方の主張がそのまま入る。後者だけだと、どちらも動かない壊れ方では緑のまま。  
代わりに見ているもの: まとめた後の daw_gui/tests/ui/pr_widget.rs:1631::wheel_over_keyboard_scrolls_pitch (x = 20 / 200 の 2 行で before + 2 を見る)  
確かめ方: run.rs のホイールの当たり判定から kbd.contains を外すと x=20 の行が、grid.contains を外すと x=200 の行が、before + 2 と合わずに落ちる

### D. 自明なので消す (捕まえられる不具合が無い)

**83.** `master_fx_chain_survives_serde_roundtrip_and_forward_migrates`  
場所: `daw_gui/src/app_tests.rs:597`  
理由: common の Song を JSON で往復させるだけで、daw_gui のコードを通らない。見ているのは serde の derive と既定値。  
代わりに見ているもの: `app_state/open_stays_clean.rs:98::reopening_master_only_project_does_not_grow_a_ghost_track` (master に plugin を入れて保存し、開き直す)、`common/src/project/native_migration.rs:303` と `common/src/model/tests.rs:1850` (欄がある・無い古い曲)  
確かめ方: master の plugin が保存で消えると、`open_stays_clean.rs:98` が落ちる

**84.** `envelope_roundtrip_notes`  
場所: `daw_gui/src/clipboard.rs:860`  
理由: 手で作った封筒を JSON にして読み戻し、project id と 1 音の高さを見るだけで、中身は serde の derive。実際のコピーの出力を from_json で読むテストと、project id が往復した後の貼り付けの扱いを見るテストがある。高さの値そのものを往復の後に見るのはここだけだが、Note の derive の確認になる。  
代わりに見ているもの: daw_gui/src/handler/notes.rs:396::ノートのコピーはクリップを跨ぐ選択を曲の並びのまま運ぶ、daw_gui/src/handler/clipboard_media.rs:143::copies_from_before_the_song_was_replaced_paste_as_another_project  
確かめ方: from_json が Notes を読めなくなると、notes.rs の let else が panic!("notes payload") で落ちる。source_project_id が落ちると、clipboard_media.rs の assert_eq!(app.paste_source(env.source()), project_id) が落ちる。

**85.** `uniform_struct_is_16byte_aligned`  
場所: `daw_gui/src/video_fx/mod.rs:1280`  
理由: テストの中で余りを足して 4 の倍数にし、その結果が 4 の倍数だと確かめているだけ。製品の uniform の詰め方も shader の struct も見ておらず、必ず成り立つ。  
代わりに見ているもの: daw_gui/tests/ui/video_fx_executor.rs:288::all_catalog_effects_compile_and_run (実 GPU で全効果の pipeline を作って 1 回描く。GPU が無い環境では skip)  
確かめ方: このテストが捕まえられる不具合は無い: (total + tail) % 4 は、param が何個でも 0 になる。製品側の詰め方を壊しても落ちない。

**86.** `view::mixer_strips::tests::strip_fader_top_offset_matches_stack`  
場所: `daw_gui/src/view/mixer_strips.rs:1276`  
理由: 定数 STRIP_FADER_TOP_OFFSET (mixer_strips.rs:968) の足し算を、テストに同じ形で書き写して比べている (CLAUDE.md が特に禁じている形)。実際の描画位置とのずれは、draw_strip の debug_assert (mixer_strips.rs:870) が見ている。消すときは tests/mixer_pan_readout_visual.rs:193 のコメントがこのテストの名前を挙げているので直す。  
代わりに見ているもの: daw_gui/src/view/mixer_strips.rs:870 の debug_assert。Mixer を描くテストが必ず通る (例: daw_gui/tests/ui/mixer_rename.rs、daw_gui/tests/ui/mixer_pan_readout_visual.rs)  
確かめ方: draw_strip の上側に段を足して定数を直し忘れると、Mixer を描くテストが debug_assert の panic で落ちる。消すテストは定数の式しか見ないので、この場合は通ってしまう。

**87.** `widgets::arrangement::tests::is_group_track_returns_true_when_child_exists`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:1572`  
理由: widgets::arrangement::is_group_track (mod.rs:1257) は製品から呼ばれていない。描画と当たりは frame.rs:221 で作る is_group_set を使い、ハンドラは別の group_compose::is_group_track を使う。消すなら製品側の関数も一緒に。  
代わりに見ているもの: なし (使われていない関数)。ハンドラが使う同名の関数は daw_gui/tests/app_state/group_track_lifecycle.rs:126 が見ている  
確かめ方: この関数をどう壊しても、呼ぶ所が無いのでアプリの動きは変わらない。

**88.** `widgets::arrangement::tests::arrangement_track_kind_field_round_trip`、`widgets::arrangement::tests::arrangement_clip_thumbnail_field_round_trip`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:667 と :692` (減る数 2)  
理由: struct の field に値を入れて、そのまま読み返すだけ。製品の関数を 1 つも呼ばない。  
代わりに見ているもの: なし (製品コードを通らない)。サムネイルが実際に描かれることは daw_gui/src/widgets/arrangement/launcher/tests.rs:512 が見ている  
確かめ方: field があればコンパイルの時点で必ず通る。field を消せばビルドが止まるので、テストが捕まえる不具合は無い。

**89.** `widgets::arrangement::tests::track_kind_default_is_audio`、`widgets::arrangement::tests::arrangement_response_default_has_empty_clip_rects`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:525 と :514` (減る数 2)  
理由: Default の値だけを見る。TrackKind は #[default] の印 (mod.rs:194) の写し、ArrangementResponse は Vec::new() を書いた Default (mod.rs:785) の写し。  
代わりに見ているもの: なし (宣言の書き写し)  
確かめ方: 落ちるのは、宣言の #[default] や Vec::new() を意図して書き換えたときだけ。計算の間違いを捕まえる余地が無い。

**90.** `widgets::arrangement::tests::arrangement_view_default_sane`、`widgets::arrangement::tests::arrangement_style_default_sane`、`widgets::arrangement::tests::arrangement_style_has_indent_and_disclosure_defaults`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:495, :505, :1613` (減る数 3)  
理由: 既定の定数が 0 より大きいことなどを見るだけ。ArrangementView::default() は製品では使われず (view_build.rs:259 が全 field を組む)、テストの準備でしか使わない。  
代わりに見ているもの: なし (定数の確認だけ)。寸法が効くことは、当たりとレイアウトのテスト (同 :1601::disclosure_rect_within_name_rect_left_edge、:1737::header_resize_splitter_at_hits_centered_full_height_band など) が見ている  
確かめ方: 落ちるのは、寸法の定数を 0 以下にしたとき、`indent_px` を 32 より大きくしたとき、色の定数を真っ黒にしたときだけ。どれも定数の値の確認で、計算は通らない。32 の上限と色の確認は、消すとどこにも残らない

**91.** `widgets::arrangement::tests::clip_fills_land_on_expected_contrast_side`  
場所: `daw_gui/src/widgets/arrangement/tests.rs:1297`  
理由: テストの中に手で写した色の定数を daw-ui の relative_luminance に渡して、明るい側か暗い側かを見るだけ。製品の style の値を読まないので、テーマの色を変えても気付かない。  
代わりに見ているもの: daw_gui/src/widgets/arrangement/tests.rs:1326::clip_text_color_for_picks_contrast (実際の style の値で文字色を見る)、ui/crates/ui/src/color.rs::relative_luminance_monotonic_and_extremes  
確かめ方: 輝度の計算を壊すと ui 側の relative_luminance のテストが落ちる。文字色の選び方を壊すと :1326 の assert が落ちる。クリップの塗りの定数を変えても、このテストは写しを見ているので落ちない。

**92.** `widgets::piano_roll::tests::rects_intersect_overlapping_returns_true`、`widgets::piano_roll::tests::rects_intersect_disjoint_returns_false`、`widgets::piano_roll::tests::rects_intersect_touching_returns_false`  
場所: `daw_gui/src/widgets/piano_roll/mod.rs:1249` (減る数 3)  
理由: piano_roll::rects_intersect は製品のどこからも呼ばれていない (写しの中を grep して、使うのはこの 3 件だけ)。オーディオエディタの投げ縄が使うのは view/audio_editor.rs:134 の別の同名関数。消すなら製品側の関数も一緒に消すのが筋。  
代わりに見ているもの: なし (使われていない関数なので、代わりは要らない)  
確かめ方: この関数をどう壊しても、呼ぶ所が無いのでアプリの動きは変わらない。よって捕まえられる不具合が無い。


## 3. 消さずに直したもの (件数は変わらない)

どちらも、名前どおりのことを確かめていなかった。直した後、製品を壊して落ちるのを見た。製品の不具合は無かった。

- `daw_gui/src/video_playback.rs:884::active_sources_at_clamps_to_event_end_micros`:
  動画の終わりで止める処理のテストだが、見ている時刻が終わり (4 秒) に届いていない (3.95 秒)。止める処理を消しても通る。
  終わりを越える時刻 (60 BPM の同じ拍 = 7.9 秒) で、ちょうど 4 秒に止まることを見る形に直した。
- `daw_gui/src/smoke_test.rs:469::validate_rejects_all_black`:
  「黒の割合」の判定のテストだが、その前の「色の数」の判定で落ちている。黒の割合の判定を消しても通る。
  色は 1000 種類以上あるが 97% が黒い絵に直した。

## 4. 調べたが、残すもの

- `voicevox_progress.rs:372::lipsync_target_generating_tracks_inflight_set`:
  1 本の口を作り直すだけで全部の口のトラックが「生成中」に見える不具合は、これしか捕まえない。
- `arrangement/tests.rs:1228::beats_per_bar_time_sigs`:
  6/8 や 7/8 のとき、アレンジだけ 1 小節の長さを間違える不具合は、これしか捕まえない。
- `arr_widget.rs` の `alt_click_on_point_deletes_without_resizing_the_lane` と `alt_click_on_a_point_only_deletes_it`:
  まとめると、点の両隣の線が曲がらないことの確認が弱くなる。まとめる手間に見合わない。

## 5. 製品の側で気付いたこと (直していない)

画面や音の動きがおかしくなる不具合は、読んだ範囲では見つからなかった。使われていないものと、古い説明だけ。

- `AppEvent::DeleteSelectedClip` (`daw_gui/src/event.rs:588`) を送る製品のコードが無い。送るのはテスト 1 件 (`launcher_wiring.rs:210`) だけ。
- 使われていない関数: `widgets/piano_roll/mod.rs` の `note_hover_cursor` (:887)。同じく使われていなかった `rects_intersect` (同じファイル) と `is_group_track` (`widgets/arrangement/mod.rs`) は、テストと一緒に消した。
- 使われていない引数: `widgets/arrangement/geometry.rs:452` の `track_index_from_y` の `_lanes_y`。
- 縦横比を保って収める計算が 3 か所にある: `app_types.rs:1352`、`group_compose.rs:324`、`video_compositor.rs:446`。違いは寸法 0 の扱いだけ。
- 古い説明: `ui/crates/ui/src/widgets/reorderable_list.rs` の「アレンジも共有している」、`widgets/piano_roll/run.rs` の範囲ドラッグの「Shift / Ctrl で分岐」。
- テストのコメントに書かれている既知のずれ: ランチャーのループの頭が 1 サンプル遅れる周がある (`launch/launcher_scene_drop_smoke.rs:12`)。
- どのテストからも使われていない `daw_gui/tests/scripts/*.js` が 9 本: chord_audio_detect、chord_playback_audition、export_range_bleed、open_and_play_peaks、open_two_projects、preview_window_close、rec_transport_engine、reopen_same_project、voicevox_key_preview。

## 6. テストの側で見つけた穴 (足すかは別の話)

- ピアノロールの Ctrl / Shift を押したクリックで選択が足されることを、実際のポインタで見るテストが無い。
- 字幕・動画の S 字の fade は真ん中の値しか見ておらず、直線の fade と区別できない (`video_playback.rs:780`)。
- `make_unique.rs:57` は、切り離さなかった側の中身が元のままかを見ていない。
- recovery ファイルを消す時機を見るテストが無い (37 番の名前はそう言っていたが、ファイルを見ていなかった)。

## 7. 全ファイルの表 (見直し前の `daw_gui/tests/`)

単体テスト (`src/` の中の 983 件) は表に入れていない。重なりの調査には入れた。

| まとめた先 | 元のファイル | 件数 | DAW を起動 | 要るもの | 見ていること | 重なり |
|---|---|---|---|---|---|---|
| app_state | `app_state/ara_copy.rs` | 9 | しない | なし | ARA クリップの複製・リンク・貼り付けで modification と編集の写し元 (origins / 眠っている archive) が正しく付くか |  |
| app_state | `app_state/baked_tail.rs` | 2 | しない | なし | 焼いたクリップの隠れた余韻 (tail) と逆再生 |  |
| app_state | `app_state/clip_rename.rs` | 6 | しない | なし | クリップ改名の dirty の付き方と空文字でのクリア (r.md #12 / #15) | 同じファイルの中で 1 件重なる (候補 1) |
| app_state | `app_state/dangling_routes.rs` | 4 | しない | なし | トラック / chain の削除で SC・follower・send・MIDI binding・モジュレーターが同じ undo step で掃除されるか | modulation_arm::deleting_owner_track_removes_its_mod_source_and_routings を包む |
| app_state | `app_state/default_track_names.rs` | 8 | しない | なし | 未命名トラックの表示名と取り込みの名前 (r.md #133) |  |
| app_state | `app_state/device_relocate.rs` | 16 | しない | なし | device の移動・コピー・貼り付けで id / レーン / ARA / vocal の印 / SC が正しく付いていくか (r.md #71, #129) |  |
| app_state | `app_state/dirty_guard.rs` | 26 | しない | なし | 未保存の確認 (終了・タブを閉じる・保存して続行・非同期の保存との競合・Save As の答え) | shutdown_sequence / project_tabs / state_roundtrip_watchdog と 5 件 |
| app_state | `app_state/grid_split.rs` | 9 | しない | なし | グリッドでの分割 (r.md #132) |  |
| app_state | `app_state/group_track_lifecycle.rs` | 4 | しない | なし | グループ化 / 解除の IPC と、インスペクタのチェーンの並べ替え |  |
| app_state | `app_state/history_plugin_state.rs` | 11 | しない | なし | undo / redo で降りる plugin の state を取り寄せてから動かすか |  |
| app_state | `app_state/linked_clip_bounds.rs` | 7 | しない | なし | リンクしたクリップの端の動き (r.md #44) |  |
| app_state | `app_state/load_report.rs` | 5 | しない | なし | 曲を開いたときの欠けた素材の知らせ (r.md #165) |  |
| app_state | `app_state/make_unique.rs` | 3 | しない | なし | Make Unique の範囲と no-op (r.md #14) |  |
| app_state | `app_state/media_stretch.rs` | 6 | しない | なし | 音声の stretch の編集 (r.md #152) |  |
| app_state | `app_state/modulation_arm.rs` | 7 | しない | なし | 変調の割り当て待ち (◉) の 1 回きりの接続と解除、param の表示名 (r.md #78 / #72) | dangling_routes と 1 件、同じファイルの中で 1 件 |
| app_state | `app_state/modulation_bypass.rs` | 1 | しない | なし | モジュレーターのバイパス (r.md #115) |  |
| app_state | `app_state/modulation_follower_edit.rs` | 3 | しない | なし | follower の設定の編集 (r.md #88) |  |
| app_state | `app_state/modulation_id_hygiene.rs` | 4 | しない | なし | モジュレーターの id の張り替えと孤児の掃除 (r.md #89) |  |
| app_state | `app_state/native_edit.rs` | 10 | しない | なし | 内蔵 device の編集・送信・undo・SC 試聴 (r.md #129, #151) |  |
| app_state | `app_state/native_rack.rs` | 9 | しない | なし (UiHost::no_redraw。GPU は使わない) | 内蔵ラックの操作を headless の build_root 越しに見る |  |
| app_state | `app_state/open_stays_clean.rs` | 7 | しない | なし (common/tests/fixtures/v38_strips.daw を CARGO_MANIFEST_DIR から読む) | 曲を開いただけでは未保存にならない / 直しが入ったときは未保存になる (r.md #9) | 同じファイルの中で 1 件重なる |
| app_state | `app_state/overlay_edges.rs` | 13 | しない | なし | 画像・映像・音声クリップの端と fade |  |
| app_state | `app_state/parallel.rs` | 12 | しない | なし | Parallel (chain) の作成・解除・運搬・分割 (r.md #110 / #112 / #114) |  |
| app_state | `app_state/pending_state_queue.rs` | 5 | しない | なし | plugin state の取り寄せ待ちの列と、保存の写しを取る時機 | dirty_guard::save_with_plugins_waits_for_states_then_quits と 1 件 |
| app_state | `app_state/picker_insert.rs` | 3 | しない | なし | picker で足した plugin の挿し先 |  |
| app_state | `app_state/plugin_dirty.rs` | 18 | しない | なし | plugin の窓での変更の検出と、終了・保存・autosave での取り直し (r.md #160) |  |
| app_state | `app_state/plugin_load_failure.rs` | 4 | しない | なし | plugin の読み込み失敗で待ちが解けるか |  |
| app_state | `app_state/project_tabs.rs` | 34 | しない | なし (一部は headless の build_root を描く。GPU は使わない) | プロジェクトのタブ (切り替え・閉じる・終了・タブ間の写し・押したままの鍵盤・ファイル選択の答え) |  |
| app_state | `app_state/range_edit.rs` | 41 | しない | なし | 範囲の編集 (削除・結合・ミュート・ナッジ・複製・貼り付け・セルのループの伸び・時間の操作) | 同じファイルの中で 1 件重なる |
| app_state | `app_state/render_wait.rs` | 11 | しない | なし | plugin の読み込み・取り寄せを待ってから書き出し / 解析 / bounce を始めるか | state_roundtrip_watchdog::plugins_reinit_done_passes_export_gate_and_fires_export_wav の主な主張を含む |
| app_state | `app_state/rescue.rs` | 7 | しない | なし | compositor が落ちたときの控えの書き出し |  |
| app_state | `app_state/shutdown_sequence.rs` | 10 | しない | なし | 終了の手順 (子への送信の順序・終了中の遮断・完了待ちと期限) (r.md #61) | 同じファイルの中で 1 件。dirty_guard の終了の 2 件を包む |
| app_state | `app_state/song_refs.rs` | 10 | しない | なし | 削除・undo の後に session 側の参照 (選択・待受・MIDI learn・開いたパネル) が残らないか |  |
| app_state | `app_state/split_fidelity.rs` | 9 | しない | なし | 分割した片が元と同じ結果を出すか (読み上げ・歌唱・音声・ARA) (r.md #132) |  |
| app_state | `app_state/state_roundtrip_watchdog.rs` | 10 | しない | なし | plugin host の無応答からの脱出と、書き出し中のイベントの遮断 | render_wait と 1 件 (まとめる候補) |
| app_state | `app_state/subtitle_clips.rs` | 8 | しない | なし | 字幕は 1 クリップに 1 つ |  |
| app_state | `app_state/sync_flush.rs` | 2 | しない | なし | 1 フレームの編集が LoadSong 1 回にまとまり、再生の前に最新が届くか |  |
| app_state | `app_state/track_delete.rs` | 19 | しない | なし | Delete の対象の面の決まり方とトラックの削除・選び直し (r.md #43) | 同じファイルの中で 3 件重なる |
| app_state | `app_state/track_enable.rs` | 12 | しない | なし | トラックの無効化 / 有効化で plugin を降ろす・載せる順序 (r.md #131) |  |
| app_state | `app_state/track_reparent.rs` | 3 | しない | なし | 親の付け替えが依存の循環を作らないか |  |
| app_state | `app_state/transform_edit_regress.rs` | 3 | しない | なし | Transform の編集で歌を合成し直さない / ドラッグが 1 undo / 録音中の歌の送り方 (r.md #27, #28) |  |
| app_state | `automation_clip_zoom.rs` | 12 | しない | なし | Z / R / X (選択へズーム、ループ、全体表示) の AppData の状態の進み方 | ファイル内の 1 件を candidates に記載 |
| app_state | `import_drop_midi.rs` | 10 | しない | なし (SMF は tempdir に作る) | MIDI ファイルの取り込みを AppEvent::ImportMidi から流し、トラック/クリップの配置、テンポ/拍子の採用、曲の長さ、undo、セルへの配置を見る | SMF の解析は src/midi_import.rs の単体テスト (層が違う)。ランチャーの着地先の幾何は import_drop_launcher.rs (WAV と view の層) |
| app_state | `import_drop_track.rs` | 6 | しない | なし | ドロップ先の指定ごとの新規トラックの位置とクリップ (r.md #31) | 同じファイルの中で 1 件重なる |
| app_state | `launcher_wiring.rs` | 62 | しない | なし | AppData::handle_event でランチャーの全操作を行い、Song の変化と送る AudioCommand を見る | ファイル内の 1 組を candidates に記載 |
| app_state | `loop_region.rs` | 3 | しない | なし | ループの変更は dirty / undo に入らず engine へ届くこと、時間の編集に付いていくこと | common/src/model/tests.rs::loop_region_follows_the_time_it_covers は純関数の層 (apply_ripple の場合分け)。 |
| app_state | `loudness_analysis.rs` | 9 | しない | なし | ラウドネス解析のイベントの流れ・範囲の選び方・中止 (r.md #54) |  |
| app_state | `note_nudge_lock.rs` | 25 | しない | なし | トラックの編集ロックの効力と、カーソルキーのノート編集 (移動/長さ/音程、集合クランプ、通り抜け、undo のまとめ) を handler で見る | src/view/root.rs::arrow_key_nudges_the_selected_note / held_arrow_applies_every_repeat_in_the_frame / arrow_do… |
| app_state | `playhead_nav.rs` | 6 | しない | なし | Home / End キーの移動先、2 度押しのトグル、横スクロール (r.md #10) |  |
| app_state | `recent_persistence.rs` | 2 | しない | なし | 最近使ったファイルの一覧が渡した置き場に書かれ、置き場が無ければ書かれないか |  |
| app_state | `reconcile_slot_diff.rs` | 8 | しない | なし | 純関数 compute_slot_reconcile_actions (Song と host の差分 → 載せる / 降ろす) | 同じファイルの中で 4 件重なる |
| app_state | `record_transport.rs` | 19 | しない | なし (engine の応答は Tick などで模す) | 録音とトランスポートの状態遷移と IPC (count-in、パンチイン/アウト、停止の観測、take の undo、焼く/書き出す/解析で録音を終える、タブをまたぐ場合) | 同じファイルの中 (候補を参照) |
| app_state | `select_all_tiers.rs` | 4 | しない | なし | Ctrl+A を押すたびに選択が段階的に広がること |  |
| app_state | `theme_switch.rs` | 4 | しない | GPU: 使わない (0 個)。なし | テーマの切り替えと保存、消えたテーマの扱い | theme::tests の resolve の検査は themes_dir が None の経路、こちらは Some の経路 |
| app_state | `track_gain_boost.rs` | 2 | しない | GPU: 使わない (0 個)。なし | トラックとマスターの音量が +6dB まで保たれる (r.md #11 の回帰) |  |
| app_state | `view_state.rs` | 7 | しない | なし | 表示状態 (ズーム/スクロール/段/ループ/エディタ窓/インスペクタの開閉) の snapshot と restore、クリップごとの記憶 |  |
| app_state | `virtual_keyboard.rs` | 9 | しない | なし | PC キーの仮想鍵盤: カーソルトラックへの発音/消音の IPC、オクターブ/ベロシティ、閉じたときの消音、録音への書き込み | キーと音の対応は src/virtual_keyboard.rs::両段の_c_が揃っている と一部重なるが、対応表の純関数と発音の IPC で層が違う |
| app_state | `voicevox_cell_focus.rs` | 8 | しない | なし (VOICEVOX エンジンにも繋がない) | セルの歌の合成順・移調・録音中の bounce・口パクの孤児の掃除 (r.md #87, #130) |  |
| app_state | `voicevox_progress.rs` | 14 | しない | なし (VOICEVOX エンジンにも繋がない) | 歌の合成と口パクの進み具合の状態、書き出しがそれを待つか (r.md #75) | src/handler/voicevox/lipsync/tests.rs と 1 件、同じファイルの中で 1 件 |
| launch | `audio_device_smoke.rs` | 3 | する | 通常の 2 件はなし。 | 出力・入力デバイスの切替、開き直し、入力の取りこぼし 0、エンジン作り直し後もプラグインの遅れの報告が届くこと。 |  |
| launch | `audio_rec_smoke.rs` | 7 | する | なし (合成デバイス) | 録音を通しで見る (古い版の project、ランプ波の取りこぼし、ループ録音、ループバック、先読み、締め切り、焼き込み)。約 74 秒 |  |
| launch | `chord_follow_audio.rs` | 1 | する | なし | オーディオクリップのコード追従を、書き出した WAV の音程 (零交差) で確かめる |  |
| launch | `chord_smoke.rs` | 1 | する | なし | コードトラックの Place / 上書き / SetChord / 追従 (Parallel・Narrow・全体 Off) / ノート化 / 抽出 / 移動 / 移調を event… | 部品ごとには common/src/model/chord_ops.rs、common/src/chord_follow/tests.rs、common/src/chord_voicing.rs::chords_surv… |
| launch | `clip_label_display_smoke.rs` | 1 | する | なし | 歌詞つき MIDI クリップの表示名 (明示名が歌詞より優先、無名なら歌詞、改名に追従)。#69 の回帰。AppData だけ | daw_gui/src/view/arrangement_view.rs::clip_display_label_priority |
| launch | `clip_rename_smoke.rs` | 1 | する | なし | クリップ名の改名、上書き、前後の空白、空と空白だけでのクリア、クリア後の再改名。AppData だけ | daw_gui/tests/app_state/clip_rename.rs::rename_to_different_name_is_dirty と ::rename_to_empty_clears_name_and_… |
| launch | `device_chain_smoke.rs` | 1 | する | なし | 読み込んだデバイスの並びと port、トラック間の移動・並べ替え・コピー・複数選択の移動の後の並び。AppData だけ | 移動・並べ替え・コピーは daw_gui/tests/app_state/device_relocate.rs、parallel.rs、native_rack.rs と一部重なる。 |
| launch | `fm4_smoke.rs` | 4 | する | なし | 内蔵 FM4 の書き出しとつまみ・undo、鳴っている声の画面表示、バイパス中に終わったノートの消音、焼き込みに余韻が混ざらないこと |  |
| launch | `follow_global_smoke.rs` | 1 | する | なし | ランチャーのセルが曲の再生に合わせるか (440 / 880 Hz のセルの保持、次の境界、エンジン作り直し、書き出し)。約 10.6 秒 |  |
| launch | `glue_bake_parity.rs` | 1 | する | なし | Glue / Bounce の前後でラウドネスが同じこと (フェーダー、master fx、Parallel、セル、複数トラックと undo ほか 13 節) | split_glue_smoke の Glue の側と一部重なる |
| launch | `launcher_scene_drop_smoke.rs` | 1 | する | なし | シーンをアレンジに落とした後の書き出しが、シーンを撃ったときと同じ波形になること (5 通り) |  |
| launch | `launchpad_session_smoke.rs` | 1 | する | なし | 仮想の Launchpad のバイト列から、セル・LED・矢印・Quantise・Clear・Mute・フェーダー・undo・設定の保存まで |  |
| launch | `loudness_analysis_smoke.rs` | 1 | する | なし | 空の曲の範囲・全曲のラウドネス解析の往復 (総フレーム数、測定長、無音は null) | 往復そのものは glue_bake_parity と native_chain_smoke も通す。範囲の算術は daw_audio/src/export.rs の RenderWindow::resolve のテスト。 |
| launch | `native_chain_smoke.rs` | 1 | する | なし | 内蔵 Comp の GR、SC Listen、書き出しに Listen / Δ が乗らないこと、Limiter、Auto Filter。約 11 秒 |  |
| launch | `note_overlap_smoke.rs` | 1 | する | なし | ノートを描く・動かすと、同じ高さの既存のノートが切れ、別の高さは残ること。AppData だけ | 純関数は common/src/model/note_overlap.rs::tail_overlap_trims_existing_tail / ::different_pitch_untouched と note_l… |
| launch | `project_tabs_smoke.rs` | 1 | する | なし | プロジェクトのタブごとに再生・停止・位置が独立していること |  |
| launch | `scale_smoke.rs` | 1 | する | なし | スケールの設定と解除、描く・動かすときの吸着、Quantize、スケールの無いときは何もしないこと。AppData だけ | 動かすときの吸着は pr_widget.rs にもある。SetScaleAtPlayhead / ClearScaleChanges を通すのはここだけ |
| launch | `settings_smoke.rs` | 1 | する | なし (合成デバイス) | 設定の窓の状態と app_config.json への保存、デバイス一覧の往復、切替後の状態 |  |
| launch | `split_glue_smoke.rs` | 1 | する | なし | オーディオクリップをホバー位置で割り、Glue で 1 クリップ・1 event に焼き込むこと | Glue の側は glue_bake_parity (1 クリップ、長さ 4.0、1 event)。割る側は app_state/overlay_edges.rs と range_edit.rs。 |
| launch | `split_glue_video_smoke.rs` | 1 | する | なし | 映像クリップを割ると同じ中身の 2 つの窓になり、Glue で元の 1 event に戻ること (v42、r.md #132)。AppData だけ | 割る側は daw_gui/src/video_playback.rs::分割した映像は分割前と同じ時刻と_fade_を映す。映像の Glue が 1 event に戻ることを見るテストは他に見つからない |
| launch | `track_duplicate_smoke.rs` | 1 | する | なし | グループの独立複製の挿入位置・親の付け替え・中身の独立と、リンク複製の中身の共有 (r.md #30)。AppData だけ | 親の付け替えと中身の共有・独立は daw_gui/src/app_tests.rs の track_duplicate_tests。挿入位置 (元のグループの直下、後ろのトラックが下がる) はここだけ |
| real | `lv2_real.rs` | 1 | する | 実物のプラグイン: DAW01_TEST_LV2_MDA (dev shell が渡す)。#[ignore] ではない | 実物の LV2 音源 (mda) を読み込んで書き出し、音が出ること |  |
| real | `pdc_real_vst3.rs` | 1 | する | 実物のプラグイン: DAW01_TEST_VST3_MCENTER (make test-real-vst3) | 実物の VST3 (MCenter) を挿して再生し、PDC の経路で dispatch が進むこと。#[ignore] |  |
| real | `plugin_dirty_real_vst3.rs` | 1 | する | 実物のプラグイン: DAW01_TEST_VST3_MCENTER (make test-real-vst3) | 実物の VST3 で、触っていなければ未保存にならず、触れば未保存になること。#[ignore] | 合成の版は daw_gui/tests/app_state/plugin_dirty.rs (実物の挙動を見る層が違うので重複ではない) |
| real | `real_launchpad.rs` | 1 | しない | 実機の Launchpad Pro MK3 | 実機の Launchpad Pro MK3 との MIDI の往復。#[ignore] |  |
| real | `sidechain_real_vst3.rs` | 1 | する | 実物のプラグイン: DAW01_TEST_VST3_MCOMPRESSOR (make test-real-vst3) | 実物の VST3 (MCompressor) のサイドチェインが書き出しに効くこと。#[ignore] |  |
| ui | `about_visual.rs` | 1 | しない | GPU: 使う。1 回の実行で device 1 個 (作れなければ黙って skip して ok) | About 窓を開くと描かれ、3 つのタブに本文が出る (pixel) | view::about::tests は文面だけを見る (層が違う) |
| ui | `arr_widget.rs` | 72 | しない | なし | アレンジ widget に実ポインタのフレーム列を流し、クリップ / セクション / オートメーションのレーンと点 / トラックヘッダ / ランチャーの帯の操作結果と描画 Scen… | automation_hover_visual.rs::alt_hover_on_the_curve_does_not_erase_it が 1 件と重なる。ファイル内の重なりは candidates を参照 |
| ui | `arrange_fit_layout.rs` | 3 | しない | なし | 全体表示 (Fit) の後に行の下端が lanes の下端と揃うこと、帯の縦の並び (r.md #63 / #157) | automation_clip_zoom.rs::fit_は全行の高さ合計を_lanes_高さに一致させる と題材は同じだが、あちらは AppData の計算、こちらは widget の実配置で層が違う |
| ui | `auto_filter_panel.rs` | 7 | しない | GPU: `shots` 1 件だけ使う。device 1 個 | 内蔵 Auto Filter の浮かぶ画面と Rack Par のつまみ・図の点・種類・Listen | view/auto_filter/graph.rs の単体テストは図の計算だけ (層が違う) |
| ui | `automation_editor.rs` | 33 | しない | GPU: 曲線と点が両テーマで見える の 1 件だけ (無ければ skip して緑)。残り 32 件は不要 | Automation Editor の開閉、点の追加/移動/選択/削除/曲げ/メニュー/数値入力/コピー、Esc の順、両テーマの見え方 | 表示範囲の clamp は src/handler/automation_editor.rs、貼り付けの線の形は src/handler/automation_points_clipboard.rs (どちらも純関数か別… |
| ui | `automation_hover_visual.rs` | 5 | しない | GPU: single_stroke の 2 件は丸ごと必須 (無ければ skip して緑)、alt_hover_on_the_curve … | r.md #73: Alt hover / 曲げている最中のオートメーション曲線が消えない・見える・1 本に見えることを Scene と画素で見る |  |
| ui | `camera_lane_widget.rs` | 5 | しない | なし | カメラの帯のポインタ操作とショートカット |  |
| ui | `chain_split_click.rs` | 4 | しない | GPU: 使わない (0 個)。なし | Parallel の Split dropdown を使った後も chain 行の M/S が押せる (r.md #112 の回帰) |  |
| ui | `chord_band_visual.rs` | 3 | しない | GPU: 1 件は必須 (無ければ skip して緑)、the_extract_dialog_draws_* は画像の保存だけ GPU、up… | コードの箱の文字が両テーマで読めるか (画素)、抽出ダイアログの一覧の前後関係 (Scene)、選んだ箱の ↑↓ 移調 (build_root) |  |
| ui | `chord_band_widget.rs` | 14 | しない | なし (MIDI ファイルは tempdir に作る) | アレンジのコード帯の操作 (箱の移動/複製/伸縮/範囲選択、トラックへ運ぶ、クリップや MIDI ファイルを落とす、見出し、抽出ダイアログ) | 置く前の箱を開く所だけ chord_popup.rs::choosing_a_chord_places_the_draft と近い (長さ 4 拍を見ているのはこちらだけなので重複ではない) |
| ui | `chord_popup.rs` | 9 | しない | なし | コードのポップアップの操作 (名前を打つ/←→/Tab/↑↓/Enter/Esc/鍵盤で弾く) を本番の shortcut map で通す | 同じファイルの中 (候補を参照) |
| ui | `clip_menu.rs` | 7 | しない | なし | build_root を通したクリップ / セルの右クリックメニューと F2 の改名 |  |
| ui | `dirty_guard_click.rs` | 3 | しない | GPU: 使わない (0 個)。なし | 終了時の保存確認にボタン・Y/N で答えられる | app_state/dirty_guard・project_tabs は event 層 (層が違う) |
| ui | `fm4_panel.rs` | 24 | しない | GPU: `shots` 1 件だけ使う。device 1 個 | 内蔵 FM シンセの Rack Par と浮かぶ画面、focus、プリセットの保存・読み込み | view/fm4/{algorithm,envelope,sound}.rs の単体テストは計算だけ (層が違う) |
| ui | `font_picker.rs` | 9 | しない | GPU: 使わない (0 個)。なし | フォントピッカーの絞り込み・カーソル・一覧の送り・確定 | app_state/subtitle_clips.rs は仮の書体の表示と確定 (別の主張)。ファイル内の重なりは候補を参照 |
| ui | `import_drop_launcher.rs` | 7 | しない | なし (UiHost::no_redraw。GPU は使わない) | ランチャーの帯へのファイルの drop の着地先を、本物の arrangement_view::draw で見る (r.md #93) |  |
| ui | `inspector_bands.rs` | 27 | しない | GPU: 使わない (0 個)。なし | インスペクタの帯の開閉・幅・対象・各欄 (r.md #158) | app_state/view_state.rs:118-158 と帯の折りたたみの保存が一部だけ重なる (dirty・undo・旧ファイルの既定はこちらだけ) |
| ui | `inspector_visual.rs` | 1 | しない | GPU: 使う。device 1 個 | インスペクタの多数の状態を PNG に撮る目視用。assert は PNG が書けたことだけ |  |
| ui | `lane_height_cap.rs` | 2 | しない | なし | 保存済みの巨大なレーン高がペインに収まること、Fit 後の高さが表示状態に保存されること |  |
| ui | `launcher_header_click.rs` | 14 | しない | なし | シーン見出しとランチャーの帯の当たり判定、ドラッグ、ゴースト |  |
| ui | `launcher_scene_drop.rs` | 12 | しない | なし | シーンをアレンジへ落としたときの曲の変化 (1 件は build_root で実際にドラッグ) |  |
| ui | `launcher_thumbnail_visual.rs` | 1 | しない | GPU (wgpu の offscreen。無ければ skip) | セッションだけにある画像セルのサムネイルが pixel で出ること (r.md #94) | daw_gui/src/view/launcher/tests.rs に同じ題材の単体テストがあるが view 層で、pixel は見ない |
| ui | `loudness_report_visual.rs` | 1 | しない | GPU: 使う。device 1 個 | ラウドネス窓の描画と、走査中の暗転 (pixel) | view/loudness_report.rs の単体テストは計算と文字列 (層が違う) |
| ui | `master_native_blocks_visual.rs` | 4 | しない | GPU: 使わない (0 個。名前に visual と付くが Scene を読むだけ)。なし | マスターパネルの組み込みブロックの並びと hover (Scene を読む) |  |
| ui | `master_panel_visual.rs` | 2 | しない | GPU: 使う。device 2 個 (1 件 1 個) | マスターパネルの各メーターの描画とライトテーマ (pixel) |  |
| ui | `mixer_launcher_visual.rs` | 4 | しない | GPU (3 件、無ければ skip。矢印の 1 件は不要) | Mixer のランチャー格子の描画 (dark / light、レーンの列、枠、スクロール追従) |  |
| ui | `mixer_native_band_visual.rs` | 5 | しない | GPU: `eq_カーブは帯の背景に沈まない` 1 件だけ使う。device 1 個 | Mixer の strip にある Comp / EQ の帯の表示と操作 |  |
| ui | `mixer_pan_readout_visual.rs` | 4 | しない | GPU: 2 件が使う。device 2 個 (残る 2 件は Scene だけ) | pan の数値の位置と、ノブの可動範囲外の色 (r.md #62 の回帰) |  |
| ui | `mixer_rename.rs` | 11 | しない | GPU: 使わない (0 個)。なし | Mixer の strip 名をその場で改名する操作 | app_state/default_track_names・track_delete::inline_rename_suppresses_the_delete_surface は event 層 (層が違う) |
| ui | `native_rack_visual.rs` | 11 | しない | GPU: 使わない (0 個。名前に visual と付くが不要)。なし | Rack の内蔵 device の行・Par・EQ の点・オフの表示・コントラスト (Scene を読む) | app_state/native_rack.rs は event 層 (層が違う) |
| ui | `param_gesture_surfaces.rs` | 15 | しない | GPU: 使わない (0 個)。なし | どの面のつまみでも 1 操作が undo 1 回になり、所有する面が正しい | view/param_gesture.rs・scrub_gesture.rs の単体テストは状態機械だけ (層が違う) |
| ui | `plugin_picker_cursor.rs` | 9 | しない | GPU: 使わない (0 個)。なし | プラグインピッカーのカーソルの移動・端・リセット・確定 | app_state/picker_insert.rs は挿入先、app_state/native_rack.rs::picker_lists_native_devices_first_and_filters_them は… |
| ui | `pr_widget.rs` | 62 | しない | なし (Scene までで、画素は描かない) | ピアノロール widget に実ポインタ・キーのフレームを流し、描く/動かす/伸縮/右ドラッグ削除/範囲選択/下段レーン/ルーラー/ホイール/コード帯の結果を AppData で見… | 同じファイルの中 (候補を参照)。純関数の層は src/widgets/piano_roll/mod.rs の note_hit_* / lane_* (層が違うので重複ではない) |
| ui | `resource_panel_move.rs` | 1 | しない | GPU: 使わない (0 個)。なし | リソースパネルをドラッグで動かせ、外を押しても閉じない |  |
| ui | `right_column_layout.rs` | 6 | しない | GPU: PNG を書くためだけに使う。 | 右カラムの段の並びと境目のドラッグ | view::right_column::tests は純関数の算術 (層が違う) |
| ui | `settings_window.rs` | 10 | しない | GPU: 2 件が使う。device 2 個 | 設定窓のクリック・配置・文字切れ・カテゴリの保存 | settings_smoke.rs は起動した DAW で見る (層が違う)。theme_switch.rs:117 と一部重なる (候補を参照) |
| ui | `theme_visual.rs` | 1 | しない | GPU: 使う。device 1 個 | dark / light で画面全体の明るさと clear 色が変わる (pixel) |  |
| ui | `video_fx_executor.rs` | 9 | しない | GPU: 9 件すべて使う。device 9 個 (1 件 1 個) | 映像効果の shader を実際に描いた pixel の検査 | src/video_fx/mod.rs の単体テスト 4 件は読んでいない。ファイル内の重なりは候補を参照 |
| ui | `vis_figures.rs` | 3 | しない | GPU: 使う。device 2 個 (`gallery` も回すと +1)。 | 図形の可視化の描画 (うち `gallery` は #[ignore] の目視用) |  |
| wayland | `editor_in_main.rs` | 3 | する | Wayland (make test-wayland の sway headless)、GPU、Xwayland、ES_VPTR、DAW01… | 本体の中に出すプラグインのエディタの表示・操作 (画素の比較と仮想ポインタ)。全部 #[ignore] |  |
| wayland | `screen_export_camera.rs` | 4 | する | Wayland (make test-wayland)、GPU、ffmpeg コマンド、任意で DAW01_KEEP_OUT | DAW 画面の書き出しと窓で、カメラのショット、メーター、FM4 の画面が動くこと。全部 #[ignore] |  |
| wayland | `screen_export_editor.rs` | 1 | する | Wayland、GPU、ffmpeg コマンド、DAW01_TEST_LV2_X42、任意で DAW01_EDITOR_PLUGIN / D… | 書き出した DAW 画面の中のプラグインのエディタが音に合わせて動くこと。#[ignore] |  |
| wayland | `screen_fx.rs` | 2 | する | Wayland、GPU、ffmpeg コマンド、任意で DAW01_KEEP_OUT | マスターの画面効果が書き出しの UI にだけ掛かり重ねた絵には掛からないこと、窓では切り替えたときだけ見えること。#[ignore] |  |
| wayland | `wayland_clipboard.rs` | 1 | しない | Wayland (WAYLAND_DISPLAY があり DISPLAY が無いこと)、wl-copy / wl-paste | Wayland のクリップボードを wl-copy / wl-paste とやり取りできること。#[ignore] |  |
| wayland | `wayland_dnd.rs` | 3 | する | Wayland、GPU、ES_VPTR、WL_HEADLESS_DIR、wtype、dragon-drop | ほかのアプリからのファイルのドロップ、クリップを外の窓へ運ぶこと、2 つ目の起動が 1 つ目へ activation token を渡すこと。#[ignore] |  |
| wayland | `wayland_smoke.rs` | 1 | する | Wayland (ext_foreign_toplevel_list_v1)、grim、GPU、fixtures/smoke_test.mp… | --smoke-test で動画のプレビューが描かれていること (grim で撮る)。#[ignore] |  |
