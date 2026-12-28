//! 焼き込み (Bounce In Place / Bounce with FX / `J` Glue) が Song に対して行う操作
//! (`docs/plan_audio_clip.md` §3.8 / `docs/plan_glue_bake.md`)。engine の offline render が **どの段まで描くか**
//! ([`crate::protocol::RenderScope`]) と、描いた WAV を **どこへ置くか** の対応をここが持つ:
//!
//! - Bounce In Place / Glue: `RenderScope::Sources` (素材の音) を元のトラックのクリップへ戻す。再生時に
//!   トラックの device / フェーダー / master をもう一度通る。音声入力も持つ楽器が主役なら、その楽器までを
//!   通して焼き、楽器の直後から流す ([`BakeRoute`])。
//! - Bounce with FX: `RenderScope::PostFx` (device チェーンを通した音) を新しいトラックに置き、焼いた元クリップを
//!   mute する ([`Song::place_bounce_with_fx`])。PostFx 点から後ろ (フェーダーと、そこから先の配線) は
//!   焼かずに元トラックから写す。
//!
//! wire に載らないロジックだけを持つ (`common/build.rs` の `WIRE_SOURCES` 対象外)。

use std::collections::{HashMap, HashSet};

use super::*;

/// engine が書いた焼き込み WAV 1 本。
#[derive(Debug, Clone, PartialEq)]
pub struct BakedWav {
    pub path: AudioSourcePath,
    /// render したサンプルレート (= engine のレート)。
    pub sample_rate: u32,
    /// 実際に書かれた長さ (減衰 tail を含む)。
    pub frames: u64,
}

/// `d` (Parallel の中も含む) に `pick` が居るか。`live_only` なら bypass 中の device を数えない。
fn holds_plugin(d: &Device, live_only: bool, pick: fn(&PluginInstance) -> bool) -> bool {
    if live_only && d.bypassed() {
        return false;
    }
    match d {
        Device::Plugin(p) => pick(p),
        Device::Native(_) => false,
        Device::Parallel(r) => r.chains.iter().flat_map(|c| &c.devices).any(|d| holds_plugin(d, live_only, pick)),
    }
}

fn is_hybrid(p: &PluginInstance) -> bool {
    p.hybrid_instrument
}

/// `pick` の plugin を含む最初の top-level device の index。鳴っている方を優先し、全部 bypass 中でも位置は保つ。
fn lead_index(devices: &[Device], pick: fn(&PluginInstance) -> bool) -> Option<usize> {
    let first = |live_only| devices.iter().position(|d| holds_plugin(d, live_only, pick));
    first(true).or_else(|| first(false))
}

/// 焼いた楽器の音 (`AudioEvent::after_instrument`) がチェーンに入る位置: 音声入力も持つ楽器を含む最初の
/// top-level device の**次**の index ([`lead_index`])。`None` = 居ない (チェーンの頭から流す)。
#[must_use]
pub fn after_instrument_index(devices: &[Device]) -> Option<usize> {
    lead_index(devices, is_hybrid).map(|i| i + 1)
}

/// ノートを音にする device か (音声入力も持つ楽器を含む)。
fn is_instrument(p: &PluginInstance) -> bool {
    is_hybrid(p) || (p.ports.has_note_input && p.ports.has_audio_output && !p.ports.has_audio_input)
}

/// トラックの Pre-FX の点 ([`TapPoint::PreFx`]): 楽器の直後・最初の FX の手前にあたる top-level の index。`0` = 楽器が
/// 居ない (チェーンの頭)。
///
/// 最初の楽器 ([`lead_index`]) から、入ってくる音を加工しない device (音声入力の無い楽器・MIDI FX・bypass 中の
/// plugin / Parallel) が続く間は進める — 重ねた音源は全部入る。音声入力も持つ楽器が別の楽器の後ろに居れば加工役なので
/// 手前で止まる ([`BakeRoute::of`] と同じ見方)。その楽器の焼いた音 ([`after_instrument_index`]) も入らない。
/// 内蔵 device は bypass 中でも止まる (オートメーションで鳴り出す)。
#[must_use]
pub fn pre_fx_index(devices: &[Device]) -> usize {
    let Some(lead) = lead_index(devices, is_instrument) else { return 0 };
    let leaves_audio = |d: &&Device| match d {
        Device::Plugin(p) => p.bypassed || !(p.ports.has_audio_input && p.ports.has_audio_output),
        Device::Parallel(r) => r.bypassed,
        Device::Native(_) => false,
    };
    lead + 1 + devices.iter().skip(lead + 1).take_while(leaves_audio).count()
}

/// 元のトラックへ戻す焼き込み (Bounce In Place / Glue) の、焼く範囲と戻す位置。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BakeRoute {
    /// `RenderScope::Sources::through_instrument`。
    pub through_instrument: bool,
    /// 焼いた event の `AudioEvent::after_instrument`。
    pub after_instrument: bool,
}

