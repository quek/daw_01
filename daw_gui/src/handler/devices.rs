//! handler::devices — plugin load/gui/chain/sidechain/parallel-out + device 削除 + state round-trip
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use std::collections::HashSet;

use crate::state::project::OpenEditor;
use crate::state::*;
use crate::app_types::*;
use crate::handler::device_guard::{self, DeviceOp};
use crate::handler::history::PluginStateWriteBack;
use crate::handler::plugin_dirty::{PluginStateDigest, SavedPluginState, missed_devices};
use common::model::InstrumentSource;
use common::plugin_format::PluginFormat;
use common::protocol::{AudioCommand, EditorRoute, PluginCommand, SlotState};

/// `PluginInstance::hybrid_instrument` の決め方: 楽器と名乗り、main の音声入力も持つ。
pub(crate) fn is_hybrid_instrument(e: &common::plugin_db::PluginEntry, ports: common::port_config::PortConfig) -> bool {
    ports.has_audio_input && PluginCategory::of_entry(e).contains(&PluginCategory::Instrument)
}

/// `SlotPluginLoaded` で chain[i] を作り直すときの instance。 **load が権威を持つ
/// 値だけを差し替え、 それ以外はユーザー所有の既存値を全部温存する**:
/// - 差し替える: `id` (安定 device id、 `with_ports` は sentinel 0 で作る)、
///   `plugin_id`、 `aux_output_count` (plugin が報告した aux 出力数)、 `ports`
///   (解決規則は `PortConfig::resolve` 一本。 DB を優先すると DB と保存値が食い違う
///   環境で load 応答のたびに書き換わり「開いただけで `*`」)、`hybrid_instrument`
///   (DB の名乗り。DB に無ければ既存値)。
/// - 温存する: `state` / `aux_inputs` / `aux_outputs` (sidechain / パラアウト配線) /
///   `ara_archive` (r.md #5) / `send_all_keys_to_plugin` (r.md #36) / `bypassed`
///   (r.md #105) / `format`。 `..prev.clone()` で **field を列挙しない** — 旧実装は
///   tuple に 1 つずつ書き写しており、 field を足すたびに漏れて「再ロードで設定が消え、
///   no-op 判定が誤って dirty 化する」 (r.md #9) を繰り返していた。
///
/// 既存が無い (`None`) ときは CLAP 既定で新規に作る。
/// r.md #110: `ids` (plugin / Parallel / chain) を Song から抜き、 消えた plugin を所有 track と
/// 一緒に返す (副作用 = VOICEVOX / Transform の降ろし判定に使う)。
fn remove_devices_and_chains(
    song: &mut common::model::Song,
    ids: &[u64],
) -> Vec<(u32, common::model::PluginInstance)> {
    let mut removed: Vec<(u32, common::model::PluginInstance)> = Vec::new();
    for &id in ids {
        // plugin / Parallel は device として、 chain は親 Parallel から抜く。
        let (track_id, devices): (u32, Vec<common::model::Device>) =
            if let Some(track_id) = song.device_owner_track(id) {
                (track_id, song.remove_device(id).into_iter().collect())
            } else if let Some(track_id) = song.chain_owner_track(common::model::ChainRef::Chain(id)) {
                (track_id, song.remove_chain(id).map(|c| c.devices).unwrap_or_default())
            } else {
                continue;
            };
        removed.extend(common::model::plugins(&devices).map(|p| (track_id, p.clone())));
    }
    removed
}

fn reloaded_instance(
    prev: Option<&common::model::PluginInstance>,
    device_id: u64,
    plugin_id: String,
    aux_output_count: u8,
    aux_input_count: u8,
    instance_ports: Option<common::port_config::PortConfig>,
    db_entry: Option<&common::plugin_db::PluginEntry>,
) -> common::model::PluginInstance {
    use common::port_config::PortConfig;
    // 読み込んだ instance が報告した port 構成が正。保存された写し (と plugin DB) は、
    // instance から分からないときの代わりでしかない — 写しは port の調べが失敗していた頃の値で
    // 固まることがあり、そのままだと note が届かない楽器になる (Renoise Redux で実際に起きた)。
    let ports = |existing: PortConfig| instance_ports.unwrap_or_else(|| PortConfig::resolve(existing, db_entry.map(port_config_of)));
    let base = match prev {
        Some(p) => {
            let mut next = common::model::PluginInstance { ports: ports(p.ports), ..p.clone() };
            // 別の plugin に替わったら、前のものの音色の名前と、param の値・番号は意味が無い。
            if next.plugin_id != plugin_id {
                next.plugin_id = plugin_id;
                next.preset = None;
                next.param_keys = std::sync::Arc::default();
                next.param_values.clear();
                next.complete_param_values();
            }
            next
        }
        None => common::model::PluginInstance::with_ports(
            plugin_id,
            PluginFormat::Clap,
            ports(PortConfig::default()),
        ),
    };
    let hybrid_instrument = db_entry.map_or(base.hybrid_instrument, |e| is_hybrid_instrument(e, base.ports));
    common::model::PluginInstance { id: device_id, aux_output_count, aux_input_count, hybrid_instrument, ..base }
}

impl AppData {
    // -------- Plugin GUI bridge --------------------------------------------

    /// r.md #65: エディタ窓のジオメトリが届いた (open 直後 / rect が変わったとき
    /// (ドラッグ中は確定後に 1 回) / close 直前)。
    ///
    /// 窓を所有するのは plugin-host なので daw_gui は **記録するだけ**。値は
    /// `snapshot_view_state` でプロジェクトへ書き出され、次の `OpenSlotGuiEmbedded`
    /// に載って復元される。「見方の都合」なので dirty は立てない
    /// (memory `project_dirty_flag_rule`)。
    pub(crate) fn on_gui_geometry(
        &mut self,
        device_id: u64,
        geometry: common::model::EditorWindowGeometry,
    ) {
        // 縮退サイズは記録しない (plugin-host 側の `persistable_geometry` が既に
        // 弾いているが、境界でも塞ぐ — 0 を保存すると次回 open で 1×1 の窓になる)。
        if geometry.width == 0 || geometry.height == 0 {
            return;
        }
        self.cur.view.plugin_editor_windows.insert(device_id, geometry);
    }

    pub(crate) fn on_gui_closed(&mut self, device_id: u64) {
        // The plugin-host process tore the editor window down (user clicked
        // the window's ✕, or the plugin self-closed). Drop our open-state.
        self.cur.pipc.open_plugin_guis.remove(&device_id);
        self.cur.camera.editors.opened.remove(&device_id);
        self.cur.camera.editors.closing.remove(&device_id);
        self.hide_device_window(device_id);
        // 窓と一緒にノブも消えたので、掴んだままなら End はもう来ない (Ctrl+Shift+W はキーで閉じられる)。
        self.forget_plugin_window_gestures_of(device_id);
        // r.md #65: エディタの open / close は **2 プロセスに跨って往復する**ので、
        // 片側のログだけでは「誰が閉じて誰が開き直したか」が決まらない。
        // 頻度は人の操作と同じなので info で常設する。
        tracing::info!(
            device_id,
            still_open = self.cur.pipc.open_plugin_guis.len(),
            "plugin editor closed (SlotGuiClosed from plugin-host)"
        );
    }

