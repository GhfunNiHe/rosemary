#![allow(non_snake_case)]

use std::ffi::c_void;

use corefoundation::base::{CFIndex, CFTypeRef};
use corefoundation::collections::Number;
use objc::class::Class;
use objc::object::Id;

/// The shape each formatter here shares: the object, and its settings.
#[repr(C)]
struct Body<T> {
    isa: *const Class,
    contents: *mut T,
}

/// Register a class whose instances are a [`Body<T>`], with a `-dealloc` that
/// gives the contents back.
fn register<T: 'static>(name: &'static std::ffi::CStr) -> &'static Class {
    let base = corefoundation::base::abstract_class(name, None);
    corefoundation::base::note_type_class(base);
    let concrete = corefoundation::base::register(
        // `__NSCF` + the name, which is how every toll-free class in this tree
        // spells the concrete half of the pair.
        leaked_concrete_name(name),
        Some(base),
        size_of::<Body<T>>(),
        false,
    );
    unsafe extern "C" fn dealloc<T>(receiver: Id, _sel: objc::sel::Sel) {
        // SAFETY: `-dealloc` is reached with the last reference gone, and the
        // receiver is a `Body<T>` whose `contents` came from `Box::into_raw`.
        unsafe {
            let body = receiver as *mut Body<T>;
            if !(*body).contents.is_null() {
                drop(Box::from_raw((*body).contents));
                (*body).contents = std::ptr::null_mut();
            }
            objc::arc::finalize(receiver);
        }
    }
    concrete.replace_method(
        objc::sel::get("dealloc"),
        dealloc::<T> as *const c_void,
        c"v16@0:8",
    );
    concrete
}

/// `NSFoo` -> `__NSCFFoo`, as a name that lives for the process.
///
/// Leaked because [`corefoundation::base::register`] takes a name it keeps: the
/// class table holds the pointer for as long as the class, which is forever.
fn leaked_concrete_name(name: &std::ffi::CStr) -> &'static std::ffi::CStr {
    let text = format!("__NSCF{}", name.to_string_lossy().trim_start_matches("NS"));
    Box::leak(
        std::ffi::CString::new(text)
            .expect("a class name with no NUL")
            .into_boxed_c_str(),
    )
}

/// Allocate an instance of `class` holding `contents`.
fn make<T>(class: &'static Class, contents: T) -> CFTypeRef {
    // SAFETY: `Body<T>` begins with `isa` and is the layout `class` was
    // registered with.
    let body: *mut Body<T> = unsafe { corefoundation::base::allocate(class) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a live instance whose second word is ours to fill in.
    unsafe { (*body).contents = Box::into_raw(Box::new(contents)) };
    body as CFTypeRef
}

/// The settings of `object`, if it is an instance of `class`.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn contents<'a, T>(object: CFTypeRef, class: &'static Class) -> Option<&'a mut T> {
    if !unsafe { corefoundation::base::is_kind_of(object, class) } {
        return None;
    }
    // SAFETY: an instance of `class`, whose layout is `Body<T>`.
    unsafe {
        let body = object as *mut Body<T>;
        (!(*body).contents.is_null()).then(|| &mut *(*body).contents)
    }
}

/// The settings of `object` copied out, if it is an instance of `class`.
///
/// The copy is what a reader works from, so no borrow of the object survives
/// into the Objective-C work that follows. A formatter's settings are read
/// while a guest `NSString` is asked for its bytes and while objects are made,
/// and either can call back into the formatter: a `&mut` held across that is
/// two live borrows of the same settings.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn settings_of<T: Clone>(object: CFTypeRef, class: &'static Class) -> Option<T> {
    if !unsafe { corefoundation::base::is_kind_of(object, class) } {
        return None;
    }
    // SAFETY: an instance of `class`, whose `contents` this object owns; the
    // read is copied out and the borrow ends with this expression.
    unsafe {
        let body = object as *const Body<T>;
        let contents = (*body).contents;
        (!contents.is_null()).then(|| (&*contents).clone())
    }
}

//
// Number formatting
//

/// `CFNumberFormatterStyle`. Apple's values, because a caller passes one in.
mod number_style {
    pub const NONE: i32 = 0;
    pub const DECIMAL: i32 = 1;
    pub const CURRENCY: i32 = 2;
    pub const PERCENT: i32 = 3;
    pub const SCIENTIFIC: i32 = 4;
    pub const CURRENCY_ISO_CODE: i32 = 8;
    pub const CURRENCY_PLURAL: i32 = 9;
    pub const CURRENCY_ACCOUNTING: i32 = 10;
}

/// Only these explicit locales have the separators and symbols modeled here.
unsafe fn supported_number_locale(locale: Id) -> bool {
    if locale.is_null() {
        return true;
    }
    let identifier: Id = unsafe { objc::msg_send!(locale, objc::sel::get("localeIdentifier"); Id) };
    matches!(
        unsafe { crate::string::bytes(identifier) }.as_slice(),
        b"en_US" | b"en_US_POSIX"
    )
}

#[derive(Clone, Default)]
struct NumberFormat {
    style: i32,
    /// What [`cf::CFNumberFormatterSetProperty`] was told to use, which a caller
    /// formatting a price in another currency than the locale's sets.
    currency_symbol: Option<String>,
    /// What the Objective-C setters changed from the style's defaults.
    settings: Settings,
}

/// `NSNumberFormatter`'s own properties, each `None` until set so the
/// style's default shows through.
#[derive(Clone, Default)]
struct Settings {
    maximum_fraction_digits: Option<usize>,
    minimum_fraction_digits: Option<usize>,
    uses_grouping_separator: Option<bool>,
    grouping_size: Option<usize>,
    decimal_separator: Option<String>,
    grouping_separator: Option<String>,
    generates_decimal_numbers: bool,
}

impl NumberFormat {
    fn is_currency(&self) -> bool {
        use number_style as s;
        matches!(
            self.style,
            s::CURRENCY | s::CURRENCY_ISO_CODE | s::CURRENCY_PLURAL | s::CURRENCY_ACCOUNTING
        )
    }

    /// `value`, as this formatter's style writes it.
    fn format(&self, value: f64, integral: bool) -> String {
        use number_style as s;
        match self.style {
            // Scientific is the one style whose shape is not "digits with
            // separators", so it is written straight out.
            s::SCIENTIFIC => format!("{value:E}"),
            s::PERCENT => format!("{}%", grouped(value * 100.0, Some(0))),
            _ if self.is_currency() => {
                let symbol = self.currency_symbol.as_deref().unwrap_or("$");
                let amount = grouped(value.abs(), Some(2));
                match value < 0.0 {
                    // Apple writes a negative price as `-$1.23`, and accounting
                    // style as `($1.23)`.
                    true if self.style == s::CURRENCY_ACCOUNTING => {
                        format!("({symbol}{amount})")
                    }
                    true => format!("-{symbol}{amount}"),
                    false => format!("{symbol}{amount}"),
                }
            }
            // `NoStyle` is the unadorned number - no grouping separator, which
            // is what makes it the style a caller uses to ask "what is the digit
            // zero in this locale".
            s::NONE => match integral {
                true => format!("{}", value as i64),
                false => trimmed(value),
            },
            // Decimal, and anything this tree does not distinguish from it.
            s::DECIMAL => match integral {
                true => grouped(value, Some(0)),
                false => grouped(value, None),
            },
            _ => match integral {
                true => grouped(value, Some(0)),
                false => grouped(value, None),
            },
        }
    }
}

impl NumberFormat {
    /// The decimal separator this formatter writes.
    fn decimal_separator(&self) -> &str {
        self.settings.decimal_separator.as_deref().unwrap_or(".")
    }

    fn grouping_separator(&self) -> &str {
        match self.settings.grouping_separator.as_deref() {
            Some(separator) => separator,
            // A locale whose decimal separator is the comma groups with the
            // full stop; the other way round would make the two indistinct.
            None if self.decimal_separator().starts_with(',') => ".",
            None => ",",
        }
    }

    fn grouping_size(&self) -> usize {
        self.settings.grouping_size.unwrap_or(3)
    }

    /// Whether this formatter writes - and reads back - the grouping separator:
    /// the setting when a caller made one, otherwise the shape the style's own
    /// output has, which is the default the setter leaves in place.
    fn uses_grouping_separator(&self) -> bool {
        use number_style as s;
        self.settings.uses_grouping_separator.unwrap_or(matches!(
            self.style,
            s::DECIMAL
                | s::PERCENT
                | s::CURRENCY
                | s::CURRENCY_ISO_CODE
                | s::CURRENCY_PLURAL
                | s::CURRENCY_ACCOUNTING
        ))
    }

    fn maximum_fraction_digits(&self) -> usize {
        let default = match self.style {
            number_style::DECIMAL => 3,
            _ => 0,
        };
        self.settings.maximum_fraction_digits.unwrap_or(default)
    }

    fn minimum_fraction_digits(&self) -> usize {
        self.settings.minimum_fraction_digits.unwrap_or(0)
    }

    /// Whether the Objective-C settings shape the digits, which they do for
    /// the plain and decimal styles; the others keep [`NumberFormat::format`].
    fn digit_style(&self) -> bool {
        matches!(self.style, number_style::NONE | number_style::DECIMAL)
    }

    /// `value` as the CF entry points write it, which honour the same digit
    /// settings as `-stringFromNumber:`.
    fn format_value(&self, value: f64, integral: bool) -> String {
        match self.digit_style() {
            true => self.format_decimal(&crate::decimal::Decimal::from_f64(value)),
            false => self.format(value, integral),
        }
    }

    /// `-stringFromNumber:` for the plain and decimal styles: `value` rounded
    /// half-even to the maximum fraction digits, padded to the minimum, and
    /// grouped when grouping is on - the defaults being the style's, as
    /// `NSNumberFormatter` documents them.
    fn format_decimal(&self, value: &crate::decimal::Decimal) -> String {
        use crate::decimal::Rounding;
        if value.is_nan() {
            return "NaN".to_string();
        }
        let maximum = self.maximum_fraction_digits();
        let minimum = self.minimum_fraction_digits().min(maximum);
        let grouping = self.uses_grouping_separator();
        let size = self.grouping_size();
        let scale = i16::try_from(maximum).unwrap_or(i16::MAX - 1);
        let text = value.round(scale, Rounding::Bankers).to_string_with(".");
        let (sign, digits) = match text.strip_prefix('-') {
            Some(rest) => ("-", rest),
            None => ("", text.as_str()),
        };
        let (whole, fraction) = digits.split_once('.').unwrap_or((digits, ""));
        let mut fraction = fraction.to_string();
        while fraction.len() < minimum {
            fraction.push('0');
        }
        let mut out = String::from(sign);
        for (seen, ch) in whole.chars().enumerate() {
            if grouping && size > 0 && seen > 0 && (whole.len() - seen) % size == 0 {
                out.push_str(self.grouping_separator());
            }
            out.push(ch);
        }
        if !fraction.is_empty() {
            out.push_str(self.decimal_separator());
            out.push_str(&fraction);
        }
        out
    }

    /// Parse a numeric prefix using this formatter's style and separators.
    ///
    /// Returns the value and how many UTF-16 code units it consumed. Trailing
    /// text that is not part of the number is left unconsumed, which is what
    /// `CFNumberFormatterCreateNumberFromString` reports through `rangep`.
    /// With `integers_only`, the parse stops before the decimal separator and
    /// does not read a fractional part or exponent.
    fn parse_number(&self, text: &str, integers_only: bool) -> Option<(Number, usize)> {
        self.parse_as(text, ParseTarget::number(integers_only))
    }

    fn parse_as(&self, text: &str, target: ParseTarget) -> Option<(Number, usize)> {
        let integers_only = matches!(target, ParseTarget::IntegerPrefix);
        let chars: Vec<char> = text.chars().collect();
        let mut offsets = Vec::with_capacity(chars.len() + 1);
        let mut unit_count = 0usize;
        offsets.push(0);
        for ch in &chars {
            unit_count += ch.len_utf16();
            offsets.push(unit_count);
        }
        let starts_with = |at: usize, needle: &[char]| {
            !needle.is_empty() && chars.get(at..).is_some_and(|rest| rest.starts_with(needle))
        };
        let decimal: Vec<char> = self.decimal_separator().chars().collect();
        let grouping: Vec<char> = self.grouping_separator().chars().collect();
        // A formatter that does not use the grouping separator does not accept
        // one either: with the setting off, `1,234` is one followed by text the
        // caller asked not to read, not twelve hundred and thirty-four.
        let grouping_separate =
            self.uses_grouping_separator() && !grouping.is_empty() && grouping != decimal;
        let symbol: Vec<char> = match self.is_currency() {
            true => self
                .currency_symbol
                .as_deref()
                .unwrap_or("$")
                .chars()
                .collect(),
            false => Vec::new(),
        };

        let mut i = 0;
        while chars.get(i).is_some_and(|ch| ch.is_whitespace()) {
            i += 1;
        }
        let mut negative = false;
        let accounting = self.style == number_style::CURRENCY_ACCOUNTING;
        let mut open_paren = false;
        if accounting && chars.get(i) == Some(&'(') {
            open_paren = true;
            negative = true;
            i += 1;
        }
        let mut sign_seen = false;
        match chars.get(i) {
            Some('-') => {
                negative = !negative;
                sign_seen = true;
                i += 1;
            }
            Some('+') => {
                sign_seen = true;
                i += 1;
            }
            _ => {}
        }
        if starts_with(i, &symbol) {
            i += symbol.len();
        }
        if !sign_seen {
            match chars.get(i) {
                Some('-') => {
                    negative = !negative;
                    i += 1;
                }
                Some('+') => {
                    i += 1;
                }
                _ => {}
            }
        }
        while chars.get(i).is_some_and(|ch| ch.is_whitespace()) {
            i += 1;
        }

        let mut integer = String::new();
        let mut integer_digits = false;
        loop {
            match chars.get(i) {
                Some(ch) if ch.is_ascii_digit() => {
                    integer.push(*ch);
                    integer_digits = true;
                    i += 1;
                }
                _ if grouping_separate && starts_with(i, &grouping) => {
                    let after = i + grouping.len();
                    let next_is_digit = chars.get(after).is_some_and(|ch| ch.is_ascii_digit());
                    if integer_digits && next_is_digit {
                        i = after;
                    } else {
                        break;
                    }
                }
                _ => break,
            }
        }

        let mut fraction = String::new();
        let mut fraction_digits = false;
        if !integers_only && starts_with(i, &decimal) {
            let after = i + decimal.len();
            if chars.get(after).is_some_and(|ch| ch.is_ascii_digit()) {
                fraction_digits = true;
                i = after;
                while let Some(ch) = chars.get(i).filter(|ch| ch.is_ascii_digit()) {
                    fraction.push(*ch);
                    i += 1;
                }
            }
        }

        let mut exponent = String::new();
        if !integers_only && matches!(chars.get(i).copied(), Some('e' | 'E')) {
            let mut j = i + 1;
            let mut exp_sign = None;
            if matches!(chars.get(j).copied(), Some('+' | '-')) {
                exp_sign = Some(chars[j]);
                j += 1;
            }
            let digit_start = j;
            while chars.get(j).is_some_and(|ch| ch.is_ascii_digit()) {
                j += 1;
            }
            if j > digit_start {
                exponent.push('e');
                if let Some(sign) = exp_sign {
                    exponent.push(sign);
                }
                for ch in &chars[digit_start..j] {
                    exponent.push(*ch);
                }
                i = j;
            }
        }

        let is_percent = self.style == number_style::PERCENT;
        if is_percent && chars.get(i) == Some(&'%') {
            i += 1;
        }
        if open_paren {
            if chars.get(i) != Some(&')') {
                return None;
            }
            i += 1;
        }
        if !integer_digits && !fraction_digits {
            return None;
        }

        if !matches!(target, ParseTarget::Number) {
            let value = exact_integer(integer, &fraction, &exponent, negative, is_percent)?;
            return Some((Number::Integer(value), offsets[i]));
        }

        let mut literal = String::new();
        if negative {
            literal.push('-');
        }
        match integer_digits {
            true => literal.push_str(&integer),
            false => literal.push('0'),
        }
        if fraction_digits {
            literal.push('.');
            literal.push_str(&fraction);
        }
        literal.push_str(&exponent);

        let as_float: f64 = literal.parse().ok()?;
        if !as_float.is_finite() {
            return None;
        }
        let value = if is_percent {
            Number::Float(as_float / 100.0)
        } else if fraction_digits || !exponent.is_empty() {
            Number::Float(as_float)
        } else {
            literal
                .parse()
                .map(Number::Integer)
                .unwrap_or(Number::Float(as_float))
        };
        Some((value, offsets[i]))
    }
}

#[derive(Clone, Copy)]
enum ParseTarget {
    Number,
    IntegerPrefix,
    ExactInteger,
}

impl ParseTarget {
    fn number(integers_only: bool) -> Self {
        if integers_only {
            Self::IntegerPrefix
        } else {
            Self::Number
        }
    }
}

// Remove only actual trailing zeroes before checking the signed magnitude.
fn exact_integer(
    mut digits: String,
    fraction: &str,
    exponent: &str,
    negative: bool,
    percent: bool,
) -> Option<i64> {
    const PERCENT_PLACES: isize = 2;
    digits.push_str(fraction);
    let significant = digits.trim_start_matches('0');
    if significant.is_empty() {
        return Some(0);
    }
    let power = match exponent.strip_prefix('e') {
        Some(exp) => exp.parse::<isize>().ok()?,
        None => 0,
    };
    let scale = power
        .checked_sub(fraction.len() as isize)?
        .checked_sub(if percent { PERCENT_PLACES } else { 0 })?;
    let (whole, zeros) = if scale < 0 {
        let cut = significant.len().checked_sub(scale.unsigned_abs())?;
        let (whole, remainder) = significant.split_at(cut);
        if !remainder.bytes().all(|byte| byte == b'0') {
            return None;
        }
        (whole, 0)
    } else {
        (significant, u32::try_from(scale).ok()?)
    };
    let magnitude = whole
        .parse::<i128>()
        .ok()?
        .checked_mul(10i128.checked_pow(zeros)?)?;
    i64::try_from(if negative { -magnitude } else { magnitude }).ok()
}

/// `value` with `,` every three integer digits, to `fraction` decimal places -
/// or to as many as it takes when `fraction` is `None`.
fn grouped(value: f64, fraction: Option<usize>) -> String {
    let plain = match fraction {
        Some(places) => format!("{:.*}", places, value),
        None => trimmed(value),
    };
    let (sign, digits) = match plain.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", plain.as_str()),
    };
    let (whole, rest) = match digits.split_once('.') {
        Some((whole, rest)) => (whole, Some(rest)),
        None => (digits, None),
    };
    let mut out = String::with_capacity(plain.len() + whole.len() / 3 + 1);
    out.push_str(sign);
    for (seen, ch) in whole.chars().enumerate() {
        if seen > 0 && (whole.len() - seen) % 3 == 0 {
            out.push(',');
        }
        out.push(ch);
    }
    if let Some(rest) = rest {
        out.push('.');
        out.push_str(rest);
    }
    out
}

/// A float with no trailing zeroes and no exponent, which is how a formatter
/// with no fraction-digit setting writes one.
fn trimmed(value: f64) -> String {
    let text = format!("{value}");
    match text.contains('e') || text.contains('E') {
        // Rust's shortest form goes exponential for very large and very small
        // magnitudes; a number formatter does not.
        true => format!("{value:.6}")
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_string(),
        false => text,
    }
}

//
// Date formatting
//

/// `CFDateFormatterStyle`. Apple's values.
mod date_style {
    pub const NONE: i32 = 0;
    pub const SHORT: i32 = 1;
    pub const MEDIUM: i32 = 2;
    pub const LONG: i32 = 3;
    pub const FULL: i32 = 4;
}

struct DateFormat {
    date: i32,
    time: i32,
    /// `-setDateFormat:`, which wins over the two styles once set.
    pattern: Option<String>,
    /// Retained, or null for this machine's zone.
    timezone: CFTypeRef,
    /// `-setCalendar:`, retained, or null. Only Gregorian calendars are made,
    /// so it changes no field.
    calendar: CFTypeRef,
}

impl Drop for DateFormat {
    fn drop(&mut self) {
        objc::arc::release(self.timezone as Id);
        objc::arc::release(self.calendar as Id);
    }
}

/// The English month names, long then abbreviated.
pub(crate) const MONTHS: [(&str, &str); 12] = [
    ("January", "Jan"),
    ("February", "Feb"),
    ("March", "Mar"),
    ("April", "Apr"),
    ("May", "May"),
    ("June", "Jun"),
    ("July", "Jul"),
    ("August", "Aug"),
    ("September", "Sep"),
    ("October", "Oct"),
    ("November", "Nov"),
    ("December", "Dec"),
];

/// The English weekday names, long then abbreviated, **from Sunday**.
///
/// Sunday first because that is the order a `CFDateFormatter` weekday array is
/// in, and a caller indexes it with a weekday number where Sunday is 1.
pub(crate) const WEEKDAYS: [(&str, &str); 7] = [
    ("Sunday", "Sun"),
    ("Monday", "Mon"),
    ("Tuesday", "Tue"),
    ("Wednesday", "Wed"),
    ("Thursday", "Thu"),
    ("Friday", "Fri"),
    ("Saturday", "Sat"),
];

impl DateFormat {
    fn styled(date: i32, time: i32) -> DateFormat {
        DateFormat {
            date,
            time,
            pattern: None,
            timezone: std::ptr::null(),
            calendar: std::ptr::null(),
        }
    }

