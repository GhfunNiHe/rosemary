use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{LazyLock, Mutex, MutexGuard, OnceLock, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::address::AddressMap;
use crate::object::Id;

const SHARDS: usize = 64;

/// The extra-reference count of an object whose last release has happened.
///
/// Set before `-dealloc` runs and never left: nothing may retain the object
/// again, and a weak load racing the release sees it and answers nil.
///
/// Lock order is `WEAK` then `COUNTS`; neither is held across `-dealloc`.
const DEALLOCATING: usize = usize::MAX;

/// The largest extra-reference count a retain may produce. Kept one below
/// [`DEALLOCATING`] so that incrementing it never writes the sentinel.
const MAX_EXTRA_COUNT: usize = DEALLOCATING - 1;

static COUNTS: [Mutex<AddressMap<usize>>; SHARDS] =
    [const { Mutex::new(HashMap::with_hasher(std::hash::BuildHasherDefault::new())) }; SHARDS];

fn counts(object: Id) -> MutexGuard<'static, AddressMap<usize>> {
    let shard = (crate::address::mix(object as u64) >> 58) as usize % SHARDS;
    COUNTS[shard].lock().unwrap_or_else(|e| e.into_inner())
}

/// How an `OS_object` counts references: `(retain, release, count)`.
///
/// A dispatch object keeps its count in its own header, where `dispatch_retain`
/// reads it. Counting ARC's references here instead would split one object's
/// count in two, and a release that finds nothing here frees the object - even
/// the main queue, which must outlive the process.
pub struct OsObjectRefcount {
    pub retain: fn(Id),
    /// Retain unless the last release has already run, as a dying object's
    /// count must never go back up. Unsafe because it reads the object's own
    /// header, which may be gone.
    pub try_retain: unsafe fn(Id) -> bool,
    pub release: fn(Id),
    pub count: fn(Id) -> usize,
}

static OS_OBJECT_REFCOUNT: OnceLock<OsObjectRefcount> = OnceLock::new();

/// Install the refcount `OS_object`s use. The first installation wins.
pub fn set_os_object_refcount(refcount: OsObjectRefcount) {
    let _ = OS_OBJECT_REFCOUNT.set(refcount);
}

/// The refcount `object` uses, if it is an `OS_object`.
fn os_object_refcount(object: Id) -> Option<&'static OsObjectRefcount> {
    let refcount = OS_OBJECT_REFCOUNT.get()?;
    // SAFETY: a live object, whose first word is the `isa`.
    let class = unsafe { crate::object::class_of(object) }?;
    class.is_os_object().then_some(refcount)
}

/// The word `object` keeps its extra references in, if its class counts
/// inline. See [`crate::class::Class::count_inline`].
#[inline]
fn inline_count<'a>(object: Id) -> Option<&'a AtomicUsize> {
    // SAFETY: a live object, whose first word is the `isa`.
    let class = unsafe { crate::object::class_of(object) }?;
    inline_count_in(object, class)
}

/// [`inline_count`], for `object` as an instance of `class`.
#[inline]
fn inline_count_in<'a>(object: Id, class: &crate::class::Class) -> Option<&'a AtomicUsize> {
    let offset = class.inline_count_offset()?;
    // SAFETY: `count_inline`'s contract: the instance is at least `offset`
    // plus one word long, and the word is aligned because the instance size
    // is a whole number of words.
    Some(unsafe { &*((object as *mut u8).add(offset) as *const AtomicUsize) })
}

/// Add a reference to an object counted in `word`. A deallocating object
/// ignores it, as the table does, so its sentinel survives.
#[inline]
fn retain_inline(object: Id, word: &AtomicUsize) {
    if !try_retain_word(word)
        && word.load(Ordering::Relaxed) != DEALLOCATING
        && crate::debug::enabled()
    {
        crate::fail!("objc debug: retain count overflow for {object:p}");
    }
}

/// Acquire a reference from a non-owning registry. The last release takes the
/// extra-reference count from zero to [`DEALLOCATING`].
///
/// # Safety
/// The caller keeps the inline-counted object's storage allocated and its
/// class stable through this call, even if deallocation has already begun.
pub unsafe fn try_retain_inline(object: Id) -> bool {
    inline_count(object).is_some_and(try_retain_word)
}

/// Add a reference to an object counted in `word`, unless it is deallocating.
#[inline]
fn try_retain_word(word: &AtomicUsize) -> bool {
    // Cap at `MAX_EXTRA_COUNT`: incrementing it must never reach `DEALLOCATING`.
    word.try_update(Ordering::Relaxed, Ordering::Relaxed, |n| {
        (n < MAX_EXTRA_COUNT).then(|| n + 1)
    })
    .is_ok()
}

/// Drop a reference from an object counted in `word`, saying whether it was
/// the last. Zero extra references is a count of one, as in the table.
///
/// The last release leaves [`DEALLOCATING`] in the word, which is what makes
/// the transition atomic with respect to [`try_retain_word`].
#[inline]
fn release_inline(word: &AtomicUsize) -> bool {
    // The sentinel is never decremented: a second release racing the last one
    // finds it and does nothing, so the sentinel cannot wrap into a count.
    let last = match word.try_update(Ordering::Release, Ordering::Relaxed, |n| match n {
        0 => Some(DEALLOCATING),
        n if n == DEALLOCATING => None,
        n => Some(n - 1),
    }) {
        Ok(previous) => previous == 0,
        Err(_) => return false,
    };
    if !last {
        return false;
    }
    // Everything every other owner did happens before the deallocation.
    std::sync::atomic::fence(Ordering::Acquire);
    word.store(DEALLOCATING, Ordering::Relaxed);
    true
}

/// Carry `object`'s extra references from where `from` counts them to where
/// `to` does, for an object whose class is being replaced.
///
/// A subclass counts where its superclass does, so the swaps KVO and the like
/// make move nothing. Between a class counted inline and one counted in the
/// table, a retain on another thread while the class changes can be lost;
/// nothing does that to an object other threads are using.
pub(crate) fn move_count(
    object: Id,
    from: Option<&'static crate::class::Class>,
    to: &'static crate::class::Class,
) {
    let from_offset = from.and_then(|class| class.inline_count_offset());
    if from_offset == to.inline_count_offset() {
        return;
    }
    // A deallocating object keeps its sentinel across the move, so a class
    // change inside `-dealloc` never resurrects it.
    let extra = match from.and_then(|class| inline_count_in(object, class)) {
        Some(word) => word.swap(0, Ordering::AcqRel),
        None => counts(object).remove(&(object as usize)).unwrap_or(0),
    };
    match inline_count_in(object, to) {
        Some(word) => word.store(extra, Ordering::Release),
        None if extra > 0 => {
            counts(object).insert(object as usize, extra);
        }
        None => {}
    }
}

