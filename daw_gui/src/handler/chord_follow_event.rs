//! handler::chord_follow_event — コードトラックへの追従の設定の入口 (`AppEvent::ChordFollow`、r.md #157)。
//!
//! 追従の評価は `common::chord_follow` が SSoT。ここは設定 (`Song::chord_follow_enabled` /
//! `Track::follow_chords`) を `edit_song` へ通すだけで、engine / VOICEVOX / 印はフレーム末の同期と描画が
//! Song から読み直す。「鳴る音で確定」はピアノロールの薄い枠と同じ読み口 (`handler::chord_follow_view`) で
//! 書き換える。

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use common::chord_follow::OwnScope;
use common::model::{ChordFollow, Song, SourceChord};

use crate::app::ClipKey;
use crate::event::AppEvent;
use crate::event_chord::{ChordFollowEvent, FreezeTarget};
use crate::handler::chord_follow_view::ClipSoundingKeys;
use crate::state::AppData;

impl AppData {
    /// [`ChordFollowEvent`] の処理 (`AppEvent::ChordFollow` の 1 arm)。変化が無ければ undo を積まない。
    pub(crate) fn handle_chord_follow_event(&mut self, ev: ChordFollowEvent) {
        let mut refused = 0usize;
        self.edit_song_checked(|song| match ev {
            ChordFollowEvent::SetEnabled(on) => {
                let changed = song.chord_follow_enabled != on;
                song.chord_follow_enabled = on;
                changed
            }
            ChordFollowEvent::SetTracks { track_ids, mode } => {
                let targets = follow_targets(song, &track_ids);
                let cleared = clear_group_modes(song, &track_ids);
                set_modes(song, &targets, mode) | cleared
            }
            ChordFollowEvent::FreezePitch { targets } => {
                let (changed, skipped) = freeze_clips(song, &targets, true);
                refused = skipped;
                changed
            }
            ChordFollowEvent::FreezeTracks { track_ids } => {
                let track_ids = follow_targets(song, &track_ids);
                let targets: Vec<FreezeTarget> = song
                    .tracks
                    .iter()
                    .filter(|t| track_ids.contains(&t.id))
                    .flat_map(|t| {
                        t.clips.iter().map(move |c| FreezeTarget { track_id: t.id, clip_id: c.id, note_ids: Vec::new() })
                    })
                    .collect();
                // 確定してから追従を切る (切った後では鳴る音が書いた音になって確定するものが無い)。確定するのは
                // アレンジの MIDI クリップだけ — セル / オーディオは確定できず、追従が切れて書いた音に戻る
                // (`ChordFollowEvent::FreezeTracks` の doc)。
                let (frozen, _) = freeze_clips(song, &targets, false);
                set_modes(song, &track_ids, ChordFollow::Off) | frozen
            }
        });
        if refused > 0 {
            self.ui_ephemeral.status_message = format!(
                "鳴る音で確定: {refused} 個のクリップは、選んだ音だけを確定すると残りの音の鳴り方が変わるので確定しませんでした (クリップのノート全部か、トラックごと確定してください)"
            );
        }
    }

    /// クリップの右クリック「鳴る音で確定」: 対象は、右クリックしたクリップが選択に入っていれば選択の
    /// クリップ全部、でなければそのクリップだけ (鳴るノートは全部。「コードを抽出…」と同じ読み方)。
    pub(crate) fn freeze_clip_pitch(&mut self, target: ClipKey) {
        let keys = self.clip_targets(target);
        let targets = keys
            .into_iter()
            .map(|k| FreezeTarget { track_id: k.track_id, clip_id: k.clip_id, note_ids: Vec::new() })
            .collect();
        self.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch { targets }));
    }

    /// ピアノロールの「確定」: ノートを選んでいればそのノートだけ、選んでいなければ表示中のクリップの鳴るノート全部。
    pub(crate) fn freeze_shown_pitch(&mut self) {
        let selected = self.selected_note_ids();
        let targets: Vec<FreezeTarget> = self
            .shown_pianoroll_clips()
            .into_iter()
            .map(|k| {
                let note_ids = selected.iter().filter(|n| n.clip == k).map(|n| n.note).collect();
                FreezeTarget { track_id: k.track_id, clip_id: k.clip_id, note_ids }
            })
            .filter(|t| selected.is_empty() || !t.note_ids.is_empty())
            .collect();
        self.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch { targets }));
    }

    /// ピアノロールに「確定」を出すか = 表示中のアレンジのクリップに、追従するトラックのものがあるか。
    #[must_use]
    pub(crate) fn can_freeze_shown_pitch(&self) -> bool {
        let song = self.cur.song_doc.song();
        self.shown_pianoroll_clips().iter().any(|k| {
            // セルは確定できない (`ClipSoundingKeys::of`)。`Track::clip_by_id` はセルも返すので、アレンジの列を見る。
            song.track_by_id(k.track_id).is_some_and(|t| t.clip_index_by_id(k.clip_id).is_some())
                && !song.track_chord_follow(k.track_id).is_off()
        })
    }

    /// トラックの右クリックメニューでチェックを付ける追従モード: 設定が入るトラック ([`follow_targets`]: グループは
    /// 子孫) が全部同じモードならそのモード、混ざっている / 入るトラックが無いなら `None` (どれにも付けない)。
    #[must_use]
    pub(crate) fn track_menu_chord_follow(&self, track_id: u32) -> Option<ChordFollow> {
        let song = self.cur.song_doc.song();
        if !song.track_has_children(track_id) {
            return song.track_by_id(track_id).map(|t| t.follow_chords);
        }
        let targets = follow_targets(song, &[track_id]);
        let mut modes = song.tracks.iter().filter(|t| targets.contains(&t.id)).map(|t| t.follow_chords);
        let first = modes.next()?;
        modes.all(|m| m == first).then_some(first)
    }
}

