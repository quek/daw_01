//! Mixer の格子のセルの見え方 (`docs/plan_session_view_parity.md` §8 の 2・3): 高さ 1 行のセルいっぱいに中身を薄く描き、
//! 上に名前、予約の間は残り拍を重ねる。明暗両テーマの実描画で、中身が見えることと、名前・残り拍が中身に沈まないことを見る。
//! 描画結果は `target/theme_shots/mixer_launcher_*_face_*.png`。

use std::sync::Arc;

use common::audio_bridge::{LAUNCHER_STATE_PLAYING, LAUNCHER_STATE_STOPPED, LauncherRowSnapshot};
use common::model::{
    AudioContent, AudioEvent, Clip, ClipContent, ImageContent, ImageEvent, ImageSource, ImageSourcePath, LaunchSettings, MidiContent, Note, Scene as SongScene, SessionClip, Song, Track,
};
use daw_gui::app::AppData;
use daw_gui::audio_source_cache::AudioSourceBuffer;
use daw_gui::view::mixer_launcher::{CELL_H, DEFAULT_ROWS};
use daw_ui_renderer::{OffscreenRenderer, TextureHandle};

use crate::gpu;
use crate::mixer_launcher_visual::{HEAD_H, STRIP_WIDTH, build_app_with_audio, build_app_with_lanes, px, render, strip_tops};

const SR: u32 = 48_000;
const BRIGHT: [f32; 3] = [1.0, 0.9, 0.2];
const DARK: [f32; 3] = [0.02, 0.03, 0.2];
const MID: [f32; 3] = [0.35, 0.45, 0.55];
const COLUMNS: u32 = 4;

/// 列 = 中身の種類 (ノート / 波形 / ミュートしたノート / 絵)、行 = 塗り (明るい / 暗い / 中間)。
fn song(content: bool, names: bool) -> Song {
    let mut song = Song { bpm: 120.0, length_beats: 32.0, ..Song::default() };
    song.scenes = (1..=3).map(SongScene::new).collect();
    for column in 0..COLUMNS {
        let id = song.alloc_track_id();
        let mut track = Track { id, name: format!("T{id}"), ..Track::default() };
        for (scene_id, color) in (1..).zip([BRIGHT, DARK, MID]) {
            let body = match (content, column) {
                (false, _) => ClipContent::Midi(MidiContent::default()),
                (true, 1) => {
                    let ev = AudioEvent { id: 1, source_id: 1, event_length_beats: 16.0, source_end_frames: u64::from(SR) * 8, ..AudioEvent::default() };
                    ClipContent::Audio(AudioContent { events: vec![ev], next_event_id: 2 })
                }
                (true, 3) => {
                    let ev = ImageEvent { source_id: 1, event_length_beats: 16.0, ..ImageEvent::default() };
                    ClipContent::Image(ImageContent { events: vec![ev] })
                }
                (true, _) => {
                    let note = |n: u32| Note { id: n + 1, start_beat: f64::from(n), duration_beats: 0.8, pitch: 48 + (n * 7 % 24) as u8, velocity: 100, ..Note::default() };
                    ClipContent::Midi(MidiContent { notes: (0..16).map(note).collect(), next_note_id: 17, ..MidiContent::default() })
                }
            };
            let name = if names { format!("Verse {scene_id}") } else { String::new() };
            let content_id = song.alloc_content(body, name);
            let clip = Clip { id: track.alloc_clip_id(), length_beats: 16.0, content_id, color: Some(color), muted: column == 2, ..Clip::default() };
            track.session_clips.push(SessionClip { scene_id, clip, launch: LaunchSettings::default() });
        }
        song.tracks.push(track);
    }
    let format = "Png".into();
    song.media.image_sources.insert(1, ImageSource { path: ImageSourcePath::Absolute("x.png".into()), name: "x".into(), width: 16, height: 9, format });
    song
}

