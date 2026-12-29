use foundation::geometry::NSPoint;
use objc::object::Id;
use sdl3::keycodes::{keymod, scancode};

use crate::nsevent::{self, Fields, kind};
use crate::window;

/// Drain SDL's queue once, delivering what this tree can deliver.
///
/// `app` is the application, which is the object a window notification is posted
/// about when the event names no window this crate made.
pub fn pump(app: Id) {
    let _ = app;
    // Before anything else: a thread waiting for a GL context this one holds is
    // a thread that is not drawing, and reaching here is what says this one has
    // finished with it. See `opengl::release_for_other_threads`.
    crate::opengl::release_for_other_threads();
    let window_system_due = window_system_due();
    let mut delivered = false;
    if window_system_due {
        gamecontroller::pump();
        debug_resize();
        debug_key();
        crate::script::run();
        trace_views();
        while let Some(event) = sdl3::video::poll() {
            delivered = true;
            deliver(event);
        }
        sdl3::pointer::service();
    }
    service_presentation();
    // General pump hooks may run guest code and are not modal-safe.
    let hooks = PUMP_HOOKS.lock().unwrap_or_else(|e| e.into_inner()).clone();
    for hook in hooks {
        hook();
    }
    crate::application::check_last_window_closed();
    if window_system_due {
        crate::backing::pump_if_due(delivered);
    }
}

/// The shortest time between two event reads and view redraws: a game not held
/// to the display turns its loop thousands of times a second, and these change
/// far less often than that.
const WINDOW_SYSTEM_INTERVAL: std::time::Duration = std::time::Duration::from_millis(1);

/// Whether this turn reads events and redraws views.
fn window_system_due() -> bool {
    thread_local! {
        static LAST: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
    }
    let now = std::time::Instant::now();
    LAST.with(|last| {
        let due = last
            .get()
            .is_none_or(|at| now.duration_since(at) >= WINDOW_SYSTEM_INTERVAL);
        if due {
            last.set(Some(now));
        }
        due
    })
}

/// Service SDL surface work and publication on the video thread. Both the
/// regular pump and a synchronous modal loop need these SDL-only operations.
fn service_presentation() {
    sdl3::video::vulkan::service_surface_requests();
    let windows = window::sdl_windows();
    sdl3::video::publish_presentation_windows(&windows);
    // Scene geometry consumes the *current* SDL pixel bounds, so it must
    // capture after publishing these owner-thread window snapshots.
    crate::view::flush_metal_scenes();
    // SDL_GetDisplayForWindow and SDL_GetDesktopDisplayMode require the
    // main thread. Publish their results for Metal's asynchronous presenter.
    // Mode change events invalidate immediately; poll less frequently as a
    // fallback for compositors that do not emit them.
    static LAST_REFRESH: std::sync::Mutex<Option<std::time::Instant>> = std::sync::Mutex::new(None);
    if refresh_due(&LAST_REFRESH, std::time::Duration::from_millis(250)) {
        sdl3::video::publish_window_refresh_rates(&windows);
    }
    static LAST_MODE_REFRESH: std::sync::Mutex<Option<std::time::Instant>> =
        std::sync::Mutex::new(None);
    if refresh_due(&LAST_MODE_REFRESH, std::time::Duration::from_secs(2)) {
        sdl3::video::refresh_window_display_modes(&windows);
    }
}

/// Keep completed host presentation moving without delivering guest input or
/// running the general callbacks, which may call back into guest code. For a
/// video thread that is inside guest code and cannot return to the pump: a
/// modal loop, or a wait on a presentation.
pub fn service_presentation_only() {
    service_presentation();
    // Copy before callbacks, since these can reenter the modal loop.
    let hooks = MODAL_PRESENTATION_HOOKS
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    for hook in hooks {
        hook();
    }
}

/// Never keep a timer guard across guest callbacks or a nested event pump.
/// A timer's deadline is updated atomically, but SDL queries run unlocked.
fn refresh_due(
    timer: &std::sync::Mutex<Option<std::time::Instant>>,
    interval: std::time::Duration,
) -> bool {
    let mut last = timer.lock().expect("refresh timer");
    if last.is_none_or(|t| t.elapsed() >= interval) {
        *last = Some(std::time::Instant::now());
        true
    } else {
        false
    }
}

static PUMP_HOOKS: std::sync::Mutex<Vec<fn()>> = std::sync::Mutex::new(Vec::new());
static MODAL_PRESENTATION_HOOKS: std::sync::Mutex<Vec<fn()>> = std::sync::Mutex::new(Vec::new());

/// Register a video-thread-only completion hook for nested modal dialogs.
/// Continue registering the same callback with add_pump_hook for regular
/// event turns, retaining existing normal-pump hook ordering.
pub fn add_modal_presentation_hook(hook: fn()) {
    let mut hooks = MODAL_PRESENTATION_HOOKS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if !hooks
        .iter()
        .any(|existing| std::ptr::fn_addr_eq(*existing, hook))
    {
        hooks.push(hook);
    }
}

/// Run `hook` on every turn of the main thread's event pump, after input is
/// delivered and before stores are presented.
///
/// For another toolkit whose own main loop has to turn on this thread: WebKit's
/// GTK main context is serviced here, so its callbacks reach the guest on the
/// thread AppKit promises them on.
pub fn add_pump_hook(hook: fn()) {
    let mut hooks = PUMP_HOOKS.lock().unwrap_or_else(|e| e.into_inner());
    if !hooks
        .iter()
        .any(|existing| std::ptr::fn_addr_eq(*existing, hook))
    {
        hooks.push(hook);
    }
}

/// `ROSEMARY_DEBUG_RESIZE=WxH@SECONDS`: resize the program's window once, that
/// many seconds in.
///
/// A resize is the one window event that cannot be produced without a person
/// dragging a corner, which makes "does the program follow its window" the one
/// thing about a window that is untestable from a script. `SDL_SetWindowSize`
/// on a resizable window raises the same `SDL_EVENT_WINDOW_RESIZED` the
/// compositor would, so everything downstream of the pump - the content view's
/// frame, the subviews, the delegate's `-windowDidResize:` - is exercised for
/// real.
fn debug_resize() {
    use std::sync::OnceLock;
    use std::time::Instant;

    static REQUEST: OnceLock<Option<(i32, i32, f64)>> = OnceLock::new();
    static START: OnceLock<Instant> = OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    let request = *REQUEST.get_or_init(|| {
        let value = std::env::var("ROSEMARY_DEBUG_RESIZE").ok()?;
        let (size, after) = value.split_once('@').unwrap_or((value.as_str(), "5"));
        let (width, height) = size.split_once('x')?;
        Some((
            width.trim().parse().ok()?,
            height.trim().parse().ok()?,
            after.trim().parse().unwrap_or(5.0),
        ))
    });
    let Some((width, height, after)) = request else {
        return;
    };
    if DONE.load(std::sync::atomic::Ordering::Relaxed)
        || START.get_or_init(Instant::now).elapsed().as_secs_f64() < after
    {
        return;
    }
    DONE.store(true, std::sync::atomic::Ordering::Relaxed);
    let Some(sdl) = window::sdl_windows().into_iter().next() else {
        return;
    };
    eprintln!("rosemary: appkit: ROSEMARY_DEBUG_RESIZE: resizing to {width}x{height}");
    sdl3::video::set_window_size(sdl, width, height);
}

/// `ROSEMARY_DEBUG_KEY=NAME[,NAME...]@SECONDS`: press and release each key in
/// turn, that many seconds in.
///
/// The companion to `ROSEMARY_DEBUG_RESIZE`, and there for the same reason: a
/// keystroke cannot be produced from a script under a compositor that does not
/// implement the virtual-keyboard protocol, so "does the program answer the
/// keyboard" is otherwise only testable by hand. The event goes through
/// [`deliver`], so the keymap, `-keyDown:` and the responder chain are exercised
/// exactly as a real press would exercise them.
fn debug_key() {
    use std::sync::OnceLock;
    use std::time::Instant;

    static REQUEST: OnceLock<Option<(Vec<u32>, f64)>> = OnceLock::new();
    static START: OnceLock<Instant> = OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    let request = REQUEST.get_or_init(|| {
        let value = std::env::var("ROSEMARY_DEBUG_KEY").ok()?;
        let (names, after) = value.split_once('@').unwrap_or((value.as_str(), "5"));
        let keys: Vec<u32> = names
            .split(',')
            .filter_map(|n| scancode(n.trim()))
            .collect();
        match keys.is_empty() {
            true => None,
            false => Some((keys, after.trim().parse().unwrap_or(5.0))),
        }
    });
    let Some((keys, after)) = request else {
        return;
    };
    let after = *after;
    if DONE.load(std::sync::atomic::Ordering::Relaxed)
        || START.get_or_init(Instant::now).elapsed().as_secs_f64() < after
    {
        return;
    }
    DONE.store(true, std::sync::atomic::Ordering::Relaxed);
    let Some(window) = window::sdl_windows()
        .into_iter()
        .map(sdl3::video::window_id)
        .next()
    else {
        return;
    };
    eprintln!("rosemary: appkit: ROSEMARY_DEBUG_KEY: pressing scancodes {keys:?}");
    for scancode in keys {
        for down in [true, false] {
            deliver(sdl3::video::Event::Key {
                window,
                scancode: *scancode,
                key: 0,
                modifiers: 0,
                down,
                repeat: false,
            });
        }
    }
}

/// The USB HID usage id `ROSEMARY_DEBUG_KEY`'s value names, or a raw number.
pub(crate) fn scancode(name: &str) -> Option<u32> {
    use sdl3::keycodes::scancode;
    Some(match name.to_ascii_lowercase().as_str() {
        "return" | "enter" => scancode::RETURN,
        "escape" => scancode::ESCAPE,
        "tab" => scancode::TAB,
        "space" => scancode::SPACE,
        "right" => scancode::RIGHT,
        "left" => scancode::LEFT,
        "down" => scancode::DOWN,
        "up" => scancode::UP,
        other => other.parse().ok()?,
    })
}

/// `ROSEMARY_TRACE_VIEWS=SECONDS`: print each window and the tree of views under
/// it, once, that many seconds in.
///
/// Companion to `ROSEMARY_DEBUG_RESIZE`, and needed for the same reason: the
/// question a resize raises is which view ended up the wrong size, and the view
/// that matters is one the *guest* made - so it is in no debugger's symbol
/// table, and a release build has inlined every accessor that would name it.
/// Printed after the window's own size so the two can be compared on sight.
fn trace_views() {
    use std::sync::OnceLock;
    use std::time::Instant;

    static AFTER: OnceLock<Option<f64>> = OnceLock::new();
    static START: OnceLock<Instant> = OnceLock::new();
    static DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    let Some(after) = *AFTER.get_or_init(|| {
        std::env::var("ROSEMARY_TRACE_VIEWS")
            .ok()
            .map(|value| value.trim().parse().unwrap_or(5.0))
    }) else {
        return;
    };
    if DONE.load(std::sync::atomic::Ordering::Relaxed)
        || START.get_or_init(Instant::now).elapsed().as_secs_f64() < after
    {
        return;
    }
    DONE.store(true, std::sync::atomic::Ordering::Relaxed);

    let mut out = String::new();
    for object in window::all() {
        // SAFETY: a window this crate made.
        let sdl = unsafe { window::sdl_window(object) };
        let size = sdl3::video::window_size(sdl).unwrap_or((0, 0));
        out.push_str(&format!(
            "rosemary: appkit: window {object:p} sdl {}x{}\n",
            size.0, size.1
        ));
        // SAFETY: null or a view this runtime allocated.
        unsafe { crate::view::describe(window::content_view_of(object), 1, &mut out) };
    }
    eprint!("{out}");
}

pub(crate) fn deliver(event: sdl3::video::Event) {
    if !crate::dialog::deliver_modal(&event) {
        deliver_past_modal(event);
    }
}

