//! フォント資産 ([`FontAssets`]) と、 インストール済みフォント family の列挙
//! (M14 Phase 121 / daw_01 #096)。
//!
//! Text クリップのフォントピッカー等で、 `GlyphArea.font_family` に渡せる family 名の集合を
//! 取得するための free 関数。 GPU も live [`FontSystem`](glyphon::FontSystem) も要求しないので、
//! GUI の background thread から呼べる。

use std::collections::{BTreeMap, BTreeSet};

use glyphon::fontdb::{Database, FaceInfo, Family, ID, Query, Stretch, Style, Weight};
use glyphon::{FontSystem, SwashCache};

/// cosmic-text へ渡す言語。代わりの書体を選ぶとき、漢字の字形 (日本 / 中国 / 台湾 / 香港) がこれで決まる。
///
/// OS の言語は渡さない: `ja_JP.UTF-8` から得られる `"ja-JP"` を cosmic-text 0.18 は日本と認めず (`"ja"` との一致しか
/// 見ない)、漢字が中国の字形 (Noto Sans CJK SC) になる。既定の書体 (`DEFAULT_FONT_FAMILY`) も画面の文字も日本語なので、
/// OS の言語が何であっても日本の字形で組む。
const LOCALE: &str = "ja";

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
/// `Family::Name`) で**必ず解決できる** (その書体が持つ字はその書体で組まれる、 [`record_regular_faces`])。
/// renderer の [`FontSystem`](glyphon::FontSystem) が使うのと **同じ font DB** ([`scanned_fonts`]) から
/// 列挙するので、 ここで列挙した集合は実描画で解決される集合と一致する。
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
    for face in scanned_fonts().faces() {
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
    // monospace の索引は構築時に db から作られるので、 足し終えた db で作り直す。
    FontSystem::new_with_locale_and_db(LOCALE.to_owned(), scanned_fonts().clone())
}

/// OS のフォント全走査の結果。 プロセスで初回の 1 回だけ走査する。 cosmic-text の既定 (generic family・`fontdb` の
/// `load_system_fonts`) に、 それが取りこぼす置き場 ([`load_fonts_fontdb_misses`]) を足し、 どの family も Regular で
/// 引けるようにしたもの ([`record_regular_faces`])。 [`new_font_system`] と [`available_font_families`] の唯一の
/// 出どころ (列挙した名前 = 描画で解決できる名前)。 `glyphon::fontdb` は cosmic-text 経由の re-export で、
/// 別の `fontdb` を直接依存に足すと version skew で family 解決がずれうるので、 必ずこの経路を使う。
fn scanned_fonts() -> &'static Database {
    static SCANNED: std::sync::OnceLock<Database> = std::sync::OnceLock::new();
    SCANNED.get_or_init(|| {
        let (_, mut db) = FontSystem::new().into_locale_and_db();
        load_fonts_fontdb_misses(&mut db);
        record_regular_faces(&mut db);
        db
    })
}

/// 太さ 400 (Regular) の face が無い family は、 Regular に最も近い face (CSS の規則、 `Database::query`) を
/// 400 と記録し直す。
///
/// cosmic-text 0.18 は、 求めた太さ (こちらは常に既定の 400) と記録された太さが **ちょうど同じ** face しか、 指定した
/// family とも代わりの候補とも認めない (`FontFallbackIter::default_font_match_key`、 「correctly take variable
/// axes into account」 の TODO が残っている)。 可変フォントの太さはファイルの既定値で記録される (Noto Sans CJK は
/// Thin = 100) ので、 指定しても外れ、 英数字は代わりの一覧にある DejaVu Sans、 日本語だけが最後の総当たりで本来の
/// 書体、 と 1 つの文の中で書体が混ざっていた。 組むときの太さは `wght` 軸へ 400 として渡るので (`Font::new`)、
/// 可変フォントはこれで Regular の字形になる。
fn record_regular_faces(db: &mut Database) {
    let is_regular = |f: &FaceInfo| (f.weight, f.style, f.stretch) == (Weight::NORMAL, Style::Normal, Stretch::Normal);
    // family ごとに、 Regular の face があるか (ほとんどの family にはあり、 `query` は全 face を舐める)。
    let mut families: BTreeMap<String, bool> = BTreeMap::new();
    for face in db.faces() {
        for (name, _) in &face.families {
            *families.entry(name.clone()).or_default() |= is_regular(face);
        }
    }
    for name in families.into_iter().filter(|(_, regular)| !regular).map(|(name, _)| name) {
        let nearest = db.query(&Query { families: &[Family::Name(&name)], ..Query::default() });
        let Some(face) = nearest.and_then(|id| db.face(id)).filter(|f| f.weight != Weight::NORMAL) else {
            continue;
        };
        let mut regular = face.clone();
        db.remove_face(regular.id);
        regular.id = ID::dummy();
        regular.weight = Weight::NORMAL;
        db.push_face_info(regular);
    }
}

