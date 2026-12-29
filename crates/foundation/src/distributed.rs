//! `NSDistributedNotificationCenter`, and the center
//! `CFNotificationCenterGetDistributedCenter` answers with, which are one
//! object as they are on a Mac.
//!
//! A post goes to every guest of the prefix through `darwin::distnote`, this
//! process included, and arrives on the main thread, which is where a Mac's
//! run loop delivers one. The object of a distributed notification is a string
//! naming the sender, compared by its text, and the user info must be a
//! property list - what is carried is the plist, as a Mac carries it.

use std::collections::VecDeque;
use std::sync::Mutex;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::notification::{HoldQueue, WeakObserver, text_of};
use crate::plist::Value;

/// One `-addObserver:selector:name:object:`, holding its observer weakly as
/// the local center does.
struct Observer {
    observer: WeakObserver,
    selector: Sel,
    /// `None` matches any name.
    name: Option<String>,
    /// `None` matches any sender.
    object: Option<String>,
}

// SAFETY: the ids are used only on the main thread, which is where delivery
// happens; the mutex serializes the table.
unsafe impl Send for Observer {}

static OBSERVERS: Mutex<Vec<Observer>> = Mutex::new(Vec::new());

struct BlockObserver {
    token: Id,
    /// A heap copy of the `void (^)(NSNotification *)`.
    block: usize,
    /// Retained; null delivers on the main thread, as everything here arrives.
    queue: Id,
    name: Option<String>,
    object: Option<String>,
}

// SAFETY: the block is a copy this table owns, and the objects belong to
// runtimes shared across threads already.
unsafe impl Send for BlockObserver {}

static BLOCK_OBSERVERS: Mutex<Vec<BlockObserver>> = Mutex::new(Vec::new());

/// Delivery suspension and the messages that arrived while suspended.
struct SuspensionState {
    suspended: bool,
    held: VecDeque<Vec<u8>>,
    drain_scheduled: bool,
}

static SUSPENSION: Mutex<SuspensionState> = Mutex::new(SuspensionState {
    suspended: false,
    held: VecDeque::new(),
    drain_scheduled: false,
});

fn class() -> &'static Class {
    let parent = objc::class::lookup(c"NSNotificationCenter");
    corefoundation::base::register(
        c"NSDistributedNotificationCenter",
        parent,
        size_of::<usize>(),
        false,
    )
}

/// The one distributed center.
pub fn center() -> Id {
    static CENTER: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *CENTER.get_or_init(|| {
        let center = objc::object::create_instance(class(), 0);
        objc::arc::make_immortal(center);
        center as usize
    }) as Id
}

fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(crate::notification::TRACE_ENV).is_some())
}

/// Start hearing other processes' posts; the first observer does this.
pub(crate) fn listen_now() {
    darwin::distnote::listen(arrived);
}

/// A message from the transport, on its thread: hand it to the main thread.
fn arrived(message: Vec<u8>) {
    let context = Box::into_raw(Box::new(message)) as u64;
    let function = deliver_on_main as *const () as u64;
    // SAFETY: the box is consumed exactly once by `deliver_on_main`.
    unsafe {
        darwin::dispatch::queue::async_f(darwin::dispatch::queue::main_queue(), context, function)
    };
}

/// Deliver now, or hold until suspension ends; never deliver under the lock.
fn deliver_or_hold(message: Vec<u8>) {
    let immediate = {
        let mut state = SUSPENSION.lock().unwrap_or_else(|e| e.into_inner());
        if state.suspended || !state.held.is_empty() {
            state.held.push_back(message);
            if !state.suspended && !state.drain_scheduled {
                state.drain_scheduled = true;
                None
            } else {
                return;
            }
        } else {
            Some(message)
        }
    };
    if let Some(message) = immediate {
        deliver(&message);
    } else {
        // SAFETY: `drain_held_on_main` ignores its context.
        unsafe {
            darwin::dispatch::queue::async_f(
                darwin::dispatch::queue::main_queue(),
                0,
                drain_held_on_main as *const () as u64,
            )
        };
    }
}

