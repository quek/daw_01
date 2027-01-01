//! r.md #87 クリップランチャー — GUI 配線 (束 D) の統合テスト。
//!
//! 1 テスト = 1 つのユーザーシナリオ。widget を出さずに `AppData::handle_event`
//! 経由で「撃つ / 止める / 戻す / 作る / 消す / 貼る / パッドで撃つ」を通す。

use std::sync::Arc;

use common::model::{Clip, ClipContent, LaunchMode, LaunchQuantize, RowPlayback, Track};
use common::protocol::{AudioCommand, CellPress, PluginCommand};
use tokio::sync::mpsc::{self, UnboundedReceiver};

use daw_gui::app::{AppData, AppEvent};
use daw_gui::dispatcher::{
    BackgroundDispatcher, JobDispatcher, NoopJobDispatcher, RecordingDispatcher,
};
use daw_gui::event_launcher::{
    LaunchEdit, LauncherCellKey, LauncherEvent, LauncherPane, LauncherRow,
};
use daw_gui::event_midi::MidiEvent;
use daw_gui::state::LauncherFocus;
use daw_gui::widgets::select_modifier::SelectModifier;

fn build_app() -> (AppData, UnboundedReceiver<AudioCommand>, UnboundedReceiver<PluginCommand>) {
    let (audio_tx, audio_rx) = mpsc::unbounded_channel();
    let (plugin_tx, plugin_rx) = mpsc::unbounded_channel();
    let event_dispatcher: Arc<dyn BackgroundDispatcher> = RecordingDispatcher::new();
    let job_dispatcher: Arc<dyn JobDispatcher> = Arc::new(NoopJobDispatcher);
    let app = AppData::new(
        audio_tx,
        plugin_tx,
        None,
        None,
        event_dispatcher,
        job_dispatcher,
        None,
        None,
        48_000,
    );
    (app, audio_rx, plugin_rx)
}

/// トラック `n` 本 (id = 1..=n) + 列 `scenes` 本の曲を作る (セルはまだ 1 つも無い)。
/// `AppData::new` は既定トラックを持つので **先に空にする** — 残したまま
/// id 1 の track を push すると id が重複し、`track_by_id` が別のトラックを引く。
fn seed(app: &mut AppData, tracks: u32, scenes: usize) {
    app.edit_song(|song| {
        song.tracks.clear();
        song.scenes.clear();
        for i in 0..tracks {
            song.tracks.push(Track { id: i + 1, next_clip_id: 1, ..Track::default() });
        }
        song.ids.next_track_id = tracks + 1;
        for _ in 0..scenes {
            song.push_scene();
        }
    });
}

/// 行 `track_id` の列 `scene_index` にセルを 1 つ置いて、その key を返す。
fn put_cell(app: &mut AppData, track_id: u32, scene_index: usize) -> LauncherCellKey {
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Track(track_id),
        scene_index,
    }));
    let scene_id = app.cur.song_doc.song().scenes[scene_index].id;
    app.cell_in_row_at_scene(LauncherRow::Track(track_id), scene_id)
        .expect("セルが作られている")
}

fn launcher_of(app: &AppData, track_id: u32) -> RowPlayback {
    app.cur.song_doc.song().track_by_id(track_id).expect("track").launcher
}

/// 行 `track_id` の表示順 `scene_index` に居るセル (無ければ `None`)。
fn cell_at(app: &AppData, track_id: u32, scene_index: usize) -> Option<LauncherCellKey> {
    let scene_id = app.cur.song_doc.song().scenes.get(scene_index)?.id;
    app.cell_in_row_at_scene(LauncherRow::Track(track_id), scene_id)
}

/// 素のドラッグ (= 移動) で `(from, 落とし先の列 index)` をまとめて動かす。
fn move_cells(
    app: &mut AppData,
    row: LauncherRow,
    moves: &[(LauncherCellKey, usize)],
    mode: daw_gui::event_launcher::LauncherDropMode,
) {
    let moves = moves
        .iter()
        .map(|(from, to)| daw_gui::event_launcher::LauncherCellMove {
            from: *from,
            to_row: row,
            to_scene_index: *to,
        })
        .collect();
    app.handle_event(AppEvent::Launcher(LauncherEvent::MoveCells { moves, mode }));
}

/// セルを撃つとその行だけがランチャー主導になり、「アレンジに戻す (全行)」で戻る。
#[test]
fn セルを撃つと行の主導権がランチャーへ移り全行戻すで戻る() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    let cell = put_cell(&mut app, 1, 0);

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));

    assert_eq!(
        launcher_of(&app, 1),
        RowPlayback::Launcher { clip_id: cell.clip_id() },
        "撃った行はそのセルを鳴らす状態になる"
    );
    assert_eq!(
        launcher_of(&app, 2),
        RowPlayback::Arranger,
        "撃っていない行はアレンジ主導のまま (主導権は行単位)"
    );

    app.handle_event(AppEvent::Launcher(LauncherEvent::AllToArranger));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Arranger);
}

/// シーンを撃つと **全行がランチャーへ移る**。その列にセルがある行は鳴り、
/// 無い行は停止する (計画書 Q11 「空セル = 停止」 + §0「シーンを撃つと主導権を奪う」/
/// Bitwig: "triggering a scene shifts all tracks to Launcher control")。
///
/// アレンジ主導のまま残すと、シーンを撃った直後にアレンジの音とセルの音が混ざる。
#[test]
fn シーン発火は全行をランチャーへ移し空セルの行は停止する() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 3, 2);
    let t1_s0 = put_cell(&mut app, 1, 0);
    let t1_s1 = put_cell(&mut app, 1, 1);
    let t2_s0 = put_cell(&mut app, 2, 0);
    // トラック 3 にはセルを置かない (= アレンジ主導のまま)。

    // 列 0 を撃つ → t1 / t2 が鳴る。
    let scene0 = app.cur.song_doc.song().scenes[0].id;
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchScene {
        scene_id: scene0,
        pressed: true,
        immediate: false,
    }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: t1_s0.clip_id() });
    assert_eq!(launcher_of(&app, 2), RowPlayback::Launcher { clip_id: t2_s0.clip_id() });
    assert_eq!(
        launcher_of(&app, 3),
        RowPlayback::LauncherStopped,
        "セルを持たない行もランチャーへ移って停止する (アレンジの音が残らない)"
    );

    // 列 1 を撃つ → t1 は次のセルへ、t2 は空セルなので停止、t3 は据え置き。
    let scene1 = app.cur.song_doc.song().scenes[1].id;
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchScene {
        scene_id: scene1,
        pressed: true,
        immediate: false,
    }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: t1_s1.clip_id() });
    assert_eq!(
        launcher_of(&app, 2),
        RowPlayback::LauncherStopped,
        "空セルの列を撃たれた行は停止 (アレンジへは戻さない)"
    );
    assert_eq!(
        launcher_of(&app, 3),
        RowPlayback::LauncherStopped,
        "2 度目のシーン発火でも停止のまま (アレンジへは戻さない)"
    );
}

/// 空きプレースホルダ列にセルを置くと、そこまでの列が実体化する。
/// **開いただけでは列が増えない**という規約 (r.md #9) の裏返しで、
/// 「置いた瞬間に実体化」がここで初めて起きる。
#[test]
fn プレースホルダ列にセルを置くと列が実体化する() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 0);
    assert!(app.cur.song_doc.song().scenes.is_empty(), "最初は列ゼロ");

    // 表示上の 3 列目 (index 2) に置く。
    let cell = put_cell(&mut app, 1, 2);

    assert_eq!(app.cur.song_doc.song().scenes.len(), 3, "途中の列もまとめて実体化する");
    let scene2 = app.cur.song_doc.song().scenes[2].id;
    assert_eq!(app.scene_of_cell(cell), Some(scene2), "置いたセルは 3 列目に乗る");
}

/// `Delete` キー (`delete_current_surface`) はセルだけを消し、同じトラックの
/// アレンジのクリップは残す。セルとクリップは同じ `ClipKey` 空間を共有するので、
/// 「どちらの入れ物に居るか」で行き先が決まる。
#[test]
fn セルの削除はアレンジのクリップを巻き込まない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    // アレンジ側にクリップを 1 本置く。
    app.edit_song(|song| {
        let content = song.alloc_content(ClipContent::default(), String::new());
        let track = &mut song.tracks[0];
        let id = track.alloc_clip_id();
        track.clips.push(Clip { id, start_beat: 0.0, length_beats: 4.0, content_id: content, ..Clip::default() });
    });
    let cell = put_cell(&mut app, 1, 0);
    let arrangement_clip_id = app.cur.song_doc.song().tracks[0].clips[0].id;

    // セルを選んで削除 (`create_launcher_cell` が選択済みだが明示する)。
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell,
        modifier: daw_gui::widgets::select_modifier::SelectModifier::Single,
        pane: LauncherPane::Band,
    }));
    app.delete_current_surface(false);

    let track = &app.cur.song_doc.song().tracks[0];
    assert!(track.session_clips.is_empty(), "セルは消える");
    assert_eq!(track.clips.len(), 1, "アレンジのクリップは残る");
    assert_eq!(track.clips[0].id, arrangement_clip_id);
}

/// セルを copy して別の行へ paste すると、同一プロジェクトなので **content を共有** する
/// (= 片方を編集すると両方に効くリンクセル)。
#[test]
fn セルをコピーして別の行に貼るとリンクになる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    let src = put_cell(&mut app, 1, 0);
    let src_content = app.cur.song_doc.song().tracks[0].session_clips[0].clip.content_id;

    let (json, count) = app.copy_launcher_cells_clip().expect("セルを選択済み");
    assert_eq!(count, 1);
    let env = daw_gui::clipboard::ClipboardEnvelope::from_json(&json).expect("自前 envelope");
    let daw_gui::clipboard::ClipboardPayload::LauncherCells(cells) = env.payload else {
        panic!("セルの payload で運ぶ");
    };

    let pasted = app.paste_launcher_cells(
        cells,
        env.source_project_id,
        LauncherFocus { row: LauncherRow::Track(2), scene_index: 0 },
        &env.media,
    );

    assert_eq!(pasted, 1);
    let dst = &app.cur.song_doc.song().tracks[1].session_clips;
    assert_eq!(dst.len(), 1, "トラック 2 にセルが 1 つ増える");
    assert_eq!(dst[0].clip.content_id, src_content, "同一プロジェクトの貼り付けは content 共有");
    assert_eq!(
        app.cur.song_doc.song().tracks[0].session_clips.len(),
        1,
        "コピー元のセルはそのまま残る"
    );
    // id は行ごとの空間なので、貼り先で採り直した値が偶然コピー元と同じでも構わない
    // (`ClipKey` は `track_id` とセットで初めて一意)。
    let _ = src;
}

/// フォローアクションの「シーンへ飛ぶ」は、同じ曲の中の写しなら引き継ぎ、別の曲から来たものは飛び先を外す (シーンの番号は
/// 曲ごとのもので、無関係なシーンを指す)。
#[test]
fn 別の曲から貼ったセルはシーンへ飛ばない() {
    use common::model::FollowActionKind;
    for (other_project, want) in [(false, FollowActionKind::Jump { scene_id: 1 }), (true, FollowActionKind::NoAction)] {
        let (mut app, _a, _p) = build_app();
        seed(&mut app, 2, 1);
        put_cell(&mut app, 1, 0);
        app.edit_song(|song| {
            song.scenes[0].id = 1;
            song.tracks[0].session_clips[0].scene_id = 1;
            song.tracks[0].session_clips[0].launch.follow.a = FollowActionKind::Jump { scene_id: 1 };
        });
        let (json, _) = app.copy_launcher_cells_clip().expect("セルを選択済み");
        let env = daw_gui::clipboard::ClipboardEnvelope::from_json(&json).expect("自前 envelope");
        let daw_gui::clipboard::ClipboardPayload::LauncherCells(cells) = env.payload else { panic!("セルの payload") };
        let source = if other_project { u64::MAX } else { env.source_project_id };
        app.paste_launcher_cells(cells, source, LauncherFocus { row: LauncherRow::Track(2), scene_index: 0 }, &env.media);
        assert_eq!(app.cur.song_doc.song().tracks[1].session_clips[0].launch.follow.a, want);
    }
}

/// パッドのノートでセルを撃つ: Learn → ノート受信で bind → 以後そのノートで発火する。
/// **bind に当たったノートは音源へ流さない** (パッドで撃つたびに楽器が鳴らない)。
#[test]
fn midi_learn_したノートでセルを撃てる() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    let scene_id = app.cur.song_doc.song().scenes[0].id;
    // 録音待機にして「bind に当たらないノートは音源へ流れる」ことも見る。
    app.edit_song(|song| song.tracks[0].armed = true);
    while audio_rx.try_recv().is_ok() {}

    app.handle_event(AppEvent::Launcher(LauncherEvent::StartLearn(
        common::model::BindingTarget::LaunchCell { track_id: 1, scene_id },
    )));
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 36, velocity: 100 });

    assert_eq!(app.launcher_bindings().len(), 1, "Learn 中の 1 打で bind される");
    assert_eq!(launcher_of(&app, 1), RowPlayback::Arranger, "bind した打鍵では撃たない");
    assert!(
        !matches!(audio_rx.try_recv(), Ok(AudioCommand::PreviewNoteOn { .. })),
        "bind に消費されたノートは音源へ流さない"
    );
    app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 9, pitch: 36 });
    assert!(audio_rx.try_recv().is_err(), "何も撃っていないので、離しても何も送らない (鳴っている Gate のセルを止めない)");

    // 2 打目で発火する。
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 36, velocity: 100 });
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: cell.clip_id() });

    // 別チャンネルの同じノートは鍵盤の音として素通りする (channel を落とさない)。
    // 直前の発火で `AudioCommand::LaunchCell` がキューに載っているので、
    // 「次に来るのが PreviewNoteOn か」を見る前に捌いておく。
    while audio_rx.try_recv().is_ok() {}
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 36, velocity: 100 });
    assert!(
        matches!(audio_rx.try_recv(), Ok(AudioCommand::PreviewNoteOn { .. })),
        "ch 違いは binding に当たらず通常の入力として鳴る"
    );
}

/// インスペクタの一括変更: 選択している全セルに同じローンチ設定が入る。
#[test]
fn ローンチ設定は複数選択へ一括で効く() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    let a = put_cell(&mut app, 1, 0);
    let b = put_cell(&mut app, 2, 0);

    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![a, b],
        edit: LaunchEdit::Quantize(LaunchQuantize::Bars(4)),
    }));
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![a, b],
        edit: LaunchEdit::Mode(LaunchMode::Gate),
    }));

    for cell in [a, b] {
        let s = app.launch_settings_of(cell).expect("セルは実在する");
        assert_eq!(s.quantize, LaunchQuantize::Bars(4));
        assert_eq!(s.mode, LaunchMode::Gate);
    }
    assert_eq!(
        app.launch_fold(&[a, b], |s| s.quantize),
        Some(LaunchQuantize::Bars(4)),
        "全部同じなのでインスペクタは値を表示できる"
    );

    // 片方だけ変えると畳めなくなる (= インスペクタは `—` を出す)。
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![b],
        edit: LaunchEdit::Quantize(LaunchQuantize::Off),
    }));
    assert_eq!(app.launch_fold(&[a, b], |s| s.quantize), None);
}

