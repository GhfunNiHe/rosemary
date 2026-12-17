//! `NSCondition`: a mutex and a condition variable in one object.

use std::sync::{Condvar, Mutex};
use std::thread::ThreadId;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use objc::object::Id;
use objc::sel::Sel;

use crate::boxed;
use crate::define::methods;

struct State {
    locked: bool,
    owner: Option<ThreadId>,
    /// Bumped by every `-signal` and `-broadcast`, so a waiter can tell a
    /// genuine wakeup from a spurious one.
    generation: u64,
    /// Retained `NSString`, or null.
    name: usize,
}

impl Drop for State {
    fn drop(&mut self) {
        if self.name != 0 {
            // SAFETY: retained when stored.
            objc::arc::release(self.name as Id);
        }
    }
}

impl State {
    fn new() -> Self {
        Self {
            locked: false,
            owner: None,
            generation: 0,
            name: 0,
        }
    }
}

struct Condition {
    state: Mutex<State>,
    /// Signalled when the lock becomes free.
    unlocked: Condvar,
    /// Signalled by `-signal` and `-broadcast`.
    signaled: Condvar,
}

fn condition_class() -> &'static objc::class::Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = boxed::register::<Condition>(c"NSCondition", None);
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const objc::class::Class).expect("a class") }
}

/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn condition<'a>(object: Id) -> Option<&'a Condition> {
    // SAFETY: the caller's guarantee.
    unsafe { boxed::contents(object, condition_class()) }.map(|c| &*c)
}

fn lock_state(condition: &Condition) -> std::sync::MutexGuard<'_, State> {
    condition.state.lock().unwrap_or_else(|e| e.into_inner())
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: an instance of a class registered for `Condition`.
    unsafe {
        boxed::fill(
            receiver,
            Condition {
                state: Mutex::new(State::new()),
                unlocked: Condvar::new(),
                signaled: Condvar::new(),
            },
        )
    };
    receiver
}

unsafe extern "C" fn lock(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return;
    };
    let current = std::thread::current().id();
    let mut state = lock_state(condition);
    while state.locked {
        state = condition
            .unlocked
            .wait(state)
            .unwrap_or_else(|e| e.into_inner());
    }
    state.locked = true;
    state.owner = Some(current);
}

unsafe extern "C" fn unlock(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return;
    };
    let current = std::thread::current().id();
    let mut state = lock_state(condition);
    if state.owner != Some(current) {
        return;
    }
    state.locked = false;
    state.owner = None;
    drop(state);
    condition.unlocked.notify_one();
}

unsafe extern "C" fn try_lock(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return 0;
    };
    let current = std::thread::current().id();
    let mut state = lock_state(condition);
    if state.locked {
        return 0;
    }
    state.locked = true;
    state.owner = Some(current);
    1
}

/// Release the lock and enter the condition wait, returning the generation
/// recorded before the wait.
fn begin_wait(condition: &Condition, state: &mut State) -> u64 {
    state.locked = false;
    state.owner = None;
    condition.unlocked.notify_one();
    state.generation
}

/// Wait for a signal at or after `generation`, then re-acquire the lock.
fn wait_for_generation<'a>(
    condition: &'a Condition,
    mut state: std::sync::MutexGuard<'a, State>,
    generation: u64,
    deadline: Option<Instant>,
) -> (std::sync::MutexGuard<'a, State>, bool) {
    let mut signaled = false;
    loop {
        if state.generation != generation {
            signaled = true;
            break;
        }
        let now = Instant::now();
        let timeout = match deadline {
            Some(deadline) => {
                if now >= deadline {
                    break;
                }
                deadline
                    .saturating_duration_since(now)
                    .min(Duration::from_secs(1))
            }
            // A long wait is split so a signal is still observed promptly if a
            // host wakeup arrives spuriously.
            None => Duration::from_secs(1),
        };
        let (next, _) = condition
            .signaled
            .wait_timeout(state, timeout)
            .unwrap_or_else(|e| e.into_inner());
        state = next;
    }
    let current = std::thread::current().id();
    while state.locked {
        state = condition
            .unlocked
            .wait(state)
            .unwrap_or_else(|e| e.into_inner());
    }
    state.locked = true;
    state.owner = Some(current);
    (state, signaled)
}

unsafe extern "C" fn wait(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return;
    };
    let current = std::thread::current().id();
    let mut state = lock_state(condition);
    if state.owner != Some(current) {
        objc::fail!("-[NSCondition wait]: the condition was not locked by this thread");
    }
    let generation = begin_wait(condition, &mut state);
    let (guard, _) = wait_for_generation(condition, state, generation, None);
    drop(guard);
}

unsafe extern "C" fn wait_until_date(receiver: Id, _sel: Sel, date: Id) -> u8 {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return 0;
    };
    let current = std::thread::current().id();
    let mut state = lock_state(condition);
    if state.owner != Some(current) {
        objc::fail!("-[NSCondition waitUntilDate:]: the condition was not locked by this thread");
    }
    let deadline = crate::timer::interval_since_1970(date).map(|target| {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        Instant::now() + Duration::from_secs_f64((target - now).clamp(0.0, 1_000_000_000.0))
    });
    let generation = begin_wait(condition, &mut state);
    let (guard, signaled) = wait_for_generation(condition, state, generation, deadline);
    drop(guard);
    u8::from(signaled)
}

