//! CSSM: the Common Security Services Manager the framework is built on.
//!
//! Office's `Netlib` calls this layer directly rather than going through the
//! framework's own API: it runs `CSSM_Init`, loads the Apple CSP by GUID,
//! attaches to it, asks for the API's memory functions, and then hashes through
//! digest contexts. Nothing in that sequence is observable except what it
//! computes, so where the work is real this module does it for real - a digest
//! is a digest, and `darwin`'s CommonCrypto already implements the algorithms -
//! and where it is not, the call is refused *by name*: the CSP's encrypt, sign,
//! wrap and key-generation entries answer
//! [`CSP_FUNCTION_NOT_IMPLEMENTED`] and leave every output null.
//!
//! That refusal is not a placeholder for missing work. A CSP that cannot reach a
//! key can do nothing with a request for one, and a caller told so takes the
//! path it already has for a Mac whose keychain holds no such key. A caller
//! handed a zero instead dereferences it and faults inside its own code, which
//! is the failure this module exists to stop happening.
//!
//! The constants here are data, not variables: `CSSMOID_SHA1` is a `CSSM_OID`
//! the guest reads *in place*, so the symbol's address is the struct - unlike
//! the `kSec*` constants in [`crate::constants`], whose symbol is a cell holding
//! a `CFStringRef`. `Netlib` tells the two apart the same way: it loads
//! `_kSecDigestSHA1` and dereferences it, and uses the address of
//! `_CSSMOID_SHA256` as it stands.
//!
//! FIXME (ACCURACY): the `CSSM_ALGID` values this CSP accepts are the ones
//! Office's own digest table carries, read out of its `Netlib` slice - which is
//! the best evidence available here and is self-consistent, because the only
//! caller that turns an OID into one of these is [`cssmOidToAlg`], in this
//! module. They are not Apple's numbering as a header would spell it, and the
//! status codes besides [`CSP_FUNCTION_NOT_IMPLEMENTED`] are neighbouring
//! offsets in `cssmreturn.h`'s ordering rather than values read from it.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::Mutex;

use darwin::commoncrypto::{self, Digest};

type OSStatus = i32;
/// Every CSSM entry point's answer.
type CssmReturn = OSStatus;
/// `CSSM_HANDLE`, and with it `CSSM_CC_HANDLE` and `CSSM_MODULE_HANDLE`: a
/// pointer-sized integer whose value is the CSP's business, never the caller's.
type Handle = usize;

const OK: CssmReturn = 0;

/// What the CSP answers for an operation it does not implement.
///
/// `0x80010820` is not a guess: Office's `Netlib` compares a status against
/// exactly this value and maps it to its own "unsupported" error, so this is the
/// number its CSP gave it on a Mac.
const CSP_FUNCTION_NOT_IMPLEMENTED: CssmReturn = 0x8001_0820_u32 as i32;
/// A context handle this CSP never issued, or one already deleted.
const CSP_INVALID_CONTEXT: CssmReturn = 0x8001_0807_u32 as i32;
/// An algorithm identifier no entry in [`ALGORITHMS`] names.
const CSP_INVALID_ALGORITHM: CssmReturn = 0x8001_0811_u32 as i32;
/// A digest this runtime could not allocate room for.
const CSP_MEMORY_ERROR: CssmReturn = 0x8001_0805_u32 as i32;
/// A module handle [`CSSM_ModuleAttach`] never issued.
const CSSM_INVALID_MODULE_HANDLE: CssmReturn = 0x8001_0002_u32 as i32;

/// `CSSM_GUID`: four fields Apple inherited from COM, 16 bytes, passed by
/// address. A guest hands one to `CSSM_ModuleLoad` and `CSSM_ModuleAttach`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Guid {
    data1: u32,
    data2: u16,
    data3: u16,
    data4: [u8; 8],
}

/// `CSSM_DATA`, and `CSSM_OID`, which is the same struct under another name: a
/// length in the first word and the bytes at a pointer eight bytes in. `Netlib`
/// builds one on its stack field by field, which is what fixes the layout.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Data {
    pub(crate) length: usize,
    pub(crate) data: *mut u8,
}

impl Data {
    /// A `CSSM_DATA` of `length` bytes at `data`, field for field as `Netlib`
    /// builds one on its stack.
    pub(crate) const fn new(length: usize, data: *mut u8) -> Self {
        Self { length, data }
    }
}

/// `CSSM_VERSION`: major and minor, two words and nothing else.
#[repr(C)]
pub struct Version {
    major: u32,
    minor: u32,
}

/// A `CSSM_OID` and a `CSSM_GUID` are constants: published as statics so the
/// guest's address for one is the object itself, and never written by this
/// module. The raw pointer inside makes `Data` neither `Send` nor `Sync` by
/// default - the right default in general, the wrong one for a type whose only
/// instances are the `static`s below - hence the assertion here.
unsafe impl Sync for Data {}

/// The four allocators `CSSM_GetAPIMemoryFunctions` hands out.
///
/// `Netlib` calls the second one as `free(pointer, allocref)` and takes the
/// pointer it passes as `allocref` from the fifth word of the struct, so the
/// shape is the five-field `CSSM_MEMORY_FUNCS` - four functions and the
/// allocator's identity - and not a longer table that would write over the
/// caller's frame.
#[repr(C)]
pub struct MemoryFuncs {
    malloc_func: unsafe extern "C" fn(usize, *mut c_void) -> *mut c_void,
    free_func: unsafe extern "C" fn(*mut c_void, *mut c_void),
    realloc_func: unsafe extern "C" fn(*mut c_void, usize, *mut c_void) -> *mut c_void,
    calloc_func: unsafe extern "C" fn(usize, usize, *mut c_void) -> *mut c_void,
    alloc_ref: *mut c_void,
}

// SAFETY: the table is a constant. Its function pointers are this module's, and
// `alloc_ref` names a `static` word that is never written.
unsafe impl Sync for MemoryFuncs {}

/// The `allocref` CSSM hands back to every memory function.
///
/// It identifies the allocator, and there is one here - the process's own - so a
/// stable address is the whole of it. Not null, because the guest passes it
/// straight back in and a null would be indistinguishable from a missing table.
static ALLOC_REF: u8 = 0;

/// Memory allocated by the CSP and freed by the guest's own `free`.
///
/// `libc::malloc` and not Rust's allocator: `Netlib` frees a digest buffer with
/// the guest's `free`, which is this process's `free`, and a block from a Rust
/// allocation carries a header that `free` would read as heap corruption.
unsafe extern "C" fn api_malloc(size: usize, _alloc_ref: *mut c_void) -> *mut c_void {
    // SAFETY: `malloc` of any size, including zero, is defined.
    unsafe { libc::malloc(size) }
}

