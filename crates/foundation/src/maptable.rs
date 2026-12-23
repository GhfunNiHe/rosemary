//! The C interface to `NSMapTable`: a table whose keys and values are any
//! pointer-sized things, hashed, compared and retained by callbacks the caller
//! supplies.

// The C spellings are the interface.
#![allow(non_snake_case)]

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Mutex, OnceLock};

use objc::class::Class;
use objc::object::Id;

use crate::define::{class_methods, methods};

type Table = *const c_void;

/// `NSMapTableKeyCallBacks`. A null callback means the pointer itself: its
/// address hashes and compares, and nothing is retained.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct KeyCallBacks {
    hash: Option<unsafe extern "C" fn(Table, *const c_void) -> usize>,
    is_equal: Option<unsafe extern "C" fn(Table, *const c_void, *const c_void) -> u8>,
    retain: Option<unsafe extern "C" fn(Table, *const c_void)>,
    release: Option<unsafe extern "C" fn(Table, *mut c_void)>,
    describe: Option<unsafe extern "C" fn(Table, *const c_void) -> Id>,
    not_a_key_marker: *const c_void,
}

/// `NSMapTableValueCallBacks`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ValueCallBacks {
    retain: Option<unsafe extern "C" fn(Table, *const c_void)>,
    release: Option<unsafe extern "C" fn(Table, *mut c_void)>,
    describe: Option<unsafe extern "C" fn(Table, *const c_void) -> Id>,
}

struct MapTable {
    keys: KeyCallBacks,
    values: ValueCallBacks,
    /// `(key, value)` pairs by the key's hash.
    buckets: Mutex<HashMap<usize, Vec<(usize, usize)>>>,
}

// SAFETY: the callbacks are plain function pointers, and the entries are
// addresses this table does not dereference itself.
unsafe impl Send for MapTable {}
unsafe impl Sync for MapTable {}

impl MapTable {
    // The callbacks are the caller's code, so each is entered as Darwin code.

    fn hash(&self, table: Table, key: usize) -> usize {
        match self.keys.hash {
            // SAFETY: the caller's own callback, given what it was written for.
            Some(hash) => darwin::call_as_darwin!(unsafe { hash(table, key as *const c_void) }),
            None => key,
        }
    }

    fn equal(&self, table: Table, a: usize, b: usize) -> bool {
        match self.keys.is_equal {
            // SAFETY: as above.
            Some(equal) => darwin::call_as_darwin!(unsafe {
                equal(table, a as *const c_void, b as *const c_void) != 0
            }),
            None => a == b,
        }
    }

    fn retain(&self, table: Table, key: usize, value: usize) {
        // SAFETY: as above.
        darwin::call_as_darwin!(unsafe {
            if let Some(retain) = self.keys.retain {
                retain(table, key as *const c_void);
            }
            if let Some(retain) = self.values.retain {
                retain(table, value as *const c_void);
            }
        })
    }

    fn release(&self, table: Table, key: Option<usize>, value: Option<usize>) {
        // SAFETY: as above.
        darwin::call_as_darwin!(unsafe {
            if let (Some(release), Some(key)) = (self.keys.release, key) {
                release(table, key as *mut c_void);
            }
            if let (Some(release), Some(value)) = (self.values.release, value) {
                release(table, value as *mut c_void);
            }
        })
    }

    /// The entry whose key equals `key`, as `(hash, stored key, value)`.
    ///
    /// The bucket is copied out before any comparison, so a callback that
    /// reaches this table again does not find it locked.
    fn find(&self, table: Table, key: usize) -> (usize, Option<(usize, usize)>) {
        let hash = self.hash(table, key);
        let candidates = self
            .buckets
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&hash)
            .cloned()
            .unwrap_or_default();
        let found = candidates
            .into_iter()
            .find(|(stored, _)| self.equal(table, *stored, key));
        (hash, found)
    }

    fn replace(&self, hash: usize, key: usize, entry: Option<(usize, usize)>) {
        let mut buckets = self.buckets.lock().unwrap_or_else(|e| e.into_inner());
        let bucket = buckets.entry(hash).or_default();
        bucket.retain(|(stored, _)| *stored != key);
        if let Some(entry) = entry {
            bucket.push(entry);
        }
        if bucket.is_empty() {
            buckets.remove(&hash);
        }
    }
}

