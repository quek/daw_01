//! r.md #163: piano_roll 下段のレーン — ノートの **ベロシティ** か **発音確率** を、同じロリポップ・同じドラッグの規則
//! (押した柱が選択に入っていれば選択ノートをまとめて / 絶対値 / 3px 未満は何もしない / Esc で押す前の値へ戻す /
//! ダブルクリックで既定値に戻す) で見せて編集する。引いている値は動かすたびに曲へ書く ([`NoteLane::follow`]) ので、
//! 再生しながら引くと次の発音から音に出る (歌唱トラックの再生中の歌は、ベロシティを読まないので変わらない)
//! (旧 velocity lane、M14 Phase 64 / daw_01 #018)。どちらを出すかはレーン左 (鍵盤の真下) の切り替えで選ぶ
//! (`AppData::cur.view.look.piano_roll_lane`。見方の都合なので dirty は立てない)。
//!
//! 発音確率は VOICEVOX の歌唱ノートには効かない (事前合成) ので、歌唱トラックのノートは確率のレーンに出さない
//! (掴めない、印も出さない)。表示中のクリップが全部歌唱トラックなら、切り替えごと出さずにベロシティを出す
//! ([`NoteLane::for_shown`])。

use common::model::{DEFAULT_NOTE_VELOCITY, FULL_NOTE_PROBABILITY, PianoRollLane};
use daw_ui_core::ToggleButtonStyle;
use daw_ui_core::widgets::heavy::HeavyCtx;

use super::held_plan::HeldNotes;
use super::*;
use crate::app::{AppData, AppEvent, ClipKey};
use crate::state::ScrubGesture;
use crate::view::{scrub_gesture, value_chip};

/// 下段レーン 1 フレーム分: 何を見せるか (`kind`) と、描く / 掴む矩形 (`area`、レイアウト SSoT は `view_build`)。
#[derive(Clone, Copy, Debug)]
pub(super) struct NoteLane {
    pub kind: PianoRollLane,
    pub area: Rect,
}

/// 下段レーンの drag session (note drag と独立: レーンでの press → release で完結する)。
///
/// **絶対値 mode**: pointer.y を毎 frame `0..=上端` に直接 map する (Live / Cubase 流)。押した時点の値は
/// 元へ戻す (Esc / 押した所へ戻った) ために持つ。
#[derive(Clone, Debug)]
pub(super) struct LaneDragSession {
    /// 押した時点のレーンの種類 (drag 中に切り替わっても、押したときの意図で確定する)。
    kind: PianoRollLane,
    /// 影響範囲 (target) と、押した時点のそれぞれの値。押した柱が選択に入っていれば選択全部 (このレーンに
    /// 出ないノートを除く)、入っていなければその 1 本。press 時に固定し、drag 中の選択の変化には追従しない。
    anchor_values: Vec<(NoteKey, u8)>,
    /// 影響範囲のノートの、いま曲に書いてある値 (`anchor_values` と同じ並び)。
    written: Vec<(NoteKey, u8)>,
    /// 押した柱のノートの、押した時点の値 (動かし始めるまで現値の表示に出す)。
    grabbed_value: u8,
    /// ダブルクリックの 2 度目の press か。`true` なら pointer によらず既定値にする (Esc で戻るのは drag と
    /// 同じ)。
    pub(super) reset: bool,
    /// 押した位置 (screen px)。短い click の判定の基準。
    pub(super) anchor_mouse: (f32, f32),
    /// drag 中の最終 pointer 位置 (winit が release frame で pos を press 位置へ巻き戻す対策、note drag と同じ)。
    pub(super) last_mouse: (f32, f32),
}

impl LaneDragSession {
    /// 動かしたのが 3px 未満 = 値を変えない click。
    pub(super) fn is_click(&self) -> bool {
        let (dx, dy) = (self.last_mouse.0 - self.anchor_mouse.0, self.last_mouse.1 - self.anchor_mouse.1);
        !self.reset && dx.abs() + dy.abs() < 3.0
    }