fn app(theme: &str, song: Song, picture: TextureHandle) -> AppData {
    let (mut app, rx) = build_app_with_audio(theme);
    std::mem::forget(rx);
    app.cur.song_doc.replace_song(song);
    #[allow(clippy::cast_precision_loss)]
    let wave = (0..SR * 8).map(|i| (i as f32 * 0.03).sin() * (i as f32 * 0.000_1).sin()).collect();
    let source = AudioSourceBuffer { origin: "x".into(), sample_rate: SR, channels: 1, frames: u64::from(SR) * 8, samples: vec![wave], lod: daw_ui_core::WaveformLod::default() };
    app.cur.media.audio_source_cache.insert(1, Arc::new(source));
    app.cur.peph.image_texture_cache.insert(1, picture);
    app.cur.view.look.mixer_launcher_open = true;
    app
}

/// 描いた画素と、格子の左上。
struct Shot {
    rgba: Vec<u8>,
    left: f32,
    top: f32,
}

impl Shot {
    fn take(renderer: &mut OffscreenRenderer, app: &AppData, name: &str) -> Self {
        let (scene, rgba) = render(renderer, app, name);
        let strip = strip_tops(&scene)[0];
        #[allow(clippy::cast_precision_loss)]
        let grid_h = DEFAULT_ROWS as f32 * CELL_H;
        Self { rgba, left: strip.0, top: strip.1 - HEAD_H - grid_h }
    }

    /// セル (`column`, `row`) の、記号の右から枠の手前まで (`from..to` px) の画素。
    #[allow(clippy::cast_precision_loss)]
    fn body(&self, column: usize, row: usize, from: usize, to: usize) -> Vec<[u8; 3]> {
        let (x, y) = (self.left + column as f32 * STRIP_WIDTH, self.top + row as f32 * CELL_H);
        let rows = 4..CELL_H as usize - 4;
        rows.flat_map(|dy| (from..to).map(move |dx| (dx, dy))).map(|(dx, dy)| px(&self.rgba, x + dx as f32, y + dy as f32)).collect()
    }
}

/// WCAG のコントラスト比。
fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
    let lum = |c: [u8; 3]| {
        let lin = c.map(|v| {
            let v = f32::from(v) / 255.0;
            if v <= 0.040_45 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        });
        0.2126 * lin[0] + 0.7152 * lin[1] + 0.0722 * lin[2]
    };
    let (a, b) = (lum(a) + 0.05, lum(b) + 0.05);
    a.max(b) / a.min(b)
}

fn apart(a: [u8; 3], b: [u8; 3]) -> u8 {
    (0..3).map(|i| a[i].abs_diff(b[i])).max().unwrap_or(0)
}

/// `with` で書かれた文字の芯 (縁のぼけを除く = 文字の色そのもの) の、`without` の同じ画素とのコントラストの一番低い値。
fn weakest_text(with: &[[u8; 3]], without: &[[u8; 3]]) -> f32 {
    let (ink, bg) = with.iter().zip(without).max_by_key(|(a, b)| apart(**a, **b)).expect("画素");
    assert!(apart(*ink, *bg) > 40, "文字が見つからない ({ink:?} / {bg:?})");
    let core = with.iter().zip(without).filter(|(a, b)| apart(**a, *ink) < 24 && apart(**a, **b) > 24);
    core.map(|(a, b)| contrast(*a, *b)).fold(f32::INFINITY, f32::min)
}

