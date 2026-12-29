//! 列 (シーン) のフォローアクションの走行状態と、その張り / 張り直し / 発火。
//!
//! 行 (`RowRuntime`) のフォローと対になる部分だけをここへ分ける。**クリップのフォローより
//! 優先する** (Live 12 の規則) ので、`LauncherRuntime::update` は行を解く前に
//! [`LauncherRuntime::tick_scene_follow`] を呼ぶ。

use super::*;

/// 列 (シーン) のフォローアクションの走行状態。
#[derive(Debug, Clone)]
pub(super) struct SceneRun {
    pub(super) scene_id: u32,
    pub(super) at: f64,
    /// その列でいちばん長いセルの長さ (拍)。**Linked (既定) の再武装に要る** —
    /// 0 のまま張り直すと `due_beat` が `None` を返し、以後そのシーンの
    /// フォローアクションが二度と発火しない。
    pub(super) longest: f64,
    /// `at` の周期の起点 (撃った拍 / 直前の発火拍)。設定が変わったときの張り直しに要る。
    pub(super) base: f64,
    /// `at` を導いたときの列の設定。`Song` 側で変わったら走行中でも張り直す
    /// ([`LauncherRuntime::resync_scene_follow`]、行の `armed_follow` と対)。
    pub(super) armed: FollowAction,
}

impl SceneRun {
    pub(super) const NONE: Self = Self {
        scene_id: 0,
        at: f64::INFINITY,
        longest: 0.0,
        base: 0.0,
        armed: FollowAction {
            enabled: false,
            a: FollowActionKind::NoAction,
            b: FollowActionKind::NoAction,
            chance_a: 100,
            linked: true,
            time_beats: 4.0,
            multiplier: 1,
        },
    };
}

impl LauncherRuntime {
    /// 列のフォローアクションの走行状態を捨てる。
    ///
    /// **「全行の走行状態をリセットする操作」と同じ寿命**にする — プロジェクト
    /// 切替 / 再生開始 (reseed) / 全停止 / 全行アレンジ復帰。1 行だけの停止・
    /// アレンジ復帰では捨てない (他の行はまだその列を鳴らしているので、列の
    /// 連鎖はまだ生きている)。残したまま全停止すると、止めたはずの全行が
    /// `scene.at` に到達した瞬間に勝手に鳴り出す。
    pub(super) fn disarm_scene(&mut self) {
        self.scene = SceneRun::NONE;
    }

    /// 列のフォローアクションの起点を張る。Linked は「その列で最も長いセル」を
    /// 1 周とみなす — 列そのものは長さを持たないので、鳴っている中身から導く。
    pub(super) fn arm_scene_follow(
        &mut self,
        song: SongRef<'_>,
        scene_id: u32,
        fire: f64,
        longest: f64,
        now: f64,
    ) {
        let follow = song
            .index
            .scene_pos(scene_id)
            .and_then(|pos| song.scenes.get(pos))
            .map(|s| s.follow.clone())
            .unwrap_or_default();
        let base = if fire.is_finite() { fire } else { now };
        self.scene = SceneRun {
            scene_id,
            at: follow::due_beat(&follow, base, longest).unwrap_or(f64::INFINITY),
            longest,
            base,
            armed: follow,
        };
    }

    /// 走行中に列のフォローアクションの設定が変わったら張り直す (行の
    /// [`Self::resync_cells`] と同じ規則、SSoT は `Song`)。起点 `base` から周期を刻んで
    /// `now` 以降で最初の発火へ。
    pub(super) fn resync_scene_follow(&mut self, song: SongRef<'_>, now: f64) {
        if self.scene.scene_id == 0 {
            return;
        }
        let Some(scene) = song.index.scene_pos(self.scene.scene_id).and_then(|pos| song.scenes.get(pos)) else {
            return;
        };
        if scene.follow == self.scene.armed {
            return;
        }
        self.scene.armed = scene.follow.clone();
        self.scene.at =
            follow::next_due_beat(&scene.follow, self.scene.base, self.scene.longest, now)
                .unwrap_or(f64::INFINITY);
    }

