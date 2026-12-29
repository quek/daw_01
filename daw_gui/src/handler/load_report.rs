//! r.md #165: 開いたときに読み込めなかったものの一覧を **確定する** 口。記録 (集める) は `state::load_report` と
//! 各経路 (host の応答 / 切断、asset decode)、出すのは `view::load_report_modal`。

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use common::model::{Song, SourceRef};
use common::unreadable_plugin::ScanProblem;

use crate::state::load_report::{Collected, MediaProblem, ProblemList, ProblemRow};
use crate::state::*;

impl AppData {
    /// 集めている一覧を、開いたときの読み込みが全部確定していれば (plugin の応答待ちも asset decode も無い) 確定する。
    /// 呼ぶのは 2 箇所: 集め始めた口の終わり (`install_song` — 待つものが何も無ければその場で確定) と、
    /// `handle_event` の一番外側の終わり (応答 / 失敗 / host の切断 / decode の完了 / 読み込み中の device を消す編集の
    /// どれで揃っても、その event の副作用が全部済んだ後で見る)。問題が 1 つも無ければ何も出さない。
    pub(crate) fn settle_load_report(&mut self) {
        if self.plugin_loads_pending() || self.cur.media.asset_decode.is_some() {
            return;
        }
        let LoadReport::Collecting(collected) = &self.cur.load_report else {
            return;
        };
        let list = ProblemList {
            plugins: self.plugin_problem_rows(collected),
            files: media_problem_rows(self.cur.song_doc.song(), &collected.media),
        };
        tracing::info!(plugins = list.plugins.len(), files = list.files.len(), "project load settled");
        self.cur.load_report = if list.plugins.is_empty() && list.files.is_empty() {
            LoadReport::Idle
        } else {
            LoadReport::Ready(list)
        };
    }

    /// プラグインの行 (host に載るはずの plugin を信号順に)。理由は確定した時点の帳簿から導く:
    /// 読み込めなかった理由 (`failed_plugin_loads`) → 読み込めたが設定を戻せなかった → host が落ちたときに応答待ち
    /// だった → host が止まったまま。
    fn plugin_problem_rows(&self, collected: &Collected) -> Vec<ProblemRow> {
        let song = self.cur.song_doc.song();
        let pipc = &self.cur.pipc;
        let host_down = self.ipc.plugin_tx.is_none();
        crate::device_addr::host_plugins(song)
            .filter_map(|inst| {
                let loaded = pipc.loaded_devices.contains_key(&inst.id);
                let problem = if let Some(problem) = pipc.failed_plugin_loads.get(&inst.id) {
                    problem.clone()
                } else if loaded {
                    PluginProblem::StateNotRestored(collected.state_failed.get(&inst.id)?.clone())
                } else if collected.crashed.contains(&inst.id) {
                    PluginProblem::HostCrashed
                } else if host_down {
                    PluginProblem::HostStopped
                } else {
                    return None;
                };
                let track = song.device_owner_track(inst.id)?;
                // DB から名前を引けないときは、何を探せばよいかが分かるように形式と id を添える (ファイルにも名前が
                // 無い古いファイルでは名前の欄が id そのものなので、形式だけ)。
                let detail = match &problem {
                    PluginProblem::NotInstalled | PluginProblem::Unreadable(ScanProblem::Crashed | ScanProblem::Hung) | PluginProblem::NoPluginList
                        if inst.name.is_empty() => {
                        inst.format.as_str().to_string()
                    }
                    PluginProblem::NotInstalled | PluginProblem::Unreadable(ScanProblem::Crashed | ScanProblem::Hung) | PluginProblem::NoPluginList => {
                        format!("{} {}", inst.format.as_str(), inst.plugin_id)
                    }
                    PluginProblem::Unreadable(ScanProblem::Failed(reason))
                    | PluginProblem::LoadFailed(reason)
                    | PluginProblem::Lost(reason)
                    | PluginProblem::StateNotRestored(reason) => {
                        reason.clone()
                    }
                    PluginProblem::Unresponsive | PluginProblem::Stuck { .. } | PluginProblem::HostCrashed | PluginProblem::HostStopped => String::new(),
                };
                Some(ProblemRow {
                    place: song.track_display_name(track).into_owned(),
                    what: self.resolve_name(inst),
                    why: problem.why(),
                    detail,
                })
            })
            .collect()
    }
}

/// ファイルの行 (使っているトラックの並び順)。どのクリップも使っていない source は鳴りも映りもしないので出さない
/// (pool は Undo のために参照の無い entry も持ち続ける)。使っているかの判定は [`Song::for_each_source_use`]
/// (保存時の pool の整理と同じ)。
fn media_problem_rows(song: &Song, problems: &BTreeMap<SourceRef, (PathBuf, MediaProblem)>) -> Vec<ProblemRow> {
    if problems.is_empty() {
        return Vec::new();
    }
    // source → 使っているトラック (最初に出てきた順)。
    let mut order: HashMap<SourceRef, usize> = HashMap::new();
    let mut users: Vec<(SourceRef, &(PathBuf, MediaProblem), Vec<u32>)> = Vec::new();
    song.for_each_source_use(|track, source| {
        let Some(problem) = problems.get(&source) else { return };
        let at = *order.entry(source).or_insert_with(|| {
            users.push((source, problem, Vec::new()));
            users.len() - 1
        });
        if !users[at].2.contains(&track) {
            users[at].2.push(track);
        }
    });
    users
        .into_iter()
        .map(|(source, (path, problem), tracks)| {
            let place = tracks.iter().map(|&t| song.track_display_name(t)).collect::<Vec<_>>().join("、");
            // 画像は on-disk の名前が content addressing で潰れている (日本語名は `_`) ので、import 元の名前で出す。
            let image_name = match source {
                SourceRef::Image(id) => song.media.image_sources.get(&id).map(|s| s.display_name().into_owned()),
                SourceRef::Audio(_) | SourceRef::Video(_) => None,
            };
            let what = image_name.unwrap_or_else(|| {
                path.file_name().map_or_else(|| path.display().to_string(), |n| n.to_string_lossy().into_owned())
            });
            let shown = path.display().to_string();
            let detail = match problem {
                MediaProblem::Missing => shown,
                // decoder の理由にパスが入っていることが多い (二度は出さない)。
                MediaProblem::Unreadable(reason) if reason.contains(&shown) => reason.clone(),
                MediaProblem::Unreadable(reason) => format!("{reason} ({shown})"),
            };
            ProblemRow { place, what, why: problem.why(), detail }
        })
        .collect()
}
