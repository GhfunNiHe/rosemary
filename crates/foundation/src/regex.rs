//! `NSRegularExpression` and the `NSTextCheckingResult` objects it answers with.
//!
//! Matching is backed by `fancy-regex`, which is already a dependency for
//! `NSPredicate`'s `MATCHES`. Ranges handed across the boundary are in UTF-16
//! code units, so every match offset is translated through the UTF-16/UTF-8
//! map of the receiver string.

use std::ops::Range;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use objc::object::Id;
use objc::sel::Sel;

use crate::boxed;
use crate::define::{class_methods, methods};
use crate::geometry::NSRange;

/// `NSRegularExpressionOptions`.
#[allow(dead_code)]
pub mod options {
    pub const CASE_INSENSITIVE: usize = 1 << 0;
    pub const ALLOW_COMMENTS_AND_WHITESPACE: usize = 1 << 1;
    pub const IGNORE_METACHARACTERS: usize = 1 << 2;
    pub const DOT_MATCHES_LINE_SEPARATORS: usize = 1 << 3;
    pub const ANCHORS_MATCH_LINES: usize = 1 << 4;
    pub const USE_UNIX_LINE_SEPARATORS: usize = 1 << 5;
    pub const USE_UNICODE_WORD_BOUNDARIES: usize = 1 << 6;
}

/// `NSMatchingOptions`.
#[allow(dead_code)]
pub mod matching {
    pub const REPORT_PROGRESS: usize = 1 << 0;
    pub const REPORT_COMPLETION: usize = 1 << 1;
    pub const ANCHORED: usize = 1 << 2;
    pub const WITH_TRANSPARENT_BOUNDS: usize = 1 << 3;
    pub const WITHOUT_ANCHORING_BOUNDS: usize = 1 << 4;
}

/// `NSMatchingFlags`.
#[allow(dead_code)]
pub mod matching_flags {
    pub const PROGRESS: usize = 1 << 0;
    pub const COMPLETED: usize = 1 << 1;
}

/// `NSTextCheckingTypeRegularExpression`.
pub const RESULT_TYPE_REGULAR_EXPRESSION: usize = 1 << 10;

/// `NSNotFound`.
const NOT_FOUND: usize = isize::MAX as usize;

/// `NSCocoaErrorDomain` error code Foundation uses for a pattern it cannot
/// compile.
const ERROR_INVALID_PATTERN: i64 = 2048;

struct RegexState {
    pattern: String,
    options: usize,
    regex: fancy_regex::Regex,
    capture_groups: usize,
}

struct MatchResult {
    ranges: Vec<NSRange>,
    /// Retained NSRegularExpression, or null.
    regex: Id,
    result_type: usize,
}

impl Drop for MatchResult {
    fn drop(&mut self) {
        if !self.regex.is_null() {
            // SAFETY: retained when the result was made.
            objc::arc::release(self.regex);
        }
    }
}

fn regex_class() -> &'static objc::class::Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = boxed::register::<RegexState>(c"NSRegularExpression", None);
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const objc::class::Class).expect("a class") }
}

fn result_class() -> &'static objc::class::Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = boxed::register::<MatchResult>(c"NSTextCheckingResult", None);
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const objc::class::Class).expect("a class") }
}

/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn regex_state<'a>(object: Id) -> Option<&'a RegexState> {
    // SAFETY: the caller's guarantee.
    unsafe { boxed::contents(object, regex_class()) }.map(|s| &*s)
}

/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn result_state<'a>(object: Id) -> Option<&'a MatchResult> {
    // SAFETY: the caller's guarantee.
    unsafe { boxed::contents(object, result_class()) }.map(|r| &*r)
}

