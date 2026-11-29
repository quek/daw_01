//! handler::project — New/Open/Save/dirty-guard + plugin reconcile + undo/redo
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。 autosave /
//! recovery は `handler::recovery`。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use common::model::Song;
use common::plugin_format::PluginFormat;
use common::protocol::{AudioCommand, PluginCommand};

impl AppData {
    /// **Song スコープ状態の破棄チョークポイント。**
    ///
    /// `Song` 内の id (`Track::id` / `PluginInstance::id` / `AudioSourceId` /
    /// `ImageSourceId` / `VideoSourceId` / `ModSource::id` / `ClipKey` …) も
    /// `(track_id, device_index)` のような位置キーも、**その Song の中でしか
    /// 意味を持たない名前**である (`IdAllocators` は project ごとに 1 から
    /// 再採番する)。したがって別プロジェクトを開いた瞬間、それらを key にした
    /// 派生キャッシュ・選択・UI 状態は **全部無効**になる。id 空間が重なるので、
    /// 放置すると「解決に成功してしまう」= 前 project の対象に対して操作が
    /// 走る (前の曲の波形が出る / 選んでいないクリップが消える / 掴めない
    /// ノートができる、等)。
    ///
    /// 個別に思い出して消す方式は破綻する (実際、`voicevox_metadata_sent` だけが
    /// 消され、他は消されずに残っていた)。**Song を差し替える経路はここを通す**
    /// こと。GPU テクスチャなど renderer を必要とするものは AppData から解放
    /// できないので、[`Self::project_generation`] を bump して runner 側に
    /// 解放させる。
    ///
    /// 破棄は 2 段。**(A)** 参照系 (選択 / アンカー / 開いているエディタの対象 /
    /// 子プロセス帳簿) は Song を差し替えた時点で常に無効 — 同じ project の
    /// 別スナップショット (保存版に戻す / recovery 復元) でも clip / point の
    /// id 構成は乖離しうる。**(B)** decode 済みメディア (音源 / 画像 / 動画 /
    /// GPU テクスチャ) は「id + 実体」で同一性が決まるので、`project_id` が
    /// 変わったときだけ捨てる (同 project の読み直しで再 decode しない)。
    pub(crate) fn reset_song_scoped_state(&mut self) {
        // r.md #51: 走っているものを畳む。 録音セッションを閉じないと、新しい曲で
        // Rec が点灯したまま (かつ engine 側は曲末 auto-stop が抑止されたまま) になる。
        // モニター音も、新 Song に無い track id 宛の note-off が残らないよう全部止める。
        //
        // ここは **Song 差し替えの後**に呼ばれる (`after_song_replaced`) ので、
        // 押しっぱなしノートの長さ確定は先に捨てる — 対象の Song はもう無く、
        // 同じ id が新 Song の別ノートに当たりうる。
        self.cur.recording.midi_recording_active_notes.clear();
        // r.md #157: 鍵盤で弾いている途中の和音 (帯の録音の頭の拍) も同じ理由で先に捨てる。
        self.reset_chord_tools_for_new_song();
        self.stop();
        // r.md #121: ホーム (Space が再生を始める位置) は旧 Song の拍なので捨てる。
        self.cur.transport.home_beat = None;
        self.silence_monitor_notes();
        // r.md #67: カーソルキーの試聴音も止める (旧 Song の track id 宛の note-off が
        // 新 Song で宙に浮かないよう、モニター音と同じ扱いにする)。
        self.expire_nudge_audition(true);

        // ---- (A) Song を差し替えたら常に無効になるもの --------------------
        // 同じ project の別スナップショット (保存版に戻す / recovery 復元) でも
        // clip / point の id 構成は乖離しうるので、参照系は無条件に捨てる。
        //
        // -- 選択 / アンカー (ClipKey・track_id・lane_id・point index) -------
        // 解決できてしまうので、残すと Delete / Cut が非選択対象に当たる。
        self.cur.selection.selected_track_ids.clear();
        self.cur.selection.selected_section_ids.clear();
        self.cur.selection.selected_scene_ids.clear();
        self.cur.selection.selected_automation_clips.clear();
        self.cur.selection.selected_automation_points.clear();
        self.cur.selection.time = None;
        self.cur.selection.range_anchor = None;
        self.cur.selection.selected_launcher_cells.clear();
        self.cur.selection.launcher_cell_anchor = None;
        // r.md #87: ランチャーの一時状態も Song スコープの id を持つ
        // (フォーカス行 / Learn 待ちの宛先 / rename 中の列 / engine の走行状態)。
        // 捨てる規則は `LauncherUiState::reset_song_scoped` が持つ。
        self.cur.launcher.reset_song_scoped();
        // (`time = None` が範囲の SSoT を既に捨てている。 ノート / audio event の
        // 選択はそこから導出されるので、追加で clear する口は要らない。)
        // r.md #71 (プラグインのコピー / 移動): device 選択も project スコープ。
        self.cur.selection.selected_device_ids.clear();
        self.cur.selection.device_anchor = None;
        self.cur.selection.track_anchor = None;
        self.cur.selection.section_anchor = None;
        self.cur.selection.scene_anchor = None;
        self.cur.selection.automation_point_anchor = None;
        self.cur.selection.automation_clip_anchor = None;
        self.cur.selection.last_edit_select = None;
        // r.md #157: コードの箱の選択 / ポップアップ / メニュー (箱の id は曲ごとに 1 から振る)。
        self.cur.selection.selected_chord_ids.clear();
        self.cur.selection.chord_anchor = None;
        self.cur.peph.chord_band.reset_song_scoped();
        // 開いている色ピッカー / メニュー / 改名の宛先 (track / clip / section / chord / chain の id)。
        // 残すと、選んだ色や名前が新しい曲の同じ id の別の対象に付く。
        self.close_color_picker();
        self.cur.peph.clip_create_menu = None;
        self.cur.peph.section_menu = None;
        self.cur.peph.send_picker = None;
        self.cur.peph.renaming_chain = None;
        self.cur.peph.track_rename_id = None;
        self.cur.peph.section_rename_id = None;
        self.cur.peph.clip_rename = None;

        // -- 開いているエディタ / インスペクタの対象 ------------------------
        // `audio_editor_clip` は positional `ClipKey` なので、開いたままだと
        // 新 project の track[i].clip[j] を編集対象にしてしまう。
        self.cur.peph.audio_editor_clip = None;
        self.cur.peph.automation_editor_clip = None;
        self.cur.peph.automation_editor_hover_beat = None;
        self.cur.peph.automation_editor_px_per_beat = None;
        self.cur.peph.editing_automation_point = None;
        self.cur.peph.armed_mod_source = None;
        self.cur.peph.expanded_mod_sources.clear();
        // `A` キー / MIDI Learn の的も前の曲の id (device / track / 変調) を指す。残すと新しい曲の
        // 同じ id の別の対象にレーンや binding が付く。
        self.cur.peph.last_touched_param = None;
        self.cur.recording.midi_learn_target = None;
        // r.md #129: Par の実測高は device id keyed の session 値 (開閉は ViewState が運ぶ)。
        self.cur.peph.rack_panel_heights.clear();
        // SC Listen は聴き方の都合で Song に書かない。新しい曲の device を指さないよう、LoadSong
        // より先に届く解除を送る (§10.14)。
        self.set_sc_listen(None);
        // r.md #151: Δ (差分試聴) も同じ扱い (立っていたときだけ解除を送る)。
        if !self.cur.peph.delta_devices.is_empty() {
            self.set_delta_devices(Vec::new());
        }
        // r.md #161: フォローアクションの全体 off も聴き方の都合で、プロジェクトを開くと常に on
        // (off だったときだけ、LoadSong より先に届く on を送る)。
        if !self.follow_actions_enabled() {
            self.set_follow_actions_enabled(true);
        }

        // -- track_id / ClipKey keyed の表示設定 ----------------------------
        // ViewState を持たない旧 .daw では `restore_view_state` が早期 return
        // するので、ここで消さないと前 project の値が適用され続ける。
        self.cur.view.locked_pr_tracks.clear();
        self.cur.view.expanded_automation_tracks.clear();
        self.cur.view.hidden_automation_lanes.clear();
        self.cur.view.track_row_overrides.clear();
        self.cur.view.multi_clip_view_key.clear();
        self.cur.view.collapsed_groups.clear();
        self.cur.view.open_rack_panels.clear();
        self.cur.view.inspector_folds = crate::state::inspector_view::InspectorFolds::default();

        // -- 子プロセスに関する帳簿 (すべて device_id keyed) ----------------
        // teardown_all_loaded_plugins が消し損ねる分をここで確実に落とす。
        self.cur.pipc.plugin_param_values.clear();
        self.cur.pipc.plugins_with_gestures.clear();
        self.forget_all_plugin_window_gestures();
        self.cur.pipc.ara_doc_cache.clear();
        self.cur.pipc.ara_pcm_materialized.clear();
        self.cur.pipc.gui_open_requests.clear();
        // 進行中 bounce / Glue の焼き込みの完了通知を新 project に適用しない
        // (放置すると、前の曲の選択拍で新しい曲のクリップが削除され、前の曲の音を
        // 指すクリップが置かれる = 開いた直後の曲が黙って壊れる)。
        self.cur.pipc.pending_clip_fx_bounce = None;
        self.cur.pipc.pending_vocal_synth_bounce = None;
        // 読み込み待ちで預かった描画も前の曲のもの (前の曲の clip / 範囲 / 書き出し先)。まだ何も始めていないので捨てる。
        if let Some(render) = self.cur.transport.pending_render.take() {
            self.ui_ephemeral.status_message = format!("プロジェクトを切り替えたので{}を中止しました", render.name());
        }
        if self.cur.pipc.pending_glue_bake.is_some() {
            self.abort_glue_bake(
                "プロジェクトを切り替えたので Glue の焼き込みを中止しました".into(),
            );
        }
        // r.md #54: 前の曲のラウドネスレポート (数値も「範囲 x – y」の拍も) を
        // 新しい曲のものとして見せない。走査中なら engine ごと畳む。
        self.abort_loudness_analysis("プロジェクトを切り替えたのでラウドネス解析を中止しました".into());
        self.cur.loudness.report = None;
        self.cur.loudness.error = None;

        // ---- (B) **別プロジェクト**のときだけ無効になるもの ----------------
        // decode 済みメディアは「id + 実体」で同一性が決まるので、同じ project
        // を読み直すだけなら有効なまま (再 decode は無駄)。project が変われば
        // id 空間ごと別物になるので全部捨てる。
        let project_id = self.cur.song_doc.song().project_id;
        if project_id != 0 && project_id == self.cur.peph.loaded_project_id {
            return;
        }
        self.cur.peph.loaded_project_id = project_id;
        // renderer を持つ runner に「preview 側の GPU 状態も捨てろ」と伝える世代印
        // (`PreviewWindowState::clear_all` / `cached_rings`)。 handle として表現できる
        // main renderer のテクスチャは下の破棄予約で渡すので、 世代印は
        // **AppData から handle で表現できないものだけ** を担当する。
        self.ui_ephemeral.project_generation =
            self.ui_ephemeral.project_generation.wrapping_add(1);
        // r.md #42: main renderer 上のサムネイル / 画像テクスチャは破棄予約へ積む。
        // 参照を捨てるだけだと GPU 側 store に entry が残り、 プロジェクトを開き直す
        // たびに VRAM が単調増加する (サムネイルはネイティブ解像度で 4K なら 1 枚 33MB)。
        self.discard_gpu_derived_caches();
        self.cur.media.audio_source_cache.retain(|_| false);
        self.cur.media.image_source_bgra.clear();
        self.cur.media.pending_image_uploads.clear();
        self.cur.media.video_thumbnail_rgba.clear();
        self.cur.media.pending_thumbnail_uploads.clear();
    }

