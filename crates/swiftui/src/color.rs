//! `SwiftUI.Color` and the adjacent `ColorScheme`/`EnvironmentValues` symbols
//! `FluentUI.framework` calls during static and theme color initialization.

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;

use crate::metadata::{
    CONTEXT_KIND_ENUM, CONTEXT_KIND_STRUCT, ENUM_VWT, ENVIRONMENT_VALUES_SIZE, METADATA_KIND_ENUM,
    METADATA_KIND_STRUCT, MetadataBlock, MetadataResponse, NominalDescriptor, STRUCT_VWT,
};

// Swift stores the strong count minus one, plus the implicit unowned reference.
const PURE_SWIFT_DEALLOC: u64 = 1;
const INITIAL_UNOWNED: u64 = 1 << 1;
const INITIAL_REFCOUNTS: u64 = PURE_SWIFT_DEALLOC | INITIAL_UNOWNED;

/// `Color.RGBColorSpace` tags (4-byte Swift resilient enum globals).
pub const SRGB: u32 = 0;
pub const SRGB_LINEAR: u32 = 1;
pub const DISPLAY_P3: u32 = 2;

/// `Color.RGBColorSpace.sRGB` tag value (4-byte Swift resilient enum global).
pub static RGB_COLOR_SPACE_SRGB: u32 = SRGB;

/// `Color.RGBColorSpace.sRGBLinear` tag value (4-byte Swift resilient enum global).
pub static RGB_COLOR_SPACE_SRGB_LINEAR: u32 = SRGB_LINEAR;

/// `Color.RGBColorSpace.displayP3` tag value (4-byte Swift resilient enum global).
pub static RGB_COLOR_SPACE_DISPLAY_P3: u32 = DISPLAY_P3;

/// `ColorScheme.light` and `ColorScheme.dark` tag values.
pub static COLOR_SCHEME_LIGHT: u32 = 0;
pub static COLOR_SCHEME_DARK: u32 = 1;

pub static COLOR_NOMINAL_TYPE_DESCRIPTOR: NominalDescriptor =
    NominalDescriptor::new(CONTEXT_KIND_STRUCT);
pub static COLOR_RESOLVED_NOMINAL_TYPE_DESCRIPTOR: NominalDescriptor =
    NominalDescriptor::new(CONTEXT_KIND_STRUCT);

/// Static readable metadata pointed to by every [`ColorBox`]'s first word.
#[repr(C, align(16))]
struct BoxMetadata {
    // HeapMetadataHeader::destroy is two words before the metadata address point.
    destroy: unsafe extern "C" fn(),
    _vwt: usize,
    kind: usize,
    _extra: [usize; 16],
}

// The Swift heap destroyer receives its object in the swiftself register.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn destroy_box() {
    core::arch::naked_asm!("mov x0, x20", "b {imp}", imp = sym destroy_box_impl);
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
unsafe extern "C" fn destroy_box() {
    core::arch::naked_asm!("mov rdi, r13", "jmp {imp}", imp = sym destroy_box_impl);
}

unsafe extern "C" fn destroy_box_impl(color: *mut ColorBox) {
    // SAFETY: final strong release of a private, component-only allocation.
    unsafe { objc::allocator::guest_free(color.cast()) };
}

/// Emulation cannot enter the native swiftself adapter in the heap header.
///
/// # Safety
/// For the box destroyer, `color` must be the object on its final strong release.
#[inline]
pub unsafe fn try_destroy_box(callee: u64, color: *mut ColorBox) -> bool {
    if callee != BOX_METADATA.destroy as *const () as u64 || !unsafe { is_our_box(color) } {
        return false;
    }
    // SAFETY: the caller supplies swiftself, and its metadata matches this box.
    unsafe { destroy_box_impl(color) };
    true
}

static BOX_METADATA: BoxMetadata = BoxMetadata {
    destroy: destroy_box,
    _vwt: 0,
    kind: 0,
    _extra: [0; 16],
};

/// Minimal context descriptors for the enum and struct metadata blocks.
static RGB_COLOR_SPACE_DESCRIPTOR: NominalDescriptor = NominalDescriptor::new(CONTEXT_KIND_ENUM);
static COLOR_SCHEME_DESCRIPTOR: NominalDescriptor = NominalDescriptor::new(CONTEXT_KIND_ENUM);
static ENVIRONMENT_VALUES_DESCRIPTOR: NominalDescriptor =
    NominalDescriptor::new(CONTEXT_KIND_STRUCT);

