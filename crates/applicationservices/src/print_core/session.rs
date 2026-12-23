//! Print session objects (`PMSession.h`).

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;

use crate::cf::Retained;

use super::objects;
use super::types::{
    K_PM_DESTINATION_PRINTER, K_PM_GENERAL_ERROR, K_PM_INVALID_DESTINATION_TYPE,
    K_PM_INVALID_PAGE_FORMAT, K_PM_INVALID_PRINT_SESSION, K_PM_INVALID_PRINT_SETTINGS,
    K_PM_INVALID_PRINTER, K_PM_PORTRAIT, NO_ERR, OSStatus, PARAM_ERR, PMPaperMargins, PMRect,
    valid_destination, valid_orientation,
};

/// `OSStatus PMCreateSession(PMPrintSession *printSession)`
pub(crate) unsafe extern "C" fn PMCreateSession(session_out: *mut CFTypeRef) -> OSStatus {
    if session_out.is_null() {
        return PARAM_ERR;
    }
    let session = objects::make_session();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *session_out = session.into_raw() };
    NO_ERR
}

/// `OSStatus PMSessionDefaultPageFormat(PMPrintSession printSession, PMPageFormat pageFormat)`
///
/// Fills the supplied page format with the session's default values.
pub(crate) unsafe extern "C" fn PMSessionDefaultPageFormat(
    session: CFTypeRef,
    page_format: CFTypeRef,
) -> OSStatus {
    let printer_id = {
        let Some(sess) = (unsafe { objects::session(session) }) else {
            return K_PM_INVALID_PRINT_SESSION;
        };
        let printer_ptr = sess.current_printer.as_ptr();
        if printer_ptr.is_null() {
            std::ptr::null()
        } else {
            // SAFETY: the session retains a live printer.
            unsafe { objects::printer(printer_ptr) }
                .map(|printer| printer.id.as_ptr())
                .unwrap_or(std::ptr::null())
        }
    };
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    format.paper = if printer_id.is_null() {
        objects::make_default_letter_paper()
    } else {
        objects::make_paper(
            printer_id,
            objects::LETTER_ID,
            objects::LETTER_NAME,
            objects::LETTER_WIDTH,
            objects::LETTER_HEIGHT,
            PMPaperMargins::ZERO,
        )
    };
    format.orientation = K_PM_PORTRAIT;
    format.scale = 100.0;
    format.extended_data.clear();
    NO_ERR
}

/// `OSStatus PMSessionDefaultPrintSettings(PMPrintSession printSession, PMPrintSettings printSettings)`
///
/// Fills the supplied print settings with the session's default values.
pub(crate) unsafe extern "C" fn PMSessionDefaultPrintSettings(
    session: CFTypeRef,
    print_settings: CFTypeRef,
) -> OSStatus {
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    super::print_settings::reset_defaults(settings);
    NO_ERR
}

/// `OSStatus PMSessionValidatePageFormat(PMPrintSession printSession, PMPageFormat pageFormat, Boolean *changed)`
pub(crate) unsafe extern "C" fn PMSessionValidatePageFormat(
    session: CFTypeRef,
    page_format: CFTypeRef,
    changed_out: *mut u8,
) -> OSStatus {
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    let Some(format) = (unsafe { objects::page_format(page_format) }) else {
        return K_PM_INVALID_PAGE_FORMAT;
    };
    let mut changed = false;
    if !valid_orientation(format.orientation) {
        format.orientation = K_PM_PORTRAIT;
        changed = true;
    }
    if !format.scale.is_finite() || format.scale <= 0.0 {
        format.scale = 100.0;
        changed = true;
    }
    if unsafe { objects::paper(format.paper.as_ptr()) }.is_none() {
        format.paper = objects::make_default_letter_paper();
        changed = true;
    }
    if !changed_out.is_null() {
        // SAFETY: the caller supplied a writable `Boolean` when non-null.
        unsafe { *changed_out = u8::from(changed) };
    }
    NO_ERR
}