    /// New / Open / Restore 時、 `SongDoc::replace_song` の直後に呼ぶ
    /// (履歴破棄 / clean 化 / epoch bump は replace_song 側が担う)。
    ///
    /// 派生データの再構築 (`begin_asset_decode`) は呼び出し側が **この直後** に行う
    /// (headless script は decode を起動しないので、ここには含めない)。
    /// 順序を逆にすると、前 project のキャッシュを見て「decode 済み」と判断した直後に
    /// そのキャッシュが捨てられ、job も無いまま波形 / サムネイルが永久に出ない。
    pub(crate) fn after_song_replaced(&mut self) {
        // Song スコープの派生状態を捨てる (この 1 行が漏れると id 衝突で
        // 前 project の対象に操作が走る)。
        self.reset_song_scoped_state();
        // load / new / recovery では直前に flush_song_sync が
        // 走り、 口パク binding を持つ project だと mark_lipsync_dirty が 400ms
        // debounce で自動再生成をスケジュールする。 保存ファイル内の口パク clip は
        // 既に authoritative なので、 ここで再生成すると mouth clip が新しい
        // clip id / content id で作り直され (apply_lipsync_generated)、
        // saved_song と差分が出て「開いただけで '*' が付く」。 derived データの
        // 再計算は source 編集時だけに限定したいので、 baseline 確定と同時に
        // pending の再生成を無効化する (= 既存 clip をそのまま温存)。
        self.cancel_pending_lipsync_regen();
        // r.md #27: 別 project の device 群への「送信済み metadata」を持ち越さない
        // (device_id は project ごとに再割当されるので stale entry が誤 hit すると
        // 新 project の vocal device に seed 合成が飛ばず無音になる)。各 device の
        // load 時にも個別 invalidate するが、ここで全消去して stale entry も掃う。
        self.reset_voicevox_sync_state();
        // 保存ファイル内の口パク clip は既に authoritative。 その clip を生成した
        // 入力 (notes / 歌詞 / bpm / mouth_map / binding) を fingerprint のベースライン
        // として記録し、開いた直後の非入力編集 (track rename 等) で口パクが再生成
        // されないようにする (= `LipsyncDebounceFired` が fingerprint 一致でスキップ)。
        self.seed_lipsync_fingerprints();
        // r.md #17/#18: 旧バージョンで生成した重なり口 clip / 隙間で口が消える clip を、
        // 現行の「1 本の連続 clip・隙間は閉じ口」不変条件へ決定論的に畳み直す。 既に
        // 目標形なら no-op (dirty 化しない) なので、 seed の直後 (= clean baseline 後) に
        // 呼んで、 実際に畳んだ legacy プロジェクトだけを dirty にする。
        self.normalize_lipsync_clips_on_load();
        // r.md #39: 保存済み口パクが **古い配置ルール** で作られていたら一度だけ
        // 再生成する。 上の fingerprint baseline は「入力が変わったか」しか見ないので、
        // 配置ルール自体を変えたときはこの世代チェックが唯一の再生成トリガになる
        // (合成 WAV 側の `CACHE_SCHEMA_VERSION` と対)。 現行世代なら何もしない。
        self.regenerate_outdated_lipsync_on_load();
        // `Z`/`X` のズーム履歴は旧 project の view / track id を指すので
        // 別 project に持ち越さない。 段階ズームのアンカーと lane 高
        // override も旧 project の lane key を指すので一緒に破棄。
        self.cur.peph.arrange_zoom_history.clear();
        self.cur.peph.arrange_zoom_anchor = None;
        self.cur.view.automation_lane_row_overrides.clear();
        // r.md #10: 別 project の `Home` 2 段トグル state を持ち越さない
        // (= 新 project 最初の Home は先頭クリップ位置から始める)。
        self.cur.peph.home_toggle_at_first = false;
        // 編集面の last-wins タグ (r.md #43) を含む Song スコープの参照系は、
        // 冒頭の `reset_song_scoped_state` が一括で捨てている。 個別に消し直さない
        // (破棄の口を 2 つにすると、また片方だけ更新される)。
    }

    /// プロジェクト非依存の UI 設定 (resource monitor on/off・編集履歴 window の
    /// 開閉/位置/サイズ) を app_config.json に永続化する。 `ui_prefs` が SSoT なので
    /// 保存対象を増やしても呼び出し側は本メソッド 1 つで済む (r.md #3 / #29)。
    /// r.md #48: 設定画面に出すテーマ一覧を取り直す (`themes/` の read_dir + JSON パース)。
    /// 設定 window を開いたときだけ呼ぶ — 描画ループから呼ぶとフレームごとにディスクを叩く。
    pub(crate) fn refresh_available_themes(&mut self) {
        let dirs = self.ui_prefs.app_dirs.as_ref().map(common::app_dirs::AppDirs::themes_dir);
        self.ui_ephemeral.available_themes = crate::theme::available_themes(dirs.as_deref());
    }

    pub(crate) fn persist_app_config(&self) {
        let Some(dirs) = &self.ui_prefs.app_dirs else {
            return;
        };
        // 組み立ては `AppConfig` の定義の隣 (= app_config.rs)。網羅 literal なので
        // field を 1 つ足すたびにここが太る (サイズ budget)、かつ「保存する / しない」の
        // 判断は AppConfig 側の関心。
        let cfg = crate::app_config::AppConfig::from_prefs(
            &self.ui_prefs,
            self.theme.id.clone(),
            self.audio_device.config.clone(),
            &self.midi.disabled,
        );
        if let Err(e) = crate::app_config::save(dirs.app_config(), &cfg) {
            tracing::warn!(error = ?e, "failed to save app_config");
        }
    }

    /// `audio_editor_key` は song を差し替える **前** に退避した安定 `ClipKey`
    /// (`AppData::audio_editor_target_key`)。 audio editor の対象は positional な
    /// `ClipKey` なので、 これで貼り直さないと index が詰まって別クリップを指す。
    ///
    /// `disabled_before` = 差し替える **前** の Song で実効的に無効だったトラック ([`Self::disabled_track_ids`]、
    /// r.md #131 — 有効に戻ったトラックの読み込みは再生を止めない)。
    pub(crate) fn after_undo_redo(
        &mut self,
        audio_editor_key: Option<common::model::ClipKey>,
        disabled_before: &std::collections::HashSet<u32>,
    ) {
        // (epoch bump / gesture chain 切断は SongDoc::undo/redo が実施済み。)
        // selected_clip が undo 後も存在するなら維持、消えていれば None。
        // (常に None にすると undo のたびにピアノロールがプレースホルダに戻ってしまう)
        // stable ClipKey 保持なので並べ替え / undo を跨いでも追従する。 clip が
        // 削除されて解決できない key のみ落とす。
        self.prune_selection_lanes();
        // **ノート / audio event の選択は捨てない。** 選択の SSoT は範囲 1 本
        // (`docs/plan_range_selection.md`) で、時間は song 絶対拍・レーンは安定 id
        // なので undo でずれようがない。 消えたクリップ / トラックを指す行は上の
        // `prune_selection_lanes` が落とす。 旧実装は positional な note index を
        // 選択に持っていた時代の名残で clear しており、undo のたびに範囲ごと消えて
        // **ピアノロールが閉じていた** (実機で報告)。
        // (review) automation point 選択 (`point_idx` positional) と inline 編集中
        // point も undo でずれるため clear (notes / audio events と同じ扱い)。
        self.cur.selection.selected_automation_points.clear();
        self.cur.peph.editing_automation_point = None;
        // audio_editor_clip は安定 id (`ClipKey`) なので、undo で track/clip の
        // 並びが詰まっても別 clip を指すことは無い。残る失敗は「対象そのものが
        // 消える / audio でなくなる」なので、退避した key で引き直して解決不能なら
        // 閉じる (track 削除経路と共通のガード = `reanchor_audio_editor`)。
        self.reanchor_audio_editor(audio_editor_key);
        self.cur.peph.track_rename_id = None;
        self.cur.peph.track_rename_text.clear();
        self.cur.peph.section_rename_id = None;
        self.cur.peph.section_rename_text.clear();
        // 削除/undo で消えた section id を選択から除外。
        self.cur.selection.selected_section_ids
            .retain(|id| self.cur.song_doc.song().sections.iter().any(|s| s.id == *id));
        self.cur.peph.clip_rename = None;
        self.cur.peph.clip_rename_text.clear();
        // r.md #87: 列見出しの rename も同じ (undo で列が消えれば commit 先が
        // 無くなり、消えた id に別の列が採り直されれば別の列へ commit される)。
        self.cur.launcher.scene_rename_id = None;
        self.cur.launcher.scene_rename_text.clear();
        // selected_track_ids: undo で track が消えていたら除外。 残りが
        // 空なら「最後の track をカーソル」 にフォールバック (UI が
        // 完全選択ゼロでフリーズしないため)。
        let live_ids: std::collections::HashSet<u32> =
            self.cur.song_doc.song().tracks.iter().map(|t| t.id).collect();
        self.cur.selection.selected_track_ids.retain(|id| live_ids.contains(id));
        if self.cur.selection.selected_track_ids.is_empty()
            && let Some(last) = self.cur.song_doc.song().tracks.last()
        {
            let id = last.id;
            self.cur.selection.selected_track_ids.push(id);
            // r.md #43: このフォールバックは **ユーザーの選択ではない** (undo で選択が
            // 全部消えたときに任意の 1 本を当てているだけ)。 last-wins タグが Tracks の
            // まま残ると、 直後の Delete が「触ってもいないトラック」 を消すので降ろす。
            // 削除経路の自動再選択は「削除位置の隣」 = 操作の続きなのでタグを保つが、
            // こちらは位置の連続性が無いので保てない。
            if self.cur.selection.last_edit_select == Some(EditSurface::Tracks) {
                self.cur.selection.last_edit_select = None;
            }
        }
        // collapsed_groups も track が消えていたら除外。
        self.cur.view.collapsed_groups.retain(|id| live_ids.contains(id));
        // undo/redo は `edit_song` を通らないので、消えた id を指す session 状態 (device 選択 / Listen /
        // Learn 待ち / last touched) の掃除をここで同じ口から呼ぶ。
        self.reconcile_song_refs();
        self.resize_track_peak_display();
        // Undo / Redo は plugin_host / audio engine の plugin
        // load 状態に直接 IPC を発行しないので、 ここで Song と
        // `loaded_devices` を diff して同期させる。 さもなければ
        // 「Bass track 削除 → Undo で track は復活するが plugin は
        // load されない (= 音が出ない)」 となる。
        //
        // Risk E (plan_undo_reconcile_polish.md): 多段 Undo で reconcile
        // が毎 step 走る cost を測定するための timing log。 plan B 完了で
        // diff は slot 単位の最小 set に絞られているので、 plugin chain
        // が変わらない Undo は HashMap iter のみで終わる。 変わる場合の
        // RemoveSlot/SetSlot IPC コストを観測したい場合は
        // `daw_gui::app::undo_perf=trace` で見る。
        let reconcile_started = std::time::Instant::now();
        self.reconcile_plugins_with_song(disabled_before);
        let reconcile_elapsed = reconcile_started.elapsed();
        tracing::trace!(
            target: "daw_gui::app::undo_perf",
            elapsed_us = reconcile_elapsed.as_micros() as u64,
            "reconcile_plugins_with_song after Undo/Redo"
        );
        self.resync_song_edit_texts();    }

