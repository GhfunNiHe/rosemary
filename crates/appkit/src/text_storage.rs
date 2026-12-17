//! `NSTextStorage`: the mutable attributed string behind a text view, with a
//! delegate and its layout managers.

use foundation::geometry::NSRange;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;
use crate::props::{self, properties};

unsafe fn send0(receiver: Id, selector: &str) -> Id {
    let f: unsafe extern "C" fn(Id, Sel) -> Id = unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { f(receiver, objc::sel::get(selector)) }
}

unsafe fn send(receiver: Id, selector: &str, arg: Id) -> Id {
    let f: unsafe extern "C" fn(Id, Sel, Id) -> Id =
        unsafe { std::mem::transmute(objc::msg::entry()) };
    unsafe { f(receiver, objc::sel::get(selector), arg) }
}

unsafe extern "C" fn layout_managers(receiver: Id, _sel: Sel) -> Id {
    let existing = props::object(receiver, "layoutManagers");
    if !existing.is_null() {
        return existing;
    }
    let class = objc::class::lookup(c"NSMutableArray").expect("Foundation registered it");
    let allocated = unsafe { send0(objc::class::ptr(class) as Id, "alloc") };
    let array = unsafe { send0(allocated, "init") };
    unsafe {
        props::set_retained(receiver, objc::sel::get("setLayoutManagers:"), array);
    }
    objc::arc::release(array);
    array
}

unsafe extern "C" fn add_layout_manager(receiver: Id, _sel: Sel, manager: Id) {
    if manager.is_null() {
        return;
    }
    let array = unsafe { layout_managers(receiver, objc::sel::get("layoutManagers")) };
    unsafe {
        send(array, "addObject:", manager);
    }
}

unsafe extern "C" fn remove_layout_manager(receiver: Id, _sel: Sel, manager: Id) {
    if manager.is_null() {
        return;
    }
    let array = props::object(receiver, "layoutManagers");
    if !array.is_null() {
        unsafe {
            send(array, "removeObject:", manager);
        }
    }
}

unsafe extern "C" fn edited(
    receiver: Id,
    _sel: Sel,
    _edited_mask: usize,
    _range: NSRange,
    _delta: isize,
) {
    // No layout manager redraws from this yet; the text itself is Foundation's.
    let _ = receiver;
}

unsafe extern "C" fn process_editing(_receiver: Id, _sel: Sel) {}

unsafe extern "C" fn fix_attributes_in_range(_receiver: Id, _sel: Sel, _range: NSRange) {}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSTextStorage").expect("declared before its methods");
    properties!(class, {
        assigned "delegate", "setDelegate:";
        retained "layoutManagers", "setLayoutManagers:";
        retained "layoutManager", "setLayoutManager:";
    });
    methods!(class, {
        "layoutManagers" => layout_managers, c"@16@0:8";
        "addLayoutManager:" => add_layout_manager, c"v24@0:8@16";
        "removeLayoutManager:" => remove_layout_manager, c"v24@0:8@16";
        "edited:range:changeInLength:" => edited, c"v48@0:8Q16{_NSRange=QQ}24q40";
        "processEditing" => process_editing, c"v16@0:8";
        "fixAttributesInRange:" => fix_attributes_in_range, c"v32@0:8{_NSRange=QQ}16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_storage_is_a_mutable_attributed_string_with_layout_managers() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextStorage").expect("NSTextStorage");
        let mutable =
            objc::class::lookup(c"NSMutableAttributedString").expect("NSMutableAttributedString");
        assert!(class.chain().any(|c| std::ptr::eq(c, mutable)));
        let storage = objc::object::create_instance(class, 0);
        let text = foundation::string::from_str("hello");
        let storage = unsafe { send(storage, "initWithString:", text) };
        let string = unsafe { send0(storage, "string") };
        assert_eq!(
            unsafe { foundation::string::bytes(string) },
            b"hello".to_vec()
        );
        let managers = unsafe { layout_managers(storage, objc::sel::get("layoutManagers")) };
        assert!(!managers.is_null());
        assert_eq!(props::object(storage, "layoutManagers"), managers);
        objc::arc::release(text);
        objc::arc::release(storage);
    }
}