    /// The Unicode `LDML` pattern this pair of styles means, which is what
    /// `CFDateFormatterGetFormat` answers with.
    fn pattern(&self) -> String {
        let date = match self.date {
            date_style::SHORT => "M/d/yy",
            date_style::MEDIUM => "MMM d, y",
            date_style::LONG => "MMMM d, y",
            date_style::FULL => "EEEE, MMMM d, y",
            date_style::NONE => "",
            // A style this tree does not know is treated as none, for the reason
            // the module note gives: a caller gets no date part rather than one
            // written in a shape that was guessed at.
            _ => "",
        };
        let time = match self.time {
            date_style::SHORT => "h:mm a",
            date_style::MEDIUM => "h:mm:ss a",
            date_style::LONG => "h:mm:ss a z",
            date_style::FULL => "h:mm:ss a zzzz",
            // As above: no time part.
            _ => "",
        };
        match (date.is_empty(), time.is_empty()) {
            (false, false) => format!("{date}, {time}"),
            (false, true) => date.to_string(),
            (true, false) => time.to_string(),
            (true, true) => String::new(),
        }
    }

    /// `when`, a Unix timestamp, written out in this pair of styles.
    fn format(&self, when: f64) -> String {
        let tm = civil(when);
        let (month_long, month_short) = MONTHS[(tm.tm_mon as usize).min(11)];
        let (day_long, _) = WEEKDAYS[(tm.tm_wday as usize).min(6)];
        let year = i64::from(tm.tm_year) + 1900;
        let date = match self.date {
            date_style::SHORT => format!("{}/{}/{:02}", tm.tm_mon + 1, tm.tm_mday, year % 100),
            date_style::MEDIUM => format!("{month_short} {}, {year}", tm.tm_mday),
            date_style::LONG => format!("{month_long} {}, {year}", tm.tm_mday),
            date_style::FULL => format!("{day_long}, {month_long} {}, {year}", tm.tm_mday),
            date_style::NONE => String::new(),
            // As in `pattern`: an unknown style is none.
            _ => String::new(),
        };
        // Twelve-hour, because every English style is: midnight is `12 AM` and
        // noon is `12 PM`, not `0` and `12`.
        let hour = match tm.tm_hour % 12 {
            0 => 12,
            other => other,
        };
        let half = match tm.tm_hour < 12 {
            true => "AM",
            false => "PM",
        };
        let time = match self.time {
            date_style::SHORT => format!("{hour}:{:02} {half}", tm.tm_min),
            date_style::MEDIUM | date_style::LONG | date_style::FULL => {
                format!("{hour}:{:02}:{:02} {half}", tm.tm_min, tm.tm_sec)
            }
            // As above: no time part.
            _ => String::new(),
        };
        match (date.is_empty(), time.is_empty()) {
            (false, false) => format!("{date} at {time}"),
            (false, true) => date,
            (true, false) => time,
            (true, true) => String::new(),
        }
    }
}

/// A Unix timestamp as local civil time.
///
/// `localtime_r` rather than arithmetic here, because it is the call that knows
/// this host's time zone and its daylight-saving rules - the same answer the
/// guest's own `localtime` would give it.
fn civil(when: f64) -> libc::tm {
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let seconds = when as _;
    // SAFETY: a live `time_t` and a live `tm` for the call to fill in.
    unsafe { libc::localtime_r(&seconds, &mut tm) };
    tm
}

/// `when`, a Unix timestamp, written out in an LDML pattern such as
/// `yyyy-MM-dd_HH:mm:ss.SSS`, with `offset` seconds east of UTC.
///
/// The fields are the English ones, as for the styles. A pattern letter this
/// does not know is named and written as itself rather than guessed at.
fn render_pattern(pattern: &str, when: f64, offset: i64) -> String {
    let whole = when.floor();
    let seconds = whole as i64 + offset;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    let time = seconds as libc::time_t;
    // SAFETY: a live `time_t` and a live `tm` for the call to fill in.
    unsafe { libc::gmtime_r(&time, &mut tm) };
    let fraction = when - whole;
    let year = tm.tm_year + 1900;
    let hour12 = match tm.tm_hour % 12 {
        0 => 12,
        other => other,
    };

    let chars: Vec<char> = pattern.chars().collect();
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        let c = chars[at];
        if c == '\'' {
            // `''` is a quote; otherwise everything up to the next quote is literal.
            if chars.get(at + 1) == Some(&'\'') {
                out.push('\'');
                at += 2;
                continue;
            }
            at += 1;
            while at < chars.len() {
                if chars[at] == '\'' {
                    if chars.get(at + 1) == Some(&'\'') {
                        out.push('\'');
                        at += 2;
                        continue;
                    }
                    break;
                }
                out.push(chars[at]);
                at += 1;
            }
            at += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            out.push(c);
            at += 1;
            continue;
        }
        let run = chars[at..].iter().take_while(|next| **next == c).count();
        at += run;
        let number = |value: i64| format!("{value:0run$}");
        let text = match c {
            'G' => "AD".to_string(),
            'y' | 'u' => match run {
                2 => format!("{:02}", year.rem_euclid(100)),
                _ => number(year.into()),
            },
            'M' | 'L' => {
                let (long, short) = MONTHS[(tm.tm_mon as usize).min(11)];
                match run {
                    1 | 2 => number((tm.tm_mon + 1).into()),
                    3 => short.to_string(),
                    _ => long.to_string(),
                }
            }
            'd' => number(tm.tm_mday.into()),
            'D' => number((tm.tm_yday + 1).into()),
            'E' => {
                let (long, short) = WEEKDAYS[(tm.tm_wday as usize).min(6)];
                match run {
                    4 => long.to_string(),
                    _ => short.to_string(),
                }
            }
            'a' => match tm.tm_hour < 12 {
                true => "AM".to_string(),
                false => "PM".to_string(),
            },
            'H' => number(tm.tm_hour.into()),
            'k' => number(match tm.tm_hour {
                0 => 24,
                other => other.into(),
            }),
            'h' => number(hour12.into()),
            'K' => number((tm.tm_hour % 12).into()),
            'm' => number(tm.tm_min.into()),
            's' => number(tm.tm_sec.into()),
            // Fractional seconds: truncated to the digits asked for, as ICU does.
            'S' => {
                let digits = run.min(9) as u32;
                let scaled = (fraction * 10f64.powi(digits as i32)).floor() as i64;
                let mut text = format!("{scaled:0width$}", width = digits as usize);
                text.extend(std::iter::repeat_n('0', run - digits as usize));
                text
            }
            'Z' | 'x' | 'X' => {
                let sign = if offset < 0 { '-' } else { '+' };
                let (hours, minutes) = (offset.abs() / 3600, offset.abs() % 3600 / 60);
                match (c, run) {
                    ('X', _) if offset == 0 => "Z".to_string(),
                    ('Z', 4) => format!("GMT{sign}{hours:02}:{minutes:02}"),
                    ('Z', 5) | (_, 3) | (_, 5) => format!("{sign}{hours:02}:{minutes:02}"),
                    _ => format!("{sign}{hours:02}{minutes:02}"),
                }
            }
            _ => {
                eprintln!(
                    "rosemary: foundation: NSDateFormatter does not know the pattern letter \
                     {c:?} in {pattern:?}; writing it as itself"
                );
                std::iter::repeat_n(c, run).collect()
            }
        };
        out.push_str(&text);
    }
    out
}

/// Days since 1970-01-01 of a proleptic Gregorian date.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = of_era * 365 + of_era / 4 - of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}

/// The proleptic Gregorian `(year, month, day)` of a day since 1970-01-01.
fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let days = days + 719_468;
    let era = days.div_euclid(146_097);
    let of_era = days - era * 146_097;
    let year_of_era = (of_era - of_era / 1460 + of_era / 36524 - of_era / 146_096) / 365;
    let day_of_year = of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted + 2) / 5 + 1;
    let month = if shifted < 10 {
        shifted + 3
    } else {
        shifted - 9
    };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    (year, month, day)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    days_from_civil(year + month / 12, month % 12 + 1, 1) - days_from_civil(year, month, 1)
}

/// The fields a pattern read out of a string.
#[derive(Default)]
struct Parsed {
    year: Option<i64>,
    month: Option<i64>,
    day: Option<i64>,
    hour: i64,
    minute: i64,
    second: i64,
    fraction: f64,
    /// `Some(true)` for PM, from an `a` field.
    pm: Option<bool>,
    twelve_hour: bool,
    /// Seconds east of UTC, from a zone field.
    offset: Option<i64>,
}

/// `text` read through an LDML pattern, or `None` when it does not match it
/// exactly - which is when `-dateFromString:` answers nil.
///
/// Numeric fields, month names, the day period and numeric zone offsets are
/// read. A pattern letter outside those is named and the parse refused, rather
/// than the field skipped and a different date answered.
fn parse_pattern(pattern: &str, text: &str) -> Option<Parsed> {
    parse_pattern_prefix(pattern, text)
        .filter(|(_, read)| *read == text.chars().count())
        .map(|(parsed, _)| parsed)
}

/// [`parse_pattern`] over as much of the start of `text` as the pattern
/// reads, and how many characters that was.
fn parse_pattern_prefix(pattern: &str, text: &str) -> Option<(Parsed, usize)> {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();
    let mut parsed = Parsed::default();
    let (mut at, mut read) = (0, 0);
    let digits = |read: &mut usize, most: usize| -> Option<i64> {
        let start = *read;
        while *read < text.len() && *read - start < most && text[*read].is_ascii_digit() {
            *read += 1;
        }
        (*read > start).then(|| text[start..*read].iter().collect::<String>().parse().ok())?
    };
    while at < pattern.len() {
        let c = pattern[at];
        if c == '\'' {
            // `''` is a quote; otherwise everything up to the next quote is literal.
            at += 1;
            if pattern.get(at) == Some(&'\'') {
                (text.get(read) == Some(&'\'')).then_some(())?;
                read += 1;
                at += 1;
                continue;
            }
            while at < pattern.len() && pattern[at] != '\'' {
                (text.get(read) == Some(&pattern[at])).then_some(())?;
                read += 1;
                at += 1;
            }
            at += 1;
            continue;
        }
        if !c.is_ascii_alphabetic() {
            (text.get(read) == Some(&c)).then_some(())?;
            read += 1;
            at += 1;
            continue;
        }
        let run = pattern[at..].iter().take_while(|next| **next == c).count();
        at += run;
        // A field run against the next one has no separator to stop at, so it
        // takes its own width; otherwise it takes every digit there is.
        let abutting = pattern
            .get(at)
            .is_some_and(|next| next.is_ascii_alphabetic());
        let width = |natural: usize| match abutting {
            true => run.max(natural),
            false => usize::MAX,
        };
        match c {
            'y' | 'u' => {
                let year = digits(&mut read, width(4))?;
                parsed.year = Some(match run {
                    2 => 2000 + year,
                    _ => year,
                });
            }
            'M' | 'L' if run <= 2 => parsed.month = Some(digits(&mut read, width(2))?),
            'M' | 'L' => {
                let rest: String = text[read..].iter().collect();
                let (index, length) =
                    MONTHS.iter().enumerate().find_map(|(i, (long, short))| {
                        let name = if run == 3 { short } else { long };
                        rest.starts_with(name).then_some((i, name.chars().count()))
                    })?;
                parsed.month = Some(index as i64 + 1);
                read += length;
            }
            'd' => parsed.day = Some(digits(&mut read, width(2))?),
            'H' => parsed.hour = digits(&mut read, width(2))?,
            'h' => {
                parsed.hour = digits(&mut read, width(2))? % 12;
                parsed.twelve_hour = true;
            }
            'm' => parsed.minute = digits(&mut read, width(2))?,
            's' => parsed.second = digits(&mut read, width(2))?,
            'S' => {
                let start = read;
                let value = digits(&mut read, width(run))?;
                parsed.fraction = value as f64 / 10f64.powi((read - start) as i32);
            }
            'a' => {
                let rest: String = text[read..].iter().take(2).collect();
                parsed.pm = Some(match rest.as_str() {
                    "AM" => false,
                    "PM" => true,
                    _ => return None,
                });
                read += 2;
            }
            'Z' | 'x' | 'X' => {
                // `X` and five `Z`s write a zero offset as `Z`.
                if (c == 'X' || (c == 'Z' && run == 5)) && text.get(read) == Some(&'Z') {
                    parsed.offset = Some(0);
                    read += 1;
                    continue;
                }
                let sign = match text.get(read) {
                    Some('+') => 1,
                    Some('-') => -1,
                    _ => return None,
                };
                read += 1;
                let hours = digits(&mut read, 2)?;
                if text.get(read) == Some(&':') {
                    read += 1;
                }
                let minutes = match text.get(read).is_some_and(char::is_ascii_digit) {
                    true => digits(&mut read, 2)?,
                    false => 0,
                };
                parsed.offset = Some(sign * (hours * 3600 + minutes * 60));
            }
            other => {
                eprintln!(
                    "rosemary: foundation: -dateFromString: cannot read the pattern letter \
                     {other:?}, so the date is not parsed"
                );
                return None;
            }
        }
    }
    Some((parsed, read))
}

/// The Unix timestamp `parsed` names, its wall-clock fields read in
/// `timezone` unless it carried an offset of its own.
///
/// # Safety
///
/// `timezone` is null or a time zone.
unsafe fn compose(parsed: &Parsed, timezone: CFTypeRef) -> Option<f64> {
    let year = parsed.year.unwrap_or(1970);
    let month = parsed.month.unwrap_or(1);
    let day = parsed.day.unwrap_or(1);
    let hour = match parsed.pm == Some(true) && parsed.hour < 12 {
        true => parsed.hour + 12,
        false => parsed.hour,
    };
    let valid = (1..=12).contains(&month)
        && (1..=days_in_month(year, month)).contains(&day)
        && (0..24).contains(&hour)
        && (0..60).contains(&parsed.minute)
        && (0..60).contains(&parsed.second);
    if !valid {
        return None;
    }
    let wall = (days_from_civil(year, month, day) * 86_400
        + hour * 3600
        + parsed.minute * 60
        + parsed.second) as f64
        + parsed.fraction;
    let offset = match parsed.offset {
        Some(offset) => offset,
        // The zone's offset where that wall time falls, asked twice so a wall
        // time across a change from the first guess still lands right.
        // SAFETY: the caller's guarantee.
        None => unsafe {
            let first = offset_at(timezone, wall);
            offset_at(timezone, wall - first as f64)
        },
    };
    Some(wall - offset as f64)
}

/// Seconds east of UTC at `when` in `timezone`, null being this machine's zone.
///
/// # Safety
///
/// `timezone` is null or a time zone.
unsafe fn offset_at(timezone: CFTypeRef, when: f64) -> i64 {
    if timezone.is_null() {
        return civil(when).tm_gmtoff as i64;
    }
    // SAFETY: a time zone; the conversion is to CoreFoundation's epoch.
    unsafe { corefoundation::calendar::offset_seconds(timezone, when - 978_307_200.0) }.unwrap_or(0)
}

mod objc_api {
    use objc::object::Id;
    use objc::sel::Sel;

    use super::{CFTypeRef, DateFormat, contents, date_class, make};
    use crate::geometry::NSRange;

    /// `NSFormattingError`, in `NSCocoaErrorDomain`.
    const FORMATTING_ERROR: i64 = 2048;

    /// # Safety
    ///
    /// `object` is null or an object this runtime allocated.
    unsafe fn format<'a>(object: Id) -> Option<&'a mut DateFormat> {
        unsafe { contents::<DateFormat>(object as CFTypeRef, date_class()) }
    }

    fn autoreleased(text: &str) -> Id {
        let string = crate::string::from_str(text);
        // SAFETY: a fresh string.
        unsafe { corefoundation::api::CFAutorelease(string as CFTypeRef) as Id }
    }

    /// `-init` on the placeholder `+alloc` made from the abstract class, which
    /// has no room for settings: the concrete formatter replaces it, as the
    /// collection clusters do.
    unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an object this runtime allocated.
        if unsafe { format(receiver) }.is_some() {
            return receiver;
        }
        objc::arc::release(receiver);
        make(date_class(), DateFormat::styled(0, 0)) as Id
    }

    unsafe extern "C" fn set_date_format(receiver: Id, _sel: Sel, pattern: Id) {
        // SAFETY: a formatter, and a string or nil.
        if let Some(format) = unsafe { format(receiver) } {
            format.pattern = (!pattern.is_null()).then(|| {
                String::from_utf8_lossy(&unsafe { crate::string::bytes(pattern) }).into_owned()
            });
        }
    }

    unsafe extern "C" fn date_format(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a formatter.
        match unsafe { format(receiver) } {
            Some(format) => {
                autoreleased(&format.pattern.clone().unwrap_or_else(|| format.pattern()))
            }
            None => std::ptr::null_mut(),
        }
    }

    unsafe extern "C" fn set_time_zone(receiver: Id, _sel: Sel, timezone: Id) {
        // SAFETY: a formatter.
        if let Some(format) = unsafe { format(receiver) } {
            let old = std::mem::replace(
                &mut format.timezone,
                objc::arc::retain(timezone) as CFTypeRef,
            );
            objc::arc::release(old as Id);
        }
    }

    unsafe extern "C" fn time_zone(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a formatter.
        unsafe { format(receiver) }.map_or(std::ptr::null_mut(), |format| format.timezone as Id)
    }

    unsafe extern "C" fn set_date_style(receiver: Id, _sel: Sel, style: usize) {
        // SAFETY: a formatter.
        if let Some(format) = unsafe { format(receiver) } {
            format.date = style as i32;
        }
    }

    unsafe extern "C" fn date_style(receiver: Id, _sel: Sel) -> usize {
        // SAFETY: a formatter.
        unsafe { format(receiver) }.map_or(0, |format| format.date as usize)
    }

    unsafe extern "C" fn set_time_style(receiver: Id, _sel: Sel, style: usize) {
        // SAFETY: a formatter.
        if let Some(format) = unsafe { format(receiver) } {
            format.time = style as i32;
        }
    }

    unsafe extern "C" fn time_style(receiver: Id, _sel: Sel) -> usize {
        // SAFETY: a formatter.
        unsafe { format(receiver) }.map_or(0, |format| format.time as usize)
    }

    /// `-setLocale:`. Every field here is written the English way already; see
    /// the module note.
    unsafe extern "C" fn set_locale(_receiver: Id, _sel: Sel, _locale: Id) {}

    unsafe extern "C" fn set_calendar(receiver: Id, _sel: Sel, calendar: Id) {
        // SAFETY: a formatter.
        if let Some(format) = unsafe { format(receiver) } {
            let old = std::mem::replace(
                &mut format.calendar,
                objc::arc::retain(calendar) as CFTypeRef,
            );
            objc::arc::release(old as Id);
        }
    }

    unsafe extern "C" fn calendar(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a formatter.
        unsafe { format(receiver) }.map_or(std::ptr::null_mut(), |format| format.calendar as Id)
    }

    /// `-dateFromString:`, read through the format the formatter was given.
    ///
    /// FIXME (ACCURACY): a formatter with only date and time styles parses
    /// nothing, where Apple reads the styled form back.
    unsafe extern "C" fn date_from_string(receiver: Id, _sel: Sel, string: Id) -> Id {
        // SAFETY: a formatter, and a string or nil.
        let (Some(format), false) = (unsafe { format(receiver) }, string.is_null()) else {
            return std::ptr::null_mut();
        };
        let Some(pattern) = &format.pattern else {
            return std::ptr::null_mut();
        };
        let text = String::from_utf8_lossy(&unsafe { crate::string::bytes(string) }).into_owned();
        // SAFETY: the zone this formatter retained, or null.
        super::parse_pattern(pattern, &text)
            .and_then(|parsed| unsafe { super::compose(&parsed, format.timezone) })
            .map_or(std::ptr::null_mut(), crate::timer::date_since_1970)
    }

    /// `-getObjectValue:forString:range:error:`: a date read from the start of
    /// `range` of `string`, and the range shrunk to what was read.
    unsafe extern "C" fn get_object_value_for_string_range(
        receiver: Id,
        _sel: Sel,
        object: *mut Id,
        string: Id,
        range: *mut NSRange,
        error: *mut Id,
    ) -> u8 {
        // SAFETY: a formatter, and a string or nil.
        let parsed = match (unsafe { format(receiver) }, string.is_null()) {
            (Some(format), false) => format
                .pattern
                .clone()
                .map(|pattern| (pattern, format.timezone)),
            _ => None,
        };
        let units: Vec<u16> = String::from_utf8_lossy(&unsafe { crate::string::bytes(string) })
            .encode_utf16()
            .collect();
        // SAFETY: the caller's range, or null for the whole string.
        let (location, length) = match unsafe { range.as_ref() } {
            Some(r) => (r.location.min(units.len()), r.length),
            None => (0, units.len()),
        };
        let end = location.saturating_add(length).min(units.len());
        let text = String::from_utf16_lossy(&units[location..end]);
        let date = parsed.and_then(|(pattern, timezone)| {
            let (fields, read) = super::parse_pattern_prefix(&pattern, &text)?;
            // SAFETY: the zone this formatter retained, or null.
            let when = unsafe { super::compose(&fields, timezone) }?;
            let used: usize = text.chars().take(read).map(char::len_utf16).sum();
            Some((crate::timer::date_since_1970(when), used))
        });
        match date {
            Some((date, used)) => {
                // SAFETY: the caller's out-pointers, each null or writable.
                unsafe {
                    if let Some(out) = object.as_mut() {
                        *out = date;
                    }
                    if let Some(r) = range.as_mut() {
                        *r = NSRange {
                            location,
                            length: used,
                        };
                    }
                }
                1
            }
            None => {
                // SAFETY: as above.
                if let Some(out) = unsafe { error.as_mut() } {
                    *out = crate::error::make(
                        "NSCocoaErrorDomain",
                        FORMATTING_ERROR,
                        "The value is invalid.",
                    );
                }
                0
            }
        }
    }

    unsafe extern "C" fn string_from_date(receiver: Id, _sel: Sel, date: Id) -> Id {
        // SAFETY: a formatter.
        let Some(format) = (unsafe { format(receiver) }) else {
            return std::ptr::null_mut();
        };
        let Some(when) = crate::timer::interval_since_1970(date) else {
            return std::ptr::null_mut();
        };
        let text = match &format.pattern {
            // SAFETY: the zone this formatter retained, or null.
            Some(pattern) => super::render_pattern(pattern, when, unsafe {
                super::offset_at(format.timezone, when)
            }),
            None => format.format(when),
        };
        autoreleased(&text)
    }

    pub(super) fn install() {
        let base = objc::class::lookup(c"NSDateFormatter").expect("registered by date_class");
        crate::define::methods!(base, {
            "init" => init, c"@16@0:8";
            "setDateFormat:" => set_date_format, c"v24@0:8@16";
            "dateFormat" => date_format, c"@16@0:8";
            "setTimeZone:" => set_time_zone, c"v24@0:8@16";
            "timeZone" => time_zone, c"@16@0:8";
            "setDateStyle:" => set_date_style, c"v24@0:8Q16";
            "dateStyle" => date_style, c"Q16@0:8";
            "setTimeStyle:" => set_time_style, c"v24@0:8Q16";
            "timeStyle" => time_style, c"Q16@0:8";
            "setLocale:" => set_locale, c"v24@0:8@16";
            "setCalendar:" => set_calendar, c"v24@0:8@16";
            "calendar" => calendar, c"@16@0:8";
            "stringFromDate:" => string_from_date, c"@24@0:8@16";
            "dateFromString:" => date_from_string, c"@24@0:8@16";
            "getObjectValue:forString:range:error:" => get_object_value_for_string_range,
                c"c48@0:8^@16@24^{_NSRange=QQ}32^@40";
        });
        super::calendar_api::install();
    }
}