/// 追従の設定 / 確定を入れるトラック: `track_ids` のうち **グループ (子を持ち自分のクリップを鳴らさない
/// [`Song::track_is_pure_group`]) は子孫に展開**し、グループ自身には入れない (追従はクリップのノート / 音源に
/// 効くので、グループに入れても子の音は変わらず印だけが出る)。入れ子は `parent_group_id` を下へ辿る (#130 の
/// 移調の lineage と同じ親子の向き。循環しても各トラックを 1 回しか見ないので止まる)。順は `song.tracks` の並び。
fn follow_targets(song: &Song, track_ids: &[u32]) -> Vec<u32> {
    let mut picked: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut seen: std::collections::HashSet<u32> = std::collections::HashSet::new();
    let mut stack: Vec<u32> = track_ids.to_vec();
    while let Some(id) = stack.pop() {
        if !seen.insert(id) {
            continue;
        }
        if song.track_is_pure_group(id) {
            stack.extend(song.tracks.iter().filter(|t| t.parent_group_id == Some(id)).map(|t| t.id));
        } else {
            picked.insert(id);
        }
    }
    song.tracks.iter().map(|t| t.id).filter(|id| picked.contains(id)).collect()
}

/// `track_ids` のうちグループ自身に残っているモード (グループになる前に入れた設定) を Off にする。グループの値は
/// 音に効かず、印だけが出て、メニューの設定は子孫へ行くので、ここで消さないと消す手段が無い。
fn clear_group_modes(song: &mut Song, track_ids: &[u32]) -> bool {
    let groups: Vec<u32> = track_ids.iter().copied().filter(|id| song.track_is_pure_group(*id)).collect();
    set_modes(song, &groups, ChordFollow::Off)
}

fn set_modes(song: &mut Song, track_ids: &[u32], mode: ChordFollow) -> bool {
    let mut changed = false;
    for t in song.tracks.iter_mut().filter(|t| track_ids.contains(&t.id)) {
        changed |= t.follow_chords != mode;
        t.follow_chords = mode;
    }
    changed
}

/// `targets` のクリップのノート (`note_ids` が空なら、鳴る全部) の書いた音を、今の追従結果で書き換える。返すのは
/// (変わったか、確定を断ったクリップの数)。
///
/// - 鳴る音は **確定前の Song で全部解いてから** 書き換える (自分の和音の検出が書き換えの途中の値を見ない)。
/// - 他のクリップ (別の位置の linked clip / セル) と content を共有していれば、先に複製してから書き換える
///   (鳴る音は位置のコードで決まるので、共有したまま書くと別の位置のクリップの音が変わる)。
/// - 追従で 0..=127 を外れて鳴っていなかったノートは、音程を残してミュートする (確定しても鳴らないまま)。
/// - r.md #159: 確定したノートの **置いた時点のコードの記録を系統を問わず消す** (確定した音 = 今のコードに対して
///   書いた音。記録が残ると、確定した音がもう一度「置いた時点のコード → 今のコード」の差だけ動く)。
/// - トラックの追従モードは変えない (確定した音がそのまま鳴る: 記録の無い旋律は書いた音のまま、和音のパートは
///   確定した和音の根音がもう今のコードの根音 / 構成音にある)。ただし `verify` なら確定した後の鳴る音を確定前と、窓の中の全ノートで比べ、
///   1 つでも違うクリップは確定しない (和音の一部の音だけを確定すると、残りの音の和音の読みが変わる)。トラック全体を
///   確定して追従を切る [`ChordFollowEvent::FreezeTracks`] は、切った後は書いた音で鳴るので比べない。
fn freeze_clips(song: &mut Song, targets: &[FreezeTarget], verify: bool) -> (bool, usize) {
    type Plan = ((u32, u32), Changes, Vec<u32>);
    let mut refused = 0usize;
    // 自分の和音は素材 (トラックのアレンジ) ごとに 1 回だけ検出する (同じトラックのクリップを束ねて確定する)。
    let mut own: HashMap<OwnScope, Arc<[SourceChord]>> = HashMap::new();
    let plans: Vec<Plan> = targets
        .iter()
        .filter_map(|FreezeTarget { track_id, clip_id, note_ids }| {
            let (track_id, clip_id) = (*track_id, *clip_id);
            let clip = song.track_by_id(track_id)?.clip_by_id(clip_id)?;
            let keys = ClipSoundingKeys::of(song, track_id, clip, &clip.chord_basis.notes, |scope| {
                Arc::clone(own.entry(scope).or_insert_with(|| common::chord_follow::own_chords_in(song, scope, None).into()))
            });
            if !keys.is_active() {
                return None;
            }
            let notes = song.clip_contents.get(&clip.content_id)?.notes()?;
            // 1 万ノートのクリップを丸ごと確定しても線形で済むよう、id の照合は集合で引く。
            let wanted: HashSet<u32> = note_ids.iter().copied().collect();
            // 1 音ずつ指していないクリップの確定は、隠れたノートに触らない (追従ごと切るときは、後で窓を広げても
            // 鳴り方が変わらないよう全部)。
            let picked = |n: &common::model::Note| {
                if wanted.is_empty() { !verify || clip.window_has_onset(n.start_beat) } else { wanted.contains(&n.id) }
            };
            let frozen: HashSet<u32> = notes.iter().filter(|n| picked(n)).map(|n| n.id).collect();
            let changes: Changes = notes
                .iter()
                .filter(|n| frozen.contains(&n.id))
                .filter_map(|n| {
                    let key = keys.key(n);
                    (key != Some(n.pitch) && !(key.is_none() && n.muted)).then_some((n.id, key))
                })
                .collect();
            let forgets = clip.chord_basis.notes.iter().any(|b| frozen.contains(&b.note_id));
            if changes.is_empty() && !forgets {
                return None;
            }
            if verify && !keeps_the_sound(song, track_id, clip, &keys, &changes, &frozen) {
                refused += 1;
                return None;
            }
            Some(((track_id, clip_id), changes, frozen.into_iter().collect()))
        })
        .collect();
    if plans.is_empty() {
        return (false, refused);
    }
    for ((track_id, clip_id), changes, frozen) in plans {
        song.forget_note_basis(track_id, clip_id, &frozen);
        let key = common::model::ClipKey { track_id, clip_id };
        song.unshare_clip(key);
        let Some(content_id) = song.clip_by_key(key).map(|c| c.content_id) else { continue };
        let Some(content) = song.clip_contents.get_mut(&content_id).and_then(|c| c.midi_mut()) else { continue };
        apply_freeze(&mut content.notes, &changes);
    }
    (true, refused)
}

