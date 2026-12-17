use std::ffi::c_char;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::define::methods;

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

#[repr(C)]
struct ConstantInteger {
    isa: *const Class,
    encoding: *const c_char,
    value: i64,
}

#[repr(C)]
struct ConstantDictionary {
    isa: *const Class,
    options: usize,
    count: usize,
    keys: *const Id,
    objects: *const Id,
}

/// The value one of these holds, as a double and as an integer.
///
/// # Safety
///
/// `receiver` must be an instance of the class the methods below are installed on.
unsafe fn double_of(receiver: Id) -> f64 {
    unsafe { (*(receiver as *const ConstantDouble)).value }
}

unsafe fn float_of(receiver: Id) -> f32 {
    unsafe { (*(receiver as *const ConstantFloat)).value }
}

unsafe fn integer_of(receiver: Id) -> i64 {
    unsafe { (*(receiver as *const ConstantInteger)).value }
}

/// Build the six accessors a number answers, for one storage shape.
///
/// A macro because the six are the same six each time and the only thing that
/// changes is how the value is read - which is exactly the case a list of
/// hand-written near-copies hides.
macro_rules! accessors {
    ($module:ident, $read:expr, $encoding:expr) => {
        mod $module {
            use super::*;

            unsafe extern "C" fn double_value(receiver: Id, _sel: Sel) -> f64 {
                $read(receiver) as f64
            }
            unsafe extern "C" fn float_value(receiver: Id, _sel: Sel) -> f32 {
                $read(receiver) as f32
            }
            unsafe extern "C" fn long_long_value(receiver: Id, _sel: Sel) -> i64 {
                $read(receiver) as i64
            }
            unsafe extern "C" fn int_value(receiver: Id, _sel: Sel) -> i32 {
                $read(receiver) as i32
            }
            unsafe extern "C" fn bool_value(receiver: Id, _sel: Sel) -> bool {
                $read(receiver) as i64 != 0
            }
            unsafe extern "C" fn obj_c_type(receiver: Id, _sel: Sel) -> *const c_char {
                $encoding(receiver)
            }

            /// Every accessor above reads the receiver's own storage, which is
            /// the layout its class was registered with. The `unsafe` is in the
            /// reader passed to this macro.
            ///
            /// Image-resident: there is nothing to free and no count to keep.
            unsafe extern "C" fn retain(receiver: Id, _sel: Sel) -> Id {
                receiver
            }
            unsafe extern "C" fn release(_receiver: Id, _sel: Sel) {}
            unsafe extern "C" fn retain_count(_receiver: Id, _sel: Sel) -> usize {
                usize::MAX
            }

            pub(super) fn install(name: &'static std::ffi::CStr, size: usize) {
                let number =
                    objc::class::lookup(c"NSNumber").expect("CoreFoundation registered NSNumber");
                let class = corefoundation::base::register(name, Some(number), size, false);
                methods!(class, {
                    "doubleValue" => double_value, c"d16@0:8";
                    "floatValue" => float_value, c"f16@0:8";
                    "longLongValue" => long_long_value, c"q16@0:8";
                    "integerValue" => long_long_value, c"q16@0:8";
                    "longValue" => long_long_value, c"q16@0:8";
                    "unsignedIntegerValue" => long_long_value, c"Q16@0:8";
                    "intValue" => int_value, c"i16@0:8";
                    "boolValue" => bool_value, c"B16@0:8";
                    "objCType" => obj_c_type, c"*16@0:8";
                    "retain" => retain, c"@16@0:8";
                    "autorelease" => retain, c"@16@0:8";
                    "release" => release, c"v16@0:8";
                    "dealloc" => release, c"v16@0:8";
                    "retainCount" => retain_count, c"Q16@0:8"
                });
            }
        }
    };
}

fn fixed(encoding: &'static std::ffi::CStr) -> impl Fn(Id) -> *const c_char {
    move |_| encoding.as_ptr()
}

accessors!(doubles, |r| unsafe { double_of(r) }, fixed(c"d"));
accessors!(floats, |r| unsafe { float_of(r) }, fixed(c"f"));
accessors!(integers, |r| unsafe { integer_of(r) }, |r: Id| {
    // The integer form carries its own, because `@(5)` and `@(5L)` are
    // different widths and a caller switching on `-objCType` has to see which.
    // SAFETY: an `NSConstantIntegerNumber`.
    unsafe { (*(r as *const ConstantInteger)).encoding }
});

