//! 離したフレームに届くポインタの位置を、使ってよいかの判定。

/// release フレームで winit が pointer を press 位置へ巻き戻す現象への対処。
/// **判定軸は対象ごとに違うので引数で受ける** (現行の 4 通りをそのまま表現する。
/// 規則そのものの統一は「離した瞬間の最後のわずかな動きが反映されるか」 が対象ごとに
/// 変わる = ユーザーに見える挙動の変更なので、 別件として扱う)。
#[derive(Clone, Copy)]
pub(crate) enum RewindAxes {
    /// タプル完全一致で「巻き戻っていない」 と判定する。
    BothExact { cur: (f32, f32), anchor: (f32, f32) },
    /// x のみ `f32::EPSILON` 比較。
    X { cur: f32, anchor: f32 },
    /// y のみ `f32::EPSILON` 比較。
    Y { cur: f32, anchor: f32 },
}

/// `last_*` を `cur` で更新してよいか。
/// - 継続フレーム (`!is_release`) は常に true。
/// - release フレームは pointer が anchor から動いている (= 巻き戻っていない) ときだけ true。
pub(crate) fn accept_release_pos(is_release: bool, axes: RewindAxes) -> bool {
    if !is_release {
        return true;
    }
    match axes {
        RewindAxes::BothExact { cur, anchor } => cur != anchor,
        RewindAxes::X { cur, anchor } | RewindAxes::Y { cur, anchor } => {
            (cur - anchor).abs() > f32::EPSILON
        }
    }
}