    /// Song 編集の口 (`edit_song` / `edit_song_checked` / `normalize_song(_checked)`) の後始末: 編集の前に
    /// 読んだ `structure_epoch` から id 構造が変わっていれば [`Self::reconcile_song_refs`] を回す。掃除対象は
    /// すべて id 構造 (`StructureWatch`) に含まれる id を指すので、値だけの編集 (ドラッグ中の毎フレーム) では
    /// 何もしない。
    pub(crate) fn reconcile_song_refs_after(&mut self, structure_epoch: u64) {
        if self.cur.song_doc.structure_epoch() != structure_epoch {
            self.reconcile_song_refs();
        }
    }

    /// Song の id を指す session 状態のうち、指す先が居なくなったものを外す。**Song を変える AppData の口
    /// (`edit_song` 系は id 構造が変わったときに [`Self::reconcile_song_refs_after`] から、undo / redo /
    /// 履歴ジャンプは `after_undo_redo` から) の直後に必ず呼ばれる** ので、トラックや device が消える経路
    /// (削除 / 切り取り / Parallel 解除 / トラック削除 / グループ解除 / 末尾トラック削除 …) ごとに掃除を
    /// 書かない。冪等。
    ///
    /// - device 選択 / anchor: 実在しない id を落とす (空になったらタグを降ろす)。正しさは読む側の
    ///   [`Self::live_device_ids`] が持ち、ここは保持した集合が育たないようにするだけ。
    /// - SC Listen: 居なくなった device なら解除する (§10.14)。undo で device が戻っても Listen は勝手に戻らない。
    /// - MIDI Learn 待ちの的 / last touched: 束縛先が解決しなければ外す (§7.7 / §7.9)。規則は enforce と同じ。
    /// - 変調の待ち受け (◉): モジュレーターが居なくなったら外す。
    /// - トラック名の改名: 対象のトラックが居なくなったら外す。
    ///
    /// Par の開閉 (`open_rack_panels`) は触らない — undo で消えて redo で戻れば開いた状態で出る (§12.2)。
    pub(crate) fn reconcile_song_refs(&mut self) {
        let (alive_selection, anchor_gone, learn_gone, touched_gone, armed_gone, rename_gone) = {
            let song = self.cur.song_doc.song();
            let node_alive = |id: u64| song.device_by_id(id).is_some() || song.chain_by_id(id).is_some();
            let selected = &self.cur.selection.selected_device_ids;
            let alive_selection = (!selected.iter().all(|&id| node_alive(id)))
                .then(|| selected.iter().copied().filter(|&id| node_alive(id)).collect::<Vec<_>>());
            (
                alive_selection,
                self.cur.selection.device_anchor.is_some_and(|id| !node_alive(id)),
                self.cur.recording.midi_learn_target.as_ref().is_some_and(|t| !song.binding_target_resolves(t)),
                self.cur
                    .peph
                    .last_touched_param
                    .as_ref()
                    .is_some_and(|t| crate::handler::param_value::touched_param_owner(&self.cur.song_doc, t).is_none()),
                self.cur.peph.armed_mod_source.is_some_and(|id| !song.mod_sources.iter().any(|m| m.id == id)),
                self.cur.peph.track_rename_id.is_some_and(|id| song.track_by_id(id).is_none()),
            )
        };
        if let Some(alive) = alive_selection {
            // 選択の setter (`set_device_selection`) は通さない — 明示的なチェーン操作用で、非空なら
            // last-wins タグを Devices に倒す。後始末で別の面を操作した後のタグを奪うと、次の Delete が
            // その面に効かなくなる。空になったときだけタグを降ろす。
            let emptied = alive.is_empty();
            self.cur.selection.selected_device_ids = alive;
            if emptied && self.cur.selection.last_edit_select == Some(EditSurface::Devices) {
                self.cur.selection.last_edit_select = None;
            }
        }
        if anchor_gone {
            self.cur.selection.device_anchor = None;
        }
        if learn_gone {
            self.cur.recording.midi_learn_target = None;
            self.ui_ephemeral.status_message = "MIDI Learn: 対象が削除されたので取り消しました".into();
        }
        if touched_gone {
            self.cur.peph.last_touched_param = None;
        }
        if armed_gone {
            // 待ち受け (◉) 中のモジュレーターが消えた (undo 等): 待ち受けたままだと次に触ったツマミに幽霊の
            // routing を積もうとする。
            self.cur.peph.armed_mod_source = None;
        }
        if rename_gone {
            // 改名中のトラックが消えた (メニューの Delete 等): 入力欄はもう描かれないので、残すと
            // `inline_rename_active` が立ったまま Delete / Cut / Copy がどの面にも効かなくなる。
            self.cur.peph.track_rename_id = None;
            self.cur.peph.track_rename_text.clear();
        }
        self.prune_sc_listen();
        self.prune_delta_devices();
    }

    // -------- File ----------------------------------------------------------

    pub(crate) fn action_open(&mut self) {
        let dialog = rfd::FileDialog::new().add_filter("daw", &["daw"]);
        self.spawn_file_dialog(
            dialog,
            FileDialogMode::PickFile,
            FileDialogKind::OpenProject,
        );
    }

    /// Phase 6 review fix: project load 直後に `self.cur.song_doc.song().audio_sources` 全件
    /// を WAV decode して `self.cur.media.audio_source_cache` に詰める。 旧コードでは
    /// この path が欠落していて、 saved project を開いた audio clip の波形が
    /// 表示されなかった (= arrangement widget の波形 overlay で
    /// `audio_source_cache.get(event.source_id) → None`)。 import 経由 (=
    /// drag&drop / Open Import Audio) で session 中に追加した source は import_one
    /// が即 decode + cache 投入していたので、 そちらだけ波形が出るという
    /// intermittent な見え方になっていた。
    ///
    /// caller は `self.cur.song_doc.file_path` と `self.cur.song_doc.song()` をセット済の前提。
    /// ProjectRelative は file_path.parent() で resolve、 Generated は廃止
    /// 仕様で skip。 decode 失敗は warn ログのみ (= waveform が出ないだけで
    /// 他機能は動く defensive)。
    /// プロジェクトの audio / image source を **background スレッドで** decode
    /// し、 caches へ逐次取り込む (/ `docs/plan_progress_streaming.md`)。
    /// 旧 `decode_*_sources_into_cache` は GUI スレッドで同期 decode し UI を
    /// 固めていた。 本関数は構造の swap 後に呼ばれ、 work-list を作って 1 本の
    /// thread で順次 decode、 1 件ごとに `AssetDecodeTick` を発火して `on_asset_
    /// decode_tick` が cache へ流し込む (= 波形 / 画像が順次出る streaming load)。
    /// 完了まで `asset_decode` は `Some`。 再生 gate は **audio 件数だけ**を見る
    /// (`AssetDecodeStaging::audio_remaining`)。
    ///
    /// r.md #42: 動画クリップのサムネイルも同じ work-list に載せる。 これは
    /// (a) プロジェクトを開き直したときにサムネイルが出なかった既存の穴、
    /// (b) GPU 再初期化後にテクスチャを作り直す必要、
    /// の **両方が「ディスク上の動画からサムネイルを再生成する」 同一処理**なので、
    /// 経路を 2 つ持たない (「サムネイルはいつ出るのか」 が一意に決まる)。
    ///
    /// `label` は進捗 overlay の文言 (プロジェクト読込 / GPU 復旧 で変える)。
    ///
    /// 走行中の decode があっても **常に新しい staging へ差し替える**。
    /// `on_asset_decode_tick` は `media.asset_decode` が指す **現行の** staging しか
    /// 読まないので、 旧スレッドの成果は孤児 Arc に溜まってそのまま捨てられる
    /// (= 別 project を開いた直後に旧 project の decode 結果が混入しない)。
    /// 未完了だった分は新しい work-list に再び載る (未 cache / 未 staging が条件なので)。
    pub(crate) fn begin_asset_decode(&mut self, label: &'static str) {
        use common::model::{AudioSourcePath, ImageSourcePath};
        // file_path = None (= 未保存 project の sidecar 復元) の場合、
        // ProjectRelative は resolve できないので skip。
        let project_dir: Option<PathBuf> = self
            .cur.song_doc.file_path
            .as_ref()
            .and_then(|p| p.parent().map(Path::to_path_buf));

        // 未 cache の audio source だけ work-list に (idempotent)。
        // `AudioSourceId` は Song スコープの名前で project ごとに 1 から再採番
        // されるので、**id 一致だけで cache hit と見なしてはいけない** — 別
        // project を開くと前 project の波形がそのまま残り、しかも decode job も
        // 積まれないので恒久的に直らない。cache された buffer 自身が持つ
        // `origin` (decode 元の解決済み絶対パス) が一致したときだけ再利用し、
        // 食い違う entry はここで捨てて decode し直す。
        let mut audio_jobs: Vec<(common::model::AudioSourceId, PathBuf)> = Vec::new();
        let mut stale_audio: Vec<common::model::AudioSourceId> = Vec::new();
        for (&source_id, source) in &self.cur.song_doc.song().media.audio_sources {
            let abs = match &source.path {
                AudioSourcePath::Absolute(abs) => abs.clone(),
                AudioSourcePath::ProjectRelative(rel) => match project_dir.as_ref() {
                    Some(dir) => dir.join(rel),
                    None => continue,
                },
                // PR-V4 で廃止 (builtin VOICEVOX plugin 経由)。
                AudioSourcePath::Generated { .. } => continue,
            };
            match self.cur.media.audio_source_cache.get(source_id) {
                Some(buf) if buf.origin == abs => continue,
                Some(_) => stale_audio.push(source_id),
                None => {}
            }
            audio_jobs.push((source_id, abs));
        }
        // 別 project の同 id を掴んだ entry は、decode 完了を待たずに **即座に**
        // 落とす (待つ間に波形描画 / onset 検出が前 project の音を読むため)。
        for source_id in stale_audio {
            self.cur.media.audio_source_cache.remove(source_id);
        }
        // 未 staging の image source。
        let mut image_jobs: Vec<(common::model::ImageSourceId, PathBuf)> = Vec::new();
        for (&source_id, source) in &self.cur.song_doc.song().media.image_sources {
            if self.cur.media.image_source_bgra.contains_key(&source_id) {
                continue;
            }
            let abs = match &source.path {
                ImageSourcePath::Absolute(abs) => abs.clone(),
                ImageSourcePath::ProjectRelative(rel) => match project_dir.as_ref() {
                    Some(dir) => dir.join(rel),
                    None => continue,
                },
            };
            image_jobs.push((source_id, abs));
        }
        // r.md #42: 未 staging の video source サムネイル。 GPU へ上げ済みの分は
        // `video_thumbnail_rgba` から drain 済なので、 プロジェクトを開いた直後 /
        // GPU 再初期化直後は全件が job になる (= どちらも「ディスクの動画から作り直す」)。
        // CPU staging / GPU texture のどちらかに既にあるものだけ skip する冪等な work-list。
        //
        // 動画 decode は libav 依存で Windows 限定 (`decode_video_thumbnail` 参照)。
        // 他プラットフォームでは job を積まない (= total にも数えない)。
        let mut video_jobs: Vec<(common::model::VideoSourceId, PathBuf)> = Vec::new();
        if cfg!(windows) {
            for (&source_id, source) in &self.cur.song_doc.song().media.video_sources {
                if self.cur.media.video_thumbnail_rgba.contains_key(&source_id)
                    || self.cur.peph.video_texture_cache.contains_key(&source_id)
                {
                    continue;
                }
                let abs = match &source.path {
                    common::model::VideoSourcePath::Absolute(abs) => abs.clone(),
                    common::model::VideoSourcePath::ProjectRelative(rel) => {
                        match project_dir.as_ref() {
                            Some(dir) => dir.join(rel),
                            None => continue,
                        }
                    }
                };
                video_jobs.push((source_id, abs));
            }
        }

        let audio_remaining = audio_jobs.len();
        let total = audio_jobs.len() + image_jobs.len() + video_jobs.len();
        if total == 0 {
            // 走行中だった decode の marker も畳む (= その成果は孤児 Arc へ捨てる)。
            // `load_progress` も一緒に消さないと、 進捗 overlay が出たまま残る
            // (例: 重い project を読込中に「新規」 を選んだとき)。
            self.cur.media.asset_decode = None;
            self.cur.media.load_progress = None;
            return;
        }
        let staging = Arc::new(Mutex::new(AssetDecodeStaging {
            total,
            audio_remaining,
            ..Default::default()
        }));
        self.cur.media.asset_decode = Some(Arc::clone(&staging));
        self.cur.media.load_progress = Some((0, total));
        self.cur.media.load_progress_label = label;
        let proxy = self.ipc.event_proxy.clone();
        // 結果は **このタブ** へ返す (背景タブの読み込みでも波形が出る)。
        let project = self.pk();
        std::thread::spawn(move || {
            for (id, abs) in audio_jobs {
                let decoded = crate::import_audio::decode_audio(&abs)
                    .map_err(|e| {
                        tracing::warn!(path = %abs.display(), error = %e, "asset decode (audio) failed");
                    })
                    .ok()
                    .map(std::sync::Arc::new);
                if let Ok(mut g) = staging.lock() {
                    if let Some(buf) = decoded {
                        g.audio.push((id, buf));
                    }
                    g.done += 1;
                    // 成否に関わらず 1 件消化 (失敗した source を待ち続けない)。
                    g.audio_remaining = g.audio_remaining.saturating_sub(1);
                }
                proxy.send(AppEvent::AssetDecodeTick { project });
            }
            for (id, abs) in image_jobs {
                let decoded = decode_image_to_bgra(&abs);
                if let Ok(mut g) = staging.lock() {
                    if let Some(img) = decoded {
                        g.image.push((id, img));
                    }
                    g.done += 1;
                }
                proxy.send(AppEvent::AssetDecodeTick { project });
            }
            for (id, abs) in video_jobs {
                let decoded = decode_video_thumbnail(&abs);
                if let Ok(mut g) = staging.lock() {
                    if let Some(t) = decoded {
                        g.video_thumbnail.push((id, t));
                    }
                    g.done += 1;
                }
                proxy.send(AppEvent::AssetDecodeTick { project });
            }
        });
    }

