//! 字幕は 1 クリップに 1 つ (`common::model::TextContent`)。分割・結合・端の移動・コピーのどれをしても、1 つのクリップの中に
//! 別の字幕が入らず、クリップが見えている間ずっと、そのクリップの文が画面に出る。

use common::model::{Clip, ClipContent, ClipFade, Device, FadeEdge, PluginInstance, TextContent};
use daw_gui::app_types::ResizeClipEntry;
use daw_gui::app::{AppData, AppEvent};
use daw_gui::clipboard::{ClipboardEnvelope, ClipboardPayload};
use daw_gui::event_clipboard::ClipboardEvent;
use daw_gui::event_tabs::TabEvent;
use daw_gui::launcher_time::RowTimeline;
use daw_gui::state::inspector_view::ClipBandKind;
use daw_gui::state::{RenameSurface, RenameTarget};

use super::support::{app_with_clips, clip_key as key, join_range as join, select_range as select, split_clip as split};

/// 字幕トラックに `(開始拍, 長さ, 文)` のクリップを並べる (id は並びの順に 1 から)。
fn app_with(clips: &[(f64, f64, &str)]) -> AppData {
    let mut app = app_with_clips(clips.iter().map(|&(start, len, text)| {
        (start, len, ClipContent::Text(TextContent { text: text.into(), ..TextContent::default() }))
    }));
    app.edit_song(|song| {
        song.tracks[0].devices.push(Device::Plugin(PluginInstance::with_ports(
            common::plugin_db::SUBTITLE_ID.to_string(),
            common::plugin_format::PluginFormat::Builtin,
            common::port_config::PortConfig { has_video_input: true, has_video_output: true, ..Default::default() },
        )));
    });
    app
}

/// 開始拍の順のクリップ。
fn clips(app: &AppData) -> Vec<Clip> {
    let mut clips = app.cur.song_doc.song().tracks[0].clips.clone();
    clips.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
    clips
}

/// `(開始拍, 終わりの拍, 文)` の並び。
fn layout(app: &AppData) -> Vec<(f64, f64, String)> {
    let text = |c: &Clip| app.clip_text(key(c.id)).expect("字幕").text.clone();
    clips(app).iter().map(|c| (c.start_beat, c.start_beat + c.length_beats, text(c))).collect()
}

/// 拍 `beat` に画面へ出ている `(文, 不透明度)`。
fn shown(app: &AppData, beat: f64) -> Vec<(String, f32)> {
    app.shown_texts(&RowTimeline::preview(beat)).iter().map(|f| (f.text.to_string(), f.alpha)).collect()
}

/// インスペクタの字幕の帯から、クリップ `clip_id` のフェードの長さを書く。
fn set_fade(app: &mut AppData, clip_id: u32, edge: FadeEdge, beats: f64) {
    app.handle_event(AppEvent::SetClipFadeBeats { target: key(clip_id), kind: ClipBandKind::Text, edge, beats });
}

fn owned(rows: &[(f64, f64, &str)]) -> Vec<(f64, f64, String)> {
    rows.iter().map(|&(a, b, text)| (a, b, text.to_string())).collect()
}

/// 割った片の文を変えてから隣の片を伸ばしても、伸ばした所に出るのは自分の文 (分割の片が中身を共有していたときは、
/// 伸ばした所に隣の文が出て、インスペクタからは触れなかった)。左端を外へ伸ばした所にも出る。
#[test]
fn 分割した片は別々の字幕で_端を伸ばすと自分の文が出る() {
    let mut app = app_with(&[(2.0, 8.0, "A")]);
    split(&mut app, 1, 6.0);
    let right = clips(&app)[1].id;
    app.handle_event(AppEvent::SetClipTextContent { target: key(right), value: "B".into() });
    assert_eq!(layout(&app), owned(&[(2.0, 6.0, "A"), (6.0, 10.0, "B")]));

    select(&mut app, 6.0, 10.0);
    app.handle_event(AppEvent::DeleteTimeSelection);
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: key(1), start_beat: 0.0, len_beats: 9.0 }], stretch: false });
    assert_eq!(layout(&app), owned(&[(0.0, 9.0, "A")]));
    for beat in [0.5, 3.0, 8.5] {
        assert_eq!(shown(&app, beat), [("A".to_string(), 1.0)], "拍 {beat}");
    }
}

