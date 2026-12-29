//! `NSTextStorage`: the mutable attributed string behind a text view, with a
//! delegate and its layout managers.

use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

use foundation::geometry::NSRange;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;
use crate::props::{self, properties};

/// One character replacement recorded on a tracked `NSTextStorage`.
#[derive(Clone, Copy, Debug)]
pub(crate) struct StorageEdit {
    pub(crate) range: NSRange,
    pub(crate) inserted_len: usize,
    pub(crate) before_len: usize,
}

/// Zeroing weak reference to an owning `NSTextView`.
struct WeakOwner(*mut Id);

// SAFETY: `objc::arc` weak table operations are synchronized internally.
unsafe impl Send for WeakOwner {}

impl WeakOwner {
    fn new(target: Id) -> Self {
        let slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        objc::arc::init_weak(slot, target);
        Self(slot)
    }

    fn load_retained(&self) -> Option<Id> {
        let object = objc::arc::load_weak_retained(self.0);
        (!object.is_null()).then_some(object)
    }
}

impl Drop for WeakOwner {
    fn drop(&mut self) {
        objc::arc::destroy_weak(self.0);
        // SAFETY: allocated by `Box::into_raw` in `WeakOwner::new`.
        unsafe { drop(Box::from_raw(self.0)) };
    }
}

struct TrackedEdits {
    owner: Option<WeakOwner>,
    edits: Vec<StorageEdit>,
}

const FLUSH_THRESHOLD: usize = 256;

fn tracked_edits() -> &'static Mutex<HashMap<usize, TrackedEdits>> {
    static TRACKED: OnceLock<Mutex<HashMap<usize, TrackedEdits>>> = OnceLock::new();
    TRACKED.get_or_init(Default::default)
}

thread_local! {
    /// Suppresses edit recording for the storage currently being updated by
    /// `NSTextView`'s own `sync_to_storage`.
    static SUPPRESSED_STORAGE: Cell<usize> = const { Cell::new(0) };
}

pub(crate) struct SuppressGuard(usize);

impl Drop for SuppressGuard {
    fn drop(&mut self) {
        SUPPRESSED_STORAGE.with(|cell| cell.set(self.0));
    }
}

pub(crate) fn suppress_recording(storage: Id) -> SuppressGuard {
    let previous = SUPPRESSED_STORAGE.with(|cell| cell.replace(storage as usize));
    SuppressGuard(previous)
}

pub(crate) fn track(storage: Id, owner: Id) {
    if storage.is_null() {
        return;
    }
    let old_owner = {
        let mut map = tracked_edits().lock().unwrap_or_else(|e| e.into_inner());
        let entry = map.entry(storage as usize).or_insert_with(|| TrackedEdits {
            owner: None,
            edits: Vec::new(),
        });
        let next_owner = (!owner.is_null()).then(|| WeakOwner::new(owner));
        std::mem::replace(&mut entry.owner, next_owner)
    };
    drop(old_owner);
}

pub(crate) fn untrack(storage: Id) {
    if storage.is_null() {
        return;
    }
    let removed = tracked_edits()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(storage as usize));
    drop(removed);
}

pub(crate) fn take_edits(storage: Id) -> Vec<StorageEdit> {
    if storage.is_null() {
        return Vec::new();
    }
    let mut map = tracked_edits().lock().unwrap_or_else(|e| e.into_inner());
    let Some(entry) = map.get_mut(&(storage as usize)) else {
        return Vec::new();
    };
    std::mem::take(&mut entry.edits)
}

fn record_edit(storage: Id, range: NSRange, inserted_len: usize, before_len: usize) {
    if storage.is_null() || (range.length == 0 && inserted_len == 0) {
        return;
    }
    if SUPPRESSED_STORAGE.with(Cell::get) == storage as usize {
        return;
    }
    let (owner_to_notify, flush_owner) = {
        let mut map = tracked_edits().lock().unwrap_or_else(|e| e.into_inner());
        let Some(entry) = map.get_mut(&(storage as usize)) else {
            return;
        };
        entry.edits.push(StorageEdit {
            range,
            inserted_len,
            before_len,
        });
        let owner = entry.owner.as_ref().and_then(WeakOwner::load_retained);
        let should_flush = entry.edits.len() >= FLUSH_THRESHOLD;
        (owner, should_flush)
    };
    if let Some(owner) = owner_to_notify {
        if flush_owner {
            crate::text::flush_storage_edits(owner);
        }
        crate::text::storage_needs_display(owner);
        objc::arc::release(owner);
    }
}

fn mutable_super_imp(selector: &str) -> *const std::ffi::c_void {
    let mutable =
        objc::class::lookup(c"NSMutableAttributedString").expect("NSMutableAttributedString");
    mutable
        .method(objc::sel::get(selector))
        .expect("NSMutableAttributedString method")
        .implementation()
}

