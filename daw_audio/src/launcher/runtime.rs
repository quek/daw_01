//! ランチャーの走行状態 — 予約 (量子化待ち) / フォローアクション / 行ごとの
//! 供給元の解決 (`docs/plan_rmd_87_clip_launcher.md` §2.2 / §2.3)。
//!
//! **`Song` には何も書き戻さない** (§1.4)。ユーザーが撃った状態
//! ([`RowPlayback`]) は GUI が `Song` に持ち、engine はそれを「再生の起点」として
//! 読むだけ。フォローアクションで移った先は走行状態にしか残らないので、
//! 停止 → 再生も書き出しも必ず同じ起点から始まる = 何度書き出しても同じ音になる。
//!
//! RT 規約: すべて事前確保。`update` の中で確保・ロック・I/O・`format!` を行わない。

use common::model::{FollowAction, FollowActionKind, LaunchMode, LaunchQuantize, RowPlayback, Song};
use common::protocol::{ArrangerReturn, RowRecording};
use common::song_index::SongIndex;

use super::follow::{self, FollowOutcome, Reach};
use super::quantize;
use super::{RowKey, RowPhase, RowSourceTable, RowTimeSource, is_positive, row_capacity};

// 列 (シーン) のフォローアクション: 走行状態 `SceneRun` と張り / 張り直し / 発火。
// 行のそれ (`RowRuntime` / `arm_timers` / `apply_follow`) と対の、独立した寿命。
mod scene_follow;
use scene_follow::{SceneRun, SceneWalk, scene_longest};

// 行のセル列 / 発火判断用のセル (`RowCells` / `CellRef`)。
mod cells;
pub use cells::{CellRef, RowCells};

// 行の器の成長便 (`LauncherGrowth` / `install_growth`)。
mod growth;
pub use growth::LauncherGrowth;

// 行の走行状態の表示 (live の publish と、画面ごとの書き出しの記録)。
mod shown;
pub use shown::LauncherBlock;

// 鍵 → 行 (`row_of`) と、走行状態の行との突き合わせ (`sync_rows`)。
mod rows;
use rows::row_of;

/// この buffer の `Song` と、同じ snapshot の索引 ([`SongIndex`])。`Song` としてそのまま読める。
#[derive(Clone, Copy)]
struct SongRef<'a> {
    song: &'a Song,
    index: &'a SongIndex,
}

impl std::ops::Deref for SongRef<'_> {
    type Target = Song;

    fn deref(&self) -> &Song {
        self.song
    }
}

/// グループ判定 ([`common::model::launch_group`]) の作業領域の大きさ =
/// フォローアクションが見る列数の上限。これを超える列にあるセルは
/// 「グループの外」として扱う (鳴らないわけではない)。
const MAX_SCENES: usize = 512;

/// 1 buffer に届くローンチ操作の上限。グループを撃つ 1 つの操作は子孫のトラックの数だけ届く。溢れたら捨てる
/// (RT で再確保しない)。
const INBOX_CAP: usize = 1024;

/// 列のフォローアクションの seed に混ぜる定数 (行の seed と衝突させないため)。
const SCENE_SEED_SALT: u64 = 0x5CE7_E5EE_D0F0_1234;

/// GUI から届いたローンチ操作 (`AudioCommand` の launcher 系を audio thread 用に
/// 落としたもの)。`Copy` で確保を伴わない。
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LaunchRequest {
    /// セルの押下 / 離し。モードの解釈は engine 側 ([`LaunchMode`])。
    Cell { key: RowKey, clip_id: u32, pressed: bool, immediate: bool },
    /// セルを **セル内の拍 `phase_beats` から** 鳴らす (ピアノロールの `f`)。
    /// [`LaunchMode`] を見ない — Toggle の停止 / Gate の握りは起きない。
    CellFrom { key: RowKey, clip_id: u32, phase_beats: f64 },
    /// セルを鳴らしている全行を、それぞれのセル内の拍 `phase_beats` へ揃える。
    /// 停止中 / アレンジ主導の行は触らない。
    RephaseRunning { phase_beats: f64 },
    /// 列をまとめて撃つ。その列にセルを持たない行は停止する (Q11)。
    Scene { scene_id: u32, pressed: bool, immediate: bool },
    /// 1 行を止める (アレンジへは戻さない)。 `immediate` = グローバル量子化を待たず
    /// **この buffer で**止める (r.md #126: 停止ボタンの Alt+click)。
    StopRow { key: RowKey, immediate: bool },
    StopAll { immediate: bool },
    /// 1 行の主導権をアレンジへ返す。
    RowToArranger { key: RowKey, when: ArrangerReturn },
    /// トラックの行をアレンジへ録るか。録音が始まるまで 1 行に 1 つだけ預かる ([`LauncherRuntime::push_request`])。
    Recording { key: RowKey, recording: RowRecording },
    AllToArranger,
}

/// 予約の中身。行ごとに高々 1 件で、新しい発火が前の予約を置き換える。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Queued {
    target: QueueTarget,
    /// 発火する song 拍 (量子化するかは予約を置く側が決める)。
    at_beat: f64,
    /// 前のセルの位相を引き継ぐ (Legato)。
    legato: bool,
    /// [`LaunchMode::Repeat`] の自動再予約。離したときに取り消す対象。
    from_repeat: bool,
    /// セルのどの拍から鳴らすか (セルの `start_beat` からの拍、`0` = 頭)。
    /// [`LaunchRequest::CellFrom`] / [`LaunchRequest::RephaseRunning`] だけが `0` 以外を置く。
    start_phase: f64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum QueueTarget {
    Cell(u32),
    Stop,
    Arranger,
}

/// 1 行ぶんの走行状態。
#[derive(Debug, Clone)]
struct RowRuntime {
    key: RowKey,
    phase: RowPhase,
    queued: Option<Queued>,
    /// フォローアクションを解決する**対象のセル** (`0` = 予定なし)。
    ///
    /// `phase` とは **別の寿命**。ワンショットが終端で無音になっても、その
    /// セルのフォローアクション (Unlinked の時間 / 倍率 2 以上) はまだ効くので、
    /// 「鳴っている / いない」と「フォローの予定」を 1 つの値で表さない。
    follow_clip_id: u32,
    /// 次にフォローアクションを解決する song 拍 (`INFINITY` = 予定なし)。
    follow_at: f64,
    /// `follow_at` を導いたときのセルの設定。`Song` 側で変わったら ([`LauncherRuntime::resync_cells`])
    /// 走行中でも張り直す — 鳴っているセルにインスペクタで「次のセル」を付けても、
    /// 撃ち直すまで一度も発火しなかった。
    armed_follow: FollowAction,
    /// ワンショットが終わる song 拍 (`INFINITY` = ループする / 鳴っていない)。
    end_at: f64,
    /// [`LaunchMode::Gate`] / [`LaunchMode::Repeat`] で押されているセル (0 = なし)。
    held_clip_id: u32,
    /// [`LaunchMode::Repeat`] で押しっぱなし。
    repeating: bool,
    /// いまアレンジへ録っている ([`LauncherRuntime::hold_recorded_rows`])。人の操作では動くが、フォローアクションでは動かない。
    recorded: bool,
    /// **直近の `Song` snapshot でこの行に書かれていた主導権。**
    ///
    /// `Song` 側の値が変わったこと ([`LauncherRuntime::sync_saved_rows`]) を
    /// 検出するためだけに持つ。走行位置ではないので `phase` とは別物 —
    /// フォローアクションで移った先は `phase` にしか出ない (§1.4)。
    seeded: RowPlayback,
}

impl RowRuntime {
    fn new(key: RowKey) -> Self {
        Self {
            key,
            phase: RowPhase::Arranger,
            queued: None,
            follow_clip_id: 0,
            follow_at: f64::INFINITY,
            armed_follow: FollowAction::default(),
            end_at: f64::INFINITY,
            held_clip_id: 0,
            repeating: false,
            recorded: false,
            // 新しく現れた行は「アレンジだった」ところから差分を取る (= `Song` が
            // ランチャー主導なら、その行は現れた瞬間に撃ち直される)。
            seeded: RowPlayback::Arranger,
        }
    }
}

/// **「この発火は何拍で起きるか」の解き方。** ユーザー操作と、フォローアクションの
/// 連鎖で規則が違う (計画書 §2.3) ので、分岐をここ 1 か所に閉じる。
#[derive(Debug, Clone, Copy)]
enum FireAt {
    /// ユーザーが押した — グローバル量子化 (とセル自身の量子化) に従う。
    User { start_beat: f64, global_q: LaunchQuantize, playing: bool },
    /// フォローアクションの連鎖 — グローバル量子化を**迂回**し、`fire` 以降で
    /// セル自身の量子化にだけ従う。
    Chain { fire: f64 },
    /// r.md #126: ユーザーが Alt+click で押した — **グローバルもセルの量子化も待たず**
    /// この buffer の先頭で起きる。
    Immediate { start_beat: f64, playing: bool },
}

impl FireAt {
    /// 量子化 `cell_q` のセルが実際に鳴り出す song 拍。
    ///
    /// **停止中に撃っても規則は同じ** — GUI は発火と同時に Play (ホームへ頭出し) を送り、
    /// engine は buffer 頭で transport 要求を消費してから発火拍を解くので、拍は必ず
    /// 進み出す。ホームが小節頭ならその場で鳴り、途中なら次の小節頭まで待つ
    /// (アレンジの再生と同じ格子に乗る。Live / Bitwig も同じ)。以前は停止中だけ
    /// 量子化を素通しして止まっていた位置から鳴らしていたため、そのセルの小節頭だけ
    /// 曲の小節線から外れ、後から撃ったセルと揃わなかった。`playing` は Toggle の
    /// 「鳴っているセルをもう一度押した」判定 ([`Self::is_playing`]) だけが読む。
    fn beat(self, cell_q: LaunchQuantize, time_sig: (u8, u8)) -> f64 {
        match self {
            Self::Immediate { start_beat, .. } => start_beat,
            Self::User { start_beat, global_q, .. } => {
                match quantize::resolve(cell_q, global_q, time_sig) {
                    Some(q) => quantize::next_boundary(start_beat, q),
                    None => start_beat,
                }
            }
            // **基準は buffer 先頭ではなく「予定された拍」。** buffer 先頭へ丸めると
            // 遷移位置が device buffer size 依存になり、live と書き出しで食い違う
            // (Q9「今聴こえている通りに書き出す」が成立しない)。
            Self::Chain { fire } => match quantize::resolve(cell_q, LaunchQuantize::Off, time_sig)
            {
                Some(q) => quantize::next_boundary(fire, q),
                None => fire,
            },
        }
    }

    /// 連鎖の起点拍 (`None` = ユーザー操作)。
    fn chain_beat(self) -> Option<f64> {
        match self {
            Self::Chain { fire } => Some(fire),
            Self::User { .. } | Self::Immediate { .. } => None,
        }
    }

    /// この発火の瞬間、transport が走っていたか。
    ///
    /// 走行状態 (`RowPhase::Cell`) は停止で消えない (計画書 §0) ので、`phase` だけ
    /// では「鳴っている」と「停止したまま握っている」が区別できない。Toggle の
    /// 「もう一度押したら止める」はこの区別が要る。連鎖 (フォローアクション) は
    /// 拍が進んでいる間しか起きないので常に `true`。
    fn is_playing(self) -> bool {
        match self {
            Self::User { playing, .. } | Self::Immediate { playing, .. } => playing,
            Self::Chain { .. } => true,
        }
    }
}

/// この buffer の拍の範囲。
#[derive(Debug, Clone, Copy)]
pub struct BufferSpan {
    pub start_beat: f64,
    pub beats_per_frame: f64,
    pub frames: u32,
}

impl BufferSpan {
    #[must_use]
    pub fn new(start_beat: f64, current_bpm: f32, sample_rate: u32, frames: u32) -> Self {
        let bpf = if sample_rate > 0 && current_bpm > 0.0 {
            f64::from(current_bpm) / (60.0 * f64::from(sample_rate))
        } else {
            0.0
        };
        Self { start_beat, beats_per_frame: bpf, frames }
    }

    #[must_use]
    pub fn end_beat(self) -> f64 {
        self.start_beat + f64::from(self.frames) * self.beats_per_frame
    }

    /// song 拍 → その拍以降で最初の buffer 内 frame (`[0, frames]` にクランプ)。アレンジの音やノートと同じ丸め
    /// ([`common::timing::boundary_frame`])。切り捨てると発火拍の手前の frame になり、そこから撃った行はその buffer の
    /// 残りが全部無音になる ([`RowPhase::effective_beat`])。
    #[must_use]
    fn frame_of(self, beat: f64) -> u32 {
        if !is_positive(self.beats_per_frame) {
            return 0;
        }
        let f = common::timing::boundary_frame(beat - self.start_beat, 1.0 / self.beats_per_frame);
        if !f.is_finite() || f <= 0.0 {
            return 0;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let f = f as u64;
        u32::try_from(f).unwrap_or(self.frames).min(self.frames)
    }
}

/// ランチャーの走行状態一式。`LocalState` (live) と `export.rs` (書き出し) が
/// **同じ型**を持つ — 片方だけ挙動が違うと Q9 の「聴こえた通りに書き出す」が壊れる。
/// 例外は r.md #161 のフォローアクションの全体 off だけ (聴き方の都合で、書き出しには焼き込まない。
/// [`Self::set_follow_enabled`])。
#[derive(Debug)]
pub struct LauncherRuntime {
    rows: Vec<RowRuntime>,
    inbox: Vec<LaunchRequest>,
    table: RowSourceTable,
    /// [`common::model::launch_group`] へ渡す作業領域 (事前確保)。
    occupied: Vec<bool>,
    /// 列のフォローアクションをたどるときの作業領域。
    scene_walk: SceneWalk,
    scene: SceneRun,
    /// 直近の `Song` snapshot の `last_launched_scene_id`。行の
    /// [`RowRuntime::seeded`] と同じ役割 (列版の差分検出)。
    seeded_scene: u32,
    last_project_id: u64,
    /// 次の `update` で `Song` の [`RowPlayback`] から撃ち直す。
    reseed: bool,
    /// 起点 (reseed) から後にトランスポートが**跳んだ量の累計** (拍)。
    ///
    /// フォローアクションの乱数は `song 拍 - これ` (= 跳びを除いた、起点からの走行拍) で引く
    /// ([`Self::draw_beat`])。song 拍そのもので引くと、ループで巻き戻るたびに同じ拍で発火して
    /// **毎周同じ目が出る** (r.md #155: `Any` が自分を引いたセル / 列は二度と動かない)。
    /// 書き出しは跳ばないので常に 0 = 「同じ起点から同じ遷移列」(Q9) は変わらない。
    jumped_beats: f64,
    /// いまアレンジへ録っているトラック (id の昇順。[`Self::hold_recorded_rows`])。行の走行状態は、トラックを無効にすると行ごと
    /// 消えるので、行とは別に持つ。
    recorded_tracks: Vec<u32>,
    /// [`Self::has_cells`]。
    has_cells: bool,
    /// r.md #161: クリップと列のフォローアクションを発火させるか ([`Self::set_follow_enabled`])。
    follow_enabled: bool,
}

impl Default for LauncherRuntime {
    fn default() -> Self {
        Self::new()
    }
}

impl LauncherRuntime {
    /// 器は空。実際の器は song と同じ便で届く ([`Self::install_growth`])。
    #[must_use]
    pub fn new() -> Self {
        Self::with_growth(LauncherGrowth::default())
    }

    /// `song` の行を全部持てる器で作る (書き出しの走査スレッド = off-RT 用)。
    #[must_use]
    pub fn for_song(song: &Song) -> Self {
        Self::with_growth(LauncherGrowth::for_song(song))
    }

    fn with_growth(growth: LauncherGrowth) -> Self {
        Self {
            rows: growth.rows,
            recorded_tracks: growth.recorded_tracks,
            inbox: Vec::with_capacity(INBOX_CAP),
            table: growth.table,
            occupied: vec![false; MAX_SCENES],
            scene_walk: SceneWalk::new(),
            scene: SceneRun::NONE,
            seeded_scene: 0,
            last_project_id: 0,
            reseed: true,
            jumped_beats: 0.0,
            has_cells: false,
            follow_enabled: true,
        }
    }

    /// GUI からの操作を積む。RT から呼ばれる (`pump_commands`) ので、溢れたら捨てる。
    ///
    /// 戻り値 = 先に描いた分は、もう鳴らしてはいけない (始まらなかった録音で返した行を、元へ戻した)。
    pub fn push_request(&mut self, req: LaunchRequest) -> bool {
        match req {
            LaunchRequest::Recording { key, recording: RowRecording::Off } => return self.stop_recording(key),
            LaunchRequest::Recording { key, .. } => self.drop_waiting_recording(key),
            _ => {}
        }
        if self.inbox.len() < self.inbox.capacity() {
            self.inbox.push(req);
        }
        false
    }

    /// 次の `update` で `Song` の [`RowPlayback`] から撃ち直す (再生開始 /
    /// プロジェクト切替 / 書き出しの起点)。
    pub fn arm_reseed(&mut self) {
        self.reseed = true;
    }