/// Start a fresh copy of an inline-counted object at one reference: the
/// bytes it was copied from carried the original's count.
pub(crate) fn reset_inline_count(object: Id) {
    if let Some(word) = inline_count(object) {
        word.store(0, Ordering::Release);
    }
}

/// Add a reference. Returns `object`, as `objc_retain` does.
pub fn retain(object: Id) -> Id {
    if object.is_null() {
        return object;
    }
    crate::debug::validate(object, "retain");
    if crate::class::is_known(object as *const crate::class::Class) {
        return object;
    }
    // A block counts its own references, in its `flags` word: see
    // `crate::block`. Retaining one here would leave the count in the block
    // untouched and a stack block on the stack.
    // SAFETY: a live object, whose first word is the `isa`.
    if unsafe { crate::block::is_block(object) } {
        return crate::block::copy(object);
    }
    if let Some(word) = inline_count(object) {
        retain_inline(object, word);
        return object;
    }
    if let Some(refcount) = os_object_refcount(object) {
        (refcount.retain)(object);
        return object;
    }
    // A deallocating object ignores the retain, as it will ignore its release.
    retain_counted(object);
    object
}

/// Add a reference to `object` if it is still live, returning the retained
/// pointer (which may differ for a stack block copied to the heap), or `None`
/// if `object` is already deallocating.
///
/// # Safety
/// `object` must be null or point to readable object or block storage that
/// remains allocated for the duration of this call.
pub unsafe fn retain_if_alive(object: Id) -> Option<Id> {
    if object.is_null() {
        return Some(object);
    }
    crate::debug::validate(object, "retain_if_alive");
    if crate::class::is_known(object as *const crate::class::Class) {
        return Some(object);
    }
    // SAFETY: a live or deallocating object, whose first word is the `isa`.
    if unsafe { crate::block::is_block(object) } {
        // SAFETY: `object` is a block literal whose header remains readable.
        return unsafe { crate::block::copy_if_alive(object) };
    }
    if let Some(word) = inline_count(object) {
        return try_retain_word(word).then_some(object);
    }
    if let Some(refcount) = os_object_refcount(object) {
        // SAFETY: `object`'s storage stays readable and allocated for this call,
        // which is what the installed refcount's `try_retain` requires.
        return unsafe { (refcount.try_retain)(object) }.then_some(object);
    }
    retain_counted(object).then_some(object)
}

/// Add a reference to an object counted in the table, unless it is
/// deallocating.
fn retain_counted(object: Id) -> bool {
    let mut map = counts(object);
    let extra = map.entry(object as usize).or_insert(0);
    if *extra == DEALLOCATING {
        return false;
    }
    if *extra == MAX_EXTRA_COUNT {
        if crate::debug::enabled() {
            crate::fail!("objc debug: retain count overflow for {object:p}");
        }
        return false;
    }
    *extra += 1;
    true
}

/// Add a reference to `object` unless its last release has happened.
///
/// For a caller holding no reference of its own, such as a weak load: it must
/// keep `object`'s storage allocated, as the weak table does until
/// `clear_weak_references`. Does not check `object` as live: it may be dying.
pub fn try_retain(object: Id) -> bool {
    if object.is_null() || crate::class::is_known(object as *const crate::class::Class) {
        return true;
    }
    // SAFETY: a live or deallocating object; see [`retain`].
    if unsafe { crate::block::is_block(object) } {
        // A block counts its own references, and a dying one refuses them.
        return unsafe { crate::block::try_retain(object) };
    }
    if let Some(word) = inline_count(object) {
        return try_retain_word(word);
    }
    if os_object_refcount(object).is_some() {
        // FIXME (ACCURACY): an `OS_object` keeps its count in its own header,
        // where its release never clears weak slots, so a weak load must not
        // hand one out: `init_weak` and `store_weak` refuse them.
        return false;
    }
    retain_counted(object)
}

/// Whether `object`'s last release has happened.
fn is_deallocating(object: Id) -> bool {
    if object.is_null() || crate::class::is_known(object as *const crate::class::Class) {
        return false;
    }
    // SAFETY: see [`try_retain`].
    if unsafe { crate::block::is_block(object) } {
        return unsafe { crate::block::is_deallocating(object) };
    }
    if let Some(word) = inline_count(object) {
        return word.load(Ordering::Acquire) == DEALLOCATING;
    }
    if os_object_refcount(object).is_some() {
        return false;
    }
    counts(object).get(&(object as usize)) == Some(&DEALLOCATING)
}

/// Pin `object` for the life of the process: no number of releases frees it.
///
/// For singletons a guest is handed unowned and may over-release. Blocks and
/// `OS_object`s keep their counts elsewhere, where a pin here would not reach.
pub fn make_immortal(object: Id) {
    if object.is_null() || crate::class::is_known(object as *const crate::class::Class) {
        return;
    }
    // SAFETY: a live object; see [`retain`].
    if unsafe { crate::block::is_block(object) } || os_object_refcount(object).is_some() {
        crate::fail!("make_immortal: {object:p} does not use this runtime's refcount");
    }
    if let Some(word) = inline_count(object) {
        word.store(usize::MAX / 2, Ordering::Release);
        return;
    }
    counts(object).insert(object as usize, usize::MAX / 2);
}

/// Drop a reference, deallocating at zero.
///
/// Deallocation is `-dealloc` if the class implements it, and a plain `free`
/// otherwise - the same order Apple's runtime uses, and the reason a class that
/// owns memory gets a chance to give it back.
pub fn release(object: Id) {
    if object.is_null() {
        return;
    }
    crate::debug::validate(object, "release");
    if crate::class::is_known(object as *const crate::class::Class) {
        return;
    }
    // SAFETY: a live object; see [`retain`].
    if unsafe { crate::block::is_block(object) } {
        return crate::block::release(object);
    }
    if let Some(word) = inline_count(object) {
        if release_inline(word) {
            deallocate(object);
        }
        return;
    }
    if let Some(refcount) = os_object_refcount(object) {
        return (refcount.release)(object);
    }
    {
        let mut map = counts(object);
        // An entry at zero is a count of one, kept so that an object retained
        // and released over and over is not inserted and removed each time.
        // The last release leaves the sentinel behind, under the lock and
        // before `-dealloc`, until `forget_count` frees the address.
        match map.get_mut(&(object as usize)) {
            Some(extra) if *extra == DEALLOCATING => return,
            Some(extra) if *extra > 0 => {
                *extra -= 1;
                return;
            }
            Some(extra) => *extra = DEALLOCATING,
            None => {
                map.insert(object as usize, DEALLOCATING);
            }
        }
    }
    deallocate(object);
}

