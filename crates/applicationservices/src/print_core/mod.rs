//! Core Printing (PrintCore): page formats, papers, printers, settings and
//! print sessions, implemented as in-process virtual objects.

mod objects;
mod page_format;
mod print_settings;
mod printer;
mod session;
mod types;

exports::exports! {
    functions {
        "PMCreateSession" => session::PMCreateSession,
        "PMCreatePageFormat" => page_format::PMCreatePageFormat,
        "PMCreatePageFormatWithPMPaper" => page_format::PMCreatePageFormatWithPMPaper,
        "PMCreatePrintSettings" => print_settings::PMCreatePrintSettings,
        "PMCopyPageFormat" => page_format::PMCopyPageFormat,
        "PMCopyPrintSettings" => print_settings::PMCopyPrintSettings,
        "PMRetain" => objects::PMRetain,
        "PMRelease" => objects::PMRelease,

        "PMGetOrientation" => page_format::PMGetOrientation,
        "PMSetOrientation" => page_format::PMSetOrientation,
        "PMGetScale" => page_format::PMGetScale,
        "PMSetScale" => page_format::PMSetScale,
        "PMGetAdjustedPageRect" => page_format::PMGetAdjustedPageRect,
        "PMGetAdjustedPaperRect" => page_format::PMGetAdjustedPaperRect,
        "PMGetUnadjustedPageRect" => page_format::PMGetUnadjustedPageRect,
        "PMGetUnadjustedPaperRect" => page_format::PMGetUnadjustedPaperRect,
        "PMSetPageFormatExtendedData" => page_format::PMSetPageFormatExtendedData,
        "PMGetPageFormatPaper" => page_format::PMGetPageFormatPaper,
        "PMPageFormatCreateDataRepresentation" => page_format::PMPageFormatCreateDataRepresentation,
        "PMPageFormatCreateWithDataRepresentation" => page_format::PMPageFormatCreateWithDataRepresentation,

        "PMPaperCreateCustom" => page_format::PMPaperCreateCustom,
        "PMPaperCreateLocalizedName" => page_format::PMPaperCreateLocalizedName,
        "PMPaperGetWidth" => page_format::PMPaperGetWidth,
        "PMPaperGetHeight" => page_format::PMPaperGetHeight,
        "PMPaperGetMargins" => page_format::PMPaperGetMargins,
        "PMPaperGetPrinterID" => page_format::PMPaperGetPrinterID,
        "PMPaperGetPPDPaperName" => page_format::PMPaperGetPPDPaperName,

        "PMGetCopies" => print_settings::PMGetCopies,
        "PMSetCopies" => print_settings::PMSetCopies,
        "PMSetFirstPage" => print_settings::PMSetFirstPage,
        "PMSetLastPage" => print_settings::PMSetLastPage,
        "PMPrintSettingsSetJobName" => print_settings::PMPrintSettingsSetJobName,

        "PMPrinterCreateFromPrinterID" => printer::PMPrinterCreateFromPrinterID,
        "PMPrinterGetID" => printer::PMPrinterGetID,
        "PMPrinterGetOutputResolution" => printer::PMPrinterGetOutputResolution,
        "PMPrinterGetPaperList" => printer::PMPrinterGetPaperList,

        "PMSessionDefaultPageFormat" => session::PMSessionDefaultPageFormat,
        "PMSessionDefaultPrintSettings" => session::PMSessionDefaultPrintSettings,
        "PMSessionValidatePageFormat" => session::PMSessionValidatePageFormat,
        "PMSessionValidatePrintSettings" => session::PMSessionValidatePrintSettings,
        "PMSessionBeginCGDocumentNoDialog" => session::PMSessionBeginCGDocumentNoDialog,
        "PMSessionEndDocumentNoDialog" => session::PMSessionEndDocumentNoDialog,
        "PMSessionBeginPageNoDialog" => session::PMSessionBeginPageNoDialog,
        "PMSessionEndPageNoDialog" => session::PMSessionEndPageNoDialog,
        "PMSessionGetCGGraphicsContext" => session::PMSessionGetCGGraphicsContext,
        "PMSessionGetCurrentPrinter" => session::PMSessionGetCurrentPrinter,
        "PMSessionSetCurrentPMPrinter" => session::PMSessionSetCurrentPMPrinter,
        "PMSessionCreatePageFormatList" => session::PMSessionCreatePageFormatList,
        "PMSessionCopyDestinationFormat" => session::PMSessionCopyDestinationFormat,
        "PMSessionCopyDestinationLocation" => session::PMSessionCopyDestinationLocation,
        "PMSessionGetDestinationType" => session::PMSessionGetDestinationType,
        "PMSessionSetDestination" => session::PMSessionSetDestination,
        "PMSessionError" => session::PMSessionError,
        "PMSessionSetError" => session::PMSessionSetError,
    }
}
