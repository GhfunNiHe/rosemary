use std::cell::Cell;
use std::ffi::c_void;

use foundation::geometry::{CGFloat, NSPoint, NSRect, NSSize};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

#[repr(C)]
pub struct Color {
    isa: *const c_void,
    red: CGFloat,
    green: CGFloat,
    blue: CGFloat,
    alpha: CGFloat,
    /// A heap copy of the block passed to `+colorWithName:dynamicProvider:`,
    /// or nil for a plain component colour.
    provider: Id,
    // A dynamic colour must apply its effects after resolving the provider.
    effect: ColorEffect,
}

const EFFECT_NONE: isize = 0;
const EFFECT_PRESSED: isize = 1;
const EFFECT_DEEP_PRESSED: isize = 2;
const EFFECT_DISABLED: isize = 3;
const EFFECT_ROLLOVER: isize = 4;

#[derive(Clone, Copy)]
struct ColorEffect {
    scale: f64,
    offset: f64,
    opacity: f64,
}

impl ColorEffect {
    const IDENTITY: Self = Self {
        scale: 1.0,
        offset: 0.0,
        opacity: 1.0,
    };

    fn then(self, effect: isize) -> Option<Self> {
        // FIXME (ACCURACY): fixed sRGB blends, not AppKit's per-appearance curves.
        const PRESS_SHADE: f64 = 0.15;
        const DEEP_PRESS_SHADE: f64 = 0.30;
        const DISABLED_OPACITY: f64 = 0.5;
        const ROLLOVER_HIGHLIGHT: f64 = 0.10;
        let (scale, offset, opacity) = match effect {
            EFFECT_PRESSED => (1.0 - PRESS_SHADE, 0.0, 1.0),
            EFFECT_DEEP_PRESSED => (1.0 - DEEP_PRESS_SHADE, 0.0, 1.0),
            EFFECT_DISABLED => (1.0, 0.0, DISABLED_OPACITY),
            EFFECT_ROLLOVER => (1.0 - ROLLOVER_HIGHLIGHT, ROLLOVER_HIGHLIGHT, 1.0),
            _ => return None,
        };
        Some(Self {
            scale: self.scale * scale,
            offset: self.offset * scale + offset,
            opacity: self.opacity * opacity,
        })
    }

    fn apply(self, (r, g, b, a): (f64, f64, f64, f64)) -> (f64, f64, f64, f64) {
        let adjust = |c| c * self.scale + self.offset;
        (adjust(r), adjust(g), adjust(b), a * self.opacity)
    }
}

pub const INSTANCE_SIZE: usize = size_of::<Color>();

/// Whether `color` is an instance of this crate's `NSColor`.
unsafe fn is_color(color: Id) -> bool {
    if color.is_null() {
        return false;
    }
    unsafe { objc::object::class_of(color) }.is_some_and(|c| {
        objc::class::lookup(c"NSColor").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    })
}

/// The components of `color`, evaluating any dynamic provider against
/// `appearance` (or the current drawing appearance when none is given).
///
/// `depth` bounds nested dynamic providers so a block that answers with
/// another dynamic colour - or loops back to this one - cannot exhaust the
/// stack.
unsafe fn resolved_components(
    color: Id,
    appearance: Option<Id>,
    depth: u8,
) -> (f64, f64, f64, f64) {
    if !unsafe { is_color(color) } {
        return (0.0, 0.0, 0.0, 1.0);
    }
    // SAFETY: the check above says it is one of this crate's colours.
    let c = unsafe { &*(color as *const Color) };
    if !c.provider.is_null() && depth < 8 {
        let appearance = match appearance {
            Some(appearance) if !appearance.is_null() => appearance,
            _ => crate::appearance::current_appearance(),
        };
        // SAFETY: `provider` is a copied `NSColor *(^)(NSAppearance *)`.
        if let Some(invoke) = unsafe { objc::block::invoke(c.provider) } {
            // SAFETY: a block literal of `NSColor *(^)(NSAppearance *)`; the
            // block itself is the hidden first argument.
            let f: unsafe extern "C" fn(Id, Id) -> Id = unsafe { std::mem::transmute(invoke) };
            let resolved = unsafe { f(c.provider, appearance) };
            if !resolved.is_null() && resolved != color {
                return c
                    .effect
                    .apply(unsafe { resolved_components(resolved, Some(appearance), depth + 1) });
            }
        }
    }
    (c.red, c.green, c.blue, c.alpha)
}

/// The components of `color`, or opaque black for anything that is not one.
///
/// # Safety
///
/// `color` must be null or an object this runtime allocated.
pub unsafe fn components(color: Id) -> (f64, f64, f64, f64) {
    unsafe { resolved_components(color, None, 0) }
}

/// The components of `color`, evaluating any dynamic provider against
/// `appearance` (or the current drawing appearance when nil).
///
/// # Safety
///
/// `color` must be null or an object this runtime allocated, and `appearance`
/// must be null or an `NSAppearance`.
pub unsafe fn components_for_appearance(color: Id, appearance: Id) -> (f64, f64, f64, f64) {
    let appearance = if appearance.is_null() {
        crate::appearance::current_appearance()
    } else {
        appearance
    };
    unsafe { resolved_components(color, Some(appearance), 0) }
}

/// A colour object holding these components, owned by nobody: the caller gets it
/// back autoreleased, as every `+colorWith...` constructor's result is.
fn make(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    objc::arc::autorelease(allocate(red, green, blue, alpha))
}

/// A colour object with a reference this function keeps.
fn allocate(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    let class = objc::class::lookup(c"NSColor").expect("declared before its methods");
    // SAFETY: `Color` is the layout the class was registered with.
    let color = unsafe { corefoundation::base::allocate::<Color>(class) };
    // SAFETY: freshly allocated; every field is written before it is read.
    unsafe {
        (*color).red = red;
        (*color).green = green;
        (*color).blue = blue;
        (*color).alpha = alpha;
        (*color).provider = std::ptr::null_mut();
        (*color).effect = ColorEffect::IDENTITY;
    }
    color as Id
}

/// The object for one named colour, made once and kept for the process.
///
/// **Not autoreleased, and that is the whole point.** `+controlTextColor` on a Mac
/// answers the same object every time and that object lives for ever, so a caller
/// may put one straight into a `static` - which is exactly what a widget toolkit
/// does: Qt's Cocoa theme fills a file-scope table of role colours from these in a
/// module initializer and reads it back whenever it builds a palette. An
/// autoreleased colour there is freed when the pool drains and the table is left
/// holding dangling pointers, which surfaces much later as a message sent to freed
/// memory in code that has nothing to do with colours.
///
/// Interned by name rather than per call for the same reason identity matters
/// elsewhere in this tree: a caller comparing two `+textColor`s expects one object.
fn singleton(name: &str, red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    static COLORS: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());
    let mut colors = COLORS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, object)) = colors.iter().find(|(n, _)| n == name) {
        return *object as Id;
    }
    let color = allocate(red, green, blue, alpha);
    // Retained forever: a named colour a guest can release is one it can make
    // dangle, and these are handed out unowned.
    objc::arc::make_immortal(color);
    colors.push((name.to_string(), color as usize));
    color
}

