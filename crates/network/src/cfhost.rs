//! CFNetwork's host resolution surface, after Apple's `<CFNetwork/CFHost.h>`
//! and `CFStreamCreatePairWithSocketToCFHost` from `<CFNetwork/CFSocketStream.h>`.
//!
//! A `CFHostRef` is an Objective-C object (`CFHost`) balanced by `CFRetain` and
//! `CFRelease`. Resolving `kCFHostAddresses` parses IP literals directly and
//! uses the host resolver for names, encoding each result as a Darwin
//! `struct sockaddr` (`sa_len`, `sa_family`, network-order port/address) inside
//! a `CFDataRef`.
#![allow(non_snake_case)]

use std::collections::{BTreeMap, VecDeque};
use std::ffi::c_void;
use std::mem::ManuallyDrop;
use std::net::{IpAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};

use corefoundation::api::{Boolean, CFAllocatorRef};
use corefoundation::base::{CFIndex, CFTypeID, CFTypeRef};
use corefoundation::runloop::{self, RunLoop, Source};
use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

/// `CFHostInfoType`
pub const HOST_ADDRESSES: i32 = 0;

/// `CFStreamErrorDomain`
const STREAM_ERROR_DOMAIN_POSIX: CFIndex = 1;
const STREAM_ERROR_DOMAIN_NETDB: CFIndex = 12;
/// Darwin POSIX error codes.
const EINVAL: i32 = 22;
const ENOTSUP: i32 = 45;
/// Darwin `EAI_NONAME`.
const EAI_NONAME: i32 = 8;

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
    /// From `Arc::into_raw`, released by `-dealloc`.
    host: *const Mutex<Host>,
}

/// Retains a `CFHostRef` across a background resolution and its queued
/// run loop delivery so `the_host` stays valid when the callback runs.
struct RetainedHost(usize);

impl RetainedHost {
    fn retain(host: CFTypeRef) -> Self {
        objc::arc::retain(host as Id);
        Self(host as usize)
    }

    fn as_ref(&self) -> CFTypeRef {
        self.0 as CFTypeRef
    }
}

impl Drop for RetainedHost {
    fn drop(&mut self) {
        // A worker thread dropping the final reference may trigger `-dealloc`
        // and a guest client release callback, so ensure Darwin thread context.
        let _darwin = darwin::tls::DarwinThread::enter();
        release(self.0 as CFTypeRef);
    }
}

struct Schedule {
    run_loop_ptr: usize,
    mode: String,
    loop_ref: Option<Weak<RunLoop>>,
    source: Option<Arc<Source>>,
}

struct PendingDelivery {
    request_id: u64,
    host: RetainedHost,
    info: i32,
    error: Option<CFStreamError>,
    callback: CFHostClientCallBack,
    registration: Arc<ClientRegistration>,
}

static NEXT_SOURCE_TOKEN: AtomicUsize = AtomicUsize::new(1);
static HOST_SOURCES: Mutex<BTreeMap<usize, Weak<Mutex<Host>>>> = Mutex::new(BTreeMap::new());

fn borrow_run_loop(ptr: CFTypeRef) -> Option<Arc<RunLoop>> {
    if ptr.is_null() || !runloop::is_noted::<RunLoop>(ptr as usize) {
        return None;
    }
    // SAFETY: `is_noted` confirmed `ptr` is a live `Arc<RunLoop>` owned by
    // `corefoundation::runloop`.
    let borrowed = ManuallyDrop::new(unsafe { Arc::from_raw(ptr as *const RunLoop) });
    Some(Arc::clone(&borrowed))
}

