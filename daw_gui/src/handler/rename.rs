//! handler::rename — inline 改名 (トラック / セクション / クリップ / Parallel・chain / ランチャーの列見出し) を始める・
//! 打つ・確定する・取り消す唯一の口 (`AppEvent::BeginRename` / `RenameTextChanged` / `CommitRename` / `CancelRename`)。
//!
//! 状態は `ProjectEphemeral::inline_rename` 1 つ (`state::InlineRename`)。種類ごとに状態を持っていた頃は、取消 / undo /
//! 対象の消滅 / 面の判定のたびに種類を列挙し、漏れた種類で不具合が出ていた (chain 名の編集中に Delete が削除に化けた)。
//! 入力欄の event は対象つきで来て、いま編集中の対象と同じときだけ効く — 入力欄が描かれた後に別の改名が始まって
//! いたら、古い入力欄から遅れて届いた確定 (外を押した blur) で新しい改名を確定しない。
use crate::app::AppEvent;
use crate::app_types::*;
use crate::state::*;

impl AppData {
    /// 改名を始める。別の対象を編集中なら、その編集は先に確定する (入力欄の外を押したのと同じ — 状態は 1 つなので、
    /// 確定せずに差し替えると打ち込んだ名前が消える)。対象がもう無ければ何もしない。
    pub(crate) fn begin_rename(&mut self, target: RenameTarget, surface: RenameSurface) {
        if !self.rename_target_alive(target) {
            return;
        }
        match self.cur.peph.inline_rename.as_mut() {
            // 同じ対象を始め直した (改名中の F2 / 別の面のメニュー): 打った文字を保ち、面だけ替える。focus 中の入力欄は
            // 自分の buffer を持って状態を読み直さないので、初期値に戻すと見えている文字と確定する文字が食い違う。
            Some(r) if r.target == target => {
                r.surface = surface;
                return;
            }
            Some(r) => {
                let prev = r.target;
                // 入れ子の event にして、確定した編集の履歴ラベルを前の対象の種類にする。
                self.handle_event(AppEvent::CommitRename(prev));
            }
            None => {}
        }
        // 初期値は前の改名を確定した後で読む (リンクしたクリップは名前を共有するので、確定で新しい対象の表示名も変わる)。
        let Some(text) = self.rename_initial_text(target) else {
            return;
        };
        self.cur.peph.inline_rename = Some(InlineRename { target, text, surface });
    }

    /// 入力欄の文字列を更新する (`target` を編集中のときだけ。確定するまで Song には書かない)。
    pub(crate) fn set_rename_text(&mut self, target: RenameTarget, text: String) {
        if let Some(r) = self.cur.peph.inline_rename.as_mut().filter(|r| r.target == target) {
            r.text = text;
        }
    }

    /// `target` を編集中なら確定する (Enter / 入力欄の外)。名前が変わらなければ編集を積まない
    /// (r.md #12: dirty 化させない)。
    pub(crate) fn commit_rename(&mut self, target: RenameTarget) {
        let Some(r) = self.cur.peph.inline_rename.take_if(|r| r.target == target) else {
            return;
        };
        match r.target {
            RenameTarget::Track(id) => self.rename_track_to(id, &r.text),
            RenameTarget::Section(id) => self.rename_section_to(id, &r.text),
            RenameTarget::Clip(key) => self.rename_clip_to(key, &r.text),
            // 空名は無視 (Parallel / chain は未命名の自動名を持たない)。
            RenameTarget::Parallel(id) if !r.text.trim().is_empty() => self.rename_parallel(id, r.text),
            RenameTarget::Chain(id) if !r.text.trim().is_empty() => self.rename_parallel_chain(id, r.text),
            RenameTarget::Parallel(_) | RenameTarget::Chain(_) => {}
            RenameTarget::Scene(id) => self.rename_scene_to(id, &r.text),
            RenameTarget::Shot(id) => self.rename_shot_to(id, &r.text),
        }
    }

