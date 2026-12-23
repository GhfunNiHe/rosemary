//! `NSKeyedArchiver` and `NSKeyedUnarchiver` for property-list objects.
//!
//! A keyed archive is a binary property list. `$objects` holds each object
//! once, by `CF$UID`: strings, numbers, booleans and data sit there as they
//! are, and collections, dates, `NSNull` and mutable strings are dictionaries
//! naming their class. Any other object archives itself through `NSCoding`,
//! which this runtime does not implement, so archiving or unarchiving one
//! fails with an error naming its class rather than dropping it.

use std::collections::{BTreeMap, HashMap, hash_map::Entry};
use std::ffi::c_void;
use std::sync::{Arc, Mutex, OnceLock};

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use corefoundation::collections::{self, Number};
use corefoundation::plist::Value;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::unarchiver::{Archive, Uid};

/// `NSKeyedArchiver`'s archive format version.
const ARCHIVE_VERSION: i64 = 100_000;
/// What `$objects[0]` holds, which `CF$UID` 0 names: nil.
const NULL_MARKER: &str = "$null";
/// How deep a graph may nest before it is refused as malformed.
const MAX_DEPTH: usize = 512;

/// `NSCocoaErrorDomain` codes from `FoundationErrors.h`.
const COCOA_ERROR_DOMAIN: &str = "NSCocoaErrorDomain";
const CODER_READ_CORRUPT_ERROR: i64 = 4864;
const CODER_INVALID_VALUE_ERROR: i64 = 4866;

/// The classes `NSKeyedUnarchiver` lets through under secure coding even when
/// the caller did not name them, as Foundation does (logging that it did).
const SAFE_PLIST_CLASSES: &[&str] = &[
    "NSArray",
    "NSMutableArray",
    "NSDictionary",
    "NSMutableDictionary",
    "NSString",
    "NSMutableString",
    "NSNumber",
    "NSData",
    "NSMutableData",
    "NSDate",
];

fn send_id(receiver: Id, selector: &str) -> Id {
    // SAFETY: every selector sent here is `id (id, SEL)`.
    unsafe { objc::msg_send!(receiver, objc::sel::get(selector); Id) }
}

fn send_id_id(receiver: Id, selector: &str, argument: Id) -> Id {
    // SAFETY: every selector sent here is `id (id, SEL, id)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id) -> Id = std::mem::transmute(objc::msg::entry());
        f(receiver, objc::sel::get(selector), argument)
    }
}

fn class_named(name: &std::ffi::CStr) -> Option<&'static objc::class::Class> {
    objc::class::lookup(name)
}

/// The class `name` registers, for a name that arrives as a `String`.
fn runtime_class(name: &str) -> Option<&'static objc::class::Class> {
    let name = std::ffi::CString::new(name).ok()?;
    class_named(&name)
}

/// Maps a runtime class name to the name written into an archive.
type ClassNameMap = HashMap<String, String>;
/// Maps an archived class name to a runtime class pointer.
type ArchiveClassMap = HashMap<String, usize>;

fn archiver_global_names() -> &'static Mutex<ClassNameMap> {
    static NAMES: OnceLock<Mutex<ClassNameMap>> = OnceLock::new();
    NAMES.get_or_init(Default::default)
}

fn archiver_instance_names() -> &'static Mutex<HashMap<usize, ClassNameMap>> {
    static NAMES: OnceLock<Mutex<HashMap<usize, ClassNameMap>>> = OnceLock::new();
    NAMES.get_or_init(Default::default)
}

fn unarchiver_global_classes() -> &'static Mutex<ArchiveClassMap> {
    static CLASSES: OnceLock<Mutex<ArchiveClassMap>> = OnceLock::new();
    CLASSES.get_or_init(Default::default)
}

fn unarchiver_instance_classes() -> &'static Mutex<HashMap<usize, ArchiveClassMap>> {
    static CLASSES: OnceLock<Mutex<HashMap<usize, ArchiveClassMap>>> = OnceLock::new();
    CLASSES.get_or_init(Default::default)
}

/// Drop outside the registry locks: -dealloc can reenter either registry.
struct Retained(usize);

impl Retained {
    fn new(object: Id) -> Self {
        Self(objc::arc::retain(object) as usize)
    }
}

impl Drop for Retained {
    fn drop(&mut self) {
        objc::arc::release(self.0 as Id);
    }
}

struct Writing {
    entries: BTreeMap<String, Retained>,
    data: Retained,
}

fn archiver_writing() -> &'static Mutex<HashMap<usize, Writing>> {
    static WRITING: OnceLock<Mutex<HashMap<usize, Writing>>> = OnceLock::new();
    WRITING.get_or_init(Default::default)
}

struct Reading {
    decoded: Mutex<HashMap<usize, Retained>>,
    archive: OnceLock<Option<Archive>>,
    data: Retained,
}

impl Reading {
    fn archive(&self) -> Option<&Archive> {
        self.archive
            .get_or_init(|| {
                // SAFETY: the retained input is unmodified while parsing.
                let bytes = unsafe { collections::data_ref(self.data.0 as CFTypeRef) }?;
                Archive::parse(bytes).ok()
            })
            .as_ref()
    }
}

/// Keep an in-flight decode's session alive across reinitialization.
fn unarchiver_reading() -> &'static Mutex<HashMap<usize, Arc<Reading>>> {
    static READING: OnceLock<Mutex<HashMap<usize, Arc<Reading>>>> = OnceLock::new();
    READING.get_or_init(Default::default)
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// The merged class-name mapping an archiver uses: instance mappings win over
/// the class-level ones, as Apple's do.
fn archiver_names(instance: Option<Id>) -> ClassNameMap {
    let mut names = lock(archiver_global_names()).clone();
    if let Some(receiver) = instance {
        if let Some(local) = lock(archiver_instance_names()).get(&(receiver as usize)) {
            names.extend(
                local
                    .iter()
                    .map(|(class, name)| (class.clone(), name.clone())),
            );
        }
    }
    names
}

/// The merged archived-name-to-class mapping an unarchiver uses.
fn unarchiver_classes(instance: Option<Id>) -> ArchiveClassMap {
    let mut classes = lock(unarchiver_global_classes()).clone();
    if let Some(receiver) = instance {
        if let Some(local) = lock(unarchiver_instance_classes()).get(&(receiver as usize)) {
            classes.extend(local.iter().map(|(name, class)| (name.clone(), *class)));
        }
    }
    classes
}

/// An `NSString` argument as a Rust string, or `None` for `nil`.
///
/// # Safety
///
/// `value` is `nil` or an `NSString`.
unsafe fn string_argument(value: Id) -> Option<String> {
    if value.is_null() {
        return None;
    }
    // SAFETY: the caller's guarantee.
    let bytes = unsafe { crate::string::bytes(value) };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// The runtime class a `Class` argument names, or `None` for `nil`.
///
/// # Safety
///
/// `class` is `nil` or a class pointer.
unsafe fn class_argument(class: Id) -> Option<&'static objc::class::Class> {
    // SAFETY: the caller's guarantee.
    unsafe { objc::class::from_ptr(class as *const objc::class::Class) }
}

fn class_ptr_id(ptr: usize) -> Id {
    ptr as *const c_void as Id
}

/// `+[NSKeyedArchiver setClassName:forClass:]`.
///
/// The class name is read out before the table is locked: asking an `NSString`
/// for its bytes can run the guest's own code, which may set another mapping,
/// and taking the lock first would have that second call wait on a mutex this
/// one holds.
unsafe extern "C" fn set_class_name_global(_receiver: Id, _sel: Sel, class_name: Id, class: Id) {
    // SAFETY: the guest passed a class or nil.
    let Some(runtime_class) = (unsafe { class_argument(class) }) else {
        return;
    };
    let runtime_name = runtime_class.name_str().to_owned();
    // SAFETY: the guest passed an NSString or nil.
    let name = unsafe { string_argument(class_name) };
    let mut names = lock(archiver_global_names());
    match name {
        Some(name) => {
            names.insert(runtime_name, name);
        }
        None => {
            names.remove(&runtime_name);
        }
    }
}

/// `-[NSKeyedArchiver setClassName:forClass:]`.
unsafe extern "C" fn set_class_name_instance(receiver: Id, _sel: Sel, class_name: Id, class: Id) {
    // SAFETY: the guest passed a class or nil.
    let Some(runtime_class) = (unsafe { class_argument(class) }) else {
        return;
    };
    let runtime_name = runtime_class.name_str().to_owned();
    // SAFETY: the guest passed an NSString or nil.
    let mapped = unsafe { string_argument(class_name) };
    let key = receiver as usize;
    let mut all = lock(archiver_instance_names());
    match mapped {
        Some(name) => {
            all.entry(key).or_default().insert(runtime_name, name);
        }
        None => {
            let empty = match all.get_mut(&key) {
                Some(local) => {
                    local.remove(&runtime_name);
                    local.is_empty()
                }
                None => false,
            };
            if empty {
                all.remove(&key);
            }
        }
    }
}

