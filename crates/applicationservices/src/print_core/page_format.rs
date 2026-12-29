//! Page format and paper objects (`PMPageFormat.h`, `PMPaper.h`).

use std::collections::BTreeMap;
use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use corefoundation::boxed;
use corefoundation::plist::{self, Value};

use crate::cf::{self, Retained};

use super::objects::{self, PageFormat, Paper};
use super::types::{
    K_PM_GENERAL_ERROR, K_PM_INVALID_DATA_FORMAT, K_PM_INVALID_ORIENTATION,
    K_PM_INVALID_PAGE_FORMAT, K_PM_INVALID_PAPER, K_PM_INVALID_PRINTER, K_PM_INVALID_SCALE, NO_ERR,
    OSStatus, PARAM_ERR, PMPaperMargins, PMRect, valid_orientation,
};

const K_CG_IMAGE_ALPHA_LAST: u32 = 3;

/// `PMDataFormat` values from `PMPageFormat.h`.
const K_PM_DATA_FORMAT_XML_DEFAULT: u32 = 0;
const K_PM_DATA_FORMAT_XML_MINIMAL: u32 = 1;
const K_PM_DATA_FORMAT_XML_COMPRESSED: u32 = 2;

/// `PMErrors.h` codes outside `types.rs`.
const K_PM_NOT_IMPLEMENTED: OSStatus = -30883;
const K_PM_VALUE_OUT_OF_RANGE: OSStatus = -30905;

const PM_PAGE_FORMAT_VERSION: &str = "PMPageFormatVersion";
const PM_ORIENTATION: &str = "PMOrientation";
const PM_SCALE: &str = "PMScale";
const PM_PAPER_WIDTH: &str = "PMPaperWidth";
const PM_PAPER_HEIGHT: &str = "PMPaperHeight";
const PM_PAPER_MARGINS: &str = "PMPaperMargins";
const PM_PAPER_ID: &str = "PMPaperID";
const PM_PAPER_NAME: &str = "PMPaperName";
const PM_PRINTER_ID: &str = "PMPrinterID";
const PM_EXTENDED_DATA: &str = "PMExtendedData";
const PM_CREATOR: &str = "PMCreator";
const PM_DATA: &str = "PMData";
const PAGE_FORMAT_VERSION: i64 = 1;
const MARGIN_COUNT: usize = 4;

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

fn encode_page_format(format: &PageFormat, paper: &Paper) -> Value {
    let id = cf::string_utf8(paper.id.as_ptr()).unwrap_or_default();
    let name = cf::string_utf8(paper.name.as_ptr()).unwrap_or_default();
    let printer_id = cf::string_utf8(paper.printer_id.as_ptr()).unwrap_or_default();
    let mut extended: Vec<(u32, &[u8])> = format
        .extended_data
        .iter()
        .map(|(creator, data)| (*creator, data.as_slice()))
        .collect();
    extended.sort_by_key(|(creator, _)| *creator);
    let mut dict = BTreeMap::new();
    dict.insert(
        PM_PAGE_FORMAT_VERSION.into(),
        Value::Integer(PAGE_FORMAT_VERSION),
    );
    dict.insert(
        PM_ORIENTATION.into(),
        Value::Integer(i64::from(format.orientation)),
    );
    dict.insert(PM_SCALE.into(), Value::Real(format.scale));
    dict.insert(PM_PAPER_WIDTH.into(), Value::Real(paper.width));
    dict.insert(PM_PAPER_HEIGHT.into(), Value::Real(paper.height));
    dict.insert(
        PM_PAPER_MARGINS.into(),
        Value::Array(vec![
            Value::Real(paper.margins.top),
            Value::Real(paper.margins.bottom),
            Value::Real(paper.margins.left),
            Value::Real(paper.margins.right),
        ]),
    );
    dict.insert(PM_PAPER_ID.into(), Value::String(id));
    dict.insert(PM_PAPER_NAME.into(), Value::String(name));
    dict.insert(PM_PRINTER_ID.into(), Value::String(printer_id));
    let entries: Vec<Value> = extended
        .into_iter()
        .map(|(creator, data)| {
            let mut entry = BTreeMap::new();
            entry.insert(PM_CREATOR.into(), Value::Integer(i64::from(creator)));
            entry.insert(
                PM_DATA.into(),
                Value::Array(
                    data.iter()
                        .map(|&byte| Value::Integer(i64::from(byte)))
                        .collect(),
                ),
            );
            Value::Dictionary(entry)
        })
        .collect();
    if !entries.is_empty() {
        dict.insert(PM_EXTENDED_DATA.into(), Value::Array(entries));
    }
    Value::Dictionary(dict)
}

