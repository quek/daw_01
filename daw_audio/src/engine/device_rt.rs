//! CPAL クロージャ専有の状態 [`DeviceRt`] — 開いている [`ProjectRt`] の列とデバイス最終ミックス
//! (`docs/plan_project_tabs.md` §3.1)。
//!
//! **流れているブロックの手は project の物に触る** (`engine::pipeline`)。だから閉じた project は、手が全部終わるまで
//! `closing` で預かってから off-thread へ返す。pool が見捨てられ、止まった runner が手を持ったままの project は
//! **凍結**する — RT はその project に一切触らない ([`ProjectRt::is_frozen`])。

use super::*;

/// CPAL クロージャ専有の状態 (`docs/plan_project_tabs.md` §3.1)。開いている
/// [`ProjectRt`] の列とデバイス最終ミックス。project の追加 / 撤去は
/// [`ProjectDelivery`] で off-thread から届く (RT で確保しない)。
pub struct DeviceRt {
    /// デバイス最終ミックス (全 project の bus を加算したもの)。
    pub master_l: Vec<f32>,
    pub master_r: Vec<f32>,
    /// 開いている project (容量 `MAX_PROJECTS` を事前確保、`push` / `swap_remove`
    /// は再確保しない)。並びに意味は無い (ミックスは加算)。
    ///
    /// `Box` なのは意図: `ProjectRt` は scratch 込みで数 MB あり、`Vec<ProjectRt>` だと
    /// push / swap_remove / ring の move が RT で MB 級の memcpy になる。Box なら
    /// ポインタ 1 本の move。
    #[allow(clippy::vec_box)]
    pub projects: Vec<Box<ProjectRt>>,
    /// 閉じた project (容量 `MAX_PROJECTS`)。もう `projects` には居ない (key で引けない・描かない) が、流したブロックの
    /// 手がまだ触っているので、終わるまで off-thread へ返さない (返すと recv loop が解放する)。
    #[allow(clippy::vec_box)]
    pub closing: Vec<Box<ProjectRt>>,
    /// project slot の生成 / 撤去便 (recv loop → RT)。
    pub project_rx: rtrb::Consumer<ProjectDelivery>,
    /// 撤去した `ProjectRt` を off-thread で drop させる口 (RT で free しない)。
    pub project_recycle_tx: rtrb::Producer<Box<ProjectRt>>,
    /// Pending transport / launcher / preview commands from the receive loop ([`EngineCommandSender`]).
    /// Drained at the top of every `process_buffer`.
    pub cmd_rx: rtrb::Consumer<EngineCommand>,
    /// Resources shared with the export / notify threads.
    pub shared: Arc<EngineShared>,
    /// デバイス全体 snapshot (worker rig / sampler ring) の配送 ring 対。
    pub device_rx: rtrb::Consumer<DeviceBundle>,
    pub device_recycle_tx: rtrb::Producer<DeviceBundle>,
    /// RT が使う worker rig (bundle 由来 Arc clone)。
    pub worker: Option<Arc<WorkerRig>>,
    /// Global Sampler のリング (bundle 由来 Arc clone)。
    pub sampler: Option<Arc<SamplerRig>>,
    /// Global Sampler の RT 走行状態 (セグメント / 試聴)。
    pub sampler_rt: SamplerRt,
    /// ブラウザの試聴の RT 走行状態。
    pub file_preview: crate::file_preview::FilePreviewRt,
    /// デバイスの回数 (`RenderCtx::due` の基準)。
    pub tick: u32,
    /// 先読みするか (環境設定。`OutputRenderer` が毎回写す)。
    pub render_ahead: bool,
    /// 直近の回で、再生中の project が間に合わなかった。
    pub missed: bool,
    /// 描き終わるのを待つ長さを、周期から決めずにこれにする (音の中身を見るテストが、計算機の混み具合で欠けないように)。
    #[cfg(test)]
    pub wait: Option<std::time::Duration>,
    /// r.md #129 §11.2: device scope の slot ごとに、最後に書いた見出し `(project, device id)`。
    /// 表と違う slot だけ見出しを書き換える (毎 buffer 16 slot の atomic を読み書きしない)。
    pub scope_headers: [(ProjectKey, u64); MAX_DEVICE_SCOPES],
}

