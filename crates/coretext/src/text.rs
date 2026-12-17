//! The parts of CoreText that lay out and draw text - framesetters, frames,
//! lines and runs.
//!
//! In this runtime the text layout engine and its `CTLine`/`CTParagraphStyle`
//! objects live in the AppKit crate, which is what draws them. This crate
//! cannot reach into those objects, and AppKit cannot build the `CTFrame`,
//! `CTFramesetter` or `CTRun` object model this header would need, so the
//! symbols Word imports are answered here as clean refusals: a creator returns
//! null, an accessor returns an empty value, and a drawer does nothing. That
//! keeps a guest from failing to bind the symbols without pretending to a
//! layout this runtime does not do.

use corefoundation::base::CFTypeRef;
use foundation::geometry::{NSPoint, NSRect, NSSize};

use crate::CFRange;

/// `CTFramesetterRef CTFramesetterCreateWithAttributedString(
/// CFAttributedStringRef)`.
pub unsafe extern "C" fn CTFramesetterCreateWithAttributedString(_string: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `CTFrameRef CTFramesetterCreateFrame(CTFramesetterRef, CFRange,
/// CGPathRef, CFDictionaryRef)`.
pub unsafe extern "C" fn CTFramesetterCreateFrame(
    _framesetter: CFTypeRef,
    _range: CFRange,
    _path: CFTypeRef,
    _attributes: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// `CGSize CTFramesetterSuggestFrameSizeWithConstraints(CTFramesetterRef,
/// CFRange, CFDictionaryRef, CGSize, CFRange *fitRange)`.
///
/// FIXME (ACCURACY): no frame is laid out, so the size is zero rather than a
/// measurement of the string.
pub unsafe extern "C" fn CTFramesetterSuggestFrameSizeWithConstraints(
    _framesetter: CFTypeRef,
    _range: CFRange,
    _attributes: CFTypeRef,
    _constraints: NSSize,
    fit_range: *mut CFRange,
) -> NSSize {
    if let Some(fit_range) = unsafe { fit_range.as_mut() } {
        *fit_range = CFRange {
            location: 0,
            length: 0,
        };
    }
    NSSize::default()
}

/// `CFArrayRef CTFrameGetLines(CTFrameRef)`.
pub unsafe extern "C" fn CTFrameGetLines(_frame: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `void CTFrameDraw(CTFrameRef, CGContextRef)`.
pub unsafe extern "C" fn CTFrameDraw(_frame: CFTypeRef, _context: CFTypeRef) {}

/// `CTLineRef CTLineCreateTruncatedLine(CTLineRef, double, CTLineTruncationType,
/// CTLineRef)`.
pub unsafe extern "C" fn CTLineCreateTruncatedLine(
    _line: CFTypeRef,
    _width: f64,
    _truncation: u32,
    _token: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// `CGRect CTLineGetBoundsWithOptions(CTLineRef, CTLineBoundsOptions)`.
///
/// FIXME (ACCURACY): the line's metrics belong to AppKit's object, so the
/// rectangle is empty rather than the line's real bounds.
pub unsafe extern "C" fn CTLineGetBoundsWithOptions(_line: CFTypeRef, _options: u64) -> NSRect {
    NSRect::default()
}

/// `CFArrayRef CTLineGetGlyphRuns(CTLineRef)`.
pub unsafe extern "C" fn CTLineGetGlyphRuns(_line: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `CFIndex CTRunGetGlyphCount(CTRunRef)`.
pub unsafe extern "C" fn CTRunGetGlyphCount(_run: CFTypeRef) -> isize {
    0
}

/// `CFDictionaryRef CTRunGetAttributes(CTRunRef)`.
pub unsafe extern "C" fn CTRunGetAttributes(_run: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `CTRunStatus CTRunGetStatus(CTRunRef)`. `kCTRunStatusNoStatus` is zero.
pub unsafe extern "C" fn CTRunGetStatus(_run: CFTypeRef) -> u32 {
    0
}

/// `CFRange CTRunGetStringRange(CTRunRef)`.
pub unsafe extern "C" fn CTRunGetStringRange(_run: CFTypeRef) -> CFRange {
    CFRange {
        location: 0,
        length: 0,
    }
}

/// `void CTRunGetAdvances(CTRunRef, CFRange, CGSize *)`.
pub unsafe extern "C" fn CTRunGetAdvances(
    _run: CFTypeRef,
    _range: CFRange,
    _advances: *mut NSSize,
) {
}

/// `void CTRunGetGlyphs(CTRunRef, CFRange, CGGlyph *)`.
pub unsafe extern "C" fn CTRunGetGlyphs(_run: CFTypeRef, _range: CFRange, _glyphs: *mut u16) {}

/// `void CTRunGetPositions(CTRunRef, CFRange, CGPoint *)`.
pub unsafe extern "C" fn CTRunGetPositions(
    _run: CFTypeRef,
    _range: CFRange,
    _positions: *mut NSPoint,
) {
}

/// `void CTRunGetStringIndices(CTRunRef, CFRange, CFIndex *)`.
pub unsafe extern "C" fn CTRunGetStringIndices(
    _run: CFTypeRef,
    _range: CFRange,
    _indices: *mut isize,
) {
}

/// `const CFIndex *CTRunGetStringIndicesPtr(CTRunRef)`.
pub unsafe extern "C" fn CTRunGetStringIndicesPtr(_run: CFTypeRef) -> *const isize {
    std::ptr::null()
}
