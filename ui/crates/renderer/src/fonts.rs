//! フォント資産 ([`FontAssets`]) と、 インストール済みフォント family の列挙
//! (M14 Phase 121 / daw_01 #096)。
//!
//! Text クリップのフォントピッカー等で、 `GlyphArea.font_family` に渡せる family 名の集合を
//! 取得するための free 関数。 GPU も live [`FontSystem`](glyphon::FontSystem) も要求しないので、
//! GUI の background thread から呼べる。

use std::collections::BTreeSet;

use glyphon::{FontSystem, SwashCache};

/// **CPU 側**のフォント資産 (font DB + glyph raster cache)。
///
/// GPU デバイスに一切依存しないので、 device lost (= スリープ復帰で GPU が電源断される等、
/// daw_01 r.md #42) で GPU 資産を丸ごと作り直しても **これは作り直さない**。
/// font DB の構築は OS のフォントディレクトリ全走査 (~20-860ms、 [`available_font_families`]
/// のコスト節参照) を伴うため、 再生成のたびに走らせるのは論外 ([`new_font_system`] が初回の走査結果を使い回す)。
///
/// 同時に、 これは daw-ui 全体で **font DB の Single Source of Truth** でもある。
/// 以前は `GlyphPipeline` が `FontSystem` / `SwashCache` を内包しており、 base pass 用と
/// popup pass 用で 2 インスタンス生成 = システムフォント全走査を 2 回やっていた。
/// CPU 資産をこの型に括り出したことで、 その二重ロードが構造的に消えている
/// (`Renderer` / `OffscreenRenderer` が 1 個だけ持ち、 各 pipeline へ `&mut` で貸す)。
pub struct FontAssets {
    pub font_system: FontSystem,
    pub swash_cache: SwashCache,
}

impl FontAssets {
    /// [`new_font_system`] で構築する (OS のフォント全走査はプロセスで初回の 1 回だけ)。
    #[must_use]
    pub fn new() -> Self {
        Self {
            font_system: new_font_system(),
            swash_cache: SwashCache::new(),
        }
    }

    /// glyphon の `prepare` は `&mut FontSystem` と `&mut SwashCache` を別引数で取るので、
    /// disjoint-field borrow をまとめて取り出す accessor。
    pub fn split(&mut self) -> (&mut FontSystem, &mut SwashCache) {
        (&mut self.font_system, &mut self.swash_cache)
    }
}

impl Default for FontAssets {
    fn default() -> Self {
        Self::new()
    }
}

/// この環境にインストールされているフォント family 名を、 **ソート済み・重複排除** して返す。
///
/// 返る各名前は `GlyphArea { font_family: Some(name.into()), .. }` (= glyphon の
/// `Family::Name`) で**必ず解決できる**。 renderer の [`FontSystem`](glyphon::FontSystem) が使うのと
/// **同じ font DB** ([`scanned_fonts`]) から列挙するので、 ここで列挙した集合は実描画で解決される集合と一致する。
///
/// # 名前の選び方
/// 各 face の `families` リスト先頭 (= `fontdb` 規約で英語 US 名、 無ければ最初に得られる名前) を
/// 採用する。 これは `Family::Name` の照合に使われる正準名であり、 日本語名しか持たないフォントは
/// その日本語名が返る。
///
/// # コスト
/// プロセスで最初の呼び出し (または最初の [`new_font_system`]) が OS のフォントディレクトリを全走査する
/// (~20-860ms 程度)。 以後は走査済みの DB を読むだけだが、 全 face を舐めるので **毎フレーム呼ばない**こと。
/// フォントの追加 / 削除は再起動まで反映されない (renderer も同じ DB で描くので、 列挙と描画は常に揃う)。
#[must_use]
pub fn available_font_families() -> Vec<String> {
    // BTreeSet で挿入と同時にソート + 重複排除 (複数 face が同 family を共有: Regular/Bold/Italic 等)。
    let mut set: BTreeSet<String> = BTreeSet::new();
    for face in scanned_fonts().1.faces() {
        if let Some((name, _lang)) = face.families.first() {
            set.insert(name.clone());
        }
    }
    set.into_iter().collect()
}

/// daw-ui の [`FontSystem`] を作る唯一の口 (`FontSystem::new()` を直接呼ばない)。 走査済みの font DB
/// ([`scanned_fonts`]) を複製して作る (プレビュー窓・書き出しの renderer が開くたびに走査し直していた)。
#[must_use]
pub fn new_font_system() -> FontSystem {
    let (locale, db) = scanned_fonts();
    // monospace の索引は構築時に db から作られるので、 足し終えた db で作り直す。
    FontSystem::new_with_locale_and_db(locale.clone(), db.clone())
}

