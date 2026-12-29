//! PrintCore object types, CoreFoundation boxing, defaults and geometry helpers.

use std::ffi::CStr;
use std::sync::OnceLock;

use corefoundation::base::CFTypeRef;
use corefoundation::boxed;
use corefoundation::callbacks::Policy;
use objc::class::Class;

use crate::cf::{self, Retained};

use super::types::{
    K_PM_LANDSCAPE, K_PM_PORTRAIT, K_PM_REVERSE_LANDSCAPE, K_PM_REVERSE_PORTRAIT, OSStatus,
    PARAM_ERR, PMPaperMargins, PMRect, PMResolution,
};

pub(crate) const DEFAULT_PRINTER_ID: &str = "com.apple.rosemary.virtual_printer";
pub(crate) const LETTER_ID: &str = "com.apple.paper.letter";
pub(crate) const LETTER_NAME: &str = "US Letter";
pub(crate) const LETTER_WIDTH: f64 = 612.0;
pub(crate) const LETTER_HEIGHT: f64 = 792.0;
pub(crate) const A4_ID: &str = "com.apple.paper.a4";
pub(crate) const A4_NAME: &str = "A4";
pub(crate) const A4_WIDTH: f64 = 595.275_590_551_181_2;
pub(crate) const A4_HEIGHT: f64 = 841.889_763_779_527_7;
pub(crate) const DEFAULT_RESOLUTION: f64 = 300.0;
pub(crate) const DEFAULT_LAST_PAGE: u32 = 0x7fff_ffff;

pub(crate) struct PageFormat {
    pub paper: Retained,
    pub orientation: u16,
    pub scale: f64,
    pub extended_data: Vec<(u32, Vec<u8>)>,
}

pub(crate) struct Paper {
    pub printer_id: Retained,
    pub id: Retained,
    pub name: Retained,
    pub width: f64,
    pub height: f64,
    pub margins: PMPaperMargins,
}

pub(crate) struct Printer {
    pub id: Retained,
    pub paper_list: Retained,
    pub resolution: PMResolution,
}

pub(crate) struct PrintSettings {
    pub copies: u32,
    pub first_page: u32,
    pub last_page: u32,
    pub job_name: Retained,
    pub destination_type: u16,
    pub destination_format: Retained,
    pub destination_location: Retained,
}

pub(crate) struct Session {
    pub current_printer: Retained,
    pub doc_settings: Retained,
    pub doc_page_format: Retained,
    pub cg_context: Retained,
    pub page_frame: Option<PMRect>,
    pub error: i32,
    pub document_started: bool,
    pub page_started: bool,
}

fn class_of<T: 'static>(name: &'static CStr, cell: &'static OnceLock<usize>) -> &'static Class {
    let pointer = *cell.get_or_init(|| {
        corefoundation::bootstrap();
        objc::class::ptr(boxed::register::<T>(name, None, false)) as usize
    });
    // SAFETY: a class registered once and owned by the ObjC runtime for the process lifetime.
    unsafe { &*(pointer as *const Class) }
}

pub(crate) fn page_format_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    class_of::<PageFormat>(c"__PMPageFormat", &CLASS)
}

pub(crate) fn paper_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    class_of::<Paper>(c"__PMPaper", &CLASS)
}

pub(crate) fn printer_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    class_of::<Printer>(c"__PMPrinter", &CLASS)
}

pub(crate) fn print_settings_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    class_of::<PrintSettings>(c"__PMPrintSettings", &CLASS)
}

pub(crate) fn session_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    class_of::<Session>(c"__PMPrintSession", &CLASS)
}

// SAFETY: each accessor is called with a live object of its class or null.
pub(crate) unsafe fn page_format<'a>(pointer: CFTypeRef) -> Option<&'a mut PageFormat> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller passes a live CoreFoundation object; wrong types answer None.
    unsafe { boxed::contents::<PageFormat>(pointer, page_format_class()) }
}

pub(crate) unsafe fn paper<'a>(pointer: CFTypeRef) -> Option<&'a mut Paper> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller passes a live CoreFoundation object; wrong types answer None.
    unsafe { boxed::contents::<Paper>(pointer, paper_class()) }
}

pub(crate) unsafe fn printer<'a>(pointer: CFTypeRef) -> Option<&'a mut Printer> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller passes a live CoreFoundation object; wrong types answer None.
    unsafe { boxed::contents::<Printer>(pointer, printer_class()) }
}

pub(crate) unsafe fn print_settings<'a>(pointer: CFTypeRef) -> Option<&'a mut PrintSettings> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller passes a live CoreFoundation object; wrong types answer None.
    unsafe { boxed::contents::<PrintSettings>(pointer, print_settings_class()) }
}

pub(crate) unsafe fn session<'a>(pointer: CFTypeRef) -> Option<&'a mut Session> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: the caller passes a live CoreFoundation object; wrong types answer None.
    unsafe { boxed::contents::<Session>(pointer, session_class()) }
}

