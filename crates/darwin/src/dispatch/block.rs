use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};

/// Byte offset of `invoke` in a `Block_layout`, after `isa`, `flags` and `reserved`.
pub(crate) const INVOKE_OFFSET: u64 = 16;

/// `_Block_copy` and `_Block_release`, as the crate that owns them registers them.
static COPY: AtomicU64 = AtomicU64::new(0);
static RELEASE: AtomicU64 = AtomicU64::new(0);

/// Tell this module which block runtime the process is using.
///
/// Called once at start-up by the crate that owns the runtime. Until it is, the
/// block-taking entry points refuse rather than guess - see [`copy`].
pub fn set_runtime(copy: u64, release: u64) {
    COPY.store(copy, Ordering::Release);
    RELEASE.store(release, Ordering::Release);
}

/// A heap copy of `block` that outlives the caller, or `None` if no runtime is
/// registered.
///
/// The `None` is not a theoretical branch: a caller that treated it as success would
/// queue a pointer into a dead stack frame and crash later, somewhere else.
pub fn copy(block: u64) -> Option<u64> {
    let copy = COPY.load(Ordering::Acquire);
    if copy == 0 || block == 0 {
        return None;
    }
    // SAFETY: `copy` is the registered `_Block_copy`, whose prototype is one pointer
    // in and one out.
    let copied = unsafe { std::mem::transmute::<u64, extern "C" fn(u64) -> u64>(copy)(block) };
    (copied != 0).then_some(copied)
}

/// Drop a reference taken by [`copy`].
pub fn release(block: u64) {
    let release = RELEASE.load(Ordering::Acquire);
    if release == 0 || block == 0 {
        return;
    }
    // SAFETY: `release` is the registered `_Block_release`, and `block` came from
    // the matching `_Block_copy`.
    unsafe { std::mem::transmute::<u64, extern "C" fn(u64)>(release)(block) };
}

/// Call a block: its `invoke`, with the block itself as the first argument.
///
/// # Safety
///
/// `block` is a live block literal whose `invoke` is callable from this thread. For a
/// guest's block that means its code pointers have already been replaced by thunks,
/// which is the caller's job and happens before it reaches this crate.
pub unsafe fn invoke(block: u64) {
    if block == 0 {
        return;
    }
    // SAFETY: the caller's guarantee; `invoke` is at a fixed offset by the Block ABI.
    let entry = unsafe { ((block + INVOKE_OFFSET) as *const u64).read() };
    if entry == 0 {
        return;
    }
    // SAFETY: a `void (*)(void *)` by the Block ABI for a block taking no arguments,
    // which is what every block libdispatch runs is.
    unsafe { std::mem::transmute::<u64, extern "C" fn(u64)>(entry)(block) };
}

/// Call a block taking one pointer-sized argument, as XPC's handlers do.
///
/// # Safety
///
/// As [`invoke`], for a block whose `invoke` is a `void (*)(void *, T)` with a
/// pointer-sized `T`.
pub unsafe fn invoke_with(block: u64, argument: u64) {
    if block == 0 {
        return;
    }
    // SAFETY: the caller's guarantee; `invoke` is at a fixed offset by the Block ABI.
    let entry = unsafe { ((block + INVOKE_OFFSET) as *const u64).read() };
    if entry == 0 {
        return;
    }
    // SAFETY: the signature the caller vouches for.
    unsafe { std::mem::transmute::<u64, extern "C" fn(u64, u64)>(entry)(block, argument) };
}

/// Call a block taking two pointer-sized arguments and answering a `bool`, as
/// `xpc_dictionary_apply`'s and `xpc_array_apply`'s appliers do.
///
/// # Safety
///
/// As [`invoke`], for a block whose `invoke` is a `bool (*)(void *, A, B)`.
pub unsafe fn invoke_applier(block: u64, first: u64, second: u64) -> bool {
    if block == 0 {
        return false;
    }
    // SAFETY: the caller's guarantee; `invoke` is at a fixed offset by the Block ABI.
    let entry = unsafe { ((block + INVOKE_OFFSET) as *const u64).read() };
    if entry == 0 {
        return false;
    }
    // SAFETY: the signature the caller vouches for.
    unsafe {
        std::mem::transmute::<u64, extern "C" fn(u64, u64, u64) -> bool>(entry)(
            block, first, second,
        )
    }
}

