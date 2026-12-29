use std::collections::VecDeque;
use std::ffi::{CString, c_char, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};

use super::block;
use super::object::{self, Function, Header, Kind};

/// What a queue holds: either a block copied to the heap, or a function and its
/// context. Both are guest code by the time they arrive here.
enum Work {
    /// A block copied by [`block::copy`] because it outlives its caller's frame:
    /// invoked, then released.
    Owned(u64),
    /// A block the caller keeps alive for the whole call, as `dispatch_sync` does.
    /// Invoked and *not* released - the reference belongs to the caller, and
    /// releasing it here would be one release too many.
    Borrowed(u64),
    Function(Function, u64),
    /// A retained child drain, distinct from arbitrary guest functions.
    Targeted(u64),
}

impl Work {
    /// # Safety
    ///
    /// The block or function is callable from this thread - for guest code, its
    /// pointers have already been replaced by thunks.
    unsafe fn run(self) {
        // A pool worker is a thread this runtime started, so its thread pointer
        // is the host's and the block about to run is Darwin code: it reads
        // `pthread_self`, `errno` and its stack canary straight off the thread
        // pointer, and its allocator reads a thread identity the same way. Free
        // on a thread that is inside Darwin code already - the main queue's.
        let _darwin = crate::tls::DarwinThread::enter();
        match self {
            // SAFETY: the caller's guarantee. The release pairs with the copy that
            // put it on the queue.
            Work::Owned(b) => unsafe {
                block::invoke(b);
                block::release(b);
            },
            Work::Borrowed(b) => unsafe { block::invoke(b) },
            Work::Function(f, context) => unsafe { f(context as *mut c_void) },
            Work::Targeted(child) => run_scheduled(child),
        }
    }
}

/// One queued item, and whoever is waiting for it to finish.
struct Item {
    work: Work,
    barrier: bool,
    /// Set by `dispatch_sync`, which cannot return until the work has run.
    done: Option<Arc<Done>>,
}

impl Item {
    /// # Safety
    ///
    /// As [`Work::run`].
    unsafe fn run(self) {
        let done = self.done;
        unsafe { self.work.run() };
        if let Some(done) = done {
            done.signal();
        }
    }
}

/// A one-shot completion, for `dispatch_sync` across threads.
#[derive(Default)]
struct Done {
    started: AtomicBool,
    finished: AtomicBool,
}

impl Done {
    fn signal(&self) {
        // Completion and newly runnable queues share the wait predicate.
        let pool = pool();
        let _state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        self.finished.store(true, Ordering::Release);
        pool.progress.notify_all();
    }

    fn wait(&self, handle: u64) {
        let nested = CURRENT.with(|c| !c.borrow().is_empty());
        let pool = pool();
        let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
        while !self.finished.load(Ordering::Acquire) {
            if nested && !self.started.load(Ordering::Acquire) {
                let mut root = handle;
                while let next @ 1.. = target(root) {
                    root = next;
                }
                if let Some(index) = state.runnable.iter().position(|&q| q == root) {
                    if leads_to(root, self) {
                        let scheduled = state.runnable.remove(index).unwrap();
                        drop(state);
                        run_scheduled(scheduled);
                        state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
                        continue;
                    }
                    // A FIFO predecessor may need a lock the waiter owns. At
                    // saturation give it an independent thread, not this one.
                    if state.idle == 0 && state.threads >= max_threads() {
                        let scheduled = state.runnable.remove(index).unwrap();
                        let spawn = std::thread::Builder::new()
                            .name("dispatch-overcommit".into())
                            .spawn(move || {
                                #[cfg(test)]
                                TEST_POOL.set(Some(pool));
                                run_scheduled(scheduled);
                            });
                        if spawn.is_err() {
                            state.runnable.insert(index, scheduled);
                            pool.wake.notify_one();
                        }
                    }
                }
            }
            state = pool.progress.wait(state).unwrap_or_else(|e| e.into_inner());
        }
    }
}

/// `#[repr(C)]` is load-bearing, not decoration: [`super::object`] recovers this
/// object by casting a `*mut Header`, which is only the same address as the whole
/// object if `header` is guaranteed to come first. A plain Rust struct may reorder
/// its fields, and one that did would read another field's bytes as the refcount.
#[repr(C)]
pub struct Queue {
    header: Header,
    label: CString,
    concurrent: bool,
    main: bool,
    target: AtomicU64,
    /// The quality-of-service class from the queue's attribute, which this
    /// implementation records but does not schedule on separately.
    #[allow(dead_code)]
    qos: i64,
    relative_priority: i32,
    /// `dispatch_queue_set_specific` entries: key, context, destructor.
    specifics: Mutex<Vec<(u64, u64, u64)>>,
    state: Mutex<State>,
}

/// `dispatch_queue_attr_t`: what a queue is created with.
///
/// A real dispatch object, so a caller that retains or releases one is not
/// reading a bare allocation as this module's header. Every attribute is
/// process-wide and immortal, like the global queues.
#[repr(C)]
pub struct Attr {
    header: Header,
    concurrent: bool,
    qos: i64,
    relative_priority: i32,
}

/// An immortal attribute object.
fn new_attr(concurrent: bool, qos: i64, relative_priority: i32) -> u64 {
    let attr = Box::new(Attr {
        header: Header::new(Kind::QueueAttr),
        concurrent,
        qos,
        relative_priority,
    });
    let handle = Box::into_raw(attr) as u64;
    // SAFETY: just allocated by this module.
    unsafe { object::make_global(handle) };
    handle
}

/// What an attribute asks of the queue it creates.
///
/// A null attribute is `DISPATCH_QUEUE_SERIAL` with the default QoS. Only
/// objects this module allocated count; anything else is treated as serial
/// rather than dereferenced.
fn attr_props(attr: u64) -> (bool, i64, i32) {
    if attr == 0 {
        return (false, 0, 0);
    }
    // SAFETY: the caller passes an attribute object it holds.
    let Some(header) = (unsafe { object::typed(attr, Kind::QueueAttr) }) else {
        return (false, 0, 0);
    };
    // SAFETY: a `Header` of kind `QueueAttr` is the first field of an `Attr`.
    let attr = unsafe { &*(header as *const Header as *const Attr) };
    (attr.concurrent, attr.qos, attr.relative_priority)
}

/// `dispatch_queue_attr_t dispatch_queue_attr_make_with_qos_class(
/// dispatch_queue_attr_t attr, dispatch_qos_class_t qos_class, int relative_priority)`.
///
/// QoS metadata is preserved for queries; it does not change pool scheduling.
pub unsafe extern "C" fn attr_make_with_qos_class(
    attr: u64,
    qos_class: i32,
    relative_priority: i32,
) -> u64 {
    use crate::pthread::{
        QOS_CLASS_BACKGROUND, QOS_CLASS_DEFAULT, QOS_CLASS_UNSPECIFIED, QOS_CLASS_USER_INITIATED,
        QOS_CLASS_USER_INTERACTIVE, QOS_CLASS_UTILITY,
    };
    let (concurrent, _, _) = attr_props(attr);
    const MIN_RELATIVE_PRIORITY: i32 = -15;
    if !(MIN_RELATIVE_PRIORITY..=0).contains(&relative_priority) {
        return 0;
    }
    let qos = match qos_class as u32 {
        QOS_CLASS_BACKGROUND
        | QOS_CLASS_UTILITY
        | QOS_CLASS_DEFAULT
        | QOS_CLASS_USER_INITIATED
        | QOS_CLASS_USER_INTERACTIVE => qos_class as i64,
        QOS_CLASS_UNSPECIFIED if relative_priority == 0 => i64::from(QOS_CLASS_UNSPECIFIED),
        _ => return 0,
    };
    static CACHE: Mutex<Vec<((bool, i64, i32), u64)>> = Mutex::new(Vec::new());
    let mut cache = CACHE.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, handle)) = cache
        .iter()
        .find(|&&((c, q, p), _)| c == concurrent && q == qos && p == relative_priority)
    {
        return *handle;
    }
    let handle = new_attr(concurrent, qos, relative_priority);
    cache.push(((concurrent, qos, relative_priority), handle));
    handle
}