unsafe extern "C" fn source_perform(info: *mut c_void) {
    let token = info as usize;
    let Some(weak_host) = HOST_SOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&token)
        .cloned()
    else {
        return;
    };
    let Some(host_arc) = weak_host.upgrade() else {
        HOST_SOURCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        return;
    };
    loop {
        let (delivery, deliver) = {
            let mut host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
            let Some(delivery) = host.pending_deliveries.pop_front() else {
                break;
            };
            host.inflight.retain(|&(id, _)| id != delivery.request_id);
            let was_cancelled = host.cancelled_requests.contains(&delivery.request_id);
            if was_cancelled {
                host.cancelled_requests
                    .retain(|&id| id != delivery.request_id);
            }
            let deliver = !was_cancelled
                && host
                    .client
                    .as_ref()
                    .is_some_and(|c| Arc::ptr_eq(&c.registration, &delivery.registration))
                && !live_sources(&host.schedules).is_empty();
            (delivery, deliver)
        };
        if deliver {
            let err_ptr = delivery
                .error
                .as_ref()
                .map_or(std::ptr::null(), |e| e as *const CFStreamError);
            let client_info = delivery.registration.info;
            let callback = delivery.callback;
            let the_host = delivery.host.as_ref();
            // SAFETY: the caller's callback runs on the scheduled run loop thread
            // in a Darwin thread context while `host` and `registration` stay alive.
            unsafe {
                darwin::call_as_darwin!((callback)(the_host, delivery.info, err_ptr, client_info))
            };
        }
        // Drop outside the host lock so `RetainedHost`/`ClientRegistration`
        // destructors never re-enter `host_arc`.
        drop(delivery);
    }
}

/// A client context `CFHostSetClient` took ownership of: the retained `info`
/// and the callback that releases it. Shared by reference count so a delivery
/// in progress keeps `info` alive however `CFHostSetClient` is raced.
struct ClientRegistration {
    info: *mut c_void,
    release: Option<unsafe extern "C" fn(*mut c_void)>,
}

impl Drop for ClientRegistration {
    fn drop(&mut self) {
        // SAFETY: `release` is paired with the retain `CFHostSetClient` did.
        if let (Some(release), false) = (self.release, self.info.is_null()) {
            unsafe { darwin::call_as_darwin!(release(self.info)) };
        }
    }
}

// SAFETY: `info` is opaque caller state only touched through its own callbacks,
// and a registration is shared across threads only through its `Arc`.
unsafe impl Send for ClientRegistration {}
unsafe impl Sync for ClientRegistration {}

/// A registered client: its callback and the shared context it runs with.
struct Client {
    callback: CFHostClientCallBack,
    registration: Arc<ClientRegistration>,
}

struct Host {
    name: String,
    resolved: bool,
    /// Borrowed `CFArrayRef` of `CFDataRef` Darwin `sockaddr` values, owned by
    /// this `Host` and released on re-resolution or `-dealloc`.
    addressing: CFTypeRef,
    /// The registered client, if any. Replacing or clearing it drops the last
    /// reference, releasing the retained `info`.
    client: Option<Client>,
    /// Registered run loop scheduling entries.
    schedules: Vec<Schedule>,
    /// Token stored in `HOST_SOURCES` so run loop source callbacks can reach
    /// this host without holding a strong reference cycle.
    source_token: usize,
    /// Resolved results awaiting delivery on a scheduled run loop.
    pending_deliveries: VecDeque<PendingDelivery>,
    /// Serial for `CFHostStartInfoResolution`, so a cancel can target one
    /// request without disturbing a concurrent one for the same info type.
    next_request: u64,
    /// The `(request, info_type)` pairs currently resolving.
    inflight: Vec<(u64, i32)>,
    /// Request serials cancelled via `CFHostCancelInfoResolution`.
    cancelled_requests: Vec<u64>,
}

// SAFETY: the client `info` is opaque caller state managed via its
// retain/release callbacks, and `addressing` is an owned CoreFoundation array,
// all guarded by `Mutex<Host>`.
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