pub(crate) fn make_paper(
    printer_id: CFTypeRef,
    id: &str,
    name: &str,
    width: f64,
    height: f64,
    margins: PMPaperMargins,
) -> Retained {
    let paper = Paper {
        printer_id: Retained::retain(printer_id),
        id: cf::cf_string(id),
        name: cf::cf_string(name),
        width,
        height,
        margins,
    };
    Retained::new(boxed::make::<Paper>(paper_class(), paper))
}

pub(crate) fn make_custom_paper(
    printer_id: CFTypeRef,
    id: CFTypeRef,
    name: CFTypeRef,
    width: f64,
    height: f64,
    margins: PMPaperMargins,
) -> Retained {
    let id = if id.is_null() {
        cf::cf_string("com.apple.rosemary.custom")
    } else {
        Retained::retain(id)
    };
    let name = if name.is_null() {
        cf::cf_string("Custom Paper")
    } else {
        Retained::retain(name)
    };
    let paper = Paper {
        printer_id: Retained::retain(printer_id),
        id,
        name,
        width,
        height,
        margins,
    };
    Retained::new(boxed::make::<Paper>(paper_class(), paper))
}

pub(crate) fn make_default_letter_paper() -> Retained {
    let default_id = cf::cf_string(DEFAULT_PRINTER_ID);
    make_paper(
        default_id.as_ptr(),
        LETTER_ID,
        LETTER_NAME,
        LETTER_WIDTH,
        LETTER_HEIGHT,
        PMPaperMargins::ZERO,
    )
}

pub(crate) fn make_page_format_with_paper(paper: CFTypeRef) -> Retained {
    let page_format = PageFormat {
        paper: Retained::retain(paper),
        orientation: K_PM_PORTRAIT,
        scale: 100.0,
        extended_data: Vec::new(),
    };
    Retained::new(boxed::make::<PageFormat>(page_format_class(), page_format))
}

pub(crate) fn make_default_page_format(printer_id: Option<CFTypeRef>) -> Retained {
    let paper = match printer_id {
        Some(printer_id) if !printer_id.is_null() => make_paper(
            printer_id,
            LETTER_ID,
            LETTER_NAME,
            LETTER_WIDTH,
            LETTER_HEIGHT,
            PMPaperMargins::ZERO,
        ),
        _ => make_default_letter_paper(),
    };
    make_page_format_with_paper(paper.as_ptr())
}

pub(crate) fn make_default_print_settings() -> Retained {
    let settings = PrintSettings {
        copies: 1,
        first_page: 1,
        last_page: DEFAULT_LAST_PAGE,
        job_name: Retained::null(),
        destination_type: super::types::K_PM_DESTINATION_PRINTER,
        destination_format: Retained::null(),
        destination_location: Retained::null(),
    };
    Retained::new(boxed::make::<PrintSettings>(
        print_settings_class(),
        settings,
    ))
}

pub(crate) fn make_default_printer() -> Retained {
    let printer = Printer {
        id: cf::cf_string(DEFAULT_PRINTER_ID),
        paper_list: Retained::null(),
        resolution: PMResolution {
            h_res: DEFAULT_RESOLUTION,
            v_res: DEFAULT_RESOLUTION,
        },
    };
    Retained::new(boxed::make::<Printer>(printer_class(), printer))
}

pub(crate) fn make_printer_from_id(id: CFTypeRef) -> Retained {
    let printer = Printer {
        id: Retained::retain(id),
        paper_list: Retained::null(),
        resolution: PMResolution {
            h_res: DEFAULT_RESOLUTION,
            v_res: DEFAULT_RESOLUTION,
        },
    };
    Retained::new(boxed::make::<Printer>(printer_class(), printer))
}

pub(crate) fn make_session() -> Retained {
    let session = Session {
        current_printer: make_default_printer(),
        doc_settings: Retained::null(),
        doc_page_format: Retained::null(),
        cg_context: Retained::null(),
        page_frame: None,
        error: super::types::NO_ERR,
        document_started: false,
        page_started: false,
    };
    Retained::new(boxed::make::<Session>(session_class(), session))
}

pub(crate) fn default_paper_list(printer_id: CFTypeRef) -> Retained {
    let letter = make_paper(
        printer_id,
        LETTER_ID,
        LETTER_NAME,
        LETTER_WIDTH,
        LETTER_HEIGHT,
        PMPaperMargins::ZERO,
    );
    let a4 = make_paper(
        printer_id,
        A4_ID,
        A4_NAME,
        A4_WIDTH,
        A4_HEIGHT,
        PMPaperMargins::ZERO,
    );
    let values = [letter.as_ptr(), a4.as_ptr()];
    let array =
        corefoundation::collections::new_array(&values, Policy::from_type_callbacks(), false);
    Retained::new(array)
}

pub(crate) unsafe extern "C" fn PMRetain(object: CFTypeRef) -> OSStatus {
    if object.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: the caller passes a live CoreFoundation object; retain +1 is
    // reported as `noErr`, as PrintCore's `PMRetain` does.
    unsafe { corefoundation::api::CFRetain(object) };
    super::types::NO_ERR
}

pub(crate) unsafe extern "C" fn PMRelease(object: CFTypeRef) -> OSStatus {
    if !object.is_null() {
        // SAFETY: the caller releases a reference it owns.
        unsafe { corefoundation::api::CFRelease(object) };
    }
    super::types::NO_ERR
}