/// [`deliver`] for the modal dialog's own loop, which has already had its
/// turn at `event`: queueing it for the dialog again would hand it straight
/// back, and the loop would never wait for input again.
pub(crate) fn deliver_past_modal(event: sdl3::video::Event) {
    use sdl3::video::Event;
    if crate::dialog::deliver(&event) {
        key_withheld(&event);
        return;
    }
    match event {
        // A quit is the whole application, and is the one event that is not
        // about a window: it is what a program's `-applicationShouldTerminate:`
        // would be asked about, and until there is one it ends the run loop the
        // way `-terminate:` does.
        Event::Quit => {
            let app = crate::application::shared();
            if !app.is_null() {
                // SAFETY: `-terminate:` is `void (id, SEL, id)` on the shared
                // application, which this crate installed.
                unsafe {
                    objc::msg_send!(
                        app,
                        objc::sel::get("terminate:"),
                        std::ptr::null_mut() => Id; ()
                    );
                }
            }
        }
        // The compositor's close button, or its shortcut, which is what the
        // title bar's close button is on a Mac: `-performClose:`, so the
        // delegate may refuse and `-close` does the rest.
        Event::WindowClosed { window } => {
            crate::screen::release_relative_pointer(window);
            LOGICAL_MOUSE_CAPTURE.with_borrow_mut(|captures| {
                captures.remove(&window);
            });
            if crate::decor::window_closed(window) {
                return;
            }
            let object = object_for(window);
            if !object.is_null() {
                // SAFETY: `-performClose:` is `void (id, SEL, id)` on a window
                // this crate made.
                unsafe {
                    objc::msg_send!(object, objc::sel::get("performClose:"), object => Id; ());
                }
            }
        }
        Event::WindowHitTest { window } => crate::decor::hit_test_pressed(window),
        Event::WindowState { window } => {
            // Fullscreen may change without a preceding resize event. A
            // presentation worker must not keep the previous fullscreen flag.
            sdl3::video::invalidate_presentation_window(window, &window::sdl_windows());
            let object = object_for(window);
            if !object.is_null() {
                // Synchronous resize/move delegates may release their window.
                let _held = objc::arc::Held::new(object);
                if let Some(name) = window::window_state_changed(object) {
                    post_for(object, name);
                }
            }
        }
        // A program that keeps its own copy of where its window is - a Win32
        // layer mapping client rectangles to the desktop does - learns of a move
        // from this alone. A Wayland toplevel does not move in the desktop
        // this runtime reports (see `window::global_position`), because a
        // program that only listens for the moves it makes itself would keep
        // mapping the pointer against the origin it asked for.
        Event::WindowMoved { window } => {
            crate::decor::present_popup_again(window);
            crate::screen::refresh_relative_pointer(window);
            sdl3::video::invalidate_presentation_window(window, &window::sdl_windows());
            let object = object_for(window);
            if !window::fullscreen_state_pending(object)
                && !window::redundant_fullscreen_geometry(object, None)
            {
                window::autosave_frame(object);
                post(window, window::DID_MOVE);
            }
        }
        Event::DisplayModeChanged { display: _ } => {
            sdl3::video::refresh_window_display_modes(&window::sdl_windows());
        }
        Event::WindowDisplayChanged { window } => {
            sdl3::video::invalidate_presentation_window(window, &window::sdl_windows());
            sdl3::video::window_display_changed(window, &window::sdl_windows());
            post(window, window::DID_CHANGE_SCREEN);
        }
        Event::WindowResized {
            window,
            width,
            height,
        } => {
            sdl3::video::invalidate_presentation_window(window, &window::sdl_windows());
            // The content view follows the window, as it does on
            // `-setContentView:` and for the same reason: a view that kept its
            // old size after a resize would draw into part of the window and
            // report a backing store the window does not have.
            let object = object_for(window);
            let Some(_held_object) = HeldAlive::new(object) else {
                return;
            };
            window::size_settled(object);
            // SAFETY: object resolves this SDL window's live NSWindow.
            window::refresh_idle_opengl_clip(unsafe { window::sdl_window(object) });
            window::fit_content_view(object);
            crate::screen::confine_pointer(object);
            crate::screen::refresh_relative_pointer(window);
            // Re-read and retain the current content view after `fit_content_view`
            // callbacks, which may replace or free the previous one.
            if let Some(held_content) = HeldAlive::new(window::content_view_of(object)) {
                let content = held_content.0;
                // A resized view's tracking rectangle is the wrong shape, and
                // AppKit asks for a new one here rather than resizing the old.
                // SAFETY: retained live view of this crate.
                unsafe { crate::view::update_tracking_areas(content) };
                // Cursor rectangles are in their view's coordinates too. A
                // reset lets a view rebuild rectangles derived from its old bounds
                // before the next cursor hit test chooses the wrong cursor.
                if window::content_view_of(object) == content {
                    // SAFETY: retained live content view of this window.
                    unsafe { crate::cursor::reset_rects_in_tree(content) };
                }
            }
            if !window::fullscreen_state_pending(object)
                && !window::redundant_fullscreen_geometry(object, Some((width, height)))
            {
                window::autosave_frame(object);
                post(window, window::DID_RESIZE);
            }
        }
        // The frame remains in points when a window crosses onto a display at
        // another scale, but its backing store does not. AppKit tells guests to
        // recompute pixel-sized viewports with this notification.
        Event::WindowBackingChanged { window } => {
            sdl3::video::invalidate_presentation_window(window, &window::sdl_windows());
            post(window, window::DID_CHANGE_BACKING_PROPERTIES);
        }
        // Contents that did not change are not presented again on their own.
        Event::WindowExposed { window } => {
            crate::decor::present_popup_again(window);
            crate::backing::present_again(sdl3::video::window_from_id(window));
        }
        Event::WindowMouse { window, entered } => {
            // A disassociated pointer never leaves: its cursor is frozen where
            // it was, and SDL's integrated position reaching a window edge is
            // not the guest's pointer going anywhere. A guest told it left
            // (Unity does) gives the lock up.
            if !entered && !crate::screen::mouse_is_associated() {
                return;
            }
            if !entered {
                crate::decor::pointer_left(window);
            }
            // A menu's popup is chrome from its first pixel; anything else
            // is decided by the moves that follow.
            if entered {
                crate::cursor::set_over_chrome(crate::decor::is_chrome_popup(window));
            }
            // A resize is performed from outside the client area. SDL reports
            // the resulting leave and re-entry as window events rather than
            // mouse-motion events; dropping them leaves an NSTrackingArea
            // owner believing the pointer is outside forever.
            if entered && let Some((x, y, _)) = sdl3::video::mouse_state() {
                track_pointer(window, x, y);
            }
            crate::cursor::apply();
            match entered {
                true => crate::cursor::update_tracking(object_for(window), false),
                false => crate::cursor::forget_tracking(object_for(window)),
            }
        }
        Event::WindowFocus { window, gained } => {
            let entry_focus_epoch = FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire);
            crate::decor::focus_changed(window, gained);
            coreservices::process::set_in_front(window::has_host_focus());
            // Perform local focus-loss input cleanup before `leave_edit_chord`
            // so a reentrant focus gain inside an event monitor cannot skip
            // clearing stale capture or pressed-button state.
            if !gained {
                let losing_object = object_for(window);
                LOGICAL_MOUSE_CAPTURE.with_borrow_mut(|captures| {
                    captures.remove(&window);
                });
                clear_presses_for(losing_object);
                PRESSED_BUTTONS.store(0, std::sync::atomic::Ordering::Relaxed);
                crate::screen::forget_recentring();
                crate::screen::release_relative_pointer(window);
                // Control may be let go where this pump never hears of it.
                leave_edit_chord(0);
                // If an event monitor inside `leave_edit_chord` already
                // processed a newer host focus transition, abandon this stale
                // focus-loss event instead of resigning the newer window.
                if FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) != entry_focus_epoch {
                    return;
                }
            }
            let object = object_for(window);
            // A key popup over this window keeps key across the program
            // losing the host's focus and getting it back.
            let key = window::key_target(object);
            let main_entry = main_window();
            let held_object = HeldAlive::new(object);
            if !object.is_null() && held_object.is_none() {
                forget_announced(object);
            }
            let held_key = HeldAlive::new(key);
            if !key.is_null() && held_key.is_none() {
                forget_announced(key);
            }
            let _held_main_entry = HeldAlive::new(main_entry);
            if !main_entry.is_null() && _held_main_entry.is_none() {
                forget_announced(main_entry);
            }
            if !object.is_null() && gained && held_object.is_some() {
                // `window::KEY` is published inside `refocused` -> `announce_key`
                // only after `-canBecomeKeyWindow` accepts, so a refusing window
                // is never left recorded as key.
                // SDL drops relative mouse mode when focus goes, and a window
                // made while the guest was disassociated never entered it.
                crate::screen::apply_mouse_association();
                crate::screen::confine_pointer(object);
            }
            match gained {
                true => {
                    // Ignore a delayed focus-gain queued before `-orderOut:`:
                    // a hidden window must not regain key or main.
                    if !object.is_null() && !window::is_shown(object) {
                        return;
                    }
                    let key = if !key.is_null() && key != object && !window::is_shown(key) {
                        window::clear_key_if(key);
                        object
                    } else {
                        key
                    };
                    let focus_epoch =
                        FOCUS_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
                    refocused(object, key, focus_epoch);
                }
                // A menu opened from this window's chrome took the keyboard,
                // which a Mac's menu bar does without the window resigning.
                false if crate::decor::menu_open_over(object) => {}
                false => {
                    let focus_epoch =
                        FOCUS_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
                    let key_epoch_before = KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire);
                    let main_epoch_before = MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire);
                    let key_resigned = if held_key.is_some() {
                        resign_key(key)
                    } else {
                        false
                    };
                    let expected_key_epoch = key_epoch_before + u64::from(key_resigned);
                    // Skip stale focus-loss handling if a key-resignation
                    // callback already processed a newer host focus, key, or
                    // main transition.
                    if FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) != focus_epoch
                        || KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire)
                            != expected_key_epoch
                        || MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire)
                            != main_epoch_before
                    {
                        return;
                    }
                    // The main window stays main while focus is on another
                    // window of this program.
                    if !window::has_host_focus() {
                        // Cancel any in-flight pending key window on complete
                        // host focus loss so an outer `announce_key_inner`
                        // cannot later promote it after focus is gone.
                        let pending =
                            PENDING_KEY.swap(0, std::sync::atomic::Ordering::AcqRel) as Id;
                        if !pending.is_null() {
                            clear_deferred_main(pending);
                            if forget(&ANNOUNCED, pending) {
                                KEY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                            }
                        }
                        let main = main_window();
                        // Hold main from the moment it is taken: resign_main
                        // posts a notification whose guest callback may drop
                        // its last other reference, hide the window, or drive
                        // a nested focus cycle. Publish restoration state
                        // before dispatching so a nested handler's newer state
                        // cannot be overwritten on unwind.
                        let held_main = HeldAlive::new(main);
                        if held_main.is_none() {
                            if !main.is_null() {
                                forget_announced(main);
                            }
                        } else {
                            let main_was_shown = window::is_shown(main);
                            RESIGNED_MAIN
                                .store(main as usize, std::sync::atomic::Ordering::Release);
                            let main_epoch_resign =
                                MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire);
                            let main_resigned = resign_main(main);
                            if main_was_shown
                                && !window::is_shown(main)
                                && FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
                                    == focus_epoch
                                && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire)
                                    == main_epoch_resign + u64::from(main_resigned)
                            {
                                forget(&RESIGNED_MAIN, main);
                            }
                        }
                    }
                }
            }
        }
        Event::Key {
            window: id,
            scancode,
            key,
            modifiers,
            down,
            repeat,
        } => {
            use crate::keymap::ChordStep;
            let step = crate::keymap::edit_chord_step(scancode, modifiers, down);
            if step == ChordStep::Leave {
                leave_edit_chord(modifiers);
            }
            if crate::decor::key(scancode, down) {
                key_withheld(&event);
                return;
            }
            let text = crate::keymap::characters(
                scancode,
                crate::keymap::typed_key(scancode, key, modifiers),
            );
            let window = window::key_target(object_for(id));
            if window.is_null() {
                key_withheld(&event);
                return;
            }
            let modifier = crate::keymap::is_modifier(scancode);
            if step == ChordStep::Begin {
                begin_edit_chord(id, window, modifiers);
            }
            let event = nsevent::make(Fields {
                // A modifier is `-flagsChanged:`, not a key down: AppKit has no
                // key-up for one, and a guest that treated it as a key would
                // see shift as a character.
                kind: match (modifier, down) {
                    (true, _) => kind::FLAGS_CHANGED,
                    (false, true) => kind::KEY_DOWN,
                    (false, false) => kind::KEY_UP,
                },
                modifiers: crate::keymap::modifiers(modifiers) | crate::keymap::key_flags(scancode),
                key_code: crate::keymap::virtual_key(scancode),
                characters: objc::arc::autorelease(foundation::string::from_str(&text)),
                repeat,
                window,
                ..Fields::default()
            });
            // SDL queues a key's resolved text directly behind it, and the key
            // is not sent until the guest asks for it - after this pump has
            // moved on. The text goes with the key so the responder that
            // interprets it is the one that types it.
            if down && !modifier {
                let typed = match SCRIPTED_TEXT.with(|scripted| scripted.take()) {
                    Some(scripted) => scripted,
                    None => sdl3::video::take_next_text().or_else(|| layout_text(window, &text)),
                };
                if let Some(typed) = typed {
                    nsevent::attach_text(event, &typed);
                }
            }
            queue_input(window, event);
            // A Control pressed or let go during the chord went out above as
            // Command, and the chord now covers the sides still held; the last
            // one let go ends it.
            if crate::keymap::edit_chord() != 0
                && matches!(scancode, scancode::LCTRL | scancode::RCTRL)
            {
                crate::keymap::set_edit_chord(modifiers & keymod::CTRL);
            }
        }
        // A key event describes a physical key. Text input is the separate,
        // layout- and IME-resolved commit, and must go to the focused
        // `NSTextInputClient`; `-characters` is not a substitute for it.
        Event::Text { window, text } => {
            let window = window::key_target(object_for(window));
            let responder = responder_of(window);
            if crate::text::accepts_host_text(responder) {
                crate::text::commit(responder, &text);
            }
        }
        Event::TextEditing {
            window,
            text,
            start,
            length,
        } => {
            let window = window::key_target(object_for(window));
            let responder = responder_of(window);
            if crate::text::accepts_host_text(responder) {
                crate::text::compose(responder, &text, start, length);
            }
        }
        Event::MouseMotion {
            window: id,
            x,
            y,
            dx,
            dy,
            buttons,
        } => {
            crate::cursor::mouse_moved();
            // A physical X11 pointer that starts outside its 1-pixel barrier
            // can move on one axis until it crosses the region again. The
            // repair affects only cursor position, not the SDL raw deltas.
            crate::screen::repair_relative_pointer(id);
            if take_warp_echo(x, y) {
                return;
            }
            // The first real motion after a warp is the one that reports it.
            let warped = take_warp_delta();
            crate::screen::note_recentring_motion();
            // Ending puts the physical cursor where the guest's pointer is,
            // so that is where this motion is reported; while it lasts, SDL's
            // position is a relative-mode one and only the deltas are real.
            let (x, y) = if crate::screen::end_recentring_if_idle((x, y)) {
                pointer_position()
            } else if crate::screen::recentring() {
                crate::screen::hold_recentred_cursor(id);
                let (px, py) = pointer_position();
                warp_pointer(px + dx, py + dy);
                (px + dx, py + dy)
            } else {
                (x, y)
            };
            crate::cgevent::note_mouse_delta(dx, dy);
            crate::screen::hold_at_edge(id, x, y, dx, dy);
            // SDL's position keeps integrating the deltas of a disassociated
            // pointer, so it wanders over the chrome while the cursor the
            // program sees sits still. The chrome is for a pointer that moves.
            let on_chrome = match crate::screen::mouse_is_associated() {
                true => crate::decor::pointer_moved(id, x, y),
                false => false,
            };
            crate::cursor::set_over_chrome(on_chrome);
            if on_chrome {
                return;
            }
            // A window being dragged by `-performWindowDragWithEvent:` consumes
            // the move: it moved the window, and AppKit does not also report it
            // as a drag inside the window it just moved.
            if crate::window::drag_moved() {
                return;
            }
            let held = crate::button::held(buttons);
            // A disassociated pointer reports the deltas and none of the
            // movement: the location a guest reads back is where the cursor was
            // when it broke the link, which is what CoreGraphics does and what
            // SDL, still tracking a position inside the window, does not.
            let (x, y) = track_pointer(id, x, y);
            if !mouse_inside_logical_window(id, x, y) && !capture_allows_drag(id, buttons) {
                crate::cursor::forget_tracking(object_for(id));
                return;
            }
            // Before the drop below: a cursor rectangle applies whether or not
            // anything asked for `-mouseMoved:`, and AppKit re-decides the
            // pointer on every move rather than only when a rectangle changes.
            crate::cursor::apply();
            crate::cursor::update_tracking(object_for(id), held.is_some());
            let fields = |window, location| Fields {
                kind: crate::button::dragged_kind(held),
                modifiers: current_modifiers(),
                location,
                delta: NSPoint {
                    x: dx as f64 + warped.0,
                    y: dy as f64 + warped.1,
                },
                button: held.map_or(0, crate::button::number),
                window,
                ..Fields::default()
            };
            // One move is one event through the monitors and the application,
            // however many tracking areas then hand it to their owners.
            let areas = match held {
                Some(_) => Vec::new(),
                None => crate::cursor::mouse_moved_areas(object_for(id)),
            };
            let to_areas = !areas.is_empty();
            areas.into_iter().for_each(objc::arc::release);
            if held.is_none() && !to_areas && !wants_mouse_moved(object_for(id)) {
                if tracing() {
                    eprintln!(
                        "rosemary: appkit: -mouseMoved: dropped: the window did not ask for it \
                         and no view is tracking"
                    );
                }
                return;
            }
            send(id, Some((x, y)), fields);
        }
        Event::MouseButton {
            window: id,
            button,
            down,
            clicks,
            x,
            y,
        } => {
            // Before anything can consume the release, so the cursor is freed
            // with the drag; the release then lands where the guest's pointer
            // is, not at SDL's relative-mode position.
            let buttons = note_button(button, down);
            if !down && buttons == 0 {
                crate::screen::suspend_relative_pointer();
            }
            let (x, y) = match !down && crate::screen::end_recentring_on_release((x, y), buttons) {
                true => pointer_position(),
                false => (x, y),
            };
            // The point the guest sees: a disassociated pointer's click lands
            // where its cursor froze, not where SDL's integrated position is.
            let (cx, cy) = track_pointer(id, x, y);
            if crate::decor::pointer_button(id, button, down, clicks, cx, cy) {
                // A release consumed by chrome must still end any previous
                // guest capture; otherwise later motion could leak past the edge.
                if !down {
                    capture_mouse_button(id, button, false, false);
                }
                return;
            }
            let kind = crate::button::event_kind(button, down);
            // The release ends a window drag. The event is still delivered: a
            // guest that started the drag from its own `-mouseDown:` is holding
            // a button as far as it knows, and swallowing the up would leave it
            // there.
            if !down {
                crate::window::end_drag();
            }
            let (x, y) = track_pointer(id, x, y);
            if !capture_mouse_button(id, button, down, mouse_inside_logical_window(id, x, y)) {
                return;
            }
            // A Control-click during an editing chord is a Control-click.
            if down {
                leave_edit_chord(sdl3::video::keyboard_modifiers());
            }
            let modifiers = match button == sdl3::mouse::LEFT && plain_control_click() {
                true => without_control(current_modifiers()),
                false => current_modifiers(),
            };
            send(id, Some((x, y)), |window, location| Fields {
                kind,
                modifiers,
                location,
                button: crate::button::number(button),
                clicks: i64::from(clicks),
                window,
                ..Fields::default()
            });
        }
        // A wheel event carries no position, so it goes to the view the pointer
        // was last over - which is where the wheel turned.
        Event::MouseWheel { window: id, x, y } => {
            let at = *POINTER.lock().unwrap_or_else(|e| e.into_inner());
            if !mouse_inside_logical_window(id, at.0, at.1) {
                return;
            }
            send(id, Some(at), |window, location| Fields {
                kind: kind::SCROLL_WHEEL,
                modifiers: current_modifiers(),
                location,
                delta: NSPoint {
                    x: x as f64,
                    y: y as f64,
                },
                window,
                ..Fields::default()
            });
        }
        Event::Pinch {
            window: id,
            scale,
            phase,
        } => {
            use sdl3::video::PinchPhase;
            let (phase, magnification) = match phase {
                PinchPhase::Began => (nsevent::phase::BEGAN, 0.0),
                PinchPhase::Changed if scale.is_finite() && scale > 0.0 => {
                    (nsevent::phase::CHANGED, f64::from(scale) - 1.0)
                }
                PinchPhase::Changed => return,
                PinchPhase::Ended => (nsevent::phase::ENDED, 0.0),
            };
            // SDL's Cocoa backend can report a pinch without a window ID.
            let id = if id == 0 {
                let pointer = POINTER_WINDOW.load(std::sync::atomic::Ordering::Relaxed);
                if !object_for(pointer).is_null() {
                    pointer
                } else {
                    // SAFETY: null or a live window of this crate's.
                    let sdl = unsafe { window::sdl_window(window::key_window()) };
                    if sdl.is_null() {
                        return;
                    }
                    sdl3::video::window_id(sdl)
                }
            } else {
                id
            };
            let at = pointer_position();
            if !mouse_inside_logical_window(id, at.0, at.1) {
                return;
            }
            send(id, Some(at), |window, location| Fields {
                kind: kind::MAGNIFY,
                modifiers: current_modifiers(),
                location,
                magnification,
                phase,
                window,
                ..Fields::default()
            });
        }
        Event::Other(_) => {}
    }
}

/// Tell a window's guest where the window actually is and how large it actually
/// is, by posting the pair of notifications a real move and resize would.
///
/// On a Mac a window is placed and sized exactly as the program asked, so the
/// program never has to look again. A Wayland compositor places a toplevel
/// itself and may hand back a different size, and a toolkit that never hears
/// about it keeps mapping pointer positions against a window that is elsewhere.
/// The same pair is what a toolkit waits for before it treats a window as
/// on-screen at all.
pub fn window_geometry_changed(object: Id) {
    // SAFETY: a window this crate made.
    let sdl = unsafe { window::sdl_window(object) };
    if sdl.is_null() {
        return;
    }
    let id = sdl3::video::window_id(sdl);
    // Only when the compositor actually chose a different size. `-windowDidResize:`
    // is not a notification a program merely notes: Unreal rebuilds its viewport
    // from it, which means dropping the GL context on the thread that draws and
    // taking it on the thread that runs this - and a context handed back and
    // forth is the one thing the GL under this runtime cannot do. A window that
    // came back the size it asked for has nothing to say.
    if window::fullscreen_frame(object).is_none()
        && let Some((width, height)) = sdl3::video::window_size(sdl)
        && window::requested_size(object) != Some((width, height))
    {
        deliver(sdl3::video::Event::WindowResized {
            window: id,
            width,
            height,
        });
    }
    post(id, window::DID_MOVE);
}

/// The SDL window an editing chord's Command went to, which is told when the
/// chord ends however the release of Control was lost.
static CHORD_WINDOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Turn the held Control into Command before an editing key, as the guest
/// would see a Mac user let go of one and press the other: `-flagsChanged:`
/// for each, so a program that tracks its modifier keys from those events,
/// rather than reading the key's own flags, agrees about which is down.
fn begin_edit_chord(id: u32, window: Id, sdl_modifiers: u16) {
    let sides = sdl_modifiers & keymod::CTRL;
    let rest = sdl_modifiers & !keymod::CTRL;
    let mut control = sides;
    for side in [keymod::LCTRL, keymod::RCTRL]
        .into_iter()
        .filter(|s| sides & s != 0)
    {
        control &= !side;
        let flags = crate::keymap::chord_flags(rest, control, 0);
        flags_changed(window, crate::keymap::chord_control(side), flags);
    }
    let mut command = 0;
    for side in [keymod::LCTRL, keymod::RCTRL]
        .into_iter()
        .filter(|s| sides & s != 0)
    {
        command |= side;
        let flags = crate::keymap::chord_flags(rest, 0, command);
        flags_changed(window, crate::keymap::chord_command(side), flags);
    }
    CHORD_WINDOW.store(id, std::sync::atomic::Ordering::Relaxed);
    crate::keymap::set_edit_chord(sides);
}

