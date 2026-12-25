//! カメラのレーンのロジック: 追従の式、効いているショット、時間操作での割り方 (`docs/plan_daw_screen_mv.md` §5.2 / §5.3)。
//!
//! 型 (`camera.rs`) と違い wire に載らないので `common/build.rs` の `WIRE_SOURCES` 対象外。

use super::{CameraTrack, FollowMode, Shot, ShotLook};
use crate::timing::MAX_SONG_BEATS;

/// これより近い 2 つの時刻は同じとみなす (拍)。
const SAME_BEAT: f64 = 1e-6;

fn same_beat(a: f64, b: f64) -> bool {
    (a - b).abs() < SAME_BEAT
}

/// 追従する左端。**時刻だけで決まる** (直前の左端に依らない) ので、途中から再生した画面と頭から通した書き出しが同じ絵に
/// なる。0 での下限は付けない — ページの区切りを保ったままショットを割るのに、負の左端が要る。
/// ページの頭ちょうどのコマの時刻は、秒からの換算で僅かに手前へずれうる ([`SAME_BEAT`] までは同じ時刻とみなす。
/// しないと、頭の 1 コマだけ 1 ページ前が映る)。
fn follow_left(mode: FollowMode, pos: f64, stored_left: f64, page_basis: f64, visible: f64) -> f64 {
    match mode {
        FollowMode::Off => stored_left,
        FollowMode::Scroll => pos - visible * 0.5,
        FollowMode::Page if visible > 0.0 => page_basis + ((pos - page_basis + SAME_BEAT) / visible).floor() * visible,
        FollowMode::Page => stored_left,
    }
}

impl Shot {
    /// 保存した左端 (song 絶対拍)。
    #[must_use]
    pub fn stored_left(&self) -> f64 {
        self.start_beat + self.look.left_beats
    }

    /// ページの区切りの基準。頭が保存した画面の中にあればその画面を 1 ページ目にし、外なら頭から数える。
    fn page_basis(&self, visible: f64) -> f64 {
        let left = self.stored_left();
        if (left - SAME_BEAT..left + visible).contains(&self.start_beat) { left } else { self.start_beat }
    }

    /// 時刻 `beat` の左端 ([`follow_left`]、下限なし)。`visible` は実際に見えている拍数。
    #[must_use]
    pub fn left_at(&self, beat: f64, visible: f64) -> f64 {
        follow_left(self.look.follow, beat, self.stored_left(), self.page_basis(visible), visible)
    }

    /// 時刻と寸法が使える値か (壊れたファイル / clipboard の信頼境界)。
    fn is_sane(&self) -> bool {
        let l = &self.look;
        (0.0..=MAX_SONG_BEATS).contains(&self.start_beat)
            && l.left_beats.abs() <= MAX_SONG_BEATS
            && l.visible_beats > 0.0
            && l.visible_beats <= MAX_SONG_BEATS
            && [l.row_h, l.header_w, l.inspector_w, l.master_panel_w].iter().all(|v| v.is_finite())
            && l.top_row.is_none_or(|(_, f)| f.is_finite())
            && l.track_row_h.iter().all(|(_, h)| h.is_finite())
            && l.lane_row_h.iter().all(|(_, h)| h.is_finite())
            && l.master_panel_sections.iter().all(|h| h.is_finite())
    }

    /// `next` へ切り替えても絵が変わらないか (`next` の頭より後ろで、`self` を続けた絵と同じ)。
    fn continues_into(&self, next: &Shot) -> bool {
        let same_look = ShotLook { left_beats: next.look.left_beats, ..self.look.clone() } == next.look;
        same_look
            && match self.look.follow {
                FollowMode::Scroll => true,
                FollowMode::Off => same_beat(self.stored_left(), next.stored_left()),
                FollowMode::Page => {
                    let v = self.look.visible_beats;
                    let pages = (self.page_basis(v) - next.page_basis(v)) / v;
                    same_beat(pages * v, pages.round() * v)
                }
            }
    }
}

