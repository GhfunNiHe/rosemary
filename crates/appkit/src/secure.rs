//! `NSSecureTextField`: a text field that shows bullets instead of the text.

use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;

/// `-[NSSecureTextField drawRect:]`: the ordinary field's drawing with the
/// value's characters shown as bullets; see `crate::label`.
unsafe extern "C" fn draw_rect(receiver: Id, sel: Sel, dirty: foundation::geometry::NSRect) {
    unsafe { crate::label::draw_secure_rect(receiver, sel, dirty) }
}

unsafe extern "C" fn cell_class(_class: Id, _sel: Sel) -> Id {
    let class = objc::class::lookup(c"NSSecureTextFieldCell").expect("declared");
    objc::class::ptr(class) as Id
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSSecureTextField").expect("declared before its methods");
    crate::define::class_methods!(class, {
        "cellClass" => cell_class, c"#16@0:8";
    });
    methods!(class, {
        "drawRect:" => draw_rect, c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secure_text_field_is_a_text_field_with_a_secure_cell() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSSecureTextField").expect("NSSecureTextField");
        let field_class = objc::class::lookup(c"NSTextField").expect("NSTextField");
        assert!(class.chain().any(|c| std::ptr::eq(c, field_class)));
        let cell = unsafe { cell_class(std::ptr::null_mut(), objc::sel::get("cellClass")) };
        let expected = objc::class::lookup(c"NSSecureTextFieldCell").expect("cell class");
        assert_eq!(cell as *mut objc::class::Class, objc::class::ptr(expected));
    }
}
