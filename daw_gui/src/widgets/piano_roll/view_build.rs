//! S4c Phase B-E: piano_roll widget の入力ビュー構築 (旧 `view/piano_roll_view.rs::draw`
//! の view 構築部を widget 内へ移設)。
//!
//! `AppData` (`song_doc` / `selection` / `ui_prefs` / `ui_ephemeral`) から widget が描画・
//! hit-test に使うビュー構造体 ([`BuiltPianoRoll`]) を **直接** 組み立てる。旧設計は `ui/` の
//! 汎用 widget が `common::model` を触れないため mirror 型 + `make_edit` 翻訳層を挟んでいたが、
//! widget が `daw_gui` に移ったので model 直読。
//!
//! **レイアウト SSoT**: grid / kbd / ruler / vel_area の内部レイアウトはここで **一度だけ**
//! 計算し [`PrContent`] に格納する。`run.rs` の state machine と、旧 `piano_roll_view` に
//! あった hover / hit-test mirror は同じ `grid` を参照する (= 定数からの再計算 drift を排除)。

use std::collections::HashMap;
use std::sync::Arc;

use common::lyric_text::{Alignment, Sung};
use common::model::{Clip, ClipContent, ContentId, MidiContent, Song, Track};
use daw_ui_renderer::{Color, Rect};

use crate::app::{AppData, ClipKey, NoteKey};
use crate::note_ops::NoteRef;
use crate::view::snap;
use crate::view::track_color;

use super::{KeyNames, LoopOwner, Note, NoteStyle, PianoRollStyle, PianoRollView};

/// 鍵盤レーンの幅 (px)。
pub(super) const KEYBOARD_W: f32 = 56.0;
/// velocity lane の高さ (px)。
pub(super) const VEL_LANE_H: f32 = 60.0;
/// ruler 領域の高さ (px)。
pub(super) const RULER_H: f32 = 20.0;
/// 上部 Snap toolbar の 1 段の高さ (px)。
pub(super) const TOOLBAR_H: f32 = 24.0;
/// r.md #157: ルーラー直下のコード帯の高さ (px)。曲にコードが 1 つも無ければ 0 (帯を出さない)。
pub(super) const CHORD_LANE_H: f32 = 18.0;
/// ルーラー (とコード帯) の下の歌詞の帯の高さ (px)。歌声トラックのクリップを開いていなければ 0 (帯を出さない)。
pub(super) const LYRIC_LANE_H: f32 = 20.0;
/// 低いエディタで縮めた帯がこれより低くなるなら出さない (px)。
const LYRIC_LANE_MIN_H: f32 = 14.0;
/// 複数クリップ同時表示時に右側へ出す legend パネルの幅 (px)。
pub(super) const LEGEND_W: f32 = 152.0;

/// `piano_roll()` が受け取る、`AppData` から派生した 1 フレーム分のビュー。
///
/// `toolbar_rect` / `body_full` は表示クリップの有無に関わらず常に確定する (toolbar は常時描画、
/// placeholder も `body_full` に描く)。`content` は表示する MIDI クリップがあるときのみ `Some`。
pub(super) struct BuiltPianoRoll {
    pub toolbar_rect: Rect,
    pub body_full: Rect,
    /// `None` = 表示する MIDI クリップが無い (未選択 / 非 MIDI のみ)。
    pub content: Option<PrContent>,
}