/// `NSCalendar`'s Objective-C interface, and the `NSDateComponents` it
/// answers with.
mod calendar_api {
    use objc::object::Id;
    use objc::sel::Sel;

    use super::{CFTypeRef, Calendar, calendar_class, contents};

    /// `NSDateComponentUndefined`.
    const UNDEFINED: i64 = i64::MAX;

    /// `NSCalendarUnit`, the units a difference is asked in.
    mod unit {
        pub const YEAR: u64 = 1 << 2;
        pub const MONTH: u64 = 1 << 3;
        pub const DAY: u64 = 1 << 4;
        pub const HOUR: u64 = 1 << 5;
        pub const MINUTE: u64 = 1 << 6;
        pub const SECOND: u64 = 1 << 7;
        pub const SUPPORTED: u64 = YEAR | MONTH | DAY | HOUR | MINUTE | SECOND;
    }

    const SECONDS_PER_DAY: i64 = 86_400;

    struct Components {
        year: i64,
        month: i64,
        day: i64,
        hour: i64,
        minute: i64,
        second: i64,
    }

    impl Default for Components {
        fn default() -> Self {
            Self {
                year: UNDEFINED,
                month: UNDEFINED,
                day: UNDEFINED,
                hour: UNDEFINED,
                minute: UNDEFINED,
                second: UNDEFINED,
            }
        }
    }

    fn components_class() -> &'static objc::class::Class {
        crate::boxed::register::<Components>(c"NSDateComponents", None)
    }

    /// # Safety
    ///
    /// `object` is null or an object this runtime allocated.
    unsafe fn components<'a>(object: Id) -> Option<&'a mut Components> {
        unsafe { crate::boxed::contents::<Components>(object, components_class()) }
    }

    unsafe extern "C" fn components_init(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an instance of the class registered for `Components`.
        unsafe { crate::boxed::fill(receiver, Components::default()) };
        receiver
    }

    macro_rules! field {
        ($get:ident, $set:ident, $field:ident) => {
            unsafe extern "C" fn $get(receiver: Id, _sel: Sel) -> i64 {
                // SAFETY: a date components object.
                unsafe { components(receiver) }.map_or(UNDEFINED, |c| c.$field)
            }
            unsafe extern "C" fn $set(receiver: Id, _sel: Sel, value: i64) {
                // SAFETY: a date components object.
                if let Some(c) = unsafe { components(receiver) } {
                    c.$field = value;
                }
            }
        };
    }
    field!(year, set_year, year);
    field!(month, set_month, month);
    field!(day, set_day, day);
    field!(hour, set_hour, hour);
    field!(minute, set_minute, minute);
    field!(second, set_second, second);

    /// `-initWithCalendarIdentifier:` on the placeholder `+alloc` made from the
    /// abstract class, which the concrete calendar replaces.
    unsafe extern "C" fn init_with_identifier(receiver: Id, _sel: Sel, identifier: Id) -> Id {
        objc::arc::release(receiver);
        // SAFETY: a string or nil.
        unsafe { super::cf::create_calendar(identifier as CFTypeRef) as Id }
    }

    unsafe extern "C" fn calendar_with_identifier(_class: Id, _sel: Sel, identifier: Id) -> Id {
        // SAFETY: a string or nil.
        let calendar = unsafe { super::cf::create_calendar(identifier as CFTypeRef) } as Id;
        objc::arc::autorelease(calendar)
    }

    /// # Safety
    ///
    /// `object` is null or an object this runtime allocated.
    unsafe fn calendar<'a>(object: Id) -> Option<&'a mut Calendar> {
        unsafe { contents::<Calendar>(object as CFTypeRef, calendar_class()) }
    }

    /// `-setLocale:`, which decides the day a week starts on by the locale's
    /// region. The arithmetic is Gregorian whatever the locale.
    unsafe extern "C" fn set_locale(receiver: Id, _sel: Sel, locale: Id) {
        // SAFETY: a calendar.
        let Some(calendar) = (unsafe { calendar(receiver) }) else {
            return;
        };
        if locale.is_null() {
            return;
        }
        // SAFETY: `-countryCode` is `id (id, SEL)` on any locale.
        let country = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            crate::string::bytes(f(locale, objc::sel::get("countryCode")))
        };
        if let Ok(country) = std::str::from_utf8(&country)
            && !country.is_empty()
        {
            calendar.first_weekday = super::first_weekday(country);
        }
    }

    unsafe extern "C" fn set_time_zone(receiver: Id, _sel: Sel, timezone: Id) {
        // SAFETY: a calendar.
        if let Some(calendar) = unsafe { calendar(receiver) } {
            let held = objc::arc::retain(timezone) as CFTypeRef;
            objc::arc::release(calendar.timezone as Id);
            calendar.timezone = held;
        }
    }

    unsafe extern "C" fn time_zone(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a calendar.
        unsafe { calendar(receiver) }.map_or(std::ptr::null_mut(), |c| c.timezone as Id)
    }

    unsafe extern "C" fn first_weekday(receiver: Id, _sel: Sel) -> usize {
        // SAFETY: a calendar.
        unsafe { calendar(receiver) }.map_or(1, |c| c.first_weekday as usize)
    }

    /// The wall-clock seconds of `date` in the calendar's zone, as Unix time.
    ///
    /// # Safety
    ///
    /// `calendar` is a calendar.
    unsafe fn wall(calendar: &Calendar, date: Id) -> Option<f64> {
        let when = crate::timer::interval_since_1970(date)?;
        // SAFETY: the zone the calendar retained.
        Some(when + unsafe { super::offset_at(calendar.timezone, when) } as f64)
    }

    /// `(days since 1970, seconds into that day)` of a wall-clock time.
    fn split(wall: f64) -> (i64, f64) {
        let days = (wall / SECONDS_PER_DAY as f64).floor() as i64;
        (days, wall - (days * SECONDS_PER_DAY) as f64)
    }

    unsafe extern "C" fn ordinality(
        receiver: Id,
        _sel: Sel,
        small: u64,
        large: u64,
        date: Id,
    ) -> i64 {
        // SAFETY: a calendar and a date.
        let Some(time) = (unsafe { calendar(receiver).and_then(|c| wall(c, date)) }) else {
            return UNDEFINED;
        };
        let (days, _) = split(time);
        let (year, month, day) = super::civil_from_days(days);
        match (small, large) {
            (unit::DAY, unit::YEAR) => days - super::days_from_civil(year, 1, 1) + 1,
            (unit::DAY, unit::MONTH) => day,
            (unit::MONTH, unit::YEAR) => month,
            _ => objc::fail!(
                "NSCalendar ordinality of unit {small:#x} in {large:#x} is not implemented"
            ),
        }
    }

    #[test]
    fn day_of_year_includes_leap_day_in_the_calendar_zone() {
        crate::bootstrap();
        let id = crate::string::from_str("gregorian");
        let date = crate::timer::date_since_1970(
            (super::days_from_civil(2024, 3, 1) * SECONDS_PER_DAY) as f64,
        );
        // SAFETY: a live identifier, calendar and fixed-offset time zone.
        unsafe {
            let cal = super::cf::create_calendar(id as CFTypeRef) as Id;
            let zone = corefoundation::timezone::create_with_time_interval_from_gmt(
                std::ptr::null(),
                -3600.0,
            ) as Id;
            set_time_zone(cal, objc::sel::get("setTimeZone:"), zone);
            let sel = objc::sel::get("ordinalityOfUnit:inUnit:forDate:");
            assert_eq!(ordinality(cal, sel, unit::DAY, unit::YEAR, date), 60);
            objc::arc::release(zone);
            objc::arc::release(cal);
        }
        objc::arc::release(id);
    }

    /// `-components:fromDate:toDate:options:`: the difference between two
    /// dates in the units asked for, largest first, each in the calendar's
    /// zone. Only years, months, days, hours, minutes and seconds are asked
    /// of it; another unit is refused by name.
    unsafe extern "C" fn components_between(
        receiver: Id,
        _sel: Sel,
        units: u64,
        from: Id,
        to: Id,
        _options: u64,
    ) -> Id {
        if units & !unit::SUPPORTED != 0 {
            objc::fail!(
                "-[NSCalendar components:fromDate:toDate:options:]: the units {:#x} are not \
                 implemented",
                units & !unit::SUPPORTED
            );
        }
        // SAFETY: a calendar, and two dates.
        let Some(calendar) = (unsafe { calendar(receiver) }) else {
            return std::ptr::null_mut();
        };
        let (Some(start), Some(end)) = (unsafe { wall(calendar, from) }, unsafe {
            wall(calendar, to)
        }) else {
            return std::ptr::null_mut();
        };
        let sign: i64 = if end >= start { 1 } else { -1 };
        let (low, high) = if sign > 0 { (start, end) } else { (end, start) };
        let mut result = Components::default();

        // Whole months first, as the calendar counts them: a month is not a
        // fixed number of seconds.
        let mut cursor = low;
        if units & (unit::YEAR | unit::MONTH) != 0 {
            let ((low_day, low_time), (high_day, high_time)) = (split(low), split(high));
            let (ly, lm, ld) = super::civil_from_days(low_day);
            let (hy, hm, hd) = super::civil_from_days(high_day);
            let mut months = (hy - ly) * 12 + (hm - lm);
            if (hd, high_time) < (ld, low_time) {
                months -= 1;
            }
            let years = match units & unit::YEAR != 0 {
                true => months / 12,
                false => 0,
            };
            let counted = match units & unit::MONTH != 0 {
                true => months,
                false => years * 12,
            };
            if units & unit::YEAR != 0 {
                result.year = sign * years;
            }
            if units & unit::MONTH != 0 {
                result.month = sign * (months - years * 12);
            }
            let total = lm - 1 + counted;
            let (year, month) = (ly + total.div_euclid(12), total.rem_euclid(12) + 1);
            let day = ld.min(super::days_in_month(year, month));
            cursor = (super::days_from_civil(year, month, day) * SECONDS_PER_DAY) as f64 + low_time;
        }
        let mut remaining = (high - cursor).floor() as i64;
        for (bit, size, field) in [
            (unit::DAY, SECONDS_PER_DAY, &mut result.day),
            (unit::HOUR, 3600, &mut result.hour),
            (unit::MINUTE, 60, &mut result.minute),
            (unit::SECOND, 1, &mut result.second),
        ] {
            if units & bit != 0 {
                *field = sign * (remaining / size);
                remaining %= size;
            }
        }
        objc::arc::autorelease(crate::boxed::make(components_class(), result))
    }

    pub(super) fn install() {
        let components = components_class();
        crate::define::methods!(components, {
            "init" => components_init, c"@16@0:8";
            "year" => year, c"q16@0:8";
            "setYear:" => set_year, c"v24@0:8q16";
            "month" => month, c"q16@0:8";
            "setMonth:" => set_month, c"v24@0:8q16";
            "day" => day, c"q16@0:8";
            "setDay:" => set_day, c"v24@0:8q16";
            "hour" => hour, c"q16@0:8";
            "setHour:" => set_hour, c"v24@0:8q16";
            "minute" => minute, c"q16@0:8";
            "setMinute:" => set_minute, c"v24@0:8q16";
            "second" => second, c"q16@0:8";
            "setSecond:" => set_second, c"v24@0:8q16";
        });
        let calendar = objc::class::lookup(c"NSCalendar").expect("registered by calendar_class");
        crate::define::class_methods!(calendar, {
            "calendarWithIdentifier:" => calendar_with_identifier, c"@24@0:8@16";
        });
        crate::define::methods!(calendar, {
            "initWithCalendarIdentifier:" => init_with_identifier, c"@24@0:8@16";
            "setLocale:" => set_locale, c"v24@0:8@16";
            "setTimeZone:" => set_time_zone, c"v24@0:8@16";
            "timeZone" => time_zone, c"@16@0:8";
            "firstWeekday" => first_weekday, c"Q16@0:8";
            "ordinalityOfUnit:inUnit:forDate:" => ordinality, c"Q40@0:8Q16Q24@32";
            "components:fromDate:toDate:options:" => components_between, c"@48@0:8Q16@24@32Q40";
        });
    }
}

/// `NSNumberFormatter`'s Objective-C interface over the same settings the
/// CoreFoundation functions use.
mod number_api {
    use objc::object::Id;
    use objc::sel::Sel;

    use super::{CFTypeRef, NumberFormat, contents, make, number_class, number_style};

    /// # Safety
    ///
    /// `object` is null or an object this runtime allocated.
    unsafe fn format<'a>(object: Id) -> Option<&'a mut NumberFormat> {
        unsafe { contents::<NumberFormat>(object as CFTypeRef, number_class()) }
    }

    fn autoreleased(text: &str) -> Id {
        let string = crate::string::from_str(text);
        // SAFETY: a fresh string.
        unsafe { corefoundation::api::CFAutorelease(string as CFTypeRef) as Id }
    }

    fn text_of(string: Id) -> Option<String> {
        // SAFETY: a string, or nil.
        (!string.is_null())
            .then(|| String::from_utf8_lossy(&unsafe { crate::string::bytes(string) }).into_owned())
    }

    /// `-init`, replacing the abstract class's placeholder as the date
    /// formatter's does.
    unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an object this runtime allocated.
        if unsafe { format(receiver) }.is_some() {
            return receiver;
        }
        objc::arc::release(receiver);
        make(
            number_class(),
            NumberFormat {
                style: number_style::NONE,
                ..Default::default()
            },
        ) as Id
    }

    macro_rules! with_format {
        ($receiver:expr, $default:expr, |$f:ident| $body:expr) => {
            // SAFETY: a formatter this module made, or anything else, which
            // answers the default.
            match unsafe { format($receiver) } {
                Some($f) => $body,
                None => $default,
            }
        };
    }

    unsafe extern "C" fn set_number_style(receiver: Id, _sel: Sel, style: usize) {
        with_format!(receiver, (), |f| f.style = style as i32)
    }

    unsafe extern "C" fn number_style(receiver: Id, _sel: Sel) -> usize {
        with_format!(receiver, 0, |f| f.style as usize)
    }

    unsafe extern "C" fn set_maximum_fraction_digits(receiver: Id, _sel: Sel, digits: usize) {
        with_format!(receiver, (), |f| f.settings.maximum_fraction_digits =
            Some(digits))
    }

    unsafe extern "C" fn maximum_fraction_digits(receiver: Id, _sel: Sel) -> usize {
        with_format!(receiver, 0, |f| f.maximum_fraction_digits())
    }

    unsafe extern "C" fn set_minimum_fraction_digits(receiver: Id, _sel: Sel, digits: usize) {
        with_format!(receiver, (), |f| f.settings.minimum_fraction_digits =
            Some(digits))
    }

    unsafe extern "C" fn minimum_fraction_digits(receiver: Id, _sel: Sel) -> usize {
        with_format!(receiver, 0, |f| f.minimum_fraction_digits())
    }

    unsafe extern "C" fn set_uses_grouping_separator(receiver: Id, _sel: Sel, on: u8) {
        with_format!(receiver, (), |f| f.settings.uses_grouping_separator =
            Some(on != 0))
    }

    unsafe extern "C" fn uses_grouping_separator(receiver: Id, _sel: Sel) -> u8 {
        with_format!(receiver, 0, |f| u8::from(f.uses_grouping_separator()))
    }

    unsafe extern "C" fn set_grouping_size(receiver: Id, _sel: Sel, size: usize) {
        with_format!(receiver, (), |f| f.settings.grouping_size = Some(size))
    }

    unsafe extern "C" fn grouping_size(receiver: Id, _sel: Sel) -> usize {
        with_format!(receiver, 3, |f| f.settings.grouping_size.unwrap_or(3))
    }

    unsafe extern "C" fn set_decimal_separator(receiver: Id, _sel: Sel, text: Id) {
        // Read the string first: asking a guest `NSString` for its bytes runs
        // its own code, and the formatter must not be borrowed while it does.
        let separator = text_of(text);
        with_format!(receiver, (), |f| f.settings.decimal_separator = separator)
    }

    unsafe extern "C" fn decimal_separator(receiver: Id, _sel: Sel) -> Id {
        autoreleased(&with_format!(receiver, ".".to_string(), |f| f
            .decimal_separator()
            .to_string()))
    }

    unsafe extern "C" fn set_grouping_separator(receiver: Id, _sel: Sel, text: Id) {
        // As for the decimal separator: no borrow while the guest's string runs.
        let separator = text_of(text);
        with_format!(receiver, (), |f| f.settings.grouping_separator = separator)
    }

    unsafe extern "C" fn grouping_separator(receiver: Id, _sel: Sel) -> Id {
        autoreleased(&with_format!(receiver, ",".to_string(), |f| f
            .grouping_separator()
            .to_string()))
    }

    unsafe extern "C" fn currency_symbol(receiver: Id, _sel: Sel) -> Id {
        autoreleased(&with_format!(receiver, "$".to_string(), |f| f
            .currency_symbol
            .clone()
            .unwrap_or_else(|| "$".to_string())))
    }

    unsafe extern "C" fn set_currency_symbol(receiver: Id, _sel: Sel, text: Id) {
        // As for the decimal separator: no borrow while the guest's string runs.
        let symbol = text_of(text);
        with_format!(receiver, (), |f| f.currency_symbol = symbol)
    }

    unsafe extern "C" fn set_generates_decimal_numbers(receiver: Id, _sel: Sel, on: u8) {
        with_format!(receiver, (), |f| f.settings.generates_decimal_numbers =
            on != 0)
    }

    unsafe extern "C" fn generates_decimal_numbers(receiver: Id, _sel: Sel) -> u8 {
        with_format!(receiver, 0, |f| u8::from(
            f.settings.generates_decimal_numbers
        ))
    }

    unsafe extern "C" fn set_number_locale(_receiver: Id, _sel: Sel, locale: Id) {
        if !unsafe { super::supported_number_locale(locale) } {
            objc::fail!("NSNumberFormatter: unsupported locale");
        }
    }

    unsafe extern "C" fn ignored_object(_receiver: Id, _sel: Sel, _value: Id) {}

    unsafe extern "C" fn ignored_flag(_receiver: Id, _sel: Sel, _value: u8) {}

    unsafe extern "C" fn string_from_number(receiver: Id, _sel: Sel, number: Id) -> Id {
        // SAFETY: a number, or nil.
        let Some(value) = (unsafe { crate::decimal::value_of(number) }) else {
            return std::ptr::null_mut();
        };
        let text = with_format!(receiver, None, |f| Some(match f.digit_style() {
            true => f.format_decimal(&value),
            false => f.format(value.to_f64(), false),
        }));
        text.map_or(std::ptr::null_mut(), |text| autoreleased(&text))
    }

    /// `-numberFromString:`: the digits with this formatter's separators read
    /// back, as an `NSDecimalNumber` when it generates them. Nil for text that
    /// is not entirely a number.
    unsafe extern "C" fn number_from_string(receiver: Id, _sel: Sel, text: Id) -> Id {
        let Some(text) = text_of(text) else {
            return std::ptr::null_mut();
        };
        let parsed = with_format!(receiver, None, |f| {
            let text = text.trim();
            f.parse_number(text, false).and_then(|(number, consumed)| {
                if consumed != text.encode_utf16().count() {
                    return None;
                }
                let decimal = if f.settings.generates_decimal_numbers {
                    let value = if f.digit_style() {
                        let plain = if f.uses_grouping_separator() {
                            text.replace(f.grouping_separator(), "")
                        } else {
                            text.to_owned()
                        };
                        crate::decimal::Decimal::parse(&plain, f.decimal_separator())
                    } else {
                        crate::decimal::Decimal::from_f64(number.as_f64())
                    };
                    if value.is_nan() {
                        return None;
                    }
                    Some(value)
                } else {
                    None
                };
                Some((number, decimal))
            })
        });
        let Some((number, decimal)) = parsed else {
            return std::ptr::null_mut();
        };
        match decimal {
            Some(value) => objc::arc::autorelease(crate::decimal::make(value)),
            None => unsafe {
                corefoundation::api::CFAutorelease(corefoundation::collections::new_number(number))
                    as Id
            },
        }
    }

    /// What a style writes around a number's digits.
    ///
    /// # Safety
    ///
    /// `receiver` is a formatter.
    unsafe fn affixes(receiver: Id) -> (String, String) {
        // SAFETY: per the caller.
        let Some(format) = (unsafe { format(receiver) }) else {
            return Default::default();
        };
        let prefix = match format.is_currency() {
            true => format.currency_symbol.clone().unwrap_or_else(|| "$".into()),
            false => String::new(),
        };
        let suffix = match format.style {
            number_style::PERCENT => "%",
            _ => "",
        };
        (prefix, suffix.into())
    }

    unsafe extern "C" fn positive_prefix(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a formatter.
        autoreleased(&unsafe { affixes(receiver) }.0)
    }

    unsafe extern "C" fn negative_prefix(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a formatter.
        autoreleased(&format!("-{}", unsafe { affixes(receiver) }.0))
    }

    unsafe extern "C" fn suffix(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a formatter.
        autoreleased(&unsafe { affixes(receiver) }.1)
    }

    pub(super) fn install() {
        let base = objc::class::lookup(c"NSNumberFormatter").expect("registered by number_class");
        crate::define::methods!(base, {
            "init" => init, c"@16@0:8";
            "setNumberStyle:" => set_number_style, c"v24@0:8Q16";
            "numberStyle" => number_style, c"Q16@0:8";
            "setMaximumFractionDigits:" => set_maximum_fraction_digits, c"v24@0:8Q16";
            "maximumFractionDigits" => maximum_fraction_digits, c"Q16@0:8";
            "setMinimumFractionDigits:" => set_minimum_fraction_digits, c"v24@0:8Q16";
            "minimumFractionDigits" => minimum_fraction_digits, c"Q16@0:8";
            "setUsesGroupingSeparator:" => set_uses_grouping_separator, c"v20@0:8c16";
            "usesGroupingSeparator" => uses_grouping_separator, c"c16@0:8";
            "setGroupingSize:" => set_grouping_size, c"v24@0:8Q16";
            "groupingSize" => grouping_size, c"Q16@0:8";
            "setDecimalSeparator:" => set_decimal_separator, c"v24@0:8@16";
            "decimalSeparator" => decimal_separator, c"@16@0:8";
            "setGroupingSeparator:" => set_grouping_separator, c"v24@0:8@16";
            "groupingSeparator" => grouping_separator, c"@16@0:8";
            "setThousandSeparator:" => set_grouping_separator, c"v24@0:8@16";
            "thousandSeparator" => grouping_separator, c"@16@0:8";
            "setCurrencySymbol:" => set_currency_symbol, c"v24@0:8@16";
            "currencySymbol" => currency_symbol, c"@16@0:8";
            "setGeneratesDecimalNumbers:" => set_generates_decimal_numbers, c"v20@0:8c16";
            "generatesDecimalNumbers" => generates_decimal_numbers, c"c16@0:8";
            "setLocale:" => set_number_locale, c"v24@0:8@16";
            "setFormat:" => ignored_object, c"v24@0:8@16";
            "setLocalizesFormat:" => ignored_flag, c"v20@0:8c16";
            "setHasThousandSeparators:" => set_uses_grouping_separator, c"v20@0:8c16";
            "positivePrefix" => positive_prefix, c"@16@0:8";
            "negativePrefix" => negative_prefix, c"@16@0:8";
            "positiveSuffix" => suffix, c"@16@0:8";
            "negativeSuffix" => suffix, c"@16@0:8";
            "stringFromNumber:" => string_from_number, c"@24@0:8@16";
            "stringForObjectValue:" => string_from_number, c"@24@0:8@16";
            "numberFromString:" => number_from_string, c"@24@0:8@16";
        });
    }
}

