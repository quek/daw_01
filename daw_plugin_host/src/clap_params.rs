//! CLAP へ渡す param の event (automation / 変調) の組み立て。`process()` の中で回る = 確保は
//! [`ClapParamFeed::new`] だけ。

use std::collections::HashSet;
use std::sync::Arc;

use clap_sys::events::{
    CLAP_CORE_EVENT_SPACE_ID, CLAP_EVENT_PARAM_MOD, CLAP_EVENT_PARAM_VALUE, clap_event_header, clap_event_param_mod,
    clap_event_param_value,
};

use common::protocol::{PluginParamInfo, plugin_param_flags as flags};

use crate::plugin_instance::{OutParams, OutValue, ParamEventKind, TimedParamEvent};
use crate::param_board::ParamBoard;
use crate::param_fold::{FoldedParam, ModLedger};
use crate::process_scaffold::{GestureHold, ParamMap};

/// 1 buffer にプラグインへ送る param の event の上限 (値・変調のそれぞれ): 届いた分 + 外れた変調を戻す分 + ノート宛への
/// 切り替えで全体宛を外す分。
pub const PARAM_EVENTS_CAP: usize = common::process_data::MAX_RT_EVENT_BUFFER + 2 * common::process_data::MAX_PARAM_MODS;

/// Cached per-param metadata needed on the audio thread to convert a
/// normalized modulation offset. Built once at load.
#[derive(Clone, Copy)]
pub struct ClapParamMeta {
    /// 最後の絶対値と、いまの変調 (後者は MODULATABLE でない物だけ)。
    fold: FoldedParam,
    min: f64,
    max: f64,
    /// `CLAP_PARAM_IS_MODULATABLE` — eligible for non-destructive `param_mod`.
    modulatable: bool,
    /// r.md #117: `CLAP_PARAM_IS_MODULATABLE_PER_NOTE_ID` — ノート単位の `param_mod` を受ける。
    per_note: bool,
    /// r.md #117: この param 宛の per-note mod が **今の buffer** にあるか ([`ModLedger::epoch`] の値。
    /// 一致 = ある)。 buffer 頭の 1 pass で立て、 global mod を捨てる判定に使う (event ごとに
    /// 全 event を走査する O(n²) を避ける)。
    per_note_epoch: u64,
    /// 全体宛の `param_mod` がプラグインに掛かっている。
    global_on: bool,
}

/// 表の 1 行: id、覚え書き、段で動くか。
pub type ClapParamRow = (u32, ClapParamMeta, bool);

/// 表の作りを決める項目 (id、範囲、扱い)。名前などが変わっても、表はそのまま使える。
pub type ClapParamShape = (u32, u64, u64, u32);

pub fn shape(params: &[PluginParamInfo]) -> impl Iterator<Item = ClapParamShape> {
    const HOW: u32 = flags::MODULATABLE | flags::MODULATABLE_PER_NOTE_ID | flags::READONLY | flags::STEPPED;
    params.iter().map(|p| (p.id, p.min_value.to_bits(), p.max_value.to_bits(), p.flags & HOW))
}

/// `value` = 今の値。
pub fn row(info: &PluginParamInfo, value: f64) -> ClapParamRow {
    let has = |flag| info.flags & flag != 0;
    let range = (info.min_value, info.max_value);
    let meta = ClapParamMeta::new(value, range, has(flags::MODULATABLE), has(flags::MODULATABLE_PER_NOTE_ID));
    (info.id, meta, has(flags::STEPPED))
}

/// 渡した値と答えを同じとみなす幅。段で動く param は、段に丸めた値を答えてよい。
fn tolerance(&(id, meta, stepped): &ClapParamRow) -> (u32, f64) {
    (id, if stepped { 0.5 } else { (meta.max - meta.min) * 1e-4 })
}

impl ClapParamMeta {
    /// `value` = 今の値。
    pub fn new(value: f64, (min, max): (f64, f64), modulatable: bool, per_note: bool) -> Self {
        Self { fold: FoldedParam::new(value, 0), min, max, modulatable, per_note, per_note_epoch: 0, global_on: false }
    }

