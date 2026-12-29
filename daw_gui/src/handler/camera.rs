//! handler::camera — ショットの編集と、再生位置のショットを画面に当て続けるカメラ (`docs/plan_daw_screen_mv.md` §5.3)。
//!
//! 画面とショットの変換は [`super::camera_look`]。元の見方は `ProjectState::view_base` / `UiPrefs::side_base` に退避し、
//! ある間の保存はそちらを書く。手で画面を動かしたかは、最後に当てた画面と今の画面を比べて見分ける — 操作の入口ごとに
//! 印を立てると、足し忘れた操作だけカメラに巻き戻される。

use common::model::Shot;

use crate::app_types::EditSurface;
use crate::event_camera::CameraEvent;
use crate::state::AppData;
use crate::state::camera::{AppliedShot, CameraMode, ScreenLook, ScreenSizes, ScreenState, Settle, WholeScreen};

/// ショットが替わったところで、寸法が落ち着くまで待つフレームの上限 (1 枚目で段とパネル、2 枚目で行の高さ、3 枚目で縦の
/// 位置が決まり、次の 1 枚で変わらないことを確かめる)。
pub(crate) const MAX_SETTLE_FRAMES: usize = 8;

/// フレームの頭で runner が見た、カメラを止めておく理由。
#[derive(Debug, Clone, Copy, Default)]
pub struct CameraHold {
    /// ボタンを押している / 離したばかり。画面を動かすと掴んだものがずれるので、何もしない。
    pub pointer: bool,
    /// 文字を打っている / メニューが開いている。ショットは切り替えず (打っている欄が消える)、追従だけ続ける。
    pub busy: bool,
}

impl AppData {
    pub(crate) fn handle_camera_event(&mut self, ev: CameraEvent) {
        match ev {
            CameraEvent::PutShot { beat } => {
                self.put_shot(beat);
            }
            CameraEvent::UpdateShot { id } => self.update_shot(id),
            CameraEvent::SetShotFollow { id, follow } => self.edit_shot(id, |s| s.look.follow = follow),
            CameraEvent::MoveShot { id, beat } => {
                if beat.is_finite() {
                    self.edit_song_checked(|song| song.move_shot(id, beat));
                }
            }
            CameraEvent::DeleteShot { id } => {
                self.edit_song_checked(|song| {
                    let n = song.camera.shots.len();
                    song.camera.shots.retain(|s| s.id != id);
                    song.camera.shots.len() != n
                });
                self.cur.camera.selected.take_if(|s| *s == id);
            }
            CameraEvent::ToggleCamera => {
                if self.cur.camera.mode == CameraMode::Off {
                    self.start_camera();
                } else {
                    self.stop_camera();
                }
            }
            CameraEvent::ToggleLane => {
                let look = &mut self.cur.view.look;
                look.camera_lane = !look.camera_lane;
            }
        }
    }

    /// 帯で選んでいるショット (消えていれば `None`)。
    #[must_use]
    pub(crate) fn selected_shot(&self) -> Option<u32> {
        self.cur.camera.selected.filter(|id| self.cur.song_doc.song().camera.shot_by_id(*id).is_some())
    }

    /// 帯のショットを選ぶ (`None` = 解除)。Delete の宛先は帯になるが、画面の選択は変えないのでカメラは外れない。
    pub(crate) fn select_shot(&mut self, id: Option<u32>) {
        self.cur.camera.selected = id;
        let tag = &mut self.cur.selection.last_edit_select;
        if id.is_some() {
            *tag = Some(EditSurface::Shots);
        } else if *tag == Some(EditSurface::Shots) {
            *tag = None;
        }
    }

    // ---- ショットの編集 ----------------------------------------------------------------------------

