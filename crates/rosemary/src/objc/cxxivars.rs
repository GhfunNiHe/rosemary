//! `.cxx_construct` for guest classes under a runtime that will not call one.
//!
//! The builtin runtime constructs in `class_createInstance`, as Apple's does for
//! a compiled class, so nothing here applies to it. Apple's runtime only
//! honors a flag the compiler sets, never a method added later, so a class built
//! at run time has its constructors run from `+allocWithZone:` instead.

use std::cell::RefCell;
use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::RwLock;

use super::host::{self, Class, Imp, Sel};

/// The selector the compiler emits for a class with C++ ivars.
pub const CONSTRUCT: &str = ".cxx_construct";
/// Its counterpart, named here so the gap has a name - see the module note on
/// why it is not called.
#[allow(dead_code)]
pub const DESTRUCT: &str = ".cxx_destruct";

// objc_destructInstance clears the association before the address can be reused.
static CONSTRUCTED_KEY: u8 = 0;
const OBJC_ASSOCIATION_ASSIGN: usize = 0;

fn is_constructed(obj: Class) -> bool {
    let key = &raw const CONSTRUCTED_KEY as *const c_void;
    // SAFETY: the allocator returned a live object.
    !unsafe { host::objc_getAssociatedObject(obj, key) }.is_null()
}

fn mark_constructed(obj: Class) {
    let key = &raw const CONSTRUCTED_KEY as *const c_void;
    // SAFETY: the instance's class outlives it, so ASSIGN needs no retain.
    unsafe {
        let class = host::object_getClass(obj);
        host::objc_setAssociatedObject(obj, key, class, OBJC_ASSOCIATION_ASSIGN);
    }
}

/// Host `Class` -> the `.cxx_construct` this runtime installed **on that exact class**.
static CONSTRUCTORS: RwLock<Option<HashMap<usize, usize>>> = RwLock::new(None);

/// Host `Class` -> the `+allocWithZone:` that class declared itself, which
/// [`alloc_with_zone`] replaced in place.
static DISPLACED: RwLock<Option<HashMap<usize, usize>>> = RwLock::new(None);

/// Why a class could not be given constructors.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The class declares `+allocWithZone:` itself, but the runtime has no
    /// method to replace.
    AllocatorNotFound { class: String, selector: String },
}

/// Record that `cls` has a `.cxx_construct`, and give it somewhere to be called from.
///
/// Nothing under the builtin runtime, which calls the constructor itself.
///
/// # Safety
///
/// `cls` must be a class this runtime allocated and has not yet registered, and `ctor`
/// an `IMP` it installed for [`CONSTRUCT`] on that class.
pub unsafe fn install(cls: Class, ctor: Imp, name: &str) -> Vec<Refusal> {
    // The builtin runtime constructs what it allocates.
    if host::adopts_guest_classes() {
        return Vec::new();
    }
    {
        let mut map = CONSTRUCTORS.write().unwrap_or_else(|e| e.into_inner());
        map.get_or_insert_with(HashMap::new)
            .insert(cls as usize, ctor as usize);
    }

    // **Only `+allocWithZone:`**, and `+alloc` follows from it rather than
    // needing its own.
    let meta = {
        // SAFETY: `object_getClass` of a class is its metaclass.
        unsafe { host::object_getClass(cls) }
    };
    let sel_name = host::c_string(ALLOC_WITH_ZONE).expect("a literal selector has no NUL");
    let types = host::c_string(ALLOC_WITH_ZONE_TYPES).expect("a literal encoding has no NUL");
    let ours = alloc_with_zone as *const c_void as Imp;
    // SAFETY: both strings outlive the call, and `alloc_with_zone` is a native
    // function of exactly the shape the encoding declares.
    unsafe {
        let sel = host::sel_registerName(sel_name.as_ptr());
        if host::class_addMethod(meta, sel, ours, types.as_ptr()) {
            return Vec::new();
        }
        // The class declares its own, which must keep running, so ours goes in
        // front of it. A declined add means the metaclass has one of its own,
        // so that is the method this finds.
        let method = host::class_getInstanceMethod(meta, sel);
        if method.is_null() {
            return vec![Refusal::AllocatorNotFound {
                class: name.to_string(),
                selector: ALLOC_WITH_ZONE.to_string(),
            }];
        }
        let own = host::method_setImplementation(method, ours);
        let mut map = DISPLACED.write().unwrap_or_else(|e| e.into_inner());
        map.get_or_insert_with(HashMap::new)
            .insert(cls as usize, own as usize);
    }
    Vec::new()
}

/// The selector installed, and its type encoding: returns an object, takes
/// self, `_cmd` and a zone pointer.
const ALLOC_WITH_ZONE: &str = "allocWithZone:";
const ALLOC_WITH_ZONE_TYPES: &str = "@24@0:8^v16";