fn install_constant_collection(class: &'static Class) {
    unsafe extern "C" fn copy_with_zone(receiver: Id, _sel: Sel, _zone: Id) -> Id {
        receiver
    }

    unsafe extern "C" fn retain(receiver: Id, _sel: Sel) -> Id {
        receiver
    }

    unsafe extern "C" fn release(_receiver: Id, _sel: Sel) {}

    unsafe extern "C" fn retain_count(_receiver: Id, _sel: Sel) -> usize {
        usize::MAX
    }

    methods!(class, {
        "copy" => retain, c"@16@0:8";
        "copyWithZone:" => copy_with_zone, c"@24@0:8^{_NSZone=}16";
        "retain" => retain, c"@16@0:8";
        "autorelease" => retain, c"@16@0:8";
        "release" => release, c"v16@0:8";
        "dealloc" => release, c"v16@0:8";
        "retainCount" => retain_count, c"Q16@0:8"
    });
}

mod dictionary {
    use super::*;
    use corefoundation::base::CFTypeRef;
    use corefoundation::callbacks::Policy;

    unsafe fn slice<'a>(ptr: *const Id, count: usize) -> &'a [Id] {
        if count == 0 || ptr.is_null() {
            return &[];
        }
        // SAFETY: Clang emits `count` object pointers in image data.
        unsafe { std::slice::from_raw_parts(ptr, count) }
    }

    unsafe fn keys_and_objects<'a>(receiver: Id) -> (&'a [Id], &'a [Id]) {
        // SAFETY: an `NSConstantDictionary`.
        let dict = unsafe { &*(receiver as *const ConstantDictionary) };
        unsafe {
            (
                slice(dict.keys, dict.count),
                slice(dict.objects, dict.count),
            )
        }
    }

    unsafe extern "C" fn count(receiver: Id, _sel: Sel) -> usize {
        // SAFETY: an `NSConstantDictionary`.
        unsafe { (*(receiver as *const ConstantDictionary)).count }
    }

    unsafe extern "C" fn object_for_key(receiver: Id, _sel: Sel, key: Id) -> Id {
        if key.is_null() {
            return std::ptr::null_mut();
        }
        // SAFETY: an `NSConstantDictionary`.
        let (keys, objects) = unsafe { keys_and_objects(receiver) };
        for (&candidate, &object) in keys.iter().zip(objects.iter()) {
            if candidate == key
                || unsafe { corefoundation::api::CFEqual(candidate as CFTypeRef, key as CFTypeRef) }
                    != 0
            {
                return object;
            }
        }
        std::ptr::null_mut()
    }

    unsafe fn array_of(items: &[Id]) -> Id {
        let raw: Vec<CFTypeRef> = items.iter().map(|&p| p as CFTypeRef).collect();
        // SAFETY: fresh CFArray autoreleased in the current pool.
        unsafe {
            corefoundation::api::CFAutorelease(corefoundation::collections::new_array(
                &raw,
                Policy::from_type_callbacks(),
                false,
            )) as Id
        }
    }

    unsafe extern "C" fn all_keys(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an `NSConstantDictionary`.
        let (keys, _) = unsafe { keys_and_objects(receiver) };
        unsafe { array_of(keys) }
    }

    unsafe extern "C" fn all_values(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an `NSConstantDictionary`.
        let (_, objects) = unsafe { keys_and_objects(receiver) };
        unsafe { array_of(objects) }
    }

    unsafe extern "C" fn key_enumerator(receiver: Id, sel: Sel) -> Id {
        // SAFETY: `all_keys` returns an `NSArray` answering `-objectEnumerator`.
        unsafe {
            let keys = all_keys(receiver, sel);
            let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            send(keys, objc::sel::get("objectEnumerator"))
        }
    }

    unsafe extern "C" fn object_enumerator(receiver: Id, sel: Sel) -> Id {
        // SAFETY: `all_values` returns an `NSArray` answering `-objectEnumerator`.
        unsafe {
            let values = all_values(receiver, sel);
            let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            send(values, objc::sel::get("objectEnumerator"))
        }
    }

    unsafe extern "C" fn mutable_copy(receiver: Id, _sel: Sel) -> Id {
        // SAFETY: an `NSConstantDictionary`.
        let (keys, objects) = unsafe { keys_and_objects(receiver) };
        let pairs: Vec<(CFTypeRef, CFTypeRef)> = keys
            .iter()
            .zip(objects.iter())
            .map(|(&k, &v)| (k as CFTypeRef, v as CFTypeRef))
            .collect();
        corefoundation::collections::new_dictionary(
            &pairs,
            Policy::from_key_callbacks(),
            Policy::from_type_callbacks(),
            true,
        ) as Id
    }

    unsafe extern "C" fn mutable_copy_with_zone(receiver: Id, sel: Sel, _zone: Id) -> Id {
        unsafe { mutable_copy(receiver, sel) }
    }

    pub(super) fn install() {
        let dict =
            objc::class::lookup(c"NSDictionary").expect("CoreFoundation registered NSDictionary");
        let class = corefoundation::base::register(
            c"NSConstantDictionary",
            Some(dict),
            size_of::<ConstantDictionary>(),
            false,
        );
        methods!(class, {
            "count" => count, c"Q16@0:8";
            "objectForKey:" => object_for_key, c"@24@0:8@16";
            "objectForKeyedSubscript:" => object_for_key, c"@24@0:8@16";
            "allKeys" => all_keys, c"@16@0:8";
            "allValues" => all_values, c"@16@0:8";
            "keyEnumerator" => key_enumerator, c"@16@0:8";
            "objectEnumerator" => object_enumerator, c"@16@0:8";
            "mutableCopy" => mutable_copy, c"@16@0:8";
            "mutableCopyWithZone:" => mutable_copy_with_zone, c"@24@0:8^{_NSZone=}16"
        });
        install_constant_collection(class);
    }
}

