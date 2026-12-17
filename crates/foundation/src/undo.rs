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

enum Action {
    Invocation {
        target: Id,
        selector: Sel,
        object: Id,
    },
    /// `void (^)(id target)`, copied.
    Handler { target: Id, block: Id },
}

impl Action {
    fn target(&self) -> Id {
        match self {
            Action::Invocation { target, .. } | Action::Handler { target, .. } => *target,
        }
    }

    fn invoke(&self) {
        match *self {
            Action::Invocation {
                target,
                selector,
                object,
            } => {
                if target.is_null() || selector.is_null() {
                    return;
                }
                // SAFETY: undo actions registered through
                // `-registerUndoWithTarget:selector:object:` take one object.
                unsafe {
                    let f: unsafe extern "C" fn(Id, Sel, Id) =
                        std::mem::transmute(objc::msg::entry());
                    f(target, selector, object);
                }
            }
            Action::Handler { target, block } => {
                // SAFETY: a copied `void (^)(id)`.
                unsafe { crate::block::call_with(block, target) };
            }
        }
    }
}

impl Drop for Action {
    fn drop(&mut self) {
        match *self {
            Action::Invocation { target, object, .. } => {
                if !target.is_null() {
                    // SAFETY: retained when registered.
                    objc::arc::release(target);
                }
                if !object.is_null() {
                    // SAFETY: retained when registered.
                    objc::arc::release(object);
                }
            }
            Action::Handler { target, block } => {
                if !target.is_null() {
                    // SAFETY: retained when registered.
                    objc::arc::release(target);
                }
                // SAFETY: copied when registered.
                objc::block::release(block);
            }
        }
    }
}

#[derive(Default)]
struct Group {
    actions: Vec<Action>,
    name: Option<String>,
}

impl Group {
    fn is_empty(&self) -> bool {
        self.actions.is_empty()
    }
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
    levels_of_undo: usize,
    groups_by_event: bool,
    disable_depth: usize,
    action_is_discardable: bool,
    run_loop_modes: usize,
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
            levels_of_undo: 0,
            groups_by_event: true,
            disable_depth: 0,
            action_is_discardable: false,
            run_loop_modes: 0,
            object: object as usize,
        }
    }

    fn truncate_levels(&mut self) {
        if self.levels_of_undo == 0 {
            return;
        }
        let len = self.undo_stack.len();
        if len > self.levels_of_undo {
            self.undo_stack.drain(0..len - self.levels_of_undo);
        }
    }

    fn push_undo(&mut self, group: Group) {
        if group.is_empty() {
            return;
        }
        self.redo_stack.clear();
        self.undo_stack.push(group);
        self.truncate_levels();
    }

    fn append(&mut self, action: Action) -> Option<&'static str> {
        if self.undoing {
            self.redo_collect
                .get_or_insert_with(Group::default)
                .actions
                .push(action);
            return None;
        }
        if self.redoing {
            self.undo_collect
                .get_or_insert_with(Group::default)
                .actions
                .push(action);
            return None;
        }
        if let Some(group) = self.open.last_mut() {
            group.actions.push(action);
            return None;
        }
        if self.groups_by_event {
            let opened = self.auto_group.is_none();
            let group = self.auto_group.get_or_insert_with(|| Group {
                actions: Vec::new(),
                name: self.pending_name.take(),
            });
            group.actions.push(action);
            return opened.then_some(DID_OPEN_GROUP);
        }
        let group = Group {
            actions: vec![action],
            name: self.pending_name.take(),
        };
        self.push_undo(group);
        None
    }

    /// Close the automatic per-event group, if it holds any actions.
    fn close_auto_group(&mut self) -> Option<usize> {
        let group = self.auto_group.take()?;
        if group.is_empty() {
            return None;
        }
        self.push_undo(group);
        Some(self.object)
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
        groups.iter().map(|g| g.actions.len()).sum()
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
    for manager in managers {
        let closed = {
            let mut state = lock(&manager);
            state.close_auto_group()
        };
        if let Some(object) = closed {
            post(object, WILL_CLOSE_GROUP);
            post(object, DID_CLOSE_GROUP);
            post(object, CHECKPOINT);
        }
    }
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
    static OBSERVER: OnceLock<()> = OnceLock::new();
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
    });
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
    let target = objc::arc::retain(target);
    let object = objc::arc::retain(object);
    Some(Action::Invocation {
        target,
        selector,
        object,
    })
}