//
// Calendars
//

struct Calendar {
    /// Which weekday a week starts on, 1 being Sunday - see [`first_weekday`].
    first_weekday: CFIndex,
    /// The identifier it was made with, retained. Null for the current
    /// calendar, which was not made with one.
    identifier: CFTypeRef,
    /// The zone its dates are placed in, retained.
    timezone: CFTypeRef,
}

impl Drop for Calendar {
    fn drop(&mut self) {
        objc::arc::release(self.identifier as Id);
        objc::arc::release(self.timezone as Id);
    }
}

/// The day a week starts on in the country this tree reports.
///
/// Derived from the country rather than guessed at, the way
/// `locale::uses_metric` is: which day a week begins on is a fact about a place,
/// not a preference this host has a store for. The listed countries are the ones
/// that start a week on Sunday; everywhere else starts on Monday, which is the
/// ISO 8601 week and the majority by a long way.
fn first_weekday(country: &str) -> CFIndex {
    const SUNDAY: &[&str] = &[
        "US", "CA", "JP", "IL", "KR", "TW", "HK", "MO", "PH", "SG", "TH", "ZA", "BR", "MX", "CO",
        "VE", "PE", "AR", "CL", "DO", "GT", "HN", "NI", "PA", "PR", "SV", "JM", "BS", "BZ", "BO",
        "EG", "SA", "AE", "KW", "QA", "BH", "OM", "JO", "IQ", "LY", "DZ", "MA", "SD", "YE", "SY",
        "IN", "PK", "BD", "NP", "LK", "MM", "KH", "LA", "VN", "ID", "MY", "BN", "CN", "MN",
    ];
    match SUNDAY.contains(&country) {
        true => 1,
        false => 2,
    }
}

//
// The classes
//

fn number_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let p = *CLASS
        .get_or_init(|| objc::class::ptr(register::<NumberFormat>(c"NSNumberFormatter")) as usize);
    // SAFETY: a class registered above and kept for the process.
    unsafe { objc::class::from_ptr(p as *const Class).expect("a number formatter class") }
}

fn date_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let p = *CLASS
        .get_or_init(|| objc::class::ptr(register::<DateFormat>(c"NSDateFormatter")) as usize);
    // SAFETY: a class registered above and kept for the process.
    unsafe { objc::class::from_ptr(p as *const Class).expect("a date formatter class") }
}

fn calendar_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let p = *CLASS.get_or_init(|| objc::class::ptr(register::<Calendar>(c"NSCalendar")) as usize);
    // SAFETY: a class registered above and kept for the process.
    unsafe { objc::class::from_ptr(p as *const Class).expect("a calendar class") }
}

/// `NSISO8601DateFormatter`: dates written and read in ISO 8601, according to
/// `NSISO8601DateFormatOptions`.
mod iso8601 {
    use std::sync::OnceLock;

    use corefoundation::base::CFTypeRef;
    use objc::class::Class;
    use objc::object::Id;
    use objc::sel::Sel;

    use crate::define::methods;

    /// `NSISO8601DateFormatOptions`, Apple's bit values.
    ///
    /// Bit 3 is unused, which is why `DAY` starts at 1 << 4: the SDK's own
    /// numbering, and a guest's literal `0x113` is `FullDate` because of it.
    pub mod option {
        pub const YEAR: usize = 1 << 0;
        pub const MONTH: usize = 1 << 1;
        pub const WEEK_OF_YEAR: usize = 1 << 2;
        pub const DAY: usize = 1 << 4;
        pub const TIME: usize = 1 << 5;
        pub const TIME_ZONE: usize = 1 << 6;
        pub const SPACE_BETWEEN_DATE_AND_TIME: usize = 1 << 7;
        /// The `-` inside the date, `2023-11-14`; without it, `20231114`.
        pub const DASH_SEPARATOR_IN_DATE: usize = 1 << 8;
        pub const COLON_SEPARATOR_IN_TIME: usize = 1 << 9;
        pub const COLON_SEPARATOR_IN_TIME_ZONE: usize = 1 << 10;
        pub const FRACTIONAL_SECONDS: usize = 1 << 11;
        pub const FULL_DATE: usize = YEAR | MONTH | DAY | DASH_SEPARATOR_IN_DATE;
        pub const FULL_TIME: usize =
            TIME | COLON_SEPARATOR_IN_TIME | TIME_ZONE | COLON_SEPARATOR_IN_TIME_ZONE;
        pub const INTERNET_DATE_TIME: usize = FULL_DATE | FULL_TIME;
    }

    struct Formatter {
        options: usize,
        /// A retained `NSTimeZone`, or null for GMT.
        timezone: CFTypeRef,
    }

    impl Drop for Formatter {
        fn drop(&mut self) {
            if !self.timezone.is_null() {
                objc::arc::release(self.timezone as Id);
            }
        }
    }