    /// `target` を編集中なら取り消す (Esc)。全部まとめて降ろすのは `ProjectState::cancel_inline_renames`。
    pub(crate) fn cancel_rename(&mut self, target: RenameTarget) {
        self.cur.peph.inline_rename.take_if(|r| r.target == target);
    }

    /// 改名中の対象が消えていたら改名を降ろす。入力欄はもう描かれないので、残すと `inline_rename_active` が立ったまま
    /// Delete / Cut / Copy がどの面にも効かなくなる。セクション / クリップ / 列は構造 epoch の外で消えるので、
    /// `reconcile_song_refs_after` が編集のたびに呼ぶ (改名していなければ何もしない)。
    pub(crate) fn drop_dead_rename(&mut self) {
        if self.cur.peph.inline_rename.as_ref().is_some_and(|r| !self.rename_target_alive(r.target)) {
            self.cur.cancel_inline_renames();
        }
    }

    #[must_use]
    fn rename_target_alive(&self, target: RenameTarget) -> bool {
        let song = self.cur.song_doc.song();
        match target {
            RenameTarget::Track(id) => song.track_by_id(id).is_some(),
            RenameTarget::Section(id) => song.sections.iter().any(|s| s.id == id),
            RenameTarget::Clip(key) => song.track_by_id(key.track_id).and_then(|t| t.clip_by_id(key.clip_id)).is_some(),
            RenameTarget::Parallel(id) => song.parallel_by_id(id).is_some(),
            RenameTarget::Chain(id) => song.chain_by_id(id).is_some(),
            RenameTarget::Scene(id) => song.scene_index(id).is_some(),
            RenameTarget::Shot(id) => song.camera.shot_by_id(id).is_some(),
        }
    }

    /// 入力欄の初期値 = いま表示している名前。対象が無ければ `None`。未命名のトラック / 列は表示中の番号を入れる —
    /// 空欄から打ち直させると「いま何という名前なのか」が消える。
    #[must_use]
    pub(crate) fn rename_initial_text(&self, target: RenameTarget) -> Option<String> {
        let song = self.cur.song_doc.song();
        match target {
            RenameTarget::Track(id) => {
                let i = song.track_index_by_id(id)?;
                Some(song.tracks[i].display_name(i).into_owned())
            }
            RenameTarget::Section(id) => song.sections.iter().find(|s| s.id == id).map(|s| s.name.clone()),
            RenameTarget::Clip(key) => {
                let content_id = song.track_by_id(key.track_id)?.clip_by_id(key.clip_id)?.content_id;
                Some(self.clip_rename_current(key, content_id))
            }
            RenameTarget::Parallel(id) => song.parallel_by_id(id).map(|p| p.name.clone()),
            RenameTarget::Chain(id) => song.chain_by_id(id).map(|(_, c)| c.name.clone()),
            RenameTarget::Scene(id) => {
                let i = song.scene_index(id)?;
                Some(song.scenes[i].display_name(i))
            }
            RenameTarget::Shot(id) => song.camera.shot_by_id(id).map(|s| s.name.clone()),
        }
    }

    // ---- 種類ごとの確定 ------------------------------------------------------------------------

    /// トラック名の確定。空文字、またはいまの位置の自動名 (番号) と同じ文字列は「未命名へ戻す」
    /// ([`common::model::normalize_committed_name`]、列名と同じ規則。r.md #133)。
    fn rename_track_to(&mut self, track_id: u32, text: &str) {
        self.edit_song_checked(|song| {
            let Some(i) = song.track_index_by_id(track_id) else {
                return false;
            };
            let next = common::model::normalize_committed_name(text, i);
            if song.tracks[i].name == next {
                return false;
            }
            song.tracks[i].name = next;
            true
        });
    }

    /// セクション帯の改名を確定する (空名は無視)。
    fn rename_section_to(&mut self, id: u32, text: &str) {
        let new_name = text.trim();
        if new_name.is_empty() {
            return;
        }
        self.edit_song_checked(|song| match song.sections.iter_mut().find(|s| s.id == id) {
            Some(s) if s.name != new_name => {
                s.name = new_name.to_string();
                true
            }
            _ => false,
        });
    }