unsafe fn string_utf16_len(value: Id) -> usize {
    if value.is_null() {
        return 0;
    }
    // SAFETY: `value` is an `NSString` / `CFString`.
    unsafe { corefoundation::string::as_string(value.cast()) }.map_or(0, |s| s.units().len())
}

unsafe fn attributed_utf16_len(value: Id) -> usize {
    if value.is_null() {
        return 0;
    }
    // SAFETY: `-length` is `NSUInteger (id, SEL)` on `NSAttributedString`.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> usize = std::mem::transmute(objc::msg::entry());
        f(value, objc::sel::get("length"))
    })
}

unsafe extern "C" fn storage_replace_characters(receiver: Id, sel: Sel, range: NSRange, value: Id) {
    let before_len = unsafe { attributed_utf16_len(receiver) };
    let inserted_len = unsafe { string_utf16_len(value) };
    // SAFETY: forwards to `NSMutableAttributedString`'s implementation.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRange, Id) =
            std::mem::transmute(mutable_super_imp("replaceCharactersInRange:withString:"));
        f(receiver, sel, range, value);
    }
    record_edit(receiver, range, inserted_len, before_len);
}

unsafe extern "C" fn storage_replace_attributed(receiver: Id, sel: Sel, range: NSRange, value: Id) {
    let before_len = unsafe { attributed_utf16_len(receiver) };
    let inserted_len = unsafe { attributed_utf16_len(value) };
    // SAFETY: forwards to `NSMutableAttributedString`'s implementation.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRange, Id) = std::mem::transmute(mutable_super_imp(
            "replaceCharactersInRange:withAttributedString:",
        ));
        f(receiver, sel, range, value);
    }
    record_edit(receiver, range, inserted_len, before_len);
}

unsafe extern "C" fn storage_delete_characters(receiver: Id, sel: Sel, range: NSRange) {
    let before_len = unsafe { attributed_utf16_len(receiver) };
    // SAFETY: forwards to `NSMutableAttributedString`'s implementation.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRange) =
            std::mem::transmute(mutable_super_imp("deleteCharactersInRange:"));
        f(receiver, sel, range);
    }
    record_edit(receiver, range, 0, before_len);
}

unsafe extern "C" fn storage_insert_attributed(receiver: Id, sel: Sel, value: Id, index: usize) {
    let before_len = unsafe { attributed_utf16_len(receiver) };
    let inserted_len = unsafe { attributed_utf16_len(value) };
    // SAFETY: forwards to `NSMutableAttributedString`'s implementation.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id, usize) =
            std::mem::transmute(mutable_super_imp("insertAttributedString:atIndex:"));
        f(receiver, sel, value, index);
    }
    record_edit(
        receiver,
        NSRange {
            location: index,
            length: 0,
        },
        inserted_len,
        before_len,
    );
}

unsafe extern "C" fn storage_append_attributed(receiver: Id, sel: Sel, value: Id) {
    let index = unsafe { attributed_utf16_len(receiver) };
    let inserted_len = unsafe { attributed_utf16_len(value) };
    // SAFETY: forwards to `NSMutableAttributedString`'s implementation.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) =
            std::mem::transmute(mutable_super_imp("appendAttributedString:"));
        f(receiver, sel, value);
    }
    record_edit(
        receiver,
        NSRange {
            location: index,
            length: 0,
        },
        inserted_len,
        index,
    );
}

unsafe extern "C" fn storage_set_attributed(receiver: Id, sel: Sel, value: Id) {
    let old_len = unsafe { attributed_utf16_len(receiver) };
    let inserted_len = unsafe { attributed_utf16_len(value) };
    // SAFETY: forwards to `NSMutableAttributedString`'s implementation.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) =
            std::mem::transmute(mutable_super_imp("setAttributedString:"));
        f(receiver, sel, value);
    }
    record_edit(
        receiver,
        NSRange {
            location: 0,
            length: old_len,
        },
        inserted_len,
        old_len,
    );
}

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
        "replaceCharactersInRange:withString:" => storage_replace_characters, c"v40@0:8{_NSRange=QQ}16@32";
        "replaceCharactersInRange:withAttributedString:" => storage_replace_attributed, c"v40@0:8{_NSRange=QQ}16@32";
        "deleteCharactersInRange:" => storage_delete_characters, c"v32@0:8{_NSRange=QQ}16";
        "insertAttributedString:atIndex:" => storage_insert_attributed, c"v32@0:8@16Q24";
        "appendAttributedString:" => storage_append_attributed, c"v24@0:8@16";
        "setAttributedString:" => storage_set_attributed, c"v24@0:8@16";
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
