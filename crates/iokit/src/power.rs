#![allow(non_snake_case)]

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use corefoundation::collections;

/// `CFTypeRef IOPSCopyPowerSourcesInfo(void)` - a `Copy`, so the caller
/// releases it.
pub unsafe extern "C" fn IOPSCopyPowerSourcesInfo() -> CFTypeRef {
    collections::new_dictionary(
        &[],
        Policy::from_key_callbacks(),
        Policy::from_type_callbacks(),
        false,
    )
}

/// `CFArrayRef IOPSCopyPowerSourcesList(CFTypeRef blob)`.
///
/// Empty, and owned by the caller. The blob is not consulted: this
/// implementation puts nothing in it.
pub unsafe extern "C" fn IOPSCopyPowerSourcesList(_blob: CFTypeRef) -> CFTypeRef {
    collections::new_array(&[], Policy::from_type_callbacks(), false)
}

/// `CFDictionaryRef IOPSGetPowerSourceDescription(CFTypeRef blob, CFTypeRef ps)`.
///
/// Null, which is the answer for a source that is not in the list - and the
/// list is empty, so no caller can hold one that is. A `Get`, so nothing is
/// owned either way.
pub unsafe extern "C" fn IOPSGetPowerSourceDescription(
    _blob: CFTypeRef,
    _source: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null_mut()
}

/// `CFDictionaryRef IOPSCopyExternalPowerAdapterDetails(void)`.
///
/// Null, which is what a Mac with no adapter attached answers: wattage and
/// identity are an SMC's to report, and the host exposes none, so naming an
/// adapter would be inventing one. A `Copy`, so nothing is owned either way.
pub unsafe extern "C" fn IOPSCopyExternalPowerAdapterDetails() -> CFTypeRef {
    std::ptr::null_mut()
}

/// `CFRunLoopSourceRef IOPSNotificationCreateRunLoopSource(callback, context)`.
///
/// Null: nothing here changes power state, so a source would be one that never
/// fires. The callback is deliberately not retained - a program that gets null
/// knows it is not registered, where one holding a source that never fires
/// waits for a notification that cannot arrive.
pub unsafe extern "C" fn IOPSNotificationCreateRunLoopSource(
    _callback: *const std::ffi::c_void,
    _context: *mut std::ffi::c_void,
) -> CFTypeRef {
    std::ptr::null_mut()
}

/// Where the assertion ids come from. Zero is `kIOPMNullAssertionID`.
static NEXT_ASSERTION: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(1);

/// `IOReturn IOPMAssertionCreateWithDescription(type, name, details, reason,
/// bundle, timeout, timeoutAction, IOPMAssertionID *)`.
///
/// Granted and not enforced: a guest asks to keep the display awake while it runs,
/// and a refusal would only make it report an error for something this host's
/// idle policy does not let it do anything about. Each id is distinct, so a
/// release names what it created.
pub unsafe extern "C" fn IOPMAssertionCreateWithDescription(
    _kind: CFTypeRef,
    _name: CFTypeRef,
    _details: CFTypeRef,
    _reason: CFTypeRef,
    _bundle: CFTypeRef,
    _timeout: f64,
    _timeout_action: CFTypeRef,
    assertion: *mut u32,
) -> i32 {
    // SAFETY: the caller's out parameter.
    unsafe { grant(assertion) }
}

/// `IOReturn IOPMAssertionCreateWithName(CFStringRef type, IOPMAssertionLevel,
/// CFStringRef name, IOPMAssertionID *)`, granted as above.
pub unsafe extern "C" fn IOPMAssertionCreateWithName(
    _kind: CFTypeRef,
    _level: u32,
    _name: CFTypeRef,
    assertion: *mut u32,
) -> i32 {
    // SAFETY: the caller's out parameter.
    unsafe { grant(assertion) }
}

/// # Safety
///
/// `assertion` is null or writable.
unsafe fn grant(assertion: *mut u32) -> i32 {
    if !assertion.is_null() {
        let id = NEXT_ASSERTION.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: an out parameter the caller sized.
        unsafe { assertion.write(id) };
    }
    0
}

/// `IOReturn IOPMAssertionRelease(IOPMAssertionID)`.
pub unsafe extern "C" fn IOPMAssertionRelease(_assertion: u32) -> i32 {
    0
}

/// `kIOPSACPowerValue`: the type of a source that is wall power.
const AC_POWER_VALUE: &str = "AC Power";

