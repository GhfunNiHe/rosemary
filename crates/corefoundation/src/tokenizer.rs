#![allow(non_snake_case)]

use std::sync::OnceLock;

use objc::class::Class;

use crate::api::{CFAllocatorRef, CFRange, NOT_FOUND};
use crate::base::{CFIndex, CFTypeID, CFTypeRef};
use crate::{base, boxed, string};

const UNIT_PARAGRAPH: u64 = 2;
const TOKEN_NONE: u64 = 0;
const TOKEN_NORMAL: u64 = 1;
const CR: u16 = b'\r' as u16;
const LF: u16 = b'\n' as u16;
const PARAGRAPH_SEPARATOR: u16 = 0x2029;

struct Tokenizer {
    boundaries: Vec<CFIndex>,
    cursor: usize,
}

impl Tokenizer {
    fn paragraphs(text: &string::CFString, location: CFIndex, length: CFIndex) -> Option<Self> {
        let start = usize::try_from(location).ok()?;
        let end = start.checked_add(usize::try_from(length).ok()?)?;
        let units = text.utf16();
        let selected = units.get(start..end)?;
        let mut boundaries = vec![location];
        for (offset, &unit) in selected.iter().enumerate() {
            let next = offset + 1;
            if unit == CR && selected.get(next) == Some(&LF) {
                continue;
            }
            if matches!(unit, CR | LF | PARAGRAPH_SEPARATOR) || next == selected.len() {
                boundaries.push((start + next) as CFIndex);
            }
        }
        Some(Self {
            boundaries,
            cursor: 0,
        })
    }

    fn token_type(&self) -> u64 {
        if (1..self.boundaries.len()).contains(&self.cursor) {
            TOKEN_NORMAL
        } else {
            TOKEN_NONE
        }
    }
}

fn class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| boxed::register::<Tokenizer>(c"__CFStringTokenizer", None, true))
}

extern "C" fn CFStringTokenizerGetTypeID() -> CFTypeID {
    base::type_id_of(class())
}

unsafe extern "C" fn CFStringTokenizerCreate(
    _allocator: CFAllocatorRef,
    text: CFTypeRef,
    location: CFIndex,
    length: CFIndex,
    options: u64,
    _locale: CFTypeRef,
) -> CFTypeRef {
    // FIXME (ACCURACY): Other units and token attributes require linguistic analysis.
    if options != UNIT_PARAGRAPH {
        return std::ptr::null();
    }
    unsafe { string::as_string(text) }
        .and_then(|text| Tokenizer::paragraphs(text, location, length))
        .map_or(std::ptr::null(), |tokens| boxed::make(class(), tokens))
}

unsafe extern "C" fn CFStringTokenizerSetString(
    tokenizer: CFTypeRef,
    text: CFTypeRef,
    location: CFIndex,
    length: CFIndex,
) {
    if let Some(tokens) = unsafe { boxed::contents::<Tokenizer>(tokenizer, class()) }
        && let Some(text) = unsafe { string::as_string(text) }
        && let Some(replacement) = Tokenizer::paragraphs(text, location, length)
    {
        *tokens = replacement;
    }
}

unsafe extern "C" fn CFStringTokenizerGoToTokenAtIndex(
    tokenizer: CFTypeRef,
    index: CFIndex,
) -> u64 {
    let Some(tokens) = (unsafe { boxed::contents::<Tokenizer>(tokenizer, class()) }) else {
        return TOKEN_NONE;
    };
    tokens.cursor = tokens
        .boundaries
        .partition_point(|&boundary| boundary <= index);
    tokens.token_type()
}

unsafe extern "C" fn CFStringTokenizerAdvanceToNextToken(tokenizer: CFTypeRef) -> u64 {
    let Some(tokens) = (unsafe { boxed::contents::<Tokenizer>(tokenizer, class()) }) else {
        return TOKEN_NONE;
    };
    if tokens.cursor < tokens.boundaries.len() {
        tokens.cursor += 1;
    }
    tokens.token_type()
}

unsafe extern "C" fn CFStringTokenizerGetCurrentTokenRange(tokenizer: CFTypeRef) -> CFRange {
    let tokens = unsafe { boxed::contents_ref::<Tokenizer>(tokenizer, class()) };
    let Some(tokens) = tokens.filter(|tokens| tokens.token_type() != TOKEN_NONE) else {
        return CFRange {
            location: NOT_FOUND,
            length: 0,
        };
    };
    let location = tokens.boundaries[tokens.cursor - 1];
    CFRange {
        location,
        length: tokens.boundaries[tokens.cursor] - location,
    }
}

exports::exports! {
    functions {
        "CFStringTokenizerGetTypeID" => CFStringTokenizerGetTypeID,
        "CFStringTokenizerCreate" => CFStringTokenizerCreate,
        "CFStringTokenizerSetString" => CFStringTokenizerSetString,
        "CFStringTokenizerGoToTokenAtIndex" => CFStringTokenizerGoToTokenAtIndex,
        "CFStringTokenizerAdvanceToNextToken" => CFStringTokenizerAdvanceToNextToken,
        "CFStringTokenizerGetCurrentTokenRange" => CFStringTokenizerGetCurrentTokenRange,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{CFGetTypeID, CFRelease};
    use std::ptr::null;

    fn range(tokenizer: CFTypeRef) -> (CFIndex, CFIndex) {
        let result = unsafe { CFStringTokenizerGetCurrentTokenRange(tokenizer) };
        (result.location, result.length)
    }

    #[test]
    fn paragraphs_include_their_delimiter_and_keep_absolute_utf16_offsets() {
        crate::bootstrap();
        let text = "_文😀\r\n\n\rA\u{0085}B\u{2028}C\u{2029}D_";
        let string = string::from_utf16(&text.encode_utf16().collect::<Vec<_>>());
        unsafe {
            let tokens = CFStringTokenizerCreate(null(), string, 1, 14, UNIT_PARAGRAPH, null());
            CFRelease(string);
            assert!(!tokens.is_null());
            assert_eq!(CFGetTypeID(tokens), CFStringTokenizerGetTypeID());
            assert_eq!(range(tokens), (NOT_FOUND, 0));
            for expected in [(1, 5), (6, 1), (7, 1), (8, 6), (14, 1)] {
                assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
                assert_eq!(range(tokens), expected);
            }
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NONE);
            assert_eq!(range(tokens), (NOT_FOUND, 0));
            assert_eq!(CFStringTokenizerGoToTokenAtIndex(tokens, 5), TOKEN_NORMAL);
            assert_eq!(range(tokens), (1, 5));
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
            assert_eq!(range(tokens), (6, 1));
            CFRelease(tokens);
        }
    }

    #[test]
    fn resetting_a_tokenizer_restarts_iteration_over_the_selected_range() {
        crate::bootstrap();
        let text = string::from_bytes(b"one\ntwo\n", false);
        unsafe {
            let tokens = CFStringTokenizerCreate(null(), text, 0, 8, UNIT_PARAGRAPH, null());
            assert_eq!(CFStringTokenizerGoToTokenAtIndex(tokens, 4), TOKEN_NORMAL);
            assert_eq!(range(tokens), (4, 4));
            CFStringTokenizerSetString(tokens, text, 1, 3);
            assert_eq!(range(tokens), (NOT_FOUND, 0));
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
            assert_eq!(range(tokens), (1, 3));
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NONE);
            assert_eq!(CFStringTokenizerGoToTokenAtIndex(tokens, 4), TOKEN_NONE);
            CFStringTokenizerSetString(tokens, text, 8, 0);
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NONE);
            CFRelease(tokens);
            CFRelease(text);
        }
    }
}
