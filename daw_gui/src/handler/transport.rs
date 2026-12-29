//! handler::transport — 再生 / 停止 / loop / panic / seek
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::event_launcher::LauncherRow;
use crate::state::*;
use common::model::{RowPlayback, same_span};
use common::protocol::AudioCommand;

/// [`AppData::play`] の結果。 録音開始が「本当に走り出したか」で分岐する
/// (r.md #51) ため、要求が通ったかどうかを型で返す。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PlayOutcome {
    /// engine へ `Play` を送った (実際に走り出したかは `on_tick` が観測する)。
    Started,
    /// 読み込み待ちで queue した。 揃った event の終わりに `pending_play` が再発火する
    /// (`resume_after_plugin_loads`)。
    Queued,
    /// 開始できない (書き出し中)。 status_message は `play()` が出している。
    Refused,
}

impl AppData {
    // -------- Playback -----------------------------------------------------

    /// Space: **ホーム** ([`TransportState::home_beat`]) から再生する。 録音開始
    /// (`start_recording`) も同じ [`Self::start_transport`] を通るので、書き出し中の拒否・
    /// 読み込み待ちの queue・ホームの確定が録音でも同じように効く。
    pub(crate) fn play(&mut self) -> PlayOutcome {
        self.start_transport(PlayRequest::plain(PlayFrom::Home))
    }