impl DeviceRt {
    pub fn new(
        max_frames: usize,
        cmd_rx: rtrb::Consumer<EngineCommand>,
        shared: Arc<EngineShared>,
        project_rx: rtrb::Consumer<ProjectDelivery>,
        project_recycle_tx: rtrb::Producer<Box<ProjectRt>>,
        device_rx: rtrb::Consumer<DeviceBundle>,
        device_recycle_tx: rtrb::Producer<DeviceBundle>,
    ) -> Self {
        Self {
            master_l: vec![0.0; max_frames],
            master_r: vec![0.0; max_frames],
            projects: Vec::with_capacity(MAX_PROJECTS),
            closing: Vec::with_capacity(MAX_PROJECTS),
            project_rx,
            project_recycle_tx,
            cmd_rx,
            shared,
            device_rx,
            device_recycle_tx,
            worker: None,
            sampler: None,
            sampler_rt: SamplerRt::new(),
            file_preview: crate::file_preview::FilePreviewRt::default(),
            tick: 0,
            render_ahead: true,
            missed: false,
            #[cfg(test)]
            wait: None,
            scope_headers: [(ProjectKey::NONE, 0); MAX_DEVICE_SCOPES],
        }
    }

    /// 「どれか 1 つでも走っている (count-in 込み)」 — idle park 判定用。
    #[must_use]
    pub fn any_rolling(&self) -> bool {
        self.projects.iter().any(|p| p.is_rolling())
    }

    /// 「どれか 1 つでも再生中」 — xrun 計数用 (停止中の cold start を除外する)。
    #[must_use]
    pub fn any_playing(&self) -> bool {
        self.projects.iter().any(|p| p.playing)
    }

    /// r.md #156: 「どれかのトラックがデバイス入力を使っている (モニターか入力メーター)」 — idle park 判定用。
    #[must_use]
    pub fn any_input_live(&self) -> bool {
        self.projects.iter().any(|p| p.input_stage.any_live())
    }

    /// どの project のものでもない音 (Sampler とブラウザの試聴) を鳴らしているか — idle park 判定用。
    #[must_use]
    pub fn is_auditioning(&self) -> bool {
        self.file_preview.is_on() || (self.sampler.is_some() && self.sampler_rt.is_previewing())
    }

    /// `key` の project。窓の間 (凍結中) の project は引けない — RT はそれに触らない (module doc)。
    fn project_mut(&mut self, key: ProjectKey) -> Option<&mut ProjectRt> {
        self.projects.iter_mut().find(|p| p.key == key && !p.is_frozen()).map(|b| &mut **b)
    }

    /// project slot の生成 / 撤去便を取り込む。`Open` は容量内 push (再確保なし)、
    /// `Close` は `swap_remove` して recycle ring へ (drop は off-thread)。
    fn refresh_projects(&mut self) {
        while let Ok(delivery) = self.project_rx.pop() {
            match delivery {
                ProjectDelivery::Open(rt) => {
                    if self.projects.len() < self.projects.capacity() {
                        self.projects.push(rt);
                    } else {
                        // 容量超過 (recv loop が cap を守るので届かない)。捨てるのも
                        // off-thread — recycle へ返す。
                        let _ = self.project_recycle_tx.push(rt);
                    }
                }
                ProjectDelivery::Close(key) => {
                    // 閉じたタブが握っていた試聴の走行状態を降ろす
                    // (`docs/plan_project_tabs.md` §5.5)。
                    self.sampler_rt.forget_project(key);
                    if let Some(i) = self.projects.iter().position(|p| p.key == key) {
                        let rt = self.projects.swap_remove(i);
                        self.retire(rt);
                    }
                }
            }
        }
    }

