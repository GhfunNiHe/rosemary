use std::sync::{Arc, OnceLock};

use hashbrown::HashTable;

use objc::class::Class;

use crate::base::{CFIndex, CFTypeRef};
use crate::boxed::{contents, make};
use crate::callbacks::Policy;

pub type CFDictionaryRef = CFTypeRef;

/// Register a class whose instances hold a `T`; see [`crate::boxed`].
///
/// `superclass` is the abstract Foundation class the guest binds and asks
/// `isKindOfClass:` about; it is what carries the CoreFoundation type.
fn register<T: 'static>(
    name: &'static std::ffi::CStr,
    superclass: &'static Class,
) -> &'static Class {
    crate::base::note_type_class(superclass);
    crate::boxed::register::<T>(name, Some(superclass), false)
}

//

pub struct ArrayContents {
    pub values: Vec<CFTypeRef>,
    pub policy: Policy,
    /// Whether the object was created mutable.
    ///
    /// Not a class distinction, because `__NSCFArray` has to descend from
    /// `NSMutableArray` for a guest's `isKindOfClass:` to work either way. So it
    /// is a field, and a mutation of an immutable array is refused *by name*
    /// rather than quietly allowed - which is what Apple's raise amounts to.
    pub mutable: bool,
    /// Find-result pointers stay valid even after the source array is released.
    pub(crate) storage: Arc<[crate::api::CFRange]>,
}

impl Drop for ArrayContents {
    fn drop(&mut self) {
        for value in self.values.drain(..) {
            self.policy.release(value);
        }
    }
}

pub fn array_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        // Literal arrays also report the type of NSArray, without inheriting mutation.
        let base = crate::base::abstract_class(c"NSArray", None);
        crate::base::note_type_class(base);
        let mutable = crate::base::abstract_class(c"NSMutableArray", Some(base));
        objc::class::ptr(crate::boxed::register::<ArrayContents>(
            c"__NSCFArray",
            Some(mutable),
            false,
        )) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

/// Build an array from `values`, retaining each as `policy` says.
pub fn new_array(values: &[CFTypeRef], policy: Policy, mutable: bool) -> CFTypeRef {
    let values: Vec<CFTypeRef> = values.iter().map(|v| policy.retain(*v)).collect();
    make(
        array_class(),
        ArrayContents {
            values,
            policy,
            mutable,
            storage: Arc::from([]),
        },
    )
}

/// Build an immutable array of pointers to `ranges`, which it keeps alive.
///
/// The elements are not objects: they are addresses of the `CFRange`s copied
/// into the array's own storage, which is what
/// `CFStringCreateArrayWithFindResults` documents and what its caller reads
/// with `CFArrayGetValueAtIndex`. The null policy is what stops the array
/// trying to retain, release or compare them as objects.
pub fn new_range_array(ranges: &[crate::api::CFRange]) -> CFTypeRef {
    let storage: Arc<[crate::api::CFRange]> = Arc::from(ranges);
    let values: Vec<CFTypeRef> = storage
        .iter()
        .map(|range| range as *const crate::api::CFRange as CFTypeRef)
        .collect();
    make(
        array_class(),
        ArrayContents {
            values,
            policy: Policy::NONE,
            mutable: false,
            storage,
        },
    )
}

/// Copy values and their backing without treating raw pointers as objects.
///
/// # Safety
///
/// `object` must be null or a live array.
pub unsafe fn copy_array(object: CFTypeRef, mutable: bool) -> CFTypeRef {
    let snapshot = if let Some(a) =
        unsafe { crate::boxed::contents_ref::<ArrayContents>(object, array_class()) }
    {
        (a.values.clone(), a.policy, Arc::clone(&a.storage))
    } else if let Some(a) = unsafe { array_view(object) } {
        (a.values.to_vec(), a.policy, Arc::from([]))
    } else {
        return std::ptr::null();
    };
    let (values, policy, storage) = snapshot;
    let values = values.into_iter().map(|v| policy.retain(v)).collect();
    make(
        array_class(),
        ArrayContents {
            values,
            policy,
            mutable,
            storage,
        },
    )
}

/// # Safety
///
/// As [`contents`].
pub unsafe fn array<'a>(object: CFTypeRef) -> Option<&'a mut ArrayContents> {
    match unsafe { contents(object, array_class()) } {
        None => unsafe { crate::literal::array(object) },
        found => found,
    }
}

/// Clang's `__objc_arrayobj` points into `__objc_arraydata` in the same image.
#[repr(C)]
pub struct ConstantArray {
    pub isa: *const Class,
    pub count: usize,
    pub objects: *const CFTypeRef,
}

pub struct ArrayView<'a> {
    pub values: &'a [CFTypeRef],
    pub policy: Policy,
}

