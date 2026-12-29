use std::collections::HashMap;
use std::sync::Mutex;

use foundation::geometry::{NSPoint, NSRange, NSRect, NSSize};
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;

/// `NSPlainTextDocumentType`, published as data in `crate::STRING_GLOBALS`.
pub const PLAIN_TEXT_DOCUMENT_TYPE: &str = "NSPlainText";

/// Attributed-string stroke keys, published as data in `crate::STRING_GLOBALS`.
pub const STROKE_COLOR_ATTRIBUTE_NAME: &str = "NSStrokeColor";
pub const STROKE_WIDTH_ATTRIBUTE_NAME: &str = "NSStrokeWidth";

/// What a text view has been configured with. One entry per object that was
/// ever configured; nothing removes an entry, because `-dealloc` on a guest's
/// own subclass is not this crate's call to see and a handful of text views is
/// what a program has.
#[derive(Clone, Copy)]
struct Flags {
    field_editor: bool,
    editable: bool,
    selectable: bool,
    text_storage: usize,
    /// `-drawsBackground`, stored inverted because a text view does by default.
    clear_background: bool,
}

impl Default for Flags {
    fn default() -> Self {
        Self {
            field_editor: false,
            editable: true,
            selectable: true,
            text_storage: 0,
            clear_background: false,
        }
    }
}

/// State owned by an `NSTextField`, separate from the `NSTextView` AppKit uses
/// as its field editor. The editor is retained for the process lifetime, like
/// the other small side tables in this crate.
#[derive(Clone)]
struct Field {
    text: String,
    editable: bool,
    selectable: bool,
    editor: usize,
}

impl Default for Field {
    fn default() -> Self {
        Self {
            text: String::new(),
            editable: true,
            selectable: true,
            editor: 0,
        }
    }
}

/// Zeroing weak slot for unretained AppKit delegates so a deallocated delegate
/// cannot leave a dangling raw pointer across reentrant callbacks.
struct WeakSlot(*mut Id);

// SAFETY: `objc::arc` weak table operations are synchronized internally.
unsafe impl Send for WeakSlot {}

impl WeakSlot {
    fn new(target: Id) -> Self {
        let slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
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

struct WeakDelegateEntry {
    receiver: WeakSlot,
    delegate: WeakSlot,
}

fn text_delegates() -> &'static Mutex<HashMap<usize, WeakDelegateEntry>> {
    static DELEGATES: std::sync::OnceLock<Mutex<HashMap<usize, WeakDelegateEntry>>> =
        std::sync::OnceLock::new();
    DELEGATES.get_or_init(Default::default)
}

fn field_delegates() -> &'static Mutex<HashMap<usize, WeakDelegateEntry>> {
    static DELEGATES: std::sync::OnceLock<Mutex<HashMap<usize, WeakDelegateEntry>>> =
        std::sync::OnceLock::new();
    DELEGATES.get_or_init(Default::default)
}

fn store_weak_delegate(table: &Mutex<HashMap<usize, WeakDelegateEntry>>, receiver: Id, target: Id) {
    if receiver.is_null() {
        return;
    }
    let dead = {
        let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
        let mut dead_keys = Vec::new();
        for (&key, entry) in map.iter() {
            if key != receiver as usize && entry.receiver.address().is_null() {
                dead_keys.push(key);
            }
        }
        let mut dead = Vec::with_capacity(dead_keys.len() + usize::from(target.is_null()));
        for key in dead_keys {
            if let Some(removed) = map.remove(&key) {
                dead.push(removed);
            }
        }
        if target.is_null() {
            if let Some(removed) = map.remove(&(receiver as usize)) {
                dead.push(removed);
            }
        } else if let Some(entry) = map.get_mut(&(receiver as usize)) {
            entry.receiver.store(receiver);
            entry.delegate.store(target);
        } else {
            map.insert(
                receiver as usize,
                WeakDelegateEntry {
                    receiver: WeakSlot::new(receiver),
                    delegate: WeakSlot::new(target),
                },
            );
        }
        dead
    };
    drop(dead);
}

fn load_weak_delegate(
    table: &Mutex<HashMap<usize, WeakDelegateEntry>>,
    receiver: Id,
) -> Option<Retained> {
    if receiver.is_null() {
        return None;
    }
    let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
    let entry = map.get(&(receiver as usize))?;
    if entry.receiver.address() != receiver {
        let stale = map.remove(&(receiver as usize));
        drop(map);
        drop(stale);
        return None;
    }
    entry.delegate.load_retained()
}

fn set_text_delegate(receiver: Id, target: Id) {
    store_weak_delegate(text_delegates(), receiver, target);
}

fn load_text_delegate(receiver: Id) -> Option<Retained> {
    load_weak_delegate(text_delegates(), receiver)
}

fn set_field_delegate(receiver: Id, target: Id) {
    store_weak_delegate(field_delegates(), receiver, target);
}

fn load_field_delegate(receiver: Id) -> Option<Retained> {
    load_weak_delegate(field_delegates(), receiver)
}

struct OwnerEntry<T> {
    owner: WeakSlot,
    value: T,
}

fn read_owned<T: Default + Clone>(
    table: &Mutex<HashMap<usize, OwnerEntry<T>>>,
    receiver: Id,
    cleanup: impl FnOnce(T),
) -> T {
    if receiver.is_null() {
        return T::default();
    }
    let stale = {
        let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
        match map.get(&(receiver as usize)) {
            Some(entry) if entry.owner.address() == receiver => return entry.value.clone(),
            Some(_) => map.remove(&(receiver as usize)),
            None => None,
        }
    };
    if let Some(stale) = stale {
        cleanup(stale.value);
        drop(stale.owner);
    }
    T::default()
}

fn with_owned<T: Default, R>(
    table: &Mutex<HashMap<usize, OwnerEntry<T>>>,
    receiver: Id,
    f: impl FnOnce(&mut T) -> R,
    mut cleanup: impl FnMut(T),
) -> R {
    if receiver.is_null() {
        let mut scratch = T::default();
        return f(&mut scratch);
    }
    let (result, dead_entries) = {
        let mut map = table.lock().unwrap_or_else(|e| e.into_inner());
        let mut dead_keys = Vec::new();
        for (&key, entry) in map.iter() {
            if (key == receiver as usize && entry.owner.address() != receiver)
                || (key != receiver as usize && entry.owner.address().is_null())
            {
                dead_keys.push(key);
            }
        }
        let mut dead_entries = Vec::with_capacity(dead_keys.len());
        for key in dead_keys {
            if let Some(removed) = map.remove(&key) {
                dead_entries.push(removed);
            }
        }
        let entry = map.entry(receiver as usize).or_insert_with(|| OwnerEntry {
            owner: WeakSlot::new(receiver),
            value: T::default(),
        });
        (f(&mut entry.value), dead_entries)
    };
    for stale in dead_entries {
        cleanup(stale.value);
        drop(stale.owner);
    }
    result
}

/// Drop side-table entries for a view that is deallocating, releasing any
/// retained field editor or text storage outside every table lock.
pub(crate) fn forget(receiver: Id) {
    if receiver.is_null() {
        return;
    }
    let key = receiver as usize;
    let td = text_delegates()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    let fd = field_delegates()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    let field_entry = fields()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    let flag_entry = flags()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    let content_entry = contents()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    let interp_entry = interpreting()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&key);
    drop(td);
    drop(fd);
    if let Some(stale) = field_entry {
        release_stale_field(stale.value);
        drop(stale.owner);
    }
    if let Some(stale) = flag_entry {
        release_stale_flags(stale.value);
        drop(stale.owner);
    }
    drop(content_entry);
    drop(interp_entry);
}

fn release_stale_field(stale: Field) {
    if stale.editor != 0 {
        objc::arc::release(stale.editor as Id);
    }
}

fn release_stale_flags(stale: Flags) {
    if stale.text_storage != 0 {
        let storage = stale.text_storage as Id;
        crate::text_storage::untrack(storage);
        objc::arc::release(storage);
    }
}

fn fields() -> &'static Mutex<HashMap<usize, OwnerEntry<Field>>> {
    static FIELDS: std::sync::OnceLock<Mutex<HashMap<usize, OwnerEntry<Field>>>> =
        std::sync::OnceLock::new();
    FIELDS.get_or_init(Default::default)
}

fn with_field<R>(receiver: Id, f: impl FnOnce(&mut Field) -> R) -> R {
    with_owned(fields(), receiver, f, release_stale_field)
}

fn field(receiver: Id) -> Field {
    read_owned(fields(), receiver, release_stale_field)
}

fn is_text_field(receiver: Id) -> bool {
    if receiver.is_null() {
        return false;
    }
    let Some(base) = objc::class::lookup(c"NSTextField") else {
        return false;
    };
    // SAFETY: a non-null object this runtime allocated.
    unsafe { objc::object::class_of(receiver) }
        .is_some_and(|class| class.chain().any(|class| std::ptr::eq(class, base)))
}

fn flags() -> &'static Mutex<HashMap<usize, OwnerEntry<Flags>>> {
    static FLAGS: std::sync::OnceLock<Mutex<HashMap<usize, OwnerEntry<Flags>>>> =
        std::sync::OnceLock::new();
    FLAGS.get_or_init(Default::default)
}

fn get(receiver: Id) -> Flags {
    read_owned(flags(), receiver, release_stale_flags)
}

fn set(receiver: Id, with: impl FnOnce(&mut Flags)) {
    with_owned(flags(), receiver, with, release_stale_flags);
}

unsafe extern "C" fn set_field_editor(receiver: Id, _sel: Sel, on: u8) {
    set(receiver, |f| f.field_editor = on != 0);
}

unsafe extern "C" fn is_field_editor(receiver: Id, _sel: Sel) -> u8 {
    get(receiver).field_editor as u8
}

unsafe extern "C" fn set_editable(receiver: Id, _sel: Sel, on: u8) {
    // AppKit's `-setEditable:YES` implies selectable, which is the one
    // dependency between these flags a caller relies on.
    set(receiver, |f| {
        f.editable = on != 0;
        f.selectable |= on != 0;
    });
}

unsafe extern "C" fn is_editable(receiver: Id, _sel: Sel) -> u8 {
    get(receiver).editable as u8
}

unsafe extern "C" fn set_selectable(receiver: Id, _sel: Sel, on: u8) {
    set(receiver, |f| {
        f.selectable = on != 0;
        f.editable &= on != 0;
    });
}

unsafe extern "C" fn is_selectable(receiver: Id, _sel: Sel) -> u8 {
    get(receiver).selectable as u8
}

unsafe extern "C" fn set_delegate(receiver: Id, _sel: Sel, delegate: Id) {
    set_text_delegate(receiver, delegate);
}

unsafe extern "C" fn delegate(receiver: Id, _sel: Sel) -> Id {
    load_text_delegate(receiver).map_or(std::ptr::null_mut(), Retained::into_autoreleased)
}

unsafe extern "C" fn set_draws_background(receiver: Id, _sel: Sel, on: u8) {
    set(receiver, |f| f.clear_background = on == 0);
    crate::backing::needs_display(receiver);
}

unsafe extern "C" fn draws_background(receiver: Id, _sel: Sel) -> u8 {
    u8::from(!get(receiver).clear_background)
}

/// The system colour `name` in the current appearance, to draw with.
fn system_color(name: &str) -> chrome::Color {
    let (r, g, b, a) = crate::color::named_components(name).unwrap_or((0.0, 0.0, 0.0, 1.0));
    chrome::Color {
        r: r as f32,
        g: g as f32,
        b: b as f32,
        a: a as f32,
    }
}

/// What was set for `sel`, or the system colour a text view has until then.
fn look_or(receiver: Id, sel: Sel, system: &str) -> Id {
    // SAFETY: a `strong` property's getter.
    let set = unsafe { crate::props::get_object(receiver, sel) };
    match set.is_null() {
        true => crate::color::named_color(system).unwrap_or(set),
        false => set,
    }
}

unsafe extern "C" fn text_color(receiver: Id, sel: Sel) -> Id {
    look_or(receiver, sel, "textColor")
}

unsafe extern "C" fn background_color(receiver: Id, sel: Sel) -> Id {
    look_or(receiver, sel, "textBackgroundColor")
}

/// A font or colour the text view draws with.
unsafe extern "C" fn set_look(receiver: Id, sel: Sel, value: Id) {
    // SAFETY: a `strong` property's setter.
    unsafe { crate::props::set_retained(receiver, sel, value) };
    crate::backing::needs_display(receiver);
}

unsafe extern "C" fn set_alignment(receiver: Id, sel: Sel, alignment: usize) {
    // SAFETY: an integer property's setter.
    unsafe { crate::props::set_integer(receiver, sel, alignment) };
    crate::backing::needs_display(receiver);
}

/// The appearance flags, which are only ever set. Nothing draws, so there is
/// nothing for a caller to read back that this crate could be wrong about.
unsafe extern "C" fn ignored_flag(_receiver: Id, _sel: Sel, _on: u8) {}

/// What a text view holds, which is the half of it that is not configuration.
#[derive(Clone, Default)]
struct Contents {
    text: String,
    /// The insertion point or selection, in UTF-16 code units, as `NSRange`
    /// and `NSString` define it.
    selected: NSRange,
    /// Incremented only on explicit selection mutations (never on storage sync)
    /// so `willChangeSelection` callbacks that merely inspect `[view string]`
    /// do not invalidate the delegate's returned selection.
    selection_epoch: u64,
    /// Active nesting depth of `willChangeSelection` callbacks and storage
    /// edits applied while active, used to rebase stale delegate proposals
    /// when external storage edits occur inside the callback.
    selection_callback_depth: usize,
    storage_history: Vec<(Option<NSRange>, crate::text_storage::StorageEdit)>,
    /// Selection value and `storage_history.len()` last observed via
    /// `-selectedRange` during the current `willChangeSelection` frame, so
    /// returning that already-synced range is not rebased a second time.
    last_read_selected: Option<(NSRange, usize)>,
    /// The composition an input method has in progress, if any. Marked text is
    /// *provisional*: it is in `text` and replaced wholesale by the next
    /// `-setMarkedText:...`, which is what makes a dead key or a CJK candidate
    /// list behave.
    marked: Option<NSRange>,
}

struct SelectionCallbackGuard {
    receiver: Id,
    prev_last_read: Option<(NSRange, usize)>,
}

impl SelectionCallbackGuard {
    fn enter(receiver: Id) -> Self {
        let prev_last_read = with_contents(receiver, |state| state.last_read_selected.take());
        Self {
            receiver,
            prev_last_read,
        }
    }
}

impl Drop for SelectionCallbackGuard {
    fn drop(&mut self) {
        with_contents(self.receiver, |state| {
            state.selection_callback_depth = state.selection_callback_depth.saturating_sub(1);
            state.last_read_selected = self.prev_last_read;
            if state.selection_callback_depth == 0 {
                state.storage_history.clear();
                state.last_read_selected = None;
            }
        });
    }
}

fn contents() -> &'static Mutex<HashMap<usize, OwnerEntry<Contents>>> {
    static CONTENTS: std::sync::OnceLock<Mutex<HashMap<usize, OwnerEntry<Contents>>>> =
        std::sync::OnceLock::new();
    CONTENTS.get_or_init(Default::default)
}

fn with_contents<R>(receiver: Id, f: impl FnOnce(&mut Contents) -> R) -> R {
    with_owned(contents(), receiver, f, |_| {})
}

/// Responders whose most recent key-down entered the inherited text system.
///
/// SDL reports resolved text separately from the physical key. A guest may
/// remain first responder while choosing not to call `[super keyDown:]`; that
/// choice must suppress the later text event or game keys leak into its hidden
/// editor.
fn interpreting() -> &'static Mutex<HashMap<usize, OwnerEntry<bool>>> {
    static INTERPRETING: std::sync::OnceLock<Mutex<HashMap<usize, OwnerEntry<bool>>>> =
        std::sync::OnceLock::new();
    INTERPRETING.get_or_init(Default::default)
}

pub(crate) fn begin_key_interpretation(receiver: Id) {
    if !receiver.is_null() {
        with_owned(interpreting(), receiver, |slot| *slot = false, |_| {});
    }
}

pub(crate) fn accept_key_interpretation(receiver: Id) {
    if !receiver.is_null() {
        with_owned(interpreting(), receiver, |slot| *slot = true, |_| {});
    }
}

pub(crate) fn accepts_host_text(receiver: Id) -> bool {
    read_owned(interpreting(), receiver, |_| {})
}

fn apply_edit_to_marked(
    marked: NSRange,
    edit: crate::text_storage::StorageEdit,
) -> Option<NSRange> {
    if marked.length == 0 {
        return None;
    }
    let edit_start = edit.range.location;
    let edit_end = edit_start.saturating_add(edit.range.length);
    let marked_end = marked.location.saturating_add(marked.length);
    if edit_end <= marked.location {
        let location = if edit.inserted_len >= edit.range.length {
            marked
                .location
                .saturating_add(edit.inserted_len - edit.range.length)
        } else {
            marked
                .location
                .saturating_sub(edit.range.length - edit.inserted_len)
        };
        Some(NSRange {
            location,
            length: marked.length,
        })
    } else if edit_start >= marked_end {
        Some(marked)
    } else {
        None
    }
}

fn shift_offset(offset: usize, removed: usize, inserted: usize) -> usize {
    if inserted >= removed {
        offset.saturating_add(inserted - removed)
    } else {
        offset.saturating_sub(removed - inserted)
    }
}