    /// ノート宛の変調を受けるか = modulatable かつ per-note 対応。片方だけ立った矛盾した flag では global を捨てず、
    /// per-note も送らない (変調が全消えしない)。
    fn takes_per_note(&self) -> bool {
        self.modulatable && self.per_note
    }
}

/// 1 インスタンスの param の状態と、今の buffer でプラグインへ渡す event。
pub struct ClapParamFeed {
    /// 今の buffer の絶対値 (automation と、非 modulatable param に畳んだ変調)。
    pub values: Vec<clap_event_param_value>,
    /// 今の buffer の `CLAP_EVENT_PARAM_MOD` (modulatable param)。
    pub mods: Vec<clap_event_param_mod>,
    /// 知らない param は足さない (RT で確保しない)。
    pub meta: ParamMap<ClapParamMeta>,
    /// 変調中の param と、`process()` の通し番号 (`ClapParamMeta::per_note_epoch` の比較相手)。
    ledger: ModLedger,
    /// 直前の buffer にノート宛の変調があった。
    per_note_on: bool,
    /// r.md #140: プラグインの窓で掴まれている param (出力 event の gesture から立てる)。
    pub gestures: GestureHold,
    /// 聞き直した値を受け取る口。
    pub board: Arc<ParamBoard>,
}

/// `clap_event_param_value` の header (time だけ違う)。
fn param_value_header(time: u32) -> clap_event_header {
    clap_event_header {
        size: std::mem::size_of::<clap_event_param_value>() as u32,
        time,
        space_id: CLAP_CORE_EVENT_SPACE_ID,
        type_: CLAP_EVENT_PARAM_VALUE,
        flags: 0,
    }
}

fn param_value(time: u32, param_id: u32, value: f64) -> clap_event_param_value {
    clap_event_param_value {
        header: param_value_header(time),
        param_id,
        cookie: std::ptr::null_mut(),
        note_id: -1,
        port_index: -1,
        channel: -1,
        key: -1,
        value,
    }
}

/// `note_id` = 宛先のノート (`-1` = 全体)。key / channel / port は wildcard (`-1`) — `PER_KEY` / `PER_CHANNEL` 非対応の
/// param に具体値を送る根拠が spec に無い (events.h: "-1 meaning wildcard")。note_id は host が振った一意 id なので
/// これで十分。
fn param_mod(time: u32, param_id: u32, note_id: i32, amount: f64) -> clap_event_param_mod {
    clap_event_param_mod {
        header: clap_event_header {
            size: std::mem::size_of::<clap_event_param_mod>() as u32,
            time,
            space_id: CLAP_CORE_EVENT_SPACE_ID,
            type_: CLAP_EVENT_PARAM_MOD,
            flags: 0,
        },
        param_id,
        cookie: std::ptr::null_mut(),
        note_id,
        port_index: -1,
        channel: -1,
        key: -1,
        amount,
    }
}

impl ClapParamFeed {
    pub fn new(params: &[ClapParamRow]) -> Self {
        let meta = params.iter().enumerate().map(|(row, &(id, mut meta, _))| {
            meta.fold.row = row;
            (id, meta)
        });
        Self {
            values: Vec::with_capacity(PARAM_EVENTS_CAP),
            mods: Vec::with_capacity(PARAM_EVENTS_CAP),
            meta: meta.collect(),
            ledger: ModLedger::default(),
            per_note_on: false,
            gestures: GestureHold::default(),
            // 変調を畳んで渡した値が、そのまま `get_value` の答えになる。
            board: Arc::new(ParamBoard::new(params.iter().map(tolerance), true)),
        }
    }

