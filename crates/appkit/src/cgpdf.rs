//! PDF: the document and page objects CoreGraphics hands back, and the context
//! that draws one.
//!
//! A `CGPDFDocument` is built from a data provider: its page count and page
//! boxes come from the document's own catalogue, of which the shared reader
//! parses one page. Drawing a page needs the whole PDF imaging model, which is
//! not implemented; there is no PDF writer either, so `CGPDFContextCreate`
//! answers NULL and `CGContextDrawPDFPage` draws nothing.

#![allow(non_snake_case)]

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use foundation::geometry::{NSPoint, NSRect, NSSize};

use crate::cgcontext::{CGAffineTransform, IDENTITY};

/// The page count of every document accepted here: the reader parses only the
/// first page.
const PAGE_COUNT: usize = 1;
/// Apple numbers PDF pages from one.
const FIRST_PAGE_NUMBER: usize = 1;

/// `CGPDFBox` values.
const MEDIA_BOX: i32 = 0;
const CROP_BOX: i32 = 1;
const BLEED_BOX: i32 = 2;
const TRIM_BOX: i32 = 3;
const ART_BOX: i32 = 4;

const RIGHT_ANGLE: i32 = 90;
const FULL_TURN: i32 = 360;

#[repr(C)]
struct Document {
    isa: *const c_void,
    /// Kept for the document's life; the page's bytes live in its provider.
    provider: CFTypeRef,
    /// The one page. The document owns this reference and hands it out
    /// without an extra retain, as CoreGraphics documents.
    page: CFTypeRef,
}

#[repr(C)]
struct Page {
    isa: *const c_void,
    width: f64,
    height: f64,
}

fn install() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let document =
            corefoundation::base::register(c"__CGPDFDocument", None, size_of::<Document>(), true);
        document.replace_method(
            objc::sel::get("dealloc"),
            document_dealloc as *const c_void,
            c"v16@0:8",
        );
        let page = corefoundation::base::register(c"__CGPDFPage", None, size_of::<Page>(), true);
        page.replace_method(
            objc::sel::get("dealloc"),
            page_dealloc as *const c_void,
            c"v16@0:8",
        );
    });
}

unsafe extern "C" fn document_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    // SAFETY: `-dealloc` of a `__CGPDFDocument`, whose body is `Document`.
    unsafe {
        let document = &mut *(receiver as *mut Document);
        for object in [document.page, document.provider] {
            if !object.is_null() {
                corefoundation::api::CFRelease(object);
            }
        }
        document.page = std::ptr::null();
        document.provider = std::ptr::null();
        objc::arc::finalize(receiver);
    }
}

unsafe extern "C" fn page_dealloc(receiver: objc::object::Id, _sel: objc::sel::Sel) {
    objc::arc::finalize(receiver);
}

fn document_of<'a>(document: CFTypeRef) -> Option<&'a Document> {
    install();
    let class = objc::class::lookup(c"__CGPDFDocument")?;
    // SAFETY: null or an object a guest received from this runtime.
    if document.is_null() || !unsafe { corefoundation::base::is_kind_of(document, class) } {
        return None;
    }
    // SAFETY: checked to be a `__CGPDFDocument`, whose body is `Document`.
    Some(unsafe { &*(document as *const Document) })
}

fn page_of<'a>(page: CFTypeRef) -> Option<&'a Page> {
    install();
    let class = objc::class::lookup(c"__CGPDFPage")?;
    // SAFETY: null or an object a guest received from this runtime.
    if page.is_null() || !unsafe { corefoundation::base::is_kind_of(page, class) } {
        return None;
    }
    // SAFETY: checked to be a `__CGPDFPage`, whose body is `Page`.
    Some(unsafe { &*(page as *const Page) })
}