/// End an editing chord before an event it must not touch: the guest sees
/// Command let go, then Control pressed again for each side `sdl_modifiers`
/// still holds. Nothing when no chord is running.
pub(crate) fn leave_edit_chord(sdl_modifiers: u16) {
    let sides = crate::keymap::edit_chord();
    if sides == 0 {
        return;
    }
    crate::keymap::set_edit_chord(0);
    let window = object_for(CHORD_WINDOW.load(std::sync::atomic::Ordering::Relaxed));
    if window.is_null() {
        return;
    }
    let rest = sdl_modifiers & !keymod::CTRL;
    let mut command = sides;
    for side in [keymod::LCTRL, keymod::RCTRL]
        .into_iter()
        .filter(|s| sides & s != 0)
    {
        command &= !side;
        let flags = crate::keymap::chord_flags(rest, 0, command);
        flags_changed(window, crate::keymap::chord_command(side), flags);
    }
    let held = sdl_modifiers & keymod::CTRL;
    let mut control = 0;
    for side in [keymod::LCTRL, keymod::RCTRL]
        .into_iter()
        .filter(|s| held & s != 0)
    {
        control |= side;
        let flags = crate::keymap::chord_flags(rest, control, 0);
        flags_changed(window, crate::keymap::chord_control(side), flags);
    }
}

/// A key event the guest will not see, because a dialog, a menu or a missing
/// window took it: if it was the release that ends the editing chord, or shows
/// the chord is stale, end the chord anyway rather than leave Control reported
/// as Command.
pub(crate) fn key_withheld(event: &sdl3::video::Event) {
    use crate::keymap::ChordStep;
    let sdl3::video::Event::Key {
        scancode,
        modifiers,
        down,
        ..
    } = *event
    else {
        return;
    };
    if matches!(
        crate::keymap::edit_chord_step(scancode, modifiers, down),
        ChordStep::Leave | ChordStep::EndAfter
    ) {
        leave_edit_chord(modifiers);
    }
}

fn flags_changed(window: Id, key_code: u16, modifiers: u64) {
    queue_input(
        window,
        nsevent::make(Fields {
            kind: kind::FLAGS_CHANGED,
            modifiers,
            key_code,
            window,
            ..Fields::default()
        }),
    );
}

fn current_modifiers() -> u64 {
    crate::keymap::modifiers(sdl3::video::keyboard_modifiers())
}

/// `ROSEMARY_PLAIN_CTRL_CLICK=1`: report a left click made with Control held
/// as one made without it. A workaround
pub const PLAIN_CTRL_CLICK_ENV: &str = "ROSEMARY_PLAIN_CTRL_CLICK";

fn plain_control_click() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(PLAIN_CTRL_CLICK_ENV).is_some_and(|v| v != "0"))
}

/// Modifier flags with Control taken out, the side bits included.
fn without_control(modifiers: u64) -> u64 {
    use crate::keymap::flags;
    modifiers & !(flags::CONTROL | flags::DEVICE_LCTL | flags::DEVICE_RCTL)
}

/// Offer a key press to whatever takes it as a key equivalent: the window's
/// views, then the main menu. True when something did.
fn key_equivalent(window: Id, fields: Fields, text: &str) -> bool {
    use crate::keymap::flags;
    let modifiers = fields.modifiers;
    let function_key = text
        .chars()
        .next()
        .is_some_and(|c| ('\u{F700}'..='\u{F8FF}').contains(&c));
    if modifiers & (flags::COMMAND | flags::CONTROL) == 0 && !function_key {
        return false;
    }
    let sel = objc::sel::get("performKeyEquivalent:");
    let offer = |receiver: Id, event: Id| {
        if receiver.is_null() {
            return false;
        }
        // SAFETY: `-performKeyEquivalent:` is `BOOL (id, SEL, NSEvent *)` on
        // windows and menus, both of which this crate installs it on.
        unsafe {
            let f: unsafe extern "C" fn(Id, objc::sel::Sel, Id) -> u8 =
                std::mem::transmute(objc::msg::entry());
            f(receiver, sel, event) != 0
        }
    };
    let menu = crate::menu::main_menu();
    let event = nsevent::make(fields);
    offer(window, event) || offer(menu, event)
}

// Only the physical SDL container receives host mouse input. Mouse-downs
// within the logical AppKit window establish capture: subsequent drags and
// their matching mouse-up must still reach the guest across its boundary.
// Store capture per SDL window and per button (SDL button masks).
thread_local! {
    static LOGICAL_MOUSE_CAPTURE: std::cell::RefCell<std::collections::HashMap<u32, u32>> =
        std::cell::RefCell::new(std::collections::HashMap::new());
}

fn mouse_inside_logical_window(id: u32, x: f32, y: f32) -> bool {
    // A disassociated or recentred pointer's position is frozen, not where the
    // input is: its deltas and clicks belong to the window wherever it froze.
    if !crate::screen::mouse_is_associated() || crate::screen::recentring() {
        return true;
    }
    let object = object_for(id);
    !object.is_null() && window::accepts_surface_point(object, x, y)
}

/// The SDL button mask as of the button event being handled. SDL's own state
/// already includes events still queued behind it.
static PRESSED_BUTTONS: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Whether any mouse button is down, as of the events delivered so far.
pub(crate) fn button_is_down() -> bool {
    PRESSED_BUTTONS.load(std::sync::atomic::Ordering::Relaxed) != 0
}

/// Record a press or release, returning the buttons held after it.
fn note_button(button: u8, down: bool) -> u32 {
    let mask = sdl3::mouse::mask(button);
    let order = std::sync::atomic::Ordering::Relaxed;
    match down {
        true => PRESSED_BUTTONS.fetch_or(mask, order) | mask,
        false => PRESSED_BUTTONS.fetch_and(!mask, order) & !mask,
    }
}

fn capture_mouse_button(id: u32, button: u8, down: bool, inside: bool) -> bool {
    LOGICAL_MOUSE_CAPTURE.with_borrow_mut(|captures| {
        let held = captures.entry(id).or_default();
        let mask = sdl3::mouse::mask(button);
        let delivery = inside || (!down && *held & mask != 0);
        if down {
            if inside {
                *held |= mask;
            }
        } else {
            *held &= !mask;
        }
        if *held == 0 {
            captures.remove(&id);
        }
        delivery
    })
}

fn capture_allows_drag(id: u32, buttons: u32) -> bool {
    LOGICAL_MOUSE_CAPTURE
        .with_borrow(|captures| captures.get(&id).is_some_and(|held| *held & buttons != 0))
}

/// A pointer position SDL reports against the window's top-left, in the
/// bottom-left frame `-locationInWindow` promises.
///
/// The base coordinate system is the whole frame, so a titlebar this runtime
/// draws is above the content view's top.
fn location(window: Id, x: f32, y: f32) -> NSPoint {
    // Only a fullscreen logical frame is placed by the host surface: a
    // windowed frame follows `-setFrame:` before SDL's resize lands.
    if window::fullscreen_frame(window).is_some()
        && let Some(point) = window::point_from_surface(window, f64::from(x), f64::from(y))
    {
        return point;
    }
    crate::geometry::point_in_window(x as f64, y as f64, base_height(window))
}

/// The height of a window's base coordinate system: its content and the
/// titlebar this runtime draws above it.
pub(crate) fn base_height(window: Id) -> f64 {
    let content = window::content_view_of(window);
    let height = match content.is_null() {
        true => 0.0,
        // SAFETY: `-bounds` is `NSRect (id, SEL)` on a view this crate made.
        // `NSRect` returns through a buffer, so this is the `_stret` entry:
        // through the other one the receiver would be the return slot.
        false => unsafe {
            let f: unsafe extern "C" fn(Id, objc::sel::Sel) -> foundation::geometry::NSRect =
                std::mem::transmute(objc::msg::entry_stret());
            f(content, objc::sel::get("bounds")).size.height
        },
    };
    height + window::content_inset(window)
}

/// Queue one mouse event for its window, which `-[NSApplication sendEvent:]`
/// hands it to once the guest's loop or `-run` takes it.
fn send(id: u32, at: Option<(f32, f32)>, fields: impl FnOnce(Id, NSPoint) -> Fields) {
    let window = object_for(id);
    if window.is_null() {
        return;
    }
    let point = at.map(|(x, y)| location(window, x, y)).unwrap_or_default();
    queue_input(window, nsevent::make(fields(window, point)));
}

/// Hand a built event to its window's `-sendEvent:`, after the local monitors.
pub(crate) fn dispatch(window: Id, event: Id) {
    crate::cgevent::count(nsevent::kind_of(event));
    // Before the window sees it, which is where AppKit runs a local monitor: a
    // monitor exists to swallow an event, and one that ran afterwards could
    // only take it back.
    if !crate::monitor::allows(event) {
        if tracing() {
            eprintln!("rosemary: appkit: a local event monitor swallowed the event");
        }
        return;
    }
    // Through the application's `-sendEvent:`, as AppKit delivers every event:
    // a principal class may override it to see input first, and SDL's Cocoa
    // backend reads the keyboard there and nowhere else.
    let app = crate::application::shared();
    if !app.is_null() {
        // SAFETY: the shared application is live for the process.
        unsafe { crate::application::send_event_through(app, event) };
        return;
    }
    send_to_window(window, event);
}

/// Keep `object` until the pool around the event drains. A handler may drop the
/// last other reference to its own view and window and return into them.
pub(crate) fn keep_through_event(object: Id) {
    objc::arc::autorelease(objc::arc::retain(object));
}

fn send_to_window(window: Id, event: Id) {
    let sel = objc::sel::get("sendEvent:");
    // SAFETY: `-sendEvent:` is `void (id, SEL, NSEvent *)`, and every window
    // has one - this crate installs the default on `NSWindow`.
    unsafe {
        objc::msg_send!(window, sel, event => Id; ());
    }
    if nsevent::kind_of(event) == kind::KEY_DOWN {
        window::follow_key_interpretation(window);
    }
}

/// `-[NSApplication sendEvent:]`: offer a key equivalent, then hand the event
/// to the window it is in.
///
/// An event with no window - an application-defined one a guest posted to wake
/// itself - has nowhere further to go.
pub(crate) fn route_from_application(event: Id) {
    let Some(fields) = nsevent::fields_of(event) else {
        return;
    };
    let window = fields.window;
    if window.is_null() {
        return;
    }
    keep_through_event(window);
    // A key equivalent is the menu's, offered before the key reaches the first
    // responder, and after an override of this method has seen the key.
    if fields.kind == kind::KEY_DOWN {
        let text = match fields.characters.is_null() {
            true => String::new(),
            // SAFETY: `-characters` is a string this crate made.
            false => {
                String::from_utf8_lossy(&unsafe { foundation::string::bytes(fields.characters) })
                    .into_owned()
            }
        };
        if key_equivalent(window, fields, &text) {
            return;
        }
    }
    send_to_window(window, event);
}

/// `-[NSWindow sendEvent:]`: route one event to the responder it belongs to.
///
/// The default AppKit routing, and the two halves of it are not the same rule:
/// an event with a position goes to the view under it, and a key event goes to
/// the first responder. Either way the search walks up the responder chain from
/// there, and an event nothing implements is dropped.
/// `ROSEMARY_EVENT_LOG=FILE`: append a line per input event and scripted
/// action to a file.
///
/// Not stderr: a guest which redirects its own - Studio replaces it with its
/// log file once it is running - takes every later trace line with it, and
/// input arrives long after that.
pub const LOG_ENV: &str = "ROSEMARY_EVENT_LOG";

fn log_path() -> Option<&'static std::path::Path> {
    static PATH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| std::env::var_os(LOG_ENV).map(std::path::PathBuf::from))
        .as_deref()
}

pub fn debug_log(line: &str) {
    use std::io::Write;
    let Some(path) = log_path() else {
        return;
    };
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(file, "{line}");
    }
}

/// What [`route`] is about to do with an event, for [`LOG_ENV`]: where it is,
/// which tracking area it came from, and the view under it.
fn log_route(window: Id, event: Id, kind: u64) {
    if log_path().is_none() {
        return;
    }
    let at = nsevent::location_of(event);
    // SAFETY: null or the content view, which this crate made.
    let hit = unsafe { crate::view::hit_test(window::content_view_of(window), at) };
    // SAFETY: null or a live object this runtime allocated.
    let class = unsafe { objc::object::class_of(hit) }.map_or("-", objc::class::Class::name_str);
    let rect = crate::view::rect_in_window(hit);
    let local = crate::view::point_from_window(hit, at);
    debug_log(&format!(
        "route kind {kind} window {window:p} at ({:.1},{:.1}) area {:p} hit {hit:p} {class} \
         in window ({:.1},{:.1} {:.0}x{:.0}) local ({:.1},{:.1})",
        at.x,
        at.y,
        nsevent::tracking_area_of(event),
        rect.origin.x,
        rect.origin.y,
        rect.size.width,
        rect.size.height,
        local.x,
        local.y,
    ));
}

/// A button that is down: the window it was pressed in and the view, retained,
/// that took the press.
#[derive(Clone, Copy)]
struct Press {
    window: Id,
    view: Id,
}

/// The buttons AppKit tells apart by event type.
#[derive(Clone, Copy)]
enum Button {
    Left,
    Right,
    Other,
}

/// Where in a press an event is.
enum Stage {
    Down,
    Dragged,
    Up,
}

fn press_stage(kind: u64) -> Option<(Button, Stage)> {
    Some(match kind {
        kind::LEFT_MOUSE_DOWN => (Button::Left, Stage::Down),
        kind::LEFT_MOUSE_DRAGGED => (Button::Left, Stage::Dragged),
        kind::LEFT_MOUSE_UP => (Button::Left, Stage::Up),
        kind::RIGHT_MOUSE_DOWN => (Button::Right, Stage::Down),
        kind::RIGHT_MOUSE_DRAGGED => (Button::Right, Stage::Dragged),
        kind::RIGHT_MOUSE_UP => (Button::Right, Stage::Up),
        kind::OTHER_MOUSE_DOWN => (Button::Other, Stage::Down),
        kind::OTHER_MOUSE_DRAGGED => (Button::Other, Stage::Dragged),
        kind::OTHER_MOUSE_UP => (Button::Other, Stage::Up),
        _ => return None,
    })
}

thread_local! {
    static PRESSES: std::cell::Cell<[Option<Press>; 3]> =
        const { std::cell::Cell::new([None; 3]) };
}

/// Swap the press of `button` for `press`, returning the one it had.
fn replace_press(button: Button, press: Option<Press>) -> Option<Press> {
    let mut presses = PRESSES.get();
    let old = std::mem::replace(&mut presses[button as usize], press);
    PRESSES.set(presses);
    old
}

/// Drop pressed-view captures belonging to `window` on focus loss so a missing
/// release outside that window cannot retain a stale view or route a later drag
/// to it, while preserving active presses in other windows.
fn clear_presses_for(window: Id) {
    if window.is_null() {
        return;
    }
    let mut presses = PRESSES.get();
    let mut dropped = [None; 3];
    for (slot, out) in presses.iter_mut().zip(dropped.iter_mut()) {
        if slot.is_some_and(|press| press.window == window) {
            *out = slot.take();
        }
    }
    PRESSES.set(presses);
    for press in dropped.into_iter().flatten() {
        objc::arc::release(press.view);
    }
}

/// Where a positional event goes, and the press it ends, whose view is kept
/// alive until the event has been delivered.
struct Target {
    view: Id,
    ended: Option<Id>,
}

impl Target {
    fn to(view: Id) -> Self {
        Self { view, ended: None }
    }
}

impl Drop for Target {
    fn drop(&mut self) {
        if let Some(view) = self.ended {
            objc::arc::release(view);
        }
    }
}

/// Which view a positional event of `kind` goes to, given the one under it.
///
/// AppKit sends the drags and the release of a press to the view that took the
/// press, wherever the pointer goes. An event routed through another window
/// is located in that window, so it goes to the view under it there instead.
fn pressed_view(window: Id, kind: u64, under_pointer: Id) -> Target {
    let Some((button, stage)) = press_stage(kind) else {
        return Target::to(under_pointer);
    };
    let in_window = |press: Press| match press.window == window {
        true => press.view,
        false => under_pointer,
    };
    match stage {
        Stage::Down => {
            let view = objc::arc::retain(under_pointer);
            // A release a guest's own tracking loop took never reached here.
            if let Some(stale) = replace_press(button, Some(Press { window, view })) {
                objc::arc::release(stale.view);
            }
            Target::to(under_pointer)
        }
        Stage::Dragged => {
            Target::to(PRESSES.get()[button as usize].map_or(under_pointer, in_window))
        }
        Stage::Up => match replace_press(button, None) {
            Some(press) => Target {
                view: in_window(press),
                ended: Some(press.view),
            },
            None => Target::to(under_pointer),
        },
    }
}

/// Send a tracking area's event to the area's owner, which need not be a view
/// and is not reached by walking up from one.
fn send_to_tracking_owner(area: Id, selector: &str, event: Id) {
    let sel = objc::sel::get(selector);
    let owner = crate::cursor::tracking_owner_of(area);
    // SAFETY: null or a live object: an owner removes its areas before
    // it goes, as AppKit requires.
    let method = unsafe { objc::object::class_of(owner) }.and_then(|c| c.method(sel));
    if tracing() {
        eprintln!(
            "rosemary: appkit: -{selector} to tracking area owner {owner:p}{}",
            match method.is_some() {
                true => "",
                false => " - NOT implemented",
            }
        );
    }
    if let Some(method) = method {
        keep_through_event(owner);
        // SAFETY: every tracking method is `void (id, SEL, NSEvent *)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, objc::sel::Sel, Id) =
                std::mem::transmute(method.implementation());
            f(owner, sel, event);
        }
    }
}