/// 確定の書き換え: note id → 鳴る鍵盤 (鳴らないノートは `None` = ミュート)。
type Changes = HashMap<u32, Option<u8>>;

/// 確定の書き換え `changes` をノート列へ当てる。
fn apply_freeze(notes: &mut [common::model::Note], changes: &Changes) {
    for n in notes.iter_mut() {
        match changes.get(&n.id) {
            Some(Some(key)) => n.pitch = *key,
            Some(None) => n.muted = true,
            None => {}
        }
    }
}

/// クリップ `clip` を `changes` で確定し、`frozen` の記録を消した後も、窓の中のノートが全部、確定前 (`before`) と同じ鍵盤で鳴るか。
fn keeps_the_sound(
    song: &Song,
    track_id: u32,
    clip: &common::model::Clip,
    before: &ClipSoundingKeys<'_>,
    changes: &Changes,
    frozen: &HashSet<u32>,
) -> bool {
    let notes = song.clip_notes(clip);
    let mut after_notes = notes.to_vec();
    apply_freeze(&mut after_notes, changes);
    let basis: Vec<common::model::NoteChordBasis> =
        clip.chord_basis.notes.iter().filter(|b| !frozen.contains(&b.note_id)).copied().collect();
    let after = ClipSoundingKeys::with(song, track_id, clip, &after_notes, &basis);
    notes.iter().zip(&after_notes).filter(|(old, _)| clip.window_has_onset(old.start_beat)).all(|(old, new)| {
        let was = if old.muted { None } else { before.key(old) };
        let now = if new.muted { None } else { after.key(new) };
        was == now
    })
}

#[cfg(test)]
mod tests {
    use common::model::{Chord, ChordEvent, ChordFollow, ChordKind, Clip, ClipContent, MidiContent, Note};

    use crate::event::AppEvent;
    use crate::event_chord::{ChordFollowEvent, FreezeTarget};
    use crate::note_ops::NoteKey;
    use crate::state::AppData;