    /// [`Self::play`] の本体。
    ///
    /// 録音の開始を `play()` の外から送らないのが要点 — 別々に送ると、
    /// `StartRecording` が届く前の 1 バッファだけ曲が進んでから録音に
    /// 入る、という取りこぼしが生まれる。ここなら送信順が保証される。
    ///
    /// `request.from` は走り出す位置 (r.md #121): `Home` = ホームへ頭出ししてから (Space / Rec)、
    /// `Continue` = いま見えているプレイヘッドから。 頭出しで位置が変わる
    /// ときだけ engine へ `SeekTo` を送ってから `Play` を送る (停止中の engine のカーソルは
    /// 見えているプレイヘッドと同じ位置で凍っている — 止まった瞬間の Tick と明示 seek が
    /// 両者を揃える)。
    pub(crate) fn start_transport(&mut self, request: PlayRequest) -> PlayOutcome {
        // export 中は再生を禁止する。音声 freewheel フェーズの realtime play は
        // offline render と競合し、書き出される音声を壊しうる（映像フェーズは
        // 独立だが、 混乱を避けて export 全体で一律に止める）。標準 WAV export も
        // `export_stage` が立つので同じ gate で止まる（旧構造では WAV export 中に
        // 再生できてしまい render を壊しえた）。
        // r.md #54: ラウドネス解析も同じ freewheel 経路なので同じ gate で止める
        // (解析中はオーディオ出力が無音化され、プラグインは走査スレッドが占有する
        // ので、そもそも音は出せない)。読み込み待ちで開始を待っている書き出し / 解析も同じ。
        if let Some(reason) = self.offline_render_refuses_play() {
            self.ui_ephemeral.status_message = reason.into();
            self.drop_unreserved_cell_takes();
            return PlayOutcome::Refused;
        }
        // プロジェクトロードの asset decode 中は音声がまだ揃って
        // いないので再生を gate して queue する (audio 完了で on_asset_decode_tick
        // が flush)。 r.md #42: gate の根拠は **音が揃っていないこと** なので、
        // 画像 / 動画サムネイルの decode 中 (= GPU 再初期化後の再読込を含む) は
        // 待たせない。
        if self.audio_decode_pending() {
            self.queue_play(request);
            self.ui_ephemeral.status_message = "プロジェクト読込中...".into();
            return PlayOutcome::Queued;
        }
        // A7: if any plugin is still in the SetSlotPlugin →
        // SlotPluginLoaded round-trip (its `OpenPluginShmem` may not
        // have reached the audio engine yet), queue the Play so every
        // track starts on the same buffer once registration completes.
        // Without this the just-loaded tracks render silent for the
        // first few buffers / first loop.
        if !self.cur.pipc.pending_plugin_loads.is_empty() {
            self.queue_play(request);
            self.ui_ephemeral.status_message = format!(
                "プラグイン読み込み中... (残 {})",
                self.cur.pipc.pending_plugin_loads.len()
            );
            return PlayOutcome::Queued;
        }
        // ensure-synced (docs/plan_arch_refactor.md §7.5): 同 frame 内に編集があって
        // まだ frame flush 前なら、 最新 song を Play の前に engine へ届ける。 epoch
        // 未変化なら no-op なので、 定常状態 (= 既に frame flush 済) では LoadSong を
        // 再送せず、 大量 WAV の compile_audio_schedule 同期遅延を踏まない。
        self.flush_song_sync();
        // r.md #121: ホームは「明示 seek」 と「まだ無いときの最初の再生開始」 で決まる。
        // 走り出す位置は Space ならホーム、 それ以外はいまのプレイヘッド。 頭出しで位置が
        // 変わるときだけ `SeekTo` を先に送る (engine は buffer 頭で seek → play の順に消費)。
        let playhead = self.cur.transport.playhead_beat.unwrap_or(0.0);
        let home = *self.cur.transport.home_beat.get_or_insert(playhead);
        let start = match request.from {
            PlayFrom::Home => home,
            PlayFrom::Continue => playhead,
        };
        if start != playhead {
            self.cur.transport.playhead_beat = Some(start);
            let samples = self.beat_to_engine_samples(start);
            self.send_audio(AudioCommand::SeekTo { project: self.pk(), samples });
        }
        let play = match request.from {
            PlayFrom::Continue => AudioCommand::PlayContinue { project: self.pk() },
            PlayFrom::Home => AudioCommand::Play { project: self.pk(), preroll_samples: request.count_in },
        };
        let cell_takes = !self.unreserved_cell_takes().is_empty();
        if request.record || cell_takes {
            // 録音の開始は Play より先に届ける必要がある (engine は届いた順に
            // 消費するので、逆順だと 1 バッファぶん曲が進んでから録音に入る)。 engine はこれで
            // 「録音中」を知り、曲末 auto-stop の抑止と `recording_live` の
            // publish を始める。オーディオ入力の録音の書き先も一緒に渡す (r.md #156)。
            self.send_atomic(|app| {
                if request.record {
                    app.send_start_recording();
                }
                app.send_audio(play);
                // セルへの録音の予約も同じ括りで届ける (曲が進んでから届くと、最初の小節を逃す)。
                app.reserve_cell_takes();
            });
        } else {
            // r.md #118: 停止位置からの再開はセッションのセルも頭出しせず続きから鳴らす
            // (engine は `PlayContinue` で launcher の再シードを飛ばす)。
            self.send_audio(play);
        }
        // r.md #50: 走り出すたびに積算ラウドネス一式をリセットする
        // (Cubase の "Reset on Start" 相当)。曲を頭から通せば「この曲の
        // ラウドネス」がそのまま出る、という grill-me の決定。
        //
        // r.md #51 で再生も録音もこの 1 箇所を通るようになったので、
        // 録音開始のためにもう 1 箇所リセットを置く必要は無い。
        self.reset_master_loudness();
        self.resume_camera();
        // `is_playing` はここでは書かない。engine が走り出したことを `on_tick` が
        // 観測して立てる (r.md #51 — 状態の所有者は engine)。
        PlayOutcome::Started
    }

    /// 読み込みが揃うまで再生を預かる。録音を預かっている間の再生 (Space・セルの発火) は、録音のまま待つ — 録音なしに
    /// 置き換えると、Rec が点いたまま何も録れない。
    fn queue_play(&mut self, mut request: PlayRequest) {
        let takes = !self.unreserved_cell_takes().is_empty();
        let transport = &mut self.cur.transport;
        if takes {
            // セルへの録音も一緒に待っている: カウントインを落とさない。
            request.count_in = request.count_in.max(transport.pending_play.map_or(0, |p| p.count_in));
        }
        if request.record || !transport.waits_to_record() {
            transport.pending_play = Some(request);
        }
        transport.pending_play_cell_from = None;
    }