unsafe fn text_of(string: Id) -> Option<String> {
    if string.is_null() {
        return None;
    }
    let bytes = unsafe { crate::string::bytes(string) };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

fn compile(pattern: &str, options: usize) -> Result<RegexState, String> {
    let source = match options & options::IGNORE_METACHARACTERS != 0 {
        true => fancy_regex::escape(pattern).into_owned(),
        false => pattern.to_string(),
    };
    let mut builder = fancy_regex::RegexBuilder::new(&source);
    builder.case_insensitive(options & options::CASE_INSENSITIVE != 0);
    builder.ignore_whitespace(options & options::ALLOW_COMMENTS_AND_WHITESPACE != 0);
    builder.dot_matches_new_line(options & options::DOT_MATCHES_LINE_SEPARATORS != 0);
    builder.multi_line(options & options::ANCHORS_MATCH_LINES != 0);
    // Apple treats CRLF as a line ending unless asked for Unix separators.
    builder.crlf(options & options::USE_UNIX_LINE_SEPARATORS == 0);
    let regex = builder.build().map_err(|e| e.to_string())?;
    let capture_groups = regex.captures_len().saturating_sub(1);
    Ok(RegexState {
        pattern: pattern.to_string(),
        options,
        regex,
        capture_groups,
    })
}

fn set_error(error: *mut Id, message: &str) {
    if !error.is_null() {
        // SAFETY: the caller passes a writable NSError ** out-parameter.
        unsafe {
            *error = crate::error::make("NSCocoaErrorDomain", ERROR_INVALID_PATTERN, message);
        }
    }
}

fn autoreleased_string(text: &str) -> Id {
    // SAFETY: a fresh string follows the convenience-constructor rule.
    unsafe { corefoundation::api::CFAutorelease(crate::string::from_str(text) as CFTypeRef) as Id }
}

/// Translates between UTF-16 code unit offsets (what an `NSRange` holds) and
/// UTF-8 byte offsets (what `fancy-regex` answers with).
struct TextMap<'a> {
    text: &'a str,
    bounds: Vec<(usize, usize)>,
}

impl<'a> TextMap<'a> {
    fn new(text: &'a str) -> Self {
        let mut bounds = Vec::with_capacity(text.len() + 1);
        bounds.push((0, 0));
        let mut units = 0usize;
        for (byte, ch) in text.char_indices() {
            if byte != 0 {
                bounds.push((units, byte));
            }
            units += ch.len_utf16();
        }
        if bounds.last() != Some(&(units, text.len())) {
            bounds.push((units, text.len()));
        }
        Self { text, bounds }
    }

    fn utf16_len(&self) -> usize {
        self.bounds.last().map_or(0, |&(units, _)| units)
    }

    fn byte_for(&self, units: usize, round_up: bool) -> usize {
        if units >= self.utf16_len() {
            return self.text.len();
        }
        let index = self.bounds.partition_point(|&(u, _)| u <= units);
        if index == 0 {
            return 0;
        }
        let (boundary_units, boundary_byte) = self.bounds[index - 1];
        if boundary_units == units {
            return boundary_byte;
        }
        if round_up {
            self.bounds
                .get(index)
                .map_or(self.text.len(), |&(_, byte)| byte)
        } else {
            boundary_byte
        }
    }

    fn units_for(&self, byte: usize) -> usize {
        let index = self.bounds.partition_point(|&(_, b)| b <= byte);
        if index == 0 {
            0
        } else {
            self.bounds[index - 1].0
        }
    }

    fn range_for(&self, bytes: Range<usize>) -> NSRange {
        let start = self.units_for(bytes.start);
        let end = self.units_for(bytes.end);
        NSRange {
            location: start,
            length: end.saturating_sub(start),
        }
    }

    fn byte_range(&self, range: NSRange) -> Range<usize> {
        let total = self.utf16_len();
        let start_units = range.location.min(total);
        let end_units = range
            .location
            .checked_add(range.length)
            .unwrap_or(total)
            .min(total);
        let start = self.byte_for(start_units, false);
        let end = self.byte_for(end_units, true).max(start);
        start..end
    }