impl BakeRoute {
    /// `contents` (1 トラックのクリップの中身) を焼くときの経路。
    ///
    /// - ノート: 主役 (鳴っている最初の楽器) が音声入力も持つなら、そこまで通して直後へ戻す。音声入力の無い楽器の
    ///   後ろに居るなら加工役なので、従来どおり素材だけを焼く。
    /// - オーディオ: 楽器を通さず、元と同じ位置へ戻す。焼いた音と普通の音が混ざっていれば位置が 1 つに
    ///   決まらないので、楽器まで通して直後へ揃える。
    #[must_use]
    pub fn of<'a>(devices: &[Device], contents: impl IntoIterator<Item = &'a ClipContent>) -> Self {
        let (mut notes, mut plain, mut baked) = (false, false, false);
        for content in contents {
            match content {
                ClipContent::Audio(a) => {
                    baked |= a.events.iter().any(|e| e.after_instrument);
                    plain |= a.events.iter().any(|e| !e.after_instrument);
                }
                _ => notes = true,
            }
        }
        let lead_is_hybrid =
            || devices.iter().find(|d| holds_plugin(d, true, is_instrument)).is_some_and(|d| holds_plugin(d, true, is_hybrid));
        let through_notes = notes && lead_is_hybrid();
        plain |= notes && !through_notes;
        let through = through_notes || (plain && baked && after_instrument_index(devices).is_some());
        Self { through_instrument: through, after_instrument: through || (baked && !plain) }
    }

    #[must_use]
    pub fn scope(self) -> crate::protocol::RenderScope {
        crate::protocol::RenderScope::Sources { through_instrument: self.through_instrument }
    }
}

