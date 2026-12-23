use std::cell::UnsafeCell;
use std::collections::{HashSet, VecDeque};
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, Ordering};

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::block;
use crate::define::{class_methods, methods};

/// An `NSNotification`, laid out by this crate.
#[repr(C)]
struct Notification {
    isa: *const c_void,
    name: Id,
    object: Id,
    user_info: Id,
}

/// A zeroing weak reference to a selector observer.
///
/// Since OS X 10.11 a center holds its observers weakly: one that deallocates
/// without `-removeObserver:` is skipped rather than messaged, so a program
/// built for 10.11 or later need not remove itself in `-dealloc`.
pub(crate) struct WeakObserver(Box<UnsafeCell<Id>>);

impl WeakObserver {
    pub(crate) fn new(observer: Id) -> Self {
        let slot = Box::new(UnsafeCell::new(std::ptr::null_mut()));
        objc::arc::init_weak(slot.get(), observer);
        Self(slot)
    }

    /// The observer's address, null once it has deallocated. For comparing
    /// identity only: nothing keeps it alive.
    pub(crate) fn address(&self) -> Id {
        objc::arc::weak_address(self.0.get())
    }

    /// The observer, retained, or null once it has begun deallocating.
    pub(crate) fn load(&self) -> Id {
        objc::arc::load_weak_retained(self.0.get())
    }
}

impl Drop for WeakObserver {
    fn drop(&mut self) {
        objc::arc::destroy_weak(self.0.get());
    }
}

// SAFETY: the slot is a heap word the runtime zeroes from whichever thread
// deallocates the observer; it is never borrowed across threads.
unsafe impl Send for WeakObserver {}

/// One `-addObserver:selector:name:object:`.
///
/// The observer is held weakly - see [`WeakObserver`].
struct Observer {
    /// The center registered with; a private one is a separate event bus.
    center: Id,
    observer: WeakObserver,
    selector: Sel,
    /// `None` matches any name.
    name: Option<String>,
    /// Null matches any sender.
    object: Id,
}

// SAFETY: the ids are only ever used on the thread that posts, and the guard
// below is what serializes access to the table itself.
unsafe impl Send for Observer {}

static OBSERVERS: std::sync::Mutex<Vec<Observer>> = std::sync::Mutex::new(Vec::new());

/// Bumped by every removal from [`OBSERVERS`] or [`CALLBACK_OBSERVERS`], so a
/// post in progress rescans a table only after one of its handlers removed
/// something.
static REMOVALS: AtomicU64 = AtomicU64::new(0);

/// A `CFNotificationCallback`.
pub type Callback = unsafe extern "C" fn(Id, *const c_void, Id, *const c_void, Id);

/// One `CFNotificationCenterAddObserver`.
///
/// The CoreFoundation spelling of an observer is a C callback and an opaque
/// pointer rather than a receiver and a selector, so it cannot go in
/// [`OBSERVERS`]. It is still the same event: [`post`] walks both tables, which
/// is what lets a guest observe an AppKit notification through either vocabulary.
struct CallbackObserver {
    center: Id,
    observer: *const c_void,
    callback: Callback,
    /// `None` matches any name.
    name: Option<String>,
    /// Null matches any sender.
    object: *const c_void,
}

// SAFETY: as `Observer`'s - the pointers are only used on the posting thread,
// and the mutex serializes the table.
unsafe impl Send for CallbackObserver {}

static CALLBACK_OBSERVERS: std::sync::Mutex<Vec<CallbackObserver>> =
    std::sync::Mutex::new(Vec::new());

/// One `-addObserverForName:object:queue:usingBlock:`.
///
/// The center *owns* what is in here, unlike the two tables above: the token it
/// handed back is this crate's object, the block is a heap copy, and both are
/// freed by `-removeObserver:`. That is Apple's rule - a block observer has no
/// observer object of the guest's to outlive, so the only thing that can end one
/// is the token being removed.
struct BlockObserver {
    /// The center registered with, as for [`Observer`].
    center: Id,
    /// What `-addObserverForName:...` returned, and what `-removeObserver:`
    /// will be given back.
    token: Id,
    /// A heap copy of the `void (^)(NSNotification *)`.
    block: usize,
    /// The queue to deliver on, retained; null means the posting thread.
    queue: Id,
    /// `None` matches any name.
    name: Option<String>,
    /// Null matches any sender.
    object: Id,
}

// SAFETY: the block is a heap copy this table owns, and the objects belong to
// runtimes that are shared across threads already.
unsafe impl Send for BlockObserver {}

static BLOCK_OBSERVERS: std::sync::Mutex<Vec<BlockObserver>> = std::sync::Mutex::new(Vec::new());

/// The one center, which `+defaultCenter` must return every time.
static DEFAULT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();

fn notification_class() -> &'static Class {
    corefoundation::base::register(c"NSNotification", None, size_of::<Notification>(), false)
}

/// Build a notification, autoreleased, as every method that hands one out does.
///
/// `name` is text rather than an `NSString` because every caller here has text:
/// the constants are `&'static str` in this crate and in AppKit.
pub fn make(name: &str, object: Id, user_info: Id) -> Id {
    crate::bootstrap();
    // SAFETY: `Notification` is the layout `notification_class` was registered
    // with, and its first field is the `isa`.
    let n = unsafe { corefoundation::base::allocate::<Notification>(notification_class()) };
    // SAFETY: freshly allocated, and every field is written before it is read.
    unsafe {
        (*n).name = crate::string::from_str(name);
        (*n).object = objc::arc::retain(object);
        (*n).user_info = objc::arc::retain(user_info);
    }
    objc::arc::autorelease(n as Id)
}

/// Post `name` to every observer that asked for it.
///
/// Callable from this tree as well as from a guest, which is what AppKit's
/// launch notifications use.
/// Set to print every notification posted, how many observers took it, and
/// every registration as it is made.
///
/// The question it answers is the one a program that ignores an event raises
/// and neither end can answer: a notification nobody observes and an observer
/// nobody posts to look identical from outside, and a release build inlines
/// this whole path so a breakpoint cannot tell them apart either.
pub const TRACE_ENV: &str = "ROSEMARY_TRACE_EVENT";

fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(TRACE_ENV).is_some())
}

pub fn post(name: &str, object: Id, user_info: Id) {
    post_to(default_center_object(), name, object, user_info);
}

/// Post `name` to the observers of `center`.
fn post_to(center: Id, name: &str, object: Id, user_info: Id) {
    if tracing() {
        let takers = OBSERVERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|o| wants(o, center, name, object))
            .count();
        eprintln!(
            "rosemary: foundation: post {name} object {object:p} to {takers} observer(s) of \
             {center:p}"
        );
    }
    deliver_to_all(
        center,
        make(name, object, user_info),
        name,
        object,
        user_info,
    );
}

/// Hand `notification`, whose fields are `name`, `object` and `user_info`, to
/// every kind of observer of `center` that asked for it.
fn deliver_to_all(center: Id, notification: Id, name: &str, object: Id, user_info: Id) {
    // Copied out before sending: an observer is entitled to add or remove one
    // from inside its own handler, and holding the lock across the send would
    // deadlock on the first that did.
    let mut removals = REMOVALS.load(Ordering::Acquire);
    let targets = observers_of(center, name, object);
    let mut live: Option<HashSet<(Id, Sel)>> = None;
    for (observer, selector) in targets {
        // One removed by an earlier handler of this same post must not hear it.
        let now = REMOVALS.load(Ordering::Acquire);
        if now != removals {
            removals = now;
            live = Some(registered(center, name, object));
        }
        let removed = live
            .as_ref()
            .is_some_and(|live| !live.contains(&(observer, selector)));
        if !removed {
            // SAFETY: an observer method is `void (id, SEL, NSNotification *)`
            // by the contract of `-addObserver:selector:name:object:`, and the
            // observer is retained for the send.
            unsafe { send_notification(observer, selector, notification) };
        }
        objc::arc::release(observer);
    }
    post_to_blocks(center, name, object, notification);
    // The CoreFoundation local center is the default one; a private center has
    // no CF spelling, so no callback can be registered on it.
    if center == cf::local_center() {
        post_to_callbacks(center, name, object as *const c_void, user_info);
    }
}

/// Whether a row of [`OBSERVERS`] wants `name` from `object` on `center`.
fn wants(o: &Observer, center: Id, name: &str, object: Id) -> bool {
    o.center == center
        && o.name.as_deref().is_none_or(|n| n == name)
        && (o.object.is_null() || o.object == object)
}

/// The live selector observers registered for `name` from `object`, each
/// retained, forgetting those that have deallocated.
fn observers_of(center: Id, name: &str, object: Id) -> Vec<(Id, Sel)> {
    let mut table = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
    table.retain(|o| !o.observer.address().is_null());
    table
        .iter()
        .filter(|o| wants(o, center, name, object))
        .map(|o| (o.observer.load(), o.selector))
        .filter(|(observer, _)| !observer.is_null())
        .collect()
}