/// One `+allocWithZone:` running on this thread.
struct Frame {
    receiver: Class,
    /// Where a nested call for the same receiver resumes: above the class
    /// whose allocator is running, so its `[super allocWithZone:]` goes up.
    resume: Class,
}

thread_local! {
    static FRAMES: RefCell<Vec<Frame>> = const { RefCell::new(Vec::new()) };
}

/// `+[cls allocWithZone:]`, for every guest class with C++ ivars.
///
/// Apple constructs inside `class_createInstance`, so an object is constructed
/// once however many of these it passes through, by the first to return it.
extern "C" fn alloc_with_zone(cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
    let resume = FRAMES
        .with_borrow(|frames| {
            frames
                .last()
                .filter(|f| f.receiver == cls)
                .map(|f| f.resume)
        })
        // A first entry into our wrapper for a receiver that does not itself
        // carry it: a subclass without `.cxx_construct` calling
        // `[super allocWithZone:]` must not dispatch to its own allocator
        // again, so begin at the nearest ancestor that actually has the wrapper.
        // SAFETY: `cls` is a class.
        .unwrap_or_else(|| unsafe { wrapped_start(cls) });
    // SAFETY: `resume` is `cls` or one of its superclasses.
    let Some((real, owner)) = (unsafe { next_allocator(resume) }) else {
        return std::ptr::null_mut();
    };
    // SAFETY: `owner` is a class.
    let above = unsafe { host::class_getSuperclass(owner) };
    run_alloc(
        cls,
        above,
        || {
            // SAFETY: `real` is an `IMP` the runtime resolved for
            // `allocWithZone:` on a metaclass in this chain, so it has this
            // shape, and it is not this function.
            let f: unsafe extern "C" fn(Class, Sel, *mut c_void) -> Class =
                unsafe { std::mem::transmute(real) };
            unsafe { darwin::call_as_darwin!(f(cls, cmd, zone)) }
        },
        |obj| {
            // SAFETY: `obj` is a fresh instance, and its own class names the
            // constructors it needs, whatever the receiver was.
            unsafe { construct(host::object_getClass(obj), obj) }
        },
    )
}

/// Frames route super calls; construction follows the returned object, not
/// the last allocation nested inside this wrapper.
fn run_alloc(
    receiver: Class,
    resume: Class,
    allocate: impl FnOnce() -> Class,
    construct_one: impl FnOnce(Class) -> Class,
) -> Class {
    run_alloc_with_markers(
        receiver,
        resume,
        allocate,
        is_constructed,
        mark_constructed,
        construct_one,
    )
}

fn run_alloc_with_markers(
    receiver: Class,
    resume: Class,
    allocate: impl FnOnce() -> Class,
    is_constructed: impl Fn(Class) -> bool,
    mark_constructed: impl Fn(Class),
    construct_one: impl FnOnce(Class) -> Class,
) -> Class {
    FRAMES.with_borrow_mut(|frames| frames.push(Frame { receiver, resume }));
    let obj = allocate();
    FRAMES
        .with_borrow_mut(Vec::pop)
        .expect("missing allocator frame");
    if obj.is_null() || is_constructed(obj) {
        return obj;
    }
    let obj = construct_one(obj);
    if !obj.is_null() {
        mark_constructed(obj);
    }
    obj
}

/// Where [`next_allocator`] should begin when our `+allocWithZone:` is entered
/// with no frame yet: the nearest class in `cls`'s chain that carries our
/// wrapper, or `cls` if none does.
///
/// A subclass without `.cxx_construct` is never wrapped, so when it calls
/// `[super allocWithZone:]` our method runs with that subclass as the receiver.
/// Starting from it would find and run the subclass's own allocator a second
/// time; the wrapper being run belongs to an ancestor.
///
/// # Safety
///
/// `cls` must be null or a class.
unsafe fn wrapped_start(cls: Class) -> Class {
    let constructors = CONSTRUCTORS.read().unwrap_or_else(|e| e.into_inner());
    // SAFETY: walking `class_getSuperclass` from a class reaches null.
    unsafe {
        let mut at = cls;
        while !at.is_null() {
            if constructors
                .as_ref()
                .is_some_and(|map| map.contains_key(&(at as usize)))
            {
                return at;
            }
            at = host::class_getSuperclass(at);
        }
    }
    cls
}

