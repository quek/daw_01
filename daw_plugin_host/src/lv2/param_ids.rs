//! param の番号。LV2 のポートの番号 (index) は、同じ URI でもプラグインの版で変わりうる (`lv2core` の `lv2:index`:
//! 「persistent references to ports … MUST use the symbol」)。曲の中の参照 (レーン・変調・MIDI) は番号なので、番号と名前
//! (symbol) の対応を曲と一緒に保存し、読み込むときは名前からポートを引く。参照の側は貼り替えない。

use std::collections::{HashMap, HashSet};

use common::model::ParamKey;

use crate::process_scaffold::ParamMap;

/// ポートでない param (`patch:writable`) の番号に立てる印。ポートの index とは重ならない。
const PROPERTY: u32 = 1 << 31;

/// property の、曲に控えの無い間の番号。並びに依らないように、URI から決める (FNV-1a)。
pub fn property_id(uri: &str) -> u32 {
    uri.bytes().fold(0x811c_9dc5_u32, |h, b| (h ^ u32::from(b)).wrapping_mul(0x0100_0193)) | PROPERTY
}

/// 番号を付ける param。
#[derive(Debug, Clone)]
pub struct Numbered {
    /// 値の置き場 (ポートの index か、その後ろに続く property の番号)。
    pub slot: u32,
    /// ポートの symbol か、property の URI。
    pub name: String,
    /// 空いていれば、この番号にする。
    pub wish: u32,
}

#[derive(Debug, Clone, Default)]
pub struct ParamIds {
    /// 値の置き場 → param の番号。
    of_port: ParamMap<u32>,
    /// param の番号 → 値の置き場。
    ports: ParamMap<u32>,
    keys: Vec<ParamKey>,
}

impl ParamIds {
    /// `saved` = 曲に保存した対応。曲に無い param の番号は `wish` で、ほかの番号と重なるときだけ、使っていない番号にする。
    pub fn new(params: &[Numbered], saved: &[ParamKey]) -> Self {
        let mut me = Self { keys: saved.to_vec(), ..Self::default() };
        // いまのプラグインに無い名前の番号も、ほかの param に使わない (元の版に戻したときのため)。
        let mut taken: HashSet<u32> = saved.iter().map(|(id, _)| *id).collect();
        let slots: HashMap<&str, u32> = params.iter().rev().map(|p| (p.name.as_str(), p.slot)).collect();
        for (id, name) in saved {
            if let Some(&slot) = slots.get(name.as_str()) {
                me.of_port.entry(slot).or_insert(*id);
            }
        }
        let mut next = params.iter().filter(|p| p.wish & PROPERTY == 0).map(|p| p.wish + 1).max().unwrap_or(0);
        for p in params {
            if me.of_port.contains_key(&p.slot) {
                continue;
            }
            let mut id = p.wish;
            while !taken.insert(id) {
                if p.wish & PROPERTY == 0 {
                    id = next;
                    next += 1;
                } else {
                    id = id.wrapping_add(1) | PROPERTY;
                }
            }
            me.of_port.insert(p.slot, id);
            me.keys.push((id, p.name.clone()));
        }
        me.ports = me.of_port.iter().map(|(&port, &id)| (id, port)).collect();
        me
    }

    /// 置き場 `port` の param の番号。
    pub fn of(&self, port: u32) -> Option<u32> {
        self.of_port.get(&port).copied()
    }

    /// 番号 `id` の param の置き場。
    pub fn port(&self, id: u32) -> Option<u32> {
        self.ports.get(&id).copied()
    }

    /// 曲に保存する対応。
    pub fn keys(&self) -> &[ParamKey] {
        &self.keys
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn named(names: &[&str]) -> Vec<Numbered> {
        (4..).zip(names).map(|(slot, n)| Numbered { slot, name: (*n).to_string(), wish: slot }).collect()
    }

    /// property の番号は並びに依らず、ポートの番号とも、重なった property 同士でも、別になる。
    #[test]
    fn a_property_is_numbered_by_its_uri() {
        let prop = |slot, uri: &str| Numbered { slot, name: uri.to_string(), wish: property_id(uri) };
        let (a, b) = ("urn:p:a", "urn:p:b");
        let first = ParamIds::new(&[named(&["port"]).remove(0), prop(5, a), prop(6, b)], &[]);
        let second = ParamIds::new(&[prop(5, b), prop(6, a)], &[]);
        assert_eq!([first.of(5), first.of(6)], [second.of(6), second.of(5)]);
        assert!(first.of(5).unwrap() & PROPERTY != 0 && first.of(4) == Some(4));
        let clash = Numbered { wish: property_id(a), ..prop(6, b) };
        let both = ParamIds::new(&[prop(5, a), clash], &[]);
        assert_eq!(both.of(6), Some(property_id(a).wrapping_add(1) | PROPERTY));
    }

    /// 「名前 = 番号」の並び。
    fn ids(names: &[&str], saved: &[ParamKey]) -> (Vec<u32>, Vec<ParamKey>) {
        let ids = ParamIds::new(&named(names), saved);
        let of = (4..4 + names.len() as u32).map(|port| ids.of(port).unwrap()).collect::<Vec<_>>();
        assert!(of.iter().zip(4..).all(|(&id, port)| ids.port(id) == Some(port)), "逆も引ける: {of:?}");
        (of, ids.keys().to_vec())
    }

    /// 曲に控えの無い間は、番号 = index (控えの無い曲がそのまま鳴る)。控えた後は、並びが変わっても、増えても、減っても、
    /// 同じ名前は同じ番号。
    #[test]
    fn a_param_keeps_its_number_when_the_ports_move() {
        let (of, first) = ids(&["alpha", "beta"], &[]);
        assert_eq!(of, [4, 5]);
        let (of, saved) = ids(&["beta", "alpha"], &first);
        assert_eq!((of, &saved), (vec![5, 4], &first));
        let (of, grown) = ids(&["new", "alpha", "beta"], &first);
        assert_eq!(of, [7, 4, 5]);
        // 消えた param の番号は空けておき、戻ってきたら同じ番号になる。
        let (of, shrunk) = ids(&["beta", "other"], &grown);
        assert_eq!(of, [5, 6]);
        assert_eq!(ids(&["alpha", "beta", "new", "other"], &shrunk).0, [4, 5, 7, 6]);
    }
}
