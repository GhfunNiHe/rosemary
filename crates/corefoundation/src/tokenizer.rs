#![allow(non_snake_case)]

use std::sync::OnceLock;

use objc::class::Class;

use crate::api::{CFAllocatorRef, CFRange, NOT_FOUND};
use crate::base::{CFIndex, CFTypeID, CFTypeRef};
use crate::{base, boxed, string};

const UNIT_MASK: u64 = 0xff;
const UNIT_WORD: u64 = 0;
const UNIT_SENTENCE: u64 = 1;
const UNIT_PARAGRAPH: u64 = 2;
const UNIT_LINE_BREAK: u64 = 3;
const UNIT_WORD_BOUNDARY: u64 = 4;
const TOKEN_NONE: u64 = 0;
const TOKEN_NORMAL: u64 = 1;
const CR: u16 = b'\r' as u16;
const LF: u16 = b'\n' as u16;
const PARAGRAPH_SEPARATOR: u16 = 0x2029;

struct Tokenizer {
    unit: u64,
    ranges: Vec<CFRange>,
    next: usize,
    current: Option<CFRange>,
}

impl Tokenizer {
    fn from_units(
        text: &string::CFString,
        location: CFIndex,
        length: CFIndex,
        unit: u64,
    ) -> Option<Self> {
        use icu_segmenter::{LineSegmenter, SentenceSegmenter, WordSegmenter};

        let start = usize::try_from(location).ok()?;
        let end = start.checked_add(usize::try_from(length).ok()?)?;
        let units = text.utf16();
        let selected = units.get(start..end)?;
        let mut ranges = Vec::new();
        let mut previous = 0;
        let mut boundary = |end: usize| {
            let begin = std::mem::replace(&mut previous, end);
            if begin == end {
                return;
            }
            // Word skips separators; WordBoundary exposes every interval.
            if unit == UNIT_WORD
                && !char::decode_utf16(selected[begin..end].iter().copied())
                    .flatten()
                    .any(char::is_alphanumeric)
            {
                return;
            }
            ranges.push(CFRange {
                location: location + begin as CFIndex,
                length: (end - begin) as CFIndex,
            });
        };
        // FIXME (ACCURACY): ICU's invariant boundaries lack locale tailoring.
        match unit {
            UNIT_WORD | UNIT_WORD_BOUNDARY => WordSegmenter::new_dictionary(Default::default())
                .segment_utf16(selected)
                .for_each(boundary),
            UNIT_SENTENCE => SentenceSegmenter::new(Default::default())
                .segment_utf16(selected)
                .for_each(boundary),
            UNIT_LINE_BREAK => LineSegmenter::new_dictionary(Default::default())
                .segment_utf16(selected)
                .for_each(boundary),
            UNIT_PARAGRAPH => {
                for (offset, &unit) in selected.iter().enumerate() {
                    let next = offset + 1;
                    if unit == CR && selected.get(next) == Some(&LF) {
                        continue;
                    }
                    if matches!(unit, CR | LF | PARAGRAPH_SEPARATOR) || next == selected.len() {
                        boundary(next);
                    }
                }
            }
            _ => return None,
        }
        Some(Self {
            unit,
            ranges,
            next: 0,
            current: None,
        })
    }

    fn advance(&mut self) -> u64 {
        self.current = self.ranges.get(self.next).copied();
        if self.current.is_some() {
            self.next += 1;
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
    let unit = options & UNIT_MASK;
    let attributes = options & !UNIT_MASK;
    // Attribute flags alter token metadata, which this compact tokenizer does
    // not represent. Reject them instead of silently returning wrong data.
    if attributes != 0 || unit > UNIT_WORD_BOUNDARY {
        return std::ptr::null();
    }
    unsafe { string::as_string(text) }
        .and_then(|text| Tokenizer::from_units(text, location, length, unit))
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
        && let Some(replacement) = Tokenizer::from_units(text, location, length, tokens.unit)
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
    tokens.next = tokens
        .ranges
        .partition_point(|range| range.location + range.length <= index);
    if tokens
        .ranges
        .get(tokens.next)
        .is_some_and(|range| index < range.location)
    {
        tokens.current = None;
        return TOKEN_NONE;
    }
    tokens.advance()
}

unsafe extern "C" fn CFStringTokenizerAdvanceToNextToken(tokenizer: CFTypeRef) -> u64 {
    let Some(tokens) = (unsafe { boxed::contents::<Tokenizer>(tokenizer, class()) }) else {
        return TOKEN_NONE;
    };
    tokens.advance()
}

unsafe extern "C" fn CFStringTokenizerGetCurrentTokenRange(tokenizer: CFTypeRef) -> CFRange {
    // SAFETY: the caller keeps the tokenizer live while we copy the range.
    unsafe { boxed::contents_ref::<Tokenizer>(tokenizer, class()) }
        .and_then(|tokens| tokens.current)
        .unwrap_or(CFRange {
            location: NOT_FOUND,
            length: 0,
        })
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
    fn word_ranges_skip_separators_and_survive_reset() {
        crate::bootstrap();
        let text = string::from_utf16(&"_a, 😀 b_".encode_utf16().collect::<Vec<_>>());
        // SAFETY: both objects are held throughout the walk.
        unsafe {
            let tokens = CFStringTokenizerCreate(null(), text, 1, 7, UNIT_WORD, null());
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
            assert_eq!(range(tokens), (1, 1));
            assert_eq!(CFStringTokenizerGoToTokenAtIndex(tokens, 2), TOKEN_NONE);
            assert_eq!(range(tokens), (NOT_FOUND, 0));
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
            assert_eq!(range(tokens), (7, 1));
            CFStringTokenizerSetString(tokens, text, 2, 6);
            assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
            assert_eq!(range(tokens), (7, 1));
            CFRelease(tokens);
            let tokens = CFStringTokenizerCreate(null(), text, 1, 7, UNIT_WORD_BOUNDARY, null());
            assert_eq!(CFStringTokenizerGoToTokenAtIndex(tokens, 5), TOKEN_NORMAL);
            assert_eq!(range(tokens), (4, 2));
            CFRelease(tokens);
            CFRelease(text);
        }
    }

    #[test]
    fn sentence_and_line_breaks_have_distinct_utf16_boundaries() {
        crate::bootstrap();
        let text = string::from_bytes(b"One two. Next", false);
        // SAFETY: the selected range covers the live string.
        unsafe {
            for (unit, first) in [(UNIT_SENTENCE, (0, 9)), (UNIT_LINE_BREAK, (0, 4))] {
                let tokens = CFStringTokenizerCreate(null(), text, 0, 13, unit, null());
                assert_eq!(CFStringTokenizerAdvanceToNextToken(tokens), TOKEN_NORMAL);
                assert_eq!(range(tokens), first);
                CFRelease(tokens);
            }
            CFRelease(text);
        }
    }

    #[test]
    fn unsupported_attributes_and_units_are_rejected() {
        crate::bootstrap();
        let text = string::from_bytes(b"one", false);
        const LATIN_TRANSCRIPTION: u64 = 1 << 16;
        const LANGUAGE: u64 = 1 << 17;
        // SAFETY: the string is live; no unsupported option should create a tokenizer.
        unsafe {
            for options in [UNIT_PARAGRAPH | LANGUAGE, LATIN_TRANSCRIPTION, UNIT_MASK] {
                assert!(CFStringTokenizerCreate(null(), text, 0, 3, options, null()).is_null());
            }
            CFRelease(text);
        }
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