/// The alphas of the fill tiers, `+systemFillColor` first: the 8-bit values
/// macOS resolves them to, the same in both appearances.
const FILL_ALPHA: [f64; 5] = [
    25.0 / 255.0,
    20.0 / 255.0,
    12.0 / 255.0,
    7.0 / 255.0,
    2.0 / 255.0,
];

/// The named colours, as `(selector, r, g, b, a)`.
///
/// The first group is the device colours, whose values are their names. The
/// second is the semantic ones - `+textColor` and its relatives - whose value
/// depends on the appearance. These are the light values; the semantic roles
/// below resolve against the current drawing appearance when requested.
static NAMED: &[(&str, f64, f64, f64, f64)] = &[
    ("textColor", 0.0, 0.0, 0.0, 1.0),
    ("labelColor", 0.0, 0.0, 0.0, 1.0),
    ("windowBackgroundColor", 0.93, 0.93, 0.93, 1.0),
    ("controlColor", 0.93, 0.93, 0.93, 1.0),
    ("controlTextColor", 0.0, 0.0, 0.0, 1.0),
    ("controlBackgroundColor", 1.0, 1.0, 1.0, 1.0),
    ("textBackgroundColor", 1.0, 1.0, 1.0, 1.0),
    ("selectedTextColor", 0.0, 0.0, 0.0, 1.0),
    ("windowFrameTextColor", 0.0, 0.0, 0.0, 1.0),
    ("windowFrameColor", 0.667, 0.667, 0.667, 1.0),
    ("disabledControlTextColor", 0.53, 0.53, 0.53, 1.0),
    // The selection and header colours a widget toolkit builds a palette out of.
    // Qt asks for all of these while its Cocoa plugin is still loading, and one
    // it cannot get is not a wrong shade - it is an unrecognised selector and a
    // program that stops. The accent-dependent ones are the blue accent's, which
    // is the default and the only one this runtime has: there is no
    // `NSColorAppearance` here to read another from.
    ("headerTextColor", 0.0, 0.0, 0.0, 1.0),
    ("headerColor", 0.93, 0.93, 0.93, 1.0),
    ("selectedControlColor", 0.70, 0.84, 1.0, 1.0),
    ("selectedControlTextColor", 0.0, 0.0, 0.0, 1.0),
    ("selectedTextBackgroundColor", 0.70, 0.84, 1.0, 1.0),
    ("alternateSelectedControlColor", 0.0, 0.39, 0.88, 1.0),
    ("alternateSelectedControlTextColor", 1.0, 1.0, 1.0, 1.0),
    ("selectedContentBackgroundColor", 0.0, 0.39, 0.88, 1.0),
    ("selectedMenuItemTextColor", 1.0, 1.0, 1.0, 1.0),
    // "Unemphasized" is the selection in a view that is not the first responder:
    // grey rather than accented, with the ordinary text colour on top.
    (
        "unemphasizedSelectedContentBackgroundColor",
        0.86,
        0.86,
        0.86,
        1.0,
    ),
    (
        "unemphasizedSelectedTextBackgroundColor",
        0.86,
        0.86,
        0.86,
        1.0,
    ),
    ("unemphasizedSelectedTextColor", 0.0, 0.0, 0.0, 1.0),
    // The focus ring is drawn over what it surrounds, so its alpha is part of
    // the colour rather than something the caller applies.
    ("keyboardFocusIndicatorColor", 0.0, 0.40, 0.96, 0.5),
    ("linkColor", 0.0, 0.41, 0.85, 1.0),
    ("shadowColor", 0.0, 0.0, 0.0, 1.0),
    ("highlightColor", 1.0, 1.0, 1.0, 1.0),
    ("gridColor", 0.90, 0.90, 0.90, 1.0),
    ("controlHighlightColor", 0.84, 0.84, 0.84, 1.0),
    ("secondarySelectedControlColor", 0.83, 0.83, 0.83, 1.0),
    ("scrollBarColor", 0.67, 0.67, 0.67, 1.0),
    // The label tiers and the separator differ from `labelColor` only in alpha,
    // which is how AppKit defines them.
    ("secondaryLabelColor", 0.0, 0.0, 0.0, 0.5),
    ("tertiaryLabelColor", 0.0, 0.0, 0.0, 0.26),
    ("quaternaryLabelColor", 0.0, 0.0, 0.0, 0.1),
    ("systemFillColor", 0.0, 0.0, 0.0, FILL_ALPHA[0]),
    ("secondarySystemFillColor", 0.0, 0.0, 0.0, FILL_ALPHA[1]),
    ("tertiarySystemFillColor", 0.0, 0.0, 0.0, FILL_ALPHA[2]),
    ("quaternarySystemFillColor", 0.0, 0.0, 0.0, FILL_ALPHA[3]),
    ("quinarySystemFillColor", 0.0, 0.0, 0.0, FILL_ALPHA[4]),
    ("placeholderTextColor", 0.0, 0.0, 0.0, 0.25),
    ("separatorColor", 0.0, 0.0, 0.0, 0.1),
    ("underPageBackgroundColor", 0.60, 0.60, 0.60, 1.0),
    ("alternatingContentBackgroundColor", 0.96, 0.96, 0.96, 1.0),
    // The `systemX` palette, whose values are Apple's published sRGB ones. A
    // program picks one to draw with rather than asking the appearance about it.
    ("systemRedColor", 1.0, 0.23, 0.19, 1.0),
    ("systemGreenColor", 0.16, 0.80, 0.25, 1.0),
    ("systemBlueColor", 0.0, 0.48, 1.0, 1.0),
    ("systemOrangeColor", 1.0, 0.58, 0.0, 1.0),
    ("systemYellowColor", 1.0, 0.80, 0.0, 1.0),
    ("systemPinkColor", 1.0, 0.18, 0.33, 1.0),
    ("systemPurpleColor", 0.69, 0.32, 0.87, 1.0),
    ("systemTealColor", 0.35, 0.78, 0.98, 1.0),
    ("systemIndigoColor", 0.35, 0.34, 0.84, 1.0),
    ("systemBrownColor", 0.64, 0.52, 0.37, 1.0),
    ("systemGrayColor", 0.56, 0.56, 0.58, 1.0),
    ("controlAccentColor", 0.0, 0.48, 1.0, 1.0),
    ("blackColor", 0.0, 0.0, 0.0, 1.0),
    ("whiteColor", 1.0, 1.0, 1.0, 1.0),
    ("clearColor", 0.0, 0.0, 0.0, 0.0),
    ("redColor", 1.0, 0.0, 0.0, 1.0),
    ("greenColor", 0.0, 1.0, 0.0, 1.0),
    ("blueColor", 0.0, 0.0, 1.0, 1.0),
    ("yellowColor", 1.0, 1.0, 0.0, 1.0),
    ("cyanColor", 0.0, 1.0, 1.0, 1.0),
    ("magentaColor", 1.0, 0.0, 1.0, 1.0),
    ("grayColor", 0.5, 0.5, 0.5, 1.0),
    ("lightGrayColor", 2.0 / 3.0, 2.0 / 3.0, 2.0 / 3.0, 1.0),
    ("darkGrayColor", 1.0 / 3.0, 1.0 / 3.0, 1.0 / 3.0, 1.0),
];

