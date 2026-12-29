//! r.md #160: 「ユーザーが plugin の窓の中で中身を変えた」という報告を、device ごとに数える。
//!
//! plugin の state は Song の外 (plugin の中) にあるので `SongDoc::state_id` には現れない。undo では戻らない (plugin の
//! ツマミは undo で戻らないので、保存時点の Song へ戻っても plugin は保存したものと違う)。device ごとに持つのは、設定を
//! 返せない plugin が 1 つあっても、ほかの plugin の変更は保存で済みになるように。

use std::collections::{HashMap, HashSet};

#[derive(Debug, Default)]
pub struct PluginEdits {
    /// 変更の通し番号 (全 device で 1 本)。
    last: u64,
    /// 保存したファイルに入っていない変更のある device と、その最後の変更の番号。
    unsaved: HashMap<u64, u64>,
    /// live の Song の state blob (`PluginInstance::state`) に入っていない変更のある device と、その最後の変更の番号。
    /// autosave は live を書くので、これがあれば先に取り直す ([`Self::any_wants_autosave`])。
    stale: HashMap<u64, u64>,
    /// `stale` のうち、自動保存から取り直しても取れなかった変更。同じ変更のために、もう一度は取り直さない。
    given_up: HashMap<u64, u64>,
}

impl PluginEdits {
    /// `device_id` の中身が変わった。
    pub fn note(&mut self, device_id: u64) {
        self.last += 1;
        self.unsaved.insert(device_id, self.last);
        self.stale.insert(device_id, self.last);
    }

    /// 番号 `through` を控えて送った `RequestAllStates` の応答で分かった変更 (応答に入っているか、入らなかった
    /// = その device は `missed`)。
    pub fn note_included(&mut self, device_id: u64, through: u64) {
        self.unsaved.entry(device_id).or_insert(through);
        self.stale.entry(device_id).or_insert(through);
    }

    /// 最後の変更の番号。`RequestAllStates` を **送る瞬間** に控える。送った後に来た報告は応答の state に入っている保証が
    /// 無いので、控えた番号より先を済みにしない。
    pub fn last(&self) -> u64 {
        self.last
    }

    /// `through` までを保存したファイルに書いた。`missed` = 今の設定を取れなかった device。
    pub fn mark_saved(&mut self, through: u64, missed: &HashSet<u64>) {
        settle(&mut self.unsaved, through, missed);
    }

    /// `through` までを live の Song の blob に書き戻した。
    pub fn mark_written_back(&mut self, through: u64, missed: &HashSet<u64>) {
        settle(&mut self.stale, through, missed);
    }

    /// 自動保存の取り直しが `missed` の分を取れなかった。
    pub fn give_up(&mut self, through: u64, missed: &HashSet<u64>) {
        let stale = missed.iter().filter_map(|id| Some((*id, *self.stale.get(id)?)));
        self.given_up.extend(stale.filter(|(_, at)| *at <= through));
    }

    /// 自動保存で取り直す変更が `device_id` にあるか。
    pub fn wants_autosave(&self, device_id: u64) -> bool {
        self.stale.get(&device_id).is_some_and(|at| self.given_up.get(&device_id) != Some(at))
    }

    /// [`Self::wants_autosave`] の device があるか。
    pub fn any_wants_autosave(&self) -> bool {
        self.stale.keys().any(|id| self.wants_autosave(*id))
    }

    /// 今の中身を、全部保存済みとみなす。
    pub fn mark_all_saved(&mut self) {
        self.unsaved.clear();
    }

    /// 別の曲に替わった (plugin はその曲の blob から載せ直す)。番号は続ける。
    pub fn clear(&mut self) {
        self.unsaved.clear();
        self.stale.clear();
        self.given_up.clear();
    }

    pub fn any_unsaved(&self) -> bool {
        !self.unsaved.is_empty()
    }

    pub fn is_unsaved(&self, device_id: u64) -> bool {
        self.unsaved.contains_key(&device_id)
    }

    /// `through` までを `missed` のほかは書いて ([`Self::mark_saved`])、まだ残る変更が `device_id` にあるか。
    pub fn outlives_save(&self, device_id: u64, through: u64, missed: &HashSet<u64>) -> bool {
        self.unsaved.get(&device_id).is_some_and(|at| *at > through || missed.contains(&device_id))
    }

    /// live の Song の blob に入っていない変更があるか。
    pub fn is_stale(&self, device_id: u64) -> bool {
        self.stale.contains_key(&device_id)
    }
}

fn settle(edits: &mut HashMap<u64, u64>, through: u64, missed: &HashSet<u64>) {
    edits.retain(|device_id, at| *at > through || missed.contains(device_id));
}