    /// r.md #161: フォローアクションの全体 on/off (Live の Enable Follow Actions Globally)。
    ///
    /// **聴き方の都合で、`Song` にも走行位置にも入らない。** live の engine だけが毎 buffer 渡し、
    /// 書き出し (`export.rs`) は呼ばない = 既定の on のまま走る (off のまま書き出しても同じ音。Q9)。
    ///
    /// off の間、発火の時計 (`follow_at` / `scene.at`) は止めずに **同じ格子の次の周期へ送り続ける**
    /// ([`Self::apply_follow`] / [`Self::tick_scene_follow`])。鳴っているセルの位相には触らないので
    /// そのまま回り続け (ループしないセルは最後まで鳴って止まる)、on に戻した後の最初の境界で 1 回だけ
    /// 発火する (過ぎたぶんをまとめて撃たない。ループしないセルが止まった後の行も、on のときと同じく
    /// 時計は生きているので、その境界で発火する)。off にする前に発火済みの量子化待ちは取り消さない。
    /// 乱数は `f(seed, 発火拍)` の純関数なので、見送った回の抽選を引かなくても後の目は変わらない。
    pub fn set_follow_enabled(&mut self, enabled: bool) {
        self.follow_enabled = enabled;
    }

    /// 直前に解いた行の供給元テーブル。
    #[must_use]
    pub fn rows(&self) -> &RowSourceTable {
        &self.table
    }

    /// 溜まっているローンチ操作を捨てる。**`update` を呼ばずに抜ける buffer**
    /// (書き出し中 / count-in 中) で使う — 溜めたままにすると、抜けた後に
    /// 全部同時に発火し、`INBOX_CAP` を超えた分は無言で消える。
    pub fn clear_requests(&mut self) {
        self.inbox.clear();
    }

    /// count-in のブロック (`update` を呼ばない): 録音の開始を待つものだけを預かり、ほかは [`Self::clear_requests`] と同じく捨てる。
    pub fn hold_through_count_in(&mut self) {
        self.inbox.retain(|r| matches!(r, LaunchRequest::Recording { .. }));
    }

    /// **音を出す行 (トラックの行) を即座に無音へ落とし、予定を全部捨てる。**
    ///
    /// 書き出しの tail 区間 (`playhead >= write_end`) で使う。走査は減衰を測るために
    /// 曲末を越えて 10 秒まで続くが、ループするセルは曲末と無関係に鳴り続けるので、
    /// 黙らせないと **tail-silence 判定が永久に立たず WAV が必ず 10 秒伸びて末尾に
    /// ループがそのまま入る**。sink 側で `write_end` を切ると減衰まで消えるので、
    /// 「鳴らすのをやめる」側で解く (= 停止したときに live で起きることと同じ)。
    ///
    /// `queue_all(Stop)` ではなくここで直接畳むのは、予約はグローバル量子化の
    /// 境界まで待つ = tail の途中まで鳴り続けてしまうため。
    ///
    /// オートメーションの行は走らせたままにする: 音を出さないので減衰の判定を妨げず、落とすと値がレーンの既定値 (つまみの
    /// 値) へ跳んで、減衰だけが別の音量や別の深さになる。
    pub fn silence_tracks(&mut self) {
        self.inbox.clear();
        self.disarm_scene();
        for row in self.rows.iter_mut().filter(|r| r.key.lane_id == 0) {
            row.phase = RowPhase::Silent;
            row.queued = None;
            row.follow_clip_id = 0;
            row.follow_at = f64::INFINITY;
            row.end_at = f64::INFINITY;
            row.held_clip_id = 0;
            row.repeating = false;
        }
    }

    /// トランスポートが**跳んだ** (ループ端の巻き戻し / seek / 曲頭出し) ときに、
    /// 走行状態の絶対拍を同じ量だけ平行移動する。
    ///
    /// ランチャーの `launch_beat` / 予約 / フォローアクションの発火拍は
    /// **song-absolute 拍**なので、playhead だけが跳ぶと位相が壊れる:
    /// - `launch_beat` が跳び先より後ろになると `effective_beat` が `None` を返し、
    ///   その行は**ループ 1 周ぶん丸ごと無音**になる
    /// - 予約の発火拍やフォローアクションの発火拍を跳び越すと、**二度と発火しない**
    ///
    /// 位相を保ったまま新しい時間軸へ載せ直すので、ループを跨いでもセルは
    /// 途切れずに続く (Live / Bitwig と同じ)。**wrap と seek は必ずここを通す**
    /// (`queue_notes_off` と同じ「1 本にまとめる」流儀)。
    ///
    /// RT 安全: 事前確保済みの `Vec` を走査して加算するだけ。
    pub fn on_transport_jump(&mut self, delta_beats: f64) {
        if !delta_beats.is_finite() || delta_beats == 0.0 {
            return;
        }
        self.jumped_beats += delta_beats;
        let shift = |v: &mut f64| {
            if v.is_finite() {
                *v += delta_beats;
            }
        };
        for row in &mut self.rows {
            if let RowPhase::Cell { launch_beat, .. } = &mut row.phase {
                shift(launch_beat);
            }
            if let Some(q) = &mut row.queued {
                shift(&mut q.at_beat);
            }
            shift(&mut row.follow_at);
            shift(&mut row.end_at);
        }
        shift(&mut self.scene.at);
        shift(&mut self.scene.base);
    }

    /// セルが鳴っているか、この先セルが鳴り出す予定があるか。
    ///
    /// **曲末オートストップの抑止**に使う (`reached_transport_end`)。セルは
    /// アレンジの曲末と無関係に回るので、ここが `true` の間は「曲が終わった」を
    /// 停止の理由にしない。停止 (`Silent`) やアレンジ主導の行、止める予約 / アレンジへ返す予約は数えない。
    ///
    /// 予定も数えるのは、鳴っている行の無い間があるから: 再生の始まりでは、どのセルも量子化の境目への予約
    /// (`seed_row`)。ワンショットが鳴り終わってからフォローアクションが次のセルを鳴らすまでも、鳴っている行は無い。
    /// 行き先にセルの無いフォロー (空の列どうしを回るだけ、など) は数えない — 数えると無音のまま止まらない。
    ///
    /// RT 安全: 確保無し。行き先を調べるのは、鳴っている行も予約も無いときだけ。
    #[must_use]
    pub fn any_cell_playing_or_due(&mut self, song: &Song, index: &SongIndex) -> bool {
        let song = SongRef { song, index };
        let playing = |r: &RowRuntime| matches!(r.phase, RowPhase::Cell { .. });
        self.rows.iter().any(playing)
            || self.reserved_cell_survives(song)
            || (self.follow_enabled && (self.scene_follow_starts_cell(song) || self.row_follow_starts_cell(song)))
    }

    /// ワンショットが鳴り終わった行のフォローアクションが、この先セルを鳴らしうるか。
    fn row_follow_starts_cell(&mut self, song: SongRef<'_>) -> bool {
        let Self { rows, occupied, .. } = self;
        rows.iter().filter(|r| r.follow_at.is_finite()).any(|r| {
            let Some((cells, _)) = row_of(song, r.key) else { return false };
            let Some(cell) = cells.find_by_clip(r.follow_clip_id) else { return false };
            let n = fill_row_occupancy(occupied, &song, &cells);
            let from = song.index.scene_pos(cell.scene_id).unwrap_or(0);
            follow::reaches(&cell.follow, &occupied[..n], from, |id| song.index.scene_pos(id)).any(|reach| match reach {
                Reach::OneOfGroup => true,
                Reach::Outcome(FollowOutcome::Go(to)) => occupied[..n].get(to) != Some(&false),
                Reach::Outcome(_) => false,
            })
        })
    }

    /// フォローアクションの乱数を引く拍 = song 拍 `fire` から跳びを除いた走行拍
    /// ([`Self::jumped_beats`])。行と列の抽選はどちらも必ずここを通す。
    fn draw_beat(&self, fire: f64) -> f64 {
        fire - self.jumped_beats
    }

    /// この buffer の行の供給元を解く。返り値はそのまま dispatch へ渡す。`index` は `song` と同じ snapshot の索引。
    ///
    /// RT 安全: 事前確保した `Vec` の容量内の操作と、行数に比例する走査 / 索引の二分探索のみ。
    pub fn update(
        &mut self,
        song: &Song,
        index: &SongIndex,
        span: BufferSpan,
        global_q: LaunchQuantize,
        playing: bool,
    ) -> &RowSourceTable {
        let song = SongRef { song, index };
        if song.project_id != self.last_project_id {
            // プロジェクトが変わると track_id / clip.id は 1 から採り直されるので、
            // 走行状態は全部無効 (`install_bundle` の reset と同じ理由)。
            self.rows.clear();
            self.inbox.clear();
            self.disarm_scene();
            self.seeded_scene = 0;
            self.last_project_id = song.project_id;
            self.reseed = true;
        }
        self.sync_rows(index);
        self.resync_cells(song, span.start_beat);
        if self.reseed {
            self.seed_from_song(song, span.start_beat, global_q);
            self.reseed = false;
        }
        // ユーザー操作 (`inbox`) を先に予約へ畳み、**その後で** `Song` 側の主導権が変わった行を
        // 撃ち直す (undo / redo / 保存版へ戻す / recovery)。順序が要点:
        // - `resync_cells` の後 — セルの差し替え / 消失を先に畳んでおかないと、`Song` と
        //   `phase` の食い違いが「変わった」に見えて毎 buffer 撃ち直す
        // - `drain_inbox` の後 — GUI は `LaunchScene` / `LaunchCell` を撃った直後に `Song`
        //   (`LoadSong`) を書くので、compile が 1 buffer に収まると **操作とその反響が同じ
        //   `update` に届く**。反響を先に見ると `sync_saved_rows` の「予約が生きている行は
        //   撃ち直さない」契約が成立せず、量子化を待たずに即 seed → 境界でもう一度頭出し
        //   (= 撃つたびに先頭 ~半小節が 2 回鳴る)。先に予約を作ってから反響を比べれば、
        //   同じ buffer に届いたユーザー操作は差分より新しいので必ず勝つ。
        self.drain_inbox(song, span, global_q, playing);
        self.sync_saved_rows(song, span.start_beat, global_q);
        self.resync_scene_follow(song, span.start_beat);
        self.tick_scene_follow(song, span);
        self.build_table(song, span, global_q);
        &self.table
    }

    /// 直近の `update` の曲にセルが 1 つでもあるか (= いつ撃たれてもおかしくない)。
    #[must_use]
    pub fn has_cells(&self) -> bool {
        self.has_cells
    }

    /// 起点から後にトランスポートが跳んだ量の累計 (拍)。
    #[must_use]
    pub fn jumped_beats(&self) -> f64 {
        self.jumped_beats
    }

    // ---- 内部 ---------------------------------------------------------------

    /// 鳴っているセルを **`Song` の現在値へ合わせ直す** (毎 buffer)。
    ///
    /// 走行状態が持つのは位相の原点 (`launch_beat`) だけで、セルの長さ /
    /// ループ有無 / 拍原点の SSoT は `Song`。撃った瞬間の値を持ち回ると、
    /// インスペクタで「ローンチ」の長さやループを変えた瞬間から **GUI の進捗バーと
    /// 音の周期が食い違う** (GUI は毎フレーム `Song` から解き直している)。
    ///
    /// 同じ場所で 2 つの事故も始末する:
    /// - **id ごと置き換わったセル** — GUI がセルの上へ別のクリップを落とすと、その
    ///   列のセルは新しい id で作り直され (`Track::put_session_clip`)、`Song` 側の
    ///   主導権も新 id へ移る。位相を保ったまま乗り換えるので無音を挟まない。
    /// - **消えたセル** — 指したまま走ると MIDI もオーディオも全部 skip されて
    ///   **無音のまま PLAYING を publish し続ける** (どのセルも光らず進捗も出ない)。
    ///
    /// RT 安全: 線形走査のみ (確保・ロック・I/O なし)。
    fn resync_cells(&mut self, song: SongRef<'_>, now: f64) {
        self.for_each_row(song, |row, cells, saved| {
            let RowPhase::Cell { clip_id, launch_beat, .. } = row.phase else {
                return;
            };
            if let Some(cell) = cells.find_by_clip(clip_id) {
                let want = cell.phase_at(launch_beat, None);
                if want != row.phase {
                    // **`end_at` だけ張り直す。** 長さの変更で `follow_at` は触らない —
                    // `launch_beat` 起点で張り直すと過去の拍になり、フォローアクションが
                    // その場で暴発する。周期の変更は次の発火から効けば足りる。
                    row.phase = want;
                    row.end_at = one_shot_end(want);
                }
                // **フォローアクションの設定** が変わったときだけは張り直す (SSoT は `Song`)。
                // 鳴っているセルに後から「次のセル」を付けるのは普通の操作で、撃ち直すまで
                // 効かないのは「効かない」に見える。暴発は `next_due_beat` が `now` 以降の
                // 周目へ進めることで防ぐ。
                if cell.follow != row.armed_follow {
                    rearm_follow(row, &cell, now);
                }
                return;
            }
            if let RowPlayback::Launcher { clip_id: want } = saved
                && let Some(cell) = cells.find_by_clip(want)
            {
                row.phase = cell.phase_at(launch_beat, None);
                // 差し替え前のセルを指したままの bookkeeping も直す。
                // `held_clip_id` が古いままだと `Gate` のセルが「離しても止まらない」、
                // 予約が古いままだと消えた id へ飛ぼうとして無音になる。
                if row.held_clip_id == clip_id {
                    row.held_clip_id = want;
                }
                if let Some(q) = &mut row.queued
                    && q.target == QueueTarget::Cell(clip_id)
                {
                    q.target = QueueTarget::Cell(want);
                }
                arm_timers(row, &cells);
                return;
            }
            // 本当に消えた。停止 (`Silent`) へ落とし、その行の予定も全部捨てる。
            row.phase = RowPhase::Silent;
            row.queued = None;
            row.held_clip_id = 0;
            row.repeating = false;
            arm_timers(row, &cells);
        });
    }

    /// `Song` の [`RowPlayback`] から撃ち直す。**セルが引けない行は無音**に落とす —
    /// `Arranger` へ戻すと「ランチャーに渡した行」のアレンジのクリップが黙って
    /// 鳴り出す (`Song::normalize_session` と同じ規則)。
    fn seed_from_song(&mut self, song: SongRef<'_>, now: f64, global_q: LaunchQuantize) {
        // **行と列を同じ 1 か所で起点へ戻す。** 列の走行位置は `Song` に無い
        // (§1.4) ので、前の再生で armed だった `scene.at` を残すと「どこで
        // 停止したか」で次のシーンへ移る拍が変わる = 同じ起点から始まらない。
        self.disarm_scene();
        // 乱数の時計も起点へ戻す (同じ位置から再生し直せば同じ遷移列 = 書き出しと一致)。
        self.jumped_beats = 0.0;
        let scene_id = song.last_launched_scene_id;
        // 列の連鎖の起点 = その列のセルが**最初に鳴り出す拍** (`launch_scene` の
        // `first` と同じ規則。`now` にすると、小節の途中から再生したとき連鎖だけ
        // 量子化待ちのぶん早く回る)。
        let mut first = f64::INFINITY;
        let time_sig = song.time_sig;
        // 走行状態の行は `sync_rows` が `Song` の行に揃えた後なので、全行が `Song` に居る。
        self.for_each_row(song, |row, cells, saved| {
            if let Some((at, scene)) = seed_row(row, &cells, saved, now, global_q, time_sig)
                && scene == scene_id
            {
                first = first.min(at);
            }
        });
        // 列の連鎖の起点は `Song.last_launched_scene_id` (= ユーザーが最後に撃った列)。
        // **行の起点 (`RowPlayback`) と対**で、これを読まないと停止 → 再生や
        // 書き出しでシーンのフォローアクションが一度も動かない (§1.4 / Q9)。
        // 遷移先は決して読まない — 書く側 (GUI) が書かないので、ここも「撃った列」
        // としてしか解釈しない。
        self.seeded_scene = scene_id;
        if scene_id != 0 {
            let longest = scene_longest(song, scene_id);
            self.arm_scene_follow(song, scene_id, first, longest, now);
        }
    }

    /// **`Song` 側の主導権が変わった行だけを撃ち直す** (計画書 §1.4 の裏返し)。
    ///
    /// `Song.launcher` は「ユーザーが最後に撃った起点」の SSoT で、GUI が
    /// undo / redo / 保存版へ戻す / recovery でそれを丸ごと差し替える。プロジェクト
    /// 切替 (`project_id`) と再生の立ち上がり ([`Self::arm_reseed`]) しか見ていないと、
    /// これらは **engine に一度も届かない** (音だけ差し替え前のまま鳴り続ける)。
    ///
    /// 行単位なのが要点 — 全行を撃ち直すと「鳴っている行を触らない編集」でも
    /// 全部の位相が飛ぶ。
    ///
    /// # 順序契約 (GUI との約束)
    ///
    /// GUI は発火の瞬間に `LaunchCell` / `StopRow` / `SwitchRowToArranger` を **先に**
    /// 撃ち、`LoadSong` はその直後に届く。したがって「たった今の操作の反響」を
    /// 撃ち直しと取り違えないよう、次の 2 つは値だけ取り込んで撃ち直さない:
    ///
    /// 1. **予約が生きている行** — その予約こそが `Song` の新しい値を作った操作。
    /// 2. **現在の供給元が既に新しい値を実現している行** — 予約が発火し終えてから
    ///    `LoadSong` が届いた場合 (off-thread compile の分だけ必ず遅れる)。
    ///    ここを見ないと、撃った直後に毎回 1 回位相が飛ぶ。
    ///
    /// RT 安全: 線形走査のみ (確保・ロック・I/O なし)。
    fn sync_saved_rows(&mut self, song: SongRef<'_>, now: f64, global_q: LaunchQuantize) {
        let time_sig = song.time_sig;
        self.for_each_row(song, |row, cells, saved| {
            if row.seeded == saved {
                return;
            }
            row.seeded = saved;
            if row.queued.is_some() || realizes(row.phase, saved) {
                return;
            }
            seed_row(row, &cells, saved, now, global_q, time_sig);
        });
        // 列の連鎖の起点も同じ規則で追う (行と対の SSoT)。既にその列を走らせて
        // いるなら「反響」なので張り直さない。
        if song.last_launched_scene_id == self.seeded_scene {
            return;
        }
        self.seeded_scene = song.last_launched_scene_id;
        if self.scene.scene_id == song.last_launched_scene_id {
            return;
        }
        match song.last_launched_scene_id {
            0 => self.disarm_scene(),
            id => {
                let longest = scene_longest(song, id);
                self.arm_scene_follow(song, id, now, longest, now);
            }
        }
    }

