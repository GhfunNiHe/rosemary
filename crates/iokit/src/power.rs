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

/// `IOReturn IOPMAssertionDeclareUserActivity(CFStringRef name,
/// IOPMUserActiveType, IOPMAssertionID *)`, granted as above. An identifier
/// passed in is an earlier declaration to renew, and is kept.
pub unsafe extern "C" fn IOPMAssertionDeclareUserActivity(
    _name: CFTypeRef,
    _kind: u32,
    assertion: *mut u32,
) -> i32 {
    // SAFETY: the caller's in and out parameter.
    unsafe {
        match assertion.as_ref() {
            Some(held) if *held != 0 => 0,
            _ => grant(assertion),
        }
    }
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

/// `kIOReturnNotFound`
const NOT_FOUND: i32 = 0xe000_02f0_u32 as i32;

/// `IOReturn IOPMCopyCPUPowerStatus(CFDictionaryRef *)`: the answer of a Mac
/// that has not slowed its processors since it started.
pub unsafe extern "C" fn IOPMCopyCPUPowerStatus(status: *mut CFTypeRef) -> i32 {
    if !status.is_null() {
        // SAFETY: the caller's out-parameter.
        unsafe { status.write(std::ptr::null()) };
    }
    NOT_FOUND
}

/// `IOReturn IOPMAssertionRelease(IOPMAssertionID)`.
pub unsafe extern "C" fn IOPMAssertionRelease(_assertion: u32) -> i32 {
    0
}

/// `kIOPSACPowerValue`: the type of a source that is wall power.
const AC_POWER_VALUE: &str = "AC Power";

/// `kIOPSTimeRemainingUnlimited`: the estimate for a source that does not
/// drain, or one whose rate is not being measured.
///
/// Unlike the power-source-type string, this constant is a `CFTimeInterval`
/// (`-2.0`), not a `CFStringRef`.
const K_IOPS_TIME_REMAINING_UNLIMITED: f64 = -2.0;

/// `CFStringRef IOPSGetProvidingPowerSourceType(CFTypeRef snapshot)`.
///
/// A host with no battery is always on wall power, which is what the power
/// source description would say anyway. The string is a framework constant, so
/// it is interned rather than owned: a caller compares it by identity against
/// `kIOPSACPowerValue` and must not release it.
pub unsafe extern "C" fn IOPSGetProvidingPowerSourceType(_snapshot: CFTypeRef) -> CFTypeRef {
    corefoundation::base::interned_name(AC_POWER_VALUE) as usize as CFTypeRef
}

/// `CFTimeInterval IOPSGetTimeRemainingEstimate(void)`.
///
/// Unlimited, for the same reason: there is no battery to estimate a remaining
/// charge from. Darwin's prototype returns the `CFTimeInterval`
/// `kIOPSTimeRemainingUnlimited` (`-2.0`) in the floating-point register, not
/// a string object.
pub unsafe extern "C" fn IOPSGetTimeRemainingEstimate() -> f64 {
    K_IOPS_TIME_REMAINING_UNLIMITED
}

exports::exports! {
    functions {
        "IOPMAssertionCreateWithDescription" => IOPMAssertionCreateWithDescription,
        "IOPMAssertionDeclareUserActivity" => IOPMAssertionDeclareUserActivity,
        "IOPMAssertionCreateWithName" => IOPMAssertionCreateWithName,
        "IOPMCopyCPUPowerStatus" => IOPMCopyCPUPowerStatus,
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

    /// The providing source is the framework's interned string constant, which
    /// a caller compares by identity. The time-remaining estimate is the
    /// `CFTimeInterval` `kIOPSTimeRemainingUnlimited` (`-2.0`), not a string.
    #[test]
    fn power_source_is_interned_and_estimate_is_unlimited_seconds() {
        // SAFETY: these take no live arguments; null is the documented input.
        let source = unsafe { IOPSGetProvidingPowerSourceType(std::ptr::null()) };
        let estimate = unsafe { IOPSGetTimeRemainingEstimate() };
        assert!(!source.is_null());
        assert_eq!(
            unsafe { corefoundation::string::as_string(source) }
                .map(|s| s.utf8())
                .as_deref(),
            Some(AC_POWER_VALUE.as_bytes())
        );
        assert_eq!(estimate, K_IOPS_TIME_REMAINING_UNLIMITED);
        assert_eq!(estimate, -2.0);
        assert!(estimate.is_sign_negative());
        // SAFETY: the same calls again; the interned source is identical.
        unsafe {
            assert_eq!(IOPSGetProvidingPowerSourceType(std::ptr::null()), source);
            assert_eq!(IOPSGetTimeRemainingEstimate(), estimate);
        }
    }
}
