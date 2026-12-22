//! Print settings objects (`PMPrintSettings.h`).

use corefoundation::base::CFTypeRef;

use crate::cf::Retained;

use super::objects::{self, PrintSettings};
use super::types::{
    K_PM_DESTINATION_PRINTER, K_PM_INVALID_COPIES, K_PM_INVALID_FIRST_PAGE, K_PM_INVALID_LAST_PAGE,
    K_PM_INVALID_PRINT_SETTINGS, NO_ERR, OSStatus, PARAM_ERR,
};

pub(crate) fn reset_defaults(settings: &mut PrintSettings) {
    settings.copies = 1;
    settings.first_page = 1;
    settings.last_page = objects::DEFAULT_LAST_PAGE;
    settings.job_name = Retained::null();
    settings.destination_type = K_PM_DESTINATION_PRINTER;
    settings.destination_format = Retained::null();
    settings.destination_location = Retained::null();
}

/// `OSStatus PMCreatePrintSettings(PMPrintSettings *printSettings)`
pub(crate) unsafe extern "C" fn PMCreatePrintSettings(settings_out: *mut CFTypeRef) -> OSStatus {
    if settings_out.is_null() {
        return PARAM_ERR;
    }
    let settings = objects::make_default_print_settings();
    // SAFETY: the caller supplied a writable output pointer.
    unsafe { *settings_out = settings.into_raw() };
    NO_ERR
}

