use core::ffi::c_void;

use microlift::arch::x86_64::context::RegisterContext;

use crate::abi::{Callbacks, GuestMemory, Result};
use crate::shims::bind;
use crate::shims::host::builtin_or_host;

fn current_token_range(
    symbol: &str,
    ctx: &mut RegisterContext,
    _mem: &mut dyn GuestMemory,
) -> Result<()> {
    let address = super::host::builtin_or_host(symbol)?;
    let get_range: unsafe extern "C" fn(*const c_void) -> corefoundation::api::CFRange =
        unsafe { core::mem::transmute(address) };
    let range = unsafe { get_range(ctx.rdi as *const c_void) };
    ctx.rax = range.location as u64;
    ctx.rdx = range.length as u64;
    Ok(())
}

fn dynamic_store_key_create(
    symbol: &str,
    ctx: &mut RegisterContext,
    _mem: &mut dyn GuestMemory,
) -> Result<()> {
    if !crate::frameworks::using_builtin() {
        // A host format could consume floating-point or stack arguments.
        return Err(crate::abi::AbiError::Refused {
            symbol: symbol.to_owned(),
            reason: "emulated SCDynamicStoreKeyCreate requires the built-in format parser",
        });
    }
    // SAFETY: the guest passes two named pointers. The parser only consumes
    // supported pointer conversions from the four remaining SysV GP registers.
    ctx.rax = unsafe {
        corefoundation::sysconfig::SCDynamicStoreKeyCreate(
            ctx.rdi as _,
            ctx.rsi as _,
            ctx.rdx as _,
            ctx.rcx as _,
            ctx.r8 as _,
            ctx.r9 as _,
        ) as u64
    };
    Ok(())
}

pub(super) fn plain_shim_for(name: &str) -> Option<super::Shim> {
    match name {
        "SCDynamicStoreKeyCreate" => {
            Some(bind!("SCDynamicStoreKeyCreate" => dynamic_store_key_create))
        }
        "CFStringTokenizerGetCurrentTokenRange" => {
            Some(bind!("CFStringTokenizerGetCurrentTokenRange" => current_token_range))
        }
        _ => None,
    }
}

/// `CFRunLoopSourceContext`: ten words, with `perform` last.
const SOURCE_CONTEXT_WORDS: usize = 10;
/// `CFRunLoopSourceContext1`, a Mach port's: nine words, with `getPort` and
/// `perform` in place of `schedule`, `cancel` and `perform`.
const PORT_SOURCE_CONTEXT_WORDS: usize = 9;
/// The `version` that says a source context is a Mach port's.
const PORT_SOURCE_VERSION: u64 = 1;
/// Every context structure starts with `version` and `info`; the rest are callbacks.
const FIRST_CALLBACK: usize = 2;
/// Where `perform` sits in it.
const PERFORM: usize = 9;
/// Where `version` sits, which decides whether this runtime can serve it at all.
const VERSION: usize = 0;

/// `CFRunLoopTimerContext`: five words, and no callback - the timer's is a
/// separate argument in a register, so the ordinary path handles it.
const TIMER_CONTEXT_WORDS: usize = 5;

/// `CFAllocatorContext`: nine words, with `deallocate` the eighth.
const ALLOCATOR_CONTEXT_WORDS: usize = 9;
/// Where `info` sits in it.
const ALLOCATOR_INFO: usize = 1;
/// Where `deallocate` sits in it.
const ALLOCATOR_DEALLOCATE: usize = 7;

/// Read `words` words from `va`.
fn read_words(symbol: &str, va: u64, words: usize, mem: &dyn GuestMemory) -> Result<Vec<u64>> {
    (0..words)
        .map(|i| mem.read_u64(va.wrapping_add(i as u64 * 8), symbol))
        .collect()
}

