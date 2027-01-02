//! handler::note_nudge — r.md #67: カーソルキーによるノート編集 (移動 / 伸縮 / 音程) と、
//! ナッジ後の追従スクロール (試聴は `handler/note_audition.rs`)。
//!
//! 続けて押している間は、1 押しごとに**押し始めの姿**から置き直す ([`NudgeRun`])。ドラッグと同じく、途中で通り過ぎただけの
//! ノートは切れず、伸びたクリップも、戻せば元に戻る。取り消しの段の区切り ([`StreamGesture`]、1 秒) とは別で、書いた所にほかの
//! 編集が入るか、別の選択で押すまで続く。
use crate::state::*;
use crate::app_types::*;
use crate::event::*;
use crate::note_ops::{NoteLookup, NoteRef};
use std::borrow::Cow;
use std::collections::HashMap;
use std::collections::hash_map::Entry;

use common::model::{ClipContent, ContentId, MIN_NOTE_LEN_BEATS, MidiContent, NoteLanding, NoteLimits, NoteSlots, NoteSource, NoteStop, NoteWant, same_beat};

/// カーソルキーで動かし続けているノート。
#[derive(Debug, Clone)]
pub struct NudgeRun {
    /// 書き換わった所の、押し始めの値。
    before: NoteSlots,
    /// 同じ所の、直前に書いた値。曲がこのとおりでなければ、間にほかの編集が入っている。
    after: NoteSlots,
    notes: Vec<NudgedNote>,
    /// 一緒に選んであるが、動かさないノート (ロック中のトラックのもの・リンクした写しの側の同じノート)。
    others: Vec<NoteKey>,
    /// 直前に書いた後の選択 (範囲で選ぶので、間に居るほかのノートが入ることがある)。
    selection: Vec<NoteKey>,
    /// `selection` のうち、ロック中で動かせないもの。
    locked: Vec<NoteKey>,
    /// 直前に書いた後の、編集中のクリップ。
    target: Option<ClipKey>,
    /// 直前の 1 押しでピアノロールに開いたクリップ。次の 1 押しで居なくなれば (通り過ぎただけなら)、閉じる。
    joined: Vec<ClipKey>,
    /// 直前に下の帯へ出した、変わることの文。
    told: String,
}

/// 動かしているノート 1 つ。拍はピアノロールの軸の拍。
#[derive(Debug, Clone)]
struct NudgedNote {
    /// 押し始めの住所・始まり・高さ。
    key: NoteKey,
    was: (f64, u8),
    /// 今の住所。隣のクリップへ移ると変わる。
    now: NoteKey,
    /// 行き先。
    start: f64,
    len: f64,
    pitch: u8,
    /// Snap on Draw で `pitch` に寄せる前の高さ ([`AppData::nudged_pitch`])。
    asked: u8,
}

impl AppData {
    /// カーソルキー 1 押しが動かす拍数。
    ///
    /// - `Grid`: ピアノロールの現在のスナップ 1 つ分。 スナップ OFF / `Off` のときは
    ///   「グリッド」 が定義できないので `Fine` に倒す (Ableton Live / Bitwig と同じ)。
    /// - `Bar`: 1 小節 (`time_sig.0 * 4 / time_sig.1` 拍)。
    /// - `Fine`: グリッド 1 つの 1/16。 スナップ設定が `Off` でも 1/16 音符基準で決まる
    ///   (= 何も設定していなくても常に微調整できる)。
    ///
    /// 戻り値は必ず正の有限値。
    #[must_use]
    pub fn nudge_beat_unit(&self, step: NudgeStep) -> f64 {
        let cfg = crate::view::snap::editor_snap_config(self);
        let zoom = self.pianoroll_zoom_x();
        // スナップ OFF でも「選ばれている分割」 は決まっている (`SnapConfig::grid_unit`)。
        let selected_unit = cfg
            .grid_unit(zoom)
            .filter(|u| u.is_finite() && *u > 0.0)
            // `SnapMode::Off` は `beat_unit` が None。 1/16 音符 (= ピアノロール既定) を基準に。
            .unwrap_or(0.25);
        match step {
            NudgeStep::Bar => common::note_value::beats_per_bar(self.cur.song_doc.song().time_sig),
            NudgeStep::Grid if cfg.is_active(false) => selected_unit,
            // Alt (Fine) と「スナップ OFF での Grid」 は同じ微移動量。
            NudgeStep::Grid | NudgeStep::Fine => selected_unit / 16.0,
        }
    }