/// Drain held messages on the main queue, stopping if a callback re-suspends.
unsafe extern "C" fn drain_held_on_main(_context: *mut std::ffi::c_void) {
    loop {
        let message = {
            let mut state = SUSPENSION.lock().unwrap_or_else(|e| e.into_inner());
            if state.suspended {
                state.drain_scheduled = false;
                return;
            }
            match state.held.pop_front() {
                Some(message) => message,
                None => {
                    state.drain_scheduled = false;
                    return;
                }
            }
        };
        deliver(&message);
    }
}

unsafe extern "C" fn deliver_on_main(context: *mut std::ffi::c_void) {
    // SAFETY: the box `arrived` made.
    let message = *unsafe { Box::from_raw(context.cast::<Vec<u8>>()) };
    deliver_or_hold(message);
}

/// What travels: the name, the sender's string and the user info.
fn encode(name: &str, object: Option<&str>, user_info: Option<Value>) -> Vec<u8> {
    let mut entries = vec![("name".to_owned(), Value::String(name.to_owned()))];
    if let Some(object) = object {
        entries.push(("object".to_owned(), Value::String(object.to_owned())));
    }
    if let Some(info) = user_info {
        entries.push(("userInfo".to_owned(), info));
    }
    crate::plist::write_xml(&Value::Dictionary(entries.into_iter().collect()))
}

fn decode(message: &[u8]) -> Option<(String, Option<String>, Option<Value>)> {
    let Ok(Value::Dictionary(entries)) = crate::plist::parse(message) else {
        return None;
    };
    let text = |key: &str| match entries.get(key) {
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    Some((
        text("name")?,
        text("object"),
        entries.get("userInfo").cloned(),
    ))
}

/// Run every observer of one arrived message.
fn deliver(message: &[u8]) {
    let Some((name, object, info)) = decode(message) else {
        return;
    };
    let matches = |n: &Option<String>, o: &Option<String>| {
        n.as_deref().is_none_or(|n| n == name)
            && o.as_deref().is_none_or(|o| Some(o) == object.as_deref())
    };
    let sender = object
        .as_deref()
        .map_or(std::ptr::null_mut(), crate::string::from_str);
    let user_info = info.as_ref().map_or(std::ptr::null_mut(), |v| {
        crate::objectify::object(v, "a distributed notification's user info")
    });
    let notification = crate::notification::make(&name, sender, user_info);
    objc::arc::release(sender);
    if tracing() {
        eprintln!("rosemary: foundation: distributed {name} arrived");
    }

    let targets: Vec<(Id, Sel)> = {
        let mut table = OBSERVERS.lock().unwrap_or_else(|e| e.into_inner());
        table.retain(|o| !o.observer.address().is_null());
        table
            .iter()
            .filter(|o| matches(&o.name, &o.object))
            .map(|o| (o.observer.load(), o.selector))
            .filter(|(observer, _)| !observer.is_null())
            .collect()
    };
    for (observer, selector) in targets {
        // SAFETY: an observer method takes the notification, by the contract
        // of `-addObserver:selector:name:object:`, and the observer is
        // retained for the send.
        unsafe { crate::notification::send_notification(observer, selector, notification) };
        objc::arc::release(observer);
    }
    let blocks: Vec<(usize, HoldQueue)> = BLOCK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|o| matches(&o.name, &o.object))
        .map(|o| {
            (
                objc::block::copy(o.block as Id) as usize,
                HoldQueue::retain(o.queue),
            )
        })
        .collect();
    for (block, queue) in blocks {
        crate::notification::deliver(block, queue.id(), notification);
    }
    // SAFETY: the notification's object, which the CF observers compare by
    // identity as their table records it.
    let object = unsafe { crate::notification::object_of(notification) };
    crate::notification::post_to_callbacks(center(), &name, object.cast_const().cast(), user_info);
}

