//! 画像とグループの Transform の、オートメーションできる数値の欄 (字幕は [`super::TextBuiltinParam`])。
//!
//! 欄の並び・値域・field との対応は、どれもここの 1 か所で決まる。

use super::{ClipContent, GroupTransform, GroupTransformParam, ImageBuiltinParam, ImageEvent, ParamRange, wrap_angle};

const UNIT: ParamRange = ParamRange::Linear { lo: 0.0, hi: 1.0 };

impl ImageBuiltinParam {
    pub const ALL: [Self; 6] = [Self::X, Self::Y, Self::W, Self::H, Self::Opacity, Self::Rotation];

    /// 値域 (回転は radian、ほかは割合)。
    #[must_use]
    pub fn range(self) -> ParamRange {
        match self {
            Self::Rotation => crate::automation::ROTATION,
            Self::X | Self::Y | Self::W | Self::H | Self::Opacity => UNIT,
        }
    }

    /// `value` をこの欄が持てる値へ揃える: 回転は `-π..π` へ折り返し、ほかは値域へ収める。NaN は収まらずに残る
    /// (外から来た値は [`ImageEvent::sanitize_params`] が除く)。
    #[must_use]
    pub fn fit(self, value: f32) -> f32 {
        match self {
            Self::Rotation => wrap_angle(value),
            _ => self.range().clamp(value),
        }
    }
}

impl GroupTransformParam {
    pub const ALL: [Self; 8] = [
        Self::X,
        Self::Y,
        Self::Rotation,
        Self::ScaleX,
        Self::ScaleY,
        Self::AnchorX,
        Self::AnchorY,
        Self::Opacity,
    ];

    /// 目盛の範囲。X/Y は元の位置からのずれ (画面の幅 / 高さを 1 とした割合) なので、左右・上下へ同じだけ動ける範囲を
    /// 取る。X/Y だけは、欄から範囲の外の値も書ける。
    #[must_use]
    pub fn range(self) -> ParamRange {
        match self {
            Self::Rotation => crate::automation::ROTATION,
            Self::ScaleX | Self::ScaleY => ParamRange::Log { lo: 0.1, hi: 10.0 },
            Self::X | Self::Y => ParamRange::Linear { lo: -1.0, hi: 1.0 },
            Self::AnchorX | Self::AnchorY | Self::Opacity => UNIT,
        }
    }
}

/// 欄と field の対応表。読む側と書く側が同じこれを使う。
macro_rules! image_field {
    ($event:ident, $p:expr, $($borrow:tt)+) => {
        match $p {
            ImageBuiltinParam::X => $($borrow)+ $event.x,
            ImageBuiltinParam::Y => $($borrow)+ $event.y,
            ImageBuiltinParam::W => $($borrow)+ $event.w,
            ImageBuiltinParam::H => $($borrow)+ $event.h,
            ImageBuiltinParam::Opacity => $($borrow)+ $event.opacity,
            ImageBuiltinParam::Rotation => $($borrow)+ $event.rotation_radians,
        }
    };
}

macro_rules! group_field {
    ($shape:ident, $p:expr, $($borrow:tt)+) => {
        match $p {
            GroupTransformParam::X => $($borrow)+ $shape.x,
            GroupTransformParam::Y => $($borrow)+ $shape.y,
            GroupTransformParam::Rotation => $($borrow)+ $shape.rotation_radians,
            GroupTransformParam::ScaleX => $($borrow)+ $shape.scale_x,
            GroupTransformParam::ScaleY => $($borrow)+ $shape.scale_y,
            GroupTransformParam::AnchorX => $($borrow)+ $shape.anchor_x,
            GroupTransformParam::AnchorY => $($borrow)+ $shape.anchor_y,
            GroupTransformParam::Opacity => $($borrow)+ $shape.opacity,
        }
    };
}

impl ImageEvent {
    /// 数値の欄 `p` の値 (回転は radians)。
    #[must_use]
    pub fn param(&self, p: ImageBuiltinParam) -> f32 {
        *image_field!(self, p, &)
    }

    /// 数値の欄 `p` へ書く。値は欄の持てる値へ揃える ([`ImageBuiltinParam::fit`])。
    pub fn set_param(&mut self, p: ImageBuiltinParam, value: f32) {
        *image_field!(self, p, &mut) = p.fit(value);
    }

    /// 外から来た値 (ファイル / クリップボード) を描ける値にする: 非有限は既定値に、ほかは欄の持てる値へ揃える。
    pub fn sanitize_params(&mut self) {
        let default = Self::default();
        for p in ImageBuiltinParam::ALL {
            let value = self.param(p);
            self.set_param(p, if value.is_finite() { value } else { default.param(p) });
        }
    }
}

impl ClipContent {
    /// 外から来た中身 (ファイル / クリップボード) の、画像と字幕の数値を描ける値にする。
    pub fn sanitize_pictures(&mut self) {
        match self {
            Self::Image(c) => c.events.iter_mut().for_each(ImageEvent::sanitize_params),
            Self::Text(text) => text.sanitize(),
            _ => {}
        }
    }
}

impl GroupTransform {
    /// 数値の欄 `p` の値 (回転は radians)。
    #[must_use]
    pub fn param(&self, p: GroupTransformParam) -> f32 {
        *group_field!(self, p, &)
    }

    /// 数値の欄 `p` へ書く。回転は `-π..π` へ折り返し、ほかはそのまま (目盛の外へも置ける)。
    pub fn set_param(&mut self, p: GroupTransformParam, value: f32) {
        *group_field!(self, p, &mut) = if p == GroupTransformParam::Rotation { wrap_angle(value) } else { value };
    }

    /// 外から来た値を描ける値にする: 非有限は既定値に、回転は折り返す。
    pub fn sanitize_params(&mut self) {
        for p in GroupTransformParam::ALL {
            let value = self.param(p);
            self.set_param(p, if value.is_finite() { value } else { Self::default().param(p) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_brings_every_image_param_into_range() {
        let default = ImageEvent::default();
        for p in ImageBuiltinParam::ALL {
            let sanitized = |value: f32| {
                let mut event = default.clone();
                *image_field!(event, p, &mut) = value;
                event.sanitize_params();
                event.param(p)
            };
            assert_eq!(sanitized(f32::NAN), default.param(p), "{p:?}");
            if p == ImageBuiltinParam::Rotation {
                assert!((sanitized(4.0) - (4.0 - std::f32::consts::TAU)).abs() < 1e-5);
            } else {
                assert_eq!((sanitized(-9.0), sanitized(9.0)), (0.0, 1.0), "{p:?}");
            }
        }
    }
}