/// `Gate` のセルは離すと止まり、`Toggle` のセルはもう一度押すと止まる。
/// GUI 側が `Song` に書く「ユーザーが最後に撃った状態」がモードで変わる。
///
/// `Toggle` の「もう一度」は **鳴っている間だけ**なので、engine が走っている状態
/// (`transport.is_playing`) を先に作る (停止中の挙動は
/// [`停止中の_toggle_は止めずに撃ち直す`])。
#[test]
fn gate_は離すと止まり_toggle_は再押下で止まる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 2);
    app.cur.transport.is_playing = true;
    let gate = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![gate],
        edit: LaunchEdit::Mode(LaunchMode::Gate),
    }));

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: gate, pressed: true, immediate: false }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: gate.clip_id() });
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: gate, pressed: false, immediate: false }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::LauncherStopped, "Gate は離すと止まる");

    let toggle = put_cell(&mut app, 1, 1);
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![toggle],
        edit: LaunchEdit::Mode(LaunchMode::Toggle),
    }));
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: toggle, pressed: true, immediate: false }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: toggle.clip_id() });
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: toggle, pressed: false, immediate: false }));
    assert_eq!(
        launcher_of(&app, 1),
        RowPlayback::Launcher { clip_id: toggle.clip_id() },
        "Toggle は離しても鳴り続ける"
    );
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: toggle, pressed: true, immediate: false }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::LauncherStopped, "Toggle は再押下で止まる");
}

/// 停止中の `Toggle` の ▶ は「鳴っているセルをもう一度押した」ではない。`Song` にも engine への押し方にも、同じ答えを書く。
///
/// ランチャーの走行状態は停止で消えない (計画書 §0) ので、Space で止めた行の
/// `Song` は `Launcher { clip_id }` のまま残る。それを押し直しと読むと GUI が
/// `LauncherStopped` を書き、engine にも `Stop` が積まれて **▶ を押してもその行
/// だけ 1 回鳴らない**。
#[test]
fn 停止中の_toggle_は止めずに撃ち直す() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    app.cur.transport.is_playing = true;
    let toggle = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![toggle],
        edit: LaunchEdit::Mode(LaunchMode::Toggle),
    }));
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: toggle, pressed: true, immediate: false }));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: toggle.clip_id() });

    let mut presses = || -> Vec<CellPress> {
        std::iter::from_fn(|| audio_rx.try_recv().ok())
            .filter_map(|c| if let AudioCommand::LaunchCell { press, .. } = c { Some(press) } else { None })
            .collect()
    };
    assert_eq!(presses(), [CellPress::Fire]);

    // Space で停止 (engine の観測値を `Tick` 経由で受けたのと同じ状態)。
    app.cur.transport.is_playing = false;
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: toggle, pressed: true, immediate: false }));
    assert_eq!(
        launcher_of(&app, 1),
        RowPlayback::Launcher { clip_id: toggle.clip_id() },
        "停止中の ▶ は止めずに撃ち直す"
    );
    assert_eq!(presses(), [CellPress::Fire]);

    app.cur.transport.is_playing = true;
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: toggle, pressed: true, immediate: false }));
    assert_eq!((launcher_of(&app, 1), presses()), (RowPlayback::LauncherStopped, vec![CellPress::Stop]));
}

/// Capture: いま鳴っているセルを新しい列として取り込む。**再生は止めない**
/// (押した瞬間に音が変わらないことを優先する)。
#[test]
fn capture_は鳴っているセルを新しい列に取り込む() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    let t1 = put_cell(&mut app, 1, 0);
    let t2 = put_cell(&mut app, 2, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell: t1, pressed: true, immediate: false }));
    // トラック 2 は撃たない (= 取り込まれない)。
    let _ = t2;

    app.handle_event(AppEvent::Launcher(LauncherEvent::CaptureScene));

    assert_eq!(app.cur.song_doc.song().scenes.len(), 2, "列が 1 本増える");
    let new_scene = app.cur.song_doc.song().scenes[1].id;
    let captured = app
        .cell_in_row_at_scene(LauncherRow::Track(1), new_scene)
        .expect("鳴っていた行のセルが取り込まれる");
    assert!(
        app.cell_in_row_at_scene(LauncherRow::Track(2), new_scene).is_none(),
        "鳴っていない行は取り込まない"
    );
    // 中身はリンク (同じ content を共有)。
    let src_content = app.cur.song_doc.song().tracks[0].session_clips[0].clip.content_id;
    let new_content = app.cur.song_doc.song().tracks[0]
        .session_clips
        .iter()
        .find(|c| c.clip.id == captured.clip_id())
        .expect("取り込んだセル")
        .clip
        .content_id;
    assert_eq!(new_content, src_content);
    assert_eq!(
        launcher_of(&app, 1),
        RowPlayback::Launcher { clip_id: t1.clip_id() },
        "Capture は再生中のセルを差し替えない"
    );
}

/// 矢印キーのフォーカス移動は、行はグリッドの端で止まり、列は **末尾の
/// 空きプレースホルダ列まで**歩ける (そこにセルを置けるようにするため)。
#[test]
fn フォーカス移動は末尾のプレースホルダ列まで届く() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    select_slot(&mut app, LauncherRow::Track(1), 0, SelectModifier::Single, LauncherPane::Band);

    move_focus(&mut app, 5, 0, false);
    assert_eq!(
        app.cur.launcher.focus,
        Some(LauncherFocus { row: LauncherRow::Track(1), scene_index: 2 }),
        "実シーン 2 本 + 末尾のプレースホルダ 1 本まで"
    );

    move_focus(&mut app, 0, 5, false);
    assert_eq!(
        app.cur.launcher.focus,
        Some(LauncherFocus { row: LauncherRow::Track(2), scene_index: 2 }),
        "行は最下段で止まる"
    );

    move_focus(&mut app, -9, -9, false);
    assert_eq!(
        app.cur.launcher.focus,
        Some(LauncherFocus { row: LauncherRow::Track(1), scene_index: 0 }),
        "左上で止まる"
    );
}

fn select_slot(app: &mut AppData, row: LauncherRow, scene_index: usize, modifier: SelectModifier, pane: LauncherPane) {
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectSlot { row, scene_index, modifier, pane }));
}

fn move_focus(app: &mut AppData, dx: i32, dy: i32, extend: bool) {
    app.handle_event(AppEvent::Launcher(LauncherEvent::MoveFocus { dx, dy, extend }));
}

fn focus_at(row: u32, scene_index: usize) -> Option<LauncherFocus> {
    Some(LauncherFocus { row: LauncherRow::Track(row), scene_index })
}

/// 焦点と選択は 1 つ: 矢印は **選択そのもの**を隣のセルへ移し (1 つに置き換わる)、空セルでは選択集合が空で焦点だけが
/// そこに居る。矢印で移った後の Delete は移った先のセルに効く (矢印もセル面の確定に数える)。
#[test]
fn 矢印は選択を隣のセルへ移し_空セルでは焦点だけが残る() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 3);
    let (c0, c1) = (put_cell(&mut app, 1, 0), put_cell(&mut app, 1, 1));
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell: c0, modifier: SelectModifier::Single, pane: LauncherPane::Band }));

    move_focus(&mut app, 1, 0, false);
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![c1], "選択が隣のセルへ移る");
    move_focus(&mut app, 1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(1, 2));
    assert!(app.cur.selection.selected_launcher_cells.is_empty(), "空セルでは選択集合は空");
    assert_eq!(
        app.cur.selection.last_edit_select,
        Some(daw_gui::app::EditSurface::LauncherCells),
        "空セルへ来てもセル面のまま (矢印 / Enter がランチャーに残る)"
    );
    app.delete_current_surface(false);
    assert_eq!(app.cur.song_doc.song().tracks[0].session_clips.len(), 2, "空セルの上の Delete は何も消さない");

    move_focus(&mut app, -1, 0, false);
    app.delete_current_surface(false);
    let left: Vec<u32> = app.cur.song_doc.song().tracks[0].session_clips.iter().map(|c| c.clip.id).collect();
    assert_eq!(left, vec![c0.clip_id()], "矢印で移った先のセルが消える");
}

/// 矢印の向きは焦点を置いた面の画面上の向き: Mixer の格子は ← → が列 (トラック)、↑ ↓ がシーン。格子を閉じたら、
/// 見えている帯の向き (← → がシーン) で動く。
#[test]
fn 矢印の向きは焦点を置いた面に従う() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    app.cur.view.look.panels.mixer_open = true;
    app.cur.view.look.mixer_launcher_open = true;
    select_slot(&mut app, LauncherRow::Track(1), 0, SelectModifier::Single, LauncherPane::Mixer);

    move_focus(&mut app, 1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(2, 0), "Mixer: → は右の列 (トラック)");
    move_focus(&mut app, 0, 1, false);
    assert_eq!(app.cur.launcher.focus, focus_at(2, 1), "Mixer: ↓ は下のシーン");

    app.cur.view.look.mixer_launcher_open = false;
    move_focus(&mut app, -1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(2, 0), "格子を閉じたら帯の向き: ← は左のシーン");
    assert_eq!(app.cur.launcher.focus_pane, LauncherPane::Band);
}

/// Shift+矢印は Shift+click と同じ規則で範囲を広げる。基点は位置なので、空セルから始めても長方形になる。
#[test]
fn shift_矢印は空セルを基点に長方形へ広げる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 3);
    let (a, b) = (put_cell(&mut app, 1, 1), put_cell(&mut app, 2, 2));
    select_slot(&mut app, LauncherRow::Track(1), 0, SelectModifier::Single, LauncherPane::Band);

    move_focus(&mut app, 2, 0, true);
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![a], "T1 のシーン 0..=2");
    move_focus(&mut app, 0, 1, true);
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![a, b], "T1..=T2 × シーン 0..=2");
    assert_eq!(app.cur.launcher.focus, focus_at(2, 2), "焦点は広げた端");
    move_focus(&mut app, 0, -1, false);
    assert_eq!(app.cur.selection.selected_launcher_cells, Vec::<LauncherCellKey>::new(), "素の矢印は 1 つ (空セル) に戻す");
}

/// セルを動かした (ドラッグで移動) 後の焦点は、移った先のセル。元の場所 (空いた所) に残すと、そこに焦点の枠が出て
/// 次の矢印もそこから動く。
#[test]
fn セルを移動すると焦点も移った先へ付いていく() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 4);
    let c0 = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell: c0, modifier: SelectModifier::Single, pane: LauncherPane::Band }));
    move_cells(&mut app, LauncherRow::Track(1), &[(c0, 3)], daw_gui::event_launcher::LauncherDropMode::Move);
    assert_eq!(app.launcher_focus_ring(), focus_at(1, 3));
    move_focus(&mut app, -1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(1, 2), "移った先から左へ");
}

/// 帯の右の空き列 (実シーン + 1 より右) に置いた焦点は、行の向きに動いても列を保ち (左のシーンへ飛ばない)、シーンの
/// 向きには左へ歩ける。そこでの `Enter` は空セルと同じくその行を止める。
#[test]
fn 実シーンより右に置いた焦点は列を保ち_enter_で行を止める() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    let cell = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    select_slot(&mut app, LauncherRow::Track(2), 6, SelectModifier::Single, LauncherPane::Band);

    move_focus(&mut app, 0, -1, false);
    assert_eq!(app.cur.launcher.focus, focus_at(1, 6), "↑ は行だけ動く");
    move_focus(&mut app, 1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(1, 6), "→ はそれより右へ行かない");
    move_focus(&mut app, -1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(1, 5), "← は左へ 1 つ");
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchFocused));
    assert_eq!(launcher_of(&app, 1), RowPlayback::LauncherStopped, "空き列の Enter はその行を止める");
}

/// トラック 1 にレーンを 1 本足して開き、その行を返す。
fn open_lane(app: &mut AppData, track: u32) -> LauncherRow {
    let mut lane_id = None;
    app.edit_song(|song| {
        let target = common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume);
        lane_id = song.push_lane(track, common::model::AutomationLane::new(target, 1.0));
    });
    if track == common::model::MASTER_TRACK_ID {
        app.cur.view.look.master_row_automation_expanded = true;
    } else {
        app.cur.view.look.expanded_automation_tracks.insert(track);
    }
    LauncherRow::Lane(common::model::AutomationLaneKey { track, lane: lane_id.expect("レーン") })
}

/// Shift の基点の行が並びから消えたら (レーンを畳んだ)、次の Shift は焦点 (無ければ押した所) から起こし直す。基点を
/// 握ったままだと、Shift が素の選択と同じになって二度と範囲にならない。
#[test]
fn 基点の行が消えたら_shift_は起こし直して範囲になる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    let (a, b) = (put_cell(&mut app, 1, 1), put_cell(&mut app, 2, 0));
    let lane = open_lane(&mut app, 1);
    select_slot(&mut app, lane, 0, SelectModifier::Single, LauncherPane::Band);
    app.cur.view.look.expanded_automation_tracks.remove(&1);

    select_slot(&mut app, LauncherRow::Track(2), 1, SelectModifier::RangeFromAnchor, LauncherPane::Band);
    select_slot(&mut app, LauncherRow::Track(1), 0, SelectModifier::RangeFromAnchor, LauncherPane::Band);
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![a, b], "T1..=T2 × シーン 0..=1");
}

/// Ctrl+click でセルを選択から外したら、焦点はそこに残らない (見えない焦点で、選んでいないセルを `Enter` が撃たない)。
/// 残っている選択の最後のセルへ戻る。
#[test]
fn ctrl_click_で外したセルを_enter_が撃たない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 3);
    let (a, b) = (put_cell(&mut app, 1, 0), put_cell(&mut app, 1, 2));
    let select = |app: &mut AppData, cell, modifier| {
        app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell, modifier, pane: LauncherPane::Band }));
    };
    select(&mut app, a, SelectModifier::Single);
    select(&mut app, b, SelectModifier::Toggle);
    select(&mut app, b, SelectModifier::Toggle);
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![a]);
    assert_eq!(app.launcher_focus(), focus_at(1, 0), "焦点は残った選択のセル");
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchFocused));
    assert_eq!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: a.clip_id() }, "撃つのは選んでいるセル");
}

