//! オフライン描画 (Bounce / Glue の焼き込み・書き出し・ラウドネス解析) を始めるので、録音を終える
//! (2026-12-28 ユーザー決定、`docs/plan_note_ownership.md` §3 の録音)。
//!
//! 描いている間 engine は**全部のタブ**の曲を止め、オーディオの録音はそこで閉じる。Rec を点けたまま続けると、再生が戻った後は
//! オーディオだけが録れない。終える所を 1 つにし、終えたことを帯に出す (黙って終えない)。

use common::protocol::ProjectKey;

use crate::state::AppData;
use crate::state::song_doc::GENERIC_UNDO_LABEL;

/// 終えた録音の知らせ。描き始めた文と、描き終わった (やめた) 文に添える。
#[derive(Debug, Default)]
pub struct EndedRecordings {
    /// 録音を終えたタブ (終えた順)。
    tabs: Vec<ProjectKey>,
    /// 終えた理由 (「焼き始めた」「書き出しを始めた」)。
    why: &'static str,
    /// 描き始めた文にまだ添えていない。
    fresh: bool,
    /// 最後に添えた文。続きの文を添えるときは、これと差し替える。
    shown: String,
}

impl AppData {
    /// いまのタブを焼き始めるので録音を終える (再生は続く)。焼く間は曲を編集できず、離した鍵の長さを書けないので、押したままの
    /// 音はここまでの長さで残す。
    pub(crate) fn end_recording_for_bake(&mut self) {
        self.end_recording_for_render("焼き始めた");
    }

    /// 焼き始める直前: いまのタブとほかのタブの録音を終える。
    pub(crate) fn end_recordings_for_bake(&mut self) {
        self.end_recording_for_bake();
        self.end_recordings_in_other_tabs("焼き始めた");
    }

    /// ほかのタブの録音を終える。engine は描く間ほかのタブも止め、描き終わると再生を続きから戻す。`why` は知らせに出す理由。
    pub(crate) fn end_recordings_in_other_tabs(&mut self, why: &'static str) {
        for key in self.tabs.order.clone() {
            if key != self.cur.key {
                self.with_project(key, |app| {
                    let opened = app.cur.song_doc.begin_event(GENERIC_UNDO_LABEL);
                    app.end_recording_for_render(why);
                    app.cur.song_doc.end_event(opened);
                });
            }
        }
    }

    fn end_recording_for_render(&mut self, why: &'static str) {
        let recording = self.cur.recording.requested || self.cur.recording.cell_takes.any_active();
        let cells_wait = !self.unreserved_cell_takes().is_empty();
        let transport = &mut self.cur.transport;
        // 読み込み待ちで預かった録音は、まだ始まっていない: 再生ごとやめる (録音なしの再生だけが後から走り出さないように)。
        let waiting = transport.waits_to_record() || cells_wait;
        if waiting {
            (transport.pending_play, transport.pending_play_cell_from) = (None, None);
        }
        self.cut_cell_takes();
        self.close_recording_session();
        if !recording {
            return;
        }
        self.cur.recording.ended_by_render = !waiting;
        let key = self.cur.key;
        let ended = self.ui_ephemeral.ended_recordings.get_or_insert_default();
        if !ended.tabs.contains(&key) {
            ended.tabs.push(key);
        }
        (ended.why, ended.fresh) = (why, true);
    }

    /// 終えた録音を帯に出す: 描き始めた文と、描き終わった (やめた) 文に 1 回ずつ添える。`handle_event` の終わりから呼ぶ —
    /// 描き始め・完了・失敗・中止の文は、どれもその event の中で出し終えている。
    pub(crate) fn announce_ended_recordings(&mut self) {
        let Some(mut ended) = self.ui_ephemeral.ended_recordings.take() else { return };
        let rendering = self.cur.holds_offline_render() || self.tabs.parked.iter().any(|p| p.holds_offline_render());
        if ended.fresh || !rendering {
            let note = self.ended_recordings_note(&ended);
            let status = &mut self.ui_ephemeral.status_message;
            if !ended.shown.is_empty() && status.ends_with(&ended.shown) {
                status.truncate(status.len() - ended.shown.len());
            }
            *status += &note;
            (ended.fresh, ended.shown) = (false, note);
        }
        if rendering {
            self.ui_ephemeral.ended_recordings = Some(ended);
        }
    }

    /// 見えている曲だけなら名前を省く。ほかの曲は名前で呼ぶ (閉じたタブは出さない)。
    fn ended_recordings_note(&self, ended: &EndedRecordings) -> String {
        let visible = self.tabs.visiting_from.unwrap_or(self.cur.key);
        let others = ended.tabs.iter().filter(|key| **key != visible).filter_map(|key| self.tab(*key));
        let others: String = others.map(|tab| format!("「{}」", Self::tab_label(tab))).collect();
        let whose = match (ended.tabs.contains(&visible), others.is_empty()) {
            (true, true) => String::new(),
            (true, false) => format!("この曲と{others}の"),
            (false, false) => format!("{others}の"),
            (false, true) => return String::new(),
        };
        format!(" ({}ので{whose}録音を終えました)", ended.why)
    }
}