/// Post to every process in the prefix.
pub fn post(name: &str, object: Id, user_info: Id) {
    // SAFETY: null or a string, the only sender a distributed post may name.
    let object = (!object.is_null()).then(|| unsafe { text_of(object) });
    // SAFETY: null or a property list object.
    let info = (!user_info.is_null())
        .then(|| unsafe { corefoundation::propertylist::value_of(user_info as _) })
        .flatten();
    if !user_info.is_null() && info.is_none() {
        objc::fail!(
            "-[NSDistributedNotificationCenter postNotificationName:...]: the user info is not \
             a property list"
        );
    }
    let message = encode(name, object.as_deref(), info);
    if tracing() {
        eprintln!("rosemary: foundation: distributed post {name}");
    }
    if !darwin::distnote::post(&message) {
        // No prefix to post in: this process is the only listener there is.
        arrived(message);
    }
}

unsafe extern "C" fn default_center(_class: Id, _sel: Sel) -> Id {
    center()
}

unsafe extern "C" fn center_for_type(_class: Id, _sel: Sel, _kind: Id) -> Id {
    // `NSLocalNotificationCenterType` is the only type there is.
    center()
}

/// Null or the string's text.
fn text(object: Id) -> Option<String> {
    // SAFETY: null or a string.
    (!object.is_null()).then(|| unsafe { text_of(object) })
}

unsafe extern "C" fn add_observer_suspension(
    _receiver: Id,
    _sel: Sel,
    observer: Id,
    selector: Sel,
    name: Id,
    object: Id,
    _behavior: usize,
) {
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(Observer {
            observer: WeakObserver::new(observer),
            selector,
            name: text(name),
            object: text(object),
        });
    listen_now();
}

unsafe extern "C" fn add_observer(
    receiver: Id,
    sel: Sel,
    observer: Id,
    selector: Sel,
    name: Id,
    object: Id,
) {
    // SAFETY: the same arguments, with the default behaviour.
    unsafe { add_observer_suspension(receiver, sel, observer, selector, name, object, 0) };
}

unsafe extern "C" fn add_observer_for_name(
    _receiver: Id,
    _sel: Sel,
    name: Id,
    object: Id,
    queue: Id,
    handler: Id,
) -> Id {
    let block = objc::block::copy(handler) as usize;
    if block == 0 {
        return std::ptr::null_mut();
    }
    let token = objc::object::create_instance(crate::notification::token_class(), 0);
    BLOCK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push(BlockObserver {
            token,
            block,
            queue: objc::arc::retain(queue),
            name: text(name),
            object: text(object),
        });
    listen_now();
    token
}

fn drop_blocks(keep: impl Fn(&BlockObserver) -> bool) {
    let mut dropped = Vec::new();
    BLOCK_OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|o| {
            let kept = keep(o);
            if !kept {
                dropped.push((o.block, o.queue, o.token));
            }
            kept
        });
    for (block, queue, token) in dropped {
        objc::block::release(block as Id);
        objc::arc::release(queue);
        objc::arc::release(token);
    }
}

unsafe extern "C" fn remove_observer(_receiver: Id, _sel: Sel, observer: Id) {
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|o| o.observer.address() != observer);
    drop_blocks(|o| o.token != observer);
}

unsafe extern "C" fn remove_observer_name(
    _receiver: Id,
    _sel: Sel,
    observer: Id,
    name: Id,
    object: Id,
) {
    let (name, object) = (text(name), text(object));
    let other = |o_name: &Option<String>, o_object: &Option<String>| {
        (name.is_some() && *o_name != name) || (object.is_some() && *o_object != object)
    };
    OBSERVERS
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .retain(|o| o.observer.address() != observer || other(&o.name, &o.object));
    drop_blocks(|o| o.token != observer || other(&o.name, &o.object));
}