/// `BLOCK_HAS_COPY_DISPOSE`: the descriptor carries the copy and dispose helpers.
const BLOCK_HAS_COPY_DISPOSE: i32 = 1 << 25;

/// `Block_descriptor_2`: the size of the literal plus its copy/dispose helpers.
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: Option<unsafe extern "C" fn(*mut c_void, *const c_void)>,
    dispose: Option<unsafe extern "C" fn(*mut c_void)>,
}

/// The block `dispatch_block_create` hands back: a `Block_layout` whose captures
/// are the state pointer, with `invoke` running our wrapper around the caller's
/// block.
#[repr(C)]
struct CreatedBlock {
    isa: u64,
    flags: i32,
    reserved: i32,
    invoke: u64,
    descriptor: u64,
    state: *const BlockState,
}

/// What a created block carries: the heap copy of the caller's block and its
/// cancellation/completion state.
///
/// Held through an `Arc` whose raw pointer lives in the block; the block's
/// descriptor copy helper adds a reference and the dispose helper drops one.
struct BlockState {
    inner: u64,
    cancelled: AtomicBool,
    done: Mutex<bool>,
    notifications: Mutex<Vec<(u64, u64)>>,
    wake: Condvar,
}

impl Drop for BlockState {
    fn drop(&mut self) {
        for (queue, block) in self
            .notifications
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
        {
            release(block);
            // SAFETY: each pending notification owns a queue reference.
            unsafe { super::object::release(queue) };
        }
        if self.inner != 0 {
            release(self.inner);
        }
    }
}

impl BlockState {
    fn complete(&self) {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        *done = true;
        let notifications =
            std::mem::take(&mut *self.notifications.lock().unwrap_or_else(|e| e.into_inner()));
        self.wake.notify_all();
        drop(done);
        for (queue, block) in notifications {
            super::queue::async_owned(queue, block);
            // SAFETY: submission takes its own reference before this one ends.
            unsafe { super::object::release(queue) };
        }
    }
}

unsafe extern "C" fn created_copy(destination: *mut c_void, source: *const c_void) {
    let source = unsafe { &*(source as *const CreatedBlock) };
    // SAFETY: the source literal holds one strong reference, which this copy
    // adds to - the same handover `_Block_object_assign` does for an object.
    unsafe { Arc::increment_strong_count(source.state) };
    let destination = unsafe { &mut *(destination as *mut CreatedBlock) };
    destination.state = source.state;
}

unsafe extern "C" fn created_dispose(block: *mut c_void) {
    let state = unsafe { (*(block as *const CreatedBlock)).state };
    if state.is_null() {
        return;
    }
    // SAFETY: this block owns the reference the copy helper gave it.
    unsafe {
        (*(block as *mut CreatedBlock)).state = std::ptr::null();
        drop(Arc::from_raw(state));
    }
}

static CREATED_DESCRIPTOR: Descriptor = Descriptor {
    reserved: 0,
    size: size_of::<CreatedBlock>(),
    copy: Some(created_copy),
    dispose: Some(created_dispose),
};

/// The `__NSConcreteStackBlock` class pointer, which the initial literal wears
/// so the process's `_Block_copy` knows to move it to the heap.
fn stack_class() -> u64 {
    static CLASS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| {
        objc::block::data_symbols()
            .into_iter()
            .find(|(name, _)| name == "_NSConcreteStackBlock")
            .map_or(0, |(_, address)| address)
    })
}

unsafe extern "C" fn created_invoke(block: u64) {
    if block == 0 {
        return;
    }
    // SAFETY: a `CreatedBlock` handed to the block's own invoke entry point.
    let block = unsafe { &*(block as *const CreatedBlock) };
    // SAFETY: the state pointer is a live `Arc` allocation for this block.
    let state = unsafe { &*block.state };
    if state.cancelled.load(Ordering::Acquire) {
        state.complete();
        return;
    }
    // SAFETY: the caller's block was copied when this block was created, and
    // its code pointers are callable on this thread.
    unsafe { invoke(state.inner) };
    state.complete();
}

