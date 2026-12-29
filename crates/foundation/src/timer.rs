use std::collections::BTreeMap;
use std::ffi::c_void;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use corefoundation::runloop::{self, RunLoop};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};

/// Seconds between Apple's epoch, 2001-01-01, and the Unix one.
pub(crate) const UNIX_TO_REFERENCE: f64 = 978_307_200.0;

#[repr(C)]
pub struct Date {
    isa: *const c_void,
    /// Seconds since Apple's reference date.
    interval: f64,
}

#[repr(C)]
pub struct Timer {
    isa: *const c_void,
    // The timer owns its action and argument until the last callback lets go.
    target: Id,
    user_info: Id,
    registration: AtomicUsize,
    selector: Sel,
    interval: f64,
    repeats: usize,
    passes_timer: usize,
    /// A copied `void (^)(NSTimer *)`, which fires in place of the selector;
    /// held for the timer's life, as its target is.
    block: Id,
}

// A timer can have several modes, but only one owning run loop.
struct TimerRegistration {
    payload: Arc<RetainedTimer>,
    timer: Arc<runloop::Timer>,
    owner: Arc<RunLoop>,
    modes: Vec<String>,
}

impl TimerRegistration {
    fn is_on(&self, run_loop: &Arc<RunLoop>) -> bool {
        Arc::ptr_eq(&self.owner, run_loop)
    }
}

pub const DATE_INSTANCE_SIZE: usize = size_of::<Date>();
pub const TIMER_INSTANCE_SIZE: usize = size_of::<Timer>();

fn now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
        - UNIX_TO_REFERENCE
}

/// A date object for `interval` seconds since the reference date, autoreleased.
pub fn date(interval: f64) -> Id {
    objc::arc::autorelease(make_date(interval))
}

/// A date object for `interval` seconds since the reference date, retained.
fn make_date(interval: f64) -> Id {
    let class = objc::class::lookup(c"NSDate").expect("registered by this module");
    // SAFETY: `Date` is the layout the class was registered with.
    let object = unsafe { corefoundation::base::allocate::<Date>(class) };
    // SAFETY: freshly allocated.
    unsafe { (*object).interval = interval };
    object as Id
}

/// A date object for a Unix timestamp, autoreleased.
pub fn date_since_1970(seconds: f64) -> Id {
    date(seconds - UNIX_TO_REFERENCE)
}

/// A date object for a Unix timestamp, retained (+1) for CF-style callers.
pub fn create_date_since_1970(seconds: f64) -> Id {
    crate::bootstrap();
    make_date(seconds - UNIX_TO_REFERENCE)
}

/// The Unix timestamp of an `NSDate`, or `None` for anything else.
///
/// Type-checked, because the caller is reading a value a guest put in a
/// dictionary: reading another class's second word as an interval is a date
/// with no relation to the one that was stored.
pub fn interval_since_1970(object: Id) -> Option<f64> {
    let class = objc::class::lookup(c"NSDate")?;
    // SAFETY: null or an object this runtime allocated.
    unsafe { corefoundation::base::is_kind_of(object as corefoundation::base::CFTypeRef, class) }
        .then(|| date_of(object) + UNIX_TO_REFERENCE)
}

fn date_of(receiver: Id) -> f64 {
    // SAFETY: a date of this module's.
    unsafe { (*(receiver as *const Date)).interval }
}

/// Immutable, so a copy is the same date.
unsafe extern "C" fn date_copy_with_zone(receiver: Id, _sel: Sel, _zone: *const ()) -> Id {
    objc::arc::retain(receiver)
}

unsafe extern "C" fn date_now(_class: Id, _sel: Sel) -> Id {
    date(now())
}

unsafe extern "C" fn distant_future(_class: Id, _sel: Sel) -> Id {
    // Apple's is about ten thousand years out. The exact value is not the
    // interface; being past every deadline a program computes is.
    date(now() + 3600.0 * 24.0 * 365.0 * 10_000.0)
}

unsafe extern "C" fn distant_past(_class: Id, _sel: Sel) -> Id {
    date(now() - 3600.0 * 24.0 * 365.0 * 10_000.0)
}

unsafe extern "C" fn date_with_interval_since_now(_class: Id, _sel: Sel, seconds: f64) -> Id {
    date(now() + seconds)
}

/// `+dateWithTimeIntervalSince1970:`, which is the one a program building a
/// date out of a server timestamp uses.
unsafe extern "C" fn date_with_interval_since_1970(_class: Id, _sel: Sel, seconds: f64) -> Id {
    date_since_1970(seconds)
}

/// `+dateWithTimeIntervalSinceReferenceDate:`, the same constructor in Apple's
/// own epoch.
unsafe extern "C" fn date_with_interval_since_reference(_class: Id, _sel: Sel, seconds: f64) -> Id {
    date(seconds)
}

/// `-dateByAddingTimeInterval:`, the one arithmetic method on a date.
///
/// A new object rather than a mutation: `NSDate` is immutable, and a caller
/// that got its own receiver back with a moved interval would find every date
/// it had kept a reference to had moved with it.
unsafe extern "C" fn date_by_adding_interval(receiver: Id, _sel: Sel, seconds: f64) -> Id {
    date(date_of(receiver) + seconds)
}

/// `-compare:`, which answers `NSComparisonResult`: -1, 0 or 1, in that
/// numbering and no other. A caller sorts with it and branches on the sign.
///
/// Two dates that are equal to the microsecond are equal here, because a date
/// *is* its interval - there is nothing else to break a tie with.
unsafe extern "C" fn compare(receiver: Id, _sel: Sel, other: Id) -> isize {
    let (mine, theirs) = (date_of(receiver), date_of(other));
    match mine.partial_cmp(&theirs) {
        Some(std::cmp::Ordering::Less) => -1,
        Some(std::cmp::Ordering::Greater) => 1,
        // Equal, and also the answer for a NaN interval: `NSOrderedSame` is the
        // only one of the three that does not claim an order that is not there.
        _ => 0,
    }
}