/// Mixer の格子の向きで Shift+→ を押すと、列 (トラック → そのレーン → 次のトラック → 右端のマスターのレーン) の順に
/// 範囲が広がる。
#[test]
fn mixer_の_shift_右は列の並びで範囲を広げる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    app.cur.view.look.panels.mixer_open = true;
    app.cur.view.look.mixer_launcher_open = true;
    let (lane, master) = (open_lane(&mut app, 1), open_lane(&mut app, common::model::MASTER_TRACK_ID));
    for row in [lane, master] {
        app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell { row, scene_index: 0 }));
    }
    let scene = app.cur.song_doc.song().scenes[0].id;
    let at = |app: &AppData, row| app.cell_in_row_at_scene(row, scene).expect("セル");
    let (t1, t2) = (put_cell(&mut app, 1, 0), put_cell(&mut app, 2, 0));
    let (l, m) = (at(&app, lane), at(&app, master));
    select_slot(&mut app, LauncherRow::Track(1), 0, SelectModifier::Single, LauncherPane::Mixer);
    for _ in 0..3 {
        move_focus(&mut app, 1, 0, true);
    }
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![t1, l, t2, m]);
    assert_eq!(app.cur.launcher.focus, Some(LauncherFocus { row: master, scene_index: 0 }));
}

/// 帯が見えていない (アレンジだけのレイアウト) ときは、帯で置いた焦点でも見えている Mixer の格子の向きで動く。
#[test]
fn 帯が見えていなければ_mixer_の格子の向きで動く() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    app.cur.view.look.panels.mixer_open = true;
    app.cur.view.look.mixer_launcher_open = true;
    app.cur.view.look.launcher_layout = common::model::LauncherLayout::ArrangerOnly;
    select_slot(&mut app, LauncherRow::Track(1), 0, SelectModifier::Single, LauncherPane::Band);
    move_focus(&mut app, 1, 0, false);
    assert_eq!(app.cur.launcher.focus, focus_at(2, 0), "→ は右の列 (トラック)");
}

/// セルを持たない列を消すと、鳴っていた行は停止に落ちる (アレンジへは戻さない)。
#[test]
fn 列を消すと鳴っていた行は停止に落ちる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));

    let scene_id = app.cur.song_doc.song().scenes[0].id;
    app.handle_event(AppEvent::Launcher(LauncherEvent::DeleteScenes(vec![scene_id])));

    assert!(app.cur.song_doc.song().scenes.is_empty());
    assert!(app.cur.song_doc.song().tracks[0].session_clips.is_empty(), "列と一緒にセルも消える");
    assert_eq!(
        launcher_of(&app, 1),
        RowPlayback::LauncherStopped,
        "鳴らすものが無くなってもアレンジのクリップが黙って鳴り出さない"
    );
}

/// 複製は「同じ行の右隣で最初に空いている列」へ置く。埋まっていれば列を 1 本足す。
#[test]
fn セルの複製は右隣の空き列へ置く() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 2);
    let a = put_cell(&mut app, 1, 0);
    // 列 1 は空いているのでそこへ。
    app.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateCells {
        cells: vec![a],
        unique: false,
    }));
    let scene1 = app.cur.song_doc.song().scenes[1].id;
    let dup = app
        .cell_in_row_at_scene(LauncherRow::Track(1), scene1)
        .expect("右隣の空き列へ置かれる");
    assert_eq!(app.cur.song_doc.song().scenes.len(), 2, "空きがあるので列は増えない");

    // もう一度複製すると空きが無いので列が 1 本増える。
    app.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateCells {
        cells: vec![dup],
        unique: false,
    }));
    assert_eq!(app.cur.song_doc.song().scenes.len(), 3, "空きが無ければ列を足す");
}

/// 独立複製 (`unique = true`) は content を採り直すので、元と連動しない。
#[test]
fn 独立複製したセルは元と_content_を共有しない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 2);
    let a = put_cell(&mut app, 1, 0);
    let src_content = app.cur.song_doc.song().tracks[0].session_clips[0].clip.content_id;

    app.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateCells {
        cells: vec![a],
        unique: true,
    }));

    let scene1 = app.cur.song_doc.song().scenes[1].id;
    let dup = app.cell_in_row_at_scene(LauncherRow::Track(1), scene1).expect("複製されている");
    let dup_content = app.cur.song_doc.song().tracks[0]
        .session_clips
        .iter()
        .find(|c| c.clip.id == dup.clip_id())
        .expect("複製セル")
        .clip
        .content_id;
    assert_ne!(dup_content, src_content);
}

/// r.md #108: 列の複製は **選んだ列の直後** に入り、名前 / 色と全行のセルを写す
/// (リンク複製なので content は共有)。複製後は新しい列が選択になる。
#[test]
fn 列の複製は直後に入りセルと名前色を写す() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 3);
    let a = put_cell(&mut app, 1, 0);
    put_cell(&mut app, 2, 0);
    let src_id = app.cur.song_doc.song().scenes[0].id;
    let tail_id = app.cur.song_doc.song().scenes[2].id;
    app.edit_song(|song| {
        song.scenes[0].name = "Verse".into();
        song.scenes[0].color = Some([0.5, 0.25, 0.75]);
    });
    let content_a = app.cur.song_doc.song().tracks[0].session_clips[0].clip.content_id;

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectScene {
        scene_id: src_id,
        modifier: SelectModifier::Single,
    }));
    app.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateScenes {
        scene_ids: vec![src_id],
        unique: false,
    }));

    let song = app.cur.song_doc.song();
    assert_eq!(song.scenes.len(), 4, "列が 1 本増える");
    let dup = &song.scenes[1];
    assert_ne!(dup.id, src_id);
    assert_eq!(song.scenes[0].id, src_id, "元の列は動かない");
    assert_eq!(song.scenes[3].id, tail_id, "後ろの列は 1 つずれるだけ");
    assert_eq!(dup.name, "Verse");
    assert_eq!(dup.color, Some([0.5, 0.25, 0.75]));
    let dup_id = dup.id;
    let dup_a = app
        .cell_in_row_at_scene(LauncherRow::Track(1), dup_id)
        .expect("行 1 のセルが写る");
    assert!(app.cell_in_row_at_scene(LauncherRow::Track(2), dup_id).is_some(), "行 2 のセルも写る");
    assert_ne!(dup_a, a);
    let dup_content = app.cur.song_doc.song().tracks[0]
        .session_clips
        .iter()
        .find(|c| c.clip.id == dup_a.clip_id())
        .expect("複製セル")
        .clip
        .content_id;
    assert_eq!(dup_content, content_a, "リンク複製は content を共有する");
    assert_eq!(app.cur.selection.selected_scene_ids, vec![dup_id], "複製後は新しい列が選択");
}

/// r.md #108: 複数列をまとめて複製すると、表示順のまま**最後に選んだ列の直後**に並ぶ。
/// 独立複製 (`unique`) はセルの content を採り直す。
#[test]
fn 複数列の独立複製は表示順で末尾の後に並ぶ() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 3);
    put_cell(&mut app, 1, 0);
    put_cell(&mut app, 1, 1);
    let ids: Vec<u32> = app.cur.song_doc.song().scenes.iter().map(|s| s.id).collect();
    let content0 = app.cur.song_doc.song().tracks[0].session_clips[0].clip.content_id;

    // 選択順は逆 (列 1 → 列 0) でも複製は表示順。
    app.handle_event(AppEvent::Launcher(LauncherEvent::DuplicateScenes {
        scene_ids: vec![ids[1], ids[0]],
        unique: true,
    }));

    let song = app.cur.song_doc.song();
    let order: Vec<u32> = song.scenes.iter().map(|s| s.id).collect();
    assert_eq!(order.len(), 5);
    assert_eq!(&order[..2], &ids[..2], "元の 2 列は先頭のまま");
    assert_eq!(order[4], ids[2], "元の列 2 は複製 2 本ぶん後ろへ");
    let (d0, d1) = (order[2], order[3]);
    let c0 = app.cell_in_row_at_scene(LauncherRow::Track(1), d0).expect("列 0 の複製");
    let c1 = app.cell_in_row_at_scene(LauncherRow::Track(1), d1).expect("列 1 の複製");
    assert_ne!(c0, c1);
    let dup_content = app.cur.song_doc.song().tracks[0]
        .session_clips
        .iter()
        .find(|c| c.clip.id == c0.clip_id())
        .expect("複製セル")
        .clip
        .content_id;
    assert_ne!(dup_content, content0, "独立複製は content を採り直す");
    assert_eq!(app.cur.selection.selected_scene_ids, vec![d0, d1]);
}

/// 撃った状態は「ユーザーが最後に撃ったもの」なので `Song` に入り保存されるが、
/// 撃つ / 止めるは「聴き方」なので **`*` も undo も付けない** (計画書 §1.3)。
/// 子プロセスへの sync だけは走る (書き出しが今の状態を反映する、Q9)。
#[test]
fn セル発火は未保存マークも_undo_も付けない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    // seed / put_cell で立った dirty をここで一度落とす。
    app.cur.song_doc.mark_saved();
    assert!(!app.cur.song_doc.is_dirty());
    let depth = app.cur.song_doc.undo_depth();
    let sync = app.cur.song_doc.sync_epoch();

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    assert!(!app.cur.song_doc.is_dirty(), "再生状態は `*` を立てない");
    assert_eq!(app.cur.song_doc.undo_depth(), depth, "再生状態は undo に積まない");
    assert_ne!(app.cur.song_doc.sync_epoch(), sync, "子プロセスには届ける");
    assert!(matches!(
        app.cur.song_doc.song().tracks[0].launcher,
        common::model::RowPlayback::Launcher { .. }
    ));

    // 同じセルをもう一度撃っても状態は変わらないので sync も進めない。
    let sync = app.cur.song_doc.sync_epoch();
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    assert_eq!(app.cur.song_doc.sync_epoch(), sync, "同じ状態への再発火で sync を進めない");

    // 行の停止も同じ扱い。
    app.handle_event(AppEvent::Launcher(LauncherEvent::StopRow { row: LauncherRow::Track(1), immediate: false }));
    assert!(!app.cur.song_doc.is_dirty(), "停止ボタンでも `*` を立てない");
    assert_eq!(app.cur.song_doc.undo_depth(), depth);
}

/// undo / redo は文書を履歴の snapshot に差し替えるが、再生状態は履歴に属さない
/// ので差し替え後も**今の**状態を持ち越す (undo でセルが止まらない)。
#[test]
fn undo_は再生状態を巻き戻さない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    // 撃つ前に 1 つ文書編集 (undo 対象) を積む。
    let scenes = app.cur.song_doc.song().scenes.len();
    app.handle_event(AppEvent::Launcher(LauncherEvent::AddSceneAt(scenes)));
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    let before = app.cur.song_doc.song().tracks[0].launcher;
    assert!(matches!(before, common::model::RowPlayback::Launcher { .. }));

    assert!(app.cur.song_doc.undo());
    assert_eq!(app.cur.song_doc.song().tracks[0].launcher, before, "undo で再生状態は変わらない");
    assert!(app.cur.song_doc.redo());
    assert_eq!(app.cur.song_doc.song().tracks[0].launcher, before, "redo でも変わらない");
}

/// 空セルの上で `Enter` を押すとその行が止まる (= 空セルは停止)。
#[test]
fn 空セルの上で_enter_を押すと行が止まる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 2);
    let cell = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));

    select_slot(&mut app, LauncherRow::Track(1), 1, SelectModifier::Single, LauncherPane::Band);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchFocused));

    assert_eq!(launcher_of(&app, 1), RowPlayback::LauncherStopped);
}

/// セルを別の行へドラッグすると、元の行から消えて先の行に現れる (id は貼り先で採り直す)。
#[test]
fn セルを別の行へ移すと元の行から消える() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    let src = put_cell(&mut app, 1, 0);

    app.handle_event(AppEvent::Launcher(LauncherEvent::MoveCells {
        moves: vec![daw_gui::event_launcher::LauncherCellMove {
            from: src,
            to_row: LauncherRow::Track(2),
            to_scene_index: 0,
        }],
        mode: daw_gui::event_launcher::LauncherDropMode::Move,
    }));

    assert!(app.cur.song_doc.song().tracks[0].session_clips.is_empty(), "元の行からは消える");
    assert_eq!(app.cur.song_doc.song().tracks[1].session_clips.len(), 1, "先の行に現れる");
}

/// 既にセルがある場所をもう一度叩いても何も起きない。
/// **列だけが増えて undo できない**という故障を防ぐ (`ensure_scene_at` を
/// 「置けると分かってから」呼ぶ契約)。
#[test]
fn 置けないセル作成は列も未保存マークも増やさない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    put_cell(&mut app, 1, 0);
    app.cur.song_doc.mark_saved();

    // 同じ場所へもう一度 (= 既にセルがある)。
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Track(1),
        scene_index: 0,
    }));
    assert_eq!(app.cur.song_doc.song().scenes.len(), 1, "列は増えない");
    assert!(!app.cur.song_doc.is_dirty(), "何も起きていないので `*` は付かない");

    // 存在しない行へ (= 置けない)。プレースホルダ列を指しても列は作らない。
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Track(99),
        scene_index: 5,
    }));
    assert_eq!(app.cur.song_doc.song().scenes.len(), 1, "置けないなら列も作らない");
    assert!(!app.cur.song_doc.is_dirty());
}

/// 空セルの「Text クリップ」: まだ無い列に作ると列ごとでき、選ばれてインスペクタに出て、取り消し 1 回で列ごと戻る。
/// オートメーションの行には作れない (列も増えない)。
#[test]
fn テキストのセルは選ばれて_1_回の取り消しで列ごと戻る() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 0);
    let lane = open_lane(&mut app, 1);
    app.cur.song_doc.mark_saved();
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateTextCell { row: lane, scene_index: 1 }));
    assert!(app.cur.song_doc.song().scenes.is_empty() && !app.cur.song_doc.is_dirty(), "置けない行では何も起きない");

    let row = LauncherRow::Track(1);
    select_slot(&mut app, row, 1, SelectModifier::Single, LauncherPane::Band);
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateTextCell { row, scene_index: 1 }));
    let cell = cell_at(&app, 1, 1).expect("空の列にもセルができる");
    assert_eq!(app.cur.selection.selected_launcher_cells, vec![cell]);
    let shown = app.inspector_selection();
    assert!(shown.from_cells && shown.single());
    let clip = shown.rep().expect("インスペクタに出る").clip;
    let text = |app: &AppData, id| app.cur.song_doc.song().clip_contents[&id].text().cloned();
    let (cell_text, len) = (text(&app, clip.content_id), clip.length_beats);
    assert_eq!(len, 4.0, "長さは空セルの新規と同じ 1 小節");

    app.handle_event(AppEvent::Undo);
    let song = app.cur.song_doc.song();
    assert!(song.scenes.is_empty() && song.tracks[0].session_clips.is_empty());

    app.handle_event(AppEvent::AddTextClipAt { track: 1, start_beat: 0.0 });
    let arranged = app.cur.song_doc.song().tracks[0].clips[0].content_id;
    assert!(cell_text.is_some() && cell_text == text(&app, arranged), "中身はアレンジの Text クリップと同じ");

    // アレンジ → セル → アレンジへ写しても、中身が付いてくる。
    use daw_gui::event_launcher::{ArrangementClipRef, CellToArrangerDrop, ClipToCellDrop, LauncherDropMode};
    let clip_id = app.cur.song_doc.song().tracks[0].clips[0].id;
    let from = ArrangementClipRef::Track(common::model::ClipKey { track_id: 1, clip_id });
    let mode = LauncherDropMode::CopyIndependent;
    let drops = vec![ClipToCellDrop { from, span: (0.0, 4.0), to_row: row, to_scene_index: 0 }];
    app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells { drops, mode }));
    let from = cell_at(&app, 1, 0).expect("セルに写る");
    let drops = vec![CellToArrangerDrop { from, to_row: row, to_start_beat: 8.0 }];
    app.handle_event(AppEvent::Launcher(LauncherEvent::DropCellsToArranger { drops, mode }));
    let track = &app.cur.song_doc.song().tracks[0];
    let copies = [track.session_clips[0].clip.content_id, track.clips.iter().find(|c| c.start_beat == 8.0).expect("アレンジに写る").content_id];
    for id in copies {
        assert!(id != arranged && text(&app, id) == cell_text);
    }
}

