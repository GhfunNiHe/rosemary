#![allow(non_snake_case)]

//! `CGContext`: the graphics state and drawing calls, over the engine in
//! `crate::quartz`.

use std::ffi::{c_char, c_void};

use corefoundation::base::CFTypeRef;
use foundation::geometry::{NSPoint, NSRect, NSSize};
use tiny_skia as sk;

use crate::cgpath::Elements;
use crate::graphics::PaintSpace;
use crate::quartz::{self, BitmapContext, Ink, Retained, State, context_of, state_of};

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct CGAffineTransform {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub tx: f64,
    pub ty: f64,
}

pub const IDENTITY: CGAffineTransform = CGAffineTransform {
    a: 1.0,
    b: 0.0,
    c: 0.0,
    d: 1.0,
    tx: 0.0,
    ty: 0.0,
};

impl CGAffineTransform {
    /// `self` then `then`, as `CGAffineTransformConcat(self, then)`.
    pub fn then(self, then: CGAffineTransform) -> CGAffineTransform {
        CGAffineTransform {
            a: self.a * then.a + self.b * then.c,
            b: self.a * then.b + self.b * then.d,
            c: self.c * then.a + self.d * then.c,
            d: self.c * then.b + self.d * then.d,
            tx: self.tx * then.a + self.ty * then.c + then.tx,
            ty: self.tx * then.b + self.ty * then.d + then.ty,
        }
    }

    pub fn apply(self, x: f64, y: f64) -> (f64, f64) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }
}

#[repr(C)]
struct Color {
    isa: *const c_void,
    /// Space-native components followed by alpha (up to 4 channels + alpha).
    components: [f64; 5],
    /// Number of valid entries in `components`.
    count: usize,
    /// Resolved RGBA for drawing and compositing callers.
    rgba: [f64; 4],
    /// The colour space this colour belongs to, retained.
    space: CFTypeRef,
    /// A pattern the colour paints with, retained, or null for a solid one.
    pattern: CFTypeRef,
}

pub fn install() {
    let context =
        corefoundation::base::register(c"__CGContext", None, size_of::<BitmapContext>(), true);
    context.replace_method(
        objc::sel::get("dealloc"),
        context_dealloc as *const c_void,
        c"v16@0:8",
    );
    let color = corefoundation::base::register(c"__CGColor", None, size_of::<Color>(), true);
    color.replace_method(
        objc::sel::get("dealloc"),
        color_dealloc as *const c_void,
        c"v16@0:8",
    );
    crate::cgpath::install();
    crate::cgpaint::install();
}

unsafe extern "C" fn context_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGContext`, whose state came from `Box::into_raw`.
    unsafe {
        let context = &mut *(receiver as *mut BitmapContext);
        if !context.state.is_null() {
            drop(Box::from_raw(context.state));
            context.state = std::ptr::null_mut();
        }
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn color_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGColor`, whose body is `Color`.
    unsafe {
        let color = &mut *(receiver as *mut Color);
        let space = std::mem::replace(&mut color.space, std::ptr::null());
        if !space.is_null() {
            corefoundation::api::CFRelease(space);
        }
        let pattern = std::mem::replace(&mut color.pattern, std::ptr::null());
        if !pattern.is_null() {
            corefoundation::api::CFRelease(pattern);
        }
        objc::arc::finalize(receiver);
    }
}

/// `kCGImageAlphaOnly`.
const ALPHA_ONLY: u32 = 7;

pub unsafe extern "C" fn CGBitmapContextCreate(
    data: *mut c_void,
    width: usize,
    height: usize,
    bits_per_component: usize,
    bytes_per_row: usize,
    space: CFTypeRef,
    bitmap_info: u32,
) -> CFTypeRef {
    if width == 0 || height == 0 || bits_per_component != 8 {
        return std::ptr::null();
    }
    let alpha = bitmap_info & quartz::ALPHA_INFO_MASK;
    let alpha_only = alpha == ALPHA_ONLY;
    // No space is RGB here unless the alpha is all there is.
    let components = crate::graphics::space_components(space).unwrap_or(3);
    let channels = match (alpha_only, components, alpha) {
        (true, _, _) => 1,
        (false, 1, 0) => 1,
        (false, 3, _) => 4,
        // Gray with alpha, CMYK and the like: refused, as Quartz refuses an
        // unsupported combination, rather than drawn in the wrong layout.
        _ => return std::ptr::null(),
    };
    let bytes_per_row = match bytes_per_row {
        0 => width * channels,
        n => n,
    };
    if bytes_per_row < width * channels {
        return std::ptr::null();
    }
    let mut owned = data.is_null().then(|| vec![0u8; bytes_per_row * height]);
    let data = owned
        .as_mut()
        .map_or(data.cast::<u8>(), |buffer| buffer.as_mut_ptr());
    let class = objc::class::lookup(c"__CGContext").expect("installed during bootstrap");
    // SAFETY: `BitmapContext` is the registered class layout.
    let context = unsafe { corefoundation::base::allocate::<BitmapContext>(class) };
    // SAFETY: a fresh allocation; the pixel storage is the caller's or owned
    // by the state, which lives as long as the context.
    unsafe {
        (*context).data = data;
        (*context).width = width;
        (*context).height = height;
        (*context).bytes_per_row = bytes_per_row;
        (*context).bits_per_component = bits_per_component;
        (*context).bitmap_info = bitmap_info;
        (*context).channels = channels;
        (*context).alpha_only = alpha_only;
        (*context).state = Box::into_raw(Box::new(State::new(owned)));
    }
    context as CFTypeRef
}

/// `CGContextRef CGBitmapContextCreateWithData(void *data, size_t width,
/// size_t height, size_t bitsPerComponent, size_t bytesPerRow, CGColorSpaceRef,
/// uint32_t bitmapInfo, CGBitmapContextReleaseDataCallback, void *releaseInfo)`
///
/// The callback hears of caller-supplied `data` once the context is freed; a
/// context that allocated its own storage has nothing to report.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CGBitmapContextCreateWithData(
    data: *mut c_void,
    width: usize,
    height: usize,
    bits_per_component: usize,
    bytes_per_row: usize,
    space: CFTypeRef,
    bitmap_info: u32,
    release: Option<unsafe extern "C" fn(*mut c_void, *mut c_void)>,
    release_info: *mut c_void,
) -> CFTypeRef {
    // SAFETY: the caller's arguments, as `CGBitmapContextCreate` takes them.
    let context = unsafe {
        CGBitmapContextCreate(
            data,
            width,
            height,
            bits_per_component,
            bytes_per_row,
            space,
            bitmap_info,
        )
    };
    if let (Some(callback), false, Some(state)) =
        (release, data.is_null(), crate::quartz::state_of(context))
    {
        state.release = Some(crate::quartz::ReleaseData {
            callback,
            info: release_info,
            data,
        });
    }
    context
}

thread_local! {
    /// The focus context, and the focus it was last answered for.
    static FOCUS_CONTEXT: std::cell::Cell<(usize, Option<(usize, usize)>)> =
        const { std::cell::Cell::new((0, None)) };
}

/// The `CGContextRef` of the view being drawn, or null with nothing focused.
///
/// One per thread, its graphics state reset whenever the focus changes, since
/// AppKit hands each `-drawRect:` a fresh state. Its user space is the view's
/// own, in points, so drawing lands where the same rectangle would through
/// `NSImage`.
pub(crate) fn focus_context() -> CFTypeRef {
    let Some(device) = crate::backing::focused_device() else {
        return std::ptr::null();
    };
    let focus = Some((device.key, device.depth));
    let (mut context, last) = FOCUS_CONTEXT.with(|cell| cell.get());
    if context == 0 {
        let class = objc::class::lookup(c"__CGContext").expect("installed during bootstrap");
        // SAFETY: `BitmapContext` is the registered class layout; the object
        // lives for the thread, so it is never released.
        let fresh = unsafe { corefoundation::base::allocate::<BitmapContext>(class) };
        unsafe {
            (*fresh).focus = true;
            (*fresh).channels = 4;
            (*fresh).state = Box::into_raw(Box::new(State::new(None)));
        }
        context = fresh as usize;
    } else if last != focus {
        // SAFETY: the context made above, whose state is never freed.
        let state = unsafe { &mut *(*(context as *mut BitmapContext)).state };
        *state = State::new(None);
    }
    FOCUS_CONTEXT.with(|cell| cell.set((context, focus)));
    context as CFTypeRef
}

// On a Mac `NSGraphicsContext` and its `CGContext` share one graphics state;
// here AppKit's drawing keeps its own (`crate::bezier`), and these carry the
// parts of it a program mixes with Quartz calls across to the focus context.

/// `-[NSGraphicsContext saveGraphicsState]`, on the Quartz side.
pub(crate) fn focus_save() {
    let context = focus_context();
    // SAFETY: null or the focus context.
    unsafe { CGContextSaveGState(context) };
}

/// `-[NSGraphicsContext restoreGraphicsState]`, on the Quartz side.
pub(crate) fn focus_restore() {
    let context = focus_context();
    // SAFETY: null or the focus context.
    unsafe { CGContextRestoreGState(context) };
}

/// A change AppKit made to its transform, made to the focus context's too.
pub(crate) fn focus_update_ctm(update: impl FnOnce(CGAffineTransform) -> CGAffineTransform) {
    if let Some(state) = gstate(focus_context()) {
        state.ctm = update(state.ctm);
    }
}

/// Run `body` with the focus context's clip, one coverage byte per device
/// pixel, when Quartz calls have clipped it.
pub(crate) fn with_focus_clip<R>(body: impl FnOnce(&[u8], u32) -> R) -> Option<R> {
    quartz::with_clip(focus_context(), body)
}

pub unsafe extern "C" fn CGBitmapContextGetData(context: CFTypeRef) -> *mut c_void {
    context_of(context).map_or(std::ptr::null_mut(), |context| context.data.cast())
}

pub unsafe extern "C" fn CGBitmapContextGetWidth(context: CFTypeRef) -> usize {
    context_of(context).map_or(0, |context| context.width)
}

pub unsafe extern "C" fn CGBitmapContextGetHeight(context: CFTypeRef) -> usize {
    context_of(context).map_or(0, |context| context.height)
}

/// `CGImageRef CGBitmapContextCreateImage(CGContextRef)`: a copy of the
/// pixels as they are now, so later drawing does not show through.
pub unsafe extern "C" fn CGBitmapContextCreateImage(context: CFTypeRef) -> CFTypeRef {
    let Some(ctx) = context_of(context) else {
        return std::ptr::null();
    };
    let Some(pixels) = quartz::snapshot_bgra(ctx) else {
        return std::ptr::null();
    };
    // A gray context's image has no alpha to read as coverage; every other
    // layout's does, an alpha-only one's being all it has.
    let info = match ctx.channels == 1 && !ctx.alpha_only {
        true => 6 | quartz::BYTE_ORDER_32_LITTLE,
        false => crate::graphics::PREMULTIPLIED_BGRA,
    };
    crate::graphics::image_from_pixels(pixels, ctx.width, ctx.height, ctx.width * 4, info)
}

pub unsafe extern "C" fn CGBitmapContextGetBitmapInfo(context: CFTypeRef) -> u32 {
    context_of(context).map_or(0, |context| context.bitmap_info)
}

pub unsafe extern "C" fn CGBitmapContextGetBitsPerComponent(context: CFTypeRef) -> usize {
    context_of(context).map_or(0, |context| context.bits_per_component)
}

pub unsafe extern "C" fn CGBitmapContextGetBitsPerPixel(context: CFTypeRef) -> usize {
    context_of(context).map_or(0, |context| context.channels * 8)
}

pub unsafe extern "C" fn CGBitmapContextGetBytesPerRow(context: CFTypeRef) -> usize {
    context_of(context).map_or(0, |context| context.bytes_per_row)
}