    /// 置いたショットを返す (置けなければ `None`)。
    pub(crate) fn put_shot(&mut self, beat: Option<f64>) -> Option<u32> {
        let beat = beat.or(self.cur.transport.playhead_beat).unwrap_or(0.0);
        if !(0.0..=common::timing::MAX_SONG_BEATS).contains(&beat) {
            return None;
        }
        let look = self.capture_or_explain(beat)?;
        let old = self.cur.song_doc.song().camera.shot_starting_at(beat);
        let placed = match old.map(|s| (s.id, s.look == look)) {
            Some((id, true)) => Some(id),
            old => {
                let placed = self.edit_song(|song| {
                    let id = old.map_or_else(|| song.alloc_shot_id(), |(id, _)| id);
                    song.camera.put(Shot { id, start_beat: beat, name: String::new(), look });
                    id
                });
                if placed.is_some() {
                    self.ui_ephemeral.status_message = format!("ショットを置きました ({beat:.2} 拍)");
                }
                placed
            }
        };
        self.follow_captured_shot();
        self.select_shot(placed);
        placed
    }

    /// 今の画面で見た目を差し替える (時刻・名前・追従方式は残す)。
    fn update_shot(&mut self, id: u32) {
        let Some((beat, follow)) =
            self.cur.song_doc.song().camera.shot_by_id(id).map(|s| (s.start_beat, s.look.follow))
        else {
            return;
        };
        let Some(mut look) = self.capture_or_explain(beat) else { return };
        look.follow = follow;
        self.edit_shot(id, |s| s.look = look);
        self.follow_captured_shot();
    }

    /// ショットを 1 つ直す (変わらなければ曲の編集にしない)。
    pub(crate) fn edit_shot(&mut self, id: u32, f: impl FnOnce(&mut Shot)) {
        self.edit_song_checked(|song| {
            let Some(s) = song.camera.shot_by_id_mut(id) else { return false };
            let before = s.clone();
            f(s);
            *s != before
        });
    }

    fn capture_or_explain(&mut self, beat: f64) -> Option<common::model::ShotLook> {
        let look = self.capture_shot_look(beat);
        if look.is_none() {
            self.ui_ephemeral.status_message = "アレンジが見えていないので、ショットを置けません".into();
        }
        look
    }

    /// 今の画面をショットに採った後: いま効いているショットが今の画面そのものなら、手で動かして待っていたカメラは、
    /// そこから追いかけ直す (当て直しはしない。寸法の丸めで画面が揺れる)。離れた所のショットを採ったのなら、手で組んだ
    /// 画面はそのままにする。
    fn follow_captured_shot(&mut self) {
        if self.cur.camera.mode == CameraMode::Off {
            return;
        }
        let beat = self.camera_beat();
        let shot = self.cur.song_doc.song().camera.shot_at(beat).filter(|s| {
            self.capture_shot_look(s.start_beat)
                .is_some_and(|now| common::model::ShotLook { follow: s.look.follow, ..now } == s.look)
        });
        if let Some(shot) = shot.cloned() {
            self.cur.camera.mode = CameraMode::Following;
            self.cur.camera.applied = Some(self.applied_now(shot, None));
        }
    }

    // ---- 画面を動かす ------------------------------------------------------------------------------

    fn camera_beat(&self) -> f64 {
        self.cur.transport.playhead_beat.unwrap_or(0.0)
    }

    /// カメラが画面を持っているか (この間、アレンジの追従スクロールなど自動で動かすものは手を出さない)。録音や入力の間に
    /// 当てるのを待っていて、まだ 1 つも当てていなければ `false`。
    #[must_use]
    pub(crate) fn camera_drives_screen(&self) -> bool {
        self.cur.camera.mode == CameraMode::Following && self.cur.camera.applied.is_some()
    }

    fn start_camera(&mut self) {
        self.hold_view_base();
        self.cur.camera.mode = CameraMode::Following;
        self.cur.camera.applied = None;
    }

    pub(crate) fn stop_camera(&mut self) {
        self.cur.camera.mode = CameraMode::Off;
        self.cur.camera.applied = None;
        self.release_view_base();
        // 退避していた間に消えたトラック / クリップを指す選択を落とす。
        self.drop_dead_song_refs(self.audio_editor_target_key());
    }

    /// 再生 / シーク: 手で動かして待っていたカメラを戻す。
    pub(crate) fn resume_camera(&mut self) {
        if self.cur.camera.mode == CameraMode::Detached {
            self.cur.camera.mode = CameraMode::Following;
            self.cur.camera.applied = None;
        }
    }