/// Every class this module owns.
pub const CLASSES: &[&str] = &[
    "NSConstantDoubleNumber",
    "NSConstantFloatNumber",
    "NSConstantIntegerNumber",
    "NSConstantArray",
    "NSConstantDictionary",
];

pub(crate) fn install() {
    doubles::install(c"NSConstantDoubleNumber", size_of::<ConstantDouble>());
    floats::install(c"NSConstantFloatNumber", size_of::<ConstantFloat>());
    integers::install(c"NSConstantIntegerNumber", size_of::<ConstantInteger>());
    let array = objc::class::lookup(c"NSArray").expect("CoreFoundation registered NSArray");
    install_constant_collection(corefoundation::base::register(
        c"NSConstantArray",
        Some(array),
        size_of::<corefoundation::collections::ConstantArray>(),
        false,
    ));
    dictionary::install();
}

#[cfg(test)]
mod tests {
    use super::*;
    use corefoundation::api;
    use corefoundation::base::CFTypeRef;
    use corefoundation::collections::ConstantArray;

    /// The shapes are the compiler's, so the sizes are asserted rather than
    /// chosen: a wrong one reads the value out of the wrong word.
    #[test]
    fn the_layouts_are_the_ones_clang_emits() {
        assert_eq!(size_of::<ConstantDouble>(), 16);
        assert_eq!(size_of::<ConstantFloat>(), 16);
        assert_eq!(size_of::<ConstantInteger>(), 24);
        assert_eq!(size_of::<ConstantArray>(), 24);
        assert_eq!(std::mem::offset_of!(ConstantArray, count), 8);
        assert_eq!(std::mem::offset_of!(ConstantArray, objects), 16);
        assert_eq!(size_of::<ConstantDictionary>(), 40);
        assert_eq!(std::mem::offset_of!(ConstantDouble, value), 8);
        assert_eq!(std::mem::offset_of!(ConstantFloat, value), 8);
        // The integer's value is the *third* word: the second is its encoding.
        assert_eq!(std::mem::offset_of!(ConstantInteger, value), 16);
        assert_eq!(std::mem::offset_of!(ConstantDictionary, options), 8);
        assert_eq!(std::mem::offset_of!(ConstantDictionary, count), 16);
        assert_eq!(std::mem::offset_of!(ConstantDictionary, keys), 24);
        assert_eq!(std::mem::offset_of!(ConstantDictionary, objects), 32);
    }