/// 掴んだセルをそのままの位置へ落としても、曲は変わらない。
#[test]
fn 同じ場所へのドロップは未保存マークを立てない() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    app.cur.song_doc.mark_saved();

    app.handle_event(AppEvent::Launcher(LauncherEvent::MoveCells {
        moves: vec![daw_gui::event_launcher::LauncherCellMove {
            from: cell,
            to_row: LauncherRow::Track(1),
            to_scene_index: 0,
        }],
        mode: daw_gui::event_launcher::LauncherDropMode::Move,
    }));

    assert!(!app.cur.song_doc.is_dirty());
    assert_eq!(
        app.cur.song_doc.song().tracks[0].session_clips[0].clip.id,
        cell.clip_id(),
        "id も採り直さない"
    );
}

/// セルのダブルクリック (= `OpenCellEditor`) で **ピアノロールがそのセルを開く**。
/// セルのクリップは `Track.session_clips` に居るので、住所が index だった頃は
/// 編集面から**そもそも指せなかった** (開いても対象が解決できず何も出ない)。
#[test]
fn セルを開くとピアノロールの編集対象になる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    // エディタの段が閉じていても、セルを開けばクリップのタブで開く。Mixer (の格子) から開いても Mixer は残る
    // (Bitwig / Live と同じ。下部パネルが Mixer / Piano Roll のタブだった頃は Mixer が消えていた)。
    app.cur.view.look.panels = common::model::PanelLayout { mixer_open: true, editor_open: false, ..Default::default() };

    app.handle_event(AppEvent::Launcher(LauncherEvent::OpenCellEditor(cell)));

    assert!(app.cur.view.look.panels.clip_editor_shown(), "エディタの段がクリップのタブで開く");
    assert!(app.cur.view.look.panels.mixer_open, "Mixer は閉じない");
    assert_eq!(
        app.pianoroll_target_clip(),
        Some(common::model::ClipKey { track_id: 1, clip_id: cell.clip_id() }),
        "編集対象がそのセルのクリップ"
    );
}

/// r.md #113: 空セルのダブルクリックで **作った MIDI セルがそのままピアノロールで開く**
/// (アレンジの空き地ダブルクリックと同じ)。 選ぶだけだと打ち込みを始めるのにもう 1 回
/// 開く操作が要る。
#[test]
fn セルを作るとそのままピアノロールで開く() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    app.cur.view.look.panels.editor_open = false;

    let cell = put_cell(&mut app, 1, 0);

    assert!(app.cur.view.look.panels.clip_editor_shown(), "エディタの段がクリップのタブで開く");
    assert_eq!(
        app.pianoroll_target_clip(),
        Some(common::model::ClipKey { track_id: 1, clip_id: cell.clip_id() }),
        "編集対象が作ったセルのクリップ"
    );
}

/// ピアノロールの `f` (全体をセル内の拍から再生) は、停止中なら再生を始め、
/// そのセルの位相付き発火 (`LaunchCellFrom`) と他行の揃え (`RephaseLauncherRows`) を
/// 送り、`Song` には「このセルを撃った」だけを書く。song の seek は**相対** (鳴っている
/// セルの今の周回が基準) なので、セルがまだ鳴っていなければ seek しない。
#[test]
fn セルを途中から撃つと再生開始と位相付き発火が出る() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    while audio_rx.try_recv().is_ok() {}

    app.handle_event(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat { cell, phase_beats: 1.5 }));

    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    assert!(
        !sent.iter().any(|c| matches!(c, AudioCommand::SeekTo { .. })),
        "鳴っていないセルには seek の基準が無い (song を 1 小節目へ戻さない): {sent:?}"
    );
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })),
        "撃った瞬間に Play が出る: {sent:?}"
    );
    let clip_id = cell.clip_id();
    assert!(
        sent.iter().any(|c| matches!(
            c,
            AudioCommand::LaunchCellFrom { project: _, track_id: 1, lane_id: 0, clip_id: id, phase_beats }
                if *id == clip_id && (*phase_beats - 1.5).abs() < 1e-9
        )),
        "位相付きの発火を送る: {sent:?}"
    );
    assert!(
        sent.iter().any(|c| matches!(
            c,
            AudioCommand::RephaseLauncherRows { project: _, phase_beats } if (*phase_beats - 1.5).abs() < 1e-9
        )),
        "他行も同じ拍へ揃える: {sent:?}"
    );
    assert_eq!(
        app.cur.song_doc.song().tracks[0].launcher,
        RowPlayback::Launcher { clip_id },
        "Song 側は「このセルを撃った」"
    );
}

/// セルに置いたホームは、Space がそのセルをそこから鳴らす。曲は曲のホームから。止めてもう一度押しても同じ
/// (止めた後も行の publish は「鳴っている」まま残るので、曲の方まで止まった所からずれていないこと)。
#[test]
fn セルのホームから_space_で鳴らす() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    app.cur.transport.home_beat = Some(8.0);
    app.place_cell_home(cell, 1.5);
    let mut space = |app: &mut AppData| {
        while audio_rx.try_recv().is_ok() {}
        app.handle_event(AppEvent::PlayToggle);
        std::iter::from_fn(|| audio_rx.try_recv().ok()).collect::<Vec<_>>()
    };
    let from = |sent: &[AudioCommand]| {
        let play = sent.iter().position(|c| matches!(c, AudioCommand::Play { .. })).expect("Play");
        sent[play..].iter().find_map(|c| match c {
            AudioCommand::LaunchCellFrom { clip_id, phase_beats, .. } if *clip_id == cell.clip_id() => Some(*phase_beats),
            _ => None,
        })
    };

    assert_eq!(from(&space(&mut app)), Some(1.5));
    assert_eq!(app.cur.transport.home_beat, Some(8.0));

    let row = common::audio_bridge::LauncherRowSnapshot {
        state: common::audio_bridge::LAUNCHER_STATE_PLAYING,
        playing_clip_id: cell.clip_id(),
        queued_clip_id: 0,
        queued_at_beat: 0.0,
        progress: 0.0,
        launch_beat: 6.5,
    };
    app.cur.launcher.running = vec![(1 << 32, row)];
    app.cur.transport.playhead_beat = Some(11.0);
    assert_eq!(from(&space(&mut app)), Some(1.5));
    assert_eq!(app.cur.transport.home_beat, Some(8.0), "曲のホームが動いた");

    // 鳴っている間に置くと、すぐそこへ飛び、置いたホームも残る。
    app.cur.transport.is_playing = true;
    app.cur.transport.playhead_beat = Some(8.0);
    app.place_cell_home(cell, 0.5);
    assert_eq!(app.cell_home_phase(cell), Some(0.5));
    assert_eq!(app.cur.transport.playhead_beat, Some(7.0));

    // 曲が鳴っていても、そのセルが鳴っていなければ、置くだけ。
    app.cur.launcher.running[0].1.state = common::audio_bridge::LAUNCHER_STATE_STOPPED;
    app.place_cell_home(cell, 1.5);
    assert_eq!(app.cell_home_phase(cell), Some(1.5));
    assert_eq!(app.cur.transport.playhead_beat, Some(7.0), "鳴っていないセルへ飛んだ");
    app.cur.transport.is_playing = false;

    // 行を止めるか、曲のホームを置き直したら、もう鳴らさない。
    for forget in [
        AppEvent::Launcher(LauncherEvent::StopRow { row: cell.row(), immediate: true }),
        AppEvent::PlayFromCursor { beat: 4.0 },
    ] {
        app.place_cell_home(cell, 1.5);
        app.handle_event(forget);
        assert_eq!(app.cell_home_phase(cell), None);
        assert_eq!(from(&space(&mut app)), None);
    }
}

/// 読み込みを待っている Space は、走り出すときのセルのホームから鳴らす (待つ間に置き直した方)。曲のホームを置いたら、曲だけ。
#[test]
fn 読み込み待ちの_space_は最後に置いたホームから鳴らす() {
    for (song_home_last, want) in [(false, Some(2.0)), (true, None)] {
        let (mut app, mut audio_rx, _p) = build_app();
        seed(&mut app, 1, 1);
        let cell = put_cell(&mut app, 1, 0);
        app.place_cell_home(cell, 1.0);
        app.cur.pipc.pending_plugin_loads.insert(99, daw_gui::state::PendingLoad::undecided(1));
        app.handle_event(AppEvent::PlayToggle);
        app.place_cell_home(cell, 2.0);
        if song_home_last {
            app.handle_event(AppEvent::GotoTimelineHome);
        }
        while audio_rx.try_recv().is_ok() {}
        app.cur.pipc.pending_plugin_loads.clear();
        let q = app.global_launch_quantize();
        app.handle_event(AppEvent::Launcher(LauncherEvent::SetGlobalQuantize(q)));
        let sent: Vec<_> = std::iter::from_fn(|| audio_rx.try_recv().ok()).collect();
        assert!(sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })), "{sent:?}");
        let from = sent.iter().find_map(|c| match c {
            AudioCommand::LaunchCellFrom { phase_beats, .. } => Some(*phase_beats),
            _ => None,
        });
        assert_eq!(from, want);
    }
}

/// 再生が読み込み待ちで預かりになったら、位相付きの発火も一緒に預け、再発火した `Play` の
/// **後に** 送る。先に送ると、後から届く `Play` の撃ち直し (reseed) が位相を捨て、セルは次の
/// 境界で頭から鳴る。
#[test]
fn 読み込み待ちの間に途中から撃つと位相付き発火は_play_の後に出る() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    app.cur.pipc.pending_plugin_loads.insert(99, daw_gui::state::PendingLoad::undecided(1));
    while audio_rx.try_recv().is_ok() {}
    let is_launch = |c: &AudioCommand| {
        matches!(c, AudioCommand::LaunchCellFrom { .. } | AudioCommand::RephaseLauncherRows { .. })
    };

    app.handle_event(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat { cell, phase_beats: 1.5 }));
    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    assert!(
        !sent.iter().any(|c| is_launch(c) || matches!(c, AudioCommand::Play { .. })),
        "読み込み待ちの間は Play も発火も送らない: {sent:?}"
    );

    // 読み込みが確定した後の event の終わりで、預かった再生が再発火する。
    app.cur.pipc.pending_plugin_loads.clear();
    let q = app.global_launch_quantize();
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetGlobalQuantize(q)));
    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    let play = sent.iter().position(|c| matches!(c, AudioCommand::Play { .. }));
    let launch = sent.iter().position(is_launch);
    assert!(
        matches!((play, launch), (Some(p), Some(l)) if p < l),
        "Play の後に位相付き発火を送る: {sent:?}"
    );
    assert_eq!(sent.iter().filter(|c| is_launch(c)).count(), 2, "発火と他行の揃えを 1 回ずつ: {sent:?}");
}

/// 読み込み待ちの間に途中から撃ったセルを、待つ間に止めるかアレンジへ返したら、読み込みの後に鳴り出さない (再生は始まる)。
#[test]
fn 読み込み待ちの間に撃って止めたセルは読み込みの後に鳴り出さない() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    let row = cell.row();
    for end in [LauncherEvent::StopRow { row, immediate: false }, LauncherEvent::RowToArranger { row }] {
        app.cur.pipc.pending_plugin_loads.insert(99, daw_gui::state::PendingLoad::undecided(1));
        app.handle_event(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat { cell, phase_beats: 1.5 }));
        app.handle_event(AppEvent::Launcher(end));
        while audio_rx.try_recv().is_ok() {}
        app.cur.pipc.pending_plugin_loads.clear();
        let q = app.global_launch_quantize();
        app.handle_event(AppEvent::Launcher(LauncherEvent::SetGlobalQuantize(q)));
        let sent: Vec<_> = std::iter::from_fn(|| audio_rx.try_recv().ok()).collect();
        assert!(sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })), "{sent:?}");
        assert!(!sent.iter().any(|c| matches!(c, AudioCommand::LaunchCellFrom { .. })), "{sent:?}");
    }
}

/// 同じ buffer で効かせたい要求 (transport + 発火、頭出し + 他行の揃え) は **1 つの括り** で送る
/// (`AudioCommand::BeginAtomic`)。括りの外へ漏れた分は、engine で別の buffer に割れうる。
#[test]
fn 同時に効かせる_transport_と発火は括って送る() {
    let drain = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<AudioCommand>| {
        let mut sent = Vec::new();
        while let Ok(c) = rx.try_recv() {
            sent.push(c);
        }
        sent
    };
    let batched = |c: &AudioCommand| {
        matches!(
            c,
            AudioCommand::SeekTo { .. }
                | AudioCommand::Play { .. }
                | AudioCommand::LaunchCell { .. }
                | AudioCommand::LaunchScene { .. }
                | AudioCommand::LaunchCellFrom { .. }
                | AudioCommand::RephaseLauncherRows { .. }
        )
    };
    // 括りの中身の数 (transport, 発火) を返す。括りの外に 1 件でも出ていたら落とす。
    let bracketed = |sent: &[AudioCommand], what: &str| {
        let begin = sent.iter().position(|c| matches!(c, AudioCommand::BeginAtomic { .. }));
        let end = sent.iter().position(|c| matches!(c, AudioCommand::EndAtomic { .. }));
        let (Some(begin), Some(end)) = (begin, end) else { panic!("{what}: 括りが無い: {sent:?}") };
        let outside = sent[..begin].iter().chain(&sent[end + 1..]).filter(|c| batched(c)).count();
        assert_eq!(outside, 0, "{what}: 括りの外に出た: {sent:?}");
        let inside = &sent[begin + 1..end];
        let transport = inside.iter().filter(|c| matches!(c, AudioCommand::SeekTo { .. } | AudioCommand::Play { .. }));
        (transport.count(), inside.iter().filter(|c| batched(c)).count())
    };

    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    let scene_id = app.cur.song_doc.song().scenes[0].id;
    drain(&mut audio_rx);

    // 停止中の発火: 再生開始 + 発火。ランチャーは transport の拍で走るので、Play を送らないと音が出ない。
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    let sent = drain(&mut audio_rx);
    assert_eq!(bracketed(&sent, "セル"), (1, 2));
    assert!(sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })), "頭出しでなく再生: {sent:?}");
    assert!(sent.iter().any(|c| matches!(c, AudioCommand::LaunchCell { press: CellPress::Fire, .. })), "押した発火: {sent:?}");
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchScene { scene_id, pressed: true, immediate: false }));
    assert_eq!(bracketed(&drain(&mut audio_rx), "列"), (1, 2));

    // 停止中の `f`: 再生開始 + 頭出し + 他行の揃え。
    app.handle_event(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat { cell, phase_beats: 1.5 }));
    assert_eq!(bracketed(&drain(&mut audio_rx), "停止中の f"), (1, 3));

    // 再生中の `f` (そのセルは鳴っていない): transport は動かさないが、頭出しと揃えは括る。
    app.cur.transport.is_playing = true;
    app.handle_event(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat { cell, phase_beats: 1.5 }));
    assert_eq!(bracketed(&drain(&mut audio_rx), "再生中の f"), (0, 2));
    app.cur.transport.is_playing = false;

    // 読み込み待ちで預かった `f` が再発火するときも同じ。
    app.cur.pipc.pending_plugin_loads.insert(99, daw_gui::state::PendingLoad::undecided(1));
    app.handle_event(AppEvent::Launcher(LauncherEvent::PlayFromCellBeat { cell, phase_beats: 1.5 }));
    drain(&mut audio_rx);
    app.cur.pipc.pending_plugin_loads.clear();
    let q = app.global_launch_quantize();
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetGlobalQuantize(q)));
    let sent = drain(&mut audio_rx);
    let refire = sent.iter().rposition(|c| matches!(c, AudioCommand::BeginAtomic { .. })).expect("括りが無い");
    assert_eq!(bracketed(&sent[refire..], "預かった f"), (1, 3));
}

