//! plugin の返す、param の値の文字の控え。[`super::PluginParamTable`] の device ごとに 1 つ。
//!
//! 画面は [`ParamTexts::text`] で引くだけで、控えに無い値が「聞く値」に積まれる。聞くのはフレームの終わりに 1 度、
//! 前の答えが返ってからなので、回数は「値が変わった分」までで、画面の更新の回数にはならない。

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::{Duration, Instant};

use common::model::AutomationPointKey;

/// これより長く答えが無ければ、文字を待たずに数値で出す (固まった plugin の欄に、前の値の文字を残さない)。
const ANSWER_WAIT: Duration = Duration::from_millis(500);
/// 控える値の数の上限 (ドラッグは 1 回ごとに違う値を聞く)。
const MAX_KNOWN: usize = 4096;

/// 文字を出す場所。答えを待つ間は、同じ場所に最後に出した文字のままにする。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextSite {
    /// param のいまの値 (Par・レーンの既定値)。
    Base,
    /// 点をドラッグしている間の値。
    Drag,
    /// 前の文字を残さない場所 (値域の端・点の入力欄)。
    Fixed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ParamText {
    Text(Rc<str>),
    /// 答えを待っている。`Some` = それまで出しておく文字。
    Waiting(Option<Rc<str>>),
    /// plugin は文字を出せない。数値で出す。
    Number,
}

/// 打った文字を読んでもらった値の行き先。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedInto {
    /// param の値そのもの。
    Base { param_id: u32 },
    Point(AutomationPointKey),
}

#[derive(Debug)]
struct Known {
    text: Option<Rc<str>>,
    /// plugin が「文字が変わった」と言った後、まだ聞き直していない。
    stale: bool,
}

#[derive(Debug, Default)]
pub(super) struct ParamTexts {
    /// (param id, 値の bit) →。
    known: HashMap<(u32, u64), Known>,
    shown: HashMap<(u32, TextSite), Rc<str>>,
    wanted: HashSet<(u32, u64)>,
    /// 答えを待っている問い合わせを送った時刻。
    asked: Option<Instant>,
    /// 答えを待っている、打った文字 (要求の番号 →)。
    pub(super) typed: HashMap<u64, TypedInto>,
}

impl ParamTexts {
    pub(super) fn text(&mut self, param_id: u32, value: f64, site: TextSite) -> ParamText {
        let key = (param_id, value.to_bits());
        let known = self.known.get(&key);
        if known.is_none_or(|k| k.stale) {
            self.wanted.insert(key);
        }
        match known.map(|k| k.text.clone()) {
            Some(Some(text)) => {
                if site != TextSite::Fixed {
                    self.shown.insert((param_id, site), text.clone());
                }
                ParamText::Text(text)
            }
            Some(None) => ParamText::Number,
            None if self.asked.is_some_and(|at| at.elapsed() > ANSWER_WAIT) => ParamText::Number,
            None => ParamText::Waiting(self.shown.get(&(param_id, site)).cloned()),
        }
    }

    /// いま聞く値。答えを待っている間は空 (まだ要る値は、次のフレームがまた積む)。
    pub(super) fn take_wanted(&mut self) -> Vec<(u32, f64)> {
        let wanted = std::mem::take(&mut self.wanted);
        if wanted.is_empty() || self.asked.is_some() {
            return Vec::new();
        }
        self.asked = Some(Instant::now());
        wanted.into_iter().map(|(id, bits)| (id, f64::from_bits(bits))).collect()
    }

    pub(super) fn answered(&mut self, texts: Vec<(u32, f64, Option<String>)>) {
        self.asked = None;
        if self.known.len() + texts.len() > MAX_KNOWN {
            self.known.clear();
        }
        for (id, value, text) in texts {
            self.known.insert((id, value.to_bits()), Known { text: text.map(Rc::from), stale: false });
        }
    }

    pub(super) fn mark_stale(&mut self) {
        self.known.values_mut().for_each(|k| k.stale = true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &str) -> ParamText {
        ParamText::Text(t.into())
    }

    /// 聞くのは変わった値だけ、1 度に 1 組。待つ間は前の文字のままにする。
    #[test]
    fn each_value_is_asked_once_and_one_batch_at_a_time() {
        let mut t = ParamTexts::default();
        assert_eq!(t.text(1, 0.5, TextSite::Base), ParamText::Waiting(None));
        t.text(1, 0.5, TextSite::Fixed);
        assert_eq!(t.take_wanted(), [(1, 0.5)]);
        t.text(1, 0.6, TextSite::Base);
        assert!(t.take_wanted().is_empty(), "前の答えを待つ");
        t.answered(vec![(1, 0.5, Some("50 %".into()))]);
        assert_eq!(t.text(1, 0.5, TextSite::Base), text("50 %"));
        assert!(t.take_wanted().is_empty(), "同じ値は聞き直さない");
        assert_eq!(t.text(1, 0.6, TextSite::Base), ParamText::Waiting(Some("50 %".into())));
        assert_eq!(t.text(1, 0.6, TextSite::Fixed), ParamText::Waiting(None));
        assert_eq!(t.take_wanted(), [(1, 0.6)]);
        t.answered(vec![(1, 0.6, None)]);
        assert_eq!(t.text(1, 0.6, TextSite::Base), ParamText::Number);
        t.mark_stale();
        assert_eq!(t.text(1, 0.5, TextSite::Base), text("50 %"), "聞き直す間も出しておく");
        assert_eq!(t.take_wanted(), [(1, 0.5)]);
    }
}
