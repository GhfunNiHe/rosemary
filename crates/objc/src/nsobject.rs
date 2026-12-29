use std::ffi::{CStr, c_void};

use crate::class::{Class, Imp};
use crate::object::Id;
use crate::sel::Sel;

/// Install `NSObject` and its metaclass. Idempotent; called from [`crate::bootstrap`].
pub(crate) fn install() {
    let name = c"NSObject";
    let Some(class) = crate::class::allocate_pair(None, name, 0) else {
        return;
    };
    let meta = class.metaclass();

    // Class methods, on the metaclass. `+alloc` and `+new` are the reason the
    // root metaclass's superclass is the root class: `[NSObject class]` has to
    // resolve from either side.
    add(meta, "alloc", alloc as Imp, c"@16@0:8");
    add(
        meta,
        "allocWithZone:",
        alloc_with_zone as Imp,
        c"@24@0:8^v16",
    );
    add(meta, "new", new as Imp, c"@16@0:8");
    add(meta, "class", class_of_class as Imp, c"#16@0:8");
    add(meta, "superclass", superclass as Imp, c"#16@0:8");
    add(
        meta,
        "isSubclassOfClass:",
        is_subclass_of as Imp,
        c"B24@0:8#16",
    );
    add(
        meta,
        "instancesRespondToSelector:",
        instances_respond as Imp,
        c"B24@0:8:16",
    );
    add(meta, "conformsToProtocol:", conforms as Imp, c"B24@0:8@16");
    add(
        meta,
        "instanceMethodForSelector:",
        instance_method_for as Imp,
        c"^?24@0:8:16",
    );
    // A class is its own copy, which is what lets one be a dictionary key.
    add(meta, "copy", class_of_class as Imp, c"@16@0:8");
    add(
        meta,
        "copyWithZone:",
        class_copy_with_zone as Imp,
        c"@24@0:8^v16",
    );
    add(meta, "initialize", initialize as Imp, c"v16@0:8");
    add(meta, "load", initialize as Imp, c"v16@0:8");

    add(class, "init", init as Imp, c"@16@0:8");
    add(
        class,
        "validateMenuItem:",
        validate_menu_item as Imp,
        c"c24@0:8@16",
    );
    add(class, "dealloc", dealloc as Imp, c"v16@0:8");
    add(class, "retain", retain as Imp, c"@16@0:8");
    add(class, "release", release as Imp, c"v16@0:8");
    add(class, "autorelease", autorelease as Imp, c"@16@0:8");
    add(class, "retainCount", retain_count as Imp, c"Q16@0:8");
    add(class, "self", itself as Imp, c"@16@0:8");
    add(class, "copy", copy as Imp, c"@16@0:8");
    add(class, "mutableCopy", mutable_copy as Imp, c"@16@0:8");
    add(class, "class", class_of as Imp, c"#16@0:8");
    add(class, "superclass", instance_superclass as Imp, c"#16@0:8");
    add(class, "isEqual:", is_equal as Imp, c"B24@0:8@16");
    add(class, "isEqualTo:", is_equal_to as Imp, c"B24@0:8@16");
    add(class, "hash", hash as Imp, c"Q16@0:8");
    add(class, "isKindOfClass:", is_kind_of as Imp, c"B24@0:8#16");
    add(
        class,
        "isMemberOfClass:",
        is_member_of as Imp,
        c"B24@0:8#16",
    );
    add(class, "respondsToSelector:", responds as Imp, c"B24@0:8:16");
    add(class, "isProxy", is_proxy as Imp, c"B16@0:8");
    add(class, "zone", zone as Imp, c"^{_NSZone=}16@0:8");
    add(
        class,
        "methodForSelector:",
        method_for as Imp,
        c"^?24@0:8:16",
    );
    add(class, "performSelector:", perform as Imp, c"@24@0:8:16");
    add(
        class,
        "performSelector:withObject:",
        perform_with as Imp,
        c"@32@0:8:16@24",
    );
    add(
        class,
        "performSelector:withObject:withObject:",
        perform_with_with as Imp,
        c"@40@0:8:16@24@32",
    );
    add(
        class,
        "conformsToProtocol:",
        instance_conforms as Imp,
        c"B24@0:8@16",
    );
    add(
        class,
        "doesNotRecognizeSelector:",
        does_not_recognize as Imp,
        c"v24@0:8:16",
    );
    add(
        meta,
        "resolveInstanceMethod:",
        resolve_nothing as Imp,
        c"B24@0:8:16",
    );
    add(
        meta,
        "resolveClassMethod:",
        resolve_nothing as Imp,
        c"B24@0:8:16",
    );
    add(
        class,
        "forwardingTargetForSelector:",
        no_forwarding_target as Imp,
        c"@24@0:8:16",
    );

    crate::class::register_pair(class);
    install_proxy();
    install_protocol(class);
}

/// `Protocol`, the class every protocol is an instance of. Its behaviour is
/// `NSObject`'s: what a program asks of a protocol goes through the
/// `protocol_*` functions.
fn install_protocol(object: &'static crate::class::Class) {
    if let Some(class) = crate::class::allocate_pair(Some(object), c"Protocol", 0) {
        crate::class::register_pair(class);
    }
}