    /// 列のフォローアクション。**クリップのそれより優先**するので、行を解く前に
    /// ここで予約を置く (行の予約は「新しい発火が前を置き換える」)。
    ///
    /// **グローバル量子化は受け取らない** — 列のフォローアクションはそれを
    /// 迂回する (計画書 §2.3) ので、発火拍の解決に使う値が無い。
    pub(super) fn tick_scene_follow(&mut self, song: SongRef<'_>, span: BufferSpan) {
        if !self.scene.at.is_finite() || self.scene.at >= span.end_beat() {
            return;
        }
        let fire = self.scene.at.max(span.start_beat);
        let Some((pos, scene)) =
            song.index.scene_pos(self.scene.scene_id).and_then(|pos| Some((pos, song.scenes.get(pos)?)))
        else {
            self.disarm_scene();
            return;
        };
        let follow = scene.follow.clone();
        if !self.follow_enabled {
            // 全体 off (r.md #161、[`Self::set_follow_enabled`]): 発火を見送り、時計だけ同じ格子
            // (`base` は動かさない) の次の周期へ送る。
            self.scene.at = follow::next_due_beat(&follow, self.scene.at, self.scene.longest, fire)
                .unwrap_or(f64::INFINITY);
            return;
        }
        let n = self.fill_scene_occupancy(song);
        let seed = follow::row_seed(SCENE_SEED_SALT, self.scene.scene_id);
        let scene_pos = |id| song.index.scene_pos(id);
        let draw = self.draw_beat(fire);
        let outcome = follow::resolve(&follow, &self.occupied[..n], pos, scene_pos, seed, draw);
        match outcome {
            FollowOutcome::Keep => {
                // 再武装は **初回と同じ長さ** (その列の最長セル) で張る。
                let longest = self.scene.longest;
                self.scene.base = fire;
                self.scene.at =
                    follow::due_beat(&follow, fire, longest).unwrap_or(f64::INFINITY);
            }
            // `queue_all` が列の連鎖も解除する。
            FollowOutcome::Stop => self.queue_all(QueueTarget::Stop, fire, false),
            FollowOutcome::Go(idx) => match song.scenes.get(idx).map(|s| s.id) {
                Some(id) => self.launch_scene(song, FireAt::Chain { fire }, id, span.start_beat),
                None => self.disarm_scene(),
            },
        }
    }

    /// セルを鳴らす予約のうち、列のフォローに取り消されずに鳴るものがあるか。列が移ると全部の行の予約が置き換わるので、次の
    /// 発火より後の予約は、その発火で列が動かないときだけ残る (移った先で鳴るかは [`Self::scene_follow_starts_cell`])。
    pub(super) fn reserved_cell_survives(&mut self, song: SongRef<'_>) -> bool {
        let first = |rows: &[RowRuntime]| {
            let cells = rows.iter().filter_map(|r| r.queued.as_ref()).filter(|q| matches!(q.target, QueueTarget::Cell(_)));
            cells.map(|q| q.at_beat).reduce(f64::min)
        };
        let Some(first) = first(&self.rows) else { return false };
        if !self.follow_enabled || !self.scene.at.is_finite() || first < self.scene.at {
            return true;
        }
        let n = self.fill_scene_occupancy(song);
        let Some(from) = song.index.scene_pos(self.scene.scene_id).filter(|&p| p < n) else { return true };
        may_keep(song, &self.occupied[..n], from)
    }