    /// 行 `row` の主導権を `next` に書いた: 預かっている「セルをこの拍から」が同じ行の別のもの (停止・アレンジ・別のセル) に
    /// 替わったら忘れる。残すと、止めたセルが読み込みの後に鳴り出す。預かった再生そのものは残す。
    pub(super) fn forget_queued_cell(&mut self, row: LauncherRow, next: RowPlayback) {
        let queued = &mut self.cur.transport.pending_play_cell_from;
        if queued.is_some_and(|(cell, _)| cell.row() == row && next != RowPlayback::Launcher { clip_id: cell.clip_id() }) {
            *queued = None;
        }
    }

    /// `f` が送る transport の要求 (seek / Play) とランチャーの操作を、engine の **同じ buffer で**
    /// 効かせる (`AudioCommand::BeginAtomic` の doc)。「再生を始めて (seek して)、そこからセルを
    /// 鳴らす」を別々に届けると、間にオーディオの 1 buffer が挟まったときにセルだけ乗り遅れる。
    ///
    /// 括りは必ず閉じる (開いている間、transport の要求は engine に効かない) ので、開閉をこの
    /// 関数の外へ出さない。入れ子にしてよい — 開閉を送るのは一番外側だけで、中身は全部
    /// 1 つの括りに入る (`f` の中でアクティブなタブを切り替えないこと)。
    pub(crate) fn send_atomic(&mut self, f: impl FnOnce(&mut Self)) {
        if self.ipc.atomic_depth == 0 {
            self.send_audio(AudioCommand::BeginAtomic { project: self.pk() });
        }
        self.ipc.atomic_depth += 1;
        f(self);
        self.ipc.atomic_depth -= 1;
        if self.ipc.atomic_depth == 0 {
            self.send_audio(AudioCommand::EndAtomic { project: self.pk() });
        }
    }

    /// 読み込み待ちで queue しておいた再生要求を発火する (読み込みと asset decode が揃った
    /// event の終わりに `resume_after_plugin_loads` が呼ぶ)。 queue 時に「録音だったか /
    /// count-in が何拍か」を復元するので、録音開始が queue されても録音のまま再開する。
    pub(crate) fn fire_pending_play(&mut self) {
        let Some(request) = self.cur.transport.pending_play.take() else { return };
        let Some((cell, phase_beats)) = self.cur.transport.pending_play_cell_from.take() else {
            self.start_transport(request);
            return;
        };
        // 「セルをこの拍から」は `Play` の後に、同じ buffer で
        // (`TransportState::pending_play_cell_from` の doc)。
        self.send_atomic(|app| match app.start_transport(request) {
            PlayOutcome::Started => app.send_play_from_cell(cell, phase_beats),
            // まだ揃っていない (queue し直した): 次の再発火まで持ち越す。
            PlayOutcome::Queued => app.cur.transport.pending_play_cell_from = Some((cell, phase_beats)),
            PlayOutcome::Refused => {}
        });
    }

    /// プレイヘッドを `beat` に置き、 ホーム ([`TransportState::home_beat`] = Space が
    /// 再生を始める位置) も同位置へ更新し、audio engine へ SeekTo を送る。 ruler click
    /// (arrangement / piano_roll / audio_editor) と `f` / Home / End から共通で呼ぶ唯一の
    /// seek 経路 (= 「ホーム = 最後に意図的に置いた位置」 の SSoT)。 再生中でも home を
    /// 更新する。 `beat` は呼び出し側で snap 済を渡す。
    pub(crate) fn seek_playhead_to(&mut self, beat: f64) {
        let beat = beat.max(0.0);
        // r.md #10: 明示 seek は Home の 2 段トグルをリセットする (= 次の Home は
        // まず最新クリップ位置へ)。 ここは ruler click / `f` / End / Home 自身が
        // 通る唯一の seek 経路。 goto_timeline_home はこの後で flag を再設定する。
        // (再生中の playhead poll は playhead_beat を直接書くのでここを通らず、
        // flag に触れない = 再生中もトグルが壊れない。)
        self.cur.peph.home_toggle_at_first = false;
        self.resume_camera();
        self.cur.transport.playhead_beat = Some(beat);
        self.cur.transport.home_beat = Some(beat);
        self.recordings_follow_seek(beat);
        // ensure-synced: 換算は song のテンポカーブを使う。 直前の BPM 編集が
        // 未 flush だと engine の再生グリッドが旧 tempo のままで seek 位置がずれる。
        // epoch 未変化なら no-op。
        self.flush_song_sync();
        // r.md #54: 定数 BPM の線形換算のままだと、テンポオートメーションのある曲で
        // 「クリックした小節と実際に鳴り始める位置」がずれ、ラウドネス解析の
        // 「最大値の位置へ飛ぶ」も外れる。
        let samples = self.beat_to_engine_samples(beat);
        self.send_audio(AudioCommand::SeekTo { project: self.pk(), samples });
    }