/// One `+namedColor`, resolved by the selector it was sent.
///
/// A single implementation for the whole table rather than twelve: the selector
/// is an argument of every method, so the name it was reached by is the lookup
/// key, and twelve near-identical functions would be twelve places to get a
/// component wrong.
unsafe extern "C" fn named(_class: Id, sel: Sel) -> Id {
    // SAFETY: a registered selector is a NUL-terminated interned name.
    let name = unsafe { std::ffi::CStr::from_ptr(sel) };
    let name = name.to_string_lossy();
    let dark = dark_variant(&name).is_some() && crate::appearance::is_dark();
    let key = match dark {
        true => format!("{name}:dark"),
        false => name.to_string(),
    };
    match components_in(&name, dark) {
        Some((r, g, b, a)) => singleton(&key, r, g, b, a),
        // Unreachable through dispatch - the selector was installed from this
        // very table - and named rather than silent in case it stops being.
        None => objc::fail!("+[NSColor {name}]: not one of this runtime's named colours"),
    }
}

/// The straight RGBA a semantic colour has in the dark appearance, or `None`
/// for one that looks the same in both.
fn dark_variant(name: &str) -> Option<(f64, f64, f64, f64)> {
    match name {
        // The blue accent's, as the light values are.
        "selectedTextBackgroundColor" | "selectedControlColor" => Some((0.25, 0.39, 0.55, 1.0)),
        "selectedContentBackgroundColor" | "alternateSelectedControlColor" => {
            Some((0.0, 0.35, 0.82, 1.0))
        }
        "keyboardFocusIndicatorColor" => Some((0.10, 0.66, 1.0, 0.5)),
        "linkColor" => Some((0.25, 0.61, 1.0, 1.0)),
        _ => dark_gray(name).map(|(gray, alpha)| (gray, gray, gray, alpha)),
    }
}

/// The gray and alpha of a dark variant that has no hue.
fn dark_gray(name: &str) -> Option<(f64, f64)> {
    match name {
        "textColor"
        | "labelColor"
        | "controlTextColor"
        | "selectedTextColor"
        | "windowFrameTextColor"
        | "headerTextColor"
        | "selectedControlTextColor"
        | "unemphasizedSelectedTextColor" => Some((1.0, 1.0)),
        "secondaryLabelColor" => Some((1.0, 0.5)),
        "tertiaryLabelColor" => Some((1.0, 0.26)),
        "quaternaryLabelColor" => Some((1.0, 0.1)),
        "systemFillColor" => Some((1.0, FILL_ALPHA[0])),
        "secondarySystemFillColor" => Some((1.0, FILL_ALPHA[1])),
        "tertiarySystemFillColor" => Some((1.0, FILL_ALPHA[2])),
        "quaternarySystemFillColor" => Some((1.0, FILL_ALPHA[3])),
        "quinarySystemFillColor" => Some((1.0, FILL_ALPHA[4])),
        "placeholderTextColor" => Some((1.0, 0.25)),
        "separatorColor" => Some((1.0, 0.1)),
        "windowBackgroundColor" | "controlColor" | "headerColor" => Some((0.18, 1.0)),
        "controlBackgroundColor" | "textBackgroundColor" => Some((0.12, 1.0)),
        "unemphasizedSelectedContentBackgroundColor"
        | "unemphasizedSelectedTextBackgroundColor" => Some((0.30, 1.0)),
        "gridColor" => Some((0.30, 1.0)),
        "underPageBackgroundColor" => Some((0.10, 1.0)),
        "alternatingContentBackgroundColor" => Some((0.16, 1.0)),
        _ => None,
    }
}

/// The straight RGBA of the named system colour `name` in the current
/// appearance, without making a colour object.
pub(crate) fn named_components(name: &str) -> Option<(f64, f64, f64, f64)> {
    components_in(name, crate::appearance::is_dark())
}

fn components_in(name: &str, dark: bool) -> Option<(f64, f64, f64, f64)> {
    if let Some(components) = dark_variant(name).filter(|_| dark) {
        return Some(components);
    }
    NAMED
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|(_, r, g, b, a)| (*r, *g, *b, *a))
}

/// An autoreleased colour of these components, for a decoder.
pub(crate) fn rgba(red: f64, green: f64, blue: f64, alpha: f64) -> Id {
    make(red, green, blue, alpha)
}

/// The named system colour `name`, such as `labelColor`, or `None` for one this
/// runtime does not define.
pub(crate) fn named_color(name: &str) -> Option<Id> {
    NAMED
        .iter()
        .find(|(n, ..)| *n == name)
        .map(|_| unsafe { named(std::ptr::null_mut(), objc::sel::get(name)) })
}

/// `+colorNamed:bundle:`: the colour asset of that name in the bundle's asset
/// catalog, the main bundle's for nil, or nil for a name it does not have.
///
/// Resolved for the current appearance when asked, where Apple's answer is a
/// dynamic colour that resolves when drawn.
// FIXME (ACCURACY): a colour asset with a dark variant does not follow an
// appearance change made after it was looked up.
unsafe extern "C" fn color_named_bundle(_class: Id, _sel: Sel, name: Id, bundle: Id) -> Id {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an `NSString`.
    let name = String::from_utf8_lossy(&unsafe { foundation::string::bytes(name) }).into_owned();
    // SAFETY: nil or the `NSBundle` the selector takes.
    let Some(layout) = (unsafe { foundation::bundle::layout_of(bundle) }) else {
        return std::ptr::null_mut();
    };
    let Some(catalog) = crate::catalog::of_bundle(&layout.root) else {
        return std::ptr::null_mut();
    };
    match catalog.color(&name, crate::appearance::is_dark()) {
        Some([r, g, b, a]) => make(r, g, b, a),
        None => std::ptr::null_mut(),
    }
}