/// 表示クリップがあるときの widget 入力一式 (レイアウト rect 込み = 内部レイアウト SSoT)。
pub(super) struct PrContent {
    pub notes: Vec<Note>,
    /// 開いていないクリップの薄いノート (`notes` には混ぜない)。
    pub faint: Vec<Note>,
    pub view: PianoRollView,
    pub style: PianoRollStyle,
    pub selected: Vec<NoteKey>,
    pub shown: Vec<ClipKey>,
    pub target: ClipKey,
    /// 2 クリップ以上を同時表示中か (共有の表示位置 + union-fit)。
    pub multi: bool,
    /// 2 つ以上のトラックを出しているときの legend パネル rect。
    pub legend_rect: Option<Rect>,
    /// note grid (レイアウト SSoT。hover / hit-test / drag / 描画すべてが参照)。
    pub grid: Rect,
    pub kbd: Rect,
    pub ruler: Rect,
    /// r.md #157: ルーラー直下のコード帯 (grid と同じ x 範囲)。出さないときは `h == 0`。
    pub chord_lane: Rect,
    /// コード帯の下の歌詞の帯 (grid と同じ x 範囲)。出さないときは `h == 0`。
    pub lyric_lane: Rect,
    /// 帯に出す歌声トラック。
    pub lyric_track: Option<u32>,
    /// ノートの字を求めた中身 (歌詞の帯も同じものを見る)。
    pub sung: SungContents,
    pub vel_area: Rect,
    /// 横ズーム (px/beat)。wheel handler が anchor 保持ズームに使う。
    pub zoom_x: f32,
    /// 縦ズーム (px/semitone)。wheel handler が anchor 保持ズームに使う。
    pub zoom_y: f32,
    /// r.md #138: 対象トラックの音源が申告する鍵盤ごとの名前 (`None` = 申告なし)。
    pub key_names: Option<Arc<KeyNames>>,
    /// r.md #157: コード適合 (色分け / 構成音のガイド / 鳴る音の枠)。
    pub harmony: super::harmony::Harmony,
}