    /// `f` キーの実体。 snap 済 song-absolute beat へプレイヘッドを置き
    /// (`seek_playhead_to`: home も更新 + SeekTo)、停止中は `play()` を呼んでその位置から
    /// 再生開始する (play() の export / asset / plugin ゲートを継承するため body を
    /// 再実装しない)。 再生中は `play()`/`stop()` を呼ばずシームレスに継続する。
    pub(crate) fn action_play_from_cursor(&mut self, beat: f64) {
        self.seek_playhead_to(beat);
        if !self.cur.transport.is_playing {
            self.play();
        }
    }

    /// r.md #118 (Live の Shift+Space「停止した位置から再生を続ける」): いま見えている
    /// プレイヘッド (= 停止した位置、 r.md #121) から再生する。 **ホームは動かさない**
    /// (次の Space は元のホームから)。 再生中は何もしない。
    pub(crate) fn play_continue(&mut self) {
        if self.cur.transport.is_playing {
            return;
        }
        self.start_transport(PlayRequest::plain(PlayFrom::Continue));
    }

    /// `Home` キー (r.md #10): 位置導出のトグル。 プレイヘッドが最後 (時間的に
    /// 最新) のクリップ開始位置に「まだ居ない」 なら そこへ、 「既に居る」 なら
    /// 1.1.1 (song 先頭 = beat 0) へ移動する (= 2 度押しで先頭)。 clip が無ければ
    /// 先頭。 transient な押下回数 state を持たず、 現在位置だけで分岐するので
    /// 無効化するものが無い (SSoT)。 `seek_playhead_to` 経由なので停止中/再生中の
    /// どちらでも効き、 ホーム (`home_beat`) も追従する。
    pub(crate) fn goto_timeline_home(&mut self) {
        // 先頭 (時間的に最初) のクリップの頭。 clip が無ければ None。
        let first = common::timing::content_bounds_beats(self.cur.song_doc.song()).map(|(lo, _)| lo);
        // トグルは **live playhead 位置でなく直前の Home 結果**
        // (`home_toggle_at_first`) で判定する。 位置導出だと再生中に playhead が
        // 毎フレーム進んで 2 度押しが成立せず、 長尺では f32/f64 の丸め差が EPS を
        // 超えて先頭へ戻れない (レビュー指摘)。 flag は明示 seek / 停止でのみ
        // リセットされ、 再生中の playhead poll では触らないので、 再生中でも
        // 確実にトグルする。 clip が無ければ常に 1.1.1。
        let go_to_start = self.cur.peph.home_toggle_at_first || first.is_none();
        let target = if go_to_start {
            0.0
        } else {
            first.unwrap_or(0.0)
        };
        // `seek_playhead_to` が flag を false に戻すので、 設定はその後に行う。
        self.seek_playhead_to(target);
        self.cur.peph.home_toggle_at_first = !go_to_start;
        // アレンジを横スクロールして移動先を可視化 (Home は左端寄せ)。
        self.reveal_beat_in_arrange(target, true);
    }

    /// `End` キー (r.md #10): プレイヘッドを content 終端 (最後のクリップの直後 =
    /// 全クリップの `max(start + length)`) へ移動する。 clip が無ければ先頭
    /// (beat 0)。 `seek_playhead_to` 経由なので停止中/再生中どちらでも効く。
    pub(crate) fn goto_timeline_end(&mut self) {
        let target = common::timing::content_bounds_beats(self.cur.song_doc.song())
            .map(|(_, hi)| hi)
            .unwrap_or(0.0);
        self.seek_playhead_to(target);
        // アレンジを横スクロールして終端を可視化 (End は右端寄せ)。
        self.reveal_beat_in_arrange(target, false);
    }