/// Borrow a heap or image-backed array without taking ownership of its elements.
///
/// # Safety
///
/// `object` must be null or a live object. Its storage must remain valid and
/// unmodified for `'a`.
pub unsafe fn array_view<'a>(object: CFTypeRef) -> Option<ArrayView<'a>> {
    if let Some(array) =
        unsafe { crate::boxed::contents_ref::<ArrayContents>(object, array_class()) }
    {
        return Some(ArrayView {
            values: &array.values,
            policy: array.policy,
        });
    }
    if unsafe { crate::base::class_of(object) }?.name_str() != "NSConstantArray" {
        return None;
    }
    // SAFETY: the image supplies exactly `count` pointers for a nonempty literal.
    let array = unsafe { &*object.cast::<ConstantArray>() };
    let values = if array.count == 0 {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(array.objects, array.count) }
    };
    Some(ArrayView {
        values,
        policy: Policy::from_type_callbacks(),
    })
}

//

/// Where each member of a set or key of a dictionary sits in its storage,
/// found by hash so a lookup asks the equal callback - often an `-isEqual:`
/// send - only of members that hash alike.
///
/// Positions follow the storage's: removal swaps the last entry into the hole,
/// so enumeration order is insertion order until something is removed. Apple
/// promises no order at all.
#[derive(Default)]
struct HashIndex {
    table: HashTable<usize>,
    /// The mixed hash of the entry at each position, so the table can grow
    /// and an entry move without calling back into guest code.
    hashes: Vec<u64>,
}

impl HashIndex {
    /// Spread a `-hash`, which is often a small integer or an aligned pointer,
    /// over all 64 bits; the table takes its bucket from the low bits and its
    /// probe tag from the high ones. This is splitmix64's finalizer.
    fn mix(hash: usize) -> u64 {
        const MULTIPLIER_1: u64 = 0xbf58_476d_1ce4_e5b9;
        const MULTIPLIER_2: u64 = 0x94d0_49bb_1331_11eb;
        let mut h = hash as u64;
        h = (h ^ (h >> 30)).wrapping_mul(MULTIPLIER_1);
        h = (h ^ (h >> 27)).wrapping_mul(MULTIPLIER_2);
        h ^ (h >> 31)
    }

    /// The position whose entry `is_match` accepts, among those of `hash`.
    fn find(&self, hash: u64, mut is_match: impl FnMut(usize) -> bool) -> Option<usize> {
        self.table
            .find(hash, |&at| self.hashes[at] == hash && is_match(at))
            .copied()
    }

    /// Record an entry just pushed onto the end of the storage.
    fn push(&mut self, hash: u64) {
        let at = self.hashes.len();
        self.hashes.push(hash);
        let hashes = &self.hashes;
        self.table.insert_unique(hash, at, |&i| hashes[i]);
    }

    /// Forget the entry at `at`, the storage having done `swap_remove(at)`.
    fn swap_remove(&mut self, at: usize) {
        let last = self.hashes.len() - 1;
        match self.table.find_entry(self.hashes[at], |&i| i == at) {
            Ok(entry) => drop(entry.remove()),
            Err(_) => unreachable!("every position is indexed"),
        }
        if at != last {
            let moved = self.table.find_mut(self.hashes[last], |&i| i == last);
            *moved.expect("every position is indexed") = at;
        }
        self.hashes.swap_remove(at);
    }

    fn clear(&mut self) {
        self.table.clear();
        self.hashes.clear();
    }
}

pub struct SetContents {
    values: Vec<CFTypeRef>,
    index: HashIndex,
    pub policy: Policy,
}

impl Drop for SetContents {
    fn drop(&mut self) {
        for value in self.values.drain(..) {
            self.policy.release(value);
        }
    }
}

impl SetContents {
    pub fn new(policy: Policy) -> SetContents {
        SetContents {
            values: Vec::new(),
            index: HashIndex::default(),
            policy,
        }
    }

    pub fn values(&self) -> &[CFTypeRef] {
        &self.values
    }

    pub fn len(&self) -> usize {
        self.values.len()
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    fn find(&self, value: CFTypeRef, hash: u64) -> Option<usize> {
        let policy = self.policy;
        self.index
            .find(hash, |at| policy.equal(self.values[at], value))
    }

    /// The member equal to `value`.
    pub fn member(&self, value: CFTypeRef) -> Option<CFTypeRef> {
        let hash = HashIndex::mix(self.policy.hash(value));
        self.find(value, hash).map(|at| self.values[at])
    }

    pub fn contains(&self, value: CFTypeRef) -> bool {
        self.member(value).is_some()
    }

    /// Add `value`, retained, unless an equal member is already present.
    /// Whether it was added.
    pub fn insert(&mut self, value: CFTypeRef) -> bool {
        let hash = HashIndex::mix(self.policy.hash(value));
        if self.find(value, hash).is_some() {
            return false;
        }
        let value = self.policy.retain(value);
        self.values.push(value);
        self.index.push(hash);
        true
    }

    /// Take out the member equal to `value`. The caller owns the reference
    /// the set held.
    pub fn remove(&mut self, value: CFTypeRef) -> Option<CFTypeRef> {
        let hash = HashIndex::mix(self.policy.hash(value));
        let at = self.find(value, hash)?;
        self.index.swap_remove(at);
        Some(self.values.swap_remove(at))
    }

    /// Take out every member. The caller owns the references the set held.
    pub fn take_all(&mut self) -> Vec<CFTypeRef> {
        self.index.clear();
        std::mem::take(&mut self.values)
    }
}

/// A bag entry: one held reference and how many times the caller added it.
struct BagEntry {
    value: CFTypeRef,
    count: usize,
}

/// A multiset with one retained representative per distinct value. Equal
/// insertions only increase its count; equality is defined by the callbacks.
pub struct BagContents {
    entries: Vec<BagEntry>,
    index: HashIndex,
    pub policy: Policy,
}

impl Drop for BagContents {
    fn drop(&mut self) {
        let policy = self.policy;
        for value in self.take_all() {
            policy.release(value);
        }
    }
}

impl BagContents {
    pub fn new(policy: Policy) -> Self {
        Self {
            entries: Vec::new(),
            index: HashIndex::default(),
            policy,
        }
    }