#[test]
fn セルいっぱいに中身が薄く見え_名前と残り拍は沈まない() {
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    // 明るい色と暗い色の市松模様 (どちらかに寄せた文字は必ず片方で沈む)。
    let picture = renderer.create_texture(16, 9);
    let checker = |i: u32| if (i % 16 / 2 + i / 16 / 2).is_multiple_of(2) { [250, 240, 230, 255] } else { [20, 10, 30, 255] };
    renderer.upload_texture_rgba(picture, &(0..16 * 9).flat_map(checker).collect::<Vec<u8>>());
    let mut bad = Vec::new();
    for theme in ["dark", "light"] {
        let mut shot = |app: &AppData, what: &str| Shot::take(&mut renderer, app, &format!("{theme}_face_{what}"));
        let full = shot(&app(theme, song(true, true), picture), "full");
        let unnamed = shot(&app(theme, song(true, false), picture), "unnamed");
        let blank = shot(&app(theme, song(false, false), picture), "blank");
        // 予約: 1 列目は次のセル (残り 2.3 拍)、2 列目は止める予約 (鳴っているセルに出る)。
        let mut waiting = app(theme, song(true, true), picture);
        waiting.cur.launcher.running = [(1u64, 1, 2), (2, 1, u32::MAX)]
            .map(|(track, playing_clip_id, queued_clip_id)| {
                let row = LauncherRowSnapshot { state: LAUNCHER_STATE_PLAYING, playing_clip_id, queued_clip_id, queued_at_beat: 4.0, progress: 0.1, launch_beat: 0.0 };
                (track << 32, row)
            })
            .into();
        waiting.cur.transport.playhead_beat = Some(1.7);
        let waiting = shot(&waiting, "waiting");

        for (column, row) in (0..COLUMNS as usize).flat_map(|c| (0..3).map(move |r| (c, r))) {
            let at = format!("[{theme}] 列 {column} 行 {row}");
            let body = |s: &Shot| s.body(column, row, 20, 76);
            let seen = body(&unnamed).iter().zip(&body(&blank)).filter(|(a, b)| apart(**a, **b) >= 8).count();
            // 絵のセルの名前には地が敷かれるので、文字のすぐ隣の画素 (= 地) と比べる。
            let weakest = weakest_text(&body(&full), &body(if column == 3 { &blank } else { &unnamed }));
            println!("{at}: 中身 {seen} 画素、名前 {weakest:.1}");
            // 斜線の入るミュートのセルは、沈んで見えるのが目的。
            if seen <= 20 || weakest < if column == 2 { 2.5 } else { 4.0 } {
                bad.push(format!("{at}: 中身 {seen} 画素、名前のコントラスト {weakest:.1}"));
            }
        }
        let digits = |s: &Shot| s.body(0, 1, 50, 76);
        assert!(digits(&waiting).iter().zip(&digits(&full)).any(|(a, b)| apart(*a, *b) > 80), "[{theme}] 残り拍が出ない");
    }
    assert!(bad.is_empty(), "{bad:#?}");
}

/// 切り取られて消えていない文字か (帯の、スクロールで隠れた行の文字も同じ高さに積まれる)。
fn shown(g: &daw_ui_renderer::GlyphArea) -> bool {
    g.clip_rect.is_none_or(|c| c.w > 0.0 && c.h > 0.0)
}

/// レーンの列は 48px しか無く、名前と残り拍は両方入らない。
#[test]
fn 細い列では予約の間だけ名前を省いて残り拍を出す() {
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    for theme in ["dark", "light"] {
        let mut app = build_app_with_lanes(theme);
        let mut texts = |app: &AppData, what: &str| {
            let (scene, _) = render(&mut renderer, app, &format!("{theme}_face_{what}"));
            let grid_top = strip_tops(&scene)[0].1 - HEAD_H - DEFAULT_ROWS as f32 * CELL_H;
            let in_row = scene.iter_glyphs().filter(|g| (grid_top..grid_top + CELL_H).contains(&g.top) && shown(g));
            in_row.map(|g| g.text.to_string()).collect::<Vec<_>>()
        };
        let idle = texts(&app, "lane");
        assert!(idle.iter().any(|t| t.ends_with("Ramp")), "[{theme}] 名前が無い: {idle:?}");
        let row = LauncherRowSnapshot { state: LAUNCHER_STATE_STOPPED, playing_clip_id: 0, queued_clip_id: 1, queued_at_beat: 4.0, progress: 0.0, launch_beat: 0.0 };
        app.cur.launcher.running = vec![((2 << 32) | 1, row)];
        app.cur.transport.playhead_beat = Some(1.7);
        let waiting = texts(&app, "lane_waiting");
        assert!(waiting.iter().any(|t| t == "2.3"), "[{theme}] 残り拍が無い: {waiting:?}");
        assert!(!waiting.iter().any(|t| t.ends_with("Ramp")), "[{theme}] 名前が残っている: {waiting:?}");
    }
}