/// `+resolveInstanceMethod:` and `+resolveClassMethod:` as `NSObject` has
/// them: nothing added. The lookup skips a class whose resolver is this.
unsafe extern "C" fn resolve_nothing(_receiver: Id, _sel: Sel, _selector: Sel) -> bool {
    false
}

pub(crate) fn default_resolver() -> *const c_void {
    resolve_nothing as *const c_void
}

/// `-forwardingTargetForSelector:` as `NSObject` has it: none.
unsafe extern "C" fn no_forwarding_target(_receiver: Id, _sel: Sel, _selector: Sel) -> Id {
    std::ptr::null_mut()
}

pub(crate) fn default_forwarding_target() -> *const c_void {
    no_forwarding_target as *const c_void
}

unsafe extern "C" fn yes(_receiver: Id, _sel: Sel) -> bool {
    true
}

/// `NSProxy`, Foundation's other root class: an object that stands in for
/// another and forwards what it does not answer itself. Declared here rather
/// than in Foundation because a root class's memory management is the
/// runtime's.
///
/// FIXME (ACCURACY): forwarding reaches a target through
/// `-forwardingTargetForSelector:` only; `-forwardInvocation:` needs
/// `NSInvocation`, which this runtime does not have.
fn install_proxy() {
    let Some(class) = crate::class::allocate_pair(None, c"NSProxy", 0) else {
        return;
    };
    let meta = class.metaclass();
    add(meta, "alloc", alloc as Imp, c"@16@0:8");
    add(
        meta,
        "allocWithZone:",
        alloc_with_zone as Imp,
        c"@24@0:8^v16",
    );
    add(meta, "class", class_of_class as Imp, c"#16@0:8");
    add(
        meta,
        "isSubclassOfClass:",
        is_subclass_of_class as Imp,
        c"B24@0:8#16",
    );
    add(meta, "initialize", initialize as Imp, c"v16@0:8");
    add(meta, "load", initialize as Imp, c"v16@0:8");
    add(meta, "respondsToSelector:", responds as Imp, c"B24@0:8:16");
    add(
        meta,
        "resolveInstanceMethod:",
        resolve_nothing as Imp,
        c"B24@0:8:16",
    );
    add(
        meta,
        "resolveClassMethod:",
        resolve_nothing as Imp,
        c"B24@0:8:16",
    );
    add(class, "dealloc", dealloc as Imp, c"v16@0:8");
    add(class, "retain", retain as Imp, c"@16@0:8");
    add(class, "release", release as Imp, c"v16@0:8");
    add(class, "autorelease", autorelease as Imp, c"@16@0:8");
    add(class, "retainCount", retain_count as Imp, c"Q16@0:8");
    add(class, "self", itself as Imp, c"@16@0:8");
    add(class, "class", class_of as Imp, c"#16@0:8");
    add(class, "superclass", instance_superclass as Imp, c"#16@0:8");
    add(class, "isEqual:", is_equal as Imp, c"B24@0:8@16");
    add(class, "hash", hash as Imp, c"Q16@0:8");
    add(class, "isKindOfClass:", is_kind_of as Imp, c"B24@0:8#16");
    add(
        class,
        "isMemberOfClass:",
        is_member_of as Imp,
        c"B24@0:8#16",
    );
    add(class, "respondsToSelector:", responds as Imp, c"B24@0:8:16");
    add(class, "isProxy", yes as Imp, c"B16@0:8");
    add(class, "zone", zone as Imp, c"^{_NSZone=}16@0:8");
    add(
        class,
        "conformsToProtocol:",
        instance_conforms as Imp,
        c"B24@0:8@16",
    );
    add(
        class,
        "forwardingTargetForSelector:",
        no_forwarding_target as Imp,
        c"@24@0:8:16",
    );
    add(
        class,
        "doesNotRecognizeSelector:",
        does_not_recognize as Imp,
        c"v24@0:8:16",
    );
    crate::class::register_pair(class);
}

fn add(class: &'static Class, sel: &str, imp: Imp, types: &CStr) {
    class.add_method(crate::sel::get(sel), imp, types);
}

/// The class a message was sent to, whichever side of the pair it arrived on.
///
/// # Safety
///
/// `receiver` must be a class pointer.
unsafe fn as_class(receiver: Id) -> &'static Class {
    match unsafe { crate::class::from_ptr(receiver as *const Class) } {
        Some(class) => class,
        None => crate::fail!("a class method was sent to nil"),
    }
}

/// Send `receiver` a message taking one word and returning an object.
///
/// Resolved rather than called directly, which is the whole point: `+alloc` has
/// to reach a subclass's `+allocWithZone:`, and a category that replaces one of
/// these has to be reached too.
///
/// # Safety
///
/// `receiver` must be a live object, and the method must be
/// `id (*)(id, SEL, void *)`.
unsafe fn send1(receiver: Id, sel: Sel, argument: *mut c_void) -> Id {
    let Some(method) = (unsafe { crate::object::class_of(receiver) }).and_then(|c| c.method(sel))
    else {
        return std::ptr::null_mut();
    };
    let f: unsafe extern "C" fn(Id, Sel, *mut c_void) -> Id =
        unsafe { std::mem::transmute(method.implementation()) };
    unsafe { f(receiver, sel, argument) }
}