    /// Home/End のシーク後、 アレンジビューを横スクロールして目標拍を可視にする
    /// (r.md #10 user 要望「移動に合わせてスクロールも」)。 `at_start=true` (Home) は
    /// 目標を左端近くに、 `false` (End) は右端近くに置く。 canvas 幅が未確定 (0、
    /// 初回描画前) なら左端寄せにフォールバック。 `arrange_scroll_beat` は tick の
    /// 再生追従と同じ「左端拍」なので、 再生中に follow が ON なら次 tick が上書き
    /// する (= 新しい playhead を追い続ける、 意図どおり)。
    fn reveal_beat_in_arrange(&mut self, beat: f64, at_start: bool) {
        if self.camera_drives_screen() {
            return; // 移動先のショットの画面になる。
        }
        // 端に貼り付けず少し余白を残す (px で取る。拍で取るとサンプル単位まで拡大したとき画面外へ出る)。
        const MARGIN_PX: f32 = 24.0;
        let beat = beat.max(0.0);
        let zoom = self.cur.view.look.arrange_zoom_x.max(f32::MIN_POSITIVE);
        let visible = self.arrange_visible_beats();
        let margin = f64::from(MARGIN_PX / zoom);
        let scroll = if at_start || visible <= 0.0 {
            beat - margin
        } else {
            // End: 目標を右端の少し内側に置き、 手前の content を見せる。
            beat - visible + margin
        };
        self.cur.view.look.arrange_scroll_beat = scroll.max(0.0);
    }

    /// A7: `SetSlotPlugin` を送る `device_id` を応答待ち (`pending_plugin_loads`) に積む。停止中に押した再生は、
    /// これが空になるまで預かる (`start_transport`) — 全トラックが同じ buffer から鳴り出す。
    ///
    /// **再生中なら止めない** (ランチャーのセルもアレンジもそのまま進む)。読み込みの間どう鳴るかは
    /// [`crate::state::PendingLoad::holds_track`]: 鳴っているトラックへ置いた device は素通しのまま確定を待ち、
    /// まだ鳴っていないトラック (開いた / 有効に戻した) は確定まで engine がグラフに入れない (r.md #131)。
    ///
    /// v29: 要求 generation を採番して返す (呼び出し側は `SetSlotPlugin`
    /// に載せる)。 応答 (`SlotPluginLoaded` / `SlotPluginLoadFailed`) は
    /// この generation と一致するものだけ受理される (stale 応答 race guard)。
    pub(crate) fn track_pending_load(&mut self, device_id: u64) -> u64 {
        self.ipc.next_plugin_load_generation =
            self.ipc.next_plugin_load_generation.wrapping_add(1).max(1);
        let generation = self.ipc.next_plugin_load_generation;
        // 新しい load 要求が in-flight になった時点で、 直近の失敗理由は
        // 「現在の状態」 ではなくなる (インスペクタの「未ロード」表示もここで
        // 消える)。 SetSlotPlugin を送る全経路がこの関数を通るので、 ここが
        // 失敗 entry を落とす唯一の口。失敗した device は素通しで鳴っていたので、載せ直す間もトラックを止めない。
        // 応答待ちの device を頼み直すなら前の判定を引き継ぐ (置き場所に残す音があるかは頼み直しで変わらない)。
        let failed = self.cur.pipc.failed_plugin_loads.remove(&device_id);
        let previous = self.cur.pipc.pending_plugin_loads.get(&device_id);
        let load = PendingLoad {
            generation,
            lost: failed.as_ref().is_some_and(PluginProblem::is_lost) || previous.is_some_and(|load| load.lost),
            holds_track: failed.map(|_| false).or(previous.and_then(|load| load.holds_track)),
        };
        self.cur.pipc.pending_plugin_loads.insert(device_id, load);
        if self.cur.transport.pending_play.is_some() {
            self.ui_ephemeral.status_message = format!(
                "プラグイン読み込み中... (残 {})",
                self.cur.pipc.pending_plugin_loads.len()
            );
        }
        generation
    }

