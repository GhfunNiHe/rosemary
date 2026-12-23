use std::ffi::{CStr, c_void};

use corefoundation::api::{CFDictionaryGetValue, CFDictionarySetValue};
use corefoundation::base::{CFTypeRef, interned_name};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

pub(crate) const ASSERTION_HANDLER_KEY: &str = "NSAssertionHandler";

#[repr(C)]
struct Exception {
    isa: *const c_void,
    name: Id,
    reason: Id,
    user_info: Id,
}

pub const INSTANCE_SIZE: usize = size_of::<Exception>();

/// # Safety
///
/// `receiver` must be an `NSException` this module made.
unsafe fn exception_of<'a>(receiver: Id) -> Option<&'a Exception> {
    let is_exception = unsafe { objc::object::class_of(receiver) }.is_some_and(|c| {
        objc::class::lookup(c"NSException").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    });
    // SAFETY: the check above says the storage is this module's.
    is_exception.then(|| unsafe { &*(receiver as *const Exception) })
}

unsafe extern "C" fn name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the caller sends to a live object.
    unsafe { exception_of(receiver) }.map_or(std::ptr::null_mut(), |e| e.name)
}

unsafe extern "C" fn reason(receiver: Id, _sel: Sel) -> Id {
    unsafe { exception_of(receiver) }.map_or(std::ptr::null_mut(), |e| e.reason)
}

unsafe extern "C" fn user_info(receiver: Id, _sel: Sel) -> Id {
    unsafe { exception_of(receiver) }.map_or(std::ptr::null_mut(), |e| e.user_info)
}

/// `+exceptionWithName:reason:userInfo:`, and the `-initWith...` it wraps.
unsafe extern "C" fn init(receiver: Id, _sel: Sel, name: Id, reason: Id, user_info: Id) -> Id {
    for object in [name, reason, user_info] {
        objc::arc::retain(object);
    }
    // SAFETY: `Exception` is the layout the class was registered with, and the
    // receiver is an instance of it.
    unsafe {
        let e = receiver as *mut Exception;
        (*e).name = name;
        (*e).reason = reason;
        (*e).user_info = user_info;
    }
    receiver
}

unsafe extern "C" fn exception_with(
    class: Id,
    _sel: Sel,
    name: Id,
    reason: Id,
    user_info: Id,
) -> Id {
    // SAFETY: `class` is `NSException`, which this module registered.
    let exception = unsafe {
        corefoundation::base::allocate::<Exception>(
            objc::class::from_ptr(class as *const objc::class::Class).expect("a class"),
        )
    } as Id;
    // SAFETY: a fresh instance, and the prototype above.
    unsafe {
        init(
            exception,
            objc::sel::get("initWithName:reason:userInfo:"),
            name,
            reason,
            user_info,
        )
    };
    objc::arc::autorelease(exception)
}

unsafe extern "C" fn current_handler(class: Id, _sel: Sel) -> Id {
    let thread = crate::thread::current();
    let dictionary = unsafe {
        darwin::call_as_darwin!(crate::send_scalar::<CFTypeRef>(thread, "threadDictionary"))
    }
    .expect("NSThread has a thread dictionary");
    let key = interned_name(ASSERTION_HANDLER_KEY) as CFTypeRef;
    let existing = unsafe { CFDictionaryGetValue(dictionary, key) };
    if !existing.is_null() {
        return existing as Id;
    }
    let handler = unsafe { darwin::call_as_darwin!(crate::send_scalar::<Id>(class, "new")) }
        .expect("NSAssertionHandler inherits +new");
    if !handler.is_null() {
        unsafe { CFDictionarySetValue(dictionary, key, handler.cast()) };
        objc::arc::release(handler);
    }
    unsafe { CFDictionaryGetValue(dictionary, key) as Id }
}

#[cfg(target_arch = "aarch64")]
type DarwinArguments<'args> = *const c_void;
#[cfg(not(target_arch = "aarch64"))]
type DarwinArguments<'args> = std::ffi::VaList<'args>;

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn failure_in_function() {
    core::arch::naked_asm!("mov x6, sp", "b {report}", report = sym report_function);
}

