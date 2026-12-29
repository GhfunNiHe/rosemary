//! Wide-character predicates Darwin exports that this host does not.
//!
//! `iswascii` is a BSD extension. Apple's `libsystem_c` defines it, glibc does
//! not, so a guest's import has no host definition to fall back to and the
//! loader would leave the slot zero.

use std::ffi::c_int;

/// `int iswascii(wint_t wc)`.
///
/// Non-zero exactly for the ASCII range. Darwin's own definition is
/// `(wc & ~0x7F) == 0`, so every code point below U+0080 answers true and every
/// other - including a negative `WEOF` - answers false.
pub extern "C" fn iswascii(wc: c_int) -> c_int {
    ((wc & !0x7f) == 0) as c_int
}

exports::exports! {
    functions in crate::library::SYSTEM_C {
        "iswascii" => iswascii,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_ascii_range_is_ascii() {
        assert_ne!(iswascii(0), 0);
        assert_ne!(iswascii('A' as c_int), 0);
        assert_ne!(iswascii(0x7f), 0);
        assert_eq!(iswascii(0x80), 0);
        assert_eq!(iswascii(0x20ac), 0);
        // `WEOF`, which is a negative `wint_t`.
        assert_eq!(iswascii(-1), 0);
    }
}
