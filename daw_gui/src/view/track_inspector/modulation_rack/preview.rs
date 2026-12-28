//! 変調かオートメーションレーンがつまみを動かしているソースの、プレビューの評価 (r.md #89 Q8)。
//!
//! 動いていないソースは 1 周期を固定表示すれば足りる (周期的なので、 カーソル位置の値が常に実値と一致する)。
//! **つまみが動いているソースは周期的でない**ので、 固定窓は「今鳴っている形」 と違うものを描いてしまう。 そこで Random と
//! 同じ形 — 再生位置中心の時間窓をスクロールさせる — に倒し、 設定のままの形を薄く重ねて「どれだけ振られているか」 を見せる。

use common::audio_bridge::VoiceSnapshot;
use common::automation::SongTempoCurve;
use common::mod_graph::{MOD_TICK_FRAMES, ModNode, ModPlan, ModRuntime, NoteAnchor, NoteParams, TickCtx};
use common::model::{AutomationLane, MASTER_TRACK_ID, ParamStoreAt, RetriggerMode};

use super::ModBodyCtx;
use crate::app::AppData;

/// プレビューの 1 系列 (x は canvas 内の比 `0..=1`、 y は unipolar 出力 `0..=1`)。
pub(super) type Series = Vec<(f32, f32)>;

/// 窓のサンプル点数 (canvas の横解像度と揃える)。
const PREVIEW_POINTS: usize = 160;

/// 窓に収める周期数 (変調が掛かる前の、いまの速さで)。 これより速い / 遅いソースは下の上下限で挟む。
const WINDOW_CYCLES: f64 = 4.0;
/// 窓の刻み数の上限 / 下限。 上限は 1 フレームあたりの計算量の頭打ち
/// (≒2.7 秒 @48k)、 下限は 160 点のサンプルが 1 刻みを割らないため。
const MAX_TICKS: i64 = 2048;
const MIN_TICKS: i64 = PREVIEW_POINTS as i64;

/// 再生位置より後ろの note-on を、いまのノートとみなす幅 (秒)。再生位置とボイスは別々に届くので、少し前後する。
const VOICE_LEAD_SECS: f64 = 0.1;

/// r.md #117: ソース `sid` が属するトラックで **いま鳴っているボイス** (engine が publish した `TrackVoicesTick` の値)。
///
/// 再生位置 `secs` より後ろで押したものは除く。前へ戻して再生すると、戻す前に離したノートが engine の表に余韻として残る。
pub(super) fn owner_track_voices(app: &AppData, sid: u32, secs: f64) -> impl Iterator<Item = VoiceSnapshot> + '_ {
    let owner = app.cur.song_doc.song().mod_source_owner(sid);
    let voices = app.cur.transport.live.track_voices.iter().filter(move |(track, _)| Some(*track) == owner).map(|(_, v)| *v);
    voices.filter(move |v| v.on_secs <= secs + VOICE_LEAD_SECS)
}

/// [`owner_track_voices`] のうち、最後に鳴り始めたノート。
fn newest_note(app: &AppData, sid: u32, secs: f64) -> Option<NoteAnchor> {
    let newest = owner_track_voices(app, sid, secs).max_by(|a, b| a.on_secs.total_cmp(&b.on_secs))?;
    Some(NoteAnchor { beat: newest.on_beat, secs: newest.on_secs, release_secs: newest.off_secs })
}

/// つまみが動いているソース 1 つを、再生位置で解いたもの。窓もカーソルもここから出す。
///
/// **評価は `mod_graph::tick` そのもの**を回す — プレビュー用に別の式を書かない (描画 == 評価の SSoT。 別式にすると
/// 「絵は動くのに音は動かない」 が起きる)。積分する位相は、engine が publish した実際の位相から続ける。
///
/// 近似が 2 つ残る:
/// - フォロワーの env は最後に publish された値で固定する (窓の中で音は動かない)。
/// - engine がこの近くを鳴らしていないとき (止めて別の所へ動かした直後など) は実際の位相が無いので、閉形式でシードする。
pub(super) struct MovedSource<'a> {
    app: &'a AppData,
    live: &'a crate::handler::view_model::LiveParamScope,
    /// このソースと、その値が依るソースだけの計画。
    plan: ModPlan,
    slot: u16,
    /// `plan` が引くレーンと、その持ち主。
    lanes: Vec<(u32, &'a AutomationLane)>,
    tempo: SongTempoCurve<'a>,
    dt_secs: f64,
    /// 再生位置の拍と刻み。
    beat: f64,
    tick: i64,
    /// 再生位置の刻みを評価した状態。
    rt: ModRuntime,
    /// `rt` へ回した刻みの数 (次に渡す刻みの番号)。
    steps: i64,
}

