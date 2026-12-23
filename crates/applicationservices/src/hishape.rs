//! `HIShapeRef` for HIToolbox / Carbon (`HIShape.h`).
//!
//! Only sets created here can reach these functions, so a shape is represented
//! as a single rectangle (or empty), enough for the visibility tests callers use.

use std::sync::OnceLock;

use corefoundation::base::CFTypeRef;
use corefoundation::boxed;
use objc::class::Class;

/// `CGRect { CGFloat x; CGFloat y; CGFloat width; CGFloat height; }`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CGRect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

#[derive(Clone, Copy)]
struct HIShape {
    rect: Option<CGRect>,
}

fn shape_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let pointer = *CLASS.get_or_init(|| {
        corefoundation::bootstrap();
        objc::class::ptr(boxed::register::<HIShape>(c"__HIShape", None, false)) as usize
    });
    // SAFETY: a class registered once and owned by the ObjC runtime for the process lifetime.
    unsafe { &*(pointer as *const Class) }
}

/// The header `corefoundation::boxed::make` gives every boxed object.
///
/// Mirrored here because the shared accessor in `corefoundation` is crate
/// private, and a read-only shape must not create an exclusive `&mut` borrow.
#[repr(C)]
struct BoxedShape {
    isa: *const Class,
    contents: *mut HIShape,
}

fn shape_of(shape: CFTypeRef) -> Option<HIShape> {
    if shape.is_null() {
        return None;
    }
    // SAFETY: null or a live CoreFoundation object; wrong types answer None.
    if !unsafe { corefoundation::base::is_kind_of(shape, shape_class()) } {
        return None;
    }
    let body = shape as *const BoxedShape;
    // SAFETY: an instance of `shape_class` is a `boxed::Body<HIShape>`: `isa`
    // first and the boxed contents second. `addr_of!` reads the pointer
    // without making a reference to a value another caller may be reading.
    let contents = unsafe { std::ptr::addr_of!((*body).contents).read() };
    if contents.is_null() {
        return None;
    }
    // SAFETY: the contents of a live boxed shape, shared rather than mutably
    // borrowed, and copied out so no reference outlives this call.
    unsafe { contents.as_ref() }.copied()
}

/// `HIShapeRef HIShapeCreateWithRect(const CGRect *inRect)`
pub(crate) unsafe extern "C" fn HIShapeCreateWithRect(rect: *const CGRect) -> CFTypeRef {
    if rect.is_null() {
        return std::ptr::null();
    }
    // SAFETY: the caller passes a readable `CGRect` when non-null.
    let rect = unsafe { *rect };
    let normalized = (rect.x.is_finite()
        && rect.y.is_finite()
        && rect.width.is_finite()
        && rect.height.is_finite()
        && rect.width > 0.0
        && rect.height > 0.0)
        .then_some(rect);
    boxed::make::<HIShape>(shape_class(), HIShape { rect: normalized })
}

/// `HIShapeRef HIShapeCreateIntersection(HIShapeRef inShape1, HIShapeRef inShape2)`
pub(crate) unsafe extern "C" fn HIShapeCreateIntersection(
    shape1: CFTypeRef,
    shape2: CFTypeRef,
) -> CFTypeRef {
    let (Some(shape1), Some(shape2)) = (shape_of(shape1), shape_of(shape2)) else {
        return std::ptr::null();
    };
    let rect = match (shape1.rect, shape2.rect) {
        (Some(a), Some(b)) => {
            let x0 = a.x.max(b.x);
            let y0 = a.y.max(b.y);
            let x1 = (a.x + a.width).min(b.x + b.width);
            let y1 = (a.y + a.height).min(b.y + b.height);
            (x1 > x0 && y1 > y0).then_some(CGRect {
                x: x0,
                y: y0,
                width: x1 - x0,
                height: y1 - y0,
            })
        }
        _ => None,
    };
    boxed::make::<HIShape>(shape_class(), HIShape { rect })
}

/// `Boolean HIShapeIsEmpty(HIShapeRef inShape)`
pub(crate) unsafe extern "C" fn HIShapeIsEmpty(shape: CFTypeRef) -> u8 {
    u8::from(shape_of(shape).is_none_or(|shape| shape.rect.is_none()))
}

