//! param の番号。LV2 のポートの番号 (index) は、同じ URI でもプラグインの版で変わりうる (`lv2core` の `lv2:index`:
//! 「persistent references to ports … MUST use the symbol」)。曲の中の参照 (レーン・変調・MIDI) は番号なので、番号と名前
//! (symbol) の対応を曲と一緒に保存し、読み込むときは名前からポートを引く。参照の側は貼り替えない。

use std::collections::HashSet;

use common::model::ParamKey;

use crate::process_scaffold::ParamMap;

#[derive(Debug, Clone, Default)]
pub struct ParamIds {
    /// ポートの index → param の番号。
    of_port: ParamMap<u32>,
    /// param の番号 → ポートの index。
    ports: ParamMap<u32>,
    keys: Vec<ParamKey>,
}

impl ParamIds {
    /// `params` = param の (ポートの index, 名前)。`saved` = 曲に保存した対応。曲に無い param の番号は index で、曲の番号と
    /// 重なるときだけ、使っていない番号にする。
    pub fn new(params: &[(u32, String)], saved: &[ParamKey]) -> Self {
        let mut me = Self { keys: saved.to_vec(), ..Self::default() };
        // いまのプラグインに無い名前の番号も、ほかの param に使わない (元の版に戻したときのため)。
        let mut taken: HashSet<u32> = saved.iter().map(|(id, _)| *id).collect();
        for (id, name) in saved {
            if let Some(&(port, _)) = params.iter().find(|(_, n)| n == name) {
                me.of_port.entry(port).or_insert(*id);
            }
        }
        let mut next = params.iter().map(|p| p.0 + 1).max().unwrap_or(0);
        for (port, name) in params.iter().filter(|p| !me.of_port.contains_key(&p.0)).cloned().collect::<Vec<_>>() {
            let mut id = port;
            while !taken.insert(id) {
                id = next;
                next += 1;
            }
            me.of_port.insert(port, id);
            me.keys.push((id, name));
        }
        me.ports = me.of_port.iter().map(|(&port, &id)| (id, port)).collect();
        me
    }

    /// `port` の param の番号。
    pub fn of(&self, port: u32) -> Option<u32> {
        self.of_port.get(&port).copied()
    }

    /// 番号 `id` の param のポート。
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

    fn named(names: &[&str]) -> Vec<(u32, String)> {
        (4..).zip(names.iter().map(|n| (*n).to_string())).collect()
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