/// Characters XML 1.0 permits anywhere in text.
fn is_xml_char(c: char) -> bool {
    matches!(
        c,
        '\u{9}' | '\u{A}' | '\u{D}'
            | '\u{20}'..='\u{D7FF}'
            | '\u{E000}'..='\u{FFFD}'
            | '\u{10000}'..='\u{10FFFF}'
    )
}

fn has_illegal_xml_char(text: &str) -> bool {
    text.chars().any(|c| !is_xml_char(c))
}

/// Whether any string or key in `value` carries a character XML cannot represent.
///
/// Both plist spellings validate with this, so neither emits invalid XML nor
/// drops the offending character silently.
fn value_has_illegal_xml_char(value: &Value) -> bool {
    match value {
        Value::String(text) => has_illegal_xml_char(text),
        Value::Dictionary(dict) => dict
            .iter()
            .any(|(key, item)| has_illegal_xml_char(key) || value_has_illegal_xml_char(item)),
        Value::Array(items) => items.iter().any(value_has_illegal_xml_char),
        _ => false,
    }
}

fn escape_xml(text: &str, out: &mut String) {
    for c in text.chars() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            _ => out.push(c),
        }
    }
}

fn write_minimal_xml(value: &Value, out: &mut String) {
    match value {
        Value::Dictionary(dict) => {
            out.push_str("<dict>");
            for (key, item) in dict {
                out.push_str("<key>");
                escape_xml(key, out);
                out.push_str("</key>");
                write_minimal_xml(item, out);
            }
            out.push_str("</dict>");
        }
        Value::Array(items) => {
            out.push_str("<array>");
            for item in items {
                write_minimal_xml(item, out);
            }
            out.push_str("</array>");
        }
        Value::String(text) => {
            out.push_str("<string>");
            escape_xml(text, out);
            out.push_str("</string>");
        }
        Value::Integer(number) => out.push_str(&format!("<integer>{number}</integer>")),
        Value::Real(number) => out.push_str(&format!("<real>{number:?}</real>")),
        _ => {}
    }
}

fn encode_page_format_bytes(
    format: &PageFormat,
    paper: &Paper,
    data_format: u32,
) -> Option<Vec<u8>> {
    let value = encode_page_format(format, paper);
    if value_has_illegal_xml_char(&value) {
        return None;
    }
    if data_format == K_PM_DATA_FORMAT_XML_MINIMAL {
        // Minimal omits the DOCTYPE and indentation, keeping every key.
        let mut out = String::from("<plist version=\"1.0\">");
        write_minimal_xml(&value, &mut out);
        out.push_str("</plist>");
        Some(out.into_bytes())
    } else {
        Some(plist::write_xml(&value))
    }
}

fn plist_get<'a>(dict: &'a BTreeMap<String, Value>, keys: &[&str]) -> Option<&'a Value> {
    keys.iter().find_map(|key| dict.get(*key))
}

fn plist_real(value: &Value) -> Option<f64> {
    match value {
        Value::Real(number) => Some(*number),
        Value::Integer(number) => Some(*number as f64),
        _ => None,
    }
}

fn plist_string(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        _ => None,
    }
}

