//! `NSTextAttachment` and `NSTextAttachmentViewProvider`.

use foundation::geometry::{NSPoint, NSRect, NSSize};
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

fn rect_named(receiver: Id, name: &str) -> NSRect {
    NSRect {
        origin: NSPoint {
            x: double(receiver, &format!("{name} x")),
            y: double(receiver, &format!("{name} y")),
        },
        size: NSSize {
            width: double(receiver, &format!("{name} width")),
            height: double(receiver, &format!("{name} height")),
        },
    }
}

fn set_rect_named(receiver: Id, name: &str, rect: NSRect) {
    set_double(receiver, &format!("{name} x"), rect.origin.x);
    set_double(receiver, &format!("{name} y"), rect.origin.y);
    set_double(receiver, &format!("{name} width"), rect.size.width);
    set_double(receiver, &format!("{name} height"), rect.size.height);
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    receiver
}

unsafe extern "C" fn init_with_data(receiver: Id, _sel: Sel, content_data: Id, uti: Id) -> Id {
    unsafe {
        props::set_copied(receiver, objc::sel::get("setContents:"), content_data);
        props::set_copied(receiver, objc::sel::get("setFileType:"), uti);
    }
    receiver
}

unsafe extern "C" fn init_with_file_wrapper(receiver: Id, _sel: Sel, wrapper: Id) -> Id {
    unsafe {
        props::set_retained(receiver, objc::sel::get("setFileWrapper:"), wrapper);
    }
    receiver
}

/// `-image`: the image set on the attachment, or one made from `contents` on
/// first use, the way AppKit derives an attachment's image from its data.
unsafe extern "C" fn image(receiver: Id, _sel: Sel) -> Id {
    let stored = props::object(receiver, "image");
    if !stored.is_null() {
        return stored;
    }
    let data = props::object(receiver, "contents");
    if data.is_null() {
        return std::ptr::null_mut();
    }
    let Some(class) = objc::class::lookup(c"NSImage") else {
        return std::ptr::null_mut();
    };
    // SAFETY: `+alloc` and `-initWithData:` are `id (id, SEL)` and
    // `id (id, SEL, NSData *)`.
    unsafe {
        let alloc: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        let alloc = alloc(objc::class::ptr(class) as Id, objc::sel::get("alloc"));
        if alloc.is_null() {
            return std::ptr::null_mut();
        }
        let init: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(objc::msg::entry());
        let image = init(alloc, objc::sel::get("initWithData:"), data);
        if image.is_null() {
            objc::arc::release(alloc);
            return std::ptr::null_mut();
        }
        props::set_retained(receiver, objc::sel::get("setImage:"), image);
        objc::arc::release(image);
        image
    }
}

unsafe extern "C" fn bounds(receiver: Id, _sel: Sel) -> NSRect {
    rect_named(receiver, "bounds")
}

unsafe extern "C" fn set_bounds(receiver: Id, _sel: Sel, rect: NSRect) {
    set_rect_named(receiver, "bounds", rect);
}

unsafe extern "C" fn init_view_provider(
    receiver: Id,
    _sel: Sel,
    text_attachment: Id,
    parent_view: Id,
    text_layout_manager: Id,
    location: Id,
) -> Id {
    unsafe {
        props::set_assigned(
            receiver,
            objc::sel::get("setTextAttachment:"),
            text_attachment,
        );
        props::set_assigned(receiver, objc::sel::get("setParentView:"), parent_view);
        props::set_assigned(
            receiver,
            objc::sel::get("setTextLayoutManager:"),
            text_layout_manager,
        );
        props::set_retained(receiver, objc::sel::get("setLocation:"), location);
    }
    receiver
}

unsafe extern "C" fn load_view(_receiver: Id, _sel: Sel) {}

unsafe extern "C" fn attachment_bounds(
    receiver: Id,
    _sel: Sel,
    _attributes: Id,
    _location: Id,
    _text_container: Id,
    _proposed_line_fragment: NSRect,
    _position: NSPoint,
) -> NSRect {
    let attachment = props::object(receiver, "textAttachment");
    if attachment.is_null() {
        return NSRect::default();
    }
    rect_named(attachment, "bounds")
}