pub fn route(window: Id, event: Id) {
    let kind = nsevent::kind_of(event);
    log_route(window, event, kind);
    let Some(selector) = responder_selector(kind) else {
        return;
    };
    let sel = objc::sel::get(selector);
    keep_through_event(window);
    let area = nsevent::tracking_area_of(event);
    if !area.is_null() {
        send_to_tracking_owner(area, selector, event);
        return;
    }
    // An area made with `NSTrackingMouseMoved` has its owner sent the move,
    // and that is the whole of the delivery: the view under the pointer is not
    // sent it a second time.
    if kind == kind::MOUSE_MOVED {
        let areas = crate::cursor::mouse_moved_areas(window);
        let delivered = !areas.is_empty();
        for area in areas {
            send_to_tracking_owner(area, selector, event);
            objc::arc::release(area);
        }
        if delivered {
            return;
        }
    }
    let target = match positional(kind) {
        // SAFETY: null or the content view, which this crate made.
        true => pressed_view(window, kind, unsafe {
            crate::view::hit_test(window::content_view_of(window), nsevent::location_of(event))
        }),
        false => Target::to(responder_of(window)),
    };
    let start = target.view;
    // Retain `start` across mouse-down callbacks through responder lookup: an
    // `-acceptsFirstResponder` override can detach the view and dispatch a
    // nested mouse-down that releases its `PRESSES` entry before `chain` runs.
    let _held_start = if start.is_null() {
        None
    } else {
        let Some(held) = HeldAlive::new(start) else {
            return;
        };
        Some(held)
    };
    if kind == kind::LEFT_MOUSE_DOWN {
        window::mouse_down(window, start);
        focus_clicked(window, start);
    }
    let Some((responder, method)) = chain(start, sel) else {
        if tracing() {
            eprintln!("rosemary: appkit: -{selector}: nothing from {start:p} up implements it");
        }
        return;
    };
    if tracing() {
        // SAFETY: a live object this runtime allocated.
        let class = unsafe { objc::object::class_of(responder) };
        eprintln!(
            "rosemary: appkit: -{selector} to {responder:p} ({})",
            class.map_or("no class", |c| c.name_str()),
        );
    }
    keep_through_event(responder);
    // SAFETY: every responder method here is `void (id, SEL, NSEvent *)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, objc::sel::Sel, Id) =
            std::mem::transmute(method.implementation());
        f(responder, sel, event);
    }
}

/// Whether `view` takes first responder by its own answer: NSView's default
/// here says yes for every view, so it does not count.
pub(crate) fn accepts_first_responder(view: Id) -> bool {
    let sel = objc::sel::get("acceptsFirstResponder");
    // SAFETY: null or a live object this runtime allocated.
    let Some(method) = unsafe { objc::object::class_of(view) }.and_then(|c| c.method(sel)) else {
        return false;
    };
    if crate::view::is_default_accepts_first_responder(method.implementation()) {
        return false;
    }
    // SAFETY: `BOOL (id, SEL)`, the class's own implementation.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, objc::sel::Sel) -> u8 =
            std::mem::transmute(method.implementation());
        f(view, sel) != 0
    })
}

fn focus_clicked(window: Id, view: Id) {
    let prev_responder = responder_of(window);
    if prev_responder == view || !accepts_first_responder(view) || responder_of(window) == view {
        return;
    }
    // Revalidate both that `view` still belongs to `window` and that a nested
    // click inside `-acceptsFirstResponder` did not already select a newer
    // first responder.
    // SAFETY: `view` is retained alive by the caller.
    if responder_of(window) != prev_responder
        || (crate::view::is_view(view) && unsafe { crate::view::window_of(view) } != window)
    {
        return;
    }
    // SAFETY: `-makeFirstResponder:` is `BOOL (id, SEL, NSResponder *)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, objc::sel::Sel, Id) -> u8 =
            std::mem::transmute(objc::msg::entry());
        f(window, objc::sel::get("makeFirstResponder:"), view);
    }
}

/// The text a key types by the keyboard layout alone, when the host input
/// method was off for it and so resolved none.
///
/// It is off while the first responder keeps keys from the text system, and
/// comes back once one is interpreted: that key still has to type.
///
/// FIXME (ACCURACY): the key that turns the input method back on is not
/// composed by it, so a dead key or an IME's first keystroke types its plain
/// character instead.
fn layout_text(window: Id, characters: &str) -> Option<String> {
    match window::host_text_input_active(window) {
        true => None,
        false => typed_characters(characters),
    }
}

/// A key's `-characters` when they are text, and not the control character
/// or private-use scalar AppKit gives an editing or function key.
fn typed_characters(characters: &str) -> Option<String> {
    let function_keys = '\u{F700}'..='\u{F8FF}';
    let typed = characters
        .chars()
        .all(|c| !c.is_control() && !function_keys.contains(&c));
    (typed && !characters.is_empty()).then(|| characters.to_owned())
}

thread_local! {
    /// Text a script typed for the key it is about to deliver, standing in for
    /// the host text SDL would have queued behind it. See [`deliver_typed_key`].
    static SCRIPTED_TEXT: std::cell::Cell<Option<Option<String>>> =
        const { std::cell::Cell::new(None) };
}

/// Deliver a scripted key down with the text a real keyboard would have
/// resolved for it. Returns the text if the key never became an event - a
/// dialog or the decorations took it - so the caller can deliver it as text.
pub(crate) fn deliver_typed_key(event: sdl3::video::Event, text: Option<String>) -> Option<String> {
    SCRIPTED_TEXT.with(|scripted| scripted.set(Some(text)));
    deliver(event);
    SCRIPTED_TEXT.with(|scripted| scripted.take()).flatten()
}

/// Queue a key or mouse event for the application, where
/// `-nextEventMatchingMask:` returns it and `-run` sends it, as AppKit does:
/// SDL 2.0.4 reads the keyboard, and ClassiCube the mouse, only from the events
/// that method returns. See the FIXME (ACCURACY) on `application::next_event`.
fn queue_input(window: Id, event: Id) {
    // Before the queue, which is where AppKit runs a local monitor.
    if !crate::monitor::allows(event) {
        if tracing() {
            eprintln!("rosemary: appkit: a local event monitor swallowed the event");
        }
        return;
    }
    if crate::application::shared().is_null() {
        send_to_window(window, event);
        return;
    }
    crate::application::enqueue_input(event);
}

/// An event is leaving the application's queue for the guest, which will send
/// it. A key down starts a new keystroke for the responder it will reach: the
/// host text that follows goes to it only if it interprets this key.
pub(crate) fn handing_out(event: Id) {
    let Some(fields) = nsevent::fields_of(event) else {
        return;
    };
    if fields.kind == kind::KEY_DOWN && !fields.window.is_null() {
        crate::text::begin_key_interpretation(responder_of(fields.window));
    }
    if matches!(
        fields.kind,
        kind::MOUSE_MOVED
            | kind::LEFT_MOUSE_DRAGGED
            | kind::RIGHT_MOUSE_DRAGGED
            | kind::OTHER_MOUSE_DRAGGED
    ) {
        crate::screen::motion_taken();
    }
}

/// The responder method an event type is delivered through.
fn responder_selector(kind: u64) -> Option<&'static str> {
    Some(match kind {
        kind::LEFT_MOUSE_DOWN => "mouseDown:",
        kind::LEFT_MOUSE_UP => "mouseUp:",
        kind::RIGHT_MOUSE_DOWN => "rightMouseDown:",
        kind::RIGHT_MOUSE_UP => "rightMouseUp:",
        kind::OTHER_MOUSE_DOWN => "otherMouseDown:",
        kind::OTHER_MOUSE_UP => "otherMouseUp:",
        kind::MOUSE_MOVED => "mouseMoved:",
        kind::LEFT_MOUSE_DRAGGED => "mouseDragged:",
        kind::RIGHT_MOUSE_DRAGGED => "rightMouseDragged:",
        kind::OTHER_MOUSE_DRAGGED => "otherMouseDragged:",
        kind::MOUSE_ENTERED => "mouseEntered:",
        kind::MOUSE_EXITED => "mouseExited:",
        kind::CURSOR_UPDATE => "cursorUpdate:",
        kind::SCROLL_WHEEL => "scrollWheel:",
        kind::MAGNIFY => "magnifyWithEvent:",
        kind::KEY_DOWN => "keyDown:",
        kind::KEY_UP => "keyUp:",
        kind::FLAGS_CHANGED => "flagsChanged:",
        _ => return None,
    })
}

/// Whether an event is about a place rather than about the keyboard.
fn positional(kind: u64) -> bool {
    !matches!(kind, kind::KEY_DOWN | kind::KEY_UP | kind::FLAGS_CHANGED)
}

/// Walk the responder chain from `start` for something that implements `sel`.
///
/// The chain is the superview chain and then the window, which is AppKit's for
/// a view in a window. Bounded, because a subview list a guest built with a
/// cycle in it would otherwise hang inside event delivery.
fn chain(start: Id, sel: objc::sel::Sel) -> Option<(Id, &'static objc::class::Method)> {
    let mut responder = start;
    let mut fallback = None;
    for _ in 0..64 {
        if responder.is_null() {
            return fallback;
        }
        // SAFETY: null or a live object this runtime allocated.
        if let Some(method) =
            unsafe { objc::object::class_of(responder) }.and_then(|c| c.method(sel))
        {
            let ours = crate::text::is_default_key_handling(method.implementation() as *const ());
            match ours {
                false => return Some((responder, method)),
                true => fallback = fallback.or(Some((responder, method))),
            }
        }
        let next = unsafe { crate::view::superview_of(responder) };
        responder = match next.is_null() {
            true => unsafe { crate::view::window_of(responder) },
            false => next,
        };
    }
    fallback
}

/// Where the pointer was last seen, in SDL's window coordinates.
///
/// A wheel event carries no position and a click carries one only where SDL
/// filled it in, so the last motion is what says which view the event is about.
static POINTER: std::sync::Mutex<(f32, f32)> = std::sync::Mutex::new((0.0, 0.0));

/// Record a programmatic cursor warp in window coordinates.
///
/// SDL does not deliver a motion event for an in-window warp while relative
/// mode is active. Without this explicit update, the cursor moves to an app's
/// lock point but every `NSEvent` and `+[NSEvent mouseLocation]` continues to
/// report the position from before the lock.
pub(crate) fn warp_pointer(x: f32, y: f32) {
    *POINTER.lock().unwrap_or_else(|e| e.into_inner()) = (x, y);
}

/// Where a physical warp is expected to be echoed back as a motion event.
///
/// CoreGraphics posts no event for a warp, but SDL does (Cocoa sends one
/// synchronously, X11 reports the server's MotionNotify), with a delta of
/// `target - previous`. A game that recentres the cursor after every
/// `-mouseMoved:` would read that delta as the player undoing their own motion.
static WARP_ECHO: std::sync::Mutex<Option<(f32, f32)>> = std::sync::Mutex::new(None);

/// Swallow the next motion event that lands on `to`, in window coordinates.
/// Nothing is armed when `from` is already there: SDL drops a warp that moves
/// nothing, and a stale echo would eat the next real motion to reach `to`.
pub(crate) fn expect_warp_echo(from: (f32, f32), to: (f32, f32)) {
    let echo = (!lands_on(from, to)).then_some(to);
    *WARP_ECHO.lock().unwrap_or_else(|e| e.into_inner()) = echo;
}

fn take_warp_echo(x: f32, y: f32) -> bool {
    let mut echo = WARP_ECHO.lock().unwrap_or_else(|e| e.into_inner());
    let hit = echo.is_some_and(|target| lands_on(target, (x, y)));
    if hit {
        *echo = None;
    }
    hit
}

/// How far guest warps have moved the cursor since the last motion event.
///
/// A warp posts no event, but the window server folds its jump into the next
/// one: `-deltaX` and `-deltaY` of the first motion after a warp are the mouse's
/// movement plus `target - previous`. Programs written against that take it
/// back out - GLFW keeps a warp delta to subtract, and Roblox subtracts the
/// distance to the lock point from the first event after it centres the cursor
/// for shift lock. Handed a delta without the jump, the subtraction turns the
/// camera by however far the cursor was from the centre.
static WARP_DELTA: std::sync::Mutex<(f64, f64)> = std::sync::Mutex::new((0.0, 0.0));

/// Record a guest warp's displacement for the next motion event to carry.
pub(crate) fn note_warp_delta(dx: f64, dy: f64) {
    let mut delta = WARP_DELTA.lock().unwrap_or_else(|e| e.into_inner());
    delta.0 += dx;
    delta.1 += dy;
}

fn take_warp_delta() -> (f64, f64) {
    std::mem::take(&mut *WARP_DELTA.lock().unwrap_or_else(|e| e.into_inner()))
}

/// Within half a pixel: SDL converts between desktop and window coordinates.
fn lands_on(target: (f32, f32), point: (f32, f32)) -> bool {
    (target.0 - point.0).abs() < 0.5 && (target.1 - point.1).abs() < 0.5
}

/// The last cursor position an event or programmatic warp established.
pub(crate) fn pointer_position() -> (f32, f32) {
    *POINTER.lock().unwrap_or_else(|e| e.into_inner())
}

/// Record where an event says the pointer is, and answer where a guest is to be
/// told it is.
///
/// The two differ only while the pointer is disassociated, and then they differ
/// for every event and not only for motion: CoreGraphics leaves the cursor
/// exactly where it was, so a click and a wheel turn arrive at that point too.
/// SDL keeps tracking a position inside the window through relative mode, and a
/// click that took SDL's answer would move the frozen point to somewhere the
/// cursor never was - which is a hit test, and so a first responder, against the
/// wrong view.
fn track_pointer(window: u32, x: f32, y: f32) -> (f32, f32) {
    POINTER_WINDOW.store(window, std::sync::atomic::Ordering::Relaxed);
    let mut pointer = POINTER.lock().unwrap_or_else(|e| e.into_inner());
    if crate::screen::mouse_is_associated() && !crate::screen::recentring() {
        *pointer = (x, y);
    }
    *pointer
}

/// Bring [`POINTER`] up to where the cursor is now, as a guest is about to
/// break the link between the two.
///
/// What freezes is the cursor, not the last event handed on: motion SDL has
/// already taken in but this loop has not dispatched has moved the cursor, and
/// `+[NSEvent mouseLocation]` has been saying so. A guest that reads the
/// position, disassociates and then warps measures its warp from that answer,
/// so the frozen point has to be the same one.
pub(crate) fn settle_pointer() {
    // A scripted pointer is where its script put it, not where SDL's is.
    if crate::script::pointer().is_some() {
        return;
    }
    let Some((x, y, _)) = window::desktop_mouse_state() else {
        return;
    };
    let origin = pointer_window()
        .and_then(window::global_position)
        .unwrap_or((0, 0));
    *POINTER.lock().unwrap_or_else(|e| e.into_inner()) = (x - origin.0 as f32, y - origin.1 as f32);
}

/// Where the guest is to be told the pointer is on the desktop, for the calls
/// that ask the window system rather than reading an event.
pub(crate) fn frozen_pointer() -> Option<(f32, f32)> {
    if crate::screen::mouse_is_associated() && !crate::screen::recentring() {
        return None;
    }
    let (x, y) = *POINTER.lock().unwrap_or_else(|e| e.into_inner());
    let origin = pointer_window()
        .and_then(window::global_position)
        .unwrap_or((0, 0));
    Some((x + origin.0 as f32, y + origin.1 as f32))
}

/// The SDL id of the window the last pointer event came from; `0` before any.
static POINTER_WINDOW: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// The window [`POINTER`] is relative to: the one the pointer was last seen
/// in, not the first one made. A game with a splash window still open would
/// otherwise translate every desktop point against the splash.
pub(crate) fn pointer_window() -> Option<sdl3::Window> {
    let windows = window::sdl_windows();
    let id = POINTER_WINDOW.load(std::sync::atomic::Ordering::Relaxed);
    windows
        .iter()
        .copied()
        .find(|w| id != 0 && sdl3::video::window_id(*w) == id)
        .or_else(|| windows.first().copied())
}

/// Whether `-mouseMoved:` should be delivered at all.
fn wants_mouse_moved(window: Id) -> bool {
    // SAFETY: null or the content view, which this crate made.
    window::accepts_mouse_moved_events(window)
        || unsafe { crate::view::any_tracking_area(window::content_view_of(window)) }
}

/// The object an input event goes to: the window's first responder, or its
/// content view when nothing has been made one.
///
/// `-firstResponder` answers with the window itself at the end of its own
/// chain, and a window is not what draws - so that answer means "the view".
fn responder_of(window: Id) -> Id {
    let sel = objc::sel::get("firstResponder");
    // SAFETY: `-firstResponder` is `id (id, SEL)` on a window this crate made.
    let responder = unsafe { objc::msg_send!(window, sel; Id) };
    match responder == window || responder.is_null() {
        true => window::content_view_of(window),
        false => responder,
    }
}

/// The `NSWindow` an SDL window id names.
///
/// SDL identifies a window by a small integer in an event and by a pointer
/// everywhere else, and `crates/sdl3` does not expose the mapping - so this
/// walks the windows this crate made and asks each one. There are never more
/// than a handful.
pub(crate) fn object_for(id: u32) -> Id {
    for object in window::all() {
        // SAFETY: a window this crate made.
        let sdl = unsafe { window::sdl_window(object) };
        if !sdl.is_null() && sdl3::video::window_id(sdl) == id {
            return object;
        }
    }
    std::ptr::null_mut()
}

/// Post a window notification, to the centre and to the window's delegate.
///
/// Both, for the reason `-finishLaunching` sends the application's delegate
/// method directly as well: AppKit registers a window's delegate for the
/// notifications it declares the moment it is set, so a program that only
/// implements `-windowDidResize:` never registers as an observer of anything.
/// Set to print every window notification, and whether anything took it.
///
/// A window event that reaches nobody is invisible from both ends - the program
/// simply does not react - and a release build inlines every function on this
/// path, so a breakpoint cannot answer it either. This is the answer: the name,
/// the window, its delegate, and whether that delegate implements the method.
pub const TRACE_ENV: &str = "ROSEMARY_TRACE_EVENT";

pub(crate) fn tracing() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(TRACE_ENV).is_some())
}

