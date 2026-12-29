//! handler::glue — 選択範囲の Glue (結合)
//!
//! **audio は焼き込み** (選択範囲を 1 本の WAV へ offline render して 1 clip / 1 event に
//! 置換)、字幕は隣り合う同じ字幕だけをつなぎ ([`join_subtitles`])、それ以外の kind は非破壊 merge。設計正本は
//! [`docs/plan_glue_bake.md`](../../../docs/plan_glue_bake.md)。
use crate::state::*;
use crate::note_ops::resolve_note_overlaps;
use common::lyric_text::{JoinPart, join_lyrics};
use common::model::{
    Clip, ClipContent, ClipFade, ClipKey, LaneRef, MidiContent, Note, Song, TimeSelection,
    TimedEvent, join_pieces, same_beat, spans_overlap,
};
use std::collections::BTreeMap;

/// `J` (Glue) の焼き込み 1 トラック分 (`docs/plan_glue_bake.md` §4)。
/// 完了通知で `frames` が埋まり、全 job が揃った時点でまとめて song へ適用する。
#[derive(Debug, Clone)]
pub struct GlueBakeJob {
    /// 焼き込み対象のトラック (安定 id)。IPC echo の照合にも使う。
    pub track_id: u32,
    pub out_path: std::path::PathBuf,
    pub source_path: common::model::AudioSourcePath,
    /// どこまで通して焼き、どこへ戻すか。
    pub route: common::model::BakeRoute,
    /// 新 content の名前 (= 範囲の最も早いクリップの名前)。
    pub name: String,
    /// render 済み frames (完了通知で埋まる)。
    pub frames: u64,
}

/// `J` (Glue) の焼き込み待ち。
///
/// render 中に選択が動いても適用先は動かさないので、実行時の選択範囲を退避して持つ。
/// トラックは **1 本ずつ順に** 焼く (engine の offline render は同時 1 本)。
#[derive(Debug, Clone)]
pub struct PendingGlueBake {
    /// `J` を押した時点の選択範囲 (= 結合範囲)。
    pub sel: TimeSelection,
    pub jobs: Vec<GlueBakeJob>,
    /// 実行中 job の index。
    pub current: usize,
    /// `J` の履歴ラベル (完了を運ぶ `BounceClipFxComplete` の名前で積まない)。
    pub label: &'static str,
}

/// Glue の対象種別 (= 1 トラック内で 1 つに畳める content variant)。
/// 混在は結合できない (`Automation` は `Track.clips` に居ないので候補に無い)。
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum GlueKind {
    Midi,
    Audio,
    Video,
    Image,
    Text,
}

/// clip の内容窓 `[win_start, win_end)` (content-local 拍) で event を切り出し、`shift` 拍ずらす
/// (video / image 共通)。
///
/// Glue は複数 clip を **1 つの新しい content へ焼き込む**破壊的操作なので、
/// 「鳴っている範囲」をそのまま新 event として作り直す必要がある (窓は clip 側に
/// 残せない)。 切り出しは分割と同じ [`common::model::event_piece`] — 映像の source 時刻 (take の頭) と
/// 窓の端を跨ぐ fade のランプが、窓の中で見えていた姿のまま残る。
fn crop_event<E: TimedEvent>(ev: &E, win_start: f64, win_end: f64, shift: f64) -> Option<E> {
    let (c0, c1) = (ev.start().max(win_start), ev.end().min(win_end));
    if c1 <= c0 {
        return None;
    }
    let mut out = common::model::event_piece(ev, c0, c1);
    out.set_window(out.start() + shift, out.len_beats());
    Some(out)
}

/// MIDI / 映像 / 画像の結合素材 (窓で切り出して combined-local 拍へ寄せ終えたもの)。
#[derive(Default)]
struct Fragments {
    /// id は集めた順の仮の通し番号 (元のクリップの id は content ごとなので重なりうる。[`merged_content`] が振り直す)。
    midi_notes: Vec<Note>,
    /// r.md #159: 仮の id → 元のクリップの、そのノートの置いた時点のコードの記録 (系統ごと)。
    midi_basis: Vec<common::model::NoteChordBasis>,
    /// id は集めた順の仮の通し番号。
    video_events: Vec<common::model::VideoEvent>,
    /// 映像の片の、見えている頭の素材 (仮の id)。
    video_heads: Vec<common::model::RawHead>,
    image_events: Vec<common::model::ImageEvent>,
    /// まとめた歌詞の本文と読みの表 (`docs/plan_note_ownership.md` §3)。
    lyrics: (String, BTreeMap<String, String>),
}