fn class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        objc::class::ptr(crate::boxed::register::<MapTable>(
            c"NSConcreteMapTable",
            None,
        )) as usize
    });
    // SAFETY: a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// # Safety
///
/// `table` must be null or an object this runtime allocated.
unsafe fn table_of<'a>(table: Table) -> Option<&'a MapTable> {
    unsafe { crate::boxed::contents::<MapTable>(table as Id, class()) }.map(|t| &*t)
}

//
// `NSMapTable`, the Objective-C spelling
//

/// `NSPointerFunctionsOptions`, as far as a table of objects is concerned.
pub(crate) mod option {
    /// No retention at all; the address is the entry.
    pub const OPAQUE: usize = 2;
    /// A zeroing weak reference.
    pub const WEAK: usize = 5;
    /// `NSPointerFunctionsZeroingWeakMemory`, the deprecated spelling.
    pub const ZEROING_WEAK: usize = 1;
    /// Equality and hashing by address rather than by `-isEqual:`/`-hash`.
    pub const OBJECT_POINTER_PERSONALITY: usize = 2 << 8;
    pub const OPAQUE_PERSONALITY: usize = 1 << 8;
    pub const INTEGER_PERSONALITY: usize = 5 << 8;
    pub const PERSONALITY_MASK: usize = 0xff << 8;
    /// The member is `-copy`ed on the way in.
    pub const COPY_IN: usize = 1 << 16;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Memory {
    Strong,
    Weak,
    Copy,
    Opaque,
}

/// Pointer identity and ownership are independent for object references.
#[derive(Clone, Copy)]
pub(crate) struct Policy {
    pointer: bool,
    memory: Memory,
}

impl Policy {
    pub(crate) const STRONG: Policy = Policy {
        pointer: false,
        memory: Memory::Strong,
    };
    pub(crate) const WEAK: Policy = Policy {
        pointer: false,
        memory: Memory::Weak,
    };

    fn parse(options: usize) -> Option<Policy> {
        let memory = match options & !option::PERSONALITY_MASK {
            0 => Memory::Strong,
            option::COPY_IN => Memory::Copy,
            option::WEAK | option::ZEROING_WEAK => Memory::Weak,
            option::OPAQUE => Memory::Opaque,
            _ => return None,
        };
        let pointer = match options & option::PERSONALITY_MASK {
            0 => memory == Memory::Opaque,
            option::OPAQUE_PERSONALITY | option::OBJECT_POINTER_PERSONALITY => true,
            option::INTEGER_PERSONALITY if memory == Memory::Opaque => true,
            _ => return None,
        };
        Some(Policy { pointer, memory })
    }

    pub(crate) fn from_options(options: usize) -> Policy {
        Self::parse(options).unwrap_or_else(|| {
            objc::fail!(
                "NSInvalidArgumentException: unsupported NSPointerFunctionsOptions {options:#x}"
            )
        })
    }

    pub(crate) fn is_opaque(self) -> bool {
        self.memory == Memory::Opaque
    }
}

/// One member of a table: owned, weakly watched, or just an address.
pub(crate) enum Slot {
    Strong(Id),
    Weak(crate::notification::WeakObserver),
    Opaque(Id),
}

impl Slot {
    pub(crate) fn new(policy: Policy, object: Id) -> Slot {
        match policy.memory {
            Memory::Opaque => Slot::Opaque(object),
            Memory::Strong => Slot::Strong(objc::arc::retain(object)),
            Memory::Weak => Slot::Weak(crate::notification::WeakObserver::new(object)),
            Memory::Copy => {
                // SAFETY: -copy returns an owned object.
                let copy = unsafe { send_object(object, "copy") };
                Slot::Strong(copy.filter(|copy| !copy.is_null()).unwrap_or_else(|| {
                    objc::fail!("NSInvalidArgumentException: NSPointerFunctionsCopyIn requires a copyable object")
                }))
            }
        }
    }

