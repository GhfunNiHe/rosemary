//! The C half of `NSAccessibility`.
//!
//! No assistive technology connects to a guest here, so posting a
//! notification reaches nobody - which is what it does on a Mac with none
//! running. The functions that answer questions answer them from the element.
#![allow(non_snake_case)]

use foundation::geometry::NSRect;
use objc::object::Id;
use objc::sel::Sel;

use corefoundation::base::CFTypeRef;

fn responds(receiver: Id, selector: Sel) -> bool {
    // SAFETY: a live object or nil.
    unsafe { objc::object::class_of(receiver) }.is_some_and(|c| c.method(selector).is_some())
}

/// One extra reference held across overridable guest calls.
struct HeldId(Id);

impl HeldId {
    fn new(object: Id) -> Self {
        Self(objc::arc::retain(object))
    }

    fn id(&self) -> Id {
        self.0
    }
}

impl Drop for HeldId {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

/// Snapshot an NSArray's elements with their own references, before any guest
/// call can mutate or free the array.
fn snapshot_elements(array: Id) -> Vec<HeldId> {
    if array.is_null() {
        return Vec::new();
    }
    let held = HeldId::new(array);
    // SAFETY: the retained array owns each element until it is snapshotted.
    let count = unsafe { corefoundation::api::CFArrayGetCount(held.id() as _) };
    let mut out = Vec::with_capacity(count as usize);
    for i in 0..count {
        // SAFETY: index is within bounds.
        let element =
            unsafe { corefoundation::api::CFArrayGetValueAtIndex(held.id() as _, i) as Id };
        out.push(HeldId::new(element));
    }
    out
}

/// `NSAccessibilityLayoutAreaRole`, published as data in `crate::STRING_GLOBALS`.
pub const LAYOUT_AREA_ROLE: &str = "AXLayoutArea";

/// `void NSAccessibilityPostNotification(id element, NSString *notification)`.
pub extern "C" fn NSAccessibilityPostNotification(_element: Id, _notification: Id) {}

/// `void NSAccessibilityPostNotificationWithUserInfo(id, NSString *, NSDictionary *)`.
pub extern "C" fn NSAccessibilityPostNotificationWithUserInfo(
    _element: Id,
    _notification: Id,
    _user_info: Id,
) {
}

/// The words of an `AX` name, lowercased: `AXPress` is "press" and
/// `AXRadioButton` "radio button", which is Apple's English description.
fn describe(name: Id) -> Id {
    if name.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an NSString, by the callers' prototypes.
    let text = String::from_utf8_lossy(&unsafe { foundation::string::bytes(name) }).into_owned();
    let text = text.strip_prefix("AX").unwrap_or(&text);
    let mut out = String::new();
    for (i, c) in text.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push(' ');
        }
        out.extend(c.to_lowercase());
    }
    objc::arc::autorelease(foundation::string::from_str(&out))
}

/// `NSString *NSAccessibilityActionDescription(NSString *action)`.
pub extern "C" fn NSAccessibilityActionDescription(action: Id) -> Id {
    describe(action)
}

/// `NSString *NSAccessibilityRoleDescription(NSString *role, NSString *subrole)`.
pub extern "C" fn NSAccessibilityRoleDescription(role: Id, subrole: Id) -> Id {
    describe(if subrole.is_null() { role } else { subrole })
}

/// `NSString *NSAccessibilityRoleDescriptionForUIElement(id element)`.
pub extern "C" fn NSAccessibilityRoleDescriptionForUIElement(element: Id) -> Id {
    let selector = objc::sel::get("accessibilityRole");
    if !responds(element, selector) {
        return std::ptr::null_mut();
    }
    // SAFETY: `-accessibilityRole` returns an NSString.
    let role = darwin::call_as_darwin!(unsafe { objc::msg_send!(element, selector; Id) });
    describe(role)
}

const MAX_AX_DEPTH: usize = 64;