    /// The number of *distinct* values, not the sum of their counts.
    pub fn distinct_len(&self) -> usize {
        self.entries.len()
    }

    /// The total number of occurrences.
    pub fn len(&self) -> usize {
        self.entries.iter().map(|entry| entry.count).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn count_of(&self, value: CFTypeRef) -> usize {
        let hash = HashIndex::mix(self.policy.hash(value));
        self.find(value, hash)
            .map_or(0, |at| self.entries[at].count)
    }

    fn find(&self, value: CFTypeRef, hash: u64) -> Option<usize> {
        let policy = self.policy;
        self.index
            .find(hash, |at| policy.equal(self.entries[at].value, value))
    }

    /// The member equal to `value`, or null.
    pub fn member(&self, value: CFTypeRef) -> CFTypeRef {
        let hash = HashIndex::mix(self.policy.hash(value));
        self.find(value, hash)
            .map_or(std::ptr::null(), |at| self.entries[at].value)
    }

    pub fn contains(&self, value: CFTypeRef) -> bool {
        !self.member(value).is_null()
    }

    /// Add an occurrence, retaining `value` only if no equal member is present.
    pub fn insert(&mut self, value: CFTypeRef) {
        let hash = HashIndex::mix(self.policy.hash(value));
        if let Some(at) = self.find(value, hash) {
            self.entries[at].count += 1;
        } else {
            let value = self.policy.retain(value);
            self.entries.push(BagEntry { value, count: 1 });
            self.index.push(hash);
        }
    }

    /// Remove one occurrence, returning the held reference only for the last.
    pub fn remove(&mut self, value: CFTypeRef) -> Option<CFTypeRef> {
        let hash = HashIndex::mix(self.policy.hash(value));
        let at = self.find(value, hash)?;
        if self.entries[at].count > 1 {
            self.entries[at].count -= 1;
            return None;
        }
        self.index.swap_remove(at);
        Some(self.entries.swap_remove(at).value)
    }

    /// Remove every occurrence of `value`, returning its one held reference.
    pub fn remove_all_of(&mut self, value: CFTypeRef) -> Option<CFTypeRef> {
        let hash = HashIndex::mix(self.policy.hash(value));
        let at = self.find(value, hash)?;
        self.index.swap_remove(at);
        Some(self.entries.swap_remove(at).value)
    }

    /// Remove all entries, returning one owned reference per distinct value.
    pub fn take_all(&mut self) -> Vec<CFTypeRef> {
        self.index.clear();
        self.entries.drain(..).map(|entry| entry.value).collect()
    }

    /// Each value, once per occurrence, in storage order.
    pub fn values(&self) -> Vec<CFTypeRef> {
        self.entries
            .iter()
            .flat_map(|entry| std::iter::repeat_n(entry.value, entry.count))
            .collect()
    }
}

pub fn bag_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        objc::class::ptr(register::<BagContents>(
            c"__NSCFBag",
            crate::base::mutable_pair(c"NSBag", c"NSMutableBag"),
        )) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

/// Build an empty bag with `policy`.
pub fn new_bag(policy: Policy) -> CFTypeRef {
    make(bag_class(), BagContents::new(policy))
}

/// # Safety
///
/// As [`contents`].
pub unsafe fn bag<'a>(object: CFTypeRef) -> Option<&'a mut BagContents> {
    unsafe { contents(object, bag_class()) }
}

pub fn set_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        objc::class::ptr(register::<SetContents>(
            c"__NSCFSet",
            crate::base::mutable_pair(c"NSSet", c"NSMutableSet"),
        )) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

/// A set of `values`, keeping the first of any that are equal.
pub fn new_set(values: &[CFTypeRef], policy: Policy) -> CFTypeRef {
    let mut contents = SetContents::new(policy);
    for value in values {
        contents.insert(*value);
    }
    make(set_class(), contents)
}

/// # Safety
///
/// As [`contents`].
pub unsafe fn set<'a>(object: CFTypeRef) -> Option<&'a mut SetContents> {
    unsafe { contents(object, set_class()) }
}

//

pub struct DictionaryContents {
    entries: Vec<(CFTypeRef, CFTypeRef)>,
    index: HashIndex,
    pub keys: Policy,
    pub values: Policy,
    /// As [`ArrayContents::mutable`].
    pub mutable: bool,
}

impl Drop for DictionaryContents {
    fn drop(&mut self) {
        for (key, value) in self.entries.drain(..) {
            self.keys.release(key);
            self.values.release(value);
        }
    }
}

impl DictionaryContents {
    pub fn new(keys: Policy, values: Policy, mutable: bool) -> DictionaryContents {
        DictionaryContents {
            entries: Vec::new(),
            index: HashIndex::default(),
            keys,
            values,
            mutable,
        }
    }

