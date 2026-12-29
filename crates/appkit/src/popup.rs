//! `NSPopUpButton`: a button showing one item of its menu, which opens the
//! menu when pressed.
//!
//! The menu is an ordinary `NSMenu`, opened by the chrome's menu tracker
//! (see [`crate::decor::pop_up`]); choosing an item selects it here and sends
//! the item's action, or the button's when the item has none, as AppKit does.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use foundation::geometry::{NSPoint, NSRect, NSSize};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;
use crate::view;

pub(crate) const WILL_POP_UP: &str = "NSPopUpButtonWillPopUpNotification";
pub(crate) const CELL_WILL_POP_UP: &str = "NSPopUpButtonCellWillPopUpNotification";

#[derive(Clone, Copy)]
struct Popup {
    /// Retained.
    menu: usize,
    /// -1 for none.
    selected: isize,
    /// Incremented whenever selection is explicitly changed or reset, so
    /// reentrant selection updates during item removal/insertion are not
    /// adjusted a second time.
    selection_epoch: u64,
    pulls_down: bool,
}

fn popups() -> &'static Mutex<HashMap<usize, Popup>> {
    static POPUPS: OnceLock<Mutex<HashMap<usize, Popup>>> = OnceLock::new();
    POPUPS.get_or_init(Default::default)
}

/// The button's state, made with an empty menu on first use.
fn state(button: Id) -> Popup {
    if let Some(popup) = popups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&(button as usize))
    {
        return *popup;
    }
    let menu = new_menu();
    let popup = Popup {
        menu: menu as usize,
        selected: -1,
        selection_epoch: 0,
        pulls_down: false,
    };
    popups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(button as usize, popup);
    popup
}

fn update(button: Id, change: impl FnOnce(&mut Popup)) {
    state(button);
    if let Some(popup) = popups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_mut(&(button as usize))
    {
        change(popup);
    }
    crate::backing::needs_display(button);
}

fn new_menu() -> Id {
    let class = objc::class::lookup(c"NSMenu").expect("declared before its methods");
    let menu = objc::object::create_instance(class, 0);
    let title = foundation::string::from_str("");
    // SAFETY: `-initWithTitle:` is `id (id, SEL, id)` on a menu.
    let menu = unsafe { send_id(menu, "initWithTitle:", title) };
    objc::arc::release(title);
    menu
}

/// Whether `menu` is a pop-up button's, whose items are enabled without an
/// action: the button is what answers for them.
pub(crate) fn owns_menu(menu: Id) -> bool {
    popups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .any(|popup| popup.menu == menu as usize)
}

/// Drop the state of a button that is going away.
pub(crate) fn forget(button: Id) {
    let gone = popups()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(button as usize));
    if let Some(popup) = gone {
        objc::arc::release(popup.menu as Id);
    }
}

/// `id (id, SEL, id)`.
unsafe fn send_id(receiver: Id, selector: &str, argument: Id) -> Id {
    // SAFETY: the caller names a method of this prototype.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get(selector), argument)
    }
}

fn send_get(receiver: Id, selector: &str) -> Id {
    // SAFETY: every selector passed here is a getter answering an object.
    unsafe { objc::msg_send!(receiver, objc::sel::get(selector); Id) }
}

fn menu_of(button: Id) -> Id {
    state(button).menu as Id
}

fn items(button: Id) -> Vec<Retained> {
    let array = send_get(menu_of(button), "itemArray");
    // SAFETY: an array of items, or nil.
    unsafe { corefoundation::collections::array(array as _) }
        .map(|a| {
            a.values
                .iter()
                .filter_map(|v| Retained::new(*v as Id))
                .collect()
        })
        .unwrap_or_default()
}

fn title_of(item: Id) -> String {
    let Some(held_item) = Retained::new(item) else {
        return String::new();
    };
    let title = darwin::call_as_darwin!(send_get(held_item.0, "title"));
    // SAFETY: a string, or nil.
    String::from_utf8_lossy(&unsafe { foundation::string::bytes(title) }).into_owned()
}

fn selected_item(button: Id) -> Id {
    let popup = state(button);
    usize::try_from(popup.selected)
        .ok()
        .and_then(|at| items(button).get(at).map(|h| h.0))
        .unwrap_or(std::ptr::null_mut())
}

/// Whether selecting an item turns it on and the one it replaces off: the
/// cell's `altersStateOfSelectedItem`, and never for a pull-down, whose
/// selection is not shown.
fn alters_item_state(button: Id) -> bool {
    if state(button).pulls_down {
        return false;
    }
    let Some(_held_cell) = Retained::new(crate::cell::cell_of(button)) else {
        return false;
    };
    // SAFETY: `-altersStateOfSelectedItem` is `BOOL (id, SEL)` on a pop-up cell.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
        f(_held_cell.0, objc::sel::get("altersStateOfSelectedItem")) != 0
    })
}

fn set_item_state(item: Id, on: bool) {
    let Some(held_item) = Retained::new(item) else {
        return;
    };
    // SAFETY: `-setState:` is `void (id, SEL, NSControlStateValue)` on an item.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, isize) = std::mem::transmute(objc::msg::entry());
        f(held_item.0, objc::sel::get("setState:"), isize::from(on));
    });
}

/// Select the item at `index`, or none for -1, turning the previous
/// selection off and the new one on when the cell alters item states.
fn select(button: Id, index: isize) {
    let Some(_held_button) = Retained::new(button) else {
        return;
    };
    let original_menu = Retained::new(menu_of(button));
    let held_old = Retained::new(selected_item(button));
    let mut epoch_after = 0;
    update(button, |popup| {
        if popup.selected != index {
            popup.selected = index;
            popup.selection_epoch = popup.selection_epoch.wrapping_add(1);
        }
        epoch_after = popup.selection_epoch;
    });
    let held_new = Retained::new(selected_item(button));
    let old = held_old.as_ref().map_or(std::ptr::null_mut(), |h| h.0);
    let new = held_new.as_ref().map_or(std::ptr::null_mut(), |h| h.0);
    if old != new && alters_item_state(button) {
        set_item_state(old, false);
        // Check `-altersStateOfSelectedItem` BEFORE resolving the surviving
        // selection so mutations inside either callback are reconciled cleanly.
        let alters = alters_item_state(button);
        let same_menu = original_menu
            .as_ref()
            .is_some_and(|m| menu_of(button) == m.0);
        let current_items = items(button);
        let count = current_items.len() as isize;
        let mut target_to_check: Option<Retained> = None;
        if same_menu
            && state(button).selection_epoch == epoch_after
            && state(button).selected == index
        {
            // If `new` is still present in the menu (even shifted after an
            // earlier item was removed by `old`'s `-setState:0`), track it by
            // identity; otherwise reconcile to the surviving item at the
            // clamped index and check it even if no clamping was needed.
            if !new.is_null()
                && let Some(pos) = current_items.iter().position(|item| item.0 == new)
            {
                update(button, |popup| popup.selected = pos as isize);
                target_to_check = Retained::new(new);
            } else {
                let reconciled = if index >= count { count - 1 } else { index };
                if reconciled != index {
                    update(button, |popup| popup.selected = reconciled);
                }
                if reconciled >= 0 && (reconciled as usize) < current_items.len() {
                    target_to_check = Retained::new(current_items[reconciled as usize].0);
                }
            }
        } else if state(button).selected >= count {
            let clamped = count - 1;
            update(button, |popup| popup.selected = clamped);
            if clamped >= 0 {
                target_to_check = Retained::new(current_items[clamped as usize].0);
            }
        }
        if alters && let Some(current) = target_to_check {
            set_item_state(current.0, true);
            // Reconcile identity after `-setState:1`: a subclass override may
            // shift or remove `current` directly from the menu.
            if original_menu
                .as_ref()
                .is_some_and(|m| menu_of(button) == m.0)
                && state(button).selection_epoch == epoch_after
            {
                let after_items = items(button);
                if let Some(pos) = after_items.iter().position(|item| item.0 == current.0) {
                    update(button, |popup| popup.selected = pos as isize);
                } else {
                    let count = after_items.len() as isize;
                    let mut surviving: Option<Retained> = None;
                    update(button, |popup| {
                        if popup.selected >= count {
                            popup.selected = count - 1;
                        }
                        if popup.selected >= 0 && (popup.selected as usize) < after_items.len() {
                            surviving = Retained::new(after_items[popup.selected as usize].0);
                        }
                    });
                    if let Some(fallback) = surviving
                        && alters_item_state(button)
                    {
                        set_item_state(fallback.0, true);
                    }
                }
            }
        }
    }
}