fn apply_edit_to_selected(
    selected: NSRange,
    marked: Option<NSRange>,
    edit: crate::text_storage::StorageEdit,
) -> NSRange {
    let edit_start = edit.range.location;
    let edit_end = edit_start.saturating_add(edit.range.length);
    let sel_start = selected.location;
    let sel_end = sel_start.saturating_add(selected.length);
    // An insertion right at the trailing edge of an unchanged marked
    // composition must leave an end-positioned caret attached to the
    // composition rather than advancing past the inserted non-marked text.
    if selected.length == 0
        && edit.range.length == 0
        && marked.is_some_and(|m| {
            m.length > 0
                && sel_start == m.location.saturating_add(m.length)
                && edit_start == sel_start
        })
    {
        return selected;
    }
    if edit_end <= sel_start {
        NSRange {
            location: shift_offset(sel_start, edit.range.length, edit.inserted_len),
            length: selected.length,
        }
    } else if edit_start >= sel_end {
        selected
    } else if edit_start >= sel_start && edit_end <= sel_end {
        let new_end = shift_offset(sel_end, edit.range.length, edit.inserted_len);
        NSRange {
            location: sel_start,
            length: new_end.saturating_sub(sel_start),
        }
    } else if edit_start <= sel_start && edit_end >= sel_end {
        NSRange {
            location: edit_start.saturating_add(edit.inserted_len),
            length: 0,
        }
    } else if edit_start <= sel_start {
        let new_start = edit_start.saturating_add(edit.inserted_len);
        let new_end = shift_offset(sel_end, edit.range.length, edit.inserted_len);
        NSRange {
            location: new_start,
            length: new_end.saturating_sub(new_start),
        }
    } else {
        NSRange {
            location: sel_start,
            length: edit_start.saturating_sub(sel_start),
        }
    }
}

/// Infer a single replacement edit when `NSTextStorage` was mutated via its
/// `mutableString` proxy without going through `NSTextStorage` methods.
fn inferred_storage_edit(old_text: &str, new_text: &str) -> crate::text_storage::StorageEdit {
    let old_units: Vec<u16> = old_text.encode_utf16().collect();
    let new_units: Vec<u16> = new_text.encode_utf16().collect();
    let common_prefix = old_units
        .iter()
        .zip(new_units.iter())
        .take_while(|(a, b)| a == b)
        .count();
    let old_rem = old_units.len() - common_prefix;
    let new_rem = new_units.len() - common_prefix;
    let common_suffix = old_units[common_prefix..]
        .iter()
        .rev()
        .zip(new_units[common_prefix..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count()
        .min(old_rem)
        .min(new_rem);
    crate::text_storage::StorageEdit {
        range: NSRange {
            location: common_prefix,
            length: old_units.len() - common_prefix - common_suffix,
        },
        inserted_len: new_units.len() - common_prefix - common_suffix,
        before_len: old_units.len(),
    }
}

/// Flush accumulated storage edits into the owning text view's state so
/// arbitrary edit sequences never lose exact range information.
pub(crate) fn flush_storage_edits(receiver: Id) {
    let _ = sync_from_storage(receiver);
}

/// Mark the owning text view—and for a field editor, its visible
/// `NSTextField`—dirty so standalone storage mutations repaint visibly.
pub(crate) fn storage_needs_display(receiver: Id) {
    crate::backing::needs_display(receiver);
    if let Some(owner) = owner_of_editor(receiver)
        && let Some(held_owner) = Retained::new(owner)
    {
        crate::label::changed(held_owner.id());
    }
}

fn sync_from_storage(receiver: Id) -> bool {
    let storage = get(receiver).text_storage as Id;
    let Some(held_storage) = Retained::new(storage) else {
        return false;
    };
    let edits = crate::text_storage::take_edits(held_storage.id());
    // SAFETY: `held_storage` is a live `NSTextStorage` (`NSAttributedString`).
    let Some((storage_text, _)) =
        (unsafe { foundation::attributed_string::parts(held_storage.id()) })
    else {
        return false;
    };
    let changed = with_contents(receiver, |state| {
        let text_changed = state.text != storage_text;
        if !text_changed && edits.is_empty() {
            return false;
        }
        let old_text = std::mem::replace(&mut state.text, storage_text);
        let old_len = utf16_len(&old_text);
        let new_len = utf16_len(&state.text);
        let mut expected_len = old_len;
        let mut edits_consistent = !edits.is_empty();
        for edit in &edits {
            if edit.before_len != expected_len
                || edit.range.location.saturating_add(edit.range.length) > expected_len
            {
                edits_consistent = false;
                break;
            }
            expected_len = expected_len - edit.range.length + edit.inserted_len;
        }
        if expected_len != new_len {
            edits_consistent = false;
        }
        if edits_consistent {
            for edit in edits {
                let marked_before = state.marked;
                state.selected = apply_edit_to_selected(state.selected, marked_before, edit);
                state.marked = marked_before.and_then(|marked| apply_edit_to_marked(marked, edit));
                if state.selection_callback_depth > 0 {
                    state.storage_history.push((marked_before, edit));
                }
            }
        } else if text_changed {
            let edit = inferred_storage_edit(&old_text, &state.text);
            let marked_before = state.marked;
            state.selected = apply_edit_to_selected(state.selected, marked_before, edit);
            state.marked = marked_before.and_then(|marked| apply_edit_to_marked(marked, edit));
            if state.selection_callback_depth > 0 {
                state.storage_history.push((marked_before, edit));
            }
        }
        state.selected = clamp_range(&state.text, state.selected);
        state.marked = state.marked.and_then(|marked| {
            let clamped = clamp_range(&state.text, marked);
            (clamped.length > 0).then_some(clamped)
        });
        text_changed
    });
    if changed {
        sync_field(receiver);
    }
    changed
}

fn sync_field_editor_storage(receiver: Id) {
    let editor = field(receiver).editor as Id;
    if let Some(held_editor) = Retained::new(editor) {
        sync_from_storage(held_editor.id());
    }
}

fn sync_to_storage_range(
    receiver: Id,
    pre_edit_text: Option<&str>,
    edit_range: Option<(NSRange, &str)>,
    text: &str,
) {
    let storage = get(receiver).text_storage as Id;
    let Some(held_storage) = Retained::new(storage) else {
        return;
    };
    // SAFETY: `held_storage` is a live `NSTextStorage` (`NSMutableAttributedString`).
    let current =
        unsafe { foundation::attributed_string::parts(held_storage.id()) }.map(|(s, _)| s);
    if current.as_deref() == Some(text) {
        return;
    }
    let (range, replacement) = match (pre_edit_text, edit_range) {
        (Some(before), Some((range, replacement))) if current.as_deref() == Some(before) => {
            (range, replacement)
        }
        _ => (
            NSRange {
                location: 0,
                length: current.as_deref().map_or(0, utf16_len),
            },
            text,
        ),
    };
    let value = foundation::string::from_str(replacement);
    let _suppress = crate::text_storage::suppress_recording(held_storage.id());
    // SAFETY: `-replaceCharactersInRange:withString:` is
    // `void (id, SEL, NSRange, NSString *)`.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, NSRange, Id) = std::mem::transmute(objc::msg::entry());
        f(
            held_storage.id(),
            objc::sel::get("replaceCharactersInRange:withString:"),
            range,
            value,
        );
    });
    objc::arc::release(value);
}

fn sync_to_storage(receiver: Id, text: &str) {
    sync_to_storage_range(receiver, None, None, text);
}

fn read(receiver: Id) -> Contents {
    sync_from_storage(receiver);
    read_owned(contents(), receiver, |_| {})
}

pub(crate) fn owner_of_editor(editor: Id) -> Option<Id> {
    fields()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .find(|(owner, entry)| {
            entry.value.editor == editor as usize && entry.owner.address() == (**owner as Id)
        })
        .map(|(owner, _)| *owner as Id)
}

fn sync_field(editor: Id) {
    let Some(owner) = owner_of_editor(editor) else {
        return;
    };
    let Some(_held_owner) = Retained::new(owner) else {
        return;
    };
    let text = read_owned(contents(), editor, |_| {}).text;
    let changed = with_field(owner, |state| {
        if state.text != text {
            state.text = text;
            true
        } else {
            false
        }
    });
    if changed {
        crate::label::changed(owner);
    }
}

/// Resolve an `NSTextField` to the `NSTextView` that edits it.
///
/// AppKit puts the field editor, rather than the control, in the responder
/// slot. Keeping that distinction means custom text clients and ordinary text
/// views continue to receive their own input directly.
pub(crate) fn editing_responder(window: Id, responder: Id) -> Id {
    if !is_text_field(responder) || !field(responder).editable {
        return responder;
    }
    let existing = field(responder).editor as Id;
    let editor = if existing.is_null() {
        let Some(class) = objc::class::lookup(c"NSTextView") else {
            return responder;
        };
        let editor = objc::object::create_instance(class, 0);
        // SAFETY: `-frame` returns NSRect on a view this crate made.
        let frame = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> foundation::geometry::NSRect =
                std::mem::transmute(objc::msg::entry_stret());
            f(responder, objc::sel::get("frame"))
        };
        // SAFETY: a fresh text view and the documented frame initializer.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, foundation::geometry::NSRect) -> Id =
                std::mem::transmute(objc::msg::entry());
            f(editor, objc::sel::get("initWithFrame:"), frame);
            crate::view::set_window(editor, window);
        }
        set(editor, |flags| {
            flags.field_editor = true;
            flags.editable = true;
            flags.selectable = true;
        });
        set_text_delegate(editor, responder);
        with_field(responder, |state| state.editor = editor as usize);
        editor
    } else {
        // A field can move between windows without changing identity; always
        // ensure its cached editor's weak delegate points to this live field.
        set_text_delegate(existing, responder);
        // SAFETY: the cached object is the text view made above.
        unsafe { crate::view::set_window(existing, window) };
        existing
    };
    sync_field_editor_storage(responder);
    let text = field(responder).text;
    with_contents(editor, |state| {
        state.text = text.clone();
        state.selected = NSRange {
            location: utf16_len(&state.text),
            length: 0,
        };
        state.selection_epoch = state.selection_epoch.wrapping_add(1);
        state.marked = None;
    });
    sync_to_storage(editor, &text);
    editor
}

/// The visible view whose rectangle SDL should use for an input client.
pub(crate) fn input_area(receiver: Id) -> Id {
    owner_of_editor(receiver).unwrap_or(receiver)
}

pub(crate) const DID_CHANGE: &str = "NSTextDidChangeNotification";
pub(crate) const DID_CHANGE_SELECTION: &str = "NSTextViewDidChangeSelectionNotification";
pub(crate) const CONTROL_DID_CHANGE: &str = "NSControlTextDidChangeNotification";

/// Holds one live reference across guest callbacks and notifications.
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

    fn id(&self) -> Id {
        self.0
    }

    fn into_autoreleased(self) -> Id {
        let ptr = self.0;
        std::mem::forget(self);
        objc::arc::autorelease(ptr)
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        objc::arc::release(self.0);
    }
}

fn delegate_method(
    receiver: Id,
    name: &str,
) -> Option<(Retained, Sel, &'static objc::class::Method)> {
    let delegate = load_text_delegate(receiver)?;
    let sel = objc::sel::get(name);
    // SAFETY: `delegate` keeps the object alive for the lookup.
    let method = unsafe { objc::object::class_of(delegate.id()) }?.method(sel)?;
    Some((delegate, sel, method))
}

fn will_change_selection(receiver: Id, old: NSRange, proposed: NSRange) -> NSRange {
    let Some(_receiver) = Retained::new(receiver) else {
        return proposed;
    };
    let Some((delegate, sel, method)) = delegate_method(
        receiver,
        "textView:willChangeSelectionFromCharacterRange:toCharacterRange:",
    ) else {
        return proposed;
    };
    // SAFETY: the delegate method returns NSRange and takes the view and two ranges.
    darwin::call_as_darwin!(unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id, NSRange, NSRange) -> NSRange =
            std::mem::transmute(method.implementation());
        f(delegate.id(), sel, receiver, old, proposed)
    })
}

fn did_change_selection(receiver: Id) {
    let Some(_receiver) = Retained::new(receiver) else {
        return;
    };
    // Hold the current delegate before the post: an observer may release it.
    let _delegate = load_text_delegate(receiver);
    foundation::notification::post(DID_CHANGE_SELECTION, receiver, std::ptr::null_mut());
    let Some((delegate, sel, method)) = delegate_method(receiver, "textViewDidChangeSelection:")
    else {
        return;
    };
    foundation::notification::sending(
        DID_CHANGE_SELECTION,
        receiver,
        std::ptr::null_mut(),
        |notification| {
            // SAFETY: `-textViewDidChangeSelection:` is `void (id, SEL, NSNotification *)`.
            darwin::call_as_darwin!(unsafe {
                let f: unsafe extern "C" fn(Id, Sel, Id) =
                    std::mem::transmute(method.implementation());
                f(delegate.id(), sel, notification);
            });
        },
    );
}

fn notify_text_changed(receiver: Id) {
    let Some(_receiver) = Retained::new(receiver) else {
        return;
    };
    // Hold the current delegate before the post: an observer may release it.
    let _delegate = load_text_delegate(receiver);
    foundation::notification::post(DID_CHANGE, receiver, std::ptr::null_mut());
    let Some((delegate, sel, method)) = delegate_method(receiver, "textDidChange:") else {
        return;
    };
    foundation::notification::sending(DID_CHANGE, receiver, std::ptr::null_mut(), |notification| {
        // SAFETY: `-textDidChange:` is `void (id, SEL, NSNotification *)`.
        darwin::call_as_darwin!(unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(method.implementation());
            f(delegate.id(), sel, notification);
        });
    });
}

/// Edit a view's contents and tell its delegate, as AppKit does.
///
/// The notification is not decoration: a program that keeps its own copy of the
/// field learns about a keystroke this way and no other, and one that polls
/// `-string` is unaffected by it either way.
fn edit(receiver: Id, with: impl FnOnce(&mut Contents) -> (NSRange, String)) {
    // Keep the receiver and its current delegate alive across every callback.
    let Some(_receiver) = Retained::new(receiver) else {
        return;
    };
    let _delegate = load_text_delegate(receiver);
    sync_from_storage(receiver);
    let (old, proposed, epoch_before, pre_edit_text, edit_range, replacement, updated_text) =
        with_contents(receiver, |state| {
            let old = state.selected;
            let pre_edit_text = state.text.clone();
            let (edit_range, replacement) = with(state);
            if state.selected != old {
                state.selection_epoch = state.selection_epoch.wrapping_add(1);
            }
            (
                old,
                state.selected,
                state.selection_epoch,
                pre_edit_text,
                edit_range,
                replacement,
                state.text.clone(),
            )
        });
    sync_to_storage_range(
        receiver,
        Some(&pre_edit_text),
        Some((edit_range, &replacement)),
        &updated_text,
    );
    // Synchronize the owning `NSTextField` before delivering selection
    // callbacks so observers never read stale field text.
    sync_field(receiver);
    if old != proposed {
        let history_start = with_contents(receiver, |state| {
            state.selection_callback_depth += 1;
            state.storage_history.len()
        });
        let _cb_guard = SelectionCallbackGuard::enter(receiver);
        let accepted = will_change_selection(receiver, old, proposed);
        sync_from_storage(receiver);
        let changed = with_contents(receiver, |state| {
            if state.selection_epoch != epoch_before {
                // Preserve an explicit selection change made inside the callback.
                false
            } else {
                let mut target = accepted;
                let replay_from = match state.last_read_selected {
                    Some((read_sel, read_len))
                        if read_sel == accepted && read_len > history_start =>
                    {
                        Some(read_len)
                    }
                    _ if state.storage_history.len() > history_start
                        && (accepted == proposed || accepted == old) =>
                    {
                        Some(history_start)
                    }
                    _ => None,
                };
                if let Some(start) = replay_from {
                    for &(marked_before, storage_edit) in &state.storage_history[start..] {
                        target = apply_edit_to_selected(target, marked_before, storage_edit);
                    }
                }
                let clamped = clamp_range(&state.text, target);
                if state.selected != clamped {
                    state.selected = clamped;
                    state.selection_epoch = state.selection_epoch.wrapping_add(1);
                }
                clamped != old
            }
        });
        drop(_cb_guard);
        if changed {
            sync_field(receiver);
            did_change_selection(receiver);
        }
    }
    sync_field(receiver);
    notify_text_changed(receiver);
    crate::backing::needs_display(receiver);
}

/// The room `NSTextContainer` leaves either side of a line, its default
/// `lineFragmentPadding`.
const LINE_PADDING: f32 = 5.0;

/// AppKit's default text view font size, the user font's.
const TEXT_SIZE: f64 = 12.0;

