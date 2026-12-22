//! Plain C structures and constants of the Core Printing (PrintCore) API.

pub(crate) type OSStatus = i32;

pub(crate) const NO_ERR: OSStatus = 0;
pub(crate) const PARAM_ERR: OSStatus = -50;

/// PrintCore error codes from `PMErrors.h`.
pub(crate) const K_PM_GENERAL_ERROR: OSStatus = -30870;
pub(crate) const K_PM_INVALID_PRINTER: OSStatus = -30871;
pub(crate) const K_PM_INVALID_PRINT_SESSION: OSStatus = -30872;
pub(crate) const K_PM_INVALID_PAGE_FORMAT: OSStatus = -30873;
pub(crate) const K_PM_INVALID_PRINT_SETTINGS: OSStatus = -30874;
pub(crate) const K_PM_INVALID_PAPER: OSStatus = -30875;
pub(crate) const K_PM_INVALID_ORIENTATION: OSStatus = -30876;
pub(crate) const K_PM_INVALID_SCALE: OSStatus = -30877;
pub(crate) const K_PM_INVALID_DATA_FORMAT: OSStatus = -30878;
pub(crate) const K_PM_INVALID_DESTINATION_TYPE: OSStatus = -30879;
pub(crate) const K_PM_INVALID_COPIES: OSStatus = -30880;
pub(crate) const K_PM_INVALID_FIRST_PAGE: OSStatus = -30881;
pub(crate) const K_PM_INVALID_LAST_PAGE: OSStatus = -30882;

/// `PMPageFormatOrientation`, a `UInt16` in PrintCore.
pub(crate) const K_PM_PORTRAIT: u16 = 1;
pub(crate) const K_PM_LANDSCAPE: u16 = 2;
pub(crate) const K_PM_REVERSE_PORTRAIT: u16 = 3;
pub(crate) const K_PM_REVERSE_LANDSCAPE: u16 = 4;

/// `PMDestinationType`, also a `UInt16` in PrintCore.
pub(crate) const K_PM_DESTINATION_INVALID: u16 = 0;
pub(crate) const K_PM_DESTINATION_PRINTER: u16 = 1;
pub(crate) const K_PM_DESTINATION_FILE: u16 = 2;
pub(crate) const K_PM_DESTINATION_FAX: u16 = 3;
pub(crate) const K_PM_DESTINATION_PREVIEW: u16 = 4;
pub(crate) const K_PM_DESTINATION_PROCESS_PDF: u16 = 5;

pub(crate) fn valid_orientation(value: u16) -> bool {
    matches!(
        value,
        K_PM_PORTRAIT | K_PM_LANDSCAPE | K_PM_REVERSE_PORTRAIT | K_PM_REVERSE_LANDSCAPE
    )
}

pub(crate) fn valid_destination(value: u16) -> bool {
    matches!(
        value,
        K_PM_DESTINATION_INVALID
            | K_PM_DESTINATION_PRINTER
            | K_PM_DESTINATION_FILE
            | K_PM_DESTINATION_FAX
            | K_PM_DESTINATION_PREVIEW
            | K_PM_DESTINATION_PROCESS_PDF
    )
}

/// `PMRect { double top; double left; double bottom; double right; }`.
///
/// Unlike `CGRect`, the fields are ordered top, left, bottom, right.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PMRect {
    pub top: f64,
    pub left: f64,
    pub bottom: f64,
    pub right: f64,
}

/// `PMPaperMargins { double top; double bottom; double left; double right; }`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PMPaperMargins {
    pub top: f64,
    pub bottom: f64,
    pub left: f64,
    pub right: f64,
}

impl PMPaperMargins {
    pub(crate) const ZERO: Self = Self {
        top: 0.0,
        bottom: 0.0,
        left: 0.0,
        right: 0.0,
    };

    pub(crate) fn is_valid(self) -> bool {
        [self.top, self.bottom, self.left, self.right]
            .into_iter()
            .all(|value| value.is_finite() && value >= 0.0)
    }
}

/// `PMResolution { double hRes; double vRes; }`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PMResolution {
    pub h_res: f64,
    pub v_res: f64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::{offset_of, size_of};

    #[test]
    fn c_struct_layouts_match_print_core() {
        assert_eq!(size_of::<PMRect>(), 32);
        assert_eq!(offset_of!(PMRect, top), 0);
        assert_eq!(offset_of!(PMRect, left), 8);
        assert_eq!(offset_of!(PMRect, bottom), 16);
        assert_eq!(offset_of!(PMRect, right), 24);

        assert_eq!(size_of::<PMPaperMargins>(), 32);
        assert_eq!(offset_of!(PMPaperMargins, top), 0);
        assert_eq!(offset_of!(PMPaperMargins, bottom), 8);
        assert_eq!(offset_of!(PMPaperMargins, left), 16);
        assert_eq!(offset_of!(PMPaperMargins, right), 24);

        assert_eq!(size_of::<PMResolution>(), 16);
        assert_eq!(offset_of!(PMResolution, h_res), 0);
        assert_eq!(offset_of!(PMResolution, v_res), 8);

        assert!(valid_orientation(K_PM_PORTRAIT));
        assert!(valid_orientation(K_PM_LANDSCAPE));
        assert!(valid_orientation(K_PM_REVERSE_PORTRAIT));
        assert!(valid_orientation(K_PM_REVERSE_LANDSCAPE));
        assert!(!valid_orientation(0));
        assert!(!valid_orientation(5));

        assert!(valid_destination(K_PM_DESTINATION_PRINTER));
        assert!(valid_destination(K_PM_DESTINATION_FILE));
        assert!(valid_destination(K_PM_DESTINATION_PROCESS_PDF));
        assert!(!valid_destination(6));
    }
}
