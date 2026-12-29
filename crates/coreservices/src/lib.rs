#![allow(
    clippy::missing_safety_doc,
    clippy::not_unsafe_ptr_arg_deref,
    non_snake_case
)]

pub mod collator;
pub mod events;
pub mod files;
pub mod fixmath;
pub mod icons;
pub mod identity;
pub mod launch;
pub mod multiprocessing;
pub mod process;
pub mod resources;
pub mod textencoding;
pub mod uti;
pub mod uttype;

exports::group! {
    collator,
    events,
    files,
    fixmath,
    icons,
    identity,
    launch,
    multiprocessing,
    process,
    resources,
    textencoding,
    uti,
}

/// Every `CFStringRef` constant cell `CoreServices.framework` exports (`_kUT*`,
/// `_kLS*`). Each symbol resolves to the address of a cell holding an immortal
/// `CFStringRef`, matching the load-then-deref ABI (`ldr x9, [got]; ldr x9, [x9]`).
pub fn data_symbols() -> Vec<(String, u64)> {
    foundation::bootstrap();
    corefoundation::base::string_globals(uti::STRING_GLOBALS)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reproduces `Microsoft Word+0x1eca0`:
    /// ```text
    /// adrp x9, 0x105175000
    /// ldr  x9, [x9, #0xf48]   ; GOT slot -> _kUTTypeRTF
    /// ldr  x9, [x9]           ; deref cell -> CFStringRef ("public.rtf")
    /// ```
    #[test]
    fn kut_type_rtf_and_string_globals_follow_load_then_deref() {
        let symbols = data_symbols();
        for (wanted, expected_text) in [
            ("_kUTTypeRTF", "public.rtf"),
            ("_kUTTypeHTML", "public.html"),
            ("_kUTTypePDF", "com.adobe.pdf"),
            ("_kUTTypeRTFD", "com.apple.rtfd"),
            ("_kUTTypeFlatRTFD", "com.apple.flat-rtfd"),
            ("_kUTTypeWebArchive", "com.apple.webarchive"),
            ("_kUTTypeTagSpecificationKey", "UTTypeTagSpecification"),
            ("_kUTTagClassOSType", "com.apple.ostype"),
        ] {
            let (_, cell_addr) = symbols
                .iter()
                .find(|(name, _)| name == wanted)
                .unwrap_or_else(|| panic!("missing data symbol {wanted}"));
            assert_ne!(*cell_addr, 0, "{wanted}: GOT slot must be non-null");
            // SAFETY: `global_cell` leaks a valid aligned `u64` holding an
            // immortal `CFStringRef`.
            let cf_string_ptr = unsafe { *(*cell_addr as usize as *const u64) };
            assert_ne!(
                cf_string_ptr, 0,
                "{wanted}: dereferenced cell must be non-null"
            );
            let cf_str = unsafe {
                corefoundation::string::as_string(cf_string_ptr as usize as *const std::ffi::c_void)
            }
            .unwrap_or_else(|| panic!("{wanted}: cell did not point to a CFString"));
            assert_eq!(
                String::from_utf8_lossy(&cf_str.utf8()),
                expected_text,
                "{wanted}"
            );
        }
    }

    #[test]
    fn no_duplicate_data_or_function_symbols_in_coreservices() {
        let mut seen = std::collections::HashSet::new();
        for (name, addr) in data_symbols() {
            assert_ne!(addr, 0, "{name}");
            assert!(seen.insert(name.clone()), "duplicate data symbol: {name}");
        }
        let mut rec = exports::Recording::default();
        provide(&mut rec);
        for (name, addr) in rec.functions {
            assert_ne!(addr, 0, "{name}");
            assert!(seen.insert(name.to_string()), "duplicate symbol: {name}");
        }
    }
}