/// `+[NSKeyedArchiver classNameForClass:]`.
unsafe extern "C" fn class_name_for_class_global(_receiver: Id, _sel: Sel, class: Id) -> Id {
    // SAFETY: the guest passed a class or nil.
    let Some(runtime_class) = (unsafe { class_argument(class) }) else {
        return std::ptr::null_mut();
    };
    let name = lock(archiver_global_names())
        .get(runtime_class.name_str())
        .cloned();
    match name {
        Some(name) => objc::arc::autorelease(crate::string::from_str(&name)),
        None => std::ptr::null_mut(),
    }
}

/// `-[NSKeyedArchiver classNameForClass:]`, falling back to the class-level map.
unsafe extern "C" fn class_name_for_class_instance(receiver: Id, _sel: Sel, class: Id) -> Id {
    // SAFETY: the guest passed a class or nil.
    let Some(runtime_class) = (unsafe { class_argument(class) }) else {
        return std::ptr::null_mut();
    };
    let runtime_name = runtime_class.name_str();
    let local = lock(archiver_instance_names())
        .get(&(receiver as usize))
        .and_then(|names| names.get(runtime_name).cloned());
    let name = local.or_else(|| lock(archiver_global_names()).get(runtime_name).cloned());
    match name {
        Some(name) => objc::arc::autorelease(crate::string::from_str(&name)),
        None => std::ptr::null_mut(),
    }
}

/// `+[NSKeyedUnarchiver setClass:forClassName:]`.
unsafe extern "C" fn set_class_global(_receiver: Id, _sel: Sel, class: Id, class_name: Id) {
    // SAFETY: the guest passed an NSString or nil.
    let Some(name) = (unsafe { string_argument(class_name) }) else {
        return;
    };
    let target = if class.is_null() {
        None
    } else {
        // SAFETY: the guest passed a class or nil.
        unsafe { class_argument(class) }.map(|class| objc::class::ptr(class) as usize)
    };
    let mut classes = lock(unarchiver_global_classes());
    match target {
        Some(ptr) => {
            classes.insert(name, ptr);
        }
        None => {
            classes.remove(&name);
        }
    }
}

/// `-[NSKeyedUnarchiver setClass:forClassName:]`.
unsafe extern "C" fn set_class_instance(receiver: Id, _sel: Sel, class: Id, class_name: Id) {
    // SAFETY: the guest passed an NSString or nil.
    let Some(name) = (unsafe { string_argument(class_name) }) else {
        return;
    };
    let target = if class.is_null() {
        None
    } else {
        // SAFETY: the guest passed a class or nil.
        unsafe { class_argument(class) }.map(|class| objc::class::ptr(class) as usize)
    };
    let key = receiver as usize;
    let mut all = lock(unarchiver_instance_classes());
    match target {
        Some(ptr) => {
            all.entry(key).or_default().insert(name, ptr);
        }
        None => {
            let empty = match all.get_mut(&key) {
                Some(local) => {
                    local.remove(&name);
                    local.is_empty()
                }
                None => false,
            };
            if empty {
                all.remove(&key);
            }
        }
    }
}

/// `+[NSKeyedUnarchiver classForClassName:]`.
unsafe extern "C" fn class_for_class_name_global(_receiver: Id, _sel: Sel, class_name: Id) -> Id {
    // SAFETY: the guest passed an NSString or nil.
    let Some(name) = (unsafe { string_argument(class_name) }) else {
        return std::ptr::null_mut();
    };
    lock(unarchiver_global_classes())
        .get(&name)
        .map_or(std::ptr::null_mut(), |&ptr| class_ptr_id(ptr))
}

/// `-[NSKeyedUnarchiver classForClassName:]`, falling back to the class-level map.
unsafe extern "C" fn class_for_class_name_instance(receiver: Id, _sel: Sel, class_name: Id) -> Id {
    // SAFETY: the guest passed an NSString or nil.
    let Some(name) = (unsafe { string_argument(class_name) }) else {
        return std::ptr::null_mut();
    };
    let local = lock(unarchiver_instance_classes())
        .get(&(receiver as usize))
        .and_then(|classes| classes.get(&name).copied());
    let ptr = local.or_else(|| lock(unarchiver_global_classes()).get(&name).copied());
    ptr.map_or(std::ptr::null_mut(), class_ptr_id)
}

unsafe extern "C" fn archiver_dealloc(receiver: Id, _sel: Sel) {
    lock(archiver_instance_names()).remove(&(receiver as usize));
    let writing = lock(archiver_writing()).remove(&(receiver as usize));
    drop(writing);
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn unarchiver_dealloc(receiver: Id, _sel: Sel) {
    lock(unarchiver_instance_classes()).remove(&(receiver as usize));
    end_reading(receiver);
    objc::arc::finalize(receiver);
}

/// `-[NSKeyedArchiver initForWritingWithMutableData:]`: remember the data the
/// finished archive will be appended to.
unsafe extern "C" fn archiver_init_for_writing(receiver: Id, _sel: Sel, data: Id) -> Id {
    let writing = Writing {
        entries: BTreeMap::new(),
        data: Retained::new(data),
    };
    let previous = lock(archiver_writing()).insert(receiver as usize, writing);
    drop(previous);
    receiver
}

/// A leading '$' is reserved for archive metadata.
fn top_key(mut key: String) -> String {
    if key.starts_with('$') {
        key.insert(0, '$');
    }
    key
}

unsafe extern "C" fn archiver_encode_object(receiver: Id, _sel: Sel, object: Id, key: Id) {
    // SAFETY: read the NSString before locking; subclasses can reenter.
    let Some(key) = (unsafe { string_argument(key) }) else {
        objc::fail!("NSInvalidArgumentException: -[NSKeyedArchiver encodeObject:forKey:]: nil key");
    };
    let held = Retained::new(object);
    let previous = {
        let mut all = lock(archiver_writing());
        let Some(writing) = all.get_mut(&(receiver as usize)) else {
            return;
        };
        writing.entries.insert(top_key(key), held)
    };
    drop(previous);
}

/// `-[NSKeyedArchiver finishEncoding]`: write the archive the instance held.
unsafe extern "C" fn archiver_finish_encoding(receiver: Id, _sel: Sel) {
    let writing = lock(archiver_writing()).remove(&(receiver as usize));
    let Some(writing) = writing else {
        return;
    };
    let names = archiver_names(Some(receiver));
    let entries = writing
        .entries
        .iter()
        .map(|(key, object)| (key.clone(), object.0 as Id));
    let bytes = archive_entries(entries, &names).unwrap_or_else(|why| {
        objc::fail!("NSInvalidArgumentException: -[NSKeyedArchiver finishEncoding]: {why}")
    });
    // SAFETY: the mutable data the archiver was initialized with.
    let Some(out) = (unsafe { collections::data(writing.data.0 as CFTypeRef) }) else {
        objc::fail!(
            "NSInvalidArgumentException: -[NSKeyedArchiver finishEncoding]: invalid mutable data"
        );
    };
    out.extend_from_slice(&bytes);
}

/// `-[NSKeyedUnarchiver initForReadingWithData:]`: start a new session.
unsafe extern "C" fn unarchiver_init_for_reading(receiver: Id, _sel: Sel, data: Id) -> Id {
    let reading = Arc::new(Reading {
        decoded: Mutex::default(),
        archive: OnceLock::new(),
        data: Retained::new(data),
    });
    let previous = lock(unarchiver_reading()).insert(receiver as usize, reading);
    drop(previous);
    receiver
}

/// `-[NSKeyedUnarchiver decodeObjectForKey:]`: decode under the instance's own
/// class mappings. A non-secure decode admits every class, as Apple's does.
unsafe extern "C" fn unarchiver_decode_object(receiver: Id, _sel: Sel, key: Id) -> Id {
    // SAFETY: the guest passed an NSString or nil.
    let Some(key) = (unsafe { string_argument(key) }) else {
        return std::ptr::null_mut();
    };
    let reading = lock(unarchiver_reading())
        .get(&(receiver as usize))
        .cloned();
    let Some(reading) = reading else {
        return std::ptr::null_mut();
    };
    let Some(archive) = reading.archive() else {
        return std::ptr::null_mut();
    };
    let classes = unarchiver_classes(Some(receiver));
    Decoder {
        archive,
        allowed: &[],
        restricted: false,
        classes: &classes,
        decoded: &reading.decoded,
    }
    .decode_top(&top_key(key))
    .unwrap_or(std::ptr::null_mut())
}

fn end_reading(receiver: Id) {
    let reading = lock(unarchiver_reading()).remove(&(receiver as usize));
    drop(reading);
}

unsafe extern "C" fn unarchiver_finish_decoding(receiver: Id, _sel: Sel) {
    end_reading(receiver);
}

/// Whether `object` is an instance of the class named `name`.
fn is_a(object: CFTypeRef, name: &std::ffi::CStr) -> bool {
    // SAFETY: `object` is a live object.
    class_named(name)
        .is_some_and(|class| unsafe { corefoundation::base::is_kind_of(object, class) })
}

fn class_name_of(object: CFTypeRef) -> String {
    // SAFETY: a live object.
    unsafe { objc::object::class_of(object as Id) }
        .map(|class| class.name_str().to_owned())
        .unwrap_or_else(|| "an object of no class".to_owned())
}

/// The `$objects` table being built for one archive.
struct Encoder<'a> {
    objects: Vec<Value>,
    /// Objects already written, by identity, as Foundation shares them.
    written: HashMap<usize, u64>,
    /// Class records already written, by archive class name.
    classes: HashMap<String, u64>,
    /// The class-name mappings in effect for this archive.
    names: &'a ClassNameMap,
}