/// `CGPDFDocumentRef CGPDFDocumentCreateWithProvider(CGDataProviderRef)`:
/// NULL for a provider this runtime did not make, or bytes the PDF reader
/// refuses, as CoreGraphics returns NULL for a corrupt document.
pub unsafe extern "C" fn CGPDFDocumentCreateWithProvider(provider: CFTypeRef) -> CFTypeRef {
    install();
    let Some(bytes) = crate::graphics::provider_bytes(provider) else {
        return std::ptr::null();
    };
    let Some((width, height)) = crate::pdf::page_size(bytes) else {
        return std::ptr::null();
    };
    let document_class = objc::class::lookup(c"__CGPDFDocument").expect("just installed");
    let page_class = objc::class::lookup(c"__CGPDFPage").expect("just installed");
    // SAFETY: both classes were registered above with these layouts.
    let (document, page) = unsafe {
        (
            corefoundation::base::allocate::<Document>(document_class),
            corefoundation::base::allocate::<Page>(page_class),
        )
    };
    // SAFETY: fresh allocations; the provider is live and retained for the
    // document's life, and the document owns the page.
    unsafe {
        (*page).width = width;
        (*page).height = height;
        (*document).provider = corefoundation::api::CFRetain(provider);
        (*document).page = page as CFTypeRef;
    }
    document as CFTypeRef
}

/// `size_t CGPDFDocumentGetNumberOfPages(CGPDFDocumentRef)`
pub unsafe extern "C" fn CGPDFDocumentGetNumberOfPages(document: CFTypeRef) -> usize {
    document_of(document).map_or(0, |_| PAGE_COUNT)
}

/// `CGPDFPageRef CGPDFDocumentGetPage(CGPDFDocumentRef, size_t pageNumber)`:
/// the page is retained by the document, and page numbers start at one.
pub unsafe extern "C" fn CGPDFDocumentGetPage(
    document: CFTypeRef,
    page_number: usize,
) -> CFTypeRef {
    let Some(document) = document_of(document) else {
        return std::ptr::null();
    };
    match page_number {
        FIRST_PAGE_NUMBER => document.page,
        _ => std::ptr::null(),
    }
}

pub unsafe extern "C" fn CGPDFDocumentRetain(document: CFTypeRef) -> CFTypeRef {
    match document.is_null() {
        true => document,
        // SAFETY: a document the caller holds.
        false => unsafe { corefoundation::api::CFRetain(document) },
    }
}

pub unsafe extern "C" fn CGPDFDocumentRelease(document: CFTypeRef) {
    if !document.is_null() {
        // SAFETY: a reference the caller owns.
        unsafe { corefoundation::api::CFRelease(document) };
    }
}

/// The page's box. PDF defines every box a page omits as its media box; only
/// the media box is parsed here.
fn box_rect(page: &Page, kind: i32) -> NSRect {
    // FIXME (ACCURACY): `pdf::page_size` gives only the MediaBox size, so the
    // box's lower-left corner is taken as the origin.
    let media = NSRect {
        origin: NSPoint::default(),
        size: NSSize {
            width: page.width,
            height: page.height,
        },
    };
    match kind {
        MEDIA_BOX | CROP_BOX | BLEED_BOX | TRIM_BOX | ART_BOX => media,
        _ => NSRect::default(),
    }
}

/// `CGRect CGPDFPageGetBoxRect(CGPDFPageRef, CGPDFBox)`
pub unsafe extern "C" fn CGPDFPageGetBoxRect(page: CFTypeRef, kind: i32) -> NSRect {
    page_of(page).map_or(NSRect::default(), |page| box_rect(page, kind))
}

