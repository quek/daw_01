//! r.md #117 (`docs/plan_per_note_modulation.md` §2): plugin instance ごとの **ボイス表**。
//!
//! その plugin が受けた note-on / note-off を `run_plugin` が記録し、 per-note 変調の評価点
//! (`fill_pd_param_events`) が「鳴っているノート = 起点 (拍 / 秒) + note-off の秒」 を読む。
//! 終了は plugin の `NoteEnd` 通知 (CLAP) / note-off から [`VOICE_TAIL_SECS`] 経過 (VST3 など
//! 通知が無い plugin) / 同じ note_id の再 note-on。 容量 [`MAX_VOICES`]、 溢れたら離し終えた最古を捨てる。
//!
//! plugin に届かなかった note-off (バイパス中・読み込み中・隔離中に来たもの) は [`VoiceTable::skip`] が覚え、次に渡せる
//! buffer の頭で [`VoiceTable::hear`] が送る。送らないと鳴りっぱなしになる。トラックが実行から外れている間も表は残し
//! ([`VoiceTable::set_away`])、戻ったときに同じ口で送る。
//! RT 規約: 固定長配列のみ (確保・ロック・I/O なし)。 再 compile 跨ぎは device id で移送。

use common::audio_bridge::VoiceSnapshot;
use common::process_data::NOTE_ID_NONE;

use crate::sequencer::{NoteTransition, TimedNoteEvent};

/// 1 plugin あたり同時に追うノート数。
pub const MAX_VOICES: usize = 64;
/// note-off 後、 `NoteEnd` が来ないときにボイスを捨てるまでの秒 (リリースの余韻ぶん)。
pub const VOICE_TAIL_SECS: f64 = 10.0;

/// 鳴っているノート 1 つ。
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Voice {
    pub note_id: u32,
    pub key: u8,
    pub channel: u8,
    /// note-on の位置 (拍 / 秒。折返しで戻らない時刻、[`common::mod_plane::Wrapped`]) = per-note ソースの起点。
    pub on_beat: f64,
    pub on_secs: f64,
    /// note-off の絶対秒 (`None` = 押している)。
    pub off_secs: Option<f64>,
    pub velocity: f32,
    /// note-off を plugin にまだ送れていない。
    unheard: bool,
    /// note-off をこのブロックで送った ([`VoiceTable::unheard`])。
    just_off: bool,
    /// 追加順 (奪う候補 = 最小)。
    seq: u64,
}

/// ノートの経路 = どの plugin / chain を通ってきたか。トラックのノートがそのまま届く所は 0。経路が変わると、前の経路で
/// 届けたノートの note-off はもう来ない。
#[must_use]
pub fn path_through(path: u64, id: u64) -> u64 {
    // splitmix64 の混ぜ。`| 1` で 0 と重ならない。
    let mut x = path.rotate_left(17) ^ id.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    (x ^ (x >> 27)) | 1
}

/// ノートが来ない所 (他のトラックの音を受ける段) の経路。前にここへ届けたノートの note-off も来ない。
pub const NO_NOTES: u64 = u64::MAX;

/// 実行から外れている間の経路 ([`path_through`] は奇数、トラックのノートは 0 なので重ならない)。
const AWAY: u64 = u64::MAX - 1;

/// plugin 1 つぶんのボイス表。
pub struct VoiceTable {
    pub device_id: u64,
    /// この program がこの plugin を dispatch する (`false` = バイパス中)。
    pub dispatched: bool,
    /// 表のノートを届けたときの経路 ([`path_through`])。
    heard_path: u64,
    /// [`Voice::unheard`] が居る。
    any_unheard: bool,
    voices: [Voice; MAX_VOICES],
    len: usize,
    next_seq: u64,
    /// いまのブロックの終わりで、曲の位置が、ここへ届いている音の所の (戻らない) 時刻よりどれだけ先か (拍, 秒)。
    pub ahead: (f64, f64),
}

const EMPTY_VOICE: Voice = Voice {
    note_id: 0,
    key: 0,
    channel: 0,
    on_beat: 0.0,
    on_secs: 0.0,
    off_secs: None,
    velocity: 0.0,
    unheard: false,
    just_off: false,
    seq: 0,
};