fn accepted(item: Id) -> bool {
    let selector = objc::sel::get("isAccessibilityElement");
    // SAFETY: -isAccessibilityElement returns BOOL.
    !responds(item, selector)
        || darwin::call_as_darwin!(unsafe { objc::msg_send!(item, selector; u8) != 0 })
}

fn object_property(item: Id, name: &str) -> Id {
    let selector = objc::sel::get(name);
    if !responds(item, selector) {
        return std::ptr::null_mut();
    }
    // SAFETY: these accessibility getters return objects.
    darwin::call_as_darwin!(unsafe { objc::msg_send!(item, selector; Id) })
}

/// `id NSAccessibilityUnignoredAncestor(id element)`.
pub extern "C" fn NSAccessibilityUnignoredAncestor(element: Id) -> Id {
    let mut at = HeldId::new(element);
    for _ in 0..MAX_AX_DEPTH {
        if at.id().is_null()
            || accepted(at.id())
            || !responds(at.id(), objc::sel::get("accessibilityParent"))
        {
            break;
        }
        at = HeldId::new(object_property(at.id(), "accessibilityParent"));
    }
    objc::arc::autorelease(objc::arc::retain(at.id()))
}

/// Keep each accepted element's snapshot reference until the result owns it.
fn collect_unignored(item: HeldId, out: &mut Vec<HeldId>, depth: usize) {
    if item.id().is_null() || depth > MAX_AX_DEPTH {
        return;
    }
    if accepted(item.id()) {
        out.push(item);
        return;
    }
    for child in snapshot_elements(object_property(item.id(), "accessibilityChildren")) {
        collect_unignored(child, out, depth + 1);
    }
}

fn array_of(items: &[HeldId]) -> Id {
    let values: Vec<CFTypeRef> = items.iter().map(|item| item.id() as CFTypeRef).collect();
    corefoundation::collections::new_array(
        &values,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    ) as Id
}

/// `NSArray *NSAccessibilityUnignoredChildren(NSArray *originalChildren)`.
pub extern "C" fn NSAccessibilityUnignoredChildren(children: Id) -> Id {
    let mut out = Vec::new();
    for item in snapshot_elements(children) {
        collect_unignored(item, &mut out, 0);
    }
    objc::arc::autorelease(array_of(&out))
}

/// `NSRect NSAccessibilityFrameInView(NSView *, NSRect)`: the rectangle in
/// screen coordinates.
pub unsafe extern "C" fn NSAccessibilityFrameInView(view: Id, rect: NSRect) -> NSRect {
    if view.is_null() {
        return rect;
    }
    // SAFETY: NSView's and NSWindow's documented signatures; both return an
    // NSRect, which travels through the `_stret` entry.
    let _held = HeldId::new(view);
    darwin::call_as_darwin!(unsafe {
        let convert: unsafe extern "C" fn(Id, Sel, NSRect, Id) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        let in_window = convert(
            view,
            objc::sel::get("convertRect:toView:"),
            rect,
            std::ptr::null_mut(),
        );
        let window: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        let window = window(view, objc::sel::get("window"));
        if window.is_null() {
            in_window
        } else {
            let to_screen: unsafe extern "C" fn(Id, Sel, NSRect) -> NSRect =
                std::mem::transmute(objc::msg::entry_stret());
            to_screen(window, objc::sel::get("convertRectToScreen:"), in_window)
        }
    })
}

/// The `NSAccessibility` protocol's properties, kept for whoever reads them
/// back. Nothing else reads them: no assistive technology is attached.
macro_rules! object_properties {
    ($( $getter:literal, $setter:literal, $policy:expr );* $(;)?) => {
        fn install_properties(class: &'static objc::class::Class) {
            $(
                {
                    static KEY: u8 = 0;
                    unsafe extern "C" fn get(receiver: Id, _sel: Sel) -> Id {
                        objc::arc::associated(receiver, &KEY as *const u8 as *const std::ffi::c_void)
                    }
                    unsafe extern "C" fn set(receiver: Id, _sel: Sel, value: Id) {
                        objc::arc::set_associated_with_policy(
                            receiver,
                            &KEY as *const u8 as *const std::ffi::c_void,
                            value,
                            $policy,
                        );
                    }
                    crate::define::methods!(class, {
                        $getter => get, c"@16@0:8";
                        $setter => set, c"v24@0:8@16";
                    });
                }
            )*
        }
    };
}

