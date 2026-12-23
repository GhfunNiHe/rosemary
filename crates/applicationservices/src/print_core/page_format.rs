//! Page format and paper objects (`PMPageFormat.h`, `PMPaper.h`).

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use corefoundation::boxed;

use crate::cf::{self, Retained};

use super::objects::{self, PageFormat, Paper};
use super::types::{
    K_PM_GENERAL_ERROR, K_PM_INVALID_DATA_FORMAT, K_PM_INVALID_ORIENTATION,
    K_PM_INVALID_PAGE_FORMAT, K_PM_INVALID_PAPER, K_PM_INVALID_PRINTER, K_PM_INVALID_SCALE, NO_ERR,
    OSStatus, PARAM_ERR, PMPaperMargins, PMRect, valid_orientation,
};

const K_CG_IMAGE_ALPHA_LAST: u32 = 3;
const FORMAT_TAG: &str = "<PMPageFormat ";
const FORMAT_END: &str = "/>";

/// `OSStatus PMCreatePageFormat(PMPageFormat *pageFormat)`
pub(crate) unsafe extern "C" fn PMCreatePageFormat(page_format_out: *mut CFTypeRef) -> OSStatus {
    if page_format_out.is_null() {
        return PARAM_ERR;
    }
    let format = objects::make_default_page_format(None);
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *page_format_out = format.into_raw() };
    NO_ERR
}

/// `OSStatus PMCreatePageFormatWithPMPaper(PMPageFormat *pageFormat, PMPaper paper)`
pub(crate) unsafe extern "C" fn PMCreatePageFormatWithPMPaper(
    page_format_out: *mut CFTypeRef,
    paper: CFTypeRef,
) -> OSStatus {
    if page_format_out.is_null() {
        return PARAM_ERR;
    }
    if unsafe { objects::paper(paper) }.is_none() {
        return K_PM_INVALID_PAPER;
    }
    let format = objects::make_page_format_with_paper(paper);
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *page_format_out = format.into_raw() };
    NO_ERR
}

/// `OSStatus PMGetPageFormatPaper(PMPageFormat pageFormat, PMPaper *paper)`
pub(crate) unsafe extern "C" fn PMGetPageFormatPaper(
    page_format: CFTypeRef,
    paper_out: *mut CFTypeRef,
) -> OSStatus {
    if paper_out.is_null() {
        return PARAM_ERR;
    }
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    // Borrowed reference owned by the page format, matching the Get rule.
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *paper_out = format.paper.as_ptr() };
    NO_ERR
}

/// `OSStatus PMGetOrientation(PMPageFormat pageFormat, PMOrientation *orientation)`
///
/// `PMOrientation` is a `UInt16`, so exactly two bytes are written.
pub(crate) unsafe extern "C" fn PMGetOrientation(
    page_format: CFTypeRef,
    orientation_out: *mut u16,
) -> OSStatus {
    if orientation_out.is_null() {
        return PARAM_ERR;
    }
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    // SAFETY: the caller supplied a writable `UInt16` output pointer.
    unsafe { *orientation_out = format.orientation };
    NO_ERR
}

/// `OSStatus PMSetOrientation(PMPageFormat pageFormat, PMOrientation orientation, Boolean lock)`
pub(crate) unsafe extern "C" fn PMSetOrientation(
    page_format: CFTypeRef,
    orientation: u16,
    _lock: u8,
) -> OSStatus {
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    if !valid_orientation(orientation) {
        return K_PM_INVALID_ORIENTATION;
    }
    format.orientation = orientation;
    NO_ERR
}

/// `OSStatus PMGetScale(PMPageFormat pageFormat, double *scale)`
pub(crate) unsafe extern "C" fn PMGetScale(
    page_format: CFTypeRef,
    scale_out: *mut f64,
) -> OSStatus {
    if scale_out.is_null() {
        return PARAM_ERR;
    }
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    // SAFETY: the caller supplied a writable double output pointer.
    unsafe { *scale_out = format.scale };
    NO_ERR
}

/// `OSStatus PMSetScale(PMPageFormat pageFormat, double scale)`
pub(crate) unsafe extern "C" fn PMSetScale(page_format: CFTypeRef, scale: f64) -> OSStatus {
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    if !scale.is_finite() || scale <= 0.0 {
        return K_PM_INVALID_SCALE;
    }
    format.scale = scale;
    NO_ERR
}

