//! CFNetwork's host resolution surface, after Apple's `<CFNetwork/CFHost.h>`
//! and `CFStreamCreatePairWithSocketToCFHost` from `<CFNetwork/CFSocketStream.h>`.
//!
//! A `CFHostRef` is an Objective-C object (`CFHost`) balanced by `CFRetain` and
//! `CFRelease`. Resolving `kCFHostAddresses` parses IP literals directly and
//! uses the host resolver for names, encoding each result as a Darwin
//! `struct sockaddr` (`sa_len`, `sa_family`, network-order port/address) inside
//! a `CFDataRef`.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};

use corefoundation::api::{Boolean, CFAllocatorRef};
use corefoundation::base::{CFIndex, CFTypeID, CFTypeRef};
use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

/// `CFHostInfoType`
pub const HOST_ADDRESSES: i32 = 0;

/// `CFStreamError`
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CFStreamError {
    pub domain: CFIndex, // SInt32 padded / CFIndex on 64-bit Darwin
    pub error: i32,
}

/// `CFHostClientContext`, as `<CFNetwork/CFHost.h>` lays it out.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct CFHostClientContext {
    pub version: CFIndex,
    pub info: *mut c_void,
    pub retain: Option<unsafe extern "C" fn(*mut c_void) -> *mut c_void>,
    pub release: Option<unsafe extern "C" fn(*mut c_void)>,
    pub copy_description: *const c_void,
}

/// `CFHostClientCallBack`: `void (*)(CFHostRef, CFHostInfoType, const CFStreamError *, void *)`
pub type CFHostClientCallBack =
    unsafe extern "C" fn(CFTypeRef, i32, *const CFStreamError, *mut c_void);

/// The object a `CFHostRef` is.
#[repr(C)]
struct HostBody {
    isa: *const c_void,
    /// From `Box::into_raw`, freed by `-dealloc`.
    host: *mut Mutex<Host>,
}

struct Host {
    name: String,
    resolved: bool,
    /// Borrowed `CFArrayRef` of `CFDataRef` Darwin `sockaddr` values, owned by
    /// this `Host` and released on re-resolution or `-dealloc`.
    addressing: CFTypeRef,
    client_callback: Option<CFHostClientCallBack>,
    client_info: *mut c_void,
    client_release: Option<unsafe extern "C" fn(*mut c_void)>,
    scheduled: bool,
}

// SAFETY: `client_info` is opaque caller state managed via `retain`/`release`,
// and `addressing` is an owned CoreFoundation array guarded by `Mutex<Host>`.
unsafe impl Send for Host {}

fn is_instance(object: CFTypeRef, class: &'static Class) -> bool {
    // SAFETY: nil or a live object, which is what the entry points are handed.
    !object.is_null()
        && unsafe { objc::object::class_of(object as Id) }.is_some_and(|c| std::ptr::eq(c, class))
}

fn host_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let class = corefoundation::base::register(c"CFHost", None, size_of::<HostBody>(), true);
        class.add_method(
            objc::sel::get("dealloc"),
            host_dealloc as *const c_void,
            c"v16@0:8",
        );
        class
    })
}

fn host_of<'a>(object: CFTypeRef) -> Option<&'a Mutex<Host>> {
    if !is_instance(object, host_class()) {
        return None;
    }
    // SAFETY: an instance of the host class, whose body `make_host` wrote.
    Some(unsafe { &*(*(object as *const HostBody)).host })
}