    pub fn entries(&self) -> &[(CFTypeRef, CFTypeRef)] {
        &self.entries
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn find(&self, key: CFTypeRef, hash: u64) -> Option<usize> {
        let keys = self.keys;
        self.index
            .find(hash, |at| keys.equal(self.entries[at].0, key))
    }

    /// Where the key equal to `key` sits in [`entries`](Self::entries).
    pub fn position(&self, key: CFTypeRef) -> Option<usize> {
        self.find(key, HashIndex::mix(self.keys.hash(key)))
    }

    /// The value of the key equal to `key`.
    pub fn get(&self, key: CFTypeRef) -> Option<CFTypeRef> {
        self.position(key).map(|at| self.entries[at].1)
    }

    /// Insert or replace, retaining both as the policies say. A replaced value
    /// keeps the key object already present.
    pub fn set(&mut self, key: CFTypeRef, value: CFTypeRef) {
        let hash = HashIndex::mix(self.keys.hash(key));
        let value = self.values.retain(value);
        match self.find(key, hash) {
            Some(at) => {
                let old = std::mem::replace(&mut self.entries[at].1, value);
                self.values.release(old);
            }
            None => {
                let key = self.keys.retain(key);
                self.entries.push((key, value));
                self.index.push(hash);
            }
        }
    }

    /// Take out the pair whose key is equal to `key`. The caller owns the
    /// references the dictionary held.
    pub fn remove(&mut self, key: CFTypeRef) -> Option<(CFTypeRef, CFTypeRef)> {
        let at = self.position(key)?;
        self.index.swap_remove(at);
        Some(self.entries.swap_remove(at))
    }

    /// Remove and release the pair whose key is equal to `key`.
    pub fn discard(&mut self, key: CFTypeRef) {
        if let Some((key, value)) = self.remove(key) {
            self.keys.release(key);
            self.values.release(value);
        }
    }

    /// Take out every pair. The caller owns the references the dictionary held.
    pub fn take_all(&mut self) -> Vec<(CFTypeRef, CFTypeRef)> {
        self.index.clear();
        std::mem::take(&mut self.entries)
    }
}

pub fn dictionary_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        // `NSDictionary` is the type, not `NSMutableDictionary`: a constant or
        // guest-emitted dictionary reports `CFDictionaryGetTypeID()` because it
        // descends from `NSDictionary`, and the heap dictionary has to report
        // the same one.
        let base = crate::base::abstract_class(c"NSDictionary", None);
        crate::base::note_type_class(base);
        let mutable = crate::base::abstract_class(c"NSMutableDictionary", Some(base));
        objc::class::ptr(crate::boxed::register::<DictionaryContents>(
            c"__NSCFDictionary",
            Some(mutable),
            false,
        )) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

pub fn new_dictionary(
    pairs: &[(CFTypeRef, CFTypeRef)],
    keys: Policy,
    values: Policy,
    mutable: bool,
) -> CFTypeRef {
    let mut contents = DictionaryContents::new(keys, values, mutable);
    for (key, value) in pairs {
        contents.set(*key, *value);
    }
    make(dictionary_class(), contents)
}

/// # Safety
///
/// As [`contents`].
pub unsafe fn dictionary<'a>(object: CFTypeRef) -> Option<&'a mut DictionaryContents> {
    match unsafe { contents(object, dictionary_class()) } {
        None => unsafe { crate::literal::dictionary(object) },
        found => found,
    }
}

/// A shared borrow of a heap dictionary, for the queries that only read.
///
/// A read-only question still went through [`dictionary`], which hands out
/// `&mut`; two threads reading one dictionary, or a read inside a callback a
/// release ran, then held two `&mut` to the same contents, which is undefined
/// even though neither writes. Mirrors [`ArrayView`].
pub struct DictionaryView<'a> {
    contents: &'a DictionaryContents,
}

impl DictionaryView<'_> {
    pub fn entries(&self) -> &[(CFTypeRef, CFTypeRef)] {
        self.contents.entries()
    }

    pub fn len(&self) -> usize {
        self.contents.len()
    }

    pub fn is_empty(&self) -> bool {
        self.contents.is_empty()
    }

    pub fn get(&self, key: CFTypeRef) -> Option<CFTypeRef> {
        self.contents.get(key)
    }