/// 1 つのパッドに割り当てた複数の発火は、まとめて 1 つの括りで送る (括りは入れ子にならない)。
/// 発火ごとに括ると、停止中に押した 2 つ目のセルが再生開始に乗り遅れうる。
#[test]
fn 一つのパッドに割り当てた複数の発火は_1_つの括りで送る() {
    use common::model::{BindingTarget, MidiBindInput, MidiBinding};
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 2, 1);
    put_cell(&mut app, 1, 0);
    put_cell(&mut app, 2, 0);
    let scene_id = app.cur.song_doc.song().scenes[0].id;
    app.edit_song(|song| {
        for track_id in [1, 2] {
            song.midi_bindings.push(MidiBinding {
                channel: 9,
                input: MidiBindInput::Note(36),
                legacy_controller: None,
                target: BindingTarget::LaunchCell { track_id, scene_id },
            });
        }
    });
    while audio_rx.try_recv().is_ok() {}

    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 36, velocity: 100 });
    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    let count = |f: fn(&AudioCommand) -> bool| sent.iter().filter(|c| f(c)).count();
    assert_eq!(count(|c| matches!(c, AudioCommand::BeginAtomic { .. })), 1, "{sent:?}");
    assert_eq!(count(|c| matches!(c, AudioCommand::EndAtomic { .. })), 1, "{sent:?}");
    let begin = sent.iter().position(|c| matches!(c, AudioCommand::BeginAtomic { .. })).unwrap();
    let end = sent.iter().position(|c| matches!(c, AudioCommand::EndAtomic { .. })).unwrap();
    let launches = |s: &[AudioCommand]| s.iter().filter(|c| matches!(c, AudioCommand::LaunchCell { .. })).count();
    assert_eq!(launches(&sent[begin..end]), 2, "2 つの発火が同じ括りに入る: {sent:?}");
    assert_eq!(launches(&sent), 2);
    assert!(sent[begin..end].iter().any(|c| matches!(c, AudioCommand::Play { .. })), "{sent:?}");
}

/// 再生中に撃ったときは Play を重ねて送らない (二重に送ると開始位置が戻る)。
#[test]
fn 再生中に撃っても_play_を重ねない() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    app.cur.transport.is_playing = true;
    while audio_rx.try_recv().is_ok() {}

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));

    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    assert!(!sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })), "Play は出ない: {sent:?}");
}

/// 別トラックのセルを選ぶと、インスペクタが見ているトラック (= カーソル) も
/// そのトラックへ動く。
///
/// 追従が無いと、インスペクタの上半分 (トラック名 / 色 / デバイスチェーン) が
/// **前のトラックのまま**で、下半分 (クリップ / ローンチ設定) だけ新しいセルに
/// なる = 2 つのトラックの情報が 1 画面に混ざる。アレンジのクリップ選択
/// (`select_clip`) は最初から追従していたので、ランチャーだけが非対称だった。
#[test]
fn 別トラックのセルを選ぶとカーソルトラックも追従する() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 3, 2);
    let first = put_cell(&mut app, 1, 0);
    let third = put_cell(&mut app, 3, 1);

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell: first,
        modifier: SelectModifier::Single,
        pane: LauncherPane::Band,
    }));
    assert_eq!(app.cursor_track_id(), Some(1), "選んだセルのトラックがカーソルになる");

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell: third,
        modifier: SelectModifier::Single,
        pane: LauncherPane::Band,
    }));
    assert_eq!(
        app.cursor_track_id(),
        Some(3),
        "別トラックのセルへ移ったらカーソルも移る (前のトラックが残らない)"
    );
}

/// シーン見出しをクリックすると列が選択され、**セルを 1 つも持たない列でも**
/// インスペクタがその列のフォローアクションを出せる。
///
/// 列の選択が無かった頃は、列のフォローアクションへ届く唯一の経路が
/// 「その列にセルを持つ行を選ぶ」だった = 空の列は設定不能だった。
#[test]
fn シーンを選ぶと列のフォローアクションが編集対象になる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 3);
    let empty_scene = app.cur.song_doc.song().scenes[2].id;

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectScene {
        scene_id: empty_scene,
        modifier: SelectModifier::Single,
    }));

    assert_eq!(app.cur.selection.selected_scene_ids, vec![empty_scene]);
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetSceneFollow {
        scene_ids: app.cur.selection.selected_scene_ids.clone(),
        edit: LaunchEdit::FollowEnabled(true),
    }));
    let scene = app
        .cur.song_doc
        .song()
        .scenes
        .iter()
        .find(|s| s.id == empty_scene)
        .expect("列は残っている");
    assert!(scene.follow.enabled, "セルの無い列にもフォローアクションを設定できる");
}

/// 列とセルの選択は排他。同じインスペクタ面 (ローンチ) を使うので、両方が
/// 非空だと「セルの設定」と「列の設定」が同時に出てどちらを触っているか
/// 分からなくなる。
#[test]
fn 列を選ぶとセルの選択は落ちその逆も同じ() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    let cell = put_cell(&mut app, 1, 0);
    let scene = app.cur.song_doc.song().scenes[1].id;

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell,
        modifier: SelectModifier::Single,
        pane: LauncherPane::Band,
    }));
    assert!(!app.cur.selection.selected_launcher_cells.is_empty(), "セルが選ばれている");

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectScene {
        scene_id: scene,
        modifier: SelectModifier::Single,
    }));
    assert_eq!(app.cur.selection.selected_scene_ids, vec![scene]);
    assert!(app.cur.selection.selected_launcher_cells.is_empty(), "列を選んだらセルの選択は落ちる");

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell,
        modifier: SelectModifier::Single,
        pane: LauncherPane::Band,
    }));
    assert!(app.cur.selection.selected_scene_ids.is_empty(), "セルを選んだら列の選択は落ちる");
}

/// 列を消したら、その列を指していた選択も一緒に落ちる
/// (残すとインスペクタが存在しない列の設定を出す)。
#[test]
fn 消えた列は選択からも落ちる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 2);
    let scene = app.cur.song_doc.song().scenes[1].id;
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectScene {
        scene_id: scene,
        modifier: SelectModifier::Single,
    }));

    app.handle_event(AppEvent::Launcher(LauncherEvent::DeleteScenes(vec![scene])));

    assert!(app.cur.selection.selected_scene_ids.is_empty(), "消えた列は選択に残らない");
}

/// 実体の無い列 (右側のプレースホルダ) を撃つのは「全行停止」なので、
/// **それで再生を始めない**。止めるつもりの操作が鳴り出すのは操作の意味が逆。
#[test]
fn 実体の無い列を撃っても再生は始まらない() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 2, 1);
    put_cell(&mut app, 1, 0);
    while audio_rx.try_recv().is_ok() {}
    assert!(!app.cur.transport.is_playing, "前提: 停止している");

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchBeyond { group: None, scene_index: 1, immediate: false }));

    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    assert!(
        !sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })),
        "全停止で Play を送らない: {sent:?}"
    );
    assert!(!app.cur.transport.is_playing, "全停止で再生が始まらない");
    assert_eq!(launcher_of(&app, 1), RowPlayback::LauncherStopped, "行は停止に落ちる");
}

/// 同じ行の隣り合う 2 セルを **まとめて 1 列ずらしても、どちらも消えない**。
///
/// `Track::put_session_clip` は落とし先の既存セルを捨てるので、move を 1 件ずつ
/// 「song から読んで置く」実装だと、先に置いた列 1→2 が **まだ動かしていない
/// 列 2 のセル**を潰し、その後の列 2→3 は読むものが無くて `continue` する
/// (= セルが 1 つ消滅する)。順序で回避しても逆方向のドラッグで再発するので、
/// 「置く側が song を読まない」形になっていることをここで押さえる。
#[test]
fn 隣り合うセルをまとめてずらしても消えない() {
    // ---- 右へ 1 列 (列 0,1 → 列 1,2) ----
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 3);
    let a = put_cell(&mut app, 1, 0);
    let b = put_cell(&mut app, 1, 1);

    move_cells(
        &mut app,
        LauncherRow::Track(1),
        &[(a, 1), (b, 2)],
        daw_gui::event_launcher::LauncherDropMode::Move,
    );

    assert_eq!(app.cur.song_doc.song().tracks[0].session_clips.len(), 2, "2 つとも残る");
    assert!(cell_at(&app, 1, 0).is_none(), "元の列 0 は空く");
    assert_eq!(cell_at(&app, 1, 1), Some(a), "A は列 1 へ (id も保つ)");
    assert_eq!(cell_at(&app, 1, 2), Some(b), "B は列 2 へ (id も保つ)");

    // ---- 左へ 1 列 (列 1,2 → 列 0,1) ----
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 3);
    let a = put_cell(&mut app, 1, 1);
    let b = put_cell(&mut app, 1, 2);

    move_cells(
        &mut app,
        LauncherRow::Track(1),
        &[(a, 0), (b, 1)],
        daw_gui::event_launcher::LauncherDropMode::Move,
    );

    assert_eq!(app.cur.song_doc.song().tracks[0].session_clips.len(), 2, "2 つとも残る");
    assert_eq!(cell_at(&app, 1, 0), Some(a), "A は列 0 へ");
    assert_eq!(cell_at(&app, 1, 1), Some(b), "B は列 1 へ");
    assert!(cell_at(&app, 1, 2).is_none(), "元の列 2 は空く");
}

/// `Ctrl` (リンクコピー) でも同じ — 上書きされる列のセルの複製が作れないと
/// **コピーが 1 つしかできない**。元セルは残るので、落とし先が元セルと重なる分は
/// 「ドロップは置き換え」で入れ替わる。
#[test]
fn 隣り合うセルのリンクコピーは_2_つとも作られる() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 3);
    let a = put_cell(&mut app, 1, 0);
    let b = put_cell(&mut app, 1, 1);

    move_cells(
        &mut app,
        LauncherRow::Track(1),
        &[(a, 1), (b, 2)],
        daw_gui::event_launcher::LauncherDropMode::CopyLinked,
    );

    assert_eq!(app.cur.song_doc.song().tracks[0].session_clips.len(), 3, "元 1 つ + 複製 2 つ");
    assert_eq!(cell_at(&app, 1, 0), Some(a), "元の A はその場に残る");
    assert!(cell_at(&app, 1, 2).is_some(), "B の複製が列 2 に出来る");
}

/// **セルを置けない行**にはどの口からも置けない。
///
/// 純粋なグループトラックは自分のクリップを鳴らさない (`Song::track_is_pure_group`)
/// ので、置いたセルは保存はされるのに
/// 永久に鳴らない。テンポ / 拍子レーンはランチャーが握ると量子化グリッドが
/// 自己参照する (`AutomationTarget::accepts_launcher_cells`)。
#[test]
fn セルを置けない行には作れない() {
    use common::model::{AutomationLane, AutomationTarget};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    app.edit_song(|song| {
        // track 1 を track 2 の親 = グループにする。
        song.tracks[1].parent_group_id = Some(1);
        // マスター行にテンポレーンを 1 本。
        song.song_lanes
            .push(AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::SongTempo, 120.0) });
    });
    app.cur.song_doc.mark_saved();

    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Track(1),
        scene_index: 0,
    }));
    assert!(
        app.cur.song_doc.song().tracks[0].session_clips.is_empty(),
        "グループトラックの行にセルは置けない"
    );

    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Lane(common::model::AutomationLaneKey {
            track: common::model::MASTER_TRACK_ID,
            lane: 1,
        }),
        scene_index: 0,
    }));
    assert!(
        app.cur.song_doc.song().song_lanes[0].session_clips.is_empty(),
        "テンポレーンの行にセルは置けない"
    );
    assert!(!app.cur.song_doc.is_dirty(), "置けないので `*` も立たない");
}

/// **パラアウトを展開した楽器兼バスは子を持つが、自分のセルを持てる。** engine は楽器までを
/// 先に走らせて自分のクリップ / セルを鳴らす (`TrackRole::GroupWithInstrument`)。
/// 「子を持つ = グループ行」と読むと、展開した瞬間に元トラックのセルが帯から消える。
#[test]
fn パラアウトを展開したトラックはセルを持てる() {
    use common::model::{AuxOutputRoute, Device, PluginInstance};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 1);
    app.edit_song(|song| {
        // track 1 の楽器の出力を track 2 へ送り、track 2 を子にする (= 展開の結果)。
        song.tracks[0].devices.push(Device::Plugin(PluginInstance {
            aux_outputs: vec![Some(AuxOutputRoute::to_track(2))],
            ..PluginInstance::with_ports(
                "test.inst".into(),
                common::plugin_format::PluginFormat::Clap,
                common::port_config::PortConfig::default(),
            )
        }));
        song.tracks[1].parent_group_id = Some(1);
    });

    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Track(1),
        scene_index: 0,
    }));
    assert_eq!(app.cur.song_doc.song().tracks[0].session_clips.len(), 1);
}