/// `-drawRect:` of a text view a program shows - not the field editor, whose
/// text its field draws: a white page, and the text wrapped to its width, or
/// the placeholder in its own attributes while there is no text.
///
/// FIXME (ACCURACY): one font and colour for all of the text, and no
/// scrolling: a text longer than its clip view shows its last lines, which is
/// where `-moveToEndOfDocument:` and typing leave a text view scrolled to.
unsafe extern "C" fn draw_rect(receiver: Id, _sel: Sel, _dirty: NSRect) {
    if get(receiver).field_editor {
        return;
    }
    let bounds = crate::view::bounds_of(receiver);
    let density = crate::backing::focus_density();
    let width = (bounds.size.width * density).ceil() as usize;
    let height = (bounds.size.height * density).ceil() as usize;
    if width == 0 || height == 0 {
        return;
    }
    let mut pixels = vec![0u8; width * height * 4];
    let mut canvas = chrome::Canvas::new(&mut pixels, width, height, width * 4, density as f32);
    let (w, h) = (bounds.size.width as f32, bounds.size.height as f32);
    if !get(receiver).clear_background {
        let page = crate::props::object(receiver, "backgroundColor") as usize;
        canvas.fill_rect(
            chrome::Rect::new(0.0, 0.0, w, h),
            crate::label::color_of(page, system_color("textBackgroundColor")),
        );
    }
    let text = read(receiver).text;
    if !text.is_empty() {
        let font = crate::props::object(receiver, "font");
        if let Some((face, size)) = crate::label::chrome_font(font) {
            let ink = crate::props::object(receiver, "textColor") as usize;
            let style = TextStyle {
                font: face,
                size: if font.is_null() { TEXT_SIZE } else { size } as f32,
                color: crate::label::color_of(ink, system_color("textColor")),
                alignment: crate::props::integer(receiver, "alignment") as isize,
            };
            // Visible is the clip view's height when the view is in one.
            // SAFETY: a view of this crate's.
            let visible = match unsafe { crate::view::superview_of(receiver) } {
                clip if !clip.is_null() => crate::view::bounds_of(clip).size.height as f32,
                _ => h,
            };
            draw_page_lines(&mut canvas, &style, &text, w, h, visible.min(h));
        }
    } else {
        let placeholder = crate::props::object(receiver, "placeholderAttributedString");
        // SAFETY: an attributed string the guest set, or nil.
        if let Some((text, attributes)) =
            unsafe { foundation::attributed_string::parts(placeholder) }
            && let Some(style) = TextStyle::of(attributes)
        {
            draw_page_lines(&mut canvas, &style, &text, w, h, h);
        }
    }
    crate::backing::draw_image(
        &pixels,
        width,
        height,
        bounds.size,
        bounds,
        NSRect {
            origin: NSPoint::default(),
            size: bounds.size,
        },
        // Source-over.
        2,
        1.0,
        true,
    );
}

/// `text` wrapped to a text view's page of `w` by `h`, scrolled so its last
/// line is at the bottom of the `visible` height when it runs past it.
fn draw_page_lines(
    canvas: &mut chrome::Canvas,
    style: &TextStyle,
    text: &str,
    w: f32,
    h: f32,
    visible: f32,
) {
    let (ascent, descent) = style.font.metrics(style.size);
    let leading = style.line_height();
    let lines: Vec<String> = text
        .split('\n')
        .flat_map(|paragraph| match paragraph.is_empty() {
            true => vec![String::new()],
            false => style
                .font
                .wrap(paragraph, style.size, (w - 2.0 * LINE_PADDING).max(1.0)),
        })
        .collect();
    let offset = (lines.len() as f32 * leading - visible).max(0.0);
    for (i, line) in lines.iter().enumerate() {
        let baseline = ascent.round() + i as f32 * leading - offset;
        if baseline + descent < 0.0 || baseline - ascent > h {
            continue;
        }
        let spare = w - LINE_PADDING - style.font.measure(line, style.size);
        // `NSTextAlignment` on macOS: right is 1 and centre 2.
        let x = match style.alignment {
            1 => spare,
            2 => (spare + LINE_PADDING) / 2.0,
            _ => LINE_PADDING,
        };
        canvas.draw_text(
            line,
            &style.font,
            style.size,
            chrome::Point::new(x, baseline),
            style.color,
        );
    }
}

/// `-[NSTextView setPlaceholderAttributedString:]`: what the view shows while
/// it has no text.
unsafe extern "C" fn set_placeholder_attributed_string(receiver: Id, sel: Sel, value: Id) {
    // SAFETY: the `copy` property's setter.
    unsafe { crate::props::set_copied(receiver, sel, value) };
    crate::backing::needs_display(receiver);
}

fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
}

/// `NSString` ranges count UTF-16 code units and Rust strings count bytes.
/// Clamp an offset inside a surrogate pair to the scalar's leading boundary.
fn byte_index(text: &str, offset: usize) -> usize {
    let mut units = 0;
    for (byte, character) in text.char_indices() {
        let next = units + character.len_utf16();
        if offset < next {
            return byte;
        }
        units = next;
    }
    text.len()
}

/// Join an `NSRange` to Rust's byte ranges without slicing a scalar or running
/// beyond the string.
fn byte_range(text: &str, range: NSRange) -> std::ops::Range<usize> {
    let start = byte_index(text, range.location);
    let end = byte_index(text, range.location.saturating_add(range.length));
    start..end.max(start)
}

fn clamp_range(text: &str, range: NSRange) -> NSRange {
    let bytes = byte_range(text, range);
    NSRange {
        location: utf16_len(&text[..bytes.start]),
        length: utf16_len(&text[bytes]),
    }
}

/// Replace `range` with `insertion`, leaving the insertion point after it,
/// and return the clamped UTF-16 range and replacement string for storage sync.
fn replace(state: &mut Contents, range: NSRange, insertion: &str) -> (NSRange, String) {
    let bytes = byte_range(&state.text, range);
    let location = utf16_len(&state.text[..bytes.start]);
    let length = utf16_len(&state.text[bytes.clone()]);
    state.text.replace_range(bytes, insertion);
    state.selected = NSRange {
        location: location + utf16_len(insertion),
        length: 0,
    };
    (NSRange { location, length }, insertion.to_owned())
}

/// `NSNotFound`, which is what a range with nothing in it reports.
/// `-textContainer`: the container a text view lays its text out in, made
/// the first time it is asked for, as `-initWithFrame:` makes one in AppKit.
///
/// FIXME (ACCURACY): kept and read back only; layout wraps to the view's
/// width whatever the container says.
unsafe extern "C" fn text_container(receiver: Id, _sel: Sel) -> Id {
    let existing = crate::props::object(receiver, "textContainer");
    if !existing.is_null() {
        return existing;
    }
    let class = objc::class::lookup(c"NSTextContainer").expect("declared at bootstrap");
    let container = objc::object::create_instance(class, 0);
    crate::props::set_integer_of(container, "widthTracksTextView", 1);
    crate::props::set_integer_of(
        container,
        "lineFragmentPadding",
        f64::from(LINE_PADDING).to_bits() as usize,
    );
    // SAFETY: the setters `props` installs, with an object for each.
    unsafe {
        crate::props::set_assigned(container, objc::sel::get("setTextView:"), receiver);
        crate::props::set_retained(receiver, objc::sel::get("setTextContainer:"), container);
    }
    objc::arc::release(container);
    container
}

/// `-[NSTextContainer size]`, zero until set, as `-init` leaves it.
///
/// FIXME (ACCURACY): kept and read back only, like the rest of the container.
unsafe extern "C" fn container_size(receiver: Id, _sel: Sel) -> NSSize {
    NSSize {
        width: f64::from_bits(crate::props::integer(receiver, "width") as u64),
        height: f64::from_bits(crate::props::integer(receiver, "height") as u64),
    }
}

unsafe extern "C" fn container_set_size(receiver: Id, _sel: Sel, size: NSSize) {
    crate::props::set_integer_of(receiver, "width", size.width.to_bits() as usize);
    crate::props::set_integer_of(receiver, "height", size.height.to_bits() as usize);
}

const NOT_FOUND: usize = isize::MAX as usize;

unsafe extern "C" fn string(receiver: Id, _sel: Sel) -> Id {
    objc::arc::autorelease(foundation::string::from_str(&read(receiver).text))
}

unsafe extern "C" fn text_storage(receiver: Id, _sel: Sel) -> Id {
    let existing = get(receiver).text_storage;
    if existing != 0 {
        return existing as Id;
    }
    let class = objc::class::lookup(c"NSTextStorage").expect("NSTextStorage");
    let object = objc::object::create_instance(class, 0);
    let value = foundation::string::from_str(&read(receiver).text);
    // SAFETY: the new mutable attributed string accepts an NSString.
    let object = unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(objc::msg::entry());
        f(object, objc::sel::get("initWithString:"), value)
    };
    objc::arc::release(value);
    let (storage, redundant) = with_owned(
        flags(),
        receiver,
        |entry| {
            if entry.text_storage != 0 {
                (entry.text_storage as Id, Some(object))
            } else {
                entry.text_storage = object as usize;
                (object, None)
            }
        },
        release_stale_flags,
    );
    if let Some(extra) = redundant {
        objc::arc::release(extra);
    } else {
        crate::text_storage::track(storage, receiver);
    }
    storage
}

unsafe extern "C" fn set_string(receiver: Id, _sel: Sel, value: Id) {
    // SAFETY: null or an `NSString`.
    let text = String::from_utf8_lossy(&unsafe { foundation::string::bytes(value) }).into_owned();
    edit(receiver, |state| {
        let full = NSRange {
            location: 0,
            length: utf16_len(&state.text),
        };
        state.selected = NSRange {
            location: utf16_len(&text),
            length: 0,
        };
        state.marked = None;
        state.text = text.clone();
        (full, text)
    });
}

unsafe extern "C" fn selected_range(receiver: Id, _sel: Sel) -> NSRange {
    sync_from_storage(receiver);
    with_contents(receiver, |state| {
        if state.selection_callback_depth > 0 {
            state.last_read_selected = Some((state.selected, state.storage_history.len()));
        }
        state.selected
    })
}

unsafe extern "C" fn set_selected_range(receiver: Id, _sel: Sel, range: NSRange) {
    change_selection(receiver, range);
}

/// `-moveToEndOfDocument:`: the insertion point after the last character.
unsafe extern "C" fn move_to_end_of_document(receiver: Id, _sel: Sel, _sender: Id) {
    let end = read(receiver).text.encode_utf16().count();
    change_selection(
        receiver,
        NSRange {
            location: end,
            length: 0,
        },
    );
}

/// `-moveToBeginningOfDocument:`.
unsafe extern "C" fn move_to_beginning_of_document(receiver: Id, _sel: Sel, _sender: Id) {
    change_selection(
        receiver,
        NSRange {
            location: 0,
            length: 0,
        },
    );
}

fn change_selection(receiver: Id, range: NSRange) {
    // Keep the receiver and its current delegate alive across the callbacks.
    let Some(_receiver) = Retained::new(receiver) else {
        return;
    };
    let _delegate = load_text_delegate(receiver);
    sync_from_storage(receiver);
    let (old, proposed, epoch_before, history_start) = with_contents(receiver, |state| {
        let proposed = clamp_range(&state.text, range);
        let start = state.storage_history.len();
        if state.selected != proposed {
            state.selection_callback_depth += 1;
        }
        (state.selected, proposed, state.selection_epoch, start)
    });
    if old == proposed {
        return;
    }
    let _cb_guard = SelectionCallbackGuard::enter(receiver);
    let accepted = will_change_selection(receiver, old, proposed);
    sync_from_storage(receiver);
    let changed = with_contents(receiver, |state| {
        if state.selection_epoch != epoch_before {
            // Preserve an explicit selection change made inside the callback.
            false
        } else {
            let mut target = accepted;
            let replay_from = match state.last_read_selected {
                Some((read_sel, read_len)) if read_sel == accepted && read_len > history_start => {
                    Some(read_len)
                }
                _ if state.storage_history.len() > history_start
                    && (accepted == proposed || accepted == old) =>
                {
                    Some(history_start)
                }
                _ => None,
            };
            if let Some(start) = replay_from {
                for &(marked_before, storage_edit) in &state.storage_history[start..] {
                    target = apply_edit_to_selected(target, marked_before, storage_edit);
                }
            }
            let clamped = clamp_range(&state.text, target);
            let moved = state.selected != clamped;
            if moved {
                state.selected = clamped;
                state.selection_epoch = state.selection_epoch.wrapping_add(1);
            }
            moved
        }
    });
    drop(_cb_guard);
    if changed {
        did_change_selection(receiver);
    }
}

unsafe extern "C" fn marked_range(receiver: Id, _sel: Sel) -> NSRange {
    read(receiver).marked.unwrap_or(NSRange {
        location: NOT_FOUND,
        length: 0,
    })
}

unsafe extern "C" fn has_marked_text(receiver: Id, _sel: Sel) -> u8 {
    read(receiver).marked.is_some() as u8
}

unsafe extern "C" fn unmark_text(receiver: Id, _sel: Sel) {
    // Consume any pending external storage edits while the active marked
    // composition is still intact so trailing-edge insertions keep the caret
    // positioned accurately before clearing the composition.
    sync_from_storage(receiver);
    with_contents(receiver, |state| state.marked = None);
}

/// `-insertText:replacementRange:`, and `-insertText:` through the same body:
/// the older selector is the same operation with the replacement range left to
/// the current selection, which is what a null range means anyway.
unsafe extern "C" fn insert_text(receiver: Id, _sel: Sel, value: Id, replacement: NSRange) {
    // SAFETY: null or an `NSString`, which is what both selectors pass.
    let insertion =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(value) }).into_owned();
    edit(receiver, |state| {
        let range = match replacement.location {
            NOT_FOUND => state.marked.unwrap_or(state.selected),
            _ => replacement,
        };
        let op = replace(state, range, &insertion);
        state.marked = None;
        op
    });
}

/// The pre-`NSTextInputClient` spelling of `-insertText:replacementRange:`.
///
/// `InputMethodHandler` still uses this form when the active input source does
/// not need to replace a range explicitly. It replaces the current selection
/// (or outstanding marked text), exactly as the modern spelling does when its
/// range is `NSNotFound`.
unsafe extern "C" fn insert_text_legacy(receiver: Id, sel: Sel, value: Id) {
    // SAFETY: `insert_text` has the same receiver and string requirements, and
    // `NSNotFound` names the current replacement range.
    unsafe {
        insert_text(
            receiver,
            sel,
            value,
            NSRange {
                location: NOT_FOUND,
                length: 0,
            },
        )
    };
}

/// `-replaceCharactersInRange:withString:`, used by a text input handler to
/// commit an edit it has already measured against its buffer.
unsafe extern "C" fn replace_characters(receiver: Id, _sel: Sel, range: NSRange, value: Id) {
    // SAFETY: null or an `NSString`.
    let insertion =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(value) }).into_owned();
    edit(receiver, |state| {
        let op = replace(state, range, &insertion);
        // Replacing a range is a committed edit, never a continuation of a
        // composition that happened to occupy the same bytes.
        state.marked = None;
        op
    });
}

unsafe extern "C" fn set_marked_text(
    receiver: Id,
    _sel: Sel,
    value: Id,
    selected: NSRange,
    replacement: NSRange,
) {
    // SAFETY: null or an `NSString`.
    let insertion =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(value) }).into_owned();
    edit(receiver, |state| {
        let range = match replacement.location {
            NOT_FOUND => state.marked.unwrap_or(state.selected),
            _ => replacement,
        };
        let op = replace(state, range, &insertion);
        let location = state
            .selected
            .location
            .saturating_sub(utf16_len(&insertion));
        let length = utf16_len(&insertion);
        state.marked = (length > 0).then_some(NSRange { location, length });
        let selected_location = selected.location.min(length);
        state.selected = NSRange {
            location: location + selected_location,
            length: selected.length.min(length - selected_location),
        };
        op
    });
}

/// The older `NSTextInput` spelling, whose omitted replacement range means the
/// current selection or marked text.
unsafe extern "C" fn set_marked_text_legacy(receiver: Id, sel: Sel, value: Id, selected: NSRange) {
    // SAFETY: `set_marked_text` has the same receiver and string requirements.
    unsafe {
        set_marked_text(
            receiver,
            sel,
            value,
            selected,
            NSRange {
                location: NOT_FOUND,
                length: 0,
            },
        )
    };
}

/// `-deleteBackward:`, the command an input method sends instead of inserting
/// a backspace character.
unsafe extern "C" fn delete_backward(receiver: Id, _sel: Sel, _sender: Id) {
    edit(receiver, |state| {
        let range = backward_range(state);
        let op = replace(state, range, "");
        state.marked = None;
        op
    });
}

fn backward_range(state: &Contents) -> NSRange {
    if state.selected.length != 0 {
        return state.selected;
    }
    let caret = byte_index(&state.text, state.selected.location);
    let previous = state.text[..caret]
        .chars()
        .next_back()
        .map_or(0, char::len_utf16);
    NSRange {
        location: state.selected.location.saturating_sub(previous),
        length: previous,
    }
}

unsafe extern "C" fn delete_forward(receiver: Id, _sel: Sel, _sender: Id) {
    edit(receiver, |state| {
        let range = match state.selected.length {
            0 => {
                let caret = byte_index(&state.text, state.selected.location);
                NSRange {
                    location: state.selected.location,
                    length: state.text[caret..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf16),
                }
            }
            _ => state.selected,
        };
        let op = replace(state, range, "");
        state.marked = None;
        op
    });
}

fn selection(state: &Contents) -> &str {
    &state.text[byte_range(&state.text, state.selected)]
}

// A field may replace the editor's delegate or become read-only mid-edit.
fn editor_clients(editor: Id) -> impl Iterator<Item = Retained> {
    let owner = fields()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .values()
        .find_map(|entry| {
            (entry.value.editor == editor as usize)
                .then(|| entry.owner.load_retained())
                .flatten()
        });
    let delegate =
        load_text_delegate(editor).filter(|d| owner.as_ref().is_none_or(|o| o.id() != d.id()));
    owner.into_iter().chain(delegate)
}

fn secure_editor(receiver: Id) -> bool {
    let Some(secure) = objc::class::lookup(c"NSSecureTextField") else {
        return false;
    };
    let is_secure = |object| {
        // SAFETY: the receiver and each retained client are live.
        unsafe { objc::object::class_of(object) }
            .is_some_and(|class| class.chain().any(|base| std::ptr::eq(base, secure)))
    };
    is_secure(receiver) || editor_clients(receiver).any(|client| is_secure(client.id()))
}