/// `CGAffineTransform CGPDFPageGetDrawingTransform(CGPDFPageRef page,
/// CGPDFBox box, CGRect rect, int rotate, bool preserveAspectRatio)`
///
/// Rotates clockwise in Quartz's y-up space; a rotation that is not a
/// multiple of 90 leaves the identity transform, as does a null page.
pub unsafe extern "C" fn CGPDFPageGetDrawingTransform(
    page: CFTypeRef,
    kind: i32,
    rect: NSRect,
    rotate: i32,
    preserve_aspect_ratio: bool,
) -> CGAffineTransform {
    let Some(page) = page_of(page) else {
        return IDENTITY;
    };
    let turns = rotate.rem_euclid(FULL_TURN);
    if turns % RIGHT_ANGLE != 0 {
        return IDENTITY;
    }
    let source = box_rect(page, kind);
    let (width, height) = (source.size.width, source.size.height);
    if width <= 0.0 || height <= 0.0 || rect.size.width <= 0.0 || rect.size.height <= 0.0 {
        return IDENTITY;
    }
    // Clockwise quarter turns in y-up coordinates.
    let (a, b, c, d) = match turns / RIGHT_ANGLE {
        0 => (1.0, 0.0, 0.0, 1.0),
        1 => (0.0, -1.0, 1.0, 0.0),
        2 => (-1.0, 0.0, 0.0, -1.0),
        _ => (0.0, 1.0, -1.0, 0.0),
    };
    let rotation = CGAffineTransform {
        a,
        b,
        c,
        d,
        ..IDENTITY
    };
    // Rotate the box's corners to find the rotated extent and where its
    // lower-left corner lands.
    let corners = [
        rotation.apply(0.0, 0.0),
        rotation.apply(width, 0.0),
        rotation.apply(0.0, height),
        rotation.apply(width, height),
    ];
    let [min_x, min_y, max_x, max_y] = corners.iter().fold(
        [f64::MAX, f64::MAX, f64::MIN, f64::MIN],
        |[lx, ly, hx, hy], &(x, y)| [lx.min(x), ly.min(y), hx.max(x), hy.max(y)],
    );
    let (rotated_width, rotated_height) = (max_x - min_x, max_y - min_y);
    let (sx, sy) = match preserve_aspect_ratio {
        true => {
            let scale = (rect.size.width / rotated_width).min(rect.size.height / rotated_height);
            (scale, scale)
        }
        false => (
            rect.size.width / rotated_width,
            rect.size.height / rotated_height,
        ),
    };
    let tx = rect.origin.x + (rect.size.width - rotated_width * sx) / 2.0;
    let ty = rect.origin.y + (rect.size.height - rotated_height * sy) / 2.0;
    let to_origin = CGAffineTransform {
        tx: -source.origin.x,
        ty: -source.origin.y,
        ..IDENTITY
    };
    let align_rotated = CGAffineTransform {
        tx: -min_x,
        ty: -min_y,
        ..IDENTITY
    };
    let scale = CGAffineTransform {
        a: sx,
        d: sy,
        ..IDENTITY
    };
    let to_rect = CGAffineTransform { tx, ty, ..IDENTITY };
    to_origin
        .then(rotation)
        .then(align_rotated)
        .then(scale)
        .then(to_rect)
}

/// `int CGPDFPageGetRotationAngle(CGPDFPageRef)`: `/Rotate` is not read, so
/// every page here has none.
pub unsafe extern "C" fn CGPDFPageGetRotationAngle(_page: CFTypeRef) -> i32 {
    0
}

pub unsafe extern "C" fn CGPDFPageRetain(page: CFTypeRef) -> CFTypeRef {
    match page.is_null() {
        true => page,
        // SAFETY: a page the caller holds.
        false => unsafe { corefoundation::api::CFRetain(page) },
    }
}

pub unsafe extern "C" fn CGPDFPageRelease(page: CFTypeRef) {
    if !page.is_null() {
        // SAFETY: a reference the caller owns.
        unsafe { corefoundation::api::CFRelease(page) };
    }
}