/// **オートメーション追従**: MIDI クリップをセルへ運ぶと、その窓に完全に入るオートメーション
/// クリップも同じ列のレーン行セルへ付いてくる (`plan_range_selection.md` §5 のランチャー版)。
/// 窓とぴったり同じ 1 つなら中身を共有したまま運ぶ、それ以外は窓全体を覆う 1 つの content に
/// 畳む (クリップの無い区間はレーン既定値)。
#[test]
fn クリップをセルへ運ぶとオートメーションが追従する() {
    use common::model::{
        AutomationClip, AutomationContent, AutomationCurve, AutomationLane, AutomationPoint,
        AutomationTarget, ClipKey, TrackBuiltinParam,
    };
    use daw_gui::event_launcher::{ArrangementClipRef, ClipToCellDrop, LauncherDropMode};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    app.ui_prefs.automation_follows_clips = true;
    let mut ids = (0, 0, 0, 0);
    app.edit_song(|song| {
        // MIDI クリップ [8, 12)。
        let mcid = song.alloc_content_id();
        song.clip_contents.insert(mcid, ClipContent::Midi(common::model::MidiContent::default()));
        song.tracks[0].clips.push(Clip {
            id: 1,
            content_id: mcid,
            start_beat: 8.0,
            length_beats: 4.0,
            ..Clip::default()
        });
        // 値 v の点 1 つを持つ automation content。
        let mk = |song: &mut common::model::Song, v: f64| {
            let mut c = AutomationContent::default();
            let id = c.alloc_point_id();
            c.points.push(AutomationPoint { id, time_beat: 0.0, value: v, curve: AutomationCurve::Linear });
            let cid = song.alloc_content_id();
            song.clip_contents.insert(cid, ClipContent::Automation(c));
            cid
        };
        let lane = |id: u32, p: TrackBuiltinParam, default: f64| AutomationLane {
            id,
            ..AutomationLane::new(AutomationTarget::TrackBuiltin(p), default)
        };
        // レーン A (既定 1.0): 窓の途中の 1 つ ([9, 11) 値 0.5) と、窓の外の 1 つ ([0, 4))。
        let a_in = mk(song, 0.5);
        let a_out = mk(song, 0.3);
        let mut lane_a = lane(1, TrackBuiltinParam::Volume, 1.0);
        lane_a.clips.push(AutomationClip { id: 1, start_beat: 0.0, length_beats: 4.0, content_id: a_out, ..AutomationClip::default() });
        lane_a.clips.push(AutomationClip { id: 2, start_beat: 9.0, length_beats: 2.0, content_id: a_in, ..AutomationClip::default() });
        // レーン B (既定 0.0): 窓の中に 2 つ ([8, 10) 値 0.2、[10, 12) 値 0.8)。
        let b1 = mk(song, 0.2);
        let b2 = mk(song, 0.8);
        let mut lane_b = lane(2, TrackBuiltinParam::Pan, 0.0);
        lane_b.clips.push(AutomationClip { id: 1, start_beat: 8.0, length_beats: 2.0, content_id: b1, ..AutomationClip::default() });
        lane_b.clips.push(AutomationClip { id: 2, start_beat: 10.0, length_beats: 2.0, content_id: b2, ..AutomationClip::default() });
        // レーン C: 窓とぴったり同じ 1 つ ([8, 12))。
        let c1 = mk(song, 0.7);
        let mut lane_c = lane(3, TrackBuiltinParam::Mute, 0.0);
        lane_c.clips.push(AutomationClip { id: 1, start_beat: 8.0, length_beats: 4.0, content_id: c1, ..AutomationClip::default() });
        song.tracks[0].automation_lanes.push(lane_a);
        song.tracks[0].automation_lanes.push(lane_b);
        song.tracks[0].automation_lanes.push(lane_c);
        ids = (a_in, b1, b2, c1);
    });

    app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells {
        drops: vec![ClipToCellDrop {
            from: ArrangementClipRef::Track(ClipKey { track_id: 1, clip_id: 1 }),
            span: (8.0, 12.0),
            to_row: LauncherRow::Track(1),
            to_scene_index: 0,
        }],
        mode: LauncherDropMode::Move,
    }));

    let song = app.cur.song_doc.song();
    let scene = song.scenes[0].id;
    let track = &song.tracks[0];
    assert_eq!(track.session_clips.len(), 1, "MIDI のセルが出来る");
    // セルの中身を窓の先頭からの拍 t で評価する。
    let value_at = |cell: &common::model::SessionAutomationClip, t: f64| -> f64 {
        let Some(ClipContent::Automation(a)) = song.clip_contents.get(&cell.clip.content_id) else {
            panic!("content が無い")
        };
        let range = common::model::ParamRange::Linear { lo: 0.0, hi: 2.0 };
        common::automation::evaluate_clip(a, range, cell.clip.song_to_content_beat(t))
    };
    // レーン A: 窓の途中から始まるので窓全体 [0, 4) を覆う content に畳む。
    // クリップの無い区間 ([0,1) / [3,4)) はレーン既定値 1.0、[1,3) は 0.5。
    let lane_a = &track.automation_lanes[0];
    assert_eq!(lane_a.session_clips.len(), 1, "レーン A のセル");
    let cell_a = &lane_a.session_clips[0];
    assert_eq!(cell_a.scene_id, scene);
    assert!((cell_a.clip.start_beat).abs() < 1e-9 && (cell_a.clip.length_beats - 4.0).abs() < 1e-9);
    assert_ne!(cell_a.clip.content_id, ids.0, "畳んだ中身は新規");
    assert!((value_at(cell_a, 0.5) - 1.0).abs() < 1e-9, "手前は既定値: {}", value_at(cell_a, 0.5));
    assert!((value_at(cell_a, 1.5) - 0.5).abs() < 1e-9, "クリップの中: {}", value_at(cell_a, 1.5));
    assert!((value_at(cell_a, 3.5) - 1.0).abs() < 1e-9, "後ろは既定値: {}", value_at(cell_a, 3.5));
    assert_eq!(lane_a.clips.len(), 1, "窓の外のクリップだけ残る (Move)");
    assert!((lane_a.clips[0].start_beat - 0.0).abs() < 1e-9);
    // レーン B: 2 つ → 1 つの content に畳む。値は元の曲線どおり。
    let lane_b = &track.automation_lanes[1];
    assert_eq!(lane_b.session_clips.len(), 1, "レーン B のセル");
    let cell_b = &lane_b.session_clips[0];
    assert!((cell_b.clip.length_beats - 4.0).abs() < 1e-9);
    assert!(cell_b.clip.content_id != ids.1 && cell_b.clip.content_id != ids.2, "畳んだ中身は新規");
    assert!((value_at(cell_b, 0.5) - 0.2).abs() < 1e-9, "前半は 0.2: {}", value_at(cell_b, 0.5));
    assert!((value_at(cell_b, 1.99) - 0.2).abs() < 1e-9, "前半の末尾まで 0.2: {}", value_at(cell_b, 1.99));
    assert!((value_at(cell_b, 2.5) - 0.8).abs() < 1e-9, "後半は 0.8: {}", value_at(cell_b, 2.5));
    assert!(lane_b.clips.is_empty(), "Move なので元は消える");
    // レーン C: 窓とぴったり同じ 1 つ → 中身は共有 (リンク)。
    let lane_c = &track.automation_lanes[2];
    assert_eq!(lane_c.session_clips.len(), 1, "レーン C のセル");
    assert_eq!(lane_c.session_clips[0].clip.content_id, ids.3, "ぴったり同じ 1 つは中身を共有");
    assert!(lane_c.clips.is_empty(), "Move なので元は消える");
}

/// **初めて開くセルはピアノロールを auto-fit する** (アレンジのクリップと同じ、`X` の機能)。
/// 2 度目以降は記憶した view を復元する (選ぶたびに飛ばない)。
#[test]
fn セルを初めて開くとピアノロールがノートにフィットする() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    let LauncherCellKey::Track(key) = cell else { panic!("トラック行のセル") };
    // fit はグリッド寸法が要る (無いと保留フラグだけ立つ)。前フレームの描画値を模す。
    app.cur.peph.last_pianoroll_grid_size = (800.0, 400.0);
    app.cur.selection.selected_launcher_cells.clear();
    assert!(!app.cur.view.look.piano_roll_views.contains_key(&key), "前提: まだ view の記憶が無い");

    app.handle_event(AppEvent::Launcher(LauncherEvent::OpenCellEditor(cell)));
    let first = app.cur.view.look.piano_roll_views.get(&key).copied().expect("初回は fit して view を記憶する");

    // view を動かしてから選び直しても飛ばない (記憶を復元)。
    app.cur.view.look.piano_roll_views.get_mut(&key).expect("view").scroll_beat += 7.0;
    app.handle_event(AppEvent::Launcher(LauncherEvent::OpenCellEditor(cell)));
    let second = app.cur.view.look.piano_roll_views.get(&key).copied().expect("view");
    assert!((second.scroll_beat - (first.scroll_beat + 7.0)).abs() < 1e-9, "2 度目は fit し直さない");
}

/// 追従 OFF なら MIDI のセルだけが出来て、レーンには触らない。
#[test]
fn 追従_off_ならオートメーションはセルへ運ばない() {
    use common::model::{AutomationClip, AutomationLane, AutomationTarget, ClipKey, TrackBuiltinParam};
    use daw_gui::event_launcher::{ArrangementClipRef, ClipToCellDrop, LauncherDropMode};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    app.ui_prefs.automation_follows_clips = false;
    app.edit_song(|song| {
        let mcid = song.alloc_content_id();
        song.clip_contents.insert(mcid, ClipContent::Midi(common::model::MidiContent::default()));
        song.tracks[0].clips.push(Clip { id: 1, content_id: mcid, start_beat: 8.0, length_beats: 4.0, ..Clip::default() });
        let acid = song.alloc_content_id();
        song.clip_contents.insert(acid, ClipContent::default());
        let mut lane = AutomationLane {
            id: 1,
            ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0)
        };
        lane.clips.push(AutomationClip { id: 1, start_beat: 8.0, length_beats: 4.0, content_id: acid, ..AutomationClip::default() });
        song.tracks[0].automation_lanes.push(lane);
    });
    app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells {
        drops: vec![ClipToCellDrop {
            from: ArrangementClipRef::Track(ClipKey { track_id: 1, clip_id: 1 }),
            span: (8.0, 12.0),
            to_row: LauncherRow::Track(1),
            to_scene_index: 0,
        }],
        mode: LauncherDropMode::Move,
    }));
    let lane = &app.cur.song_doc.song().tracks[0].automation_lanes[0];
    assert!(lane.session_clips.is_empty(), "追従 OFF ではレーンのセルは作らない");
    assert_eq!(lane.clips.len(), 1, "レーンのクリップもそのまま");
}

/// クリップと一緒に、オートメーションを同じトラックの別のレーンへ運ぶ。付いて動く設定でも、元のレーンや行き先のレーンにあった
/// オートメーションが、運んだものの代わりにセルへ入らない。
#[test]
fn 行き先のあるオートメーションはクリップに付いて動かない() {
    use common::model::{AutomationClip, AutomationClipKey, AutomationLane, AutomationLaneKey, AutomationTarget, ClipKey, TrackBuiltinParam};
    use daw_gui::event_launcher::{ArrangementClipRef, ClipToCellDrop, LauncherDropMode};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    app.ui_prefs.automation_follows_clips = true;
    let mut carried = 0;
    app.edit_song(|song| {
        let content_id = song.alloc_content(ClipContent::Midi(common::model::MidiContent::default()), String::new());
        song.tracks[0].clips.push(Clip { id: 1, content_id, length_beats: 4.0, ..Clip::default() });
        for id in 1..=2 {
            let content_id = song.alloc_content(ClipContent::Automation(common::model::AutomationContent::default()), String::new());
            let clips = vec![AutomationClip { id: 1, length_beats: 4.0, content_id, ..AutomationClip::default() }];
            let lane = AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Pan), 0.0);
            song.tracks[0].automation_lanes.push(AutomationLane { id, clips, ..lane });
            if id == 1 {
                carried = content_id;
            }
        }
    });
    let lane = |lane| LauncherRow::Lane(AutomationLaneKey { track: 1, lane });
    let drop = |from, to_row| ClipToCellDrop { from, span: (0.0, 4.0), to_row, to_scene_index: 0 };
    let drops = vec![
        drop(ArrangementClipRef::Track(ClipKey { track_id: 1, clip_id: 1 }), LauncherRow::Track(1)),
        drop(ArrangementClipRef::Lane(AutomationClipKey { track: 1, lane: 1, clip: 1 }), lane(2)),
    ];
    app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells { drops, mode: LauncherDropMode::Move }));
    let track = &app.cur.song_doc.song().tracks[0];
    assert_eq!(track.session_clips.len(), 1);
    let cells = |lane: usize| track.automation_lanes[lane].session_clips.iter().map(|c| c.clip.content_id).collect::<Vec<_>>();
    assert_eq!((cells(0), cells(1)), (vec![], vec![carried]));
    assert!(track.automation_lanes[0].clips.is_empty(), "運んだ分は元のレーンから抜ける");
    assert_eq!(track.automation_lanes[1].clips.len(), 1, "行き先のレーンにあった分はアレンジに残る");
}

/// クリップより短いオートメーションを別のトラックのセルへ運ぶと、クリップの無い区間は行き先のレーンの既定値で鳴る。色と名前は残る。
#[test]
fn 運んだオートメーションの隙間は行き先のレーンの既定値になる() {
    use common::automation::evaluate_clip;
    use common::model::{
        AutomationClip, AutomationClipKey, AutomationContent, AutomationCurve, AutomationLane, AutomationLaneKey, AutomationPoint,
        AutomationTarget, TrackBuiltinParam,
    };
    use daw_gui::event_launcher::{ArrangementClipRef, ClipToCellDrop, LauncherDropMode};
    for mode in [LauncherDropMode::Move, LauncherDropMode::CopyLinked] {
        let (mut app, _a, _p) = build_app();
        seed(&mut app, 2, 1);
        let volume = AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume);
        app.edit_song(|song| {
            let point = AutomationPoint { id: 1, time_beat: 0.0, value: 0.6, curve: AutomationCurve::Hold };
            let content = AutomationContent { points: vec![point], next_point_id: 2 };
            let content_id = song.alloc_content(ClipContent::Automation(content), "うねり".into());
            let clip = AutomationClip { id: 1, start_beat: 2.0, length_beats: 4.0, content_id, color: Some([0.1, 0.2, 0.3]), ..AutomationClip::default() };
            for (track, default) in [(0, 1.0), (1, 0.3)] {
                song.tracks[track].automation_lanes.push(AutomationLane { id: 1, ..AutomationLane::new(volume.clone(), default) });
            }
            song.tracks[0].automation_lanes[0].clips.push(clip);
        });
        for (track, want) in [(1, 1.0), (2, 0.3)] {
            let from = ArrangementClipRef::Lane(AutomationClipKey { track: 1, lane: 1, clip: 1 });
            let to_row = LauncherRow::Lane(AutomationLaneKey { track, lane: 1 });
            let drops = vec![ClipToCellDrop { from, span: (0.0, 8.0), to_row, to_scene_index: 0 }];
            app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells { drops, mode }));
            let song = app.cur.song_doc.song();
            let track = song.track_by_id(track).unwrap();
            let cell = &track.automation_lanes[0].session_clips[0].clip;
            let ClipContent::Automation(content) = &song.clip_contents[&cell.content_id] else { panic!("オートメーション") };
            let range = common::automation::target_range(&volume, None);
            let heard = [1.0, 4.0, 7.0].map(|beat| evaluate_clip(content, range, beat));
            assert_eq!(heard, [want, 0.6, want], "{mode:?} トラック {}", track.id);
            assert_eq!((cell.length_beats, cell.color, song.content_name(cell.content_id)), (8.0, Some([0.1, 0.2, 0.3]), "うねり"));
            if mode == LauncherDropMode::Move {
                app.handle_event(AppEvent::Undo);
            }
        }
    }
}