/// clip 1 つの kind。`Track.clips` から辿れない variant は `None`。
fn clip_glue_kind(song: &Song, key: ClipKey) -> Option<GlueKind> {
    let clip = song.clip_by_key(key)?;
    match song.clip_contents.get(&clip.content_id)? {
        ClipContent::Midi(_) => Some(GlueKind::Midi),
        ClipContent::Audio(_) => Some(GlueKind::Audio),
        ClipContent::Video(_) => Some(GlueKind::Video),
        ClipContent::Image(_) => Some(GlueKind::Image),
        ClipContent::Text(_) => Some(GlueKind::Text),
        // Automation clips don't live in `Track.clips` so a stale link here is
        // unreachable, but be defensive and treat it as "結合できない"。
        ClipContent::Automation(_) => None,
    }
}

/// refs の kind を 1 つに畳む。混在 / 未知が混ざれば `None` (= そのトラックは skip)。
fn glue_kind_of(song: &Song, refs: &[ClipKey]) -> Option<GlueKind> {
    let mut kind: Option<GlueKind> = None;
    for r in refs {
        let this = clip_glue_kind(song, *r)?;
        match kind {
            None => kind = Some(this),
            Some(prev) if prev != this => return None,
            _ => {}
        }
    }
    kind
}

/// MIDI / 映像 / 画像の素材集め。
///
/// r.md #44: clip は content への「窓」なので、
/// (a) content-local 拍 → combined-local 拍の換算は clip 開始ではなく **content 原点**
///     (`content_origin_beat`) 基準、
/// (b) 窓の外の note / event は **鳴っていない**ので glue にも含めない。
/// これで左端 trim 済み clip を glue しても、隠れていた中身が復活しない。
fn collect_fragments(song: &Song, refs: &[ClipKey], combined_start: f64) -> Fragments {
    let mut frags = Fragments::default();
    let mut parts: Vec<JoinPart<'_>> = Vec::new();
    let mut carrier = song.raw_head_carrier();
    for r in refs {
        let Some(clip) = song.clip_by_key(*r) else {
            continue;
        };
        let Some(content) = song.clip_contents.get(&clip.content_id) else {
            continue;
        };
        let (win_start, win_end) = clip.content_window();
        let shift = clip.content_origin_beat() - combined_start;
        match content {
            ClipContent::Midi(midi) => {
                parts.push(JoinPart { content_id: clip.content_id, window: (win_start, win_end), content: midi });
                // sequencer と同じ gate: 発音開始が窓内の note だけ、長さは窓末尾で clamp
                // (`Clip::windowed_note_len`)。ミュートした note もミュートのまま運ぶ。
                for note in &midi.notes {
                    let Some(dur) = clip.windowed_note_len(note) else { continue };
                    let id = u32::try_from(frags.midi_notes.len()).unwrap_or(u32::MAX).saturating_add(1);
                    let all = &clip.chord_basis.notes;
                    let (lo, hi) = (all.partition_point(|b| b.note_id < note.id), all.partition_point(|b| b.note_id <= note.id));
                    frags.midi_basis.extend(all[lo..hi].iter().map(|b| common::model::NoteChordBasis { note_id: id, ..*b }));
                    frags.midi_notes.push(Note { id, start_beat: note.start_beat + shift, duration_beats: dur, ..note.clone() });
                }
            }
            ClipContent::Video(video) => {
                let mut copy = clip.clone();
                carrier.carry(*r, &mut copy);
                for ev in &video.events {
                    let Some(piece) = crop_event(ev, win_start, win_end, shift) else { continue };
                    let id = u32::try_from(frags.video_events.len()).unwrap_or(u32::MAX).saturating_add(1);
                    let head = copy.raw_heads.iter().find(|h| h.event == ev.id);
                    frags.video_heads.extend(head.map(|h| common::model::RawHead { event: id, beat: h.beat + shift, ..*h }));
                    frags.video_events.push(common::model::VideoEvent { id, ..piece });
                }
            }
            ClipContent::Image(image) => frags
                .image_events
                .extend(image.events.iter().filter_map(|ev| crop_event(ev, win_start, win_end, shift))),
            // Audio は焼き込み (`place_baked_glue_clip`)、字幕は [`join_subtitles`] が担うのでここには来ない。
            ClipContent::Audio(_) | ClipContent::Text(_) | ClipContent::Automation(_) => {}
        }
    }
    frags.lyrics = join_lyrics(&parts);
    frags
}