fn post(id: u32, name: &str) {
    let object = object_for(id);
    if object.is_null() {
        if tracing() {
            eprintln!("rosemary: appkit: {name}: SDL window {id} is no window this crate made");
        }
        return;
    }
    post_for(object, name);
}

/// The window last announced as key, which is not always
/// [`window::key_window`]: that one follows every ordering, and this one only
/// changes with a pair of notifications, so no window becomes key twice
/// without resigning in between.
static ANNOUNCED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The main window: the last key window that could become main. A panel
/// taking key leaves it where it was.
static MAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// The main window when the program last lost the host's focus, given main
/// back on its return when the window taking key cannot be main. Focus can
/// leave one window of the program a pump before it reaches another.
static RESIGNED_MAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// Monotonic counts of the key and main announcements. Bumped whenever
/// `ANNOUNCED` or `MAIN` changes, so a guest callback that reentrantly
/// re-announces a window is not overwritten by the stale outer decision.
static KEY_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static MAIN_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Windows committed to `ANNOUNCED` / `MAIN` whose `DID_BECOME_*` notification
/// has not yet been posted; suppresses an unmatched `DID_RESIGN_*` if a nested
/// transition preempts them before they become key/main.
static PENDING_KEY: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PENDING_KEY_FOCUS_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static PENDING_MAIN: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PENDING_MAIN_FOCUS_EPOCH: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(0);
/// Monotonic counter incremented on every host focus gain or loss so
/// eligibility callbacks cannot commit after an intervening focus change even
/// when `ANNOUNCED` and `MAIN` were both initially nil.
static FOCUS_EPOCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
/// Direct `-makeMainWindow` request deferred while the target window still
/// owns `PENDING_KEY`, together with focus, main, and key epochs at request time.
static DEFERRED_MAIN: std::sync::Mutex<Option<(usize, u64, u64, u64)>> =
    std::sync::Mutex::new(None);

fn record_deferred_main(object: Id, focus_epoch: u64, main_epoch: u64, key_epoch: u64) {
    *DEFERRED_MAIN.lock().unwrap_or_else(|e| e.into_inner()) =
        Some((object as usize, focus_epoch, main_epoch, key_epoch));
}

fn take_deferred_main(object: Id) -> Option<(u64, u64, u64)> {
    let mut slot = DEFERRED_MAIN.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some_and(|(id, _, _, _)| id == object as usize) {
        slot.take().map(|(_, fe, me, ke)| (fe, me, ke))
    } else {
        None
    }
}

fn clear_deferred_main(object: Id) {
    let mut slot = DEFERRED_MAIN.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some_and(|(id, _, _, _)| id == object as usize) {
        *slot = None;
    }
}

pub(crate) fn key_epoch() -> u64 {
    KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn main_epoch() -> u64 {
    MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn focus_epoch() -> u64 {
    FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
}

pub(crate) fn main_window() -> Id {
    MAIN.load(std::sync::atomic::Ordering::Acquire) as Id
}

pub(crate) fn answers(object: Id, selector: &str) -> bool {
    // SAFETY: a window this crate made; both selectors are `BOOL (id, SEL)`,
    // sent so a subclass's override decides.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, objc::sel::Sel) -> u8 =
            std::mem::transmute(objc::msg::entry());
        f(object, objc::sel::get(selector)) != 0
    })
}

/// One reference to a live object held across guest callbacks, which may drop
/// their own. Built with `retain_if_alive`: a dying object is refused rather
/// than resurrected by an unconditional retain.
struct HeldAlive(Id);

impl HeldAlive {
    fn new(object: Id) -> Option<Self> {
        if object.is_null() {
            return None;
        }
        // SAFETY: `object` is a live or deallocating object from this crate.
        unsafe { objc::arc::retain_if_alive(object) }.map(Self)
    }
}

impl Drop for HeldAlive {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

struct KeyAnnouncement {
    committed_key_epoch: Option<u64>,
    wants_main: bool,
    became_main: bool,
}

/// A window that just regained the host's focus becomes key, then main.
///
/// `RESIGNED_MAIN` is retained upfront without consuming the slot until a
/// current transition succeeds, so a nested focus transfer interrupted during
/// eligibility still finds the saved main window.
fn refocused(object: Id, key: Id, focus_epoch: u64) {
    let resigned = RESIGNED_MAIN.load(std::sync::atomic::Ordering::Acquire) as Id;
    // Hold every candidate before any guest callback can release its last
    // external reference.
    let held_resigned = HeldAlive::new(resigned);
    let held_object = HeldAlive::new(object);
    let held_key = HeldAlive::new(key);
    let object_was_shown = held_object.is_some() && window::is_shown(object);
    let resigned_was_shown = held_resigned.is_some() && window::is_shown(resigned);
    let key_epoch_before = KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let main_epoch_before = MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let announcement = if held_key.is_some() {
        announce_key_inner(
            key,
            key_epoch_before,
            main_epoch_before,
            Some(focus_epoch),
            false,
        )
    } else {
        None
    };
    let Some(announcement) = announcement else {
        // If a remembered key popup refused refocus, clear `window::KEY` so
        // keyboard and text input do not continue routing to it.
        if FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == focus_epoch
            && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_epoch_before
            && ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) == 0
        {
            window::clear_key_if(key);
        }
        return;
    };
    let expected_key_epoch = announcement.committed_key_epoch.unwrap_or(key_epoch_before);
    let focus_still_current = || {
        FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == focus_epoch
            && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == expected_key_epoch
            && ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) == key as usize
    };
    if !focus_still_current() {
        return;
    }
    if announcement.wants_main {
        if announcement.became_main && main_window() == key {
            forget(&RESIGNED_MAIN, resigned);
        }
        return;
    }
    // A key window that cannot be main leaves main to the window it was
    // focused through, else to the one main when the program last lost focus -
    // unless a reentrant callback above already changed key/focus, chose a
    // main window, cleared `RESIGNED_MAIN`, or hid the fallback candidate.
    let focus_guard = Some((focus_epoch, key, expected_key_epoch));
    if MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == main_epoch_before {
        let mut promoted = false;
        if held_object.is_some() && (!object_was_shown || window::is_shown(object)) {
            promoted = announce_main_checked(object, focus_guard, None);
        }
        if !promoted
            && main_window().is_null()
            && focus_still_current()
            && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == main_epoch_before
            && held_resigned.is_some()
            && RESIGNED_MAIN.load(std::sync::atomic::Ordering::Acquire) == resigned as usize
            && (!resigned_was_shown || window::is_shown(resigned))
        {
            promoted = announce_main_checked(resigned, focus_guard, Some(resigned));
        }
        if promoted && focus_still_current() && !main_window().is_null() {
            forget(&RESIGNED_MAIN, resigned);
        }
    }
}

/// `object` becomes the key window, and the main one when it can: the
/// windows before it resign first, as AppKit orders them. Toolkits activate on
/// these - Gecko only fires DOM focus events in a window it was told is key.
#[cfg(test)]
pub(crate) fn announce_key(object: Id) {
    let key_epoch = KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let main_epoch = MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let focus_epoch = FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let _ = announce_key_inner(object, key_epoch, main_epoch, Some(focus_epoch), false);
}

/// As [`announce_key`], when the caller already verified `-canBecomeKeyWindow`
/// under `(key_epoch, main_epoch, focus_epoch)` so that overridable method is
/// not run twice.
pub(crate) fn announce_key_verified(object: Id, key_epoch: u64, main_epoch: u64, focus_epoch: u64) {
    let _ = announce_key_inner(object, key_epoch, main_epoch, Some(focus_epoch), true);
}

fn announce_key_inner(
    object: Id,
    key_epoch: u64,
    main_epoch: u64,
    focus_epoch: Option<u64>,
    already_checked: bool,
) -> Option<KeyAnnouncement> {
    // Hold `object` before any guest callback: an override may drop the last
    // other reference to it, and a dying object must be refused.
    let _object = HeldAlive::new(object)?;
    // Complete all eligibility callbacks (`-canBecomeKeyWindow` and
    // `-canBecomeMainWindow`) before committing `ANNOUNCED` or `MAIN`, so a
    // reentrant key/main switch inside an override sees the real prior window
    // and never loses its resignation notification.
    let focus_stale = || {
        focus_epoch.is_some_and(|expected| {
            FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) != expected
        })
    };
    let was_shown = window::is_shown(object);
    if !already_checked {
        if !answers(object, "canBecomeKeyWindow") {
            return None;
        }
        if (was_shown && !window::is_shown(object))
            || focus_stale()
            || KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) != key_epoch
        {
            return None;
        }
    }
    let was_shown_for_main = window::is_shown(object);
    let wants_main = answers(object, "canBecomeMainWindow");
    if (was_shown && !window::is_shown(object))
        || window::is_tooltip(object)
        || focus_stale()
        || KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) != key_epoch
    {
        return None;
    }

    // Publish both `window::KEY` and `ANNOUNCED` together only after all
    // eligibility callbacks finish, so they cannot diverge on reentry.
    let current_focus_epoch =
        focus_epoch.unwrap_or_else(|| FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire));
    window::commit_key(object);
    let key = ANNOUNCED.swap(object as usize, std::sync::atomic::Ordering::AcqRel) as Id;
    let prev_key_was_pending = key != object && !key.is_null() && forget(&PENDING_KEY, key);
    if prev_key_was_pending {
        clear_deferred_main(key);
    }
    // If `object` already owns `PENDING_KEY` from an older host focus epoch
    // (for example A's resign-key callback processed a newer host focus gain
    // for pending B), transfer ownership to this newer focus transition so the
    // stale outer call backs off instead of canceling B.
    let take_over_pending = key == object
        && PENDING_KEY.load(std::sync::atomic::Ordering::Acquire) == object as usize
        && PENDING_KEY_FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
            != current_focus_epoch;
    let committed_key_epoch = if key != object || take_over_pending {
        PENDING_KEY.store(object as usize, std::sync::atomic::Ordering::Release);
        PENDING_KEY_FOCUS_EPOCH.store(current_focus_epoch, std::sync::atomic::Ordering::Release);
        Some(KEY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1)
    } else {
        None
    };
    let _key = HeldAlive::new(key);

    if let Some(key_commit) = committed_key_epoch
        && !take_over_pending
        && !prev_key_was_pending
        && _key.is_some()
        && !key.is_null()
        && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_commit
    {
        post_for(key, window::DID_RESIGN_KEY);
    }

    // If a host focus transition occurred during key resignation (for example
    // final focus loss for a key-only prior window), cancel this pending key
    // transition cleanly before promoting main or posting become notifications.
    if focus_stale() {
        if let Some(key_commit) = committed_key_epoch
            && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_commit
            && forget(&PENDING_KEY, object)
        {
            clear_deferred_main(object);
            if forget(&ANNOUNCED, object) {
                KEY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
            }
        }
        return None;
    }

    // If an outer transition already holds `PENDING_KEY` for `object`, let
    // that owning transition handle main promotion so `DID_BECOME_MAIN` never
    // precedes `DID_BECOME_KEY`.
    let pending_owned_by_outer = committed_key_epoch.is_none()
        && PENDING_KEY.load(std::sync::atomic::Ordering::Acquire) == object as usize;

    // Defer swapping `MAIN` until after `DID_RESIGN_KEY` returns so a
    // reentrant `-makeMainWindow` inside key resignation still resigns the
    // real previous main window cleanly.
    let (main, prev_main_was_pending, take_over_pending_main, committed_main_epoch) = if wants_main
        && !pending_owned_by_outer
        && !focus_stale()
        && !(was_shown_for_main && !window::is_shown(object))
        && (MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == main_epoch
            || (MAIN.load(std::sync::atomic::Ordering::Acquire) == 0
                && PENDING_MAIN.load(std::sync::atomic::Ordering::Acquire) == 0))
        && committed_key_epoch.is_none_or(|key_commit| {
            KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_commit
        }) {
        let previous = MAIN.swap(object as usize, std::sync::atomic::Ordering::AcqRel) as Id;
        let prev_pending =
            previous != object && !previous.is_null() && forget(&PENDING_MAIN, previous);
        let take_over_main = previous == object
            && PENDING_MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize
            && PENDING_MAIN_FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
                != current_focus_epoch;
        let committed = if previous != object || take_over_main {
            PENDING_MAIN.store(object as usize, std::sync::atomic::Ordering::Release);
            PENDING_MAIN_FOCUS_EPOCH
                .store(current_focus_epoch, std::sync::atomic::Ordering::Release);
            Some(MAIN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1)
        } else {
            None
        };
        (previous, prev_pending, take_over_main, committed)
    } else {
        (object, false, false, None)
    };
    let _main = HeldAlive::new(main);

    if let Some(main_commit) = committed_main_epoch
        && !take_over_pending_main
        && !prev_main_was_pending
        && _main.is_some()
        && !main.is_null()
        && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == main_commit
    {
        post_for(main, window::DID_RESIGN_MAIN);
    }
    // A guest callback above may have announced another window or lost host
    // focus; only the transition that still owns the committed epoch becomes key/main.
    let mut delivered_key = false;
    if let Some(key_commit) = committed_key_epoch
        && !focus_stale()
        && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_commit
        && ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) == object as usize
    {
        forget(&PENDING_KEY, object);
        post_for(object, window::DID_BECOME_KEY);
        delivered_key = true;
    } else if let Some(key_commit) = committed_key_epoch
        && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_commit
        && forget(&PENDING_KEY, object)
    {
        clear_deferred_main(object);
        if focus_stale() && forget(&ANNOUNCED, object) {
            KEY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    let mut became_main = false;
    if let Some(main_commit) = committed_main_epoch
        && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == main_commit
        && MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize
    {
        if !focus_stale() {
            forget(&PENDING_MAIN, object);
            post_for(object, window::DID_BECOME_MAIN);
            became_main = MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize;
        } else if forget(&PENDING_MAIN, object) && forget(&MAIN, object) {
            // Focus changed while resigning the old main; undo the uncommitted
            // pending main slot so `object` is not stranded in `MAIN`/`PENDING_MAIN`.
            MAIN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    } else if wants_main
        && committed_main_epoch.is_none()
        && !pending_owned_by_outer
        && !focus_stale()
        && MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize
    {
        became_main = true;
    }
    // Replay a deferred direct `-makeMainWindow` request recorded while
    // `object` owned `PENDING_KEY` (for example when `A`'s resign callback
    // promoted `C` first and then requested `announce_main(B)`). Check key
    // delivery and ownership before taking the slot so a nested non-owner
    // cannot consume it prematurely.
    if delivered_key
        && !became_main
        && let Some(key_commit) = committed_key_epoch
        && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == key_commit
        && ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) == object as usize
        && let Some((deferred_focus, deferred_main, deferred_key)) = take_deferred_main(object)
        && deferred_key == key_commit
        && FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == deferred_focus
        && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == deferred_main
    {
        became_main =
            announce_main_checked(object, Some((deferred_focus, object, key_commit)), None);
    } else if committed_key_epoch.is_some() {
        // Consume any deferred request tied to this completed key transition so
        // a later transition to `object` cannot replay an obsolete request.
        clear_deferred_main(object);
    }
    Some(KeyAnnouncement {
        committed_key_epoch,
        wants_main,
        became_main,
    })
}

/// `-makeMainWindow`: `object` becomes main without becoming key.
pub(crate) fn announce_main(object: Id) {
    let _ = announce_main_checked(object, None, None);
}

fn announce_main_checked(
    object: Id,
    focus_guard: Option<(u64, Id, u64)>,
    require_resigned_slot: Option<Id>,
) -> bool {
    // Hold `object` before the guest's `-canBecomeMainWindow`.
    let Some(_object) = HeldAlive::new(object) else {
        return false;
    };
    let focus_epoch_before = focus_guard.map_or_else(
        || FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire),
        |(fe, _, _)| fe,
    );
    let main_epoch = MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    // If an outer `announce_key_inner` owns `PENDING_KEY` for `object`, record
    // this direct request with its epochs so `announce_key_inner` replays it
    // immediately after `DID_BECOME_KEY` if still current.
    if PENDING_KEY.load(std::sync::atomic::Ordering::Acquire) == object as usize {
        let current_key_epoch = KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire);
        record_deferred_main(object, focus_epoch_before, main_epoch, current_key_epoch);
        return false;
    }
    // Remember the epoch and shown state before the guest decides: a reentrant
    // callback that orders this window out, loses host focus, or announces
    // another main must not be overwritten by this stale decision.
    let was_shown = window::is_shown(object);
    if !answers(object, "canBecomeMainWindow") {
        return false;
    }
    if (was_shown && !window::is_shown(object))
        || PENDING_KEY.load(std::sync::atomic::Ordering::Acquire) == object as usize
        || FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) != focus_epoch_before
        || MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) != main_epoch
    {
        return false;
    }
    if let Some(expected_resigned) = require_resigned_slot
        && RESIGNED_MAIN.load(std::sync::atomic::Ordering::Acquire) != expected_resigned as usize
    {
        return false;
    }
    if let Some((f_epoch, expected_key, k_epoch)) = focus_guard
        && (FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) != f_epoch
            || KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) != k_epoch
            || ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) != expected_key as usize)
    {
        return false;
    }
    let main = MAIN.swap(object as usize, std::sync::atomic::Ordering::AcqRel) as Id;
    let take_over_main = main == object
        && PENDING_MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize
        && PENDING_MAIN_FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire)
            != focus_epoch_before;
    if main == object && !take_over_main {
        return true;
    }
    let prev_main_was_pending = main != object && !main.is_null() && forget(&PENDING_MAIN, main);
    PENDING_MAIN.store(object as usize, std::sync::atomic::Ordering::Release);
    PENDING_MAIN_FOCUS_EPOCH.store(focus_epoch_before, std::sync::atomic::Ordering::Release);
    let committed_main_epoch = MAIN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel) + 1;
    // Hold the previous main immediately after taking it.
    let _main = HeldAlive::new(main);
    if !take_over_main
        && !prev_main_was_pending
        && _main.is_some()
        && !main.is_null()
        && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == committed_main_epoch
    {
        post_for(main, window::DID_RESIGN_MAIN);
    }
    if MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire) == committed_main_epoch
        && MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize
    {
        if FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == focus_epoch_before {
            forget(&PENDING_MAIN, object);
            post_for(object, window::DID_BECOME_MAIN);
            return MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize;
        }
        if forget(&PENDING_MAIN, object) && forget(&MAIN, object) {
            MAIN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        }
    }
    false
}