/// 値が上限に張り付いたレーンのセルでも、曲線が枠に溶けずに見える。
#[test]
fn 上限の値が続くレーンのセルにも曲線が見える() {
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    for theme in ["dark", "light"] {
        let shot = |renderer: &mut OffscreenRenderer, value: f64| {
            let mut app = build_app_with_lanes(theme);
            app.edit_song(|song| {
                song.track_by_id_mut(2).unwrap().automation_lanes[0].color = Some(MID);
                let ClipContent::Automation(a) = song.clip_contents.get_mut(&3).unwrap() else { unreachable!() };
                a.points.iter_mut().for_each(|p| p.value = value);
            });
            render(renderer, &app, &format!("{theme}_face_flat")).1
        };
        // 真ん中の値の絵と比べて、上端の行に線があるか。
        let (top, middle) = (shot(&mut renderer, 2.0), shot(&mut renderer, 1.0));
        let app = build_app_with_lanes(theme);
        let strip = strip_tops(&render(&mut renderer, &app, &format!("{theme}_face_flat")).0)[1];
        #[allow(clippy::cast_precision_loss)]
        let (x, y) = (strip.0 + STRIP_WIDTH + 30.0, strip.1 - HEAD_H - DEFAULT_ROWS as f32 * CELL_H);
        let line = (3..6).map(|dy| apart(px(&top, x, y + dy as f32), px(&middle, x, y + dy as f32))).max().unwrap();
        assert!(line >= 8, "[{theme}] 線が見えない ({line})");
    }
}

/// 選択中で鳴っているセルを止める予約の残り拍は、選択と走行の枠に隠れない (選んでいないときと同じ絵が出る)。
#[test]
fn 残り拍の数字は選択と走行の枠に隠れない() {
    use daw_gui::event_launcher::{LauncherEvent, LauncherPane, LauncherRow};
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    let mut app = build_app_with_audio("dark").0;
    app.cur.view.look.mixer_launcher_open = true;
    let row = LauncherRowSnapshot { state: LAUNCHER_STATE_PLAYING, playing_clip_id: 1, queued_clip_id: u32::MAX, queued_at_beat: 4.0, progress: 0.1, launch_beat: 0.0 };
    app.cur.launcher.running = vec![(2 << 32, row)];
    app.cur.transport.playhead_beat = Some(1.7);
    let mut digits = |app: &AppData, name: &str| {
        let (scene, rgba) = render(&mut renderer, app, name);
        let top = strip_tops(&scene)[1].1 - HEAD_H - DEFAULT_ROWS as f32 * CELL_H;
        let chip = scene.iter_glyphs().find(|g| &*g.text == "2.3" && (top..top + CELL_H).contains(&g.top) && shown(g)).expect("残り拍").clip_rect.expect("札");
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let (w, h) = (chip.w as usize - 3, chip.h as usize - 3);
        (0..w * h).map(|k| px(&rgba, chip.x + 1.5 + (k % w) as f32, chip.y + 1.5 + (k / w) as f32)).collect::<Vec<_>>()
    };
    let plain = digits(&app, "dark_face_rim_plain");
    let modifier = daw_gui::widgets::select_modifier::SelectModifier::Single;
    app.handle_event(daw_gui::app::AppEvent::Launcher(LauncherEvent::SelectSlot { row: LauncherRow::Track(2), scene_index: 0, modifier, pane: LauncherPane::Mixer }));
    assert_eq!(digits(&app, "dark_face_rim"), plain);
}