/// Keep the selection pointing at an item, as AppKit's does after a change:
/// the first item when there was none and one was added.
fn settle_selection(button: Id) {
    let Some(_held_button) = Retained::new(button) else {
        return;
    };
    let original_menu = Retained::new(menu_of(button));
    let count = items(button).len() as isize;
    let mut epoch_after = 0;
    update(button, |popup| {
        if popup.selected >= count {
            popup.selected = count - 1;
        }
        if popup.selected < 0 && count > 0 {
            popup.selected = 0;
        }
        epoch_after = popup.selection_epoch;
    });
    if alters_item_state(button) {
        let held_selected = Retained::new(selected_item(button));
        if let Some(selected) = held_selected {
            set_item_state(selected.0, true);
            if original_menu
                .as_ref()
                .is_some_and(|m| menu_of(button) == m.0)
                && state(button).selection_epoch == epoch_after
            {
                let after_items = items(button);
                if let Some(pos) = after_items.iter().position(|item| item.0 == selected.0) {
                    update(button, |popup| popup.selected = pos as isize);
                } else {
                    let count = after_items.len() as isize;
                    update(button, |popup| {
                        if popup.selected >= count {
                            popup.selected = count - 1;
                        }
                    });
                }
            }
        }
    }
}

unsafe extern "C" fn init_with_frame_pulls_down(
    receiver: Id,
    _sel: Sel,
    frame: NSRect,
    pulls_down: u8,
) -> Id {
    // SAFETY: `-initWithFrame:` is `id (id, SEL, NSRect)` on every view.
    let button = unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRect) -> Id =
            std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get("initWithFrame:"), frame)
    };
    update(button, |popup| popup.pulls_down = pulls_down != 0);
    button
}

unsafe extern "C" fn set_pulls_down(receiver: Id, _sel: Sel, on: u8) {
    update(receiver, |popup| popup.pulls_down = on != 0);
}

unsafe extern "C" fn pulls_down(receiver: Id, _sel: Sel) -> u8 {
    u8::from(state(receiver).pulls_down)
}

unsafe extern "C" fn menu(receiver: Id, _sel: Sel) -> Id {
    menu_of(receiver)
}

unsafe extern "C" fn set_menu(receiver: Id, _sel: Sel, menu: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    if !menu.is_null() && menu == menu_of(receiver) {
        return;
    }
    let menu = match menu.is_null() {
        true => new_menu(),
        false => objc::arc::retain(menu),
    };
    let mut old = 0;
    update(receiver, |popup| {
        old = std::mem::replace(&mut popup.menu, menu as usize);
        popup.selected = -1;
        popup.selection_epoch = popup.selection_epoch.wrapping_add(1);
    });
    objc::arc::release(old as Id);
    settle_selection(receiver);
}

unsafe extern "C" fn add_item_with_title(receiver: Id, sel: Sel, title: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_title = Retained::new(title);
    let count = items(receiver).len() as isize;
    // SAFETY: the same button.
    unsafe { insert_item_with_title(receiver, sel, title, count) };
}

unsafe extern "C" fn add_items_with_titles(receiver: Id, sel: Sel, titles: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: an array of strings, or nil.
    let titles: Vec<Retained> = unsafe { corefoundation::collections::array(titles as _) }
        .map(|a| {
            a.values
                .iter()
                .filter_map(|v| Retained::new(*v as Id))
                .collect()
        })
        .unwrap_or_default();
    for title in titles {
        // SAFETY: the same button, and a retained string.
        unsafe { add_item_with_title(receiver, sel, title.0) };
    }
}

/// `-insertItemWithTitle:atIndex:`. AppKit removes an item of the same title
/// first: a pop-up's titles are unique.
unsafe extern "C" fn insert_item_with_title(receiver: Id, _sel: Sel, title: Id, index: isize) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    // Retain `title` across duplicate-item removal: the caller may have passed
    // the existing item's own `-title`, whose sole owner is the removed item.
    let _held_title = Retained::new(title);
    let Some(original_menu) = Retained::new(menu_of(receiver)) else {
        return;
    };
    let text = title_of_string(title);
    let existing_item = items(receiver)
        .into_iter()
        .find(|item| title_of(item.0) == text);
    if menu_of(receiver) != original_menu.0 {
        return;
    }
    if let Some(existing_item) = existing_item {
        // Resolve the matched item's current index after `-title` callbacks so
        // an earlier shift cannot remove the wrong item, and verify menu
        // identity both before removing and after dropping `existing_item`.
        // SAFETY: the same button and retained item.
        let at =
            unsafe { index_of_item(receiver, objc::sel::get("indexOfItem:"), existing_item.0) };
        if menu_of(receiver) != original_menu.0 {
            return;
        }
        if at >= 0 {
            // SAFETY: the same button, at an index it currently has.
            unsafe {
                remove_item_at_index(receiver, objc::sel::get("removeItemAtIndex:"), at);
            }
        }
        drop(existing_item);
        if menu_of(receiver) != original_menu.0 {
            return;
        }
    }
    let epoch_before = state(receiver).selection_epoch;
    let index = index.clamp(0, items(receiver).len() as isize);
    let empty = foundation::string::from_str("");
    let title = if title.is_null() { empty } else { title };
    // SAFETY: the menu's own insert, `id (id, SEL, id, SEL, id, NSInteger)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, isize) -> Id =
            std::mem::transmute(objc::msg::entry());
        f(
            original_menu.0,
            objc::sel::get("insertItemWithTitle:action:keyEquivalent:atIndex:"),
            title,
            std::ptr::null(),
            empty,
            index,
        );
    }
    objc::arc::release(empty);
    if menu_of(receiver) != original_menu.0 {
        return;
    }
    if state(receiver).selection_epoch == epoch_before {
        let selected = state(receiver).selected;
        if selected >= index && selected >= 0 {
            update(receiver, |popup| popup.selected += 1);
        }
    }
    settle_selection(receiver);
}