impl Song {
    /// トラック `track_id` の `contents` を焼く経路 ([`BakeRoute::of`])。
    #[must_use]
    pub fn bake_route<'a>(&self, track_id: u32, contents: impl IntoIterator<Item = &'a ClipContent>) -> BakeRoute {
        BakeRoute::of(self.track_by_id(track_id).map_or(&[], |t| &t.devices), contents)
    }

    /// offline render 用に「そのトラックだけ」を描く Song を組む。**決めるのはどのトラックを描くかだけ** —
    /// どの処理段を通すか (master の fx / 音量 / Limiter、トラックの fx / 内蔵 device / Parallel の混ぜ /
    /// フェーダー) は `BounceClipFxOnline::scope` (`RenderScope`) が engine の compile で program の形に焼く。
    /// Song を書き換えて処理を消すと、書き換えで表せない組み合わせ (音源を含む Parallel に音が入る等) が
    /// 正確に焼けない。
    ///
    /// - 他のトラックを落とし、親 group から外す。それらを指していた参照 (send / SC / パラアウト /
    ///   follower / MIDI binding / レーン / 変調) は編集後の不変条件と同じ掃除
    ///   ([`Self::prune_dangling_refs`]) が外す — 自トラックを読む配線 (自トラック Pre-FX の SC 等) は残る。
    ///   **ここは `SongDoc` を通らない** ので明示的に呼ぶ。
    /// - 元トラックの mute / solo を解除する (mute 済みのトラックでも焼く)。
    /// - **ランチャーの主導権は必ずアレンジへ戻す**: 行が [`RowPlayback::Launcher`] /
    ///   `LauncherStopped` のままだと、offline 走査は「今のセッションの状態」を再現する
    ///   (= セルの音が鳴り、アレンジのクリップは鳴らない) ので、焼く対象が丸ごと入れ替わる。
    /// - **移調 0 で焼く** (r.md #130 確定仕様 Q8): 焼いた音は元のトラック / 新しいトラックでもう一度移調に
    ///   追従するので、移調を焼き込むと二重に移調される。「外に出すもの (WAV / SMF) = 鳴る音、プロジェクトの
    ///   中に作るもの = 書いた音」。基準値を 0 にし、移調のレーンと変調も外す (深さの変調は下の掃除が連鎖で外す)。
    /// - **コードトラックへの追従を切って焼く** (r.md #157、移調と同じ理由): 曲全体のスイッチを切る
    ///   (トラックのモードは残す — 焼いた音を置くトラックへ写すのは呼び出し側)。
    #[must_use]
    pub fn isolated_track(&self, track_id: u32) -> Option<Song> {
        let mut kept = self.track_by_id(track_id)?.clone();
        kept.parent_group_id = None;
        kept.muted = false;
        kept.solo = false;
        kept.launcher = RowPlayback::Arranger;
        for lane in &mut kept.automation_lanes {
            lane.launcher = RowPlayback::Arranger;
        }
        // 入力を受けるバスは自分のクリップを鳴らさない。入力を落とすと leaf に変わってクリップが鳴り出すので、
        // 元どおり鳴らさない。
        if !self.track_sounds_own_clips(track_id) {
            kept.clips.clear();
            kept.session_clips.clear();
        }
        let mut isolated = self.clone();
        isolated.tracks = vec![kept];
        isolated.transpose = 0;
        isolated.song_lanes.retain(|l| l.target != AutomationTarget::SongTranspose);
        isolated.song_mod_routings.retain(|r| r.target != AutomationTarget::SongTranspose);
        isolated.chord_follow_enabled = false;
        isolated.prune_dangling_refs();
        Some(isolated)
    }

    /// クリップ `key` (アレンジのクリップ / ランチャーのセル) を焼くための Song。描く範囲は `Clip::song_window`
    /// (セルは曲頭から)。
    ///
    /// アレンジのクリップは [`Self::isolated_track`] のまま。セルは**そのセルを撃った状態**にする — 走査が live と同じ
    /// 経路で鳴らすので、歌声 (セルごとの合成区間) もそのまま鳴る。オートメーションのレーンは、シーンを撃ったときと
    /// 同じく同じ列のセルを鳴らし、無ければ止める (アレンジの曲頭のオートメーションはこのセルと関係が無い)。
    /// 1 周だけ焼くので、ループとフォローアクションは切る。
    ///
    /// クリップの mute は外す (トラックの mute と同じく、mute 済みのクリップでも中身を焼く)。
    #[must_use]
    pub fn isolated_clip(&self, key: ClipKey) -> Option<Song> {
        let mut isolated = self.isolated_track(key.track_id)?;
        if let Some(clip) = isolated.track_by_id_mut(key.track_id)?.clip_by_id_mut(key.clip_id) {
            clip.muted = false;
        }
        let Some(scene_id) = self.track_by_id(key.track_id)?.session_clip_by_id(key.clip_id).map(|c| c.scene_id) else {
            return Some(isolated);
        };
        let track = isolated.track_by_id_mut(key.track_id)?;
        track.launcher = RowPlayback::LauncherStopped;
        if let Some(cell) = track.session_clips.iter_mut().find(|c| c.clip.id == key.clip_id) {
            cell.launch.looping = false;
            cell.launch.follow = FollowAction::default();
            track.launcher = RowPlayback::Launcher { clip_id: key.clip_id };
        }
        for lane in &mut track.automation_lanes {
            lane.launcher = RowPlayback::LauncherStopped;
            // レーンのセルは自分の長さで回り続ける (短ければ繰り返す) ので、ループの設定は触らない。
            if let Some(cell) = lane.session_clips.iter_mut().find(|c| c.scene_id == scene_id) {
                cell.launch.follow = FollowAction::default();
                lane.launcher = RowPlayback::Launcher { clip_id: cell.clip.id };
            }
        }
        Some(isolated)
    }

    /// このトラックが自分のクリップを鳴らすか。入力を受けるバス (子を持つ group / send を受ける return /
    /// パラアウトの宛先) は入力の合流だけを描き、自分のクリップを鳴らさない — 楽器兼バスの group
    /// (`Track::paraout_split_device` を持つ) だけは自分の楽器を鳴らす。engine の bus / leaf 分類
    /// (`daw_audio::graph::compile::deps` の `bus_flags` / `gwi_split`) と同じ規則。
    #[must_use]
    pub fn track_sounds_own_clips(&self, track_id: u32) -> bool {
        let is_group = self.tracks.iter().any(|t| t.parent_group_id == Some(track_id));
        let receives_send = self.tracks.iter().any(|t| t.sends.iter().any(|s| s.dest_track_id == track_id));
        let mut receives_paraout = false;
        for devices in self.tracks.iter().map(|t| t.devices.as_slice()).chain(std::iter::once(self.master_fx_chain.as_slice())) {
            for p in plugins(devices) {
                receives_paraout |= p.aux_outputs.iter().flatten().any(|r| r.dest_track == track_id);
            }
        }
        if is_group {
            // 楽器兼バスだけは自分の楽器を鳴らす (判定は 1 本: `track_is_pure_group`)。
            return !self.track_is_pure_group(track_id);
        }
        !(receives_send || receives_paraout)
    }

    /// Bounce In Place の置き先: content `content_id` を、窓 `window` (content-local 拍) を見ていたクリップに
    /// ついて焼いた `content` に置き換える。 content を共有して **同じ窓** を見るクリップ (linked clip) は一緒に
    /// 置き換わり、**別の窓** を見るクリップ (分割の片) は元の content のまま残る (r.md #132 残件: クリップへの
    /// 編集はそのクリップの窓に見えている片だけに効く)。 全員が同じ窓なら content id ごと置き換える。
    /// content が無ければ `None`。
    pub fn replace_window_content(&mut self, content_id: ContentId, window: (f64, f64), content: ClipContent) -> Option<()> {
        self.clip_contents.get(&content_id)?;
        let same_window = move |c: &Clip| shows_window(c, content_id, window);
        let shared_elsewhere =
            self.tracks.iter().flat_map(Track::all_clips).any(|c| c.content_id == content_id && !same_window(c));
        if !shared_elsewhere {
            *self.clip_contents.get_mut(&content_id)? = content;
            return Some(());
        }
        let name = self.clip_content_names.get(&content_id).cloned().unwrap_or_default();
        let baked = self.alloc_content(content, name);
        for clip in self.tracks.iter_mut().flat_map(Track::all_clips_mut).filter(|c| same_window(c)) {
            clip.content_id = baked;
        }
        Some(())
    }

    /// 焼いた WAV を `media.audio_sources` に登録し、`window` を鳴らす **単一 audio event** の content を返す
    /// (bounce / Glue 共通の SSoT)。置き方 (新しい content / 既存 content の置き換え) は呼び出し側が決める。
    ///
    /// - `window` = 焼いた song 絶対拍の範囲 `[start, end)`。
    /// - `event_start_in_clip_beats` = content 内でこの event を置く位置 (clip の窓の起点)。
    /// - `after_instrument` = 主役の楽器の直後から流す音か ([`BakeRoute`])。
    ///
    /// **見えている長さは窓ちょうど、減衰 tail は take の隠れた尻** (`take_tail_beats`)。 render は窓の後ろに tail を
    /// 書く (`RenderWindow::resolve` の `TAIL_MAX_SECONDS` まで)。 隠れているので逆再生・フェード・複製は窓の端が基準の
    /// ままで、クリップを伸ばすと鳴る ([`ClipContent::follow_window`])。
    /// tail の拍は窓の中の速さ (窓の frame / 窓の拍) で測る — take の伸縮率が窓の中と揃い、テンポ追従へ切り替えても
    /// 窓の頭と終わりがそのまま合う (テンポカーブのある曲で tail のテンポが違っても、窓の中身を動かさない)。
    /// 拍↔サンプル換算は engine が窓を決めたのと同じ SSoT (tempo automation の積分) を通す。
    ///
    /// **`stretch_mode` は `Raw`。** 焼いた音は「そのときの tempo で描いた実時間の
    /// 波形」なので、拍に対して線形に読み直す `Stretch` を通すと、テンポカーブのある曲で
    /// 中身が内部でずれる (両端だけ合って中盤が数百 ms 動く)。定テンポでも `Stretch` は
    /// 位相ボコーダを必ず通るのでトランジェントがにじむ。テンポ追従させたければ
    /// 焼いたあとに inspector で切り替えられる (`AudioSource.original_bpm` は入れてある)。
    pub fn add_baked_audio(
        &mut self,
        wav: BakedWav,
        window: (f64, f64),
        event_start_in_clip_beats: f64,
        after_instrument: bool,
    ) -> (AudioSourceId, AudioContent) {
        let sr = wav.sample_rate;
        let window_frames = crate::automation::beats_to_samples(self, sr, window.1)
            .saturating_sub(crate::automation::beats_to_samples(self, sr, window.0));
        let window_beats = window.1 - window.0;
        #[allow(clippy::cast_precision_loss)]
        let tail_beats = wav.frames.saturating_sub(window_frames) as f64 * window_beats / window_frames.max(1) as f64;
        let source_id = self.alloc_audio_source_id();
        let source = AudioSource {
            path: wav.path,
            sample_rate: sr,
            channels: 2,
            frames: wav.frames,
            original_bpm: Some(self.bpm),
            root_key: None,
        };
        self.media.audio_sources.insert(source_id, source);
        let event = AudioEvent {
            // 新規 content の単一 event なので id=1 / allocator は 2 から。
            id: 1,
            source_id,
            event_start_in_clip_beats,
            event_length_beats: window_beats,
            take_tail_beats: tail_beats,
            source_start_frames: 0,
            source_end_frames: wav.frames.max(1),
            stretch_mode: StretchMode::Raw,
            after_instrument,
            ..AudioEvent::default()
        };
        (source_id, AudioContent { events: vec![event], next_event_id: 2 })
    }

    /// Bounce with FX の結果 `baked` (トラック `track_id` の元クリップの id と、焼いた content を指すクリップ) を
    /// 新しいトラック 1 本に置き、焼いた元クリップを mute する。新しいトラックの id を返す (元クリップが 1 つも
    /// 無ければ `None`)。
    ///
    /// **元トラックは mute しない** — 他のクリップも、group の子 / send / パラアウトから流れてくる音もそのまま
    /// 鳴り、焼いたクリップの音だけが新しいトラックへ移る (どのトラックでも同じ規則)。
    ///
    /// 焼いた音は元トラックの PostFx 点 (`RenderScope::PostFx`) なので、**PostFx 点から後ろで元トラックの音に
    /// 効いていたものを新しいトラックへ写す** — 元と同じ音量・定位・送り・行き先で鳴り、後からフェーダーを
    /// 動かせる:
    ///
    /// - フェーダー: volume / pan / mute / solo と、それを指すレーン (Volume / Pan / Mute / SendGain) と変調を
    ///   複製する。レーンの中身は独立に複製し (`fork_content`)、変調は新しい id で同じ変調ソースを指す
    ///   (トラック複製と同じ規則)。複製した変調の深さを指すレーン / 変調も連れていく。
    /// - send: 同じ id のまま複製する。pre-fader の send は PostFx 点 = 焼いた音を読むので同じ量が出る。
    /// - 行き先: 同じ親 group の、元トラックの subtree の直後に置く。
    /// - 移調への追従 (r.md #130 確定仕様 Q8): 元トラックの `follow_transpose` を写す。焼いた音は移調 0 なので、
    ///   元が追従しない (ドラム等) なら新しいトラックも追従しない — 写さないと既定の「追従」で焼いた音だけが移調される。
    ///   コードトラックへの追従のモード (r.md #157 `follow_chords`) も同じく写す。
    /// - 元トラックを読む配線 (SC / follower) は付け替えない — 元トラックは鳴り続けるので、付け替えると残りの音を
    ///   失う。
    ///
    /// ランチャーのセルは、新しいトラックの**同じ列**にセルとして置き、発火の設定と、いま握っている主導権
    /// (停止 → 再生と書き出しが鳴らすセル) を写す ([`bounced_cell_launch`])。
    pub fn place_bounce_with_fx(&mut self, track_id: u32, name: String, mut baked: Vec<(u32, Clip)>) -> Option<u32> {
        let src_idx = self.track_index_by_id(track_id)?;
        baked.retain(|(id, _)| self.tracks[src_idx].clip_by_id(*id).is_some());
        if baked.is_empty() {
            return None;
        }
        let baked_ids: Vec<u32> = baked.iter().map(|(id, _)| *id).collect();
        for id in &baked_ids {
            self.tracks[src_idx].clip_by_id_mut(*id)?.muted = true;
        }
        let insert_at = self.subtree_end(track_id).unwrap_or(src_idx) + 1;
        let id = self.alloc_track_id();
        let (automation_lanes, mod_routings) = self.copy_fader_stage(src_idx);
        let src = &self.tracks[src_idx];
        let mut track = Track {
            id,
            name,
            volume: src.volume,
            pan: src.pan,
            muted: src.muted,
            solo: src.solo,
            parent_group_id: src.parent_group_id,
            sends: src.sends.clone(),
            next_send_id: src.next_send_id,
            automation_lanes,
            next_lane_id: src.next_lane_id,
            mod_routings,
            follow_transpose: src.follow_transpose,
            // r.md #157: コードトラックへの追従も元と同じ (焼いた音は追従を切った書いた音)。
            follow_chords: src.follow_chords,
            ..Track::default()
        };
        for (source_id, clip) in baked {
            let Some(cell) = src.session_clip_by_id(source_id) else {
                track.place_clip(clip);
                continue;
            };
            let clip = Clip { id: track.alloc_clip_id(), start_beat: 0.0, ..clip };
            if src.launcher == (RowPlayback::Launcher { clip_id: source_id }) {
                track.launcher = RowPlayback::Launcher { clip_id: clip.id };
            }
            let launch = bounced_cell_launch(src, cell, &baked_ids);
            track.put_session_clip(SessionClip { scene_id: cell.scene_id, clip, launch });
        }
        self.tracks.insert(insert_at.min(self.tracks.len()), track);
        Some(id)
    }

    /// 元トラックのフェーダーの段 (Volume / Pan / Mute / SendGain) を指すレーンと変調の複製
    /// ([`Self::place_bounce_with_fx`])。変調は、フェーダーを指すものと、複製する変調の深さを指すもの (固定点まで)。
    fn copy_fader_stage(&mut self, src_idx: usize) -> (Vec<AutomationLane>, Vec<ModRouting>) {
        use TrackBuiltinParam as B;
        let follows = |target: &AutomationTarget, picked: &HashSet<u32>| match target {
            AutomationTarget::TrackBuiltin(B::Volume | B::Pan | B::Mute | B::SendGain { .. }) => true,
            AutomationTarget::ModRoutingDepth { routing_id } => picked.contains(routing_id),
            _ => false,
        };
        let src = &self.tracks[src_idx];
        let mut picked: HashSet<u32> = HashSet::new();
        loop {
            let more: Vec<u32> = src
                .mod_routings
                .iter()
                .filter(|r| !picked.contains(&r.id) && follows(&r.target, &picked))
                .map(|r| r.id)
                .collect();
            if more.is_empty() {
                break;
            }
            picked.extend(more);
        }
        let mut routings: Vec<ModRouting> = src.mod_routings.iter().filter(|r| picked.contains(&r.id)).cloned().collect();
        let mut lanes: Vec<AutomationLane> =
            src.automation_lanes.iter().filter(|l| follows(&l.target, &picked)).cloned().collect();
        let remap: HashMap<u32, u32> = routings.iter().map(|r| (r.id, self.alloc_mod_routing_id())).collect();
        let rewire = |target: &mut AutomationTarget| {
            if let AutomationTarget::ModRoutingDepth { routing_id } = target
                && let Some(&new) = remap.get(routing_id)
            {
                *routing_id = new;
            }
        };
        for r in &mut routings {
            r.id = remap[&r.id];
            rewire(&mut r.target);
        }
        // 同じ content を共有するクリップ同士 (リンク) は複製先でもリンクのまま。
        let mut forked: HashMap<ContentId, ContentId> = HashMap::new();
        let mut fork = |song: &mut Song, id: &mut ContentId| {
            *id = *forked.entry(*id).or_insert_with(|| song.fork_content(*id));
        };
        for lane in &mut lanes {
            rewire(&mut lane.target);
            for c in &mut lane.clips {
                fork(self, &mut c.content_id);
            }
            for cell in &mut lane.session_clips {
                fork(self, &mut cell.clip.content_id);
            }
        }
        (lanes, routings)
    }

    /// `root` とその子孫のうち、トラック列で最後に居るものの index。
    pub(crate) fn subtree_end(&self, root: u32) -> Option<usize> {
        let within = |id: u32| {
            let mut cur = Some(id);
            for _ in 0..=self.tracks.len() {
                match cur {
                    Some(c) if c == root => return true,
                    Some(c) => cur = self.track_by_id(c).and_then(|t| t.parent_group_id),
                    None => return false,
                }
            }
            false
        };
        self.tracks.iter().rposition(|t| within(t.id))
    }
}

