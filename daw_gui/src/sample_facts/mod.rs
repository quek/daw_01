//! 素材が何の音かの見立て: 種類のタグ・ループか単発か・BPM・キー・長さ (`docs/plan_browser.md` §6)。
//!
//! 材料は 2 つ。名前とフォルダ名 ([`names`]、走査のたびに読み直す) と、中身 ([`sound`]、重いので [`store`] に残す)。
//! 名前は人が付けたものなので先に信じ、名前から言い切れないところを中身で確かめるか、補う ([`Facts::of`])。

pub mod names;
pub mod sound;
pub mod store;
pub mod worker;

/// 種類のタグ。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Tag {
    Kick,
    Snare,
    Clap,
    Hat,
    Cymbal,
    Tom,
    Perc,
    Drums,
    Bass,
    Synth,
    Pad,
    Keys,
    Guitar,
    Strings,
    Brass,
    Chord,
    Vocal,
    Fx,
}

impl Tag {
    pub const ALL: [Self; 18] = [
        Self::Kick,
        Self::Snare,
        Self::Clap,
        Self::Hat,
        Self::Cymbal,
        Self::Tom,
        Self::Perc,
        Self::Drums,
        Self::Bass,
        Self::Synth,
        Self::Pad,
        Self::Keys,
        Self::Guitar,
        Self::Strings,
        Self::Brass,
        Self::Chord,
        Self::Vocal,
        Self::Fx,
    ];

    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Kick => "キック",
            Self::Snare => "スネア",
            Self::Clap => "クラップ",
            Self::Hat => "ハイハット",
            Self::Cymbal => "シンバル",
            Self::Tom => "タム",
            Self::Perc => "パーカッション",
            Self::Drums => "ドラム",
            Self::Bass => "ベース",
            Self::Synth => "シンセ",
            Self::Pad => "パッド",
            Self::Keys => "鍵盤",
            Self::Guitar => "ギター",
            Self::Strings => "ストリングス",
            Self::Brass => "管楽器",
            Self::Chord => "コード",
            Self::Vocal => "ボーカル",
            Self::Fx => "効果音",
        }
    }
}

/// [`Tag`] の集合。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TagSet(u32);

impl TagSet {
    #[must_use]
    pub fn has(self, tag: Tag) -> bool {
        self.0 & 1 << tag as u32 != 0
    }

    pub fn add(&mut self, tag: Tag) {
        self.0 |= 1 << tag as u32;
    }

    #[must_use]
    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    pub fn iter(self) -> impl Iterator<Item = Tag> {
        Tag::ALL.into_iter().filter(move |t| self.has(*t))
    }

    /// 音程の無い打楽器・効果音だけか (名前の中の 1 文字を音名と読まない)。
    fn is_unpitched(self) -> bool {
        use Tag::{Clap, Cymbal, Drums, Fx, Hat, Kick, Perc, Snare, Tom};
        let unpitched = [Kick, Snare, Clap, Hat, Cymbal, Tom, Perc, Drums, Fx];
        !self.is_empty() && self.iter().all(|t| unpitched.contains(&t))
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shape {
    Loop,
    OneShot,
}

impl Shape {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Loop => "ループ",
            Self::OneShot => "単発",
        }
    }
}

/// 主音と、分かれば長調 / 短調。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Key {
    /// 0 = C。
    pub tonic: u8,
    pub minor: Option<bool>,
}

impl Key {
    #[must_use]
    pub fn label(self) -> String {
        let tonic = TONICS[usize::from(self.tonic % 12)];
        match self.minor {
            Some(true) => format!("{tonic}m"),
            Some(false) => format!("{tonic} maj"),
            None => tonic.to_string(),
        }
    }

    /// 同じ音階の調 (平行調) か、同じ主音。
    #[must_use]
    pub fn fits(self, song: Self) -> bool {
        let major = |k: Self| if k.minor == Some(true) { (k.tonic + 3) % 12 } else { k.tonic };
        match (self.minor, song.minor) {
            (Some(_), Some(_)) => major(self) == major(song),
            _ => self.tonic == song.tonic,
        }
    }
}

pub const TONICS: [&str; 12] = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// 1 つの素材の見立て。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Facts {
    pub tags: TagSet,
    pub shape: Option<Shape>,
    pub bpm: Option<f32>,
    pub key: Option<Key>,
    /// 長さ (秒)。中身を見るまでは無い。
    pub secs: Option<f32>,
    /// BPM / キーは音からの推定 (名前にもファイルの印にも無い)。
    pub bpm_guessed: bool,
    pub key_guessed: bool,
}

