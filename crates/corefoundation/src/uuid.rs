use std::ffi::c_void;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::base::CFTypeRef;

/// `CFUUIDBytes`, which a caller may also pass by value.
pub type Bytes = [u8; 16];

#[repr(C)]
struct Body {
    isa: *const Class,
    bytes: Bytes,
}

pub fn class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = crate::base::register(c"__NSCFUUID", None, size_of::<Body>(), true);
        class.add_method(
            objc::sel::get("isEqual:"),
            is_equal as *const c_void,
            c"B24@0:8@16",
        );
        class.add_method(objc::sel::get("hash"), hash as *const c_void, c"Q16@0:8");
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a pointer to a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// A UUID object holding `bytes`, owned by the caller.
pub fn new(bytes: Bytes) -> CFTypeRef {
    // SAFETY: `Body` begins with `isa` and is the layout `class` was registered
    // with.
    let body: *mut Body = unsafe { crate::base::allocate(class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a live instance whose remaining bytes are ours to fill in.
    unsafe { (*body).bytes = bytes };
    body as CFTypeRef
}

/// The bytes of `uuid`, if it is one.
///
/// # Safety
///
/// `uuid` must be null or an object this runtime allocated.
pub unsafe fn bytes_of(uuid: CFTypeRef) -> Option<Bytes> {
    if !unsafe { crate::base::is_kind_of(uuid, class()) } {
        return None;
    }
    // SAFETY: an instance of `class()` is a `Body`.
    Some(unsafe { (*(uuid as *const Body)).bytes })
}

unsafe extern "C" fn is_equal(receiver: Id, _sel: Sel, other: Id) -> bool {
    unsafe { bytes_of(receiver as CFTypeRef) == bytes_of(other as CFTypeRef) }
}

unsafe extern "C" fn hash(receiver: Id, _sel: Sel) -> usize {
    let bytes = unsafe { bytes_of(receiver as CFTypeRef) }.expect("a CFUUID");
    let value = u128::from_le_bytes(bytes);
    (value ^ (value >> u64::BITS)) as usize
}

/// Sixteen random bytes with version 4 and the RFC 4122 variant set.
pub fn generate() -> Bytes {
    let mut bytes = [0u8; 16];
    if let Err(e) = getrandom::fill(&mut bytes) {
        objc::fail!("CFUUIDCreate: this host has no source of randomness: {e}");
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    bytes
}

fn hex_digit(unit: u16) -> Option<u8> {
    char::from(u8::try_from(unit).ok()?)
        .to_digit(16)
        .map(|digit| digit as u8)
}

fn decode(mut units: impl Iterator<Item = u16>, strict: bool) -> Option<Bytes> {
    let mut bytes = [0; 16];
    for (index, byte) in bytes.iter_mut().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            let separator = units.next();
            if strict && separator != Some(b'-' as u16) {
                return None;
            }
        }
        let high = units.next().and_then(hex_digit);
        let low = units.next().and_then(hex_digit);
        if let (Some(high), Some(low)) = (high, low) {
            *byte = high << 4 | low;
        } else if strict {
            return None;
        }
    }
    Some(bytes)
}

/// `NSUUID` accepts only the canonical 8-4-4-4-12 spelling.
pub fn parse_canonical(text: &str) -> Option<Bytes> {
    if text.len() != 36 {
        return None;
    }
    decode(text.bytes().map(u16::from), true)
}

/// Apple's CFUUID.c skips a prefix and leaves missing or invalid bytes zero.
pub(crate) fn parse_cf(units: &[u16]) -> Option<Bytes> {
    const MAX_UNITS: usize = 100;
    if units.is_empty() {
        return None;
    }
    let digits = units
        .iter()
        .copied()
        .take(MAX_UNITS)
        .skip_while(|&unit| hex_digit(unit).is_none());
    decode(digits, false)
}

/// Uppercase hexadecimal in 8-4-4-4-12 groups.
pub fn format(bytes: &Bytes) -> String {
    let hex = |range: std::ops::Range<usize>| {
        bytes[range]
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect::<String>()
    };
    format!(
        "{}-{}-{}-{}-{}",
        hex(0..4),
        hex(4..6),
        hex(6..8),
        hex(8..10),
        hex(10..16)
    )
}

pub fn constant(bytes: Bytes) -> CFTypeRef {
    static CONSTANTS: std::sync::Mutex<Vec<(Bytes, usize)>> = std::sync::Mutex::new(Vec::new());
    let mut constants = CONSTANTS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, object)) = constants.iter().find(|(b, _)| *b == bytes) {
        return *object as CFTypeRef;
    }
    let object = new(bytes);
    // Retained forever: a constant a guest may release is one it can make dangle.
    objc::arc::make_immortal(object as Id);
    constants.push((bytes, object as usize));
    object
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equal_uuids_from_text_and_bytes_share_a_dictionary_key() {
        use crate::api;
        use crate::callbacks::Policy;
        use std::ptr::null;

        crate::bootstrap();
        let text = crate::string::from_bytes(b"01234567-89ab-cdef-0102-030405060708", false);
        unsafe {
            let parsed = api::CFUUIDCreateFromString(null(), text);
            let bytes = api::CFUUIDGetUUIDBytes(parsed);
            let key = api::CFUUIDCreateFromUUIDBytes(null(), bytes);
            let dictionary = crate::collections::new_dictionary(
                &[(key, text)],
                Policy::from_key_callbacks(),
                Policy::from_type_callbacks(),
                false,
            );
            assert_eq!(api::CFDictionaryGetValue(dictionary, parsed), text);
            assert_eq!(api::CFEqual(parsed, text), 0);
            for object in [dictionary, key, parsed, text] {
                api::CFRelease(object);
            }
        }
    }

    #[test]
    fn cf_uuid_accepts_braces_and_zero_fills_incomplete_bytes() {
        use crate::api::{CFRelease, CFUUIDCreateFromString, CFUUIDGetUUIDBytes};
        use std::ptr::null;

        crate::bootstrap();
        // SAFETY: the strings and UUIDs are owned until released below.
        unsafe {
            assert!(CFUUIDCreateFromString(null(), null()).is_null());
            let empty = crate::string::from_bytes(b"", false);
            assert!(CFUUIDCreateFromString(null(), empty).is_null());
            CFRelease(empty);

            for (text, expected) in [
                (
                    "{01234567-89ab-cdef-0123-456789aBcDeF}",
                    "01234567-89AB-CDEF-0123-456789ABCDEF",
                ),
                ("abX1cd", "AB00CD00-0000-0000-0000-000000000000"),
            ] {
                let string = crate::string::from_bytes(text.as_bytes(), false);
                let uuid = CFUUIDCreateFromString(null(), string);
                CFRelease(string);
                assert!(!uuid.is_null());
                assert_eq!(format(&CFUUIDGetUUIDBytes(uuid).0), expected);
                CFRelease(uuid);
            }
        }
    }

    #[test]
    fn a_generated_uuid_is_version_four() {
        let bytes = generate();
        assert_eq!(bytes[6] & 0xf0, 0x40);
        assert_eq!(bytes[8] & 0xc0, 0x80);
    }

    #[test]
    fn the_text_is_grouped_and_uppercase() {
        let text = format(&[
            0x01, 0x23, 0x45, 0x67, 0x89, 0xab, 0xcd, 0xef, 0x01, 0x23, 0x45, 0x67, 0x89, 0xab,
            0xcd, 0xef,
        ]);
        assert_eq!(text, "01234567-89AB-CDEF-0123-456789ABCDEF");
    }
}