    /// RT から外した project を off-thread へ返す。まだ手が触っていれば、終わるまで `closing` で預かる。
    fn retire(&mut self, mut rt: Box<ProjectRt>) {
        rt.cancel_all();
        rt.launcher.close_takes();
        // もう描かないので、録音の終わりはここで決める (決めないと、tap が入力を録り続ける)。
        rt.take.close();
        if self.closing.len() < self.closing.capacity() {
            self.closing.push(rt);
        } else {
            // 預かり切れない。返すと解放され、手が解放済みに触るので leak する (RT で free もしない)。
            std::mem::forget(rt);
        }
    }

    /// 閉じた project のうち、手が全部終わった物を返す。ring が満杯なら次の回で。
    fn return_closed(&mut self) {
        let mut i = 0;
        while i < self.closing.len() {
            if !self.project_recycle_tx.is_full() && !self.closing[i].in_flight() {
                let _ = self.project_recycle_tx.push(self.closing.swap_remove(i));
            } else {
                i += 1;
            }
        }
    }

    /// 描き溜めを全部捨てる (デバイスを止める前。留めた手を残すと、止まっている間ずっと終わらない)。
    pub fn cancel_all(&mut self) {
        for p in &mut self.projects {
            p.cancel_all();
        }
    }

    /// デバイス全体 snapshot (worker / sampler) の install。最新だけ残し、
    /// 旧値は recycle ring で off-thread drop。
    fn refresh_device_bundle(&mut self) {
        let mut newest: Option<DeviceBundle> = None;
        while let Ok(bundle) = self.device_rx.pop() {
            if let Some(skipped) = newest.take() {
                let _ = self.device_recycle_tx.push(skipped);
            }
            newest = Some(bundle);
        }
        let Some(new) = newest else { return };
        let old_worker = std::mem::replace(&mut self.worker, new.worker);
        // Global Sampler: 世代が変わった (別 Arc) ら走行状態を捨てる。旧リングは
        // recycle bundle で off-thread unmap。
        let sampler_changed = !super::same_arc(self.sampler.as_ref(), new.sampler.as_ref());
        let old_sampler = std::mem::replace(&mut self.sampler, new.sampler);
        if sampler_changed {
            self.sampler_rt.reset();
        }
        let _ = self.device_recycle_tx.push(DeviceBundle {
            worker: old_worker,
            sampler: old_sampler,
        });
    }

    /// Drain pending commands. Called at the top of `process_buffer`.
    fn pump_commands(&mut self) {
        while let Ok(cmd) = self.cmd_rx.pop() {
            self.apply_command(cmd);
        }
    }

    /// 開いた直後の project `key` を取り込む: 開く便は必ずコマンドより先に積まれているので、取り込み直せば居る (この buffer の頭で
    /// 便を読んだ後に、便とコマンドの両方が届いたとき)。
    fn catch_open(&mut self, key: ProjectKey) {
        if !self.projects.iter().any(|p| p.key == key) {
            self.refresh_projects();
        }
    }

    /// transport 要求とランチャー操作のまとまりを配る。transport は共有面 (`pending_seek` / `playback`) へ
    /// 置き、同じ buffer の `begin_buffer` が消費する — ランチャー操作と同じ 1 件で届くので、両方が
    /// 同じ buffer で効く。
    ///
    /// **窓の間 (凍結中) の project にも transport は置く** (共有面は atomic で、`ProjectRt` の中身には
    /// 触らない)。窓が閉じた buffer で消費される — 捨てると、その間に押した Stop が消える。
    /// ランチャー操作は他のコマンドと同じく窓の間は捨てる。
    fn apply_atomic(&mut self, key: ProjectKey, batch: &AtomicBatch) {
        self.catch_open(key);
        let Some(p) = self.projects.iter().find(|p| p.key == key) else { return };
        batch.store_transport(&p.shared);
        if let Some(p) = self.project_mut(key) {
            for req in batch.launches() {
                p.push_launch(req);
            }
        }
    }

