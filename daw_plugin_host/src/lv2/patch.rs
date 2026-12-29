//! ポートでなく property で出る param (`patch:writable`)。JUCE の書き出す LV2 は param が全部これ。
//!
//! 一次情報: `patch.ttl` / `patch.meta.ttl` (`patch:writable`・`Set`・`Get`・`Put`)、`atom.h` (`LV2_Atom_Object` の形)、jalv
//! (`jalv.c` の `patch_writable`)、JUCE の `juce_audio_plugin_client_LV2.cpp` / `juce_LV2Common.h`。
//!
//! property は、ポートの後ろに続く番号 (slot) を持つ。値の写し・基準値・変調はポートと同じ表に入り、違うのは届け方だけ:
//! - ホスト → プラグイン: 変わった値を `patch:Set` で、`patch:Message` を受ける atom 入力の頭に積む ([`PatchSide`])。
//! - プラグイン → ホスト: atom 出力の `patch:Set` / `patch:Put`。挿した・読み込んだ後に `patch:Get` で今の値を聞くが、JUCE は
//!   答えない。答えの無い値は、挿した直後なら TTL の既定値 ([`PropInfo::fresh`])、状態を戻した後なら曲に控えた値
//!   (`super::state`) を使い、それも無ければ「分からない」(NaN) として、変調を掛けない (違う値から掛けると、つまみが飛ぶ)。

use common::protocol::{PluginParamInfo, plugin_param_flags};
use lv2_sys::LV2_URID;

use super::ffi::{self, LilvPlugin};
use super::value_text::ValueText;
use super::world::{Lv2World, Urids, node_f32, node_string};

/// プラグインの窓から動いたつまみに、変調を掛けない時間 (秒)。property には掴んだ・離したの知らせが無い。
const HAND_SECONDS: f64 = 0.3;
/// 値の知らせが、こちらの送った値の写しとみなせる差 (値域に対する割合)。
const ECHO: f32 = 1e-4;

/// 数値の property 1 つ。
#[derive(Debug, Clone)]
pub struct PropInfo {
    pub uri: String,
    pub urid: LV2_URID,
    name: String,
    /// 値の atom の型。
    ty: LV2_URID,
    pub min: f32,
    pub max: f32,
    default: f32,
    /// 挿した直後の値 (NaN = 分からない)。
    pub fresh: f32,
    pub stepped: bool,
    not_on_gui: bool,
    pub value_text: ValueText,
}

impl PropInfo {
    /// `plugin` の `patch:writable` のうち、範囲の分かる数値。
    pub fn read_all(world: &Lv2World, plugin: *const LilvPlugin) -> Vec<Self> {
        let mut props = Vec::new();
        let uri = unsafe { ffi::lilv_plugin_get_uri(plugin) };
        world.for_each_object(uri, world.nodes.patch_writable, |p| props.extend(Self::read(world, p)));
        // 並びは RDF の都合で決まるので、毎回同じになるようにする。
        props.sort_by(|a, b| a.uri.cmp(&b.uri));
        // どれも下限なら、書いていないのと同じ (Surge XT は 775 個とも 0 と書くが、音は鳴る)。
        if props.iter().all(|p| p.fresh == p.min) {
            props.iter_mut().for_each(|p| p.fresh = f32::NAN);
        }
        props
    }

    fn read(world: &Lv2World, node: *const ffi::LilvNode) -> Option<Self> {
        let (nodes, u) = (&world.nodes, &world.urids);
        let uri = node_string(node);
        let urid = |uri: &str| std::ffi::CString::new(uri).ok().map(|c| world.urid().map(&c));
        let ty = world.objects(node, nodes.rdfs_range).iter().find_map(|range| urid(range).filter(|&t| u.is_number(t)))?;
        let number = |which| {
            let mut value = None;
            world.for_each_object(node, which, |n| value = node_f32(n).filter(|v| v.is_finite()));
            value
        };
        let toggle = ty == u.atom_bool;
        let min = number(nodes.minimum).or(toggle.then_some(0.0))?;
        let max = number(nodes.maximum).or(toggle.then_some(1.0)).filter(|&max| max > min)?;
        let default = number(nodes.default).map(|v| v.clamp(min, max));
        let marks = world.objects(node, nodes.port_property);
        let is = |uri: &[u8]| marks.iter().any(|m| super::features::uri_in(&[uri], m));
        let steps: [&[u8]; 3] = [lv2_sys::LV2_CORE__integer, lv2_sys::LV2_CORE__toggled, lv2_sys::LV2_CORE__enumeration];
        Some(Self {
            urid: urid(&uri)?,
            name: world.objects(node, nodes.rdfs_label).into_iter().next().unwrap_or_else(|| uri.clone()),
            uri,
            ty,
            min,
            max,
            default: default.unwrap_or(min),
            fresh: default.unwrap_or(f32::NAN),
            stepped: u.is_whole(ty) || steps.into_iter().any(is),
            not_on_gui: is(lv2_sys::LV2_PORT_PROPS__notOnGUI),
            value_text: ValueText::read(world, node),
        })
    }