/// `dispatch_qos_class_t dispatch_queue_get_qos_class(dispatch_queue_t, int *)`.
pub unsafe extern "C" fn queue_get_qos_class(handle: u64, relative_priority: *mut i32) -> i32 {
    // SAFETY: the guest holds a reference for the duration of the call.
    let q = unsafe { queue(handle) };
    if !relative_priority.is_null() {
        // SAFETY: the optional output points to a writable int.
        unsafe { relative_priority.write(q.map_or(0, |q| q.relative_priority)) };
    }
    match q {
        Some(q) if q.qos != 0 => q.qos as i32,
        _ => crate::pthread::QOS_CLASS_UNSPECIFIED as i32,
    }
}

struct State {
    pending: VecDeque<Item>,
    /// A serial drain or a barrier owns the queue exclusively.
    exclusive: bool,
    /// A barrier waits for all earlier concurrent work to finish.
    active: usize,
    /// One worker has been requested for the head item.
    enqueued: bool,
    /// `dispatch_suspend`s not yet balanced by a resume. Work stays queued.
    suspended: u32,
}

/// The queue a handle names, if it names a live one.
///
/// # Safety
///
/// `handle` is null or an object this module allocated.
unsafe fn queue<'a>(handle: u64) -> Option<&'a Queue> {
    // SAFETY: the caller's guarantee, and the kind check makes the cast sound.
    unsafe { object::typed(handle, Kind::Queue) }.map(|h| {
        // SAFETY: a `Header` of kind `Queue` is the first field of a `Queue`.
        unsafe { &*(h as *const Header as *const Queue) }
    })
}

fn new(label: &str, concurrent: bool, main: bool) -> u64 {
    new_with_qos(label, concurrent, main, 0, 0)
}

fn new_with_qos(
    label: &str,
    concurrent: bool,
    main: bool,
    qos: i64,
    relative_priority: i32,
) -> u64 {
    let queue = Box::new(Queue {
        header: Header::new(Kind::Queue),
        label: CString::new(label).unwrap_or_default(),
        concurrent,
        main,
        target: AtomicU64::new(0),
        qos,
        relative_priority,
        specifics: Mutex::new(Vec::new()),
        state: Mutex::new(State {
            pending: VecDeque::new(),
            exclusive: false,
            active: 0,
            enqueued: false,
            suspended: 0,
        }),
    });
    Box::into_raw(queue) as u64
}

/// A queue the process owns, which no release can free.
fn global(label: &str, concurrent: bool, main: bool) -> u64 {
    let handle = new(label, concurrent, main);
    // SAFETY: just allocated by this module.
    unsafe { object::make_global(handle) };
    handle
}

/// A serial queue, for this module's own tests and callers.
pub fn create_serial(label: &str) -> u64 {
    new(label, false, false)
}

/// Whether the caller is the process's first thread, the one the main queue
/// belongs to.
///
/// Not whichever thread bound `_dispatch_main_q`: the Java launcher loads the
/// VM and its libraries from a second thread, then sends `JavaMain` back to the
/// first one with a synchronous main-queue perform.
fn on_main_thread() -> bool {
    // SAFETY: no arguments; answers about the calling thread.
    unsafe { crate::pthread::main_np() != 0 }
}

/// `_dispatch_main_q`, which a guest takes the address of.
///
/// `dispatch_get_main_queue()` is an inline function in Darwin's SDK, so a guest
/// never calls anything to get this - it references the object directly, and the
/// symbol has to resolve to a real one.
pub fn main_queue() -> u64 {
    static MAIN: OnceLock<u64> = OnceLock::new();
    *MAIN.get_or_init(|| global("com.apple.main-thread", false, true))
}

/// What wakes the main thread's run loop when work lands on the main queue.
static MAIN_WAKE: AtomicUsize = AtomicUsize::new(0);

/// Install the waker for the main queue.
///
/// On a Mac the main queue is a port the main run loop listens on, so work sent
/// to it from another thread ends the loop's wait at once. Without a waker it
/// waits for whatever else ends the wait - a frame posted by a worker sat out the
/// rest of the run loop's slice.
pub fn set_main_wake_hook(hook: fn()) {
    MAIN_WAKE.store(hook as usize, Ordering::Release);
    // Anything queued before the hook existed is still owed a turn.
    hook();
}

fn wake_main() {
    let hook = MAIN_WAKE.load(Ordering::Acquire);
    if hook != 0 {
        // SAFETY: only `set_main_wake_hook` stores here, and it stores a `fn()`.
        let hook: fn() = unsafe { std::mem::transmute(hook) };
        hook();
    }
}

/// Run everything the main queue is holding; true if anything ran.
///
/// Called from whatever turns the main thread's run loop. Only the work already
/// queued on entry runs: a block that submits to the main queue would otherwise be
/// able to hold the run loop here forever, and starving the run loop starves drawing
/// and input along with it. A run loop turned from inside a main-queue block does
/// not drain it again, since the queue is serial.
pub fn drain_main() -> bool {
    let handle = main_queue();
    // SAFETY: the main queue is this module's own and lives for the process.
    let Some(main) = (unsafe { queue(handle) }) else {
        return false;
    };
    if inside(handle) {
        return false;
    }
    let mut budget = {
        let state = main.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.suspended > 0 {
            0
        } else {
            state.pending.len()
        }
    };
    let mut ran = false;
    while budget > 0 {
        let Some(item) = main
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .pending
            .pop_front()
        else {
            break;
        };
        budget -= 1;
        ran = true;
        // SAFETY: guest work whose pointers are thunks. Run with no lock held: it is
        // guest code, and it may submit to this very queue.
        run_tracked(handle, || unsafe { item.run() });
    }
    ran
}

thread_local! {
    /// The queues whose work this thread is currently running, innermost last.
    ///
    /// A stack rather than one value because a block may `dispatch_sync` to another
    /// queue, and the block that runs there is inside both.
    static CURRENT: std::cell::RefCell<Vec<u64>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// Run `f` with `handle` noted as the queue this thread is inside.
fn run_tracked<R>(handle: u64, f: impl FnOnce() -> R) -> R {
    struct Pop;
    impl Drop for Pop {
        fn drop(&mut self) {
            CURRENT.with(|c| {
                c.borrow_mut().pop();
            });
        }
    }
    CURRENT.with(|c| c.borrow_mut().push(handle));
    // Popped by the guard even if the work unwinds, so a queue is never left
    // falsely marked as this thread's.
    let _pop = Pop;
    f()
}

fn inside(handle: u64) -> bool {
    CURRENT.with(|c| c.borrow().contains(&handle))
}

fn current_label() -> *const c_char {
    let handle = CURRENT.with(|c| c.borrow().last().copied());
    // SAFETY: a handle this module put there, still live while this thread runs it.
    match handle.and_then(|h| unsafe { queue(h) }) {
        Some(q) => q.label.as_ptr(),
        None => c"".as_ptr(),
    }
}

struct Pool {
    state: Mutex<PoolState>,
    wake: Condvar,
    progress: Condvar,
}

struct PoolState {
    /// Queues with work ready to start.
    runnable: VecDeque<u64>,
    idle: usize,
    threads: usize,
}

/// The ceiling on worker threads.
///
/// Generous because these threads are mostly *blocked*, not running: a block that
/// waits on a semaphore holds a worker while using no CPU, and a pool sized to the
/// core count would be entirely consumed by a handful of those.
fn max_threads() -> usize {
    // SAFETY: `sysconf` takes a name and returns a long.
    let cpus = unsafe { libc::sysconf(libc::_SC_NPROCESSORS_ONLN) };
    (cpus.max(1) as usize * 4).clamp(8, 128)
}

fn pool() -> &'static Pool {
    static POOL: OnceLock<Pool> = OnceLock::new();
    #[cfg(test)]
    if let Some(pool) = TEST_POOL.get() {
        return pool;
    }
    POOL.get_or_init(|| Pool::new(0))
}

impl Pool {
    fn new(threads: usize) -> Self {
        Self {
            state: Mutex::new(PoolState {
                runnable: VecDeque::new(),
                idle: 0,
                threads,
            }),
            wake: Condvar::new(),
            progress: Condvar::new(),
        }
    }
}

#[cfg(test)]
thread_local! {
    // Saturation tests must not block workers shared with other tests.
    static TEST_POOL: std::cell::Cell<Option<&'static Pool>> = const { std::cell::Cell::new(None) };
}

