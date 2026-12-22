//! `SwiftUI.Color` and the adjacent `ColorScheme`/`EnvironmentValues` symbols
//! `FluentUI.framework` calls during static and theme color initialization.

use std::ffi::c_void;
use std::sync::atomic::AtomicU64;

use crate::metadata::{ENUM_VWT, ENVIRONMENT_VALUES_SIZE, MetadataBlock, STRUCT_VWT};

/// Swift's inline `RefCountBitsT` word for strong count 2: one permanent pin
/// held by this crate plus the +1 reference returned to the guest. Balanced
/// `swift_retain`/`swift_release` calls leave the pin at 1, so `libswiftCore`
/// never reaches its dealloc slow path for an opaque box without real Swift
/// class metadata.
const PINNED_REFCOUNTS: u64 = 0x3 | (1u64 << 33);

/// `Color.RGBColorSpace.sRGB` tag value (4-byte Swift resilient enum global).
pub static RGB_COLOR_SPACE_SRGB: u32 = 0;

/// `ColorScheme.light` and `ColorScheme.dark` tag values.
pub static COLOR_SCHEME_LIGHT: u32 = 0;
pub static COLOR_SCHEME_DARK: u32 = 1;

/// Readable placeholder for the nominal type descriptors and witness table
/// `FluentUI.framework` imports as data symbols.
#[repr(C, align(16))]
pub struct DataBlob(pub [usize; 16]);

pub static COLOR_NOMINAL_TYPE_DESCRIPTOR: DataBlob = DataBlob([0; 16]);
pub static COLOR_RESOLVED_NOMINAL_TYPE_DESCRIPTOR: DataBlob = DataBlob([0; 16]);
pub static COLOR_RESOLVED_SHAPE_STYLE_WITNESS_TABLE: DataBlob = DataBlob([0; 16]);

/// Static readable metadata pointed to by every [`ColorBox`]'s first word.
#[repr(C, align(16))]
struct BoxMetadata {
    _pad: usize,
    _vwt: usize,
    kind: usize,
    _extra: [usize; 16],
}

static BOX_METADATA: BoxMetadata = BoxMetadata {
    _pad: 0,
    _vwt: 0,
    kind: 0,
    _extra: [0; 16],
};

pub static RGB_COLOR_SPACE_METADATA: MetadataBlock = MetadataBlock::new(&ENUM_VWT as *const _);
pub static COLOR_SCHEME_METADATA: MetadataBlock = MetadataBlock::new(&ENUM_VWT as *const _);
pub static ENVIRONMENT_VALUES_METADATA: MetadataBlock = MetadataBlock::new(&STRUCT_VWT as *const _);