/// One of our created blocks, if `handle` names one.
///
/// # Safety
///
/// `handle` is null or a live block pointer.
unsafe fn created<'a>(handle: u64) -> Option<&'a CreatedBlock> {
    if handle == 0 {
        return None;
    }
    // SAFETY: the caller's guarantee; every block has the header at its start.
    let block = unsafe { &*(handle as *const CreatedBlock) };
    (block.descriptor == &CREATED_DESCRIPTOR as *const Descriptor as u64).then_some(block)
}

/// `dispatch_block_t dispatch_block_create(dispatch_block_flags_t, dispatch_block_t)`.
///
/// The caller's block is copied: the created block outlives this frame. A null
/// or uncopyable block is answered with null rather than a dangling wrapper.
pub unsafe extern "C" fn block_create(_flags: u64, block: u64) -> u64 {
    if block == 0 {
        return 0;
    }
    let Some(inner) = copy(block) else {
        return 0;
    };
    let state = Arc::new(BlockState {
        inner,
        cancelled: AtomicBool::new(false),
        done: Mutex::new(false),
        notifications: Mutex::new(Vec::new()),
        wake: Condvar::new(),
    });
    let raw_state = Arc::into_raw(state);
    let literal = CreatedBlock {
        isa: stack_class(),
        flags: BLOCK_HAS_COPY_DISPOSE,
        reserved: 0,
        invoke: created_invoke as *const () as usize as u64,
        descriptor: &CREATED_DESCRIPTOR as *const Descriptor as u64,
        state: raw_state,
    };
    let created = copy(&literal as *const CreatedBlock as u64);
    match created {
        Some(heap) => {
            // The heap copy took its own reference through `created_copy`.
            // SAFETY: the initial reference is this frame's, which is ending.
            unsafe { Arc::decrement_strong_count(raw_state) };
            heap
        }
        None => {
            // SAFETY: no copy ran, so this frame still holds the only reference.
            unsafe { drop(Arc::from_raw(raw_state)) };
            0
        }
    }
}

/// `dispatch_block_t dispatch_block_create_with_qos_class(dispatch_block_flags_t,
/// dispatch_qos_class_t, int, dispatch_block_t)`.
pub unsafe extern "C" fn block_create_with_qos_class(
    flags: u64,
    _qos_class: i32,
    _relative_priority: i32,
    block: u64,
) -> u64 {
    unsafe { block_create(flags, block) }
}

/// `void dispatch_block_cancel(dispatch_block_t)`.
pub unsafe extern "C" fn block_cancel(handle: u64) {
    // SAFETY: the caller holds a live block.
    let Some(block) = (unsafe { created(handle) }) else {
        return;
    };
    // SAFETY: the state pointer is a live `Arc` allocation for this block.
    let state = unsafe { &*block.state };
    state.cancelled.store(true, Ordering::Release);
}

/// `long dispatch_block_testcancel(dispatch_block_t)`.
pub unsafe extern "C" fn block_testcancel(handle: u64) -> i64 {
    // SAFETY: the caller holds a live block.
    let Some(block) = (unsafe { created(handle) }) else {
        return 0;
    };
    // SAFETY: the state pointer is a live `Arc` allocation for this block.
    let state = unsafe { &*block.state };
    i64::from(state.cancelled.load(Ordering::Acquire))
}

/// `void dispatch_block_perform(dispatch_block_flags_t, dispatch_block_t)`.
pub unsafe extern "C" fn block_perform(_flags: u64, block: u64) {
    // SAFETY: the caller promises a live block that may be invoked here.
    unsafe { invoke(block) };
}