impl<'a> MovedSource<'a> {
    /// つまみが動いていなければ `None` (効いていないレーンは計画に載らない)。
    pub(super) fn at_playhead(cx: &'a ModBodyCtx<'a>, sid: u32) -> Option<Self> {
        let slot = cx.plan.slot_of(sid).filter(|&s| cx.plan.is_moved(s))?;
        let (plan, slot) = cx.plan.upstream_of(slot)?;
        let song = cx.app.cur.song_doc.song();
        let dt_secs = f64::from(MOD_TICK_FRAMES) / f64::from(cx.app.ipc.sample_rate.max(1));
        let lanes = plan.lanes.iter().filter_map(|l| {
            let owner = match l.store {
                ParamStoreAt::Song => MASTER_TRACK_ID,
                ParamStoreAt::Track(i) => song.tracks.get(i as usize)?.id,
            };
            Some((owner, song.lanes_at(l.store).iter().find(|x| x.enabled && x.target == l.target)?))
        });
        let lanes = lanes.collect();
        let mut rt = ModRuntime::default();
        rt.install(&plan);
        let plane = &cx.app.cur.transport.live.mod_plane;
        for (slot, node) in (0u16..).zip(&plan.nodes) {
            // ノート起点のソースは、持ち主のトラックで最後に鳴ったノートから。鳴っていなければ、曲の頭で 1 音鳴らした形を描く。
            rt.set_note_anchor(slot, Some(newest_note(cx.app, node.source_id, cx.secs).unwrap_or_default()));
            rt.set_follower(slot, plane.scalar(node.source_id));
        }
        #[allow(clippy::cast_possible_truncation)]
        let tick = (cx.secs / dt_secs) as i64;
        let tempo = SongTempoCurve::of(song);
        let mut now = Self { app: cx.app, live: &cx.live, plan, slot, lanes, tempo, dt_secs, beat: cx.beat, tick, rt, steps: 0 };
        let mut rt = std::mem::take(&mut now.rt);
        // publish された位相は、再生位置と 1 ブロックほどずれた刻みのもの。そこから再生位置まで寄せる。
        let ahead = tick - plane.phases().0;
        if ahead.abs() <= MAX_TICKS / 2 {
            rt.resume(&now.plan, 0, |id| plane.phase(id));
            #[allow(clippy::cast_precision_loss)]
            let beat = cx.beat - ahead as f64 * dt_secs * f64::from(now.tempo.at(cx.beat)) / 60.0;
            let (mut at, mut beat) = (tick - ahead, beat.max(0.0));
            while at != tick {
                let left = tick - at;
                let ticks = if now.is_modulated() { left.signum() } else { left };
                beat = (beat + now.step(&mut rt, at, beat, ticks)).max(0.0);
                at += ticks;
            }
        }
        now.step(&mut rt, tick, cx.beat, 0);
        now.rt = rt;
        Some(now)
    }

    /// 刻み `tick` (拍 `beat`) を評価し、位相を `ticks` 刻みぶん進める (負なら戻す)。進む拍を返す。
    #[allow(clippy::cast_precision_loss)]
    fn step(&mut self, rt: &mut ModRuntime, tick: i64, beat: f64, ticks: i64) -> f64 {
        let song = self.app.cur.song_doc.song();
        let dt_secs = ticks as f64 * self.dt_secs;
        let bpm = f64::from(self.tempo.at(beat));
        let dt_beats = bpm * dt_secs / 60.0;
        // 行の供給元 (アレンジかセルか) は engine の走行状態で解く。
        let timeline = self.live.timeline_at(beat);
        let ctx = TickCtx { beat, secs: tick as f64 * self.dt_secs, bpm, dt_beats, dt_secs, tick_index: self.steps };
        common::mod_graph::tick(&self.plan, rt, None, ctx, |_, target| {
            let &(owner, lane) = self.lanes.iter().find(|(_, l)| l.target == *target)?;
            // 録音中のつまみは、いまの値で鳴る。通り過ぎた所は、録れた線のとおりに鳴っていた。
            Some(if beat < self.beat { timeline.lane_value(owner, lane, song) } else { timeline.param_value(owner, Some(lane), song, 0.0) })
        });
        self.steps += 1;
        dt_beats
    }

