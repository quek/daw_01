//! r.md #165: プロジェクトを開いたときに読み込めなかったもの (プラグイン / メディアファイル) の記録。
//!
//! 開いてから **読み込みが全部確定するまで** (plugin の応答待ちと asset decode が空になるまで) 集め、確定した時点で
//! 1 枚の一覧 (`view::load_report_modal`) にする。一覧は閉じたら捨てる — 画面に印は残さない (ユーザー決定)。
//!
//! プラグインの「読み込めなかった」の正本はここではなく、インスペクタの「未ロード」と同じ
//! `ProjectIpc::failed_plugin_loads` (この PC に無い / 一覧が無い / 読み込みに失敗した) と、host の帳簿
//! (`loaded_devices` / `plugin_tx`) — 一覧は確定した時点でそれらから導く (`AppData::settle_load_report`)。ここに
//! 集めるのは、他に置き場の無い 3 つだけ: 設定を戻せなかった plugin、host が落ちたときに応答待ちだった plugin、
//! 読めなかったメディア。
//!
//! 開く経路 (Open / Open Recent / 復元) が [`LoadReport::begin`] を呼び、曲を差し替える経路
//! (`AppData::teardown_all_loaded_plugins`) が [`LoadReport::clear`] で前の曲の分を捨てる (device / source の id は
//! 曲ごとの空間なので、残すと次の曲の無関係な device を指す)。

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use common::model::SourceRef;
use common::unreadable_plugin::ScanProblem;

/// 読み込めなかったプラグインの理由。
#[derive(Debug, Clone)]
pub enum PluginProblem {
    /// plugin DB に id が無い (この PC に入っていない)。
    NotInstalled,
    /// 入っているが、プラグインを探したときに読めなかった。
    Unreadable(ScanProblem),
    /// plugin DB そのものが無い (起動時のプラグインの走査に失敗した)。
    NoPluginList,
    /// plugin host が読み込みに失敗した (host が返した理由)。
    LoadFailed(String),
    /// 載っていたのに、初期化し直せずに外れた。載せ直しに失敗した物も含む (host が返した理由)。
    Lost(String),
    /// 載っていたのに応答しなくなり、engine が外した。
    Unresponsive,
    /// 呼び出しから戻らず、plugin host ごと起こし直した。ユーザーが頼むまで読み込まない。`was_loaded` = 載っていた。
    Stuck { was_loaded: bool },
    /// 読み込めたが保存した設定を戻せなかった (初期状態で動いている。host が返した理由)。
    StateNotRestored(String),
    /// 読み込みの途中で plugin host が落ちた (この plugin が原因の候補)。
    HostCrashed,
    /// plugin host が落ちたまま戻らない (自動再起動を諦めた / 起こし直さない設定 / 起こし直しに失敗した) ので、
    /// 読み込めていない。
    HostStopped,
}

impl PluginProblem {
    /// 一覧の「なぜ」の欄。
    #[must_use]
    pub fn why(&self) -> &'static str {
        match self {
            Self::NotInstalled => "この PC に入っていません",
            Self::Unreadable(problem) => problem.why(),
            Self::NoPluginList => "プラグインの一覧を作れていません",
            Self::LoadFailed(_) => "読み込みに失敗しました",
            Self::Lost(_) => "初期化できません",
            Self::Unresponsive | Self::Stuck { .. } => "応答しません",
            Self::StateNotRestored(_) => "設定を戻せませんでした (初期状態で動いています)",
            Self::HostCrashed => "読み込み中にプラグインホストが落ちました",
            Self::HostStopped => "プラグインホストが止まっています",
        }
    }

    /// インスペクタの「未ロード」行に出す文: host が返した理由があればそれ、無ければ「なぜ」。
    #[must_use]
    pub fn inspector_text(&self) -> String {
        match self {
            Self::Unreadable(ScanProblem::Failed(reason)) | Self::LoadFailed(reason) | Self::Lost(reason) | Self::StateNotRestored(reason) => reason.clone(),
            _ => self.why().to_string(),
        }
    }

    /// 載っていた plugin の音が、このセッションの途中で出なくなった (最初から読み込めていない物ではない)。
    #[must_use]
    pub fn is_lost(&self) -> bool {
        matches!(self, Self::Lost(_) | Self::Unresponsive | Self::Stuck { was_loaded: true })
    }

    /// host に頼む前に解決できなかった (host が生きていても戻っても読み込めない)。
    #[must_use]
    pub fn is_unresolved(&self) -> bool {
        matches!(self, Self::NotInstalled | Self::Unreadable(_) | Self::NoPluginList)
    }
}

