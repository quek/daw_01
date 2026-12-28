//! VOICEVOX エンジンに聞いて分かること — 版、声の一覧、どの歌手が自分の歌い方を持つか。
//!
//! 同じ楽譜でも、エンジンの版と歌い方が違えば歌は変わる (0.27 は音素の長さ・音程・音量のモデルが新しい)。合成結果の
//! キャッシュの鍵 ([`crate::voicevox_cache`]) には両方が要る — 入れないと、エンジンを更新しても古い歌を使い回す。
//!
//! エンジンは DAW より後に立ち上がる (プロジェクトを開いた直後は、まだ応答しない)。最後に応答したエンジンを
//! [`AppDirs::voicevox_engine_seen`] に書いておき、応答が無い間はその版の鍵でキャッシュを引く ([`identify`])。
//!
//! HTTP は呼び出し側 (daw_gui / daw_plugin_host) が持つ (common は reqwest に依存しない)。

use std::path::Path;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::app_dirs::AppDirs;
use crate::voicevox::DEFAULT_SINGING_TEACHER;

// ---------------------------------------------------------------------------
// 声の一覧
// ---------------------------------------------------------------------------

/// `/singers` (歌) / `/speakers` (読み上げ) の 1 キャラクター。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceVoxSinger {
    pub name: String,
    pub styles: Vec<VoiceVoxStyle>,
}

/// キャラクターのスタイル。`id` が合成の API に渡す speaker。
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct VoiceVoxStyle {
    pub id: u32,
    pub name: String,
    #[serde(rename = "type", default)]
    pub kind: StyleKind,
}

/// スタイルの種類 (応答の `type`)。
///
/// 同じキャラに同じ名前のスタイルが種類違いで並ぶ (波音リツの「ノーマル」はソング 6000 とハミング 3009) ので、
/// 名前だけでは見分けられない。呼び方は公式エディタに合わせる。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StyleKind {
    /// 「ソング」: 歌い方と歌声の両方を持つ。0.27 で 48kHz になり、テンションが効くのもこれだけ。
    Sing,
    /// 「ハミング」: 歌声だけ。歌い方はソングのものを借りる ([`EngineInfo::teacher_for`])。
    FrameDecode,
    /// 歌い方だけ。歌声には使えない。
    SingingTeacher,
    /// 読み上げ (`talk` / `streaming_talk`)。
    #[default]
    #[serde(other)]
    Talk,
}

/// `/singers` / `/speakers` の応答を読む。
pub fn parse_voices(body: &str) -> Result<Vec<VoiceVoxSinger>> {
    serde_json::from_str(body).context("parsing the VOICEVOX voice list")
}

// ---------------------------------------------------------------------------
// エンジンの身元
// ---------------------------------------------------------------------------

/// エンジンの版。`/version` だけでは見分けられない (nixpkgs の 0.25.2 は `latest` と答える) ので、コアの版と組で持つ。
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EngineVersion {
    /// `/version` の答え。
    pub engine: String,
    /// `/core_versions` の答え。
    pub cores: Vec<String>,
}

/// 合成の結果を決めるエンジン側の条件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EngineInfo {
    pub version: EngineVersion,
    /// 自分の歌い方を持つ歌手 ([`StyleKind::Sing`] のスタイル)。
    pub sing_styles: Vec<u32>,
}

impl EngineInfo {
    /// 歌手 `singer_id` を歌わせるときの歌い方 (`/sing_frame_audio_query` の speaker)。自分の歌い方を持つ歌手は
    /// 自分のもの、持たない歌手は [`DEFAULT_SINGING_TEACHER`] (公式エディタの `findInitialSingingTeacher` と同じ選び方)。
    ///
    /// 歌・鍵盤プレビュー・口パクの問い合わせは、どれもこれを通す — 歌い方が違うと音素の長さも変わるので、別々に選ぶと
    /// 口と声がずれる。
    #[must_use]
    pub fn teacher_for(&self, singer_id: u32) -> u32 {
        if self.sing_styles.contains(&singer_id) { singer_id } else { DEFAULT_SINGING_TEACHER }
    }
}

