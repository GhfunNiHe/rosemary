//! `NSUndoManager`: stacks of undo and redo action groups.

use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use objc::object::Id;
use objc::sel::Sel;

use crate::boxed;
use crate::define::methods;

pub const CHECKPOINT: &str = "NSUndoManagerCheckpointNotification";
pub const WILL_CLOSE_GROUP: &str = "NSUndoManagerWillCloseUndoGroupNotification";
pub const DID_CLOSE_GROUP: &str = "NSUndoManagerDidCloseUndoGroupNotification";
pub const DID_OPEN_GROUP: &str = "NSUndoManagerDidOpenUndoGroupNotification";
pub const WILL_UNDO_CHANGE: &str = "NSUndoManagerWillUndoChangeNotification";
pub const DID_UNDO_CHANGE: &str = "NSUndoManagerDidUndoChangeNotification";
pub const WILL_REDO_CHANGE: &str = "NSUndoManagerWillRedoChangeNotification";
pub const DID_REDO_CHANGE: &str = "NSUndoManagerDidRedoChangeNotification";

/// Zeroing weak reference to an undo target so a target owning its
/// `NSUndoManager` does not form a retain cycle.
struct WeakTarget(*mut Id);

// SAFETY: `objc::arc` weak table operations are synchronized internally.
unsafe impl Send for WeakTarget {}

impl WeakTarget {
    fn new(target: Id) -> Self {
        let slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        objc::arc::init_weak(slot, target);
        Self(slot)
    }

    fn address(&self) -> Id {
        objc::arc::weak_address(self.0)
    }

    fn load_retained(&self) -> Option<Retained> {
        let object = objc::arc::load_weak_retained(self.0);
        if object.is_null() {
            None
        } else {
            Some(Retained(object))
        }
    }
}

impl Drop for WeakTarget {
    fn drop(&mut self) {
        objc::arc::destroy_weak(self.0);
        // SAFETY: allocated by `Box::into_raw` in `WeakTarget::new`.
        unsafe { drop(Box::from_raw(self.0)) };
    }
}

enum Action {
    Invocation {
        target: WeakTarget,
        selector: Sel,
        object: Id,
    },
    /// `void (^)(id target)`, copied.
    Handler { target: WeakTarget, block: Id },
}

impl Action {
    fn target(&self) -> Id {
        match self {
            Action::Invocation { target, .. } | Action::Handler { target, .. } => target.address(),
        }
    }

    fn invoke(&self) {
        match self {
            Action::Invocation {
                target,
                selector,
                object,
            } => {
                if selector.is_null() {
                    return;
                }
                let Some(held_target) = target.load_retained() else {
                    return;
                };
                // SAFETY: undo actions registered through
                // `-registerUndoWithTarget:selector:object:` take one object.
                unsafe {
                    let f: unsafe extern "C" fn(Id, Sel, Id) =
                        std::mem::transmute(objc::msg::entry());
                    f(held_target.0, *selector, *object);
                }
            }
            Action::Handler { target, block } => {
                let Some(held_target) = target.load_retained() else {
                    return;
                };
                // SAFETY: a copied `void (^)(id)`.
                unsafe { crate::block::call_with(*block, held_target.0) };
            }
        }
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        match *self {
            Action::Invocation { object, .. } => {
                if !object.is_null() {
                    // SAFETY: retained when registered.
                    objc::arc::release(object);
                }
            }
            Action::Handler { block, .. } => {
                // SAFETY: copied when registered.
                objc::block::release(block);
            }
        }
    }
}

enum Entry {
    Action(Action),
    Subgroup(Group),
}

impl Entry {
    fn is_empty(&self) -> bool {
        match self {
            Entry::Action(_) => false,
            Entry::Subgroup(group) => group.is_empty(),
        }
    }

    fn action_count(&self) -> usize {
        match self {
            Entry::Action(_) => 1,
            Entry::Subgroup(group) => group.action_count(),
        }
    }

    fn invoke(self) {
        match self {
            Entry::Action(action) => action.invoke(),
            Entry::Subgroup(group) => group.invoke_all(),
        }
    }
}

#[derive(Default)]
struct Group {
    id: u64,
    /// Bumped whenever actions inside an open group are cleared so an
    /// in-flight `-undo`/`-setActionName:` aborts on refilled actions while
    /// `-endUndoGrouping` still closes the cleared explicit grouping frame.
    content_gen: u64,
    entries: Vec<Entry>,
    name: Option<String>,
    /// True when this group originated as an automatic per-event group and
    /// had an explicit group nested inside it.
    is_auto: bool,
}

impl Group {
    fn is_empty(&self) -> bool {
        self.entries.iter().all(Entry::is_empty)
    }

    fn action_count(&self) -> usize {
        self.entries.iter().map(Entry::action_count).sum()
    }

    fn push_action(&mut self, action: Action) {
        self.entries.push(Entry::Action(action));
    }

    fn invoke_all(self) {
        for entry in self.entries.into_iter().rev() {
            entry.invoke();
        }
    }

    fn pop_trailing_subgroup(&mut self) -> Option<Group> {
        if matches!(self.entries.last(), Some(Entry::Subgroup(_))) {
            match self.entries.pop() {
                Some(Entry::Subgroup(group)) => Some(group),
                _ => None,
            }
        } else {
            None
        }
    }
}

fn default_run_loop_modes_array() -> usize {
    let mode = crate::string::from_str(corefoundation::runloop::DEFAULT_MODE);
    let values = [mode as corefoundation::base::CFTypeRef];
    let array = corefoundation::collections::new_array(
        &values,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    ) as usize;
    objc::arc::release(mode);
    array
}

#[derive(Clone, Copy)]
enum ClosingTarget {
    Open(usize),
    Auto,
}

struct State {
    undo_stack: Vec<Group>,
    redo_stack: Vec<Group>,
    /// Explicit groups, outermost at index 0 and innermost last.
    open: Vec<Group>,
    /// The per-run-loop group when no explicit group is open.
    auto_group: Option<Group>,
    pending_name: Option<String>,
    /// Actions registered while undoing, collected as the next redo group.
    redo_collect: Option<Group>,
    /// Actions registered while redoing, collected as the next undo group.
    undo_collect: Option<Group>,
    undoing: bool,
    redoing: bool,
    /// Active across group selection, discarded-action drops, and pre-run
    /// notifications so reentrant `-undo`/`-redo` cannot overtake this group.
    performing: bool,
    /// Active while posting `WILL_CLOSE_GROUP` before detaching a closing
    /// group so a reentrant observer cannot close the same group twice.
    closing: bool,
    /// Identifies which open group is currently closing so `-setActionName:`
    /// inside `WILL_CLOSE_GROUP` names that exact group and post-notification
    /// extraction validates identity against replacement.
    closing_target: Option<ClosingTarget>,
    closing_group_id: Option<u64>,
    closing_content_gen: u64,
    next_group_id: u64,
    levels_of_undo: usize,
    groups_by_event: bool,
    disable_depth: usize,
    action_is_discardable: bool,
    run_loop_modes: usize,
    mode_names: Vec<String>,
    /// The undo manager object, or 0 once deallocated.
    object: usize,
}

// SAFETY: every raw object pointer is retained by this state and released on
// drop; the runtime's objects may be used from any thread.
unsafe impl Send for State {}

impl State {
    fn new(object: Id) -> Self {
        Self {
            undo_stack: Vec::new(),
            redo_stack: Vec::new(),
            open: Vec::new(),
            auto_group: None,
            pending_name: None,
            redo_collect: None,
            undo_collect: None,
            undoing: false,
            redoing: false,
            performing: false,
            closing: false,
            closing_target: None,
            closing_group_id: None,
            closing_content_gen: 0,
            next_group_id: 0,
            levels_of_undo: 0,
            groups_by_event: true,
            disable_depth: 0,
            action_is_discardable: false,
            run_loop_modes: default_run_loop_modes_array(),
            mode_names: vec![corefoundation::runloop::DEFAULT_MODE.to_owned()],
            object: object as usize,
        }
    }

    fn matches_run_loop_mode(&self, active_mode: Option<&str>) -> bool {
        let Some(active) = active_mode else {
            return !self.mode_names.is_empty();
        };
        let main = corefoundation::runloop::main();
        self.mode_names
            .iter()
            .any(|configured| configured == active || main.includes(configured, active))
    }

    fn truncate_levels(&mut self) -> Vec<Group> {
        if self.levels_of_undo == 0 {
            return Vec::new();
        }
        let len = self.undo_stack.len();
        if len > self.levels_of_undo {
            self.undo_stack
                .drain(0..len - self.levels_of_undo)
                .collect()
        } else {
            Vec::new()
        }
    }

    fn push_undo(&mut self, group: Group) -> Vec<Group> {
        if group.is_empty() {
            return Vec::new();
        }
        self.undo_stack.push(group);
        self.truncate_levels()
    }

    fn alloc_group_id(&mut self) -> u64 {
        self.next_group_id = self.next_group_id.wrapping_add(1).max(1);
        self.next_group_id
    }