    /// 影響範囲のノートの値が、どれもこの drag が書いたままか (Undo などで外から変わっていないか)。
    pub(super) fn is_current(&self, now: &HashMap<NoteKey, &Note>) -> bool {
        self.written.iter().all(|(id, v)| now.get(id).and_then(|n| lane_value(self.kind, n)) == Some(*v))
    }

    /// 曲の値を `values` (`anchor_values` と同じ並び) にする event。`None` = どれも変わらない。
    fn write(&mut self, values: Vec<(NoteKey, u8)>) -> Option<AppEvent> {
        let changed: Vec<_> = values.iter().zip(&self.written).filter(|(new, old)| new != old).map(|(new, _)| *new).collect();
        self.written = values;
        (!changed.is_empty()).then_some(AppEvent::SetNoteLaneValues { lane: self.kind, values: changed })
    }

    /// Esc: 押した時点の値へ戻す event。
    pub(super) fn restore(mut self) -> Option<AppEvent> {
        let anchors = std::mem::take(&mut self.anchor_values);
        self.write(anchors)
    }
}

/// `n` の `kind` のレーンでの値。`None` = そのレーンに出さない (発音確率の効かない歌唱トラックのノート)。
fn lane_value(kind: PianoRollLane, n: &Note) -> Option<u8> {
    match kind {
        PianoRollLane::Velocity => Some(n.velocity),
        PianoRollLane::Probability => n.probability,
    }
}

impl NoteLane {
    /// 表示中のクリップ (`shown`) に発音確率の効くもの (歌唱でないトラック) があり、レーン左 (鍵盤 `kbd` の真下) に
    /// 切り替えを置ける ([`switch_rect`]) なら、保存された切り替え (`AppData::cur.view.look.piano_roll_lane`) どおり。
    /// どちらかが欠けたらベロシティ (切り替えが見えないのに確率を出すと、何の値か分からず戻す手段も無い)。
    /// 2 つ目は出す切り替えの矩形。
    pub(super) fn for_shown(app: &AppData, shown: &[ClipKey], area: Rect, kbd: Rect) -> (Self, Option<Rect>) {
        let song = app.cur.song_doc.song();
        let applies = shown.iter().any(|r| song.track_by_id(r.track_id).is_some_and(|t| !t.is_voicevox_vocal()));
        let switch = switch_rect(area, kbd.x, kbd.w - HEAD_MARGIN).filter(|_| applies);
        let kind = if switch.is_some() { app.cur.view.look.piano_roll_lane } else { PianoRollLane::Velocity };
        (Self { kind, area }, switch)
    }

    /// 描く / 掴める矩形: `area` に左の余白 ([`HEAD_MARGIN`]) を足したもの。拍 → x の写像は `area` のまま
    /// (グリッドと揃える) なので、表示の先頭のノートの頭はこの余白へはみ出して丸ごと見える。
    pub(super) fn outer(self) -> Rect {
        Rect { x: self.area.x - HEAD_MARGIN, w: self.area.w + HEAD_MARGIN, ..self.area }
    }

    /// ダブルクリックで戻す値。
    fn default_value(self) -> u8 {
        match self.kind {
            PianoRollLane::Velocity => DEFAULT_NOTE_VELOCITY,
            PianoRollLane::Probability => FULL_NOTE_PROBABILITY,
        }
    }

    /// 値の上端 (頭がレーンの上端に来る値)。
    fn max(self) -> u8 {
        match self.kind {
            PianoRollLane::Velocity => 127,
            PianoRollLane::Probability => FULL_NOTE_PROBABILITY,
        }
    }

    /// `n` のこのレーンでの値 ([`lane_value`])。
    pub(super) fn value(self, n: &Note) -> Option<u8> {
        lane_value(self.kind, n)
    }