    /// 積まれた操作を予約に落とす。
    fn drain_inbox(
        &mut self,
        song: SongRef<'_>,
        span: BufferSpan,
        global_q: LaunchQuantize,
        playing: bool,
    ) {
        // RT で `Vec` を確保しないよう、index で舐めてから 1 回だけ `clear`。
        for i in 0..self.inbox.len() {
            let req = self.inbox[i];
            self.apply_request(song, span, global_q, playing, req);
        }
        self.inbox.clear();
    }

    fn apply_request(
        &mut self,
        song: SongRef<'_>,
        span: BufferSpan,
        global_q: LaunchQuantize,
        playing: bool,
        req: LaunchRequest,
    ) {
        let at = FireAt::User { start_beat: span.start_beat, global_q, playing };
        // 量子化抜き (= この buffer の先頭)。
        let now_at = at.beat(LaunchQuantize::Off, song.time_sig);
        // 行を止める / アレンジへ返す予約の拍。**停止中は量子化を待たない** (r.md #148) — 拍が進まないので
        // 境界に置いた予約は再生を始めるまで発火せず、ボタンを押しても表示 (engine の走行状態) が
        // 変わらなかった。鳴らし始める操作 (セル / シーン) と違って transport を動かさないので、
        // 境界まで待つ理由が無い (Live も停止中の「アレンジへ戻す」はその場で効く)。
        let release_at = if playing { at.beat(LaunchQuantize::Global, song.time_sig) } else { now_at };
        match req {
            LaunchRequest::Cell { key, clip_id, pressed, immediate } => {
                let fire = if immediate {
                    FireAt::Immediate { start_beat: span.start_beat, playing }
                } else {
                    at
                };
                self.press_cell(song, fire, key, clip_id, pressed);
            }
            // 「カーソルの拍から」は **量子化を待たない** ([`Self::launch_cell_from`])。
            LaunchRequest::CellFrom { key, clip_id, phase_beats } => {
                self.launch_cell_from(song, now_at, key, clip_id, phase_beats);
            }
            LaunchRequest::RephaseRunning { phase_beats } => {
                self.rephase_running(now_at, phase_beats);
            }
            LaunchRequest::Scene { scene_id, pressed, immediate } => {
                let fire = if immediate {
                    FireAt::Immediate { start_beat: span.start_beat, playing }
                } else {
                    at
                };
                if pressed {
                    self.launch_scene(song, fire, scene_id, span.start_beat);
                } else {
                    self.release_scene(song, at, scene_id);
                }
            }
            // **1 行だけの操作は列の連鎖を解除しない** ([`Self::disarm_scene`])。
            LaunchRequest::StopRow { key, immediate } => {
                let at = if immediate { now_at } else { release_at };
                self.queue(song.index, key, QueueTarget::Stop, at, false);
            }
            LaunchRequest::StopAll { immediate } => {
                let at = if immediate { now_at } else { release_at };
                self.queue_all(QueueTarget::Stop, at, true);
            }
            LaunchRequest::RowToArranger { key, when } => {
                let at = match when {
                    ArrangerReturn::Quantized => release_at,
                    ArrangerReturn::Now => now_at,
                };
                self.queue(song.index, key, QueueTarget::Arranger, at, false);
            }
            LaunchRequest::Recording { key, recording } => {
                self.mark_recorded(song.index, key);
                if recording == RowRecording::Return {
                    self.queue(song.index, key, QueueTarget::Arranger, now_at, false);
                }
            }
            LaunchRequest::AllToArranger => self.queue_all(QueueTarget::Arranger, release_at, true),
        }
    }

    /// セルの押下 / 離しを [`LaunchMode`] 4 種に従って予約へ落とす。
    fn press_cell(
        &mut self,
        song: SongRef<'_>,
        fire: FireAt,
        key: RowKey,
        clip_id: u32,
        pressed: bool,
    ) {
        let Some((cells, _)) = row_of(song, key) else { return };
        let Some(cell) = cells.find_by_clip(clip_id) else { return };
        let at = fire.beat(cell.quantize, song.time_sig);
        if !pressed {
            self.release_cell(song.index, key, clip_id, cell.mode, at);
            return;
        }
        let Some(idx) = self.row_idx(song.index, key) else { return };
        // 停止中に撃ったなら「鳴っているセル」は無い ([`FireAt::is_playing`])。
        // 停止で `phase` は `Cell` のまま残るので、これを見ないと Toggle の
        // 停止 → ▶ が停止予約になり、その行だけ 1 回鳴らない。GUI 側
        // (`AppData::launch_cell`) も同じ条件で `Song` を書く。
        let row = &mut self.rows[idx];
        let playing_now = fire.is_playing() && row.phase.cell_clip_id() == Some(clip_id);
        // Toggle は「鳴っているセルをもう一度押したら止める」。他の 3 モードは発火。
        let target = if cell.mode == LaunchMode::Toggle && playing_now {
            QueueTarget::Stop
        } else {
            QueueTarget::Cell(clip_id)
        };
        row.queued = Some(Queued { target, at_beat: at, legato: cell.legato, from_repeat: false, start_phase: 0.0 });
        row.held_clip_id = clip_id;
        row.repeating = cell.mode == LaunchMode::Repeat;
    }

    /// 離したときの解釈。Gate は停止、Repeat は撃ち直しを止める (鳴っている
    /// セルはそのまま最後まで鳴る)。Trigger / Toggle は何もしない。
    ///
    /// `at` は **そのセルの量子化で解いた発火拍** — 停止も発火と同じ格子に乗せる
    /// (Live の Gate)。まだ発火していない予約が残っていればその拍を流用するので、
    /// 「境界の前に押して離した」は発火せずに終わる (= Live と同じ)。
    fn release_cell(&mut self, index: &SongIndex, key: RowKey, clip_id: u32, mode: LaunchMode, at: f64) {
        let Some(idx) = self.row_idx(index, key) else { return };
        let row = &mut self.rows[idx];
        if row.held_clip_id != clip_id {
            return;
        }
        row.held_clip_id = 0;
        match mode {
            LaunchMode::Gate => {
                let at = row.queued.map_or(at, |q| q.at_beat);
                row.queued = Some(Queued {
                    target: QueueTarget::Stop,
                    at_beat: at,
                    start_phase: 0.0,
                    legato: false,
                    from_repeat: false,
                });
            }
            LaunchMode::Repeat => {
                row.repeating = false;
                if row.queued.is_some_and(|q| q.from_repeat) {
                    row.queued = None;
                }
            }
            LaunchMode::Trigger | LaunchMode::Toggle => {}
        }
    }

    /// 列を撃つ。その列にセルを持たない行は **停止**する (Q11)。
    fn launch_scene(&mut self, song: SongRef<'_>, fire: FireAt, scene_id: u32, now: f64) {
        let stop_at = fire.beat(LaunchQuantize::Global, song.time_sig);
        // **掴んだ記録はユーザーが押したときだけ。** 連鎖 (フォローアクション) には
        // 対になる「離し」が来ないので、`Repeat` のセルへ連鎖すると誰も止められない
        // 撃ち直しが走り続ける。
        let user_press = fire.chain_beat().is_none();
        let mut longest = 0.0_f64;
        let mut first = f64::INFINITY;
        let time_sig = song.time_sig;
        self.for_each_row(song, |row, cells, _| {
            // **列の ▶ もセルの ▶ と同じく「押している」。** 掴んだセルを記録しないと、離しの解釈
            // (`Gate` は停止 / `Repeat` は撃ち直しを止める) が `release_cell` の held 照合で弾かれ、
            // 同じセルが撃ち方によって挙動を変える。
            let (target, at, legato, held) = match cells.find_by_scene(scene_id) {
                Some(cell) => {
                    longest = longest.max(cell.length_beats);
                    let held = (cell.clip_id, cell.mode == LaunchMode::Repeat);
                    (QueueTarget::Cell(cell.clip_id), fire.beat(cell.quantize, time_sig), cell.legato, held)
                }
                None => (QueueTarget::Stop, stop_at, false, (0, false)),
            };
            first = first.min(at);
            if row.recorded && !user_press {
                return;
            }
            row.queued = Some(Queued { target, at_beat: at, legato, from_repeat: false, start_phase: 0.0 });
            if user_press {
                (row.held_clip_id, row.repeating) = held;
            }
        });
        // 連鎖は **予定された拍そのもの**を起点にする (各行の量子化で丸めた最小値だと
        // 粒度と buffer 位置に依存してずれが積もる)。ユーザー操作では「最初に
        // 鳴り出す拍」= 列が始まった拍。
        let base = fire.chain_beat().unwrap_or(first);
        self.arm_scene_follow(song, scene_id, base, longest, now);
    }

    /// 列の ▶ を離した。押下で掴んだセルに、セルの ▶ と**同じ解釈**を掛ける。
    ///
    /// 撃ち方 (セルの ▶ / 列の ▶ / MIDI パッド) で `LaunchMode` の意味が変わらない
    /// ように、判断は [`Self::release_cell`] 1 本を共有する。
    fn release_scene(&mut self, song: SongRef<'_>, fire: FireAt, scene_id: u32) {
        for i in 0..self.rows.len() {
            let (key, held) = (self.rows[i].key, self.rows[i].held_clip_id);
            if held == 0 {
                continue;
            }
            let Some((cells, _)) = row_of(song, key) else { continue };
            let Some(cell) = cells.find_by_scene(scene_id) else { continue };
            if cell.clip_id != held {
                continue; // その後に別のセルを撃った行は、列の離しの対象ではない。
            }
            let at = fire.beat(cell.quantize, song.time_sig);
            self.release_cell(song.index, key, held, cell.mode, at);
        }
    }

    /// 予約を置く (行ごとに高々 1 件、新しい発火が前を置き換える)。
    fn queue(&mut self, index: &SongIndex, key: RowKey, target: QueueTarget, at: f64, legato: bool) {
        if let Some(idx) = self.row_idx(index, key) {
            let row = &mut self.rows[idx];
            row.queued = Some(Queued { target, at_beat: at, legato, from_repeat: false, start_phase: 0.0 });
            if target == QueueTarget::Arranger {
                // もうセルを握っていない。残すと、押したままのセルを離したときに Gate の停止が返した行を止める。
                row.held_clip_id = 0;
                row.repeating = false;
            }
        }
    }

    /// [`LaunchRequest::CellFrom`]: セルを `phase_beats` の位置から鳴らす予約。
    ///
    /// [`Self::press_cell`] と違い [`LaunchMode`] を見ない (Toggle の「もう一度
    /// 押したら止める」/ Gate の握り / Repeat の撃ち直しは起きない) — 「ここから
    /// 鳴らせ」は押下 / 離しの対を持たない操作なので、鳴っているセルを止める
    /// 解釈が入る余地は無い。位相の折り返しは発火時 ([`CellRef::phase_from`]) に行う。
    ///
    /// **Launch の量子化は待たない** (`at` = この buffer の先頭)。GUI は同時に song を
    /// 「その拍に当たる位置」へ seek する (アレンジの `f` と同じ即時の頭出し) ので、seek 先は
    /// 小節の途中になる。境界まで待つと、再生中は次の境界まで元の位置のまま鳴り続け、
    /// 停止中からは再生開始の seed ([`seed_row`]) が行を無音にした後なので次の境界まで何も鳴らない。
    fn launch_cell_from(
        &mut self,
        song: SongRef<'_>,
        at: f64,
        key: RowKey,
        clip_id: u32,
        phase_beats: f64,
    ) {
        let Some((cells, _)) = row_of(song, key) else { return };
        if cells.find_by_clip(clip_id).is_none() {
            return;
        }
        if let Some(idx) = self.row_idx(song.index, key) {
            self.rows[idx].queued = Some(Queued {
                target: QueueTarget::Cell(clip_id),
                at_beat: at,
                legato: false,
                from_repeat: false,
                start_phase: if phase_beats.is_finite() { phase_beats.max(0.0) } else { 0.0 },
            });
        }
    }

    /// [`LaunchRequest::RephaseRunning`]: セルを鳴らしている全行を、それぞれのセル内の
    /// 拍 `phase_beats` へ揃える (「全体をカーソルの拍から」)。
    ///
    /// 対象は供給元がセル (`RowPhase::Cell`) の行と、予約が生きている行 — 予約の無い停止中
    /// (Silent) とアレンジ主導の行は触らない (アレンジ側は同時に届く `SeekTo` が動かす)。
    ///
    /// **発火は `at` (この buffer の先頭) で、Launch の量子化を待たない**
    /// ([`Self::launch_cell_from`] と同じ理由)。予約が生きている行 (量子化待ち / 列の発火 /
    /// 再生開始の seed) は **行き先を保ったまま `at` へ前倒しする** — 行き先を置き換えると直前に
    /// 撃った別のセルへの遷移が消え、境界に残すとその行だけ違う瞬間に切り替わる (列を撃った
    /// 直後なら、境界まで新旧の列が混ざって鳴る)。停止 / アレンジ復帰の予約も同じ瞬間に効かせる。
    /// セルへの予約には位相を載せ、Legato の引き継ぎは捨てる (位相はここで決まる)。
    ///
    /// 列の連鎖の時計も同じ起点 (`at - 位相`) へ張り直す — セルだけ動かすと、列のフォロー
    /// アクションがセルの周回の途中で発火する。
    ///
    /// RT 安全: 行の線形走査のみ。
    fn rephase_running(&mut self, at: f64, phase_beats: f64) {
        let start_phase = if phase_beats.is_finite() { phase_beats.max(0.0) } else { 0.0 };
        if self.scene.scene_id != 0 {
            let base = at - start_phase;
            self.scene.base = base;
            self.scene.at = follow::next_due_beat(&self.scene.armed, base, self.scene.longest, at)
                .unwrap_or(f64::INFINITY);
        }
        for idx in 0..self.rows.len() {
            if let Some(q) = &mut self.rows[idx].queued {
                q.at_beat = at;
                if matches!(q.target, QueueTarget::Cell(_)) {
                    q.start_phase = start_phase;
                    q.legato = false;
                }
                continue;
            }
            let RowPhase::Cell { clip_id, .. } = self.rows[idx].phase else { continue };
            self.rows[idx].queued = Some(Queued {
                target: QueueTarget::Cell(clip_id),
                at_beat: at,
                legato: false,
                from_repeat: false,
                start_phase,
            });
        }
    }

    /// **全行**の予約を置き換える (全停止 / 全行アレンジ復帰)。列の連鎖も一緒に
    /// 解除する — 走行状態のリセットは行と列で 1 つの操作 ([`Self::disarm_scene`])。
    /// `by_user` でなければ (フォローアクション)、録っている行には触らない。
    fn queue_all(&mut self, target: QueueTarget, at: f64, by_user: bool) {
        self.disarm_scene();
        for row in self.rows.iter_mut().filter(|row| by_user || !row.recorded) {
            row.queued = Some(Queued {
                target,
                at_beat: at,
                legato: false,
                from_repeat: false,
                start_phase: 0.0,
            });
            row.held_clip_id = 0;
            row.repeating = false;
        }
    }

    /// 全行の供給元を解いてテーブルへ詰める。
    ///
    /// **レーン行は 1 本も飛ばさない。** 消費側 (`fill_pd_param_events` /
    /// `fill_track_param_ramps` / send gain) は `automation_lanes` / `song_lanes` を
    /// `enumerate()` した index で引くので、行にならないレーン (テンポ / 拍子) も
    /// 席だけは要る。`solve` は登録されていない行を `Arranger` に倒すので、
    /// 席は自然に埋まる。
    fn build_table(&mut self, song: SongRef<'_>, span: BufferSpan, global_q: LaunchQuantize) {
        use common::model::{AutomationLane, ParamStoreAt};
        let SongRef { song: s, index } = song;
        let lane_cells = |lane: &AutomationLane, at: ParamStoreAt, lane_idx: usize| {
            lane.target
                .accepts_launcher_cells()
                .then(|| index.lane_cells(s, at, lane_idx).map(RowCells::from))
                .flatten()
        };
        self.table.clear();
        // 走行状態の行は `Song` の行と同じ並び (`sync_rows`) なので、先頭から進むカーソルで引く。
        let mut cursor = 0;
        let mut has_cells = false;
        for (ti, track) in s.tracks.iter().enumerate() {
            self.table.begin_track();
            let cells = index.track_cells(s, ti).map(RowCells::from);
            has_cells |= cells.is_some_and(|c| !c.is_empty());
            let src = self.solve(song, span, global_q, RowKey::track(track.id), cells, &mut cursor);
            self.table.push(src);
            let at = ParamStoreAt::Track(u32::try_from(ti).unwrap_or(u32::MAX));
            for (li, lane) in track.automation_lanes.iter().enumerate() {
                let key = RowKey::lane(track.id, lane.id);
                let cells = lane_cells(lane, at, li);
                has_cells |= cells.is_some_and(|c| !c.is_empty());
                let src = self.solve(song, span, global_q, key, cells, &mut cursor);
                self.table.push(src);
            }
        }
        // マスター行 (`song_lanes`) は最後のグループへ。トラック行は積まない
        // (`RowSourceTable::track_rows` がそれを知っている唯一の場所)。
        self.table.begin_master();
        for (li, lane) in s.song_lanes.iter().enumerate() {
            let key = RowKey::lane(common::model::MASTER_TRACK_ID, lane.id);
            let cells = lane_cells(lane, ParamStoreAt::Song, li);
            has_cells |= cells.is_some_and(|c| !c.is_empty());
            let src = self.solve(song, span, global_q, key, cells, &mut cursor);
            self.table.push(src);
        }
        self.has_cells = has_cells;
        // `row_at` が「次のトラックの先頭」で範囲外を判定できるよう番兵を置く。
        self.table.begin_track();
    }