unsafe extern "C" fn api_free(memblock: *mut c_void, _alloc_ref: *mut c_void) {
    // SAFETY: the caller's obligation is that `memblock` came from
    // `api_malloc` - which is `malloc`, as far as the guest's own `free` is
    // concerned - and `free` of null is defined.
    unsafe { libc::free(memblock) }
}

unsafe extern "C" fn api_realloc(
    pointer: *mut c_void,
    size: usize,
    _alloc_ref: *mut c_void,
) -> *mut c_void {
    // SAFETY: as `api_free`.
    unsafe { libc::realloc(pointer, size) }
}

unsafe extern "C" fn api_calloc(count: usize, size: usize, _alloc_ref: *mut c_void) -> *mut c_void {
    // SAFETY: as `api_malloc`; `calloc` of a zero count is defined.
    unsafe { libc::calloc(count, size) }
}

static MEMORY_FUNCS: MemoryFuncs = MemoryFuncs {
    malloc_func: api_malloc,
    free_func: api_free,
    realloc_func: api_realloc,
    calloc_func: api_calloc,
    alloc_ref: &ALLOC_REF as *const u8 as *mut c_void,
};

/// The four allocator callbacks in the memory-function table, as
/// `(host name, address)`.
///
/// The runtime describes these host functions so an emulated guest can call the
/// pointers [`CSSM_GetAPIMemoryFunctions`] wrote into its table.
pub fn memory_func_symbols() -> [(&'static str, u64); 4] {
    [
        ("rosemary_cssm_malloc", api_malloc as *const () as u64),
        ("rosemary_cssm_free", api_free as *const () as u64),
        ("rosemary_cssm_realloc", api_realloc as *const () as u64),
        ("rosemary_cssm_calloc", api_calloc as *const () as u64),
    ]
}

/// The algorithm identifiers this CSP answers, each with its OID and its digest.
///
/// `CSSM_ALGID_SHA1` and `CSSM_ALGID_SHA256` are the two names a caller is most
/// likely to pass from its own headers, so a table rather than a `match`: the
/// OID has to travel with the number for [`cssmOidToAlg`] and [`cssmAlgToOid`]
/// to stay the reverse of each other.
struct Algorithm {
    id: u32,
    oid: &'static Data,
    digest: Digest,
}

/// Every algorithm, in the order `cssmAlgToOid` searches.
static ALGORITHMS: &[Algorithm] = &[
    Algorithm {
        id: 0x8000_0008,
        oid: &SHA1_OID,
        digest: Digest::Sha1,
    },
    Algorithm {
        id: 0x8000_0012,
        oid: &SHA224_OID,
        digest: Digest::Sha224,
    },
    Algorithm {
        id: 0x8000_0013,
        oid: &SHA256_OID,
        digest: Digest::Sha256,
    },
    Algorithm {
        id: 0x8000_0014,
        oid: &SHA384_OID,
        digest: Digest::Sha384,
    },
    Algorithm {
        id: 0x8000_0010,
        oid: &SHA512_OID,
        digest: Digest::Sha512,
    },
];

/// A `CSSM_OID` over `bytes`, whose address is the symbol the guest binds.
const fn oid(bytes: &'static [u8]) -> Data {
    Data {
        length: bytes.len(),
        data: bytes.as_ptr().cast_mut(),
    }
}

/// The DER encoding of an object identifier, tag and length included: that is
/// what a CSSM OID holds, and what a caller compares with `memcmp`.
macro_rules! oids {
    ($($name:ident = $symbol:literal: $bytes:expr;)*) => {
        $(
            #[doc = concat!("`", $symbol, "`.")]
            pub static $name: Data = oid(&$bytes);
        )*

        /// Every OID this module publishes, as `(Mach-O symbol, object)`.
        pub const OIDS: &[(&str, &Data)] = &[$(($symbol, &$name),)*];
    };
}

oids! {
    SHA1_OID = "_CSSMOID_SHA1": [0x06, 0x05, 0x2b, 0x0e, 0x03, 0x02, 0x1a];
    SHA224_OID = "_CSSMOID_SHA224": [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x04];
    SHA256_OID = "_CSSMOID_SHA256": [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x01];
    SHA384_OID = "_CSSMOID_SHA384": [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x02];
    SHA512_OID = "_CSSMOID_SHA512": [0x06, 0x09, 0x60, 0x86, 0x48, 0x01, 0x65, 0x03, 0x04, 0x02, 0x03];
    COMMON_NAME_OID = "_CSSMOID_CommonName": [0x06, 0x03, 0x55, 0x04, 0x03];
    COUNTRY_NAME_OID = "_CSSMOID_CountryName": [0x06, 0x03, 0x55, 0x04, 0x06];
    LOCALITY_NAME_OID = "_CSSMOID_LocalityName": [0x06, 0x03, 0x55, 0x04, 0x07];
    STATE_PROVINCE_NAME_OID = "_CSSMOID_StateProvinceName": [0x06, 0x03, 0x55, 0x04, 0x08];
    ORGANIZATION_NAME_OID = "_CSSMOID_OrganizationName": [0x06, 0x03, 0x55, 0x04, 0x0a];
    ORGANIZATIONAL_UNIT_NAME_OID = "_CSSMOID_OrganizationalUnitName": [0x06, 0x03, 0x55, 0x04, 0x0b];
    EMAIL_ADDRESS_OID = "_CSSMOID_EmailAddress": [
        0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x09, 0x01
    ];
}

/// The modules a guest attaches to by GUID.
///
/// The GUIDs are Apple's, because a caller that has one in its headers matches
/// on the value; this runtime does not otherwise care which was named, since
/// [`CSSM_ModuleAttach`] answers every one of them with the same CSP.
macro_rules! modules {
    ($($name:ident = $symbol:literal: $guid:expr;)*) => {
        $(
            #[doc = concat!("`", $symbol, "`.")]
            pub static $name: Guid = $guid;
        )*

        /// Every GUID this module publishes, as `(Mach-O symbol, object)`.
        pub const GUIDS: &[(&str, &Guid)] = &[$(($symbol, &$name),)*];
    };
}

modules! {
    APPLE_CSP = "_gGuidAppleCSP": Guid {
        data1: 0x0fca_f90b,
        data2: 0x1a9f,
        data3: 0x11d4,
        data4: [0x9b, 0x69, 0x00, 0x50, 0xe4, 0x81, 0x2a, 0x1e],
    };
    APPLE_CSPDL = "_gGuidAppleCSPDL": Guid {
        data1: 0x0fca_f90b,
        data2: 0x1a9f,
        data3: 0x11d4,
        data4: [0x9b, 0x69, 0x00, 0x50, 0xe4, 0x81, 0x2a, 0x1f],
    };
    APPLE_FILE_DL = "_gGuidAppleFileDL": Guid {
        data1: 0x0fca_f90b,
        data2: 0x1a9f,
        data3: 0x11d4,
        data4: [0x9b, 0x69, 0x00, 0x50, 0xe4, 0x81, 0x2a, 0x20],
    };
    APPLE_X509_CL = "_gGuidAppleX509CL": Guid {
        data1: 0x0fca_f90b,
        data2: 0x1a9f,
        data3: 0x11d4,
        data4: [0x9b, 0x69, 0x00, 0x50, 0xe4, 0x81, 0x2a, 0x21],
    };
}

/// The CSP's state: attached modules, live contexts, and the counter both
/// kinds of handle come from.
///
/// One lock for all of it. A digest context belongs to one thread, but a handle
/// is only meaningful against the table that issued it, and two tables that
/// could disagree about a number is a bug waiting for a caller to find it.
#[derive(Default)]
struct State {
    modules: Vec<Handle>,
    contexts: Vec<(Handle, Context)>,
    next: Handle,
}

/// A crypto context: what a digest needs, and nothing for the rest.
struct Context {
    /// `None` for a context whose algorithm this CSP does not implement, which
    /// [`CSSM_CSP_CreateDigestContext`] refuses before it makes one.
    digest: Option<Digest>,
    /// The bytes hashed so far.
    ///
    /// Kept rather than fed to a streaming state so that one implementation of
    /// each hash serves the streaming callers and the one-shot ones. The cost is
    /// the whole input in memory, which is what a caller that hashes a file in
    /// one call already pays.
    input: Vec<u8>,
    /// Set by `CSSM_DigestDataFinal`, which consumes the bytes it hashed.
    finished: bool,
}

static STATE: Mutex<State> = Mutex::new(State {
    modules: Vec::new(),
    contexts: Vec::new(),
    next: 0x100,
});

fn with_state<T>(f: impl FnOnce(&mut State) -> T) -> T {
    let mut state = STATE.lock().unwrap_or_else(|e| e.into_inner());
    f(&mut state)
}

/// `CSSM_RETURN CSSM_Init(const CSSM_VERSION *, CSSM_PRIVILEGE_SCOPE, const
/// CSSM_GUID *, CSSM_KEY_HIERARCHY, CSSM_PVC_MODE *, const void *)`.
///
/// Answers success unconditionally: the version is the caller's, the privilege
/// scope is this process's, and there is no policy module to arm. What a caller
/// learns from the answer is whether CSSM is usable, and it is.
///
/// # Safety
///
/// Every pointer is the caller's; none is dereferenced.
pub unsafe extern "C" fn CSSM_Init(
    version: *const Version,
    _scope: u32,
    caller_guid: *const Guid,
    _key_hierarchy: u32,
    pvc_policy: *mut u32,
    _reserved: *const c_void,
) -> CssmReturn {
    // A caller asking about a version it then does not use is the common case;
    // `version` is read only so that a null is not quietly accepted as one.
    if !version.is_null() {
        // SAFETY: the caller's obligation, and read only.
        let _ = unsafe { (*version).major };
    }
    if !caller_guid.is_null() {
        // SAFETY: as above.
        let _ = unsafe { (*caller_guid).data1 };
    }
    if !pvc_policy.is_null() {
        // SAFETY: the out-parameter is writable, which is the caller's
        // obligation; `CSSM_PVC_NONE` is the only policy here.
        unsafe { pvc_policy.write(0) };
    }
    OK
}

/// `CSSM_RETURN CSSM_Terminate(void)`.
pub extern "C" fn CSSM_Terminate() -> CssmReturn {
    with_state(|state| {
        state.contexts.clear();
        state.modules.clear();
    });
    OK
}

/// `CSSM_RETURN CSSM_ModuleLoad(const CSSM_GUID *, CSSM_KEY_HIERARCHY,
/// CSSM_API_ModuleEventHandler, void *)`.
///
/// # Safety
///
/// `guid` is null or a `CSSM_GUID`; the notification callback and its context
/// are the caller's and are never invoked.
pub unsafe extern "C" fn CSSM_ModuleLoad(
    guid: *const Guid,
    _key_hierarchy: u32,
    _notify: *const c_void,
    _notify_ctx: *mut c_void,
) -> CssmReturn {
    if guid.is_null() {
        // A GUID is required, and a call without one is a caller error rather
        // than a module this runtime lacks: every GUID it could have named is
        // served by the same CSP.
        return CSSM_INVALID_MODULE_HANDLE;
    }
    OK
}

/// `CSSM_RETURN CSSM_ModuleUnload(const CSSM_GUID *,
/// CSSM_API_ModuleEventHandler, void *)`.
///
/// # Safety
///
/// `guid` is null or a `CSSM_GUID`; the callback and its context are the
/// caller's and are never invoked.
pub unsafe extern "C" fn CSSM_ModuleUnload(
    _guid: *const Guid,
    _notify: *const c_void,
    _notify_ctx: *mut c_void,
) -> CssmReturn {
    OK
}

/// `CSSM_RETURN CSSM_ModuleAttach(const CSSM_GUID *, const CSSM_VERSION *,
/// const CSSM_MEMORY_FUNCS *, uint32, CSSM_SERVICE_TYPE, CSSM_ATTACH_FLAGS,
/// CSSM_KEY_HIERARCHY, CSSM_FUNC_NAME_ADDR *, uint32, const void *,
/// CSSM_MODULE_HANDLE *)`.
///
/// Answers a handle to this module's CSP, which is the only service behind any
/// of the GUIDs a guest can name. A handle rather than a refusal because every
/// call the handle is good for - the memory functions, a digest context - is
/// answerable.
///
/// # Safety
///
/// `module_handle` is null or writable; the rest are null or of the type the
/// signature says.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CSSM_ModuleAttach(
    _guid: *const Guid,
    _version: *const Version,
    _memory_funcs: *const MemoryFuncs,
    _subservice_id: u32,
    _subservice_type: u32,
    _attach_flags: u32,
    _key_hierarchy: u32,
    _function_table: *mut c_void,
    _function_table_count: u32,
    _reserved: *const c_void,
    module_handle: *mut Handle,
) -> CssmReturn {
    if module_handle.is_null() {
        return CSSM_INVALID_MODULE_HANDLE;
    }
    let handle = with_state(|state| {
        state.next += 1;
        state.modules.push(state.next);
        state.next
    });
    // SAFETY: the caller's out-parameter, which the null check above covers.
    unsafe { module_handle.write(handle) };
    OK
}