/// `J` は隣り合う **同じ字幕** だけをつなぐ (1 undo step)。違う文・間の空いた所は別々のままで、つなぐものが無ければ
/// 曲に触らずに理由を出す。範囲からはみ出す端は、ほかの種類の結合と同じく範囲の境界で割る。
#[test]
fn 結合は隣り合う同じ字幕だけをつなぐ() {
    let mut app = app_with(&[(0.0, 2.0, "A"), (2.0, 2.0, "A"), (4.0, 2.0, "B"), (8.0, 2.0, "A"), (10.0, 2.0, "A")]);
    set_fade(&mut app, 1, FadeEdge::In, 1.0);
    set_fade(&mut app, 1, FadeEdge::Out, 0.5);
    set_fade(&mut app, 2, FadeEdge::Out, 1.5);
    let steps = app.cur.song_doc.undo_depth();
    select(&mut app, 0.0, 12.0);
    join(&mut app);
    let joined = owned(&[(0.0, 4.0, "A"), (4.0, 6.0, "B"), (8.0, 12.0, "A")]);
    assert_eq!(layout(&app), joined, "{}", app.ui_ephemeral.status_message);
    assert_eq!(app.cur.song_doc.undo_depth(), steps + 1);
    let fade = clips(&app)[0].fade;
    assert_eq!((fade.in_beats, fade.out_beats), (1.0, 1.5), "fade は並びの両端のもの");

    join(&mut app);
    assert_eq!((layout(&app), app.cur.song_doc.undo_depth()), (joined, steps + 1), "つなぐものが無い");
    assert!(app.ui_ephemeral.status_message.contains("つなげる字幕がありません"), "{}", app.ui_ephemeral.status_message);

    let mut app = app_with(&[(0.0, 4.0, "A"), (4.0, 4.0, "A")]);
    select(&mut app, 2.0, 6.0);
    join(&mut app);
    assert_eq!(layout(&app), owned(&[(0.0, 2.0, "A"), (2.0, 6.0, "A"), (6.0, 8.0, "A")]));
}

/// 範囲で切ってコピーした字幕は、切り口で途切れない fade と、読み上げの続きの印をクリップボード越しに運ぶ。
#[test]
fn 範囲のコピーは_fade_と続きの印を運ぶ() {
    let mut app = app_with(&[(0.0, 8.0, "A")]);
    set_fade(&mut app, 1, FadeEdge::In, 4.0);
    select(&mut app, 1.0, 6.0);
    let (json, _) = app.copy_time_selection_clip().expect("コピー");
    let ClipboardPayload::Clips(copied) = ClipboardEnvelope::from_json(&json).expect("読める").payload else {
        panic!("clips")
    };
    let copied = &copied[0];
    let fade = ClipFade { in_beats: 4.0, in_lead_beats: 1.0, ..ClipFade::default() };
    assert_eq!((copied.length_beats, copied.fade, copied.continuation), (5.0, fade, true));
    let pasted = copied.to_clip(app.cur.song_doc.song(), 0.0, 7, true, &common::model::MediaRemap::default());
    assert_eq!((pasted.fade, pasted.continuation), (fade, true));
}

/// 字幕は中身に時間を持たないので、Shift を押して端を動かしても伸び縮みするものが無い = リンクは切れない。
#[test]
fn リンクした字幕は_shift_で端を動かしても切れない() {
    let mut app = app_with(&[(0.0, 2.0, "A"), (4.0, 2.0, "A")]);
    app.edit_song(|song| song.tracks[0].clips[1].content_id = song.tracks[0].clips[0].content_id);
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: key(1), start_beat: 0.0, len_beats: 3.0 }], stretch: true });
    app.handle_event(AppEvent::SetClipTextContent { target: key(2), value: "B".into() });
    assert_eq!(layout(&app), owned(&[(0.0, 3.0, "B"), (4.0, 6.0, "B")]));
}

/// 端に付いた fade は端と一緒に動く。fade の途中で割った片は続きから始まり、端を元へ戻せば元どおり 0 から始まる。
#[test]
fn 端の_fade_は端と一緒に動き_割った片を戻すと元に戻る() {
    let alpha = |app: &AppData, beat: f64| shown(app, beat).first().map_or(0.0, |(_, a)| *a);
    let mut app = app_with(&[(4.0, 8.0, "A")]);
    set_fade(&mut app, 1, FadeEdge::In, 4.0);
    let whole = [4.5, 6.0, 7.5, 8.0].map(|beat| alpha(&app, beat));
    split(&mut app, 1, 6.0);
    let right = clips(&app)[1].id;
    assert_eq!([6.0, 7.5].map(|beat| alpha(&app, beat)), whole[1..3], "割っても見え方は同じ");

    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: key(right), start_beat: 4.0, len_beats: 8.0 }], stretch: false });
    assert_eq!(layout(&app), owned(&[(4.0, 12.0, "A")]));
    assert_eq!([4.5, 6.0, 7.5, 8.0].map(|beat| alpha(&app, beat)), whole);
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: key(right), start_beat: 2.0, len_beats: 10.0 }], stretch: false });
    assert_eq!([2.5, 4.0, 5.5, 6.0].map(|beat| alpha(&app, beat)), whole, "外へ動かした端に付いてくる");
    app.handle_event(AppEvent::ResizeClips { clips: vec![ResizeClipEntry { key: key(right), start_beat: 3.0, len_beats: 9.0 }], stretch: false });
    assert_eq!([3.5, 5.0, 6.5, 7.0].map(|beat| alpha(&app, beat)), whole, "内へ動かしても長さを保つ");
}