/// The current reference count, as `-retainCount` reports it.
pub fn retain_count(object: Id) -> usize {
    if object.is_null() {
        return 0;
    }
    crate::debug::validate(object, "retainCount");
    if crate::class::is_known(object as *const crate::class::Class) {
        return usize::MAX;
    }
    if let Some(refcount) = os_object_refcount(object) {
        return (refcount.count)(object);
    }
    let extra = match inline_count(object) {
        Some(word) => word.load(Ordering::Acquire),
        None => counts(object).get(&(object as usize)).copied().unwrap_or(0),
    };
    match extra {
        DEALLOCATING => 0,
        extra => 1 + extra,
    }
}

/// Drop `object`'s entry, which an entry at zero or the deallocating sentinel
/// outlives every reference to, before its memory is reused for another
/// object.
pub(crate) fn forget_count(object: Id) {
    // An inline count goes with the memory it lives in.
    if inline_count(object).is_some() {
        return;
    }
    counts(object).remove(&(object as usize));
}

/// Send `-dealloc` if there is one, then give the memory back.
fn deallocate(object: Id) {
    crate::debug::begin_deallocation(object);
    clear_weak_references(object);
    let dealloc = crate::sel::get("dealloc");
    // SAFETY: `object` is an object this runtime allocated.
    if let Some(class) = unsafe { crate::object::class_of(object) }
        && let Some(method) = class.method(dealloc)
    {
        let imp = method.implementation();
        // SAFETY: `-dealloc` is `void (*)(id, SEL)` in every Objective-C there
        // has ever been.
        let f: unsafe extern "C" fn(Id, crate::sel::Sel) = unsafe { std::mem::transmute(imp) };
        // SAFETY: as above. An override is expected to end by calling super's,
        // and `NSObject`'s is what frees.
        unsafe { f(object, dealloc) };
        crate::debug::require_finalized(object);
        return;
    }
    // SAFETY: nothing holds a reference; see `release`.
    unsafe { crate::object::dispose_instance(object) };
}

/// Distinguishes sends from a sender during one `-dealloc`. Values are keyed by
/// address and dropped when the instance's storage is freed.
static NEXT_DYING_ID: AtomicU64 = AtomicU64::new(1);
static DYING_ID_COUNT: AtomicUsize = AtomicUsize::new(0);
static DYING_IDS: LazyLock<Mutex<AddressMap<u64>>> =
    LazyLock::new(|| Mutex::new(HashMap::with_hasher(std::hash::BuildHasherDefault::new())));

/// The identity of `object` while it is in `-dealloc`, stable through
/// `.cxx_destruct` and block disposal so sends racing reuse one key, and fresh
/// once the storage is freed so a reused address never inherits an old identity.
pub fn dying_id(object: Id) -> u64 {
    let mut ids = DYING_IDS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&id) = ids.get(&(object as usize)) {
        return id;
    }
    DYING_ID_COUNT.fetch_add(1, Ordering::Relaxed);
    let id = NEXT_DYING_ID.fetch_add(1, Ordering::Relaxed);
    ids.insert(object as usize, id);
    id
}

/// Drop `object`'s dying identity once `.cxx_destruct` and the dispose helpers
/// have run, before its storage is reused. The count is a fast path so objects
/// freed without ever being a dying sender skip the lock.
pub(crate) fn clear_dying_id(object: Id) {
    if DYING_ID_COUNT.load(Ordering::Acquire) == 0 {
        return;
    }
    let mut ids = DYING_IDS.lock().unwrap_or_else(|e| e.into_inner());
    if ids.remove(&(object as usize)).is_some() {
        DYING_ID_COUNT.fetch_sub(1, Ordering::Release);
    }
}

/// Free an object whose `-dealloc` chain has finished. `NSObject`'s `-dealloc`.
pub fn finalize(object: Id) {
    // `dispose_instance` runs `.cxx_destruct` and removes associations, so the
    // dying identity has to outlive this call until `free_instance`.
    // SAFETY: reached only from the end of a `-dealloc` chain.
    unsafe { crate::object::dispose_instance(object) }
}

thread_local! {
    /// The autorelease stack for this thread: one `Vec` of objects per pool.
    static POOLS: std::cell::RefCell<Vec<Pool>> = const { std::cell::RefCell::new(Vec::new()) };
}

struct Pool {
    token: *mut c_void,
    objects: Vec<Id>,
}

/// The sentinel `objc_autoreleasePoolPop` is given back.
///
/// The depth of the pool that was pushed, plus one so it is never null. Apple
/// returns an interior pointer; nothing may read it either way.
/// The token of a pool pushed after this thread's pools were destroyed: a
/// destructor running at thread exit gets one, and popping it does nothing.
/// No real token is this value.
const DEAD_POOL: *mut c_void = usize::MAX as *mut c_void;

pub fn pool_push() -> *mut c_void {
    crate::api::handoff::flush();
    POOLS
        .try_with(|pools| {
            let mut pools = pools.borrow_mut();
            let token = if crate::debug::enabled() {
                crate::debug::new_pool(thread_id())
            } else {
                (pools.len() + 1) as *mut c_void
            };
            pools.push(Pool {
                token,
                objects: Vec::new(),
            });
            token
        })
        .unwrap_or(DEAD_POOL)
}

/// Release everything added since the matching [`pool_push`].
///
/// Pools nest, so a token naming an outer pool pops the inner ones too - which
/// is what happens when a `@autoreleasepool` unwinds past one.
pub fn pool_pop(token: *mut c_void) {
    crate::api::handoff::flush();
    if token == DEAD_POOL {
        return;
    }
    if crate::debug::enabled() {
        let Ok(found) =
            POOLS.try_with(|pools| pools.borrow().iter().any(|pool| pool.token == token))
        else {
            return;
        };
        crate::debug::validate_pool(token, thread_id());
        if !found {
            crate::fail!(
                "objc debug: autorelease pool token {token:p} is not on this thread's stack"
            );
        }
    }
    loop {
        let Ok(top) = POOLS.try_with(|pools| pools.borrow_mut().pop()) else {
            return;
        };
        let Some(pool) = top else {
            if crate::debug::enabled() {
                crate::fail!("objc debug: autorelease pool pop with an empty pool stack");
            }
            return;
        };
        for object in pool.objects {
            release(object);
        }
        if crate::debug::enabled() {
            crate::debug::pool_popped(pool.token);
        }
        if pool.token == token {
            return;
        }
    }
}

