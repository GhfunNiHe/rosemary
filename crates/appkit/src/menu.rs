use std::ffi::c_void;
use std::ptr;

use foundation::geometry::NSPoint;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::props::{self, properties};

#[repr(C)]
pub struct Menu {
    isa: *const c_void,
    title: Id,
    /// A mutable `NSArray` of items, made on first use.
    items: Id,
    /// `-autoenablesItems`, inverted so that a fresh menu's zero is AppKit's
    /// `YES`.
    no_autoenable: usize,
}

#[repr(C)]
pub struct MenuItem {
    isa: *const c_void,
    title: Id,
    submenu: Id,
    key_equivalent: Id,
    action: Sel,
    tag: isize,
    state: isize,
    enabled: usize,
    hidden: usize,
    /// Set only by `+separatorItem`. A separator is an ordinary item as far as
    /// this bookkeeping goes; what makes it one is that it answers
    /// `-isSeparatorItem`, which is how a caller walking a menu tells a divider
    /// from something it should read a title off.
    separator: usize,
    /// Kept rather than ignored, because a caller that sets a key equivalent's
    /// modifiers reads them back to build its own shortcut table.
    modifier_mask: usize,
    tool_tip: Id,
    image: Id,
    /// A custom view for the item. Kept, and not drawn: the item's title is
    /// shown in its place.
    view: Id,
    /// `-isAlternate`: shown only while its extra modifier is held, which a
    /// menu here never does, so an alternate is never shown.
    alternate: usize,
    indentation: isize,
    /// `-representedObject`, retained.
    represented: Id,
    /// `-allowsKeyEquivalentWhenHidden`.
    key_equivalent_when_hidden: usize,
    /// The inverse of `-allowsAutomaticKeyEquivalentLocalization`, so that a
    /// new item has the default YES. Kept and not acted on: key equivalents
    /// here are matched by character, with no keyboard-layout remapping to
    /// turn off.
    no_key_equivalent_localization: usize,
    no_key_equivalent_mirroring: usize,
}

pub const MENU_INSTANCE_SIZE: usize = size_of::<Menu>();
pub const ITEM_INSTANCE_SIZE: usize = size_of::<MenuItem>();

fn menu_of<'a>(receiver: Id) -> &'a mut Menu {
    // SAFETY: a menu of this crate's.
    unsafe { &mut *(receiver as *mut Menu) }
}

fn item_of<'a>(receiver: Id) -> &'a mut MenuItem {
    // SAFETY: a menu item of this crate's.
    unsafe { &mut *(receiver as *mut MenuItem) }
}

/// The item list, made on first use.
fn items_of(receiver: Id) -> &'static mut corefoundation::collections::ArrayContents {
    let menu = menu_of(receiver);
    if menu.items.is_null() {
        let array = corefoundation::collections::new_array(
            &[],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            true,
        );
        menu.items = array as Id;
    }
    // SAFETY: an array this function made.
    unsafe { corefoundation::collections::array(menu.items as *const c_void) }
        .expect("the array this function just made")
}

unsafe extern "C" fn init_with_title(receiver: Id, _sel: Sel, title: Id) -> Id {
    menu_of(receiver).title = objc::arc::retain(title);
    receiver
}

unsafe extern "C" fn menu_title(receiver: Id, _sel: Sel) -> Id {
    menu_of(receiver).title
}

unsafe extern "C" fn set_menu_title(receiver: Id, _sel: Sel, title: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let retained = objc::arc::retain(title);
    let old = std::mem::replace(&mut menu_of(receiver).title, retained);
    objc::arc::release(old);
}

/// `-itemArray`: the items now, which a caller may go through while it takes
/// them out of the menu.
unsafe extern "C" fn menu_items(receiver: Id, _sel: Sel) -> Id {
    let items: Vec<Id> = items_of(receiver).values.iter().map(|i| *i as Id).collect();
    crate::collection::array(&items)
}

/// Check whether `ancestor` is `menu` or appears anywhere up `menu`'s
/// `supermenu` chain (bounded against cycles).
fn menu_has_ancestor(mut menu: Id, ancestor: Id) -> bool {
    if menu.is_null() || ancestor.is_null() {
        return false;
    }
    for _ in 0..=64 {
        if menu == ancestor {
            return true;
        }
        let Some(holder) = load_submenu_holder(menu) else {
            return false;
        };
        let Some(parent) = load_item_menu(holder.0) else {
            return false;
        };
        menu = parent.0;
    }
    false
}

/// Check whether `target` is `root` or reachable anywhere beneath `root`'s
/// submenus (using a visited set so traversal always terminates).
fn menu_contains_submenu(root: Id, target: Id) -> bool {
    if root.is_null() || target.is_null() {
        return false;
    }
    let mut visited = std::collections::HashSet::new();
    let mut stack = vec![root];
    while let Some(current) = stack.pop() {
        if current == target {
            return true;
        }
        if !visited.insert(current as usize) || !is_menu(current) {
            continue;
        }
        for &value in &items_of(current).values {
            let item = value as Id;
            if is_menu_item(item) {
                let sub = item_of(item).submenu;
                if !sub.is_null() {
                    stack.push(sub);
                }
            }
        }
    }
    false
}

fn item_creates_cycle_in_menu(menu: Id, item: Id) -> bool {
    if !is_menu_item(item) {
        return false;
    }
    let sub = item_of(item).submenu;
    !sub.is_null() && (menu_has_ancestor(menu, sub) || menu_contains_submenu(sub, menu))
}

/// `-setItemArray:`, and the `NSMenuItems` key a nib carries.
unsafe extern "C" fn set_menu_items(receiver: Id, _sel: Sel, items: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    // Copy the destination policy before borrowing `source` so self-assignment
    // (`[menu setItemArray:[menu itemArray]]`) never aliases `&mut ArrayContents`.
    let policy = items_of(receiver).policy;
    // Snapshot and retain valid incoming items before detaching the existing
    // array so replacing a menu with an overlapping or identical array stays
    // balanced. Skip duplicates, items owned by another menu, and items whose
    // submenu would introduce a cycle.
    let mut seen = std::collections::HashSet::new();
    let incoming: Vec<*const c_void> =
        // SAFETY: null or an array.
        unsafe { corefoundation::collections::array(items as *const c_void) }
            .map(|source| {
                source
                    .values
                    .iter()
                    .filter(|&&value| {
                        let candidate = value as Id;
                        if !is_menu_item(candidate) || !seen.insert(candidate as usize) {
                            return false;
                        }
                        if item_creates_cycle_in_menu(receiver, candidate) {
                            return false;
                        }
                        load_item_menu(candidate).is_none_or(|owner| owner.0 == receiver)
                    })
                    .map(|&value| policy.retain(value))
                    .collect()
            })
            .unwrap_or_default();
    let discarded: Vec<*const c_void> = {
        let list = items_of(receiver);
        let old = std::mem::replace(&mut list.values, incoming);
        for &value in &old {
            if item_menu_address(value as Id) == receiver {
                set_weak_item_menu(value as Id, std::ptr::null_mut());
            }
        }
        for &value in &list.values {
            set_weak_item_menu(value as Id, receiver);
        }
        old
    };
    // Release discarded items outside any mutable array borrow, while
    // `_held_receiver` keeps the menu alive if a guest item's `-dealloc` drops
    // the caller's last external reference to `receiver`.
    for value in discarded {
        policy.release(value);
    }
}

unsafe extern "C" fn number_of_items(receiver: Id, _sel: Sel) -> isize {
    items_of(receiver).values.len() as isize
}

unsafe extern "C" fn item_at_index(receiver: Id, _sel: Sel, index: isize) -> Id {
    let list = items_of(receiver);
    match corefoundation::collections::at(index, list.values.len()) {
        Some(at) => list.values[at] as Id,
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn add_item(receiver: Id, _sel: Sel, item: Id) {
    if !is_menu_item(item) {
        return;
    }
    if load_item_menu(item).is_some()
        || items_of(receiver).values.contains(&(item as *const c_void))
        || item_creates_cycle_in_menu(receiver, item)
    {
        return;
    }
    let list = items_of(receiver);
    list.values.push(list.policy.retain(item as *const c_void));
    set_weak_item_menu(item, receiver);
}

unsafe extern "C" fn insert_item(receiver: Id, _sel: Sel, item: Id, index: isize) {
    if !is_menu_item(item) {
        return;
    }
    if load_item_menu(item).is_some()
        || items_of(receiver).values.contains(&(item as *const c_void))
        || item_creates_cycle_in_menu(receiver, item)
    {
        return;
    }
    let list = items_of(receiver);
    let at = (index.max(0) as usize).min(list.values.len());
    let retained = list.policy.retain(item as *const c_void);
    list.values.insert(at, retained);
    set_weak_item_menu(item, receiver);
}

/// Take the item at `at` out of the menu, which then no longer owns it.
fn detach(receiver: Id, at: usize) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let (value, policy) = {
        let list = items_of(receiver);
        let value = list.values.remove(at);
        if item_menu_address(value as Id) == receiver {
            set_weak_item_menu(value as Id, std::ptr::null_mut());
        }
        (value, list.policy)
    };
    policy.release(value);
}

/// The item of `menu` that sends `action` to `target`, or null.
pub(crate) fn item_sending(menu: Id, action: Sel, target: Id) -> Id {
    if !is_menu(menu) {
        return std::ptr::null_mut();
    }
    items_of(menu)
        .values
        .iter()
        .map(|value| *value as Id)
        .find(|&item| {
            is_menu_item(item)
                && item_of(item).action == action
                && item_target_address(item) == target
        })
        .unwrap_or(std::ptr::null_mut())
}

unsafe extern "C" fn remove_item(receiver: Id, sel: Sel, item: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: `-indexOfItem:` is `NSInteger (id, SEL, id)`.
    let at = unsafe { index_of_item(receiver, sel, item) };
    if at >= 0 {
        detach(receiver, at as usize);
    }
}

unsafe extern "C" fn remove_item_at_index(receiver: Id, _sel: Sel, index: isize) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let len = items_of(receiver).values.len();
    if let Some(at) = corefoundation::collections::at(index, len) {
        detach(receiver, at);
    }
}

unsafe extern "C" fn remove_all_items(receiver: Id, _sel: Sel) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    while !items_of(receiver).values.is_empty() {
        let last = items_of(receiver).values.len() - 1;
        detach(receiver, last);
    }
}

/// The index of this menu's first item that `wanted` accepts, or -1.
fn index_where(receiver: Id, wanted: impl Fn(&MenuItem) -> bool) -> isize {
    items_of(receiver)
        .values
        .iter()
        .position(|&value| is_menu_item(value as Id) && wanted(item_of(value as Id)))
        .map_or(-1, |at| at as isize)
}

unsafe extern "C" fn index_of_item(receiver: Id, _sel: Sel, item: Id) -> isize {
    index_where(receiver, |i| ptr::eq(i, item as *const MenuItem))
}

unsafe extern "C" fn index_of_item_with_tag(receiver: Id, _sel: Sel, tag: isize) -> isize {
    index_where(receiver, |i| i.tag == tag)
}

unsafe extern "C" fn index_of_item_with_submenu(receiver: Id, _sel: Sel, submenu: Id) -> isize {
    index_where(receiver, |i| i.submenu == submenu)
}

/// `-indexOfItemWithTarget:andAction:`, where a null action is any action.
unsafe extern "C" fn index_of_item_with_target(
    receiver: Id,
    _sel: Sel,
    target: Id,
    action: Sel,
) -> isize {
    index_where(receiver, |i| {
        item_target_address(ptr::from_ref(i) as Id) == target
            && (action.is_null() || i.action == action)
    })
}

unsafe extern "C" fn index_of_item_with_represented(receiver: Id, _sel: Sel, object: Id) -> isize {
    let Some(_menu) = Retained::new(receiver) else {
        return -1;
    };
    let search = Retained::new(object);
    if !object.is_null() && search.is_none() {
        return -1;
    }
    // Equality can remove or retarget any item, including a later candidate.
    let snapshot: Vec<_> = items_of(receiver)
        .values
        .iter()
        .filter_map(|&value| {
            let item = value as Id;
            if !is_menu_item(item) {
                return None;
            }
            let held = Retained::new(item)?;
            let represented = item_of(item).represented;
            let value = Retained::new(represented);
            (represented.is_null() || value.is_some()).then_some((held, value))
        })
        .collect();
    let is_equal = objc::sel::get("isEqual:");
    for (item, value) in &snapshot {
        let represented = value.as_ref().map_or(ptr::null_mut(), |v| v.0);
        if item_menu_address(item.0) != receiver || item_of(item.0).represented != represented {
            continue;
        }
        let matches = represented == object
            || (!object.is_null() && !represented.is_null() && {
                // SAFETY: both operands are held across the guest comparison.
                darwin::call_as_darwin!(unsafe {
                    objc::msg_send!(represented, is_equal, object => Id; u8)
                }) != 0
            });
        if matches && item_of(item.0).represented == represented {
            let at = index_where(receiver, |i| ptr::eq(i, item.0 as *const MenuItem));
            if at >= 0 {
                return at;
            }
        }
    }
    -1
}

/// `-itemWithTag:`, searching this menu and then its submenus.
///
/// Recursive, as Apple's is: a program tags an item deep in the hierarchy and
/// looks for it from the main menu.
unsafe extern "C" fn item_with_tag(receiver: Id, sel: Sel, tag: isize) -> Id {
    for value in items_of(receiver).values.clone() {
        let item = value as Id;
        if item_of(item).tag == tag {
            return item;
        }
        let submenu = item_of(item).submenu;
        if !submenu.is_null() {
            // SAFETY: `-itemWithTag:` is `id (id, SEL, NSInteger)`.
            let found = unsafe { item_with_tag(submenu, sel, tag) };
            if !found.is_null() {
                return found;
            }
        }
    }
    std::ptr::null_mut()
}

/// `-itemWithTitle:`, which is **not** recursive - unlike `-itemWithTag:` above.
///
/// Apple's searches this menu's own items only, and the difference is not an
/// oversight in either place: a tag is unique across a hierarchy by convention
/// and a title is not, so a recursive search by title would answer with an item
/// from a submenu the caller was not asking about.
unsafe extern "C" fn item_with_title(receiver: Id, _sel: Sel, title: Id) -> Id {
    // SAFETY: null or an `NSString`.
    let wanted = unsafe { foundation::string::bytes(title) };
    for value in items_of(receiver).values.clone() {
        let item = value as Id;
        // SAFETY: an item of this menu, whose title is null or an `NSString`.
        if unsafe { foundation::string::bytes(item_of(item).title) } == wanted {
            return item;
        }
    }
    std::ptr::null_mut()
}

/// `-indexOfItemWithTitle:`, the same search reported as a position.
unsafe extern "C" fn index_of_item_with_title(receiver: Id, sel: Sel, title: Id) -> isize {
    // SAFETY: `-itemWithTitle:` is `id (id, SEL, id)`.
    let found = unsafe { item_with_title(receiver, sel, title) };
    match found.is_null() {
        true => -1,
        // SAFETY: `-indexOfItem:` is `NSInteger (id, SEL, id)`, and `found` is
        // an item of this menu.
        false => unsafe { index_of_item(receiver, sel, found) },
    }
}

unsafe extern "C" fn menu_delegate(receiver: Id, _sel: Sel) -> Id {
    load_menu_delegate(receiver).map_or(std::ptr::null_mut(), Retained::into_autoreleased)
}

unsafe extern "C" fn set_menu_delegate(receiver: Id, _sel: Sel, value: Id) {
    set_weak_menu_delegate(receiver, value);
}

unsafe extern "C" fn supermenu(receiver: Id, _sel: Sel) -> Id {
    let Some(holder) = load_submenu_holder(receiver) else {
        return std::ptr::null_mut();
    };
    load_item_menu(holder.0).map_or(std::ptr::null_mut(), Retained::into_autoreleased)
}