/// Hand `handle` to the pool, keeping it alive until a worker has drained it.
fn schedule(handle: u64) {
    object::retain(handle);
    let target = target(handle);
    if target != 0 {
        enqueue(target, Work::Targeted(handle));
        return;
    }
    let pool = pool();
    let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
    state.runnable.push_back(handle);
    pool.progress.notify_all();
    // A new thread only when every existing one is busy: an idle worker is about to
    // take this, and spawning alongside it would grow the pool without bound.
    if state.idle == 0 && state.threads < max_threads() {
        state.threads += 1;
        drop(state);
        if std::thread::Builder::new()
            .name("dispatch".into())
            .stack_size(512 * 1024)
            .spawn(worker)
            .is_err()
        {
            // The thread did not start, so the count must not claim it did - and
            // whoever is already running has to be told there is work.
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            state.threads -= 1;
            drop(state);
            pool.wake.notify_all();
        }
        return;
    }
    drop(state);
    pool.wake.notify_one();
}

/// How long an idle worker waits before retiring.
const IDLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

fn worker() {
    let pool = pool();
    loop {
        let handle = {
            let mut state = pool.state.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if let Some(handle) = state.runnable.pop_front() {
                    break handle;
                }
                state.idle += 1;
                let (next, timeout) = pool
                    .wake
                    .wait_timeout(state, IDLE_TIMEOUT)
                    .unwrap_or_else(|e| e.into_inner());
                state = next;
                state.idle -= 1;
                if timeout.timed_out() && state.runnable.is_empty() {
                    state.threads -= 1;
                    return;
                }
            }
        };
        run_scheduled(handle);
    }
}

fn run_scheduled(handle: u64) {
    run_one(handle);
    // SAFETY: the reference `schedule` took for the pool.
    unsafe { object::release(handle) };
}

/// Whether the queue needs handing to the pool now that `state` has work, decided under
/// the queue's lock so that a submit and the end of a drain cannot both miss it.
fn claim_schedule(state: &mut State) -> bool {
    let Some(next) = state.pending.front() else {
        return false;
    };
    if state.exclusive || state.enqueued || state.suspended > 0 {
        return false;
    }
    if next.barrier && state.active > 0 {
        return false;
    }
    state.enqueued = true;
    true
}

/// How long a worker keeps draining one serial queue before it lets the other
/// runnable queues have a turn. Our own figure, not libdispatch's.
const SERIAL_DRAIN_SLICE: std::time::Duration = std::time::Duration::from_millis(10);

/// Run work from `handle`: one item of a concurrent queue, or a serial queue's
/// items in order until it is empty, suspended or out of its slice.
fn run_one(handle: u64) {
    // SAFETY: the pool holds a reference, so the queue is live.
    let Some(q) = (unsafe { queue(handle) }) else {
        return;
    };
    let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
    state.enqueued = false;
    if state.suspended > 0 {
        return;
    }
    if q.concurrent {
        let item = state.pending.pop_front().expect("scheduled queue has work");
        if let Some(done) = &item.done {
            // Do not help later work once another worker has our sync item.
            done.started.store(true, Ordering::Release);
        }
        state.active += 1;
        state.exclusive = item.barrier;
        // Hand off the next eligible item before running this one: either may
        // wait on the other. A barrier keeps the handoff until completion.
        let more = claim_schedule(&mut state);
        drop(state);
        if more {
            schedule(handle);
        }
        run_item(handle, item);
        let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
        state.active -= 1;
        state.exclusive = false;
        let more = claim_schedule(&mut state);
        drop(state);
        if more {
            schedule(handle);
        }
        return;
    }
    // A helper must return to its waiter before running any later work.
    let nested = CURRENT.with(|c| !c.borrow().is_empty());
    let deadline = std::time::Instant::now() + SERIAL_DRAIN_SLICE;
    state.exclusive = true;
    loop {
        let Some(item) = state.pending.pop_front() else {
            state.exclusive = false;
            return;
        };
        if let Some(done) = &item.done {
            done.started.store(true, Ordering::Release);
        }
        drop(state);
        run_item(handle, item);
        state = q.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.suspended > 0 || state.pending.is_empty() {
            state.exclusive = false;
            return;
        }
        if nested || std::time::Instant::now() >= deadline {
            state.exclusive = false;
            state.enqueued = true;
            drop(state);
            schedule(handle);
            return;
        }
    }
}

/// Run one item taken off `handle`, with no queue lock held: the work is guest
/// code and may submit to this queue or block on another.
fn run_item(handle: u64, item: Item) {
    // A worker thread has no pool of its own, and Apple drains one around each
    // work item; without it whatever the work autoreleases leaks.
    let pool = objc::arc::pool_push();
    // SAFETY: guest work whose pointers are thunks.
    run_tracked(handle, || unsafe { item.run() });
    objc::arc::pool_pop(pool);
}

/// Put `item` on `handle`.
fn submit(handle: u64, mut item: Item) {
    // SAFETY: the caller holds a reference for the duration of the call.
    let Some(q) = (unsafe { queue(handle) }) else {
        return;
    };
    // Only private concurrent queues provide barrier ordering.
    item.barrier &= q.concurrent && !q.header.is_global();
    let needs_schedule = {
        let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
        state.pending.push_back(item);
        !q.main && claim_schedule(&mut state)
    };
    // The main queue is drained by the main thread alone; handing it to the pool
    // would run its work on the wrong thread, which is the one thing it promises.
    if q.main {
        wake_main();
    } else if needs_schedule {
        schedule(handle);
    }
}

/// Submit work from outside, as the entry points below do.
fn enqueue(handle: u64, work: Work) {
    submit(
        handle,
        Item {
            work,
            barrier: false,
            done: None,
        },
    );
}

/// `dispatch_queue_t dispatch_queue_create(const char *label, dispatch_queue_attr_t)`.
///
/// A null attribute is `DISPATCH_QUEUE_SERIAL`; the other attributes a guest can
/// name are the concurrent and QoS ones this module publishes.
pub unsafe extern "C" fn queue_create(label: *const c_char, attr: u64) -> u64 {
    // SAFETY: a null or NUL-terminated C string from the guest.
    let label = unsafe { label_of(label) };
    let (concurrent, qos, priority) = attr_props(attr);
    new_with_qos(&label, concurrent, false, qos, priority)
}

/// `void dispatch_activate(dispatch_object_t)`. Only sources start inactive:
/// no attribute here makes a queue that does.
pub unsafe extern "C" fn activate(handle: u64) {
    super::source::activate(handle);
}

/// `void dispatch_suspend(dispatch_object_t)`.
pub unsafe extern "C" fn suspend(handle: u64) {
    if super::source::suspend(handle) {
        return;
    }
    // SAFETY: the guest holds a reference for the duration of the call.
    if let Some(q) = unsafe { queue(handle) } {
        q.state.lock().unwrap_or_else(|e| e.into_inner()).suspended += 1;
    }
}

/// `void dispatch_resume(dispatch_object_t)`.
pub unsafe extern "C" fn resume(handle: u64) {
    if super::source::resume(handle) {
        return;
    }
    // SAFETY: the guest holds a reference for the duration of the call.
    let Some(q) = (unsafe { queue(handle) }) else {
        return;
    };
    let runnable = {
        let mut state = q.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.suspended == 0 {
            return;
        }
        state.suspended -= 1;
        if q.main {
            state.suspended == 0 && !state.pending.is_empty()
        } else {
            claim_schedule(&mut state)
        }
    };
    if runnable {
        if q.main {
            wake_main();
        } else {
            schedule(handle);
        }
    }
}

/// `dispatch_queue_t dispatch_queue_create_with_target(const char *,
/// dispatch_queue_attr_t, dispatch_queue_t target)`.
///
pub unsafe extern "C" fn queue_create_with_target(
    label: *const c_char,
    attr: u64,
    target: u64,
) -> u64 {
    let handle = unsafe { queue_create(label, attr) };
    if target != 0 && unsafe { queue(target) }.is_none() {
        return handle;
    }
    object::retain(target);
    if let Some(q) = unsafe { queue(handle) } {
        let old = q.target.swap(target, Ordering::AcqRel);
        if old != 0 {
            unsafe { object::release(old) };
        }
    }
    handle
}