/// クリップ `c` が content `content_id` を窓 `window` (content-local 拍) で見ているか ([`Song::replace_window_content`] が
/// 一緒に置き換えるクリップの判定。r.md #159 の記録の写し `Song::baked_window_bases` も同じこれを通す)。
#[must_use]
pub fn shows_window(c: &Clip, content_id: ContentId, window: (f64, f64)) -> bool {
    let (lo, hi) = c.content_window();
    c.content_id == content_id && (lo - window.0).abs() <= BEAT_EPS && (hi - window.1).abs() <= BEAT_EPS
}

/// Bounce with FX で新しいトラックへ写す、セル `cell` (`track` の行) の発火の設定。`baked` = 一緒に焼いたクリップ。
///
/// 行のセルを全部焼いたのでなければ、新しい行には移り先のセルが無い。**別のセルへ移る**フォローアクションを
/// そのまま写すと焼いたセルの間だけで巡回し、元の行が次のセルへ移った後も焼いた音が残るので、そこでは止める。
fn bounced_cell_launch(track: &Track, cell: &SessionClip, baked: &[u32]) -> LaunchSettings {
    let mut launch = cell.launch.clone();
    if !track.session_clips.iter().all(|c| baked.contains(&c.clip.id)) {
        for action in [&mut launch.follow.a, &mut launch.follow.b] {
            use FollowActionKind as F;
            *action = match *action {
                keep @ (F::NoAction | F::Stop | F::PlayAgain) => keep,
                F::Jump { scene_id } if scene_id == cell.scene_id => F::PlayAgain,
                F::Previous | F::Next | F::First | F::Last | F::Any | F::Other | F::Jump { .. } => F::Stop,
            };
        }
    }
    launch
}