pub static RGB_COLOR_SPACE_METADATA: MetadataBlock = MetadataBlock::new(
    &ENUM_VWT as *const _,
    METADATA_KIND_ENUM,
    &RGB_COLOR_SPACE_DESCRIPTOR,
);
pub static COLOR_SCHEME_METADATA: MetadataBlock = MetadataBlock::new(
    &ENUM_VWT as *const _,
    METADATA_KIND_ENUM,
    &COLOR_SCHEME_DESCRIPTOR,
);
pub static ENVIRONMENT_VALUES_METADATA: MetadataBlock = MetadataBlock::new(
    &STRUCT_VWT as *const _,
    METADATA_KIND_STRUCT,
    &ENVIRONMENT_VALUES_DESCRIPTOR,
);

/// `SwiftUI.Color` is a 1-word struct holding a pointer to an opaque
/// `AnyColorBox` Swift object. The first two words match Swift's `HeapObject`
/// layout (`metadata` at 0, inline `refcounts` at 8) so the prefix's
/// `libswiftCore.dylib` can retain and release the box.
#[repr(C)]
pub struct ColorBox {
    pub metadata: *const c_void,
    pub refcounts: AtomicU64,
    // Source colors are resolved eagerly; the box owns no external references.
    pub red: f64,
    pub green: f64,
    pub blue: f64,
    pub opacity: f64,
    pub color_space: u32,
}

/// `SwiftUI.Color.Resolved`: four `Float` components.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ColorResolved {
    pub red: f32,
    pub green: f32,
    pub blue: f32,
    pub opacity: f32,
}

fn box_metadata_ptr() -> *const c_void {
    &BOX_METADATA.kind as *const usize as *const c_void
}

fn alloc_color_box(
    red: f64,
    green: f64,
    blue: f64,
    opacity: f64,
    color_space: u32,
) -> *mut ColorBox {
    // SAFETY: `guest_malloc` returns `size_of::<ColorBox>()` writable bytes or
    // null; guest memory is addressable by the host on both backends.
    let raw = unsafe { objc::allocator::guest_malloc(size_of::<ColorBox>()) } as *mut ColorBox;
    if raw.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: freshly allocated and aligned; initialize the whole layout before
    // handing the pointer to the guest.
    unsafe {
        raw.write(ColorBox {
            metadata: box_metadata_ptr(),
            refcounts: AtomicU64::new(INITIAL_REFCOUNTS),
            red,
            green,
            blue,
            opacity,
            color_space,
        });
    }
    raw
}

unsafe fn is_our_box(color: *const ColorBox) -> bool {
    if color.is_null() {
        return false;
    }
    // SAFETY: a non-null Color box is expected to be readable; checking the
    // metadata word distinguishes our boxes from foreign Swift values.
    unsafe { (*color).metadata == box_metadata_ptr() }
}

unsafe fn components_of(color: *const ColorBox) -> Option<(f64, f64, f64, f64, u32)> {
    if !unsafe { is_our_box(color) } {
        return None;
    }
    // SAFETY: `is_our_box` verified the pointer names a `ColorBox` this crate
    // allocated and pinned.
    let boxed = unsafe { &*color };
    Some((
        boxed.red,
        boxed.green,
        boxed.blue,
        boxed.opacity,
        boxed.color_space,
    ))
}

const SRGB_LINEAR_THRESHOLD: f64 = 0.04045;
const SRGB_ENCODE_THRESHOLD: f64 = 0.0031308;
const SRGB_TRANSFER_SCALE: f64 = 12.92;
const SRGB_TRANSFER_OFFSET: f64 = 0.055;
const SRGB_TRANSFER_GAIN: f64 = 1.055;
const SRGB_TRANSFER_GAMMA: f64 = 2.4;

/// Display P3 to linear sRGB, both referenced to D65.
const P3_TO_LINEAR_SRGB: [[f64; 3]; 3] = [
    [1.224_940_202_847, -0.224_940_202_847, 0.0],
    [-0.042_056_955_042, 1.042_056_955_042, 0.0],
    [-0.019_637_554_587, -0.078_636_045_650, 1.098_273_600_238],
];

