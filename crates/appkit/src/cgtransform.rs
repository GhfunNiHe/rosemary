//! The affine-transform functions that belong to no context: comparing two,
//! making a rotation, and rotating an existing transform.
//!
//! The type and its concatenation live in `cgcontext`, which is where a context
//! consumes them; these three only compute.

#![allow(non_snake_case)]

use crate::cgcontext::{CGAffineTransform, IDENTITY};

/// `bool CGAffineTransformEqualToTransform(CGAffineTransform t1,
/// CGAffineTransform t2)`.
///
/// Field by field, as Apple compares them: two transforms that describe the
/// same mapping through different arithmetic are still not equal.
pub unsafe extern "C" fn CGAffineTransformEqualToTransform(
    a: CGAffineTransform,
    b: CGAffineTransform,
) -> u8 {
    u8::from(a == b)
}

/// `CGAffineTransform CGAffineTransformMakeRotation(CGFloat angle)`: a rotation
/// about the origin, counterclockwise in a y-up space.
pub unsafe extern "C" fn CGAffineTransformMakeRotation(angle: f64) -> CGAffineTransform {
    let (sin, cos) = angle.sin_cos();
    CGAffineTransform {
        a: cos,
        b: sin,
        c: -sin,
        d: cos,
        ..IDENTITY
    }
}

/// `CGAffineTransform CGAffineTransformRotate(CGAffineTransform t, CGFloat
/// angle)`: `t' = R * t`, which is the rotation applied before `t` in this
/// tree's row-vector arithmetic - `R.then(t)`.
pub unsafe extern "C" fn CGAffineTransformRotate(
    t: CGAffineTransform,
    angle: f64,
) -> CGAffineTransform {
    // SAFETY: a plain computation on and of values.
    unsafe { CGAffineTransformMakeRotation(angle) }.then(t)
}

exports::exports! {
    functions {
        "CGAffineTransformEqualToTransform" => CGAffineTransformEqualToTransform,
        "CGAffineTransformMakeRotation" => CGAffineTransformMakeRotation,
        "CGAffineTransformRotate" => CGAffineTransformRotate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A quarter turn takes +x to +y in a y-up space, and a rotation of an
    /// existing transform is the rotation composed before it.
    #[test]
    fn a_quarter_turn_moves_the_x_axis_onto_the_y_axis() {
        // SAFETY: plain computations on values.
        unsafe {
            let quarter = CGAffineTransformMakeRotation(std::f64::consts::FRAC_PI_2);
            let (x, y) = quarter.apply(1.0, 0.0);
            assert!(x.abs() < 1e-12 && (y - 1.0).abs() < 1e-12, "({x}, {y})");
            assert_eq!(CGAffineTransformMakeRotation(0.0), IDENTITY);
        }
    }

    #[test]
    fn rotating_a_translation_turns_where_it_carries_a_point() {
        let there = CGAffineTransform {
            tx: 1.0,
            ..IDENTITY
        };
        // SAFETY: plain computations on values.
        unsafe {
            // `t' = R * t`: the rotation happens first, so a point at the origin
            // is carried to `t`'s translation unchanged by it.
            let rotated = CGAffineTransformRotate(there, std::f64::consts::FRAC_PI_2);
            let (x, y) = rotated.apply(0.0, 0.0);
            assert!((x - 1.0).abs() < 1e-12 && y.abs() < 1e-12, "({x}, {y})");
        }
    }

    #[test]
    fn comparison_is_field_by_field() {
        let one = CGAffineTransform {
            tx: 2.0,
            ..IDENTITY
        };
        // SAFETY: plain computations on values.
        unsafe {
            assert_eq!(CGAffineTransformEqualToTransform(one, one), 1);
            assert_eq!(CGAffineTransformEqualToTransform(one, IDENTITY), 0);
        }
    }
}
