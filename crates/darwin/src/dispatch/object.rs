use std::ffi::{CStr, c_void};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};

use objc::class::{self, Class};

/// Which object an allocation is, so a handle can be turned back into its type.
///
/// Checked rather than trusted: a guest that passes a semaphore to a queue call
/// would otherwise have its bytes reinterpreted as a queue.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(u32)]
pub enum Kind {
    Queue,
    Group,
    Semaphore,
    Data,
    Source,
    /// A `dispatch_queue_attr_t` from `dispatch_queue_attr_make_with_qos_class`.
    QueueAttr,
    /// An XPC object, which on Darwin is an OS_object like these.
    Xpc,
}

fn subclass(parent: &'static Class, name: &CStr, size: usize) -> &'static Class {
    let class = class::allocate_pair(Some(parent), name, 0)
        .unwrap_or_else(|| objc::fail!("dispatch class {name:?} already exists"));
    class.set_instance_size(size);
    class::register_pair(class);
    class
}

pub(super) fn dispatch_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        subclass(
            class::os_object_class(),
            c"OS_dispatch_object",
            size_of::<Header>(),
        )
    })
}

pub(super) fn queue_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        subclass(
            dispatch_class(),
            c"OS_dispatch_queue",
            size_of::<super::queue::Queue>(),
        )
    })
}

pub(super) fn source_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        subclass(
            dispatch_class(),
            c"OS_dispatch_source",
            size_of::<super::source::Source>(),
        )
    })
}

/// The header every dispatch object begins with.
///
/// `#[repr(C)]` and first in each object, so a `*mut Header` recovered from a guest's
/// handle reads the right words whichever object it names.
#[repr(C)]
pub struct Header {
    /// Where Darwin keeps the Objective-C `isa`, since its dispatch objects are
    /// also Objective-C objects. It has to be a real class of this runtime's:
    /// ARC emits `objc_storeStrong` and friends for a `dispatch_queue_t`, and
    /// the Objective-C runtime cannot tell an object with a null `isa` from a
    /// pointer into zeroed memory.
    isa: u64,
    kind: Kind,
    refs: AtomicUsize,
    /// The process owns it, as it does the main and global queues: Darwin
    /// ignores retains and releases of those, and ARC sends plenty.
    global: AtomicBool,
    context: AtomicU64,
    finalizer: AtomicU64,
}

impl Header {
    pub fn new(kind: Kind) -> Header {
        objc::arc::set_os_object_refcount(objc::arc::OsObjectRefcount {
            retain: |object| retain(object as u64),
            try_retain: arc_try_retain,
            // SAFETY: ARC releases only what it holds a reference to.
            release: |object| unsafe { release(object as u64) },
            count: |object| retain_count(object as u64),
        });
        let class = match kind {
            Kind::Queue => queue_class(),
            Kind::Source => source_class(),
            Kind::Xpc => class::os_object_class(),
            _ => dispatch_class(),
        };
        Header {
            isa: class::ptr(class) as u64,
            kind,
            refs: AtomicUsize::new(1),
            global: AtomicBool::new(false),
            context: AtomicU64::new(0),
            finalizer: AtomicU64::new(0),
        }
    }

    pub fn kind(&self) -> Kind {
        self.kind
    }

    pub(super) fn is_global(&self) -> bool {
        self.global.load(Ordering::Acquire)
    }
}

/// Mark `handle` as the process's own, so no release can free it.
///
/// # Safety
///
/// As [`header`].
pub unsafe fn make_global(handle: u64) {
    if let Some(h) = unsafe { header(handle) } {
        h.global.store(true, Ordering::Release);
    }
}

/// A `dispatch_function_t`: what a finalizer and the `_f` entry points take.
pub type Function = unsafe extern "C" fn(*mut c_void);

/// The header a guest's handle names, or `None` if it names nothing usable.
///
/// # Safety
///
/// `handle` is null or an object this module allocated.
pub unsafe fn header<'a>(handle: u64) -> Option<&'a Header> {
    match handle {
        0 => None,
        // SAFETY: the caller's guarantee; every object begins with a `Header`.
        _ => Some(unsafe { &*(handle as *const Header) }),
    }
}

pub fn is_own(_handle: u64) -> bool {
    true
}

/// The header a guest's handle names, if it is of `kind`.
///
/// # Safety
///
/// As [`header`].
pub unsafe fn typed<'a>(handle: u64, kind: Kind) -> Option<&'a Header> {
    unsafe { header(handle) }.filter(|h| h.kind == kind)
}

/// Take one more reference. Returns the handle, as `dispatch_retain` does not.
pub fn retain(handle: u64) {
    // SAFETY: a live object, by the caller of the entry point above this.
    if let Some(h) = unsafe { header(handle) }
        && !h.is_global()
    {
        h.refs.fetch_add(1, Ordering::Relaxed);
    }
}