    /// The member's address, null once a weak one has deallocated.
    pub(crate) fn address(&self) -> Id {
        match self {
            Slot::Strong(object) | Slot::Opaque(object) => *object,
            Slot::Weak(observer) => observer.address(),
        }
    }

    /// A getter must not put a non-object address in an autorelease pool.
    pub(crate) fn get(&self) -> Id {
        match self {
            Slot::Opaque(address) => *address,
            Slot::Strong(object) => objc::arc::autorelease(objc::arc::retain(*object)),
            Slot::Weak(observer) => objc::arc::autorelease(observer.load()),
        }
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Slot::Strong(object) = self {
            objc::arc::release(*object);
        }
    }
}

/// A nullary message returning an object, or `None` if the receiver cannot
/// answer it.
///
/// # Safety
///
/// `receiver` must be null or a live object, and the selector, if present, must
/// return an object.
unsafe fn send_object(receiver: Id, name: &str) -> Option<Id> {
    let sel = objc::sel::get(name);
    let method = unsafe { objc::object::class_of(receiver) }?.method(sel)?;
    let f: unsafe extern "C" fn(Id, objc::sel::Sel) -> Id =
        unsafe { std::mem::transmute(method.implementation()) };
    Some(unsafe { f(receiver, sel) })
}

/// `-isEqual:` of `a` with `b`, or false where the receiver has no such method.
///
/// # Safety
///
/// As [`send_object`], with one object argument.
unsafe fn send_is_equal(receiver: Id, other: Id) -> bool {
    let sel = objc::sel::get("isEqual:");
    let Some(method) = (unsafe { objc::object::class_of(receiver) }).and_then(|c| c.method(sel))
    else {
        return false;
    };
    let f: unsafe extern "C" fn(Id, objc::sel::Sel, Id) -> u8 =
        unsafe { std::mem::transmute(method.implementation()) };
    unsafe { f(receiver, sel, other) != 0 }
}

/// Whether two members are the same key under `policy`.
pub(crate) fn same(policy: Policy, a: Id, b: Id) -> bool {
    if a == b {
        return true;
    }
    if policy.pointer || a.is_null() || b.is_null() {
        return false;
    }
    // SAFETY: both are live objects this table holds.
    unsafe { send_is_equal(a, b) }
}

/// The state of one `NSMapTable`.
struct Objects {
    keys: Policy,
    values: Policy,
    entries: Vec<(Slot, Slot)>,
}

impl Objects {
    fn new(keys: Policy, values: Policy) -> Objects {
        Objects::with_capacity(keys, values, 0)
    }

    /// A table whose entry vector is sized for `capacity` entries, a hint as
    /// Apple treats it.
    fn with_capacity(keys: Policy, values: Policy, capacity: usize) -> Objects {
        Objects {
            keys,
            values,
            entries: Vec::with_capacity(capacity),
        }
    }

    /// Forget entries whose key or value deallocated under a weak policy.
    fn prune(&mut self) {
        self.entries
            .retain(|(key, value)| !key.address().is_null() && !value.address().is_null());
    }

    fn position(&self, key: Id) -> Option<usize> {
        self.entries
            .iter()
            .position(|(stored, _)| same(self.keys, stored.address(), key))
    }
}

fn objects_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        objc::class::ptr(crate::boxed::register::<Objects>(c"NSMapTable", None)) as usize
    });
    // SAFETY: a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// # Safety
///
/// `table` must be null or an `NSMapTable` this runtime allocated.
unsafe fn objects_of<'a>(table: Id) -> Option<&'a mut Objects> {
    unsafe { crate::boxed::contents::<Objects>(table, objects_class()) }
}

/// A table of the two policies, autoreleased.
fn new_objects(keys: Policy, values: Policy) -> Id {
    objc::arc::autorelease(crate::boxed::make(
        objects_class(),
        Objects::new(keys, values),
    ))
}