    pub fn param(&self, id: u32) -> PluginParamInfo {
        let stepped = if self.stepped { plugin_param_flags::STEPPED } else { 0 };
        let hidden = if self.not_on_gui { plugin_param_flags::HIDDEN } else { 0 };
        PluginParamInfo {
            id,
            name: self.name.clone(),
            module: String::new(),
            min_value: f64::from(self.min),
            max_value: f64::from(self.max),
            default_value: f64::from(self.default),
            flags: stepped | hidden | plugin_param_flags::AUTOMATABLE,
        }
    }
}

/// `patch:Set` の本体 (`LV2_Atom_Object_Body` + `patch:property` + `patch:value`)。
const SET_BYTES: usize = 56;

fn set_message(u: &Urids, prop: &PropInfo, value: f32) -> [u8; SET_BYTES] {
    let mut out = [0; SET_BYTES];
    let mut at = 0;
    let mut put = |bytes: &[u8]| {
        out[at..at + bytes.len()].copy_from_slice(bytes);
        at += bytes.len();
    };
    // 0 = 名前の無い object / 文脈なし / 詰め物。
    for word in [0, u.patch_set, u.patch_property, 0, 4, u.atom_urid, prop.urid, 0, u.patch_value, 0] {
        put(&word.to_ne_bytes());
    }
    let mut value_atom = |size: u32, bytes: &[u8]| {
        put(&size.to_ne_bytes());
        put(&prop.ty.to_ne_bytes());
        put(bytes);
    };
    #[allow(clippy::cast_possible_truncation)]
    match prop.ty {
        t if t == u.atom_double => value_atom(8, &f64::from(value).to_ne_bytes()),
        t if t == u.atom_long => value_atom(8, &(value.round() as i64).to_ne_bytes()),
        t if t == u.atom_float => value_atom(4, &value.to_ne_bytes()),
        _ => value_atom(4, &(value.round() as i32).to_ne_bytes()),
    }
    out
}

fn word(bytes: &[u8], at: usize) -> u32 {
    bytes.get(at..at + 4).and_then(|b| b.try_into().ok()).map_or(0, u32::from_ne_bytes)
}

/// object の本体の property ごとに (鍵, 型, 値)。プラグインの名乗る大きさは `body` の長さで切る。
fn for_each_property<'a>(body: &'a [u8], mut f: impl FnMut(u32, u32, &'a [u8])) {
    let mut at = 8;
    while at + 16 <= body.len() {
        let size = word(body, at + 8) as usize;
        let Some(value) = (at + 16).checked_add(size).and_then(|end| body.get(at + 16..end)) else { return };
        f(word(body, at), word(body, at + 12), value);
        at += (16 + size).next_multiple_of(8);
    }
}

/// `patch:Set` / `patch:Put` の本体 (`atom:Object`) が伝える数値を、property の URID と一緒に渡す。
pub fn for_each_value(u: &Urids, body: &[u8], mut f: impl FnMut(LV2_URID, f32)) {
    let kind = word(body, 4);
    if kind == u.patch_set {
        let (mut property, mut value) = (None, None);
        for_each_property(body, |key, ty, bytes| {
            if key == u.patch_property && ty == u.atom_urid {
                property = Some(word(bytes, 0));
            } else if key == u.patch_value {
                value = u.number(ty, bytes);
            }
        });
        if let (Some(property), Some(value)) = (property, value) {
            f(property, value);
        }
    } else if kind == u.patch_put {
        for_each_property(body, |key, ty, bytes| {
            if key == u.patch_body && ty == u.atom_object {
                for_each_property(bytes, |key, ty, bytes| {
                    if let Some(value) = u.number(ty, bytes) {
                        f(key, value);
                    }
                });
            }
        });
    }
}

/// audio half が持つ、property の送り側。番号は property の並び (slot − ポートの数)。
pub struct PatchSide {
    ports: usize,
    /// プラグインと最後に一致した値 (送ったか、知らされた)。NaN = まだ無い。推した値は入れない: 外れていると、同じ値を送っても
    /// 届かない。
    pub sent: Box<[f32]>,
    /// 最後に送った buffer (`clock`)。
    sent_at: Box<[u64]>,
    /// 値を決め直した property。入りきらなければ、次の buffer へ残る。
    to_send: Vec<u32>,
    queued: Box<[bool]>,
    /// この時刻 (`clock`) までは、窓で動かしている途中。
    hand_until: Box<[u64]>,
    /// 流したサンプル数。
    pub clock: u64,
    hand_frames: u64,
    ask: bool,
    /// 今の値を聞いた buffer (`clock`)。
    asked_at: u64,
    /// 状態を戻してから、まだ 1 度も処理していない。
    pub restoring: bool,
    /// 窓でつまみを押しているので、送らずにいる。JUCE は、こちらの送った値で窓の値を上書きする。
    pub paused: bool,
}

