//! `docs/plan_project_tabs.md` §5.6: アレンジ内部のドラッグ (クリップ Move / トラック
//! ヘッダの並べ替え) を **別のタブへの持ち込み** に昇格させる。
//!
//! 昇格の瞬間 = (a) ポインタがタブ帯のタブ (アクティブ以外) の上に
//! 留まった ([`tab_strip::spring_target`])、または (b) ドラッグ中に Ctrl+Tab /
//! Ctrl+Shift+Tab が押された (`ui_ephemeral.pending_tab_switch`)。どちらも:
//! 運んでいる選択を copy と同じ `ClipboardEnvelope` に写して `Ui::begin_drag` に載せ、
//! 元タブの session を捨て (Song は無変更)、タブを切り替える。落とす側は
//! `view::capture_drop` (cross-project paste = 独立コピー)。
//!
//! r.md #141: もう 1 つの持ち出し先 = **別プロセスの窓** ([`promote_to_os_file_drag`])。

use super::*;
use crate::app_types::{PROJECT_XFER_DRAG_KIND, ProjectTransferPayload};
use crate::event_tabs::TabEvent;
use crate::handler::launcher_carry::CarriedRow;
use crate::view::{push_event, tab_strip};

/// `drag::advance` の前に呼ぶ。昇格したフレームは session が消えているので、以降の
/// continuation / release は何もしない (= 元タブのクリップは動かない)。
pub(super) fn promote(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    // 掴んだセルを、いま持ち出した (`launcher::carry_out`)。
    if ui.dragging_kind() == Some(PROJECT_XFER_DRAG_KIND) {
        return;
    }
    // 昇格できる session: クリップの Move / トラックヘッダの並べ替え。
    let (clip_move, track_ids) = promotable(ui, f);
    let pending = tab_strip::take_pending_switch(app, ui);
    if clip_move.is_none() && track_ids.is_none() {
        if let Some(k) = pending {
            // 昇格できないドラッグ (範囲 / ループ / ...) 中の Ctrl+Tab: ただ切り替える。
            push_event(ui, AppEvent::Tab(TabEvent::Switch(k)));
        }
        return;
    }
    let target = pending.or_else(|| tab_strip::spring_target(app, ui));
    let Some(target) = target else { return };
    if target == app.pk() {
        return;
    }
    let payload = match (clip_move, track_ids) {
        (Some((anchor_mouse, keys, range, grabbed)), _) => clip_payload(app, f, anchor_mouse, &keys, range, grabbed),
        (None, Some(ids)) => track_payload(app, &ids),
        (None, None) => None,
    };
    let Some(payload) = payload else { return };
    let st: &mut ArrangementState = ui.widget_state(f.wid);
    (st.clip_drag, st.track_reorder) = (None, None);
    tracing::info!(target = target.0, from = app.pk().0, "arrangement drag promoted to project transfer");
    ui.begin_drag(PROJECT_XFER_DRAG_KIND, payload);
    push_event(ui, AppEvent::Tab(TabEvent::Switch(target)));
}

/// いま昇格できるドラッグ (クリップの Move / トラックの並べ替え)。ランチャーのセルは `launcher::carry_out`。
/// 最後の `bool` = グループの行の帯を掴んだ。
type ClipMove = ((f32, f32), Vec<ClipKey>, Option<(f64, f64)>, (u32, bool));
fn promotable(ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) -> (Option<ClipMove>, Option<Vec<u32>>) {
    let st: &mut ArrangementState = ui.widget_state(f.wid);
    // オートメーションのクリップは別のタブへ運べないので、それを掴んだドラッグは (範囲ごとでも) 持ち出さない。
    let on_track = |d: &&ClipDragSession| matches!(d.grabbed, ArrangementClipRef::Track(_));
    let clip_move = st.clip_drag.as_ref().filter(|d| d.kind == ClipDragKind::Move).filter(on_track).map(|d| {
        (
            d.anchor_mouse,
            d.carried().map(|a| a.key).collect::<Vec<_>>(),
            // press で確定した「時間範囲を掴んでいるか」。掴んだのが範囲でなければ
            // クリップ丸ごとを運ぶ (範囲が別の場所に残っているだけの状態で範囲側を
            // 運ぶと、掴んだクリップが 1 つも運ばれない)。
            d.range_move(),
            (d.grabbed_track(), d.group.is_some()),
        )
    });
    (clip_move, st.track_reorder.as_ref().map(|t| t.source_track_ids.clone()))
}