/// The guest's context structure at `va` with every callback in it callable by
/// the host's CoreFoundation, which copies the structure it is given.
fn host_context(
    symbol: &str,
    va: u64,
    words: usize,
    mem: &dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<Vec<u64>> {
    callback_record(symbol, va, words, FIRST_CALLBACK, mem, callbacks)
}

fn callback_record(
    symbol: &str,
    va: u64,
    words: usize,
    first_callback: usize,
    mem: &dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<Vec<u64>> {
    let mut words = read_words(symbol, va, words, mem)?;
    for callback in words.iter_mut().skip(first_callback) {
        if *callback != 0 {
            *callback = callbacks.substitute(symbol, *callback)?;
        }
    }
    Ok(words)
}

// Dictionary and bag callback records have a version word but no info pointer.
const DICTIONARY_FIRST_CALLBACK: usize = 1;
const KEY_WORDS: usize = size_of::<corefoundation::callbacks::KeyCallBacks>() / size_of::<u64>();
const VALUE_WORDS: usize =
    size_of::<corefoundation::callbacks::ValueCallBacks>() / size_of::<u64>();
const HOST_CONTEXT_WORDS: usize = 5;

fn dictionary_create(
    symbol: &str,
    ctx: &mut RegisterContext,
    mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let mutable = darwin::c_name(symbol) == "CFDictionaryCreateMutable";
    let (keys, values) = if mutable {
        (ctx.rdx, ctx.rcx)
    } else {
        (ctx.r8, ctx.r9)
    };
    let record = |va, words| {
        (va != 0)
            .then(|| callback_record(symbol, va, words, DICTIONARY_FIRST_CALLBACK, mem, callbacks))
            .transpose()
    };
    let key_record = record(keys, KEY_WORDS)?;
    let value_record = record(values, VALUE_WORDS)?;
    let keys = key_record.as_ref().map_or(0, |r| r.as_ptr() as u64);
    let values = value_record.as_ref().map_or(0, |r| r.as_ptr() as u64);
    let host = builtin_or_host(symbol)?;
    // Both constructors copy the callback records before returning.
    ctx.rax = unsafe {
        if mutable {
            let create: unsafe extern "C" fn(u64, i64, u64, u64) -> u64 =
                core::mem::transmute(host);
            create(ctx.rdi, ctx.rsi as i64, keys, values)
        } else {
            let create: unsafe extern "C" fn(u64, u64, u64, i64, u64, u64) -> u64 =
                core::mem::transmute(host);
            create(ctx.rdi, ctx.rsi, ctx.rdx, ctx.rcx as i64, keys, values)
        }
    };
    Ok(())
}

fn bag_create_mutable(
    symbol: &str,
    ctx: &mut RegisterContext,
    mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let record = (ctx.rdx != 0)
        .then(|| {
            callback_record(
                symbol,
                ctx.rdx,
                KEY_WORDS,
                DICTIONARY_FIRST_CALLBACK,
                mem,
                callbacks,
            )
        })
        .transpose()?;
    let pointer = record.as_ref().map_or(0, |r| r.as_ptr() as u64);
    let create: unsafe extern "C" fn(u64, i64, u64) -> u64 =
        unsafe { core::mem::transmute(builtin_or_host(symbol)?) };
    // The bag copies the callback record before this buffer is dropped.
    ctx.rax = unsafe { create(ctx.rdi, ctx.rsi as i64, pointer) };
    Ok(())
}

fn host_set_client(
    symbol: &str,
    ctx: &mut RegisterContext,
    mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let client = if ctx.rsi == 0 {
        0
    } else {
        callbacks.substitute(symbol, ctx.rsi)?
    };
    let context = (ctx.rdx != 0)
        .then(|| host_context(symbol, ctx.rdx, HOST_CONTEXT_WORDS, mem, callbacks))
        .transpose()?;
    let pointer = context.as_ref().map_or(0, |r| r.as_ptr() as u64);
    // CFHost copies the context and retains its info, not the record itself.
    let set: unsafe extern "C" fn(u64, u64, u64) -> u8 =
        unsafe { core::mem::transmute(builtin_or_host(symbol)?) };
    ctx.rax = u64::from(unsafe { set(ctx.rdi, client, pointer) });
    Ok(())
}

/// A structure this runtime built for the host to read, kept alive forever.
///
/// Leaked deliberately. `CFRunLoopSourceCreate` copies what it is given, but a
/// caller cannot know that of every entry point that takes a context, and a
/// structure freed while something still holds it is the one failure here that
/// would not be traceable to this file.
fn leak(words: Vec<u64>) -> u64 {
    Box::leak(words.into_boxed_slice()).as_ptr() as usize as u64
}

/// `CFRunLoopSourceRef CFRunLoopSourceCreate(CFAllocatorRef, CFIndex, CFRunLoopSourceContext *)`
pub fn run_loop_source_create(
    symbol: &str,
    ctx: &mut RegisterContext,
    mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let context_va = ctx.rdx;
    if context_va == 0 {
        return forward(symbol, ctx, &[ctx.rdi, ctx.rsi, 0]);
    }
    if !crate::frameworks::using_builtin() {
        let count = match mem.read_u64(context_va, symbol)? {
            PORT_SOURCE_VERSION => PORT_SOURCE_CONTEXT_WORDS,
            _ => SOURCE_CONTEXT_WORDS,
        };
        let words = host_context(symbol, context_va, count, &*mem, callbacks)?;
        return forward(symbol, ctx, &[ctx.rdi, ctx.rsi, words.as_ptr() as u64]);
    }
    let mut words = read_words(symbol, context_va, SOURCE_CONTEXT_WORDS, &*mem)?;
    // A version-1 source is a mach port. Refused here rather than in
    // CoreFoundation, so the refusal names the call the guest made.
    if words[VERSION] != 0 {
        return Err(crate::abi::AbiError::Refused {
            symbol: symbol.to_string(),
            reason: "a version-1 run loop source is a mach port, which this host has no Mach for",
        });
    }
    words[PERFORM] = callbacks.substitute(symbol, words[PERFORM])?;
    let host_context = leak(words);
    forward(symbol, ctx, &[ctx.rdi, ctx.rsi, host_context])
}

/// `CFRunLoopTimerRef CFRunLoopTimerCreate(CFAllocatorRef, CFAbsoluteTime, CFTimeInterval,
///                                         CFOptionFlags, CFIndex, CFRunLoopTimerCallBack,
///                                         CFRunLoopTimerContext *)`
///
/// The callback is a register argument and the ordinary path would substitute
/// it; the *context* still has to be copied, because its `info` word is the
/// guest's and the retain and release slots in it are guest addresses this
/// runtime must not call.
pub fn run_loop_timer_create(
    symbol: &str,
    ctx: &mut RegisterContext,
    mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    // Two doubles in xmm0/xmm1, four integers in rdi/rsi/rdx/rcx, and the
    // context on the stack is not how SysV lays this out: `CFAllocatorRef`,
    // `CFOptionFlags`, `CFIndex`, the callback and the context are the five
    // integer arguments, so they are rdi, rsi, rdx, rcx, r8.
    let (allocator, flags, order) = (ctx.rdi, ctx.rsi, ctx.rdx);
    let callback = callbacks.substitute(symbol, ctx.rcx)?;
    let context_va = ctx.r8;
    let host_context = match context_va {
        0 => 0,
        va if !crate::frameworks::using_builtin() => leak(host_context(
            symbol,
            va,
            TIMER_CONTEXT_WORDS,
            &*mem,
            callbacks,
        )?),
        va => {
            let mut words = read_words(symbol, va, TIMER_CONTEXT_WORDS, &*mem)?;
            // The retain, release and description slots are guest code this
            // runtime is not going to call, and a null there means "no
            // callback" - which is what the caller gets rather than a crash.
            for word in words.iter_mut().skip(2) {
                *word = 0;
            }
            leak(words)
        }
    };
    let fire_date = f64::from_bits(ctx.xmm[0][0]);
    let interval = f64::from_bits(ctx.xmm[1][0]);
    let host = builtin_or_host(symbol)?;
    // SAFETY: `host` is CoreFoundation's `CFRunLoopTimerCreate`, called with the
    // prototype above; `callback` is a trampoline and `host_context` is this
    // runtime's own memory.
    let result = unsafe {
        let f: unsafe extern "C" fn(u64, f64, f64, u64, u64, u64, u64) -> u64 =
            core::mem::transmute(host as usize as *const c_void);
        f(
            allocator,
            fire_date,
            interval,
            flags,
            order,
            callback,
            host_context,
        )
    };
    ctx.rax = result;
    Ok(())
}

/// `CFAllocatorRef CFAllocatorCreate(CFAllocatorRef, CFAllocatorContext *)`
///
/// Only `info` and `deallocate` are read by this tree's CoreFoundation, which
/// copies them; every other callback slot is guest code it never calls, so
/// it is passed as null rather than as an address the host cannot run.
pub fn allocator_create(
    symbol: &str,
    ctx: &mut RegisterContext,
    mem: &mut dyn GuestMemory,
    callbacks: &dyn Callbacks,
) -> Result<()> {
    let context_va = ctx.rsi;
    if context_va == 0 {
        return forward(symbol, ctx, &[ctx.rdi, 0, 0]);
    }
    if !crate::frameworks::using_builtin() {
        let words = host_context(
            symbol,
            context_va,
            ALLOCATOR_CONTEXT_WORDS,
            &*mem,
            callbacks,
        )?;
        return forward(symbol, ctx, &[ctx.rdi, words.as_ptr() as u64, 0]);
    }
    let words = read_words(symbol, context_va, ALLOCATOR_CONTEXT_WORDS, &*mem)?;
    let mut host_context = [0u64; ALLOCATOR_CONTEXT_WORDS];
    host_context[ALLOCATOR_INFO] = words[ALLOCATOR_INFO];
    host_context[ALLOCATOR_DEALLOCATE] =
        callbacks.substitute(symbol, words[ALLOCATOR_DEALLOCATE])?;
    let host_context_va = host_context.as_ptr() as usize as u64;
    forward(symbol, ctx, &[ctx.rdi, host_context_va, 0])
}

/// Call CoreFoundation's implementation with the three integer arguments given.
fn forward(symbol: &str, ctx: &mut RegisterContext, args: &[u64; 3]) -> Result<()> {
    let host = builtin_or_host(symbol)?;
    // SAFETY: `host` is CoreFoundation's entry point for `symbol`, whose first
    // three parameters are integers; the third is a structure in this runtime's
    // memory.
    let result = unsafe {
        let f: unsafe extern "C" fn(u64, u64, u64) -> u64 =
            core::mem::transmute(host as usize as *const c_void);
        f(args[0], args[1], args[2])
    };
    ctx.rax = result;
    Ok(())
}

/// A shim that may also call into the guest.
pub type CallbackShim = super::CallbackShim;

/// Whether `name` (underscore already stripped) is one of this module's.
pub fn shim_for(name: &str) -> Option<CallbackShim> {
    match name {
        "CFBagCreateMutable" => Some(bind!(callback "CFBagCreateMutable" => bag_create_mutable)),
        "CFDictionaryCreate" => Some(bind!(callback "CFDictionaryCreate" => dictionary_create)),
        "CFDictionaryCreateMutable" => {
            Some(bind!(callback "CFDictionaryCreateMutable" => dictionary_create))
        }
        "CFHostSetClient" => Some(bind!(callback "CFHostSetClient" => host_set_client)),
        "CFAllocatorCreate" => Some(bind!(callback "CFAllocatorCreate" => allocator_create)),
        "CFRunLoopSourceCreate" => {
            Some(bind!(callback "CFRunLoopSourceCreate" => run_loop_source_create))
        }
        "CFRunLoopTimerCreate" => {
            Some(bind!(callback "CFRunLoopTimerCreate" => run_loop_timer_create))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Recording(std::cell::RefCell<Vec<u64>>);

    impl Callbacks for Recording {
        fn substitute(&self, _symbol: &str, va: u64) -> Result<u64> {
            self.0.borrow_mut().push(va);
            Ok(va ^ 0xffff_0000)
        }
    }

    /// Guest memory that is this process's memory.
    struct Identity;

    impl GuestMemory for Identity {
        fn read(&self, va: u64, out: &mut [u8]) -> core::result::Result<(), machish::Error> {
            // SAFETY: the tests only pass the address of a live local array.
            unsafe { core::ptr::copy_nonoverlapping(va as *const u8, out.as_mut_ptr(), out.len()) };
            Ok(())
        }
        fn write(&mut self, va: u64, data: &[u8]) -> core::result::Result<(), machish::Error> {
            Err(machish::Error::OutOfBounds {
                addr: va,
                len: data.len(),
            })
        }
    }

    #[test]
    fn emulated_store_key_uses_the_four_sysv_tail_registers() {
        let symbol = "_SCDynamicStoreKeyCreate";
        assert_eq!(
            crate::abi::classify(0, symbol),
            crate::abi::Classification::Slow
        );
        let Some(crate::shims::Resolved::Plain(call)) = crate::shims::resolve(symbol) else {
            panic!("missing store key shim");
        };
        let mut ctx = RegisterContext::new();
        if !crate::frameworks::using_builtin() {
            assert!(matches!(
                call(&mut ctx, &mut Identity),
                Err(crate::abi::AbiError::Refused { .. })
            ));
            return;
        }
        foundation::bootstrap();
        let format = corefoundation::string::from_bytes(b"%@/%s/%s/%s", false);
        let domain = corefoundation::string::from_bytes(b"State:", false);
        ctx.rsi = format as u64;
        ctx.rdx = domain as u64;
        ctx.rcx = c"Network".as_ptr() as u64;
        ctx.r8 = c"Global".as_ptr() as u64;
        ctx.r9 = c"IPv4".as_ptr() as u64;
        call(&mut ctx, &mut Identity).unwrap();
        // SAFETY: this test owns the format, domain and returned key.
        unsafe {
            let key = ctx.rax as *const c_void;
            assert_eq!(
                corefoundation::string::as_string(key).unwrap().utf8(),
                b"State:/Network/Global/IPv4"
            );
            corefoundation::api::CFRelease(key);
            corefoundation::api::CFRelease(domain);
            corefoundation::api::CFRelease(format);
        }
    }

    #[test]
    fn dictionary_and_host_records_thunk_every_non_null_callback() {
        let callbacks = Recording(std::cell::RefCell::new(Vec::new()));
        let keys = [0u64, 11, 12, 13, 14, 15];
        let values = [0u64, 21, 22, 0, 24];
        let context = [0u64, 30, 31, 32, 33];
        for (record, words) in [
            (keys.as_slice(), KEY_WORDS),
            (values.as_slice(), VALUE_WORDS),
        ] {
            let copy = callback_record(
                "CFDictionaryCreate",
                record.as_ptr() as u64,
                words,
                DICTIONARY_FIRST_CALLBACK,
                &Identity,
                &callbacks,
            )
            .unwrap();
            assert_eq!(copy.len(), record.len());
            assert_eq!(copy[VERSION], 0);
            for (&guest, host) in record.iter().zip(copy) {
                assert_eq!(host, if guest == 0 { 0 } else { guest ^ 0xffff_0000 });
            }
        }
        let copy = host_context(
            "CFHostSetClient",
            context.as_ptr() as u64,
            HOST_CONTEXT_WORDS,
            &Identity,
            &callbacks,
        )
        .unwrap();
        assert_eq!(&copy[..FIRST_CALLBACK], &context[..FIRST_CALLBACK]);
        assert_eq!(
            *callbacks.0.borrow(),
            [11, 12, 13, 14, 15, 21, 22, 24, 31, 32, 33]
        );
    }

    #[test]
    fn nested_callback_imports_use_the_callback_shim_before_host_entry() {
        struct Refuse;
        impl Callbacks for Refuse {
            fn substitute(&self, symbol: &str, va: u64) -> Result<u64> {
                assert_eq!(va, 1);
                Err(crate::abi::AbiError::Refused {
                    symbol: symbol.to_owned(),
                    reason: "no test thunk",
                })
            }
        }
        let record = [0u64, 0, 0, 0, 1, 0];
        for symbol in [
            "_CFBagCreateMutable",
            "_CFDictionaryCreate",
            "_CFDictionaryCreateMutable",
            "_CFHostSetClient",
        ] {
            assert_eq!(
                crate::abi::classify(0, symbol),
                crate::abi::Classification::Slow
            );
            let Some(crate::shims::Resolved::WithCallbacks(call)) = crate::shims::resolve(symbol)
            else {
                panic!("missing callback shim: {symbol}");
            };
            let mut ctx = RegisterContext::new();
            let address = record.as_ptr() as u64;
            match symbol {
                "_CFBagCreateMutable" => ctx.rdx = address,
                "_CFDictionaryCreate" => ctx.r9 = address,
                "_CFDictionaryCreateMutable" => ctx.rcx = address,
                _ => ctx.rdx = address,
            }
            assert!(matches!(
                call(&mut ctx, &mut Identity, &Refuse),
                Err(crate::abi::AbiError::Refused { .. })
            ));
        }
    }

    #[test]
    fn bag_create_mutable_preserves_null_and_host_callback_policies() {
        if !crate::frameworks::using_builtin() {
            eprintln!("skipping: the host's CoreFoundation is in use");
            return;
        }
        foundation::bootstrap();

        struct HostCallbacks(std::cell::RefCell<Vec<u64>>);
        impl Callbacks for HostCallbacks {
            fn substitute(&self, symbol: &str, va: u64) -> Result<u64> {
                assert_eq!(symbol, "_CFBagCreateMutable");
                self.0.borrow_mut().push(va);
                Ok(va)
            }
        }

        let expected = [
            corefoundation::callbacks::retain as *const () as u64,
            corefoundation::callbacks::release as *const () as u64,
            corefoundation::callbacks::equal as *const () as u64,
            corefoundation::callbacks::hash as *const () as u64,
        ];
        for address in [
            0,
            &corefoundation::api::TYPE_BAG_CALLBACKS as *const _ as u64,
        ] {
            let callbacks = HostCallbacks(std::cell::RefCell::new(Vec::new()));
            let mut ctx = RegisterContext::new();
            ctx.rdx = address;
            bag_create_mutable("_CFBagCreateMutable", &mut ctx, &mut Identity, &callbacks).unwrap();
            assert_ne!(ctx.rax, 0);
            if address == 0 {
                assert!(callbacks.0.borrow().is_empty());
            } else {
                assert_eq!(callbacks.0.borrow().as_slice(), expected);
            }

            // SAFETY: the test owns both the bag and the string throughout.
            unsafe {
                use corefoundation::api::*;

                let bag = ctx.rax as *const c_void;
                let value = corefoundation::string::from_bytes(b"bag callback", false);
                CFBagAddValue(bag, value);
                CFBagAddValue(bag, value);
                assert_eq!(CFBagGetCount(bag), 2);
                assert_eq!(CFBagGetValue(bag, value), value);
                let retained = if address == 0 { 1 } else { 2 };
                assert_eq!(CFGetRetainCount(value), retained);
                CFBagRemoveValue(bag, value);
                assert_eq!(CFBagGetCountOfValue(bag, value), 1);
                assert_eq!(CFGetRetainCount(value), retained);
                CFBagRemoveAllValues(bag);
                assert_eq!(CFBagGetCount(bag), 0);
                assert_eq!(CFGetRetainCount(value), 1);
                CFRelease(bag);
                CFRelease(value);
            }
        }
    }

    #[test]
    fn allocator_create_substitutes_only_the_deallocate_callback() {
        if !crate::frameworks::using_builtin() {
            eprintln!("skipping: the host's CoreFoundation is in use");
            return;
        }
        let mut context = [0x1_0000_0000u64; ALLOCATOR_CONTEXT_WORDS];
        context[ALLOCATOR_INFO] = 0x1234;
        context[ALLOCATOR_DEALLOCATE] = 0x1_0000_5678;
        let callbacks = Recording(std::cell::RefCell::new(Vec::new()));
        let mut ctx = RegisterContext::new();
        ctx.rsi = context.as_ptr() as u64;

        allocator_create("_CFAllocatorCreate", &mut ctx, &mut Identity, &callbacks)
            .expect("create");

        assert_eq!(*callbacks.0.borrow(), vec![0x1_0000_5678]);
        assert_ne!(ctx.rax, 0);
        // SAFETY: the allocator this test created.
        unsafe { corefoundation::api::CFRelease(ctx.rax as usize as *const c_void) };
    }
}
