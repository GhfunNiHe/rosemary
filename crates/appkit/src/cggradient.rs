//! `CGGradient` and the context calls that paint with one.
//!
//! A gradient is a colour ramp over a space, with stops; drawing it turns the
//! stops into the same `quartz::Shading` a `CGShading` produces, so both paths
//! paint identically.

#![allow(non_snake_case)]

use std::ffi::c_void;

use corefoundation::base::{CFIndex, CFTypeRef};
use foundation::geometry::{NSPoint, NSRect};

use crate::cgcontext::{CGAffineTransform, IDENTITY};
use crate::quartz::Shading;

/// `kCGGradientDrawsBeforeStartLocation`: the ramp's first colour carries on
/// behind the start of the shape, which is the shading's start-extend.
const DRAWS_BEFORE_START: u32 = 1;

/// `kCGGradientDrawsAfterEndLocation`.
const DRAWS_AFTER_END: u32 = 2;

/// `kCGInterpolationNone`, the sampling filter.
const INTERPOLATION_NONE: i32 = 1;

/// `kCGInterpolationHigh`, the filtering one.
const INTERPOLATION_HIGH: i32 = 3;

/// `kCGInterpolationDefault`, answered for a context this runtime did not
/// make.
const INTERPOLATION_DEFAULT: i32 = 0;

/// A `__CGGradient`: its stops, boxed so the object stays a fixed size.
#[repr(C)]
struct Gradient {
    isa: *const c_void,
    /// Position in the ramp, then straight R, G, B, A.
    stops: *mut Vec<(f32, [f64; 4])>,
}

/// The class, registered on first use: `appkit::bootstrap` has no install call
/// for this module, unlike the ones that were here first.
fn class() -> &'static objc::class::Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class =
            corefoundation::base::register(c"__CGGradient", None, size_of::<Gradient>(), true);
        class.replace_method(
            objc::sel::get("dealloc"),
            gradient_dealloc as *const c_void,
            c"v16@0:8",
        );
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a pointer to the class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const objc::class::Class).expect("a class") }
}