fn title_of_string(title: Id) -> String {
    // SAFETY: a string, or nil.
    String::from_utf8_lossy(&unsafe { foundation::string::bytes(title) }).into_owned()
}

unsafe extern "C" fn remove_all_items(receiver: Id, _sel: Sel) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let Some(original_menu) = Retained::new(menu_of(receiver)) else {
        return;
    };
    // SAFETY: `-removeAllItems` is `void (id, SEL)` on a menu.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(objc::msg::entry());
        f(original_menu.0, objc::sel::get("removeAllItems"));
    }
    // Preserve a replacement menu's selection if an item's `-dealloc` replaced
    // the button's menu during `-removeAllItems`.
    if menu_of(receiver) == original_menu.0 {
        update(receiver, |popup| {
            popup.selected = -1;
            popup.selection_epoch = popup.selection_epoch.wrapping_add(1);
        });
    }
}

unsafe extern "C" fn remove_item_at_index(receiver: Id, _sel: Sel, index: isize) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let Some(original_menu) = Retained::new(menu_of(receiver)) else {
        return;
    };
    if index < 0 || index as usize >= items(receiver).len() {
        return;
    }
    let epoch_before = state(receiver).selection_epoch;
    // SAFETY: `-removeItemAtIndex:` is `void (id, SEL, NSInteger)` on a menu.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, isize) = std::mem::transmute(objc::msg::entry());
        f(original_menu.0, objc::sel::get("removeItemAtIndex:"), index);
    }
    if menu_of(receiver) != original_menu.0 {
        return;
    }
    if state(receiver).selection_epoch == epoch_before {
        update(receiver, |popup| {
            if popup.selected > index || (popup.selected == index && index > 0) {
                popup.selected -= 1;
            }
        });
    }
    settle_selection(receiver);
}

unsafe extern "C" fn remove_item_with_title(receiver: Id, sel: Sel, title: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_title = Retained::new(title);
    let Some(original_menu) = Retained::new(menu_of(receiver)) else {
        return;
    };
    let text = title_of_string(title);
    let matched = items(receiver)
        .into_iter()
        .find(|item| title_of(item.0) == text);
    if menu_of(receiver) != original_menu.0 {
        return;
    }
    if let Some(matched) = matched {
        // SAFETY: resolve current index of the retained match before removal.
        let at = unsafe { index_of_item(receiver, objc::sel::get("indexOfItem:"), matched.0) };
        if menu_of(receiver) != original_menu.0 {
            return;
        }
        if at >= 0 {
            // SAFETY: the same button, at an index it currently has.
            unsafe { remove_item_at_index(receiver, sel, at) };
        }
    }
}

unsafe extern "C" fn item_array(receiver: Id, _sel: Sel) -> Id {
    send_get(menu_of(receiver), "itemArray")
}

unsafe extern "C" fn number_of_items(receiver: Id, _sel: Sel) -> isize {
    items(receiver).len() as isize
}

unsafe extern "C" fn item_at_index(receiver: Id, _sel: Sel, index: isize) -> Id {
    usize::try_from(index)
        .ok()
        .and_then(|at| items(receiver).get(at).map(|h| h.0))
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn item_title_at_index(receiver: Id, sel: Sel, index: isize) -> Id {
    // SAFETY: the same button.
    let item = unsafe { item_at_index(receiver, sel, index) };
    autoreleased(&title_of(item))
}

unsafe extern "C" fn item_titles(receiver: Id, _sel: Sel) -> Id {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return std::ptr::null_mut();
    };
    let titles: Vec<Id> = items(receiver)
        .iter()
        .map(|item| foundation::string::from_str(&title_of(item.0)))
        .collect();
    let values: Vec<*const std::ffi::c_void> = titles.iter().map(|t| *t as *const _).collect();
    let array = corefoundation::collections::new_array(
        &values,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    titles.into_iter().for_each(objc::arc::release);
    // SAFETY: a fresh array.
    unsafe { corefoundation::api::CFAutorelease(array) as Id }
}

unsafe extern "C" fn last_item(receiver: Id, _sel: Sel) -> Id {
    items(receiver).last().map_or(std::ptr::null_mut(), |h| h.0)
}

unsafe extern "C" fn item_with_title(receiver: Id, _sel: Sel, title: Id) -> Id {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return std::ptr::null_mut();
    };
    let _held_title = Retained::new(title);
    let text = title_of_string(title);
    let Some(matched) = items(receiver)
        .into_iter()
        .find(|item| title_of(item.0) == text)
    else {
        return std::ptr::null_mut();
    };
    // Revalidate that `matched` is still in the menu after overridable `-title`
    // and transfer ownership to autorelease so the caller never receives a
    // dangling pointer.
    if items(receiver).iter().any(|item| item.0 == matched.0) {
        matched.into_autoreleased()
    } else {
        std::ptr::null_mut()
    }
}

unsafe extern "C" fn index_of_item_with_title(receiver: Id, _sel: Sel, title: Id) -> isize {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return -1;
    };
    let _held_title = Retained::new(title);
    let text = title_of_string(title);
    let Some(matched) = items(receiver)
        .into_iter()
        .find(|item| title_of(item.0) == text)
    else {
        return -1;
    };
    // Resolve the matched item's current index after `-title` callbacks.
    // SAFETY: the same button and retained item.
    unsafe { index_of_item(receiver, objc::sel::get("indexOfItem:"), matched.0) }
}

unsafe extern "C" fn index_of_item(receiver: Id, _sel: Sel, item: Id) -> isize {
    items(receiver)
        .iter()
        .position(|candidate| candidate.0 == item)
        .map_or(-1, |at| at as isize)
}

fn tag_of(item: Id) -> isize {
    let Some(held_item) = Retained::new(item) else {
        return 0;
    };
    // SAFETY: `-tag` is `NSInteger (id, SEL)` on a menu item.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> isize = std::mem::transmute(objc::msg::entry());
        f(held_item.0, objc::sel::get("tag"))
    })
}

unsafe extern "C" fn index_of_item_with_tag(receiver: Id, _sel: Sel, tag: isize) -> isize {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return -1;
    };
    let Some(matched) = items(receiver)
        .into_iter()
        .find(|item| tag_of(item.0) == tag)
    else {
        return -1;
    };
    // Resolve the matched item's current index after `-tag` callbacks.
    // SAFETY: the same button and retained item.
    unsafe { index_of_item(receiver, objc::sel::get("indexOfItem:"), matched.0) }
}

unsafe extern "C" fn select_item_at_index(receiver: Id, _sel: Sel, index: isize) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let count = items(receiver).len() as isize;
    select(
        receiver,
        if (0..count).contains(&index) {
            index
        } else {
            -1
        },
    );
}

unsafe extern "C" fn select_item(receiver: Id, sel: Sel, item: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_item = Retained::new(item);
    // SAFETY: the same button.
    let index = unsafe { index_of_item(receiver, sel, item) };
    // SAFETY: as above.
    unsafe { select_item_at_index(receiver, sel, index) };
}

/// `-selectItemWithTitle:`: nothing selected when no item has that title.
unsafe extern "C" fn select_item_with_title(receiver: Id, sel: Sel, title: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_title = Retained::new(title);
    // SAFETY: the same button.
    let index = unsafe { index_of_item_with_title(receiver, sel, title) };
    // SAFETY: as above.
    unsafe { select_item_at_index(receiver, sel, index) };
}