impl CameraTrack {
    /// 時刻 `beat` に効いているショット。最初のショットより前は最初のショット。
    #[must_use]
    pub fn shot_at(&self, beat: f64) -> Option<&Shot> {
        self.shots.iter().rev().find(|s| s.start_beat <= beat + SAME_BEAT).or_else(|| self.shots.first())
    }

    /// 時刻 `beat` ちょうどに頭があるショット。
    #[must_use]
    pub fn shot_starting_at(&self, beat: f64) -> Option<&Shot> {
        self.shots.iter().find(|s| same_beat(s.start_beat, beat))
    }

    /// ショットを置く。同じ時刻にあれば見た目だけを差し替える (id と名前は残す)。
    pub fn put(&mut self, shot: Shot) {
        if let Some(old) = self.shots.iter_mut().find(|s| same_beat(s.start_beat, shot.start_beat)) {
            old.look = shot.look;
            return;
        }
        self.shots.push(shot);
        self.sort();
    }

    pub(super) fn sort(&mut self) {
        self.shots.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    }

    /// `at` でショットを割る (絵は変わらない)。置いた写しの id を返す。既に頭があれば何も置かず、その頭を `at` に揃える
    /// (後段の「範囲に入るか」の判定が丸めで食い違わないように)。
    pub(super) fn split_at(&mut self, at: f64, alloc_id: impl FnOnce() -> u32) -> Option<u32> {
        if let Some(s) = self.shots.iter_mut().find(|s| same_beat(s.start_beat, at)) {
            s.start_beat = at;
            return None;
        }
        let mut copy = self.shot_at(at)?.clone();
        copy.look.left_beats = copy.left_at(at, copy.look.visible_beats) - at;
        copy.start_beat = at;
        copy.id = alloc_id();
        let id = copy.id;
        self.shots.push(copy);
        self.sort();
        Some(id)
    }

    /// 時間操作が割って置いた写し (`made`) のうち、あっても絵が変わらないものを取り除く。人が置いたショットは消さない。
    pub(super) fn drop_redundant(&mut self, made: &[u32]) {
        let mut i = 1;
        while i < self.shots.len() {
            if made.contains(&self.shots[i].id) && self.shots[i - 1].continues_into(&self.shots[i]) {
                self.shots.remove(i);
            } else {
                i += 1;
            }
        }
        // 先頭の写しは、次のショットが「最初より前」も受け持つので、同じ絵なら要らない。
        if let [first, second, ..] = self.shots.as_slice()
            && made.contains(&first.id)
            && first.continues_into(second)
        {
            self.shots.remove(0);
        }
    }

