//! The C half of `NSAccessibility`.
//!
//! No assistive technology connects to a guest here, so posting a
//! notification reaches nobody - which is what it does on a Mac with none
//! running. The functions that answer questions answer them from the element.
#![allow(non_snake_case)]

use foundation::geometry::NSRect;
use objc::object::Id;
use objc::sel::Sel;

fn responds(receiver: Id, selector: Sel) -> bool {
    // SAFETY: a live object or nil.
    unsafe { objc::object::class_of(receiver) }.is_some_and(|c| c.method(selector).is_some())
}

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
    let role = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        f(element, selector)
    };
    describe(role)
}

/// `id NSAccessibilityUnignoredAncestor(id element)`: the element itself
/// unless it says it is ignored, then its parent, and so on.
pub extern "C" fn NSAccessibilityUnignoredAncestor(element: Id) -> Id {
    let ignored = objc::sel::get("isAccessibilityElement");
    let parent = objc::sel::get("accessibilityParent");
    let mut at = element;
    for _ in 0..64 {
        if at.is_null() || !responds(at, ignored) {
            return at;
        }
        // SAFETY: `-isAccessibilityElement` returns BOOL.
        let is_element = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> i8 = std::mem::transmute(objc::msg::entry());
            f(at, ignored)
        };
        if is_element != 0 || !responds(at, parent) {
            return at;
        }
        // SAFETY: `-accessibilityParent` returns an object.
        at = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            f(at, parent)
        };
    }
    at
}

/// Expands `item` the way `NSAccessibilityUnignoredChildren` does: an element
/// that is not ignored is kept, and an ignored one is replaced by its own
/// unignored children, recursively.
fn collect_unignored(item: Id, out: &mut Vec<corefoundation::base::CFTypeRef>, depth: usize) {
    if item.is_null() || depth > 64 {
        return;
    }
    let ignored = objc::sel::get("isAccessibilityElement");
    if !responds(item, ignored) {
        out.push(item as corefoundation::base::CFTypeRef);
        return;
    }
    // SAFETY: `-isAccessibilityElement` returns BOOL.
    let is_element = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> i8 = std::mem::transmute(objc::msg::entry());
        f(item, ignored)
    };
    if is_element != 0 {
        out.push(item as corefoundation::base::CFTypeRef);
        return;
    }
    let children_sel = objc::sel::get("accessibilityChildren");
    if !responds(item, children_sel) {
        return;
    }
    // SAFETY: `-accessibilityChildren` returns an NSArray (or nil).
    let kids = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        f(item, children_sel)
    };
    if kids.is_null() {
        return;
    }
    // SAFETY: CFArrayGetCount/ValueAtIndex accept any CFArray/NSArray.
    let count = unsafe { corefoundation::api::CFArrayGetCount(kids as _) };
    for i in 0..count {
        // SAFETY: index is within bounds.
        let kid = unsafe { corefoundation::api::CFArrayGetValueAtIndex(kids as _, i) as Id };
        collect_unignored(kid, out, depth + 1);
    }
}

/// `NSArray *NSAccessibilityUnignoredChildren(NSArray *originalChildren)`.
pub extern "C" fn NSAccessibilityUnignoredChildren(children: Id) -> Id {
    let mut out = Vec::new();
    if !children.is_null() {
        // SAFETY: CFArrayGetCount/ValueAtIndex accept any CFArray/NSArray.
        let count = unsafe { corefoundation::api::CFArrayGetCount(children as _) };
        for i in 0..count {
            // SAFETY: index is within bounds.
            let item =
                unsafe { corefoundation::api::CFArrayGetValueAtIndex(children as _, i) as Id };
            collect_unignored(item, &mut out, 0);
        }
    }
    let array = corefoundation::collections::new_array(
        &out,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    // SAFETY: fresh array owned by this call.
    unsafe { corefoundation::api::CFAutorelease(array) as Id }
}

/// `NSRect NSAccessibilityFrameInView(NSView *, NSRect)`: the rectangle in
/// screen coordinates.
pub unsafe extern "C" fn NSAccessibilityFrameInView(view: Id, rect: NSRect) -> NSRect {
    if view.is_null() {
        return rect;
    }
    // SAFETY: NSView's and NSWindow's documented signatures; both return an
    // NSRect, which travels through the `_stret` entry.
    unsafe {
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
            return in_window;
        }
        let to_screen: unsafe extern "C" fn(Id, Sel, NSRect) -> NSRect =
            std::mem::transmute(objc::msg::entry_stret());
        to_screen(window, objc::sel::get("convertRectToScreen:"), in_window)
    }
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
    "accessibilityParent", "setAccessibilityParent:", ASSIGN;
}

/// `-isAccessibilityElement` and its setter. Absent means the default, which
/// the receiver's class decides; this keeps only an explicit answer.
static ELEMENT: u8 = 0;

unsafe extern "C" fn is_accessibility_element(receiver: Id, _sel: Sel) -> u8 {
    let value = objc::arc::associated(receiver, &ELEMENT as *const u8 as *const std::ffi::c_void);
    // Stored as 1 for NO and 2 for YES, which no object is.
    (value as usize == 2) as u8
}

unsafe extern "C" fn set_accessibility_element(receiver: Id, _sel: Sel, element: u8) {
    objc::arc::set_associated(
        receiver,
        &ELEMENT as *const u8 as *const std::ffi::c_void,
        (if element != 0 { 2usize } else { 1 }) as Id,
    );
}

unsafe extern "C" fn accessibility_enabled(_receiver: Id, _sel: Sel) -> u8 {
    1
}

unsafe extern "C" fn set_ignored_flag(_receiver: Id, _sel: Sel, _flag: u8) {}

pub(crate) fn install() {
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

unsafe extern "C" fn accessibility_frame(receiver: Id, _sel: Sel) -> NSRect {
    ax_frame_of(receiver)
}

unsafe extern "C" fn set_accessibility_frame(receiver: Id, _sel: Sel, rect: NSRect) {
    ax_set_frame_of(receiver, rect);
}

unsafe extern "C" fn element_with_role(
    _class: Id,
    _sel: Sel,
    role: Id,
    frame: NSRect,
    label: Id,
    parent: Id,
) -> Id {
    let class = objc::class::lookup(c"NSAccessibilityElement").expect("NSAccessibilityElement");
    let element = objc::object::create_instance(class, 0);
    unsafe {
        element_init(element, objc::sel::get("init"));
        let set_id: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
        if !role.is_null() {
            set_id(element, objc::sel::get("setAccessibilityRole:"), role);
        }
        ax_set_frame_of(element, frame);
        if !label.is_null() {
            set_id(element, objc::sel::get("setAccessibilityLabel:"), label);
        }
        if !parent.is_null() {
            set_id(element, objc::sel::get("setAccessibilityParent:"), parent);
        }
    }
    objc::arc::autorelease(element)
}

#[cfg(test)]
mod tests {
    use super::*;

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