unsafe extern "C" fn select_item_with_tag(receiver: Id, sel: Sel, tag: isize) -> u8 {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return 0;
    };
    // SAFETY: the same button.
    let index = unsafe { index_of_item_with_tag(receiver, sel, tag) };
    if index < 0 {
        return 0;
    }
    // SAFETY: as above.
    unsafe { select_item_at_index(receiver, sel, index) };
    1
}

unsafe extern "C" fn selected_item_method(receiver: Id, _sel: Sel) -> Id {
    selected_item(receiver)
}

unsafe extern "C" fn index_of_selected_item(receiver: Id, _sel: Sel) -> isize {
    let selected = state(receiver).selected;
    let count = items(receiver).len() as isize;
    if (0..count).contains(&selected) {
        selected
    } else {
        -1
    }
}

unsafe extern "C" fn title_of_selected_item(receiver: Id, _sel: Sel) -> Id {
    let item = selected_item(receiver);
    match item.is_null() {
        true => std::ptr::null_mut(),
        false => autoreleased(&title_of(item)),
    }
}

unsafe extern "C" fn selected_tag(receiver: Id, _sel: Sel) -> isize {
    let item = selected_item(receiver);
    match item.is_null() {
        true => -1,
        false => tag_of(item),
    }
}

/// `-title`: the selected item's, or the first item's for a pull-down, whose
/// first item is its title.
unsafe extern "C" fn title(receiver: Id, _sel: Sel) -> Id {
    let item = match state(receiver).pulls_down {
        true => items(receiver)
            .first()
            .map_or(std::ptr::null_mut(), |h| h.0),
        false => selected_item(receiver),
    };
    autoreleased(&title_of(item))
}

/// `-setTitle:`: selects the item of that title, adding one when there is
/// none, as AppKit does for a pop-up that is not a pull-down.
unsafe extern "C" fn set_title(receiver: Id, sel: Sel, title: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_title = Retained::new(title);
    // SAFETY: the same button.
    if unsafe { index_of_item_with_title(receiver, sel, title) } < 0 {
        // SAFETY: as above.
        unsafe { add_item_with_title(receiver, sel, title) };
    }
    // SAFETY: as above.
    unsafe { select_item_with_title(receiver, sel, title) };
}

unsafe extern "C" fn set_autoenables_items(receiver: Id, _sel: Sel, on: u8) {
    // SAFETY: `-setAutoenablesItems:` is `void (id, SEL, BOOL)` on a menu.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, u8) = std::mem::transmute(objc::msg::entry());
        f(
            menu_of(receiver),
            objc::sel::get("setAutoenablesItems:"),
            on,
        );
    }
}

unsafe extern "C" fn autoenables_items(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: `-autoenablesItems` is `BOOL (id, SEL)` on a menu.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
        f(menu_of(receiver), objc::sel::get("autoenablesItems"))
    }
}

unsafe extern "C" fn synchronize_title(receiver: Id, _sel: Sel) {
    crate::backing::needs_display(receiver);
}

/// `-preferredEdge`, which AppKit answers from the button's cell.
unsafe extern "C" fn preferred_edge(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: `-preferredEdge` is `NSRectEdge (id, SEL)` on a pop-up cell.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
        f(
            crate::cell::cell_of(receiver),
            objc::sel::get("preferredEdge"),
        )
    }
}

/// `-setPreferredEdge:`, which AppKit hands to the button's cell.
unsafe extern "C" fn set_preferred_edge(receiver: Id, _sel: Sel, edge: usize) {
    // SAFETY: `-setPreferredEdge:` is `void (id, SEL, NSRectEdge)` on a pop-up cell.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, usize) = std::mem::transmute(objc::msg::entry());
        f(
            crate::cell::cell_of(receiver),
            objc::sel::get("setPreferredEdge:"),
            edge,
        );
    }
}

fn autoreleased(text: &str) -> Id {
    objc::arc::autorelease(foundation::string::from_str(text))
}

/// Holds one live reference across notifications and guest callbacks.
///
/// A synchronous post drops the sender it retained when delivery ends, so an
/// observer can release the last external reference mid-operation.
struct Retained(Id);

impl Retained {
    fn new(object: Id) -> Option<Self> {
        if object.is_null() {
            return None;
        }
        // SAFETY: `object` is a live or deallocating object from this crate.
        unsafe { objc::arc::retain_if_alive(object) }.map(Self)
    }

    fn into_autoreleased(self) -> Id {
        let ptr = self.0;
        std::mem::forget(self);
        objc::arc::autorelease(ptr)
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

/// `-mouseDown:`: the cell attaches the menu under the button.
unsafe extern "C" fn mouse_down(receiver: Id, _sel: Sel, _event: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    if !crate::controls::is_enabled(receiver) {
        return;
    }
    let cell = crate::cell::cell_of(receiver);
    let Some(_held_cell) = Retained::new(cell) else {
        return;
    };
    let bounds = view::bounds_of(receiver);
    // SAFETY: `-attachPopUpWithFrame:inView:` is `void (id, SEL, NSRect, id)`
    // on a pop-up cell.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRect, Id) = std::mem::transmute(objc::msg::entry());
        f(
            cell,
            objc::sel::get("attachPopUpWithFrame:inView:"),
            bounds,
            receiver,
        );
    });
}

/// `-[NSPopUpButtonCell attachPopUpWithFrame:inView:]`: the menu, open under
/// `frame` of `view` with the selected item checked, after the will-pop-up
/// notifications. Choosing an item is left to the menu tracker.
unsafe extern "C" fn attach_pop_up(cell: Id, _sel: Sel, frame: NSRect, view: Id) {
    let Some(_held_cell) = Retained::new(cell) else {
        return;
    };
    let button = crate::cell::control_of(cell);
    let Some(_held_button) = Retained::new(button) else {
        return;
    };
    let _held_view = if view.is_null() {
        None
    } else {
        let Some(held) = Retained::new(view) else {
            return;
        };
        Some(held)
    };
    foundation::notification::post(CELL_WILL_POP_UP, cell, std::ptr::null_mut());
    // A standalone cell's control is this crate's own, which no program sees.
    if !crate::cell::is_standalone(cell) {
        foundation::notification::post(WILL_POP_UP, button, std::ptr::null_mut());
    }
    // SAFETY: a view of this crate's, or nil.
    let window = unsafe { view::window_of(view) };
    let Some(_held_window) = Retained::new(window) else {
        return;
    };
    let in_window = view::convert_rect(frame, view, std::ptr::null_mut());
    let Some(on_surface) = crate::window::rect_to_surface(window, in_window) else {
        return;
    };
    let menu = state(button).menu as Id;
    let _held_menu = if menu.is_null() {
        None
    } else {
        let Some(held) = Retained::new(menu) else {
            return;
        };
        Some(held)
    };
    let below = on_surface.origin.y + on_surface.size.height;
    crate::decor::pop_up(
        window,
        menu,
        on_surface.origin.x as f32,
        below as f32,
        button,
    );
}

/// `-[NSPopUpButtonCell dismissPopUp]`: close the menu if it is open.
unsafe extern "C" fn dismiss_pop_up(cell: Id, _sel: Sel) {
    let button = crate::cell::control_of(cell);
    if !button.is_null() && !crate::decor::cancel_tracking_for_chooser(button) {
        crate::decor::cancel_tracking(menu_of(button));
    }
}