fn srgb_to_linear(channel: f64) -> f64 {
    let magnitude = channel.abs();
    let linear = if magnitude <= SRGB_LINEAR_THRESHOLD {
        magnitude / SRGB_TRANSFER_SCALE
    } else {
        ((magnitude + SRGB_TRANSFER_OFFSET) / SRGB_TRANSFER_GAIN).powf(SRGB_TRANSFER_GAMMA)
    };
    linear.copysign(channel)
}

fn linear_to_srgb(channel: f64) -> f64 {
    let magnitude = channel.abs();
    let encoded = if magnitude <= SRGB_ENCODE_THRESHOLD {
        magnitude * SRGB_TRANSFER_SCALE
    } else {
        SRGB_TRANSFER_GAIN * magnitude.powf(1.0 / SRGB_TRANSFER_GAMMA) - SRGB_TRANSFER_OFFSET
    };
    encoded.copysign(channel)
}

fn multiply_matrix(matrix: &[[f64; 3]; 3], rgb: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|row| (0..3).map(|col| matrix[row][col] * rgb[col]).sum::<f64>())
}

fn known_space(space: u32) -> bool {
    matches!(space, SRGB | SRGB_LINEAR | DISPLAY_P3)
}

/// `Color.Resolved` stores extended linear sRGB components.
///
/// An unknown tag is refused rather than approximated as sRGB.
fn to_linear_srgb(rgb: [f64; 3], space: u32) -> Option<[f64; 3]> {
    match space {
        SRGB => Some(rgb.map(srgb_to_linear)),
        SRGB_LINEAR => Some(rgb),
        DISPLAY_P3 => Some(multiply_matrix(&P3_TO_LINEAR_SRGB, rgb.map(srgb_to_linear))),
        _ => None,
    }
}

/// `NSColor` device RGB uses the sRGB transfer function and primaries.
///
/// An unknown tag is refused rather than passed through as sRGB.
fn to_srgb(rgb: [f64; 3], space: u32) -> Option<[f64; 3]> {
    match space {
        SRGB => Some(rgb),
        SRGB_LINEAR => Some(rgb.map(linear_to_srgb)),
        DISPLAY_P3 => {
            Some(multiply_matrix(&P3_TO_LINEAR_SRGB, rgb.map(srgb_to_linear)).map(linear_to_srgb))
        }
        _ => None,
    }
}

/// Components of an `NSColor` (resolving dynamic providers through AppKit).
fn ns_color_components(ns_color: *mut c_void) -> (f64, f64, f64, f64) {
    if ns_color.is_null() {
        return (0.0, 0.0, 0.0, 1.0);
    }
    appkit::bootstrap();
    // SAFETY: `NSColor` is an Objective-C object; `components` accepts any
    // object and falls back to opaque black for anything that is not one of
    // AppKit's colours.
    unsafe { appkit::color::components(ns_color as objc::object::Id) }
}

/// Components of a `CGColorRef`, in RGBA.
fn cg_color_components(cg_color: *mut c_void) -> (f64, f64, f64, f64) {
    if cg_color.is_null() {
        return (0.0, 0.0, 0.0, 1.0);
    }
    appkit::bootstrap();
    // SAFETY: `CGColorGetComponents` returns null for anything that is not a
    // `__CGColor` this runtime made.
    let count = unsafe { appkit::cgcontext::CGColorGetNumberOfComponents(cg_color) };
    let ptr = unsafe { appkit::cgcontext::CGColorGetComponents(cg_color) };
    if ptr.is_null() || count == 0 {
        return (0.0, 0.0, 0.0, 1.0);
    }
    // SAFETY: `count` components are readable at `ptr`; AppKit stores RGBA.
    let comps = unsafe { std::slice::from_raw_parts(ptr, count) };
    match count {
        1 => (comps[0], comps[0], comps[0], 1.0),
        2 => (comps[0], comps[0], comps[0], comps[1]),
        3 => (comps[0], comps[1], comps[2], 1.0),
        _ => (comps[0], comps[1], comps[2], comps[3]),
    }
}