    /// ロリポップの頭 (丸) の中心 y。丸の半径ぶんを上下に空けた `[area.y + r, area.y + area.h - r]` を
    /// 上端..0 に線形 map する (上端でも丸がレーンの上端に切れない)。[`Self::value_from_y`] はこの逆写像。
    pub(super) fn head_y(self, value: u8, head_r: f32) -> f32 {
        let usable = (self.area.h - head_r * 2.0).max(0.0);
        let t = f32::from(value.min(self.max())) / f32::from(self.max());
        self.area.y + head_r + (1.0 - t) * usable
    }

    /// `py` から絶対値 (`0..=上端`)。範囲外は clamp (レーンの上を超えて drag したら上端、下を超えたら 0)。
    /// `area.h <= 0` (= レーン無し) なら 0 (defensive)。
    pub(super) fn value_from_y(self, py: f32, head_r: f32) -> u8 {
        if self.area.h <= 0.0 {
            return 0;
        }
        let usable = (self.area.h - head_r * 2.0).max(1e-3);
        let t = (1.0 - (py - self.area.y - head_r) / usable).clamp(0.0, 1.0);
        (t * f32::from(self.max())).round() as u8
    }

    /// 柱の x (note の開始拍)。
    fn stem_x(self, n: &Note, view: PianoRollView) -> f32 {
        let beat_to_px = f64::from(self.area.w) / view.len_beats.max(1e-6);
        self.area.x + ((n.start_beat - view.start_beat) * beat_to_px) as f32
    }

    /// レーン内の hit-test。x 方向の hit zone は柱の中央から左右 `max(bar_w / 2, head_r) + tolerance` px。
    ///
    /// **頭優先**: `(cx, cy)` が候補の頭 (± `head_r + tolerance`) に乗っていれば、頭が最も近い note を返す
    /// (同じ拍に重なった和音でも頭は値の高さで縦にばらけるので、掴んだ頭の 1 音だけを狙える)。
    /// **選択優先 (daw_01 #33)**: 頭に乗っていないとき (柱の途中 / 頭が同じ高さで重なる) は、その x に選択中の
    /// note があれば選択中を、無ければ後勝ち (visible 順で前面) の 1 本。レーンに出さない note と、ロック中の
    /// クリップの note (grid の `note_hit_in` と同じ規則、handler も書かない) と、隠れた note ([`NoteStyle::inert`]) は掴まない。
    /// `cy` がレーン内かは呼び出し側で判定済み。`None` = この x に柱が無い (余白の click)。
    #[allow(clippy::too_many_arguments)]
    pub(super) fn hit(
        self,
        visible: &[Note],
        view: PianoRollView,
        cx: f32,
        cy: f32,
        bar_width: f32,
        tolerance: f32,
        head_r: f32,
        is_selected: impl Fn(NoteKey) -> bool,
    ) -> Option<NoteKey> {
        let half_w = (bar_width * 0.5).max(head_r) + tolerance;
        let mut hit: Option<NoteKey> = None;
        let mut hit_selected: Option<NoteKey> = None;
        // (dy, 選択か, id): 頭に乗っている候補のうち最も近いもの。同距離なら選択中を優先。
        let mut head: Option<(f32, bool, NoteKey)> = None;
        for n in visible.iter().filter(|n| !n.style.locked && !n.style.inert) {
            let Some(value) = self.value(n) else { continue };
            let x = self.stem_x(n, view);
            // 左へスクロールアウトして頭が見えない柱は掴まない。
            if (cx - x).abs() > half_w || x + head_r < self.outer().x {
                continue;
            }
            hit = Some(n.id);
            let sel = is_selected(n.id);
            if sel {
                hit_selected = Some(n.id);
            }
            let dy = (cy - self.head_y(value, head_r)).abs();
            if dy <= head_r + tolerance {
                let closer = match head {
                    None => true,
                    Some((best_dy, best_sel, _)) => {
                        dy < best_dy - 1e-3 || ((dy - best_dy).abs() <= 1e-3 && (sel || !best_sel))
                    }
                };
                if closer {
                    head = Some((dy, sel, n.id));
                }
            }
        }
        head.map(|(_, _, id)| id).or(hit_selected).or(hit)
    }