/// `OSStatus PMSessionValidatePrintSettings(PMPrintSession printSession, PMPrintSettings printSettings, Boolean *changed)`
pub(crate) unsafe extern "C" fn PMSessionValidatePrintSettings(
    session: CFTypeRef,
    print_settings: CFTypeRef,
    changed_out: *mut u8,
) -> OSStatus {
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    let mut changed = false;
    if settings.copies == 0 {
        settings.copies = 1;
        changed = true;
    }
    if settings.first_page == 0 {
        settings.first_page = 1;
        changed = true;
    }
    if settings.last_page == 0 {
        settings.last_page = objects::DEFAULT_LAST_PAGE;
        changed = true;
    }
    if !valid_destination(settings.destination_type) {
        settings.destination_type = K_PM_DESTINATION_PRINTER;
        changed = true;
    }
    if !changed_out.is_null() {
        // SAFETY: the caller supplied a writable `Boolean` when non-null.
        unsafe { *changed_out = u8::from(changed) };
    }
    NO_ERR
}

/// `OSStatus PMSessionBeginCGDocumentNoDialog(PMPrintSession printSession, PMPrintSettings printSettings, PMPageFormat pageFormat)`
pub(crate) unsafe extern "C" fn PMSessionBeginCGDocumentNoDialog(
    session: CFTypeRef,
    print_settings: CFTypeRef,
    page_format: CFTypeRef,
) -> OSStatus {
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    if unsafe { objects::page_format(page_format) }.is_none() {
        return K_PM_INVALID_PAGE_FORMAT;
    }
    if settings.destination_type != K_PM_DESTINATION_PRINTER {
        // FIXME (ACCURACY): there is no renderer or print backend behind a
        // file/FAX/preview destination; accepting the job would silently drop
        // every page, so refuse it at the point the guest can still react.
        eprintln!(
            "rosemary: PrintCore: destination {} has no rendering backend; printing refused",
            settings.destination_type
        );
        return K_PM_GENERAL_ERROR;
    }
    sess.doc_settings = Retained::retain(print_settings);
    sess.doc_page_format = Retained::retain(page_format);
    sess.cg_context = Retained::null();
    sess.page_frame = None;
    sess.error = NO_ERR;
    sess.document_started = true;
    sess.page_started = false;
    NO_ERR
}

/// `OSStatus PMSessionEndDocumentNoDialog(PMPrintSession printSession)`
pub(crate) unsafe extern "C" fn PMSessionEndDocumentNoDialog(session: CFTypeRef) -> OSStatus {
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    sess.document_started = false;
    sess.page_started = false;
    sess.doc_settings = Retained::null();
    sess.doc_page_format = Retained::null();
    sess.cg_context = Retained::null();
    sess.page_frame = None;
    NO_ERR
}

/// `OSStatus PMSessionBeginPageNoDialog(PMPrintSession printSession, PMPageFormat pageFormat, const PMRect *pageFrame)`
pub(crate) unsafe extern "C" fn PMSessionBeginPageNoDialog(
    session: CFTypeRef,
    page_format: CFTypeRef,
    page_frame: *const PMRect,
) -> OSStatus {
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    if !sess.document_started {
        return K_PM_GENERAL_ERROR;
    }
    if unsafe { objects::page_format(page_format) }.is_none() {
        return K_PM_INVALID_PAGE_FORMAT;
    }
    let frame = if page_frame.is_null() {
        None
    } else {
        // SAFETY: the caller passes a readable `PMRect` when non-null.
        Some(unsafe { *page_frame })
    };
    sess.page_frame = frame;
    sess.page_started = true;
    // A new page starts with a fresh graphics context (identity CTM).
    sess.cg_context = Retained::null();
    NO_ERR
}

/// `OSStatus PMSessionEndPageNoDialog(PMPrintSession printSession)`
pub(crate) unsafe extern "C" fn PMSessionEndPageNoDialog(session: CFTypeRef) -> OSStatus {
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    sess.page_started = false;
    NO_ERR
}

