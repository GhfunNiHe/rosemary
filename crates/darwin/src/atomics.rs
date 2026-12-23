use std::ffi::c_void;
use std::hint::spin_loop;
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicIsize, AtomicPtr, Ordering, fence};

#[inline]
unsafe fn atomic_i32<'a>(ptr: *mut c_void) -> &'a AtomicI32 {
    // Darwin requires these values to be naturally aligned.
    //
    // SAFETY:
    // - caller guarantees `ptr` points to a valid writable int32_t
    // - OSAtomic requires natural alignment
    // - accesses to this storage must obey atomic-access rules
    unsafe { AtomicI32::from_ptr(ptr.cast::<i32>()) }
}

#[inline]
unsafe fn atomic_i64<'a>(ptr: *mut c_void) -> &'a AtomicI64 {
    // SAFETY: same requirements as above, for int64_t.
    unsafe { AtomicI64::from_ptr(ptr.cast::<i64>()) }
}

#[inline]
unsafe fn atomic_ptr<'a>(ptr: *mut c_void) -> &'a AtomicPtr<c_void> {
    // `ptr` is the address of the guest's pointer-sized storage, i.e.
    // void * volatile * from the Darwin API's perspective.
    //
    // SAFETY:
    // - caller guarantees suitably aligned, writable pointer storage
    // - all conflicting accesses obey atomic-access rules
    unsafe { AtomicPtr::from_ptr(ptr.cast::<*mut c_void>()) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicAdd32(amount: i32, value: *mut c_void) -> i32 {
    // fetch_add returns the old value; Darwin returns the new value.
    unsafe { atomic_i32(value) }
        .fetch_add(amount, Ordering::Relaxed)
        .wrapping_add(amount)
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicAdd32Barrier(amount: i32, value: *mut c_void) -> i32 {
    unsafe { atomic_i32(value) }
        .fetch_add(amount, Ordering::SeqCst)
        .wrapping_add(amount)
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicIncrement32Barrier(value: *mut c_void) -> i32 {
    unsafe { OSAtomicAdd32Barrier(1, value) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicDecrement32Barrier(value: *mut c_void) -> i32 {
    unsafe { OSAtomicAdd32Barrier(-1, value) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicAdd64(amount: i64, value: *mut c_void) -> i64 {
    unsafe { atomic_i64(value) }
        .fetch_add(amount, Ordering::Relaxed)
        .wrapping_add(amount)
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicAdd64Barrier(amount: i64, value: *mut c_void) -> i64 {
    unsafe { atomic_i64(value) }
        .fetch_add(amount, Ordering::SeqCst)
        .wrapping_add(amount)
}

#[inline]
unsafe fn compare_and_swap32(old: i32, new: i32, value: *mut c_void, ordering: Ordering) -> bool {
    let failure = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        _ => Ordering::Relaxed,
    };

    unsafe { atomic_i32(value) }
        .compare_exchange(old, new, ordering, failure)
        .is_ok()
}

#[inline]
unsafe fn compare_and_swap64(old: i64, new: i64, value: *mut c_void, ordering: Ordering) -> bool {
    let failure = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        _ => Ordering::Relaxed,
    };

    unsafe { atomic_i64(value) }
        .compare_exchange(old, new, ordering, failure)
        .is_ok()
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwap32(old: i32, new: i32, value: *mut c_void) -> bool {
    unsafe { compare_and_swap32(old, new, value, Ordering::Relaxed) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwap32Barrier(
    old: i32,
    new: i32,
    value: *mut c_void,
) -> bool {
    unsafe { compare_and_swap32(old, new, value, Ordering::SeqCst) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwap64(old: i64, new: i64, value: *mut c_void) -> bool {
    unsafe { compare_and_swap64(old, new, value, Ordering::Relaxed) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwap64Barrier(
    old: i64,
    new: i64,
    value: *mut c_void,
) -> bool {
    unsafe { compare_and_swap64(old, new, value, Ordering::SeqCst) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwapInt(old: i32, new: i32, value: *mut c_void) -> bool {
    unsafe { OSAtomicCompareAndSwap32(old, new, value) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwapIntBarrier(
    old: i32,
    new: i32,
    value: *mut c_void,
) -> bool {
    unsafe { OSAtomicCompareAndSwap32Barrier(old, new, value) }
}

#[inline]
unsafe fn compare_and_swap_ptr(
    old: *mut c_void,
    new: *mut c_void,
    value: *mut c_void,
    ordering: Ordering,
) -> bool {
    let failure = match ordering {
        Ordering::SeqCst => Ordering::SeqCst,
        _ => Ordering::Relaxed,
    };

    unsafe { atomic_ptr(value) }
        .compare_exchange(old, new, ordering, failure)
        .is_ok()
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwapPtr(
    old: *mut c_void,
    new: *mut c_void,
    value: *mut c_void,
) -> bool {
    unsafe { compare_and_swap_ptr(old, new, value, Ordering::Relaxed) }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicCompareAndSwapPtrBarrier(
    old: *mut c_void,
    new: *mut c_void,
    value: *mut c_void,
) -> bool {
    unsafe { compare_and_swap_ptr(old, new, value, Ordering::SeqCst) }
}

#[allow(non_snake_case)]
pub extern "C" fn OSMemoryBarrier() {
    fence(Ordering::SeqCst);
}

/// OSSpinLock
///
/// Darwin defines OSSpinLock as an int32_t.
///
/// 0       => unlocked
/// nonzero => locked
///
/// Apple explicitly documents only the zero/nonzero distinction, so using 1 as
/// the locked representation is sufficient.
#[allow(non_snake_case)]
pub unsafe extern "C" fn OSSpinLockTry(lock: *mut c_void) -> bool {
    unsafe { atomic_i32(lock) }
        .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
        .is_ok()
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSSpinLockLock(lock: *mut c_void) {
    let lock = unsafe { atomic_i32(lock) };

    // Do a normal CAS first. After contention is observed, spin mostly on
    // relaxed loads so we don't continuously issue expensive cache-line
    // ownership requests.
    loop {
        if lock
            .compare_exchange_weak(0, 1, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return;
        }

        while lock.load(Ordering::Relaxed) != 0 {
            spin_loop();
        }
    }
}

#[allow(non_snake_case)]
pub unsafe extern "C" fn OSSpinLockUnlock(lock: *mut c_void) {
    unsafe { atomic_i32(lock) }.store(0, Ordering::Release);
}

/// `OSQueueHead`, from Darwin's `<libkern/OSAtomicQueue.h>`: the head of a
/// lock-free LIFO stack. `opaque1` is the current top node and `opaque2` a live
/// count of nodes on the stack.
#[repr(C)]
pub struct OSQueueHead {
    pub opaque1: *mut c_void,
    pub opaque2: isize,
}

#[inline]
unsafe fn queue_top<'a>(list: *mut OSQueueHead) -> &'a AtomicPtr<c_void> {
    // SAFETY: `list` is a live `OSQueueHead` for `'a`; `opaque1` is its
    // pointer-sized top-of-stack storage.
    unsafe { AtomicPtr::from_ptr(std::ptr::addr_of_mut!((*list).opaque1)) }
}

#[inline]
unsafe fn queue_count<'a>(list: *mut OSQueueHead) -> &'a AtomicIsize {
    // SAFETY: same storage argument, for the `long` count.
    unsafe { AtomicIsize::from_ptr(std::ptr::addr_of_mut!((*list).opaque2)) }
}

// FIXME (ACCURACY): striped locks, not lock-free; a popped node can be
// freed or reused immediately, so even reading its link needs protection.
fn queue_lock(list: *mut OSQueueHead) -> Option<std::sync::MutexGuard<'static, ()>> {
    use std::sync::Mutex;
    const SHARDS: usize = 64;
    static LOCKS: [Mutex<()>; SHARDS] = [const { Mutex::new(()) }; SHARDS];
    if list.is_null() || !list.is_aligned() {
        return None;
    }
    let index = (list.addr() / size_of::<OSQueueHead>()) % SHARDS;
    Some(LOCKS[index].lock().unwrap_or_else(|e| e.into_inner()))
}

fn queue_link(node: *mut c_void, offset: usize) -> Option<*mut *mut c_void> {
    if node.is_null() || !offset.is_multiple_of(align_of::<*mut c_void>()) {
        return None;
    }
    let end = offset.checked_add(size_of::<*mut c_void>())?;
    if end > isize::MAX as usize || node.addr().checked_add(end).is_none() {
        return None;
    }
    let link = node.wrapping_byte_add(offset).cast::<*mut c_void>();
    link.is_aligned().then_some(link)
}

/// `new` must stay live with a writable link at `offset` until popped.
#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicEnqueue(list: *mut OSQueueHead, new: *mut c_void, offset: usize) {
    let Some(_guard) = queue_lock(list) else {
        return;
    };
    let Some(link) = queue_link(new, offset) else {
        return;
    };
    // SAFETY: the caller owns the node and the lock protects the live head.
    unsafe {
        let top = queue_top(list);
        link.write(top.load(Ordering::Relaxed));
        top.store(new, Ordering::Release);
        queue_count(list).fetch_add(1, Ordering::Relaxed);
    }
}

/// The caller must use the same link offset as for enqueue.
#[allow(non_snake_case)]
pub unsafe extern "C" fn OSAtomicDequeue(list: *mut OSQueueHead, offset: usize) -> *mut c_void {
    let Some(_guard) = queue_lock(list) else {
        return std::ptr::null_mut();
    };
    // SAFETY: the lock keeps the node on the live queue until its link is read.
    unsafe {
        let top = queue_top(list);
        let head = top.load(Ordering::Acquire);
        let Some(link) = queue_link(head, offset) else {
            return std::ptr::null_mut();
        };
        top.store(link.read(), Ordering::Release);
        queue_count(list).fetch_sub(1, Ordering::Relaxed);
        head
    }
}

exports::exports! {
    functions in crate::library::SYSTEM_PLATFORM {
        "OSAtomicAdd32" => OSAtomicAdd32,
        "OSAtomicAdd32Barrier" => OSAtomicAdd32Barrier,
        "OSAtomicIncrement32Barrier" => OSAtomicIncrement32Barrier,
        "OSAtomicDecrement32Barrier" => OSAtomicDecrement32Barrier,
        "OSAtomicAdd64" => OSAtomicAdd64,
        "OSAtomicAdd64Barrier" => OSAtomicAdd64Barrier,
        "OSAtomicCompareAndSwap32" => OSAtomicCompareAndSwap32,
        "OSAtomicCompareAndSwap32Barrier" => OSAtomicCompareAndSwap32Barrier,
        "OSAtomicCompareAndSwap64" => OSAtomicCompareAndSwap64,
        "OSAtomicCompareAndSwap64Barrier" => OSAtomicCompareAndSwap64Barrier,
        "OSAtomicCompareAndSwapInt" => OSAtomicCompareAndSwapInt,
        "OSAtomicCompareAndSwapIntBarrier" => OSAtomicCompareAndSwapIntBarrier,
        "OSAtomicCompareAndSwapPtr" => OSAtomicCompareAndSwapPtr,
        "OSAtomicCompareAndSwapPtrBarrier" => OSAtomicCompareAndSwapPtrBarrier,
        "OSMemoryBarrier" => OSMemoryBarrier,
        "OSSpinLockLock" => OSSpinLockLock,
        "OSSpinLockTry" => OSSpinLockTry,
        "OSSpinLockUnlock" => OSSpinLockUnlock,
        "OSAtomicEnqueue" => OSAtomicEnqueue,
        "OSAtomicDequeue" => OSAtomicDequeue,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(C)]
    struct Node {
        next: *mut Node,
        value: u32,
    }

    #[test]
    fn a_lifo_round_trips_in_last_in_first_out_order() {
        let mut head = OSQueueHead {
            opaque1: std::ptr::null_mut(),
            opaque2: 0,
        };
        let mut a = Node {
            next: std::ptr::null_mut(),
            value: 1,
        };
        let mut b = Node {
            next: std::ptr::null_mut(),
            value: 2,
        };
        let mut c = Node {
            next: std::ptr::null_mut(),
            value: 3,
        };
        let offset = std::mem::offset_of!(Node, next);
        // SAFETY: live nodes, and `offset` names their `next` field.
        unsafe {
            OSAtomicEnqueue(&mut head, (&raw mut a).cast::<c_void>(), offset);
            OSAtomicEnqueue(&mut head, (&raw mut b).cast::<c_void>(), offset);
            OSAtomicEnqueue(&mut head, (&raw mut c).cast::<c_void>(), offset);
            for expected in [3, 2, 1] {
                let node = OSAtomicDequeue(&mut head, offset).cast::<Node>();
                assert!(!node.is_null());
                assert_eq!((*node).value, expected);
            }
            assert!(OSAtomicDequeue(&mut head, offset).is_null());
        }
        assert_eq!(head.opaque2, 0);
    }

    #[test]
    fn a_null_list_is_a_no_op_and_dequeues_null() {
        // SAFETY: nulls, never dereferenced.
        unsafe {
            OSAtomicEnqueue(std::ptr::null_mut(), std::ptr::null_mut(), 0);
            assert!(OSAtomicDequeue(std::ptr::null_mut(), 0).is_null());
        }
    }

    #[test]
    fn a_nonzero_link_offset_preserves_the_payload_and_rejects_bad_offsets() {
        #[repr(C)]
        struct Item {
            payload: usize,
            link: *mut c_void,
        }
        let mut item = Item {
            payload: 42,
            link: std::ptr::null_mut(),
        };
        let ptr = (&raw mut item).cast();
        let mut head = OSQueueHead {
            opaque1: std::ptr::null_mut(),
            opaque2: 0,
        };
        let offset = std::mem::offset_of!(Item, link);
        // SAFETY: invalid offsets are refused before accessing the item.
        unsafe {
            OSAtomicEnqueue(&mut head, std::ptr::null_mut(), offset);
            OSAtomicEnqueue(&mut head, ptr, 1);
            OSAtomicEnqueue(&mut head, ptr, usize::MAX - offset + 1);
            assert_eq!(head.opaque2, 0);
            OSAtomicEnqueue(&mut head, ptr, offset);
            assert!(OSAtomicDequeue(&mut head, 1).is_null());
            assert_eq!(OSAtomicDequeue(&mut head, offset), ptr);
        }
        assert_eq!(item.payload, 42);
        assert_eq!(head.opaque2, 0);
    }

    #[test]
    fn concurrent_pops_can_immediately_reuse_the_nodes() {
        const THREADS: usize = 6;
        const ROUNDS: u32 = 2000;
        let mut head = OSQueueHead {
            opaque1: std::ptr::null_mut(),
            opaque2: 0,
        };
        let address = (&raw mut head) as usize;
        let start = std::sync::Barrier::new(THREADS);
        std::thread::scope(|scope| {
            for _ in 0..THREADS {
                let start = &start;
                scope.spawn(move || {
                    let list = address as *mut OSQueueHead;
                    let node = Box::into_raw(Box::new(Node {
                        next: std::ptr::null_mut(),
                        value: 0,
                    }));
                    // SAFETY: only the thread that popped a node can access it.
                    unsafe {
                        OSAtomicEnqueue(list, node.cast(), 0);
                        start.wait();
                        for _ in 0..ROUNDS {
                            let node = OSAtomicDequeue(list, 0).cast::<Node>();
                            assert!(!node.is_null());
                            (*node).value += 1;
                            OSAtomicEnqueue(list, node.cast(), 0);
                        }
                    }
                });
            }
        });
        let mut total = 0;
        assert_eq!(head.opaque2, THREADS as isize);
        for _ in 0..THREADS {
            // SAFETY: each box was transferred into the queue once.
            let node = unsafe { OSAtomicDequeue(&mut head, 0) }.cast::<Node>();
            assert!(!node.is_null());
            total += unsafe { Box::from_raw(node) }.value;
        }
        assert!(head.opaque1.is_null());
        assert_eq!(total, THREADS as u32 * ROUNDS);
    }

    #[test]
    fn concurrent_enqueues_are_all_dequeued_exactly_once() {
        const THREADS: usize = 4;
        const PER_THREAD: usize = 1000;
        let total = THREADS * PER_THREAD;
        // Pre-allocate every node and keep them alive: no node is freed while
        // another thread may still hold a pointer to it.
        let mut nodes: Vec<Box<Node>> = (0..total)
            .map(|value| {
                Box::new(Node {
                    next: std::ptr::null_mut(),
                    value: value as u32,
                })
            })
            .collect();
        let addresses: Vec<usize> = nodes
            .iter_mut()
            .map(|node| std::ptr::from_mut(&mut **node) as usize)
            .collect();
        let offset = std::mem::offset_of!(Node, next);
        let mut head = OSQueueHead {
            opaque1: std::ptr::null_mut(),
            opaque2: 0,
        };
        let head_address = std::ptr::from_mut(&mut head) as usize;
        std::thread::scope(|scope| {
            for thread in 0..THREADS {
                let chunk = &addresses[thread * PER_THREAD..(thread + 1) * PER_THREAD];
                scope.spawn(move || {
                    let list = head_address as *mut OSQueueHead;
                    for &node in chunk {
                        // SAFETY: each thread owns a disjoint chunk of live
                        // nodes, and `list` outlives the scope.
                        unsafe { OSAtomicEnqueue(list, node as *mut c_void, offset) };
                    }
                });
            }
        });
        let mut seen = vec![false; total];
        for _ in 0..total {
            // SAFETY: the queue holds only the nodes allocated above.
            let node = unsafe { OSAtomicDequeue(&mut head, offset) }.cast::<Node>();
            assert!(!node.is_null());
            let value = unsafe { (*node).value } as usize;
            assert!(!seen[value], "node {value} was dequeued twice");
            seen[value] = true;
        }
        // SAFETY: an emptied queue.
        assert!(unsafe { OSAtomicDequeue(&mut head, offset) }.is_null());
        assert!(seen.iter().all(|&found| found));
        assert_eq!(head.opaque2, 0);
    }
}
