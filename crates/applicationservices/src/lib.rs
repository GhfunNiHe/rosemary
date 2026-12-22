#![allow(
    clippy::missing_safety_doc,
    clippy::not_unsafe_ptr_arg_deref,
    non_snake_case
)]

mod cf;
mod hishape;
mod print_core;
mod process;

#[repr(i32)]
enum CGWindowLevelKey {
    _BaseWindow = 0,
}

type CGWindowLevel = i32;

// FIXME: Window levels are not implemented; every key returns zero.
extern "C" fn CGWindowLevelForKey(_key: CGWindowLevelKey) -> CGWindowLevel {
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
    }
    groups {
        print_core,
        hishape,
        process,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    const ROUND_11_SYMBOLS: &[&str] = &[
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
    fn exports_round_11_symbols_and_existing_symbols_without_duplicates() {
        let mut recording = exports::Recording::default();
        provide(&mut recording);

        let mut seen = HashSet::new();
        for (name, address) in &recording.functions {
            assert_ne!(*address, 0, "{name} resolved to null");
            assert!(seen.insert(name.as_str()), "duplicate export {name}");
        }
        assert!(recording.data.is_empty());
        assert!(recording.nulls.is_empty());

        for bare in ROUND_11_SYMBOLS.iter().copied().chain([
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