    fn slice_units(&self, start_units: usize, end_units: usize) -> &'a str {
        let total = self.utf16_len();
        let start_units = start_units.min(total);
        let end_units = end_units.min(total).max(start_units);
        let start = self.byte_for(start_units, false);
        let end = self.byte_for(end_units, true).max(start);
        &self.text[start..end]
    }

    fn slice(&self, range: NSRange) -> Option<&'a str> {
        if range.location == NOT_FOUND {
            return None;
        }
        let total = self.utf16_len();
        let end = range.location.checked_add(range.length)?;
        if range.location > total || end > total {
            return None;
        }
        Some(self.slice_units(range.location, end))
    }
}

/// Every match's capture ranges for `range` in `text`.
fn collect_matches(
    state: &RegexState,
    map: &TextMap<'_>,
    match_options: usize,
    range: NSRange,
) -> Vec<Vec<NSRange>> {
    let byte_range = map.byte_range(range);
    let sub = &map.text[byte_range.clone()];
    let base = byte_range.start;
    let anchored = match_options & matching::ANCHORED != 0;
    let mut matches = Vec::new();
    for found in state.regex.captures_iter(sub) {
        let Ok(captures) = found else {
            break;
        };
        let Some(full) = captures.get(0) else {
            continue;
        };
        if anchored && full.start() != 0 {
            break;
        }
        let mut ranges = Vec::with_capacity(state.capture_groups + 1);
        for index in 0..=state.capture_groups {
            match captures.get(index) {
                Some(group) => {
                    let start = base + group.start();
                    let end = base + group.end();
                    ranges.push(map.range_for(start..end));
                }
                None => ranges.push(NSRange {
                    location: NOT_FOUND,
                    length: 0,
                }),
            }
        }
        matches.push(ranges);
        if anchored {
            break;
        }
    }
    matches
}

fn make_result(ranges: Vec<NSRange>, regex: Id, result_type: usize) -> Id {
    let regex = if regex.is_null() {
        regex
    } else {
        objc::arc::retain(regex)
    };
    boxed::make(
        result_class(),
        MatchResult {
            ranges,
            regex,
            result_type,
        },
    )
}

/// An autoreleased NSArray of `NSTextCheckingResult`s for `matches`.
fn results_array(regex: Id, matches: Vec<Vec<NSRange>>) -> Id {
    let results: Vec<Id> = matches
        .into_iter()
        .map(|ranges| make_result(ranges, regex, RESULT_TYPE_REGULAR_EXPRESSION))
        .collect();
    let values: Vec<CFTypeRef> = results.iter().map(|&r| r as CFTypeRef).collect();
    let array =
        corefoundation::collections::new_array(&values, Policy::from_type_callbacks(), false);
    for result in results {
        // SAFETY: the array retained each element; drop our creation reference.
        objc::arc::release(result);
    }
    // SAFETY: a fresh array follows the convenience-constructor rule.
    unsafe { corefoundation::api::CFAutorelease(array) as Id }
}

/// Expand `template` (`$0`, `$1`, ... and `\` escapes) against `ranges`.
fn expand_template(template: &str, map: &TextMap<'_>, ranges: &[NSRange]) -> String {
    let chars: Vec<char> = template.chars().collect();
    let mut out = String::new();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '\\' => {
                if index + 1 < chars.len() {
                    out.push(chars[index + 1]);
                    index += 2;
                } else {
                    out.push('\\');
                    index += 1;
                }
            }
            '$' => {
                let start = index + 1;
                let mut end = start;
                while end < chars.len() && chars[end].is_ascii_digit() {
                    end += 1;
                }
                if end == start {
                    out.push('$');
                    index += 1;
                    continue;
                }
                let mut number = 0usize;
                for &digit in &chars[start..end] {
                    number = number
                        .saturating_mul(10)
                        .saturating_add(digit as usize - '0' as usize);
                }
                if let Some(range) = ranges.get(number).copied() {
                    if let Some(text) = map.slice(range) {
                        out.push_str(text);
                    }
                }
                index = end;
            }
            ch => {
                out.push(ch);
                index += 1;
            }
        }
    }
    out
}

fn utf16_range_for_match(ranges: &[NSRange]) -> NSRange {
    ranges.first().copied().unwrap_or(NSRange {
        location: NOT_FOUND,
        length: 0,
    })
}

