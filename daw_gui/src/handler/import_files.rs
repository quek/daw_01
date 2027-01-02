//! handler::import_files — 落としたファイルを、種類が混ざっていても 1 つの並びとして取り込む。種類ごとの取り込みは
//! `handler::media` で、全部が 1 つの配置先 ([`ImportPlacement`]) を順に進める (種類ごとに数え直すと、後の種類が前のものと
//! 同じセル / 同じ拍に重なって消す)。

use std::fmt::Display;
use std::path::{Path, PathBuf};

use common::model::TrackSlot;

use super::media::import_cell_index;
use crate::app_types::ImportTrackTarget;
use crate::browser_index::FileKind as Kind;
use crate::state::AppData;

/// 次の 1 件を置く所 ([`AppData::begin_placement`])。
#[derive(Clone, Copy, Debug)]
pub(crate) struct ImportPlacement {
    pub(super) target: ImportTrackTarget,
    /// 既存 track の id。`None` = 1 件ごとに `slot` へ新規 track を作る。
    pub(super) fixed_dest: Option<u32>,
    /// 次に作る新規 track の位置 (作るたびに、作った track の直下へ進む)。
    pub(super) slot: TrackSlot,
    pub(super) next_start_beat: f64,
    /// 既存のセルへの drop で、2 件目以降を次のシーンへ送る量。
    pub(super) cell_offset: usize,
    /// ブラウザから: テンポの分かるループは、試聴したとおりの拍の数で置く。
    pub(super) from_browser: bool,
}

impl ImportPlacement {
    /// セル行きなら、次の 1 件のシーン (表示順)。
    pub(super) fn cell_index(&self) -> Option<usize> {
        import_cell_index(self.target, self.cell_offset)
    }

    /// 長さ `len` の 1 件を置いた。`new_track` = そのために最後に作ったトラック (次に作るものはその直下)。既存のトラックへ
    /// 置いているなら、次の件は後ろ (セルなら次のシーン) へ送る。
    pub(super) fn placed(&mut self, len: f64, new_track: Option<u32>) {
        if let Some(id) = new_track {
            self.slot = TrackSlot::After(id);
        }
        if self.fixed_dest.is_some() {
            self.next_start_beat += len;
            self.cell_offset += 1;
        }
    }
}

/// 取り込みの結果。
#[derive(Debug, Default)]
pub(crate) struct ImportReport {
    pub(super) files: usize,
    errors: Vec<String>,
    pub(super) midi: MidiTally,
}

/// MIDI の取り込みの内訳。
#[derive(Debug, Default)]
pub(super) struct MidiTally {
    pub clips: usize,
    pub notes: usize,
    pub created_tracks: usize,
    pub lyrics_cut: usize,
    pub dropped_events: usize,
    pub tempo_adopted: bool,
}

impl ImportReport {
    pub(super) fn fail(&mut self, path: &Path, error: &dyn Display) {
        self.errors.push(format!("{}: {error}", path.display()));
    }

    /// 置き場を用意できず、1 つも置けなかった。
    pub(super) fn unplaced(paths: &[PathBuf], reason: &str) -> Self {
        let mut report = Self::default();
        paths.iter().for_each(|path| report.fail(path, &reason));
        report
    }

    pub(super) fn add(&mut self, other: Self) {
        self.files += other.files;
        self.errors.extend(other.errors);
        self.midi.clips += other.midi.clips;
        self.midi.notes += other.midi.notes;
        self.midi.created_tracks += other.midi.created_tracks;
        self.midi.lyrics_cut += other.midi.lyrics_cut;
        self.midi.dropped_events += other.midi.dropped_events;
        self.midi.tempo_adopted |= other.midi.tempo_adopted;
    }

    fn message(&self, label: &str) -> String {
        let errors = self.errors.join(" / ");
        if self.files == 0 {
            return format!("{label} 失敗: {errors}");
        }
        let mut msg = format!("{label} 完了: {} ファイル", self.files);
        let m = &self.midi;
        if m.clips > 0 {
            msg += &format!("、MIDI {} トラック / {} ノート", m.clips, m.notes);
        }
        if m.tempo_adopted {
            msg += "、テンポを取り込み";
        }
        if m.dropped_events > 0 {
            msg += &format!("、CC / ピッチベンド等 {} イベントは非対応のため破棄", m.dropped_events);
        }
        if m.lyrics_cut > 0 {
            msg += &format!("、1 つのノートに 2 音以上あった歌詞 {} 個は頭の音だけ", m.lyrics_cut);
        }
        if m.created_tracks > 0 {
            msg += "、新規トラックには音源が入っていません";
        }
        if !self.errors.is_empty() {
            msg += &format!(" ({} 件エラー: {errors})", self.errors.len());
        }
        msg
    }
}

/// 音声は中身で見分けるので、拡張子で決まらないものは音声として開いてみる。
fn kind_of(path: &Path) -> Kind {
    match Kind::of(path) {
        Some(kind @ (Kind::Midi | Kind::Video | Kind::Image)) => kind,
        _ => Kind::Audio,
    }
}

impl AppData {
    /// 落としたファイル `paths` を、並びの順に置く。アレンジでは MIDI だけ最後に回す (全部の MIDI が落とした拍を原点に、下へ
    /// 積まれるため)。ほかの種類と一緒なら、MIDI は全部下の新しいトラックへ置く。
    pub(crate) fn action_import_files(&mut self, paths: Vec<PathBuf>, target: ImportTrackTarget, target_beat: Option<f64>) {
        self.import_files_at(paths, self.begin_placement(target, target_beat));
    }

    pub(super) fn import_files_at(&mut self, mut paths: Vec<PathBuf>, start: ImportPlacement) {
        let mut at = start;
        if at.cell_index().is_none() {
            paths.sort_by_key(|p| kind_of(p) == Kind::Midi);
        }
        let mut report = ImportReport::default();
        let mut placed_others = false;
        for same_kind in paths.chunk_by(|a, b| kind_of(a) == kind_of(b)) {
            let one = match kind_of(&same_kind[0]) {
                Kind::Midi => {
                    if at.cell_index().is_none() && placed_others {
                        // 音声などの後ろへ続けると、素材の端数の長さだけ全部の音符が小節線からずれる。
                        (at.fixed_dest, at.next_start_beat) = (None, start.next_start_beat);
                    }
                    self.import_midi_files(same_kind, &mut at)
                }
                Kind::Video => self.import_video_files(same_kind, &mut at),
                Kind::Image => self.import_image_files(same_kind, &mut at),
                Kind::Audio | Kind::Project => self.import_audio_files(same_kind, &mut at),
            };
            let Some(one) = one else { return };
            placed_others |= one.files > 0;
            report.add(one);
        }
        self.report_import("取り込み", Some(report));
    }

    /// 結果をステータスバーへ。`None` = 途中で続けられなくなった (理由はもう出した)。
    pub(super) fn report_import(&mut self, label: &str, report: Option<ImportReport>) {
        if let Some(report) = report.filter(|r| r.files > 0 || !r.errors.is_empty()) {
            self.ui_ephemeral.status_message = report.message(label);
        }
    }
}