/// `+colorWithCatalogName:colorName:`: a system colour by name, or nil for a
/// catalog other than the system's or a colour it does not have.
unsafe extern "C" fn color_with_catalog_name(_class: Id, _sel: Sel, catalog: Id, name: Id) -> Id {
    const SYSTEM: &[u8] = b"System";
    // SAFETY: NSStrings or nil.
    let (catalog, name) = unsafe {
        (
            foundation::string::bytes(catalog),
            foundation::string::bytes(name),
        )
    };
    if catalog != SYSTEM {
        return std::ptr::null_mut();
    }
    named_color(&String::from_utf8_lossy(&name)).unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn color_named(class: Id, sel: Sel, name: Id) -> Id {
    // SAFETY: the same receiver and name, and nil for the main bundle.
    unsafe { color_named_bundle(class, sel, name, std::ptr::null_mut()) }
}

/// `+[NSColor colorWithName:dynamicProvider:]`
///
/// A colour that keeps a heap copy of `provider` and evaluates it whenever its
/// components are read, passing the current drawing appearance. A nil provider
/// answers nil; a nil name is accepted because the colour resolves from the
/// provider rather than from any catalog entry.
unsafe extern "C" fn color_with_name_dynamic_provider(
    _class: Id,
    _sel: Sel,
    _name: Id,
    provider: Id,
) -> Id {
    if provider.is_null() {
        return std::ptr::null_mut();
    }
    let color = allocate(0.0, 0.0, 0.0, 1.0);
    // SAFETY: freshly allocated; the block is copied to the heap so it
    // outlives a stack literal the caller may pass and is released in dealloc.
    unsafe {
        (*(color as *mut Color)).provider = objc::block::copy(provider);
    }
    objc::arc::autorelease(color)
}

/// `-copy` and `-copyWithZone:`: a colour is immutable, so its copy is itself
/// retained, as `+[NSColor copy]` is on a Mac.
unsafe extern "C" fn copy_color(receiver: Id, _sel: Sel) -> Id {
    objc::arc::retain(receiver)
}

unsafe extern "C" fn copy_color_in_zone(receiver: Id, _sel: Sel, _zone: *const c_void) -> Id {
    objc::arc::retain(receiver)
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: a colour of this crate's.
    let color = unsafe { &mut *(receiver as *mut Color) };
    if !color.provider.is_null() {
        let provider = std::mem::replace(&mut color.provider, std::ptr::null_mut());
        objc::block::release(provider);
    }
    objc::arc::finalize(receiver);
}

/// `-[NSColor resolvedColorWithAppearance:]`
///
/// Resolves a dynamic colour's provider against `appearance` (or the current
/// drawing appearance when nil) and answers an ordinary component colour. A
/// static colour is returned as itself.
unsafe extern "C" fn resolved_color_with_appearance(receiver: Id, _sel: Sel, appearance: Id) -> Id {
    if !unsafe { is_color(receiver) } {
        return receiver;
    }
    // SAFETY: a colour of this crate's.
    if unsafe { (*(receiver as *const Color)).provider }.is_null() {
        return receiver;
    }
    // SAFETY: the receiver is a dynamic colour of this crate's.
    let (red, green, blue, alpha) = unsafe { components_for_appearance(receiver, appearance) };
    make(red, green, blue, alpha)
}

/// `-[NSColor colorWithSystemEffect:]`
unsafe extern "C" fn color_with_system_effect(receiver: Id, _sel: Sel, effect: isize) -> Id {
    if effect == EFFECT_NONE {
        return receiver;
    }
    if !unsafe { is_color(receiver) } {
        return std::ptr::null_mut();
    }
    // SAFETY: the receiver has this crate's NSColor layout.
    let base = unsafe { &*receiver.cast::<Color>() };
    let Some(effect) = base.effect.then(effect) else {
        return std::ptr::null_mut();
    };
    if base.provider.is_null() {
        let (r, g, b, a) = effect.apply((base.red, base.green, base.blue, base.alpha));
        return make(r, g, b, a);
    }
    let result = allocate(base.red, base.green, base.blue, base.alpha);
    // SAFETY: the new colour owns an independent reference to the block.
    unsafe {
        (*result.cast::<Color>()).provider = objc::block::copy(base.provider);
        (*result.cast::<Color>()).effect = effect;
    }
    objc::arc::autorelease(result)
}

/// `+currentControlTint`: `NSBlueControlTint`, the default appearance's, which
/// the selection and accent colours above are.
unsafe extern "C" fn current_control_tint(_class: Id, _sel: Sel) -> usize {
    1
}

unsafe extern "C" fn alternating_row_colors(_class: Id, _sel: Sel) -> Id {
    static COLORS: std::sync::Mutex<[usize; 2]> = std::sync::Mutex::new([0; 2]);
    let dark = crate::appearance::is_dark() as usize;
    let mut colors = COLORS.lock().unwrap_or_else(|e| e.into_inner());
    let kept = &mut colors[dark];
    if *kept != 0 {
        return *kept as Id;
    }
    let even = named_color("controlBackgroundColor").expect("a named color");
    let odd = named_color("alternatingContentBackgroundColor").expect("a named color");
    let array = corefoundation::collections::new_array(
        &[
            even as corefoundation::base::CFTypeRef,
            odd as corefoundation::base::CFTypeRef,
        ],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    *kept = array as usize;
    array as Id
}

/// `-highlightWithLevel:`
unsafe extern "C" fn highlight_with_level(receiver: Id, _sel: Sel, level: CGFloat) -> Id {
    // SAFETY: a colour of this crate's.
    let (r, g, b, a) = unsafe { components(receiver) };
    let t = if level.is_nan() {
        0.0
    } else {
        level.clamp(0.0, 1.0)
    };
    let mix = |c: f64| c + (1.0 - c) * t;
    make(mix(r), mix(g), mix(b), a)
}

unsafe extern "C" fn blended_color(receiver: Id, _sel: Sel, fraction: CGFloat, other: Id) -> Id {
    // SAFETY: both arguments are colors.
    let ((r, g, b, a), (rr, gg, bb, aa)) = unsafe { (components(receiver), components(other)) };
    let blend = |x: f64, y: f64| x + (y - x) * fraction.clamp(0.0, 1.0);
    make(blend(r, rr), blend(g, gg), blend(b, bb), blend(a, aa))
}

/// `-colorWithAlphaComponent:`: the receiver's colour with its alpha replaced,
/// clamped to 0...1 as AppKit clamps it.
unsafe extern "C" fn color_with_alpha_component(receiver: Id, _sel: Sel, alpha: CGFloat) -> Id {
    // SAFETY: a colour of this crate's.
    let (r, g, b, _) = unsafe { components(receiver) };
    make(r, g, b, alpha.clamp(0.0, 1.0))
}

/// `+colorWithCGColor:`: the same components, as RGBA.
unsafe extern "C" fn color_with_cg_color(_class: Id, _sel: Sel, color: *const c_void) -> Id {
    let Some([red, green, blue, alpha]) = crate::cgcontext::color_rgba(color as _) else {
        return std::ptr::null_mut();
    };
    make(red, green, blue, alpha)
}

unsafe extern "C" fn color_with_rgba(
    _class: Id,
    _sel: Sel,
    red: CGFloat,
    green: CGFloat,
    blue: CGFloat,
    alpha: CGFloat,
) -> Id {
    make(red, green, blue, alpha)
}

unsafe extern "C" fn color_with_white(_class: Id, _sel: Sel, white: CGFloat, alpha: CGFloat) -> Id {
    make(white, white, white, alpha)
}

unsafe extern "C" fn component(receiver: Id, sel: Sel) -> CGFloat {
    // SAFETY: a colour of this crate's, or anything else reads as opaque black.
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    // SAFETY: a registered selector is a NUL-terminated interned name.
    match unsafe { std::ffi::CStr::from_ptr(sel) }.to_bytes() {
        b"redComponent" => red,
        b"greenComponent" => green,
        b"blueComponent" => blue,
        _ => alpha,
    }
}

/// `NSColorTypeComponentBased`.
const NS_COLOR_TYPE_COMPONENT_BASED: isize = 0;

/// `-type`: component-based, which every colour here is - see
/// [`color_space_name`] and [`name_component`].
unsafe extern "C" fn color_type(_receiver: Id, _sel: Sel) -> isize {
    NS_COLOR_TYPE_COMPONENT_BASED
}

/// `-colorUsingType:`: the receiver for a component-based colour, which every
/// colour here is, and nil for a catalog or pattern colour, which it cannot be
/// made into.
unsafe extern "C" fn color_using_type(receiver: Id, _sel: Sel, kind: isize) -> Id {
    match kind == NS_COLOR_TYPE_COMPONENT_BASED {
        true => receiver,
        false => std::ptr::null_mut(),
    }
}

/// `-colorSpaceName`, the deprecated name of the space a colour is in.
///
/// Calibrated RGB, which is what every colour here is: four components in the
/// space the module note describes. A caller compares the result against
/// `NSDeviceCMYKColorSpace` before reaching for the CMYK accessors, and this sends
/// it down the RGB branch - which is the one that can be answered.
unsafe extern "C" fn color_space_name(_receiver: Id, _sel: Sel) -> Id {
    // The same interned object the `_NSCalibratedRGBColorSpace` global holds, so a
    // caller comparing the two with `==` - which is what a space-name check is
    // written as - finds them identical as well as equal.
    foundation::notification::name_object("NSCalibratedRGBColorSpace") as Id
}

/// `-colorUsingColorSpaceName:`
///
/// The receiver when the space asked for is an RGB one, and nil otherwise.
///
/// This is not the `self`-returning conversion the module note refuses. The note's
/// objection is to a conversion that silently did not happen; a colour here *is*
/// calibrated RGB, so answering it to a caller that asked for RGB is the
/// conversion, complete. A caller that asked for CMYK or grey gets nil, which is
/// the documented answer for a colour that cannot be converted and the branch it
/// already has - rather than four RGB components relabelled as something else.
///
/// # Safety
///
/// `name` is an `NSString` or nil.
unsafe extern "C" fn color_using_color_space_name(receiver: Id, _sel: Sel, name: Id) -> Id {
    let name = unsafe { foundation::string::bytes(name) };
    // A null or empty name means "the most appropriate space", which is this one.
    if name.is_empty() {
        return receiver;
    }
    const RGB: [&str; 4] = [
        "NSCalibratedRGBColorSpace",
        "NSDeviceRGBColorSpace",
        "NSCustomColorSpace",
        "kCGColorSpaceSRGB",
    ];
    match RGB.iter().any(|space| space.as_bytes() == name.as_slice()) {
        true => receiver,
        false => std::ptr::null_mut(),
    }
}

/// `-colorUsingColorSpace:`
///
/// The receiver. There is one colour space in this runtime and every colour is
/// already in it - see the module note - and the `NSColorSpace` a caller would pass
/// to ask for another is a class this tree does not have, so the argument is
/// always the space the receiver is in or nil.
unsafe extern "C" fn color_using_color_space(receiver: Id, _sel: Sel, _space: Id) -> Id {
    receiver
}

/// `-catalogNameComponent` and `-colorNameComponent`.
///
/// Nil, because a colour here is not a catalog colour: it is four components, and
/// `+controlTextColor` resolved them when it was sent rather than handing back a
/// named reference into a catalog that is resolved later.
///
/// The distinction is one a caller acts on. Qt asks whether the catalog is
/// `System`, and renders a colour that says yes into a pattern image instead of
/// reading its components - so claiming a catalog would send it down a drawing
/// path to represent a colour that is already a plain one.
unsafe extern "C" fn name_component(_receiver: Id, _sel: Sel) -> Id {
    std::ptr::null_mut()
}

/// `-numberOfComponents`, which is four: red, green, blue and alpha.
unsafe extern "C" fn number_of_components(_receiver: Id, _sel: Sel) -> isize {
    4
}

/// `-getComponents:`: as many values as [`number_of_components`] says, in the
/// order of the receiver's space - red, green, blue, alpha.
///
/// # Safety
///
/// `out` is null or has room for four `CGFloat`s.
unsafe extern "C" fn get_component_array(receiver: Id, _sel: Sel, out: *mut CGFloat) {
    if out.is_null() {
        return;
    }
    // SAFETY: a colour of this crate's, or anything else reads as opaque black.
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    // SAFETY: the caller states there is room for every component.
    unsafe {
        std::ptr::copy_nonoverlapping([red, green, blue, alpha].as_ptr(), out, 4);
    }
}

/// `-whiteComponent`, the brightness of a grey colour.
///
/// The Rec. 601 luma of the three components, which is what AppKit answers for a
/// colour that is not already grey - and for one that is, the three are equal and
/// any weighting gives the same number back.
unsafe extern "C" fn white_component(receiver: Id, _sel: Sel) -> CGFloat {
    // SAFETY: a colour of this crate's.
    let (red, green, blue, _) = unsafe { components(receiver) };
    0.299 * red + 0.587 * green + 0.114 * blue
}

/// `-getWhite:alpha:`
///
/// # Safety
///
/// Each out-parameter is null or writable for one `CGFloat`.
unsafe extern "C" fn get_white(receiver: Id, _sel: Sel, white: *mut CGFloat, alpha: *mut CGFloat) {
    // SAFETY: a colour of this crate's.
    let (red, green, blue, a) = unsafe { components(receiver) };
    let w = 0.299 * red + 0.587 * green + 0.114 * blue;
    // SAFETY: the caller states each is null or writable.
    unsafe {
        if !white.is_null() {
            *white = w;
        }
        if !alpha.is_null() {
            *alpha = a;
        }
    }
}

unsafe extern "C" fn get_components(
    receiver: Id,
    _sel: Sel,
    red: *mut CGFloat,
    green: *mut CGFloat,
    blue: *mut CGFloat,
    alpha: *mut CGFloat,
) {
    // SAFETY: a colour of this crate's.
    let (r, g, b, a) = unsafe { components(receiver) };
    // SAFETY: four out-parameters, each null or writable, as the method's
    // contract says.
    unsafe {
        for (slot, value) in [(red, r), (green, g), (blue, b), (alpha, a)] {
            if !slot.is_null() {
                *slot = value;
            }
        }
    }
}

/// `-CGColor`: the same components as a `CGColorRef`, autoreleased, which is
/// as long as a caller that does not retain it may keep it.
unsafe extern "C" fn cg_color(receiver: Id, _sel: Sel) -> *const c_void {
    // SAFETY: a colour of this crate's.
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    // SAFETY: a fresh colour this call owns.
    unsafe {
        let color = crate::cgcontext::CGColorCreateGenericRGB(red, green, blue, alpha);
        corefoundation::api::CFAutorelease(color)
    }
}

// FIXME (ACCURACY): WRONG?
thread_local! {
    static FILL: Cell<[f64; 4]> = const { Cell::new([0.0, 0.0, 0.0, 1.0]) };
    static STROKE: Cell<[f64; 4]> = const { Cell::new([0.0, 0.0, 0.0, 1.0]) };
}

/// The current fill and stroke colours, as straight RGBA.
pub(crate) fn current() -> ([f64; 4], [f64; 4]) {
    (FILL.with(Cell::get), STROKE.with(Cell::get))
}

/// Put back colours [`current`] answered, as restoring a graphics state does.
pub(crate) fn restore(fill: [f64; 4], stroke: [f64; 4]) {
    FILL.with(|cell| cell.set(fill));
    STROKE.with(|cell| cell.set(stroke));
}

unsafe extern "C" fn set_fill(receiver: Id, _sel: Sel) {
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    FILL.with(|fill| fill.set([red, green, blue, alpha]));
}

unsafe extern "C" fn set_stroke(receiver: Id, _sel: Sel) {
    let (red, green, blue, alpha) = unsafe { components(receiver) };
    STROKE.with(|stroke| stroke.set([red, green, blue, alpha]));
}

unsafe extern "C" fn set_both(receiver: Id, sel: Sel) {
    unsafe {
        set_fill(receiver, sel);
        set_stroke(receiver, sel);
    }
}

#[allow(non_snake_case)]
pub extern "C" fn NSRectFill(rect: NSRect) {
    if crate::bezier::fill_rect_through_state(rect, FILL.with(Cell::get)) {
        return;
    }
    let [red, green, blue, alpha] = FILL.with(Cell::get);
    let channel = |value: f64| (value.clamp(0.0, 1.0) * alpha.clamp(0.0, 1.0) * 255.0) as u8;
    let pixel = [
        channel(blue),
        channel(green),
        channel(red),
        (alpha.clamp(0.0, 1.0) * 255.0) as u8,
    ];
    crate::backing::draw_image(
        &pixel,
        1,
        1,
        NSSize {
            width: 1.0,
            height: 1.0,
        },
        rect,
        NSRect {
            origin: NSPoint { x: 0.0, y: 0.0 },
            size: NSSize {
                width: 1.0,
                height: 1.0,
            },
        },
        1,
        1.0,
        true,
    );
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSColor").expect("declared before its methods");
    let meta = class.metaclass();
    for (name, ..) in NAMED {
        meta.replace_method(objc::sel::get(name), named as *const c_void, c"@16@0:8");
    }
    class_methods!(class, {
        "currentControlTint" => current_control_tint, c"Q16@0:8";
        "colorWithCatalogName:colorName:" => color_with_catalog_name, c"@32@0:8@16@24";
        "colorNamed:" => color_named, c"@24@0:8@16";
        "colorNamed:bundle:" => color_named_bundle, c"@32@0:8@16@24";
        "colorWithName:dynamicProvider:" => color_with_name_dynamic_provider, c"@32@0:8@16@?24";
        "controlAlternatingRowBackgroundColors" => alternating_row_colors, c"@16@0:8";
        "alternatingContentBackgroundColors" => alternating_row_colors, c"@16@0:8";
        "colorWithCalibratedRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithDeviceRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithSRGBRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithRed:green:blue:alpha:" => color_with_rgba, c"@48@0:8d16d24d32d40";
        "colorWithCGColor:" => color_with_cg_color, c"@24@0:8^{CGColor=}16";
        "colorWithCalibratedWhite:alpha:" => color_with_white, c"@32@0:8d16d24";
        "colorWithDeviceWhite:alpha:" => color_with_white, c"@32@0:8d16d24";
        "colorWithWhite:alpha:" => color_with_white, c"@32@0:8d16d24";
    });
    methods!(class, {
        "highlightWithLevel:" => highlight_with_level, c"@24@0:8d16";
        "blendedColorWithFraction:ofColor:" => blended_color, c"@32@0:8d16@24";
        "colorWithAlphaComponent:" => color_with_alpha_component, c"@24@0:8d16";
        "colorWithSystemEffect:" => color_with_system_effect, c"@24@0:8q16";
        "resolvedColorWithAppearance:" => resolved_color_with_appearance, c"@24@0:8@16";
        "setFill" => set_fill, c"v16@0:8";
        "setStroke" => set_stroke, c"v16@0:8";
        "set" => set_both, c"v16@0:8";
        "CGColor" => cg_color, c"^{CGColor=}16@0:8";
        "redComponent" => component, c"d16@0:8";
        "greenComponent" => component, c"d16@0:8";
        "blueComponent" => component, c"d16@0:8";
        "alphaComponent" => component, c"d16@0:8";
        "getRed:green:blue:alpha:" => get_components, c"v48@0:8^d16^d24^d32^d40";
        "whiteComponent" => white_component, c"d16@0:8";
        "getWhite:alpha:" => get_white, c"v32@0:8^d16^d24";
        "numberOfComponents" => number_of_components, c"q16@0:8";
        "getComponents:" => get_component_array, c"v24@0:8^d16";
        "colorSpaceName" => color_space_name, c"@16@0:8";
        "type" => color_type, c"q16@0:8";
        "colorUsingType:" => color_using_type, c"@24@0:8q16";
        "colorUsingColorSpaceName:" => color_using_color_space_name, c"@24@0:8@16";
        "colorUsingColorSpaceName:device:" => color_using_color_space_name, c"@32@0:8@16@24";
        "colorUsingColorSpace:" => color_using_color_space, c"@24@0:8@16";
        "catalogNameComponent" => name_component, c"@16@0:8";
        "colorNameComponent" => name_component, c"@16@0:8";
        "localizedCatalogNameComponent" => name_component, c"@16@0:8";
        "localizedColorNameComponent" => name_component, c"@16@0:8";
        "dealloc" => dealloc, c"v16@0:8";
        "copy" => copy_color, c"@16@0:8";
        "copyWithZone:" => copy_color_in_zone, c"@24@0:8^v16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every named colour answers, and answers with its own components - which
    /// is the claim one shared implementation has to earn.
    #[test]
    fn each_named_colour_is_its_own() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id;
        for (name, r, g, b, a) in NAMED {
            // SAFETY: `+namedColor` is `id (Class, SEL)`.
            let color = unsafe { named(class, objc::sel::get(name)) };
            assert!(!color.is_null(), "{name}");
            // SAFETY: a colour this crate just made.
            assert_eq!(unsafe { components(color) }, (*r, *g, *b, *a), "{name}");
        }
    }

    /// A named colour is the *same object* every time and is not autoreleased.
    ///
    /// The case this protects: a caller that puts one in a `static` during a module
    /// initializer and reads it back after the pool has drained. An autoreleased
    /// colour there is freed, and the read is a message to freed memory.
    #[test]
    fn a_named_colour_is_one_kept_object() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id;
        let sel = objc::sel::get("controlTextColor");
        // SAFETY: `+namedColor` is `id (Class, SEL)`.
        let (first, second) = unsafe { (named(class, sel), named(class, sel)) };
        assert_eq!(first, second, "a named colour is a singleton");
        // Drain a pool around a read: an autoreleased colour would not survive it.
        let pool = objc::arc::pool_push();
        // SAFETY: the colour just obtained.
        let before = unsafe { components(first) };
        objc::arc::pool_pop(pool);
        // SAFETY: still live, because nothing autoreleased it.
        assert_eq!(unsafe { components(first) }, before);
        assert_eq!(before, (0.0, 0.0, 0.0, 1.0));
    }

    #[test]
    fn color_with_alpha_component_replaces_only_alpha() {
        crate::bootstrap();
        let color = make(0.25, 0.5, 0.75, 1.0);
        // SAFETY: `-colorWithAlphaComponent:` is `id (id, SEL, CGFloat)`.
        let (half, over) = unsafe {
            let sel = objc::sel::get("colorWithAlphaComponent:");
            (
                color_with_alpha_component(color, sel, 0.5),
                color_with_alpha_component(color, sel, 2.0),
            )
        };
        // SAFETY: colours this crate just made.
        unsafe {
            assert_eq!(components(half), (0.25, 0.5, 0.75, 0.5));
            assert_eq!(components(over), (0.25, 0.5, 0.75, 1.0));
            assert_eq!(components(color), (0.25, 0.5, 0.75, 1.0));
        }
    }

    /// `+alternatingContentBackgroundColors` is the same kept pair as the older
    /// `+controlAlternatingRowBackgroundColors`, so a caller using either gets
    /// matching row shades.
    #[test]
    fn alternating_content_colours_match_the_row_colours() {
        crate::bootstrap();
        let class = objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id;
        // SAFETY: both are `id (Class, SEL)` messages to a class this crate
        // installed.
        let (old, new) = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            (
                f(
                    class,
                    objc::sel::get("controlAlternatingRowBackgroundColors"),
                ),
                f(class, objc::sel::get("alternatingContentBackgroundColors")),
            )
        };
        assert!(!new.is_null());
        assert_eq!(old, new);
    }

    /// A highlight moves each component toward white by the level and keeps alpha.
    #[test]
    fn highlight_with_level_blends_toward_white() {
        crate::bootstrap();
        let color = make(0.2, 0.4, 0.0, 0.5);
        // SAFETY: `-highlightWithLevel:` is `id (id, SEL, double)`.
        let f: unsafe extern "C" fn(Id, Sel, f64) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let sel = objc::sel::get("highlightWithLevel:");
        // SAFETY: colours this crate just made.
        let (r, g, b, a) = unsafe { components(f(color, sel, 0.5)) };
        assert!((r - 0.6).abs() < 1e-9 && (g - 0.7).abs() < 1e-9 && (b - 0.5).abs() < 1e-9);
        assert_eq!(a, 0.5);
        // SAFETY: as above.
        assert_eq!(
            unsafe { components(f(color, sel, 7.0)) },
            (1.0, 1.0, 1.0, 0.5)
        );
        // SAFETY: as above.
        assert_eq!(
            unsafe { components(f(color, sel, 0.0)) },
            (0.2, 0.4, 0.0, 0.5)
        );
    }

    /// And something that is not a colour reads as opaque black rather than as
    /// whatever its second word happens to be.
    #[test]
    fn a_non_colour_reads_as_black() {
        crate::bootstrap();
        let string = foundation::string::from_str("not a colour");
        // SAFETY: a live object.
        assert_eq!(unsafe { components(string) }, (0.0, 0.0, 0.0, 1.0));
        // SAFETY: null is allowed.
        assert_eq!(
            unsafe { components(std::ptr::null_mut()) },
            (0.0, 0.0, 0.0, 1.0)
        );
    }

    #[repr(C)]
    struct GlobalBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: *const c_void,
        descriptor: *const [u64; 2],
    }

    /// `Block_descriptor_1`: reserved, then the block's size.
    static GLOBAL_BLOCK_DESCRIPTOR: [u64; 2] = [0, size_of::<GlobalBlock>() as u64];

    impl GlobalBlock {
        fn new(imp: *const c_void) -> Box<Self> {
            let isa = objc::class::lookup(c"__NSGlobalBlock__")
                .map(|class| objc::class::ptr(class) as *const c_void)
                .expect("registered by `objc::block`");
            Box::new(Self {
                isa,
                // BLOCK_IS_GLOBAL.
                flags: 1 << 28,
                reserved: 0,
                invoke: imp,
                descriptor: &GLOBAL_BLOCK_DESCRIPTOR,
            })
        }

        fn id(&self) -> Id {
            self as *const Self as Id
        }
    }

    /// The dynamic provider the tests use: dark answers black, anything else
    /// white, and a null appearance returns nil.
    unsafe extern "C" fn provider_selecting_by_appearance(_block: Id, appearance: Id) -> Id {
        if appearance.is_null() {
            return std::ptr::null_mut();
        }
        let name = unsafe { crate::appearance::name(appearance, objc::sel::get("name")) };
        let name = unsafe { foundation::string::bytes(name) };
        if String::from_utf8_lossy(&name).contains("Dark") {
            named_color("blackColor").expect("a named colour")
        } else {
            named_color("whiteColor").expect("a named colour")
        }
    }

    fn color_class() -> Id {
        objc::class::ptr(objc::class::lookup(c"NSColor").expect("NSColor")) as Id
    }

    /// `+[NSColor colorWithName:dynamicProvider:]` resolves its block against
    /// the current appearance on every component query, including switching
    /// appearance after the colour was made.
    #[test]
    fn dynamic_provider_resolves_against_the_current_appearance() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let block = GlobalBlock::new(provider_selecting_by_appearance as *const c_void);
        let name = foundation::string::from_str("RosemaryDynamicColor");
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let pool = objc::arc::pool_push();
        let color = unsafe {
            f(
                color_class(),
                objc::sel::get("colorWithName:dynamicProvider:"),
                name,
                block.id(),
            )
        };
        assert!(!color.is_null());
        // SAFETY: a colour this crate just made.
        assert_eq!(unsafe { components(color) }, (1.0, 1.0, 1.0, 1.0));

        crate::appearance::use_dark_aqua_on_this_thread();
        // SAFETY: the same colour object, now in Dark Aqua.
        assert_eq!(unsafe { components(color) }, (0.0, 0.0, 0.0, 1.0));

        // Every query path resolves the provider, not just `components`.
        let red: unsafe extern "C" fn(Id, Sel) -> f64 =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        assert_eq!(unsafe { red(color, objc::sel::get("redComponent")) }, 0.0);
        let get: unsafe extern "C" fn(Id, Sel, *mut f64, *mut f64, *mut f64, *mut f64) =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let (mut r, mut g, mut b, mut a) = (9.0, 9.0, 9.0, 9.0);
        unsafe {
            get(
                color,
                objc::sel::get("getRed:green:blue:alpha:"),
                &mut r,
                &mut g,
                &mut b,
                &mut a,
            );
        }
        assert_eq!((r, g, b, a), (0.0, 0.0, 0.0, 1.0));
        let cg: unsafe extern "C" fn(Id, Sel) -> *const c_void =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let cg = unsafe { cg(color, objc::sel::get("CGColor")) };
        assert!(!cg.is_null());
        // SAFETY: a CGColor this runtime just made, with four components.
        let comps = unsafe { crate::cgcontext::CGColorGetComponents(cg as _) };
        assert!(!comps.is_null());
        // SAFETY: as above.
        let [cr, cg_, cb, ca] = unsafe { *(comps as *const [f64; 4]) };
        assert_eq!((cr, cg_, cb, ca), (0.0, 0.0, 0.0, 1.0));

        // Explicit resolution against Aqua while Dark Aqua is current.
        let resolved: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let resolved = unsafe {
            resolved(
                color,
                objc::sel::get("resolvedColorWithAppearance:"),
                crate::appearance::aqua(),
            )
        };
        assert!(!resolved.is_null());
        // SAFETY: a colour this crate just made.
        assert_eq!(unsafe { components(resolved) }, (1.0, 1.0, 1.0, 1.0));

        let effect: unsafe extern "C" fn(Id, Sel, isize) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let disabled = unsafe {
            effect(
                color,
                objc::sel::get("colorWithSystemEffect:"),
                EFFECT_DISABLED,
            )
        };
        assert_eq!(unsafe { components(disabled) }, (0.0, 0.0, 0.0, 0.5));
        crate::appearance::use_aqua_on_this_thread();
        assert_eq!(unsafe { components(disabled) }, (1.0, 1.0, 1.0, 0.5));
        assert_eq!(unsafe { components(color) }, (1.0, 1.0, 1.0, 1.0));
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn system_effects_adjust_components_without_mutating_the_original() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let original = make(0.25, 0.5, 0.75, 0.8);
        let sel = objc::sel::get("colorWithSystemEffect:");
        // SAFETY: all colours remain live in this pool.
        let adjusted =
            |effect| unsafe { components(color_with_system_effect(original, sel, effect)) };
        assert_eq!(
            unsafe { color_with_system_effect(original, sel, EFFECT_NONE) },
            original
        );
        let pressed = adjusted(EFFECT_PRESSED);
        let deep = adjusted(EFFECT_DEEP_PRESSED);
        let rollover = adjusted(EFFECT_ROLLOVER);
        assert!(deep.1 < pressed.1 && pressed.1 < 0.5 && rollover.1 > 0.5);
        assert_eq!((pressed.3, deep.3, rollover.3), (0.8, 0.8, 0.8));
        assert_eq!(adjusted(EFFECT_DISABLED), (0.25, 0.5, 0.75, 0.4));
        assert_eq!(unsafe { components(original) }, (0.25, 0.5, 0.75, 0.8));
        objc::arc::pool_pop(pool);
    }

    /// A nil provider makes no colour; a nil name is accepted when a provider
    /// can resolve the colour.
    #[test]
    fn dynamic_provider_handles_nil_provider_and_nil_name() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        let block = GlobalBlock::new(provider_selecting_by_appearance as *const c_void);
        let name = foundation::string::from_str("RosemaryDynamicNilTest");
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let sel = objc::sel::get("colorWithName:dynamicProvider:");

        let nil_provider = unsafe { f(color_class(), sel, name, std::ptr::null_mut()) };
        assert!(nil_provider.is_null());

        let pool = objc::arc::pool_push();
        let color = unsafe { f(color_class(), sel, std::ptr::null_mut(), block.id()) };
        assert!(!color.is_null());
        // SAFETY: a colour this crate just made.
        assert_eq!(unsafe { components(color) }, (1.0, 1.0, 1.0, 1.0));
        objc::arc::pool_pop(pool);
    }

    static BLOCK_COPIES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static BLOCK_DISPOSALS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    #[repr(C)]
    struct TestDescriptor {
        reserved: usize,
        size: usize,
        copy: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
        dispose: Option<unsafe extern "C" fn(*mut c_void)>,
    }

    // SAFETY: immutable descriptor holding function pointers.
    unsafe impl Sync for TestDescriptor {}

    #[repr(C)]
    struct StackBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: *const c_void,
        descriptor: *const TestDescriptor,
        captured: *mut c_void,
    }

    unsafe extern "C" fn test_block_copy(_destination: *mut c_void, _source: *const c_void) {
        BLOCK_COPIES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    unsafe extern "C" fn test_block_dispose(_block: *mut c_void) {
        BLOCK_DISPOSALS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    static TEST_DESCRIPTOR: TestDescriptor = TestDescriptor {
        reserved: 0,
        size: size_of::<StackBlock>(),
        copy: Some(test_block_copy),
        dispose: Some(test_block_dispose),
    };

    /// The colour copies a stack block to the heap when it is made, and
    /// dealloc releases that copy so the block's dispose helper runs.
    #[test]
    fn dynamic_colour_copies_and_releases_its_provider_block() {
        crate::bootstrap();
        crate::appearance::use_aqua_on_this_thread();
        BLOCK_COPIES.store(0, std::sync::atomic::Ordering::SeqCst);
        BLOCK_DISPOSALS.store(0, std::sync::atomic::Ordering::SeqCst);
        let stack_isa = objc::class::lookup(c"__NSStackBlock__")
            .map(|class| objc::class::ptr(class) as *const c_void)
            .expect("registered by `objc::block`");
        let stack = StackBlock {
            isa: stack_isa,
            // HAS_COPY_DISPOSE; a stack block has neither NEEDS_FREE nor
            // IS_GLOBAL.
            flags: 1 << 25,
            reserved: 0,
            invoke: provider_selecting_by_appearance as *const c_void,
            descriptor: &TEST_DESCRIPTOR,
            captured: std::ptr::null_mut(),
        };
        let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        let pool = objc::arc::pool_push();
        let color = unsafe {
            f(
                color_class(),
                objc::sel::get("colorWithName:dynamicProvider:"),
                std::ptr::null_mut(),
                &stack as *const StackBlock as Id,
            )
        };
        assert!(!color.is_null());
        assert_eq!(
            BLOCK_COPIES.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "the stack block was copied to the heap"
        );
        // SAFETY: a colour this crate just made.
        assert_eq!(unsafe { components(color) }, (1.0, 1.0, 1.0, 1.0));
        // Popping the pool releases the colour, whose dealloc releases the
        // provider copy and runs its dispose helper.
        objc::arc::pool_pop(pool);
        assert_eq!(
            BLOCK_DISPOSALS.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "dealloc released the provider copy"
        );
    }
}

/// `void NSFrameRect(NSRect)`: a one-point border inside `rect`, in the fill
/// colour.
#[allow(non_snake_case)]
pub extern "C" fn NSFrameRect(rect: NSRect) {
    NSFrameRectWithWidth(rect, 1.0);
}

/// `void NSFrameRectWithWidth(NSRect, CGFloat)`.
#[allow(non_snake_case)]
pub extern "C" fn NSFrameRectWithWidth(rect: NSRect, width: f64) {
    let (x, y) = (rect.origin.x, rect.origin.y);
    let (w, h) = (rect.size.width, rect.size.height);
    if w <= 0.0 || h <= 0.0 {
        return;
    }
    let edge = |x, y, width, height| NSRect {
        origin: NSPoint { x, y },
        size: NSSize { width, height },
    };
    let inner = (h - 2.0 * width).max(0.0);
    NSRectFill(edge(x, y, w, width.min(h)));
    NSRectFill(edge(x, y + h - width.min(h), w, width.min(h)));
    NSRectFill(edge(x, y + width, width.min(w), inner));
    NSRectFill(edge(x + w - width.min(w), y + width, width.min(w), inner));
}

/// `void NSEraseRect(NSRect)`: white, whatever the fill colour is.
#[allow(non_snake_case)]
pub extern "C" fn NSEraseRect(rect: NSRect) {
    let saved = FILL.with(Cell::get);
    FILL.with(|fill| fill.set([1.0, 1.0, 1.0, 1.0]));
    NSRectFill(rect);
    FILL.with(|fill| fill.set(saved));
}

/// `void NSRectClip(NSRect)`.
#[allow(non_snake_case)]
pub extern "C" fn NSRectClip(rect: NSRect) {
    crate::bezier::clip_rect(rect);
}

/// `void NSRectFillUsingOperation(NSRect, NSCompositingOperation)`.
///
/// FIXME (ACCURACY): every operation draws source-over, which is right for
/// `NSCompositingOperationSourceOver`, and for `Copy` with an opaque colour.
#[allow(non_snake_case)]
pub extern "C" fn NSRectFillUsingOperation(rect: NSRect, _operation: usize) {
    NSRectFill(rect);
}