    /// 1 行を 1 buffer 分解く。遷移は高々 1 回 ([`RowTimeSource`] の doc)。
    ///
    /// 走行状態と `Song` の突き合わせ (消えたセル / 差し替わったセル / 長さの変更) は
    /// [`Self::resync_cells`] が buffer の頭で済ませているので、ここは出来事の
    /// 適用だけを見る。
    /// `cells` = その行のセル列 (ランチャーが握れない行は `None`)、`cursor` = [`Self::take_row`] のカーソル。
    fn solve(
        &mut self,
        song: SongRef<'_>,
        span: BufferSpan,
        global_q: LaunchQuantize,
        key: RowKey,
        cells: Option<RowCells<'_>>,
        cursor: &mut usize,
    ) -> RowTimeSource {
        let Some(idx) = self.take_row(key, cursor) else {
            return RowTimeSource::uniform(key, RowPhase::Arranger);
        };
        let Some(cells) = cells else {
            return RowTimeSource::uniform(key, self.rows[idx].phase);
        };
        let head = self.rows[idx].phase;
        let Some((at, kind)) = self.next_event(idx, span) else {
            return RowTimeSource::uniform(key, head);
        };
        let fire = at.max(span.start_beat);
        let launch_at = if at.is_finite() { at } else { fire };
        let tail = self.apply_event(song, idx, &cells, kind, launch_at, fire, global_q);
        RowTimeSource { key, head, tail, switch_frame: span.frame_of(fire) }
    }

    /// この buffer で発火する最初の出来事。**同拍ならユーザー操作が最優先**
    /// (配列の並びが優先順位、比較は厳密な `<` なので先に入れた方が残る)。
    fn next_event(&self, idx: usize, span: BufferSpan) -> Option<(f64, EventKind)> {
        let row = &self.rows[idx];
        let end = span.end_beat();
        let mut best: Option<(f64, EventKind)> = None;
        let candidates = [
            (row.queued.map_or(f64::INFINITY, |q| q.at_beat), EventKind::Queued),
            (row.follow_at, EventKind::Follow),
            (row.end_at, EventKind::OneShotEnd),
        ];
        for (at, kind) in candidates {
            if at < end && best.is_none_or(|(b, _)| at < b) {
                best = Some((at, kind));
            }
        }
        best
    }

    /// 出来事を適用して、この buffer の後半の供給元を返す。
    #[allow(clippy::too_many_arguments)]
    fn apply_event(
        &mut self,
        song: SongRef<'_>,
        idx: usize,
        cells: &RowCells<'_>,
        kind: EventKind,
        at: f64,
        fire: f64,
        global_q: LaunchQuantize,
    ) -> RowPhase {
        match kind {
            EventKind::Queued => {
                let Some(q) = self.rows[idx].queued.take() else {
                    return self.rows[idx].phase;
                };
                self.enter(idx, cells, q.target, at, q.legato, q.start_phase, global_q, song.time_sig)
            }
            // **ワンショットの終端は「鳴り終わった」だけ。** フォローの予定
            // (`follow_clip_id` / `follow_at`) は別の寿命なのでそのまま残す —
            // ここで捨てると「2 拍のセルを 4 拍後に次のセルへ」(Unlinked、または
            // Linked の倍率 2 以上) が二度と発火せず、行が無音で固まる。
            EventKind::OneShotEnd => {
                self.rows[idx].phase = RowPhase::Silent;
                self.rows[idx].end_at = f64::INFINITY;
                RowPhase::Silent
            }
            EventKind::Follow => self.apply_follow(song, idx, cells, fire, global_q),
        }
    }

    /// クリップのフォローアクションを 1 回解決する。
    ///
    /// **`follow_at` の所有者はここと [`arm_timers`] だけ。** 入口で必ず捨ててから
    /// 各分岐が「必要なら張り直す」形にしてある — 予約だけ置いて抜ける経路
    /// (量子化を持つ飛び先セル) で古い値が残ると、毎 buffer 同じフォローが再発火し、
    /// 予約は常に 1 つ先の境界へ逃げ続けて**行が永久に進まない**。
    ///
    /// 追う対象は `phase` ではなく `follow_clip_id` — ワンショットが終端で無音に
    /// なった後もそのセルのフォローアクションは効く (別の寿命)。
    fn apply_follow(
        &mut self,
        song: SongRef<'_>,
        idx: usize,
        cells: &RowCells<'_>,
        fire: f64,
        global_q: LaunchQuantize,
    ) -> RowPhase {
        let phase = self.rows[idx].phase;
        let clip_id = self.rows[idx].follow_clip_id;
        let due = self.rows[idx].follow_at;
        self.rows[idx].follow_clip_id = 0;
        self.rows[idx].follow_at = f64::INFINITY;
        let Some(cell) = cells.find_by_clip(clip_id) else {
            // 追う対象が消えた。鳴っていれば `resync_cells` が既に無音へ落としている。
            return phase;
        };
        if !self.follow_enabled || self.rows[idx].recorded {
            // 全体 off ([`Self::set_follow_enabled`]) か、録っている行: 発火を見送り、時計だけ同じ格子の次の周期へ送る。
            if let Some(at) = follow::next_due_beat(&cell.follow, due, cell.length_beats, fire) {
                self.rows[idx].follow_clip_id = clip_id;
                self.rows[idx].follow_at = at;
            }
            return phase;
        }
        let n = fill_row_occupancy(&mut self.occupied, &song, cells);
        let from = song.index.scene_pos(cell.scene_id).unwrap_or(0);
        let seed = follow::row_seed(self.rows[idx].key.packed(), clip_id);
        let scene_pos = |id| song.index.scene_pos(id);
        let draw = self.draw_beat(fire);
        let outcome = follow::resolve(&cell.follow, &self.occupied[..n], from, scene_pos, seed, draw);
        match outcome {
            FollowOutcome::Keep => {
                // 鳴り続ける (位相は動かさない)。次の発火だけ張り直す。
                if let Some(at) = follow::due_beat(&cell.follow, fire, cell.length_beats) {
                    self.rows[idx].follow_clip_id = clip_id;
                    self.rows[idx].follow_at = at;
                }
                phase
            }
            FollowOutcome::Stop => self.set_phase(idx, RowPhase::Silent, cells),
            FollowOutcome::Go(scene_idx) => {
                let Some(scene_id) = song.scenes.get(scene_idx).map(|s| s.id) else {
                    return self.set_phase(idx, RowPhase::Silent, cells);
                };
                self.go_to_scene(idx, cells, song, scene_id, fire, phase, global_q)
            }
        }
    }

    /// フォローアクションで列 `scene_id` のセルへ移る。
    ///
    /// 計画書 §2.3: 発火は**グローバル量子化を迂回する**が、**飛び先セル自身の
    /// `quantize` には従う** (1/4 量子化のセルへ飛ぶなら拍の頭で切り替わる)。
    /// 空セルの列へ飛んだら停止 (Q11)。
    #[allow(clippy::too_many_arguments)]
    fn go_to_scene(
        &mut self,
        idx: usize,
        cells: &RowCells<'_>,
        song: SongRef<'_>,
        scene_id: u32,
        fire: f64,
        phase: RowPhase,
        global_q: LaunchQuantize,
    ) -> RowPhase {
        let Some(next) = cells.find_by_scene(scene_id) else {
            return self.set_phase(idx, RowPhase::Silent, cells);
        };
        let (id, legato) = (next.clip_id, next.legato);
        let at = FireAt::Chain { fire }.beat(next.quantize, song.time_sig);
        if at > fire {
            // 飛び先の量子化境界まで待つ。フォロータイマーは入口で捨ててあるので、
            // この行は「予約 1 件だけを持つ」状態になる。
            let key = self.rows[idx].key;
            self.queue(song.index, key, QueueTarget::Cell(id), at, legato);
            return phase;
        }
        self.enter(idx, cells, QueueTarget::Cell(id), fire, legato, 0.0, global_q, song.time_sig)
    }

    /// 予約 / フォローアクションの行き先へ実際に入る。
    ///
    /// `start_phase` はセルのどの拍から鳴らすか ([`Queued::start_phase`])。`0` なら
    /// 頭 (Legato ならその位相引き継ぎ)、それ以外は [`CellRef::phase_from`] で
    /// 起点を過去へ置いて「途中から」にする。
    #[allow(clippy::too_many_arguments)]
    fn enter(
        &mut self,
        idx: usize,
        cells: &RowCells<'_>,
        target: QueueTarget,
        at: f64,
        legato: bool,
        start_phase: f64,
        global_q: LaunchQuantize,
        time_sig: (u8, u8),
    ) -> RowPhase {
        let clip_id = match target {
            QueueTarget::Arranger => return self.set_phase(idx, RowPhase::Arranger, cells),
            QueueTarget::Stop => return self.set_phase(idx, RowPhase::Silent, cells),
            QueueTarget::Cell(id) => id,
        };
        let Some(cell) = cells.find_by_clip(clip_id) else {
            return self.set_phase(idx, RowPhase::Silent, cells);
        };
        let prev = self.rows[idx].phase;
        let carry = legato
            .then(|| prev.effective_beat(at).map(|b| (prev, b)))
            .flatten();
        let phase = if start_phase > 0.0 {
            cell.phase_from(at, start_phase)
        } else {
            cell.phase_at(at, carry)
        };
        let out = self.set_phase(idx, phase, cells);
        if self.rows[idx].repeating
            && self.rows[idx].held_clip_id == clip_id
            && let Some(q) = repeat_queue(target, at, &cell, global_q, time_sig)
        {
            self.rows[idx].queued = Some(q);
        }
        out
    }

    /// 供給元を差し替え、タイマーを張り直す。**行が新しい供給元へ入る唯一の口**
    /// なので、`follow_at` / `end_at` の張り直しもここに束ねる。
    fn set_phase(&mut self, idx: usize, phase: RowPhase, cells: &RowCells<'_>) -> RowPhase {
        self.rows[idx].phase = phase;
        arm_timers(&mut self.rows[idx], cells);
        phase
    }
}

/// この buffer で発火する出来事の種類。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum EventKind {
    /// ユーザー操作 / 列の発火の予約。
    Queued,
    /// クリップのフォローアクション。
    Follow,
    /// ワンショットの終端。
    OneShotEnd,
}

/// 「この行がその列にセルを持つか」を作業領域へ埋め、有効長を返す。
fn fill_row_occupancy(occupied: &mut [bool], song: &Song, cells: &RowCells<'_>) -> usize {
    let n = song.scenes.len().min(occupied.len());
    for (i, slot) in occupied[..n].iter_mut().enumerate() {
        *slot = cells.find_by_scene(song.scenes[i].id).is_some();
    }
    n
}

/// **`Song` の主導権から行の走行状態を作り直す唯一の口。**
///
/// 再生開始 / プロジェクト切替 / 書き出しの起点 ([`LauncherRuntime::seed_from_song`]) と、
/// undo などによる行単位の差し替え ([`LauncherRuntime::sync_saved_rows`]) が
/// 共有する。2 か所に写すと「停止 → 再生」と「undo」で起点の作り方がズレる。
///
/// **セルが引けない行は無音**に落とす — `Arranger` へ戻すと「ランチャーに渡した行」の
/// アレンジのクリップが黙って鳴り出す (`Song::normalize_session` と同じ規則)。
///
/// **セルは即時には置かず、Launch の量子化で解いた拍への予約にする** (ユーザーが
/// 撃ったときと同じ [`FireAt::User`])。再生開始位置が小節頭ならその buffer で
/// 鳴り、途中なら次の小節頭まで無音 — セッションの再生もアレンジと同じ格子に乗る。
/// `now` に置くと、小節の途中から再生したときそのセルの小節頭だけ曲の小節線から
/// 外れ、後から撃ったセルと揃わない。戻り値 = 予約した発火拍とそのセルの列
/// (列のフォローアクションの起点に使う)。
fn seed_row(
    row: &mut RowRuntime,
    cells: &RowCells<'_>,
    saved: RowPlayback,
    now: f64,
    global_q: LaunchQuantize,
    time_sig: (u8, u8),
) -> Option<(f64, u32)> {
    row.queued = None;
    row.held_clip_id = 0;
    row.repeating = false;
    row.seeded = saved;
    let mut fired = None;
    row.phase = match saved {
        RowPlayback::Arranger => RowPhase::Arranger,
        RowPlayback::LauncherStopped => RowPhase::Silent,
        RowPlayback::Launcher { clip_id } => {
            if let Some(c) = cells.find_by_clip(clip_id) {
                let at = FireAt::User { start_beat: now, global_q, playing: true }
                    .beat(c.quantize, time_sig);
                row.queued = Some(Queued {
                    target: QueueTarget::Cell(clip_id),
                    at_beat: at,
                    legato: false,
                    from_repeat: false,
                    start_phase: 0.0,
                });
                fired = Some((at, c.scene_id));
            }
            RowPhase::Silent
        }
    };
    arm_timers(row, cells);
    fired
}

/// 走行中の供給元が、保存された主導権を**既に実現しているか**。
///
/// `true` なら [`LauncherRuntime::sync_saved_rows`] は撃ち直さない (位相を保つ)。
/// `launch_beat` は比較しない — `Song` は「いつ撃ったか」を持たないので
/// (§1.4)、比較できるのは「どのセルか」だけ。
fn realizes(phase: RowPhase, saved: RowPlayback) -> bool {
    match (phase, saved) {
        (RowPhase::Arranger, RowPlayback::Arranger)
        | (RowPhase::Silent, RowPlayback::LauncherStopped) => true,
        (RowPhase::Cell { clip_id, .. }, RowPlayback::Launcher { clip_id: want }) => {
            clip_id == want
        }
        _ => false,
    }
}

/// 行が新しい供給元へ入った直後のタイマーを張り直す。
///
/// **張る契機は「行が新しい供給元へ入った」1 つだけ**なので、`follow_at` /
/// `end_at` / `follow_clip_id` をここでまとめて所有する。逆に「鳴り終わった」
/// (ワンショットの終端) はここを通さない — `end_at` だけを畳んで、フォローの
/// 予定は残すのが正しい (`apply_event` の `OneShotEnd`)。
fn arm_timers(row: &mut RowRuntime, cells: &RowCells<'_>) {
    row.follow_clip_id = 0;
    row.follow_at = f64::INFINITY;
    row.armed_follow = FollowAction::default();
    row.end_at = one_shot_end(row.phase);
    let RowPhase::Cell { clip_id, launch_beat, loop_len, .. } = row.phase else {
        return;
    };
    let Some(c) = cells.find_by_clip(clip_id) else {
        return;
    };
    row.armed_follow = c.follow.clone();
    if let Some(at) = follow::due_beat(&c.follow, launch_beat, loop_len) {
        row.follow_clip_id = clip_id;
        row.follow_at = at;
    }
}

/// 走行中にセルのフォローアクションの設定が変わった行を張り直す (`resync_cells` から)。
/// 起点 `launch_beat` から周期を刻んで `now` 以降で最初の発火へ (過去へ張ると暴発する)。
fn rearm_follow(row: &mut RowRuntime, cell: &CellRef, now: f64) {
    row.armed_follow = cell.follow.clone();
    row.follow_clip_id = 0;
    row.follow_at = f64::INFINITY;
    let RowPhase::Cell { clip_id, launch_beat, loop_len, .. } = row.phase else {
        return;
    };
    if let Some(at) = follow::next_due_beat(&cell.follow, launch_beat, loop_len, now) {
        row.follow_clip_id = clip_id;
        row.follow_at = at;
    }
}

/// ワンショットが鳴り終わる song 拍 (`INFINITY` = ループする / 鳴っていない)。
#[must_use]
fn one_shot_end(phase: RowPhase) -> f64 {
    match phase {
        RowPhase::Cell { launch_beat, loop_len, looping: false, .. } if is_positive(loop_len) => {
            launch_beat + loop_len
        }
        _ => f64::INFINITY,
    }
}