/// `CSSM_RETURN CSSM_ModuleDetach(CSSM_MODULE_HANDLE)`.
pub extern "C" fn CSSM_ModuleDetach(module: Handle) -> CssmReturn {
    with_state(
        |state| match state.modules.iter().position(|h| *h == module) {
            Some(index) => {
                state.modules.swap_remove(index);
                OK
            }
            None => CSSM_INVALID_MODULE_HANDLE,
        },
    )
}

/// `CSSM_RETURN CSSM_GetAPIMemoryFunctions(CSSM_MODULE_HANDLE,
/// CSSM_MEMORY_FUNCS *)`.
///
/// Writes the five words of [`MemoryFuncs`] and no more.
///
/// # Safety
///
/// `memory_funcs` is null or writable for a whole [`MemoryFuncs`], which is what
/// a caller's own copy of the struct is.
pub unsafe extern "C" fn CSSM_GetAPIMemoryFunctions(
    module: Handle,
    memory_funcs: *mut MemoryFuncs,
) -> CssmReturn {
    if memory_funcs.is_null() {
        return CSSM_INVALID_MODULE_HANDLE;
    }
    let known = with_state(|state| state.modules.contains(&module));
    if !known {
        return CSSM_INVALID_MODULE_HANDLE;
    }
    // SAFETY: the caller's out-parameter, sized as the struct the signature
    // names; `MEMORY_FUNCS` is a plain old data table.
    unsafe { std::ptr::copy_nonoverlapping(&MEMORY_FUNCS, memory_funcs, 1) };
    OK
}