unsafe extern "C" fn is_equal_to_date(receiver: Id, _sel: Sel, other: Id) -> u8 {
    u8::from(date_of(receiver) == date_of(other))
}

/// `-earlierDate:` and `-laterDate:`, which answer with *one of the two
/// receivers* rather than a new date - a caller compares the answer against its
/// own pointer.
unsafe extern "C" fn earlier_date(receiver: Id, _sel: Sel, other: Id) -> Id {
    match date_of(receiver) <= date_of(other) {
        true => receiver,
        false => other,
    }
}

unsafe extern "C" fn later_date(receiver: Id, _sel: Sel, other: Id) -> Id {
    match date_of(receiver) >= date_of(other) {
        true => receiver,
        false => other,
    }
}

/// `+[NSDate timeIntervalSinceReferenceDate]`: the current time, no object.
unsafe extern "C" fn class_time_interval_since_reference(_class: Id, _sel: Sel) -> f64 {
    now()
}

unsafe extern "C" fn time_interval_since_reference(receiver: Id, _sel: Sel) -> f64 {
    date_of(receiver)
}

unsafe extern "C" fn time_interval_since_now(receiver: Id, _sel: Sel) -> f64 {
    date_of(receiver) - now()
}

unsafe extern "C" fn time_interval_since_date(receiver: Id, _sel: Sel, other: Id) -> f64 {
    // SAFETY: both arguments are NSDate objects.
    unsafe { cf::CFDateGetTimeIntervalSinceDate(receiver, other) }
}

unsafe extern "C" fn time_interval_since_1970(receiver: Id, _sel: Sel) -> f64 {
    date_of(receiver) + UNIX_TO_REFERENCE
}

fn timer_of<'a>(receiver: Id) -> &'a Timer {
    // SAFETY: a live timer; only its atomic registration changes after publication.
    unsafe { &*(receiver as *const Timer) }
}

const UNSCHEDULED: usize = 0;

// CF can commit a fire before invalidation but deliver it after deallocation.
// Give each registration a fresh identity, even when rescheduling the same timer.
static SCHEDULED: Mutex<BTreeMap<usize, TimerRegistration>> = Mutex::new(BTreeMap::new());

fn next_registration_id() -> usize {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1))
        .expect("exhausted timer registration IDs")
}

fn with_timer_pool(action: impl FnOnce()) {
    darwin::call_as_darwin!({
        let pool = objc::arc::pool_push();
        action();
        objc::arc::pool_pop(pool);
    });
}

// One Objective-C retain shared by the schedule and all in-flight callbacks.
struct RetainedTimer(usize);

impl RetainedTimer {
    fn new(object: Id) -> Self {
        Self(objc::arc::retain(object) as usize)
    }

    fn timer(&self) -> &Timer {
        timer_of(self.0 as Id)
    }

    fn fire(&self, id: usize) {
        with_timer_pool(|| {
            let timer = self.timer();
            if timer.registration.load(Ordering::Acquire) != id {
                return;
            }
            let object = self.0 as Id;
            if !timer.block.is_null() {
                // SAFETY: a copied `void (^)(NSTimer *)`.
                unsafe { crate::block::call_with(timer.block, object) };
            } else if !timer.target.is_null() && !timer.selector.is_null() {
                // SAFETY: the timer retains its target.
                let method = unsafe { objc::object::class_of(timer.target) }
                    .and_then(|c| c.method(timer.selector));
                let Some(method) = method else {
                    objc::fail!(
                        "-[NSTimer fire]: the target does not respond to the selector it was scheduled with"
                    );
                };
                let argument = if timer.passes_timer != 0 {
                    object
                } else {
                    timer.user_info
                };
                // SAFETY: both actions take one object argument.
                unsafe {
                    let f: unsafe extern "C" fn(Id, Sel, Id) =
                        std::mem::transmute(method.implementation());
                    f(timer.target, timer.selector, argument);
                }
            }
            if timer.repeats == 0 {
                invalidate_registration(id);
            }
        });
    }
}

impl Drop for RetainedTimer {
    fn drop(&mut self) {
        with_timer_pool(|| objc::arc::release(self.0 as Id));
    }
}

unsafe extern "C" fn fire(_timer: *const c_void, info: *mut c_void) {
    let id = info as usize;
    let payload = SCHEDULED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&id)
        .map(|registration| Arc::clone(&registration.payload));
    if let Some(payload) = payload {
        payload.fire(id);
    }
}

/// Build a timer object, scheduling it on the calling thread's loop if asked.
fn make(
    interval: f64,
    target: Id,
    selector: Sel,
    user_info: Id,
    repeats: bool,
    schedule: bool,
    passes_timer: bool,
) -> Id {
    let class = objc::class::lookup(c"NSTimer").expect("registered by this module");
    // SAFETY: `Timer` is the layout the class was registered with.
    let object = unsafe { corefoundation::base::allocate::<Timer>(class) };
    // Keep an "as soon as possible" repeating timer out of a tight loop.
    const MIN_INTERVAL_SECONDS: f64 = 0.0001;
    let interval = interval.max(MIN_INTERVAL_SECONDS);
    // SAFETY: freshly allocated; every field is written before it is read.
    unsafe {
        (*object).target = objc::arc::retain(target);
        (*object).user_info = objc::arc::retain(user_info);
        (*object).selector = selector;
        (*object).interval = interval;
        (*object).repeats = repeats as usize;
        (*object).passes_timer = passes_timer as usize;
        (*object).block = std::ptr::null_mut();
        (*object).registration = AtomicUsize::new(UNSCHEDULED);
    }
    let object = object as Id;
    if schedule {
        schedule_on(object, &runloop::current(), runloop::DEFAULT_MODE);
    }
    objc::arc::autorelease(object)
}