    // Args mirror the `SlotPluginLoadedFromChild` AppEvent (= the IPC
    // message's fields); bundling them into a struct would just shuffle the
    // same data, so allow the wide signature.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_plugin_loaded_from_child(
        &mut self,
        device_id: u64,
        id: String,
        _name: String,
        shmem_id: String,
        token: common::protocol::InstanceToken,
        // Phase 6 review (silent corruption fix): plugin_host が saved state
        // を `state_load(&bytes)` で適用しようとして失敗したときの理由。
        // `Some(reason)` のとき plugin は default 状態で chain に居る ⇒
        // ユーザーには「設定が復元されなかった」 ことを status_message で
        // 知らせて、 必要なら再 load / preset 適用してもらう。
        state_load_error: Option<String>,
        // パラアウト (docs/plan_paraout.md): plugin が宣言した aux 出力ポート数。
        // 再構築する PluginInstance に焼き込み、インスペクタの「パラアウト展開」
        // / ルーティング行が使う。
        aux_output_count: u8,
        // r.md #110: plugin が宣言した aux 入力ポート数 (SC 制御の表示 gate)。
        aux_input_count: u8,
        // 読み込んだ instance が実際に持つ port 構成。保存された写しより優先する
        // (`reloaded_instance`)。`None` は instance からは分からない (builtin など)。
        instance_ports: Option<common::port_config::PortConfig>,
        // v29 世代 guard: `SetSlotPlugin` に載せた要求世代の echo。
        generation: u64,
    ) {
        // v29 世代 guard (`docs/plan_arch_refactor.md` §7): 最新要求世代の
        // 応答のみ受理する。 A→B と連続差し替えしたとき、 A の stale 応答が
        // B を載せた song device を巻き戻すのを防ぐ。 entry が無い (= 既に
        // 最新世代を処理済み / disconnect で clear 済み) 場合も stale 扱い。
        match self.cur.pipc.pending_plugin_loads.get(&device_id) {
            Some(load) if load.generation == generation => {}
            latest => {
                tracing::warn!(
                    device_id,
                    generation,
                    ?latest,
                    "stale SlotPluginLoaded ignored (generation guard)"
                );
                return;
            }
        }
        // chain の該当位置に `PluginInstance` を書き戻すために、 いまの
        // 所属 track と位置を **その場で引き直す** (保持はしない)。
        let coords = find_device_by_id(self.cur.song_doc.song(), device_id);

        // SSoT (code review 2026-06-06): audio engine に `ProcessData` shmem を
        // 開かせる。 incoming bridge の stale clone ではなく、 respawn で
        // 差し替わる live な `self.ipc.audio_tx` から送ることで、 audio respawn
        // 後にロードした plugin の音が出なくなる bug を防ぐ。 v29: 配置は
        // daw_audio が Song から解決するので device_id + shmem_id のみ。
        self.send_audio(AudioCommand::OpenPluginShmem { project: self.pk(), device_id, shmem_id, token });

        let Some((track_id, index)) = coords else {
            // device が song から消えている (load 中に削除された等)。 shmem は
            // 開いたままでも engine 側は Song に居ない device を schedule しない。
            // pending だけ解放して終了。
            self.cur.pipc.pending_plugin_loads.remove(&device_id);
            self.settle_loading_device(device_id);
            tracing::warn!(device_id, %id, "SlotPluginLoaded for a device no longer in the song");
            return;
        };
        // 載ったままの plugin の言い直し (engine を起こし直した後など) なら、設定を戻せたかは前に聞いている。
        let said_again = self.cur.pipc.loaded_devices.get(&device_id).is_some_and(|d| d.token == token);
        if !said_again {
            // r.md #165: 開いた直後なら、設定を戻せたかを一覧のために控える。
            self.cur.load_report.note_state_load(device_id, state_load_error.as_deref());
            self.cur.pipc.plugin_state_baseline.note_loaded(device_id, state_load_error.is_none());
        }
        if let Some(reason) = state_load_error.filter(|_| !said_again) {
            // 利用者に見せる文言なのでトラックは表示名で出す (id はヘッダのどこにも出ていない、r.md #133)。
            let msg = format!(
                "Plugin state 復元失敗 (トラック「{}」 device {index}, id={id}): {reason}",
                self.cur.song_doc.song().track_display_name(track_id)
            );
            tracing::error!(track = track_id, index, %id, %reason, "state_load failed (notified by plugin host)");
            self.ui_ephemeral.status_message = msg;
        }
        // r.md #160: この device の「閉じるときに比べる基準」はまだ無い (読み込みが全部確定したら取る)。
        self.mark_plugin_state_baseline_due();
        // device 単位での load 状態 cache。 reconcile の device-level diff
        // (Undo で plugin 構成が変化した場合の同期) と、 track 削除前の
        // `ClosePluginShmem` の対象確認 (use-after-free deadlock 防止) に使う。
        self.cur.pipc.loaded_devices.insert(
            device_id,
            LoadedDeviceInfo {
                plugin_id_str: id.clone(),
                token,
            },
        );
        // 注意: ここでトラックを足してはいけない。 子プロセスの
        // 応答が Song の構造 (トラック) を作ると、 track を 1 本も持たず master fx
        // だけを持つプロジェクトを開いたときに、 その load 応答が幽霊トラック
        // トラックを生やして **開いただけで `*`** が付く (r.md #9)。
        // 空プロジェクトへの最初の 1 本はユーザー操作の側 (plugin picker) が作る。

        // resolve ports from the plugin DB (役割導出の入力)。 不在なら既存値を
        // 引き継ぐ (= reconcile 由来の再 load で既存 instance がある場合)。
        let db = self.ipc.plugin_db.clone();

        // 単一デバイスチェーン: master は `master_fx_chain`、 通常 track は
        // `Track.devices` に flat な device index で reconcile する。
        // PR4.5 sidechain wiring preservation: when a plugin finishes
        // loading via SlotPluginLoaded, we replace the existing
        // PluginInstance with a fresh one carrying the resolved id +
        // saved state, but **must preserve `aux_inputs` and
        // `aux_outputs`** — otherwise wiring set by the user (or loaded
        // from a saved .daw file) gets clobbered to `Vec::new()` here,
        // which then (a) makes the inspector dropdown display "—" instead
        // of the wired source / destination track, and (b) propagates to
        // daw_audio via the next LoadSong, killing the `NodeOp::Key` /
        // ParallelOutTap in `compile_schedule`. パラアウト
        // (docs/plan_paraout.md) も sidechain と同じく再ロードで生存させる。
        // r.md #9: no-op 検出付き normalize を使う。 保存ファイルと同一な再構築
        // (= 現行バージョンで保存した project の SlotPluginLoaded) では epoch を
        // bump させず、 「開いただけで '*' が付く」 のを防ぐ。 `coords` が既に
        // Some (= device は song に在る) と保証しているので、 chain lookup は成功
        // し、 実行された (= export 中でない) なら placed=true。
        let placed = self
            .normalize_song_checked(move |song| {
                // r.md #110: 所属 chain (top-level / Parallel 内) に関わらず安定 id で引く。
                let Some(slot) = song.plugin_by_id_mut(device_id) else {
                    return false;
                };
                let db_entry = db.as_ref().and_then(|db| db.find_by_id(&id));
                let inst = reloaded_instance(
                    Some(&*slot),
                    device_id,
                    id.clone(),
                    aux_output_count,
                    aux_input_count,
                    instance_ports,
                    db_entry,
                );
                // no-op 検出 (r.md #9): 再構築結果が既存と同一なら epoch を bump
                // させない (= dirty 化 / 冗長な LoadSong 再送をしない)。 内容が本当に
                // 変わったとき (旧 file の port 解決 / 手動 plugin 挿入) だけ true。
                let is_change = *slot != inst;
                *slot = inst;
                is_change
            })
            .is_some();
        if !placed {
            // 書き出し中で Song を書き換えられない (device の所在は上の `coords` で確かめてある)。instance の
            // 再構築と finalize はしないが、読み込み自体は確定している (host に載り、engine に登録を送った) ので
            // 応答待ちからは外す — 外さないと r.md #131 の「読み込み中」が残り、このトラックが鳴らないままになる。
            self.cur.pipc.pending_plugin_loads.remove(&device_id);
            self.settle_loading_device(device_id);
            return;
        }

        // ユーザーが手動追加した plugin の load 完了 finalize:
        // (1) daw_audio へ LoadSong を再送して新 plugin を signal path に入れる。
        //     従来この add path だけ audio 再 sync が欠落しており、 save 等 次の
        //     flush_song_sync まで signal に反映されなかった (= bug)。
        // (2) GUI 自動 open を frame loop に queue する。
        // (r.md #5 ARA2) A (re)loaded plug-in at this slot is a brand-new
        // instance with an empty ARA document, even if the slot's clip set is
        // unchanged (e.g. the user re-inserted the same ARA plug-in). The ARA
        // sync cache is keyed by device_id + clip set, so without dropping
        // the cached entry here the next sync sees "no change" and never sends
        // `SetupAraDocument` to the new instance — leaving it with no regions, so
        // it renders silence and its empty playback renderer stalls the engine.
        self.cur.pipc.ara_doc_cache.remove(&device_id);
        // Song が変わらない再ロード (undo / redo の reconcile、r.md #131 の有効化) は epoch が進まず、次の frame flush が
        // 来ない = 上で捨てた document を誰も送り直さない。ここで差分 sync を回す (この device だけが cache に居ないので
        // この device だけが組み直される)。
        self.sync_ara_documents();

        // 新 plugin の audio 再 sync は edit_song の epoch bump 経由 (下で読み込み中から外す前に flush する)。
        // pending_added_plugin_finalize は消費する。
        if let Some(open_gui) = self.cur.pipc.pending_added_plugin_finalize.remove(&device_id)
            && open_gui
        {
            self.cur.pipc.gui_open_requests.push(device_id);
        }

        // A7: this load is done. 読み込み待ちの再生 / オフライン描画は、全部揃ったらこの event の終わりに
        // `resume_after_plugin_loads` が出す。
        self.cur.pipc.pending_plugin_loads.remove(&device_id);
        // r.md #131: 登録 (上の `OpenPluginShmem`) の後に engine の「読み込み中」から外す = このトラックはここから鳴る。
        // 上の再構築で ports / aux 数が変わった (送っていない構造がある) ときは、その構造を先に届けてから外す — 先に
        // 外すと次の `LoadSong` までこのトラックが古い配線で鳴る。後回しにすると、この event の終わりに始まる預かった
        // オフライン描画 (`resume_after_plugin_loads`) が、まだ外れていない表で焼く。
        self.flush_song_sync();
        self.settle_loading_device(device_id);
        if self.cur.pipc.pending_plugin_loads.is_empty() && self.cur.transport.pending_play.is_some() {
            self.ui_ephemeral.status_message.clear();
        } else if !self.cur.pipc.pending_plugin_loads.is_empty() && self.cur.transport.pending_play.is_some() {
            self.ui_ephemeral.status_message = self.loading_note();
        }

        // PR-V3: builtin VOICEVOX が load されたら、 直後に歌詞 metadata を
        // flush して背景 synth を trigger する。 device が `loaded_devices`
        // に登録された後でないと sync_vocal_metadata が skip するため、 ここで
        // 明示呼び出し。 単一デバイスチェーン化で「instrument slot」 という
        // 区分は無いので、 全 device load 後に呼ぶ (sync_vocal_metadata 内で
        // VOICEVOX device のみ拾うので overhead は最小)。
        // r.md #27: (re)load 直後の builtin plugin は fresh (synth cache 空) なので、
        // metadata 差分キャッシュから該当 device を落として初回 flush を必ず送る
        // (= seed 合成。project 切替 / plugin 差替で device_id が再利用されても確実に
        // 再送。cache が残ったままだと「同じ metadata」判定で送信 skip → 無音になる)。
        self.cur.pvv.voicevox_metadata_sent.remove(&device_id);
        self.sync_vocal_metadata();
    }

    /// plugin_host で `SetSlotPlugin` が失敗した (`load_plugin` Err か
    /// `ProcessDataHandle::create` Err) 通知を受けたときの後処理。
    ///
    /// A7 の `track_pending_load` で詰めた `pending_plugin_loads` の
    /// entry が plugin_host 側で消費されないと、 「プラグイン読み込み
    /// 中...」 status のまま `pending_play` が永久に flush されない
    /// (= 再生不能) になる。 失敗 = ロード round-trip 完了 と等価
    /// 扱いで pending を解放する (queue した再生 / オフライン描画はこの event の
    /// 終わりに `resume_after_plugin_loads` が出す)。
    ///
    /// Song の slot は touch しない: 旧 plugin が居れば継続再生、 reconcile
    /// 由来で旧無し → slot 空のまま。 ユーザーには status_message でエラー
    /// を表示するだけ。
    pub(crate) fn on_plugin_load_failed_from_child(
        &mut self,
        device_id: u64,
        plugin_id: String,
        reason: String,
        generation: u64,
    ) {
        // v29 世代 guard: loaded と対称 (最新世代の失敗のみ pending を解放)。
        match self.cur.pipc.pending_plugin_loads.get(&device_id) {
            Some(load) if load.generation == generation => {}
            latest => {
                tracing::warn!(
                    device_id,
                    generation,
                    ?latest,
                    "stale SlotPluginLoadFailed ignored (generation guard)"
                );
                return;
            }
        }
        tracing::error!(
            device_id,
            %plugin_id,
            %reason,
            "plugin load failed (notified by plugin host)"
        );
        let lost = self.cur.pipc.pending_plugin_loads.remove(&device_id).is_some_and(|load| load.lost);
        // r.md #131: 読み込みは失敗で確定した — engine の「読み込み中」から外し、この device は素通しで鳴る。
        self.settle_loading_device(device_id);
        // 失敗を「そのセッション中ずっと無音」で終わらせない: device を
        // 「未ロード」としてインスペクタに出し、 明示的な再 load
        // (`DeviceEvent::ReloadDevice`) の対象にする。 自動リトライはしない
        // (plugin 側の恒常的な失敗で無限ループになる)。
        let problem = if lost { PluginProblem::Lost } else { PluginProblem::LoadFailed };
        self.cur.pipc.failed_plugin_loads.insert(device_id, problem(reason.clone()));
        // load 失敗時は finalize 予約も取り消す (stale entry が後の project-load で
        // 誤 sync / 誤 open しないように)。
        self.cur.pipc.pending_added_plugin_finalize.remove(&device_id);
        // 失敗も確定 (`on_plugin_loaded_from_child` と対称): 失敗で空になったら、読み込み待ちの再生 / オフライン描画は
        // この event の終わりに `resume_after_plugin_loads` が出す。
        if self.cur.pipc.pending_plugin_loads.is_empty() && self.cur.transport.pending_play.is_some() {
            self.ui_ephemeral.status_message =
                format!("プラグイン読み込み失敗: {plugin_id} ({reason})");
        } else if !self.cur.pipc.pending_plugin_loads.is_empty() && self.cur.transport.pending_play.is_some() {
            // まだ他の load が走っているなら、 残数表示を更新しつつエラーは
            // 上書き (最新の状況をユーザーに見せる)。
            self.ui_ephemeral.status_message = format!(
                "プラグイン読み込み失敗: {plugin_id} ({reason}) — 残 {}",
                self.cur.pipc.pending_plugin_loads.len()
            );
        } else {
            // 預かった再生は無い (再生中 / 停止中のどちらも) ので、単に status にエラーを出すだけ。
            self.ui_ephemeral.status_message =
                format!("プラグイン読み込み失敗: {plugin_id} ({reason})");
        }
    }

    /// 載っていた plugin の音が出なくなった (`SlotPluginLost` / `PluginUnresponsive`)。「未ロード」としてインスペクタに出し
    /// (再読込で戻せる)、その音が抜けたまま描かないように、進行中の描画を中止して知らせる。戻るまで描画は始められない
    /// ([`Self::refuse_render`])。
    pub(crate) fn on_plugin_silenced(&mut self, device_id: u64, problem: PluginProblem) {
        if self.is_set_aside(device_id) {
            // 起こし直す前の host についての知らせが、後から届いた。読んでいないことは知らせてある。
            return;
        }
        tracing::error!(device_id, ?problem, "plugin silenced");
        let song = self.cur.song_doc.song();
        let name = song.plugin_by_id(device_id).map_or_else(|| format!("device {device_id}"), |p| self.resolve_name(p));
        let reason = format!("プラグイン {name}: {}", problem.why());
        match self.cur.pipc.pending_plugin_loads.get_mut(&device_id) {
            // 載せ直しを頼んであれば、その返事がこの後に来る。
            Some(load) => load.lost = true,
            None => {
                self.cur.pipc.failed_plugin_loads.insert(device_id, problem);
            }
        }
        // 続けて別の plugin も外れたら、画面に出ている「中止した」を消さない。
        let stopped = self.is_rendered(device_id) && self.abort_offline_renders(&reason)
            || self.ui_ephemeral.status_message.contains(RENDERS_STOPPED);
        let stopped = if stopped { format!("{RENDERS_STOPPED}。") } else { String::new() };
        self.ui_ephemeral.status_message = format!("{reason}。{stopped}この音は出ません ({LOST_PLUGIN_RECOVERY})");
    }

    /// ロードに失敗した device をユーザーの明示操作で再 load する
    /// (インスペクタの Rack の、失敗した plugin 行の「再読込」ボタン)。
    ///
    /// 失敗した device は、鳴らせる instance が plugin_host に無いまま song に残るので、
    /// 放置するとそのセッション中ずっと無音で、 復旧手段が「project を開き
    /// 直す」しか無かった。 **自動リトライはしない** — plugin 側の恒常的な
    /// 失敗 (プラグインのファイルの欠損 / activate 失敗) で無限ループになるため、 再試行の
    /// トリガーは常にユーザーの意思。
    ///
    /// 保存済み state (`PluginInstance.state`) 込みで送るので、 一時的な
    /// 失敗 (shmem 名衝突など) から復帰したときは音色も復元される。初期化し直しに失敗した instance が host に
    /// 残っていれば、host はその instance の設定 (保存した後の変更を含む) を使う。
    pub(crate) fn reload_device(&mut self, device_id: u64) {
        let song = self.cur.song_doc.song();
        let Some(inst) = song.plugin_by_id(device_id).cloned() else {
            return;
        };
        // 内蔵映像 FX は plugin_host に載らない device なので再 load の
        // 対象にならない (そもそも load 失敗も起きない)。 r.md #131: 無効トラックの device も載せない。
        if inst.ports.is_video() || !self.is_live_device(device_id) {
            return;
        }
        if self.ipc.stuck_plugin.is_some() {
            self.restart_stuck_plugin_host();
            return;
        }
        let name = self.resolve_name(&inst);
        if self.restore_device(&inst) {
            self.ui_ephemeral.status_message = format!("再読込中: {name}");
        } else {
            self.ui_ephemeral.status_message =
                format!("再読込できません: {name} (プラグインが見つかりません)");
        }
    }

    /// plugin_host がこの device の `ProcessData` shmem を破棄した通知
    /// (`SlotPluginShmemReleased`)。 audio engine に `ClosePluginShmem` を
    /// 転送して stale mapping を落とす。
    ///
    /// **teardown のたびに必ず来る**ので、 replace (同 device に別 plugin を
    /// 載せ直す) でも close が新 mapping の `OpenPluginShmem` に先行する。
    /// daw_gui は plugin event を受信順に処理し、 audio 宛の送信も同じ順序で
    /// 流れるため、 「Released → Loaded」 が 「Close → Open」 に保存される。
    ///
    /// SSoT (code review 2026-06-06): stale な incoming-bridge clone では
    /// なく live `self.ipc.audio_tx` から送る (audio respawn 後に dangling
    /// shmem 参照が残るのを防ぐ)。
    pub(crate) fn on_plugin_shmem_released_from_child(&mut self, device_id: u64) {
        self.send_audio(AudioCommand::ClosePluginShmem { project: self.pk(), device_id });
    }

    /// plugin_host が plugin destroy を完了した通知を受けて、
    /// device 単位の daw_gui ローカル状態をクリーンアップする。
    /// shmem の close は必ず先行する `SlotPluginShmemReleased` が担うので
    /// ここでは送らない (SSoT — 二重送信しない)。
    pub(crate) fn on_plugin_unloaded_from_child(&mut self, device_id: u64) {
        // device が空になったので「未ロード」表示も畳む (再 load の対象は
        // song に残っている device だけ)。
        self.cur.pipc.failed_plugin_loads.remove(&device_id);
        self.forget_device_caches(device_id);
        // builtin VOICEVOX が外れたら合成状態 entry も消す (busy のまま残ると
        // overlay / スピナーが消えない)。plugin host も降ろすときに idle を報告するが二重防御。
        self.cur.pvv.voicevox_synth_status.remove(&device_id);
        // r.md #27: metadata 差分キャッシュも live device に揃える (unload された
        // device の stale entry を残さない。voicevox_synth_status と対称)。
        self.cur.pvv.voicevox_metadata_sent.remove(&device_id);
        // r.md #75: 再生ヘッド優先ヒントの送信記憶も同様 (device_id 再利用時に
        // 「もう送った」と誤判定して最初のヒントを落とさない)。
        self.cur.pvv.priority_sent.remove(&device_id);
        // 消えた device の PDC 寄与も畳む (0 = entry を落とす)。
        self.set_device_latency(device_id, 0, false);
        self.set_device_tail(device_id, common::protocol::TailLength::Unknown);
    }

    /// r.md #71 (プラグインのコピー / 移動): device 単位の帳簿から 1 台分を落とす。
    ///
    /// device_id keyed になったので **消える瞬間に明示的に消す**のが正しい
    /// (positional 時代は「index を詰めれば拾える」という理由で放置していたが、
    /// id keyed では詰める操作が無いので放置 = 永久に残る)。 落とす経路は
    /// unload 通知 / device 削除 / reconcile の RemoveDevice の 3 つ。
    pub(crate) fn forget_device_caches(&mut self, device_id: u64) {
        // 降ろした後に Undo で戻れば、ショットのためにまた開く。
        self.cur.camera.editors.tried.remove(&device_id);
        self.cur.camera.editors.opened.remove(&device_id);
        self.cur.pipc.loaded_devices.remove(&device_id);
        self.cur.pipc.plugin_params.remove(&device_id);
        self.cur.pipc.plugin_key_names.remove(&device_id);
        self.cur.pipc
            .plugin_param_values
            .retain(|k, _| k.device_id != device_id);
        self.cur.pipc.plugins_with_gestures.remove(&device_id);
        self.forget_plugin_window_gestures_of(device_id);
    }

    /// plugin host が報告した device の processing latency を engine へ中継する。
    ///
    /// r.md #9: 報告値は **実行時の観測値であって曲の中身ではない** ので `Song` に
    /// 書かない。 旧実装は track ごとに合計して `Track::reported_latency_samples`
    /// へ `edit_song_checked` で書き戻していたため、
    ///
    /// - 保存ファイルに合計値が載る (プラグイン更新 / サンプルレート違いで乖離する)
    /// - device の load 応答は 1 台ずつ届くので、 途中経過の**部分合計**や
    ///   「まだ応答が来ていない track = plugin 無し」 という誤認で 0 に潰す書き込みが
    ///   走り、 **保存済みプロジェクトを開いただけで `*` が付いた**
    ///
    /// という 2 つの問題があった。 いまは device 単位のまま engine へ送り、
    /// track / master の合計は `compile_schedule` が chain から導出する
    /// (集計の実装を GUI と engine に二重に持たない)。
    pub(crate) fn on_plugin_latency_changed(&mut self, device_id: u64, samples: u32, from_song: bool) {
        self.set_device_latency(device_id, samples, from_song);
    }

    /// プラグインが答えた響きの長さを、そのまま engine へ中継する。
    pub(crate) fn set_device_tail(&mut self, device_id: u64, tail: common::protocol::TailLength) {
        self.send_audio(AudioCommand::SetDeviceTail { project: self.pk(), device_id, tail });
    }

    /// `AudioCommand::SetDeviceLatency` を送る唯一の口。
    fn set_device_latency(&mut self, device_id: u64, samples: u32, from_song: bool) {
        self.send_audio(AudioCommand::SetDeviceLatency { project: self.pk(), device_id, samples, from_song });
    }

    pub(crate) fn toggle_slot_gui(&mut self, device_id: u64) {
        // r.md #71 (プラグインのコピー / 移動): アドレスは安定 device_id 一本。
        // cursor track に依存しないので、 表示チェーンが切り替わっても
        // 「どの device のボタンを押したか」 が変わらない。
        let song = self.cur.song_doc.song();
        // r.md #129: 内蔵 device は窓を持たず、 Rack の Par パネルを開閉する。
        if song.native_by_id(device_id).is_some() {
            self.toggle_rack_panel(common::model::RackPanelKey::Device(device_id));
            return;
        }
        let device = song.plugin_by_id(device_id);
        // 映像 FX (色補正 / Transform 等) は専用の video_fx パネル。 Par は device ごとに独立して
        // 開く (Q18)。 映像 device は plugin window を持たない。 字幕 (`builtin.video.subtitle`) は
        // Par も持たない (文字と書式はクリップの帯で編集する、r.md #158) ので何もしない。
        if let Some(d) = device
            && d.ports.is_video()
        {
            if !common::plugin_db::is_subtitle(d.format, &d.plugin_id) {
                self.toggle_rack_panel(common::model::RackPanelKey::Device(device_id));
            }
            return;
        }
        // 埋め込み GUI を持たない plugin (VOICEVOX builtin / GUI 無し CLAP・VST3) は
        // editor window を開けない。 代わりにインスペクタ内の param パネル (Par) をトグルする。
        if !self.device_has_editor_window(device_id) {
            self.toggle_rack_panel(common::model::RackPanelKey::Device(device_id));
            return;
        }
        // 既に開いていれば閉じる (toggle)。開いていなければ open_slot_gui で開く。
        // open 状態は open_plugin_guis (id → 送ったタイトル) で追跡。実 window は
        // plugin-host プロセスが所有するので、close は CloseSlotGui を送って
        // B 側に破棄させ、SlotGuiClosed の受信で map から除去する。
        let is_open = self.cur.pipc.open_plugin_guis.contains_key(&device_id);
        // r.md #65: 「GUI ボタンが押された」を 1 行で残す。押すたびに open / close が
        // 交互になるので、**このログが 2 行連続で出れば人が 2 回押した**と確定する
        // (= 自動で開き直っているのではない)。
        tracing::info!(device_id, is_open, "toggle_slot_gui (GUI button)");
        // カメラのために開いてあるが、ユーザーは自分の窓で使いたい。
        let borrowed = self.cur.camera.editors.opened.contains(&device_id) && !self.editor_opens_in_main(device_id);
        if is_open && self.editor_in_main(device_id) && (borrowed || !self.device_window_open(device_id)) {
            // ショットが隠している / カメラのために開いてある。閉じるのではなく、見せる。
            self.cur.camera.editors.opened.remove(&device_id);
            if self.editor_opens_in_main(device_id) {
                self.open_device_window(device_id);
            } else if let Some(open) = self.cur.pipc.open_plugin_guis.get_mut(&device_id) {
                open.in_main = false;
            }
            return;
        }
        if is_open {
            self.send_plugin(PluginCommand::CloseSlotGui { device: self.dev(device_id) });
            return;
        }
        self.open_slot_gui(device_id);
    }

    pub(crate) fn can_open_editor(&self, device_id: u64) -> bool {
        self.is_live_device(device_id) && self.device_has_editor_window(device_id)
    }

    /// `device_id` が自分のエディタ窓を開ける plugin か (`has_embedded_gui` = plugin DB が SSoT)。
    pub(crate) fn device_has_editor_window(&self, device_id: u64) -> bool {
        let song = self.cur.song_doc.song();
        song.plugin_by_id(device_id).is_some_and(|d| !d.ports.is_video() && self.has_embedded_gui(d.format, &d.plugin_id))
    }

    /// 指定 device のプラグイン GUI を embedded container window で開く。
    /// 既に開いていれば何もしない (重複 open 防止)。窓は plugin_host が作る
    /// (docs/plan_wayland_native.md)。`toggle_slot_gui` (手動トグル) と plugin 追加時の自動
    /// open の両方から使う。
    #[track_caller]
    pub(crate) fn open_slot_gui(&mut self, device_id: u64) {
        self.open_editor(device_id, true);
    }

    /// [`Self::open_slot_gui`]。`shown` が偽なら、窓を出さず、手元の画面にも出さない (カメラのショットが映す)。
    #[track_caller]
    pub(crate) fn open_editor(&mut self, device_id: u64, shown: bool) {
        // r.md #65: **呼び出し元を値の中に入れる。** 「開き直った」を見たとき、
        // 呼んだのが `toggle_slot_gui` (= ユーザーが GUI ボタンを押した) なのか
        // `drain_pending_gui_opens` (= plugin load 完了の自動 open) なのかで
        // 原因がまったく別になるのに、ログからは区別できなかった。
        tracing::info!(
            device_id,
            already_open = self.cur.pipc.open_plugin_guis.contains_key(&device_id),
            caller = %std::panic::Location::caller(),
            "open_slot_gui"
        );
        // r.md #131: 無効トラックの device は host に居ないので窓を開けない (インスペクタは「無効中」を出す)。
        if !self.can_open_editor(device_id) {
            return;
        }
        {
            if self.cur.pipc.open_plugin_guis.contains_key(&device_id) {
                return;
            }
            let title = self.plugin_editor_title(device_id);
            // the editor's window is created by the plugin-host process. daw_gui
            // only records open state and passes the window title.
            // r.md #65: エディタ窓の親にする **本体窓** (preview 窓ではない) は、runner が export した
            // xdg-foreign の handle で渡す。
            if self.ui_ephemeral.main_window_foreign_handle.is_none() {
                // 起きるのは本体窓の生成前だけ (frame loop 由来の open では起きない)。
                // plugin-host 側は親の無い窓として開く。
                tracing::warn!(
                    device_id,
                    "opening plugin editor without an owner window (main window not ready)"
                );
            }
            if crate::subprocess::editor_shell_disabled() {
                self.ui_ephemeral.status_message =
                    "プラグインのエディタを出せません (入れ子の compositor が落ちたため。daw_gui を起動し直すと戻ります)".into();
                return;
            }
            let in_main = if shown {
                self.editor_opens_in_main(device_id) && self.can_show_editors_in_main()
            } else if crate::handler::device_window::editors_reach_main() {
                true
            } else {
                return;
            };
            if in_main && shown {
                self.open_device_window(device_id);
            }
            let route = self.editor_route(device_id, in_main);
            self.cur.pipc.plugin_state_baseline.note_window_opened(device_id);
            self.cur.pipc.open_plugin_guis.insert(device_id, OpenEditor { title: title.clone(), route, in_main });
            self.send_plugin(PluginCommand::OpenSlotGuiEmbedded {
                device: self.dev(device_id),
                title,
                // r.md #65: 前回このプロジェクトで閉じたときの窓の位置 / サイズ。
                // 位置は常に、サイズは plugin-host が枠を出したとき (`should_offer_resize_frame`)
                // だけ使う (VST3 は `canResize` が false でも枠を出す)。
                geometry: self.cur.view.plugin_editor_windows.get(&device_id).copied(),
                owner_foreign_handle: self.ui_ephemeral.main_window_foreign_handle.clone(),
                route,
            });
            // r.md #36: 「キーを全部プラグインに送る」 の現在値を open のたびに同期する
            // (plugin-host は再起動で状態を失う / device_id は open まで意味を持たない)。
            let song = self.cur.song_doc.song();
            let send_all = song
                .plugin_by_id(device_id)
                .is_some_and(|p| p.send_all_keys_to_plugin);
            self.send_plugin(PluginCommand::SetEditorSendAllKeys {
                device: self.dev(device_id),
                enabled: send_all,
            });
        }
    }

    /// エディタ窓のタイトル (`"Plugin — Master / Comp [曲]"` / `"Plugin — 3 / Serum [曲]"`)。
    /// 開くとき ([`Self::open_slot_gui`]) と開いた後の追従 ([`Self::sync_plugin_editors`]) の
    /// 両方がここで作る。所属 track は `find_device_by_id` で毎回引き直す (r.md #71 プラグインの
    /// コピー / 移動: device は別トラックへ移動しうるので保持しない)。
    fn plugin_editor_title(&self, device_id: u64) -> String {
        let song = self.cur.song_doc.song();
        let label = match (find_device_by_id(song, device_id), song.plugin_by_id(device_id)) {
            (Some((track_id, _)), Some(p)) => {
                format!("{} / {}", song.track_display_name(track_id), self.resolve_name(p))
            }
            _ => "(unknown)".into(),
        };
        // `docs/plan_project_tabs.md` Q6: 背景タブの窓も開いたままなので、どのタブの
        // プラグインかをタイトルで見分ける。
        format!("Plugin — {label} [{}]", Self::tab_label(&self.cur))
    }

    /// 浮かぶ画面のタイトル (`"<device 名> — <トラック名>"`)。本体窓の中なので曲名は要らない。
    pub(crate) fn device_window_title(&self, device_id: u64) -> String {
        let song = self.cur.song_doc.song();
        let Some((device, track_id)) = self.par_device_node(device_id) else { return String::new() };
        let name = match device {
            common::model::Device::Native(n) => n.display_name().into_owned(),
            _ => device.as_plugin().map_or_else(String::new, |p| self.resolve_name(p).to_string()),
        };
        format!("{name} — {}", song.track_display_name(track_id))
    }

    /// エディタをいま出すべき所。見えていないタブでは、本体へ絵を送らせない。
    fn editor_route(&self, device_id: u64, in_main: bool) -> EditorRoute {
        let front = self.tabs.visiting_from.is_none();
        let wanted = self.device_window_open(device_id) || self.cur.camera.editors.wanted.contains(&device_id);
        EditorRoute { window: !in_main, panel: front && wanted }
    }

    /// `cur` のタブで開いているエディタ窓のタイトルと出し先を今の状態から作り直し、最後に送ったものと違う窓にだけ
    /// `SetSlotGuiTitle` / `SetSlotGuiRoute` を送る (差分が無ければ何も送らない)。
    /// 未命名トラックの表示名は並び順の番号 (r.md #133) なので、上にトラックを足す・並べ替える・
    /// 消すだけで変わる。改名・別トラックへの移動・名前を付けて保存も同じ経路で追従する。
    /// frame 末に全タブ分を回すのは [`Self::sync_all_plugin_editors`]。
    pub fn sync_plugin_editors(&mut self) {
        self.sync_shot_editors();
        let changed: Vec<(u64, OpenEditor, OpenEditor)> = self
            .cur.pipc.open_plugin_guis
            .iter()
            .filter_map(|(&device_id, sent)| {
                let now = OpenEditor {
                    title: self.plugin_editor_title(device_id),
                    route: self.editor_route(device_id, sent.in_main),
                    in_main: sent.in_main,
                };
                (now != *sent).then(|| (device_id, sent.clone(), now))
            })
            .collect();
        for (device_id, sent, now) in changed {
            let device = self.dev(device_id);
            if now.title != sent.title {
                self.send_plugin(PluginCommand::SetSlotGuiTitle { device, title: now.title.clone() });
            }
            if now.route != sent.route {
                self.send_plugin(PluginCommand::SetSlotGuiRoute { device, route: now.route });
            }
            self.cur.pipc.open_plugin_guis.insert(device_id, now);
        }
    }

    /// runner の frame loop から毎フレーム呼ぶ。plugin 追加 → load 完了で queue された
    /// GUI auto-open 要求を処理する (実 window 生成 + `OpenSlotGuiEmbedded` 送出)。
    /// window 生成を handle_event ではなく frame loop に置くことで、frame loop を
    /// 回さない headless test では window を作らない。
    pub(crate) fn drain_pending_gui_opens(&mut self) {
        if self.cur.pipc.gui_open_requests.is_empty() {
            return;
        }
        for device_id in std::mem::take(&mut self.cur.pipc.gui_open_requests) {
            if self.device_has_editor_window(device_id) {
                self.open_slot_gui(device_id);
                continue;
            }
            // 窓の無い plugin は、内蔵 device を挿したときと同じく Par を開く (手で開いた後かもしれないので
            // トグルしない)。
            let key = common::model::RackPanelKey::Device(device_id);
            if self.rack_panel_key_valid(key) {
                self.cur.view.look.open_rack_panels.insert(key);
            }
        }
    }

    /// r.md #36: この device のエディタ窓で 「キーを全部プラグインに送る」 かを設定する。
    /// project に保存し (undo 対象)、 plugin-host にも即時反映する。
    pub(crate) fn set_plugin_send_all_keys(&mut self, device_id: u64, enabled: bool) {
        self.edit_song_checked(|song| {
            let Some(inst) = song.plugin_by_id_mut(device_id) else {
                return false;
            };
            if inst.send_all_keys_to_plugin == enabled {
                return false;
            }
            inst.send_all_keys_to_plugin = enabled;
            true
        });
        self.send_plugin(PluginCommand::SetEditorSendAllKeys { device: self.dev(device_id), enabled });
    }

    /// r.md #105: `device_ids` を bypass する / 戻す。 変化しない id はそのまま
    /// (全部同値なら no-op で undo snapshot も積まない)。 engine / 映像 FX への反映は
    /// `edit_song` の LoadSong 予約が担う (専用 IPC は無い — `PluginInstance.bypassed`
    /// が唯一の真値で、 daw_audio は dispatch 時にそれを読む)。
    pub(crate) fn set_devices_bypassed(&mut self, device_ids: &[u64], bypassed: bool) {
        let ids: Vec<u64> = device_ids.to_vec();
        self.edit_song_checked(move |song| {
            let mut changed = false;
            for &id in &ids {
                // r.md #110: Parallel 丸ごとの bypass も同じ口 (`Device::set_bypassed`)。
                if let Some(dev) = song.device_by_id_mut(id)
                    && dev.bypassed() != bypassed
                {
                    dev.set_bypassed(bypassed);
                    changed = true;
                }
            }
            changed
        });
        // r.md #129 (K20): 内蔵 device 1 台の ON/OFF は `A` キーで On のレーンを作れるようにする。
        // 値 IPC は送らない (bypass は構造として LoadSong で届く)。
        if let [id] = *device_ids
            && let Some(owner) = self.cur.song_doc.song().device_owner_track(id)
            && let Some(kind) = self.cur.song_doc.song().native_by_id(id).map(common::model::NativeDevice::kind)
        {
            self.note_touched_target(
                common::model::AutomationTarget::NativeParam { device_id: id, param: common::model::NativeParamId::On(kind) },
                owner,
            );
        }
    }

    /// r.md #105: `device_ids` が全部 bypass 中か (`Q` の toggle 方向。 clip / note の
    /// `all_clips_muted` と同じ「全部 off なら on、 1 つでも on なら全 off」)。
    /// 見つからない id は数えない。 空なら `false`。
    pub(crate) fn all_devices_bypassed(&self, device_ids: &[u64]) -> bool {
        let song = self.cur.song_doc.song();
        let mut seen = false;
        for &id in device_ids {
            let Some(inst) = song.device_by_id(id) else {
                continue;
            };
            if !inst.bypassed() {
                return false;
            }
            seen = true;
        }
        seen
    }

    /// r.md #110: `source` は他 track か同 track の Parallel 内 chain (`TapSource`)。
    /// tap point は既存 route のものを保ち、 未設定なら `PostFader` 既定。
    /// r.md #129: plugin と内蔵 Comp / Bus Comp (port 0) 共通。 規則 (自トラックは Pre-FX 固定 /
    /// 依存が循環する配線の拒否) は `Song::set_aux_input` が持つ。
    pub(crate) fn set_sidechain_source(
        &mut self,
        device_id: u64,
        port: u8,
        source: Option<common::model::TapSource>,
    ) {
        self.edit_song_checked(|song| song.set_aux_input(device_id, port, source));
    }

    /// パラアウト (docs/plan_paraout.md): route one aux output `port` of device
    /// `device_id` to `dest` (or `None` = unrouted).
    /// Mirror of `set_sidechain_source` (aux_outputs instead of aux_inputs).
    /// Used by the inspector dropdown for re-adjustment; not auto-undoable
    /// (matches sidechain), but marks dirty + recompiles via
    /// `flush_song_sync`.
    pub(crate) fn set_parallel_output_route(
        &mut self,
        device_id: u64,
        port: u8,
        dest: Option<u32>,
    ) {
        self.edit_song_checked(|song| {
            let Some(inst) = song.plugin_by_id_mut(device_id) else {
                return false;
            };
            let port_idx = port as usize;
            if inst.aux_outputs.len() <= port_idx {
                inst.aux_outputs.resize(port_idx + 1, None);
            }
            inst.aux_outputs[port_idx] = dest.map(common::model::AuxOutputRoute::to_track);
            true
        });
    }

    /// パラアウト (docs/plan_paraout.md): one-click "explode" of a multi-out
    /// plugin. For each `is_main=false` output port the plugin declares, create
    /// a child track parented to the source track and wire the aux output to
    /// it. The source track thereby becomes a group-with-instrument bus: its
    /// own main signal + the children sum through its FX / fader to the master.
    /// Idempotent — a port already routed to a still-existing track is kept (so
    /// re-clicking only fills gaps, never duplicates). Undo snapshot + dirty
    /// are taken at the dispatch choke point (`is_undoable`), so this only
    /// mutates the model and syncs.
    pub(crate) fn explode_parallel_out(&mut self, device_id: u64) {
        let Some((track_id, _)) = find_device_by_id(self.cur.song_doc.song(), device_id) else {
            return;
        };
        // The grouped explode model needs the source to be a real track
        // (master has no `parent_group_id` children).
        if track_id == common::model::MASTER_TRACK_ID {
            return;
        }
        if self.cur.song_doc.song().track_by_id(track_id).is_none() {
            return;
        }
        let Some(inst) = self.cur.song_doc.song().plugin_by_id(device_id) else {
            return;
        };
        let count = inst.aux_output_count as usize;
        if count == 0 {
            return;
        }
        // 子の名前は説明的な派生名として焼く。元が未命名ならいまの表示名 (番号) を使う (r.md #133)。
        let src_name = self.cur.song_doc.song().track_display_name(track_id).into_owned();
        // Snapshot the current routes + the set of live track ids so the loop
        // below can keep valid existing routes without re-borrowing `self.cur.song_doc.song()`
        // while it allocates ids / inserts tracks.
        let existing: Vec<Option<u32>> = (0..count)
            .map(|port| {
                inst.aux_outputs
                    .get(port)
                    .and_then(|o| o.as_ref())
                    .map(|r| r.dest_track)
            })
            .collect();
        let live_ids: std::collections::HashSet<u32> =
            self.cur.song_doc.song().tracks.iter().map(|t| t.id).collect();

        let mut routes: Vec<Option<common::model::AuxOutputRoute>> = vec![None; count];
        let mut new_children: Vec<common::model::Track> = Vec::new();
        for (port, existing_dest) in existing.iter().enumerate() {
            // Keep an already-wired route if its destination still exists.
            if let Some(dest) = existing_dest
                && live_ids.contains(dest)
            {
                routes[port] = Some(common::model::AuxOutputRoute::to_track(*dest));
                continue;
            }
            let Some(child_id) = self.edit_song(|song| song.alloc_track_id()) else {
                return;
            };
            let name = format!("{src_name} Out {}", port + 1);
            new_children.push(track_with(|t| {
                t.id = child_id;
                t.name = name;
                t.parent_group_id = Some(track_id);
            }));
            routes[port] = Some(common::model::AuxOutputRoute::to_track(child_id));
        }

        // Insert the new children right after the source track so they appear
        // grouped under it in the arrangement.
        let insert_at = self
            .cur.song_doc.song()
            .track_index_by_id(track_id)
            .map(|i| i + 1)
            .unwrap_or(self.cur.song_doc.song().tracks.len());
        for (k, child) in new_children.into_iter().enumerate() {
            self.edit_song(|song| song.tracks.insert(insert_at + k, child));
        }

        // Wire the source plugin's aux outputs to the (new or kept) children.
        self.edit_song(move |song| {
            if let Some(inst) = song.plugin_by_id_mut(device_id) {
                inst.aux_outputs = routes;
            }
        });

        self.resize_track_peak_display();
    }

    /// `DeviceEvent::RemoveDevices` の dispatcher。 削除する plugin の最新
    /// state を取ってから Undo snapshot + 削除を行う。
    ///
    /// r.md #71 (プラグインのコピー / 移動): 複数選択を **1 件にまとめて** 積む
    /// (id ごとに enqueue すると round-trip が分かれて undo が N ステップに割れる)。
    pub(crate) fn remove_devices(&mut self, device_ids: Vec<u64>) {
        // r.md #129 (Q5): 組み込み内蔵 device は消せない。 組み込みしか残らなければ round-trip も積まない。
        let device_ids = self.permit_or_explain(&device_ids, DeviceOp::Remove);
        if device_ids.is_empty() {
            return;
        }
        if !self.song_has_plugin() {
            self.remove_devices_inner(&device_ids);
            return;
        }
        self.enqueue_deferred_edit(DeferredEdit::RemoveDevices { device_ids });
    }

    /// 単一デバイスチェーン: 指定 device を所属チェーンから `Vec::remove` する。
    /// host への RemoveSlotPlugin + GUI cleanup + cache 削除 + device_id
    /// addressing の参照 (automation lane / mod routing / MIDI binding) の
    /// dangling 除去を行う。 **全 device を 1 回の `edit_song` で消す** ので
    /// undo は 1 ステップ。
    pub(crate) fn remove_devices_inner(&mut self, device_ids: &[u64]) {
        // 実在する device だけに絞る (stale id は黙って捨てる = 削除済み device
        // への stale event は正常系)。 所属 track も先に控えておく — chain から
        // 外した後では引けない。
        // r.md #110: 対象は plugin / Parallel (中身ごと) / chain (Parallel の 1 本)。 host に
        // 居る plugin は「中に含まれる plugin 全部」なので、 先に展開しておく。
        // r.md #129 (Q5): deferred 実行でも実行時の Song で組み込みを落とし直す。
        let song = self.cur.song_doc.song();
        let targets: Vec<(u64, u32)> = device_guard::permitted_ids(song, device_ids, DeviceOp::Remove)
            .into_iter()
            .filter_map(|id| {
                song.device_owner_track(id)
                    .or_else(|| song.chain_owner_track(common::model::ChainRef::Chain(id)))
                    .map(|track_id| (id, track_id))
            })
            .collect();
        if targets.is_empty() {
            return;
        }
        let mut plugin_ids: Vec<u64> = Vec::new();
        let mut node_ids: Vec<u64> = Vec::new();
        for &(id, _) in &targets {
            if let Some(dev) = song.device_by_id(id) {
                plugin_ids.extend(common::model::plugins(std::slice::from_ref(dev)).map(|p| p.id));
                common::model::for_each_node_id(std::slice::from_ref(dev), &mut |n| node_ids.push(n));
            } else if let Some((_, chain)) = song.chain_by_id(id) {
                plugin_ids.extend(common::model::plugins(&chain.devices).map(|p| p.id));
                node_ids.push(id);
                common::model::for_each_node_id(&chain.devices, &mut |n| node_ids.push(n));
            }
        }
        // 消す node の Par は閉じる (別 device を指しているなら触らない — id keyed なので
        // 「同トラックだから」で巻き込む必要が無い)。
        self.close_rack_panels_of(&node_ids);
        for device_id in plugin_ids {
            // **GUI lifecycle**: close the editor BEFORE removing the plugin.
            // cleanup_slot_gui sends CloseSlotGui so the plugin-host tears the
            // editor window down. RemoveSlotPlugin also closes the editor by
            // stable device id as a backstop (idempotent)。
            self.cleanup_slot_gui(device_id);
            // video device 等 host に居ないものは host 側が no-op で無視する。
            self.send_plugin(PluginCommand::RemoveSlotPlugin { device: self.dev(device_id) });
            // load に失敗した device は plugin_host に instance が無く
            // `SlotPluginUnloaded` が返って来ない。 「未ロード」 entry を
            // ここで落とさないと、 消したはずの device がインスペクタの
            // 失敗リストに残り続ける。
            self.cur.pipc.failed_plugin_loads.remove(&device_id);
            // cache から該当 entry を即時削除。 SlotPluginUnloaded event 到着前に
            // reconcile が走っても stale entry を見ないようにする防御策。
            self.forget_device_caches(device_id);
        }

        // song を書き換え。 全 device を 1 回の edit_song で消す (undo 1 step)。
        let ids: Vec<u64> = targets.iter().map(|&(id, _)| id).collect();
        self.edit_song(move |song| {
            let removed = remove_devices_and_chains(song, &ids);
            // 副作用は **全部消してから** 評価する。 「2 本ある VOICEVOX の
            // 1 本だけ消す」 が成立するので、 途中の中間状態で判定すると
            // 残っている方まで巻き込む。
            for (track_id, inst) in &removed {
                if *track_id == common::model::MASTER_TRACK_ID {
                    continue; // master は Track ではないので副作用を持たない。
                }
                let Some(track) = song.tracks.iter_mut().find(|t| t.id == *track_id) else {
                    continue;
                };
                // VOICEVOX builtin (= vocal track の音源) を外したら vocal 状態も解除
                // (vocal 性は VOICEVOX device の有無に追従)。 **他に VOICEVOX が
                // 残っていれば保持** — Transform 側と同じ規則にして 1 本にする
                // (r.md #71: 複数選択削除で「2 本のうち 1 本だけ」が起きるようになった)。
                if inst.format == PluginFormat::Builtin
                    && inst.plugin_id == common::plugin_db::BUILTIN_ID_VOICEVOX
                    && !track
                        .plugins()
                        .any(|d| d.plugin_id == common::plugin_db::BUILTIN_ID_VOICEVOX)
                {
                    track.source = InstrumentSource::None;
                }
                // Transform 配置 device を外したら group_transform を消す
                // (device-gate で配置は即無効になるが、残すと ensure_ids が次回ロードで device を
                // 再生成してしまう)。同 track に別の Transform device が残っていれば保持。
                if inst.plugin_id == common::video_fx::TRANSFORM_ID
                    && !track
                        .plugins()
                        .any(|d| d.plugin_id == common::video_fx::TRANSFORM_ID)
                {
                    track.group_transform = None;
                }
            }
        });
        // 削除 node を指す参照 (automation lane / mod routing / MIDI binding) と、 それを深さに
        // 持つ変調の連鎖は、 上の edit の中で SongDoc の `enforce_edit_invariants` が同じ undo
        // step で掃除済み (r.md #129)。 消えた id を指す session 状態 (選択 / Listen / Learn 待ち /
        // last touched) は `edit_song` の後の `reconcile_song_refs` が掃除済み。
    }

    /// この device のプラグイン GUI が開いていれば閉じる。 実 window は
    /// plugin-host プロセス所有なので、 破棄は `CloseSlotGui` を送って B 側に
    /// 行わせる。 `RemoveSlotPlugin` も B 側で window を破棄するので二重でも
    /// idempotent。
    ///
    /// r.md #71 (プラグインのコピー / 移動): open-state は安定 device_id keyed に
    /// なったので、 削除に伴う **key の詰め直しは無い** (旧
    /// `shift_slot_gui_keys` は不変条件 1 が禁じる貼り替え補償コードだった)。
    pub(crate) fn cleanup_slot_gui(&mut self, device_id: u64) {
        if self.cur.pipc.open_plugin_guis.remove(&device_id).is_some() {
            self.hide_device_window(device_id);
            self.send_plugin(PluginCommand::CloseSlotGui { device: self.dev(device_id) });
        }
    }

    /// `plugin_host` から `AllPluginStates` 受信。 全 plugin の最新
    /// state を live と履歴の Song に書き戻したあと、 [`AppData::pending_state_queue`]
    /// の front を取り出して完了処理 (save / deferred edit / 履歴ジャンプ / copy) を実行する。
    /// queue に後続がある場合は次の `RequestAllStates` を改めて発行し、
    /// 連続 deferred edit が個別に最新 state を捕まえられるようにする。
    ///
    /// `request` = 応答が返してきた要求の番号。いま待っている番号と違う応答は **何もせずに捨てる** — 待ちきれずに
    /// 破棄した要求 (watchdog / host の crash) の応答が後から届いたもので、次の要求の応答として受けると、
    /// その間に増減した device の state が無い / 古い時点の state を保存や deferred edit に使ってしまう。
    pub(crate) fn on_all_states_from_child(&mut self, request: u64, states: Vec<SlotState>) {
        if self.cur.pipc.awaited_state_request != Some(request) {
            tracing::warn!(
                request,
                awaited = ?self.cur.pipc.awaited_state_request,
                "dropping a plugin-state response nobody is waiting for (late reply to an aborted request)"
            );
            return;
        }
        let project = self.cur.key;
        // この後 queue に後続があれば、次の往復が待ち始める。
        self.cur.pipc.forget_state_request();
        self.cur.pipc.plugin_state_baseline.note_answered(self.cur.pipc.open_plugin_guis.keys().copied());
        let missed = missed_devices(&states);
        let write_back = self.take_in_states(&states, &missed);
        write_back.warn_missing(self.cur.song_doc.song());
        let plugin_edits = self.cur.pipc.state_request_plugin_edits;
        let request = self.cur.pipc.pending_state_queue.front();
        let autosave = matches!(request, Some(PendingStateRequest::Autosave));
        if autosave || matches!(request, Some(PendingStateRequest::Save { .. })) {
            // 変更を報告しない plugin も、触った後の設定を取れなければ、変わったかもしれない。
            let unread: Vec<SlotState> = states.iter().filter(|s| missed.contains(&s.device_id)).cloned().collect();
            self.note_unreported_changes(&unread);
        }
        // Phase 6 review (silent corruption fix): plugin_host 側で
        // `state_save()` が `Err` を返したエントリは `SlotState.error`
        // 経由で報告される。 旧コードはこれを `.ok().flatten()` で握り
        // つぶしていて、 保存 file に空 state を書き → 次回開いたとき
        // plugin が default 状態に戻る silent corruption になっていた。
        // 集計して status_message に表示し、 ユーザーが「N 個の plugin
        // state が保存されなかった」 と認識できるようにする。 件数が多い
        // と message が長くなりすぎるので、 先頭 3 件のみ詳細を出し
        // 残りは件数集約。
        let failed: Vec<&SlotState> = states
            .iter()
            .filter(|s| s.error.is_some())
            // 答えない物のことは、音が出なくなったときに知らせてあり、保存は自分の知らせを出す。
            .filter(|s| autosave || !s.unanswered)
            // 自動保存は、触った変更を取れなかったことだけを、変更ごとに 1 回知らせる。
            .filter(|s| !autosave || self.cur.song_doc.plugin_edits.wants_autosave(s.device_id))
            .collect();
        // 保存は、自分の知らせと並べて出す。
        let mut notes = Vec::new();
        if !failed.is_empty() {
            let mut msg = format!("Plugin state 保存失敗 ({} 件): ", failed.len());
            for (i, s) in failed.iter().take(3).enumerate() {
                if i > 0 {
                    msg.push_str(", ");
                }
                match self.cur.song_doc.plugin_by_id(s.device_id) {
                    Some(plugin) => msg.push_str(&self.resolve_name(plugin)),
                    None => msg.push_str(&format!("device {}", s.device_id)),
                }
            }
            if failed.len() > 3 {
                msg.push_str(&format!(" ... +{}", failed.len() - 3));
            }
            tracing::error!(failed_count = failed.len(), %msg, "plugin state save failures");
            self.ui_ephemeral.status_message.clone_from(&msg);
            notes.push(msg);
        }
        if autosave {
            // 受け取りの途中の物 (`WindowEdits::Left`) は、次の回に取り直す。
            let broken = states.iter().filter(|s| s.error.is_some()).map(|s| s.device_id).collect();
            self.cur.song_doc.plugin_edits.give_up(plugin_edits, &broken);
        }
        let Some(req) = self.cur.pipc.pending_state_queue.pop_front() else {
            return;
        };
        match req {
            PendingStateRequest::Save {
                path,
                snapshot,
                snap_epoch,
            } => {
                // snapshot は dispatch_front_state_request が **この save の
                // RequestAllStates を送る瞬間** に充填しているはず。 受け取った
                // states (= その RequestAllStates の応答) はその瞬間の host layout を
                // 反映するので、 snapshot のスロット配置と一致し、 位置 index 適用でも
                // 誤適用が起きない。 万一 None (想定外) なら防御的に live を凍結する。
                let snap_epoch = if snapshot.is_some() {
                    snap_epoch
                } else {
                    self.cur.song_doc.edit_epoch()
                };
                let mut snapshot =
                    snapshot.unwrap_or_else(|| Box::new(self.song_to_save()));
                write_back.apply(&mut snapshot);
                if let Some(names) = self.late_plugin_names(&states) {
                    notes.push(format!("{names}: 窓で変えた設定が、まだ保存に入っていません。もう一度保存してください"));
                }
                let digest = PluginStateDigest::of(&states);
                let old = self.old_settings(&path, &states, &missed);
                let saved = SavedPluginState { missed, through_edits: plugin_edits, digest, old, notes };
                self.finish_save(snapshot, path, snap_epoch, Some(saved));
            }
            PendingStateRequest::Baseline => self.finish_plugin_state_baseline(&states),
            PendingStateRequest::UnreportedCheck => self.finish_unreported_check(&states),
            // 報告された変更を含む state は上で live の Song に書き戻した。
            PendingStateRequest::Autosave => self.finish_plugin_state_for_autosave(),
            PendingStateRequest::RestoreRecovery(path) => self.finish_plugin_state_for_restore(path, &states),
            // 降ろす device の最新 state は上で live と履歴の全 Song に書き戻した。ここで動かす。
            PendingStateRequest::HistoryJump(jump) => self.execute_history_jump(jump),
            PendingStateRequest::Deferred { edit, label } => {
                // ここで初めて Undo snapshot を push する。 Song に
                // 最新 state が入った状態を捕まえるため (plugin が
                // 削除される編集を Undo すると knob 値が復元される)。
                // 発注した操作の名前で独立した 1 step (進行中のドラッグの bracket には入れない)。
                let gesture = self.cur.song_doc.enter_own_gesture(label);
                self.execute_deferred_edit(edit);
                self.cur.song_doc.leave_own_gesture(gesture);
            }
            PendingStateRequest::SaveTrackPreset(req) => self.write_track_preset(&req),
            PendingStateRequest::CopyToClipboard(req) => {
                // copy は Song 不変なので undo を積まない。最新 state
                // 込みで serialize して pending_clipboard_write に積むだけ。
                match req {
                    ClipboardCopyRequest::Tracks(track_ids) => {
                        self.copy_tracks_inner(&track_ids);
                    }
                    ClipboardCopyRequest::Devices(device_ids) => {
                        self.copy_devices_inner(&device_ids);
                    }
                }
            }
        }
        // 後続があれば次の往復へ、空になったら保留していたガード操作の再評価へ (`advance_state_queue`)。保存の完了が
        // 終了の確認などでタブを替えていても、進めるのは応答が届いたタブの列 (閉じていれば何もしない)。
        self.with_project(project, Self::advance_state_queue);
        // 「保存して終了」 の完了判定は `finish_save` (save 成否が分かる場所) が行う。
    }

    /// 受け取った設定を live と履歴の全 Song に書き戻し、どこまでの変更が入ったかを控える。`missed` = 今の設定が分からない device
    /// (答えの無い物も)。
    ///
    /// 履歴にも書くのは、Deferred の Undo snapshot が最新 knob を捕まえ、履歴ジャンプでどの state から載せ直しても最新の値で
    /// 載るように ([`crate::state::SongDoc::write_back_plugin_state`])。Save の serialize 対象は live ではなく凍結 snapshot なので、
    /// 返した物で snapshot にも別途書く。
    pub(crate) fn take_in_states(&mut self, states: &[SlotState], missed: &HashSet<u64>) -> PluginStateWriteBack {
        // r.md #160: どの種類の応答でも、エディタ窓へ入力が届いた device を控える (閉じるときに比べる対象)。
        self.cur.pipc.plugin_state_baseline.observe_touches(states);
        let write_back = PluginStateWriteBack::new(states, self.cur.pipc.plugin_state_baseline.unrestored());
        self.cur.song_doc.write_back_plugin_state(|song| write_back.apply(song));
        self.note_window_edits(states);
        // r.md #160: この応答が確実に含むのは、要求を送った時点までに報告された変更。
        self.cur.song_doc.plugin_edits.mark_written_back(self.cur.pipc.state_request_plugin_edits, missed);
        write_back
    }

    /// `AllPluginStates` 受信後に呼ばれる。 deferred edit を実際に実行
    /// する。 inner 関数群は `push_undo_snapshot` を呼ばない (= 上の
    /// `on_all_states_from_child` 側で push 済みであり、 二重 push を
    /// 避けるため)。
    pub(crate) fn execute_deferred_edit(&mut self, edit: DeferredEdit) {
        // 構造編集の inner は host への IPC (plugin を降ろす等) を Song の編集より **先に** 送る。オフライン描画が Song を
        // 凍らせている間 (Bounce / Glue は画面を塞がないので、その間に押した削除の往復はここまで戻ってくる) に走らせると、
        // host からは plugin が降りたのに Song の編集は拒否され、両者が食い違う (焼いている途中の plugin も抜かれる)。
        // 凍っている間は何もしない (理由は編集の拒否と同じ文言で出す)。凍結の flag (`SongDoc::export_locked`) は
        // `edit_song` の入口で同期されるので、ここではその元の述語を見る。
        if self.offline_render_busy() {
            self.ui_ephemeral.status_message = "書き出し中は編集できません".into();
            return;
        }
        match edit {
            DeferredEdit::DeleteTracks { track_ids } => self.delete_tracks_inner(&track_ids),
            DeferredEdit::DisableTracks { track_ids } => self.set_tracks_enabled_inner(&track_ids, false),
            DeferredEdit::MoveTracks { track_ids, parent_id, anchor_after } => {
                self.action_move_tracks_inner(&track_ids, parent_id, anchor_after)
            }
            DeferredEdit::UngroupTracks { track_ids } => {
                self.action_ungroup_tracks_inner(&track_ids)
            }
            DeferredEdit::RemoveDevices { device_ids } => {
                self.remove_devices_inner(&device_ids)
            }
            DeferredEdit::RelocateDevices(req) => self.relocate_devices_inner(&req),
            DeferredEdit::CutDevices { device_ids } => self.cut_devices_inner(&device_ids),
            DeferredEdit::CutTracks { track_ids } => self.cut_tracks_inner(&track_ids),
            DeferredEdit::DuplicateTracks { track_ids, linked } => {
                self.duplicate_tracks_inner(&track_ids, linked)
            }
        }
    }

}
