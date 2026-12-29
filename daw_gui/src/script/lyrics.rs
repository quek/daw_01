//! 歌詞の本文の script API (`docs/plan_daw_screen_mv.md` P5): 本文を置く (`daw.appSetClipLyricText`) /
//! 本文・読み・ノートの歌詞を見る (`daw.appClipLyricsJson`) / 字幕を歌詞の字幕にする (`daw.appSetSubtitleLyricTrack`、P7)。人の操作と同じ `LyricEvent` を通す。

use boa_engine::{js_string, Context, JsArgs, JsResult, JsValue};

use super::with_app;
use crate::app::{AppEvent, ClipKey};

fn clip_key(args: &[JsValue], ctx: &mut Context) -> JsResult<ClipKey> {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let key = ClipKey {
        track_id: args.get_or_undefined(0).to_number(ctx)? as u32,
        clip_id: args.get_or_undefined(1).to_number(ctx)? as u32,
    };
    Ok(key)
}

/// `daw.appSetClipLyricText(trackId, clipId, text)` — 歌声クリップの歌詞の本文を置く。
pub(super) fn daw_app_set_clip_lyric_text(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let clip = clip_key(args, ctx)?;
    let text = args.get_or_undefined(2).to_string(ctx)?.to_std_string_escaped();
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetClipText { clip, text }));
    });
    Ok(JsValue::undefined())
}

/// `daw.appClipLyricsJson(trackId, clipId)` — `{ text, readings, lyrics: [ノートの歌うかな (時刻順。歌詞が足りない / 読み待ちは null)] }`。
pub(super) fn daw_app_clip_lyrics_json(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let clip = clip_key(args, ctx)?;
    let json = with_app(move |app, _side, _io| {
        let song = app.cur.song_doc.song();
        let Some(common::model::ClipContent::Midi(c)) =
            song.clip_by_key(clip).and_then(|k| song.clip_contents.get(&k.content_id))
        else {
            return "null".to_string();
        };
        let mut notes: Vec<&common::model::Note> = c.notes.iter().collect();
        notes.sort_by(|a, b| a.start_beat.total_cmp(&b.start_beat));
        let al = common::lyric_text::align(&c.lyric_text, &c.lyric_readings, &c.notes);
        let sung = al.sung();
        let lyrics: Vec<Option<&str>> = notes
            .iter()
            .map(|n| match sung.get(&n.id) {
                Some(common::lyric_text::Sung::Kana(kana)) => Some(*kana),
                _ => None,
            })
            .collect();
        serde_json::json!({ "text": c.lyric_text, "readings": c.lyric_readings, "lyrics": lyrics }).to_string()
    });
    Ok(JsValue::from(js_string!(json)))
}

/// `daw.appSetSubtitleLyricTrack(trackId, clipId, vocalTrackId)` — 字幕クリップを歌声トラックの歌詞の字幕にする
/// (`vocalTrackId` が負なら本文の字幕に戻す)。
pub(super) fn daw_app_set_subtitle_lyric_track(_this: &JsValue, args: &[JsValue], ctx: &mut Context) -> JsResult<JsValue> {
    let clip = clip_key(args, ctx)?;
    let vocal = args.get_or_undefined(2).to_number(ctx)?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let track = (vocal >= 0.0).then_some(vocal as u32);
    with_app(move |app, _side, _io| {
        app.handle_event(AppEvent::Lyrics(crate::event_lyrics::LyricEvent::SetSubtitleTrack { clips: vec![clip], track }));
    });
    Ok(JsValue::undefined())
}
