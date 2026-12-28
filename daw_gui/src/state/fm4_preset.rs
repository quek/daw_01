//! 内蔵 FM シンセの音色の一覧 / 保存の画面の状態。

use common::fm4_presets::{Category, factory};
use common::recovery::DocId;
use daw_ui_renderer::Rect;

use crate::app::ParamSurface;
use crate::fm4_preset_store::UserPreset;
use crate::state::EditScope;
use crate::state::track_preset::RowAction;

/// 音色 1 つの住所。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PresetKey {
    /// 付属音色 ([`factory`] の添字)。
    Factory(usize),
    User(DocId),
}

/// 一覧の左の欄。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    All,
    Category(Category),
    /// 自分で保存した音色。
    Mine,
}

/// 一覧の 1 行。
#[derive(Debug, Clone, Copy)]
pub struct Entry<'a> {
    pub key: PresetKey,
    pub name: &'a str,
    pub category: Category,
    pub values: &'a [f32],
}

/// 付属と自分の音色を合わせた並び (種類の順、同じ種類の中は付属が先)。
#[must_use]
pub fn entries(user: &[UserPreset]) -> Vec<Entry<'_>> {
    let factory = factory().iter().enumerate().map(|(i, p)| Entry {
        key: PresetKey::Factory(i),
        name: p.name,
        category: p.category,
        values: &p.values,
    });
    let user = user.iter().map(|p| Entry {
        key: PresetKey::User(p.id),
        name: &p.name,
        category: p.category,
        values: &p.values,
    });
    let mut out: Vec<_> = factory.chain(user).collect();
    out.sort_by_key(|e| e.category);
    out
}

#[derive(Debug, Clone, Default)]
pub struct Fm4PresetUi {
    pub browser: Option<Browser>,
    pub save: Option<SaveDialog>,
}

impl Fm4PresetUi {
    #[must_use]
    pub fn is_open(&self) -> bool {
        self.browser.is_some() || self.save.is_some()
    }
}

#[derive(Debug, Clone)]
pub struct Browser {
    pub device_id: u64,
    pub anchor: Rect,
    /// 開いた所。浮かぶ画面から開いた一覧は、その画面と一緒に閉じる。
    pub surface: ParamSurface,
    pub tab: Tab,
    pub query: String,
    pub row_action: Option<RowAction>,
    /// 選んでいる行が見える所まで送る (開いた直後と ↑↓ の後)。
    pub reveal: bool,
    /// この一覧で最初に試したときの undo の段。続けて試した分はここへ入る。
    pub step: Option<EditScope>,
}

impl Browser {
    /// 左の欄と検索語に合うもの。
    #[must_use]
    pub fn visible<'a>(&self, user: &'a [UserPreset]) -> Vec<Entry<'a>> {
        let query = self.query.trim().to_lowercase();
        let mut out = entries(user);
        out.retain(|e| {
            let in_tab = match self.tab {
                Tab::All => true,
                Tab::Category(c) => e.category == c,
                Tab::Mine => matches!(e.key, PresetKey::User(_)),
            };
            in_tab && (query.is_empty() || e.name.to_lowercase().contains(&query))
        });
        out
    }
}

#[derive(Debug, Clone)]
pub struct SaveDialog {
    pub device_id: u64,
    pub name: String,
    pub category: Category,
    /// 同じ名前があり、上書きしてよいか聞いている。名前を変えると消える。
    pub confirm_overwrite: bool,
}