/// Hand `object` to the innermost pool. Returns `object`.
///
/// With no pool at all the object is leaked rather than released, and said so
/// once: releasing it here would be a use-after-free in the caller, which is
/// strictly worse than a leak.
pub fn autorelease(object: Id) -> Id {
    if object.is_null() {
        return object;
    }
    crate::debug::validate(object, "autorelease");
    let pushed = POOLS.try_with(|pools| match pools.borrow_mut().last_mut() {
        Some(pool) => pool.objects.push(object),
        None => no_pool(),
    });
    if pushed.is_err() {
        no_pool();
    }
    object
}

fn no_pool() {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SAID: AtomicBool = AtomicBool::new(false);
    if !SAID.swap(true, Ordering::Relaxed) {
        eprintln!("rosemary: objc: autorelease with no pool in place; leaking");
    }
}

/// A reference held across calls into the program, which may drop its own.
/// Unlike an autoreleased one it may be taken on an object in its `-dealloc`.
pub struct Held(Id);

impl Held {
    pub fn new(object: Id) -> Self {
        Self(retain(object))
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        release(self.0);
    }
}

/// Every live `__weak` slot, by the object it points at.
///
/// Every weak operation and the final release meet here. Slots are read and
/// written only under this lock, so `clear_weak_references` finishes with a
/// slot before its owner can free it. `COUNTS` may be taken under it, never
/// the reverse.
static WEAK: LazyLock<RwLock<WeakTable>> = LazyLock::new(|| RwLock::new(HashMap::new()));

type WeakTable = HashMap<usize, Vec<usize>>;

fn weak_read() -> RwLockReadGuard<'static, WeakTable> {
    WEAK.read().unwrap_or_else(|e| e.into_inner())
}

fn weak_write() -> RwLockWriteGuard<'static, WeakTable> {
    WEAK.write().unwrap_or_else(|e| e.into_inner())
}

/// Point `slot` at `object`, registering it to be zeroed on deallocation.
/// Answers nil, and stores it, for an object already deallocating.
pub fn store_weak(slot: *mut Id, object: Id) -> Id {
    reject_unsupported_weak_target(object);
    let mut table = weak_write();
    crate::debug::weak_store(slot, object);
    unregister_weak(&mut table, slot);
    bind_weak(&mut table, slot, object)
}

/// The object in `slot`, retained so the caller can use it, or nil if it is
/// gone or deallocating.
pub fn load_weak_retained(slot: *mut Id) -> Id {
    // Held through the retain: the object's storage outlives its entry here.
    let _table = weak_read();
    crate::debug::weak_load(slot, "objc_loadWeakRetained");
    // SAFETY: the caller owns `slot`, and writes to it are under the lock.
    let object = unsafe { *slot };
    match try_retain(object) {
        true => object,
        false => std::ptr::null_mut(),
    }
}

/// Unregister `slot` and clear it.
pub fn destroy_weak(slot: *mut Id) {
    let mut table = weak_write();
    crate::debug::weak_destroy(slot);
    unregister_weak(&mut table, slot);
}

/// Initialize uninitialized weak storage.
pub fn init_weak(slot: *mut Id, object: Id) -> Id {
    reject_unsupported_weak_target(object);
    let mut table = weak_write();
    crate::debug::weak_init(slot, object);
    bind_weak(&mut table, slot, object)
}

/// Reject targets whose lifetime this weak table cannot observe safely.
fn reject_unsupported_weak_target(object: Id) {
    if object.is_null() {
        return;
    }
    // SAFETY: callers pass a live object to weak initialization/storage.
    if unsafe { crate::block::is_block(object) } && !unsafe { crate::block::is_weak_target(object) }
    {
        crate::fail!("weak references to stack blocks are not supported");
    }
    if os_object_refcount(object).is_some() {
        crate::fail!("weak references to OS_object are not supported");
    }
}

/// Initialize `to` as a weak reference to what `from` holds, read under the
/// lock a concurrent deallocation clears it under.
pub fn copy_weak(to: *mut Id, from: *mut Id) -> Id {
    let mut table = weak_write();
    if to == from {
        // SAFETY: the caller owns the slot, and the write lock excludes
        // concurrent weak updates and final-release clearing.
        return unsafe { *from };
    }
    crate::debug::weak_load(from, "objc_copyWeak");
    // SAFETY: the caller owns `from`, and writes to it are under the lock.
    let object = unsafe { *from };
    crate::debug::weak_init(to, object);
    bind_weak(&mut table, to, object)
}

/// Move a weak reference while keeping both slots and the table synchronized.
pub fn move_weak(to: *mut Id, from: *mut Id) -> Id {
    let mut table = weak_write();
    if to == from {
        // SAFETY: the caller owns the slot, and the write lock excludes
        // concurrent weak updates and final-release clearing.
        return unsafe { *from };
    }
    crate::debug::weak_load(from, "objc_moveWeak");
    // SAFETY: the caller owns both slots, and writes to them are under the lock.
    let object = unsafe { *from };
    crate::debug::weak_destroy(from);
    unregister_weak(&mut table, from);
    crate::debug::weak_init(to, object);
    bind_weak(&mut table, to, object)
}

/// Read a weak slot while synchronized with stores and final release.
pub fn weak_address(slot: *mut Id) -> Id {
    load_weak_address(slot)
}

fn load_weak_address(slot: *mut Id) -> Id {
    let _table = weak_read();
    // SAFETY: the caller owns `slot`; all runtime accesses hold `WEAK`.
    unsafe { *slot }
}

/// Store `object` in `slot` and register it, or store nil for an object that
/// is deallocating. The caller holds `WEAK` for writing.
fn bind_weak(table: &mut WeakTable, slot: *mut Id, object: Id) -> Id {
    let object = match is_deallocating(object) {
        true => std::ptr::null_mut(),
        false => object,
    };
    // SAFETY: the caller owns `slot`, which is a word of its own storage.
    unsafe { *slot = object };
    if !object.is_null() {
        table
            .entry(object as usize)
            .or_default()
            .push(slot as usize);
    }
    object
}

/// Forget `slot`'s registration and zero it. The caller holds `WEAK` for
/// writing.
fn unregister_weak(table: &mut WeakTable, slot: *mut Id) {
    // SAFETY: the caller owns `slot`.
    let object = unsafe { *slot };
    if object.is_null() {
        return;
    }
    if let Some(slots) = table.get_mut(&(object as usize)) {
        slots.retain(|s| *s != slot as usize);
        if slots.is_empty() {
            table.remove(&(object as usize));
        }
    }
    // SAFETY: as above.
    unsafe { *slot = std::ptr::null_mut() };
}