unsafe extern "C" fn init_with_pattern(
    receiver: Id,
    _sel: Sel,
    pattern: Id,
    options: usize,
    error: *mut Id,
) -> Id {
    // SAFETY: a string or nil.
    let Some(text) = (unsafe { text_of(pattern) }) else {
        set_error(error, "nil pattern");
        // SAFETY: an allocated shell; a failing initializer releases itself.
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    };
    match compile(&text, options) {
        Ok(state) => {
            // SAFETY: an instance of a class registered for `RegexState`.
            unsafe { boxed::fill(receiver, state) };
            receiver
        }
        Err(message) => {
            set_error(error, &format!("invalid regular expression: {message}"));
            // SAFETY: an allocated shell; a failing initializer releases itself.
            objc::arc::release(receiver);
            std::ptr::null_mut()
        }
    }
}

unsafe extern "C" fn regular_expression_with_pattern(
    _class: Id,
    _sel: Sel,
    pattern: Id,
    options: usize,
    error: *mut Id,
) -> Id {
    // SAFETY: a string or nil.
    let Some(text) = (unsafe { text_of(pattern) }) else {
        set_error(error, "nil pattern");
        return std::ptr::null_mut();
    };
    match compile(&text, options) {
        Ok(state) => {
            let object = boxed::make(regex_class(), state);
            // SAFETY: a fresh object follows the convenience-constructor rule.
            unsafe { corefoundation::api::CFAutorelease(object as CFTypeRef) as Id }
        }
        Err(message) => {
            set_error(error, &format!("invalid regular expression: {message}"));
            std::ptr::null_mut()
        }
    }
}

unsafe extern "C" fn escaped_pattern_for_string(_class: Id, _sel: Sel, string: Id) -> Id {
    // SAFETY: a string or nil.
    let text = unsafe { text_of(string) }.unwrap_or_default();
    let escaped = fancy_regex::escape(&text);
    autoreleased_string(&escaped)
}

unsafe extern "C" fn escaped_template_for_string(_class: Id, _sel: Sel, string: Id) -> Id {
    // SAFETY: a string or nil.
    let text = unsafe { text_of(string) }.unwrap_or_default();
    let mut escaped = String::with_capacity(text.len());
    for ch in text.chars() {
        if ch == '\\' || ch == '$' {
            escaped.push('\\');
        }
        escaped.push(ch);
    }
    autoreleased_string(&escaped)
}

unsafe extern "C" fn pattern(receiver: Id, _sel: Sel) -> Id {
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    autoreleased_string(&state.pattern)
}

unsafe extern "C" fn regex_options(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: a live object.
    unsafe { regex_state(receiver) }.map_or(0, |s| s.options)
}

unsafe extern "C" fn number_of_capture_groups(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: a live object.
    unsafe { regex_state(receiver) }.map_or(0, |s| s.capture_groups)
}

unsafe extern "C" fn number_of_matches(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
) -> usize {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return 0;
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return 0;
    };
    let map = TextMap::new(&text);
    collect_matches(state, &map, match_options, range).len()
}

unsafe extern "C" fn matches_in_string(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
) -> Id {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return std::ptr::null_mut();
    };
    let map = TextMap::new(&text);
    let matches = collect_matches(state, &map, match_options, range);
    results_array(receiver, matches)
}

unsafe extern "C" fn first_match_in_string(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
) -> Id {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return std::ptr::null_mut();
    };
    let map = TextMap::new(&text);
    let mut matches = collect_matches(state, &map, match_options, range);
    if matches.is_empty() {
        return std::ptr::null_mut();
    }
    let result = make_result(matches.remove(0), receiver, RESULT_TYPE_REGULAR_EXPRESSION);
    // SAFETY: a fresh object follows the convenience-constructor rule.
    unsafe { corefoundation::api::CFAutorelease(result as CFTypeRef) as Id }
}