/// Clear `slot` if it holds `object`, answering whether it did.
pub(crate) fn forget(slot: &std::sync::atomic::AtomicUsize, object: Id) -> bool {
    slot.compare_exchange(
        object as usize,
        0,
        std::sync::atomic::Ordering::AcqRel,
        std::sync::atomic::Ordering::Acquire,
    )
    .is_ok()
}

/// `object` stops being key and main, whichever it was: focus left it, or it
/// left the screen.
pub(crate) fn announce_resign(object: Id) {
    let Some(_held) = HeldAlive::new(object) else {
        forget_announced(object);
        return;
    };
    let key_epoch_before = KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let main_epoch_before = MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let focus_epoch_before = FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire);
    let key_resigned = resign_key(object);
    let expected_key_epoch = key_epoch_before + u64::from(key_resigned);
    // Resign main if no intervening main change occurred AND either `object`
    // is hidden (cannot remain main even if a key-only panel took key) or
    // focus/key stayed at the expected post-resignation state.
    let main_resigned = if MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire)
        == main_epoch_before
        && MAIN.load(std::sync::atomic::Ordering::Acquire) == object as usize
        && (!window::is_shown(object)
            || (FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == focus_epoch_before
                && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == expected_key_epoch
                && ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) != object as usize))
    {
        resign_main(object)
    } else {
        false
    };
    if !window::is_shown(object)
        || (FOCUS_EPOCH.load(std::sync::atomic::Ordering::Acquire) == focus_epoch_before
            && KEY_EPOCH.load(std::sync::atomic::Ordering::Acquire) == expected_key_epoch
            && MAIN_EPOCH.load(std::sync::atomic::Ordering::Acquire)
                <= main_epoch_before + u64::from(main_resigned))
    {
        forget(&RESIGNED_MAIN, object);
    }
}

fn resign_key(object: Id) -> bool {
    if !object.is_null() && forget(&ANNOUNCED, object) {
        let was_pending = forget(&PENDING_KEY, object);
        if was_pending {
            clear_deferred_main(object);
        }
        KEY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if !was_pending {
            post_for(object, window::DID_RESIGN_KEY);
        }
        return true;
    }
    false
}

fn resign_main(object: Id) -> bool {
    if !object.is_null() && forget(&MAIN, object) {
        let was_pending = forget(&PENDING_MAIN, object);
        MAIN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        if !was_pending {
            post_for(object, window::DID_RESIGN_MAIN);
        }
        return true;
    }
    false
}

pub(crate) fn announced_key() -> Id {
    ANNOUNCED.load(std::sync::atomic::Ordering::Acquire) as Id
}

/// A window being freed is no longer the announced one; nothing is posted
/// about an object that is going.
pub(crate) fn forget_announced(object: Id) {
    if forget(&ANNOUNCED, object) {
        forget(&PENDING_KEY, object);
        KEY_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    if forget(&MAIN, object) {
        forget(&PENDING_MAIN, object);
        MAIN_EPOCH.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    }
    forget(&RESIGNED_MAIN, object);
    clear_deferred_main(object);
}

/// Send the window notification `name` about `object` to its delegate and to
/// observers.
pub(crate) fn post_for(object: Id, name: &str) {
    let _held = objc::arc::Held::new(object);
    let delegate = window::delegate_of(object);
    if tracing() {
        eprintln!("rosemary: appkit: {name}: window {object:p}, delegate {delegate:p}");
    }
    if !delegate.is_null() {
        let selector = delegate_selector(name);
        let sel = objc::sel::get(selector);
        // SAFETY: null or a live object this runtime allocated.
        let method = unsafe { objc::object::class_of(delegate) }.and_then(|c| c.method(sel));
        if tracing() {
            eprintln!(
                "rosemary: appkit:   -{selector} is {}",
                match method.is_some() {
                    true => "implemented by the delegate",
                    false => "NOT implemented by the delegate",
                }
            );
        }
        if let Some(method) = method {
            let info = std::ptr::null_mut();
            // SAFETY: a window delegate method is
            // `void (id, SEL, NSNotification *)`.
            foundation::notification::sending(name, object, info, |notification| unsafe {
                let f: unsafe extern "C" fn(Id, objc::sel::Sel, Id) =
                    std::mem::transmute(method.implementation());
                f(delegate, sel, notification);
            });
        }
    }
    foundation::notification::post(name, object, std::ptr::null_mut());
}

/// The delegate method a notification name goes with.
///
/// The mapping is Apple's and is not derivable: `NSWindowDidResizeNotification`
/// is `-windowDidResize:`, which is the name without `NS` and without
/// `Notification` - but only because every one of them happens to be, and a
/// table is what makes that a decision rather than a coincidence.
fn delegate_selector(name: &str) -> &'static str {
    match name {
        window::DID_RESIZE => "windowDidResize:",
        window::DID_MOVE => "windowDidMove:",
        window::DID_CHANGE_SCREEN => "windowDidChangeScreen:",
        window::DID_CHANGE_SCREEN_PROFILE => "windowDidChangeScreenProfile:",
        window::DID_EXPOSE => "windowDidExpose:",
        window::WILL_CLOSE => "windowWillClose:",
        window::DID_BECOME_KEY => "windowDidBecomeKey:",
        window::DID_RESIGN_KEY => "windowDidResignKey:",
        window::DID_BECOME_MAIN => "windowDidBecomeMain:",
        window::DID_RESIGN_MAIN => "windowDidResignMain:",
        window::DID_MINIATURIZE => "windowDidMiniaturize:",
        window::DID_DEMINIATURIZE => "windowDidDeminiaturize:",
        window::WILL_ENTER_FULL_SCREEN => "windowWillEnterFullScreen:",
        window::WILL_EXIT_FULL_SCREEN => "windowWillExitFullScreen:",
        window::DID_ENTER_FULL_SCREEN => "windowDidEnterFullScreen:",
        window::DID_EXIT_FULL_SCREEN => "windowDidExitFullScreen:",
        window::DID_CHANGE_BACKING_PROPERTIES => "windowDidChangeBackingProperties:",
        window::WILL_START_LIVE_RESIZE => "windowWillStartLiveResize:",
        window::DID_END_LIVE_RESIZE => "windowDidEndLiveResize:",
        crate::sheet::WILL_BEGIN => "windowWillBeginSheet:",
        crate::sheet::DID_END => "windowDidEndSheet:",
        // Published but not yet posted; see `crate::NOTIFICATION_NAMES`.
        "NSWindowWillMiniaturizeNotification" => "windowWillMiniaturize:",
        "NSWindowWillMoveNotification" => "windowWillMove:",
        "NSWindowDidChangeOcclusionStateNotification" => "windowDidChangeOcclusionState:",
        "NSWindowDidUpdateNotification" => "windowDidUpdate:",
        other => objc::fail!("appkit::event: {other} has no delegate method in this table"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Closing a dialog from its own key handler drops the view and the window
    /// the key is still being delivered through.
    #[test]
    fn a_view_and_window_dropped_by_their_key_handler_live_until_the_pool_drains() {
        use objc::sel::Sel;
        use std::sync::atomic::{AtomicUsize, Ordering};
        crate::bootstrap();
        static FREED: AtomicUsize = AtomicUsize::new(0);
        static FREED_IN_HANDLER: AtomicUsize = AtomicUsize::new(usize::MAX);
        unsafe extern "C" fn key_down(view: Id, _sel: Sel, _event: Id) {
            // SAFETY: the view is in the window the test made.
            let window = unsafe { crate::view::window_of(view) };
            // SAFETY: `-setContentView:` is `void (id, SEL, id)`.
            unsafe {
                objc::msg_send!(
                    window,
                    objc::sel::get("setContentView:"),
                    std::ptr::null_mut() => Id; ()
                );
            }
            objc::arc::release(view);
            objc::arc::release(window);
            FREED_IN_HANDLER.store(FREED.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        unsafe extern "C" fn dealloc(object: Id, _sel: Sel) {
            FREED.fetch_add(1, Ordering::SeqCst);
            objc::arc::finalize(object);
        }
        let make = |superclass, name: &std::ffi::CStr| {
            let class =
                objc::class::allocate_pair(objc::class::lookup(superclass), name, 0).unwrap();
            class.add_method(
                objc::sel::get("dealloc"),
                dealloc as objc::class::Imp,
                c"v16@0:8",
            );
            class.add_method(
                objc::sel::get("keyDown:"),
                key_down as objc::class::Imp,
                c"v24@0:8@16",
            );
            objc::class::register_pair(class);
            objc::object::create_instance(class, 0)
        };
        let window = make(c"NSWindow", c"DroppedByKeyWindow");
        let view = make(c"NSView", c"DroppedByKeyView");
        let pool = objc::arc::pool_push();
        // SAFETY: `-setContentView:` and `-makeFirstResponder:` take one object.
        unsafe {
            objc::msg_send!(window, objc::sel::get("setContentView:"), view => Id; ());
            objc::msg_send!(window, objc::sel::get("makeFirstResponder:"), view => Id; u8);
        }
        objc::arc::pool_pop(pool);

        let pool = objc::arc::pool_push();
        let event = nsevent::make(Fields {
            kind: kind::KEY_DOWN,
            window,
            ..Fields::default()
        });
        route(window, event);
        assert_eq!(FREED_IN_HANDLER.load(Ordering::SeqCst), 0);
        assert_eq!(FREED.load(Ordering::SeqCst), 0);
        objc::arc::pool_pop(pool);
        assert_eq!(FREED.load(Ordering::SeqCst), 2);
    }

    #[test]
    fn a_window_dropped_by_its_delegate_lives_until_observers_have_heard() {
        use objc::sel::Sel;
        use std::sync::atomic::{AtomicUsize, Ordering};
        crate::bootstrap();
        static FREED: AtomicUsize = AtomicUsize::new(0);
        static FREED_WHEN_OBSERVED: AtomicUsize = AtomicUsize::new(usize::MAX);
        unsafe extern "C" fn will_close(_delegate: Id, _sel: Sel, notification: Id) {
            // SAFETY: `-object` is `id (id, SEL)`.
            let window = unsafe { objc::msg_send!(notification, objc::sel::get("object"); Id) };
            objc::arc::release(window);
        }
        unsafe extern "C" fn observed(_observer: Id, _sel: Sel, _notification: Id) {
            FREED_WHEN_OBSERVED.store(FREED.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        unsafe extern "C" fn dealloc(object: Id, _sel: Sel) {
            FREED.fetch_add(1, Ordering::SeqCst);
            objc::arc::finalize(object);
        }
        let make = |superclass, name, methods: &[(&str, objc::class::Imp)]| {
            let class =
                objc::class::allocate_pair(objc::class::lookup(superclass), name, 0).unwrap();
            for (selector, imp) in methods {
                class.add_method(objc::sel::get(selector), *imp, c"v24@0:8@16");
            }
            objc::class::register_pair(class);
            objc::object::create_instance(class, 0)
        };
        let window = make(
            c"NSWindow",
            c"DroppedByDelegateWindow",
            &[("dealloc", dealloc as objc::class::Imp)],
        );
        let delegate = make(
            c"NSObject",
            c"DroppingDelegate",
            &[
                ("windowWillClose:", will_close as objc::class::Imp),
                ("observed:", observed as objc::class::Imp),
            ],
        );
        // SAFETY: the declared signatures.
        unsafe {
            objc::msg_send!(window, objc::sel::get("setDelegate:"), delegate => Id; ());
            let center = objc::msg_send!(
                objc::class::lookup(c"NSNotificationCenter").unwrap()
                    as *const objc::class::Class as Id,
                objc::sel::get("defaultCenter"); Id
            );
            let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                delegate,
                objc::sel::get("observed:"),
                std::ptr::null_mut(),
                window,
            );
            objc::msg_send!(window, objc::sel::get("close"); ());
        }
        assert_eq!(FREED_WHEN_OBSERVED.load(Ordering::SeqCst), 0);
        assert_eq!(FREED.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn one_mouse_move_reaches_every_tracking_area_owner_as_the_same_event() {
        use foundation::geometry::{NSRect, NSSize};
        use objc::sel::Sel;
        crate::bootstrap();
        static RECEIVED: std::sync::Mutex<Vec<(usize, usize)>> = std::sync::Mutex::new(Vec::new());
        unsafe extern "C" fn record(receiver: Id, _sel: Sel, event: Id) {
            RECEIVED
                .lock()
                .unwrap()
                .push((receiver as usize, event as usize));
        }
        let class =
            objc::class::allocate_pair(objc::class::lookup(c"NSView"), c"MoveRecorder", 0).unwrap();
        class.add_method(
            objc::sel::get("mouseMoved:"),
            record as objc::class::Imp,
            c"v24@0:8@16",
        );
        objc::class::register_pair(class);
        let rect = NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: 100.0,
                height: 100.0,
            },
        };
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);
        let [outer, inner] = [
            objc::object::create_instance(class, 0),
            objc::object::create_instance(class, 0),
        ];
        // SAFETY: objects this test allocated and the declared signatures.
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            let init_area: unsafe extern "C" fn(Id, Sel, NSRect, usize, Id, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            for view in [outer, inner] {
                crate::view::init_with_frame(view, objc::sel::get("initWithFrame:"), rect);
                let area = objc::object::create_instance(
                    objc::class::lookup(c"NSTrackingArea").unwrap(),
                    0,
                );
                init_area(
                    area,
                    objc::sel::get("initWithRect:options:owner:userInfo:"),
                    NSRect::default(),
                    crate::cursor::tracking::MOUSE_MOVED
                        | crate::cursor::tracking::ACTIVE_ALWAYS
                        | crate::cursor::tracking::IN_VISIBLE_RECT,
                    view,
                    std::ptr::null_mut(),
                );
                send(view, objc::sel::get("addTrackingArea:"), area);
                objc::arc::release(area);
            }
            send(window, objc::sel::get("setContentView:"), outer);
            send(outer, objc::sel::get("addSubview:"), inner);
        }
        let event = nsevent::make(Fields {
            kind: kind::MOUSE_MOVED,
            window,
            ..Fields::default()
        });

        window::TEST_POINTER.set(Some(NSPoint { x: 10.0, y: 10.0 }));
        route(window, event);
        window::TEST_POINTER.set(None);

        assert_eq!(
            *RECEIVED.lock().unwrap(),
            vec![
                (inner as usize, event as usize),
                (outer as usize, event as usize)
            ]
        );
    }

    #[test]
    fn a_press_keeps_its_drags_and_release_wherever_the_pointer_goes() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSView").expect("NSView");
        let pressed = objc::object::create_instance(class, 0);
        let other = objc::object::create_instance(class, 0);
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);

        assert_eq!(
            pressed_view(window, kind::LEFT_MOUSE_DOWN, pressed).view,
            pressed
        );
        assert_eq!(
            pressed_view(window, kind::LEFT_MOUSE_DRAGGED, other).view,
            pressed
        );
        assert_eq!(
            pressed_view(window, kind::LEFT_MOUSE_UP, other).view,
            pressed
        );

        assert_eq!(
            pressed_view(window, kind::LEFT_MOUSE_DRAGGED, other).view,
            other
        );
        assert_eq!(pressed_view(window, kind::LEFT_MOUSE_UP, other).view, other);
    }

    #[test]
    fn a_press_does_not_follow_the_pointer_into_another_window() {
        crate::bootstrap();
        let view_class = objc::class::lookup(c"NSView").expect("NSView");
        let window_class = objc::class::lookup(c"NSWindow").expect("NSWindow");
        let pressed = objc::object::create_instance(view_class, 0);
        let other = objc::object::create_instance(view_class, 0);
        let first = objc::object::create_instance(window_class, 0);
        let second = objc::object::create_instance(window_class, 0);

        pressed_view(first, kind::LEFT_MOUSE_DOWN, pressed);
        assert_eq!(
            pressed_view(second, kind::LEFT_MOUSE_DRAGGED, other).view,
            other
        );
        assert_eq!(
            pressed_view(first, kind::LEFT_MOUSE_DRAGGED, other).view,
            pressed
        );
        assert_eq!(pressed_view(second, kind::LEFT_MOUSE_UP, other).view, other);
        assert_eq!(
            pressed_view(first, kind::LEFT_MOUSE_DRAGGED, other).view,
            other
        );
    }

    #[test]
    fn each_button_keeps_its_own_pressed_view() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSView").expect("NSView");
        let left = objc::object::create_instance(class, 0);
        let right = objc::object::create_instance(class, 0);
        let other = objc::object::create_instance(class, 0);
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);

        pressed_view(window, kind::LEFT_MOUSE_DOWN, left);
        pressed_view(window, kind::RIGHT_MOUSE_DOWN, right);
        assert_eq!(
            pressed_view(window, kind::OTHER_MOUSE_DRAGGED, other).view,
            other
        );
        assert_eq!(
            pressed_view(window, kind::RIGHT_MOUSE_DRAGGED, other).view,
            right
        );
        assert_eq!(
            pressed_view(window, kind::LEFT_MOUSE_DRAGGED, other).view,
            left
        );
        assert_eq!(
            pressed_view(window, kind::RIGHT_MOUSE_UP, other).view,
            right
        );
        assert_eq!(pressed_view(window, kind::LEFT_MOUSE_UP, other).view, left);
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn route_sends_a_press_and_its_release_to_the_pressed_view() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        use foundation::geometry::{NSRect, NSSize};
        use objc::sel::Sel;
        static SEEN: std::sync::Mutex<Vec<(usize, u64)>> = std::sync::Mutex::new(Vec::new());

        unsafe extern "C" fn record(receiver: Id, _sel: Sel, event: Id) {
            SEEN.lock()
                .unwrap()
                .push((receiver as usize, nsevent::kind_of(event)));
        }

        crate::bootstrap();
        let size = NSSize {
            width: 200.0,
            height: 100.0,
        };
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);
        // SAFETY: a fresh window, backed by SDL's dummy video driver.
        assert!(unsafe {
            window::init_with_content_rect_for_tests(
                window,
                NSRect {
                    origin: NSPoint::default(),
                    size,
                },
            )
        });
        let class = objc::class::allocate_pair(objc::class::lookup(c"NSView"), c"PressRecorder", 0)
            .unwrap();
        for selector in ["mouseDown:", "mouseDragged:", "mouseUp:"] {
            class.add_method(
                objc::sel::get(selector),
                record as objc::class::Imp,
                c"v24@0:8@16",
            );
        }
        objc::class::register_pair(class);
        let half = NSSize {
            width: size.width / 2.0,
            ..size
        };
        let left = objc::object::create_instance(class, 0);
        let right = objc::object::create_instance(class, 0);
        // SAFETY: views this test allocated and NSView's declared signatures.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            for (view, x) in [(left, 0.0), (right, half.width)] {
                let frame = NSRect {
                    origin: NSPoint { x, y: 0.0 },
                    size: half,
                };
                crate::view::init_with_frame(view, objc::sel::get("initWithFrame:"), frame);
                add(
                    window::content_view_of(window),
                    objc::sel::get("addSubview:"),
                    view,
                );
            }
        }
        let over_left = NSPoint { x: 50.0, y: 50.0 };
        let over_right = NSPoint { x: 150.0, y: 50.0 };
        for (kind, location) in [
            (kind::LEFT_MOUSE_DOWN, over_left),
            (kind::LEFT_MOUSE_DRAGGED, over_right),
            (kind::LEFT_MOUSE_UP, over_right),
            (kind::LEFT_MOUSE_DOWN, over_right),
        ] {
            let event = nsevent::make(Fields {
                kind,
                location,
                window,
                ..Default::default()
            });
            route(window, event);
        }
        assert_eq!(
            *SEEN.lock().unwrap(),
            [
                (left as usize, kind::LEFT_MOUSE_DOWN),
                (left as usize, kind::LEFT_MOUSE_DRAGGED),
                (left as usize, kind::LEFT_MOUSE_UP),
                (right as usize, kind::LEFT_MOUSE_DOWN),
            ]
        );
        objc::arc::release(left);
        objc::arc::release(right);
        objc::arc::release(window);
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn pinch_gestures_reach_the_view_under_the_pointer_with_magnification_and_phases() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        use foundation::geometry::{NSRect, NSSize};
        use objc::sel::Sel;
        use sdl3::video::{Event, PinchPhase};
        static SEEN: std::sync::Mutex<Vec<(usize, u64, f64)>> = std::sync::Mutex::new(Vec::new());

        unsafe extern "C" fn record(receiver: Id, _sel: Sel, event: Id) {
            assert_eq!(nsevent::kind_of(event), kind::MAGNIFY);
            // SAFETY: NSEvent's declared phase and magnification signatures.
            let (phase, magnification) = unsafe {
                let phase: unsafe extern "C" fn(Id, Sel) -> u64 =
                    std::mem::transmute(objc::msg::entry());
                let magnification: unsafe extern "C" fn(Id, Sel) -> f64 =
                    std::mem::transmute(objc::msg::entry());
                (
                    phase(event, objc::sel::get("phase")),
                    magnification(event, objc::sel::get("magnification")),
                )
            };
            SEEN.lock()
                .unwrap()
                .push((receiver as usize, phase, magnification));
        }

        crate::bootstrap();
        let object = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);
        let rect = NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: 200.0,
                height: 150.0,
            },
        };
        // SAFETY: a fresh window, backed by SDL's dummy video driver.
        assert!(unsafe { window::init_with_content_rect_for_tests(object, rect) });
        let class = objc::class::allocate_pair(objc::class::lookup(c"NSView"), c"PinchRecorder", 0)
            .unwrap();
        class.add_method(
            objc::sel::get("magnifyWithEvent:"),
            record as objc::class::Imp,
            c"v24@0:8@16",
        );
        objc::class::register_pair(class);
        let parent = objc::object::create_instance(class, 0);
        let child = objc::object::create_instance(objc::class::lookup(c"NSView").unwrap(), 0);
        // SAFETY: views this test allocated and NSView's declared signatures.
        unsafe {
            crate::view::init_with_frame(parent, objc::sel::get("initWithFrame:"), rect);
            crate::view::init_with_frame(child, objc::sel::get("initWithFrame:"), rect);
            let add: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            add(
                window::content_view_of(object),
                objc::sel::get("addSubview:"),
                parent,
            );
            add(parent, objc::sel::get("addSubview:"), child);
        }
        // SAFETY: the SDL window belongs to the window made above.
        let id = sdl3::video::window_id(unsafe { window::sdl_window(object) });
        track_pointer(id, 40.0, 40.0 + window::content_inset(object) as f32);
        for (phase, scale) in [
            (PinchPhase::Began, 0.0),
            (PinchPhase::Changed, 1.25),
            (PinchPhase::Changed, 0.75),
        ] {
            deliver(Event::Pinch {
                window: id,
                scale,
                phase,
            });
        }
        for scale in [0.0, -1.0, f32::NAN, f32::INFINITY] {
            deliver(Event::Pinch {
                window: id,
                scale,
                phase: PinchPhase::Changed,
            });
        }
        // A windowless host event uses the pointer's window, too.
        deliver(Event::Pinch {
            window: 0,
            scale: 0.0,
            phase: PinchPhase::Ended,
        });
        assert_eq!(
            *SEEN.lock().unwrap(),
            [
                (parent as usize, nsevent::phase::BEGAN, 0.0),
                (parent as usize, nsevent::phase::CHANGED, 0.25),
                (parent as usize, nsevent::phase::CHANGED, -0.25),
                (parent as usize, nsevent::phase::ENDED, 0.0),
            ]
        );
        objc::arc::release(child);
        objc::arc::release(parent);
        objc::arc::release(object);
    }

    #[test]
    fn only_printable_characters_are_typed_without_the_input_method() {
        assert_eq!(typed_characters("a").as_deref(), Some("a"));
        assert_eq!(typed_characters("?").as_deref(), Some("?"));
        assert_eq!(typed_characters("\u{e9}").as_deref(), Some("\u{e9}"));
        assert_eq!(typed_characters(""), None, "a modifier types nothing");
        assert_eq!(typed_characters("\r"), None, "return is a command");
        assert_eq!(typed_characters("\u{8}"), None, "backspace is a command");
        assert_eq!(typed_characters("\u{F700}"), None, "up arrow");
        assert_eq!(typed_characters("\u{F704}"), None, "F1");
    }

    #[test]
    fn reentrant_event_pump_hook_returns_before_refresh_deadlines() {
        if !sdl3::isolated::run_here() {
            return;
        }
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NESTED: AtomicUsize = AtomicUsize::new(0);
        fn reenter() {
            if NESTED.fetch_add(1, Ordering::SeqCst) == 0 {
                // The nested pump runs immediately, so neither refresh
                // deadline is due. This used to deadlock on LAST_REFRESH.
                pump(std::ptr::null_mut());
            }
        }
        crate::bootstrap();
        NESTED.store(0, Ordering::SeqCst);
        // Arm both static refresh timers before installing the hook.
        pump(std::ptr::null_mut());
        add_pump_hook(reenter);
        pump(std::ptr::null_mut());
        PUMP_HOOKS
            .lock()
            .expect("pump hooks")
            .retain(|f| !std::ptr::fn_addr_eq(*f, reenter as fn()));
        assert!(
            NESTED.load(Ordering::SeqCst) >= 2,
            "the actual AppKit event pump did not reenter its hooks"
        );
    }

    #[test]
    fn nested_pump_when_both_refresh_deadlines_are_in_future_never_deadlocks() {
        use std::sync::Mutex;
        use std::time::{Duration, Instant};
        // Simulate two nested pumps including the not-due branch which used
        // to retain both guards until all AppKit hooks returned.
        let refresh = Mutex::new(Some(Instant::now()));
        let mode = Mutex::new(Some(Instant::now()));
        fn nested(refresh: &Mutex<Option<Instant>>, mode: &Mutex<Option<Instant>>, depth: usize) {
            assert!(!refresh_due(refresh, Duration::from_secs(60)));
            assert!(!refresh_due(mode, Duration::from_secs(60)));
            if depth > 0 {
                nested(refresh, mode, depth - 1);
            }
            assert!(
                refresh.try_lock().is_ok(),
                "refresh timer retained during guest hook"
            );
            assert!(
                mode.try_lock().is_ok(),
                "mode timer retained during guest hook"
            );
        }
        nested(&refresh, &mode, 3);
    }

    #[test]
    fn logical_window_capture_keeps_drag_and_matching_release_but_not_stray_input() {
        let window = 0x8675309;
        let left = sdl3::mouse::LEFT;
        let right = sdl3::mouse::RIGHT;
        assert!(!capture_mouse_button(window, left, true, false));
        assert!(!capture_allows_drag(window, sdl3::mouse::mask(left)));
        assert!(capture_mouse_button(window, left, true, true));
        assert!(capture_allows_drag(window, sdl3::mouse::mask(left)));
        assert!(!capture_allows_drag(window, sdl3::mouse::mask(right)));
        assert!(!capture_mouse_button(window, right, false, false));
        assert!(capture_mouse_button(window, left, false, false));
        assert!(!capture_allows_drag(window, sdl3::mouse::mask(left)));
        assert!(!capture_mouse_button(window, left, false, false));
    }

    #[test]
    fn a_programmatic_warp_updates_the_reported_pointer() {
        let previous = pointer_position();
        warp_pointer(320.0, 240.0);
        let warped = pointer_position();
        *POINTER.lock().unwrap_or_else(|e| e.into_inner()) = previous;

        assert_eq!(warped, (320.0, 240.0));
    }

    #[test]
    fn a_warp_echo_is_taken_once() {
        expect_warp_echo((400.0, 300.0), (400.0, 300.0));
        assert!(!take_warp_echo(400.0, 300.0));
        expect_warp_echo((0.0, 0.0), (400.0, 300.0));
        assert!(!take_warp_echo(405.0, 300.0));
        assert!(take_warp_echo(400.2, 299.9));
        assert!(!take_warp_echo(400.0, 300.0));
    }

    #[test]
    fn a_plain_control_click_keeps_the_other_modifiers() {
        use crate::keymap::flags;
        let held = flags::CONTROL | flags::DEVICE_LCTL | flags::SHIFT | flags::DEVICE_LSHIFT;
        assert_eq!(without_control(held), flags::SHIFT | flags::DEVICE_LSHIFT);
    }

    #[test]
    fn warps_add_up_until_a_motion_event_takes_them() {
        take_warp_delta();
        note_warp_delta(120.0, -80.0);
        note_warp_delta(-20.0, 5.0);
        assert_eq!(take_warp_delta(), (100.0, -75.0));
        assert_eq!(take_warp_delta(), (0.0, 0.0));
    }

    /// Every name this crate publishes has a delegate method, so a notification
    /// cannot be posted with nowhere to send it.
    #[test]
    fn every_window_notification_has_a_delegate_method() {
        for name in crate::NOTIFICATION_NAMES {
            if name.starts_with("NSWindow") {
                assert!(!delegate_selector(name).is_empty(), "{name}");
            }
        }
    }
}