unsafe extern "C" fn menu_dealloc(receiver: Id, _sel: Sel) {
    forget_weak_pair(menu_delegates(), receiver);
    forget_weak_pair(submenu_holders(), receiver);
    let (title, items) = {
        let menu = menu_of(receiver);
        (
            std::mem::replace(&mut menu.title, std::ptr::null_mut()),
            std::mem::replace(&mut menu.items, std::ptr::null_mut()),
        )
    };
    if !items.is_null() {
        // SAFETY: an array this module made.
        if let Some(array) = unsafe { corefoundation::collections::array(items as *const c_void) } {
            for &value in &array.values {
                if item_menu_address(value as Id) == receiver {
                    set_weak_item_menu(value as Id, std::ptr::null_mut());
                }
            }
        }
        objc::arc::release(items);
    }
    objc::arc::release(title);
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn init_item(
    receiver: Id,
    _sel: Sel,
    title: Id,
    action: Sel,
    key_equivalent: Id,
) -> Id {
    let item = item_of(receiver);
    item.title = objc::arc::retain(title);
    item.action = action;
    item.key_equivalent = objc::arc::retain(key_equivalent);
    item.enabled = 1;
    item.modifier_mask = crate::keymap::flags::COMMAND as usize;
    receiver
}

/// `-init`: an enabled item whose key equivalent, once set, takes Command -
/// AppKit's defaults, which a nib and `-initWithTitle:...` both assume.
unsafe extern "C" fn init_plain_item(receiver: Id, _sel: Sel) -> Id {
    let item = item_of(receiver);
    item.enabled = 1;
    item.modifier_mask = crate::keymap::flags::COMMAND as usize;
    receiver
}

unsafe extern "C" fn item_title(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).title
}

unsafe extern "C" fn set_item_title(receiver: Id, _sel: Sel, title: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let retained = objc::arc::retain(title);
    let old = std::mem::replace(&mut item_of(receiver).title, retained);
    objc::arc::release(old);
}

/// `-setAttributedTitle:`: kept for reading back, and its characters become
/// the title the chrome draws.
/// FIXME (ACCURACY): the attributes are not drawn.
unsafe extern "C" fn set_attributed_title(receiver: Id, sel: Sel, title: Id) {
    // SAFETY: the property setter for `attributedTitle`.
    unsafe { crate::props::set_copied(receiver, sel, title) };
    let string = match title.is_null() {
        true => title,
        // SAFETY: `NSString * (id, SEL)` on an attributed string.
        false => unsafe { objc::msg_send!(title, objc::sel::get("string"); Id) },
    };
    // SAFETY: as `-setTitle:`.
    unsafe { set_item_title(receiver, objc::sel::get("setTitle:"), string) };
}

/// `-[NSMenu font]`: what was set, or the menu font.
unsafe extern "C" fn menu_font(receiver: Id, _sel: Sel) -> Id {
    let set = crate::props::object(receiver, "font");
    if !set.is_null() {
        return set;
    }
    let class = objc::class::lookup(c"NSFont").expect("declared");
    // SAFETY: `id (Class, SEL, CGFloat)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, f64) -> Id = std::mem::transmute(objc::msg::entry());
        f(
            objc::class::ptr(class) as Id,
            objc::sel::get("menuFontOfSize:"),
            0.0,
        )
    }
}

unsafe extern "C" fn item_action(receiver: Id, _sel: Sel) -> Sel {
    item_of(receiver).action
}

unsafe extern "C" fn set_item_action(receiver: Id, _sel: Sel, action: Sel) {
    item_of(receiver).action = action;
}

unsafe extern "C" fn item_target(receiver: Id, _sel: Sel) -> Id {
    match load_item_target(receiver) {
        ItemTarget::Live(target) => target.into_autoreleased(),
        ItemTarget::Unset | ItemTarget::Deallocated => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn set_item_target(receiver: Id, _sel: Sel, target: Id) {
    set_weak_item_target(receiver, target);
}

unsafe extern "C" fn item_submenu(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).submenu
}

unsafe extern "C" fn set_item_submenu(receiver: Id, _sel: Sel, submenu: Id) {
    let Some(_held_item) = Retained::new(receiver) else {
        return;
    };
    let _held_submenu = Retained::new(submenu);
    if !submenu.is_null() {
        // Reject a submenu already held by another live item, and reject any
        // assignment that would form a submenu cycle.
        if load_submenu_holder(submenu).is_some_and(|holder| holder.0 != receiver) {
            return;
        }
        if let Some(owner_menu) = load_item_menu(receiver)
            && (menu_has_ancestor(owner_menu.0, submenu)
                || menu_contains_submenu(submenu, owner_menu.0))
        {
            return;
        }
    }
    let old = {
        let item = item_of(receiver);
        std::mem::replace(&mut item.submenu, objc::arc::retain(submenu))
    };
    // Complete both reverse-link updates before releasing `old`, so a reentrant
    // `-setSubmenu:nil` inside `old`'s `-dealloc` cannot be clobbered afterward.
    if !old.is_null() && submenu_holder_address(old) == receiver {
        set_weak_submenu_holder(old, std::ptr::null_mut());
    }
    if !submenu.is_null() {
        set_weak_submenu_holder(submenu, receiver);
    }
    objc::arc::release(old);
}

unsafe extern "C" fn item_menu(receiver: Id, _sel: Sel) -> Id {
    load_item_menu(receiver).map_or(std::ptr::null_mut(), Retained::into_autoreleased)
}

unsafe extern "C" fn set_item_menu(receiver: Id, _sel: Sel, menu: Id) {
    // Keep the reverse weak menu link synchronized with actual menu array
    // membership so an attached item cannot be silently orphaned or double-owned.
    if let Some(current) = load_item_menu(receiver)
        && current.0 != menu
        && is_menu(current.0)
        && items_of(current.0)
            .values
            .contains(&(receiver as *const c_void))
    {
        return;
    }
    if !menu.is_null()
        && (!is_menu(menu) || !items_of(menu).values.contains(&(receiver as *const c_void)))
    {
        return;
    }
    set_weak_item_menu(receiver, menu);
}

unsafe extern "C" fn item_dealloc(receiver: Id, _sel: Sel) {
    forget_weak_pair(item_targets(), receiver);
    forget_weak_pair(item_menus(), receiver);
    let (title, submenu, key_equivalent, tool_tip, image, view, represented) = {
        let item = item_of(receiver);
        (
            std::mem::replace(&mut item.title, std::ptr::null_mut()),
            std::mem::replace(&mut item.submenu, std::ptr::null_mut()),
            std::mem::replace(&mut item.key_equivalent, std::ptr::null_mut()),
            std::mem::replace(&mut item.tool_tip, std::ptr::null_mut()),
            std::mem::replace(&mut item.image, std::ptr::null_mut()),
            std::mem::replace(&mut item.view, std::ptr::null_mut()),
            std::mem::replace(&mut item.represented, std::ptr::null_mut()),
        )
    };
    if !submenu.is_null() && submenu_holder_address(submenu) == receiver {
        set_weak_submenu_holder(submenu, std::ptr::null_mut());
    }
    objc::arc::release(title);
    objc::arc::release(submenu);
    objc::arc::release(key_equivalent);
    objc::arc::release(tool_tip);
    objc::arc::release(image);
    objc::arc::release(view);
    objc::arc::release(represented);
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn key_equivalent(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).key_equivalent
}

unsafe extern "C" fn set_key_equivalent(receiver: Id, _sel: Sel, key: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let retained = objc::arc::retain(key);
    let old = std::mem::replace(&mut item_of(receiver).key_equivalent, retained);
    objc::arc::release(old);
}

/// `+usesUserKeyEquivalents`, YES until a caller turns it off.
static USES_USER_KEY_EQUIVALENTS: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(true);

unsafe extern "C" fn uses_user_key_equivalents(_class: Id, _sel: Sel) -> u8 {
    USES_USER_KEY_EQUIVALENTS.load(std::sync::atomic::Ordering::Relaxed) as u8
}

unsafe extern "C" fn set_uses_user_key_equivalents(_class: Id, _sel: Sel, uses: u8) {
    USES_USER_KEY_EQUIVALENTS.store(uses != 0, std::sync::atomic::Ordering::Relaxed);
}

/// Split an `NSUserKeyEquivalents` value such as `@~s` into its modifier
/// flags and its key. The last character is always the key, so a shortcut on
/// `@` itself survives.
fn parse_user_key_equivalent(value: &str) -> (usize, &str) {
    use crate::keymap::flags;
    let key_start = value.char_indices().last().map_or(0, |(at, _)| at);
    let mut mask = 0;
    let mut start = 0;
    for (at, ch) in value[..key_start].char_indices() {
        let flag = match ch {
            '@' => flags::COMMAND,
            '$' => flags::SHIFT,
            '~' => flags::OPTION,
            '^' => flags::CONTROL,
            _ => break,
        };
        mask |= flag as usize;
        start = at + ch.len_utf8();
    }
    (mask, &value[start..])
}

/// The user's shortcut for this item's title from `NSUserKeyEquivalents`,
/// which is how System Settings' App Shortcuts reach an app.
fn user_key_equivalent_of(receiver: Id) -> Option<(usize, String)> {
    if !USES_USER_KEY_EQUIVALENTS.load(std::sync::atomic::Ordering::Relaxed) {
        return None;
    }
    let title = item_of(receiver).title;
    let class = objc::class::lookup(c"NSUserDefaults")?;
    let defaults = send_id(objc::class::ptr(class) as Id, "standardUserDefaults");
    if title.is_null() || defaults.is_null() {
        return None;
    }
    let key = foundation::string::from_str("NSUserKeyEquivalents");
    // SAFETY: `-dictionaryForKey:` and `-objectForKey:` are `id (id, SEL, id)`;
    // `-isKindOfClass:` is `BOOL (id, SEL, Class)`.
    let value = unsafe {
        let object: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            std::mem::transmute(objc::msg::entry());
        let kind: unsafe extern "C" fn(Id, Sel, Id) -> u8 = std::mem::transmute(objc::msg::entry());
        let shortcuts = object(defaults, objc::sel::get("dictionaryForKey:"), key);
        let value = match shortcuts.is_null() {
            true => std::ptr::null_mut(),
            false => object(shortcuts, objc::sel::get("objectForKey:"), title),
        };
        let string = objc::class::lookup(c"NSString").map(|class| objc::class::ptr(class) as Id);
        match string {
            Some(string)
                if !value.is_null()
                    && kind(value, objc::sel::get("isKindOfClass:"), string) != 0 =>
            {
                value
            }
            _ => std::ptr::null_mut(),
        }
    };
    objc::arc::release(key);
    if value.is_null() {
        return None;
    }
    let value = string_of(value);
    let (mask, key) = parse_user_key_equivalent(&value);
    (!key.is_empty()).then(|| (mask, key.to_owned()))
}

/// `-userKeyEquivalent`: the key of the user's shortcut, or "" when there is
/// none.
unsafe extern "C" fn user_key_equivalent(receiver: Id, _sel: Sel) -> Id {
    let key = user_key_equivalent_of(receiver)
        .map(|(_, key)| key)
        .unwrap_or_default();
    objc::arc::autorelease(foundation::string::from_str(&key))
}

/// `-userKeyEquivalentModifierMask`, the modifiers of that shortcut.
unsafe extern "C" fn user_key_equivalent_modifier_mask(receiver: Id, _sel: Sel) -> usize {
    user_key_equivalent_of(receiver).map_or(0, |(mask, _)| mask)
}

/// The plain integer accessors, each reading or writing one field.
macro_rules! integer_accessors {
    ($($get:ident / $set:ident => $field:ident),* $(,)?) => {
        $(
            unsafe extern "C" fn $get(receiver: Id, _sel: Sel) -> isize {
                item_of(receiver).$field as isize
            }
            unsafe extern "C" fn $set(receiver: Id, _sel: Sel, value: isize) {
                item_of(receiver).$field = value as _;
            }
        )*
    };
}

integer_accessors! {
    item_tag / set_item_tag => tag,
    item_state / set_item_state => state,
}

unsafe extern "C" fn is_enabled(receiver: Id, _sel: Sel) -> u8 {
    (item_of(receiver).enabled != 0) as u8
}

unsafe extern "C" fn set_enabled(receiver: Id, _sel: Sel, enabled: u8) {
    item_of(receiver).enabled = enabled as usize;
}

unsafe extern "C" fn is_hidden(receiver: Id, _sel: Sel) -> u8 {
    (item_of(receiver).hidden != 0) as u8
}

unsafe extern "C" fn set_hidden(receiver: Id, _sel: Sel, hidden: u8) {
    item_of(receiver).hidden = hidden as usize;
}

unsafe extern "C" fn allows_key_equivalent_when_hidden(receiver: Id, _sel: Sel) -> u8 {
    (item_of(receiver).key_equivalent_when_hidden != 0) as u8
}

unsafe extern "C" fn set_allows_key_equivalent_when_hidden(receiver: Id, _sel: Sel, allows: u8) {
    item_of(receiver).key_equivalent_when_hidden = allows as usize;
}

unsafe extern "C" fn allows_automatic_key_equivalent_localization(receiver: Id, _sel: Sel) -> u8 {
    (item_of(receiver).no_key_equivalent_localization == 0) as u8
}

unsafe extern "C" fn set_allows_automatic_key_equivalent_localization(
    receiver: Id,
    _sel: Sel,
    allows: u8,
) {
    item_of(receiver).no_key_equivalent_localization = (allows == 0) as usize;
}

unsafe extern "C" fn allows_automatic_key_equivalent_mirroring(receiver: Id, _sel: Sel) -> u8 {
    (item_of(receiver).no_key_equivalent_mirroring == 0) as u8
}

unsafe extern "C" fn set_allows_automatic_key_equivalent_mirroring(
    receiver: Id,
    _sel: Sel,
    allows: u8,
) {
    item_of(receiver).no_key_equivalent_mirroring = (allows == 0) as usize;
}

/// The requests that describe how a menu *looks*, which nothing here draws.
/// `+[NSMenuItem separatorItem]`, the divider in a menu.
///
/// A fresh item each time, as Apple's is: a separator goes into exactly one menu
/// at one index, and a shared singleton put into two menus would be at one index
/// in both.
unsafe extern "C" fn separator_item(_class: Id, _sel: Sel) -> Id {
    let class = objc::class::lookup(c"NSMenuItem").expect("declared before its methods");
    let object = objc::object::create_instance(class, 0);
    item_of(object).separator = 1;
    objc::arc::autorelease(object)
}

/// `+[NSMenuItem sectionHeaderWithTitle:]`: a title over the items below it,
/// which cannot be chosen.
unsafe extern "C" fn section_header(class: Id, _sel: Sel, title: Id) -> Id {
    // SAFETY: a class object, and the prototypes of the methods sent.
    unsafe {
        let item = objc::msg_send!(class, objc::sel::get("alloc"); Id);
        let item = objc::msg_send!(item, objc::sel::get("init"); Id);
        objc::msg_send!(item, objc::sel::get("setTitle:"), title => Id; ());
        objc::msg_send!(item, objc::sel::get("setEnabled:"), 0u8 => u8; ());
        crate::props::set_integer_of(item, SECTION_HEADER, 1);
        objc::arc::autorelease(item)
    }
}

/// The property that marks an item [`section_header`] made.
const SECTION_HEADER: &str = "sectionHeader";

unsafe extern "C" fn is_section_header(receiver: Id, _sel: Sel) -> u8 {
    (crate::props::integer(receiver, SECTION_HEADER) != 0) as u8
}

unsafe extern "C" fn is_separator_item(receiver: Id, _sel: Sel) -> u8 {
    item_of(receiver).separator as u8
}

/// `-hasSubmenu`, which a caller asks before descending rather than reading
/// `-submenu` and testing it for nil.
unsafe extern "C" fn has_submenu(receiver: Id, _sel: Sel) -> u8 {
    !item_of(receiver).submenu.is_null() as u8
}

unsafe extern "C" fn key_equivalent_modifier_mask(receiver: Id, _sel: Sel) -> usize {
    item_of(receiver).modifier_mask
}

unsafe extern "C" fn set_key_equivalent_modifier_mask(receiver: Id, _sel: Sel, mask: usize) {
    item_of(receiver).modifier_mask = mask;
}

unsafe extern "C" fn item_tool_tip(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).tool_tip
}