/// 運んでいるクリップ群を envelope に写す。`grabbed` = 掴んだクリップが居るトラック。`whole` = グループの行の帯を掴んだので、
/// 畳まれて見えない子も運ぶ。
fn clip_payload(
    app: &AppData,
    f: &ArrangementFrame<'_>,
    anchor_mouse: (f32, f32),
    keys: &[ClipKey],
    range_move: Option<(f64, f64)>,
    (grabbed, whole): (u32, bool),
) -> Option<ProjectTransferPayload> {
    let mut refs: Vec<ClipKey> = keys.to_vec();
    refs.sort_by_key(|k| (k.track_id, k.clip_id));
    refs.dedup();
    // **時間範囲を掴んで動かしているときだけ** 範囲で切った写しを運ぶ (Ctrl+C と同じ形:
    // 範囲の先頭が原点、はみ出したクリップは窓を詰める)。
    let (mut envelope, base_beat, min_track) =
        match range_move.and_then(|_| app.time_selection_clips_copy()) {
            Some((clips, origin, min_track)) => (
                app.envelope_with_media(crate::clipboard::ClipboardPayload::Clips(clips)),
                origin,
                min_track,
            ),
            None => app.clips_copy_envelope(&refs)?,
        };
    // **行の単位を「見えている行」に揃える** (`docs/plan_project_tabs.md` §5.6)。
    // envelope の `track_offset` は元タブの `song.tracks` index の差だが、落とし先で
    // そのまま使うと、折り畳んだグループ / master 行 / レーン行のぶんだけゴーストの行と
    // 着地の行がずれる (畳まれて見えない子トラックにクリップが落ちる)。ユーザーが見て
    // 操作しているのは表示行なので、運ぶ前に表示行の差へ翻訳しておく。
    // 帯を掴んだなら、全部を開いたときの行で数える (子を 1 つずつ見て掴んだのと同じ並びになる)。
    let row_index = |id: u32| {
        let rows = if whole { f.tracks } else { &f.visible_tracks[..] };
        rows.iter().position(|t| t.id == id)
    };
    let song = app.cur.song_doc.song();
    let visible_of = |song_idx: usize| -> Option<usize> {
        let id = song.tracks.get(song_idx)?.id;
        row_index(id)
    };
    // 見えない行 (畳んだグループの子など) のクリップは **捨てる** — 着地側も置けない
    // 行の品目を捨てるので向きを揃える。`?` で中断すると、選択に畳んだ行のクリップが
    // 1 個混ざっているだけで**ドラッグそのものが無反応**になる。
    let crate::clipboard::ClipboardPayload::Clips(clips) = &mut envelope.payload else {
        return None;
    };
    let mut rows: Vec<usize> = Vec::with_capacity(clips.len());
    clips.retain(|cc| {
        let row = usize::try_from(min_track as i64 + cc.track_offset).ok().and_then(visible_of);
        rows.extend(row);
        row.is_some()
    });
    let top = rows.iter().copied().min()?;
    for (cc, row) in clips.iter_mut().zip(&rows) {
        cc.track_offset = (row - top) as i64;
    }
    let grabbed = row_index(grabbed)?;
    let carried = rows.iter().map(|row| CarriedRow::track(*row as i64 - grabbed as i64)).collect();
    // 落とし先では常に独立コピー (§5.6)。**元タブへ戻して落としても独立コピー** —
    // 一致する id を載せたままだと、同じタブへ戻したときだけリンクした写しになり、
    // 「運んだ先で元を編集したら中身が変わった」が起きる (track / cell と同じ扱い)。
    envelope.source_project_id = 0;
    let grab_beat = px_to_beat(anchor_mouse.0, f.lanes.x, f.lanes.w, f.view);
    Some(ProjectTransferPayload { envelope, grab_beat_offset: (grab_beat - base_beat).max(0.0), grab_scene_offset: 0, grabbed_lane: false, carried })
}