    /// 手ではなくアプリが画面の状態を直した (Undo が消えたものの選択を落とした等): 今の画面を当てた画面として覚え直す。
    pub(crate) fn accept_camera_screen(&mut self) {
        if let Some(mut a) = self.cur.camera.applied.take() {
            a.screen = WholeScreen::capture(self);
            self.cur.camera.applied = Some(a);
        }
    }

    /// 編集で消えたものの選択を落とす等、アプリが画面の状態を直す所を包む: その前から手で動かしてあったのでなければ、直した
    /// 後の画面を当てた画面として覚え直す。
    pub(crate) fn keep_camera_through<R>(&mut self, f: impl FnOnce(&mut Self) -> R) -> R {
        let shown = self.cur.camera.applied.as_ref().is_some_and(|a| a.screen.is_shown(self));
        let r = f(self);
        if shown {
            self.accept_camera_screen();
        }
        r
    }

    /// 手ではなくアプリの都合で見え方を直す (値を持つだけのレーンを隠す / 録音が開いた行)。今の画面だけに書くと、カメラは
    /// 手で動かしたと取り違えて外れ、OFF で戻る元の見方には入らない。
    pub(crate) fn edit_look_everywhere(&mut self, f: impl Fn(&mut ScreenLook)) {
        f(&mut self.cur.view.look);
        if let Some(base) = &mut self.cur.view_base {
            f(&mut base.look);
        }
        if let Some(a) = &mut self.cur.camera.applied {
            f(&mut a.screen.screen.look);
        }
    }

    /// 窓のフレームの頭で 1 回呼ぶ。続けてもう 1 フレーム要るなら `true`。
    pub(crate) fn drive_camera(&mut self, hold: CameraHold) -> bool {
        if self.cur.camera.mode != CameraMode::Following {
            return false;
        }
        if hold.pointer {
            // 落ち着くのを待っている途中でも、手の操作を上書きしない (離した後の比較が拾う)。離した次のフレームも要る。
            if let Some(a) = &mut self.cur.camera.applied {
                a.settle = None;
            }
            return true;
        }
        let beat = self.camera_beat();
        let sizes = self.screen_sizes();
        let applied = self.cur.camera.applied.take();
        if let Some(a) = &applied
            && a.settle.is_none()
            && a.sizes.screen == sizes.screen
            && !a.screen.is_shown(self)
        {
            self.cur.camera.mode = CameraMode::Detached;
            return false;
        }
        // 録音中に替えると、選択と一緒に仮想鍵盤の宛先が移って録音が欠ける。
        let frozen = hold.busy || self.cur.recording.live;
        let Some(target) = self.cur.song_doc.song().camera.shot_at(beat) else { return false };
        let mut applied = match applied {
            // 当てている途中は、行の高さなどが決まるにつれてレーン領域も変わる。
            Some(a) if frozen || (a.shot == *target && (a.sizes.still_fits(&sizes, target) || a.settle.is_some())) => a,
            _ if frozen => return false,
            _ => {
                let shot = target.clone();
                self.applied_now(shot, Some(Settle::default()))
            }
        };
        let (mut looked, mut settled) = (false, false);
        if let Some(s) = applied.settle.as_mut().filter(|_| !frozen) {
            let now = (s.frames > 0).then(|| self.layout_probe());
            if now.is_some() && now == s.before {
                applied.settle = None;
                settled = true;
            } else if s.frames >= MAX_SETTLE_FRAMES {
                tracing::warn!(beat, "camera: 画面の寸法が落ち着かない");
                applied.settle = None;
                settled = true;
            } else {
                s.before = now;
                s.frames += 1;
                self.apply_shot_look(&applied.shot);
                looked = true;
            }
        }
        self.place_shot(&applied.shot, beat);
        // 毎フレーム全部を写さない: 見た目を当てていなければ、動いたのは `place_shot` が書いた左端だけ。
        applied.screen.screen.look.arrange_scroll_beat = self.cur.view.look.arrange_scroll_beat;
        // 落ち着いたときにも採る: 描く側が、当てたスクロール位置を行き止まりで詰めていることがある。
        if looked || settled || (applied.shot.look.clip_editor.is_some() && !applied.screen.is_shown(self)) {
            applied.screen = WholeScreen::capture(self);
        }
        if !frozen {
            applied.sizes = sizes;
        }
        self.cur.camera.applied = Some(applied);
        looked
    }

