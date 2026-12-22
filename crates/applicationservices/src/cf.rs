//! CoreFoundation helpers shared by ApplicationServices' object types.

use std::fmt::Write;

use corefoundation::base::CFTypeRef;

/// Owned reference to a CoreFoundation object, released on drop.
pub(crate) struct Retained(CFTypeRef);

impl Retained {
    pub(crate) const fn null() -> Self {
        Self(std::ptr::null())
    }

    /// Takes ownership of an existing +1 reference.
    pub(crate) const fn new(pointer: CFTypeRef) -> Self {
        Self(pointer)
    }

    /// Adds a reference to `pointer`, if non-null.
    pub(crate) fn retain(pointer: CFTypeRef) -> Self {
        if pointer.is_null() {
            Self::null()
        } else {
            // SAFETY: the caller holds a live CoreFoundation object.
            Self(unsafe { corefoundation::api::CFRetain(pointer) })
        }
    }

    pub(crate) const fn as_ptr(&self) -> CFTypeRef {
        self.0
    }

    pub(crate) const fn is_null(&self) -> bool {
        self.0.is_null()
    }

    /// Relinquishes ownership and returns the raw +1 reference.
    pub(crate) fn into_raw(self) -> CFTypeRef {
        let pointer = self.0;
        std::mem::forget(self);
        pointer
    }
}

impl Clone for Retained {
    fn clone(&self) -> Self {
        Self::retain(self.0)
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: this value owns a reference taken when it was created or retained.
            unsafe { corefoundation::api::CFRelease(self.0) };
        }
    }
}

/// Create a new +1 immutable CFString from UTF-8 text.
pub(crate) fn cf_string(text: &str) -> Retained {
    corefoundation::bootstrap();
    Retained::new(corefoundation::string::from_bytes(text.as_bytes(), false))
}

/// Borrow a CFString's UTF-8 bytes as an owned Rust string.
pub(crate) fn string_utf8(pointer: CFTypeRef) -> Option<String> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: null or a live CoreFoundation object; non-strings answer None.
    let string = unsafe { corefoundation::string::as_string(pointer) }?;
    Some(String::from_utf8_lossy(&string.utf8()).into_owned())
}

/// Read the bytes of a CFDataRef, rejecting objects that are not CFData.
pub(crate) fn data_bytes(pointer: CFTypeRef) -> Option<Vec<u8>> {
    if pointer.is_null() {
        return None;
    }
    // SAFETY: null or a live CoreFoundation object; non-data answers None.
    let data = unsafe { corefoundation::collections::data(pointer) }?;
    Some(data.clone())
}

pub(crate) fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

pub(crate) fn hex_decode(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    let (pairs, remainder) = bytes.as_chunks::<2>();
    if !remainder.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(pairs.len());
    for &[high, low] in pairs {
        let hi = (high as char).to_digit(16)?;
        let lo = (low as char).to_digit(16)?;
        out.push(((hi << 4) | lo) as u8);
    }
    Some(out)
}