    /// press: `at` が柱 / 頭の上なら drag session を作る (余白は `None` = 何もせず選択も変えない)。
    /// 押した柱が選択に入っていれば選択全部 (画面外の選択ノートも `notes` から引く) を、そうでなければその 1 本を動かす。
    pub(super) fn press(
        self,
        visible: &[Note],
        notes: &[Note],
        selected: &[NoteKey],
        view: PianoRollView,
        style: &PianoRollStyle,
        at: (f32, f32),
    ) -> Option<LaneDragSession> {
        let r = style.velocity_head_radius_px;
        let hit_id =
            self.hit(visible, view, at.0, at.1, style.velocity_bar_width_px, 4.0, r, |id| selected.contains(&id))?;
        let targets: HashSet<NoteKey> =
            if selected.contains(&hit_id) { selected.iter().copied().collect() } else { HashSet::from([hit_id]) };
        let anchor_values: Vec<(NoteKey, u8)> = notes
            .iter()
            .filter(|n| targets.contains(&n.id) && !n.style.locked)
            .filter_map(|n| Some((n.id, self.value(n)?)))
            .collect();
        let grabbed_value = anchor_values.iter().find(|(id, _)| *id == hit_id)?.1;
        Some(LaneDragSession {
            kind: self.kind,
            written: anchor_values.clone(),
            anchor_values,
            grabbed_value,
            reset: false,
            anchor_mouse: at,
            last_mouse: at,
        })
    }

    /// 押したときの種類で見たこのレーン (drag 中に表示中のクリップが変わってレーンが切り替わっても、押したときの
    /// 意図で preview / 確定する)。
    fn pressed(self, d: &LaneDragSession) -> Self {
        Self { kind: d.kind, ..self }
    }

    /// いま引いている値。`None` = 値を変えない (click)。曲へ書く値も読み値もここから引く。
    fn dragged_value(self, d: &LaneDragSession, head_r: f32) -> Option<u8> {
        let lane = self.pressed(d);
        if d.reset {
            return Some(lane.default_value());
        }
        (!d.is_click()).then(|| lane.value_from_y(d.last_mouse.1, head_r))
    }

    /// 引いている値を、変わったフレームだけ曲に書く (engine へはフレーム末の同期で 1 回届く)。離すまでに書いたものは全部
    /// 1 undo step。押した所から 3px 未満へ戻っている間は、押した時点の値にする。戻り値は描くための写し。
    pub(super) fn follow(self, app: &AppData, ui: &mut Ui<'_, AppData>, wid: WidgetId, head_r: f32) -> Option<LaneDragSession> {
        let mut drag = ui.widget_state::<PianoRollState>(wid).lane_drag.clone();
        // 束ね始めるのは引き始めてから: 押したフレームには、入力欄の打ちかけの確定が入りうる (別の undo step)。
        let mut pulling = app.cur.peph.scrub_gesture == Some(ScrubGesture::NoteLane);
        if let Some(d) = &mut drag {
            let v = self.dragged_value(d, head_r);
            pulling |= v.is_some();
            let edit = d.write(d.anchor_values.iter().map(|&(id, anchor)| (id, v.unwrap_or(anchor))).collect());
            ui.widget_state::<PianoRollState>(wid).lane_drag = Some(d.clone());
            push_event(ui, edit);
        }
        let held = pulling && drag.is_some() && !ui.pointer().primary_just_released;
        scrub_gesture::push(ui, app, ScrubGesture::NoteLane, held);
        drag
    }