/// アレンジの**オートメーションクリップ**もレーン行のセルへ落とせる (MIDI / オーディオと
/// 同じ `DropClipsToCells` の口)。モデルと engine はレーン行のセルを持てるのに、drop の
/// 経路だけが `ClipKey` しか運べず、レーンのクリップは帯へ持ち込めなかった。
#[test]
fn オートメーションクリップをレーン行のセルへ落とせる() {
    use common::model::{
        AutomationClip, AutomationClipKey, AutomationLane, AutomationLaneKey, AutomationTarget,
        TrackBuiltinParam,
    };
    use daw_gui::event_launcher::{ArrangementClipRef, ClipToCellDrop, LauncherDropMode};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    let mut cid = 0;
    app.edit_song(|song| {
        cid = song.alloc_content_id();
        song.clip_contents.insert(cid, ClipContent::default());
        let mut lane = AutomationLane {
            id: 1,
            ..AutomationLane::new(AutomationTarget::TrackBuiltin(TrackBuiltinParam::Volume), 1.0)
        };
        lane.clips.push(AutomationClip {
            id: 5,
            start_beat: 8.0,
            length_beats: 4.0,
            content_id: cid,
            ..AutomationClip::default()
        });
        song.tracks[0].automation_lanes.push(lane);
    });
    let lane_key = AutomationLaneKey { track: 1, lane: 1 };

    app.handle_event(AppEvent::Launcher(LauncherEvent::DropClipsToCells {
        drops: vec![ClipToCellDrop {
            from: ArrangementClipRef::Lane(AutomationClipKey { track: 1, lane: 1, clip: 5 }),
            span: (8.0, 12.0),
            to_row: LauncherRow::Lane(lane_key),
            to_scene_index: 0,
        }],
        mode: LauncherDropMode::Move,
    }));

    let song = app.cur.song_doc.song();
    let lane = &song.tracks[0].automation_lanes[0];
    assert_eq!(lane.session_clips.len(), 1, "レーン行の列 0 にセルが出来る");
    assert!(lane.clips.is_empty(), "移動なので元のクリップはレーンから消える");
    let cell = &lane.session_clips[0];
    assert_eq!(cell.scene_id, song.scenes[0].id);
    assert_eq!(cell.clip.start_beat, 0.0, "セルは先頭から鳴らす");
    assert_eq!(cell.clip.length_beats, 4.0, "長さは持ち込む");
    assert_eq!(cell.clip.content_id, cid, "素の移動は中身を共有したまま");
    assert!(
        app.live_launcher_cells().iter().any(|c| matches!(
            c,
            LauncherCellKey::Lane(k) if k.track == 1 && k.lane == 1 && k.clip == cell.clip.id
        )),
        "落としたセルが選択される"
    );
}

/// 列の連鎖の起点 (`Song.last_launched_scene_id`) は **ユーザーが撃った列だけ**を
/// 覚え、全停止 / 全行アレンジ復帰で降りる。engine の `seed_from_song` が
/// 停止 → 再生 / 書き出しのたびにここからシーンのフォローアクションを arm し直すので、
/// 残したままだと「全部止めたのに書き出すと鳴り出す」になる (§1.4 / Q9)。
#[test]
fn 撃った列だけが連鎖の起点として残る() {
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 2, 2);
    put_cell(&mut app, 1, 0);
    let scene = app.cur.song_doc.song().scenes[0].id;
    assert_eq!(app.cur.song_doc.song().last_launched_scene_id, 0, "前提: まだ撃っていない");

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchScene {
        scene_id: scene,
        pressed: true,
        immediate: false,
    }));
    assert_eq!(app.cur.song_doc.song().last_launched_scene_id, scene, "撃った列が起点になる");

    app.handle_event(AppEvent::Launcher(LauncherEvent::StopAllRows { immediate: false }));
    assert_eq!(app.cur.song_doc.song().last_launched_scene_id, 0, "全停止で起点は降りる");

    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchScene {
        scene_id: scene,
        pressed: true,
        immediate: false,
    }));
    app.handle_event(AppEvent::Launcher(LauncherEvent::AllToArranger));
    assert_eq!(
        app.cur.song_doc.song().last_launched_scene_id,
        0,
        "全行アレンジ復帰でも起点は降りる"
    );
}

/// **セル面は 1 面**: トラック行のセルとオートメーションレーン行のセルを一緒に
/// 選んで `Delete` すると、両方消える。
///
/// 以前はレーン行のセルだけアレンジの automation クリップ集合 / 面タグ
/// (`AutomationClips`) に相乗りしていたため、両方を選ぶと last-wins が片方を
/// 捨て、**選んだうちの半分しか消えない**。画面上は選択リングが両方に出るので
/// 「消えなかった」に気付けない = 静かに壊れる形。
#[test]
fn 両方の行のセルを選んだ_delete_は両方消す() {
    use common::model::{AutomationLane, AutomationLaneKey, AutomationTarget};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 2);
    app.edit_song(|song| {
        song.tracks[0]
            .automation_lanes
            .push(AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume), 0.0) });
    });
    let lane = AutomationLaneKey { track: 1, lane: 1 };

    let track_cell = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Lane(lane),
        scene_index: 1,
    }));
    let lane_cell = app
        .cell_in_row_at_scene(LauncherRow::Lane(lane), app.cur.song_doc.song().scenes[1].id)
        .expect("レーン行にセルが出来ている");

    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell: track_cell,
        modifier: SelectModifier::Single,
        pane: LauncherPane::Band,
    }));
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell: lane_cell,
        modifier: SelectModifier::Toggle,
        pane: LauncherPane::Band,
    }));
    assert_eq!(app.selected_launcher_cells().len(), 2, "2 つとも選択の対象になっている");

    app.delete_current_surface(false);
    assert!(
        app.cur.song_doc.song().tracks[0].session_clips.is_empty(),
        "トラック行のセルが消えている"
    );
    assert!(
        app.cur.song_doc.song().tracks[0].automation_lanes[0].session_clips.is_empty(),
        "オートメーションレーン行のセルも同じ Delete で消えている"
    );
}

/// アレンジで範囲を引いたらセル選択は降り、エディタ内 (鍵盤行) の範囲では降りない。
///
/// オブジェクト選択は常に 1 面だけ (r.md #90 / `drop_cell_selection_if_arrangement`)。
/// 一方、ピアノロールでノートを選んだだけの範囲は「アレンジの面を選ぶ操作」ではない
/// ので、**セルを開いたままその中を編集できる**。 ここを一緒くたにすると、セルを
/// 開いた直後にピアノロール内をクリックしただけでエディタが空になる。
#[test]
fn アレンジの範囲はセル選択を降ろしエディタ内の範囲は降ろさない() {
    use common::model::{AutomationLane, AutomationLaneKey, AutomationTarget};
    let (mut app, _a, _p) = build_app();
    seed(&mut app, 1, 1);
    app.edit_song(|song| {
        song.tracks[0]
            .automation_lanes
            .push(AutomationLane { id: 1, ..AutomationLane::new(AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume), 0.0) });
    });
    let lane = AutomationLaneKey { track: 1, lane: 1 };
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell {
        row: LauncherRow::Lane(lane),
        scene_index: 0,
    }));
    let lane_cell = app
        .cell_in_row_at_scene(LauncherRow::Lane(lane), app.cur.song_doc.song().scenes[0].id)
        .expect("レーン行にセルが出来ている");
    app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell {
        cell: lane_cell,
        modifier: SelectModifier::Single,
        pane: LauncherPane::Band,
    }));

    // 鍵盤行だけの範囲 (= ピアノロールでノートを選んだ状態) では降りない。
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 0.0,
        end_beat: 1.0,
        lanes: vec![common::model::LaneRef::KeyTrack {
            clip: common::model::ClipKey { track_id: 1, clip_id: 1 },
            pitch: 60,
        }],
    });
    assert_eq!(
        app.cur.selection.selected_launcher_cells,
        vec![lane_cell],
        "エディタ内の行だけの範囲ではセルの選択は残る"
    );

    // アレンジのレーン行に範囲を引いたら降りる。
    app.handle_event(AppEvent::SetTimeSelection {
        start_beat: 8.0,
        end_beat: 16.0,
        lanes: vec![common::model::LaneRef::Automation(lane)],
    });
    assert!(
        app.cur.selection.selected_launcher_cells.is_empty(),
        "アレンジの範囲を引いたらセルの選択は降りる"
    );
}

/// r.md #118: Shift+Space (停止点からの再開) は `PlayContinue` を送る。 engine はこれで
/// ランチャーの再シードを飛ばし、 鳴っていたセルを頭出しせず続きから鳴らす。 普通の
/// Space は `Play` のまま (= セルは頭から)。
#[test]
fn 停止点からの再開はセルを頭出ししない() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    let cell = put_cell(&mut app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    // engine が走り出して 9 拍目で止まったのを観測する。
    app.handle_event(AppEvent::Tick { project: app.pk(), samples: 0, beat: 0.0, preroll: 0, playing: true, recording_live: false });
    app.cur.transport.playhead_beat = Some(9.0);
    app.handle_event(AppEvent::Tick { project: app.pk(), samples: 0, beat: 0.0, preroll: 0, playing: false, recording_live: false });
    while audio_rx.try_recv().is_ok() {}

    app.handle_event(AppEvent::PlayContinue);

    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    assert!(
        sent.iter().any(|c| matches!(c, AudioCommand::PlayContinue { project: _ })),
        "停止点からの再開は PlayContinue: {sent:?}"
    );
    assert!(!sent.iter().any(|c| matches!(c, AudioCommand::Play { .. })), "Play は出ない: {sent:?}");
}

/// r.md #161 のテスト用: 行 1 の列 0 にセルを置いて、そのフォローアクションを有効にする。
fn put_follow_cell(app: &mut AppData) -> LauncherCellKey {
    let cell = put_cell(app, 1, 0);
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetLaunchSettings {
        cells: vec![cell],
        edit: LaunchEdit::FollowEnabled(true),
    }));
    cell
}

/// engine へ送った「フォローアクションの全体 on/off」を順に取り出す (他の命令は捨てる)。
fn follow_enabled_cmds(rx: &mut UnboundedReceiver<AudioCommand>) -> Vec<bool> {
    let mut v = Vec::new();
    while let Ok(c) = rx.try_recv() {
        if let AudioCommand::SetFollowActionsEnabled { enabled, .. } = c {
            v.push(enabled);
        }
    }
    v
}

/// r.md #161: フォローアクションの全体 on/off は **聴き方の都合**。engine へ命令 1 本を送るだけで、
/// `*` も undo も子プロセスへの Song の sync も動かさない (Song を書かない)。
#[test]
fn フォローアクションの全体切り替えは_song_を書かない() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    put_follow_cell(&mut app);
    app.cur.song_doc.mark_saved();
    let (depth, sync, edit) =
        (app.cur.song_doc.undo_depth(), app.cur.song_doc.sync_epoch(), app.cur.song_doc.edit_epoch());
    while audio_rx.try_recv().is_ok() {}
    assert!(app.follow_actions_enabled(), "既定は on");

    app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(false)));
    assert!(!app.follow_actions_enabled());
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(true)));
    assert!(app.follow_actions_enabled());

    assert_eq!(follow_enabled_cmds(&mut audio_rx), vec![false, true]);
    assert!(!app.cur.song_doc.is_dirty(), "`*` は立たない");
    assert_eq!(app.cur.song_doc.undo_depth(), depth, "undo に積まない");
    assert_eq!(
        (app.cur.song_doc.sync_epoch(), app.cur.song_doc.edit_epoch()),
        (sync, edit),
        "Song は書いていない"
    );
}

/// 有効なフォローアクションが 1 つも無いプロジェクトでは切り替えるものが無い (ボタンはグレー表示) ので
/// off にできない。列のフォローアクションでも「ある」に数える。
#[test]
fn フォローアクションが無ければ全体_off_にできない() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    put_cell(&mut app, 1, 0);
    while audio_rx.try_recv().is_ok() {}
    assert!(!app.cur.song_doc.song().has_follow_actions());

    app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(false)));
    assert!(app.follow_actions_enabled(), "切り替わらない");
    assert!(follow_enabled_cmds(&mut audio_rx).is_empty(), "engine へも送らない");

    let scene_id = app.cur.song_doc.song().scenes[0].id;
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetSceneFollow {
        scene_ids: vec![scene_id],
        edit: LaunchEdit::FollowEnabled(true),
    }));
    assert!(app.cur.song_doc.song().has_follow_actions(), "列のフォローアクションも数える");
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(false)));
    assert!(!app.follow_actions_enabled());
    assert_eq!(follow_enabled_cmds(&mut audio_rx), vec![false]);

    // off のまま最後のフォローアクションを消す (ボタンはグレー) → on へ戻すほうは受ける。断ると「見えない off」が
    // 残り、後で足したフォローアクションが黙って発火しない。
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetSceneFollow {
        scene_ids: vec![scene_id],
        edit: LaunchEdit::FollowEnabled(false),
    }));
    assert!(!app.cur.song_doc.song().has_follow_actions());
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(true)));
    assert!(app.follow_actions_enabled(), "グレーの間でも on へは戻せる");
    assert_eq!(follow_enabled_cmds(&mut audio_rx), vec![true]);
}

/// MIDI 割り当て: Learn したパッドを押すたびに全体 on/off が切り替わる (割り当てそのものは Song に載る)。
#[test]
fn midi_learn_したノートでフォローアクションの全体_on_off_を切り替える() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    put_follow_cell(&mut app);
    app.handle_event(AppEvent::Launcher(LauncherEvent::StartLearn(
        common::model::BindingTarget::ToggleFollowActions,
    )));
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 40, velocity: 100 });
    assert_eq!(app.launcher_bindings().len(), 1, "Learn 中の 1 打で bind される");
    assert!(app.follow_actions_enabled(), "bind した打鍵では切り替えない");
    while audio_rx.try_recv().is_ok() {}

    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 40, velocity: 100 });
    assert!(!app.follow_actions_enabled(), "1 打目で off");
    app.handle_event(AppEvent::MidiNoteOff { at_ns: 0, channel: 9, pitch: 40 });
    assert!(!app.follow_actions_enabled(), "離しても切り替えない");
    app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 9, pitch: 40, velocity: 100 });
    assert!(app.follow_actions_enabled(), "2 打目で on");
    assert_eq!(follow_enabled_cmds(&mut audio_rx), vec![false, true]);
}