    fn append(&mut self, action: Action) -> (Option<&'static str>, Vec<Group>) {
        if self.undoing {
            if self.redo_collect.is_none() {
                let id = self.alloc_group_id();
                self.redo_collect = Some(Group {
                    id,
                    ..Group::default()
                });
            }
            self.redo_collect.as_mut().unwrap().push_action(action);
            return (None, Vec::new());
        }
        if self.redoing {
            if self.undo_collect.is_none() {
                let id = self.alloc_group_id();
                self.undo_collect = Some(Group {
                    id,
                    ..Group::default()
                });
            }
            self.undo_collect.as_mut().unwrap().push_action(action);
            return (None, Vec::new());
        }
        if let Some(group) = self.open.last_mut() {
            let discarded = std::mem::take(&mut self.redo_stack);
            group.push_action(action);
            return (None, discarded);
        }
        if self.auto_group.is_some() || self.groups_by_event {
            let discarded = std::mem::take(&mut self.redo_stack);
            let opened = self.auto_group.is_none();
            if self.auto_group.is_none() {
                let id = self.alloc_group_id();
                let name = self.pending_name.take();
                self.auto_group = Some(Group {
                    id,
                    content_gen: 0,
                    entries: Vec::new(),
                    name,
                    is_auto: true,
                });
            }
            self.auto_group.as_mut().unwrap().push_action(action);
            return (opened.then_some(DID_OPEN_GROUP), discarded);
        }
        let mut discarded = std::mem::take(&mut self.redo_stack);
        let id = self.alloc_group_id();
        let group = Group {
            id,
            content_gen: 0,
            entries: vec![Entry::Action(action)],
            name: self.pending_name.take(),
            is_auto: false,
        };
        discarded.extend(self.push_undo(group));
        (None, discarded)
    }

    /// Close the automatic per-event group matching `expected_id`, if it holds
    /// any actions.
    fn close_auto_group_matching(&mut self, expected_id: u64) -> (Option<usize>, Vec<Group>) {
        if self.auto_group.as_ref().is_none_or(|g| g.id != expected_id) {
            return (None, Vec::new());
        }
        let Some(group) = self.auto_group.take() else {
            return (None, Vec::new());
        };
        if group.is_empty() {
            return (None, Vec::new());
        }
        let discarded = self.push_undo(group);
        (Some(self.object), discarded)
    }

    fn grouping_level(&self) -> usize {
        if self.undoing || self.redoing {
            return 1;
        }
        self.open.len() + usize::from(self.auto_group.is_some())
    }

    fn has_undo_actions(&self) -> bool {
        !self.undo_stack.is_empty()
            || self.auto_group.as_ref().is_some_and(|g| !g.is_empty())
            || self.open.iter().any(|g| !g.is_empty())
    }

    fn action_count(&self, groups: &[Group]) -> usize {
        groups.iter().map(Group::action_count).sum()
    }

    fn restore_auto_if_only_open(&mut self) {
        if self.open.len() == 1 && self.open[0].is_auto {
            let auto = self.open.pop().unwrap();
            // Discard an empty automatic parent when event grouping has already
            // been disabled so standalone registrations are not trapped in it.
            if self.groups_by_event || !auto.is_empty() {
                self.auto_group = Some(auto);
            }
        }
    }
}

struct ClosingGuard {
    outer: Arc<Mutex<State>>,
}

impl Drop for ClosingGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.outer);
        state.closing = false;
        state.closing_target = None;
        state.closing_group_id = None;
        state.closing_content_gen = 0;
        if !state.groups_by_event
            && state.open.is_empty()
            && state.auto_group.as_ref().is_some_and(Group::is_empty)
        {
            state.auto_group = None;
        }
    }
}

impl Drop for State {
    fn drop(&mut self) {
        if self.run_loop_modes != 0 {
            // SAFETY: retained when set.
            objc::arc::release(self.run_loop_modes as Id);
        }
    }
}

struct Undo {
    state: Arc<Mutex<State>>,
}

impl Drop for Undo {
    fn drop(&mut self) {
        // Clear `object` under the state mutex before `boxed`'s dealloc
        // proceeds to `finalize`/`free_instance`, so `close_auto_groups` can
        // safely call `retain_if_alive` while holding the mutex.
        lock(&self.state).object = 0;
    }
}

static ACTIVE: Mutex<Vec<Weak<Mutex<State>>>> = Mutex::new(Vec::new());

fn undo_class() -> &'static objc::class::Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = boxed::register::<Undo>(c"NSUndoManager", None);
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const objc::class::Class).expect("a class") }
}

/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn undo_state<'a>(object: Id) -> Option<&'a Arc<Mutex<State>>> {
    // SAFETY: the caller's guarantee.
    unsafe { boxed::contents::<Undo>(object, undo_class()) }.map(|u| &u.state)
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn post(object: usize, name: &str) {
    if object != 0 && !name.is_empty() {
        crate::notification::post(name, object as Id, std::ptr::null_mut());
    }
}

/// Keep a notification sender alive for a whole synchronous operation.
///
/// A synchronous post releases the sender it retained as soon as delivery ends,
/// so an observer that drops the last external reference to the manager would
/// free it before the operation's later posts run. Holding this over the whole
/// method keeps `receiver` valid for each following `post`.
struct Retained(Id);

impl Retained {
    fn new(object: Id) -> Option<Self> {
        // SAFETY: `object` is the receiver of the method being run.
        unsafe { objc::arc::retain_if_alive(object) }.map(Self)
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        // SAFETY: retained in `new`.
        objc::arc::release(self.0);
    }
}

/// Close every manager's automatic group when the run loop finishes a turn.
unsafe extern "C" fn close_auto_groups(
    _observer: corefoundation::base::CFTypeRef,
    _activity: u32,
    _info: *mut std::ffi::c_void,
) {
    let managers: Vec<Arc<Mutex<State>>> = {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        active.retain(|weak| weak.strong_count() > 0);
        active.iter().filter_map(Weak::upgrade).collect()
    };
    let current_mode = corefoundation::runloop::main().current_mode();
    for manager in managers {
        let (held, object, group_id, closing) = {
            let mut state = lock(&manager);
            if state.closing
                || !state.open.is_empty()
                || !state.matches_run_loop_mode(current_mode.as_deref())
            {
                continue;
            }
            if state.auto_group.as_ref().is_some_and(Group::is_empty) {
                state.auto_group = None;
                continue;
            }
            let Some((group_id, content_gen)) =
                state.auto_group.as_ref().map(|g| (g.id, g.content_gen))
            else {
                continue;
            };
            // Retain under the state mutex so concurrent `Undo::drop` cannot
            // retire the manager's storage before `retain_if_alive` runs.
            let Some(held) = Retained::new(state.object as Id) else {
                continue;
            };
            state.closing = true;
            state.closing_target = Some(ClosingTarget::Auto);
            state.closing_group_id = Some(group_id);
            state.closing_content_gen = content_gen;
            let object = state.object;
            (
                held,
                object,
                group_id,
                ClosingGuard {
                    outer: Arc::clone(&manager),
                },
            )
        };
        post(object, WILL_CLOSE_GROUP);
        let (closed, discarded) = {
            let mut state = lock(&manager);
            state.close_auto_group_matching(group_id)
        };
        drop(closing);
        if let Some(object) = closed {
            post(object, DID_CLOSE_GROUP);
            post(object, CHECKPOINT);
        }
        // Drop evicted groups after close notifications complete so an evicted
        // action's `-dealloc` cannot run `-undo` ahead of `DID_CLOSE_GROUP`.
        drop(discarded);
        drop(held);
    }
}

fn auto_close_observer() -> &'static Arc<corefoundation::runloop::Observer> {
    static OBSERVER: OnceLock<Arc<corefoundation::runloop::Observer>> = OnceLock::new();
    OBSERVER.get_or_init(|| {
        use corefoundation::runloop::{COMMON_MODES, activity, main, new_observer};
        let observer = new_observer(
            activity::BEFORE_WAITING | activity::EXIT,
            true,
            0,
            Some(close_auto_groups),
            0,
        );
        main().add_observer(&observer, COMMON_MODES);
        observer
    })
}

/// Put `state` in the registry the run-loop observer walks.
fn watch(state: &Arc<Mutex<State>>) {
    {
        let mut active = ACTIVE.lock().unwrap_or_else(|e| e.into_inner());
        let ptr = Arc::as_ptr(state) as usize;
        if !active
            .iter()
            .any(|weak| weak.as_ptr() as usize == ptr && weak.strong_count() > 0)
        {
            active.push(Arc::downgrade(state));
        }
    }
    let _ = auto_close_observer();
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    let state = Arc::new(Mutex::new(State::new(receiver)));
    // SAFETY: an instance of a class registered for `Undo`.
    unsafe { boxed::fill(receiver, Undo { state }) };
    receiver
}

fn make_invocation(target: Id, selector: Sel, object: Id) -> Option<Action> {
    if target.is_null() || selector.is_null() {
        return None;
    }
    let target = WeakTarget::new(target);
    let object = objc::arc::retain(object);
    Some(Action::Invocation {
        target,
        selector,
        object,
    })
}

fn register(receiver: Id, action: Action) {
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (object, event, discarded_groups, discarded_action) = {
        let mut state = lock(&outer);
        if state.disable_depth > 0 {
            (0, None, Vec::new(), Some(action))
        } else {
            let (event, discarded) = state.append(action);
            if event == Some(DID_OPEN_GROUP) {
                watch(&outer);
            }
            (state.object, event, discarded, None)
        }
    };
    // Deliver DID_OPEN_GROUP before dropping discarded redo actions so a
    // discarded argument's `-dealloc` cannot close the group before observers
    // hear that it opened.
    if let Some(name) = event {
        post(object, name);
    }
    drop(discarded_action);
    drop(discarded_groups);
}