/// `AppData` から widget 入力を組み立てる (旧 `piano_roll_view::draw` L42-286)。
/// `measure_names(names, font_px)` は鍵盤の名前のうち最も長いものの描画幅 (px) を測る
/// (同じ名前の表につき初回だけ呼ばれる)。
#[allow(clippy::too_many_lines)]
pub(super) fn build(
    app: &AppData,
    area: Rect,
    measure_names: impl FnOnce(&KeyNames, f32) -> f32,
) -> BuiltPianoRoll {
    // 上部を Snap toolbar に。残りを widget 本体 (body) に渡す。
    let toolbar_h = super::toolbar::height(app, area.w).min(area.h);
    let toolbar_rect = Rect { h: toolbar_h, ..area };
    let body_full = Rect {
        x: area.x,
        y: area.y + toolbar_h,
        w: area.w,
        h: area.h - toolbar_h,
    };

    // 選択された MIDI クリップを全部同時表示。対象 (target) = 新規ノート所属先・凡例の強調行。
    let shown = app.shown_pianoroll_clips();
    let Some(target) = app.pianoroll_target_in(&shown) else {
        return BuiltPianoRoll { toolbar_rect, body_full, content: None };
    };

    // 2 つ以上のトラックを出しているとき右側に legend パネルを出し、widget 本体をその分狭める。
    //
    // r.md #64: legend を出すかどうかは **ロックが効くトラック行の有無** から導く。
    // `AppData::pianoroll_lock_rows_in` はロックの効力判定
    // (`is_pianoroll_clip_locked_in`) と同じ 1 式なので、「ロックが効いている ⟺ 解除ボタンが
    // 見えている」 が構造的に保たれる (片方だけ条件が変わる事故が起きない)。
    let lock_rows = AppData::pianoroll_lock_rows_in(&shown);
    let multi = shown.len() >= 2;
    let (body, legend_rect) = if !lock_rows.is_empty() {
        let lw = LEGEND_W.min(body_full.w * 0.4);
        (
            Rect { x: body_full.x, y: body_full.y, w: (body_full.w - lw).max(0.0), h: body_full.h },
            Some(Rect { x: body_full.x + body_full.w - lw, y: body_full.y, w: lw, h: body_full.h }),
        )
    } else {
        (body_full, None)
    };

    // 内部レイアウト (grid / kbd / ruler / vel_area) を **一度だけ** 算出 (SSoT)。
    // widget が実際に描画・hit-test する rect と一致する式 (旧 widget 内部 layout と同じ clamp)。
    // r.md #138: 名前を申告する音源のときだけ、名前が読める分だけ鍵盤を広げる。
    // r.md #48: 色は毎フレームのテーマから引く (`Default` はテーマ切替に追従しない)。
    let style = PianoRollStyle::from_theme(&app.theme);
    let key_names = target_key_names(app, target.track_id);
    let kbd_w = key_names.as_ref().map_or(KEYBOARD_W, |k| {
        k.keyboard_w(KEYBOARD_W, |k| measure_names(k, style.c_label_font_px))
    });
    let ruler_h = RULER_H.max(0.0).min(body.h * 0.5);
    // r.md #157: コード帯は曲にコードがあり、曲の時間軸のクリップ (アレンジ) を開いているときだけ。
    let chord_h = if super::chord_strip::shown(app, target) {
        CHORD_LANE_H.min((body.h - ruler_h) * 0.25).max(0.0)
    } else {
        0.0
    };
    let lyric_track = app.lyric_strip_track(&shown).map(|t| t.id);
    let lyric_h = LYRIC_LANE_H.min((body.h - ruler_h - chord_h) * 0.25);
    let lyric_h = if lyric_track.is_some() && lyric_h >= LYRIC_LANE_MIN_H { lyric_h } else { 0.0 };
    let top_h = ruler_h + chord_h + lyric_h;
    let vel_h = VEL_LANE_H.max(0.0).min((body.h - top_h) * 0.5);
    let main_h = (body.h - top_h - vel_h).max(1.0);
    let ruler = Rect { x: body.x + kbd_w, y: body.y, w: (body.w - kbd_w).max(1.0), h: ruler_h };
    let chord_lane =
        Rect { x: body.x + kbd_w, y: body.y + ruler_h, w: (body.w - kbd_w).max(1.0), h: chord_h };
    let lyric_lane = Rect { y: chord_lane.y + chord_h, h: lyric_h, ..chord_lane };
    let grid = Rect { x: body.x + kbd_w, y: body.y + top_h, w: (body.w - kbd_w).max(1.0), h: main_h };
    let kbd = Rect { x: body.x, y: body.y + top_h, w: kbd_w, h: main_h };
    let vel_area = Rect {
        x: body.x + kbd_w,
        y: body.y + top_h + main_h,
        w: (body.w - kbd_w).max(1.0),
        h: vel_h,
    };

    // dim は **トラック基準** (対象クリップのトラック以外を淡色)。
    let mut sung = SungContents::new();
    let notes = build_widget_notes(app, &shown, Some(target.track_id), &mut sung);
    // 表示状態は 1 回だけ引く (accessor はそれぞれ表示中クリップの一覧を作り直す)。
    let pr_view = app.piano_roll_view_state();
    let zoom_x = pr_view.zoom_x.max(4.0);
    let zoom_y = pr_view.zoom_y.max(6.0);
    // セルは自分の時間軸で回るので、帯に出すのは曲のループではなくセルのループ。
    let loop_owner =
        if app.cur.song_doc.song().is_session_clip(target) { LoopOwner::Cell(target) } else { LoopOwner::Song };
    let loop_range = match loop_owner {
        LoopOwner::Cell(key) => app.pianoroll_window_of(key),
        LoopOwner::Song => app.cur.transport.loop_region.range(),
    };
    // piano roll を song-absolute 座標系に統一 (セルだけは content の拍。原点の SSoT は `Song::editor_origin_beat`)。
    // ノートを軸の拍で並べ、書き戻しも軸の拍のまま渡す (中身の拍へ戻すのは `Song::plan_note_landing`)。
    // 編集中 clip の start_beat 位置の scale を採用 (単一 view 内で動的に scale が変わらない)。
    // r.md #67: 導出は `AppData::pianoroll_scale` が SSoT — カーソルキーの ↑/↓ (handler 側) が
    // 同じ関数を読むので、「画面は Fold なのにキーは半音で動く」 食い違いが起きない。
    let scale = app.pianoroll_scale();

    let view_start_beat = f64::from(pr_view.scroll_beat) + app.pianoroll_origin_in(&shown);
    let view_min_start = app.pianoroll_scroll_floor_in(&shown);

    let snap_cfg = snap::piano_roll_snap_config(app);
    #[allow(clippy::cast_possible_truncation)]
    let view = PianoRollView {
        start_beat: view_start_beat,
        min_start_beat: view_min_start,
        len_beats: f64::from(grid.w) / f64::from(zoom_x),
        pitch_top: f32::from(pr_view.top_pitch),
        pitch_visible: main_h / zoom_y,
        keyboard_w: kbd_w,
        velocity_lane_h: VEL_LANE_H,
        // r.md #87: セルを開いているときはセルの中の位置 (song の playhead ではない)。
        playhead_beat: app.pianoroll_playhead_beat(target),
        home_beat: app.editor_home_beat(target),
        ruler_h: RULER_H,
        bpm: app.cur.song_doc.song().bpm,
        time_sig: app.cur.song_doc.song().time_sig,
        snap: snap_cfg,
        sub_grid_interval_beats: snap::subgrid_interval_beats(snap_cfg, zoom_x),
        loop_range,
        loop_owner,
        dim_outside_loop: !multi && loop_owner != LoopOwner::Song,
        scale,
        snap_pitch_during_drag: app.cur.view.snap_on_draw,
        default_note_len_beats: app.cur.view.last_note_duration_beats,
    };

    // `notes` に出ている住所で持つ。
    let homes = app.note_homes(&shown);
    let mut seen = std::collections::HashSet::new();
    let selected = app.selected_notes().map(|n| homes.of(&n)).filter(|key| seen.insert(*key)).collect();
    let harmony = super::harmony::Harmony::build(app, &shown, view);

    BuiltPianoRoll {
        toolbar_rect,
        body_full,
        content: Some(PrContent {
            faint: super::faint::build(app, &shown, view, target.track_id, &mut sung),
            notes,
            view,
            style,
            selected,
            shown,
            target,
            multi,
            legend_rect,
            grid,
            kbd,
            ruler,
            chord_lane,
            lyric_lane,
            lyric_track,
            sung,
            vel_area,
            zoom_x,
            zoom_y,
            key_names,
            harmony,
        }),
    }
}