unsafe extern "C" fn set_item_tool_tip(receiver: Id, _sel: Sel, text: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let retained = objc::arc::retain(text);
    let old = std::mem::replace(&mut item_of(receiver).tool_tip, retained);
    objc::arc::release(old);
}

unsafe extern "C" fn item_image(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).image
}

unsafe extern "C" fn set_item_image(receiver: Id, _sel: Sel, image: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let retained = objc::arc::retain(image);
    let old = std::mem::replace(&mut item_of(receiver).image, retained);
    objc::arc::release(old);
}

unsafe extern "C" fn item_view(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).view
}

unsafe extern "C" fn set_item_view(receiver: Id, _sel: Sel, view: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let retained = objc::arc::retain(view);
    let old = std::mem::replace(&mut item_of(receiver).view, retained);
    objc::arc::release(old);
}

unsafe extern "C" fn autoenables_items(receiver: Id, _sel: Sel) -> u8 {
    (menu_of(receiver).no_autoenable == 0) as u8
}

unsafe extern "C" fn set_autoenables_items(receiver: Id, _sel: Sel, value: u8) {
    menu_of(receiver).no_autoenable = (value == 0) as usize;
}

/// `-cancelTracking`, and `-cancelTrackingWithoutAnimation`, as panels here
/// never animate.
unsafe extern "C" fn cancel_tracking(receiver: Id, _sel: Sel) {
    crate::decor::cancel_tracking(receiver);
}

/// `-[NSMenuItemBadge initWithString:]`.
unsafe extern "C" fn init_badge_with_string(receiver: Id, _sel: Sel, string: Id) -> Id {
    unsafe { props::set_copied(receiver, objc::sel::get("setStringValue:"), string) };
    receiver
}

/// Where `-allowsContextMenuPlugIns` is kept, inverted so that a fresh menu
/// allows them. Contextual menu plug-ins do not exist, so it is remembered only.
fn disallows_plug_ins() -> *const std::ffi::c_void {
    objc::sel::get("disallowsContextMenuPlugIns") as *const std::ffi::c_void
}

unsafe extern "C" fn allows_context_menu_plug_ins(receiver: Id, _sel: Sel) -> u8 {
    objc::arc::associated(receiver, disallows_plug_ins()).is_null() as u8
}

unsafe extern "C" fn set_allows_context_menu_plug_ins(receiver: Id, _sel: Sel, value: u8) {
    objc::arc::set_associated_word(receiver, disallows_plug_ins(), (value == 0) as usize);
}

/// Remembered only: the menu bar is chrome drawn by the compositor here, so
/// hiding it has no effect, but `+menuBarVisible` should read back what was set.
static MENU_BAR_VISIBLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

unsafe extern "C" fn menu_bar_visible(_class: Id, _sel: Sel) -> u8 {
    MENU_BAR_VISIBLE.load(std::sync::atomic::Ordering::Relaxed) as u8
}

unsafe extern "C" fn set_menu_bar_visible(_class: Id, _sel: Sel, value: u8) {
    MENU_BAR_VISIBLE.store(value != 0, std::sync::atomic::Ordering::Relaxed);
}

unsafe extern "C" fn is_alternate(receiver: Id, _sel: Sel) -> u8 {
    item_of(receiver).alternate as u8
}

unsafe extern "C" fn set_alternate(receiver: Id, _sel: Sel, value: u8) {
    item_of(receiver).alternate = value as usize;
}

unsafe extern "C" fn indentation_level(receiver: Id, _sel: Sel) -> isize {
    item_of(receiver).indentation
}

unsafe extern "C" fn set_indentation_level(receiver: Id, _sel: Sel, value: isize) {
    item_of(receiver).indentation = value.clamp(0, 15);
}

/// `-[NSMenu update]`: validation happens as a menu opens, so there is
/// nothing to bring up to date ahead of that.
unsafe extern "C" fn update(_receiver: Id, _sel: Sel) {}

/// `-[NSMenu performKeyEquivalent:]`: find the item whose key equivalent the
/// event is, here or in a submenu, and choose it if it is enabled.
unsafe extern "C" fn perform_key_equivalent(receiver: Id, _sel: Sel, event: Id) -> u8 {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return 0;
    };
    let Some(_held_event) = Retained::new(event) else {
        return 0;
    };
    // SAFETY: an event, which answers both; sent rather than read so a
    // guest's own `NSEvent` subclass answers for itself. Copy the characters
    // before invoking `-modifierFlags` in case the subclass invalidates its
    // cached string between getters.
    let characters_obj = darwin::call_as_darwin!(unsafe {
        let text: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        text(event, objc::sel::get("charactersIgnoringModifiers"))
    });
    if characters_obj.is_null() {
        return 0;
    }
    // SAFETY: an `NSString`.
    let characters =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(characters_obj) }).into_owned();
    let modifiers = darwin::call_as_darwin!(unsafe {
        let flags: unsafe extern "C" fn(Id, Sel) -> u64 = std::mem::transmute(objc::msg::entry());
        flags(event, objc::sel::get("modifierFlags"))
    });
    let (held_item, held_menu) =
        match find_key_equivalent(receiver, event, &characters, modifiers, 0) {
            Some(Equivalent::Item(item, menu)) => (item, menu),
            // A nil action is the delegate taking the key itself, as Qt does for a
            // shortcut the focused widget wants.
            Some(Equivalent::Delegated(menu, target, action)) => {
                if action.is_null() {
                    return 1;
                }
                return u8::from(send_action(
                    action,
                    target.as_ref().map_or(std::ptr::null_mut(), |t| t.0),
                    menu.0,
                ));
            }
            None => return 0,
        };
    let item = held_item.0;
    // Validate and revalidate with a bounded retry if a validator retargets
    // the item, mutates its action, or changes the responder chain, then
    // dispatch the exact validated `(action, target)` pair directly.
    let mut validated: Option<(Sel, Retained)> = None;
    for _ in 0..4 {
        let Some((action_validated, target_validated, was_automatic)) =
            validate_shortcut_item(item)
        else {
            return 0;
        };
        // Revalidate eligibility, submenu status, hierarchy attachment, and
        // key binding after guest validation: `-validateMenuItem:` may detach
        // the item, hide it, attach a submenu, or change its shortcut while
        // still returning YES.
        let (current_key, current_mask) = key_equivalent_of(item);
        if !key_equivalent_eligible(item)
            || !item_of(item).submenu.is_null()
            || !item_still_in_menu_hierarchy(receiver, held_menu.0, item)
            || !matches_key_equivalent(&current_key, current_mask, &characters, modifiers)
        {
            return 0;
        }
        let action_after = effective_action(item);
        if action_after.is_null() || !item_of(item).submenu.is_null() {
            return 0;
        }
        let target_after = match load_item_target(item) {
            ItemTarget::Deallocated => return 0,
            _ => target_of_for_action(item, action_after),
        };
        if action_after == action_validated
            && target_after
                .as_ref()
                .is_some_and(|after| after.0 == target_validated.0)
        {
            let now_automatic = is_menu(held_menu.0) && menu_of(held_menu.0).no_autoenable == 0;
            if !was_automatic && now_automatic {
                continue;
            }
            let (final_key, final_mask) = key_equivalent_of(item);
            let manual_disabled = !now_automatic && item_of(item).enabled == 0;
            if manual_disabled
                || !key_equivalent_eligible(item)
                || !item_of(item).submenu.is_null()
                || !item_still_in_menu_hierarchy(receiver, held_menu.0, item)
                || !matches_key_equivalent(&final_key, final_mask, &characters, modifiers)
            {
                return 0;
            }
            validated = Some((action_validated, target_validated));
            break;
        }
    }
    let Some((action, target)) = validated else {
        return 0;
    };
    u8::from(perform_resolved(item, action, Some(target)))
}

/// `-performActionForItemAtIndex:`.
unsafe extern "C" fn perform_action_for_item_at_index(receiver: Id, _sel: Sel, index: isize) {
    let list = items_of(receiver);
    if let Some(at) = corefoundation::collections::at(index, list.values.len()) {
        let item = list.values[at] as Id;
        let Some(_held_item) = Retained::new(item) else {
            return;
        };
        perform(item);
    }
}

unsafe extern "C" fn ignored_object(_receiver: Id, _sel: Sel, _object: Id) {}

unsafe extern "C" fn set_represented_object(receiver: Id, _sel: Sel, object: Id) {
    let item = item_of(receiver);
    let old = std::mem::replace(&mut item.represented, objc::arc::retain(object));
    objc::arc::release(old);
}

unsafe extern "C" fn represented_object(receiver: Id, _sel: Sel) -> Id {
    item_of(receiver).represented
}

/// `-insertItemWithTitle:action:keyEquivalent:atIndex:`: a new item, owned by
/// the menu, which is what the caller gets back.
unsafe extern "C" fn insert_item_with_title(
    receiver: Id,
    _sel: Sel,
    title: Id,
    action: Sel,
    key: Id,
    index: isize,
) -> Id {
    let class = objc::class::lookup(c"NSMenuItem").expect("declared before its methods");
    let item = objc::object::create_instance(class, 0);
    // SAFETY: the item's own initialiser, and the menu's own insert.
    unsafe {
        let init: unsafe extern "C" fn(Id, Sel, Id, Sel, Id) -> Id =
            std::mem::transmute(objc::msg::entry());
        let item = init(
            item,
            objc::sel::get("initWithTitle:action:keyEquivalent:"),
            title,
            action,
            key,
        );
        insert_item(receiver, objc::sel::get("insertItem:atIndex:"), item, index);
        objc::arc::release(item);
        item
    }
}

/// `-addItemWithTitle:action:keyEquivalent:`, at the end.
unsafe extern "C" fn add_item_with_title(
    receiver: Id,
    sel: Sel,
    title: Id,
    action: Sel,
    key: Id,
) -> Id {
    // SAFETY: the same menu.
    let count = unsafe { number_of_items(receiver, objc::sel::get("numberOfItems")) };
    // SAFETY: as above.
    unsafe { insert_item_with_title(receiver, sel, title, action, key, count) }
}

unsafe extern "C" fn ignored_width(_receiver: Id, _sel: Sel, _width: f64) {}

unsafe extern "C" fn zero_width(_receiver: Id, _sel: Sel) -> f64 {
    0.0
}

/// The height reserved across the top of the screen for a global menu bar:
/// zero, because menus are shown in each window's chrome. A fullscreen
/// `-visibleFrame` subtracts it, so it must stay in step with `-menuBarHeight`.
pub(crate) fn global_menu_bar_height() -> f64 {
    0.0
}

/// `-menuBarHeight`: see [`global_menu_bar_height`].
unsafe extern "C" fn menu_bar_height(_receiver: Id, _sel: Sel) -> f64 {
    global_menu_bar_height()
}

/// Open `menu` modally at `point` in `window`'s base coordinates.
fn track_at(menu: Id, window: Id, point: NSPoint) -> bool {
    if menu.is_null() || window.is_null() {
        return false;
    }
    let y = crate::event::base_height(window) - point.y;
    crate::decor::track_modally(window, menu, point.x as f32, y as f32)
}

/// `+popUpContextMenu:withEvent:forView:`: at the event's location in the
/// view's window.
unsafe extern "C" fn pop_up_context_menu(_class: Id, _sel: Sel, menu: Id, event: Id, view: Id) {
    // SAFETY: a view of this crate's, or null.
    let window = match view.is_null() {
        true => std::ptr::null_mut(),
        false => unsafe { crate::view::window_of(view) },
    };
    // SAFETY: `-locationInWindow` is `NSPoint (id, SEL)` on an event.
    let point = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> NSPoint =
            std::mem::transmute(objc::msg::entry_returning::<NSPoint>());
        f(event, objc::sel::get("locationInWindow"))
    };
    track_at(menu, window, point);
}

/// `-popUpMenuPositioningItem:atLocation:inView:`: the menu's top left at
/// `location` in `view`, or on the screen when there is no view.
///
/// FIXME (ACCURACY): the menu is not moved to put `item` at `location`.
unsafe extern "C" fn pop_up_positioning_item(
    receiver: Id,
    _sel: Sel,
    _item: Id,
    location: NSPoint,
    view: Id,
) -> u8 {
    let (window, point) = match view.is_null() {
        true => {
            let window = crate::window::key_window();
            if window.is_null() {
                return 0;
            }
            // SAFETY: `-convertPointFromScreen:` is `NSPoint (id, SEL, NSPoint)`.
            let point = unsafe {
                let f: unsafe extern "C" fn(Id, Sel, NSPoint) -> NSPoint =
                    std::mem::transmute(objc::msg::entry_returning::<NSPoint>());
                f(window, objc::sel::get("convertPointFromScreen:"), location)
            };
            (window, point)
        }
        // SAFETY: a view of this crate's, and `-convertPoint:toView:` is
        // `NSPoint (id, SEL, NSPoint, NSView *)`.
        false => unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSPoint, Id) -> NSPoint =
                std::mem::transmute(objc::msg::entry_returning::<NSPoint>());
            let point = f(
                view,
                objc::sel::get("convertPoint:toView:"),
                location,
                std::ptr::null_mut(),
            );
            (crate::view::window_of(view), point)
        },
    };
    u8::from(track_at(receiver, window, point))
}

/// `-[NSMenu copyWithZone:]`: a menu of copies of the items, which no item
/// has for its submenu yet.
unsafe extern "C" fn copy_menu(receiver: Id, _sel: Sel, zone: *mut c_void) -> Id {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return ptr::null_mut();
    };
    // SAFETY: a live menu.
    let Some(class) = (unsafe { objc::object::class_of(receiver) }) else {
        return ptr::null_mut();
    };
    let copy = objc::object::create_instance(class, 0);
    if copy.is_null() {
        return copy;
    }
    let owned = Retained(copy);
    let (from, to) = (menu_of(receiver), menu_of(copy));
    to.title = objc::arc::retain(from.title);
    to.no_autoenable = from.no_autoenable;
    let font = props::object(receiver, "font");
    if !font.is_null() {
        // SAFETY: the stored font is owned by the source menu.
        unsafe { props::set_retained(copy, objc::sel::get("setFont:"), font) };
    }
    if let Some(delegate) = load_menu_delegate(receiver) {
        set_weak_menu_delegate(copy, delegate.0);
    }
    let direction = "userInterfaceLayoutDirection";
    let value = crate::props::integer(receiver, direction);
    crate::props::set_integer_of(copy, direction, value);
    let Some(items) = items_of(receiver)
        .values
        .iter()
        .map(|&item| Retained::new(item as Id))
        .collect::<Option<Vec<_>>>()
    else {
        return ptr::null_mut();
    };
    for item in items {
        // SAFETY: an item, whose subclass may copy itself another way.
        let cloned = darwin::call_as_darwin!(unsafe {
            objc::msg_send!(
                item.0, objc::sel::get("copyWithZone:"), zone => *mut c_void; Id
            )
        });
        let _cloned = Retained(cloned);
        if !is_menu_item(cloned) || !item_menu_address(cloned).is_null() {
            return ptr::null_mut();
        }
        // SAFETY: the fresh menu and item are held until attachment succeeds.
        unsafe { add_item(copy, objc::sel::get("addItem:"), cloned) };
        if item_menu_address(cloned) != copy {
            return ptr::null_mut();
        }
    }
    owned.into_owned()
}