fn with_page_format_rect(
    page_format: CFTypeRef,
    rect_out: *mut PMRect,
    derive: fn(&Paper, u16) -> PMRect,
) -> OSStatus {
    if rect_out.is_null() {
        return PARAM_ERR;
    }
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    let Some(paper) = (unsafe { objects::paper(format.paper.as_ptr()) }) else {
        return K_PM_INVALID_PAPER;
    };
    let rect = derive(paper, format.orientation);
    // SAFETY: the caller supplied a writable `PMRect` output pointer.
    unsafe { *rect_out = rect };
    NO_ERR
}

/// `OSStatus PMGetAdjustedPageRect(PMPageFormat pageFormat, PMRect *pageRect)`
pub(crate) unsafe extern "C" fn PMGetAdjustedPageRect(
    page_format: CFTypeRef,
    page_rect: *mut PMRect,
) -> OSStatus {
    with_page_format_rect(page_format, page_rect, objects::adjusted_page_rect)
}

/// `OSStatus PMGetAdjustedPaperRect(PMPageFormat pageFormat, PMRect *paperRect)`
pub(crate) unsafe extern "C" fn PMGetAdjustedPaperRect(
    page_format: CFTypeRef,
    paper_rect: *mut PMRect,
) -> OSStatus {
    with_page_format_rect(page_format, paper_rect, objects::adjusted_paper_rect)
}

/// `OSStatus PMGetUnadjustedPageRect(PMPageFormat pageFormat, PMRect *pageRect)`
pub(crate) unsafe extern "C" fn PMGetUnadjustedPageRect(
    page_format: CFTypeRef,
    page_rect: *mut PMRect,
) -> OSStatus {
    with_page_format_rect(page_format, page_rect, |paper, _| {
        objects::unadjusted_page_rect(paper)
    })
}

/// `OSStatus PMGetUnadjustedPaperRect(PMPageFormat pageFormat, PMRect *paperRect)`
pub(crate) unsafe extern "C" fn PMGetUnadjustedPaperRect(
    page_format: CFTypeRef,
    paper_rect: *mut PMRect,
) -> OSStatus {
    with_page_format_rect(page_format, paper_rect, |paper, _| {
        objects::unadjusted_paper_rect(paper)
    })
}

/// `OSStatus PMSetPageFormatExtendedData(PMPageFormat pageFormat, OSType creator, UInt32 dataSize, void *extendedData)`
pub(crate) unsafe extern "C" fn PMSetPageFormatExtendedData(
    page_format: CFTypeRef,
    creator: u32,
    data_size: u32,
    extended_data: *const c_void,
) -> OSStatus {
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    if data_size > 0 && extended_data.is_null() {
        return PARAM_ERR;
    }
    let bytes = if data_size == 0 {
        Vec::new()
    } else {
        // SAFETY: the caller supplied `data_size` readable bytes.
        unsafe { std::slice::from_raw_parts(extended_data.cast::<u8>(), data_size as usize) }
            .to_vec()
    };
    match format
        .extended_data
        .iter_mut()
        .find(|(entry_creator, _)| *entry_creator == creator)
    {
        Some(entry) => *entry = (creator, bytes),
        None => format.extended_data.push((creator, bytes)),
    }
    NO_ERR
}