/// [`LaunchMode::Repeat`] の自動再予約。
///
/// 周期は **量子化の粒度** ([`LaunchMode::Repeat`] の doc が SSoT: 「押している間、
/// 量子化の周期で撃ち直し続ける」)。セル長で撃ち直すと、既定の `looping: true` の
/// セルではもともとセル長で折り返しているので Repeat が Trigger と区別できない。
/// 量子化なし (`Off`) のときだけセル長へ倒す — 格子が無いと周期が決まらないため。
fn repeat_queue(
    target: QueueTarget,
    at: f64,
    cell: &CellRef,
    global_q: LaunchQuantize,
    time_sig: (u8, u8),
) -> Option<Queued> {
    let next = match quantize::resolve(cell.quantize, global_q, time_sig) {
        // `at` は既にその格子の上に居るので、そのまま解くと `at` 自身が返って
        // 同じ拍へ無限に再予約する。半周期ずらして「次の格子点」を取る。
        Some(q) => quantize::next_boundary(at + q * 0.5, q),
        None if is_positive(cell.length_beats) => at + cell.length_beats,
        None => return None,
    };
    (next > at).then_some(Queued {
        target,
        at_beat: next,
        legato: false,
        from_repeat: true,
        start_phase: 0.0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{
        AutomationClip, AutomationLane, AutomationTarget, Clip, FollowActionKind, LaunchSettings,
        Scene, SessionAutomationClip, SessionClip, Track, TrackBuiltinParam,
    };

    const SR: u32 = 48_000;
    const BPM: f32 = 120.0;
    /// 512 frame @ 120 BPM / 48 kHz = 0.02133 拍。
    const FRAMES: u32 = 512;

    fn span_at(beat: f64) -> BufferSpan {
        BufferSpan::new(beat, BPM, SR, FRAMES)
    }

    fn cell(clip_id: u32, scene_id: u32, len: f64) -> SessionClip {
        SessionClip {
            scene_id,
            clip: Clip { id: clip_id, start_beat: 0.0, length_beats: len, ..Clip::default() },
            launch: LaunchSettings::default(),
        }
    }

    /// track 1 は列 1/2 にセルを持ち、track 2 は列 1 だけ。
    /// (列 2 を撃つと track 2 は「空セル = 停止」になる)
    fn two_rows() -> Song {
        let mut song = Song { bpm: BPM, project_id: 7, ..Song::default() };
        song.scenes = vec![Scene::new(1), Scene::new(2)];
        let mut t1 = Track { id: 1, next_clip_id: 100, ..Track::default() };
        t1.session_clips.push(cell(10, 1, 4.0));
        t1.session_clips.push(cell(11, 2, 4.0));
        let mut t2 = Track { id: 2, next_clip_id: 100, ..Track::default() };
        t2.session_clips.push(cell(20, 1, 4.0));
        song.tracks.push(t1);
        song.tracks.push(t2);
        song
    }

    /// 量子化なしで 1 buffer 進める。
    fn step(rt: &mut LauncherRuntime, song: &Song, beat: f64) {
        rt.update(song, &SongIndex::build(song), span_at(beat), LaunchQuantize::Off, true);
    }

    fn press(rt: &mut LauncherRuntime, track_id: u32, clip_id: u32, pressed: bool) {
        rt.push_request(LaunchRequest::Cell { key: RowKey::track(track_id), clip_id, pressed, immediate: false });
    }

    fn press_from(rt: &mut LauncherRuntime, track_id: u32, clip_id: u32, phase: f64) {
        rt.push_request(LaunchRequest::CellFrom {
            key: RowKey::track(track_id),
            clip_id,
            phase_beats: phase,
        });
    }

    fn cell_launch_beat(phase: RowPhase) -> f64 {
        let RowPhase::Cell { launch_beat, .. } = phase else { panic!("セルでない: {phase:?}") };
        launch_beat
    }

    /// **`CellFrom` はセルの途中から鳴らす** — 起点 (`launch_beat`) が位相ぶん過去に置かれ、
    /// 実効拍がその位置になる。ループ長を超える位相は折り返す。
    #[test]
    fn セルを途中から撃つと起点が位相ぶん過去に置かれる() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);

        press_from(&mut rt, 1, 10, 1.5);
        step(&mut rt, &song, 1.0);
        let tail = rt.rows().track_row(0).tail;
        assert!((cell_launch_beat(tail) - (1.0 - 1.5)).abs() < 1e-9, "{tail:?}");
        assert_eq!(tail.effective_beat(1.0), Some(1.5), "撃った瞬間にセルの 1.5 拍目");

        // 4 拍ループのセルに 5.5 拍を指せば 1.5 拍目 (折り返し)。
        press_from(&mut rt, 1, 10, 5.5);
        step(&mut rt, &song, 2.0);
        let tail = rt.rows().track_row(0).tail;
        assert!((cell_launch_beat(tail) - (2.0 - 1.5)).abs() < 1e-9, "{tail:?}");
    }

    /// **`CellFrom` は [`LaunchMode`] を見ない。** Toggle のセルが鳴っているときに
    /// 「ここから鳴らせ」と言われても止めず、位相だけ差し替える。
    #[test]
    fn 途中から撃つのは_toggle_で鳴っているセルを止めない() {
        let mut song = two_rows();
        song.tracks[0].session_clips[0].launch.mode = LaunchMode::Toggle;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        press_from(&mut rt, 1, 10, 3.0);
        step(&mut rt, &song, 2.0);
        let tail = rt.rows().track_row(0).tail;
        assert_eq!(tail.cell_clip_id(), Some(10), "Toggle の停止として解釈した: {tail:?}");
        assert!((cell_launch_beat(tail) - (2.0 - 3.0)).abs() < 1e-9, "{tail:?}");
    }

    /// **`RephaseRunning` はセルを鳴らしている全行を同じ拍へ揃える。** 停止中 (Silent) の
    /// 行は触らず、予約が生きている行はその予約に位相を載せる (行き先は変えない)。
    #[test]
    fn 鳴っている全行を同じ拍へ揃える() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        press(&mut rt, 2, 20, true);
        step(&mut rt, &song, 0.0);
        // track 2 は止めておく (Silent)。
        rt.push_request(LaunchRequest::StopRow { key: RowKey::track(2), immediate: false });
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);

        rt.push_request(LaunchRequest::RephaseRunning { phase_beats: 2.5 });
        step(&mut rt, &song, 3.0);
        let t1 = rt.rows().track_row(0).tail;
        assert!((cell_launch_beat(t1) - (3.0 - 2.5)).abs() < 1e-9, "{t1:?}");
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent, "止めた行を鳴らした");

        // 予約が生きている行: 行き先 (11) はそのまま、位相だけ載る。
        rt.push_request(LaunchRequest::Cell { key: RowKey::track(1), clip_id: 11, pressed: true, immediate: false });
        rt.push_request(LaunchRequest::RephaseRunning { phase_beats: 1.0 });
        step(&mut rt, &song, 4.0);
        let t1 = rt.rows().track_row(0).tail;
        assert_eq!(t1.cell_clip_id(), Some(11), "予約の行き先が消えた: {t1:?}");
        assert!((cell_launch_beat(t1) - (4.0 - 1.0)).abs() < 1e-9, "{t1:?}");
    }

    /// **「カーソルの拍から」は Launch 量子化を待たない。** GUI は同時に song を小節の途中へ
    /// seek するので、境界待ちにすると再生中は次の小節まで元の位置のまま鳴り続け、停止中からは
    /// 次の小節まで無音になる (同じ位置でもう一度押すと seek 先がたまたま境界に乗って即座に鳴る)。
    #[test]
    fn 途中から撃つのは量子化を待たない() {
        let mut song = two_rows();
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };
        song.tracks[0].session_clips[1].launch.legato = true;
        song.scenes[1].follow =
            FollowAction { enabled: true, a: FollowActionKind::Next, chance_a: 100, ..FollowAction::default() };
        let index = SongIndex::build(&song);
        let bar = LaunchQuantize::Bars(1);
        let at_phase = |rt: &LauncherRuntime, row: usize, beat: f64, want: f64| {
            let tail = rt.rows().track_row(row).tail;
            tail.effective_beat(beat).is_some_and(|b| (b - want).abs() < 1e-9)
        };

        // 停止中から: 再生開始 (reseed) と同じ buffer に届く。小節の途中 (6.5 拍) から走り出す。
        let mut rt = LauncherRuntime::for_song(&song);
        rt.update(&song, &index, span_at(3.0), bar, false);
        rt.on_transport_jump(6.5 - 3.0);
        rt.arm_reseed();
        press_from(&mut rt, 1, 10, 2.5);
        rt.push_request(LaunchRequest::RephaseRunning { phase_beats: 2.5 });
        rt.update(&song, &index, span_at(6.5), bar, false);
        assert!(at_phase(&rt, 0, 6.5, 2.5), "撃ったセルが境界待ちになった");
        assert!(at_phase(&rt, 1, 6.5, 2.5), "再生開始で seed された他の行が境界待ちになった");

        // 再生中: song の seek (跳び) の後に届く。
        rt.update(&song, &index, span_at(7.0), bar, true);
        rt.on_transport_jump(9.3 - 7.0);
        press_from(&mut rt, 1, 10, 1.0);
        rt.push_request(LaunchRequest::RephaseRunning { phase_beats: 1.0 });
        rt.update(&song, &index, span_at(9.3), bar, true);
        assert!(at_phase(&rt, 0, 9.3, 1.0), "鳴っているセルが境界待ちになった");
        assert!(at_phase(&rt, 1, 9.3, 1.0), "鳴っている他の行が境界待ちになった");

        // 列 2 を撃って境界 (12 拍) 待ちの間に、頭 (位相 0) から: 予約は行き先を保ったまま全部
        // 今すぐ効く。track 1 は Legato のセル 11 へ頭から、track 2 (列 2 は空 = 停止) も同時に止まる。
        rt.push_request(LaunchRequest::Scene { scene_id: 2, pressed: true, immediate: false });
        rt.update(&song, &index, span_at(9.5), bar, true);
        rt.push_request(LaunchRequest::RephaseRunning { phase_beats: 0.0 });
        rt.update(&song, &index, span_at(10.0), bar, true);
        let t1 = rt.rows().track_row(0).tail;
        assert_eq!(t1.cell_clip_id(), Some(11), "予約の行き先が消えた: {t1:?}");
        assert!(at_phase(&rt, 0, 10.0, 0.0), "Legato の引き継ぎが残った: {t1:?}");
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent, "停止の予約だけ境界に残った");
        // 列の連鎖の時計もセルと同じ起点 (10 拍) から 1 周 (4 拍) 後。
        assert!((rt.scene.at - 14.0).abs() < 1e-9, "{:?}", rt.scene);
    }

    /// 列 1 に「1 周したら次の列へ」を付け、`Song` 側は「列 1 を撃った状態」に
    /// してある曲。書き出しの起点はこれを読み直すところから始まる。
    fn chained_song() -> Song {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };
        song.last_launched_scene_id = 1;
        song
    }

    /// `export.rs` の走査と同じ起点 (`LauncherRuntime::for_song(&song)` + `arm_reseed()`) で
    /// 0..12 拍を刻み、各 buffer の 2 行の供給元を記録する。
    fn export_walk(song: &Song) -> Vec<(Option<u32>, Option<u32>, bool)> {
        let mut rt = LauncherRuntime::for_song(song);
        rt.arm_reseed();
        let mut out = Vec::new();
        let mut beat = 0.0_f64;
        while beat < 12.0 {
            rt.update(song, &SongIndex::build(song), span_at(beat), LaunchQuantize::Off, true);
            let t1 = rt.rows().track_row(0).tail;
            let t2 = rt.rows().track_row(1).tail;
            out.push((t1.cell_clip_id(), t2.cell_clip_id(), t2 == RowPhase::Silent));
            beat += 0.25;
        }
        out
    }

    /// 録っている行 (アレンジへ返した行と、書いているレーン) は、シーンとクリップのフォローアクションでは動かず、人の操作では動く。
    /// 録り終えれば、また付いて行く。`▶|` で返しただけの行は、録っていなければ今までどおり付いて行く。
    #[test]
    fn 録っている行はフォローアクションでは動かない() {
        use crate::engine_shared::RecordingLanes;
        use common::model::{AutomationLane, AutomationTarget, TrackBuiltinParam};
        let volume = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        let lanes: RecordingLanes = std::iter::once((1, volume.clone())).collect();
        let row = RowKey::track(1);
        for (follow, by_scene) in [(FollowActionKind::Next, true), (FollowActionKind::Stop, true), (FollowActionKind::Next, false)] {
            let mut song = chained_song();
            song.scenes[0].follow.a = follow;
            song.scenes[0].follow.enabled = by_scene;
            if !by_scene {
                song.tracks[0].session_clips[0].launch.follow = FollowAction { enabled: true, a: follow, ..FollowAction::default() };
            }
            let lane_of = AutomationLane { id: 5, ..AutomationLane::new(volume.clone(), 1.0) };
            song.tracks[0].automation_lanes.push(lane_of);
            // `from` 拍から `to` 拍まで進めた後の、行 `row` とレーンの行。`recording` = 録っているか。
            let walk = |rt: &mut LauncherRuntime, recording: bool, from: f64, to: f64| {
                let index = SongIndex::build(&song);
                let written = if recording { lanes.clone() } else { RecordingLanes::default() };
                let mut beat = from;
                while beat < to {
                    rt.hold_recorded_rows(&song, &index, recording, &written);
                    step(rt, &song, beat);
                    beat += 0.01;
                }
                let rows = rt.rows().track_rows(0);
                (rows.track.tail, rows.lanes[0].tail)
            };
            let returns = |when| LaunchRequest::RowToArranger { key: row, when };
            let recording = |recording| LaunchRequest::Recording { key: row, recording };
            let start = |reqs: &[LaunchRequest]| {
                let mut rt = LauncherRuntime::for_song(&song);
                step(&mut rt, &song, 0.0);
                for r in reqs {
                    rt.push_request(*r);
                }
                rt
            };
            let what = format!("{follow:?} シーン {by_scene}");

            let mut rt = start(&[recording(RowRecording::Return)]);
            assert_eq!(walk(&mut rt, true, 0.02, 5.0), (RowPhase::Arranger, RowPhase::Arranger), "{what}");
            press(&mut rt, 1, 10, true);
            assert_eq!(walk(&mut rt, true, 5.0, 9.5).0.cell_clip_id(), Some(10), "{what}: 人が撃ったセルのまま");
            let after = walk(&mut rt, false, 9.5, 14.0).0;
            if !by_scene {
                assert_eq!(after.cell_clip_id(), Some(11), "{what}: 録り終えたら動く");
            }

            // カウントインの間に人が撃った行も、録っている行。
            let mut rt = start(&[recording(RowRecording::Return), recording(RowRecording::Stay)]);
            assert_eq!(walk(&mut rt, true, 0.02, 5.0).0.cell_clip_id(), Some(10), "{what}: 撃ったセルのまま");

            let mut rt = start(&[returns(ArrangerReturn::Quantized)]);
            let moved = walk(&mut rt, false, 0.02, 5.0);
            let want = match (by_scene, follow) {
                (true, FollowActionKind::Next) => Some(11),
                _ => None,
            };
            assert_eq!(moved.0.cell_clip_id(), want, "{what}: 録っていない行");
            assert_eq!(moved.1, if by_scene { RowPhase::Silent } else { RowPhase::Arranger }, "{what}: 録っていないレーン");
        }
    }

    /// 押さえたセルの行がアレンジへ返ったら、離しても行は止まらない (Gate) / 撃ち直さない (Repeat)。返り方と、離すのが返る境界の前か
    /// 後かに依らない。
    #[test]
    fn アレンジへ返った行は握っていたセルを離しても動かない() {
        use crate::engine_shared::RecordingLanes;
        let row = RowKey::track(1);
        let ways = [
            LaunchRequest::RowToArranger { key: row, when: ArrangerReturn::Quantized },
            LaunchRequest::RowToArranger { key: row, when: ArrangerReturn::Now },
            LaunchRequest::Recording { key: row, recording: RowRecording::Return },
        ];
        for (mode, way, release_at) in [LaunchMode::Gate, LaunchMode::Repeat]
            .into_iter()
            .flat_map(|m| ways.into_iter().flat_map(move |w| [2.2, 5.0].map(|at| (m, w, at))))
        {
            let mut song = two_rows();
            song.tracks[0].session_clips[0].launch.mode = mode;
            let index = SongIndex::build(&song);
            let mut rt = LauncherRuntime::for_song(&song);
            let bar = LaunchQuantize::Bars(1);
            let go = |rt: &mut LauncherRuntime, beat: f64| {
                rt.hold_recorded_rows(&song, &index, true, &RecordingLanes::default());
                rt.update(&song, &index, span_at(beat), bar, true);
            };
            go(&mut rt, 0.0);
            press(&mut rt, 1, 10, true);
            go(&mut rt, 0.0);
            assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "前提: 鳴っている");
            rt.push_request(way);
            let (mut beat, mut released) = (2.0, false);
            while beat < 12.0 {
                if beat >= release_at && !released {
                    press(&mut rt, 1, 10, false);
                    released = true;
                }
                go(&mut rt, beat);
                beat += 0.01;
            }
            assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger, "{mode:?} / {way:?} / {release_at} 拍で離す");
        }
    }

    /// 録っているトラックを無効にして戻しても (行は作り直される)、録っている行のまま。録音が終われば、次からは動く。
    #[test]
    fn 録っているトラックは行が作り直されてもフォローで動かない() {
        use crate::engine_shared::RecordingLanes;
        let mut song = chained_song();
        song.scenes[1].follow = FollowAction { a: FollowActionKind::Previous, ..song.scenes[0].follow };
        let mut without = song.clone();
        without.tracks[0].enabled = false;
        let mut rt = LauncherRuntime::for_song(&song);
        let mut walk = |song: &Song, recording: bool, from: u32, to: u32| {
            let index = SongIndex::build(song);
            for beat in (from * 100..to * 100).map(|i| f64::from(i) / 100.0) {
                rt.hold_recorded_rows(song, &index, recording, &RecordingLanes::default());
                rt.update(song, &index, span_at(beat), LaunchQuantize::Off, true);
                if beat == 0.0 {
                    rt.push_request(LaunchRequest::Recording { key: RowKey::track(1), recording: RowRecording::Return });
                }
            }
            rt.rows().track_row(0).tail
        };
        walk(&song, true, 0, 1);
        walk(&without, true, 1, 2);
        let mut back = song.clone();
        back.tracks[0].launcher = RowPlayback::Arranger;
        assert_eq!(walk(&back, true, 2, 5), RowPhase::Arranger, "列の移り変わり (4 拍) をまたいだ");
        assert_ne!(walk(&back, false, 5, 13), RowPhase::Arranger, "録り終えた後");
    }

    /// **書き出しはシーンの連鎖を再現する** (Q9 / §2.5)。`export.rs` は
    /// `LauncherRuntime` を新品で作って `arm_reseed` するだけなので、
    /// 「ユーザーが最後に撃った列」(`Song.last_launched_scene_id`) を
    /// 起点として読まないと、列のフォローアクションが**一度も動かない**
    /// (行のセルだけが延々ループした WAV になる)。
    #[test]
    fn 書き出しの起点は列の連鎖を再現する() {
        let song = chained_song();
        let walk = export_walk(&song);
        // 起点: 列 1 (track1 = 10 / track2 = 20)。
        assert_eq!(walk[0], (Some(10), Some(20), false), "範囲の先頭で一斉に撃つ");
        // 4 拍 (列 1 の最長セル 1 周) で列 2 へ。track2 は列 2 が空なので停止 (Q11)。
        let last = walk.last().copied().expect("刻んでいる");
        assert_eq!(last, (Some(11), None, true), "列 2 へ連鎖していない: {walk:?}");

        // 連鎖の起点を持たない曲 (= 誰もシーンを撃っていない) では動かない。
        let mut lone = chained_song();
        lone.last_launched_scene_id = 0;
        let lone_walk = export_walk(&lone);
        assert_eq!(
            lone_walk.last().copied(),
            Some((Some(10), Some(20), false)),
            "撃っていない列の連鎖が勝手に走っている"
        );
    }

    /// **同じ曲を 2 回書き出すと同じ音になる** (§4 の byte 一致の前提)。
    /// 乱数は `f(seed, 発火拍)` の純ハッシュで、走行位置は `Song` に残らない
    /// (§1.4) ので、起点が同じなら遷移列も同じでなければならない。
    #[test]
    fn 書き出しは何度走らせても同じ遷移列になる() {
        // `Any` = 抽選を通る種別。相関のある状態を持ってしまうと 2 回目がズレる。
        let mut song = chained_song();
        song.scenes[0].follow.a = FollowActionKind::Any;
        for cell in &mut song.tracks[0].session_clips {
            cell.launch.follow = FollowAction {
                enabled: true,
                a: FollowActionKind::Any,
                chance_a: 50,
                b: FollowActionKind::PlayAgain,
                ..FollowAction::default()
            };
        }
        let a = export_walk(&song);
        let b = export_walk(&song);
        assert_eq!(a, b, "2 回目の書き出しが 1 回目と違う");
        assert!(
            a.iter().any(|s| s.0 != a[0].0),
            "遷移が 1 度も起きていない (再現性を確かめられていない)"
        );
    }

    /// **`Song` 側の主導権の変更 (undo / redo / 保存版へ戻す / recovery) が
    /// engine へ届く。** `project_id` の変化と Play の立ち上がりしか見ていないと、
    /// これらは音に一切反映されない (差し替え前のセルが鳴り続ける)。
    ///
    /// 同時に「行単位であること」も見る — 触っていない行の位相が飛んだら、
    /// 無関係な編集のたびに全部の音が飛ぶ。
    #[test]
    fn song_の主導権の変更は行単位で届く() {
        let mut song = two_rows();
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));
        let row2 = rt.rows().track_row(1).tail;

        // undo 相当: `Song` の主導権だけ別のセルへ差し替わる (Play も project 切替も無い)。
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 11 };
        step(&mut rt, &song, 1.0);
        assert_eq!(
            rt.rows().track_row(0).tail.cell_clip_id(),
            Some(11),
            "Song の差し替えが engine に届いていない"
        );
        assert_eq!(rt.rows().track_row(1).tail, row2, "触っていない行の位相が飛んだ");

        // アレンジへ戻す / 停止も同じ経路で届く。
        song.tracks[0].launcher = RowPlayback::Arranger;
        step(&mut rt, &song, 2.0);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger);
        song.tracks[0].launcher = RowPlayback::LauncherStopped;
        step(&mut rt, &song, 3.0);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent);
    }

    /// 行の器は曲の行数ぶんしか無い (`row_capacity`)。器が満杯の曲で「行を消して別の行を足す」が同じ
    /// `Song` で届いても、足した行はその buffer から鳴り、残った行は並びが変わっても走行状態を保つ
    /// (消えた行を落としてから足す)。
    #[test]
    fn 満杯の器で行の削除と追加が同時に届いても足した行がすぐ鳴る() {
        let mut song = two_rows();
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        let kept = rt.rows().track_row(1).tail;
        assert_eq!(kept.cell_clip_id(), Some(20));

        song.tracks.remove(0);
        let mut t3 = Track { id: 3, next_clip_id: 100, ..Track::default() };
        t3.session_clips.push(cell(30, 1, 4.0));
        t3.launcher = RowPlayback::Launcher { clip_id: 30 };
        song.tracks.push(t3);
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(0).tail, kept, "残った行の走行状態が変わった");
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(30), "足した行が同じ buffer で鳴らない");
    }

    /// 行の並びを入れ替えても (逆順)、走行状態は行について回る (作り直すと撃ち直しで起点が今の拍へずれる)。
    #[test]
    fn 行の並びを入れ替えても走行状態は行について回る() {
        let mut song = two_rows();
        let mut t3 = Track { id: 3, next_clip_id: 100, ..Track::default() };
        t3.session_clips.push(cell(30, 1, 4.0));
        song.tracks.push(t3);
        for (track, clip_id) in song.tracks.iter_mut().zip([10, 20, 30]) {
            track.launcher = RowPlayback::Launcher { clip_id };
        }
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        let before: Vec<RowPhase> = (0..3).map(|i| rt.rows().track_row(i).tail).collect();
        assert!(before.iter().all(|p| p.cell_clip_id().is_some()), "{before:?}");

        song.tracks.reverse();
        step(&mut rt, &song, 1.0);
        let after: Vec<RowPhase> = (0..3).map(|i| rt.rows().track_row(i).tail).collect();
        assert_eq!(after, before.into_iter().rev().collect::<Vec<_>>());
    }

    /// **発火の反響 (`LaunchCell` の直後に届く `LoadSong`) で位相が飛ばない。**
    /// GUI は操作を先に撃ってから `Song` を書くので、差分だけを見て撃ち直すと
    /// セルを撃つたびに必ず 1 回頭出しし直してしまう。
    #[test]
    fn 撃った直後の_load_song_は撃ち直しにならない() {
        let mut song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.5);
        let fired = rt.rows().track_row(0).tail;
        assert_eq!(fired.cell_clip_id(), Some(10), "撃てていない");

        // GUI がその操作を `Song` へ書き、off-thread compile のぶん遅れて届く。
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        step(&mut rt, &song, 1.0);
        assert_eq!(
            rt.rows().track_row(0).tail,
            fired,
            "反響で撃ち直しており、位相 (launch_beat) が飛んでいる"
        );
    }

    /// **操作とその反響が同じ buffer に届いても、量子化を待って 1 回だけ切り替わる。**
    /// GUI は `LaunchScene` の直後に `Song` (`LoadSong`) を書き、compile が 1 buffer に
    /// 収まると両方が同じ `update` で見える。旧実装は反響を先に見て即 seed し (量子化
    /// 無視で頭出し)、さらに予約が境界で発火してもう一度頭出ししていた
    /// (= シーン切り替えのたびに先頭 ~半小節が 2 回鳴る)。
    #[test]
    fn 同じ_buffer_に届いた操作と反響は量子化境界で_1_回だけ切り替わる() {
        let mut song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        rt.update(&song, &SongIndex::build(&song), span_at(0.0), LaunchQuantize::Bars(1), true);

        // 拍 1.0: 押下と、その反響 (`Song` 側が既に列 2 を撃った状態) が同時に届く。
        rt.push_request(LaunchRequest::Scene { scene_id: 2, pressed: true, immediate: false });
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 11 };
        song.tracks[1].launcher = RowPlayback::LauncherStopped;
        song.last_launched_scene_id = 2;
        rt.update(&song, &SongIndex::build(&song), span_at(1.0), LaunchQuantize::Bars(1), true);
        assert_eq!(
            rt.rows().track_row(0).tail,
            RowPhase::Arranger,
            "反響を先に見て量子化を待たずに撃っている"
        );

        // 拍 2.0 / 3.0 も待つ (毎 buffer 撃ち直していない)。
        rt.update(&song, &SongIndex::build(&song), span_at(2.0), LaunchQuantize::Bars(1), true);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger);
        rt.update(&song, &SongIndex::build(&song), span_at(3.0), LaunchQuantize::Bars(1), true);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger);

        // 拍 4.0 を含む buffer で切り替わり、位相の原点は境界そのもの。
        rt.update(&song, &SongIndex::build(&song), span_at(3.99), LaunchQuantize::Bars(1), true);
        let RowPhase::Cell { clip_id, launch_beat, .. } = rt.rows().track_row(0).tail else {
            panic!("境界で切り替わっていない")
        };
        assert_eq!(clip_id, 11);
        assert!((launch_beat - 4.0).abs() < 1e-9, "{launch_beat}");

        // 以降の buffer で頭出しし直さない (2 回目の再生が無い)。
        rt.update(&song, &SongIndex::build(&song), span_at(4.5), LaunchQuantize::Bars(1), true);
        rt.update(&song, &SongIndex::build(&song), span_at(5.0), LaunchQuantize::Bars(1), true);
        let RowPhase::Cell { launch_beat: later, .. } = rt.rows().track_row(0).tail else {
            panic!("セルを離した")
        };
        assert!((later - 4.0).abs() < 1e-9, "反響で撃ち直した: launch_beat {later}");
    }

    /// **鳴っているセルに後からフォローアクションを付けても効く。** 旧実装は `follow_at` を
    /// 撃った瞬間にしか張らず、走行中に「次のセル」を付けても撃ち直すまで一度も発火しなかった。
    #[test]
    fn 走行中に付けたフォローアクションは次の周期で発火する() {
        let mut song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        // 列 1 のセル 10 (4 拍、フォローなし) を拍 0 で撃つ。
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        // 拍 1.5: インスペクタで「1 周したら次のセル」を付ける (Song が更新される)。
        song.tracks[0].session_clips[0].launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        step(&mut rt, &song, 1.5);
        // 周期の起点は撃った拍 0 のまま → 拍 4.0 で発火し、隣のセル 11 へ。それまでは 10。
        step(&mut rt, &song, 3.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "早すぎる発火");
        step(&mut rt, &song, 3.99);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11), "次のセルへ行かない");
    }

    /// 起点から見て過去の周期に張らない: 拍 5 (2 周目の途中) で付けたら発火は拍 8。
    #[test]
    fn 走行中に付けたフォローアクションは過去の拍に暴発しない() {
        let mut song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        step(&mut rt, &song, 4.5);
        song.tracks[0].session_clips[0].launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        step(&mut rt, &song, 5.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "拍 4.0 (過去) に暴発");
        step(&mut rt, &song, 7.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));
        step(&mut rt, &song, 7.99);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11), "拍 8.0 で発火しない");
    }

    /// 列 (シーン) のフォローアクションも同じ: 撃った後に付けても次の周期で列が進む。
    #[test]
    fn 走行中に付けた列のフォローアクションは次の周期で発火する() {
        let mut song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));

        // 拍 1.0: 列 1 に「1 周したら次の列」を付ける。
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        step(&mut rt, &song, 1.0);
        step(&mut rt, &song, 3.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "早すぎる発火");
        // 最長セル 4 拍 → 拍 4.0 で列 2 へ (track 1 は 11、列 2 が空の track 2 は停止)。
        step(&mut rt, &song, 3.99);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11), "次の列へ行かない");
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);
    }

    /// 折り返した後に列のフォロー設定を変えても、周期は折り返した先の拍で数え続ける。
    #[test]
    fn 折り返した後に設定を変えても列のフォローアクションは遅れない() {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction { enabled: true, linked: false, a: FollowActionKind::Next, chance_a: 100, ..FollowAction::default() };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);
        step(&mut rt, &song, 3.0);
        rt.on_transport_jump(-2.0); // 拍 3 → 1。4 拍の周期は拍 2 で終わる。
        song.scenes[0].follow.b = FollowActionKind::Stop;
        step(&mut rt, &song, 1.0);
        step(&mut rt, &song, 1.99);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11), "列 2 へ移る");
    }

    /// 列のフォローアクションが無音のまま回るだけなら曲末で止め、空の列をたどった先でもセルが鳴るなら止めない。
    #[test]
    fn 列のフォローアクションは_行き着く先にセルがあるときだけ鳴り出す予定に数える() {
        let goes = |to| FollowActionKind::Jump { scene_id: to };
        let follow = |a, b, chance_a| FollowAction { enabled: true, linked: false, a, b, chance_a, ..FollowAction::default() };
        let always = |a| follow(a, FollowActionKind::NoAction, 100);
        let linked = FollowAction { linked: true, ..always(goes(1)) };
        // 列 1 だけにセルがあり、空の列 3 を撃つ。(列 3 の設定, 列 4 の設定, 数えるか)
        let cases = [
            (always(FollowActionKind::PlayAgain), always(goes(1)), false),
            (always(goes(4)), always(goes(3)), false),
            (always(goes(4)), always(goes(1)), true),
            (follow(goes(4), goes(1), 90), always(goes(3)), true),
            // 空の列は長さを持たないので、Linked のフォローは発火しない。
            (always(goes(4)), linked, false),
            (always(goes(1)), FollowAction::default(), true),
        ];
        for (k, (third, fourth, counts)) in cases.into_iter().enumerate() {
            let mut song = two_rows();
            song.tracks[0].session_clips.pop();
            song.scenes.extend([Scene::new(3), Scene::new(4)]);
            (song.scenes[2].follow, song.scenes[3].follow) = (third, fourth);
            let mut rt = LauncherRuntime::for_song(&song);
            step(&mut rt, &song, 0.0);
            rt.push_request(LaunchRequest::Scene { scene_id: 3, pressed: true, immediate: false });
            step(&mut rt, &song, 0.0);
            assert_eq!(rt.any_cell_playing_or_due(&song, &SongIndex::build(&song)), counts, "{k}");
        }
    }

    /// 列を回り続けるだけで、セルの予約が量子化の境目より先に毎回取り消されるなら、鳴り出す予定に数えない (数えると、無音の
    /// まま曲末で止まらない)。いつか鳴る組み合わせは、鳴るまで数え続ける。
    #[test]
    fn 境目より先に毎回取り消される予約は_鳴り出す予定に数えない() {
        let follow = |to, time_beats| FollowAction {
            enabled: true,
            linked: false,
            a: FollowActionKind::Jump { scene_id: to },
            chance_a: 100,
            time_beats,
            ..FollowAction::default()
        };
        let bar = LaunchQuantize::Bars(1);
        // (列 1 のセルの量子化, 列 1 の間隔, 列 3 の間隔, いつか鳴るか)
        let cases = [
            (bar, 2.0, 2.0, false),
            (bar, 1.0, 3.0, false),
            (bar, 1.0, 2.0, true),
            (bar, 4.0, 2.0, true),
            (LaunchQuantize::Global, 2.0, 2.0, true),
            (LaunchQuantize::Note { div: 2, triplet: false }, 2.0, 2.0, true),
            (LaunchQuantize::Note { div: 2, triplet: false }, 1.0, 1.0, false),
            (LaunchQuantize::Note { div: 2, triplet: false }, 1.0, 3.0, false),
        ];
        for (quantize, first, third, sounds) in cases {
            let mut song = two_rows();
            song.tracks[0].session_clips.pop();
            song.tracks[1].session_clips.clear();
            song.tracks[0].session_clips[0].launch.quantize = quantize;
            song.scenes.push(Scene::new(3));
            (song.scenes[0].follow, song.scenes[2].follow) = (follow(3, first), follow(1, third));
            let index = SongIndex::build(&song);
            let mut rt = LauncherRuntime::for_song(&song);
            step(&mut rt, &song, 0.0);
            rt.push_request(LaunchRequest::Scene { scene_id: 3, pressed: true, immediate: false });
            let (mut beat, mut heard) = (0.0, false);
            while beat < 24.0 && !heard {
                let span = span_at(beat);
                rt.update(&song, &index, span, LaunchQuantize::Off, true);
                heard = rt.rows().track_row(0).tail.cell_clip_id().is_some();
                assert_eq!(rt.any_cell_playing_or_due(&song, &index), sounds, "{quantize:?} {first} {third}: {beat} 拍");
                beat = span.end_beat();
            }
            assert_eq!(heard, sounds, "{quantize:?} {first} {third}");
        }
    }

    /// r.md #161: 全体 off の間はクリップのフォローアクションが発火せず、セルは撃った位相のまま回り続ける。
    /// on に戻すと、撃った拍からの格子の **次の境界** で 1 回だけ発火する (戻した瞬間にも、過ぎた回数ぶんにも
    /// 撃たない)。
    #[test]
    fn 全体_off_の間クリップのフォローアクションは発火せず_on_で次の境界から再開する() {
        let mut song = two_rows();
        song.tracks[0].session_clips[0].launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        let launched = rt.rows().track_row(0).tail;
        assert_eq!(launched.cell_clip_id(), Some(10));

        rt.set_follow_enabled(false);
        // 拍 4.0 / 8.0 の発火を 2 回見送る。位相 (撃った拍) も変わらない = 同じセルがループし続ける。
        for beat in [3.99, 4.5, 7.99, 8.5] {
            step(&mut rt, &song, beat);
            assert_eq!(rt.rows().track_row(0).tail, launched, "off の間に遷移した (拍 {beat})");
        }

        rt.set_follow_enabled(true);
        // 戻した直後 (拍 9〜11) は鳴らしたまま。見送った 2 回ぶんをここで撃たない。
        for beat in [9.0, 10.0, 11.5] {
            step(&mut rt, &song, beat);
            assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "境界の前に発火した (拍 {beat})");
        }
        // 次の境界 = 拍 12.0 (撃った拍 0 から 4 拍の格子) で隣のセルへ。
        step(&mut rt, &song, 11.99);
        let next = rt.rows().track_row(0).tail;
        assert_eq!(next.cell_clip_id(), Some(11), "on に戻しても再開しない");
        assert!((cell_launch_beat(next) - 12.0).abs() < 1e-9, "格子からずれた: {next:?}");
    }

    /// r.md #161: 列 (シーン) のフォローアクションも同じ規則で止まり、同じ格子で再開する。
    #[test]
    fn 全体_off_の間列のフォローアクションは発火せず_on_で次の境界から再開する() {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);
        let rows = |rt: &LauncherRuntime| (rt.rows().track_row(0).tail, rt.rows().track_row(1).tail);
        let launched = rows(&rt);
        assert_eq!((launched.0.cell_clip_id(), launched.1.cell_clip_id()), (Some(10), Some(20)));

        rt.set_follow_enabled(false);
        for beat in [3.99, 4.5, 7.99] {
            step(&mut rt, &song, beat);
            assert_eq!(rows(&rt), launched, "off の間に列が進んだ (拍 {beat})");
        }

        rt.set_follow_enabled(true);
        step(&mut rt, &song, 8.5);
        step(&mut rt, &song, 11.0);
        assert_eq!(rows(&rt), launched, "境界の前に列が進んだ");
        // 拍 12.0 で列 2 へ (track 1 は 11、列 2 が空の track 2 は停止)。
        step(&mut rt, &song, 11.99);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11), "on に戻しても列が進まない");
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);
    }

    /// r.md #131: 無効トラックの行はランチャーの行に居ない — 鳴っていたセルは無効にした瞬間に止まり、
    /// セルを撃っても列を撃っても鳴らず、有効に戻しても勝手に鳴り出さない (GUI は無効化で主導権を停止へ落とす)。
    #[test]
    fn 無効トラックの行は撃てず列にも掴まれず戻しても鳴り出さない() {
        let mut song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 2, 20, true);
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20), "対照: 有効なら鳴る");

        song.set_tracks_enabled(&[2], false);
        step(&mut rt, &song, 0.1);
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), None, "無効にした瞬間に止まる");

        press(&mut rt, 2, 20, true);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.2);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "有効な行は列で鳴る");
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), None, "無効な行は撃っても列でも鳴らない");

        song.set_tracks_enabled(&[2], true);
        for beat in [0.3, 0.4, 4.5] {
            step(&mut rt, &song, beat);
            assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), None, "拍 {beat}: 戻しても勝手に鳴り出さない");
        }
    }

    #[test]
    fn 空セルの列を撃つと行は停止する() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);

        rt.push_request(LaunchRequest::Scene { scene_id: 2, pressed: true, immediate: false });
        step(&mut rt, &song, 0.1);

        // 列 2 にセルを持つ track 1 は鳴る。
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11));
        // 列 2 が空の track 2 は **停止** (アレンジへは戻らない、Q11)。
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);
        assert_eq!(rt.rows().track_row(1).head, RowPhase::Arranger, "切り替え前はアレンジ");
    }

    /// 撃ったセルは**何周でもループし続ける**。1 周ぶん進めても供給元が
    /// セルのまま / 位相が巻き戻ることを、実際に buffer を刻んで確かめる。
    #[test]
    fn 撃ったセルは周回してもループし続ける() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "撃った直後");

        // 4 拍セルを 3 周ぶん (12 拍) 刻む。位相は毎回 [0,4) に収まる。
        let mut beat = 0.0;
        let mut seen_wrap = 0;
        let mut prev_eff = 0.0;
        while beat < 12.0 {
            beat += 0.25;
            step(&mut rt, &song, beat);
            let src = rt.rows().track_row(0);
            let phase = src.tail;
            assert_eq!(phase.cell_clip_id(), Some(10), "拍 {beat} でセルを離した");
            let eff = phase.effective_beat(beat).expect("鳴っている");
            assert!((0.0..4.0).contains(&eff), "拍 {beat} の位相が窓の外: {eff}");
            if eff < prev_eff {
                seen_wrap += 1;
            }
            prev_eff = eff;
        }
        assert!(seen_wrap >= 2, "3 周ぶん進めたのに巻き戻りが {seen_wrap} 回");
    }

    #[test]
    fn 撃つと量子化境界まで待ってから切り替わる() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        rt.update(&song, &SongIndex::build(&song), span_at(0.0), LaunchQuantize::Bars(1), true);

        // 拍 1.0 で押す → 1 小節量子化 (4/4 = 4 拍) なので発火は拍 4.0。
        press(&mut rt, 1, 10, true);
        rt.update(&song, &SongIndex::build(&song), span_at(1.0), LaunchQuantize::Bars(1), true);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger, "まだ鳴らない");

        // 拍 3.99 の buffer は 4.0 を含む → その buffer の途中で切り替わる。
        rt.update(&song, &SongIndex::build(&song), span_at(3.99), LaunchQuantize::Bars(1), true);
        let src = rt.rows().track_row(0);
        assert_eq!(src.head, RowPhase::Arranger);
        assert_eq!(src.tail.cell_clip_id(), Some(10));
        // 拍 4.0 = buffer 先頭から 0.01 拍 = 240 sample。
        assert!((239..=241).contains(&src.switch_frame), "{}", src.switch_frame);
        // 位相の原点は buffer 先頭ではなく **量子化境界そのもの**。
        let RowPhase::Cell { launch_beat, .. } = src.tail else {
            panic!("セルになっていない")
        };
        assert!((launch_beat - 4.0).abs() < 1e-9, "{launch_beat}");
    }

    #[test]
    fn legato_は前のセルの位相を引き継ぐ() {
        let mut song = two_rows();
        song.tracks[0].session_clips[1].launch.legato = true;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);

        // セル 10 を拍 0 で撃つ。
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        // 拍 2.5 で legato のセル 11 へ乗り換える。
        press(&mut rt, 1, 11, true);
        step(&mut rt, &song, 2.5);

        let tail = rt.rows().track_row(0).tail;
        assert_eq!(tail.cell_clip_id(), Some(11));
        // 位相が保たれる = 実効拍は乗り換え前と同じ 2.5。
        assert_eq!(tail.effective_beat(2.5), Some(2.5));

        // legato でなければ頭から鳴り直す。
        song.tracks[0].session_clips[1].launch.legato = false;
        let mut rt2 = LauncherRuntime::for_song(&song);
        step(&mut rt2, &song, 0.0);
        press(&mut rt2, 1, 10, true);
        step(&mut rt2, &song, 0.0);
        press(&mut rt2, 1, 11, true);
        step(&mut rt2, &song, 2.5);
        assert_eq!(rt2.rows().track_row(0).tail.effective_beat(2.5), Some(0.0));
    }

    #[test]
    fn ワンショットはセル終端で止まる() {
        let mut song = two_rows();
        song.tracks[0].session_clips[0].launch.looping = false;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        // 4 拍セルなので拍 4.0 で終わる。
        step(&mut rt, &song, 3.99);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent);
        assert_eq!(rt.rows().track_row(0).head.cell_clip_id(), Some(10), "終端までは鳴る");
    }

    #[test]
    fn 停止から再生すると保存した状態から鳴り直す() {
        let mut song = two_rows();
        // ユーザーが最後に撃った状態を Song が持っている (§1.4)。
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 11 };
        song.tracks[1].launcher = RowPlayback::LauncherStopped;

        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11));
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);

        // 走行中に別のセルへ移っても…
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        // 再生し直す (= reseed) と Song の状態へ戻る。
        rt.arm_reseed();
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(11));
    }

    #[test]
    fn 消えたセルを指す主導権は停止に落ちる() {
        let mut song = two_rows();
        // 実在しない clip_id (= GUI 側で消されたセル)。engine は信頼境界。
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 999 };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        assert_eq!(
            rt.rows().track_row(0).tail,
            RowPhase::Silent,
            "Arranger へ戻すとアレンジのクリップが黙って鳴り出す"
        );
    }

    #[test]
    fn アレンジへ返すと主導権が戻る() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        assert!(rt.rows().track_row(0).tail.cell_clip_id().is_some());

        rt.push_request(LaunchRequest::AllToArranger);
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger);
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Arranger);
    }

    #[test]
    fn gate_は離すと止まり_toggle_は押し直すと止まる() {
        let mut song = two_rows();
        song.tracks[0].session_clips[0].launch.mode = LaunchMode::Gate;
        song.tracks[1].session_clips[0].launch.mode = LaunchMode::Toggle;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);

        press(&mut rt, 1, 10, true);
        press(&mut rt, 2, 20, true);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));

        // Gate: 離すと止まる / Toggle: 離しても鳴り続ける。
        press(&mut rt, 1, 10, false);
        press(&mut rt, 2, 20, false);
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent);
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));

        // Toggle: もう一度押すと止まる。
        press(&mut rt, 2, 20, true);
        step(&mut rt, &song, 2.0);
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);
    }

    /// 停止中の Toggle は「鳴っているセルをもう一度押した」ではない。
    ///
    /// 走行状態は停止で消えない (計画書 §0) ので `phase` は `Cell` のまま残る。
    /// それを Toggle の押し直しと読むと停止予約になり、▶ を押しても **その行だけ
    /// 1 回鳴らない**。GUI (`AppData::launch_cell`) と対で直す必要があるので、
    /// 片側だけ戻ると静かに再発する。
    #[test]
    fn 停止中の_toggle_は止めずに撃ち直す() {
        let mut song = two_rows();
        song.tracks[1].session_clips[0].launch.mode = LaunchMode::Toggle;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 2, 20, true);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));

        // Space で停止 → 同じセルの ▶ を押す (`playing == false` で届く)。
        press(&mut rt, 2, 20, true);
        rt.update(&song, &SongIndex::build(&song), span_at(1.0), LaunchQuantize::Off, false);
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));
    }

    /// **停止中に撃っても Launch の量子化に従う** (アレンジの再生と同じ格子)。
    /// 以前は停止中だけ量子化を素通しして止まっていた位置から鳴らしていたため、
    /// 小節の途中で止めて撃ったセルの小節頭だけ曲の小節線から外れ、後から再生中に
    /// 撃ったセル (= 小節線に量子化される) と揃わなかった。
    #[test]
    fn 停止中に撃っても量子化境界まで待つ() {
        let song = two_rows();
        let q = LaunchQuantize::Bars(1);
        let mut rt = LauncherRuntime::for_song(&song);
        rt.update(&song, &SongIndex::build(&song), span_at(1.0), q, false);
        // 小節の途中 (1.0 拍) で止まった状態で撃つ = 同じ buffer で Play が始まる。
        press(&mut rt, 1, 10, true);
        rt.update(&song, &SongIndex::build(&song), span_at(1.0), q, false);
        // 境界までは元の供給元 (アレンジ) のまま = 再生中に撃ったときと同じ。
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Arranger, "小節の途中で鳴った");
        rt.update(&song, &SongIndex::build(&song), span_at(4.0), q, true);
        let tail = rt.rows().track_row(0).tail;
        assert_eq!(tail.cell_clip_id(), Some(10));
        let RowPhase::Cell { launch_beat, .. } = tail else { panic!("{tail:?}") };
        assert!((launch_beat - 4.0).abs() < 1e-9, "原点が小節頭でない: {launch_beat}");
    }

    /// **再生開始時の撃ち直し (`Song` の主導権から seed) も同じ量子化に乗る。**
    /// 小節の途中から Space で再生すると、そのセルは次の小節頭まで無音で、
    /// 原点は小節頭に置かれる。
    #[test]
    fn 再生開始の撃ち直しも量子化境界まで待つ() {
        let mut song = two_rows();
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        let q = LaunchQuantize::Bars(1);
        let mut rt = LauncherRuntime::for_song(&song);
        rt.update(&song, &SongIndex::build(&song), span_at(1.0), q, true);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent, "小節の途中で鳴った");
        rt.update(&song, &SongIndex::build(&song), span_at(4.0), q, true);
        let tail = rt.rows().track_row(0).tail;
        let RowPhase::Cell { clip_id, launch_beat, .. } = tail else { panic!("{tail:?}") };
        assert_eq!(clip_id, 10);
        assert!((launch_beat - 4.0).abs() < 1e-9, "原点が小節頭でない: {launch_beat}");

        // 小節頭から再生すればその buffer で鳴る (待たない)。
        let mut rt = LauncherRuntime::for_song(&song);
        rt.update(&song, &SongIndex::build(&song), span_at(8.0), q, true);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));
    }

    /// Q9 の前提: **同じプロジェクトから 2 回走らせたら遷移が完全に一致する**。
    /// フォローアクションの抽選と `Any` の選択が走行状態を持っていたらここで落ちる。
    #[test]
    fn 同じ状態から二度走らせると遷移が一致する() {
        let mut song = two_rows();
        // 両セルに「50% で Any / 50% で Next」のフォローアクションを付ける
        // (1 周ごとに発火 = 走査中に何度も抽選が走る)。
        for c in &mut song.tracks[0].session_clips {
            c.launch.follow = FollowAction {
                enabled: true,
                a: FollowActionKind::Any,
                b: FollowActionKind::Next,
                chance_a: 50,
                ..FollowAction::default()
            };
        }
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };

        let run = || {
            let mut rt = LauncherRuntime::for_song(&song);
            let mut trace = Vec::new();
            let mut beat = 0.0;
            for _ in 0..2000 {
                rt.update(&song, &SongIndex::build(&song), span_at(beat), LaunchQuantize::Off, true);
                trace.push(rt.rows().track_row(0).tail);
                beat += f64::from(FRAMES) * f64::from(BPM) / (60.0 * f64::from(SR));
            }
            trace
        };
        let a = run();
        let b = run();
        assert_eq!(a, b, "同じ状態から 2 回走らせて遷移が違う = 書き出しが再現しない");
        // 実際にセルを行き来している (= 抽選が効いている) ことも確認する。
        let ids: std::collections::HashSet<Option<u32>> =
            a.iter().map(|p| p.cell_clip_id()).collect();
        assert!(ids.len() >= 2, "フォローアクションが 1 度も動いていない: {ids:?}");
    }

    #[test]
    fn フォローアクションで空の列へ飛ぶと停止する() {
        let mut song = two_rows();
        // track 2 は列 1 にしかセルが無い。列 2 へ Jump させる。
        song.tracks[1].session_clips[0].launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Jump { scene_id: 2 },
            chance_a: 100,
            ..FollowAction::default()
        };
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));
        // 4 拍セルなので拍 4.0 でフォローアクションが発火する。
        step(&mut rt, &song, 3.99);
        assert_eq!(rt.rows().track_row(1).tail, RowPhase::Silent);
    }

    /// **飛び先セルに独自の量子化があってもフォローアクションは 1 度で進む。**
    ///
    /// 予約を置いた時点でフォロータイマーを畳まないと、次の buffer でも
    /// `follow_at` (過去の拍) が最小値として選ばれ続け、予約は毎回 1 つ先の境界へ
    /// 逃げる = 元のセルを永久にループする。計画書 §2.3 の「セル自身の quantize には
    /// 従う」経路そのものが死ぬ。
    #[test]
    fn 量子化のある飛び先へでもフォローアクションは進む() {
        let mut song = two_rows();
        // 飛び先 (列 2 のセル) だけ 1 小節量子化。
        song.tracks[0].session_clips[1].launch.quantize = LaunchQuantize::Bars(1);
        // 発火を境界からずらす (Unlinked 1.5 拍) — ここが境界に乗ると
        // `at == fire` になって待ちが発生せず、この欠陥を踏まない。
        song.tracks[0].session_clips[0].launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            linked: false,
            time_beats: 1.5,
            ..FollowAction::default()
        };
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };

        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        // 拍 1.5 でフォローが解決し、飛び先の量子化境界 (拍 4.0) へ予約される。
        step(&mut rt, &song, 1.49);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10), "境界までは元のセル");

        // 拍 4.0 の buffer で実際に乗り換わる。
        step(&mut rt, &song, 3.99);
        let tail = rt.rows().track_row(0).tail;
        assert_eq!(tail.cell_clip_id(), Some(11), "予約が毎 buffer 先へ逃げている");
        let RowPhase::Cell { launch_beat, .. } = tail else { panic!("セルでない") };
        assert!((launch_beat - 4.0).abs() < 1e-9, "{launch_beat}");
    }

    /// **列の連鎖の発火拍は buffer の切り方に依存しない。**
    ///
    /// `Go` の分岐だけ発火拍を渡さずに解き直すと buffer 先頭へ丸められ、遷移ごとに
    /// 最大 1 buffer ぶん前へずれる。丸め量が device buffer size 依存なので、
    /// live と書き出しでシーンの切り替わる位置が食い違う (Q9 が破れる)。
    #[test]
    fn シーンの連鎖は_buffer_境界へ丸められない() {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        // 4 拍セル / Linked ×1 → 列の遷移は拍 4.0。buffer 先頭は 3.99 なので、
        // 丸めていれば `launch_beat` が 3.99 になる。
        step(&mut rt, &song, 3.99);
        let tail = rt.rows().track_row(0).tail;
        assert_eq!(tail.cell_clip_id(), Some(11), "列 2 へ移っていない");
        let RowPhase::Cell { launch_beat, .. } = tail else { panic!("セルでない") };
        assert!((launch_beat - 4.0).abs() < 1e-9, "buffer 先頭へ丸められた: {launch_beat}");
    }

    /// **列の占有判定はマスター行 (`song_lanes`) のセルも数える。**
    ///
    /// 数えないと「マスター行にしかセルの無い列」が空列と判定され、Q13 の
    /// 「空セルに区切られた塊」がそこで途切れる → `Next` がその列を飛ばす。
    #[test]
    fn 列の占有判定はマスター行のセルを数える() {
        let mut song = two_rows();
        // 列 2 は通常トラックには無く、**マスター行のレーンにだけ**セルがある。
        song.tracks[0].session_clips.remove(1);
        let mut lane = AutomationLane::new(
            AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume),
            0.5,
        );
        lane.id = 1;
        lane.session_clips.push(SessionAutomationClip {
            scene_id: 2,
            clip: AutomationClip { id: 50, length_beats: 4.0, ..AutomationClip::default() },
            launch: LaunchSettings::default(),
        });
        song.song_lanes.push(lane);
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };

        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

        // 拍 4.0 で列 1 → 列 2。列 2 に居るのはマスター行のセルだけ。
        step(&mut rt, &song, 3.99);
        assert_eq!(
            rt.rows().master_rows().lane(0).tail.cell_clip_id(),
            Some(50),
            "マスター行の列が空列扱いされて Next に飛ばされた"
        );
        // 列 2 にセルを持たない通常トラック行は停止 (Q11)。
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent);
    }

    /// **全停止 / 全行アレンジ復帰は列の連鎖も終わらせる。**
    /// 残すと、止めたはずの全行が `scene.at` に到達した瞬間に勝手に鳴り出す。
    #[test]
    fn 全停止と全行アレンジ復帰は列の連鎖を解除する() {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        for req in [LaunchRequest::StopAll { immediate: false }, LaunchRequest::AllToArranger] {
            let mut rt = LauncherRuntime::for_song(&song);
            step(&mut rt, &song, 0.0);
            rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
            step(&mut rt, &song, 0.0);
            assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

            rt.push_request(req);
            step(&mut rt, &song, 1.0);
            let stopped = rt.rows().track_row(0).tail;

            // 列の連鎖が生きていれば拍 4.0 で列 2 が撃たれて鳴り出す。
            step(&mut rt, &song, 3.99);
            assert_eq!(
                rt.rows().track_row(0).tail,
                stopped,
                "{req:?} の後に列のフォローアクションが勝手に鳴り出した"
            );
        }
    }

    /// r.md #148: **停止中の「アレンジへ戻す」/ 行の停止は量子化を待たずにその buffer で効く。**
    /// 境界に置くと拍が進まないので再生を始めるまで発火せず、表示も変わらなかった。
    #[test]
    fn 停止中のアレンジ復帰と停止はその場で効く() {
        let song = two_rows();
        let reqs = [
            (LaunchRequest::RowToArranger { key: RowKey::track(1), when: ArrangerReturn::Quantized }, RowPhase::Arranger),
            (LaunchRequest::AllToArranger, RowPhase::Arranger),
            (LaunchRequest::StopRow { key: RowKey::track(1), immediate: false }, RowPhase::Silent),
            (LaunchRequest::StopAll { immediate: false }, RowPhase::Silent),
        ];
        for (req, want) in reqs {
            let mut rt = LauncherRuntime::for_song(&song);
            step(&mut rt, &song, 0.0);
            press(&mut rt, 1, 10, true);
            step(&mut rt, &song, 0.0);
            assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));

            // 小節の途中で止めた (global 量子化 = 1 小節なら次の境界は 4.0)。
            rt.push_request(req);
            let index = SongIndex::build(&song);
            rt.update(&song, &index, span_at(1.5), LaunchQuantize::Bars(1), false);
            assert_eq!(rt.rows().track_row(0).tail, want, "停止中の {req:?} が境界待ちになった");
        }
    }

    /// **1 行だけの停止では列の連鎖を解除しない。**
    /// 他の行はまだその列を鳴らしているので、列としてはまだ走っている。
    #[test]
    fn 一行だけの停止は列の連鎖を解除しない() {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);

        rt.push_request(LaunchRequest::StopRow { key: RowKey::track(2), immediate: false });
        step(&mut rt, &song, 1.0);
        step(&mut rt, &song, 3.99);
        assert_eq!(
            rt.rows().track_row(0).tail.cell_clip_id(),
            Some(11),
            "track 2 を止めただけで列の連鎖まで消えた"
        );
    }

    /// **再生開始 (reseed) は列の起点も `Song` から張り直す。**
    ///
    /// 行だけ撃ち直して列の走行状態を残すと、「どこで停止したか」で
    /// 次の列へ移るまでの拍が変わる (= 同じ起点から始まらない、§1.4)。
    /// 起点の SSoT は `Song.last_launched_scene_id` (`0` = 未発火)。
    #[test]
    fn 再生し直すと列の連鎖は保存した起点から張り直す() {
        let mut song = two_rows();
        song.scenes[0].follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            ..FollowAction::default()
        };
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        song.tracks[1].launcher = RowPlayback::Launcher { clip_id: 20 };

        // (a) 未発火 (`0`) なら、前の再生で armed だった連鎖は持ち越さない。
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0); // scene.at = 4.0
        rt.arm_reseed();
        step(&mut rt, &song, 0.0);
        step(&mut rt, &song, 3.99);
        assert_eq!(
            rt.rows().track_row(0).tail.cell_clip_id(),
            Some(10),
            "捨てたはずの列の連鎖が停止 → 再生を跨いで生き残った"
        );

        // (b) 撃った列が保存されていれば、reseed 拍を起点に同じ連鎖を辿る。
        song.last_launched_scene_id = 1;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        step(&mut rt, &song, 3.99);
        assert_eq!(
            rt.rows().track_row(0).tail.cell_clip_id(),
            Some(11),
            "last_launched_scene_id から列の連鎖が張り直されていない"
        );
    }

    /// **ワンショットが鳴り終わってもフォローアクションは効く。**
    ///
    /// 「鳴っている / いない」と「フォローの予定」は別の寿命。終端で予定ごと
    /// 捨てると、Unlinked の時間や Linked の倍率 2 以上が二度と発火せず、
    /// 行が無音のまま固まる (計画書 §2.3 と食い違う)。
    #[test]
    fn ワンショット終端の後もフォローアクションが発火する() {
        let mut song = two_rows();
        let c = &mut song.tracks[0].session_clips[0];
        c.clip.length_beats = 2.0;
        c.launch.looping = false;
        c.launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            linked: false,
            time_beats: 4.0,
            ..FollowAction::default()
        };
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };

        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        // 拍 2.0 でワンショットが終端 → 無音。
        step(&mut rt, &song, 1.99);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent);
        // 拍 4.0 のフォローアクションはまだ生きている。
        step(&mut rt, &song, 3.99);
        assert_eq!(
            rt.rows().track_row(0).tail.cell_clip_id(),
            Some(11),
            "終端で follow ごと捨てられた"
        );
    }

    /// **`LaunchMode::Repeat` は量子化の周期で撃ち直す** (型の doc が SSoT)。
    /// セル長で撃ち直していると、既定の `looping: true` のセルでは通常のループ再生と
    /// 音が完全に同じになり、Repeat を選んだことが音に現れない。
    #[test]
    fn repeat_は量子化の周期で撃ち直す() {
        let mut song = two_rows();
        let c = &mut song.tracks[0].session_clips[0];
        c.launch.mode = LaunchMode::Repeat;
        c.launch.quantize = LaunchQuantize::Note { div: 16, triplet: false }; // 0.25 拍

        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);

        let mut launches: Vec<f64> = Vec::new();
        let mut beat = 0.0;
        while beat < 1.0 {
            step(&mut rt, &song, beat);
            if let RowPhase::Cell { launch_beat, .. } = rt.rows().track_row(0).tail
                && launches.last().is_none_or(|b| (b - launch_beat).abs() > 1e-9)
            {
                launches.push(launch_beat);
            }
            beat += f64::from(FRAMES) * f64::from(BPM) / (60.0 * f64::from(SR));
        }
        // 1 拍の間に 1/16 (= 0.25 拍) 刻みで撃ち直る (拍 0 / .25 / .5 / .75 …)。
        // セル長 (4 拍) 周期に倒れていれば 1 回しか出ない。
        assert!(launches.len() >= 4, "撃ち直しの周期がセル長になっている: {launches:?}");
        for (i, b) in launches.iter().enumerate() {
            let want = 0.25 * i as f64;
            assert!((b - want).abs() < 1e-9, "{i} 回目が {b} (期待 {want})");
        }

        // 離すと撃ち直しが止まる (鳴っているセルはそのまま)。
        press(&mut rt, 1, 10, false);
        step(&mut rt, &song, beat);
        let held = rt.rows().track_row(0).tail;
        for _ in 0..40 {
            beat += f64::from(FRAMES) * f64::from(BPM) / (60.0 * f64::from(SR));
            step(&mut rt, &song, beat);
        }
        assert_eq!(rt.rows().track_row(0).tail, held, "離した後も撃ち直している");
    }

    /// **テンポ / 拍子レーンはランチャーの行にならない** (確定済み設計判断 1)。
    /// 握らせるとローンチ量子化のグリッドが自分に戻る循環になり、GUI と engine で
    /// 時間軸が食い違う。判定の SSoT は `AutomationTarget::accepts_launcher_cells`。
    #[test]
    fn テンポ拍子レーンは行として登録されない() {
        let mut song = two_rows();
        for (i, target) in
            [AutomationTarget::SongTempo, AutomationTarget::SongTimeSigNumerator].into_iter().enumerate()
        {
            let mut lane = AutomationLane::new(target, 120.0);
            lane.id = i as u32 + 1;
            lane.session_clips.push(SessionAutomationClip {
                scene_id: 1,
                clip: AutomationClip { id: 60 + i as u32, length_beats: 4.0, ..AutomationClip::default() },
                launch: LaunchSettings::default(),
            });
            lane.launcher = RowPlayback::Launcher { clip_id: 60 + i as u32 };
            song.song_lanes.push(lane);
        }
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        // 列を撃っても、保存された主導権があってもアレンジのまま。
        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.5);
        for i in 0..2 {
            assert_eq!(
                rt.rows().master_rows().lane(i).tail,
                RowPhase::Arranger,
                "テンポ / 拍子レーンをランチャーが握った"
            );
        }
    }

    /// **列の ▶ を離しても `LaunchMode` の意味は変わらない** (Gate は止まる)。
    /// 押下だけ処理して離しを捨てると、同じセルが「撃ち方によって止まらない」。
    #[test]
    fn 列の離しもセルの離しと同じに解釈される() {
        let mut song = two_rows();
        song.tracks[0].session_clips[0].launch.mode = LaunchMode::Gate;
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);

        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: true, immediate: false });
        step(&mut rt, &song, 0.0);
        assert_eq!(rt.rows().track_row(0).tail.cell_clip_id(), Some(10));
        // Gate でない track 2 は離しても鳴り続ける。
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));

        rt.push_request(LaunchRequest::Scene { scene_id: 1, pressed: false, immediate: false });
        step(&mut rt, &song, 1.0);
        assert_eq!(rt.rows().track_row(0).tail, RowPhase::Silent, "Gate が離しで止まらない");
        assert_eq!(rt.rows().track_row(1).tail.cell_clip_id(), Some(20));
    }

    /// **ループ折り返し / seek でセルの位相と予定が連続する** (`on_transport_jump`)。
    ///
    /// ここが効いていないと「たまに 1 周まるごと無音」「たまにフォローアクションが
    /// 二度と発火しない」という間欠症状で出る。呼び元 (engine のループ端 / seek) は
    /// 実機でしか通らないので、契約はここで固定する。
    #[test]
    fn トランスポートが跳んでも位相と予定が連続する() {
        let mut song = two_rows();
        song.tracks[0].session_clips[0].launch.follow = FollowAction {
            enabled: true,
            a: FollowActionKind::Next,
            chance_a: 100,
            linked: false,
            time_beats: 6.0,
            ..FollowAction::default()
        };
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        step(&mut rt, &song, 5.0);
        let before = rt.rows().track_row(0).tail.effective_beat(5.0).expect("鳴っている");

        // 4 拍のループが折り返した (playhead 5.0 → 1.0)。
        rt.on_transport_jump(-4.0);
        step(&mut rt, &song, 1.0);
        let after = rt.rows().track_row(0).tail.effective_beat(1.0).expect("跳んだ先で無音になった");
        assert!((after - before).abs() < 1e-9, "位相が飛んだ: {before} → {after}");

        // フォローアクションも同じ距離だけ手前へ来る (拍 6.0 → 2.0)。
        step(&mut rt, &song, 1.99);
        assert_eq!(
            rt.rows().track_row(0).tail.cell_clip_id(),
            Some(11),
            "跳び越されてフォローアクションが二度と発火しない"
        );
    }

    /// 4 拍のループを `laps` 周させ、各周の終わりに track 1 が鳴らしているセルを返す。
    /// buffer はループ長をちょうど割り切る (256 frame × 750 = 4 拍) — 巻き戻しの量が
    /// 毎周ぴったり -4 拍になり、フォローアクションの発火拍が毎周同じ値へ戻る条件。
    fn loop_walk(song: &Song, laps: usize) -> Vec<Option<u32>> {
        const BUFFERS_PER_LAP: u32 = 750;
        let index = SongIndex::build(song);
        let bpf = BufferSpan::new(0.0, BPM, SR, 256).beats_per_frame;
        let mut rt = LauncherRuntime::for_song(song);
        rt.arm_reseed();
        let mut out = Vec::new();
        for _ in 0..laps {
            for k in 0..BUFFERS_PER_LAP {
                let beat = f64::from(k * 256) * bpf;
                rt.update(song, &index, BufferSpan::new(beat, BPM, SR, 256), LaunchQuantize::Off, true);
            }
            rt.on_transport_jump(-4.0);
            out.push(rt.rows().track_row(0).tail.cell_clip_id());
        }
        out
    }

    /// r.md #155: **ループ再生でも「ランダム」は周回ごとに引き直される。**
    ///
    /// 乱数を「発火した song 拍」だけから引くと、ループで巻き戻るたびに同じ拍で
    /// 発火する = 毎周同じ目が出る。`Any` が自分自身を引いたセルは二度と動かない
    /// (行によって「ずっと同じセルのまま」になる)。
    #[test]
    fn ループ再生でもランダムのフォローアクションは周回ごとに引き直す() {
        let any = FollowAction { enabled: true, a: FollowActionKind::Any, ..FollowAction::default() };
        // セル側 (行のフォローアクション)。
        let mut song = two_rows();
        for cell in &mut song.tracks[0].session_clips {
            cell.launch.follow = any.clone();
        }
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        let walk = loop_walk(&song, 34);
        let settled = &walk[2..];
        assert!(
            settled.contains(&Some(10)) && settled.contains(&Some(11)),
            "セルの Any が同じセルに張り付いた: {walk:?}"
        );

        // 列側 (シーンのフォローアクション)。両方の列にセルを持つ track 1 で見る。
        let mut song = two_rows();
        for scene in &mut song.scenes {
            scene.follow = any.clone();
        }
        song.tracks[0].launcher = RowPlayback::Launcher { clip_id: 10 };
        song.last_launched_scene_id = 1;
        let walk = loop_walk(&song, 34);
        let settled = &walk[2..];
        assert!(
            settled.contains(&Some(10)) && settled.contains(&Some(11)),
            "列の Any が同じ列に張り付いた: {walk:?}"
        );
    }

    #[test]
    fn プロジェクトが変わると走行状態を捨てる() {
        let song = two_rows();
        let mut rt = LauncherRuntime::for_song(&song);
        step(&mut rt, &song, 0.0);
        press(&mut rt, 1, 10, true);
        step(&mut rt, &song, 0.0);
        assert!(rt.rows().track_row(0).tail.cell_clip_id().is_some());

        // 別 project (track_id / clip.id は 1 から採り直される)。
        let mut other = two_rows();
        other.project_id = 99;
        step(&mut rt, &other, 0.0);
        assert_eq!(
            rt.rows().track_row(0).tail,
            RowPhase::Arranger,
            "前 project の走行状態が同じ id で継続してはいけない"
        );
    }
}