/// [`identify`] の答え。
#[derive(Debug)]
pub struct Identified {
    pub engine: EngineInfo,
    /// エンジンに聞けなかった理由。`None` = いま応答しているエンジンに聞いた。
    ///
    /// 理由がある間、`engine` は最後に応答したエンジンで代えたもの。キャッシュを引くのには使えるが、計算を頼んでは
    /// いけない ([`Self::answering`]) — その間に立ち上がったのが別の版だと、その歌を `engine` の鍵で置いてしまう。
    pub unconfirmed: Option<anyhow::Error>,
}

impl Identified {
    /// 計算を頼んでよいエンジン = いま応答しているもの。
    pub fn answering(&self) -> Result<&EngineInfo> {
        match &self.unconfirmed {
            None => Ok(&self.engine),
            Some(e) => anyhow::bail!("VOICEVOX のエンジンが応答しない: {e:#}"),
        }
    }
}

/// いまのエンジンを確かめる。応答が無ければ最後に応答したエンジン (`dirs` に書いてある) で代え、それも無ければ `Err`。
///
/// `get` は path (`/version` など) を受けて応答の本文を返す。成功以外の status は `Err` にすること。
pub fn identify(dirs: Option<&AppDirs>, get: impl Fn(&str) -> Result<String>) -> Result<Identified> {
    let seen = dirs.map(AppDirs::voicevox_engine_seen);
    let last = seen.as_deref().and_then(read_seen);
    match (ask(last.as_ref(), get), last) {
        (Ok(engine), last) => {
            if last.as_ref() != Some(&engine) {
                tracing::info!(version = ?engine.version, last = ?last.map(|l| l.version), "VOICEVOX のエンジンが前回と違う");
                if let Some(path) = seen {
                    write_seen(&path, &engine);
                }
            }
            Ok(Identified { engine, unconfirmed: None })
        }
        (Err(e), Some(engine)) => Ok(Identified { engine, unconfirmed: Some(e) }),
        (Err(e), None) => Err(e.context("VOICEVOX のエンジンに版を聞けず、前に応答した記録も無い")),
    }
}

/// エンジンに版と歌手を聞く。版が `last` と同じなら歌手の一覧 (`/singers`) は読まない。
fn ask(last: Option<&EngineInfo>, get: impl Fn(&str) -> Result<String>) -> Result<EngineInfo> {
    let version = EngineVersion {
        engine: serde_json::from_str(&get("/version")?).context("parsing /version")?,
        cores: serde_json::from_str(&get("/core_versions")?).context("parsing /core_versions")?,
    };
    if let Some(last) = last.filter(|l| l.version == version) {
        return Ok(last.clone());
    }
    let sing_styles = parse_voices(&get("/singers")?)?
        .iter()
        .flat_map(|s| &s.styles)
        .filter(|st| st.kind == StyleKind::Sing)
        .map(|st| st.id)
        .collect();
    Ok(EngineInfo { version, sing_styles })
}

/// 記録が無い / 読めないなら `None` (次に応答したときに書き直す)。
fn read_seen(path: &Path) -> Option<EngineInfo> {
    let text = std::fs::read_to_string(path).ok()?;
    serde_json::from_str(&text)
        .inspect_err(|e| tracing::warn!(error = %e, path = %path.display(), "最後に応答したエンジンの記録が読めない"))
        .ok()
}

