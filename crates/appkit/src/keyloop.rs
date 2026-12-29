//! `NSWindow`'s way round the key view loop.

use std::cell::Cell;

use foundation::geometry::{NSPoint, NSRect};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;

/// `NSSelectionDirection`: which way the loop is being followed while a view
/// is made first responder, and direct the rest of the time.
mod direction {
    pub const NEXT: isize = 1;
    pub const PREVIOUS: isize = 2;
}

const DIRECTION: &str = "keyViewSelectionDirection";

thread_local! {
    /// Expected `(window, view)` pair currently syncing `contentView` from
    /// `setContentViewController:`, consumed once by the matching `setContentView:`.
    static SYNCING_CONTROLLER: Cell<(Id, Id)> =
        const { Cell::new((std::ptr::null_mut(), std::ptr::null_mut())) };
}

pub(crate) fn take_syncing_content_view_controller(window: Id, view: Id) -> bool {
    SYNCING_CONTROLLER.with(|cell| {
        if cell.get() == (window, view) {
            cell.set((std::ptr::null_mut(), std::ptr::null_mut()));
            true
        } else {
            false
        }
    })
}

/// Keeps an Objective-C object retained for the duration of a call.
struct Retained(Id);

impl Retained {
    fn new(object: Id) -> Option<Self> {
        // SAFETY: null or a live object.
        unsafe { objc::arc::retain_if_alive(object) }.map(Self)
    }