/// Zero every weak slot that pointed at `object`.
///
/// Runs after the last release has marked `object` deallocating, so a slot
/// stored after this looks is refused, and before `-dealloc`, with `WEAK`
/// dropped.
pub(crate) fn clear_weak_references(object: Id) {
    // Asked under the shared lock first: nearly every object freed was never
    // pointed at weakly, and the exclusive lock would serialize every thread
    // freeing anything. A store either finished before this look, and is seen,
    // or takes the lock after it and sees the object deallocating.
    if !weak_read().contains_key(&(object as usize)) {
        return;
    }
    let mut table = weak_write();
    let Some(slots) = table.remove(&(object as usize)) else {
        return;
    };
    for slot in slots {
        // SAFETY: a slot registered and not yet destroyed: `destroy_weak`
        // takes the lock we hold, so its owner cannot have freed it. The
        // owner is about to read a pointer that would otherwise dangle.
        unsafe { *(slot as *mut Id) = std::ptr::null_mut() };
    }
}

/// One recursive lock per object, created on first use and never reclaimed.
static MONITORS: LazyLock<Mutex<HashMap<usize, &'static Monitor>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// A recursive mutex, which is what `@synchronized` needs and what a plain
/// `Mutex` is not: the same thread may enter twice.
struct Monitor {
    owner: Mutex<Option<(u64, usize)>>,
    condition: std::sync::Condvar,
}

fn monitor(object: Id) -> &'static Monitor {
    let mut guard = MONITORS.lock().unwrap_or_else(|e| e.into_inner());
    guard.entry(object as usize).or_insert_with(|| {
        Box::leak(Box::new(Monitor {
            owner: Mutex::new(None),
            condition: std::sync::Condvar::new(),
        }))
    })
}

fn thread_id() -> u64 {
    // A value unique to this thread for as long as it runs, which is all the
    // recursion check needs.
    thread_local! {
        static SLOT: u8 = const { 0 };
    }
    SLOT.with(|slot| slot as *const u8 as u64)
}

pub fn sync_enter(object: Id) {
    if object.is_null() {
        return;
    }
    crate::debug::validate(object, "objc_sync_enter");
    let monitor = monitor(object);
    let me = thread_id();
    let mut owner = monitor.owner.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        match *owner {
            Some((holder, ref mut depth)) if holder == me => {
                *depth += 1;
                return;
            }
            None => {
                *owner = Some((me, 1));
                return;
            }
            Some(_) => {
                owner = monitor
                    .condition
                    .wait(owner)
                    .unwrap_or_else(|e| e.into_inner());
            }
        }
    }
}

pub fn sync_exit(object: Id) {
    if object.is_null() {
        return;
    }
    crate::debug::validate(object, "objc_sync_exit");
    let monitor = monitor(object);
    let mut owner = monitor.owner.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((holder, ref mut depth)) = *owner
        && holder == thread_id()
    {
        *depth -= 1;
        if *depth == 0 {
            *owner = None;
            monitor.condition.notify_one();
        }
        return;
    }
    if crate::debug::enabled() {
        crate::fail!(
            "objc debug: objc_sync_exit({object:p}) without a matching enter on this thread"
        );
    }
}

/// `objc_setAssociatedObject`'s table: per object, its values by key, and
/// whether this table holds a reference to each.
///
/// Addresses rather than pointers, so the table is `Send` without an assertion
/// this crate would then have to justify.
static ASSOCIATIONS: LazyLock<RwLock<HashMap<usize, Associations>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

/// One object's associations: by key, the value and whether it is owned.
type Associations = HashMap<usize, (usize, bool)>;

/// Set once anything is associated, so the many objects freed in a program
/// that never associates anything skip the table.
static ANY_ASSOCIATED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// `objc_AssociationPolicy`.
pub const OBJC_ASSOCIATION_ASSIGN: usize = 0;
pub const OBJC_ASSOCIATION_RETAIN_NONATOMIC: usize = 1;
pub const OBJC_ASSOCIATION_COPY_NONATOMIC: usize = 3;
pub const OBJC_ASSOCIATION_RETAIN: usize = 0x301;
pub const OBJC_ASSOCIATION_COPY: usize = 0x303;

/// A policy's low byte: bit 0 retains, and `3` copies.
const POLICY_RETAIN: usize = 1;
const POLICY_COPY: usize = 3;

/// [`set_associated_with_policy`] with `OBJC_ASSOCIATION_ASSIGN`.
pub fn set_associated(object: Id, key: *const c_void, value: Id) {
    set_associated_with_policy(object, key, value, OBJC_ASSOCIATION_ASSIGN);
}

/// `objc_setAssociatedObject`: the table retains or copies `value` as
/// `policy` says, and lets go of what the key held before.
pub fn set_associated_with_policy(object: Id, key: *const c_void, value: Id, policy: usize) {
    crate::debug::validate(object, "objc_setAssociatedObject");
    crate::debug::validate(value, "objc_setAssociatedObject value");
    if object.is_null() {
        return;
    }
    let (value, owned) = match policy & 0xff {
        _ if value.is_null() => (value, false),
        POLICY_COPY => {
            // SAFETY: an object, sent `-copy`, which answers one it owns.
            let copy = unsafe {
                let f: unsafe extern "C" fn(Id, crate::sel::Sel) -> Id =
                    std::mem::transmute(crate::msg::entry());
                f(value, crate::sel::get("copy"))
            };
            (copy, true)
        }
        p if p & POLICY_RETAIN != 0 => (retain(value), true),
        _ => (value, false),
    };
    ANY_ASSOCIATED.store(true, std::sync::atomic::Ordering::Release);
    let previous = {
        let mut map = ASSOCIATIONS.write().unwrap_or_else(|e| e.into_inner());
        let entries = map.entry(object as usize).or_default();
        let previous = match value.is_null() {
            true => entries.remove(&(key as usize)),
            false => entries.insert(key as usize, (value as usize, owned)),
        };
        if entries.is_empty() {
            map.remove(&(object as usize));
        }
        previous
    };
    // Released with the table unlocked: a release can run a `-dealloc` that
    // associates or removes associations itself.
    if let Some((old, true)) = previous {
        release(old as Id);
    }
}

/// A plain word kept against `object` under `key`, dropped with the object's
/// associations. Not an object, so nothing is retained or validated; zero
/// removes it.
pub fn set_associated_word(object: Id, key: *const c_void, word: usize) {
    crate::debug::validate(object, "objc_setAssociatedObject");
    if object.is_null() {
        return;
    }
    ANY_ASSOCIATED.store(true, std::sync::atomic::Ordering::Release);
    let mut map = ASSOCIATIONS.write().unwrap_or_else(|e| e.into_inner());
    let entries = map.entry(object as usize).or_default();
    match word {
        0 => entries.remove(&(key as usize)),
        word => entries.insert(key as usize, (word, false)),
    };
    if entries.is_empty() {
        map.remove(&(object as usize));
    }
}