    fn node(&self) -> &ModNode {
        &self.plan.nodes[usize::from(self.slot)]
    }

    /// 変調が掛かっているか (レーンだけでなく)。変調は 1 刻みずつ積む。
    fn is_modulated(&self) -> bool {
        !self.node().in_edges.is_empty()
    }

    /// 再生位置で解けたつまみ。鳴っているノートはそれぞれ、これを自分の頭からの時刻で引く。
    pub(super) fn params(&self) -> NoteParams {
        self.rt.note_params(usize::from(self.slot))
    }

    /// 再生位置における周期位置。
    ///
    /// MSEG のカーブエディタと Steps のグリッドは「形を編集する面」 なので時間窓へは倒せない (点をドラッグする座標が動いて
    /// しまう)。カーソルと点灯段だけを、いま鳴っている位相に合わせる。
    pub(super) fn cycles(&self) -> f64 {
        self.rt.phase(self.slot)
    }

    /// 再生位置中心の窓の `(いま鳴っている形, 設定のままの形, カーソル)`。
    ///
    /// 窓は [`WINDOW_CYCLES`] 周期を目安に [`MIN_TICKS`]..=[`MAX_TICKS`] で挟む。曲頭近くでは左端が 0 に張り付くので、
    /// 再生位置は窓の中央とは限らない。カーソルは、ノート起点なら鳴っているノートごとの値 (鳴っていなければ無し)。
    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
    pub(super) fn window(mut self) -> (Series, Series, Vec<(f32, f32)>) {
        let (start, ticks) = self.span();
        // 点は**必ず `PREVIEW_POINTS + 1` 個**、 `x` は `0.0` で始まり `1.0` で終わる。
        let points: Vec<i64> = (0..=PREVIEW_POINTS as i64).map(|i| start + i * ticks / PREVIEW_POINTS as i64).collect();
        // レーンだけなら、点と点の間は 1 歩でよい (レーンは刻みよりずっと遅い)。
        let stops = if self.is_modulated() { (start..=start + ticks).collect() } else { points.clone() };
        let mut now = Series::from_iter((0..points.len()).map(|i| (i as f32 / PREVIEW_POINTS as f32, 0.0)));
        let mut still = now.clone();
        let here = self.tick;
        let back = stops.iter().rev().copied().filter(|&t| t < here);
        let forward = stops.iter().copied().filter(|&t| t > here);
        let ways: [&mut dyn Iterator<Item = i64>; 2] = [&mut { back }, &mut { forward }];
        for way in ways {
            let (mut rt, mut tick, mut beat) = (self.rt.clone(), here, self.beat);
            rt.resume(&self.plan, self.steps, |id| self.plan.slot_of(id).map(|s| self.rt.phase(s)));
            loop {
                let next = way.next();
                let dt_beats = self.step(&mut rt, tick, beat, next.map_or(0, |n| n - tick));
                if let Ok(i) = points.binary_search(&tick) {
                    let time = rt.time_for(self.node(), usize::from(self.slot), beat, tick as f64 * self.dt_secs);
                    now[i].1 = rt.value(self.slot);
                    still[i].1 = common::modulators::generator_scalar(&self.node().kind, time).unwrap_or(0.0);
                }
                let Some(next) = next else { break };
                (tick, beat) = (next, (beat + dt_beats).max(0.0));
            }
        }
        let x = (here - start) as f32 / ticks as f32;
        (now, still, self.values().into_iter().map(|v| (x, v)).collect())
    }