    #[test]
    fn a_constant_array_bridges_to_cf_and_copies_independently() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSConstantArray").expect("registered");
        let values = ["one", "two"].map(|s| crate::string::from_str(s) as CFTypeRef);
        let literal = ConstantArray {
            isa: objc::class::ptr(class),
            count: values.len(),
            objects: values.as_ptr(),
        };
        let array = &raw const literal as Id;
        let cf = array as CFTypeRef;
        // SAFETY: both the literal and its two strings outlive these calls.
        unsafe {
            let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            let count: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let at: unsafe extern "C" fn(Id, Sel, usize) -> Id =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(api::CFGetTypeID(cf), api::CFArrayGetTypeID());
            assert_eq!(api::CFArrayGetCount(cf), 2);
            assert_eq!(count(array, objc::sel::get("count")), 2);
            assert_eq!(
                at(array, objc::sel::get("objectAtIndex:"), 0),
                values[0] as Id
            );
            assert_eq!(
                at(array, objc::sel::get("objectAtIndexedSubscript:"), 1),
                values[1] as Id
            );
            // The class is published as data under its Mach-O spelling, which
            // is what a guest's literal binds.
            let (_, address) = crate::class_data()
                .into_iter()
                .find(|(symbol, _)| symbol == "_OBJC_CLASS_$_NSConstantArray")
                .expect("_OBJC_CLASS_$_NSConstantArray published");
            assert_eq!(address, objc::class::ptr(class) as usize as u64);
            let probe = crate::string::from_str("two");
            assert_eq!(api::CFArrayContainsValue(cf, 0, 2, probe as CFTypeRef), 1);
            objc::arc::release(probe);
            let copy = send(array, objc::sel::get("copy"));
            assert_eq!(copy, array);
            objc::arc::release(copy);
            let mutable = send(array, objc::sel::get("mutableCopy")) as CFTypeRef;
            api::CFArrayRemoveValueAtIndex(mutable, 0);
            assert_eq!(api::CFArrayGetCount(mutable), 1);
            assert_eq!(api::CFArrayGetValueAtIndex(mutable, 0), values[1]);
            api::CFRelease(mutable);
            assert_eq!(crate::elements_of(array).unwrap(), values);
        }
        for value in values {
            objc::arc::release(value as Id);
        }
    }

    #[test]
    fn an_empty_constant_array_answers_zero_without_reading_objects() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSConstantArray").expect("registered");
        // Clang emits a null `objects` pointer for `@[]`; reading it would fault.
        let literal = ConstantArray {
            isa: objc::class::ptr(class),
            count: 0,
            objects: std::ptr::null(),
        };
        let array = &raw const literal as Id;
        // SAFETY: the literal outlives these calls and holds no elements.
        unsafe {
            let count: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let at: unsafe extern "C" fn(Id, Sel, usize) -> Id =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(count(array, objc::sel::get("count")), 0);
            assert_eq!(api::CFArrayGetCount(array as CFTypeRef), 0);
            assert!(at(array, objc::sel::get("objectAtIndex:"), 0).is_null());
            assert_eq!(crate::elements_of(array).unwrap(), Vec::<CFTypeRef>::new());
        }
    }

    #[test]
    fn a_constant_dictionary_looks_up_and_enumerates() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let class = objc::class::lookup(c"NSConstantDictionary").expect("registered");
        let k1 = crate::string::from_str("first");
        let v1 = crate::string::from_str("one");
        let k2 = crate::string::from_str("second");
        let v2 = crate::string::from_str("two");
        let keys = [k1, k2];
        let objects = [v1, v2];
        let literal = ConstantDictionary {
            isa: objc::class::ptr(class),
            options: 0,
            count: 2,
            keys: keys.as_ptr(),
            objects: objects.as_ptr(),
        };
        // SAFETY: Clang's `NSConstantDictionary` layout with live NSString keys/values.
        unsafe {
            let dict = &literal as *const ConstantDictionary as Id;
            let dict_cf = dict as corefoundation::base::CFTypeRef;
            assert_eq!(api::CFDictionaryContainsValue(dict_cf, v1.cast()), 1);
            assert_eq!(api::CFDictionaryContainsValue(dict_cf, k1.cast()), 0);
            let count: unsafe extern "C" fn(Id, Sel) -> usize =
                std::mem::transmute(objc::msg::entry());
            let send0: unsafe extern "C" fn(Id, Sel) -> Id =
                std::mem::transmute(objc::msg::entry());
            let lookup: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            let is_eq: unsafe extern "C" fn(Id, Sel, Id) -> bool =
                std::mem::transmute(objc::msg::entry());
            assert_eq!(count(dict, objc::sel::get("count")), 2);
            let probe = crate::string::from_str("second");
            assert_eq!(lookup(dict, objc::sel::get("objectForKey:"), probe), v2);
            assert_eq!(lookup(dict, objc::sel::get("valueForKey:"), probe), v2);
            let pairs = crate::pairs_of(dict).expect("pairs_of reads NSConstantDictionary");
            assert_eq!(pairs.len(), 2);

            // Fast enumeration over keys.
            #[repr(C)]
            struct FastEnumState {
                state: usize,
                items: *mut Id,
                mutations: *mut usize,
                extra: [usize; 5],
            }
            let enumerate: unsafe extern "C" fn(
                Id,
                Sel,
                *mut FastEnumState,
                *mut Id,
                usize,
            ) -> usize = std::mem::transmute(objc::msg::entry());
            let mut state = FastEnumState {
                state: 0,
                items: std::ptr::null_mut(),
                mutations: std::ptr::null_mut(),
                extra: [0; 5],
            };
            let mut buf = [std::ptr::null_mut(); 4];
            let n = enumerate(
                dict,
                objc::sel::get("countByEnumeratingWithState:objects:count:"),
                &mut state,
                buf.as_mut_ptr(),
                buf.len(),
            );
            assert_eq!(n, 2);
            assert_eq!(std::slice::from_raw_parts(state.items, n), &[k1, k2]);
            assert_eq!(
                enumerate(
                    dict,
                    objc::sel::get("countByEnumeratingWithState:objects:count:"),
                    &mut state,
                    buf.as_mut_ptr(),
                    buf.len(),
                ),
                0
            );

            // Equality and description against a heap NSDictionary.
            let copy = send0(dict, objc::sel::get("mutableCopy"));
            assert!(is_eq(dict, objc::sel::get("isEqualToDictionary:"), copy));
            assert!(is_eq(dict, objc::sel::get("isEqual:"), copy));
            assert!(is_eq(copy, objc::sel::get("isEqual:"), dict));
            let desc = send0(dict, objc::sel::get("description"));
            let desc_text = String::from_utf8(crate::string::bytes(desc)).unwrap();
            assert!(desc_text.contains("first = one;"));
            assert!(desc_text.contains("second = two;"));
            objc::arc::release(copy);

            // CoreFoundation toll-free bridging read APIs.
            assert_eq!(corefoundation::api::CFDictionaryGetCount(dict_cf), 2);
            assert_eq!(
                corefoundation::api::CFDictionaryGetValue(
                    dict_cf,
                    probe as corefoundation::base::CFTypeRef
                ),
                v2 as corefoundation::base::CFTypeRef
            );
            let mut out_val = std::ptr::null();
            assert_eq!(
                corefoundation::api::CFDictionaryGetValueIfPresent(
                    dict_cf,
                    probe as corefoundation::base::CFTypeRef,
                    &mut out_val
                ),
                1
            );
            assert_eq!(out_val, v2 as corefoundation::base::CFTypeRef);
            assert_eq!(
                corefoundation::api::CFDictionaryContainsKey(
                    dict_cf,
                    probe as corefoundation::base::CFTypeRef
                ),
                1
            );
            let mut out_keys = [std::ptr::null(); 2];
            let mut out_vals = [std::ptr::null(); 2];
            corefoundation::api::CFDictionaryGetKeysAndValues(
                dict_cf,
                out_keys.as_mut_ptr(),
                out_vals.as_mut_ptr(),
            );
            assert_eq!(out_keys[0], k1 as corefoundation::base::CFTypeRef);
            assert_eq!(out_vals[1], v2 as corefoundation::base::CFTypeRef);

            unsafe extern "C" fn count_entries(
                _k: corefoundation::base::CFTypeRef,
                _v: corefoundation::base::CFTypeRef,
                ctx: *mut std::ffi::c_void,
            ) {
                unsafe { *(ctx as *mut usize) += 1 };
            }
            let mut seen = 0usize;
            corefoundation::api::CFDictionaryApplyFunction(
                dict_cf,
                Some(count_entries),
                (&raw mut seen).cast(),
            );
            assert_eq!(seen, 2);
        }
        objc::arc::pool_pop(pool);
    }

    /// An object laid out as the compiler would lay one out reads back.
    #[test]
    fn a_constant_double_reads_its_second_word() {
        crate::bootstrap();
        let class = objc::class::lookup(c"NSConstantDoubleNumber").expect("registered");
        let literal = ConstantDouble {
            isa: objc::class::ptr(class),
            value: 9.25,
        };
        // SAFETY: exactly the layout the class was registered with.
        unsafe {
            let object = &literal as *const ConstantDouble as Id;
            assert_eq!(double_of(object), 9.25);
            assert_eq!(crate::real_of(object), Some(9.25));
            assert_eq!(crate::number_of(object), Some(9));
        }
    }
}