unsafe extern "C" fn register_with_target(
    receiver: Id,
    _sel: Sel,
    target: Id,
    selector: Sel,
    object: Id,
) {
    // Keep the manager alive if dropping discarded redo actions releases the
    // last external reference before `DID_OPEN_GROUP` is posted.
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    let Some(action) = make_invocation(target, selector, object) else {
        return;
    };
    register(receiver, action);
}

unsafe extern "C" fn register_with_handler(receiver: Id, _sel: Sel, target: Id, handler: Id) {
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    if target.is_null() || handler.is_null() {
        return;
    }
    let action = Action::Handler {
        target: WeakTarget::new(target),
        block: objc::block::copy(handler),
    };
    register(receiver, action);
}

unsafe extern "C" fn begin_undo_grouping(receiver: Id, _sel: Sel) {
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let object = {
        let mut state = lock(&outer);
        // Reject grouping changes while a top-level close is notifying
        // `WILL_CLOSE_GROUP` so balanced begin/end inside an observer cannot
        // move an automatic group into `open` while `end_undo_grouping` is
        // suppressed.
        if state.closing {
            return;
        }
        // An automatic group already at the top level becomes the outer
        // group a new explicit group nests inside.
        if state.open.is_empty() {
            if let Some(mut auto) = state.auto_group.take() {
                auto.is_auto = true;
                state.open.push(auto);
            }
        }
        let at_top = state.open.is_empty();
        let id = state.alloc_group_id();
        let group = Group {
            id,
            content_gen: 0,
            entries: Vec::new(),
            name: if at_top {
                state.pending_name.take()
            } else {
                None
            },
            is_auto: false,
        };
        state.open.push(group);
        state.object
    };
    post(object, DID_OPEN_GROUP);
}

unsafe extern "C" fn end_undo_grouping(receiver: Id, _sel: Sel) {
    // Keep the manager alive across the close notifications: a later one could
    // otherwise run after an observer freed the manager in an earlier one.
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (object, closing_target, closing_id, closing) = {
        let mut state = lock(&outer);
        if state.closing {
            return;
        }
        if state.open.len() > 1 {
            // Closing a nested explicit group preserves its subgroup boundary
            // inside its parent so `undoNestedGroup` can still target it.
            let group = state.open.pop().unwrap();
            if !group.is_empty()
                && let Some(parent) = state.open.last_mut()
            {
                parent.entries.push(Entry::Subgroup(group));
            }
            // When the last nested explicit group ends inside an automatic
            // parent, return that parent to `auto_group` so the run-loop
            // observer still closes it at the end of the event turn.
            state.restore_auto_if_only_open();
            return;
        }
        let closing_info = if state.open.len() == 1 {
            (!state.open[0].is_empty()).then_some((
                ClosingTarget::Open(0),
                state.open[0].id,
                state.open[0].content_gen,
            ))
        } else {
            state
                .auto_group
                .as_ref()
                .filter(|g| !g.is_empty())
                .map(|g| (ClosingTarget::Auto, g.id, g.content_gen))
        };
        let Some((target, group_id, content_gen)) = closing_info else {
            if state.open.len() == 1 {
                state.open.pop();
            } else {
                state.auto_group = None;
            }
            return;
        };
        state.closing = true;
        state.closing_target = Some(target);
        state.closing_group_id = Some(group_id);
        state.closing_content_gen = content_gen;
        (
            state.object,
            target,
            group_id,
            ClosingGuard {
                outer: Arc::clone(&outer),
            },
        )
    };
    // Deliver WILL_CLOSE_GROUP while the closing group is still open so
    // observers see `groupingLevel > 0` and `-setActionName:` names it.
    post(object, WILL_CLOSE_GROUP);
    let (closed_top, discarded) = {
        let mut state = lock(&outer);
        match closing_target {
            ClosingTarget::Auto => {
                let (closed, discarded) = state.close_auto_group_matching(closing_id);
                (closed.is_some(), discarded)
            }
            ClosingTarget::Open(_) => {
                if state.open.first().is_none_or(|g| g.id != closing_id) {
                    (false, Vec::new())
                } else {
                    while state.open.len() > 1 {
                        let inner = state.open.pop().unwrap();
                        if !inner.is_empty() {
                            state
                                .open
                                .last_mut()
                                .unwrap()
                                .entries
                                .push(Entry::Subgroup(inner));
                        }
                    }
                    let group = state.open.pop().unwrap();
                    let nonempty = !group.is_empty();
                    let discarded = if nonempty {
                        state.push_undo(group)
                    } else {
                        Vec::new()
                    };
                    (nonempty, discarded)
                }
            }
        }
    };
    drop(closing);
    if closed_top {
        post(object, DID_CLOSE_GROUP);
        post(object, CHECKPOINT);
    }
    drop(discarded);
}

/// Identify which open non-empty group `perform(..., nested, true)` will close
/// before undoing it (and therefore needs a pre-detach `WILL_CLOSE_GROUP`).
fn perform_closing_target(state: &State, nested: bool) -> Option<(ClosingTarget, u64, u64)> {
    if nested {
        if let Some(innermost) = state.open.last() {
            if matches!(innermost.entries.last(), Some(Entry::Subgroup(_))) {
                return None;
            }
            return (!innermost.is_empty()).then_some((
                ClosingTarget::Open(state.open.len() - 1),
                innermost.id,
                innermost.content_gen,
            ));
        }
        if let Some(auto) = state.auto_group.as_ref() {
            if matches!(auto.entries.last(), Some(Entry::Subgroup(_))) {
                return None;
            }
            return (!auto.is_empty()).then_some((ClosingTarget::Auto, auto.id, auto.content_gen));
        }
        return None;
    }
    if state.open.iter().any(|g| !g.is_empty()) {
        Some((
            ClosingTarget::Open(0),
            state.open[0].id,
            state.open[0].content_gen,
        ))
    } else {
        state
            .auto_group
            .as_ref()
            .filter(|g| !g.is_empty())
            .map(|auto| (ClosingTarget::Auto, auto.id, auto.content_gen))
    }
}

/// Extract the exact group selected before `WILL_CLOSE_GROUP`; if an observer
/// emptied or replaced it, abort instead of popping an unrelated older group.
fn extract_closing_group(
    state: &mut State,
    target: ClosingTarget,
    group_id: u64,
    content_gen: u64,
    nested: bool,
) -> (Option<Group>, bool, Vec<Group>) {
    match target {
        ClosingTarget::Open(idx) => {
            if nested {
                if state.open.len() != idx + 1
                    || state.open[idx].id != group_id
                    || state.open[idx].content_gen != content_gen
                {
                    return (None, false, Vec::new());
                }
                let popped = state.open.pop().unwrap();
                state.restore_auto_if_only_open();
                if popped.is_empty() {
                    return (None, false, Vec::new());
                }
                return (Some(popped), true, Vec::new());
            }
            if state
                .open
                .first()
                .is_none_or(|g| g.id != group_id || g.content_gen != content_gen)
            {
                return (None, false, Vec::new());
            }
            while state.open.len() > 1 {
                let inner = state.open.pop().unwrap();
                if !inner.is_empty() {
                    state
                        .open
                        .last_mut()
                        .unwrap()
                        .entries
                        .push(Entry::Subgroup(inner));
                }
            }
            let top = state.open.pop().unwrap();
            if top.is_empty() {
                return (None, false, Vec::new());
            }
            let discarded = state.push_undo(top);
            (state.undo_stack.pop(), true, discarded)
        }
        ClosingTarget::Auto => {
            if state
                .auto_group
                .as_ref()
                .is_none_or(|g| g.id != group_id || g.content_gen != content_gen)
            {
                return (None, false, Vec::new());
            }
            let auto = state.auto_group.take().unwrap();
            if auto.is_empty() {
                return (None, false, Vec::new());
            }
            // A top-level automatic group obeys `levelsOfUndo` even under
            // `-undoNestedGroup`.
            let discarded = state.push_undo(auto);
            (state.undo_stack.pop(), true, discarded)
        }
    }
}

/// Take the group to undo or redo, returning whether an open/automatic group
/// was closed and any discarded groups so the caller drops them outside lock.
fn take_group(state: &mut State, nested: bool, undo: bool) -> (Option<Group>, bool, Vec<Group>) {
    if !undo {
        return (state.redo_stack.pop(), false, Vec::new());
    }
    if nested {
        if let Some(innermost) = state.open.last_mut() {
            if let Some(subgroup) = innermost.pop_trailing_subgroup() {
                return (Some(subgroup), false, Vec::new());
            }
            let popped = state.open.pop();
            let closed = popped.as_ref().is_some_and(|g| !g.is_empty());
            state.restore_auto_if_only_open();
            return (popped, closed, Vec::new());
        }
        if let Some(auto) = state.auto_group.as_mut() {
            if let Some(subgroup) = auto.pop_trailing_subgroup() {
                if !state.groups_by_event && state.open.is_empty() && auto.is_empty() {
                    state.auto_group = None;
                }
                return (Some(subgroup), false, Vec::new());
            }
            let Some(auto) = state.auto_group.take() else {
                return (None, false, Vec::new());
            };
            if auto.is_empty() {
                return (None, false, Vec::new());
            }
            let discarded = state.push_undo(auto);
            return (state.undo_stack.pop(), true, discarded);
        }
        return (state.undo_stack.pop(), false, Vec::new());
    }
    let mut discarded = Vec::new();
    let mut closed_group = false;
    if !state.open.is_empty() {
        while state.open.len() > 1 {
            let inner = state.open.pop().unwrap();
            if !inner.is_empty() {
                state
                    .open
                    .last_mut()
                    .unwrap()
                    .entries
                    .push(Entry::Subgroup(inner));
            }
        }
        let top = state.open.pop().unwrap();
        closed_group = !top.is_empty();
        discarded.extend(state.push_undo(top));
    } else if let Some(auto) = state.auto_group.take() {
        closed_group = !auto.is_empty();
        discarded.extend(state.push_undo(auto));
    }
    (state.undo_stack.pop(), closed_group, discarded)
}