    /// このフレームで書いた値は次のフレームの曲に出るので、描くノートには先に入れておく。同じ中身を見せるほかのクリップの
    /// 同じノートも変わる。
    pub(super) fn preview(d: &LaneDragSession, song: &common::model::Song, visible: &mut [Note]) {
        let mut contents = HashMap::new();
        let mut place = |key: NoteKey| {
            let content = contents.entry(key.clip).or_insert_with_key(|&clip| song.clip_by_key(clip).map(|c| c.content_id));
            content.map(|content| (content, key.note))
        };
        let written: HashMap<_, u8> = d.written.iter().filter_map(|&(id, v)| Some((place(id)?, v))).collect();
        for n in visible {
            let Some(&v) = place(n.id).and_then(|at| written.get(&at)) else { continue };
            match d.kind {
                PianoRollLane::Velocity => n.velocity = v,
                // 確率の効かないノートには出さない。
                PianoRollLane::Probability => n.probability = n.probability.map(|_| v),
            }
        }
    }

    /// 掴んでいる間、値をカーソルのそば (`pane` の中) に出す。
    pub(super) fn draw_readout(self, ui: &mut Ui<'_, AppData>, d: Option<&LaneDragSession>, head_r: f32, pane: Rect) {
        let Some(d) = d else { return };
        let v = self.dragged_value(d, head_r).unwrap_or(d.grabbed_value);
        let text = match d.kind {
            PianoRollLane::Velocity => v.to_string(),
            PianoRollLane::Probability => format!("{v}%"),
        };
        // レーンの上下を越えて引いても、値の付いている高さに留める。
        let y = d.last_mouse.1.clamp(self.area.y, self.area.y + self.area.h);
        value_chip::draw(ui, "pr_lane_drag_readout", &text, (d.last_mouse.0, y), pane);
    }

    /// レーン: note ごとのロリポップ (柱 + 頭の丸)。描き順は **非選択 → 選択 → 掴んでいる / 描いているノート `held` の
    /// 置いた後の姿** で、選択中は `note_selected_fill` の柱 / 頭 + `note_selected_border` の輪で手前に来る。選択があるときは
    /// 非選択を `velocity_unselected_alpha` で沈める。レーンの drag 中の値は [`Self::preview`] が `visible` に入れてある。
    pub(super) fn draw<M: ?Sized + 'static>(
        self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        visible: &[Note],
        selected: &HashSet<NoteKey>,
        held: &HeldNotes,
        view: PianoRollView,
        style: &PianoRollStyle,
    ) {
        hctx.push_rect(RectCommand {
            rect: self.outer(),
            fill: style.velocity_lane_bg,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: None,
        });
        // 選択があれば非選択を沈める。このレーンに出ない選択 (確率のレーンでの歌唱ノート) は数えない — 数えると
        // 強調するものが 1 本も無いまま全部沈む。画面外の選択は数える (従来どおり)。
        let hidden_selected = visible.iter().filter(|n| self.value(n).is_none() && selected.contains(&n.id)).count();
        let has_selection = selected.len() > hidden_selected;
        for n in visible.iter().filter(|n| !selected.contains(&n.id)) {
            // クリップ色 (無ければ velocity_bar_color) に dim / lock を反映する。柱の高さが既に値を表すので、ベロシティの
            // 陰影は掛けない。
            let base = match n.style.color {
                Some(c) => dim_toward(c, style.velocity_lane_bg, sink_of(n)),
                None => style.velocity_bar_color,
            };
            let fill = if has_selection { base.with_alpha(style.velocity_unselected_alpha) } else { base };
            self.draw_lollipop(hctx, n, view, style, (fill, None));
        }
        for n in visible.iter().filter(|n| selected.contains(&n.id)) {
            self.draw_lollipop(hctx, n, view, style, (style.note_selected_fill, Some(style.note_selected_border)));
        }
        let (fill, ring) = held.colors(style);
        for n in &held.notes {
            self.draw_lollipop(hctx, n, view, style, (fill, Some(ring)));
        }
    }

    /// `n` のロリポップ 1 本 (`ring` = 頭の輪の色)。このレーンに出さないノートと、レーンの外は描かない。
    fn draw_lollipop<M: ?Sized + 'static>(
        self,
        hctx: &mut HeavyCtx<'_, '_, M>,
        n: &Note,
        view: PianoRollView,
        style: &PianoRollStyle,
        (fill, ring): (Color, Option<Color>),
    ) {
        let Some(value) = self.value(n) else { return };
        let outer = self.outer();
        let r = style.velocity_head_radius_px;
        let stem_w = style.velocity_bar_width_px;
        let bottom = self.area.y + self.area.h;
        let cx = self.stem_x(n, view);
        // レーンの外は skip (visible は端に半分はみ出る note も含み得る)。
        if cx + r < outer.x || cx - r > self.area.x + self.area.w {
            return;
        }
        let head_y = self.head_y(value, r);
        // 柱: 頭の中心からレーンの下端まで。左へスクロールアウトする note が鍵盤の真下の切り替えに
        // 被らないよう、余白込みのレーンに閉じる。
        hctx.push_rect(RectCommand {
            rect: Rect { x: cx - stem_w * 0.5, y: head_y, w: stem_w, h: (bottom - head_y).max(0.0) },
            fill,
            border: Color::TRANSPARENT,
            border_width: 0.0,
            radius: [0.0; 4],
            clip_rect: Some(outer),
        });
        // 頭: 直径 2r の角丸 = 円。
        hctx.push_rect(RectCommand {
            rect: Rect { x: cx - r, y: head_y - r, w: r * 2.0, h: r * 2.0 },
            fill,
            border: ring.unwrap_or(Color::TRANSPARENT),
            border_width: if ring.is_some() { 1.5 } else { 0.0 },
            radius: [r; 4],
            clip_rect: Some(outer),
        });
        // 強さをずらしてあるノート: 実際に鳴る強さの高さに横線。
        if self.kind == PianoRollLane::Velocity && n.played_velocity() != n.velocity {
            hctx.push_rect(RectCommand {
                rect: Rect { x: cx - r * 1.5, y: self.head_y(n.played_velocity(), r) - 1.0, w: r * 3.0, h: 2.0 },
                fill,
                border: Color::TRANSPARENT,
                border_width: 0.0,
                radius: [0.0; 4],
                clip_rect: Some(outer),
            });
        }
    }
}