/// `OBJC_ASSOCIATION_RETAIN_NONATOMIC`, `_COPY_NONATOMIC` and `_ASSIGN`.
const RETAIN: usize = 1;
const COPY: usize = 3;
const ASSIGN: usize = 0;

object_properties! {
    "accessibilityRole", "setAccessibilityRole:", COPY;
    "accessibilitySubrole", "setAccessibilitySubrole:", COPY;
    "accessibilityRoleDescription", "setAccessibilityRoleDescription:", COPY;
    "accessibilityLabel", "setAccessibilityLabel:", COPY;
    "accessibilityTitle", "setAccessibilityTitle:", COPY;
    "accessibilityHelp", "setAccessibilityHelp:", COPY;
    "accessibilityIdentifier", "setAccessibilityIdentifier:", COPY;
    "accessibilityValueDescription", "setAccessibilityValueDescription:", COPY;
    "accessibilityPlaceholderValue", "setAccessibilityPlaceholderValue:", COPY;
    "accessibilityValue", "setAccessibilityValue:", RETAIN;
    "accessibilityChildren", "setAccessibilityChildren:", COPY;
    "accessibilitySelectedChildren", "setAccessibilitySelectedChildren:", COPY;
    "accessibilityTitleUIElement", "setAccessibilityTitleUIElement:", ASSIGN;
}

// Each receiver owns its weak slot through an associated object. The runtime
// clears the slot when the parent dies, regardless of the receiver's class.
#[repr(C)]
struct ParentLink {
    isa: *const std::ffi::c_void,
    parent: Id,
}

static PARENT: u8 = 0;

unsafe extern "C" fn link_dealloc(link: Id, _sel: Sel) {
    // SAFETY: the slot was initialized once, before publishing the link.
    unsafe {
        objc::arc::destroy_weak(&raw mut (*(link as *mut ParentLink)).parent);
        objc::arc::finalize(link);
    }
}

unsafe extern "C" fn accessibility_parent(receiver: Id, _sel: Sel) -> Id {
    let link = objc::arc::associated(receiver, (&raw const PARENT).cast()) as *mut ParentLink;
    if link.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the receiver owns the initialized link.
    let slot = unsafe { &raw mut (*link).parent };
    objc::arc::autorelease(objc::arc::load_weak_retained(slot))
}

unsafe extern "C" fn set_accessibility_parent(receiver: Id, _sel: Sel, parent: Id) {
    let key = (&raw const PARENT).cast();
    let mut link = objc::arc::associated(receiver, key) as *mut ParentLink;
    if link.is_null() {
        let class = objc::class::lookup(c"__AXParentLink").expect("installed");
        // SAFETY: the class has ParentLink's layout; the slot stays put.
        unsafe {
            link = corefoundation::base::allocate::<ParentLink>(class);
            objc::arc::init_weak(&raw mut (*link).parent, parent);
        }
        objc::arc::set_associated_with_policy(receiver, key, link.cast(), RETAIN);
        objc::arc::release(link.cast());
    } else {
        // SAFETY: the receiver still owns the link.
        objc::arc::store_weak(unsafe { &raw mut (*link).parent }, parent);
    }
}

unsafe extern "C" fn is_accessibility_element(receiver: Id, _sel: Sel) -> u8 {
    crate::props::integer(receiver, "isAccessibilityElement") as u8
}

unsafe extern "C" fn set_accessibility_element(receiver: Id, _sel: Sel, element: u8) {
    crate::props::set_integer_of(
        receiver,
        "isAccessibilityElement",
        usize::from(element != 0),
    );
}