/// What [`observers_of`] would answer, by identity alone.
fn registered(center: Id, name: &str, object: Id) -> HashSet<(Id, Sel)> {
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|o| wants(o, center, name, object))
        .map(|o| (o.observer.address(), o.selector))
        .collect()
}

/// A queue retained for one delivery, released when the delivery is done.
///
/// `post_to_blocks` copies the block under the lock but needs the queue alive
/// until `deliver` submits to it: a concurrent `-removeObserver:`, or an earlier
/// observer removing this one, can drop the last external reference in between,
/// which would leave `deliver` with a dangling queue.
struct HoldQueue(Id);

impl HoldQueue {
    fn retain(queue: Id) -> Self {
        Self(objc::arc::retain(queue))
    }
}

impl Drop for HoldQueue {
    fn drop(&mut self) {
        if !self.0.is_null() {
            darwin::call_as_darwin!(objc::arc::release(self.0));
        }
    }
}

/// Hand the notification to every block observer of `name`.
///
/// Each block is copied *under the lock*: a `-removeObserver:` between the scan
/// and the call would otherwise free a block this is about to invoke, and a
/// queued delivery outlives the scan by definition. The queue is retained there
/// for the same reason.
fn post_to_blocks(center: Id, name: &str, object: Id, notification: Id) {
    let targets: Vec<(usize, HoldQueue)> = BLOCK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|o| o.center == center)
        .filter(|o| o.name.as_deref().is_none_or(|n| n == name))
        .filter(|o| o.object.is_null() || o.object == object)
        .map(|o| {
            (
                objc::block::copy(o.block as Id) as usize,
                HoldQueue::retain(o.queue),
            )
        })
        .collect();
    for (block, queue) in targets {
        deliver(block, queue.0, notification);
    }
}

/// A notification and the block that wants it, on their way to another thread.
///
/// Owns the copied block and the retained notification, so it releases both on
/// `Drop` whether the operation ran or was discarded unexecuted by
/// `-cancelAllOperations`.
struct Delivery {
    block: usize,
    notification: usize,
}

impl Drop for Delivery {
    fn drop(&mut self) {
        // A discarded operation drops this on whatever thread ran -cancel; the
        // release can run guest -dealloc, so enter a Darwin context and pool.
        darwin::call_as_darwin!({
            let pool = objc::arc::pool_push();
            if self.block != 0 {
                objc::block::release(self.block as Id);
            }
            if self.notification != 0 {
                objc::arc::release(self.notification as Id);
            }
            objc::arc::pool_pop(pool);
        });
    }
}

// SAFETY: the block is a copy this delivery owns and the notification is
// retained for it, so neither can go while the operation is queued.
unsafe impl Send for Delivery {}

/// Run one block observer's handler, on its queue if it asked for one.
///
/// A queue rather than the posting thread is the whole point of the `queue:`
/// argument: a program observes on the main queue so that its handler can touch
/// the UI, and running it wherever the post happened to come from would be the
/// race it registered that way to avoid.
pub(crate) fn deliver(block: usize, queue: Id, notification: Id) {
    if queue.is_null() {
        // SAFETY: a handler is `void (^)(NSNotification *)`.
        unsafe { block::call_with(block as Id, notification) };
        objc::block::release(block as Id);
        return;
    }
    let delivery = Delivery {
        block,
        notification: objc::arc::retain(notification) as usize,
    };
    let operation = crate::operation::with_work(move || {
        let delivery = delivery;
        // SAFETY: as above; both were kept alive for this call.
        unsafe { block::call_with(delivery.block as Id, delivery.notification as Id) };
        // `delivery` drops here, releasing the block and the notification.
    });
    crate::operation::add_to_queue(queue, operation);
    objc::arc::release(operation);
}

/// Call every CoreFoundation observer of `name` on `center`.
///
/// Copied out under the lock for the reason the selector observers are: a
/// callback may add or remove one.
pub(crate) fn post_to_callbacks(center: Id, name: &str, object: *const c_void, user_info: Id) {
    let name_object = crate::string::from_str(name);
    let mut removals = REMOVALS.load(Ordering::Acquire);
    let targets = callback_observers_of(center, name, object);
    let mut live: Option<HashSet<(usize, *const c_void)>> = None;
    for (callback, observer) in targets {
        // As for selector observers: an earlier callback may have removed this
        // one and freed what `observer` points at.
        let now = REMOVALS.load(Ordering::Acquire);
        if now != removals {
            removals = now;
            live = Some(
                callback_observers_of(center, name, object)
                    .into_iter()
                    .map(|(callback, observer)| (callback as usize, observer))
                    .collect(),
            );
        }
        if live
            .as_ref()
            .is_some_and(|live| !live.contains(&(callback as usize, observer)))
        {
            continue;
        }
        // SAFETY: the signature `CFNotificationCenterAddObserver` declares.
        unsafe { callback(center, observer, name_object, object, user_info) };
    }
    objc::arc::release(name_object);
}

/// The callback observers of `center` registered for `name` from `object`.
fn callback_observers_of(
    center: Id,
    name: &str,
    object: *const c_void,
) -> Vec<(Callback, *const c_void)> {
    CALLBACK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|o| o.center == center)
        .filter(|o| o.name.as_deref().is_none_or(|n| n == name))
        .filter(|o| o.object.is_null() || o.object == object)
        .map(|o| (o.callback, o.observer))
        .collect()
}

/// # Safety
///
/// `observer` must be live and `selector` must name a method taking one object.
pub(crate) unsafe fn send_notification(observer: Id, selector: Sel, notification: Id) {
    let Some(method) =
        (unsafe { objc::object::class_of(observer) }).and_then(|c| c.method(selector))
    else {
        // Apple raises here. A named abort instead, because a handler that is
        // not there is a program whose notification never arrives, and silence
        // makes that look like a notification that was never posted.
        objc::fail!(
            "-[NSNotificationCenter postNotification:]: the observer does not respond to the \
             selector it registered"
        );
    };
    let f: unsafe extern "C" fn(Id, Sel, Id) = unsafe {
        std::mem::transmute::<*const c_void, unsafe extern "C" fn(Id, Sel, Id)>(
            method.implementation(),
        )
    };
    unsafe { f(observer, selector, notification) };
}

/// The fields of `notification` when this crate laid it out, or `None` for a
/// subclass, which may keep them anywhere and answers only to its accessors.
fn own_fields(notification: Id) -> Option<&'static Notification> {
    // SAFETY: a live object, whose first word is its class.
    let class = unsafe { objc::object::class_of(notification) }?;
    // SAFETY: exactly this crate's class, so its layout is `Notification`.
    std::ptr::eq(class, notification_class())
        .then(|| unsafe { &*(notification as *const Notification) })
}

/// Send `notification` an accessor that is `id (id, SEL)`.
fn accessor(notification: Id, selector: &str) -> Id {
    // SAFETY: `-name`, `-object` and `-userInfo` are all `id (id, SEL)`.
    unsafe { objc::msg_send!(notification, objc::sel::get(selector); Id) }
}

/// A notification's name, object and user info.
///
/// # Safety
///
/// `notification` must be a live `NSNotification` or subclass instance.
pub(crate) unsafe fn name_of(notification: Id) -> Id {
    own_fields(notification).map_or_else(|| accessor(notification, "name"), |n| n.name)
}

/// # Safety
///
/// As [`name_of`].
pub(crate) unsafe fn object_of(notification: Id) -> Id {
    own_fields(notification).map_or_else(|| accessor(notification, "object"), |n| n.object)
}

/// # Safety
///
/// As [`name_of`].
pub(crate) unsafe fn user_info_of(notification: Id) -> Id {
    own_fields(notification).map_or_else(|| accessor(notification, "userInfo"), |n| n.user_info)
}

unsafe extern "C" fn name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a notification.
    unsafe { (*(receiver as *const Notification)).name }
}

unsafe extern "C" fn object(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a notification.
    unsafe { (*(receiver as *const Notification)).object }
}

unsafe extern "C" fn user_info(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a notification.
    unsafe { (*(receiver as *const Notification)).user_info }
}

unsafe extern "C" fn notification_with_name(class: Id, _sel: Sel, name: Id, sender: Id) -> Id {
    let _ = class;
    // SAFETY: `name` is null or a string.
    let text = unsafe { text_of(name) };
    make(&text, sender, std::ptr::null_mut())
}

unsafe extern "C" fn default_center(class: Id, _sel: Sel) -> Id {
    // SAFETY: `class` is `NSNotificationCenter`, which this crate registered.
    match unsafe { objc::class::from_ptr(class as *const Class) } {
        Some(class) => center_of(class),
        None => std::ptr::null_mut(),
    }
}