    fn formatter_class() -> &'static Class {
        static CLASS: OnceLock<usize> = OnceLock::new();
        let ptr = *CLASS.get_or_init(|| {
            objc::class::ptr(crate::boxed::register::<Formatter>(
                c"NSISO8601DateFormatter",
                None,
            )) as usize
        });
        // SAFETY: a class this function registered.
        unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
    }

    /// # Safety
    ///
    /// `receiver` must be null or an `NSISO8601DateFormatter`.
    unsafe fn formatter_of<'a>(receiver: Id) -> Option<&'a mut Formatter> {
        unsafe { crate::boxed::contents::<Formatter>(receiver, formatter_class()) }
    }

    /// Seconds east of UTC of `timezone` at `when`, null being GMT here (the
    /// ISO formatter's default, unlike the date formatter's local zone).
    ///
    /// # Safety
    ///
    /// `timezone` must be null or an `NSTimeZone`.
    unsafe fn offset_of(timezone: CFTypeRef, when: f64) -> i64 {
        if timezone.is_null() {
            return 0;
        }
        // SAFETY: the caller's time zone; the argument is in CoreFoundation's
        // epoch.
        unsafe { corefoundation::calendar::offset_seconds(timezone, when - 978_307_200.0) }
            .unwrap_or(0)
    }

    /// ISO 8601 week date `(year, week, weekday)` of a day of `year`, with
    /// `yday` zero-based and `wday` Sunday zero-based.
    fn iso_week(year: i64, yday: i64, wday: i32) -> (i64, i64, i64) {
        let weekday = match wday {
            0 => 7,
            other => other as i64,
        };
        let thursday = yday + (4 - weekday);
        let days_in_year =
            super::days_from_civil(year + 1, 1, 1) - super::days_from_civil(year, 1, 1);
        if thursday < 0 {
            let previous =
                super::days_from_civil(year, 1, 1) - super::days_from_civil(year - 1, 1, 1);
            (year - 1, (thursday + previous) / 7 + 1, weekday)
        } else if thursday >= days_in_year {
            (year + 1, 1, weekday)
        } else {
            (year, thursday / 7 + 1, weekday)
        }
    }

    /// The days since 1970-01-01 of an ISO week date.
    fn days_from_iso_week(year: i64, week: i64, weekday: i64) -> i64 {
        let jan4 = super::days_from_civil(year, 1, 4);
        let jan4_weekday = ((jan4 + 3).rem_euclid(7)) + 1;
        jan4 - (jan4_weekday - 1) + (week - 1) * 7 + (weekday - 1)
    }

    fn render(options: usize, when: f64, offset: i64) -> String {
        let whole = when.floor();
        let seconds = whole as i64 + offset;
        let mut tm: libc::tm = unsafe { std::mem::zeroed() };
        let time = seconds as libc::time_t;
        // SAFETY: a live `time_t` and a live `tm` for the call to fill in.
        unsafe { libc::gmtime_r(&time, &mut tm) };
        let fraction = when - whole;
        let year = i64::from(tm.tm_year) + 1900;
        let mut out = String::new();

        let has_week = options & option::WEEK_OF_YEAR != 0;
        let (week_year, week, weekday) = if has_week {
            iso_week(year, tm.tm_yday as i64, tm.tm_wday)
        } else {
            (year, 0, 0)
        };
        if options & option::YEAR != 0 {
            out.push_str(&format!("{:04}", if has_week { week_year } else { year }));
        }
        // Only the dash flag puts a separator inside the date; the date-time
        // separator is a 'T' unless the space flag asked for one.
        let dash = options & option::DASH_SEPARATOR_IN_DATE != 0;
        if has_week {
            // The `-W` and the weekday's `-` are part of the week notation
            // rather than the date separator, so they stay either way.
            out.push_str(&format!("-W{week:02}"));
            if options & option::DAY != 0 {
                out.push_str(&format!("-{weekday}"));
            }
        } else {
            let mut separated = options & option::YEAR != 0;
            if options & option::MONTH != 0 {
                if dash && separated {
                    out.push('-');
                }
                out.push_str(&format!("{:02}", tm.tm_mon + 1));
                separated = true;
            }
            if options & option::DAY != 0 {
                if dash && separated {
                    out.push('-');
                }
                out.push_str(&format!("{:02}", tm.tm_mday));
            }
        }

        if options & option::TIME != 0 {
            if options & option::SPACE_BETWEEN_DATE_AND_TIME != 0 {
                out.push(' ');
            } else {
                out.push('T');
            }
            let colon = options & option::COLON_SEPARATOR_IN_TIME != 0;
            out.push_str(&format!("{:02}", tm.tm_hour));
            if colon {
                out.push(':');
            }
            out.push_str(&format!("{:02}", tm.tm_min));
            if colon {
                out.push(':');
            }
            out.push_str(&format!("{:02}", tm.tm_sec));
            if options & option::FRACTIONAL_SECONDS != 0 {
                let millis = (fraction * 1000.0).floor() as i64;
                out.push_str(&format!(".{millis:03}"));
            }
        }

        if options & option::TIME_ZONE != 0 {
            if offset == 0 {
                out.push('Z');
            } else {
                let sign = if offset < 0 { '-' } else { '+' };
                let hours = offset.abs() / 3600;
                let minutes = offset.abs() % 3600 / 60;
                out.push(sign);
                out.push_str(&format!("{hours:02}"));
                if options & option::COLON_SEPARATOR_IN_TIME_ZONE != 0 {
                    out.push(':');
                }
                out.push_str(&format!("{minutes:02}"));
            }
        }
        out
    }

    /// The LDML pattern equivalent to `options`, for the shared parser.
    fn parse_pattern(options: usize) -> String {
        let mut pattern = String::new();
        if options & option::YEAR != 0 {
            pattern.push_str("yyyy");
        }
        let dash = options & option::DASH_SEPARATOR_IN_DATE != 0;
        let mut separated = options & option::YEAR != 0;
        if options & option::MONTH != 0 {
            if dash && separated {
                pattern.push('-');
            }
            pattern.push_str("MM");
            separated = true;
        }
        if options & option::DAY != 0 {
            if dash && separated {
                pattern.push('-');
            }
            pattern.push_str("dd");
        }
        if options & option::TIME != 0 {
            if options & option::SPACE_BETWEEN_DATE_AND_TIME != 0 {
                pattern.push_str("' '");
            } else {
                pattern.push_str("'T'");
            }
            if options & option::COLON_SEPARATOR_IN_TIME != 0 {
                pattern.push_str("HH:mm:ss");
            } else {
                pattern.push_str("HHmmss");
            }
            if options & option::FRACTIONAL_SECONDS != 0 {
                pattern.push_str(".SSS");
            }
        }
        if options & option::TIME_ZONE != 0 {
            // `ZZZZZ` reads either `Z` or `±HH[:]MM`.
            pattern.push_str("ZZZZZ");
        }
        pattern
    }

    /// Read an ISO week date of `options`: `yyyy-Www[-e]`, as the renderer
    /// writes it.
    fn parse_week(options: usize, text: &str) -> Option<(i64, i64, i64)> {
        let chars: Vec<char> = text.chars().collect();
        let mut at = 0;
        let digits = |at: &mut usize, most: usize| -> Option<i64> {
            let start = *at;
            while *at < chars.len() && *at - start < most && chars[*at].is_ascii_digit() {
                *at += 1;
            }
            (*at > start).then(|| chars[start..*at].iter().collect::<String>().parse().ok())?
        };
        if options & option::YEAR == 0 {
            return None;
        }
        let year = digits(&mut at, 4)?;
        if chars.get(at) != Some(&'-') || chars.get(at + 1) != Some(&'W') {
            return None;
        }
        at += 2;
        let week = digits(&mut at, 2)?;
        let weekday = if options & option::DAY != 0 {
            if chars.get(at) != Some(&'-') {
                return None;
            }
            at += 1;
            digits(&mut at, 1)?
        } else {
            1
        };
        if at != chars.len() || !(1..=7).contains(&weekday) || !(1..=53).contains(&week) {
            return None;
        }
        Some((year, week, weekday))
    }

    unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a newly allocated instance of this class.
        unsafe {
            crate::boxed::fill(
                receiver,
                Formatter {
                    options: option::INTERNET_DATE_TIME,
                    timezone: std::ptr::null(),
                },
            )
        };
        receiver
    }

    unsafe extern "C" fn format_options(receiver: Id, _sel: Sel) -> usize {
        // SAFETY: an `NSISO8601DateFormatter`.
        (unsafe { formatter_of(receiver) }).map_or(option::INTERNET_DATE_TIME, |f| f.options)
    }

    unsafe extern "C" fn set_format_options(receiver: Id, _sel: Sel, options: usize) {
        // SAFETY: an `NSISO8601DateFormatter`.
        if let Some(formatter) = unsafe { formatter_of(receiver) } {
            formatter.options = options;
        }
    }

    unsafe extern "C" fn time_zone(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an `NSISO8601DateFormatter`.
        (unsafe { formatter_of(receiver) }).map_or(std::ptr::null_mut(), |f| f.timezone as Id)
    }

    unsafe extern "C" fn set_time_zone(receiver: Id, _sel: Sel, timezone: Id) {
        // SAFETY: an `NSISO8601DateFormatter` and a time zone or nil.
        if let Some(formatter) = unsafe { formatter_of(receiver) } {
            let new = objc::arc::retain(timezone) as CFTypeRef;
            let old = std::mem::replace(&mut formatter.timezone, new);
            if !old.is_null() {
                objc::arc::release(old as Id);
            }
        }
    }

    unsafe extern "C" fn string_from_date(receiver: Id, _sel: Sel, date: Id) -> Id {
        // SAFETY: an `NSISO8601DateFormatter`.
        let Some(formatter) = (unsafe { formatter_of(receiver) }) else {
            return std::ptr::null_mut();
        };
        let Some(when) = crate::timer::interval_since_1970(date) else {
            return std::ptr::null_mut();
        };
        // SAFETY: the formatter's retained time zone, or null.
        let offset = unsafe { offset_of(formatter.timezone, when) };
        let text = render(formatter.options, when, offset);
        objc::arc::autorelease(crate::string::from_str(&text))
    }

    unsafe extern "C" fn date_from_string(receiver: Id, _sel: Sel, string: Id) -> Id {
        // SAFETY: an `NSISO8601DateFormatter`.
        let Some(formatter) = (unsafe { formatter_of(receiver) }) else {
            return std::ptr::null_mut();
        };
        if string.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: an `NSString`.
        let text = String::from_utf8_lossy(&unsafe { crate::string::bytes(string) }).into_owned();
        let options = formatter.options;
        let parsed = if options & option::WEEK_OF_YEAR != 0 {
            let (year, week, weekday) = match parse_week(options, &text) {
                Some(fields) => fields,
                None => return std::ptr::null_mut(),
            };
            let days = days_from_iso_week(year, week, weekday);
            let (year, month, day) = super::civil_from_days(days);
            super::Parsed {
                year: Some(year),
                month: Some(month),
                day: Some(day),
                ..Default::default()
            }
        } else {
            let pattern = parse_pattern(options);
            match super::parse_pattern_prefix(&pattern, &text) {
                Some((parsed, read)) if read == text.chars().count() => parsed,
                _ => return std::ptr::null_mut(),
            }
        };
        let formatted_offset = match formatter.timezone {
            // SAFETY: the formatter's retained time zone, or null.
            timezone if parsed.offset.is_none() && timezone.is_null() => Some(0),
            _ => parsed.offset,
        };
        let parsed = super::Parsed {
            offset: formatted_offset,
            ..parsed
        };
        // SAFETY: the formatter's retained time zone, or null.
        let Some(when) = (unsafe { super::compose(&parsed, formatter.timezone) }) else {
            return std::ptr::null_mut();
        };
        crate::timer::date_since_1970(when)
    }

    pub(super) fn install() {
        let class = formatter_class();
        methods!(class, {
            "init" => init, c"@16@0:8";
            "formatOptions" => format_options, c"Q16@0:8";
            "setFormatOptions:" => set_format_options, c"v24@0:8Q16";
            "timeZone" => time_zone, c"@16@0:8";
            "setTimeZone:" => set_time_zone, c"v24@0:8@16";
            "stringFromDate:" => string_from_date, c"@24@0:8@16";
            "dateFromString:" => date_from_string, c"@24@0:8@16"
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn formatter() -> Id {
            crate::bootstrap();
            let object = objc::object::create_instance(formatter_class(), 0);
            // SAFETY: a newly allocated instance of this class.
            unsafe { init(object, objc::sel::get("init")) }
        }

        fn text(value: Id) -> Vec<u8> {
            // SAFETY: an `NSString` this test made.
            unsafe { crate::string::bytes(value) }
        }

        #[test]
        fn the_default_format_writes_an_internet_date_time() {
            let formatter = formatter();
            // SAFETY: direct calls with the signatures installed above.
            unsafe {
                let when = crate::timer::date_since_1970(1_700_000_000.0);
                let written = string_from_date(formatter, objc::sel::get("stringFromDate:"), when);
                assert_eq!(text(written), b"2023-11-14T22:13:20Z");
                let parsed =
                    date_from_string(formatter, objc::sel::get("dateFromString:"), written);
                assert_eq!(
                    crate::timer::interval_since_1970(parsed),
                    Some(1_700_000_000.0)
                );
                assert!(
                    date_from_string(
                        formatter,
                        objc::sel::get("dateFromString:"),
                        crate::string::from_str("not a date")
                    )
                    .is_null()
                );
                objc::arc::release(formatter);
            }
        }

        /// The SDK's own numbers, spelled out: a guest passes these as
        /// literals, so the bits have to be the ones the SDK declares rather
        /// than an internally consistent sequence.
        #[test]
        fn the_option_bits_are_the_sdk_numbers() {
            assert_eq!(option::DAY, 1 << 4, "bit 3 is unused");
            assert_eq!(option::TIME, 1 << 5);
            assert_eq!(option::TIME_ZONE, 1 << 6);
            assert_eq!(option::DASH_SEPARATOR_IN_DATE, 1 << 8);
            assert_eq!(option::FRACTIONAL_SECONDS, 1 << 11);
            assert_eq!(option::FULL_DATE, 0x113);
            assert_eq!(option::FULL_TIME, 0x660);
            assert_eq!(option::INTERNET_DATE_TIME, 0x773);
        }

        /// `0x113` is a date and no time; `0x773` adds the zone; `0xf73` adds
        /// milliseconds. The old bit layout made `0x773` mean "full date with
        /// time" and dropped the day from `0x113`.
        #[test]
        fn the_sdk_masks_write_and_read_what_they_say() {
            let formatter = formatter();
            // SAFETY: direct calls with the signatures installed above.
            unsafe {
                let sel = objc::sel::get("setFormatOptions:");
                let when = crate::timer::date_since_1970(1_700_000_000.25);

                set_format_options(formatter, sel, 0x113);
                let written = string_from_date(formatter, objc::sel::get("stringFromDate:"), when);
                assert_eq!(text(written), b"2023-11-14");
                let parsed =
                    date_from_string(formatter, objc::sel::get("dateFromString:"), written);
                assert_eq!(
                    crate::timer::interval_since_1970(parsed),
                    Some(1_699_920_000.0)
                );

                set_format_options(formatter, sel, 0x773);
                let written = string_from_date(formatter, objc::sel::get("stringFromDate:"), when);
                assert_eq!(text(written), b"2023-11-14T22:13:20Z");

                set_format_options(formatter, sel, 0xf73);
                let written = string_from_date(formatter, objc::sel::get("stringFromDate:"), when);
                assert_eq!(text(written), b"2023-11-14T22:13:20.250Z");
                objc::arc::release(formatter);
            }
        }

        #[test]
        fn options_choose_separators_fraction_and_week_dates() {
            let formatter = formatter();
            // SAFETY: direct calls with the signatures installed above.
            unsafe {
                assert_eq!(
                    format_options(formatter, objc::sel::get("formatOptions")),
                    option::INTERNET_DATE_TIME
                );
                set_format_options(
                    formatter,
                    objc::sel::get("setFormatOptions:"),
                    option::INTERNET_DATE_TIME
                        | option::FRACTIONAL_SECONDS
                        | option::COLON_SEPARATOR_IN_TIME_ZONE,
                );
                let when = crate::timer::date_since_1970(1_700_000_000.25);
                let written = string_from_date(formatter, objc::sel::get("stringFromDate:"), when);
                assert_eq!(text(written), b"2023-11-14T22:13:20.250Z");

                set_format_options(
                    formatter,
                    objc::sel::get("setFormatOptions:"),
                    option::YEAR | option::WEEK_OF_YEAR | option::DAY,
                );
                let written = string_from_date(formatter, objc::sel::get("stringFromDate:"), when);
                assert_eq!(text(written), b"2023-W46-2");
                let parsed =
                    date_from_string(formatter, objc::sel::get("dateFromString:"), written);
                assert_eq!(
                    crate::timer::interval_since_1970(parsed),
                    Some(1_699_920_000.0)
                );
                objc::arc::release(formatter);
            }
        }
    }
}

/// `NSPersonNameComponents` and `NSPersonNameComponentsFormatter`.
mod person_name {
    use objc::class::Class;
    use objc::object::Id;
    use objc::sel::Sel;

    use crate::define::{class_methods, methods};

    /// `NSPersonNameComponentsFormatterStyle`, Apple's enum values.
    const STYLE_DEFAULT: i64 = 0;
    const STYLE_SHORT: i64 = 1;
    const STYLE_MEDIUM: i64 = 2;
    const STYLE_LONG: i64 = 3;
    const STYLE_ABBREVIATED: i64 = 4;

    /// `NSPersonNameComponentsFormatterOptions.phonetic`.
    const OPTION_PHONETIC: u64 = 1;

    #[derive(Clone, Default)]
    struct Components {
        name_prefix: String,
        given_name: String,
        middle_name: String,
        family_name: String,
        name_suffix: String,
        nickname: String,
        phonetic: Option<Box<Components>>,
    }

    #[derive(Default)]
    struct Format {
        style: i64,
        options: u64,
        uses_phonetic: bool,
    }

    fn components_class() -> &'static Class {
        crate::boxed::register::<Components>(c"NSPersonNameComponents", None)
    }

    fn formatter_class() -> &'static Class {
        let base = objc::class::lookup(c"NSFormatter").expect("declared by bootstrap");
        crate::boxed::register::<Format>(c"NSPersonNameComponentsFormatter", Some(base))
    }

    /// # Safety
    ///
    /// `object` must be null or an object this runtime allocated.
    unsafe fn components<'a>(object: Id) -> Option<&'a mut Components> {
        unsafe { crate::boxed::contents::<Components>(object, components_class()) }
    }

    /// # Safety
    ///
    /// `object` must be null or an object this runtime allocated.
    unsafe fn format<'a>(object: Id) -> Option<&'a mut Format> {
        unsafe { crate::boxed::contents::<Format>(object, formatter_class()) }
    }

    unsafe extern "C" fn components_init(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an instance of the class registered for `Components`.
        unsafe { crate::boxed::fill(receiver, Components::default()) };
        receiver
    }

    unsafe extern "C" fn copy_with_zone(receiver: Id, _sel: Sel, _zone: Id) -> Id {
        // SAFETY: a components object.
        let copy = unsafe { components(receiver) }.cloned().unwrap_or_default();
        crate::boxed::make(components_class(), copy)
    }

    fn text_of(value: Id) -> String {
        if value.is_null() {
            return String::new();
        }
        // SAFETY: an `NSString` by the setter's prototype.
        String::from_utf8_lossy(&unsafe { crate::string::bytes(value) }).into_owned()
    }

    fn autoreleased(text: &str) -> Id {
        objc::arc::autorelease(crate::string::from_str(text))
    }

    macro_rules! field {
        ($get:ident, $set:ident, $field:ident) => {
            unsafe extern "C" fn $get(receiver: Id, _sel: Sel) -> Id {
                // SAFETY: a components object.
                let text =
                    unsafe { components(receiver) }.map_or(String::new(), |c| c.$field.clone());
                autoreleased(&text)
            }
            unsafe extern "C" fn $set(receiver: Id, _sel: Sel, value: Id) {
                // SAFETY: a components object and an `NSString` or nil.
                if let Some(c) = unsafe { components(receiver) } {
                    c.$field = text_of(value);
                }
            }
        };
    }
    field!(name_prefix, set_name_prefix, name_prefix);
    field!(given_name, set_given_name, given_name);
    field!(middle_name, set_middle_name, middle_name);
    field!(family_name, set_family_name, family_name);
    field!(name_suffix, set_name_suffix, name_suffix);
    field!(nickname, set_nickname, nickname);

    unsafe extern "C" fn phonetic_representation(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: a components object.
        let Some(phonetic) =
            unsafe { components(receiver) }.and_then(|c| c.phonetic.as_deref().cloned())
        else {
            return std::ptr::null_mut();
        };
        objc::arc::autorelease(crate::boxed::make(components_class(), phonetic))
    }

    unsafe extern "C" fn set_phonetic_representation(receiver: Id, _sel: Sel, value: Id) {
        // Clone `value` before borrowing `receiver` mutably so self-assignment
        // (`value == receiver`) never produces aliasing `&mut Components`.
        let next = if value.is_null() {
            Some(None)
        } else {
            // SAFETY: checked non-null; `components` verifies the class.
            unsafe { components(value) }.map(|p| Some(Box::new(p.clone())))
        };
        let Some(next) = next else {
            return;
        };
        // SAFETY: `components` verifies `receiver`'s class.
        if let Some(c) = unsafe { components(receiver) } {
            c.phonetic = next;
        }
    }

    unsafe extern "C" fn formatter_init(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an instance of the class registered for `Format`.
        unsafe { crate::boxed::fill(receiver, Format::default()) };
        receiver
    }

    unsafe extern "C" fn style(receiver: Id, _sel: Sel) -> i64 {
        unsafe { format(receiver) }.map_or(STYLE_DEFAULT, |f| f.style)
    }

    unsafe extern "C" fn set_style(receiver: Id, _sel: Sel, value: i64) {
        if let Some(f) = unsafe { format(receiver) } {
            f.style = value;
        }
    }

    unsafe extern "C" fn options(receiver: Id, _sel: Sel) -> u64 {
        unsafe { format(receiver) }.map_or(0, |f| f.options)
    }

    unsafe extern "C" fn set_options(receiver: Id, _sel: Sel, value: u64) {
        if let Some(f) = unsafe { format(receiver) } {
            f.options = value;
        }
    }

    unsafe extern "C" fn uses_phonetic(receiver: Id, _sel: Sel) -> u8 {
        u8::from(unsafe { format(receiver) }.is_some_and(|f| f.uses_phonetic))
    }

    unsafe extern "C" fn set_uses_phonetic(receiver: Id, _sel: Sel, value: u8) {
        if let Some(f) = unsafe { format(receiver) } {
            f.uses_phonetic = value != 0;
        }
    }

    fn initial(name: &str) -> String {
        match name.chars().next() {
            Some(c) => format!("{c}."),
            None => String::new(),
        }
    }

    fn join(parts: &[&str]) -> String {
        parts
            .iter()
            .filter(|part| !part.is_empty())
            .copied()
            .collect::<Vec<_>>()
            .join(" ")
    }

    /// FIXME (ACCURACY): name order and locale-dependent particle handling are
    /// not modeled; the English order is used for every locale.
    fn render(c: &Components, style: i64) -> String {
        let (prefix, suffix, given, middle, family) = match style {
            STYLE_SHORT => (
                "",
                "",
                initial(&c.given_name),
                String::new(),
                c.family_name.clone(),
            ),
            STYLE_MEDIUM => (
                "",
                "",
                c.given_name.clone(),
                initial(&c.middle_name),
                c.family_name.clone(),
            ),
            STYLE_LONG => (
                c.name_prefix.as_str(),
                c.name_suffix.as_str(),
                c.given_name.clone(),
                c.middle_name.clone(),
                c.family_name.clone(),
            ),
            STYLE_ABBREVIATED => (
                "",
                "",
                initial(&c.given_name),
                String::new(),
                initial(&c.family_name),
            ),
            _ => (
                "",
                "",
                c.given_name.clone(),
                String::new(),
                c.family_name.clone(),
            ),
        };
        join(&[prefix, &given, &middle, &family, suffix])
    }

    unsafe extern "C" fn string_from_components(receiver: Id, _sel: Sel, value: Id) -> Id {
        // SAFETY: a formatter and a components object.
        let (Some(f), Some(c)) = (unsafe { format(receiver) }, unsafe { components(value) }) else {
            return std::ptr::null_mut();
        };
        let c = if (f.options & OPTION_PHONETIC != 0 || f.uses_phonetic) && c.phonetic.is_some() {
            c.phonetic.as_deref().expect("checked above")
        } else {
            c
        };
        autoreleased(&render(c, f.style))
    }

    unsafe extern "C" fn annotated_string_from_components(receiver: Id, sel: Sel, value: Id) -> Id {
        // SAFETY: the same prototype as `-stringFromPersonNameComponents:`.
        unsafe { string_from_components(receiver, sel, value) }
    }

    unsafe extern "C" fn components_from_string(_receiver: Id, _sel: Sel, value: Id) -> Id {
        if value.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: an `NSString`.
        let words: Vec<String> = String::from_utf8_lossy(&unsafe { crate::string::bytes(value) })
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let mut c = Components::default();
        match words.len() {
            0 => return std::ptr::null_mut(),
            1 => c.given_name = words[0].clone(),
            _ => {
                c.given_name = words[0].clone();
                c.middle_name = words[1..words.len() - 1].join(" ");
                c.family_name = words[words.len() - 1].clone();
            }
        }
        objc::arc::autorelease(crate::boxed::make(components_class(), c))
    }

    unsafe extern "C" fn localized_string(
        _class: Id,
        _sel: Sel,
        value: Id,
        style: i64,
        options: u64,
    ) -> Id {
        // SAFETY: a components object.
        let Some(c) = (unsafe { components(value) }) else {
            return std::ptr::null_mut();
        };
        let c = if options & OPTION_PHONETIC != 0 && c.phonetic.is_some() {
            c.phonetic.as_deref().expect("checked above")
        } else {
            c
        };
        autoreleased(&render(c, style))
    }

    pub(super) fn install() {
        let components = components_class();
        methods!(components, {
            "init" => components_init, c"@16@0:8";
            "copyWithZone:" => copy_with_zone, c"@24@0:8@16";
            "namePrefix" => name_prefix, c"@16@0:8";
            "setNamePrefix:" => set_name_prefix, c"v24@0:8@16";
            "givenName" => given_name, c"@16@0:8";
            "setGivenName:" => set_given_name, c"v24@0:8@16";
            "middleName" => middle_name, c"@16@0:8";
            "setMiddleName:" => set_middle_name, c"v24@0:8@16";
            "familyName" => family_name, c"@16@0:8";
            "setFamilyName:" => set_family_name, c"v24@0:8@16";
            "nameSuffix" => name_suffix, c"@16@0:8";
            "setNameSuffix:" => set_name_suffix, c"v24@0:8@16";
            "nickname" => nickname, c"@16@0:8";
            "setNickname:" => set_nickname, c"v24@0:8@16";
            "phoneticRepresentation" => phonetic_representation, c"@16@0:8";
            "setPhoneticRepresentation:" => set_phonetic_representation, c"v24@0:8@16";
        });
        let formatter = formatter_class();
        class_methods!(formatter, {
            "localizedStringFromPersonNameComponents:style:options:" => localized_string, c"@40@0:8@16q24Q32";
        });
        methods!(formatter, {
            "init" => formatter_init, c"@16@0:8";
            "style" => style, c"q16@0:8";
            "setStyle:" => set_style, c"v24@0:8q16";
            "options" => options, c"Q16@0:8";
            "setOptions:" => set_options, c"v24@0:8Q16";
            "usesPhoneticRepresentation" => uses_phonetic, c"c16@0:8";
            "setUsesPhoneticRepresentation:" => set_uses_phonetic, c"v20@0:8c16";
            "stringFromPersonNameComponents:" => string_from_components, c"@24@0:8@16";
            "annotatedStringFromPersonNameComponents:" => annotated_string_from_components, c"@24@0:8@16";
            "personNameComponentsFromString:" => components_from_string, c"@24@0:8@16";
        });
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn new_components() -> Id {
            crate::bootstrap();
            let object = objc::object::create_instance(components_class(), 0);
            // SAFETY: an instance of the class registered for `Components`.
            unsafe { components_init(object, objc::sel::get("init")) }
        }

        fn new_formatter() -> Id {
            crate::bootstrap();
            let object = objc::object::create_instance(formatter_class(), 0);
            // SAFETY: an instance of the class registered for `Format`.
            unsafe { formatter_init(object, objc::sel::get("init")) }
        }

        fn text(value: Id) -> String {
            // SAFETY: an `NSString` this test made.
            String::from_utf8_lossy(&unsafe { crate::string::bytes(value) }).into_owned()
        }

        #[test]
        fn components_round_trip_their_fields() {
            let c = new_components();
            let prefix = crate::string::from_str("Dr.");
            let given = crate::string::from_str("John");
            let middle = crate::string::from_str("Michael");
            let family = crate::string::from_str("Appleseed");
            let suffix = crate::string::from_str("Jr.");
            let nick = crate::string::from_str("Jack");
            // SAFETY: a components object and `NSString`s.
            unsafe {
                set_name_prefix(c, objc::sel::get("setNamePrefix:"), prefix);
                set_given_name(c, objc::sel::get("setGivenName:"), given);
                set_middle_name(c, objc::sel::get("setMiddleName:"), middle);
                set_family_name(c, objc::sel::get("setFamilyName:"), family);
                set_name_suffix(c, objc::sel::get("setNameSuffix:"), suffix);
                set_nickname(c, objc::sel::get("setNickname:"), nick);
                assert_eq!(text(name_prefix(c, objc::sel::get("namePrefix"))), "Dr.");
                assert_eq!(text(given_name(c, objc::sel::get("givenName"))), "John");
                assert_eq!(
                    text(middle_name(c, objc::sel::get("middleName"))),
                    "Michael"
                );
                assert_eq!(
                    text(family_name(c, objc::sel::get("familyName"))),
                    "Appleseed"
                );
                assert_eq!(text(name_suffix(c, objc::sel::get("nameSuffix"))), "Jr.");
                assert_eq!(text(nickname(c, objc::sel::get("nickname"))), "Jack");
                let copy = copy_with_zone(c, objc::sel::get("copyWithZone:"), std::ptr::null_mut());
                assert_eq!(text(given_name(copy, objc::sel::get("givenName"))), "John");
                objc::arc::release(copy);
            }
            for s in [prefix, given, middle, family, suffix, nick] {
                objc::arc::release(s);
            }
            objc::arc::release(c);
        }

        #[test]
        fn formatter_renders_each_style_and_parses_a_name() {
            let c = new_components();
            let f = new_formatter();
            let name = crate::string::from_str("John Michael Appleseed");
            let prefix = crate::string::from_str("Dr.");
            // SAFETY: a components object, a formatter, and `NSString`s.
            unsafe {
                let sel = objc::sel::get("personNameComponentsFromString:");
                let parsed = components_from_string(std::ptr::null_mut(), sel, name);
                let get = objc::sel::get("givenName");
                assert_eq!(text(given_name(parsed, get)), "John");
                assert_eq!(text(middle_name(parsed, get)), "Michael");
                assert_eq!(text(family_name(parsed, get)), "Appleseed");

                set_given_name(c, objc::sel::get("setGivenName:"), given_name(parsed, get));
                set_middle_name(
                    c,
                    objc::sel::get("setMiddleName:"),
                    middle_name(parsed, get),
                );
                set_family_name(
                    c,
                    objc::sel::get("setFamilyName:"),
                    family_name(parsed, get),
                );
                set_name_prefix(c, objc::sel::get("setNamePrefix:"), prefix);

                let render = objc::sel::get("stringFromPersonNameComponents:");
                let set_style_sel = objc::sel::get("setStyle:");
                for (style, expected) in [
                    (STYLE_DEFAULT, "John Appleseed"),
                    (STYLE_SHORT, "J. Appleseed"),
                    (STYLE_MEDIUM, "John M. Appleseed"),
                    (STYLE_LONG, "Dr. John Michael Appleseed"),
                    (STYLE_ABBREVIATED, "J. A."),
                ] {
                    set_style(f, set_style_sel, style);
                    assert_eq!(text(string_from_components(f, render, c)), expected);
                }
            }
            objc::arc::release(prefix);
            objc::arc::release(name);
            objc::arc::release(f);
            objc::arc::release(c);
        }

        #[test]
        fn phonetic_option_selects_the_phonetic_representation() {
            let c = new_components();
            let phonetic = new_components();
            let f = new_formatter();
            let given = crate::string::from_str("John");
            let family = crate::string::from_str("Appleseed");
            let yomi = crate::string::from_str("Yamada");
            // SAFETY: components objects, a formatter, and `NSString`s.
            unsafe {
                set_given_name(c, objc::sel::get("setGivenName:"), given);
                set_family_name(c, objc::sel::get("setFamilyName:"), family);
                set_family_name(phonetic, objc::sel::get("setFamilyName:"), yomi);
                set_phonetic_representation(
                    c,
                    objc::sel::get("setPhoneticRepresentation:"),
                    phonetic,
                );
                let render = objc::sel::get("stringFromPersonNameComponents:");
                let get_options = objc::sel::get("options");
                let set_options_sel = objc::sel::get("setOptions:");
                assert_eq!(options(f, get_options), 0);
                assert_eq!(text(string_from_components(f, render, c)), "John Appleseed");
                set_options(f, set_options_sel, OPTION_PHONETIC);
                assert_eq!(text(string_from_components(f, render, c)), "Yamada");
                let string = localized_string(
                    formatter_class() as *const Class as Id,
                    objc::sel::get("localizedStringFromPersonNameComponents:style:options:"),
                    c,
                    STYLE_DEFAULT,
                    OPTION_PHONETIC,
                );
                assert_eq!(text(string), "Yamada");
                // Self-assignment must snapshot without aliasing UB, and nil clears.
                set_phonetic_representation(c, objc::sel::get("setPhoneticRepresentation:"), c);
                assert!(
                    !phonetic_representation(c, objc::sel::get("phoneticRepresentation")).is_null()
                );
                assert_eq!(text(string_from_components(f, render, c)), "John Appleseed");
                set_phonetic_representation(
                    c,
                    objc::sel::get("setPhoneticRepresentation:"),
                    std::ptr::null_mut(),
                );
                assert!(
                    phonetic_representation(c, objc::sel::get("phoneticRepresentation")).is_null()
                );
                assert_eq!(text(string_from_components(f, render, c)), "John Appleseed");
            }
            for s in [given, family, yomi] {
                objc::arc::release(s);
            }
            objc::arc::release(f);
            objc::arc::release(phonetic);
            objc::arc::release(c);
        }
    }
}