/// Take one more reference if `handle` is still live, saying whether it did.
///
/// ARC calls this on a pointer it does not own, so an object whose last
/// release has run must never be resurrected here.
///
/// # Safety
///
/// `handle` is null or names a [`Header`] whose storage remains allocated for
/// the duration of this call, as [`header`] requires.
pub unsafe fn try_retain(handle: u64) -> bool {
    // SAFETY: the caller keeps the object's storage readable for this call,
    // which is all `header` reads of it.
    let Some(h) = (unsafe { header(handle) }) else {
        return false;
    };
    if h.is_global() {
        return true;
    }
    h.refs
        .try_update(Ordering::AcqRel, Ordering::Acquire, |n| {
            n.checked_add(1).filter(|_| n > 0)
        })
        .is_ok()
}

/// [`try_retain`] as ARC's refcount table takes it.
///
/// # Safety
///
/// As [`try_retain`].
unsafe fn arc_try_retain(object: objc::object::Id) -> bool {
    // SAFETY: the caller keeps the object readable, which the handle inherits.
    unsafe { try_retain(object as u64) }
}

/// The reference count, as `-retainCount` reports it.
pub fn retain_count(handle: u64) -> usize {
    // SAFETY: a live object, by the caller of the entry point above this.
    match unsafe { header(handle) } {
        Some(h) if h.is_global() => usize::MAX,
        Some(h) => h.refs.load(Ordering::Relaxed),
        None => 0,
    }
}

/// Drop one reference, running the finalizer and freeing at zero.
///
/// # Safety
///
/// `handle` is null or a live object of this module's, and the caller is giving up a
/// reference it holds.
pub unsafe fn release(handle: u64) {
    let Some(h) = (unsafe { header(handle) }) else {
        return;
    };
    if h.is_global() {
        return;
    }
    if h.refs.fetch_sub(1, Ordering::AcqRel) != 1 {
        return;
    }
    let (finalizer, context) = (
        h.finalizer.load(Ordering::Acquire),
        h.context.load(Ordering::Acquire),
    );
    let target = super::queue::target(handle);
    let target = if target == 0 {
        unsafe { super::queue::get_global_queue(0, 0) }
    } else {
        target
    };
    retain(target);
    let kind = h.kind;
    // SAFETY: the refcount reached zero, so this reference is the only one and the
    // allocation is this module's own. Each arm names the type it was boxed as.
    unsafe {
        match kind {
            Kind::Queue => drop(Box::from_raw(handle as *mut super::queue::Queue)),
            Kind::Group => drop(Box::from_raw(handle as *mut super::sync::Group)),
            Kind::Semaphore => drop(Box::from_raw(handle as *mut super::sync::Semaphore)),
            Kind::Data => drop(Box::from_raw(handle as *mut super::data::Data)),
            Kind::Source => drop(Box::from_raw(handle as *mut super::source::Source)),
            Kind::QueueAttr => drop(Box::from_raw(handle as *mut super::queue::Attr)),
            Kind::Xpc => drop(Box::from_raw(handle as *mut crate::xpc::object::Object)),
        }
    }
    if finalizer != 0 && context != 0 {
        unsafe {
            super::queue::async_f(target, context, finalizer);
        }
    }
    unsafe {
        release(target);
    }
}

/// `void dispatch_retain(dispatch_object_t)`.
pub unsafe extern "C" fn retain_entry(handle: u64) {
    retain(handle);
}

/// `void dispatch_release(dispatch_object_t)`.
pub unsafe extern "C" fn release_entry(handle: u64) {
    // SAFETY: the guest is giving up a reference it holds.
    unsafe { release(handle) };
}

/// `void dispatch_set_context(dispatch_object_t, void *)`.
pub unsafe extern "C" fn set_context(handle: u64, context: *mut c_void) {
    // SAFETY: a live object.
    if let Some(h) = unsafe { header(handle) } {
        h.context.store(context as u64, Ordering::Release);
    }
}

/// `void *dispatch_get_context(dispatch_object_t)`.
pub unsafe extern "C" fn get_context(handle: u64) -> *mut c_void {
    // SAFETY: a live object.
    match unsafe { header(handle) } {
        Some(h) => h.context.load(Ordering::Acquire) as *mut c_void,
        None => std::ptr::null_mut(),
    }
}