fn host_arc(object: CFTypeRef) -> Option<Arc<Mutex<Host>>> {
    if !is_instance(object, host_class()) {
        return None;
    }
    // SAFETY: an instance of the host class, whose body `make_host` wrote with
    // `Arc::into_raw`.
    let ptr = unsafe { (*(object as *const HostBody)).host };
    let borrowed = ManuallyDrop::new(unsafe { Arc::from_raw(ptr) });
    Some(Arc::clone(&borrowed))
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
    let source_token = NEXT_SOURCE_TOKEN.fetch_add(1, Ordering::Relaxed);
    let host = Arc::new(Mutex::new(Host {
        name,
        resolved: false,
        addressing: std::ptr::null(),
        client: None,
        schedules: Vec::new(),
        source_token,
        pending_deliveries: VecDeque::new(),
        next_request: 0,
        inflight: Vec::new(),
        cancelled_requests: Vec::new(),
    }));
    HOST_SOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(source_token, Arc::downgrade(&host));
    // SAFETY: freshly allocated.
    unsafe { (*body).host = Arc::into_raw(host) };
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
    // Build the new client, taking an owned reference to the info a retain
    // callback makes. A null callback removes the client regardless of any
    // context, as Quartz does.
    let new_client = match client_cb {
        Some(callback) => {
            let (info, release) = match ctx {
                Some(c) => {
                    let info = match c.retain {
                        Some(retain) if !c.info.is_null() => unsafe {
                            darwin::call_as_darwin!(retain(c.info))
                        },
                        _ => c.info,
                    };
                    (info, c.release)
                }
                None => (std::ptr::null_mut(), None),
            };
            Some(Client {
                callback,
                registration: Arc::new(ClientRegistration { info, release }),
            })
        }
        None => None,
    };
    // Replace under the lock, then drop the old client and any drained
    // deliveries outside it so release callbacks never run while locked.
    let (old, drained) = {
        let mut host = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let clearing = new_client.is_none();
        let old = std::mem::replace(&mut host.client, new_client);
        let drained = if clearing {
            let drained = std::mem::take(&mut host.pending_deliveries);
            for delivery in &drained {
                host.inflight.retain(|&(id, _)| id != delivery.request_id);
                host.cancelled_requests
                    .retain(|&id| id != delivery.request_id);
            }
            drained
        } else {
            VecDeque::new()
        };
        (old, drained)
    };
    drop(drained);
    drop(old);
    1
}

/// `void CFHostScheduleWithRunLoop(CFHostRef, CFRunLoopRef, CFStringRef)`
pub unsafe extern "C" fn CFHostScheduleWithRunLoop(
    the_host: CFTypeRef,
    run_loop: CFTypeRef,
    run_loop_mode: CFTypeRef,
) {
    let Some(host_arc) = host_arc(the_host) else {
        return;
    };
    let mode = text_of(run_loop_mode).unwrap_or_else(|| runloop::DEFAULT_MODE.to_string());
    let run_loop_ptr = run_loop as usize;
    let (already, source_token) = {
        let host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
        let exists = host
            .schedules
            .iter()
            .any(|s| s.run_loop_ptr == run_loop_ptr && s.mode == mode);
        (exists, host.source_token)
    };
    if already {
        return;
    }
    let (loop_ref, source) = match borrow_run_loop(run_loop) {
        Some(loop_arc) => {
            let source = runloop::new_source(Some(source_perform), source_token);
            loop_arc.add_source(&source, &mode);
            (Some(Arc::downgrade(&loop_arc)), Some(source))
        }
        None => (None, None),
    };
    let mut host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
    if host
        .schedules
        .iter()
        .any(|s| s.run_loop_ptr == run_loop_ptr && s.mode == mode)
    {
        drop(host);
        if let (Some(loop_arc), Some(source)) = (loop_ref.and_then(|w| w.upgrade()), source) {
            loop_arc.remove_source(&source, &mode);
            source.invalidate();
        }
        return;
    }
    host.schedules.push(Schedule {
        run_loop_ptr,
        mode,
        loop_ref,
        source,
    });
}