/// 結合した中身と、それを見せるクリップが持つもの。
struct Merged {
    content: ClipContent,
    /// r.md #159: 元のクリップの置いた時点のコードを系統ごと、振り直した note id へ写したもの。
    chord_basis: common::model::ClipChordBasis,
    /// 映像の片の、頭の素材。
    raw_heads: Vec<common::model::RawHead>,
}

/// MIDI / 映像 / 画像の結合。
///
/// 時間軸を持つ event は、分割で切り出したまま隣り合っている片を元の 1 つへつなぐ
/// ([`join_pieces`]、分割の逆)。 分割した片同士を Glue すると分割前の 1 つに戻る。映像は、テンポの違う所へ運んで素材が続かなく
/// なった片をつながず、それぞれの頭の素材を持たせる。
fn merged_content(kind: GlueKind, frags: Fragments) -> Merged {
    let mut basis = common::model::ClipChordBasis::default();
    let mut raw_heads = frags.video_heads;
    let content = match kind {
        GlueKind::Video => {
            let mut events = frags.video_events;
            let next_event_id = u32::try_from(events.len()).unwrap_or(u32::MAX).saturating_add(1);
            let breaks = |h: &common::model::RawHead| h.place == common::model::RawPlace::Carried { follows: false };
            join_pieces(&mut events, |next| !raw_heads.iter().any(|h| h.event == next.id && breaks(h)));
            raw_heads.retain(|h| events.iter().any(|e| e.id == h.event));
            ClipContent::Video(common::model::VideoContent { events, next_event_id })
        }
        GlueKind::Image => {
            let mut events = frags.image_events;
            join_pieces(&mut events, |_| true);
            ClipContent::Image(common::model::ImageContent { events })
        }
        // 音声は焼き込み (`place_baked_glue_clip`)、字幕は [`join_subtitles`] なので、ここへ来るのは MIDI だけ。
        GlueKind::Midi | GlueKind::Audio | GlueKind::Text => {
            let mut notes = frags.midi_notes;
            notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
            // glue で別 clip 由来の同一ピッチ note が時間的に重なり得るので、
            // 全 note を勝者として重なりを解消する。
            let all: Vec<u32> = notes.iter().map(|n| n.id).collect();
            resolve_note_overlaps(&mut notes, &all);
            // v29: merged content では note id を振り直す (per-content unique が不変条件)。記録も新しい id へ。
            let mut by_tmp = frags.midi_basis;
            by_tmp.sort_by_key(|b| (b.note_id, b.lineage));
            for (i, n) in notes.iter_mut().enumerate() {
                let id = i as u32 + 1;
                let lo = by_tmp.partition_point(|b| b.note_id < n.id);
                let hi = by_tmp.partition_point(|b| b.note_id <= n.id);
                basis.notes.extend(by_tmp[lo..hi].iter().map(|b| common::model::NoteChordBasis { note_id: id, ..*b }));
                n.id = id;
            }
            basis = basis.normalized();
            let (lyric_text, lyric_readings) = frags.lyrics;
            ClipContent::Midi(MidiContent { next_note_id: notes.len() as u32 + 1, notes, lyric_text, lyric_readings })
        }
    };
    Merged { content, chord_basis: basis, raw_heads }
}

/// `track_id` の範囲 `[a, b)` で隣り合う **同じ字幕** (文と見た目) を 1 つのクリップへつなぎ、つないだクリップを返す
/// (分割の逆)。 1 つのクリップは 1 つの字幕しか持てないので、違う字幕は別々のまま。
///
/// 範囲からはみ出す端は、ほかの種類の結合と同じく範囲の境界で割る。 色と声は先頭のクリップのもの (ほかの種類の結合と
/// 同じ)、fade は並びの両端のものが残る。 後ろのクリップが VOICEVOX の読み上げを始めるならつながない (その読み上げが
/// 黙って消えるため)。
fn join_subtitles(song: &mut Song, track_id: u32, (a, b): (f64, f64)) -> Vec<ClipKey> {
    let Some(track) = song.track_by_id(track_id) else {
        return Vec::new();
    };
    let vocal = track.is_voicevox_vocal();
    let text = |c: &Clip| song.clip_contents.get(&c.content_id).and_then(ClipContent::text);
    let joins = |prev: &Clip, next: &Clip| {
        same_beat(prev.song_window().1, next.start_beat)
            && prev.muted == next.muted
            && text(next).is_some_and(|t| text(prev) == Some(t) && !(vocal && next.reads_from_head(t)))
    };
    let mut clips: Vec<&Clip> = track.clips.iter().filter(|c| spans_overlap(c.song_window(), (a, b))).collect();
    clips.sort_by(|x, y| x.start_beat.total_cmp(&y.start_beat));
    let runs = clips.chunk_by(|prev, next| joins(prev, next)).filter(|run| run.len() > 1);
    let runs: Vec<Vec<ClipKey>> = runs.map(|run| run.iter().map(|c| ClipKey { track_id, clip_id: c.id }).collect()).collect();
    let mut joined = Vec::new();
    for run in runs {
        let (Some(&first), Some(&last)) = (run.first(), run.last()) else { continue };
        let head = song.split_clip(first, &[a]).last().copied().unwrap_or(first);
        song.split_clip(last, &[b]);
        let Some((end, tail)) = song.clip_by_key(last).map(|c| (c.song_window().1, c.window_fade())) else { continue };
        if let Some(track) = song.track_by_id_mut(track_id) {
            for key in &run[1..] {
                track.remove_clip_by_id(key.clip_id);
            }
        }
        if let Some(clip) = song.clip_by_key_mut(head) {
            clip.length_beats = end - clip.start_beat;
            clip.fade = ClipFade::of(&clip.window_fade().with_tail(&tail));
            joined.push(head);
        }
    }
    joined
}