unsafe extern "C" fn range_of_first_match(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
) -> NSRange {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return NSRange {
            location: NOT_FOUND,
            length: 0,
        };
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return NSRange {
            location: NOT_FOUND,
            length: 0,
        };
    };
    let map = TextMap::new(&text);
    collect_matches(state, &map, match_options, range)
        .first()
        .map_or(
            NSRange {
                location: NOT_FOUND,
                length: 0,
            },
            |ranges| utf16_range_for_match(ranges),
        )
}

unsafe extern "C" fn string_by_replacing_matches(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
    template: Id,
) -> Id {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return std::ptr::null_mut();
    };
    let template = unsafe { text_of(template) }.unwrap_or_default();
    let map = TextMap::new(&text);
    let matches = collect_matches(state, &map, match_options, range);
    let total = map.utf16_len();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    for ranges in &matches {
        let full = utf16_range_for_match(ranges);
        if full.location == NOT_FOUND || full.location < cursor {
            continue;
        }
        out.push_str(map.slice_units(cursor, full.location));
        out.push_str(&expand_template(&template, &map, ranges));
        cursor = full.location.saturating_add(full.length).min(total);
    }
    out.push_str(map.slice_units(cursor, total));
    autoreleased_string(&out)
}

unsafe extern "C" fn replace_matches(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
    template: Id,
) -> usize {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return 0;
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return 0;
    };
    let template = unsafe { text_of(template) }.unwrap_or_default();
    let map = TextMap::new(&text);
    let matches = collect_matches(state, &map, match_options, range);
    let mut replaced = 0usize;
    // Right to left, so earlier ranges remain valid in the mutated string.
    for ranges in matches.iter().rev() {
        let full = utf16_range_for_match(ranges);
        if full.location == NOT_FOUND {
            continue;
        }
        let replacement = expand_template(&template, &map, ranges);
        let replacement = autoreleased_string(&replacement);
        // SAFETY: `-replaceCharactersInRange:withString:` is
        // `void (id, SEL, NSRange, id)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSRange, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                string,
                objc::sel::get("replaceCharactersInRange:withString:"),
                full,
                replacement,
            );
        }
        replaced += 1;
    }
    replaced
}

unsafe extern "C" fn replacement_string_for_result(
    receiver: Id,
    _sel: Sel,
    result: Id,
    string: Id,
    offset: isize,
    template: Id,
) -> Id {
    let _ = receiver;
    // SAFETY: a result or nil.
    let Some(state) = (unsafe { result_state(result) }) else {
        return std::ptr::null_mut();
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return std::ptr::null_mut();
    };
    let template = unsafe { text_of(template) }.unwrap_or_default();
    let map = TextMap::new(&text);
    let ranges: Vec<NSRange> = state
        .ranges
        .iter()
        .map(|range| {
            if range.location == NOT_FOUND {
                *range
            } else {
                let adjusted = range.location as isize + offset;
                let location = if adjusted < 0 || adjusted as usize > NOT_FOUND {
                    NOT_FOUND
                } else {
                    adjusted as usize
                };
                NSRange {
                    location,
                    length: range.length,
                }
            }
        })
        .collect();
    let expanded = expand_template(&template, &map, &ranges);
    autoreleased_string(&expanded)
}

unsafe extern "C" fn enumerate_matches(
    receiver: Id,
    _sel: Sel,
    string: Id,
    match_options: usize,
    range: NSRange,
    block: Id,
) {
    // SAFETY: a live object.
    let Some(state) = (unsafe { regex_state(receiver) }) else {
        return;
    };
    let Some(text) = (unsafe { text_of(string) }) else {
        return;
    };
    let Some(invoke) = (unsafe { objc::block::invoke(block) }) else {
        return;
    };
    // `void (^)(NSTextCheckingResult *, NSMatchingFlags, BOOL *stop)`.
    let call: unsafe extern "C" fn(Id, Id, usize, *mut u8) = unsafe { std::mem::transmute(invoke) };
    let map = TextMap::new(&text);
    let matches = collect_matches(state, &map, match_options, range);
    let mut stop: u8 = 0;
    for ranges in matches {
        let result = make_result(ranges, receiver, RESULT_TYPE_REGULAR_EXPRESSION);
        // SAFETY: the block's prototype is the one stated above.
        unsafe { call(block, result, 0, &mut stop) };
        // SAFETY: drop the creation reference; the caller saw the object.
        objc::arc::release(result);
        if stop != 0 {
            return;
        }
    }
    if match_options & matching::REPORT_COMPLETION != 0 {
        // SAFETY: as above; nil result and Completed flags.
        unsafe {
            call(
                block,
                std::ptr::null_mut(),
                matching_flags::COMPLETED,
                &mut stop,
            )
        };
    }
}