/// `+alloc` is `[self allocWithZone:nil]`, and not a shortcut to the allocator.
///
/// A class that overrides `+allocWithZone:` must be the one that allocates. Its
/// `.cxx_construct`s run in `create_instance`, so whichever allocator it ends
/// in constructs the instance exactly once.
unsafe extern "C" fn alloc(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: `+alloc`'s receiver is the class, and `+allocWithZone:` takes one
    // pointer and returns an object.
    unsafe {
        send1(
            receiver,
            crate::sel::get("allocWithZone:"),
            std::ptr::null_mut(),
        )
    }
}

unsafe extern "C" fn alloc_with_zone(receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
    // SAFETY: as `alloc`; the zone has meant nothing for twenty years.
    crate::object::create_instance(unsafe { as_class(receiver) }, 0)
}

/// `+new` is `[[self alloc] init]`, both of them resolved.
unsafe extern "C" fn new(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a class.
    let object = unsafe { send1(receiver, crate::sel::get("alloc"), std::ptr::null_mut()) };
    if object.is_null() {
        return object;
    }
    // SAFETY: a freshly allocated object, and `-init` is `id (*)(id, SEL)`.
    unsafe { send1(object, crate::sel::get("init"), std::ptr::null_mut()) }
}

unsafe extern "C" fn init(receiver: Id, _sel: Sel) -> Id {
    receiver
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    crate::arc::finalize(receiver);
}

unsafe extern "C" fn retain(receiver: Id, _sel: Sel) -> Id {
    crate::arc::retain(receiver)
}

unsafe extern "C" fn release(receiver: Id, _sel: Sel) {
    crate::arc::release(receiver);
}

unsafe extern "C" fn autorelease(receiver: Id, _sel: Sel) -> Id {
    crate::arc::autorelease(receiver)
}

unsafe extern "C" fn retain_count(receiver: Id, _sel: Sel) -> usize {
    crate::arc::retain_count(receiver)
}

unsafe extern "C" fn itself(receiver: Id, _sel: Sel) -> Id {
    receiver
}

/// `-class` is the class; `+class` is the class itself, not the metaclass.
unsafe extern "C" fn class_of(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: an instance.
    unsafe { crate::object::class_of(receiver) }
        .map_or(std::ptr::null_mut(), |c| crate::class::ptr(c) as Id)
}

unsafe extern "C" fn class_of_class(receiver: Id, _sel: Sel) -> Id {
    receiver
}

unsafe extern "C" fn superclass(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a class.
    unsafe { as_class(receiver) }
        .superclass()
        .map_or(std::ptr::null_mut(), |c| crate::class::ptr(c) as Id)
}

/// `+isSubclassOfClass:`: whether the receiving class is `class` or descends
/// from it. The receiver is a class object; its `isa` is a metaclass, whose own
/// superclass chain would answer the wrong question (a root metaclass inherits
/// from the root *class*), so the class pointer itself is the start of the
/// chain to walk.
///
/// # Safety
///
/// `receiver` must be a class pointer and `class` a class pointer or null.
unsafe extern "C" fn is_subclass_of(receiver: Id, _sel: Sel, class: Id) -> bool {
    // SAFETY: a class pointer, or null for a class-message receiver gone wrong.
    let Some(mine) = (unsafe { crate::class::from_ptr(receiver as *const Class) }) else {
        return false;
    };
    // SAFETY: a class pointer this runtime produced, or null.
    let Some(theirs) = (unsafe { crate::class::from_ptr(class as *const Class) }) else {
        return false;
    };
    mine.chain().any(|c| std::ptr::eq(c, theirs))
}

unsafe extern "C" fn instance_superclass(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: an instance.
    unsafe { crate::object::class_of(receiver) }
        .and_then(|c| c.superclass())
        .map_or(std::ptr::null_mut(), |c| crate::class::ptr(c) as Id)
}

/// `NSProxy`'s `+isSubclassOfClass:`, sharing NSObject's safe implementation.
unsafe extern "C" fn is_subclass_of_class(receiver: Id, sel: Sel, class: Id) -> bool {
    unsafe { is_subclass_of(receiver, sel, class) }
}

unsafe extern "C" fn is_equal(receiver: Id, _sel: Sel, other: Id) -> bool {
    receiver == other
}

/// `-isEqualTo:`, of `NSComparisonMethods`: the receiver's own `-isEqual:`.
unsafe extern "C" fn is_equal_to(receiver: Id, _sel: Sel, other: Id) -> bool {
    let Some(method) = (unsafe { crate::object::class_of(receiver) })
        .and_then(|class| class.method(crate::sel::get("isEqual:")))
    else {
        return false;
    };
    // SAFETY: `-isEqual:` is `BOOL (id, SEL, id)`.
    let f: unsafe extern "C" fn(Id, Sel, Id) -> bool =
        unsafe { std::mem::transmute(method.implementation()) };
    unsafe { f(receiver, crate::sel::get("isEqual:"), other) }
}