/// `-[NSMenuItem copyWithZone:]`: the item in no menu, with its submenu copied.
unsafe extern "C" fn copy_item(receiver: Id, _sel: Sel, zone: *mut c_void) -> Id {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return ptr::null_mut();
    };
    // SAFETY: a live item.
    let Some(class) = (unsafe { objc::object::class_of(receiver) }) else {
        return ptr::null_mut();
    };
    let copy = objc::object::create_instance(class, 0);
    if copy.is_null() {
        return copy;
    }
    let owned = Retained(copy);
    let from = item_of(receiver);
    let submenu = Retained::new(from.submenu);
    if !from.submenu.is_null() && submenu.is_none() {
        return ptr::null_mut();
    }
    *item_of(copy) = MenuItem {
        title: objc::arc::retain(from.title),
        submenu: ptr::null_mut(),
        key_equivalent: objc::arc::retain(from.key_equivalent),
        tool_tip: objc::arc::retain(from.tool_tip),
        image: objc::arc::retain(from.image),
        view: objc::arc::retain(from.view),
        represented: objc::arc::retain(from.represented),
        ..*from
    };
    match load_item_target(receiver) {
        ItemTarget::Unset => {}
        ItemTarget::Live(target) => set_weak_item_target(copy, target.0),
        ItemTarget::Deallocated => {
            // A missing entry would route the action to the responder chain.
            let entry = WeakPairEntry {
                owner: WeakSlot::new(copy),
                value: WeakSlot::new(ptr::null_mut()),
            };
            let stale = item_targets()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(copy as usize, entry);
            drop(stale);
        }
    }
    props::set_integer_of(
        copy,
        SECTION_HEADER,
        props::integer(receiver, SECTION_HEADER),
    );
    let attributed = props::object(receiver, "attributedTitle");
    if !attributed.is_null() {
        let Some(attributed) = Retained::new(attributed) else {
            return ptr::null_mut();
        };
        // SAFETY: the retained title implements NSCopying.
        darwin::call_as_darwin!(unsafe {
            props::set_copied(copy, objc::sel::get("setAttributedTitle:"), attributed.0)
        });
        if props::object(copy, "attributedTitle").is_null() {
            return ptr::null_mut();
        }
    }
    if let Some(submenu) = submenu {
        // SAFETY: the retained submenu implements NSCopying.
        let cloned = darwin::call_as_darwin!(unsafe {
            objc::msg_send!(
                submenu.0, objc::sel::get("copyWithZone:"), zone => *mut c_void; Id
            )
        });
        let _cloned = Retained(cloned);
        if !is_menu(cloned) || !submenu_holder_address(cloned).is_null() {
            return ptr::null_mut();
        }
        // SAFETY: the item and submenu are both held through attachment.
        unsafe { set_item_submenu(copy, objc::sel::get("setSubmenu:"), cloned) };
        if item_of(copy).submenu != cloned {
            return ptr::null_mut();
        }
    }
    owned.into_owned()
}

pub(crate) fn install() {
    let menu = objc::class::lookup(c"NSMenu").expect("declared before its methods");
    class_methods!(menu, {
        "popUpContextMenu:withEvent:forView:" => pop_up_context_menu, c"v40@0:8@16@24@32";
        "menuBarVisible" => menu_bar_visible, c"c16@0:8";
        "setMenuBarVisible:" => set_menu_bar_visible, c"v20@0:8c16";
    });
    methods!(menu, {
        "dealloc" => menu_dealloc, c"v16@0:8";
        "initWithTitle:" => init_with_title, c"@24@0:8@16";
        "popUpMenuPositioningItem:atLocation:inView:" => pop_up_positioning_item,
            c"c48@0:8@16{CGPoint=dd}24@40";
        "copyWithZone:" => copy_menu, c"@24@0:8^v16";
        "title" => menu_title, c"@16@0:8";
        "setTitle:" => set_menu_title, c"v24@0:8@16";
        "itemArray" => menu_items, c"@16@0:8";
        "setItemArray:" => set_menu_items, c"v24@0:8@16";
        "numberOfItems" => number_of_items, c"q16@0:8";
        "menuBarHeight" => menu_bar_height, c"d16@0:8";
        "itemAtIndex:" => item_at_index, c"@24@0:8q16";
        "addItem:" => add_item, c"v24@0:8@16";
        "insertItem:atIndex:" => insert_item, c"v32@0:8@16q24";
        "insertItemWithTitle:action:keyEquivalent:atIndex:" => insert_item_with_title, c"@48@0:8@16:24@32q40";
        "addItemWithTitle:action:keyEquivalent:" => add_item_with_title, c"@40@0:8@16:24@32";
        "removeItem:" => remove_item, c"v24@0:8@16";
        "removeItemAtIndex:" => remove_item_at_index, c"v24@0:8q16";
        "removeAllItems" => remove_all_items, c"v16@0:8";
        "indexOfItem:" => index_of_item, c"q24@0:8@16";
        "indexOfItemWithTag:" => index_of_item_with_tag, c"q24@0:8q16";
        "indexOfItemWithSubmenu:" => index_of_item_with_submenu, c"q24@0:8@16";
        "indexOfItemWithTarget:andAction:" => index_of_item_with_target, c"q32@0:8@16:24";
        "indexOfItemWithRepresentedObject:" => index_of_item_with_represented, c"q24@0:8@16";
        "itemWithTag:" => item_with_tag, c"@24@0:8q16";
        "itemWithTitle:" => item_with_title, c"@24@0:8@16";
        "indexOfItemWithTitle:" => index_of_item_with_title, c"q24@0:8@16";
        "delegate" => menu_delegate, c"@16@0:8";
        "setDelegate:" => set_menu_delegate, c"v24@0:8@16";
        "supermenu" => supermenu, c"@16@0:8";
        "autoenablesItems" => autoenables_items, c"c16@0:8";
        "setAutoenablesItems:" => set_autoenables_items, c"v20@0:8c16";
        // FIXME (ACCURACY): kept and read back; menus lay out left to right
        // whatever it says.
        "userInterfaceLayoutDirection" => crate::props::get_integer, c"q16@0:8";
        "setUserInterfaceLayoutDirection:" => crate::props::set_integer, c"v24@0:8q16";
        "cancelTracking" => cancel_tracking, c"v16@0:8";
        "cancelTrackingWithoutAnimation" => cancel_tracking, c"v16@0:8";
        "allowsContextMenuPlugIns" => allows_context_menu_plug_ins, c"c16@0:8";
        "setAllowsContextMenuPlugIns:" => set_allows_context_menu_plug_ins, c"v20@0:8c16";
        "setMinimumWidth:" => ignored_width, c"v24@0:8d16";
        "minimumWidth" => zero_width, c"d16@0:8";
        "update" => update, c"v16@0:8";
        "performKeyEquivalent:" => perform_key_equivalent, c"c24@0:8@16";
        "performActionForItemAtIndex:" => perform_action_for_item_at_index, c"v24@0:8q16";
        "setSubmenu:forItem:" => ignored_object, c"v32@0:8@16@24";
        "font" => menu_font, c"@16@0:8";
        "setFont:" => crate::props::set_retained, c"v24@0:8@16";
    });

    let item = objc::class::lookup(c"NSMenuItem").expect("declared before its methods");
    class_methods!(item, {
        "separatorItem" => separator_item, c"@16@0:8";
        "sectionHeaderWithTitle:" => section_header, c"@24@0:8@16";
        "usesUserKeyEquivalents" => uses_user_key_equivalents, c"c16@0:8";
        "setUsesUserKeyEquivalents:" => set_uses_user_key_equivalents, c"v20@0:8c16";
    });
    properties!(menu, {
        retained "appearance", "setAppearance:";
    });
    properties!(item, {
        retained "badge", "setBadge:";
        copied "identifier", "setIdentifier:";
    });
    let badge = objc::class::lookup(c"NSMenuItemBadge").expect("declared before its methods");
    methods!(badge, {
        "initWithString:" => init_badge_with_string, c"@24@0:8@16";
        "stringValue" => props::get_object, c"@16@0:8";
    });
    methods!(item, {
        "dealloc" => item_dealloc, c"v16@0:8";
        "init" => init_plain_item, c"@16@0:8";
        "initWithTitle:action:keyEquivalent:" => init_item, c"@40@0:8@16:24@32";
        "isAlternate" => is_alternate, c"c16@0:8";
        "setAlternate:" => set_alternate, c"v20@0:8c16";
        "indentationLevel" => indentation_level, c"q16@0:8";
        "setIndentationLevel:" => set_indentation_level, c"v24@0:8q16";
        "title" => item_title, c"@16@0:8";
        "setTitle:" => set_item_title, c"v24@0:8@16";
        "action" => item_action, c":16@0:8";
        "setAction:" => set_item_action, c"v24@0:8:16";
        "target" => item_target, c"@16@0:8";
        "setTarget:" => set_item_target, c"v24@0:8@16";
        "submenu" => item_submenu, c"@16@0:8";
        "setSubmenu:" => set_item_submenu, c"v24@0:8@16";
        "menu" => item_menu, c"@16@0:8";
        "setMenu:" => set_item_menu, c"v24@0:8@16";
        "keyEquivalent" => key_equivalent, c"@16@0:8";
        "setKeyEquivalent:" => set_key_equivalent, c"v24@0:8@16";
        "tag" => item_tag, c"q16@0:8";
        "setTag:" => set_item_tag, c"v24@0:8q16";
        "state" => item_state, c"q16@0:8";
        "setState:" => set_item_state, c"v24@0:8q16";
        "isEnabled" => is_enabled, c"c16@0:8";
        "setEnabled:" => set_enabled, c"v20@0:8c16";
        "isHidden" => is_hidden, c"c16@0:8";
        "setHidden:" => set_hidden, c"v20@0:8c16";
        "allowsKeyEquivalentWhenHidden" => allows_key_equivalent_when_hidden, c"c16@0:8";
        "setAllowsKeyEquivalentWhenHidden:" => set_allows_key_equivalent_when_hidden, c"v20@0:8c16";
        "allowsAutomaticKeyEquivalentLocalization" => allows_automatic_key_equivalent_localization,
            c"c16@0:8";
        "setAllowsAutomaticKeyEquivalentLocalization:"
            => set_allows_automatic_key_equivalent_localization, c"v20@0:8c16";
        "allowsAutomaticKeyEquivalentMirroring" => allows_automatic_key_equivalent_mirroring,
            c"c16@0:8";
        "setAllowsAutomaticKeyEquivalentMirroring:"
            => set_allows_automatic_key_equivalent_mirroring, c"v20@0:8c16";
        "setKeyEquivalentModifierMask:" => set_key_equivalent_modifier_mask, c"v24@0:8Q16";
        "keyEquivalentModifierMask" => key_equivalent_modifier_mask, c"Q16@0:8";
        "userKeyEquivalent" => user_key_equivalent, c"@16@0:8";
        "userKeyEquivalentModifierMask" => user_key_equivalent_modifier_mask, c"Q16@0:8";
        "copyWithZone:" => copy_item, c"@24@0:8^v16";
        "isSeparatorItem" => is_separator_item, c"c16@0:8";
        "isSectionHeader" => is_section_header, c"c16@0:8";
        "hasSubmenu" => has_submenu, c"c16@0:8";
        "toolTip" => item_tool_tip, c"@16@0:8";
        "setToolTip:" => set_item_tool_tip, c"v24@0:8@16";
        "image" => item_image, c"@16@0:8";
        "setImage:" => set_item_image, c"v24@0:8@16";
        "view" => item_view, c"@16@0:8";
        "setView:" => set_item_view, c"v24@0:8@16";
        "setOnStateImage:" => ignored_object, c"v24@0:8@16";
        "setOffStateImage:" => ignored_object, c"v24@0:8@16";
        "setMixedStateImage:" => ignored_object, c"v24@0:8@16";
        "setRepresentedObject:" => set_represented_object, c"v24@0:8@16";
        "representedObject" => represented_object, c"@16@0:8";
        "attributedTitle" => crate::props::get_object, c"@16@0:8";
        "setAttributedTitle:" => set_attributed_title, c"v24@0:8@16";
    });
}

// What the chrome reads off a menu, and what choosing an item does.

/// `[NSApp mainMenu]`, or nil.
pub(crate) fn main_menu() -> Id {
    let app = crate::application::shared();
    if app.is_null() {
        return app;
    }
    // SAFETY: `-mainMenu` is `id (id, SEL)` on the application.
    unsafe { objc::msg_send!(app, objc::sel::get("mainMenu"); Id) }
}

fn is_menu_item(object: Id) -> bool {
    // SAFETY: null or an object this runtime allocated.
    unsafe { objc::object::class_of(object) }.is_some_and(|c| {
        objc::class::lookup(c"NSMenuItem").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    })
}

fn is_menu(object: Id) -> bool {
    // SAFETY: null or an object this runtime allocated.
    unsafe { objc::object::class_of(object) }.is_some_and(|c| {
        objc::class::lookup(c"NSMenu").is_some_and(|k| c.chain().any(|x| std::ptr::eq(x, k)))
    })
}

/// A menu's items that are shown: neither hidden nor alternates.
pub(crate) fn shown_items(menu: Id) -> Vec<Id> {
    if !is_menu(menu) {
        return Vec::new();
    }
    items_of(menu)
        .values
        .iter()
        .map(|value| *value as Id)
        .filter(|item| is_menu_item(*item))
        .filter(|item| item_of(*item).hidden == 0 && item_of(*item).alternate == 0)
        .collect()
}

fn string_of(object: Id) -> String {
    match object.is_null() {
        true => String::new(),
        // SAFETY: an `NSString`.
        false => {
            String::from_utf8_lossy(&unsafe { foundation::string::bytes(object) }).into_owned()
        }
    }
}

/// The title an item shows: its own, or its submenu's when it has none.
pub(crate) fn display_title(item: Id) -> String {
    let own = string_of(item_of(item).title);
    match own.is_empty() && !item_of(item).submenu.is_null() {
        true => string_of(menu_of(item_of(item).submenu).title),
        false => own,
    }
}

pub(crate) fn submenu_of(item: Id) -> Id {
    item_of(item).submenu
}

pub(crate) fn is_separator(item: Id) -> bool {
    item_of(item).separator != 0
}

pub(crate) fn state_of(item: Id) -> isize {
    item_of(item).state
}

pub(crate) fn indentation(item: Id) -> isize {
    item_of(item).indentation
}

/// `-setSeparatorItem` has no setter of AppKit's; a nib says so with a flag.
pub(crate) fn mark_separator(item: Id) {
    item_of(item).separator = 1;
}

/// The item's key equivalent and its `NSEventModifierFlags`.
pub(crate) fn key_equivalent_of(item: Id) -> (String, u64) {
    let item = item_of(item);
    (string_of(item.key_equivalent), item.modifier_mask as u64)
}

/// The item's key equivalent as a Mac menu shows it.
pub(crate) fn shortcut_label(item: Id) -> String {
    let (key, mask) = key_equivalent_of(item);
    use crate::keymap::flags;
    chrome::menu::shortcut_label(
        &key,
        chrome::menu::Modifiers {
            command: mask & flags::COMMAND != 0,
            shift: mask & flags::SHIFT != 0,
            option: mask & flags::OPTION != 0,
            control: mask & flags::CONTROL != 0,
        },
    )
}

/// The effective action selector for `item`, dispatched through `-action` so
/// guest subclasses overriding `-action` behave consistently everywhere.
fn effective_action(item: Id) -> Sel {
    let Some(held_item) = Retained::new(item) else {
        return std::ptr::null();
    };
    // SAFETY: `-action` is `SEL (id, SEL)` on a retained `NSMenuItem`.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> Sel = std::mem::transmute(objc::msg::entry());
        f(held_item.0, objc::sel::get("action"))
    })
}

/// The object an item's action goes to: its target, or the first responder
/// in the application's chain that implements the action.
fn target_of_for_action(item: Id, action: Sel) -> Option<Retained> {
    if action.is_null() {
        return None;
    }
    match load_item_target(item) {
        ItemTarget::Unset => {
            let resolved = crate::responder::target_for_action(action, std::ptr::null_mut());
            Retained::new(resolved)
        }
        ItemTarget::Live(target) => {
            let resolved = crate::responder::target_for_action(action, target.0);
            if resolved == target.0 {
                Some(target)
            } else {
                Retained::new(resolved)
            }
        }
        ItemTarget::Deallocated => None,
    }
}