/// ノート番号 0 の音だけのセルも空に見えない。鳴らないノートは、鳴るノートより薄い。
#[test]
fn 一番低い音も見え_ミュートしたノートは薄い() {
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    let mut strength = |muted: bool| {
        let mut app = build_app_with_audio("dark").0;
        app.cur.view.look.mixer_launcher_open = true;
        let blank = Shot::take(&mut renderer, &app, "dark_face_low_blank").body(1, 0, 20, 76);
        app.edit_song(|song| {
            let ClipContent::Midi(m) = song.clip_contents.get_mut(&1).unwrap() else { unreachable!() };
            m.notes = vec![Note { id: 1, start_beat: 0.0, duration_beats: 4.0, pitch: 0, velocity: 127, muted, ..Note::default() }];
        });
        let with = Shot::take(&mut renderer, &app, "dark_face_low").body(1, 0, 20, 76);
        with.iter().zip(&blank).map(|(a, b)| apart(*a, *b)).max().unwrap()
    };
    let (heard, muted) = (strength(false), strength(true));
    assert!(heard >= 40, "ノートが見えない ({heard})");
    assert!((8..heard / 2 + 8).contains(&muted), "ミュートしたノートの濃さ {muted} (鳴るノート {heard})");
}

/// 絵のセルの名前の地は、選択・走行の枠と再生位置の線を隠さない (先に敷く)。
#[test]
fn 絵のセルの名前の地は枠より下() {
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    let picture = renderer.create_texture(16, 9);
    let mut app = app("dark", song(true, true), picture);
    let id = app.cur.song_doc.song().tracks[3].id;
    let clip = app.cur.song_doc.song().tracks[3].session_clips[0].clip.id;
    let row = LauncherRowSnapshot { state: LAUNCHER_STATE_PLAYING, playing_clip_id: clip, queued_clip_id: 0, queued_at_beat: 0.0, progress: 0.4, launch_beat: 0.0 };
    app.cur.launcher.running = vec![(u64::from(id) << 32, row)];
    let modifier = daw_gui::widgets::select_modifier::SelectModifier::Single;
    let (row, pane) = (daw_gui::event_launcher::LauncherRow::Track(id), daw_gui::event_launcher::LauncherPane::Mixer);
    app.handle_event(daw_gui::app::AppEvent::Launcher(daw_gui::event_launcher::LauncherEvent::SelectSlot { row, scene_index: 0, modifier, pane }));
    let (scene, _) = render(&mut renderer, &app, "dark_face_plate");
    let strip = strip_tops(&scene)[3];
    let top = strip.1 - HEAD_H - DEFAULT_ROWS as f32 * CELL_H;
    let rects: Vec<_> = scene.iter_rects().filter(|r| r.rect.x >= strip.0 && r.rect.x < strip.0 + STRIP_WIDTH && r.rect.y >= top && r.rect.y + r.rect.h <= top + CELL_H).collect();
    let plate = rects.iter().rposition(|r| (r.fill.a - 0.85).abs() < 0.001).expect("名前の地");
    let rings: Vec<usize> = (0..rects.len()).filter(|&i| rects[i].fill.a == 0.0 && rects[i].border_width >= 2.0).collect();
    assert!(rings.len() >= 2 && rings.iter().all(|&i| i > plate), "地 {plate} / 枠 {rings:?}");
}