unsafe extern "C" fn signal(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return;
    };
    let mut state = lock_state(condition);
    state.generation = state.generation.wrapping_add(1);
    drop(state);
    condition.signaled.notify_one();
}

unsafe extern "C" fn broadcast(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return;
    };
    let mut state = lock_state(condition);
    state.generation = state.generation.wrapping_add(1);
    drop(state);
    condition.signaled.notify_all();
}

unsafe extern "C" fn name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return std::ptr::null_mut();
    };
    lock_state(condition).name as Id
}

unsafe extern "C" fn set_name(receiver: Id, _sel: Sel, value: Id) {
    // SAFETY: a live object.
    let Some(condition) = (unsafe { condition(receiver) }) else {
        return;
    };
    let retained = objc::arc::retain(value);
    let old = {
        let mut state = lock_state(condition);
        std::mem::replace(&mut state.name, retained as usize)
    };
    if old != 0 {
        // SAFETY: retained when stored.
        objc::arc::release(old as Id);
    }
}

pub(crate) fn install() {
    let class = condition_class();
    methods!(class, {
        "init" => init, c"@16@0:8";
        "lock" => lock, c"v16@0:8";
        "unlock" => unlock, c"v16@0:8";
        "tryLock" => try_lock, c"B16@0:8";
        "wait" => wait, c"v16@0:8";
        "waitUntilDate:" => wait_until_date, c"B24@0:8@16";
        "signal" => signal, c"v16@0:8";
        "broadcast" => broadcast, c"v16@0:8";
        "name" => name, c"@16@0:8";
        "setName:" => set_name, c"v24@0:8@16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    fn sel(name: &str) -> Sel {
        objc::sel::get(name)
    }

    fn new_condition() -> Id {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSCondition").expect("registered");
        // SAFETY: inherited `+new` allocates and calls `-init`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let object = f(objc::class::ptr(class) as Id, sel("new"));
            assert!(!object.is_null());
            object
        }
    }

    fn send_void(receiver: Id, name: &str) {
        // SAFETY: the named selectors are `void (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name));
        }
    }

    fn send_bool(receiver: Id, name: &str) -> bool {
        // SAFETY: the named selectors are `BOOL (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name)) != 0
        }
    }

    #[test]
    fn try_lock_fails_while_held_and_succeeds_after_unlock() {
        let condition = new_condition();
        assert!(send_bool(condition, "tryLock"));
        assert!(!send_bool(condition, "tryLock"));
        send_void(condition, "unlock");
        assert!(send_bool(condition, "tryLock"));
        send_void(condition, "unlock");
        // SAFETY: a live object created above.
        objc::arc::release(condition);
    }

    #[test]
    fn a_waiter_wakes_after_signal_and_reacquires_the_lock() {
        let condition = new_condition() as usize;
        let ready = Arc::new(AtomicBool::new(false));
        let woke = Arc::new(AtomicBool::new(false));
        let worker_ready = Arc::clone(&ready);
        let worker_woke = Arc::clone(&woke);
        let worker = std::thread::spawn(move || {
            let condition = condition as Id;
            send_void(condition, "lock");
            worker_ready.store(true, Ordering::Release);
            send_void(condition, "wait");
            worker_woke.store(true, Ordering::Release);
            send_void(condition, "unlock");
        });
        while !ready.load(Ordering::Acquire) {
            std::thread::sleep(Duration::from_millis(1));
        }
        // Taking the lock now waits until the worker has entered `-wait` and
        // released it, so the signal cannot be lost.
        send_void(condition as Id, "lock");
        send_void(condition as Id, "signal");
        send_void(condition as Id, "unlock");
        worker.join().expect("worker finished");
        assert!(woke.load(Ordering::Acquire));
        // SAFETY: a live object created above.
        objc::arc::release(condition as Id);
    }

    #[test]
    fn wait_until_past_date_times_out_and_keeps_the_lock() {
        let condition = new_condition();
        send_void(condition, "lock");
        let past = crate::timer::date_since_1970(0.0);
        // SAFETY: `waitUntilDate:` takes an NSDate and returns BOOL.
        let signaled = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                std::mem::transmute(objc::msg::entry());
            f(condition, sel("waitUntilDate:"), past) != 0
        };
        assert!(!signaled);
        // The lock is held again when `waitUntilDate:` returns.
        assert!(!send_bool(condition, "tryLock"));
        send_void(condition, "unlock");
        // SAFETY: live objects.
        objc::arc::release(past);
        objc::arc::release(condition);
    }

    #[test]
    fn name_round_trips() {
        let condition = new_condition();
        let text = crate::string::from_str("work");
        // SAFETY: `setName:` takes an NSString and the text is one.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            f(condition, sel("setName:"), text);
        }
        // SAFETY: `name` is `id (id, SEL)`.
        let stored = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            f(condition, sel("name"))
        };
        assert_eq!(stored, text);
        // SAFETY: both objects are ours.
        objc::arc::release(text);
        objc::arc::release(condition);
    }
}