/// The context's space, which the caller does not own: device gray for a
/// gray context, none for an alpha-only one, and device RGB otherwise.
pub unsafe extern "C" fn CGBitmapContextGetColorSpace(context: CFTypeRef) -> CFTypeRef {
    static RGB: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    static GRAY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let Some(ctx) = context_of(context) else {
        return std::ptr::null();
    };
    // SAFETY: fresh spaces, kept for the process.
    let space = match (ctx.channels, ctx.alpha_only) {
        (1, true) => return std::ptr::null(),
        (1, false) => *GRAY
            .get_or_init(|| unsafe { crate::graphics::CGColorSpaceCreateDeviceGray() as usize }),
        _ => {
            *RGB.get_or_init(|| unsafe { crate::graphics::CGColorSpaceCreateDeviceRGB() as usize })
        }
    };
    space as CFTypeRef
}

pub unsafe extern "C" fn CGContextRetain(context: CFTypeRef) -> CFTypeRef {
    if context.is_null() {
        return context;
    }
    unsafe { corefoundation::api::CFRetain(context) }
}

pub unsafe extern "C" fn CGContextRelease(context: CFTypeRef) {
    if !context.is_null() {
        unsafe { corefoundation::api::CFRelease(context) };
    }
}

pub unsafe extern "C" fn CGContextSaveGState(context: CFTypeRef) {
    if let Some(state) = state_of(context) {
        state.saved.push(state.current.clone());
    }
}

pub unsafe extern "C" fn CGContextRestoreGState(context: CFTypeRef) {
    if let Some(state) = state_of(context)
        && let Some(saved) = state.saved.pop()
    {
        state.current = saved;
    }
}

pub unsafe extern "C" fn CGContextBeginTransparencyLayer(context: CFTypeRef, _aux: CFTypeRef) {
    quartz::begin_layer(context, None);
}

pub unsafe extern "C" fn CGContextBeginTransparencyLayerWithRect(
    context: CFTypeRef,
    rect: NSRect,
    _aux: CFTypeRef,
) {
    quartz::begin_layer(context, Some(rect));
}

pub unsafe extern "C" fn CGContextEndTransparencyLayer(context: CFTypeRef) {
    quartz::end_layer(context);
}

fn gstate<'a>(context: CFTypeRef) -> Option<&'a mut quartz::GState> {
    state_of(context).map(|state| &mut state.current)
}

pub unsafe extern "C" fn CGContextConcatCTM(context: CFTypeRef, transform: CGAffineTransform) {
    if let Some(state) = gstate(context) {
        state.ctm = transform.then(state.ctm);
    }
}

pub unsafe extern "C" fn CGContextGetCTM(context: CFTypeRef) -> CGAffineTransform {
    gstate(context).map_or(IDENTITY, |state| state.ctm)
}

/// `CGRect CGContextConvertRectToDeviceSpace(CGContextRef, CGRect)`: the box
/// around the rectangle's image.
pub unsafe extern "C" fn CGContextConvertRectToDeviceSpace(
    context: CFTypeRef,
    rect: NSRect,
) -> NSRect {
    // SAFETY: the caller's context.
    unsafe { CGRectApplyAffineTransform(rect, CGContextGetCTM(context)) }
}

/// `CGContextSetCTM`, private but exported, and used by Cairo to put back a
/// transform it read with `CGContextGetCTM`.
pub unsafe extern "C" fn CGContextSetCTM(context: CFTypeRef, transform: CGAffineTransform) {
    if let Some(state) = gstate(context) {
        state.ctm = transform;
    }
}

pub unsafe extern "C" fn CGContextTranslateCTM(context: CFTypeRef, x: f64, y: f64) {
    unsafe { CGContextConcatCTM(context, CGAffineTransformMakeTranslation(x, y)) };
}

pub unsafe extern "C" fn CGContextScaleCTM(context: CFTypeRef, x: f64, y: f64) {
    unsafe { CGContextConcatCTM(context, CGAffineTransformMakeScale(x, y)) };
}

pub unsafe extern "C" fn CGContextRotateCTM(context: CFTypeRef, angle: f64) {
    let (sin, cos) = angle.sin_cos();
    let rotation = CGAffineTransform {
        a: cos,
        b: sin,
        c: -sin,
        d: cos,
        ..IDENTITY
    };
    unsafe { CGContextConcatCTM(context, rotation) };
}

//
// Colours
//

pub unsafe extern "C" fn CGContextSetRGBFillColor(
    context: CFTypeRef,
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
) {
    if let Some(state) = gstate(context) {
        state.fill = Ink::Color([red, green, blue, alpha]);
    }
}

pub unsafe extern "C" fn CGContextSetRGBStrokeColor(
    context: CFTypeRef,
    red: f64,
    green: f64,
    blue: f64,
    alpha: f64,
) {
    if let Some(state) = gstate(context) {
        state.stroke = Ink::Color([red, green, blue, alpha]);
    }
}

pub unsafe extern "C" fn CGContextSetGrayFillColor(context: CFTypeRef, gray: f64, alpha: f64) {
    unsafe { CGContextSetRGBFillColor(context, gray, gray, gray, alpha) };
}

pub unsafe extern "C" fn CGContextSetGrayStrokeColor(context: CFTypeRef, gray: f64, alpha: f64) {
    unsafe { CGContextSetRGBStrokeColor(context, gray, gray, gray, alpha) };
}

fn color_of<'a>(color: CFTypeRef) -> Option<&'a Color> {
    let class = objc::class::lookup(c"__CGColor").expect("installed during bootstrap");
    // SAFETY: null or an object a guest received from this runtime.
    if color.is_null() || !unsafe { corefoundation::base::is_kind_of(color, class) } {
        return None;
    }
    // SAFETY: a `__CGColor`, whose body is `Color`.
    Some(unsafe { &*(color as *const Color) })
}

/// The resolved RGBA of a `__CGColor`, regardless of its underlying space.
pub(crate) fn color_rgba(color: CFTypeRef) -> Option<[f64; 4]> {
    color_of(color).map(|color| color.rgba)
}

/// The ink a colour paints with: its components, or the pattern it holds.
fn color_ink(color: CFTypeRef) -> Option<Ink> {
    let color = color_of(color)?;
    if color.pattern.is_null() {
        return Some(Ink::Color(color.rgba));
    }
    // SAFETY: the pattern the colour holds a reference to; its colour is the
    // already-resolved RGBA the colour stored.
    Some(Ink::Pattern(Retained::new(color.pattern)?, color.rgba))
}

pub unsafe extern "C" fn CGContextSetFillColorWithColor(context: CFTypeRef, color: CFTypeRef) {
    if let (Some(state), Some(ink)) = (gstate(context), color_ink(color)) {
        state.fill = ink;
    }
}

pub unsafe extern "C" fn CGContextSetStrokeColorWithColor(context: CFTypeRef, color: CFTypeRef) {
    if let (Some(state), Some(ink)) = (gstate(context), color_ink(color)) {
        state.stroke = ink;
    }
}

pub unsafe extern "C" fn CGContextSetFillColorSpace(context: CFTypeRef, space: CFTypeRef) {
    if let (Some(state), Some(space)) = (gstate(context), PaintSpace::from_space(space)) {
        state.fill_space = space;
        // A new space resets the colour to its initial one, opaque black.
        state.fill = Ink::Color([0.0, 0.0, 0.0, 1.0]);
    }
}

pub unsafe extern "C" fn CGContextSetStrokeColorSpace(context: CFTypeRef, space: CFTypeRef) {
    if let (Some(state), Some(space)) = (gstate(context), PaintSpace::from_space(space)) {
        state.stroke_space = space;
        state.stroke = Ink::Color([0.0, 0.0, 0.0, 1.0]);
    }
}

/// R, G, B, A from `components` read as the space's colour and an alpha.
///
/// # Safety
///
/// `components` holds `space_components + 1` values, or is null.
unsafe fn rgba_from(components: *const f64, space_components: usize) -> Option<[f64; 4]> {
    if components.is_null() {
        return None;
    }
    // SAFETY: the caller's count.
    let c = unsafe { std::slice::from_raw_parts(components, space_components + 1) };
    Some(match space_components {
        1 => [c[0], c[0], c[0], c[1]],
        _ => [c[0], c[1], c[2], c[3]],
    })
}

pub unsafe extern "C" fn CGContextSetFillColor(context: CFTypeRef, components: *const f64) {
    if let Some(state) = gstate(context)
        && let PaintSpace::Color(count) = state.fill_space
        && let Some(rgba) = unsafe { rgba_from(components, count) }
    {
        state.fill = Ink::Color(rgba);
    }
}

pub unsafe extern "C" fn CGContextSetStrokeColor(context: CFTypeRef, components: *const f64) {
    if let Some(state) = gstate(context)
        && let PaintSpace::Color(count) = state.stroke_space
        && let Some(rgba) = unsafe { rgba_from(components, count) }
    {
        state.stroke = Ink::Color(rgba);
    }
}

/// The paint colour a pattern's `components` array holds: `base` colour
/// components followed by an alpha, or a lone alpha for a coloured pattern
/// (`base` 0). `None` when there is no array or `base` is a width this cannot
/// describe.
///
/// # Safety
///
/// `components` holds `base + 1` values, or is null.
unsafe fn pattern_color(components: *const f64, base: usize) -> Option<[f64; 4]> {
    if components.is_null() {
        return None;
    }
    Some(match base {
        // A coloured pattern carries only its alpha; its colours come from the
        // cell callback.
        0 => [0.0, 0.0, 0.0, unsafe { *components }],
        // Gray base: one gray and an alpha.
        1 => {
            // SAFETY: the caller's obligation.
            let c = unsafe { std::slice::from_raw_parts(components, 2) };
            [c[0], c[0], c[0], c[1]]
        }
        // RGB base: red, green, blue and an alpha.
        3 => {
            // SAFETY: the caller's obligation.
            let c = unsafe { std::slice::from_raw_parts(components, 4) };
            [c[0], c[1], c[2], c[3]]
        }
        _ => return None,
    })
}

/// The ink for a pattern set with `components`: an uncoloured pattern's paint
/// colour in the context's base space, or just its alpha for a coloured one.
///
/// # Safety
///
/// `components` holds `base + 1` values or is null, where `base` is the
/// context's fill or stroke colour-space component count.
unsafe fn pattern_ink(
    pattern: CFTypeRef,
    components: *const f64,
    space: PaintSpace,
) -> Option<Ink> {
    let colored = crate::cgpaint::pattern_is_colored(pattern)?;
    let base = match (colored, space) {
        (true, PaintSpace::Pattern(0) | PaintSpace::Color(_)) => 0,
        (false, PaintSpace::Pattern(n) | PaintSpace::Color(n)) if n != 0 => n,
        _ => return None,
    };
    let pattern = Retained::new(pattern)?;
    let color = match components.is_null() {
        true => [0.0, 0.0, 0.0, 1.0],
        // SAFETY: the caller's obligation.
        false => unsafe { pattern_color(components, base)? },
    };
    Some(Ink::Pattern(pattern, color))
}

pub unsafe extern "C" fn CGContextSetFillPattern(
    context: CFTypeRef,
    pattern: CFTypeRef,
    components: *const f64,
) {
    if let Some(state) = gstate(context)
        && let Some(ink) = unsafe { pattern_ink(pattern, components, state.fill_space) }
    {
        state.fill = ink;
    }
}

pub unsafe extern "C" fn CGContextSetStrokePattern(
    context: CFTypeRef,
    pattern: CFTypeRef,
    components: *const f64,
) {
    if let Some(state) = gstate(context)
        && let Some(ink) = unsafe { pattern_ink(pattern, components, state.stroke_space) }
    {
        state.stroke = ink;
    }
}

pub unsafe extern "C" fn CGContextSetPatternPhase(context: CFTypeRef, phase: NSSize) {
    if let Some(state) = gstate(context) {
        state.pattern_phase = (phase.width, phase.height);
    }
}

pub unsafe extern "C" fn CGContextSetAlpha(context: CFTypeRef, alpha: f64) {
    if let Some(state) = gstate(context) {
        state.alpha = alpha.clamp(0.0, 1.0);
    }
}

//
// Line style and compositing
//

pub unsafe extern "C" fn CGContextSetLineWidth(context: CFTypeRef, width: f64) {
    if let Some(state) = gstate(context) {
        state.line.width = width.max(0.0);
    }
}

pub unsafe extern "C" fn CGContextSetLineCap(context: CFTypeRef, cap: i32) {
    if let Some(state) = gstate(context) {
        state.line.cap = match cap {
            1 => sk::LineCap::Round,
            2 => sk::LineCap::Square,
            _ => sk::LineCap::Butt,
        };
    }
}