impl Facts {
    /// 名前から分かることと、中身を見ていればそこから分かることを合わせる。
    #[must_use]
    pub fn of(name: &names::NameFacts, sound: Option<&sound::SoundFacts>) -> Self {
        let Some(sound) = sound else {
            return Self { tags: name.tags, shape: name.shape, bpm: name.bpm, key: name.key, ..Self::default() };
        };
        let secs = sound.secs;
        let shape = name.shape.or(sound.shape);
        // 「120」だけの数字は、その速さで長さが拍にちょうど収まるときに BPM と読む。
        let counted = name.bpm_maybe.iter().flatten().copied().find(|bpm| whole_beats(secs, *bpm).is_some());
        let marked = (shape != Some(Shape::OneShot)).then_some(sound.marked_bpm).flatten();
        let written = name.bpm.or(counted).or(marked);
        let guess = (shape == Some(Shape::Loop)).then_some(sound.guessed_bpm).flatten();
        // 1 文字の音名は、音に出ているときだけ。
        let letter = name.key_maybe.filter(|k| sound.hears(k.tonic) && !name.tags.is_unpitched());
        let known = name.key.or(letter).or(sound.marked_key);
        let pitched = !name.tags.is_unpitched();
        Self {
            tags: if name.tags.is_empty() { sound.tags } else { name.tags },
            shape,
            bpm: written.or(guess),
            key: known.or(sound.guessed_key.filter(|_| pitched)),
            secs: Some(secs),
            bpm_guessed: written.is_none() && guess.is_some(),
            key_guessed: known.is_none(),
        }
    }
}

/// `secs` が、`bpm` でちょうど何拍か (2 拍以上、半端はファイルの端の丸めの分だけ許す)。
#[must_use]
pub fn whole_beats(secs: f32, bpm: f32) -> Option<u32> {
    let beats = secs * bpm / 60.0;
    let whole = beats.round();
    (whole >= 2.0 && (beats - whole).abs() <= 0.03 + beats * 0.0015).then_some(whole as u32)
}

/// 絞り込み (曲のテンポ・キーは数に直してある)。
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Wants {
    pub tag: Option<Tag>,
    pub shape: Option<Shape>,
    pub tempo: Option<Tempo>,
    pub key: Option<Key>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tempo {
    /// 以上、未満。
    Between(f32, f32),
    /// 伸び縮みが目立たないくらい近い (倍と半分も)。
    Near(f32),
}

impl Wants {
    #[must_use]
    pub fn any(&self) -> bool {
        *self != Self::default()
    }

    #[must_use]
    pub fn allow(&self, facts: &Facts) -> bool {
        self.tag.is_none_or(|t| facts.tags.has(t))
            && self.shape.is_none_or(|s| facts.shape == Some(s))
            && self.key.is_none_or(|k| facts.key.is_some_and(|f| f.fits(k)))
            && self.tempo.is_none_or(|t| facts.bpm.is_some_and(|bpm| t.holds(bpm)))
    }
}

impl Tempo {
    fn holds(self, bpm: f32) -> bool {
        match self {
            Self::Between(from, to) => (from..to).contains(&bpm),
            Self::Near(song) => [0.5, 1.0, 2.0].iter().any(|by| (bpm * by / song - 1.0).abs() <= 0.06),
        }
    }
}

/// 一覧の並べ方。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Order {
    /// 検索によく当たった順 (検索していなければ木のまま)。
    #[default]
    Best,
    Name,
    Bpm,
    Length,
    /// 同じ数なら同じ並び。
    Random(u64),
}

impl Order {
    /// `name` を、この `seed` でのばらばらな順の数にする。
    #[must_use]
    pub fn shuffled(seed: u64, name: &(impl std::hash::Hash + ?Sized)) -> u64 {
        use std::hash::{DefaultHasher, Hasher};
        let mut hasher = DefaultHasher::new();
        hasher.write_u64(seed);
        name.hash(&mut hasher);
        hasher.finish()
    }

    /// BPM と長さの順で使う数 (分からないものは最後)。
    #[must_use]
    pub fn measure(self, facts: &Facts) -> f32 {
        let value = if self == Self::Bpm { facts.bpm } else { facts.secs };
        value.unwrap_or(f32::INFINITY)
    }
}