    /// 停止を **要求する** 唯一の口。 実際に止まったことの反映 (録音セッションを閉じる /
    /// 停止位置の確定) は、engine が止まったのを観測した [`Self::on_transport_stopped`]
    /// が行う。
    ///
    /// 録音セッションだけはここでも即座に閉じる。ユーザーが明示的に止めた以上、
    /// 観測が届くまでの数十 ms に鍵盤を叩いたぶんが録音に混ざってはいけない。
    /// クローズは冪等なので二重に呼ばれても害はない。つまみの録音も同じ (書き出しは、この直後の曲をそのまま焼く)。
    ///
    /// 読み込み待ちで預かった再生 (A7 の `pending_play`) も取り消す —
    /// 止めた後に読み込みが確定して (応答 / 失敗 / 読み込み中の device を消す undo) 勝手に走り出さないように。
    pub(crate) fn stop(&mut self) {
        self.cur.transport.pending_play = None;
        self.cur.transport.pending_play_cell_from = None;
        self.drop_unreserved_cell_takes();
        self.end_param_recordings();
        self.send_audio(AudioCommand::Stop { project: self.pk() });
        self.close_recording_session();
        // 走り出す前に止めたら、止まったという観測は来ない。
        self.cur.recording.ended_by_render &= self.cur.transport.is_playing;
    }

    /// engine が止まったことを観測したときの後始末 (r.md #51)。
    ///
    /// 手動停止・曲末の auto-stop・書き出し・パニックが **すべてここへ収束する**
    /// (子プロセスの crash だけは観測が来ないので、`replace_child` が自分で畳む)。 r.md #121: プレイヘッドは **止まった位置に留める**
    /// (ホームへは戻さない、 engine のカーソルも動かさない)。 次の Space は
    /// `start_transport` がホームへ頭出しする。
    pub(crate) fn on_transport_stopped(&mut self) {
        // 録音は transport に乗るモードなので、止まったら必ず閉じる
        // (旧実装は stop() が録音フラグに触れず、停止後も Rec が点灯したまま
        // 凍ったプレイヘッドへノートが積み上がっていた)。
        self.close_recording_session();
        self.cur.recording.ended_by_render = false;
        self.update_param_recordings();
    }

    /// パニック — 鳴っている全ての音を即座に止める。
    ///
    /// 1. 再生中なら [`Self::stop`] で transport を止める（sequencer note-off を
    ///    flush、audio clip / metronome を停止。playhead は止まった位置に留まる）。
    /// 2. 全 plugin を `ReinitAllPlugins`（deactivate→activate）で再初期化し、
    ///    note-off を無視する音源（VCV Rack 2 の hold voice）/ reverb tail /
    ///    鍵盤プレビューの stuck note / 自己発振まで確実に黙らせる。WAV 書き出し
    ///    開始時のクリーンリセットと同じ機構をそのまま流用する（ユーザー要望）。
    ///
    /// 書き出し中（offline render / 映像）は freewheel を壊さないよう no-op。
    /// reinit は fire-and-forget — 返信の `PluginsReinitDone` は pending_export が
    /// 無いので handler 側で無視される。
    ///
    /// クリック対策: `ReinitAllPlugins` は全 plugin を audio engine の mix から
    /// 一瞬で外すので、 master がフル音量のまま外すと段差クリック（「ビープ」）に
    /// なる。 そこで:
    /// 1. まず engine に `Panic` を送って master を declick フェードアウト →
    ///    **ミュート保持** させる。
    /// 2. reinit を [`PANIC_REINIT_DELAY`] だけ遅延させ、 plugin の detach が
    ///    master ミュート後に起きるようにする（`on_tick` が遅延 reinit を発火）。
    /// 3. reinit 完了通知 `PluginsReinitDone` を受けたら engine に `PanicRelease`
    ///    を送り、 master をフェードインで戻す（`panic_release_pending`）。
    ///
    /// ミュート解除を固定タイマーでなく**実際の reinit 完了**に結びつけることで、
    /// GUI メインスレッド stall や巨大 reinit でも、 plugin が mix に残ったまま
    /// master が戻る（クリック / reverb tail 復活）ことを防ぐ。engine 側にも
    /// plugin-host hang 用の安全 auto-release がある。
    pub(crate) fn panic(&mut self) {
        // オフライン描画 (書き出し / 解析 / Bounce / Glue) の最中は、停止と全 plugin の reinit が描画中の engine / host を
        // 崩すのでしない (描画中は engine がライブ出力を無音にするので、止める音も無い)。reinit は全タブの plugin に
        // 効くので、裏のタブの描画も見る。
        if self.any_tab_offline_render_busy() {
            return;
        }
        // r.md #51: `is_playing` で条件を付けない。 これは観測値なので、押した
        // 瞬間にはまだ true になっていない (= 録音を始めた直後のパニック) ことが
        // あり、そこで Stop を送らないと「全ての音を停止しました」が嘘になる。
        // stop() は要求 + 録音セッションのクローズだけで冪等。
        self.stop();
        // モニターで鳴らしている held は reinit が黙らせるので、こちらは
        // 台帳だけ畳む (残すと次の note-off で存在しない音を止めにいく)。
        self.cur.recording.monitor_notes.clear();
        // 試聴の列は transport と関わりなく進むので、残すとマスターが戻った後に続きが鳴る。
        self.stop_midi_capture_preview();
        self.stop_sampler_preview();
        self.send_audio(AudioCommand::Panic);
        self.cur.transport.panic_reinit_due = Some(std::time::Instant::now());
        self.cur.transport.panic_release_pending = true;
        self.ui_ephemeral.status_message = "パニック: 全ての音を停止しました".into();
    }

