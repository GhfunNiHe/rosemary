//! `NSScanner`: a cursor that reads numbers and text out of a string.
//!
//! The scan location is counted in UTF-16 code units, as `NSRange` and
//! `NSString` count them; the text itself is held as `char`s so that a skipped
//! or scanned character is never split.

use std::sync::{Arc, OnceLock};

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

struct Scan {
    chars: Arc<[char]>,
    /// In UTF-16 code units.
    location: usize,
    /// The set whose members are stepped over, retained; `None` is a nil set,
    /// which skips nothing.
    skip: Option<Id>,
    case_sensitive: bool,
}

impl Scan {
    fn new(text: String) -> Scan {
        let chars = text.chars().collect();
        Scan {
            chars,
            location: 0,
            // SAFETY: retained below: the standard set lives for the process.
            skip: Some(objc::arc::retain(
                crate::characterset::whitespace_and_newline_set(),
            )),
            // Apple's default is NO.
            case_sensitive: false,
        }
    }

    /// The UTF-16 offset of a character index.
    fn offset(&self, index: usize) -> usize {
        self.chars[..index]
            .iter()
            .map(|c| c.len_utf16())
            .sum::<usize>()
    }
}

/// Convert a UTF-16 location to a character index without splitting a scalar.
fn char_index(chars: &[char], location: usize) -> usize {
    let mut units = 0;
    for (index, c) in chars.iter().enumerate() {
        if units >= location {
            return index;
        }
        units += c.len_utf16();
    }
    chars.len()
}

/// Failed matches discard this cursor, including any skipped characters.
struct Cursor {
    chars: Arc<[char]>,
    start: usize,
    case_sensitive: bool,
}

impl Cursor {
    /// # Safety
    ///
    /// `receiver` must be a live scanner or nil.
    unsafe fn new(receiver: Id) -> Option<Self> {
        // SAFETY: snapshot before inspecting a character set or calling out.
        let scan = unsafe { scan_of(receiver) }?;
        let (chars, location, skip, case_sensitive) = (
            scan.chars.clone(),
            scan.location,
            scan.skip,
            scan.case_sensitive,
        );
        let mut start = char_index(&chars, location);
        if let Some(set) = skip {
            // SAFETY: the scanner retains its skip set.
            while chars
                .get(start)
                .is_some_and(|c| unsafe { crate::characterset::contains_char(set, *c) })
            {
                start += 1;
            }
        }
        Some(Self {
            chars,
            start,
            case_sensitive,
        })
    }

    fn remaining(&self) -> &[char] {
        &self.chars[self.start..]
    }

    unsafe fn commit(&self, receiver: Id, length: usize) {
        // SAFETY: the scanner this cursor came from is still live.
        if let Some(scan) = unsafe { scan_of(receiver) } {
            scan.location = scan.offset(self.start + length);
        }
    }

    unsafe fn finish_text(&self, receiver: Id, length: usize, out: *mut Id) -> u8 {
        if length == 0 {
            return 0;
        }
        // SAFETY: commit before creating the returned string.
        unsafe { self.commit(receiver, length) };
        if !out.is_null() {
            let text: String = self.remaining()[..length].iter().collect();
            let value = objc::arc::autorelease(crate::string::from_str(&text));
            // SAFETY: the caller supplied writable storage for an object.
            unsafe { out.write(value) };
        }
        1
    }
}

impl Drop for Scan {
    fn drop(&mut self) {
        if let Some(set) = self.skip {
            objc::arc::release(set);
        }
    }
}

fn scan_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        objc::class::ptr(crate::boxed::register::<Scan>(c"NSScanner", None)) as usize
    });
    // SAFETY: a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// # Safety
///
/// `scanner` must be null or an `NSScanner` this runtime allocated.
unsafe fn scan_of<'a>(scanner: Id) -> Option<&'a mut Scan> {
    unsafe { crate::boxed::contents::<Scan>(scanner, scan_class()) }
}

/// The characters of a string argument.
///
/// # Safety
///
/// `text` must be an `NSString` or nil.
unsafe fn string_text(text: Id) -> String {
    String::from_utf8_lossy(&unsafe { crate::string::bytes(text) }).into_owned()
}

unsafe extern "C" fn init_with_string(receiver: Id, _sel: Sel, text: Id) -> Id {
    // SAFETY: a string, or nil.
    let text = unsafe { string_text(text) };
    // SAFETY: a newly allocated instance of this class.
    unsafe { crate::boxed::fill(receiver, Scan::new(text)) };
    receiver
}