fn run_group(
    outer: Arc<Mutex<State>>,
    object: usize,
    group: Group,
    undo: bool,
) -> Option<&'static str> {
    let (will, did) = match undo {
        true => (WILL_UNDO_CHANGE, DID_UNDO_CHANGE),
        false => (WILL_REDO_CHANGE, DID_REDO_CHANGE),
    };
    post(object, will);
    {
        let mut state = lock(&outer);
        let id = state.alloc_group_id();
        if undo {
            state.undoing = true;
            state.redo_collect = Some(Group {
                id,
                content_gen: 0,
                entries: Vec::new(),
                name: group.name.clone(),
                is_auto: false,
            });
        } else {
            state.redoing = true;
            state.undo_collect = Some(Group {
                id,
                content_gen: 0,
                entries: Vec::new(),
                name: group.name.clone(),
                is_auto: false,
            });
        }
    }
    group.invoke_all();
    let discarded = {
        let mut state = lock(&outer);
        if undo {
            state.undoing = false;
            if let Some(collect) = state.redo_collect.take()
                && !collect.is_empty()
            {
                state.redo_stack.push(collect);
            }
            Vec::new()
        } else {
            state.redoing = false;
            if let Some(collect) = state.undo_collect.take()
                && !collect.is_empty()
            {
                if let Some(parent) = state.open.last_mut() {
                    parent.entries.push(Entry::Subgroup(collect));
                    Vec::new()
                } else if let Some(auto) = state.auto_group.as_mut() {
                    auto.entries.push(Entry::Subgroup(collect));
                    Vec::new()
                } else {
                    state.undo_stack.push(collect);
                    state.truncate_levels()
                }
            } else {
                Vec::new()
            }
        }
    };
    drop(discarded);
    Some(did)
}

struct PerformGuard {
    outer: Arc<Mutex<State>>,
}

impl Drop for PerformGuard {
    fn drop(&mut self) {
        lock(&self.outer).performing = false;
    }
}

fn perform(receiver: Id, nested: bool, undo: bool) {
    // Keep the manager alive across every close/will/did post an observer could
    // otherwise turn into a use-after-free between.
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    enum PerformPlan {
        WillClose {
            object: usize,
            target: ClosingTarget,
            group_id: u64,
            content_gen: u64,
            performing: PerformGuard,
            closing: ClosingGuard,
        },
        Extracted {
            object: usize,
            performing: PerformGuard,
            group: Option<Group>,
            closed_group: bool,
            discarded: Vec<Group>,
        },
    }
    let plan = {
        let mut state = lock(&outer);
        if state.undoing || state.redoing || state.performing || state.closing {
            return;
        }
        state.performing = true;
        let performing = PerformGuard {
            outer: Arc::clone(&outer),
        };
        let object = state.object;
        if let Some((target, group_id, content_gen)) = undo
            .then(|| perform_closing_target(&state, nested))
            .flatten()
        {
            state.closing = true;
            state.closing_target = Some(target);
            state.closing_group_id = Some(group_id);
            state.closing_content_gen = content_gen;
            PerformPlan::WillClose {
                object,
                target,
                group_id,
                content_gen,
                performing,
                closing: ClosingGuard {
                    outer: Arc::clone(&outer),
                },
            }
        } else {
            let (group, closed_group, discarded) = take_group(&mut state, nested, undo);
            PerformPlan::Extracted {
                object,
                performing,
                group,
                closed_group,
                discarded,
            }
        }
    };
    let (object, performing, group, closed_group, discarded) = match plan {
        PerformPlan::WillClose {
            object,
            target,
            group_id,
            content_gen,
            performing,
            closing,
        } => {
            post(object, WILL_CLOSE_GROUP);
            let (group, closed_group, discarded) = {
                let mut state = lock(&outer);
                // Extract the exact closing target; if an observer emptied or
                // replaced it during WILL_CLOSE_GROUP, abort cleanly instead of
                // popping an unrelated older group from the undo stack.
                extract_closing_group(&mut state, target, group_id, content_gen, nested)
            };
            drop(closing);
            (object, performing, group, closed_group, discarded)
        }
        PerformPlan::Extracted {
            object,
            performing,
            group,
            closed_group,
            discarded,
        } => (object, performing, group, closed_group, discarded),
    };
    if closed_group {
        post(object, DID_CLOSE_GROUP);
        post(object, CHECKPOINT);
    }
    drop(discarded);
    let Some(group) = group else {
        return;
    };
    if group.is_empty() {
        // An empty open group popped above has nothing to undo; a closed stack
        // group is not empty by construction.
        return;
    }
    let event = run_group(Arc::clone(&outer), object, group, undo);
    drop(performing);
    if let Some(event) = event {
        post(object, event);
    }
}

unsafe extern "C" fn undo(receiver: Id, _sel: Sel) {
    perform(receiver, false, true);
}

unsafe extern "C" fn undo_nested_group(receiver: Id, _sel: Sel) {
    perform(receiver, true, true);
}

unsafe extern "C" fn redo(receiver: Id, _sel: Sel) {
    perform(receiver, false, false);
}

unsafe extern "C" fn can_undo(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    let state = lock(outer);
    u8::from(!state.undoing && !state.redoing && state.has_undo_actions())
}

unsafe extern "C" fn can_redo(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    let state = lock(outer);
    u8::from(!state.undoing && !state.redoing && !state.redo_stack.is_empty())
}

unsafe extern "C" fn is_undoing(receiver: Id, _sel: Sel) -> u8 {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    u8::from(lock(outer).undoing)
}

unsafe extern "C" fn is_redoing(receiver: Id, _sel: Sel) -> u8 {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    u8::from(lock(outer).redoing)
}

unsafe extern "C" fn grouping_level(receiver: Id, _sel: Sel) -> isize {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    let level = lock(outer).grouping_level();
    level as isize
}

unsafe extern "C" fn undo_count(receiver: Id, _sel: Sel) -> usize {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    let state = lock(outer);
    state.action_count(&state.undo_stack)
        + state.action_count(&state.open)
        + state.auto_group.as_ref().map_or(0, Group::action_count)
}

unsafe extern "C" fn redo_count(receiver: Id, _sel: Sel) -> usize {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    let state = lock(outer);
    state.action_count(&state.redo_stack)
}

unsafe extern "C" fn remove_all_actions(receiver: Id, _sel: Sel) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let discarded = {
        let mut state = lock(&outer);
        let mut discarded = std::mem::take(&mut state.undo_stack);
        discarded.extend(std::mem::take(&mut state.redo_stack));
        if let Some(auto) = state.auto_group.take() {
            discarded.push(auto);
        }
        if let Some(collect) = state.redo_collect.take() {
            discarded.push(collect);
        }
        if let Some(collect) = state.undo_collect.take() {
            discarded.push(collect);
        }
        for group in &mut state.open {
            group.content_gen = group.content_gen.wrapping_add(1);
            if !group.entries.is_empty() {
                discarded.push(Group {
                    id: 0,
                    content_gen: 0,
                    entries: std::mem::take(&mut group.entries),
                    name: None,
                    is_auto: false,
                });
            }
        }
        // Foundation's `-removeAllActions` re-enables undo registration.
        state.disable_depth = 0;
        discarded
    };
    // Drop discarded actions outside the mutex so releasing a retained manager
    // argument cannot re-enter `Undo::drop` under the same lock.
    drop(discarded);
}

fn extract_target_actions(group: &mut Group, target: Id, discarded: &mut Vec<Action>) {
    let mut kept = Vec::with_capacity(group.entries.len());
    for entry in group.entries.drain(..) {
        match entry {
            Entry::Action(action) => {
                if !target.is_null() && action.target() == target {
                    discarded.push(action);
                } else {
                    kept.push(Entry::Action(action));
                }
            }
            Entry::Subgroup(mut sub) => {
                extract_target_actions(&mut sub, target, discarded);
                if !sub.is_empty() {
                    kept.push(Entry::Subgroup(sub));
                }
            }
        }
    }
    group.entries = kept;
}