/// `OSStatus PMSessionGetCGGraphicsContext(PMPrintSession printSession, CGContextRef *contextP)`
pub(crate) unsafe extern "C" fn PMSessionGetCGGraphicsContext(
    session: CFTypeRef,
    context_out: *mut CFTypeRef,
) -> OSStatus {
    if context_out.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: always publish a defined null on error.
    unsafe { *context_out = std::ptr::null() };
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    if !sess.document_started {
        return K_PM_GENERAL_ERROR;
    }
    if sess.cg_context.is_null() {
        appkit::bootstrap();
        // SAFETY: appkit's bootstrap registered `__CGContext`; a null backing buffer
        // asks CoreGraphics to allocate a 1x1 RGBA surface for drawing calls to land on.
        let context = unsafe {
            appkit::cgcontext::CGBitmapContextCreate(
                std::ptr::null_mut(),
                1,
                1,
                8,
                0,
                std::ptr::null(),
                super::page_format::PRINT_BITMAP_INFO,
            )
        };
        if context.is_null() {
            return K_PM_GENERAL_ERROR;
        }
        sess.cg_context = Retained::new(context);
    }
    let context = sess.cg_context.as_ptr();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *context_out = context };
    NO_ERR
}

/// `OSStatus PMSessionGetCurrentPrinter(PMPrintSession printSession, PMPrinter *printer)`
///
/// Returns a borrowed printer owned by the session.
pub(crate) unsafe extern "C" fn PMSessionGetCurrentPrinter(
    session: CFTypeRef,
    printer_out: *mut CFTypeRef,
) -> OSStatus {
    if printer_out.is_null() {
        return PARAM_ERR;
    }
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    if sess.current_printer.is_null() {
        sess.current_printer = objects::make_default_printer();
    }
    let printer = sess.current_printer.as_ptr();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *printer_out = printer };
    NO_ERR
}

/// `OSStatus PMSessionSetCurrentPMPrinter(PMPrintSession printSession, PMPrinter printer)`
pub(crate) unsafe extern "C" fn PMSessionSetCurrentPMPrinter(
    session: CFTypeRef,
    printer: CFTypeRef,
) -> OSStatus {
    if unsafe { objects::printer(printer) }.is_none() {
        return K_PM_INVALID_PRINTER;
    }
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    sess.current_printer = Retained::retain(printer);
    NO_ERR
}

/// `OSStatus PMSessionCreatePageFormatList(PMPrintSession printSession, PMPrinter printer, CFArrayRef *pageFormatList)`
pub(crate) unsafe extern "C" fn PMSessionCreatePageFormatList(
    session: CFTypeRef,
    printer: CFTypeRef,
    page_format_list_out: *mut CFTypeRef,
) -> OSStatus {
    if page_format_list_out.is_null() {
        return PARAM_ERR;
    }
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    let printer_ptr = if printer.is_null() {
        if sess.current_printer.is_null() {
            sess.current_printer = objects::make_default_printer();
        }
        sess.current_printer.as_ptr()
    } else {
        if unsafe { objects::printer(printer) }.is_none() {
            return K_PM_INVALID_PRINTER;
        }
        printer
    };
    let printer_id = {
        let Some(printer_obj) = (unsafe { objects::printer(printer_ptr) }) else {
            return K_PM_INVALID_PRINTER;
        };
        printer_obj.id.as_ptr()
    };
    let letter = objects::make_paper(
        printer_id,
        objects::LETTER_ID,
        objects::LETTER_NAME,
        objects::LETTER_WIDTH,
        objects::LETTER_HEIGHT,
        PMPaperMargins::ZERO,
    );
    let a4 = objects::make_paper(
        printer_id,
        objects::A4_ID,
        objects::A4_NAME,
        objects::A4_WIDTH,
        objects::A4_HEIGHT,
        PMPaperMargins::ZERO,
    );
    let format_letter = objects::make_page_format_with_paper(letter.as_ptr());
    let format_a4 = objects::make_page_format_with_paper(a4.as_ptr());
    let values = [format_letter.as_ptr(), format_a4.as_ptr()];
    let array =
        corefoundation::collections::new_array(&values, Policy::from_type_callbacks(), false);
    if array.is_null() {
        return K_PM_GENERAL_ERROR;
    }
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *page_format_list_out = array };
    NO_ERR
}