/// r.md #138: トラックの最初の音源 (MIDI を受けて音を出す device = note 入力 + audio 出力。
/// `migrate_legacy_vocal_tracks` と同じ判定) が申告している鍵盤の名前。
fn target_key_names(app: &AppData, track_id: u32) -> Option<Arc<KeyNames>> {
    app.cur.pipc.plugin_key_names.get(&key_names_device(app, track_id)?).cloned()
}

/// r.md #138: ピアノロールが鍵盤の名前を引く device (`track_id` のトラックの最初の音源) の id。
pub(crate) fn key_names_device(app: &AppData, track_id: u32) -> Option<u64> {
    let track = app.cur.song_doc.song().track_by_id(track_id)?;
    track.plugins().find(|p| p.ports.has_note_input && p.ports.has_audio_output).map(|p| p.id)
}

/// トラック 1 本の、ノートの描き方。
pub(super) struct TrackLook {
    color: Color,
    dimmed: bool,
    locked: bool,
    /// 歌声トラックか。歌う字はここだけに書く (読みを聞くのも歌声トラックの歌詞だけなので、ほかでは「…」が残る)。
    /// r.md #163: 発音確率は歌唱トラック (事前合成) には効かないので、印もレーンも出さない。
    vocal: bool,
}

impl TrackLook {
    /// `target_track` = 編集対象クリップのトラックの id (それ以外のトラックは淡色)。
    pub(super) fn of(app: &AppData, shown: &[ClipKey], track: &Track, target_track: Option<u32>) -> Self {
        Self {
            color: track_color::to_renderer(track_color::effective_track_color(&app.ui_prefs.track_color_rules, track)),
            dimmed: Some(track.id) != target_track,
            locked: app.is_pianoroll_track_locked_in(shown, track.id),
            vocal: track.is_voicevox_vocal(),
        }
    }
}

/// 中身の歌詞とノートの対応。
pub(super) struct SungContent {
    pub al: Alignment,
    /// ノートに書く字 (id → 歌うかな。読みの分からない漢字から先は「…」)。
    labels: HashMap<u32, Arc<str>>,
}