/// 書けなくても合成はできる (次の起動で、エンジンの応答を待つだけ)。
fn write_seen(path: &Path, engine: &EngineInfo) {
    let written = serde_json::to_vec(engine).map_err(std::io::Error::from).and_then(|json| {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)?;
        }
        crate::atomic_file::write_replace(path, &json)
    });
    if let Err(e) = written {
        tracing::warn!(error = %e, path = %path.display(), "最後に応答したエンジンを記録できない");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    /// 0.27.0 の応答の形 (要る項目だけ)。
    const SINGERS: &str = r#"[
        {"name":"波音リツ","speaker_uuid":"x","styles":[
            {"name":"ノーマル","id":6000,"type":"sing"},
            {"name":"ノーマル","id":3009,"type":"frame_decode"}]},
        {"name":"先生","speaker_uuid":"y","styles":[{"name":"ノーマル","id":7000,"type":"singing_teacher"}]}
    ]"#;

    fn engine(version: &'static str) -> impl Fn(&str) -> Result<String> {
        move |path| match path {
            "/version" => Ok(format!("\"{version}\"")),
            "/core_versions" => Ok(r#"["0.17.0"]"#.into()),
            "/singers" => Ok(SINGERS.into()),
            other => anyhow::bail!("unexpected {other}"),
        }
    }

    #[test]
    fn style_kinds_follow_the_response_type() {
        let voices = parse_voices(SINGERS).unwrap();
        let kinds: Vec<StyleKind> = voices.iter().flat_map(|v| &v.styles).map(|s| s.kind).collect();
        assert_eq!(kinds, [StyleKind::Sing, StyleKind::FrameDecode, StyleKind::SingingTeacher]);
        // `/speakers`: 0.25 は talk、0.27 は streaming_talk。型の無い応答も読み上げ。
        let talk = r#"[{"name":"ずんだもん","styles":[
            {"name":"ノーマル","id":3,"type":"streaming_talk"},{"name":"あまあま","id":1,"type":"talk"},{"name":"ツンツン","id":7}]}]"#;
        assert!(parse_voices(talk).unwrap()[0].styles.iter().all(|s| s.kind == StyleKind::Talk));
    }

    /// ソングの歌手は自分の歌い方、それ以外は既定の歌い方で歌う。
    #[test]
    fn songs_use_their_own_teacher() {
        let info = ask(None, engine("0.27.0")).unwrap();
        assert_eq!(info.teacher_for(6000), 6000);
        assert_eq!(info.teacher_for(3009), DEFAULT_SINGING_TEACHER);
        let with_sayo = EngineInfo { sing_styles: vec![6000, 6001], ..info };
        assert_eq!(with_sayo.teacher_for(6001), 6001);
    }

    /// 応答したエンジンを憶え、応答が無い間はそれで代える。版が変わったら読み直す。
    #[test]
    fn remembers_the_last_engine_that_answered() {
        let dir = tempfile::tempdir().unwrap();
        let dirs = AppDirs::under(dir.path().join("daw_01"));
        let dirs = Some(&dirs);
        let down = |_: &str| -> Result<String> { anyhow::bail!("connection refused") };

        // 一度も応答していなければ代わりが無い。理由は残す。
        let reason = format!("{:#}", identify(dirs, down).unwrap_err());
        assert!(reason.contains("connection refused"), "{reason}");

        let first = identify(dirs, engine("0.25.2")).unwrap();
        assert!(first.unconfirmed.is_none());
        let while_down = identify(dirs, down).unwrap();
        assert_eq!(while_down.engine, first.engine);
        assert!(while_down.unconfirmed.is_some());

        // 同じ版なら歌手の一覧は読まない。
        let asked = RefCell::new(Vec::new());
        let count = |version| {
            let answer = engine(version);
            let asked = &asked;
            move |path: &str| {
                asked.borrow_mut().push(path.to_string());
                answer(path)
            }
        };
        identify(dirs, count("0.25.2")).unwrap();
        assert!(!asked.borrow().iter().any(|p| p == "/singers"), "{:?}", asked.borrow());

        let updated = identify(dirs, count("0.27.0")).unwrap();
        assert_ne!(updated.engine, first.engine);
        assert!(asked.borrow().iter().any(|p| p == "/singers"));
        assert_eq!(identify(dirs, down).unwrap().engine, updated.engine);
    }
}
