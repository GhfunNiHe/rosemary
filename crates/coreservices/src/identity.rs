//! OSServices `CSIdentity` and `CSIdentityQuery` surface.
//!
//! Only the running POSIX user exists here, so `CSIdentityQueryCreateForCurrentUser`
//! creates a query that `CSIdentityQueryExecute` populates with one `CSIdentity`
//! carrying a deterministic version-5-style UUID derived from `geteuid()`.

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use objc::class::Class;
use objc::object::Id;

#[repr(C)]
struct IdentityBody {
    isa: *const Class,
    uuid: CFTypeRef,
}

#[repr(C)]
struct QueryBody {
    isa: *const Class,
    executed: std::sync::atomic::AtomicBool,
}

fn identity_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class =
            corefoundation::base::register(c"__CSIdentity", None, size_of::<IdentityBody>(), true);
        objc::class::ptr(class) as usize
    });
    // SAFETY: registered once above for the process lifetime.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("__CSIdentity") }
}

fn query_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = corefoundation::base::register(
            c"__CSIdentityQuery",
            None,
            size_of::<QueryBody>(),
            true,
        );
        objc::class::ptr(class) as usize
    });
    // SAFETY: registered once above for the process lifetime.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("__CSIdentityQuery") }
}

/// Deterministic `CFUUIDRef` for the running user, interned once so repeated
/// queries return an identical UUID object and bytes.
fn current_user_identity() -> CFTypeRef {
    static IDENTITY: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *IDENTITY.get_or_init(|| {
        corefoundation::bootstrap();
        // SAFETY: `geteuid` has no preconditions.
        let uid = unsafe { libc::geteuid() };
        let uid_be = uid.to_be_bytes();
        let bytes: [u8; 16] = [
            0x52, 0x4d, 0x49, 0x44, // "RMID"
            0x00, 0x00, 0x40, 0x00, // version 4 nibble
            0x80, 0x00, // RFC 4122 variant
            0x00, 0x00, uid_be[0], uid_be[1], uid_be[2], uid_be[3],
        ];
        let uuid = corefoundation::uuid::constant(bytes);
        // SAFETY: `IdentityBody` is the registered layout of `identity_class()`.
        let body = unsafe { corefoundation::base::allocate::<IdentityBody>(identity_class()) };
        // SAFETY: freshly allocated instance, kept immortal for the process.
        unsafe { (*body).uuid = uuid };
        objc::arc::make_immortal(body as Id);
        body as usize
    }) as CFTypeRef
}

/// `CSIdentityQueryRef CSIdentityQueryCreateForCurrentUser(CFAllocatorRef)`
pub unsafe extern "C" fn CSIdentityQueryCreateForCurrentUser(_allocator: CFTypeRef) -> CFTypeRef {
    corefoundation::bootstrap();
    // SAFETY: `QueryBody` is the registered layout of `query_class()`.
    let body = unsafe { corefoundation::base::allocate::<QueryBody>(query_class()) };
    // SAFETY: freshly allocated instance; zeroed bytes already mean `false`,
    // written explicitly for clarity.
    unsafe {
        (*body)
            .executed
            .store(false, std::sync::atomic::Ordering::Release);
    }
    body as CFTypeRef
}

/// `Boolean CSIdentityQueryExecute(CSIdentityQueryRef query,
/// CSIdentityQueryFlags flags, CFErrorRef *error)`
pub unsafe extern "C" fn CSIdentityQueryExecute(
    query: CFTypeRef,
    _flags: u64,
    error: *mut CFTypeRef,
) -> u8 {
    if !error.is_null() {
        // SAFETY: nullable out-parameter, checked above.
        unsafe { *error = std::ptr::null() };
    }
    // SAFETY: checks `query` against this module's registered class.
    if !unsafe { corefoundation::base::is_kind_of(query, query_class()) } {
        return 0;
    }
    // SAFETY: verified instance of `query_class()`.
    unsafe {
        (*(query as *const QueryBody))
            .executed
            .store(true, std::sync::atomic::Ordering::Release);
    }
    1
}

/// `CFArrayRef CSIdentityQueryCopyResults(CSIdentityQueryRef query)`
pub unsafe extern "C" fn CSIdentityQueryCopyResults(query: CFTypeRef) -> CFTypeRef {
    // SAFETY: checks `query` against this module's registered class.
    if !unsafe { corefoundation::base::is_kind_of(query, query_class()) } {
        return std::ptr::null();
    }
    // SAFETY: verified instance of `query_class()`.
    let executed = unsafe {
        (*(query as *const QueryBody))
            .executed
            .load(std::sync::atomic::Ordering::Acquire)
    };
    let items: &[CFTypeRef] = if executed {
        &[current_user_identity()]
    } else {
        &[]
    };
    corefoundation::collections::new_array(items, Policy::from_type_callbacks(), false)
}

/// `CFUUIDRef CSIdentityGetUUID(CSIdentityRef identity)` — follows the Get rule.
pub unsafe extern "C" fn CSIdentityGetUUID(identity: CFTypeRef) -> CFTypeRef {
    // SAFETY: checks `identity` against this module's registered class.
    if !unsafe { corefoundation::base::is_kind_of(identity, identity_class()) } {
        return std::ptr::null();
    }
    // SAFETY: verified instance of `identity_class()`.
    unsafe { (*(identity as *const IdentityBody)).uuid }
}

/// Unused `_` keep `c_void` imported when all signatures spell `CFTypeRef`.
const _: Option<*const c_void> = None;

exports::exports! {
    functions {
        "CSIdentityGetUUID" => CSIdentityGetUUID,
        "CSIdentityQueryCopyResults" => CSIdentityQueryCopyResults,
        "CSIdentityQueryCreateForCurrentUser" => CSIdentityQueryCreateForCurrentUser,
        "CSIdentityQueryExecute" => CSIdentityQueryExecute,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn current_user_query_executes_and_yields_an_identity_with_a_uuid() {
        // SAFETY: fresh query and results created and released within the test.
        unsafe {
            let query = CSIdentityQueryCreateForCurrentUser(std::ptr::null());
            assert!(!query.is_null());

            let mut err: CFTypeRef = std::ptr::dangling();
            assert_eq!(CSIdentityQueryExecute(query, 0, &mut err), 1);
            assert!(err.is_null());

            let results = CSIdentityQueryCopyResults(query);
            assert!(!results.is_null());
            assert_eq!(corefoundation::api::CFArrayGetCount(results), 1);
            let identity = corefoundation::api::CFArrayGetValueAtIndex(results, 0);
            assert!(!identity.is_null());

            let uuid = CSIdentityGetUUID(identity);
            assert!(!uuid.is_null());
            let bytes = corefoundation::uuid::bytes_of(uuid).expect("a valid CFUUID");
            assert_eq!(&bytes[..4], b"RMID");

            corefoundation::api::CFRelease(results);
            corefoundation::api::CFRelease(query);
        }
    }
}