unsafe extern "C" fn post_notification(_receiver: Id, _sel: Sel, notification: Id) {
    if notification.is_null() {
        return;
    }
    // SAFETY: a notification of this crate's.
    let (name, object, info) = unsafe {
        (
            crate::notification::name_of(notification),
            crate::notification::object_of(notification),
            crate::notification::user_info_of(notification),
        )
    };
    post(&text(name).unwrap_or_default(), object, info);
}

unsafe extern "C" fn post_name(_receiver: Id, _sel: Sel, name: Id, object: Id) {
    post(
        &text(name).unwrap_or_default(),
        object,
        std::ptr::null_mut(),
    );
}

unsafe extern "C" fn post_name_user_info(
    _receiver: Id,
    _sel: Sel,
    name: Id,
    object: Id,
    user_info: Id,
) {
    post(&text(name).unwrap_or_default(), object, user_info);
}

/// The `deliverImmediately:` and `options:` forms. Both say what to do for a
/// suspended *receiver*, which is the receiver's business here: a suspended
/// process holds what arrives either way.
unsafe extern "C" fn post_name_user_info_flag(
    _receiver: Id,
    _sel: Sel,
    name: Id,
    object: Id,
    user_info: Id,
    _flag: usize,
) {
    post(&text(name).unwrap_or_default(), object, user_info);
}

unsafe extern "C" fn suspended(_receiver: Id, _sel: Sel) -> u8 {
    SUSPENSION
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .suspended as u8
}

unsafe extern "C" fn set_suspended(_receiver: Id, _sel: Sel, value: u8) {
    let schedule = {
        let mut state = SUSPENSION.lock().unwrap_or_else(|e| e.into_inner());
        state.suspended = value != 0;
        let schedule = !state.suspended && !state.held.is_empty() && !state.drain_scheduled;
        if schedule {
            state.drain_scheduled = true;
        }
        schedule
    };
    if schedule {
        // SAFETY: `drain_held_on_main` ignores its context.
        unsafe {
            darwin::dispatch::queue::async_f(
                darwin::dispatch::queue::main_queue(),
                0,
                drain_held_on_main as *const () as u64,
            )
        };
    }
}