/// `-[NSPopUpButtonCell performClickWithFrame:inView:]`: the menu, attached
/// as a click attaches it, and tracked until it closes, as AppKit returns
/// only then.
unsafe extern "C" fn perform_click_with_frame(cell: Id, _sel: Sel, frame: NSRect, view: Id) {
    let Some(_held_cell) = Retained::new(cell) else {
        return;
    };
    let button = crate::cell::control_of(cell);
    let Some(_held_button) = Retained::new(button) else {
        return;
    };
    if !crate::controls::is_enabled(button) {
        return;
    }
    let _held_view = if view.is_null() {
        None
    } else {
        let Some(held) = Retained::new(view) else {
            return;
        };
        Some(held)
    };
    // SAFETY: `-attachPopUpWithFrame:inView:` is `void (id, SEL, NSRect, id)`
    // on a pop-up cell.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRect, Id) = std::mem::transmute(objc::msg::entry());
        f(
            cell,
            objc::sel::get("attachPopUpWithFrame:inView:"),
            frame,
            view,
        );
    });
    crate::decor::run_while_chooser_open(button);
}

/// An item of `button`'s menu was chosen in the tracker: select it, then send
/// the item's action, or the button's when the item has none.
pub(crate) fn chose(button: Id, item: Id) {
    let Some(_held_button) = Retained::new(button) else {
        return;
    };
    let Some(_held_item) = Retained::new(item) else {
        return;
    };
    let Some(current_menu) = Retained::new(menu_of(button)) else {
        return;
    };
    // Verify `item` still belongs to `button`'s current menu (including any
    // descendant submenu) so a replacement installed during `menuDidClose:`
    // cannot have its selection cleared by a stale choice.
    if !crate::menu::item_in_menu_hierarchy(current_menu.0, item) {
        return;
    }
    // SAFETY: the button the tracker was opened for, and an item in its menu hierarchy.
    let index = unsafe { index_of_item(button, objc::sel::get("indexOfItem:"), item) };
    // Revalidate membership after overridable `-itemArray` lookup in `index_of_item`.
    if menu_of(button) != current_menu.0
        || !crate::menu::item_in_menu_hierarchy(current_menu.0, item)
    {
        return;
    }
    if index >= 0 && !state(button).pulls_down {
        select(button, index);
    }
    // SAFETY: `-action` is `SEL (id, SEL)` on a retained item.
    let has_action = darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> Sel = std::mem::transmute(objc::msg::entry());
        !f(item, objc::sel::get("action")).is_null()
    });
    match has_action {
        true => crate::menu::perform(item),
        // SAFETY: `-performClick:` is `void (id, SEL, id)` on a button.
        false => crate::controls::send_action(button),
    }
}

/// `-intrinsicContentSize`: wide enough for the widest item's title and the
/// arrows, as tall as AppKit's pop-up bezel at the control's size.
unsafe extern "C" fn intrinsic_content_size(receiver: Id, _sel: Sel) -> NSSize {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return NSSize {
            width: -1.0,
            height: 20.0,
        };
    };
    let responds = |sel: &str| {
        // SAFETY: a live object.
        unsafe { objc::object::class_of(receiver) }
            .is_some_and(|c| c.method(objc::sel::get(sel)).is_some())
    };
    let control_size = match responds("controlSize") {
        // SAFETY: `NSControlSize (id, SEL)`.
        true => unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
            f(receiver, objc::sel::get("controlSize"))
        },
        false => 0,
    };
    // `NSControlSizeRegular`, `Small` and `Mini`.
    let height = match control_size {
        1 => 17.0,
        2 => 14.0,
        _ => 20.0,
    };
    let Some((font, size)) = crate::label::chrome_font(send_get(receiver, "font")) else {
        return NSSize {
            width: -1.0,
            height,
        };
    };
    let titles: Vec<String> = match state(receiver).pulls_down {
        true => items(receiver)
            .first()
            .map(|i| title_of(i.0))
            .into_iter()
            .collect(),
        false => items(receiver).iter().map(|i| title_of(i.0)).collect(),
    };
    let widest = titles
        .iter()
        .map(|t| font.measure(t, size as f32))
        .fold(0.0f32, f32::max);
    // The title's inset, the arrows, and the gap before them; see `draw_rect`.
    NSSize {
        width: (f64::from(widest) + 8.0 + 16.0 + 12.0).ceil(),
        height,
    }
}

