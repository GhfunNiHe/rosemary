use std::any::TypeId;
use std::collections::BTreeMap;
use std::sync::Mutex;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use corefoundation::base::CFTypeRef;

#[repr(C)]
pub struct Body<T> {
    isa: *const Class,
    contents: *mut T,
}

static TYPES: Mutex<BTreeMap<usize, TypeId>> = Mutex::new(BTreeMap::new());

/// Serializes boxed registration, so that checking [`TYPES`] for the class and
/// creating it are one step. Without it a thread can look, find nothing, lose
/// the race to create the class, and then adopt whichever class won - a foreign
/// one, whose `-dealloc` it would replace.
///
/// Taken before [`TYPES`] and never while holding it, and held across
/// `corefoundation::base::register_checked` (which takes only the runtime's own
/// registration lock, in that direction), so it cannot deadlock with `stores`,
/// `contents` or `dealloc`.
static REGISTER: Mutex<()> = Mutex::new(());

fn stores<T: 'static>(mut class: &'static Class) -> bool {
    // Guest subclasses inherit the nearest boxed class's storage.
    loop {
        let ty = TYPES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(objc::class::ptr(class) as usize))
            .copied();
        if let Some(ty) = ty {
            return ty == TypeId::of::<T>();
        }
        let Some(parent) = class.superclass() else {
            return false;
        };
        class = parent;
    }
}

pub fn register<T: 'static>(
    name: &'static std::ffi::CStr,
    superclass: Option<&'static Class>,
) -> &'static Class {
    let _registration = REGISTER.lock().unwrap_or_else(|e| e.into_inner());
    // One step, and it says who made the class: a name that already belongs to
    // a class this call did not make is a foreign class, and adopting its
    // layout or replacing its `-dealloc` would corrupt it.
    let (class, created) =
        corefoundation::base::register_checked(name, superclass, size_of::<Body<T>>(), false);
    let key = objc::class::ptr(class) as usize;
    if !created {
        // The class was already there, so the only thing that can make it ours
        // is its entry in `TYPES`. That is taken around the map alone, never
        // across a call into the runtime; `REGISTER` is what keeps this check
        // and the registration one step.
        let known = TYPES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&key)
            .copied();
        match known {
            // Idempotent: this type registering its own class again.
            Some(ty) if ty == TypeId::of::<T>() => return class,
            // Nothing has been changed on the class and nothing is inserted:
            // these fire before the `-dealloc` below and before the table,
            // which is what makes refusing safe. A misregistration is a bug in
            // this tree, so it fails loudly rather than half-adopting a class.
            Some(_) => panic!(
                "boxed::register: {} already stores a different type",
                name.to_string_lossy()
            ),
            None => panic!(
                "boxed::register: {} already names a non-boxed class",
                name.to_string_lossy()
            ),
        }
    }
    unsafe extern "C" fn dealloc<T>(receiver: Id, _sel: Sel) {
        // Clear before dropping: a destructor can reenter the receiver.
        unsafe {
            let body = receiver as *mut Body<T>;
            let ptr = std::mem::replace(&mut (*body).contents, std::ptr::null_mut());
            if !ptr.is_null() {
                darwin::call_as_darwin!(drop(Box::from_raw(ptr)));
            }
        }
        objc::arc::finalize(receiver);
    }
    class.replace_method(
        objc::sel::get("dealloc"),
        dealloc::<T> as *const std::ffi::c_void,
        c"v16@0:8",
    );
    // Only now, with the class ours and its `-dealloc` in place, does it become
    // a boxed class of this type - and before `REGISTER` is let go, so no other
    // registrant can see the class without its entry.
    let mut types = TYPES.lock().unwrap_or_else(|e| e.into_inner());
    let previous = types.insert(key, TypeId::of::<T>());
    drop(types);
    debug_assert!(
        previous.is_none(),
        "a class this call created was already recorded as boxed"
    );
    class
}

pub fn make<T: 'static>(class: &'static Class, contents: T) -> Id {
    if !stores::<T>(class) {
        return std::ptr::null_mut();
    }
    // SAFETY: `Body<T>` begins with `isa` and is the registered layout.
    let body: *mut Body<T> = unsafe { corefoundation::base::allocate(class) };
    if body.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: a live instance whose second word is ours to fill in.
    unsafe { (*body).contents = Box::into_raw(Box::new(contents)) };
    body as Id
}

/// Give an already-allocated object its contents, unless already initialized.
///
/// # Safety
///
/// `object` must be null or an exclusively held instance registered for `T`.
pub unsafe fn fill<T: 'static>(object: Id, contents: T) {
    if object.is_null() || !unsafe { objc::object::class_of(object) }.is_some_and(stores::<T>) {
        return;
    }
    unsafe {
        let body = object as *mut Body<T>;
        if (*body).contents.is_null() {
            (*body).contents = Box::into_raw(Box::new(contents));
        }
    }
}