    /// 列のフォローアクションが、この先セルを鳴らしうるか。空の列へ移っても、その列のフォローが続きを決めるので、行き先を
    /// 全部たどる。
    ///
    /// **セルのある列へ移っても、鳴るとは限らない。** 連鎖でもセルは自分の量子化を待つので、境目より先に次の列へ移ると予約は
    /// 取り消され、同じ間合いで回り続ける限り一度も鳴らない。列へ移る拍は、最初に着いた拍に連鎖の周期 (輪ごとの長さの最大公約数)
    /// の倍数を足したものに限られるので、その中で境目までの待ちが最も短いものと、その列のフォローの間隔を比べる。決められない所は
    /// 鳴る方に倒す (鳴るのに止めるより、止まらない方がよい)。
    ///
    /// RT 安全: 事前確保した作業領域の中だけ。仕事は列の数に比例。
    pub(super) fn scene_follow_starts_cell(&mut self, song: SongRef<'_>) -> bool {
        if !self.scene.at.is_finite() {
            return false;
        }
        let n = self.fill_scene_occupancy(song);
        let Some(from) = song.index.scene_pos(self.scene.scene_id).filter(|&p| p < n) else { return false };
        let Self { occupied, scene_walk: walk, scene, .. } = self;
        let occupied = &occupied[..n];
        let Some(period) = walk.follow_chain(song, occupied, (from, scene.longest)) else { return true };
        walk.reached().any(|(to, ticks)| occupied[to] && cells_sound(song, occupied, to, scene.at + to_beats(ticks), period))
    }

    /// 「その列にどれかの行のセルがあるか」を作業領域へ埋め、有効長を返す。
    ///
    /// 数える行はランチャーの行の集合そのもの ([`SongIndex::scene_longest`]) — マスター行
    /// (`Song.song_lanes`) を落とすと、そこにしかセルの無い列が「空列」と判定され、
    /// Q13 の「空セルに区切られた塊」が誤って途切れる (`Next` がその列を飛ばす /
    /// その列自身のフォローアクションが一度も発火しない)。同じ id の列が複数あれば先頭だけが埋まる。
    fn fill_scene_occupancy(&mut self, song: SongRef<'_>) -> usize {
        let n = song.scenes.len().min(MAX_SCENES);
        for (i, (slot, scene)) in self.occupied[..n].iter_mut().zip(&song.scenes).enumerate() {
            *slot = song.index.scene_pos(scene.id) == Some(i) && song.index.scene_longest(scene.id).is_some();
        }
        n
    }
}

/// その列で最も長いセルの長さ (拍、セルが無ければ 0)。
///
/// 列そのものは長さを持たないので、Linked の列のフォローアクションは鳴っている
/// 中身から 1 周を導く。`launch_scene` が発火時に数えるのと**同じ規則**を
/// 再生開始 (reseed) でも使うために切り出してある。
pub(super) fn scene_longest(song: SongRef<'_>, scene_id: u32) -> f64 {
    song.index.scene_longest(scene_id).unwrap_or(0.0)
}

/// 連鎖の拍を数える単位 (1 拍 = 960)。どれも割り切れる間隔だけを扱い、割り切れなければ鳴る方に倒す。
const TICKS_PER_BEAT: f64 = 960.0;
/// 扱う間隔の上限 (刻み)。列の数だけ足しても `i64` に収まる。
const MAX_SPAN_TICKS: f64 = (1_u64 << 40) as f64;

fn to_ticks(beats: f64) -> Option<i64> {
    let ticks = beats * TICKS_PER_BEAT;
    let whole = ticks.round();
    #[allow(clippy::cast_possible_truncation)]
    ((ticks - whole).abs() < 1e-6 && (1.0..MAX_SPAN_TICKS).contains(&whole)).then_some(whole as i64)
}

#[allow(clippy::cast_precision_loss)]
fn to_beats(ticks: i64) -> f64 {
    ticks as f64 / TICKS_PER_BEAT
}

fn gcd(mut a: i64, mut b: i64) -> i64 {
    while b != 0 {
        (a, b) = (b, a % b);
    }
    a.abs()
}