/// `OSStatus PMCopyPrintSettings(PMPrintSettings sourceSettings, PMPrintSettings targetSettings)`
pub(crate) unsafe extern "C" fn PMCopyPrintSettings(
    source_settings: CFTypeRef,
    target_settings: CFTypeRef,
) -> OSStatus {
    if source_settings.is_null() || target_settings.is_null() {
        return PARAM_ERR;
    }
    if source_settings == target_settings {
        return NO_ERR;
    }
    let Some(source) = (unsafe { objects::print_settings(source_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    let copies = source.copies;
    let first_page = source.first_page;
    let last_page = source.last_page;
    let job_name = Retained::retain(source.job_name.as_ptr());
    let destination_type = source.destination_type;
    let destination_format = Retained::retain(source.destination_format.as_ptr());
    let destination_location = Retained::retain(source.destination_location.as_ptr());
    let Some(target) = (unsafe { objects::print_settings(target_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    target.copies = copies;
    target.first_page = first_page;
    target.last_page = last_page;
    target.job_name = job_name;
    target.destination_type = destination_type;
    target.destination_format = destination_format;
    target.destination_location = destination_location;
    NO_ERR
}

/// `OSStatus PMGetCopies(PMPrintSettings printSettings, UInt32 *copies)`
pub(crate) unsafe extern "C" fn PMGetCopies(
    print_settings: CFTypeRef,
    copies_out: *mut u32,
) -> OSStatus {
    if copies_out.is_null() {
        return PARAM_ERR;
    }
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    // SAFETY: the caller supplied a writable `UInt32` output pointer.
    unsafe { *copies_out = settings.copies };
    NO_ERR
}

/// `OSStatus PMSetCopies(PMPrintSettings printSettings, UInt32 copies, Boolean lock)`
pub(crate) unsafe extern "C" fn PMSetCopies(
    print_settings: CFTypeRef,
    copies: u32,
    _lock: u8,
) -> OSStatus {
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    if copies == 0 {
        return K_PM_INVALID_COPIES;
    }
    settings.copies = copies;
    NO_ERR
}

/// `OSStatus PMSetFirstPage(PMPrintSettings printSettings, UInt32 firstPage, Boolean lock)`
pub(crate) unsafe extern "C" fn PMSetFirstPage(
    print_settings: CFTypeRef,
    first_page: u32,
    _lock: u8,
) -> OSStatus {
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    if first_page == 0 {
        return K_PM_INVALID_FIRST_PAGE;
    }
    settings.first_page = first_page;
    NO_ERR
}

/// `OSStatus PMSetLastPage(PMPrintSettings printSettings, UInt32 lastPage, Boolean lock)`
pub(crate) unsafe extern "C" fn PMSetLastPage(
    print_settings: CFTypeRef,
    last_page: u32,
    _lock: u8,
) -> OSStatus {
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    if last_page == 0 {
        return K_PM_INVALID_LAST_PAGE;
    }
    settings.last_page = last_page;
    NO_ERR
}

/// `OSStatus PMPrintSettingsSetJobName(PMPrintSettings printSettings, CFStringRef jobName)`
pub(crate) unsafe extern "C" fn PMPrintSettingsSetJobName(
    print_settings: CFTypeRef,
    job_name: CFTypeRef,
) -> OSStatus {
    let Some(settings) = (unsafe { objects::print_settings(print_settings) }) else {
        return K_PM_INVALID_PRINT_SETTINGS;
    };
    settings.job_name = Retained::retain(job_name);
    NO_ERR
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cf;

    #[test]
    fn copies_pages_job_name_and_copy_are_independent() {
        let mut settings = std::ptr::null();
        // SAFETY: valid output pointer.
        assert_eq!(unsafe { PMCreatePrintSettings(&mut settings) }, NO_ERR);
        let mut copies = 0;
        assert_eq!(unsafe { PMGetCopies(settings, &mut copies) }, NO_ERR);
        assert_eq!(copies, 1);

        assert_eq!(unsafe { PMSetCopies(settings, 5, 0) }, NO_ERR);
        assert_eq!(unsafe { PMGetCopies(settings, &mut copies) }, NO_ERR);
        assert_eq!(copies, 5);
        assert_ne!(unsafe { PMSetCopies(settings, 0, 1) }, NO_ERR);

        assert_eq!(unsafe { PMSetFirstPage(settings, 2, 0) }, NO_ERR);
        assert_eq!(unsafe { PMSetLastPage(settings, 12, 0) }, NO_ERR);
        assert_ne!(unsafe { PMSetFirstPage(settings, 0, 0) }, NO_ERR);
        assert_ne!(unsafe { PMSetLastPage(settings, 0, 0) }, NO_ERR);

        let job_name = cf::cf_string("Quarterly Report");
        assert_eq!(
            unsafe { PMPrintSettingsSetJobName(settings, job_name.as_ptr()) },
            NO_ERR
        );
        // The settings retain the string after the caller releases its reference.
        drop(job_name);
        // SAFETY: live settings object.
        let live = unsafe { objects::print_settings(settings) }.expect("settings");
        assert_eq!(
            cf::string_utf8(live.job_name.as_ptr()).as_deref(),
            Some("Quarterly Report")
        );
        assert_eq!((live.first_page, live.last_page), (2, 12));

        let mut copy = std::ptr::null();
        assert_eq!(unsafe { PMCreatePrintSettings(&mut copy) }, NO_ERR);
        assert_eq!(unsafe { PMCopyPrintSettings(settings, copy) }, NO_ERR);
        assert_eq!(unsafe { PMCopyPrintSettings(settings, settings) }, NO_ERR);
        assert_eq!(unsafe { PMSetCopies(settings, 9, 0) }, NO_ERR);
        assert_eq!(unsafe { PMGetCopies(copy, &mut copies) }, NO_ERR);
        assert_eq!(copies, 5);
        // SAFETY: live copy object.
        let copied = unsafe { objects::print_settings(copy) }.expect("copy");
        assert_eq!(
            cf::string_utf8(copied.job_name.as_ptr()).as_deref(),
            Some("Quarterly Report")
        );
        assert_eq!((copied.first_page, copied.last_page), (2, 12));

        // SAFETY: +1 objects created above.
        unsafe {
            corefoundation::api::CFRelease(settings);
            corefoundation::api::CFRelease(copy);
        }
    }
}