    /// 表を `params` に合わせる。変調の受け方が同じ param は、基準値と変調を引き継ぐ (`process()` の来ない間に呼ぶ)。
    pub fn refit(&mut self, params: &[ClapParamRow]) {
        let old = std::mem::take(&mut self.meta);
        let range = |m: &ClapParamMeta| (m.min.to_bits(), m.max.to_bits());
        let mut kept = HashSet::new();
        for (row, &(id, mut meta, _)) in params.iter().enumerate() {
            if let Some(m) = old.get(&id).filter(|m| m.modulatable == meta.modulatable) {
                kept.insert(id);
                let mut fold = m.fold;
                if range(m) != range(&meta) {
                    // 基準値は、いまの値から決め直す (前の範囲の値かもしれない)。変調の量は、次の buffer で新しい範囲の量が届く。
                    fold.base = self.board.unmodulated(id, meta.fold.base);
                    fold.set_offset(0.0);
                }
                meta = ClapParamMeta { fold, per_note_epoch: m.per_note_epoch, global_on: m.global_on, ..meta };
            }
            meta.fold.row = row;
            self.meta.insert(id, meta);
        }
        self.ledger.retain(|id| kept.contains(&id));
        self.board = Arc::new(self.board.refitted(params.iter().map(tolerance)));
    }

    /// `ParamEventKind::Mod` 1 件を CLAP の event に変換して積む。 modulatable param には
    /// 非破壊の `param_mod` (amount = offset·(max−min))、 それ以外は base に畳んだ絶対値。
    ///
    /// r.md #117: ノート宛 (`note_id >= 0`) は per-note 対応 param にだけ送る。 対応 param には
    /// 同 buffer に per-note が 1 件でもあれば global を捨てる (二重掛けしない)。
    fn push_mod_event(&mut self, ev: &TimedParamEvent) {
        let Some(meta) = self.meta.get_mut(&ev.param_id) else {
            return; // unknown param id — nothing to modulate
        };
        let per_note = ev.note_id >= 0;
        if per_note && !meta.takes_per_note() {
            return;
        }
        if !per_note && meta.takes_per_note() && meta.per_note_epoch == self.ledger.epoch() {
            return;
        }
        // r.md #140: ユーザーが窓で掴んでいる間は変調を止める。modulatable は amount 0 を送って
        // 基準値 (= 手で動かしている値) をそのまま鳴らし、それ以外は畳んだ絶対値を書かない。
        let held = self.gestures.is_held(ev.param_id);
        let amount = ev.value * (meta.max - meta.min);
        if !meta.modulatable {
            // No CLAP modulation channel: fold into an absolute value (plain units).
            meta.fold.set_offset(amount);
            if !held {
                self.push_folded(ev.time, ev.param_id);
            }
            return;
        }
        // ノート宛に切り替わったら、それまでの全体宛の変調を外す (残すと二重に掛かる)。
        let drop_global = per_note && std::mem::take(&mut meta.global_on);
        meta.global_on |= !per_note;
        if drop_global {
            self.mods.push(param_mod(ev.time, ev.param_id, -1, 0.0));
        }
        self.mods.push(param_mod(ev.time, ev.param_id, ev.note_id, if held { 0.0 } else { amount }));
    }

    /// `time` の絶対値 (レーンの値に、いまの変調を畳んだもの) を積む。同じ時刻の点は 1 つにする。
    fn push_folded(&mut self, time: u32, param_id: u32) {
        let Self { meta, values, ledger, gestures, board, .. } = self;
        let Some(meta) = meta.get_mut(&param_id) else { return };
        let epoch = ledger.epoch();
        if meta.modulatable {
            values.push(param_value(time, param_id, meta.fold.base));
            return;
        }
        let ev = param_value(time, param_id, meta.fold.value(epoch, gestures.is_held(param_id), (meta.min, meta.max)));
        if meta.fold.is_modulated(epoch) {
            board.folded(meta.fold.row, epoch, meta.fold.base, ev.value);
        }
        let at = meta.fold.place(epoch, time, values.len());
        if at == values.len() {
            values.push(ev);
        } else {
            values[at] = ev;
        }
    }

