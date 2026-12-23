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
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use crate::dispatch::{block, object};
use crate::library;

const ERR_UNSUPPORTED: i32 = -65563; // kDNSServiceErr_Unsupported

const NOTIFY_STATUS_OK: u32 = 0;
const NOTIFY_STATUS_INVALID_TOKEN: u32 = 2;
const NOTIFY_STATUS_INVALID_REQUEST: u32 = 6;
const NOTIFY_STATUS_FAILED: u32 = 1_000_000;

enum Registration {
    Plain,
    Dispatch { queue: u64, handler: u64 },
}

impl Drop for Registration {
    fn drop(&mut self) {
        if let Self::Dispatch { queue, handler } = self {
            block::release(*handler);
            // SAFETY: registration took a reference to this queue.
            unsafe { object::release(*queue) };
        }
    }
}

/// All notify registrations share one namespace. Only dispatch owns resources.
static NEXT_NOTIFY_ID: AtomicI32 = AtomicI32::new(1);
static REGISTRATIONS: Mutex<std::collections::BTreeMap<c_int, Registration>> =
    Mutex::new(std::collections::BTreeMap::new());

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
unsafe extern "C" fn notify_register_check(name: *const c_char, out: *mut c_int) -> u32 {
    // FIXME (ACCURACY): without a notify server there is no shared check slot.
    unsafe { notify_register_plain(name, out) }
}

unsafe extern "C" fn notify_register_plain(name: *const c_char, out: *mut c_int) -> u32 {
    if name.is_null() || out.is_null() {
        return NOTIFY_STATUS_INVALID_REQUEST;
    }
    // SAFETY: the caller supplies a writable output slot.
    unsafe { register(out, Registration::Plain) }
}

unsafe extern "C" fn notify_monitor_file(name: *const c_char, token: *mut c_int) -> i32 {
    if name.is_null() || token.is_null() {
        return -1;
    }
    unsafe { token.write(-1) };
    0
}

/// `uint32_t notify_register_dispatch(const char *name, int *out_token,
/// dispatch_queue_t queue, notify_handler_t handler)`.
///
/// The name is only checked for presence: this host never delivers a notify
/// event, so there is nothing to fire. The token is still tracked so that a
/// later `notify_cancel` retires it, as a caller expects.
unsafe extern "C" fn notify_register_dispatch(
    name: *const c_char,
    out_token: *mut c_int,
    queue: *mut c_void,
    handler: *mut c_void,
) -> u32 {
    if name.is_null() || out_token.is_null() || queue.is_null() || handler.is_null() {
        return NOTIFY_STATUS_INVALID_REQUEST;
    }
    let queue = queue as u64;
    // SAFETY: the caller supplies a live dispatch object.
    if unsafe { object::typed(queue, object::Kind::Queue) }.is_none() {
        return NOTIFY_STATUS_INVALID_REQUEST;
    }
    // FIXME (ACCURACY): there is no notify server to deliver events yet.
    let Some(handler) = block::copy(handler as u64) else {
        return NOTIFY_STATUS_FAILED;
    };
    object::retain(queue);
    // SAFETY: the caller supplies a writable output slot.
    unsafe { register(out_token, Registration::Dispatch { queue, handler }) }
}

unsafe fn register(out_token: *mut c_int, registration: Registration) -> u32 {
    let token = NEXT_NOTIFY_ID.fetch_add(1, Ordering::Relaxed);
    let mut registrations = REGISTRATIONS.lock().unwrap_or_else(|e| e.into_inner());
    if token <= 0 || registrations.contains_key(&token) {
        return NOTIFY_STATUS_FAILED;
    }
    registrations.insert(token, registration);
    // SAFETY: the caller supplied a writable out-parameter.
    unsafe { out_token.write(token) };
    NOTIFY_STATUS_OK
}

unsafe extern "C" fn notify_cancel(token: c_int) -> u32 {
    // Block disposal and queue finalizers may reenter notify.
    let registration = REGISTRATIONS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&token);
    if registration.is_none() {
        return NOTIFY_STATUS_INVALID_TOKEN;
    }
    NOTIFY_STATUS_OK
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
        "notify_register_dispatch" => notify_register_dispatch,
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

    #[test]
    fn check_and_plain_registrations_cancel_independently_once() {
        let name = c"com.rosemary.test".as_ptr();
        let (mut check, mut plain) = (-1, -1);
        // SAFETY: both outputs are writable and the name is static.
        unsafe {
            assert_eq!(notify_register_check(name, &mut check), NOTIFY_STATUS_OK);
            assert_eq!(notify_register_plain(name, &mut plain), NOTIFY_STATUS_OK);
            assert!(check > 0 && plain > 0);
            assert_ne!(check, plain);
            for id in [check, plain] {
                assert_eq!(notify_cancel(id), NOTIFY_STATUS_OK);
                assert_eq!(notify_cancel(id), NOTIFY_STATUS_INVALID_TOKEN);
            }
        }
    }

    #[test]
    fn register_dispatch_hands_out_a_cancellable_token() {
        let mut token: c_int = -1;
        // As in the XPC tests, a global block has identity copy and no disposal.
        extern "C" fn copy(block: u64) -> u64 {
            block
        }
        extern "C" fn release(_block: u64) {}
        block::set_runtime(copy as *const () as u64, release as *const () as u64);
        static HANDLER: u64 = 0;
        let queue = crate::dispatch::queue::create_serial("notify.test");
        // SAFETY: a live queue and a static handle for the test block runtime.
        unsafe {
            let status = notify_register_dispatch(
                c"com.rosemary.test".as_ptr(),
                &mut token,
                queue as *mut c_void,
                (&raw const HANDLER).cast_mut().cast(),
            );
            assert_eq!(status, NOTIFY_STATUS_OK);
            assert!(token > 0);
            assert_eq!(object::retain_count(queue), 2);
            assert_eq!(notify_cancel(token), NOTIFY_STATUS_OK);
            assert_eq!(object::retain_count(queue), 1);
            assert_eq!(notify_cancel(token), NOTIFY_STATUS_INVALID_TOKEN);
            assert_eq!(notify_cancel(-1), NOTIFY_STATUS_INVALID_TOKEN);
            object::release(queue);
        }
    }

    #[test]
    fn register_dispatch_requires_all_four_arguments() {
        use std::ptr::{null, null_mut};
        let name = c"com.rosemary.test".as_ptr();
        let mut output = -1;
        let out = &raw mut output;
        let queue = crate::dispatch::queue::main_queue() as *mut c_void;
        let handler = std::ptr::dangling_mut::<c_void>();
        for (name, out, queue, handler) in [
            (null(), out, queue, handler),
            (name, null_mut(), queue, handler),
            (name, out, null_mut(), handler),
            (name, out, queue, null_mut()),
        ] {
            // SAFETY: each missing argument is rejected before any pointer access.
            assert_eq!(
                unsafe { notify_register_dispatch(name, out, queue, handler) },
                NOTIFY_STATUS_INVALID_REQUEST
            );
        }
        assert_eq!(output, -1);
    }
}