/// 読み込めなかったメディアファイルの理由。
#[derive(Debug)]
pub enum MediaProblem {
    /// 解決したパスにファイルが無い。
    Missing,
    /// ファイルはあるが decode できない (decoder の理由)。
    Unreadable(String),
}

impl MediaProblem {
    /// 一覧の「なぜ」の欄。
    #[must_use]
    pub fn why(&self) -> &'static str {
        match self {
            Self::Missing => "ファイルが見つかりません",
            Self::Unreadable(_) => "ファイルを読み込めません",
        }
    }
}

/// decode スレッドが見つけたメディアの問題 1 件 (`AssetDecodeStaging::failed`)。
#[derive(Debug)]
pub struct MediaFailure {
    pub media: SourceRef,
    /// 解決済みの絶対パス。
    pub path: PathBuf,
    pub problem: MediaProblem,
}

/// 一覧の 1 行。確定した時点の Song から名前を引いて作る写し (一覧を出している間は Song を引き直さない)。
#[derive(Debug, Clone)]
pub struct ProblemRow {
    /// どこで使っているか (トラック名。複数なら「、」で連ねる)。
    pub place: String,
    /// 何が (プラグイン名 / ファイル名)。
    pub what: String,
    /// なぜ (短い一文)。
    pub why: &'static str,
    /// 補足 (形式と id / host の理由 / ファイルのフルパス)。無ければ空。
    pub detail: String,
}

/// 確定した一覧 (どちらかは空でない)。
#[derive(Debug, Clone)]
pub struct ProblemList {
    pub plugins: Vec<ProblemRow>,
    pub files: Vec<ProblemRow>,
}

/// 開いてから確定するまでに集めるもの (他に置き場の無いものだけ。module doc)。
#[derive(Debug, Default)]
pub struct Collected {
    /// 読み込めたが設定を戻せなかった device → host の理由。
    pub state_failed: BTreeMap<u64, String>,
    /// plugin host が落ちたときに応答待ちだった device (落ちた原因の候補)。
    pub crashed: BTreeSet<u64>,
    /// 読めなかった source → (解決済みパス, 理由)。
    pub media: BTreeMap<SourceRef, (PathBuf, MediaProblem)>,
}

/// 1 タブぶんの読み込み結果の記録。
#[derive(Debug, Default)]
pub enum LoadReport {
    /// 何も集めていない / 一覧を閉じた。
    #[default]
    Idle,
    /// 開いた直後から読み込みが確定するまで。
    Collecting(Collected),
    /// 確定した。一覧を出している。
    Ready(ProblemList),
}

impl LoadReport {
    /// 開く経路の入口。前の記録は捨てて集め始める。
    pub fn begin(&mut self) {
        *self = Self::Collecting(Collected::default());
    }

    /// 捨てる (曲の差し替え / 一覧を閉じた)。
    pub fn clear(&mut self) {
        *self = Self::Idle;
    }

    #[must_use]
    pub fn is_collecting(&self) -> bool {
        matches!(self, Self::Collecting(_))
    }

    /// 出す一覧 (確定していれば)。
    #[must_use]
    pub fn ready(&self) -> Option<&ProblemList> {
        match self {
            Self::Ready(list) => Some(list),
            _ => None,
        }
    }

    /// 集めている間だけ `f` を掛ける (それ以外では何もしない)。
    fn collecting(&mut self, f: impl FnOnce(&mut Collected)) {
        if let Self::Collecting(c) = self {
            f(c);
        }
    }

    /// `device` を読み込んだ結果の state の復元 (`SlotPluginLoaded::state_load_error`): `Some` は戻せなかった、
    /// `None` は戻せた / 戻すものが無かった (前に戻せなかった記録は、読み込み直して戻せたので消す)。
    pub fn note_state_load(&mut self, device: u64, error: Option<&str>) {
        self.collecting(|c| match error {
            Some(reason) => {
                c.state_failed.insert(device, reason.to_string());
            }
            None => {
                c.state_failed.remove(&device);
            }
        });
    }

    /// plugin host が落ちたときに応答待ちだった device。
    pub fn note_crashed(&mut self, devices: impl IntoIterator<Item = u64>) {
        self.collecting(|c| c.crashed.extend(devices));
    }

    /// 読めなかったメディア。
    pub fn note_media(&mut self, failure: MediaFailure) {
        self.collecting(|c| {
            c.media.insert(failure.media, (failure.path, failure.problem));
        });
    }
}