/// 録音中のセルの 3 つの状態が、帯と Mixer で同じ絵になる: 録音中は赤い地と小節数、始まり待ちは赤い枠だけ、終わり待ちは点滅。
#[test]
fn 録音中のセルは帯と_mixer_で同じに見える() {
    use common::cell_take::{CellTakeMark, CellTakeProgress};
    use common::protocol::AudioEvent;
    use daw_gui::app::AppEvent;
    use daw_gui::event_launcher::{LauncherEvent, LauncherRow};
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    for theme in ["dark", "light"] {
        let (mut app, _rx) = build_app_with_audio(theme);
        app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
        app.cur.view.look.mixer_launcher_open = true;
        let project = app.pk();
        for track in [1, 2] {
            app.handle_event(AppEvent::ToggleTrackArmed(track));
        }
        app.handle_event(AppEvent::Tick { project, samples: 0, beat: 0.0, preroll: 0, playing: true, recording_live: false });
        // トラック 1 = 録音中 (後で終わり待ち)、2 = 始まり待ち。
        for (track, scene_index) in [(1, 0), (2, 1)] {
            app.handle_event(AppEvent::Launcher(LauncherEvent::PressSlot { row: LauncherRow::Track(track), scene_index, immediate: false }));
        }
        // 120 BPM で 3 拍前に始まった (1 小節目の途中)。
        let heard_ns = common::mono_time::now_ns() - 1_500_000_000;
        let take_id = app.cur.recording.cell_takes.iter().next().expect("録音がある").id;
        let progress = Box::new(CellTakeProgress { take_id, from: 0, marks: vec![CellTakeMark { beat: 0.0, frame: 0, heard_ns }], peaks: vec![] });
        app.handle_event(AppEvent::Audio(AudioEvent::CellTakeProgress { project, progress }));
        let red = app.theme.core.meter_red;
        let mut faces = |app: &AppData, name: &str| {
            let (scene, _) = render(&mut renderer, app, &format!("{theme}_face_take_{name}"));
            let cell = |w: f32, h: f32| w > 30.0 && h > 10.0;
            let filled = scene.iter_rects().filter(|r| cell(r.rect.w, r.rect.h) && r.fill == red).count();
            let framed = scene.iter_rects().filter(|r| cell(r.rect.w, r.rect.h) && r.border_width > 0.0 && r.border.r > r.border.g + 0.2 && r.border.r > r.border.b + 0.2);
            let bars = scene.iter_glyphs().filter(|g| shown(g) && &*g.text == "1" && g.font_size == 9.0).count();
            (filled, framed.count(), bars)
        };
        // どれも帯と Mixer に 1 つずつ: (赤い地, 始まり待ちの枠, 小節数)。
        for (finishing, beat, want) in [(false, 0.75, (2, 2, 2)), (false, 0.25, (2, 2, 2)), (true, 0.75, (2, 2, 2)), (true, 0.25, (0, 2, 2))] {
            app.cur.recording.cell_takes.get_mut(take_id).expect("録音がある").finishing = finishing;
            app.cur.transport.playhead_beat = Some(beat);
            let got = faces(&app, &format!("{finishing}_{beat}"));
            assert_eq!(got, want, "[{theme}] 終わり待ち {finishing}, {beat} 拍");
        }
    }
}

/// 録っている最中の波形とノートが、帯と Mixer の赤いセルの中で左から伸びる。横幅いっぱいが今の小節の終わりなので、小節をまたぐと縮む。
/// カウントインの間は、始まり待ちのセルが拍で点滅し、残りの小節数が出る。
#[test]
fn 録音中のセルの中身は左から伸び_カウントイン中は残りの小節数が出る() {
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    ["dark", "light"].into_iter().for_each(|theme| check_takes_in_progress(&mut renderer, theme));
}