    /// 読み込みの信頼境界: 非有限の時刻と、壊れた寸法を持つショットを落とし、並びと「同じ時刻に 1 つ」を戻す。冪等。
    pub(super) fn sanitize(&mut self) {
        self.shots.retain(Shot::is_sane);
        for s in &mut self.shots {
            s.look.panels = s.look.panels.sanitized();
            if let Some((_, frac)) = &mut s.look.top_row {
                *frac = frac.clamp(0.0, 1.0);
            }
        }
        self.sort();
        // 残すのは後ろ — `shot_at` が選ぶ方。
        self.shots.dedup_by(|later, kept| {
            let same = same_beat(later.start_beat, kept.start_beat);
            if same {
                std::mem::swap(later, kept);
            }
            same
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Section, Song};

    fn shot(id: u32, start: f64, left: f64, follow: FollowMode, header_w: f32) -> Shot {
        let look = ShotLook { left_beats: left - start, visible_beats: 16.0, follow, header_w, ..ShotLook::default() };
        Shot { id, start_beat: start, name: String::new(), look }
    }

    fn song(shots: Vec<Shot>) -> Song {
        let mut s = Song { camera: CameraTrack { shots }, ..Song::default() };
        s.ids.next_shot_id = 100;
        s
    }

    /// 時刻 `beat` に見えるもの: どのショットの見た目か (header_w で見分ける) と左端。
    fn seen(s: &Song, beat: f64) -> (f32, f64) {
        let shot = s.camera.shot_at(beat).unwrap();
        (shot.look.header_w, shot.left_at(beat, 16.0).max(0.0))
    }

    #[test]
    fn page_shot_keeps_the_playhead_visible_even_before_its_head() {
        for (start, left) in [(33.0, 25.0), (33.0, 100.0), (0.0, 0.0), (40.0, 40.0)] {
            let s = song(vec![shot(1, start, left, FollowMode::Page, 1.0)]);
            for i in 0..1000 {
                let beat = f64::from(i) * 0.1;
                let (_, l) = seen(&s, beat);
                assert!((l..l + 16.0 + 1e-6).contains(&beat), "start={start} left={left} beat={beat} l={l}");
            }
        }
    }

    /// 頭が画面の左端にあるショット: コマの時刻が頭より僅かに手前へずれても、頭のコマは 1 ページ目。
    #[test]
    fn page_shot_first_frame_is_its_first_page() {
        let s = song(vec![shot(1, 0.0, 0.0, FollowMode::Page, 1.0), shot(2, 20.0, 20.0, FollowMode::Page, 2.0)]);
        assert_eq!(seen(&s, 19.999_999_999_999_99), (2.0, 20.0));
        assert_eq!(seen(&s, 35.999_999_999_999_99), (2.0, 36.0));
    }

    /// 削除の範囲の頭より丸め誤差だけ手前にあるショットは、範囲の中とみなして消す (残すと同じ時刻に 2 つ並ぶ)。
    #[test]
    fn delete_takes_a_shot_a_rounding_error_before_the_range() {
        let a = 1.0 / 3.0;
        let mut s = song(vec![
            shot(1, 0.0, 0.0, FollowMode::Off, 1.0),
            shot(2, 4.0 / 3.0 - 1.0, 0.0, FollowMode::Off, 2.0),
            shot(3, 2.0, 0.0, FollowMode::Off, 3.0),
        ]);
        assert!(s.camera.shots[1].start_beat < a);
        s.delete_time_range(a, 3.0).unwrap();
        assert_eq!(s.camera.shots.iter().map(|x| x.look.header_w).collect::<Vec<_>>(), vec![1.0, 3.0]);
    }

    /// 時間操作の後も、残った時刻には前と同じ絵が (ずれた分だけ動いて) 見える。追従の 3 方式すべて。
    #[test]
    fn time_ops_keep_what_each_remaining_beat_showed() {
        for mode in [FollowMode::Off, FollowMode::Scroll, FollowMode::Page] {
            let base = song(vec![
                shot(1, 10.0, 5.0, mode, 1.0),
                shot(2, 30.0, 27.0, mode, 2.0),
                shot(3, 50.0, 60.0, mode, 3.0),
            ]);
            let shifted = |s: &Song, beat: f64, d: f64| {
                let (h, l) = s.camera.shot_at(beat).map(|x| (x.look.header_w, x.left_at(beat, 16.0))).unwrap();
                (h, (l + d).max(0.0))
            };
            let same = |got: (f32, f64), want: (f32, f64), at: &str| {
                assert!(got.0 == want.0 && (got.1 - want.1).abs() < 1e-6, "{mode:?} {at}: {got:?} != {want:?}");
            };
            // 範囲の削除: [20, 36)。
            let mut del = base.clone();
            del.delete_time_range(20.0, 36.0).unwrap();
            for i in 0..80 {
                let b = f64::from(i) + 0.25;
                if b < 20.0 {
                    same(seen(&del, b), shifted(&base, b, 0.0), "delete/前");
                } else {
                    same(seen(&del, b), shifted(&base, b + 16.0, -16.0), "delete/後");
                }
            }
            // 時間の挿入: 34 拍に 8 拍。
            let mut ins = base.clone();
            ins.insert_time(34.0, 8.0).unwrap();
            for i in 0..80 {
                let b = f64::from(i) + 0.25;
                if b < 34.0 {
                    same(seen(&ins, b), shifted(&base, b, 0.0), "insert/前");
                } else if b >= 42.0 {
                    same(seen(&ins, b), shifted(&base, b - 8.0, 8.0), "insert/後");
                }
            }
            // 複製: [28, 34) を直後に。
            let mut dup = base.clone();
            dup.duplicate_time_range(28.0, 34.0).unwrap();
            for i in 0..80 {
                let b = f64::from(i) + 0.25;
                if b < 34.0 {
                    same(seen(&dup, b), shifted(&base, b, 0.0), "dup/前");
                } else {
                    same(seen(&dup, b), shifted(&base, b - 6.0, 6.0), "dup/後");
                }
            }
            // セクションの移動: [20, 36) を 0 へ。
            let mut mv = base.clone();
            mv.sections =
                vec![Section { id: 1, name: String::new(), color: [0.0; 3], start_beat: 20.0, len_beats: 16.0 }];
            assert!(!mv.move_section(1, 0.0).is_empty());
            for i in 0..80 {
                let b = f64::from(i) + 0.25;
                let d = if b < 16.0 { -20.0 } else if b < 36.0 { 16.0 } else { 0.0 };
                same(seen(&mv, b), shifted(&base, b - d, d), "move");
            }
            for s in [&del, &ins, &dup, &mv] {
                assert!(s.camera.shots.windows(2).all(|w| w[0].start_beat < w[1].start_beat));
                let ids: std::collections::HashSet<u32> = s.camera.shots.iter().map(|x| x.id).collect();
                assert_eq!(ids.len(), s.camera.shots.len(), "id は重複しない");
                assert!(!ids.contains(&0));
            }
        }
    }

    /// 連続のショット 1 つの曲では、どの時間操作をしてもショットが増えない。
    #[test]
    fn time_ops_leave_no_needless_shots() {
        let mut s = song(vec![shot(1, 10.0, 5.0, FollowMode::Scroll, 1.0)]);
        s.delete_time_range(20.0, 24.0).unwrap();
        s.insert_time(12.0, 4.0).unwrap();
        s.duplicate_time_range(16.0, 20.0).unwrap();
        assert_eq!(s.camera.shots.iter().map(|x| x.id).collect::<Vec<_>>(), vec![1]);
    }

    /// 別のプロジェクトへ貼るときは、番号がたまたま一致した別のトラックを指さないようショットを運ばない。
    #[test]
    fn paste_into_another_project_carries_no_shots() {
        let src = song(vec![shot(1, 0.0, 0.0, FollowMode::Off, 1.0)]);
        let copy = src.copy_time_range(4.0, 8.0).unwrap();
        let mut dst = song(Vec::new());
        dst.paste_time_range(0.0, &copy, false).unwrap();
        assert!(dst.camera.is_empty());
        dst.paste_time_range(0.0, &copy, true).unwrap();
        assert_eq!(dst.camera.shots.len(), 1);
    }

    #[test]
    fn wire_carries_no_shots() {
        let cfg = bincode::config::standard();
        let with = song(vec![shot(1, 0.0, 0.0, FollowMode::Off, 1.0)]);
        let mut without = with.clone();
        without.camera = CameraTrack::default();
        let bytes = bincode::encode_to_vec(&with, cfg).unwrap();
        assert_eq!(bytes, bincode::encode_to_vec(&without, cfg).unwrap());
        let (back, _): (Song, usize) = bincode::decode_from_slice(&bytes, cfg).unwrap();
        assert_eq!(back, without);
    }

    #[test]
    fn load_repairs_broken_shots() {
        let mut nan = shot(3, 8.0, 0.0, FollowMode::Off, 1.0);
        nan.look.visible_beats = f64::NAN;
        let mut s = song(vec![shot(2, 4.0, 0.0, FollowMode::Off, 2.0), nan, shot(2, 0.0, 0.0, FollowMode::Off, 1.0)]);
        s.normalize_after_load().unwrap();
        let starts: Vec<f64> = s.camera.shots.iter().map(|x| x.start_beat).collect();
        assert_eq!(starts, vec![0.0, 4.0]);
        assert_ne!(s.camera.shots[0].id, s.camera.shots[1].id);
        let once = s.clone();
        s.normalize_after_load().unwrap();
        assert_eq!(s, once, "冪等");
    }
}