/// The first registration fixes the owner under the same lock as the mode list.
fn schedule_on(object: Id, run_loop: &Arc<RunLoop>, mode: &str) {
    let timer = timer_of(object);
    let mut scheduled = SCHEDULED.lock().unwrap_or_else(|e| e.into_inner());
    let id = match timer.registration.load(Ordering::Relaxed) {
        UNSCHEDULED => next_registration_id(),
        id => id,
    };
    let registration = scheduled.entry(id).or_insert_with(|| {
        let interval = std::time::Duration::from_secs_f64(timer.interval);
        let repeat = (timer.repeats != 0).then_some(interval);
        TimerRegistration {
            payload: Arc::new(RetainedTimer::new(object)),
            timer: runloop::new_timer(interval, repeat, Some(fire), id),
            owner: Arc::clone(run_loop),
            modes: Vec::new(),
        }
    });
    if !registration.is_on(run_loop) || registration.modes.iter().any(|name| name == mode) {
        return;
    }
    registration.modes.push(mode.to_owned());
    // An immediately due callback must see the complete registration.
    run_loop.add_timer(&registration.timer, mode);
    timer.registration.store(id, Ordering::Release);
}

unsafe extern "C" fn scheduled_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    target: Id,
    selector: Sel,
    user_info: Id,
    repeats: u8,
) -> Id {
    make(
        interval,
        target,
        selector,
        user_info,
        repeats != 0,
        true,
        true,
    )
}

unsafe extern "C" fn unscheduled_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    target: Id,
    selector: Sel,
    user_info: Id,
    repeats: u8,
) -> Id {
    make(
        interval,
        target,
        selector,
        user_info,
        repeats != 0,
        false,
        true,
    )
}

/// A timer that calls `block` with itself, scheduled on the calling
/// thread's loop if asked.
fn make_with_block(interval: f64, repeats: bool, block: Id, schedule: bool) -> Id {
    let object = make(
        interval,
        std::ptr::null_mut(),
        std::ptr::null(),
        std::ptr::null_mut(),
        repeats,
        false,
        true,
    );
    let block = darwin::call_as_darwin!(objc::block::copy(block));
    // SAFETY: this fresh timer has not been scheduled or returned yet.
    unsafe { (*(object as *mut Timer)).block = block };
    if schedule {
        schedule_on(object, &runloop::current(), runloop::DEFAULT_MODE);
    }
    object
}

unsafe extern "C" fn scheduled_block_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    repeats: u8,
    block: Id,
) -> Id {
    make_with_block(interval, repeats != 0, block, true)
}

unsafe extern "C" fn unscheduled_block_timer(
    _class: Id,
    _sel: Sel,
    interval: f64,
    repeats: u8,
    block: Id,
) -> Id {
    make_with_block(interval, repeats != 0, block, false)
}

unsafe extern "C" fn perform_after_delay(
    receiver: Id,
    _sel: Sel,
    selector: Sel,
    object: Id,
    delay: f64,
) {
    // The schedule, not the caller's autorelease pool, owns this private timer.
    with_timer_pool(|| {
        make(delay, receiver, selector, object, false, true, false);
    });
}

fn cancel_delayed_performs(target: Id, matches: impl Fn(&Timer) -> bool) {
    let current = runloop::current();
    // `-isEqual:` can reenter the loop, so keep each candidate alive outside the lock.
    let pending: Vec<_> = SCHEDULED
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter(|(_, registration)| registration.is_on(&current))
        .filter(|(_, registration)| {
            let timer = registration.payload.timer();
            timer.passes_timer == 0 && timer.target == target
        })
        .map(|(&id, registration)| (id, Arc::clone(&registration.payload)))
        .collect();
    for (id, payload) in pending {
        if matches(payload.timer()) {
            invalidate_registration(id);
        }
    }
}

unsafe extern "C" fn cancel_previous_performs(_class: Id, _sel: Sel, target: Id) {
    cancel_delayed_performs(target, |_| true);
}

/// The argument is matched with `-isEqual:`, as Apple documents, so a nil
/// argument matches only requests made with nil.
unsafe extern "C" fn cancel_previous_performs_matching(
    _class: Id,
    _sel: Sel,
    target: Id,
    selector: Sel,
    argument: Id,
) {
    cancel_delayed_performs(target, |timer| {
        timer.selector == selector
            && (timer.user_info == argument
                || (!argument.is_null()
                    && !timer.user_info.is_null()
                    // SAFETY: `-isEqual:` is `BOOL (id, SEL, id)`, sent to a
                    // live argument the request retained.
                    && unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                            std::mem::transmute(objc::msg::entry());
                        darwin::call_as_darwin!(f(argument, objc::sel::get("isEqual:"), timer.user_info)) != 0
                    }))
    });
}

fn invalidate_registration(id: usize) {
    if id == UNSCHEDULED {
        return;
    }
    let registration = {
        let mut scheduled = SCHEDULED.lock().unwrap_or_else(|e| e.into_inner());
        let Some(registration) = scheduled.remove(&id) else {
            return;
        };
        registration.timer.invalidate();
        registration
            .payload
            .timer()
            .registration
            .store(UNSCHEDULED, Ordering::Release);
        registration
    };
    // Dropping the last payload can run guest code and must not hold the lock.
    for mode in &registration.modes {
        registration.owner.remove_timer(&registration.timer, mode);
    }
}

unsafe extern "C" fn invalidate(receiver: Id, _sel: Sel) {
    invalidate_registration(timer_of(receiver).registration.load(Ordering::Acquire));
}