/// `long dispatch_block_wait(dispatch_block_t, dispatch_time_t)`.
///
/// Answers zero if the block finished, non-zero on timeout, as Darwin does.
pub unsafe extern "C" fn block_wait(handle: u64, timeout: u64) -> i64 {
    // SAFETY: the caller holds a live block.
    let Some(block) = (unsafe { created(handle) }) else {
        return 0;
    };
    // SAFETY: the state pointer is a live `Arc` allocation for this block.
    let state = unsafe { &*block.state };
    let mut done = state.done.lock().unwrap_or_else(|e| e.into_inner());
    if *done {
        return 0;
    }
    match super::time::remaining(timeout) {
        None => {
            while !*done {
                done = state.wake.wait(done).unwrap_or_else(|e| e.into_inner());
            }
            0
        }
        Some(0) => 1,
        Some(nanos) => {
            let deadline = std::time::Instant::now() + std::time::Duration::from_nanos(nanos);
            while !*done {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    break;
                }
                let (guard, _) = state
                    .wake
                    .wait_timeout(done, left)
                    .unwrap_or_else(|e| e.into_inner());
                done = guard;
            }
            if *done { 0 } else { 1 }
        }
    }
}

/// `void dispatch_block_notify(dispatch_block_t, dispatch_queue_t, dispatch_block_t)`.
pub unsafe extern "C" fn block_notify(handle: u64, queue: u64, notification: u64) {
    // SAFETY: the caller holds a live block.
    let Some(block) = (unsafe { created(handle) }) else {
        return;
    };
    let Some(copied) = copy(notification) else {
        return;
    };
    // SAFETY: the state pointer is a live Arc allocation for this block.
    let state = unsafe { &*block.state };
    let done = state.done.lock().unwrap_or_else(|e| e.into_inner());
    if *done {
        drop(done);
        super::queue::async_owned(queue, copied);
    } else {
        // Registration and completion use the same lock to avoid lost wakeups.
        super::object::retain(queue);
        state
            .notifications
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((queue, copied));
    }
}