    pub fn keys(&self) -> Policy {
        self.contents.keys
    }

    pub fn values(&self) -> Policy {
        self.contents.values
    }

    /// Whether the object was created mutable. A field set at creation, so
    /// reading it through a shared borrow is as sound as any other field.
    pub fn mutable(&self) -> bool {
        self.contents.mutable
    }
}

/// Borrow a heap dictionary's contents without claiming exclusive access.
///
/// # Safety
///
/// `object` must be null or a live object. Its contents must remain valid and
/// unmodified for `'a`.
pub unsafe fn dictionary_view<'a>(object: CFTypeRef) -> Option<DictionaryView<'a>> {
    let contents =
        unsafe { crate::boxed::contents_ref::<DictionaryContents>(object, dictionary_class()) }?;
    Some(DictionaryView { contents })
}

/// Find a key without borrowing the dictionary across callbacks.
///
/// # Safety
///
/// `object` must be a live dictionary; callbacks must not mutate its keys.
pub unsafe fn dictionary_position(object: CFTypeRef, key: CFTypeRef) -> Option<usize> {
    let policy = unsafe { dictionary_view(object) }?.keys();
    let hash = HashIndex::mix(policy.hash(key));
    let candidates: Vec<_> = {
        let view = unsafe { dictionary_view(object) }?;
        view.contents
            .entries
            .iter()
            .enumerate()
            .filter(|(at, _)| view.contents.index.hashes[*at] == hash)
            .map(|(at, &(stored, _))| (at, stored))
            .collect()
    };
    candidates
        .into_iter()
        .find_map(|(at, stored)| policy.equal(stored, key).then_some(at))
}

/// Mutate only between callbacks, so callbacks can read the same dictionary.
///
/// # Safety
///
/// As [`dictionary_position`].
pub unsafe fn dictionary_set(object: CFTypeRef, key: CFTypeRef, value: CFTypeRef) {
    let Some((keys, values)) = (unsafe { dictionary_view(object) })
        .filter(|d| d.mutable())
        .map(|d| (d.keys(), d.values()))
    else {
        return;
    };
    let value = values.retain(value);
    if let Some(at) = unsafe { dictionary_position(object, key) } {
        let old = {
            let d = unsafe { dictionary(object) }.expect("a dictionary");
            std::mem::replace(&mut d.entries[at].1, value)
        };
        values.release(old);
    } else {
        let key = keys.retain(key);
        let hash = HashIndex::mix(keys.hash(key));
        let d = unsafe { dictionary(object) }.expect("a dictionary");
        d.entries.push((key, value));
        d.index.push(hash);
    }
}

/// # Safety
///
/// As [`dictionary_position`].
pub unsafe fn dictionary_discard(object: CFTypeRef, key: CFTypeRef) {
    if !unsafe { dictionary_view(object) }.is_some_and(|d| d.mutable()) {
        return;
    }
    let Some(at) = (unsafe { dictionary_position(object, key) }) else {
        return;
    };
    let (key, value, keys, values) = {
        let d = unsafe { dictionary(object) }.expect("a dictionary");
        d.index.swap_remove(at);
        let (key, value) = d.entries.swap_remove(at);
        (key, value, d.keys, d.values)
    };
    keys.release(key);
    values.release(value);
}

/// Remove all entries before invoking any release callback.
///
/// # Safety
///
/// `object` must be null or a live dictionary.
pub unsafe fn dictionary_remove_all(object: CFTypeRef) {
    let Some((entries, keys, values)) =
        (unsafe { dictionary(object) })
            .filter(|d| d.mutable)
            .map(|d| {
                let (keys, values) = (d.keys, d.values);
                (d.take_all(), keys, values)
            })
    else {
        return;
    };
    for (key, value) in entries {
        keys.release(key);
        values.release(value);
    }
}

/// The compiler's constant dictionary layout, as `Foundation` registers
/// `NSConstantDictionary`. Read here so `CFDictionary*` APIs see `@{ ... }`
/// literals without copying.
#[repr(C)]
struct ConstantDictionary {
    isa: *const Class,
    _options: usize,
    count: usize,
    keys: *const CFTypeRef,
    objects: *const CFTypeRef,
}

/// The `(keys, objects)` slices of a compiler-emitted `NSConstantDictionary`.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated or bound.
pub unsafe fn constant_dictionary<'a>(
    object: CFTypeRef,
) -> Option<(&'a [CFTypeRef], &'a [CFTypeRef])> {
    let class = unsafe { crate::base::class_of(object) }?;
    let constant = objc::class::lookup(c"NSConstantDictionary")?;
    if !class.chain().any(|c| std::ptr::eq(c, constant)) {
        return None;
    }
    // SAFETY: an `NSConstantDictionary` has Clang's 5-word layout.
    let dict = unsafe { &*(object as *const ConstantDictionary) };
    let slice = |ptr: *const CFTypeRef, count: usize| -> &'a [CFTypeRef] {
        if count == 0 || ptr.is_null() {
            &[]
        } else {
            // SAFETY: Clang emits `count` object pointers in image data.
            unsafe { std::slice::from_raw_parts(ptr, count) }
        }
    };
    Some((
        slice(dict.keys, dict.count),
        slice(dict.objects, dict.count),
    ))
}