pub(crate) fn install() {
    let attachment = objc::class::lookup(c"NSTextAttachment").expect("declared before its methods");
    properties!(attachment, {
        copied "contents", "setContents:";
        copied "fileType", "setFileType:";
        retained "image", "setImage:";
        retained "fileWrapper", "setFileWrapper:";
        retained "attachmentCell", "setAttachmentCell:";
        bool "allowsTextAttachmentView", "setAllowsTextAttachmentView:";
    });
    methods!(attachment, {
        "init" => init, c"@16@0:8";
        "initWithData:ofType:" => init_with_data, c"@32@0:8@16@24";
        "initWithFileWrapper:" => init_with_file_wrapper, c"@24@0:8@16";
        "image" => image, c"@16@0:8";
        "bounds" => bounds, c"{CGRect={CGPoint=dd}{CGSize=dd}}16@0:8";
        "setBounds:" => set_bounds, c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
    });

    let provider =
        objc::class::lookup(c"NSTextAttachmentViewProvider").expect("declared before its methods");
    properties!(provider, {
        assigned "textAttachment", "setTextAttachment:";
        assigned "parentView", "setParentView:";
        assigned "textLayoutManager", "setTextLayoutManager:";
        retained "location", "setLocation:";
        retained "view", "setView:";
        bool "tracksTextAttachmentViewBounds", "setTracksTextAttachmentViewBounds:";
    });
    methods!(provider, {
        "initWithTextAttachment:parentView:textLayoutManager:location:" => init_view_provider,
            c"@48@0:8@16@24@32@40";
        "loadView" => load_view, c"v16@0:8";
        "attachmentBoundsForAttributes:location:textContainer:proposedLineFragment:position:" => attachment_bounds,
            c"{CGRect={CGPoint=dd}{CGSize=dd}}88@0:8@16@24@32{CGRect={CGPoint=dd}{CGSize=dd}}40{CGPoint=dd}72";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_attachment_stores_data_type_and_bounds() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextAttachment").expect("NSTextAttachment");
        let attachment = objc::object::create_instance(class, 0);
        let uti = foundation::string::from_str("public.png");
        let data = foundation::string::from_str("raw");
        let attachment = unsafe {
            init_with_data(
                attachment,
                objc::sel::get("initWithData:ofType:"),
                data,
                uti,
            )
        };
        let rect = NSRect {
            origin: NSPoint { x: 1.0, y: 2.0 },
            size: NSSize {
                width: 32.0,
                height: 16.0,
            },
        };
        unsafe {
            set_bounds(attachment, objc::sel::get("setBounds:"), rect);
        }
        assert_eq!(props::object(attachment, "contents"), data);
        assert_eq!(props::object(attachment, "fileType"), uti);
        assert_eq!(rect_named(attachment, "bounds"), rect);
        objc::arc::release(uti);
        objc::arc::release(data);
        objc::arc::release(attachment);
    }

    #[test]
    fn image_is_derived_from_image_data() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextAttachment").expect("NSTextAttachment");
        let attachment = objc::object::create_instance(class, 0);
        let png: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1F, 0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9C, 0x63, 0x60, 0x00, 0x00, 0x00, 0x02, 0x00, 0x01, 0xE2, 0x21, 0xBC, 0x33, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let data = corefoundation::collections::new_data(png.to_vec()) as Id;
        let uti = foundation::string::from_str("public.png");
        let attachment = unsafe {
            init_with_data(
                attachment,
                objc::sel::get("initWithData:ofType:"),
                data,
                uti,
            )
        };
        let got = unsafe { image(attachment, objc::sel::get("image")) };
        assert!(!got.is_null());
        let again = unsafe { image(attachment, objc::sel::get("image")) };
        assert_eq!(got, again);
        // SAFETY: `-size` is `CGSize (id, SEL)` on an NSImage.
        let size = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> NSSize =
                std::mem::transmute(objc::msg::entry());
            f(got, objc::sel::get("size"))
        };
        assert_eq!(
            size,
            NSSize {
                width: 1.0,
                height: 1.0
            }
        );
        objc::arc::release(data);
        objc::arc::release(uti);
        objc::arc::release(attachment);
    }

    #[test]
    fn view_provider_delegates_bounds_to_attachment() {
        crate::bootstrap();
        let attach_class = objc::class::lookup(c"NSTextAttachment").expect("NSTextAttachment");
        let attachment = objc::object::create_instance(attach_class, 0);
        let rect = NSRect {
            origin: NSPoint { x: 0.0, y: 4.0 },
            size: NSSize {
                width: 20.0,
                height: 10.0,
            },
        };
        unsafe {
            set_bounds(attachment, objc::sel::get("setBounds:"), rect);
        }
        let prov_class = objc::class::lookup(c"NSTextAttachmentViewProvider")
            .expect("NSTextAttachmentViewProvider");
        let provider = objc::object::create_instance(prov_class, 0);
        let provider = unsafe {
            init_view_provider(
                provider,
                objc::sel::get("initWithTextAttachment:parentView:textLayoutManager:location:"),
                attachment,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        assert_eq!(props::object(provider, "textAttachment"), attachment);
        let got = unsafe {
            attachment_bounds(
                provider,
                objc::sel::get(
                    "attachmentBoundsForAttributes:location:textContainer:proposedLineFragment:position:",
                ),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                NSRect::default(),
                NSPoint::default(),
            )
        };
        assert_eq!(got, rect);
        objc::arc::release(provider);
        objc::arc::release(attachment);
    }
}