    /// トラック 1 本目に、C の 3 和音の content を共有する linked clip 2 つ (拍 0 と 8) を置き、Am [0,4) / F [8,12)
    /// の箱とモード `mode` を入れる。`(track id, [clip id; 2])`。
    fn linked_triads(app: &mut AppData, mode: ChordFollow) -> (u32, [u32; 2]) {
        let track_id = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            let content_id = song.alloc_content_id();
            let notes = [60u8, 64, 67]
                .iter()
                .zip(1u32..)
                .map(|(&pitch, id)| Note { id, start_beat: 0.0, duration_beats: 2.0, pitch, velocity: 100, muted: false, probability: 100, feel: Default::default() })
                .collect();
            song.clip_contents.insert(content_id, ClipContent::Midi(MidiContent { notes, next_note_id: 4, ..Default::default() }));
            let track = song.track_by_id_mut(track_id).expect("track");
            track.follow_chords = mode;
            for (id, start) in [(901, 0.0), (902, 8.0)] {
                track.clips.push(Clip { id, start_beat: start, length_beats: 4.0, content_id, ..Clip::default() });
            }
            for (start, root, kind) in [(0.0, 9, ChordKind::Minor), (8.0, 5, ChordKind::Major)] {
                song.place_chord(ChordEvent::new(start, 4.0, Chord::new(root, kind)));
            }
        });
        (track_id, [901, 902])
    }

    /// ピアノ (トラック 1、C の 3 和音 60 64 67) とメロディー (トラック 2、76 77 79 81 の 4 分音符) を拍 0-4 に置き、
    /// 両方を `mode` で追従させる。`(piano, melody)` の `(track id, clip id)`。
    fn piano_and_melody(app: &mut AppData, mode: ChordFollow) -> ((u32, u32), (u32, u32)) {
        app.edit_song(|song| {
            song.tracks.clear();
            for (track_id, notes) in [(1u32, vec![(0.0, 4.0, 60u8), (0.0, 4.0, 64), (0.0, 4.0, 67)]), (2, vec![
                (0.0, 1.0, 76),
                (1.0, 1.0, 77),
                (2.0, 1.0, 79),
                (3.0, 1.0, 81),
            ])] {
                let content_id = song.alloc_content_id();
                let notes: Vec<Note> = notes
                    .into_iter()
                    .zip(1u32..)
                    .map(|((start, len, pitch), id)| Note { id, start_beat: start, duration_beats: len, pitch, velocity: 100, muted: false, probability: 100, feel: Default::default() })
                    .collect();
                let next_note_id = u32::try_from(notes.len()).unwrap_or(0) + 1;
                song.clip_contents.insert(content_id, ClipContent::Midi(MidiContent { notes, next_note_id, ..Default::default() }));
                song.tracks.push(crate::app::track_with(|t| {
                    t.id = track_id;
                    t.follow_chords = mode;
                    t.clips.push(Clip { id: 10 + track_id, start_beat: 0.0, length_beats: 4.0, content_id, ..Clip::default() });
                }));
            }
        });
        ((1, 11), (2, 12))
    }

    /// クリップの鳴る音 (書いた順)。
    fn sounding(app: &AppData, (track_id, clip_id): (u32, u32)) -> Vec<u8> {
        let song = app.cur.song_doc.song();
        let clip = song.track_by_id(track_id).and_then(|t| t.clip_by_id(clip_id)).expect("clip");
        let keys = app.clip_sounding_keys(track_id, clip_id).expect("keys");
        song.clip_notes(clip).iter().filter_map(|n| keys.key(n)).collect()
    }

    /// r.md #159 のユーザーの例を帯の操作で: 空きのダブルクリックで箱を作り、ポップアップで Am を入れて閉じる
    /// (置いた = メロディーは動かない、ピアノは Am へ)。開き直して Dm に書き換えると、メロディーは Am → Dm の差だけ
    /// 動き、ピアノは Dm へ。書き換えは 1 undo step で戻る。
    #[test]
    fn placing_in_the_popup_keeps_the_melody_and_rewriting_moves_it() {
        let mut app = crate::test_support::headless_app();
        let (piano, melody) = piano_and_melody(&mut app, ChordFollow::Parallel);
        let depth = app.cur.song_doc.undo_depth();
        app.open_chord_draft(0.0, 4.0);
        assert!(app.cur.song_doc.song().chords.is_empty(), "選ぶまで曲に箱は無い");
        app.chord_popup_typed("Am".into());
        app.chord_popup_enter();
        assert_eq!(app.chord_popup_id(), None, "Enter で閉じる");
        assert_eq!(app.cur.song_doc.undo_depth(), depth + 1, "置くのは 1 undo step");
        assert_eq!(sounding(&app, piano), vec![57, 61, 64]);
        assert_eq!(sounding(&app, melody), vec![76, 77, 79, 81], "置いただけではメロディーは動かない");
        let id = app.cur.song_doc.song().chords[0].id;
        app.open_chord_popup(id);
        let depth = app.cur.song_doc.undo_depth();
        app.chord_popup_typed("Dm".into());
        app.chord_popup_enter();
        assert_eq!(sounding(&app, piano), vec![62, 66, 69]);
        assert_eq!(sounding(&app, melody), vec![81, 82, 84, 86], "書き換えると Am → Dm (+5)");
        assert_eq!(app.cur.song_doc.undo_depth(), depth + 1);
        app.handle_event(AppEvent::Undo);
        assert_eq!(sounding(&app, melody), vec![76, 77, 79, 81]);
        assert!(app.cur.song_doc.song().tracks[1].clips[0].chord_basis.is_empty(), "undo で記録も戻る");
    }

    /// 同じポップアップで Tab で作った箱へ ← で戻ってコードを直しても、作った箱なので置き直し (メロディーは動かない)。
    #[test]
    fn going_back_to_a_box_made_in_the_same_popup_still_places_it() {
        let mut app = crate::test_support::headless_app();
        let (_, melody) = piano_and_melody(&mut app, ChordFollow::Parallel);
        app.open_chord_draft(0.0, 2.0);
        app.chord_popup_typed("C".into());
        app.chord_popup_tab();
        app.chord_popup_typed("Am".into());
        app.chord_popup_commit_text();
        app.chord_popup_step(-1);
        app.chord_popup_typed("Em".into());
        app.chord_popup_enter();
        let names: Vec<u8> = app.cur.song_doc.song().chords.iter().map(|c| c.chord.root).collect();
        assert_eq!(names, vec![4, 9]);
        assert_eq!(sounding(&app, melody), vec![76, 77, 79, 81]);
    }

    /// 書き換えで動いたメロディーを鳴る音で確定すると、確定した音のまま鳴り (二重に動かない)、記録が消えるので次の
    /// 書き換えでは書き換えの差だけ 1 回動く。和音のパートも確定した後に動き直さない。
    #[test]
    fn freezing_after_a_rewrite_does_not_move_twice() {
        for mode in [ChordFollow::Parallel, ChordFollow::Narrow, ChordFollow::Bass, ChordFollow::Scale] {
            let mut app = crate::test_support::headless_app();
            let (piano, melody) = piano_and_melody(&mut app, mode);
            app.edit_song(|song| {
                song.place_chord(ChordEvent::new(0.0, 4.0, Chord::new(0, ChordKind::Major)));
            });
            let id = app.cur.song_doc.song().chords[0].id;
            app.handle_event(AppEvent::Chord(crate::event_chord::ChordTrackEvent::SetChord { ids: vec![id], chord: Chord::new(2, ChordKind::Minor) }));
            let before = [sounding(&app, piano), sounding(&app, melody)];
            let targets = [piano, melody].map(|(track_id, clip_id)| FreezeTarget { track_id, clip_id, note_ids: Vec::new() });
            app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch { targets: targets.to_vec() }));
            for (k, sound) in [piano, melody].into_iter().zip(&before) {
                assert_eq!(&written_and_sounding(&app, k.0, k.1).0, &{
                    let mut s = sound.clone();
                    s.sort_unstable();
                    s
                }, "{mode:?}: 書いた音 = 確定前の鳴る音");
            }
            assert_eq!([sounding(&app, piano), sounding(&app, melody)], before, "{mode:?}: 確定の前後で同じ音");
            assert!(app.cur.song_doc.song().tracks[1].clips[0].chord_basis.is_empty(), "{mode:?}: 記録は消える");
            // 次の書き換え (Dm → Em) では 1 回だけ動く: メロディーは書き換えの差、記録の無い旋律として。
            app.handle_event(AppEvent::Chord(crate::event_chord::ChordTrackEvent::SetChord { ids: vec![id], chord: Chord::new(4, ChordKind::Minor) }));
            let moved = sounding(&app, melody);
            if matches!(mode, ChordFollow::Parallel | ChordFollow::Bass) {
                assert_eq!(moved, before[1].iter().map(|p| p + 2).collect::<Vec<_>>(), "{mode:?}: Dm → Em の +2 だけ");
            }
        }
    }

    /// 同時に始まる 2 音の上下が確定で入れ替わったら、歌う字も入れ替わる (同時に始まる音は高い方が先に歌う)。
    #[test]
    fn freezing_that_swaps_simultaneous_notes_swaps_what_they_sing() {
        let mut app = crate::test_support::headless_app();
        let (_, melody) = piano_and_melody(&mut app, ChordFollow::Parallel);
        app.edit_song(|song| {
            song.place_chord(ChordEvent::new(0.0, 4.0, Chord::new(0, ChordKind::Major)));
        });
        let id = app.cur.song_doc.song().chords[0].id;
        app.handle_event(AppEvent::Chord(crate::event_chord::ChordTrackEvent::SetChord { ids: vec![id], chord: Chord::new(2, ChordKind::Minor) }));
        // 記録のある 1 番 (書いた音 76、鳴る音 78) に、記録の無い 5 番 (77) を重ねる。
        app.edit_song(|song| {
            let content_id = song.tracks[1].clips[0].content_id;
            let content = song.clip_contents.get_mut(&content_id).and_then(ClipContent::midi_mut).expect("midi");
            content.notes.push(Note { id: 5, duration_beats: 1.0, pitch: 77, ..Note::default() });
            content.lyric_text = "さくらんぼ".into();
        });
        let sung = |app: &AppData| {
            let song = app.cur.song_doc.song();
            let ClipContent::Midi(c) = &song.clip_contents[&song.tracks[1].clips[0].content_id] else { panic!("midi") };
            let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
            let sung = al.sung();
            [5, 1, 2].map(|id| match sung[&id] {
                common::lyric_text::Sung::Kana(kana) => kana.to_string(),
                _ => String::new(),
            })
        };
        assert_eq!((sounding(&app, melody)[0], sounding(&app, melody)[4]), (78, 77), "前提: 鳴る音では 1 番が上");
        assert_eq!(sung(&app), ["さ", "く", "ら"], "前提: 書いた音では 5 番が上");
        let targets = vec![FreezeTarget { track_id: melody.0, clip_id: melody.1, note_ids: Vec::new() }];
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch { targets }));
        assert_eq!(sung(&app), ["く", "さ", "ら"]);
    }

    /// クリップの窓の外に隠れたノートは、クリップの確定では書き換わらない。
    #[test]
    fn freezing_a_clip_leaves_its_hidden_notes_alone() {
        let mut app = crate::test_support::headless_app();
        let (_, melody) = piano_and_melody(&mut app, ChordFollow::Parallel);
        app.edit_song(|song| {
            song.place_chord(ChordEvent::new(0.0, 4.0, Chord::new(0, ChordKind::Major)));
        });
        let id = app.cur.song_doc.song().chords[0].id;
        app.handle_event(AppEvent::Chord(crate::event_chord::ChordTrackEvent::SetChord { ids: vec![id], chord: Chord::new(2, ChordKind::Minor) }));
        app.edit_song(|song| {
            let clip = &mut song.tracks[1].clips[0];
            (clip.start_beat, clip.length_beats, clip.content_offset_beats) = (2.0, 2.0, 2.0);
        });
        let frozen = sounding(&app, melody)[2..].to_vec();
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch {
            targets: vec![FreezeTarget { track_id: melody.0, clip_id: melody.1, note_ids: Vec::new() }],
        }));
        let song = app.cur.song_doc.song();
        let pitches: Vec<u8> = song.clip_notes(&song.tracks[1].clips[0]).iter().map(|n| n.pitch).collect();
        assert_ne!(frozen, vec![79, 81], "前提: 追従で動いている");
        assert_eq!(pitches, [vec![76, 77], frozen].concat());
    }

    /// 和音の一部の音だけを確定すると残りの音の鳴り方が変わる (平行移動で C の 3 和音の C だけを確定すると、残りの
    /// E G の和音の読みが変わる) ので確定しない。
    #[test]
    fn freezing_part_of_a_chord_that_would_change_the_rest_is_refused() {
        let mut app = crate::test_support::headless_app();
        let (piano, _) = piano_and_melody(&mut app, ChordFollow::Parallel);
        app.edit_song(|song| {
            song.place_chord(ChordEvent::new(0.0, 4.0, Chord::new(9, ChordKind::Minor)));
        });
        let depth = app.cur.song_doc.undo_depth();
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch {
            targets: vec![FreezeTarget { track_id: piano.0, clip_id: piano.1, note_ids: vec![1] }],
        }));
        assert_eq!(app.cur.song_doc.undo_depth(), depth, "確定しない");
        assert!(app.ui_ephemeral.status_message.contains("確定しませんでした"));
        assert_eq!(sounding(&app, piano), vec![57, 61, 64]);
    }

    /// クリップの、書いた音と鳴る音 (どちらも昇順)。
    fn written_and_sounding(app: &AppData, track_id: u32, clip_id: u32) -> (Vec<u8>, Vec<u8>) {
        let song = app.cur.song_doc.song();
        let clip = song.track_by_id(track_id).and_then(|t| t.clip_by_id(clip_id)).expect("clip");
        let notes = song.clip_contents[&clip.content_id].notes().expect("midi");
        let keys = app.clip_sounding_keys(track_id, clip_id).expect("keys");
        let mut written: Vec<u8> = notes.iter().map(|n| n.pitch).collect();
        let mut sounding: Vec<u8> = notes.iter().filter_map(|n| keys.key(n)).collect();
        written.sort_unstable();
        sounding.sort_unstable();
        (written, sounding)
    }

    /// トラックを鳴る音で確定すると、linked clip は位置ごとの鳴る音を別々の content に書き、追従が切れ、
    /// **確定の前後で鳴る音が同じ**。undo 1 回で元に戻る。
    #[test]
    fn freezing_a_track_keeps_the_sound_and_unlinks_clips_heard_at_different_chords() {
        let mut app = crate::test_support::headless_app();
        let (track_id, clips) = linked_triads(&mut app, ChordFollow::Narrow);
        let before = clips.map(|c| written_and_sounding(&app, track_id, c).1);
        // 最寄りのコード音: Am の上は G → A、F の上は E → F / G → A。
        assert_eq!(before, [vec![60, 64, 69], vec![60, 65, 69]]);
        let depth = app.cur.song_doc.undo_depth();

        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezeTracks { track_ids: vec![track_id] }));
        let song = app.cur.song_doc.song();
        assert_eq!(song.track_by_id(track_id).expect("track").follow_chords, ChordFollow::Off);
        let contents = clips.map(|c| song.track_by_id(track_id).and_then(|t| t.clip_by_id(c)).expect("clip").content_id);
        assert_ne!(contents[0], contents[1], "位置ごとに鳴る音が違うので content を分ける");
        assert_eq!(clips.map(|c| written_and_sounding(&app, track_id, c)), before.clone().map(|s| (s.clone(), s)));
        assert_eq!(app.cur.song_doc.undo_depth(), depth + 1, "確定は 1 undo step");

        app.handle_event(AppEvent::Undo);
        let [a, b] = clips.map(|c| written_and_sounding(&app, track_id, c));
        assert_eq!((a.0, b.0), (vec![60, 64, 67], vec![60, 64, 67]), "undo で書いた音に戻る");
        assert_eq!([a.1, b.1], before, "undo で追従も戻る");
    }

    /// クリップの一部のノートだけを確定すると、そのノートだけが鳴る音に書き換わり、共有していた linked clip は
    /// 元の書いた音のまま。トラックの追従は残る。
    #[test]
    fn freezing_selected_notes_rewrites_only_them() {
        let mut app = crate::test_support::headless_app();
        let (track_id, clips) = linked_triads(&mut app, ChordFollow::Narrow);
        // note id 3 = G。
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch {
            targets: vec![FreezeTarget { track_id, clip_id: clips[0], note_ids: vec![3] }],
        }));
        assert_eq!(written_and_sounding(&app, track_id, clips[0]), (vec![60, 64, 69], vec![60, 64, 69]));
        assert_eq!(written_and_sounding(&app, track_id, clips[1]), (vec![60, 64, 67], vec![60, 65, 69]));
        let song = app.cur.song_doc.song();
        assert_eq!(song.track_by_id(track_id).expect("track").follow_chords, ChordFollow::Narrow);
    }

    /// 演奏入力のリアルタイム変換: 追従するトラックで弾いた音は playhead の位置のコードへ寄る。コードの試聴が使う
    /// `transposed_preview_key` は寄せない。
    #[test]
    fn played_notes_follow_the_chord_at_the_playhead() {
        let mut app = crate::test_support::headless_app();
        let (track_id, _) = linked_triads(&mut app, ChordFollow::Narrow);
        // playhead 0 = Am: D (62) は同距離の C / E のうち上の E へ。
        assert_eq!(app.preview_key(track_id, 62), Some(64));
        assert_eq!(app.transposed_preview_key(track_id, 62), Some(62));
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::SetEnabled(false)));
        assert_eq!(app.preview_key(track_id, 62), Some(62), "曲全体のスイッチを切ると弾いた音");
    }

    /// r.md #159 Q2: 最寄りのコード音で追従するトラックで録ると、モニターで聴いた (寄せた) 音が録れ、再生でもその音で
    /// 鳴る。押している間にコードの箱をまたいでも、離した鍵盤 (弾いた鍵盤) でノートの長さが確定する。同じ音へ寄る
    /// 2 つ目の鍵は、同じ音程の重なったノートを作らず 1 つのノートを一緒に押さえる (長さは最後に離した鍵)。
    #[test]
    fn recording_writes_the_note_heard_in_the_monitor() {
        let mut app = crate::test_support::headless_app();
        let track_id = app.cur.song_doc.song().tracks[0].id;
        app.edit_song(|song| {
            for t in &mut song.tracks {
                t.armed = t.id == track_id;
                t.follow_chords = if t.id == track_id { ChordFollow::Narrow } else { ChordFollow::Off };
            }
            song.place_chord(ChordEvent::new(0.0, 2.0, Chord::new(9, ChordKind::Minor)));
            song.place_chord(ChordEvent::new(2.0, 2.0, Chord::new(5, ChordKind::Major)));
        });
        app.cur.recording.live = true;
        app.cur.transport.playhead_beat = Some(0.0);
        // Am の上の D (62) は同距離の C / E のうち上の E へ寄って聞こえる。
        assert_eq!(app.preview_key(track_id, 62), Some(64));
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 62, velocity: 100 });
        // F (65) も Am の上では E へ寄る (同じ音)。
        app.cur.transport.playhead_beat = Some(0.5);
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 65, velocity: 100 });
        app.cur.transport.playhead_beat = Some(1.0);
        app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 62 });
        app.cur.transport.playhead_beat = Some(3.0); // F の箱へ (F の上なら D は寄らない)
        app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 65 });
        let song = app.cur.song_doc.song();
        let clip = song.track_by_id(track_id).and_then(|t| t.clips.first()).expect("録ったクリップ");
        let notes = song.clip_notes(clip);
        assert_eq!(notes.iter().map(|n| (n.pitch, n.duration_beats)).collect::<Vec<_>>(), vec![(64, 3.0)]);
        let keys = app.clip_sounding_keys(track_id, clip.id).expect("keys");
        assert_eq!(keys.key(&notes[0]), Some(64), "再生でも聴いた音");
    }

    /// r.md #159 Q2: ステップ入力も、最寄りのコード音で追従するトラックでは書く位置 (ステップカーソル) のコードへ寄せた
    /// 音を書き、再生でもその音で鳴る (playhead のコードではない)。
    #[test]
    fn step_input_writes_the_note_snapped_at_the_cursor() {
        let mut app = crate::test_support::headless_app();
        let (track_id, clips) = linked_triads(&mut app, ChordFollow::Narrow);
        app.cur.transport.playhead_beat = Some(0.0); // Am の上 (D は E へ寄る)
        app.cur.recording.step_input = true;
        app.set_clip_selection(vec![crate::app::ClipKey { track_id, clip_id: clips[1] }]);
        app.cur.recording.step_run = Some(crate::state::StepRun::starting_at(crate::app::ClipKey { track_id, clip_id: clips[1] }, 3.0)); // 拍 11 = F の箱 (D は C へ寄る)
        app.step_input_note_on(62, 100);
        let song = app.cur.song_doc.song();
        let clip = song.track_by_id(track_id).and_then(|t| t.clip_by_id(clips[1])).expect("clip");
        let note = song.clip_notes(clip).iter().find(|n| n.start_beat == 3.0).expect("書いたノート").clone();
        assert_eq!(note.pitch, 60);
        assert_eq!(app.clip_sounding_keys(track_id, clips[1]).expect("keys").key(&note), Some(60));
    }

    /// 既にあるノートの試聴 (↑↓ で音程を動かしたとき) は playhead ではなく **そのノートの位置のコード** で鳴る
    /// (ピアノロールの薄い枠と同じ鍵盤)。演奏入力 (`preview_key`) は playhead のコードのまま。
    #[test]
    fn nudge_audition_sounds_the_chord_at_the_note_not_at_the_playhead() {
        let mut app = crate::test_support::headless_app();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.ipc.audio_tx = Some(tx);
        let (track_id, clips) = linked_triads(&mut app, ChordFollow::Narrow);
        app.cur.transport.playhead_beat = Some(0.0); // Am の上
        // F の位置のクリップの E (content の 2 音目) を半音上げて F にする。
        let clip = crate::app::ClipKey { track_id, clip_id: clips[1] };
        app.set_clip_selection(vec![clip]);
        app.handle_event(AppEvent::SetNoteSelection(vec![NoteKey { clip, note: 2 }]));
        app.handle_event(AppEvent::NudgeSelectedNotePitch { octave: false, steps: 1 });
        let on: Vec<u8> = std::iter::from_fn(|| rx.try_recv().ok())
            .filter_map(|c| match c {
                common::protocol::AudioCommand::PreviewNoteOn { pitch, .. } => Some(pitch),
                _ => None,
            })
            .collect();
        // F の上の F はコード音 (65)。playhead の Am で寄せると最寄りの E (64) になる。
        assert_eq!(on, vec![65]);
        app.set_clip_selection(Vec::new());
        assert_eq!(app.preview_key(track_id, 65), Some(64), "演奏入力 (ステップ入力の先が無い) は playhead の Am へ寄る");
    }

    /// ドラッグ中の試聴は、離した後に鳴る音と同じ (自分の和音を、重なり解消まで済んだ確定後のノートで検出し直す)。
    #[test]
    fn drag_audition_sounds_what_the_commit_plays() {
        use crate::app::{NotePlacement, PlaceKind};
        use crate::state::NoteDragAudition;
        use common::model::NoteSource;
        // `(動かすノートの id, 先の pitch)`。2 つ目は E を G に重ねる = 和音の G が消える。
        let cases: [&[(u32, u8)]; 2] = [&[(1, 65), (2, 69), (3, 72)], &[(2, 67)]];
        for mode in [ChordFollow::Parallel, ChordFollow::Narrow] {
            for case in cases {
                for kind in [PlaceKind::Move, PlaceKind::Copy] {
                    let mut app = crate::test_support::headless_app();
                    let (track_id, clips) = linked_triads(&mut app, mode);
                    // 箱を書き換えて、置いた時点のコードの記録を持たせる (複製は引き継がない)。
                    app.edit_song(|song| song.place_chord(ChordEvent::new(0.0, 4.0, Chord::new(2, ChordKind::Minor))));
                    let clip = crate::app::ClipKey { track_id, clip_id: clips[0] };
                    app.set_clip_selection(vec![clip]);
                    let mut placement =
                        NotePlacement::moving(case.iter().map(|&(note, p)| (NoteKey { clip, note }, 0.0, p)));
                    placement.kind = kind;
                    if kind == PlaceKind::Copy {
                        for (want, &(note, _)) in placement.wants.iter_mut().zip(case) {
                            want.source = NoteSource::Copy(NoteKey { clip, note });
                        }
                    }
                    let landing = app.plan_on_roll(&placement).expect("置ける");
                    app.set_note_drag_audition(Some(NoteDragAudition::Placed(landing.into())));
                    let held = &app.cur.recording.drag_audition.as_ref().expect("鳴っている").held;
                    let mut heard: Vec<u8> = held.iter().filter_map(|h| h.key).collect();
                    heard.sort_unstable();
                    app.place_notes(&placement);
                    let song = app.cur.song_doc.song();
                    let clip = song.track_by_id(track_id).and_then(|t| t.clip_by_id(clips[0])).expect("clip");
                    let keys = app.clip_sounding_keys(track_id, clips[0]).expect("keys");
                    // 置いた先の高さのノート (= 動いた / 増えたもの) が鳴らす音。
                    let placed = song.clip_notes(clip).iter().filter(|n| case.iter().any(|&(_, p)| p == n.pitch));
                    let mut played: Vec<u8> = placed.filter_map(|n| keys.key(n)).collect();
                    played.sort_unstable();
                    played.dedup();
                    assert_eq!(heard, played, "{mode:?} {kind:?} {case:?}");
                }
            }
        }
    }

    /// r.md #159 Q2: ステップ入力では、モニターで聴く音 = 書く音 = 再生の音 (MIDI 入力でも仮想鍵盤でも): モニターも
    /// playhead ではなく書く位置 (カーソル) のコードへ寄せる。セルへのステップ入力は 3 つとも弾いた音。
    #[test]
    fn step_input_monitors_the_note_it_writes() {
        use crate::event_virtual_keyboard::VirtualKeyboardEvent;
        let mut app = crate::test_support::headless_app();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.ipc.audio_tx = Some(tx);
        let (track_id, clips) = linked_triads(&mut app, ChordFollow::Narrow);
        app.edit_song(|song| song.tracks.iter_mut().for_each(|t| t.armed = t.id == track_id));
        app.cur.transport.playhead_beat = Some(0.0); // Am の上 (D は E へ寄る)
        app.cur.recording.step_input = true;
        app.set_clip_selection(vec![crate::app::ClipKey { track_id, clip_id: clips[1] }]);
        let monitored = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<common::protocol::AudioCommand>| -> Vec<u8> {
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|c| match c {
                    common::protocol::AudioCommand::PreviewNoteOn { pitch, .. } => Some(pitch),
                    _ => None,
                })
                .collect()
        };
        let written_at = |app: &AppData, clip_id: u32, beat: f64| -> Note {
            let song = app.cur.song_doc.song();
            let clip = song.track_by_id(track_id).and_then(|t| t.clip_by_id(clip_id)).expect("clip");
            song.clip_notes(clip).iter().find(|n| n.start_beat == beat).expect("書いたノート").clone()
        };
        // MIDI 入力: カーソル 3.0 (拍 11 = F の箱) で D (62) → C (60)。
        app.cur.recording.step_run = Some(crate::state::StepRun::starting_at(crate::app::ClipKey { track_id, clip_id: clips[1] }, 3.0));
        monitored(&mut rx);
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 62, velocity: 100 });
        app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 62 });
        let note = written_at(&app, clips[1], 3.0);
        assert_eq!((monitored(&mut rx), note.pitch), (vec![60], 60), "MIDI 入力: モニター = 書いた音");
        assert_eq!(app.clip_sounding_keys(track_id, clips[1]).expect("keys").key(&note), Some(60), "再生も同じ");
        // 仮想鍵盤 (カーソルトラック宛): カーソル 2.0 (拍 10 = F の箱) で B (71) → C (72)。
        app.cur.recording.step_run = Some(crate::state::StepRun::starting_at(crate::app::ClipKey { track_id, clip_id: clips[1] }, 2.0));
        app.handle_event(AppEvent::VirtualKeyboard(VirtualKeyboardEvent::MousePitch(Some(71))));
        app.handle_event(AppEvent::VirtualKeyboard(VirtualKeyboardEvent::MousePitch(None)));
        assert_eq!((monitored(&mut rx), written_at(&app, clips[1], 2.0).pitch), (vec![72], 72), "仮想鍵盤も同じ");

        // セル: 曲の位置を持たないので、モニターも書く音も弾いた音 (再生も書いた音)。
        let cell_id = 903;
        app.edit_song(|song| {
            let scene_id = song.push_scene();
            let content_id = song.alloc_content_id();
            song.clip_contents.insert(content_id, ClipContent::Midi(MidiContent { notes: Vec::new(), next_note_id: 1, ..Default::default() }));
            let track = song.track_by_id_mut(track_id).expect("track");
            track.session_clips.push(common::model::SessionClip {
                scene_id,
                clip: Clip { id: cell_id, length_beats: 4.0, content_id, ..Clip::default() },
                launch: common::model::LaunchSettings::default(),
            });
        });
        let cell = crate::app::ClipKey { track_id, clip_id: cell_id };
        app.set_launcher_cell_selection(&[crate::event_launcher::LauncherCellKey::Track(cell)]);
        assert_eq!(app.selected_clip_ref(), Some(cell));
        app.cur.recording.step_run = Some(crate::state::StepRun::starting_at(cell, 1.0));
        app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 62, velocity: 100 });
        app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 0, pitch: 62 });
        assert_eq!((monitored(&mut rx), written_at(&app, cell_id, 1.0).pitch), (vec![62], 62), "セルは弾いた音");
    }

    /// グループに追従を設定すると、グループ自身ではなく子孫のトラックに入る (グループはクリップを鳴らさないので
    /// 自分に設定しても子の音は変わらない)。「鳴る音で確定」も子孫へ展開する。
    #[test]
    fn follow_settings_on_a_group_go_to_its_descendants() {
        let mut app = crate::test_support::headless_app();
        // 1 (group) ─┬ 2
        //            └ 3 (group) ─ 4        5 は無関係
        app.edit_song(|song| {
            song.tracks.clear();
            for (id, parent) in [(1, None), (2, Some(1)), (3, Some(1)), (4, Some(3)), (5, None)] {
                song.tracks.push(crate::app::track_with(|t| {
                    t.id = id;
                    t.parent_group_id = parent;
                }));
            }
        });
        let modes = |app: &AppData| -> Vec<ChordFollow> {
            [1, 2, 3, 4, 5].map(|id| app.cur.song_doc.song().track_by_id(id).expect("track").follow_chords).to_vec()
        };
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::SetTracks { track_ids: vec![1], mode: ChordFollow::Narrow }));
        let (off, n) = (ChordFollow::Off, ChordFollow::Narrow);
        assert_eq!(modes(&app), vec![off, n, off, n, off]);
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezeTracks { track_ids: vec![3] }));
        assert_eq!(modes(&app), vec![off, n, off, off, off], "確定もグループ 3 の子 (4) へ");
        // メニューのチェック: グループは子孫が揃っていればそのモード、混ざっていれば付けない。
        assert_eq!(app.track_menu_chord_follow(3), Some(off));
        assert_eq!(app.track_menu_chord_follow(1), None, "2 = Narrow / 4 = Off");
        assert_eq!(app.track_menu_chord_follow(2), Some(n));
        // グループ自身に残っていた値 (グループになる前の設定) は、グループへ設定し直すと消える。
        app.edit_song(|song| song.track_by_id_mut(1).expect("group").follow_chords = ChordFollow::Bass);
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::SetTracks { track_ids: vec![1], mode: off }));
        assert_eq!(modes(&app), vec![off; 5]);
        assert_eq!(app.track_menu_chord_follow(1), Some(off));
    }

    /// ランチャーのセルは曲の位置を持たない (撃った位置のコードで鳴る) ので、鳴る音の枠も確定も出さない。
    /// セルとアレンジのクリップは 1 つの id 空間なので、id だけではアレンジのクリップと区別できない。
    #[test]
    fn a_launcher_cell_shows_written_notes_and_cannot_be_frozen() {
        let mut app = crate::test_support::headless_app();
        let (track_id, clips) = linked_triads(&mut app, ChordFollow::Narrow);
        let cell_id = 950;
        app.edit_song(|song| {
            let scene_id = song.scenes.first().map_or(1, |s| s.id);
            let track = song.track_by_id_mut(track_id).expect("track");
            let mut clip = track.clips[0].clone();
            clip.id = cell_id;
            track.session_clips.push(common::model::SessionClip { scene_id, clip, launch: Default::default() });
        });
        assert!(app.clip_sounding_keys(track_id, clips[0]).expect("clip").is_active());
        assert!(!app.clip_sounding_keys(track_id, cell_id).expect("cell").is_active());
        let before = app.cur.song_doc.undo_depth();
        app.handle_event(AppEvent::ChordFollow(ChordFollowEvent::FreezePitch {
            targets: vec![FreezeTarget { track_id, clip_id: cell_id, note_ids: Vec::new() }],
        }));
        assert_eq!(app.cur.song_doc.undo_depth(), before, "セルは確定しない");
    }
}