fn clipboard_editable(receiver: Id) -> bool {
    let editable = |object| {
        // SAFETY: -isEditable returns BOOL. No state lock spans the send.
        darwin::call_as_darwin!(unsafe {
            objc::msg_send!(object, objc::sel::get("isEditable"); u8) != 0
        })
    };
    editable(receiver)
        && editor_clients(receiver)
            .all(|client| !is_text_field(client.id()) || editable(client.id()))
}

/// Write the selection to the general pasteboard; false, leaving the board
/// alone, when nothing is selected, as AppKit has no writable types then.
///
/// FIXME (ACCURACY): plain text only; a rich text view also writes RTF.
fn copy_selection(receiver: Id) -> bool {
    if secure_editor(receiver) {
        return false;
    }
    let state = read(receiver);
    let selection = selection(&state);
    if selection.is_empty() || secure_editor(receiver) {
        return false;
    }
    crate::pasteboard::set_general_text_and_html(Some(selection.into()), None);
    true
}

unsafe extern "C" fn copy(receiver: Id, _sel: Sel, _sender: Id) {
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    copy_selection(receiver);
}

unsafe extern "C" fn cut(receiver: Id, _sel: Sel, sender: Id) {
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    if clipboard_editable(receiver) && copy_selection(receiver) {
        // SAFETY: `receiver` is a text view of this crate's.
        unsafe { delete_backward(receiver, objc::sel::get("deleteBackward:"), sender) };
    }
}

unsafe extern "C" fn validate_user_interface_item(receiver: Id, _sel: Sel, item: Id) -> u8 {
    let Some(_held) = Retained::new(receiver) else {
        return 0;
    };
    // SAFETY: a validated item answers `-action`, which is `SEL (id, SEL)`.
    let action =
        darwin::call_as_darwin!(unsafe { objc::msg_send!(item, objc::sel::get("action"); Sel) });
    let cut = std::ptr::eq(action, objc::sel::get("cut:"));
    if (cut || std::ptr::eq(action, objc::sel::get("paste:"))) && !clipboard_editable(receiver) {
        return 0;
    }
    if cut || std::ptr::eq(action, objc::sel::get("copy:")) {
        return (!secure_editor(receiver) && !selection(&read(receiver)).is_empty()) as u8;
    }
    1
}

/// `-paste:`, the standard responder action for inserting plain text from the
/// general pasteboard at the current selection.
unsafe extern "C" fn paste(receiver: Id, _sel: Sel, _sender: Id) {
    let Some(_held) = Retained::new(receiver) else {
        return;
    };
    if !clipboard_editable(receiver) {
        return;
    }
    let Some(text) = crate::pasteboard::general_text() else {
        return;
    };
    let text = String::from_utf8_lossy(&text);
    if !text.is_empty() {
        commit(receiver, &text);
    }
}

/// `-shouldChangeTextInRange:replacementString:`. The in-memory text buffer
/// has no separate validation delegate, so every edit is permitted.
unsafe extern "C" fn should_change_text(
    _receiver: Id,
    _sel: Sel,
    _range: NSRange,
    _replacement: Id,
) -> u8 {
    1
}

/// `-keyDown:`, which is the whole reason the rest of this exists.
///
/// AppKit's `NSTextView` runs printable input through the input manager, which
/// is represented by the host text carried on the event. The key's
/// `-characters` are for editing commands only; inserting them as well would
/// type every printable key twice.
unsafe extern "C" fn key_down(receiver: Id, _sel: Sel, event: Id) {
    accept_key_interpretation(receiver);
    let modifiers = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u64 = std::mem::transmute(objc::msg::entry());
        f(event, objc::sel::get("modifierFlags"))
    };
    let key_code = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u16 = std::mem::transmute(objc::msg::entry());
        f(event, objc::sel::get("keyCode"))
    };
    // Command-V is the AppKit shortcut. Control-V is accepted too because on
    // the Linux hosts this runtime targets it is the desktop paste gesture.
    if key_code == crate::keymap::vk::ANSI_V
        && modifiers & (crate::keymap::flags::COMMAND | crate::keymap::flags::CONTROL) != 0
    {
        // SAFETY: this is the same standard text action as a Paste menu item.
        unsafe { paste(receiver, objc::sel::get("paste:"), receiver) };
        return;
    }
    let chord = crate::keymap::flags::COMMAND | crate::keymap::flags::CONTROL;
    if modifiers & chord == 0
        && let Some(typed) = crate::nsevent::take_text(event)
    {
        commit(receiver, &typed);
    }
    let sel = objc::sel::get("characters");
    // SAFETY: `-characters` is `id (id, SEL)` on an event this crate made.
    let characters = unsafe { objc::msg_send!(event, sel; Id) };
    // SAFETY: null or an `NSString`.
    let text =
        String::from_utf8_lossy(&unsafe { foundation::string::bytes(characters) }).into_owned();
    let Some(character) = text.chars().next() else {
        return;
    };
    match character {
        // Backspace, which is `-deleteBackward:` on a Mac.
        '\u{8}' | '\u{7f}' => unsafe {
            delete_backward(receiver, objc::sel::get("deleteBackward:"), receiver)
        },
        // A control character is a command - return, tab, an arrow - and none
        // of them types anything. Inserting one would put a control code in a
        // password.
        c if c.is_control() || ('\u{f700}'..='\u{f8ff}').contains(&c) => {}
        _ => {}
    }
}

/// The three `NSTextInputClient` answers that are not about the buffer.
///
/// An input method asks where the text is on screen so it can put its candidate
/// window beside it, and which character a point is over. Nothing here draws
/// text, so there is no honest answer to either: the rectangle is empty and the
/// index is `NSNotFound`, which is what a client with no visible text reports.
unsafe extern "C" fn first_rect_for_character_range(
    receiver: Id,
    _sel: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> foundation::geometry::NSRect {
    if !actual.is_null() {
        // SAFETY: the caller supplied the optional out-parameter.
        unsafe { *actual = clamp_range(&read(receiver).text, range) };
    }
    foundation::geometry::NSRect::default()
}

unsafe extern "C" fn character_index_for_point(
    _receiver: Id,
    _sel: Sel,
    _point: foundation::geometry::NSPoint,
) -> usize {
    NOT_FOUND
}

unsafe extern "C" fn attributed_substring(
    receiver: Id,
    _sel: Sel,
    range: NSRange,
    actual: *mut NSRange,
) -> Id {
    let state = read(receiver);
    let range = clamp_range(&state.text, range);
    if !actual.is_null() {
        // SAFETY: the caller supplied the optional out-parameter.
        unsafe { *actual = range };
    }
    let bytes = byte_range(&state.text, range);
    foundation::attributed_string(&state.text[bytes])
}

unsafe extern "C" fn valid_attributes(_receiver: Id, _sel: Sel) -> Id {
    let array = corefoundation::collections::new_array(
        &[],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    // SAFETY: a fresh array.
    unsafe { corefoundation::api::CFAutorelease(array) as Id }
}

unsafe extern "C" fn select_all(receiver: Id, _sel: Sel, _sender: Id) {
    let length = utf16_len(&read(receiver).text);
    change_selection(
        receiver,
        NSRange {
            location: 0,
            length,
        },
    );
}

unsafe extern "C" fn move_left(receiver: Id, _sel: Sel, _sender: Id) {
    let state = read(receiver);
    let selected = match state.selected.length {
        0 => {
            let caret = byte_index(&state.text, state.selected.location);
            let units = state.text[..caret]
                .chars()
                .next_back()
                .map_or(0, char::len_utf16);
            NSRange {
                location: state.selected.location.saturating_sub(units),
                length: 0,
            }
        }
        _ => NSRange {
            location: state.selected.location,
            length: 0,
        },
    };
    change_selection(receiver, selected);
}

unsafe extern "C" fn move_right(receiver: Id, _sel: Sel, _sender: Id) {
    let state = read(receiver);
    let location = match state.selected.length {
        0 => {
            let caret = byte_index(&state.text, state.selected.location);
            state.selected.location
                + state.text[caret..]
                    .chars()
                    .next()
                    .map_or(0, char::len_utf16)
        }
        _ => state
            .selected
            .location
            .saturating_add(state.selected.length),
    };
    change_selection(
        receiver,
        NSRange {
            location: location.min(utf16_len(&state.text)),
            length: 0,
        },
    );
}

unsafe extern "C" fn do_command_by_selector(receiver: Id, _sel: Sel, command: Sel) {
    // The selectors an input manager produces for the commands that alter an
    // otherwise invisible field. Unknown commands are intentionally ignored.
    // SAFETY: each target has the uniform text-command shape `(id, SEL, id)`.
    unsafe {
        if command == objc::sel::get("deleteBackward:") {
            delete_backward(receiver, command, receiver);
        } else if command == objc::sel::get("deleteForward:") {
            delete_forward(receiver, command, receiver);
        } else if command == objc::sel::get("selectAll:") {
            select_all(receiver, command, receiver);
        } else if command == objc::sel::get("moveLeft:") {
            move_left(receiver, command, receiver);
        } else if command == objc::sel::get("moveRight:") {
            move_right(receiver, command, receiver);
        }
    }
}

/// Whether an object is an `NSTextInputClient` this bridge can feed.
pub(crate) fn is_input_client(receiver: Id) -> bool {
    if receiver.is_null() {
        return false;
    }
    let insert = objc::sel::get("insertText:replacementRange:");
    let legacy = objc::sel::get("insertText:");
    // SAFETY: a non-null live responder from a window this crate owns.
    unsafe { objc::object::class_of(receiver) }
        .is_some_and(|class| class.method(insert).is_some() || class.method(legacy).is_some())
}

/// Deliver one text-input commit to the focused input client.
pub(crate) fn commit(receiver: Id, text: &str) {
    if text.is_empty() {
        return;
    }
    let value = objc::arc::autorelease(foundation::string::from_str(text));
    let modern = objc::sel::get("insertText:replacementRange:");
    // SAFETY: a live first responder, when present.
    let method = unsafe { objc::object::class_of(receiver) }.and_then(|class| class.method(modern));
    unsafe {
        if let Some(method) = method {
            let f: unsafe extern "C" fn(Id, Sel, Id, NSRange) =
                std::mem::transmute(method.implementation());
            f(
                receiver,
                modern,
                value,
                NSRange {
                    location: NOT_FOUND,
                    length: 0,
                },
            );
        } else if let Some(method) = objc::object::class_of(receiver)
            .and_then(|class| class.method(objc::sel::get("insertText:")))
        {
            let sel = objc::sel::get("insertText:");
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(method.implementation());
            f(receiver, sel, value);
        }
    }
}

/// Deliver an in-progress host IME composition to the focused input client.
pub(crate) fn compose(receiver: Id, text: &str, start: i32, length: i32) {
    // SDL reports an empty composition at the end of every input method round,
    // composing or not, but AppKit's input context only clears marked text
    // that the client has.
    if text.is_empty() && !client_has_marked_text(receiver) {
        return;
    }
    let value = objc::arc::autorelease(foundation::string::from_str(text));
    let character_range = NSRange {
        location: usize::try_from(start).unwrap_or(0),
        length: usize::try_from(length).unwrap_or(0),
    };
    let bytes = |characters: usize| {
        text.char_indices()
            .nth(characters)
            .map_or(text.len(), |(at, _)| at)
    };
    let from = bytes(character_range.location);
    let to = bytes(
        character_range
            .location
            .saturating_add(character_range.length),
    );
    let selected = NSRange {
        location: utf16_len(&text[..from]),
        length: utf16_len(&text[from..to.max(from)]),
    };
    let modern = objc::sel::get("setMarkedText:selectedRange:replacementRange:");
    let legacy = objc::sel::get("setMarkedText:selectedRange:");
    // SAFETY: the selector is either the modern five-argument shape or its
    // older spelling without a replacement range.
    unsafe {
        let class = objc::object::class_of(receiver);
        if let Some(method) = class.and_then(|class| class.method(modern)) {
            let f: unsafe extern "C" fn(Id, Sel, Id, NSRange, NSRange) =
                std::mem::transmute(method.implementation());
            f(
                receiver,
                modern,
                value,
                selected,
                NSRange {
                    location: NOT_FOUND,
                    length: 0,
                },
            );
        } else if let Some(method) = class.and_then(|class| class.method(legacy)) {
            let f: unsafe extern "C" fn(Id, Sel, Id, NSRange) =
                std::mem::transmute(method.implementation());
            f(receiver, legacy, value, selected);
        }
    }
}

fn client_has_marked_text(receiver: Id) -> bool {
    let sel = objc::sel::get("hasMarkedText");
    // SAFETY: a live first responder.
    let Some(method) = (unsafe { objc::object::class_of(receiver) }).and_then(|c| c.method(sel))
    else {
        return false;
    };
    // SAFETY: `-hasMarkedText` is `BOOL (id, SEL)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(method.implementation());
        f(receiver, sel) != 0
    }
}

/// Whether an implementation is this crate's own text-view key handling.
///
/// The event router asks, because a text view is where a keystroke goes only
/// when nothing else wants it: see [`crate::event::chain`].
pub(crate) fn is_default_key_handling(implementation: *const ()) -> bool {
    [key_down as *const (), key_up as *const ()].contains(&implementation)
}

/// A release types nothing, and a text view that did not answer it would abort
/// the program the first time a key came back up.
unsafe extern "C" fn key_up(_receiver: Id, _sel: Sel, _event: Id) {}

/// A text view is what the keyboard talks to, so it takes first responder.
unsafe extern "C" fn accepts_first_responder(_receiver: Id, _sel: Sel) -> u8 {
    1
}

/// Text is typed into, so clicking it makes even a reluctant panel key.
unsafe extern "C" fn needs_panel_to_become_key(_receiver: Id, _sel: Sel) -> u8 {
    1
}

/// A text field's text, for drawing and measuring it.
pub(crate) fn field_text(receiver: Id) -> String {
    sync_field_editor_storage(receiver);
    field(receiver).text
}

/// `-setStringValue:`, for this crate's own callers.
///
/// # Safety
///
/// `value` must be null or an `NSString`.
#[cfg(test)]
pub(crate) unsafe fn set_field_text(receiver: Id, value: Id) {
    unsafe { field_set_string_value(receiver, objc::sel::get("setStringValue:"), value) };
}

unsafe extern "C" fn field_string_value(receiver: Id, _sel: Sel) -> Id {
    sync_field_editor_storage(receiver);
    objc::arc::autorelease(foundation::string::from_str(&field(receiver).text))
}

/// `-objectValue`: with no formatter, the field's string.
unsafe extern "C" fn field_object_value(receiver: Id, sel: Sel) -> Id {
    // SAFETY: the same receiver.
    unsafe { field_string_value(receiver, sel) }
}

/// `-setObjectValue:`: with no formatter, an attributed string as itself,
/// anything else as its `-description` - which a string answers with itself -
/// and the empty string for nil.
unsafe extern "C" fn field_set_object_value(receiver: Id, sel: Sel, value: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_value = Retained::new(value);
    // SAFETY: null or an object.
    if unsafe { foundation::attributed_string::parts(value) }.is_some() {
        // SAFETY: an attributed string.
        return unsafe { field_set_attributed_string_value(receiver, sel, value) };
    }
    let text = match value.is_null() {
        true => std::ptr::null_mut(),
        // SAFETY: `-description` is `id (id, SEL)` on any object.
        false => darwin::call_as_darwin!(unsafe {
            objc::msg_send!(value, objc::sel::get("description"); Id)
        }),
    };
    // SAFETY: the same receiver, and a string or nil.
    unsafe { field_set_string_value(receiver, sel, text) }
}

/// The attributed string a field was last given, while its text is still
/// that string's.
fn attributed_key() -> *const std::ffi::c_void {
    static KEY: u8 = 0;
    (&raw const KEY).cast()
}

/// `-setAttributedStringValue:`: the string's text, and the string itself for
/// `-attributedStringValue`.
///
/// FIXME (ACCURACY): the field draws the text in its own font and colour,
/// not the runs' attributes.
unsafe extern "C" fn field_set_attributed_string_value(receiver: Id, sel: Sel, value: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    let _held_value = Retained::new(value);
    // SAFETY: null or an attributed string.
    let text = unsafe { foundation::attributed_string::parts(value) }.map(|(text, _)| text);
    let string = foundation::string::from_str(text.as_deref().unwrap_or(""));
    // SAFETY: the same receiver, and a string.
    unsafe { field_set_string_value(receiver, sel, string) };
    objc::arc::release(string);
    let copy = match value.is_null() {
        true => std::ptr::null_mut(),
        // SAFETY: `-copy` is `id (id, SEL)`.
        false => unsafe { objc::msg_send!(value, objc::sel::get("copy"); Id) },
    };
    // The field's text was just set from `value`, which is what keeps it.
    objc::arc::set_associated_with_policy(receiver, attributed_key(), copy, 1);
    objc::arc::release(copy);
}

/// `-attributedStringValue`: the attributed string the field was given, or
/// its text with no attributes.
unsafe extern "C" fn field_attributed_string_value(receiver: Id, _sel: Sel) -> Id {
    sync_field_editor_storage(receiver);
    let text = field(receiver).text;
    let given = objc::arc::associated(receiver, attributed_key());
    // SAFETY: an attributed string this field kept.
    if let Some((kept, _)) = unsafe { foundation::attributed_string::parts(given) }
        && kept == text
    {
        return given;
    }
    let class = objc::class::lookup(c"NSAttributedString").expect("Foundation registered it");
    let string = foundation::string::from_str(&text);
    // SAFETY: `-initWithString:` is `id (id, SEL, NSString *)` on a fresh object.
    let made = unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(objc::msg::entry());
        f(
            objc::object::create_instance(class, 0),
            objc::sel::get("initWithString:"),
            string,
        )
    };
    objc::arc::release(string);
    objc::arc::autorelease(made)
}

