//! libxpc, which Apple has never released, over this crate's Mach ports.
//!
//! The objects are in [`object`] and [`collection`], the wire format in
//! [`codec`] and connections in [`connection`].

pub mod codec;
pub mod collection;
pub mod connection;
pub mod object;

use std::ffi::{CStr, c_char};

use collection::*;
use connection::*;
use object::*;

/// The legacy launchd data API, which `libsteam_api.dylib` imports.
///
/// launchd does not run on this host, so `launch_msg` always reports failure.
/// Its data objects still build, insert and free as a caller expects.
mod launch {
    use std::collections::BTreeMap;
    use std::ffi::{CStr, CString, c_char};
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
    /// bytes; the scalar kinds exist so an alloc of them is still a live object.
    pub struct LaunchData {
        kind: LaunchDataType,
        // Retained for ownership/free only; no getter is exported here.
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
    pub unsafe extern "C" fn launch_data_new_string(value: *const c_char) -> *mut LaunchData {
        if value.is_null() {
            crate::errno::set(libc::EINVAL);
            return std::ptr::null_mut();
        }
        // SAFETY: the caller's NUL-terminated string, copied before returning.
        let text = unsafe { CStr::from_ptr(value) }.to_owned();
        allocate(LaunchDataType::String, Some(text))
    }

    /// `bool launch_data_dict_insert(launch_data_t dict, launch_data_t value,
    /// const char *key)`.
    ///
    /// The dictionary takes ownership of `value`, freeing it with itself.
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

    /// `void launch_data_free(launch_data_t)`.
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

    #[cfg(test)]
    mod tests {
        use super::*;

        fn live(data: *mut LaunchData) -> bool {
            REGISTRY.lock().unwrap().nodes.contains_key(&data.addr())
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

    /// `launch_data_t launch_msg(launch_data_t request)`.
    ///
    /// launchd does not run here, so there is no daemon to answer. Report the
    /// missing connection rather than hand back a fabricated reply.
    pub unsafe extern "C" fn launch_msg(request: *mut LaunchData) -> *mut LaunchData {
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
        // FIXME (ACCURACY): no launchd daemon exists here to answer; the request
        // is left to the caller to free, as on Darwin.
        crate::errno::set(libc::ENOTCONN);
        std::ptr::null_mut()
    }
}

/// A `const char *const` data symbol, which a guest reads through its slot.
#[repr(transparent)]
struct Key(*const c_char);

// SAFETY: a pointer to a `'static` C string literal, never written.
unsafe impl Sync for Key {}

impl Key {
    const fn of(text: &'static CStr) -> Key {
        Key(text.as_ptr())
    }