impl AppData {
    /// 選択範囲 × レーンを結合する (`J`)。
    ///
    /// audio のトラックは**焼き込み** — offline render の完了を待ってから
    /// [`Self::apply_glue`] が 1 回の編集で適用する (= 1 undo step、失敗時は無変更)。
    /// audio が 1 つも無い選択は render を挟まず同期で終わる。
    pub(crate) fn action_glue_selected_clips(&mut self) {
        let Some(sel) = self.cur.selection.time.clone() else {
            self.ui_ephemeral.status_message = "Glue: 範囲を選択してください".to_string();
            return;
        };
        let label = self.cur.song_doc.event_label();
        self.glue_selection(sel, label);
    }

    /// `sel` を結合する本体 (`J` と、読み込み待ちからの再開の共通の口)。`label` = `J` の履歴ラベル。
    /// audio を焼くときは plugin の読み込みが残っていれば確定を待つ (`PendingRender::Glue`) — 再開時はそのときの
    /// Song で `sel` の中身を集め直す。
    ///
    /// ほかの描画との排他 (`refuse_render`) は **焼くときだけ**。audio の無い結合は engine を使わない
    /// ただの編集なので、ほかの編集と同じ規則に従う — 描画が走っている間は `edit_song` の書き出しロックが断り、
    /// 読み込み待ちで開始を待っている (まだ何も占有していない) 間はそのまま結合する。
    pub(crate) fn glue_selection(&mut self, sel: TimeSelection, label: &'static str) {
        let refs_by_track = self.glue_refs_by_track(&sel, false);
        if refs_by_track.is_empty() {
            tracing::warn!("Glue: 範囲内にクリップが無い");
            self.ui_ephemeral.status_message = "Glue: 範囲の中にクリップがありません".into();
            return;
        }
        let audio_tracks: Vec<u32> = refs_by_track
            .iter()
            .filter(|(_, refs)| glue_kind_of(self.cur.song_doc.song(), refs) == Some(GlueKind::Audio))
            .map(|(id, _)| *id)
            .collect();
        if audio_tracks.is_empty() {
            self.apply_glue(&sel, &BTreeMap::new(), label);
            return;
        }
        // engine の offline render は同時に 1 本 (書き出し / 解析 / Bounce / Glue の焼き込み、読み込み待ちの開始待ちを含む)。
        if self.refuse_render("Glue") {
            return;
        }
        // r.md #131: audio の結合は offline render で焼く。無効なトラックは実行系に居ないので焼けない。
        if audio_tracks.iter().any(|&id| !self.cur.song_doc.song().track_effectively_enabled(id)) {
            self.ui_ephemeral.status_message = "Glue: 無効なトラックの audio は焼けません (有効にしてから)".into();
            return;
        }
        if self.offline_render_must_wait() {
            return self.defer_render(PendingRender::Glue { sel, label });
        }
        self.start_glue_bake(sel, &audio_tracks, label);
    }