/// 列のフォローアクションの行き先をたどる作業領域 (容量 [`MAX_SCENES`]、確保は作るときだけ)。
#[derive(Debug)]
pub(super) struct SceneWalk {
    /// たどった列。
    order: Vec<usize>,
    /// 列 → 最初に移った拍 (次の発火からの刻み)。
    arrived: Vec<Option<i64>>,
    /// 出発した列へ戻ってきうるか。
    returns: bool,
}

impl SceneWalk {
    pub(super) fn new() -> Self {
        Self { order: Vec::with_capacity(MAX_SCENES), arrived: vec![None; MAX_SCENES], returns: false }
    }

    /// いま居る列 `from` (その最長のセルの長さ) の次の発火から、移りうる列を全部たどる。戻り値は、同じ列へ移る拍の間隔の最大公約数
    /// (輪が無ければ 0)。`None` = 鳴らないとは言い切れない行き先がある。
    fn follow_chain(&mut self, song: SongRef<'_>, occupied: &[bool], (from, longest): (usize, f64)) -> Option<i64> {
        self.order.clear();
        self.arrived.fill(None);
        self.returns = false;
        self.order.push(from);
        let mut period = 0;
        let mut next = 0;
        while let Some(&at) = self.order.get(next) {
            next += 1;
            let Some(scene) = song.scenes.get(at) else { continue };
            let longest = if next == 1 { longest } else { scene_longest(song, scene.id) };
            let Some(span) = follow::span_beats(&scene.follow, longest) else { continue };
            let span = to_ticks(span)?;
            // いま居る列は、1 周期前に移ってきたとみなす。
            let fires = *self.arrived[at].get_or_insert(-span) + span;
            for reach in follow::reaches(&scene.follow, occupied, at, |id| song.index.scene_pos(id)) {
                let to = match reach {
                    Reach::OneOfGroup => return None,
                    Reach::Outcome(FollowOutcome::Stop) => continue,
                    Reach::Outcome(FollowOutcome::Keep) => at,
                    Reach::Outcome(FollowOutcome::Go(to)) => {
                        self.returns |= to == from;
                        to
                    }
                };
                // 上限 ([`MAX_SCENES`]) の先の列は中を見ていない。
                match *self.arrived.get(to).filter(|_| to < occupied.len())? {
                    Some(before) => period = gcd(period, fires - before),
                    None => {
                        self.arrived[to] = Some(fires);
                        self.order.push(to);
                    }
                }
            }
        }
        Some(period)
    }

    /// この先移りうる列と、そこへ移る拍。
    fn reached(&self) -> impl Iterator<Item = (usize, i64)> {
        self.order.iter().skip(usize::from(!self.returns)).filter_map(|&at| Some((at, self.arrived[at]?)))
    }
}

/// 列 `at` のフォローアクションが、列を動かさずに終わりうるか。
fn may_keep(song: SongRef<'_>, occupied: &[bool], at: usize) -> bool {
    let keep = Reach::Outcome(FollowOutcome::Keep);
    song.scenes.get(at).is_none_or(|s| follow::reaches(&s.follow, occupied, at, |id| song.index.scene_pos(id)).any(|r| r == keep))
}

/// セルのある列 `at` へ、拍 `beat` とそこから `period` (刻み) の倍数だけ離れた拍に移るとき、次の列へ移る前に鳴り出すセルがあるか。
fn cells_sound(song: SongRef<'_>, occupied: &[bool], at: usize, beat: f64, period: i64) -> bool {
    let Some(scene) = song.scenes.get(at) else { return true };
    let Some(cells) = song.index.scene_cells(scene.id) else { return false };
    let Some(span) = follow::span_beats(&scene.follow, cells.longest) else { return true };
    if cells.ungridded || may_keep(song, occupied, at) {
        return true;
    }
    cells.grids.iter().any(|&grid| {
        let Some(grid) = to_ticks(grid) else { return true };
        let grid = to_beats(gcd(grid, period));
        let from = beat.rem_euclid(grid);
        quantize::next_boundary(from, grid) - from < span - 1e-6
    })
}