unsafe extern "C" fn accessibility_enabled(_receiver: Id, _sel: Sel) -> u8 {
    1
}

unsafe extern "C" fn set_ignored_flag(_receiver: Id, _sel: Sel, _flag: u8) {}

pub(crate) fn install() {
    let link =
        corefoundation::base::register(c"__AXParentLink", None, size_of::<ParentLink>(), true);
    crate::define::methods!(link, {
        "dealloc" => link_dealloc, c"v16@0:8";
    });
    for name in [
        c"NSView",
        c"NSWindow",
        c"NSCell",
        c"NSApplication",
        c"NSAccessibilityElement",
    ] {
        let Some(class) = objc::class::lookup(name) else {
            continue;
        };
        install_properties(class);
        crate::define::methods!(class, {
            "accessibilityParent" => accessibility_parent, c"@16@0:8";
            "setAccessibilityParent:" => set_accessibility_parent, c"v24@0:8@16";
            "isAccessibilityElement" => is_accessibility_element, c"c16@0:8";
            "setAccessibilityElement:" => set_accessibility_element, c"v20@0:8c16";
            "isAccessibilityEnabled" => accessibility_enabled, c"c16@0:8";
            "setAccessibilityEnabled:" => set_ignored_flag, c"v20@0:8c16";
        });
    }
    if let Some(element) = objc::class::lookup(c"NSAccessibilityElement") {
        crate::define::class_methods!(element, {
            "accessibilityElementWithRole:frame:label:parent:" => element_with_role,
                c"@72@0:8@16{CGRect={CGPoint=dd}{CGSize=dd}}24@56@64";
        });
        crate::define::methods!(element, {
            "init" => element_init, c"@16@0:8";
            "accessibilityAddChildElement:" => add_child, c"v24@0:8@16";
            "accessibilityFrameInParentSpace" => frame_in_parent, c"{CGRect={CGPoint=dd}{CGSize=dd}}16@0:8";
            "setAccessibilityFrameInParentSpace:" => set_frame_in_parent,
                c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
            "accessibilityFrame" => accessibility_frame, c"{CGRect={CGPoint=dd}{CGSize=dd}}16@0:8";
            "setAccessibilityFrame:" => set_accessibility_frame,
                c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
        });
    }
}

fn ax_double(receiver: Id, name: &str) -> f64 {
    f64::from_bits(crate::props::integer(receiver, name) as u64)
}

fn ax_set_double(receiver: Id, name: &str, value: f64) {
    crate::props::set_integer_of(receiver, name, value.to_bits() as usize);
}

fn ax_frame_of(receiver: Id) -> NSRect {
    NSRect {
        origin: foundation::geometry::NSPoint {
            x: ax_double(receiver, "accessibilityFrame x"),
            y: ax_double(receiver, "accessibilityFrame y"),
        },
        size: foundation::geometry::NSSize {
            width: ax_double(receiver, "accessibilityFrame width"),
            height: ax_double(receiver, "accessibilityFrame height"),
        },
    }
}

fn ax_set_frame_of(receiver: Id, rect: NSRect) {
    ax_set_double(receiver, "accessibilityFrame x", rect.origin.x);
    ax_set_double(receiver, "accessibilityFrame y", rect.origin.y);
    ax_set_double(receiver, "accessibilityFrame width", rect.size.width);
    ax_set_double(receiver, "accessibilityFrame height", rect.size.height);
}

unsafe extern "C" fn element_init(receiver: Id, _sel: Sel) -> Id {
    // NSAccessibilityElement defaults to being an accessibility element (YES).
    unsafe {
        set_accessibility_element(receiver, objc::sel::get("setAccessibilityElement:"), 1);
    }
    receiver
}

const RELATIVE: &str = "accessibilityFrameIsRelative";

fn rect_property(receiver: Id, name: &str) -> NSRect {
    // SAFETY: NSRect getters use the struct-return entry.
    darwin::call_as_darwin!(unsafe {
        let get: unsafe extern "C" fn(Id, Sel) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        get(receiver, objc::sel::get(name))
    })
}