/// `OSStatus PMSessionCopyDestinationFormat(PMPrintSession printSession, PMPrintSettings printSettings, CFStringRef *destinationFormat)`
pub(crate) unsafe extern "C" fn PMSessionCopyDestinationFormat(
    session: CFTypeRef,
    print_settings: CFTypeRef,
    format_out: *mut CFTypeRef,
) -> OSStatus {
    if format_out.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: always publish a defined null on error.
    unsafe { *format_out = std::ptr::null() };
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    let format = Retained::retain(settings.destination_format.as_ptr()).into_raw();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *format_out = format };
    NO_ERR
}

/// `OSStatus PMSessionCopyDestinationLocation(PMPrintSession printSession, PMPrintSettings printSettings, CFURLRef *destinationLocation)`
pub(crate) unsafe extern "C" fn PMSessionCopyDestinationLocation(
    session: CFTypeRef,
    print_settings: CFTypeRef,
    location_out: *mut CFTypeRef,
) -> OSStatus {
    if location_out.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: always publish a defined null on error.
    unsafe { *location_out = std::ptr::null() };
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    let location = Retained::retain(settings.destination_location.as_ptr()).into_raw();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *location_out = location };
    NO_ERR
}

/// `OSStatus PMSessionGetDestinationType(PMPrintSession printSession, PMPrintSettings printSettings, PMDestinationType *destTypeP)`
///
/// `PMDestinationType` is a `UInt16`, so exactly two bytes are written.
pub(crate) unsafe extern "C" fn PMSessionGetDestinationType(
    session: CFTypeRef,
    print_settings: CFTypeRef,
    dest_type_out: *mut u16,
) -> OSStatus {
    if dest_type_out.is_null() {
        return PARAM_ERR;
    }
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    // SAFETY: the caller supplied a writable `UInt16` output pointer.
    unsafe { *dest_type_out = settings.destination_type };
    NO_ERR
}

/// `OSStatus PMSessionSetDestination(PMPrintSession printSession, PMPrintSettings printSettings, PMDestinationType destType, CFStringRef destFormat, CFURLRef destLocation)`
pub(crate) unsafe extern "C" fn PMSessionSetDestination(
    session: CFTypeRef,
    print_settings: CFTypeRef,
    dest_type: u16,
    dest_format: CFTypeRef,
    dest_location: CFTypeRef,
) -> OSStatus {
    if unsafe { objects::session(session) }.is_none() {
        return K_PM_INVALID_PRINT_SESSION;
    }
    if !valid_destination(dest_type) {
        return K_PM_INVALID_DESTINATION_TYPE;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    settings.destination_type = dest_type;
    settings.destination_format = Retained::retain(dest_format);
    settings.destination_location = Retained::retain(dest_location);
    NO_ERR
}

/// `OSStatus PMSessionError(PMPrintSession printSession)`
pub(crate) unsafe extern "C" fn PMSessionError(session: CFTypeRef) -> OSStatus {
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return if session.is_null() {
            PARAM_ERR
        } else {
            K_PM_INVALID_PRINT_SESSION
        };
    };
    sess.error
}