    /// 選択範囲 × レーンに掛かるクリップをトラック別 (開始拍順) に集める。
    /// `fully_inside` なら範囲に**完全に入る**ものだけ (= 境界 split 済み前提)。
    fn glue_refs_by_track(
        &self,
        sel: &TimeSelection,
        fully_inside: bool,
    ) -> BTreeMap<u32, Vec<ClipKey>> {
        let song = self.cur.song_doc.song();
        let mut out: BTreeMap<u32, Vec<(f64, ClipKey)>> = BTreeMap::new();
        for lane in &sel.lanes {
            let LaneRef::Track(track_id) = lane else {
                continue;
            };
            let Some(track) = song.track_by_id(*track_id) else {
                continue;
            };
            for clip in &track.clips {
                let hit = if fully_inside {
                    sel.contains_span(clip.start_beat, clip.length_beats)
                } else {
                    sel.intersects(clip.start_beat, clip.length_beats)
                };
                if hit {
                    out.entry(*track_id).or_default().push((
                        clip.start_beat,
                        ClipKey { track_id: *track_id, clip_id: clip.id },
                    ));
                }
            }
        }
        out.into_iter()
            .map(|(track_id, mut v)| {
                v.sort_by(|a, b| a.0.total_cmp(&b.0));
                (track_id, v.into_iter().map(|(_, k)| k).collect())
            })
            .collect()
    }

    /// audio トラックの焼き込みキューを組んで 1 本目の render を撃つ。
    fn start_glue_bake(&mut self, sel: TimeSelection, tracks: &[u32], label: &'static str) {
        if sel.end_beat <= sel.start_beat.max(0.0) {
            self.ui_ephemeral.status_message = "Glue: 焼き込みを開始できませんでした".into();
            return;
        }
        let refs_by_track = self.glue_refs_by_track(&sel, false);
        let mut jobs: Vec<GlueBakeJob> = Vec::with_capacity(tracks.len());
        for &track_id in tracks {
            // 新 content の名前は範囲の最も早いクリップから借りる (従来の merge と同じ)。
            let name = refs_by_track
                .get(&track_id)
                .and_then(|refs| refs.first().copied())
                .and_then(|r| self.cur.song_doc.song().clip_by_key(r))
                .map(|c| self.cur.song_doc.song().content_name(c.content_id).to_string())
                .unwrap_or_default();
            let Some((out_path, source_path)) = self.bounce_output_path(&name, "_glue") else {
                return;
            };
            let song = self.cur.song_doc.song();
            let contents = refs_by_track.get(&track_id).into_iter().flatten();
            let contents = contents.filter_map(|r| song.clip_contents.get(&song.clip_by_key(*r)?.content_id));
            jobs.push(GlueBakeJob {
                track_id,
                route: song.bake_route(track_id, contents),
                out_path,
                source_path,
                name,
                frames: 0,
            });
        }
        if jobs.is_empty() {
            return;
        }
        // 断る理由を全部確かめてから (焼かないのに録音だけが終わらないように)。
        self.settle_song_before_bake();
        self.cur.pipc.pending_glue_bake = Some(PendingGlueBake { sel, jobs, current: 0, label });
        if !self.send_glue_bake(0) {
            self.abort_glue_bake("Glue: 焼き込みを開始できませんでした".into());
        }
    }

    /// `index` 番目の job を engine へ投げる (対象トラックだけを残した song を積んでから
    /// 範囲を offline render)。
    fn send_glue_bake(&mut self, index: usize) -> bool {
        // 前の 1 本を焼いている間に Rec を押していれば、その録音もここで終える。
        self.end_recordings_for_bake();
        let Some(pending) = self.cur.pipc.pending_glue_bake.as_ref() else {
            return false;
        };
        self.ui_ephemeral.status_message = format!("Glue: {} トラックを焼き込み中...", pending.jobs.len());
        let (start_beat, end_beat) = (pending.sel.start_beat.max(0.0), pending.sel.end_beat);
        let Some(job) = pending.jobs.get(index) else {
            return false;
        };
        let (track_id, path, route) = (job.track_id, job.out_path.clone(), job.route);
        // 素材の音だけを焼く (楽器まで通すかは `BakeRoute`。`RenderScope::Sources`、`docs/plan_glue_bake.md` §3): 焼いた音は元のトラックへ
        // 戻り、再生時にトラックの fx / フェーダーと master をもう一度通る。
        let Some(isolated) = self.cur.song_doc.song().isolated_track(track_id) else {
            return false;
        };
        if let Some(p) = self.cur.pipc.pending_glue_bake.as_mut() {
            p.current = index;
        }
        // Glue の単位は範囲 × トラックなので「元 clip」は 1 つに定まらない (0)。
        // echo は path + track で照合する (`handle_glue_bake_complete`)。
        // 素材だけの render なので曲頭から積み上げる意味が無い (= 範囲頭から cold)。楽器を通すときは要る。
        let source = ClipKey { track_id, clip_id: 0 };
        self.send_bake(isolated, path, source, (start_beat, end_beat), route.through_instrument, route.scope());
        true
    }