    fn address(&'static self) -> u64 {
        self as *const Key as u64
    }
}

static ERROR_KEY_DESCRIPTION: Key = Key::of(connection::KEY_DESCRIPTION);
/// `XPC_EVENT_KEY_NAME`, which launchd's event streams set.
static EVENT_KEY_NAME: Key = Key::of(c"XPCEventName");

exports::exports! {
    functions in crate::library::XPC {
        "xpc_retain" => xpc_retain,
        "xpc_release" => xpc_release,
        "xpc_get_type" => xpc_get_type,
        "xpc_type_get_name" => xpc_type_get_name,
        "xpc_copy" => xpc_copy,
        "xpc_equal" => xpc_equal,
        "xpc_hash" => xpc_hash,
        "xpc_copy_description" => xpc_copy_description,

        "xpc_null_create" => xpc_null_create,
        "xpc_bool_create" => xpc_bool_create,
        "xpc_bool_get_value" => xpc_bool_get_value,
        "xpc_int64_create" => xpc_int64_create,
        "xpc_int64_get_value" => xpc_int64_get_value,
        "xpc_uint64_create" => xpc_uint64_create,
        "xpc_uint64_get_value" => xpc_uint64_get_value,
        "xpc_double_create" => xpc_double_create,
        "xpc_double_get_value" => xpc_double_get_value,
        "xpc_date_create" => xpc_date_create,
        "xpc_date_create_from_current" => xpc_date_create_from_current,
        "xpc_date_get_value" => xpc_date_get_value,
        "xpc_data_create" => xpc_data_create,
        "xpc_data_get_bytes_ptr" => xpc_data_get_bytes_ptr,
        "xpc_data_get_length" => xpc_data_get_length,
        "xpc_data_get_bytes" => xpc_data_get_bytes,
        "xpc_string_create" => xpc_string_create,
        "xpc_string_get_string_ptr" => xpc_string_get_string_ptr,
        "xpc_string_get_length" => xpc_string_get_length,
        "xpc_uuid_create" => xpc_uuid_create,
        "xpc_uuid_get_bytes" => xpc_uuid_get_bytes,

        "xpc_dictionary_create" => xpc_dictionary_create,
        "xpc_dictionary_create_empty" => xpc_dictionary_create_empty,
        "xpc_dictionary_create_reply" => xpc_dictionary_create_reply,
        "xpc_dictionary_get_remote_connection" => xpc_dictionary_get_remote_connection,
        "xpc_dictionary_set_value" => xpc_dictionary_set_value,
        "xpc_dictionary_get_value" => xpc_dictionary_get_value,
        "xpc_dictionary_get_count" => xpc_dictionary_get_count,
        "xpc_dictionary_apply" => xpc_dictionary_apply,
        "xpc_dictionary_set_bool" => xpc_dictionary_set_bool,
        "xpc_dictionary_get_bool" => xpc_dictionary_get_bool,
        "xpc_dictionary_set_int64" => xpc_dictionary_set_int64,
        "xpc_dictionary_get_int64" => xpc_dictionary_get_int64,
        "xpc_dictionary_set_uint64" => xpc_dictionary_set_uint64,
        "xpc_dictionary_get_uint64" => xpc_dictionary_get_uint64,
        "xpc_dictionary_set_double" => xpc_dictionary_set_double,
        "xpc_dictionary_get_double" => xpc_dictionary_get_double,
        "xpc_dictionary_set_date" => xpc_dictionary_set_date,
        "xpc_dictionary_get_date" => xpc_dictionary_get_date,
        "xpc_dictionary_set_string" => xpc_dictionary_set_string,
        "xpc_dictionary_get_string" => xpc_dictionary_get_string,
        "xpc_dictionary_set_data" => xpc_dictionary_set_data,
        "xpc_dictionary_get_data" => xpc_dictionary_get_data,
        "xpc_dictionary_set_uuid" => xpc_dictionary_set_uuid,
        "xpc_dictionary_get_uuid" => xpc_dictionary_get_uuid,
        "xpc_dictionary_get_dictionary" => xpc_dictionary_get_dictionary,
        "xpc_dictionary_get_array" => xpc_dictionary_get_array,

        "xpc_array_create" => xpc_array_create,
        "xpc_array_create_empty" => xpc_array_create_empty,
        "xpc_array_append_value" => xpc_array_append_value,
        "xpc_array_set_value" => xpc_array_set_value,
        "xpc_array_get_value" => xpc_array_get_value,
        "xpc_array_get_count" => xpc_array_get_count,
        "xpc_array_apply" => xpc_array_apply,
        "xpc_array_set_bool" => xpc_array_set_bool,
        "xpc_array_get_bool" => xpc_array_get_bool,
        "xpc_array_set_int64" => xpc_array_set_int64,
        "xpc_array_get_int64" => xpc_array_get_int64,
        "xpc_array_set_uint64" => xpc_array_set_uint64,
        "xpc_array_get_uint64" => xpc_array_get_uint64,
        "xpc_array_set_double" => xpc_array_set_double,
        "xpc_array_get_double" => xpc_array_get_double,
        "xpc_array_set_date" => xpc_array_set_date,
        "xpc_array_get_date" => xpc_array_get_date,
        "xpc_array_set_string" => xpc_array_set_string,
        "xpc_array_get_string" => xpc_array_get_string,
        "xpc_array_set_data" => xpc_array_set_data,
        "xpc_array_get_data" => xpc_array_get_data,
        "xpc_array_get_dictionary" => xpc_array_get_dictionary,
        "xpc_array_get_array" => xpc_array_get_array,

        "xpc_connection_create" => xpc_connection_create,
        "xpc_connection_create_mach_service" => xpc_connection_create_mach_service,
        "xpc_connection_create_from_endpoint" => xpc_connection_create_from_endpoint,
        "xpc_endpoint_create" => xpc_endpoint_create,
        "xpc_connection_set_event_handler" => xpc_connection_set_event_handler,
        "xpc_connection_set_target_queue" => xpc_connection_set_target_queue,
        "xpc_connection_resume" => xpc_connection_resume,
        "xpc_connection_activate" => xpc_connection_activate,
        "xpc_connection_suspend" => xpc_connection_suspend,
        "xpc_connection_cancel" => xpc_connection_cancel,
        "xpc_connection_send_message" => xpc_connection_send_message,
        "xpc_connection_send_message_with_reply" => xpc_connection_send_message_with_reply,
        "xpc_connection_send_message_with_reply_sync" => xpc_connection_send_message_with_reply_sync,
        "xpc_connection_send_barrier" => xpc_connection_send_barrier,
        "xpc_connection_get_name" => xpc_connection_get_name,
        "xpc_connection_get_pid" => xpc_connection_get_pid,
        "xpc_connection_get_euid" => xpc_connection_get_euid,
        "xpc_connection_get_egid" => xpc_connection_get_egid,
        "xpc_connection_get_asid" => xpc_connection_get_asid,
        "xpc_connection_set_context" => xpc_connection_set_context,
        "xpc_connection_get_context" => xpc_connection_get_context,
        "xpc_connection_set_finalizer_f" => xpc_connection_set_finalizer_f,
        "xpc_connection_copy_entitlement_value" => xpc_connection_copy_entitlement_value,

        "launch_data_alloc" => launch::launch_data_alloc,
        "launch_data_new_string" => launch::launch_data_new_string,
        "launch_data_dict_insert" => launch::launch_data_dict_insert,
        "launch_data_free" => launch::launch_data_free,
        "launch_msg" => launch::launch_msg,
    }
    // `XPC_TYPE_*`, `XPC_BOOL_*` and `XPC_ERROR_*` are the addresses of these
    // symbols, compared by the guest without a call.
    data {
        "__xpc_type_connection" => Type::Connection.token(),
        "__xpc_type_endpoint" => Type::Endpoint.token(),
        "__xpc_type_null" => Type::Null.token(),
        "__xpc_type_bool" => Type::Bool.token(),
        "__xpc_type_int64" => Type::Int64.token(),
        "__xpc_type_uint64" => Type::Uint64.token(),
        "__xpc_type_double" => Type::Double.token(),
        "__xpc_type_date" => Type::Date.token(),
        "__xpc_type_data" => Type::Data.token(),
        "__xpc_type_string" => Type::String.token(),
        "__xpc_type_uuid" => Type::Uuid.token(),
        "__xpc_type_fd" => Type::Fd.token(),
        "__xpc_type_shmem" => Type::Shmem.token(),
        "__xpc_type_array" => Type::Array.token(),
        "__xpc_type_dictionary" => Type::Dictionary.token(),
        "__xpc_type_error" => Type::Error.token(),
        "__xpc_bool_true" => bool_object(true),
        "__xpc_bool_false" => bool_object(false),
        "__xpc_error_connection_interrupted" => error_interrupted(),
        "__xpc_error_connection_invalid" => error_invalid(),
        "__xpc_error_termination_imminent" => error_termination_imminent(),
        "__xpc_error_key_description" => ERROR_KEY_DESCRIPTION.address(),
        "__xpc_event_key_name" => EVENT_KEY_NAME.address(),
    }
}

#[cfg(test)]
mod tests {
    use super::launch;