fn register(receiver: Id, action: Action, events: &mut Vec<(usize, &'static str)>) {
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (object, event) = {
        let mut state = lock(&outer);
        if state.disable_depth > 0 {
            return;
        }
        let event = state.append(action);
        if event == Some(DID_OPEN_GROUP) {
            watch(&outer);
        }
        (state.object, event)
    };
    if let Some(name) = event {
        events.push((object, name));
    }
}

unsafe extern "C" fn register_with_target(
    receiver: Id,
    _sel: Sel,
    target: Id,
    selector: Sel,
    object: Id,
) {
    let Some(action) = make_invocation(target, selector, object) else {
        return;
    };
    let mut events = Vec::new();
    register(receiver, action, &mut events);
    for (object, name) in events {
        post(object, name);
    }
}

unsafe extern "C" fn register_with_handler(receiver: Id, _sel: Sel, target: Id, handler: Id) {
    if target.is_null() || handler.is_null() {
        return;
    }
    let action = Action::Handler {
        target: objc::arc::retain(target),
        block: objc::block::copy(handler),
    };
    let mut events = Vec::new();
    register(receiver, action, &mut events);
    for (object, name) in events {
        post(object, name);
    }
}

unsafe extern "C" fn begin_undo_grouping(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let object = {
        let mut state = lock(&outer);
        // An automatic group already at the top level becomes the outer
        // group a new explicit group nests inside.
        if state.open.is_empty() {
            if let Some(auto) = state.auto_group.take() {
                state.open.push(auto);
            }
        }
        let at_top = state.open.is_empty();
        let group = Group {
            actions: Vec::new(),
            name: if at_top {
                state.pending_name.take()
            } else {
                None
            },
        };
        state.open.push(group);
        state.object
    };
    post(object, DID_OPEN_GROUP);
}

unsafe extern "C" fn end_undo_grouping(receiver: Id, _sel: Sel) {
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (object, closed_top, had_actions) = {
        let mut state = lock(&outer);
        if state.open.is_empty() {
            let closed = state.auto_group.take().and_then(|group| {
                let nonempty = !group.is_empty();
                if nonempty {
                    state.push_undo(group);
                }
                nonempty.then_some(())
            });
            (state.object, closed.is_some(), closed.is_some())
        } else {
            let group = state.open.pop().unwrap();
            if let Some(parent) = state.open.last_mut() {
                parent.actions.extend(group.actions);
                (state.object, false, false)
            } else {
                let nonempty = !group.is_empty();
                if nonempty {
                    state.push_undo(group);
                }
                (state.object, true, nonempty)
            }
        }
    };
    if closed_top && had_actions {
        post(object, WILL_CLOSE_GROUP);
        post(object, DID_CLOSE_GROUP);
        post(object, CHECKPOINT);
    }
}

/// Take the group to undo or redo, without holding the lock.
fn take_group(state: &mut State, nested: bool, undo: bool) -> Option<Group> {
    if !undo {
        return state.redo_stack.pop();
    }
    if nested && !state.open.is_empty() {
        return state.open.pop();
    }
    if !state.open.is_empty() {
        while state.open.len() > 1 {
            let inner = state.open.pop().unwrap();
            state.open.last_mut().unwrap().actions.extend(inner.actions);
        }
        let top = state.open.pop().unwrap();
        state.push_undo(top);
    } else if let Some(auto) = state.auto_group.take() {
        state.push_undo(auto);
    }
    state.undo_stack.pop()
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
        if undo {
            state.undoing = true;
            state.redo_collect = Some(Group {
                actions: Vec::new(),
                name: group.name.clone(),
            });
        } else {
            state.redoing = true;
            state.undo_collect = Some(Group {
                actions: Vec::new(),
                name: group.name.clone(),
            });
        }
    }
    for action in group.actions.into_iter().rev() {
        action.invoke();
    }
    {
        let mut state = lock(&outer);
        if undo {
            state.undoing = false;
            if let Some(collect) = state.redo_collect.take() {
                if !collect.is_empty() {
                    state.redo_stack.push(collect);
                }
            }
        } else {
            state.redoing = false;
            if let Some(collect) = state.undo_collect.take() {
                if !collect.is_empty() {
                    state.undo_stack.push(collect);
                    state.truncate_levels();
                }
            }
        }
    }
    Some(did)
}