/// `void CFHostUnscheduleFromRunLoop(CFHostRef, CFRunLoopRef, CFStringRef)`
pub unsafe extern "C" fn CFHostUnscheduleFromRunLoop(
    the_host: CFTypeRef,
    run_loop: CFTypeRef,
    run_loop_mode: CFTypeRef,
) {
    let Some(mutex) = host_of(the_host) else {
        return;
    };
    let mode = text_of(run_loop_mode).unwrap_or_else(|| runloop::DEFAULT_MODE.to_string());
    let run_loop_ptr = run_loop as usize;
    let mut removed = Vec::new();
    let mut drained = VecDeque::new();
    {
        let mut host = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let mut i = 0;
        while i < host.schedules.len() {
            if host.schedules[i].run_loop_ptr == run_loop_ptr && host.schedules[i].mode == mode {
                removed.push(host.schedules.remove(i));
            } else {
                i += 1;
            }
        }
        if live_sources(&host.schedules).is_empty() {
            drained = std::mem::take(&mut host.pending_deliveries);
            for delivery in &drained {
                host.inflight.retain(|&(id, _)| id != delivery.request_id);
                host.cancelled_requests
                    .retain(|&id| id != delivery.request_id);
            }
        }
    }
    for schedule in removed {
        if let (Some(loop_arc), Some(source)) =
            (schedule.loop_ref.and_then(|w| w.upgrade()), schedule.source)
        {
            loop_arc.remove_source(&source, &schedule.mode);
            source.invalidate();
        }
    }
    // Drop drained deliveries outside the lock to break `Host -> PendingDelivery -> Host`
    // cycles and avoid calling client release callbacks while locked.
    drop(drained);
}

/// Marks the newest in-flight request for `info` cancelled, by its serial. A
/// cancel targets one request, so it never clears another request's mark.
fn cancel_latest(inflight: &[(u64, i32)], cancelled: &mut Vec<u64>, info: i32) {
    if let Some(&(id, _)) = inflight.iter().rev().find(|(_, i)| *i == info)
        && !cancelled.contains(&id)
    {
        cancelled.push(id);
    }
}

fn live_sources(schedules: &[Schedule]) -> Vec<Arc<Source>> {
    schedules
        .iter()
        .filter_map(|s| {
            s.loop_ref.as_ref()?.upgrade()?;
            let source = s.source.as_ref()?;
            source.is_valid().then(|| Arc::clone(source))
        })
        .collect()
}

fn enqueue_and_signal(
    mutex: &Mutex<Host>,
    request_id: u64,
    retained_host: RetainedHost,
    info: i32,
    error: Option<CFStreamError>,
) {
    let mut dropped_host = Some(retained_host);
    let sources = {
        let mut host = mutex.lock().unwrap_or_else(|e| e.into_inner());
        let cancelled = host.cancelled_requests.contains(&request_id);
        let sources = live_sources(&host.schedules);
        if cancelled || host.client.is_none() || sources.is_empty() {
            host.inflight.retain(|&(id, _)| id != request_id);
            host.cancelled_requests.retain(|&id| id != request_id);
            Vec::new()
        } else {
            let client = host.client.as_ref().expect("checked above");
            let delivery = PendingDelivery {
                request_id,
                host: dropped_host.take().expect("owned"),
                info,
                error,
                callback: client.callback,
                registration: Arc::clone(&client.registration),
            };
            host.pending_deliveries.push_back(delivery);
            sources
        }
    };
    // Release any unqueued host handle outside the lock so `-dealloc` never
    // re-enters this mutex.
    drop(dropped_host);
    for source in sources {
        source.deliver();
    }
}