unsafe extern "C" fn hash(receiver: Id, _sel: Sel) -> usize {
    receiver as usize
}

unsafe extern "C" fn is_proxy(_receiver: Id, _sel: Sel) -> bool {
    false
}

unsafe extern "C" fn zone(_receiver: Id, _sel: Sel) -> *mut c_void {
    std::ptr::null_mut()
}

unsafe extern "C" fn is_kind_of(receiver: Id, _sel: Sel, class: Id) -> bool {
    // SAFETY: an instance and a class.
    let Some(mine) = (unsafe { crate::object::class_of(receiver) }) else {
        return false;
    };
    // SAFETY: a class pointer this runtime produced, or null.
    let Some(theirs) = (unsafe { crate::class::from_ptr(class as *const Class) }) else {
        return false;
    };
    mine.chain().any(|c| std::ptr::eq(c, theirs))
}

/// `[self class] == class`, as Apple has it: sent, so an object that answers
/// `-class` with a class other than its `isa` (a KVO-notifying object, a
/// proxy) is a member of the class it answers.
unsafe extern "C" fn is_member_of(receiver: Id, _sel: Sel, class: Id) -> bool {
    // SAFETY: `Class (id, SEL)`.
    let mine = unsafe {
        let f: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(crate::msg::entry());
        f(receiver, crate::sel::get("class"))
    };
    !mine.is_null() && mine == class
}

unsafe extern "C" fn responds(receiver: Id, _sel: Sel, selector: Sel) -> bool {
    // SAFETY: an instance.
    unsafe { crate::object::class_of(receiver) }.is_some_and(|c| c.method(selector).is_some())
}

unsafe extern "C" fn instances_respond(receiver: Id, _sel: Sel, selector: Sel) -> bool {
    // SAFETY: a class.
    unsafe { as_class(receiver) }.method(selector).is_some()
}

/// The `IMP` for `selector` on `receiver`'s class, or the stub that reports the
/// message rather than the nil a caller would jump to. See [`crate::msg::forward`].
///
/// # Safety
///
/// `receiver` must be a live object.
unsafe fn imp_for(receiver: Id, selector: Sel) -> Imp {
    let imp = unsafe { crate::object::class_of(receiver) }.map_or(std::ptr::null(), |c| {
        crate::class::method_implementation(c, selector)
    });
    match imp.is_null() {
        true => crate::msg::forward(),
        false => imp,
    }
}

/// `-methodForSelector:`, which a class receiver answers about its *class*
/// methods: `class_of` a class is its metaclass, which is where those live.
unsafe extern "C" fn method_for(receiver: Id, _sel: Sel, selector: Sel) -> Imp {
    // SAFETY: an instance.
    unsafe { imp_for(receiver, selector) }
}

unsafe extern "C" fn instance_method_for(receiver: Id, _sel: Sel, selector: Sel) -> Imp {
    // SAFETY: a class.
    let imp = crate::class::method_implementation(unsafe { as_class(receiver) }, selector);
    match imp.is_null() {
        true => crate::msg::forward(),
        false => imp,
    }
}

/// The `-performSelector:` family, resolved and called rather than routed
/// through `objc_msgSend`: the guest's sends are intercepted before they reach
/// it, so a send made from here has to find the implementation itself.
unsafe extern "C" fn perform(receiver: Id, _sel: Sel, selector: Sel) -> Id {
    // SAFETY: an instance, and `imp_for` answers an implementation of
    // `selector`, whose prototype begins with the receiver and the selector.
    let f: unsafe extern "C" fn(Id, Sel) -> Id =
        unsafe { std::mem::transmute(imp_for(receiver, selector)) };
    unsafe { f(receiver, selector) }
}

unsafe extern "C" fn perform_with(receiver: Id, _sel: Sel, selector: Sel, object: Id) -> Id {
    // SAFETY: as `perform`, for a method taking one object.
    let f: unsafe extern "C" fn(Id, Sel, Id) -> Id =
        unsafe { std::mem::transmute(imp_for(receiver, selector)) };
    unsafe { f(receiver, selector, object) }
}

unsafe extern "C" fn perform_with_with(
    receiver: Id,
    _sel: Sel,
    selector: Sel,
    first: Id,
    second: Id,
) -> Id {
    // SAFETY: as `perform`, for a method taking two objects.
    let f: unsafe extern "C" fn(Id, Sel, Id, Id) -> Id =
        unsafe { std::mem::transmute(imp_for(receiver, selector)) };
    unsafe { f(receiver, selector, first, second) }
}

unsafe extern "C" fn conforms(receiver: Id, _sel: Sel, protocol: Id) -> bool {
    // SAFETY: a class and a protocol.
    let class = unsafe { as_class(receiver) };
    protocol_of(protocol).is_some_and(|p| class.conforms_to(p))
}

unsafe extern "C" fn instance_conforms(receiver: Id, _sel: Sel, protocol: Id) -> bool {
    // SAFETY: an instance.
    let Some(class) = (unsafe { crate::object::class_of(receiver) }) else {
        return false;
    };
    protocol_of(protocol).is_some_and(|p| class.conforms_to(p))
}