/// 運んでいるトラック群を envelope に写す (plugin state は Song に保存済みのもの)。
/// グループを掴んだら **子トラックごと** 運ぶ (アレンジ内の並べ替えと同じ)。
fn track_payload(app: &AppData, ids: &[u32]) -> Option<ProjectTransferPayload> {
    let copy = app.collect_track_copies(&app.subtree_ids_in_song_order(ids));
    if copy.tracks.is_empty() {
        return None;
    }
    // 落とし先では常に独立コピー (§5.6): 元 project と一致しない id (0) を載せる。
    let mut envelope = app.envelope_with_media(crate::clipboard::ClipboardPayload::Tracks(copy));
    envelope.source_project_id = 0;
    Some(ProjectTransferPayload::new(envelope))
}

// r.md #141: クリップの Move ドラッグ (アレンジ) / セルのドラッグ (セッションビュー) を OS のファイルドラッグにして、
// 別プロセスの窓 (daw_plugin_host のプラグインのエディタ窓 / ファイラなど) へ素材ファイルそのものを渡す。
// いつ始めるかは [`crate::os_file_drag::should_start_drag`]。
//
// 始めるのは動かし始めで、**session は残す** — 自分の窓の上では今までどおりクリップの移動で、runner が OS の
// ドラッグの位置と結末を pointer の入力に写す (`view/runner/os_file_drag.rs`)。
//
// どちらの session も press の時点で張られるので、クリックのぶれ (各 session の短クリック判定と
// 同じ閾値) の内側では切り替えない — エディタ窓の縁のそばを押しただけで素材が渡らないように。

/// [`promote`] の後・`drag::advance` の前に呼ぶ。セルは `launcher::carry_out`。
pub(super) fn promote_to_os_file_drag(app: &AppData, ui: &mut Ui<'_, AppData>, f: &ArrangementFrame<'_>) {
    let raw = ui.raw_pointer().pos;
    let st: &mut ArrangementState = ui.widget_state(f.wid);
    let Some(d) = st.clip_drag.as_ref().filter(|d| d.kind == ClipDragKind::Move) else {
        return;
    };
    // 浮かぶ窓の上にいる間、面の pointer には位置が無い。つまんですぐプラグインのエディタの上へ入っても始める。
    let (x, y) = raw.unwrap_or(d.last_mouse);
    if (x - d.anchor_mouse.0).abs() + (y - d.anchor_mouse.1).abs() < super::geometry::CLIP_CLICK_DRAG_SLOP_PX {
        return;
    }
    let keys = d.carried().map(|a| a.key).collect();
    start_os_file_drag(app, ui, keys);
}

/// 音声の素材があるクリップ `keys` の OS のドラッグを始める (まだ始めていない押下なら)。
pub(super) fn start_os_file_drag(app: &AppData, ui: &mut Ui<'_, AppData>, keys: Vec<ClipKey>) {
    // オートメーションのセルだけ → 渡すものが無いので OS に聞くまでもない。
    if keys.is_empty() || !crate::os_file_drag::should_start_drag(app.activity.main_focused) {
        return;
    }
    // 素材ファイルを持たないクリップ (MIDI / 映像 ...) だけなら窓の中のドラッグを続ける。
    if app.clips_audio_source_ids(&keys).is_empty() {
        return;
    }
    tracing::info!(clips = keys.len(), "arrangement / launcher clip drag promoted to OS file drag");
    ui.push_edit(Edit::mutate(move |app: &mut AppData| app.request_os_file_drag(&keys)));
}