pub(crate) fn ns_color_from_components(
    red: f64,
    green: f64,
    blue: f64,
    opacity: f64,
) -> *mut c_void {
    appkit::bootstrap();
    let Some(class) = objc::class::lookup(c"NSColor") else {
        return std::ptr::null_mut();
    };
    // SAFETY: `+[NSColor colorWithRed:green:blue:alpha:]` takes four CGFloats
    // and answers an autoreleased NSColor (or nil).
    let send: unsafe extern "C" fn(
        objc::object::Id,
        objc::sel::Sel,
        f64,
        f64,
        f64,
        f64,
    ) -> objc::object::Id = unsafe { std::mem::transmute(objc::msg::entry()) };
    let color = unsafe {
        send(
            objc::class::ptr(class) as objc::object::Id,
            objc::sel::get("colorWithRed:green:blue:alpha:"),
            red,
            green,
            blue,
            opacity,
        )
    };
    if color.is_null() {
        return std::ptr::null_mut();
    }
    // The constructor returns +0 (autoreleased); the Swift initializer returns
    // +1 owned, so retain before handing it back.
    objc::arc::retain(color)
}

/// `SwiftUI.Color.init(_ nsColor: NSColor)` and `init(nsColor: NSColor)`.
///
/// Resolving eagerly keeps the box independent of the source object's lifetime.
pub unsafe extern "C" fn color_init_ns_color(ns_color: *mut c_void) -> *mut ColorBox {
    let (red, green, blue, opacity) = ns_color_components(ns_color);
    alloc_color_box(red, green, blue, opacity, 0)
}

/// `SwiftUI.Color.init(_ cgColor: CGColor)`.
///
/// As in [`color_init_ns_color`], no source object is retained.
pub unsafe extern "C" fn color_init_cg_color(cg_color: *mut c_void) -> *mut ColorBox {
    let (red, green, blue, opacity) = cg_color_components(cg_color);
    alloc_color_box(red, green, blue, opacity, 0)
}

/// `SwiftUI.Color.black`.
pub extern "C" fn color_black() -> *mut ColorBox {
    alloc_color_box(0.0, 0.0, 0.0, 1.0, 0)
}

/// `SwiftUI.Color.clear`.
pub extern "C" fn color_clear() -> *mut ColorBox {
    alloc_color_box(0.0, 0.0, 0.0, 0.0, 0)
}

/// `SwiftUI.Color.opacity(_:)`.
pub unsafe extern "C" fn color_opacity(color: *mut ColorBox, opacity: f64) -> *mut ColorBox {
    let Some((red, green, blue, alpha, space)) = (unsafe { components_of(color) }) else {
        return std::ptr::null_mut();
    };
    if !known_space(space) {
        return std::ptr::null_mut();
    }
    alloc_color_box(red, green, blue, alpha * opacity, space)
}

/// `SwiftUI.Color.init(_ colorSpace: RGBColorSpace, red: Double, green: Double, blue: Double, opacity: Double)`.
///
/// The resilient `RGBColorSpace` argument arrives indirectly as a pointer to
/// its enum buffer in `x0`/`rdi`.
pub unsafe extern "C" fn color_init_rgb(
    color_space: *const u32,
    red: f64,
    green: f64,
    blue: f64,
    opacity: f64,
) -> *mut ColorBox {
    let space = if color_space.is_null() {
        SRGB
    } else {
        // SAFETY: the caller passes a buffer holding a 4-byte `RGBColorSpace`.
        unsafe { *color_space }
    };
    // An unknown tag has no defined conversion; refuse rather than assume sRGB.
    if !known_space(space) {
        return std::ptr::null_mut();
    }
    alloc_color_box(red, green, blue, opacity, space)
}

/// `SwiftUI.Color.RGBColorSpace` type metadata accessor.
pub extern "C" fn rgb_color_space_metadata(_request: *mut c_void) -> MetadataResponse {
    RGB_COLOR_SPACE_METADATA.response()
}

/// `SwiftUI.Color.==`.
pub unsafe extern "C" fn color_eq(a: *mut ColorBox, b: *mut ColorBox) -> bool {
    match (unsafe { components_of(a) }, unsafe { components_of(b) }) {
        (Some((ar, ag, ab, aa, aspace)), Some((br, bg, bb, ba, bspace)))
            if known_space(aspace) && known_space(bspace) =>
        {
            a == b || (aspace == bspace && ar == br && ag == bg && ab == bb && aa == ba)
        }
        _ => false,
    }
}

