//! `NSShadow`: drop shadow attributes used by text and graphics drawing.

use std::ffi::c_void;

use foundation::geometry::NSSize;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;
use crate::props::{self, properties};

fn double(receiver: Id, name: &str) -> f64 {
    f64::from_bits(props::integer(receiver, name) as u64)
}

fn set_double(receiver: Id, name: &str, value: f64) {
    props::set_integer_of(receiver, name, value.to_bits() as usize);
}

fn offset_of(receiver: Id) -> NSSize {
    NSSize {
        width: double(receiver, "shadowOffset width"),
        height: double(receiver, "shadowOffset height"),
    }
}

fn set_offset_of(receiver: Id, size: NSSize) {
    set_double(receiver, "shadowOffset width", size.width);
    set_double(receiver, "shadowOffset height", size.height);
}

unsafe extern "C" fn shadow_offset(receiver: Id, _sel: Sel) -> NSSize {
    offset_of(receiver)
}

unsafe extern "C" fn set_shadow_offset(receiver: Id, _sel: Sel, offset: NSSize) {
    set_offset_of(receiver, offset);
}

/// `-set`: activates the shadow on the current graphics context.
///
/// Shadow rasterization is not yet wired into the graphics state, so this is
/// a no-op once the properties have been stored on the receiver.
unsafe extern "C" fn set(_receiver: Id, _sel: Sel) {}

unsafe extern "C" fn copy_with_zone(receiver: Id, _sel: Sel, _zone: *const c_void) -> Id {
    let class = objc::class::lookup(c"NSShadow").expect("declared before its methods");
    let copy = objc::object::create_instance(class, 0);
    set_offset_of(copy, offset_of(receiver));
    set_double(
        copy,
        "shadowBlurRadius",
        double(receiver, "shadowBlurRadius"),
    );
    let color = props::object(receiver, "shadowColor");
    unsafe {
        props::set_copied(copy, objc::sel::get("setShadowColor:"), color);
    }
    copy
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    receiver
}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSShadow").expect("declared before its methods");
    properties!(class, {
        double "shadowBlurRadius", "setShadowBlurRadius:";
        copied "shadowColor", "setShadowColor:";
    });
    methods!(class, {
        "init" => init, c"@16@0:8";
        "shadowOffset" => shadow_offset, c"{CGSize=dd}16@0:8";
        "setShadowOffset:" => set_shadow_offset, c"v32@0:8{CGSize=dd}16";
        "set" => set, c"v16@0:8";
        "copyWithZone:" => copy_with_zone, c"@24@0:8^v16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shadow_stores_properties_and_copies() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSShadow").expect("NSShadow");
        let shadow = objc::object::create_instance(class, 0);
        let color = crate::color::named_color("blackColor").expect("blackColor");
        unsafe {
            set_shadow_offset(
                shadow,
                objc::sel::get("setShadowOffset:"),
                NSSize {
                    width: 2.0,
                    height: -3.0,
                },
            );
            props::set_double(shadow, objc::sel::get("setShadowBlurRadius:"), 4.5);
            props::set_copied(shadow, objc::sel::get("setShadowColor:"), color);
            set(shadow, objc::sel::get("set"));
        }
        let copied =
            unsafe { copy_with_zone(shadow, objc::sel::get("copyWithZone:"), std::ptr::null()) };
        assert_eq!(offset_of(copied).width, 2.0);
        assert_eq!(offset_of(copied).height, -3.0);
        assert_eq!(double(copied, "shadowBlurRadius"), 4.5);
        assert_eq!(props::object(copied, "shadowColor"), color);
        objc::arc::release(copied);
        objc::arc::release(shadow);
    }
}