    /// パニックの起こし直しが済んだ: engine の declick hold を解き、静かになった mix へフェードで戻す。続けてもう一度
    /// 押されていて、その起こし直しがまだなら (`panic_reinit_due`)、前の返事では解かない。
    pub(crate) fn release_panic(&mut self) {
        if self.cur.transport.panic_release_pending && self.cur.transport.panic_reinit_due.is_none() {
            self.cur.transport.panic_release_pending = false;
            self.send_audio(AudioCommand::PanicRelease);
        }
    }

    /// 再生ループ (ON/OFF + 範囲) を更新する **唯一の口**。 session state を書き、
    /// 同じ値を `AudioCommand::SetLoop` で engine へ送る (ON/OFF と範囲を別経路に
    /// しない = SSoT)。 ループは `Song` に属さないので `edit_song()` を通さず、
    /// 従って undo にも dirty (`*`) にも影響しない — ズーム / スクロールと同じ
    /// 「聴き方の都合」 (`common::model::LoopRegion`)。 保存は `ViewState` 経由。
    pub(crate) fn set_loop_region(&mut self, region: common::model::LoopRegion) {
        let mut region = region;
        region.sanitize();
        if !region.has_range() {
            // 範囲は「未定義」 の正規形 (0/0) に畳む。 engine 側の
            // `effective_loop_bounds` はこれを見て曲全体へフォールバックする。
            region.start_beat = 0.0;
            region.end_beat = 0.0;
        }
        self.cur.transport.loop_region = region;
        self.send_audio(AudioCommand::SetLoop { project: self.pk(), region });
    }

    pub(crate) fn toggle_loop(&mut self) {
        let region = common::model::LoopRegion {
            enabled: !self.cur.transport.loop_region.enabled,
            ..self.cur.transport.loop_region
        };
        self.set_loop_region(region);
    }

    pub(crate) fn set_loop_range(&mut self, start: f64, end: f64) {
        let region = common::model::LoopRegion {
            start_beat: start,
            end_beat: end,
            ..self.cur.transport.loop_region
        };
        self.set_loop_region(region);
    }