/// `SwiftUI.Color.hash(into:)`.
///
/// FIXME (ACCURACY): combining nothing into the guest's `Hasher` avoids
/// assuming its layout. The `Hashable` contract still holds because equal
/// colours produce equal hashes.
pub unsafe extern "C" fn color_hash(_hasher: *mut c_void, _color: *mut ColorBox) {}

/// `SwiftUI.Color.resolve(in:)`.
///
/// On arm64 Swift returns `Color.Resolved` in `s0`–`s3`, which matches a
/// `#[repr(C)]` struct of four `f32` fields.
pub unsafe extern "C" fn color_resolve(
    _environment: *const c_void,
    color: *mut ColorBox,
) -> ColorResolved {
    let invalid = ColorResolved {
        red: f32::NAN,
        green: f32::NAN,
        blue: f32::NAN,
        opacity: f32::NAN,
    };
    let Some((red, green, blue, opacity, space)) = (unsafe { components_of(color) }) else {
        return invalid;
    };
    match to_linear_srgb([red, green, blue], space) {
        Some([red, green, blue]) => ColorResolved {
            red: red as f32,
            green: green as f32,
            blue: blue as f32,
            opacity: opacity as f32,
        },
        // Unreachable for a box this crate made; NaN rather than a wrong colour.
        None => invalid,
    }
}

/// `SwiftUI.Color.init(_ resolved: Color.Resolved)`.
pub extern "C" fn color_init_resolved(resolved: ColorResolved) -> *mut ColorBox {
    alloc_color_box(
        resolved.red as f64,
        resolved.green as f64,
        resolved.blue as f64,
        resolved.opacity as f64,
        SRGB_LINEAR,
    )
}

/// `SwiftUI.Color.init<Style: ShapeStyle & Hashable>(_ style: Style)`.
///
/// The generic `ShapeStyle` witness table is not implemented. Rather than
/// returning a null `Color` from a non-failable initializer - which the caller
/// cannot tell from a real value - the symbol is not exported, so a guest that
/// imports it fails to resolve instead of silently producing a broken color.
/// `NSColor.init(_ color: SwiftUI.Color)` from SwiftUI's AppKit extension.
pub unsafe extern "C" fn ns_color_init_with_color(color: *mut ColorBox) -> *mut c_void {
    let Some((red, green, blue, opacity, space)) = (unsafe { components_of(color) }) else {
        return std::ptr::null_mut();
    };
    let Some([red, green, blue]) = to_srgb([red, green, blue], space) else {
        return std::ptr::null_mut();
    };
    ns_color_from_components(red, green, blue, opacity)
}

/// `SwiftUI.ColorScheme` type metadata accessor.
pub extern "C" fn color_scheme_metadata(_request: *mut c_void) -> MetadataResponse {
    COLOR_SCHEME_METADATA.response()
}

/// `SwiftUI.ColorScheme.==`.
pub unsafe extern "C" fn color_scheme_eq(a: *const u32, b: *const u32) -> bool {
    if a.is_null() || b.is_null() {
        return a == b;
    }
    // SAFETY: callers pass buffers holding a 4-byte `ColorScheme`.
    unsafe { *a == *b }
}

/// `SwiftUI.EnvironmentValues` type metadata accessor.
pub extern "C" fn environment_values_metadata(_request: *mut c_void) -> MetadataResponse {
    ENVIRONMENT_VALUES_METADATA.response()
}

pub(crate) unsafe fn env_values_init_impl(out: *mut u8) {
    if !out.is_null() {
        // SAFETY: the caller allocated ENVIRONMENT_VALUES_SIZE bytes for the
        // initializer's return buffer.
        unsafe { std::ptr::write_bytes(out, 0, ENVIRONMENT_VALUES_SIZE) };
    }
}

pub(crate) unsafe fn env_get_color_scheme_impl(out: *mut u8, env: *const u8) {
    if out.is_null() {
        return;
    }
    let tag = if env.is_null() {
        0
    } else {
        // SAFETY: `env` points at an ENVIRONMENT_VALUES_SIZE buffer whose first
        // word holds the ColorScheme tag.
        unsafe { *(env as *const u32) }
    };
    // SAFETY: `out` is the caller's ColorScheme buffer (4 bytes).
    unsafe { *(out as *mut u32) = tag };
}