/// `OSStatus PMCopyPageFormat(PMPageFormat sourceFormat, PMPageFormat targetFormat)`
pub(crate) unsafe extern "C" fn PMCopyPageFormat(
    source_format: CFTypeRef,
    target_format: CFTypeRef,
) -> OSStatus {
    if source_format.is_null() || target_format.is_null() {
        return PARAM_ERR;
    }
    if source_format == target_format {
        return NO_ERR;
    }
    let Some(source) = (unsafe { objects::page_format(source_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    let paper = Retained::retain(source.paper.as_ptr());
    let orientation = source.orientation;
    let scale = source.scale;
    let extended_data = source.extended_data.clone();
    let Some(target) = (unsafe { objects::page_format(target_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    target.paper = paper;
    target.orientation = orientation;
    target.scale = scale;
    target.extended_data = extended_data;
    NO_ERR
}

/// `PMPaper PMPaperCreateCustom(PMPrinter printer, CFStringRef id, CFStringRef name, double width, double height, const PMPaperMargins *margins, PMPaper *paper)`
pub(crate) unsafe extern "C" fn PMPaperCreateCustom(
    printer: CFTypeRef,
    id: CFTypeRef,
    name: CFTypeRef,
    width: f64,
    height: f64,
    margins: *const PMPaperMargins,
    paper_out: *mut CFTypeRef,
) -> OSStatus {
    if paper_out.is_null() {
        return PARAM_ERR;
    }
    if !width.is_finite() || !height.is_finite() || width <= 0.0 || height <= 0.0 {
        return K_PM_INVALID_PAPER;
    }
    let margins = if margins.is_null() {
        PMPaperMargins::ZERO
    } else {
        // SAFETY: the caller passes a readable `PMPaperMargins` when non-null.
        let margins = unsafe { *margins };
        if !margins.is_valid() {
            return K_PM_INVALID_PAPER;
        }
        margins
    };
    let printer_id = if printer.is_null() {
        std::ptr::null()
    } else {
        let Some(printer_obj) = (unsafe { objects::printer(printer) }) else {
            return K_PM_INVALID_PRINTER;
        };
        printer_obj.id.as_ptr()
    };
    let paper = objects::make_custom_paper(printer_id, id, name, width, height, margins);
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *paper_out = paper.into_raw() };
    NO_ERR
}

/// `OSStatus PMPaperGetWidth(PMPaper paper, double *width)`
pub(crate) unsafe extern "C" fn PMPaperGetWidth(paper: CFTypeRef, width_out: *mut f64) -> OSStatus {
    if width_out.is_null() {
        return PARAM_ERR;
    }
    let Some(paper) = (unsafe { objects::paper(paper) }) else {
        return K_PM_INVALID_PAPER;
    };
    // SAFETY: the caller supplied a writable double output pointer.
    unsafe { *width_out = paper.width };
    NO_ERR
}

/// `OSStatus PMPaperGetHeight(PMPaper paper, double *height)`
pub(crate) unsafe extern "C" fn PMPaperGetHeight(
    paper: CFTypeRef,
    height_out: *mut f64,
) -> OSStatus {
    if height_out.is_null() {
        return PARAM_ERR;
    }
    let Some(paper) = (unsafe { objects::paper(paper) }) else {
        return K_PM_INVALID_PAPER;
    };
    // SAFETY: the caller supplied a writable double output pointer.
    unsafe { *height_out = paper.height };
    NO_ERR
}

/// `OSStatus PMPaperGetMargins(PMPaper paper, PMPaperMargins *paperMargins)`
pub(crate) unsafe extern "C" fn PMPaperGetMargins(
    paper: CFTypeRef,
    margins_out: *mut PMPaperMargins,
) -> OSStatus {
    if margins_out.is_null() {
        return PARAM_ERR;
    }
    let Some(paper) = (unsafe { objects::paper(paper) }) else {
        return K_PM_INVALID_PAPER;
    };
    // SAFETY: the caller supplied a writable `PMPaperMargins` output pointer.
    unsafe { *margins_out = paper.margins };
    NO_ERR
}

/// `OSStatus PMPaperGetPrinterID(PMPaper paper, CFStringRef *printerID)`
pub(crate) unsafe extern "C" fn PMPaperGetPrinterID(
    paper: CFTypeRef,
    printer_id_out: *mut CFTypeRef,
) -> OSStatus {
    if printer_id_out.is_null() {
        return PARAM_ERR;
    }
    let Some(paper) = (unsafe { objects::paper(paper) }) else {
        return K_PM_INVALID_PAPER;
    };
    // Borrowed string owned by the paper.
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *printer_id_out = paper.printer_id.as_ptr() };
    NO_ERR
}

/// `OSStatus PMPaperGetPPDPaperName(PMPaper paper, CFStringRef *paperName)`
pub(crate) unsafe extern "C" fn PMPaperGetPPDPaperName(
    paper: CFTypeRef,
    paper_name_out: *mut CFTypeRef,
) -> OSStatus {
    if paper_name_out.is_null() {
        return PARAM_ERR;
    }
    let Some(paper) = (unsafe { objects::paper(paper) }) else {
        return K_PM_INVALID_PAPER;
    };
    // Borrowed string owned by the paper.
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *paper_name_out = paper.name.as_ptr() };
    NO_ERR
}

/// `OSStatus PMPaperCreateLocalizedName(PMPaper paper, PMPrinter printer, CFStringRef *localizedName)`
pub(crate) unsafe extern "C" fn PMPaperCreateLocalizedName(
    paper: CFTypeRef,
    printer: CFTypeRef,
    localized_name_out: *mut CFTypeRef,
) -> OSStatus {
    if localized_name_out.is_null() {
        return PARAM_ERR;
    }
    if !printer.is_null() && unsafe { objects::printer(printer) }.is_none() {
        return K_PM_INVALID_PRINTER;
    }
    let Some(paper) = (unsafe { objects::paper(paper) }) else {
        return K_PM_INVALID_PAPER;
    };
    let name = Retained::retain(paper.name.as_ptr());
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *localized_name_out = name.into_raw() };
    NO_ERR
}

fn format_number(value: f64) -> String {
    value.to_string()
}

fn encode_page_format(format: &PageFormat, paper: &Paper) -> String {
    let id = cf::string_utf8(paper.id.as_ptr()).unwrap_or_default();
    let name = cf::string_utf8(paper.name.as_ptr()).unwrap_or_default();
    let printer_id = cf::string_utf8(paper.printer_id.as_ptr()).unwrap_or_default();
    let mut extended: Vec<(u32, &[u8])> = format
        .extended_data
        .iter()
        .map(|(creator, data)| (*creator, data.as_slice()))
        .collect();
    extended.sort_by_key(|(creator, _)| *creator);
    let extended = extended
        .iter()
        .map(|(creator, data)| format!("{creator}:{}", cf::hex_encode(data)))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "{FORMAT_TAG}version=\"1\" width=\"{}\" height=\"{}\" top=\"{}\" bottom=\"{}\" left=\"{}\" right=\"{}\" orientation=\"{}\" scale=\"{}\" id=\"{}\" name=\"{}\" printer_id=\"{}\" extended=\"{}\"{FORMAT_END}",
        format_number(paper.width),
        format_number(paper.height),
        format_number(paper.margins.top),
        format_number(paper.margins.bottom),
        format_number(paper.margins.left),
        format_number(paper.margins.right),
        format.orientation,
        format_number(format.scale),
        cf::hex_encode(id.as_bytes()),
        cf::hex_encode(name.as_bytes()),
        cf::hex_encode(printer_id.as_bytes()),
        extended,
    )
}

fn parse_attrs(input: &str) -> Option<Vec<(&str, &str)>> {
    let mut attrs = Vec::new();
    let mut rest = input;
    while !rest.is_empty() {
        let equals = rest.find("=\"")?;
        let key = rest[..equals].trim();
        if key.is_empty() {
            return None;
        }
        rest = &rest[equals + 2..];
        let end = rest.find('"')?;
        let value = &rest[..end];
        attrs.push((key, value));
        rest = &rest[end + 1..];
        if rest.is_empty() {
            break;
        }
        rest = rest.strip_prefix(' ')?;
    }
    Some(attrs)
}

fn decode_page_format(bytes: &[u8]) -> Option<PageFormat> {
    let text = std::str::from_utf8(bytes).ok()?.trim();
    let rest = text.strip_prefix(FORMAT_TAG)?.strip_suffix(FORMAT_END)?;
    let attrs = parse_attrs(rest)?;
    let value = |key: &str| {
        attrs
            .iter()
            .find_map(|(name, value)| (*name == key).then_some(*value))
    };
    let width: f64 = value("width")?.parse().ok()?;
    let height: f64 = value("height")?.parse().ok()?;
    let top: f64 = value("top")?.parse().ok()?;
    let bottom: f64 = value("bottom")?.parse().ok()?;
    let left: f64 = value("left")?.parse().ok()?;
    let right: f64 = value("right")?.parse().ok()?;
    let orientation: u16 = value("orientation")?.parse().ok()?;
    let scale: f64 = value("scale")?.parse().ok()?;
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || !valid_orientation(orientation)
        || !scale.is_finite()
        || scale <= 0.0
    {
        return None;
    }
    let margins = PMPaperMargins {
        top,
        bottom,
        left,
        right,
    };
    if !margins.is_valid() {
        return None;
    }
    let decode_text = |key: &str| -> Option<String> {
        let raw = cf::hex_decode(value(key)?)?;
        String::from_utf8(raw).ok()
    };
    let id = cf::cf_string(&decode_text("id")?);
    let name = cf::cf_string(&decode_text("name")?);
    let printer_id_text = decode_text("printer_id")?;
    let printer_id = if printer_id_text.is_empty() {
        Retained::null()
    } else {
        cf::cf_string(&printer_id_text)
    };
    let mut extended_data = Vec::new();
    let extended_text = value("extended")?;
    if !extended_text.is_empty() {
        for entry in extended_text.split(',') {
            let (creator, data) = entry.split_once(':')?;
            let creator: u32 = creator.parse().ok()?;
            let data = cf::hex_decode(data)?;
            extended_data.push((creator, data));
        }
    }
    let paper = Paper {
        printer_id,
        id,
        name,
        width,
        height,
        margins,
    };
    let paper = Retained::new(boxed::make::<Paper>(objects::paper_class(), paper));
    Some(PageFormat {
        paper,
        orientation,
        scale,
        extended_data,
    })
}

/// `OSStatus PMPageFormatCreateDataRepresentation(PMPageFormat pageFormat, CFDataRef *data, PMDataFormat format)`
pub(crate) unsafe extern "C" fn PMPageFormatCreateDataRepresentation(
    page_format: CFTypeRef,
    data_out: *mut CFTypeRef,
    format: u32,
) -> OSStatus {
    if data_out.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: always publish a defined null on error.
    unsafe { *data_out = std::ptr::null() };
    if format > 3 {
        return K_PM_INVALID_DATA_FORMAT;
    }
    let Some(page_format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    let Some(paper) = (unsafe { objects::paper(page_format.paper.as_ptr()) }) else {
        return K_PM_INVALID_PAPER;
    };
    let encoded = encode_page_format(page_format, paper);
    let bytes = encoded.as_bytes();
    corefoundation::bootstrap();
    // SAFETY: `bytes` is valid for `bytes.len()` bytes, and CFDataCreate copies it.
    let data = unsafe {
        corefoundation::api::CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize)
    };
    if data.is_null() {
        return K_PM_GENERAL_ERROR;
    }
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *data_out = data };
    NO_ERR
}