// The registration and all callbacks have released their shared retain.
unsafe extern "C" fn timer_dealloc(receiver: Id, _sel: Sel) {
    with_timer_pool(|| {
        // SAFETY: exclusive at dealloc. Clear all fields before any reentrant release.
        let (target, user_info, block) = unsafe {
            let timer = &mut *(receiver as *mut Timer);
            (
                std::mem::replace(&mut timer.target, std::ptr::null_mut()),
                std::mem::replace(&mut timer.user_info, std::ptr::null_mut()),
                std::mem::replace(&mut timer.block, std::ptr::null_mut()),
            )
        };
        objc::arc::release(target);
        objc::arc::release(user_info);
        objc::block::release(block);
        objc::arc::finalize(receiver);
    });
}

unsafe extern "C" fn is_valid(receiver: Id, _sel: Sel) -> u8 {
    u8::from(timer_of(receiver).registration.load(Ordering::Acquire) != UNSCHEDULED)
}

unsafe extern "C" fn timer_fire(receiver: Id, _sel: Sel) {
    // Manual fire also works for a timer not yet added to a loop.
    let payload = RetainedTimer::new(receiver);
    payload.fire(payload.timer().registration.load(Ordering::Acquire));
}

unsafe extern "C" fn user_info(receiver: Id, _sel: Sel) -> Id {
    timer_of(receiver).user_info
}

unsafe extern "C" fn time_interval(receiver: Id, _sel: Sel) -> f64 {
    timer_of(receiver).interval
}

unsafe extern "C" fn fire_date(receiver: Id, _sel: Sel) -> Id {
    date(now() + timer_of(receiver).interval)
}

fn run_loop_class() -> &'static objc::class::Class {
    objc::class::lookup(c"NSRunLoop").expect("registered by timer::install")
}

fn run_loop_of(object: Id) -> Option<Arc<RunLoop>> {
    // SAFETY: callers pass a live NSRunLoop object.
    unsafe { crate::boxed::contents_ref::<Arc<RunLoop>>(object, run_loop_class()) }.cloned()
}

struct ThreadRunLoop(Id);

impl Drop for ThreadRunLoop {
    fn drop(&mut self) {
        darwin::call_as_darwin!(objc::arc::release(self.0));
    }
}

thread_local! {
    static CURRENT_RUN_LOOP: std::cell::OnceCell<ThreadRunLoop> = const { std::cell::OnceCell::new() };
}

fn main_loop_object() -> Id {
    static MAIN: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAIN.get_or_init(|| crate::boxed::make(run_loop_class(), runloop::main()) as usize) as Id
}

unsafe extern "C" fn current_run_loop(_class: Id, _sel: Sel) -> Id {
    let current = runloop::current();
    if Arc::ptr_eq(&current, &runloop::main()) {
        return main_loop_object();
    }
    let make = || crate::boxed::make(run_loop_class(), Arc::clone(&current));
    CURRENT_RUN_LOOP
        .try_with(|cell| cell.get_or_init(|| ThreadRunLoop(make())).0)
        // A destructor can ask for the loop after the thread-local object is gone.
        .unwrap_or_else(|_| objc::arc::autorelease(make()))
}

unsafe extern "C" fn main_run_loop(_class: Id, _sel: Sel) -> Id {
    main_loop_object()
}

/// The mode a string names, or the default one for nil.
///
/// # Safety
///
/// `mode` is null or an `NSString`.
unsafe fn mode_named(mode: Id) -> String {
    if mode.is_null() {
        return runloop::DEFAULT_MODE.to_string();
    }
    // SAFETY: the caller's guarantee.
    String::from_utf8_lossy(&unsafe { crate::string::bytes(mode) }).into_owned()
}

unsafe extern "C" fn add_timer_for_mode(receiver: Id, _sel: Sel, timer: Id, mode: Id) {
    let Some(run_loop) = run_loop_of(receiver) else {
        return;
    };
    if timer.is_null() {
        return;
    }
    // SAFETY: an NSString, or nil.
    let mode = unsafe { mode_named(mode) };
    if !mode.is_empty() {
        schedule_on(timer, &run_loop, &mode);
    }
}

/// `-getCFRunLoop`: borrowed, as Apple's.
unsafe extern "C" fn get_cf_run_loop(receiver: Id, _sel: Sel) -> Id {
    run_loop_of(receiver).map_or(std::ptr::null_mut(), |run_loop| {
        Arc::as_ptr(&run_loop) as Id
    })
}

/// `-currentMode`: nil when the loop is not running.
unsafe extern "C" fn current_mode(receiver: Id, _sel: Sel) -> Id {
    match run_loop_of(receiver).and_then(|run_loop| run_loop.current_mode()) {
        Some(mode) => objc::arc::autorelease(crate::string::from_str(&mode)),
        None => std::ptr::null_mut(),
    }
}

/// How long from now until `limit`; a nil one has passed.
fn seconds_until(limit: Id) -> f64 {
    match limit.is_null() {
        true => 0.0,
        false => (date_of(limit) - now()).max(0.0),
    }
}

/// `-runMode:beforeDate:`: one pass, which ends once a source is handled.
unsafe extern "C" fn run_mode_before_date(receiver: Id, _sel: Sel, mode: Id, limit: Id) -> u8 {
    let Some(run_loop) = run_loop_of(receiver) else {
        return 0;
    };
    // SAFETY: an NSString, or nil.
    let mode = unsafe { mode_named(mode) };
    if mode.is_empty() {
        return 0;
    }
    let result = run_loop.run_in_mode(&mode, seconds_until(limit), true);
    (result != runloop::result::FINISHED) as u8
}

unsafe extern "C" fn accept_input_for_mode(receiver: Id, sel: Sel, mode: Id, limit: Id) {
    // SAFETY: the same arguments as runMode:beforeDate:, ignoring its result.
    unsafe { run_mode_before_date(receiver, sel, mode, limit) };
}