// NSTextCheckingResult

unsafe extern "C" fn text_checking_result_with_range(_class: Id, _sel: Sel, range: NSRange) -> Id {
    let result = make_result(vec![range], std::ptr::null_mut(), 0);
    // SAFETY: a fresh object follows the convenience-constructor rule.
    unsafe { corefoundation::api::CFAutorelease(result as CFTypeRef) as Id }
}

unsafe extern "C" fn regular_expression_checking_result(
    _class: Id,
    _sel: Sel,
    ranges: *const NSRange,
    count: usize,
    regex: Id,
) -> Id {
    let ranges = if ranges.is_null() || count == 0 {
        Vec::new()
    } else {
        // SAFETY: the caller supplies `count` NSRanges.
        unsafe { std::slice::from_raw_parts(ranges, count) }.to_vec()
    };
    let result = make_result(ranges, regex, RESULT_TYPE_REGULAR_EXPRESSION);
    // SAFETY: a fresh object follows the convenience-constructor rule.
    unsafe { corefoundation::api::CFAutorelease(result as CFTypeRef) as Id }
}

unsafe extern "C" fn result_range(receiver: Id, _sel: Sel) -> NSRange {
    let Some(state) = (unsafe { result_state(receiver) }) else {
        return NSRange {
            location: NOT_FOUND,
            length: 0,
        };
    };
    utf16_range_for_match(&state.ranges)
}

unsafe extern "C" fn result_type(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: a live object.
    unsafe { result_state(receiver) }.map_or(0, |r| r.result_type)
}

unsafe extern "C" fn number_of_ranges(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: a live object.
    unsafe { result_state(receiver) }.map_or(0, |r| r.ranges.len())
}

unsafe extern "C" fn range_at_index(receiver: Id, _sel: Sel, index: usize) -> NSRange {
    // SAFETY: a live object.
    let Some(state) = (unsafe { result_state(receiver) }) else {
        return NSRange {
            location: NOT_FOUND,
            length: 0,
        };
    };
    state.ranges.get(index).copied().unwrap_or(NSRange {
        location: NOT_FOUND,
        length: 0,
    })
}

unsafe extern "C" fn result_regular_expression(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a live object.
    unsafe { result_state(receiver) }.map_or(std::ptr::null_mut(), |r| r.regex)
}