    fn screen_sizes(&self) -> ScreenSizes {
        let shown = self.shown_device_windows();
        ScreenSizes {
            screen: self.ui_ephemeral.screen_size,
            lanes: self.cur.peph.last_arrange_lanes_size,
            editors: shown.filter_map(|w| Some((w.device_id, self.editor_panel(w.device_id)?.picture.size))).collect(),
        }
    }

    fn applied_now(&self, shot: Shot, settle: Option<Settle>) -> AppliedShot {
        AppliedShot {
            shot,
            screen: WholeScreen::capture(self),
            sizes: self.screen_sizes(),
            settle,
        }
    }

    // ---- 元の見方の退避 ----------------------------------------------------------------------------

    /// ショットを当てる前に、元の見方を退避する (既にあれば採り直さない)。
    pub(crate) fn hold_view_base(&mut self) {
        if self.cur.view_base.is_none() {
            self.cur.view_base = Some(ScreenState::capture(&self.cur));
        }
        self.ui_prefs.side_base.get_or_insert(self.ui_prefs.side);
    }

    /// 退避した見方へ戻す (無ければ何もしない)。
    pub(crate) fn release_view_base(&mut self) {
        if let Some(base) = self.cur.view_base.take() {
            base.restore(&mut self.cur);
        }
        // サイドパネルは全タブ共通で、退避しているのは見えているタブなので、背景タブを触っている間は動かさない。
        if self.tabs.visiting_from.is_none() {
            self.release_side_base();
        }
        self.sync_meter_control();
    }

    fn release_side_base(&mut self) {
        if let Some(side) = self.ui_prefs.side_base.take() {
            self.ui_prefs.side = side;
        }
    }

    /// 見えているタブが替わった: サイドパネルを元へ戻し、新しいタブのカメラが動いていれば当て直させる。
    pub(crate) fn camera_after_tab_change(&mut self) {
        self.release_side_base();
        if self.cur.camera.mode != CameraMode::Off {
            self.cur.camera.applied = None;
            self.ui_prefs.side_base = Some(self.ui_prefs.side);
        }
        self.sync_meter_control();
    }

    /// 画面ごとの書き出しの始まり: 終わったら戻す今の画面を返す。
    pub(crate) fn begin_screen_capture(&mut self) -> WholeScreen {
        self.hold_view_base();
        WholeScreen::capture(self)
    }

    /// 書き出しの終わり: 始めたときの画面へ戻す。カメラが動いていれば、そこから当て直させる。
    pub(crate) fn end_screen_capture(&mut self, WholeScreen { screen, side }: WholeScreen) {
        screen.restore(&mut self.cur);
        // 書き出している間に閉じたエディタは、もう出さない。
        let gone = |app: &Self, id| app.own_window(id).is_none() && !app.cur.pipc.open_plugin_guis.contains_key(&id);
        let gone: Vec<u64> = self.cur.view.look.device_windows.iter().map(|w| w.device_id).filter(|id| gone(self, *id)).collect();
        self.cur.view.look.device_windows.retain(|w| !gone.contains(&w.device_id));
        if self.tabs.visiting_from.is_none() {
            self.ui_prefs.side = side;
        }
        if self.cur.camera.mode == CameraMode::Off {
            self.release_view_base();
        } else {
            self.cur.camera.applied = None;
            self.sync_meter_control();
        }
    }
}

#[cfg(test)]
mod tests {
    use common::model::MASTER_TRACK_ID;

    use super::*;
    use crate::app_types::EditSurface;

    const FREE: CameraHold = CameraHold { pointer: false, busy: false };

    /// 0 拍 (インスペクタあり) と 8 拍 (なし) にショットを置き、カメラを ON にして落ち着かせる。
    fn following() -> AppData {
        let mut app = crate::test_support::headless_app();
        app.cur.peph.last_arrange_lanes_size = (800.0, 400.0);
        app.ui_prefs.side.inspector_open = true;
        app.put_shot(Some(0.0));
        app.ui_prefs.side.inspector_open = false;
        app.put_shot(Some(8.0));
        app.select_shot(None);
        app.ui_prefs.side.inspector_open = true;
        app
    }