unsafe extern "C" fn run_until_date(receiver: Id, _sel: Sel, limit: Id) {
    if let Some(run_loop) = run_loop_of(receiver) {
        run_loop.run_in_mode(runloop::DEFAULT_MODE, seconds_until(limit), false);
    }
}

/// `-run`: until the loop has nothing left to service.
unsafe extern "C" fn run(receiver: Id, _sel: Sel) {
    let Some(run_loop) = run_loop_of(receiver) else {
        return;
    };
    while run_loop.run_in_mode(runloop::DEFAULT_MODE, f64::INFINITY, false)
        != runloop::result::FINISHED
    {}
}

unsafe extern "C" fn perform_block(receiver: Id, _sel: Sel, block: Id) {
    let Some(run_loop) = run_loop_of(receiver) else {
        return;
    };
    let block = darwin::call_as_darwin!(objc::block::copy(block));
    if !block.is_null() {
        run_loop.perform_block(&[runloop::DEFAULT_MODE.to_string()], block as usize);
    }
}

pub(crate) fn install() {
    let nsobject = objc::class::lookup(c"NSObject").expect("the runtime's own NSObject");
    methods!(nsobject, {
        "performSelector:withObject:afterDelay:" => perform_after_delay,
            c"v40@0:8:16@24d32";
    });
    class_methods!(nsobject, {
        "cancelPreviousPerformRequestsWithTarget:" => cancel_previous_performs, c"v24@0:8@16";
        "cancelPreviousPerformRequestsWithTarget:selector:object:"
            => cancel_previous_performs_matching, c"v40@0:8@16:24@32";
    });

    let date_class = corefoundation::base::register(c"NSDate", None, DATE_INSTANCE_SIZE, false);
    corefoundation::base::note_type_class(date_class);
    class_methods!(date_class, {
        "date" => date_now, c"@16@0:8";
        "distantFuture" => distant_future, c"@16@0:8";
        "distantPast" => distant_past, c"@16@0:8";
        "dateWithTimeIntervalSinceNow:" => date_with_interval_since_now, c"@24@0:8d16";
        "dateWithTimeIntervalSince1970:" => date_with_interval_since_1970, c"@24@0:8d16";
        "dateWithTimeIntervalSinceReferenceDate:" => date_with_interval_since_reference,
            c"@24@0:8d16";
        "timeIntervalSinceReferenceDate" => class_time_interval_since_reference, c"d16@0:8";
    });
    methods!(date_class, {
        "timeIntervalSinceReferenceDate" => time_interval_since_reference, c"d16@0:8";
        "copyWithZone:" => date_copy_with_zone, c"@24@0:8^v16";
        "timeIntervalSinceNow" => time_interval_since_now, c"d16@0:8";
        "timeIntervalSince1970" => time_interval_since_1970, c"d16@0:8";
        "timeIntervalSinceDate:" => time_interval_since_date, c"d24@0:8@16";
        "dateByAddingTimeInterval:" => date_by_adding_interval, c"@24@0:8d16";
        "compare:" => compare, c"q24@0:8@16";
        "isEqualToDate:" => is_equal_to_date, c"c24@0:8@16";
        "earlierDate:" => earlier_date, c"@24@0:8@16";
        "laterDate:" => later_date, c"@24@0:8@16";
    });

    let timer_class = corefoundation::base::register(c"NSTimer", None, TIMER_INSTANCE_SIZE, false);
    class_methods!(timer_class, {
        "scheduledTimerWithTimeInterval:target:selector:userInfo:repeats:"
            => scheduled_timer, c"@48@0:8d16@24:32@40c48";
        "timerWithTimeInterval:target:selector:userInfo:repeats:"
            => unscheduled_timer, c"@48@0:8d16@24:32@40c48";
        "scheduledTimerWithTimeInterval:repeats:block:"
            => scheduled_block_timer, c"@36@0:8d16c24@?28";
        "timerWithTimeInterval:repeats:block:"
            => unscheduled_block_timer, c"@36@0:8d16c24@?28";
    });
    methods!(timer_class, {
        "dealloc" => timer_dealloc, c"v16@0:8";
        "invalidate" => invalidate, c"v16@0:8";
        "isValid" => is_valid, c"B16@0:8";
        "fire" => timer_fire, c"v16@0:8";
        "userInfo" => user_info, c"@16@0:8";
        "timeInterval" => time_interval, c"d16@0:8";
        "fireDate" => fire_date, c"@16@0:8";
    });

    let run_loop = crate::boxed::register::<Arc<RunLoop>>(c"NSRunLoop", None);
    class_methods!(run_loop, {
        "currentRunLoop" => current_run_loop, c"@16@0:8";
        "mainRunLoop" => main_run_loop, c"@16@0:8";
    });
    methods!(run_loop, {
        "addTimer:forMode:" => add_timer_for_mode, c"v32@0:8@16@24";
        "runMode:beforeDate:" => run_mode_before_date, c"B32@0:8@16@24";
        "runUntilDate:" => run_until_date, c"v24@0:8@16";
        "run" => run, c"v16@0:8";
        "acceptInputForMode:beforeDate:" => accept_input_for_mode, c"v32@0:8@16@24";
        "performBlock:" => perform_block, c"v24@0:8@?16";
        "getCFRunLoop" => get_cf_run_loop, c"^v16@0:8";
        "currentMode" => current_mode, c"@16@0:8";
    });
}

/// Core Foundation's toll-free bridge to `NSDate`.
pub mod cf {
    #![allow(non_snake_case)]

    use corefoundation::base::{CFTypeID, CFTypeRef};
    use objc::object::Id;