fn make_host(name: String) -> CFTypeRef {
    // SAFETY: `HostBody` is the layout the class was registered with.
    let body: *mut HostBody = unsafe { corefoundation::base::allocate(host_class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    let host = Box::new(Mutex::new(Host {
        name,
        resolved: false,
        addressing: std::ptr::null(),
        client_callback: None,
        client_info: std::ptr::null_mut(),
        client_release: None,
        scheduled: false,
    }));
    // SAFETY: freshly allocated.
    unsafe { (*body).host = Box::into_raw(host) };
    body as CFTypeRef
}

fn text_of(value: CFTypeRef) -> Option<String> {
    // SAFETY: null or a live object; `as_string` refuses anything but a string.
    let string = unsafe { corefoundation::string::as_string(value) }?;
    Some(String::from_utf8_lossy(&string.utf8()).into_owned())
}

fn release(object: CFTypeRef) {
    if !object.is_null() {
        objc::arc::release(object as Id);
    }
}

/// Encode an `IpAddr` into Darwin's `struct sockaddr` layout.
fn darwin_sockaddr(addr: IpAddr) -> Vec<u8> {
    const DARWIN_AF_INET: u8 = 2;
    const DARWIN_AF_INET6: u8 = 30;
    match addr {
        IpAddr::V4(v4) => {
            let mut buf = [0u8; 16];
            buf[0] = 16; // sa_len
            buf[1] = DARWIN_AF_INET; // sa_family
            buf[4..8].copy_from_slice(&v4.octets());
            buf.to_vec()
        }
        IpAddr::V6(v6) => {
            let mut buf = [0u8; 28];
            buf[0] = 28; // sa_len
            buf[1] = DARWIN_AF_INET6; // sa_family
            buf[8..24].copy_from_slice(&v6.octets());
            buf.to_vec()
        }
    }
}

fn resolve_addresses(name: &str) -> Vec<IpAddr> {
    if let Ok(ip) = name.parse::<IpAddr>() {
        return vec![ip];
    }
    if name.eq_ignore_ascii_case("localhost") {
        return vec![IpAddr::from([127, 0, 0, 1])];
    }
    let Ok(addrs) = (name, 0).to_socket_addrs() else {
        return Vec::new();
    };
    addrs.map(|addr| addr.ip()).collect()
}

fn build_addressing_array(addrs: &[IpAddr]) -> CFTypeRef {
    let mut datas = Vec::with_capacity(addrs.len());
    for &addr in addrs {
        let bytes = darwin_sockaddr(addr);
        // SAFETY: `bytes` is a live slice for the duration of the call.
        let data = unsafe {
            corefoundation::api::CFDataCreate(
                std::ptr::null(),
                bytes.as_ptr(),
                bytes.len() as CFIndex,
            )
        };
        if !data.is_null() {
            datas.push(data);
        }
    }
    let array = corefoundation::collections::new_array(
        &datas,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for data in datas {
        release(data);
    }
    array
}

fn set_addressing(host: &mut Host, addressing: CFTypeRef) {
    let old = std::mem::replace(&mut host.addressing, addressing);
    release(old);
}

/// `CFTypeID CFHostGetTypeID(void)`
pub unsafe extern "C" fn CFHostGetTypeID() -> CFTypeID {
    corefoundation::base::type_id_of(host_class())
}

/// `CFHostRef CFHostCreateWithName(CFAllocatorRef, CFStringRef hostname)`
pub unsafe extern "C" fn CFHostCreateWithName(
    _allocator: CFAllocatorRef,
    hostname: CFTypeRef,
) -> CFTypeRef {
    let Some(name) = text_of(hostname) else {
        return std::ptr::null();
    };
    make_host(name)
}

/// `Boolean CFHostSetClient(CFHostRef, CFHostClientCallBack, CFHostClientContext *)`
pub unsafe extern "C" fn CFHostSetClient(
    the_host: CFTypeRef,
    client_cb: Option<CFHostClientCallBack>,
    client_context: *mut CFHostClientContext,
) -> Boolean {
    let Some(mutex) = host_of(the_host) else {
        return 0;
    };
    let ctx = if client_context.is_null() {
        None
    } else {
        // SAFETY: caller supplied a readable `CFHostClientContext`.
        Some(unsafe { *client_context })
    };
    if ctx.is_some_and(|c| c.version != 0) {
        return 0;
    }
    let new_info = match ctx {
        Some(c) => match c.retain {
            Some(retain) if !c.info.is_null() => unsafe { retain(c.info) },
            _ => c.info,
        },
        None => std::ptr::null_mut(),
    };
    let new_release = ctx.and_then(|c| c.release);

    let (old_release, old_info) = {
        let mut host = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let old_release = std::mem::replace(&mut host.client_release, new_release);
        let old_info = std::mem::replace(&mut host.client_info, new_info);
        host.client_callback = client_cb;
        (old_release, old_info)
    };
    if let (Some(rel), false) = (old_release, old_info.is_null()) {
        // SAFETY: release paired with the previously retained info.
        unsafe { rel(old_info) };
    }
    1
}

/// `void CFHostScheduleWithRunLoop(CFHostRef, CFRunLoopRef, CFStringRef)`
pub unsafe extern "C" fn CFHostScheduleWithRunLoop(
    the_host: CFTypeRef,
    _run_loop: CFTypeRef,
    _run_loop_mode: CFTypeRef,
) {
    let Some(mutex) = host_of(the_host) else {
        return;
    };
    mutex.lock().unwrap_or_else(|e| e.into_inner()).scheduled = true;
}

/// `void CFHostUnscheduleFromRunLoop(CFHostRef, CFRunLoopRef, CFStringRef)`
pub unsafe extern "C" fn CFHostUnscheduleFromRunLoop(
    the_host: CFTypeRef,
    _run_loop: CFTypeRef,
    _run_loop_mode: CFTypeRef,
) {
    let Some(mutex) = host_of(the_host) else {
        return;
    };
    mutex.lock().unwrap_or_else(|e| e.into_inner()).scheduled = false;
}

/// `Boolean CFHostStartInfoResolution(CFHostRef, CFHostInfoType, CFStreamError *)`
pub unsafe extern "C" fn CFHostStartInfoResolution(
    the_host: CFTypeRef,
    info: i32,
    error: *mut CFStreamError,
) -> Boolean {
    let Some(mutex) = host_of(the_host) else {
        return 0;
    };
    if info != HOST_ADDRESSES {
        if !error.is_null() {
            // SAFETY: caller's out-parameter.
            unsafe {
                *error = CFStreamError {
                    domain: 1, // kCFStreamErrorDomainPOSIX
                    error: 22, // EINVAL
                };
            }
        }
        return 0;
    }
    let name = mutex.lock().unwrap_or_else(|e| e.into_inner()).name.clone();
    let addrs = resolve_addresses(&name);
    let array = build_addressing_array(&addrs);
    let (resolved, delivery) = {
        let mut host = mutex.lock().unwrap_or_else(|e| e.into_inner());
        set_addressing(&mut host, array);
        host.resolved = !addrs.is_empty();
        let delivery = if host.scheduled {
            host.client_callback.map(|cb| (cb, host.client_info))
        } else {
            None
        };
        (host.resolved, delivery)
    };
    if !resolved && !error.is_null() {
        // SAFETY: caller's out-parameter.
        unsafe {
            *error = CFStreamError {
                domain: 12, // kCFStreamErrorDomainNetDB
                error: 8,   // EAI_NONAME
            };
        }
    }
    if let Some((cb, client_info)) = delivery {
        let err = CFStreamError::default();
        let err_ptr = if resolved { std::ptr::null() } else { &err };
        // SAFETY: lock is dropped before invoking caller callback.
        unsafe { cb(the_host, info, err_ptr, client_info) };
    }
    resolved as Boolean
}

/// `void CFHostCancelInfoResolution(CFHostRef, CFHostInfoType)`
pub unsafe extern "C" fn CFHostCancelInfoResolution(the_host: CFTypeRef, _info: i32) {
    let Some(mutex) = host_of(the_host) else {
        return;
    };
    let mut host = mutex.lock().unwrap_or_else(|e| e.into_inner());
    host.scheduled = false;
}

/// `CFArrayRef CFHostGetAddressing(CFHostRef, Boolean *hasBeenResolved)`
pub unsafe extern "C" fn CFHostGetAddressing(
    the_host: CFTypeRef,
    has_been_resolved: *mut Boolean,
) -> CFTypeRef {
    let Some(mutex) = host_of(the_host) else {
        if !has_been_resolved.is_null() {
            // SAFETY: caller's out-parameter.
            unsafe { *has_been_resolved = 0 };
        }
        return std::ptr::null();
    };
    let host = mutex.lock().unwrap_or_else(|e| e.into_inner());
    if !has_been_resolved.is_null() {
        // SAFETY: caller's out-parameter.
        unsafe { *has_been_resolved = host.resolved as Boolean };
    }
    if host.addressing.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a live CFArray this host owns; returning +1 as Apple's does.
    unsafe { corefoundation::api::CFRetain(host.addressing) }
}

/// `void CFStreamCreatePairWithSocketToCFHost(CFAllocatorRef, CFHostRef, SInt32, CFReadStreamRef *, CFWriteStreamRef *)`
///
/// Off Darwin, socket pairs cannot be opened here; answers null streams.
pub unsafe extern "C" fn CFStreamCreatePairWithSocketToCFHost(
    _allocator: CFAllocatorRef,
    _host: CFTypeRef,
    _port: i32,
    read_stream: *mut CFTypeRef,
    write_stream: *mut CFTypeRef,
) {
    if !read_stream.is_null() {
        // SAFETY: caller's out-parameter.
        unsafe { *read_stream = std::ptr::null() };
    }
    if !write_stream.is_null() {
        // SAFETY: caller's out-parameter.
        unsafe { *write_stream = std::ptr::null() };
    }
}

unsafe extern "C" fn host_dealloc(receiver: Id, _sel: Sel) {
    let body = receiver as *mut HostBody;
    // SAFETY: `-dealloc` of a `HostBody` whose `host` came from `Box::into_raw`.
    let mutex = unsafe { Box::from_raw((*body).host) };
    let host = mutex.into_inner().unwrap_or_else(|e| e.into_inner());
    if let (Some(rel), false) = (host.client_release, host.client_info.is_null()) {
        // SAFETY: release paired with the previously retained info.
        unsafe { rel(host.client_info) };
    }
    release(host.addressing);
    objc::arc::finalize(receiver);
}

exports::exports! {
    functions {
        "CFHostGetTypeID" => CFHostGetTypeID,
        "CFHostCreateWithName" => CFHostCreateWithName,
        "CFHostSetClient" => CFHostSetClient,
        "CFHostScheduleWithRunLoop" => CFHostScheduleWithRunLoop,
        "CFHostUnscheduleFromRunLoop" => CFHostUnscheduleFromRunLoop,
        "CFHostStartInfoResolution" => CFHostStartInfoResolution,
        "CFHostCancelInfoResolution" => CFHostCancelInfoResolution,
        "CFHostGetAddressing" => CFHostGetAddressing,
        "CFStreamCreatePairWithSocketToCFHost" => CFStreamCreatePairWithSocketToCFHost,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize, Ordering};

    fn string(text: &str) -> CFTypeRef {
        corefoundation::string::from_bytes(text.as_bytes(), false)
    }

    #[test]
    fn host_type_id_and_create_with_name() {
        objc::bootstrap();
        unsafe {
            let tid = CFHostGetTypeID();
            assert_ne!(tid, 0);
            assert!(CFHostCreateWithName(std::ptr::null(), std::ptr::null()).is_null());
            let name = string("127.0.0.1");
            let host = CFHostCreateWithName(std::ptr::null(), name);
            release(name);
            assert!(!host.is_null());
            assert_eq!(corefoundation::base::type_id_of(host_class()), tid);
            release(host);
        }
    }

    #[test]
    fn host_resolves_loopback_and_reports_darwin_sockaddr() {
        objc::bootstrap();
        unsafe {
            let name = string("localhost");
            let host = CFHostCreateWithName(std::ptr::null(), name);
            release(name);
            let mut has_resolved: Boolean = 1;
            assert!(CFHostGetAddressing(host, &mut has_resolved).is_null());
            assert_eq!(has_resolved, 0);

            let mut err = CFStreamError::default();
            assert_eq!(CFHostStartInfoResolution(host, HOST_ADDRESSES, &mut err), 1);
            let arr = CFHostGetAddressing(host, &mut has_resolved);
            assert_eq!(has_resolved, 1);
            assert!(!arr.is_null());
            assert_eq!(corefoundation::api::CFArrayGetCount(arr), 1);
            let data = corefoundation::api::CFArrayGetValueAtIndex(arr, 0);
            let len = corefoundation::api::CFDataGetLength(data);
            assert_eq!(len, 16);
            let ptr = corefoundation::api::CFDataGetBytePtr(data);
            let bytes = std::slice::from_raw_parts(ptr, 16);
            assert_eq!(bytes[0], 16);
            assert_eq!(bytes[1], 2); // DARWIN_AF_INET
            assert_eq!(&bytes[4..8], &[127, 0, 0, 1]);
            release(arr);
            // Each call hands back a +1 reference the caller releases.
            let again = CFHostGetAddressing(host, &mut has_resolved);
            assert_eq!(has_resolved, 1);
            assert_eq!(corefoundation::api::CFArrayGetCount(again), 1);
            release(again);
            release(host);
        }
    }

    #[test]
    fn host_client_lifecycle_and_callback() {
        objc::bootstrap();
        static CALLED: AtomicBool = AtomicBool::new(false);
        static INFO_TYPE: AtomicI32 = AtomicI32::new(0);
        static RETAINED: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn retain_fn(p: *mut c_void) -> *mut c_void {
            RETAINED.fetch_add(1, Ordering::SeqCst);
            p
        }
        unsafe extern "C" fn release_fn(_p: *mut c_void) {
            RELEASED.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "C" fn client_cb(
            _host: CFTypeRef,
            info_type: i32,
            _error: *const CFStreamError,
            _info: *mut c_void,
        ) {
            CALLED.store(true, Ordering::SeqCst);
            INFO_TYPE.store(info_type, Ordering::SeqCst);
        }

        unsafe {
            let name = string("127.0.0.1");
            let host = CFHostCreateWithName(std::ptr::null(), name);
            release(name);
            let mut dummy: i32 = 42;
            let mut ctx = CFHostClientContext {
                version: 0,
                info: (&mut dummy as *mut i32).cast(),
                retain: Some(retain_fn),
                release: Some(release_fn),
                copy_description: std::ptr::null(),
            };
            assert_eq!(CFHostSetClient(host, Some(client_cb), &mut ctx), 1);
            assert_eq!(RETAINED.load(Ordering::SeqCst), 1);
            CFHostScheduleWithRunLoop(host, std::ptr::null(), std::ptr::null());
            assert_eq!(
                CFHostStartInfoResolution(host, HOST_ADDRESSES, std::ptr::null_mut()),
                1
            );
            assert!(CALLED.load(Ordering::SeqCst));
            assert_eq!(INFO_TYPE.load(Ordering::SeqCst), HOST_ADDRESSES);
            CFHostUnscheduleFromRunLoop(host, std::ptr::null(), std::ptr::null());
            CFHostCancelInfoResolution(host, HOST_ADDRESSES);
            assert_eq!(RELEASED.load(Ordering::SeqCst), 0);
            // Clearing the client releases the retained info at once.
            assert_eq!(CFHostSetClient(host, None, std::ptr::null_mut()), 1);
            assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
            release(host);
            assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
        }
    }

    #[test]
    fn stream_pair_to_host_clears_out_params() {
        unsafe {
            let mut read: CFTypeRef = 0x1 as CFTypeRef;
            let mut write: CFTypeRef = 0x1 as CFTypeRef;
            CFStreamCreatePairWithSocketToCFHost(
                std::ptr::null(),
                std::ptr::null(),
                80,
                &mut read,
                &mut write,
            );
            assert!(read.is_null());
            assert!(write.is_null());
        }
    }
}