/// Look up `key` in a compiler-emitted `NSConstantDictionary`.
///
/// # Safety
///
/// `object` and `key` must be null or objects this runtime allocated or bound.
pub unsafe fn constant_dictionary_get(object: CFTypeRef, key: CFTypeRef) -> Option<CFTypeRef> {
    if key.is_null() {
        return None;
    }
    let (keys, objects) = unsafe { constant_dictionary(object) }?;
    for (&candidate, &value) in keys.iter().zip(objects.iter()) {
        if candidate == key || unsafe { crate::api::CFEqual(candidate, key) } != 0 {
            return Some(value);
        }
    }
    None
}

//

/// `CFNumberType`, which says how to read the sixteen bytes a number carries.
///
/// The values are Apple's and are part of the interface: a guest passes one in
/// and reads one back out.
pub mod number_type {
    use crate::base::CFIndex;

    pub const SINT8: CFIndex = 1;
    pub const SINT16: CFIndex = 2;
    pub const SINT32: CFIndex = 3;
    pub const SINT64: CFIndex = 4;
    pub const FLOAT32: CFIndex = 5;
    pub const FLOAT64: CFIndex = 6;
    pub const CHAR: CFIndex = 7;
    pub const SHORT: CFIndex = 8;
    pub const INT: CFIndex = 9;
    pub const LONG: CFIndex = 10;
    pub const LONG_LONG: CFIndex = 11;
    pub const FLOAT: CFIndex = 12;
    pub const DOUBLE: CFIndex = 13;
    pub const CFINDEX: CFIndex = 14;
    pub const NSINTEGER: CFIndex = 15;
    pub const CGFLOAT: CFIndex = 16;
}

/// A number, held as whichever of the two things it is.
///
/// Not one `f64`: a `SInt64` past 2^53 does not survive the trip, and a guest
/// that stores a HID element cookie or a vendor ID would get a neighbouring
/// value back with nothing to say so.
#[derive(Clone, Copy)]
pub enum Number {
    Integer(i64),
    Float(f64),
}

impl Number {
    pub fn is_float(&self) -> bool {
        matches!(self, Number::Float(_))
    }

    pub fn as_i64(&self) -> i64 {
        match self {
            Number::Integer(v) => *v,
            Number::Float(v) => *v as i64,
        }
    }

    pub fn as_f64(&self) -> f64 {
        match self {
            Number::Integer(v) => *v as f64,
            Number::Float(v) => *v,
        }
    }
}

/// A number and the `CFNumberType` it answers `CFNumberGetType` with.
///
/// The type is the canonical one for what it was created from - `kCFNumberIntType`
/// is `kCFNumberSInt32Type` - because that is all Apple's keeps, and a guest
/// switching on it sees the six storage types and never the C names.
struct NumberBody {
    value: Number,
    kind: CFIndex,
}

/// The canonical `CFNumberType` for a type a number can be created with.
pub fn canonical_number_type(kind: CFIndex) -> Option<CFIndex> {
    use number_type as t;
    Some(match number_shape(kind)? {
        (1, false) => t::SINT8,
        (2, false) => t::SINT16,
        (4, false) => t::SINT32,
        (4, true) => t::FLOAT32,
        (_, false) => t::SINT64,
        (_, true) => t::FLOAT64,
    })
}

/// How wide `type` is, and whether it is floating point.
pub fn number_shape(kind: CFIndex) -> Option<(usize, bool)> {
    use number_type as t;
    Some(match kind {
        t::SINT8 | t::CHAR => (1, false),
        t::SINT16 | t::SHORT => (2, false),
        t::SINT32 | t::INT => (4, false),
        t::SINT64 | t::LONG | t::LONG_LONG | t::CFINDEX | t::NSINTEGER => (8, false),
        t::FLOAT32 | t::FLOAT => (4, true),
        t::FLOAT64 | t::DOUBLE | t::CGFLOAT => (8, true),
        _ => return None,
    })
}

pub fn number_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        objc::class::ptr(register::<NumberBody>(
            c"__NSCFNumber",
            crate::base::abstract_class(c"NSNumber", None),
        )) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

/// A number of the widest type of its kind: `SInt64` or `Float64`.
pub fn new_number(value: Number) -> CFTypeRef {
    let kind = match value {
        Number::Integer(_) => number_type::SINT64,
        Number::Float(_) => number_type::FLOAT64,
    };
    new_number_of_type(value, kind)
}

/// A number that reports `kind`, canonicalised; an unknown `kind` reports the
/// widest type of the value's kind.
pub fn new_number_of_type(value: Number, kind: CFIndex) -> CFTypeRef {
    let kind = canonical_number_type(kind).unwrap_or(match value {
        Number::Integer(_) => number_type::SINT64,
        Number::Float(_) => number_type::FLOAT64,
    });
    make(number_class(), NumberBody { value, kind })
}

