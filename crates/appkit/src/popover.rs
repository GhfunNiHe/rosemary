//! `NSPopover` and `NSPopoverTouchBarItem`.

use foundation::geometry::{NSRect, NSSize};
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

fn size_of(receiver: Id) -> NSSize {
    NSSize {
        width: double(receiver, "contentSize width"),
        height: double(receiver, "contentSize height"),
    }
}

fn set_size_of(receiver: Id, size: NSSize) {
    set_double(receiver, "contentSize width", size.width);
    set_double(receiver, "contentSize height", size.height);
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    // AppKit defaults: animates = YES, behavior = NSPopoverBehaviorApplicationDefined (0).
    props::set_integer_of(receiver, "animates", 1);
    receiver
}

unsafe extern "C" fn content_size(receiver: Id, _sel: Sel) -> NSSize {
    size_of(receiver)
}

unsafe extern "C" fn set_content_size(receiver: Id, _sel: Sel, size: NSSize) {
    set_size_of(receiver, size);
}

unsafe extern "C" fn show_relative_to_rect(
    receiver: Id,
    _sel: Sel,
    _rect: NSRect,
    _view: Id,
    _edge: usize,
) {
    props::set_integer_of(receiver, "shown", 1);
}

unsafe extern "C" fn close(receiver: Id, _sel: Sel) {
    props::set_integer_of(receiver, "shown", 0);
}

unsafe extern "C" fn perform_close(receiver: Id, _sel: Sel, _sender: Id) {
    props::set_integer_of(receiver, "shown", 0);
}

unsafe extern "C" fn init_with_identifier(receiver: Id, _sel: Sel, identifier: Id) -> Id {
    unsafe {
        props::set_copied(receiver, objc::sel::get("setIdentifier:"), identifier);
    }
    receiver
}

unsafe extern "C" fn show_popover(receiver: Id, _sel: Sel, _sender: Id) {
    let popover = props::object(receiver, "popover");
    if !popover.is_null() {
        props::set_integer_of(popover, "shown", 1);
    }
}

unsafe extern "C" fn dismiss_popover(receiver: Id, _sel: Sel, _sender: Id) {
    let popover = props::object(receiver, "popover");
    if !popover.is_null() {
        props::set_integer_of(popover, "shown", 0);
    }
}

pub(crate) fn install() {
    let popover = objc::class::lookup(c"NSPopover").expect("declared before its methods");
    properties!(popover, {
        retained "contentViewController", "setContentViewController:";
        assigned "delegate", "setDelegate:";
        integer "behavior", "setBehavior:";
        bool "animates", "setAnimates:";
        bool "isShown", "setShown:";
    });
    methods!(popover, {
        "init" => init, c"@16@0:8";
        "contentSize" => content_size, c"{CGSize=dd}16@0:8";
        "setContentSize:" => set_content_size, c"v32@0:8{CGSize=dd}16";
        "showRelativeToRect:ofView:preferredEdge:" => show_relative_to_rect,
            c"v64@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16@48Q56";
        "close" => close, c"v16@0:8";
        "performClose:" => perform_close, c"v24@0:8@16";
    });

    let item = objc::class::lookup(c"NSPopoverTouchBarItem").expect("declared before its methods");
    properties!(item, {
        copied "identifier", "setIdentifier:";
        retained "popover", "setPopover:";
        retained "pressAndHoldPopover", "setPressAndHoldPopover:";
        retained "collapsedRepresentation", "setCollapsedRepresentation:";
        retained "collapsedRepresentationImage", "setCollapsedRepresentationImage:";
        copied "collapsedRepresentationLabel", "setCollapsedRepresentationLabel:";
        copied "customizationLabel", "setCustomizationLabel:";
        bool "showsCloseButton", "setShowsCloseButton:";
    });
    methods!(item, {
        "init" => init_plain, c"@16@0:8";
        "initWithIdentifier:" => init_with_identifier, c"@24@0:8@16";
        "showPopover:" => show_popover, c"v24@0:8@16";
        "dismissPopover:" => dismiss_popover, c"v24@0:8@16";
    });
}

unsafe extern "C" fn init_plain(receiver: Id, _sel: Sel) -> Id {
    receiver
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popover_tracks_state_and_visibility() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSPopover").expect("NSPopover");
        let popover = objc::object::create_instance(class, 0);
        let popover = unsafe { init(popover, objc::sel::get("init")) };
        assert_eq!(props::integer(popover, "animates"), 1);
        assert_eq!(
            unsafe { props::get_bool(popover, objc::sel::get("isShown")) },
            0
        );
        unsafe {
            props::set_integer(popover, objc::sel::get("setBehavior:"), 1);
            set_content_size(
                popover,
                objc::sel::get("setContentSize:"),
                NSSize {
                    width: 240.0,
                    height: 160.0,
                },
            );
            show_relative_to_rect(
                popover,
                objc::sel::get("showRelativeToRect:ofView:preferredEdge:"),
                NSRect::default(),
                std::ptr::null_mut(),
                0,
            );
        }
        assert_eq!(props::integer(popover, "behavior"), 1);
        assert_eq!(size_of(popover).width, 240.0);
        assert_eq!(size_of(popover).height, 160.0);
        assert_eq!(
            unsafe { props::get_bool(popover, objc::sel::get("isShown")) },
            1
        );
        unsafe { close(popover, objc::sel::get("close")) };
        assert_eq!(
            unsafe { props::get_bool(popover, objc::sel::get("isShown")) },
            0
        );
        unsafe {
            show_relative_to_rect(
                popover,
                objc::sel::get("showRelativeToRect:ofView:preferredEdge:"),
                NSRect::default(),
                std::ptr::null_mut(),
                1,
            );
            perform_close(
                popover,
                objc::sel::get("performClose:"),
                std::ptr::null_mut(),
            );
        }
        assert_eq!(
            unsafe { props::get_bool(popover, objc::sel::get("isShown")) },
            0
        );
        objc::arc::release(popover);
    }

    #[test]
    fn popover_touch_bar_item_shows_and_dismisses_popover() {
        crate::bootstrap();
        let popover_class = objc::class::lookup(c"NSPopover").expect("NSPopover");
        let popover = objc::object::create_instance(popover_class, 0);
        let item_class =
            objc::class::lookup(c"NSPopoverTouchBarItem").expect("NSPopoverTouchBarItem");
        let item = objc::object::create_instance(item_class, 0);
        let id = foundation::string::from_str("com.example.popover");
        let item = unsafe { init_with_identifier(item, objc::sel::get("initWithIdentifier:"), id) };
        unsafe {
            props::set_retained(item, objc::sel::get("setPopover:"), popover);
            show_popover(item, objc::sel::get("showPopover:"), std::ptr::null_mut());
        }
        assert_eq!(
            unsafe { props::get_bool(popover, objc::sel::get("isShown")) },
            1
        );
        unsafe {
            dismiss_popover(
                item,
                objc::sel::get("dismissPopover:"),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(
            unsafe { props::get_bool(popover, objc::sel::get("isShown")) },
            0
        );
        objc::arc::release(id);
        objc::arc::release(item);
        objc::arc::release(popover);
    }
}