#[cfg(test)]
mod modal_presentation_tests {
    use super::*;
    use crate::dialog::{Request, deliver_modal, modal_window, run};
    use std::sync::atomic::{AtomicUsize, Ordering};

    static PRESENTATION_TURNS: AtomicUsize = AtomicUsize::new(0);
    static GENERAL_PUMP_TURNS: AtomicUsize = AtomicUsize::new(0);
    static DISPLAY_WINDOW: AtomicUsize = AtomicUsize::new(0);
    static SURFACE_PRESENTS: AtomicUsize = AtomicUsize::new(0);

    fn completed_presentation() {
        let turns = PRESENTATION_TURNS.fetch_add(1, Ordering::SeqCst) + 1;
        let window = modal_window().expect("presentation served while dialog remains modal");
        assert!(
            sdl3::may_pump(),
            "presentation must stay on SDL video thread"
        );
        if turns == 2 || turns == 3 {
            let display = DISPLAY_WINDOW.load(Ordering::SeqCst) as sdl3::Window;
            assert!(
                sdl3::video::present_window(display, |surface| {
                    assert!(surface.width > 0 && surface.height > 0);
                    assert!(!surface.pixels.is_null());
                    // Exercise the same video-thread SDL surface update used by
                    // completed Metal CPU readbacks while the dialog stays open.
                    unsafe { *surface.pixels = 0x5a };
                    true
                }),
                "completed presentation starved inside modal dialog"
            );
            SURFACE_PRESENTS.fetch_add(1, Ordering::SeqCst);
        }
        if turns == 4 {
            assert!(deliver_modal(&sdl3::video::Event::WindowClosed {
                window: sdl3::video::window_id(window),
            }));
        }
    }

    fn general_guest_pump_hook() {
        GENERAL_PUMP_TURNS.fetch_add(1, Ordering::SeqCst);
    }

    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn modal_dialog_keeps_presentation_serviced_without_running_guest_pump_hooks() {
        // Rust libtest may schedule graphical cases on different OS threads.
        // SDL attaches video ownership to the first thread in the process,
        // so execute this real modal/SDL assertion in its own fresh process.
        if !sdl3::isolated::run_here() {
            return;
        }
        crate::bootstrap();
        assert!(sdl3::video::init_video());
        let display = sdl3::video::create_window(c"independent modal display", 96, 72, 0)
            .expect("independent SDL output window");
        sdl3::video::show_window(display);
        DISPLAY_WINDOW.store(display as usize, Ordering::SeqCst);
        PRESENTATION_TURNS.store(0, Ordering::SeqCst);
        SURFACE_PRESENTS.store(0, Ordering::SeqCst);
        GENERAL_PUMP_TURNS.store(0, Ordering::SeqCst);
        add_modal_presentation_hook(completed_presentation);
        add_pump_hook(general_guest_pump_hook);
        let result = run(&Request {
            title: "Modal presentation test".into(),
            message: "Keep presenting".into(),
            buttons: vec!["OK".into()],
            ..Request::default()
        });
        MODAL_PRESENTATION_HOOKS
            .lock()
            .expect("presentation hooks")
            .retain(|hook| !std::ptr::fn_addr_eq(*hook, completed_presentation as fn()));
        PUMP_HOOKS
            .lock()
            .expect("general hooks")
            .retain(|hook| !std::ptr::fn_addr_eq(*hook, general_guest_pump_hook as fn()));
        assert_eq!(
            result,
            Some(0),
            "real modal alert never reached scripted answer"
        );
        assert_eq!(PRESENTATION_TURNS.load(Ordering::SeqCst), 4);
        assert_eq!(SURFACE_PRESENTS.load(Ordering::SeqCst), 2);
        sdl3::video::destroy_window(display);
        DISPLAY_WINDOW.store(0, Ordering::SeqCst);
        assert_eq!(
            GENERAL_PUMP_TURNS.load(Ordering::SeqCst),
            0,
            "modal presentation must not invoke arbitrary guest pump hooks"
        );
    }

    use foundation::geometry::{NSRect, NSSize};

    fn make_test_window(
        superclass: &'static std::ffi::CStr,
        name: &'static std::ffi::CStr,
        methods: &[(&str, objc::class::Imp, &'static std::ffi::CStr)],
    ) -> Id {
        crate::bootstrap();
        let class = objc::class::allocate_pair(objc::class::lookup(superclass), name, 0)
            .expect("a fresh window subclass name");
        for &(selector, imp, types) in methods {
            assert!(class.add_method(objc::sel::get(selector), imp, types));
        }
        objc::class::register_pair(class);
        let object = objc::object::create_instance(class, 0);
        let rect = NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: 140.0,
                height: 100.0,
            },
        };
        // SAFETY: a fresh window this test made, backed by SDL's dummy video.
        assert!(unsafe { crate::window::init_with_content_rect_for_tests(object, rect) });
        object
    }