/// The one center, which `+defaultCenter` and `CFNotificationCenterGetLocalCenter`
/// both have to answer with.
fn center_of(class: &'static Class) -> Id {
    *DEFAULT.get_or_init(|| {
        let center = objc::object::create_instance(class, 0);
        // Retained forever: a singleton a guest can release is one it can make
        // dangle by releasing what it never owned.
        objc::arc::make_immortal(center);
        center as usize
    }) as Id
}

unsafe extern "C" fn add_observer(
    receiver: Id,
    _sel: Sel,
    observer: Id,
    selector: Sel,
    name: Id,
    object: Id,
) {
    // SAFETY: null or a string.
    let name = (!name.is_null()).then(|| unsafe { text_of(name) });
    if tracing() {
        eprintln!(
            "rosemary: foundation: addObserver {observer:p} -{} for {} object {object:p}",
            // SAFETY: a selector this runtime uniqued, whose name is a live
            // NUL-terminated string for the life of the process.
            unsafe { std::ffi::CStr::from_ptr(objc::sel::name(selector)) }.to_string_lossy(),
            name.as_deref().unwrap_or("<any name>")
        );
    }
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Observer {
            center: receiver,
            observer: WeakObserver::new(observer),
            selector,
            name,
            object,
        });
}

/// `-addObserverForName:object:queue:usingBlock:`.
///
/// The token handed back is an object of this crate's rather than the observer
/// the caller never supplied: `-removeObserver:` takes one argument, so the
/// registration has to be identifiable by a single value.
unsafe extern "C" fn add_observer_for_name(
    receiver: Id,
    _sel: Sel,
    name: Id,
    object: Id,
    queue: Id,
    handler: Id,
) -> Id {
    let copied = objc::block::copy(handler) as usize;
    if copied == 0 {
        // Apple's returns a token for a nil block, and posting to it does
        // nothing. Nothing to remove later either, so nothing is recorded.
        return std::ptr::null_mut();
    }
    let token = objc::object::create_instance(token_class(), 0);
    // SAFETY: null or a string.
    let name = (!name.is_null()).then(|| unsafe { text_of(name) });
    BLOCK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(BlockObserver {
            center: receiver,
            token,
            block: copied,
            queue: objc::arc::retain(queue),
            name,
            object,
        });
    token
}

/// The class of the token `-addObserverForName:...` returns.
///
/// Apple's is `__NSObserver`, and a guest has no business doing anything with it
/// but handing it back, so the name is the only thing about it that matters.
pub(crate) fn token_class() -> &'static Class {
    corefoundation::base::abstract_class(c"__NSObserver", None)
}

/// Forget every block observer `keep` rejects, freeing what the center owns.
fn drop_block_observers(keep: impl Fn(&BlockObserver) -> bool) {
    let mut dropped = Vec::new();
    BLOCK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|o| {
            if keep(o) {
                return true;
            }
            dropped.push((o.block, o.queue, o.token));
            false
        });
    // Freed outside the lock: releasing the queue may run its `-dealloc`, and a
    // handler is entitled to register another observer from inside one.
    for (held, queue, token) in dropped {
        objc::block::release(held as Id);
        objc::arc::release(queue);
        objc::arc::release(token);
    }
}

unsafe extern "C" fn remove_observer(receiver: Id, _sel: Sel, observer: Id) {
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|o| o.center != receiver || o.observer.address() != observer);
    REMOVALS.fetch_add(1, Ordering::Release);
    drop_block_observers(|o| o.center != receiver || o.token != observer);
}

unsafe extern "C" fn remove_observer_name(
    receiver: Id,
    _sel: Sel,
    observer: Id,
    name: Id,
    object: Id,
) {
    // SAFETY: null or a string.
    let name = (!name.is_null()).then(|| unsafe { text_of(name) });
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|o| {
            o.center != receiver
                || o.observer.address() != observer
                || (name.is_some() && o.name != name)
                || (!object.is_null() && o.object != object)
        });
    REMOVALS.fetch_add(1, Ordering::Release);
    drop_block_observers(|o| {
        o.center != receiver
            || o.token != observer
            || (name.is_some() && o.name != name)
            || (!object.is_null() && o.object != object)
    });
}

unsafe extern "C" fn post_notification(receiver: Id, _sel: Sel, notification: Id) {
    if notification.is_null() {
        return;
    }
    // SAFETY: an NSNotification, by the method's prototype.
    let (name, object, user_info) = unsafe {
        (
            name_of(notification),
            object_of(notification),
            user_info_of(notification),
        )
    };
    // SAFETY: a notification's name is a string.
    let text = unsafe { text_of(name) };
    // The caller's own object is what observers receive, not a copy of it.
    deliver_to_all(receiver, notification, &text, object, user_info);
}

unsafe extern "C" fn post_name(receiver: Id, _sel: Sel, name: Id, object: Id) {
    // SAFETY: null or a string.
    let text = unsafe { text_of(name) };
    post_to(receiver, &text, object, std::ptr::null_mut());
}

unsafe extern "C" fn post_name_user_info(
    receiver: Id,
    _sel: Sel,
    name: Id,
    object: Id,
    user_info: Id,
) {
    // SAFETY: null or a string.
    let text = unsafe { text_of(name) };
    post_to(receiver, &text, object, user_info);
}

/// A notification name as text.
///
/// # Safety
///
/// `string` must be null or a string object.
pub(crate) unsafe fn text_of(string: Id) -> String {
    if string.is_null() {
        return String::new();
    }
    String::from_utf8_lossy(&unsafe { crate::string::bytes(string) }).into_owned()
}

/// A notification name a guest reads as a global, as `(Mach-O name, object)`.
///
/// Interned the same way IOKit's keys are, and for the same reason: a guest
/// compares the constant against the name it was handed, and two objects with
/// equal text are not the same object.
pub fn name_object(text: &'static str) -> u64 {
    corefoundation::base::interned_name(text)
}

/// The CoreFoundation spellings, which name the same centers and the same
/// observers as the class above.
///
/// A center is an object rather than an opaque handle so that the local one can
/// simply *be* `+[NSNotificationCenter defaultCenter]` - which is what Apple's
/// `CFNotificationCenterGetLocalCenter` is, and what makes a notification posted
/// through one arrive at an observer registered through the other.
pub mod cf {
    // The C spellings are the interface; renaming them would only hide it.
    #![allow(non_snake_case)]

    use std::ffi::c_void;

    use objc::object::Id;

    use super::{CALLBACK_OBSERVERS, Callback, CallbackObserver};

    /// `CFNotificationCenterGetLocalCenter`, which is this process's own.
    pub fn local_center() -> Id {
        super::default_center_object()
    }

    unsafe extern "C" fn CFNotificationCenterGetLocalCenter() -> Id {
        local_center()
    }

    /// The center for notifications between processes, which is
    /// `+[NSDistributedNotificationCenter defaultCenter]`; see
    /// [`crate::distributed`].
    unsafe extern "C" fn CFNotificationCenterGetDistributedCenter() -> Id {
        crate::distributed::center()
    }

    /// `CFNotificationCenterAddObserver(center, observer, callback, name,
    /// object, suspensionBehavior)`
    ///
    /// The suspension behaviour is ignored: a suspended process holds every
    /// distributed notification until it resumes; see [`crate::distributed`].
    unsafe extern "C" fn CFNotificationCenterAddObserver(
        center: Id,
        observer: *const c_void,
        callback: Option<Callback>,
        name: Id,
        object: *const c_void,
        _suspension: isize,
    ) {
        let Some(callback) = callback else {
            return;
        };
        // SAFETY: null or a string.
        let name = (!name.is_null()).then(|| unsafe { super::text_of(name) });
        CALLBACK_OBSERVERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(CallbackObserver {
                center,
                observer,
                callback,
                name,
                object,
            });
        if center == crate::distributed::center() {
            crate::distributed::listen_now();
        }
    }