    /// コマンドを 1 つ配る。凍結中の project 宛ては捨てる ([`Self::project_mut`])。
    fn apply_command(&mut self, cmd: EngineCommand) {
        match cmd {
            // transport 要求と r.md #87 のランチャーの操作。発火拍の解決は buffer 頭の
            // `launcher.update` (= song snapshot が入ってから) が行う。
            EngineCommand::Atomic { project, batch } => self.apply_atomic(project, &batch),
            // RT で解放しない: 最後の参照は recv loop の `RecHub` が持つ。
            EngineCommand::CellTake { project, take } => {
                self.catch_open(project);
                match self.project_mut(project) {
                    Some(p) => p.launcher.install_take(take),
                    None => take.finish(common::cell_take::CellTakeEnd::Withdrawn),
                }
            }
            EngineCommand::SamplerPreview { start, end } => self.sampler_rt.set_preview(start, end),
            EngineCommand::SamplerPreviewStop => self.sampler_rt.stop_preview(),
            EngineCommand::FilePreview(cmd) => self.file_preview.apply(cmd),
            // 鍵盤プレビュー: 次に走らせられるブロックの頭で鳴らす。
            EngineCommand::PreviewNoteOn { project, track_id, pitch, velocity } => {
                let on = NoteTransition::On { note_id: PREVIEW_NOTE_ID, key: pitch, velocity };
                if let Some(p) = self.project_mut(project) {
                    p.push_preview(track_id, on);
                }
            }
            EngineCommand::PreviewNoteOff { project, track_id, pitch } => {
                let off = NoteTransition::Off { note_id: PREVIEW_NOTE_ID, key: pitch };
                if let Some(p) = self.project_mut(project) {
                    p.push_preview(track_id, off);
                }
            }
        }
    }

    /// 先のブロックを描き溜めている project がある。
    #[must_use]
    pub fn is_ahead(&self) -> bool {
        self.projects.iter().any(|p| p.is_ahead())
    }

    /// Render `frames` of device output into `master_l/r` = 全 project の bus の加算
    /// (`docs/plan_project_tabs.md` §3.2)。
    ///
    /// buffer の間は `EngineShared::live_rendering` を立てておく (書き出しとの Dekker handshake。
    /// 予約 `export_running` は立てた **後** に読む)。
    pub fn process_buffer(
        &mut self,
        bridge: &AudioBridgeHandle,
        scope: &common::scope_bridge::ScopeBridgeHandle,
        device_scope: &DeviceScopeBridgeHandle,
        sample_rate: u32,
        frames: usize,
        io: crate::device::input::DeviceIo<'_>,
    ) {
        self.shared.live_rendering.store(true, Ordering::SeqCst);
        self.process_buffer_body(bridge, scope, device_scope, sample_rate, frames, io);
        self.shared.live_rendering.store(false, Ordering::SeqCst);
    }