unsafe extern "C" fn scanner_with_string(_class: Id, _sel: Sel, text: Id) -> Id {
    // SAFETY: a string, or nil.
    let text = unsafe { string_text(text) };
    objc::arc::autorelease(crate::boxed::make(scan_class(), Scan::new(text)))
}

unsafe extern "C" fn string(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: an `NSScanner`.
    let Some(scan) = (unsafe { scan_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    let text: String = scan.chars.iter().collect();
    objc::arc::autorelease(crate::string::from_str(&text))
}

unsafe extern "C" fn scan_location(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: an `NSScanner`.
    unsafe { scan_of(receiver) }.map_or(0, |scan| scan.location)
}

unsafe extern "C" fn set_scan_location(receiver: Id, _sel: Sel, location: usize) {
    // SAFETY: an `NSScanner`.
    if let Some(scan) = unsafe { scan_of(receiver) } {
        let end = scan.offset(scan.chars.len());
        scan.location = location.min(end);
    }
}

unsafe extern "C" fn is_at_end(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: an `NSScanner`.
    u8::from(unsafe { Cursor::new(receiver) }.is_none_or(|cursor| cursor.remaining().is_empty()))
}

unsafe extern "C" fn characters_to_be_skipped(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: an `NSScanner`.
    unsafe { scan_of(receiver) }
        .and_then(|scan| scan.skip)
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn set_characters_to_be_skipped(receiver: Id, _sel: Sel, set: Id) {
    let held = (!set.is_null()).then(|| objc::arc::retain(set));
    // SAFETY: an NSScanner and a character set or nil.
    let old = match unsafe { scan_of(receiver) } {
        Some(scan) => std::mem::replace(&mut scan.skip, held),
        None => held,
    };
    if let Some(old) = old {
        objc::arc::release(old);
    }
}

unsafe extern "C" fn case_sensitive(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: an `NSScanner`.
    unsafe { scan_of(receiver) }.map_or(1, |scan| u8::from(scan.case_sensitive))
}

unsafe extern "C" fn set_case_sensitive(receiver: Id, _sel: Sel, sensitive: u8) {
    // SAFETY: an `NSScanner`.
    if let Some(scan) = unsafe { scan_of(receiver) } {
        scan.case_sensitive = sensitive != 0;
    }
}

unsafe fn scan_literal(receiver: Id, literal: Id, out: *mut Id, up_to: bool) -> u8 {
    const CASE_INSENSITIVE: u64 = 1;
    const ANCHORED: u64 = 8;
    // SAFETY: read the NSString first; a subclass can reenter the scanner.
    let literal = unsafe { string_text(literal) };
    if literal.is_empty() {
        return 0;
    }
    // SAFETY: an NSScanner.
    let Some(cursor) = (unsafe { Cursor::new(receiver) }) else {
        return 0;
    };
    let rest = cursor.remaining();
    let text: String = rest.iter().collect();
    // CFStringGetLength counts bytes on narrow strings, not UTF-16 units.
    let haystack = corefoundation::string::from_utf16(&text.encode_utf16().collect::<Vec<_>>());
    let needle = corefoundation::string::from_utf16(&literal.encode_utf16().collect::<Vec<_>>());
    let mut options = if up_to { 0 } else { ANCHORED };
    if !cursor.case_sensitive {
        options |= CASE_INSENSITIVE;
    }
    // CF returns the original UTF-16 range even when folding expands a scalar.
    // SAFETY: both strings are owned until the search returns.
    let found = unsafe { corefoundation::api::CFStringFind(haystack, needle, options) };
    objc::arc::release(needle as Id);
    objc::arc::release(haystack as Id);
    let length = match (up_to, found.location < 0) {
        (true, true) => rest.len(),
        (true, false) => char_index(rest, found.location as usize),
        (false, true) => return 0,
        (false, false) => char_index(rest, found.length as usize),
    };
    // SAFETY: the caller's out-pointer or null.
    unsafe { cursor.finish_text(receiver, length, out) }
}

unsafe extern "C" fn scan_string(receiver: Id, _sel: Sel, literal: Id, out: *mut Id) -> u8 {
    // SAFETY: an NSScanner, a string or nil, and an out-pointer.
    unsafe { scan_literal(receiver, literal, out, false) }
}

unsafe extern "C" fn scan_up_to_string(receiver: Id, _sel: Sel, literal: Id, out: *mut Id) -> u8 {
    // SAFETY: as scan_string.
    unsafe { scan_literal(receiver, literal, out, true) }
}

unsafe extern "C" fn scan_characters(
    receiver: Id,
    _sel: Sel,
    set: Id,
    out: *mut Id,
    up_to: bool,
) -> u8 {
    if set.is_null() {
        return 0;
    }
    // SAFETY: snapshot the scanner before any membership queries.
    let Some(cursor) = (unsafe { Cursor::new(receiver) }) else {
        return 0;
    };
    let length = cursor
        .remaining()
        .iter()
        .take_while(|c| {
            // SAFETY: a character set the caller passed.
            let member = unsafe { crate::characterset::contains_char(set, **c) };
            member != up_to
        })
        .count();
    // SAFETY: the caller's out-pointer, or null.
    unsafe { cursor.finish_text(receiver, length, out) }
}

unsafe extern "C" fn scan_characters_from_set(
    receiver: Id,
    _sel: Sel,
    set: Id,
    out: *mut Id,
) -> u8 {
    // SAFETY: as `scan_characters`, with the mirror condition.
    unsafe {
        scan_characters(
            receiver,
            objc::sel::get("scanCharactersFromSet:intoString:"),
            set,
            out,
            false,
        )
    }
}

unsafe extern "C" fn scan_up_to_characters_from_set(
    receiver: Id,
    _sel: Sel,
    set: Id,
    out: *mut Id,
) -> u8 {
    // SAFETY: as `scan_characters`, stopping at the first member.
    unsafe {
        scan_characters(
            receiver,
            objc::sel::get("scanUpToCharactersFromSet:intoString:"),
            set,
            out,
            true,
        )
    }
}

/// Scan an integer of `T`, reporting overflow as a failure that moves nothing.
unsafe fn scan_integer<T: TryFrom<i128>>(receiver: Id, out: *mut T, radix: u32, hex: bool) -> u8 {
    // SAFETY: an NSScanner and an out-pointer.
    let Some(cursor) = (unsafe { Cursor::new(receiver) }) else {
        return 0;
    };
    let rest = cursor.remaining();
    let mut index = 0;
    let negative = match rest.first() {
        Some('-') if !hex => {
            index = 1;
            true
        }
        Some('+') if !hex => {
            index = 1;
            false
        }
        _ => false,
    };
    if hex && rest.get(index) == Some(&'0') && matches!(rest.get(index + 1), Some('x' | 'X')) {
        index += 2;
    }
    let digits_start = index;
    while rest.get(index).is_some_and(|c| c.is_digit(radix)) {
        index += 1;
    }
    if index == digits_start {
        return 0;
    }
    let text: String = rest[digits_start..index].iter().collect();
    let Ok(magnitude) = i128::from_str_radix(&text, radix) else {
        return 0;
    };
    let signed = if negative { -magnitude } else { magnitude };
    let Ok(value) = T::try_from(signed) else {
        return 0;
    };
    // SAFETY: the caller's out-pointer, or null.
    if let Some(out) = unsafe { out.as_mut() } {
        *out = value;
    }
    // SAFETY: this scanner's cursor matched a complete integer.
    unsafe { cursor.commit(receiver, index) };
    1
}

unsafe extern "C" fn scan_int(receiver: Id, _sel: Sel, out: *mut i32) -> u8 {
    // SAFETY: as `scan_integer`, over decimal digits.
    unsafe { scan_integer(receiver, out, 10, false) }
}

unsafe extern "C" fn scan_integer_value(receiver: Id, _sel: Sel, out: *mut isize) -> u8 {
    // SAFETY: as `scan_integer`, over decimal digits.
    unsafe { scan_integer(receiver, out, 10, false) }
}

unsafe extern "C" fn scan_long_long(receiver: Id, _sel: Sel, out: *mut i64) -> u8 {
    // SAFETY: as `scan_integer`, over decimal digits.
    unsafe { scan_integer(receiver, out, 10, false) }
}

unsafe extern "C" fn scan_hex_int(receiver: Id, _sel: Sel, out: *mut u32) -> u8 {
    // SAFETY: as `scan_integer`, over hexadecimal digits.
    unsafe { scan_integer(receiver, out, 16, true) }
}

unsafe extern "C" fn scan_hex_long_long(receiver: Id, _sel: Sel, out: *mut u64) -> u8 {
    // SAFETY: as `scan_integer`, over hexadecimal digits.
    unsafe { scan_integer(receiver, out, 16, true) }
}

/// Scan a floating-point number: sign, digits, an optional fraction and an
/// optional decimal exponent. The longest prefix that parses wins.
unsafe fn scan_real<T: std::str::FromStr>(receiver: Id, out: *mut T) -> u8 {
    // SAFETY: an NSScanner and an out-pointer.
    let Some(cursor) = (unsafe { Cursor::new(receiver) }) else {
        return 0;
    };
    let rest = cursor.remaining();
    let mut length = 0;
    while rest
        .get(length)
        .is_some_and(|c| c.is_ascii_digit() || matches!(c, '+' | '-' | '.' | 'e' | 'E'))
    {
        length += 1;
    }
    while length > 0 {
        let text: String = rest[..length].iter().collect();
        if let Ok(value) = T::from_str(&text) {
            // SAFETY: the caller's out-pointer, or null.
            if let Some(out) = unsafe { out.as_mut() } {
                *out = value;
            }
            // SAFETY: this scanner's cursor matched a real number.
            unsafe { cursor.commit(receiver, length) };
            return 1;
        }
        length -= 1;
    }
    0
}

unsafe extern "C" fn scan_double(receiver: Id, _sel: Sel, out: *mut f64) -> u8 {
    // SAFETY: as `scan_real`, with a double out-pointer.
    unsafe { scan_real(receiver, out) }
}

unsafe extern "C" fn scan_float(receiver: Id, _sel: Sel, out: *mut f32) -> u8 {
    // SAFETY: as `scan_real`, with a float out-pointer.
    unsafe { scan_real(receiver, out) }
}

pub(crate) fn install() {
    let class = scan_class();
    class_methods!(class, {
        "scannerWithString:" => scanner_with_string, c"@24@0:8@16"
    });
    methods!(class, {
        "initWithString:" => init_with_string, c"@24@0:8@16";
        "string" => string, c"@16@0:8";
        "scanLocation" => scan_location, c"Q16@0:8";
        "setScanLocation:" => set_scan_location, c"v24@0:8Q16";
        "isAtEnd" => is_at_end, c"c16@0:8";
        "charactersToBeSkipped" => characters_to_be_skipped, c"@16@0:8";
        "setCharactersToBeSkipped:" => set_characters_to_be_skipped, c"v24@0:8@16";
        "caseSensitive" => case_sensitive, c"c16@0:8";
        "setCaseSensitive:" => set_case_sensitive, c"v20@0:8c16";
        "scanString:intoString:" => scan_string, c"c32@0:8@16^@24";
        "scanUpToString:intoString:" => scan_up_to_string, c"c32@0:8@16^@24";
        "scanCharactersFromSet:intoString:" => scan_characters_from_set, c"c32@0:8@16^@24";
        "scanUpToCharactersFromSet:intoString:" => scan_up_to_characters_from_set,
            c"c32@0:8@16^@24";
        "scanInt:" => scan_int, c"c24@0:8^i16";
        "scanInteger:" => scan_integer_value, c"c24@0:8^q16";
        "scanLongLong:" => scan_long_long, c"c24@0:8^q16";
        "scanDouble:" => scan_double, c"c24@0:8^d16";
        "scanFloat:" => scan_float, c"c24@0:8^f16";
        "scanHexInt:" => scan_hex_int, c"c24@0:8^I16";
        "scanHexLongLong:" => scan_hex_long_long, c"c24@0:8^Q16"
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scanner(text: &str) -> Id {
        crate::bootstrap();
        // SAFETY: the class is registered by `install`, and the argument is a
        // string this test owns.
        unsafe {
            scanner_with_string(
                objc::class::ptr(scan_class()) as Id,
                objc::sel::get("scannerWithString:"),
                crate::string::from_str(text),
            )
        }
    }

    #[test]
    fn a_scanner_reads_numbers_and_skips_whitespace() {
        let scan = scanner("  42 -7 0x1f 2.5");
        // SAFETY: direct calls with the signatures installed above.
        unsafe {
            let mut value = 0i32;
            assert_eq!(scan_int(scan, objc::sel::get("scanInt:"), &mut value), 1);
            assert_eq!(value, 42);
            let mut integer = 0i64;
            assert_eq!(
                scan_long_long(scan, objc::sel::get("scanLongLong:"), &mut integer),
                1
            );
            assert_eq!(integer, -7);
            let mut hex = 0u32;
            assert_eq!(
                scan_hex_int(scan, objc::sel::get("scanHexInt:"), &mut hex),
                1
            );
            assert_eq!(hex, 0x1f);
            let mut real = 0f64;
            assert_eq!(
                scan_double(scan, objc::sel::get("scanDouble:"), &mut real),
                1
            );
            assert_eq!(real, 2.5);
            assert_eq!(is_at_end(scan, objc::sel::get("isAtEnd")), 1);
        }
    }

    #[test]
    fn an_integer_that_overflows_is_not_scanned() {
        let scan = scanner("99999999999 rest");
        // SAFETY: as above.
        unsafe {
            let mut value = 0i32;
            assert_eq!(scan_int(scan, objc::sel::get("scanInt:"), &mut value), 0);
            assert_eq!(value, 0);
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 0);
        }
    }

    #[test]
    fn scanning_a_string_moves_the_location_and_answers_it() {
        let scan = scanner("  hello world");
        // SAFETY: as above.
        unsafe {
            let mut out: Id = std::ptr::null_mut();
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    crate::string::from_str("hello"),
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), b"hello");
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 7);
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    crate::string::from_str("hello"),
                    std::ptr::null_mut()
                ),
                0
            );
        }
    }

    #[test]
    fn scan_up_to_a_string_stops_before_it() {
        let scan = scanner("key=value");
        // SAFETY: as above.
        unsafe {
            let mut out: Id = std::ptr::null_mut();
            assert_eq!(
                scan_up_to_string(
                    scan,
                    objc::sel::get("scanUpToString:intoString:"),
                    crate::string::from_str("="),
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), b"key");
            let mut equal: Id = std::ptr::null_mut();
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    crate::string::from_str("="),
                    &mut equal
                ),
                1
            );
            assert_eq!(crate::string::bytes(equal), b"=");
        }
    }

    #[test]
    fn scanning_characters_from_a_set_stops_at_a_non_member() {
        let scan = scanner("abc123");
        // SAFETY: a character set and this scanner.
        unsafe {
            let letters = crate::characterset::characters_in_string("abc");
            let mut out: Id = std::ptr::null_mut();
            assert_eq!(
                scan_characters_from_set(
                    scan,
                    objc::sel::get("scanCharactersFromSet:intoString:"),
                    letters,
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), b"abc");
            let mut number: Id = std::ptr::null_mut();
            assert_eq!(
                scan_up_to_characters_from_set(
                    scan,
                    objc::sel::get("scanUpToCharactersFromSet:intoString:"),
                    letters,
                    &mut number
                ),
                1
            );
            assert_eq!(crate::string::bytes(number), b"123");
        }
    }

    #[test]
    fn a_case_insensitive_scanner_matches_either_case() {
        let scan = scanner("Hello");
        // SAFETY: as above.
        unsafe {
            set_case_sensitive(scan, objc::sel::get("setCaseSensitive:"), 0);
            let mut out: Id = std::ptr::null_mut();
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    crate::string::from_str("hello"),
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), b"Hello");
        }
    }

    #[test]
    fn scanning_is_case_insensitive_by_default() {
        let scan = scanner("Hello");
        // SAFETY: direct calls with the signatures installed above.
        unsafe {
            assert_eq!(case_sensitive(scan, objc::sel::get("caseSensitive")), 0);
            let mut out: Id = std::ptr::null_mut();
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    crate::string::from_str("hello"),
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), b"Hello");
        }
    }

    #[test]
    fn failed_numeric_scans_leave_whitespace_unconsumed() {
        let scan = scanner("  x");
        // SAFETY: all numeric scans accept a null out-pointer.
        unsafe {
            let mut value = 17;
            assert_eq!(scan_int(scan, objc::sel::get("scanInt:"), &mut value), 0);
            assert_eq!(value, 17);
            assert_eq!(
                scan_integer_value(scan, objc::sel::get("scanInteger:"), std::ptr::null_mut()),
                0
            );
            assert_eq!(
                scan_long_long(scan, objc::sel::get("scanLongLong:"), std::ptr::null_mut()),
                0
            );
            assert_eq!(
                scan_hex_int(scan, objc::sel::get("scanHexInt:"), std::ptr::null_mut()),
                0
            );
            assert_eq!(
                scan_hex_long_long(
                    scan,
                    objc::sel::get("scanHexLongLong:"),
                    std::ptr::null_mut()
                ),
                0
            );
            assert_eq!(
                scan_float(scan, objc::sel::get("scanFloat:"), std::ptr::null_mut()),
                0
            );
            assert_eq!(
                scan_double(scan, objc::sel::get("scanDouble:"), std::ptr::null_mut()),
                0
            );
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 0);
        }
    }

    #[test]
    fn empty_matches_after_skipping_do_not_advance() {
        let scan = scanner("  x");
        let x = crate::string::from_str("x");
        let mut out = x;
        // SAFETY: a live scanner, string, character sets and writable out-pointer.
        unsafe {
            assert_eq!(
                scan_up_to_string(
                    scan,
                    objc::sel::get("scanUpToString:intoString:"),
                    x,
                    &mut out
                ),
                0
            );
            assert_eq!(
                scan_characters_from_set(
                    scan,
                    objc::sel::get("scanCharactersFromSet:intoString:"),
                    crate::characterset::characters_in_string("y"),
                    &mut out
                ),
                0
            );
            assert_eq!(
                scan_up_to_characters_from_set(
                    scan,
                    objc::sel::get("scanUpToCharactersFromSet:intoString:"),
                    crate::characterset::characters_in_string("x"),
                    &mut out
                ),
                0
            );
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 0);
            assert_eq!(out, x);
        }
        objc::arc::release(x);
    }

    #[test]
    fn literal_subclass_can_move_the_scanner_before_matching() {
        unsafe extern "C" fn length(receiver: Id, _sel: Sel) -> usize {
            let class = objc::class::lookup(c"RosemaryScannerLiteral").unwrap();
            // SAFETY: this subclass stores a scanner kept alive by the test.
            let scan = unsafe { *crate::boxed::contents::<Id>(receiver, class).unwrap() };
            unsafe { set_scan_location(scan, objc::sel::get("setScanLocation:"), 1) };
            1
        }
        unsafe extern "C" fn character(_receiver: Id, _sel: Sel, _index: usize) -> u16 {
            u16::from(b'x')
        }
        let scan = scanner("ax");
        let class = crate::boxed::register::<Id>(
            c"RosemaryScannerLiteral",
            Some(objc::class::lookup(c"NSString").unwrap()),
        );
        methods!(class, {
            "length" => length, c"Q16@0:8";
            "characterAtIndex:" => character, c"S24@0:8Q16"
        });
        let literal = crate::boxed::make(class, scan);
        // SAFETY: the literal is a live NSString subclass.
        unsafe {
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    literal,
                    std::ptr::null_mut()
                ),
                1
            );
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 2);
        }
        objc::arc::release(literal);
    }

    #[test]
    fn unicode_matches_return_original_text_and_utf16_offsets() {
        let scan = scanner("  🦊Éß!");
        let literal = crate::string::from_str("éSS");
        let mut out = std::ptr::null_mut();
        // SAFETY: the scanner and string are live throughout.
        unsafe {
            assert_eq!(
                scan_up_to_string(
                    scan,
                    objc::sel::get("scanUpToString:intoString:"),
                    literal,
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), "🦊".as_bytes());
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 4);
            set_case_sensitive(scan, objc::sel::get("setCaseSensitive:"), 1);
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    literal,
                    &mut out
                ),
                0
            );
            set_case_sensitive(scan, objc::sel::get("setCaseSensitive:"), 0);
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    literal,
                    &mut out
                ),
                1
            );
            assert_eq!(crate::string::bytes(out), "Éß".as_bytes());
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 6);
        }
        objc::arc::release(literal);
    }

    #[test]
    fn a_failed_scan_leaves_the_scan_location() {
        let scan = scanner("  World");
        // SAFETY: as above.
        unsafe {
            let mut out: Id = std::ptr::null_mut();
            assert_eq!(
                scan_string(
                    scan,
                    objc::sel::get("scanString:intoString:"),
                    crate::string::from_str("hello"),
                    &mut out
                ),
                0
            );
            // The skipped whitespace must not move the location on failure.
            assert_eq!(scan_location(scan, objc::sel::get("scanLocation")), 0);
        }
    }
}