    unsafe extern "C" fn CFNotificationCenterRemoveEveryObserver(
        center: Id,
        observer: *const c_void,
    ) {
        CALLBACK_OBSERVERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|o| o.center != center || o.observer != observer);
        super::REMOVALS.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// `CFNotificationCenterRemoveObserver(center, observer, name, object)`: a
    /// null name or object matches every observation of that observer.
    unsafe extern "C" fn CFNotificationCenterRemoveObserver(
        center: Id,
        observer: *const c_void,
        name: Id,
        object: *const c_void,
    ) {
        // SAFETY: null or a string.
        let name = (!name.is_null()).then(|| unsafe { super::text_of(name) });
        CALLBACK_OBSERVERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|o| {
                o.center != center
                    || o.observer != observer
                    || name
                        .as_ref()
                        .is_some_and(|name| o.name.as_ref() != Some(name))
                    || (!object.is_null() && o.object != object)
            });
        super::REMOVALS.fetch_add(1, std::sync::atomic::Ordering::Release);
    }

    /// `CFNotificationCenterPostNotification(center, name, object, userInfo,
    /// deliverImmediately)`
    ///
    /// The local center is the class above's, so a post reaches every kind of
    /// observer. A post to the distributed center goes to every process in
    /// the prefix, this one included.
    unsafe extern "C" fn CFNotificationCenterPostNotification(
        center: Id,
        name: Id,
        object: *const c_void,
        user_info: Id,
        _immediately: u8,
    ) {
        if name.is_null() {
            return;
        }
        // SAFETY: a string.
        let text = unsafe { super::text_of(name) };
        if center == crate::distributed::center() {
            // The callbacks hear it when it arrives, as every process does.
            crate::distributed::post(&text, object as Id, user_info);
        } else if center == local_center() {
            super::post(&text, object as Id, user_info);
        } else {
            super::post_to_callbacks(center, &text, object, user_info);
        }
    }

    exports::exports! {
        functions {
            "CFNotificationCenterPostNotification" => CFNotificationCenterPostNotification,
            "CFNotificationCenterGetLocalCenter" => CFNotificationCenterGetLocalCenter,
            "CFNotificationCenterGetDistributedCenter" => CFNotificationCenterGetDistributedCenter,
            "CFNotificationCenterAddObserver" => CFNotificationCenterAddObserver,
            "CFNotificationCenterRemoveEveryObserver" => CFNotificationCenterRemoveEveryObserver,
            "CFNotificationCenterRemoveObserver" => CFNotificationCenterRemoveObserver,
        }
    }
}

/// The default center, for a caller with no class object in hand.
pub fn default_center_object() -> Id {
    match objc::class::lookup(c"NSNotificationCenter") {
        Some(class) => center_of(class),
        None => std::ptr::null_mut(),
    }
}

/// SDK `NSNotificationPostingStyle` values.
const POST_WHEN_IDLE: usize = 1;
const POST_ASAP: usize = 2;
const POST_NOW: usize = 3;

/// `NSNotificationCoalescing` bits.
const COALESCE_ON_NAME: usize = 1;
const COALESCE_ON_SENDER: usize = 2;

/// One notification waiting in an `NSNotificationQueue`.
struct QueuedNotification {
    notification: Id,
    name: String,
    sender: Id,
    style: usize,
    modes: Vec<String>,
    serial: u64,
}

/// The state of one `NSNotificationQueue`.
struct NotificationQueueState {
    center: Id,
    /// What has been enqueued and not posted yet, oldest first.
    entries: VecDeque<QueuedNotification>,
    delivering: usize,
    next_serial: u64,
    run_loop: std::sync::Arc<corefoundation::runloop::RunLoop>,
    observer: Option<std::sync::Arc<corefoundation::runloop::Observer>>,
    watched_modes: HashSet<String>,
}

impl NotificationQueueState {
    fn new(center: Id) -> NotificationQueueState {
        NotificationQueueState {
            center: objc::arc::retain(center),
            entries: VecDeque::new(),
            delivering: 0,
            next_serial: 0,
            run_loop: corefoundation::runloop::current(),
            observer: None,
            watched_modes: HashSet::new(),
        }
    }

    fn update_modes(&mut self, receiver: Id) {
        use corefoundation::runloop::{self, activity};
        let pending: HashSet<_> = self
            .entries
            .iter()
            .flat_map(|entry| entry.modes.iter().cloned())
            .collect();
        if pending == self.watched_modes {
            return;
        }
        let observer = self.observer.get_or_insert_with(|| {
            runloop::new_observer(
                activity::BEFORE_TIMERS | activity::BEFORE_WAITING | activity::EXIT,
                true,
                0,
                Some(deliver_queued),
                receiver as usize,
            )
        });
        for mode in self.watched_modes.difference(&pending) {
            self.run_loop.remove_observer(observer, mode);
        }
        // Removing common modes can also remove an explicit registration.
        for mode in &pending {
            self.run_loop.add_observer(observer, mode);
        }
        self.watched_modes = pending;
    }
}

impl Drop for NotificationQueueState {
    fn drop(&mut self) {
        if let Some(observer) = &self.observer {
            observer.invalidate();
            for mode in &self.watched_modes {
                self.run_loop.remove_observer(observer, mode);
            }
        }
        for entry in self.entries.drain(..) {
            objc::arc::release(entry.notification);
        }
        if !self.center.is_null() {
            objc::arc::release(self.center);
        }
    }
}

fn queue_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        objc::class::ptr(crate::boxed::register::<NotificationQueueState>(
            c"NSNotificationQueue",
            None,
        )) as usize
    });
    // SAFETY: a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// # Safety
///
/// `receiver` must be null or an `NSNotificationQueue` this runtime allocated.
unsafe fn queue_of<'a>(receiver: Id) -> Option<&'a mut NotificationQueueState> {
    unsafe { crate::boxed::contents::<NotificationQueueState>(receiver, queue_class()) }
}

/// Cached fields avoid guest calls while the queue is borrowed.
fn queued_matches(queued: &QueuedNotification, name: &str, sender: Id, mask: usize) -> bool {
    mask != 0
        && (mask & COALESCE_ON_NAME == 0 || queued.name == name)
        && (mask & COALESCE_ON_SENDER == 0 || queued.sender == sender)
}

struct HeldObject(Id);

impl HeldObject {
    fn new(object: Id) -> Self {
        Self(objc::arc::retain(object))
    }
}