fn parent_origin(receiver: Id) -> foundation::geometry::NSPoint {
    thread_local! {
        static RESOLVING: std::cell::RefCell<Vec<Id>> = const { std::cell::RefCell::new(Vec::new()) };
    }
    let _held = HeldId::new(receiver);
    RESOLVING.with(|stack| {
        if stack.borrow().len() >= MAX_AX_DEPTH || stack.borrow().contains(&receiver) {
            return Default::default();
        }
        stack.borrow_mut().push(receiver);
        let parent = HeldId::new(object_property(receiver, "accessibilityParent"));
        let origin = if stack.borrow().contains(&parent.id()) {
            Default::default()
        } else if responds(parent.id(), objc::sel::get("accessibilityFrame")) {
            rect_property(parent.id(), "accessibilityFrame").origin
        } else if responds(parent.id(), objc::sel::get("convertRect:toView:"))
            && responds(parent.id(), objc::sel::get("bounds"))
            && responds(parent.id(), objc::sel::get("window"))
        {
            let bounds = rect_property(parent.id(), "bounds");
            // SAFETY: the parent implements the NSView coordinate methods.
            unsafe { NSAccessibilityFrameInView(parent.id(), bounds) }.origin
        } else if responds(parent.id(), objc::sel::get("frame")) {
            rect_property(parent.id(), "frame").origin
        } else {
            Default::default()
        };
        stack.borrow_mut().pop();
        origin
    })
}

unsafe extern "C" fn accessibility_frame(receiver: Id, _sel: Sel) -> NSRect {
    let mut frame = ax_frame_of(receiver);
    if crate::props::integer(receiver, RELATIVE) != 0 {
        let origin = parent_origin(receiver);
        frame.origin.x += origin.x;
        frame.origin.y += origin.y;
    }
    frame
}

unsafe extern "C" fn frame_in_parent(receiver: Id, _sel: Sel) -> NSRect {
    let mut frame = ax_frame_of(receiver);
    if crate::props::integer(receiver, RELATIVE) == 0 {
        let origin = parent_origin(receiver);
        frame.origin.x -= origin.x;
        frame.origin.y -= origin.y;
    }
    frame
}

unsafe extern "C" fn set_accessibility_frame(receiver: Id, _sel: Sel, rect: NSRect) {
    ax_set_frame_of(receiver, rect);
    crate::props::set_integer_of(receiver, RELATIVE, 0);
}

unsafe extern "C" fn set_frame_in_parent(receiver: Id, _sel: Sel, rect: NSRect) {
    ax_set_frame_of(receiver, rect);
    crate::props::set_integer_of(receiver, RELATIVE, 1);
}

fn set_object(receiver: Id, name: &str, value: Id) {
    // SAFETY: the property setters take a single object argument.
    darwin::call_as_darwin!(unsafe {
        objc::msg_send!(receiver, objc::sel::get(name), value => Id; ());
    });
}

unsafe extern "C" fn add_child(receiver: Id, _sel: Sel, child: Id) {
    if child.is_null() || child == receiver {
        return;
    }
    let _held = HeldId::new(receiver);
    let held_child = HeldId::new(child);
    let mut children = snapshot_elements(object_property(receiver, "accessibilityChildren"));
    children.push(held_child);
    let array = HeldId(array_of(&children));
    set_object(receiver, "setAccessibilityChildren:", array.id());
    if responds(child, objc::sel::get("setAccessibilityParent:")) {
        set_object(child, "setAccessibilityParent:", receiver);
    }
}

