//! Minimal stand-ins for the private resolver entry points that libresolv
//! imports with no library ordinal.
//!
//! Microsoft Office reaches these through `@rpath` frameworks that load
//! `/usr/lib/libresolv.9.dylib` directly. The symbols are mostly implementation
//! details of dnsinfo/DNS-SD and are bound lazily; what matters for startup is
//! that the slots are not left zero. Where a small faithful answer is possible
//! (`notify_*`, `DNSServiceRefSockFD`) it is provided; the opaque object APIs
//! return null or a kDNSServiceErr_Unsupported-style error instead of crashing.

use std::ffi::{c_char, c_int, c_void};

use crate::library;

const ERR_UNSUPPORTED: i32 = -65563; // kDNSServiceErr_Unsupported

/// `int DNSServiceRefSockFD(DNSServiceRef sdRef)`.
unsafe extern "C" fn dns_service_ref_sock_fd(_reference: *mut c_void) -> c_int {
    -1
}

/// `DNSServiceErrorType DNSServiceProcessResult(DNSServiceRef sdRef)`.
unsafe extern "C" fn dns_service_process_result(_reference: *mut c_void) -> i32 {
    ERR_UNSUPPORTED
}

/// `void DNSServiceRefDeallocate(DNSServiceRef sdRef)`.
unsafe extern "C" fn dns_service_ref_deallocate(_reference: *mut c_void) {}

/// `DNSServiceErrorType DNSServiceSetDispatchQueue(DNSServiceRef sdRef,
/// dispatch_queue_t queue)`.
///
/// A discovery reference is never live here - [`dns_service_query_record`]
/// refuses to make one - so there is no queue to attach. Refused the same way
/// the other DNSService calls are, so the caller takes its unsupported path
/// rather than waiting on a callback that will never come.
unsafe extern "C" fn dns_service_set_dispatch_queue(
    _reference: *mut c_void,
    _queue: *mut c_void,
) -> i32 {
    ERR_UNSUPPORTED
}

/// The callback type is opaque here; this stub never invokes it.
unsafe extern "C" fn dns_service_query_record(
    reference: *mut *mut c_void,
    _interface_index: u32,
    _flags: u32,
    _query_type: u16,
    _query_class: u16,
    _fullname: *const c_char,
    _callback: *const c_void,
    _context: *mut c_void,
) -> i32 {
    if !reference.is_null() {
        unsafe { reference.write(std::ptr::null_mut()) };
    }
    ERR_UNSUPPORTED
}

/// `dns_config_t *dns_configuration_copy(void)`.
unsafe extern "C" fn dns_configuration_copy() -> *mut c_void {
    std::ptr::null_mut()
}

/// `void dns_configuration_free(dns_config_t *config)`.
unsafe extern "C" fn dns_configuration_free(_config: *mut c_void) {}

/// `const char *dns_configuration_notify_key(void)`.
unsafe extern "C" fn dns_configuration_notify_key() -> *const c_char {
    std::ptr::null()
}

/// Opaque dnsinfo module/item handles used by libresolv's async resolver.
unsafe extern "C" fn si_module_with_name(_name: *const c_char) -> *mut c_void {
    std::ptr::null_mut()
}
unsafe extern "C" fn si_module_release(_module: *mut c_void) {}
unsafe extern "C" fn si_item_release(_item: *mut c_void) {}
unsafe extern "C" fn si_async_call(
    _module: *mut c_void,
    _name: *const c_char,
    _flags: u32,
    _handle: *mut c_void,
    _context: u64,
    _callback: *mut c_void,
) -> i32 {
    ERR_UNSUPPORTED
}
unsafe extern "C" fn si_async_cancel(_module: *mut c_void, _handle: *mut c_void) -> i32 {
    ERR_UNSUPPORTED
}
unsafe extern "C" fn si_async_handle_reply(_module: *mut c_void, _handle: *mut c_void) -> i32 {
    ERR_UNSUPPORTED
}

/// notify(3) entry points used by libresolv.
unsafe extern "C" fn notify_register_check(name: *const c_char, token: *mut c_int) -> i32 {
    if name.is_null() || token.is_null() {
        return -1;
    }
    unsafe { token.write(-1) };
    0
}

unsafe extern "C" fn notify_register_plain(name: *const c_char, token: *mut c_int) -> i32 {
    if name.is_null() || token.is_null() {
        return -1;
    }
    unsafe { token.write(-1) };
    0
}

unsafe extern "C" fn notify_monitor_file(name: *const c_char, token: *mut c_int) -> i32 {
    if name.is_null() || token.is_null() {
        return -1;
    }
    unsafe { token.write(-1) };
    0
}

unsafe extern "C" fn notify_cancel(_token: c_int) -> i32 {
    0
}

unsafe extern "C" fn notify_check(_token: c_int, check: *mut u32) -> i32 {
    if !check.is_null() {
        // A stable generation: zero means "no change since last check".
        unsafe { check.write(0) };
    }
    0
}

unsafe extern "C" fn notify_get_state(_token: c_int, state: *mut u64) -> i32 {
    if !state.is_null() {
        unsafe { state.write(0) };
    }
    0
}

exports::exports! {
    functions in library::RESOLV {
        "DNSServiceProcessResult" => dns_service_process_result,
        "DNSServiceQueryRecord" => dns_service_query_record,
        "DNSServiceRefDeallocate" => dns_service_ref_deallocate,
        "DNSServiceSetDispatchQueue" => dns_service_set_dispatch_queue,
        "DNSServiceRefSockFD" => dns_service_ref_sock_fd,
        "dns_configuration_copy" => dns_configuration_copy,
        "dns_configuration_free" => dns_configuration_free,
        "dns_configuration_notify_key" => dns_configuration_notify_key,
        "si_async_call" => si_async_call,
        "si_async_cancel" => si_async_cancel,
        "si_async_handle_reply" => si_async_handle_reply,
        "si_item_release" => si_item_release,
        "si_module_release" => si_module_release,
        "si_module_with_name" => si_module_with_name,
        "notify_cancel" => notify_cancel,
        "notify_check" => notify_check,
        "notify_get_state" => notify_get_state,
        "notify_monitor_file" => notify_monitor_file,
        "notify_register_check" => notify_register_check,
        "notify_register_plain" => notify_register_plain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_resolv_symbol_is_registered() {
        for name in names() {
            assert!(symbol(name).is_some(), "{name} has no implementation");
            assert_eq!(crate::library_of(name), Some(library::RESOLV));
        }
    }

    #[test]
    fn set_dispatch_queue_is_refused_as_unsupported() {
        // SAFETY: two null handles, neither read.
        let rc =
            unsafe { dns_service_set_dispatch_queue(std::ptr::null_mut(), std::ptr::null_mut()) };
        assert_eq!(rc, ERR_UNSUPPORTED);
    }
}