fn is_landscape(orientation: u16) -> bool {
    matches!(orientation, K_PM_LANDSCAPE | K_PM_REVERSE_LANDSCAPE)
}

fn oriented_dimensions(paper: &Paper, orientation: u16) -> (f64, f64) {
    if is_landscape(orientation) {
        (paper.height, paper.width)
    } else {
        (paper.width, paper.height)
    }
}

pub(crate) fn unadjusted_paper_rect(paper: &Paper) -> PMRect {
    PMRect {
        top: 0.0,
        left: 0.0,
        bottom: paper.height,
        right: paper.width,
    }
}

pub(crate) fn unadjusted_page_rect(paper: &Paper) -> PMRect {
    let top = paper.margins.top.max(0.0);
    let left = paper.margins.left.max(0.0);
    PMRect {
        top,
        left,
        bottom: (paper.height - paper.margins.bottom.max(0.0)).max(top),
        right: (paper.width - paper.margins.right.max(0.0)).max(left),
    }
}

pub(crate) fn adjusted_paper_rect(paper: &Paper, orientation: u16) -> PMRect {
    let (width, height) = oriented_dimensions(paper, orientation);
    PMRect {
        top: 0.0,
        left: 0.0,
        bottom: height,
        right: width,
    }
}

/// Rotate the sheet margins into the oriented page coordinate system.
///
/// Each orientation is a counterclockwise quarter-turn of the previous one:
/// landscape is one turn, reverse portrait two, reverse landscape three.
fn oriented_margins(margins: PMPaperMargins, orientation: u16) -> PMPaperMargins {
    let top = margins.top.max(0.0);
    let bottom = margins.bottom.max(0.0);
    let left = margins.left.max(0.0);
    let right = margins.right.max(0.0);
    match orientation {
        K_PM_PORTRAIT => PMPaperMargins {
            top,
            bottom,
            left,
            right,
        },
        K_PM_LANDSCAPE => PMPaperMargins {
            top: right,
            bottom: left,
            left: top,
            right: bottom,
        },
        K_PM_REVERSE_PORTRAIT => PMPaperMargins {
            top: bottom,
            bottom: top,
            left: right,
            right: left,
        },
        K_PM_REVERSE_LANDSCAPE => PMPaperMargins {
            top: left,
            bottom: right,
            left: bottom,
            right: top,
        },
        _ => PMPaperMargins::ZERO,
    }
}

pub(crate) fn adjusted_page_rect(paper: &Paper, orientation: u16) -> PMRect {
    let (width, height) = oriented_dimensions(paper, orientation);
    let margins = oriented_margins(paper.margins, orientation);
    let top = margins.top.min(height);
    let left = margins.left.min(width);
    PMRect {
        top,
        left,
        bottom: (height - margins.bottom).max(top),
        right: (width - margins.right).max(left),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjusted_page_rect_rotates_asymmetric_margins_for_all_orientations() {
        let margins = PMPaperMargins {
            top: 10.0,
            bottom: 20.0,
            left: 30.0,
            right: 40.0,
        };
        let paper = Paper {
            printer_id: Retained::null(),
            id: Retained::null(),
            name: Retained::null(),
            width: 500.0,
            height: 700.0,
            margins,
        };
        let cases = [
            (
                K_PM_PORTRAIT,
                PMRect {
                    top: 10.0,
                    left: 30.0,
                    bottom: 680.0,
                    right: 460.0,
                },
            ),
            (
                K_PM_LANDSCAPE,
                PMRect {
                    top: 40.0,
                    left: 10.0,
                    bottom: 470.0,
                    right: 680.0,
                },
            ),
            (
                K_PM_REVERSE_PORTRAIT,
                PMRect {
                    top: 20.0,
                    left: 40.0,
                    bottom: 690.0,
                    right: 470.0,
                },
            ),
            (
                K_PM_REVERSE_LANDSCAPE,
                PMRect {
                    top: 30.0,
                    left: 20.0,
                    bottom: 460.0,
                    right: 690.0,
                },
            ),
        ];
        for (orientation, expected) in cases {
            assert_eq!(
                adjusted_page_rect(&paper, orientation),
                expected,
                "orientation {orientation}"
            );
        }
        assert_ne!(
            adjusted_page_rect(&paper, K_PM_PORTRAIT),
            adjusted_page_rect(&paper, K_PM_REVERSE_PORTRAIT)
        );
        assert_ne!(
            adjusted_page_rect(&paper, K_PM_LANDSCAPE),
            adjusted_page_rect(&paper, K_PM_REVERSE_LANDSCAPE)
        );
        assert_eq!(
            adjusted_paper_rect(&paper, K_PM_PORTRAIT),
            adjusted_paper_rect(&paper, K_PM_REVERSE_PORTRAIT)
        );
        assert_eq!(
            adjusted_paper_rect(&paper, K_PM_LANDSCAPE),
            adjusted_paper_rect(&paper, K_PM_REVERSE_LANDSCAPE)
        );
    }
}