/// `void dispatch_set_target_queue(dispatch_object_t object, dispatch_queue_t queue)`.
///
/// A null target resets the object to the default global queue, as Darwin
/// documents. Anything but a queue target is ignored rather than stored.
pub unsafe extern "C" fn set_target_queue(handle: u64, target: u64) {
    if super::source::is_source(handle) {
        if target != 0 && (target == handle || (unsafe { queue(target) }).is_none()) {
            return;
        }
        super::source::set_target_queue(handle, target);
        return;
    }
    // SAFETY: the guest holds a reference for the duration of the call.
    let Some(q) = (unsafe { queue(handle) }) else {
        return;
    };
    if target != 0 && (target == handle || (unsafe { queue(target) }).is_none()) {
        return;
    }
    // Keep the target chain live and acyclic while a sync waiter walks it.
    let old = {
        let _state = pool().state.lock().unwrap_or_else(|e| e.into_inner());
        let mut ancestor = target;
        while ancestor != 0 {
            if ancestor == handle {
                return;
            }
            ancestor = self::target(ancestor);
        }
        object::retain(target);
        q.target.swap(target, Ordering::AcqRel)
    };
    if old != 0 {
        // SAFETY: the reference this queue held; swapped out above.
        unsafe { object::release(old) };
    }
}

impl Drop for Queue {
    fn drop(&mut self) {
        let specifics = std::mem::take(self.specifics.get_mut().unwrap_or_else(|e| e.into_inner()));
        for (_, context, destructor) in specifics {
            destroy_specific(context, destructor);
        }
        let target = self.target.load(Ordering::Acquire);
        if target != 0 {
            unsafe {
                object::release(target);
            }
        }
    }
}

pub(crate) fn target(handle: u64) -> u64 {
    unsafe { queue(handle) }.map_or(0, |q| q.target.load(Ordering::Acquire))
}

// With the root still on the runnable list, its unique drain owns every
// targeted head below it. Submissions can only append behind these heads.
fn leads_to(mut root: u64, waiting: &Done) -> bool {
    loop {
        // SAFETY: the pool or a targeted item retains this queue.
        let q = unsafe { queue(root) }.expect("a scheduled queue");
        let state = q.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(head) = state.pending.front() else {
            return false;
        };
        match &head.work {
            Work::Targeted(child) => root = *child,
            _ => {
                return head
                    .done
                    .as_deref()
                    .is_some_and(|d| std::ptr::eq(d, waiting));
            }
        }
    }
}

/// # Safety
///
/// `label` is null or a NUL-terminated C string.
unsafe fn label_of(label: *const c_char) -> String {
    if label.is_null() {
        return String::new();
    }
    unsafe { std::ffi::CStr::from_ptr(label) }
        .to_string_lossy()
        .into_owned()
}

/// `const char *dispatch_queue_get_label(dispatch_queue_t)`.
///
/// A null queue is `DISPATCH_CURRENT_QUEUE_LABEL`, which asks about the queue the
/// caller is running on.
pub unsafe extern "C" fn queue_get_label(handle: u64) -> *const c_char {
    if handle == 0 {
        return current_label();
    }
    // SAFETY: the guest holds a reference for the duration of the call.
    match unsafe { queue(handle) } {
        Some(q) => q.label.as_ptr(),
        None => c"".as_ptr(),
    }
}

/// The global concurrent queues, one per quality of service.
///
/// Never released: they are the process's, and a guest that releases one - which
/// Darwin ignores - must not be able to free it.
fn global_queue(qos: i64) -> u64 {
    static GLOBALS: OnceLock<[u64; 5]> = OnceLock::new();
    let globals = GLOBALS.get_or_init(|| {
        use crate::pthread::{
            QOS_CLASS_BACKGROUND, QOS_CLASS_DEFAULT, QOS_CLASS_USER_INITIATED,
            QOS_CLASS_USER_INTERACTIVE, QOS_CLASS_UTILITY,
        };
        [
            ("com.apple.root.background-qos", QOS_CLASS_BACKGROUND),
            ("com.apple.root.utility-qos", QOS_CLASS_UTILITY),
            ("com.apple.root.default-qos", QOS_CLASS_DEFAULT),
            (
                "com.apple.root.user-initiated-qos",
                QOS_CLASS_USER_INITIATED,
            ),
            (
                "com.apple.root.user-interactive-qos",
                QOS_CLASS_USER_INTERACTIVE,
            ),
        ]
        .map(|(label, qos)| {
            let handle = new_with_qos(label, true, false, i64::from(qos), 0);
            // SAFETY: just allocated; global queues are process-owned.
            unsafe { object::make_global(handle) };
            handle
        })
    });
    // A guest passes either a `qos_class_t` or one of the older
    // `DISPATCH_QUEUE_PRIORITY_*`, which are small signed numbers. The two spaces do
    // not collide, so one match answers both.
    use crate::pthread::{
        QOS_CLASS_BACKGROUND, QOS_CLASS_USER_INITIATED, QOS_CLASS_USER_INTERACTIVE,
        QOS_CLASS_UTILITY,
    };
    const PRIORITY_BACKGROUND: i64 = i16::MIN as i64;
    let index = match qos {
        n if n == QOS_CLASS_BACKGROUND as i64 => 0,
        n if n == QOS_CLASS_UTILITY as i64 => 1,
        n if n == QOS_CLASS_USER_INITIATED as i64 => 3,
        n if n == QOS_CLASS_USER_INTERACTIVE as i64 => 4,
        PRIORITY_BACKGROUND => 0,
        -2 => 1,
        2 => 3,
        0 | 0x15 => 2,
        _ => return 0,
    };
    globals[index]
}

/// `dispatch_queue_t dispatch_get_global_queue(long identifier, unsigned long flags)`.
pub unsafe extern "C" fn get_global_queue(identifier: i64, flags: u64) -> u64 {
    if flags != 0 {
        return 0;
    }
    global_queue(identifier)
}

/// `_dispatch_queue_attr_concurrent`, which `DISPATCH_QUEUE_CONCURRENT` names.
pub fn concurrent_attr() -> u64 {
    static ATTR: OnceLock<u64> = OnceLock::new();
    *ATTR.get_or_init(|| new_attr(true, 0, 0))
}

/// `void dispatch_async(dispatch_queue_t, dispatch_block_t)`.
///
/// The block outlives this call, so it is copied. A copy that fails is dropped
/// rather than queued: queueing the original would run a block whose captures live
/// in the caller's frame, long after that frame is gone.
pub unsafe extern "C" fn async_(handle: u64, block: u64) {
    let Some(copied) = block::copy(block) else {
        return;
    };
    enqueue(handle, Work::Owned(copied));
}

/// `void dispatch_barrier_async(dispatch_queue_t, dispatch_block_t)`.
pub unsafe extern "C" fn barrier_async(handle: u64, block: u64) {
    if let Some(copied) = block::copy(block) {
        submit(
            handle,
            Item {
                work: Work::Owned(copied),
                barrier: true,
                done: None,
            },
        );
    }
}

/// The queue this thread is currently running work for, or the queue the thread
/// belongs to when it is not draining one.
fn current_queue_handle() -> u64 {
    if let Some(handle) = CURRENT.with(|c| c.borrow().last().copied()) {
        return handle;
    }
    if on_main_thread() {
        main_queue()
    } else {
        // SAFETY: no flags, a valid identifier.
        unsafe { get_global_queue(0, 0) }
    }
}

/// `dispatch_queue_t dispatch_get_current_queue(void)`.
pub unsafe extern "C" fn get_current_queue() -> u64 {
    current_queue_handle()
}

/// `void dispatch_assert_queue(dispatch_queue_t queue)`.
///
/// A debug assertion: traps when the caller is not running on `queue`, as
/// libdispatch does.
pub unsafe extern "C" fn assert_queue(handle: u64) {
    if handle != 0 && current_queue_handle() != handle {
        eprintln!("BUG IN CLIENT OF LIBDISPATCH: dispatch_assert_queue: not on the given queue");
        std::process::abort();
    }
}

/// `void dispatch_assert_queue_not(dispatch_queue_t queue)`.
pub unsafe extern "C" fn assert_queue_not(handle: u64) {
    if handle != 0 && current_queue_handle() == handle {
        eprintln!("BUG IN CLIENT OF LIBDISPATCH: dispatch_assert_queue_not: on the given queue");
        std::process::abort();
    }
}