/// 中身ごとの対応。1 フレームの間、中身ごとに 1 回だけ求める (割った片は何十個でも同じ中身を見る)。
pub(super) type SungContents = HashMap<ContentId, SungContent>;

/// 中身 `id` (`c`) の対応。
pub(super) fn sung_content<'a>(cache: &'a mut SungContents, id: ContentId, c: &MidiContent) -> &'a SungContent {
    cache.entry(id).or_insert_with(|| {
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        let label = |(id, sung)| match sung {
            Sung::Kana(kana) => Some((id, Arc::from(kana))),
            Sung::Waiting => Some((id, Arc::from("…"))),
            Sung::NoLyric => None,
        };
        let labels = al.sung().into_iter().filter_map(label).collect();
        SungContent { al, labels }
    })
}

/// トラック `look` のノート `at` に書く字。
pub(super) fn sung_label(cache: &mut SungContents, song: &Song, look: &TrackLook, at: &NoteRef<'_>) -> Option<Arc<str>> {
    let id = at.clip.content_id;
    match song.clip_contents.get(&id)? {
        ClipContent::Midi(c) if look.vocal && !c.lyric_text.is_empty() => sung_content(cache, id, c).labels.get(&at.note.id).cloned(),
        _ => None,
    }
}

/// `at` を画面のノートにする。`played` = ずれたノートのある中身なら、鳴る区間 ([`common::model::played_spans`])。`inert` = 直接クリックして選ぶことしかできない。
pub(super) fn widget_note(look: &TrackLook, at: &NoteRef<'_>, lyric: Option<Arc<str>>, inert: bool, played: Option<(f64, f64)>) -> Note {
    let n = at.note;
    let sounding = at.clip.windowed_note_len(n);
    Note {
        id: at.key,
        // 軸の拍へ: 中身の拍 + 中身の 0 拍。
        start_beat: n.start_beat + at.origin,
        len_beats: n.duration_beats,
        pitch: n.pitch,
        velocity: n.velocity,
        lyric,
        muted: n.muted || at.clip.muted,
        sounding,
        onset: played.and_then(|p| at.clip.played_span(n, p)).map_or(0.0, |(start, _)| start - n.start_beat),
        played_velocity: n.played_velocity(),
        probability: (!look.vocal).then_some(n.probability),
        style: NoteStyle { color: Some(look.color), dimmed: look.dimmed, locked: look.locked, inert },
    }
}

/// 表示対象クリップ群 (`shown`) の note を [`Note`] に変換する。
///
/// 各 note の id は [`NoteKey`] (見せているクリップ + `Note::id`) なので複数クリップでも衝突しない。
/// **色はそのクリップが乗っている _トラック_ の実効色** (`effective_track_color`、凡例がトラック単位なので
/// ノートもトラック色)、非対象 _トラック_ のノートは `dimmed`、ロック中トラックのノートは `locked`
/// (widget 側で hit-test 除外)。窓の外に隠れたノートは、そこに別のクリップがあれば出さない (そのクリップのノートだけを
/// 見せる)。直接クリックして選んだ 1 つは除く。
pub(super) fn build_widget_notes(app: &AppData, shown: &[ClipKey], target_track: Option<u32>, sung: &mut SungContents) -> Vec<Note> {
    let mut out: Vec<Note> = Vec::new();
    let homes = app.note_homes(shown);
    let song = app.cur.song_doc.song();
    let mut taken: HashMap<u32, Vec<(f64, f64)>> = HashMap::new();
    for &r in shown {
        let Some(track) = song.track_by_id(r.track_id) else {
            continue;
        };
        let look = TrackLook::of(app, shown, track, target_track);
        let is_cell = song.is_session_clip(r);
        let notes = song.clip_by_key(r).map_or(&[][..], |c| song.clip_notes(c));
        let played: HashMap<u32, (f64, f64)> = notes.iter().map(|n| n.id).zip(common::model::played_spans(notes)).collect();
        for at in NoteRef::in_clip(song, r).filter(|at| homes.of(at) == at.key) {
            let inert = !app.is_note_workable(&at);
            if inert && !is_cell {
                let taken = taken.entry(r.track_id).or_insert_with(|| taken_spans(track));
                let start = at.origin + at.note.start_beat;
                let i = taken.partition_point(|s| common::model::at_or_after(start, s.0));
                if i > 0 && !common::model::at_or_after(start, taken[i - 1].1) {
                    continue;
                }
            }
            out.push(widget_note(&look, &at, sung_label(sung, song, &look, &at), inert, played.get(&at.note.id).copied()));
        }
    }
    // widget の `note_hit` は note が start_beat 昇順ソート済を仮定する。
    // 複数クリップは時間的に交錯する。同じ拍のノートは積んだ順 (表示順 × content の中の並び順) のまま。
    out.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    out
}