impl<'a> Encoder<'a> {
    fn new(names: &'a ClassNameMap) -> Encoder<'a> {
        Encoder {
            objects: vec![Value::String(NULL_MARKER.to_owned())],
            written: HashMap::new(),
            classes: HashMap::new(),
            names,
        }
    }

    fn push(&mut self, value: Value) -> u64 {
        self.objects.push(value);
        (self.objects.len() - 1) as u64
    }

    /// The record of a class and its ancestors, written once.
    fn class(&mut self, chain: &'static [&'static str]) -> Value {
        let mapped: Vec<String> = chain
            .iter()
            .map(|name| {
                self.names
                    .get(*name)
                    .cloned()
                    .unwrap_or_else(|| (*name).to_owned())
            })
            .collect();
        let name = mapped[0].clone();
        let uid = match self.classes.get(&name) {
            Some(&uid) => uid,
            None => {
                let mut record = BTreeMap::new();
                record.insert("$classname".to_owned(), Value::String(name.clone()));
                record.insert(
                    "$classes".to_owned(),
                    Value::Array(mapped.into_iter().map(Value::String).collect()),
                );
                let uid = self.push(Value::Dictionary(record));
                self.classes.insert(name, uid);
                uid
            }
        };
        Value::Uid(uid)
    }

    /// An object written as a dictionary of `fields` and its class. The slot
    /// is taken before the fields are encoded, as Foundation numbers them.
    fn record(
        &mut self,
        object: CFTypeRef,
        chain: &'static [&'static str],
        fields: impl FnOnce(&mut Encoder) -> Result<Vec<(&'static str, Value)>, String>,
    ) -> Result<u64, String> {
        let uid = self.push(Value::Null);
        self.written.insert(object as usize, uid);
        let mut record: BTreeMap<String, Value> = fields(self)?
            .into_iter()
            .map(|(key, value)| (key.to_owned(), value))
            .collect();
        record.insert("$class".to_owned(), self.class(chain));
        self.objects[uid as usize] = Value::Dictionary(record);
        Ok(uid)
    }

    fn references(&mut self, objects: &[CFTypeRef], depth: usize) -> Result<Value, String> {
        let uids = objects
            .iter()
            .map(|&object| self.encode(object, depth + 1).map(Value::Uid))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Value::Array(uids))
    }

    fn encode(&mut self, object: CFTypeRef, depth: usize) -> Result<u64, String> {
        if object.is_null() {
            return Ok(0);
        }
        if depth > MAX_DEPTH {
            return Err(format!(
                "the object graph nests deeper than {MAX_DEPTH} levels"
            ));
        }
        if let Some(&uid) = self.written.get(&(object as usize)) {
            return Ok(uid);
        }
        // SAFETY: `object` is a live object, for each probe below.
        unsafe {
            if let Some(string) = corefoundation::string::as_string(object) {
                let text = String::from_utf8_lossy(&string.utf8()).into_owned();
                if corefoundation::string::is_mutable(object) {
                    const CHAIN: &[&str] = &["NSMutableString", "NSString", "NSObject"];
                    return self.record(object, CHAIN, |_| {
                        Ok(vec![("NS.string", Value::String(text))])
                    });
                }
                let uid = self.push(Value::String(text));
                self.written.insert(object as usize, uid);
                return Ok(uid);
            }
            if std::ptr::eq(object, collections::boolean(true))
                || std::ptr::eq(object, collections::boolean(false))
            {
                let value = std::ptr::eq(object, collections::boolean(true));
                let uid = self.push(Value::Bool(value));
                self.written.insert(object as usize, uid);
                return Ok(uid);
            }
            if let Some((number, _)) = collections::number_value(object) {
                let uid = self.push(match number {
                    Number::Integer(v) => Value::Integer(v),
                    Number::Float(v) => Value::Real(v),
                });
                self.written.insert(object as usize, uid);
                return Ok(uid);
            }
            // FIXME (ACCURACY): `NSMutableData` is written as `NSData`: this
            // runtime's data objects do not record which they are.
            if let Some(bytes) = collections::data_ref(object) {
                let uid = self.push(Value::Data(bytes.to_vec()));
                self.written.insert(object as usize, uid);
                return Ok(uid);
            }
            if let Some(array) = collections::array(object) {
                let values = array.values.clone();
                const ARRAY: &[&str] = &["NSArray", "NSObject"];
                const MUTABLE: &[&str] = &["NSMutableArray", "NSArray", "NSObject"];
                let chain = if array.mutable { MUTABLE } else { ARRAY };
                return self.record(object, chain, |e| {
                    Ok(vec![("NS.objects", e.references(&values, depth)?)])
                });
            }
            if let Some(dictionary) = collections::dictionary_view(object) {
                let entries = dictionary.entries().to_vec();
                const DICTIONARY: &[&str] = &["NSDictionary", "NSObject"];
                const MUTABLE: &[&str] = &["NSMutableDictionary", "NSDictionary", "NSObject"];
                let chain = if dictionary.mutable() {
                    MUTABLE
                } else {
                    DICTIONARY
                };
                let keys: Vec<CFTypeRef> = entries.iter().map(|(key, _)| *key).collect();
                let values: Vec<CFTypeRef> = entries.iter().map(|(_, value)| *value).collect();
                return self.record(object, chain, |e| {
                    Ok(vec![
                        ("NS.keys", e.references(&keys, depth)?),
                        ("NS.objects", e.references(&values, depth)?),
                    ])
                });
            }
            // FIXME (ACCURACY): an `NSMutableSet` is written as `NSSet`: this
            // runtime's sets do not record which they are.
            if collections::set(object).is_some() {
                let all = send_id(object as Id, "allObjects");
                let values = collections::array(all as CFTypeRef)
                    .map(|array| array.values.clone())
                    .unwrap_or_default();
                const SET: &[&str] = &["NSSet", "NSObject"];
                return self.record(object, SET, |e| {
                    Ok(vec![("NS.objects", e.references(&values, depth)?)])
                });
            }
        }
        if is_a(object, c"NSDate") {
            // SAFETY: `-timeIntervalSinceReferenceDate` is `double (id, SEL)`.
            let time = unsafe {
                objc::msg_send!(object as Id, objc::sel::get("timeIntervalSinceReferenceDate"); f64)
            };
            const DATE: &[&str] = &["NSDate", "NSObject"];
            return self.record(object, DATE, |_| Ok(vec![("NS.time", Value::Real(time))]));
        }
        if is_a(object, c"NSNull") {
            const NULL: &[&str] = &["NSNull", "NSObject"];
            return self.record(object, NULL, |_| Ok(Vec::new()));
        }
        Err(format!(
            "{} archives itself through NSCoding, which this runtime does not implement",
            class_name_of(object)
        ))
    }
}

/// The keyed archive of `root`, using the archiver's class-level mappings.
pub fn archive(root: Id) -> Result<Vec<u8>, String> {
    let names = archiver_names(None);
    archive_entries([("root".to_owned(), root)], &names)
}

fn archive_entries(
    entries: impl IntoIterator<Item = (String, Id)>,
    names: &ClassNameMap,
) -> Result<Vec<u8>, String> {
    let mut encoder = Encoder::new(names);
    let mut top = BTreeMap::new();
    for (key, object) in entries {
        let uid = encoder.encode(object as CFTypeRef, 0)?;
        top.insert(key, Value::Uid(uid));
    }
    let mut document = BTreeMap::new();
    document.insert(
        "$archiver".to_owned(),
        Value::String("NSKeyedArchiver".to_owned()),
    );
    document.insert("$version".to_owned(), Value::Integer(ARCHIVE_VERSION));
    document.insert("$top".to_owned(), Value::Dictionary(top));
    document.insert("$objects".to_owned(), Value::Array(encoder.objects));
    Ok(corefoundation::plist::write_binary(&Value::Dictionary(
        document,
    )))
}