/// `__NSCFBoolean`, which is a subclass of `NSNumber` here as it is on Darwin.
///
/// A separate class rather than a number holding zero or one, because
/// `kCFBooleanTrue` is an *object a guest compares against by identity* - and
/// because `CFGetTypeID` of one has to answer `CFBooleanGetTypeID()` rather than
/// the number type, which a guest switching on the type of a dictionary value
/// depends on.
pub fn boolean_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        let class = register::<NumberBody>(
            c"__NSCFBoolean",
            crate::base::abstract_class(c"NSNumber", None),
        );
        crate::base::note_type_class(class);
        objc::class::ptr(class) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

/// `kCFBooleanTrue` and `kCFBooleanFalse`, one object each for the process.
///
/// Retained forever: a guest that released one could make every later read of
/// the global dangle.
pub fn boolean(value: bool) -> CFTypeRef {
    static TRUE: OnceLock<usize> = OnceLock::new();
    static FALSE: OnceLock<usize> = OnceLock::new();
    let cell = match value {
        true => &TRUE,
        false => &FALSE,
    };
    *cell.get_or_init(|| {
        // `kCFNumberCharType`, which is what Apple's answers for a boolean: it
        // is the one type outside the canonical six, because `-objCType` of one
        // is `c`.
        let body = NumberBody {
            value: Number::Integer(value as i64),
            kind: number_type::CHAR,
        };
        let object = make(boolean_class(), body);
        objc::arc::make_immortal(object as objc::object::Id);
        object as usize
    }) as CFTypeRef
}

/// The CoreFoundation storage of a number or a boolean.
///
/// # Safety
///
/// As [`contents`].
unsafe fn number_body<'a>(object: CFTypeRef) -> Option<&'a mut NumberBody> {
    unsafe {
        contents::<NumberBody>(object, number_class())
            .or_else(|| contents::<NumberBody>(object, boolean_class()))
    }
}

/// The compiler's constant number layouts, as `Foundation` registers their
/// classes. Read here because a literal `@5` reaches CoreFoundation functions
/// as often as a number made at run time does, and the layout is clang's.
#[repr(C)]
struct ConstantInteger {
    isa: *const Class,
    encoding: *const std::ffi::c_char,
    value: i64,
}

#[repr(C)]
struct ConstantDouble {
    isa: *const Class,
    value: f64,
}

#[repr(C)]
struct ConstantFloat {
    isa: *const Class,
    value: f32,
}

/// The canonical type of an integer `-objCType`: an unsigned type is stored in
/// the next wider signed one, as `+numberWithUnsignedInt:` is.
fn integer_encoding_type(encoding: u8) -> CFIndex {
    use number_type as t;
    match encoding {
        b'c' | b'B' => t::SINT8,
        b's' | b'C' => t::SINT16,
        b'i' | b'S' => t::SINT32,
        _ => t::SINT64,
    }
}

/// A constant number the compiler laid out, with its canonical type.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated or bound.
unsafe fn constant_number(object: CFTypeRef) -> Option<(Number, CFIndex)> {
    let class = unsafe { crate::base::class_of(object) }?;
    let is = |name: &std::ffi::CStr| {
        objc::class::lookup(name).is_some_and(|k| class.chain().any(|c| std::ptr::eq(c, k)))
    };
    // SAFETY: an instance of each class has that class's clang layout.
    unsafe {
        if is(c"NSConstantIntegerNumber") {
            let n = &*(object as *const ConstantInteger);
            let encoding = match n.encoding.is_null() {
                true => b'q',
                false => *n.encoding.cast::<u8>(),
            };
            return Some((Number::Integer(n.value), integer_encoding_type(encoding)));
        }
        if is(c"NSConstantDoubleNumber") {
            let n = &*(object as *const ConstantDouble);
            return Some((Number::Float(n.value), number_type::FLOAT64));
        }
        if is(c"NSConstantFloatNumber") {
            let n = &*(object as *const ConstantFloat);
            return Some((Number::Float(n.value as f64), number_type::FLOAT32));
        }
    }
    None
}

/// A number's value and its `CFNumberType`: a CoreFoundation number, a
/// boolean, or a constant the compiler laid out.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated or bound.
pub unsafe fn number_value(object: CFTypeRef) -> Option<(Number, CFIndex)> {
    match unsafe { number_body(object) } {
        Some(body) => Some((body.value, body.kind)),
        None => unsafe { constant_number(object) },
    }
}

/// A number's value; see [`number_value`].
///
/// # Safety
///
/// As [`number_value`].
pub unsafe fn number(object: CFTypeRef) -> Option<Number> {
    unsafe { number_value(object) }.map(|(value, _)| value)
}

/// The `CFNumberType` a number reports; see [`number_value`].
///
/// # Safety
///
/// As [`number_value`].
pub unsafe fn number_type(object: CFTypeRef) -> Option<CFIndex> {
    unsafe { number_value(object) }.map(|(_, kind)| kind)
}