    /// 選択ノートのうち **いま編集できるもの**。同じノートが複数のクリップに出ているときは 1 つにまとめ、鳴っている側、
    /// その中では対象クリップの側を残す (ドラッグは掴んだ側を残す、`widgets::piano_roll::note_drag`)。
    ///
    /// ロック中クリップのノートは除外する。 **除外を delta 決定の前に
    /// やる** のが要点で、 ロック中の音が端に居るせいで選択全体が動かない、 を防ぐ。
    pub(super) fn editable_selected_notes(&self) -> Vec<NoteRef<'_>> {
        let shown = self.shown_pianoroll_clips();
        let target = self.pianoroll_target_in(&shown);
        let homes = self.note_homes(&shown);
        let mut lookup = NoteLookup::new(self.cur.song_doc.song());
        let mut seen: HashMap<(ContentId, u32), usize> = HashMap::new();
        let mut out: Vec<NoteRef<'_>> = Vec::new();
        let rank = |n: &NoteRef<'_>| (!n.is_hidden(), Some(n.key.clip) == target);
        for n in self.selected_notes().filter(|n| !self.is_pianoroll_clip_locked_in(&shown, n.key.clip)) {
            let Some(n) = lookup.get(homes.of(&n)) else { continue };
            match seen.entry((n.clip.content_id, n.note.id)) {
                Entry::Vacant(e) => {
                    e.insert(out.len());
                    out.push(n);
                }
                Entry::Occupied(e) if rank(&n) > rank(&out[*e.get()]) => out[*e.get()] = n,
                Entry::Occupied(_) => {}
            }
        }
        out
    }

    /// 続けて動かしているところなら、その続き。そうでなければ、選んでいるノートで始める。動かせるノートが無ければ `None`。
    fn nudge_run(&mut self) -> Option<NudgeRun> {
        let last = self.cur.peph.nudge_run.take();
        let selection = self.selected_note_ids();
        let (locked, target) = (self.locked_among(&selection), self.pianoroll_target_clip());
        let song = self.cur.song_doc.song();
        let goes_on = |run: &NudgeRun| {
            run.selection == selection && run.locked == locked && run.target == target && run.after.reread(song) == run.after
        };
        if let Some(run) = last.filter(goes_on) {
            return Some(run);
        }
        let held = |n: &NoteRef<'_>| {
            let (start, pitch) = (n.origin + n.note.start_beat, n.note.pitch);
            NudgedNote { key: n.key, was: (start, pitch), now: n.key, start, len: n.note.duration_beats, pitch, asked: pitch }
        };
        let notes: Vec<NudgedNote> = self.editable_selected_notes().iter().map(held).collect();
        if notes.is_empty() {
            return None;
        }
        let before = song.note_slots(&NoteLanding::default(), notes.iter().map(|n| n.key.clip));
        let moving: std::collections::HashSet<NoteKey> = notes.iter().map(|n| n.key).collect();
        let others = selection.iter().copied().filter(|key| !moving.contains(key)).collect();
        Some(NudgeRun { after: before.clone(), before, notes, others, selection, locked, target, joined: Vec::new(), told: String::new() })
    }

    /// 利用者の操作でない書き込み `edit` (届いた読み。変えたら `true`) を、曲の全部の MIDI の中身に行う。派生データとして、
    /// 取り消しの履歴の中の曲にも書く。続けて動かして
    /// いる途中なら、押し始めの控えにも同じことをする (続きは切れず、次の 1 押しで書き込みが戻ることもない)。書き出し中で曲に
    /// 入らないときは、控えにも入れない。
    pub(super) fn write_midi_contents_during_nudge(&mut self, edit: impl Fn(&mut MidiContent) -> bool) {
        let song = self.cur.song_doc.song();
        let run = self.cur.peph.nudge_run.take().filter(|run| run.after.reread(song) == run.after);
        let write = |song: &mut common::model::Song| {
            let mut changed = false;
            for content in song.clip_contents.values_mut().filter_map(ClipContent::midi_mut) {
                changed |= edit(content);
            }
            changed
        };
        if self.write_derived_song(write) == Some(true) {
            self.cur.song_doc.derived_content_changed();
        }
        self.cur.peph.nudge_run = run.map(|mut run| {
            if !self.cur.song_doc.export_locked() {
                run.before.contents_mut().for_each(|content| _ = edit(content));
            }
            NudgeRun { after: run.after.reread(self.cur.song_doc.song()), ..run }
        });
    }

    fn locked_among(&self, notes: &[NoteKey]) -> Vec<NoteKey> {
        let shown = self.shown_pianoroll_clips();
        notes.iter().copied().filter(|n| self.is_pianoroll_clip_locked_in(&shown, n.clip)).collect()
    }

    /// 動かしているノートが実際に取る高さ。動いていないノートは、スケールから外れていてもそのまま。
    fn nudged_pitch(&self, n: &NudgedNote) -> u8 {
        let still = same_beat(n.start, n.was.0) && n.asked == n.was.1;
        if still { n.asked } else { self.drawn_note_pitch(n.now.clip, n.start, n.asked) }
    }

    /// 選んでいるノートを `presses` 押し分動かし、選んだままにする。`press` は 1 押し分の行き先を書き、動く先が無ければ `false`
    /// を返す ([`NoteLimits`] は押し始めの所から見たもの)。まとめて届いた分も 1 押しずつ計算する (描画の重さで結果を変えない)。
    /// 戻り値は動かしたノート。
    fn nudge_notes(
        &mut self,
        gesture: StreamGesture,
        presses: u32,
        press: impl Fn(&Self, &NoteLimits, &mut [NudgedNote]) -> bool,
    ) -> Vec<NoteKey> {
        if !self.cur.recording.midi_recording_active_notes.is_empty() {
            // 長さの決まっていない録音中のノートを控えに入れたり、別のクリップへ移したりすると、離したときの長さが付かない。
            self.ui_ephemeral.status_message = "録音中の鍵盤を離すと、ノートを動かせます".into();
            return Vec::new();
        }
        let Some(run) = self.nudge_run() else { return Vec::new() };
        let song = self.cur.song_doc.song();
        let mut base = Cow::Borrowed(song);
        if run.before != run.after {
            base.to_mut().put_note_slots(&run.before);
        }
        let clips = || run.notes.iter().map(|n| n.key.clip);
        let limits = base.note_room(clips()).limits(run.notes.iter().map(|n| (n.key.clip, n.was.0)));
        let mut next: Option<(Vec<NudgedNote>, NoteLanding)> = None;
        for _ in 0..presses {
            let mut notes = next.as_ref().map_or(&run.notes, |(notes, _)| notes).clone();
            if !press(self, &limits, &mut notes) {
                break;
            }
            let want =
                |n: &NudgedNote| NoteWant { source: NoteSource::Move(n.key), start: n.start, len: Some(n.len), pitch: n.pitch };
            let wants: Vec<NoteWant> = notes.iter().map(want).collect();
            let Ok(landing) = base.plan_note_landing(&wants, None) else { break };
            next = Some((notes, landing));
        }
        let now: HashMap<NoteKey, NoteKey> = run.notes.iter().map(|n| (n.key, n.now)).collect();
        let writes = |landing: &NoteLanding| !landing.is_noop() || run.before != run.after;
        // 曲が変わらなくても、リンクした隣の写しの同じノートへ着いたら、そちらへ移る (移らないと、何度押してもそこで止まる)。
        let moves = |landing: &NoteLanding| landing.placed().iter().any(|p| p.from.is_some_and(|from| now.get(&from) != Some(&p.to)));
        let Some((mut notes, landing)) = next.filter(|(_, landing)| writes(landing) || moves(landing)) else {
            self.cur.peph.nudge_run = Some(run);
            return Vec::new();
        };
        let before = base.note_slots(&landing, clips());
        let writes = writes(&landing) && {
            // 隣の写しの、いまと同じ所へ着いたなら、曲は変わらない (空の取り消しの段を積まない)。
            !moves(&landing) || {
                let mut result = base.clone().into_owned();
                result.land_notes(landing.clone());
                run.after.reread(&result) != run.after || before.reread(&result) != before.reread(song)
            }
        };
        let outcome = base.note_outcome(&landing);
        let target = self.pianoroll_target_clip();
        // 連続したカーソル操作は 1 undo step に畳む (押しっぱなしで 100 step は誤り)。
        self.cur.song_doc.use_stream_scope(gesture);
        let placed = match writes {
            false => Some(landing.placed().to_vec()),
            true => self.write_landing(&outcome, |song| {
                song.put_note_slots(&run.before);
                song.land_notes(landing)
            }),
        };
        let Some(placed) = placed else {
            self.cur.peph.nudge_run = Some(run);
            return Vec::new();
        };
        let told = self.describe_outcome(&outcome).join("・");
        if told.is_empty() && self.ui_ephemeral.status_message == run.told {
            // 戻して何も変わらなくなった。
            self.ui_ephemeral.status_message.clear();
        }
        let to: HashMap<NoteKey, NoteKey> = placed.iter().filter_map(|p| Some((p.from?, p.to))).collect();
        let anchor = self.cur.selection.range_anchor;
        for n in &mut notes {
            n.now = to.get(&n.key).copied().unwrap_or(n.now);
            // 隣の写しへ移ったら、Shift+クリックの起点も移る。
            if now.get(&n.key).is_some_and(|was| anchor == Some(RangeEnd::Note(*was))) {
                self.cur.selection.range_anchor = Some(RangeEnd::Note(n.now));
            }
        }
        if run.notes.first().is_some_and(|n| Some(n.now.clip) == target) {
            self.cur.peph.pianoroll_focus_clip = notes.first().map(|n| n.now.clip);
        }
        // 選択は範囲からの導出なので、動いたノートは範囲から外れる。
        let keys: Vec<NoteKey> = notes.iter().map(|n| n.now).chain(run.others.iter().copied()).collect();
        self.cur.selection.opened.clips.retain(|key| !run.joined.contains(key));
        let was = self.shown_pianoroll_clips();
        self.set_note_selection(&keys);
        let mut joined = self.shown_pianoroll_clips();
        joined.retain(|key| !was.contains(key));
        // 追うのは、増減したクリップへ位置を写した後 (写すと上書きされる)。
        self.carry_piano_roll_view();
        self.follow_nudged_notes();
        let moved = notes.iter().map(|n| n.now).collect();
        let after = before.reread(self.cur.song_doc.song());
        let (selection, target) = (self.selected_note_ids(), self.pianoroll_target_clip());
        let locked = self.locked_among(&selection);
        self.cur.peph.nudge_run =
            Some(NudgeRun { before, after, notes, others: run.others, selection, locked, target, joined, told });
        moved
    }

    /// ←/→: 選択ノートを時間軸に移動する。ドラッグと同じく、空きへ出ればクリップが小節単位で伸び、置けない所の手前で
    /// 全体が止まる ([`common::model::NoteLimits::settle`])。
    pub(crate) fn nudge_selected_notes_time(&mut self, step: NudgeStep, steps: i32) {
        let raw = self.nudge_beat_unit(step) * f64::from(steps.signum());
        // 1 小節の途中で止まるときは、格子 1 つ分の刻みで止まる。
        let unit = raw.abs().min(self.nudge_beat_unit(NudgeStep::Grid));
        self.nudge_notes(StreamGesture::NoteNudgeMove, steps.unsigned_abs(), |app, limits, notes| {
            let moved = notes.first().map_or(0.0, |n| n.start - n.was.0);
            let delta = limits.after(moved).settle(raw, NoteStop { phase: 0.0, unit: Some(unit) });
            for n in notes {
                n.start += delta;
                n.pitch = app.nudged_pitch(n);
            }
            !same_beat(delta, 0.0)
        });
    }

    /// Ctrl+←/→: 選択ノートの長さを伸縮する。
    ///
    /// 位置と同じく **集合クランプ**。 1 音ずつ下限で止めると相対的な長さの比が壊れ、
    /// 逆キーを押しても元に戻らない (可逆でなくなる)。
    pub(crate) fn nudge_selected_notes_length(&mut self, step: NudgeStep, steps: i32) {
        let raw = self.nudge_beat_unit(step) * f64::from(steps.signum());
        let moved = self.nudge_notes(StreamGesture::NoteNudgeLength, steps.unsigned_abs(), |_, _, notes| {
            let slack = crate::widgets::piano_roll::shared_slack(notes.iter().map(|n| n.len), MIN_NOTE_LEN_BEATS);
            let delta = raw.max(-slack);
            notes.iter_mut().for_each(|n| n.len += delta);
            !same_beat(delta, 0.0)
        });
        // 最後の 1 音の長さが、次に描くノートの既定長になる (端を引いたときと同じ)。
        if let Some(run) = self.cur.peph.nudge_run.as_ref().filter(|_| !moved.is_empty())
            && let Some(last) = run.notes.last()
        {
            self.cur.view.last_note_duration_beats = last.len.max(MIN_NOTE_LEN_BEATS);
        }
    }

    /// ↑/↓ (`octave = false`) / Shift+↑/↓ (`octave = true`): 選択ノートの音程を変える。
    ///
    /// **スケールが効いているときは半音ではなくスケール音 1 つ単位**で動く:
    /// - Fold 表示中は行そのものが in-scale 音なので、 半音で動かすと画面の 1 行と一致しない。
    /// - Snap on Draw 中は書くときに pitch を in-scale へ寄せる ([`Self::nudged_pitch`]) ので、
    ///   半音で動かすと吸着で押し戻されて **キーが効かない** ように見える。
    ///
    /// オクターブは Fold / Snap on Draw 中は「そのスケールの音数」 ぶんの degree
    /// (7 音音階なら 7 degree = 12 半音)。
    pub(crate) fn nudge_selected_notes_pitch(&mut self, octave: bool, steps: i32) {
        // 「スケール音 1 つ単位で動かすか」。 Fold は表示がそうなっているから、
        // Snap on Draw は書き戻しで吸着されるから (どちらも半音移動が破綻する)。
        let degree_scale = self.pianoroll_scale().filter(|sc| {
            matches!(sc.mode, crate::widgets::piano_roll::PianoRollScaleMode::Fold)
                || self.cur.view.snap_on_draw
        });
        let per_step = match (octave, degree_scale) {
            // スケールの 1 オクターブ = そのスケールの音数ぶんの degree。
            (true, Some(sc)) => i32::try_from(sc.in_scale_mask.count_ones()).unwrap_or(12).max(1),
            (true, None) => 12,
            (false, _) => 1,
        };
        let raw = steps.signum() * per_step;
        let moved = self.nudge_notes(StreamGesture::NoteNudgeMove, steps.unsigned_abs(), |app, _, notes| {
            // 寄せた後の高さから数える (画面に見えている音から 1 つ動く)。
            let delta = crate::widgets::piano_roll::clamp_shared_pitch_delta(notes.iter().map(|n| n.pitch), raw, degree_scale);
            for n in notes {
                n.asked = match degree_scale {
                    Some(sc) => sc.scale_degree_to_pitch(sc.pitch_to_scale_degree(n.pitch) + delta),
                    None => u8::try_from((i32::from(n.pitch) + delta).clamp(0, 127)).unwrap_or(n.pitch),
                };
                n.pitch = app.nudged_pitch(n);
            }
            delta != 0
        });
        if !moved.is_empty() {
            self.audition_nudged_notes(&moved);
        }
    }

    /// 動かした選択が画面外へ出たらピアノロールをスクロールして追う。
    ///
    /// 表示範囲の広さは view しか知らない (grid の px サイズ ÷ zoom) ので、widget が毎フレーム
    /// mirror している `pianoroll_viewport` を読む。まだ 1 度も描かれていないとき (= 値なし)
    /// は追従しない (見えていない物を追う必要がない)。
    ///
    /// 追従の基準は **アンカー** (最後に選んだ 1 音)。 選択集合全体を入れようとすると
    /// 広い選択ではズームを変えるしかなくなり、 意図しない表示倍率変更になる。
    fn follow_nudged_notes(&mut self) {
        let Some((visible_beats, visible_pitches)) = self.cur.peph.pianoroll_viewport else {
            return;
        };
        let Some(anchor) = self.anchor_selected_note() else {
            return;
        };
        let pitch = anchor.note.pitch;
        // widget が note を描く位置は song-absolute (= content-local + content 原点)。
        let song_start = anchor.origin + anchor.note.start_beat;
        let song_end = song_start + anchor.note.duration_beats;
        let shown = self.shown_pianoroll_clips();
        let (scroll_origin, floor) = (self.pianoroll_origin_in(&shown), self.pianoroll_scroll_floor_in(&shown));
        let rows = f64::from(visible_pitches).floor().max(1.0);
        let Some(view) = self.piano_roll_view_entry_in(&shown) else {
            return;
        };
        #[allow(clippy::cast_possible_truncation)]
        {
            let left = f64::from(view.scroll_beat) + scroll_origin;
            let right = left + visible_beats;
            if song_start < left {
                view.scroll_beat = (song_start.max(floor) - scroll_origin) as f32;
            } else if song_end > right {
                view.scroll_beat = ((song_end - visible_beats).max(floor) - scroll_origin) as f32;
            }
            // 可視 MIDI pitch 範囲は Fold / linear どちらも `[pitch_top - pitch_visible, pitch_top]`
            // (Fold は同じ範囲を in-scale 行だけで並べ直すだけ、`RowGeometry::compute`)。
            let top = i32::from(view.top_pitch);
            let bottom = top - rows as i32 + 1;
            let p = i32::from(pitch);
            if p > top {
                view.top_pitch = u8::try_from(p.clamp(0, 127)).unwrap_or(view.top_pitch);
            } else if p < bottom {
                let next = p + rows as i32 - 1;
                view.top_pitch = u8::try_from(next.clamp(0, 127)).unwrap_or(view.top_pitch);
            }
        }
    }
}
