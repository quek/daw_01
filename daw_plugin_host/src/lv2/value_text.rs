//! LV2 の値の文字。プラグインに文字を作る口は無く、TTL の選択肢の名前 (`lv2:scalePoint`) と単位 (`units:unit`) から作る。

use super::ffi::LilvNode;
use super::world::{Lv2World, node_f32, node_string};
use crate::param_text::{with_unit, without_unit};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ValueText {
    /// (値, 名前)。
    points: Vec<(f32, String)>,
    unit: Option<String>,
}

impl ValueText {
    /// `subject` = ポートか `lv2:Parameter` の node。
    pub fn read(world: &Lv2World, subject: *const LilvNode) -> Self {
        let nodes = &world.nodes;
        let mut this = Self::default();
        world.for_each_object(subject, nodes.scale_point, |point| {
            let mut value = None;
            world.for_each_object(point, nodes.rdf_value, |v| value = node_f32(v));
            let label = world.objects(point, nodes.rdfs_label).into_iter().next();
            this.points.extend(value.zip(label));
        });
        world.for_each_object(subject, nodes.unit, |unit| {
            let own = || world.objects(unit, nodes.unit_symbol).into_iter().next();
            this.unit = standard_unit(&node_string(unit)).map(str::to_owned).or_else(own).filter(|u| !u.is_empty());
        });
        this
    }

    /// 選択肢の名前も単位も無ければ `None` (ただの数字)。`whole` (整数の段) は、丸めて読む。
    pub fn text(&self, value: f64, whole: bool) -> Option<String> {
        #[allow(clippy::cast_possible_truncation)]
        let name = |value: f64| self.points.iter().find(|(at, _)| (at - value as f32).abs() <= at.abs() * 1e-5);
        // 選択肢の値は、整数とは限らない。
        if let Some((_, name)) = name(value).or_else(|| name(value.round()).filter(|_| whole)) {
            return Some(name.clone());
        }
        if whole {
            let number = format!("{:.0}", value.round());
            return Some(self.unit.as_deref().map_or(number.clone(), |unit| with_unit(&number, unit)));
        }
        let digits = match value.abs() {
            1000.0.. => 0,
            100.0.. => 1,
            10.0.. => 2,
            _ => 3,
        };
        Some(with_unit(&format!("{value:.digits$}"), self.unit.as_deref()?))
    }

    pub fn value(&self, text: &str) -> Option<f64> {
        let name = self.points.iter().find(|(_, name)| name.trim().eq_ignore_ascii_case(text));
        name.map(|(at, _)| f64::from(*at)).or_else(|| without_unit(text, self.unit.as_deref().unwrap_or("")).parse().ok())
    }
}

/// 規格の単位の記号 (`units.ttl` の `units:symbol`)。規格の bundle が探索パスに無くても読めるように、写して持つ。
fn standard_unit(uri: &str) -> Option<&'static str> {
    Some(match uri.strip_prefix("http://lv2plug.in/ns/extensions/units#")? {
        "s" => "s",
        "ms" => "ms",
        "min" => "min",
        "bar" => "bars",
        "beat" => "beats",
        "frame" => "frames",
        "m" => "m",
        "cm" => "cm",
        "mm" => "mm",
        "km" => "km",
        "inch" => "in",
        "mile" => "mi",
        "db" => "dB",
        "pc" => "%",
        "coef" => "",
        "hz" => "Hz",
        "khz" => "kHz",
        "mhz" => "MHz",
        "bpm" => "BPM",
        "oct" => "oct",
        "cent" => "ct",
        "semitone12TET" => "semi",
        "degree" => "deg",
        "midiNote" => "note",
        _ => return None,
    })
}