/// Whether `object` implements `sel`.
fn implements(object: Id, sel: Sel) -> bool {
    // SAFETY: a live object this runtime allocated.
    unsafe { objc::object::class_of(object) }.is_some_and(|c| c.method(sel).is_some())
}

/// Whether an item may participate in key-equivalent search: non-alternate,
/// and either visible or explicitly allowing shortcuts while hidden.
fn key_equivalent_eligible(item: Id) -> bool {
    is_menu_item(item)
        && item_of(item).alternate == 0
        && (item_of(item).hidden == 0 || item_of(item).key_equivalent_when_hidden != 0)
}

/// Whether `item` currently belongs to `root` or any of its descendant submenus.
pub(crate) fn item_in_menu_hierarchy(root: Id, item: Id) -> bool {
    if !is_menu(root) || !is_menu_item(item) {
        return false;
    }
    let Some(menu) = load_item_menu(item) else {
        return false;
    };
    if !is_menu(menu.0)
        || !items_of(menu.0).values.contains(&(item as *const c_void))
        || item_menu_address(item) != menu.0
    {
        return false;
    }
    let mut current = menu.0;
    for _ in 0..=16 {
        if current == root {
            return true;
        }
        let Some(holder) = load_submenu_holder(current) else {
            return false;
        };
        let Some(parent) = load_item_menu(holder.0) else {
            return false;
        };
        if !is_menu(parent.0)
            || !items_of(parent.0)
                .values
                .contains(&(holder.0 as *const c_void))
            || item_menu_address(holder.0) != parent.0
            || item_of(holder.0).submenu != current
        {
            return false;
        }
        current = parent.0;
    }
    false
}

fn item_still_in_menu_hierarchy(root: Id, menu: Id, item: Id) -> bool {
    if !is_menu(root) || !is_menu(menu) {
        return false;
    }
    if !items_of(menu).values.contains(&(item as *const c_void)) || item_menu_address(item) != menu
    {
        return false;
    }
    let mut current = menu;
    for _ in 0..=16 {
        if current == root {
            return true;
        }
        let Some(holder) = load_submenu_holder(current) else {
            return false;
        };
        let Some(parent) = load_item_menu(holder.0) else {
            return false;
        };
        if !is_menu(parent.0)
            || !items_of(parent.0)
                .values
                .contains(&(holder.0 as *const c_void))
            || item_menu_address(holder.0) != parent.0
            || item_of(holder.0).submenu != current
            || !key_equivalent_eligible(holder.0)
        {
            return false;
        }
        current = parent.0;
    }
    false
}

/// Validate a shortcut leaf item and return the exact `(action, target, automatic)`
/// tuple that passed validation (requiring a resolved, retained target so nil-target
/// dispatch cannot retarget after `NSMenuWillSendActionNotification`).
fn validate_shortcut_item(item: Id) -> Option<(Sel, Retained, bool)> {
    let _held_item = Retained::new(item)?;
    let action = effective_action(item);
    let (enabled, submenu) = {
        let body = item_of(item);
        (body.enabled, body.submenu)
    };
    if !submenu.is_null() || action.is_null() {
        return None;
    }
    let held_menu = load_item_menu(item);
    let menu = held_menu.as_ref().map_or(std::ptr::null_mut(), |m| m.0);
    let automatic = is_menu(menu) && menu_of(menu).no_autoenable == 0;
    if matches!(load_item_target(item), ItemTarget::Deallocated) {
        return None;
    }
    if !automatic {
        if enabled == 0 {
            return None;
        }
        let target = target_of_for_action(item, action)?;
        return Some((action, target, false));
    }
    let held_target = target_of_for_action(item, action)?;
    let target = held_target.0;
    for validator in ["validateMenuItem:", "validateUserInterfaceItem:"] {
        let sel = objc::sel::get(validator);
        if implements(target, sel) {
            // SAFETY: both validators are `BOOL (id, SEL, id)`.
            let ok = darwin::call_as_darwin!(unsafe {
                let f: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                    std::mem::transmute(objc::msg::entry());
                f(target, sel, item) != 0
            });
            return ok.then_some((action, held_target, true));
        }
    }
    Some((action, held_target, true))
}

/// Whether choosing the item would do anything, as AppKit decides it: an
/// item in a menu that enables its items is enabled when something takes
/// its action and, if that asks to, agrees.
pub(crate) fn is_item_enabled(item: Id) -> bool {
    let Some(_held_item) = Retained::new(item) else {
        return false;
    };
    let action = effective_action(item);
    // Read mutable fields after overridable `-action` so mutations inside the
    // getter are reflected accurately.
    let (enabled, submenu) = {
        let body = item_of(item);
        (body.enabled, body.submenu)
    };
    let held_menu = load_item_menu(item);
    let menu = held_menu.as_ref().map_or(std::ptr::null_mut(), |m| m.0);
    let automatic = is_menu(menu) && menu_of(menu).no_autoenable == 0;
    // A pop-up button answers for an item of its menu that has no action, and
    // manual enablement does not consult target validation.
    if !automatic || (action.is_null() && crate::popup::owns_menu(menu)) {
        return enabled != 0;
    }
    if !submenu.is_null() {
        return true;
    }
    if matches!(load_item_target(item), ItemTarget::Deallocated) {
        return false;
    }
    let Some(held_target) = target_of_for_action(item, action) else {
        return false;
    };
    let target = held_target.0;
    for validator in ["validateMenuItem:", "validateUserInterfaceItem:"] {
        let sel = objc::sel::get(validator);
        if implements(target, sel) {
            // SAFETY: both validators are `BOOL (id, SEL, id)`.
            return darwin::call_as_darwin!(unsafe {
                let f: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                    std::mem::transmute(objc::msg::entry());
                f(target, sel, item) != 0
            });
        }
    }
    true
}

/// Whether the item is enabled as it was last set, with no validation:
/// what a menu bar title shows, which is asked every frame.
pub(crate) fn is_enabled_flag(item: Id) -> bool {
    item_of(item).enabled != 0 || !item_of(item).submenu.is_null()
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

    fn into_owned(self) -> Id {
        let ptr = self.0;
        std::mem::forget(self);
        ptr
    }

    fn into_autoreleased(self) -> Id {
        objc::arc::autorelease(self.into_owned())
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

/// Zeroing weak slot for unretained menu item targets, paired with a weak slot
/// on the owning item so address reuse cannot inherit a stale target.
struct WeakSlot(*mut Id);

// SAFETY: `objc::arc` weak table operations are synchronized internally.
unsafe impl Send for WeakSlot {}

impl WeakSlot {
    fn new(target: Id) -> Self {
        let slot = Box::into_raw(Box::new(std::ptr::null_mut::<c_void>()));
        objc::arc::init_weak(slot, target);
        Self(slot)
    }

    fn store(&mut self, target: Id) {
        objc::arc::store_weak(self.0, target);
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

impl Drop for WeakSlot {
    fn drop(&mut self) {
        objc::arc::destroy_weak(self.0);
        // SAFETY: allocated by `Box::into_raw` in `WeakSlot::new`.
        unsafe { drop(Box::from_raw(self.0)) };
    }
}

struct WeakPairEntry {
    owner: WeakSlot,
    value: WeakSlot,
}

enum ItemTarget {
    Unset,
    Live(Retained),
    Deallocated,
}

fn item_targets() -> &'static std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>> {
    static TARGETS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    > = std::sync::OnceLock::new();
    TARGETS.get_or_init(Default::default)
}

fn menu_delegates() -> &'static std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>> {
    static DELEGATES: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    > = std::sync::OnceLock::new();
    DELEGATES.get_or_init(Default::default)
}

fn submenu_holders() -> &'static std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>> {
    static HOLDERS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    > = std::sync::OnceLock::new();
    HOLDERS.get_or_init(Default::default)
}

fn item_menus() -> &'static std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>> {
    static MENUS: std::sync::OnceLock<
        std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    > = std::sync::OnceLock::new();
    MENUS.get_or_init(Default::default)
}

fn forget_weak_pair(
    table: &std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    owner: Id,
) {
    if owner.is_null() {
        return;
    }
    let removed = table
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(owner as usize));
    drop(removed);
}

fn set_weak_pair(
    table: &std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    owner: Id,
    value: Id,
) {
    if owner.is_null() {
        return;
    }
    let dead = {
        let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
        let mut dead_keys = Vec::new();
        for (&key, entry) in map.iter() {
            if key != owner as usize && entry.owner.address().is_null() {
                dead_keys.push(key);
            }
        }
        let mut dead = Vec::with_capacity(dead_keys.len() + usize::from(value.is_null()));
        for key in dead_keys {
            if let Some(removed) = map.remove(&key) {
                dead.push(removed);
            }
        }
        if value.is_null() {
            if let Some(removed) = map.remove(&(owner as usize)) {
                dead.push(removed);
            }
        } else if let Some(entry) = map.get_mut(&(owner as usize)) {
            entry.owner.store(owner);
            entry.value.store(value);
        } else {
            map.insert(
                owner as usize,
                WeakPairEntry {
                    owner: WeakSlot::new(owner),
                    value: WeakSlot::new(value),
                },
            );
        }
        dead
    };
    drop(dead);
}

fn weak_pair_address(
    table: &std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    owner: Id,
) -> Id {
    if owner.is_null() {
        return std::ptr::null_mut();
    }
    let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = map.get(&(owner as usize)) else {
        return std::ptr::null_mut();
    };
    if entry.owner.address() != owner {
        let stale = map.remove(&(owner as usize));
        drop(map);
        drop(stale);
        return std::ptr::null_mut();
    }
    entry.value.address()
}

fn load_weak_pair(
    table: &std::sync::Mutex<std::collections::HashMap<usize, WeakPairEntry>>,
    owner: Id,
) -> Option<Retained> {
    if owner.is_null() {
        return None;
    }
    let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.get(&(owner as usize))?;
    if entry.owner.address() != owner {
        let stale = map.remove(&(owner as usize));
        drop(map);
        drop(stale);
        return None;
    }
    entry.value.load_retained()
}

fn set_weak_item_target(item: Id, target: Id) {
    set_weak_pair(item_targets(), item, target);
}

fn item_target_address(item: Id) -> Id {
    weak_pair_address(item_targets(), item)
}

fn set_weak_menu_delegate(menu: Id, delegate: Id) {
    set_weak_pair(menu_delegates(), menu, delegate);
}

fn set_weak_submenu_holder(submenu: Id, holder: Id) {
    set_weak_pair(submenu_holders(), submenu, holder);
}

fn submenu_holder_address(submenu: Id) -> Id {
    weak_pair_address(submenu_holders(), submenu)
}

fn set_weak_item_menu(item: Id, menu: Id) {
    set_weak_pair(item_menus(), item, menu);
}

fn item_menu_address(item: Id) -> Id {
    weak_pair_address(item_menus(), item)
}

fn load_item_menu(item: Id) -> Option<Retained> {
    load_weak_pair(item_menus(), item)
}

fn load_submenu_holder(submenu: Id) -> Option<Retained> {
    load_weak_pair(submenu_holders(), submenu)
}

fn load_menu_delegate(menu: Id) -> Option<Retained> {
    load_weak_pair(menu_delegates(), menu)
}

fn load_item_target(item: Id) -> ItemTarget {
    if item.is_null() {
        return ItemTarget::Unset;
    }
    let mut map = item_targets().lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = map.get(&(item as usize)) else {
        return ItemTarget::Unset;
    };
    if entry.owner.address() != item {
        let stale = map.remove(&(item as usize));
        drop(map);
        drop(stale);
        return ItemTarget::Unset;
    }
    match entry.value.load_retained() {
        Some(held) => ItemTarget::Live(held),
        None => ItemTarget::Deallocated,
    }
}

/// Send the menu's delegate `selector` with the menu, if it implements it.
fn tell_delegate(menu: Id, selector: &str) {
    if !is_menu(menu) {
        return;
    }
    let Some(_held_menu) = Retained::new(menu) else {
        return;
    };
    let Some(delegate) = load_menu_delegate(menu) else {
        return;
    };
    let sel = objc::sel::get(selector);
    if !implements(delegate.0, sel) {
        return;
    }
    // SAFETY: each delegate message here is `void (id, SEL, NSMenu *)`.
    darwin::call_as_darwin!(unsafe {
        objc::msg_send!(delegate.0, sel, menu => Id; ());
    });
}

/// The items of a menu about to open, after its delegate has had the chance
/// to rebuild them, each retained for the caller - see [`release_items`].
pub(crate) fn prepare(menu: Id) -> Vec<Id> {
    let _held_menu = if menu.is_null() {
        None
    } else {
        let Some(held) = Retained::new(menu) else {
            return Vec::new();
        };
        Some(held)
    };
    tell_delegate(menu, "menuNeedsUpdate:");
    // A program may set its menus after launching; AppKit adds to them too.
    add_full_screen_item();
    shown_items(menu)
        .into_iter()
        .filter_map(|item| {
            // SAFETY: each shown item is a live or deallocating object.
            unsafe { objc::arc::retain_if_alive(item) }
        })
        .collect()
}

pub(crate) fn release_items(items: Vec<Id>) {
    items.into_iter().for_each(objc::arc::release);
}

pub(crate) fn will_open(menu: Id) {
    tell_delegate(menu, "menuWillOpen:");
}

pub(crate) fn did_close(menu: Id) {
    tell_delegate(menu, "menuDidClose:");
}

/// Choose `item`: its action is sent to its target, bracketed by the two
/// notifications AppKit posts about it.
pub(crate) fn perform(item: Id) {
    let _ = perform_checked(item);
}

fn perform_resolved(item: Id, action: Sel, target: Option<Retained>) -> bool {
    let Some(_held_item) = Retained::new(item) else {
        return false;
    };
    if action.is_null() {
        return false;
    }
    let held_menu = load_item_menu(item);
    let menu = held_menu.as_ref().map_or(std::ptr::null_mut(), |m| m.0);
    let key = foundation::string::from_str("MenuItem");
    let user_info = corefoundation::collections::new_dictionary(
        &[(
            key as corefoundation::base::CFTypeRef,
            item as corefoundation::base::CFTypeRef,
        )],
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    ) as Id;
    objc::arc::release(key);
    let _held_user_info = Retained(user_info);
    foundation::notification::post("NSMenuWillSendActionNotification", menu, user_info);
    let target_ptr = target.as_ref().map_or(std::ptr::null_mut(), |t| t.0);
    let dispatched = send_action(action, target_ptr, item);
    foundation::notification::post("NSMenuDidSendActionNotification", menu, user_info);
    dispatched
}

fn perform_checked(item: Id) -> bool {
    let Some(_held_item) = Retained::new(item) else {
        return false;
    };
    let action = effective_action(item);
    if action.is_null() {
        return false;
    }
    let target = match load_item_target(item) {
        ItemTarget::Unset => None,
        ItemTarget::Live(held_target) => Some(held_target),
        ItemTarget::Deallocated => return false,
    };
    perform_resolved(item, action, target)
}

fn send_action(action: Sel, target: Id, sender: Id) -> bool {
    let app = crate::application::shared();
    if action.is_null() || app.is_null() {
        return false;
    }
    let Some(_held_app) = Retained::new(app) else {
        return false;
    };
    let _held_target = if target.is_null() {
        None
    } else {
        let Some(held) = Retained::new(target) else {
            return false;
        };
        Some(held)
    };
    let _held_sender = if sender.is_null() {
        None
    } else {
        let Some(held) = Retained::new(sender) else {
            return false;
        };
        Some(held)
    };
    // SAFETY: `-sendAction:to:from:` is `BOOL (id, SEL, SEL, id, id)`.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Sel, Id, Id) -> u8 =
            std::mem::transmute(objc::msg::entry());
        f(
            app,
            objc::sel::get("sendAction:to:from:"),
            action,
            target,
            sender,
        ) != 0
    })
}