/// `fontdb` (0.23) が取りこぼすフォントを読む。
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
fn load_fonts_fontdb_misses(db: &mut Database) {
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

/// `dir` 以下を再帰で辿り、 `loaded` に無いフォントファイルだけを読む。 拡張子の判定は fontdb の
/// `load_fonts_dir` と同じ (ttf / ttc / otf / otc)。 symlink の循環は正準化した dir で断つ。
fn load_unloaded_fonts_in(
    db: &mut Database,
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

    /// dev 環境 (system font は必ず存在) で非空、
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

    /// `family` を指定して `text` を組み、 字ごとに (字, 使われた書体の名前の一覧) を返す。
    fn families_used(fs: &mut FontSystem, family: &str, text: &str) -> Vec<(String, Vec<String>)> {
        use glyphon::{Attrs, Buffer, Metrics, Shaping};
        let mut buffer = Buffer::new(fs, Metrics::new(20.0, 24.0));
        buffer.set_size(fs, None, None);
        buffer.set_text(fs, text, &Attrs::new().family(Family::Name(family)), Shaping::Advanced, None);
        buffer.shape_until_scroll(fs, false);
        let glyphs = buffer.layout_runs().flat_map(|run| run.glyphs.iter().map(|g| (run.text[g.start..g.end].to_owned(), g.font_id)));
        glyphs
            .map(|(ch, id)| (ch, fs.db().face(id).unwrap().families.iter().map(|(name, _)| name.clone()).collect()))
            .collect()
    }

    /// `family` の Regular の face が `ch` の字形を持つか (cosmic-text が開けない書体は `None`)。
    fn has_glyph(fs: &mut FontSystem, family: &str, ch: char) -> Option<bool> {
        let id = fs.db().query(&Query { families: &[Family::Name(family)], ..Query::default() })?;
        Some(fs.get_font(id, Weight::NORMAL)?.as_swash().charmap().map(ch) != 0)
    }

    /// Regular の無い family は、 いちばん近い太さの face だけが Regular として引ける。 ある family はそのまま。
    #[test]
    fn a_family_without_regular_records_its_nearest_face_as_regular() {
        use glyphon::fontdb::{Language, Source};
        let mut db = Database::new();
        for (family, weight) in [("Thin", 100), ("Light + Black", 300), ("Light + Black", 900), ("Regular + Bold", 400), ("Regular + Bold", 700)] {
            db.push_face_info(FaceInfo {
                id: ID::dummy(),
                source: Source::Binary(std::sync::Arc::new([0u8; 0])),
                index: 0,
                families: vec![(family.to_owned(), Language::English_UnitedStates)],
                post_script_name: String::new(),
                style: Style::Normal,
                weight: Weight(weight),
                stretch: Stretch::Normal,
                monospaced: false,
            });
        }
        record_regular_faces(&mut db);
        let weights = |family: &str| -> Vec<u16> {
            let of_family = db.faces().filter(|f| f.families[0].0 == family);
            of_family.map(|f| f.weight.0).collect::<BTreeSet<_>>().into_iter().collect()
        };
        assert_eq!(["Thin", "Light + Black", "Regular + Bold"].map(weights), [vec![400], vec![400, 900], vec![400, 700]]);
    }

    /// 列挙したどの書体も、 その書体が持つ字はその書体で組まれる (可変フォントや Regular の無い書体を選んでも、
    /// 英数字だけ別の書体に化けない)。
    #[test]
    fn every_listed_family_sets_the_characters_it_has() {
        let mut fs = new_font_system();
        for family in available_font_families() {
            let own: String = "FM4 abc あ漢".chars().filter(|&ch| has_glyph(&mut fs, &family, ch) == Some(true)).collect();
            for (ch, used) in families_used(&mut fs, &family, &own) {
                assert!(used.contains(&family), "{family} が持つ {ch:?} が {used:?} で組まれた");
            }
        }
    }

    /// 書体に無い漢字は、 日本の字形の書体があればそれで代わりに組む。
    #[test]
    fn a_missing_kanji_falls_back_to_the_japanese_glyph() {
        const JAPANESE: &str = "Noto Sans CJK JP";
        let families = available_font_families();
        if !families.iter().any(|f| f == JAPANESE) {
            return;
        }
        let mut fs = new_font_system();
        for family in families {
            if has_glyph(&mut fs, &family, '漢') == Some(false) {
                let used = families_used(&mut fs, &family, "漢");
                assert!(used[0].1.iter().any(|f| f == JAPANESE), "{family} に無い漢字が {:?} で組まれた", used[0].1);
            }
        }
    }
}