/// `event` があれば、フレーム末に送る。
pub(super) fn push_event(ui: &mut Ui<'_, AppData>, event: Option<AppEvent>) {
    if let Some(event) = event {
        ui.push_edit(Edit::mutate(move |app: &mut AppData| app.handle_event(event)));
    }
}

/// レーン左 (鍵盤の真下) の「Velocity / 確率」の切り替え。押した方がレーンに出る (もう一度押しても戻らない)。
/// `rect` が `None` (表示中のクリップが全部歌唱トラック = 確率が効かない) なら出さない。
pub(super) fn draw_switch(ui: &mut Ui<'_, AppData>, rect: Option<Rect>, current: PianoRollLane) {
    let Some(rect) = rect else { return };
    // 鍵盤幅 (既定 56px) に「Velocity」が収まる大きさ。
    let style = ToggleButtonStyle { radius: 3.0, font_size: 10.0, ..ToggleButtonStyle::from_palette(ui.palette()) };
    for (i, (kind, label)) in [(PianoRollLane::Velocity, "Velocity"), (PianoRollLane::Probability, "確率")]
        .into_iter()
        .enumerate()
    {
        let r = Rect { y: rect.y + (rect.h + SWITCH_GAP) * 0.5 * i as f32, h: (rect.h - SWITCH_GAP) * 0.5, ..rect };
        ui.toggle_button_at(("pr_lane_switch", i), label, r, current == kind, &style, move |_| {
            Edit::mutate(move |app: &mut AppData| app.cur.view.look.piano_roll_lane = kind)
        });
    }
}