    /// 直前の buffer の event (`mods`) を片付け、ノート宛の変調が外れた param は、変調されていた各ノートに
    /// 変調 0 を積む。今の buffer の `per_note_epoch` を立てた後に呼ぶ。`had_per_note` = 直前の buffer に
    /// ノート宛があったか (無ければ消すだけ)。
    fn clear_mods_releasing_notes(&mut self, had_per_note: bool) {
        if !had_per_note {
            self.mods.clear();
            return;
        }
        let epoch = self.ledger.epoch();
        let meta = &self.meta;
        // engine はどのノートにも同じ刻みで送るので、最初の刻みに全ノートが 1 件ずつ居る。
        let first = self.mods.iter().find(|e| e.note_id >= 0).map(|e| e.header.time);
        self.mods.retain_mut(|e| {
            let gone = e.note_id >= 0
                && Some(e.header.time) == first
                && meta.get(&e.param_id).is_some_and(|m| m.per_note_epoch + 1 == epoch);
            (e.header.time, e.amount) = (0, 0.0);
            gone
        });
    }

    /// 変調が来なくなった param を元の値に戻す (プラグインは最後の変調を持ち続ける)。窓で掴まれていても同じ (基準値 = 手の値)。
    /// 今の buffer の印を付けた後、event を積む前に呼ぶ。
    fn release_dropped_mods(&mut self) {
        let Self { ledger, meta, mods, values, .. } = self;
        ledger.settle(|id, epoch| {
            let Some(meta) = meta.get_mut(&id) else { return false };
            if meta.fold.is_modulated(epoch) {
                return true;
            }
            if meta.modulatable {
                if std::mem::take(&mut meta.global_on) {
                    mods.push(param_mod(0, id, -1, 0.0));
                }
            } else {
                meta.fold.place(epoch, 0, values.len());
                values.push(param_value(0, id, meta.fold.base));
            }
            false
        });
    }

    /// Param events → clap_event_param_value / clap_event_param_mod.
    /// `ParamEventKind::Mod` events carry a *normalized* offset: on
    /// modulatable params we emit a non-destructive PARAM_MOD (amount =
    /// offset·(max−min)); non-modulatable params get the offset folded
    /// into an absolute value over the cached base (scaffold helpers).
    pub fn queue(&mut self, param_events: &[TimedParamEvent]) {
        self.values.clear();
        // r.md #117: per-note mod が届いた param に今の buffer の印を付ける (1 pass、 確保なし)。
        // `push_mod_event` はこの印で「global を捨てるか」 を O(1) で判定する。
        let epoch = self.ledger.begin();
        let had_per_note = std::mem::take(&mut self.per_note_on);
        let meta = &mut self.meta;
        self.board.begin(epoch, |id, value| {
            if let Some(meta) = meta.get_mut(&id) {
                meta.fold.base = value;
            }
        });
        for ev in param_events.iter().filter(|e| e.kind == ParamEventKind::Mod) {
            let Some(meta) = self.meta.get_mut(&ev.param_id) else { continue };
            let per_note = ev.note_id >= 0;
            if !per_note || meta.takes_per_note() {
                meta.fold.mark(ev.param_id, &mut self.ledger);
            }
            if per_note {
                meta.per_note_epoch = epoch;
                self.per_note_on = true;
            }
        }
        self.clear_mods_releasing_notes(had_per_note);
        self.release_dropped_mods();
        for ev in param_events {
            match ev.kind {
                // base は **時刻順に 1 件ずつ**進める (buffer 末の automation 値を全刻みの Mod の base に使うと、その時刻の
                // automation 値と「buffer 末 + 変調」が刻みごとに交互に届き、750 Hz のジッパーになる — r.md #89)。
                ParamEventKind::Value => {
                    if let Some(meta) = self.meta.get_mut(&ev.param_id) {
                        meta.fold.base = ev.value;
                        self.push_folded(ev.time, ev.param_id);
                    } else {
                        self.values.push(param_value(ev.time, ev.param_id, ev.value));
                    }
                }
                ParamEventKind::Mod => self.push_mod_event(ev),
            }
        }
    }