    unsafe extern "C" fn CFDateGetTypeID() -> CFTypeID {
        let class = objc::class::lookup(c"NSDate").expect("registered by timer::install");
        corefoundation::base::type_id(class)
    }

    unsafe extern "C" fn CFDateCreate(_allocator: CFTypeRef, interval: f64) -> Id {
        super::make_date(interval)
    }

    unsafe extern "C" fn CFDateGetAbsoluteTime(date: Id) -> f64 {
        super::date_of(date)
    }

    pub(super) unsafe extern "C" fn CFDateGetTimeIntervalSinceDate(date: Id, other: Id) -> f64 {
        super::date_of(date) - super::date_of(other)
    }

    exports::exports! {
        functions {
            "CFDateGetTypeID" => CFDateGetTypeID,
            "CFDateCreate" => CFDateCreate,
            "CFDateGetAbsoluteTime" => CFDateGetAbsoluteTime,
            "CFDateGetTimeIntervalSinceDate" => CFDateGetTimeIntervalSinceDate,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    static REPEATED: AtomicUsize = AtomicUsize::new(0);
    static ONCE: AtomicUsize = AtomicUsize::new(0);

    #[test]
    fn cf_date_interval_preserves_sign_and_fractional_seconds() {
        crate::bootstrap();
        let earlier = make_date(-0.5);
        let later = make_date(0.75);
        // SAFETY: both dates are retained until the end of the test.
        unsafe {
            assert_eq!(cf::CFDateGetTimeIntervalSinceDate(earlier, later), -1.25);
            assert_eq!(cf::CFDateGetTimeIntervalSinceDate(later, earlier), 1.25);
        }
        objc::arc::release(earlier);
        objc::arc::release(later);
    }

    unsafe extern "C" fn repeated(_receiver: Id, _sel: Sel, _timer: Id) {
        REPEATED.fetch_add(1, Ordering::SeqCst);
    }

    unsafe extern "C" fn once(_receiver: Id, _sel: Sel, _timer: Id) {
        ONCE.fetch_add(1, Ordering::SeqCst);
    }

    static CANCEL_ARGUMENTS: std::sync::Mutex<Vec<usize>> = std::sync::Mutex::new(Vec::new());
    static CANCEL_ALL: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn record_argument(_receiver: Id, _sel: Sel, object: Id) {
        CANCEL_ARGUMENTS.lock().unwrap().push(object as usize);
    }

    unsafe extern "C" fn count_cancel_all(_receiver: Id, _sel: Sel, _object: Id) {
        CANCEL_ALL.fetch_add(1, Ordering::SeqCst);
    }

    /// Per-test classes keep the registered implementations independent.
    fn target(name: &std::ffi::CStr, imp: unsafe extern "C" fn(Id, Sel, Id)) -> Id {
        crate::bootstrap();
        let class = corefoundation::base::register(name, None, std::mem::size_of::<usize>(), false);
        methods!(class, {
            "tick:" => imp, c"v24@0:8@16";
        });
        objc::object::create_instance(class, 0)
    }

    #[test]
    fn each_thread_has_a_run_loop_of_its_own() {
        crate::bootstrap();
        let current = || {
            let sel = objc::sel::get("currentRunLoop");
            // SAFETY: the class method's prototype; the class goes unread.
            let object = unsafe { current_run_loop(std::ptr::null_mut(), sel) };
            object as usize
        };
        let mine = current();
        assert_eq!(mine, current());
        let theirs = std::thread::spawn(move || {
            let theirs = current();
            assert!(Arc::ptr_eq(
                &run_loop_of(theirs as Id).unwrap(),
                &runloop::current()
            ));
            theirs
        });
        assert_ne!(mine, theirs.join().unwrap());
    }

    #[test]
    fn invalidating_during_a_callback_detaches_every_mode_on_owner_only() {
        unsafe extern "C" fn stop(_receiver: Id, _sel: Sel, timer: Id) {
            // SAFETY: the callback holds the timer while it runs.
            unsafe { invalidate(timer, objc::sel::get("invalidate")) };
        }

        let receiver = target(c"RosemaryTestTimerPlacesTarget", stop);
        let pool = objc::arc::pool_push();
        let timer = make(
            0.0,
            receiver,
            objc::sel::get("tick:"),
            std::ptr::null_mut(),
            true,
            true,
            true,
        );
        let other = std::thread::spawn(runloop::current).join().unwrap();
        let mode = "RosemaryTestAlternateMode";
        schedule_on(timer, &runloop::current(), mode);
        // Scheduling an already-owned timer on a second run loop must be ignored.
        schedule_on(timer, &other, mode);
        assert_eq!(objc::arc::retain_count(timer), 2);

        let scheduled = Arc::downgrade(&make_due(receiver));
        // The other loop does not own the timer, so pumping it must not fire it.
        other.run_in_mode(mode, 0.0, false);
        assert!(scheduled.upgrade().is_some());

        // Pumping the owning loop in the alternate mode fires and invalidates
        // across all modes on that owner.
        runloop::current().run_in_mode(mode, 0.0, false);
        assert!(scheduled.upgrade().is_none());
        assert_eq!(objc::arc::retain_count(timer), 1);
        darwin::call_as_darwin!(objc::arc::pool_pop(pool));
        darwin::call_as_darwin!(objc::arc::release(receiver));
    }

    /// A scheduled repeating timer fires from the run loop, and stops when it is
    /// invalidated.
    #[test]
    fn a_scheduled_timer_fires_until_it_is_invalidated() {
        let target = target(c"RosemaryTestRepeatingTarget", repeated);
        REPEATED.store(0, Ordering::SeqCst);
        // SAFETY: the prototype is the class method's.
        let timer = unsafe {
            scheduled_timer(
                std::ptr::null_mut(),
                objc::sel::get("scheduledTimerWithTimeInterval:"),
                0.005,
                target,
                objc::sel::get("tick:"),
                std::ptr::null_mut(),
                1,
            )
        };
        // SAFETY: `-isValid` is `BOOL (id, SEL)`.
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 1);

        for _ in 0..100 {
            if REPEATED.load(Ordering::SeqCst) >= 2 {
                break;
            }
            runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, false);
        }
        assert!(
            REPEATED.load(Ordering::SeqCst) >= 2,
            "the timer did not repeat"
        );

        // SAFETY: `-invalidate` is `void (id, SEL)`.
        unsafe { invalidate(timer, objc::sel::get("invalidate")) };
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 0);
        let after = REPEATED.load(Ordering::SeqCst);
        for _ in 0..5 {
            runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, false);
        }
        assert_eq!(
            REPEATED.load(Ordering::SeqCst),
            after,
            "it fired after invalidation"
        );
    }

    /// A non-repeating timer invalidates itself, which is what stops a
    /// one-shot from becoming a frame loop.
    #[test]
    fn a_one_shot_timer_stops_itself() {
        let target = target(c"RosemaryTestOneShotTarget", once);
        ONCE.store(0, Ordering::SeqCst);
        // SAFETY: the prototype is the class method's.
        let timer = unsafe {
            scheduled_timer(
                std::ptr::null_mut(),
                objc::sel::get("scheduledTimerWithTimeInterval:"),
                0.005,
                target,
                objc::sel::get("tick:"),
                std::ptr::null_mut(),
                0,
            )
        };
        for _ in 0..100 {
            if ONCE.load(Ordering::SeqCst) >= 1 {
                break;
            }
            runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, false);
        }
        assert_eq!(
            ONCE.load(Ordering::SeqCst),
            1,
            "a one-shot fired more than once"
        );
        // SAFETY: `-isValid` is `BOOL (id, SEL)`.
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 0);
    }

    static BLOCK_FIRED: AtomicUsize = AtomicUsize::new(0);
    static BLOCK_TIMER: AtomicUsize = AtomicUsize::new(0);

    unsafe extern "C" fn block_body(_block: Id, timer: Id) {
        BLOCK_FIRED.fetch_add(1, Ordering::SeqCst);
        BLOCK_TIMER.store(timer as usize, Ordering::SeqCst);
    }

    /// A block timer calls its block with the timer, and a one-shot stops
    /// itself as the selector form does.
    #[test]
    fn a_block_timer_passes_itself_to_its_block() {
        crate::bootstrap();
        let block = crate::block::fake::block(block_body as *const c_void);
        BLOCK_FIRED.store(0, Ordering::SeqCst);
        // SAFETY: the prototype is the class method's.
        let timer = unsafe {
            scheduled_block_timer(
                std::ptr::null_mut(),
                objc::sel::get("scheduledTimerWithTimeInterval:repeats:block:"),
                0.005,
                0,
                block.id(),
            )
        };
        for _ in 0..100 {
            if BLOCK_FIRED.load(Ordering::SeqCst) >= 1 {
                break;
            }
            runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, false);
        }
        assert_eq!(BLOCK_FIRED.load(Ordering::SeqCst), 1);
        assert_eq!(BLOCK_TIMER.load(Ordering::SeqCst), timer as usize);
        // SAFETY: `-isValid` is `BOOL (id, SEL)`.
        assert_eq!(unsafe { is_valid(timer, objc::sel::get("isValid")) }, 0);
    }

    /// Cancelling by selector and argument removes only the request made with
    /// that argument; the target's other delayed performs still run.
    #[test]
    fn cancelling_a_delayed_perform_spares_other_arguments() {
        let receiver = target(c"RosemaryTestCancelledPerformTarget", record_argument);
        let kept = target(c"RosemaryTestCancelledPerformKept", once);
        let cancelled = target(c"RosemaryTestCancelledPerformDropped", once);
        CANCEL_ARGUMENTS.lock().unwrap().clear();
        let tick = objc::sel::get("tick:");
        // SAFETY: live objects; `tick:` takes one object.
        unsafe {
            for argument in [cancelled, kept] {
                perform_after_delay(receiver, std::ptr::null(), tick, argument, 0.005);
            }
            cancel_previous_performs_matching(
                std::ptr::null_mut(),
                std::ptr::null(),
                receiver,
                tick,
                cancelled,
            );
        }
        for _ in 0..100 {
            if !CANCEL_ARGUMENTS.lock().unwrap().is_empty() {
                break;
            }
            runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, false);
        }
        assert_eq!(*CANCEL_ARGUMENTS.lock().unwrap(), [kept as usize]);
    }

    /// Cancelling by target alone removes every delayed perform on it.
    #[test]
    fn cancelling_by_target_removes_every_delayed_perform() {
        let receiver = target(c"RosemaryTestCancelAllTarget", count_cancel_all);
        CANCEL_ALL.store(0, Ordering::SeqCst);
        // SAFETY: a live object; `tick:` takes one object.
        unsafe {
            for _ in 0..2 {
                perform_after_delay(
                    receiver,
                    std::ptr::null(),
                    objc::sel::get("tick:"),
                    std::ptr::null_mut(),
                    0.005,
                );
            }
            cancel_previous_performs(std::ptr::null_mut(), std::ptr::null(), receiver);
        }
        for _ in 0..5 {
            runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, false);
        }
        assert_eq!(CANCEL_ALL.load(Ordering::SeqCst), 0);
    }

    // Avoid relying on how quickly a thread reaches the run loop.
    fn make_due(receiver: Id) -> Arc<runloop::Timer> {
        let current = runloop::current();
        let scheduled = SCHEDULED.lock().unwrap();
        let registration = scheduled
            .values()
            .find(|r| r.is_on(&current) && r.payload.timer().target == receiver)
            .expect("scheduled a timer on this loop");
        registration.timer.set_next(std::time::Instant::now());
        Arc::clone(&registration.timer)
    }

    fn delay_tick(receiver: Id) {
        // SAFETY: the test target implements `tick:` with one object argument.
        unsafe {
            perform_after_delay(
                receiver,
                std::ptr::null(),
                objc::sel::get("tick:"),
                receiver,
                0.0,
            );
        }
    }

    fn cancel_ticks(receiver: Id) {
        // SAFETY: the test owns the target until both threads finish.
        unsafe { cancel_previous_performs(std::ptr::null_mut(), std::ptr::null(), receiver) };
    }

    #[test]
    fn delayed_perform_cancellation_only_affects_the_calling_loop() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn tick(_receiver: Id, _sel: Sel, _argument: Id) {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }

        let address = target(c"RosemaryTestPerformLoopTarget", tick) as usize;
        let rendezvous = std::sync::Barrier::new(2);
        std::thread::scope(|scope| {
            scope.spawn(|| {
                let receiver = address as Id;
                delay_tick(receiver);
                make_due(receiver);
                rendezvous.wait();
                rendezvous.wait();
                runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.0, false);
                assert_eq!(CALLS.load(Ordering::SeqCst), 1);

                delay_tick(receiver);
                make_due(receiver);
                cancel_ticks(receiver);
                runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.0, false);
                assert_eq!(CALLS.load(Ordering::SeqCst), 1);
            });
            rendezvous.wait();
            let receiver = address as Id;
            cancel_ticks(receiver);
            // SAFETY: the same selector and argument as the worker's request.
            unsafe {
                cancel_previous_performs_matching(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    receiver,
                    objc::sel::get("tick:"),
                    receiver,
                );
            }
            rendezvous.wait();
        });
        assert_eq!(objc::arc::retain_count(address as Id), 1);
        darwin::call_as_darwin!(objc::arc::release(address as Id));
    }

    const RACE_ROUNDS: usize = 128;

    fn race_delivery<T>(receiver: Id, schedule: impl Fn() -> T, cancel: impl Fn(T)) {
        // Drive the owner's loop elsewhere so cancellation still targets that loop.
        let owner = runloop::current();
        std::thread::scope(|scope| {
            let (start, turns) = std::sync::mpsc::sync_channel(0);
            let (done, finished) = std::sync::mpsc::sync_channel(0);
            scope.spawn(move || {
                for () in turns {
                    owner.run_in_mode(runloop::DEFAULT_MODE, 0.0, false);
                    done.send(()).unwrap();
                }
            });
            for round in 0..RACE_ROUNDS {
                let request = schedule();
                let cf_timer = make_due(receiver);
                start.send(()).unwrap();
                if round == 0 {
                    // Guarantee at least one real delivery before racing the rest.
                    finished.recv().unwrap();
                    cancel(request);
                } else {
                    cancel(request);
                    finished.recv().unwrap();
                }
                assert_eq!(objc::arc::retain_count(receiver), 1);
                // SAFETY: replay CF's committed callback after the last NSTimer release.
                unsafe {
                    fire(
                        Arc::as_ptr(&cf_timer).cast(),
                        cf_timer.info() as *mut c_void,
                    );
                }
            }
        });
    }

    #[test]
    fn one_shot_delivery_can_race_invalidation_and_final_release() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn tick(receiver: Id, _sel: Sel, timer: Id) {
            std::thread::yield_now();
            if timer_of(timer).user_info == receiver {
                CALLS.fetch_add(1, Ordering::SeqCst);
            }
        }

        let receiver = target(c"RosemaryTestInvalidateRaceTarget", tick);
        race_delivery(
            receiver,
            || {
                let pool = objc::arc::pool_push();
                let timer = make(
                    0.0,
                    receiver,
                    objc::sel::get("tick:"),
                    receiver,
                    false,
                    true,
                    true,
                );
                objc::arc::retain(timer);
                darwin::call_as_darwin!(objc::arc::pool_pop(pool));
                timer
            },
            |timer| {
                // SAFETY: this thread owns the last external retain.
                unsafe { invalidate(timer, objc::sel::get("invalidate")) };
                darwin::call_as_darwin!(objc::arc::release(timer));
            },
        );
        assert!((1..=RACE_ROUNDS).contains(&CALLS.load(Ordering::SeqCst)));
        darwin::call_as_darwin!(objc::arc::release(receiver));
    }

    #[test]
    fn delayed_perform_delivery_can_race_cancellation() {
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn tick(_receiver: Id, _sel: Sel, _argument: Id) {
            CALLS.fetch_add(1, Ordering::SeqCst);
        }

        CALLS.store(0, Ordering::SeqCst);
        let receiver = target(c"RosemaryTestPerformRaceTarget", tick);
        race_delivery(
            receiver,
            || delay_tick(receiver),
            |()| cancel_ticks(receiver),
        );
        assert!((1..=RACE_ROUNDS).contains(&CALLS.load(Ordering::SeqCst)));
        darwin::call_as_darwin!(objc::arc::release(receiver));
    }

    /// A date is seconds since Apple's epoch, and the Unix conversion is the
    /// difference between the two - which is the one number here that can be
    /// wrong by thirty years without looking wrong.
    #[test]
    fn a_date_agrees_with_the_unix_epoch() {
        crate::bootstrap();
        let d = date(0.0);
        // SAFETY: both are `double (id, SEL)`.
        unsafe {
            assert_eq!(
                time_interval_since_1970(d, objc::sel::get("timeIntervalSince1970")),
                UNIX_TO_REFERENCE
            );
            assert_eq!(
                time_interval_since_reference(d, objc::sel::get("timeIntervalSinceReferenceDate")),
                0.0
            );
        }
    }
}