/// トラックの、クリップがある区間 (曲の拍、昇順。続く区間は 1 つにしてある)。
fn taken_spans(track: &Track) -> Vec<(f64, f64)> {
    let mut spans: Vec<(f64, f64)> = track.clips.iter().map(Clip::song_window).collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    spans.dedup_by(|next, last| {
        let joins = common::model::at_or_after(last.1, next.0);
        if joins {
            last.1 = last.1.max(next.1);
        }
        joins
    });
    spans
}

#[cfg(test)]
mod tests {
    use super::*;
    use common::model::{Device, PluginInstance};
    use common::plugin_format::PluginFormat;
    use common::port_config::PortConfig;
    use common::protocol::KeyName;

    fn device(id: u64, ports: PortConfig) -> Device {
        Device::Plugin(PluginInstance {
            id,
            ..PluginInstance::with_ports(format!("test.{id}"), PluginFormat::Clap, ports)
        })
    }

    /// MIDI エフェクト → 音源 A → 音源 B のトラックで、ピアノロールを開く。
    fn app_with_chain() -> AppData {
        let mut app = crate::test_support::headless_app();
        app.edit_song(|song| {
            song.tracks.clear();
            let cid = song.alloc_content_id();
            song.clip_contents.insert(
                cid,
                common::model::ClipContent::Midi(common::model::MidiContent::default()),
            );
            song.tracks.push(crate::app::track_with(|t| {
                t.id = 1;
                let midi_fx = PortConfig { has_note_input: true, has_note_output: true, ..PortConfig::default() };
                let synth = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
                t.devices = vec![device(1, midi_fx), device(2, synth), device(3, synth)];
                t.clips = vec![common::model::Clip {
                    id: 10,
                    content_id: cid,
                    length_beats: 4.0,
                    ..common::model::Clip::default()
                }];
            }));
        });
        app.set_clip_selection(vec![ClipKey { track_id: 1, clip_id: 10 }]);
        app
    }

    /// 漢字の歌詞の付いた MIDI を歌声でないトラックへ取り込んでも、来ない読みを待つ「…」をノートに出さない。
    #[test]
    fn 歌声でないトラックのノートには字を出さない() {
        let mut app = app_with_chain();
        app.edit_song(|song| {
            let content = song.tracks[0].clips[0].content_id;
            let common::model::ClipContent::Midi(c) = song.clip_contents.get_mut(&content).unwrap() else { panic!("midi") };
            c.lyric_text = "雪".into();
            c.notes = vec![common::model::Note { id: 1, duration_beats: 1.0, pitch: 60, ..Default::default() }];
        });
        let notes = content(&app).notes;
        assert_eq!(notes.iter().map(|n| n.lyric.as_deref()).collect::<Vec<_>>(), [None]);
    }

    fn names(list: &[(u8, &str)]) -> Arc<KeyNames> {
        Arc::new(
            KeyNames::from_wire(list.iter().map(|&(key, n)| KeyName { key, name: n.into() }).collect())
                .unwrap(),
        )
    }

    fn content(app: &AppData) -> PrContent {
        build(app, Rect::new(0.0, 0.0, 800.0, 400.0), |_, _| 100.0).content.unwrap()
    }