// The item AppKit adds for full screen, which a program's own menus never
// carry: Apple puts it in on the program's behalf.

/// The menu the full-screen item last went into, so an item a program took
/// out is not put back each time a menu opens.
static FULL_SCREEN_MENU: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// `id (id, SEL)`, for the handful of getters read here.
fn send_id(receiver: Id, selector: &str) -> Id {
    // SAFETY: every selector passed here is a getter of that shape.
    unsafe { objc::msg_send!(receiver, objc::sel::get(selector); Id) }
}

/// Whether any item under `menu` already sends `action`.
fn sends_action(menu: Id, action: Sel, depth: usize) -> bool {
    if depth > 16 || !is_menu(menu) {
        return false;
    }
    items_of(menu).values.iter().any(|value| {
        let item = *value as Id;
        is_menu_item(item)
            && (std::ptr::eq(item_of(item).action, action)
                || sends_action(item_of(item).submenu, action, depth + 1))
    })
}

/// A top-level menu titled View, which AppKit prefers to the Window menu.
fn view_menu(root: Id) -> Id {
    shown_items(root)
        .into_iter()
        .map(submenu_of)
        .find(|menu| is_menu(*menu) && string_of(menu_of(*menu).title) == "View")
        .unwrap_or(std::ptr::null_mut())
}

/// `NSFullScreenMenuItemEverywhere` set to NO is the user's way of keeping
/// AppKit's item out; unset means AppKit adds it.
fn full_screen_item_refused() -> bool {
    default_is_no("NSFullScreenMenuItemEverywhere")
}

/// Whether the user default `key` is set, and to NO.
pub(crate) fn default_is_no(key: &str) -> bool {
    let Some(class) = objc::class::lookup(c"NSUserDefaults") else {
        return false;
    };
    let defaults = send_id(objc::class::ptr(class) as Id, "standardUserDefaults");
    if defaults.is_null() {
        return false;
    }
    let key = foundation::string::from_str(key);
    // SAFETY: `-objectForKey:` is `id (id, SEL, id)` and `-boolForKey:` is
    // `BOOL (id, SEL, id)`.
    let (set, on) = unsafe {
        let object: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            std::mem::transmute(objc::msg::entry());
        let flag: unsafe extern "C" fn(Id, Sel, Id) -> u8 = std::mem::transmute(objc::msg::entry());
        (
            !object(defaults, objc::sel::get("objectForKey:"), key).is_null(),
            flag(defaults, objc::sel::get("boolForKey:"), key) != 0,
        )
    };
    objc::arc::release(key);
    set && !on
}

/// Put "Enter Full Screen" (Control-Command-F) where AppKit does: at the end
/// of the View menu, or after Minimize and Zoom in the Window menu when there
/// is no View menu. The window's `-validateMenuItem:` keeps the title in step
/// with the window.
pub(crate) fn add_full_screen_item() {
    let root = main_menu();
    let action = objc::sel::get("toggleFullScreen:");
    if !is_menu(root) || sends_action(root, action, 0) || full_screen_item_refused() {
        return;
    }
    let view = view_menu(root);
    let menu = match view.is_null() {
        true => send_id(crate::application::shared(), "windowsMenu"),
        false => view,
    };
    let order = std::sync::atomic::Ordering::Relaxed;
    if !is_menu(menu) || FULL_SCREEN_MENU.swap(menu as usize, order) == menu as usize {
        return;
    }
    let Some(class) = objc::class::lookup(c"NSMenuItem") else {
        return;
    };
    let item = objc::object::create_instance(class, 0);
    let (title, key) = (
        foundation::string::from_str("Enter Full Screen"),
        foundation::string::from_str("f"),
    );
    // SAFETY: each prototype is the one its selector declares.
    unsafe {
        init_item(
            item,
            objc::sel::get("initWithTitle:action:keyEquivalent:"),
            title,
            action,
            key,
        )
    };
    objc::arc::release(title);
    objc::arc::release(key);
    use crate::keymap::flags;
    item_of(item).modifier_mask = (flags::CONTROL | flags::COMMAND) as usize;
    let list = &items_of(menu).values;
    let at = match view.is_null() {
        // After the last of Minimize and Zoom, or first when neither is there.
        true => {
            let window_actions = [
                objc::sel::get("performMiniaturize:"),
                objc::sel::get("performZoom:"),
            ];
            list.iter()
                .rposition(|value| {
                    is_menu_item(*value as Id)
                        && window_actions.contains(&item_of(*value as Id).action)
                })
                .map_or(0, |at| at + 1)
        }
        // At the end of the View menu, set off from what the program put there.
        false => {
            if list.last().is_some_and(|last| !is_separator(*last as Id)) {
                let separator = send_id(objc::class::ptr(class) as Id, "separatorItem");
                // SAFETY: `-addItem:` is `void (id, SEL, id)`.
                unsafe { add_item(menu, objc::sel::get("addItem:"), separator) };
            }
            items_of(menu).values.len()
        }
    };
    // SAFETY: `-insertItem:atIndex:` is `void (id, SEL, id, NSInteger)`.
    unsafe {
        insert_item(
            menu,
            objc::sel::get("insertItem:atIndex:"),
            item,
            at as isize,
        )
    };
    objc::arc::release(item);
}

/// The modifiers a key equivalent is compared by.
const EQUIVALENT_MODIFIERS: u64 = crate::keymap::flags::SHIFT
    | crate::keymap::flags::CONTROL
    | crate::keymap::flags::OPTION
    | crate::keymap::flags::COMMAND;

/// Whether an item with key equivalent `key` and modifier mask `mask` is what
/// a key press of `characters` (ignoring modifiers) with `modifiers` held
/// means.
pub(crate) fn matches_key_equivalent(
    key: &str,
    mask: u64,
    characters: &str,
    modifiers: u64,
) -> bool {
    let mut chars = key.chars();
    let (Some(wanted), None) = (chars.next(), chars.next()) else {
        return false;
    };
    let mut required = mask & EQUIVALENT_MODIFIERS;
    // An upper-case equivalent is the shifted key.
    if wanted.is_alphabetic() && wanted.is_uppercase() {
        required |= crate::keymap::flags::SHIFT;
    }
    let mut pressed = characters.chars();
    let (Some(pressed), None) = (pressed.next(), pressed.next()) else {
        return false;
    };
    let same_key = wanted.to_lowercase().eq(pressed.to_lowercase())
        // Return and Enter are one key equivalent.
        || (matches!(wanted, '\r' | '\u{3}') && matches!(pressed, '\r' | '\u{3}'));
    same_key && modifiers & EQUIVALENT_MODIFIERS == required
}

enum Equivalent {
    /// The matched item and its retained owning menu.
    Item(Retained, Retained),
    /// The menu whose delegate named a target and action for the key.
    Delegated(Retained, Option<Retained>, Sel),
}

/// `-menuHasKeyEquivalent:forEvent:target:action:`, asked before the menu's
/// own items. NO leaves the search to the items; Qt relies on that.
fn delegated_key_equivalent(menu: Id, event: Id) -> Option<Equivalent> {
    let held_menu = Retained::new(menu)?;
    let delegate = load_menu_delegate(menu)?;
    let sel = objc::sel::get("menuHasKeyEquivalent:forEvent:target:action:");
    if !implements(delegate.0, sel) {
        return None;
    }
    let mut target: Id = std::ptr::null_mut();
    let mut action: Sel = std::ptr::null();
    // SAFETY: `BOOL (id, SEL, NSMenu *, NSEvent *, id *, SEL *)`.
    let has = darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id, Id, *mut Id, *mut Sel) -> u8 =
            std::mem::transmute(objc::msg::entry());
        f(
            delegate.0,
            sel,
            menu,
            event,
            &raw mut target,
            &raw mut action,
        )
    });
    if has == 0 {
        return None;
    }
    let held_target = if target.is_null() {
        None
    } else {
        Some(Retained::new(target)?)
    };
    Some(Equivalent::Delegated(held_menu, held_target, action))
}