/// 状態はプロジェクト (タブ) ごと。engine を作り直したら (既定は on)、off にしているタブだけ送り直す
/// — 送らないと GUI のボタンは off なのにフォローアクションが発火する。
#[test]
fn engine_を作り直したら_off_のタブだけフォローアクションの全体_off_を送り直す() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 1, 1);
    put_follow_cell(&mut app);
    let off_tab = app.pk();
    app.handle_event(AppEvent::Launcher(LauncherEvent::SetFollowActionsEnabled(false)));
    app.handle_event(AppEvent::Tab(daw_gui::event_tabs::TabEvent::New));
    let on_tab = app.pk();
    assert!(app.follow_actions_enabled(), "新しいタブは on (状態はタブごと)");
    while audio_rx.try_recv().is_ok() {}

    app.restore_tabs_after_respawn(common::protocol::ChildKind::Audio);

    let mut sent = Vec::new();
    while let Ok(c) = audio_rx.try_recv() {
        sent.push(c);
    }
    let follow: Vec<_> = sent
        .iter()
        .filter_map(|c| match c {
            AudioCommand::SetFollowActionsEnabled { project, enabled } => Some((*project, *enabled)),
            _ => None,
        })
        .collect();
    assert_eq!(follow, vec![(off_tab, false)], "off のタブだけ送り直す: {sent:?}");
    let pos = |pred: &dyn Fn(&AudioCommand) -> bool| sent.iter().position(pred);
    let open = pos(&|c| matches!(c, AudioCommand::OpenProject { project } if *project == off_tab)).expect("OpenProject");
    let set = pos(&|c| matches!(c, AudioCommand::SetFollowActionsEnabled { .. })).expect("送り直し");
    assert!(open < set, "slot を開いた後に送る: {sent:?}");
    assert_eq!(app.pk(), on_tab, "アクティブなタブは元のまま");
    assert!(app.follow_actions_enabled());
}

/// r.md #164: Shift+click の長方形は **クリックした面の並び**で解く。マスターのレーンはランチャー帯では
/// 先頭 (一番上)、Mixer の格子では末尾 (シーンの列の左隣) に居るので、同じ 2 セルを挟んでも選ばれる行が違う。
/// 帯の並びで Mixer の範囲を解くと、画面で挟んでいない T1 が選ばれ T3 が漏れる (続く Delete が見ていない
/// セルを消す)。
#[test]
fn 範囲選択はクリックした面の並びで解く_マスターのレーンは帯で先頭_mixerで末尾() {
    let (mut app, _audio_rx, _plugin_rx) = build_app();
    seed(&mut app, 3, 1);
    let mut lane_id = None;
    app.edit_song(|song| {
        let lane = common::model::AutomationLane::new(
            common::model::AutomationTarget::TrackBuiltin(common::model::TrackBuiltinParam::Volume),
            1.0,
        );
        lane_id = song.push_lane(common::model::MASTER_TRACK_ID, lane);
    });
    app.cur.view.look.master_row_automation_expanded = true;
    let master_row = LauncherRow::Lane(common::model::AutomationLaneKey {
        track: common::model::MASTER_TRACK_ID,
        lane: lane_id.expect("マスターのレーン"),
    });
    let tracks: Vec<LauncherCellKey> = (1..=3).map(|t| put_cell(&mut app, t, 0)).collect();
    app.handle_event(AppEvent::Launcher(LauncherEvent::CreateCell { row: master_row, scene_index: 0 }));
    let scene_id = app.cur.song_doc.song().scenes[0].id;
    let master = app.cell_in_row_at_scene(master_row, scene_id).expect("マスターのレーンのセル");

    let range_from_t2_to_master = |app: &mut AppData, pane: LauncherPane| {
        for (cell, modifier) in [(tracks[1], SelectModifier::Single), (master, SelectModifier::RangeFromAnchor)] {
            app.handle_event(AppEvent::Launcher(LauncherEvent::SelectCell { cell, modifier, pane }));
        }
        let mut got = app.cur.selection.selected_launcher_cells.clone();
        got.sort_by_key(|k| format!("{k:?}"));
        got
    };
    let sorted = |mut v: Vec<LauncherCellKey>| {
        v.sort_by_key(|k| format!("{k:?}"));
        v
    };
    assert_eq!(
        range_from_t2_to_master(&mut app, LauncherPane::Mixer),
        sorted(vec![tracks[1], tracks[2], master]),
        "Mixer: T2 から右端のマスターのレーンまで = T2 / T3 / マスター"
    );
    assert_eq!(
        range_from_t2_to_master(&mut app, LauncherPane::Band),
        sorted(vec![master, tracks[0], tracks[1]]),
        "帯: 一番上のマスターのレーンから T2 まで = マスター / T1 / T2"
    );
}

/// まとめセルを撃つと、孫まで含む子孫のセルを 1 つに括って撃ち、その列が空の子孫は止める。入れ子のグループ自身・
/// 無関係な行・無効なトラックには触らない。停止中に撃った Toggle のセルも、先に鳴り出したほかのセルに釣られて止まらない。
#[test]
fn まとめセルは子孫を一斉に撃ち空の子は止める() {
    let (mut app, mut audio_rx, _p) = build_app();
    seed(&mut app, 7, 2);
    let (a, b) = (put_cell(&mut app, 2, 0), put_cell(&mut app, 4, 0));
    put_cell(&mut app, 6, 0);
    app.edit_song(|song| {
        // 1 = グループ (2 / 3 = グループ (4) / 5 = 空 / 6 = 無効)、7 = 無関係。
        for (id, parent) in [(2, 1), (3, 1), (4, 3), (5, 1), (6, 1)] {
            song.track_by_id_mut(id).unwrap().parent_group_id = Some(parent);
        }
        song.track_by_id_mut(6).unwrap().enabled = false;
        for t in [2, 4] {
            song.track_by_id_mut(t).unwrap().session_clips[0].launch.mode = common::model::LaunchMode::Toggle;
        }
    });
    // 前に撃って止めた後の形 (engine の走行状態は停止で消えない)。
    for cell in [a, b] {
        app.handle_event(AppEvent::Launcher(LauncherEvent::LaunchCell { cell, pressed: true, immediate: false }));
    }
    app.cur.transport.is_playing = false;
    while audio_rx.try_recv().is_ok() {}

    let scene_id = app.cur.song_doc.song().scenes[0].id;
    let fire = LauncherEvent::LaunchGroup { group: 1, scene_id, pressed: true, immediate: true };
    app.handle_event(AppEvent::Launcher(fire));
    for cell in [a, b] {
        assert_eq!(app.cur.song_doc.song().track_by_id(cell.row().track_id()).unwrap().launcher, RowPlayback::Launcher { clip_id: cell.clip_id() });
    }
    assert_eq!(launcher_of(&app, 5), RowPlayback::LauncherStopped, "空の子は止まる");
    for id in [1, 3, 6, 7] {
        assert_eq!(launcher_of(&app, id), RowPlayback::Arranger, "行 {id} は触らない");
    }
    let sent: Vec<AudioCommand> = std::iter::from_fn(|| audio_rx.try_recv().ok()).collect();
    let at = |f: &dyn Fn(&AudioCommand) -> bool| sent.iter().enumerate().filter(|(_, c)| f(c)).map(|(i, _)| i).collect::<Vec<_>>();
    let begin = at(&|c| matches!(c, AudioCommand::BeginAtomic { .. }));
    let end = at(&|c| matches!(c, AudioCommand::EndAtomic { .. }));
    assert_eq!((begin.len(), end.len()), (1, 1), "1 つの括り: {sent:?}");
    let play = at(&|c| matches!(c, AudioCommand::Play { .. }));
    let fired = at(&|c| {
        matches!(
            c,
            AudioCommand::LaunchCell { press: CellPress::Fire, immediate: true, .. } | AudioCommand::StopRow { immediate: true, .. }
        )
    });
    assert_eq!(fired.len(), 3, "2 つ撃って 1 つ止める。Alt は空の子にも効く: {sent:?}");
    assert!(play.len() == 1 && begin[0] < play[0] && play[0] < fired[0] && fired[2] < end[0], "{sent:?}");

    // グループの行の ■・返す・Enter も同じ範囲に、1 つに括って効く。グループの返すボタンは、子をランチャーが握る間だけ灯る。
    assert!(app.group_row_live(1).playback.is_launcher());
    app.handle_event(AppEvent::Launcher(LauncherEvent::RowToArranger { row: LauncherRow::Track(1) }));
    assert!([2, 4, 5].iter().all(|id| launcher_of(&app, *id) == RowPlayback::Arranger));
    assert!(!app.group_row_live(1).playback.is_launcher());
    while audio_rx.try_recv().is_ok() {}
    app.handle_event(AppEvent::Launcher(LauncherEvent::StopRow { row: LauncherRow::Track(1), immediate: true }));
    assert!([2, 4, 5].iter().all(|id| launcher_of(&app, *id) == RowPlayback::LauncherStopped));
    // グループ自身の行 (入れ子も) も止まる・返る — 画像や字幕のクリップと、グループになる前のセルを持ちうる。
    assert!([1, 3].iter().all(|id| launcher_of(&app, *id) == RowPlayback::LauncherStopped));
    assert!([6, 7].iter().all(|id| launcher_of(&app, *id) == RowPlayback::Arranger));
    let sent: Vec<AudioCommand> = std::iter::from_fn(|| audio_rx.try_recv().ok()).collect();
    let stops = sent.iter().filter(|c| matches!(c, AudioCommand::StopRow { immediate: true, .. })).count();
    assert_eq!(stops, 5, "{sent:?}");
    assert!(matches!(sent.first(), Some(AudioCommand::BeginAtomic { .. })), "{sent:?}");
    assert!(matches!(sent.last(), Some(AudioCommand::EndAtomic { .. })), "{sent:?}");

    // セルの無い列 = 全部止めるだけ。再生は始めない。
    app.cur.transport.is_playing = false;
    let fire = LauncherEvent::LaunchBeyond { group: Some(1), scene_index: app.cur.song_doc.song().scenes.len(), immediate: false };
    app.handle_event(AppEvent::Launcher(LauncherEvent::RowToArranger { row: LauncherRow::Track(1) }));
    app.handle_event(AppEvent::Launcher(fire));
    assert!([1, 2, 3, 4, 5].iter().all(|id| launcher_of(&app, *id) == RowPlayback::LauncherStopped));
    // シーンや「全部止める」が握ったのがグループ自身の行だけでも、返すボタンは灯り、押せば返る。
    for id in [2, 4, 5] {
        app.handle_event(AppEvent::Launcher(LauncherEvent::RowToArranger { row: LauncherRow::Track(id) }));
    }
    assert!(app.group_row_live(1).playback.is_launcher());
    app.handle_event(AppEvent::Launcher(LauncherEvent::RowToArranger { row: LauncherRow::Track(1) }));
    assert!([1, 2, 3, 4, 5].iter().all(|id| launcher_of(&app, *id) == RowPlayback::Arranger));
    assert!(!std::iter::from_fn(|| audio_rx.try_recv().ok()).any(|c| matches!(c, AudioCommand::Play { .. })));
}

/// グループの行の Enter と、割り当てたパッドは、まとめセルの記号を押したのと同じ: 子のセルのある列は一斉に撃ち、無い列は止める。
/// グループになる前のセル (見えない) は撃たず、範囲選択にも入らない。
#[test]
fn グループの行の_enter_とパッドはまとめセルを撃つ() {
    use common::model::{BindingTarget, MidiBindInput, MidiBinding};
    let (mut app, _rx, _p) = build_app();
    seed(&mut app, 3, 2);
    let hidden = put_cell(&mut app, 1, 0);
    let (a, b) = (put_cell(&mut app, 2, 0), put_cell(&mut app, 3, 0));
    app.edit_song(|song| {
        for id in [2, 3] {
            song.track_by_id_mut(id).unwrap().parent_group_id = Some(1);
        }
    });
    let scenes: Vec<u32> = app.cur.song_doc.song().scenes.iter().map(|s| s.id).collect();
    for (note, scene_id) in [(1, scenes[0]), (2, scenes[1])] {
        let target = BindingTarget::LaunchCell { track_id: 1, scene_id };
        let binding = MidiBinding { channel: 0, input: MidiBindInput::Note(note), legacy_controller: None, target };
        app.edit_song(|song| song.midi_bindings.push(binding));
    }
    app.handle_event(AppEvent::Midi(MidiEvent::ControllerConnected("lp".into())));
    app.sync_surfaces();
    let on = |app: &mut AppData, scene_index: usize, pad: &str| match pad {
        "割り当てたパッド" => {
            app.handle_event(AppEvent::MidiNoteOn { at_ns: 0, channel: 0, pitch: 1 + scene_index as u8, velocity: 100 });
        }
        "Launchpad" => {
            // 左上が 81、1 段下が 71。
            let bytes = vec![0x90, 81 - 10 * scene_index as u8, 100];
            app.handle_event(AppEvent::Midi(MidiEvent::ControllerInput { controller: "lp".into(), bytes }));
        }
        _ => {
            app.select_launcher_slot(LauncherFocus { row: LauncherRow::Track(1), scene_index }, SelectModifier::Single, LauncherPane::Band);
            app.launch_focused_cell();
        }
    };
    for pad in ["Enter", "割り当てたパッド", "Launchpad"] {
        on(&mut app, 0, pad);
        for cell in [a, b] {
            assert_eq!(launcher_of(&app, cell.row().track_id()), RowPlayback::Launcher { clip_id: cell.clip_id() }, "{pad}");
        }
        assert_ne!(launcher_of(&app, 1), RowPlayback::Launcher { clip_id: hidden.clip_id() }, "{pad}: 見えないセル");
        on(&mut app, 1, pad);
        assert!([1, 2, 3].iter().all(|id| launcher_of(&app, *id) == RowPlayback::LauncherStopped), "{pad}: 空の列は止める");
    }

    let at = |track, scene_index| LauncherFocus { row: LauncherRow::Track(track), scene_index };
    app.select_launcher_slot(at(1, 0), SelectModifier::Single, LauncherPane::Band);
    app.select_launcher_slot(at(3, 1), SelectModifier::RangeFromAnchor, LauncherPane::Band);
    assert_eq!(app.cur.selection.selected_launcher_cells, [a, b], "見えないセルは範囲に入らない");

    // 畳んで見えなくなった行の焦点は、Enter で撃たない。
    app.select_launcher_slot(at(2, 0), SelectModifier::Single, LauncherPane::Band);
    app.cur.view.look.collapsed_groups.insert(1);
    app.launch_focused_cell();
    assert_eq!(launcher_of(&app, 2), RowPlayback::LauncherStopped);
}