pub(crate) fn install() {
    let class = class();
    class_methods!(class, {
        "defaultCenter" => default_center, c"@16@0:8";
        "notificationCenterForType:" => center_for_type, c"@24@0:8@16";
    });
    methods!(class, {
        "addObserver:selector:name:object:" => add_observer, c"v48@0:8@16:24@32@40";
        "addObserver:selector:name:object:suspensionBehavior:"
            => add_observer_suspension, c"v56@0:8@16:24@32@40Q48";
        "addObserverForName:object:queue:usingBlock:"
            => add_observer_for_name, c"@48@0:8@16@24@32@?40";
        "removeObserver:" => remove_observer, c"v24@0:8@16";
        "removeObserver:name:object:" => remove_observer_name, c"v40@0:8@16@24@32";
        "postNotification:" => post_notification, c"v24@0:8@16";
        "postNotificationName:object:" => post_name, c"v32@0:8@16@24";
        "postNotificationName:object:userInfo:" => post_name_user_info, c"v40@0:8@16@24@32";
        "postNotificationName:object:userInfo:deliverImmediately:"
            => post_name_user_info_flag, c"v44@0:8@16@24@32c40";
        "postNotificationName:object:userInfo:options:"
            => post_name_user_info_flag, c"v48@0:8@16@24@32Q40";
        "suspended" => suspended, c"c16@0:8";
        "setSuspended:" => set_suspended, c"v20@0:8c16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_message_carries_name_sender_and_user_info() {
        let info = Value::Dictionary(
            [("count".to_owned(), Value::Integer(3))]
                .into_iter()
                .collect(),
        );
        let message = encode("com.example.ping", Some("sender"), Some(info.clone()));
        let (name, object, user_info) = decode(&message).expect("a message");
        assert_eq!(name, "com.example.ping");
        assert_eq!(object.as_deref(), Some("sender"));
        assert_eq!(user_info, Some(info));
    }

    #[test]
    fn a_message_may_name_no_sender() {
        let (_, object, user_info) = decode(&encode("n", None, None)).expect("a message");
        assert_eq!(object, None);
        assert_eq!(user_info, None);
    }

    use std::ffi::c_void;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};

    // Tests share the global `SUSPENSION` state.
    static SUSPENSION_TEST_MUTEX: Mutex<()> = Mutex::new(());

    fn lock_suspension() -> std::sync::MutexGuard<'static, ()> {
        SUSPENSION_TEST_MUTEX
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    /// Stack block literal (`flags = 0`) so `objc::block::copy` moves it to
    /// the heap and async `Delivery::drop` never reads test-owned memory.
    #[repr(C)]
    struct StackBlock {
        isa: *const c_void,
        flags: i32,
        reserved: i32,
        invoke: *const c_void,
        descriptor: *const StackDescriptor,
    }

    #[repr(C)]
    struct StackDescriptor {
        reserved: usize,
        size: usize,
    }

    static STACK_DESCRIPTOR: StackDescriptor = StackDescriptor {
        reserved: 0,
        size: size_of::<StackBlock>(),
    };

    impl StackBlock {
        fn new(imp: *const c_void) -> Self {
            objc::bootstrap();
            let isa = objc::class::lookup(c"__NSStackBlock__")
                .map(|class| objc::class::ptr(class) as *const c_void)
                .expect("registered by `objc::block`");
            Self {
                isa,
                flags: 0,
                reserved: 0,
                invoke: imp,
                descriptor: &STACK_DESCRIPTOR,
            }
        }

        fn id(&self) -> Id {
            self as *const StackBlock as Id
        }
    }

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

    const QUEUE_POLL_ATTEMPTS: usize = 500;
    const QUEUE_POLL_INTERVAL_MS: u64 = 10;

    static DIST_REMOVE_REG: AtomicUsize = AtomicUsize::new(0);
    static DIST_QUEUED_RAN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn remove_the_queued(_block: Id, _notification: Id) {
        let registration = DIST_REMOVE_REG.load(Ordering::SeqCst) as Id;
        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(center(), objc::sel::get("removeObserver:"), registration);
        }
    }

    unsafe extern "C" fn count_queued(_block: Id, _notification: Id) {
        DIST_QUEUED_RAN.fetch_add(1, Ordering::SeqCst);
    }

    static DIST_SUSPENDED_RAN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn count_suspended(_block: Id, _notification: Id) {
        DIST_SUSPENDED_RAN.fetch_add(1, Ordering::SeqCst);
    }

    static DIST_DELIVERY_THREADS: Mutex<Vec<std::thread::ThreadId>> = Mutex::new(Vec::new());
    static DIST_REENTRANT_RAN: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn record_delivery_thread(_block: Id, _notification: Id) {
        DIST_DELIVERY_THREADS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(std::thread::current().id());
    }

    unsafe extern "C" fn resuspend_on_first(_block: Id, _notification: Id) {
        if DIST_REENTRANT_RAN.fetch_add(1, Ordering::SeqCst) == 0 {
            // SAFETY: the selector matches `setSuspended:`.
            unsafe { set_suspended(center(), objc::sel::get("setSuspended:"), 1) };
        }
    }

    fn register_block(name: &str, imp: *const c_void) -> Id {
        let block = StackBlock::new(imp);
        let name_id = crate::string::from_str(name);
        // SAFETY: `-addObserverForName:object:queue:usingBlock:` takes
        // `(id, SEL, id, id, id, block)`; a null queue delivers synchronously.
        let registration = unsafe {
            add_observer_for_name(
                center(),
                objc::sel::get("addObserverForName:object:queue:usingBlock:"),
                name_id,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                block.id(),
            )
        };
        objc::arc::release(name_id);
        assert!(!registration.is_null());
        registration
    }

    /// Suspension holds every arrival and resume delivers each one once.
    #[test]
    fn resume_delivers_every_held_message() {
        let _guard = lock_suspension();
        crate::bootstrap();
        let _pool = TestPool::new();
        const NAME: &str = "RosemaryDistributedSuspendResume";
        const COUNT: usize = 4;
        let block = StackBlock::new(count_suspended as *const c_void);
        let name = crate::string::from_str(NAME);
        // SAFETY: `-addObserverForName:object:queue:usingBlock:` takes
        // `(id, SEL, id, id, id, block)`; a null queue delivers synchronously.
        let registration = unsafe {
            add_observer_for_name(
                center(),
                objc::sel::get("addObserverForName:object:queue:usingBlock:"),
                name,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                block.id(),
            )
        };
        objc::arc::release(name);
        assert!(!registration.is_null());

        DIST_SUSPENDED_RAN.store(0, Ordering::SeqCst);
        let center = center();
        // SAFETY: the selectors match `setSuspended:` and `suspended`.
        unsafe {
            set_suspended(center, objc::sel::get("setSuspended:"), 1);
            assert_eq!(suspended(center, objc::sel::get("suspended")), 1);
        }
        for _ in 0..COUNT {
            deliver_or_hold(encode(NAME, None, None));
        }
        assert_eq!(
            DIST_SUSPENDED_RAN.load(Ordering::SeqCst),
            0,
            "a message was delivered while suspended"
        );
        assert_eq!(
            SUSPENSION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .held
                .len(),
            COUNT
        );

        // SAFETY: the selectors match `setSuspended:` and `suspended`.
        unsafe {
            set_suspended(center, objc::sel::get("setSuspended:"), 0);
            assert_eq!(suspended(center, objc::sel::get("suspended")), 0);
        }
        darwin::dispatch::queue::drain_main();
        assert_eq!(DIST_SUSPENDED_RAN.load(Ordering::SeqCst), COUNT);
        assert!(
            SUSPENSION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .held
                .is_empty()
        );

        // After resume an arrival is delivered directly, not held again.
        deliver_or_hold(encode(NAME, None, None));
        assert_eq!(DIST_SUSPENDED_RAN.load(Ordering::SeqCst), COUNT + 1);

        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(center, objc::sel::get("removeObserver:"), registration);
        }
    }

    /// Resuming from a worker thread only queues delivery; the main thread runs it.
    #[test]
    fn background_resume_delivers_held_messages_on_main_queue() {
        let _guard = lock_suspension();
        crate::bootstrap();
        let _pool = TestPool::new();
        const NAME: &str = "RosemaryDistributedBackgroundResume";
        const COUNT: usize = 3;
        let registration = register_block(NAME, record_delivery_thread as *const c_void);
        DIST_DELIVERY_THREADS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        let center = center();
        // SAFETY: the selector matches `setSuspended:`.
        unsafe { set_suspended(center, objc::sel::get("setSuspended:"), 1) };
        for _ in 0..COUNT {
            deliver_or_hold(encode(NAME, None, None));
        }

        let center_addr = center as usize;
        let worker = std::thread::spawn(move || {
            // SAFETY: the selector matches `setSuspended:`.
            unsafe { set_suspended(center_addr as Id, objc::sel::get("setSuspended:"), 0) };
        });
        let worker_id = worker.thread().id();
        worker.join().expect("resume thread");

        let threads = DIST_DELIVERY_THREADS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert!(threads.is_empty(), "a message ran on the worker thread");
        drop(threads);

        darwin::dispatch::queue::drain_main();

        let threads = DIST_DELIVERY_THREADS
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        assert_eq!(threads.len(), COUNT);
        assert!(threads.iter().all(|id| *id == std::thread::current().id()));
        assert!(!threads.contains(&worker_id));
        drop(threads);
        assert!(
            SUSPENSION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .held
                .is_empty()
        );

        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(center, objc::sel::get("removeObserver:"), registration);
        }
    }

    /// A callback that re-suspends stops the drain with later messages held.
    #[test]
    fn resuspending_during_resume_leaves_remaining_messages_held() {
        let _guard = lock_suspension();
        crate::bootstrap();
        let _pool = TestPool::new();
        const NAME: &str = "RosemaryDistributedReentrantSuspend";
        let registration = register_block(NAME, resuspend_on_first as *const c_void);
        DIST_REENTRANT_RAN.store(0, Ordering::SeqCst);

        let center = center();
        // SAFETY: the selectors match `setSuspended:`.
        unsafe {
            set_suspended(center, objc::sel::get("setSuspended:"), 1);
            deliver_or_hold(encode(NAME, None, None));
            deliver_or_hold(encode(NAME, None, None));
            set_suspended(center, objc::sel::get("setSuspended:"), 0);
        }
        darwin::dispatch::queue::drain_main();

        assert_eq!(DIST_REENTRANT_RAN.load(Ordering::SeqCst), 1);
        assert_eq!(
            SUSPENSION
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .held
                .len(),
            1
        );

        // SAFETY: the selector matches `setSuspended:`.
        unsafe { set_suspended(center, objc::sel::get("setSuspended:"), 0) };
        darwin::dispatch::queue::drain_main();

        assert_eq!(DIST_REENTRANT_RAN.load(Ordering::SeqCst), 2);
        let state = SUSPENSION.lock().unwrap_or_else(|e| e.into_inner());
        assert!(state.held.is_empty());
        assert!(!state.drain_scheduled);
        drop(state);

        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(center, objc::sel::get("removeObserver:"), registration);
        }
    }

    /// Removing a queued distributed observer mid-delivery releases its last
    /// external reference to its queue; `deliver` must keep the queue alive.
    #[test]
    fn a_queue_removed_by_an_earlier_observer_stays_alive_for_its_delivery() {
        crate::bootstrap();
        let _pool = TestPool::new();
        const NAME: &str = "RosemaryDistributedQueueRemovedMidDeliver";
        let class = objc::class::lookup(c"NSOperationQueue").expect("registered by `operation`");
        // SAFETY: `+new` is `id (Class, SEL)`.
        let queue =
            unsafe { objc::msg_send!(objc::class::ptr(class) as Id, objc::sel::get("new"); Id) };
        assert!(!queue.is_null());

        let block_a = StackBlock::new(remove_the_queued as *const c_void);
        let block_b = StackBlock::new(count_queued as *const c_void);
        let name = crate::string::from_str(NAME);
        // SAFETY: `-addObserverForName:object:queue:usingBlock:` takes
        // `(id, SEL, id, id, id, block)`.
        let (reg_a, reg_b) = unsafe {
            let sel = objc::sel::get("addObserverForName:object:queue:usingBlock:");
            let a = add_observer_for_name(
                center(),
                sel,
                name,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                block_a.id(),
            );
            let b = add_observer_for_name(
                center(),
                sel,
                name,
                std::ptr::null_mut(),
                queue,
                block_b.id(),
            );
            (a, b)
        };
        objc::arc::release(name);
        assert!(!reg_a.is_null() && !reg_b.is_null());

        DIST_REMOVE_REG.store(reg_b as usize, Ordering::SeqCst);
        DIST_QUEUED_RAN.store(0, Ordering::SeqCst);
        // The registration is now the queue's last external owner.
        objc::arc::release(queue);

        deliver(&encode(NAME, None, None));

        for _ in 0..QUEUE_POLL_ATTEMPTS {
            if DIST_QUEUED_RAN.load(Ordering::SeqCst) != 0 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(QUEUE_POLL_INTERVAL_MS));
        }
        assert_eq!(
            DIST_QUEUED_RAN.load(Ordering::SeqCst),
            1,
            "the queued distributed handler never ran"
        );

        // SAFETY: `-removeObserver:` is `void (id, SEL, id)`.
        unsafe {
            remove_observer(center(), objc::sel::get("removeObserver:"), reg_a);
        }
    }
}
