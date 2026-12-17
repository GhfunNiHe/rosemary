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

/// The language tag, as an ISO 639-1 code, whose script is most consistent
/// with the text's. A script census is enough to choose between the languages
/// Word asks about; a full linguistic model is not available here.
fn best_language(
    text: &string::CFString,
    range_start: CFIndex,
    range_length: CFIndex,
) -> Option<&'static str> {
    let start = usize::try_from(range_start).ok()?;
    let end = start.checked_add(usize::try_from(range_length).ok()?)?;
    let units = text.utf16();
    let selected = units.get(start..end)?;
    let letters: Vec<char> = String::from_utf16_lossy(selected)
        .chars()
        .filter(|c| c.is_alphabetic())
        .collect();
    if letters.is_empty() {
        return None;
    }
    let mut latin = 0usize;
    let mut greek = 0usize;
    let mut cyrillic = 0usize;
    let mut arabic = 0usize;
    let mut hebrew = 0usize;
    let mut devanagari = 0usize;
    let mut japanese = 0usize;
    let mut korean = 0usize;
    let mut chinese = 0usize;
    let mut thai = 0usize;
    for c in &letters {
        let n = *c as u32;
        match n {
            0x0041..=0x024F | 0x1E00..=0x1EFF => latin += 1,
            0x0370..=0x03FF => greek += 1,
            0x0400..=0x052F => cyrillic += 1,
            0x0590..=0x05FF => hebrew += 1,
            0x0600..=0x06FF | 0x0750..=0x077F => arabic += 1,
            0x0900..=0x097F => devanagari += 1,
            0x0E00..=0x0E7F => thai += 1,
            0x3040..=0x30FF | 0x31F0..=0x31FF => japanese += 1,
            0xAC00..=0xD7AF | 0x1100..=0x11FF | 0x3130..=0x318F => korean += 1,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF => chinese += 1,
            _ => {}
        }
    }
    let mut best = ("", 0usize);
    for (tag, count) in [
        ("ja", japanese),
        ("ko", korean),
        ("zh", chinese),
        ("ru", cyrillic),
        ("el", greek),
        ("he", hebrew),
        ("ar", arabic),
        ("hi", devanagari),
        ("th", thai),
    ] {
        if count > best.1 {
            best = (tag, count);
        }
    }
    if best.1 == 0 && latin > 0 {
        // With no linguistic dictionary here, all-Latin text gets English.
        return Some("en");
    }
    (best.1 > 0).then_some(best.0)
}

/// `CFStringRef CFStringTokenizerCopyBestStringLanguage(CFStringRef, CFRange)`.
/// Returns a language tag the caller must release, or null for an empty or
/// out-of-range selection.
pub unsafe extern "C" fn CFStringTokenizerCopyBestStringLanguage(
    string: CFTypeRef,
    location: CFIndex,
    length: CFIndex,
) -> CFTypeRef {
    let Some(string) = (unsafe { string::as_string(string) }) else {
        return std::ptr::null();
    };
    match best_language(string, location, length) {
        Some(tag) => string::from_bytes(tag.as_bytes(), false),
        None => std::ptr::null(),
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
        "CFStringTokenizerCopyBestStringLanguage" => CFStringTokenizerCopyBestStringLanguage,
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

    fn tag(text: CFTypeRef, location: CFIndex, length: CFIndex) -> String {
        let language = unsafe { CFStringTokenizerCopyBestStringLanguage(text, location, length) };
        assert!(!language.is_null());
        let tag = unsafe { string::as_string(language) }
            .expect("language must be a CFString")
            .utf8();
        unsafe { CFRelease(language) };
        String::from_utf8(tag).unwrap()
    }

    #[test]
    fn best_language_reads_only_the_selected_range_and_reports_null_for_empty_text() {
        crate::bootstrap();
        let text = string::from_utf16(
            &"xx \u{4f60}\u{597d}\u{4e16}\u{754c}"
                .encode_utf16()
                .collect::<Vec<_>>(),
        );
        assert_eq!(tag(text, 2, 4), "zh");
        let english = string::from_bytes(b"hello world", false);
        assert_eq!(tag(english, 0, 5), "en");
        let language = unsafe { CFStringTokenizerCopyBestStringLanguage(english, 0, 0) };
        assert!(language.is_null());
        let language = unsafe { CFStringTokenizerCopyBestStringLanguage(text, 2, 4) };
        assert!(!language.is_null());
        unsafe { CFRelease(language) };
        let language = unsafe { CFStringTokenizerCopyBestStringLanguage(english, 0, 100) };
        assert!(language.is_null());
        unsafe {
            CFRelease(text);
            CFRelease(english);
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