    fn process_buffer_body(
        &mut self,
        bridge: &AudioBridgeHandle,
        scope: &common::scope_bridge::ScopeBridgeHandle,
        device_scope: &DeviceScopeBridgeHandle,
        sample_rate: u32,
        frames: usize,
        io: crate::device::input::DeviceIo<'_>,
    ) {
        let started = std::time::Instant::now();
        self.refresh_projects();
        self.return_closed();
        self.refresh_device_bundle();
        self.pump_commands();

        let n = frames;
        self.master_l[..n].fill(0.0);
        self.master_r[..n].fill(0.0);

        let export_running = self.shared.export_running.load(Ordering::SeqCst);
        let scope_project = self.shared.scope_project();
        // Global Sampler の録音源が縛られている project: `Master` はアクティブなタブ
        // (= scope と同じ)、`Track` はその tap の project。
        let sampler_project = match self.sampler.as_deref().map(|r| r.source) {
            Some(SamplerSource::Track { project, .. }) => project,
            Some(SamplerSource::Master) | None => scope_project,
        };

        // r.md #51: transport の要求 (Play / Stop) と seek の消費、および
        // 「今どういう状態か」の publish は **どの早期 return よりも先に、全 project
        // について**行う。
        //
        // 旧実装は count-in と書き出しの早期 return より後ろに置いていたため、
        // その間に届いた Stop が永久に消費されず、
        // - count-in を取り消したのに preroll が 0 になった瞬間に曲が鳴り出す
        // - 書き出しが終わった瞬間に (誰も押していないのに) 再生が再開する
        // という 2 つの取りこぼしが起きていた。要求は届いた順に必ず消費する。
        // 窓の間 (凍結中) の project の要求は atomic に残り、窓が閉じた buffer で消費される。
        for p in self.projects.iter_mut().filter(|p| !p.is_frozen()) {
            p.begin_buffer();
        }
        // freewheel export: while the export thread holds the audio
        // resources, write silence and skip dispatch so the worker pool
        // and plugin instances are exclusively driven by the export
        // render loop. **全 project が止まる**。
        if export_running {
            self.file_preview.silence();
            for p in self.projects.iter_mut().filter(|p| !p.is_frozen()) {
                p.idle_for_export(bridge.project(p.telemetry_slot), io, n);
            }
            return;
        }

        self.tick = self.tick.wrapping_add(1);
        self.missed = false;
        if let Some(rig) = &self.worker {
            rig.heal();
            if let Some(pool) = &rig.pool {
                // 音切れの後は、出しそびれたブロックの順番が今の回より前にある。
                let late = |due: &u32| due.wrapping_sub(self.tick) as i32;
                let now = self.projects.iter().filter_map(|p| p.head_due()).min_by_key(late);
                pool.set_now(now.filter(|d| late(d) < 0).unwrap_or(self.tick));
            }
        }
        let render_ahead = self.render_ahead;
        let (deadline, spin) = deadline(started, n, sample_rate);
        #[cfg(test)]
        let deadline = self.wait.map_or(deadline, |w| started + w);
        // 2 周目は描き溜めの続き ([`ProjectRt::top_up`])。全 project が出し終えてから (他の project の期限を食わない)。
        let rounds = [false, true].into_iter().take(if render_ahead { 2 } else { 1 });
        let count = self.projects.len();
        for (top_up, i) in rounds.flat_map(|r| (0..count).map(move |i| (r, i))) {
            let p = &mut self.projects[i];
            if p.is_frozen() {
                continue;
            }
            let is_scope = p.key == scope_project;
            let ctx = DeviceCtx {
                worker: self.worker.as_ref(),
                device_recycle: &mut self.device_recycle_tx,
                sampler: if p.key == sampler_project { self.sampler.as_deref() } else { None },
                sampler_rt: &mut self.sampler_rt,
                scope: is_scope.then_some(scope),
                device_scope: is_scope
                    .then_some(DeviceScopeCtx { bridge: device_scope, headers: &mut self.scope_headers }),
                render_ahead,
                tick: self.tick,
                deadline,
                spin,
                io,
            };
            if top_up {
                p.top_up(ctx, sample_rate, n);
                continue;
            }
            let telemetry = bridge.project(p.telemetry_slot);
            let played = p.play(ctx, telemetry, sample_rate, &mut self.master_l[..n], &mut self.master_r[..n]);
            self.missed |= played == Played::Missed;
        }
        let front = self.projects.iter().find(|p| p.key == scope_project && !p.is_frozen());
        let song = front.map_or_else(Default::default, |p| p.heard());
        self.file_preview.mix(&mut self.master_l[..n], &mut self.master_r[..n], sample_rate, song);
        if let Some(rig) = &self.worker {
            rig.profile.add_buffer(started.elapsed().as_nanos().min(u128::from(u64::MAX)) as u64);
        }
    }
}

impl Drop for DeviceRt {
    /// 手がまだ触っている project は解放しない (leak)。stream を落とすのはアプリの終了時 (off-RT) なので、先に有界に待つ。
    fn drop(&mut self) {
        self.cancel_all();
        let until = std::time::Instant::now() + std::time::Duration::from_millis(500);
        for p in self.projects.drain(..).chain(self.closing.drain(..)) {
            while p.in_flight() && std::time::Instant::now() < until {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if p.in_flight() {
                std::mem::forget(p);
            }
        }
    }
}
