#![allow(
    clippy::missing_safety_doc,
    clippy::not_unsafe_ptr_arg_deref,
    non_snake_case
)]

mod ax;
mod cf;
mod hishape;
mod print_core;
mod process;

/// `CGWindowLevel CGWindowLevelForKey(CGWindowLevelKey)`: the levels of
/// `CGWindowLevel.h`, in the order of their keys, and zero for no key.
#[allow(non_snake_case)]
extern "C" fn CGWindowLevelForKey(key: i32) -> i32 {
    const BASE: i32 = i32::MIN;
    const MINIMUM: i32 = BASE + 5;
    const DESKTOP: i32 = MINIMUM + 20;
    /// Above the highest level a window may take.
    const RESERVED: i32 = 16;
    const MAXIMUM: i32 = i32::MAX - RESERVED;
    const LEVELS: [i32; 21] = [
        BASE,
        MINIMUM,
        DESKTOP,
        -20,  // backstop menu
        0,    // normal
        3,    // floating
        3,    // torn off menu
        20,   // dock
        24,   // main menu
        25,   // status
        8,    // modal panel
        101,  // pop up menu
        500,  // dragging
        1000, // screen saver
        MAXIMUM,
        102,          // overlay
        200,          // help
        19,           // utility
        DESKTOP + 20, // desktop icons
        MAXIMUM - 1,  // cursor
        1500,         // assistive technology
    ];
    usize::try_from(key)
        .ok()
        .and_then(|key| LEVELS.get(key))
        .copied()
        .unwrap_or(0)
}

/// `OSStatus SetApplicationIsDaemon(Boolean)`: the program promises to show no
/// interface, which asks nothing of anyone here.
#[allow(non_snake_case)]
extern "C" fn SetApplicationIsDaemon(_daemon: u8) -> i32 {
    0
}

/// `Boolean UAZoomEnabled(void)`: whether the screen zoom is on, which it
/// never is for a guest.
extern "C" fn UAZoomEnabled() -> u8 {
    0
}

/// `OSStatus UAZoomChangeFocus(const CGRect *, const CGRect *, UAZoomChangeFocusType)`:
/// where the zoom should look. With no zoom there is nothing to move.
extern "C" fn UAZoomChangeFocus(_rect: *const f64, _highlight: *const f64, _kind: u32) -> i32 {
    0
}

exports::exports! {
    functions {
        "UAZoomEnabled" => UAZoomEnabled,
        "UAZoomChangeFocus" => UAZoomChangeFocus,
        "CGWindowLevelForKey" => CGWindowLevelForKey,
        "SetApplicationIsDaemon" => SetApplicationIsDaemon,
    }
    groups {
        ax,
        print_core,
        hishape,
        process,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const PRINT_AND_PROCESS_SYMBOLS: &[&str] = &[
        "PMCopyPageFormat",
        "PMCopyPrintSettings",
        "PMCreatePageFormat",
        "PMCreatePageFormatWithPMPaper",
        "PMCreatePrintSettings",
        "PMCreateSession",
        "PMGetAdjustedPageRect",
        "PMGetAdjustedPaperRect",
        "PMGetCopies",
        "PMGetOrientation",
        "PMGetPageFormatPaper",
        "PMGetScale",
        "PMGetUnadjustedPageRect",
        "PMGetUnadjustedPaperRect",
        "PMPageFormatCreateDataRepresentation",
        "PMPageFormatCreateWithDataRepresentation",
        "PMPaperCreateCustom",
        "PMPaperCreateLocalizedName",
        "PMPaperGetHeight",
        "PMPaperGetMargins",
        "PMPaperGetPPDPaperName",
        "PMPaperGetPrinterID",
        "PMPaperGetWidth",
        "PMPrintSettingsSetJobName",
        "PMPrinterCreateFromPrinterID",
        "PMPrinterGetID",
        "PMPrinterGetOutputResolution",
        "PMPrinterGetPaperList",
        "PMRelease",
        "PMRetain",
        "PMSessionBeginCGDocumentNoDialog",
        "PMSessionBeginPageNoDialog",
        "PMSessionCopyDestinationFormat",
        "PMSessionCopyDestinationLocation",
        "PMSessionCreatePageFormatList",
        "PMSessionDefaultPageFormat",
        "PMSessionDefaultPrintSettings",
        "PMSessionEndDocumentNoDialog",
        "PMSessionEndPageNoDialog",
        "PMSessionError",
        "PMSessionGetCGGraphicsContext",
        "PMSessionGetCurrentPrinter",
        "PMSessionGetDestinationType",
        "PMSessionSetCurrentPMPrinter",
        "PMSessionSetDestination",
        "PMSessionSetError",
        "PMSessionValidatePageFormat",
        "PMSessionValidatePrintSettings",
        "PMSetCopies",
        "PMSetFirstPage",
        "PMSetLastPage",
        "PMSetOrientation",
        "PMSetPageFormatExtendedData",
        "PMSetScale",
        "HIShapeCreateIntersection",
        "HIShapeCreateWithRect",
        "HIShapeIsEmpty",
        "GetProcessForPID",
        "ProcessInformationCopyDictionary",
    ];

    #[test]
    fn exports_print_hishape_process_and_existing_symbols_without_duplicates() {
        let mut recording = exports::Recording::default();
        provide(&mut recording);

        let mut seen = HashSet::new();
        for (name, address) in &recording.functions {
            assert_ne!(*address, 0, "{name} resolved to null");
            assert!(seen.insert(name.as_str()), "duplicate export {name}");
        }
        assert!(recording.data.is_empty());
        assert!(recording.nulls.is_empty());

        for bare in PRINT_AND_PROCESS_SYMBOLS.iter().copied().chain([
            "UAZoomEnabled",
            "UAZoomChangeFocus",
            "CGWindowLevelForKey",
        ]) {
            let macho_name = format!("_{bare}");
            assert!(
                seen.contains(macho_name.as_str()),
                "missing Mach-O export {macho_name}"
            );
            assert!(symbol(bare).is_some(), "dlsym lookup failed for {bare}");
            assert!(names().contains(&bare), "names() missed {bare}");
        }
    }
}