    /// 窓の先頭の刻みと、刻み数。
    #[allow(clippy::cast_possible_truncation)]
    fn span(&self) -> (i64, i64) {
        let bpm = f64::from(self.app.cur.song_doc.song().bpm.max(1.0));
        let hz = self.params().base_hz(bpm).unwrap_or(1.0);
        let want = if hz > 0.0 { WINDOW_CYCLES / hz / self.dt_secs } else { 0.0 };
        let ticks = (want as i64).clamp(MIN_TICKS, MAX_TICKS);
        ((self.tick - ticks / 2).max(0), ticks)
    }

    /// いま出ている値。ノート起点なら鳴っているノートごと (鳴っていなければ無し)。
    fn values(&self) -> Vec<f32> {
        let node = self.node();
        if node.retrigger != RetriggerMode::Note {
            return vec![self.rt.value(self.slot)];
        }
        let (params, secs) = (self.params(), self.tick as f64 * self.dt_secs);
        let time = |v: VoiceSnapshot| common::modulators::ModTime::at_note(self.beat, secs, v.on_beat, v.on_secs, v.off_secs);
        owner_track_voices(self.app, node.source_id, secs).map(|v| params.value(&node.kind, time(v))).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::audio_bridge::VoiceSnapshot;
    use common::model::{
        AdsrConfig, AutomationClip, AutomationContent, AutomationPoint, AutomationTarget, ClipContent, LfoConfig, LfoShape,
        ModParam, ModRate, ModRateMode, ModRouting, ModSource, ModSourceKind, Polarity, RandomConfig, Song,
    };
    use daw_ui_renderer::Rect;

    use crate::view::track_inspector::modulation_rack::{bodies, mod_editor_style};

    const DT: f64 = 64.0 / 48_000.0;
    /// 再生位置の刻み (120 BPM で 8 拍と少し)。
    const HERE: i64 = 3100;

    fn free(hz: f32) -> ModRate {
        ModRate { mode: ModRateMode::Free, hz, ..ModRate::default() }
    }

    fn lfo(rate: ModRate, retrigger: RetriggerMode) -> ModSourceKind {
        ModSourceKind::Lfo(LfoConfig { shape: LfoShape::Triangle, rate, retrigger, ..LfoConfig::default() })
    }

    /// ソース 1 (`kind`) と、1 の速さを揺らすのに使う 3 Hz の LFO (2) がある曲。
    fn app(kind: ModSourceKind) -> AppData {
        let mut app = crate::test_support::headless_app();
        app.ipc.sample_rate = 48_000;
        let track = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            song.bpm = 120.0;
            let source = |id, kind| ModSource { id, owner_track_id: track, color: [1.0; 3], kind, enabled: true };
            song.mod_sources = vec![source(1, kind), source(2, lfo(free(3.0), RetriggerMode::FreeRun))];
        });
        app
    }

    /// ソース 1 の `param` のレーン。`points` は (拍, 値)。
    fn draw_lane(app: &mut AppData, param: ModParam, points: &[(f64, f64)]) {
        app.edit_song(|song: &mut Song| {
            let points = points.iter().zip(1..).map(|(&(time_beat, value), id)| AutomationPoint { id, time_beat, value, ..Default::default() });
            let curve = AutomationContent { points: points.collect(), next_point_id: 100 };
            let content_id = song.alloc_content(ClipContent::Automation(curve), String::new());
            let clip = AutomationClip { id: 1, length_beats: 32.0, content_id, ..AutomationClip::default() };
            let lane = AutomationLane::new(AutomationTarget::ModSourceParam { source_id: 1, param }, 0.0);
            let track = song.tracks[0].id;
            song.push_lane(track, AutomationLane { clips: vec![clip], ..lane });
        });
    }

    fn modulate_rate(app: &mut AppData) {
        let target = AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::Rate };
        app.edit_song(|song| {
            song.tracks[0].mod_routings.push(ModRouting { id: 9, target, source_id: 2, depth: 0.1, polarity: Polarity::Bipolar, enabled: true });
        });
    }

    fn with_cx<T>(app: &AppData, f: impl FnOnce(&ModBodyCtx<'_>) -> T) -> T {
        let plan = common::mod_graph::build_plan(app.cur.song_doc.song(), 0, |beat| beat * 0.5);
        let secs = HERE as f64 * DT + 1e-9;
        f(&ModBodyCtx {
            app,
            editor: mod_editor_style(&app.theme),
            area: Rect { x: 0.0, y: 0.0, w: 280.0, h: 400.0 },
            pad: 12.0,
            lx: 12.0,
            row_w: 256.0,
            beat: secs * 2.0,
            secs,
            plan: &plan,
            live: app.live_param_scope(),
        })
    }

    /// 曲の頭から 1 刻みずつ通しで鳴らした、ソース 1 の刻みごとの値。再生位置の `lead` 刻み先の位相を、engine と同じに publish する。
    fn play_through(app: &mut AppData, lead: i64) -> Vec<f32> {
        let song = app.cur.song_doc.song().clone();
        let plan = common::mod_graph::build_plan(&song, 1, |beat| beat * 0.5);
        let slot = plan.slot_of(1).expect("ソース 1");
        let mut rt = ModRuntime::default();
        rt.install(&plan);
        let mut out = Vec::new();
        for k in 0..HERE + MAX_TICKS {
            if k == HERE + lead {
                let plane = &mut app.cur.transport.live.mod_plane;
                plane.clear();
                plan.slot_ids.iter().for_each(|&id| plane.push(id, 0.0));
                let (tick, phases) = rt.phases();
                plane.set_phases(tick, phases.iter().copied());
            }
            let secs = k as f64 * DT;
            let ctx = TickCtx { beat: secs * 2.0, secs, bpm: 120.0, dt_beats: DT * 2.0, dt_secs: DT, tick_index: k };
            common::mod_graph::tick(&plan, &mut rt, None, ctx, |at, target| {
                let lane = song.lanes_at(at).iter().find(|l| l.target == *target)?;
                Some(common::automation::lane_value_at(lane, &song.clip_contents, secs * 2.0))
            });
            out.push(rt.value(slot));
        }
        out
    }

    /// 窓の線は、曲の頭から通しで鳴らした値と重なり、点はいまの値そのもの。
    #[test]
    fn the_window_shows_what_a_play_through_sounds_like() {
        let sweep: &[(f64, f64)] = &[(0.0, 0.5), (16.0, 6.0)];
        let random = ModSourceKind::Random(RandomConfig { rate: free(3.0), smooth: 1.0, ..RandomConfig::default() });
        let from_beat = RetriggerMode::FromBeat { anchor_beat: 1.0 };
        type Case<'a> = (&'a str, ModSourceKind, &'a [(ModParam, &'a [(f64, f64)])], bool);
        let cases: [Case<'_>; 7] = [
            ("Hz", lfo(free(1.0), RetriggerMode::FreeRun), &[(ModParam::Rate, sweep)], false),
            ("Hz、途中が起点", lfo(free(1.0), from_beat), &[(ModParam::Rate, sweep)], false),
            ("Random の Hz", random, &[(ModParam::Rate, sweep)], false),
            ("音符の長さ", lfo(ModRate::default(), RetriggerMode::FreeRun), &[(ModParam::RateDiv, &[(0.0, 8.0), (16.0, 0.0)])], false),
            ("位相", lfo(free(2.0), RetriggerMode::FreeRun), &[(ModParam::LfoPhase, &[(0.0, 0.0), (16.0, 1.0)])], false),
            ("Hz と変調", lfo(free(1.0), RetriggerMode::FreeRun), &[(ModParam::Rate, sweep)], true),
            ("変調だけ", lfo(free(1.0), RetriggerMode::FreeRun), &[], true),
        ];
        for (name, kind, lanes, modulated) in cases {
            let mut app = app(kind);
            for (param, points) in lanes {
                draw_lane(&mut app, *param, points);
            }
            if modulated {
                modulate_rate(&mut app);
            }
            for lead in [0, 16, -40] {
                let heard = play_through(&mut app, lead);
                with_cx(&app, |cx| {
                    let source = MovedSource::at_playhead(cx, 1).expect("動いている");
                    let (start, ticks) = source.span();
                    let (now, _, cursors) = source.window();
                    let off = now.iter().zip(0..).map(|((_, v), i)| {
                        let tick = start + i * ticks / PREVIEW_POINTS as i64;
                        (v - heard[usize::try_from(tick).expect("曲の中")]).abs()
                    });
                    let worst = off.fold(0.0, f32::max);
                    assert!(worst < 0.05, "{name} (位相は {lead} 刻み先): 線が {worst} ずれる");
                    let &[(x, value)] = &cursors[..] else { panic!("点は 1 つ: {cursors:?}") };
                    assert!((x - 0.5).abs() < 0.01, "{name}: 点は再生位置 {x}");
                    let dot = (value - heard[usize::try_from(HERE).expect("曲の中")]).abs();
                    assert!(dot < 0.01, "{name} (位相は {lead} 刻み先): 点が {dot} ずれる");
                });
            }
        }
    }

    /// つまみを録音している間、点はレーンの元の線でなく、いま動かしている値のもの (engine もそれで鳴らす)。
    #[test]
    fn a_knob_being_recorded_shows_its_own_value() {
        use crate::app::{AppEvent, ModSourceEdit, ParamSurface};
        let mut app = app(lfo(free(1.0), RetriggerMode::FreeRun));
        draw_lane(&mut app, ModParam::LfoPhase, &[(0.0, 0.0), (32.0, 0.0)]);
        let dot = |app: &AppData| with_cx(app, |cx| MovedSource::at_playhead(cx, 1).expect("動いている").window().2[0].1);
        let secs = HERE as f64 * DT;
        let at_phase = |phase: f32| {
            let kind = ModSourceKind::Lfo(LfoConfig { shape: LfoShape::Triangle, rate: free(1.0), phase, ..LfoConfig::default() });
            common::modulators::generator_scalar(&kind, common::modulators::ModTime::new(secs * 2.0, secs)).expect("LFO")
        };
        assert!((dot(&app) - at_phase(0.0)).abs() < 1e-3, "録る前は線");
        let track_id = app.cur.song_doc.song().tracks[0].id;
        app.cur.recording.recording_mode = common::model::RecordingMode::Touch;
        app.cur.transport.is_playing = true;
        app.cur.transport.playhead_beat = Some(secs * 2.0);
        let target = AutomationTarget::ModSourceParam { source_id: 1, param: ModParam::LfoPhase };
        app.handle_event(AppEvent::ParamGestureBegin { surface: ParamSurface::Rack, track_id, target });
        app.handle_event(AppEvent::EditModSource { id: 1, edit: ModSourceEdit::LfoPhase(0.3) });
        app.record_automation_tick(secs * 2.0);
        assert!((at_phase(0.3) - at_phase(0.0)).abs() > 0.1, "前提");
        assert!((dot(&app) - at_phase(0.3)).abs() < 1e-3, "録音中はつまみの値: {} / {}", dot(&app), at_phase(0.3));
    }

    /// 効いていないレーン (選んでいない方の速さ、切ったレーン、バイパス中のソース) では、1 周期の固定表示のまま変わらない。
    #[test]
    fn a_lane_that_does_nothing_keeps_the_fixed_picture() {
        let kind = || lfo(free(1.0), RetriggerMode::FreeRun);
        let picture = |app: &AppData| with_cx(app, |cx| bodies::preview_series(cx, &cx.app.mod_source_display()[0]));
        let shown = |mut a: AppData| {
            let track = a.cur.song_doc.song().tracks[0].id;
            a.select_track(track);
            picture(&a)
        };
        let still = shown(app(kind()));
        assert!(still.1.is_empty() && !still.0.is_empty(), "動いていなければ重ねる形は無い");
        let lane = |param| {
            let mut app = app(kind());
            draw_lane(&mut app, param, &[(0.0, 5.0)]);
            app
        };
        assert_eq!(shown(lane(ModParam::RateDiv)), still, "選んでいない方の速さ");
        let mut off = lane(ModParam::Rate);
        off.edit_song(|song| song.tracks[0].automation_lanes[0].enabled = false);
        assert_eq!(shown(off), still, "切ったレーン");
        let mut bypassed = lane(ModParam::Rate);
        bypassed.edit_song(|song| song.mod_sources[0].enabled = false);
        assert_eq!(shown(bypassed), still, "バイパス中のソース");
        assert_ne!(shown(lane(ModParam::Rate)), still, "効くレーンなら窓になる");
    }

    /// ノート起点で、鳴っているノートが無い間は、線だけを出して点は出さない。変調だけで動いているときも同じ。
    #[test]
    fn a_note_source_without_a_sounding_note_has_no_dot() {
        let mut lane = app(lfo(free(1.0), RetriggerMode::Note));
        draw_lane(&mut lane, ModParam::Rate, &[(0.0, 5.0)]);
        let mut modulated = app(lfo(free(1.0), RetriggerMode::Note));
        modulate_rate(&mut modulated);
        for app in [lane, modulated] {
            let (now, still, dots) = with_cx(&app, |cx| MovedSource::at_playhead(cx, 1).expect("動いている").window());
            assert_eq!((now.len(), still.len(), dots.len()), (PREVIEW_POINTS + 1, PREVIEW_POINTS + 1, 0));
        }
    }

    /// 前へ戻して再生したとき、戻す前に離したノートが残っていても、絵は変わらない。
    #[test]
    fn notes_left_over_from_before_a_seek_are_ignored() {
        let picture = |left_over: bool| {
            let mut app = app(lfo(free(1.0), RetriggerMode::Note));
            draw_lane(&mut app, ModParam::Rate, &[(0.0, 5.0)]);
            let track = app.cur.song_doc.song().tracks[0].id;
            let voices = &mut app.cur.transport.live.track_voices;
            voices.push((track, VoiceSnapshot { on_beat: 8.0, on_secs: 4.0, off_secs: None }));
            if left_over {
                voices.push((track, VoiceSnapshot { on_beat: 18.0, on_secs: 9.0, off_secs: Some(9.1) }));
            }
            with_cx(&app, |cx| MovedSource::at_playhead(cx, 1).expect("動いている").window())
        };
        assert_eq!(picture(true), picture(false));
    }

    /// ノート起点は、鳴っているノートごとに、いま効いているつまみの値を出す。ADSR の点は、いまの形の線の上に乗る。
    #[test]
    fn note_dots_use_the_knobs_in_effect() {
        let voices = |app: &mut AppData| {
            let track = app.cur.song_doc.song().tracks[0].id;
            for (on_secs, off_secs) in [(4.0, None), (3.9, Some(4.05)), (2.0, None)] {
                app.cur.transport.live.track_voices.push((track, VoiceSnapshot { on_beat: on_secs * 2.0, on_secs, off_secs }));
            }
        };
        let mut wave = app(lfo(free(1.0), RetriggerMode::Note));
        draw_lane(&mut wave, ModParam::Rate, &[(0.0, 5.0)]);
        voices(&mut wave);
        let (_, _, dots) = with_cx(&wave, |cx| MovedSource::at_playhead(cx, 1).expect("動いている").window());
        let secs = HERE as f64 * DT;
        for ((_, value), on) in dots.iter().zip([4.0, 3.9, 2.0]) {
            let time = common::modulators::ModTime::at_note(secs * 2.0, secs, on * 2.0, on, None);
            let want = common::modulators::generator_scalar(&lfo(free(5.0), RetriggerMode::Note), time).expect("LFO");
            assert!((value - want).abs() < 1e-3, "{on} 秒のノート: {value} / {want}");
        }
        assert_eq!(dots.len(), 3);

        let mut adsr = app(ModSourceKind::Adsr(AdsrConfig { attack_ms: 10.0, ..AdsrConfig::default() }));
        draw_lane(&mut adsr, ModParam::AdsrAttack, &[(0.0, 400.0)]);
        voices(&mut adsr);
        let config = AdsrConfig { attack_ms: 10.0, ..AdsrConfig::default() };
        let (line, still, dots) = with_cx(&adsr, |cx| super::super::bodies_lfo::adsr_preview(cx, 1, &config));
        assert_eq!((still.len(), dots.len()), (1, 3));
        // 0.133 秒押したノートは、400 ms の Attack の途中。
        assert!((dots[0].1 - 0.333).abs() < 0.01, "{dots:?}");
        for &(x, value) in [&dots[0], &dots[2]] {
            let i = (x * (line.len() - 1) as f32).round() as usize;
            assert!((line[i].1 - value).abs() < 0.03, "線 {:?} 点 {x} {value}", line[i]);
        }
    }
}