/// The algorithm a `CSSM_ALGID` names.
fn algorithm(id: u32) -> Option<&'static Algorithm> {
    ALGORITHMS.iter().find(|algorithm| algorithm.id == id)
}

/// `CSSM_RETURN CSSM_CSP_CreateDigestContext(CSSM_CSP_HANDLE, CSSM_ALGID,
/// CSSM_CC_HANDLE *)`.
///
/// # Safety
///
/// `context_handle` is null or writable.
pub unsafe extern "C" fn CSSM_CSP_CreateDigestContext(
    csp: Handle,
    algorithm_id: u32,
    context_handle: *mut Handle,
) -> CssmReturn {
    if context_handle.is_null() {
        return CSP_INVALID_CONTEXT;
    }
    let Some(digest) = algorithm(algorithm_id).map(|a| a.digest) else {
        // SAFETY: the caller's out-parameter, and a refusal leaves no handle in
        // it - a caller that ignored the status must not delete a live context.
        unsafe { context_handle.write(0) };
        return CSP_INVALID_ALGORITHM;
    };
    // Whether the module is attached and the handle it leads to are one
    // decision: validating in one pass and inserting in another lets a detach
    // land between them and leaves a context no module owns.
    let created = with_state(|state| {
        if !state.modules.contains(&csp) {
            return Err(CSP_INVALID_CONTEXT);
        }
        state.next += 1;
        state.contexts.push((
            state.next,
            Context {
                digest: Some(digest),
                input: Vec::new(),
                finished: false,
            },
        ));
        Ok(state.next)
    });
    match created {
        Ok(handle) => {
            // SAFETY: the caller's out-parameter, which the null check above
            // covers.
            unsafe { context_handle.write(handle) };
            OK
        }
        Err(status) => {
            // SAFETY: as in the refusal above - no handle means a caller that
            // ignored the status cannot delete a live context.
            unsafe { context_handle.write(0) };
            status
        }
    }
}

/// The context `handle` names, or the status that says why there is none.
fn context_mut(state: &mut State, handle: Handle) -> Result<&mut Context, CssmReturn> {
    match state.contexts.iter_mut().find(|(h, _)| *h == handle) {
        Some((_, context)) => Ok(context),
        None => Err(CSP_INVALID_CONTEXT),
    }
}

/// `CSSM_RETURN CSSM_DigestDataInit(CSSM_CC_HANDLE)`.
pub extern "C" fn CSSM_DigestDataInit(context_handle: Handle) -> CssmReturn {
    with_state(|state| match context_mut(state, context_handle) {
        Ok(context) => {
            context.input.clear();
            context.finished = false;
            OK
        }
        Err(status) => status,
    })
}

/// `CSSM_RETURN CSSM_DigestDataUpdate(CSSM_CC_HANDLE, const CSSM_DATA *,
/// uint32)`.
///
/// # Safety
///
/// `data` is null or `count` consecutive `CSSM_DATA`s, each null or pointing at
/// its `Length` bytes.
pub unsafe extern "C" fn CSSM_DigestDataUpdate(
    context_handle: Handle,
    data: *const Data,
    count: u32,
) -> CssmReturn {
    if data.is_null() && count > 0 {
        return CSP_INVALID_CONTEXT;
    }
    // Read the pieces before taking the lock: the caller's memory is not this
    // module's to hold, and a copy is what the digest needs anyway.
    let mut pieces = Vec::with_capacity(count as usize);
    for index in 0..count as usize {
        // SAFETY: the caller's obligation for `data`, stated in the signature.
        let block = unsafe { &*data.add(index) };
        if block.data.is_null() {
            if block.length != 0 {
                return CSP_INVALID_CONTEXT;
            }
            continue;
        }
        // SAFETY: as above - `Length` bytes at `Data`.
        pieces.push(unsafe { std::slice::from_raw_parts(block.data, block.length) });
    }
    with_state(|state| match context_mut(state, context_handle) {
        Ok(context) => {
            for piece in pieces {
                context.input.extend_from_slice(piece);
            }
            OK
        }
        Err(status) => status,
    })
}

/// A digest of `input`, in memory the guest's own `free` can release.
fn digest_data(digest: Digest, input: &[u8]) -> Option<Data> {
    let digest = commoncrypto::digest(digest, input);
    // SAFETY: a positive allocation for a digest this runtime computed.
    let buffer = unsafe { libc::malloc(digest.len()) }.cast::<u8>();
    if buffer.is_null() {
        return None;
    }
    // SAFETY: `buffer` holds `digest.len()` writable bytes, and the source is
    // that many bytes long.
    unsafe { std::ptr::copy_nonoverlapping(digest.as_ptr(), buffer, digest.len()) };
    Some(Data {
        length: digest.len(),
        data: buffer,
    })
}