    /// ショット名の確定。空にすると番号の自動名へ戻る。
    fn rename_shot_to(&mut self, id: u32, text: &str) {
        let name = text.trim();
        self.edit_shot(id, |s| s.name = name.to_string());
    }

    /// clip rename の編集バッファ seed / no-op 判定の比較基準となる現在の表示名。
    /// Text clip は窓に見えている最初の字幕の本文 (確定先 `set_clip_text_event_content` が書く片と同じ、
    /// `handler::clip_window`)、 それ以外は content_name (未設定は "")。開始の初期値と確定の同名判定で共有する
    /// (両者が同じ「現在名」を見ることで、 未編集 commit が確実に no-op になる)。
    fn clip_rename_current(&self, target: ClipKey, content_id: common::model::ContentId) -> String {
        self.text_first_event(target, |ev| ev.text.clone())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| self.cur.song_doc.song().content_name(content_id).to_string())
    }

    /// clip rename を確定。 clip 名は表示専用 (audio / plugin processing に無関係)
    /// なので `flush_song_sync` は呼ばない。 名前は `content_id` 単位の SSoT
    /// (`Song.clip_content_names`) に書くので、 同 content を共有する linked clip
    /// 全部が同時に rename される。
    ///
    /// r.md #12: リネーム前後で名前が同じなら **`edit_song` を一切呼ばず** 早期
    /// return する (= epoch を bump しない = dirty マークが付かない)。
    /// r.md #15: 空文字は「名前をクリア」として通す。 非 Text は共有名を削除して
    /// derived / 空表示へ戻し、 Text は本文をクリアする (旧実装は空文字を無条件
    /// 無視して元の名前に張り付いていた)。
    fn rename_clip_to(&mut self, target: ClipKey, text: &str) {
        let new_name = text.trim().to_string();
        let Some(content_id) = self
            .cur.song_doc
            .song()
            .track_by_id(target.track_id)
            .and_then(|t| t.clip_by_id(target.clip_id))
            .map(|c| c.content_id)
        else {
            return;
        };
        // 同名なら no-op (r.md #12: dirty 化させない)。 開始と同じ「現在名」で
        // 比較するので、 未編集のまま確定した場合も必ず一致して no-op になる。
        if new_name == self.clip_rename_current(target, content_id) {
            return;
        }
        let is_text = matches!(
            self.cur.song_doc.song().clip_contents.get(&content_id),
            Some(common::model::ClipContent::Text(_))
        );
        if is_text {
            // Text (字幕) clip は本文 (= 窓に見えている TextEvent.text) がそのまま表示名。 空文字
            // リネームで本文を丸ごと消すのは破壊的なので **no-op** にする (字幕を空に
            // したいときは inspector の本文編集を使う)。 r.md #15 の「空でクリア」は
            // 名前を別に持つ非 Text clip 向けの挙動。
            if new_name.is_empty() {
                return;
            }
            // set_clip_text_event_content が窓に見えている片の書換え + edit buffer resync + dirty を
            // 行う (inspector の content 編集と同経路)。
            self.set_clip_text_event_content(target, new_name);
        } else if new_name.is_empty() {
            // r.md #15: 共有名を削除 → content_name が "" になり、 clip_display_label は
            // derived (歌詞) / 空へ fallback する。
            self.edit_song(|song| song.clear_content_name(content_id));
        } else {
            self.edit_song(|song| song.set_content_name(content_id, new_name));
        }
    }

    /// 列名の確定。空文字は「未命名へ戻す」 (= 自動名の番号に戻る)。
    fn rename_scene_to(&mut self, scene_id: u32, text: &str) {
        self.edit_song_checked(|song| {
            let Some(i) = song.scene_index(scene_id) else {
                return false;
            };
            // 自動名 (番号) をそのまま確定したときは「未命名」にする — 焼き込むと
            // 並べ替えても番号が追従しなくなる (`Scene::display_name` の契約)。
            let next = common::model::normalize_committed_name(text, i);
            if song.scenes[i].name == next {
                return false;
            }
            song.scenes[i].name = next;
            true
        });
    }
}