struct Decoder<'a> {
    archive: &'a Archive,
    /// Classes the caller allowed, beside the safe property-list ones.
    allowed: &'a [String],
    /// Whether the allowed list is enforced; a non-secure decode admits all.
    restricted: bool,
    /// Archived class names mapped to the classes they stand for.
    classes: &'a ArchiveClassMap,
    /// Entries stay live for the whole decode, including recursive reads.
    decoded: &'a Mutex<HashMap<usize, Retained>>,
}

impl Decoder<'_> {
    /// The runtime class name an archived class name maps to, or the archived
    /// name itself when no mapping applies.
    fn resolved_name(&self, archived: &str) -> String {
        self.classes
            .get(archived)
            .and_then(|&ptr| unsafe { objc::class::from_ptr(ptr as *const objc::class::Class) })
            .map(|class| class.name_str().to_owned())
            .unwrap_or_else(|| archived.to_owned())
    }

    fn allows(&self, name: &str) -> bool {
        !self.restricted
            || self.allowed.iter().any(|allowed| allowed == name)
            || SAFE_PLIST_CLASSES.contains(&name)
    }

    /// The object `uid` names, retained by the cache; nil for `$null`.
    fn decode(&self, uid: Uid, depth: usize) -> Result<CFTypeRef, String> {
        if uid.is_null() {
            return Ok(std::ptr::null());
        }
        if depth > MAX_DEPTH {
            return Err(format!("the archive nests deeper than {MAX_DEPTH} levels"));
        }
        if let Some(object) = lock(self.decoded).get(&uid.0) {
            return Ok(object.0 as CFTypeRef);
        }
        // Build outside the lock: construction can call guest code.
        let built = Retained(self.build(uid, depth)? as usize);
        let object = {
            let mut decoded = lock(self.decoded);
            match decoded.entry(uid.0) {
                Entry::Occupied(entry) => entry.get().0,
                Entry::Vacant(entry) => entry.insert(built).0,
            }
        };
        // An unpublished object drops after the cache guard.
        Ok(object as CFTypeRef)
    }

    fn build(&self, uid: Uid, depth: usize) -> Result<CFTypeRef, String> {
        let archive = self.archive;
        let value = archive
            .value(uid)
            .ok_or_else(|| format!("the archive names object {} but has no such object", uid.0))?;
        if !matches!(value, Value::Dictionary(_)) {
            return corefoundation::propertylist::object_from_value(value)
                .ok_or_else(|| format!("object {} is not a value an archive holds", uid.0));
        }
        let archived_name = archive
            .class_name(uid)
            .ok_or_else(|| format!("object {} names no class", uid.0))?
            .to_owned();
        let name = self.resolved_name(&archived_name);
        if !self.allows(&name) {
            return Err(format!(
                "the archive holds an {name}, which was not an allowed class"
            ));
        }
        let elements = |uids: Vec<Uid>| {
            uids.into_iter()
                .map(|uid| self.decode(uid, depth + 1))
                .collect::<Result<Vec<_>, _>>()
        };
        let object = match name.as_str() {
            "NSArray" | "NSMutableArray" => {
                let values = elements(archive.array(uid))?;
                collections::new_array(
                    &values,
                    Policy::from_type_callbacks(),
                    name == "NSMutableArray",
                )
            }
            "NSDictionary" | "NSMutableDictionary" => {
                let pairs = archive.dictionary(uid);
                let keys = elements(pairs.iter().map(|(key, _)| *key).collect())?;
                let values = elements(pairs.iter().map(|(_, value)| *value).collect())?;
                let pairs: Vec<_> = keys.into_iter().zip(values).collect();
                collections::new_dictionary(
                    &pairs,
                    Policy::from_key_callbacks(),
                    Policy::from_type_callbacks(),
                    name == "NSMutableDictionary",
                )
            }
            "NSSet" | "NSMutableSet" => {
                let values = elements(archive.array(uid))?;
                let array = collections::new_array(&values, Policy::from_type_callbacks(), false);
                let class =
                    class_named(&std::ffi::CString::new(name.as_str()).expect("a class name"))
                        .ok_or_else(|| format!("no {name} class is registered"))?;
                let set = send_id_id(objc::class::ptr(class) as Id, "setWithArray:", array as Id);
                objc::arc::release(array as Id);
                objc::arc::retain(set) as CFTypeRef
            }
            "NSString" | "NSMutableString" => {
                let text = archive
                    .string(uid)
                    .ok_or_else(|| format!("the {name} at {} has no NS.string", uid.0))?;
                let string = corefoundation::string::from_bytes(text.as_bytes(), false);
                if name == "NSMutableString" {
                    let copy = send_id(string as Id, "mutableCopy");
                    objc::arc::release(string as Id);
                    copy as CFTypeRef
                } else {
                    string
                }
            }
            "NSData" | "NSMutableData" => match archive.field(uid, "NS.data") {
                Some(Value::Data(bytes)) => collections::new_data(bytes.clone()),
                _ => return Err(format!("the {name} at {} has no NS.data", uid.0)),
            },
            "NSDate" => match archive.field(uid, "NS.time") {
                Some(Value::Real(time)) => {
                    corefoundation::propertylist::object_from_value(&Value::Date(*time))
                        .ok_or("no date class is registered")?
                }
                _ => return Err(format!("the NSDate at {} has no NS.time", uid.0)),
            },
            "NSNull" => {
                let class = class_named(c"NSNull").ok_or("no NSNull class is registered")?;
                objc::arc::retain(send_id(objc::class::ptr(class) as Id, "null")) as CFTypeRef
            }
            other => {
                return Err(format!(
                    "the archive holds an {other}, which unarchives itself through NSCoding, \
                     which this runtime does not implement"
                ));
            }
        };
        // The `$classes` list is data the guest wrote and a class mapping is the
        // guest's own substitution, so neither is evidence of what came out of
        // them: the object itself is. It has to be an instance of the class the
        // mapping resolved to, and of the class the archive declared when this
        // runtime registers one - otherwise an archive declaring an
        // `NSDictionary` could hand a caller an `NSString` to send dictionary
        // selectors to, which is what secure coding exists to stop.
        for declared in [name.as_str(), archived_name.as_str()] {
            let Some(class) = runtime_class(declared) else {
                continue;
            };
            // SAFETY: `object` is live, and `class` is a class this runtime has.
            if !unsafe { corefoundation::base::is_kind_of(object, class) } {
                let error = format!(
                    "the archive declares an {archived_name} but unarchives as {}",
                    class_name_of(object)
                );
                objc::arc::release(object as Id);
                return Err(error);
            }
        }
        Ok(object)
    }

    /// Whether the root object is of one of the classes the caller allowed.
    fn root_allowed(&self, uid: Uid) -> bool {
        if !self.restricted {
            return true;
        }
        let archive = self.archive;
        let classes: Vec<String> = match archive.value(uid) {
            Some(Value::String(_)) => vec!["NSString".to_owned()],
            Some(Value::Integer(_) | Value::Real(_) | Value::Bool(_)) => {
                vec!["NSNumber".to_owned()]
            }
            Some(Value::Data(_)) => vec!["NSData".to_owned()],
            _ => archive
                .classes(uid)
                .iter()
                .filter_map(Value::as_str)
                .map(|name| self.resolved_name(name))
                .collect(),
        };
        classes
            .iter()
            .any(|name| self.allowed.iter().any(|allowed| allowed == name))
    }

    /// Whether `object` really is one of the classes the caller allowed, by the
    /// object's inheritance rather than by any name an archive declared.
    ///
    /// A name the caller passed that this runtime does not register cannot be
    /// checked against an object, so only the registered ones speak: the caller
    /// passed class objects, which are registered by construction.
    fn allowed_object(&self, object: CFTypeRef) -> bool {
        if !self.restricted {
            return true;
        }
        self.allowed.iter().any(|name| {
            runtime_class(name).is_some_and(|class| {
                // SAFETY: `object` is live and `class` is one this runtime has.
                unsafe { corefoundation::base::is_kind_of(object, class) }
            })
        })
    }

    fn decode_top(&self, key: &str) -> Result<Id, String> {
        let Some(root) = self.archive.top(key) else {
            if self.restricted {
                return Err("the archive has no root object".to_owned());
            }
            return Ok(std::ptr::null_mut());
        };
        if !root.is_null() && !self.root_allowed(root) {
            let name = self.archive.class_name(root).unwrap_or("value");
            return Err(format!(
                "the root object is an {name}, which was not an allowed class"
            ));
        }
        let object = self.decode(root, 0)?;
        // A class mapping can resolve an allowed name to a disallowed object.
        if !object.is_null() && !self.allowed_object(object) {
            return Err(format!(
                "the root object unarchived as {}, which was not an allowed class",
                class_name_of(object)
            ));
        }
        Ok(objc::arc::autorelease(objc::arc::retain(object as Id)))
    }
}