/// `OSStatus PMPageFormatCreateWithDataRepresentation(CFDataRef data, PMPageFormat *pageFormat)`
pub(crate) unsafe extern "C" fn PMPageFormatCreateWithDataRepresentation(
    data: CFTypeRef,
    page_format_out: *mut CFTypeRef,
) -> OSStatus {
    if page_format_out.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: always publish a defined null on error.
    unsafe { *page_format_out = std::ptr::null() };
    let Some(bytes) = cf::data_bytes(data) else {
        return K_PM_INVALID_DATA_FORMAT;
    };
    let Some(decoded) = decode_page_format(&bytes) else {
        return K_PM_INVALID_DATA_FORMAT;
    };
    let format = Retained::new(boxed::make::<PageFormat>(
        objects::page_format_class(),
        decoded,
    ));
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *page_format_out = format.into_raw() };
    NO_ERR
}

// Keep the bitmap alpha constant visible to the session context creator.
pub(crate) const PRINT_BITMAP_INFO: u32 = K_CG_IMAGE_ALPHA_LAST;

// Only used by tests for initializing an output struct.
#[cfg(test)]
impl PMRect {
    fn default_for_test() -> Self {
        Self {
            top: 0.0,
            left: 0.0,
            bottom: 0.0,
            right: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::print_core::objects::{PMRelease, PMRetain};
    use crate::print_core::types::{K_PM_LANDSCAPE, K_PM_PORTRAIT};

    fn make_format() -> CFTypeRef {
        let mut format = std::ptr::null();
        // SAFETY: valid writable pointer.
        assert_eq!(unsafe { PMCreatePageFormat(&mut format) }, NO_ERR);
        assert!(!format.is_null());
        format
    }

    #[test]
    fn page_format_defaults_orientation_scale_and_rects() {
        let format = make_format();
        let mut orientation = 0u16;
        // SAFETY: valid live page format and writable `u16`.
        assert_eq!(
            unsafe { PMGetOrientation(format, &mut orientation) },
            NO_ERR
        );
        assert_eq!(orientation, K_PM_PORTRAIT);

        let mut scale = 0.0;
        assert_eq!(unsafe { PMGetScale(format, &mut scale) }, NO_ERR);
        assert_eq!(scale, 100.0);

        let mut paper_rect = PMRect::default_for_test();
        assert_eq!(
            unsafe { PMGetAdjustedPaperRect(format, &mut paper_rect) },
            NO_ERR
        );
        assert_eq!(
            paper_rect,
            PMRect {
                top: 0.0,
                left: 0.0,
                bottom: 792.0,
                right: 612.0
            }
        );
        assert_eq!(
            unsafe { PMGetUnadjustedPageRect(format, &mut paper_rect) },
            NO_ERR
        );
        assert_eq!(paper_rect.bottom, 792.0);
        assert_eq!(paper_rect.right, 612.0);

        assert_eq!(
            unsafe { PMSetOrientation(format, K_PM_LANDSCAPE, 0) },
            NO_ERR
        );
        let mut buf = [0xAAu8; 8];
        // SAFETY: `buf` is writable for two bytes at its start.
        assert_eq!(
            unsafe { PMGetOrientation(format, buf.as_mut_ptr().cast::<u16>()) },
            NO_ERR
        );
        assert_eq!(u16::from_ne_bytes([buf[0], buf[1]]), K_PM_LANDSCAPE);
        assert_eq!(&buf[2..], &[0xAA; 6], "PMPOrientation is a 2-byte write");

        assert_eq!(
            unsafe { PMGetAdjustedPaperRect(format, &mut paper_rect) },
            NO_ERR
        );
        assert_eq!(
            paper_rect,
            PMRect {
                top: 0.0,
                left: 0.0,
                bottom: 612.0,
                right: 792.0
            }
        );
        assert_eq!(
            unsafe { PMGetAdjustedPageRect(format, &mut paper_rect) },
            NO_ERR
        );
        assert_eq!(
            paper_rect,
            PMRect {
                top: 0.0,
                left: 0.0,
                bottom: 612.0,
                right: 792.0
            }
        );

        assert_eq!(unsafe { PMSetScale(format, 75.5) }, NO_ERR);
        assert_eq!(unsafe { PMGetScale(format, &mut scale) }, NO_ERR);
        assert_eq!(scale, 75.5);

        assert_ne!(unsafe { PMSetOrientation(format, 9, 0) }, NO_ERR);
        assert_ne!(unsafe { PMSetScale(format, 0.0) }, NO_ERR);
        assert_ne!(unsafe { PMSetScale(format, f64::NAN) }, NO_ERR);

        assert_eq!(unsafe { PMRelease(format) }, NO_ERR);
    }

    #[test]
    fn custom_paper_margins_round_trip_and_page_format_retains_it() {
        let margins = PMPaperMargins {
            top: 10.0,
            bottom: 20.0,
            left: 30.0,
            right: 40.0,
        };
        let id = cf::cf_string("com.example.paper");
        let name = cf::cf_string("Example Paper");
        let mut paper = std::ptr::null();
        // SAFETY: valid writable output pointer and valid margins pointer.
        assert_eq!(
            unsafe {
                PMPaperCreateCustom(
                    std::ptr::null(),
                    id.as_ptr(),
                    name.as_ptr(),
                    500.0,
                    700.0,
                    &margins,
                    &mut paper,
                )
            },
            NO_ERR
        );
        assert!(!paper.is_null());

        let mut width = 0.0;
        let mut height = 0.0;
        let mut got_margins = PMPaperMargins::ZERO;
        assert_eq!(unsafe { PMPaperGetWidth(paper, &mut width) }, NO_ERR);
        assert_eq!(unsafe { PMPaperGetHeight(paper, &mut height) }, NO_ERR);
        assert_eq!(
            unsafe { PMPaperGetMargins(paper, &mut got_margins) },
            NO_ERR
        );
        assert_eq!((width, height), (500.0, 700.0));
        assert_eq!(got_margins, margins);

        let mut printer_id = 0x1 as CFTypeRef;
        assert_eq!(
            unsafe { PMPaperGetPrinterID(paper, &mut printer_id) },
            NO_ERR
        );
        assert!(printer_id.is_null());

        let mut localized = std::ptr::null();
        assert_eq!(
            unsafe { PMPaperCreateLocalizedName(paper, std::ptr::null(), &mut localized) },
            NO_ERR
        );
        assert_eq!(cf::string_utf8(localized).as_deref(), Some("Example Paper"));
        // SAFETY: a +1 string returned by Copy/Create.
        unsafe { corefoundation::api::CFRelease(localized) };

        let mut format = std::ptr::null();
        assert_eq!(
            unsafe { PMCreatePageFormatWithPMPaper(&mut format, paper) },
            NO_ERR
        );
        // The page format retains the paper, so releasing our reference keeps it alive.
        assert_eq!(unsafe { PMRelease(paper) }, NO_ERR);
        let mut got_paper = std::ptr::null();
        assert_eq!(
            unsafe { PMGetPageFormatPaper(format, &mut got_paper) },
            NO_ERR
        );
        assert_eq!(got_paper, paper);
        assert_eq!(unsafe { PMPaperGetWidth(got_paper, &mut width) }, NO_ERR);
        assert_eq!(width, 500.0);

        let mut page_rect = PMRect::default_for_test();
        assert_eq!(
            unsafe { PMGetAdjustedPageRect(format, &mut page_rect) },
            NO_ERR
        );
        assert_eq!(
            page_rect,
            PMRect {
                top: 10.0,
                left: 30.0,
                bottom: 680.0,
                right: 460.0
            }
        );
        // Landscape swaps paper axes and swaps the corresponding margins.
        assert_eq!(
            unsafe { PMSetOrientation(format, K_PM_LANDSCAPE, 0) },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMGetAdjustedPageRect(format, &mut page_rect) },
            NO_ERR
        );
        assert_eq!(
            page_rect,
            PMRect {
                top: 30.0,
                left: 10.0,
                bottom: 460.0,
                right: 680.0
            }
        );
        assert_eq!(
            unsafe { PMGetUnadjustedPageRect(format, &mut page_rect) },
            NO_ERR
        );
        assert_eq!(
            page_rect,
            PMRect {
                top: 10.0,
                left: 30.0,
                bottom: 680.0,
                right: 460.0
            }
        );

        let mut bad_margins = margins;
        bad_margins.top = -1.0;
        let mut bad_rect = std::ptr::null();
        assert_ne!(
            unsafe {
                PMPaperCreateCustom(
                    std::ptr::null(),
                    id.as_ptr(),
                    name.as_ptr(),
                    100.0,
                    100.0,
                    &bad_margins,
                    &mut bad_rect,
                )
            },
            NO_ERR
        );
        assert_ne!(
            unsafe {
                PMPaperCreateCustom(
                    std::ptr::null(),
                    id.as_ptr(),
                    name.as_ptr(),
                    0.0,
                    100.0,
                    &margins,
                    &mut bad_rect,
                )
            },
            NO_ERR
        );

        assert_eq!(unsafe { PMRelease(format) }, NO_ERR);
    }

    #[test]
    fn copy_page_format_is_independent_and_retain_release_work() {
        let source = make_format();
        assert_eq!(
            unsafe { PMSetOrientation(source, K_PM_LANDSCAPE, 0) },
            NO_ERR
        );
        assert_eq!(unsafe { PMSetScale(source, 80.0) }, NO_ERR);

        let target = make_format();
        assert_eq!(unsafe { PMCopyPageFormat(source, target) }, NO_ERR);
        assert_eq!(unsafe { PMCopyPageFormat(source, source) }, NO_ERR);

        let mut orientation = 0;
        let mut scale = 0.0;
        assert_eq!(
            unsafe { PMGetOrientation(target, &mut orientation) },
            NO_ERR
        );
        assert_eq!(unsafe { PMGetScale(target, &mut scale) }, NO_ERR);
        assert_eq!(orientation, K_PM_LANDSCAPE);
        assert_eq!(scale, 80.0);

        assert_eq!(
            unsafe { PMSetOrientation(source, K_PM_PORTRAIT, 0) },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMGetOrientation(target, &mut orientation) },
            NO_ERR
        );
        assert_eq!(orientation, K_PM_LANDSCAPE);

        assert_eq!(unsafe { PMRetain(source) }, NO_ERR);
        assert_eq!(
            unsafe { PMRetain(std::ptr::null()) },
            crate::print_core::types::PARAM_ERR
        );
        assert_eq!(unsafe { PMRelease(source) }, NO_ERR);
        assert_eq!(unsafe { PMRelease(source) }, NO_ERR);
        assert_eq!(unsafe { PMRelease(target) }, NO_ERR);
    }