/// `objc_removeAssociatedObjects`, which an object's destruction also runs.
pub fn remove_associated(object: Id) {
    if !ANY_ASSOCIATED.load(std::sync::atomic::Ordering::Acquire) || object.is_null() {
        return;
    }
    // As for weak references: the shared lock answers the common case.
    if !ASSOCIATIONS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .contains_key(&(object as usize))
    {
        return;
    }
    let removed = ASSOCIATIONS
        .write()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(object as usize));
    for (value, owned) in removed
        .into_iter()
        .flat_map(|entries| entries.into_values())
    {
        if owned {
            release(value as Id);
        }
    }
}

pub fn associated(object: Id, key: *const c_void) -> Id {
    crate::debug::validate(object, "objc_getAssociatedObject");
    ASSOCIATIONS
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(object as usize))
        .and_then(|entries| entries.get(&(key as usize)))
        .map_or(std::ptr::null_mut(), |(v, _)| *v as Id)
}

#[cfg(test)]
mod lifetime_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static DEALLOCATED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn counting_dealloc(object: Id, _sel: crate::sel::Sel) {
        DEALLOCATED.fetch_add(1, Ordering::SeqCst);
        finalize(object);
    }

    /// An object retained and released back to one reference many times keeps
    /// its count, and is freed once, by the release which ends the last one.
    #[test]
    fn an_object_released_back_to_one_reference_is_freed_by_its_last_release() {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), c"RosemaryCountedDealloc", 0)
            .expect("an unused name");
        assert!(class.add_method(
            crate::sel::get("dealloc"),
            counting_dealloc as crate::class::Imp,
            c"v16@0:8",
        ));
        crate::class::register_pair(class);
        let object = crate::object::create_instance(class, 0);
        for _ in 0..3 {
            retain(object);
            retain(object);
            assert_eq!(retain_count(object), 3);
            release(object);
            release(object);
            assert_eq!(retain_count(object), 1);
        }
        assert_eq!(DEALLOCATED.load(Ordering::SeqCst), 0);
        release(object);
        assert_eq!(DEALLOCATED.load(Ordering::SeqCst), 1);
    }

    static INLINE_FREED: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn inline_dealloc(object: Id, _sel: crate::sel::Sel) {
        // SAFETY: the inline word lives until finalize, even on the last release.
        assert!(!unsafe { try_retain_inline(object) });
        // What posting a notification about the object does.
        for _ in 0..2 {
            retain(object);
            release(object);
        }
        INLINE_FREED.fetch_add(1, Ordering::SeqCst);
        finalize(object);
    }

    /// A class with two words past the `isa`: a payload and the count.
    fn two_word_class(name: &std::ffi::CStr, inline: bool) -> &'static crate::class::Class {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), name, 2 * size_of::<usize>())
            .expect("an unused name");
        assert!(class.add_method(
            crate::sel::get("dealloc"),
            inline_dealloc as crate::class::Imp,
            c"v16@0:8",
        ));
        if inline {
            class.count_inline();
        }
        crate::class::register_pair(class);
        class
    }

    /// An inline count lives in the instance, follows the object across a
    /// class change in both directions, starts a copy afresh, and frees at the
    /// last release.
    #[test]
    fn an_inline_count_lives_in_the_instance_and_frees_at_the_last_release() {
        let inline = two_word_class(c"RosemaryInlineCounted", true);
        let table = two_word_class(c"RosemaryTableCounted", false);
        let object = crate::object::create_instance(inline, 0);
        let word = inline_count(object).expect("counted inline");

        retain(object);
        // SAFETY: the caller holds the object alive.
        assert!(unsafe { try_retain_inline(object) });
        assert_eq!(word.load(Ordering::SeqCst), 2);
        assert_eq!(retain_count(object), 3);
        assert!(!counts(object).contains_key(&(object as usize)));

        // SAFETY: both classes have the same layout.
        unsafe { crate::object::set_class(object, table) };
        assert_eq!(retain_count(object), 3);
        assert_eq!(counts(object).get(&(object as usize)), Some(&2));
        // SAFETY: as above.
        unsafe { crate::object::set_class(object, inline) };
        assert_eq!(word.load(Ordering::SeqCst), 2);
        assert!(!counts(object).contains_key(&(object as usize)));

        // SAFETY: a live object of a registered class.
        let copy = unsafe { crate::api::object_copy(object, 0) };
        assert_eq!(retain_count(copy), 1);

        release(object);
        release(object);
        assert_eq!(INLINE_FREED.load(Ordering::SeqCst), 0);
        release(object);
        release(copy);
        assert_eq!(INLINE_FREED.load(Ordering::SeqCst), 2);
    }

    /// A subclass made after the class counts inline - as KVO makes one of a
    /// live object's class - counts in the same word, so swapping an object's
    /// class to it and back moves nothing.
    #[test]
    fn a_subclass_counts_in_its_superclass_word() {
        let inline = two_word_class(c"RosemaryInlineCountedBase", true);
        let subclass = crate::class::allocate_pair(Some(inline), c"RosemaryInlineCountedSub", 0)
            .expect("an unused name");
        crate::class::register_pair(subclass);
        assert_eq!(subclass.inline_count_offset(), inline.inline_count_offset());

        let object = crate::object::create_instance(inline, 0);
        let word = inline_count(object).expect("counted inline");
        retain(object);
        // SAFETY: a subclass adding no ivars has the same layout.
        unsafe { crate::object::set_class(object, subclass) };
        assert_eq!(word.load(Ordering::SeqCst), 1);
        assert_eq!(retain_count(object), 2);
        assert!(!counts(object).contains_key(&(object as usize)));
        // Not freed: `INLINE_FREED` belongs to the test above.
        release(object);
        assert_eq!(retain_count(object), 1);
    }

    static RETAIN_IF_ALIVE_DEALLOCS: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn retain_if_alive_dealloc(object: Id, _sel: crate::sel::Sel) {
        // SAFETY: `object` is this call's dying instance, still allocated.
        assert_eq!(unsafe { retain_if_alive(object) }, None);
        RETAIN_IF_ALIVE_DEALLOCS.fetch_add(1, Ordering::SeqCst);
        finalize(object);
    }

    #[test]
    fn retain_if_alive_retains_live_objects_and_rejects_deallocating() {
        crate::bootstrap();
        // SAFETY: null is allowed; every other `object` here is live.
        assert_eq!(
            unsafe { retain_if_alive(std::ptr::null_mut()) },
            Some(std::ptr::null_mut())
        );
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let before = RETAIN_IF_ALIVE_DEALLOCS.load(Ordering::SeqCst);
        for (name, inline) in [
            (c"RosemaryRetainIfAliveInline", true),
            (c"RosemaryRetainIfAliveTable", false),
        ] {
            let class = crate::class::allocate_pair(Some(nsobject), name, 2 * size_of::<usize>())
                .expect("an unused name");
            assert!(class.add_method(
                crate::sel::get("dealloc"),
                retain_if_alive_dealloc as crate::class::Imp,
                c"v16@0:8",
            ));
            if inline {
                class.count_inline();
            }
            crate::class::register_pair(class);
            let object = crate::object::create_instance(class, 0);
            // SAFETY: `object` was just created and is live here.
            assert_eq!(unsafe { retain_if_alive(object) }, Some(object));
            assert_eq!(retain_count(object), 2);
            release(object);
            assert_eq!(retain_count(object), 1);
            release(object);
        }
        assert_eq!(RETAIN_IF_ALIVE_DEALLOCS.load(Ordering::SeqCst), before + 2);
    }

    /// A dying sender keeps one identity for its whole `-dealloc`, and the same
    /// address gets a fresh one once `free_instance` releases it.
    #[test]
    fn dying_id_is_stable_through_dealloc_and_fresh_after_finalize() {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), c"RosemaryDyingId", 0)
            .expect("an unused name");
        crate::class::register_pair(class);
        let object = crate::object::create_instance(class, 0);
        let first = dying_id(object);
        assert_eq!(dying_id(object), first, "one -dealloc keeps one identity");
        finalize(object);
        let second = dying_id(object);
        assert_ne!(second, first, "a reused address gets a fresh identity");
        clear_dying_id(object);
    }

    thread_local! {
        static DYING_OBSERVATIONS: std::cell::RefCell<Vec<(&'static str, u64)>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn dying_id_dealloc(object: Id, _sel: crate::sel::Sel) {
        DYING_OBSERVATIONS.with(|o| o.borrow_mut().push(("dealloc", dying_id(object))));
        finalize(object);
    }

    unsafe extern "C" fn dying_id_destruct(object: Id, _sel: crate::sel::Sel) {
        DYING_OBSERVATIONS.with(|o| o.borrow_mut().push(("cxx_destruct", dying_id(object))));
    }

    /// `-dealloc` and `.cxx_destruct` see the same dying identity, which is
    /// cleared once `.cxx_destruct` and the association removal have finished.
    #[test]
    fn dying_id_is_stable_through_dealloc_and_cxx_destruct_then_cleared() {
        crate::bootstrap();
        DYING_OBSERVATIONS.with(|o| o.borrow_mut().clear());
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class =
            crate::class::allocate_pair(Some(nsobject), c"RosemaryDyingIdThroughDestruct", 0)
                .expect("an unused name");
        assert!(class.add_method(
            crate::sel::get("dealloc"),
            dying_id_dealloc as crate::class::Imp,
            c"v16@0:8",
        ));
        assert!(class.add_method(
            crate::sel::get(".cxx_destruct"),
            dying_id_destruct as crate::class::Imp,
            c"v16@0:8",
        ));
        crate::class::register_pair(class);
        let object = crate::object::create_instance(class, 0);
        release(object);

        let observations = DYING_OBSERVATIONS.with(|o| o.borrow().clone());
        assert_eq!(observations.len(), 2, "both hooks observed the dying id");
        assert_eq!(observations[0].0, "dealloc");
        assert_eq!(observations[1].0, "cxx_destruct");
        assert_eq!(
            observations[0].1, observations[1].1,
            "-dealloc and .cxx_destruct see the same identity"
        );
        assert!(
            !DYING_IDS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .contains_key(&(object as usize)),
            "the identity is cleared once the instance is freed"
        );
        let fresh = dying_id(object);
        assert_ne!(fresh, observations[0].1, "a reused address gets a fresh id");
        clear_dying_id(object);
    }
}