impl Drop for HeldObject {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

/// # Safety
///
/// `notification` must be a live notification.
unsafe fn matching_fields(notification: Id) -> (String, Id) {
    let name = unsafe { name_of(notification) };
    let name = unsafe { text_of(name) };
    (name, unsafe { object_of(notification) })
}

/// Add `notification` to the queue, dropping earlier entries `mask` coalesces.
///
/// # Safety
///
/// `notification` must be a live notification this runtime made.
unsafe fn push_queued(
    receiver: Id,
    notification: Id,
    style: usize,
    mask: usize,
    modes: Vec<String>,
) {
    let retained = HeldObject::new(notification);
    let (name, sender) = unsafe { matching_fields(notification) };
    let removed = {
        let Some(queue) = (unsafe { queue_of(receiver) }) else {
            return;
        };
        let mut removed = Vec::new();
        queue.entries.retain(|entry| {
            if queued_matches(entry, &name, sender, mask) {
                removed.push(entry.notification);
                false
            } else {
                true
            }
        });
        let serial = queue.next_serial;
        queue.next_serial = serial.checked_add(1).expect("notification serial overflow");
        queue.entries.push_back(QueuedNotification {
            notification: retained.0,
            name,
            sender,
            style,
            modes,
            serial,
        });
        std::mem::forget(retained);
        queue.update_modes(receiver);
        removed
    };
    for notification in removed {
        objc::arc::release(notification);
    }
}

/// Post one queued notification through its center.
///
/// # Safety
///
/// `notification` must be a notification this runtime made.
unsafe fn post_queued(center: Id, notification: Id) {
    unsafe { post_notification(center, objc::sel::get("postNotification:"), notification) };
}

/// Deliver only entries eligible at this phase, retaining the original object.
unsafe fn flush(receiver: Id, activity: u32, mode: &str) {
    use corefoundation::runloop;
    let _receiver = HeldObject::new(receiver);
    let (center, limit) = {
        let Some(queue) = (unsafe { queue_of(receiver) }) else {
            return;
        };
        if queue.delivering != 0 {
            return;
        }
        queue.delivering += 1;
        (queue.center, queue.next_serial)
    };
    let run_loop = runloop::current();
    // ASAP precedes idle even when both become eligible before waiting.
    for style in [POST_ASAP, POST_WHEN_IDLE] {
        if style == POST_WHEN_IDLE && activity != runloop::activity::BEFORE_WAITING {
            continue;
        }
        loop {
            let entry = {
                let queue = unsafe { queue_of(receiver) }.expect("a queue");
                let at = queue.entries.iter().position(|entry| {
                    entry.serial < limit
                        && entry.style == style
                        && entry
                            .modes
                            .iter()
                            .any(|requested| run_loop.includes(requested, mode))
                });
                at.and_then(|at| {
                    let entry = queue.entries.remove(at);
                    queue.update_modes(receiver);
                    entry
                })
            };
            let Some(entry) = entry else {
                break;
            };
            let _notification = HeldObject(entry.notification);
            unsafe { post_queued(center, entry.notification) };
        }
    }
    unsafe { queue_of(receiver) }.expect("a queue").delivering -= 1;
}

unsafe extern "C" fn deliver_queued(
    _observer: corefoundation::base::CFTypeRef,
    activity: u32,
    info: *mut c_void,
) {
    if let Some(mode) = corefoundation::runloop::current().current_mode() {
        unsafe { flush(info as Id, activity, &mode) };
    }
}

unsafe extern "C" fn default_queue(_class: Id, _sel: Sel) -> Id {
    thread_local! {
        static QUEUE: HeldObject = HeldObject(crate::boxed::make(
            queue_class(),
            NotificationQueueState::new(default_center_object()),
        ));
    }
    QUEUE.with(|queue| queue.0)
}

unsafe extern "C" fn queue_init(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a newly allocated instance of this class.
    unsafe {
        crate::boxed::fill(
            receiver,
            NotificationQueueState::new(default_center_object()),
        )
    };
    receiver
}

unsafe extern "C" fn init_with_notification_center(receiver: Id, _sel: Sel, center: Id) -> Id {
    let center = match center.is_null() {
        true => default_center_object(),
        false => center,
    };
    // SAFETY: a newly allocated instance of this class.
    unsafe { crate::boxed::fill(receiver, NotificationQueueState::new(center)) };
    receiver
}

/// # Safety
///
/// The receiver belongs to this thread; notification and modes are live objects.
unsafe fn enqueue(receiver: Id, notification: Id, style: usize, mask: usize, modes: Id) {
    if notification.is_null() {
        return;
    }
    let _receiver = HeldObject::new(receiver);
    let _notification = HeldObject::new(notification);
    let Some(center) = (unsafe { queue_of(receiver) }).map(|queue| queue.center) else {
        return;
    };
    match style {
        POST_NOW => unsafe { post_queued(center, notification) },
        POST_ASAP | POST_WHEN_IDLE => {
            let modes = if modes.is_null() {
                vec![corefoundation::runloop::DEFAULT_MODE.to_owned()]
            } else {
                let Some(array) = (unsafe { corefoundation::collections::array_view(modes as _) })
                else {
                    objc::fail!("NSNotificationQueue: modes must be an array");
                };
                // A string subclass can empty the array in -length.
                let snapshot: Vec<_> = array
                    .values
                    .iter()
                    .map(|&mode| HeldObject::new(mode as Id))
                    .collect();
                snapshot
                    .iter()
                    .map(|mode| unsafe { text_of(mode.0) })
                    .collect()
            };
            unsafe { push_queued(receiver, notification, style, mask, modes) };
        }
        _ => objc::fail!("NSNotificationQueue: unsupported posting style {style}"),
    }
}

unsafe extern "C" fn enqueue_with_style(receiver: Id, _sel: Sel, notification: Id, style: usize) {
    unsafe {
        enqueue(
            receiver,
            notification,
            style,
            COALESCE_ON_NAME | COALESCE_ON_SENDER,
            std::ptr::null_mut(),
        )
    };
}

unsafe extern "C" fn enqueue_with_coalescing(
    receiver: Id,
    _sel: Sel,
    notification: Id,
    style: usize,
    mask: usize,
    modes: Id,
) {
    unsafe { enqueue(receiver, notification, style, mask, modes) };
}

/// Remove every queued notification matching `notification` under `mask`.
///
/// A notification already posted is past cancelling; what this reaches is what a
/// handler left queued, which is why it is worth calling from one.
///
/// # Safety
///
/// `notification` must be null or a live notification this runtime made.
unsafe fn dequeue_matching(receiver: Id, notification: Id, mask: usize) {
    if notification.is_null() {
        return;
    }
    let _receiver = HeldObject::new(receiver);
    let _notification = HeldObject::new(notification);
    let (name, sender) = unsafe { matching_fields(notification) };
    let removed = {
        let Some(queue) = (unsafe { queue_of(receiver) }) else {
            return;
        };
        let mut removed = Vec::new();
        queue.entries.retain(|entry| {
            if queued_matches(entry, &name, sender, mask) {
                removed.push(entry.notification);
                false
            } else {
                true
            }
        });
        queue.update_modes(receiver);
        removed
    };
    for notification in removed {
        objc::arc::release(notification);
    }
}

unsafe extern "C" fn dequeue_notifications_matching(
    receiver: Id,
    _sel: Sel,
    notification: Id,
    mask: usize,
) {
    // SAFETY: as `dequeue_matching`.
    unsafe { dequeue_matching(receiver, notification, mask) };
}

unsafe extern "C" fn notification_dealloc(receiver: Id, _sel: Sel) {
    let (name, object, user_info) = unsafe {
        let n = receiver.cast::<Notification>();
        ((*n).name, (*n).object, (*n).user_info)
    };
    objc::arc::release(name);
    objc::arc::release(object);
    objc::arc::release(user_info);
    objc::arc::finalize(receiver);
}

pub(crate) fn install() {
    let notification = notification_class();
    notification.replace_method(
        objc::sel::get("dealloc"),
        notification_dealloc as *const c_void,
        c"v16@0:8",
    );
    methods!(notification, {
        "name" => name, c"@16@0:8";
        "object" => object, c"@16@0:8";
        "userInfo" => user_info, c"@16@0:8";
    });
    class_methods!(notification, {
        "notificationWithName:object:" => notification_with_name, c"@32@0:8@16@24";
    });

    let center =
        corefoundation::base::register(c"NSNotificationCenter", None, size_of::<usize>(), false);
    class_methods!(center, {
        "defaultCenter" => default_center, c"@16@0:8";
    });
    methods!(center, {
        "addObserver:selector:name:object:" => add_observer, c"v48@0:8@16:24@32@40";
        "addObserverForName:object:queue:usingBlock:"
            => add_observer_for_name, c"@48@0:8@16@24@32@?40";
        "removeObserver:" => remove_observer, c"v24@0:8@16";
        "removeObserver:name:object:" => remove_observer_name, c"v40@0:8@16@24@32";
        "postNotification:" => post_notification, c"v24@0:8@16";
        "postNotificationName:object:" => post_name, c"v32@0:8@16@24";
        "postNotificationName:object:userInfo:" => post_name_user_info, c"v40@0:8@16@24@32";
    });
    install_queue();
}

fn install_queue() {
    let class = queue_class();
    class_methods!(class, {
        "defaultQueue" => default_queue, c"@16@0:8"
    });
    methods!(class, {
        "init" => queue_init, c"@16@0:8";
        "initWithNotificationCenter:" => init_with_notification_center, c"@24@0:8@16";
        "enqueueNotification:postingStyle:" => enqueue_with_style, c"v32@0:8@16Q24";
        "enqueueNotification:postingStyle:coalesceMask:forModes:"
            => enqueue_with_coalescing, c"v44@0:8@16Q24Q32@40";
        "dequeueNotificationsMatching:coalesceMask:"
            => dequeue_notifications_matching, c"v32@0:8@16Q24"
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use crate::block::fake;

    struct TestPool(*mut c_void);

    impl TestPool {
        fn new() -> Self {
            Self(objc::arc::pool_push())
        }
    }

    impl Drop for TestPool {
        fn drop(&mut self) {
            objc::arc::pool_pop(self.0);
        }
    }

    fn run_queue_turn() {
        use corefoundation::runloop::{self, DEFAULT_MODE};
        runloop::current().run_in_mode(DEFAULT_MODE, 0.0, false);
    }

    static SEEN: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    unsafe extern "C" fn record(_receiver: Id, _sel: Sel, notification: Id) {
        // SAFETY: a posted notification, whose name is a string.
        let text = unsafe { text_of(name_of(notification)) };
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(text);
    }

    /// An observer built for one test, so the tests do not share a table entry.
    fn observer(class_name: &std::ffi::CStr) -> Id {
        crate::bootstrap();
        let class = corefoundation::base::register(class_name, None, size_of::<usize>(), false);
        methods!(class, {
            "heard:" => record, c"v24@0:8@16";
        });
        objc::object::create_instance(class, 0)
    }

    static REMOVED_BY_HANDLER: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn remove_the_other(_receiver: Id, _sel: Sel, _notification: Id) {
        let other = REMOVED_BY_HANDLER.load(Ordering::SeqCst) as Id;
        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(
                default_center_object(),
                objc::sel::get("removeObserver:"),
                other,
            )
        };
    }

    #[test]
    fn an_observer_removed_by_an_earlier_handler_is_not_sent_the_post() {
        crate::bootstrap();
        let class = corefoundation::base::register(
            c"RosemaryTestNotificationRemover",
            None,
            size_of::<usize>(),
            false,
        );
        methods!(class, {
            "removeOther:" => remove_the_other, c"v24@0:8@16";
        });
        let remover = objc::object::create_instance(class, 0);
        let removed = observer(c"RosemaryTestNotificationRemovedObserver");
        REMOVED_BY_HANDLER.store(removed as usize, Ordering::SeqCst);
        for (who, selector) in [(remover, "removeOther:"), (removed, "heard:")] {
            OBSERVERS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(Observer {
                    center: default_center_object(),
                    observer: WeakObserver::new(who),
                    selector: objc::sel::get(selector),
                    name: Some("RosemaryRemovedMidPost".into()),
                    object: std::ptr::null_mut(),
                });
        }
        post(
            "RosemaryRemovedMidPost",
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        let heard = SEEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|n| n == "RosemaryRemovedMidPost");
        OBSERVERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|o| o.observer.address() != remover);
        assert!(!heard);
    }

    #[test]
    fn an_observer_hears_the_name_it_registered_and_no_other() {
        let who = observer(c"RosemaryTestNotificationObserver");
        OBSERVERS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(Observer {
                center: default_center_object(),
                observer: WeakObserver::new(who),
                selector: objc::sel::get("heard:"),
                name: Some("RosemaryWanted".into()),
                object: std::ptr::null_mut(),
            });
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
        post(
            "RosemaryUnwanted",
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        post("RosemaryWanted", std::ptr::null_mut(), std::ptr::null_mut());
        let seen = SEEN.lock().unwrap_or_else(|e| e.into_inner()).clone();
        assert_eq!(seen, ["RosemaryWanted"]);
    }

    /// The notification the observer is handed carries the sender it was posted
    /// with, which is the whole reason the argument is a real object.
    #[test]
    fn a_notification_carries_its_sender() {
        crate::bootstrap();
        let sender = crate::string::from_str("sender");
        let n = make("RosemaryNamed", sender, std::ptr::null_mut());
        // SAFETY: `-object` is `id (id, SEL)`.
        let got = unsafe { object(n, objc::sel::get("object")) };
        assert_eq!(got, sender);
        // SAFETY: `-name` is `id (id, SEL)`, and its result is a string.
        let text = unsafe { text_of(name(n, objc::sel::get("name"))) };
        assert_eq!(text, "RosemaryNamed");
    }

    /// The same name is the same object every time, because a guest compares
    /// the global it was given against the one it stored.
    #[test]
    fn a_name_global_is_one_object() {
        assert_eq!(
            name_object("NSApplicationDidFinishLaunchingNotification"),
            name_object("NSApplicationDidFinishLaunchingNotification")
        );
    }

    fn send0(receiver: Id, selector: &str) -> Id {
        // SAFETY: every selector sent here is `id (id, SEL)`.
        unsafe { objc::msg_send!(receiver, objc::sel::get(selector); Id) }
    }

    /// What each center's observer heard, as `(center, name)`.
    static BY_CENTER: std::sync::Mutex<Vec<(usize, String)>> = std::sync::Mutex::new(Vec::new());

    unsafe extern "C" fn record_center(receiver: Id, _sel: Sel, notification: Id) {
        // SAFETY: a posted notification, whose name is a string.
        let text = unsafe { text_of(name_of(notification)) };
        // The observer's single ivar word holds the center it registered with.
        let center = unsafe { *(receiver as *const usize).add(1) };
        BY_CENTER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((center, text));
    }

    /// Register an observer of `name` on `center` that records into [`BY_CENTER`].
    fn observe_on(center: Id, name: &str) -> Id {
        crate::bootstrap();
        let class = corefoundation::base::register(
            c"RosemaryTestCenterObserver",
            None,
            2 * size_of::<usize>(),
            false,
        );
        methods!(class, {
            "heard:" => record_center, c"v24@0:8@16";
        });
        let who = objc::object::create_instance(class, 0);
        // SAFETY: the instance has room for one word past its `isa`.
        unsafe { *(who as *mut usize).add(1) = center as usize };
        let name = crate::string::from_str(name);
        // SAFETY: `-addObserver:selector:name:object:` is
        // `void (id, SEL, id, SEL, id, id)`.
        unsafe {
            add_observer(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                who,
                objc::sel::get("heard:"),
                name,
                std::ptr::null_mut(),
            )
        };
        objc::arc::release(name);
        who
    }

    fn post_on(center: Id, name: &str) {
        let name = crate::string::from_str(name);
        // SAFETY: `-postNotificationName:object:` is `void (id, SEL, id, id)`.
        unsafe {
            post_name(
                center,
                objc::sel::get("postNotificationName:object:"),
                name,
                std::ptr::null_mut(),
            )
        };
        objc::arc::release(name);
    }

    fn heard_by(center: Id, name: &str) -> usize {
        BY_CENTER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(c, n)| *c == center as usize && n == name)
            .count()
    }

    /// `[[NSNotificationCenter alloc] init]` is its own event bus: it neither
    /// hears the default center's posts nor leaks its own to the default's
    /// observers.
    #[test]
    fn a_private_center_does_not_hear_the_default_center() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSNotificationCenter").expect("registered");
        let private = send0(send0(objc::class::ptr(class) as Id, "alloc"), "init");
        let default = default_center_object();
        assert_ne!(private, default);

        const NAME: &str = "RosemaryPrivateCenterEvent";
        let on_private = observe_on(private, NAME);
        let on_default = observe_on(default, NAME);
        post_on(default, NAME);
        assert_eq!(
            heard_by(private, NAME),
            0,
            "a default post reached a private center"
        );
        assert_eq!(heard_by(default, NAME), 1);
        post_on(private, NAME);
        assert_eq!(heard_by(private, NAME), 1);
        assert_eq!(
            heard_by(default, NAME),
            1,
            "a private post reached the default center"
        );

        for (center, who) in [(private, on_private), (default, on_default)] {
            // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
            unsafe { remove_observer(center, objc::sel::get("removeObserver:"), who) };
        }
    }