/// The `+allocWithZone:` that runs next from `from` upward, and the class that
/// declares it. A class's own method counts once: when ours is in its place,
/// the one it displaced does, and a class that was only given ours does not.
///
/// # Safety
///
/// `from` must be null or a class.
unsafe fn next_allocator(from: Class) -> Option<(Imp, Class)> {
    let sel_name = host::c_string(ALLOC_WITH_ZONE)?;
    // SAFETY: the string outlives the call.
    let sel = unsafe { host::sel_registerName(sel_name.as_ptr()) };
    let ours = alloc_with_zone as *const c_void as Imp;
    let displaced = DISPLACED.read().unwrap_or_else(|e| e.into_inner());
    // SAFETY: walking `class_getSuperclass` from a class reaches null, and
    // `object_getClass` of each is its metaclass.
    unsafe {
        let mut at = from;
        while !at.is_null() {
            let meta = host::object_getClass(at);
            let above = host::class_getSuperclass(at);
            // An inherited method is the same one the superclass answers.
            let declares = above.is_null()
                || host::class_getInstanceMethod(meta, sel)
                    != host::class_getInstanceMethod(host::object_getClass(above), sel);
            if declares {
                let imp = host::class_getMethodImplementation(meta, sel);
                if imp == ours {
                    let own = displaced.as_ref().and_then(|map| map.get(&(at as usize)));
                    if let Some(&own) = own {
                        return Some((own as Imp, at));
                    }
                } else if !imp.is_null() {
                    return Some((imp, at));
                }
            }
            at = above;
        }
    }
    // Unreachable in a process with Foundation: `NSObject` defines it.
    None
}

/// Call every `.cxx_construct` in `cls`'s chain, **root-first**.
///
/// Returns `obj` if every constructor succeeded, or null after destroying
/// already-constructed ancestors and disposing `obj` if one returned nil.
///
/// # Safety
///
/// `obj` must be a live instance of `cls`.
unsafe fn construct(cls: Class, obj: Class) -> Class {
    // Root-first, so collected upward and walked back down. Eight is past any
    // real Cocoa hierarchy; a deeper one simply allocates.
    let mut chain: Vec<Class> = Vec::with_capacity(8);
    // SAFETY: walking `class_getSuperclass` from a class reaches null.
    unsafe {
        let mut at = cls;
        while !at.is_null() {
            chain.push(at);
            at = host::class_getSuperclass(at);
        }
    }

    // Snapshot before invoking any guest IMP so a constructor that triggers
    // class registration does not deadlock on `CONSTRUCTORS`'s write lock.
    let ctors: Vec<(Class, usize)> = {
        let Ok(guard) = CONSTRUCTORS.read() else {
            return obj;
        };
        let Some(map) = guard.as_ref() else {
            return obj;
        };
        chain
            .iter()
            .rev()
            .filter_map(|&at| map.get(&(at as usize)).copied().map(|imp| (at, imp)))
            .collect()
    };
    if ctors.is_empty() {
        return obj;
    }

    let Some(sel_name) = host::c_string(CONSTRUCT) else {
        return obj;
    };
    // SAFETY: the string outlives the call.
    let sel = unsafe { host::sel_registerName(sel_name.as_ptr()) };

    for (index, &(_, imp)) in ctors.iter().enumerate() {
        // SAFETY: `imp` is the `IMP` this runtime installed for
        // `.cxx_construct` on exactly this class - a thunk that enters guest
        // code with `id (*)(id, SEL)`. `obj` is an instance of a subclass of
        // this class.
        let constructed = unsafe {
            let f: unsafe extern "C" fn(Class, Sel) -> Class = std::mem::transmute(imp);
            darwin::call_as_darwin!(f(obj, sel))
        };
        if constructed.is_null() {
            // Destroy only the ancestors whose constructors already succeeded,
            // nearest-first, then release the allocation.
            unsafe { destruct_ancestors(&ctors[..index], obj) };
            unsafe { host::object_dispose(obj) };
            return std::ptr::null_mut();
        }
    }
    obj
}