    /// 未 decode の **audio** source が残っているか (= 再生を gate すべきか)。
    /// 画像 / 動画サムネイルの decode 中は `false` (音は揃っているので再生してよい)。
    pub(crate) fn audio_decode_pending(&self) -> bool {
        self.cur.media
            .asset_decode
            .as_ref()
            .and_then(|s| s.lock().ok().map(|g| g.audio_remaining > 0))
            .unwrap_or(false)
    }

    /// background decode から 1 件 decode 完了するたびに発火。 staging に
    /// 溜まった結果を self caches へ流し込み (= 該当 clip の波形 / 画像が描画
    /// 開始)。 音が揃えば (`audio_decode_pending` が偽になれば、画像 / サムネイルは待たない)
    /// queue 中の Play は、この event の終わりに `resume_after_plugin_loads` が流す。
    pub(crate) fn on_asset_decode_tick(&mut self) {
        let Some(staging) = self.cur.media.asset_decode.clone() else {
            return;
        };
        let (audio, image, video_thumbnail, done, total) = {
            let Ok(mut g) = staging.lock() else {
                return;
            };
            (
                std::mem::take(&mut g.audio),
                std::mem::take(&mut g.image),
                std::mem::take(&mut g.video_thumbnail),
                g.done,
                g.total,
            )
        };
        for (id, buf) in audio {
            self.cur.media.audio_source_cache.insert(id, buf);
        }
        for (id, pixels) in image {
            self.cur.media.image_source_bgra.insert(id, pixels);
            self.cur.media.pending_image_uploads.push(id);
        }
        for (id, (w, h, rgba)) in video_thumbnail {
            self.cur.media.video_thumbnail_rgba.insert(id, (w, h, rgba));
            self.cur.media.pending_thumbnail_uploads.push(id);
        }
        if done >= total {
            tracing::info!(total, "asset decode complete");
            self.cur.media.asset_decode = None;
            self.cur.media.load_progress = None;
        } else {
            self.cur.media.load_progress = Some((done, total));
        }
    }

    /// r.md #42: GPU 資産を作り直した直後に呼ぶ。 GPU 上にしか無かった派生データ
    /// (動画サムネイル / 画像テクスチャ) を **ディスク上の元ファイルから**再構築する。
    ///
    /// SSoT はディスク上のファイルであって GPU テクスチャではない。 復元のためだけに
    /// 展開済みビットマップを RAM に常駐させる (4K 画像 1 枚 ~33MB × 枚数) 案は採らない
    /// — 復帰直後の一瞬の空白より、 常時のメモリ増のほうが害が大きい。
    pub(crate) fn rebuild_gpu_derived_caches(&mut self) {
        // 旧世代の handle を破棄予約へ。 device ごと作り直された経路では新 store に
        // その id が無いので destroy は no-op (id 空間は単調なので新テクスチャを
        // 巻き添えにしない)。 **片方の renderer だけ生きていた** 場合はここで実際に
        // 解放され、 orphan が残らない。
        self.discard_gpu_derived_caches();
        // 「未 staging のものだけ」 を対象にする冪等な work-list 構築なので、
        // GPU へ上げ済みだった (= staging が drain 済みの) ものだけが再 decode される。
        self.begin_asset_decode("GPU を再初期化しています");
    }

    /// main renderer 上の派生テクスチャ (動画サムネイル / 画像) の参照を捨て、
    /// 実体の解放を runner (`drain_texture_destroys`) に予約する。
    pub(crate) fn discard_gpu_derived_caches(&mut self) {
        let destroys = &mut self.ui_ephemeral.pending_texture_destroys;
        destroys.extend(self.cur.peph.video_texture_cache.drain().map(|(_, h)| h));
        destroys.extend(self.cur.peph.image_texture_cache.drain().map(|(_, h)| h));
    }

    /// プロジェクトファイルを読む (失敗は status / recent 掃除だけして `None`)。
    /// Song は触らないので、読めないファイルのために空タブを作らずに済む。
    pub(crate) fn load_project_file(&mut self, path: &Path) -> Option<common::project::LoadedProject> {
        // Recursive open を防ぐ: autosave file を直接開いた場合は弾く
        // (RecoveryRestore で開くべきもの)。
        if common::recovery::is_autosave_file(path) {
            self.ui_ephemeral.status_message = format!(
                "autosave ファイルは Recovery modal から復元してください: {}",
                path.display()
            );
            return None;
        }
        match common::project::load_project(path) {
            Ok(loaded) => Some(loaded),
            Err(e) => {
                tracing::error!(error = ?e, path = %path.display(), "failed to load project");
                self.ui_ephemeral.status_message = format!("Open 失敗: {e:#}");
                self.forget_recent_if_missing(path);
                None
            }
        }
    }

    /// 読み込んだプロジェクトを **アクティブなタブ** に据える (現在の中身は破棄)。
    pub(crate) fn install_loaded_project(&mut self, path: PathBuf, loaded: common::project::LoadedProject) {
        let (mut song, view, loop_region, hidden_lanes) =
            (loaded.song, loaded.view, loaded.loop_region, loaded.hidden_automation_lanes);
        let overlaps_resolved = loaded.overlaps_resolved;
        tracing::info!(path = %path.display(), "loaded project");
        song.ensure_ids();
        Self::migrate_legacy_vocal_tracks(&mut song);
        // 別プロジェクトを開くので、現プロジェクトの plugin と
        // **開いている editor window** を先に全て破棄する。単一チェーン移行で
        // project 切替時の teardown が漏れ、前プロジェクトの editor 窓が残って
        // いた回帰の修正 (load 成功後・新 plugin load 前に実行)。
        self.teardown_all_loaded_plugins();
        self.restore_plugin_from_song(&song);
        // 置き換えられる Untitled (pristine) が未保存の間に持っていた autosave / 置き場を片付ける。
        self.retire_replaced_unsaved_storage(None);
        self.cur.song_doc.replace_song(song);
        self.cur.song_doc.file_path = Some(path.clone());
        // load した内容を新しい保存ベースラインに確定し、 前プロジェクトの
        // Undo/Redo 履歴と **Song スコープ状態** を破棄する
        // (reset_saved_baseline 内で is_dirty=false)。
        // `begin_asset_decode` / `restore_view_state` より **先** に呼ぶ:
        // 後だと、前 project のキャッシュを見て「decode 済み」と判断した
        // 直後にそのキャッシュが捨てられ、decode job も無いまま波形が
        // 永久に出ない状態になる。
        self.after_song_replaced();
        // 重なっていたクリップを上書き規則で解消していたら、中身が変わって
        // いるので正直に `*` を立てる (`docs/plan_range_selection.md` §6.4)。
        if overlaps_resolved {
            self.cur.song_doc.mark_dirty_after_load_fixup();
            self.ui_ephemeral.status_message =
                "重なっていたクリップを解消しました (上のクリップが優先)".to_string();
        }
        // audio / image / video サムネイルの decode は重いので background
        // スレッドへ。 構造は既に swap 済みなので即操作可、 波形 / 画像 /
        // サムネイルは streaming で順次出る (begin_asset_decode →
        // AssetDecodeTick)。
        self.begin_asset_decode("プロジェクトを読込中");
        // 保存済みの表示状態 (ズーム / スクロール / per-clip view / 選択
        // クリップ) を復元。`None` (旧ファイル / view 未保存) なら per-clip map をクリア
        // するだけで globals は現状維持 = 従来の fit-to-content 挙動。
        self.restore_view_state(view, loop_region, hidden_lanes);
        // 復元した選択クリップのトラックを追従選択 (= select_clip と同じ文脈復元)。
        if let Some(r) = self.selected_clip_ref() {
            self.select_track(r.track_id);
        }
        self.resize_track_peak_display();
        self.resync_song_edit_texts();
        // sidecar 検出: 前回のセッションが正常終了せず、 同 file の
        // autosave が残っているなら recovery modal に追加。 ユーザーが
        // 「復元」 で sidecar に切り替えられる。
        let sidecar = common::recovery::sidecar_for(&path);
        if sidecar.exists() && !self.ui_ephemeral.recovery_candidates.contains(&sidecar) {
            // sidecar が .daw より新しいときだけ復元候補に出す。 古い
            // (= 保存後の消し損ね / unclean exit 残骸) は stale なので
            // 提示せず掃除する (delete-on-save の取りこぼし救済)。
            if Self::recovery_sidecar_is_newer(&sidecar, &path) {
                tracing::info!(
                    sidecar = %sidecar.display(),
                    "sidecar autosave detected on open (newer than saved file)"
                );
                self.ui_ephemeral.recovery_candidates.push(sidecar);
                self.ui_ephemeral.show_recovery_modal = true;
            } else {
                tracing::info!(
                    sidecar = %sidecar.display(),
                    "stale sidecar autosave (not newer than saved file); removing"
                );
                let _ = std::fs::remove_file(&sidecar);
            }
        }
        self.push_recent(path);
    }