    unsafe extern "C" fn subclass_name(_receiver: Id, _sel: Sel) -> Id {
        name_object("RosemarySubclassedNotification") as Id
    }

    unsafe extern "C" fn subclass_nil(_receiver: Id, _sel: Sel) -> Id {
        std::ptr::null_mut()
    }

    /// A subclass of `NSNotification` keeps its state where it likes and
    /// answers through `-name`, `-object` and `-userInfo`, so posting it must
    /// ask rather than read this crate's layout.
    #[test]
    fn a_notification_subclass_is_posted_under_its_own_name() {
        crate::bootstrap();
        let class = corefoundation::base::register(
            c"RosemaryTestNotificationSubclass",
            Some(notification_class()),
            size_of::<usize>(),
            false,
        );
        methods!(class, {
            "name" => subclass_name, c"@16@0:8";
            "object" => subclass_nil, c"@16@0:8";
            "userInfo" => subclass_nil, c"@16@0:8";
        });
        let default = default_center_object();
        let who = observe_on(default, "RosemarySubclassedNotification");
        let notification = objc::object::create_instance(class, 0);
        // SAFETY: `-postNotification:` is `void (id, SEL, id)`.
        unsafe { post_notification(default, objc::sel::get("postNotification:"), notification) };
        assert_eq!(heard_by(default, "RosemarySubclassedNotification"), 1);
        // SAFETY: as above.
        unsafe { remove_observer(default, objc::sel::get("removeObserver:"), who) };
    }

    static HEARD: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    unsafe extern "C" fn record_block(_block: Id, notification: Id) {
        // SAFETY: a notification this crate posted.
        let n = unsafe { &*(notification as *const Notification) };
        // SAFETY: its name is a string.
        let text = unsafe { text_of(n.name) };
        HEARD.lock().unwrap_or_else(|e| e.into_inner()).push(text);
    }

    fn add_block_observer(
        name: &str,
        queue: Id,
        imp: *const c_void,
    ) -> (Id, Box<fake::GlobalBlock>) {
        crate::bootstrap();
        let block = fake::block(imp);
        let name = crate::string::from_str(name);
        // SAFETY: the prototype is the method's, and the block is a valid
        // literal whose `invoke` takes itself and one object.
        let token = unsafe {
            add_observer_for_name(
                default_center_object(),
                objc::sel::get("addObserverForName:object:queue:usingBlock:"),
                name,
                std::ptr::null_mut(),
                queue,
                block.id(),
            )
        };
        objc::arc::release(name);
        assert!(!token.is_null());
        (token, block)
    }

    /// A block observer with no queue hears its name on the posting thread, and
    /// stops hearing anything once its token is removed.
    #[test]
    fn a_block_observer_hears_its_name_until_it_is_removed() {
        let (token, _block) = add_block_observer(
            "RosemaryBlockWanted",
            std::ptr::null_mut(),
            record_block as *const c_void,
        );
        HEARD.lock().unwrap_or_else(|e| e.into_inner()).clear();
        post(
            "RosemaryBlockUnwanted",
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        post(
            "RosemaryBlockWanted",
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        assert_eq!(
            HEARD.lock().unwrap_or_else(|e| e.into_inner()).clone(),
            ["RosemaryBlockWanted"]
        );

        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(
                default_center_object(),
                objc::sel::get("removeObserver:"),
                token,
            )
        };
        post(
            "RosemaryBlockWanted",
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );
        assert_eq!(
            HEARD.lock().unwrap_or_else(|e| e.into_inner()).len(),
            1,
            "a removed block observer still heard a post"
        );
    }

    /// The thread the queued handler ran on, which is what the `queue:`
    /// argument decides.
    static ON_QUEUE: std::sync::Mutex<Option<std::thread::ThreadId>> = std::sync::Mutex::new(None);
    static DELIVERED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn record_thread(_block: Id, _notification: Id) {
        *ON_QUEUE.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::thread::current().id());
        DELIVERED.fetch_add(1, Ordering::SeqCst);
    }

