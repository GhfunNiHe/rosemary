//! `CFError`, toll-free bridged with `NSError` as on macOS.
//!
//! Foundation registers `NSError` and gives it the methods an error answers, so
//! where that class is present this module builds its errors with Foundation's
//! own constructor and hands back an `NSError`. A process that has CoreFoundation
//! without Foundation still has `CFErrorCreate` - this crate's tests are one -
//! and gets `__CFError`, which answers the same four ways: `-domain`, `-code`,
//! `-userInfo` and `-localizedDescription`.

// The C spellings are the interface; renaming them would only hide it.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::api::CFAllocatorRef;
use crate::base::{CFIndex, CFTypeRef};

/// A `__CFError`: the `isa`, and the contents hanging off it.
#[repr(C)]
struct Body {
    isa: *const Class,
    contents: *mut Contents,
}

/// What an error is: domain and user info, both retained, and the code.
struct Contents {
    domain: CFTypeRef,
    code: CFIndex,
    user_info: CFTypeRef,
}

/// `__CFError`, the stand-in for a process with no `NSError` class.
fn own_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = crate::base::register(c"__CFError", None, size_of::<Body>(), false);
        for (sel, imp, types) in [
            ("domain", domain as *const c_void, c"@16@0:8"),
            ("code", code as *const c_void, c"q16@0:8"),
            ("userInfo", user_info as *const c_void, c"@16@0:8"),
            (
                "localizedDescription",
                localized_description as *const c_void,
                c"@16@0:8",
            ),
            (
                "description",
                localized_description as *const c_void,
                c"@16@0:8",
            ),
            ("dealloc", dealloc as *const c_void, c"v16@0:8"),
        ] {
            class.replace_method(objc::sel::get(sel), imp, types);
        }
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a pointer to a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// The contents of a `__CFError`, if `object` is one.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn contents<'a>(object: CFTypeRef) -> Option<&'a Contents> {
    if !unsafe { crate::base::is_kind_of(object, own_class()) } {
        return None;
    }
    // SAFETY: an instance of `own_class()` is a `Body` with live contents.
    unsafe {
        let body = object as *const Body;
        (!(*body).contents.is_null()).then(|| &*(*body).contents)
    }
}