/// `void dispatch_queue_set_specific(dispatch_queue_t queue, const void *key,
/// void *context, dispatch_function_t destructor)`.
pub unsafe extern "C" fn set_specific(handle: u64, key: u64, context: u64, destructor: u64) {
    // SAFETY: the guest holds a reference for the duration of the call.
    let Some(q) = (unsafe { queue(handle) }) else {
        return;
    };
    if key == 0 {
        return;
    }
    let old = {
        let mut specs = q.specifics.lock().unwrap_or_else(|e| e.into_inner());
        let old = specs.iter().position(|(k, _, _)| *k == key).map(|index| {
            let (_, context, destructor) = specs.remove(index);
            (context, destructor)
        });
        // A null context removes the key, allowing target-queue lookup again.
        if context != 0 {
            specs.push((key, context, destructor));
        }
        old
    };
    if let Some((old_context, old_destructor)) = old {
        destroy_specific(old_context, old_destructor);
    }
}

fn destroy_specific(context: u64, destructor: u64) {
    if destructor != 0 {
        // SAFETY: the registered destructor owns this non-null context.
        unsafe { async_f(get_global_queue(0, 0), context, destructor) };
    }
}

/// `void *dispatch_get_specific(const void *key)`.
pub unsafe extern "C" fn get_specific(key: u64) -> u64 {
    if key == 0 {
        return 0;
    }
    let current = CURRENT.with(|c| c.borrow().last().copied());
    let mut handle = match current {
        Some(handle) => handle,
        None if on_main_thread() => main_queue(),
        None => 0,
    };
    while handle != 0 {
        // SAFETY: the queue is live for as long as it is a target.
        let Some(q) = (unsafe { queue(handle) }) else {
            break;
        };
        {
            let specs = q.specifics.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((_, context, _)) = specs.iter().find(|(k, _, _)| *k == key) {
                return *context;
            }
        }
        handle = q.target.load(Ordering::Acquire);
    }
    0
}

/// `void dispatch_barrier_async_f(dispatch_queue_t, void *, dispatch_function_t)`.
pub unsafe extern "C" fn barrier_async_f(handle: u64, context: u64, function: u64) {
    if function == 0 {
        return;
    }
    // SAFETY: a `dispatch_function_t`, called later with `context`.
    let f = unsafe { std::mem::transmute::<u64, Function>(function) };
    submit(
        handle,
        Item {
            work: Work::Function(f, context),
            barrier: true,
            done: None,
        },
    );
}

/// Transfer an already copied block to the queue.
pub(crate) fn async_owned(handle: u64, block: u64) {
    enqueue(handle, Work::Owned(block));
}

/// `void dispatch_async_f(dispatch_queue_t, void *context, dispatch_function_t)`.
pub unsafe extern "C" fn async_f(handle: u64, context: u64, function: u64) {
    if function == 0 {
        return;
    }
    // SAFETY: a `dispatch_function_t`, called later with `context`.
    let f = unsafe { std::mem::transmute::<u64, Function>(function) };
    enqueue(handle, Work::Function(f, context));
}

/// Run `work` on `handle` and do not return until it has.
///
/// Three cases, and the first two are why this is not simply a submit-and-wait:
/// running on the queue already, or being the main thread and asked for the main
/// queue, would both wait for a drain that this thread is the one responsible for.
/// Darwin deadlocks on the first; running the work inline is what the caller wanted
/// and cannot be told apart from having waited.
fn sync_work(handle: u64, work: Work, barrier: bool) {
    // SAFETY: the guest holds a reference for the duration of the call.
    let Some(q) = (unsafe { queue(handle) }) else {
        return;
    };
    if inside(handle) || (q.main && on_main_thread()) {
        if barrier && q.concurrent && !q.header.is_global() {
            eprintln!("dispatch_barrier_sync called from its own concurrent queue");
            std::process::abort();
        }
        // SAFETY: guest work whose pointers are thunks.
        return run_tracked(handle, || unsafe { work.run() });
    }
    let done = Arc::new(Done::default());
    submit(
        handle,
        Item {
            work,
            barrier,
            done: Some(Arc::clone(&done)),
        },
    );
    done.wait(handle);
}

/// `void dispatch_sync(dispatch_queue_t, dispatch_block_t)`.
///
/// No copy: the block cannot outlive a call that does not return until it has run.
pub unsafe extern "C" fn sync(handle: u64, block: u64) {
    if block == 0 {
        return;
    }
    sync_work(handle, Work::Borrowed(block), false);
}

/// `void dispatch_barrier_sync(dispatch_queue_t, dispatch_block_t)`.
pub unsafe extern "C" fn barrier_sync(handle: u64, block: u64) {
    if block != 0 {
        sync_work(handle, Work::Borrowed(block), true);
    }
}

/// `void dispatch_barrier_sync_f(dispatch_queue_t, void *, dispatch_function_t)`.
pub unsafe extern "C" fn barrier_sync_f(handle: u64, context: u64, function: u64) {
    if function == 0 {
        return;
    }
    // SAFETY: a `dispatch_function_t`, called with `context` before this returns.
    let f = unsafe { std::mem::transmute::<u64, Function>(function) };
    sync_work(handle, Work::Function(f, context), true);
}

/// `void dispatch_sync_f(dispatch_queue_t, void *context, dispatch_function_t)`.
pub unsafe extern "C" fn sync_f(handle: u64, context: u64, function: u64) {
    if function == 0 {
        return;
    }
    // SAFETY: a `dispatch_function_t`, called with `context` before this returns.
    let f = unsafe { std::mem::transmute::<u64, Function>(function) };
    sync_work(handle, Work::Function(f, context), false);
}

struct Timer {
    deadline: u64,
    /// Breaks ties so that two timers with one deadline keep submission order.
    seq: u64,
    queue: u64,
    work: Work,
}

// SAFETY: the block and function pointers a `Work` holds are process-wide code
// addresses and heap blocks, both valid on whichever thread runs them.
unsafe impl Send for Timer {}

struct Timers {
    state: Mutex<Armed>,
    wake: Condvar,
}

struct Armed {
    timers: Vec<Timer>,
    next_seq: u64,
}

fn timers() -> &'static Timers {
    static TIMERS: OnceLock<Timers> = OnceLock::new();
    TIMERS.get_or_init(|| Timers {
        state: Mutex::new(Armed {
            timers: Vec::new(),
            next_seq: 0,
        }),
        wake: Condvar::new(),
    })
}

/// Start the one thread that watches deadlines, if it is not running.
fn start_timer_thread() {
    static STARTED: OnceLock<()> = OnceLock::new();
    STARTED.get_or_init(|| {
        let _ = std::thread::Builder::new()
            .name("dispatch-timer".into())
            .spawn(timer_thread);
    });
}

/// One thread for every timer, rather than a thread per `dispatch_after`.
///
/// It holds no lock while submitting, because a submit can spawn a worker and a
/// worker can add a timer.
fn timer_thread() {
    let timers = timers();
    loop {
        let mut due = Vec::new();
        {
            let mut state = timers.state.lock().unwrap_or_else(|e| e.into_inner());
            let now = super::time::now();
            let mut index = 0;
            while index < state.timers.len() {
                if state.timers[index].deadline <= now {
                    due.push(state.timers.swap_remove(index));
                } else {
                    index += 1;
                }
            }
            if due.is_empty() {
                // Sleep until the earliest deadline, or until something is added.
                let wait = state
                    .timers
                    .iter()
                    .map(|t| t.deadline.saturating_sub(now))
                    .min()
                    .map(std::time::Duration::from_nanos)
                    .unwrap_or(std::time::Duration::from_millis(50))
                    .min(std::time::Duration::from_millis(50));
                let _unused = timers
                    .wake
                    .wait_timeout(state, wait)
                    .unwrap_or_else(|e| e.into_inner());
                continue;
            }
        }
        // Order is by deadline, then by submission, so two timers that came due in
        // one pass run in the order a caller would expect.
        due.sort_by_key(|t| (t.deadline, t.seq));
        for timer in due {
            enqueue(timer.queue, timer.work);
            // SAFETY: the reference taken when the timer was armed.
            unsafe { object::release(timer.queue) };
        }
    }
}