/// Call a block taking four pointer-sized arguments and answering a `bool`, as
/// `dispatch_data_apply`'s applier does: `(region, offset, buffer, size)`.
///
/// # Safety
///
/// As [`invoke`], for a block whose `invoke` is a `bool (*)(void *, T, T, T, T)`.
pub unsafe fn invoke_applier4(
    block: u64,
    first: u64,
    second: u64,
    third: u64,
    fourth: u64,
) -> bool {
    if block == 0 {
        return false;
    }
    // SAFETY: the caller's guarantee; `invoke` is at a fixed offset by the Block ABI.
    let entry = unsafe { ((block + INVOKE_OFFSET) as *const u64).read() };
    if entry == 0 {
        return false;
    }
    // SAFETY: the signature the caller vouches for.
    unsafe {
        std::mem::transmute::<u64, extern "C" fn(u64, u64, u64, u64, u64) -> bool>(entry)(
            block, first, second, third, fourth,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::c_void;
    use std::sync::atomic::AtomicU32;

    static RAN: AtomicU32 = AtomicU32::new(0);

    /// Serialises the tests that install or clear the process-wide block runtime.
    static RUNTIME_LOCK: Mutex<()> = Mutex::new(());

    #[repr(C)]
    struct Literal {
        isa: u64,
        flags: u32,
        reserved: u32,
        invoke: u64,
        descriptor: u64,
    }

    #[repr(C)]
    struct SimpleDescriptor {
        reserved: usize,
        size: usize,
    }

    static SIMPLE_DESCRIPTOR: SimpleDescriptor = SimpleDescriptor {
        reserved: 0,
        size: size_of::<Literal>(),
    };

    extern "C" fn body(_block: u64) {
        RAN.fetch_add(1, Ordering::AcqRel);
    }

    extern "C" fn test_copy(block: u64) -> u64 {
        objc::block::copy(block as *mut c_void) as u64
    }

    extern "C" fn test_release(block: u64) {
        objc::block::release(block as *mut c_void);
    }

    /// Register the objc crate's block runtime for the duration of a test.
    fn test_runtime() -> std::sync::MutexGuard<'static, ()> {
        let guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        objc::bootstrap();
        set_runtime(
            test_copy as *const () as u64,
            test_release as *const () as u64,
        );
        guard
    }

    fn stack_literal() -> Literal {
        Literal {
            isa: stack_class(),
            flags: 0,
            reserved: 0,
            invoke: body as *const () as usize as u64,
            descriptor: &SIMPLE_DESCRIPTOR as *const SimpleDescriptor as u64,
        }
    }

    /// `invoke` must be found at the ABI's offset and called with the block itself.
    #[test]
    fn a_block_is_invoked_through_its_literal() {
        let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        RAN.store(0, Ordering::Release);
        let literal = Literal {
            isa: 0,
            flags: 0,
            reserved: 0,
            invoke: body as *const () as usize as u64,
            descriptor: 0,
        };
        assert_eq!(
            &literal.invoke as *const u64 as u64 - &literal as *const _ as u64,
            INVOKE_OFFSET,
            "the Block ABI puts invoke at offset 16"
        );
        // SAFETY: a live literal whose `invoke` is a host function.
        unsafe { invoke(&literal as *const _ as u64) };
        assert_eq!(RAN.load(Ordering::Acquire), 1);
    }

    /// With no runtime registered a copy must fail rather than alias the original,
    /// which would be a pointer into the caller's dead frame.
    #[test]
    fn a_copy_without_a_runtime_is_refused() {
        let _guard = RUNTIME_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let saved = COPY.swap(0, Ordering::AcqRel);
        assert_eq!(copy(0x1000), None);
        COPY.store(saved, Ordering::Release);
    }

    #[test]
    fn a_created_block_runs_the_callers_block_until_cancelled() {
        let _guard = test_runtime();
        RAN.store(0, Ordering::SeqCst);
        let inner = stack_literal();

        let created = unsafe { block_create(0, &inner as *const Literal as u64) };
        assert_ne!(created, 0);
        // SAFETY: the created block is live and invocable.
        unsafe { invoke(created) };
        assert_eq!(RAN.load(Ordering::SeqCst), 1);
        assert_eq!(unsafe { block_wait(created, 0) }, 0);

        let cancelled = unsafe { block_create(0, &inner as *const Literal as u64) };
        assert_ne!(cancelled, 0);
        unsafe { block_cancel(cancelled) };
        assert_ne!(unsafe { block_testcancel(cancelled) }, 0);
        assert_ne!(unsafe { block_wait(cancelled, 0) }, 0);
        // SAFETY: a cancelled block simply does not run its caller's block.
        unsafe { invoke(cancelled) };
        assert_eq!(RAN.load(Ordering::SeqCst), 1);

        assert_eq!(unsafe { block_wait(cancelled, 0) }, 0);
        release(cancelled);
        release(created);
    }

    #[test]
    fn cancelling_a_suspended_submission_does_not_complete_it() {
        let _guard = test_runtime();
        RAN.store(0, Ordering::SeqCst);
        let inner = stack_literal();
        let created = unsafe { block_create(0, &inner as *const Literal as u64) };
        assert_ne!(created, 0);
        let queue = super::super::queue::create_serial("cancel suspended block");
        unsafe extern "C" fn fence(_: *mut c_void) {}
        unsafe {
            super::super::queue::suspend(queue);
            super::super::queue::async_(queue, created);
            block_notify(created, queue, &inner as *const Literal as u64);
            block_cancel(created);
            assert_ne!(block_wait(created, 0), 0);
            assert_eq!(RAN.load(Ordering::SeqCst), 0);
            super::super::queue::resume(queue);
            // The first fence follows execution; the second follows its notification.
            super::super::queue::sync_f(queue, 0, fence as *const () as u64);
            super::super::queue::sync_f(queue, 0, fence as *const () as u64);
            assert_eq!(block_wait(created, 0), 0);
            assert_eq!(RAN.load(Ordering::SeqCst), 1);
            super::super::object::release(queue);
        }
        release(created);
    }

    #[test]
    fn copying_a_created_block_keeps_its_state_alive() {
        let _guard = test_runtime();
        RAN.store(0, Ordering::SeqCst);
        let inner = stack_literal();
        let created = unsafe { block_create(0, &inner as *const Literal as u64) };
        assert_ne!(created, 0);

        // A second reference through the same `_Block_copy` the queue uses.
        let second = copy(created).expect("heap block copies to itself");
        assert_eq!(second, created);
        release(second);

        // SAFETY: still live through the first reference.
        unsafe { invoke(created) };
        assert_eq!(RAN.load(Ordering::SeqCst), 1);
        release(created);
    }

    #[test]
    fn waiting_times_out_until_the_block_has_run() {
        let _guard = test_runtime();
        RAN.store(0, Ordering::SeqCst);
        let inner = stack_literal();
        let created = unsafe { block_create(0, &inner as *const Literal as u64) };
        assert_ne!(created, 0);

        // `DISPATCH_TIME_NOW` on a block that has not run reports timeout.
        assert_ne!(unsafe { block_wait(created, 0) }, 0);
        let soon = unsafe { super::super::time::time(0, 2_000_000) };
        assert_ne!(unsafe { block_wait(created, soon) }, 0);

        unsafe { block_perform(0, created) };
        assert_eq!(RAN.load(Ordering::SeqCst), 1);
        assert_eq!(unsafe { block_wait(created, 0) }, 0);
        release(created);
    }

    #[test]
    fn a_created_block_notifies_once_it_finishes() {
        let _guard = test_runtime();
        RAN.store(0, Ordering::SeqCst);
        let inner = stack_literal();
        let created = unsafe { block_create(0, &inner as *const Literal as u64) };
        assert_ne!(created, 0);

        let queue = super::super::queue::create_serial("block notify test");
        let notification = stack_literal();
        // SAFETY: the queue is live and the block is only read by our wrapper.
        unsafe { block_notify(created, queue, &notification as *const Literal as u64) };
        assert_eq!(super::super::object::retain_count(queue), 2);
        // Only the pending notification now keeps the queue alive.
        unsafe { super::super::object::release(queue) };
        // Run the created block; the notification is then queued and runs.
        unsafe { invoke(created) };
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while RAN.load(Ordering::SeqCst) < 2 {
            assert!(
                std::time::Instant::now() < deadline,
                "notification never ran"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        release(created);
    }

    #[test]
    fn invoking_nothing_is_not_a_crash() {
        // SAFETY: null is handled without a dereference.
        unsafe { invoke(0) };
        let _ = std::ptr::null::<c_void>();
    }

    #[test]
    fn dispatch_apply_and_data_apply_invoke_their_blocks() {
        let _guard = test_runtime();
        static SUM: AtomicU64 = AtomicU64::new(0);
        static REGION: AtomicU64 = AtomicU64::new(0);
        unsafe extern "C" fn add_index(_block: u64, index: u64) {
            assert_eq!(unsafe { super::super::queue::get_specific(1) }, 42);
            SUM.fetch_add(index, Ordering::SeqCst);
        }
        unsafe extern "C" fn check_data(
            _block: u64,
            region: u64,
            offset: u64,
            buffer: u64,
            size: u64,
        ) -> bool {
            let bytes = unsafe { std::slice::from_raw_parts(buffer as *const u8, size as usize) };
            REGION.store(region, Ordering::SeqCst);
            offset == 0 && bytes == b"hello"
        }

        let apply_block = Literal {
            isa: stack_class(),
            flags: 0,
            reserved: 0,
            invoke: add_index as *const () as usize as u64,
            descriptor: &SIMPLE_DESCRIPTOR as *const SimpleDescriptor as u64,
        };
        let queue = super::super::queue::create_serial("block apply");
        // SAFETY: the queue and block stay live through the synchronous call.
        unsafe {
            super::super::queue::set_specific(queue, 1, 42, 0);
            super::super::sync::apply(5, queue, &apply_block as *const Literal as u64);
            super::super::object::release(queue);
        }
        assert_eq!(SUM.load(Ordering::SeqCst), 0 + 1 + 2 + 3 + 4);

        let data =
            unsafe { super::super::data::create(b"hello".as_ptr() as *const c_void, 5, 0, 0) };
        let applier = Literal {
            isa: stack_class(),
            flags: 0,
            reserved: 0,
            invoke: check_data as *const () as usize as u64,
            descriptor: &SIMPLE_DESCRIPTOR as *const SimpleDescriptor as u64,
        };
        // SAFETY: a live data object and a block that answers bool.
        let applied = unsafe { super::super::data::apply(data, &applier as *const Literal as u64) };
        assert!(applied);
        assert_eq!(REGION.load(Ordering::SeqCst), data);
        // SAFETY: giving up the create reference.
        unsafe { super::super::object::release(data) };
    }
}