#[cfg(test)]
mod weak_race_tests {
    use super::*;
    use std::sync::Barrier;

    const LIVE: usize = 0x11fe;
    const DEAD: usize = 0xdead;
    const REUSED: usize = 0x5107;
    const ITERATIONS: usize = 300;
    const LOADERS: usize = 2;

    /// The word after the `isa`, which `-dealloc` poisons before it frees.
    fn payload<'a>(object: Id) -> &'a AtomicUsize {
        // SAFETY: the test classes have two words after the `isa`, and the
        // caller keeps `object` allocated.
        unsafe { &*((object as *mut u8).add(size_of::<usize>()) as *const AtomicUsize) }
    }

    unsafe extern "C" fn race_dealloc(object: Id, _sel: crate::sel::Sel) {
        // A dying object refuses every new reference, weak or strong.
        let mut slot: Id = std::ptr::null_mut();
        assert!(store_weak(&mut slot, object).is_null());
        assert!(slot.is_null());
        assert!(!try_retain(object));
        assert_eq!(retain_count(object), 0);
        destroy_weak(&mut slot);
        payload(object).store(DEAD, Ordering::SeqCst);
        finalize(object);
    }

    /// A class with a payload word and a count word, counted inline or not.
    fn race_class(name: &std::ffi::CStr, inline: bool) -> &'static crate::class::Class {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), name, 2 * size_of::<usize>())
            .expect("an unused name");
        assert!(class.add_method(
            crate::sel::get("dealloc"),
            race_dealloc as crate::class::Imp,
            c"v16@0:8",
        ));
        if inline {
            class.count_inline();
        }
        crate::class::register_pair(class);
        class
    }

    /// One class counted inline and one counted in the table.
    fn race_classes() -> [&'static crate::class::Class; 2] {
        static CLASSES: OnceLock<[usize; 2]> = OnceLock::new();
        let addresses = *CLASSES.get_or_init(|| {
            [
                race_class(c"RosemaryWeakRaceInline", true) as *const _ as usize,
                race_class(c"RosemaryWeakRaceTable", false) as *const _ as usize,
            ]
        });
        // SAFETY: registered classes are never freed.
        addresses.map(|address| unsafe { &*(address as *const crate::class::Class) })
    }

    fn live_instance(class: &'static crate::class::Class) -> Id {
        let object = crate::object::create_instance(class, 0);
        payload(object).store(LIVE, Ordering::SeqCst);
        object
    }

    /// A load that wins the race holds a reference, so the object stays
    /// whole until it lets go; one that loses answers nil.
    #[test]
    fn a_weak_load_racing_the_last_release_never_yields_a_dead_object() {
        for class in race_classes() {
            for _ in 0..ITERATIONS {
                let object = live_instance(class);
                let mut slot: Id = std::ptr::null_mut();
                assert_eq!(store_weak(&mut slot, object), object);
                let address = (&raw mut slot) as usize;
                let start = Barrier::new(LOADERS + 1);
                std::thread::scope(|scope| {
                    for _ in 0..LOADERS {
                        scope.spawn(|| {
                            start.wait();
                            loop {
                                let loaded = load_weak_retained(address as *mut Id);
                                if loaded.is_null() {
                                    break;
                                }
                                assert_eq!(payload(loaded).load(Ordering::SeqCst), LIVE);
                                release(loaded);
                            }
                        });
                    }
                    start.wait();
                    release(object);
                });
                assert!(slot.is_null());
                destroy_weak(&mut slot);
            }
        }
    }

    /// A slot's owner may free it the moment `destroy_weak` returns; the
    /// deallocation clearing slots must not write to it afterwards.
    #[test]
    fn a_destroyed_weak_slot_is_never_written_by_the_last_release() {
        for class in race_classes() {
            for _ in 0..ITERATIONS {
                let object = live_instance(class);
                let slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
                assert_eq!(store_weak(slot, object), object);
                let address = slot as usize;
                let start = Barrier::new(2);
                let reused = std::thread::scope(|scope| {
                    let owner = scope.spawn(|| {
                        start.wait();
                        destroy_weak(address as *mut Id);
                        // SAFETY: the box made above, freed once.
                        drop(unsafe { Box::from_raw(address as *mut Id) });
                        // Likely the same bytes, now someone else's.
                        Box::new(REUSED)
                    });
                    start.wait();
                    release(object);
                    owner.join().expect("the slot owner panicked")
                });
                assert_eq!(*reused, REUSED);
            }
        }
    }

    /// A copy of a weak reference is a registration of its own, cleared with
    /// the object like its source.
    #[test]
    fn a_weak_copy_is_cleared_with_its_object() {
        for class in race_classes() {
            let object = live_instance(class);
            let mut from: Id = std::ptr::null_mut();
            let mut to: Id = std::ptr::null_mut();
            store_weak(&mut from, object);
            assert_eq!(copy_weak(&mut to, &mut from), object);
            destroy_weak(&mut from);
            assert_eq!(to, object);
            release(object);
            assert!(to.is_null());
            destroy_weak(&mut to);
        }
    }

    #[test]
    fn weak_copy_and_move_racing_last_release_never_leave_a_dangling_slot() {
        for class in race_classes() {
            for moving in [false, true] {
                for _ in 0..ITERATIONS {
                    let object = live_instance(class);
                    let mut from: Id = std::ptr::null_mut();
                    let mut to: Id = std::ptr::null_mut();
                    store_weak(&mut from, object);
                    let from_address = (&raw mut from) as usize;
                    let to_address = (&raw mut to) as usize;
                    let start = Barrier::new(2);
                    std::thread::scope(|scope| {
                        scope.spawn(|| {
                            start.wait();
                            if moving {
                                move_weak(to_address as *mut Id, from_address as *mut Id);
                            } else {
                                copy_weak(to_address as *mut Id, from_address as *mut Id);
                            }
                        });
                        start.wait();
                        release(object);
                    });
                    assert!(from.is_null() || from == object);
                    assert!(to.is_null() || to == object);
                    assert!(load_weak_retained(&mut from).is_null());
                    assert!(load_weak_retained(&mut to).is_null());
                    destroy_weak(&mut from);
                    destroy_weak(&mut to);
                }
            }
        }
    }

    #[test]
    fn inline_retain_and_release_leave_a_dying_sentinel_untouched() {
        let word = AtomicUsize::new(DEALLOCATING);
        retain_inline(std::ptr::null_mut(), &word);
        assert!(!release_inline(&word));
        assert_eq!(word.load(Ordering::Relaxed), DEALLOCATING);
    }
}