    /// 消えた / 移動したファイルを Open Recent / Recently Saved から外す (Reaper と同じ:
    /// 開けなかった時点で履歴から消す)。 存在するのに読めなかった (壊れている / 権限)
    /// ものは残す — ユーザーが場所を見失わないため。
    fn forget_recent_if_missing(&mut self, path: &Path) {
        if path.is_file() {
            return;
        }
        if self.ui_prefs.recent_files.remove(path) {
            self.persist_recent_files();
        }
        if self.ui_prefs.recent_saved.remove(path) {
            self.persist_recent_saved();
        }
    }

    /// File メニュー「Open Recent」 / 「Recently Saved」 用の display label
    /// を再計算。 `RecentFiles.paths` (= PathBuf 列) から basename を抽出
    /// した String 列を返す。 lifetime 都合上、 menu widget の `&'a str`
    /// label として渡すために AppData field に持つ必要があるので、 push 時に
    /// 呼ぶ。 起動時 (= `new`) では `init_recent_labels` の方で 1 回呼ぶ。
    pub(crate) fn rebuild_recent_labels(paths: &[PathBuf]) -> Vec<String> {
        paths
            .iter()
            .map(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .map(str::to_string)
                    .unwrap_or_else(|| p.display().to_string())
            })
            .collect()
    }

    /// 起動直後 / load 直後に label cache を 1 度更新する helper。
    /// `AppData::new` が `recent_files: load_recent_files()` で paths を
    /// 復元するため、 同時に label cache も復元したい。 caller (= bootstrap)
    /// が `app.init_recent_labels()` を 1 回呼ぶ。
    ///
    /// 同時に、 disk から消えた / 移動したファイルを両方の履歴から落とす
    /// (Ableton Live / Bitwig と同じく起動時に整理)。 落としたときだけ書き戻す。
    pub fn init_recent_labels(&mut self) {
        if self.ui_prefs.recent_files.retain_existing() {
            self.persist_recent_files();
        } else {
            self.ui_prefs.recent_files_labels =
                Self::rebuild_recent_labels(&self.ui_prefs.recent_files.paths);
        }
        if self.ui_prefs.recent_saved.retain_existing() {
            self.persist_recent_saved();
        } else {
            self.ui_prefs.recent_saved_labels =
                Self::rebuild_recent_labels(&self.ui_prefs.recent_saved.paths);
        }
    }

    /// 「最近開いたファイル」 履歴に追加。 `recent.json` に永続化。
    pub(crate) fn push_recent(&mut self, path: PathBuf) {
        self.ui_prefs.recent_files.push(path);
        self.persist_recent_files();
    }

    /// 「最近保存したファイル」 履歴に追加。 `recent_saved.json` に永続化。
    /// 開いた履歴 (`recent_files`) と完全に独立。 Save / Save As の両 path
    /// で実 file 書き込み成功後に呼ぶ。
    pub(crate) fn push_recent_saved(&mut self, path: PathBuf) {
        self.ui_prefs.recent_saved.push(path);
        self.persist_recent_saved();
    }

    /// `recent_files` の変更を label cache と `recent.json` へ反映する唯一の口。
    fn persist_recent_files(&mut self) {
        self.ui_prefs.recent_files_labels =
            Self::rebuild_recent_labels(&self.ui_prefs.recent_files.paths);
        if let Some(disk) = self.ui_prefs.app_dirs.as_ref().map(|d| d.recent())
            && let Err(e) = crate::recent::save(&disk, &self.ui_prefs.recent_files)
        {
            tracing::warn!(
                error = ?e,
                path = %disk.display(),
                "failed to persist recent files"
            );
        }
    }

    /// `recent_saved` の変更を label cache と `recent_saved.json` へ反映する唯一の口。
    fn persist_recent_saved(&mut self) {
        self.ui_prefs.recent_saved_labels =
            Self::rebuild_recent_labels(&self.ui_prefs.recent_saved.paths);
        if let Some(disk) = self.ui_prefs.app_dirs.as_ref().map(|d| d.recent_saved())
            && let Err(e) = crate::recent::save(&disk, &self.ui_prefs.recent_saved)
        {
            tracing::warn!(
                error = ?e,
                path = %disk.display(),
                "failed to persist recent saved files"
            );
        }
    }

    /// Undo / Redo 後に呼んで、 `Song.tracks` と plugin_host の load
    /// 状態を **slot 粒度で** diff し、 必要な IPC を発行して両者を
    /// 再同期する。
    ///
    /// Undo / Redo は `Song` の clone 入れ替えだけ行うので、 plugin_host
    /// と audio engine 側の load 状態は元に戻らない。 そのまま放置すると
    /// 「track 削除 → Undo で track 復活 → plugin が host に load されて
    /// いないので音が鳴らない」「FX 1 個追加 → Undo でも host にその FX
    /// が残り続ける」 等の UX バグになる。
    ///
    /// r.md #71 (プラグインのコピー / 移動): diff は **device 粒度の 1 段**。
    /// 旧 Phase A (「host にあるが Song に無い track」 を `RemoveTrack` で消す)
    /// は撤去した — track という単位は host 側に無く、 「Song に無い device」 の
    /// 判定に完全に吸収される。
    ///
    /// [`AppData::loaded_devices`] と Song の device 集合を突き合わせ、
    /// host にあるが Song に無い device は `RemoveSlotPlugin`、 Song にあるが
    /// host に無い / `plugin_id_str` が違う device は `SetSlotPlugin`。
    /// plugin_host の SetSlotPlugin handler は同 device に同 plugin_id を置く
    /// dedup logic を持つので、 一致 device に改めて送信しても no-op
    /// (`SlotPluginLoaded` を再 emit するだけ)。
    ///
    /// plugin の **state** は `Song.PluginInstance::state` を
    /// `initial_state` として渡す。 host から降ろす編集 (削除 / 無効化 / 移動の deferred) と
    /// 履歴ジャンプ (`handler::history`) は降ろす前に `RequestAllStates` で最新 state を
    /// live と履歴の全 Song に書き戻しているので、 降ろす直前の knob 値でどの経路からも載る。
    ///
    /// `disabled_before` = 差し替える **前** の Song で実効的に無効だったトラック (r.md #131)。undo / redo で有効に
    /// 戻ったトラックの読み込みは再生を止めない ([`LoadPlayback::KeepPlaying`])。
    pub(crate) fn reconcile_plugins_with_song(&mut self, disabled_before: &std::collections::HashSet<u32>) {
        let actions = compute_slot_reconcile_actions(
            self.cur.song_doc.song(),
            &self.cur.pipc.loaded_devices,
            &self.cur.pipc.pending_plugin_loads,
        );
        self.apply_slot_reconcile_actions(actions, disabled_before);
        // 「未ロード」表示は host に居るべき device のものだけ残す (undo で消えた device / r.md #131 で無効にした
        // トラックの device は失敗表示を持ち越さない。有効に戻すと `LoadDevice` が読み込みをやり直す)。
        let live: std::collections::HashSet<u64> = self.cur.song_doc.song().live_plugins().map(|p| p.id).collect();
        self.cur.pipc.failed_plugin_loads.retain(|id, _| live.contains(id));
    }

    /// [`compute_slot_reconcile_actions`] の action を IPC と帳簿へ適用する (reconcile 全体と、r.md #131 の
    /// 「居るべきかが変わった device だけ」の追従 `follow_live_devices` が共有する)。**engine への構造の同期
    /// ([`Self::flush_song_sync`]) もここが持つ** — 送る位置が音を決めるので呼び出し側に並べさせない:
    ///
    /// 1. 載せる device を応答待ちに積む (まだ host へは送らない)。
    /// 2. engine へ「読み込み中」→ 新しい構造 (`LoadSong`) の順に届ける。有効に戻したトラックは読み込みが確定するまで
    ///    グラフに入らない (先に構造が届くと、登録の無い device を素通しにした FX の掛かっていない音が鳴る)。
    /// 3. 降ろす (`ClosePluginShmem` → `RemoveSlotPlugin`)。無効にしたトラックは 2 でグラフから抜けているので、plugin が
    ///    消えても素通しで鳴らない。
    /// 4. 1 の `SetSlotPlugin` を送る (host が受ける順は従来どおり降ろす → 載せる)。
    ///
    /// `disabled_before` = 編集の前に実効的に無効だったトラック。そこへ載せる読み込み = 有効に戻したトラックの読み込みは
    /// 再生を止めない ([`LoadPlayback::KeepPlaying`]、r.md #131)。それ以外 (鳴っていたトラックへ device が戻る / 増える、
    /// 消したトラックが戻る) は従来どおり止める。
    pub(crate) fn apply_slot_reconcile_actions(
        &mut self,
        actions: Vec<SlotReconcileAction>,
        disabled_before: &std::collections::HashSet<u32>,
    ) {
        let mut removals = Vec::new();
        let mut loads = Vec::new();
        for action in actions {
            match action {
                SlotReconcileAction::RemoveDevice { device_id } => removals.push(device_id),
                // plugin DB が未ロードなら SetSlotPlugin を組み立てられない (= db ロード待ち)。降ろす側
                // (`RemoveDevice`) は db が要らないので、ここで止めずに先に済ませる (無効化が db 待ちで漏れない)。
                SlotReconcileAction::LoadDevice { device_id, .. } if self.ipc.plugin_db.is_none() => {
                    tracing::warn!(device_id, "reconcile: plugin database not loaded; load skipped");
                }
                SlotReconcileAction::LoadDevice { device_id, plugin_id_str, initial_state } => {
                    tracing::info!(device_id, plugin_id = %plugin_id_str, "reconcile: loading device from song");
                    let resumed = self
                        .cur
                        .song_doc
                        .song()
                        .device_owner_track(device_id)
                        .is_some_and(|owner| disabled_before.contains(&owner));
                    let playback = if resumed { LoadPlayback::KeepPlaying } else { LoadPlayback::Pause };
                    loads.extend(self.prepare_set_slot_plugin(device_id, &plugin_id_str, initial_state, playback));
                }
            }
        }
        self.flush_song_sync();
        for device_id in removals {
            tracing::info!(device_id, "reconcile: removing extra host device");
            // close the editor before removing (see
            // remove_devices_inner for the ordering rationale).
            self.cleanup_slot_gui(device_id);
            // **`ClosePluginShmem` を `RemoveSlotPlugin` より先に送る**
            // (順序は死守。 audio worker が unmapped shmem を踏むと
            // silent terminate → `all_done` 永久 wait。 理由は
            // `handler/grouping.rs` の `plan_track_removal_ipc` doc)。
            // 旧 Phase A が track 単位でまとめて送っていた責務を、
            // device 単位でここが引き取る。
            self.send_audio(AudioCommand::ClosePluginShmem { project: self.pk(), device_id });
            self.send_plugin(PluginCommand::RemoveSlotPlugin { device: self.dev(device_id) });
            self.cur.pipc.loaded_devices.remove(&device_id);
            self.cur.pipc.pending_plugin_loads.remove(&device_id);
            // r.md #131: 追加直後の GUI 自動 open 予約も落とす (無効化したトラックの窓が load 応答後に開かない)。
            self.cur.pipc.pending_added_plugin_finalize.remove(&device_id);
            self.cur.pipc.gui_open_requests.retain(|&id| id != device_id);
        }
        for cmd in loads {
            self.send_plugin(cmd);
        }
        // 読み込み中に降ろした device を engine の「読み込み中」から外す (構造は上で届いている)。
        self.sync_loading_devices(false);
    }

    /// PR-V3 後段: 旧 project file を読み込んだとき、 `track.source =
    /// Vocal` で `track.instrument` が空の track を「builtin VOICEVOX が
    /// instrument に load された状態」 に書き換える。 caller (= action_
    /// open_path / action_new) は本関数で `&mut song` を migrate してから
    /// `restore_plugin_from_song` に渡す → 通常の plugin restore と同じ
    /// 経路で daw_plugin_host 側に SetSlotPlugin が飛ぶ。
    ///
    /// 既に instrument が居る vocal track (= 既に PR-V3 前段で auto-load
    /// 済 or 手動で plugin を入れた) は touch しない。 idempotent。
    pub(crate) fn migrate_legacy_vocal_tracks(song: &mut Song) {
        // v29: 追加 device に Song allocator で安定 id を振るため、 tracks を
        // index で回す (`&mut song.tracks` の iter 中は `song.alloc_device_id`
        // の全体借用が取れない)。
        for ti in 0..song.tracks.len() {
            // 単一デバイスチェーン: 旧 `instrument.is_none()` は「チェーンに音源
            // が無い」と等価。音源 = MIDI から audio を生む device (note_in +
            // audio_out) を 1 つも持たないなら legacy vocal とみなす (役割判定はせず
            // port を直接見る)。
            let has_sound_source = song.tracks[ti]
                .plugins()
                .any(|p| p.ports.has_note_input && p.ports.has_audio_output);
            let is_legacy_vocal = matches!(
                song.tracks[ti].source,
                common::model::InstrumentSource::Vocal
            ) && !has_sound_source;
            if !is_legacy_vocal {
                continue;
            }
            let device_id = song.alloc_device_id();
            let track = &mut song.tracks[ti];
            // builtin VOICEVOX は純粋音源 (note_in + audio_out)。チェーンの既定位置 (r.md #129 Q6:
            // 組み込みの手前) に追加する (位置で音源として導出される)。
            let at = common::model::default_insert_index_in(&track.devices, false);
            track.devices.insert(at, common::model::Device::Plugin(common::model::PluginInstance {
                id: device_id,
                ..common::model::PluginInstance::with_ports(
                    common::plugin_db::BUILTIN_ID_VOICEVOX.to_string(),
                    PluginFormat::Builtin,
                    common::port_config::PortConfig {
                        has_note_input: true,
                        has_note_output: false,
                        has_audio_output: true,
                        // 音源 (audio を生成、加工はしない) なので audio 入力なし。
                        has_audio_input: false,
                        has_video_input: false,
                        has_video_output: false,
                    },
                )
            }));
            tracing::info!(
                track_id = track.id,
                track_name = %track.name,
                "PR-V3: legacy vocal track migrated to builtin VOICEVOX"
            );
        }
    }

    /// この project (`self.pk()`) の plugin を host から全部破棄する (同じタブで別の project に
    /// 差し替えるとき / タブを閉じるとき)。audio へ `ClosePluginShmem` を先送りしてから plugin_host へ
    /// `UnloadProject { project }` を送る (use-after-free deadlock 防止の順序)。
    /// 最後に GUI 側 cache を全消去。
    pub(crate) fn teardown_all_loaded_plugins(&mut self) {
        // 列挙元は **在庫 (`loaded_devices`) と Song の和集合**。 片方だけだと
        // 「load 応答待ちの device」 (帳簿に居ない) か 「Song から消えたが host に
        // 残っている device」 (Song に居ない) のどちらかを取りこぼす。
        let mut ids: std::collections::HashSet<u64> =
            self.cur.pipc.loaded_devices.keys().copied().collect();
        ids.extend(self.cur.song_doc.song().all_plugins().map(|d| d.id));
        for device_id in ids {
            self.send_audio(AudioCommand::ClosePluginShmem { project: self.pk(), device_id });
        }
        // project 切替。`device_id` は Song スコープの名前なので、 前 project の
        // instance を「列挙して消す」ことが原理的にできない (新 Song は旧 id を
        // 知らず、旧 Song はもう無い)。 帳簿にも Song にも依存しない
        // 「この project の分を全部捨てろ」(`UnloadProject`) でしか塞げない (protocol.rs の
        // `UnloadProject` doc 参照)。
        self.send_plugin(PluginCommand::UnloadProject { project: self.pk() });
        self.cur.pipc.loaded_devices.clear();
        // r.md #160: 基準は降ろした instance のもの (device id は曲ごとの空間)。
        self.cur.pipc.plugin_state_baseline = Default::default();
        self.cur.pipc.open_plugin_guis.clear();
        self.cur.pipc.plugin_params.clear();
        self.cur.pipc.plugin_key_names.clear();
        // device id は曲ごとの空間なので、前の曲の id を「出している」扱いのまま残さない。
        self.cur.pipc.key_names_shown_device = None;
        self.cur.pipc.plugin_param_values.clear();
        self.cur.pipc.plugins_with_gestures.clear();
        self.forget_all_plugin_window_gestures();
        self.cur.pipc.pending_plugin_loads.clear();
        self.cur.pipc.pending_added_plugin_finalize.clear();
        self.cur.pipc.gui_open_requests.clear();
        // 「未ロード」 表示も project スコープ (前 project の device_id を
        // 次 project が再利用するので、 残すと無関係な device が失敗表示になる)。
        self.cur.pipc.failed_plugin_loads.clear();
    }

    /// plugin_host に `SetSlotPlugin` を送る唯一の口 (script mode の生 API を除く)。
    /// plugin DB で `plugin_id` → (format, path) を解決し、 要求世代を採番して
    /// `pending_plugin_loads` に積む。 送れたら `true`。
    ///
    /// project 復元 / paste 復元 / Undo reconcile / インスペクタの再読込 が
    /// 同じ組み立てを 4 箇所で重複させていたのを 1 本化したもの。
    pub(crate) fn send_set_slot_plugin(
        &mut self,
        device_id: u64,
        plugin_id: &str,
        initial_state: Option<Vec<u8>>,
        playback: LoadPlayback,
    ) -> bool {
        let Some(cmd) = self.prepare_set_slot_plugin(device_id, plugin_id, initial_state, playback) else {
            return false;
        };
        self.send_plugin(cmd);
        true
    }

    /// [`Self::send_set_slot_plugin`] の前半: 解決して応答待ち (`pending_plugin_loads`) に積み、送る `SetSlotPlugin` を返す
    /// (まだ送らない)。host へ送る前に engine へ「読み込み中」と構造を届けたい reconcile ([`Self::apply_slot_reconcile_actions`])
    /// が、送る位置を自分で決めるために分けてある。解決できなければ何も積まず `None`。
    fn prepare_set_slot_plugin(
        &mut self,
        device_id: u64,
        plugin_id: &str,
        initial_state: Option<Vec<u8>>,
        playback: LoadPlayback,
    ) -> Option<PluginCommand> {
        let Some(db) = self.ipc.plugin_db.clone() else {
            tracing::warn!(%plugin_id, "plugin database not loaded; cannot resolve plugin id");
            return None;
        };
        let Some(entry) = db.find_by_id(plugin_id) else {
            tracing::error!(id = %plugin_id, device_id, "plugin id not in database");
            return None;
        };
        // v29: 安定 device id でアドレスする。 0 (未採番) は ensure_ids 前の
        // song が漏れてきた設計バグなので error に出して skip。
        if device_id == 0 {
            tracing::error!(id = %plugin_id, "device id unallocated; skipping SetSlotPlugin");
            return None;
        }
        let format = entry.format;
        let path = entry.path.clone();
        let resolved_id = entry.id.clone();
        let generation = self.track_pending_load(device_id, playback);
        Some(PluginCommand::SetSlotPlugin {
            device: self.dev(device_id),
            format,
            path,
            plugin_id: resolved_id,
            initial_state,
            generation,
        })
    }

    /// plugin_host にこの device を実体化させる **唯一の口**。
    /// 内蔵映像 FX (`ports.is_video()`) は plugin_host に載らない device なので
    /// skip し `false` を返す (engine は未登録 device を skip する = 音声素通り)。
    /// project 復元 / paste 復元 / device コピー (r.md #71) が全部ここを通る。
    pub(crate) fn restore_device(&mut self, inst: &common::model::PluginInstance) -> bool {
        if inst.ports.is_video() {
            return false;
        }
        self.send_set_slot_plugin(
            inst.id,
            &inst.plugin_id,
            inst.state.as_deref().map(<[u8]>::to_vec),
            LoadPlayback::Pause,
        )
    }

    pub(crate) fn restore_plugin_from_song(&mut self, song: &Song) {
        if self.ipc.plugin_db.is_none() {
            tracing::warn!("plugin database not loaded; cannot resolve plugin ids");
            return;
        }
        // v29: 帰属も chain 内の位置も送らない (host は device_id だけでアドレスする)。
        // r.md #110: Parallel の中の plugin も全部 (`live_plugins` は信号順)。
        // r.md #131: 無効トラックの plugin は開いたときにロードしない (`Song::live_plugins`)。
        let to_send: Vec<common::model::PluginInstance> = song.live_plugins().cloned().collect();
        for inst in to_send {
            self.restore_device(&inst);
        }
    }

    /// 指定 track id 群の devices だけを plugin host に `SetSlotPlugin` で
    /// 実体化する (paste したトラックの plugin を state 込みで新インスタンス化)。
    /// [`Self::restore_plugin_from_song`] の track 限定版。`self.cur.song_doc.song()` を読むため
    /// to_send を先に owned で確保してから送る (borrow 回避)。
    pub(crate) fn restore_plugins_for_tracks(&mut self, track_ids: &[u32]) {
        let song = self.cur.song_doc.song();
        // r.md #131: 無効なトラック (無効のまま貼った / 無効 group の中へ貼った) の plugin は載せない。
        let to_send: Vec<common::model::PluginInstance> = song
            .tracks
            .iter()
            .filter(|t| track_ids.contains(&t.id) && song.track_effectively_enabled(t.id))
            .flat_map(|t| t.plugins().cloned())
            .collect();
        for inst in to_send {
            self.restore_device(&inst);
        }
    }

    pub(crate) fn action_save(&mut self) {
        if let Some(path) = self.cur.song_doc.file_path.clone() {
            self.begin_save(path);
        } else {
            self.action_save_as();
        }
    }

    /// **アクティブなタブ** を破棄する操作 (終了 / タブを閉じる) のエントリ。
    /// 未保存変更があれば確認モーダルを開き、 無ければ即 `action` を実行する。
    /// ふつうの DAW と同じく「破棄する前に保存するか確認」 する。
    /// 対象タブは呼び出し側が先に `switch_tab` でアクティブにしておく
    /// (`continue_quit` / `continue_close_tabs`)。
    pub fn request_guarded_action(&mut self, action: DirtyGuardAction) {
        // 既に終了確定 / 保存後アクション待ち / queue drain 待ち / モーダル表示中
        // なら、 連打で多重に処理しない (= 二重操作の無視 / ユーザーの判断待ち)。
        if self.shutdown.is_shutting_down()
            || self.ui_ephemeral.guard_after_save.is_some()
            || self.cur.pipc.guard_pending_action.is_some()
            || self.ui_ephemeral.dirty_guard.is_some()
        {
            return;
        }
        // plugin-state round-trip (Save / Deferred edit / Copy) が in-flight の間は、
        // self.cur.song_doc.song() も dirty 判定も確定していない (Deferred edit は完了時に track を
        // 削除する等)。 確認モーダルを出さず、 破壊操作も走らせず、 queue が drain
        // したら最新状態で **再評価** する (= `on_all_states_from_child` 末尾)。
        // 出してしまうと: ① 保存完了で clean 化した後も「未保存です」 と聞く stale
        // 表示、 ② Deferred edit (track 削除等) 完了前に self.cur.song_doc.song() を差し替えると、
        // pending な編集が別 project に誤適用されデータ破壊、 になる。
        if !self.cur.pipc.pending_state_queue.is_empty() {
            self.cur.pipc.guard_pending_action = Some(action);
            return;
        }
        // r.md #160: 未保存の印が無くても、変更を報告しない plugin の中身が変わっているかもしれない。state を
        // 取り直して基準と比べ、応答の後で (上の queue の再評価と同じ口から) やり直す。
        if self.needs_unreported_check() {
            self.begin_unreported_check(action);
            return;
        }
        if self.cur.song_doc.is_dirty() {
            // 待ち行列の再評価 (`advance_state_queue`) は背景タブ宛の応答からも来る。待っている間に別のタブへ
            // 切り替えられていても、聞くのはこのタブのこと。
            self.activate_visited_tab();
            self.ui_ephemeral.dirty_guard = Some(action);
        } else {
            self.perform_guard_action(action);
        }
    }

    /// ガード確認を抜けた (= 保存済 / 破棄選択 / clean) あとに、 保留していた
    /// 操作を実際に実行する。
    pub(crate) fn perform_guard_action(&mut self, action: DirtyGuardAction) {
        // データ破壊ガード: タブを閉じるのは Song / 帳簿を破壊的に捨てる。
        // pending_state_queue に未完了 round-trip (Save / Deferred edit / Copy) が
        // 残っている間に実行すると、 その完了処理が別のタブ (`with_project` は閉じた
        // タブへ配らないので実際は捨てられる) の save を失う。 queue が drain するまで
        // 保留し、 完了ハンドラ (`on_all_states_from_child` 末尾) が queue 空の状態で
        // 再評価する。 (Quit は `continue_quit` が round-trip 中のタブを自分で待つ。)
        if !self.cur.pipc.pending_state_queue.is_empty()
            && matches!(action, DirtyGuardAction::CloseTabs(_))
        {
            self.cur.pipc.guard_pending_action = Some(action);
            return;
        }
        match action {
            // r.md #61 / Q9: 次の未保存タブを確認し、全部通ったら子プロセスの
            // graceful teardown を待つシーケンスへ入る。
            DirtyGuardAction::Quit(req) => self.continue_quit(req),
            // 先頭 = 確認を通った (= アクティブな) タブ。閉じて残りを続ける。
            DirtyGuardAction::CloseTabs(mut keys) => {
                if let Some(first) = keys.first().copied() {
                    keys.remove(0);
                    self.close_tab_now(first);
                }
                self.continue_close_tabs(keys);
            }
        }
    }

    /// ガードモーダルで「保存して続行」 を選んだ処理。 save を発行し:
    /// - 同期保存が済んだ (plugin 無し / 既存 path) → 即 `action` を実行
    /// - plugin state 取得待ちで非同期保存が enqueue された → `guard_after_save`
    ///   を立て、 `on_all_states_from_child` の完了で `action` を実行する
    /// - 新規 project で Save As ダイアログが非同期に開いた → `guard_after_save`
    ///   を立て、 dialog 解決後の begin_save 完了 (`SaveAsResolved`) で実行する
    /// - Save As ダイアログをキャンセルした (保存されず pending も無い) →
    ///   何もしない (モーダルは閉じてアプリに留まる)
    pub(crate) fn guard_save(&mut self) {
        let Some(action) = self.ui_ephemeral.dirty_guard.take() else {
            return;
        };
        self.action_save();
        if !self.cur.song_doc.is_dirty() {
            self.perform_guard_action(action);
        } else if self.has_pending_save() {
            self.ui_ephemeral.guard_after_save = Some(action);
        } else if self.ui_ephemeral.save_as_dialog_open {
            // dialog をキャンセルしたら `SaveAsResolved` 側でこの intent を取り消す。
            self.ui_ephemeral.guard_after_save = Some(action);
        }
    }

    /// ガードモーダルで「保存せず閉じる / 終了」 を選んだ処理。このタブの未保存変更を
    /// 破棄する = その変更を写した autosave (sidecar / session recovery file) を消してから
    /// 操作を実行する。 残すと、 同じ file を開き直したとき / 次回起動時に recovery 機構が
    /// 「破棄したはずの変更を復元しますか？」 と聞いてしまう (実機検証で発覚)。
    pub(crate) fn guard_discard(&mut self) {
        let Some(action) = self.ui_ephemeral.dirty_guard.take() else {
            return;
        };
        self.discard_current_autosave();
        // r.md #160: 答えは出た。このタブの plugin の中身をもう一度比べて聞き直さない。
        self.cur.pipc.unreported_check_passed = true;
        if matches!(action, DirtyGuardAction::Quit(_)) {
            // 終了の途中 (Q9): 「保存せず終了」 と答えたタブは **もう聞かない**。
            // ここで dirty を落とすのが唯一の記録で、`continue_quit` は次の未保存タブへ進む。
            //
            // **タブを閉じてはいけない。** 閉じる経路は書き出し / 解析中のタブを拒否するので、
            // 拒否されると dirty が残ったまま `continue_quit` が同じタブをまた聞き、
            // 確認モーダルが永久に出続ける (答えても終われない)。アプリごと終わるのだから
            // タブを畳む必要も無い (`begin_shutdown` が全タブ分の Stop と子プロセスの
            // teardown を担う)。autosave は上の `discard_current_autosave` で消してある。
            self.cur.song_doc.mark_saved();
        }
        self.perform_guard_action(action);
    }

    /// `pending_state_queue` に未処理の `Save` request が残っているか。
    /// 非同期保存 (plugin state 取得待ち) の in-flight 判定に使う。
    pub(crate) fn has_pending_save(&self) -> bool {
        self.cur.pipc.pending_state_queue
            .iter()
            .any(|r| matches!(r, PendingStateRequest::Save { .. }))
    }

    /// Bitwig / Ableton / Logic 流: project = bundle directory。 UX として
    /// ユーザーは普通の「名前を付けて保存」 dialog でプロジェクト名
    /// (例: `wav03.daw`) を入力する。 daw_01 はその親フォルダ内に
    /// **同名のフォルダを作成** し、 中に project file (`wav03.daw`) と
    /// `samples/` (imported audio copy)、 将来 `bounce/` 等を配置する。
    /// = ユーザー入力 `<parent>/wav03.daw` → 実際の保存先は
    /// `<parent>/wav03/wav03.daw`。 これにより
    /// 「ファイル名だけ選んだら samples/ がどこに作られるか分からない」
    /// 旧挙動と「pick_folder dialog では新規フォルダを作れない」 (Windows
    /// の input 欄問題) を同時に解消する。 仕様書:
    /// `docs/plan_audio_clip.md` §5 / §13 Q2。
    pub(crate) fn action_save_as(&mut self) {
        if self.ui_ephemeral.save_as_dialog_open {
            return;
        }
        self.ui_ephemeral.save_as_dialog_open = true;
        let dialog = rfd::FileDialog::new()
            .add_filter("daw", &["daw"])
            .set_title("プロジェクト名 / 保存先を選択 (フォルダは自動作成されます)");
        // save dialog + 上書き確認 (MessageDialog) を **worker thread** で開く。 GUI
        // スレッドで同期に開くと preview window 等の再描画 flood で modal pump が枯れて
        // フリーズするため (spawn_file_dialog と同じ理由)。 ここは 2 段 dialog + path
        // 導出があるので generic helper ではなく専用 worker。 最終 .daw path を
        // `SaveAsResolved` で返し、 GUI スレッドで create_dir_all + begin_save する。
        #[cfg(windows)]
        let parent_hwnd = self.ui_ephemeral.main_window_hwnd;
        let proxy = self.ipc.event_proxy.clone();
        std::thread::spawn(move || {
            #[cfg(windows)]
            let dialog = match parent_hwnd {
                Some(hwnd) => dialog.set_parent(&Win32Parent { hwnd }),
                None => dialog,
            };
            let resolved = (|| {
                let picked = dialog.save_file()?;
                let stem = picked
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .map(str::to_string)?;
                let parent = picked
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| PathBuf::from("."));
                let project_dir = parent.join(&stem);
                let path = project_dir.join(format!("{stem}.daw"));
                if path.exists() {
                    let confirm = rfd::MessageDialog::new()
                        .set_title("プロジェクトの上書き確認")
                        .set_description(format!(
                            "{} は既に存在します。 上書きしますか？",
                            path.display()
                        ))
                        .set_buttons(rfd::MessageButtons::YesNo);
                    #[cfg(windows)]
                    let confirm = match parent_hwnd {
                        Some(hwnd) => confirm.set_parent(&Win32Parent { hwnd }),
                        None => confirm,
                    };
                    if confirm.show() != rfd::MessageDialogResult::Yes {
                        return None;
                    }
                }
                Some(path)
            })();
            proxy.send(AppEvent::SaveAsResolved { path: resolved });
        });
    }

    /// Song 内に CLAP/VST3 plugin が 1 つでもあるか。 何も無ければ
    /// `RequestAllStates` を発行する意味が無いので、 deferred / save の
    /// dispatcher は plugin なしを早期判定して即時実行に切り替える。
    pub(crate) fn song_has_plugin(&self) -> bool {
        self.cur.song_doc.song().all_plugins().next().is_some()
    }

    /// `RequestAllStates` 待ちの request を [`AppData::pending_state_queue`]
    /// に積む。 queue が空 (= 現在 in-flight なし) なら同時に
    /// `RequestAllStates` を 1 発送る。 既に in-flight なら積むだけで
    /// IPC は発行しない (= 先行 request の応答処理時に次の `RequestAllStates`
    /// が改めて送られる、 [`AppData::on_all_states_from_child`] 参照)。
    pub(crate) fn enqueue_state_request(&mut self, req: PendingStateRequest) {
        let was_idle = self.cur.pipc.pending_state_queue.is_empty();
        self.cur.pipc.pending_state_queue.push_back(req);
        if was_idle {
            self.dispatch_front_state_request();
        }
    }

    /// plugin state の往復を待ってから走らせる編集を積む。いま dispatch 中の操作の履歴ラベルを
    /// 控え、完了時 (`on_all_states_from_child`) にその名前の独立した 1 undo step で適用する。
    pub(crate) fn enqueue_deferred_edit(&mut self, edit: DeferredEdit) {
        let label = self.cur.song_doc.event_label();
        self.enqueue_state_request(PendingStateRequest::Deferred { edit, label });
    }

    /// queue 先頭 request の state 収集を開始する (= `RequestAllStates` 送信)。
    /// 先頭が **まだ snapshot を持たない `Save`** なら、 送信する **この瞬間** の
    /// live song を凍結して snapshot に充填する。 これで snapshot の plugin slot
    /// 配置と、 host が `RequestAllStates` を処理して返す state の配置が同時刻
    /// サンプリングになる: FIFO IPC により、 この送信より前に出された layout 変更
    /// (先行 Deferred の `RemoveSlotPlugin` 等) は既に host で処理済み・live にも
    /// 反映済みであり、 この送信より後の変更は host では `RequestAllStates` の後に
    /// 処理されるため、 返る state は必ず「今 live にある配置」 と一致する。
    pub(crate) fn dispatch_front_state_request(&mut self) {
        // plugin host が居ない (crash 後 respawn 断念 = crash-loop
        // 上限 / supervisor 無し / respawn 失敗) と RequestAllStates は届かず応答も
        // 永久に来ない。 一方 enqueue gate は接続状態でなく `song_has_plugin()`
        // (model 上 plugin が在るか) なので、 この degraded 状態でも round-trip が
        // 積まれてしまう。 30s watchdog を待たせるのは無駄なので、 host 不在を
        // 検知したら即 round-trip を破棄して脱出する (待っても完了し得ない)。
        if self.ipc.plugin_tx.is_none() {
            tracing::warn!(
                "plugin host unavailable; aborting state round-trip immediately (no host to answer)"
            );
            self.abort_state_roundtrip();
            self.ui_ephemeral.status_message =
                "プラグインホストが応答しないため保存/操作を中止しました（オートセーブは保持されています）"
                    .into();
            return;
        }
        if !self.pin_front_history_jump() {
            // 行き先の無い履歴ジャンプは往復を始めずに取り除き、次へ進む。
            self.cur.pipc.pending_state_queue.pop_front();
            self.advance_state_queue();
            return;
        }
        let needs_snapshot = matches!(
            self.cur.pipc.pending_state_queue.front(),
            Some(PendingStateRequest::Save { snapshot: None, .. })
        );
        if needs_snapshot {
            let snap = Box::new(self.cur.song_doc.song().clone());
            let epoch = self.cur.song_doc.edit_epoch();
            if let Some(PendingStateRequest::Save {
                snapshot,
                snap_epoch,
                ..
            }) = self.cur.pipc.pending_state_queue.front_mut()
            {
                *snapshot = Some(snap);
                *snap_epoch = epoch;
            }
        }
        // r.md #160: 応答の state が確実に含むのは、この送信までに報告された plugin の変更。
        self.cur.pipc.state_request_plugin_edits = self.cur.song_doc.plugin_edits();
        self.cur.pipc.plugin_state_baseline.note_request_sent();
        // 応答はこの番号で突き合わせる (`ProjectIpc::awaited_state_request`)。
        self.cur.pipc.last_state_request += 1;
        let request = self.cur.pipc.last_state_request;
        self.cur.pipc.awaited_state_request = Some(request);
        self.send_plugin(PluginCommand::RequestAllStates { project: self.pk(), request });
        // この瞬間から応答 (AllStatesReceived) までを on_tick の watchdog
        // が監視する。 host が hang して応答が来ないと永久ロックになるため。
        self.cur.pipc.state_request_sent_at = Some(std::time::Instant::now());
    }

    /// 待ち行列の先頭を済ませた (または往復を始めずに取り除いた) 後: 後続が積まれていれば、改めて `RequestAllStates` を
    /// 発行して次の応答待ちに入る。ここで「直前の要求が走ったあとの最新 state」を再取得することで、各 deferred edit が
    /// 自前の knob snapshot を持つ。さらに新たな先頭が Save なら、[`Self::dispatch_front_state_request`] が **この瞬間**
    /// (= 先行 Deferred が live layout を確定させた直後) に live を凍結するので、その Save の snapshot は返ってくる state と
    /// 同じ layout になる。
    ///
    /// 空になったら、round-trip 中に保留していたガード操作 (New / Open / Open Recent / 終了) を deferred edit / save 反映後の
    /// **最新 dirty 状態で再評価** する (= clean なら実行、dirty なら確認モーダル)。dirty は edit_epoch 由来の O(1) 派生なので
    /// 明示的な recompute は不要。queue は空なので破壊操作も安全に走る。
    pub(crate) fn advance_state_queue(&mut self) {
        if !self.cur.pipc.pending_state_queue.is_empty() {
            self.dispatch_front_state_request();
        } else if let Some(action) = self.cur.pipc.guard_pending_action.take() {
            self.request_guarded_action(action);
        }
    }

    /// in-flight な plugin-state round-trip を強制的に破棄する。 plugin host が
    /// crash した (`handle_child_disconnected`) / hang して応答が来ない
    /// (`poll_state_roundtrip_watchdog`) / そもそも host が居ない
    /// (`dispatch_front_state_request` の不在検知) ときの共通脱出口。
    ///
    /// stale な `pending_state_queue` をクリアし、 round-trip 完了待ちで保留して
    /// いたダーティーガード操作 (`guard_after_save` / `guard_pending_action`) を
    /// **実行せず破棄** する。 クリアしないと `enqueue_state_request` の `was_idle`
    /// 判定が永久に false のまま以後の保存が一切 dispatch されず、 さらに `guard_*`
    /// が Some のまま `request_guarded_action` が早期 return し続けて
    /// New / Open / Open Recent / 終了(✕) が GUI から不可能になる (= #63/#64 の症状)。
    ///
    /// 保留していた破棄系操作 (New/Open) を **実行しない** のは、 保存が成立して
    /// いない状態で project を差し替えると未保存変更を失う / 別 project を破壊する
    /// ため (autosave があるのでデータ自体は失われない)。
    ///
    /// (r.md #61) ただし **終了 (`Quit`) だけは意図を捨てずに再評価する**。
    /// 旧実装は Quit も黙って捨てていたので、「保存して終了」の途中で
    /// plugin host が死ぬと warn ログ 1 行だけ残して終了意図が消え、
    /// ユーザーからは「✕ が効かなかった」ようにしか見えなかった。かといって
    /// そのまま終了させるのも誤り — 保存が成立していないので未保存変更を失う。
    /// 正しいのは「queue が空になった最新状態でガードをやり直す」ことで、これは
    /// `on_all_states_from_child` 末尾の正常系とまったく同じ扱い。
    pub(crate) fn abort_state_roundtrip(&mut self) {
        let dropped: Vec<PendingStateRequest> = self.cur.pipc.pending_state_queue.drain(..).collect();
        self.cur.pipc.state_request_sent_at = None;
        // 破棄した要求の応答が後から届いても受けない (次の要求は別の番号で待つ)。
        self.cur.pipc.awaited_state_request = None;
        // r.md #160: 確かめられなかった「閉じる前の比較」は未保存に倒す。下の Quit の再評価より **前** に
        // (再評価が確認モーダルを出せるように)。
        self.settle_aborted_plugin_state_requests(&dropped);
        // 両方とも無条件に take する (`||` の短絡で 2 つ目が消えないように)。
        let after_save = self.ui_ephemeral.guard_after_save.take();
        let pending = self.cur.pipc.guard_pending_action.take();
        if after_save.is_none() && pending.is_none() {
            return;
        }
        // 終了意図は片方にしか載らない (両方に載る経路は無い) が、拾い漏らさない
        // よう両方を見る。
        let quit = [after_save, pending]
            .into_iter()
            .flatten()
            .find(|a| matches!(a, DirtyGuardAction::Quit(_)));
        match quit {
            Some(DirtyGuardAction::Quit(req)) => {
                tracing::warn!(
                    "aborted an in-flight plugin-state round-trip while quitting; \
                     re-asking with the current (unsaved) state"
                );
                self.continue_quit(req);
            }
            Some(DirtyGuardAction::CloseTabs(_)) => unreachable!("filtered to Quit above"),
            None => tracing::warn!(
                "aborted an in-flight plugin-state round-trip; \
                 dropping the deferred dirty-guard action"
            ),
        }
    }

    /// plugin-state round-trip (`RequestAllStates` → `AllStatesReceived`)
    /// の hang watchdog。 `on_tick` (33ms / ~30Hz の playhead poll、 plugin host
    /// とは独立した daw_audio 由来なので host が hang しても発火し続ける) から毎回
    /// 呼ばれる。 応答が一定時間来なければ round-trip を破棄して脱出口を作る。
    ///
    /// 引数 `now` を取るのは test が経過時間を注入できるようにするため (`Instant` は
    /// 任意時刻を構築できないので `elapsed()` を内部で呼ばず、 渡された `now` との
    /// 差で判定する)。 production は `Instant::now()` を渡す。
    ///
    /// 閾値は export watchdog (60s) より短い。 plugin の `state_save` は通常 1 秒
    /// 未満で、 host main-thread が別の重い操作 (plugin GUI 起動等) で詰まっても
    /// 数秒で済む。 30 秒を超えるのは実質 hang のみ (= 誤発火しない一方、 永久
    /// ロックよりは遥かに短く脱出できる)。
    pub fn poll_state_roundtrip_watchdog(&mut self, now: std::time::Instant) {
        // export 進行中は handle_event の gate (`Tick` のみ
        // whitelist) が `AllStatesReceived` を drop するので、 この間は応答が来ても
        // round-trip は完了し得ない。 deadline を進めると、 export 開始直前に
        // armed だった round-trip を「hang した」と誤判定して、 実際には応答が
        // gate に食われただけの save を中止してしまう。 gate と同条件の間は watchdog を
        // 止め、 export 後 (gate 解除後) に再評価する (応答が来ない真の hang なら、
        // gate 解除後に改めて閾値超過で発火する)。
        if self.cur.transport.export_stage.is_some() || self.cur.transport.pending_video_export.is_some() {
            return;
        }
        const STATE_ROUNDTRIP_WATCHDOG: std::time::Duration = std::time::Duration::from_secs(30);
        let Some(since) = self.cur.pipc.state_request_sent_at else {
            return;
        };
        if now.saturating_duration_since(since) <= STATE_ROUNDTRIP_WATCHDOG {
            return;
        }
        tracing::error!(
            elapsed_s = now.saturating_duration_since(since).as_secs(),
            "plugin-state round-trip stalled past watchdog timeout; aborting (host hang?)"
        );
        let user_waiting = self.cur.pipc.pending_state_queue.iter().any(|r| !r.is_background());
        self.abort_state_roundtrip();
        if user_waiting {
            self.ui_ephemeral.status_message =
                "プラグインが応答しないため保存/操作を中止しました（オートセーブは保持されています）"
                    .into();
        }
    }

    /// project save の trigger。 plugin がある場合は plugin_host から
    /// 最新 state を取って Song に書き戻してから save する。 plugin が
    /// 1 つもなければ即 save。 既に `RequestAllStates` 在線中なら queue
    /// に積んで先行 request の応答後に処理させる (= 順序保持)。
    pub(crate) fn begin_save(&mut self, path: PathBuf) {
        if !self.song_has_plugin() {
            // plugin が無ければ state 収集 (RequestAllStates) は不要。 今の live を
            // そのまま凍結して即 serialize する。 cache migration は finish_save 内で
            // 行う (= live と snapshot の両方に適用、 file_path は成功時のみ確定)。
            let snap_epoch = self.cur.song_doc.edit_epoch();
            let snapshot = Box::new(self.cur.song_doc.song().clone());
            self.finish_save(snapshot, path, snap_epoch, None);
            return;
        }
        // plugin 有り: snapshot は **state 収集を始める瞬間** に取る (co-temporal)。
        // ここでは None で積み、 dispatch_front_state_request が RequestAllStates を
        // 送るその瞬間に live を凍結する。 こうすると snapshot の plugin slot 配置と、
        // 返ってくる state の配置が一致し、 待機中の slot 削除等による誤適用が消える。
        self.enqueue_state_request(PendingStateRequest::Save {
            path,
            snapshot: None,
            snap_epoch: 0,
        });
    }

    /// plugin state 取得待ちで save が非同期進行中か (= queue に Save あり)。
    /// この間 load_overlay が「保存中…」インジケータを出す
    /// (= 非ブロック、 編集は続行可)。
    pub(crate) fn is_async_save_pending(&self) -> bool {
        self.cur.pipc.pending_state_queue
            .iter()
            .any(|r| matches!(r, PendingStateRequest::Save { .. }))
    }
}
