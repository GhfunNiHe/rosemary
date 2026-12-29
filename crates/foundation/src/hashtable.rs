//! `NSHashTable`: a mutable set whose members are held and compared by an
//! `NSPointerFunctionsOptions` personality.

use std::sync::OnceLock;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::{class_methods, methods};
use crate::maptable::{Policy, Slot, same};

/// The state of one `NSHashTable`.
struct Objects {
    policy: Policy,
    members: Vec<Slot>,
}

impl Objects {
    fn new(policy: Policy) -> Objects {
        Objects::with_capacity(policy, 0)
    }

    /// A table whose member vector is sized for `capacity` members, a hint as
    /// Apple treats it.
    fn with_capacity(policy: Policy, capacity: usize) -> Objects {
        Objects {
            policy,
            members: Vec::with_capacity(capacity),
        }
    }

    /// Forget the members that deallocated under a weak policy.
    fn prune(&mut self) {
        self.members.retain(|member| !member.address().is_null());
    }

    fn position(&self, object: Id) -> Option<usize> {
        self.members
            .iter()
            .position(|member| same(self.policy, member.address(), object))
    }
}

fn objects_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        objc::class::ptr(crate::boxed::register::<Objects>(c"NSHashTable", None)) as usize
    });
    // SAFETY: a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// # Safety
///
/// `table` must be null or an `NSHashTable` this runtime allocated.
unsafe fn objects_of<'a>(table: Id) -> Option<&'a mut Objects> {
    unsafe { crate::boxed::contents::<Objects>(table, objects_class()) }
}

fn new_objects(policy: Policy) -> Id {
    objc::arc::autorelease(crate::boxed::make(objects_class(), Objects::new(policy)))
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a newly allocated instance of this class.
    unsafe { crate::boxed::fill(receiver, Objects::new(Policy::STRONG)) };
    receiver
}

unsafe extern "C" fn init_with_options_capacity(
    receiver: Id,
    _sel: Sel,
    options: usize,
    capacity: usize,
) -> Id {
    // SAFETY: a newly allocated instance of this class.
    unsafe {
        crate::boxed::fill(
            receiver,
            Objects::with_capacity(Policy::from_options(options), capacity),
        )
    };
    receiver
}

unsafe extern "C" fn hash_table_with_options(_class: Id, _sel: Sel, options: usize) -> Id {
    new_objects(Policy::from_options(options))
}

unsafe extern "C" fn weak_objects(_class: Id, _sel: Sel) -> Id {
    new_objects(Policy::WEAK)
}

unsafe extern "C" fn strong_objects(_class: Id, _sel: Sel) -> Id {
    new_objects(Policy::STRONG)
}

unsafe extern "C" fn add_object(receiver: Id, _sel: Sel, object: Id) {
    // SAFETY: an `NSHashTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return;
    };
    if object.is_null() {
        objc::fail!("NSInvalidArgumentException: -[NSHashTable addObject:]: nil argument");
    }
    table.prune();
    if table.position(object).is_none() {
        let member = Slot::new(table.policy, object);
        table.members.push(member);
    }
}

unsafe extern "C" fn remove_object(receiver: Id, _sel: Sel, object: Id) {
    // SAFETY: an `NSHashTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return;
    };
    table.prune();
    if let Some(at) = table.position(object) {
        table.members.remove(at);
    }
}

unsafe extern "C" fn remove_all_objects(receiver: Id, _sel: Sel) {
    // SAFETY: an `NSHashTable`.
    if let Some(table) = unsafe { objects_of(receiver) } {
        table.members.clear();
    }
}

unsafe extern "C" fn contains_object(receiver: Id, _sel: Sel, object: Id) -> u8 {
    // SAFETY: an `NSHashTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return 0;
    };
    table.prune();
    u8::from(table.position(object).is_some())
}

unsafe extern "C" fn count(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: an `NSHashTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return 0;
    };
    table.prune();
    table.members.len()
}

/// The members, autoreleased, as an array or a set.
fn collection(receiver: Id, set: bool) -> Id {
    // SAFETY: an `NSHashTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    if table.policy.is_opaque() {
        objc::fail!(
            "NSInvalidArgumentException: NSHashTable allObjects and setRepresentation require object members"
        );
    }
    table.prune();
    let values: Vec<corefoundation::base::CFTypeRef> = table
        .members
        .iter()
        .map(|member| member.address() as corefoundation::base::CFTypeRef)
        .filter(|value| !value.is_null())
        .collect();
    let policy = corefoundation::callbacks::Policy::from_type_callbacks();
    let made = match set {
        true => corefoundation::collections::new_set(&values, policy),
        false => corefoundation::collections::new_array(&values, policy, false),
    };
    // SAFETY: a newly created collection returned by a non-create getter.
    unsafe { corefoundation::api::CFAutorelease(made) as Id }
}

unsafe extern "C" fn all_objects(receiver: Id, _sel: Sel) -> Id {
    collection(receiver, false)
}

unsafe extern "C" fn set_representation(receiver: Id, _sel: Sel) -> Id {
    collection(receiver, true)
}