unsafe extern "C" fn field_set_string_value(receiver: Id, _sel: Sel, value: Id) {
    let Some(_held_receiver) = Retained::new(receiver) else {
        return;
    };
    // SAFETY: null or an NSString, as the selector requires.
    let text = String::from_utf8_lossy(&unsafe { foundation::string::bytes(value) }).into_owned();
    let editor = with_field(receiver, |state| {
        state.text = text.clone();
        state.editor as Id
    });
    if let Some(held_editor) = Retained::new(editor) {
        // Drain any pending external storage edits before resetting editor
        // contents so stale queued edits cannot replay onto the new caret.
        let storage = get(held_editor.id()).text_storage as Id;
        let _ = crate::text_storage::take_edits(storage);
        with_contents(held_editor.id(), |state| {
            state.text = text.clone();
            state.selected = NSRange {
                location: utf16_len(&state.text),
                length: 0,
            };
            state.selection_epoch = state.selection_epoch.wrapping_add(1);
            state.marked = None;
        });
        sync_to_storage(held_editor.id(), &text);
    }
    crate::label::changed(receiver);
}

unsafe extern "C" fn field_set_editable(receiver: Id, _sel: Sel, value: u8) {
    with_field(receiver, |state| {
        state.editable = value != 0;
        state.selectable |= value != 0;
    });
}

unsafe extern "C" fn field_is_editable(receiver: Id, _sel: Sel) -> u8 {
    field(receiver).editable as u8
}

unsafe extern "C" fn field_set_selectable(receiver: Id, _sel: Sel, value: u8) {
    with_field(receiver, |state| {
        state.selectable = value != 0;
        state.editable &= value != 0;
    });
}

unsafe extern "C" fn field_is_selectable(receiver: Id, _sel: Sel) -> u8 {
    field(receiver).selectable as u8
}

unsafe extern "C" fn field_set_delegate(receiver: Id, _sel: Sel, value: Id) {
    set_field_delegate(receiver, value);
}

unsafe extern "C" fn field_delegate(receiver: Id, _sel: Sel) -> Id {
    load_field_delegate(receiver).map_or(std::ptr::null_mut(), Retained::into_autoreleased)
}

unsafe extern "C" fn current_editor(receiver: Id, _sel: Sel) -> Id {
    let editor = field(receiver).editor as Id;
    if editor.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the receiver is a view from this runtime.
    let window = unsafe { crate::view::window_of(receiver) };
    if window.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `-firstResponder` is `id (id, SEL)` on this window.
    let first = unsafe { objc::msg_send!(window, objc::sel::get("firstResponder"); Id) };
    if first == editor {
        editor
    } else {
        std::ptr::null_mut()
    }
}

unsafe extern "C" fn field_mouse_down(receiver: Id, sel: Sel, event: Id) {
    let state = field(receiver);
    if !state.editable && !state.selectable {
        // A label takes no part in the click, which goes on up the responder
        // chain: a click on a table cell's text selects the row.
        let control = objc::class::lookup(c"NSControl").expect("declared before its methods");
        if let Some(method) = control.method(sel) {
            // SAFETY: `-mouseDown:` is `void (id, SEL, NSEvent *)`.
            unsafe {
                let f: unsafe extern "C" fn(Id, Sel, Id) =
                    std::mem::transmute(method.implementation());
                f(receiver, sel, event);
            }
        }
        return;
    }
    if !state.editable {
        return;
    }
    // SAFETY: the receiver is a text-field view from this runtime.
    let window = unsafe { crate::view::window_of(receiver) };
    if window.is_null() {
        return;
    }
    // `NSWindow` resolves the control to its field editor before changing the
    // responder. Going through dispatch preserves a guest window override.
    // SAFETY: `-makeFirstResponder:` is `BOOL (id, SEL, id)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> u8 = std::mem::transmute(objc::msg::entry());
        f(window, objc::sel::get("makeFirstResponder:"), receiver);
    }
}

/// The field editor's ordinary `NSTextDidChangeNotification` is surfaced to
/// `NSControlTextDidChangeNotification` observers and any `NSTextField`
/// delegate implementing `-controlTextDidChange:`, carrying `NSFieldEditor` in
/// `userInfo` when available.
unsafe extern "C" fn field_text_did_change(receiver: Id, _sel: Sel, notification: Id) {
    let Some(_receiver) = Retained::new(receiver) else {
        return;
    };
    // Hold the current delegate before posting: an observer may release it.
    let _delegate = load_field_delegate(receiver);
    let editor = if !notification.is_null() {
        // SAFETY: `-object` is `id (id, SEL)` on an `NSNotification`.
        unsafe { objc::msg_send!(notification, objc::sel::get("object"); Id) }
    } else {
        field(receiver).editor as Id
    };
    let held_editor = Retained::new(editor);
    let held_user_info = held_editor.as_ref().map(|editor| {
        let key = foundation::string::from_str("NSFieldEditor");
        let dict = corefoundation::collections::new_dictionary(
            &[(
                key as corefoundation::base::CFTypeRef,
                editor.id() as corefoundation::base::CFTypeRef,
            )],
            corefoundation::callbacks::Policy::from_key_callbacks(),
            corefoundation::callbacks::Policy::from_type_callbacks(),
            false,
        ) as Id;
        objc::arc::release(key);
        Retained(dict)
    });
    let user_info = held_user_info
        .as_ref()
        .map_or(std::ptr::null_mut(), Retained::id);
    foundation::notification::post(CONTROL_DID_CHANGE, receiver, user_info);
    let Some(delegate) = load_field_delegate(receiver) else {
        return;
    };
    let sel = objc::sel::get("controlTextDidChange:");
    // SAFETY: `delegate` keeps the object alive for the lookup.
    let method =
        unsafe { objc::object::class_of(delegate.id()) }.and_then(|class| class.method(sel));
    let Some(method) = method else {
        return;
    };
    foundation::notification::sending(CONTROL_DID_CHANGE, receiver, user_info, |notification| {
        // SAFETY: the delegate method takes one notification object.
        darwin::call_as_darwin!(unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(method.implementation());
            f(delegate.id(), sel, notification);
        });
    });
}

/// `NSStringDrawingOptions`: lay the text out as lines wrapped at the
/// limit's width, measured from the first line's top, rather than as one line
/// measured from its baseline.
const NS_STRING_DRAWING_USES_LINE_FRAGMENT_ORIGIN: usize = 1 << 0;

/// `-[NSString boundingRectWithSize:options:attributes:]`.
unsafe extern "C" fn string_bounding_rect(
    receiver: Id,
    _sel: Sel,
    limit: NSSize,
    options: usize,
    attributes: Id,
) -> NSRect {
    let Some(style) = TextStyle::of(attributes) else {
        return NSRect::default();
    };
    // SAFETY: the receiver is an NSString.
    style.bounding_rect(&unsafe { text_of(receiver) }, limit, options)
}

/// `-[NSString boundingRectWithSize:options:attributes:context:]`.
///
/// FIXME (ACCURACY): the context's minimum scale factor is not applied, and
/// its actual scale factor and total bounds are not written back.
unsafe extern "C" fn string_bounding_rect_in_context(
    receiver: Id,
    sel: Sel,
    limit: NSSize,
    options: usize,
    attributes: Id,
    _context: Id,
) -> NSRect {
    // SAFETY: the caller's obligations.
    unsafe { string_bounding_rect(receiver, sel, limit, options, attributes) }
}

/// `-[NSAttributedString boundingRectWithSize:options:]`.
unsafe extern "C" fn attributed_bounding_rect(
    receiver: Id,
    _sel: Sel,
    limit: NSSize,
    options: usize,
) -> NSRect {
    // SAFETY: an attributed string.
    let Some((text, attributes)) = (unsafe { foundation::attributed_string::parts(receiver) })
    else {
        return NSRect::default();
    };
    TextStyle::of(attributes).map_or(NSRect::default(), |style| {
        style.bounding_rect(&text, limit, options)
    })
}

/// The attributes text is drawn with, read from an attributes dictionary.
struct TextStyle {
    font: std::sync::Arc<chrome::Font>,
    size: f32,
    color: chrome::Color,
    alignment: isize,
}

impl TextStyle {
    /// AppKit's defaults for what `attributes` (null for none) does not say:
    /// Helvetica 12 - here the system face - in black, left aligned.
    fn of(attributes: Id) -> Option<TextStyle> {
        let attributes = attributes as corefoundation::base::CFTypeRef;
        let font = coretext::get(attributes, "NSFont");
        let (font, size) = coretext::face_of(font)
            .and_then(|(face, size)| {
                let size = if size > 0.0 { size } else { 12.0 };
                Some((
                    std::sync::Arc::new(chrome::Font::from_faces(vec![face])?),
                    size,
                ))
            })
            .or_else(|| Some((chrome::Font::system(400)?, 12.0)))?;
        let color = coretext::get(attributes, "NSColor");
        let color = match color.is_null() {
            true => chrome::Color::rgba(0, 0, 0, 1.0),
            false => {
                // SAFETY: an `NSColor`, which is what the key holds.
                let (r, g, b, a) = unsafe { crate::color::components(color as Id) };
                chrome::Color {
                    r: r as f32,
                    g: g as f32,
                    b: b as f32,
                    a: a as f32,
                }
            }
        };
        let paragraph = coretext::get(attributes, "NSParagraphStyle");
        let alignment = crate::paragraph::alignment(paragraph as Id).unwrap_or(0);
        Some(TextStyle {
            font,
            size: size as f32,
            color,
            alignment,
        })
    }

    fn line_height(&self) -> f32 {
        let (ascent, descent) = self.font.metrics(self.size);
        (ascent + descent).ceil()
    }

    /// `text` as one line per paragraph, its size in points.
    fn measure(&self, text: &str) -> NSSize {
        let width = text
            .split('\n')
            .map(|line| self.font.measure(line, self.size))
            .fold(0.0f32, f32::max);
        NSSize {
            width: f64::from(width.ceil()),
            height: f64::from(self.line_height() * text.split('\n').count() as f32),
        }
    }

    /// The rectangle `text` occupies when laid out within `limit` as
    /// `options` asks: wrapped at its width from the top of the first line,
    /// or as a single line around its baseline.
    fn bounding_rect(&self, text: &str, limit: NSSize, options: usize) -> NSRect {
        if options & NS_STRING_DRAWING_USES_LINE_FRAGMENT_ORIGIN == 0 {
            let (ascent, descent) = self.font.metrics(self.size);
            let line = text.replace('\n', " ");
            return NSRect {
                origin: NSPoint {
                    x: 0.0,
                    y: -f64::from(descent),
                },
                size: NSSize {
                    width: f64::from(self.font.measure(&line, self.size)),
                    height: f64::from(ascent + descent),
                },
            };
        }
        let lines = self.font.wrap(text, self.size, limit.width as f32);
        let width = lines
            .iter()
            .map(|line| self.font.measure(line, self.size))
            .fold(0.0f32, f32::max);
        NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: f64::from(width),
                height: f64::from(self.line_height() * lines.len() as f32),
            },
        }
    }

    /// Draw `text` into `rect` of the focused view, from its top, wrapping at
    /// its width when `wrap`.
    fn draw(&self, text: &str, rect: NSRect, wrap: bool) {
        let port = crate::backing::current_port();
        let density = match port {
            Some((port, _)) => port_density(port),
            None => crate::backing::focus_density(),
        };
        let width = (rect.size.width * density).ceil() as usize;
        let height = (rect.size.height * density).ceil() as usize;
        if width == 0 || height == 0 || text.is_empty() {
            return;
        }
        let mut pixels = vec![0u8; width * height * 4];
        let mut canvas = chrome::Canvas::new(&mut pixels, width, height, width * 4, density as f32);
        let w = rect.size.width as f32;
        let lines: Vec<String> = match wrap {
            true => self.font.wrap(text, self.size, w),
            false => text.split('\n').map(str::to_string).collect(),
        };
        let (ascent, _) = self.font.metrics(self.size);
        for (i, line) in lines.iter().enumerate() {
            let advance = self.font.measure(line, self.size);
            // `NSTextAlignment` on macOS: right is 1 and centre 2.
            let x = match self.alignment {
                1 => w - advance,
                2 => (w - advance) / 2.0,
                _ => 0.0,
            };
            let baseline = ascent.round() + i as f32 * self.line_height();
            canvas.draw_text(
                line,
                &self.font,
                self.size,
                chrome::Point::new(x, baseline),
                self.color,
            );
        }
        if let Some((port, flipped)) = port {
            draw_into_port(port, flipped, rect, width, height, pixels);
            return;
        }
        crate::backing::draw_image(
            &pixels,
            width,
            height,
            rect.size,
            rect,
            NSRect {
                origin: NSPoint::default(),
                size: rect.size,
            },
            // Source-over.
            2,
            1.0,
            true,
        );
    }
}