    /// `R` キー: 選択素材の bounding range (= 最小 `start_beat` 〜 最大
    /// `start_beat + length_beats`) を loop 範囲に設定し、 loop ON + 再生開始。
    /// 既に loop ON かつ現在の loop 範囲が同じ bounding range と一致するなら
    /// loop を OFF にする (再生は維持)。
    ///
    /// 対象面 (`automation`) は root の `edit_surface` arbiter が解決した結果。
    /// その面の選択素材の bounding span を `arrange_selection_beat_span` で取る。
    /// **span が取れない (= 何も選択されていない) ときは、今ある loop 範囲の
    /// ON / OFF トグルにフォールバックする** (`P` と同じ `toggle_loop`)。
    /// 「範囲を作り直す材料が無いなら、今の範囲を出し入れする」 が自然で、
    /// 無反応 (旧 no-op) だとキーが死んでいるようにしか見えないため。
    pub(crate) fn loop_selected_clip_toggle(&mut self, automation: bool, sections: bool) {
        // r.md #128: Arranger の上では選択アレンジパートの範囲 (無ければ選択クリップへ倒す)。
        let span = if sections { self.selected_sections_beat_span() } else { None }
            .or_else(|| self.arrange_selection_beat_span(automation));
        let Some((start, end)) = span else {
            self.toggle_loop();
            return;
        };

        let current = self.cur.transport.loop_region;
        let same_range = same_span((current.start_beat, current.end_beat), (start, end));

        if current.enabled && same_range {
            self.set_loop_region(common::model::LoopRegion {
                enabled: false,
                ..current
            });
            return;
        }

        self.set_loop_region(common::model::LoopRegion {
            enabled: true,
            start_beat: start,
            end_beat: end,
        });
        self.seek_playhead_to(start);
        if !self.cur.transport.is_playing {
            self.play();
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::state::{PlayFrom, PlayRequest};
    use crate::test_support::headless_app;

    /// r.md #121 / #118: Stop はプレイヘッドを **止まった位置に留める**。 Space はホーム
    /// (最初の再生開始位置 / 明示 seek) から、 Shift+Space は止まった位置から再生し、
    /// どちらもホームを動かさない。 明示 seek だけがホームを動かす。
    #[test]
    fn stop_keeps_the_playhead_and_space_returns_to_home() {
        let mut app = headless_app();
        // まだホームが無い: 最初の再生開始位置がホームになる。
        app.cur.transport.playhead_beat = Some(4.0);
        app.play();
        assert_eq!(app.cur.transport.home_beat, Some(4.0));
        assert_eq!(app.cur.transport.playhead_beat, Some(4.0));

        // 9 拍目で止まる → プレイヘッドは 9 のまま、 ホームは 4 のまま。
        app.cur.transport.is_playing = true;
        app.cur.transport.playhead_beat = Some(9.0);
        app.cur.transport.is_playing = false;
        app.on_transport_stopped();
        assert_eq!(app.cur.transport.playhead_beat, Some(9.0), "Stop は止まった位置に留める");
        assert_eq!(app.cur.transport.home_beat, Some(4.0), "Stop はホームを動かさない");

        // Shift+Space: 9 から再生、 ホームは 4 のまま。
        app.play_continue();
        assert_eq!(app.cur.transport.playhead_beat, Some(9.0));
        assert_eq!(app.cur.transport.home_beat, Some(4.0));

        // 12 で止まる → Space はホーム (4) へ頭出しして再生。
        app.cur.transport.is_playing = true;
        app.cur.transport.playhead_beat = Some(12.0);
        app.play_continue();
        assert_eq!(app.cur.transport.playhead_beat, Some(12.0), "再生中の Shift+Space は何もしない");
        app.cur.transport.is_playing = false;
        app.on_transport_stopped();
        assert_eq!(app.cur.transport.playhead_beat, Some(12.0));
        app.play();
        assert_eq!(app.cur.transport.playhead_beat, Some(4.0), "Space はホームから");

        // 明示 seek (ruler click / F / Home / End) はホームも動かす。
        app.cur.transport.is_playing = false;
        app.seek_playhead_to(2.0);
        assert_eq!(app.cur.transport.home_beat, Some(2.0));
        assert_eq!(app.cur.transport.playhead_beat, Some(2.0));
    }

    /// 読み込み待ちで queue した再生は「どこから」 も一緒に覚える (Shift+Space は止まった位置から続く)。
    #[test]
    fn queued_play_remembers_where_to_start_from() {
        let mut app = headless_app();
        app.cur.transport.home_beat = Some(0.0);
        app.cur.transport.playhead_beat = Some(7.0);
        app.cur.pipc.pending_plugin_loads.insert(1, crate::state::PendingLoad::undecided(1));
        app.play_continue();
        assert_eq!(app.cur.transport.pending_play, Some(PlayRequest::plain(PlayFrom::Continue)));
        app.cur.pipc.pending_plugin_loads.clear();
        app.fire_pending_play();
        assert_eq!(app.cur.transport.pending_play, None);
        assert_eq!(app.cur.transport.playhead_beat, Some(7.0), "止まった位置から続く");
        assert_eq!(app.cur.transport.home_beat, Some(0.0), "ホームは据え置き");
    }
}