#[cfg(test)]
mod sentinel_boundary_tests {
    use super::*;

    unsafe extern "C" fn plain_dealloc(object: Id, _sel: crate::sel::Sel) {
        finalize(object);
    }

    /// A class that counts in the side table: no inline word.
    fn table_counted_class(name: &std::ffi::CStr) -> &'static crate::class::Class {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), name, 0).expect("an unused name");
        assert!(class.add_method(
            crate::sel::get("dealloc"),
            plain_dealloc as crate::class::Imp,
            c"v16@0:8",
        ));
        crate::class::register_pair(class);
        class
    }

    fn table_count(object: Id) -> usize {
        counts(object).get(&(object as usize)).copied().unwrap_or(0)
    }

    /// An inline count at `MAX_EXTRA_COUNT` is not deallocating: retaining it
    /// is refused without writing the sentinel, and a release still decrements.
    #[test]
    fn inline_count_at_max_is_not_deallocating() {
        let word = AtomicUsize::new(MAX_EXTRA_COUNT);
        assert!(!try_retain_word(&word));
        assert_eq!(word.load(Ordering::SeqCst), MAX_EXTRA_COUNT);
        assert!(!release_inline(&word));
        assert_eq!(word.load(Ordering::SeqCst), MAX_EXTRA_COUNT - 1);
    }

    /// A side-table count at `MAX_EXTRA_COUNT` behaves the same: retain is
    /// refused, the sentinel is not written, and release still decrements.
    #[test]
    fn table_count_at_max_is_not_deallocating() {
        let class = table_counted_class(c"RosemaryBoundaryTableMax");
        let object = crate::object::create_instance(class, 0);
        counts(object).insert(object as usize, MAX_EXTRA_COUNT);
        assert!(!retain_counted(object));
        assert_eq!(table_count(object), MAX_EXTRA_COUNT);
        release(object);
        assert_eq!(table_count(object), MAX_EXTRA_COUNT - 1);
        // Restore one reference so the instance is freed, not leaked.
        counts(object).insert(object as usize, 0);
        release(object);
    }

    /// An inline count at `DEALLOCATING` stays there: retain and release both
    /// refuse and leave the sentinel untouched.
    #[test]
    fn inline_count_at_deallocating_stays_deallocating() {
        let word = AtomicUsize::new(DEALLOCATING);
        assert!(!try_retain_word(&word));
        assert_eq!(word.load(Ordering::SeqCst), DEALLOCATING);
        assert!(!release_inline(&word));
        assert_eq!(word.load(Ordering::SeqCst), DEALLOCATING);
    }

    /// A side-table count at `DEALLOCATING` is likewise inert: retain is
    /// refused and release ignores it, so the sentinel survives.
    #[test]
    fn table_count_at_deallocating_stays_deallocating() {
        let class = table_counted_class(c"RosemaryBoundaryTableDead");
        let object = crate::object::create_instance(class, 0);
        counts(object).insert(object as usize, DEALLOCATING);
        assert!(!retain_counted(object));
        assert_eq!(table_count(object), DEALLOCATING);
        release(object);
        assert_eq!(table_count(object), DEALLOCATING);
        // Restore one reference so the instance is freed, not leaked.
        counts(object).insert(object as usize, 0);
        release(object);
    }
}