exports::exports! {
    functions {
        "HIShapeCreateWithRect" => HIShapeCreateWithRect,
        "HIShapeCreateIntersection" => HIShapeCreateIntersection,
        "HIShapeIsEmpty" => HIShapeIsEmpty,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(pointer: CFTypeRef) {
        if !pointer.is_null() {
            // SAFETY: +1 reference created by the test.
            unsafe { corefoundation::api::CFRelease(pointer) };
        }
    }

    #[test]
    fn create_with_rect_reports_emptiness() {
        assert_eq!(std::mem::size_of::<CGRect>(), 32);
        assert_eq!(std::mem::offset_of!(CGRect, x), 0);
        assert_eq!(std::mem::offset_of!(CGRect, y), 8);
        assert_eq!(std::mem::offset_of!(CGRect, width), 16);
        assert_eq!(std::mem::offset_of!(CGRect, height), 24);
        let rect = CGRect {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 50.0,
        };
        // SAFETY: readable CGRect.
        let shape = unsafe { HIShapeCreateWithRect(&rect) };
        assert!(!shape.is_null());
        // SAFETY: live HIShapeRef.
        assert_eq!(unsafe { HIShapeIsEmpty(shape) }, 0);
        release(shape);

        let empty = CGRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 50.0,
        };
        // SAFETY: readable CGRect.
        let shape = unsafe { HIShapeCreateWithRect(&empty) };
        assert!(!shape.is_null());
        // SAFETY: live HIShapeRef.
        assert_eq!(unsafe { HIShapeIsEmpty(shape) }, 1);
        release(shape);

        // SAFETY: null is explicitly handled.
        assert!(unsafe { HIShapeCreateWithRect(std::ptr::null()) }.is_null());
        // SAFETY: null shape answers empty.
        assert_eq!(unsafe { HIShapeIsEmpty(std::ptr::null()) }, 1);
    }

    #[test]
    fn a_different_cf_type_is_not_borrowed_as_a_shape() {
        let wrong = crate::cf::cf_string("not a shape");
        assert!(shape_of(wrong.as_ptr()).is_none());
        // SAFETY: a live CFString, which `shape_of` must refuse before
        // reading any boxed contents out of it.
        assert_eq!(unsafe { HIShapeIsEmpty(wrong.as_ptr()) }, 1);
    }

    #[test]
    fn intersection_matches_rectangle_overlap() {
        let a = CGRect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let b = CGRect {
            x: 50.0,
            y: 25.0,
            width: 100.0,
            height: 100.0,
        };
        let disjoint = CGRect {
            x: 200.0,
            y: 200.0,
            width: 10.0,
            height: 10.0,
        };
        // SAFETY: readable CGRect inputs.
        let shape_a = unsafe { HIShapeCreateWithRect(&a) };
        let shape_b = unsafe { HIShapeCreateWithRect(&b) };
        let shape_d = unsafe { HIShapeCreateWithRect(&disjoint) };

        // SAFETY: live HIShapeRef inputs.
        let overlap = unsafe { HIShapeCreateIntersection(shape_a, shape_b) };
        assert!(!overlap.is_null());
        // SAFETY: live HIShapeRef outputs.
        assert_eq!(unsafe { HIShapeIsEmpty(overlap) }, 0);
        assert_eq!(
            shape_of(overlap).and_then(|shape| shape.rect),
            Some(CGRect {
                x: 50.0,
                y: 25.0,
                width: 50.0,
                height: 75.0,
            })
        );

        // SAFETY: live HIShapeRef inputs.
        let none = unsafe { HIShapeCreateIntersection(shape_a, shape_d) };
        assert!(!none.is_null());
        // SAFETY: live HIShapeRef output.
        assert_eq!(unsafe { HIShapeIsEmpty(none) }, 1);

        // SAFETY: null inputs answer null.
        assert!(unsafe { HIShapeCreateIntersection(shape_a, std::ptr::null()) }.is_null());

        for shape in [shape_a, shape_b, shape_d, overlap, none] {
            release(shape);
        }
    }
}