/// `CSSM_RETURN CSSM_DigestDataFinal(CSSM_CC_HANDLE, CSSM_DATA *)`.
///
/// Allocates the digest with the process's allocator, which is what `Netlib`
/// frees it with, and sets both words of the caller's `CSSM_DATA`.
///
/// # Safety
///
/// `digest` is null or writable for a `CSSM_DATA`.
pub unsafe extern "C" fn CSSM_DigestDataFinal(
    context_handle: Handle,
    digest: *mut Data,
) -> CssmReturn {
    if digest.is_null() {
        return CSP_INVALID_CONTEXT;
    }
    let computed = with_state(|state| match context_mut(state, context_handle) {
        Ok(context) => {
            if context.finished {
                return Err(CSP_INVALID_CONTEXT);
            }
            match context.digest {
                Some(kind) => {
                    context.finished = true;
                    Ok(digest_data(kind, &context.input))
                }
                None => Err(CSP_INVALID_ALGORITHM),
            }
        }
        Err(status) => Err(status),
    });
    match computed {
        Ok(Some(data)) => {
            // SAFETY: the caller's out-parameter, which the null check covers.
            unsafe { digest.write(data) };
            OK
        }
        // A caller that could not be given its digest must not read one out of
        // whatever was in its struct.
        Ok(None) => {
            // SAFETY: as above.
            unsafe {
                digest.write(Data {
                    length: 0,
                    data: std::ptr::null_mut(),
                })
            };
            CSP_MEMORY_ERROR
        }
        Err(status) => {
            // SAFETY: as above.
            unsafe {
                digest.write(Data {
                    length: 0,
                    data: std::ptr::null_mut(),
                })
            };
            status
        }
    }
}

/// `CSSM_RETURN CSSM_DigestData(CSSM_CC_HANDLE, const CSSM_DATA *, uint32,
/// CSSM_DATA *)`.
///
/// The one-shot form: init, update, final, in that order.
///
/// # Safety
///
/// As [`CSSM_DigestDataUpdate`] and [`CSSM_DigestDataFinal`].
pub unsafe extern "C" fn CSSM_DigestData(
    context_handle: Handle,
    data: *const Data,
    count: u32,
    digest: *mut Data,
) -> CssmReturn {
    let status = CSSM_DigestDataInit(context_handle);
    if status != OK {
        return status;
    }
    // SAFETY: the caller's obligation, passed on unchanged.
    let status = unsafe { CSSM_DigestDataUpdate(context_handle, data, count) };
    if status != OK {
        return status;
    }
    // SAFETY: as above.
    unsafe { CSSM_DigestDataFinal(context_handle, digest) }
}

/// `CSSM_RETURN CSSM_DeleteContext(CSSM_CC_HANDLE)`.
pub extern "C" fn CSSM_DeleteContext(context_handle: Handle) -> CssmReturn {
    with_state(|state| {
        match state
            .contexts
            .iter()
            .position(|(h, _)| *h == context_handle)
        {
            Some(index) => {
                state.contexts.swap_remove(index);
                OK
            }
            None => CSP_INVALID_CONTEXT,
        }
    })
}

/// `CSSM_RETURN CSSM_CSP_CreateSymmetricContext(CSSM_CSP_HANDLE CSPHandle,
/// CSSM_ALGORITHMS AlgorithmID, CSSM_ENCRYPT_MODE Mode,
/// const CSSM_ACCESS_CREDENTIALS *AccessCred, const CSSM_KEY *Key,
/// const CSSM_DATA *InitVector, CSSM_PADDING Padding, void *Reserved,
/// CSSM_CC_HANDLE *NewContextHandle)`.
///
/// # Safety
///
/// `context_handle` is null or writable; the rest are null or as the signature
/// says, and none is dereferenced.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CSSM_CSP_CreateSymmetricContext(
    _csp: Handle,
    _algorithm_id: u32,
    _mode: u32,
    _access_cred: *const c_void,
    _key: *const c_void,
    _init_vector: *const Data,
    _padding: u32,
    _reserved: *mut c_void,
    context_handle: *mut Handle,
) -> CssmReturn {
    // SAFETY: the caller's out-parameter is null or writable, as this module's
    // other refusals state.
    unsafe { refuse_context(context_handle) }
}

/// `CSSM_RETURN CSSM_CSP_CreateAsymmetricContext(CSSM_CSP_HANDLE CSPHandle,
/// CSSM_ALGORITHMS AlgorithmID, const CSSM_ACCESS_CREDENTIALS *AccessCred,
/// const CSSM_KEY *Key, CSSM_PADDING Padding, CSSM_CC_HANDLE *NewContextHandle)`.
///
/// # Safety
///
/// `context_handle` is null or writable; the rest are null or as the signature
/// says, and none is dereferenced.
pub unsafe extern "C" fn CSSM_CSP_CreateAsymmetricContext(
    _csp: Handle,
    _algorithm_id: u32,
    _access_cred: *const c_void,
    _key: *const c_void,
    _padding: u32,
    context_handle: *mut Handle,
) -> CssmReturn {
    // SAFETY: the caller's out-parameter is null or writable, as this module's
    // other refusals state.
    unsafe { refuse_context(context_handle) }
}

/// `CSSM_RETURN CSSM_CSP_CreateSignatureContext(CSSM_CSP_HANDLE CSPHandle,
/// CSSM_ALGORITHMS AlgorithmID, const CSSM_ACCESS_CREDENTIALS *AccessCred,
/// const CSSM_KEY *Key, CSSM_CC_HANDLE *NewContextHandle)`.
///
/// # Safety
///
/// `context_handle` is null or writable; the rest are null or as the signature
/// says, and none is dereferenced.
pub unsafe extern "C" fn CSSM_CSP_CreateSignatureContext(
    _csp: Handle,
    _algorithm_id: u32,
    _access_cred: *const c_void,
    _key: *const c_void,
    context_handle: *mut Handle,
) -> CssmReturn {
    // SAFETY: the caller's out-parameter is null or writable, as this module's
    // other refusals state.
    unsafe { refuse_context(context_handle) }
}

/// `CSSM_RETURN CSSM_CSP_CreateKeyGenContext(CSSM_CSP_HANDLE CSPHandle,
/// CSSM_ALGORITHMS AlgorithmID, uint32 KeySizeInBits,
/// const CSSM_CRYPTO_DATA *Seed, const CSSM_DATA *Salt,
/// const CSSM_DATE *StartDate, const CSSM_DATE *EndDate,
/// const CSSM_DATA *Params, CSSM_CC_HANDLE *NewContextHandle)`.
///
/// # Safety
///
/// `context_handle` is null or writable; the rest are null or as the signature
/// says, and none is dereferenced.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CSSM_CSP_CreateKeyGenContext(
    _csp: Handle,
    _algorithm_id: u32,
    _key_size_in_bits: u32,
    _seed: *const c_void,
    _salt: *const Data,
    _start_date: *const c_void,
    _end_date: *const c_void,
    _params: *const Data,
    context_handle: *mut Handle,
) -> CssmReturn {
    // SAFETY: the caller's out-parameter is null or writable, as this module's
    // other refusals state.
    unsafe { refuse_context(context_handle) }
}