/// OS のフォント全走査の結果 (locale と font DB)。 プロセスで初回の 1 回だけ走査する。 cosmic-text の既定
/// (locale・generic family・`fontdb` の `load_system_fonts`) に、 それが取りこぼす置き場
/// ([`load_fonts_fontdb_misses`]) を足したもの。 [`new_font_system`] と [`available_font_families`] の唯一の
/// 出どころ (列挙した名前 = 描画で解決できる名前)。 `glyphon::fontdb` は cosmic-text 経由の re-export で、
/// 別の `fontdb` を直接依存に足すと version skew で family 解決がずれうるので、 必ずこの経路を使う。
fn scanned_fonts() -> &'static (String, glyphon::fontdb::Database) {
    static SCANNED: std::sync::OnceLock<(String, glyphon::fontdb::Database)> = std::sync::OnceLock::new();
    SCANNED.get_or_init(|| {
        let (locale, mut db) = FontSystem::new().into_locale_and_db();
        load_fonts_fontdb_misses(&mut db);
        (locale, db)
    })
}

/// `fontdb` (0.23) が Linux で取りこぼすフォントを読む。
///
/// fontconfig は `fonts.conf` の `<dir prefix="xdg">fonts</dir>` を `$XDG_DATA_HOME/fonts` **と
/// `$XDG_DATA_DIRS` の各要素の `fonts`** へ展開する (fontconfig 2.18 の `fc-cache -v` が走査する一覧で確認)。
/// `fontdb` が使う `fontconfig-parser` 0.5 は `$XDG_DATA_HOME` しか見ない (`types/dir.rs` の
/// `define_calculate_path!(Dir, "XDG_DATA_HOME", ..)`)。 NixOS (`environment.systemPackages` のフォントは
/// `/run/current-system/sw/share/fonts`) や Flatpak はフォントを `$XDG_DATA_DIRS` 側に置くので、
/// 既定の HackGen が入っていても見つからず fallback の proportional 書体で描かれていた。
///
/// 既に読んだファイルは読み直さない (照合は正準化した path で: fontdb が正準化するのは symlink の entry だけで、
/// symlink の祖先を経由した普通のファイルは辿った path のまま持つ)。fontconfig の `<rejectfont>` は見ない。
#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
fn load_fonts_fontdb_misses(db: &mut glyphon::fontdb::Database) {
    use glyphon::fontdb::Source;
    use std::collections::HashSet;
    use std::path::PathBuf;

    let mut loaded: HashSet<PathBuf> = db
        .faces()
        .filter_map(|face| match &face.source {
            Source::File(path) | Source::SharedFile(path, _) => path.canonicalize().ok(),
            Source::Binary(_) => None,
        })
        .collect();
    // XDG Base Directory: 未設定・空なら `/usr/local/share/:/usr/share/`。
    let data_dirs = std::env::var_os("XDG_DATA_DIRS")
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/usr/local/share/:/usr/share/".into());
    let mut seen_dirs = HashSet::new();
    for dir in std::env::split_paths(&data_dirs) {
        load_unloaded_fonts_in(db, &dir.join("fonts"), &mut loaded, &mut seen_dirs);
    }
}

#[cfg(not(all(unix, not(any(target_os = "macos", target_os = "android")))))]
fn load_fonts_fontdb_misses(_db: &mut glyphon::fontdb::Database) {}

/// `dir` 以下を再帰で辿り、 `loaded` に無いフォントファイルだけを読む。 拡張子の判定は fontdb の
/// `load_fonts_dir` と同じ (ttf / ttc / otf / otc)。 symlink の循環は正準化した dir で断つ。
#[cfg(all(unix, not(any(target_os = "macos", target_os = "android"))))]
fn load_unloaded_fonts_in(
    db: &mut glyphon::fontdb::Database,
    dir: &std::path::Path,
    loaded: &mut std::collections::HashSet<std::path::PathBuf>,
    seen_dirs: &mut std::collections::HashSet<std::path::PathBuf>,
) {
    let Ok(canonical) = dir.canonicalize() else { return };
    if !seen_dirs.insert(canonical) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(path) = entry.path().canonicalize() else { continue };
        if path.is_dir() {
            load_unloaded_fonts_in(db, &path, loaded, seen_dirs);
            continue;
        }
        let is_font = path
            .extension()
            .and_then(|e| e.to_str())
            .is_some_and(|e| ["ttf", "ttc", "otf", "otc"].iter().any(|f| e.eq_ignore_ascii_case(f)));
        if is_font
            && loaded.insert(path.clone())
            && let Err(e) = db.load_font_file(&path)
        {
            tracing::warn!(path = %path.display(), error = %e, "フォントを読めない");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// dev 環境 (Windows / macOS / Linux のいずれも system font 必ず存在) で非空、
    /// かつ戻り値が **ソート済み・重複なし** であること。
    #[test]
    fn available_font_families_sorted_deduped_nonempty() {
        let families = available_font_families();
        assert!(
            !families.is_empty(),
            "system fonts が 1 つも列挙できないのは異常 (scanned_fonts の走査失敗?)"
        );
        // ソート済み (BTreeSet 由来なので不変条件のはずだが回帰固定)。
        let mut sorted = families.clone();
        sorted.sort();
        assert_eq!(families, sorted, "available_font_families はソート済みで返すべき");
        // 重複なし。
        let mut deduped = families.clone();
        deduped.dedup();
        assert_eq!(families.len(), deduped.len(), "重複 family を含んではいけない");
    }
}