/// The root object of the keyed archive `bytes`, autoreleased, if it and every
/// object it holds is of a class in `allowed` or a safe property-list class.
pub fn unarchive(bytes: &[u8], allowed: &[String]) -> Result<Id, String> {
    let classes = unarchiver_classes(None);
    unarchive_with_classes(bytes, allowed, &classes)
}

fn unarchive_with_classes(
    bytes: &[u8],
    allowed: &[String],
    classes: &ArchiveClassMap,
) -> Result<Id, String> {
    let archive = Archive::parse(bytes).map_err(|why| why.0)?;
    let decoded = Mutex::default();
    Decoder {
        archive: &archive,
        allowed,
        restricted: true,
        classes,
        decoded: &decoded,
    }
    .decode_top("root")
}

/// Report `why` through `error`, as the `...error:` methods do, and answer nil.
///
/// # Safety
///
/// `error` is null or a writable `NSError **`.
unsafe fn fail(error: *mut Id, code: i64, why: &str) -> Id {
    if !error.is_null() {
        // SAFETY: the caller's guarantee.
        unsafe { *error = crate::error::make(COCOA_ERROR_DOMAIN, code, why) };
    }
    std::ptr::null_mut()
}

/// `+[NSKeyedArchiver archivedDataWithRootObject:requiringSecureCoding:error:]`.
///
/// Every class this archives conforms to `NSSecureCoding`, so requiring it
/// changes nothing.
unsafe extern "C" fn archived_data(
    _class: Id,
    _sel: Sel,
    root: Id,
    _requiring_secure_coding: bool,
    error: *mut Id,
) -> Id {
    match archive(root) {
        Ok(bytes) => objc::arc::autorelease(collections::new_data(bytes) as Id),
        // SAFETY: the guest's `NSError **`.
        Err(why) => unsafe { fail(error, CODER_INVALID_VALUE_ERROR, &why) },
    }
}

fn names_of_classes(classes: &[Id]) -> Vec<String> {
    classes
        .iter()
        .filter_map(|&class| {
            // SAFETY: the guest passed class objects, or nil.
            unsafe { objc::class::from_ptr(class as *const objc::class::Class) }
                .map(|class| class.name_str().to_owned())
        })
        .collect()
}

/// # Safety
///
/// `data` is nil or an `NSData`; `error` is null or a writable `NSError **`.
unsafe fn unarchived(data: Id, allowed: &[Id], error: *mut Id) -> Id {
    // SAFETY: nil or an `NSData`, by the caller.
    let Some(bytes) = (unsafe { collections::data_ref(data as CFTypeRef) }) else {
        // SAFETY: the caller's `error`.
        return unsafe { fail(error, CODER_READ_CORRUPT_ERROR, "the data is not an NSData") };
    };
    match unarchive(bytes, &names_of_classes(allowed)) {
        Ok(object) => object,
        // SAFETY: the caller's `error`.
        Err(why) => unsafe { fail(error, CODER_READ_CORRUPT_ERROR, &why) },
    }
}

/// `+[NSKeyedUnarchiver unarchivedObjectOfClass:fromData:error:]`.
unsafe extern "C" fn unarchived_object_of_class(
    _class: Id,
    _sel: Sel,
    allowed: Id,
    data: Id,
    error: *mut Id,
) -> Id {
    // SAFETY: the guest's data and `NSError **`.
    unsafe { unarchived(data, &[allowed], error) }
}

/// `+[NSKeyedUnarchiver unarchivedObjectOfClasses:fromData:error:]`, whose
/// classes come as an `NSSet`.
unsafe extern "C" fn unarchived_object_of_classes(
    _class: Id,
    _sel: Sel,
    classes: Id,
    data: Id,
    error: *mut Id,
) -> Id {
    let all = send_id(classes, "allObjects");
    // SAFETY: `-allObjects` answers an array.
    let allowed: Vec<Id> = unsafe { collections::array(all as CFTypeRef) }
        .map(|array| array.values.iter().map(|value| *value as Id).collect())
        .unwrap_or_default();
    // SAFETY: the guest's data and `NSError **`.
    unsafe { unarchived(data, &allowed, error) }
}