impl VoiceTable {
    pub fn new(device_id: u64, dispatched: bool) -> Self {
        Self {
            device_id,
            dispatched,
            heard_path: 0,
            any_unheard: false,
            voices: [EMPTY_VOICE; MAX_VOICES],
            len: 0,
            next_seq: 0,
            ahead: (0.0, 0.0),
        }
    }

    /// 画面へ出すボイス。起点は届いた音の位置で数えているので、画面の再生位置から引けるように、曲の位置の軸へ直す。
    pub fn shown(&self) -> impl Iterator<Item = VoiceSnapshot> + '_ {
        let (beats, secs) = self.ahead;
        self.iter().map(move |v| VoiceSnapshot {
            on_beat: v.on_beat + beats,
            on_secs: v.on_secs + secs,
            off_secs: v.off_secs.map(|x| x + secs),
        })
    }

    /// 鳴っているノート (追加順)。
    pub fn iter(&self) -> impl Iterator<Item = &Voice> {
        self.voices[..self.len].iter()
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// note-on: 同じ `note_id` が居れば置き換え (再トリガ)、 満杯なら最古を捨てる (離し終えたものから。
    /// 押しているノートを捨てると、届いていない note-off を覚えられない)。
    pub fn note_on(&mut self, note_id: u32, key: u8, channel: u8, on_beat: f64, on_secs: f64, velocity: f32) {
        let v = Voice { note_id, key, channel, on_beat, on_secs, off_secs: None, velocity, unheard: false, just_off: false, seq: self.next_seq };
        self.next_seq = self.next_seq.wrapping_add(1);
        if let Some(i) = self.voices[..self.len].iter().position(|x| x.note_id == note_id && x.key == key) {
            self.voices[i] = v;
            return;
        }
        if self.len == MAX_VOICES {
            let released = |v: &Voice| v.off_secs.is_some() && !v.unheard;
            let oldest = (0..self.len).min_by_key(|&i| (!released(&self.voices[i]), self.voices[i].seq)).unwrap_or(0);
            self.remove_at(oldest);
        }
        self.voices[self.len] = v;
        self.len += 1;
    }

    /// plugin に渡した note-off。押していない (既に離した) ものには効かない。
    pub fn note_off(&mut self, note_id: u32, key: u8, off_secs: f64) {
        self.release(note_id, key, |v| (v.off_secs, v.just_off) = (Some(off_secs), true));
    }

    /// note-off が離すボイスへ `mark` を当て、当てたかを返す。`(note_id, key)` で押しているものを引く。番号の無い
    /// note-off (CLAP の wildcard) だけは、本人が居なければその鍵で押している全部。番号付きで見つからない note-off は、
    /// この plugin に届かなかったノートの物なので、同じ鍵の別のノートを離さない。
    fn release(&mut self, note_id: u32, key: u8, mut mark: impl FnMut(&mut Voice)) -> bool {
        let voices = &mut self.voices[..self.len];
        let held = |v: &Voice| v.off_secs.is_none() && v.key == key;
        if let Some(v) = voices.iter_mut().find(|v| held(v) && v.note_id == note_id) {
            mark(v);
            return true;
        }
        let mut any = false;
        for v in voices.iter_mut().filter(|v| note_id == NOTE_ID_NONE && held(v)) {
            mark(v);
            any = true;
        }
        any
    }

    /// plugin に渡す buffer の頭 (ノートを積む前)。届いていない note-off と、経路が変わってもう来ない note-off を `off` へ
    /// 渡す。`path` = ノートが今ここへ来る経路。
    pub fn hear(&mut self, path: u64, now_secs: f64, mut off: impl FnMut(&Voice)) {
        if self.heard_path != path {
            self.let_go(now_secs);
            self.heard_path = path;
        }
        for v in &mut self.voices[..self.len] {
            v.just_off = false;
        }
        if std::mem::take(&mut self.any_unheard) {
            for v in self.voices[..self.len].iter_mut().filter(|v| v.unheard) {
                (v.unheard, v.just_off) = (false, true);
                v.off_secs = Some(now_secs);
                off(v);
            }
        }
    }

    /// 渡した buffer を plugin が処理しなかった。その中の note-off は、次に渡す buffer の頭で送り直す。
    pub fn unheard(&mut self) {
        for v in self.voices[..self.len].iter_mut().filter(|v| v.just_off) {
            v.unheard = true;
            self.any_unheard = true;
        }
    }

    /// plugin に渡さない buffer。ここまで来た `events` のうち、この plugin で鳴っているノートの note-off を覚える。
    pub fn skip(&mut self, path: u64, now_secs: f64, events: &[TimedNoteEvent]) {
        if self.is_empty() {
            return;
        }
        if self.heard_path != path {
            self.let_go(now_secs);
            return;
        }
        for ev in events {
            let NoteTransition::Off { note_id, key } = ev.event else { continue };
            self.any_unheard |= self.release(note_id, key, |v| (v.off_secs, v.unheard) = (Some(now_secs), true));
        }
    }

    /// ノートを送ってくる側が居なくなった (トラックが実行から外れた / plugin が別のトラックへ移った): これから来るはずだった
    /// note-off も、出る前に待っていた note-off も来ない。
    pub fn set_away(&mut self) {
        self.heard_path = AWAY;
    }

    /// 押したままのノートがあるか。
    pub fn holds(&self) -> bool {
        self.iter().any(|v| v.off_secs.is_none())
    }

    /// 押している全ノートの note-off を「届いていない」にする (次の [`Self::hear`] が送る)。
    pub fn let_go(&mut self, now_secs: f64) {
        for v in self.voices[..self.len].iter_mut().filter(|v| v.off_secs.is_none()) {
            (v.off_secs, v.unheard) = (Some(now_secs), true);
            self.any_unheard = true;
        }
    }

    /// plugin の `NoteEnd`: ボイスを表から外す。`end_secs` 以降に鳴らし直した同じノートは、終わった方ではないので残す。
    pub fn note_end(&mut self, note_id: u32, key: u8, end_secs: f64) {
        let held = &self.voices[..self.len];
        // `i32` に収まらない番号 (試聴) は、番号なしで渡って番号なしで返る。
        let same = |x: &Voice| x.note_id == note_id || note_id == NOTE_ID_NONE && i32::try_from(x.note_id).is_err();
        let idx = held
            .iter()
            .position(|x| same(x) && x.key == key)
            .or_else(|| held.iter().position(|x| note_id == NOTE_ID_NONE && x.off_secs.is_some() && x.key == key))
            .filter(|&i| held[i].on_secs < end_secs);
        if let Some(i) = idx {
            self.remove_at(i);
        }
    }

    /// note-off から [`VOICE_TAIL_SECS`] 過ぎたボイスを捨てる (毎 buffer)。
    pub fn expire(&mut self, now_secs: f64) {
        let mut i = 0;
        while i < self.len {
            match self.voices[i].off_secs {
                Some(off) if now_secs - off > VOICE_TAIL_SECS => self.remove_at(i),
                _ => i += 1,
            }
        }
    }

    fn remove_at(&mut self, i: usize) {
        self.len -= 1;
        self.voices[i] = self.voices[self.len];
    }

    /// 再 compile 跨ぎの移送 (RT 上、 コピーのみ)。
    pub fn adopt_state_from(&mut self, old: &Self) {
        self.heard_path = old.heard_path;
        self.any_unheard = old.any_unheard;
        self.voices = old.voices;
        self.len = old.len;
        self.next_seq = old.next_seq;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn note_on_off_end_and_expire_keep_the_table_consistent() {
        let mut t = VoiceTable::new(7, true);
        t.note_on(1, 60, 0, 0.0, 0.0, 1.0);
        t.note_on(2, 64, 0, 0.5, 0.25, 0.5);
        assert_eq!(t.len(), 2);
        // 再トリガは置き換え (起点が更新される)。
        t.note_on(1, 60, 0, 1.0, 0.5, 1.0);
        assert_eq!(t.len(), 2);
        assert_eq!(t.iter().find(|v| v.note_id == 1).unwrap().on_beat, 1.0);
        // note-off は起点を残して off_secs を記録。 番号が無ければ key で引く。
        t.note_off(NOTE_ID_NONE, 64, 1.0);
        assert_eq!(t.iter().find(|v| v.note_id == 2).unwrap().off_secs, Some(1.0));
        t.note_off(NOTE_ID_NONE, 64, 2.0);
        assert_eq!(t.iter().find(|v| v.note_id == 2).unwrap().off_secs, Some(1.0), "離した後は上書きしない");
        // NoteEnd で消える。 余韻の期限でも消える。
        t.note_end(2, 64, 0.25);
        assert_eq!(t.len(), 2, "終わりの報告より後に鳴らし直したノートは残る");
        t.note_end(2, 64, 1.5);
        assert_eq!(t.len(), 1);
        t.note_off(1, 60, 3.0);
        t.expire(3.0 + VOICE_TAIL_SECS);
        assert_eq!(t.len(), 1, "期限ちょうどは残る");
        t.expire(3.0 + VOICE_TAIL_SECS + 0.01);
        assert!(t.is_empty());
    }

    /// 番号付きの note-off は、番号の違う同じ鍵のノートを離さない。番号の無いものは、本人が居れば本人だけ、居なければ
    /// その鍵の全部を離す。
    #[test]
    fn a_note_off_releases_only_the_notes_it_names() {
        let table = |ids: &[u32]| {
            let mut t = VoiceTable::new(7, true);
            for &id in ids {
                t.note_on(id, 60, 0, 0.0, 0.0, 1.0);
            }
            t
        };
        let held = |t: &VoiceTable| t.iter().filter(|v| v.off_secs.is_none()).map(|v| v.note_id).collect::<Vec<_>>();
        let skipped = |t: &mut VoiceTable, note_id| {
            t.skip(0, 2.0, &[TimedNoteEvent { time: 0, event: NoteTransition::Off { note_id, key: 60 } }]);
            let mut sent = Vec::new();
            t.hear(0, 3.0, |v| sent.push(v.note_id));
            sent
        };

        // 1 は plugin が先に閉じた。後から来た 1 の note-off も終わりの報告も、押している 2 に当たらない。
        let mut t = table(&[1, 2]);
        t.note_end(1, 60, 0.5);
        t.note_off(1, 60, 1.0);
        assert_eq!(held(&t), [2]);
        assert_eq!(skipped(&mut t, 2), [2], "渡さない間に来た 2 の note-off は覚えている");
        t.note_end(1, 60, 3.5);
        assert_eq!(t.len(), 1, "番号の違う終わりの報告は、離した 2 を外さない");

        assert_eq!(skipped(&mut table(&[2, NOTE_ID_NONE]), NOTE_ID_NONE), [NOTE_ID_NONE]);
        let mut t = table(&[1, 2]);
        t.note_off(NOTE_ID_NONE, 60, 1.0);
        assert!(held(&t).is_empty());
    }

    /// 処理されなかった buffer の note-off は、次の buffer の頭で送り直す (送れた分は繰り返さない)。
    #[test]
    fn the_note_offs_of_an_unprocessed_buffer_are_sent_again() {
        let mut t = VoiceTable::new(7, true);
        let sent = |t: &mut VoiceTable, now| {
            let mut sent = Vec::<u8>::new();
            t.hear(0, now, |v| sent.push(v.key));
            sent
        };
        t.note_on(1, 60, 0, 0.0, 0.0, 1.0);
        t.note_on(2, 64, 0, 0.0, 0.0, 1.0);
        t.note_off(1, 60, 1.0);
        assert!(sent(&mut t, 2.0).is_empty());
        t.note_off(2, 64, 2.0);
        t.unheard();
        assert_eq!(sent(&mut t, 3.0), [64]);
        t.unheard();
        assert_eq!(sent(&mut t, 4.0), [64], "続けて処理されない");
        assert!(sent(&mut t, 5.0).is_empty());
    }

    #[test]
    fn full_table_steals_the_oldest_voice() {
        let mut t = VoiceTable::new(1, true);
        for i in 0..MAX_VOICES as u32 {
            t.note_on(100 + i, (i % 128) as u8, 0, f64::from(i), 0.0, 1.0);
        }
        t.note_on(999, 1, 0, 99.0, 0.0, 1.0);
        assert_eq!(t.len(), MAX_VOICES);
        assert!(t.iter().all(|v| v.note_id != 100), "最古 (100) が奪われた");
        assert!(t.iter().any(|v| v.note_id == 999));
        // 離し終えたものがあれば、押しているものより先に捨てる。
        t.note_off(150, 50, 1.0);
        t.note_on(1000, 1, 0, 100.0, 0.0, 1.0);
        assert!(t.iter().all(|v| v.note_id != 150) && t.iter().any(|v| v.note_id == 101));
    }
}