/// Register the classes, so that a guest binding `_OBJC_CLASS_$_NSCalendar`
/// gets the same class this module allocates from.
pub fn install() {
    number_class();
    date_class();
    calendar_class();
    objc_api::install();
    number_api::install();
    iso8601::install();
    person_name::install();
}

/// The C entry points, and the property keys that go with them.
pub mod cf {
    #![allow(non_snake_case)]

    use corefoundation::base::{CFIndex, CFTypeRef};
    use objc::object::Id;

    use super::{Calendar, DateFormat, MONTHS, Number, NumberFormat, ParseTarget, WEEKDAYS};

    /// `CFNumberFormatterRef CFNumberFormatterCreate(CFAllocatorRef,
    /// CFLocaleRef, CFNumberFormatterStyle)`
    ///
    /// Explicit locales outside the modeled US formats are rejected.
    pub(super) unsafe extern "C" fn CFNumberFormatterCreate(
        _allocator: CFTypeRef,
        locale: CFTypeRef,
        style: corefoundation::base::CFIndex,
    ) -> CFTypeRef {
        if !unsafe { super::supported_number_locale(locale as Id) } {
            return std::ptr::null();
        }
        super::make(
            super::number_class(),
            NumberFormat {
                style: i32::try_from(style).unwrap_or(style as i32),
                ..Default::default()
            },
        )
    }

    /// `CFTypeID CFNumberFormatterGetTypeID(void)`
    pub(super) unsafe extern "C" fn CFNumberFormatterGetTypeID() -> corefoundation::base::CFTypeID {
        corefoundation::base::type_id_of(super::number_class())
    }

    /// `void CFNumberFormatterSetProperty(CFNumberFormatterRef, CFStringRef key,
    /// CFTypeRef value)`
    ///
    /// Honours the currency symbol, the separators, the grouping and the
    /// fraction digits. Any other key is ignored rather than refused - a
    /// formatter setting this tree does not model is a difference in the output,
    /// not a reason to stop the guest.
    ///
    /// # Safety
    ///
    /// Each argument is null or an object this runtime allocated.
    unsafe extern "C" fn CFNumberFormatterSetProperty(
        formatter: CFTypeRef,
        key: CFTypeRef,
        value: CFTypeRef,
    ) {
        /// What one property sets, read out of the guest's objects first.
        enum Update {
            CurrencySymbol(Option<String>),
            DecimalSeparator(Option<String>),
            GroupingSeparator(Option<String>),
            UsesGroupingSeparator(bool),
            GroupingSize(Option<usize>),
            MaximumFractionDigits(Option<usize>),
            MinimumFractionDigits(Option<usize>),
        }

        // SAFETY: as above - an `NSString` or nil.
        let key = unsafe { crate::string::bytes(key as Id) };
        // SAFETY: as above - an `NSString` or nil.
        let text = || String::from_utf8(unsafe { crate::string::bytes(value as Id) }).ok();
        // SAFETY: as above - a `CFNumber` or nil for the digit keys.
        let digits = || {
            unsafe { corefoundation::collections::number(value) }
                .and_then(|n| usize::try_from(n.as_i64()).ok())
        };
        // Every one of these sends a message to a guest object, so the value is
        // read before the formatter is borrowed: a callback that reaches this
        // formatter must not find it borrowed by the call that is running.
        let update = match std::str::from_utf8(&key) {
            Ok(CURRENCY_SYMBOL) => Update::CurrencySymbol(text()),
            Ok(DECIMAL_SEPARATOR) => Update::DecimalSeparator(text().filter(|s| !s.is_empty())),
            Ok(GROUPING_SEPARATOR) => Update::GroupingSeparator(text().filter(|s| !s.is_empty())),
            Ok(USE_GROUPING_SEPARATOR) => Update::UsesGroupingSeparator(
                // SAFETY: as above - a `CFNumber` or nil.
                unsafe { corefoundation::collections::number(value) }
                    .is_some_and(|n| n.as_i64() != 0),
            ),
            Ok(GROUPING_SIZE) => Update::GroupingSize(digits()),
            Ok(MAX_FRACTION_DIGITS) => Update::MaximumFractionDigits(digits()),
            Ok(MIN_FRACTION_DIGITS) => Update::MinimumFractionDigits(digits()),
            _ => return,
        };
        let Some(format) =
            (unsafe { super::contents::<NumberFormat>(formatter, super::number_class()) })
        else {
            return;
        };
        match update {
            Update::CurrencySymbol(symbol) => format.currency_symbol = symbol,
            Update::DecimalSeparator(separator) => format.settings.decimal_separator = separator,
            Update::GroupingSeparator(separator) => format.settings.grouping_separator = separator,
            Update::UsesGroupingSeparator(on) => format.settings.uses_grouping_separator = Some(on),
            Update::GroupingSize(size) => format.settings.grouping_size = size,
            Update::MaximumFractionDigits(maximum) => {
                format.settings.maximum_fraction_digits = maximum;
            }
            Update::MinimumFractionDigits(minimum) => {
                format.settings.minimum_fraction_digits = minimum;
            }
        }
    }

    /// `CFTypeRef CFNumberFormatterCopyProperty(CFNumberFormatterRef,
    /// CFStringRef key)`
    ///
    /// The properties this formatter models; null for the rest, as for a key
    /// the formatter has no value for.
    ///
    /// # Safety
    ///
    /// Each argument is null or an object this runtime allocated.
    unsafe extern "C" fn CFNumberFormatterCopyProperty(
        formatter: CFTypeRef,
        key: CFTypeRef,
    ) -> CFTypeRef {
        // SAFETY: as above - a formatter this runtime made, or null.
        let Some(format) =
            (unsafe { super::settings_of::<NumberFormat>(formatter, super::number_class()) })
        else {
            return std::ptr::null();
        };
        // SAFETY: as above - an `NSString` or nil.
        let key = unsafe { crate::string::bytes(key as Id) };
        match std::str::from_utf8(&key) {
            Ok(GROUPING_SIZE) => corefoundation::collections::new_number(
                corefoundation::collections::Number::Integer(format.grouping_size() as i64),
            ),
            Ok(MAX_FRACTION_DIGITS) => corefoundation::collections::new_number(
                corefoundation::collections::Number::Integer(
                    format.maximum_fraction_digits() as i64
                ),
            ),
            Ok(MIN_FRACTION_DIGITS) => corefoundation::collections::new_number(
                corefoundation::collections::Number::Integer(
                    format.minimum_fraction_digits() as i64
                ),
            ),
            Ok(CURRENCY_SYMBOL) => format
                .currency_symbol
                .as_deref()
                .map_or(std::ptr::null(), |symbol| {
                    crate::string::from_str(symbol) as CFTypeRef
                }),
            Ok(DECIMAL_SEPARATOR) => {
                crate::string::from_str(format.decimal_separator()) as CFTypeRef
            }
            Ok(GROUPING_SEPARATOR) => {
                crate::string::from_str(format.grouping_separator()) as CFTypeRef
            }
            Ok(USE_GROUPING_SEPARATOR) => {
                corefoundation::collections::boolean(format.uses_grouping_separator())
            }
            _ => std::ptr::null(),
        }
    }

    /// `CFStringRef CFNumberFormatterCreateStringWithNumber(CFAllocatorRef,
    /// CFNumberFormatterRef, CFNumberRef)`
    ///
    /// # Safety
    ///
    /// Each argument is null or an object this runtime allocated.
    unsafe extern "C" fn CFNumberFormatterCreateStringWithNumber(
        _allocator: CFTypeRef,
        formatter: CFTypeRef,
        number: CFTypeRef,
    ) -> CFTypeRef {
        // SAFETY: as above - a `CFNumber` or nil.
        let Some(value) = (unsafe { corefoundation::collections::number(number) }) else {
            return std::ptr::null();
        };
        // SAFETY: as above - a formatter this runtime made, or null.
        let Some(format) =
            (unsafe { super::settings_of::<NumberFormat>(formatter, super::number_class()) })
        else {
            return std::ptr::null();
        };
        crate::string::from_str(&format.format_value(value.as_f64(), !value.is_float()))
            as CFTypeRef
    }

    /// `CFStringRef CFNumberFormatterCreateStringWithValue(CFAllocatorRef,
    /// CFNumberFormatterRef, CFNumberType, const void *valuePtr)`
    ///
    /// The value is read according to `kind`, which is the whole interface: the
    /// caller passes a pointer to a `double` or an `int` and says which.
    ///
    /// # Safety
    ///
    /// `value` points to a live value of the width `kind` names.
    unsafe extern "C" fn CFNumberFormatterCreateStringWithValue(
        _allocator: CFTypeRef,
        formatter: CFTypeRef,
        kind: corefoundation::base::CFIndex,
        value: *const std::ffi::c_void,
    ) -> CFTypeRef {
        let Some((width, is_float)) = corefoundation::collections::number_shape(kind) else {
            return std::ptr::null();
        };
        if value.is_null() {
            return std::ptr::null();
        }
        let mut bytes = [0u8; 8];
        // SAFETY: the caller states `value` is a live value of this width, and
        // `number_shape` answers at most eight bytes.
        unsafe { std::ptr::copy_nonoverlapping(value as *const u8, bytes.as_mut_ptr(), width) };
        let number = match (is_float, width) {
            (true, 4) => f32::from_le_bytes(bytes[..4].try_into().unwrap()) as f64,
            (true, _) => f64::from_le_bytes(bytes),
            // Sign-extended from its own width, so a negative `int` is a
            // negative number rather than a very large positive one.
            (false, _) => {
                let raw = i64::from_le_bytes(bytes);
                let shift = 64 - width * 8;
                ((raw << shift) >> shift) as f64
            }
        };
        // SAFETY: as above - a formatter this runtime made, or null.
        let Some(format) =
            (unsafe { super::settings_of::<NumberFormat>(formatter, super::number_class()) })
        else {
            return std::ptr::null();
        };
        crate::string::from_str(&format.format_value(number, !is_float)) as CFTypeRef
    }

    /// Zero the consumed length while keeping the starting location, which is
    /// what a failed parse reports through `rangep`.
    unsafe fn clear_range(rangep: *mut corefoundation::api::CFRange, location: CFIndex) {
        if !rangep.is_null() {
            // SAFETY: the caller supplies a live `CFRange` out-parameter.
            unsafe {
                (*rangep).location = location;
                (*rangep).length = 0;
            }
        }
    }

    /// A string's UTF-16 code units, which is the unit `CFRange` counts.
    unsafe fn string_units(string: CFTypeRef) -> Option<Vec<u16>> {
        if string.is_null() {
            return None;
        }
        // SAFETY: the caller passes a live string or null.
        if let Some(text) = unsafe { corefoundation::string::as_string(string) } {
            return Some(text.units());
        }
        // A guest `NSString` subclass, asked through its own interface.
        let bytes = unsafe { crate::string::bytes(string as Id) };
        Some(String::from_utf8_lossy(&bytes).encode_utf16().collect())
    }

    /// Parse `string` using `formatter`, updating `rangep` to the consumed
    /// substring. `rangep` is an input/output parameter: NULL means the whole
    /// string, and any other pointer restricts the parse to its range.
    unsafe fn parse_number_from_string(
        formatter: CFTypeRef,
        string: CFTypeRef,
        rangep: *mut corefoundation::api::CFRange,
        target: ParseTarget,
    ) -> Option<Number> {
        let input_location = match rangep.is_null() {
            true => 0,
            false => unsafe { (*rangep).location },
        };
        let Some(format) =
            (unsafe { super::settings_of::<NumberFormat>(formatter, super::number_class()) })
        else {
            unsafe { clear_range(rangep, input_location) };
            return None;
        };
        let Some(units) = (unsafe { string_units(string) }) else {
            unsafe { clear_range(rangep, input_location) };
            return None;
        };
        let (start, end) = if rangep.is_null() {
            (0, units.len())
        } else {
            let range = unsafe { *rangep };
            let Some(start) = usize::try_from(range.location).ok() else {
                unsafe { clear_range(rangep, input_location) };
                return None;
            };
            let Some(length) = usize::try_from(range.length).ok() else {
                unsafe { clear_range(rangep, input_location) };
                return None;
            };
            let Some(end) = start.checked_add(length) else {
                unsafe { clear_range(rangep, input_location) };
                return None;
            };
            if end > units.len() {
                unsafe { clear_range(rangep, input_location) };
                return None;
            }
            (start, end)
        };
        let text = String::from_utf16_lossy(&units[start..end]);
        let Some((value, consumed)) = format.parse_as(&text, target) else {
            unsafe { clear_range(rangep, input_location) };
            return None;
        };
        if !rangep.is_null() {
            // SAFETY: as above - a live out-parameter.
            unsafe {
                (*rangep).location = input_location;
                (*rangep).length = consumed as CFIndex;
            }
        }
        Some(value)
    }

    /// `CFNumberRef CFNumberFormatterCreateNumberFromString(CFAllocatorRef,
    /// CFNumberFormatterRef, CFStringRef, CFRange *, CFOptionFlags)`
    ///
    /// Parses a number in the formatter's style and separators, honouring
    /// `kCFNumberFormatterParseIntegersOnly` (bit 0). The returned number is
    /// owned by the caller.
    pub(super) unsafe extern "C" fn CFNumberFormatterCreateNumberFromString(
        _allocator: CFTypeRef,
        formatter: CFTypeRef,
        string: CFTypeRef,
        rangep: *mut corefoundation::api::CFRange,
        options: u64,
    ) -> CFTypeRef {
        const PARSE_INTEGERS_ONLY: u64 = 1;
        let target = ParseTarget::number(options & PARSE_INTEGERS_ONLY != 0);
        let Some(value) = (unsafe { parse_number_from_string(formatter, string, rangep, target) })
        else {
            return std::ptr::null();
        };
        corefoundation::collections::new_number(value)
    }