pub unsafe extern "C" fn CGContextSetLineJoin(context: CFTypeRef, join: i32) {
    if let Some(state) = gstate(context) {
        state.line.join = match join {
            1 => sk::LineJoin::Round,
            2 => sk::LineJoin::Bevel,
            _ => sk::LineJoin::Miter,
        };
    }
}

pub unsafe extern "C" fn CGContextSetMiterLimit(context: CFTypeRef, limit: f64) {
    if let Some(state) = gstate(context) {
        state.line.miter = limit.max(0.0);
    }
}

pub unsafe extern "C" fn CGContextSetLineDash(
    context: CFTypeRef,
    phase: f64,
    lengths: *const f64,
    count: usize,
) {
    let Some(state) = gstate(context) else {
        return;
    };
    state.line.dash = match lengths.is_null() || count == 0 {
        true => None,
        // SAFETY: the caller supplies `count` lengths.
        false => Some((
            unsafe { std::slice::from_raw_parts(lengths, count) }.to_vec(),
            phase,
        )),
    };
}

/// Quartz's flatness is how far a curve may stray from its line segments;
/// the rasterizer here flattens to its own tolerance.
unsafe extern "C" fn CGContextSetFlatness(_context: CFTypeRef, _flatness: f64) {}

/// `CGBlendMode` as the rasterizer's.
fn blend_mode(mode: i32) -> sk::BlendMode {
    use sk::BlendMode as B;
    match mode {
        1 => B::Multiply,
        2 => B::Screen,
        3 => B::Overlay,
        4 => B::Darken,
        5 => B::Lighten,
        6 => B::ColorDodge,
        7 => B::ColorBurn,
        8 => B::SoftLight,
        9 => B::HardLight,
        10 => B::Difference,
        11 => B::Exclusion,
        12 => B::Hue,
        13 => B::Saturation,
        14 => B::Color,
        15 => B::Luminosity,
        16 => B::Clear,
        17 => B::Source,
        18 => B::SourceIn,
        19 => B::SourceOut,
        20 => B::SourceAtop,
        21 => B::DestinationOver,
        22 => B::DestinationIn,
        23 => B::DestinationOut,
        24 => B::DestinationAtop,
        25 => B::Xor,
        // FIXME (ACCURACY): `kCGBlendModePlusDarker` has no counterpart in
        // the rasterizer and draws as normal.
        27 => B::Plus,
        _ => B::SourceOver,
    }
}

pub unsafe extern "C" fn CGContextSetBlendMode(context: CFTypeRef, mode: i32) {
    if let Some(state) = gstate(context) {
        state.blend = blend_mode(mode);
    }
}

/// `CGContextSetCompositeOperation`, private: an `NSCompositingOperation`,
/// which is how AppKit and Cairo ask for the Porter-Duff operators.
pub unsafe extern "C" fn CGContextSetCompositeOperation(context: CFTypeRef, operation: i32) {
    use sk::BlendMode as B;
    let mode = match operation {
        0 => B::Clear,
        1 => B::Source,
        3 => B::SourceIn,
        4 => B::SourceOut,
        5 => B::SourceAtop,
        6 => B::DestinationOver,
        7 => B::DestinationIn,
        8 => B::DestinationOut,
        9 => B::DestinationAtop,
        10 => B::Xor,
        13 => B::Plus,
        // Source-over, highlight (which is source-over), and plus-darker,
        // which has no counterpart - see `blend_mode`.
        _ => B::SourceOver,
    };
    if let Some(state) = gstate(context) {
        state.blend = mode;
    }
}

pub unsafe extern "C" fn CGContextSetInterpolationQuality(context: CFTypeRef, quality: i32) {
    if let Some(state) = gstate(context) {
        // `kCGInterpolationNone` and `Low` sample; the rest filter.
        state.quality = match quality {
            1 | 2 => sk::FilterQuality::Nearest,
            _ => sk::FilterQuality::Bilinear,
        };
    }
}

pub unsafe extern "C" fn CGContextSetShouldAntialias(context: CFTypeRef, antialias: u8) {
    if let Some(state) = gstate(context) {
        state.antialias = antialias != 0;
    }
}

/// The font-rendering switches, none of which change what an outline fills
/// here: there is no subpixel positioning or LCD smoothing to turn off.
unsafe extern "C" fn ignored_flag(_context: CFTypeRef, _value: u8) {}

//
// The current path
//

fn path<'a>(context: CFTypeRef) -> Option<(&'a mut Elements, CGAffineTransform)> {
    let state = state_of(context)?;
    let ctm = state.current.ctm;
    Some((&mut state.path, ctm))
}

pub unsafe extern "C" fn CGContextBeginPath(context: CFTypeRef) {
    if let Some((path, _)) = path(context) {
        path.clear();
    }
}

pub unsafe extern "C" fn CGContextMoveToPoint(context: CFTypeRef, x: f64, y: f64) {
    if let Some((path, ctm)) = path(context) {
        path.move_to(ctm, x, y);
    }
}

pub unsafe extern "C" fn CGContextAddLineToPoint(context: CFTypeRef, x: f64, y: f64) {
    if let Some((path, ctm)) = path(context) {
        path.line_to(ctm, x, y);
    }
}