    fn make_test_object(
        superclass: &'static std::ffi::CStr,
        name: &'static std::ffi::CStr,
        methods: &[(&str, objc::class::Imp, &'static std::ffi::CStr)],
    ) -> Id {
        crate::bootstrap();
        let class = objc::class::allocate_pair(objc::class::lookup(superclass), name, 0)
            .expect("a fresh object subclass name");
        for &(selector, imp, types) in methods {
            assert!(class.add_method(objc::sel::get(selector), imp, types));
        }
        objc::class::register_pair(class);
        objc::object::create_instance(class, 0)
    }

    /// A subclass's `-canBecomeKeyWindow` that announces another window must
    /// keep that reentrant announcement; the outer `announce_key` is stale.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn a_reentrant_can_become_key_window_does_not_overwrite_the_outer_key() {
        use objc::sel::Sel;
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        static REENTRANT_TARGET: AtomicUsize = AtomicUsize::new(0);
        static REACHED: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn can_become_key(_receiver: Id, _sel: Sel) -> u8 {
            REACHED.fetch_add(1, Ordering::SeqCst);
            let target = REENTRANT_TARGET.load(Ordering::SeqCst) as Id;
            if !target.is_null() {
                crate::event::announce_key(target);
            }
            1
        }
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::RESIGNED_MAIN.store(0, Ordering::SeqCst);
        super::KEY_EPOCH.store(0, Ordering::SeqCst);
        super::MAIN_EPOCH.store(0, Ordering::SeqCst);

        let reentrant = make_test_window(
            c"NSWindow",
            c"ReentrantKeyWindow",
            &[(
                "canBecomeKeyWindow",
                can_become_key as objc::class::Imp,
                c"c16@0:8",
            )],
        );
        let other = make_test_window(c"NSWindow", c"ReentrantKeyTarget", &[]);
        REENTRANT_TARGET.store(other as usize, Ordering::SeqCst);

        crate::event::announce_key(reentrant);

        assert_eq!(REACHED.load(Ordering::SeqCst), 1, "the override ran");
        assert_eq!(
            super::announced_key(),
            other,
            "the reentrant key window is kept, not overwritten by the outer one"
        );

        objc::arc::release(reentrant);
        objc::arc::release(other);
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
    }

    /// A subclass's `-canBecomeMainWindow` that announces another main window
    /// must survive both `-makeMainWindow` and an outer `announce_key`.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn reentrant_can_become_main_window_does_not_overwrite_the_outer_main() {
        use objc::sel::Sel;
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        static REENTRANT_MAIN_TARGET: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn can_become_main(_receiver: Id, _sel: Sel) -> u8 {
            let target = REENTRANT_MAIN_TARGET.load(Ordering::SeqCst) as Id;
            if !target.is_null() {
                crate::event::announce_main(target);
            }
            1
        }
        let reset = || {
            super::ANNOUNCED.store(0, Ordering::SeqCst);
            super::MAIN.store(0, Ordering::SeqCst);
            super::RESIGNED_MAIN.store(0, Ordering::SeqCst);
            super::KEY_EPOCH.store(0, Ordering::SeqCst);
            super::MAIN_EPOCH.store(0, Ordering::SeqCst);
        };

        let reentrant = make_test_window(
            c"NSWindow",
            c"ReentrantMainWindow",
            &[(
                "canBecomeMainWindow",
                can_become_main as objc::class::Imp,
                c"c16@0:8",
            )],
        );
        let other = make_test_window(c"NSWindow", c"ReentrantMainTarget", &[]);
        REENTRANT_MAIN_TARGET.store(other as usize, Ordering::SeqCst);

        // -makeMainWindow: the reentrant main wins over the outer one.
        reset();
        crate::event::announce_main(reentrant);
        assert_eq!(
            super::main_window(),
            other,
            "the reentrant main window is kept over the stale makeMainWindow"
        );

        // announce_key: the outer window still becomes key, but must not steal
        // main from the window announced reentrantly.
        reset();
        crate::event::announce_key(reentrant);
        assert_eq!(
            super::announced_key(),
            reentrant,
            "the outer window still becomes key"
        );
        assert_eq!(
            super::main_window(),
            other,
            "the reentrant main window survives the outer key announcement"
        );

        objc::arc::release(reentrant);
        objc::arc::release(other);
        reset();
    }

    /// A `RESIGNED_MAIN` window whose last external reference is released
    /// inside focus-restoration's `announce_key` callback stays alive through
    /// `announce_main(resigned)` instead of being used after free.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn focusing_a_window_keeps_a_resigned_main_alive_until_it_is_reannounced() {
        use objc::sel::Sel;
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        static DEALLOCATED: AtomicUsize = AtomicUsize::new(0);
        static ALIVE_AT_BECOME_MAIN: AtomicUsize = AtomicUsize::new(usize::MAX);
        static SUPER_DEALLOC: AtomicUsize = AtomicUsize::new(0);
        static RELEASE_TARGET: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn dealloc(object: Id, sel: Sel) {
            DEALLOCATED.fetch_add(1, Ordering::SeqCst);
            let imp = SUPER_DEALLOC.load(Ordering::SeqCst);
            // SAFETY: superclass `-dealloc` IMP looked up on `NSWindow`.
            unsafe {
                let super_dealloc: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(imp);
                super_dealloc(object, sel);
            }
        }
        unsafe extern "C" fn window_did_become_main(_delegate: Id, _sel: Sel, _note: Id) {
            ALIVE_AT_BECOME_MAIN.store(DEALLOCATED.load(Ordering::SeqCst), Ordering::SeqCst);
        }
        unsafe extern "C" fn can_become_key_releasing(_receiver: Id, _sel: Sel) -> u8 {
            let target = RELEASE_TARGET.load(Ordering::SeqCst) as Id;
            if !target.is_null() {
                objc::arc::release(target);
            }
            1
        }
        unsafe extern "C" fn cannot_be_main(_receiver: Id, _sel: Sel) -> u8 {
            0
        }

        crate::bootstrap();
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::RESIGNED_MAIN.store(0, Ordering::SeqCst);
        super::KEY_EPOCH.store(0, Ordering::SeqCst);
        super::MAIN_EPOCH.store(0, Ordering::SeqCst);
        DEALLOCATED.store(0, Ordering::SeqCst);
        ALIVE_AT_BECOME_MAIN.store(usize::MAX, Ordering::SeqCst);

        let super_imp = objc::class::method_implementation(
            objc::class::lookup(c"NSWindow").expect("NSWindow"),
            objc::sel::get("dealloc"),
        );
        SUPER_DEALLOC.store(super_imp as usize, Ordering::SeqCst);

        let resigned = make_test_window(
            c"NSWindow",
            c"ResignedMainWindow",
            &[("dealloc", dealloc as objc::class::Imp, c"v16@0:8")],
        );
        let observer = make_test_object(
            c"NSObject",
            c"ResignedMainObserver",
            &[(
                "windowDidBecomeMain:",
                window_did_become_main as objc::class::Imp,
                c"v24@0:8@16",
            )],
        );
        // SAFETY: setting the delegate of a window this test made.
        unsafe {
            objc::msg_send!(resigned, objc::sel::get("setDelegate:"), observer => Id; ());
        }

        let key = make_test_window(
            c"NSWindow",
            c"FocusKeyWindow",
            &[
                (
                    "canBecomeKeyWindow",
                    can_become_key_releasing as objc::class::Imp,
                    c"c16@0:8",
                ),
                (
                    "canBecomeMainWindow",
                    cannot_be_main as objc::class::Imp,
                    c"c16@0:8",
                ),
            ],
        );
        let object = make_test_window(
            c"NSWindow",
            c"FocusObjectWindow",
            &[(
                "canBecomeMainWindow",
                cannot_be_main as objc::class::Imp,
                c"c16@0:8",
            )],
        );

        RELEASE_TARGET.store(resigned as usize, Ordering::SeqCst);
        super::RESIGNED_MAIN.store(resigned as usize, Ordering::Release);

        super::refocused(object, key, super::FOCUS_EPOCH.load(Ordering::Acquire));

        assert_eq!(
            ALIVE_AT_BECOME_MAIN.load(Ordering::SeqCst),
            0,
            "the resigned main was still alive when it was re-announced as main"
        );
        assert_eq!(
            DEALLOCATED.load(Ordering::SeqCst),
            1,
            "the resigned main was freed exactly once, after the re-announcement"
        );

        objc::arc::release(key);
        objc::arc::release(object);
        objc::arc::release(observer);
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::RESIGNED_MAIN.store(0, Ordering::SeqCst);
        super::PENDING_KEY.store(0, Ordering::SeqCst);
        super::PENDING_MAIN.store(0, Ordering::SeqCst);
    }

    /// Host focus (`Event::WindowFocus { gained: true }`) must not leave a
    /// window recorded as `key_window()` when `-canBecomeKeyWindow` refuses.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn host_focus_does_not_record_key_when_can_become_key_window_refuses() {
        use objc::sel::Sel;
        use std::sync::atomic::Ordering;
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        unsafe extern "C" fn refuse(_receiver: Id, _sel: Sel) -> u8 {
            0
        }

        crate::bootstrap();
        window::set_key_window(std::ptr::null_mut());
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::RESIGNED_MAIN.store(0, Ordering::SeqCst);
        super::PENDING_KEY.store(0, Ordering::SeqCst);
        super::PENDING_MAIN.store(0, Ordering::SeqCst);

        let refusing = make_test_window(
            c"NSWindow",
            c"RefusingFocusWindow",
            &[("canBecomeKeyWindow", refuse as objc::class::Imp, c"c16@0:8")],
        );
        // Mark the window shown so the focus-gain event reaches `-canBecomeKeyWindow`.
        // SAFETY: `refusing` is a live `NSWindow` with `-orderFront:`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            f(
                refusing,
                objc::sel::get("orderFront:"),
                std::ptr::null_mut(),
            );
        }
        // SAFETY: `refusing` is a live `NSWindow` with an SDL window.
        let sdl_id = sdl3::video::window_id(unsafe { window::sdl_window(refusing) });
        assert_ne!(sdl_id, 0);

        super::deliver(sdl3::video::Event::WindowFocus {
            window: sdl_id,
            gained: true,
        });

        assert!(
            window::key_window().is_null(),
            "refusing window must not remain recorded in KEY after WindowFocus"
        );
        assert!(
            super::announced_key().is_null(),
            "refusing window must not be announced as key"
        );

        objc::arc::release(refusing);
        window::set_key_window(std::ptr::null_mut());
    }

    /// During A -> B, if A's `windowDidResignKey:` callback announces C, C must
    /// not post an unmatched `windowDidResignKey:` for B (which never became key).
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn reentrant_key_switch_during_resign_suppresses_unmatched_pending_resign() {
        use objc::sel::Sel;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        static EVENTS: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());
        static REDIRECT_TARGET: AtomicUsize = AtomicUsize::new(0);
        static WINDOW_A: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn on_resign_key(_delegate: Id, _sel: Sel, note: Id) {
            let sender = unsafe { objc::msg_send!(note, objc::sel::get("object"); Id) };
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(("resignKey", sender as usize));
            if sender as usize == WINDOW_A.load(Ordering::SeqCst) {
                let target = REDIRECT_TARGET.swap(0, Ordering::SeqCst) as Id;
                if !target.is_null() {
                    super::announce_key(target);
                }
            }
        }
        unsafe extern "C" fn on_become_key(_delegate: Id, _sel: Sel, note: Id) {
            let sender = unsafe { objc::msg_send!(note, objc::sel::get("object"); Id) };
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(("becomeKey", sender as usize));
        }
        unsafe extern "C" fn cannot_be_main(_receiver: Id, _sel: Sel) -> u8 {
            0
        }

        crate::bootstrap();
        window::set_key_window(std::ptr::null_mut());
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::PENDING_KEY.store(0, Ordering::SeqCst);
        super::PENDING_MAIN.store(0, Ordering::SeqCst);
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let delegate = make_test_object(
            c"NSObject",
            c"PendingResignDelegate",
            &[
                (
                    "windowDidResignKey:",
                    on_resign_key as objc::class::Imp,
                    c"v24@0:8@16",
                ),
                (
                    "windowDidBecomeKey:",
                    on_become_key as objc::class::Imp,
                    c"v24@0:8@16",
                ),
            ],
        );
        let a = make_test_window(
            c"NSWindow",
            c"PendingResignWinA",
            &[(
                "canBecomeMainWindow",
                cannot_be_main as objc::class::Imp,
                c"c16@0:8",
            )],
        );
        let b = make_test_window(
            c"NSWindow",
            c"PendingResignWinB",
            &[(
                "canBecomeMainWindow",
                cannot_be_main as objc::class::Imp,
                c"c16@0:8",
            )],
        );
        let c = make_test_window(
            c"NSWindow",
            c"PendingResignWinC",
            &[(
                "canBecomeMainWindow",
                cannot_be_main as objc::class::Imp,
                c"c16@0:8",
            )],
        );
        for w in [a, b, c] {
            // SAFETY: setting the delegate of a live test window.
            unsafe { objc::msg_send!(w, objc::sel::get("setDelegate:"), delegate => Id; ()) };
        }

        super::announce_key(a);
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        WINDOW_A.store(a as usize, Ordering::SeqCst);
        REDIRECT_TARGET.store(c as usize, Ordering::SeqCst);

        super::announce_key(b);

        assert_eq!(
            *EVENTS.lock().unwrap_or_else(|e| e.into_inner()),
            vec![("resignKey", a as usize), ("becomeKey", c as usize)],
            "preempted B must receive neither resignKey nor becomeKey"
        );
        assert_eq!(super::announced_key(), c);
        assert_eq!(window::key_window(), c);

        objc::arc::release(a);
        objc::arc::release(b);
        objc::arc::release(c);
        objc::arc::release(delegate);
        window::set_key_window(std::ptr::null_mut());
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::PENDING_KEY.store(0, Ordering::SeqCst);
        super::PENDING_MAIN.store(0, Ordering::SeqCst);
    }

    /// Reannouncing a pending key window `B` from `A`'s `windowDidResignKey:`
    /// callback must keep `DID_BECOME_KEY` before `DID_BECOME_MAIN` on `B`.
    #[test]
    #[cfg_attr(
        target_os = "macos",
        ignore = "SDL's Cocoa video needs the main thread, which libtest gives no test"
    )]
    fn reannouncing_pending_key_preserves_become_key_before_become_main_order() {
        use objc::sel::Sel;
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicUsize, Ordering};
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        static EVENTS: Mutex<Vec<(&'static str, usize)>> = Mutex::new(Vec::new());
        static REANNOUNCE_TARGET: AtomicUsize = AtomicUsize::new(0);
        static INTERVENING_MAIN_TARGET: AtomicUsize = AtomicUsize::new(0);
        static ANNOUNCE_MAIN_TARGET: AtomicUsize = AtomicUsize::new(0);
        static WIN_A: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn on_resign_key(_delegate: Id, _sel: Sel, note: Id) {
            let sender = unsafe { objc::msg_send!(note, objc::sel::get("object"); Id) };
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(("resignKey", sender as usize));
            if sender as usize == WIN_A.load(Ordering::SeqCst) {
                let target = REANNOUNCE_TARGET.swap(0, Ordering::SeqCst) as Id;
                if !target.is_null() {
                    super::announce_key(target);
                }
                let mid_main = INTERVENING_MAIN_TARGET.swap(0, Ordering::SeqCst) as Id;
                if !mid_main.is_null() {
                    super::announce_main(mid_main);
                }
                let main_target = ANNOUNCE_MAIN_TARGET.swap(0, Ordering::SeqCst) as Id;
                if !main_target.is_null() {
                    super::announce_main(main_target);
                }
            }
        }
        unsafe extern "C" fn on_resign_main(_delegate: Id, _sel: Sel, note: Id) {
            let sender = unsafe { objc::msg_send!(note, objc::sel::get("object"); Id) };
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(("resignMain", sender as usize));
        }
        unsafe extern "C" fn on_become_key(_delegate: Id, _sel: Sel, note: Id) {
            let sender = unsafe { objc::msg_send!(note, objc::sel::get("object"); Id) };
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(("becomeKey", sender as usize));
        }
        unsafe extern "C" fn on_become_main(_delegate: Id, _sel: Sel, note: Id) {
            let sender = unsafe { objc::msg_send!(note, objc::sel::get("object"); Id) };
            EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(("becomeMain", sender as usize));
        }

        crate::bootstrap();
        window::set_key_window(std::ptr::null_mut());
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::PENDING_KEY.store(0, Ordering::SeqCst);
        super::PENDING_MAIN.store(0, Ordering::SeqCst);
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();

        let delegate = make_test_object(
            c"NSObject",
            c"PendingMainOrderDelegate",
            &[
                (
                    "windowDidResignKey:",
                    on_resign_key as objc::class::Imp,
                    c"v24@0:8@16",
                ),
                (
                    "windowDidResignMain:",
                    on_resign_main as objc::class::Imp,
                    c"v24@0:8@16",
                ),
                (
                    "windowDidBecomeKey:",
                    on_become_key as objc::class::Imp,
                    c"v24@0:8@16",
                ),
                (
                    "windowDidBecomeMain:",
                    on_become_main as objc::class::Imp,
                    c"v24@0:8@16",
                ),
            ],
        );
        let a = make_test_window(c"NSWindow", c"PendingMainOrderWinA", &[]);
        let b = make_test_window(c"NSWindow", c"PendingMainOrderWinB", &[]);
        let c = make_test_window(c"NSWindow", c"PendingMainOrderWinC", &[]);
        for w in [a, b, c] {
            // SAFETY: setting the delegate of a live test window.
            unsafe { objc::msg_send!(w, objc::sel::get("setDelegate:"), delegate => Id; ()) };
        }

        super::announce_key(a);
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        WIN_A.store(a as usize, Ordering::SeqCst);
        REANNOUNCE_TARGET.store(b as usize, Ordering::SeqCst);
        INTERVENING_MAIN_TARGET.store(0, Ordering::SeqCst);
        ANNOUNCE_MAIN_TARGET.store(b as usize, Ordering::SeqCst);

        super::announce_key(b);

        assert_eq!(
            *EVENTS.lock().unwrap_or_else(|e| e.into_inner()),
            vec![
                ("resignKey", a as usize),
                ("resignMain", a as usize),
                ("becomeKey", b as usize),
                ("becomeMain", b as usize),
            ],
            "reannouncing pending key B or calling announce_main(B) directly must still deliver becomeKey before becomeMain"
        );
        assert_eq!(super::announced_key(), b);
        assert_eq!(super::main_window(), b);

        // Intervening-main case: while B is pending key, A's resign callback
        // promotes C to main and then requests `announce_main(B)`. B must
        // receive `becomeKey` first and then replay the deferred main request
        // (resigning C before becoming main).
        super::announce_key(a);
        EVENTS.lock().unwrap_or_else(|e| e.into_inner()).clear();
        WIN_A.store(a as usize, Ordering::SeqCst);
        REANNOUNCE_TARGET.store(0, Ordering::SeqCst);
        INTERVENING_MAIN_TARGET.store(c as usize, Ordering::SeqCst);
        ANNOUNCE_MAIN_TARGET.store(b as usize, Ordering::SeqCst);

        super::announce_key(b);

        assert_eq!(
            *EVENTS.lock().unwrap_or_else(|e| e.into_inner()),
            vec![
                ("resignKey", a as usize),
                ("resignMain", a as usize),
                ("becomeMain", c as usize),
                ("becomeKey", b as usize),
                ("resignMain", c as usize),
                ("becomeMain", b as usize),
            ],
            "deferred announce_main(B) after intervening main C must replay after B becomes key"
        );
        assert_eq!(super::announced_key(), b);
        assert_eq!(super::main_window(), b);

        objc::arc::release(a);
        objc::arc::release(b);
        objc::arc::release(c);
        objc::arc::release(delegate);
        window::set_key_window(std::ptr::null_mut());
        super::ANNOUNCED.store(0, Ordering::SeqCst);
        super::MAIN.store(0, Ordering::SeqCst);
        super::PENDING_KEY.store(0, Ordering::SeqCst);
        super::PENDING_MAIN.store(0, Ordering::SeqCst);
    }
}