unsafe extern "C" fn remove_all_actions_with_target(receiver: Id, _sel: Sel, target: Id) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let discarded = {
        let mut state = lock(&outer);
        let mut discarded = Vec::new();
        for group in &mut state.undo_stack {
            extract_target_actions(group, target, &mut discarded);
        }
        for group in &mut state.redo_stack {
            extract_target_actions(group, target, &mut discarded);
        }
        let mut emptied_any_open = false;
        for group in &mut state.open {
            let had_actions = !group.is_empty();
            extract_target_actions(group, target, &mut discarded);
            if had_actions && group.is_empty() {
                group.content_gen = group.content_gen.wrapping_add(1);
                emptied_any_open = true;
            }
        }
        if emptied_any_open && let Some(outer) = state.open.first_mut() {
            outer.content_gen = outer.content_gen.wrapping_add(1);
        }
        if let Some(auto) = state.auto_group.as_mut() {
            let had_actions = !auto.is_empty();
            extract_target_actions(auto, target, &mut discarded);
            if had_actions && auto.is_empty() {
                auto.content_gen = auto.content_gen.wrapping_add(1);
            }
        }
        if let Some(collect) = state.redo_collect.as_mut() {
            extract_target_actions(collect, target, &mut discarded);
        }
        if let Some(collect) = state.undo_collect.as_mut() {
            extract_target_actions(collect, target, &mut discarded);
        }
        state.undo_stack.retain(|g| !g.is_empty());
        state.redo_stack.retain(|g| !g.is_empty());
        if !state.groups_by_event
            && !state.closing
            && state.open.is_empty()
            && state.auto_group.as_ref().is_some_and(Group::is_empty)
        {
            state.auto_group = None;
        }
        discarded
    };
    drop(discarded);
}

fn string_from_option(value: Option<&str>) -> Id {
    let text = value.unwrap_or("");
    // SAFETY: a fresh string; the caller is a method returning autoreleased.
    unsafe {
        corefoundation::api::CFAutorelease(
            crate::string::from_str(text) as corefoundation::base::CFTypeRef
        ) as Id
    }
}

unsafe extern "C" fn undo_action_name(receiver: Id, _sel: Sel) -> Id {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return string_from_option(None);
    };
    let state = lock(outer);
    let name = state
        .open
        .first()
        .and_then(|g| g.name.as_deref())
        .or_else(|| state.auto_group.as_ref().and_then(|g| g.name.as_deref()))
        .or_else(|| state.undo_stack.last().and_then(|g| g.name.as_deref()));
    string_from_option(name)
}

unsafe extern "C" fn redo_action_name(receiver: Id, _sel: Sel) -> Id {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return string_from_option(None);
    };
    let state = lock(outer);
    let name = state.redo_stack.last().and_then(|g| g.name.as_deref());
    string_from_option(name)
}

unsafe extern "C" fn set_action_name(receiver: Id, _sel: Sel, name: Id) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let text = if name.is_null() {
        None
    } else {
        let bytes = unsafe { crate::string::bytes(name) };
        Some(String::from_utf8_lossy(&bytes).into_owned())
    };
    let mut state = lock(outer);
    match (state.closing_target, state.closing_group_id) {
        (Some(ClosingTarget::Open(idx)), Some(id)) => {
            if state
                .open
                .get(idx)
                .is_some_and(|g| g.id == id && g.content_gen == state.closing_content_gen)
            {
                state.open[idx].name = text;
            }
        }
        (Some(ClosingTarget::Auto), Some(id)) => {
            if state
                .auto_group
                .as_ref()
                .is_some_and(|g| g.id == id && g.content_gen == state.closing_content_gen)
            {
                state.auto_group.as_mut().unwrap().name = text;
            }
        }
        _ => {
            if let Some(group) = state.open.first_mut() {
                group.name = text;
            } else if let Some(group) = state.auto_group.as_mut() {
                group.name = text;
            } else {
                state.pending_name = text;
            }
        }
    }
}

unsafe extern "C" fn set_groups_by_event(receiver: Id, _sel: Sel, flag: u8) {
    // Keep the manager alive across the will-close/did-close pair.
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (object, group_id, closing) = {
        let mut state = lock(&outer);
        state.groups_by_event = flag != 0;
        if state.groups_by_event || state.closing || !state.open.is_empty() {
            return;
        }
        if state.auto_group.as_ref().is_some_and(Group::is_empty) {
            state.auto_group = None;
            return;
        }
        let Some((group_id, content_gen)) =
            state.auto_group.as_ref().map(|g| (g.id, g.content_gen))
        else {
            return;
        };
        state.closing = true;
        state.closing_target = Some(ClosingTarget::Auto);
        state.closing_group_id = Some(group_id);
        state.closing_content_gen = content_gen;
        (
            state.object,
            group_id,
            ClosingGuard {
                outer: Arc::clone(&outer),
            },
        )
    };
    post(object, WILL_CLOSE_GROUP);
    let (closed, discarded) = {
        let mut state = lock(&outer);
        state.close_auto_group_matching(group_id)
    };
    drop(closing);
    if closed.is_some() {
        post(object, DID_CLOSE_GROUP);
    }
    drop(discarded);
}

unsafe extern "C" fn groups_by_event(receiver: Id, _sel: Sel) -> u8 {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    u8::from(lock(outer).groups_by_event)
}

unsafe extern "C" fn set_levels_of_undo(receiver: Id, _sel: Sel, levels: usize) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let discarded = {
        let mut state = lock(&outer);
        state.levels_of_undo = levels;
        state.truncate_levels()
    };
    drop(discarded);
}

unsafe extern "C" fn levels_of_undo(receiver: Id, _sel: Sel) -> usize {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    lock(outer).levels_of_undo
}

unsafe extern "C" fn disable_undo_registration(receiver: Id, _sel: Sel) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let mut state = lock(outer);
    state.disable_depth = state.disable_depth.saturating_add(1);
}

unsafe extern "C" fn enable_undo_registration(receiver: Id, _sel: Sel) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let mut state = lock(outer);
    state.disable_depth = state.disable_depth.saturating_sub(1);
}

unsafe extern "C" fn is_undo_registration_enabled(receiver: Id, _sel: Sel) -> u8 {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    u8::from(lock(outer).disable_depth == 0)
}

unsafe extern "C" fn set_action_is_discardable(receiver: Id, _sel: Sel, flag: u8) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    lock(outer).action_is_discardable = flag != 0;
}

unsafe extern "C" fn action_is_discardable(receiver: Id, _sel: Sel) -> u8 {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return 0;
    };
    u8::from(lock(outer).action_is_discardable)
}

unsafe extern "C" fn set_run_loop_modes(receiver: Id, _sel: Sel, modes: Id) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (copied, names) = if modes.is_null() {
        (
            default_run_loop_modes_array(),
            vec![corefoundation::runloop::DEFAULT_MODE.to_owned()],
        )
    } else {
        // SAFETY: `modes` is an `NSArray` of `NSString` mode names.
        let (values, names): (Vec<corefoundation::base::CFTypeRef>, Vec<String>) =
            unsafe { corefoundation::collections::array(modes as _) }
                .map(|arr| {
                    let values = arr.values.clone();
                    let names = arr
                        .values
                        .iter()
                        .filter_map(|&v| {
                            if v.is_null() {
                                return None;
                            }
                            let bytes = unsafe { crate::string::bytes(v as Id) };
                            Some(String::from_utf8_lossy(&bytes).into_owned())
                        })
                        .collect();
                    (values, names)
                })
                .unwrap_or_default();
        let copy = corefoundation::collections::new_array(
            &values,
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        ) as usize;
        (copy, names)
    };
    let observer = auto_close_observer();
    let main = corefoundation::runloop::main();
    for mode in &names {
        main.add_observer(observer, mode);
    }
    let old = {
        let mut state = lock(&outer);
        state.mode_names = names;
        std::mem::replace(&mut state.run_loop_modes, copied)
    };
    if old != 0 {
        // SAFETY: retained when set.
        objc::arc::release(old as Id);
    }
}

unsafe extern "C" fn run_loop_modes(receiver: Id, _sel: Sel) -> Id {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    let retained = {
        let state = lock(outer);
        objc::arc::retain(state.run_loop_modes as Id)
    };
    objc::arc::autorelease(retained)
}