impl PatchSide {
    pub fn new(ports: usize, props: usize) -> Self {
        Self {
            ports,
            sent: vec![f32::NAN; props].into(),
            sent_at: vec![u64::MAX; props].into(),
            to_send: Vec::with_capacity(props),
            queued: vec![false; props].into(),
            hand_until: vec![0; props].into(),
            clock: 0,
            hand_frames: 0,
            ask: props > 0,
            asked_at: u64::MAX,
            restoring: false,
            paused: false,
        }
    }

    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    pub fn set_sample_rate(&mut self, sample_rate: f64) {
        self.hand_frames = (sample_rate * HAND_SECONDS) as u64;
    }

    /// 状態を戻した。`resend` = プラグインは自分では戻さないので、送る。
    pub fn restart(&mut self, resend: bool) {
        self.sent.fill(f32::NAN);
        if resend {
            (self.ports..self.ports + self.sent.len()).for_each(|slot| self.touch(slot as u32));
        }
        self.ask = !self.sent.is_empty();
        self.restoring = true;
    }

    /// いまの `run` で、今の値を聞いた。
    pub fn is_asking(&self) -> bool {
        self.asked_at == self.clock
    }

    /// まだ送っていない値がある (窓を押している間は、窓の値が勝つので除く)。
    pub fn is_queued(&self, i: usize) -> bool {
        self.queued[i] && !self.paused
    }

    /// `slot` の値を決め直した。ポートなら何もしない (繋いだ所をプラグインが読む)。
    pub fn touch(&mut self, slot: u32) {
        let Some(i) = (slot as usize).checked_sub(self.ports) else { return };
        if !std::mem::replace(&mut self.queued[i], true) {
            self.to_send.push(i as u32);
        }
    }

    pub fn in_hand(&self, slot: u32) -> bool {
        (slot as usize).checked_sub(self.ports).is_some_and(|i| self.clock < self.hand_until[i])
    }

    /// 知らせの値 `value` が、こちらの送った値の写しか。`answer` = いまの `run` の返事 (段に丸めて返す物がある)。
    pub fn is_echo(&self, i: usize, value: f32, prop: &PropInfo, answer: bool) -> bool {
        (answer && self.sent_at[i] == self.clock) || (value - self.sent[i]).abs() <= (prop.max - prop.min) * ECHO
    }

    /// プラグインの値が、見せている値 `shown` と違うと分かっている。
    pub fn differs(&self, i: usize, shown: f32, prop: &PropInfo) -> bool {
        (self.sent[i] - shown).abs() > (prop.max - prop.min) * ECHO
    }

    /// まだ一致を確かめていない値 `shown` (既定値か控え) が、知らせの値と同じだった。
    pub fn confirms(&mut self, i: usize, value: f32, shown: f32, prop: &PropInfo) -> bool {
        let same = self.sent[i].is_nan() && (value - shown).abs() <= (prop.max - prop.min) * ECHO;
        if same {
            self.sent[i] = value;
        }
        same
    }

    /// プラグインの側で `value` に変わった。`by_hand` = 窓が開いている。
    pub fn moved(&mut self, i: usize, value: f32, by_hand: bool) {
        self.sent[i] = value;
        if by_hand {
            self.hand_until[i] = self.clock + self.hand_frames;
        }
    }

    /// 変わった値と、今の値の問い合わせを `push` (入らなければ `false`) で積む。`control` = slot ごとの値。
    pub fn send(&mut self, u: &Urids, props: &[PropInfo], control: &[f32], mut push: impl FnMut(&[u8]) -> bool) {
        if self.ask {
            let mut get = [0; 8];
            get[4..].copy_from_slice(&u.patch_get.to_ne_bytes());
            self.ask = !push(&get);
            if !self.ask {
                self.asked_at = self.clock;
            }
        }
        let Self { ports, sent, sent_at, to_send, queued, clock, .. } = self;
        let mut full = false;
        to_send.retain(|&i| {
            let i = i as usize;
            let value = control[*ports + i];
            if !full && value.is_finite() && value != sent[i] {
                full = !push(&set_message(u, &props[i], value));
                if !full {
                    sent[i] = value;
                    sent_at[i] = *clock;
                }
            }
            queued[i] = full;
            full
        });
    }
}