pub(crate) unsafe fn env_set_color_scheme_impl(env: *mut u8, new_value: *const u32) {
    if env.is_null() {
        return;
    }
    let tag = if new_value.is_null() {
        0
    } else {
        // SAFETY: `new_value` points at a ColorScheme buffer (4 bytes).
        unsafe { *new_value }
    };
    // SAFETY: `env` points at an ENVIRONMENT_VALUES_SIZE buffer.
    unsafe { *(env as *mut u32) = tag };
}

pub(crate) unsafe fn env_is_presented_impl(_env: *const u8) -> bool {
    false
}

/// `SwiftUI.EnvironmentValues.init()`.
///
/// Swift passes the resilient struct's return buffer in `x8` on arm64 and
/// `rax` on x86-64; the naked thunks below move it into the C argument register.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_values_init() {
    core::arch::naked_asm!(
        "mov x0, x8",
        "b {imp}",
        imp = sym env_values_init_impl,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_values_init() {
    core::arch::naked_asm!(
        "mov rdi, rax",
        "jmp {imp}",
        imp = sym env_values_init_impl,
    );
}

/// `SwiftUI.EnvironmentValues.colorScheme` getter.
///
/// `self` arrives in Swift's `swiftself` register (`x20` on arm64, `r13` on
/// x86-64) and the resilient `ColorScheme` return buffer in `x8`/`rax`.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_get_color_scheme() {
    core::arch::naked_asm!(
        "mov x1, x20",
        "mov x0, x8",
        "b {imp}",
        imp = sym env_get_color_scheme_impl,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_get_color_scheme() {
    core::arch::naked_asm!(
        "mov rsi, r13",
        "mov rdi, rax",
        "jmp {imp}",
        imp = sym env_get_color_scheme_impl,
    );
}

/// `SwiftUI.EnvironmentValues.colorScheme` setter.
///
/// The new `ColorScheme` buffer is in `x0`/`rdi`; `self` is in `x20`/`r13`.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_set_color_scheme() {
    core::arch::naked_asm!(
        "mov x1, x0",
        "mov x0, x20",
        "b {imp}",
        imp = sym env_set_color_scheme_impl,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_set_color_scheme() {
    core::arch::naked_asm!(
        "mov rsi, rdi",
        "mov rdi, r13",
        "jmp {imp}",
        imp = sym env_set_color_scheme_impl,
    );
}

/// `SwiftUI.EnvironmentValues.isPresented` getter.
///
/// `self` arrives in `x20`/`r13`; this minimal environment is never presented.
#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_is_presented() {
    core::arch::naked_asm!(
        "mov x0, x20",
        "b {imp}",
        imp = sym env_is_presented_impl,
    );
}

#[cfg(target_arch = "x86_64")]
#[unsafe(naked)]
pub unsafe extern "C" fn env_is_presented() {
    core::arch::naked_asm!(
        "mov rdi, r13",
        "jmp {imp}",
        imp = sym env_is_presented_impl,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    fn with_space(space: u32, rgb: [f64; 3]) -> *mut ColorBox {
        let tag = space;
        unsafe { color_init_rgb(&tag, rgb[0], rgb[1], rgb[2], 0.75) }
    }

    #[test]
    fn opacity_preserves_the_rgb_color_space() {
        for space in [SRGB, SRGB_LINEAR, DISPLAY_P3] {
            let color = with_space(space, [0.2, 0.4, 0.6]);
            let faded = unsafe { color_opacity(color, 0.5) };
            assert_eq!(unsafe { (*faded).color_space }, space);
            assert_eq!(
                unsafe { components_of(faded) },
                Some((0.2, 0.4, 0.6, 0.375, space))
            );
        }
    }

    #[test]
    fn unknown_color_space_tag_is_rejected() {
        let unknown = DISPLAY_P3 + 1;
        let rejected = unsafe { color_init_rgb(&unknown, 0.1, 0.2, 0.3, 1.0) };
        assert!(
            rejected.is_null(),
            "an unknown tag must not fall back to sRGB"
        );
        assert_eq!(to_linear_srgb([0.1, 0.2, 0.3], unknown), None);
        assert_eq!(to_srgb([0.1, 0.2, 0.3], unknown), None);

        // Downstream consumers must propagate refusal instead of fabricating sRGB black.
        assert!(unsafe { color_opacity(rejected, 0.5) }.is_null());
        assert!(unsafe { ns_color_init_with_color(rejected) }.is_null());
        let resolved = unsafe { color_resolve(std::ptr::null(), rejected) };
        assert!(resolved.red.is_nan());
        assert!(resolved.green.is_nan());
        assert!(resolved.blue.is_nan());
        assert!(resolved.opacity.is_nan());
        assert!(!unsafe { color_eq(rejected, rejected) });
        assert!(!unsafe { color_eq(rejected, color_black()) });
    }

    #[test]
    fn equality_distinguishes_rgb_color_spaces() {
        let srgb = with_space(SRGB, [0.5, 0.5, 0.5]);
        let linear = with_space(SRGB_LINEAR, [0.5, 0.5, 0.5]);
        let p3 = with_space(DISPLAY_P3, [0.5, 0.5, 0.5]);
        let same = with_space(SRGB, [0.5, 0.5, 0.5]);
        assert!(unsafe { color_eq(srgb, same) });
        assert!(!unsafe { color_eq(srgb, linear) });
        assert!(!unsafe { color_eq(srgb, p3) });
        assert!(!unsafe { color_eq(linear, p3) });
    }

    #[test]
    fn resolve_converts_each_space_to_linear_srgb() {
        let gray = 0.5_f64;
        let expected_linear = srgb_to_linear(gray);
        assert!((expected_linear - 0.214_041_139_6).abs() < 1e-7);

        let resolved = unsafe { color_resolve(std::ptr::null(), with_space(SRGB, [gray; 3])) };
        assert!((f64::from(resolved.red) - expected_linear).abs() < 1e-6);
        assert!((f64::from(resolved.green) - expected_linear).abs() < 1e-6);
        assert!((f64::from(resolved.blue) - expected_linear).abs() < 1e-6);
        assert_eq!(resolved.opacity, 0.75);

        let resolved =
            unsafe { color_resolve(std::ptr::null(), with_space(SRGB_LINEAR, [gray; 3])) };
        assert!((f64::from(resolved.red) - gray).abs() < 1e-6);

        // Display P3 primaries are wider than sRGB, including negative lobes.
        let resolved =
            unsafe { color_resolve(std::ptr::null(), with_space(DISPLAY_P3, [1.0, 0.0, 0.0])) };
        assert!((f64::from(resolved.red) - 1.224_940_202_847).abs() < 1e-6);
        assert!((f64::from(resolved.green) + 0.042_056_955_042).abs() < 1e-6);
        assert!((f64::from(resolved.blue) + 0.019_637_554_587).abs() < 1e-6);

        let resolved =
            unsafe { color_resolve(std::ptr::null(), with_space(DISPLAY_P3, [gray; 3])) };
        assert!((f64::from(resolved.red) - expected_linear).abs() < 1e-6);
    }

    #[test]
    fn ns_color_converts_linear_and_p3_to_srgb() {
        appkit::bootstrap();
        let linear = with_space(SRGB_LINEAR, [0.5, 0.25, 0.0]);
        let ns = unsafe { ns_color_init_with_color(linear) };
        assert!(!ns.is_null());
        let got = unsafe { appkit::color::components(ns) };
        assert!((got.0 - 0.735_356_987_3).abs() < 1e-6);
        assert!((got.1 - 0.537_098_712_1).abs() < 1e-6);
        assert_eq!(got.2, 0.0);
        assert_eq!(got.3, 0.75);
        objc::arc::release(ns);

        let gray = 0.5_f64;
        let p3 = with_space(DISPLAY_P3, [gray; 3]);
        let ns = unsafe { ns_color_init_with_color(p3) };
        let got = unsafe { appkit::color::components(ns) };
        assert!((got.0 - gray).abs() < 1e-6);
        assert!((got.1 - gray).abs() < 1e-6);
        assert!((got.2 - gray).abs() < 1e-6);
        objc::arc::release(ns);
    }

    #[test]
    fn resolved_init_uses_linear_srgb_space() {
        let resolved = ColorResolved {
            red: 0.25,
            green: 0.5,
            blue: 0.75,
            opacity: 1.0,
        };
        let boxed = color_init_resolved(resolved);
        assert_eq!(unsafe { (*boxed).color_space }, SRGB_LINEAR);
        assert_eq!(unsafe { color_resolve(std::ptr::null(), boxed) }, resolved);
    }
}
