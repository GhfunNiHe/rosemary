//! Printer objects (`PMPrinter.h`).

use corefoundation::base::CFTypeRef;

use super::objects;
use super::types::{K_PM_INVALID_PRINTER, NO_ERR, OSStatus, PARAM_ERR, PMResolution};

/// `PMPrinter PMPrinterCreateFromPrinterID(CFStringRef printerID)`
pub(crate) unsafe extern "C" fn PMPrinterCreateFromPrinterID(printer_id: CFTypeRef) -> CFTypeRef {
    if printer_id.is_null() {
        return std::ptr::null();
    }
    if crate::cf::string_utf8(printer_id).is_none() {
        return std::ptr::null();
    }
    objects::make_printer_from_id(printer_id).into_raw()
}

/// `CFStringRef PMPrinterGetID(PMPrinter printer)`
///
/// Returns a borrowed string owned by the printer.
pub(crate) unsafe extern "C" fn PMPrinterGetID(printer: CFTypeRef) -> CFTypeRef {
    let Some(printer) = (unsafe { objects::printer(printer) }) else {
        return std::ptr::null();
    };
    printer.id.as_ptr()
}

/// `OSStatus PMPrinterGetOutputResolution(PMPrinter printer, PMPrintSettings printSettings, PMResolution *resolutionP)`
pub(crate) unsafe extern "C" fn PMPrinterGetOutputResolution(
    printer: CFTypeRef,
    _print_settings: CFTypeRef,
    resolution_out: *mut PMResolution,
) -> OSStatus {
    if resolution_out.is_null() {
        return PARAM_ERR;
    }
    let Some(printer) = (unsafe { objects::printer(printer) }) else {
        return K_PM_INVALID_PRINTER;
    };
    // SAFETY: the caller supplied a writable `PMResolution` output pointer.
    unsafe { *resolution_out = printer.resolution };
    NO_ERR
}

/// `OSStatus PMPrinterGetPaperList(PMPrinter printer, CFArrayRef *paperList)`
///
/// Returns a borrowed array owned by the printer.
pub(crate) unsafe extern "C" fn PMPrinterGetPaperList(
    printer: CFTypeRef,
    paper_list_out: *mut CFTypeRef,
) -> OSStatus {
    if paper_list_out.is_null() {
        return PARAM_ERR;
    }
    let Some(printer) = (unsafe { objects::printer(printer) }) else {
        return K_PM_INVALID_PRINTER;
    };
    if printer.paper_list.is_null() {
        let printer_id = printer.id.as_ptr();
        printer.paper_list = objects::default_paper_list(printer_id);
    }
    let list = printer.paper_list.as_ptr();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *paper_list_out = list };
    NO_ERR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cf;
    use crate::print_core::objects::{DEFAULT_RESOLUTION, PMRelease};
    use crate::print_core::types::{K_PM_INVALID_PRINTER, PMResolution};

    #[test]
    fn printer_id_resolution_and_paper_list_work() {
        let printer_id = cf::cf_string("com.example.printer");
        // SAFETY: valid CFString.
        let printer = unsafe { PMPrinterCreateFromPrinterID(printer_id.as_ptr()) };
        assert!(!printer.is_null());
        // SAFETY: live printer object.
        let got_id = unsafe { PMPrinterGetID(printer) };
        assert_eq!(
            cf::string_utf8(got_id).as_deref(),
            Some("com.example.printer")
        );

        let mut resolution = PMResolution {
            h_res: 0.0,
            v_res: 0.0,
        };
        assert_eq!(
            unsafe { PMPrinterGetOutputResolution(printer, std::ptr::null(), &mut resolution) },
            NO_ERR
        );
        assert_eq!(
            resolution,
            PMResolution {
                h_res: DEFAULT_RESOLUTION,
                v_res: DEFAULT_RESOLUTION,
            }
        );

        let mut list = std::ptr::null();
        assert_eq!(unsafe { PMPrinterGetPaperList(printer, &mut list) }, NO_ERR);
        assert!(!list.is_null());
        // SAFETY: live CFArray returned by the printer.
        let mut list_again = std::ptr::null();
        assert_eq!(
            unsafe { PMPrinterGetPaperList(printer, &mut list_again) },
            NO_ERR
        );
        assert_eq!(list, list_again);
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetCount(list) },
            2,
            "Letter and A4"
        );

        assert_eq!(unsafe { PMRelease(printer) }, NO_ERR);
        assert!(unsafe { PMPrinterCreateFromPrinterID(std::ptr::null()) }.is_null());
        assert!(unsafe { PMPrinterGetID(std::ptr::null()) }.is_null());
        assert_eq!(
            unsafe {
                PMPrinterGetOutputResolution(std::ptr::null(), std::ptr::null(), &mut resolution)
            },
            K_PM_INVALID_PRINTER
        );

        // Word's custom-paper path: create paper with this printer, read its
        // printer ID back, and recreate the printer from that ID.
        let printer_id = cf::cf_string("com.example.word-printer");
        // SAFETY: valid CFString.
        let printer = unsafe { PMPrinterCreateFromPrinterID(printer_id.as_ptr()) };
        assert!(!printer.is_null());
        let margins = crate::print_core::types::PMPaperMargins {
            top: 10.0,
            bottom: 20.0,
            left: 30.0,
            right: 40.0,
        };
        let id = cf::cf_string("com.example.paper");
        let name = cf::cf_string("Custom Paper");
        let mut paper = std::ptr::null();
        // SAFETY: valid printer, strings, margins pointer, and output pointer.
        assert_eq!(
            unsafe {
                crate::print_core::page_format::PMPaperCreateCustom(
                    printer,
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
        let mut got_printer_id = std::ptr::null();
        // SAFETY: live paper and writable output pointer.
        assert_eq!(
            unsafe {
                crate::print_core::page_format::PMPaperGetPrinterID(paper, &mut got_printer_id)
            },
            NO_ERR
        );
        assert_eq!(
            cf::string_utf8(got_printer_id).as_deref(),
            Some("com.example.word-printer")
        );
        // SAFETY: borrowed CFString from paper.
        let recreated = unsafe { PMPrinterCreateFromPrinterID(got_printer_id) };
        assert!(!recreated.is_null());
        // SAFETY: live recreated printer.
        let recreated_id = unsafe { PMPrinterGetID(recreated) };
        assert_eq!(
            cf::string_utf8(recreated_id).as_deref(),
            Some("com.example.word-printer")
        );
        let mut ppd_name = std::ptr::null();
        // SAFETY: live paper and writable output pointer.
        assert_eq!(
            unsafe { crate::print_core::page_format::PMPaperGetPPDPaperName(paper, &mut ppd_name) },
            NO_ERR
        );
        assert_eq!(cf::string_utf8(ppd_name).as_deref(), Some("Custom Paper"));

        // SAFETY: +1 objects created in this test.
        unsafe {
            corefoundation::api::CFRelease(paper);
        }
        assert_eq!(unsafe { PMRelease(recreated) }, NO_ERR);
        assert_eq!(unsafe { PMRelease(printer) }, NO_ERR);
    }
}
