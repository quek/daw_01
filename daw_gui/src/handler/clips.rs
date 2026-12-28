//! handler::clips — clip の resize/stretch/duplicate/create/delete (分割は `handler::split`)
//!
//! app.rs から機械分割した `impl AppData` メソッド群 (挙動は元と同一)。
use crate::state::*;
use crate::app_types::*;
use common::model::{Clip, ClipContent};

impl AppData {
    /// Clip の左右端 trim ハンドラ。 caller (arrangement widget) は
    /// `ResizeClipDelta { prev_start, next_start, prev_len, next_len }`
    /// から `next_start` / `next_len` を直接渡す。
    ///
    /// **r.md #44: trim は clip の窓だけを動かす。**
    /// clip は共有 content への「窓」 (`[content_offset_beats, +length_beats)`) であり、
    /// 再生も描画もこの窓で crop する (`docs/plan_clip_content_window.md`)。 これで
    /// `content_id` を共有する linked clip の開始・終了が完全に独立する。
    ///
    /// - 右端 trim: `length_beats` のみ
    /// - 左端 trim: `start_beat += δ`, `length_beats -= δ`, `content_offset_beats += δ`
    ///   (= 中身は song 上の同じ位置に留まり、左端より前が隠れる)
    /// - 左端を外へ伸ばすと `content_offset_beats` は負にもなる。 content は無傷なので、伸ばし直せば
    ///   隠れていた中身がそのまま復帰する。
    ///
    /// 伸ばした先の隣のクリップ・画像 / 映像の続き・fade の後始末は [`Song::trim_clip`] が持つ。
    ///
    /// 旧実装は audio だけ `source_start/end_frames` を動かして辻褄を合わせていた
    /// (`trim_audio_event`)。 これは (a) 共有 content を壊すので linked clip を巻き込み、
    /// (b) warp marker / slice onset を持つ event では source 窓を動かすこと自体が
    /// 写像を壊す、 の 2 点で誤りだった。
    ///
    /// `stretch == true` (Shift + 端 drag) は trim ではなく
    /// **time-stretch** (= 内容を新 clip 長に伸縮、[`Song::stretch_clip`])。
    pub(crate) fn resize_clip(
        &mut self,
        target: ClipKey,
        new_start_beat: f64,
        new_length_beats: f64,
        stretch: bool,
    ) {
        // r.md #68: 下限は widget の drag preview と共有する (`MIN_CLIP_LEN_BEATS`)。
        // 別リテラルにすると最小長付近で「ゴーストより短く確定する」 ずれが出る。
        let new_length_beats = new_length_beats.max(common::model::MIN_CLIP_LEN_BEATS);
        let new_start_beat = new_start_beat.max(0.0);
        let window = |clip: &mut Clip| {
            // 左端の移動量ぶんだけ窓を content 上で進める (右端 drag は δ=0)。
            clip.content_offset_beats += new_start_beat - clip.start_beat;
            clip.start_beat = new_start_beat;
            clip.length_beats = new_length_beats;
        };
        self.keep_piano_roll_heads(|app| {
            app.keeping_range_on_clips(|app| {
                app.edit_song_checked(|song| {
                    if stretch { song.stretch_clip(target, window) } else { song.trim_clip(target, window) }
                });
            });
        });
    }

    /// Make Unique (右クリック): 共有 clip → 独立化。 §3.6。
    ///
    /// r.md #14: 右クリックした clip が現在の複数選択に含まれるなら **選択した
    /// 全 clip** を対象にする (含まれないなら右クリックした 1 つだけ — Reverse
    /// 等の単一操作と同じ直感)。 各 clip の content を per-clip で fork するので、
    /// 選択内で互いに linked だった clip も全て独立になる。 1 回の `edit_song` に
    /// まとめて 1 undo step。 既に全て独立なら `edit_song_checked` の no-op 検出で
    /// dirty 化しない。
    pub(crate) fn make_clip_unique(&mut self, target: ClipKey) {
        let targets = self.clip_targets(target);
        // status message 用: 「他と共有していて独立化される」clip 数を編集前に数える。
        // (逐次 fork では共有群の最後の 1 つは fork せず独立になるので、 fork 回数だと
        // 1 つ少なく報告してしまう。 元の refcount で「独立化される clip」を数える。)
        let song = self.cur.song_doc.song();
        let shared = |t: &&ClipKey| song.clip_by_key(**t).is_some_and(|c| song.clip_content_refcount(c.content_id) >= 2);
        let made_unique = targets.iter().filter(shared).count();
        // 逐次 fork で参照数が減るので、 選択内で共有していた最後の 1 つは自然に独立扱い。
        self.edit_song_checked(|song| targets.iter().fold(false, |changed, &t| song.unshare_clip(t) | changed));
        self.ui_ephemeral.status_message = match made_unique {
            0 => "すでに独立 clip です".to_string(),
            1 => "Clip を独立化しました".to_string(),
            n => format!("{n} 個のクリップを独立化しました"),
        };
    }