    fn settle(app: &mut AppData) {
        for _ in 0..=MAX_SETTLE_FRAMES {
            app.drive_camera(FREE);
        }
        assert!(app.cur.camera.applied.as_ref().is_some_and(|a| a.settle.is_none()));
    }

    /// 描く側が、当てたスクロール位置を行き止まりで詰めても、手で動かしたことにはしない。
    #[test]
    fn a_scroll_clamped_by_the_view_does_not_detach_the_camera() {
        let mut app = following();
        app.edit_song(|song| song.camera.shots[0].look.inspector_scroll = 500.0);
        app.start_camera();
        for _ in 0..=MAX_SETTLE_FRAMES {
            app.drive_camera(FREE);
            let scroll = &mut app.cur.view.look.inspector_scroll;
            *scroll = scroll.min(300.0);
        }
        assert_eq!(app.cur.camera.mode, CameraMode::Following);
        assert!(app.cur.camera.applied.as_ref().is_some_and(|a| a.settle.is_none()));
    }

    /// 離れた所のショットを今の画面で更新しても、手で組んだ画面はそのまま。
    #[test]
    fn updating_a_distant_shot_keeps_the_screen_made_by_hand() {
        let mut app = following();
        app.start_camera();
        settle(&mut app);
        app.cur.view.look.piano_roll_fold = !app.cur.view.look.piano_roll_fold;
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Detached);
        let (made, distant) = (app.cur.view.look.piano_roll_fold, app.cur.song_doc.song().camera.shots[1].id);
        app.update_shot(distant);
        app.drive_camera(FREE);
        assert_eq!((app.cur.camera.mode, app.cur.view.look.piano_roll_fold), (CameraMode::Detached, made));
    }

    /// ピアノロールの空白をクリックして選択が無くても、撮ったショットは出していたクリップだけを開く。
    #[test]
    fn a_shot_opens_the_clips_left_open_by_the_piano_roll() {
        let mut app = following();
        let first = app.cur.song_doc.song().tracks[0].id;
        let clip = |id: u32, start: f64, len: f64, content_id| common::model::Clip {
            id,
            content_id,
            start_beat: start,
            length_beats: len,
            ..Default::default()
        };
        app.edit_song(|song| {
            let cid = song.alloc_content(common::model::ClipContent::default(), String::new());
            song.tracks[0].clips = vec![clip(1, 4.0, 4.0, cid), clip(2, 8.0, 4.0, cid)];
            song.tracks.push(crate::app::track_with(|t| {
                t.id = 90;
                t.clips = vec![clip(3, 4.0, 16.0, cid)];
            }));
        });
        let key = |track_id, clip_id| common::model::ClipKey { track_id, clip_id };
        for clips in [vec![key(first, 1), key(first, 2)], vec![key(first, 1), key(90, 3)]] {
            app.set_time_selection(None);
            app.cur.selection.opened.clips = clips.clone();
            app.set_note_selection(&[]);
            let shot = app.put_shot(Some(16.0)).unwrap();
            app.set_time_selection(None);
            let shot = app.cur.song_doc.song().camera.shots.iter().find(|s| s.id == shot).unwrap().clone();
            app.apply_shot_look(&shot);
            assert_eq!(app.shown_pianoroll_clips(), clips);
        }
    }

    /// 手で開いたエディタの絵が届いても、ショットを当て直さない (当て直すと消える)。
    #[test]
    fn only_editors_in_the_shot_make_it_fit_again() {
        let app = following();
        let mut shot = app.cur.song_doc.song().camera.shots[0].clone();
        let sizes = |editors| ScreenSizes { screen: (1.0, 1.0), lanes: (1.0, 1.0), editors };
        let picture = sizes(vec![(77, (10, 10))]);
        assert!(sizes(vec![]).still_fits(&picture, &shot));
        shot.look.device_windows.push(common::model::ShotDeviceWindow { device_id: 77, x: 0.0, y: 0.0, scale: 1.0 });
        assert!(!sizes(vec![]).still_fits(&picture, &shot));
    }

    /// プラグインのエディタの開閉は、カメラを外さず、OFF で戻る見方にも効く (残ると、次に別の窓で開いたときに両方へ
    /// 出る)。
    #[test]
    fn plugin_editors_open_and_close_in_every_view() {
        let mut app = following();
        app.start_camera();
        settle(&mut app);
        let editor = |title: &str| crate::state::project::OpenEditor {
            title: title.into(),
            route: common::protocol::EditorRoute::WINDOW,
            in_main: true,
        };
        app.cur.pipc.open_plugin_guis.insert(77, editor("a"));
        app.open_device_window(77);
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Following);
        let base_has = |app: &AppData| app.cur.view_base.as_ref().is_some_and(|b| b.look.device_windows.iter().any(|w| w.device_id == 77));
        assert!(app.device_window_open(77) && base_has(&app));
        // host が落ちた。
        app.forget_open_editors();
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Following);
        assert!(!app.device_window_open(77) && !base_has(&app));
    }

    #[test]
    fn no_shot_is_applied_while_recording_or_typing() {
        let mut app = following();
        app.start_camera();
        app.cur.transport.playhead_beat = Some(9.0);
        app.cur.recording.live = true;
        assert!(!app.drive_camera(FREE));
        app.cur.recording.live = false;
        assert!(!app.drive_camera(CameraHold { busy: true, ..FREE }));
        assert!(app.ui_prefs.side.inspector_open, "まだ当てない");
        settle(&mut app);
        assert!(!app.ui_prefs.side.inspector_open);
    }

    #[test]
    fn turning_the_camera_off_restores_the_selection_exactly() {
        for tracks in [vec![], vec![MASTER_TRACK_ID]] {
            let mut app = following();
            app.cur.selection.selected_track_ids = tracks.clone();
            app.start_camera();
            settle(&mut app);
            app.stop_camera();
            assert_eq!(app.cur.selection.selected_track_ids, tracks);
        }
    }

    /// アレンジの空きのクリックは、キーの宛先が変わるだけで画面を動かしていない。
    #[test]
    fn clicking_an_empty_spot_does_not_detach() {
        let mut app = following();
        app.start_camera();
        settle(&mut app);
        app.leave_launcher_for_arrangement();
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Following);
        assert!(app.cur.selection.last_edit_select.is_some());
    }

    #[test]
    fn the_app_editing_the_look_does_not_detach_and_survives_off() {
        let mut app = following();
        let track = app.cur.song_doc.song().tracks[0].id;
        app.start_camera();
        settle(&mut app);
        app.hide_value_lane(track, 77);
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Following);
        app.stop_camera();
        assert_eq!(app.cur.view.look.hidden_automation_lanes.len(), 1);

        app.start_camera();
        settle(&mut app);
        app.ui_prefs.side.inspector_open = false;
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Detached, "手の操作では外れる");
    }

    #[test]
    fn delete_still_aims_at_the_selected_shot_after_off() {
        let mut app = following();
        app.start_camera();
        settle(&mut app);
        let id = app.cur.song_doc.song().camera.shots[1].id;
        app.select_shot(Some(id));
        app.drive_camera(FREE);
        assert_eq!(app.cur.camera.mode, CameraMode::Following, "ショットを選んでも外れない");
        app.stop_camera();
        assert_eq!(app.edit_surface(false), Some(EditSurface::Shots));
    }

    /// サイドパネルは全タブ共通: 背景タブの処理の途中で表のタブが替わっても、元の開閉へ戻る。
    #[test]
    fn the_side_panels_come_back_when_a_visited_tab_becomes_active() {
        let mut app = following();
        let first = app.cur.key;
        let second = app.new_tab().expect("tab");
        app.switch_tab(first);
        app.start_camera();
        app.cur.transport.playhead_beat = Some(9.0);
        settle(&mut app);
        assert!(!app.ui_prefs.side.inspector_open);
        app.with_project(second, AppData::activate_visited_tab);
        assert_eq!(app.cur.key, second);
        assert!(app.ui_prefs.side.inspector_open);
        assert!(app.ui_prefs.side_base.is_none());
    }
}