    #[test]
    fn a_launch_dictionary_holds_and_frees_a_string() {
        let dictionary = launch::LaunchDataType::Dictionary as u32;
        let string = launch::LaunchDataType::String as u32;
        // SAFETY: constructors take no pointers but the strings, which are
        // literals; the dictionary takes ownership of what is inserted.
        unsafe {
            let dict = launch::launch_data_alloc(dictionary);
            assert!(!dict.is_null());
            let value = launch::launch_data_new_string(c"steam".as_ptr());
            assert!(!value.is_null());
            assert!(launch::launch_data_dict_insert(
                dict,
                value,
                c"key".as_ptr()
            ));

            // Inserting into a non-dictionary is refused without taking value.
            let not_a_dict = launch::launch_data_alloc(string);
            let other = launch::launch_data_new_string(c"x".as_ptr());
            assert!(!launch::launch_data_dict_insert(
                not_a_dict,
                other,
                c"key".as_ptr()
            ));
            launch::launch_data_free(other);
            launch::launch_data_free(not_a_dict);

            launch::launch_data_free(dict);
        }
    }

    #[test]
    fn launch_msg_reports_a_missing_daemon() {
        let dictionary = launch::LaunchDataType::Dictionary as u32;
        // SAFETY: a live dictionary request that the caller still frees.
        unsafe {
            let request = launch::launch_data_alloc(dictionary);
            assert!(launch::launch_msg(request).is_null());
            assert_eq!(crate::errno::get(), libc::ENOTCONN);
            launch::launch_data_free(request);
        }
    }
}