fn protocol_of(protocol: Id) -> Option<&'static crate::protocol::Protocol> {
    // SAFETY: a `Protocol *` this runtime produced, or null.
    (!protocol.is_null()).then(|| unsafe { &*(protocol as *const crate::protocol::Protocol) })
}

unsafe extern "C" fn does_not_recognize(receiver: Id, _sel: Sel, selector: Sel) {
    // SAFETY: the receiver of a message, so a live object.
    let line = unsafe { crate::msg::describe_unrecognised(receiver, selector) };
    crate::fail!("{line}");
}

/// `-copy` is `[self copyWithZone:nil]`, sent rather than looked up here.
///
/// `NSObject` does not adopt `NSCopying`: a class that has no `-copyWithZone:`
/// reaches the runtime's unrecognised-selector failure, which is Apple's
/// exception, and names the selector that is missing rather than `-copy`.
unsafe extern "C" fn copy(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: `-copyWithZone:` is `id (id, SEL, NSZone *)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, *mut c_void) -> Id =
            std::mem::transmute(crate::msg::entry());
        f(
            receiver,
            crate::sel::get("copyWithZone:"),
            std::ptr::null_mut(),
        )
    }
}

/// `-mutableCopy` is `[self mutableCopyWithZone:nil]`, as [`copy`].
unsafe extern "C" fn mutable_copy(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: `-mutableCopyWithZone:` is `id (id, SEL, NSZone *)`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, *mut c_void) -> Id =
            std::mem::transmute(crate::msg::entry());
        f(
            receiver,
            crate::sel::get("mutableCopyWithZone:"),
            std::ptr::null_mut(),
        )
    }
}

unsafe extern "C" fn class_copy_with_zone(receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
    receiver
}

/// `+initialize` and `+load`, which `NSObject` answers by doing nothing.
unsafe extern "C" fn initialize(_receiver: Id, _sel: Sel) {}

/// `NSObject`'s default menu-item validation leaves an item enabled.
unsafe extern "C" fn validate_menu_item(_receiver: Id, _sel: Sel, _item: Id) -> u8 {
    1
}

#[cfg(test)]
mod tests {
    use std::ffi::c_void;

    use super::*;
    use crate::sel;

    unsafe extern "C" fn answer(_receiver: Id, _sel: Sel) -> Id {
        42 as Id
    }

    /// An instance of a fresh subclass of `NSObject` implementing `-answer`.
    ///
    /// The name is the caller's because class names are global and the tests
    /// share a process.
    fn instance(name: &CStr) -> Id {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), name, 0).expect("a fresh name");
        assert!(class.add_method(sel::get("answer"), answer as Imp, c"@16@0:8"));
        crate::class::register_pair(class);
        crate::object::create_instance(class, 0)
    }

    /// Send a message taking one word and returning one, as a call site does.
    fn send(receiver: Id, name: &str, argument: *const c_void) -> *const c_void {
        // SAFETY: an instance made above.
        let class = unsafe { crate::object::class_of(receiver) }.expect("an instance");
        let sel = sel::get(name);
        let imp = crate::class::method_implementation(class, sel);
        assert!(!imp.is_null(), "NSObject answers -{name}");
        // SAFETY: every method reached here takes one word and returns one.
        let f: unsafe extern "C" fn(Id, Sel, *const c_void) -> *const c_void =
            unsafe { std::mem::transmute(imp) };
        unsafe { f(receiver, sel, argument) }
    }

    thread_local! {
        static DESTRUCTED: std::cell::RefCell<Vec<&'static str>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn destruct_base(_receiver: Id, _sel: Sel) {
        DESTRUCTED.with(|d| d.borrow_mut().push("base"));
    }

    unsafe extern "C" fn destruct_derived(_receiver: Id, _sel: Sel) {
        DESTRUCTED.with(|d| d.borrow_mut().push("derived"));
    }

    /// ARC releases strong ivars in `.cxx_destruct`; each class's own runs
    /// once, nearest first, and a class without one is skipped.
    #[test]
    fn releasing_the_last_reference_runs_each_cxx_destruct_nearest_first() {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let destruct = sel::get(".cxx_destruct");
        let base = crate::class::allocate_pair(Some(nsobject), c"RosemaryDestructBase", 0)
            .expect("a fresh name");
        assert!(base.add_method(destruct, destruct_base as Imp, c"v16@0:8"));
        crate::class::register_pair(base);
        let middle = crate::class::allocate_pair(Some(base), c"RosemaryDestructMiddle", 0)
            .expect("a fresh name");
        crate::class::register_pair(middle);
        let derived = crate::class::allocate_pair(Some(middle), c"RosemaryDestructDerived", 0)
            .expect("a fresh name");
        assert!(derived.add_method(destruct, destruct_derived as Imp, c"v16@0:8"));
        crate::class::register_pair(derived);

        crate::arc::release(crate::object::create_instance(derived, 0));
        assert_eq!(DESTRUCTED.with(|d| d.borrow().clone()), ["derived", "base"]);
    }

    thread_local! {
        static CONSTRUCTED: std::cell::RefCell<Vec<&'static str>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn construct_base(receiver: Id, _sel: Sel) -> Id {
        CONSTRUCTED.with(|c| c.borrow_mut().push("base"));
        receiver
    }

    unsafe extern "C" fn construct_derived(receiver: Id, _sel: Sel) -> Id {
        CONSTRUCTED.with(|c| c.borrow_mut().push("derived"));
        receiver
    }

    unsafe extern "C" fn construct_failing(_receiver: Id, _sel: Sel) -> Id {
        std::ptr::null_mut()
    }

    /// A base and a derived class with a `.cxx_construct` each, and a middle
    /// class between them with none.
    fn constructible_chain(prefix: &str) -> &'static crate::class::Class {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let construct = sel::get(".cxx_construct");
        let name = |part: &str| std::ffi::CString::new(format!("{prefix}{part}")).unwrap();
        let base =
            crate::class::allocate_pair(Some(nsobject), &name("Base"), 0).expect("a fresh name");
        assert!(base.add_method(construct, construct_base as Imp, c"@16@0:8"));
        crate::class::register_pair(base);
        let middle =
            crate::class::allocate_pair(Some(base), &name("Middle"), 0).expect("a fresh name");
        crate::class::register_pair(middle);
        let derived =
            crate::class::allocate_pair(Some(middle), &name("Derived"), 0).expect("a fresh name");
        assert!(derived.add_method(construct, construct_derived as Imp, c"@16@0:8"));
        crate::class::register_pair(derived);
        derived
    }

    /// `+alloc` reaches `class_createInstance`'s path, which constructs each
    /// class's own `.cxx_construct` once, root-first.
    #[test]
    fn allocating_runs_each_cxx_construct_root_first_once() {
        let derived = constructible_chain("RosemaryConstructOrder");
        let class: Id = crate::class::ptr(derived).cast();
        let object = send(class, "alloc", std::ptr::null());
        assert!(!object.is_null());
        assert_eq!(
            CONSTRUCTED.with(|c| c.borrow().clone()),
            ["base", "derived"]
        );
    }

    /// A copy takes its fields from the original, so nothing constructs them.
    #[test]
    fn an_unconstructed_instance_skips_cxx_construct() {
        let derived = constructible_chain("RosemaryConstructSkipped");
        assert!(!crate::object::create_instance_unconstructed(derived, 0).is_null());
        assert!(CONSTRUCTED.with(|c| c.borrow().is_empty()));
    }

    #[test]
    fn a_cxx_construct_answering_nil_fails_the_allocation() {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let class = crate::class::allocate_pair(Some(nsobject), c"RosemaryConstructFails", 0)
            .expect("a fresh name");
        assert!(class.add_method(
            sel::get(".cxx_construct"),
            construct_failing as Imp,
            c"@16@0:8"
        ));
        crate::class::register_pair(class);
        assert!(crate::object::create_instance(class, 0).is_null());
    }

    /// `+isSubclassOfClass:` is a class method, so it must walk the receiver's
    /// class chain rather than its metaclass's: a root metaclass's superclass
    /// is the root class, which would make unrelated classes compare equal if
    /// the metaclass chain were used.
    #[test]
    fn a_class_knows_its_subclasses_and_not_its_siblings() {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let base = crate::class::allocate_pair(Some(nsobject), c"RosemarySubclassBase", 0)
            .expect("a fresh name");
        crate::class::register_pair(base);
        let derived = crate::class::allocate_pair(Some(base), c"RosemarySubclassDerived", 0)
            .expect("a fresh name");
        crate::class::register_pair(derived);
        let sibling = crate::class::allocate_pair(Some(nsobject), c"RosemarySubclassSibling", 0)
            .expect("a fresh name");
        crate::class::register_pair(sibling);

        // SAFETY: all three are class pointers, and `+isSubclassOfClass:` is
        // `bool (Class, SEL, Class)`.
        unsafe {
            let ask = |receiver: &'static Class, candidate: &'static Class| -> bool {
                let meta = receiver.metaclass();
                let imp = crate::class::method_implementation(meta, sel::get("isSubclassOfClass:"));
                assert!(!imp.is_null(), "NSObject answers +isSubclassOfClass:");
                let f: unsafe extern "C" fn(Id, Sel, Id) -> bool = std::mem::transmute(imp);
                f(
                    crate::class::ptr(receiver) as Id,
                    sel::get("isSubclassOfClass:"),
                    crate::class::ptr(candidate) as Id,
                )
            };
            assert!(ask(derived, derived));
            assert!(ask(derived, base));
            assert!(ask(derived, nsobject));
            assert!(!ask(base, derived));
            assert!(!ask(derived, sibling));
            assert!(!ask(
                derived,
                crate::class::lookup(c"NSProxy").expect("NSProxy")
            ));

            // The same class method works on the other root's metaclass.
            let proxy = crate::class::lookup(c"NSProxy").expect("NSProxy");
            let proxy_child =
                crate::class::allocate_pair(Some(proxy), c"RosemarySubclassProxyChild", 0)
                    .expect("a fresh name");
            crate::class::register_pair(proxy_child);
            assert!(ask(proxy_child, proxy));
            assert!(!ask(proxy_child, base));
        }
    }

    /// Allocated by the host and by `+alloc` alike.
    #[test]
    fn an_instance_has_its_cxx_ivars_constructed_once_from_the_root_down() {
        let derived = constructible_chain("RosemaryConstructBoth");
        assert!(!crate::object::create_instance(derived, 0).is_null());
        assert_eq!(
            CONSTRUCTED.with(|c| c.borrow().clone()),
            ["base", "derived"]
        );
        CONSTRUCTED.with(|c| c.borrow_mut().clear());
        // SAFETY: a registered class, whose `+alloc` is `NSObject`'s.
        unsafe { alloc(crate::class::ptr(derived) as Id, sel::get("alloc")) };
        assert_eq!(
            CONSTRUCTED.with(|c| c.borrow().clone()),
            ["base", "derived"]
        );
    }

    #[test]
    fn method_for_selector_answers_the_installed_imp() {
        let object = instance(c"RosemaryMethodForA");
        let found = send(
            object,
            "methodForSelector:",
            sel::get("answer") as *const c_void,
        );
        assert_eq!(found, answer as *const c_void);
    }

    /// The nil this used to answer is a jump to zero at the call site, which
    /// reports neither the class nor the selector.
    #[test]
    fn method_for_selector_never_answers_nil() {
        let object = instance(c"RosemaryMethodForB");
        let found = send(
            object,
            "methodForSelector:",
            sel::get("absent") as *const c_void,
        );
        assert_eq!(found, crate::msg::forward());
    }

    #[test]
    fn perform_selector_reaches_the_method() {
        let object = instance(c"RosemaryMethodForC");
        let result = send(
            object,
            "performSelector:",
            sel::get("answer") as *const c_void,
        );
        assert_eq!(result as usize, 42);
    }

    unsafe extern "C" fn copy_with_zone(_receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
        7 as Id
    }

    /// `-copy` is the class's `-copyWithZone:`, found by dispatch rather than
    /// answered by `NSObject`.
    #[test]
    fn copy_sends_copy_with_zone() {
        let object = instance(c"RosemaryCopyA");
        // SAFETY: an instance made above.
        let class = unsafe { crate::object::class_of(object) }.expect("an instance");
        assert!(class.add_method(
            sel::get("copyWithZone:"),
            copy_with_zone as Imp,
            c"@24@0:8^v16"
        ));
        assert_eq!(send(object, "copy", std::ptr::null()) as usize, 7);
    }

    /// A class copies to itself.
    #[test]
    fn a_class_is_its_own_copy() {
        crate::bootstrap();
        let class = crate::class::ptr(crate::class::lookup(c"NSObject").expect("NSObject")) as Id;
        // SAFETY: `+copy` is `id (Class, SEL)`.
        assert_eq!(unsafe { copy_class(class) }, class);
    }

    /// # Safety
    ///
    /// `class` is a class pointer.
    unsafe fn copy_class(class: Id) -> Id {
        let meta = unsafe { crate::object::class_of(class) }.expect("a metaclass");
        let imp = crate::class::method_implementation(meta, sel::get("copy"));
        // SAFETY: `+copy` is `id (Class, SEL)`.
        let f: unsafe extern "C" fn(Id, Sel) -> Id = unsafe { std::mem::transmute(imp) };
        unsafe { f(class, sel::get("copy")) }
    }

    thread_local! {
        static INITIALIZED: std::cell::RefCell<Vec<String>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn record_initialize(receiver: Id, _sel: Sel) {
        // SAFETY: the receiver is a class.
        let name = unsafe { crate::class::from_ptr(receiver as *const Class) }
            .expect("a class")
            .name_str()
            .to_string();
        INITIALIZED.with(|i| i.borrow_mut().push(name));
    }

    /// `+initialize` runs once per class before its first message, superclass
    /// first; a subclass without its own runs the inherited one as itself.
    #[test]
    fn initialize_is_sent_once_per_class_superclass_first() {
        crate::bootstrap();
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let base = crate::class::allocate_pair(Some(nsobject), c"RosemaryInitBase", 0)
            .expect("a fresh name");
        base.metaclass()
            .add_method(sel::get("initialize"), record_initialize as Imp, c"v16@0:8");
        crate::class::register_pair(base);
        let derived = crate::class::allocate_pair(Some(base), c"RosemaryInitDerived", 0)
            .expect("a fresh name");
        crate::class::register_pair(derived);

        crate::class::ensure_initialized(derived);
        crate::class::ensure_initialized(derived.metaclass());
        crate::class::ensure_initialized(base);
        assert_eq!(
            INITIALIZED.with(|i| i.borrow().clone()),
            ["RosemaryInitBase", "RosemaryInitDerived"]
        );
    }

    use std::sync::atomic::{AtomicUsize, Ordering};

    /// The value held by an object's association, so its release is observable
    /// after the object itself is gone.
    static ASSOC_VALUE: AtomicUsize = AtomicUsize::new(0);
    static ASSOC_KEY: u8 = 0;

    thread_local! {
        static WEAK_SLOT: std::cell::Cell<Id> = const { std::cell::Cell::new(std::ptr::null_mut()) };
        static ROLLBACK_ORDER: std::cell::RefCell<Vec<&'static str>> =
            const { std::cell::RefCell::new(Vec::new()) };
    }

    unsafe extern "C" fn rb_construct_a(obj: Id, _sel: Sel) -> Id {
        ROLLBACK_ORDER.with_borrow_mut(|order| order.push("construct A"));
        obj
    }

    unsafe extern "C" fn rb_construct_b(obj: Id, _sel: Sel) -> Id {
        ROLLBACK_ORDER.with_borrow_mut(|order| order.push("construct B"));
        // A weak reference to the object under construction, and an owned
        // association, both of which the failure path must drop.
        let slot = WEAK_SLOT.with(|slot| slot.as_ptr());
        // SAFETY: `slot` is this thread's own word.
        crate::arc::store_weak(slot, obj);
        let value = ASSOC_VALUE.load(Ordering::SeqCst) as Id;
        // `ASSOC_KEY` is a static whose address is a stable association key.
        crate::arc::set_associated_with_policy(
            obj,
            (&raw const ASSOC_KEY).cast(),
            value,
            crate::arc::OBJC_ASSOCIATION_RETAIN,
        );
        obj
    }

    unsafe extern "C" fn rb_construct_c_fails(_obj: Id, _sel: Sel) -> Id {
        std::ptr::null_mut()
    }

    unsafe extern "C" fn rb_destruct_a(_obj: Id, _sel: Sel) {
        ROLLBACK_ORDER.with_borrow_mut(|order| order.push("destruct A"));
    }

    unsafe extern "C" fn rb_destruct_b(_obj: Id, _sel: Sel) {
        ROLLBACK_ORDER.with_borrow_mut(|order| order.push("destruct B"));
    }

    /// The scenario, run in a child with hardening on so the failure path's
    /// finalization is actually asserted.
    fn rollback_child() {
        crate::debug::enable();
        crate::bootstrap();
        ROLLBACK_ORDER.with_borrow_mut(|order| order.clear());
        let nsobject = crate::class::lookup(c"NSObject").expect("NSObject");
        let construct = sel::get(".cxx_construct");
        let destruct = sel::get(".cxx_destruct");
        let a = crate::class::allocate_pair(Some(nsobject), c"RosemaryRollbackA", 0).expect("A");
        assert!(a.add_method(construct, rb_construct_a as Imp, c"@16@0:8"));
        assert!(a.add_method(destruct, rb_destruct_a as Imp, c"v16@0:8"));
        crate::class::register_pair(a);
        let b = crate::class::allocate_pair(Some(a), c"RosemaryRollbackB", 0).expect("B");
        assert!(b.add_method(construct, rb_construct_b as Imp, c"@16@0:8"));
        assert!(b.add_method(destruct, rb_destruct_b as Imp, c"v16@0:8"));
        crate::class::register_pair(b);
        let c = crate::class::allocate_pair(Some(b), c"RosemaryRollbackC", 0).expect("C");
        assert!(c.add_method(construct, rb_construct_c_fails as Imp, c"@16@0:8"));
        crate::class::register_pair(c);

        // A retain-counted value the association owns, and a zeroed weak slot.
        let value = crate::object::create_instance(nsobject, 0);
        assert!(!value.is_null());
        ASSOC_VALUE.store(value as usize, Ordering::SeqCst);
        WEAK_SLOT.with(|slot| slot.set(std::ptr::null_mut()));

        let object = crate::object::create_instance(c, 0);
        assert!(
            object.is_null(),
            "a failing .cxx_construct fails the allocation"
        );
        assert_eq!(
            ROLLBACK_ORDER.with_borrow(Clone::clone),
            ["construct A", "construct B", "destruct B", "destruct A"],
            "constructed ancestors are destroyed nearest-first"
        );
        assert_eq!(
            WEAK_SLOT.with(|slot| slot.get()),
            std::ptr::null_mut(),
            "the weak slot is cleared"
        );
        assert_eq!(
            crate::arc::retain_count(value),
            1,
            "the association released its value"
        );
        crate::arc::release(value);
    }

    /// A three-level chain whose `C` constructor fails: the already-built `B`
    /// and `A` are destroyed in that order, the weak slot and association are
    /// dropped, the allocation answers nil, and hardening does not abort.
    #[test]
    fn failed_construction_rolls_back_and_does_not_abort_under_debug() {
        if std::env::var("ROSEMARY_OBJC_ROLLBACK_TEST").is_ok() {
            rollback_child();
            return;
        }
        let executable = std::env::current_exe().expect("current test executable");
        let output = std::process::Command::new(&executable)
            .args([
                "--exact",
                "nsobject::tests::failed_construction_rolls_back_and_does_not_abort_under_debug",
                "--nocapture",
            ])
            .env("ROSEMARY_OBJC_ROLLBACK_TEST", "1")
            .output()
            .expect("run rollback child");
        assert!(
            output.status.success(),
            "child aborted: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}