unsafe extern "C" fn table_init(receiver: Id, _sel: objc::sel::Sel) -> Id {
    // SAFETY: a newly allocated instance of this class.
    unsafe { crate::boxed::fill(receiver, Objects::new(Policy::STRONG, Policy::STRONG)) };
    receiver
}

unsafe extern "C" fn table_init_with_capacity(
    receiver: Id,
    _sel: objc::sel::Sel,
    keys: usize,
    values: usize,
    capacity: usize,
) -> Id {
    // SAFETY: a newly allocated instance of this class.
    unsafe {
        crate::boxed::fill(
            receiver,
            Objects::with_capacity(
                Policy::from_options(keys),
                Policy::from_options(values),
                capacity,
            ),
        )
    };
    receiver
}

unsafe extern "C" fn table_with_options(
    _class: Id,
    _sel: objc::sel::Sel,
    keys: usize,
    values: usize,
) -> Id {
    new_objects(Policy::from_options(keys), Policy::from_options(values))
}

unsafe extern "C" fn strong_to_strong(_class: Id, _sel: objc::sel::Sel) -> Id {
    new_objects(Policy::STRONG, Policy::STRONG)
}

unsafe extern "C" fn weak_to_strong(_class: Id, _sel: objc::sel::Sel) -> Id {
    new_objects(Policy::WEAK, Policy::STRONG)
}

unsafe extern "C" fn strong_to_weak(_class: Id, _sel: objc::sel::Sel) -> Id {
    new_objects(Policy::STRONG, Policy::WEAK)
}

unsafe extern "C" fn weak_to_weak(_class: Id, _sel: objc::sel::Sel) -> Id {
    new_objects(Policy::WEAK, Policy::WEAK)
}

unsafe extern "C" fn object_for_key(receiver: Id, _sel: objc::sel::Sel, key: Id) -> Id {
    // SAFETY: an `NSMapTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    table.prune();
    table
        .position(key)
        .map_or(std::ptr::null_mut(), |at| table.entries[at].1.get())
}

unsafe extern "C" fn set_object_for_key(receiver: Id, _sel: objc::sel::Sel, value: Id, key: Id) {
    // SAFETY: an `NSMapTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return;
    };
    if key.is_null() || value.is_null() {
        objc::fail!("NSInvalidArgumentException: -[NSMapTable setObject:forKey:]: nil argument");
    }
    table.prune();
    match table.position(key) {
        Some(at) => table.entries[at].1 = Slot::new(table.values, value),
        None => {
            let entry = (Slot::new(table.keys, key), Slot::new(table.values, value));
            table.entries.push(entry);
        }
    }
}

unsafe extern "C" fn remove_object_for_key(receiver: Id, _sel: objc::sel::Sel, key: Id) {
    // SAFETY: an `NSMapTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return;
    };
    table.prune();
    if let Some(at) = table.position(key) {
        table.entries.remove(at);
    }
}

unsafe extern "C" fn remove_all_objects(receiver: Id, _sel: objc::sel::Sel) {
    // SAFETY: an `NSMapTable`.
    if let Some(table) = unsafe { objects_of(receiver) } {
        table.entries.clear();
    }
}

unsafe extern "C" fn count(receiver: Id, _sel: objc::sel::Sel) -> usize {
    // SAFETY: an `NSMapTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return 0;
    };
    table.prune();
    table.entries.len()
}

/// `-dictionaryRepresentation`: a dictionary of the entries, autoreleased.
unsafe extern "C" fn dictionary_representation(receiver: Id, _sel: objc::sel::Sel) -> Id {
    // SAFETY: an `NSMapTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    if table.keys.is_opaque() || table.values.is_opaque() {
        objc::fail!(
            "NSInvalidArgumentException: -[NSMapTable dictionaryRepresentation] requires object keys and values"
        );
    }
    table.prune();
    let pairs: Vec<(
        corefoundation::base::CFTypeRef,
        corefoundation::base::CFTypeRef,
    )> = table
        .entries
        .iter()
        .filter_map(|(key, value)| {
            let (key, value) = (key.address(), value.address());
            (!key.is_null() && !value.is_null()).then_some((
                key as corefoundation::base::CFTypeRef,
                value as corefoundation::base::CFTypeRef,
            ))
        })
        .collect();
    let dictionary = corefoundation::collections::new_dictionary(
        &pairs,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    // SAFETY: a newly created dictionary returned by a non-create getter.
    unsafe { corefoundation::api::CFAutorelease(dictionary) as Id }
}