    /// A block observer given a queue is delivered *through* it, on the queue's
    /// thread rather than the poster's.
    #[test]
    fn a_block_observer_with_a_queue_is_delivered_on_it() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSOperationQueue").expect("registered by `operation`");
        // SAFETY: `+new` is `id (Class, SEL)`.
        let queue =
            unsafe { objc::msg_send!(objc::class::ptr(class) as Id, objc::sel::get("new"); Id) };
        assert!(!queue.is_null());

        let (token, _block) =
            add_block_observer("RosemaryBlockQueued", queue, record_thread as *const c_void);
        DELIVERED.store(0, Ordering::SeqCst);
        post(
            "RosemaryBlockQueued",
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        );

        for _ in 0..500 {
            if DELIVERED.load(Ordering::SeqCst) != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(DELIVERED.load(Ordering::SeqCst), 1, "the handler never ran");
        assert_ne!(
            *ON_QUEUE.lock().unwrap_or_else(|e| e.into_inner()),
            Some(std::thread::current().id()),
            "the handler ran on the posting thread"
        );

        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(
                default_center_object(),
                objc::sel::get("removeObserver:"),
                token,
            )
        };
        objc::arc::release(queue);
    }

    #[test]
    fn the_default_queue_is_one_object() {
        crate::bootstrap();
        // SAFETY: direct calls with the signatures installed above.
        unsafe {
            let class = objc::class::ptr(queue_class()) as Id;
            let first = default_queue(class, objc::sel::get("defaultQueue"));
            let second = default_queue(class, objc::sel::get("defaultQueue"));
            assert!(!first.is_null());
            assert_eq!(first, second);
        }
    }

    #[test]
    fn enqueue_posts_the_notification_through_its_center() {
        crate::bootstrap();
        let _pool = TestPool::new();
        // SAFETY: a private center and queue this test owns.
        unsafe {
            let center_class = objc::class::lookup(c"NSNotificationCenter").expect("registered");
            let center = send0(send0(objc::class::ptr(center_class) as Id, "alloc"), "init");
            let alloc = objc::object::create_instance(queue_class(), 0);
            let queue = init_with_notification_center(
                alloc,
                objc::sel::get("initWithNotificationCenter:"),
                center,
            );
            const NAME: &str = "RosemaryQueueEvent";
            let observer = observe_on(center, NAME);
            let notification = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            enqueue_with_style(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:"),
                notification,
                POST_NOW,
            );
            assert_eq!(heard_by(center, NAME), 1);
            // SAFETY: `-removeObserver:` and a queue this test made.
            remove_observer(center, objc::sel::get("removeObserver:"), observer);
            objc::arc::release(queue);
            objc::arc::release(center);
        }
    }

    /// The posting and coalescing values are Apple's numbers: a guest passes
    /// one in, so the number is the interface.
    #[test]
    fn the_posting_and_coalescing_values_are_the_sdk_ones() {
        assert_eq!((POST_WHEN_IDLE, POST_ASAP, POST_NOW), (1, 2, 3));
        assert_eq!((COALESCE_ON_NAME, COALESCE_ON_SENDER), (1, 2));
    }

    /// A private center, and a queue made for it, which no other test shares.
    ///
    /// # Safety
    ///
    /// Called on the test thread, with `crate::bootstrap()` already run.
    unsafe fn queue_on_private_center() -> (Id, Id) {
        // SAFETY: the center class this crate registered, and a queue this
        // runtime makes.
        unsafe {
            let center_class = objc::class::lookup(c"NSNotificationCenter").expect("registered");
            let center = send0(send0(objc::class::ptr(center_class) as Id, "alloc"), "init");
            let alloc = objc::object::create_instance(queue_class(), 0);
            let queue = init_with_notification_center(
                alloc,
                objc::sel::get("initWithNotificationCenter:"),
                center,
            );
            (queue, center)
        }
    }

    #[test]
    fn mode_strings_survive_an_array_emptied_by_the_first_length_query() {
        static MODES: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn empty_array(_: Id, _: Sel) -> usize {
            let array = MODES.load(Ordering::SeqCst) as *const c_void;
            unsafe { corefoundation::api::CFArrayRemoveAllValues(array) };
            0
        }
        crate::bootstrap();
        let _pool = TestPool::new();
        let class = corefoundation::base::register(
            c"RosemaryMutatingMode",
            objc::class::lookup(c"NSString"),
            size_of::<Id>(),
            false,
        );
        methods!(class, {
            "length" => empty_array, c"Q16@0:8";
        });
        let first = objc::object::create_instance(class, 0);
        let second = crate::string::from_str("OtherMode");
        let modes = corefoundation::collections::new_array(
            &[first.cast(), second.cast()],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            true,
        );
        MODES.store(modes as usize, Ordering::SeqCst);
        objc::arc::release(first);
        objc::arc::release(second);
        unsafe {
            let (queue, center) = queue_on_private_center();
            let event = make("ModeSnapshot", std::ptr::null_mut(), std::ptr::null_mut());
            enqueue(queue, event, POST_ASAP, 0, modes as Id);
            assert_eq!(corefoundation::api::CFArrayGetCount(modes), 0);
            let state = queue_of(queue).unwrap();
            assert_eq!(state.entries[0].modes, ["", "OtherMode"]);
            let observer = state.observer.clone().unwrap();
            let run_loop = state.run_loop.clone();
            assert!(run_loop.contains_observer(&observer, "OtherMode"));
            objc::arc::release(queue);
            assert!(!run_loop.contains_observer(&observer, "OtherMode"));
            objc::arc::release(center);
            corefoundation::api::CFRelease(modes);
        }
    }

    #[test]
    fn an_asap_enqueue_waits_for_the_run_loop() {
        crate::bootstrap();
        let _pool = TestPool::new();
        // SAFETY: a private center and queue this test owns.
        unsafe {
            let (queue, center) = queue_on_private_center();
            const NAME: &str = "RosemaryAsapQueueEvent";
            let observer = observe_on(center, NAME);
            let notification = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            enqueue_with_style(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:"),
                notification,
                POST_ASAP,
            );
            assert_eq!(heard_by(center, NAME), 0);
            run_queue_turn();
            assert_eq!(heard_by(center, NAME), 1);
            let state = queue_of(queue).expect("the queue");
            assert_eq!(state.entries.len(), 0, "nothing is left queued");
            assert_eq!(state.delivering, 0, "the delivery finished");
            remove_observer(center, objc::sel::get("removeObserver:"), observer);
            objc::arc::release(queue);
            objc::arc::release(center);
        }
    }

    static HANDLER_QUEUE: AtomicUsize = AtomicUsize::new(0);
    static HANDLER_POSTS: AtomicUsize = AtomicUsize::new(0);

    /// A handler that, on its first delivery, enqueues two notifications of its
    /// own name - the second coalescing on that name.
    unsafe extern "C" fn enqueue_from_handler(_receiver: Id, _sel: Sel, _notification: Id) {
        if HANDLER_POSTS.fetch_add(1, Ordering::SeqCst) != 0 {
            return;
        }
        let queue = HANDLER_QUEUE.load(Ordering::SeqCst) as Id;
        const NAME: &str = "RosemaryCoalescedFromHandler";
        // SAFETY: notifications this runtime makes, and a queue this test owns.
        unsafe {
            let first = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            let second = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            enqueue_with_style(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:"),
                first,
                POST_ASAP,
            );
            enqueue_with_coalescing(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:coalesceMask:forModes:"),
                second,
                POST_ASAP,
                COALESCE_ON_NAME,
                std::ptr::null_mut(),
            );
        }
    }

    /// What a handler enqueues is queued behind the delivery running, so a later
    /// enqueue can coalesce it away before it is posted: the first of the two
    /// never reaches an observer.
    #[test]
    fn a_handler_can_coalesce_the_notifications_it_enqueues() {
        crate::bootstrap();
        let _pool = TestPool::new();
        HANDLER_POSTS.store(0, Ordering::SeqCst);
        // SAFETY: a private center and queue this test owns.
        unsafe {
            let (queue, center) = queue_on_private_center();
            const NAME: &str = "RosemaryCoalescedFromHandler";
            let class = corefoundation::base::register(
                c"RosemaryTestCoalescingHandler",
                None,
                size_of::<usize>(),
                false,
            );
            methods!(class, {
                "heard:" => enqueue_from_handler, c"v24@0:8@16";
            });
            let handler = objc::object::create_instance(class, 0);
            let name = crate::string::from_str(NAME);
            add_observer(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                handler,
                objc::sel::get("heard:"),
                name,
                std::ptr::null_mut(),
            );
            objc::arc::release(name);
            HANDLER_QUEUE.store(queue as usize, Ordering::SeqCst);

            let notification = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            enqueue_with_style(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:"),
                notification,
                POST_ASAP,
            );
            use corefoundation::runloop::{DEFAULT_MODE, activity, current};
            let observer = queue_of(queue).unwrap().observer.clone().unwrap();
            assert_eq!(HANDLER_POSTS.load(Ordering::SeqCst), 0);
            flush(queue, activity::BEFORE_TIMERS, DEFAULT_MODE);
            assert_eq!(HANDLER_POSTS.load(Ordering::SeqCst), 1);
            assert!(current().contains_observer(&observer, DEFAULT_MODE));
            run_queue_turn();
            assert_eq!(HANDLER_POSTS.load(Ordering::SeqCst), 2);
            assert!(!current().contains_observer(&observer, DEFAULT_MODE));
            let state = queue_of(queue).expect("the queue");
            assert_eq!(state.entries.len(), 0);
            assert_eq!(state.delivering, 0);

            remove_observer(center, objc::sel::get("removeObserver:"), handler);
            objc::arc::release(queue);
            objc::arc::release(center);
        }
    }

    static DEQUEUE_QUEUE: AtomicUsize = AtomicUsize::new(0);
    static DEQUEUE_POSTS: AtomicUsize = AtomicUsize::new(0);

    /// A handler that enqueues one notification and cancels it again.
    unsafe extern "C" fn enqueue_then_dequeue(_receiver: Id, _sel: Sel, _notification: Id) {
        if DEQUEUE_POSTS.fetch_add(1, Ordering::SeqCst) != 0 {
            return;
        }
        let queue = DEQUEUE_QUEUE.load(Ordering::SeqCst) as Id;
        const NAME: &str = "RosemaryDequeuedFromHandler";
        // SAFETY: a notification this runtime makes, and a queue this test owns.
        unsafe {
            let extra = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            enqueue_with_style(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:"),
                extra,
                POST_ASAP,
            );
            // Still queued - the delivery in progress has not finished - so this
            // is a cancellation and not a no-op.
            dequeue_matching(queue, extra, COALESCE_ON_NAME);
            let state = queue_of(queue).expect("the queue");
            assert_eq!(state.entries.len(), 0, "the dequeue removed it");
            assert!(state.watched_modes.is_empty());
            assert!(!state.run_loop.contains_observer(
                state.observer.as_ref().unwrap(),
                corefoundation::runloop::DEFAULT_MODE,
            ));
        }
    }

    #[test]
    fn a_handler_can_dequeue_the_notification_it_enqueued() {
        crate::bootstrap();
        let _pool = TestPool::new();
        DEQUEUE_POSTS.store(0, Ordering::SeqCst);
        // SAFETY: a private center and queue this test owns.
        unsafe {
            let (queue, center) = queue_on_private_center();
            const NAME: &str = "RosemaryDequeuedFromHandler";
            let class = corefoundation::base::register(
                c"RosemaryTestDequeueHandler",
                None,
                size_of::<usize>(),
                false,
            );
            methods!(class, {
                "heard:" => enqueue_then_dequeue, c"v24@0:8@16";
            });
            let handler = objc::object::create_instance(class, 0);
            let name = crate::string::from_str(NAME);
            add_observer(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                handler,
                objc::sel::get("heard:"),
                name,
                std::ptr::null_mut(),
            );
            objc::arc::release(name);
            DEQUEUE_QUEUE.store(queue as usize, Ordering::SeqCst);

            let notification = make(NAME, std::ptr::null_mut(), std::ptr::null_mut());
            enqueue_with_style(
                queue,
                objc::sel::get("enqueueNotification:postingStyle:"),
                notification,
                POST_ASAP,
            );
            run_queue_turn();
            assert_eq!(
                DEQUEUE_POSTS.load(Ordering::SeqCst),
                1,
                "the cancelled notification was never posted"
            );

            remove_observer(center, objc::sel::get("removeObserver:"), handler);
            objc::arc::release(queue);
            objc::arc::release(center);
        }
    }

    static REMOVE_QUEUED_REG: AtomicUsize = AtomicUsize::new(0);
    static QUEUED_RAN: AtomicUsize = AtomicUsize::new(0);

    /// An earlier block observer that removes a later, queued one while the post
    /// is still in progress.
    unsafe extern "C" fn remove_the_queued(_block: Id, _notification: Id) {
        let registration = REMOVE_QUEUED_REG.load(Ordering::SeqCst) as Id;
        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(
                default_center_object(),
                objc::sel::get("removeObserver:"),
                registration,
            )
        };
    }

    unsafe extern "C" fn count_queued(_block: Id, _notification: Id) {
        QUEUED_RAN.fetch_add(1, Ordering::SeqCst);
    }

    /// Removing a queued observer mid-post releases its last external reference
    /// to its queue; the delivery must still find that queue alive.
    #[test]
    fn a_queue_removed_by_an_earlier_observer_stays_alive_for_its_delivery() {
        crate::bootstrap();
        let _pool = TestPool::new();
        const NAME: &str = "RosemaryQueueRemovedMidPost";
        let class = objc::class::lookup(c"NSOperationQueue").expect("registered by `operation`");
        // SAFETY: `+new` is `id (Class, SEL)`.
        let queue =
            unsafe { objc::msg_send!(objc::class::ptr(class) as Id, objc::sel::get("new"); Id) };
        assert!(!queue.is_null());

        // The remover is registered first so it runs before the queued observer.
        let (removal_a, block_a) = add_block_observer(
            NAME,
            std::ptr::null_mut(),
            remove_the_queued as *const std::ffi::c_void,
        );
        let (removal_b, block_b) =
            add_block_observer(NAME, queue, count_queued as *const std::ffi::c_void);
        REMOVE_QUEUED_REG.store(removal_b as usize, Ordering::SeqCst);
        QUEUED_RAN.store(0, Ordering::SeqCst);
        // The registration is now the queue's last external owner.
        objc::arc::release(queue);

        post(NAME, std::ptr::null_mut(), std::ptr::null_mut());

        for _ in 0..500 {
            if QUEUED_RAN.load(Ordering::SeqCst) != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert_eq!(
            QUEUED_RAN.load(Ordering::SeqCst),
            1,
            "the queued handler never ran"
        );

        // SAFETY: removing the still-registered earlier observer.
        unsafe {
            remove_observer(
                default_center_object(),
                objc::sel::get("removeObserver:"),
                removal_a,
            )
        };
        drop(block_a);
        drop(block_b);
    }

    static PROBE_DROPS: AtomicUsize = AtomicUsize::new(0);

    struct DeliveryProbe;

    impl Drop for DeliveryProbe {
        fn drop(&mut self) {
            PROBE_DROPS.fetch_add(1, Ordering::SeqCst);
        }
    }

    /// A notification queued to a suspended queue is released when
    /// `-cancelAllOperations` discards the delivery before it can run.
    #[test]
    fn cancelling_a_suspended_queue_releases_the_queued_notification() {
        crate::bootstrap();
        let _pool = TestPool::new();
        PROBE_DROPS.store(0, Ordering::SeqCst);
        const NAME: &str = "RosemaryCancelledQueuedNotification";
        let class = objc::class::lookup(c"NSOperationQueue").expect("registered by `operation`");
        // SAFETY: `+new` is `id (Class, SEL)`, and `-setSuspended:` takes a BOOL.
        let queue =
            unsafe { objc::msg_send!(objc::class::ptr(class) as Id, objc::sel::get("new"); Id) };
        assert!(!queue.is_null());
        // SAFETY: `-setSuspended:` takes a BOOL, and this may run guest code.
        unsafe {
            darwin::call_as_darwin!(
                objc::msg_send!(queue, objc::sel::get("setSuspended:"), 1u8 => u8; ())
            );
        }

        let probe_class =
            crate::boxed::register::<DeliveryProbe>(c"RosemaryNotificationDeliveryProbe", None);
        let probe = crate::boxed::make(probe_class, DeliveryProbe);
        let (removal, block) = add_block_observer(NAME, queue, record_block as *const c_void);

        // The delivery retains the notification, whose sender is the probe.
        let post_pool = objc::arc::pool_push();
        post(NAME, probe, std::ptr::null_mut());
        objc::arc::pool_pop(post_pool);
        // Drop our own reference: only the notification keeps the probe alive.
        objc::arc::release(probe);
        assert_eq!(
            PROBE_DROPS.load(Ordering::SeqCst),
            0,
            "the queued delivery must keep the notification and its sender alive"
        );

        // SAFETY: `-cancelAllOperations` is `void (id, SEL)`, and it releases
        // the queued deliveries, which can run guest -dealloc.
        unsafe {
            darwin::call_as_darwin!(
                objc::msg_send!(queue, objc::sel::get("cancelAllOperations"); ())
            );
        }
        assert_eq!(
            PROBE_DROPS.load(Ordering::SeqCst),
            1,
            "the cancelled delivery must release the notification"
        );

        // SAFETY: removing the still-registered block observer.
        unsafe {
            remove_observer(
                default_center_object(),
                objc::sel::get("removeObserver:"),
                removal,
            )
        };
        objc::arc::release(queue);
        drop(block);
    }
}