    #[test]
    fn page_format_data_representation_round_trips_deterministically() {
        let format = make_format();
        assert_eq!(
            unsafe { PMSetOrientation(format, K_PM_LANDSCAPE, 0) },
            NO_ERR
        );
        assert_eq!(unsafe { PMSetScale(format, 85.5) }, NO_ERR);
        let ext = [0u64.to_le_bytes()].concat();
        assert_eq!(
            unsafe {
                PMSetPageFormatExtendedData(
                    format,
                    0x4d53_5744,
                    ext.len() as u32,
                    ext.as_ptr().cast(),
                )
            },
            NO_ERR
        );

        let mut data_one = std::ptr::null();
        let mut data_two = std::ptr::null();
        assert_eq!(
            unsafe { PMPageFormatCreateDataRepresentation(format, &mut data_one, 1) },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMPageFormatCreateDataRepresentation(format, &mut data_two, 1) },
            NO_ERR
        );
        let bytes_one = cf::data_bytes(data_one).expect("CFData");
        let bytes_two = cf::data_bytes(data_two).expect("CFData");
        assert_eq!(bytes_one, bytes_two);

        let other = make_format();
        let mut data_other = std::ptr::null();
        assert_eq!(
            unsafe { PMPageFormatCreateDataRepresentation(other, &mut data_other, 1) },
            NO_ERR
        );
        assert_ne!(bytes_one, cf::data_bytes(data_other).expect("CFData"));