/// The bezel, the selected item's title, and the arrows that say this button
/// opens a menu.
unsafe extern "C" fn draw_rect(receiver: Id, _sel: Sel, _dirty: NSRect) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let bounds = view::bounds_of(receiver);
    let density = crate::backing::focus_density();
    let width = (bounds.size.width * density).ceil() as usize;
    let height = (bounds.size.height * density).ceil() as usize;
    if width == 0 || height == 0 {
        return;
    }
    let mut pixels = vec![0u8; width * height * 4];
    let mut canvas = chrome::Canvas::new(&mut pixels, width, height, width * 4, density as f32);
    let (w, h) = (bounds.size.width as f32, bounds.size.height as f32);
    // A borderless pop-up is its title and arrows on whatever is behind it,
    // in the appearance's label colour.
    // SAFETY: `-isBordered` is `BOOL (id, SEL)`.
    let bordered = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get("isBordered")) != 0
    };
    if bordered {
        canvas.fill_rounded_rect(
            chrome::Rect::new(1.0, 1.0, w - 2.0, h - 3.0),
            4.0,
            chrome::Color::rgba(255, 255, 255, 1.0),
        );
        canvas.stroke_rounded_rect(
            chrome::Rect::new(1.5, 1.5, w - 3.0, h - 4.0),
            4.0,
            1.0,
            chrome::Color::rgba(0, 0, 0, 0.3),
        );
    }
    let ink = match !bordered && crate::appearance::is_dark() {
        true => 255,
        false => 0,
    };
    let enabled = crate::controls::is_enabled(receiver);
    let alpha = if enabled { 0.85 } else { 0.35 };
    let font: Option<(Arc<chrome::Font>, f64)> =
        crate::label::chrome_font(send_get(receiver, "font"));
    if let Some((font, size)) = font {
        let size = size as f32;
        let arrows = 16.0;
        let held_item = match state(receiver).pulls_down {
            true => items(receiver).into_iter().next(),
            false => Retained::new(selected_item(receiver)),
        };
        let title = held_item
            .as_ref()
            .map_or_else(String::new, |h| title_of(h.0));
        let line = font.truncate(&title, size, (w - 12.0 - arrows).max(0.0));
        let baseline = font.centered_baseline(size, 0.0, h - 1.0);
        let color = chrome::Color::rgba(ink, ink, ink, alpha);
        canvas.draw_text(&line, &font, size, chrome::Point::new(8.0, baseline), color);
        let glyph = if state(receiver).pulls_down {
            "\u{25BE}"
        } else {
            "\u{2195}"
        };
        let advance = font.measure(glyph, size);
        canvas.draw_text(
            glyph,
            &font,
            size,
            chrome::Point::new(w - 6.0 - advance, baseline),
            color,
        );
    }
    crate::backing::draw_image(
        &pixels,
        width,
        height,
        bounds.size,
        bounds,
        NSRect {
            origin: NSPoint::default(),
            size: bounds.size,
        },
        // Source-over.
        2,
        1.0,
        true,
    );
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSPopUpButton").expect("declared in crate::classes");
    methods!(class, {
        "initWithFrame:pullsDown:" => init_with_frame_pulls_down,
            c"@52@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16c48";
        "setPullsDown:" => set_pulls_down, c"v20@0:8c16";
        "pullsDown" => pulls_down, c"c16@0:8";
        "menu" => menu, c"@16@0:8";
        "setMenu:" => set_menu, c"v24@0:8@16";
        "addItemWithTitle:" => add_item_with_title, c"v24@0:8@16";
        "addItemsWithTitles:" => add_items_with_titles, c"v24@0:8@16";
        "insertItemWithTitle:atIndex:" => insert_item_with_title, c"v32@0:8@16q24";
        "removeAllItems" => remove_all_items, c"v16@0:8";
        "removeItemAtIndex:" => remove_item_at_index, c"v24@0:8q16";
        "removeItemWithTitle:" => remove_item_with_title, c"v24@0:8@16";
        "itemArray" => item_array, c"@16@0:8";
        "numberOfItems" => number_of_items, c"q16@0:8";
        "itemAtIndex:" => item_at_index, c"@24@0:8q16";
        "itemTitleAtIndex:" => item_title_at_index, c"@24@0:8q16";
        "itemTitles" => item_titles, c"@16@0:8";
        "lastItem" => last_item, c"@16@0:8";
        "itemWithTitle:" => item_with_title, c"@24@0:8@16";
        "indexOfItemWithTitle:" => index_of_item_with_title, c"q24@0:8@16";
        "indexOfItem:" => index_of_item, c"q24@0:8@16";
        "indexOfItemWithTag:" => index_of_item_with_tag, c"q24@0:8q16";
        "selectItem:" => select_item, c"v24@0:8@16";
        "selectItemAtIndex:" => select_item_at_index, c"v24@0:8q16";
        "selectItemWithTitle:" => select_item_with_title, c"v24@0:8@16";
        "selectItemWithTag:" => select_item_with_tag, c"c24@0:8q16";
        "selectedItem" => selected_item_method, c"@16@0:8";
        "indexOfSelectedItem" => index_of_selected_item, c"q16@0:8";
        "titleOfSelectedItem" => title_of_selected_item, c"@16@0:8";
        "selectedTag" => selected_tag, c"q16@0:8";
        "title" => title, c"@16@0:8";
        "setTitle:" => set_title, c"v24@0:8@16";
        "stringValue" => title_of_selected_item, c"@16@0:8";
        "setAutoenablesItems:" => set_autoenables_items, c"v20@0:8c16";
        "autoenablesItems" => autoenables_items, c"c16@0:8";
        "synchronizeTitleAndSelectedItem" => synchronize_title, c"v16@0:8";
        "preferredEdge" => preferred_edge, c"Q16@0:8";
        "setPreferredEdge:" => set_preferred_edge, c"v24@0:8Q16";
        "mouseDown:" => mouse_down, c"v24@0:8@16";
        "drawRect:" => draw_rect, c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
        "intrinsicContentSize" => intrinsic_content_size, c"{CGSize=dd}16@0:8";
    });
    let cell = objc::class::lookup(c"NSPopUpButtonCell").expect("declared in crate::classes");
    methods!(cell, {
        "attachPopUpWithFrame:inView:" => attach_pop_up,
            c"v56@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16@48";
        "dismissPopUp" => dismiss_pop_up, c"v16@0:8";
        "performClickWithFrame:inView:" => perform_click_with_frame,
            c"v56@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16@48";
    });
}

#[cfg(test)]
mod tests {
    use objc::object::Id;
    use objc::sel::Sel;