/// Install `NSMapTable`'s Objective-C interface.
pub(crate) fn install() {
    let class = objects_class();
    methods!(class, {
        "init" => table_init, c"@16@0:8";
        "initWithKeyOptions:valueOptions:capacity:" => table_init_with_capacity, c"@40@0:8Q16Q24Q32";
        "objectForKey:" => object_for_key, c"@24@0:8@16";
        "setObject:forKey:" => set_object_for_key, c"v32@0:8@16@24";
        "removeObjectForKey:" => remove_object_for_key, c"v24@0:8@16";
        "removeAllObjects" => remove_all_objects, c"v16@0:8";
        "count" => count, c"Q16@0:8";
        "dictionaryRepresentation" => dictionary_representation, c"@16@0:8"
    });
    class_methods!(class, {
        "mapTableWithKeyOptions:valueOptions:" => table_with_options, c"@40@0:8Q16Q24";
        "strongToStrongObjectsMapTable" => strong_to_strong, c"@16@0:8";
        "weakToStrongObjectsMapTable" => weak_to_strong, c"@16@0:8";
        "strongToWeakObjectsMapTable" => strong_to_weak, c"@16@0:8";
        "weakToWeakObjectsMapTable" => weak_to_weak, c"@16@0:8"
    });
}

/// `NSMapTable *NSCreateMapTable(NSMapTableKeyCallBacks, NSMapTableValueCallBacks,
/// NSUInteger capacity)`, owned by the caller.
unsafe extern "C" fn NSCreateMapTable(
    keys: KeyCallBacks,
    values: ValueCallBacks,
    capacity: usize,
) -> Id {
    crate::boxed::make(
        class(),
        MapTable {
            keys,
            values,
            buckets: Mutex::new(HashMap::with_capacity(capacity)),
        },
    )
}

/// `void NSFreeMapTable(NSMapTable *)`: every entry released, then the table.
unsafe extern "C" fn NSFreeMapTable(table: Table) {
    // SAFETY: a table or null.
    let Some(map) = (unsafe { table_of(table) }) else {
        return;
    };
    let entries: Vec<(usize, usize)> =
        std::mem::take(&mut *map.buckets.lock().unwrap_or_else(|e| e.into_inner()))
            .into_values()
            .flatten()
            .collect();
    for (key, value) in entries {
        map.release(table, Some(key), Some(value));
    }
    objc::arc::release(table as Id);
}

/// `void *NSMapGet(NSMapTable *, const void *key)`: the value, or null.
unsafe extern "C" fn NSMapGet(table: Table, key: *const c_void) -> *const c_void {
    // SAFETY: a table or null.
    let Some(map) = (unsafe { table_of(table) }) else {
        return std::ptr::null();
    };
    map.find(table, key as usize)
        .1
        .map_or(std::ptr::null(), |(_, value)| value as *const c_void)
}

/// `void NSMapInsert(NSMapTable *, const void *key, const void *value)`.
///
/// A key already present keeps its stored key and takes the new value, the
/// old value released.
unsafe extern "C" fn NSMapInsert(table: Table, key: *const c_void, value: *const c_void) {
    // SAFETY: a table or null.
    let Some(map) = (unsafe { table_of(table) }) else {
        return;
    };
    let (key, value) = (key as usize, value as usize);
    if key == map.keys.not_a_key_marker as usize {
        objc::fail!("NSInvalidArgumentException: NSMapInsert: attempt to insert notAKeyMarker");
    }
    match map.find(table, key) {
        (hash, Some((stored, old))) => {
            map.retain(table, stored, value);
            // The stored key was retained once for this entry and still is.
            map.release(table, Some(stored), Some(old));
            map.replace(hash, stored, Some((stored, value)));
        }
        (hash, None) => {
            map.retain(table, key, value);
            map.replace(hash, key, Some((key, value)));
        }
    }
}