        let mut restored = std::ptr::null();
        assert_eq!(
            unsafe { PMPageFormatCreateWithDataRepresentation(data_one, &mut restored) },
            NO_ERR
        );
        assert!(!restored.is_null());
        let mut orientation = 0;
        let mut scale = 0.0;
        assert_eq!(
            unsafe { PMGetOrientation(restored, &mut orientation) },
            NO_ERR
        );
        assert_eq!(unsafe { PMGetScale(restored, &mut scale) }, NO_ERR);
        assert_eq!(orientation, K_PM_LANDSCAPE);
        assert_eq!(scale, 85.5);
        let mut page_rect = PMRect::default_for_test();
        assert_eq!(
            unsafe { PMGetAdjustedPageRect(restored, &mut page_rect) },
            NO_ERR
        );
        assert_eq!(page_rect.right, 792.0);
        assert_eq!(page_rect.bottom, 612.0);

        let mut reencoded = std::ptr::null();
        assert_eq!(
            unsafe { PMPageFormatCreateDataRepresentation(restored, &mut reencoded, 1) },
            NO_ERR
        );
        assert_eq!(cf::data_bytes(reencoded).expect("CFData"), bytes_one);

        let mut rejected = 1usize as CFTypeRef;
        assert_ne!(
            unsafe { PMPageFormatCreateDataRepresentation(format, &mut rejected, 99) },
            NO_ERR
        );
        assert!(rejected.is_null());

        let junk = cf::cf_string("not page format data");
        let mut junk_format = 1usize as CFTypeRef;
        assert_ne!(
            unsafe { PMPageFormatCreateWithDataRepresentation(junk.as_ptr(), &mut junk_format) },
            NO_ERR
        );
        assert!(junk_format.is_null());
        let mut string_as_data = 1usize as CFTypeRef;
        assert_ne!(
            unsafe { PMPageFormatCreateWithDataRepresentation(format, &mut string_as_data) },
            NO_ERR
        );
        assert!(string_as_data.is_null());

        for object in [data_one, data_two, data_other, restored, reencoded] {
            // SAFETY: +1 objects created by the functions above.
            unsafe { corefoundation::api::CFRelease(object) };
        }
        assert_eq!(unsafe { PMRelease(format) }, NO_ERR);
        assert_eq!(unsafe { PMRelease(other) }, NO_ERR);
    }
}