/// `OSStatus PMSessionSetError(PMPrintSession printSession, OSStatus printError)`
pub(crate) unsafe extern "C" fn PMSessionSetError(session: CFTypeRef, error: OSStatus) -> OSStatus {
    let Some(sess) = (unsafe { objects::session(session) }) else {
        return K_PM_INVALID_PRINT_SESSION;
    };
    sess.error = error;
    NO_ERR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cf;
    use crate::print_core::objects::{DEFAULT_LAST_PAGE, PMRelease};
    use crate::print_core::page_format::PMCreatePageFormat;
    use crate::print_core::print_settings::{
        PMCopyPrintSettings, PMCreatePrintSettings, PMSetCopies, PMSetFirstPage, PMSetLastPage,
    };
    use crate::print_core::printer::PMPrinterCreateFromPrinterID;
    use crate::print_core::types::{K_PM_DESTINATION_FILE, K_PM_INVALID_DESTINATION_TYPE};

    fn create_session() -> CFTypeRef {
        let mut session = std::ptr::null();
        assert_eq!(unsafe { PMCreateSession(&mut session) }, NO_ERR);
        assert!(!session.is_null());
        session
    }

    fn create_settings() -> CFTypeRef {
        let mut settings = std::ptr::null();
        assert_eq!(unsafe { PMCreatePrintSettings(&mut settings) }, NO_ERR);
        settings
    }

    fn create_page_format() -> CFTypeRef {
        let mut format = std::ptr::null();
        assert_eq!(unsafe { PMCreatePageFormat(&mut format) }, NO_ERR);
        format
    }

    fn release(pointer: CFTypeRef) {
        if !pointer.is_null() {
            // SAFETY: +1 object created by the tests.
            unsafe { corefoundation::api::CFRelease(pointer) };
        }
    }

    #[test]
    fn defaults_destination_and_validation_round_trip() {
        let session = create_session();
        let settings = create_settings();
        let format = create_page_format();

        let mut buf = [0xAAu8; 8];
        // SAFETY: writable buffer at least 2 bytes.
        assert_eq!(
            unsafe {
                PMSessionGetDestinationType(session, settings, buf.as_mut_ptr().cast::<u16>())
            },
            NO_ERR
        );
        assert_eq!(
            u16::from_ne_bytes([buf[0], buf[1]]),
            K_PM_DESTINATION_PRINTER
        );
        assert_eq!(&buf[2..], &[0xAA; 6], "PMDestinationType is a 2-byte write");

        let mut default_format = 1usize as CFTypeRef;
        let mut default_location = 1usize as CFTypeRef;
        assert_eq!(
            unsafe { PMSessionCopyDestinationFormat(session, settings, &mut default_format) },
            NO_ERR
        );
        assert!(default_format.is_null());
        assert_eq!(
            unsafe { PMSessionCopyDestinationLocation(session, settings, &mut default_location) },
            NO_ERR
        );
        assert!(default_location.is_null());

        let format_string = cf::cf_string("com.adobe.pdf");
        let path_string = cf::cf_string("/tmp/rosemary-print.pdf");
        // SAFETY: valid CFString input.
        let url = unsafe {
            corefoundation::api::CFURLCreateWithFileSystemPath(
                std::ptr::null(),
                path_string.as_ptr(),
                0,
                0,
            )
        };
        assert!(!url.is_null());
        assert_eq!(
            unsafe {
                PMSessionSetDestination(
                    session,
                    settings,
                    K_PM_DESTINATION_FILE,
                    format_string.as_ptr(),
                    url,
                )
            },
            NO_ERR
        );
        drop(format_string);
        // SAFETY: +1 URL from CFURLCreateWithFileSystemPath.
        unsafe { corefoundation::api::CFRelease(url) };

        let mut dest_type = 0u16;
        assert_eq!(
            unsafe { PMSessionGetDestinationType(session, settings, &mut dest_type) },
            NO_ERR
        );
        assert_eq!(dest_type, K_PM_DESTINATION_FILE);

        let mut copied_format = std::ptr::null();
        let mut copied_location = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionCopyDestinationFormat(session, settings, &mut copied_format) },
            NO_ERR
        );
        assert_eq!(
            cf::string_utf8(copied_format).as_deref(),
            Some("com.adobe.pdf")
        );
        assert_eq!(
            unsafe { PMSessionCopyDestinationLocation(session, settings, &mut copied_location) },
            NO_ERR
        );
        assert!(!copied_location.is_null());
        release(copied_format);
        release(copied_location);
        assert_ne!(
            unsafe {
                PMSessionSetDestination(session, settings, 99, std::ptr::null(), std::ptr::null())
            },
            NO_ERR
        );

        // Copying print settings carries the destination with it.
        let copy = create_settings();
        assert_eq!(unsafe { PMCopyPrintSettings(settings, copy) }, NO_ERR);
        let mut copied_type = 0u16;
        assert_eq!(
            unsafe { PMSessionGetDestinationType(session, copy, &mut copied_type) },
            NO_ERR
        );
        assert_eq!(copied_type, K_PM_DESTINATION_FILE);
        let mut copy_format = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionCopyDestinationFormat(session, copy, &mut copy_format) },
            NO_ERR
        );
        assert_eq!(
            cf::string_utf8(copy_format).as_deref(),
            Some("com.adobe.pdf")
        );
        release(copy_format);

        // Validation writes one Boolean byte and leaves valid objects unchanged.
        let mut changed_buf = [0xAAu8; 4];
        assert_eq!(
            unsafe { PMSessionValidatePageFormat(session, format, changed_buf.as_mut_ptr()) },
            NO_ERR
        );
        assert_eq!(changed_buf[0], 0);
        assert_eq!(&changed_buf[1..], &[0xAA; 3]);
        assert_eq!(
            unsafe { PMSessionValidatePrintSettings(session, settings, changed_buf.as_mut_ptr()) },
            NO_ERR
        );
        assert_eq!(changed_buf[0], 0);

        // Default resets mutated page format and print settings.
        assert_eq!(
            unsafe { crate::print_core::page_format::PMSetOrientation(format, 2, 0) },
            NO_ERR
        );
        assert_eq!(
            unsafe { crate::print_core::page_format::PMSetScale(format, 55.0) },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMSessionDefaultPageFormat(session, format) },
            NO_ERR
        );
        let mut orientation = 0u16;
        let mut scale = 0.0;
        assert_eq!(
            unsafe { crate::print_core::page_format::PMGetOrientation(format, &mut orientation) },
            NO_ERR
        );
        assert_eq!(
            unsafe { crate::print_core::page_format::PMGetScale(format, &mut scale) },
            NO_ERR
        );
        assert_eq!((orientation, scale), (K_PM_PORTRAIT, 100.0));

        assert_eq!(unsafe { PMSetCopies(settings, 7, 0) }, NO_ERR);
        assert_eq!(unsafe { PMSetFirstPage(settings, 4, 0) }, NO_ERR);
        assert_eq!(unsafe { PMSetLastPage(settings, 8, 0) }, NO_ERR);
        assert_eq!(
            unsafe { PMSessionDefaultPrintSettings(session, settings) },
            NO_ERR
        );
        let mut copies = 0;
        assert_eq!(
            unsafe { crate::print_core::print_settings::PMGetCopies(settings, &mut copies) },
            NO_ERR
        );
        assert_eq!(copies, 1);
        // SAFETY: live settings object.
        let live = unsafe { objects::print_settings(settings) }.expect("settings");
        assert_eq!(live.first_page, 1);
        assert_eq!(live.last_page, DEFAULT_LAST_PAGE);
        assert!(live.job_name.is_null());
        assert!(live.destination_format.is_null());
        assert!(live.destination_location.is_null());
        assert_eq!(live.destination_type, K_PM_DESTINATION_PRINTER);

        assert_eq!(unsafe { PMSessionError(session) }, 0);
        assert_eq!(unsafe { PMSessionSetError(session, 128) }, NO_ERR);
        assert_eq!(unsafe { PMSessionError(session) }, 128);
        assert_eq!(unsafe { PMSessionSetError(session, 0) }, NO_ERR);

        release(copy);
        release(format);
        release(settings);
        release(session);
    }

    #[test]
    fn current_printer_and_page_format_list_work() {
        let session = create_session();
        let mut printer = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionGetCurrentPrinter(session, &mut printer) },
            NO_ERR
        );
        assert!(!printer.is_null());
        let mut printer_id = std::ptr::null();
        // SAFETY: live printer.
        let _ = printer_id;
        printer_id = unsafe { crate::print_core::printer::PMPrinterGetID(printer) };
        assert!(!printer_id.is_null());

        let custom_id = cf::cf_string("com.example.custom");
        // SAFETY: valid CFString.
        let custom_printer = unsafe { PMPrinterCreateFromPrinterID(custom_id.as_ptr()) };
        assert!(!custom_printer.is_null());
        assert_eq!(
            unsafe { PMSessionSetCurrentPMPrinter(session, custom_printer) },
            NO_ERR
        );
        // The session retains the printer after our reference goes away.
        assert_eq!(unsafe { PMRelease(custom_printer) }, NO_ERR);
        let mut current = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionGetCurrentPrinter(session, &mut current) },
            NO_ERR
        );
        assert_eq!(current, custom_printer);
        // SAFETY: live printer retained by session.
        let got_id = unsafe { crate::print_core::printer::PMPrinterGetID(current) };
        assert_eq!(
            cf::string_utf8(got_id).as_deref(),
            Some("com.example.custom")
        );

        let mut list = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionCreatePageFormatList(session, std::ptr::null(), &mut list) },
            NO_ERR
        );
        assert!(!list.is_null());
        // SAFETY: live CFArray output from CreatePageFormatList.
        let count = unsafe { corefoundation::api::CFArrayGetCount(list) };
        assert_eq!(count, 2);
        // SAFETY: valid index.
        let first = unsafe { corefoundation::api::CFArrayGetValueAtIndex(list, 0) };
        assert!(!first.is_null());
        let mut orientation = 0u16;
        assert_eq!(
            unsafe { crate::print_core::page_format::PMGetOrientation(first, &mut orientation) },
            NO_ERR
        );
        assert_eq!(orientation, K_PM_PORTRAIT);

        release(list);
        release(session);
    }

    #[test]
    fn document_and_page_lifecycle_with_cg_context() {
        appkit::bootstrap();
        let session = create_session();
        let settings = create_settings();
        let format = create_page_format();
        let frame = PMRect {
            top: 0.0,
            left: 0.0,
            bottom: 612.0,
            right: 792.0,
        };

        let document = cf::cf_string("Lifecycle Test");
        assert_eq!(
            unsafe {
                crate::print_core::print_settings::PMPrintSettingsSetJobName(
                    settings,
                    document.as_ptr(),
                )
            },
            NO_ERR
        );
        drop(document);

        assert_eq!(
            unsafe { PMSessionBeginCGDocumentNoDialog(session, settings, format) },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMSessionBeginPageNoDialog(session, format, &frame) },
            NO_ERR
        );
        // SAFETY: live session object.
        let live = unsafe { objects::session(session) }.expect("session");
        assert!(live.document_started);
        assert!(live.page_started);
        assert_eq!(live.page_frame, Some(frame));

        let mut context = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionGetCGGraphicsContext(session, &mut context) },
            NO_ERR
        );
        assert!(!context.is_null());
        // SAFETY: a live `CGContextRef` returned by the session.
        unsafe {
            appkit::cgcontext::CGContextTranslateCTM(context, 1.0, 2.0);
            appkit::cgcontext::CGContextScaleCTM(context, 1.0, 0.5);
        }
        let mut context_again = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionGetCGGraphicsContext(session, &mut context_again) },
            NO_ERR
        );
        assert_eq!(context, context_again);

        assert_eq!(unsafe { PMSessionEndPageNoDialog(session) }, NO_ERR);
        assert_eq!(
            unsafe { PMSessionBeginPageNoDialog(session, format, std::ptr::null()) },
            NO_ERR
        );
        let mut fresh_context = std::ptr::null();
        assert_eq!(
            unsafe { PMSessionGetCGGraphicsContext(session, &mut fresh_context) },
            NO_ERR
        );
        assert!(!fresh_context.is_null());
        assert_eq!(unsafe { PMSessionEndPageNoDialog(session) }, NO_ERR);
        assert_eq!(unsafe { PMSessionEndDocumentNoDialog(session) }, NO_ERR);
        // SAFETY: live session object.
        let live = unsafe { objects::session(session) }.expect("session");
        assert!(!live.document_started);
        assert!(!live.page_started);
        assert!(live.cg_context.is_null());

        release(format);
        release(settings);
        release(session);
    }

    #[test]
    fn a_file_destination_is_refused_without_a_renderer() {
        let session = create_session();
        let settings = create_settings();
        let format = create_page_format();
        assert_eq!(
            unsafe {
                PMSessionSetDestination(
                    session,
                    settings,
                    K_PM_DESTINATION_FILE,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMSessionBeginCGDocumentNoDialog(session, settings, format) },
            K_PM_GENERAL_ERROR
        );
        // SAFETY: a live session this test made.
        let live = unsafe { objects::session(session) }.expect("session");
        assert!(!live.document_started);
        assert!(live.doc_settings.is_null());

        // The printer destination still starts a document.
        assert_eq!(
            unsafe {
                PMSessionSetDestination(
                    session,
                    settings,
                    K_PM_DESTINATION_PRINTER,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMSessionBeginCGDocumentNoDialog(session, settings, format) },
            NO_ERR
        );
        assert_eq!(unsafe { PMSessionEndDocumentNoDialog(session) }, NO_ERR);

        release(format);
        release(settings);
        release(session);
    }

    #[test]
    fn page_and_context_require_a_started_document() {
        let session = create_session();
        let settings = create_settings();
        let format = create_page_format();
        let mut context = 1usize as CFTypeRef;

        // Neither a page nor a 1x1 graphics context exists before a document.
        assert_eq!(
            unsafe { PMSessionBeginPageNoDialog(session, format, std::ptr::null()) },
            K_PM_GENERAL_ERROR
        );
        assert_eq!(
            unsafe { PMSessionGetCGGraphicsContext(session, &mut context) },
            K_PM_GENERAL_ERROR
        );
        assert!(context.is_null());

        // Refusing a file destination must not leave a started document behind.
        assert_eq!(
            unsafe {
                PMSessionSetDestination(
                    session,
                    settings,
                    K_PM_DESTINATION_FILE,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMSessionBeginCGDocumentNoDialog(session, settings, format) },
            K_PM_GENERAL_ERROR
        );
        assert_eq!(
            unsafe { PMSessionBeginPageNoDialog(session, format, std::ptr::null()) },
            K_PM_GENERAL_ERROR
        );
        context = 1usize as CFTypeRef;
        assert_eq!(
            unsafe { PMSessionGetCGGraphicsContext(session, &mut context) },
            K_PM_GENERAL_ERROR
        );
        assert!(context.is_null());

        // After ending a valid document, neither call succeeds again.
        assert_eq!(
            unsafe {
                PMSessionSetDestination(
                    session,
                    settings,
                    K_PM_DESTINATION_PRINTER,
                    std::ptr::null(),
                    std::ptr::null(),
                )
            },
            NO_ERR
        );
        assert_eq!(
            unsafe { PMSessionBeginCGDocumentNoDialog(session, settings, format) },
            NO_ERR
        );
        assert_eq!(unsafe { PMSessionEndDocumentNoDialog(session) }, NO_ERR);
        assert_eq!(
            unsafe { PMSessionBeginPageNoDialog(session, format, std::ptr::null()) },
            K_PM_GENERAL_ERROR
        );
        context = 1usize as CFTypeRef;
        assert_eq!(
            unsafe { PMSessionGetCGGraphicsContext(session, &mut context) },
            K_PM_GENERAL_ERROR
        );
        assert!(context.is_null());

        release(format);
        release(settings);
        release(session);
    }

    #[test]
    fn null_and_wrong_type_arguments_are_rejected() {
        let session = create_session();
        let settings = create_settings();
        let format = create_page_format();
        assert_eq!(unsafe { PMCreateSession(std::ptr::null_mut()) }, PARAM_ERR);
        assert_eq!(
            unsafe { PMSessionGetDestinationType(session, settings, std::ptr::null_mut()) },
            PARAM_ERR
        );
        assert_eq!(
            unsafe { PMSessionCopyDestinationFormat(session, settings, std::ptr::null_mut()) },
            PARAM_ERR
        );
        assert_eq!(
            unsafe {
                PMSessionSetDestination(session, settings, 99, std::ptr::null(), std::ptr::null())
            },
            K_PM_INVALID_DESTINATION_TYPE
        );
        assert_ne!(
            unsafe { PMSessionSetCurrentPMPrinter(session, format) },
            NO_ERR
        );
        assert_ne!(
            unsafe { PMSessionDefaultPageFormat(session, settings) },
            NO_ERR
        );
        assert_ne!(
            unsafe { PMSessionDefaultPrintSettings(session, format) },
            NO_ERR
        );
        assert_ne!(
            unsafe { PMSessionBeginCGDocumentNoDialog(session, format, format) },
            NO_ERR
        );
        release(format);
        release(settings);
        release(session);
    }
}