/// The first item, depth first, whose key equivalent is this key press.
fn find_key_equivalent(
    menu: Id,
    event: Id,
    characters: &str,
    modifiers: u64,
    depth: usize,
) -> Option<Equivalent> {
    if depth > 16 || !is_menu(menu) {
        return None;
    }
    let held_menu = Retained::new(menu)?;
    if let Some(delegated) = delegated_key_equivalent(menu, event) {
        return Some(delegated);
    }
    let items: Vec<Retained> = items_of(menu)
        .values
        .iter()
        .map(|value| *value as Id)
        .filter(|item| key_equivalent_eligible(*item))
        .filter_map(Retained::new)
        .collect();
    for item in items {
        let still_eligible = items_of(menu).values.contains(&(item.0 as *const c_void))
            && item_menu_address(item.0) == menu
            && key_equivalent_eligible(item.0);
        if !still_eligible {
            continue;
        }
        let (submenu, key_equivalent, modifier_mask) = {
            let body = item_of(item.0);
            (body.submenu, body.key_equivalent, body.modifier_mask as u64)
        };
        if !submenu.is_null() {
            if let Some(held_submenu) = Retained::new(submenu)
                && let Some(found) =
                    find_key_equivalent(held_submenu.0, event, characters, modifiers, depth + 1)
            {
                // Revalidate that the parent item is still in `menu` and still
                // owns `held_submenu`: a submenu delegate may have detached it.
                let still_attached = items_of(menu).values.contains(&(item.0 as *const c_void))
                    && item_menu_address(item.0) == menu
                    && item_of(item.0).submenu == held_submenu.0
                    && key_equivalent_eligible(item.0);
                if still_attached {
                    return Some(found);
                }
            }
            continue;
        }
        let key = string_of(key_equivalent);
        if matches_key_equivalent(&key, modifier_mask, characters, modifiers) {
            return Some(Equivalent::Item(item, held_menu));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu(title: &str) -> Id {
        crate::bootstrap();
        let object =
            objc::object::create_instance(objc::class::lookup(c"NSMenu").expect("NSMenu"), 0);
        let title = foundation::string::from_str(title);
        // SAFETY: `-initWithTitle:` is `id (id, SEL, id)`.
        let initialized =
            unsafe { init_with_title(object, objc::sel::get("initWithTitle:"), title) };
        objc::arc::release(title);
        initialized
    }

    fn item(tag: isize) -> Id {
        crate::bootstrap();
        let object = objc::object::create_instance(
            objc::class::lookup(c"NSMenuItem").expect("NSMenuItem"),
            0,
        );
        // SAFETY: `-setTag:` is `void (id, SEL, NSInteger)`.
        unsafe { set_item_tag(object, objc::sel::get("setTag:"), tag) };
        object
    }

    #[test]
    fn an_item_a_menu_has_not_got_is_at_minus_one() {
        crate::bootstrap();
        let new = |class: &std::ffi::CStr| {
            objc::object::create_instance(objc::class::lookup(class).expect("declared"), 0)
        };
        let (menu, first, second) = (new(c"NSMenu"), new(c"NSMenuItem"), new(c"NSMenuItem"));
        item_of(second).tag = 7;
        let sel = objc::sel::get("indexOfItemWithTag:");
        // SAFETY: a menu and items made here.
        unsafe {
            add_item(menu, objc::sel::get("addItem:"), first);
            add_item(menu, objc::sel::get("addItem:"), second);
            assert_eq!(index_of_item_with_tag(menu, sel, 7), 1);
            assert_eq!(index_of_item_with_tag(menu, sel, 8), -1);
            let title = foundation::string::from_str("absent");
            assert_eq!(index_of_item_with_title(menu, sel, title), -1);
        }
    }

    #[test]
    fn the_item_array_outlives_the_items_leaving_the_menu() {
        crate::bootstrap();
        let new = |class: &std::ffi::CStr| {
            objc::object::create_instance(objc::class::lookup(class).expect("declared"), 0)
        };
        let menu = new(c"NSMenu");
        // SAFETY: a menu and items made here, sent methods they have.
        unsafe {
            for _ in 0..3 {
                add_item(menu, objc::sel::get("addItem:"), new(c"NSMenuItem"));
            }
            let items = menu_items(menu, objc::sel::get("itemArray"));
            remove_all_items(menu, objc::sel::get("removeAllItems"));
            assert_eq!(number_of_items(menu, objc::sel::get("numberOfItems")), 0);
            assert_eq!(crate::collection::elements(items).len(), 3);
        }
    }

    #[test]
    fn a_copied_menu_has_items_and_submenus_of_its_own() {
        crate::bootstrap();
        // SAFETY: menus and items made here, sent methods they have.
        unsafe {
            let new = |class: &std::ffi::CStr| {
                objc::object::create_instance(objc::class::lookup(class).expect("declared"), 0)
            };
            let (menu, item, submenu) = (new(c"NSMenu"), new(c"NSMenuItem"), new(c"NSMenu"));
            item_of(item).tag = 7;
            set_item_submenu(item, objc::sel::get("setSubmenu:"), submenu);
            add_item(menu, objc::sel::get("addItem:"), item);

            let copy = copy_menu(menu, objc::sel::get("copyWithZone:"), ptr::null_mut());
            let copied = item_at_index(copy, objc::sel::get("itemAtIndex:"), 0);
            assert_ne!(copied, item);
            assert_eq!(item_of(copied).tag, 7);
            assert_eq!(item_menu_address(copied), copy);
            assert_ne!(item_of(copied).submenu, submenu);
            assert_eq!(submenu_holder_address(item_of(copied).submenu), copied);
            assert_eq!(submenu_holder_address(submenu), item);
            assert_eq!(item_menu_address(item), menu);
        }
    }

    #[test]
    fn a_key_equivalent_is_its_key_and_exactly_its_modifiers() {
        use crate::keymap::flags::{CAPS_LOCK, COMMAND, CONTROL, OPTION, SHIFT};
        assert!(matches_key_equivalent("s", COMMAND, "s", COMMAND));
        assert!(!matches_key_equivalent("s", COMMAND, "s", COMMAND | SHIFT));
        assert!(!matches_key_equivalent("s", COMMAND, "s", CONTROL));
        assert!(!matches_key_equivalent("s", COMMAND, "d", COMMAND));
        // An upper-case equivalent is the shifted key.
        assert!(matches_key_equivalent("S", COMMAND, "s", COMMAND | SHIFT));
        assert!(matches_key_equivalent(
            "z",
            COMMAND | OPTION,
            "z",
            COMMAND | OPTION
        ));
        // Caps lock is not a modifier an equivalent is chosen by.
        assert!(matches_key_equivalent(
            "s",
            COMMAND,
            "s",
            COMMAND | CAPS_LOCK
        ));
        assert!(!matches_key_equivalent("", COMMAND, "s", COMMAND));
    }

    #[test]
    fn a_user_key_equivalent_splits_into_modifiers_and_key() {
        use crate::keymap::flags::{COMMAND, CONTROL, OPTION, SHIFT};
        let both = (COMMAND | OPTION) as usize;
        assert_eq!(parse_user_key_equivalent("@~s"), (both, "s"));
        assert_eq!(
            parse_user_key_equivalent("^$k"),
            ((CONTROL | SHIFT) as usize, "k")
        );
        assert_eq!(parse_user_key_equivalent("@@"), (COMMAND as usize, "@"));
        assert_eq!(parse_user_key_equivalent("x"), (0, "x"));
        assert_eq!(parse_user_key_equivalent(""), (0, ""));
    }

    #[test]
    fn an_item_without_a_user_shortcut_answers_an_empty_user_key_equivalent() {
        let item = item(0);
        // SAFETY: `-setTitle:` is `void (id, SEL, id)`; `-userKeyEquivalent` is
        // `id (id, SEL)`.
        let key = unsafe {
            let title = foundation::string::from_str("Rosemary Test Item With No Shortcut");
            set_item_title(item, objc::sel::get("setTitle:"), title);
            objc::arc::release(title);
            user_key_equivalent(item, objc::sel::get("userKeyEquivalent"))
        };
        assert!(!key.is_null());
        assert_eq!(string_of(key), "");
        objc::arc::release(item);
    }

    static SAVES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    static ALLOWED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(true);

    unsafe extern "C" fn save(_receiver: Id, _sel: Sel, _sender: Id) {
        SAVES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    unsafe extern "C" fn validate(_receiver: Id, _sel: Sel, _item: Id) -> u8 {
        ALLOWED.load(std::sync::atomic::Ordering::SeqCst) as u8
    }

    /// Command-S reaches a Save item two menus down, is refused while the
    /// target says the item is disabled, and is not taken by another key.
    #[test]
    fn a_key_equivalent_chooses_its_item_when_the_target_agrees() {
        crate::bootstrap();
        let class = objc::class::ptr(objc::class::lookup(c"NSApplication").expect("NSApplication"));
        // SAFETY: `+sharedApplication` is `id (Class, SEL)`.
        unsafe {
            objc::msg_send!(class as Id, objc::sel::get("sharedApplication"); Id);
        }
        let target_class = objc::class::allocate_pair(
            objc::class::lookup(c"NSObject"),
            c"RosemaryTestMenuTarget",
            0,
        )
        .expect("a class of this name is not declared elsewhere");
        target_class.add_method(
            objc::sel::get("rosemaryTestSave:"),
            save as objc::class::Imp,
            c"v24@0:8@16",
        );
        target_class.add_method(
            objc::sel::get("validateMenuItem:"),
            validate as objc::class::Imp,
            c"c24@0:8@16",
        );
        objc::class::register_pair(target_class);
        let target = objc::object::create_instance(target_class, 0);

        let root = menu("Main");
        let file = menu("File");
        let holder = item(0);
        let save_item = item(1);
        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            init_plain_item(save_item, objc::sel::get("init"));
            set_item_action(
                save_item,
                objc::sel::get("setAction:"),
                objc::sel::get("rosemaryTestSave:"),
            );
            set_item_target(save_item, objc::sel::get("setTarget:"), target);
            set_key_equivalent(
                save_item,
                objc::sel::get("setKeyEquivalent:"),
                foundation::string::from_str("s"),
            );
            set_item_submenu(holder, objc::sel::get("setSubmenu:"), file);
            add_item(root, objc::sel::get("addItem:"), holder);
            add_item(file, objc::sel::get("addItem:"), save_item);
        }
        let press = |characters: &str, modifiers: u64| {
            let event = crate::nsevent::make(crate::nsevent::Fields {
                kind: crate::nsevent::kind::KEY_DOWN,
                modifiers,
                characters: objc::arc::autorelease(foundation::string::from_str(characters)),
                ..crate::nsevent::Fields::default()
            });
            // SAFETY: `-performKeyEquivalent:` is `BOOL (id, SEL, NSEvent *)`.
            unsafe { perform_key_equivalent(root, objc::sel::get("performKeyEquivalent:"), event) }
        };
        let command = crate::keymap::flags::COMMAND;
        let before = SAVES.load(std::sync::atomic::Ordering::SeqCst);
        ALLOWED.store(true, std::sync::atomic::Ordering::SeqCst);
        assert_eq!(press("s", command), 1);
        assert_eq!(SAVES.load(std::sync::atomic::Ordering::SeqCst), before + 1);
        assert_eq!(press("d", command), 0, "no item has Command-D");

        ALLOWED.store(false, std::sync::atomic::Ordering::SeqCst);
        assert!(!is_item_enabled(save_item));
        assert_eq!(press("s", command), 0, "a disabled item is not chosen");
        assert_eq!(SAVES.load(std::sync::atomic::Ordering::SeqCst), before + 1);

        // A menu that does not enable its own items goes by the flag alone.
        // SAFETY: `-setAutoenablesItems:` is `void (id, SEL, BOOL)`.
        unsafe { set_autoenables_items(file, objc::sel::get("setAutoenablesItems:"), 0) };
        assert!(is_item_enabled(save_item));
        ALLOWED.store(true, std::sync::atomic::Ordering::SeqCst);
    }

    static PASTES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn paste(_receiver: Id, _sel: Sel, _sender: Id) {
        PASTES.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }

    /// As Qt answers for a shortcut the focused widget wants: taken, no action.
    unsafe extern "C" fn take_key(_: Id, _: Sel, _: Id, _: Id, _: *mut Id, _: *mut Sel) -> u8 {
        1
    }

    #[test]
    fn a_delegate_that_takes_a_key_equivalent_keeps_the_item_from_firing() {
        crate::bootstrap();
        let app = objc::class::ptr(objc::class::lookup(c"NSApplication").expect("NSApplication"));
        let class = objc::class::allocate_pair(
            objc::class::lookup(c"NSObject"),
            c"RosemaryTestKeyTaker",
            0,
        )
        .expect("a class of this name is not declared elsewhere");
        class.add_method(
            objc::sel::get("rosemaryTestPaste:"),
            paste as objc::class::Imp,
            c"v24@0:8@16",
        );
        class.add_method(
            objc::sel::get("menuHasKeyEquivalent:forEvent:target:action:"),
            take_key as objc::class::Imp,
            c"c48@0:8@16@24^@32^:40",
        );
        objc::class::register_pair(class);
        let taker = objc::object::create_instance(class, 0);
        let root = menu("Main");
        let paste_item = item(4);
        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            f(app as Id, objc::sel::get("sharedApplication"));
            init_plain_item(paste_item, objc::sel::get("init"));
            set_item_action(
                paste_item,
                objc::sel::get("setAction:"),
                objc::sel::get("rosemaryTestPaste:"),
            );
            set_item_target(paste_item, objc::sel::get("setTarget:"), taker);
            set_key_equivalent(
                paste_item,
                objc::sel::get("setKeyEquivalent:"),
                foundation::string::from_str("v"),
            );
            add_item(root, objc::sel::get("addItem:"), paste_item);
        }
        let press = || {
            let event = crate::nsevent::make(crate::nsevent::Fields {
                kind: crate::nsevent::kind::KEY_DOWN,
                modifiers: crate::keymap::flags::COMMAND,
                characters: objc::arc::autorelease(foundation::string::from_str("v")),
                ..crate::nsevent::Fields::default()
            });
            // SAFETY: `-performKeyEquivalent:` is `BOOL (id, SEL, NSEvent *)`.
            unsafe { perform_key_equivalent(root, objc::sel::get("performKeyEquivalent:"), event) }
        };
        let order = std::sync::atomic::Ordering::SeqCst;
        assert_eq!(press(), 1);
        assert_eq!(PASTES.load(order), 1);

        // SAFETY: `-setDelegate:` is `void (id, SEL, id)`.
        unsafe { set_menu_delegate(root, objc::sel::get("setDelegate:"), taker) };
        assert_eq!(press(), 1);
        assert_eq!(PASTES.load(order), 1);
    }

    /// An item nothing can take the action of is disabled, as AppKit greys
    /// out a menu item with nowhere to send it.
    #[test]
    fn an_action_nothing_implements_disables_its_item() {
        let file = menu("Edit");
        let orphan = item(3);
        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            init_plain_item(orphan, objc::sel::get("init"));
            set_item_action(
                orphan,
                objc::sel::get("setAction:"),
                objc::sel::get("rosemaryTestNobodyImplementsThis:"),
            );
            add_item(file, objc::sel::get("addItem:"), orphan);
        }
        assert!(!is_item_enabled(orphan));
        assert!(is_enabled_flag(orphan), "the flag itself is still set");
    }

    /// A separator answers `-isSeparatorItem` and an ordinary item does not,
    /// which is how a caller walking a menu tells a divider from something with a
    /// title to read.
    #[test]
    fn a_separator_says_so_and_an_ordinary_item_does_not() {
        crate::bootstrap();
        let class = objc::class::ptr(objc::class::lookup(c"NSMenuItem").expect("NSMenuItem")) as Id;
        // SAFETY: `+separatorItem` is `id (Class, SEL)`.
        let separator = unsafe { separator_item(class, objc::sel::get("separatorItem")) };
        let plain = item(1);
        // SAFETY: `-isSeparatorItem` is `BOOL (id, SEL)` on items of this crate's.
        unsafe {
            let sel = objc::sel::get("isSeparatorItem");
            assert_eq!(is_separator_item(separator, sel), 1);
            assert_eq!(is_separator_item(plain, sel), 0);
        }
        // And two separators are two items, so each can sit at its own index.
        let second = unsafe { separator_item(class, objc::sel::get("separatorItem")) };
        assert_ne!(separator, second);
    }

    /// `-hasSubmenu` and `-indexOfItemWithSubmenu:` are the pair a caller uses to
    /// find where a submenu was attached.
    #[test]
    fn a_submenu_is_found_by_the_item_holding_it() {
        let parent = menu("Parent");
        let child = menu("Child");
        let holder = item(7);
        let plain = item(8);
        // SAFETY: menus and items this test made.
        unsafe {
            assert_eq!(has_submenu(holder, objc::sel::get("hasSubmenu")), 0);
            set_item_submenu(holder, objc::sel::get("setSubmenu:"), child);
            assert_eq!(has_submenu(holder, objc::sel::get("hasSubmenu")), 1);
            add_item(parent, objc::sel::get("addItem:"), plain);
            add_item(parent, objc::sel::get("addItem:"), holder);
            assert_eq!(
                index_of_item_with_submenu(
                    parent,
                    objc::sel::get("indexOfItemWithSubmenu:"),
                    child
                ),
                1
            );
            // A submenu this menu does not hold is -1, not 0.
            assert_eq!(
                index_of_item_with_submenu(
                    parent,
                    objc::sel::get("indexOfItemWithSubmenu:"),
                    menu("Elsewhere")
                ),
                -1
            );
        }
    }

    /// A tag is found through a submenu, which is how a program reaches the item
    /// it wants from the main menu.
    #[test]
    fn an_item_is_found_by_tag_through_a_submenu() {
        let root = menu("Main");
        let file = menu("File");
        let holder = item(0);
        let wanted = item(42);

        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            set_item_submenu(holder, objc::sel::get("setSubmenu:"), file);
            add_item(root, objc::sel::get("addItem:"), holder);
            add_item(file, objc::sel::get("addItem:"), wanted);

            assert_eq!(
                item_with_tag(root, objc::sel::get("itemWithTag:"), 42),
                wanted
            );
            assert!(item_with_tag(root, objc::sel::get("itemWithTag:"), 7).is_null());
            // And the submenu knows the menu it hangs from, not the item.
            assert_eq!(supermenu(file, objc::sel::get("supermenu")), root);
        }
    }

    /// Adding, indexing and removing agree with each other.
    #[test]
    fn a_menus_items_are_the_ones_added_to_it() {
        let menu = menu("Edit");
        let first = item(1);
        let second = item(2);
        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            add_item(menu, objc::sel::get("addItem:"), first);
            insert_item(menu, objc::sel::get("insertItem:atIndex:"), second, 0);
            assert_eq!(number_of_items(menu, objc::sel::get("numberOfItems")), 2);
            assert_eq!(
                item_at_index(menu, objc::sel::get("itemAtIndex:"), 0),
                second
            );
            assert_eq!(
                index_of_item(menu, objc::sel::get("indexOfItem:"), first),
                1
            );

            remove_item(menu, objc::sel::get("removeItem:"), second);
            assert_eq!(number_of_items(menu, objc::sel::get("numberOfItems")), 1);
            assert_eq!(
                item_at_index(menu, objc::sel::get("itemAtIndex:"), 0),
                first
            );
            // An index outside the list is nil rather than a panic.
            assert!(item_at_index(menu, objc::sel::get("itemAtIndex:"), 9).is_null());
            // A removed item no longer names the menu it left.
            assert!(item_menu(second, objc::sel::get("menu")).is_null());
            remove_item_at_index(menu, objc::sel::get("removeItemAtIndex:"), 0);
            assert_eq!(number_of_items(menu, objc::sel::get("numberOfItems")), 0);
        }
    }

    fn titles(menu: Id) -> Vec<String> {
        shown_items(menu)
            .into_iter()
            .map(|item| match is_separator(item) {
                true => "-".to_owned(),
                false => display_title(item),
            })
            .collect()
    }

    fn titled(title: &str, action: &str) -> Id {
        let object = item(0);
        let title = foundation::string::from_str(title);
        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            init_plain_item(object, objc::sel::get("init"));
            set_item_title(object, objc::sel::get("setTitle:"), title);
            set_item_action(object, objc::sel::get("setAction:"), objc::sel::get(action));
        }
        objc::arc::release(title);
        object
    }

    /// A menu bar of `menus`, installed as the application's, whose Windows
    /// menu is `windows`.
    fn install_menu_bar(menus: &[Id], windows: Id) {
        crate::bootstrap();
        let class = objc::class::ptr(objc::class::lookup(c"NSApplication").expect("NSApplication"));
        // SAFETY: each message is the shape its selector declares.
        unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            let app = get(class as Id, objc::sel::get("sharedApplication"));
            let root = menu("Main");
            for submenu in menus {
                let holder = item(0);
                set_item_submenu(holder, objc::sel::get("setSubmenu:"), *submenu);
                add_item(root, objc::sel::get("addItem:"), holder);
            }
            set(app, objc::sel::get("setMainMenu:"), root);
            set(app, objc::sel::get("setWindowsMenu:"), windows);
        }
    }

    /// With no View menu, AppKit's item goes after Minimize and Zoom in the
    /// Window menu, once however often it is asked for, with AppKit's key.
    /// Given a View menu, it goes at the end of that instead.
    #[test]
    fn full_screen_item_joins_the_window_menu_or_the_view_menu() {
        let window = menu("Window");
        // SAFETY: each prototype is the one its selector declares.
        unsafe {
            for (title, action) in [
                ("Minimize", "performMiniaturize:"),
                ("Zoom", "performZoom:"),
                ("Bring All to Front", "arrangeInFront:"),
            ] {
                add_item(window, objc::sel::get("addItem:"), titled(title, action));
            }
        }
        install_menu_bar(&[menu("Edit"), window], window);
        add_full_screen_item();
        add_full_screen_item();
        assert_eq!(
            titles(window),
            [
                "Minimize",
                "Zoom",
                "Enter Full Screen",
                "Bring All to Front"
            ]
        );
        let added = shown_items(window)[2];
        assert_eq!(shortcut_label(added), "\u{2303}\u{2318}F");

        let view = menu("View");
        let other = menu("Window");
        // SAFETY: `-addItem:` is `void (id, SEL, id)`.
        unsafe {
            add_item(
                view,
                objc::sel::get("addItem:"),
                titled("Show Sidebar", "toggleSidebar:"),
            )
        };
        install_menu_bar(&[view, other], other);
        add_full_screen_item();
        assert_eq!(titles(view), ["Show Sidebar", "-", "Enter Full Screen"]);
        assert!(titles(other).is_empty());
    }

    static MENU_LIFETIME_MENU: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static MENU_LIFETIME_TARGET: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static MENU_LIFETIME_MENU_WEAK: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static MENU_LIFETIME_ITEM_WEAK: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static MENU_LIFETIME_TARGET_WEAK: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static MENU_LIFETIME_EVENTS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
    static MENU_LIFETIME_DEAD_OBSERVATIONS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    fn record_dead_menu_lifetime_slots() {
        use std::sync::atomic::Ordering;
        for slot_addr in [
            MENU_LIFETIME_MENU_WEAK.load(Ordering::SeqCst),
            MENU_LIFETIME_ITEM_WEAK.load(Ordering::SeqCst),
            MENU_LIFETIME_TARGET_WEAK.load(Ordering::SeqCst),
        ] {
            let slot = slot_addr as *mut Id;
            if !slot.is_null() && objc::arc::weak_address(slot).is_null() {
                MENU_LIFETIME_DEAD_OBSERVATIONS.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    unsafe extern "C" fn menu_lifetime_observer(_receiver: Id, _sel: Sel, notification: Id) {
        use std::sync::atomic::Ordering;
        let name_obj = send_id(notification, "name");
        let name = string_of(name_obj);
        MENU_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(name);
        record_dead_menu_lifetime_slots();
        let menu = MENU_LIFETIME_MENU.swap(0, Ordering::SeqCst) as Id;
        if !menu.is_null() {
            // Detach the item before dropping the menu so the menu drops its
            // owned item reference too.
            // SAFETY: `-removeAllItems` is `void (id, SEL)` on a live `NSMenu`.
            unsafe { remove_all_items(menu, objc::sel::get("removeAllItems")) };
            objc::arc::release(menu);
        }
        let target = MENU_LIFETIME_TARGET.swap(0, Ordering::SeqCst) as Id;
        if !target.is_null() {
            objc::arc::release(target);
        }
    }

    unsafe extern "C" fn menu_lifetime_action(_receiver: Id, _sel: Sel, _sender: Id) {
        MENU_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("action".to_owned());
        record_dead_menu_lifetime_slots();
    }

    /// An observer releasing the last external references to the menu, item,
    /// and target on `NSMenuWillSendActionNotification` must not free any of
    /// them before the action and `NSMenuDidSendActionNotification` finish.
    #[test]
    fn perform_keeps_menu_item_and_target_alive_across_notifications_and_action() {
        use std::sync::atomic::Ordering;
        crate::bootstrap();
        MENU_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        MENU_LIFETIME_DEAD_OBSERVATIONS.store(0, Ordering::SeqCst);

        // Ensure `NSApplication.sharedApplication` exists for `-sendAction:to:from:`.
        let app_class =
            objc::class::ptr(objc::class::lookup(c"NSApplication").expect("NSApplication"));
        // SAFETY: `+sharedApplication` is `id (Class, SEL)`.
        unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let _ = get(app_class as Id, objc::sel::get("sharedApplication"));
        }

        let target_class = corefoundation::base::register(
            c"RosemaryMenuLifetimeTarget",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(target_class, {
            "menuLifetimeAction:" => menu_lifetime_action, c"v24@0:8@16";
        });
        let target = objc::object::create_instance(target_class, 0);

        let observer_class = corefoundation::base::register(
            c"RosemaryMenuLifetimeObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(observer_class, {
            "menuLifetimeObserver:" => menu_lifetime_observer, c"v24@0:8@16";
        });
        let observer = objc::object::create_instance(observer_class, 0);

        let host_menu = menu("File");
        let entry = titled("Trigger", "menuLifetimeAction:");
        // SAFETY: `-setTarget:` and `-addItem:` match their ObjC prototypes.
        unsafe {
            objc::msg_send!(entry, objc::sel::get("setTarget:"), target => Id; ());
            add_item(host_menu, objc::sel::get("addItem:"), entry);
        }
        // `host_menu` now holds the sole reference to `entry`.
        objc::arc::release(entry);

        let menu_weak = Box::into_raw(Box::new(std::ptr::null_mut::<c_void>()));
        let item_weak = Box::into_raw(Box::new(std::ptr::null_mut::<c_void>()));
        let target_weak = Box::into_raw(Box::new(std::ptr::null_mut::<c_void>()));
        objc::arc::init_weak(menu_weak, host_menu);
        objc::arc::init_weak(item_weak, entry);
        objc::arc::init_weak(target_weak, target);
        MENU_LIFETIME_MENU_WEAK.store(menu_weak as usize, Ordering::SeqCst);
        MENU_LIFETIME_ITEM_WEAK.store(item_weak as usize, Ordering::SeqCst);
        MENU_LIFETIME_TARGET_WEAK.store(target_weak as usize, Ordering::SeqCst);
        MENU_LIFETIME_MENU.store(host_menu as usize, Ordering::SeqCst);
        MENU_LIFETIME_TARGET.store(target as usize, Ordering::SeqCst);

        let center = foundation::notification::default_center_object();
        let will_name = foundation::string::from_str("NSMenuWillSendActionNotification");
        let did_name = foundation::string::from_str("NSMenuDidSendActionNotification");
        // SAFETY: `-addObserver:selector:name:object:` is
        // `void (id, SEL, id, SEL, id, id)`.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("menuLifetimeObserver:"),
                will_name,
                host_menu,
            );
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("menuLifetimeObserver:"),
                did_name,
                host_menu,
            );
        }

        perform(entry);

        assert_eq!(
            *MENU_LIFETIME_EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            vec![
                "NSMenuWillSendActionNotification".to_owned(),
                "action".to_owned(),
                "NSMenuDidSendActionNotification".to_owned(),
            ]
        );
        assert_eq!(MENU_LIFETIME_DEAD_OBSERVATIONS.load(Ordering::SeqCst), 0);
        assert!(
            objc::arc::weak_address(menu_weak).is_null(),
            "menu is freed once perform returns"
        );
        assert!(
            objc::arc::weak_address(item_weak).is_null(),
            "item is freed once perform returns"
        );
        assert!(
            objc::arc::weak_address(target_weak).is_null(),
            "target is freed once perform returns"
        );

        // SAFETY: remove observer and free test weak slots and helper objects.
        unsafe {
            let remove: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            remove(center, objc::sel::get("removeObserver:"), observer);
            objc::arc::destroy_weak(menu_weak);
            objc::arc::destroy_weak(item_weak);
            objc::arc::destroy_weak(target_weak);
            drop(Box::from_raw(menu_weak));
            drop(Box::from_raw(item_weak));
            drop(Box::from_raw(target_weak));
            objc::arc::release(observer);
            objc::arc::release(will_name);
            objc::arc::release(did_name);
        }
    }

    static RETARGET_FALLBACK: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static RETARGET_VALIDATOR_CALLS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn retargeting_validator(_receiver: Id, _sel: Sel, item: Id) -> u8 {
        RETARGET_VALIDATOR_CALLS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let fallback = RETARGET_FALLBACK.load(std::sync::atomic::Ordering::SeqCst) as Id;
        // SAFETY: `-setTarget:` is `void (id, SEL, id)` on a live `NSMenuItem`.
        unsafe { set_item_target(item, objc::sel::get("setTarget:"), fallback) };
        1
    }

    unsafe extern "C" fn retarget_dummy_action(_receiver: Id, _sel: Sel, _sender: Id) {}

    /// A validator that retargets the item to a live object not implementing
    /// the action causes `sendAction:to:from:` to return NO, which must
    /// propagate out of `performKeyEquivalent:` as 0; and replacing a menu's
    /// item array safely handles self-assignment and clears freed submenu
    /// holders so `supermenu` does not dereference a freed holder.
    #[test]
    fn validator_retargeting_and_set_item_array_handle_lifetimes_safely() {
        crate::bootstrap();
        let app_class =
            objc::class::ptr(objc::class::lookup(c"NSApplication").expect("NSApplication"));
        // SAFETY: `+sharedApplication` is `id (Class, SEL)`.
        unsafe {
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let _ = get(app_class as Id, objc::sel::get("sharedApplication"));
        }

        let validator_class = corefoundation::base::register(
            c"RosemaryMenuRetargetValidator",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(validator_class, {
            "rosemaryRetargetAction:" => retarget_dummy_action, c"v24@0:8@16";
            "validateMenuItem:" => retargeting_validator, c"c24@0:8@16";
        });
        let validator = objc::object::create_instance(validator_class, 0);
        let non_responder_class = corefoundation::base::register(
            c"RosemaryMenuNonImplementingTarget",
            None,
            size_of::<usize>(),
            false,
        );
        let non_responder = objc::object::create_instance(non_responder_class, 0);
        RETARGET_VALIDATOR_CALLS.store(0, std::sync::atomic::Ordering::SeqCst);
        RETARGET_FALLBACK.store(non_responder as usize, std::sync::atomic::Ordering::SeqCst);

        let root = menu("Main");
        let sub = menu("Sub");
        let holder = item(0);
        let entry = item(1);
        let holder_weak = Box::into_raw(Box::new(std::ptr::null_mut::<c_void>()));
        objc::arc::init_weak(holder_weak, holder);
        // SAFETY: each prototype matches its ObjC method declaration.
        unsafe {
            init_plain_item(entry, objc::sel::get("init"));
            set_item_action(
                entry,
                objc::sel::get("setAction:"),
                objc::sel::get("rosemaryRetargetAction:"),
            );
            set_item_target(entry, objc::sel::get("setTarget:"), validator);
            let key_r = foundation::string::from_str("r");
            set_key_equivalent(entry, objc::sel::get("setKeyEquivalent:"), key_r);
            objc::arc::release(key_r);
            set_hidden(entry, objc::sel::get("setHidden:"), 1);
            set_allows_key_equivalent_when_hidden(
                entry,
                objc::sel::get("setAllowsKeyEquivalentWhenHidden:"),
                1,
            );
            set_item_submenu(holder, objc::sel::get("setSubmenu:"), sub);
            add_item(root, objc::sel::get("addItem:"), holder);
            add_item(sub, objc::sel::get("addItem:"), entry);

            // Self-assignment `[root setItemArray:[root itemArray]]` must not
            // alias mutable array borrows or lose items.
            let pool = objc::arc::pool_push();
            let existing = menu_items(root, objc::sel::get("itemArray"));
            set_menu_items(root, objc::sel::get("setItemArray:"), existing);
            assert_eq!(number_of_items(root, objc::sel::get("numberOfItems")), 1);
            assert_eq!(supermenu(sub, objc::sel::get("supermenu")), root);
            assert_eq!(item_menu(entry, objc::sel::get("menu")), sub);

            let event = crate::nsevent::make(crate::nsevent::Fields {
                kind: crate::nsevent::kind::KEY_DOWN,
                modifiers: crate::keymap::flags::COMMAND,
                characters: objc::arc::autorelease(foundation::string::from_str("r")),
                ..crate::nsevent::Fields::default()
            });
            assert_eq!(
                perform_key_equivalent(root, objc::sel::get("performKeyEquivalent:"), event),
                0,
                "retargeting to a non-implementing target must not consume the shortcut"
            );
            assert_eq!(
                RETARGET_VALIDATOR_CALLS.load(std::sync::atomic::Ordering::SeqCst),
                1,
                "validator must actually run for hidden item with allowsKeyEquivalentWhenHidden"
            );
            assert_eq!(
                item_target(entry, objc::sel::get("target")),
                non_responder,
                "validator must have retargeted the item"
            );
            objc::arc::pool_pop(pool);

            // Drop the external reference to `holder`, then replace `root`'s
            // items with nil so `holder` is freed while `sub` survives.
            objc::arc::release(holder);
            set_menu_items(root, objc::sel::get("setItemArray:"), std::ptr::null_mut());
            assert!(
                objc::arc::weak_address(holder_weak).is_null(),
                "holder must actually deallocate when removed from root"
            );
            let pool = objc::arc::pool_push();
            assert!(
                supermenu(sub, objc::sel::get("supermenu")).is_null(),
                "supermenu must zero once the submenu's holder item is freed"
            );
            objc::arc::pool_pop(pool);

            // Free `sub` while caller still retains `entry`: `item.menu` must
            // zero rather than expose a dangling pointer.
            objc::arc::release(sub);
            let pool = objc::arc::pool_push();
            assert!(
                item_menu(entry, objc::sel::get("menu")).is_null(),
                "item menu must zero once parent menu deallocates"
            );
            objc::arc::pool_pop(pool);

            objc::arc::destroy_weak(holder_weak);
            drop(Box::from_raw(holder_weak));
        }

        objc::arc::release(entry);
        objc::arc::release(root);
        objc::arc::release(validator);
        objc::arc::release(non_responder);
    }

    /// `removeAllItems` must retain the menu across all item removals when an
    /// item's `-dealloc` drops the caller's last external reference to the menu,
    /// and action notifications must carry `MenuItem` in `userInfo`.
    #[test]
    fn remove_all_items_and_action_user_info_stay_sound() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static MENU_TO_DROP: AtomicUsize = AtomicUsize::new(0);
        static SEEN_USER_INFO_ITEMS: std::sync::Mutex<Vec<usize>> =
            std::sync::Mutex::new(Vec::new());

        unsafe extern "C" fn drop_menu_on_dealloc(receiver: Id, _sel: Sel) {
            let m = MENU_TO_DROP.swap(0, Ordering::SeqCst) as Id;
            if !m.is_null() {
                objc::arc::release(m);
            }
            // SAFETY: delegates to `NSMenuItem`'s `dealloc`.
            unsafe { item_dealloc(receiver, objc::sel::get("dealloc")) };
        }

        unsafe extern "C" fn record_user_info(_receiver: Id, _sel: Sel, note: Id) {
            let info: Id = unsafe { objc::msg_send!(note, objc::sel::get("userInfo"); Id) };
            let key = foundation::string::from_str("MenuItem");
            let item: Id = unsafe {
                let f: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                    std::mem::transmute(objc::msg::entry());
                f(info, objc::sel::get("objectForKey:"), key)
            };
            objc::arc::release(key);
            SEEN_USER_INFO_ITEMS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(item as usize);
        }

        crate::bootstrap();
        SEEN_USER_INFO_ITEMS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();

        let item_base = objc::class::lookup(c"NSMenuItem").expect("NSMenuItem");
        let drop_item_class =
            objc::class::allocate_pair(Some(item_base), c"RosemaryMenuDropOnDeallocItem", 0)
                .expect("unique class");
        assert!(drop_item_class.add_method(
            objc::sel::get("dealloc"),
            drop_menu_on_dealloc as objc::class::Imp,
            c"v16@0:8",
        ));
        objc::class::register_pair(drop_item_class);

        let m = menu("Bulk");
        let m_weak = Box::into_raw(Box::new(std::ptr::null_mut::<c_void>()));
        objc::arc::init_weak(m_weak, m);
        let first = item(1);
        let second = objc::object::create_instance(drop_item_class, 0);
        // SAFETY: `-addItem:` and `-removeAllItems` match their ObjC types.
        unsafe {
            add_item(m, objc::sel::get("addItem:"), first);
            add_item(m, objc::sel::get("addItem:"), second);
            objc::arc::release(first);
            objc::arc::release(second);
            MENU_TO_DROP.store(m as usize, Ordering::SeqCst);
            remove_all_items(m, objc::sel::get("removeAllItems"));
        }
        assert!(
            objc::arc::weak_address(m_weak).is_null(),
            "menu must stay alive across removeAllItems and free cleanly on return"
        );
        unsafe {
            objc::arc::destroy_weak(m_weak);
            drop(Box::from_raw(m_weak));
        }

        let obs_class = corefoundation::base::register(
            c"RosemaryMenuUserInfoObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(obs_class, {
            "recordUserInfo:" => record_user_info, c"v24@0:8@16";
        });
        let observer = objc::object::create_instance(obs_class, 0);
        let center = foundation::notification::default_center_object();
        let will_name = foundation::string::from_str("NSMenuWillSendActionNotification");
        let did_name = foundation::string::from_str("NSMenuDidSendActionNotification");
        let host = menu("Host");
        let entry = titled("Fire", "rosemaryRetargetAction:");
        // SAFETY: valid ObjC methods on `NSNotificationCenter` and `NSMenu`.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("recordUserInfo:"),
                will_name,
                host,
            );
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("recordUserInfo:"),
                did_name,
                host,
            );
            add_item(host, objc::sel::get("addItem:"), entry);
            perform(entry);
            let remove: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            remove(center, objc::sel::get("removeObserver:"), observer);
        }
        assert_eq!(
            *SEEN_USER_INFO_ITEMS
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            vec![entry as usize, entry as usize],
            "both action notifications must include MenuItem in userInfo"
        );
        objc::arc::release(entry);
        objc::arc::release(host);
        objc::arc::release(observer);
        objc::arc::release(will_name);
        objc::arc::release(did_name);
    }
}