fn perform(receiver: Id, nested: bool, undo: bool) {
    // SAFETY: a live object.
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let outer = Arc::clone(outer);
    let (object, group, pending_close) = {
        let mut state = lock(&outer);
        if state.undoing || state.redoing {
            return;
        }
        let object = state.object;
        let pending_close = undo && !state.open.is_empty();
        // A top-level open group is closed before its group is undone.
        let group = take_group(&mut state, nested, undo);
        (object, group, pending_close)
    };
    let Some(group) = group else {
        return;
    };
    if pending_close {
        post(object, WILL_CLOSE_GROUP);
        post(object, DID_CLOSE_GROUP);
        post(object, CHECKPOINT);
    }
    if group.is_empty() {
        // An empty open group popped above has nothing to undo; a closed stack
        // group is not empty by construction.
        return;
    }
    if let Some(event) = run_group(Arc::clone(&outer), object, group, undo) {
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
        + state.open.iter().map(|g| g.actions.len()).sum::<usize>()
        + state.auto_group.as_ref().map_or(0, |g| g.actions.len())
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
    let mut state = lock(outer);
    state.undo_stack.clear();
    state.redo_stack.clear();
    state.auto_group = None;
    for group in &mut state.open {
        group.actions.clear();
    }
}

unsafe extern "C" fn remove_all_actions_with_target(receiver: Id, _sel: Sel, target: Id) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let mut state = lock(outer);
    let filter = |group: &mut Group| {
        group.actions.retain(|action| action.target() != target);
    };
    for group in &mut state.undo_stack {
        filter(group);
    }
    for group in &mut state.redo_stack {
        filter(group);
    }
    for group in &mut state.open {
        filter(group);
    }
    if let Some(auto) = state.auto_group.as_mut() {
        filter(auto);
    }
    if let Some(collect) = state.redo_collect.as_mut() {
        filter(collect);
    }
    if let Some(collect) = state.undo_collect.as_mut() {
        filter(collect);
    }
    state.undo_stack.retain(|g| !g.is_empty());
    state.redo_stack.retain(|g| !g.is_empty());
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
    if let Some(group) = state.open.first_mut() {
        group.name = text;
    } else if let Some(group) = state.auto_group.as_mut() {
        group.name = text;
    } else {
        state.pending_name = text;
    }
}

unsafe extern "C" fn set_groups_by_event(receiver: Id, _sel: Sel, flag: u8) {
    let Some(outer) = (unsafe { undo_state(receiver) }) else {
        return;
    };
    let (object, closed) = {
        let mut state = lock(outer);
        state.groups_by_event = flag != 0;
        if !state.groups_by_event {
            (state.object, state.close_auto_group().is_some())
        } else {
            (state.object, false)
        }
    };
    if closed {
        post(object, WILL_CLOSE_GROUP);
        post(object, DID_CLOSE_GROUP);
    }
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
    let mut state = lock(outer);
    state.levels_of_undo = levels;
    state.truncate_levels();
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
    let retained = if modes.is_null() {
        0
    } else {
        objc::arc::retain(modes) as usize
    };
    let old = {
        let mut state = lock(outer);
        std::mem::replace(&mut state.run_loop_modes, retained)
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
    lock(outer).run_loop_modes as Id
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
}