/// `void NSMapRemove(NSMapTable *, const void *key)`.
unsafe extern "C" fn NSMapRemove(table: Table, key: *const c_void) {
    // SAFETY: a table or null.
    let Some(map) = (unsafe { table_of(table) }) else {
        return;
    };
    if let (hash, Some((stored, value))) = map.find(table, key as usize) {
        map.replace(hash, stored, None);
        map.release(table, Some(stored), Some(value));
    }
}

exports::exports! {
    functions {
        "NSCreateMapTable" => NSCreateMapTable,
        "NSFreeMapTable" => NSFreeMapTable,
        "NSMapGet" => NSMapGet,
        "NSMapInsert" => NSMapInsert,
        "NSMapRemove" => NSMapRemove,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POINTERS: KeyCallBacks = KeyCallBacks {
        hash: None,
        is_equal: None,
        retain: None,
        release: None,
        describe: None,
        not_a_key_marker: std::ptr::null(),
    };
    const VALUES: ValueCallBacks = ValueCallBacks {
        retain: None,
        release: None,
        describe: None,
    };

    #[test]
    fn a_pointer_table_inserts_replaces_and_removes() {
        crate::bootstrap();
        // SAFETY: plain pointer callbacks and a table this test owns.
        unsafe {
            let table = NSCreateMapTable(POINTERS, VALUES, 0) as Table;
            let key = 0x10 as *const c_void;
            assert!(NSMapGet(table, key).is_null());
            NSMapInsert(table, key, 0x20 as *const c_void);
            NSMapInsert(table, key, 0x30 as *const c_void);
            assert_eq!(NSMapGet(table, key) as usize, 0x30);
            NSMapRemove(table, key);
            assert!(NSMapGet(table, key).is_null());
            NSFreeMapTable(table);
        }
    }

    fn class() -> Id {
        objc::class::ptr(objects_class()) as Id
    }

    fn text(value: &str) -> Id {
        crate::string::from_str(value)
    }

    #[test]
    fn unsupported_pointer_options_do_not_fall_back_to_strong_objects() {
        const MALLOC_MEMORY: usize = 3;
        const MACH_VM_MEMORY: usize = 4;
        const STRUCT_PERSONALITY: usize = 4 << 8;
        for options in [
            MALLOC_MEMORY,
            MACH_VM_MEMORY,
            option::OPAQUE | option::COPY_IN,
            option::WEAK | option::COPY_IN,
            option::OPAQUE | STRUCT_PERSONALITY,
            option::INTEGER_PERSONALITY,
            1 << 17,
        ] {
            assert!(Policy::parse(options).is_none(), "{options:#x}");
        }
    }

    #[test]
    fn opaque_keys_and_values_never_enter_arc() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let mut token = 42usize;
        let key = (&raw mut token).cast();
        let first = 0x10 as Id;
        let second = 0x20 as Id;
        // SAFETY: all non-object addresses have opaque memory policies.
        unsafe {
            let table = table_init_with_capacity(
                objc::object::create_instance(objects_class(), 0),
                objc::sel::get("initWithKeyOptions:valueOptions:capacity:"),
                option::OPAQUE | option::OPAQUE_PERSONALITY,
                option::OPAQUE | option::INTEGER_PERSONALITY,
                1,
            );
            let put = objc::sel::get("setObject:forKey:");
            let get = objc::sel::get("objectForKey:");
            set_object_for_key(table, put, first, key);
            assert_eq!(object_for_key(table, get, key), first);
            assert!(object_for_key(table, get, first).is_null());
            set_object_for_key(table, put, second, key);
            assert_eq!(object_for_key(table, get, key), second);
            remove_object_for_key(table, objc::sel::get("removeObjectForKey:"), key);
            assert!(object_for_key(table, get, key).is_null());
            set_object_for_key(table, put, first, key);
            objc::arc::release(table);
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn an_object_table_stores_replaces_and_removes() {
        crate::bootstrap();
        // SAFETY: the class is registered by `install`, and each prototype is the
        // one its selector declares.
        unsafe {
            let table = table_with_options(
                class(),
                objc::sel::get("mapTableWithKeyOptions:valueOptions:"),
                0,
                0,
            );
            let (key, other) = (text("key"), text("other"));
            assert_eq!(count(table, objc::sel::get("count")), 0);
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("first"),
                key,
            );
            assert_eq!(count(table, objc::sel::get("count")), 1);
            assert_eq!(
                crate::string::bytes(object_for_key(table, objc::sel::get("objectForKey:"), key)),
                b"first"
            );
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("second"),
                key,
            );
            assert_eq!(count(table, objc::sel::get("count")), 1);
            assert_eq!(
                crate::string::bytes(object_for_key(table, objc::sel::get("objectForKey:"), key)),
                b"second"
            );
            assert!(object_for_key(table, objc::sel::get("objectForKey:"), other).is_null());
            remove_object_for_key(table, objc::sel::get("removeObjectForKey:"), key);
            assert_eq!(count(table, objc::sel::get("count")), 0);
            set_object_for_key(table, objc::sel::get("setObject:forKey:"), other, key);
            remove_all_objects(table, objc::sel::get("removeAllObjects"));
            assert_eq!(count(table, objc::sel::get("count")), 0);
        }
    }

    #[test]
    fn a_pointer_personality_table_compares_addresses() {
        crate::bootstrap();
        // SAFETY: as above.
        unsafe {
            let table = table_with_options(
                class(),
                objc::sel::get("mapTableWithKeyOptions:valueOptions:"),
                option::OBJECT_POINTER_PERSONALITY,
                0,
            );
            let key = text("key");
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("value"),
                key,
            );
            assert!(
                !object_for_key(table, objc::sel::get("objectForKey:"), key).is_null(),
                "the same address is the same key"
            );
            assert!(
                object_for_key(table, objc::sel::get("objectForKey:"), text("key")).is_null(),
                "an equal string at another address is another key"
            );
        }
    }

    #[test]
    fn a_dictionary_representation_holds_each_entry() {
        crate::bootstrap();
        // SAFETY: as above.
        unsafe {
            let table = table_with_options(
                class(),
                objc::sel::get("mapTableWithKeyOptions:valueOptions:"),
                0,
                0,
            );
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("one"),
                text("a"),
            );
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("two"),
                text("b"),
            );
            let dictionary =
                dictionary_representation(table, objc::sel::get("dictionaryRepresentation"));
            assert_eq!(
                corefoundation::api::CFDictionaryGetCount(dictionary as _),
                2
            );
        }
    }

    #[test]
    fn a_weak_key_is_forgotten_when_it_deallocates() {
        crate::bootstrap();
        // SAFETY: an object this test owns, and the table's own methods.
        unsafe {
            let table = table_with_options(
                class(),
                objc::sel::get("mapTableWithKeyOptions:valueOptions:"),
                option::WEAK,
                0,
            );
            let key = text("weak-key");
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("value"),
                key,
            );
            assert_eq!(count(table, objc::sel::get("count")), 1);
            objc::arc::release(key);
            assert_eq!(count(table, objc::sel::get("count")), 0);
        }
    }

    #[test]
    fn alloc_init_with_key_options_sets_the_key_policy() {
        crate::bootstrap();
        // SAFETY: a newly allocated instance of this class and its own methods.
        unsafe {
            let instance = objc::object::create_instance(objects_class(), 0);
            let table = table_init_with_capacity(
                instance,
                objc::sel::get("initWithKeyOptions:valueOptions:capacity:"),
                option::WEAK,
                0,
                4,
            );
            let key = text("weak-key");
            set_object_for_key(
                table,
                objc::sel::get("setObject:forKey:"),
                text("value"),
                key,
            );
            assert_eq!(count(table, objc::sel::get("count")), 1);
            objc::arc::release(key);
            assert_eq!(count(table, objc::sel::get("count")), 0);
            objc::arc::release(instance);
        }
    }
}