#[cfg(target_arch = "aarch64")]
#[unsafe(naked)]
unsafe extern "C" fn failure_in_method() {
    core::arch::naked_asm!("mov x7, sp", "b {report}", report = sym report_method);
}

#[cfg(not(target_arch = "aarch64"))]
darwin::variadic! {
    fn failure_in_function(receiver: Id, sel: Sel, function: Id, file: Id, line: isize, format: Id)
        => report_function;
    fn failure_in_method(receiver: Id, sel: Sel, method: Sel, object: Id, file: Id, line: isize, format: Id)
        => report_method;
}

pub fn is_assertion_failure(implementation: *const c_void) -> bool {
    implementation == failure_in_method as *const c_void
        || implementation == failure_in_function as *const c_void
}

unsafe extern "C" fn report_function(
    _receiver: Id,
    _sel: Sel,
    function: Id,
    file: Id,
    line: isize,
    format: Id,
    arguments: DarwinArguments<'_>,
) {
    let function = unsafe { crate::string::bytes(function) };
    let function = String::from_utf8_lossy(&function);
    unsafe { report_failure(&function, file, line, format, arguments) }
}

unsafe extern "C" fn report_method(
    _receiver: Id,
    _sel: Sel,
    method: Sel,
    object: Id,
    file: Id,
    line: isize,
    format: Id,
    arguments: DarwinArguments<'_>,
) {
    let (sign, class) = match unsafe { objc::object::class_of(object) } {
        Some(class) if class.is_meta() => ('+', class.name_str()),
        Some(class) => ('-', class.name_str()),
        None => ('-', "nil"),
    };
    let selector = match method.is_null() {
        true => c"(null)",
        false => unsafe { CStr::from_ptr(objc::sel::name(method)) },
    }
    .to_string_lossy();
    let location = format!("{sign}[{class} {selector}]");
    unsafe { report_failure(&location, file, line, format, arguments) }
}

unsafe fn assertion_exception(reason: Id) -> Id {
    let class = objc::class::lookup(c"NSException").expect("NSException");
    unsafe {
        exception_with(
            objc::class::ptr(class) as Id,
            objc::sel::get("exceptionWithName:reason:userInfo:"),
            interned_name("NSInternalInconsistencyException") as Id,
            reason,
            std::ptr::null_mut(),
        )
    }
}

/// Build an unprocessed exception for the guest's objc_exception_throw.
///
/// # Safety
///
/// `format` must be a live string escaped by the variadic message bridge.
pub unsafe fn rendered_assertion_exception(format: Id) -> Id {
    let bytes = crate::string::unescape_rendered(&unsafe { crate::string::bytes(format) });
    let reason = objc::arc::autorelease(corefoundation::string::from_bytes(&bytes, false) as Id);
    unsafe { assertion_exception(reason) }
}