    fn id(&self) -> Id {
        self.0
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

/// Restores `DIRECTION` on `window` to its prior value on exit, preserving
/// nested key-view-loop traversals.
struct DirectionGuard {
    window: Retained,
    previous: usize,
}

impl DirectionGuard {
    fn enter(window: Id, next: isize) -> Option<Self> {
        let held = Retained::new(window)?;
        let previous = crate::props::integer(held.id(), DIRECTION);
        crate::props::set_integer_of(held.id(), DIRECTION, next as usize);
        Some(Self {
            window: held,
            previous,
        })
    }
}

impl Drop for DirectionGuard {
    fn drop(&mut self) {
        crate::props::set_integer_of(self.window.id(), DIRECTION, self.previous);
    }
}

struct SyncControllerGuard {
    previous: (Id, Id),
}

impl SyncControllerGuard {
    fn enter(window: Id, view: Id) -> Self {
        let previous = SYNCING_CONTROLLER.with(|cell| cell.replace((window, view)));
        Self { previous }
    }
}

impl Drop for SyncControllerGuard {
    fn drop(&mut self) {
        SYNCING_CONTROLLER.with(|cell| cell.set(self.previous));
    }
}

unsafe extern "C" fn selection_direction(receiver: Id, _sel: Sel) -> isize {
    crate::props::integer(receiver, DIRECTION) as isize
}

fn ask(object: Id, selector: &str) -> Option<Retained> {
    if object.is_null() {
        return None;
    }
    let pool = objc::arc::pool_push();
    // SAFETY: each selector passed is `id (id, SEL)`.
    let value =
        darwin::call_as_darwin!(unsafe { objc::msg_send!(object, objc::sel::get(selector); Id) });
    let retained = Retained::new(value);
    darwin::call_as_darwin!(objc::arc::pool_pop(pool));
    retained
}

fn make_first_responder(window: Id, target: Id, direction: isize) {
    let Some(_guard) = DirectionGuard::enter(window, direction) else {
        return;
    };
    let _held_target = Retained::new(target);
    // SAFETY: `-makeFirstResponder:` is `BOOL (id, SEL, id)`.
    darwin::call_as_darwin!(unsafe {
        let sel = objc::sel::get("makeFirstResponder:");
        objc::msg_send!(window, sel, target => Id; u8);
    });
}

/// Make the view one step from `view` the first responder.
fn select(window: Id, view: Id, step: &str, direction: isize) {
    let Some(_held_window) = Retained::new(window) else {
        return;
    };
    let Some(held_view) = Retained::new(view) else {
        return;
    };
    let Some(target) = ask(held_view.id(), step) else {
        return;
    };
    make_first_responder(window, target.id(), direction);
}

/// The view the loop is followed from: the first responder when it is a view,
/// or a field's editor's field, and none otherwise.
fn current(window: Id) -> Option<Retained> {
    let responder = ask(window, "firstResponder")?;
    let view = objc::class::lookup(c"NSView").expect("declared in `classes`");
    // SAFETY: live responder retained by `responder`.
    let is_view = unsafe { objc::object::class_of(responder.id()) }
        .is_some_and(|class| class.chain().any(|c| std::ptr::eq(c, view)));
    if !is_view {
        return None;
    }
    match crate::text::owner_of_editor(responder.id()) {
        Some(owner) => Retained::new(owner).or(Some(responder)),
        None => Some(responder),
    }
}

unsafe extern "C" fn select_next(receiver: Id, _sel: Sel, _sender: Id) {
    let Some(_held_window) = Retained::new(receiver) else {
        return;
    };
    match current(receiver) {
        None => {
            if let Some(initial) = ask(receiver, "initialFirstResponder") {
                make_first_responder(receiver, initial.id(), direction::NEXT);
            }
        }
        Some(view) => select(receiver, view.id(), "nextValidKeyView", direction::NEXT),
    }
}

unsafe extern "C" fn select_previous(receiver: Id, _sel: Sel, _sender: Id) {
    let Some(_held_window) = Retained::new(receiver) else {
        return;
    };
    if let Some(view) = current(receiver) {
        select(
            receiver,
            view.id(),
            "previousValidKeyView",
            direction::PREVIOUS,
        );
    }
}

unsafe extern "C" fn select_following(receiver: Id, _sel: Sel, view: Id) {
    select(receiver, view, "nextValidKeyView", direction::NEXT);
}

unsafe extern "C" fn select_preceding(receiver: Id, _sel: Sel, view: Id) {
    select(receiver, view, "previousValidKeyView", direction::PREVIOUS);
}

/// `-animationResizeTime:`: how long a resize to `frame` is animated for.
///
/// Nothing: `-setFrame:display:animate:` sets the frame at once here.
unsafe extern "C" fn resize_time(_receiver: Id, _sel: Sel, _frame: NSRect) -> f64 {
    0.0
}

/// `-isZoomable`: a window that can be resized has a zoom button.
unsafe extern "C" fn is_zoomable(receiver: Id, _sel: Sel) -> u8 {
    const RESIZABLE: usize = 1 << 3;
    let Some(_held_window) = Retained::new(receiver) else {
        return 0;
    };
    // SAFETY: `-styleMask` is `NSUInteger (id, SEL)`.
    let style = darwin::call_as_darwin!(unsafe {
        objc::msg_send!(receiver, objc::sel::get("styleMask"); usize)
    });
    u8::from(style & RESIZABLE != 0)
}

/// `-contentViewController`, the one [`set_content_view_controller`] kept.
unsafe extern "C" fn set_content_view_controller(receiver: Id, sel: Sel, controller: Id) {
    let Some(_held_window) = Retained::new(receiver) else {
        return;
    };
    let held_controller = Retained::new(controller);
    // SAFETY: the property's own setter.
    unsafe { crate::props::set_retained(receiver, sel, controller) };
    let view = match held_controller {
        Some(ref controller) => ask(controller.id(), "view"),
        None => None,
    };
    // Recheck that `contentViewController` was not replaced during `[controller view]`.
    if crate::props::object(receiver, "contentViewController") != controller {
        return;
    }
    let view_id = view.as_ref().map_or(std::ptr::null_mut(), Retained::id);
    {
        let _sync = SyncControllerGuard::enter(receiver, view_id);
        // SAFETY: `-setContentView:` is `void (id, SEL, id)`.
        darwin::call_as_darwin!(unsafe {
            objc::msg_send!(receiver, objc::sel::get("setContentView:"), view_id => Id; ());
        });
    }
    // Reconcile if a nested callback or override installed a different contentView.
    if !controller.is_null()
        && crate::props::object(receiver, "contentViewController") == controller
    {
        let actual = ask(receiver, "contentView").map_or(std::ptr::null_mut(), |v| v.id());
        if actual != view_id
            && crate::props::object(receiver, "contentViewController") == controller
        {
            // SAFETY: clear stale controller when the window's contentView no longer matches.
            unsafe { crate::props::set_retained(receiver, sel, std::ptr::null_mut()) };
        }
    }
}

/// Default titlebar cascade offset when a window's frame and content layout
/// are equal (e.g. borderless windows).
const DEFAULT_CASCADE: f64 = 29.0;

/// `-cascadeTopLeftFromPoint:`: put the window's top left at `point` and answer
/// where the next one goes. A zero point leaves the window where it is.
unsafe extern "C" fn cascade(receiver: Id, _sel: Sel, point: NSPoint) -> NSPoint {
    let Some(_held_window) = Retained::new(receiver) else {
        return point;
    };
    if point.x != 0.0 || point.y != 0.0 {
        // SAFETY: `-setFrameTopLeftPoint:` is `void (id, SEL, NSPoint)`.
        darwin::call_as_darwin!(unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSPoint) = std::mem::transmute(objc::msg::entry());
            f(receiver, objc::sel::get("setFrameTopLeftPoint:"), point);
        });
    }
    // SAFETY: `-frame` is `NSRect (id, SEL)`.
    let frame: NSRect = darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        f(receiver, objc::sel::get("frame"))
    });
    // Derive vertical/horizontal step from titlebar height when available.
    let content: NSRect = darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRect) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        f(receiver, objc::sel::get("contentRectForFrameRect:"), frame)
    });
    let titlebar = (frame.size.height - content.size.height).max(0.0);
    let step = if titlebar > 0.0 {
        titlebar
    } else {
        DEFAULT_CASCADE
    };
    NSPoint {
        x: frame.origin.x + step,
        y: frame.origin.y + frame.size.height - step,
    }
}

pub(crate) fn install() {
    let window = objc::class::lookup(c"NSWindow").expect("declared before its methods");
    methods!(window, {
        "keyViewSelectionDirection" => selection_direction, c"Q16@0:8";
        "selectNextKeyView:" => select_next, c"v24@0:8@16";
        "selectPreviousKeyView:" => select_previous, c"v24@0:8@16";
        "selectKeyViewFollowingView:" => select_following, c"v24@0:8@16";
        "selectKeyViewPrecedingView:" => select_preceding, c"v24@0:8@16";
        "animationResizeTime:" => resize_time, c"d48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
        "isZoomable" => is_zoomable, c"c16@0:8";
        "contentViewController" => crate::props::get_object, c"@16@0:8";
        "setContentViewController:" => set_content_view_controller, c"v24@0:8@16";
        "cascadeTopLeftFromPoint:" => cascade, c"{CGPoint=dd}32@0:8{CGPoint=dd}16";
    });
}