fn check_takes_in_progress(renderer: &mut OffscreenRenderer, theme: &str) {
    use common::cell_take::{CellTakeMark, CellTakeProgress};
    use common::model::{AudioSourcePath, TrackInput};
    use common::protocol::AudioEvent;
    use daw_gui::app::AppEvent;
    use daw_gui::event_launcher::{LauncherEvent, LauncherRow};
    use daw_gui::state::cell_take::TakeAudio;
    let (mut app, _rx) = build_app_with_audio(theme);
    app.cur.view.look.launcher_layout = common::model::LauncherLayout::Both;
    app.cur.view.look.mixer_launcher_open = true;
    let project = app.pk();
    for track in [1, 2] {
        app.handle_event(AppEvent::ToggleTrackArmed(track));
    }
    app.handle_event(AppEvent::Tick { project, samples: 0, beat: 0.0, preroll: 0, playing: true, recording_live: false });
    for (track, scene_index) in [(1, 0), (2, 1)] {
        app.handle_event(AppEvent::Launcher(LauncherEvent::PressSlot { row: LauncherRow::Track(track), scene_index, immediate: false }));
    }

    // カウントインの 2 小節の 1 小節目: 残り 7.75 拍 (明るい側) と 7.25 拍 (暗い側)。プレイヘッドは止まっている。
    app.cur.recording.count_in_bars = 2;
    let frames_per_beat = u64::from(app.ipc.sample_rate) / 2;
    let mut waiting = |app: &AppData| {
        let (scene, _) = render(renderer, app, &format!("{theme}_face_take_count_in"));
        let frames = scene.iter_rects().filter(|r| r.rect.w > 30.0 && r.rect.h > 10.0 && r.border_width > 0.0 && r.border.r > r.border.g + 0.2 && r.border.r > r.border.b + 0.2);
        let alphas: Vec<f32> = frames.map(|r| r.border.a).collect();
        (alphas, scene.iter_glyphs().filter(|g| shown(g) && &*g.text == "2" && g.font_size == 9.0).count())
    };
    for (left, alpha) in [(31, 1.0), (29, 0.35)] {
        app.cur.transport.preroll_remaining = frames_per_beat * left / 4;
        let (alphas, numbers) = waiting(&app);
        assert_eq!((alphas, numbers), (vec![alpha; 4], 4), "残り {left}/4 拍: 2 つの待ちが、帯と Mixer に 1 つずつ");
    }
    app.cur.transport.preroll_remaining = 0;

    // トラック 1 = オーディオ、2 = MIDI。120 BPM で `beats` 拍まで録れた。
    let ids: Vec<u64> = app.cur.recording.cell_takes.iter().map(|t| t.id).collect();
    let mut played = false;
    let mut shot = |beats: f64| {
        let now = common::mono_time::now_ns();
        let heard_ns = now - (beats * 0.5e9) as u64;
        for &take_id in &ids {
            let mark = |beat: u64| CellTakeMark { beat: beat as f64, frame: beat * 24_000, heard_ns: heard_ns + beat * 500_000_000 };
            let progress = Box::new(CellTakeProgress { take_id, from: 0, marks: (0..=beats as u64).map(mark).collect(), peaks: vec![] });
            app.handle_event(AppEvent::Audio(AudioEvent::CellTakeProgress { project, progress }));
        }
        let audio = app.cur.recording.cell_takes.get_mut(ids[0]).unwrap();
        audio.audio = Some(TakeAudio {
            source: 1,
            input: TrackInput::AudioMono { channel: 0 },
            file: "take.wav".into(),
            path: AudioSourcePath::Absolute("take.wav".into()),
            sample_rate: SR,
            pitch_semitones: 0.0,
            peaks: (0..(beats * 24_000.0 / 512.0) as usize).map(|k| 255 - (k * 9 % 200) as u8).collect(),
        });
        for (pitch, beat) in [(60, 0.0), (64, 1.0), (67, 2.0)].into_iter().filter(|_| !played) {
            let at = |b: f64| heard_ns + (b * 0.5e9) as u64;
            app.handle_event(AppEvent::MidiNoteOn { at_ns: at(beat), channel: 0, pitch, velocity: 100 });
            app.handle_event(AppEvent::MidiNoteOff { at_ns: at(beat + 0.5), channel: 0, pitch });
        }
        played = true;
        let (scene, _) = render(renderer, &app, &format!("{theme}_face_take_content_{beats}"));
        let red = app.theme.core.meter_red;
        let cells: Vec<_> = scene.iter_rects().filter(|r| r.rect.w > 30.0 && r.rect.h > 10.0 && r.fill == red).map(|r| r.rect).collect();
        assert_eq!(cells.len(), 4, "{beats} 拍: 赤いセル");
        // 中身の右端 (セルの幅に対する割合)。波形 = 1px の縦線、ノート = 高さがセルより低い矩形。
        cells.iter().map(|c| {
            let inside: Vec<_> = scene.iter_rects().filter(|r| r.rect.x >= c.x + 1.9 && r.rect.x + r.rect.w <= c.x + c.w && r.rect.y >= c.y && r.rect.y + r.rect.h <= c.y + c.h).collect();
            let wave = inside.iter().filter(|r| r.rect.w == 1.0 && r.fill.a > 0.0).map(|r| r.rect.x + 1.0);
            ((wave.fold(c.x, f32::max) - c.x) / c.w, inside.iter().filter(|r| r.rect.w > 1.0 && r.radius == [0.0; 4]).count())
        }).collect::<Vec<_>>()
    };
    let near = |got: f32, want: f32| (got - want).abs() < 0.06;
    let three = shot(3.0);
    let waves = |cells: &[(f32, usize)]| cells.iter().map(|c| c.0).filter(|w| *w > 0.0).collect::<Vec<_>>();
    assert!(waves(&three).len() == 2 && waves(&three).iter().all(|&w| near(w, 0.75)), "1 小節目の 3 拍: {three:?}");
    assert_eq!(three.iter().filter(|c| c.0 == 0.0 && c.1 >= 3).count(), 2, "ノートが 3 つ: {three:?}");
    let six = shot(6.0);
    assert!(waves(&six).len() == 2 && waves(&six).iter().all(|&w| near(w, 0.75)), "2 小節目の 2 拍 (全部で 6/8): {six:?}");
    let five = shot(5.0);
    assert!(waves(&five).iter().all(|&w| near(w, 0.625)), "小節をまたぐと縮む: {five:?}");
}