/// A context this CSP will not create: no handle, and the status that names why.
///
/// # Safety
///
/// `context_handle` is null or writable.
unsafe fn refuse_context(context_handle: *mut Handle) -> CssmReturn {
    if !context_handle.is_null() {
        // SAFETY: the caller's out-parameter, which the null check covers.
        unsafe { context_handle.write(0) };
    }
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `CSSM_RETURN CSSM_EncryptData(CSSM_CC_HANDLE CCHandle,
/// const CSSM_DATA *ClearBufs, uint32 ClearBufCount, CSSM_DATA_PTR CipherBufs,
/// uint32 CipherBufCount, CSSM_SIZE *bytesEncrypted, CSSM_DATA_PTR RemData)`.
///
/// # Safety
///
/// The out-parameters are null or writable; nothing is dereferenced.
pub unsafe extern "C" fn CSSM_EncryptData(
    _context_handle: Handle,
    _clear_bufs: *const Data,
    _clear_buf_count: u32,
    _cipher_bufs: *mut Data,
    _cipher_buf_count: u32,
    _bytes_encrypted: *mut usize,
    _remaining_data: *mut Data,
) -> CssmReturn {
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `CSSM_RETURN CSSM_DecryptData(CSSM_CC_HANDLE CCHandle,
/// const CSSM_DATA *CipherBufs, uint32 CipherBufCount, CSSM_DATA_PTR ClearBufs,
/// uint32 ClearBufCount, CSSM_SIZE *bytesDecrypted, CSSM_DATA_PTR RemData)`,
/// the mirror of [`CSSM_EncryptData`].
///
/// # Safety
///
/// The out-parameters are null or writable; nothing is dereferenced.
pub unsafe extern "C" fn CSSM_DecryptData(
    _context_handle: Handle,
    _cipher_bufs: *const Data,
    _cipher_buf_count: u32,
    _clear_bufs: *mut Data,
    _clear_buf_count: u32,
    _bytes_decrypted: *mut usize,
    _remaining_data: *mut Data,
) -> CssmReturn {
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `CSSM_RETURN CSSM_SignData(CSSM_CC_HANDLE, const CSSM_DATA *, uint32,
/// CSSM_ALGID, CSSM_DATA *)`.
///
/// # Safety
///
/// The out-parameter is null or writable; nothing is dereferenced.
pub unsafe extern "C" fn CSSM_SignData(
    _context_handle: Handle,
    _data: *const Data,
    _data_count: u32,
    _digest_algorithm: u32,
    _signature: *mut Data,
) -> CssmReturn {
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `CSSM_RETURN CSSM_VerifyData(CSSM_CC_HANDLE, const CSSM_DATA *, uint32,
/// CSSM_ALGID, const CSSM_DATA *)`.
///
/// # Safety
///
/// Nothing is dereferenced.
pub unsafe extern "C" fn CSSM_VerifyData(
    _context_handle: Handle,
    _data: *const Data,
    _data_count: u32,
    _digest_algorithm: u32,
    _signature: *const Data,
) -> CssmReturn {
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `CSSM_RETURN CSSM_GenerateKey(CSSM_CC_HANDLE CCHandle, uint32 KeyUsage,
/// uint32 KeyAttr, const CSSM_DATA *KeyLabel,
/// const CSSM_RESOURCE_CONTROL_CONTEXT *CredAndAclEntry, CSSM_KEY_PTR Key)`.
///
/// # Safety
///
/// `key` is null or writable for a whole `CSSM_KEY`.
pub unsafe extern "C" fn CSSM_GenerateKey(
    _context_handle: Handle,
    _key_usage: u32,
    _key_attr: u32,
    _key_label: *const Data,
    _credentials: *const c_void,
    key: *mut c_void,
) -> CssmReturn {
    if !key.is_null() {
        // SAFETY: `CSSM_KEY` is 96 bytes - header, data, attributes and the
        // reference this CSP never fills - so zeroing it is zeroing the whole
        // of what the caller passed.
        unsafe { std::ptr::write_bytes(key.cast::<u8>(), 0, KEY_BYTES) };
    }
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `sizeof(CSSM_KEY)` on a 64-bit Darwin build, which is the largest thing a
/// caller passes to [`CSSM_GenerateKey`] for this module to write.
const KEY_BYTES: usize = 96;

/// `CSSM_RETURN CSSM_FreeKey(CSSM_CSP_HANDLE, const CSSM_ACCESS_CREDENTIALS *,
/// CSSM_KEY_PTR, CSSM_BOOL)`.
///
/// Answers success: this CSP allocates no key material, so there is none to
/// release, and a caller that frees a key it never got a Mac to make is asking
/// about nothing.
///
/// # Safety
///
/// Nothing is dereferenced.
pub unsafe extern "C" fn CSSM_FreeKey(
    _csp: Handle,
    _credentials: *const c_void,
    _key: *mut c_void,
    _delete: i32,
) -> CssmReturn {
    OK
}

/// `CSSM_RETURN CSSM_WrapKey(CSSM_CC_HANDLE, const CSSM_ACCESS_CREDENTIALS *,
/// const CSSM_KEY *, const CSSM_DATA *, CSSM_DATA *)`.
///
/// # Safety
///
/// The out-parameter is null or writable; nothing is dereferenced.
pub unsafe extern "C" fn CSSM_WrapKey(
    _context_handle: Handle,
    _credentials: *const c_void,
    _key: *const c_void,
    _descriptive_data: *const Data,
    _wrapped_key: *mut Data,
) -> CssmReturn {
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `CSSM_RETURN CSSM_UnwrapKey(CSSM_CC_HANDLE CCHandle,
/// const CSSM_KEY *PublicKey, const CSSM_WRAP_KEY *WrappedKey, uint32 KeyUsage,
/// uint32 KeyAttr, const CSSM_DATA *KeyLabel,
/// const CSSM_RESOURCE_CONTROL_CONTEXT *CredAndAclEntry,
/// CSSM_KEY_PTR UnwrappedKey, CSSM_DATA_PTR DescriptiveData)`.
///
/// # Safety
///
/// The out-parameters are null or writable; nothing is dereferenced.
#[allow(clippy::too_many_arguments)]
pub unsafe extern "C" fn CSSM_UnwrapKey(
    _context_handle: Handle,
    _public_key: *const c_void,
    _wrapped_key: *const c_void,
    _key_usage: u32,
    _key_attr: u32,
    _key_label: *const Data,
    _credentials: *const c_void,
    _unwrapped_key: *mut c_void,
    _descriptive_data: *mut Data,
) -> CssmReturn {
    CSP_FUNCTION_NOT_IMPLEMENTED
}

/// `const CSSM_OID *cssmAlgToOid(CSSM_ALGORITHMS algId)`.
///
/// Answers the static OID itself, in place: the caller reads it and never owns
/// it, which is what Apple's own helper does and why the answer has no
/// allocator. A null says no OID names the algorithm.
pub extern "C" fn cssmAlgToOid(algorithm_id: u32) -> *const Data {
    match algorithm(algorithm_id) {
        Some(algorithm) => algorithm.oid as *const Data,
        None => std::ptr::null(),
    }
}

/// `bool cssmOidToAlg(const CSSM_OID *oid, CSSM_ALGORITHMS *alg)`.
///
/// Compares the DER encoding, tag and length included, which is what the OID's
/// bytes are and what `memcmp` on two of them compares. A miss clears the
/// caller's word, so a caller that ignores the answer cannot read a stale id.
///
/// # Safety
///
/// `oid` is null or a `CSSM_OID` whose `Length` bytes are readable;
/// `algorithm_id` is null or writable.
pub unsafe extern "C" fn cssmOidToAlg(oid: *const Data, algorithm_id: *mut u32) -> bool {
    let found = if oid.is_null() {
        None
    } else {
        // SAFETY: the caller's obligation, stated above.
        let oid = unsafe { &*oid };
        if oid.data.is_null() {
            None
        } else {
            // SAFETY: `Length` bytes at `Data`, per the caller's obligation.
            let bytes = unsafe { std::slice::from_raw_parts(oid.data, oid.length) };
            ALGORITHMS.iter().find(|algorithm| {
                // SAFETY: a static OID of this runtime, with the length and the
                // bytes that go together.
                let candidate =
                    unsafe { std::slice::from_raw_parts(algorithm.oid.data, algorithm.oid.length) };
                candidate == bytes
            })
        }
    };
    if let Some(algorithm) = found {
        if !algorithm_id.is_null() {
            // SAFETY: the caller's out-parameter.
            unsafe { algorithm_id.write(algorithm.id) };
        }
        true
    } else {
        if !algorithm_id.is_null() {
            // SAFETY: as above.
            unsafe { algorithm_id.write(0) };
        }
        false
    }
}

/// The data symbols this module publishes, as `(Mach-O symbol, address)`.
///
/// The address *is* the object for these: a `CSSM_OID` and a `CSSM_GUID` are
/// read where they sit, unlike a `kSec*` constant, which is a cell holding a
/// pointer.
pub fn data_symbols() -> Vec<(String, u64)> {
    let oids = OIDS
        .iter()
        .map(|(symbol, object)| ((*symbol).to_string(), *object as *const _ as u64));
    let guids = GUIDS
        .iter()
        .map(|(symbol, object)| ((*symbol).to_string(), *object as *const _ as u64));
    oids.chain(guids).collect()
}

exports::exports! {
    functions {
        "CSSM_Init" => CSSM_Init,
        "CSSM_Terminate" => CSSM_Terminate,
        "CSSM_ModuleLoad" => CSSM_ModuleLoad,
        "CSSM_ModuleUnload" => CSSM_ModuleUnload,
        "CSSM_ModuleAttach" => CSSM_ModuleAttach,
        "CSSM_ModuleDetach" => CSSM_ModuleDetach,
        "CSSM_GetAPIMemoryFunctions" => CSSM_GetAPIMemoryFunctions,
        "CSSM_CSP_CreateDigestContext" => CSSM_CSP_CreateDigestContext,
        "CSSM_CSP_CreateSymmetricContext" => CSSM_CSP_CreateSymmetricContext,
        "CSSM_CSP_CreateAsymmetricContext" => CSSM_CSP_CreateAsymmetricContext,
        "CSSM_CSP_CreateSignatureContext" => CSSM_CSP_CreateSignatureContext,
        "CSSM_CSP_CreateKeyGenContext" => CSSM_CSP_CreateKeyGenContext,
        "CSSM_DigestDataInit" => CSSM_DigestDataInit,
        "CSSM_DigestDataUpdate" => CSSM_DigestDataUpdate,
        "CSSM_DigestDataFinal" => CSSM_DigestDataFinal,
        "CSSM_DigestData" => CSSM_DigestData,
        "CSSM_DeleteContext" => CSSM_DeleteContext,
        "CSSM_EncryptData" => CSSM_EncryptData,
        "CSSM_DecryptData" => CSSM_DecryptData,
        "CSSM_SignData" => CSSM_SignData,
        "CSSM_VerifyData" => CSSM_VerifyData,
        "CSSM_GenerateKey" => CSSM_GenerateKey,
        "CSSM_FreeKey" => CSSM_FreeKey,
        "CSSM_WrapKey" => CSSM_WrapKey,
        "CSSM_UnwrapKey" => CSSM_UnwrapKey,
        "cssmAlgToOid" => cssmAlgToOid,
        "cssmOidToAlg" => cssmOidToAlg,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attached() -> Handle {
        let mut module = 0;
        // SAFETY: a writable out-parameter.
        assert_eq!(
            unsafe {
                CSSM_ModuleAttach(
                    &APPLE_CSP,
                    std::ptr::null(),
                    std::ptr::null(),
                    0,
                    2,
                    0,
                    0,
                    std::ptr::null_mut(),
                    0,
                    std::ptr::null(),
                    &mut module,
                )
            },
            OK
        );
        module
    }

    #[test]
    fn init_answers_success_and_writes_the_policy_it_used() {
        let version = Version { major: 2, minor: 0 };
        let mut policy = 9u32;
        // SAFETY: a version this test made, and a writable out-parameter.
        assert_eq!(
            unsafe { CSSM_Init(&version, 1, &APPLE_CSP, 0, &mut policy, std::ptr::null(),) },
            OK
        );
        assert_eq!(policy, 0);
    }

    #[test]
    fn attach_hands_out_a_handle_the_memory_functions_answer_for() {
        let module = attached();
        let funcs = MemoryFuncs {
            malloc_func: api_malloc,
            free_func: api_free,
            realloc_func: api_realloc,
            calloc_func: api_calloc,
            alloc_ref: std::ptr::null_mut(),
        };
        let mut funcs = funcs;
        // SAFETY: a writable out-parameter for this module's own struct.
        assert_eq!(
            unsafe { CSSM_GetAPIMemoryFunctions(module, &mut funcs) },
            OK
        );
        assert!(!funcs.alloc_ref.is_null(), "an allocator has an identity");
        // The functions have to be this process's allocator, because the guest
        // frees what the CSP returns with its own `free`.
        // SAFETY: the table's first two entries, as written above.
        let block = unsafe { (funcs.malloc_func)(64, funcs.alloc_ref) };
        assert!(!block.is_null());
        // SAFETY: a block from the function above, freed once.
        unsafe { (funcs.free_func)(block, funcs.alloc_ref) };
        assert_eq!(
            // SAFETY: a handle from `ModuleAttach` that was not detached.
            unsafe { CSSM_GetAPIMemoryFunctions(module.wrapping_add(0x1000), &mut funcs,) },
            CSSM_INVALID_MODULE_HANDLE
        );
        assert_eq!(CSSM_ModuleDetach(module), OK);
    }

    #[test]
    fn a_digest_context_hashes_what_it_is_given() {
        let module = attached();
        let mut context = 0;
        // SAFETY: a writable out-parameter.
        assert_eq!(
            unsafe { CSSM_CSP_CreateDigestContext(module, 0x8000_0008, &mut context) },
            OK
        );
        assert_ne!(context, 0);
        assert_eq!(CSSM_DigestDataInit(context), OK);

        let block = Data {
            length: 3,
            data: b"abc".as_ptr().cast_mut(),
        };
        // SAFETY: one block, whose bytes outlive the call.
        assert_eq!(unsafe { CSSM_DigestDataUpdate(context, &block, 1) }, OK);

        let mut digest = Data {
            length: 0,
            data: std::ptr::null_mut(),
        };
        // SAFETY: a writable out-parameter.
        assert_eq!(unsafe { CSSM_DigestDataFinal(context, &mut digest) }, OK);
        // SAFETY: the digest this module allocated, `len` bytes long.
        let bytes = unsafe { std::slice::from_raw_parts(digest.data, digest.length) };
        assert_eq!(
            bytes,
            [
                0xa9, 0x99, 0x3e, 0x36, 0x47, 0x06, 0x81, 0x6a, 0xba, 0x3e, 0x25, 0x71, 0x78, 0x50,
                0xc2, 0x6c, 0x9c, 0xd0, 0xd8, 0x9d
            ],
            "SHA-1 of \"abc\""
        );
        // SAFETY: the block this module allocated with the process allocator,
        // which is the allocator `free` here is.
        unsafe { libc::free(digest.data.cast()) };

        // A final asks for one digest: a second one would hash nothing and
        // answer as though it had hashed the first call's input again.
        let mut again = Data {
            length: 0,
            data: std::ptr::null_mut(),
        };
        // SAFETY: a writable out-parameter.
        assert_eq!(
            unsafe { CSSM_DigestDataFinal(context, &mut again) },
            CSP_INVALID_CONTEXT
        );
        assert_eq!(CSSM_DeleteContext(context), OK);
        assert_eq!(CSSM_ModuleDetach(module), OK);
    }

    #[test]
    fn a_digest_this_csp_does_not_implement_is_refused_by_name() {
        let module = attached();
        let mut context = 0xdead_beef;
        // SAFETY: a writable out-parameter.
        assert_eq!(
            unsafe { CSSM_CSP_CreateDigestContext(module, 0x1234_5678, &mut context) },
            CSP_INVALID_ALGORITHM
        );
        assert_eq!(context, 0, "a refusal leaves no handle behind");
        assert_eq!(CSSM_ModuleDetach(module), OK);
    }

    #[test]
    fn an_oid_and_an_algorithm_are_each_others_inverse() {
        for algorithm in ALGORITHMS {
            let oid = cssmAlgToOid(algorithm.id);
            assert_eq!(oid, std::ptr::from_ref(algorithm.oid));
            let mut id = 0;
            // SAFETY: a static OID of this runtime and a writable out-parameter.
            assert!(unsafe { cssmOidToAlg(oid, &mut id) });
            assert_eq!(id, algorithm.id);
        }

        // An unknown algorithm has no OID, and an unknown OID clears the word.
        assert!(cssmAlgToOid(0x1234_5678).is_null());
        let mut id = 0xdead_beef;
        // SAFETY: a writable out-parameter; the null OID is refused.
        assert!(!unsafe { cssmOidToAlg(std::ptr::null(), &mut id) });
        assert_eq!(id, 0);

        let bogus = Data {
            length: 3,
            data: b"abc".as_ptr().cast_mut(),
        };
        id = 0xdead_beef;
        // SAFETY: a readable OID and a writable out-parameter.
        assert!(!unsafe { cssmOidToAlg(&bogus, &mut id) });
        assert_eq!(id, 0);
    }

    /// The layout is the contract: `Netlib` builds a `CSSM_DATA` field by field
    /// and reads the digest back the same way.
    #[test]
    fn the_two_structs_a_guest_writes_have_darwin_layout() {
        assert_eq!(std::mem::size_of::<Data>(), 16);
        assert_eq!(std::mem::align_of::<Data>(), 8);
        assert_eq!(std::mem::offset_of!(Data, data), 8);
        assert_eq!(std::mem::size_of::<Guid>(), 16);
        assert_eq!(std::mem::size_of::<Version>(), 8);
        assert_eq!(std::mem::size_of::<MemoryFuncs>(), 40);
    }

    /// Every published OID starts with the DER tag and carries its length, and
    /// every symbol name is the one the loader binds.
    #[test]
    fn every_oid_is_der_and_every_symbol_is_declared_once() {
        let mut seen = std::collections::BTreeSet::new();
        let oids = OIDS.iter().map(|(symbol, _)| *symbol);
        let guids = GUIDS.iter().map(|(symbol, _)| *symbol);
        for symbol in oids.chain(guids) {
            assert!(seen.insert(symbol), "{symbol} is declared twice");
            assert!(symbol.starts_with('_'), "{symbol} is a Mach-O spelling");
        }
        for (_, object) in OIDS {
            assert!(object.length > 0);
            // SAFETY: a static OID, whose `Length` is its array's length.
            let bytes = unsafe { std::slice::from_raw_parts(object.data, object.length) };
            assert_eq!(bytes[0], 0x06, "an OID's first byte is the DER tag");
            assert_eq!(bytes[1] as usize, bytes.len() - 2, "its length is its own");
        }
    }

    /// The names reach the framework's own table, which is what a guest's
    /// `dlsym` on `Security.framework` and its import bind both read. A module
    /// that compiles but is missing from the group in `lib.rs` is a module no
    /// guest can see.
    #[test]
    fn the_csp_and_the_legacy_surface_are_in_the_frameworks_table() {
        for name in [
            "CSSM_Init",
            "CSSM_GetAPIMemoryFunctions",
            "CSSM_DigestDataFinal",
            "cssmOidToAlg",
            "SecKeyCreateSignature",
            "SecKeychainGetCSPHandle",
            "SecKeyGetCSSMKey",
            "SecItemCopyMatching",
        ] {
            assert!(crate::symbol(name).is_some(), "{name} is not published");
        }
    }
}