unsafe extern "C" fn domain(receiver: Id, _sel: Sel) -> Id {
    match unsafe { contents(receiver as CFTypeRef) } {
        Some(c) => c.domain as Id,
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn code(receiver: Id, _sel: Sel) -> CFIndex {
    unsafe { contents(receiver as CFTypeRef) }.map_or(0, |c| c.code)
}

unsafe extern "C" fn user_info(receiver: Id, _sel: Sel) -> Id {
    match unsafe { contents(receiver as CFTypeRef) } {
        Some(c) => c.user_info as Id,
        None => std::ptr::null_mut(),
    }
}

/// `-localizedDescription`: the description the caller passed under
/// `NSLocalizedDescription`, or the sentence Foundation's `NSError` builds from
/// the domain and code.
unsafe extern "C" fn localized_description(receiver: Id, _sel: Sel) -> Id {
    let Some(c) = (unsafe { contents(receiver as CFTypeRef) }) else {
        return std::ptr::null_mut();
    };
    if !c.user_info.is_null() {
        let key = crate::string::from_bytes(b"NSLocalizedDescription", false);
        // SAFETY: the error retains the dictionary the caller passed, and `key`
        // is a string this call just made.
        let value = unsafe { crate::api::CFDictionaryGetValue(c.user_info, key) };
        // SAFETY: `key` is a string this call made.
        unsafe { crate::api::CFRelease(key) };
        if !value.is_null() {
            return value as Id;
        }
    }
    let domain = unsafe { crate::string::as_string(c.domain) }
        .map(|s| String::from_utf16_lossy(&s.utf16()))
        .unwrap_or_default();
    let text = format!(
        "The operation couldn't be completed. ({domain} error {}.)",
        c.code
    );
    let object = crate::string::from_bytes(text.as_bytes(), false);
    objc::arc::autorelease(object as Id)
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: `-dealloc` is reached with the last reference gone, and the
    // receiver is a `Body` whose contents came from `Box::into_raw`.
    unsafe {
        let body = receiver as *mut Body;
        if !(*body).contents.is_null() {
            let contents = Box::from_raw((*body).contents);
            objc::arc::release(contents.domain as Id);
            if !contents.user_info.is_null() {
                objc::arc::release(contents.user_info as Id);
            }
            (*body).contents = std::ptr::null_mut();
        }
    }
    objc::arc::finalize(receiver);
}

/// Whether `object` is an error: a `__CFError` or Foundation's `NSError`.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn is_error(object: CFTypeRef) -> bool {
    unsafe { crate::base::class_of(object) }.is_some_and(|class| {
        class
            .chain()
            .any(|k| matches!(k.name_str(), "__CFError" | "NSError"))
    })
}

/// `CFErrorRef CFErrorCreate(CFAllocatorRef allocator, CFStringRef domain,
/// CFIndex code, CFDictionaryRef userInfo)`.
///
/// Null unless `domain` is a string. Where Foundation is loaded the error is
/// its `NSError`, built with `+errorWithDomain:code:userInfo:` so that
/// `-isKindOfClass:` and every `-localized...` accessor answer; the constructor
/// autoreleases and a `Create` hands back +1. Without Foundation the error is
/// this module's own, which answers the same four ways.
pub unsafe extern "C" fn CFErrorCreate(
    _allocator: CFAllocatorRef,
    domain: CFTypeRef,
    code: CFIndex,
    user_info: CFTypeRef,
) -> CFTypeRef {
    if domain.is_null() || unsafe { crate::string::as_string(domain) }.is_none() {
        return std::ptr::null();
    }
    if let Some(class) = objc::class::lookup(c"NSError") {
        let sel = objc::sel::get("errorWithDomain:code:userInfo:");
        // SAFETY: `+errorWithDomain:code:userInfo:` is `id (Class, SEL, id,
        // NSInteger, id)`, installed by Foundation.
        let object = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, CFTypeRef, isize, CFTypeRef) -> Id =
                std::mem::transmute(objc::msg::entry());
            f(objc::class::ptr(class) as Id, sel, domain, code, user_info)
        };
        if object.is_null() {
            return std::ptr::null();
        }
        // The constructor autoreleases; a `Create` hands back +1.
        return objc::arc::retain(object) as CFTypeRef;
    }
    // SAFETY: `Body` begins with `isa` and is the layout `own_class` was
    // registered with.
    let body: *mut Body = unsafe { crate::base::allocate(own_class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    let contents = Contents {
        // SAFETY: the caller's live string and dictionary or null.
        domain: unsafe { crate::api::CFRetain(domain) },
        code,
        user_info: match user_info.is_null() {
            true => std::ptr::null(),
            // SAFETY: as above.
            false => unsafe { crate::api::CFRetain(user_info) },
        },
    };
    // SAFETY: a live instance whose second word is ours to fill in.
    unsafe { (*body).contents = Box::into_raw(Box::new(contents)) };
    body as CFTypeRef
}

/// `CFStringRef CFErrorGetDomain(CFErrorRef err)`.
///
/// Borrowed, as a `Get` is: the error holds the domain and the caller adds no
/// reference. Null for anything that is not an error.
pub unsafe extern "C" fn CFErrorGetDomain(error: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's object or null.
    if !unsafe { is_error(error) } {
        return std::ptr::null();
    }
    // SAFETY: a live error object; `-domain` answers its domain string.
    unsafe {
        let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        send(error as Id, objc::sel::get("domain")) as CFTypeRef
    }
}

exports::exports! {
    functions {
        "CFErrorCreate" => CFErrorCreate,
        "CFErrorGetDomain" => CFErrorGetDomain,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf8(object: CFTypeRef) -> Option<Vec<u8>> {
        // SAFETY: a live string or null.
        unsafe { crate::string::as_string(object) }.map(|s| s.utf8())
    }

    #[test]
    fn a_created_error_answers_its_domain_code_and_user_info() {
        crate::bootstrap();
        let domain = crate::string::from_bytes(b"NSOSStatusErrorDomain", false);
        let key = crate::string::from_bytes(b"NSLocalizedDescription", false);
        let value = crate::string::from_bytes(b"it broke", false);
        let info = crate::collections::new_dictionary(
            &[(key, value)],
            crate::callbacks::Policy::from_type_callbacks(),
            crate::callbacks::Policy::from_type_callbacks(),
            false,
        );
        // SAFETY: live objects this test made.
        unsafe {
            let error = CFErrorCreate(std::ptr::null(), domain, 42, info);
            assert!(!error.is_null());
            assert_eq!(
                utf8(CFErrorGetDomain(error)),
                Some(b"NSOSStatusErrorDomain".to_vec())
            );
            let parts = contents(error).expect("an error this runtime made");
            assert_eq!(parts.code, 42);
            assert_eq!(
                crate::collections::dictionary_view(parts.user_info).map(|d| d.len()),
                Some(1)
            );
            let description = parts.user_info;
            assert_eq!(utf8(description), None, "the user info is a dictionary");
            // The error retained both, so dropping the test's references leaves
            // them alive.
            crate::api::CFRelease(domain);
            crate::api::CFRelease(key);
            crate::api::CFRelease(value);
            crate::api::CFRelease(info);
            assert_eq!(
                utf8(CFErrorGetDomain(error)),
                Some(b"NSOSStatusErrorDomain".to_vec())
            );
            crate::api::CFRelease(error);
        }
    }

    #[test]
    fn a_null_or_non_string_domain_makes_no_error() {
        crate::bootstrap();
        let number = crate::collections::new_number(crate::collections::Number::Integer(1));
        // SAFETY: null, or objects this test made.
        unsafe {
            assert!(
                CFErrorCreate(std::ptr::null(), std::ptr::null(), 0, std::ptr::null()).is_null()
            );
            assert!(CFErrorCreate(std::ptr::null(), number, 0, std::ptr::null()).is_null());
            crate::api::CFRelease(number);
        }
    }

    #[test]
    fn the_domain_of_a_non_error_is_null() {
        crate::bootstrap();
        let string = crate::string::from_bytes(b"not an error", false);
        // SAFETY: null, or objects this test made.
        unsafe {
            assert!(CFErrorGetDomain(std::ptr::null()).is_null());
            assert!(CFErrorGetDomain(string).is_null());
            crate::api::CFRelease(string);
        }
    }

    /// The description a caller gets is the one it passed, and without one it
    /// is the sentence Foundation's `NSError` builds.
    #[test]
    fn an_error_without_a_description_synthesizes_one() {
        crate::bootstrap();
        let domain = crate::string::from_bytes(b"NSOSStatusErrorDomain", false);
        let key = crate::string::from_bytes(b"NSLocalizedDescription", false);
        let value = crate::string::from_bytes(b"it broke", false);
        let info = crate::collections::new_dictionary(
            &[(key, value)],
            crate::callbacks::Policy::from_type_callbacks(),
            crate::callbacks::Policy::from_type_callbacks(),
            false,
        );
        // SAFETY: live objects this test made.
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let described = CFErrorCreate(std::ptr::null(), domain, 1, info);
            let description = send(described as Id, objc::sel::get("localizedDescription"));
            assert_eq!(utf8(description as CFTypeRef), Some(b"it broke".to_vec()));
            crate::api::CFRelease(described);

            let bare = CFErrorCreate(std::ptr::null(), domain, -50, std::ptr::null());
            let description = send(bare as Id, objc::sel::get("localizedDescription"));
            assert_eq!(
                utf8(description as CFTypeRef),
                Some(
                    b"The operation couldn't be completed. (NSOSStatusErrorDomain error -50.)"
                        .to_vec()
                )
            );
            crate::api::CFRelease(bare);
            crate::api::CFRelease(domain);
            crate::api::CFRelease(key);
            crate::api::CFRelease(value);
            crate::api::CFRelease(info);
        }
    }
}