pub unsafe extern "C" fn CGContextAddQuadCurveToPoint(
    context: CFTypeRef,
    cx: f64,
    cy: f64,
    x: f64,
    y: f64,
) {
    if let Some((path, ctm)) = path(context) {
        path.quad_to(ctm, cx, cy, x, y);
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CGContextAddCurveToPoint(
    context: CFTypeRef,
    c1x: f64,
    c1y: f64,
    c2x: f64,
    c2y: f64,
    x: f64,
    y: f64,
) {
    if let Some((path, ctm)) = path(context) {
        path.cubic_to(ctm, c1x, c1y, c2x, c2y, x, y);
    }
}

pub unsafe extern "C" fn CGContextClosePath(context: CFTypeRef) {
    if let Some((path, _)) = path(context) {
        path.close();
    }
}

pub unsafe extern "C" fn CGContextAddRect(context: CFTypeRef, rect: NSRect) {
    if let Some((path, ctm)) = path(context) {
        path.rect(ctm, rect);
    }
}

pub unsafe extern "C" fn CGContextAddRects(context: CFTypeRef, rects: *const NSRect, count: usize) {
    let Some((path, ctm)) = path(context) else {
        return;
    };
    if rects.is_null() {
        return;
    }
    // SAFETY: the caller supplies `count` rectangles.
    for rect in unsafe { std::slice::from_raw_parts(rects, count) } {
        path.rect(ctm, *rect);
    }
}

pub unsafe extern "C" fn CGContextAddEllipseInRect(context: CFTypeRef, rect: NSRect) {
    if let Some((path, ctm)) = path(context) {
        path.ellipse(ctm, rect);
    }
}

#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CGContextAddArc(
    context: CFTypeRef,
    x: f64,
    y: f64,
    radius: f64,
    start: f64,
    end: f64,
    clockwise: i32,
) {
    if let Some((path, ctm)) = path(context) {
        path.arc(ctm, x, y, radius, start, end, clockwise != 0);
    }
}

pub unsafe extern "C" fn CGContextAddArcToPoint(
    context: CFTypeRef,
    x1: f64,
    y1: f64,
    x2: f64,
    y2: f64,
    radius: f64,
) {
    if let Some((path, ctm)) = path(context) {
        path.arc_to(ctm, x1, y1, x2, y2, radius);
    }
}

pub unsafe extern "C" fn CGContextAddLines(
    context: CFTypeRef,
    points: *const NSPoint,
    count: usize,
) {
    let Some((path, ctm)) = path(context) else {
        return;
    };
    if points.is_null() || count == 0 {
        return;
    }
    // SAFETY: the caller supplies `count` points.
    let points = unsafe { std::slice::from_raw_parts(points, count) };
    path.move_to(ctm, points[0].x, points[0].y);
    for p in &points[1..] {
        path.line_to(ctm, p.x, p.y);
    }
}

pub unsafe extern "C" fn CGContextAddPath(context: CFTypeRef, other: CFTypeRef) {
    let Some(source) = crate::cgpath::elements_of(other).map(|e| e.clone()) else {
        return;
    };
    if let Some((path, ctm)) = path(context) {
        path.append(ctm, &source);
    }
}

pub unsafe extern "C" fn CGContextIsPathEmpty(context: CFTypeRef) -> bool {
    path(context).is_none_or(|(path, _)| path.is_empty())
}

pub unsafe extern "C" fn CGContextGetPathCurrentPoint(context: CFTypeRef) -> NSPoint {
    let Some((path, ctm)) = path(context) else {
        return NSPoint::default();
    };
    match (path.current, ctm.inverse()) {
        (Some((x, y)), Some(inverse)) => {
            let (x, y) = inverse.apply(x, y);
            NSPoint { x, y }
        }
        _ => NSPoint::default(),
    }
}

/// `CGContextGetPathBoundingBox`, in user space.
pub unsafe extern "C" fn CGContextGetPathBoundingBox(context: CFTypeRef) -> NSRect {
    let Some((path, ctm)) = path(context) else {
        return NULL_RECT;
    };
    let Some(inverse) = ctm.inverse() else {
        return NULL_RECT;
    };
    let mut user = Elements::default();
    user.append(inverse, path);
    user.bounds().unwrap_or(NULL_RECT)
}

pub unsafe extern "C" fn CGContextReplacePathWithStrokedPath(context: CFTypeRef) {
    let Some(current) = path(context).map(|(path, _)| path.clone()) else {
        return;
    };
    let outline = quartz::stroked_outline(context, &current).unwrap_or_default();
    if let Some((path, _)) = path(context) {
        *path = outline;
    }
}

/// The current path, taken: painting and clipping both consume it.
fn take_path(context: CFTypeRef) -> Option<Elements> {
    path(context).map(|(path, _)| std::mem::take(path))
}

//
// Painting
//

pub unsafe extern "C" fn CGContextFillPath(context: CFTypeRef) {
    if let Some(path) = take_path(context) {
        quartz::fill(context, &path, sk::FillRule::Winding, false);
    }
}

pub unsafe extern "C" fn CGContextEOFillPath(context: CFTypeRef) {
    if let Some(path) = take_path(context) {
        quartz::fill(context, &path, sk::FillRule::EvenOdd, false);
    }
}

pub unsafe extern "C" fn CGContextStrokePath(context: CFTypeRef) {
    if let Some(path) = take_path(context) {
        quartz::stroke(context, &path);
    }
}

/// `CGContextDrawPath(CGContextRef, CGPathDrawingMode)`
pub unsafe extern "C" fn CGContextDrawPath(context: CFTypeRef, mode: i32) {
    let Some(path) = take_path(context) else {
        return;
    };
    // `kCGPathFill`, `EOFill`, `Stroke`, `FillStroke`, `EOFillStroke`.
    match mode {
        0 | 3 => quartz::fill(context, &path, sk::FillRule::Winding, false),
        1 | 4 => quartz::fill(context, &path, sk::FillRule::EvenOdd, false),
        _ => {}
    }
    if matches!(mode, 2..=4) {
        quartz::stroke(context, &path);
    }
}

/// A one-off path through the CTM, for the calls that paint a shape without
/// touching the current path.
fn shape(
    context: CFTypeRef,
    build: impl FnOnce(&mut Elements, CGAffineTransform),
) -> Option<Elements> {
    let ctm = gstate(context)?.ctm;
    let mut shape = Elements::default();
    build(&mut shape, ctm);
    Some(shape)
}

pub unsafe extern "C" fn CGContextFillRect(context: CFTypeRef, rect: NSRect) {
    if let Some(shape) = shape(context, |e, m| e.rect(m, rect)) {
        quartz::fill(context, &shape, sk::FillRule::Winding, false);
    }
}

pub unsafe extern "C" fn CGContextFillRects(
    context: CFTypeRef,
    rects: *const NSRect,
    count: usize,
) {
    if rects.is_null() {
        return;
    }
    // SAFETY: the caller supplies `count` rectangles.
    let rects = unsafe { std::slice::from_raw_parts(rects, count) };
    if let Some(shape) = shape(context, |e, m| rects.iter().for_each(|r| e.rect(m, *r))) {
        quartz::fill(context, &shape, sk::FillRule::Winding, false);
    }
}

pub unsafe extern "C" fn CGContextStrokeRect(context: CFTypeRef, rect: NSRect) {
    if let Some(shape) = shape(context, |e, m| e.rect(m, rect)) {
        quartz::stroke(context, &shape);
    }
}

pub unsafe extern "C" fn CGContextStrokeRectWithWidth(
    context: CFTypeRef,
    rect: NSRect,
    width: f64,
) {
    let Some(state) = gstate(context) else {
        return;
    };
    let saved = state.line.width;
    state.line.width = width.max(0.0);
    unsafe { CGContextStrokeRect(context, rect) };
    if let Some(state) = gstate(context) {
        state.line.width = saved;
    }
}

pub unsafe extern "C" fn CGContextFillEllipseInRect(context: CFTypeRef, rect: NSRect) {
    if let Some(shape) = shape(context, |e, m| e.ellipse(m, rect)) {
        quartz::fill(context, &shape, sk::FillRule::Winding, false);
    }
}

pub unsafe extern "C" fn CGContextStrokeEllipseInRect(context: CFTypeRef, rect: NSRect) {
    if let Some(shape) = shape(context, |e, m| e.ellipse(m, rect)) {
        quartz::stroke(context, &shape);
    }
}

/// `CGContextStrokeLineSegments(CGContextRef, const CGPoint *, size_t)`: each
/// pair of points is a line of its own.
pub unsafe extern "C" fn CGContextStrokeLineSegments(
    context: CFTypeRef,
    points: *const NSPoint,
    count: usize,
) {
    if points.is_null() {
        return;
    }
    // SAFETY: the caller supplies `count` points.
    let points = unsafe { std::slice::from_raw_parts(points, count) };
    if let Some(shape) = shape(context, |e, m| {
        for pair in points.as_chunks::<2>().0 {
            e.move_to(m, pair[0].x, pair[0].y);
            e.line_to(m, pair[1].x, pair[1].y);
        }
    }) {
        quartz::stroke(context, &shape);
    }
}

pub unsafe extern "C" fn CGContextClearRect(context: CFTypeRef, rect: NSRect) {
    quartz::clear(context, rect);
}

//
// Clipping
//

pub unsafe extern "C" fn CGContextClip(context: CFTypeRef) {
    if let Some(path) = take_path(context) {
        quartz::clip(context, &path, sk::FillRule::Winding);
    }
}

pub unsafe extern "C" fn CGContextEOClip(context: CFTypeRef) {
    if let Some(path) = take_path(context) {
        quartz::clip(context, &path, sk::FillRule::EvenOdd);
    }
}

pub unsafe extern "C" fn CGContextClipToRect(context: CFTypeRef, rect: NSRect) {
    if let Some(shape) = shape(context, |e, m| e.rect(m, rect)) {
        quartz::clip(context, &shape, sk::FillRule::Winding);
    }
}

pub unsafe extern "C" fn CGContextClipToRects(
    context: CFTypeRef,
    rects: *const NSRect,
    count: usize,
) {
    if rects.is_null() {
        return;
    }
    // SAFETY: the caller supplies `count` rectangles.
    let rects = unsafe { std::slice::from_raw_parts(rects, count) };
    if let Some(shape) = shape(context, |e, m| rects.iter().for_each(|r| e.rect(m, *r))) {
        quartz::clip(context, &shape, sk::FillRule::Winding);
    }
}

pub unsafe extern "C" fn CGContextClipToMask(context: CFTypeRef, rect: NSRect, mask: CFTypeRef) {
    quartz::clip_to_mask(context, rect, mask);
}

/// `CGContextGetClipBoundingBox`, in user space: the device rectangle the clip
/// leaves, carried back through the CTM.
pub unsafe extern "C" fn CGContextGetClipBoundingBox(context: CFTypeRef) -> NSRect {
    let (Some([left, top, right, bottom]), Some(frame), Some(state)) = (
        quartz::clip_device_bounds(context),
        quartz::frame_of(context),
        gstate(context),
    ) else {
        return NULL_RECT;
    };
    if right <= left || bottom <= top {
        return NULL_RECT;
    }
    let Some(device_to_user) = state.ctm.then(frame.base).inverse() else {
        return NULL_RECT;
    };
    let rect = NSRect {
        origin: NSPoint { x: left, y: top },
        size: NSSize {
            width: right - left,
            height: bottom - top,
        },
    };
    unsafe { CGRectApplyAffineTransform(rect, device_to_user) }
}

//
// Images and shadings
//

pub unsafe extern "C" fn CGContextDrawImage(context: CFTypeRef, rect: NSRect, image: CFTypeRef) {
    if crate::graphics::is_image_mask(image) {
        if let Some((width, height, coverage)) = crate::graphics::image_coverage(image) {
            quartz::draw_through_mask(context, rect, width, height, coverage);
        }
        return;
    }
    if let Some((width, height, pixels)) = crate::graphics::image_bgra(image) {
        quartz::draw_pixels(context, rect, width, height, pixels);
    }
}

pub unsafe extern "C" fn CGContextDrawShading(context: CFTypeRef, shading: CFTypeRef) {
    if let Some(paint) = crate::cgpaint::shading_paint(shading) {
        quartz::draw_shading(context, paint);
    }
}

//
// Text
//

pub unsafe extern "C" fn CGContextSetFont(context: CFTypeRef, font: CFTypeRef) {
    if let Some(state) = gstate(context) {
        state.font = Retained::new(font);
    }
}

pub unsafe extern "C" fn CGContextSetFontSize(context: CFTypeRef, size: f64) {
    if let Some(state) = gstate(context) {
        state.font_size = size;
    }
}

/// `CGContextSelectFont(CGContextRef, const char *name, CGFloat size,
/// CGTextEncoding)`: a font by PostScript name, and its size.
pub unsafe extern "C" fn CGContextSelectFont(
    context: CFTypeRef,
    name: *const c_char,
    size: f64,
    _encoding: i32,
) {
    if name.is_null() {
        return;
    }
    // SAFETY: a NUL-terminated name.
    let name = unsafe { std::ffi::CStr::from_ptr(name) }.to_string_lossy();
    let name = foundation::string::from_str(&name);
    // SAFETY: a string this call made.
    let font = unsafe { coretext::CTFontCreateWithName(name as CFTypeRef, size, std::ptr::null()) };
    objc::arc::release(name);
    if let Some(state) = gstate(context) {
        state.font = Retained::new(font);
        state.font_size = size;
    }
    if !font.is_null() {
        // SAFETY: the reference this call made; the state holds its own.
        unsafe { corefoundation::api::CFRelease(font) };
    }
}

pub unsafe extern "C" fn CGContextSetTextMatrix(context: CFTypeRef, matrix: CGAffineTransform) {
    if let Some(state) = gstate(context) {
        state.text_matrix = matrix;
    }
}

pub unsafe extern "C" fn CGContextGetTextMatrix(context: CFTypeRef) -> CGAffineTransform {
    gstate(context).map_or(IDENTITY, |state| state.text_matrix)
}

pub unsafe extern "C" fn CGContextSetTextPosition(context: CFTypeRef, x: f64, y: f64) {
    if let Some(state) = gstate(context) {
        state.text_matrix.tx = x;
        state.text_matrix.ty = y;
    }
}

pub unsafe extern "C" fn CGContextGetTextPosition(context: CFTypeRef) -> NSPoint {
    gstate(context).map_or(NSPoint::default(), |state| NSPoint {
        x: state.text_matrix.tx,
        y: state.text_matrix.ty,
    })
}

pub unsafe extern "C" fn CGContextSetTextDrawingMode(context: CFTypeRef, mode: i32) {
    if let Some(state) = gstate(context) {
        state.text_mode = mode;
    }
}

/// The face the state's font draws with.
fn state_face(context: CFTypeRef) -> Option<(std::sync::Arc<crate::fonts::LoadedFace>, f64)> {
    let state = gstate(context)?;
    let face = coretext::loaded(state.font.as_ref()?.0)?;
    Some((face, state.font_size))
}

/// Draw `glyphs` from the text position, each moved on by the advances
/// before it (in text space), and move the text position past the last.
fn show_glyphs(context: CFTypeRef, glyphs: &[u16], advances: &[(f64, f64)]) {
    let Some((face, size)) = state_face(context) else {
        return;
    };
    let mut positions = Vec::with_capacity(glyphs.len());
    let mut pen = (0.0, 0.0);
    for advance in advances.iter().take(glyphs.len()) {
        positions.push(pen);
        pen = (pen.0 + advance.0, pen.1 + advance.1);
    }
    quartz::draw_glyphs(context, &face, size, glyphs, &positions);
    if let Some(state) = gstate(context) {
        let (tx, ty) = state.text_matrix.apply(pen.0, pen.1);
        state.text_matrix.tx = tx;
        state.text_matrix.ty = ty;
    }
}

/// Each glyph's advance from the font, in text space.
fn font_advances(context: CFTypeRef, glyphs: &[u16]) -> Vec<(f64, f64)> {
    let Some((face, size)) = state_face(context) else {
        return Vec::new();
    };
    let face = face.face();
    let s = size / f64::from(face.units_per_em().max(1));
    glyphs
        .iter()
        .map(|g| {
            let units = face
                .glyph_hor_advance(owned_ttf_parser::GlyphId(*g))
                .unwrap_or(0);
            (f64::from(units) * s, 0.0)
        })
        .collect()
}

pub unsafe extern "C" fn CGContextShowGlyphsWithAdvances(
    context: CFTypeRef,
    glyphs: *const u16,
    advances: *const NSSize,
    count: usize,
) {
    if glyphs.is_null() || advances.is_null() || count == 0 {
        return;
    }
    // SAFETY: the caller supplies `count` of each.
    let (glyphs, advances) = unsafe {
        (
            std::slice::from_raw_parts(glyphs, count),
            std::slice::from_raw_parts(advances, count),
        )
    };
    let advances: Vec<(f64, f64)> = advances.iter().map(|a| (a.width, a.height)).collect();
    show_glyphs(context, glyphs, &advances);
}

/// `void CGContextShowGlyphsAtPositions(CGContextRef, const CGGlyph *, const
/// CGPoint *, size_t)`: each glyph at its own place in text space.
pub unsafe extern "C" fn CGContextShowGlyphsAtPositions(
    context: CFTypeRef,
    glyphs: *const u16,
    positions: *const NSPoint,
    count: usize,
) {
    if glyphs.is_null() || positions.is_null() || count == 0 {
        return;
    }
    let Some((face, size)) = state_face(context) else {
        return;
    };
    // SAFETY: the caller supplies `count` of each.
    let (glyphs, positions) = unsafe {
        (
            std::slice::from_raw_parts(glyphs, count),
            std::slice::from_raw_parts(positions, count),
        )
    };
    let positions: Vec<(f64, f64)> = positions.iter().map(|p| (p.x, p.y)).collect();
    quartz::draw_glyphs(context, &face, size, glyphs, &positions);
}

pub unsafe extern "C" fn CGContextShowGlyphs(context: CFTypeRef, glyphs: *const u16, count: usize) {
    if glyphs.is_null() || count == 0 {
        return;
    }
    // SAFETY: the caller supplies `count` glyphs.
    let glyphs = unsafe { std::slice::from_raw_parts(glyphs, count) };
    let advances = font_advances(context, glyphs);
    show_glyphs(context, glyphs, &advances);
}

pub unsafe extern "C" fn CGContextShowGlyphsAtPoint(
    context: CFTypeRef,
    x: f64,
    y: f64,
    glyphs: *const u16,
    count: usize,
) {
    unsafe {
        CGContextSetTextPosition(context, x, y);
        CGContextShowGlyphs(context, glyphs, count);
    }
}

/// `CGContextShowText(CGContextRef, const char *, size_t)`, in the font
/// `CGContextSelectFont` chose.
///
/// FIXME (ACCURACY): the bytes are read as Latin-1, which is MacRoman only
/// below 128.
pub unsafe extern "C" fn CGContextShowText(context: CFTypeRef, text: *const c_char, length: usize) {
    if text.is_null() || length == 0 {
        return;
    }
    // SAFETY: the caller supplies `length` bytes.
    let bytes = unsafe { std::slice::from_raw_parts(text.cast::<u8>(), length) };
    let Some((face, _)) = state_face(context) else {
        return;
    };
    let glyphs: Vec<u16> = bytes
        .iter()
        .map(|b| face.face().glyph_index(char::from(*b)).map_or(0, |g| g.0))
        .collect();
    let advances = font_advances(context, &glyphs);
    show_glyphs(context, &glyphs, &advances);
}

pub unsafe extern "C" fn CGContextShowTextAtPoint(
    context: CFTypeRef,
    x: f64,
    y: f64,
    text: *const c_char,
    length: usize,
) {
    unsafe {
        CGContextSetTextPosition(context, x, y);
        CGContextShowText(context, text, length);
    }
}

//
// Pages and flushing
//

/// Every context here draws immediately, so there is nothing to flush.
unsafe extern "C" fn ignored_context(_context: CFTypeRef) {}

/// `CGContextBeginPage(CGContextRef, const CGRect *)`: a bitmap context has
/// one page and nothing here makes a PDF context.
unsafe extern "C" fn CGContextBeginPage(_context: CFTypeRef, _media: *const NSRect) {}

/// `CGContextRef CGPDFContextCreateWithURL(CFURLRef, const CGRect *,
/// CFDictionaryRef)`: NULL - there is no PDF writer, and a program printing to
/// a file gets the failure it already handles.
///
/// `CGPDFContextCreate(CGDataConsumerRef, const CGRect *, CFDictionaryRef)` is
/// the same for a consumer.
unsafe extern "C" fn CGPDFContextCreateWithURL(
    _url: CFTypeRef,
    _media: *const NSRect,
    _info: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

//
// Affine transforms
//

pub unsafe extern "C" fn CGAffineTransformMake(
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
) -> CGAffineTransform {
    CGAffineTransform { a, b, c, d, tx, ty }
}

pub unsafe extern "C" fn CGAffineTransformMakeScale(x: f64, y: f64) -> CGAffineTransform {
    CGAffineTransform {
        a: x,
        d: y,
        ..IDENTITY
    }
}

pub unsafe extern "C" fn CGAffineTransformMakeTranslation(x: f64, y: f64) -> CGAffineTransform {
    CGAffineTransform {
        tx: x,
        ty: y,
        ..IDENTITY
    }
}

pub unsafe extern "C" fn CGAffineTransformConcat(
    first: CGAffineTransform,
    second: CGAffineTransform,
) -> CGAffineTransform {
    first.then(second)
}

pub unsafe extern "C" fn CGAffineTransformScale(
    transform: CGAffineTransform,
    x: f64,
    y: f64,
) -> CGAffineTransform {
    unsafe { CGAffineTransformMakeScale(x, y) }.then(transform)
}

pub unsafe extern "C" fn CGAffineTransformTranslate(
    transform: CGAffineTransform,
    x: f64,
    y: f64,
) -> CGAffineTransform {
    unsafe { CGAffineTransformMakeTranslation(x, y) }.then(transform)
}

pub unsafe extern "C" fn CGAffineTransformInvert(t: CGAffineTransform) -> CGAffineTransform {
    // A singular transform is returned unchanged, as Quartz documents.
    t.inverse().unwrap_or(t)
}

pub unsafe extern "C" fn CGAffineTransformIsIdentity(t: CGAffineTransform) -> u8 {
    u8::from(t == IDENTITY)
}

pub unsafe extern "C" fn CGRectApplyAffineTransform(rect: NSRect, t: CGAffineTransform) -> NSRect {
    let (x0, y0) = (rect.origin.x, rect.origin.y);
    let (x1, y1) = (x0 + rect.size.width, y0 + rect.size.height);
    let corners = [
        t.apply(x0, y0),
        t.apply(x1, y0),
        t.apply(x0, y1),
        t.apply(x1, y1),
    ];
    let [left, bottom, right, top] = corners.iter().fold(
        [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
        |[l, b, r, t], &(x, y)| [l.min(x), b.min(y), r.max(x), t.max(y)],
    );
    NSRect {
        origin: NSPoint { x: left, y: bottom },
        size: NSSize {
            width: right - left,
            height: top - bottom,
        },
    }
}

//
// Colours
//

fn default_rgb_space() -> CFTypeRef {
    static SPACE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: a fresh space kept for the process, matching Apple's shared spaces.
    *SPACE.get_or_init(|| unsafe { crate::graphics::CGColorSpaceCreateDeviceRGB() } as usize)
        as CFTypeRef
}

fn default_gray_space() -> CFTypeRef {
    static SPACE: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    // SAFETY: as above.
    *SPACE.get_or_init(|| unsafe { crate::graphics::CGColorSpaceCreateDeviceGray() } as usize)
        as CFTypeRef
}

fn new_color_in_space(
    space: CFTypeRef,
    components: [f64; 5],
    count: usize,
    rgba: [f64; 4],
    pattern: CFTypeRef,
) -> CFTypeRef {
    let class = objc::class::lookup(c"__CGColor").expect("installed during bootstrap");
    // SAFETY: `Color` is the registered class layout.
    let color = unsafe { corefoundation::base::allocate::<Color>(class) };
    // SAFETY: a fresh allocation, retaining the live space and optional pattern.
    unsafe {
        (*color).components = components;
        (*color).count = count;
        (*color).rgba = rgba;
        (*color).space = match space.is_null() {
            true => space,
            false => corefoundation::api::CFRetain(space),
        };
        (*color).pattern = match pattern.is_null() {
            true => pattern,
            false => corefoundation::api::CFRetain(pattern),
        };
    }
    color as CFTypeRef
}

fn new_color(components: [f64; 4]) -> CFTypeRef {
    let [r, g, b, a] = components;
    new_color_in_space(
        default_rgb_space(),
        [r, g, b, a, 0.0],
        4,
        components,
        std::ptr::null(),
    )
}

fn rgba_for_components(base: usize, raw: &[f64]) -> Option<[f64; 4]> {
    Some(match base {
        0 => [0.0, 0.0, 0.0, raw[0]],
        1 => [raw[0], raw[0], raw[0], raw[1]],
        3 => [raw[0], raw[1], raw[2], raw[3]],
        4 => {
            let (c, m, y, k, a) = (raw[0], raw[1], raw[2], raw[3], raw[4]);
            [
                (1.0 - c) * (1.0 - k),
                (1.0 - m) * (1.0 - k),
                (1.0 - y) * (1.0 - k),
                a,
            ]
        }
        _ => return None,
    })
}

/// `CGColorCreate`, keeping the supplied colour space and its native components.
pub unsafe extern "C" fn CGColorCreate(space: CFTypeRef, components: *const f64) -> CFTypeRef {
    if space.is_null() || components.is_null() {
        return std::ptr::null();
    }
    let Some(base) = crate::graphics::space_components(space) else {
        return std::ptr::null();
    };
    if base == 0 || base > 4 {
        return std::ptr::null();
    }
    let count = base + 1;
    // SAFETY: caller provides `base` colour components plus an alpha.
    let slice = unsafe { std::slice::from_raw_parts(components, count) };
    let Some(rgba) = rgba_for_components(base, slice) else {
        return std::ptr::null();
    };
    let mut stored = [0.0; 5];
    stored[..count].copy_from_slice(slice);
    new_color_in_space(space, stored, count, rgba, std::ptr::null())
}

pub unsafe extern "C" fn CGColorCreateGenericRGB(r: f64, g: f64, b: f64, a: f64) -> CFTypeRef {
    new_color([r, g, b, a])
}

pub unsafe extern "C" fn CGColorCreateGenericGray(gray: f64, alpha: f64) -> CFTypeRef {
    new_color_in_space(
        default_gray_space(),
        [gray, alpha, 0.0, 0.0, 0.0],
        2,
        [gray, gray, gray, alpha],
        std::ptr::null(),
    )
}

pub unsafe extern "C" fn CGColorRelease(color: CFTypeRef) {
    if !color.is_null() {
        unsafe { corefoundation::api::CFRelease(color) };
    }
}

pub unsafe extern "C" fn CGColorRetain(color: CFTypeRef) -> CFTypeRef {
    if !color.is_null() {
        unsafe { corefoundation::api::CFRetain(color) };
    }
    color
}

/// `CGColorCreateCopyWithAlpha`: the same colour and space at another alpha.
pub unsafe extern "C" fn CGColorCreateCopyWithAlpha(color: CFTypeRef, alpha: f64) -> CFTypeRef {
    let Some(color) = color_of(color) else {
        return std::ptr::null();
    };
    let mut components = color.components;
    if color.count > 0 {
        components[color.count - 1] = alpha;
    }
    let [r, g, b, _] = color.rgba;
    new_color_in_space(
        color.space,
        components,
        color.count,
        [r, g, b, alpha],
        color.pattern,
    )
}

/// `CGColorRef CGColorCreateWithPattern(CGColorSpaceRef space, CGPatternRef
/// pattern, const CGFloat *components)`: a colour that paints with a pattern,
/// whose components are the colour an uncoloured pattern is drawn in.
pub unsafe extern "C" fn CGColorCreateWithPattern(
    space: CFTypeRef,
    pattern: CFTypeRef,
    components: *const f64,
) -> CFTypeRef {
    if pattern.is_null() {
        return std::ptr::null();
    }
    let base = match crate::graphics::pattern_base(space) {
        Some(base) => base,
        None => match crate::graphics::space_components(space) {
            Some(count) => count,
            None => return std::ptr::null(),
        },
    };
    if base > 4 {
        return std::ptr::null();
    }
    let count = base + 1;
    let mut stored = [0.0; 5];
    let rgba = if components.is_null() {
        if base == 0 && crate::graphics::pattern_base(space).is_some() {
            stored[0] = 1.0;
            [0.0, 0.0, 0.0, 1.0]
        } else {
            return std::ptr::null();
        }
    } else {
        // SAFETY: caller supplies `base` components plus an alpha.
        let slice = unsafe { std::slice::from_raw_parts(components, count) };
        let Some(rgba) = rgba_for_components(base, slice) else {
            return std::ptr::null();
        };
        stored[..count].copy_from_slice(slice);
        rgba
    };
    new_color_in_space(space, stored, count, rgba, pattern)
}

/// `CGPatternRef CGColorGetPattern(CGColorRef)`: the pattern a colour paints
/// with, not retained, or NULL for a solid one.
pub unsafe extern "C" fn CGColorGetPattern(color: CFTypeRef) -> CFTypeRef {
    color_of(color).map_or(std::ptr::null(), |color| color.pattern)
}

unsafe fn spaces_equal(a: CFTypeRef, b: CFTypeRef, depth: usize) -> bool {
    const MAX_DEPTH: usize = 8;
    if a == b {
        return true;
    }
    if a.is_null() || b.is_null() || depth > MAX_DEPTH {
        return false;
    }
    if unsafe { CGColorSpaceGetModel(a) != CGColorSpaceGetModel(b) }
        || crate::graphics::space_components(a) != crate::graphics::space_components(b)
        || crate::graphics::pattern_base(a) != crate::graphics::pattern_base(b)
    {
        return false;
    }
    if crate::graphics::pattern_base(a).is_some() {
        // SAFETY: each pattern space retains its base.
        return unsafe {
            spaces_equal(
                crate::graphics::pattern_base_space(a),
                crate::graphics::pattern_base_space(b),
                depth + 1,
            )
        };
    }
    // SAFETY: both are live colour spaces.
    let (name_a, name_b) = unsafe {
        (
            crate::graphics::CGColorSpaceGetName(a),
            crate::graphics::CGColorSpaceGetName(b),
        )
    };
    let same_name = match (name_a.is_null(), name_b.is_null()) {
        (true, true) => true,
        (false, false) => unsafe { corefoundation::api::CFEqual(name_a, name_b) != 0 },
        _ => false,
    };
    if !same_name {
        return false;
    }
    // SAFETY: CopyICCData returns null or a retained CFData.
    let (icc_a, icc_b) = unsafe {
        (
            crate::graphics::CGColorSpaceCopyICCData(a),
            crate::graphics::CGColorSpaceCopyICCData(b),
        )
    };
    let same_icc = match (icc_a.is_null(), icc_b.is_null()) {
        (true, true) => true,
        (false, false) => unsafe { corefoundation::api::CFEqual(icc_a, icc_b) != 0 },
        _ => false,
    };
    if !icc_a.is_null() {
        unsafe { corefoundation::api::CFRelease(icc_a) };
    }
    if !icc_b.is_null() {
        unsafe { corefoundation::api::CFRelease(icc_b) };
    }
    same_icc
}

/// `bool CGColorEqualToColor(CGColorRef, CGColorRef)`.
///
/// Compares space, components field by field, and patterns when present.
pub unsafe extern "C" fn CGColorEqualToColor(a: CFTypeRef, b: CFTypeRef) -> u8 {
    if a == b {
        return 1;
    }
    let (Some(a), Some(b)) = (color_of(a), color_of(b)) else {
        return 0;
    };
    if a.count != b.count
        || a.components[..a.count] != b.components[..b.count]
        || !unsafe { spaces_equal(a.space, b.space, 0) }
    {
        return 0;
    }
    match (a.pattern.is_null(), b.pattern.is_null()) {
        (true, true) => 1,
        // SAFETY: two live objects a colour holds.
        (false, false) => {
            u8::from(unsafe { corefoundation::api::CFEqual(a.pattern, b.pattern) } != 0)
        }
        _ => 0,
    }
}

pub unsafe extern "C" fn CGColorGetComponents(color: CFTypeRef) -> *const f64 {
    color_of(color).map_or(std::ptr::null(), |color| color.components.as_ptr())
}

pub unsafe extern "C" fn CGColorGetNumberOfComponents(color: CFTypeRef) -> usize {
    color_of(color).map_or(0, |color| color.count)
}

pub unsafe extern "C" fn CGColorGetAlpha(color: CFTypeRef) -> f64 {
    color_of(color).map_or(0.0, |color| {
        if color.count > 0 {
            color.components[color.count - 1]
        } else {
            0.0
        }
    })
}

/// `kCGColorBlack`, `kCGColorWhite` and `kCGColorClear` by name, for the
/// `CFStringRef` constants [`data_symbols`] publishes.
pub unsafe extern "C" fn CGColorGetConstantColor(name: CFTypeRef) -> CFTypeRef {
    static COLORS: std::sync::OnceLock<[usize; 3]> = std::sync::OnceLock::new();
    let colors = COLORS.get_or_init(|| {
        [
            new_color([0.0, 0.0, 0.0, 1.0]) as usize,
            new_color([1.0, 1.0, 1.0, 1.0]) as usize,
            new_color([0.0, 0.0, 0.0, 0.0]) as usize,
        ]
    });
    for (at, key) in ["kCGColorBlack", "kCGColorWhite", "kCGColorClear"]
        .into_iter()
        .enumerate()
    {
        let key = foundation::notification::name_object(key) as CFTypeRef;
        // SAFETY: both are strings.
        if !name.is_null() && unsafe { corefoundation::api::CFEqual(name, key) } != 0 {
            return colors[at] as CFTypeRef;
        }
    }
    std::ptr::null()
}

pub unsafe extern "C" fn CGColorGetTypeID() -> corefoundation::base::CFTypeID {
    corefoundation::base::type_id_of(
        objc::class::lookup(c"__CGColor").expect("installed during bootstrap"),
    )
}

/// The colour space `color` belongs to, not retained.
pub unsafe extern "C" fn CGColorGetColorSpace(color: CFTypeRef) -> CFTypeRef {
    color_of(color).map_or(std::ptr::null(), |color| color.space)
}

/// The model of a space: `kCGColorSpaceModelMonochrome`, `RGB`, `CMYK` or `Pattern`.
pub unsafe extern "C" fn CGColorSpaceGetModel(space: CFTypeRef) -> i32 {
    match crate::graphics::space_components(space) {
        Some(1) => 0,
        Some(3) => 1,
        Some(4) => 2,
        Some(0) => 6,
        _ => -1,
    }
}

/// `CGRectNull`.
const NULL_RECT: NSRect = NSRect {
    origin: NSPoint {
        x: f64::INFINITY,
        y: f64::INFINITY,
    },
    size: NSSize {
        width: 0.0,
        height: 0.0,
    },
};

/// `CGDataConsumerRef CGDataConsumerCreateWithCFData(CFMutableDataRef)`: NULL,
/// as only the PDF writer would write to one.
unsafe extern "C" fn CGDataConsumerCreateWithCFData(_data: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `void CGPDFContextClose(CGContextRef)`, of the contexts never made.
extern "C" fn CGPDFContextClose(_context: CFTypeRef) {}

/// `CGPDFDocumentRef CGPDFDocumentCreateWithProvider(CGDataProviderRef)`: NULL,
/// as for a file that is not a PDF.
///
/// FIXME (ACCURACY): `NSPDFImageRep`'s reader is not behind these calls.
extern "C" fn CGPDFDocumentCreateWithProvider(_provider: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `size_t CGPDFDocumentGetNumberOfPages(CGPDFDocumentRef)`
extern "C" fn CGPDFDocumentGetNumberOfPages(_document: CFTypeRef) -> usize {
    0
}

/// `CGPDFPageRef CGPDFDocumentGetPage(CGPDFDocumentRef, size_t)`
extern "C" fn CGPDFDocumentGetPage(_document: CFTypeRef, _page: usize) -> CFTypeRef {
    std::ptr::null()
}

/// `CGRect CGPDFPageGetBoxRect(CGPDFPageRef, CGPDFBox)`: `CGRectNull`, as for a
/// page that is not there.
extern "C" fn CGPDFPageGetBoxRect(_page: CFTypeRef, _box: i32) -> NSRect {
    crate::geometry::CG_RECT_NULL
}

/// `int CGPDFPageGetRotationAngle(CGPDFPageRef)`
extern "C" fn CGPDFPageGetRotationAngle(_page: CFTypeRef) -> i32 {
    0
}

/// `void CGContextDrawPDFPage(CGContextRef, CGPDFPageRef)`
extern "C" fn CGContextDrawPDFPage(_context: CFTypeRef, _page: CFTypeRef) {}

exports::exports! {
    functions {
        "CGDataConsumerCreateWithCFData" => CGDataConsumerCreateWithCFData,
        "CGPDFContextCreate" => CGPDFContextCreateWithURL,
        "CGPDFContextClose" => CGPDFContextClose,
        "CGPDFDocumentCreateWithProvider" => CGPDFDocumentCreateWithProvider,
        "CGPDFDocumentGetNumberOfPages" => CGPDFDocumentGetNumberOfPages,
        "CGPDFDocumentGetPage" => CGPDFDocumentGetPage,
        "CGPDFPageGetBoxRect" => CGPDFPageGetBoxRect,
        "CGPDFPageGetRotationAngle" => CGPDFPageGetRotationAngle,
        "CGContextDrawPDFPage" => CGContextDrawPDFPage,
        "CGContextConvertRectToDeviceSpace" => CGContextConvertRectToDeviceSpace,
        "CGContextShowGlyphsAtPositions" => CGContextShowGlyphsAtPositions,
        "CGBitmapContextCreate" => CGBitmapContextCreate,
        "CGBitmapContextCreateWithData" => CGBitmapContextCreateWithData,
        "CGBitmapContextGetData" => CGBitmapContextGetData,
        "CGBitmapContextGetWidth" => CGBitmapContextGetWidth,
        "CGBitmapContextGetHeight" => CGBitmapContextGetHeight,
        "CGBitmapContextCreateImage" => CGBitmapContextCreateImage,
        "CGBitmapContextGetBitmapInfo" => CGBitmapContextGetBitmapInfo,
        "CGBitmapContextGetBitsPerComponent" => CGBitmapContextGetBitsPerComponent,
        "CGBitmapContextGetBitsPerPixel" => CGBitmapContextGetBitsPerPixel,
        "CGBitmapContextGetBytesPerRow" => CGBitmapContextGetBytesPerRow,
        "CGBitmapContextGetColorSpace" => CGBitmapContextGetColorSpace,
        "CGContextRetain" => CGContextRetain,
        "CGContextRelease" => CGContextRelease,
        "CGContextSaveGState" => CGContextSaveGState,
        "CGContextBeginTransparencyLayer" => CGContextBeginTransparencyLayer,
        "CGContextBeginTransparencyLayerWithRect" => CGContextBeginTransparencyLayerWithRect,
        "CGContextEndTransparencyLayer" => CGContextEndTransparencyLayer,
        "CGContextRestoreGState" => CGContextRestoreGState,
        "CGContextConcatCTM" => CGContextConcatCTM,
        "CGContextGetCTM" => CGContextGetCTM,
        "CGContextSetCTM" => CGContextSetCTM,
        "CGContextTranslateCTM" => CGContextTranslateCTM,
        "CGContextScaleCTM" => CGContextScaleCTM,
        "CGContextRotateCTM" => CGContextRotateCTM,
        "CGContextSetRGBFillColor" => CGContextSetRGBFillColor,
        "CGContextSetRGBStrokeColor" => CGContextSetRGBStrokeColor,
        "CGContextSetGrayFillColor" => CGContextSetGrayFillColor,
        "CGContextSetGrayStrokeColor" => CGContextSetGrayStrokeColor,
        "CGContextSetFillColorWithColor" => CGContextSetFillColorWithColor,
        "CGContextSetStrokeColorWithColor" => CGContextSetStrokeColorWithColor,
        "CGContextSetFillColorSpace" => CGContextSetFillColorSpace,
        "CGContextSetStrokeColorSpace" => CGContextSetStrokeColorSpace,
        "CGContextSetFillColor" => CGContextSetFillColor,
        "CGContextSetStrokeColor" => CGContextSetStrokeColor,
        "CGContextSetFillPattern" => CGContextSetFillPattern,
        "CGContextSetStrokePattern" => CGContextSetStrokePattern,
        "CGContextSetPatternPhase" => CGContextSetPatternPhase,
        "CGContextSetAlpha" => CGContextSetAlpha,
        "CGContextSetLineWidth" => CGContextSetLineWidth,
        "CGContextSetLineCap" => CGContextSetLineCap,
        "CGContextSetLineJoin" => CGContextSetLineJoin,
        "CGContextSetMiterLimit" => CGContextSetMiterLimit,
        "CGContextSetLineDash" => CGContextSetLineDash,
        "CGContextSetFlatness" => CGContextSetFlatness,
        "CGContextSetBlendMode" => CGContextSetBlendMode,
        "CGContextSetCompositeOperation" => CGContextSetCompositeOperation,
        "CGContextSetInterpolationQuality" => CGContextSetInterpolationQuality,
        "CGContextSetShouldAntialias" => CGContextSetShouldAntialias,
        "CGContextSetAllowsAntialiasing" | "CGContextSetShouldSmoothFonts" | "CGContextSetAllowsFontSmoothing" | "CGContextSetShouldSubpixelPositionFonts" | "CGContextSetAllowsFontSubpixelPositioning" | "CGContextSetShouldSubpixelQuantizeFonts" | "CGContextSetAllowsFontSubpixelQuantization" => ignored_flag,
        "CGContextBeginPath" => CGContextBeginPath,
        "CGContextMoveToPoint" => CGContextMoveToPoint,
        "CGContextAddLineToPoint" => CGContextAddLineToPoint,
        "CGContextAddQuadCurveToPoint" => CGContextAddQuadCurveToPoint,
        "CGContextAddCurveToPoint" => CGContextAddCurveToPoint,
        "CGContextClosePath" => CGContextClosePath,
        "CGContextAddRect" => CGContextAddRect,
        "CGContextAddRects" => CGContextAddRects,
        "CGContextAddEllipseInRect" => CGContextAddEllipseInRect,
        "CGContextAddArc" => CGContextAddArc,
        "CGContextAddArcToPoint" => CGContextAddArcToPoint,
        "CGContextAddLines" => CGContextAddLines,
        "CGContextAddPath" => CGContextAddPath,
        "CGContextIsPathEmpty" => CGContextIsPathEmpty,
        "CGContextGetPathCurrentPoint" => CGContextGetPathCurrentPoint,
        "CGContextGetPathBoundingBox" => CGContextGetPathBoundingBox,
        "CGContextReplacePathWithStrokedPath" => CGContextReplacePathWithStrokedPath,
        "CGContextFillPath" => CGContextFillPath,
        "CGContextEOFillPath" => CGContextEOFillPath,
        "CGContextStrokePath" => CGContextStrokePath,
        "CGContextDrawPath" => CGContextDrawPath,
        "CGContextFillRect" => CGContextFillRect,
        "CGContextFillRects" => CGContextFillRects,
        "CGContextStrokeRect" => CGContextStrokeRect,
        "CGContextStrokeRectWithWidth" => CGContextStrokeRectWithWidth,
        "CGContextFillEllipseInRect" => CGContextFillEllipseInRect,
        "CGContextStrokeEllipseInRect" => CGContextStrokeEllipseInRect,
        "CGContextStrokeLineSegments" => CGContextStrokeLineSegments,
        "CGContextClearRect" => CGContextClearRect,
        "CGContextClip" => CGContextClip,
        "CGContextEOClip" => CGContextEOClip,
        "CGContextClipToRect" => CGContextClipToRect,
        "CGContextClipToRects" => CGContextClipToRects,
        "CGContextClipToMask" => CGContextClipToMask,
        "CGContextGetClipBoundingBox" => CGContextGetClipBoundingBox,
        "CGContextDrawImage" => CGContextDrawImage,
        "CGContextDrawShading" => CGContextDrawShading,
        "CGContextSetFont" => CGContextSetFont,
        "CGContextSetFontSize" => CGContextSetFontSize,
        "CGContextSelectFont" => CGContextSelectFont,
        "CGContextSetTextMatrix" => CGContextSetTextMatrix,
        "CGContextGetTextMatrix" => CGContextGetTextMatrix,
        "CGContextSetTextPosition" => CGContextSetTextPosition,
        "CGContextGetTextPosition" => CGContextGetTextPosition,
        "CGContextSetTextDrawingMode" => CGContextSetTextDrawingMode,
        "CGContextShowGlyphsWithAdvances" => CGContextShowGlyphsWithAdvances,
        "CGContextShowGlyphs" => CGContextShowGlyphs,
        "CGContextShowGlyphsAtPoint" => CGContextShowGlyphsAtPoint,
        "CGContextShowText" => CGContextShowText,
        "CGContextShowTextAtPoint" => CGContextShowTextAtPoint,
        "CGContextFlush" | "CGContextSynchronize" | "CGContextEndPage" => ignored_context,
        "CGContextBeginPage" => CGContextBeginPage,
        "CGPDFContextCreateWithURL" => CGPDFContextCreateWithURL,
        "CGAffineTransformMake" => CGAffineTransformMake,
        "CGAffineTransformMakeScale" => CGAffineTransformMakeScale,
        "CGAffineTransformMakeTranslation" => CGAffineTransformMakeTranslation,
        "CGAffineTransformConcat" => CGAffineTransformConcat,
        "CGAffineTransformScale" => CGAffineTransformScale,
        "CGAffineTransformTranslate" => CGAffineTransformTranslate,
        "CGAffineTransformInvert" => CGAffineTransformInvert,
        "CGAffineTransformIsIdentity" => CGAffineTransformIsIdentity,
        "CGRectApplyAffineTransform" => CGRectApplyAffineTransform,
        "CGColorCreate" => CGColorCreate,
        "CGColorCreateGenericRGB" => CGColorCreateGenericRGB,
        "CGColorCreateGenericGray" => CGColorCreateGenericGray,
        "CGColorRelease" => CGColorRelease,
        "CGColorRetain" => CGColorRetain,
        "CGColorCreateCopyWithAlpha" => CGColorCreateCopyWithAlpha,
        "CGColorCreateWithPattern" => CGColorCreateWithPattern,
        "CGColorGetPattern" => CGColorGetPattern,
        "CGColorEqualToColor" => CGColorEqualToColor,
        "CGColorGetComponents" => CGColorGetComponents,
        "CGColorGetNumberOfComponents" => CGColorGetNumberOfComponents,
        "CGColorGetAlpha" => CGColorGetAlpha,
        "CGColorGetConstantColor" => CGColorGetConstantColor,
        "CGColorGetTypeID" => CGColorGetTypeID,
        "CGColorGetColorSpace" => CGColorGetColorSpace,
        "CGColorSpaceGetModel" => CGColorSpaceGetModel,
    }
}

/// The `CFStringRef` color names `CGColorGetConstantColor` takes.
pub fn data_symbols() -> Vec<(String, u64)> {
    ["kCGColorBlack", "kCGColorWhite", "kCGColorClear"]
        .into_iter()
        .map(|name| {
            let symbol = format!("_{name}");
            let value = foundation::notification::name_object(name) as usize as u64;
            let cell = corefoundation::base::global_cell(&symbol, value);
            (symbol, cell)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect {
            origin: NSPoint { x, y },
            size: NSSize { width, height },
        }
    }

    #[test]
    fn color_with_pattern_reads_the_components_its_space_declares() {
        crate::bootstrap();
        // SAFETY: a zeroed callbacks struct (all `None`) is valid; every object
        // is released before the test returns.
        unsafe {
            let callbacks: crate::cgpaint::PatternCallbacks = std::mem::zeroed();
            let pattern = crate::cgpaint::CGPatternCreate(
                std::ptr::null_mut(),
                rect(0.0, 0.0, 1.0, 1.0),
                IDENTITY,
                1.0,
                1.0,
                0,
                true,
                &callbacks,
            );
            assert!(!pattern.is_null());

            // A coloured pattern reads only a lone alpha; a null array still
            // makes a valid colour at an opaque alpha.
            let colored_space = crate::graphics::CGColorSpaceCreatePattern(std::ptr::null());
            let colored_null = CGColorCreateWithPattern(colored_space, pattern, std::ptr::null());
            assert!(!colored_null.is_null());
            assert_eq!((*(colored_null as *const Color)).rgba, [0.0, 0.0, 0.0, 1.0]);
            assert_eq!(CGColorGetNumberOfComponents(colored_null), 1);
            assert_eq!(CGColorGetColorSpace(colored_null), colored_space);
            let colored_alpha = [0.25f64];
            let colored = CGColorCreateWithPattern(colored_space, pattern, colored_alpha.as_ptr());
            assert!(!colored.is_null());
            assert_eq!((*(colored as *const Color)).rgba, [0.0, 0.0, 0.0, 0.25]);
            assert_eq!(CGColorGetAlpha(colored), 0.25);

            // A gray base reads one gray and an alpha.
            let gray = crate::graphics::CGColorSpaceCreateDeviceGray();
            let gray_space = crate::graphics::CGColorSpaceCreatePattern(gray);
            let gray_components = [0.4f64, 0.5];
            let gray_color =
                CGColorCreateWithPattern(gray_space, pattern, gray_components.as_ptr());
            assert!(!gray_color.is_null());
            assert_eq!((*(gray_color as *const Color)).rgba, [0.4, 0.4, 0.4, 0.5]);
            assert_eq!(CGColorGetNumberOfComponents(gray_color), 2);
            assert_eq!(CGColorGetColorSpace(gray_color), gray_space);

            // An RGB base reads red, green, blue and alpha.
            let rgb = crate::graphics::CGColorSpaceCreateDeviceRGB();
            let rgb_space = crate::graphics::CGColorSpaceCreatePattern(rgb);
            let rgb_components = [0.25f64, 0.5, 0.75, 0.5];
            let rgb_color = CGColorCreateWithPattern(rgb_space, pattern, rgb_components.as_ptr());
            assert!(!rgb_color.is_null());
            assert_eq!((*(rgb_color as *const Color)).rgba, [0.25, 0.5, 0.75, 0.5]);
            assert_eq!(CGColorGetNumberOfComponents(rgb_color), 4);
            assert_eq!(CGColorGetColorSpace(rgb_color), rgb_space);

            crate::graphics::CGColorSpaceRelease(colored_space);
            crate::graphics::CGColorSpaceRelease(gray);
            crate::graphics::CGColorSpaceRelease(gray_space);
            crate::graphics::CGColorSpaceRelease(rgb);
            crate::graphics::CGColorSpaceRelease(rgb_space);
            CGColorRelease(colored_null);
            CGColorRelease(colored);
            CGColorRelease(gray_color);
            CGColorRelease(rgb_color);
            crate::cgpaint::CGPatternRelease(pattern);
        }
    }

    #[test]
    fn pattern_color_equality_compares_base_color_spaces() {
        crate::bootstrap();
        // SAFETY: colours retain their pattern spaces, bases and shared pattern.
        unsafe {
            let pattern = red_tile(false);
            let components = [0.25, 0.5, 0.75, 1.0];
            let colors = [
                "kCGColorSpaceSRGB",
                "kCGColorSpaceDisplayP3",
                "kCGColorSpaceSRGB",
            ]
            .map(|name| {
                let base = crate::graphics::CGColorSpaceCreateWithName(
                    corefoundation::base::interned_name(name) as CFTypeRef,
                );
                let space = crate::graphics::CGColorSpaceCreatePattern(base);
                let color = CGColorCreateWithPattern(space, pattern, components.as_ptr());
                assert!(!color.is_null());
                crate::graphics::CGColorSpaceRelease(base);
                crate::graphics::CGColorSpaceRelease(space);
                color
            });
            assert_eq!(CGColorEqualToColor(colors[0], colors[1]), 0);
            assert_eq!(CGColorEqualToColor(colors[0], colors[2]), 1);
            for color in colors {
                CGColorRelease(color);
            }
            crate::cgpaint::CGPatternRelease(pattern);
        }
    }

    #[test]
    fn set_fill_pattern_reads_the_base_colour_and_alpha() {
        crate::bootstrap();
        // SAFETY: zeroed callbacks are all `None`; every object is released.
        unsafe {
            let callbacks: crate::cgpaint::PatternCallbacks = std::mem::zeroed();
            let uncolored = crate::cgpaint::CGPatternCreate(
                std::ptr::null_mut(),
                rect(0.0, 0.0, 1.0, 1.0),
                IDENTITY,
                1.0,
                1.0,
                0,
                false,
                &callbacks,
            );
            let colored = crate::cgpaint::CGPatternCreate(
                std::ptr::null_mut(),
                rect(0.0, 0.0, 1.0, 1.0),
                IDENTITY,
                1.0,
                1.0,
                0,
                true,
                &callbacks,
            );
            let context =
                CGBitmapContextCreate(std::ptr::null_mut(), 1, 1, 8, 4, std::ptr::null(), 3);
            assert!(!context.is_null());

            // Gray base: one gray and an alpha.
            let gray = crate::graphics::CGColorSpaceCreateDeviceGray();
            CGContextSetFillColorSpace(context, gray);
            let gray_components = [0.4f64, 0.5];
            CGContextSetFillPattern(context, uncolored, gray_components.as_ptr());
            match &gstate(context).unwrap().fill {
                Ink::Pattern(_, rgba) => assert_eq!(*rgba, [0.4, 0.4, 0.4, 0.5]),
                Ink::Color(_) => panic!("fill is not a pattern"),
            }

            // RGB base: red, green, blue and alpha.
            let rgb = crate::graphics::CGColorSpaceCreateDeviceRGB();
            CGContextSetFillColorSpace(context, rgb);
            let rgb_components = [0.25f64, 0.5, 0.75, 0.5];
            CGContextSetFillPattern(context, uncolored, rgb_components.as_ptr());
            match &gstate(context).unwrap().fill {
                Ink::Pattern(_, rgba) => assert_eq!(*rgba, [0.25, 0.5, 0.75, 0.5]),
                Ink::Color(_) => panic!("fill is not a pattern"),
            }

            // A coloured pattern reads only its alpha.
            let colored_components = [0.25f64];
            CGContextSetFillPattern(context, colored, colored_components.as_ptr());
            match &gstate(context).unwrap().fill {
                Ink::Pattern(_, rgba) => assert_eq!(*rgba, [0.0, 0.0, 0.0, 0.25]),
                Ink::Color(_) => panic!("fill is not a pattern"),
            }

            crate::graphics::CGColorSpaceRelease(gray);
            crate::graphics::CGColorSpaceRelease(rgb);
            CGContextRelease(context);
            crate::cgpaint::CGPatternRelease(uncolored);
            crate::cgpaint::CGPatternRelease(colored);
        }
    }

    #[test]
    fn draws_an_image_through_a_vertical_context_flip() {
        crate::bootstrap();
        let image = crate::graphics::image_from_bitmap(crate::raster::Bitmap {
            width: 1,
            height: 2,
            pixels: vec![255, 0, 0, 255, 0, 255, 0, 255],
        });
        let mut pixels = [0u8; 8];
        // SAFETY: `pixels` holds two writable RGBA rows and `image` is live.
        unsafe {
            let context =
                CGBitmapContextCreate(pixels.as_mut_ptr().cast(), 1, 2, 8, 4, std::ptr::null(), 3);
            CGContextTranslateCTM(context, 0.0, 2.0);
            CGContextScaleCTM(context, 1.0, -1.0);
            CGContextDrawImage(context, rect(0.0, 0.0, 1.0, 2.0), image);
            CGContextRelease(context);
            crate::graphics::CGImageRelease(image);
        }
        assert_eq!(pixels, [0, 255, 0, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn fills_a_translated_rect_in_a_little_endian_bitmap() {
        crate::bootstrap();
        let mut pixels = [0u32; 4];
        // SAFETY: `pixels` is two writable rows of two pixels.
        unsafe {
            let context = CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                2,
                2,
                8,
                8,
                std::ptr::null(),
                0x2006,
            );
            CGContextSetRGBFillColor(context, 1.0, 0.0, 0.0, 1.0);
            CGContextTranslateCTM(context, 1.0, 1.0);
            CGContextFillRect(context, rect(0.0, 0.0, 1.0, 1.0));
            CGContextRelease(context);
        }
        // Device (1, 1) is the top row's second pixel, 0xAARRGGBB with the
        // skipped byte opaque as Qt's RGB32 images need it.
        assert_eq!(pixels, [0, 0xffff_0000, 0, 0]);
    }

    /// A little-endian context whose rows are padded is drawn on a copy, and
    /// its colours still land in the right bytes.
    #[test]
    fn fills_a_padded_little_endian_bitmap_in_its_own_order() {
        crate::bootstrap();
        // One pixel per row, padded to two.
        let mut pixels = [0u32; 4];
        // SAFETY: `pixels` is two writable rows of eight bytes.
        unsafe {
            let context = CGBitmapContextCreate(
                pixels.as_mut_ptr().cast(),
                1,
                2,
                8,
                8,
                std::ptr::null(),
                0x2002,
            );
            CGContextSetRGBFillColor(context, 1.0, 0.0, 0.0, 1.0);
            CGContextFillRect(context, rect(0.0, 0.0, 1.0, 2.0));
            CGContextRelease(context);
        }
        assert_eq!(pixels, [0xffff_0000, 0, 0xffff_0000, 0]);
    }

    #[test]
    fn saved_state_restores_the_transform() {
        crate::bootstrap();
        // SAFETY: a context over its own storage.
        unsafe {
            let context =
                CGBitmapContextCreate(std::ptr::null_mut(), 4, 4, 8, 16, std::ptr::null(), 1);
            CGContextSaveGState(context);
            CGContextScaleCTM(context, 2.0, 3.0);
            assert_eq!(CGContextGetCTM(context).d, 3.0);
            CGContextRestoreGState(context);
            assert_eq!(CGContextGetCTM(context), IDENTITY);
            let inverse = CGAffineTransformInvert(CGAffineTransformMakeScale(2.0, 4.0));
            assert_eq!(inverse.a, 0.5);
            assert_eq!(inverse.d, 0.25);
            CGContextRelease(context);
        }
    }

    /// The four pixels of a 2x2 premultiplied RGBA context, top row first.
    fn pixels_after(draw: impl FnOnce(CFTypeRef)) -> [[u8; 4]; 4] {
        crate::bootstrap();
        let mut pixels = [[0u8; 4]; 4];
        // SAFETY: two writable rows of two RGBA pixels.
        unsafe {
            let context =
                CGBitmapContextCreate(pixels.as_mut_ptr().cast(), 2, 2, 8, 8, std::ptr::null(), 1);
            draw(context);
            CGContextRelease(context);
        }
        pixels
    }

    fn red_tile(colored: bool) -> CFTypeRef {
        unsafe extern "C" fn draw(_: *mut c_void, context: CFTypeRef) {
            unsafe {
                CGContextSetRGBFillColor(context, 1.0, 0.0, 0.0, 1.0);
                CGContextFillRect(context, rect(0.0, 0.0, 1.0, 1.0));
            }
        }
        unsafe {
            crate::cgpaint::CGPatternCreate(
                std::ptr::null_mut(),
                rect(0.0, 0.0, 1.0, 1.0),
                IDENTITY,
                1.0,
                1.0,
                0,
                colored,
                &crate::cgpaint::PatternCallbacks::drawing(draw),
            )
        }
    }

    #[test]
    fn stencil_fill_and_stroke_use_their_own_pattern_bases() {
        use crate::graphics::*;
        let pixels = pixels_after(|context| unsafe {
            let stencil = red_tile(false);
            let gray = CGColorSpaceCreateDeviceGray();
            let rgb = CGColorSpaceCreateDeviceRGB();
            let fill = CGColorSpaceCreatePattern(gray);
            let stroke = CGColorSpaceCreatePattern(rgb);
            CGContextSetFillColorSpace(context, fill);
            CGContextSetStrokeColorSpace(context, stroke);
            for space in [gray, rgb, fill, stroke] {
                CGColorSpaceRelease(space);
            }
            CGContextSetFillPattern(context, stencil, [0.4, 1.0].as_ptr());
            CGContextSetStrokePattern(context, stencil, [0.0, 1.0, 0.0, 1.0].as_ptr());
            crate::cgpaint::CGPatternRelease(stencil);
            CGContextFillRect(context, rect(0.0, 0.0, 1.0, 2.0));
            CGContextMoveToPoint(context, 1.5, 0.0);
            CGContextAddLineToPoint(context, 1.5, 2.0);
            CGContextStrokePath(context);
        });
        let gray = [102, 102, 102, 255];
        let green = [0, 255, 0, 255];
        assert_eq!(pixels, [gray, green, gray, green]);
    }

    #[test]
    fn colored_pattern_composites_with_pattern_and_context_alpha() {
        let pixels = pixels_after(|context| unsafe {
            let pattern = red_tile(true);
            let space = crate::graphics::CGColorSpaceCreatePattern(std::ptr::null());
            CGContextSetFillColorSpace(context, space);
            CGContextSetAlpha(context, 0.5);
            CGContextSetFillPattern(context, pattern, &0.5);
            CGContextFillRect(context, rect(0.0, 0.0, 1.0, 2.0));
            CGContextSetFillPattern(context, pattern, &0.0);
            CGContextFillRect(context, rect(1.0, 0.0, 1.0, 2.0));
            crate::graphics::CGColorSpaceRelease(space);
            crate::cgpaint::CGPatternRelease(pattern);
        });
        for [left, right] in pixels.as_chunks::<2>().0 {
            assert!(left[3].abs_diff(64) <= 1);
            assert_eq!(*left, [left[3], 0, 0, left[3]]);
            assert_eq!(*right, [0; 4]);
        }
    }

    /// A path filled through the current path, which a fill consumes.
    #[test]
    fn a_filled_path_covers_its_pixels_and_is_consumed() {
        let pixels = pixels_after(|context| unsafe {
            CGContextSetRGBFillColor(context, 0.0, 0.0, 1.0, 1.0);
            CGContextMoveToPoint(context, 0.0, 0.0);
            CGContextAddLineToPoint(context, 2.0, 0.0);
            CGContextAddLineToPoint(context, 2.0, 1.0);
            CGContextAddLineToPoint(context, 0.0, 1.0);
            CGContextClosePath(context);
            CGContextFillPath(context);
            assert!(CGContextIsPathEmpty(context));
        });
        // The bottom row in user space is the second row in memory.
        assert_eq!(pixels, [[0; 4], [0; 4], [0, 0, 255, 255], [0, 0, 255, 255]]);
    }

    /// A clipped fill in a mode that ignores the source, or replaces the
    /// destination, still leaves everything outside the clip alone.
    #[test]
    fn a_clip_bounds_clear_and_copy_fills() {
        for (mode, inside) in [(16, [0u8; 4]), (17, [0, 0, 255, 255])] {
            let pixels = pixels_after(|context| unsafe {
                CGContextSetRGBFillColor(context, 1.0, 1.0, 1.0, 1.0);
                CGContextFillRect(context, rect(0.0, 0.0, 2.0, 2.0));
                CGContextClipToRect(context, rect(1.0, 0.0, 1.0, 2.0));
                CGContextSetBlendMode(context, mode);
                CGContextSetRGBFillColor(context, 0.0, 0.0, 1.0, 1.0);
                CGContextFillRect(context, rect(0.0, 0.0, 2.0, 2.0));
            });
            let white = [255u8; 4];
            assert_eq!(pixels, [white, inside, white, inside], "blend mode {mode}");
        }
    }

    /// A clip keeps drawing inside it, and restoring the state lifts it.
    #[test]
    fn a_clip_bounds_a_fill_until_restored() {
        let pixels = pixels_after(|context| unsafe {
            CGContextSaveGState(context);
            CGContextClipToRect(context, rect(1.0, 0.0, 1.0, 2.0));
            CGContextSetRGBFillColor(context, 1.0, 1.0, 1.0, 1.0);
            CGContextFillRect(context, rect(0.0, 0.0, 2.0, 2.0));
            assert_eq!(
                CGContextGetClipBoundingBox(context),
                rect(1.0, 0.0, 1.0, 2.0)
            );
            CGContextRestoreGState(context);
            CGContextSetRGBFillColor(context, 1.0, 0.0, 0.0, 1.0);
            CGContextFillRect(context, rect(0.0, 1.0, 1.0, 1.0));
        });
        assert_eq!(pixels, [[255, 0, 0, 255], [255; 4], [0; 4], [255; 4]]);
    }

    /// A line one unit wide, under a CTM that doubles it, covers a pixel either
    /// side of its centre.
    #[test]
    fn a_stroke_scales_its_width_with_the_ctm() {
        let pixels = pixels_after(|context| unsafe {
            CGContextScaleCTM(context, 2.0, 2.0);
            CGContextSetLineWidth(context, 1.0);
            CGContextSetRGBStrokeColor(context, 0.0, 1.0, 0.0, 1.0);
            CGContextMoveToPoint(context, 0.5, 0.0);
            CGContextAddLineToPoint(context, 0.5, 1.0);
            CGContextStrokePath(context);
        });
        assert_eq!(pixels, [[0, 255, 0, 255]; 4]);
    }

    /// Clearing leaves transparent black, whatever was under it.
    #[test]
    fn clear_rect_makes_pixels_transparent() {
        let pixels = pixels_after(|context| unsafe {
            CGContextSetRGBFillColor(context, 1.0, 1.0, 1.0, 1.0);
            CGContextFillRect(context, rect(0.0, 0.0, 2.0, 2.0));
            CGContextClearRect(context, rect(0.0, 0.0, 1.0, 2.0));
        });
        assert_eq!(pixels, [[0; 4], [255; 4], [0; 4], [255; 4]]);
    }

    /// A layer drawn back at its own size reproduces what was drawn into it.
    #[test]
    fn a_layer_draws_back_what_it_holds() {
        let pixels = pixels_after(|context| unsafe {
            let layer = crate::cgpaint::CGLayerCreateWithContext(
                context,
                NSSize {
                    width: 2.0,
                    height: 2.0,
                },
                std::ptr::null(),
            );
            let inner = crate::cgpaint::CGLayerGetContext(layer);
            CGContextSetRGBFillColor(inner, 0.0, 0.0, 1.0, 1.0);
            CGContextFillRect(inner, rect(0.0, 1.0, 2.0, 1.0));
            crate::cgpaint::CGContextDrawLayerAtPoint(context, NSPoint::default(), layer);
            crate::cgpaint::CGLayerRelease(layer);
        });
        assert_eq!(pixels, [[0, 0, 255, 255], [0, 0, 255, 255], [0; 4], [0; 4]]);
    }
}