unsafe fn pointer<T: 'static>(object: Id, class: &'static Class) -> Option<*mut T> {
    if !unsafe { corefoundation::base::is_kind_of(object as CFTypeRef, class) }
        || !stores::<T>(class)
        || !stores::<T>(unsafe { objc::object::class_of(object) }?)
    {
        return None;
    }
    let body = object as *const Body<T>;
    if !body.is_aligned() {
        return None;
    }
    // SAFETY: the dynamic class and the requested class both store `T`.
    let ptr = unsafe { (*body).contents };
    (!ptr.is_null() && ptr.is_aligned()).then_some(ptr)
}

/// # Safety
///
/// `object` must be null or a live runtime object held for `'a`. The payload
/// must be exclusively accessible for `'a`: no other `contents` or
/// `contents_ref` borrow may overlap this one, including through callbacks.
pub unsafe fn contents<'a, T: 'static>(object: Id, class: &'static Class) -> Option<&'a mut T> {
    unsafe { Some(&mut *pointer::<T>(object, class)?) }
}

/// Shared access for immutable or internally synchronized payloads.
///
/// # Safety
///
/// `object` must be null or a live runtime object held for `'a`. No `contents`
/// mutable borrow may overlap this one. Concurrent access requires `T: Sync`
/// or equivalent external synchronization.
pub unsafe fn contents_ref<'a, T: 'static>(object: Id, class: &'static Class) -> Option<&'a T> {
    unsafe { Some(&*pointer::<T>(object, class)?) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_mismatched_payload_types() {
        crate::bootstrap();
        let class = register::<u32>(c"RosemaryBoxedTypeTest", None);
        let object = make(class, 42u32);
        unsafe {
            assert!(contents::<u64>(object, class).is_none());
            assert!(contents_ref::<i32>(object, class).is_none());
            assert_eq!(contents_ref::<u32>(object, class), Some(&42));
        }
        objc::arc::release(object);
    }

    #[test]
    fn rejects_registering_over_a_foreign_class() {
        crate::bootstrap();
        unsafe extern "C" fn foreign_dealloc(_receiver: Id, _sel: Sel) {}
        let class = corefoundation::base::register(
            c"RosemaryForeignBoxedCollision",
            None,
            size_of::<usize>(),
            false,
        );
        let dealloc = objc::sel::get("dealloc");
        class.replace_method(
            dealloc,
            foreign_dealloc as *const std::ffi::c_void,
            c"v16@0:8",
        );
        let before = class.method(dealloc).map(|m| m.implementation() as usize);

        let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            register::<u32>(c"RosemaryForeignBoxedCollision", None);
        }));
        assert!(
            rejected.is_err(),
            "registering over a foreign class must fail"
        );

        let after = class.method(dealloc).map(|m| m.implementation() as usize);
        assert_eq!(
            before, after,
            "the foreign -dealloc must not be overwritten"
        );
        assert!(
            !stores::<u32>(class),
            "a refused registration must not record the foreign class as boxed"
        );
    }

    #[test]
    fn rejects_a_second_boxed_type_on_the_same_name() {
        crate::bootstrap();
        let class = register::<u32>(c"RosemaryBoxedSecondTypeRejected", None);
        let rejected = std::panic::catch_unwind(|| {
            register::<u64>(c"RosemaryBoxedSecondTypeRejected", None);
        });
        assert!(rejected.is_err(), "one class cannot store two boxed types");
        // The first registration still stands, and the refused one left the
        // `REGISTER` and `TYPES` locks poisoned but usable, as it should.
        let again = register::<u32>(c"RosemaryBoxedSecondTypeRejected", None);
        assert_eq!(objc::class::ptr(again), objc::class::ptr(class));
        assert!(stores::<u32>(again));
    }

    #[test]
    fn concurrent_registration_of_one_name_is_idempotent() {
        crate::bootstrap();
        let name: &'static std::ffi::CStr = c"RosemaryBoxedConcurrentRegistration";
        let threads: Vec<_> = (0..8)
            .map(|_| std::thread::spawn(move || register::<u32>(name, None)))
            .collect();
        let classes: Vec<&'static Class> = threads
            .into_iter()
            .map(|thread| thread.join().expect("boxed::register must not fail"))
            .collect();
        let first = classes[0];
        for class in &classes {
            assert_eq!(
                objc::class::ptr(class),
                objc::class::ptr(first),
                "every registrant must get the one class of that name"
            );
        }
        // Exactly one thread created it, and it installed this type's storage.
        assert!(stores::<u32>(first));
        let object = make(first, 9u32);
        assert_eq!(unsafe { contents_ref::<u32>(object, first) }, Some(&9));
        objc::arc::release(object);
    }
}