#[cfg(test)]
mod tests {
    use super::*;

    fn track(id: u32) -> Track {
        Track { id, ..Track::default() }
    }

    /// 焼いた event は窓ちょうどに見え、減衰 tail を take の隠れた尻に持つ。伸縮比は 1 のまま。
    #[test]
    fn baked_event_keeps_the_decay_tail_hidden_at_native_speed() {
        let mut song = Song { bpm: 120.0, ..Song::default() };
        let wav = BakedWav { path: AudioSourcePath::Generated { id: 1 }, sample_rate: 48_000, frames: 96_000 + 36_000 };
        let (_, content) = song.add_baked_audio(wav, (8.0, 12.0), 2.0, false);
        let e = &content.events[0];
        assert_eq!((e.event_start_in_clip_beats, e.source_start_frames, e.source_end_frames), (2.0, 0, 132_000));
        assert_eq!(e.event_length_beats, 4.0);
        assert!((e.take_tail_beats - 1.5).abs() < 1e-9, "tail 0.75 秒: {}", e.take_tail_beats);
    }

    /// 焼き込みの経路: 音声入力も持つ楽器が主役のときだけ、ノートを楽器まで通して焼き、直後へ戻す。
    #[test]
    fn bake_route_follows_the_lead_instrument_and_where_the_audio_came_from() {
        use crate::port_config::PortConfig;
        let plugin = |hybrid_instrument, bypassed, ports| {
            let p = PluginInstance::with_ports("p".into(), crate::plugin_format::PluginFormat::Clap, ports);
            Device::Plugin(PluginInstance { hybrid_instrument, bypassed, ..p })
        };
        let through_audio = PortConfig { has_note_input: true, has_audio_input: true, has_audio_output: true, ..PortConfig::default() };
        let rack = |bypassed| plugin(true, bypassed, through_audio);
        let fx = || plugin(false, false, through_audio);
        let synth = |bypassed| plugin(false, bypassed, PortConfig { has_audio_input: false, ..through_audio });
        let notes = ClipContent::Midi(MidiContent::default());
        let audio = |marks: &[bool]| {
            let events = marks.iter().map(|&after_instrument| AudioEvent { after_instrument, ..AudioEvent::default() }).collect();
            ClipContent::Audio(AudioContent { events, ..AudioContent::default() })
        };
        let of = |devices: &[Device], c: &[&ClipContent]| {
            let r = BakeRoute::of(devices, c.iter().copied());
            (r.through_instrument, r.after_instrument)
        };
        let (plain, baked, mixed) = (audio(&[false]), audio(&[true]), audio(&[false, true]));
        assert_eq!(of(&[fx(), rack(false), fx()], &[&notes]), (true, true));
        assert_eq!(of(&[synth(false), rack(false)], &[&notes]), (false, false), "音声入力の無い楽器の後ろは加工役");
        assert_eq!(of(&[synth(true), rack(false)], &[&notes]), (true, true), "bypass 中の楽器は数えない");
        assert_eq!(of(&[fx()], &[&notes]), (false, false));
        assert_eq!(of(&[rack(false)], &[&plain]), (false, false));
        assert_eq!(of(&[rack(false)], &[&baked, &baked]), (false, true));
        assert_eq!(of(&[rack(false)], &[&mixed]), (true, true));
        assert_eq!(of(&[rack(false)], &[&plain, &baked]), (true, true));
        assert_eq!(of(&[], &[&mixed]), (false, false));
        assert_eq!(of(&[synth(false), rack(false)], &[&notes, &baked]), (true, true));

        assert_eq!(after_instrument_index(&[fx(), rack(true), rack(false), fx()]), Some(3), "鳴っている方");
        assert_eq!(after_instrument_index(&[fx(), rack(true)]), Some(2), "全部 bypass 中でも位置は保つ");
        assert_eq!(after_instrument_index(&[fx(), synth(false)]), None);

        assert_eq!(pre_fx_index(&[fx()]), 0, "楽器が居なければチェーンの頭");
        assert_eq!(pre_fx_index(&[fx(), synth(false), fx()]), 2);
        assert_eq!(pre_fx_index(&[rack(false), fx()]), 1);
        assert_eq!(pre_fx_index(&[synth(false), synth(false), fx(), synth(false)]), 2, "重ねた楽器は全部入る");
        assert_eq!(pre_fx_index(&[synth(false), plugin(false, true, through_audio), synth(false), fx()]), 3, "bypass 中の FX は加工しない");
        assert_eq!(pre_fx_index(&[synth(false), rack(false), fx()]), 1, "楽器の後ろの音声入力持ちは加工役");
        assert_eq!(pre_fx_index(&[synth(true), fx(), rack(false)]), 3, "鳴っている方");
        assert_eq!(pre_fx_index(&[rack(true), fx()]), 1, "全部 bypass 中でも位置は保つ");
    }