/// `void dispatch_set_finalizer_f(dispatch_object_t, dispatch_function_t)`.
pub unsafe extern "C" fn set_finalizer_f(handle: u64, finalizer: u64) {
    // SAFETY: a live object.
    if let Some(h) = unsafe { header(handle) } {
        h.finalizer.store(finalizer, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU32;

    fn wait_finalized(value: &AtomicU32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while value.load(Ordering::Acquire) == 0 {
            assert!(std::time::Instant::now() < deadline);
            std::thread::yield_now();
        }
    }

    unsafe extern "C" fn finalize(context: *mut c_void) {
        unsafe {
            (*(context as *const AtomicU32)).store(1, Ordering::Release);
        }
    }

    /// The finalizer runs exactly once, at the last release, with the guest's own
    /// context - which is what a guest frees its own state in.
    #[test]
    fn the_last_release_finalizes() {
        let finalized = AtomicU32::new(0);
        let queue = super::super::queue::create_serial("finalizer test");
        // SAFETY: a live object of this module's.
        unsafe {
            set_context(queue, (&finalized as *const AtomicU32).cast_mut().cast());
            set_finalizer_f(queue, finalize as *const () as usize as u64);
            retain(queue);
            release(queue);
            assert_eq!(finalized.load(Ordering::Acquire), 0, "still referenced");
            release(queue);
        }
        wait_finalized(&finalized);
    }

    #[test]
    fn dispatch_classes_match_their_instances_and_share_the_header_count() {
        use super::super::{queue, source};
        let q = queue::create_serial("isa test");
        let s = unsafe { source::create(source::type_data_add(), 0, 0, q) };
        for (handle, name) in [(q, c"OS_dispatch_queue"), (s, c"OS_dispatch_source")] {
            let id = handle as objc::object::Id;
            let class = class::lookup(name).unwrap();
            let actual = unsafe { objc::object::class_of(id) }.unwrap();
            assert!(std::ptr::eq(class, actual));
            assert!(std::ptr::eq(class.superclass().unwrap(), dispatch_class()));
            assert!(class.method(objc::sel::get("isKindOfClass:")).is_some());
            assert!(objc::object::create_instance(class, 0).is_null());
            let before = retain_count(handle);
            objc::arc::retain(id);
            assert_eq!(retain_count(handle), before + 1);
            objc::arc::release(id);
            assert_eq!(retain_count(handle), before);
        }
        unsafe {
            release(s);
            release(q);
        }
    }

    /// ARC's retains and releases land on the same count `dispatch_release`
    /// reads, so a queue held by both survives until both let go.
    #[test]
    fn arc_and_dispatch_share_one_count() {
        let finalized = AtomicU32::new(0);
        let queue = super::super::queue::create_serial("shared count test");
        // SAFETY: a live object of this module's.
        unsafe {
            set_context(queue, (&finalized as *const AtomicU32).cast_mut().cast());
            set_finalizer_f(queue, finalize as *const () as usize as u64);
            objc::arc::retain(queue as objc::object::Id);
            assert_eq!(retain_count(queue), 2);
            release(queue);
            assert_eq!(finalized.load(Ordering::Acquire), 0, "ARC still holds it");
            objc::arc::release(queue as objc::object::Id);
        }
        wait_finalized(&finalized);
    }

    /// ARC balances `dispatch_get_main_queue()` with an `objc_release` the
    /// guest never retained for, which Darwin ignores.
    #[test]
    fn releasing_the_main_queue_leaves_it_alive() {
        let main = super::super::queue::main_queue();
        for _ in 0..3 {
            objc::arc::release(main as objc::object::Id);
            // SAFETY: the main queue is never freed.
            unsafe { release(main) };
        }
        // SAFETY: as above.
        assert!(unsafe { typed(main, Kind::Queue) }.is_some());
        assert_eq!(retain_count(main), usize::MAX);
    }

    /// A handle of the wrong kind must be refused rather than reinterpreted.
    #[test]
    fn a_handle_carries_its_kind() {
        let queue = super::super::queue::create_serial("kind test");
        // SAFETY: a live object.
        unsafe {
            assert!(typed(queue, Kind::Queue).is_some());
            assert!(typed(queue, Kind::Semaphore).is_none());
            assert!(typed(0, Kind::Queue).is_none());
            release(queue);
        }
    }

    /// ARC holds no reference of its own, so a dying object must refuse the
    /// retain instead of resurrecting itself.
    #[test]
    fn try_retain_refuses_a_dying_object() {
        let queue = super::super::queue::create_serial("try retain test");
        // SAFETY: live objects of this module's, and the test's own references.
        unsafe {
            assert!(try_retain(queue));
            release(queue);
            release(queue);

            let main = super::super::queue::main_queue();
            assert!(try_retain(main), "a global object accepts any retain");

            // A header whose last release has run, as a finalizing object's has.
            let dying = Header::new(Kind::Queue);
            dying.refs.store(0, Ordering::Relaxed);
            let handle = &dying as *const Header as u64;
            assert!(!try_retain(handle));
            assert_eq!(dying.refs.load(Ordering::Relaxed), 0);
            assert!(!try_retain(0));

            // A saturated header must refuse rather than overflow.
            let saturated = Header::new(Kind::Queue);
            saturated.refs.store(usize::MAX, Ordering::Relaxed);
            let handle = &saturated as *const Header as u64;
            assert!(!try_retain(handle));
            assert_eq!(saturated.refs.load(Ordering::Relaxed), usize::MAX);
        }
    }
}
