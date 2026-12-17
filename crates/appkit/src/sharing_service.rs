//! `NSSharingService`: minimal AppKit sharing service representation.

use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::props::{self, properties};

unsafe extern "C" fn init_with_title(
    receiver: Id,
    _sel: Sel,
    title: Id,
    image: Id,
    alternate_image: Id,
    handler: Id,
) -> Id {
    unsafe {
        props::set_copied(receiver, objc::sel::get("setTitle:"), title);
        props::set_retained(receiver, objc::sel::get("setImage:"), image);
        props::set_retained(
            receiver,
            objc::sel::get("setAlternateImage:"),
            alternate_image,
        );
        props::set_retained(receiver, objc::sel::get("setHandler:"), handler);
    }
    receiver
}

unsafe extern "C" fn sharing_service_named(_class: Id, _sel: Sel, _name: Id) -> Id {
    // No system sharing services are wired up in this environment.
    std::ptr::null_mut()
}

unsafe extern "C" fn sharing_services_for_items(_class: Id, _sel: Sel, _items: Id) -> Id {
    let array = corefoundation::collections::new_array(
        &[],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    unsafe { corefoundation::api::CFAutorelease(array) as Id }
}

unsafe extern "C" fn can_perform_with_items(_receiver: Id, _sel: Sel, _items: Id) -> u8 {
    0
}

unsafe extern "C" fn perform_with_items(_receiver: Id, _sel: Sel, _items: Id) {}

pub(crate) fn install() {
    let class = objc::class::lookup(c"NSSharingService").expect("declared before its methods");
    class_methods!(class, {
        "sharingServiceNamed:" => sharing_service_named, c"@24@0:8@16";
        "sharingServicesForItems:" => sharing_services_for_items, c"@24@0:8@16";
    });
    properties!(class, {
        assigned "delegate", "setDelegate:";
        copied "title", "setTitle:";
        copied "menuItemTitle", "setMenuItemTitle:";
        retained "image", "setImage:";
        retained "alternateImage", "setAlternateImage:";
        copied "recipients", "setRecipients:";
        copied "subject", "setSubject:";
        retained "handler", "setHandler:";
    });
    methods!(class, {
        "initWithTitle:image:alternateImage:handler:" => init_with_title, c"@48@0:8@16@24@32@?40";
        "canPerformWithItems:" => can_perform_with_items, c"c24@0:8@16";
        "performWithItems:" => perform_with_items, c"v24@0:8@16";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sharing_service_stores_title_and_returns_empty_list() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSSharingService").expect("NSSharingService");
        let service = objc::object::create_instance(class, 0);
        let title = foundation::string::from_str("Share");
        let service = unsafe {
            init_with_title(
                service,
                objc::sel::get("initWithTitle:image:alternateImage:handler:"),
                title,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(props::object(service, "title"), title);
        assert_eq!(
            unsafe {
                can_perform_with_items(
                    service,
                    objc::sel::get("canPerformWithItems:"),
                    std::ptr::null_mut(),
                )
            },
            0
        );
        let list = unsafe {
            sharing_services_for_items(
                objc::class::ptr(class) as Id,
                objc::sel::get("sharingServicesForItems:"),
                std::ptr::null_mut(),
            )
        };
        assert!(!list.is_null());
        assert_eq!(
            unsafe { corefoundation::api::CFArrayGetCount(list as _) },
            0
        );
        objc::arc::release(title);
        objc::arc::release(service);
    }
}