    /// mute 済みのクリップを選んで焼いても無音にならない (In Place だと中身が無音に置き換わる)。
    #[test]
    fn isolated_clip_plays_a_muted_clip() {
        let mut song = Song::default();
        let tid = song.alloc_track_id();
        let mut t = track(tid);
        t.place_clip(Clip { muted: true, length_beats: 1.0, ..Clip::default() });
        let key = ClipKey { track_id: tid, clip_id: t.clips[0].id };
        song.tracks = vec![t];
        assert!(!song.isolated_clip(key).expect("isolated").clip_by_key(key).expect("clip").muted);
    }

    /// `isolated_track` が決めるのは「どのトラックを描くか」だけ: 他トラックと、それを指す参照 (SC / send /
    /// follower) は外れ、自トラックの device (内蔵を含む) / 自トラックを読む SC / master の段はそのまま残る
    /// (どの段を通すかは `RenderScope` が engine の compile で決める)。
    #[test]
    fn isolated_track_keeps_only_the_track_and_leaves_processing_to_the_scope() {
        let mut song = Song::default();
        let (tid, side) = (song.alloc_track_id(), song.alloc_track_id());
        song.tracks = vec![track(tid), track(side)];
        song.normalize_native_devices();
        let reads = |song: &mut Song, source: TapSource, point: TapPoint| {
            let id = song.alloc_device_id();
            let mut dev = NativeDevice::new_added(NativeKind::Comp, id, 2);
            dev.aux_input = Some(AuxInputRoute { tap: AudioTap::new(source, point) });
            song.insert_device(ChainRef::Track(tid), 0, Device::Native(dev));
            id
        };
        let side_sc = reads(&mut song, TapSource::Track(side), TapPoint::PostFader);
        let own_sc = reads(&mut song, TapSource::Track(tid), TapPoint::PreFx);
        let kind = ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(side)), follower: Default::default() };
        song.mod_sources.push(ModSource { id: 1, owner_track_id: tid, color: [1.0; 3], kind, enabled: true });
        let t = song.track_by_id_mut(tid).expect("track");
        t.sends.push(Send { id: 1, dest_track_id: side, gain: 1.0, mode: SendMode::PostFader, enabled: true });
        t.muted = true;
        t.launcher = RowPlayback::LauncherStopped;
        song.master_limiter.on = true;
        song.song_lanes.push(AutomationLane::new(AutomationTarget::MasterLimiter(MasterLimiterParam::On), 1.0));

        let isolated = song.isolated_track(tid).expect("isolated");
        assert_eq!(isolated.tracks.len(), 1, "描くのはそのトラックだけ");
        let kept = &isolated.tracks[0];
        let sc = |id| isolated.native_by_id(id).expect("内蔵 device は残る").aux_input.map(|r| r.tap.source);
        assert_eq!(sc(side_sc), None, "他トラックを読む SC は外れる");
        assert_eq!(sc(own_sc), Some(TapSource::Track(tid)), "自トラックを読む SC は残る");
        let natives = |t: &Track| {
            let mut v = Vec::new();
            for_each_native(&t.devices, &mut |n| v.push(n.id));
            v
        };
        assert_eq!(natives(kept), natives(song.track_by_id(tid).expect("track")), "内蔵 device は Song から消さない");
        assert!(kept.sends.is_empty(), "他トラック宛ての send は外れる");
        assert_eq!(isolated.mod_sources[0].follower().and_then(|(tap, _)| tap), None, "他トラックを聴く follower は入力なし");
        assert!(!kept.muted && kept.launcher == RowPlayback::Arranger, "mute を解き、アレンジを描く");
        assert!(isolated.master_limiter.on, "master の段は Song に残し、scope が通さない");
        assert_eq!(isolated.song_lanes.len(), song.song_lanes.len());
        assert_eq!(isolated.master_fx_chain, song.master_fx_chain);
    }

    /// r.md #130 Q8: 焼き込みは書いた音 (移調 0) で描く。基準値・移調のレーン・移調の変調が外れ、
    /// 他の song 側のレーン / 変調とトラックの追従設定は残る (焼いた音はもう一度移調に追従する)。
    #[test]
    fn isolated_track_renders_without_transpose() {
        let mut song = Song { transpose: 5, ..Song::default() };
        let tid = song.alloc_track_id();
        song.tracks = vec![Track { follow_transpose: false, ..track(tid) }];
        song.mod_sources.push(ModSource { id: 1, owner_track_id: MASTER_TRACK_ID, color: [1.0; 3], kind: ModSourceKind::default(), enabled: true });
        let routing = |id, target| ModRouting { id, target, source_id: 1, depth: 0.5, polarity: Polarity::Unipolar, enabled: true };
        song.song_lanes = vec![
            AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTranspose, 3.0) },
            AutomationLane { id: 2, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) },
        ];
        song.song_mod_routings = vec![routing(1, AutomationTarget::SongTranspose), routing(2, AutomationTarget::SongTempo)];

        let isolated = song.isolated_track(tid).expect("isolated");
        assert_eq!(isolated.transpose, 0);
        assert!(!isolated.transpose_can_be_nonzero(), "移調が 0 以外になる経路が残らない");
        assert_eq!(isolated.song_lanes.iter().map(|l| l.id).collect::<Vec<_>>(), vec![2]);
        assert_eq!(isolated.song_mod_routings.iter().map(|r| r.id).collect::<Vec<_>>(), vec![2]);
        assert!(!isolated.tracks[0].follow_transpose, "追従設定は写したまま");
    }

    /// Bounce with FX の置き方 = PostFx 点から後ろを写す規則: フェーダー (値 / レーン / 変調とその深さ) / send /
    /// 親 group / 移調への追従 (r.md #130 Q8) が新しいトラックへ写り、元トラックは焼いたクリップの mute だけ
    /// (他のクリップ・中身・読む配線はそのまま)。写したものは編集後の不変条件でも消えない (= dangling を作らない)。
    #[test]
    fn bounce_with_fx_moves_what_follows_the_post_fx_point_to_the_new_track() {
        use TrackBuiltinParam as B;
        let mut song = Song::default();
        let [group, src, sibling, ret, reader] = [(); 5].map(|()| song.alloc_track_id());
        song.tracks = vec![track(group), track(src), track(sibling), track(ret), track(reader)];
        for id in [src, sibling] {
            song.track_by_id_mut(id).expect("child").parent_group_id = Some(group);
        }
        song.normalize_native_devices();
        let reads = |song: &mut Song, point: TapPoint| {
            let id = song.alloc_device_id();
            let mut dev = NativeDevice::new_added(NativeKind::Comp, id, 2);
            dev.aux_input = Some(AuxInputRoute { tap: AudioTap::new(TapSource::Track(src), point) });
            song.insert_device(ChainRef::Track(reader), 0, Device::Native(dev));
            id
        };
        let (post_fader_sc, post_fx_sc) = (reads(&mut song, TapPoint::PostFader), reads(&mut song, TapPoint::PostFx));
        let lfo = song.alloc_mod_source_id();
        song.mod_sources.push(ModSource {
            id: lfo,
            owner_track_id: src,
            color: [1.0; 3],
            kind: ModSourceKind::EnvelopeFollower { tap: Some(AudioTap::post_fader(src)), follower: Default::default() },
            enabled: true,
        });
        let volume_content = song.alloc_content(ClipContent::Automation(AutomationContent::default()), "vol".into());
        let (pan_routing, depth_routing, device_routing) =
            (song.alloc_mod_routing_id(), song.alloc_mod_routing_id(), song.alloc_mod_routing_id());
        let routing = |id, target| ModRouting { id, target, source_id: lfo, depth: 0.5, polarity: Polarity::default(), enabled: true };
        let source_content = song.alloc_content(ClipContent::Audio(AudioContent::default()), "src".into());
        let t = song.track_by_id_mut(src).expect("src");
        let (source_clip, _) = t.place_clip(Clip { start_beat: 1.0, length_beats: 2.0, content_id: source_content, ..Clip::default() });
        let (other_clip, _) = t.place_clip(Clip { start_beat: 4.0, length_beats: 2.0, content_id: source_content, ..Clip::default() });
        (t.volume, t.pan, t.solo, t.follow_transpose) = (0.5, -0.4, true, false);
        t.sends.push(Send { id: 3, dest_track_id: ret, gain: 0.7, mode: SendMode::PreFader, enabled: true });
        t.next_send_id = 4;
        let mut volume_lane = AutomationLane::new(AutomationTarget::TrackBuiltin(B::Volume), 0.5);
        volume_lane.id = 1;
        volume_lane.clips.push(AutomationClip { id: 1, start_beat: 0.0, length_beats: 4.0, content_id: volume_content, ..AutomationClip::default() });
        let mut send_lane = AutomationLane::new(AutomationTarget::TrackBuiltin(B::SendGain { send_id: 3, legacy_send_idx: None }), 0.7);
        send_lane.id = 2;
        t.automation_lanes = vec![volume_lane, send_lane];
        t.next_lane_id = 3;
        t.mod_routings = vec![
            routing(pan_routing, AutomationTarget::TrackBuiltin(B::Pan)),
            routing(depth_routing, AutomationTarget::ModRoutingDepth { routing_id: pan_routing }),
            routing(device_routing, AutomationTarget::ModSourceParam { source_id: lfo, param: ModParam::Rate }),
        ];
        song.enforce_edit_invariants();
        let before = song.track_by_id(src).expect("src").clone();

        let content_id = song.alloc_content(ClipContent::Audio(AudioContent::default()), "baked".into());
        let clip = Clip { start_beat: 1.0, length_beats: 2.0, content_id, ..Clip::default() };
        let id = song.place_bounce_with_fx(src, "FX".into(), vec![(source_clip, clip)]).expect("placed");
        song.enforce_edit_invariants();

        let order: Vec<u32> = song.tracks.iter().map(|t| t.id).collect();
        assert_eq!(order, [group, src, id, sibling, ret, reader], "元トラックの直後 (同じ group の中)");
        let new = song.track_by_id(id).expect("new track");
        assert_eq!((new.volume, new.pan, new.muted, new.solo), (0.5, -0.4, false, true), "フェーダーは写す");
        assert_eq!(new.parent_group_id, Some(group), "行き先は同じ親 group");
        assert!(!new.follow_transpose, "移調に追従しない元から焼いた音は、新しいトラックでも追従しない");
        assert_eq!(new.sends, before.sends, "send は同じ id のまま");
        assert_eq!(new.clips.len(), 1);
        let lane_targets: Vec<_> = new.automation_lanes.iter().map(|l| (l.id, l.target.clone())).collect();
        assert_eq!(lane_targets, before.automation_lanes.iter().map(|l| (l.id, l.target.clone())).collect::<Vec<_>>(), "フェーダーのレーンは不変条件の後も残る");
        let copied = new.automation_lanes[0].clips[0].content_id;
        assert_ne!(copied, volume_content, "レーンの中身は独立に複製する");
        assert_eq!(song.clip_contents.get(&copied), song.clip_contents.get(&volume_content));
        let [pan, depth] = new.mod_routings.as_slice() else { panic!("フェーダーの変調とその深さだけを写す: {:?}", new.mod_routings) };
        assert_eq!(pan.target, AutomationTarget::TrackBuiltin(B::Pan));
        assert!(pan.id != pan_routing && pan.source_id == lfo, "変調は新しい id で同じソースを指す");
        assert_eq!(depth.target, AutomationTarget::ModRoutingDepth { routing_id: pan.id }, "深さは複製した変調を指し直す");

        let old = song.track_by_id(src).expect("src");
        let muted = |clip| old.clip_by_id(clip).expect("clip").muted;
        assert!(!old.muted && muted(source_clip) && !muted(other_clip), "元トラックは鳴り続け、焼いたクリップだけを mute する");
        assert_eq!((old.automation_lanes.clone(), old.mod_routings.clone(), old.sends.clone(), old.solo), (before.automation_lanes, before.mod_routings, before.sends, before.solo), "元トラックの中身は触らない");
        let tap = |dev| song.native_by_id(dev).and_then(|n| n.aux_input).map(|r| r.tap);
        assert_eq!(tap(post_fader_sc), Some(AudioTap::post_fader(src)), "元トラックは鳴り続けるので SC は付け替えない");
        assert_eq!(tap(post_fx_sc), Some(AudioTap::new(TapSource::Track(src), TapPoint::PostFx)));
        assert_eq!(song.mod_sources[0].follower().and_then(|(t, _)| t.copied()), Some(AudioTap::post_fader(src)));
    }
}