/// Run `.cxx_destruct` for each class in `constructed`, nearest-first.
///
/// # Safety
///
/// `obj` must be a live instance whose ancestors in `constructed` already ran
/// `.cxx_construct`.
unsafe fn destruct_ancestors(constructed: &[(Class, usize)], obj: Class) {
    let Some(sel_name) = host::c_string(DESTRUCT) else {
        return;
    };
    // SAFETY: the string outlives the call.
    let sel = unsafe { host::sel_registerName(sel_name.as_ptr()) };
    for &(at, _) in constructed.iter().rev() {
        // SAFETY: `at` is a registered class in `obj`'s hierarchy.
        unsafe {
            let method = host::class_getInstanceMethod(at, sel);
            if method.is_null() {
                continue;
            }
            let above = host::class_getSuperclass(at);
            let inherited = !above.is_null() && host::class_getInstanceMethod(above, sel) == method;
            if inherited {
                continue;
            }
            let imp = host::method_getImplementation(method);
            if !imp.is_null() {
                let f: unsafe extern "C" fn(Class, Sel) = std::mem::transmute(imp);
                darwin::call_as_darwin!(f(obj, sel));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::host::Backend;
    use super::*;

    /// The claim the module rests on, checked against the runtime rather than
    /// believed: Apple's never calls a dynamically added constructor, which is
    /// why [`install`] exists, and the builtin one does, which is why it is
    /// then nothing.
    #[test]
    fn only_the_builtin_runtime_calls_a_dynamically_added_constructor() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn ctor(obj: Class, _cmd: Sel) -> Class {
            CALLS.fetch_add(1, Ordering::SeqCst);
            obj
        }

        let name = host::c_string("RosemaryCxxProbe").expect("no NUL");
        let root = host::c_string("NSObject").expect("no NUL");
        // SAFETY: an ordinary class-pair construction, disposed below.
        unsafe {
            let ns = host::objc_getClass(root.as_ptr());
            assert!(!ns.is_null(), "no NSObject in this process");
            let cls = host::objc_allocateClassPair(ns, name.as_ptr(), 0);
            assert!(!cls.is_null(), "the probe class name is already taken");
            let sel_name = host::c_string(CONSTRUCT).expect("no NUL");
            let sel = host::sel_registerName(sel_name.as_ptr());
            let types = host::c_string("@16@0:8").expect("no NUL");
            assert!(host::class_addMethod(
                cls,
                sel,
                ctor as *const c_void as Imp,
                types.as_ptr()
            ));
            host::objc_registerClassPair(cls);
            let obj = host::class_createInstance(cls, 0);
            assert!(!obj.is_null());
            let expected = match host::backend() {
                Backend::Native => 0,
                Backend::Builtin => 1,
            };
            assert_eq!(
                CALLS.load(Ordering::SeqCst),
                expected,
                "objc4 now calls a dynamically added .cxx_construct - delete this module"
            );
        }
    }

    /// And that this module's own path does call it, on an instance the *host*
    /// allocated through `+alloc` rather than one the test made - which is the
    /// case the module exists for.
    #[test]
    fn installing_makes_alloc_run_the_constructor() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static CALLS: AtomicUsize = AtomicUsize::new(0);
        extern "C" fn ctor(obj: Class, _cmd: Sel) -> Class {
            CALLS.fetch_add(1, Ordering::SeqCst);
            obj
        }

        let name = host::c_string("RosemaryCxxProbe2").expect("no NUL");
        let root = host::c_string("NSObject").expect("no NUL");
        unsafe {
            let ns = host::objc_getClass(root.as_ptr());
            assert!(!ns.is_null(), "no NSObject in this process");
            let cls = host::objc_allocateClassPair(ns, name.as_ptr(), 0);
            assert!(!cls.is_null());
            let sel_name = host::c_string(CONSTRUCT).expect("no NUL");
            let sel = host::sel_registerName(sel_name.as_ptr());
            let types = host::c_string("@16@0:8").expect("no NUL");
            assert!(host::class_addMethod(
                cls,
                sel,
                ctor as *const c_void as Imp,
                types.as_ptr()
            ));
            let refusals = install(cls, ctor as *const c_void as Imp, "RosemaryCxxProbe2");
            assert_eq!(
                refusals,
                Vec::new(),
                "the class declares no allocWithZone: of its own"
            );
            host::objc_registerClassPair(cls);

            // Through `objc_msgSend`, which is how everyone else reaches it.
            let send: extern "C" fn(Class, Sel) -> Class = std::mem::transmute(host::msg_send());
            let alloc_name = host::c_string("alloc").expect("no NUL");
            let obj = send(cls, host::sel_registerName(alloc_name.as_ptr()));
            assert!(!obj.is_null());
            assert_eq!(CALLS.load(Ordering::SeqCst), 1);
        }
    }

    thread_local! {
        static CONSTRUCTED: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    extern "C" fn construct_single(obj: Class, _cmd: Sel) -> Class {
        CONSTRUCTED.with_borrow_mut(|c| c.push("single"));
        obj
    }

    extern "C" fn construct_base(obj: Class, _cmd: Sel) -> Class {
        CONSTRUCTED.with_borrow_mut(|c| c.push("base"));
        obj
    }

    extern "C" fn construct_derived(obj: Class, _cmd: Sel) -> Class {
        CONSTRUCTED.with_borrow_mut(|c| c.push("derived"));
        obj
    }

    const SUPER_ALLOC_CLASS: &str = "RosemaryCxxSuperAlloc";
    const CHAIN_BASE_CLASS: &str = "RosemaryCxxChainBase";
    const CHAIN_DERIVED_CLASS: &str = "RosemaryCxxChainDerived";

    /// `[super allocWithZone:zone]` from a method of the class named `owner`.
    fn alloc_via_super_of(owner: &str, cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
        let name = host::c_string(owner).expect("no NUL");
        // SAFETY: `owner` names a class registered before anything allocates.
        unsafe {
            let owner = host::objc_getClass(name.as_ptr());
            let above = host::object_getClass(host::class_getSuperclass(owner));
            let imp = host::class_getMethodImplementation(above, cmd);
            let f: extern "C" fn(Class, Sel, *mut c_void) -> Class = std::mem::transmute(imp);
            f(cls, cmd, zone)
        }
    }

    extern "C" fn alloc_calling_super(cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
        alloc_via_super_of(SUPER_ALLOC_CLASS, cls, cmd, zone)
    }

    extern "C" fn alloc_creating_the_instance(cls: Class, _cmd: Sel, _zone: *mut c_void) -> Class {
        // SAFETY: `cls` is the receiver of a class method.
        unsafe { host::class_createInstance(cls, 0) }
    }

    extern "C" fn chain_base_alloc(cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
        alloc_via_super_of(CHAIN_BASE_CLASS, cls, cmd, zone)
    }

    extern "C" fn chain_derived_alloc(cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
        alloc_via_super_of(CHAIN_DERIVED_CLASS, cls, cmd, zone)
    }

    /// A registered subclass of `superclass`, built as a guest's is: its
    /// methods added, then [`install`], then registered.
    ///
    /// # Safety
    ///
    /// `name` must not be taken.
    unsafe fn guest_class(
        superclass: Class,
        name: &str,
        ctor: Imp,
        allocator: Option<Imp>,
    ) -> Class {
        let c_name = host::c_string(name).expect("no NUL");
        // SAFETY: an ordinary class-pair construction, never disposed.
        unsafe {
            let cls = host::objc_allocateClassPair(superclass, c_name.as_ptr(), 0);
            assert!(!cls.is_null(), "{name} is already taken");
            let construct = host::c_string(CONSTRUCT).expect("no NUL");
            let types = host::c_string("@16@0:8").expect("no NUL");
            let ctor_sel = host::sel_registerName(construct.as_ptr());
            assert!(host::class_addMethod(cls, ctor_sel, ctor, types.as_ptr()));
            if let Some(allocator) = allocator {
                let alloc = host::c_string(ALLOC_WITH_ZONE).expect("no NUL");
                let alloc_types = host::c_string(ALLOC_WITH_ZONE_TYPES).expect("no NUL");
                let alloc_sel = host::sel_registerName(alloc.as_ptr());
                let meta = host::object_getClass(cls);
                assert!(host::class_addMethod(
                    meta,
                    alloc_sel,
                    allocator,
                    alloc_types.as_ptr()
                ));
            }
            assert_eq!(install(cls, ctor, name), Vec::new());
            host::objc_registerClassPair(cls);
            cls
        }
    }

    /// `[cls alloc]`, through `objc_msgSend` as everyone else reaches it.
    ///
    /// # Safety
    ///
    /// `cls` must be a registered class.
    unsafe fn alloc(cls: Class) -> Class {
        let alloc = host::c_string("alloc").expect("no NUL");
        // SAFETY: `objc_msgSend` of `+alloc` is `id (*)(Class, SEL)`.
        unsafe {
            let send: extern "C" fn(Class, Sel) -> Class = std::mem::transmute(host::msg_send());
            send(cls, host::sel_registerName(alloc.as_ptr()))
        }
    }

    fn ns_object() -> Class {
        let name = host::c_string("NSObject").expect("no NUL");
        // SAFETY: a lookup by name.
        let ns = unsafe { host::objc_getClass(name.as_ptr()) };
        assert!(!ns.is_null(), "no NSObject in this process");
        ns
    }

    fn constructed() -> Vec<&'static str> {
        CONSTRUCTED.with_borrow(Clone::clone)
    }

    /// An override that defers to `NSObject`'s allocator is where the
    /// constructor used to be refused.
    #[test]
    fn a_class_allocating_through_super_is_constructed_once() {
        // SAFETY: a name nothing else uses.
        let cls = unsafe {
            guest_class(
                ns_object(),
                SUPER_ALLOC_CLASS,
                construct_single as *const c_void as Imp,
                Some(alloc_calling_super as *const c_void as Imp),
            )
        };
        // SAFETY: registered above.
        assert!(!unsafe { alloc(cls) }.is_null());
        assert_eq!(constructed(), ["single"]);
    }

    #[test]
    fn a_class_allocating_through_class_create_instance_is_constructed_once() {
        // SAFETY: a name nothing else uses.
        let cls = unsafe {
            guest_class(
                ns_object(),
                "RosemaryCxxCreateAlloc",
                construct_single as *const c_void as Imp,
                Some(alloc_creating_the_instance as *const c_void as Imp),
            )
        };
        // SAFETY: registered above.
        assert!(!unsafe { alloc(cls) }.is_null());
        assert_eq!(constructed(), ["single"]);
    }

    /// Both levels declare an allocator and a constructor, so on Apple's
    /// runtime both are wrapped and one allocation passes through both.
    #[test]
    fn a_class_chain_is_constructed_root_first_and_each_class_once() {
        // SAFETY: names nothing else uses.
        let derived = unsafe {
            let base = guest_class(
                ns_object(),
                CHAIN_BASE_CLASS,
                construct_base as *const c_void as Imp,
                Some(chain_base_alloc as *const c_void as Imp),
            );
            guest_class(
                base,
                CHAIN_DERIVED_CLASS,
                construct_derived as *const c_void as Imp,
                Some(chain_derived_alloc as *const c_void as Imp),
            )
        };
        // SAFETY: registered above.
        assert!(!unsafe { alloc(derived) }.is_null());
        assert_eq!(constructed(), ["base", "derived"]);
    }

    /// Add `imp` to `cls` (its metaclass when `meta`) under `name` and `types`.
    ///
    /// # Safety
    ///
    /// `cls` must be a fresh class pair this test made.
    unsafe fn add_method(cls: Class, meta: bool, name: &str, imp: Imp, types: &str) {
        let sel_name = host::c_string(name).expect("no NUL");
        let types = host::c_string(types).expect("no NUL");
        // SAFETY: both strings outlive the call, and `cls` is a fresh pair.
        unsafe {
            let sel = host::sel_registerName(sel_name.as_ptr());
            let target = if meta {
                host::object_getClass(cls)
            } else {
                cls
            };
            assert!(
                host::class_addMethod(target, sel, imp, types.as_ptr()),
                "{name} is already present"
            );
        }
    }

    /// A registered subclass built as a guest's is: methods added, then
    /// [`install`], then registered.
    ///
    /// # Safety
    ///
    /// `name` must not be taken.
    unsafe fn cls_with(
        superclass: Class,
        name: &str,
        ctor: Imp,
        destruct: Option<Imp>,
        allocator: Option<Imp>,
    ) -> Class {
        let c_name = host::c_string(name).expect("no NUL");
        // SAFETY: an ordinary class-pair construction, never disposed.
        unsafe {
            let cls = host::objc_allocateClassPair(superclass, c_name.as_ptr(), 0);
            assert!(!cls.is_null(), "{name} is already taken");
            add_method(cls, false, CONSTRUCT, ctor, "@16@0:8");
            if let Some(destruct) = destruct {
                add_method(cls, false, DESTRUCT, destruct, "v16@0:8");
            }
            if let Some(allocator) = allocator {
                add_method(cls, true, ALLOC_WITH_ZONE, allocator, ALLOC_WITH_ZONE_TYPES);
            }
            assert_eq!(install(cls, ctor, name), Vec::new());
            host::objc_registerClassPair(cls);
            cls
        }
    }

    /// A registered subclass with only an `+allocWithZone:` override and no
    /// `.cxx_construct`, so the runtime never wraps it.
    ///
    /// # Safety
    ///
    /// `name` must not be taken.
    unsafe fn alloc_only_class(superclass: Class, name: &str, allocator: Imp) -> Class {
        let c_name = host::c_string(name).expect("no NUL");
        // SAFETY: an ordinary class-pair construction, never disposed.
        unsafe {
            let cls = host::objc_allocateClassPair(superclass, c_name.as_ptr(), 0);
            assert!(!cls.is_null(), "{name} is already taken");
            add_method(cls, true, ALLOC_WITH_ZONE, allocator, ALLOC_WITH_ZONE_TYPES);
            host::objc_registerClassPair(cls);
            cls
        }
    }

    #[test]
    fn a_retry_after_a_failed_construction_constructs_again() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        // The parent's constructor fails once; the child's runs only on the
        // successful retry, so the object is constructed on the second,
        // same-address allocation rather than skipped as already built.
        static PARENT_CTOR: AtomicUsize = AtomicUsize::new(0);
        static CHILD_CTOR: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn parent_ctor(obj: Class, _cmd: Sel) -> Class {
            match PARENT_CTOR.fetch_add(1, Ordering::SeqCst) {
                0 => std::ptr::null_mut(),
                _ => obj,
            }
        }
        extern "C" fn child_ctor(obj: Class, _cmd: Sel) -> Class {
            CHILD_CTOR.fetch_add(1, Ordering::SeqCst);
            obj
        }
        extern "C" fn retry_alloc(cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
            let first = alloc_via_super_of("RosemaryCxxRetryChild", cls, cmd, zone);
            if !first.is_null() {
                return first;
            }
            alloc_via_super_of("RosemaryCxxRetryChild", cls, cmd, zone)
        }

        // SAFETY: fresh names, registered here.
        let child = unsafe {
            let parent = cls_with(
                ns_object(),
                "RosemaryCxxRetryParent",
                parent_ctor as *const c_void as Imp,
                None,
                None,
            );
            cls_with(
                parent,
                "RosemaryCxxRetryChild",
                child_ctor as *const c_void as Imp,
                None,
                Some(retry_alloc as *const c_void as Imp),
            )
        };
        // SAFETY: registered above.
        assert!(!unsafe { alloc(child) }.is_null());
        assert_eq!(
            PARENT_CTOR.load(Ordering::SeqCst),
            2,
            "the parent is constructed again after the failed first attempt"
        );
        assert_eq!(
            CHILD_CTOR.load(Ordering::SeqCst),
            1,
            "the child constructs once, on the retry"
        );
    }

    #[test]
    fn a_subclass_without_a_constructor_allocates_through_super_once() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static ALLOCS: AtomicUsize = AtomicUsize::new(0);
        static PARENT_CTOR: AtomicUsize = AtomicUsize::new(0);

        extern "C" fn parent_ctor(obj: Class, _cmd: Sel) -> Class {
            PARENT_CTOR.fetch_add(1, Ordering::SeqCst);
            obj
        }
        extern "C" fn count_super_alloc(cls: Class, cmd: Sel, zone: *mut c_void) -> Class {
            ALLOCS.fetch_add(1, Ordering::SeqCst);
            alloc_via_super_of("RosemaryCxxAllocOnceChild", cls, cmd, zone)
        }

        // SAFETY: fresh names, registered here.
        let child = unsafe {
            let parent = cls_with(
                ns_object(),
                "RosemaryCxxAllocOnceParent",
                parent_ctor as *const c_void as Imp,
                None,
                None,
            );
            alloc_only_class(
                parent,
                "RosemaryCxxAllocOnceChild",
                count_super_alloc as *const c_void as Imp,
            )
        };
        // SAFETY: registered above.
        assert!(!unsafe { alloc(child) }.is_null());
        assert_eq!(
            ALLOCS.load(Ordering::SeqCst),
            1,
            "the child's allocator must run once, not twice"
        );
        assert_eq!(
            PARENT_CTOR.load(Ordering::SeqCst),
            1,
            "the parent constructs once"
        );
    }

    thread_local! {
        static ORDER_CONSTRUCTED: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
        static ORDER_DESTRUCTED: RefCell<Vec<&'static str>> = const { RefCell::new(Vec::new()) };
    }

    extern "C" fn order_construct_a(obj: Class, _cmd: Sel) -> Class {
        ORDER_CONSTRUCTED.with_borrow_mut(|c| c.push("A"));
        obj
    }
    extern "C" fn order_construct_b(obj: Class, _cmd: Sel) -> Class {
        ORDER_CONSTRUCTED.with_borrow_mut(|c| c.push("B"));
        obj
    }
    extern "C" fn order_construct_c(_obj: Class, _cmd: Sel) -> Class {
        std::ptr::null_mut()
    }
    extern "C" fn order_destruct_a(_obj: Class, _cmd: Sel) {
        ORDER_DESTRUCTED.with_borrow_mut(|d| d.push("A"));
    }
    extern "C" fn order_destruct_b(_obj: Class, _cmd: Sel) {
        ORDER_DESTRUCTED.with_borrow_mut(|d| d.push("B"));
    }

    /// A three-level chain whose constructors run root-first until `C` fails:
    /// the ancestors that already built are destroyed nearest-first, and the
    /// allocation answers nil.
    #[test]
    fn a_failed_construction_destroys_constructed_ancestors_nearest_first() {
        ORDER_CONSTRUCTED.with_borrow_mut(|order| order.clear());
        ORDER_DESTRUCTED.with_borrow_mut(|order| order.clear());
        // SAFETY: fresh names, registered here.
        let derived = unsafe {
            let a = cls_with(
                ns_object(),
                "RosemaryCxxOrderA",
                order_construct_a as *const c_void as Imp,
                Some(order_destruct_a as *const c_void as Imp),
                None,
            );
            let b = cls_with(
                a,
                "RosemaryCxxOrderB",
                order_construct_b as *const c_void as Imp,
                Some(order_destruct_b as *const c_void as Imp),
                None,
            );
            cls_with(
                b,
                "RosemaryCxxOrderC",
                order_construct_c as *const c_void as Imp,
                None,
                None,
            )
        };
        // SAFETY: registered above.
        assert!(unsafe { alloc(derived) }.is_null());
        assert_eq!(
            ORDER_CONSTRUCTED.with_borrow(Clone::clone),
            ["A", "B"],
            "constructors run root-first until the failing one"
        );
        assert_eq!(
            ORDER_DESTRUCTED.with_borrow(Clone::clone),
            ["B", "A"],
            "already-constructed ancestors are destroyed nearest-first"
        );
    }

    // Plain instances have no runtime constructors, so both backends exercise
    // the wrapper's own state machine and the selected libobjc's associations.
    fn instance(cls: Class) -> Class {
        // SAFETY: the tests pass registered classes without C++ ivars.
        let obj = unsafe { host::class_createInstance(cls, 0) };
        assert!(!obj.is_null());
        obj
    }

    #[test]
    fn a_later_temporary_allocation_does_not_hide_the_super_result() {
        let cls = ns_object();
        // SAFETY: a fresh class name, registered before its first allocation.
        let other = unsafe {
            let other = host::objc_allocateClassPair(cls, c"RosemaryCxxTemporary".as_ptr(), 0);
            assert!(!other.is_null());
            host::objc_registerClassPair(other);
            other
        };
        let calls = RefCell::new(Vec::new());
        let count = |obj| {
            calls.borrow_mut().push(obj);
            obj
        };
        let mut temp = std::ptr::null_mut();
        let obj = run_alloc(
            cls,
            cls,
            || {
                let a = run_alloc(cls, std::ptr::null_mut(), || instance(cls), count);
                temp = run_alloc(other, cls, || instance(other), count);
                a
            },
            count,
        );
        assert_eq!(*calls.borrow(), [obj, temp]);
        assert!(FRAMES.with_borrow(Vec::is_empty));
        // SAFETY: both allocations are still live and exclusively ours.
        unsafe {
            host::object_dispose(temp);
            host::object_dispose(obj);
        }
    }

    #[test]
    fn a_same_address_retry_after_a_failed_construct_constructs_again() {
        let cls = ns_object();
        // Keep the storage live so we can inspect the marker after a nil result.
        let addr = instance(cls);
        let mut calls = 0;
        let obj = run_alloc(
            cls,
            cls,
            || {
                let mut attempt = || {
                    run_alloc(
                        cls,
                        std::ptr::null_mut(),
                        || addr,
                        |obj| {
                            calls += 1;
                            if calls == 1 {
                                std::ptr::null_mut()
                            } else {
                                obj
                            }
                        },
                    )
                };
                assert!(attempt().is_null());
                assert!(!is_constructed(addr));
                attempt()
            },
            |_| panic!("the retry already constructed this object"),
        );
        assert_eq!(obj, addr);
        assert_eq!(calls, 2);
        assert!(is_constructed(obj));
        assert!(FRAMES.with_borrow(Vec::is_empty));
        // SAFETY: the simulated failure left the instance live.
        unsafe { host::object_dispose(obj) };
    }

    #[test]
    fn a_temporary_object_at_a_reused_address_is_constructed_again() {
        let cls = ns_object();
        let addr = instance(cls);
        // Reuse the address seen by the wrappers, not a freed pointer in libobjc.
        // Only the backing object changes when malloc chooses another address.
        let live = std::cell::Cell::new(addr);
        let calls = std::cell::Cell::new(0);
        let count = |obj| {
            assert_eq!(obj, addr);
            calls.set(calls.get() + 1);
            obj
        };
        let obj = run_alloc_with_markers(
            cls,
            cls,
            || {
                let temp = run_alloc(cls, std::ptr::null_mut(), || addr, count);
                assert!(is_constructed(temp));
                // SAFETY: the temporary is ours alone. Only its address is reused.
                unsafe { host::object_dispose(temp) };
                live.set(instance(cls));
                assert!(!is_constructed(live.get()));
                addr
            },
            |_| is_constructed(live.get()),
            |_| mark_constructed(live.get()),
            count,
        );
        assert_eq!(obj, addr);
        assert_eq!(calls.get(), 2);
        assert!(is_constructed(live.get()));
        assert!(FRAMES.with_borrow(Vec::is_empty));
        // SAFETY: the second instance is still live.
        unsafe { host::object_dispose(live.get()) };
    }

    #[test]
    fn a_wrapped_chain_constructs_one_object_once() {
        let cls = ns_object();
        let addr = instance(cls);
        let calls = std::cell::Cell::new(0);
        let count = |obj| {
            calls.set(calls.get() + 1);
            obj
        };
        let inner = || run_alloc(cls, std::ptr::null_mut(), || addr, count);
        let middle = || run_alloc(cls, cls, inner, count);
        let obj = run_alloc(cls, cls, middle, count);
        assert_eq!(obj, addr);
        assert_eq!(calls.get(), 1);
        assert!(is_constructed(obj));
        assert!(FRAMES.with_borrow(Vec::is_empty));
        // SAFETY: all three wrappers returned this one live instance.
        unsafe { host::object_dispose(obj) };
    }
}