/// ロリポップの頭 (丸) の半径 (px、`PianoRollStyle::velocity_head_radius_px` の値)。
pub(super) const HEAD_RADIUS: f32 = 4.0;
/// レーンの左に空ける余白 (px)。表示の先頭のノートの頭がはみ出す分 + 1。
const HEAD_MARGIN: f32 = HEAD_RADIUS + 1.0;
/// 切り替えの 2 つのボタンの間隔 (px)。
const SWITCH_GAP: f32 = 4.0;
/// 切り替えをガターに置くときの内側の余白 (px)。
const SWITCH_PAD: f32 = 3.0;
/// 切り替えのボタン 1 つの高さの上限 / 下限 (px)。下限に届かない (レーンが低すぎる) なら出さない。
const SWITCH_BUTTON_H: (f32, f32) = (20.0, 10.0);

/// 切り替えを置く矩形 (レーン左のガター = 鍵盤の真下、`kbd_w` × レーンの高さ)。低すぎて置けなければ `None`。
fn switch_rect(vel_area: Rect, kbd_x: f32, kbd_w: f32) -> Option<Rect> {
    let button_h = ((vel_area.h - SWITCH_PAD * 2.0 - SWITCH_GAP) * 0.5).min(SWITCH_BUTTON_H.0);
    (button_h >= SWITCH_BUTTON_H.1 && kbd_w > SWITCH_PAD * 2.0).then_some(Rect {
        x: kbd_x + SWITCH_PAD,
        y: vel_area.y + SWITCH_PAD,
        w: kbd_w - SWITCH_PAD * 2.0,
        h: button_h * 2.0 + SWITCH_GAP,
    })
}

/// 発音確率が 100% 未満のノートの右上に出す印 (丸)。直径はノートの高さに合わせて 3..=8 px。色はノートの上の標識の
/// 規則 ([`note_ink`]、歌詞と同じ)。角から [`MARK_INSET`] 内側に置く — コード外の音の輪郭
/// (`harmony::OUTSIDE_RING_W`、印と同じ色) と隙間を空けて、角の膨らみに見えないようにする。
pub(super) fn probability_mark_rect(note_rect: Rect) -> Rect {
    let d = (note_rect.h - MARK_INSET * 2.0).clamp(3.0, 8.0);
    Rect { x: note_rect.x + note_rect.w - d - MARK_INSET, y: note_rect.y + MARK_INSET, w: d, h: d }
}

/// 印をノートの角から離す量 (px): 輪郭の幅 + 1.5px の隙間。
const MARK_INSET: f32 = super::harmony::OUTSIDE_RING_W + 1.5;

/// 発音確率の印を出すノートか (100% と、確率の効かない歌唱トラックのノートには出さない)。
pub(super) fn has_probability_mark(n: &Note) -> bool {
    n.probability.is_some_and(|p| p < FULL_NOTE_PROBABILITY)
}

/// 止まっているノートの発音確率の印。値そのものはレーンを「確率」に切り替えて見る。selection overlay の後に呼ぶ
/// (選択中のノートでも隠れない)。
pub(super) fn draw_probability_marks<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    visible: &[Note],
    selected: &HashSet<NoteKey>,
    view: PianoRollView,
    grid: Rect,
    style: &PianoRollStyle,
) {
    for n in visible.iter().filter(|n| has_probability_mark(n)) {
        let ink = note_ink(hctx.palette(), style, n, selected.contains(&n.id), view.scale);
        draw_probability_mark(hctx, n, ink, view, grid);
    }
}

/// `n` の発音確率の印 1 つ。
pub(super) fn draw_probability_mark<M: ?Sized + 'static>(
    hctx: &mut HeavyCtx<'_, '_, M>,
    n: &Note,
    ink: Color,
    view: PianoRollView,
    grid: Rect,
) {
    let Some(shown) = main_rect(n, view, grid) else { return };
    let mark = probability_mark_rect(note_geometry_to_rect(n.start_beat, n.main_len(), n.pitch, view, grid));
    hctx.push_rect(RectCommand {
        rect: mark,
        fill: ink,
        border: Color::TRANSPARENT,
        border_width: 0.0,
        radius: [mark.w * 0.5; 4],
        clip_rect: Some(shown),
    });
}