fn decode_margins(value: &Value) -> Option<PMPaperMargins> {
    match value {
        Value::Array(items) if items.len() == MARGIN_COUNT => Some(PMPaperMargins {
            top: plist_real(&items[0])?,
            bottom: plist_real(&items[1])?,
            left: plist_real(&items[2])?,
            right: plist_real(&items[3])?,
        }),
        Value::Dictionary(dict) => Some(PMPaperMargins {
            top: plist_real(plist_get(dict, &["Top", "top"])?)?,
            bottom: plist_real(plist_get(dict, &["Bottom", "bottom"])?)?,
            left: plist_real(plist_get(dict, &["Left", "left"])?)?,
            right: plist_real(plist_get(dict, &["Right", "right"])?)?,
        }),
        _ => None,
    }
}

fn decode_extended_data(value: &Value) -> Option<Vec<(u32, Vec<u8>)>> {
    let mut entries = Vec::new();
    for item in value.as_array()? {
        let dict = item.as_dictionary()?;
        let creator = plist_get(dict, &[PM_CREATOR, "Creator"])?.as_i64()?;
        let creator = u32::try_from(creator).ok()?;
        let bytes = plist_get(dict, &[PM_DATA, "Data"])?.as_array()?;
        let mut data = Vec::with_capacity(bytes.len());
        for byte in bytes {
            data.push(u8::try_from(byte.as_i64()?).ok()?);
        }
        entries.push((creator, data));
    }
    Some(entries)
}

/// Reject textual numbers the plist reader would silently coerce to zero or drop.
///
/// `corefoundation::plist` falls back to `0`/`0.0` for an `<integer>` or
/// `<real>` whose body does not parse, and silently ignores self-closing or
/// non-canonical numeric tags (`<integer/>`, `<integer >...`). Binary plists
/// carry numbers as fixed-width fields, not text.
fn numeric_texts_are_well_formed(bytes: &[u8]) -> bool {
    if bytes.starts_with(b"bplist00") {
        return true;
    }
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        let Some(close_rel) = rest[open..].find('>') else {
            return false;
        };
        let close = open + close_rel;
        let raw_tag = &rest[open + 1..close];
        let trimmed = raw_tag.trim();
        let after_tag = &rest[close + 1..];

        let numeric_name = ["integer", "real"].into_iter().find(|&name| {
            trimmed.strip_prefix(name).is_some_and(|tail| {
                tail.is_empty()
                    || tail.starts_with('/')
                    || tail.starts_with(|c: char| c.is_ascii_whitespace())
            })
        });

        let Some(name) = numeric_name else {
            rest = after_tag;
            continue;
        };

        // `corefoundation::plist` only recognizes exact `<integer>` / `<real>`;
        // self-closing tags and tags with spaces or attributes would be dropped.
        if raw_tag != name {
            return false;
        }

        let Some(body_len) = after_tag.find('<') else {
            return false;
        };
        let body = after_tag[..body_len].trim();
        let after_body = &after_tag[body_len..];
        let Some(close_end) = after_body.find('>') else {
            return false;
        };
        if after_body[1..close_end].trim().strip_prefix('/') != Some(name) {
            return false;
        }
        let well_formed = if name == "real" {
            body.parse::<f64>().is_ok()
        } else {
            body.parse::<i64>().is_ok()
        };
        if !well_formed {
            return false;
        }
        rest = &after_body[close_end + 1..];
    }
    true
}