fn arm(deadline: u64, handle: u64, work: Work) {
    // A deadline that never arrives would hold the block forever; Darwin never runs
    // it either, so the block is simply dropped.
    if deadline == super::time::FOREVER {
        if let Work::Owned(b) = work {
            block::release(b);
        }
        return;
    }
    // SAFETY: the queue must outlive the wait, so the timer holds a reference.
    object::retain(handle);
    start_timer_thread();
    let timers = timers();
    let mut state = timers.state.lock().unwrap_or_else(|e| e.into_inner());
    let seq = state.next_seq;
    state.next_seq += 1;
    state.timers.push(Timer {
        deadline,
        seq,
        queue: handle,
        work,
    });
    drop(state);
    timers.wake.notify_all();
}

/// `void dispatch_after(dispatch_time_t when, dispatch_queue_t, dispatch_block_t)`.
pub unsafe extern "C" fn after(when: u64, handle: u64, block: u64) {
    let Some(copied) = block::copy(block) else {
        return;
    };
    arm(when, handle, Work::Owned(copied));
}

/// `void dispatch_after_f(dispatch_time_t, dispatch_queue_t, void *,
/// dispatch_function_t)`.
pub unsafe extern "C" fn after_f(when: u64, handle: u64, context: u64, function: u64) {
    if function == 0 {
        return;
    }
    // SAFETY: a `dispatch_function_t`, called later with `context`.
    let f = unsafe { std::mem::transmute::<u64, Function>(function) };
    arm(when, handle, Work::Function(f, context));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU32, AtomicU64};

    static ORDER: Mutex<Vec<u64>> = Mutex::new(Vec::new());

    /// Counts into whatever `AtomicU32` the caller passed as its context, so each
    /// test owns its own counter and the suite can run in parallel.
    unsafe extern "C" fn bump(context: *mut c_void) {
        // SAFETY: every caller below passes the address of a live `AtomicU32`.
        unsafe { &*(context as *const AtomicU32) }.fetch_add(1, Ordering::AcqRel);
    }

    fn wait_for(counter: &AtomicU32, target: u32) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while counter.load(Ordering::Acquire) < target {
            assert!(std::time::Instant::now() < deadline, "work never ran");
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    unsafe extern "C" fn note(context: *mut c_void) {
        ORDER
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(context as u64);
        // Long enough that a concurrent queue would interleave, so the ordering
        // assertion below is actually testing the serial guarantee.
        std::thread::sleep(std::time::Duration::from_millis(2));
    }

    #[test]
    fn async_f_runs_on_another_thread() {
        let counter = AtomicU32::new(0);
        let at = &counter as *const _ as u64;
        let q = create_serial("async test");
        // SAFETY: a live queue, a host function, and a counter that outlives the wait.
        unsafe {
            for _ in 0..16 {
                async_f(q, at, bump as *const () as usize as u64);
            }
        }
        wait_for(&counter, 16);
        // SAFETY: giving up the create reference.
        unsafe { object::release(q) };
    }

    /// The promise a serial queue exists for: submission order, one at a time, even
    /// though any of the pool's threads may pick it up.
    #[test]
    fn a_serial_queue_keeps_order() {
        ORDER.lock().unwrap_or_else(|e| e.into_inner()).clear();
        let q = create_serial("order test");
        // SAFETY: a live queue and a host function.
        unsafe {
            for i in 1..=8u64 {
                async_f(q, i, note as *const () as usize as u64);
            }
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            if ORDER.lock().unwrap_or_else(|e| e.into_inner()).len() == 8 {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "queue never drained");
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        assert_eq!(
            *ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            (1..=8u64).collect::<Vec<_>>()
        );
        // SAFETY: giving up the create reference.
        unsafe { object::release(q) };
    }

    unsafe extern "C" fn block_until_released(context: *mut c_void) {
        // SAFETY: the test passes a live `(AtomicU32, AtomicU32)`: started, released.
        let (started, released) = unsafe { &*(context as *const (AtomicU32, AtomicU32)) };
        started.store(1, Ordering::Release);
        wait_for(released, 1);
    }

    #[test]
    fn a_barrier_waits_for_all_readers_and_holds_back_later_work() {
        static FIRST: (AtomicU32, AtomicU32) = (AtomicU32::new(0), AtomicU32::new(0));
        static SECOND: (AtomicU32, AtomicU32) = (AtomicU32::new(0), AtomicU32::new(0));
        static BARRIER: (AtomicU32, AtomicU32) = (AtomicU32::new(0), AtomicU32::new(0));
        static AFTER: AtomicU32 = AtomicU32::new(0);

        let q = new("barrier", true, false);
        for gate in [&FIRST, &SECOND] {
            enqueue(
                q,
                Work::Function(block_until_released, gate as *const _ as u64),
            );
        }
        wait_for(&FIRST.0, 1);
        wait_for(&SECOND.0, 1);
        submit(
            q,
            Item {
                work: Work::Function(block_until_released, &BARRIER as *const _ as u64),
                barrier: true,
                done: None,
            },
        );
        enqueue(q, Work::Function(bump, &AFTER as *const _ as u64));
        FIRST.1.store(1, Ordering::Release);
        std::thread::sleep(std::time::Duration::from_millis(20));
        assert_eq!(BARRIER.0.load(Ordering::Acquire), 0);
        SECOND.1.store(1, Ordering::Release);
        wait_for(&BARRIER.0, 1);
        assert_eq!(AFTER.load(Ordering::Acquire), 0);
        BARRIER.1.store(1, Ordering::Release);
        wait_for(&AFTER, 1);
        unsafe { object::release(q) };
    }

    #[test]
    fn a_sync_barrier_runs_before_return_and_does_not_fence_a_global_queue() {
        static GATE: (AtomicU32, AtomicU32) = (AtomicU32::new(0), AtomicU32::new(0));
        extern "C" fn unblock(_block: u64) {
            GATE.1.store(1, Ordering::Release);
        }

        let q = global_queue(0);
        enqueue(
            q,
            Work::Function(block_until_released, &GATE as *const _ as u64),
        );
        wait_for(&GATE.0, 1);
        // Stack block header: isa, flags and reserved, invoke, descriptor.
        let block = [0, 0, unblock as *const () as u64, 0];
        unsafe { barrier_sync(q, block.as_ptr() as u64) };
        assert_eq!(GATE.1.load(Ordering::Acquire), 1);
    }

    /// Work submitted while a serial queue's worker is busy waits for that worker,
    /// rather than handing the queue to the pool again where it would wake - or
    /// spawn - another thread that can only find the queue already taken.
    #[test]
    fn a_busy_serial_queue_is_not_rescheduled_per_submission() {
        const BURST: u32 = 1000;
        let gate = (AtomicU32::new(0), AtomicU32::new(0));
        let counter = AtomicU32::new(0);
        // Every time the serial queue is handed on, it lands on its target as one
        // more pending item, which makes the handoffs countable.
        let target = create_serial("burst target");
        // SAFETY: a NUL-terminated label, the serial attribute and a live target.
        let q = unsafe { queue_create_with_target(c"burst test".as_ptr(), 0, target) };
        // SAFETY: live queues, host functions, and a gate and counter that outlive
        // the waits below.
        unsafe {
            async_f(
                q,
                &gate as *const _ as u64,
                block_until_released as *const () as usize as u64,
            );
            wait_for(&gate.0, 1);
            for _ in 0..BURST {
                async_f(
                    q,
                    &counter as *const _ as u64,
                    bump as *const () as usize as u64,
                );
            }
        }
        // SAFETY: the test holds a reference to `target`.
        let handoffs = unsafe { queue(target) }.map(|t| {
            t.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .pending
                .len()
        });
        gate.1.store(1, Ordering::Release);
        wait_for(&counter, BURST);
        assert_eq!(handoffs, Some(0));
        // SAFETY: giving up the create references.
        unsafe {
            object::release(q);
            object::release(target);
        }
    }

    /// `dispatch_sync` must not return before the work has run.
    #[test]
    fn sync_f_has_already_run_when_it_returns() {
        let counter = AtomicU32::new(0);
        let q = create_serial("sync test");
        // SAFETY: a live queue, a host function, and a live counter.
        unsafe {
            sync_f(
                q,
                &counter as *const _ as u64,
                bump as *const () as usize as u64,
            );
            assert_eq!(counter.load(Ordering::Acquire), 1);
            object::release(q);
        }
    }

    /// A `dispatch_sync` from inside the same serial queue is a deadlock on Darwin.
    /// Running it inline is the useful answer, and this is what proves it does not
    /// instead wait for a drain that cannot happen.
    #[test]
    fn sync_onto_the_current_queue_runs_inline() {
        static NESTED: AtomicU64 = AtomicU64::new(0);
        static QUEUE: AtomicU64 = AtomicU64::new(0);

        unsafe extern "C" fn outer(_context: *mut c_void) {
            let q = QUEUE.load(Ordering::Acquire);
            // SAFETY: the queue is live for the test's duration.
            unsafe { sync_f(q, 0, inner as *const () as usize as u64) };
        }
        unsafe extern "C" fn inner(_context: *mut c_void) {
            NESTED.store(1, Ordering::Release);
        }

        let q = create_serial("reentrant test");
        QUEUE.store(q, Ordering::Release);
        // SAFETY: a live queue and host functions.
        unsafe { async_f(q, 0, outer as *const () as usize as u64) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        while NESTED.load(Ordering::Acquire) == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "a nested sync deadlocked"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        // SAFETY: giving up the create reference.
        unsafe { object::release(q) };
    }

    /// The tests that drain the main queue, one at a time: each would run the
    /// other's work.
    static MAIN_QUEUE: Mutex<()> = Mutex::new(());

    unsafe extern "C" fn note_thread(context: u64) {
        // SAFETY: every caller passes the address of a live `AtomicU32`.
        let ran_on = unsafe { &*(context as *const AtomicU32) };
        ran_on.store(crate::pthread::id(), Ordering::Release);
    }

    /// A `dispatch_sync` to the main queue from another thread waits for the
    /// main thread rather than running where it was sent from.
    #[test]
    fn a_main_queue_sync_from_another_thread_runs_where_the_queue_is_drained() {
        let _main = MAIN_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        static RAN_ON: AtomicU32 = AtomicU32::new(0);
        let sender = std::thread::spawn(|| {
            // SAFETY: the main queue is live for the process, and so is the slot.
            unsafe {
                sync_f(
                    main_queue(),
                    &RAN_ON as *const _ as u64,
                    note_thread as *const () as usize as u64,
                )
            };
            crate::pthread::id()
        });
        while !sender.is_finished() {
            drain_main();
            std::thread::yield_now();
        }
        let sender = sender.join().unwrap();
        assert_eq!(RAN_ON.load(Ordering::Acquire), crate::pthread::id());
        assert_ne!(RAN_ON.load(Ordering::Acquire), sender);
    }

    /// The main queue must not be drained by the pool, only by the main thread.
    #[test]
    fn the_main_queue_waits_for_a_drain() {
        let _main = MAIN_QUEUE.lock().unwrap_or_else(|e| e.into_inner());
        let counter = AtomicU32::new(0);
        // SAFETY: the main queue is live for the process, and so is the counter.
        unsafe {
            async_f(
                main_queue(),
                &counter as *const _ as u64,
                bump as *const () as usize as u64,
            )
        };
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert_eq!(
            counter.load(Ordering::Acquire),
            0,
            "no worker may run main-queue work"
        );
        drain_main();
        assert_eq!(counter.load(Ordering::Acquire), 1);
    }

    #[test]
    fn a_timer_runs_after_its_deadline_and_not_before() {
        let counter = AtomicU32::new(0);
        let q = create_serial("timer test");
        let deadline =
            unsafe { crate::dispatch::time::time(crate::dispatch::time::NOW, 60_000_000) };
        // SAFETY: a live queue, a host function, and a counter that outlives the wait.
        unsafe {
            after_f(
                deadline,
                q,
                &counter as *const _ as u64,
                bump as *const () as usize as u64,
            )
        };
        std::thread::sleep(std::time::Duration::from_millis(10));
        assert_eq!(counter.load(Ordering::Acquire), 0, "fired early");
        wait_for(&counter, 1);
        // SAFETY: giving up the create reference.
        unsafe { object::release(q) };
    }

    #[test]
    fn a_global_queue_is_the_same_object_each_time() {
        // SAFETY: no memory is touched.
        unsafe {
            assert_eq!(get_global_queue(0, 0), get_global_queue(0, 0));
            assert_ne!(get_global_queue(0, 0), main_queue());
        }
    }

    #[test]
    fn a_label_survives_the_round_trip() {
        let label = c"com.example.q";
        // SAFETY: a live C string, and the queue is released below.
        unsafe {
            let q = queue_create(label.as_ptr(), 0);
            assert_eq!(std::ffi::CStr::from_ptr(queue_get_label(q)), label);
            object::release(q);
        }
    }

    #[test]
    fn barrier_f_variants_order_concurrent_work() {
        let counter = AtomicU32::new(0);
        let at = &counter as *const _ as u64;
        let q = new("barrier f test", true, false);
        unsafe {
            async_f(q, at, bump as *const () as usize as u64);
            barrier_sync_f(q, at, bump as *const () as usize as u64);
            assert_eq!(counter.load(Ordering::Acquire), 2);
            barrier_async_f(q, at, bump as *const () as usize as u64);
        }
        wait_for(&counter, 3);
        // SAFETY: giving up the create reference.
        unsafe { object::release(q) };
    }

    #[test]
    fn setting_a_target_queue_is_recorded_and_retains_it() {
        let q = create_serial("targeting");
        let target = create_serial("target queue");
        let counter = AtomicU32::new(0);
        unsafe {
            set_target_queue(q, target);
            assert_eq!(self::target(q), target);
            async_f(
                q,
                &counter as *const _ as u64,
                bump as *const () as usize as u64,
            );
        }
        wait_for(&counter, 1);
        unsafe {
            // Clearing the target releases the reference the queue held.
            set_target_queue(q, 0);
            assert_eq!(self::target(q), 0);
            object::release(q);
            object::release(target);
        }
    }

    #[test]
    fn invalid_qos_attributes_are_not_downgraded_to_unspecified() {
        use crate::pthread::{QOS_CLASS_UNSPECIFIED, QOS_CLASS_UTILITY};
        for (class, priority) in [
            (i32::MAX, 0),
            (-1, 0),
            (QOS_CLASS_UNSPECIFIED as i32, -1),
            (QOS_CLASS_UTILITY as i32, 1),
            (QOS_CLASS_UTILITY as i32, -16),
        ] {
            assert_eq!(unsafe { attr_make_with_qos_class(0, class, priority) }, 0);
        }
    }

    #[test]
    fn qos_attributes_preserve_concurrency_and_report_their_class() {
        use crate::pthread::{QOS_CLASS_USER_INITIATED, QOS_CLASS_UTILITY};
        let attr = unsafe { attr_make_with_qos_class(0, QOS_CLASS_UTILITY as i32, 0) };
        assert_eq!(attr_props(attr), (false, QOS_CLASS_UTILITY as i64, 0));
        let lower = unsafe { attr_make_with_qos_class(0, QOS_CLASS_UTILITY as i32, -5) };
        assert_ne!(lower, attr);
        assert_eq!(attr_props(lower), (false, QOS_CLASS_UTILITY as i64, -5));
        let lower_queue = unsafe { queue_create(c"qos priority".as_ptr(), lower) };
        let mut priority = 0;
        unsafe { queue_get_qos_class(lower_queue, &mut priority) };
        assert_eq!(priority, -5);
        unsafe { object::release(lower_queue) };
        let global = unsafe { get_global_queue(QOS_CLASS_UTILITY as i64, 0) };
        assert_eq!(
            unsafe { queue_get_qos_class(global, std::ptr::null_mut()) },
            QOS_CLASS_UTILITY as i32
        );
        let q = unsafe { queue_create(c"qos serial".as_ptr(), attr) };
        assert_eq!(
            unsafe { queue_get_qos_class(q, std::ptr::null_mut()) },
            QOS_CLASS_UTILITY as i32
        );
        let mut priority = i32::MIN;
        assert_eq!(
            unsafe { queue_get_qos_class(q, &mut priority) },
            QOS_CLASS_UTILITY as i32
        );
        assert_eq!(priority, 0);
        // Attributes are immortal dispatch objects.
        object::retain(attr);
        assert_eq!(object::retain_count(attr), usize::MAX);
        unsafe { object::release(attr) };

        let concurrent = unsafe {
            attr_make_with_qos_class(concurrent_attr(), QOS_CLASS_USER_INITIATED as i32, 0)
        };
        assert_eq!(
            attr_props(concurrent),
            (true, QOS_CLASS_USER_INITIATED as i64, 0)
        );
        let q2 = unsafe { queue_create(c"qos concurrent".as_ptr(), concurrent) };
        assert!(unsafe { &*(q2 as *const Queue) }.concurrent);
        unsafe {
            object::release(q);
            object::release(q2);
        }
    }

    #[test]
    fn removing_specifics_and_dropping_a_queue_destroy_contexts_once() {
        unsafe extern "C" fn destroy(context: *mut c_void) {
            let count = unsafe { &*context.cast::<AtomicU32>() };
            count.fetch_add(1, Ordering::AcqRel);
        }
        let count = AtomicU32::new(0);
        let context = &count as *const _ as u64;
        let destructor = destroy as *const () as u64;
        let q = create_serial("specific cleanup");
        unsafe {
            set_specific(q, 1, context, destructor);
            set_specific(q, 1, 0, destructor);
            wait_for(&count, 1);
            assert_eq!(count.load(Ordering::Acquire), 1);
            assert!(queue(q).unwrap().specifics.lock().unwrap().is_empty());
            set_specific(q, 1, 0, destructor);
            wait_for(&count, 1);
            assert_eq!(count.load(Ordering::Acquire), 1);
            set_specific(q, 2, context, destructor);
            object::release(q);
        }
        wait_for(&count, 2);
        assert_eq!(count.load(Ordering::Acquire), 2);
    }

    #[test]
    fn nested_sync_never_runs_a_sibling_on_the_waiting_thread() {
        use std::sync::mpsc::{Sender, channel};
        use std::thread::{ThreadId, current};
        use std::time::Duration;

        unsafe extern "C" fn sibling(context: *mut c_void) {
            let sender = unsafe { Box::from_raw(context.cast::<Sender<ThreadId>>()) };
            let _ = sender.send(current().id());
        }
        static SATURATED: OnceLock<Pool> = OnceLock::new();
        let isolated = SATURATED.get_or_init(|| Pool::new(max_threads()));
        let root = new("shared root", true, false);
        let caller = create_serial("caller");
        let destination = create_serial("destination");
        let other = create_serial("sibling");
        let (sender, receiver) = channel::<ThreadId>();
        let counter = AtomicU32::new(0);
        TEST_POOL.set(Some(isolated));
        unsafe {
            set_target_queue(destination, root);
            set_target_queue(other, root);
        }
        run_tracked(caller, || {
            enqueue(
                other,
                Work::Function(sibling, Box::into_raw(Box::new(sender)) as u64),
            );
            sync_work(
                destination,
                Work::Function(bump, &counter as *const _ as u64),
                false,
            );
        });
        TEST_POOL.set(None);
        assert_eq!(counter.load(Ordering::Acquire), 1);
        let sibling_thread = receiver.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_ne!(sibling_thread, current().id());
        for queue in [other, destination, caller, root] {
            unsafe { object::release(queue) };
        }
    }

    #[test]
    fn nested_apply_drains_a_resumed_target_when_no_worker_is_free() {
        use std::time::{Duration, Instant};

        static SATURATED: OnceLock<Pool> = OnceLock::new();
        let isolated = SATURATED.get_or_init(|| Pool::new(max_threads()));
        let target = create_serial("apply root");
        let q = new("barrier before apply", true, false);
        unsafe {
            set_target_queue(q, target);
            suspend(target);
        }
        unsafe extern "C" fn iteration(context: *mut c_void, index: usize) {
            let count = unsafe { &*context.cast::<AtomicU32>() };
            let expected = 1 + index as u32;
            let _ =
                count.compare_exchange(expected, expected + 1, Ordering::AcqRel, Ordering::Acquire);
        }
        unsafe extern "C" fn outer(context: *mut c_void) {
            let (q, count) = unsafe { &*context.cast::<(u64, AtomicU32)>() };
            let counter = count as *const _ as u64;
            unsafe {
                barrier_async_f(*q, counter, bump as *const () as u64);
                super::super::sync::apply_f(2, *q, counter, iteration as *const () as u64);
            }
        }

        let (send, receive) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            TEST_POOL.set(Some(isolated));
            let caller = create_serial("last busy worker");
            let record = (q, AtomicU32::new(0));
            enqueue(caller, Work::Function(outer, &record as *const _ as u64));
            let scheduled = isolated.state.lock().unwrap().runnable.pop_front().unwrap();
            run_scheduled(scheduled);
            unsafe { object::release(caller) };
            let _ = send.send(record.1.load(Ordering::Acquire));
        });
        let timeout = Duration::from_secs(5);
        let deadline = Instant::now() + timeout;
        // The suspended target must hold back both the barrier and the sync.
        while unsafe { queue(q) }
            .unwrap()
            .state
            .lock()
            .unwrap()
            .pending
            .len()
            != 2
        {
            assert!(
                Instant::now() < deadline,
                "apply was not queued behind the barrier"
            );
            std::thread::yield_now();
        }
        TEST_POOL.set(Some(isolated));
        unsafe { resume(target) };
        TEST_POOL.set(None);
        assert_eq!(receive.recv_timeout(timeout), Ok(3));
        worker.join().unwrap();
        unsafe {
            object::release(q);
            object::release(target);
        }
    }

    #[test]
    fn apply_observes_serial_queue_order_and_specifics() {
        unsafe extern "C" fn iteration(context: *mut c_void, index: usize) {
            let counter = unsafe { &*context.cast::<AtomicU32>() };
            assert_eq!(unsafe { get_specific(1) }, 42);
            assert_eq!(counter.fetch_add(1, Ordering::AcqRel), 1 + index as u32);
        }
        let count = AtomicU32::new(0);
        let context = &count as *const _ as u64;
        let q = create_serial("apply ordering");
        let target = create_serial("apply target");
        unsafe {
            set_specific(target, 1, 42, 0);
            set_target_queue(q, target);
            set_specific(q, 1, 99, 0);
            set_specific(q, 1, 0, 0);
            async_f(q, context, bump as *const () as u64);
            super::super::sync::apply_f(3, q, context, iteration as *const () as u64);
            assert_eq!(count.load(Ordering::Acquire), 4);
            object::release(q);
            object::release(target);
        }
    }

    #[test]
    fn queue_specifics_are_visible_to_the_running_queue() {
        static GOT: AtomicU64 = AtomicU64::new(0);
        static CURRENT_Q: AtomicU64 = AtomicU64::new(0);
        static OLD_DESTROYED: AtomicU32 = AtomicU32::new(0);

        unsafe extern "C" fn destroy(_context: *mut c_void) {
            OLD_DESTROYED.fetch_add(1, Ordering::AcqRel);
        }
        unsafe extern "C" fn probe(_context: *mut c_void) {
            // SAFETY: called from the queue with a live queue on this thread.
            let value = unsafe { get_specific(0x1234) };
            // SAFETY: no arguments beyond the calling thread.
            let current = unsafe { get_current_queue() };
            // SAFETY: this work runs on `current`, so both assertions hold.
            unsafe {
                assert_queue(current);
                assert_queue_not(current.wrapping_add(8));
            }
            GOT.store(value, Ordering::Release);
            CURRENT_Q.store(current, Ordering::Release);
        }

        let q = create_serial("specifics test");
        unsafe {
            set_specific(q, 0x1234, 0xdead, destroy as *const () as usize as u64);
            set_specific(q, 0x1234, 0xbeef, 0);
            sync_f(q, 0, probe as *const () as usize as u64);
            assert_eq!(GOT.load(Ordering::Acquire), 0xbeef);
            wait_for(&OLD_DESTROYED, 1);
            assert_eq!(OLD_DESTROYED.load(Ordering::Acquire), 1);
            assert_eq!(CURRENT_Q.load(Ordering::Acquire), q);
            assert_eq!(get_specific(0x9999), 0);
            object::release(q);
        }
    }
}