    unsafe fn send(receiver: Id, selector: &str) -> usize {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
            f(receiver, objc::sel::get(selector))
        }
    }

    unsafe fn send_word(receiver: Id, selector: &str, value: usize) {
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, usize) = std::mem::transmute(objc::msg::entry());
            f(receiver, objc::sel::get(selector), value)
        }
    }

    #[test]
    fn a_pop_up_button_keeps_its_preferred_edge_in_its_cell() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSPopUpButton").expect("NSPopUpButton");
        // SAFETY: a fresh button and `-init`.
        let button = unsafe { send(objc::object::create_instance(class, 0), "init") } as Id;
        // SAFETY: `NSRectEdge` is word-sized; `-cell` answers an object.
        unsafe {
            let cell = send(button, "cell") as Id;
            // NSMaxXEdge.
            send_word(button, "setPreferredEdge:", 2);
            assert_eq!(send(cell, "preferredEdge"), 2);
            // NSMinXEdge.
            send_word(cell, "setPreferredEdge:", 0);
            assert_eq!(send(button, "preferredEdge"), 0);
        }
        objc::arc::release(button);
    }

    /// What [`heard`] recorded, as `(name, object)`.
    static HEARD: std::sync::Mutex<Vec<(String, usize)>> = std::sync::Mutex::new(Vec::new());

    unsafe extern "C" fn heard(_receiver: Id, _sel: Sel, notification: Id) {
        // SAFETY: a posted notification.
        let (name, object) = unsafe { (send(notification, "name"), send(notification, "object")) };
        let name = super::title_of_string(name as Id);
        HEARD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push((name, object));
    }

    fn observe(name: &str) {
        let class = corefoundation::base::register(
            c"RosemaryTestPopUpObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(class, {
            "heard:" => heard, c"v24@0:8@16";
        });
        let observer = objc::object::create_instance(class, 0);
        let name = foundation::string::from_str(name);
        // SAFETY: `-addObserver:selector:name:object:` is
        // `void (id, SEL, id, SEL, id, id)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                foundation::notification::default_center_object(),
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("heard:"),
                name,
                std::ptr::null_mut(),
            );
        }
        objc::arc::release(name);
    }

    #[test]
    fn attaching_a_standalone_cell_posts_only_the_cell_notification() {
        crate::bootstrap();
        observe(super::CELL_WILL_POP_UP);
        observe(super::WILL_POP_UP);
        let class = objc::class::lookup(c"NSPopUpButtonCell").expect("NSPopUpButtonCell");
        // SAFETY: a fresh cell and `-init`.
        let cell = unsafe { send(objc::object::create_instance(class, 0), "init") } as Id;
        // SAFETY: `void (id, SEL, NSRect, id)`; no view, so no menu opens.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, foundation::geometry::NSRect, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                cell,
                objc::sel::get("attachPopUpWithFrame:inView:"),
                foundation::geometry::NSRect::default(),
                std::ptr::null_mut(),
            );
        }
        let control = crate::cell::control_of(cell) as usize;
        let heard: Vec<_> = HEARD
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, object)| [cell as usize, control].contains(object))
            .cloned()
            .collect();
        assert_eq!(heard, [(super::CELL_WILL_POP_UP.to_owned(), cell as usize)]);
        objc::arc::release(cell);
    }

    fn pop_up_with_items(titles: &[&str]) -> Id {
        let class = objc::class::lookup(c"NSPopUpButton").expect("NSPopUpButton");
        // SAFETY: a fresh button and `-init`.
        let button = unsafe { send(objc::object::create_instance(class, 0), "init") } as Id;
        for title in titles {
            let title = foundation::string::from_str(title);
            // SAFETY: `-addItemWithTitle:` takes one string.
            unsafe { send_word(button, "addItemWithTitle:", title as usize) };
            objc::arc::release(title);
        }
        button
    }

    /// Each item's `-state`, in order.
    fn item_states(button: Id) -> Vec<usize> {
        super::items(button)
            .into_iter()
            // SAFETY: `-state` is `NSControlStateValue (id, SEL)` on an item.
            .map(|item| unsafe { send(item.0, "state") })
            .collect()
    }

    #[test]
    fn selecting_an_item_moves_the_on_state_to_it() {
        crate::bootstrap();
        let button = pop_up_with_items(&["One", "Two", "Three"]);
        // SAFETY: `-altersStateOfSelectedItem` is `BOOL (id, SEL)`.
        let cell = unsafe { send(button, "cell") } as Id;
        assert_eq!(unsafe { send(cell, "altersStateOfSelectedItem") } as u8, 1);
        assert_eq!(item_states(button), [1, 0, 0]);
        // SAFETY: `-selectItemAtIndex:` takes an NSInteger.
        unsafe { send_word(button, "selectItemAtIndex:", 2) };
        assert_eq!(item_states(button), [0, 0, 1]);
        objc::arc::release(button);
    }

    #[test]
    fn a_cell_that_does_not_alter_state_leaves_item_states_alone() {
        crate::bootstrap();
        let button = pop_up_with_items(&[]);
        // SAFETY: `-setAltersStateOfSelectedItem:` takes a BOOL.
        unsafe {
            let cell = send(button, "cell") as Id;
            send_word(cell, "setAltersStateOfSelectedItem:", 0);
            assert_eq!(send(cell, "altersStateOfSelectedItem") as u8, 0);
        }
        for title in ["One", "Two"] {
            let title = foundation::string::from_str(title);
            // SAFETY: `-addItemWithTitle:` takes one string.
            unsafe { send_word(button, "addItemWithTitle:", title as usize) };
            objc::arc::release(title);
        }
        // SAFETY: `-selectItemAtIndex:` takes an NSInteger.
        unsafe { send_word(button, "selectItemAtIndex:", 1) };
        assert_eq!(item_states(button), [0, 0]);
        objc::arc::release(button);
    }

    #[test]
    fn performing_a_click_on_a_cell_without_a_window_returns() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSPopUpButtonCell").expect("NSPopUpButtonCell");
        // SAFETY: a fresh cell and `-init`.
        let cell = unsafe { send(objc::object::create_instance(class, 0), "init") } as Id;
        // SAFETY: `void (id, SEL, NSRect, id)`; no view, so no menu opens and
        // nothing is tracked.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, foundation::geometry::NSRect, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                cell,
                objc::sel::get("performClickWithFrame:inView:"),
                foundation::geometry::NSRect::default(),
                std::ptr::null_mut(),
            );
        }
        objc::arc::release(cell);
    }

    static POPUP_LIFETIME_BUTTON: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static POPUP_LIFETIME_BUTTON_WEAK: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static POPUP_LIFETIME_CELL_WEAK: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static POPUP_LIFETIME_EVENTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    static POPUP_LIFETIME_DEAD_OBSERVATIONS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn popup_lifetime_observer(_receiver: Id, _sel: Sel, notification: Id) {
        use std::sync::atomic::Ordering;
        // SAFETY: `notification` is an `NSNotification` answering `-name`.
        let name = super::title_of_string(unsafe { send(notification, "name") } as Id);
        POPUP_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name);
        for slot_addr in [
            POPUP_LIFETIME_BUTTON_WEAK.load(Ordering::SeqCst),
            POPUP_LIFETIME_CELL_WEAK.load(Ordering::SeqCst),
        ] {
            let slot = slot_addr as *mut Id;
            if !slot.is_null() && objc::arc::weak_address(slot).is_null() {
                POPUP_LIFETIME_DEAD_OBSERVATIONS.fetch_add(1, Ordering::SeqCst);
            }
        }
        let button = POPUP_LIFETIME_BUTTON.swap(0, Ordering::SeqCst) as Id;
        if !button.is_null() {
            objc::arc::release(button);
        }
    }

    /// An observer releasing the last external reference to the pop-up button
    /// during `NSPopUpButtonCellWillPopUpNotification` must not free the cell,
    /// button, or view before `NSPopUpButtonWillPopUpNotification` and the rest
    /// of `attachPopUpWithFrame:inView:` finish.
    #[test]
    fn attach_pop_up_keeps_button_and_cell_alive_when_first_observer_releases_them() {
        use std::sync::atomic::Ordering;
        crate::bootstrap();
        POPUP_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        POPUP_LIFETIME_DEAD_OBSERVATIONS.store(0, Ordering::SeqCst);

        let button = pop_up_with_items(&["One"]);
        // SAFETY: `-cell` answers the button's owned `NSPopUpButtonCell`.
        let cell = unsafe { send(button, "cell") } as Id;
        let button_weak = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        let cell_weak = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        objc::arc::init_weak(button_weak, button);
        objc::arc::init_weak(cell_weak, cell);
        POPUP_LIFETIME_BUTTON_WEAK.store(button_weak as usize, Ordering::SeqCst);
        POPUP_LIFETIME_CELL_WEAK.store(cell_weak as usize, Ordering::SeqCst);
        POPUP_LIFETIME_BUTTON.store(button as usize, Ordering::SeqCst);

        let observer_class = corefoundation::base::register(
            c"RosemaryPopUpLifetimeObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(observer_class, {
            "popupLifetimeObserver:" => popup_lifetime_observer, c"v24@0:8@16";
        });
        let observer = objc::object::create_instance(observer_class, 0);
        let center = foundation::notification::default_center_object();
        let cell_name = foundation::string::from_str(super::CELL_WILL_POP_UP);
        let button_name = foundation::string::from_str(super::WILL_POP_UP);

        // SAFETY: `-addObserver:selector:name:object:` and
        // `-attachPopUpWithFrame:inView:` match their AppKit/Foundation types.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("popupLifetimeObserver:"),
                cell_name,
                cell,
            );
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("popupLifetimeObserver:"),
                button_name,
                button,
            );

            let attach: unsafe extern "C" fn(Id, Sel, foundation::geometry::NSRect, Id) =
                std::mem::transmute(objc::msg::entry());
            attach(
                cell,
                objc::sel::get("attachPopUpWithFrame:inView:"),
                foundation::geometry::NSRect::default(),
                button,
            );
        }

        assert_eq!(
            *POPUP_LIFETIME_EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            vec![
                super::CELL_WILL_POP_UP.to_owned(),
                super::WILL_POP_UP.to_owned()
            ]
        );
        assert_eq!(POPUP_LIFETIME_DEAD_OBSERVATIONS.load(Ordering::SeqCst), 0);
        assert!(
            objc::arc::weak_address(button_weak).is_null(),
            "button is freed once attachPopUpWithFrame:inView: returns"
        );
        assert!(
            objc::arc::weak_address(cell_weak).is_null(),
            "cell is freed once attachPopUpWithFrame:inView: returns"
        );

        // SAFETY: remove observer and free test weak slots and helper objects.
        unsafe {
            let remove: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            remove(center, objc::sel::get("removeObserver:"), observer);
            objc::arc::destroy_weak(button_weak);
            objc::arc::destroy_weak(cell_weak);
            drop(Box::from_raw(button_weak));
            drop(Box::from_raw(cell_weak));
            objc::arc::release(observer);
            objc::arc::release(cell_name);
            objc::arc::release(button_name);
        }
    }

    /// If the previous item's `-setState:` override replaces the popup menu's
    /// items and drops the only external reference to the newly selected item,
    /// `select` must keep it alive across the call and skip turning it on once
    /// it is no longer the selected item.
    #[test]
    fn select_revalidates_new_item_when_old_set_state_replaces_menu() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static TARGET_MENU: AtomicUsize = AtomicUsize::new(0);
        static NEW_ITEM_WEAK: AtomicUsize = AtomicUsize::new(0);
        static NEW_ITEM_ALIVE_DURING_OLD_SET_STATE: AtomicUsize = AtomicUsize::new(0);
        static NEW_ITEM_STATE_CALLS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn replacing_set_state(_receiver: Id, _sel: Sel, _state: isize) {
            let menu = TARGET_MENU.swap(0, Ordering::SeqCst) as Id;
            if !menu.is_null() {
                // SAFETY: `-setItemArray:` is `void (id, SEL, id)`.
                unsafe {
                    let f: unsafe extern "C" fn(Id, Sel, Id) =
                        std::mem::transmute(objc::msg::entry());
                    f(menu, objc::sel::get("setItemArray:"), std::ptr::null_mut());
                }
            }
            let weak = NEW_ITEM_WEAK.load(Ordering::SeqCst) as *mut Id;
            if !weak.is_null() && !objc::arc::weak_address(weak).is_null() {
                NEW_ITEM_ALIVE_DURING_OLD_SET_STATE.fetch_add(1, Ordering::SeqCst);
            }
        }

        unsafe extern "C" fn counting_set_state(_receiver: Id, _sel: Sel, _state: isize) {
            NEW_ITEM_STATE_CALLS.fetch_add(1, Ordering::SeqCst);
        }

        crate::bootstrap();
        NEW_ITEM_ALIVE_DURING_OLD_SET_STATE.store(0, Ordering::SeqCst);
        NEW_ITEM_STATE_CALLS.store(0, Ordering::SeqCst);

        let button = pop_up_with_items(&[]);
        // SAFETY: `-menu` returns the button's `NSMenu`.
        let menu = unsafe { send(button, "menu") } as Id;

        let item_base = objc::class::lookup(c"NSMenuItem").expect("NSMenuItem");
        let old_class =
            objc::class::allocate_pair(Some(item_base), c"RosemaryPopUpReplacingOldItem", 0)
                .expect("unique class");
        assert!(old_class.add_method(
            objc::sel::get("setState:"),
            replacing_set_state as objc::class::Imp,
            c"v24@0:8q16",
        ));
        objc::class::register_pair(old_class);

        let new_class =
            objc::class::allocate_pair(Some(item_base), c"RosemaryPopUpTrackedNewItem", 0)
                .expect("unique class");
        assert!(new_class.add_method(
            objc::sel::get("setState:"),
            counting_set_state as objc::class::Imp,
            c"v24@0:8q16",
        ));
        objc::class::register_pair(new_class);

        let old_item = objc::object::create_instance(old_class, 0);
        let new_item = objc::object::create_instance(new_class, 0);
        // SAFETY: `-addItem:` is `void (id, SEL, id)`.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            add(menu, objc::sel::get("addItem:"), old_item);
            add(menu, objc::sel::get("addItem:"), new_item);
        }
        // Only the menu owns `old_item` and `new_item` now.
        objc::arc::release(old_item);
        objc::arc::release(new_item);
        super::update(button, |popup| popup.selected = 0);

        let new_weak = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        objc::arc::init_weak(new_weak, new_item);
        NEW_ITEM_WEAK.store(new_weak as usize, Ordering::SeqCst);
        TARGET_MENU.store(menu as usize, Ordering::SeqCst);

        let pool = objc::arc::pool_push();
        super::chose(button, new_item);
        objc::arc::pool_pop(pool);

        assert_eq!(
            NEW_ITEM_ALIVE_DURING_OLD_SET_STATE.load(Ordering::SeqCst),
            1,
            "select must hold new item alive even if old -setState: clears the menu"
        );
        assert_eq!(
            NEW_ITEM_STATE_CALLS.load(Ordering::SeqCst),
            0,
            "removed new item must not receive -setState: after revalidation fails"
        );
        // SAFETY: `-indexOfSelectedItem` is `NSInteger (id, SEL)`.
        assert_eq!(
            unsafe { send(button, "indexOfSelectedItem") as isize },
            -1,
            "emptying the menu during selection must reconcile indexOfSelectedItem to -1"
        );
        assert!(
            objc::arc::weak_address(new_weak).is_null(),
            "new item frees cleanly once chose drops its guard"
        );

        // Partial menu shrink: `[A, B, C]` selecting C while A's `-setState:0`
        // removes C must clamp selection to surviving B (index 1) and check B.
        let button2 = pop_up_with_items(&[]);
        // SAFETY: `-menu` returns the button's `NSMenu`.
        let menu2 = unsafe { send(button2, "menu") } as Id;
        static SHRINK_MENU: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn shrink_set_state(_receiver: Id, _sel: Sel, _state: isize) {
            let m = SHRINK_MENU.swap(0, Ordering::SeqCst) as Id;
            if !m.is_null() {
                // Remove item C at index 2.
                unsafe {
                    let f: unsafe extern "C" fn(Id, Sel, isize) =
                        std::mem::transmute(objc::msg::entry());
                    f(m, objc::sel::get("removeItemAtIndex:"), 2);
                }
            }
        }
        let shrink_class =
            objc::class::allocate_pair(Some(item_base), c"RosemaryPopUpShrinkingOldItem", 0)
                .expect("unique class");
        assert!(shrink_class.add_method(
            objc::sel::get("setState:"),
            shrink_set_state as objc::class::Imp,
            c"v24@0:8q16",
        ));
        objc::class::register_pair(shrink_class);
        let item_a = objc::object::create_instance(shrink_class, 0);
        let item_b = objc::object::create_instance(item_base, 0);
        let item_c = objc::object::create_instance(item_base, 0);
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            add(menu2, objc::sel::get("addItem:"), item_a);
            add(menu2, objc::sel::get("addItem:"), item_b);
            add(menu2, objc::sel::get("addItem:"), item_c);
        }
        objc::arc::release(item_a);
        objc::arc::release(item_b);
        objc::arc::release(item_c);
        super::update(button2, |popup| popup.selected = 0);
        SHRINK_MENU.store(menu2 as usize, Ordering::SeqCst);
        super::select(button2, 2);
        unsafe {
            assert_eq!(send(button2, "indexOfSelectedItem") as isize, 1);
            assert_eq!(send(item_b, "state"), 1);
        }
        objc::arc::release(button2);

        NEW_ITEM_WEAK.store(0, Ordering::SeqCst);
        // SAFETY: destroy test weak slot and release button.
        unsafe {
            objc::arc::destroy_weak(new_weak);
            drop(Box::from_raw(new_weak));
            objc::arc::release(button);
        }
    }
}