unsafe fn report_failure(
    location: &str,
    file: Id,
    line: isize,
    format: Id,
    arguments: DarwinArguments<'_>,
) -> ! {
    let string = objc::class::lookup(c"NSString").expect("NSString");
    let init = objc::sel::get("initWithFormat:arguments:");
    let reason = match string.method(init) {
        Some(method) => {
            let render: unsafe extern "C" fn(Id, Sel, Id, DarwinArguments<'_>) -> Id =
                unsafe { std::mem::transmute(method.implementation()) };
            let shell = objc::object::create_instance(string, 0);
            objc::arc::autorelease(unsafe {
                darwin::call_as_darwin!(render(shell, init, format, arguments))
            })
        }
        None => {
            let rendered =
                crate::string::unescape_rendered(&unsafe { crate::string::bytes(format) });
            objc::arc::autorelease(corefoundation::string::from_bytes(&rendered, false) as Id)
        }
    };
    let exception = unsafe { assertion_exception(reason) };
    let preprocess = objc::api::exception_preprocessor();
    let thrown = unsafe { darwin::call_as_darwin!(preprocess(exception)) };
    let file = unsafe { crate::string::bytes(file) };
    let file = String::from_utf8_lossy(&file);
    // FIXME (ACCURACY): Foundation cannot unwind through host frames.
    if let Some(thrown) = unsafe { exception_of(thrown) } {
        let name = unsafe { crate::string::bytes(thrown.name) };
        let reason = unsafe { crate::string::bytes(thrown.reason) };
        objc::fail!(
            "{}: assertion failure in {location}, {file}:{line}: {}",
            String::from_utf8_lossy(&name),
            String::from_utf8_lossy(&reason)
        );
    }
    objc::fail!("assertion failure in {location}, {file}:{line}: exception {thrown:p}");
}

pub(crate) fn install() {
    let class = corefoundation::base::register(c"NSException", None, INSTANCE_SIZE, false);
    class_methods!(class, {
        "exceptionWithName:reason:userInfo:" => exception_with, c"@40@0:8@16@24@32";
    });
    methods!(class, {
        "initWithName:reason:userInfo:" => init, c"@40@0:8@16@24@32";
        "name" => name, c"@16@0:8";
        "reason" => reason, c"@16@0:8";
        "userInfo" => user_info, c"@16@0:8";
    });

    let handler = corefoundation::base::abstract_class(c"NSAssertionHandler", None);
    class_methods!(handler, {
        "currentHandler" => current_handler, c"@16@0:8";
    });
    methods!(handler, {
        "handleFailureInFunction:file:lineNumber:description:" => failure_in_function, c"v48@0:8@16@24q32@40";
        "handleFailureInMethod:object:file:lineNumber:description:" => failure_in_method, c"v56@0:8:16@24@32q40@48";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn handler() -> Id {
        let class = objc::class::lookup(c"NSAssertionHandler").unwrap();
        unsafe { crate::send_scalar(objc::class::ptr(class) as Id, "currentHandler").unwrap() }
    }

    #[test]
    fn current_handler_follows_replacement_and_removal_in_the_thread_dictionary() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSAssertionHandler").unwrap();
        let custom = corefoundation::base::abstract_class(c"TestAssertionHandler", Some(class));
        let thread = crate::thread::current();
        let dictionary =
            unsafe { crate::send_scalar::<CFTypeRef>(thread, "threadDictionary") }.unwrap();
        let key = crate::string::from_str("NSAssertionHandler");
        let default = handler();
        assert!(!default.is_null());
        assert_eq!(handler(), default);
        unsafe {
            assert_eq!(CFDictionaryGetValue(dictionary, key.cast()), default.cast());
            let replacement = objc::object::create_instance(custom, 0);
            CFDictionarySetValue(dictionary, key.cast(), replacement.cast());
            objc::arc::release(replacement);
            assert_eq!(handler(), replacement);
            corefoundation::api::CFDictionaryRemoveValue(dictionary, key.cast());
            assert!(std::ptr::eq(
                objc::object::class_of(handler()).unwrap(),
                class
            ));
        }
        objc::arc::release(key);
    }

    #[test]
    fn threads_have_distinct_default_assertion_handlers() {
        crate::bootstrap();
        let first = handler();
        let other = std::thread::spawn(|| handler() as usize).join().unwrap();
        assert_ne!(other, 0);
        assert_ne!(first as usize, other);
        assert_eq!(first, handler());
    }

    #[test]
    fn translated_assertion_builds_an_exception_without_reinterpreting_percent_signs() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let format = crate::string::from_str("progress: 50%% (%%@)");
        unsafe {
            let object = rendered_assertion_exception(format);
            let exception = exception_of(object).unwrap();
            assert_eq!(
                crate::string::bytes(exception.name),
                b"NSInternalInconsistencyException"
            );
            assert_eq!(
                crate::string::bytes(exception.reason),
                b"progress: 50% (%@)"
            );
            assert!(exception.user_info.is_null());
        }
        objc::arc::release(format);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn an_exception_reports_the_three_it_was_made_with() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSException").expect("NSException");
        let text = crate::string::from_str("NSRangeException");
        let why = crate::string::from_str("out of bounds");
        // SAFETY: the prototypes the selectors declare.
        unsafe {
            let e = exception_with(
                objc::class::ptr(class) as Id,
                objc::sel::get("exceptionWithName:reason:userInfo:"),
                text,
                why,
                std::ptr::null_mut(),
            );
            assert_eq!(name(e, objc::sel::get("name")), text);
            assert_eq!(reason(e, objc::sel::get("reason")), why);
            assert!(user_info(e, objc::sel::get("userInfo")).is_null());
        }
    }
}