/// `SwiftUI.Color` is a 1-word struct holding a pointer to an opaque
/// `AnyColorBox` Swift object. The first two words match Swift's `HeapObject`
/// layout (`metadata` at 0, inline `refcounts` at 8) so the prefix's
/// `libswiftCore.dylib` can retain and release the box.
#[repr(C)]
pub struct ColorBox {
    pub metadata: *const c_void,
    pub refcounts: AtomicU64,
    /// Retained `NSColor` (+1), when created from one.
    pub ns_color: *mut c_void,
    /// Retained `CGColorRef` (+1), when created from one.
    pub cg_color: *mut c_void,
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
    ns_color: *mut c_void,
    cg_color: *mut c_void,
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
            refcounts: AtomicU64::new(PINNED_REFCOUNTS),
            ns_color,
            cg_color,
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

unsafe fn components_of(color: *const ColorBox) -> Option<(f64, f64, f64, f64)> {
    if !unsafe { is_our_box(color) } {
        return None;
    }
    // SAFETY: `is_our_box` verified the pointer names a `ColorBox` this crate
    // allocated and pinned.
    let boxed = unsafe { &*color };
    Some((boxed.red, boxed.green, boxed.blue, boxed.opacity))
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

fn retain_ns_color(ns_color: *mut c_void) -> *mut c_void {
    if ns_color.is_null() {
        std::ptr::null_mut()
    } else {
        // SAFETY: the caller passes an `NSColor` object.
        objc::arc::retain(ns_color as objc::object::Id)
    }
}

fn retain_cg_color(cg_color: *mut c_void) -> *mut c_void {
    if cg_color.is_null() {
        std::ptr::null_mut()
    } else {
        appkit::bootstrap();
        // SAFETY: the caller passes a `CGColorRef`; `CGColorRetain` forwards to
        // CoreFoundation's retain.
        unsafe { appkit::cgcontext::CGColorRetain(cg_color) as *mut c_void }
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
pub unsafe extern "C" fn color_init_ns_color(ns_color: *mut c_void) -> *mut ColorBox {
    let (red, green, blue, opacity) = ns_color_components(ns_color);
    let owned_ns = retain_ns_color(ns_color);
    alloc_color_box(red, green, blue, opacity, 0, owned_ns, std::ptr::null_mut())
}

/// `SwiftUI.Color.init(_ cgColor: CGColor)`.
pub unsafe extern "C" fn color_init_cg_color(cg_color: *mut c_void) -> *mut ColorBox {
    let (red, green, blue, opacity) = cg_color_components(cg_color);
    let owned_cg = retain_cg_color(cg_color);
    alloc_color_box(red, green, blue, opacity, 0, std::ptr::null_mut(), owned_cg)
}

/// `SwiftUI.Color.black`.
pub extern "C" fn color_black() -> *mut ColorBox {
    alloc_color_box(
        0.0,
        0.0,
        0.0,
        1.0,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// `SwiftUI.Color.clear`.
pub extern "C" fn color_clear() -> *mut ColorBox {
    alloc_color_box(
        0.0,
        0.0,
        0.0,
        0.0,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// `SwiftUI.Color.opacity(_:)`.
pub unsafe extern "C" fn color_opacity(color: *mut ColorBox, opacity: f64) -> *mut ColorBox {
    let (red, green, blue, alpha) = unsafe { components_of(color) }.unwrap_or((0.0, 0.0, 0.0, 1.0));
    alloc_color_box(
        red,
        green,
        blue,
        alpha * opacity,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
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
        0
    } else {
        // SAFETY: the caller passes a buffer holding a 4-byte `RGBColorSpace`.
        unsafe { *color_space }
    };
    alloc_color_box(
        red,
        green,
        blue,
        opacity,
        space,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// `SwiftUI.Color.RGBColorSpace` type metadata accessor.
pub extern "C" fn rgb_color_space_metadata(_request: *mut c_void) -> *mut c_void {
    RGB_COLOR_SPACE_METADATA.ptr()
}

/// `SwiftUI.Color.==`.
pub unsafe extern "C" fn color_eq(a: *mut ColorBox, b: *mut ColorBox) -> bool {
    if a == b {
        return true;
    }
    match (unsafe { components_of(a) }, unsafe { components_of(b) }) {
        (Some((ar, ag, ab, aa)), Some((br, bg, bb, ba))) => {
            ar == br && ag == bg && ab == bb && aa == ba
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
    let (red, green, blue, opacity) =
        unsafe { components_of(color) }.unwrap_or((0.0, 0.0, 0.0, 1.0));
    ColorResolved {
        red: red as f32,
        green: green as f32,
        blue: blue as f32,
        opacity: opacity as f32,
    }
}

/// `SwiftUI.Color.init(_ resolved: Color.Resolved)`.
pub extern "C" fn color_init_resolved(resolved: ColorResolved) -> *mut ColorBox {
    alloc_color_box(
        resolved.red as f64,
        resolved.green as f64,
        resolved.blue as f64,
        resolved.opacity as f64,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// `SwiftUI.Color.init<Style: ShapeStyle & Hashable>(_ style: Style)`.
///
/// A minimal stub: the style value is opaque without its witness tables, so a
/// clean opaque colour box is returned instead of interpreting it.
pub unsafe extern "C" fn color_init_shape_style(
    _style: *const c_void,
    _metadata: *const c_void,
    _style_witness: *const c_void,
    _hashable_witness: *const c_void,
) -> *mut ColorBox {
    alloc_color_box(
        0.0,
        0.0,
        0.0,
        1.0,
        0,
        std::ptr::null_mut(),
        std::ptr::null_mut(),
    )
}

/// `NSColor.init(_ color: SwiftUI.Color)` from SwiftUI's AppKit extension.
pub unsafe extern "C" fn ns_color_init_with_color(color: *mut ColorBox) -> *mut c_void {
    let (red, green, blue, opacity) =
        unsafe { components_of(color) }.unwrap_or((0.0, 0.0, 0.0, 1.0));
    ns_color_from_components(red, green, blue, opacity)
}

/// `SwiftUI.ColorScheme` type metadata accessor.
pub extern "C" fn color_scheme_metadata(_request: *mut c_void) -> *mut c_void {
    COLOR_SCHEME_METADATA.ptr()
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
pub extern "C" fn environment_values_metadata(_request: *mut c_void) -> *mut c_void {
    ENVIRONMENT_VALUES_METADATA.ptr()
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