/// `kIOPSTimeRemainingUnlimited`: the estimate for a source that does not
/// drain, or one whose rate is not being measured.
const TIME_REMAINING_UNLIMITED: &str = "kIOPSTimeRemainingUnlimited";

/// `CFStringRef IOPSGetProvidingPowerSourceType(CFTypeRef snapshot)`.
///
/// A host with no battery is always on wall power, which is what the power
/// source description would say anyway. The string is a framework constant, so
/// it is interned rather than owned: a caller compares it by identity against
/// `kIOPSACPowerValue` and must not release it.
pub unsafe extern "C" fn IOPSGetProvidingPowerSourceType(_snapshot: CFTypeRef) -> CFTypeRef {
    corefoundation::base::interned_name(AC_POWER_VALUE) as usize as CFTypeRef
}

/// `CFStringRef IOPSGetTimeRemainingEstimate(void)`.
///
/// Unlimited, for the same reason: there is no battery to estimate a remaining
/// charge from. The answer is the interned constant a caller compares against,
/// not a new string, and it is not owned.
pub unsafe extern "C" fn IOPSGetTimeRemainingEstimate() -> CFTypeRef {
    corefoundation::base::interned_name(TIME_REMAINING_UNLIMITED) as usize as CFTypeRef
}

exports::exports! {
    functions {
        "IOPMAssertionCreateWithDescription" => IOPMAssertionCreateWithDescription,
        "IOPMAssertionCreateWithName" => IOPMAssertionCreateWithName,
        "IOPMAssertionRelease" => IOPMAssertionRelease,
        "IOPSCopyPowerSourcesInfo" => IOPSCopyPowerSourcesInfo,
        "IOPSCopyPowerSourcesList" => IOPSCopyPowerSourcesList,
        "IOPSGetPowerSourceDescription" => IOPSGetPowerSourceDescription,
        "IOPSCopyExternalPowerAdapterDetails" => IOPSCopyExternalPowerAdapterDetails,
        "IOPSGetProvidingPowerSourceType" => IOPSGetProvidingPowerSourceType,
        "IOPSGetTimeRemainingEstimate" => IOPSGetTimeRemainingEstimate,
        "IOPSNotificationCreateRunLoopSource" => IOPSNotificationCreateRunLoopSource,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Firefox takes one by name for each video that plays.
    #[test]
    fn assertions_taken_by_name_are_distinct_and_released() {
        let (mut first, mut second) = (0u32, 0u32);
        let null = std::ptr::null();
        // SAFETY: writable ids; the strings are not consulted.
        let created = unsafe {
            [
                IOPMAssertionCreateWithName(null, 0, null, &mut first),
                IOPMAssertionCreateWithName(null, 0, null, &mut second),
            ]
        };
        assert_eq!(created, [0, 0]);
        assert!(first != 0 && second != 0 && first != second);
        // SAFETY: ids just made.
        assert_eq!(
            unsafe { [IOPMAssertionRelease(first), IOPMAssertionRelease(second)] },
            [0, 0]
        );
    }

    /// The providing source and the time-remaining estimate are the framework's
    /// own constants, and a caller compares them by identity. Both are non-null
    /// and stable across calls, so a guest's `==` and a `nil` check both work.
    #[test]
    fn power_source_and_estimate_are_the_interned_constants() {
        // SAFETY: these take no live arguments; null is the documented input.
        let (source, estimate) = unsafe {
            (
                IOPSGetProvidingPowerSourceType(std::ptr::null()),
                IOPSGetTimeRemainingEstimate(),
            )
        };
        assert!(!source.is_null() && !estimate.is_null());
        assert_eq!(
            unsafe { corefoundation::string::as_string(source) }
                .map(|s| s.utf8())
                .as_deref(),
            Some(AC_POWER_VALUE.as_bytes())
        );
        assert_eq!(
            unsafe { corefoundation::string::as_string(estimate) }
                .map(|s| s.utf8())
                .as_deref(),
            Some(TIME_REMAINING_UNLIMITED.as_bytes())
        );
        // SAFETY: the same calls again; interned results are identical.
        unsafe {
            assert_eq!(IOPSGetProvidingPowerSourceType(std::ptr::null()), source);
            assert_eq!(IOPSGetTimeRemainingEstimate(), estimate);
        }
    }
}