unsafe extern "C" fn gradient_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGGradient`, whose stops came from
    // `Box::into_raw`.
    unsafe {
        let gradient = &mut *(receiver as *mut Gradient);
        if !gradient.stops.is_null() {
            drop(Box::from_raw(gradient.stops));
            gradient.stops = std::ptr::null_mut();
        }
        objc::arc::finalize(receiver);
    }
}

/// A new gradient holding `stops`, which the caller owns.
fn new_gradient(stops: Vec<(f32, [f64; 4])>) -> CFTypeRef {
    // SAFETY: `Gradient` begins with `isa` and is the layout `class` was
    // registered with.
    let gradient: *mut Gradient = unsafe { corefoundation::base::allocate(class()) };
    if gradient.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a live instance whose remaining bytes are ours to fill in.
    unsafe { (*gradient).stops = Box::into_raw(Box::new(stops)) };
    gradient as CFTypeRef
}

/// The stops of a gradient this module made, or `None` for anything else.
fn stops_of<'a>(gradient: CFTypeRef) -> Option<&'a [(f32, [f64; 4])]> {
    // SAFETY: null or an object this runtime allocated.
    if !unsafe { corefoundation::base::is_kind_of(gradient, class()) } {
        return None;
    }
    // SAFETY: an instance of `class()` is a `Gradient`.
    let gradient = unsafe { &*(gradient as *const Gradient) };
    if gradient.stops.is_null() {
        return None;
    }
    // SAFETY: the box `new_gradient` made, live for as long as the object.
    Some(unsafe { &*gradient.stops })
}

/// The components a ramp in `space` reads per colour: the space's own and an
/// alpha. `None` for a space that describes no colour - a pattern space - and
/// for anything that is not a space at all.
fn components_of(space: CFTypeRef) -> Option<usize> {
    match crate::graphics::space_components(space) {
        // A pattern space has no components to read a colour from.
        Some(components @ (1 | 3)) => Some(components),
        _ => None,
    }
}

/// R, G, B, A from `values`: the space's colour and an alpha, a gray space's
/// one value standing for all three channels.
///
/// # Safety
///
/// `values` holds `components + 1` readable values, `components` being 1 or 3.
unsafe fn rgba_of(values: *const f64, components: usize) -> [f64; 4] {
    // SAFETY: the caller's count.
    let c = unsafe { std::slice::from_raw_parts(values, components + 1) };
    match components {
        1 => [c[0], c[0], c[0], c[1]],
        _ => [c[0], c[1], c[2], c[3]],
    }
}

/// Where stop `at` of `count` sits when no locations are given: evenly spread,
/// the last at 1, and a lone stop at the ramp's start.
fn even_location(at: usize, count: usize) -> f64 {
    match count {
        0 | 1 => 0.0,
        n => at as f64 / (n - 1) as f64,
    }
}

/// The ramp `count` stops make, each colour read by `rgba`, or `None` when a
/// stop disqualifies the gradient.
///
/// # Safety
///
/// `locations` is null or holds `count` readable values.
unsafe fn make_stops(
    count: usize,
    locations: *const f64,
    rgba: impl Fn(usize) -> Option<[f64; 4]>,
) -> Option<Vec<(f32, [f64; 4])>> {
    if count == 0 {
        return None;
    }
    let mut stops = Vec::with_capacity(count);
    for at in 0..count {
        // SAFETY: the caller's obligation.
        let position = match locations.is_null() {
            true => even_location(at, count),
            false => unsafe { *locations.add(at) },
        };
        // Quartz keeps a ramp inside 0...=1 except at its ends, where one may
        // start before or run past the shape it fills.
        let end = at == 0 || at + 1 == count;
        if !position.is_finite() || (!end && !(0.0..=1.0).contains(&position)) {
            return None;
        }
        stops.push((position as f32, rgba(at)?));
    }
    Some(stops)
}

/// `CGGradientRef CGGradientCreateWithColorComponents(CGColorSpaceRef space,
/// const CGFloat *components, const CGFloat *locations, size_t count)`:
/// `count` colours of the space's components and an alpha.
pub unsafe extern "C" fn CGGradientCreateWithColorComponents(
    space: CFTypeRef,
    components: *const f64,
    locations: *const f64,
    count: usize,
) -> CFTypeRef {
    let Some(per_color) = components_of(space) else {
        return std::ptr::null();
    };
    if components.is_null() {
        return std::ptr::null();
    }
    // SAFETY: the caller supplies `count` colours of that many values, and the
    // locations `make_stops` asks for.
    let stops = unsafe {
        make_stops(count, locations, |at| {
            Some(rgba_of(components.add(at * (per_color + 1)), per_color))
        })
    };
    stops.map_or(std::ptr::null(), new_gradient)
}

/// `CGGradientRef CGGradientCreateWithColors(CGColorSpaceRef space, CFArrayRef
/// colors, const CGFloat *locations)`: the components of each colour, which is
/// the same ramp the components version makes for the same colours.
pub unsafe extern "C" fn CGGradientCreateWithColors(
    space: CFTypeRef,
    colors: CFTypeRef,
    locations: *const f64,
) -> CFTypeRef {
    if components_of(space).is_none() || colors.is_null() {
        return std::ptr::null();
    }
    // SAFETY: an array the caller holds.
    let count = unsafe { corefoundation::api::CFArrayGetCount(colors) };
    if count <= 0 {
        return std::ptr::null();
    }
    // SAFETY: the caller supplies the locations, and the array holds `count`
    // colours, each one RGBA - the one layout a `__CGColor` keeps here.
    let stops = unsafe {
        make_stops(count as usize, locations, |at| {
            let color = corefoundation::api::CFArrayGetValueAtIndex(colors, at as CFIndex);
            let values = crate::cgcontext::CGColorGetComponents(color);
            (!values.is_null()).then(|| rgba_of(values, 3))
        })
    };
    stops.map_or(std::ptr::null(), new_gradient)
}

pub unsafe extern "C" fn CGGradientRetain(gradient: CFTypeRef) -> CFTypeRef {
    if !gradient.is_null() {
        // SAFETY: a gradient the caller holds.
        unsafe { corefoundation::api::CFRetain(gradient) };
    }
    gradient
}

pub unsafe extern "C" fn CGGradientRelease(gradient: CFTypeRef) {
    if !gradient.is_null() {
        // SAFETY: a reference the caller owns.
        unsafe { corefoundation::api::CFRelease(gradient) };
    }
}

/// The shading a gradient paints with: its stops, and the geometry the drawing
/// call gave.
fn shading(
    gradient: CFTypeRef,
    start: (f64, f64),
    end: (f64, f64),
    radial: Option<(f64, f64)>,
    options: u32,
) -> Option<Shading> {
    Some(Shading {
        radial,
        start,
        end,
        extend: (
            options & DRAWS_BEFORE_START != 0,
            options & DRAWS_AFTER_END != 0,
        ),
        stops: stops_of(gradient)?.to_vec(),
    })
}

pub unsafe extern "C" fn CGContextDrawLinearGradient(
    context: CFTypeRef,
    gradient: CFTypeRef,
    start: NSPoint,
    end: NSPoint,
    options: u32,
) {
    // A ramp from a point to itself has no direction to run in, so the band it
    // would fill encloses nothing.
    if start == end {
        return;
    }
    if let Some(paint) = shading(gradient, (start.x, start.y), (end.x, end.y), None, options) {
        crate::quartz::draw_shading(context, paint);
    }
}

pub unsafe extern "C" fn CGContextDrawRadialGradient(
    context: CFTypeRef,
    gradient: CFTypeRef,
    start_center: NSPoint,
    start_radius: f64,
    end_center: NSPoint,
    end_radius: f64,
    options: u32,
) {
    if let Some(paint) = shading(
        gradient,
        (start_center.x, start_center.y),
        (end_center.x, end_center.y),
        Some((start_radius, end_radius)),
        options,
    ) {
        crate::quartz::draw_shading(context, paint);
    }
}

/// `CGContextDrawTiledImage(CGContextRef, CGRect, CGImageRef)`.
///
/// Draws nothing. Repeating the image across the clip needs a source with the
/// rasterizer's `Repeat` spread, and the machinery `CGContextDrawImage` uses
/// pads at the image's edge. Laying the cells out by hand would seam wherever
/// two anti-aliased tile edges meet, which is worse than the untouched region a
/// caller can already handle.
// FIXME (ACCURACY): a tiled image paints nothing until `quartz` can repeat a
// raster over the clip through one shader.
pub unsafe extern "C" fn CGContextDrawTiledImage(
    _context: CFTypeRef,
    _rect: NSRect,
    _image: CFTypeRef,
) {
}

/// `CGInterpolationQuality CGContextGetInterpolationQuality(CGContextRef)`:
/// the filter `CGContextSetInterpolationQuality` chose, answered as the
/// quality that maps to it.
pub unsafe extern "C" fn CGContextGetInterpolationQuality(context: CFTypeRef) -> i32 {
    let Some(state) = crate::quartz::state_of(context) else {
        return INTERPOLATION_DEFAULT;
    };
    match state.current.quality {
        tiny_skia::FilterQuality::Nearest => INTERPOLATION_NONE,
        // FIXME (ACCURACY): the rasterizer filters identically at Medium and
        // High, so both answer High, and a freshly made context does too where
        // Quartz would answer Default.
        _ => INTERPOLATION_HIGH,
    }
}

/// `CGAffineTransform CGContextGetUserSpaceToDeviceSpaceTransform(CGContextRef)`:
/// the current CTM, then the frame that carries base space into device pixels.
pub unsafe extern "C" fn CGContextGetUserSpaceToDeviceSpaceTransform(
    context: CFTypeRef,
) -> CGAffineTransform {
    let (Some(state), Some(frame)) = (
        crate::quartz::state_of(context),
        crate::quartz::frame_of(context),
    ) else {
        return IDENTITY;
    };
    state.current.ctm.then(frame.base)
}

/// `CGBitmapContextGetAlphaInfo(CGContextRef)`: the alpha bits of a bitmap
/// context's layout, and zero for a context this runtime did not make.
pub unsafe extern "C" fn CGBitmapContextGetAlphaInfo(context: CFTypeRef) -> u32 {
    crate::quartz::context_of(context).map_or(0, |context| {
        context.bitmap_info & crate::quartz::ALPHA_INFO_MASK
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A device-RGB space, in which a stop is R, G, B and alpha.
    fn rgb_space() -> CFTypeRef {
        crate::bootstrap();
        // SAFETY: a fresh space, which the caller releases.
        unsafe { crate::graphics::CGColorSpaceCreateDeviceRGB() }
    }

    /// The stops of a two-colour gradient from components, released once read.
    fn stops_from(
        space: CFTypeRef,
        colours: &[f64],
        locations: *const f64,
    ) -> Vec<(f32, [f64; 4])> {
        // SAFETY: the caller supplies two colours of four values, and the
        // locations the call is declared to read.
        let gradient =
            unsafe { CGGradientCreateWithColorComponents(space, colours.as_ptr(), locations, 2) };
        let stops = stops_of(gradient).expect("a gradient").to_vec();
        // SAFETY: the reference this call made.
        unsafe { CGGradientRelease(gradient) };
        stops
    }

    /// A bitmap context over its own storage, which the caller releases.
    fn bitmap_context(bitmap_info: u32) -> CFTypeRef {
        crate::bootstrap();
        // SAFETY: a context over its own storage.
        unsafe {
            crate::cgcontext::CGBitmapContextCreate(
                std::ptr::null_mut(),
                2,
                2,
                8,
                8,
                std::ptr::null(),
                bitmap_info,
            )
        }
    }

    /// The four pixels of a 2x2 premultiplied RGBA context, top row first - the
    /// layout `cgcontext`'s own drawing tests read.
    fn pixels_after(draw: impl FnOnce(CFTypeRef)) -> [[u8; 4]; 4] {
        crate::bootstrap();
        let mut pixels = [[0u8; 4]; 4];
        // SAFETY: two writable rows of two RGBA pixels.
        unsafe {
            let context = crate::cgcontext::CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                2,
                2,
                8,
                8,
                std::ptr::null(),
                1,
            );
            draw(context);
            crate::cgcontext::CGContextRelease(context);
        }
        pixels
    }

    #[test]
    fn components_put_the_stops_where_the_locations_say() {
        let space = rgb_space();
        let red_blue = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0];
        let locations = [0.25, 0.75];
        let stops = stops_from(space, &red_blue, locations.as_ptr());
        assert_eq!(
            stops,
            vec![(0.25, [1.0, 0.0, 0.0, 1.0]), (0.75, [0.0, 0.0, 1.0, 1.0])]
        );
        // SAFETY: the space this test made.
        unsafe { crate::graphics::CGColorSpaceRelease(space) };
    }

    /// Without locations the stops spread evenly over the ramp.
    #[test]
    fn missing_locations_space_the_stops_evenly() {
        let space = rgb_space();
        let three = [
            1.0, 0.0, 0.0, 1.0, // red
            0.0, 1.0, 0.0, 1.0, // green
            0.0, 0.0, 1.0, 1.0, // blue
        ];
        // SAFETY: three colours of four values and no locations.
        let gradient = unsafe {
            CGGradientCreateWithColorComponents(space, three.as_ptr(), std::ptr::null(), 3)
        };
        assert_eq!(
            stops_of(gradient).expect("a gradient").to_vec(),
            vec![
                (0.0, [1.0, 0.0, 0.0, 1.0]),
                (0.5, [0.0, 1.0, 0.0, 1.0]),
                (1.0, [0.0, 0.0, 1.0, 1.0]),
            ]
        );
        // SAFETY: the references these calls made.
        unsafe {
            CGGradientRelease(gradient);
            crate::graphics::CGColorSpaceRelease(space);
        }
    }

    /// The ramp runs across the band between the ends: red up to the middle of
    /// it, blue after, with only the pixels' own centres to sample it at.
    #[test]
    fn a_linear_gradient_paints_from_one_stop_to_the_other() {
        let pixels = pixels_after(|context| {
            let space = rgb_space();
            let red = [1.0, 0.0, 0.0, 1.0];
            let blue = [0.0, 0.0, 1.0, 1.0];
            let colours: Vec<f64> = [red, red, blue, blue].concat();
            let locations = [0.0, 0.5, 0.5, 1.0];
            // SAFETY: four colours of four values that outlive this call, and
            // the context `pixels_after` made.
            unsafe {
                let gradient = CGGradientCreateWithColorComponents(
                    space,
                    colours.as_ptr(),
                    locations.as_ptr(),
                    4,
                );
                CGContextDrawLinearGradient(
                    context,
                    gradient,
                    NSPoint { x: 0.0, y: 0.0 },
                    NSPoint { x: 2.0, y: 0.0 },
                    0,
                );
                CGGradientRelease(gradient);
                crate::graphics::CGColorSpaceRelease(space);
            }
        });
        let red = [255, 0, 0, 255];
        let blue = [0, 0, 255, 255];
        assert_eq!(pixels, [red, blue, red, blue]);
    }

    /// A gradient's stops are the same whether they were read from components
    /// or from `CGColor`s.
    #[test]
    fn colours_match_the_ramp_components_make() {
        let space = rgb_space();
        let red_blue = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0];
        let locations = [0.0, 1.0];
        let from_components = stops_from(space, &red_blue, locations.as_ptr());
        // SAFETY: colours and an array this test makes, and the calls that read
        // and release them.
        let from_colours = unsafe {
            let red = crate::cgcontext::CGColorCreateGenericRGB(1.0, 0.0, 0.0, 1.0);
            let blue = crate::cgcontext::CGColorCreateGenericRGB(0.0, 0.0, 1.0, 1.0);
            let colours = [red, blue];
            let array = corefoundation::api::CFArrayCreate(
                std::ptr::null(),
                colours.as_ptr(),
                2,
                std::ptr::null(),
            );
            let gradient = CGGradientCreateWithColors(space, array, locations.as_ptr());
            let stops = stops_of(gradient).expect("a gradient").to_vec();
            CGGradientRelease(gradient);
            corefoundation::api::CFRelease(array);
            crate::cgcontext::CGColorRelease(red);
            crate::cgcontext::CGColorRelease(blue);
            crate::graphics::CGColorSpaceRelease(space);
            stops
        };
        assert_eq!(from_colours, from_components);
    }

    #[test]
    fn a_gradient_refuses_a_space_or_ramp_it_cannot_read() {
        let space = rgb_space();
        let red_blue = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 1.0];
        let locations = [0.0, 1.0];
        let three = [0.0; 12];
        let misplaced = [0.0, 1.5, 1.0];
        // SAFETY: each call passes what its parameters are declared to take.
        unsafe {
            let null_space = CGGradientCreateWithColorComponents(
                std::ptr::null(),
                red_blue.as_ptr(),
                locations.as_ptr(),
                2,
            );
            assert!(null_space.is_null(), "no space");
            let no_components =
                CGGradientCreateWithColorComponents(space, std::ptr::null(), locations.as_ptr(), 2);
            assert!(no_components.is_null(), "no components");
            let no_colours = CGGradientCreateWithColorComponents(
                space,
                red_blue.as_ptr(),
                locations.as_ptr(),
                0,
            );
            assert!(no_colours.is_null(), "no colours");
            // A location outside the ramp, and not at either end of it.
            let misplaced_stop =
                CGGradientCreateWithColorComponents(space, three.as_ptr(), misplaced.as_ptr(), 3);
            assert!(misplaced_stop.is_null(), "a location off the ramp");
            crate::graphics::CGColorSpaceRelease(space);
        }
    }

    #[test]
    fn the_interpolation_getter_answers_what_the_setter_set() {
        let context = bitmap_context(1);
        // SAFETY: the context `bitmap_context` made, and the calls on it.
        unsafe {
            crate::cgcontext::CGContextSetInterpolationQuality(context, INTERPOLATION_NONE);
            assert_eq!(
                CGContextGetInterpolationQuality(context),
                INTERPOLATION_NONE
            );
            crate::cgcontext::CGContextSetInterpolationQuality(context, INTERPOLATION_HIGH);
            assert_eq!(
                CGContextGetInterpolationQuality(context),
                INTERPOLATION_HIGH
            );
            crate::cgcontext::CGContextRelease(context);
            // A context this runtime did not make has no filter to report.
            assert_eq!(
                CGContextGetInterpolationQuality(std::ptr::null()),
                INTERPOLATION_DEFAULT
            );
        }
    }

    /// An unscaled context's user space is its base space, which the frame
    /// turns upside down into a top-row-first target.
    #[test]
    fn a_bitmap_context_maps_user_space_through_its_frame() {
        let context = bitmap_context(1);
        // SAFETY: the context `bitmap_context` made, and the calls on it.
        unsafe {
            assert_eq!(
                CGContextGetUserSpaceToDeviceSpaceTransform(context),
                CGAffineTransform {
                    d: -1.0,
                    ty: 2.0,
                    ..IDENTITY
                }
            );
            crate::cgcontext::CGContextScaleCTM(context, 2.0, 2.0);
            assert_eq!(CGContextGetUserSpaceToDeviceSpaceTransform(context).a, 2.0);
            crate::cgcontext::CGContextRelease(context);
            // Anything this runtime did not make has no device space.
            assert_eq!(
                CGContextGetUserSpaceToDeviceSpaceTransform(std::ptr::null()),
                IDENTITY
            );
        }
    }

    #[test]
    fn bitmap_alpha_info_is_the_alpha_bits_of_the_layout() {
        let context = bitmap_context(0x2006);
        // SAFETY: the context `bitmap_context` made, and the calls on it.
        unsafe {
            assert_eq!(CGBitmapContextGetAlphaInfo(context), 6);
            crate::cgcontext::CGContextRelease(context);
            // A context this runtime did not make has no layout.
            assert_eq!(CGBitmapContextGetAlphaInfo(std::ptr::null()), 0);
        }
    }
}

exports::exports! {
    functions {
        "CGGradientCreateWithColorComponents" => CGGradientCreateWithColorComponents,
        "CGGradientCreateWithColors" => CGGradientCreateWithColors,
        "CGGradientRetain" => CGGradientRetain,
        "CGGradientRelease" => CGGradientRelease,
        "CGContextDrawLinearGradient" => CGContextDrawLinearGradient,
        "CGContextDrawRadialGradient" => CGContextDrawRadialGradient,
        "CGContextDrawTiledImage" => CGContextDrawTiledImage,
        "CGContextGetInterpolationQuality" => CGContextGetInterpolationQuality,
        "CGContextGetUserSpaceToDeviceSpaceTransform" => CGContextGetUserSpaceToDeviceSpaceTransform,
        "CGBitmapContextGetAlphaInfo" => CGBitmapContextGetAlphaInfo,
    }
}