    /// `BounceClipFxComplete` が Glue の焼き込み宛だったら処理して `true`。
    /// (bounce の完了処理と同じ通知を共有するので、先にこちらで引き取る。)
    pub(crate) fn handle_glue_bake_complete(
        &mut self,
        path: &std::path::Path,
        source_track: u32,
        error: Option<&str>,
        frames: u64,
    ) -> bool {
        let Some(pending) = self.cur.pipc.pending_glue_bake.as_mut() else {
            return false;
        };
        let index = pending.current;
        let Some(job) = pending.jobs.get_mut(index) else {
            return false;
        };
        if job.track_id != source_track || job.out_path != path {
            // 別 render の完了 (respawn 後の残骸等)。進行中の Glue は壊さない。
            return false;
        }
        if let Some(err) = error {
            self.abort_glue_bake(format!("Glue: 焼き込みに失敗しました ({err})"));
            return true;
        }
        if frames == 0 {
            self.abort_glue_bake("Glue: 焼き込み結果が空です".into());
            return true;
        }
        job.frames = frames;
        let next = index + 1;
        if next < pending.jobs.len() {
            if !self.send_glue_bake(next) {
                self.abort_glue_bake("Glue: 焼き込みを継続できませんでした".into());
            }
            return true;
        }
        // 全トラック完了 → engine を live へ戻してから 1 回の編集で適用する。
        self.send_plugin(common::protocol::PluginCommand::SetRenderMode(
            common::protocol::RenderMode::Realtime,
        ));
        let Some(mut done) = self.cur.pipc.pending_glue_bake.take() else {
            return true;
        };
        // 焼いている間に別のフォルダへ Save As していれば、WAV を今の bundle へ移す。
        if let Err(e) = done.jobs.iter_mut().try_for_each(|j| self.settle_render_output(&mut j.out_path, &j.source_path)) {
            self.cur.pipc.pending_glue_bake = Some(done);
            self.abort_glue_bake(format!("Glue: {e}"));
            return true;
        }
        let baked: BTreeMap<u32, GlueBakeJob> =
            done.jobs.into_iter().map(|j| (j.track_id, j)).collect();
        self.apply_glue(&done.sel, &baked, done.label);
        // 適用**後**に engine の song を戻す (= 焼き上がった song をそのまま届ける)。
        // 先に戻すと isolated → 旧 song → 次フレームの epoch flush で新 song、と
        // LoadSong が 2 度走り、その間 engine は結合前の song で鳴る。
        self.restore_engine_song_after_bounce();
        true
    }

    /// 走っている焼き込みを外から止める (タブを閉じた / 曲を切り替えた / 子プロセスが切れた)。止めたら `true`。
    /// 完了や失敗の返事を受けた後は `abort_glue_bake` だけでよい — `CancelExport` は engine の描画すべてに効く。
    pub(crate) fn cancel_glue_bake(&mut self, message: &str) -> bool {
        if self.cur.pipc.pending_glue_bake.is_none() {
            return false;
        }
        self.send_audio(common::protocol::AudioCommand::CancelExport);
        self.abort_glue_bake(message.into());
        true
    }

    /// 焼き込みを中断する。**何も変更せず**、出力ファイルを消して engine を戻す
    /// (全か無かの原則、`docs/plan_glue_bake.md` §4)。
    pub(crate) fn abort_glue_bake(&mut self, message: String) {
        if let Some(pending) = self.cur.pipc.pending_glue_bake.take() {
            for job in &pending.jobs {
                let _ = std::fs::remove_file(&job.out_path);
            }
        }
        self.send_plugin(common::protocol::PluginCommand::SetRenderMode(
            common::protocol::RenderMode::Realtime,
        ));
        self.restore_engine_song_after_bounce();
        tracing::warn!(%message, "Glue bake aborted");
        self.ui_ephemeral.status_message = message;
    }