/// セルの波形は、割った片の頭を決めたのと同じ曲の基本のテンポで描く (曲のテンポのカーブで絵が伸び縮みしない)。
#[test]
fn 元の速さのセルの波形は_曲のテンポのカーブで変わらない() {
    use common::model::{AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint, AutomationTarget, ClipKey, StretchMode};
    let Some(mut renderer) = gpu::open(crate::mixer_launcher_visual::W, crate::mixer_launcher_visual::H) else { return };
    let picture = renderer.create_texture(16, 9);
    let mut shot = |curve: bool| {
        let mut app = app("dark", song(true, false), picture);
        app.edit_song(|song| {
            for content in song.clip_contents.values_mut() {
                if let ClipContent::Audio(a) = content {
                    a.events[0].stretch_mode = StretchMode::Raw;
                }
            }
            if curve {
                let points = [(1, 0.0, 120.0), (2, 4.0, 40.0)].map(|(id, time_beat, value)| AutomationPoint { id, time_beat, value, curve: AutomationCurve::Hold });
                let content_id = song.alloc_content(ClipContent::Automation(AutomationContent { points: points.to_vec(), next_point_id: 3 }), String::new());
                let clips = vec![AutomationClip { id: 1, length_beats: 64.0, content_id, ..AutomationClip::default() }];
                song.song_lanes.push(AutomationLane { id: 1, clips, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) });
            }
        });
        app.edit_song(|song| {
            let track_id = song.tracks[1].id;
            let keys: Vec<ClipKey> = song.tracks[1].session_clips.iter().map(|c| ClipKey { track_id, clip_id: c.clip.id }).collect();
            song.cut_clip_contents(&keys.into_iter().map(|key| (key, vec![6.0])).collect::<Vec<_>>());
        });
        let shot = Shot::take(&mut renderer, &app, if curve { "dark_face_raw_curve" } else { "dark_face_raw_flat" });
        (0..3).map(|row| shot.body(1, row, 20, 76)).collect::<Vec<_>>()
    };
    assert!(shot(true) == shot(false));
}