    /// Write `value` into `out` according to `kind`, answering whether the
    /// conversion succeeded. Nothing is written when it did not.
    ///
    /// A floating-point destination takes any value: the conversion is the
    /// rounding to that width, so a `Float32` of `0.1` is a successful read of
    /// `0.1` and not a lossy one. An integer destination takes only a whole
    /// number that fits its width - a fractional part or an overflow is a
    /// conversion that did not happen, and writing the truncated bytes anyway
    /// would hand the caller a number the string never said.
    fn write_number(value: Number, kind: CFIndex, out: *mut std::ffi::c_void) -> bool {
        let (Some((width, is_float)), false) = (
            corefoundation::collections::number_shape(kind),
            out.is_null(),
        ) else {
            return false;
        };
        let mut bytes = [0u8; 8];
        if is_float {
            let value = value.as_f64();
            if !value.is_finite() {
                return false;
            }
            match width {
                4 => {
                    let rounded = value as f32;
                    if !rounded.is_finite() {
                        return false;
                    }
                    bytes[..4].copy_from_slice(&rounded.to_le_bytes());
                }
                _ => bytes = value.to_le_bytes(),
            }
        } else {
            let Number::Integer(v) = value else {
                return false;
            };
            let shift = 64 - width * 8;
            let fits = width == 8 || ((v << shift) >> shift) == v;
            if !fits {
                return false;
            }
            bytes = v.to_le_bytes();
        }
        // SAFETY: the caller says `out` has room for a value of this width.
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), out as *mut u8, width) };
        true
    }

    /// `Boolean CFNumberFormatterGetValueFromString(CFNumberFormatterRef,
    /// CFStringRef, CFRange *, CFNumberType, void *)`
    pub(super) unsafe extern "C" fn CFNumberFormatterGetValueFromString(
        formatter: CFTypeRef,
        string: CFTypeRef,
        rangep: *mut corefoundation::api::CFRange,
        kind: CFIndex,
        out: *mut std::ffi::c_void,
    ) -> u8 {
        let mut range = if rangep.is_null() {
            corefoundation::api::CFRange {
                location: 0,
                length: 0,
            }
        } else {
            unsafe { *rangep }
        };
        let location = range.location;
        let target = match corefoundation::collections::number_shape(kind) {
            Some((_, true)) if !out.is_null() => ParseTarget::Number,
            Some((_, false)) if !out.is_null() => ParseTarget::ExactInteger,
            _ => {
                unsafe { clear_range(rangep, location) };
                return 0;
            }
        };
        let parsed_range = if rangep.is_null() {
            std::ptr::null_mut()
        } else {
            &mut range
        };
        let Some(value) =
            (unsafe { parse_number_from_string(formatter, string, parsed_range, target) })
        else {
            unsafe { clear_range(rangep, location) };
            return 0;
        };
        if !write_number(value, kind, out) {
            unsafe { clear_range(rangep, location) };
            return 0;
        }
        if !rangep.is_null() {
            unsafe { *rangep = range };
        }
        1
    }

    /// `CFDateFormatterRef CFDateFormatterCreate(CFAllocatorRef, CFLocaleRef,
    /// CFDateFormatterStyle dateStyle, CFDateFormatterStyle timeStyle)`
    unsafe extern "C" fn CFDateFormatterCreate(
        _allocator: CFTypeRef,
        _locale: CFTypeRef,
        date: CFIndex,
        time: CFIndex,
    ) -> CFTypeRef {
        super::make(
            super::date_class(),
            DateFormat::styled(
                i32::try_from(date).unwrap_or(date as i32),
                i32::try_from(time).unwrap_or(time as i32),
            ),
        )
    }

    /// `CFStringRef CFDateFormatterGetFormat(CFDateFormatterRef)`
    ///
    /// A `Get`, so the caller does not own it: the pattern is autoreleased rather
    /// than handed over, because a caller that does not release it must not leak
    /// and one that does must not over-release.
    ///
    /// # Safety
    ///
    /// `formatter` is null or an object this runtime allocated.
    unsafe extern "C" fn CFDateFormatterGetFormat(formatter: CFTypeRef) -> CFTypeRef {
        let Some(format) =
            (unsafe { super::contents::<DateFormat>(formatter, super::date_class()) })
        else {
            return std::ptr::null();
        };
        let pattern = crate::string::from_str(&format.pattern()) as CFTypeRef;
        // SAFETY: a fresh object this call owns.
        unsafe { corefoundation::api::CFAutorelease(pattern) }
    }

    /// `CFStringRef CFDateFormatterCreateStringWithDate(CFAllocatorRef,
    /// CFDateFormatterRef, CFDateRef)`
    ///
    /// # Safety
    ///
    /// Each argument is null or an object this runtime allocated.
    unsafe extern "C" fn CFDateFormatterCreateStringWithDate(
        _allocator: CFTypeRef,
        formatter: CFTypeRef,
        date: CFTypeRef,
    ) -> CFTypeRef {
        let Some(format) =
            (unsafe { super::contents::<DateFormat>(formatter, super::date_class()) })
        else {
            return std::ptr::null();
        };
        let Some(when) = crate::timer::interval_since_1970(date as Id) else {
            return std::ptr::null();
        };
        crate::string::from_str(&format.format(when)) as CFTypeRef
    }

    /// `CFStringRef CFDateFormatterCreateStringWithAbsoluteTime(CFAllocatorRef,
    /// CFDateFormatterRef, CFAbsoluteTime)`
    ///
    /// # Safety
    ///
    /// `formatter` is null or an object this runtime allocated.
    unsafe extern "C" fn CFDateFormatterCreateStringWithAbsoluteTime(
        _allocator: CFTypeRef,
        formatter: CFTypeRef,
        at: f64,
    ) -> CFTypeRef {
        let Some(format) =
            (unsafe { super::contents::<DateFormat>(formatter, super::date_class()) })
        else {
            return std::ptr::null();
        };
        let when = at + crate::timer::UNIX_TO_REFERENCE;
        crate::string::from_str(&format.format(when)) as CFTypeRef
    }

    /// `void CFDateFormatterSetFormat(CFDateFormatterRef, CFStringRef)`
    ///
    /// # Safety
    ///
    /// Each argument is null or an object this runtime allocated.
    unsafe extern "C" fn CFDateFormatterSetFormat(formatter: CFTypeRef, pattern: CFTypeRef) {
        let Some(format) =
            (unsafe { super::contents::<DateFormat>(formatter, super::date_class()) })
        else {
            return;
        };
        format.pattern = (!pattern.is_null()).then(|| {
            String::from_utf8_lossy(&unsafe { crate::string::bytes(pattern as Id) }).into_owned()
        });
    }

    /// `CFTypeRef CFDateFormatterCopyProperty(CFDateFormatterRef,
    /// CFDateFormatterKey)`
    ///
    /// The month, weekday and half-day names, and nil for everything else -
    /// including *all* of them when the locale is not an English one, which is
    /// the whole point: see this module's note.
    ///
    /// # Safety
    ///
    /// Each argument is null or an object this runtime allocated.
    unsafe extern "C" fn CFDateFormatterCopyProperty(
        formatter: CFTypeRef,
        key: CFTypeRef,
    ) -> CFTypeRef {
        if unsafe { super::contents::<DateFormat>(formatter, super::date_class()) }.is_none() {
            return std::ptr::null();
        }
        if !crate::locale::is_english() {
            return std::ptr::null();
        }
        // SAFETY: as above - an `NSString` or nil.
        let key = unsafe { crate::string::bytes(key as Id) };
        let Ok(key) = std::str::from_utf8(&key) else {
            return std::ptr::null();
        };
        // The standalone symbols are the form a name is written in on its own
        // rather than inside a date. In English they are the same words, so they
        // answer from the same table.
        let names: Vec<&str> = match key {
            MONTH_SYMBOLS | STANDALONE_MONTH_SYMBOLS => {
                MONTHS.iter().map(|(long, _)| *long).collect()
            }
            SHORT_MONTH_SYMBOLS | SHORT_STANDALONE_MONTH_SYMBOLS => {
                MONTHS.iter().map(|(_, short)| *short).collect()
            }
            WEEKDAY_SYMBOLS | STANDALONE_WEEKDAY_SYMBOLS => {
                WEEKDAYS.iter().map(|(long, _)| *long).collect()
            }
            SHORT_WEEKDAY_SYMBOLS | SHORT_STANDALONE_WEEKDAY_SYMBOLS => {
                WEEKDAYS.iter().map(|(_, short)| *short).collect()
            }
            // The narrow forms, which in English are each name's first letter.
            VERY_SHORT_MONTH_SYMBOLS | VERY_SHORT_STANDALONE_MONTH_SYMBOLS => {
                MONTHS.iter().map(|(long, _)| &long[..1]).collect()
            }
            VERY_SHORT_WEEKDAY_SYMBOLS | VERY_SHORT_STANDALONE_WEEKDAY_SYMBOLS => {
                WEEKDAYS.iter().map(|(long, _)| &long[..1]).collect()
            }
            AM_SYMBOL => return crate::string::from_str("AM") as CFTypeRef,
            PM_SYMBOL => return crate::string::from_str("PM") as CFTypeRef,
            _ => return std::ptr::null(),
        };
        let strings: Vec<CFTypeRef> = names
            .iter()
            .map(|name| crate::string::from_str(name) as CFTypeRef)
            .collect();
        let array = corefoundation::collections::new_array(
            &strings,
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        );
        for string in strings {
            // The array retained each; these are this call's own references.
            // SAFETY: a live object made immediately above.
            unsafe { corefoundation::api::CFRelease(string) };
        }
        array
    }

    /// `CFCalendarRef CFCalendarCopyCurrent(void)`
    unsafe extern "C" fn CFCalendarCopyCurrent() -> CFTypeRef {
        super::make(
            super::calendar_class(),
            Calendar {
                first_weekday: super::first_weekday(&crate::locale::country_code()),
                identifier: corefoundation::string::from_bytes(b"gregorian", false),
                timezone: unsafe { corefoundation::timezone::copy_system() },
            },
        )
    }

    /// `CFCalendarRef CFCalendarCreateWithIdentifier(CFAllocatorRef,
    /// CFCalendarIdentifier)`
    ///
    /// Only the Gregorian calendar, and ISO 8601 which is the same arithmetic
    /// with a different week rule. The rest are refused by name rather than
    /// served with Gregorian dates, which would be wrong dates.
    ///
    /// # Safety
    ///
    /// `identifier` is null or a string.
    unsafe extern "C" fn CFCalendarCreateWithIdentifier(
        _allocator: CFTypeRef,
        identifier: CFTypeRef,
    ) -> CFTypeRef {
        // SAFETY: the caller's guarantee.
        unsafe { create_calendar(identifier) }
    }

    /// A calendar for `identifier`, owned by the caller.
    ///
    /// # Safety
    ///
    /// `identifier` is null or a string.
    pub(super) unsafe fn create_calendar(identifier: CFTypeRef) -> CFTypeRef {
        if identifier.is_null() {
            return std::ptr::null();
        }
        // SAFETY: a string.
        let text = String::from_utf8_lossy(&unsafe { crate::string::bytes(identifier as Id) })
            .into_owned();
        if text != "gregorian" && text != "iso8601" {
            objc::fail!(
                "CFCalendarCreateWithIdentifier: {text} is a calendar this runtime does not \
                 implement, and Gregorian dates would be the wrong dates"
            );
        }
        super::make(
            super::calendar_class(),
            Calendar {
                first_weekday: super::first_weekday(&crate::locale::country_code()),
                identifier: objc::arc::retain(identifier as Id) as CFTypeRef,
                timezone: unsafe { corefoundation::timezone::copy_system() },
            },
        )
    }

    /// `CFCalendarIdentifier CFCalendarGetIdentifier(CFCalendarRef)`
    ///
    /// # Safety
    ///
    /// `calendar` is null or an object this runtime allocated.
    unsafe extern "C" fn CFCalendarGetIdentifier(calendar: CFTypeRef) -> CFTypeRef {
        match unsafe { super::contents::<Calendar>(calendar, super::calendar_class()) } {
            Some(calendar) => calendar.identifier,
            None => std::ptr::null(),
        }
    }

    /// `CFTimeZoneRef CFCalendarCopyTimeZone(CFCalendarRef)`
    ///
    /// # Safety
    ///
    /// As [`CFCalendarGetIdentifier`].
    unsafe extern "C" fn CFCalendarCopyTimeZone(calendar: CFTypeRef) -> CFTypeRef {
        match unsafe { super::contents::<Calendar>(calendar, super::calendar_class()) } {
            Some(calendar) => objc::arc::retain(calendar.timezone as Id) as CFTypeRef,
            None => std::ptr::null(),
        }
    }

    /// `void CFCalendarSetTimeZone(CFCalendarRef, CFTimeZoneRef)`
    ///
    /// # Safety
    ///
    /// As [`CFCalendarGetIdentifier`]; `timezone` is null or a time zone.
    unsafe extern "C" fn CFCalendarSetTimeZone(calendar: CFTypeRef, timezone: CFTypeRef) {
        let Some(calendar) =
            (unsafe { super::contents::<Calendar>(calendar, super::calendar_class()) })
        else {
            return;
        };
        let held = objc::arc::retain(timezone as Id) as CFTypeRef;
        objc::arc::release(calendar.timezone as Id);
        calendar.timezone = held;
    }

    /// `CFIndex CFCalendarGetFirstWeekday(CFCalendarRef)`
    ///
    /// One-based with Sunday as 1, which is the numbering the whole calendar API
    /// uses. Sunday for a calendar this tree did not make, because a zero here is
    /// not a weekday at all and a caller would use it as one.
    ///
    /// # Safety
    ///
    /// `calendar` is null or an object this runtime allocated.
    unsafe extern "C" fn CFCalendarGetFirstWeekday(calendar: CFTypeRef) -> CFIndex {
        match unsafe { super::contents::<Calendar>(calendar, super::calendar_class()) } {
            Some(calendar) => calendar.first_weekday,
            None => 1,
        }
    }

    /// How many components either of the two below will carry.
    ///
    /// The variadic half of these calls is *not* written as a C variadic
    /// function: Rust has no stable way to declare one, and the trampolines
    /// `darwin::printf_l` needs for `snprintf_l` are one architecture's
    /// assembly each. What is used instead is that a variadic call and a call
    /// to a function of the same fixed arity place their integer arguments in
    /// exactly the same places on every ABI this tree runs on that puts
    /// variadic arguments in the ordinary argument registers - so the
    /// declaration below simply names eight of them, and only the ones the
    /// component description asks for are ever read.
    ///
    /// Apple's arm64 is the ABI where that is not true: it passes every
    /// variadic argument on the stack, whatever the registers hold. These two
    /// entry points are therefore not published there, where the host's own
    /// CoreFoundation is the one a guest is using anyway.
    ///
    /// A description asking for more than this many components is refused by
    /// name rather than served from arguments the declaration did not cover.
    #[cfg(not(target_vendor = "apple"))]
    const MAX_COMPONENTS: usize = 8;

    /// The component a `CFCalendar` description character names, as a value
    /// read out of a date - or `None` for one this tree does not compute.
    ///
    /// The numbering is CoreFoundation's: a weekday is one-based with Sunday
    /// as one, which is `CFCalendarGetFirstWeekday`'s numbering and *not*
    /// `CFAbsoluteTimeGetDayOfWeek`'s.
    #[cfg(not(target_vendor = "apple"))]
    fn component(
        which: u8,
        date: &corefoundation::calendar::GregorianDate,
        at: f64,
        timezone: CFTypeRef,
    ) -> Option<i32> {
        Some(match which {
            b'G' => 1,
            b'y' => date.year,
            b'M' => i32::from(date.month),
            b'd' => i32::from(date.day),
            b'H' => i32::from(date.hour),
            b'm' => i32::from(date.minute),
            b's' => date.second as i32,
            // SAFETY: null or a time zone.
            b'E' => unsafe {
                corefoundation::calendar::absolute_time_get_day_of_week(at, timezone) % 7 + 1
            },
            b'D' => unsafe {
                corefoundation::calendar::absolute_time_get_day_of_year(at, timezone)
            },
            _ => return None,
        })
    }

    /// The zone a calendar places its dates in.
    #[cfg(not(target_vendor = "apple"))]
    unsafe fn zone_of(calendar: CFTypeRef) -> CFTypeRef {
        match unsafe { super::contents::<Calendar>(calendar, super::calendar_class()) } {
            Some(calendar) => calendar.timezone,
            None => std::ptr::null(),
        }
    }

    /// The description, as the bytes this walk understands.
    ///
    /// A `?` marks the component that follows as optional, which only matters
    /// to `CFCalendarComposeAbsoluteTime`; both walks skip it here and the
    /// compose treats a missing value as zero, which is what optional means.
    #[cfg(not(target_vendor = "apple"))]
    unsafe fn components(description: *const std::ffi::c_char) -> Option<Vec<u8>> {
        if description.is_null() {
            return None;
        }
        // SAFETY: the caller states it is a C string.
        let text = unsafe { std::ffi::CStr::from_ptr(description) };
        Some(
            text.to_bytes()
                .iter()
                .copied()
                .filter(|byte| *byte != b'?')
                .collect(),
        )
    }

    /// `Boolean CFCalendarDecomposeAbsoluteTime(CFCalendarRef, CFAbsoluteTime,
    /// const char *componentDesc, ...)`
    ///
    /// # Safety
    ///
    /// `description` is a C string, and the caller passed one writable `int *`
    /// for each component it names.
    #[cfg(not(target_vendor = "apple"))]
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn CFCalendarDecomposeAbsoluteTime(
        calendar: CFTypeRef,
        at: f64,
        description: *const std::ffi::c_char,
        out0: *mut i32,
        out1: *mut i32,
        out2: *mut i32,
        out3: *mut i32,
        out4: *mut i32,
        out5: *mut i32,
        out6: *mut i32,
        out7: *mut i32,
    ) -> u8 {
        let Some(wanted) = (unsafe { components(description) }) else {
            return 0;
        };
        if wanted.len() > MAX_COMPONENTS {
            objc::fail!(
                "CFCalendarDecomposeAbsoluteTime: {} components is more than the {MAX_COMPONENTS} \
                 this runtime reads out of a variadic call",
                wanted.len()
            );
        }
        // SAFETY: a calendar this runtime made.
        let timezone = unsafe { zone_of(calendar) };
        // SAFETY: null or a time zone this tree made.
        let date =
            unsafe { corefoundation::calendar::absolute_time_get_gregorian_date(at, timezone) };
        let outs = [out0, out1, out2, out3, out4, out5, out6, out7];
        for (which, out) in wanted.iter().zip(outs) {
            let Some(value) = component(*which, &date, at, timezone) else {
                objc::fail!(
                    "CFCalendarDecomposeAbsoluteTime: component '{}' is not one this runtime \
                     computes",
                    *which as char
                );
            };
            if out.is_null() {
                continue;
            }
            // SAFETY: the caller passed one writable `int *` per component.
            unsafe { *out = value };
        }
        1
    }

    /// `Boolean CFCalendarComposeAbsoluteTime(CFCalendarRef, CFAbsoluteTime *,
    /// const char *componentDesc, ...)`
    ///
    /// # Safety
    ///
    /// `at` is writable, `description` is a C string, and the caller passed one
    /// `int` for each component it names.
    #[cfg(not(target_vendor = "apple"))]
    #[allow(clippy::too_many_arguments)]
    unsafe extern "C" fn CFCalendarComposeAbsoluteTime(
        calendar: CFTypeRef,
        at: *mut f64,
        description: *const std::ffi::c_char,
        in0: i32,
        in1: i32,
        in2: i32,
        in3: i32,
        in4: i32,
        in5: i32,
        in6: i32,
        in7: i32,
    ) -> u8 {
        let Some(wanted) = (unsafe { components(description) }) else {
            return 0;
        };
        if at.is_null() {
            return 0;
        }
        if wanted.len() > MAX_COMPONENTS {
            objc::fail!(
                "CFCalendarComposeAbsoluteTime: {} components is more than the {MAX_COMPONENTS} \
                 this runtime reads out of a variadic call",
                wanted.len()
            );
        }
        let ins = [in0, in1, in2, in3, in4, in5, in6, in7];
        // The day and the month start at one, so a description that names
        // neither composes the first of January rather than a zeroth day.
        let mut date = corefoundation::calendar::GregorianDate {
            year: 2001,
            month: 1,
            day: 1,
            hour: 0,
            minute: 0,
            second: 0.0,
        };
        for (which, value) in wanted.iter().zip(ins) {
            match which {
                b'y' => date.year = value,
                b'M' => date.month = value as i8,
                b'd' => date.day = value as i8,
                b'H' => date.hour = value as i8,
                b'm' => date.minute = value as i8,
                b's' => date.second = f64::from(value),
                // The era, which is one for every date this tree places.
                b'G' => {}
                other => objc::fail!(
                    "CFCalendarComposeAbsoluteTime: component '{}' is not one this runtime \
                     composes from",
                    *other as char
                ),
            }
        }
        // SAFETY: a calendar this runtime made.
        let timezone = unsafe { zone_of(calendar) };
        // SAFETY: null or a time zone this tree made; `at` is writable.
        unsafe {
            *at = corefoundation::calendar::gregorian_date_get_absolute_time(date, timezone);
        }
        1
    }

    /// `CFStringRef CFLocaleCopyDisplayNameForPropertyValue(CFLocaleRef,
    /// CFLocaleKey, CFStringRef value)`
    ///
    /// Nil, always, and deliberately: a display name is the *translated* name of
    /// a language or a country - "Deutsch" for `de`, "États-Unis" for `US` - and
    /// that is CLDR data this tree does not carry. Nil is the documented answer
    /// for a value the locale cannot name, and a caller falls back to its own
    /// tables; an English name returned for a French locale would not be a
    /// fallback, it would be a wrong answer the caller cannot detect.
    unsafe extern "C" fn CFLocaleCopyDisplayNameForPropertyValue(
        _locale: CFTypeRef,
        _key: CFTypeRef,
        _value: CFTypeRef,
    ) -> CFTypeRef {
        std::ptr::null()
    }

    /// `CFNumberFormatterKey`/`CFDateFormatterKey` names. Each is its own symbol
    /// without the leading `k`, which is how CoreFoundation spells them.
    const CURRENCY_SYMBOL: &str = "kCFNumberFormatterCurrencySymbol";
    const DECIMAL_SEPARATOR: &str = "kCFNumberFormatterDecimalSeparator";
    const GROUPING_SEPARATOR: &str = "kCFNumberFormatterGroupingSeparator";
    const USE_GROUPING_SEPARATOR: &str = "kCFNumberFormatterUseGroupingSeparator";
    const GROUPING_SIZE: &str = "kCFNumberFormatterGroupingSize";
    // These two carry a `Key` suffix their symbols do not.
    const MAX_FRACTION_DIGITS: &str = "kCFNumberFormatterMaxFractionDigitsKey";
    const MIN_FRACTION_DIGITS: &str = "kCFNumberFormatterMinFractionDigitsKey";
    const VERY_SHORT_MONTH_SYMBOLS: &str = "kCFDateFormatterVeryShortMonthSymbols";
    const VERY_SHORT_STANDALONE_MONTH_SYMBOLS: &str =
        "kCFDateFormatterVeryShortStandaloneMonthSymbols";
    const VERY_SHORT_WEEKDAY_SYMBOLS: &str = "kCFDateFormatterVeryShortWeekdaySymbols";
    const VERY_SHORT_STANDALONE_WEEKDAY_SYMBOLS: &str =
        "kCFDateFormatterVeryShortStandaloneWeekdaySymbols";
    const MONTH_SYMBOLS: &str = "kCFDateFormatterMonthSymbols";
    const SHORT_MONTH_SYMBOLS: &str = "kCFDateFormatterShortMonthSymbols";
    const STANDALONE_MONTH_SYMBOLS: &str = "kCFDateFormatterStandaloneMonthSymbols";
    const SHORT_STANDALONE_MONTH_SYMBOLS: &str = "kCFDateFormatterShortStandaloneMonthSymbols";
    const WEEKDAY_SYMBOLS: &str = "kCFDateFormatterWeekdaySymbols";
    const SHORT_WEEKDAY_SYMBOLS: &str = "kCFDateFormatterShortWeekdaySymbols";
    const STANDALONE_WEEKDAY_SYMBOLS: &str = "kCFDateFormatterStandaloneWeekdaySymbols";
    const SHORT_STANDALONE_WEEKDAY_SYMBOLS: &str = "kCFDateFormatterShortStandaloneWeekdaySymbols";
    const AM_SYMBOL: &str = "kCFDateFormatterAMSymbol";
    const PM_SYMBOL: &str = "kCFDateFormatterPMSymbol";

    /// The property-key globals, as `(Mach-O name, value)`.
    ///
    /// Every one is a `CFStringRef` **variable**, so each goes through a cell -
    /// an unresolved one binds to zero and the guest passes address zero as the
    /// key. The value is the key's own name, which is what CoreFoundation's is.
    pub const KEYS: &[(&str, &str)] = &[
        ("_kCFNumberFormatterCurrencySymbol", CURRENCY_SYMBOL),
        ("_kCFNumberFormatterDecimalSeparator", DECIMAL_SEPARATOR),
        ("_kCFNumberFormatterGroupingSeparator", GROUPING_SEPARATOR),
        (
            "_kCFNumberFormatterUseGroupingSeparator",
            USE_GROUPING_SEPARATOR,
        ),
        ("_kCFNumberFormatterGroupingSize", GROUPING_SIZE),
        ("_kCFNumberFormatterMaxFractionDigits", MAX_FRACTION_DIGITS),
        ("_kCFNumberFormatterMinFractionDigits", MIN_FRACTION_DIGITS),
        (
            "_kCFDateFormatterVeryShortMonthSymbols",
            VERY_SHORT_MONTH_SYMBOLS,
        ),
        (
            "_kCFDateFormatterVeryShortStandaloneMonthSymbols",
            VERY_SHORT_STANDALONE_MONTH_SYMBOLS,
        ),
        (
            "_kCFDateFormatterVeryShortWeekdaySymbols",
            VERY_SHORT_WEEKDAY_SYMBOLS,
        ),
        (
            "_kCFDateFormatterVeryShortStandaloneWeekdaySymbols",
            VERY_SHORT_STANDALONE_WEEKDAY_SYMBOLS,
        ),
        ("_kCFDateFormatterMonthSymbols", MONTH_SYMBOLS),
        ("_kCFDateFormatterShortMonthSymbols", SHORT_MONTH_SYMBOLS),
        (
            "_kCFDateFormatterStandaloneMonthSymbols",
            STANDALONE_MONTH_SYMBOLS,
        ),
        (
            "_kCFDateFormatterShortStandaloneMonthSymbols",
            SHORT_STANDALONE_MONTH_SYMBOLS,
        ),
        ("_kCFDateFormatterWeekdaySymbols", WEEKDAY_SYMBOLS),
        (
            "_kCFDateFormatterShortWeekdaySymbols",
            SHORT_WEEKDAY_SYMBOLS,
        ),
        (
            "_kCFDateFormatterStandaloneWeekdaySymbols",
            STANDALONE_WEEKDAY_SYMBOLS,
        ),
        (
            "_kCFDateFormatterShortStandaloneWeekdaySymbols",
            SHORT_STANDALONE_WEEKDAY_SYMBOLS,
        ),
        ("_kCFDateFormatterAMSymbol", AM_SYMBOL),
        ("_kCFDateFormatterPMSymbol", PM_SYMBOL),
    ];

    exports::exports! {
        functions {
            "CFNumberFormatterCreate" => CFNumberFormatterCreate,
            "CFNumberFormatterGetTypeID" => CFNumberFormatterGetTypeID,
            "CFNumberFormatterSetProperty" => CFNumberFormatterSetProperty,
            "CFNumberFormatterCopyProperty" => CFNumberFormatterCopyProperty,
            "CFNumberFormatterCreateStringWithNumber" => CFNumberFormatterCreateStringWithNumber,
            "CFNumberFormatterCreateStringWithValue" => CFNumberFormatterCreateStringWithValue,
            "CFNumberFormatterCreateNumberFromString" => CFNumberFormatterCreateNumberFromString,
            "CFNumberFormatterGetValueFromString" => CFNumberFormatterGetValueFromString,
            "CFDateFormatterCreate" => CFDateFormatterCreate,
            "CFDateFormatterGetFormat" => CFDateFormatterGetFormat,
            "CFDateFormatterCreateStringWithDate" => CFDateFormatterCreateStringWithDate,
            "CFDateFormatterCopyProperty" => CFDateFormatterCopyProperty,
            "CFDateFormatterCreateStringWithAbsoluteTime" => CFDateFormatterCreateStringWithAbsoluteTime,
            "CFDateFormatterSetFormat" => CFDateFormatterSetFormat,
            "CFCalendarCopyCurrent" => CFCalendarCopyCurrent,
            "CFCalendarCreateWithIdentifier" => CFCalendarCreateWithIdentifier,
            "CFCalendarGetIdentifier" => CFCalendarGetIdentifier,
            "CFCalendarCopyTimeZone" => CFCalendarCopyTimeZone,
            "CFCalendarSetTimeZone" => CFCalendarSetTimeZone,
            #[cfg(not(target_vendor = "apple"))]
            "CFCalendarDecomposeAbsoluteTime" => CFCalendarDecomposeAbsoluteTime,
            #[cfg(not(target_vendor = "apple"))]
            "CFCalendarComposeAbsoluteTime" => CFCalendarComposeAbsoluteTime,
            "CFCalendarGetFirstWeekday" => CFCalendarGetFirstWeekday,
            "CFLocaleCopyDisplayNameForPropertyValue" => CFLocaleCopyDisplayNameForPropertyValue,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use corefoundation::api::{CFRange, CFRelease};

    fn number_formatter(style: i32) -> CFTypeRef {
        make(
            number_class(),
            NumberFormat {
                style,
                ..Default::default()
            },
        )
    }

    /// Parse a complete string through the C entry point, returning the number
    /// (or NULL) and the updated range.
    fn parse_full(formatter: CFTypeRef, text: &str, options: u64) -> (CFTypeRef, CFRange) {
        let string = crate::string::from_str(text) as CFTypeRef;
        let length = unsafe { corefoundation::api::CFStringGetLength(string) };
        let mut range = CFRange {
            location: 0,
            length,
        };
        let number = unsafe {
            cf::CFNumberFormatterCreateNumberFromString(
                std::ptr::null(),
                formatter,
                string,
                &mut range,
                options,
            )
        };
        // SAFETY: a fresh string made above.
        unsafe { CFRelease(string) };
        (number, range)
    }

    fn number_value(number: CFTypeRef) -> Number {
        // SAFETY: a number returned by the formatter, or null.
        unsafe { corefoundation::collections::number(number) }.expect("a number")
    }

    #[test]
    fn number_formatter_parses_integers_and_floats() {
        let formatter = number_formatter(number_style::DECIMAL);
        let (integer, range) = parse_full(formatter, "1,234", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 5
            }
        );
        assert!(matches!(number_value(integer), Number::Integer(1234)));
        // SAFETY: a fresh number.
        unsafe { CFRelease(integer) };

        let (negative, range) = parse_full(formatter, "-987", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 4
            }
        );
        assert!(matches!(number_value(negative), Number::Integer(-987)));
        // SAFETY: a fresh number.
        unsafe { CFRelease(negative) };

        let (float, range) = parse_full(formatter, "1234.50", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 7
            }
        );
        assert_eq!(number_value(float).as_f64(), 1234.5);
        assert!(number_value(float).is_float());
        // SAFETY: a fresh number.
        unsafe { CFRelease(float) };

        let (leading_dot, range) = parse_full(formatter, ".5", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 2
            }
        );
        assert_eq!(number_value(leading_dot).as_f64(), 0.5);
        // SAFETY: a fresh number.
        unsafe { CFRelease(leading_dot) };

        let (prefix, range) = parse_full(formatter, "12.5xyz", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 4
            }
        );
        assert_eq!(number_value(prefix).as_f64(), 12.5);
        // SAFETY: a fresh number.
        unsafe { CFRelease(prefix) };

        // SAFETY: a fresh formatter.
        unsafe { CFRelease(formatter) };
    }

    #[test]
    fn number_formatter_parse_integers_only_stops_before_decimal() {
        let formatter = number_formatter(number_style::DECIMAL);
        let (integer, range) = parse_full(formatter, "1234.50", 1);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 4
            }
        );
        assert!(matches!(number_value(integer), Number::Integer(1234)));
        // SAFETY: a fresh number.
        unsafe { CFRelease(integer) };

        let (grouped, range) = parse_full(formatter, "1,234.50", 1);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 5
            }
        );
        assert!(matches!(number_value(grouped), Number::Integer(1234)));
        // SAFETY: a fresh number.
        unsafe { CFRelease(grouped) };

        let (none, range) = parse_full(formatter, ".5", 1);
        assert!(none.is_null());
        assert_eq!(range.length, 0);

        // SAFETY: a fresh formatter.
        unsafe { CFRelease(formatter) };
    }

    #[test]
    fn number_formatter_rangep_parses_substring_and_rejects_out_of_range() {
        let formatter = number_formatter(number_style::DECIMAL);
        let string = crate::string::from_str("abc-42.5xyz") as CFTypeRef;
        assert_eq!(
            unsafe { corefoundation::api::CFStringGetLength(string) },
            11
        );

        let mut range = CFRange {
            location: 3,
            length: 5,
        };
        let number = unsafe {
            cf::CFNumberFormatterCreateNumberFromString(
                std::ptr::null(),
                formatter,
                string,
                &mut range,
                0,
            )
        };
        assert_eq!(
            range,
            CFRange {
                location: 3,
                length: 5
            }
        );
        assert_eq!(number_value(number).as_f64(), -42.5);
        // SAFETY: fresh objects.
        unsafe {
            CFRelease(number);
        }

        // A range extending past the string fails rather than reading beyond it.
        let mut out = CFRange {
            location: 8,
            length: 10,
        };
        let number = unsafe {
            cf::CFNumberFormatterCreateNumberFromString(
                std::ptr::null(),
                formatter,
                string,
                &mut out,
                0,
            )
        };
        assert!(number.is_null());
        assert_eq!(out.length, 0);

        let mut negative = CFRange {
            location: -1,
            length: 2,
        };
        assert!(
            unsafe {
                cf::CFNumberFormatterCreateNumberFromString(
                    std::ptr::null(),
                    formatter,
                    string,
                    &mut negative,
                    0,
                )
            }
            .is_null()
        );

        let mut zero = CFRange {
            location: 0,
            length: 0,
        };
        assert!(
            unsafe {
                cf::CFNumberFormatterCreateNumberFromString(
                    std::ptr::null(),
                    formatter,
                    string,
                    &mut zero,
                    0,
                )
            }
            .is_null()
        );

        // SAFETY: fresh objects.
        unsafe {
            CFRelease(string);
            CFRelease(formatter);
        }
    }

    #[test]
    fn number_formatter_invalid_strings_return_null() {
        let formatter = number_formatter(number_style::DECIMAL);
        for text in ["", "abc", "--1", ".", ","] {
            let (number, range) = parse_full(formatter, text, 0);
            assert!(number.is_null(), "{text:?}");
            assert_eq!(range.length, 0, "{text:?}");
        }
        // SAFETY: a fresh formatter.
        unsafe { CFRelease(formatter) };
    }

    #[test]
    fn number_formatter_honours_separators_and_styles() {
        let mut format = NumberFormat {
            style: number_style::DECIMAL,
            ..Default::default()
        };
        format.settings.decimal_separator = Some(",".to_string());
        format.settings.grouping_separator = Some(".".to_string());
        let formatter = make(number_class(), format);
        let (number, range) = parse_full(formatter, "1.234,50", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 8
            }
        );
        assert_eq!(number_value(number).as_f64(), 1234.5);
        // SAFETY: fresh objects.
        unsafe {
            CFRelease(number);
            CFRelease(formatter);
        }

        let percent = number_formatter(number_style::PERCENT);
        let (number, range) = parse_full(percent, "50%", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 3
            }
        );
        assert_eq!(number_value(number).as_f64(), 0.5);
        // SAFETY: fresh objects.
        unsafe {
            CFRelease(number);
            CFRelease(percent);
        }

        let currency = number_formatter(number_style::CURRENCY);
        let (number, range) = parse_full(currency, "$1,234.50", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 9
            }
        );
        assert_eq!(number_value(number).as_f64(), 1234.5);
        // SAFETY: fresh objects.
        unsafe {
            CFRelease(number);
            CFRelease(currency);
        }

        let scientific = number_formatter(number_style::SCIENTIFIC);
        let (number, range) = parse_full(scientific, "1.5e2", 0);
        assert_eq!(
            range,
            CFRange {
                location: 0,
                length: 5
            }
        );
        assert_eq!(number_value(number).as_f64(), 150.0);
        // SAFETY: fresh objects.
        unsafe {
            CFRelease(number);
            CFRelease(scientific);
        }
    }

    #[test]
    fn number_formatter_get_value_from_string_writes_the_requested_type() {
        let formatter = number_formatter(number_style::DECIMAL);
        let string = crate::string::from_str("..12.25..") as CFTypeRef;
        let mut range = CFRange {
            location: 2,
            length: 5,
        };
        let mut real = 0.0f64;
        let ok = unsafe {
            cf::CFNumberFormatterGetValueFromString(
                formatter,
                string,
                &mut range,
                corefoundation::collections::number_type::FLOAT64,
                &mut real as *mut f64 as *mut std::ffi::c_void,
            )
        };
        assert_eq!(ok, 1);
        assert_eq!(real, 12.25);
        assert_eq!(
            range,
            CFRange {
                location: 2,
                length: 5
            }
        );

        let ints = crate::string::from_str(" 42") as CFTypeRef;
        let mut range = CFRange {
            location: 1,
            length: 2,
        };
        let mut integer = 0i64;
        let ok = unsafe {
            cf::CFNumberFormatterGetValueFromString(
                formatter,
                ints,
                &mut range,
                corefoundation::collections::number_type::SINT64,
                &mut integer as *mut i64 as *mut std::ffi::c_void,
            )
        };
        assert_eq!(ok, 1);
        assert_eq!(integer, 42);
        assert_eq!(
            range,
            CFRange {
                location: 1,
                length: 2
            }
        );

        let mut range = CFRange {
            location: 0,
            length: 5,
        };
        assert_eq!(
            unsafe {
                cf::CFNumberFormatterGetValueFromString(
                    formatter,
                    ints,
                    &mut range,
                    corefoundation::collections::number_type::SINT64,
                    std::ptr::null_mut(),
                )
            },
            0
        );

        // SAFETY: fresh objects.
        unsafe {
            CFRelease(ints);
            CFRelease(string);
            CFRelease(formatter);
        }
    }

    /// `kCFNumberFormatterUseGroupingSeparator` shapes the read as well as the
    /// write: with it off, the separator is where the number ends.
    #[test]
    fn a_formatter_without_grouping_reads_the_separator_as_the_end() {
        let mut format = NumberFormat {
            style: number_style::DECIMAL,
            ..Default::default()
        };
        format.settings.uses_grouping_separator = Some(false);
        let (number, consumed) = format.parse_number("1,234", false).expect("a number");
        assert_eq!(number.as_f64(), 1.0);
        assert_eq!(consumed, 1);

        format.settings.uses_grouping_separator = Some(true);
        let (number, consumed) = format.parse_number("1,234", false).expect("a number");
        assert_eq!(number.as_f64(), 1234.0);
        assert_eq!(consumed, 5);

        // The default is the style's own shape: a bare number has no separator
        // to read, a decimal one does.
        for (style, expected) in [(number_style::NONE, 1.0), (number_style::DECIMAL, 1234.0)] {
            let format = NumberFormat {
                style,
                ..Default::default()
            };
            let (number, _) = format.parse_number("1,234", false).expect("a number");
            assert_eq!(number.as_f64(), expected, "style {style}");
        }
    }

    /// `kCFNumberFormatterParseIntegersOnly` draws a line the parse does not
    /// cross: an integer past `i64` fails instead of coming back as a float.
    #[test]
    fn an_integers_only_parse_does_not_fall_back_to_floating_point() {
        let format = NumberFormat {
            style: number_style::DECIMAL,
            ..Default::default()
        };
        const TOO_LARGE: &str = "9223372036854775808";
        assert!(format.parse_number(TOO_LARGE, true).is_none());
        let (number, consumed) = format.parse_number(TOO_LARGE, false).expect("a number");
        assert!(number.is_float(), "a plain parse answers it as a float");
        assert_eq!(consumed, TOO_LARGE.len());
    }

    /// A `Float32` destination rounds - that is the conversion, so it reports
    /// success; an integer destination takes only a whole number that fits, and
    /// a failed conversion leaves the caller's storage untouched.
    #[test]
    fn a_float32_read_rounds_and_a_failed_conversion_writes_nothing() {
        let formatter = number_formatter(number_style::DECIMAL);
        let tenth = crate::string::from_str("0.1") as CFTypeRef;
        let mut rounded = 0.0f32;
        let ok = unsafe {
            cf::CFNumberFormatterGetValueFromString(
                formatter,
                tenth,
                std::ptr::null_mut(),
                corefoundation::collections::number_type::FLOAT32,
                &mut rounded as *mut f32 as *mut std::ffi::c_void,
            )
        };
        assert_eq!(ok, 1, "rounding to a Float32 is a successful conversion");
        assert_eq!(rounded, 0.1f32);

        let fraction = crate::string::from_str("12.25") as CFTypeRef;
        let mut whole = 7i64;
        let ok = unsafe {
            cf::CFNumberFormatterGetValueFromString(
                formatter,
                fraction,
                std::ptr::null_mut(),
                corefoundation::collections::number_type::SINT64,
                &mut whole as *mut i64 as *mut std::ffi::c_void,
            )
        };
        assert_eq!(ok, 0, "12.25 is not an integer");
        assert_eq!(whole, 7, "a failed conversion writes nothing");

        // The same for an integer too wide for the destination.
        let wide = crate::string::from_str("300") as CFTypeRef;
        let mut narrow = 5i8;
        let ok = unsafe {
            cf::CFNumberFormatterGetValueFromString(
                formatter,
                wide,
                std::ptr::null_mut(),
                corefoundation::collections::number_type::SINT8,
                &mut narrow as *mut i8 as *mut std::ffi::c_void,
            )
        };
        assert_eq!(ok, 0, "300 does not fit a SInt8");
        assert_eq!(narrow, 5);

        // SAFETY: fresh objects this test made.
        unsafe {
            CFRelease(fraction);
            CFRelease(wide);
            CFRelease(tenth);
            CFRelease(formatter);
        }
    }

    #[test]
    fn integer_destinations_check_the_decimal_before_rounding() {
        let formatter = number_formatter(number_style::DECIMAL);
        for (text, expected) in [
            ("-9223372036854775809", None),
            ("9223372036854775808.0", None),
            ("9007199254740992.01", None),
            ("1e-9999", None),
            ("-9223372036854775808.00", Some(i64::MIN)),
            ("92233720368547758070e-1", Some(i64::MAX)),
            ("9.007199254740993e15", Some(9_007_199_254_740_993)),
        ] {
            let string = crate::string::from_str(text) as CFTypeRef;
            let mut range = CFRange {
                location: 0,
                length: text.len() as CFIndex,
            };
            let mut output = 42i64;
            let ok = unsafe {
                cf::CFNumberFormatterGetValueFromString(
                    formatter,
                    string,
                    &mut range,
                    corefoundation::collections::number_type::SINT64,
                    (&raw mut output).cast(),
                )
            };
            assert_eq!(ok != 0, expected.is_some(), "{text}");
            assert_eq!(output, expected.unwrap_or(42), "{text}");
            assert_eq!(range.length, expected.map_or(0, |_| text.len() as CFIndex));
            unsafe { CFRelease(string) };
        }
        unsafe { CFRelease(formatter) };
    }

    #[test]
    fn integer_percentages_require_exact_divisibility_and_range() {
        let formatter = number_formatter(number_style::PERCENT);
        for text in ["900719925474099201%", "-922337203685477580900%"] {
            let (number, range) = parse_full(formatter, text, 1);
            assert!(number.is_null());
            assert_eq!(range.length, 0);
        }
        let (number, _) = parse_full(formatter, "922337203685477580700%", 1);
        assert!(matches!(number_value(number), Number::Integer(i64::MAX)));
        unsafe {
            CFRelease(number);
            CFRelease(formatter);
        }
    }

    #[test]
    fn a_decimal_style_groups_by_thousands() {
        let format = NumberFormat {
            style: number_style::DECIMAL,
            ..Default::default()
        };
        assert_eq!(format.format(1234567.0, true), "1,234,567");
        assert_eq!(format.format(-1234.0, true), "-1,234");
        assert_eq!(format.format(999.0, true), "999");
    }

    /// The case Qt uses to ask "which character is the digit zero here": no
    /// style, the integer zero, and the answer has to be exactly one digit.
    #[test]
    fn no_style_writes_a_bare_number() {
        let format = NumberFormat {
            style: number_style::NONE,
            ..Default::default()
        };
        assert_eq!(format.format(0.0, true), "0");
        assert_eq!(format.format(1234.0, true), "1234", "no grouping separator");
    }

    #[test]
    fn a_currency_keeps_two_places_and_its_symbol() {
        let mut format = NumberFormat {
            style: number_style::CURRENCY,
            ..Default::default()
        };
        assert_eq!(format.format(1234.5, false), "$1,234.50");
        assert_eq!(format.format(-2.0, true), "-$2.00");
        format.currency_symbol = Some("\u{a3}".to_string());
        assert_eq!(format.format(3.0, true), "\u{a3}3.00");
        format.style = number_style::CURRENCY_ACCOUNTING;
        assert_eq!(format.format(-3.0, true), "(\u{a3}3.00)");
    }

    /// CrossOver's ratings: a timestamp read first without its zone, which
    /// stops short of the end, so the caller retries with one.
    #[test]
    fn a_pattern_reads_a_prefix_and_says_how_much() {
        let text = "2025-03-04T05:06:07+0000";
        let (parsed, read) =
            parse_pattern_prefix("yyyy'-'MM'-'dd'T'HH':'mm':'ss", text).expect("a timestamp");
        assert_eq!(read, 19);
        assert_eq!(
            (parsed.year, parsed.month, parsed.day),
            (Some(2025), Some(3), Some(4))
        );
        assert!(parse_pattern("yyyy'-'MM'-'dd'T'HH':'mm':'ss", text).is_none());
        let (_, read) =
            parse_pattern_prefix("yyyy'-'MM'-'dd'T'HH':'mm':'ssZZZ", text).expect("with its zone");
        assert_eq!(read, text.len());
    }

    /// The patterns are what a caller parses, so their shape is the interface.
    #[test]
    fn the_patterns_name_each_style() {
        let pattern = |date, time| DateFormat::styled(date, time).pattern();
        assert_eq!(pattern(date_style::SHORT, date_style::NONE), "M/d/yy");
        assert_eq!(
            pattern(date_style::FULL, date_style::NONE),
            "EEEE, MMMM d, y"
        );
        assert_eq!(pattern(date_style::NONE, date_style::SHORT), "h:mm a");
        assert_eq!(
            pattern(date_style::MEDIUM, date_style::SHORT),
            "MMM d, y, h:mm a"
        );
        assert_eq!(pattern(date_style::NONE, date_style::NONE), "");
    }

    #[test]
    fn a_pattern_writes_each_field_in_place() {
        // 2001-02-03 04:05:06.789 UTC.
        let when = 981_173_106.789;
        assert_eq!(
            render_pattern("yyyy-MM-dd_HH:mm:ss.SSS", when, 0),
            "2001-02-03_04:05:06.789"
        );
        assert_eq!(
            render_pattern("EEE, d MMM yy h a", when, 0),
            "Sat, 3 Feb 01 4 AM"
        );
        assert_eq!(
            render_pattern("'at' HH 'o''clock' Z", when, 3600),
            "at 05 o'clock +0100"
        );
    }

    /// Midnight and noon are the two a twelve-hour clock gets wrong.
    #[test]
    fn twelve_hour_time_names_midnight_and_noon() {
        // 1970-01-01 in UTC, so the test is about the arithmetic rather than
        // about this host's time zone.
        let format = DateFormat::styled(date_style::NONE, date_style::SHORT);
        let midnight = civil(0.0);
        let hour = match midnight.tm_hour % 12 {
            0 => 12,
            other => other,
        };
        assert!((1..=12).contains(&hour), "a twelve-hour clock has no zero");
        // And the formatter never writes an hour outside that range.
        for step in 0..24 {
            let text = format.format(step as f64 * 3600.0);
            let written: i32 = text.split(':').next().unwrap().parse().unwrap();
            assert!((1..=12).contains(&written), "{text}");
            assert!(text.ends_with(" AM") || text.ends_with(" PM"), "{text}");
        }
    }

    #[test]
    fn a_week_starts_on_sunday_in_the_states_and_monday_in_europe() {
        assert_eq!(first_weekday("US"), 1);
        assert_eq!(first_weekday("DE"), 2);
        assert_eq!(first_weekday("FR"), 2);
        assert_eq!(first_weekday("JP"), 1);
    }
}