pub(crate) fn install() {
    let archiver =
        corefoundation::base::register(c"NSKeyedArchiver", None, size_of::<usize>(), false);
    class_methods!(archiver, {
        "archivedDataWithRootObject:requiringSecureCoding:error:" => archived_data, c"@36@0:8@16c24^@28";
        "setClassName:forClass:" => set_class_name_global, c"v32@0:8@16#24";
        "classNameForClass:" => class_name_for_class_global, c"@24@0:8#16";
    });
    methods!(archiver, {
        "initForWritingWithMutableData:" => archiver_init_for_writing, c"@24@0:8@16";
        "encodeObject:forKey:" => archiver_encode_object, c"v32@0:8@16@24";
        "finishEncoding" => archiver_finish_encoding, c"v16@0:8";
        "setClassName:forClass:" => set_class_name_instance, c"v32@0:8@16#24";
        "classNameForClass:" => class_name_for_class_instance, c"@24@0:8#16";
        "dealloc" => archiver_dealloc, c"v16@0:8";
    });
    let unarchiver =
        corefoundation::base::register(c"NSKeyedUnarchiver", None, size_of::<usize>(), false);
    class_methods!(unarchiver, {
        "unarchivedObjectOfClass:fromData:error:" => unarchived_object_of_class, c"@40@0:8#16@24^@32";
        "unarchivedObjectOfClasses:fromData:error:" => unarchived_object_of_classes, c"@40@0:8@16@24^@32";
        "setClass:forClassName:" => set_class_global, c"v32@0:8#16@24";
        "classForClassName:" => class_for_class_name_global, c"#24@0:8@16";
    });
    methods!(unarchiver, {
        "initForReadingWithData:" => unarchiver_init_for_reading, c"@24@0:8@16";
        "decodeObjectForKey:" => unarchiver_decode_object, c"@24@0:8@16";
        "finishDecoding" => unarchiver_finish_decoding, c"v16@0:8";
        "setClass:forClassName:" => set_class_instance, c"v32@0:8#16@24";
        "classForClassName:" => class_for_class_name_instance, c"#24@0:8@16";
        "dealloc" => unarchiver_dealloc, c"v16@0:8";
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn string(text: &str) -> CFTypeRef {
        crate::string::from_str(text) as CFTypeRef
    }

    fn dictionary(pairs: &[(CFTypeRef, CFTypeRef)], mutable: bool) -> Id {
        collections::new_dictionary(
            pairs,
            Policy::from_key_callbacks(),
            Policy::from_type_callbacks(),
            mutable,
        ) as Id
    }

    fn allowed(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| (*name).to_owned()).collect()
    }

    fn value_of(object: Id) -> Value {
        // SAFETY: a live object of this runtime's.
        unsafe { corefoundation::propertylist::value_of(object as CFTypeRef) }.expect("a plist")
    }

    #[test]
    fn a_dictionary_of_property_list_values_survives_a_round_trip() {
        crate::bootstrap();
        let nested = collections::new_array(
            &[string("a"), collections::new_number(Number::Float(1.5))],
            Policy::from_type_callbacks(),
            false,
        );
        let root = dictionary(
            &[
                (string("name"), string("value")),
                (string("count"), collections::new_number(Number::Integer(7))),
                (string("flag"), collections::boolean(true)),
                (string("bytes"), collections::new_data(vec![1, 2, 3])),
                (string("list"), nested),
            ],
            false,
        );
        let bytes = archive(root).expect("an archive");
        let back = unarchive(&bytes, &allowed(&["NSDictionary"])).expect("the root");
        assert_eq!(value_of(back), value_of(root));
    }

    #[test]
    fn a_mutable_dictionary_comes_back_mutable() {
        crate::bootstrap();
        let root = dictionary(&[(string("k"), string("v"))], true);
        let bytes = archive(root).expect("an archive");
        let back = unarchive(&bytes, &allowed(&["NSDictionary"])).expect("the root");
        // SAFETY: the dictionary just unarchived.
        assert!(
            unsafe { collections::dictionary_view(back as CFTypeRef) }
                .expect("a dictionary")
                .mutable()
        );
    }

    /// The layout Foundation writes: `$null` first, strings inline, and a
    /// dictionary as `NS.keys`/`NS.objects` beside its `$class` record.
    #[test]
    fn decodes_an_archive_in_foundations_layout() {
        crate::bootstrap();
        let uid = Value::Uid;
        let class = |name: &str| {
            Value::Dictionary(BTreeMap::from([
                ("$classname".to_owned(), Value::String(name.to_owned())),
                (
                    "$classes".to_owned(),
                    Value::Array(vec![
                        Value::String(name.to_owned()),
                        Value::String("NSObject".to_owned()),
                    ]),
                ),
            ]))
        };
        let objects = vec![
            Value::String(NULL_MARKER.to_owned()),
            Value::Dictionary(BTreeMap::from([
                ("NS.keys".to_owned(), Value::Array(vec![uid(2)])),
                ("NS.objects".to_owned(), Value::Array(vec![uid(3)])),
                ("$class".to_owned(), uid(4)),
            ])),
            Value::String("token".to_owned()),
            Value::String("abc".to_owned()),
            class("NSDictionary"),
        ];
        let document = Value::Dictionary(BTreeMap::from([
            (
                "$archiver".to_owned(),
                Value::String("NSKeyedArchiver".to_owned()),
            ),
            ("$version".to_owned(), Value::Integer(ARCHIVE_VERSION)),
            (
                "$top".to_owned(),
                Value::Dictionary(BTreeMap::from([("root".to_owned(), uid(1))])),
            ),
            ("$objects".to_owned(), Value::Array(objects)),
        ]));
        let bytes = corefoundation::plist::write_binary(&document);
        let back = unarchive(&bytes, &allowed(&["NSDictionary"])).expect("the root");
        assert_eq!(
            value_of(back),
            Value::Dictionary(BTreeMap::from([(
                "token".to_owned(),
                Value::String("abc".to_owned())
            )]))
        );
    }

    #[test]
    fn refuses_a_root_of_a_class_not_allowed() {
        crate::bootstrap();
        let root = dictionary(&[(string("k"), string("v"))], false);
        let bytes = archive(root).expect("an archive");
        let refused = unarchive(&bytes, &allowed(&["NSArray"])).expect_err("not allowed");
        assert!(refused.contains("NSDictionary"), "{refused}");
    }

    #[test]
    fn refuses_to_archive_an_object_that_would_need_nscoding() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSUUID").expect("NSUUID");
        let object = send_id(objc::class::ptr(class) as Id, "UUID");
        let refused = archive(object).expect_err("no NSCoding");
        assert!(refused.contains("NSCoding"), "{refused}");
    }

    /// A class mapping may substitute a class only for one its substitute can
    /// stand in for: an `NSDate` that unarchives as an `NSNull` would hand the
    /// caller an object of a class it never allowed, whatever the archive says.
    #[test]
    fn a_class_mapping_cannot_substitute_an_unrelated_class() {
        let _serial = test_lock();
        crate::bootstrap();
        let _archiver_guard = ArchiverMappingsGuard;
        let _unarchiver_guard = UnarchiverMappingsGuard;
        let date_object = corefoundation::propertylist::object_from_value(&Value::Date(1234.5))
            .expect("an NSDate") as Id;
        let bytes = archive(date_object).expect("an archive");
        unarchiver_set_class(
            class_id(class(c"NSKeyedUnarchiver")),
            "setClass:forClassName:",
            Some(class(c"NSNull")),
            Some("NSDate"),
        );
        // Both classes are allowed, so it is the substitution itself - not the
        // allowed list - that the decoder has to refuse.
        let refused = unarchive(&bytes, &allowed(&["NSDate", "NSNull"]))
            .expect_err("an NSNull is not an NSDate");
        assert!(refused.contains("unarchives as"), "{refused}");
        objc::arc::release(date_object);
    }

    fn class(named: &std::ffi::CStr) -> &'static objc::class::Class {
        objc::class::lookup(named).expect("a registered class")
    }

    fn class_id(class: &'static objc::class::Class) -> Id {
        objc::class::ptr(class) as Id
    }

    fn test_lock() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    struct ArchiverMappingsGuard;

    impl Drop for ArchiverMappingsGuard {
        fn drop(&mut self) {
            lock(archiver_global_names()).clear();
            lock(archiver_instance_names()).clear();
        }
    }

    struct UnarchiverMappingsGuard;

    impl Drop for UnarchiverMappingsGuard {
        fn drop(&mut self) {
            lock(unarchiver_global_classes()).clear();
            lock(unarchiver_instance_classes()).clear();
        }
    }

    /// `void (id, SEL, id, id)` for the setters' `(id, Class)` pairs.
    unsafe fn send_void_id_id(receiver: Id, selector: &str, first: Id, second: Id) {
        // SAFETY: every selector sent here is `void (id, SEL, id, id)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Id) = std::mem::transmute(objc::msg::entry());
            f(receiver, objc::sel::get(selector), first, second);
        }
    }

    /// `void (id, SEL)` for the nullary finishing selectors.
    unsafe fn send_void(receiver: Id, selector: &str) {
        // SAFETY: every selector sent here is `void (id, SEL)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel) = std::mem::transmute(objc::msg::entry());
            f(receiver, objc::sel::get(selector));
        }
    }

    fn string_value(id: Id) -> Option<String> {
        if id.is_null() {
            return None;
        }
        // SAFETY: a live NSString this runtime made.
        let bytes = unsafe { crate::string::bytes(id) };
        Some(String::from_utf8_lossy(&bytes).into_owned())
    }

    fn archiver_set_class_name(
        receiver: Id,
        selector: &str,
        runtime_class: &'static objc::class::Class,
        name: Option<&str>,
    ) {
        let class_name = name
            .map(crate::string::from_str)
            .unwrap_or(std::ptr::null_mut());
        // SAFETY: the receiver is an archiver or its class, and `class_name` is
        // an NSString or nil.
        unsafe { send_void_id_id(receiver, selector, class_name, class_id(runtime_class)) };
        if !class_name.is_null() {
            objc::arc::release(class_name);
        }
    }

    fn unarchiver_set_class(
        receiver: Id,
        selector: &str,
        runtime_class: Option<&'static objc::class::Class>,
        name: Option<&str>,
    ) {
        let class_name = name
            .map(crate::string::from_str)
            .unwrap_or(std::ptr::null_mut());
        let target = runtime_class.map_or(std::ptr::null_mut(), class_id);
        // SAFETY: the receiver is an unarchiver or its class, and `class_name`
        // is an NSString or nil.
        unsafe { send_void_id_id(receiver, selector, target, class_name) };
        if !class_name.is_null() {
            objc::arc::release(class_name);
        }
    }

    fn unarchiver_class_for_name(receiver: Id, name: Option<&str>) -> Id {
        let Some(name) = name else {
            return send_id_id(receiver, "classForClassName:", std::ptr::null_mut());
        };
        let class_name = crate::string::from_str(name);
        let target = send_id_id(receiver, "classForClassName:", class_name);
        objc::arc::release(class_name);
        target
    }

    #[test]
    fn class_level_archiver_name_mappings_and_nil_removal() {
        let _serial = test_lock();
        crate::bootstrap();
        let _guard = ArchiverMappingsGuard;
        let archiver = class_id(class(c"NSKeyedArchiver"));
        let date = class(c"NSDate");

        let initial = send_id_id(archiver, "classNameForClass:", class_id(date));
        assert!(initial.is_null());

        archiver_set_class_name(
            archiver,
            "setClassName:forClass:",
            date,
            Some("RosemaryDate"),
        );
        let mapped = send_id_id(archiver, "classNameForClass:", class_id(date));
        assert_eq!(string_value(mapped).as_deref(), Some("RosemaryDate"));

        archiver_set_class_name(archiver, "setClassName:forClass:", date, None);
        let removed = send_id_id(archiver, "classNameForClass:", class_id(date));
        assert!(removed.is_null());

        // A nil class is a safe no-op and a nil query answers nil.
        let name = crate::string::from_str("IgnoredDate");
        // SAFETY: setter with nil class.
        unsafe {
            send_void_id_id(
                archiver,
                "setClassName:forClass:",
                name,
                std::ptr::null_mut(),
            )
        };
        objc::arc::release(name);
        assert!(send_id_id(archiver, "classNameForClass:", std::ptr::null_mut()).is_null());
    }

    #[test]
    fn instance_archiver_name_mappings_fall_back_to_class_level() {
        let _serial = test_lock();
        crate::bootstrap();
        let _guard = ArchiverMappingsGuard;
        let archiver_class = class(c"NSKeyedArchiver");
        let archiver = class_id(archiver_class);
        let date = class(c"NSDate");

        let instance = send_id(objc::object::create_instance(archiver_class, 0), "init");
        archiver_set_class_name(archiver, "setClassName:forClass:", date, Some("GlobalDate"));
        let inherited = send_id_id(instance, "classNameForClass:", class_id(date));
        assert_eq!(string_value(inherited).as_deref(), Some("GlobalDate"));

        archiver_set_class_name(instance, "setClassName:forClass:", date, Some("LocalDate"));
        let local = send_id_id(instance, "classNameForClass:", class_id(date));
        assert_eq!(string_value(local).as_deref(), Some("LocalDate"));
        let global = send_id_id(archiver, "classNameForClass:", class_id(date));
        assert_eq!(string_value(global).as_deref(), Some("GlobalDate"));

        archiver_set_class_name(instance, "setClassName:forClass:", date, None);
        let fallback = send_id_id(instance, "classNameForClass:", class_id(date));
        assert_eq!(string_value(fallback).as_deref(), Some("GlobalDate"));

        archiver_set_class_name(archiver, "setClassName:forClass:", date, None);
        assert!(send_id_id(instance, "classNameForClass:", class_id(date)).is_null());

        // The instance's mappings go with the instance.
        archiver_set_class_name(instance, "setClassName:forClass:", date, Some("LocalDate"));
        assert!(lock(archiver_instance_names()).contains_key(&(instance as usize)));
        objc::arc::release(instance);
        assert!(!lock(archiver_instance_names()).contains_key(&(instance as usize)));
    }

    #[test]
    fn class_level_unarchiver_class_mappings_and_nil_removal() {
        let _serial = test_lock();
        crate::bootstrap();
        let _guard = UnarchiverMappingsGuard;
        let unarchiver = class_id(class(c"NSKeyedUnarchiver"));
        let date = class(c"NSDate");
        let null = class(c"NSNull");

        assert!(unarchiver_class_for_name(unarchiver, Some("RosemaryDate")).is_null());

        unarchiver_set_class(
            unarchiver,
            "setClass:forClassName:",
            Some(date),
            Some("RosemaryDate"),
        );
        assert_eq!(
            unarchiver_class_for_name(unarchiver, Some("RosemaryDate")),
            class_id(date)
        );

        // Replacing and then removing with a nil class.
        unarchiver_set_class(
            unarchiver,
            "setClass:forClassName:",
            Some(null),
            Some("RosemaryDate"),
        );
        assert_eq!(
            unarchiver_class_for_name(unarchiver, Some("RosemaryDate")),
            class_id(null)
        );
        unarchiver_set_class(
            unarchiver,
            "setClass:forClassName:",
            None,
            Some("RosemaryDate"),
        );
        assert!(unarchiver_class_for_name(unarchiver, Some("RosemaryDate")).is_null());

        // A nil archived name is a safe no-op and a nil query answers nil.
        unarchiver_set_class(unarchiver, "setClass:forClassName:", Some(date), None);
        assert!(unarchiver_class_for_name(unarchiver, None).is_null());
    }

    #[test]
    fn instance_unarchiver_class_mappings_fall_back_to_class_level() {
        let _serial = test_lock();
        crate::bootstrap();
        let _guard = UnarchiverMappingsGuard;
        let unarchiver_class = class(c"NSKeyedUnarchiver");
        let unarchiver = class_id(unarchiver_class);
        let date = class(c"NSDate");
        let null = class(c"NSNull");

        let instance = send_id(objc::object::create_instance(unarchiver_class, 0), "init");
        unarchiver_set_class(
            unarchiver,
            "setClass:forClassName:",
            Some(date),
            Some("RosemaryDate"),
        );
        assert_eq!(
            unarchiver_class_for_name(instance, Some("RosemaryDate")),
            class_id(date)
        );

        unarchiver_set_class(
            instance,
            "setClass:forClassName:",
            Some(null),
            Some("RosemaryDate"),
        );
        assert_eq!(
            unarchiver_class_for_name(instance, Some("RosemaryDate")),
            class_id(null)
        );
        assert_eq!(
            unarchiver_class_for_name(unarchiver, Some("RosemaryDate")),
            class_id(date)
        );

        unarchiver_set_class(
            instance,
            "setClass:forClassName:",
            None,
            Some("RosemaryDate"),
        );
        assert_eq!(
            unarchiver_class_for_name(instance, Some("RosemaryDate")),
            class_id(date)
        );

        unarchiver_set_class(
            instance,
            "setClass:forClassName:",
            Some(null),
            Some("RosemaryDate"),
        );
        assert!(lock(unarchiver_instance_classes()).contains_key(&(instance as usize)));
        objc::arc::release(instance);
        assert!(!lock(unarchiver_instance_classes()).contains_key(&(instance as usize)));
    }

    #[test]
    fn archiver_and_unarchiver_mappings_round_trip() {
        let _serial = test_lock();
        crate::bootstrap();
        let _archiver_guard = ArchiverMappingsGuard;
        let _unarchiver_guard = UnarchiverMappingsGuard;
        let archiver = class_id(class(c"NSKeyedArchiver"));
        let unarchiver = class_id(class(c"NSKeyedUnarchiver"));
        let date = class(c"NSDate");

        archiver_set_class_name(
            archiver,
            "setClassName:forClass:",
            date,
            Some("RosemaryDate"),
        );

        let date_object = corefoundation::propertylist::object_from_value(&Value::Date(1234.5))
            .expect("an NSDate") as Id;
        let bytes = archive(date_object).expect("an archive");
        let parsed = Archive::parse(&bytes).expect("a keyed archive");
        let root = parsed.root().expect("a root");
        assert_eq!(parsed.class_name(root), Some("RosemaryDate"));
        assert!(parsed.is_kind_of(root, "RosemaryDate"));
        assert!(parsed.is_kind_of(root, "NSObject"));

        let refused = unarchive(&bytes, &allowed(&["NSDate"])).expect_err("not yet mapped");
        assert!(refused.contains("RosemaryDate"), "{refused}");

        unarchiver_set_class(
            unarchiver,
            "setClass:forClassName:",
            Some(date),
            Some("RosemaryDate"),
        );
        let back = unarchive(&bytes, &allowed(&["NSDate"])).expect("the date");
        assert_eq!(value_of(back), Value::Date(1234.5));

        // Instance mappings also feed the same resolution path.
        unarchiver_set_class(
            unarchiver,
            "setClass:forClassName:",
            None,
            Some("RosemaryDate"),
        );
        let unarchiver_class = class(c"NSKeyedUnarchiver");
        let instance = send_id(objc::object::create_instance(unarchiver_class, 0), "init");
        unarchiver_set_class(
            instance,
            "setClass:forClassName:",
            Some(date),
            Some("RosemaryDate"),
        );
        let classes = unarchiver_classes(Some(instance));
        let mapped = unarchive_with_classes(&bytes, &allowed(&["NSDate"]), &classes)
            .expect("the date through an instance mapping");
        assert_eq!(value_of(mapped), Value::Date(1234.5));
        objc::arc::release(instance);

        objc::arc::release(date_object);
    }

    #[test]
    fn coders_release_objects_outside_the_registry_locks() {
        use std::sync::atomic::{AtomicBool, Ordering};
        let _serial = test_lock();
        crate::bootstrap();
        struct Probe(Arc<AtomicBool>, fn() -> bool);
        impl Drop for Probe {
            fn drop(&mut self) {
                self.0.store((self.1)(), Ordering::SeqCst);
            }
        }
        let unlocked = Arc::new(AtomicBool::new(false));
        let probe = crate::boxed::make(
            crate::boxed::register::<Probe>(c"RosemaryArchiverReleaseProbe", None),
            Probe(unlocked.clone(), || archiver_writing().try_lock().is_ok()),
        );
        let writer = objc::object::create_instance(class(c"NSKeyedArchiver"), 0);
        let data = collections::new_data(Vec::new()) as Id;
        let key = crate::string::from_str("item");
        send_id_id(writer, "initForWritingWithMutableData:", data);
        // SAFETY: only retain the probe; this archive is never finished.
        unsafe { send_void_id_id(writer, "encodeObject:forKey:", probe, key) };
        objc::arc::release(probe);
        objc::arc::release(writer);
        assert!(unlocked.load(Ordering::SeqCst));
        objc::arc::release(key);
        objc::arc::release(data);

        let unlocked = Arc::new(AtomicBool::new(false));
        let data = crate::boxed::make(
            crate::boxed::register::<Probe>(
                c"RosemaryUnarchiverReleaseProbe",
                Some(class(c"NSData")),
            ),
            Probe(unlocked.clone(), || unarchiver_reading().try_lock().is_ok()),
        );
        let reader = objc::object::create_instance(class(c"NSKeyedUnarchiver"), 0);
        send_id_id(reader, "initForReadingWithData:", data);
        objc::arc::release(data);
        objc::arc::release(reader);
        assert!(unlocked.load(Ordering::SeqCst));
    }

    #[test]
    fn instance_coders_preserve_distinct_top_keys_and_explicit_nil() {
        let _serial = test_lock();
        crate::bootstrap();
        let writer = objc::object::create_instance(class(c"NSKeyedArchiver"), 0);
        let reader = objc::object::create_instance(class(c"NSKeyedUnarchiver"), 0);
        let data = collections::new_data(Vec::new()) as Id;
        let [root, other, absent, empty, first, second] =
            ["root", "item", "missing", "empty", "one", "two"].map(crate::string::from_str);
        send_id_id(writer, "initForWritingWithMutableData:", data);
        // SAFETY: fresh objects and the archiver's own selectors.
        unsafe {
            send_void_id_id(writer, "encodeObject:forKey:", first, root);
            send_void_id_id(writer, "encodeObject:forKey:", second, other);
            send_void_id_id(writer, "encodeObject:forKey:", std::ptr::null_mut(), empty);
            send_void(writer, "finishEncoding");
        }
        // SAFETY: the finished archive stays immutable until the final release.
        let archive =
            Archive::parse(unsafe { collections::data_ref(data.cast()).unwrap() }).unwrap();
        assert_eq!(archive.top("empty"), Some(Uid(0)));
        assert!(archive.top("item").is_some());
        send_id_id(reader, "initForReadingWithData:", data);
        let read = |key| string_value(send_id_id(reader, "decodeObjectForKey:", key));
        assert_eq!(read(root).as_deref(), Some("one"));
        assert_eq!(read(other).as_deref(), Some("two"));
        assert_eq!(read(empty), None);
        assert_eq!(read(absent), None);
        for object in [
            reader, writer, data, root, other, absent, empty, first, second,
        ] {
            objc::arc::release(object);
        }
    }

    #[test]
    fn top_keys_sharing_a_mutable_array_observe_the_same_mutations() {
        let _serial = test_lock();
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let writer = objc::object::create_instance(class(c"NSKeyedArchiver"), 0);
        let reader = objc::object::create_instance(class(c"NSKeyedUnarchiver"), 0);
        let data = collections::new_data(Vec::new()) as Id;
        let array = collections::new_array(&[], Policy::from_type_callbacks(), true) as Id;
        let [key_a, key_b, item] = ["a", "b", "item"].map(crate::string::from_str);
        send_id_id(writer, "initForWritingWithMutableData:", data);
        // SAFETY: fresh objects and the archiver's own selectors.
        unsafe {
            send_void_id_id(writer, "encodeObject:forKey:", array, key_a);
            send_void_id_id(writer, "encodeObject:forKey:", array, key_b);
            send_void(writer, "finishEncoding");
        }
        send_id_id(reader, "initForReadingWithData:", data);
        let a = send_id_id(reader, "decodeObjectForKey:", key_a);
        let b = send_id_id(reader, "decodeObjectForKey:", key_b);
        assert!(!a.is_null());
        assert_eq!(a, b);
        // SAFETY: -[NSMutableArray addObject:] takes one id and returns void.
        unsafe { objc::msg_send!(a, objc::sel::get("addObject:"), item => Id; ()) };
        assert_eq!(send_id(b, "firstObject"), item);
        objc::arc::release(reader);
        assert_eq!(send_id(b, "firstObject"), item);
        objc::arc::pool_pop(pool);
        for object in [writer, data, array, key_a, key_b, item] {
            objc::arc::release(object);
        }
    }

    #[test]
    fn a_nested_uid_is_shared_only_within_one_reading_session() {
        let _serial = test_lock();
        crate::bootstrap();
        let reader = objc::object::create_instance(class(c"NSKeyedUnarchiver"), 0);
        let child = collections::new_array(&[], Policy::from_type_callbacks(), true);
        let parent = collections::new_array(&[child], Policy::from_type_callbacks(), false);
        let bytes = archive_entries(
            [
                ("parent".to_owned(), parent as Id),
                ("child".to_owned(), child as Id),
            ],
            &ClassNameMap::new(),
        )
        .unwrap();
        let data = collections::new_data(bytes) as Id;
        let [parent_key, child_key] = ["parent", "child"].map(crate::string::from_str);
        send_id_id(reader, "initForReadingWithData:", data);
        let pool = objc::arc::pool_push();
        let outer = send_id_id(reader, "decodeObjectForKey:", parent_key);
        let nested = send_id(outer, "firstObject");
        assert!(!nested.is_null());
        objc::arc::pool_pop(pool);

        let pool = objc::arc::pool_push();
        let direct = send_id_id(reader, "decodeObjectForKey:", child_key);
        assert_eq!(direct, nested);
        send_id_id(reader, "initForReadingWithData:", data);
        let fresh = send_id_id(reader, "decodeObjectForKey:", child_key);
        assert!(!fresh.is_null());
        assert_ne!(fresh, direct);
        objc::arc::pool_pop(pool);
        for object in [
            reader,
            data,
            parent_key,
            child_key,
            parent as Id,
            child as Id,
        ] {
            objc::arc::release(object);
        }
    }

    #[test]
    fn instance_archiver_writes_with_its_own_class_name_mapping() {
        let _serial = test_lock();
        crate::bootstrap();
        let _guard = ArchiverMappingsGuard;
        let archiver_class = class(c"NSKeyedArchiver");
        let archiver = class_id(archiver_class);
        let date = class(c"NSDate");

        // A class-level mapping, which the class convenience path uses.
        archiver_set_class_name(archiver, "setClassName:forClass:", date, Some("GlobalDate"));

        let instance = objc::object::create_instance(archiver_class, 0);
        let data = collections::new_data(Vec::new()) as Id;
        let date_object = corefoundation::propertylist::object_from_value(&Value::Date(1234.5))
            .expect("an NSDate") as Id;
        let key = crate::string::from_str("root");
        // The instance's own mapping differs from the class-level one.
        archiver_set_class_name(
            instance,
            "setClassName:forClass:",
            date,
            Some("InstanceDate"),
        );
        // SAFETY: fresh objects and the archiver's own selectors.
        unsafe {
            send_id_id(instance, "initForWritingWithMutableData:", data);
            send_void_id_id(instance, "encodeObject:forKey:", date_object, key);
            send_void(instance, "finishEncoding");
        }

        // SAFETY: the archiver's own mutable data.
        let bytes = unsafe { collections::data_ref(data as CFTypeRef) }.expect("archived bytes");
        let parsed = Archive::parse(bytes).expect("a keyed archive");
        let root = parsed.root().expect("a root");
        assert_eq!(parsed.class_name(root), Some("InstanceDate"));

        // The class convenience path reads only the class-level map.
        let class_bytes = archive(date_object).expect("an archive");
        let class_parsed = Archive::parse(&class_bytes).expect("a keyed archive");
        let class_root = class_parsed.root().expect("a root");
        assert_eq!(class_parsed.class_name(class_root), Some("GlobalDate"));

        objc::arc::release(key);
        objc::arc::release(date_object);
        objc::arc::release(data);
        objc::arc::release(instance);
    }

    #[test]
    fn instance_unarchiver_reads_with_its_own_class_mapping() {
        let _serial = test_lock();
        crate::bootstrap();
        let _archiver_guard = ArchiverMappingsGuard;
        let _unarchiver_guard = UnarchiverMappingsGuard;
        let date = class(c"NSDate");
        let archiver = class_id(class(c"NSKeyedArchiver"));
        let unarchiver_class = class(c"NSKeyedUnarchiver");

        // An archive whose root declares "RosemaryDate".
        archiver_set_class_name(
            archiver,
            "setClassName:forClass:",
            date,
            Some("RosemaryDate"),
        );
        let date_object = corefoundation::propertylist::object_from_value(&Value::Date(1234.5))
            .expect("an NSDate") as Id;
        let bytes = archive(date_object).expect("an archive");
        archiver_set_class_name(archiver, "setClassName:forClass:", date, None);

        // With no mapping the class-level unarchiver refuses the name.
        assert!(unarchive(&bytes, &allowed(&["NSDate"])).is_err());

        let instance = objc::object::create_instance(unarchiver_class, 0);
        let data = collections::new_data(bytes.clone()) as Id;
        let key = crate::string::from_str("root");
        unarchiver_set_class(
            instance,
            "setClass:forClassName:",
            Some(date),
            Some("RosemaryDate"),
        );
        // SAFETY: fresh objects and the unarchiver's own selectors.
        unsafe {
            send_id_id(instance, "initForReadingWithData:", data);
            let decoded = send_id_id(instance, "decodeObjectForKey:", key);
            assert_eq!(value_of(decoded), Value::Date(1234.5));
            send_void(instance, "finishDecoding");
        }

        // The class-level path still cannot resolve the name.
        assert!(unarchive(&bytes, &allowed(&["NSDate"])).is_err());

        objc::arc::release(key);
        objc::arc::release(date_object);
        objc::arc::release(data);
        objc::arc::release(instance);
    }
}