    /// r.md #138: 名前はトラックの **最初の音源** (note 入力 + audio 出力) のものを使い、
    /// そのときだけ鍵盤を名前の分だけ広げる。
    #[test]
    fn key_names_come_from_the_first_instrument_and_widen_the_keyboard() {
        let mut app = app_with_chain();
        let c = content(&app);
        assert!(c.key_names.is_none());
        assert_eq!(c.kbd.w, KEYBOARD_W, "名前の無い音源は今のまま");

        // MIDI エフェクト (1) と 2 番目の音源 (3) の名前は使わない。
        app.cur.pipc.plugin_key_names.insert(1, names(&[(36, "fx")]));
        app.cur.pipc.plugin_key_names.insert(3, names(&[(36, "second")]));
        assert!(content(&app).key_names.is_none());

        app.cur.pipc.plugin_key_names.insert(2, names(&[(36, "Kick"), (38, "Snare")]));
        let c = content(&app);
        let k = c.key_names.as_ref().unwrap();
        assert_eq!(k.get(36), Some("Kick"));
        assert_eq!(k.get(37), None);
        assert_eq!(c.kbd.w, super::super::key_names::NAME_COLUMN_X + 100.0 + 6.0);
        assert_eq!(c.view.keyboard_w, c.kbd.w, "widget へ渡す幅と layout の幅が一致");
        assert_eq!(c.grid.x, c.kbd.x + c.kbd.w, "grid は広げた鍵盤の右から");
    }

    /// r.md #138: ピアノロールが鍵盤を出す音源が替わったときにだけ、plugin host へ名前の
    /// 取り直しを頼む (出したままの間は頼み直さない。開き直したらまた頼む)。
    #[test]
    fn showing_the_piano_roll_asks_the_host_to_refresh_key_names() {
        use common::protocol::PluginCommand;
        let mut app = app_with_chain();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        app.ipc.plugin_tx = Some(tx);
        // 2 本目のトラック (音源 5) にも MIDI クリップを置く。
        app.edit_song(|song| {
            let cid = song.alloc_content_id();
            song.clip_contents.insert(
                cid,
                common::model::ClipContent::Midi(common::model::MidiContent::default()),
            );
            song.tracks.push(crate::app::track_with(|t| {
                t.id = 2;
                let synth = PortConfig { has_note_input: true, has_audio_output: true, ..PortConfig::default() };
                t.devices = vec![device(5, synth)];
                t.clips = vec![common::model::Clip {
                    id: 20,
                    content_id: cid,
                    length_beats: 4.0,
                    ..common::model::Clip::default()
                }];
            }));
        });
        let mut asked = |app: &mut AppData| -> Vec<u64> {
            // 本番と同じ口 (Tick) から回す。
            app.on_tick(0, 0.0, false);
            std::iter::from_fn(|| rx.try_recv().ok())
                .filter_map(|cmd| match cmd {
                    PluginCommand::RefreshKeyNames { device } => Some(device.device_id),
                    _ => None,
                })
                .collect()
        };

        app.cur.view.look.panels.editor_open = false;
        assert!(asked(&mut app).is_empty(), "閉じている間は頼まない");
        app.show_editor_tab(common::model::EditorTab::Clip);
        assert_eq!(asked(&mut app), vec![2], "最初の音源の分を頼む");
        assert!(asked(&mut app).is_empty(), "出したままなら頼み直さない");
        app.cur.view.look.panels.editor_open = false;
        assert!(asked(&mut app).is_empty());
        app.show_editor_tab(common::model::EditorTab::Clip);
        assert_eq!(asked(&mut app), vec![2], "開き直したらまた頼む");

        app.set_clip_selection(vec![ClipKey { track_id: 2, clip_id: 20 }]);
        assert_eq!(asked(&mut app), vec![5], "別トラックのクリップを選んだらその音源の分を頼む");

        // 同じタブに Audio Editor が出ている間はピアノロールは見えていない。
        app.cur.peph.audio_editor_clip = Some(ClipKey { track_id: 2, clip_id: 20 });
        assert!(asked(&mut app).is_empty());
        app.cur.peph.audio_editor_clip = None;
        assert_eq!(asked(&mut app), vec![5], "ピアノロールに戻ったらまた頼む");
    }
}