    /// 結合を song へ適用する。`baked` に居るトラックは焼いた WAV へ置換、
    /// 字幕は同じ字幕どうしをつなぎ、それ以外は非破壊 merge。**1 gesture = 1 undo step** (`label` = `J` の履歴ラベル)。
    fn apply_glue(&mut self, sel: &TimeSelection, baked: &BTreeMap<u32, GlueBakeJob>, label: &'static str) {
        if !sel.start_beat.is_finite() || !sel.end_beat.is_finite() {
            return;
        }
        // **結合できるトラックだけを切る。** 境界 split は破壊的なので、混在で結合を
        // 断るトラックや render できなかったトラックまで切ると、「何も結合していないのに
        // クリップだけ切り刻まれて残る」 (= 全か無かの原則を破る、
        // `docs/plan_glue_bake.md` §4)。
        let (a, b) = (sel.start_beat, sel.end_beat);
        let mut tracks: Vec<u32> = Vec::new();
        let mut subtitle_tracks: Vec<u32> = Vec::new();
        for (track_id, refs) in self.glue_refs_by_track(sel, false) {
            match glue_kind_of(self.cur.song_doc.song(), &refs) {
                // audio は焼けたトラックだけ (render 失敗は無変更)。
                Some(GlueKind::Audio) if baked.contains_key(&track_id) => tracks.push(track_id),
                Some(GlueKind::Audio) | None => {}
                Some(GlueKind::Text) => subtitle_tracks.push(track_id),
                Some(GlueKind::Midi | GlueKind::Video | GlueKind::Image) => tracks.push(track_id),
            }
        }
        // `J` は 1 回の操作なので 1 undo step に束ねる。 境界の分割 (1 回) と
        // トラックごとの結合 (N 回) が別々の step になると、1 回の `J` を戻すのに
        // N+1 回 Undo が要る。**非同期の完了から呼ばれる**ので、進行中のドラッグの
        // bracket は横取りせず退避して戻す。
        let gesture = self.cur.song_doc.enter_own_gesture(label);
        // **範囲の境界でクリップを割ってから集める。** はみ出した部分は元のクリップと
        // して残り、範囲の中身だけが 1 クリップへ焼き込まれる (Live の `Ctrl+E`
        // "Split Clip at Selection" と同じ切り出し、`docs/plan_range_selection.md` §7.1)。
        if !tracks.is_empty() {
            self.edit_song(|song| super::split::split_tracks_by_hand(song, &tracks, &[a, b]));
        }

        let mut new_refs: Vec<ClipKey> = Vec::new();
        let mut decoded: Vec<(common::model::AudioSourceId, std::path::PathBuf)> = Vec::new();
        let mut glued_count = 0usize;
        let mut had_mixed_kind = false;
        for (track_id, refs) in self.glue_refs_by_track(sel, true) {
            if refs.is_empty() {
                continue;
            }
            // 混在は**そのトラックだけ**飛ばす (旧実装は 1 トラックの混在で以降の全
            // トラックを skip しつつ、先に結合済みのトラックの編集は残していた)。
            // ここに来る前に「切ったトラック」だけへ絞ってあるので、混在トラックは
            // 切られてもいない。
            let Some(kind) = glue_kind_of(self.cur.song_doc.song(), &refs) else {
                had_mixed_kind = true;
                continue;
            };
            if !tracks.contains(&track_id) {
                continue;
            }
            let placed = if kind == GlueKind::Audio {
                let Some(job) = baked.get(&track_id) else {
                    // render できなかったトラックには触れない。
                    continue;
                };
                self.place_baked_glue_clip(sel, track_id, &refs, job, &mut decoded)
            } else {
                self.place_merged_glue_clip(sel, track_id, &refs, kind)
            };
            if let Some(key) = placed {
                new_refs.push(key);
                glued_count += 1;
            }
        }
        for &track_id in &subtitle_tracks {
            let mut joined = Vec::new();
            self.edit_song_checked(|song| {
                joined = join_subtitles(song, track_id, (a, b));
                !joined.is_empty()
            });
            glued_count += joined.len();
            new_refs.extend(joined);
        }
        self.cur.song_doc.leave_own_gesture(gesture);

        // 焼いた WAV を即再生できるよう decode cache へ (失敗しても保存/再読込で回復)。
        for (source_id, path) in decoded {
            match crate::import_audio::decode_audio(&path) {
                Ok(buffer) => {
                    self.cur.media.audio_source_cache.insert(source_id, std::sync::Arc::new(buffer));
                }
                Err(e) => tracing::warn!(
                    error = %e, path = %path.display(),
                    "Glue: 焼き込み WAV の decode に失敗 (次の保存/読込で回復)"
                ),
            }
        }

        if glued_count == 0 {
            self.ui_ephemeral.status_message = if had_mixed_kind {
                "Glue: 種類が混在しているため結合できません".into()
            } else if !subtitle_tracks.is_empty() {
                "Glue: つなげる字幕がありません (文と見た目が同じで隣り合う字幕だけをつなぎます)".into()
            } else {
                "Glue: 範囲の中にクリップがありません".into()
            };
            return;
        }
        tracing::info!(glued_count, ?new_refs, "Glue completed");
        self.select_new_clips(&new_refs);
        self.ui_ephemeral.status_message = if had_mixed_kind {
            format!("Glue: {glued_count} 箇所を結合しました (種類が混在したトラックは除外)")
        } else {
            format!("Glue: {glued_count} 箇所を結合しました")
        };
    }

