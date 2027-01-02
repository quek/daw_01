//! 聞こえるブロックを出す: デバイス入力の受け皿、バスへの合算、メーター / transport / scope / 録音の範囲。

use super::*;

/// ブロックの中で、小節の頭が聞こえるフレーム。音は `latency` だけ遅れて聞こえる。
fn next_bar(s: &BlockSlot, tempo: &common::tempo_map::TempoMap, sample_rate: u32) -> Option<usize> {
    let rate = f64::from(sample_rate.max(1));
    let head = tempo.beat_to_seconds(s.beat) - f64::from(s.latency) / rate;
    let bar = common::note_value::beats_per_bar(s.time_sig);
    let next = crate::launcher::quantize::next_boundary(tempo.seconds_to_beat(head), bar);
    let frames = ((tempo.beat_to_seconds(next) - head) * rate).round().max(0.0) as usize;
    (frames < s.frames).then_some(frames)
}

impl ProjectRt {
    /// 聞こえている曲の進み方。
    pub(in crate::engine) fn heard(&self) -> crate::file_preview::SongHeard {
        crate::file_preview::SongHeard { rolling: self.playing && self.heard.rolling, ..self.heard }
    }

    /// この回のデバイス入力の `at` フレーム目からを、slot `i` のブロックのために受け皿へ写す (まだ届いていない分は無音)。
    pub(super) fn fill_input(&mut self, ctx: &DeviceCtx<'_>, i: usize, at: usize) {
        if let Some(song) = self.cached_song.as_deref() {
            let (s, input) = (&self.pipe.slots[i], ctx.io.input);
            self.input_stage.fill(song, s.frames, ctx.scope.is_some(), &s.live.monitored, |ch| {
                input.channel(ch).and_then(|x| x.get(at..))
            });
        }
    }

    /// ブロックが聞こえ始める: 監聴だけの音を重ね、画面と録音へ見せる。`at` = この回の中の位置。
    pub(super) fn present_block(&mut self, ctx: &mut DeviceCtx<'_>, telemetry: &ProjectTelemetry, seq: u64, sample_rate: u32, at: usize) {
        let i = slot_index(seq);
        let song_arc = self.cached_song.clone();
        // 差し替え (編集のたびに起きる) の前に描いたブロックの値も出す。つまみを動かしている間は、聞こえるブロックがどれもそれ。
        let same_file = self.pipe.slots[i].opened == self.pipe.opened;
        let metronome = self.shared.metronome_enabled.load(Ordering::Acquire);
        if self.pipe.slots[i].rendered && self.pipe.pool().is_some_and(|p| p.is_stalled()) {
            // 見捨てた pool のブロック: 途中の手まで (master の段を通らない等) の音かもしれない。
            self.pipe.slots[i].silence();
        }
        let s = &self.pipe.slots[i];
        let (playhead, end_playhead) =
            (self.slot_sample(s, s.playhead, s.beat), self.slot_sample(s, s.end_playhead, s.end_beat));
        // 録音したブロックか。止めた後に残した最後の 1 回は、停止がもう見えていても録音のうち (曲の位置もその
        // 末尾で止まる)。
        let last = s.last && self.pipe.recorded;
        let recording = self.shared.recording_requested.load(Ordering::Acquire) || last;
        let live = recording && s.playing && s.preroll == 0;
        self.pipe.recorded = live;
        self.pipe.record_heard |= live;
        let s = &mut self.pipe.slots[i];
        let n = s.frames;
        // r.md #156: オーディオ入力の録音の範囲は、実際にデバイスへ渡す時刻で決まる。
        let taking = live && (last || !self.take.stop_requested());
        self.take.observe(TakeBlock {
            live: taking,
            playhead,
            beat: s.beat,
            out_frame: ctx.io.out_frame + at as u64,
            frames: n as u32,
            latency: ctx.io.input_latency_frames.saturating_add(ctx.io.output_latency_frames),
            pdc: s.latency,
        });
        if s.fade_in {
            s.fade_head(sample_rate);
        }
        if s.rendered {
            // r.md #50: メーター / sampler はクリックを重ねる前 = 曲の音だけ。
            if let Some(scope) = ctx.scope {
                scope.write_block(&s.l[..n], &s.r[..n]);
            }
            if let Some(ds) = &mut ctx.device_scope {
                s.scope.flush(ds, self.key, &s.scope_watch);
            }
            if let Some(rig) = ctx.sampler {
                let transport = crate::sampler::BlockTransport {
                    playing: s.playing,
                    playhead: s.playhead,
                    playhead_beat: s.beat,
                    bpm: s.bpm,
                };
                ctx.sampler_rt.write_block(rig, s.index.as_deref(), &s.outs, &s.l, &s.r, n, transport);
                ctx.sampler_rt.mix_preview(rig, &mut s.l[..n], &mut s.r[..n], n);
            }
        }
        self.heard.rolling = s.playing && s.preroll == 0;
        if self.heard.rolling && self.heard.bar.is_none() {
            self.heard.bar = next_bar(s, &self.tempo_map, sample_rate).map(|b| at + b);
        }
        let click = metronome && s.click;
        if !click || s.drop_click {
            // 止まった・シークした所で、鳴りかけのクリックを捨てる (次に鳴らすときに続きが出ないように)。
            self.metronome.reset();
        }
        if click {
            // r.md #39: クリックの参照位置から master の PDC 遅延を引く (負になりうるので符号付き)。count-in も同じ。
            let (start, end) = if s.preroll == 0 {
                // 鳴っている拍の位置から。sample の位置から決めると、テンポが動く曲では表が丸めた分だけノートやループの端と
                // ずれ、描いた後でテンポを変えた曲ではブロックの長さが今の表と合わない。
                let at = |beat| self.tempo_map.beat_to_seconds(beat) * f64::from(sample_rate);
                (at(s.beat), at(s.tail_beat))
            } else {
                let at = s.click_at as f64;
                (at, at + n as f64)
            };
            let late = f64::from(s.latency);
            let window = ClickWindow { start: start - late, end: end - late, cut: s.cut };
            let grid = if s.preroll > 0 {
                // count-in は曲の tempo map ではなく定テンポ。
                crate::metronome::ClickGrid::Fixed { bpm: s.bpm }
            } else {
                crate::metronome::ClickGrid::Song(&self.tempo_map)
            };
            self.metronome.render(&mut s.l[..n], &mut s.r[..n], window, sample_rate, &grid, s.time_sig);
        }
        if let Some((at, len)) = s.fade_out {
            s.fade_tail(0, at, len);
        }
        if s.ends {
            self.pipe.ended = false;
            if s.past_end {
                telemetry.report_stopped_past_end();
            }
            // 聞こえた所で止める。その間に押された Play は残す必要が無い (もう曲末)。
            self.shared.playback.store(PlaybackCommand::Stop as u8, Ordering::Release);
        }
        TransportSnapshot {
            playhead: end_playhead,
            beat: s.end_beat,
            playing: s.playing && !s.ends,
            preroll: s.preroll.saturating_sub(n as u64),
            recording_live: live,
        }
        .publish(telemetry);
        if same_file && s.rendered {
            self.publish_meters(telemetry, i);
        }
        // ランチャーの走行状態は transport と同じ時間軸で (`LauncherBlock::publish` の doc)。
        if song_arc.is_some()
            && let Some(plane) = self.plane.as_deref()
        {
            let s = &self.pipe.slots[i];
            s.launcher.publish(plane, s.end_beat);
        }
        // 伸びる telemetry 面を差し替えたら、**その面へ一式 publish し終えたここで** GUI へ id を知らせる。
        let plane_id = self.plane.as_deref().map_or(0, TelemetryPlane::id);
        if same_file && telemetry.plane_id() != plane_id {
            telemetry.set_plane_id(plane_id);
        }
    }
}