    pub(crate) fn create_clip(&mut self, track_idx: u32, start_beat: f64) {
        let start_beat = start_beat.max(0.0);
        let Some(Some(r)) = self.edit_song(|song| {
            // Allocate the shared content slot first so the new clip points
            // at a real entry. Orphan content_ids (if track lookup below
            // fails) get reclaimed by `Song::gc_clip_contents` before save.
            let content_id = song.alloc_content_id();
            song.clip_contents.insert(content_id, ClipContent::default());
            let track = song.tracks.get_mut(track_idx as usize)?;
            let track_id = track.id;
            let (speaker_id, singer_name, style_name) = inherited_voice(track, &song.clip_contents);
            let clip = Clip {
                start_beat,
                length_beats: DEFAULT_CLIP_LENGTH,
                content_id,
                speaker_id,
                singer_name,
                style_name,
                ..Clip::default()
            };
            let new_clip_id = song.place_clip(track_id, clip)?;
            // デフォルトでクリップ名は無し (= content_name 未設定)。 表示名は
            // arrangement_view::clip_display_label が内容 (Text 本文 / ノート歌詞)
            // から導出する。 ユーザーが Rename したときだけ明示名が入る。
            Some(ClipKey { track_id, clip_id: new_clip_id })
        }) else {
            return;
        };
        self.set_single_clip_selection(r);
        self.select_track(r.track_id);
    }

    /// ランチャー (セッション) のセルを削除する (`Delete` / `Ctrl+X`)。
    ///
    /// アレンジのクリップは**範囲操作**で消える (`remove_time_selection`)。
    /// セルはグリッドに時間軸が無く範囲では表せないので、唯一のオブジェクト選択
    /// (`selected_launcher_cells`) をそのまま対象にする。
    ///
    /// 実処理は [`AppData::delete_launcher_cells`] 1 本へ委譲する — トラック行の
    /// セルとレーン行のセルで消し方が割れていると、両方を選んだ `Delete` が
    /// 片方しか消さない (以前はここがトラック行のセルしか見ていなかった)。
    /// 対象面の解決は呼び側が済ませている前提なので、ここでは面タグを見ない
    /// [`AppData::live_launcher_cells`] を使う。
    pub(crate) fn delete_selected_clip(&mut self) {
        let cells = self.live_launcher_cells();
        self.delete_launcher_cells(&cells);
    }
}

type ClipContents = std::collections::HashMap<common::model::ContentId, ClipContent>;

/// 歌うクリップか (ノートを持つ content)。読み上げ (Text) クリップの `speaker_id` は talk の話者で、歌手とは
/// id 空間が別 — 歌の合成へ渡すと engine が拒否するので、歌手を探すときは歌うクリップだけを見る。
pub(crate) fn clip_sings(contents: &ClipContents, clip: &Clip) -> bool {
    contents.get(&clip.content_id).is_some_and(|c| c.notes().is_some())
}

/// 新規クリップ / セルが引き継ぐ声 (VOICEVOX)。
///
/// vocal トラックなら同トラックの直前 (= `start_beat` 最大の既存クリップ、
/// **セルも含む**) の声、無ければアプリ既定。非 vocal トラックは未設定 (0)。
/// アレンジの新規クリップとランチャーの空セルで**同じ 1 本**を通す — 別々に
/// 書くと「同じトラックの同じ操作なのに、帯で作ったセルだけ歌わない」になる。
///
/// 引き継ぐのは **歌うクリップの声だけ** ([`clip_sings`])。
pub(crate) fn inherited_voice(
    track: &common::model::Track,
    contents: &ClipContents,
) -> (u32, String, String) {
    if !track.is_voicevox_vocal() {
        return (0, String::new(), String::new());
    }
    track
        .all_clips()
        .filter(|c| c.speaker_id != 0 && clip_sings(contents, c))
        .max_by(|a, b| a.start_beat.total_cmp(&b.start_beat))
        .map(|c| (c.speaker_id, c.singer_name.clone(), c.style_name.clone()))
        .unwrap_or_else(|| {
            (
                common::voicevox::DEFAULT_SINGER_ID,
                common::voicevox::DEFAULT_SINGER_NAME.to_string(),
                common::voicevox::DEFAULT_STYLE_NAME.to_string(),
            )
        })
}