/// `CGContextRef CGPDFContextCreate(CGDataConsumerRef, const CGRect *,
/// CFDictionaryRef)`: NULL - there is no PDF writer here, the same answer
/// `CGPDFContextCreateWithURL` gives.
pub unsafe extern "C" fn CGPDFContextCreate(
    _consumer: CFTypeRef,
    _media_box: *const NSRect,
    _auxiliary_info: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// `void CGPDFContextBeginPage(CGContextRef, CFDictionaryRef)`: nothing can
/// create a PDF context here, so this can only be given NULL.
pub unsafe extern "C" fn CGPDFContextBeginPage(_context: CFTypeRef, _page_info: CFTypeRef) {}

/// `void CGPDFContextEndPage(CGContextRef)`: as [`CGPDFContextBeginPage`].
pub unsafe extern "C" fn CGPDFContextEndPage(_context: CFTypeRef) {}

/// `void CGPDFContextClose(CGContextRef)`: as [`CGPDFContextBeginPage`].
pub unsafe extern "C" fn CGPDFContextClose(_context: CFTypeRef) {}

/// `void CGPDFContextAddDestinationAtPoint(CGContextRef, CFStringRef,
/// CGPoint)`: as [`CGPDFContextBeginPage`].
pub unsafe extern "C" fn CGPDFContextAddDestinationAtPoint(
    _context: CFTypeRef,
    _name: CFTypeRef,
    _point: NSPoint,
) {
}

/// `void CGPDFContextSetDestinationForRect(CGContextRef, CFStringRef,
/// CGRect)`: as [`CGPDFContextBeginPage`].
pub unsafe extern "C" fn CGPDFContextSetDestinationForRect(
    _context: CFTypeRef,
    _name: CFTypeRef,
    _rect: NSRect,
) {
}

/// `void CGPDFContextSetURLForRect(CGContextRef, CFURLRef, CGRect)`: as
/// [`CGPDFContextBeginPage`].
pub unsafe extern "C" fn CGPDFContextSetURLForRect(
    _context: CFTypeRef,
    _url: CFTypeRef,
    _rect: NSRect,
) {
}

/// `void CGContextDrawPDFPage(CGContextRef, CGPDFPageRef)`: draws nothing.
///
/// The PDF imaging model is not implemented; a blank page is this runtime's
/// refusal, rather than filling white or guessing at the page's text and
/// images.
pub unsafe extern "C" fn CGContextDrawPDFPage(_context: CFTypeRef, _page: CFTypeRef) {}

exports::exports! {
    functions {
        "CGPDFDocumentCreateWithProvider" => CGPDFDocumentCreateWithProvider,
        "CGPDFDocumentGetNumberOfPages" => CGPDFDocumentGetNumberOfPages,
        "CGPDFDocumentGetPage" => CGPDFDocumentGetPage,
        "CGPDFDocumentRetain" => CGPDFDocumentRetain,
        "CGPDFDocumentRelease" => CGPDFDocumentRelease,
        "CGPDFPageGetBoxRect" => CGPDFPageGetBoxRect,
        "CGPDFPageGetDrawingTransform" => CGPDFPageGetDrawingTransform,
        "CGPDFPageGetRotationAngle" => CGPDFPageGetRotationAngle,
        "CGPDFPageRetain" => CGPDFPageRetain,
        "CGPDFPageRelease" => CGPDFPageRelease,
        "CGPDFContextCreate" => CGPDFContextCreate,
        "CGPDFContextBeginPage" => CGPDFContextBeginPage,
        "CGPDFContextEndPage" => CGPDFContextEndPage,
        "CGPDFContextClose" => CGPDFContextClose,
        "CGPDFContextAddDestinationAtPoint" => CGPDFContextAddDestinationAtPoint,
        "CGPDFContextSetDestinationForRect" => CGPDFContextSetDestinationForRect,
        "CGPDFContextSetURLForRect" => CGPDFContextSetURLForRect,
        "CGContextDrawPDFPage" => CGContextDrawPDFPage,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal one-page PDF with the media box the geometry tests use.
    const ONE_PAGE_PDF: &[u8] = b"%PDF-1.3\n\
        1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n\
        2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 100] >>\nendobj\n\
        3 0 obj\n<< /Type /Page /Parent 2 0 R /Resources << >> >>\nendobj\n\
        trailer\n<< /Root 1 0 R >>\n%%EOF\n";

    fn document_over(bytes: &'static [u8]) -> CFTypeRef {
        crate::bootstrap();
        // SAFETY: `bytes` is live for the process, the provider does not free
        // it, and the document retains the provider.
        unsafe {
            let provider = crate::graphics::CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                bytes.as_ptr().cast(),
                bytes.len(),
                None,
            );
            let document = CGPDFDocumentCreateWithProvider(provider);
            crate::graphics::CGDataProviderRelease(provider);
            document
        }
    }

    fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
        NSRect {
            origin: NSPoint { x, y },
            size: NSSize { width, height },
        }
    }

    #[test]
    fn document_and_page_report_the_media_box() {
        let document = document_over(ONE_PAGE_PDF);
        assert!(!document.is_null());
        // SAFETY: the live document and page references.
        unsafe {
            assert_eq!(CGPDFDocumentGetNumberOfPages(document), 1);
            let page = CGPDFDocumentGetPage(document, 1);
            assert!(!page.is_null());
            let media = CGPDFPageGetBoxRect(page, MEDIA_BOX);
            assert_eq!(media, rect(0.0, 0.0, 200.0, 100.0));
            for kind in [CROP_BOX, BLEED_BOX, TRIM_BOX, ART_BOX] {
                assert_eq!(CGPDFPageGetBoxRect(page, kind), media);
            }
            assert_eq!(CGPDFPageGetRotationAngle(page), 0);
            let retained_page = CGPDFPageRetain(page);
            assert_eq!(retained_page, page);
            CGPDFPageRelease(retained_page);
            let retained_document = CGPDFDocumentRetain(document);
            assert_eq!(retained_document, document);
            CGPDFDocumentRelease(retained_document);
            CGPDFDocumentRelease(document);
        }
    }

    #[test]
    fn pages_outside_the_document_are_null() {
        let document = document_over(ONE_PAGE_PDF);
        // SAFETY: the live document reference.
        unsafe {
            assert!(CGPDFDocumentGetPage(document, 0).is_null());
            assert!(CGPDFDocumentGetPage(document, 2).is_null());
            CGPDFDocumentRelease(document);
        }
    }

    #[test]
    fn preserve_aspect_ratio_centres_the_page_in_the_rect() {
        let document = document_over(ONE_PAGE_PDF);
        // SAFETY: the live document and page references.
        unsafe {
            let page = CGPDFDocumentGetPage(document, 1);
            let transform = CGPDFPageGetDrawingTransform(
                page,
                MEDIA_BOX,
                rect(0.0, 0.0, 100.0, 100.0),
                0,
                true,
            );
            // 200x100 scales by 0.5 to 100x50 and is centred vertically.
            let (x0, y0) = transform.apply(0.0, 0.0);
            let (x1, y1) = transform.apply(200.0, 100.0);
            assert!((x0 - 0.0).abs() < 1e-9);
            assert!((x1 - 100.0).abs() < 1e-9);
            assert!((y0 - 25.0).abs() < 1e-9);
            assert!((y1 - 75.0).abs() < 1e-9);
            CGPDFDocumentRelease(document);
        }
    }

    #[test]
    fn quarter_turns_rotate_clockwise_and_refuse_other_angles() {
        let document = document_over(ONE_PAGE_PDF);
        // SAFETY: the live document and page references.
        unsafe {
            let page = CGPDFDocumentGetPage(document, 1);
            let target = rect(0.0, 0.0, 100.0, 100.0);
            let transform = CGPDFPageGetDrawingTransform(page, MEDIA_BOX, target, 90, true);
            // 200x100 rotated clockwise is 100x200, scaled by 0.5 to 50x100.
            let (x, y) = transform.apply(0.0, 0.0);
            assert!((x - 25.0).abs() < 1e-9 && (y - 100.0).abs() < 1e-9);
            let (x, y) = transform.apply(200.0, 0.0);
            assert!((x - 25.0).abs() < 1e-9 && y.abs() < 1e-9);
            let (x, y) = transform.apply(0.0, 100.0);
            assert!((x - 75.0).abs() < 1e-9 && (y - 100.0).abs() < 1e-9);
            let (x, y) = transform.apply(200.0, 100.0);
            assert!((x - 75.0).abs() < 1e-9 && y.abs() < 1e-9);
            assert_eq!(
                CGPDFPageGetDrawingTransform(page, MEDIA_BOX, target, 45, true),
                IDENTITY
            );
            CGPDFDocumentRelease(document);
        }
    }

    #[test]
    fn invalid_providers_and_corrupt_documents_are_refused() {
        crate::bootstrap();
        // SAFETY: null and a short-lived provider over static corrupt bytes.
        unsafe {
            assert!(CGPDFDocumentCreateWithProvider(std::ptr::null()).is_null());
            let corrupt = b"%PDF-1.3\nnot a document\n";
            let provider = crate::graphics::CGDataProviderCreateWithData(
                std::ptr::null_mut(),
                corrupt.as_ptr().cast(),
                corrupt.len(),
                None,
            );
            assert!(CGPDFDocumentCreateWithProvider(provider).is_null());
            crate::graphics::CGDataProviderRelease(provider);
            assert_eq!(CGPDFDocumentGetNumberOfPages(std::ptr::null()), 0);
            assert!(CGPDFDocumentGetPage(std::ptr::null(), 1).is_null());
            assert_eq!(
                CGPDFPageGetBoxRect(std::ptr::null(), MEDIA_BOX),
                NSRect::default()
            );
            assert_eq!(
                CGPDFPageGetDrawingTransform(
                    std::ptr::null(),
                    MEDIA_BOX,
                    rect(0.0, 0.0, 100.0, 100.0),
                    0,
                    true
                ),
                IDENTITY
            );
        }
    }

    #[test]
    fn pdf_context_create_answers_null() {
        // SAFETY: the call reads no pointers and no PDF context exists.
        unsafe {
            assert!(
                CGPDFContextCreate(std::ptr::null(), std::ptr::null(), std::ptr::null()).is_null()
            );
        }
    }
}