pub fn data_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        objc::class::ptr(register::<Vec<u8>>(
            c"__NSCFData",
            crate::base::mutable_pair(c"NSData", c"NSMutableData"),
        )) as usize
    });
    // SAFETY: a leaked `Class` this crate registered.
    unsafe { &*(p as *const Class) }
}

pub fn new_data(bytes: Vec<u8>) -> CFTypeRef {
    make(data_class(), bytes)
}

/// The bytes of a data object, shared between readers.
///
/// # Safety
///
/// `object` must be null or a live object, unmodified for `'a`.
pub unsafe fn data_ref<'a>(object: CFTypeRef) -> Option<&'a [u8]> {
    // SAFETY: data_class stores a Vec<u8>, shared for the caller's borrow.
    unsafe { crate::boxed::contents_ref::<Vec<u8>>(object, data_class()) }.map(Vec::as_slice)
}

/// # Safety
///
/// As [`contents`].
pub unsafe fn data<'a>(object: CFTypeRef) -> Option<&'a mut Vec<u8>> {
    unsafe { contents(object, data_class()) }
}

/// A `CFIndex` clamped into a slice index, or `None` for out of range.
pub fn at(index: CFIndex, len: usize) -> Option<usize> {
    (index >= 0 && (index as usize) < len).then_some(index as usize)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_readers_share_the_same_bytes() {
        let data = new_data(vec![1, 2, 3]);
        // SAFETY: the object stays live and immutable across both borrows.
        unsafe {
            let first = data_ref(data).unwrap();
            let second = data_ref(data).unwrap();
            assert!(std::ptr::eq(first, second));
            assert_eq!(first, &[1, 2, 3]);
            crate::api::CFRelease(data);
        }
    }

    /// Plain integers posing as pointers, which `Policy::NONE` never reads.
    fn token(n: usize) -> CFTypeRef {
        n as CFTypeRef
    }

    /// Every value hashes alike, so every lookup walks one bucket.
    unsafe extern "C" fn same_hash(_value: CFTypeRef) -> usize {
        0
    }

    unsafe extern "C" fn same_parity(a: CFTypeRef, b: CFTypeRef) -> u8 {
        (a as usize % 2 == b as usize % 2) as u8
    }

    #[test]
    fn dictionary_finds_every_key_left_after_removals() {
        const KEYS: usize = 1000;
        let mut d = DictionaryContents::new(Policy::NONE, Policy::NONE, true);
        for n in 1..=KEYS {
            d.set(token(n), token(n * 10));
        }
        for n in (1..=KEYS).step_by(3) {
            assert_eq!(d.remove(token(n)), Some((token(n), token(n * 10))));
        }
        for n in 1..=KEYS {
            let expected = (n % 3 != 1).then(|| token(n * 10));
            assert_eq!(d.get(token(n)), expected, "key {n}");
        }
        assert_eq!(d.len(), KEYS - KEYS.div_ceil(3));
        assert!(
            d.entries()
                .iter()
                .all(|(k, v)| *v == token(*k as usize * 10))
        );
    }

    #[test]
    fn dictionary_replacing_a_value_keeps_one_entry() {
        let mut d = DictionaryContents::new(Policy::NONE, Policy::NONE, true);
        d.set(token(1), token(10));
        d.set(token(1), token(11));
        assert_eq!(d.entries(), &[(token(1), token(11))]);
    }

    #[test]
    fn set_asks_the_equal_callback_of_members_that_hash_alike() {
        let policy = Policy {
            equal: Some(same_parity),
            hash: Some(same_hash),
            ..Policy::NONE
        };
        let mut set = SetContents::new(policy);
        assert!(set.insert(token(2)));
        assert!(set.insert(token(3)));
        assert!(!set.insert(token(4)));
        assert_eq!(set.member(token(6)), Some(token(2)));
        assert_eq!(set.remove(token(8)), Some(token(2)));
        assert_eq!(set.member(token(5)), Some(token(3)));
        assert_eq!(set.member(token(2)), None);
        assert_eq!(set.values(), &[token(3)]);
    }
}

#[cfg(test)]
mod bag_tests {
    use super::*;

    #[test]
    fn removing_all_occurrences_preserves_the_other_indexed_entries() {
        let values = [0u8; 3];
        let [first, second, third] = values
            .each_ref()
            .map(|value| std::ptr::from_ref(value).cast::<core::ffi::c_void>());
        let mut bag = BagContents::new(Policy::NONE);
        for value in [first, first, second, third, third] {
            bag.insert(value);
        }
        assert_eq!(bag.remove_all_of(first), Some(first));
        assert_eq!(bag.remove_all_of(first), None);
        assert_eq!(bag.count_of(third), 2);
        assert_eq!(bag.count_of(second), 1);
        assert_eq!(bag.distinct_len(), 2);
        let mut removed = bag.take_all();
        removed.sort_unstable();
        assert_eq!(removed, [second, third]);
        assert!(bag.is_empty());
        assert_eq!(bag.count_of(third), 0);
    }
}