/// Device pixels per point under `port`'s current transform, so text drawn
/// through it is rasterised at the resolution it lands at.
pub(crate) fn port_density(port: *const std::ffi::c_void) -> f64 {
    // SAFETY: the live context the current `NSGraphicsContext` holds.
    let m = unsafe { crate::cgcontext::CGContextGetCTM(port) };
    let scale = (m.a * m.d - m.b * m.c).abs().sqrt();
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Text or a control rasterised into `rect`, top row first, painted into
/// `port` the way AppKit draws a string into a context a program made over its own
/// `CGContext`: through that context's transform, clip and blend mode, and
/// upright whether or not the context is flipped.
///
/// FIXME (ACCURACY): the text goes through the context as an image at
/// `port_density`, not as glyph outlines, so a rotated or skewed transform
/// resamples it.
pub(crate) fn draw_into_port(
    port: *const std::ffi::c_void,
    flipped: bool,
    rect: NSRect,
    width: usize,
    height: usize,
    pixels: Vec<u8>,
) {
    // SAFETY: the live context the current `NSGraphicsContext` holds, its
    // state saved and restored around this one image.
    unsafe {
        crate::cgcontext::CGContextSaveGState(port);
        if flipped {
            // An image's first row lands at the rectangle's maximum y; in a
            // flipped context that is its bottom, so mirror the rectangle
            // onto itself to keep the first row on top.
            crate::cgcontext::CGContextConcatCTM(
                port,
                crate::cgcontext::CGAffineTransform {
                    a: 1.0,
                    b: 0.0,
                    c: 0.0,
                    d: -1.0,
                    tx: 0.0,
                    ty: 2.0 * rect.origin.y + rect.size.height,
                },
            );
        }
        crate::quartz::draw_pixels(port, rect, width, height, pixels);
        crate::cgcontext::CGContextRestoreGState(port);
    }
}

/// # Safety
///
/// `string` is an `NSString`.
unsafe fn text_of(string: Id) -> String {
    String::from_utf8_lossy(&unsafe { foundation::string::bytes(string) }).into_owned()
}

/// `-sizeWithAttributes:`.
unsafe extern "C" fn string_size_with_attributes(
    receiver: Id,
    _sel: Sel,
    attributes: Id,
) -> NSSize {
    let Some(style) = TextStyle::of(attributes) else {
        return NSSize::default();
    };
    // SAFETY: the receiver is an NSString.
    style.measure(&unsafe { text_of(receiver) })
}

unsafe extern "C" fn string_draw_in_rect(receiver: Id, _sel: Sel, rect: NSRect, attributes: Id) {
    if let Some(style) = TextStyle::of(attributes) {
        // SAFETY: the receiver is an NSString.
        style.draw(&unsafe { text_of(receiver) }, rect, true);
    }
}

unsafe extern "C" fn string_draw_at_point(receiver: Id, _sel: Sel, point: NSPoint, attributes: Id) {
    let Some(style) = TextStyle::of(attributes) else {
        return;
    };
    // SAFETY: the receiver is an NSString.
    let text = unsafe { text_of(receiver) };
    let size = style.measure(&text);
    style.draw(
        &text,
        NSRect {
            origin: point,
            size,
        },
        false,
    );
}

unsafe extern "C" fn attributed_size(receiver: Id, _sel: Sel) -> NSSize {
    // SAFETY: an attributed string.
    let Some((text, attributes)) = (unsafe { foundation::attributed_string::parts(receiver) })
    else {
        return NSSize::default();
    };
    TextStyle::of(attributes).map_or(NSSize::default(), |style| style.measure(&text))
}

unsafe extern "C" fn attributed_draw_in_rect(receiver: Id, _sel: Sel, rect: NSRect) {
    // SAFETY: an attributed string.
    if let Some((text, attributes)) = unsafe { foundation::attributed_string::parts(receiver) }
        && let Some(style) = TextStyle::of(attributes)
    {
        style.draw(&text, rect, true);
    }
}

unsafe extern "C" fn attributed_draw_at_point(receiver: Id, _sel: Sel, point: NSPoint) {
    // SAFETY: an attributed string.
    if let Some((text, attributes)) = unsafe { foundation::attributed_string::parts(receiver) }
        && let Some(style) = TextStyle::of(attributes)
    {
        let size = style.measure(&text);
        style.draw(
            &text,
            NSRect {
                origin: point,
                size,
            },
            false,
        );
    }
}

pub(crate) fn install() {
    let string_class = objc::class::lookup(c"NSString").expect("Foundation registered NSString");
    methods!(string_class, {
        "sizeWithAttributes:" => string_size_with_attributes, c"{CGSize=dd}24@0:8@16";
        "drawInRect:withAttributes:" => string_draw_in_rect, c"v56@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16@48";
        "drawAtPoint:withAttributes:" => string_draw_at_point, c"v40@0:8{CGPoint=dd}16@32";
        "boundingRectWithSize:options:attributes:" => string_bounding_rect,
            c"{CGRect={CGPoint=dd}{CGSize=dd}}48@0:8{CGSize=dd}16Q32@40";
        "boundingRectWithSize:options:attributes:context:" => string_bounding_rect_in_context,
            c"{CGRect={CGPoint=dd}{CGSize=dd}}56@0:8{CGSize=dd}16Q32@40@48";
    });
    // Foundation keeps the text and attributes; drawing them is AppKit's.
    let attributed = objc::class::lookup(c"NSAttributedString").expect("Foundation registered it");
    methods!(attributed, {
        "size" => attributed_size, c"{CGSize=dd}16@0:8";
        "drawInRect:" => attributed_draw_in_rect, c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
        "drawAtPoint:" => attributed_draw_at_point, c"v32@0:8{CGPoint=dd}16";
        "boundingRectWithSize:options:" => attributed_bounding_rect,
            c"{CGRect={CGPoint=dd}{CGSize=dd}}40@0:8{CGSize=dd}16Q32";
    });
    let text = objc::class::lookup(c"NSText").expect("declared before its methods");
    methods!(text, {
        "setFieldEditor:" => set_field_editor, c"v20@0:8c16";
        "isFieldEditor" => is_field_editor, c"c16@0:8";
        "setEditable:" => set_editable, c"v20@0:8c16";
        "isEditable" => is_editable, c"c16@0:8";
        "setSelectable:" => set_selectable, c"v20@0:8c16";
        "isSelectable" => is_selectable, c"c16@0:8";
        "setDelegate:" => set_delegate, c"v24@0:8@16";
        "delegate" => delegate, c"@16@0:8";
        "setRichText:" => ignored_flag, c"v20@0:8c16";
        "setImportsGraphics:" => ignored_flag, c"v20@0:8c16";
        "setUsesFontPanel:" => ignored_flag, c"v20@0:8c16";
        "setDrawsBackground:" => set_draws_background, c"v20@0:8c16";
        "drawsBackground" => draws_background, c"c16@0:8";
        "setFont:" => set_look, c"v24@0:8@16";
        "font" => crate::props::get_object, c"@16@0:8";
        "setTextColor:" => set_look, c"v24@0:8@16";
        "textColor" => text_color, c"@16@0:8";
        "setBackgroundColor:" => set_look, c"v24@0:8@16";
        "backgroundColor" => background_color, c"@16@0:8";
        "setAlignment:" => set_alignment, c"v24@0:8q16";
        "alignment" => crate::props::get_integer, c"q16@0:8";
        "drawRect:" => draw_rect, c"v48@0:8{CGRect={CGPoint=dd}{CGSize=dd}}16";
        "setHorizontallyResizable:" => ignored_flag, c"v20@0:8c16";
        "setVerticallyResizable:" => ignored_flag, c"v20@0:8c16";
        "string" => string, c"@16@0:8";
        "setString:" => set_string, c"v24@0:8@16";
        "selectedRange" => selected_range, c"{_NSRange=QQ}16@0:8";
        "setSelectedRange:" => set_selected_range, c"v32@0:8{_NSRange=QQ}16";
        "moveToEndOfDocument:" => move_to_end_of_document, c"v24@0:8@16";
        "moveToBeginningOfDocument:" => move_to_beginning_of_document, c"v24@0:8@16";
        "markedRange" => marked_range, c"{_NSRange=QQ}16@0:8";
        "hasMarkedText" => has_marked_text, c"c16@0:8";
        "unmarkText" => unmark_text, c"v16@0:8";
        "insertText:" => insert_text_legacy, c"v24@0:8@16";
        "insertText:replacementRange:" => insert_text, c"v40@0:8@16{_NSRange=QQ}24";
        "replaceCharactersInRange:withString:" => replace_characters,
            c"v40@0:8{_NSRange=QQ}16@32";
        "setMarkedText:selectedRange:" => set_marked_text_legacy, c"v40@0:8@16{_NSRange=QQ}24";
        "setMarkedText:selectedRange:replacementRange:" => set_marked_text,
            c"v56@0:8@16{_NSRange=QQ}24{_NSRange=QQ}40";
        "deleteBackward:" => delete_backward, c"v24@0:8@16";
        "deleteForward:" => delete_forward, c"v24@0:8@16";
        "copy:" => copy, c"v24@0:8@16";
        "cut:" => cut, c"v24@0:8@16";
        "paste:" => paste, c"v24@0:8@16";
        "validateUserInterfaceItem:" => validate_user_interface_item, c"c24@0:8@16";
        // A menu asks this first, and `NSObject`'s own always answers YES.
        "validateMenuItem:" => validate_user_interface_item, c"c24@0:8@16";
        "selectAll:" => select_all, c"v24@0:8@16";
        "moveLeft:" => move_left, c"v24@0:8@16";
        "moveRight:" => move_right, c"v24@0:8@16";
        "shouldChangeTextInRange:replacementString:" => should_change_text,
            c"c40@0:8{_NSRange=QQ}16@32";
        "keyDown:" => key_down, c"v24@0:8@16";
        "keyUp:" => key_up, c"v24@0:8@16";
        "firstRectForCharacterRange:actualRange:" => first_rect_for_character_range,
            c"{CGRect={CGPoint=dd}{CGSize=dd}}40@0:8{_NSRange=QQ}16^{_NSRange=QQ}32";
        "characterIndexForPoint:" => character_index_for_point, c"Q32@0:8{CGPoint=dd}16";
        "attributedSubstringForProposedRange:actualRange:" => attributed_substring,
            c"@40@0:8{_NSRange=QQ}16^{_NSRange=QQ}32";
        "validAttributesForMarkedText" => valid_attributes, c"@16@0:8";
        "doCommandBySelector:" => do_command_by_selector, c"v24@0:8:16";
        "acceptsFirstResponder" => accepts_first_responder, c"c16@0:8";
        "needsPanelToBecomeKey" => needs_panel_to_become_key, c"c16@0:8";
    });
    let view = objc::class::lookup(c"NSTextView").expect("declared before its methods");
    methods!(view, {
        "textStorage" => text_storage, c"@16@0:8";
        "textContainer" => text_container, c"@16@0:8";
        // FIXME (ACCURACY): kept and read back, but no edit registers an undo.
        "allowsUndo" => crate::props::get_bool, c"c16@0:8";
        "setAllowsUndo:" => crate::props::set_bool, c"v20@0:8c16";
        "placeholderAttributedString" => crate::props::get_object, c"@16@0:8";
        "setPlaceholderAttributedString:" => set_placeholder_attributed_string,
            c"v24@0:8@16";
    });
    let container = objc::class::lookup(c"NSTextContainer").expect("declared before its methods");
    crate::props::properties!(container, {
        assigned "textView", "setTextView:";
        bool "widthTracksTextView", "setWidthTracksTextView:";
        bool "heightTracksTextView", "setHeightTracksTextView:";
        double "lineFragmentPadding", "setLineFragmentPadding:";
    });
    methods!(container, {
        "size" => container_size, c"{CGSize=dd}16@0:8";
        "setSize:" => container_set_size, c"v32@0:8{CGSize=dd}16";
        "containerSize" => container_size, c"{CGSize=dd}16@0:8";
        "setContainerSize:" => container_set_size, c"v32@0:8{CGSize=dd}16";
    });
    let field = objc::class::lookup(c"NSTextField").expect("declared before its methods");
    methods!(field, {
        "stringValue" => field_string_value, c"@16@0:8";
        "setStringValue:" => field_set_string_value, c"v24@0:8@16";
        "objectValue" => field_object_value, c"@16@0:8";
        "setObjectValue:" => field_set_object_value, c"v24@0:8@16";
        "attributedStringValue" => field_attributed_string_value, c"@16@0:8";
        "setAttributedStringValue:" => field_set_attributed_string_value, c"v24@0:8@16";
        "setEditable:" => field_set_editable, c"v20@0:8c16";
        "isEditable" => field_is_editable, c"c16@0:8";
        "setSelectable:" => field_set_selectable, c"v20@0:8c16";
        "isSelectable" => field_is_selectable, c"c16@0:8";
        "setDelegate:" => field_set_delegate, c"v24@0:8@16";
        "delegate" => field_delegate, c"@16@0:8";
        "currentEditor" => current_editor, c"@16@0:8";
        "mouseDown:" => field_mouse_down, c"v24@0:8@16";
        "textDidChange:" => field_text_did_change, c"v24@0:8@16";
        "needsPanelToBecomeKey" => needs_panel_to_become_key, c"c16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Firefox's crash reporter tells its text view's container to track the
    /// view's width; the container is one object, made on first use.
    #[test]
    fn a_text_view_has_one_container_that_tracks_its_width() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextView").expect("NSTextView");
        let view = objc::object::create_instance(class, 0);
        let send = |receiver: Id, name: &str| -> Id {
            // SAFETY: getters that are `id (id, SEL)`.
            unsafe { objc::msg_send!(receiver, objc::sel::get(name); Id) }
        };
        let container = send(view, "textContainer");
        assert!(!container.is_null());
        assert_eq!(send(view, "textContainer"), container);
        assert_eq!(send(container, "textView"), view);
        // SAFETY: `-widthTracksTextView` is `BOOL (id, SEL)`.
        let tracks = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> u8 = std::mem::transmute(objc::msg::entry());
            f(container, objc::sel::get("widthTracksTextView"))
        };
        assert_eq!(tracks, 1);
        objc::arc::release(view);
    }

    #[test]
    fn a_text_view_keeps_its_placeholder_attributed_string() {
        let view = text_view();
        let text = foundation::string::from_str("Search for an application");
        let class = objc::class::lookup(c"NSAttributedString").expect("NSAttributedString");
        // SAFETY: `-initWithString:` and the setter are `id`/`void (id, SEL, id)`,
        // the getter `id (id, SEL)`.
        let kept = unsafe {
            let init: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let placeholder = init(
                objc::object::create_instance(class, 0),
                objc::sel::get("initWithString:"),
                text,
            );
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            set(
                view,
                objc::sel::get("setPlaceholderAttributedString:"),
                placeholder,
            );
            objc::arc::release(placeholder);
            let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            get(view, objc::sel::get("placeholderAttributedString"))
        };
        objc::arc::release(text);
        // SAFETY: the attributed string the view kept.
        let parts = unsafe { foundation::attributed_string::parts(kept) };
        assert_eq!(
            parts.map(|(text, _)| text).as_deref(),
            Some("Search for an application")
        );
        objc::arc::release(view);
    }

    /// Firefox sizes a text view's container before laying out a field.
    #[test]
    fn a_text_container_reads_back_its_size() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextContainer").expect("NSTextContainer");
        let container = objc::object::create_instance(class, 0);
        let size = NSSize {
            width: 120.0,
            height: 1.0e7,
        };
        // SAFETY: `-setSize:` and `-size` take and return an `NSSize`.
        let read = unsafe {
            let set: unsafe extern "C" fn(Id, Sel, NSSize) =
                std::mem::transmute(objc::msg::entry());
            set(container, objc::sel::get("setSize:"), size);
            let get: unsafe extern "C" fn(Id, Sel) -> NSSize =
                std::mem::transmute(objc::msg::entry_returning::<NSSize>());
            get(container, objc::sel::get("size"))
        };
        assert_eq!((read.width, read.height), (size.width, size.height));
        objc::arc::release(container);
    }

    /// CrossOver binds a package's description, an attributed string, to a
    /// label's value.
    #[test]
    fn an_attributed_object_value_shows_its_text() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextField").expect("NSTextField");
        let label = objc::object::create_instance(class, 0);
        let text = foundation::string::from_str("Runs great");
        let attributed_class =
            objc::class::lookup(c"NSAttributedString").expect("NSAttributedString");
        // SAFETY: `-initWithString:` is `id (id, SEL, NSString *)`.
        let attributed = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            f(
                objc::object::create_instance(attributed_class, 0),
                objc::sel::get("initWithString:"),
                text,
            )
        };
        // SAFETY: the methods' own prototypes.
        unsafe {
            field_set_object_value(label, objc::sel::get("setObjectValue:"), attributed);
            assert_eq!(field_text(label), "Runs great");
            let kept =
                field_attributed_string_value(label, objc::sel::get("attributedStringValue"));
            assert_eq!(
                foundation::attributed_string::parts(kept)
                    .map(|(text, _)| text)
                    .as_deref(),
                Some("Runs great")
            );
        }
        crate::label::forget(label);
    }

    static SELECTION_EVENTS: Mutex<Vec<(&'static str, String, NSRange)>> = Mutex::new(Vec::new());

    unsafe extern "C" fn record_will_change(
        receiver: Id,
        _sel: Sel,
        _view: Id,
        _old: NSRange,
        proposed: NSRange,
    ) -> NSRange {
        let state = read(receiver);
        SELECTION_EVENTS
            .lock()
            .unwrap()
            .push(("will", state.text, state.selected));
        proposed
    }

    unsafe extern "C" fn record_did_change(receiver: Id, _sel: Sel, _notification: Id) {
        let state = read(receiver);
        SELECTION_EVENTS
            .lock()
            .unwrap()
            .push(("did", state.text, state.selected));
    }

    fn delegate_text_view() -> Id {
        crate::bootstrap();
        let text = objc::class::lookup(c"NSTextView").expect("NSTextView");
        let class = objc::class::lookup(c"RosemaryTextSelectionDelegate").unwrap_or_else(|| {
            let class = objc::class::allocate_pair(Some(text), c"RosemaryTextSelectionDelegate", 0)
                .expect("a fresh test class");
            assert!(class.add_method(
                objc::sel::get("textView:willChangeSelectionFromCharacterRange:toCharacterRange:"),
                record_will_change as objc::class::Imp,
                c"{_NSRange=QQ}56@0:8@16{_NSRange=QQ}24{_NSRange=QQ}40",
            ));
            assert!(class.add_method(
                objc::sel::get("textViewDidChangeSelection:"),
                record_did_change as objc::class::Imp,
                c"v24@0:8@16",
            ));
            objc::class::register_pair(class);
            class
        });
        let view = objc::object::create_instance(class, 0);
        // SAFETY: the live view is its own delegate.
        unsafe { set_delegate(view, objc::sel::get("setDelegate:"), view) };
        view
    }

    fn text_view() -> Id {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextView").expect("NSTextView");
        objc::object::create_instance(class, 0)
    }

    fn text_field() -> Id {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextField").expect("NSTextField");
        objc::object::create_instance(class, 0)
    }

    static CLICKED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn record_click(receiver: Id, _sel: Sel, _event: Id) {
        CLICKED.store(receiver as usize, std::sync::atomic::Ordering::Relaxed);
    }

    fn send_view(receiver: Id, sel: &str, argument: Id) {
        // SAFETY: `void (id, SEL, id)`, as each selector this is used with is.
        unsafe {
            objc::msg_send!(receiver, objc::sel::get(sel), argument => Id; ());
        }
    }

    /// A label takes no part in a click, which reaches the view it is in.
    #[test]
    fn a_click_on_a_label_goes_to_the_view_it_is_in() {
        crate::bootstrap();
        let class = objc::class::lookup(c"RosemaryTestClickCatcher").unwrap_or_else(|| {
            let class = corefoundation::base::register(
                c"RosemaryTestClickCatcher",
                objc::class::lookup(c"NSView"),
                crate::view::INSTANCE_SIZE,
                false,
            );
            crate::define::methods!(class, {
                "mouseDown:" => record_click, c"v24@0:8@16";
            });
            class
        });
        let catcher = objc::object::create_instance(class, 0);
        // SAFETY: `-init` is `id (id, SEL)`.
        let catcher = unsafe { objc::msg_send!(catcher, objc::sel::get("init"); Id) };
        // SAFETY: `-initWithFrame:` is `id (id, SEL, NSRect)`.
        let label = unsafe {
            let f: unsafe extern "C" fn(Id, Sel, NSRect) -> Id =
                std::mem::transmute(objc::msg::entry());
            f(
                text_field(),
                objc::sel::get("initWithFrame:"),
                NSRect::default(),
            )
        };
        send_view(catcher, "addSubview:", label);
        // SAFETY: the field's own setters, `void (id, SEL, BOOL)`.
        unsafe {
            field_set_editable(label, objc::sel::get("setEditable:"), 0);
            field_set_selectable(label, objc::sel::get("setSelectable:"), 0);
        }
        send_view(label, "mouseDown:", std::ptr::null_mut());
        assert_eq!(
            CLICKED.load(std::sync::atomic::Ordering::Relaxed),
            catcher as usize
        );
    }

    /// The whole point of storing rather than ignoring: what was set is what is
    /// read back, and two views do not share an answer.
    #[test]
    fn a_flag_reads_back_per_object() {
        let (a, b) = (text_view(), text_view());
        // SAFETY: `-setFieldEditor:` is `void (id, SEL, BOOL)` and its getter
        // `BOOL (id, SEL)`.
        unsafe {
            let sel = objc::sel::get("setFieldEditor:");
            set_field_editor(a, sel, 1);
            assert_eq!(is_field_editor(a, sel), 1);
            assert_eq!(is_field_editor(b, sel), 0);
        }
    }

    #[test]
    fn a_text_field_is_edited_through_a_field_editor() {
        let field = text_field();
        let window = objc::object::create_instance(objc::class::lookup(c"NSWindow").unwrap(), 0);
        let initial = foundation::string::from_str("café");
        // SAFETY: a live text field and NSString, with the selector signatures
        // installed by this module.
        unsafe {
            field_set_string_value(field, objc::sel::get("setStringValue:"), initial);
            crate::view::set_window(field, window);
            let make: unsafe extern "C" fn(Id, Sel, Id) -> u8 =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(
                make(window, objc::sel::get("makeFirstResponder:"), field),
                1
            );
        }
        // SAFETY: the field and its window are live objects from this runtime.
        let editor = unsafe { current_editor(field, objc::sel::get("currentEditor")) };
        assert!(!editor.is_null());
        assert_ne!(editor, field);
        assert_eq!(input_area(editor), field);
        // SAFETY: the editor above is the live NSTextView made by the bridge.
        assert_eq!(
            unsafe { is_field_editor(editor, objc::sel::get("isFieldEditor")) },
            1
        );

        commit(editor, "!");
        // SAFETY: `-stringValue` returns an NSString owned by this runtime.
        let value = unsafe { field_string_value(field, objc::sel::get("stringValue")) };
        // SAFETY: the value above is an NSString.
        assert_eq!(
            unsafe { foundation::string::bytes(value) },
            "café!".as_bytes()
        );
    }

    /// Editable implies selectable, and turning selection off turns editing off
    /// with it - which is AppKit's rule and not a simplification.
    #[test]
    fn editable_and_selectable_move_together() {
        let view = text_view();
        unsafe {
            let sel = objc::sel::get("setEditable:");
            set_editable(view, sel, 1);
            assert_eq!(is_selectable(view, sel), 1);
            set_selectable(view, sel, 0);
            assert_eq!(is_editable(view, sel), 0);
        }
    }

    #[test]
    fn a_text_input_handler_can_replace_commit_and_delete_text() {
        let view = text_view();
        let initial = foundation::string::from_str("café");
        let replacement = foundation::string::from_str("ee");
        // SAFETY: the strings are this runtime's and the view is a live
        // `NSTextView`, which inherits these `NSText` implementations.
        unsafe {
            set_string(view, objc::sel::get("setString:"), initial);
            replace_characters(
                view,
                objc::sel::get("replaceCharactersInRange:withString:"),
                NSRange {
                    location: 1,
                    length: 2,
                },
                replacement,
            );
            assert_eq!(
                foundation::string::bytes(string(view, objc::sel::get("string"))),
                b"cee\xc3\xa9"
            );
            delete_backward(
                view,
                objc::sel::get("deleteBackward:"),
                std::ptr::null_mut(),
            );
            assert_eq!(
                foundation::string::bytes(string(view, objc::sel::get("string"))),
                b"ce\xc3\xa9"
            );
        }
    }

    #[test]
    fn committed_host_text_reaches_the_focused_client_immediately() {
        let view = text_view();
        commit(view, "typed");
        // SAFETY: a live text view and the string it owns.
        assert_eq!(
            unsafe { foundation::string::bytes(string(view, objc::sel::get("string"))) },
            b"typed"
        );
        assert_eq!(read(view).selected.location, 5);
    }

    #[test]
    fn paste_inserts_general_pasteboard_text_at_the_selection() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        let view = text_view();
        let board_class =
            objc::class::ptr(objc::class::lookup(c"NSPasteboard").expect("NSPasteboard")) as Id;
        let general =
            unsafe { objc::msg_send!(board_class, objc::sel::get("generalPasteboard"); Id) };
        let text = foundation::string::from_str(" pasted ");
        let ty = foundation::string::from_str("public.utf8-plain-text");
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> u8 =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(
                f(general, objc::sel::get("setString:forType:"), text, ty),
                1
            );
            set_string(
                view,
                objc::sel::get("setString:"),
                foundation::string::from_str("beforeafter"),
            );
            set_selected_range(
                view,
                objc::sel::get("setSelectedRange:"),
                NSRange {
                    location: 6,
                    length: 0,
                },
            );
            paste(view, objc::sel::get("paste:"), std::ptr::null_mut());
        }
        assert_eq!(read(view).text, "before pasted after");
    }

    fn text_view_selecting(text: &str, location: usize, length: usize) -> Id {
        let view = text_view();
        unsafe {
            set_string(
                view,
                objc::sel::get("setString:"),
                foundation::string::from_str(text),
            );
            set_selected_range(
                view,
                objc::sel::get("setSelectedRange:"),
                NSRange { location, length },
            );
        }
        view
    }

    #[test]
    fn copy_writes_only_a_nonempty_selection_and_leaves_the_text() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        let view = text_view_selecting("hello world", 6, 5);
        let caret = text_view_selecting("other", 0, 0);
        unsafe {
            copy(view, objc::sel::get("copy:"), std::ptr::null_mut());
            copy(caret, objc::sel::get("copy:"), std::ptr::null_mut());
        }
        assert_eq!(
            crate::pasteboard::general_text().as_deref(),
            Some(b"world".as_slice())
        );
        assert_eq!(read(view).text, "hello world");
    }

    #[test]
    fn cut_moves_the_selection_to_the_general_pasteboard() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        let view = text_view_selecting("hello world", 6, 5);
        unsafe { cut(view, objc::sel::get("cut:"), std::ptr::null_mut()) };
        assert_eq!(
            crate::pasteboard::general_text().as_deref(),
            Some(b"world".as_slice())
        );
        assert_eq!(read(view).text, "hello ");
    }

    #[test]
    fn read_only_selection_allows_copy_but_cut_changes_neither_text_nor_clipboard() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        let view = text_view_selecting("abcdef", 1, 2);
        crate::pasteboard::set_general_text_and_html(Some(b"previous".to_vec()), None);
        // SAFETY: a live text view and its declared selectors.
        unsafe {
            set_editable(view, objc::sel::get("setEditable:"), 0);
            assert!(menu_enables("copy:", view));
            assert!(!menu_enables("cut:", view));
            assert!(!menu_enables("paste:", view));
            cut(view, objc::sel::get("cut:"), std::ptr::null_mut());
            paste(view, objc::sel::get("paste:"), std::ptr::null_mut());
        }
        assert_eq!(read(view).text, "abcdef");
        assert_eq!(selection(&read(view)), "bc");
        assert_eq!(
            crate::pasteboard::general_text().as_deref(),
            Some(b"previous".as_slice())
        );
    }

    #[test]
    fn secure_field_owner_or_delegate_blocks_clipboard_export() {
        if !sdl3::isolated::run_here_with_dummy_video() {
            return;
        }
        crate::bootstrap();
        let secure = objc::class::lookup(c"NSSecureTextField").unwrap();
        let subclass =
            objc::class::allocate_pair(Some(secure), c"SecureClipboardClient", 0).unwrap();
        objc::class::register_pair(subclass);
        let owner = objc::object::create_instance(subclass, 0);
        with_field(owner, |state| state.text = "secret".into());
        let editor = editing_responder(std::ptr::null_mut(), owner);
        set_text_delegate(editor, std::ptr::null_mut());
        with_contents(editor, |state| {
            state.selected = NSRange {
                location: 0,
                length: 6,
            }
        });
        let delegated = text_view_selecting("secret", 0, 6);
        set_text_delegate(delegated, owner);
        crate::pasteboard::set_general_text_and_html(Some(b"previous".to_vec()), None);
        for target in [editor, delegated] {
            assert!(menu_enables("paste:", target));
            for action in ["copy:", "cut:"] {
                assert!(!menu_enables(action, target));
                send_view(target, action, std::ptr::null_mut());
                assert_eq!(selection(&read(target)), "secret");
                assert_eq!(
                    crate::pasteboard::general_text().as_deref(),
                    Some(b"previous".as_slice())
                );
            }
        }
        // The cached editor is still editable; its client is not.
        unsafe { field_set_editable(owner, objc::sel::get("setEditable:"), 0) };
        for target in [editor, delegated] {
            assert!(!menu_enables("paste:", target));
            send_view(target, "paste:", std::ptr::null_mut());
            assert_eq!(read(target).text, "secret");
        }
        objc::arc::release(delegated);
        objc::arc::release(owner);
    }

    fn menu_enables(action: &str, target: Id) -> bool {
        let make = |class| objc::object::create_instance(objc::class::lookup(class).unwrap(), 0);
        let (menu, item) = (make(c"NSMenu"), make(c"NSMenuItem"));
        let sel = objc::sel::get;
        // SAFETY: a new menu and item, and the prototype each selector declares.
        unsafe {
            objc::msg_send!(menu, sel("init"); Id);
            objc::msg_send!(item, sel("init"); Id);
            objc::msg_send!(item, sel("setAction:"), sel(action) => Sel; ());
            objc::msg_send!(item, sel("setTarget:"), target => Id; ());
            objc::msg_send!(menu, sel("addItem:"), item => Id; ());
        }
        crate::menu::is_item_enabled(item)
    }

    #[test]
    fn a_menu_enables_copy_and_cut_only_with_a_selection() {
        let selecting = text_view_selecting("hello world", 6, 5);
        let caret = text_view_selecting("hello world", 6, 0);
        for action in ["copy:", "cut:"] {
            assert!(menu_enables(action, selecting));
            assert!(!menu_enables(action, caret));
        }
        assert!(menu_enables("paste:", caret));
    }

    #[test]
    fn an_edit_publishes_text_and_selection_before_delegate_callbacks() {
        SELECTION_EVENTS.lock().unwrap().clear();
        let view = delegate_text_view();
        commit(view, "\u{1f600}");
        assert_eq!(
            *SELECTION_EVENTS.lock().unwrap(),
            vec![
                (
                    "will",
                    "\u{1f600}".to_owned(),
                    NSRange {
                        location: 2,
                        length: 0
                    }
                ),
                (
                    "did",
                    "\u{1f600}".to_owned(),
                    NSRange {
                        location: 2,
                        length: 0
                    }
                ),
            ]
        );
    }

    #[test]
    fn attributed_substring_returns_the_utf16_intersection() {
        let view = text_view();
        // SAFETY: live text objects and correctly typed method calls.
        unsafe {
            set_string(
                view,
                objc::sel::get("setString:"),
                foundation::string::from_str("a\u{1f600}\u{e9}b"),
            );
            let mut actual = NSRange::default();
            let attributed = attributed_substring(
                view,
                objc::sel::get("attributedSubstringForProposedRange:actualRange:"),
                NSRange {
                    location: 1,
                    length: 3,
                },
                &mut actual,
            );
            assert!(!attributed.is_null());
            assert_eq!(
                actual,
                NSRange {
                    location: 1,
                    length: 3
                }
            );
            let method = objc::object::class_of(attributed)
                .and_then(|class| class.method(objc::sel::get("string")))
                .expect("NSAttributedString answers -string");
            let get_string: unsafe extern "C" fn(Id, Sel) -> Id =
                std::mem::transmute(method.implementation());
            assert_eq!(
                foundation::string::bytes(get_string(attributed, objc::sel::get("string"))),
                "\u{1f600}\u{e9}".as_bytes()
            );
        }
    }

    #[test]
    fn ns_not_found_is_ns_integer_max() {
        assert_eq!(NOT_FOUND, 0x7fff_ffff_ffff_ffff);
    }

    #[test]
    fn host_text_requires_the_responder_to_enter_super_key_down() {
        let view = text_view();
        begin_key_interpretation(view);
        assert!(!accepts_host_text(view));
        accept_key_interpretation(view);
        assert!(accepts_host_text(view));
        begin_key_interpretation(view);
        assert!(!accepts_host_text(view));
    }

    #[test]
    fn composition_is_replaced_by_the_commit() {
        let view = text_view();
        compose(view, "caf\u{e9}", 3, 1);
        assert_eq!(
            read(view).marked,
            Some(NSRange {
                location: 0,
                length: 4,
            })
        );
        assert_eq!(
            read(view).selected,
            NSRange {
                location: 3,
                length: 1
            }
        );
        commit(view, "coffee");
        assert_eq!(read(view).text, "coffee");
        assert_eq!(read(view).marked, None);
    }

    #[test]
    fn an_empty_composition_only_clears_marked_text_the_client_has() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        static MARKED: AtomicBool = AtomicBool::new(false);
        static CLEARS: AtomicUsize = AtomicUsize::new(0);
        unsafe extern "C" fn has_marked(_: Id, _: Sel) -> u8 {
            MARKED.load(Ordering::Relaxed) as u8
        }
        unsafe extern "C" fn set_marked(_: Id, _: Sel, value: Id, _: NSRange) {
            // SAFETY: an `NSString`.
            if unsafe { foundation::string::bytes(value) }.is_empty() {
                CLEARS.fetch_add(1, Ordering::Relaxed);
            }
        }
        crate::bootstrap();
        let view = objc::class::lookup(c"NSView").expect("NSView");
        let class =
            objc::class::allocate_pair(Some(view), c"MarkedTextRecorder", 0).expect("a subclass");
        class.add_method(
            objc::sel::get("hasMarkedText"),
            has_marked as objc::class::Imp,
            c"c16@0:8",
        );
        class.add_method(
            objc::sel::get("setMarkedText:selectedRange:"),
            set_marked as objc::class::Imp,
            c"v40@0:8@16{_NSRange=QQ}24",
        );
        objc::class::register_pair(class);
        let client = objc::object::create_instance(class, 0);

        compose(client, "", 0, 0);
        assert_eq!(CLEARS.load(Ordering::Relaxed), 0);
        MARKED.store(true, Ordering::Relaxed);
        compose(client, "", 0, 0);
        assert_eq!(CLEARS.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn ranges_and_deletion_count_utf16_code_units() {
        let view = text_view();
        // SAFETY: a live view and string.
        unsafe {
            set_string(
                view,
                objc::sel::get("setString:"),
                foundation::string::from_str("a\u{1f600}b"),
            );
            assert_eq!(read(view).selected.location, 4);
            delete_backward(view, objc::sel::get("deleteBackward:"), view);
            delete_backward(view, objc::sel::get("deleteBackward:"), view);
        }
        assert_eq!(read(view).text, "a");
        assert_eq!(read(view).selected.location, 1);
    }

    /// A 32x48 premultiplied B, G, R, A bitmap context, its buffer, and an
    /// `NSGraphicsContext` over it made current, flipped or not as a program
    /// building one with `+graphicsContextWithGraphicsPort:flipped:` would.
    fn current_bitmap_context(
        flipped: bool,
    ) -> (Vec<u8>, corefoundation::base::CFTypeRef, (usize, usize)) {
        crate::bootstrap();
        let (width, height) = (32usize, 48usize);
        let mut buffer = vec![0u8; width * height * 4];
        // SAFETY: a buffer of `height` rows of `width * 4` bytes that outlives
        // every use of the context in these tests.
        let port = unsafe {
            let space = crate::graphics::CGColorSpaceCreateDeviceRGB();
            let port = crate::cgcontext::CGBitmapContextCreate(
                buffer.as_mut_ptr().cast(),
                width,
                height,
                8,
                width * 4,
                space,
                // kCGImageAlphaPremultipliedFirst | kCGBitmapByteOrder32Little
                2 | 0x2000,
            );
            crate::graphics::CGColorSpaceRelease(space);
            if flipped {
                crate::cgcontext::CGContextTranslateCTM(port, 0.0, height as f64);
                crate::cgcontext::CGContextScaleCTM(port, 1.0, -1.0);
            }
            port
        };
        assert!(!port.is_null());
        let class = objc::class::lookup(c"NSGraphicsContext").expect("declared");
        // SAFETY: the registered class methods' own prototypes.
        unsafe {
            let make: unsafe extern "C" fn(Id, Sel, *const std::ffi::c_void, u8) -> Id =
                std::mem::transmute(objc::msg::entry());
            let context = make(
                objc::class::ptr(class).cast(),
                objc::sel::get("graphicsContextWithGraphicsPort:flipped:"),
                port,
                u8::from(flipped),
            );
            assert!(!context.is_null());
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            set(
                objc::class::ptr(class).cast(),
                objc::sel::get("setCurrentContext:"),
                context,
            );
        }
        (buffer, port, (width, height))
    }

    fn clear_current_context(port: corefoundation::base::CFTypeRef) {
        let class = objc::class::lookup(c"NSGraphicsContext").expect("declared");
        // SAFETY: the registered setter's prototype, then the reference
        // `CGBitmapContextCreate` gave this test.
        unsafe {
            let set: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            set(
                objc::class::ptr(class).cast(),
                objc::sel::get("setCurrentContext:"),
                std::ptr::null_mut(),
            );
            crate::cgcontext::CGContextRelease(port);
        }
    }

    /// The rows, top first in memory, that any ink landed on.
    fn inked_rows(buffer: &[u8], width: usize) -> Vec<usize> {
        buffer
            .chunks_exact(width * 4)
            .enumerate()
            .filter(|(_, row)| row.as_chunks::<4>().0.iter().any(|pixel| pixel[3] != 0))
            .map(|(at, _)| at)
            .collect()
    }

    fn draw_string_in(rect: NSRect) {
        let text = foundation::string::from_str("Hg");
        // SAFETY: an NSString this runtime made, and no attributes, which is
        // AppKit's default style.
        unsafe {
            string_draw_in_rect(
                text,
                objc::sel::get("drawInRect:withAttributes:"),
                rect,
                std::ptr::null_mut(),
            )
        };
        objc::arc::release(text);
    }

    /// A program that makes its own bitmap context current and draws a string
    /// expects the string in that bitmap, not in whatever view is focused.
    #[test]
    fn a_string_draws_into_the_current_contexts_own_bitmap() {
        let (buffer, port, (width, height)) = current_bitmap_context(false);
        draw_string_in(NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: width as f64,
                height: height as f64,
            },
        });
        let rows = inked_rows(&buffer, width);
        clear_current_context(port);
        assert!(!rows.is_empty(), "the string reached the bitmap");
        // `-drawInRect:` sets text from the top of the rectangle, which in
        // an unflipped context is its maximum y - the first rows in memory.
        assert!(rows[0] < height / 2, "inked rows {rows:?}");
    }

    /// In a flipped context the rectangle's top is its minimum y, and the
    /// text there still reads upright, so its ink stays in the upper rows.
    #[test]
    fn a_string_stays_upright_in_a_flipped_context() {
        let (unflipped, port, (width, height)) = current_bitmap_context(false);
        let rect = NSRect {
            origin: NSPoint::default(),
            size: NSSize {
                width: width as f64,
                height: height as f64,
            },
        };
        draw_string_in(rect);
        clear_current_context(port);
        let (flipped, port, _) = current_bitmap_context(true);
        draw_string_in(rect);
        clear_current_context(port);
        assert!(!inked_rows(&flipped, width).is_empty());
        assert_eq!(
            inked_rows(&flipped, width),
            inked_rows(&unflipped, width),
            "the same rows, so the same way up"
        );
        assert!(inked_rows(&flipped, width)[0] < height / 2);
        assert_eq!(flipped, unflipped);
    }

    /// Text drawn through a context scaled up is rasterised at the scale it
    /// lands at rather than enlarged from a point-sized bitmap.
    #[test]
    fn a_ports_density_is_its_transforms_scale() {
        let (_buffer, port, _) = current_bitmap_context(false);
        // SAFETY: the live context made above.
        unsafe { crate::cgcontext::CGContextScaleCTM(port, 2.0, 2.0) };
        assert_eq!(port_density(port), 2.0);
        clear_current_context(port);
    }

    static TEXT_LIFETIME_EVENTS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    static TEXT_LIFETIME_OBSERVER_VIEW: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static TEXT_LIFETIME_OBSERVER_DEAD_POSTS: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);
    static TEXT_LIFETIME_OBSERVER_WEAK_SLOT: std::sync::atomic::AtomicUsize =
        std::sync::atomic::AtomicUsize::new(0);

    unsafe extern "C" fn text_lifetime_observer(_receiver: Id, _sel: Sel, notification: Id) {
        use std::sync::atomic::Ordering;
        // SAFETY: `notification` is an `NSNotification` answering `-name`.
        let name_obj = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            f(notification, objc::sel::get("name"))
        };
        // SAFETY: `name_obj` is an `NSString`.
        let name =
            String::from_utf8_lossy(&unsafe { foundation::string::bytes(name_obj) }).into_owned();
        TEXT_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(format!("post:{name}"));
        let slot = TEXT_LIFETIME_OBSERVER_WEAK_SLOT.load(Ordering::SeqCst) as *mut Id;
        if !slot.is_null() && objc::arc::weak_address(slot).is_null() {
            TEXT_LIFETIME_OBSERVER_DEAD_POSTS.fetch_add(1, Ordering::SeqCst);
        }
        let view = TEXT_LIFETIME_OBSERVER_VIEW.swap(0, Ordering::SeqCst) as Id;
        if !view.is_null() {
            // SAFETY: this test's retained reference, released exactly once.
            objc::arc::release(view);
        }
    }

    unsafe extern "C" fn count_text_view_selection_change(
        _receiver: Id,
        _sel: Sel,
        _notification: Id,
    ) {
        TEXT_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("delegate:selection".to_owned());
    }

    unsafe extern "C" fn count_text_did_change(_receiver: Id, _sel: Sel, _notification: Id) {
        TEXT_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push("delegate:change".to_owned());
    }

    fn text_lifetime_view() -> Id {
        crate::bootstrap();
        let text = objc::class::lookup(c"NSTextView").expect("NSTextView");
        let class = objc::class::lookup(c"RosemaryTextLifetimeDelegate").unwrap_or_else(|| {
            let class = objc::class::allocate_pair(Some(text), c"RosemaryTextLifetimeDelegate", 0)
                .expect("a fresh test class");
            assert!(class.add_method(
                objc::sel::get("textViewDidChangeSelection:"),
                count_text_view_selection_change as objc::class::Imp,
                c"v24@0:8@16",
            ));
            assert!(class.add_method(
                objc::sel::get("textDidChange:"),
                count_text_did_change as objc::class::Imp,
                c"v24@0:8@16",
            ));
            objc::class::register_pair(class);
            class
        });
        let view = objc::object::create_instance(class, 0);
        // SAFETY: the live view is its own delegate.
        unsafe { set_delegate(view, objc::sel::get("setDelegate:"), view) };
        view
    }

    fn text_lifetime_observer_object() -> Id {
        crate::bootstrap();
        let class = corefoundation::base::register(
            c"RosemaryTextLifetimeObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(class, {
            "textLifetimeObserver:" => text_lifetime_observer, c"v24@0:8@16";
        });
        objc::object::create_instance(class, 0)
    }

    fn add_text_observer(center: Id, observer: Id, name: Id, object: Id) {
        // SAFETY: `-addObserver:selector:name:object:` is
        // `void (id, SEL, id, SEL, id, id)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("textLifetimeObserver:"),
                name,
                object,
            );
        }
    }

    /// An observer releasing the last external reference to the text view
    /// during the first post must not free it before the later post and
    /// delegate callbacks in the same edit run.
    #[test]
    fn observer_releasing_last_text_view_reference_mid_post_keeps_editing_safe() {
        use std::sync::atomic::Ordering;
        crate::bootstrap();
        TEXT_LIFETIME_EVENTS
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        TEXT_LIFETIME_OBSERVER_DEAD_POSTS.store(0, Ordering::SeqCst);

        let center = foundation::notification::default_center_object();
        let view = text_lifetime_view();
        let observer = text_lifetime_observer_object();
        let weak_slot = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
        TEXT_LIFETIME_OBSERVER_WEAK_SLOT.store(weak_slot as usize, Ordering::SeqCst);
        objc::arc::init_weak(weak_slot, view);
        TEXT_LIFETIME_OBSERVER_VIEW.store(objc::arc::retain(view) as usize, Ordering::SeqCst);

        let selection_name = foundation::string::from_str(DID_CHANGE_SELECTION);
        let change_name = foundation::string::from_str(DID_CHANGE);
        add_text_observer(center, observer, selection_name, view);
        add_text_observer(center, observer, change_name, view);
        // The observer owns the only external reference after this.
        objc::arc::release(view);

        let pool = objc::arc::pool_push();
        commit(view, "a");
        assert!(
            objc::arc::weak_address(weak_slot).is_null(),
            "the view is freed synchronously when commit returns, before pool drain"
        );
        objc::arc::pool_pop(pool);

        assert_eq!(
            *TEXT_LIFETIME_EVENTS
                .lock()
                .unwrap_or_else(|e| e.into_inner()),
            vec![
                format!("post:{DID_CHANGE_SELECTION}"),
                "delegate:selection".to_owned(),
                format!("post:{DID_CHANGE}"),
                "delegate:change".to_owned(),
            ]
        );
        assert_eq!(TEXT_LIFETIME_OBSERVER_DEAD_POSTS.load(Ordering::SeqCst), 0);

        // SAFETY: this test's live objects; the view was freed when the guard
        // dropped at the end of the edit, so it is not released here.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            f(center, objc::sel::get("removeObserver:"), observer);
            objc::arc::destroy_weak(weak_slot);
            drop(Box::from_raw(weak_slot));
            objc::arc::release(observer);
            objc::arc::release(selection_name);
            objc::arc::release(change_name);
        }
    }

    /// `textStorage` must stay synchronized with `setString:` / edits in both
    /// directions and release cleanly when the owning text view deallocates.
    #[test]
    fn text_storage_stays_synchronized_and_releases_on_dealloc() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSTextView").expect("NSTextView");
        let view = objc::object::create_instance(class, 0);
        let pool = objc::arc::pool_push();

        // SAFETY: selectors match `NSTextView` / `NSMutableAttributedString`.
        let storage_weak = unsafe {
            let storage = text_storage(view, objc::sel::get("textStorage"));
            assert!(!storage.is_null());
            let weak = Box::into_raw(Box::new(std::ptr::null_mut::<std::ffi::c_void>()));
            objc::arc::init_weak(weak, storage);

            let hello = foundation::string::from_str("hello");
            set_string(view, objc::sel::get("setString:"), hello);
            objc::arc::release(hello);

            let storage_str: Id = objc::msg_send!(storage, objc::sel::get("string"); Id);
            assert_eq!(foundation::string::bytes(storage_str), b"hello");

            let world = foundation::string::from_str("world");
            let replace: unsafe extern "C" fn(Id, Sel, NSRange, Id) =
                std::mem::transmute(objc::msg::entry());
            replace(
                storage,
                objc::sel::get("replaceCharactersInRange:withString:"),
                NSRange {
                    location: 0,
                    length: 5,
                },
                world,
            );
            objc::arc::release(world);

            let view_str = string(view, objc::sel::get("string"));
            assert_eq!(foundation::string::bytes(view_str), b"world");
            weak
        };
        objc::arc::pool_pop(pool);

        objc::arc::release(view);
        assert!(
            objc::arc::weak_address(storage_weak).is_null(),
            "text storage must be released when its owning text view deallocates"
        );
        // SAFETY: destroy test weak slot.
        unsafe {
            objc::arc::destroy_weak(storage_weak);
            drop(Box::from_raw(storage_weak));
        }
    }

    /// A text field without a delegate must still post
    /// `NSControlTextDidChangeNotification`, and an edit whose selection change
    /// is vetoed by the delegate must not post a selection-change notification.
    #[test]
    fn field_change_posts_without_delegate_and_vetoed_edit_skips_selection_post() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CONTROL_POSTS: AtomicUsize = AtomicUsize::new(0);
        static SELECTION_POSTS: AtomicUsize = AtomicUsize::new(0);

        unsafe extern "C" fn on_control_change(_receiver: Id, _sel: Sel, _note: Id) {
            CONTROL_POSTS.fetch_add(1, Ordering::SeqCst);
        }

        unsafe extern "C" fn on_selection_change(_receiver: Id, _sel: Sel, _note: Id) {
            SELECTION_POSTS.fetch_add(1, Ordering::SeqCst);
        }

        unsafe extern "C" fn veto_selection(
            _receiver: Id,
            _sel: Sel,
            _view: Id,
            old: NSRange,
            _proposed: NSRange,
        ) -> NSRange {
            old
        }

        crate::bootstrap();
        CONTROL_POSTS.store(0, Ordering::SeqCst);
        SELECTION_POSTS.store(0, Ordering::SeqCst);

        let center = foundation::notification::default_center_object();
        let obs_class = corefoundation::base::register(
            c"RosemaryControlChangeAndVetoObserver",
            None,
            size_of::<usize>(),
            false,
        );
        crate::define::methods!(obs_class, {
            "onControlChange:" => on_control_change, c"v24@0:8@16";
            "onSelectionChange:" => on_selection_change, c"v24@0:8@16";
            "textView:willChangeSelectionFromCharacterRange:toCharacterRange:" => veto_selection,
                c"{_NSRange=QQ}56@0:8@16{_NSRange=QQ}24{_NSRange=QQ}40";
        });
        let observer = objc::object::create_instance(obs_class, 0);

        let field_class = objc::class::lookup(c"NSTextField").expect("NSTextField");
        let text_field = objc::object::create_instance(field_class, 0);
        let control_name = foundation::string::from_str(CONTROL_DID_CHANGE);
        // SAFETY: valid ObjC methods on `NSNotificationCenter` and `NSTextField`.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("onControlChange:"),
                control_name,
                text_field,
            );
            field_text_did_change(
                text_field,
                objc::sel::get("textDidChange:"),
                std::ptr::null_mut(),
            );
        }
        assert_eq!(
            CONTROL_POSTS.load(Ordering::SeqCst),
            1,
            "control change notification must fire even when field has no delegate"
        );

        let tv_class = objc::class::lookup(c"NSTextView").expect("NSTextView");
        let tv = objc::object::create_instance(tv_class, 0);
        let sel_name = foundation::string::from_str(DID_CHANGE_SELECTION);
        // SAFETY: valid ObjC methods on `NSNotificationCenter` and `NSTextView`.
        unsafe {
            let add: unsafe extern "C" fn(Id, Sel, Id, Sel, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            add(
                center,
                objc::sel::get("addObserver:selector:name:object:"),
                observer,
                objc::sel::get("onSelectionChange:"),
                sel_name,
                tv,
            );
            set_delegate(tv, objc::sel::get("setDelegate:"), observer);
            let hello = foundation::string::from_str("hi");
            set_string(tv, objc::sel::get("setString:"), hello);
            objc::arc::release(hello);
        }
        assert_eq!(
            SELECTION_POSTS.load(Ordering::SeqCst),
            0,
            "vetoed selection change during edit must not post DidChangeSelection"
        );

        // SAFETY: cleanup observers and test objects.
        unsafe {
            let remove: unsafe extern "C" fn(Id, Sel, Id) = std::mem::transmute(objc::msg::entry());
            remove(center, objc::sel::get("removeObserver:"), observer);
            objc::arc::release(observer);
            objc::arc::release(text_field);
            objc::arc::release(tv);
            objc::arc::release(control_name);
            objc::arc::release(sel_name);
        }
    }

    /// Direct edits to a field editor's `textStorage` must propagate to its
    /// owning `NSTextField` and survive refocusing via `editing_responder`,
    /// while shifting or invalidating active IME marked ranges accurately.
    #[test]
    fn direct_field_editor_storage_edits_and_marked_range_sync_cleanly() {
        crate::bootstrap();
        let field_class = objc::class::lookup(c"NSTextField").expect("NSTextField");
        let text_field = objc::object::create_instance(field_class, 0);
        let win_class = objc::class::lookup(c"NSWindow").expect("NSWindow");
        let win = objc::object::create_instance(win_class, 0);

        let pool = objc::arc::pool_push();
        // SAFETY: valid ObjC methods on `NSTextField`, `NSTextView`, and `NSTextStorage`.
        unsafe {
            let initial = foundation::string::from_str("abc");
            field_set_string_value(text_field, objc::sel::get("setStringValue:"), initial);
            objc::arc::release(initial);

            let editor = editing_responder(win, text_field);
            assert_ne!(editor, text_field);
            let storage = text_storage(editor, objc::sel::get("textStorage"));

            // Put an active IME marked composition on "bc" (1..3) with caret at
            // 2, then prepend "ZZ" directly in `textStorage` -> both marked
            // range (3..5) and caret (4..4) shift together.
            with_contents(editor, |state| {
                state.marked = Some(NSRange {
                    location: 1,
                    length: 2,
                });
                state.selected = NSRange {
                    location: 2,
                    length: 0,
                };
            });
            let prefix = foundation::string::from_str("ZZ");
            let replace: unsafe extern "C" fn(Id, Sel, NSRange, Id) =
                std::mem::transmute(objc::msg::entry());
            replace(
                storage,
                objc::sel::get("replaceCharactersInRange:withString:"),
                NSRange {
                    location: 0,
                    length: 0,
                },
                prefix,
            );
            objc::arc::release(prefix);

            // Reading `field_text` / `[field stringValue]` must immediately
            // reflect "ZZabc", and refocusing via `editing_responder` must not
            // overwrite it.
            assert_eq!(field_text(text_field), "ZZabc");
            let sv = field_string_value(text_field, objc::sel::get("stringValue"));
            assert_eq!(foundation::string::bytes(sv), b"ZZabc");
            assert_eq!(
                marked_range(editor, objc::sel::get("markedRange")),
                NSRange {
                    location: 3,
                    length: 2
                }
            );
            assert_eq!(
                selected_range(editor, objc::sel::get("selectedRange")),
                NSRange {
                    location: 4,
                    length: 0
                }
            );
            let _ = editing_responder(win, text_field);
            let storage_str: Id = objc::msg_send!(storage, objc::sel::get("string"); Id);
            assert_eq!(foundation::string::bytes(storage_str), b"ZZabc");

            // Deleting the marked repeated character in "aa" ({0, 1}) must
            // invalidate the marked range rather than confusing it with {1, 1}.
            let aa = foundation::string::from_str("aa");
            set_string(editor, objc::sel::get("setString:"), aa);
            objc::arc::release(aa);
            with_contents(editor, |state| {
                state.marked = Some(NSRange {
                    location: 0,
                    length: 1,
                });
            });
            let empty = foundation::string::from_str("");
            replace(
                storage,
                objc::sel::get("replaceCharactersInRange:withString:"),
                NSRange {
                    location: 0,
                    length: 1,
                },
                empty,
            );
            assert_eq!(
                has_marked_text(editor, objc::sel::get("hasMarkedText")),
                0,
                "deleting the marked first 'a' of 'aa' must clear marked text"
            );

            // Clearing the storage must invalidate any active marked range so
            // `hasMarkedText` returns 0.
            with_contents(editor, |state| {
                state.marked = Some(NSRange {
                    location: 0,
                    length: 1,
                });
            });
            replace(
                storage,
                objc::sel::get("replaceCharactersInRange:withString:"),
                NSRange {
                    location: 0,
                    length: 1,
                },
                empty,
            );
            objc::arc::release(empty);
            assert_eq!(has_marked_text(editor, objc::sel::get("hasMarkedText")), 0);
        }
        objc::arc::pool_pop(pool);

        objc::arc::release(text_field);
        objc::arc::release(win);
    }
}