/// `Boolean CFHostStartInfoResolution(CFHostRef, CFHostInfoType, CFStreamError *)`
pub unsafe extern "C" fn CFHostStartInfoResolution(
    the_host: CFTypeRef,
    info: i32,
    error: *mut CFStreamError,
) -> Boolean {
    let Some(host_arc) = host_arc(the_host) else {
        return 0;
    };
    let (is_async, has_live_schedule, name) = {
        let host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
        let scheduled = host.client.is_some() && !host.schedules.is_empty();
        let live = !live_sources(&host.schedules).is_empty();
        (scheduled, live, host.name.clone())
    };
    if is_async && !has_live_schedule {
        // FIXME (ACCURACY): cannot post an async CFHost callback to an
        // unrecognized CFRunLoopRef; reject explicitly instead of calling the
        // client synchronously on the caller thread.
        let err = CFStreamError {
            domain: STREAM_ERROR_DOMAIN_POSIX,
            error: ENOTSUP,
        };
        if !error.is_null() {
            // SAFETY: caller's out-parameter.
            unsafe { *error = err };
        }
        return 0;
    }
    if info != HOST_ADDRESSES {
        let err = CFStreamError {
            domain: STREAM_ERROR_DOMAIN_POSIX,
            error: EINVAL,
        };
        if !error.is_null() {
            // SAFETY: caller's out-parameter.
            unsafe { *error = err };
        }
        if is_async {
            let request_id = {
                let mut host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
                host.next_request = host.next_request.wrapping_add(1);
                let id = host.next_request;
                host.inflight.push((id, info));
                id
            };
            enqueue_and_signal(
                &host_arc,
                request_id,
                RetainedHost::retain(the_host),
                info,
                Some(err),
            );
        }
        return 0;
    }
    // Register this request under its own serial so a concurrent cancel of the
    // same info cannot clear this request's mark or vice versa.
    let request_id = {
        let mut host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
        host.next_request = host.next_request.wrapping_add(1);
        let id = host.next_request;
        host.inflight.push((id, info));
        id
    };
    if is_async {
        let retained_host = RetainedHost::retain(the_host);
        let worker_host = Arc::clone(&host_arc);
        std::thread::spawn(move || {
            let addrs = resolve_addresses(&name);
            let array = build_addressing_array(&addrs);
            let outcome = {
                let mut host = worker_host.lock().unwrap_or_else(|e| e.into_inner());
                let cancelled = host.cancelled_requests.contains(&request_id);
                if cancelled {
                    host.inflight.retain(|&(id, _)| id != request_id);
                    host.cancelled_requests.retain(|&id| id != request_id);
                    None
                } else {
                    set_addressing(&mut host, array);
                    host.resolved = !addrs.is_empty();
                    Some(host.resolved)
                }
            };
            let Some(resolved) = outcome else {
                release(array);
                drop(retained_host);
                return;
            };
            let err = (!resolved).then_some(CFStreamError {
                domain: STREAM_ERROR_DOMAIN_NETDB,
                error: EAI_NONAME,
            });
            enqueue_and_signal(&worker_host, request_id, retained_host, info, err);
        });
        return 1;
    }
    let addrs = resolve_addresses(&name);
    let array = build_addressing_array(&addrs);
    let resolved = {
        let mut host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
        host.inflight.retain(|&(id, _)| id != request_id);
        let cancelled = host.cancelled_requests.contains(&request_id);
        host.cancelled_requests.retain(|&id| id != request_id);
        if cancelled {
            release(array);
            return 0;
        }
        set_addressing(&mut host, array);
        host.resolved = !addrs.is_empty();
        host.resolved
    };
    if !resolved && !error.is_null() {
        let err = CFStreamError {
            domain: STREAM_ERROR_DOMAIN_NETDB,
            error: EAI_NONAME,
        };
        // SAFETY: caller's out-parameter.
        unsafe { *error = err };
    }
    resolved as Boolean
}