    /// r.md #140: プラグインが今の `process()` で出した param の出力 event (ユーザーが窓のノブを動かした)
    /// を変調側へ反映する。値は非 modulatable param を畳む基準値になり (でないと次の刻みで「古い基準値 +
    /// 変調」に戻される)、gesture の間は変調を止める。同じ buffer の中の順序は失われているので
    /// begin → 値 → end の順に当てる (クリック 1 回で 3 つが同じ buffer に来ても掴みっぱなしにならない)。
    pub fn track_plugin_edits(&mut self, OutParams { touches, values, releases }: OutParams<'_>) {
        for &id in touches {
            self.gestures.begin(id);
        }
        for &OutValue { id, value, .. } in values {
            if let Some(meta) = self.meta.get_mut(&id) {
                meta.fold.base = value;
                self.board.forget(meta.fold.row);
            }
        }
        for &id in releases {
            self.gestures.end(id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// param 1 = 非 modulatable、param 2 = modulatable。どちらも 0..=10、基準値 2。
    fn feed() -> ClapParamFeed {
        let meta = |modulatable| ClapParamMeta::new(2.0, (0.0, 10.0), modulatable, false);
        ClapParamFeed::new(&[(1, meta(false), false), (2, meta(true), false)])
    }

    /// `(param_id, 値)` の列。
    type Written = Vec<(u32, f64)>;

    /// 1 buffer ぶんの変調 (offset +0.1 = 1.0 plain) を積み、書いた値 / amount を返す。
    fn edit(h: &mut ClapParamFeed, touches: &[u32], values: &[(u32, f64)], releases: &[u32]) {
        let values: Vec<_> = values.iter().map(|&(id, value)| OutValue { id, value, meter: false }).collect();
        h.track_plugin_edits(OutParams { touches, values: &values, releases });
    }

    fn modulate(h: &mut ClapParamFeed) -> (Written, Written) {
        let (values, mods) = queue(h, &[1, 2].map(|id| TimedParamEvent::global(0, id, 0.1, ParamEventKind::Mod)));
        (values, mods.into_iter().map(|(id, _, amount)| (id, amount)).collect())
    }

    /// 1 buffer ぶんの event を積み、書いた値と変調 `(param_id, note_id, amount)` を返す。
    fn queue(h: &mut ClapParamFeed, events: &[TimedParamEvent]) -> (Written, Vec<(u32, i32, f64)>) {
        h.queue(events);
        (
            h.values.iter().map(|e| (e.param_id, e.value)).collect(),
            h.mods.iter().map(|e| (e.param_id, e.note_id, e.amount)).collect(),
        )
    }

    /// r.md #89: 変調は「その時刻までの」automation 値に畳む (buffer 末の値に畳むと、刻みごとに 2 つの値が交互に届く)。
    #[test]
    fn modulation_folds_over_the_automation_value_of_its_time() {
        let ev = |time, value, kind| TimedParamEvent::global(time, 1, value, kind);
        let events = [
            ev(0, 4.0, ParamEventKind::Value),
            ev(0, 0.1, ParamEventKind::Mod),
            ev(32, 8.0, ParamEventKind::Value),
            ev(32, 0.1, ParamEventKind::Mod),
        ];
        assert_eq!(queue(&mut feed(), &events).0, vec![(1, 5.0), (1, 9.0)]);
    }

    /// 動くレーンに、buffer の頭で 1 度だけ届く一定の変調を掛ける: どの点もレーン + 変調。
    #[test]
    fn a_steady_modulation_covers_every_point_of_a_moving_lane() {
        let lane = |time, value| TimedParamEvent::global(time, 1, value, ParamEventKind::Value);
        let wobble = TimedParamEvent::global(0, 1, 0.1, ParamEventKind::Mod);
        let mut h = feed();
        assert_eq!(queue(&mut h, &[lane(0, 4.0), wobble, lane(64, 5.0), lane(128, 6.0)]).0, [(1, 5.0), (1, 6.0), (1, 7.0)]);
        assert_eq!(h.values.iter().map(|e| e.header.time).collect::<Vec<_>>(), [0, 64, 128]);
    }

    /// 変調の割り当てを消すと変調の event が来なくなる。プラグインに残った最後の変調を 1 回だけ戻す。
    #[test]
    fn dropped_modulation_is_released_once() {
        let mut h = feed();
        h.board.ask(|id| (id == 1).then_some(4.0));
        modulate(&mut h);
        assert_eq!(modulate(&mut h).0, vec![(1, 5.0)], "続いている間は戻さない");
        let (values, mods) = queue(&mut h, &[TimedParamEvent::global(0, 1, 6.0, ParamEventKind::Value)]);
        assert_eq!(values, vec![(1, 6.0)], "同じ時刻の automation があれば、その値");
        assert_eq!(mods, vec![(2, -1, 0.0)]);
        assert_eq!(queue(&mut h, &[]), (vec![], vec![]), "2 度は戻さない");
        assert_eq!(modulate(&mut h).0, vec![(1, 7.0)], "掛け直せる");
    }

    /// ノート宛の変調: 始まったら全体宛を外し、割り当てを消したら鳴っている各ノートの変調を外す。
    #[test]
    fn dropped_per_note_modulation_is_released_for_each_note() {
        let mut h = feed();
        h.meta.get_mut(&2).unwrap().per_note = true;
        let to = |time, note_id, value| TimedParamEvent { note_id, ..TimedParamEvent::global(time, 2, value, ParamEventKind::Mod) };
        assert_eq!(queue(&mut h, &[to(0, -1, 0.1)]).1, vec![(2, -1, 1.0)]);
        let both = [to(0, -1, 0.1), to(0, 7, 0.2), to(0, 8, 0.3), to(32, 7, 0.4)];
        assert_eq!(queue(&mut h, &both).1, vec![(2, -1, 0.0), (2, 7, 2.0), (2, 8, 3.0), (2, 7, 4.0)]);
        assert_eq!(queue(&mut h, &both).1, vec![(2, 7, 2.0), (2, 8, 3.0), (2, 7, 4.0)]);
        // ノート宛だけ外れ、全体宛は残る。
        let global = [to(0, -1, 0.1)];
        assert_eq!(queue(&mut h, &global).1, vec![(2, 7, 0.0), (2, 8, 0.0), (2, -1, 1.0)]);
        assert_eq!(queue(&mut h, &global).1, vec![(2, -1, 1.0)]);
        // 両方外れる。
        queue(&mut h, &both);
        assert_eq!(queue(&mut h, &[]).1, vec![(2, 7, 0.0), (2, 8, 0.0)]);
        assert!(queue(&mut h, &[]).1.is_empty());
    }

    /// r.md #140: プラグインの窓でノブを掴んでいる間は変調を書かず、離した後はユーザーの値を基準に再開する。
    #[test]
    fn plugin_window_gesture_pauses_modulation_and_rebases() {
        let mut h = feed();
        let (values, mods) = modulate(&mut h);
        assert_eq!(values, vec![(1, 3.0)], "掴む前: 非 modulatable は基準値 2 + 変調 1 の絶対値");
        assert_eq!(mods, vec![(2, 1.0)], "掴む前: modulatable は param_mod");

        // ユーザーが窓で両方のノブを掴んで 7 へ動かした (プラグインの出力 event)。
        edit(&mut h, &[1, 2], &[(1, 7.0), (2, 7.0)], &[]);
        let (values, mods) = modulate(&mut h);
        assert!(values.is_empty(), "掴んでいる間は絶対値で上書きしない: {values:?}");
        assert_eq!(mods, vec![(2, 0.0)], "掴んでいる間の modulatable は変調 0 (手の値をそのまま鳴らす)");

        // 離した。
        edit(&mut h, &[], &[], &[1, 2]);
        let (values, mods) = modulate(&mut h);
        assert_eq!(values, vec![(1, 8.0)], "離した後: 新しい基準値 7 + 変調 1");
        assert_eq!(mods, vec![(2, 1.0)], "離した後: modulatable の変調が戻る");
    }

    /// クリック 1 回 (begin / 値 / end が同じ buffer) でも掴みっぱなしにならず、値は基準値に入る。
    #[test]
    fn gesture_within_one_buffer_does_not_stick() {
        let mut h = feed();
        edit(&mut h, &[1], &[(1, 5.0)], &[1]);
        let (values, _) = modulate(&mut h);
        assert_eq!(values, vec![(1, 6.0)]);
    }
}