/// `-anyObject`: one member, autoreleased, or nil for an empty table.
unsafe extern "C" fn any_object(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: an `NSHashTable`.
    let Some(table) = (unsafe { objects_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    table.prune();
    match table.members.first() {
        Some(member) => member.get(),
        None => std::ptr::null_mut(),
    }
}

pub(crate) fn install() {
    let class = objects_class();
    methods!(class, {
        "init" => init, c"@16@0:8";
        "initWithOptions:capacity:" => init_with_options_capacity, c"@32@0:8Q16Q24";
        "addObject:" => add_object, c"v24@0:8@16";
        "removeObject:" => remove_object, c"v24@0:8@16";
        "removeAllObjects" => remove_all_objects, c"v16@0:8";
        "containsObject:" => contains_object, c"c24@0:8@16";
        "count" => count, c"Q16@0:8";
        "allObjects" => all_objects, c"@16@0:8";
        "setRepresentation" => set_representation, c"@16@0:8";
        "anyObject" => any_object, c"@16@0:8"
    });
    class_methods!(class, {
        "hashTableWithOptions:" => hash_table_with_options, c"@24@0:8Q16";
        "weakObjectsHashTable" => weak_objects, c"@16@0:8";
        "strongObjectsHashTable" => strong_objects, c"@16@0:8"
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maptable::option;

    fn class() -> Id {
        objc::class::ptr(objects_class()) as Id
    }

    fn text(value: &str) -> Id {
        crate::string::from_str(value)
    }

    #[test]
    fn opaque_members_are_unowned_addresses_even_on_lookup_and_destruction() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let member = 0x10 as Id;
        let other = 0x20 as Id;
        // SAFETY: opaque memory permits non-object addresses.
        unsafe {
            let table = init_with_options_capacity(
                objc::object::create_instance(objects_class(), 0),
                objc::sel::get("initWithOptions:capacity:"),
                option::OPAQUE,
                1,
            );
            add_object(table, objc::sel::get("addObject:"), member);
            add_object(table, objc::sel::get("addObject:"), member);
            assert_eq!(count(table, objc::sel::get("count")), 1);
            assert_eq!(any_object(table, objc::sel::get("anyObject")), member);
            assert_eq!(
                contains_object(table, objc::sel::get("containsObject:"), other),
                0
            );
            remove_object(table, objc::sel::get("removeObject:"), member);
            assert_eq!(count(table, objc::sel::get("count")), 0);
            add_object(table, objc::sel::get("addObject:"), other);
            objc::arc::release(table);
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn a_hash_table_holds_each_equal_object_once() {
        crate::bootstrap();
        // SAFETY: the class is registered by `install`, and each prototype is the
        // one its selector declares.
        unsafe {
            let table = hash_table_with_options(
                class(),
                objc::sel::get("hashTableWithOptions:"),
                option::OBJECT_POINTER_PERSONALITY,
            );
            let first = text("first");
            add_object(table, objc::sel::get("addObject:"), first);
            add_object(table, objc::sel::get("addObject:"), first);
            assert_eq!(count(table, objc::sel::get("count")), 1);
            assert_eq!(
                contains_object(table, objc::sel::get("containsObject:"), first),
                1
            );
            assert_eq!(
                contains_object(table, objc::sel::get("containsObject:"), text("other")),
                0
            );
            remove_object(table, objc::sel::get("removeObject:"), first);
            assert_eq!(count(table, objc::sel::get("count")), 0);
            assert!(any_object(table, objc::sel::get("anyObject")).is_null());
        }
    }

    #[test]
    fn equal_objects_are_one_member_under_object_personality() {
        crate::bootstrap();
        // SAFETY: as above.
        unsafe {
            let table =
                hash_table_with_options(class(), objc::sel::get("hashTableWithOptions:"), 0);
            add_object(table, objc::sel::get("addObject:"), text("same"));
            add_object(table, objc::sel::get("addObject:"), text("same"));
            assert_eq!(count(table, objc::sel::get("count")), 1);
        }
    }

    #[test]
    fn all_objects_and_the_set_representation_carry_the_members() {
        crate::bootstrap();
        // SAFETY: as above.
        unsafe {
            let table =
                hash_table_with_options(class(), objc::sel::get("hashTableWithOptions:"), 0);
            add_object(table, objc::sel::get("addObject:"), text("a"));
            add_object(table, objc::sel::get("addObject:"), text("b"));
            let array = all_objects(table, objc::sel::get("allObjects"));
            assert_eq!(corefoundation::api::CFArrayGetCount(array as _), 2);
            let set = set_representation(table, objc::sel::get("setRepresentation"));
            assert_eq!(corefoundation::api::CFSetGetCount(set as _), 2);
        }
    }

    #[test]
    fn a_weak_member_leaves_when_it_deallocates() {
        crate::bootstrap();
        // SAFETY: an object this test owns, and the table's own methods.
        unsafe {
            let table = weak_objects(class(), objc::sel::get("weakObjectsHashTable"));
            let member = text("weak");
            add_object(table, objc::sel::get("addObject:"), member);
            assert_eq!(count(table, objc::sel::get("count")), 1);
            objc::arc::release(member);
            assert_eq!(count(table, objc::sel::get("count")), 0);
        }
    }

    #[test]
    fn alloc_init_with_options_capacity_applies_the_policy() {
        crate::bootstrap();
        // SAFETY: a newly allocated instance of this class and its own methods.
        unsafe {
            let instance = objc::object::create_instance(objects_class(), 0);
            let table = init_with_options_capacity(
                instance,
                objc::sel::get("initWithOptions:capacity:"),
                option::WEAK,
                4,
            );
            let member = text("weak");
            add_object(table, objc::sel::get("addObject:"), member);
            assert_eq!(count(table, objc::sel::get("count")), 1);
            objc::arc::release(member);
            assert_eq!(count(table, objc::sel::get("count")), 0);
            objc::arc::release(instance);
        }
    }
}