    /// 焼いた WAV を指す 1 clip / 1 event を置く (元 clip は消す)。
    fn place_baked_glue_clip(
        &mut self,
        sel: &TimeSelection,
        track_id: u32,
        refs: &[ClipKey],
        job: &GlueBakeJob,
        decoded: &mut Vec<(common::model::AudioSourceId, std::path::PathBuf)>,
    ) -> Option<ClipKey> {
        let wav = common::model::BakedWav {
            path: job.source_path.clone(),
            sample_rate: self.ipc.sample_rate,
            frames: job.frames,
        };
        let (start, len) = (sel.start_beat, sel.len_beats());
        let window = (sel.start_beat, sel.end_beat);
        let (name, after_instrument) = (job.name.clone(), job.route.after_instrument);
        let clip_ids: Vec<u32> = refs.iter().map(|r| r.clip_id).collect();
        let refs = refs.to_vec();
        let placed = self.edit_song(move |song| {
            song.track_by_id(track_id)?;
            // 焼き込み結果は範囲ちょうどに見える 1 event (窓は先頭から)。tail の持ち方と
            // 鳴らし方は `Song::add_baked_audio` (bounce と共通の SSoT) が決める。
            let (source_id, content) = song.add_baked_audio(wav, window, 0.0, after_instrument);
            let event = content.events.first().cloned()?;
            let content_id = song.alloc_content(ClipContent::Audio(content), name);
            let mut clip = Clip {
                start_beat: start,
                length_beats: len,
                content_id,
                // mute は焼いた音に反映済み (鳴っていた音がそのまま WAV になっている)。
                ..Clip::default()
            };
            // r.md #159: 焼いた音 (= 書いた音) を元のクリップの素材と同じ基準で動かす (元を消す前に写す)。
            clip.chord_basis = song.baked_chord_basis(&refs, &clip, &event);
            let track = song.track_by_id_mut(track_id)?;
            // 住所が id なので「後ろから消して index の詰まりを避ける」儀式は要らない。
            for id in &clip_ids {
                track.remove_clip_by_id(*id);
            }
            let clip_id = song.place_clip(track_id, clip)?;
            Some((source_id, ClipKey { track_id, clip_id }))
        })?;
        let (source_id, key) = placed?;
        decoded.push((source_id, job.out_path.clone()));
        Some(key)
    }

    /// MIDI / 映像 / 画像の非破壊 merge (元 clip の中身を 1 content へ寄せる)。
    fn place_merged_glue_clip(
        &mut self,
        sel: &TimeSelection,
        track_id: u32,
        refs: &[ClipKey],
        kind: GlueKind,
    ) -> Option<ClipKey> {
        // **結合範囲 = 選択範囲そのもの** (`docs/plan_range_selection.md` §7.1)。
        // 範囲が中身より広ければ、前後の空白は content 内の「何も無い区間」として
        // 自然に表現される (`content_offset_beats` を負にする必要は無い)。
        let (start, len) = (sel.start_beat, sel.len_beats());
        let song = self.cur.song_doc.song();
        let name = refs
            .first()
            .and_then(|r| song.clip_by_key(*r))
            .map(|c| song.content_name(c.content_id).to_string())
            .unwrap_or_default();
        let Merged { content: new_content, chord_basis, raw_heads } = merged_content(kind, collect_fragments(song, refs, start));
        // merged clip は最初 (= 最も早い) の source clip の声 / mute を採用
        // (複数声混在時のポリシー)。 source 削除前に capture する。
        let meta = refs.first().and_then(|r| song.clip_by_key(*r)).map(|c| {
            (c.speaker_id, c.singer_name.clone(), c.style_name.clone(), c.talk, c.muted)
        });
        let (speaker_id, singer_name, style_name, talk, muted) =
            meta.unwrap_or((0, String::new(), String::new(), None, false));
        let clip_ids: Vec<u32> = refs.iter().map(|r| r.clip_id).collect();
        self.edit_song(move |song| {
            let content_id = song.alloc_content(new_content, name);
            let track = song.track_by_id_mut(track_id)?;
            for id in &clip_ids {
                track.remove_clip_by_id(*id);
            }
            let clip = Clip {
                start_beat: start,
                length_beats: len,
                content_id,
                muted,
                speaker_id,
                singer_name,
                style_name,
                talk,
                chord_basis,
                raw_heads,
                ..Clip::default()
            };
            let clip_id = song.place_clip(track_id, clip)?;
            Some(ClipKey { track_id, clip_id })
        })?
    }
}