/// 範囲で頭を切り取った字幕の残りは続きの片 (貼った頭の片が読むので、同じ文を 2 回読み上げない)。消しただけなら残りが
/// 新しい頭から読む。時間ごと切り取る / 消すのも同じ。
#[test]
fn 頭を切り取った残りは読み直さず_消した残りは読む() {
    for (event, left, reads) in [
        (AppEvent::Clipboard(ClipboardEvent::CutTimeSelection), (4.0, 8.0), false),
        (AppEvent::DeleteTimeSelection, (4.0, 8.0), true),
        (AppEvent::CutTime, (0.0, 4.0), false),
        (AppEvent::DeleteTime, (0.0, 4.0), true),
    ] {
        let mut app = app_with(&[(0.0, 8.0, "A")]);
        let content_id = clips(&app)[0].content_id;
        select(&mut app, 0.0, 4.0);
        app.handle_event(event);
        assert_eq!(layout(&app), owned(&[(left.0, left.1, "A")]));
        assert_eq!(app.clip_text_reads(key(clips(&app)[0].id)), Some(reads));
        assert_eq!(clips(&app)[0].content_id, content_id, "リンクは切れない");
    }
}

/// 前後に空白のある字幕の改名を、打ち変えずに確定しても本文は変わらない (名前と違って空白も中身)。
#[test]
fn 字幕の改名は前後の空白を落とさない() {
    let mut app = app_with(&[(0.0, 2.0, " A ")]);
    let target = RenameTarget::Clip(key(1));
    app.cur.song_doc.mark_saved();
    app.handle_event(AppEvent::BeginRename { target, surface: RenameSurface::Header });
    app.handle_event(AppEvent::CommitRename(target));
    assert_eq!((layout(&app), app.cur.song_doc.is_dirty()), (owned(&[(0.0, 2.0, " A ")]), false));
}

/// フォントピッカーで辿っている書体は画面だけの仮の値で、選んでいる字幕全部 (と、中身を共有していて一緒に変わる字幕) に出る。
/// 閉じても、別のタブへ移っても、曲は変わらず未保存の印も付かない。曲を書き換えるのは確定の 1 回だけ。
#[test]
fn フォントは辿る間は画面だけに出て_確定で選んだ字幕全部が変わる() {
    fn fonts(app: &AppData) -> [String; 4] {
        [0.5, 2.5, 4.5, 6.5].map(|beat| app.shown_texts(&RowTimeline::preview(beat))[0].font_family.to_string())
    }
    let mut app = app_with(&[(0.0, 2.0, "A"), (2.0, 2.0, "B"), (4.0, 2.0, "C")]);
    app.edit_song(|song| {
        let clips = &mut song.tracks[0].clips;
        clips.push(Clip { id: 4, start_beat: 6.0, ..clips[0].clone() });
    });
    app.handle_event(AppEvent::FontFamiliesLoaded(vec!["Arial".into()]));
    select(&mut app, 2.0, 4.0);
    app.handle_event(AppEvent::OpenFontPicker);
    app.handle_event(AppEvent::CommitFontFromPicker("Old".into()));
    app.cur.song_doc.mark_saved();
    let steps = app.cur.song_doc.undo_depth();
    let before = fonts(&app);
    assert_eq!(before, ["", "Old", "", ""]);

    select(&mut app, 0.0, 4.0);
    let tab = app.pk();
    for leave in [vec![AppEvent::CloseFontPicker], vec![AppEvent::Tab(TabEvent::New), AppEvent::Tab(TabEvent::Switch(tab))]] {
        app.handle_event(AppEvent::OpenFontPicker);
        assert_eq!(fonts(&app), before, "開いただけでは変わらない");
        app.handle_event(AppEvent::MoveFontPickerCursor(1));
        assert_eq!(fonts(&app), ["Arial", "Arial", "", "Arial"]);
        // 検索しても、強調している行 (Enter で確定する行) と絵の書体は揃う。
        app.handle_event(AppEvent::SetFontPickerQuery("zzz".into()));
        assert_eq!(fonts(&app), before, "当たるものが無い");
        app.handle_event(AppEvent::SetFontPickerQuery("ari".into()));
        assert_eq!(fonts(&app), ["Arial", "Arial", "", "Arial"]);
        app.handle_event(AppEvent::SetFontPickerQuery(String::new()));
        assert_eq!(fonts(&app), before, "検索を空に戻すと、開いたときと同じ");
        app.handle_event(AppEvent::MoveFontPickerCursor(1));
        leave.into_iter().for_each(|event| app.handle_event(event));
        assert!(app.cur.peph.font_picker.is_none());
        assert_eq!(fonts(&app), before);
    }
    assert_eq!((app.cur.song_doc.undo_depth(), app.cur.song_doc.is_dirty()), (steps, false));

    app.handle_event(AppEvent::OpenFontPicker);
    app.handle_event(AppEvent::CommitFontFromPicker("Arial".into()));
    assert_eq!(fonts(&app), ["Arial", "Arial", "", "Arial"]);
    assert_eq!(app.cur.song_doc.undo_depth(), steps + 1);
}
