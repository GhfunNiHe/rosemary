//! `<launch.h>`, the deprecated interface to launchd.
//!
//! A message is a tree of `launch_data_t`, built and taken apart here. Sending
//! one is refused: the host's own launchd knows nothing of a prefix's jobs, and
//! asking it would answer about the user's.

use std::collections::BTreeMap;
use std::ffi::{CStr, CString, c_char, c_int, c_longlong};
use std::sync::Mutex;

/// `launch_data_type_t`, from Darwin's `<launch.h>`.
#[repr(u32)]
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum LaunchDataType {
    Dictionary = 1,
    Array = 2,
    Fd = 3,
    Integer = 4,
    Real = 5,
    Bool = 6,
    String = 7,
    Opaque = 8,
    Errno = 9,
    MachPort = 10,
}

impl LaunchDataType {
    fn from_raw(raw: u32) -> Option<LaunchDataType> {
        Some(match raw {
            1 => LaunchDataType::Dictionary,
            2 => LaunchDataType::Array,
            3 => LaunchDataType::Fd,
            4 => LaunchDataType::Integer,
            5 => LaunchDataType::Real,
            6 => LaunchDataType::Bool,
            7 => LaunchDataType::String,
            8 => LaunchDataType::Opaque,
            9 => LaunchDataType::Errno,
            10 => LaunchDataType::MachPort,
            _ => return None,
        })
    }
}

/// A `launch_data_t`. A dictionary keeps its entries; a string keeps its
/// bytes; the scalar kinds keep their value or exist so an alloc of them is
/// still a live object.
pub struct LaunchData {
    kind: LaunchDataType,
    integer: c_longlong,
    errno: c_int,
    // Retained for ownership/free and test inspection; no string getter is exported.
    #[allow(dead_code)]
    string: Option<CString>,
    parent: Option<usize>,
    dict: BTreeMap<CString, usize>,
}

// Opaque handles are never dereferenced or recycled after free.
struct Registry {
    last: usize,
    nodes: BTreeMap<usize, LaunchData>,
}

static REGISTRY: Mutex<Registry> = Mutex::new(Registry {
    last: 0,
    nodes: BTreeMap::new(),
});

impl Registry {
    fn insert(&mut self, dict: usize, value: usize, key: CString) -> bool {
        let Some(child) = self.nodes.get(&value) else {
            return false;
        };
        if dict == value
            || child.parent.is_some()
            || !self
                .nodes
                .get(&dict)
                .is_some_and(|d| d.kind == LaunchDataType::Dictionary)
        {
            return false;
        }
        // Only a nonempty subtree can already contain the destination.
        if !child.dict.is_empty() {
            let mut ancestor = self.nodes[&dict].parent;
            while let Some(id) = ancestor {
                if id == value {
                    return false;
                }
                ancestor = self.nodes[&id].parent;
            }
        }
        self.nodes.get_mut(&value).unwrap().parent = Some(dict);
        if let Some(old) = self.nodes.get_mut(&dict).unwrap().dict.insert(key, value) {
            self.free_tree(old);
        }
        true
    }

    fn free_tree(&mut self, root: usize) {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if let Some(node) = self.nodes.remove(&id) {
                stack.extend(node.dict.into_values());
            }
        }
    }
}

fn allocate(kind: LaunchDataType, string: Option<CString>) -> *mut LaunchData {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    let Some(id) = registry.last.checked_add(1) else {
        crate::errno::set(libc::ENOMEM);
        return std::ptr::null_mut();
    };
    registry.last = id;
    registry.nodes.insert(
        id,
        LaunchData {
            kind,
            integer: 0,
            errno: 0,
            string,
            parent: None,
            dict: BTreeMap::new(),
        },
    );
    std::ptr::without_provenance_mut(id)
}

/// `launch_data_t launch_data_alloc(launch_data_type_t)`.
pub unsafe extern "C" fn launch_data_alloc(kind: u32) -> *mut LaunchData {
    let Some(kind) = LaunchDataType::from_raw(kind) else {
        crate::errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    };
    allocate(kind, None)
}