unsafe extern "C" fn element_with_role(
    class: Id,
    _sel: Sel,
    role: Id,
    frame: NSRect,
    label: Id,
    parent: Id,
) -> Id {
    let role = HeldId::new(role);
    let label = HeldId::new(label);
    let parent = HeldId::new(parent);
    // SAFETY: dispatch both methods so a subclass can supply its own instance.
    let element = darwin::call_as_darwin!(unsafe {
        let allocated = objc::msg_send!(class, objc::sel::get("alloc"); Id);
        objc::msg_send!(allocated, objc::sel::get("init"); Id)
    });
    if element.is_null() {
        return element;
    }
    set_object(element, "setAccessibilityRole:", role.id());
    // SAFETY: the setter takes an NSRect in screen coordinates.
    darwin::call_as_darwin!(unsafe {
        objc::msg_send!(element, objc::sel::get("setAccessibilityFrame:"), frame => NSRect; ());
    });
    set_object(element, "setAccessibilityLabel:", label.id());
    set_object(element, "setAccessibilityParent:", parent.id());
    objc::arc::autorelease(element)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subclass_factory_and_child_frames_follow_a_weak_parent() {
        crate::bootstrap();
        let base = objc::class::lookup(c"NSAccessibilityElement").unwrap();
        let subclass = objc::class::allocate_pair(Some(base), c"AXFrameTestElement", 0).unwrap();
        objc::class::register_pair(subclass);
        let parent = objc::object::create_instance(base, 0);
        let nil = std::ptr::null_mut();
        let sel = objc::sel::get;
        let mut frame = NSRect::default();
        frame.origin.x = 100.0;
        frame.origin.y = 200.0;
        let mut local = NSRect::default();
        local.origin.x = 3.0;
        local.origin.y = 5.0;
        local.size.width = 40.0;
        local.size.height = 12.0;
        let outer = objc::arc::pool_push();
        // SAFETY: dispatch the inherited factory and declared frame selectors.
        let child = unsafe {
            let make: unsafe extern "C" fn(Id, Sel, Id, NSRect, Id, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let child = make(
                objc::class::ptr(subclass) as Id,
                sel("accessibilityElementWithRole:frame:label:parent:"),
                nil,
                local,
                nil,
                nil,
            );
            assert!(std::ptr::eq(
                objc::object::class_of(child).unwrap(),
                subclass
            ));
            objc::msg_send!(parent, sel("setAccessibilityFrame:"), frame => NSRect; ());
            objc::msg_send!(parent, sel("accessibilityAddChildElement:"), child => Id; ());
            objc::msg_send!(child, sel("setAccessibilityFrameInParentSpace:"), local => NSRect; ());
            child
        };
        let inner = objc::arc::pool_push();
        assert_eq!(object_property(child, "accessibilityParent"), parent);
        assert_eq!(
            snapshot_elements(object_property(parent, "accessibilityChildren"))[0].id(),
            child
        );
        assert_eq!(
            rect_property(child, "accessibilityFrameInParentSpace"),
            local
        );
        let mut screen = local;
        screen.origin.x += frame.origin.x;
        screen.origin.y += frame.origin.y;
        assert_eq!(rect_property(child, "accessibilityFrame"), screen);
        frame.origin.x += 10.0;
        ax_set_frame_of(parent, frame);
        screen.origin.x += 10.0;
        assert_eq!(rect_property(child, "accessibilityFrame"), screen);
        objc::arc::pool_pop(inner);
        objc::arc::release(parent);
        assert!(object_property(child, "accessibilityParent").is_null());
        assert_eq!(rect_property(child, "accessibilityFrame"), local);
        objc::arc::pool_pop(outer);
    }

    #[test]
    fn unignored_snapshot_survives_a_child_removing_all_siblings() {
        unsafe extern "C" fn remove_siblings(receiver: Id, _sel: Sel) -> u8 {
            let input = crate::props::integer(receiver, "testInput") as CFTypeRef;
            // SAFETY: the test holds the mutable array across this send.
            unsafe { corefoundation::api::CFArrayRemoveAllValues(input) };
            1
        }
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let base = objc::class::lookup(c"NSAccessibilityElement").unwrap();
        let class = objc::class::allocate_pair(Some(base), c"AXSiblingRemover", 0).unwrap();
        crate::define::methods!(class, {
            "isAccessibilityElement" => remove_siblings, c"c16@0:8";
        });
        objc::class::register_pair(class);
        let first = objc::object::create_instance(base, 0);
        let middle = objc::object::create_instance(class, 0);
        let last = objc::object::create_instance(base, 0);
        for item in [first, last] {
            // SAFETY: initialize the element flag on a fresh instance.
            unsafe { element_init(item, objc::sel::get("init")) };
        }
        let input = corefoundation::collections::new_array(
            &[first as CFTypeRef, middle as CFTypeRef, last as CFTypeRef],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            true,
        );
        crate::props::set_integer_of(middle, "testInput", input as usize);
        for item in [first, middle, last] {
            objc::arc::release(item);
        }
        let result = NSAccessibilityUnignoredChildren(input as Id);
        assert!(snapshot_elements(input as Id).is_empty());
        assert_eq!(
            snapshot_elements(result)
                .iter()
                .map(HeldId::id)
                .collect::<Vec<_>>(),
            [first, middle, last]
        );
        objc::arc::release(input as Id);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn accessibility_element_factory_and_unignored_children() {
        crate::bootstrap();
        let role = foundation::string::from_str("AXButton");
        let label = foundation::string::from_str("OK");
        let frame = NSRect {
            origin: foundation::geometry::NSPoint { x: 10.0, y: 20.0 },
            size: foundation::geometry::NSSize {
                width: 80.0,
                height: 24.0,
            },
        };
        let class = objc::class::lookup(c"NSAccessibilityElement").expect("NSAccessibilityElement");
        let kept = unsafe {
            element_with_role(
                objc::class::ptr(class) as Id,
                objc::sel::get("accessibilityElementWithRole:frame:label:parent:"),
                role,
                frame,
                label,
                std::ptr::null_mut(),
            )
        };
        assert_eq!(ax_frame_of(kept), frame);
        assert_eq!(
            unsafe { is_accessibility_element(kept, objc::sel::get("isAccessibilityElement")) },
            1
        );
        let got: unsafe extern "C" fn(Id, Sel) -> Id =
            unsafe { std::mem::transmute(objc::msg::entry()) };
        assert_eq!(
            unsafe { foundation::string::bytes(got(kept, objc::sel::get("accessibilityRole"))) },
            b"AXButton".to_vec()
        );
        assert_eq!(
            unsafe { foundation::string::bytes(got(kept, objc::sel::get("accessibilityLabel"))) },
            b"OK".to_vec()
        );

        let ignored = objc::object::create_instance(class, 0);
        unsafe {
            set_accessibility_element(ignored, objc::sel::get("setAccessibilityElement:"), 0);
        }
        let input = corefoundation::collections::new_array(
            &[
                kept as corefoundation::base::CFTypeRef,
                ignored as corefoundation::base::CFTypeRef,
            ],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        );
        let filtered = NSAccessibilityUnignoredChildren(input as Id);
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetCount(filtered as _) },
            1
        );
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetValueAtIndex(filtered as _, 0) as Id },
            kept
        );
        // An ignored element's own children are unignored in its place.
        let nested = corefoundation::collections::new_array(
            &[kept as corefoundation::base::CFTypeRef],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        );
        unsafe {
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            set(
                ignored,
                objc::sel::get("setAccessibilityChildren:"),
                nested as Id,
            );
        }
        let only_ignored = corefoundation::collections::new_array(
            &[ignored as corefoundation::base::CFTypeRef],
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        );
        let expanded = NSAccessibilityUnignoredChildren(only_ignored as Id);
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetCount(expanded as _) },
            1
        );
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetValueAtIndex(expanded as _, 0) as Id },
            kept
        );
        objc::arc::release(nested as Id);
        objc::arc::release(only_ignored as Id);
        objc::arc::release(input as Id);
        objc::arc::release(ignored);
        objc::arc::release(label);
        objc::arc::release(role);
    }
}