impl ProjectRt {
    /// slot `i` のブロックの表示用のメーター面 (track peak / 声の数 / limiter GR / native device の GR / 変調の値)。
    ///
    /// 行の並びは **描いたときの曲**のもの (slot の索引)。その後でトラックを増減・並べ替えしていても、id で引いて出す。
    pub(in crate::engine) fn publish_meters(&self, telemetry: &ProjectTelemetry, i: usize) {
        let s = &self.pipe.slots[i];
        telemetry.set_master_limiter_gr_db(s.meters.limiter_gr_db);
        let (Some(plane), Some(index)) = (self.plane.as_deref(), s.index.as_deref()) else { return };
        plane.publish_native_meters(s.meters.device_readouts(&s.outs[..s.outs.len().min(index.track_count())]));
        let stage = &self.input_stage;
        plane.publish_tracks(index.track_rows().filter_map(|(id, t)| Some((id, s.outs.get(t)?))).map(|(id, o)| {
            // r.md #156: 録音待機中でモニターしていないトラックは入力レベルを出す (受け皿は今の曲の並び)。
            let row = self.song_index.track_pos(id).and_then(|t| stage.slot(t as u32));
            let input = row.filter(|x| x.metered).map_or((0.0, 0.0), |x| (x.peak_l, x.peak_r));
            (id, o.peak_l.max(input.0), o.peak_r.max(input.1), o.voices.iter().copied())
        }));
        plane.publish_mod_plane(s.mods.shown());
    }
}

#[cfg(test)]
impl ProjectRt {
    /// 全内蔵 device の GR を `gr(id)` にして、slot 0 のメーターへ写す。
    pub(in crate::engine) fn stage_native_gr(&mut self, gr: impl Fn(u64) -> f32) {
        let sched = &mut self.cached_schedule;
        for ns in sched.track_programs.iter_mut().chain([&mut sched.master_program]).flat_map(|p| &mut p.natives) {
            ns.readout = common::audio_bridge::NativeReadout::GainReduction(gr(ns.device_id));
        }
        let s = &mut self.pipe.slots[0];
        s.index = Some(Arc::clone(&self.song_index));
        for (o, p) in s.outs.iter_mut().zip(&sched.track_programs) {
            o.capture_meters(p);
        }
        crate::mixer::capture_readouts(&mut s.meters.readouts, &sched.master_program);
    }
}