fn decode_page_format(bytes: &[u8]) -> Option<PageFormat> {
    if !numeric_texts_are_well_formed(bytes) {
        return None;
    }
    let root = plist::parse(bytes).ok()?;
    let dict = root.as_dictionary()?;
    let orientation = plist_get(dict, &[PM_ORIENTATION, "Orientation"])?.as_i64()?;
    let orientation = u16::try_from(orientation).ok()?;
    let scale = plist_real(plist_get(dict, &[PM_SCALE, "Scale"])?)?;
    let width = plist_real(plist_get(dict, &[PM_PAPER_WIDTH, "PaperWidth", "Width"])?)?;
    let height = plist_real(plist_get(
        dict,
        &[PM_PAPER_HEIGHT, "PaperHeight", "Height"],
    )?)?;
    let margins = decode_margins(plist_get(
        dict,
        &[PM_PAPER_MARGINS, "PaperMargins", "Margins"],
    )?)?;
    if !width.is_finite()
        || !height.is_finite()
        || width <= 0.0
        || height <= 0.0
        || !valid_orientation(orientation)
        || !scale.is_finite()
        || scale <= 0.0
        || !margins.is_valid()
    {
        return None;
    }
    let id = plist_string(plist_get(dict, &[PM_PAPER_ID, "PaperID", "ID"])?)?;
    let name = plist_string(plist_get(dict, &[PM_PAPER_NAME, "PaperName", "Name"])?)?;
    let printer_id_text = plist_string(plist_get(dict, &[PM_PRINTER_ID, "PrinterID"])?)?;
    let printer_id = if printer_id_text.is_empty() {
        Retained::null()
    } else {
        cf::cf_string(&printer_id_text)
    };
    let extended_data = match plist_get(dict, &[PM_EXTENDED_DATA, "ExtendedData"]) {
        Some(value) => decode_extended_data(value)?,
        None => Vec::new(),
    };
    let paper = Paper {
        printer_id,
        id: cf::cf_string(&id),
        name: cf::cf_string(&name),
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
    match format {
        K_PM_DATA_FORMAT_XML_DEFAULT | K_PM_DATA_FORMAT_XML_MINIMAL => {}
        K_PM_DATA_FORMAT_XML_COMPRESSED => return K_PM_NOT_IMPLEMENTED,
        _ => return K_PM_VALUE_OUT_OF_RANGE,
    }
    let Some(page_format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    let Some(paper) = (unsafe { objects::paper(page_format.paper.as_ptr()) }) else {
        return K_PM_INVALID_PAPER;
    };
    let Some(bytes) = encode_page_format_bytes(page_format, paper, format) else {
        return K_PM_GENERAL_ERROR;
    };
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
    use crate::print_core::types::{
        K_PM_LANDSCAPE, K_PM_PORTRAIT, K_PM_REVERSE_LANDSCAPE, K_PM_REVERSE_PORTRAIT,
    };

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
        // Landscape rotates the margins along with the paper axes.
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
                top: 40.0,
                left: 10.0,
                bottom: 470.0,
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
            unsafe {
                PMPageFormatCreateDataRepresentation(
                    format,
                    &mut data_one,
                    K_PM_DATA_FORMAT_XML_DEFAULT,
                )
            },
            NO_ERR
        );
        assert_eq!(
            unsafe {
                PMPageFormatCreateDataRepresentation(
                    format,
                    &mut data_two,
                    K_PM_DATA_FORMAT_XML_DEFAULT,
                )
            },
            NO_ERR
        );
        let bytes_one = cf::data_bytes(data_one).expect("CFData");
        let bytes_two = cf::data_bytes(data_two).expect("CFData");
        assert_eq!(bytes_one, bytes_two);

        let other = make_format();
        let mut data_other = std::ptr::null();
        assert_eq!(
            unsafe {
                PMPageFormatCreateDataRepresentation(
                    other,
                    &mut data_other,
                    K_PM_DATA_FORMAT_XML_DEFAULT,
                )
            },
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
            unsafe {
                PMPageFormatCreateDataRepresentation(
                    restored,
                    &mut reencoded,
                    K_PM_DATA_FORMAT_XML_DEFAULT,
                )
            },
            NO_ERR
        );
        assert_eq!(cf::data_bytes(reencoded).expect("CFData"), bytes_one);

        let text = std::str::from_utf8(&bytes_one).expect("plist XML");
        assert!(text.starts_with("<?xml version=\"1.0\" encoding=\"UTF-8\"?>"));
        assert!(text.contains("<!DOCTYPE plist PUBLIC"));
        assert!(text.contains("<plist version=\"1.0\">"));
        assert!(text.contains("<key>PMOrientation</key>"));
        assert!(!text.contains("<PMPageFormat "));

        let mut rejected = 1usize as CFTypeRef;
        assert_eq!(
            unsafe { PMPageFormatCreateDataRepresentation(format, &mut rejected, 99) },
            K_PM_VALUE_OUT_OF_RANGE
        );
        assert!(rejected.is_null());
        assert_eq!(
            unsafe { PMPageFormatCreateDataRepresentation(format, &mut rejected, 3) },
            K_PM_VALUE_OUT_OF_RANGE
        );
        assert!(rejected.is_null());
        assert_eq!(
            unsafe {
                PMPageFormatCreateDataRepresentation(
                    format,
                    &mut rejected,
                    K_PM_DATA_FORMAT_XML_COMPRESSED,
                )
            },
            K_PM_NOT_IMPLEMENTED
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

    #[test]
    fn xml_default_and_minimal_are_standard_plists_with_extended_data() {
        let format = make_format();
        assert_eq!(
            unsafe { PMSetOrientation(format, K_PM_REVERSE_LANDSCAPE, 0) },
            NO_ERR
        );
        assert_eq!(unsafe { PMSetScale(format, 72.0) }, NO_ERR);
        let ext = [0x10_u8, 0x20, 0x30, 0xff];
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

        for data_format in [K_PM_DATA_FORMAT_XML_DEFAULT, K_PM_DATA_FORMAT_XML_MINIMAL] {
            let mut data = std::ptr::null();
            assert_eq!(
                unsafe { PMPageFormatCreateDataRepresentation(format, &mut data, data_format) },
                NO_ERR
            );
            let bytes = cf::data_bytes(data).expect("CFData");
            let text = std::str::from_utf8(&bytes).expect("UTF-8 plist");
            assert!(text.starts_with("<plist version=\"1.0\">") || text.starts_with("<?xml "));
            assert!(text.contains("</plist>"));
            assert_eq!(
                text.contains("<!DOCTYPE plist PUBLIC"),
                data_format == K_PM_DATA_FORMAT_XML_DEFAULT
            );
            let root = plist::parse(&bytes).expect("a standard Apple plist");
            assert_eq!(root.get(PM_ORIENTATION).and_then(Value::as_i64), Some(4));
            assert_eq!(root.get(PM_SCALE), Some(&Value::Real(72.0)));
            assert_eq!(root.get(PM_PAPER_WIDTH), Some(&Value::Real(612.0)));
            assert_eq!(root.get(PM_PAPER_HEIGHT), Some(&Value::Real(792.0)));
            let entries = root
                .get(PM_EXTENDED_DATA)
                .and_then(Value::as_array)
                .expect("extended data");
            assert_eq!(entries.len(), 1);
            assert_eq!(
                entries[0].get(PM_CREATOR).and_then(Value::as_i64),
                Some(i64::from(0x4d53_5744_u32))
            );
            assert_eq!(
                entries[0]
                    .get(PM_DATA)
                    .and_then(Value::as_array)
                    .map(<[_]>::len),
                Some(ext.len())
            );

            let mut restored = std::ptr::null();
            assert_eq!(
                unsafe { PMPageFormatCreateWithDataRepresentation(data, &mut restored) },
                NO_ERR
            );
            let mut orientation = 0;
            let mut scale = 0.0;
            assert_eq!(
                unsafe { PMGetOrientation(restored, &mut orientation) },
                NO_ERR
            );
            assert_eq!(unsafe { PMGetScale(restored, &mut scale) }, NO_ERR);
            assert_eq!(orientation, K_PM_REVERSE_LANDSCAPE);
            assert_eq!(scale, 72.0);
            let mut paper = std::ptr::null();
            assert_eq!(
                unsafe { PMGetPageFormatPaper(restored, &mut paper) },
                NO_ERR
            );
            let mut margins = PMPaperMargins::ZERO;
            assert_eq!(unsafe { PMPaperGetMargins(paper, &mut margins) }, NO_ERR);
            assert_eq!(margins, PMPaperMargins::ZERO);

            let mut reencoded = std::ptr::null();
            assert_eq!(
                unsafe {
                    PMPageFormatCreateDataRepresentation(restored, &mut reencoded, data_format)
                },
                NO_ERR
            );
            assert_eq!(cf::data_bytes(reencoded).expect("CFData"), bytes);

            // SAFETY: +1 objects created above.
            unsafe {
                corefoundation::api::CFRelease(reencoded);
                corefoundation::api::CFRelease(restored);
                corefoundation::api::CFRelease(data);
            }
        }
        assert_eq!(unsafe { PMRelease(format) }, NO_ERR);
    }

    #[test]
    fn parses_a_hand_written_apple_plist_page_format() {
        let plist = r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
	<key>PMPageFormatVersion</key>
	<integer>1</integer>
	<key>PMOrientation</key>
	<integer>3</integer>
	<key>PMScale</key>
	<real>125.5</real>
	<key>PMPaperWidth</key>
	<real>500</real>
	<key>PMPaperHeight</key>
	<real>700</real>
	<key>PMPaperMargins</key>
	<array>
		<real>10</real>
		<real>20</real>
		<real>30</real>
		<real>40</real>
	</array>
	<key>PMPaperID</key>
	<string>com.example.custom</string>
	<key>PMPaperName</key>
	<string>Custom</string>
	<key>PMPrinterID</key>
	<string>com.example.printer</string>
</dict>
</plist>"#;
        let data = cf::Retained::new(corefoundation::collections::new_data(
            plist.as_bytes().to_vec(),
        ));
        let mut restored = std::ptr::null();
        assert_eq!(
            unsafe { PMPageFormatCreateWithDataRepresentation(data.as_ptr(), &mut restored) },
            NO_ERR
        );
        let mut orientation = 0;
        let mut scale = 0.0;
        assert_eq!(
            unsafe { PMGetOrientation(restored, &mut orientation) },
            NO_ERR
        );
        assert_eq!(unsafe { PMGetScale(restored, &mut scale) }, NO_ERR);
        assert_eq!(orientation, K_PM_REVERSE_PORTRAIT);
        assert_eq!(scale, 125.5);
        let mut paper = std::ptr::null();
        assert_eq!(
            unsafe { PMGetPageFormatPaper(restored, &mut paper) },
            NO_ERR
        );
        let mut margins = PMPaperMargins::ZERO;
        assert_eq!(unsafe { PMPaperGetMargins(paper, &mut margins) }, NO_ERR);
        assert_eq!(
            margins,
            PMPaperMargins {
                top: 10.0,
                bottom: 20.0,
                left: 30.0,
                right: 40.0,
            }
        );
        let mut page_rect = PMRect::default_for_test();
        assert_eq!(
            unsafe { PMGetAdjustedPageRect(restored, &mut page_rect) },
            NO_ERR
        );
        assert_eq!(
            page_rect,
            PMRect {
                top: 20.0,
                left: 40.0,
                bottom: 690.0,
                right: 470.0,
            }
        );
        assert_eq!(unsafe { PMRelease(restored) }, NO_ERR);
    }

    #[test]
    fn rejects_illegal_xml_control_characters_in_both_formats() {
        let margins = PMPaperMargins::ZERO;
        let id = cf::cf_string("com.example.paper");
        let name = cf::cf_string("bad\u{1}name");
        let mut paper = std::ptr::null();
        // SAFETY: valid output, margins and CFStrings.
        assert_eq!(
            unsafe {
                PMPaperCreateCustom(
                    std::ptr::null(),
                    id.as_ptr(),
                    name.as_ptr(),
                    100.0,
                    100.0,
                    &margins,
                    &mut paper,
                )
            },
            NO_ERR
        );
        let mut format = std::ptr::null();
        assert_eq!(
            unsafe { PMCreatePageFormatWithPMPaper(&mut format, paper) },
            NO_ERR
        );
        assert_eq!(unsafe { PMRelease(paper) }, NO_ERR);
        for data_format in [K_PM_DATA_FORMAT_XML_DEFAULT, K_PM_DATA_FORMAT_XML_MINIMAL] {
            let mut data = 0x1 as CFTypeRef;
            assert_eq!(
                unsafe { PMPageFormatCreateDataRepresentation(format, &mut data, data_format) },
                K_PM_GENERAL_ERROR,
                "format {data_format} must reject an illegal control character"
            );
            assert!(data.is_null(), "no data is published on failure");
        }
        assert_eq!(unsafe { PMRelease(format) }, NO_ERR);
    }

    #[test]
    fn rejects_malformed_numeric_plist_fields() {
        // `0` is a valid margin, so without strict parsing these would silently
        // decode to zero instead of being refused.
        for bad in ["<real>oops</real>", "<integer>oops</integer>"] {
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>PMPageFormatVersion</key>
    <integer>1</integer>
    <key>PMOrientation</key>
    <integer>1</integer>
    <key>PMScale</key>
    <real>100</real>
    <key>PMPaperWidth</key>
    <real>500</real>
    <key>PMPaperHeight</key>
    <real>700</real>
    <key>PMPaperMargins</key>
    <array>
        {bad}
        <real>20</real>
        <real>30</real>
        <real>40</real>
    </array>
    <key>PMPaperID</key>
    <string>com.example.custom</string>
    <key>PMPaperName</key>
    <string>Custom</string>
    <key>PMPrinterID</key>
    <string>com.example.printer</string>
</dict>
</plist>"#
            );
            let data = cf::Retained::new(corefoundation::collections::new_data(plist.into_bytes()));
            let mut restored = 0x1 as CFTypeRef;
            assert_eq!(
                unsafe { PMPageFormatCreateWithDataRepresentation(data.as_ptr(), &mut restored) },
                K_PM_INVALID_DATA_FORMAT,
                "{bad} must be refused"
            );
            assert!(restored.is_null());
        }
    }

    #[test]
    fn rejects_self_closing_and_non_canonical_numeric_tags_in_extended_data() {
        for bad in [
            "<integer/>",
            "<integer />",
            "<real/>",
            "<integer >oops</integer>",
            "<integer >42</integer>",
            "<real >oops</real>",
        ] {
            let plist = format!(
                r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>PMPageFormatVersion</key>
    <integer>1</integer>
    <key>PMOrientation</key>
    <integer>1</integer>
    <key>PMScale</key>
    <real>100</real>
    <key>PMPaperWidth</key>
    <real>500</real>
    <key>PMPaperHeight</key>
    <real>700</real>
    <key>PMPaperMargins</key>
    <array>
        <real>10</real>
        <real>20</real>
        <real>30</real>
        <real>40</real>
    </array>
    <key>PMPaperID</key>
    <string>com.example.custom</string>
    <key>PMPaperName</key>
    <string>Custom</string>
    <key>PMPrinterID</key>
    <string>com.example.printer</string>
    <key>PMExtendedData</key>
    <array>
        <dict>
            <key>PMCreator</key>
            <integer>1</integer>
            <key>PMData</key>
            <array>
                <integer>1</integer>
                {bad}
                <integer>2</integer>
            </array>
        </dict>
    </array>
</dict>
</plist>"#
            );
            let data = cf::Retained::new(corefoundation::collections::new_data(plist.into_bytes()));
            let mut restored = 0x1 as CFTypeRef;
            assert_eq!(
                unsafe { PMPageFormatCreateWithDataRepresentation(data.as_ptr(), &mut restored) },
                K_PM_INVALID_DATA_FORMAT,
                "{bad} in PMData must be refused rather than silently dropped"
            );
            assert!(restored.is_null());
        }
    }
}