/// `void CFHostCancelInfoResolution(CFHostRef, CFHostInfoType)`
pub unsafe extern "C" fn CFHostCancelInfoResolution(the_host: CFTypeRef, info: i32) {
    let Some(mutex) = host_of(the_host) else {
        return;
    };
    let mut guard = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let host = &mut *guard;
    cancel_latest(&host.inflight, &mut host.cancelled_requests, info);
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
    // Under the CoreFoundation Get Rule the array is borrowed from the host.
    host.addressing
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
    // SAFETY: `-dealloc` of a `HostBody` whose `host` came from `Arc::into_raw`.
    let host_arc = unsafe { Arc::from_raw((*body).host) };
    let (token, schedules, client, pending, addressing) = {
        let mut host = host_arc.lock().unwrap_or_else(|e| e.into_inner());
        (
            host.source_token,
            std::mem::take(&mut host.schedules),
            host.client.take(),
            std::mem::take(&mut host.pending_deliveries),
            std::mem::replace(&mut host.addressing, std::ptr::null()),
        )
    };
    HOST_SOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&token);
    for schedule in schedules {
        if let (Some(loop_ref), Some(source)) = (
            schedule.loop_ref.and_then(|weak| weak.upgrade()),
            schedule.source,
        ) {
            loop_ref.remove_source(&source, &schedule.mode);
            source.invalidate();
        }
    }
    // Release owned callbacks, deliveries and addressing with the host lock free.
    drop(pending);
    drop(client);
    release(addressing);
    drop(host_arc);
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
            // Borrowed (unretained): each call answers the host's own array.
            let again = CFHostGetAddressing(host, &mut has_resolved);
            assert_eq!(has_resolved, 1);
            assert_eq!(again, arr);
            assert_eq!(corefoundation::api::CFArrayGetCount(again), 1);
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
            let rl = corefoundation::api::CFRunLoopGetCurrent();
            let mode = string("kCFRunLoopDefaultMode");
            CFHostScheduleWithRunLoop(host, rl, mode);
            assert_eq!(
                CFHostStartInfoResolution(host, HOST_ADDRESSES, std::ptr::null_mut()),
                1
            );
            // Async resolution delivers on the scheduled run loop, not synchronously.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while !CALLED.load(Ordering::SeqCst) && std::time::Instant::now() < deadline {
                corefoundation::api::CFRunLoopRunInMode(mode, 0.05, 1);
            }
            assert!(CALLED.load(Ordering::SeqCst));
            assert_eq!(INFO_TYPE.load(Ordering::SeqCst), HOST_ADDRESSES);
            CFHostUnscheduleFromRunLoop(host, rl, mode);
            release(mode);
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
    fn host_cancel_keeps_schedule_and_error_callback_matches_sync_error() {
        objc::bootstrap();
        static LAST_DOMAIN: AtomicI32 = AtomicI32::new(0);
        static LAST_ERROR: AtomicI32 = AtomicI32::new(0);
        static CALLBACK_COUNT: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn err_cb(
            _host: CFTypeRef,
            _info_type: i32,
            error: *const CFStreamError,
            _info: *mut c_void,
        ) {
            CALLBACK_COUNT.fetch_add(1, Ordering::SeqCst);
            if !error.is_null() {
                let e = unsafe { *error };
                LAST_DOMAIN.store(e.domain as i32, Ordering::SeqCst);
                LAST_ERROR.store(e.error, Ordering::SeqCst);
            } else {
                LAST_DOMAIN.store(0, Ordering::SeqCst);
                LAST_ERROR.store(0, Ordering::SeqCst);
            }
        }

        unsafe {
            let name = string("127.0.0.1");
            let host = CFHostCreateWithName(std::ptr::null(), name);
            release(name);
            let mode = string("kCFRunLoopDefaultMode");
            assert_eq!(CFHostSetClient(host, Some(err_cb), std::ptr::null_mut()), 1);

            // An unrecognized run loop pointer is rejected explicitly rather than
            // firing synchronously on the caller's thread.
            CFHostScheduleWithRunLoop(host, 0x100 as CFTypeRef, mode);
            let mut unsupported = CFStreamError::default();
            assert_eq!(
                CFHostStartInfoResolution(host, HOST_ADDRESSES, &mut unsupported),
                0
            );
            assert_eq!(unsupported.domain, STREAM_ERROR_DOMAIN_POSIX);
            assert_eq!(unsupported.error, ENOTSUP);
            assert_eq!(CALLBACK_COUNT.load(Ordering::SeqCst), 0);
            CFHostUnscheduleFromRunLoop(host, 0x100 as CFTypeRef, mode);

            let rl = corefoundation::api::CFRunLoopGetCurrent();
            CFHostScheduleWithRunLoop(host, rl, mode);

            // Cancelling one resolution does not remove the run loop schedule.
            CFHostCancelInfoResolution(host, HOST_ADDRESSES);
            assert_eq!(
                CFHostStartInfoResolution(host, HOST_ADDRESSES, std::ptr::null_mut()),
                1
            );
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while CALLBACK_COUNT.load(Ordering::SeqCst) < 1 && std::time::Instant::now() < deadline
            {
                corefoundation::api::CFRunLoopRunInMode(mode, 0.05, 1);
            }
            assert_eq!(CALLBACK_COUNT.load(Ordering::SeqCst), 1);
            assert_eq!(LAST_DOMAIN.load(Ordering::SeqCst), 0);
            assert_eq!(LAST_ERROR.load(Ordering::SeqCst), 0);

            // Invalid info type reports identical error synchronously and on the run loop.
            let mut sync_err = CFStreamError::default();
            assert_eq!(CFHostStartInfoResolution(host, 99, &mut sync_err), 0);
            assert_eq!(sync_err.domain, 1);
            assert_eq!(sync_err.error, 22);
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while CALLBACK_COUNT.load(Ordering::SeqCst) < 2 && std::time::Instant::now() < deadline
            {
                corefoundation::api::CFRunLoopRunInMode(mode, 0.05, 1);
            }
            assert_eq!(CALLBACK_COUNT.load(Ordering::SeqCst), 2);
            assert_eq!(LAST_DOMAIN.load(Ordering::SeqCst), 1);
            assert_eq!(LAST_ERROR.load(Ordering::SeqCst), 22);

            CFHostUnscheduleFromRunLoop(host, rl, mode);
            release(mode);
            release(host);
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

    #[test]
    fn a_held_delivery_reference_defers_releasing_the_client_info() {
        static RELEASED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn release_fn(_p: *mut c_void) {
            RELEASED.fetch_add(1, Ordering::SeqCst);
        }
        let registration = Arc::new(ClientRegistration {
            info: std::ptr::dangling_mut::<c_void>(),
            release: Some(release_fn),
        });
        // A delivery clones the registration before dropping the lock, so
        // clearing the client (dropping the host's reference) must not run
        // release while the callback still holds the info.
        let delivery = Arc::clone(&registration);
        drop(registration);
        assert_eq!(RELEASED.load(Ordering::SeqCst), 0);
        drop(delivery);
        assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn cancel_targets_one_request_without_clearing_another() {
        // Two concurrent requests for one info type have distinct serials.
        let inflight = [(1u64, HOST_ADDRESSES), (2u64, HOST_ADDRESSES)];
        let mut cancelled = Vec::new();
        // Cancelling marks only the newest request.
        cancel_latest(&inflight, &mut cancelled, HOST_ADDRESSES);
        assert_eq!(cancelled, [2]);
        // Finishing request 1 neither sees nor clears request 2's mark.
        let finished = 1u64;
        let hit = cancelled.contains(&finished);
        cancelled.retain(|&id| id != finished);
        assert!(!hit);
        assert_eq!(cancelled, [2]);
    }

    #[test]
    fn queued_delivery_can_be_cancelled_and_unscheduling_last_loop_breaks_cycle() {
        objc::bootstrap();
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn cb(
            _host: CFTypeRef,
            _info_type: i32,
            _error: *const CFStreamError,
            _info: *mut c_void,
        ) {
            CALLED.fetch_add(1, Ordering::SeqCst);
        }
        unsafe extern "C" fn release_fn(_p: *mut c_void) {
            RELEASED.fetch_add(1, Ordering::SeqCst);
        }

        unsafe {
            let name = string("127.0.0.1");
            let host = CFHostCreateWithName(std::ptr::null(), name);
            release(name);
            let mut ctx = CFHostClientContext {
                version: 0,
                info: std::ptr::dangling_mut::<c_void>(),
                retain: None,
                release: Some(release_fn),
                copy_description: std::ptr::null(),
            };
            let rl = corefoundation::api::CFRunLoopGetCurrent();
            let mode = string("kCFRunLoopDefaultMode");
            assert_eq!(CFHostSetClient(host, Some(cb), &mut ctx), 1);
            CFHostScheduleWithRunLoop(host, rl, mode);

            // Queue an async error delivery without running the loop yet, then cancel it.
            assert_eq!(CFHostStartInfoResolution(host, 99, std::ptr::null_mut()), 0);
            CFHostCancelInfoResolution(host, 99);
            corefoundation::api::CFRunLoopRunInMode(mode, 0.05, 1);
            assert_eq!(CALLED.load(Ordering::SeqCst), 0);

            // Queue another delivery and unschedule the last loop before pumping;
            // draining pending deliveries breaks the `Host -> PendingDelivery -> Host` cycle.
            assert_eq!(CFHostStartInfoResolution(host, 99, std::ptr::null_mut()), 0);
            CFHostUnscheduleFromRunLoop(host, rl, mode);
            release(mode);
            release(host);
            assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
            assert_eq!(CALLED.load(Ordering::SeqCst), 0);
        }
    }

    #[test]
    fn reentrant_unschedule_and_clear_client_stops_subsequent_queued_deliveries() {
        objc::bootstrap();
        static CALLED: AtomicUsize = AtomicUsize::new(0);
        static RELEASED: AtomicUsize = AtomicUsize::new(0);

        struct CallbackState {
            run_loop: CFTypeRef,
            mode: CFTypeRef,
        }

        unsafe extern "C" fn cb(
            host: CFTypeRef,
            _info_type: i32,
            _error: *const CFStreamError,
            info: *mut c_void,
        ) {
            CALLED.fetch_add(1, Ordering::SeqCst);
            let state = unsafe { &*(info as *const CallbackState) };
            unsafe {
                CFHostUnscheduleFromRunLoop(host, state.run_loop, state.mode);
                CFHostSetClient(host, None, std::ptr::null_mut());
            }
        }
        unsafe extern "C" fn release_fn(_p: *mut c_void) {
            RELEASED.fetch_add(1, Ordering::SeqCst);
        }

        unsafe {
            let name = string("127.0.0.1");
            let host = CFHostCreateWithName(std::ptr::null(), name);
            release(name);
            let rl = corefoundation::api::CFRunLoopGetCurrent();
            let mode = string("kCFRunLoopDefaultMode");
            let mut state = CallbackState { run_loop: rl, mode };
            let mut ctx = CFHostClientContext {
                version: 0,
                info: (&mut state as *mut CallbackState).cast(),
                retain: None,
                release: Some(release_fn),
                copy_description: std::ptr::null(),
            };
            assert_eq!(CFHostSetClient(host, Some(cb), &mut ctx), 1);
            CFHostScheduleWithRunLoop(host, rl, mode);

            // Queue two async error deliveries before pumping the run loop.
            // The first callback unschedules the last loop and clears the client,
            // so the second queued delivery must not fire.
            assert_eq!(CFHostStartInfoResolution(host, 99, std::ptr::null_mut()), 0);
            assert_eq!(CFHostStartInfoResolution(host, 99, std::ptr::null_mut()), 0);
            corefoundation::api::CFRunLoopRunInMode(mode, 0.05, 1);

            assert_eq!(CALLED.load(Ordering::SeqCst), 1);
            release(mode);
            release(host);
            assert_eq!(RELEASED.load(Ordering::SeqCst), 1);
        }
    }
}