/// `launch_data_t launch_data_new_string(const char *)`.
///
/// # Safety
///
/// `value` must be null or a NUL-terminated string.
pub unsafe extern "C" fn launch_data_new_string(value: *const c_char) -> *mut LaunchData {
    if value.is_null() {
        crate::errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's NUL-terminated string, copied before returning.
    let text = unsafe { CStr::from_ptr(value) }.to_owned();
    allocate(LaunchDataType::String, Some(text))
}

/// `void launch_data_free(launch_data_t)`: the value and all it holds.
pub unsafe extern "C" fn launch_data_free(data: *mut LaunchData) {
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if registry
        .nodes
        .get(&data.addr())
        .is_some_and(|node| node.parent.is_none())
    {
        registry.free_tree(data.addr());
    }
}

/// `launch_data_type_t launch_data_get_type(const launch_data_t)`.
pub unsafe extern "C" fn launch_data_get_type(data: *const LaunchData) -> u32 {
    if data.is_null() {
        return 0;
    }
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    registry
        .nodes
        .get(&data.addr())
        .map_or(0, |node| node.kind as u32)
}

/// `bool launch_data_dict_insert(launch_data_t dict, const launch_data_t value,
/// const char *key)`: takes `value` over and replaces what the key held.
///
/// # Safety
///
/// `key` must be null or a NUL-terminated string.
pub unsafe extern "C" fn launch_data_dict_insert(
    dict: *mut LaunchData,
    value: *mut LaunchData,
    key: *const c_char,
) -> bool {
    if dict.is_null() || value.is_null() || key.is_null() {
        crate::errno::set(libc::EINVAL);
        return false;
    }
    // SAFETY: the caller's NUL-terminated key.
    let key = unsafe { CStr::from_ptr(key) }.to_owned();
    let mut registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if !registry.insert(dict.addr(), value.addr(), key) {
        crate::errno::set(libc::EINVAL);
        return false;
    }
    true
}

/// `launch_data_t launch_data_dict_lookup(const launch_data_t, const char *)`,
/// a value the dictionary still owns.
///
/// # Safety
///
/// `key` must be null or a NUL-terminated string.
pub unsafe extern "C" fn launch_data_dict_lookup(
    dict: *const LaunchData,
    key: *const c_char,
) -> *mut LaunchData {
    if dict.is_null() || key.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's NUL-terminated key.
    let key = unsafe { CStr::from_ptr(key) };
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    registry
        .nodes
        .get(&dict.addr())
        .filter(|node| node.kind == LaunchDataType::Dictionary)
        .and_then(|node| node.dict.get(key))
        .map_or(std::ptr::null_mut(), |&id| {
            std::ptr::without_provenance_mut(id)
        })
}

/// `long long launch_data_get_integer(const launch_data_t)`.
pub unsafe extern "C" fn launch_data_get_integer(data: *const LaunchData) -> c_longlong {
    if data.is_null() {
        return 0;
    }
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    registry
        .nodes
        .get(&data.addr())
        .filter(|node| node.kind == LaunchDataType::Integer)
        .map_or(0, |node| node.integer)
}

/// `int launch_data_get_errno(const launch_data_t)`.
pub unsafe extern "C" fn launch_data_get_errno(data: *const LaunchData) -> c_int {
    if data.is_null() {
        return 0;
    }
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    registry
        .nodes
        .get(&data.addr())
        .filter(|node| node.kind == LaunchDataType::Errno)
        .map_or(0, |node| node.errno)
}

/// `launch_data_t launch_msg(const launch_data_t)`.
///
/// FIXME (ACCURACY): no launchd daemon exists here to answer; the request
/// is left to the caller to free, as on Darwin.
pub unsafe extern "C" fn launch_msg(request: *const LaunchData) -> *mut LaunchData {
    if request.is_null() {
        crate::errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    }
    let registry = REGISTRY.lock().unwrap_or_else(|e| e.into_inner());
    if !registry
        .nodes
        .get(&request.addr())
        .is_some_and(|node| node.kind == LaunchDataType::Dictionary)
    {
        crate::errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    }
    crate::errno::set(libc::ENOTCONN);
    std::ptr::null_mut()
}

exports::exports! {
    functions in crate::library::XPC {
        "launch_data_alloc" => launch_data_alloc,
        "launch_data_new_string" => launch_data_new_string,
        "launch_data_free" => launch_data_free,
        "launch_data_get_type" => launch_data_get_type,
        "launch_data_dict_insert" => launch_data_dict_insert,
        "launch_data_dict_lookup" => launch_data_dict_lookup,
        "launch_data_get_integer" => launch_data_get_integer,
        "launch_data_get_errno" => launch_data_get_errno,
        "launch_msg" => launch_msg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live(data: *const LaunchData) -> bool {
        REGISTRY.lock().unwrap().nodes.contains_key(&data.addr())
    }

    fn string_value(data: *const LaunchData) -> Option<CString> {
        REGISTRY
            .lock()
            .unwrap()
            .nodes
            .get(&data.addr())
            .and_then(|node| node.string.clone())
    }

    #[test]
    fn launch_types_match_the_sdk() {
        use LaunchDataType::*;
        for (raw, kind) in [
            (1, Dictionary),
            (2, Array),
            (3, Fd),
            (4, Integer),
            (5, Real),
            (6, Bool),
            (7, String),
            (8, Opaque),
            (9, Errno),
            (10, MachPort),
        ] {
            assert_eq!(kind as u32, raw);
            assert!(LaunchDataType::from_raw(raw) == Some(kind));
        }
    }

    #[test]
    fn a_dictionary_replaces_the_value_of_a_key() {
        // SAFETY: live values of this module's, freed once with their owner.
        unsafe {
            let dict = launch_data_alloc(LaunchDataType::Dictionary as u32);
            for text in [c"first", c"second"] {
                let value = launch_data_new_string(text.as_ptr());
                assert!(launch_data_dict_insert(dict, value, c"Label".as_ptr()));
            }
            let held = launch_data_dict_lookup(dict, c"Label".as_ptr());
            assert_eq!(launch_data_get_type(held), LaunchDataType::String as u32);
            assert_eq!(string_value(held).as_deref(), Some(c"second"));
            assert!(launch_data_dict_lookup(dict, c"PID".as_ptr()).is_null());
            launch_data_free(dict);
        }
    }

    #[test]
    fn a_launch_dictionary_holds_and_frees_a_string() {
        let dictionary = LaunchDataType::Dictionary as u32;
        let string = LaunchDataType::String as u32;
        // SAFETY: constructors take only literal strings; the dictionary takes
        // ownership of what is inserted.
        unsafe {
            let dict = launch_data_alloc(dictionary);
            assert!(!dict.is_null());
            let value = launch_data_new_string(c"steam".as_ptr());
            assert!(!value.is_null());
            assert!(launch_data_dict_insert(dict, value, c"key".as_ptr()));

            // Inserting into a non-dictionary is refused without taking value.
            let not_a_dict = launch_data_alloc(string);
            let other = launch_data_new_string(c"x".as_ptr());
            assert!(!launch_data_dict_insert(not_a_dict, other, c"key".as_ptr()));
            launch_data_free(other);
            launch_data_free(not_a_dict);

            launch_data_free(dict);
        }
    }

    #[test]
    fn launch_msg_reports_a_missing_daemon() {
        let dictionary = LaunchDataType::Dictionary as u32;
        // SAFETY: a live dictionary request that the caller still frees.
        unsafe {
            let request = launch_data_alloc(dictionary);
            assert!(launch_msg(request).is_null());
            assert_eq!(crate::errno::get(), libc::ENOTCONN);
            launch_data_free(request);
        }
    }

    #[test]
    fn replacing_a_key_releases_its_old_subtree() {
        // SAFETY: live handles and literal keys.
        unsafe {
            let dict = launch_data_alloc(LaunchDataType::Dictionary as u32);
            let old = launch_data_alloc(LaunchDataType::Dictionary as u32);
            let leaf = launch_data_new_string(c"leaf".as_ptr());
            let new = launch_data_new_string(c"new".as_ptr());
            assert!(launch_data_dict_insert(old, leaf, c"child".as_ptr()));
            assert!(launch_data_dict_insert(dict, old, c"key".as_ptr()));
            assert!(launch_data_dict_insert(dict, new, c"key".as_ptr()));
            assert!(!live(old) && !live(leaf) && live(new));
            launch_data_free(dict);
            assert!(!live(new));
        }
    }

    #[test]
    fn ownership_excludes_cycles_aliases_and_freeing_a_borrowed_child() {
        // SAFETY: rejected handles are checked without dereferencing them.
        unsafe {
            let root = launch_data_alloc(LaunchDataType::Dictionary as u32);
            let child = launch_data_alloc(LaunchDataType::Dictionary as u32);
            let other = launch_data_alloc(LaunchDataType::Dictionary as u32);
            assert!(!launch_data_dict_insert(root, root, c"self".as_ptr()));
            assert!(launch_data_dict_insert(root, child, c"child".as_ptr()));
            assert!(!launch_data_dict_insert(child, root, c"cycle".as_ptr()));
            assert!(!launch_data_dict_insert(root, child, c"alias".as_ptr()));
            assert!(!launch_data_dict_insert(other, child, c"alias".as_ptr()));
            launch_data_free(child);
            assert!(live(child));
            launch_data_free(root);
            launch_data_free(root);
            launch_data_free(child);
            assert!(!live(child));
            launch_data_free(other);
        }
    }

    #[test]
    fn deeply_nested_dictionaries_free_without_recursion() {
        const DEPTH: usize = 16_384;
        // SAFETY: every new node is transferred once, then freed by the root.
        unsafe {
            let root = launch_data_alloc(LaunchDataType::Dictionary as u32);
            let mut parent = root;
            for _ in 0..DEPTH {
                let next = launch_data_alloc(LaunchDataType::Dictionary as u32);
                assert!(launch_data_dict_insert(parent, next, c"next".as_ptr()));
                parent = next;
            }
            launch_data_free(root);
            assert!(!live(parent));
        }
    }
}