unsafe extern "C" fn result_by_adjusting_ranges(receiver: Id, _sel: Sel, offset: isize) -> Id {
    // SAFETY: a live object.
    let Some(state) = (unsafe { result_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    let adjusted: Vec<NSRange> = state
        .ranges
        .iter()
        .map(|range| {
            if range.location == NOT_FOUND {
                *range
            } else {
                let location = range.location as isize + offset;
                NSRange {
                    location: if location < 0 || location as usize > NOT_FOUND {
                        NOT_FOUND
                    } else {
                        location as usize
                    },
                    length: range.length,
                }
            }
        })
        .collect();
    let result = make_result(adjusted, state.regex, state.result_type);
    // SAFETY: a fresh object follows the convenience-constructor rule.
    unsafe { corefoundation::api::CFAutorelease(result as CFTypeRef) as Id }
}

unsafe extern "C" fn result_null(_receiver: Id, _sel: Sel) -> Id {
    std::ptr::null_mut()
}

pub(crate) fn install() {
    let regex = regex_class();
    class_methods!(regex, {
        "regularExpressionWithPattern:options:error:" => regular_expression_with_pattern,
            c"@32@0:8@16Q24^@32";
        "escapedPatternForString:" => escaped_pattern_for_string, c"@24@0:8@16";
        "escapedTemplateForString:" => escaped_template_for_string, c"@24@0:8@16";
    });
    methods!(regex, {
        "initWithPattern:options:error:" => init_with_pattern, c"@32@0:8@16Q24^@32";
        "pattern" => pattern, c"@16@0:8";
        "options" => regex_options, c"Q16@0:8";
        "numberOfCaptureGroups" => number_of_capture_groups, c"Q16@0:8";
        "numberOfMatchesInString:options:range:" => number_of_matches,
            c"Q48@0:8@16Q24{_NSRange=QQ}32";
        "matchesInString:options:range:" => matches_in_string,
            c"@48@0:8@16Q24{_NSRange=QQ}32";
        "firstMatchInString:options:range:" => first_match_in_string,
            c"@48@0:8@16Q24{_NSRange=QQ}32";
        "rangeOfFirstMatchInString:options:range:" => range_of_first_match,
            c"{_NSRange=QQ}48@0:8@16Q24{_NSRange=QQ}32";
        "stringByReplacingMatchesInString:options:range:withTemplate:" =>
            string_by_replacing_matches, c"@56@0:8@16Q24{_NSRange=QQ}32@48";
        "replaceMatchesInString:options:range:withTemplate:" => replace_matches,
            c"Q56@0:8@16Q24{_NSRange=QQ}32@48";
        "replacementStringForResult:inString:offset:template:" =>
            replacement_string_for_result, c"@48@0:8@16@24q32@40";
        "enumerateMatchesInString:options:range:usingBlock:" => enumerate_matches,
            c"v48@0:8@16Q24{_NSRange=QQ}32@?40";
    });

    let result = result_class();
    class_methods!(result, {
        "textCheckingResultWithRange:" => text_checking_result_with_range,
            c"@32@0:8{_NSRange=QQ}16";
        "regularExpressionCheckingResultWithRanges:count:regularExpression:" =>
            regular_expression_checking_result, c"@40@0:8^{_NSRange=QQ}16Q24@32";
    });
    methods!(result, {
        "range" => result_range, c"{_NSRange=QQ}16@0:8";
        "resultType" => result_type, c"Q16@0:8";
        "numberOfRanges" => number_of_ranges, c"Q16@0:8";
        "rangeAtIndex:" => range_at_index, c"{_NSRange=QQ}24@0:8Q16";
        "rangeAt:" => range_at_index, c"{_NSRange=QQ}24@0:8Q16";
        "regularExpression" => result_regular_expression, c"@16@0:8";
        "resultByAdjustingRangesWithOffset:" => result_by_adjusting_ranges, c"@24@0:8q16";
        "URL" => result_null, c"@16@0:8";
        "replacementString" => result_null, c"@16@0:8";
        "alternativeStrings" => result_null, c"@16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sel(name: &str) -> Sel {
        objc::sel::get(name)
    }

    fn regex_with(pattern: &str, options: usize) -> Id {
        crate::bootstrap();
        let regex = crate::string::from_str(pattern);
        let class = regex_class();
        // SAFETY: `+regularExpressionWithPattern:options:error:`.
        let object = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, usize, *mut Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let mut error: Id = std::ptr::null_mut();
            let object = f(
                objc::class::ptr(class) as Id,
                sel("regularExpressionWithPattern:options:error:"),
                regex,
                options,
                &mut error,
            );
            assert!(error.is_null(), "unexpected compile error");
            assert!(!object.is_null());
            // The convenience constructor returns an autoreleased object.
            objc::arc::retain(object)
        };
        // SAFETY: our reference from `from_str` is no longer needed.
        objc::arc::release(regex);
        object
    }

    fn send_matches(regex: Id, string: &str) -> Id {
        let text = crate::string::from_str(string);
        // SAFETY: `-matchesInString:options:range:`.
        let array = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, usize, NSRange) -> Id =
                std::mem::transmute(objc::msg::entry());
            let length: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let total = length(text, sel("length"));
            f(
                regex,
                sel("matchesInString:options:range:"),
                text,
                0,
                NSRange {
                    location: 0,
                    length: total,
                },
            )
        };
        // SAFETY: `text` was created by `from_str` for this call.
        objc::arc::release(text);
        array
    }

    fn result_range(result: Id) -> NSRange {
        // SAFETY: `-range` returns NSRange.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> NSRange =
                std::mem::transmute(objc::msg::entry());
            f(result, sel("range"))
        }
    }

    #[test]
    fn matches_use_utf16_ranges_and_capture_groups() {
        let regex = regex_with(r"(\d+)-(\d+)", 0);
        let array = send_matches(regex, "a 12-345 b");
        // SAFETY: `NSArray` methods.
        unsafe {
            let count: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let at: unsafe extern "C" fn(Id, Sel, usize) -> Id =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(count(array, sel("count")), 1);
            let result = at(array, sel("objectAtIndex:"), 0);
            assert_eq!(
                result_range(result),
                NSRange {
                    location: 2,
                    length: 6
                }
            );
            let range_at: unsafe extern "C" fn(Id, Sel, usize) -> NSRange =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(
                range_at(result, sel("rangeAtIndex:"), 1),
                NSRange {
                    location: 2,
                    length: 2
                }
            );
            assert_eq!(
                range_at(result, sel("rangeAtIndex:"), 2),
                NSRange {
                    location: 5,
                    length: 3
                }
            );
        }
        // SAFETY: live objects.
        objc::arc::release(regex);
    }

    #[test]
    fn a_non_ascii_prefix_keeps_offsets_in_utf16_units() {
        // The emoji is one Unicode scalar but two UTF-16 units.
        let regex = regex_with("x+", 0);
        let array = send_matches(regex, "😀x");
        // SAFETY: `NSArray` methods.
        unsafe {
            let count: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let at: unsafe extern "C" fn(Id, Sel, usize) -> Id =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(count(array, sel("count")), 1);
            assert_eq!(
                result_range(at(array, sel("objectAtIndex:"), 0)),
                NSRange {
                    location: 2,
                    length: 1
                }
            );
        }
        // SAFETY: live objects.
        objc::arc::release(regex);
    }

    #[test]
    fn template_expansion_and_replacement_work() {
        let regex = regex_with(r"(\w+)=(\w+)", 0);
        let text = crate::string::from_str("a=1 b=2");
        let template = crate::string::from_str("$2:$1");
        // SAFETY: `-stringByReplacingMatchesInString:options:range:withTemplate:`.
        let replaced = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, usize, NSRange, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let length: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            f(
                regex,
                sel("stringByReplacingMatchesInString:options:range:withTemplate:"),
                text,
                0,
                NSRange {
                    location: 0,
                    length: length(text, sel("length")),
                },
                template,
            )
        };
        // SAFETY: an autoreleased string.
        assert_eq!(unsafe { crate::string::bytes(replaced) }, b"1:a 2:b");
        // SAFETY: live objects.
        objc::arc::release(text);
        objc::arc::release(template);
        objc::arc::release(regex);
    }

    #[test]
    fn an_invalid_pattern_sets_the_error_out_parameter() {
        crate::bootstrap();
        let pattern = crate::string::from_str("(");
        let class = regex_class();
        // SAFETY: `+regularExpressionWithPattern:options:error:`.
        let (object, error) = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, usize, *mut Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let mut error: Id = std::ptr::null_mut();
            let object = f(
                objc::class::ptr(class) as Id,
                sel("regularExpressionWithPattern:options:error:"),
                pattern,
                0,
                &mut error,
            );
            (object, error)
        };
        assert!(object.is_null());
        assert!(!error.is_null());
        // SAFETY: the pattern string is ours; the error is autoreleased.
        objc::arc::release(pattern);
    }
}