pub(crate) fn install() {
    let class = undo_class();
    methods!(class, {
        "init" => init, c"@16@0:8";
        "registerUndoWithTarget:selector:object:" => register_with_target, c"v40@0:8@16:24@32";
        "registerUndoWithTarget:handler:" => register_with_handler, c"v32@0:8@16@?24";
        "beginUndoGrouping" => begin_undo_grouping, c"v16@0:8";
        "endUndoGrouping" => end_undo_grouping, c"v16@0:8";
        "undo" => undo, c"v16@0:8";
        "undoNestedGroup" => undo_nested_group, c"v16@0:8";
        "redo" => redo, c"v16@0:8";
        "canUndo" => can_undo, c"B16@0:8";
        "canRedo" => can_redo, c"B16@0:8";
        "isUndoing" => is_undoing, c"B16@0:8";
        "isRedoing" => is_redoing, c"B16@0:8";
        "groupingLevel" => grouping_level, c"q16@0:8";
        "undoCount" => undo_count, c"Q16@0:8";
        "redoCount" => redo_count, c"Q16@0:8";
        "removeAllActions" => remove_all_actions, c"v16@0:8";
        "removeAllActionsWithTarget:" => remove_all_actions_with_target, c"v24@0:8@16";
        "undoActionName" => undo_action_name, c"@16@0:8";
        "redoActionName" => redo_action_name, c"@16@0:8";
        "setActionName:" => set_action_name, c"v24@0:8@16";
        "setGroupsByEvent:" => set_groups_by_event, c"v20@0:8B16";
        "groupsByEvent" => groups_by_event, c"B16@0:8";
        "setLevelsOfUndo:" => set_levels_of_undo, c"v24@0:8Q16";
        "levelsOfUndo" => levels_of_undo, c"Q16@0:8";
        "disableUndoRegistration" => disable_undo_registration, c"v16@0:8";
        "enableUndoRegistration" => enable_undo_registration, c"v16@0:8";
        "isUndoRegistrationEnabled" => is_undo_registration_enabled, c"B16@0:8";
        "setActionIsDiscardable:" => set_action_is_discardable, c"v20@0:8B16";
        "actionIsDiscardable" => action_is_discardable, c"B16@0:8";
        "setRunLoopModes:" => set_run_loop_modes, c"v24@0:8@16";
        "runLoopModes" => run_loop_modes, c"@16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};

    fn sel(name: &str) -> Sel {
        objc::sel::get(name)
    }

    fn new_manager() -> Id {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSUndoManager").expect("registered");
        // SAFETY: inherited `+new` allocates and calls `-init`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let object = f(objc::class::ptr(class) as Id, sel("new"));
            assert!(!object.is_null());
            object
        }
    }

    fn send_bool(receiver: Id, name: &str) -> bool {
        // SAFETY: the named selectors are `BOOL (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name)) != 0
        }
    }

    fn send_void(receiver: Id, name: &str) {
        // SAFETY: the named selectors are `void (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name));
        }
    }

    fn send_obj(receiver: Id, name: &str, argument: Id) {
        // SAFETY: the named selectors are `void (id, SEL, id)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name), argument);
        }
    }

    fn send_bool_arg(receiver: Id, name: &str, flag: bool) {
        // SAFETY: `setGroupsByEvent:` is `void (id, SEL, BOOL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, u8) = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name), u8::from(flag));
        }
    }

    fn send_usize(receiver: Id, name: &str) -> usize {
        // SAFETY: `undoCount` and `redoCount` are `NSUInteger (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name))
        }
    }

    fn send_isize(receiver: Id, name: &str) -> isize {
        // SAFETY: `groupingLevel` is `NSInteger (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> isize = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name))
        }
    }

    fn send_id(receiver: Id, name: &str) -> Id {
        // SAFETY: the named selectors are `id (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            f(receiver, sel(name))
        }
    }

    static VALUE: AtomicI64 = AtomicI64::new(0);
    static MANAGER: AtomicUsize = AtomicUsize::new(0);
    /// The tests share `VALUE`, `MANAGER` and the target class.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    /// `-adjust:` adds its argument to `VALUE` and registers the inverse undo
    /// action on the manager in `MANAGER`.
    unsafe extern "C" fn adjust(receiver: Id, _sel: Sel, delta: Id) {
        let delta = unsafe { crate::number_of(delta) }.unwrap_or(0);
        VALUE.fetch_add(delta, Ordering::SeqCst);
        let manager = MANAGER.load(Ordering::SeqCst) as Id;
        if manager.is_null() {
            return;
        }
        let inverse = crate::number(-delta);
        // SAFETY: `-registerUndoWithTarget:selector:object:`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                manager,
                sel("registerUndoWithTarget:selector:object:"),
                receiver,
                sel("adjust:"),
                inverse,
            );
        }
    }

    fn target() -> Id {
        static CLASS: OnceLock<usize> = OnceLock::new();
        let class = *CLASS.get_or_init(|| {
            let class = corefoundation::base::register(
                c"RosemaryUndoTestTarget",
                None,
                size_of::<usize>(),
                false,
            );
            class.replace_method(
                sel("adjust:"),
                adjust as *const std::ffi::c_void,
                c"v24@0:8@16",
            );
            objc::class::ptr(class) as usize
        });
        // SAFETY: the class is registered above.
        unsafe {
            objc::object::create_instance(
                objc::class::from_ptr(class as *const objc::class::Class).expect("a class"),
                0,
            )
        }
    }

    fn adjust_by(target: Id, delta: i64) {
        let number = crate::number(delta);
        send_obj(target, "adjust:", number);
    }

    #[test]
    fn an_action_undoes_and_redoes() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        VALUE.store(10, Ordering::SeqCst);
        let manager = new_manager();
        MANAGER.store(manager as usize, Ordering::SeqCst);
        let target = target();
        send_bool_arg(manager, "setGroupsByEvent:", false);
        adjust_by(target, 5);
        assert_eq!(VALUE.load(Ordering::SeqCst), 15);
        assert!(send_bool(manager, "canUndo"));
        assert!(!send_bool(manager, "canRedo"));
        assert_eq!(send_usize(manager, "undoCount"), 1);

        send_void(manager, "undo");
        assert_eq!(VALUE.load(Ordering::SeqCst), 10);
        assert!(!send_bool(manager, "canUndo"));
        assert!(send_bool(manager, "canRedo"));
        assert_eq!(send_usize(manager, "redoCount"), 1);

        send_void(manager, "redo");
        assert_eq!(VALUE.load(Ordering::SeqCst), 15);
        assert!(send_bool(manager, "canUndo"));
        assert!(!send_bool(manager, "canRedo"));

        MANAGER.store(0, Ordering::SeqCst);
        // SAFETY: objects created by this test.
        objc::arc::release(target);
        objc::arc::release(manager);
    }

    #[test]
    fn groups_keep_names_and_remove_their_actions() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        VALUE.store(0, Ordering::SeqCst);
        let manager = new_manager();
        MANAGER.store(manager as usize, Ordering::SeqCst);
        let target = target();
        send_bool_arg(manager, "setGroupsByEvent:", false);

        send_void(manager, "beginUndoGrouping");
        assert_eq!(send_isize(manager, "groupingLevel"), 1);
        let name = crate::string::from_str("typing");
        send_obj(manager, "setActionName:", name);
        adjust_by(target, 2);
        send_void(manager, "endUndoGrouping");
        assert_eq!(send_isize(manager, "groupingLevel"), 0);

        let undo_name = send_id(manager, "undoActionName");
        // SAFETY: an autoreleased string.
        assert_eq!(unsafe { crate::string::bytes(undo_name) }, b"typing");

        send_void(manager, "undo");
        assert_eq!(VALUE.load(Ordering::SeqCst), 0);
        let redo_name = send_id(manager, "redoActionName");
        // SAFETY: an autoreleased string.
        assert_eq!(unsafe { crate::string::bytes(redo_name) }, b"typing");

        send_obj(manager, "removeAllActionsWithTarget:", target);
        assert!(!send_bool(manager, "canRedo"));
        assert_eq!(send_usize(manager, "redoCount"), 0);

        MANAGER.store(0, Ordering::SeqCst);
        // SAFETY: objects created by this test.
        objc::arc::release(name);
        objc::arc::release(target);
        objc::arc::release(manager);
    }

    #[test]
    fn disabled_registration_drops_new_actions() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let manager = new_manager();
        MANAGER.store(manager as usize, Ordering::SeqCst);
        let target = target();
        send_bool_arg(manager, "setGroupsByEvent:", false);

        send_void(manager, "disableUndoRegistration");
        assert!(!send_bool(manager, "isUndoRegistrationEnabled"));
        adjust_by(target, 1);
        assert!(!send_bool(manager, "canUndo"));
        send_void(manager, "enableUndoRegistration");
        assert!(send_bool(manager, "isUndoRegistrationEnabled"));
        adjust_by(target, 1);
        assert!(send_bool(manager, "canUndo"));
        assert_eq!(send_usize(manager, "undoCount"), 1);

        MANAGER.store(0, Ordering::SeqCst);
        // SAFETY: objects created by this test.
        objc::arc::release(target);
        objc::arc::release(manager);
    }

    static OBSERVER_MANAGER: AtomicUsize = AtomicUsize::new(0);
    static OBSERVER_EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static OBSERVER_WEAK_SLOT: AtomicUsize = AtomicUsize::new(0);
    static OBSERVER_DEAD_POSTS: AtomicUsize = AtomicUsize::new(0);

    /// `-undoObserver:` hears the close notifications; the first one it takes
    /// drops the last external reference the test left to the manager. A weak
    /// slot tells it whether the manager had already been freed when each post
    /// ran - the use-after-free this guard prevents.
    unsafe extern "C" fn undo_observer(_receiver: Id, _sel: Sel, notification: Id) {
        // SAFETY: `notification` is an `NSNotification` answering `-name`.
        let name_obj = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            f(notification, sel("name"))
        };
        // SAFETY: `name_obj` is an `NSString`.
        let name = String::from_utf8_lossy(&unsafe { crate::string::bytes(name_obj) }).into_owned();
        OBSERVER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name);
        let slot = OBSERVER_WEAK_SLOT.load(Ordering::SeqCst) as *mut Id;
        if !slot.is_null() && objc::arc::weak_address(slot).is_null() {
            OBSERVER_DEAD_POSTS.fetch_add(1, Ordering::SeqCst);
        }
        let manager = OBSERVER_MANAGER.swap(0, Ordering::SeqCst) as Id;
        if !manager.is_null() {
            // SAFETY: this test's retained reference, released exactly once.
            objc::arc::release(manager);
        }
    }

    fn observer_object() -> Id {
        static CLASS: OnceLock<usize> = OnceLock::new();
        let class = *CLASS.get_or_init(|| {
            let class = corefoundation::base::register(
                c"RosemaryUndoObserver",
                None,
                size_of::<usize>(),
                false,
            );
            class.replace_method(
                sel("undoObserver:"),
                undo_observer as *const std::ffi::c_void,
                c"v24@0:8@16",
            );
            objc::class::ptr(class) as usize
        });
        // SAFETY: the class is registered above.
        unsafe {
            objc::object::create_instance(
                objc::class::from_ptr(class as *const objc::class::Class).expect("a class"),
                0,
            )
        }
    }

    fn send_add_observer(center: Id, observer: Id, selector: Sel, name: Id, object: Id) {
        // SAFETY: `-addObserver:selector:name:object:` is
        // `void (id, SEL, id, SEL, id, id)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                center,
                sel("addObserver:selector:name:object:"),
                observer,
                selector,
                name,
                object,
            );
        }
    }

    /// An observer that drops the last external reference to the manager during
    /// a synchronous notification must not free it out from under the operation
    /// that is still posting: the RAII guard in each posting method keeps
    /// `receiver` alive until the whole operation finishes.
    #[test]
    fn observer_releasing_last_manager_reference_mid_post_keeps_later_posts_safe() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        VALUE.store(0, Ordering::SeqCst);
        OBSERVER_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        let center = crate::notification::default_center_object();
        let manager = new_manager();
        MANAGER.store(manager as usize, Ordering::SeqCst);
        // The observer owns the only external reference: hand it the retain and
        // later let go of the one `new_manager` gave this test.
        OBSERVER_MANAGER.store(objc::arc::retain(manager) as usize, Ordering::SeqCst);
        OBSERVER_DEAD_POSTS.store(0, Ordering::SeqCst);
        // A weak slot turns "was the manager alive when this post ran?" into a
        // value the observer reads safely.
        let weak_slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        OBSERVER_WEAK_SLOT.store(weak_slot as usize, Ordering::SeqCst);
        objc::arc::init_weak(weak_slot, manager);
        let target = target();
        let observer = observer_object();

        // The three notifications `-endUndoGrouping` posts when it closes a
        // non-empty top-level group. The sender filter keeps this observer off
        // every other manager's posts.
        let will_close = crate::string::from_str(WILL_CLOSE_GROUP);
        let did_close = crate::string::from_str(DID_CLOSE_GROUP);
        let checkpoint = crate::string::from_str(CHECKPOINT);
        send_add_observer(center, observer, sel("undoObserver:"), will_close, manager);
        send_add_observer(center, observer, sel("undoObserver:"), did_close, manager);
        send_add_observer(center, observer, sel("undoObserver:"), checkpoint, manager);

        // A non-empty top-level group, with no per-event group in the way.
        send_bool_arg(manager, "setGroupsByEvent:", false);
        send_void(manager, "beginUndoGrouping");
        adjust_by(target, 1);

        // Only the observer's reference remains, so the first notification it
        // hears releases the last external one.
        objc::arc::release(manager);

        // Posts WillClose, then DidClose and Checkpoint. Without the guard the
        // manager would be freed after the first and the next two would read
        // freed memory.
        send_void(manager, "endUndoGrouping");

        assert_eq!(
            *OBSERVER_EVENTS.lock().unwrap_or_else(|e| e.into_inner()),
            vec![
                WILL_CLOSE_GROUP.to_owned(),
                DID_CLOSE_GROUP.to_owned(),
                CHECKPOINT.to_owned(),
            ],
            "close notifications were delivered in exact order"
        );
        assert_eq!(
            OBSERVER_MANAGER.load(Ordering::SeqCst),
            0,
            "the observer released its reference during the first post"
        );
        assert_eq!(
            OBSERVER_DEAD_POSTS.load(Ordering::SeqCst),
            0,
            "no close notification was delivered after the manager was freed"
        );
        assert!(
            objc::arc::weak_address(weak_slot).is_null(),
            "the manager was freed once the last reference went at the end"
        );

        MANAGER.store(0, Ordering::SeqCst);
        // SAFETY: this test's live objects. The manager was freed when the
        // guard dropped at the end of `-endUndoGrouping`, so it is not released
        // here; the guard's reference was the last one.
        unsafe {
            objc::arc::destroy_weak(weak_slot);
            drop(Box::from_raw(weak_slot));
            send_obj(center, "removeObserver:", observer);
            objc::arc::release(observer);
            objc::arc::release(will_close);
            objc::arc::release(did_close);
            objc::arc::release(checkpoint);
            objc::arc::release(target);
        }
    }

    /// Clearing an action whose retained argument holds the last reference to
    /// the undo manager must drop the action outside the state mutex so
    /// `Undo::drop` does not self-deadlock.
    #[test]
    fn removing_action_holding_last_manager_reference_does_not_deadlock() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();

        let manager = new_manager();
        let target = target();
        let weak_slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        objc::arc::init_weak(weak_slot, manager);

        send_bool_arg(manager, "setGroupsByEvent:", false);
        // SAFETY: `-registerUndoWithTarget:selector:object:` retains `manager`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                manager,
                sel("registerUndoWithTarget:selector:object:"),
                target,
                sel("step:"),
                manager,
            );
        }
        // Only the registered action's argument retains `manager` now.
        objc::arc::release(manager);

        send_void(manager, "removeAllActions");
        assert!(
            objc::arc::weak_address(weak_slot).is_null(),
            "removing the action freed the manager without deadlocking"
        );

        // SAFETY: destroy test weak slot and release target.
        unsafe {
            objc::arc::destroy_weak(weak_slot);
            drop(Box::from_raw(weak_slot));
            objc::arc::release(target);
        }
    }

    /// A discarded action's `-dealloc` invoking `-undo` recursively during
    /// `perform` must not overtake the group already popped for execution.
    #[test]
    fn reentrant_undo_from_discarded_action_drop_does_not_reverse_order() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static REENTRANT_MANAGER: AtomicUsize = AtomicUsize::new(0);
        static REENTRANT_DEALLOCS: AtomicUsize = AtomicUsize::new(0);
        static ORDER: Mutex<Vec<isize>> = Mutex::new(Vec::new());

        unsafe extern "C" fn record_step(_receiver: Id, _sel: Sel, arg: Id) {
            let n = unsafe {
                let f: unsafe extern "C" fn(Id, Sel) -> isize =
                    std::mem::transmute(objc::msg::entry());
                f(arg, sel("integerValue"))
            };
            ORDER.lock().unwrap_or_else(|e| e.into_inner()).push(n);
        }

        unsafe extern "C" fn trigger_reentrant_undo(receiver: Id, _sel: Sel) {
            REENTRANT_DEALLOCS.fetch_add(1, Ordering::SeqCst);
            let manager = REENTRANT_MANAGER.load(Ordering::SeqCst) as Id;
            if !manager.is_null() {
                send_void(manager, "undo");
            }
            objc::arc::finalize(receiver);
        }

        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        ORDER.lock().unwrap_or_else(|e| e.into_inner()).clear();
        REENTRANT_DEALLOCS.store(0, Ordering::SeqCst);

        let recorder_class = corefoundation::base::register(
            c"RosemaryUndoOrderRecorder",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(recorder_class, {
            "recordStep:" => record_step, c"v24@0:8@16";
        });
        let recorder = objc::object::create_instance(recorder_class, 0);

        let trigger_class = corefoundation::base::register(
            c"RosemaryUndoReentrantTrigger",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(trigger_class, {
            "dealloc" => trigger_reentrant_undo, c"v16@0:8";
        });
        let trigger = objc::object::create_instance(trigger_class, 0);

        let manager = new_manager();
        REENTRANT_MANAGER.store(manager as usize, Ordering::SeqCst);
        send_bool_arg(manager, "setGroupsByEvent:", false);
        // SAFETY: `-setLevelsOfUndo:` is `void (id, SEL, NSUInteger)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, usize) = std::mem::transmute(objc::msg::entry());
            f(manager, sel("setLevelsOfUndo:"), 2);
        }

        let register_step = |arg: Id| unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                manager,
                sel("registerUndoWithTarget:selector:object:"),
                recorder,
                sel("recordStep:"),
                arg,
            );
        };

        // Group 1 (oldest, holds the dealloc trigger): will be evicted when
        // Group 3 closes during `-undo` under `levelsOfUndo == 2`.
        send_void(manager, "beginUndoGrouping");
        register_step(trigger);
        send_void(manager, "endUndoGrouping");
        objc::arc::release(trigger);

        // Group 2 (middle): stays on the undo stack behind Group 3.
        let n2 = crate::number(2);
        send_void(manager, "beginUndoGrouping");
        register_step(n2);
        send_void(manager, "endUndoGrouping");
        objc::arc::release(n2);

        // Group 3 (newest, left open so `-undo` closes it, evicting Group 1).
        let n3 = crate::number(3);
        send_void(manager, "beginUndoGrouping");
        register_step(n3);
        objc::arc::release(n3);

        send_void(manager, "undo");
        assert_eq!(REENTRANT_DEALLOCS.load(Ordering::SeqCst), 1);
        assert_eq!(
            *ORDER.lock().unwrap_or_else(|e| e.into_inner()),
            vec![3],
            "newest group must run first despite reentrant undo from discarded action drop"
        );

        send_void(manager, "undo");
        assert_eq!(*ORDER.lock().unwrap_or_else(|e| e.into_inner()), vec![3, 2]);

        REENTRANT_MANAGER.store(0, Ordering::SeqCst);
        objc::arc::release(manager);
        objc::arc::release(recorder);
    }

    /// Undo targets are held weakly (no retain cycle), registering in an open
    /// group immediately clears redo history, nesting an explicit group inside
    /// an automatic group preserves auto-group closure, and `removeAllActions`
    /// re-enables registration.
    #[test]
    fn foundation_semantics_weak_target_redo_invalidation_nesting_and_reenable() {
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        VALUE.store(0, Ordering::SeqCst);
        let manager = new_manager();
        MANAGER.store(manager as usize, Ordering::SeqCst);

        // 1. Weak target: freeing target drops it without cycle and undo skips it.
        let ephemeral = target();
        let weak = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        objc::arc::init_weak(weak, ephemeral);
        send_bool_arg(manager, "setGroupsByEvent:", false);
        adjust_by(ephemeral, 5);
        objc::arc::release(ephemeral);
        assert!(
            objc::arc::weak_address(weak).is_null(),
            "undo registration must not strongly retain its target"
        );
        send_void(manager, "undo");
        assert_eq!(VALUE.load(Ordering::SeqCst), 5);
        unsafe {
            objc::arc::destroy_weak(weak);
            drop(Box::from_raw(weak));
        }

        // 2. Registering inside an open group immediately invalidates redo.
        let live = target();
        adjust_by(live, 1);
        send_void(manager, "undo");
        assert!(send_bool(manager, "canRedo"));
        send_void(manager, "beginUndoGrouping");
        adjust_by(live, 2);
        assert!(
            !send_bool(manager, "canRedo"),
            "registering inside an open group must clear redo immediately"
        );
        send_void(manager, "endUndoGrouping");

        // 3. disable -> removeAllActions -> re-enables registration.
        send_void(manager, "disableUndoRegistration");
        assert!(!send_bool(manager, "isUndoRegistrationEnabled"));
        send_void(manager, "removeAllActions");
        assert!(send_bool(manager, "isUndoRegistrationEnabled"));
        adjust_by(live, 3);
        assert!(send_bool(manager, "canUndo"));

        // 4. Explicit group nested inside an automatic group restores auto_group
        //    and preserves nested boundaries for `undoNestedGroup`.
        // Use a private run-loop mode so parallel tests pumping the main run
        // loop in the default mode cannot close this manager's automatic group.
        let private_mode = crate::string::from_str("RosemaryUndoPrivateMode");
        let private_modes = corefoundation::collections::new_array(
            &[private_mode as corefoundation::base::CFTypeRef],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        ) as Id;
        send_obj(manager, "setRunLoopModes:", private_modes);
        send_void(manager, "removeAllActions");
        send_bool_arg(manager, "setGroupsByEvent:", true);
        VALUE.store(0, Ordering::SeqCst);
        adjust_by(live, 1);
        send_void(manager, "beginUndoGrouping");
        adjust_by(live, 2);
        send_void(manager, "endUndoGrouping");
        assert_eq!(send_isize(manager, "groupingLevel"), 1);
        let outer = unsafe { undo_state(manager) }.expect("state");
        assert!(
            lock(outer).auto_group.is_some() && lock(outer).open.is_empty(),
            "ending nested explicit group must restore the automatic parent group"
        );
        send_void(manager, "undoNestedGroup");
        assert_eq!(
            VALUE.load(Ordering::SeqCst),
            1,
            "undoNestedGroup must undo only the closed nested subgroup"
        );
        assert_eq!(
            send_isize(manager, "groupingLevel"),
            1,
            "outer automatic group must stay open after undoing its nested subgroup"
        );
        // Redoing B while outer automatic parent A is still open restores B as
        // a nested subgroup inside A, and closing A preserves redo history.
        send_void(manager, "redo");
        assert_eq!(VALUE.load(Ordering::SeqCst), 3);
        send_void(manager, "undoNestedGroup");
        assert_eq!(
            VALUE.load(Ordering::SeqCst),
            1,
            "redone subgroup inside open parent must undo before parent"
        );
        assert!(send_bool(manager, "canRedo"));
        send_void(manager, "endUndoGrouping");
        assert!(
            send_bool(manager, "canRedo"),
            "closing parent group must not destroy nested redo history"
        );
        // Removing all actions from an open automatic group leaves an empty
        // auto_group that disabling groupsByEvent must clean up.
        send_void(manager, "removeAllActions");
        send_bool_arg(manager, "setGroupsByEvent:", true);
        adjust_by(live, 4);
        send_obj(manager, "removeAllActionsWithTarget:", live);
        send_bool_arg(manager, "setGroupsByEvent:", false);
        assert_eq!(
            send_isize(manager, "groupingLevel"),
            0,
            "empty automatic group must close cleanly when groupsByEvent is disabled"
        );
        send_obj(manager, "setRunLoopModes:", std::ptr::null_mut());
        objc::arc::release(private_modes);
        objc::arc::release(private_mode);

        // 5. Default runLoopModes is materialized and resetting with nil restores it.
        let pool = objc::arc::pool_push();
        let default_modes = send_id(manager, "runLoopModes");
        assert!(!default_modes.is_null());
        let default_arr =
            unsafe { corefoundation::collections::array(default_modes as _) }.expect("CFArray");
        assert_eq!(default_arr.values.len(), 1);
        assert_eq!(
            unsafe { crate::string::bytes(default_arr.values[0] as Id) },
            corefoundation::runloop::DEFAULT_MODE.as_bytes()
        );
        let custom = crate::string::from_str("CustomUndoMode");
        let custom_arr = corefoundation::collections::new_array(
            &[custom as corefoundation::base::CFTypeRef],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        ) as Id;
        send_obj(manager, "setRunLoopModes:", custom_arr);
        let read_custom = send_id(manager, "runLoopModes");
        let read_custom_arr =
            unsafe { corefoundation::collections::array(read_custom as _) }.expect("CFArray");
        assert_eq!(read_custom_arr.values.len(), 1);
        assert_eq!(
            unsafe { crate::string::bytes(read_custom_arr.values[0] as Id) },
            b"CustomUndoMode"
        );
        send_obj(manager, "setRunLoopModes:", std::ptr::null_mut());
        let reset_modes = send_id(manager, "runLoopModes");
        assert!(!reset_modes.is_null());
        let reset_arr =
            unsafe { corefoundation::collections::array(reset_modes as _) }.expect("CFArray");
        assert_eq!(reset_arr.values.len(), 1);
        assert_eq!(
            unsafe { crate::string::bytes(reset_arr.values[0] as Id) },
            corefoundation::runloop::DEFAULT_MODE.as_bytes()
        );
        objc::arc::release(custom_arr);
        objc::arc::release(custom);
        objc::arc::pool_pop(pool);

        MANAGER.store(0, Ordering::SeqCst);
        objc::arc::release(live);
        objc::arc::release(manager);
    }

    /// `WILL_CLOSE_GROUP` fires before the closing group is detached so
    /// observers see the open `groupingLevel` and `-setActionName:` names the
    /// closing group.
    #[test]
    fn will_close_group_observes_open_level_and_names_closing_group() {
        static SEEN_LEVEL: AtomicI64 = AtomicI64::new(-1);
        static CLOSE_MGR: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn on_will_close(_receiver: Id, _sel: Sel, _note: Id) {
            let manager = CLOSE_MGR.load(Ordering::SeqCst) as Id;
            if manager.is_null() {
                return;
            }
            SEEN_LEVEL.store(
                send_isize(manager, "groupingLevel") as i64,
                Ordering::SeqCst,
            );
            let name = crate::string::from_str("NamedInWillClose");
            send_obj(manager, "setActionName:", name);
            objc::arc::release(name);
        }

        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        SEEN_LEVEL.store(-1, Ordering::SeqCst);
        let center = crate::notification::default_center_object();
        let obs_class = corefoundation::base::register(
            c"RosemaryWillCloseNamingObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(obs_class, {
            "onWillClose:" => on_will_close, c"v24@0:8@16";
        });
        let observer = objc::object::create_instance(obs_class, 0);
        let manager = new_manager();
        let target = target();
        MANAGER.store(manager as usize, Ordering::SeqCst);
        CLOSE_MGR.store(manager as usize, Ordering::SeqCst);
        let will_close = crate::string::from_str(WILL_CLOSE_GROUP);
        send_add_observer(center, observer, sel("onWillClose:"), will_close, manager);

        send_bool_arg(manager, "setGroupsByEvent:", false);
        send_void(manager, "beginUndoGrouping");
        adjust_by(target, 1);
        send_void(manager, "endUndoGrouping");

        assert_eq!(SEEN_LEVEL.load(Ordering::SeqCst), 1);
        let pool = objc::arc::pool_push();
        let name = send_id(manager, "undoActionName");
        assert_eq!(unsafe { crate::string::bytes(name) }, b"NamedInWillClose");
        objc::arc::pool_pop(pool);

        CLOSE_MGR.store(0, Ordering::SeqCst);
        MANAGER.store(0, Ordering::SeqCst);
        send_obj(center, "removeObserver:", observer);
        objc::arc::release(will_close);
        objc::arc::release(observer);
        objc::arc::release(target);
        objc::arc::release(manager);
    }
}
