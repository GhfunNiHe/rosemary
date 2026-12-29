//! Certificates, basic X.509 and SSL policies, and trust evaluation.
//!
//! A program that runs its own TLS stack hands the server's chain to
//! `SecTrustEvaluate` and connects only if it is trusted. The chain is checked
//! for real - signatures, validity dates, and a path to a root - because an
//! answer of "trusted" for anything would turn every such program into one that
//! accepts any server.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use corefoundation::base::CFTypeRef;
use objc::class::Class;
use objc::object::Id;
use rustls_pki_types::{CertificateDer, ServerName, TrustAnchor, UnixTime};

type OSStatus = i32;
const SUCCESS: OSStatus = 0;
/// `errSecUnimplemented`.
const UNIMPLEMENTED: OSStatus = -4;
/// `errSecParam`.
const PARAM: OSStatus = -50;
/// `errSecDecode`.
const DECODE: OSStatus = -26275;
/// `errSecHostNameMismatch`.
const HOSTNAME_MISMATCH: OSStatus = -67602;
/// `errSecInvalidExtendedKeyUsage`.
const INVALID_EKU: OSStatus = -67609;
/// `errSecCertificateExpired`.
const CERTIFICATE_EXPIRED: OSStatus = -67818;
/// `errSecNotTrusted`.
const NOT_TRUSTED: OSStatus = -67843;

const OSSTATUS_ERROR_DOMAIN: &str = "NSOSStatusErrorDomain";

/// `SecTrustResultType`.
mod result {
    /// `kSecTrustResultProceed`: trusted, and the user said to go ahead.
    pub const PROCEED: u32 = 1;
    /// `kSecTrustResultUnspecified`: trusted, with no explicit user setting.
    pub const UNSPECIFIED: u32 = 4;
    /// `kSecTrustResultRecoverableTrustFailure`: untrusted, but well formed.
    pub const RECOVERABLE: u32 = 5;
    /// `kSecTrustResultFatalTrustFailure`: a certificate could not be used at all.
    pub const FATAL: u32 = 6;
}

/// `errSecNoTrustSettings`: the domain holds no trust settings.
const NO_TRUST_SETTINGS: OSStatus = -25263;
/// `errSecItemNotFound`.
const ITEM_NOT_FOUND: OSStatus = -25300;
/// `kSecTrustSettingsDomainSystem`: the system's own roots, which on this host
/// are its CA bundle. The user and admin domains hold no settings here.
const DOMAIN_SYSTEM: u32 = 2;

const POLICY_OID: &str = "SecPolicyOid";
/// `kSecPolicyAppleX509Basic`, the OID of [`SecPolicyCreateBasicX509`].
const POLICY_APPLE_X509_BASIC: &str = "1.2.840.113635.100.1.2";
/// `kSecPolicyAppleSSL`, the OID of [`SecPolicyCreateSSL`].
const POLICY_APPLE_SSL: &str = "1.2.840.113635.100.1.3";
const POLICY_CLIENT: &str = "SecPolicyClient";
const POLICY_NAME: &str = "SecPolicyName";

const OID_X509_V1_ISSUER_NAME: &str = "2.16.840.1.113741.2.1.1.1.5";
const OID_X509_V1_SUBJECT_NAME: &str = "2.16.840.1.113741.2.1.1.1.8";
const OID_X509_V1_VALIDITY_NOT_BEFORE: &str = "2.16.840.1.113741.2.1.1.1.13";
const OID_X509_V1_VALIDITY_NOT_AFTER: &str = "2.16.840.1.113741.2.1.1.1.14";
const PROPERTY_KEY_TYPE: &str = "type";
const PROPERTY_KEY_LABEL: &str = "label";
const PROPERTY_KEY_VALUE: &str = "value";

/// The policy and certificate property key globals, as (Mach-O name, value).
pub const KEYS: &[(&str, &str)] = &[
    ("_kSecPolicyOid", POLICY_OID),
    ("_kSecPolicyAppleX509Basic", POLICY_APPLE_X509_BASIC),
    ("_kSecPolicyAppleSSL", POLICY_APPLE_SSL),
    ("_kSecPolicyClient", POLICY_CLIENT),
    ("_kSecPolicyName", POLICY_NAME),
    ("_kSecOIDX509V1IssuerName", OID_X509_V1_ISSUER_NAME),
    ("_kSecOIDX509V1SubjectName", OID_X509_V1_SUBJECT_NAME),
    ("_kSecPropertyKeyValue", PROPERTY_KEY_VALUE),
];

/// `kSecTrustOptionAllowExpired`.
const ALLOW_EXPIRED: u32 = 0x1;
/// `kSecTrustOptionAllowExpiredRoot`.
const ALLOW_EXPIRED_ROOT: u32 = 0x8;

enum Payload {
    Certificate(Vec<u8>),
    /// `SecPolicyCreateBasicX509`: a chain to a trusted root, no name and no
    /// extended key usage required.
    BasicX509,
    /// `SecPolicyCreateSSL`: TLS server or client policy, optionally pinned to
    /// a hostname.
    Ssl {
        server: bool,
        hostname: Option<String>,
    },
    // A verdict and its chain must see the same anchors.
    Trust(Mutex<Trust>),
}

/// What a `SecTrustRef` evaluates, and how.
struct Trust {
    /// The peer's certificates as DER, the leaf first.
    chain: Vec<Vec<u8>>,
    options: u32,
    /// The extended key usage policy to enforce.
    usage: Usage,
    /// Every SSL policy must match the same leaf.
    names: Vec<String>,
    /// `SecTrustSetAnchorCertificates`, as DER; `None` for the system's roots.
    anchors: Option<Vec<Vec<u8>>>,
    /// Whether the system's roots count besides `anchors`.
    system_anchors: bool,
    /// `SecTrustSetVerifyDate`, or `None` for the current wall clock.
    verify_time: Option<UnixTime>,
    network_fetch_allowed: bool,
    /// Bumped whenever the configuration or the evaluated chain changes, so a
    /// concurrent Get can tell its snapshot went stale.
    generation: u64,
    /// The chain the last evaluation built, kept so `certificates` can be
    /// refreshed without re-running evaluation for every Get.
    evaluated_chain: Option<Vec<Vec<u8>>>,
    /// The current path borrows from `owned`, as do callers of the Get API.
    certificates: Vec<CFTypeRef>,
    owned: Vec<CFTypeRef>,
}

impl Trust {
    fn new(chain: Vec<Vec<u8>>, usage: Usage, names: Vec<String>) -> Self {
        Self {
            chain,
            options: 0,
            usage,
            names,
            anchors: None,
            system_anchors: true,
            verify_time: None,
            network_fetch_allowed: true,
            generation: 0,
            evaluated_chain: None,
            certificates: Vec::new(),
            owned: Vec::new(),
        }
    }

    /// Discard everything derived from the old configuration: the cached
    /// certificate handles stay alive (a caller may hold one) but the path
    /// cache no longer describes the current anchors or options.
    fn invalidate(&mut self) {
        self.generation = self.generation.wrapping_add(1);
        self.certificates.clear();
        self.evaluated_chain = None;
    }

    fn evaluate(&self) -> Evaluation {
        evaluate(
            &self.chain,
            self.options,
            self.usage,
            self.names.iter().map(String::as_str),
            self.anchors.as_deref(),
            self.system_anchors,
            self.verify_time,
        )
    }
}

impl Drop for Trust {
    fn drop(&mut self) {
        for certificate in self.owned.drain(..) {
            // SAFETY: each handle is owned exactly once, independent of the current path.
            unsafe { corefoundation::api::CFRelease(certificate) };
        }
    }
}

/// The trust a TLS client evaluates for a server that sent `chain`.
pub(crate) fn for_server(chain: Vec<Vec<u8>>, server: Option<String>) -> CFTypeRef {
    // The SSL policy with no name to check still checks the usage.
    create_trust_from_chain(chain, Usage::Server, server.into_iter().collect())
}

/// Whether the system trusts `chain` for a TLS server named `server`.
pub(crate) fn trusts_server(chain: &[Vec<u8>], server: Option<&str>) -> bool {
    evaluate(chain, 0, Usage::Server, server, None, true, None).result == result::UNSPECIFIED
}

#[repr(C)]
struct Body {
    isa: *const Class,
    payload: *mut Payload,
}

/// One class per handle kind, all sharing [`Body`] and [`dealloc`], so a
/// certificate, a trust object and a policy each answer the distinct `CFTypeID`
/// a caller expects from `SecCertificateGetTypeID`, `SecTrustGetTypeID` and a
/// policy's own type check.
fn class_named(
    slot: &'static std::sync::OnceLock<usize>,
    name: &'static std::ffi::CStr,
) -> &'static Class {
    let pointer = *slot.get_or_init(|| {
        let class = corefoundation::base::register(name, None, size_of::<Body>(), true);
        class.replace_method(
            objc::sel::get("dealloc"),
            dealloc as *const c_void,
            c"v16@0:8",
        );
        objc::class::ptr(class) as usize
    });
    // SAFETY: a class registered above and kept for the process.
    unsafe { objc::class::from_ptr(pointer as *const Class).expect("a security object class") }
}

fn certificate_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    class_named(&CLASS, c"__R3SecCertificate")
}

fn trust_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    class_named(&CLASS, c"__R3SecTrust")
}

fn policy_class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    class_named(&CLASS, c"__R3SecPolicy")
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: objc::sel::Sel) {
    // SAFETY: this class's layout, and the payload `new` boxed.
    unsafe {
        let body = receiver as *mut Body;
        let payload = Box::from_raw((*body).payload);
        // Dropping the payload releases the certificate handles it owns.
        drop(payload);
        objc::arc::finalize(receiver);
    }
}

/// A handle holding `payload`, owned by the caller.
///
/// A null return drops the payload, so nothing it owned is leaked.
fn new(payload: Payload) -> CFTypeRef {
    let class = match &payload {
        Payload::Certificate(_) => certificate_class(),
        Payload::Trust(_) => trust_class(),
        Payload::BasicX509 | Payload::Ssl { .. } => policy_class(),
    };
    // SAFETY: `Body` is the layout every one of these classes was registered with.
    let body = unsafe { corefoundation::base::allocate::<Body>(class) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a freshly allocated body.
    unsafe { (*body).payload = Box::into_raw(Box::new(payload)) };
    body as CFTypeRef
}

/// The payload of one of these handles, read through a shared reference so
/// concurrent readers never each take an exclusive `&mut` to the same payload.
///
/// # Safety
///
/// `object` is null or an object this runtime allocated, live for `'a`.
unsafe fn payload<'a>(object: CFTypeRef) -> Option<&'a Payload> {
    // SAFETY: the caller's guarantee.
    let known = !object.is_null()
        && (unsafe { corefoundation::base::is_kind_of(object, certificate_class()) }
            || unsafe { corefoundation::base::is_kind_of(object, trust_class()) }
            || unsafe { corefoundation::base::is_kind_of(object, policy_class()) });
    if !known {
        return None;
    }
    // SAFETY: a body of one of these classes, whose payload lives as long as it does.
    Some(unsafe { &*(*(object as *const Body)).payload })
}

/// # Safety
///
/// As [`payload`].
unsafe fn lock_trust<'a>(object: CFTypeRef) -> Option<MutexGuard<'a, Trust>> {
    // SAFETY: the caller's guarantee.
    let Payload::Trust(trust) = (unsafe { payload(object) })? else {
        return None;
    };
    Some(trust.lock().unwrap_or_else(|e| e.into_inner()))
}

/// `object` itself, or each element if it is a `CFArray`.
///
/// # Safety
///
/// `object` is null or a live CoreFoundation object.
unsafe fn one_or_many(object: CFTypeRef) -> Vec<CFTypeRef> {
    use corefoundation::api::{
        CFArrayGetCount, CFArrayGetTypeID, CFArrayGetValueAtIndex, CFGetTypeID,
    };
    if object.is_null() {
        return Vec::new();
    }
    // SAFETY: a live object, and an array when its type says so.
    unsafe {
        if CFGetTypeID(object) != CFArrayGetTypeID() {
            return vec![object];
        }
        (0..CFArrayGetCount(object))
            .map(|i| CFArrayGetValueAtIndex(object, i))
            .collect()
    }
}

/// `SecCertificateRef SecCertificateCreateWithData(CFAllocatorRef, CFDataRef)`.
///
/// Null unless the bytes are one DER-encoded X.509 certificate, as Apple's.
///
/// # Safety
///
/// `data` is null or a live `CFData`.
pub unsafe extern "C" fn SecCertificateCreateWithData(
    _allocator: CFTypeRef,
    data: CFTypeRef,
) -> CFTypeRef {
    if data.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a live `CFData`, whose bytes stay put while it does.
    let bytes = unsafe {
        let length = corefoundation::api::CFDataGetLength(data);
        let base = corefoundation::api::CFDataGetBytePtr(data);
        if base.is_null() || length <= 0 {
            return std::ptr::null();
        }
        std::slice::from_raw_parts(base, length as usize).to_vec()
    };
    let der = CertificateDer::from(bytes.as_slice());
    if webpki::EndEntityCert::try_from(&der).is_err() {
        return std::ptr::null();
    }
    new(Payload::Certificate(bytes))
}

/// The host's root certificates, the same set the guest's
/// `SystemRootCertificates.keychain` holds.
fn host_anchors() -> &'static [Vec<u8>] {
    prefix::keychain::host_anchors()
}

/// `OSStatus SecTrustCopyAnchorCertificates(CFArrayRef *anchors)`.
///
/// # Safety
///
/// `anchors` is null or writable.
pub unsafe extern "C" fn SecTrustCopyAnchorCertificates(anchors: *mut CFTypeRef) -> OSStatus {
    if anchors.is_null() {
        return PARAM;
    }
    let certificates: Vec<CFTypeRef> = host_anchors()
        .iter()
        .map(|der| new(Payload::Certificate(der.clone())))
        .filter(|certificate| !certificate.is_null())
        .collect();
    let array = corefoundation::collections::new_array(
        &certificates,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for certificate in certificates {
        // SAFETY: the array took its own reference.
        unsafe { corefoundation::api::CFRelease(certificate) };
    }
    // SAFETY: writable, per the caller.
    unsafe { anchors.write(array) };
    SUCCESS
}

/// `OSStatus SecTrustSettingsCopyCertificates(SecTrustSettingsDomain domain,
/// CFArrayRef *certArray)`: the system domain's roots are the host's anchors.
///
/// # Safety
///
/// `certificates` is null or writable.
pub unsafe extern "C" fn SecTrustSettingsCopyCertificates(
    domain: u32,
    certificates: *mut CFTypeRef,
) -> OSStatus {
    if domain != DOMAIN_SYSTEM {
        return NO_TRUST_SETTINGS;
    }
    // SAFETY: as the caller states.
    unsafe { SecTrustCopyAnchorCertificates(certificates) }
}

/// `OSStatus SecTrustSettingsCopyTrustSettings(SecCertificateRef,
/// SecTrustSettingsDomain, CFArrayRef *trustSettings)`
///
/// An empty array for a system root, which Apple documents as "always trusted
/// as a root"; nothing for any other certificate or domain.
///
/// # Safety
///
/// `certificate` is null or an object; `settings` is null or writable.
pub unsafe extern "C" fn SecTrustSettingsCopyTrustSettings(
    certificate: CFTypeRef,
    domain: u32,
    settings: *mut CFTypeRef,
) -> OSStatus {
    if settings.is_null() {
        return PARAM;
    }
    // SAFETY: as the caller states.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return PARAM;
    };
    if domain != DOMAIN_SYSTEM || !host_anchors().iter().any(|anchor| anchor == der) {
        return ITEM_NOT_FOUND;
    }
    let empty = corefoundation::collections::new_array(
        &[],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    // SAFETY: writable, per the caller.
    unsafe { settings.write(empty) };
    SUCCESS
}

/// `CFDictionaryRef SecPolicyCopyProperties(SecPolicyRef)`: the policy's OID
/// and any SSL parameters.
///
/// # Safety
///
/// `policy` is null or an object.
pub unsafe extern "C" fn SecPolicyCopyProperties(policy: CFTypeRef) -> CFTypeRef {
    let key = foundation::notification::name_object(POLICY_OID) as CFTypeRef;
    let mut entries: Vec<(CFTypeRef, CFTypeRef)> = Vec::new();
    let mut owned: Vec<CFTypeRef> = Vec::new();
    // SAFETY: as the caller states.
    match unsafe { payload(policy) } {
        Some(Payload::BasicX509) => {
            let oid = foundation::notification::name_object(POLICY_APPLE_X509_BASIC) as CFTypeRef;
            entries.push((key, oid));
        }
        Some(Payload::Ssl { server, hostname }) => {
            let oid = foundation::notification::name_object(POLICY_APPLE_SSL) as CFTypeRef;
            entries.push((key, oid));
            if !*server {
                let client_key = foundation::notification::name_object(POLICY_CLIENT) as CFTypeRef;
                entries.push((client_key, corefoundation::collections::boolean(true)));
            }
            if let Some(name) = hostname {
                let name_key = foundation::notification::name_object(POLICY_NAME) as CFTypeRef;
                let value = corefoundation::string::from_bytes(name.as_bytes(), false);
                entries.push((name_key, value));
                owned.push(value);
            }
        }
        _ => return std::ptr::null(),
    }
    let dict = corefoundation::collections::new_dictionary(
        &entries,
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for value in owned {
        // SAFETY: retained by the dictionary above.
        unsafe { corefoundation::api::CFRelease(value) };
    }
    dict
}

/// The DER bytes of a certificate handle.
///
/// # Safety
///
/// As [`payload`].
unsafe fn der_of<'a>(certificate: CFTypeRef) -> Option<&'a [u8]> {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(certificate) } {
        Some(Payload::Certificate(der)) => Some(der),
        _ => None,
    }
}

/// `CFDataRef SecCertificateCopyData(SecCertificateRef)`.
///
/// # Safety
///
/// `certificate` is null or a live object.
pub unsafe extern "C" fn SecCertificateCopyData(certificate: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    match unsafe { der_of(certificate) } {
        Some(der) => corefoundation::collections::new_data(der.to_vec()),
        None => std::ptr::null(),
    }
}

/// `OSStatus SecCertificateGetData(SecCertificateRef, CSSM_DATA *)`.
///
/// `CSSM_DATA` is a length and a pointer, `size_t` wide on LP64. The pointer is
/// into the certificate, which is what Apple hands back too: valid for as long
/// as the caller holds the certificate.
///
/// # Safety
///
/// `certificate` is null or a live object, and `data` is null or writable.
pub unsafe extern "C" fn SecCertificateGetData(
    certificate: CFTypeRef,
    data: *mut crate::cssm::Data,
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return PARAM;
    };
    if data.is_null() {
        return PARAM;
    }
    // SAFETY: writable, per the caller.
    unsafe { data.write(crate::cssm::Data::new(der.len(), der.as_ptr().cast_mut())) };
    SUCCESS
}

/// `SecPolicyRef SecPolicyCreateBasicX509(void)`.
///
/// # Safety
///
/// None beyond being called as the C function it is.
pub unsafe extern "C" fn SecPolicyCreateBasicX509() -> CFTypeRef {
    new(Payload::BasicX509)
}

/// `SecPolicyRef SecPolicyCreateSSL(Boolean server, CFStringRef hostname)`.
///
/// # Safety
///
/// `hostname` is null or a live `CFString`.
pub unsafe extern "C" fn SecPolicyCreateSSL(server: u8, hostname: CFTypeRef) -> CFTypeRef {
    let hostname = if hostname.is_null() {
        None
    } else {
        // SAFETY: the caller's guarantee.
        let Some(string) = (unsafe { corefoundation::string::as_string(hostname) }) else {
            return std::ptr::null();
        };
        // Only a null hostname opts out of hostname verification; a non-null
        // one that cannot be decoded must not become an unchecked policy.
        let Ok(hostname) = String::from_utf8(string.utf8()) else {
            return std::ptr::null();
        };
        Some(hostname)
    };
    new(Payload::Ssl {
        server: server != 0,
        hostname,
    })
}

/// `OSStatus SecTrustCreateWithCertificates(CFTypeRef certificates, CFTypeRef
/// policies, SecTrustRef *trust)`.
///
/// `certificates` is one certificate or an array, the leaf first. Basic X.509
/// and SSL policies are supported; any other is refused rather than evaluated
/// as if it were one of those.
///
/// # Safety
///
/// Both are null or live objects, and `trust` is null or writable.
pub unsafe extern "C" fn SecTrustCreateWithCertificates(
    certificates: CFTypeRef,
    policies: CFTypeRef,
    trust: *mut CFTypeRef,
) -> OSStatus {
    if trust.is_null() {
        return PARAM;
    }
    let mut chain = Vec::new();
    // SAFETY: the caller's guarantee.
    for certificate in unsafe { one_or_many(certificates) } {
        // SAFETY: an element of a live array, or the object itself.
        match unsafe { payload(certificate) } {
            Some(Payload::Certificate(der)) => chain.push(der.clone()),
            _ => return PARAM,
        }
    }
    let mut usage = Usage::Any;
    let mut names = Vec::new();
    // SAFETY: the caller's guarantee.
    for policy in unsafe { one_or_many(policies) } {
        // SAFETY: as above.
        match unsafe { payload(policy) } {
            Some(Payload::BasicX509) => {}
            Some(Payload::Ssl { server, hostname }) => {
                let required = if *server {
                    Usage::Server
                } else {
                    Usage::Client
                };
                if usage != Usage::Any && usage != required {
                    // webpki must validate both purposes on the same path.
                    return UNIMPLEMENTED;
                }
                usage = required;
                if let Some(name) = hostname {
                    names.push(name.clone());
                }
            }
            _ => {
                eprintln!("rosemary: security: SecTrustCreateWithCertificates: unsupported policy");
                return PARAM;
            }
        }
    }
    if chain.is_empty() {
        return PARAM;
    }
    let object = create_trust_from_chain(chain, usage, names);
    // SAFETY: writable, checked above.
    unsafe { trust.write(object) };
    if object.is_null() { PARAM } else { SUCCESS }
}

fn create_trust_from_chain(chain: Vec<Vec<u8>>, usage: Usage, names: Vec<String>) -> CFTypeRef {
    if chain.is_empty() {
        return std::ptr::null();
    }
    new(Payload::Trust(Mutex::new(Trust::new(chain, usage, names))))
}

/// `OSStatus SecTrustSetOptions(SecTrustRef, SecTrustOptionFlags)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetOptions(trust: CFTypeRef, flags: u32) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(mut trust) = (unsafe { lock_trust(trust) }) else {
        return PARAM;
    };
    trust.options = flags;
    trust.invalidate();
    SUCCESS
}

/// `OSStatus SecTrustSetAnchorCertificates(SecTrustRef, CFArrayRef anchors)`.
///
/// Only `anchors` count afterwards, until `SecTrustSetAnchorCertificatesOnly`
/// says otherwise; null restores the system's own.
///
/// # Safety
///
/// Both are null or live objects.
pub unsafe extern "C" fn SecTrustSetAnchorCertificates(
    trust: CFTypeRef,
    anchors: CFTypeRef,
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(mut trust) = (unsafe { lock_trust(trust) }) else {
        return PARAM;
    };
    let ders = (!anchors.is_null()).then(|| {
        // SAFETY: the caller's guarantee, and elements of a live array.
        unsafe { one_or_many(anchors) }
            .into_iter()
            .map(|anchor| unsafe { der_of(anchor) }.map(<[u8]>::to_vec))
            .collect::<Option<Vec<_>>>()
    });
    let ders = match ders {
        Some(None) => return PARAM,
        Some(ders) => ders,
        None => None,
    };
    trust.system_anchors = ders.is_none();
    trust.anchors = ders;
    trust.invalidate();
    SUCCESS
}

/// `OSStatus SecTrustSetAnchorCertificatesOnly(SecTrustRef, Boolean only)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetAnchorCertificatesOnly(trust: CFTypeRef, only: u8) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(mut trust) = (unsafe { lock_trust(trust) }) else {
        return PARAM;
    };
    trust.system_anchors = only == 0;
    trust.invalidate();
    SUCCESS
}

/// `OSStatus SecTrustSetVerifyDate(SecTrustRef, CFDateRef verifyDate)`.
///
/// Null resets the verification time to the current clock.
///
/// # Safety
///
/// Both are null or live objects.
pub unsafe extern "C" fn SecTrustSetVerifyDate(
    trust: CFTypeRef,
    verify_date: CFTypeRef,
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(mut trust) = (unsafe { lock_trust(trust) }) else {
        return PARAM;
    };
    if verify_date.is_null() {
        trust.verify_time = None;
    } else {
        let Some(secs) = foundation::timer::interval_since_1970(verify_date as Id) else {
            return PARAM;
        };
        if !secs.is_finite() {
            return PARAM;
        }
        let secs = secs.max(0.0) as u64;
        trust.verify_time = Some(UnixTime::since_unix_epoch(Duration::from_secs(secs)));
    }
    trust.invalidate();
    SUCCESS
}

/// `OSStatus SecTrustSetOCSPResponse(SecTrustRef, CFTypeRef responseData)`.
///
/// Reject stapled responses until the verifier can use them.
///
/// # Safety
///
/// Both are null or live objects.
pub unsafe extern "C" fn SecTrustSetOCSPResponse(
    trust: CFTypeRef,
    response_data: CFTypeRef,
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(Payload::Trust(_)) = (unsafe { payload(trust) }) else {
        return PARAM;
    };
    if !response_data.is_null() {
        // SAFETY: `CFDataGetTypeID` returns a constant type id.
        let data_type = unsafe { corefoundation::api::CFDataGetTypeID() };
        // SAFETY: the caller's guarantee.
        let responses = unsafe { one_or_many(response_data) };
        for &item in &responses {
            // SAFETY: live object from `one_or_many`.
            if item.is_null() || unsafe { corefoundation::api::CFGetTypeID(item) } != data_type {
                return PARAM;
            }
        }
        if !responses.is_empty() {
            return UNIMPLEMENTED;
        }
    }
    SUCCESS
}

/// Ensure `trust_ref` has certificate objects for its evaluated chain, then
/// read them via `read`. All CF allocation and release happens outside the
/// `Trust` mutex, so a Get never holds the lock while it makes or frees an
/// object (which could re-enter the lock through `dealloc`).
///
/// # Safety
///
/// `trust_ref` is null or a live trust object.
unsafe fn with_certificates<R>(
    trust_ref: CFTypeRef,
    default: R,
    read: impl Fn(&[CFTypeRef]) -> R,
) -> R {
    loop {
        // Snapshot what to allocate, then drop the lock before allocating.
        let (chain, generation, missing) = {
            // SAFETY: the caller's guarantee.
            let mut trust = match unsafe { lock_trust(trust_ref) } {
                Some(trust) => trust,
                None => return default,
            };
            if !trust.certificates.is_empty() {
                return read(&trust.certificates);
            }
            let chain = match trust.evaluated_chain.clone() {
                Some(chain) => chain,
                None => {
                    let eval = trust.evaluate();
                    trust.evaluated_chain = Some(eval.chain.clone());
                    eval.chain
                }
            };
            let generation = trust.generation;
            let mut missing: Vec<Vec<u8>> = Vec::new();
            for der in &chain {
                if missing.contains(der) {
                    continue;
                }
                // SAFETY: `owned` keeps these certificates live until drop.
                let present = trust
                    .owned
                    .iter()
                    .copied()
                    .any(|c| unsafe { der_of(c) == Some(der.as_slice()) });
                if !present {
                    missing.push(der.clone());
                }
            }
            if missing.is_empty() {
                populate_certificates(&mut trust, &chain);
                return read(&trust.certificates);
            }
            (chain, generation, missing)
        };

        // Allocate the missing certificates with no lock held.
        let created: Vec<(Vec<u8>, CFTypeRef)> = missing
            .into_iter()
            .map(|der| {
                let handle = new(Payload::Certificate(der.clone()));
                (der, handle)
            })
            .collect();
        let failed = created.iter().any(|(_, handle)| handle.is_null());

        // Re-lock to commit, releasing anything we do not keep outside the lock.
        let mut to_release: Vec<CFTypeRef> = Vec::new();
        let mut trust = match unsafe { lock_trust(trust_ref) } {
            Some(trust) => trust,
            None => {
                for (_, handle) in &created {
                    if !handle.is_null() {
                        // SAFETY: allocated above and not stored.
                        unsafe { corefoundation::api::CFRelease(*handle) };
                    }
                }
                return default;
            }
        };
        if trust.generation != generation {
            for (_, handle) in &created {
                if !handle.is_null() {
                    to_release.push(*handle);
                }
            }
            drop(trust);
            release_all(&to_release);
            continue;
        }
        if !trust.certificates.is_empty() {
            for (_, handle) in &created {
                if !handle.is_null() {
                    to_release.push(*handle);
                }
            }
            let out = read(&trust.certificates);
            drop(trust);
            release_all(&to_release);
            return out;
        }
        if failed {
            for (_, handle) in &created {
                if !handle.is_null() {
                    to_release.push(*handle);
                }
            }
            drop(trust);
            release_all(&to_release);
            return default;
        }
        for (der, handle) in created {
            let already = trust
                .owned
                .iter()
                .copied()
                .any(|c| unsafe { der_of(c) == Some(der.as_slice()) });
            if already {
                to_release.push(handle);
            } else {
                trust.owned.push(handle);
            }
        }
        populate_certificates(&mut trust, &chain);
        let out = read(&trust.certificates);
        drop(trust);
        release_all(&to_release);
        return out;
    }
}

/// Fill `certificates` from `owned` in `chain` order, so the Get API mirrors
/// the evaluated chain without allocating. Missing entries are skipped.
fn populate_certificates(trust: &mut Trust, chain: &[Vec<u8>]) {
    trust.certificates.clear();
    for der in chain {
        // SAFETY: `owned` keeps these certificates live until drop.
        if let Some(handle) = trust
            .owned
            .iter()
            .copied()
            .find(|&c| unsafe { der_of(c) == Some(der.as_slice()) })
        {
            trust.certificates.push(handle);
        }
    }
}

/// `CFRelease` each handle; must run with no `Trust` mutex held.
fn release_all(handles: &[CFTypeRef]) {
    for &handle in handles {
        // SAFETY: each handle was allocated by `new` and is released once.
        unsafe { corefoundation::api::CFRelease(handle) };
    }
}

/// `CFIndex SecTrustGetCertificateCount(SecTrustRef)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustGetCertificateCount(trust: CFTypeRef) -> isize {
    // SAFETY: the caller's guarantee.
    unsafe { with_certificates(trust, 0, |certificates| certificates.len() as isize) }
}

/// `SecCertificateRef SecTrustGetCertificateAtIndex(SecTrustRef, CFIndex)`,
/// borrowed from the trust.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustGetCertificateAtIndex(
    trust: CFTypeRef,
    index: isize,
) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    unsafe {
        with_certificates(trust, std::ptr::null(), |certificates| {
            usize::try_from(index)
                .ok()
                .and_then(|index| certificates.get(index).copied())
                .unwrap_or(std::ptr::null())
        })
    }
}

/// The extended key usage a policy asks for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Usage {
    /// The basic policy's, which is none: a certificate restricted to some
    /// purpose is still a valid X.509 certificate.
    Any,
    /// The SSL server policy's.
    Server,
    /// The SSL client policy's.
    Client,
}

impl webpki::ExtendedKeyUsageValidator for Usage {
    fn validate(&self, iter: webpki::KeyPurposeIdIter<'_, '_>) -> Result<(), webpki::Error> {
        match self {
            Self::Any => Ok(()),
            Self::Server => webpki::KeyUsage::server_auth().validate(iter),
            Self::Client => webpki::KeyUsage::client_auth().validate(iter),
        }
    }
}

/// The verdict on a chain, the failure status/message if untrusted, and the
/// chain it is about: leaf to root when one was built, what the peer sent
/// otherwise.
struct Evaluation {
    result: u32,
    failure: Option<(OSStatus, &'static str)>,
    chain: Vec<Vec<u8>>,
}

/// Evaluate `chain` (leaf first) under `options`: against `anchors`, and the
/// built-in roots if `system_anchors`. `usage` selects the EKU policy and
/// every supplied hostname must match the leaf.
///
/// FIXME (ACCURACY): the system roots come from `webpki-roots` and, for TLS
/// servers, the host CA bundle. Apple's keychain can have different roots.
fn evaluate<'a>(
    chain: &[Vec<u8>],
    options: u32,
    usage: Usage,
    names: impl IntoIterator<Item = &'a str>,
    anchors: Option<&[Vec<u8>]>,
    system_anchors: bool,
    verify_time: Option<UnixTime>,
) -> Evaluation {
    let failed = |result, status, message| Evaluation {
        result,
        failure: Some((status, message)),
        chain: chain.to_vec(),
    };
    let Some((leaf, rest)) = chain.split_first() else {
        return failed(result::FATAL, DECODE, "empty certificate chain");
    };
    let leaf = CertificateDer::from(leaf.as_slice());
    let Ok(end_entity) = webpki::EndEntityCert::try_from(&leaf) else {
        return failed(result::FATAL, DECODE, "invalid certificate data");
    };
    for name in names {
        let valid = ServerName::try_from(name)
            .is_ok_and(|name| end_entity.verify_is_valid_for_subject_name(&name).is_ok());
        if !valid {
            return failed(
                result::RECOVERABLE,
                HOSTNAME_MISMATCH,
                "certificate hostname mismatch",
            );
        }
    }
    let intermediates: Vec<_> = rest
        .iter()
        .map(|der| CertificateDer::from(der.as_slice()))
        .collect();
    let anchors = anchors.unwrap_or_default();
    // Certificates whose DER can name the matched root: the caller's anchors and,
    // when the system's roots count, the host's.
    let host = if system_anchors { host_anchors() } else { &[] };
    let now = verify_time.unwrap_or_else(UnixTime::now);
    // Both passes use the same candidate identities and validity at the selected date.
    let candidate_index = CandidateIndex::new(anchors, host, now);
    let verify = |allow_started| {
        let mut roots = Vec::new();
        if system_anchors {
            for anchor in webpki_roots::TLS_SERVER_ROOTS {
                if candidate_index.allows_builtin(anchor, allow_started) {
                    roots.push(anchor.to_owned());
                }
            }
            if usage == Usage::Server {
                roots.extend(candidate_index.anchors_for(CandidateSource::Host, allow_started));
            }
        }
        roots.extend(candidate_index.anchors_for(CandidateSource::Caller, allow_started));
        verify_pass(
            &end_entity,
            &leaf,
            &intermediates,
            &roots,
            &candidate_index,
            options,
            usage,
            now,
            allow_started,
        )
    };

    // An expired root must never hide a valid alternate path, even with an exception.
    let verified = match verify(false) {
        Err(_) if options & (ALLOW_EXPIRED | ALLOW_EXPIRED_ROOT) != 0 => verify(true),
        outcome => outcome,
    };
    verified.unwrap_or_else(|(code, message)| failed(result::RECOVERABLE, code, message))
}

/// Verify `end_entity` against `roots`, enforcing the root validity policy that
/// WebPKI omits: a matched root must be currently valid in Pass 1
/// (`allow_started == false`), or, under an expiry exception, merely have
/// started in Pass 2. Returns the built chain only when a path verifies.
fn verify_pass(
    end_entity: &webpki::EndEntityCert,
    leaf: &CertificateDer,
    intermediates: &[CertificateDer],
    roots: &[TrustAnchor<'static>],
    candidate_index: &CandidateIndex<'_>,
    options: u32,
    usage: Usage,
    now: UnixTime,
    allow_started: bool,
) -> Result<Evaluation, (OSStatus, &'static str)> {
    const EXPIRED: (OSStatus, &str) = (CERTIFICATE_EXPIRED, "certificate expired or not yet valid");
    let mut time = now;
    // Only ALLOW_EXPIRED can rewind time for a leaf or intermediate. Each expired
    // certificate - the leaf and every intermediate - earns one rewind, plus the
    // final attempt that verifies the whole path.
    let max_attempts = intermediates.len() + 2;
    for _ in 0..max_attempts {
        let verified = end_entity.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            roots,
            intermediates,
            time,
            usage,
            None,
            None,
        );
        match verified {
            Ok(path) => {
                if options & ALLOW_EXPIRED == 0
                    && options & ALLOW_EXPIRED_ROOT != 0
                    && (!cert_valid_at(leaf.as_ref(), now)
                        || !path
                            .intermediate_certificates()
                            .all(|c| cert_valid_at(c.der().as_ref(), now)))
                {
                    return Err(EXPIRED);
                }
                // Some built-in anchors have no corresponding certificate here.
                // Prefer a currently valid root; an expiry exception also accepts
                // one whose notBefore has passed, never a future one.
                let mut has_der = false;
                let mut valid_match = None;
                let mut started_match = None;
                for entry in candidate_index.matching(path.anchor()) {
                    has_der = true;
                    if entry.valid_now {
                        valid_match = Some(entry.der);
                        break;
                    }
                    if allow_started && started_match.is_none() && entry.started_now {
                        started_match = Some(entry.der);
                    }
                }
                let root = valid_match.or(started_match);
                if has_der && root.is_none() {
                    return Err(EXPIRED);
                }
                let mut built = vec![leaf.to_vec()];
                built.extend(path.intermediate_certificates().map(|c| c.der().to_vec()));
                if let Some(root) = root
                    && root.as_slice() != leaf.as_ref()
                {
                    built.push(root.clone());
                }
                return Ok(Evaluation {
                    result: result::UNSPECIFIED,
                    failure: None,
                    chain: built,
                });
            }
            Err(webpki::Error::CertExpired { not_after, .. }) if options & ALLOW_EXPIRED != 0 => {
                // A rewind must strictly decrease, or an equal or later bound
                // would spin: reject rather than retry the same instant.
                if not_after >= time {
                    return Err(EXPIRED);
                }
                time = not_after;
            }
            Err(webpki::Error::CertExpired { .. } | webpki::Error::CertNotValidYet { .. }) => {
                return Err(EXPIRED);
            }
            Err(webpki::Error::RequiredEkuNotFoundContext(_)) => {
                return Err((INVALID_EKU, "certificate has invalid extended key usage"));
            }
            Err(_) => return Err((NOT_TRUSTED, "certificate is not trusted")),
        }
    }
    Err(EXPIRED)
}

fn cert_valid_at(der: &[u8], time: UnixTime) -> bool {
    let seconds = i128::from(time.as_secs());
    parse_cert_validity(der)
        .is_some_and(|(start, end)| (i128::from(start)..=i128::from(end)).contains(&seconds))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CandidateSource {
    Caller,
    Host,
}

/// Pre-parsed anchor identity and validity for one candidate DER certificate.
struct ParsedCandidate<'a> {
    source: CandidateSource,
    anchor: TrustAnchor<'static>,
    valid_now: bool,
    started_now: bool,
    der: &'a Vec<u8>,
}

/// Candidate DER certificates parsed once and indexed by subject so built-in
/// root filtering, anchor construction, and chain matching avoid repeated DER
/// parsing and allocate nothing on lookup.
struct CandidateIndex<'a> {
    entries: Vec<ParsedCandidate<'a>>,
    by_subject: std::collections::HashMap<Vec<u8>, Vec<usize>>,
}

impl<'a> CandidateIndex<'a> {
    fn new(anchors: &'a [Vec<u8>], host: &'a [Vec<u8>], now: UnixTime) -> Self {
        let total = anchors.len() + host.len();
        let mut entries = Vec::with_capacity(total);
        let mut by_subject: std::collections::HashMap<Vec<u8>, Vec<usize>> =
            std::collections::HashMap::with_capacity(total);
        let now_secs = i128::from(now.as_secs());
        for (source, der) in anchors
            .iter()
            .map(|der| (CandidateSource::Caller, der))
            .chain(host.iter().map(|der| (CandidateSource::Host, der)))
        {
            let cert = CertificateDer::from(der.as_slice());
            let Ok(anchor) = webpki::anchor_from_trusted_cert(&cert) else {
                continue;
            };
            let (valid_now, started_now) =
                parse_cert_validity(der.as_slice()).map_or((false, false), |(start, end)| {
                    let start = i128::from(start);
                    let end = i128::from(end);
                    ((start..=end).contains(&now_secs), start <= now_secs)
                });
            let idx = entries.len();
            by_subject
                .entry(anchor.subject.as_ref().to_vec())
                .or_default()
                .push(idx);
            entries.push(ParsedCandidate {
                source,
                anchor: anchor.to_owned(),
                valid_now,
                started_now,
                der,
            });
        }
        Self {
            entries,
            by_subject,
        }
    }

    fn anchors_for(
        &self,
        source: CandidateSource,
        allow_started: bool,
    ) -> impl Iterator<Item = TrustAnchor<'static>> + '_ {
        self.entries.iter().filter_map(move |entry| {
            let eligible = if allow_started {
                entry.started_now
            } else {
                entry.valid_now
            };
            (entry.source == source && eligible).then(|| entry.anchor.clone())
        })
    }

    fn matching<'b>(
        &'b self,
        anchor: &'b TrustAnchor<'_>,
    ) -> impl Iterator<Item = &'b ParsedCandidate<'a>> + 'b {
        let spki = anchor.subject_public_key_info.as_ref();
        let nc = anchor.name_constraints.as_ref().map(AsRef::as_ref);
        let indices = self
            .by_subject
            .get(anchor.subject.as_ref())
            .map(Vec::as_slice)
            .unwrap_or(&[]);
        indices.iter().filter_map(move |&idx| {
            let entry = &self.entries[idx];
            (entry.anchor.subject_public_key_info.as_ref() == spki
                && entry.anchor.name_constraints.as_deref() == nc)
                .then_some(entry)
        })
    }

    fn allows_builtin(&self, anchor: &TrustAnchor<'_>, allow_started: bool) -> bool {
        let mut matched = false;
        for entry in self.matching(anchor) {
            matched = true;
            let ok = if allow_started {
                entry.started_now
            } else {
                entry.valid_now
            };
            if ok {
                return true;
            }
        }
        !matched
    }
}

/// Whether the certificate `der` is the root `anchor` stands for.
#[cfg(test)]
fn is_anchor(der: &[u8], anchor: &TrustAnchor<'_>) -> bool {
    let der = CertificateDer::from(der);
    webpki::anchor_from_trusted_cert(&der).is_ok_and(|root| {
        root.subject == anchor.subject
            && root.subject_public_key_info == anchor.subject_public_key_info
            && root.name_constraints == anchor.name_constraints
    })
}

/// Whether a built-in root takes part in a pass. A built-in root with no
/// matching DER candidate has no separate dates to consult, so it is kept; one
/// with matches is kept only if at least one match is eligible for the pass,
/// so an expired or future copy cannot pin path selection to the built-in root.
#[cfg(test)]
fn builtin_root_allowed(
    anchor: &TrustAnchor<'_>,
    candidate_ders: &[Vec<u8>],
    now: UnixTime,
    allow_started: bool,
) -> bool {
    CandidateIndex::new(candidate_ders, &[], now).allows_builtin(anchor, allow_started)
}

/// `OSStatus SecTrustEvaluate(SecTrustRef, SecTrustResultType *)`.
///
/// # Safety
///
/// `trust` is null or a live object, and `out` is null or writable.
pub unsafe extern "C" fn SecTrustEvaluate(trust: CFTypeRef, out: *mut u32) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(verdict) = (unsafe { verdict_of(trust) }) else {
        return PARAM;
    };
    if !out.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { out.write(verdict) };
    }
    SUCCESS
}

/// `int SecRandomCopyBytes(SecRandomRef, size_t, void *)`. The generator
/// argument is `kSecRandomDefault` - null - in every caller.
///
/// # Safety
///
/// `bytes` is writable for `count` bytes.
pub unsafe extern "C" fn SecRandomCopyBytes(_rnd: CFTypeRef, count: usize, bytes: *mut u8) -> i32 {
    if count == 0 {
        return 0;
    }
    if bytes.is_null() {
        return -1;
    }
    // SAFETY: the caller's guarantee.
    let buffer = unsafe { std::slice::from_raw_parts_mut(bytes, count) };
    match getrandom::fill(buffer) {
        Ok(()) => 0,
        Err(_) => -1,
    }
}

/// Read one DER TLV from `input`, returning `(tag, value, rest)`.
fn der_tlv(input: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (&tag, rest) = input.split_first()?;
    let (&first_len, rest) = rest.split_first()?;
    let (len, rest) = if first_len & 0x80 == 0 {
        (usize::from(first_len), rest)
    } else {
        let octets = usize::from(first_len & 0x7f);
        if octets == 0 || octets > size_of::<usize>() || rest.len() < octets {
            return None;
        }
        let mut len = 0usize;
        for &b in &rest[..octets] {
            len = (len << 8) | usize::from(b);
        }
        (len, &rest[octets..])
    };
    if rest.len() < len {
        return None;
    }
    Some((tag, &rest[..len], &rest[len..]))
}

/// Decode a DER OBJECT IDENTIFIER payload into dotted decimal form.
fn decode_oid(bytes: &[u8]) -> Option<String> {
    // The first subidentifier is itself base-128 (may span several bytes) and
    // packs the first two arcs as `40 * arc0 + arc1`.
    let mut index = 0usize;
    let mut first_value = 0u64;
    loop {
        let byte = *bytes.get(index)?;
        index += 1;
        first_value = first_value
            .checked_mul(128)?
            .checked_add(u64::from(byte & 0x7f))?;
        if byte & 0x80 == 0 {
            break;
        }
    }
    let (c0, c1) = match first_value {
        0..=39 => (0u64, first_value),
        40..=79 => (1, first_value - 40),
        _ => (2, first_value - 80),
    };
    let mut out = format!("{c0}.{c1}");
    let mut rest = &bytes[index..];
    while !rest.is_empty() {
        let mut value = 0u64;
        loop {
            let (&byte, next) = rest.split_first()?;
            rest = next;
            value = value
                .checked_mul(128)?
                .checked_add(u64::from(byte & 0x7f))?;
            if byte & 0x80 == 0 {
                break;
            }
        }
        out.push('.');
        out.push_str(&value.to_string());
    }
    Some(out)
}

const ASN1_TAG_OBJECT_IDENTIFIER: u8 = 0x06;
const ASN1_TAG_INTEGER: u8 = 0x02;
const ASN1_TAG_UTC_TIME: u8 = 0x17;
const ASN1_TAG_GENERALIZED_TIME: u8 = 0x18;
const ASN1_TAG_BMP_STRING: u8 = 0x1e;
const ASN1_TAG_UNIVERSAL_STRING: u8 = 0x1c;
const ASN1_TAG_SEQUENCE: u8 = 0x30;
const ASN1_TAG_SET: u8 = 0x31;
const ASN1_TAG_CONTEXT_CONSTRUCTED_0: u8 = 0xa0;

/// Decode a DER string attribute value.
fn decode_attr_string(tag: u8, bytes: &[u8]) -> String {
    // BMPString is big-endian UTF-16.
    if tag == ASN1_TAG_BMP_STRING && bytes.len().is_multiple_of(2) {
        let units: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&c| u16::from_be_bytes(c))
            .collect();
        return String::from_utf16_lossy(&units);
    }
    // UniversalString is big-endian UCS-4 (one 32-bit code point per character).
    if tag == ASN1_TAG_UNIVERSAL_STRING && bytes.len().is_multiple_of(4) {
        return bytes
            .as_chunks::<4>()
            .0
            .iter()
            .filter_map(|&c| char::from_u32(u32::from_be_bytes(c)))
            .collect();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Parse an X.509 `Name` (`SEQUENCE OF SET OF AttributeTypeAndValue`) into
/// `(oid, value)` pairs.
fn parse_x509_name(mut body: &[u8]) -> Option<Vec<(String, String)>> {
    let mut entries = Vec::new();
    while !body.is_empty() {
        let (set_tag, mut set_body, next_body) = der_tlv(body)?;
        if set_tag != ASN1_TAG_SET {
            return None;
        }
        body = next_body;
        while !set_body.is_empty() {
            let (seq_tag, seq_body, next_set) = der_tlv(set_body)?;
            if seq_tag != ASN1_TAG_SEQUENCE {
                return None;
            }
            set_body = next_set;
            let (oid_tag, oid_bytes, after_oid) = der_tlv(seq_body)?;
            if oid_tag != ASN1_TAG_OBJECT_IDENTIFIER {
                return None;
            }
            let (val_tag, val_bytes, _) = der_tlv(after_oid)?;
            entries.push((
                decode_oid(oid_bytes)?,
                decode_attr_string(val_tag, val_bytes),
            ));
        }
    }
    Some(entries)
}

/// Extract `(issuer, subject)` RDN lists from a DER-encoded X.509 certificate.
fn parse_cert_names(der: &[u8]) -> Option<(Vec<(String, String)>, Vec<(String, String)>)> {
    let (cert_tag, cert_body, _) = der_tlv(der)?;
    if cert_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    let (tbs_tag, mut tbs, _) = der_tlv(cert_body)?;
    if tbs_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    // Optional explicit [0] version.
    if tbs.first().copied() == Some(ASN1_TAG_CONTEXT_CONSTRUCTED_0) {
        let (_, _, rest) = der_tlv(tbs)?;
        tbs = rest;
    }
    // serialNumber, signature AlgorithmIdentifier.
    let (_, _, tbs) = der_tlv(tbs)?;
    let (_, _, tbs) = der_tlv(tbs)?;
    // issuer Name.
    let (issuer_tag, issuer_body, tbs) = der_tlv(tbs)?;
    if issuer_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    // validity.
    let (_, _, tbs) = der_tlv(tbs)?;
    // subject Name.
    let (subject_tag, subject_body, _) = der_tlv(tbs)?;
    if subject_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    Some((
        parse_x509_name(issuer_body)?,
        parse_x509_name(subject_body)?,
    ))
}

/// Days from 1970-01-01 to `y-m-d`, by the standard civil-from-days closed form.
/// The sign matters: a validity date can precede the epoch.
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Whether `year` is a Gregorian leap year.
fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

/// The number of days in `month` of `year`, for a month in `1..=12`.
fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        _ => {
            if is_leap_year(year) {
                29
            } else {
                28
            }
        }
    }
}

/// An ASN.1 `UTCTime`/`GeneralizedTime` as seconds since the Unix epoch. Both
/// are UTC (`Z`); a certificate's validity is never in a local time zone.
fn parse_asn1_time(tag: u8, bytes: &[u8]) -> Option<i64> {
    let digits = std::str::from_utf8(bytes).ok()?.strip_suffix('Z')?;
    // RFC 5280 requires UTC to the second and forbids fractional seconds, so the
    // whole value between the tag and `Z` is digits of the expected width.
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let number = |range: std::ops::Range<usize>| digits.get(range)?.parse::<i64>().ok();
    let (year, month, day, hour, minute, second) = match tag {
        // YYMMDDHHMMSS: 00-49 is 20xx, 50-99 is 19xx, as RFC 5280 says.
        ASN1_TAG_UTC_TIME => {
            if digits.len() != 12 {
                return None;
            }
            let yy = number(0..2)?;
            let year = if yy >= 50 { 1900 + yy } else { 2000 + yy };
            (
                year,
                number(2..4)?,
                number(4..6)?,
                number(6..8)?,
                number(8..10)?,
                number(10..12)?,
            )
        }
        ASN1_TAG_GENERALIZED_TIME => {
            if digits.len() != 14 {
                return None;
            }
            (
                number(0..4)?,
                number(4..6)?,
                number(6..8)?,
                number(8..10)?,
                number(10..12)?,
                number(12..14)?,
            )
        }
        _ => return None,
    };
    if !(1..=12).contains(&month) || !(1..=days_in_month(year, month)).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 59 {
        return None;
    }
    let days = days_from_civil(year, month, day);
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

/// Extract `(notBefore, notAfter)` from the TBSCertificate's `Validity`, as
/// seconds since the Unix epoch.
fn parse_cert_validity(der: &[u8]) -> Option<(i64, i64)> {
    let (cert_tag, cert_body, _) = der_tlv(der)?;
    if cert_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    let (tbs_tag, mut tbs, _) = der_tlv(cert_body)?;
    if tbs_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    // Optional explicit [0] version.
    if tbs.first().copied() == Some(ASN1_TAG_CONTEXT_CONSTRUCTED_0) {
        let (_, _, rest) = der_tlv(tbs)?;
        tbs = rest;
    }
    // serialNumber, signature AlgorithmIdentifier, issuer Name.
    let (_, _, tbs) = der_tlv(tbs)?;
    let (_, _, tbs) = der_tlv(tbs)?;
    let (_, _, tbs) = der_tlv(tbs)?;
    // validity SEQUENCE { notBefore, notAfter }.
    let (validity_tag, validity_body, _) = der_tlv(tbs)?;
    if validity_tag != ASN1_TAG_SEQUENCE {
        return None;
    }
    let (nb_tag, nb_bytes, rest) = der_tlv(validity_body)?;
    let (na_tag, na_bytes, _) = der_tlv(rest)?;
    Some((
        parse_asn1_time(nb_tag, nb_bytes)?,
        parse_asn1_time(na_tag, na_bytes)?,
    ))
}

fn cf_string(text: &str) -> CFTypeRef {
    corefoundation::string::from_bytes(text.as_bytes(), false)
}

fn name_section_dict(section_oid: &str, rdns: &[(String, String)]) -> CFTypeRef {
    let policy_k = corefoundation::callbacks::Policy::from_key_callbacks();
    let policy_v = corefoundation::callbacks::Policy::from_type_callbacks();
    let mut items = Vec::with_capacity(rdns.len());
    for (oid, value) in rdns {
        let k_type = cf_string(PROPERTY_KEY_TYPE);
        let v_type = cf_string("string");
        let k_label = cf_string(PROPERTY_KEY_LABEL);
        let v_label = cf_string(oid);
        let k_value = cf_string(PROPERTY_KEY_VALUE);
        let v_value = cf_string(value);
        let item = corefoundation::collections::new_dictionary(
            &[(k_type, v_type), (k_label, v_label), (k_value, v_value)],
            policy_k,
            policy_v,
            false,
        );
        for obj in [k_type, v_type, k_label, v_label, k_value, v_value] {
            unsafe { corefoundation::api::CFRelease(obj) };
        }
        items.push(item);
    }
    let array = corefoundation::collections::new_array(&items, policy_v, false);
    for item in items {
        unsafe { corefoundation::api::CFRelease(item) };
    }
    let k_type = cf_string(PROPERTY_KEY_TYPE);
    let v_type = cf_string("section");
    let k_label = cf_string(PROPERTY_KEY_LABEL);
    let v_label = cf_string(section_oid);
    let k_value = cf_string(PROPERTY_KEY_VALUE);
    let dict = corefoundation::collections::new_dictionary(
        &[(k_type, v_type), (k_label, v_label), (k_value, array)],
        policy_k,
        policy_v,
        false,
    );
    for obj in [k_type, v_type, k_label, v_label, k_value, array] {
        unsafe { corefoundation::api::CFRelease(obj) };
    }
    dict
}

/// One validity entry: `{type: date, label: oid, value: CFDate}`.
fn date_value_dict(oid: &str, unix_seconds: i64) -> CFTypeRef {
    let policy_k = corefoundation::callbacks::Policy::from_key_callbacks();
    let policy_v = corefoundation::callbacks::Policy::from_type_callbacks();
    let k_type = cf_string(PROPERTY_KEY_TYPE);
    let v_type = cf_string("date");
    let k_label = cf_string(PROPERTY_KEY_LABEL);
    let v_label = cf_string(oid);
    let k_value = cf_string(PROPERTY_KEY_VALUE);
    let v_value = foundation::timer::create_date_since_1970(unix_seconds as f64) as CFTypeRef;
    let dict = corefoundation::collections::new_dictionary(
        &[(k_type, v_type), (k_label, v_label), (k_value, v_value)],
        policy_k,
        policy_v,
        false,
    );
    for obj in [k_type, v_type, k_label, v_label, k_value, v_value] {
        unsafe { corefoundation::api::CFRelease(obj) };
    }
    dict
}

/// `CFDictionaryRef SecCertificateCopyValues(SecCertificateRef, CFArrayRef, CFErrorRef *)`.
///
/// FIXME (ACCURACY): Only the X.509 issuer and subject name sections and the
/// validity dates are populated; serial number, public key, and extensions are
/// omitted.
///
/// # Safety
///
/// `certificate` and `keys` are null or live CoreFoundation objects; `error` is
/// null or writable.
pub unsafe extern "C" fn SecCertificateCopyValues(
    certificate: CFTypeRef,
    keys: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    if !error.is_null() {
        // SAFETY: writable per caller.
        unsafe { error.write(std::ptr::null()) };
    }
    let der = match unsafe { payload(certificate) } {
        Some(Payload::Certificate(bytes)) => bytes.as_slice(),
        _ => return std::ptr::null(),
    };
    let Some((issuer, subject)) = parse_cert_names(der) else {
        return std::ptr::null();
    };
    let want = |oid: &str| -> bool {
        if keys.is_null() {
            return true;
        }
        let count = unsafe { corefoundation::api::CFArrayGetCount(keys) };
        (0..count).any(|i| {
            let item = unsafe { corefoundation::api::CFArrayGetValueAtIndex(keys, i) };
            unsafe { corefoundation::string::as_string(item) }
                .is_some_and(|s| s.utf8() == oid.as_bytes())
        })
    };
    let mut pairs = Vec::new();
    let mut owned = Vec::new();
    if want(OID_X509_V1_ISSUER_NAME) {
        let key = cf_string(OID_X509_V1_ISSUER_NAME);
        let value = name_section_dict(OID_X509_V1_ISSUER_NAME, &issuer);
        pairs.push((key, value));
        owned.push(key);
        owned.push(value);
    }
    if want(OID_X509_V1_SUBJECT_NAME) {
        let key = cf_string(OID_X509_V1_SUBJECT_NAME);
        let value = name_section_dict(OID_X509_V1_SUBJECT_NAME, &subject);
        pairs.push((key, value));
        owned.push(key);
        owned.push(value);
    }
    if let Some((not_before, not_after)) = parse_cert_validity(der) {
        for (oid, seconds) in [
            (OID_X509_V1_VALIDITY_NOT_BEFORE, not_before),
            (OID_X509_V1_VALIDITY_NOT_AFTER, not_after),
        ] {
            if !want(oid) {
                continue;
            }
            let key = cf_string(oid);
            let value = date_value_dict(oid, seconds);
            pairs.push((key, value));
            owned.push(key);
            owned.push(value);
        }
    }
    let out = corefoundation::collections::new_dictionary(
        &pairs,
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for obj in owned {
        unsafe { corefoundation::api::CFRelease(obj) };
    }
    out
}

/// `CFTypeID SecCertificateGetTypeID(void)`.
///
/// Certificates, trust objects and policies are distinct CoreFoundation types,
/// as on Apple: a caller checking `CFGetTypeID(cert) == SecCertificateGetTypeID()`
/// must see its own certificate pass and a trust object fail.
pub extern "C" fn SecCertificateGetTypeID() -> usize {
    corefoundation::base::type_id(certificate_class())
}

/// `CFTypeID SecPolicyGetTypeID(void)`.
pub extern "C" fn SecPolicyGetTypeID() -> usize {
    corefoundation::base::type_id(policy_class())
}

/// `CFTypeID SecTrustGetTypeID(void)`.
pub extern "C" fn SecTrustGetTypeID() -> usize {
    corefoundation::base::type_id(trust_class())
}

/// The X.509 commonName attribute type.
const OID_COMMON_NAME: &str = "2.5.4.3";

/// `OSStatus SecCertificateCopyCommonName(SecCertificateRef, CFStringRef *)`.
///
/// # Safety
///
/// `certificate` is null or a live object; `common_name` is null or writable.
pub unsafe extern "C" fn SecCertificateCopyCommonName(
    certificate: CFTypeRef,
    common_name: *mut CFTypeRef,
) -> OSStatus {
    if common_name.is_null() {
        return PARAM;
    }
    // SAFETY: writable, checked above.
    unsafe { common_name.write(std::ptr::null()) };
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return PARAM;
    };
    let Some((_, subject)) = parse_cert_names(der) else {
        return PARAM;
    };
    match subject.iter().find(|(oid, _)| oid == OID_COMMON_NAME) {
        Some((_, value)) => {
            // SAFETY: writable, checked above.
            unsafe { common_name.write(cf_string(value)) };
            SUCCESS
        }
        None => ITEM_NOT_FOUND,
    }
}

/// `CFStringRef SecCertificateCopySubjectSummary(SecCertificateRef)`.
///
/// Prefer the common name, then the organization or organizational unit.
///
/// # Safety
///
/// `certificate` is null or a live object.
pub unsafe extern "C" fn SecCertificateCopySubjectSummary(certificate: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return std::ptr::null();
    };
    let Some((_, subject)) = parse_cert_names(der) else {
        return std::ptr::null();
    };
    const OID_ORGANIZATION: &str = "2.5.4.10";
    const OID_ORGANIZATIONAL_UNIT: &str = "2.5.4.11";
    for wanted in [OID_COMMON_NAME, OID_ORGANIZATION, OID_ORGANIZATIONAL_UNIT] {
        if let Some((_, value)) = subject.iter().find(|(oid, _)| oid == wanted) {
            return cf_string(value);
        }
    }
    cf_string("")
}

/// `CFStringRef SecCertificateCopyLongDescription(CFAllocatorRef, SecCertificateRef, CFErrorRef *)`.
///
/// FIXME (ACCURACY): the summary is reduced to subject, issuer, serial number
/// and validity; the allocator is ignored and failures do not fill in `error`.
pub unsafe extern "C" fn SecCertificateCopyLongDescription(
    _allocator: CFTypeRef,
    certificate: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    use std::fmt::Write;
    if !error.is_null() {
        unsafe { error.write(std::ptr::null()) };
    }
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return std::ptr::null();
    };
    let mut lines = Vec::new();
    if let Some((issuer, subject)) = parse_cert_names(der) {
        for (label, name) in [("Subject", subject), ("Issuer", issuer)] {
            if name.is_empty() {
                continue;
            }
            let fields = name
                .iter()
                .map(|(oid, value)| {
                    let key = if oid == OID_COMMON_NAME {
                        "CN"
                    } else {
                        oid.as_str()
                    };
                    format!("{key}={}", value.escape_debug())
                })
                .collect::<Vec<_>>();
            lines.push(format!("{label}: {}", fields.join(", ")));
        }
    }
    if let Some((serial, _, _)) = serial_and_issuer(der)
        && let Some((ASN1_TAG_INTEGER, bytes, _)) = der_tlv(serial)
    {
        let mut line = String::from("Serial number: ");
        for byte in bytes {
            let _ = write!(line, "{byte:02X}");
        }
        lines.push(line);
    }
    if let Some((start, end)) = parse_cert_validity(der) {
        lines.push(format!("Validity (Unix seconds): {start} to {end}"));
    }
    if lines.is_empty() {
        std::ptr::null()
    } else {
        cf_string(&lines.join("\n"))
    }
}

/// Read one DER item as `(the whole item, its content, the rest)`.
///
/// [`der_tlv`] drops the header, and a caller serialising an item back wants it:
/// an `INTEGER`'s tag and length are part of the number's encoding.
fn der_item(input: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (_, body, rest) = der_tlv(input)?;
    let consumed = input.len() - rest.len();
    Some((&input[..consumed], body, rest))
}

/// A certificate's serial number and issuer, as whole DER items.
///
/// The same walk [`parse_cert_names`] does, stopping earlier: version if it is
/// there, serial number, signature algorithm, issuer.
fn serial_and_issuer(der: &[u8]) -> Option<(&[u8], &[u8], &[u8])> {
    let (_, certificate, _) = der_tlv(der)?;
    let (_, mut tbs, _) = der_tlv(certificate)?;
    if tbs.first().copied() == Some(ASN1_TAG_CONTEXT_CONSTRUCTED_0) {
        tbs = der_tlv(tbs)?.2;
    }
    let (serial, _, tbs) = der_item(tbs)?;
    // Signature algorithm, which this runtime does not report.
    let (_, _, tbs) = der_tlv(tbs)?;
    let (issuer, issuer_body, _) = der_item(tbs)?;
    Some((serial, issuer, issuer_body))
}

/// `CFDataRef SecCertificateCopyNormalizedIssuerSequence(SecCertificateRef)`.
///
/// The issuer `Name` as one DER item, which is what the call is for: two
/// certificates whose issuers are the same name have the same bytes, whatever
/// their encodings' incidental choices were.
///
/// # Safety
///
/// `certificate` is null or a live object.
pub unsafe extern "C" fn SecCertificateCopyNormalizedIssuerSequence(
    certificate: CFTypeRef,
) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return std::ptr::null();
    };
    match serial_and_issuer(der) {
        Some((_, issuer, _)) => corefoundation::collections::new_data(issuer.to_vec()),
        None => std::ptr::null(),
    }
}

/// `CFDataRef SecCertificateCopyNormalizedIssuerContent(SecCertificateRef)`,
/// the issuer `Name` without its tag and length.
///
/// # Safety
///
/// `certificate` is null or a live object.
pub unsafe extern "C" fn SecCertificateCopyNormalizedIssuerContent(
    certificate: CFTypeRef,
) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return std::ptr::null();
    };
    match serial_and_issuer(der) {
        Some((_, _, content)) => corefoundation::collections::new_data(content.to_vec()),
        None => std::ptr::null(),
    }
}

/// `CFDataRef SecCertificateCopySerialNumberData(SecCertificateRef,
/// CFErrorRef *)`.
///
/// The serial number's `INTEGER` content bytes only - no DER tag or length, as
/// the call documents - with any leading `00` that keeps a positive number
/// positive preserved.
///
/// # Safety
///
/// `certificate` is null or a live object; `error` is null or writable.
pub unsafe extern "C" fn SecCertificateCopySerialNumberData(
    certificate: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    if !error.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { error.write(std::ptr::null()) };
    }
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return std::ptr::null();
    };
    match serial_and_issuer(der) {
        // `serial` is the whole `INTEGER` TLV; hand back just its content.
        Some((serial, _, _)) => match der_tlv(serial) {
            Some((ASN1_TAG_INTEGER, content, _)) => {
                corefoundation::collections::new_data(content.to_vec())
            }
            _ => std::ptr::null(),
        },
        None => std::ptr::null(),
    }
}

/// `CSSM_DATA *SecCertificateCopySerialNumber(SecCertificateRef, CFErrorRef *)`.
///
/// Refused: the answer is a `malloc`ed struct the caller frees with `free`, and
/// its `Data` points into a copy of the certificate this runtime does not keep -
/// so the three words it would hand back cannot be made to outlive the call.
/// `SecCertificateCopySerialNumberData` above is the same bytes in a `CFData`
/// the guest can own.
///
/// # Safety
///
/// `error` is null or writable.
pub unsafe extern "C" fn SecCertificateCopySerialNumber(
    _certificate: CFTypeRef,
    error: *mut CFTypeRef,
) -> *mut c_void {
    if !error.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { error.write(std::ptr::null()) };
    }
    std::ptr::null_mut()
}

/// `SecKeyRef SecCertificateCopyKey(SecCertificateRef)` and its older spelling
/// `SecCertificateCopyPublicKey`.
///
/// Refused: this runtime has no key objects, and a `SecKeyRef` that is not one
/// would be worse than null - the next call on it would read another type's
/// memory.
///
/// # Safety
///
/// None beyond being called as the C function it is.
pub unsafe extern "C" fn SecCertificateCopyKey(_certificate: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// The trust's leaf key, subject to the same refusal as `SecCertificateCopyKey`.
///
/// FIXME (ACCURACY): always null. This runtime has no `SecKeyRef`
/// representation, so returning one would be worse than refusing.
pub unsafe extern "C" fn SecTrustCopyPublicKey(trust: CFTypeRef) -> CFTypeRef {
    let leaf = unsafe { SecTrustGetCertificateAtIndex(trust, 0) };
    if leaf.is_null() {
        return std::ptr::null();
    }
    unsafe { SecCertificateCopyKey(leaf) }
}

/// `OSStatus SecCertificateCopyPublicKey(SecCertificateRef, SecKeyRef *)`, the
/// deprecated form of [`SecCertificateCopyKey`].
///
/// # Safety
///
/// `key` is null or writable.
pub unsafe extern "C" fn SecCertificateCopyPublicKey(
    _certificate: CFTypeRef,
    key: *mut CFTypeRef,
) -> OSStatus {
    if !key.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { key.write(std::ptr::null()) };
    }
    UNIMPLEMENTED
}

/// `OSStatus SecCertificateAddToKeychain(SecCertificateRef, SecKeychainRef)`.
///
/// Refused by name: this runtime's item store holds passwords, and an item it
/// accepted under a certificate's identity would be one `SecItemCopyMatching`
/// then answered with a certificate that no call here can produce.
///
/// # Safety
///
/// Neither argument is dereferenced.
pub unsafe extern "C" fn SecCertificateAddToKeychain(
    _certificate: CFTypeRef,
    _keychain: CFTypeRef,
) -> OSStatus {
    UNIMPLEMENTED
}

/// The certificates in `chain`, as an array the caller owns.
fn certificate_array(chain: &[Vec<u8>]) -> CFTypeRef {
    let certificates: Vec<CFTypeRef> = chain
        .iter()
        .map(|der| new(Payload::Certificate(der.clone())))
        .collect();
    let array = corefoundation::collections::new_array(
        &certificates,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for certificate in certificates {
        // SAFETY: the array took its own reference.
        unsafe { corefoundation::api::CFRelease(certificate) };
    }
    array
}

/// `CFArrayRef SecTrustCopyCertificateChain(SecTrustRef)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustCopyCertificateChain(trust: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    let Some(evaluation) = (unsafe { evaluation_of(trust) }) else {
        return std::ptr::null();
    };
    certificate_array(&evaluation.chain)
}

/// Snapshot the verdict and chain before constructing any CF objects.
///
/// # Safety
///
/// `trust` is null or a live object.
unsafe fn evaluation_of(trust: CFTypeRef) -> Option<Evaluation> {
    // SAFETY: the caller's guarantee.
    let mut trust = unsafe { lock_trust(trust) }?;
    let eval = trust.evaluate();
    if trust.evaluated_chain.as_deref() != Some(eval.chain.as_slice()) {
        trust.generation = trust.generation.wrapping_add(1);
        trust.certificates.clear();
        trust.evaluated_chain = Some(eval.chain.clone());
    }
    Some(eval)
}

/// The verdict for `trust`, as [`SecTrustEvaluate`] would compute it.
///
/// # Safety
///
/// `trust` is null or a live object.
unsafe fn verdict_of(trust: CFTypeRef) -> Option<u32> {
    // SAFETY: the caller's guarantee.
    unsafe { evaluation_of(trust) }.map(|evaluation| evaluation.result)
}

/// `OSStatus SecTrustGetResult(SecTrustRef, SecTrustResultType *, CFArrayRef *,
/// CFDictionaryRef *)`.
///
/// The deprecated form of the two calls above, and the one `Netlib` uses: the
/// verdict, the chain it was reached with, and no details.
///
/// # Safety
///
/// `trust` is null or a live object; each out-parameter is null or writable.
pub unsafe extern "C" fn SecTrustGetResult(
    trust: CFTypeRef,
    result: *mut u32,
    chain: *mut CFTypeRef,
    details: *mut CFTypeRef,
) -> OSStatus {
    if !details.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { details.write(std::ptr::null()) };
    }
    // SAFETY: the caller's guarantee.
    let Some(evaluation) = (unsafe { evaluation_of(trust) }) else {
        return PARAM;
    };
    if !result.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { result.write(evaluation.result) };
    }
    if !chain.is_null() {
        let copied = certificate_array(&evaluation.chain);
        // SAFETY: writable, per the caller.
        unsafe { chain.write(copied) };
    }
    SUCCESS
}

/// `OSStatus SecTrustGetTrustResult(SecTrustRef, SecTrustResultType *)`.
///
/// # Safety
///
/// `trust` is null or a live object; `result` is null or writable.
pub unsafe extern "C" fn SecTrustGetTrustResult(trust: CFTypeRef, result: *mut u32) -> OSStatus {
    let Some(verdict) = (unsafe { verdict_of(trust) }) else {
        return PARAM;
    };
    if !result.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { result.write(verdict) };
    }
    SUCCESS
}

/// `bool SecTrustEvaluateWithError(SecTrustRef, CFErrorRef *)`.
///
/// # Safety
///
/// `trust` is null or a live object; `error` is null or writable.
pub unsafe extern "C" fn SecTrustEvaluateWithError(trust: CFTypeRef, error: *mut CFTypeRef) -> u8 {
    if !error.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { error.write(std::ptr::null()) };
    }
    // SAFETY: the caller's guarantee.
    let (code, message) = match unsafe { evaluation_of(trust) } {
        Some(evaluation) if matches!(evaluation.result, result::PROCEED | result::UNSPECIFIED) => {
            return 1;
        }
        Some(evaluation) => evaluation
            .failure
            .unwrap_or((NOT_TRUSTED, "certificate is not trusted")),
        None => (PARAM, "invalid trust object"),
    };
    if !error.is_null() {
        let err = foundation::error::create(OSSTATUS_ERROR_DOMAIN, i64::from(code), message, &[]);
        // SAFETY: writable, per the caller.
        unsafe { error.write(err as CFTypeRef) };
    }
    0
}

/// `OSStatus SecTrustSetNetworkFetchAllowed(SecTrustRef, Boolean)`.
///
/// Permission to fetch is not a requirement to fetch. Evaluation is local.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetNetworkFetchAllowed(trust: CFTypeRef, allow: u8) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(mut trust) = (unsafe { lock_trust(trust) }) else {
        return PARAM;
    };
    trust.network_fetch_allowed = allow != 0;
    trust.invalidate();
    SUCCESS
}

/// `CFDataRef SecTrustCopyExceptions(SecTrustRef)`.
///
/// Null: an exception is a serialised verdict that narrows what a certificate is
/// trusted for, and this runtime has none to hand out. A caller that gets null
/// keeps the strict evaluation it started with.
///
/// # Safety
///
/// None beyond being called as the C function it is.
pub unsafe extern "C" fn SecTrustCopyExceptions(_trust: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `Boolean SecTrustSetExceptions(SecTrustRef, CFDataRef)`.
///
/// False, because nothing was recorded: the exceptions a caller is trying to
/// apply would loosen the evaluation, and claiming they were applied while
/// evaluating strictly is a failure that would surface far from this call. False
/// sends the caller back to the verdict it can see.
///
/// # Safety
///
/// Neither argument is dereferenced.
pub unsafe extern "C" fn SecTrustSetExceptions(_trust: CFTypeRef, _exceptions: CFTypeRef) -> bool {
    false
}

/// `kSecTrustResultValue`, the key Apple's result dictionary uses.
const TRUST_RESULT_VALUE: &str = "TrustResultValue";
/// `kSecTrustCertificateChain`, the other key a caller reads.
const TRUST_CERTIFICATE_CHAIN: &str = "CertificateChain";

/// `CFDictionaryRef SecTrustCopyResult(SecTrustRef)`.
///
/// The two keys a caller reads: the verdict as a number, and the chain as an
/// array. Apple also reports evaluation and revocation dates, which this runtime
/// has no facts for and does not invent.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustCopyResult(trust: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    let Some(evaluation) = (unsafe { evaluation_of(trust) }) else {
        return std::ptr::null();
    };
    let key_result = cf_string(TRUST_RESULT_VALUE);
    let value_result = corefoundation::collections::new_number(
        corefoundation::collections::Number::Integer(i64::from(evaluation.result)),
    );
    let key_chain = cf_string(TRUST_CERTIFICATE_CHAIN);
    let value_chain = certificate_array(&evaluation.chain);
    let result = corefoundation::collections::new_dictionary(
        &[(key_result, value_result), (key_chain, value_chain)],
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for object in [key_result, value_result, key_chain, value_chain] {
        // SAFETY: objects this call made, and the dictionary took its own
        // references.
        unsafe { corefoundation::api::CFRelease(object) };
    }
    result
}

exports::exports! {
    functions {
        "SecCertificateCreateWithData" => SecCertificateCreateWithData,
        "SecCertificateCopyValues" => SecCertificateCopyValues,
        "SecCertificateCopyLongDescription" => SecCertificateCopyLongDescription,
        "SecTrustCopyPublicKey" => SecTrustCopyPublicKey,
        "SecPolicyGetTypeID" => SecPolicyGetTypeID,
        "SecPolicyCreateBasicX509" => SecPolicyCreateBasicX509,
        "SecPolicyCreateSSL" => SecPolicyCreateSSL,
        "SecTrustCreateWithCertificates" => SecTrustCreateWithCertificates,
        "SecTrustSetOptions" => SecTrustSetOptions,
        "SecTrustEvaluate" => SecTrustEvaluate,
        "SecRandomCopyBytes" => SecRandomCopyBytes,
        "SecTrustCopyAnchorCertificates" => SecTrustCopyAnchorCertificates,
        "SecTrustSettingsCopyCertificates" => SecTrustSettingsCopyCertificates,
        "SecTrustSettingsCopyTrustSettings" => SecTrustSettingsCopyTrustSettings,
        "SecPolicyCopyProperties" => SecPolicyCopyProperties,
        "SecCertificateCopyData" => SecCertificateCopyData,
        "SecCertificateGetData" => SecCertificateGetData,
        "SecCertificateGetTypeID" => SecCertificateGetTypeID,
        "SecCertificateCopyCommonName" => SecCertificateCopyCommonName,
        "SecCertificateCopySubjectSummary" => SecCertificateCopySubjectSummary,
        "SecCertificateCopyNormalizedIssuerSequence" => SecCertificateCopyNormalizedIssuerSequence,
        "SecCertificateCopyNormalizedIssuerContent" => SecCertificateCopyNormalizedIssuerContent,
        "SecCertificateCopySerialNumber" => SecCertificateCopySerialNumber,
        "SecCertificateCopySerialNumberData" => SecCertificateCopySerialNumberData,
        "SecCertificateCopyKey" => SecCertificateCopyKey,
        "SecCertificateCopyPublicKey" => SecCertificateCopyPublicKey,
        "SecCertificateAddToKeychain" => SecCertificateAddToKeychain,
        "SecTrustGetTypeID" => SecTrustGetTypeID,
        "SecTrustGetCertificateCount" => SecTrustGetCertificateCount,
        "SecTrustGetCertificateAtIndex" => SecTrustGetCertificateAtIndex,
        "SecTrustCopyCertificateChain" => SecTrustCopyCertificateChain,
        "SecTrustGetResult" => SecTrustGetResult,
        "SecTrustGetTrustResult" => SecTrustGetTrustResult,
        "SecTrustEvaluateWithError" => SecTrustEvaluateWithError,
        "SecTrustSetAnchorCertificates" => SecTrustSetAnchorCertificates,
        "SecTrustSetAnchorCertificatesOnly" => SecTrustSetAnchorCertificatesOnly,
        "SecTrustSetVerifyDate" => SecTrustSetVerifyDate,
        "SecTrustSetOCSPResponse" => SecTrustSetOCSPResponse,
        "SecTrustSetNetworkFetchAllowed" => SecTrustSetNetworkFetchAllowed,
        "SecTrustCopyExceptions" => SecTrustCopyExceptions,
        "SecTrustSetExceptions" => SecTrustSetExceptions,
        "SecTrustCopyResult" => SecTrustCopyResult,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

    #[test]
    fn decodes_multibyte_first_oid_subidentifier() {
        // 2.999.3: the first subidentifier is 40*2+999 = 1079, a base-128 value
        // that spans two bytes (0x88 0x37), followed by arc 3.
        assert_eq!(decode_oid(&[0x88, 0x37, 0x03]).as_deref(), Some("2.999.3"));
        // 1.2.840.113549, the RSA OID: 0x2a is a one-byte first subidentifier.
        assert_eq!(
            decode_oid(&[0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d]).as_deref(),
            Some("1.2.840.113549")
        );
    }

    #[test]
    fn decodes_universal_string_as_ucs4be() {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&0x41u32.to_be_bytes()); // 'A'
        bytes.extend_from_slice(&0x3a9u32.to_be_bytes()); // 'Ω'
        assert_eq!(decode_attr_string(ASN1_TAG_UNIVERSAL_STRING, &bytes), "AΩ");
    }

    #[test]
    fn decodes_utc_and_generalized_validity_times() {
        // UTCTime: two-digit year, 70 = 1970, 50 = 1950, 49 = 2049.
        assert_eq!(
            parse_asn1_time(ASN1_TAG_UTC_TIME, b"700101000000Z"),
            Some(0)
        );
        assert_eq!(
            parse_asn1_time(ASN1_TAG_UTC_TIME, b"500101000000Z"),
            Some(-631_152_000)
        );
        assert_eq!(
            parse_asn1_time(ASN1_TAG_UTC_TIME, b"200101000000Z"),
            Some(1_577_836_800)
        );
        assert_eq!(
            parse_asn1_time(ASN1_TAG_UTC_TIME, b"490101000000Z"),
            Some(2_493_072_000)
        );
        // GeneralizedTime: four-digit year; RFC 5280 forbids fractional seconds.
        assert_eq!(
            parse_asn1_time(ASN1_TAG_GENERALIZED_TIME, b"20500101000000Z"),
            Some(2_524_608_000)
        );
        assert_eq!(
            parse_asn1_time(ASN1_TAG_GENERALIZED_TIME, b"20500101000000.75Z"),
            None
        );
        // A local-time suffix is not UTC and must be refused.
        assert_eq!(
            parse_asn1_time(ASN1_TAG_UTC_TIME, b"700101000000+0100"),
            None
        );
    }

    #[test]
    fn rejects_out_of_range_and_malformed_validity_times() {
        use ASN1_TAG_GENERALIZED_TIME as GT;
        use ASN1_TAG_UTC_TIME as UT;
        // Month outside 1..=12.
        assert_eq!(parse_asn1_time(GT, b"20501301000000Z"), None);
        assert_eq!(parse_asn1_time(GT, b"20500001000000Z"), None);
        // 2023 is not a leap year: February 29 is invalid; 2024 is.
        assert_eq!(parse_asn1_time(UT, b"230229000000Z"), None);
        assert_eq!(parse_asn1_time(GT, b"20500229000000Z"), None);
        assert!(parse_asn1_time(GT, b"20240229000000Z").is_some());
        // Day beyond the month's length.
        assert_eq!(parse_asn1_time(GT, b"20500132000000Z"), None);
        assert_eq!(parse_asn1_time(GT, b"20500431000000Z"), None);
        // Time fields out of range.
        assert_eq!(parse_asn1_time(GT, b"20500101240000Z"), None);
        assert_eq!(parse_asn1_time(GT, b"20500101006000Z"), None);
        assert_eq!(parse_asn1_time(GT, b"20500101000060Z"), None);
        // A fractional or otherwise malformed suffix is not silently dropped.
        assert_eq!(parse_asn1_time(GT, b"20500101000000.junkZ"), None);
        assert_eq!(parse_asn1_time(GT, b"20500101000000.Z"), None);
    }

    /// Every anchor reads back as the bytes it was made from, through both
    /// spellings of the question.
    #[test]
    fn anchors_read_back_as_their_der() {
        let mut array: CFTypeRef = std::ptr::null();
        assert_eq!(
            unsafe { SecTrustCopyAnchorCertificates(&mut array) },
            SUCCESS
        );
        let count = unsafe { corefoundation::api::CFArrayGetCount(array) };
        if count == 0 {
            // A host with no CA bundle, which is a host and not a failure.
            return;
        }
        let first = unsafe { corefoundation::api::CFArrayGetValueAtIndex(array, 0) };
        let data = unsafe { SecCertificateCopyData(first) };
        let length = unsafe { corefoundation::api::CFDataGetLength(data) } as usize;
        let mut cssm = crate::cssm::Data::new(0, std::ptr::null_mut());
        assert_eq!(unsafe { SecCertificateGetData(first, &mut cssm) }, SUCCESS);
        assert_eq!(cssm.length, length);
        assert_eq!(host_anchors()[0].len(), length);
    }

    /// A certificate that chains to nothing: well formed, so it is accepted as a
    /// certificate, but evaluation must not call it trusted.
    #[test]
    fn a_self_signed_certificate_is_not_trusted() {
        objc::bootstrap();
        let der = self_signed();
        let data = data(&der);
        let mut trust = std::ptr::null();
        let mut verdict = 0;
        // SAFETY: objects this test made, and writable out-parameters.
        unsafe {
            let certificate = SecCertificateCreateWithData(std::ptr::null(), data);
            assert!(!certificate.is_null(), "a DER certificate is accepted");
            let policy = SecPolicyCreateBasicX509();
            assert_eq!(
                SecTrustCreateWithCertificates(certificate, policy, &mut trust),
                SUCCESS
            );
            assert_eq!(SecTrustSetOptions(trust, ALLOW_EXPIRED), SUCCESS);
            assert_eq!(SecTrustEvaluate(trust, &mut verdict), SUCCESS);
            assert_eq!(verdict, result::RECOVERABLE);
            for object in [trust, policy, certificate, data] {
                corefoundation::api::CFRelease(object);
            }
        }
    }

    /// An anchor the caller names vouches for what it issued, under the name it
    /// was issued for, and no longer once the system's own are restored.
    #[test]
    fn a_callers_anchor_vouches_only_for_the_name_it_issued() {
        objc::bootstrap();
        let root = data(include_bytes!("testdata/root.der"));
        // SAFETY: objects this test made, and a writable out-parameter.
        unsafe {
            let anchor = SecCertificateCreateWithData(std::ptr::null(), root);
            let verdict = |name: &str, anchor: CFTypeRef| {
                let leaf = include_bytes!("testdata/server.der").to_vec();
                let trust = for_server(vec![leaf, self_signed()], Some(name.to_owned()));
                assert_eq!(SecTrustSetAnchorCertificates(trust, anchor), SUCCESS);
                let mut verdict = 0;
                let mut chain = std::ptr::null();
                assert_eq!(
                    SecTrustGetResult(trust, &mut verdict, &mut chain, std::ptr::null_mut()),
                    SUCCESS
                );
                let count = SecTrustGetCertificateCount(trust);
                assert_eq!(corefoundation::api::CFArrayGetCount(chain), count);
                if verdict == result::UNSPECIFIED {
                    let last = corefoundation::api::CFArrayGetValueAtIndex(chain, count - 1);
                    assert_eq!(der_of(last), der_of(anchor));
                }
                corefoundation::api::CFRelease(chain);
                corefoundation::api::CFRelease(trust);
                (verdict, count)
            };
            assert_eq!(verdict("rosemary.test", anchor), (result::UNSPECIFIED, 2));
            assert_eq!(verdict("other.test", anchor).0, result::RECOVERABLE);
            assert_eq!(
                verdict("rosemary.test", std::ptr::null()),
                (result::RECOVERABLE, 2)
            );
            corefoundation::api::CFRelease(anchor);
            corefoundation::api::CFRelease(root);
        }
    }

    #[test]
    fn peer_trust_caches_a_describable_leaf_but_has_no_key_object() {
        objc::bootstrap();
        let trust = create_trust_from_chain(vec![self_signed()], Usage::Any, Vec::new());
        unsafe {
            let leaf = SecTrustGetCertificateAtIndex(trust, 0);
            assert!(!leaf.is_null());
            assert_eq!(leaf, SecTrustGetCertificateAtIndex(trust, 0));
            assert!(SecTrustCopyPublicKey(trust).is_null());
            assert!(SecTrustCopyPublicKey(leaf).is_null());
            let mut error = trust;
            let description = SecCertificateCopyLongDescription(std::ptr::null(), leaf, &mut error);
            assert!(error.is_null());
            let text = corefoundation::string::as_string(description).unwrap();
            let bytes = text.utf8();
            let text = std::str::from_utf8(&bytes).unwrap();
            assert!(text.contains("Subject: CN=rosetta3 test"));
            assert!(text.contains("Issuer: CN=rosetta3 test"));
            assert!(text.contains("Serial number: "));
            for object in [trust, std::ptr::null()] {
                error = trust;
                assert!(
                    SecCertificateCopyLongDescription(std::ptr::null(), object, &mut error)
                        .is_null()
                );
                assert!(error.is_null());
            }
            corefoundation::api::CFRelease(description);
            corefoundation::api::CFRelease(trust);
        }
    }

    #[test]
    fn certificate_values_report_issuer_and_subject_names() {
        objc::bootstrap();
        let der = self_signed();
        let data = data(&der);
        // SAFETY: live CoreFoundation objects this test made.
        unsafe {
            let certificate = SecCertificateCreateWithData(std::ptr::null(), data);
            assert!(!certificate.is_null());
            let mut err = std::ptr::null();
            let values = SecCertificateCopyValues(certificate, std::ptr::null(), &mut err);
            assert!(!values.is_null());
            assert!(err.is_null());
            for oid in [OID_X509_V1_ISSUER_NAME, OID_X509_V1_SUBJECT_NAME] {
                let key = cf_string(oid);
                let section = corefoundation::api::CFDictionaryGetValue(values, key);
                assert!(!section.is_null(), "missing {oid}");
                let val_key = cf_string(PROPERTY_KEY_VALUE);
                let rdns = corefoundation::api::CFDictionaryGetValue(section, val_key);
                assert!(!rdns.is_null());
                let count = corefoundation::api::CFArrayGetCount(rdns);
                assert!(count >= 1);
                let first = corefoundation::api::CFArrayGetValueAtIndex(rdns, 0);
                let cn = corefoundation::api::CFDictionaryGetValue(first, val_key);
                let text = corefoundation::string::as_string(cn).expect("CN string");
                assert_eq!(text.utf8(), b"rosetta3 test");
                corefoundation::api::CFRelease(key);
                corefoundation::api::CFRelease(val_key);
            }
            for obj in [values, certificate, data] {
                corefoundation::api::CFRelease(obj);
            }
        }
    }

    #[test]
    fn certificate_values_report_validity_dates() {
        objc::bootstrap();
        foundation::bootstrap();
        let pool = objc::arc::pool_push();
        let der = self_signed();
        let data = data(&der);
        // SAFETY: live CoreFoundation objects this test made.
        unsafe {
            let certificate = SecCertificateCreateWithData(std::ptr::null(), data);
            assert!(!certificate.is_null());
            let mut err = std::ptr::null();
            let values = SecCertificateCopyValues(certificate, std::ptr::null(), &mut err);
            assert!(!values.is_null());
            assert!(err.is_null());
            let mut bounds = [0f64; 2];
            for (index, oid) in [
                OID_X509_V1_VALIDITY_NOT_BEFORE,
                OID_X509_V1_VALIDITY_NOT_AFTER,
            ]
            .into_iter()
            .enumerate()
            {
                let key = cf_string(oid);
                let entry = corefoundation::api::CFDictionaryGetValue(values, key);
                assert!(!entry.is_null(), "missing {oid}");
                let type_key = cf_string(PROPERTY_KEY_TYPE);
                let kind = corefoundation::api::CFDictionaryGetValue(entry, type_key);
                assert_eq!(
                    corefoundation::string::as_string(kind)
                        .expect("type")
                        .utf8(),
                    b"date"
                );
                let val_key = cf_string(PROPERTY_KEY_VALUE);
                let date = corefoundation::api::CFDictionaryGetValue(entry, val_key);
                bounds[index] = foundation::timer::interval_since_1970(date as objc::object::Id)
                    .expect("a CFDate");
                corefoundation::api::CFRelease(key);
                corefoundation::api::CFRelease(type_key);
                corefoundation::api::CFRelease(val_key);
            }
            assert!(bounds[0] <= bounds[1], "notBefore must not follow notAfter");
            // Filtering by keys keeps only the requested entry.
            let only_before = cf_string(OID_X509_V1_VALIDITY_NOT_BEFORE);
            let filter = corefoundation::collections::new_array(
                &[only_before],
                corefoundation::callbacks::Policy::from_type_callbacks(),
                false,
            );
            let filtered = SecCertificateCopyValues(certificate, filter, std::ptr::null_mut());
            assert!(!filtered.is_null());
            let before_key = cf_string(OID_X509_V1_VALIDITY_NOT_BEFORE);
            let after_key = cf_string(OID_X509_V1_VALIDITY_NOT_AFTER);
            assert!(!corefoundation::api::CFDictionaryGetValue(filtered, before_key).is_null());
            assert!(corefoundation::api::CFDictionaryGetValue(filtered, after_key).is_null());
            for obj in [
                before_key,
                after_key,
                only_before,
                filter,
                filtered,
                values,
                certificate,
                data,
            ] {
                corefoundation::api::CFRelease(obj);
            }
        }
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn bytes_that_are_not_a_certificate_make_no_certificate() {
        objc::bootstrap();
        let data = data(b"not a certificate");
        // SAFETY: a `CFData` this test made.
        unsafe {
            assert!(SecCertificateCreateWithData(std::ptr::null(), data).is_null());
            corefoundation::api::CFRelease(data);
        }
    }

    #[test]
    fn random_bytes_fill_the_buffer() {
        let mut buffer = [0u8; 64];
        // SAFETY: a writable buffer of the stated length.
        assert_eq!(
            unsafe { SecRandomCopyBytes(std::ptr::null(), buffer.len(), buffer.as_mut_ptr()) },
            0
        );
        assert!(buffer.iter().any(|&b| b != 0));
    }

    #[test]
    fn subject_summary_extracts_common_name() {
        foundation::bootstrap();
        let raw = data(&self_signed());
        // SAFETY: objects made by this test.
        unsafe {
            let cert = SecCertificateCreateWithData(std::ptr::null(), raw);
            let summary = SecCertificateCopySubjectSummary(cert);
            assert!(!summary.is_null());
            let text = corefoundation::string::as_string(summary)
                .expect("CFString")
                .utf8();
            assert_eq!(String::from_utf8(text).unwrap(), "rosetta3 test");
            assert!(SecCertificateCopySubjectSummary(std::ptr::null()).is_null());
            for obj in [summary, cert, raw] {
                corefoundation::api::CFRelease(obj);
            }
        }
    }

    // 2027-01-15 UTC, within the 90-day test leaf's validity period.
    const SSL_TEST_TIME: f64 = 1_800_000_000.0;

    fn with_ssl_trust(policies: &[(bool, &str)], check: impl FnOnce(OSStatus, CFTypeRef)) {
        foundation::bootstrap();
        let root_data = data(include_bytes!("testdata/ssl-root.der"));
        let leaf_data = data(include_bytes!("testdata/ssl-server.der"));
        // SAFETY: live test objects and a writable trust output.
        unsafe {
            let root = SecCertificateCreateWithData(std::ptr::null(), root_data);
            let leaf = SecCertificateCreateWithData(std::ptr::null(), leaf_data);
            let policies: Vec<_> = policies
                .iter()
                .map(|&(server, name)| {
                    let host = corefoundation::string::from_bytes(name.as_bytes(), false);
                    let policy = SecPolicyCreateSSL(server.into(), host);
                    corefoundation::api::CFRelease(host);
                    policy
                })
                .collect();
            let array = corefoundation::collections::new_array(
                &policies,
                corefoundation::callbacks::Policy::from_type_callbacks(),
                false,
            );
            let mut trust = std::ptr::null();
            let status = SecTrustCreateWithCertificates(leaf, array, &mut trust);
            if status == SUCCESS {
                assert_eq!(SecTrustSetAnchorCertificates(trust, root), SUCCESS);
                let date = foundation::timer::date_since_1970(SSL_TEST_TIME) as CFTypeRef;
                assert_eq!(SecTrustSetVerifyDate(trust, date), SUCCESS);
            }
            check(status, trust);
            if !trust.is_null() {
                corefoundation::api::CFRelease(trust);
            }
            for obj in policies
                .into_iter()
                .chain([array, root, leaf, root_data, leaf_data])
            {
                corefoundation::api::CFRelease(obj);
            }
        }
    }

    const SERVER: (bool, &str) = (true, "rosemary.test");

    /// A non-null hostname that fails UTF-8 decoding must be refused, not
    /// turned into a policy with hostname verification switched off.
    #[test]
    fn a_malformed_ssl_hostname_never_yields_an_unchecked_policy() {
        objc::bootstrap();
        let malformed = corefoundation::string::from_bytes(&[0xff, 0xfe], false);
        let valid = corefoundation::string::from_bytes(b"rosemary.test", false);
        // SAFETY: strings this test made, and a null policy is allowed.
        unsafe {
            assert!(SecPolicyCreateSSL(1, malformed).is_null());
            let checked = SecPolicyCreateSSL(1, valid);
            assert!(!checked.is_null());
            assert!(matches!(
                payload(checked),
                Some(Payload::Ssl {
                    hostname: Some(_),
                    ..
                })
            ));
            let unchecked = SecPolicyCreateSSL(1, std::ptr::null());
            assert!(matches!(
                payload(unchecked),
                Some(Payload::Ssl { hostname: None, .. })
            ));
            corefoundation::api::CFRelease(unchecked);
            corefoundation::api::CFRelease(checked);
            corefoundation::api::CFRelease(valid);
            corefoundation::api::CFRelease(malformed);
        }
    }

    #[test]
    fn every_ssl_hostname_must_match_in_either_order() {
        let wrong = (true, "other.test");
        for policies in [[wrong, SERVER], [SERVER, wrong]] {
            with_ssl_trust(&policies, |status, trust| {
                assert_eq!(status, SUCCESS);
                let mut error = std::ptr::null();
                // SAFETY: the helper owns the trust for this call.
                unsafe {
                    assert_eq!(SecTrustEvaluateWithError(trust, &mut error), 0);
                    assert!(!error.is_null());
                    corefoundation::api::CFRelease(error);
                }
            });
        }
    }

    #[test]
    fn mixed_ssl_purposes_are_not_silently_reduced_to_one() {
        let client = (false, "rosemary.test");
        for policies in [[client, SERVER], [SERVER, client]] {
            with_ssl_trust(&policies, |status, _| assert_eq!(status, UNIMPLEMENTED));
        }
    }

    #[test]
    fn unsupported_ocsp_responses_are_rejected() {
        with_ssl_trust(&[SERVER], |status, trust| {
            assert_eq!(status, SUCCESS);
            let response = data(b"response");
            // SAFETY: the helper owns the trust and the test owns the data.
            unsafe {
                assert_eq!(SecTrustSetOCSPResponse(trust, response), UNIMPLEMENTED);
                assert_eq!(SecTrustSetOCSPResponse(trust, std::ptr::null()), SUCCESS);
                corefoundation::api::CFRelease(response);
            }
        });
    }

    #[test]
    fn ssl_evaluation_uses_the_selected_date() {
        with_ssl_trust(&[SERVER], |status, trust| {
            assert_eq!(status, SUCCESS);
            let mut error = std::ptr::dangling();
            // SAFETY: live objects and a writable error output.
            unsafe {
                assert_eq!(SecTrustEvaluateWithError(trust, &mut error), 1);
                assert!(error.is_null());
                let root = SecTrustGetCertificateAtIndex(trust, 1);
                assert!(!root.is_null());
                let ancient = foundation::timer::date_since_1970(86_400.0) as CFTypeRef;
                assert_eq!(SecTrustSetVerifyDate(trust, ancient), SUCCESS);
                assert_eq!(SecTrustGetCertificateCount(trust), 1);
                assert!(der_of(root).is_some());
                assert_eq!(SecTrustEvaluateWithError(trust, &mut error), 0);
                assert!(!error.is_null());
                corefoundation::api::CFRelease(error);
                assert_eq!(SecTrustSetVerifyDate(trust, std::ptr::null()), SUCCESS);
                assert!(lock_trust(trust).unwrap().verify_time.is_none());
            }
        });
    }

    /// A self-signed P-256 certificate, `CN=rosemary test`, valid for a century
    /// from its making so the test does not expire.
    fn self_signed() -> Vec<u8> {
        include_bytes!("testdata/self_signed.der").to_vec()
    }

    fn data(bytes: &[u8]) -> CFTypeRef {
        // SAFETY: a live slice of the stated length.
        unsafe {
            corefoundation::api::CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as _)
        }
    }

    #[test]
    fn evaluation_keeps_its_anchors_during_concurrent_replacement() {
        objc::bootstrap();
        let anchors = certificate_array(&[self_signed()]);
        let mut trust = std::ptr::null();
        // SAFETY: the array and trust outlive both scoped workers.
        unsafe {
            assert_eq!(
                SecTrustCreateWithCertificates(anchors, std::ptr::null(), &mut trust),
                SUCCESS
            );
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, 1), SUCCESS);
            let handle = trust as usize;
            let array = anchors as usize;
            let start = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    start.wait();
                    for _ in 0..64 {
                        for roots in [array as CFTypeRef, std::ptr::null()] {
                            assert_eq!(
                                SecTrustSetAnchorCertificates(handle as CFTypeRef, roots),
                                SUCCESS
                            );
                        }
                    }
                });
                start.wait();
                for _ in 0..64 {
                    let mut verdict = 0;
                    assert_eq!(SecTrustEvaluate(trust, &mut verdict), SUCCESS);
                    assert!(matches!(verdict, result::UNSPECIFIED | result::RECOVERABLE));
                }
            });
            let mut verdict = 0;
            assert_eq!(SecTrustEvaluate(trust, &mut verdict), SUCCESS);
            assert_eq!(verdict, result::RECOVERABLE);
            corefoundation::api::CFRelease(trust);
            corefoundation::api::CFRelease(anchors);
        }
    }

    /// Concurrent read-only access to one trust must not take several exclusive
    /// borrows of its payload: every reader goes through a shared view.
    #[test]
    fn concurrent_reads_of_one_trust_agree() {
        objc::bootstrap();
        let der = self_signed();
        let data = data(&der);
        let mut trust: CFTypeRef = std::ptr::null();
        // SAFETY: objects this test made; the trust outlives the reader threads.
        unsafe {
            let certificate = SecCertificateCreateWithData(std::ptr::null(), data);
            assert!(!certificate.is_null());
            let policy = SecPolicyCreateBasicX509();
            assert_eq!(
                SecTrustCreateWithCertificates(certificate, policy, &mut trust),
                SUCCESS
            );
            let handle = trust as usize;
            std::thread::scope(|scope| {
                for _ in 0..8 {
                    scope.spawn(move || {
                        let trust = handle as CFTypeRef;
                        for _ in 0..64 {
                            assert_eq!(SecTrustGetCertificateCount(trust), 1);
                            let leaf = SecTrustGetCertificateAtIndex(trust, 0);
                            assert!(!leaf.is_null());
                        }
                    });
                }
            });
            let chain = SecTrustCopyCertificateChain(trust);
            assert!(!chain.is_null());
            assert_eq!(corefoundation::api::CFArrayGetCount(chain), 1);
            corefoundation::api::CFRelease(chain);
            for object in [trust, policy, certificate, data] {
                corefoundation::api::CFRelease(object);
            }
        }
    }

    /// One DER TLV, with the minimal length encoding DER requires.
    fn tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        let len = body.len();
        if len < 0x80 {
            out.push(len as u8);
        } else {
            let bytes = len.to_be_bytes();
            let start = bytes.iter().position(|&byte| byte != 0).unwrap();
            out.push(0x80 | (bytes.len() - start) as u8);
            out.extend_from_slice(&bytes[start..]);
        }
        out.extend_from_slice(body);
        out
    }

    fn seq(parts: &[&[u8]]) -> Vec<u8> {
        tlv(0x30, &parts.concat())
    }

    /// One extension: its OID, and its DER body in an OCTET STRING.
    fn extension(oid: &[u8], body: &[u8]) -> Vec<u8> {
        let inner = tlv(0x04, body);
        seq(&[oid, &inner])
    }

    /// `id-kp-serverAuth` and `id-kp-clientAuth`.
    const EKU_SERVER_AUTH: &[u8] = &[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];
    const EKU_CLIENT_AUTH: &[u8] = &[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x02];

    /// A self-signed P-256 certificate for `dns_name` with one extended key usage.
    fn cert_with_eku(dns_name: &str, eku: &[u8]) -> Vec<u8> {
        cert_with_eku_and_validity(dns_name, eku, b"240101000000Z", b"490101000000Z")
    }

    fn cert_with_eku_and_validity(
        dns_name: &str,
        eku: &[u8],
        not_before: &[u8],
        not_after: &[u8],
    ) -> Vec<u8> {
        let key = test_key();
        let subject = (dns_name, &key);
        signed_cert(
            subject,
            subject,
            1,
            not_before,
            not_after,
            &leaf_extensions(dns_name, eku),
        )
    }

    fn test_key() -> EcdsaKeyPair {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap()
    }

    fn common_name(name: &str) -> Vec<u8> {
        // OID 2.5.4.3 (commonName), as a one-entry RDN.
        let cn = tlv(0x0c, name.as_bytes());
        let atv = seq(&[&[0x06, 0x03, 0x55, 0x04, 0x03], &cn]);
        seq(&[&tlv(0x31, &atv)])
    }

    fn signed_cert(
        (subject, key): (&str, &EcdsaKeyPair),
        (issuer, signer): (&str, &EcdsaKeyPair),
        serial: u8,
        not_before: &[u8],
        not_after: &[u8],
        extensions: &[u8],
    ) -> Vec<u8> {
        // OID 1.2.840.10045.4.3.2 (ecdsa-with-SHA256).
        let sig_alg = seq(&[&[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]]);
        let validity = seq(&[
            &tlv(ASN1_TAG_UTC_TIME, not_before),
            &tlv(ASN1_TAG_UTC_TIME, not_after),
        ]);
        // OID 1.2.840.10045.2.1 (ecPublicKey) over 1.2.840.10045.3.1.7.
        let ec_alg = seq(&[
            &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01],
            &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        ]);
        let mut point = vec![0x00];
        point.extend_from_slice(key.public_key().as_ref());
        let spki = seq(&[&ec_alg, &tlv(0x03, &point)]);
        let tbs = seq(&[
            &tlv(0xa0, &[0x02, 0x01, 0x02]),
            &tlv(ASN1_TAG_INTEGER, &[serial]),
            &sig_alg,
            &common_name(issuer),
            &validity,
            &common_name(subject),
            &spki,
            &tlv(0xa3, extensions),
        ]);
        let mut signature = vec![0x00];
        signature.extend_from_slice(signer.sign(&SystemRandom::new(), &tbs).unwrap().as_ref());
        seq(&[&tbs, &sig_alg, &tlv(0x03, &signature)])
    }

    fn leaf_extensions(dns_name: &str, eku: &[u8]) -> Vec<u8> {
        // OID 2.5.29.37 (extKeyUsage) and 2.5.29.17
        // (subjectAltName), with the name as a [2] IMPLICIT dNSName.
        let eku_body = seq(&[eku]);
        let eku_ext = extension(&[0x06, 0x03, 0x55, 0x1d, 0x25], &eku_body);
        let san_name = tlv(0x82, dns_name.as_bytes());
        let san_body = seq(&[&san_name]);
        let san_ext = extension(&[0x06, 0x03, 0x55, 0x1d, 0x11], &san_body);
        seq(&[&eku_ext, &san_ext])
    }

    fn test_root(key: &EcdsaKeyPair, serial: u8, not_after: &[u8]) -> Vec<u8> {
        test_root_with_validity(key, serial, b"000101000000Z", not_after)
    }

    fn test_root_with_validity(
        key: &EcdsaKeyPair,
        serial: u8,
        not_before: &[u8],
        not_after: &[u8],
    ) -> Vec<u8> {
        let root = ("Test CA", key);
        // Critical basicConstraints (2.5.29.19) with cA = TRUE.
        let der_true = [0x01, 0x01, 0xff];
        let constraints = seq(&[
            &[0x06, 0x03, 0x55, 0x1d, 0x13],
            &der_true,
            &tlv(0x04, &seq(&[&der_true])),
        ]);
        signed_cert(
            root,
            root,
            serial,
            not_before,
            not_after,
            &seq(&[&constraints]),
        )
    }

    fn valid_leaf(root_key: &EcdsaKeyPair) -> Vec<u8> {
        let name = "example.test";
        signed_cert(
            (name, &test_key()),
            ("Test CA", root_key),
            3,
            b"240101000000Z",
            b"490101000000Z",
            &leaf_extensions(name, EKU_SERVER_AUTH),
        )
    }

    /// Basic constraints with cA = TRUE, as any CA certificate needs.
    fn ca_constraints() -> Vec<u8> {
        let der_true = [0x01, 0x01, 0xff];
        seq(&[
            &[0x06, 0x03, 0x55, 0x1d, 0x13],
            &der_true,
            &tlv(0x04, &seq(&[&der_true])),
        ])
    }

    /// An intermediate CA `name` for `key`, signed by `issuer`.
    fn intermediate(
        name: &str,
        key: &EcdsaKeyPair,
        issuer: &str,
        signer: &EcdsaKeyPair,
        serial: u8,
    ) -> Vec<u8> {
        signed_cert(
            (name, key),
            (issuer, signer),
            serial,
            b"240101000000Z",
            b"490101000000Z",
            &seq(&[&ca_constraints()]),
        )
    }

    /// A self-signed CA named `name`, with the given validity.
    fn named_root(
        name: &str,
        key: &EcdsaKeyPair,
        serial: u8,
        not_before: &[u8],
        not_after: &[u8],
    ) -> Vec<u8> {
        signed_cert(
            (name, key),
            (name, key),
            serial,
            not_before,
            not_after,
            &seq(&[&ca_constraints()]),
        )
    }

    /// A critical extension: an OID, a critical BOOLEAN, and its DER body.
    fn critical_extension(oid: &[u8], body: &[u8]) -> Vec<u8> {
        let critical = [0x01, 0x01, 0xff];
        let inner = tlv(0x04, body);
        seq(&[oid, &critical, &inner])
    }

    /// A self-signed CA whose nameConstraints permit only the given DNS subtree.
    fn named_root_with_name_constraints(
        name: &str,
        key: &EcdsaKeyPair,
        serial: u8,
        permitted_dns: &str,
    ) -> Vec<u8> {
        let base = tlv(0x82, permitted_dns.as_bytes());
        let subtree = seq(&[&base]);
        // NameConstraints ::= SEQUENCE { permittedSubtrees [0] GeneralSubtrees },
        // implicitly tagged, so [0] replaces the GeneralSubtrees SEQUENCE tag.
        let name_constraints = seq(&[&tlv(0xa0, &subtree)]);
        // OID 2.5.29.30 (nameConstraints), critical as RFC 5280 asks.
        let nc = critical_extension(&[0x06, 0x03, 0x55, 0x1d, 0x1e], &name_constraints);
        signed_cert(
            (name, key),
            (name, key),
            serial,
            b"240101000000Z",
            b"490101000000Z",
            &seq(&[&ca_constraints(), &nc]),
        )
    }

    /// A certificate whose subject and SubjectPublicKeyInfo match `anchor`, so
    /// `is_anchor` accepts it, with the given validity. Its signature is a real
    /// ECDSA one over a key unrelated to the embedded SPKI; anchor extraction
    /// never verifies it, it only reads the two fields back out.
    fn cert_for_anchor(anchor: &TrustAnchor<'_>, not_before: &[u8], not_after: &[u8]) -> Vec<u8> {
        let sig_alg = seq(&[&[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]]);
        let validity = seq(&[
            &tlv(ASN1_TAG_UTC_TIME, not_before),
            &tlv(ASN1_TAG_UTC_TIME, not_after),
        ]);
        let version = tlv(0xa0, &[0x02, 0x01, 0x02]);
        let serial = tlv(ASN1_TAG_INTEGER, &[1]);
        let extensions = tlv(0xa3, &seq(&[&ca_constraints()]));
        let subject = tlv(0x30, &anchor.subject);
        let spki = tlv(0x30, &anchor.subject_public_key_info);
        let tbs_parts: [&[u8]; 8] = [
            &version,
            &serial,
            &sig_alg,
            &subject,
            &validity,
            &subject,
            &spki,
            &extensions,
        ];
        let tbs = seq(&tbs_parts);
        let mut signature = vec![0x00];
        signature.extend_from_slice(
            test_key()
                .sign(&SystemRandom::new(), &tbs)
                .unwrap()
                .as_ref(),
        );
        seq(&[&tbs, &sig_alg, &tlv(0x03, &signature)])
    }

    #[test]
    fn expired_root_requires_an_expiration_exception() {
        let key = test_key();
        let anchors = [test_root(&key, 1, b"250101000000Z")];
        let chain = [valid_leaf(&key)];
        let verdict =
            |options| evaluate(&chain, options, Usage::Any, [], Some(&anchors), false, None).result;
        assert_eq!(verdict(0), result::RECOVERABLE);
        assert_eq!(verdict(ALLOW_EXPIRED_ROOT), result::UNSPECIFIED);
        assert_eq!(verdict(ALLOW_EXPIRED), result::UNSPECIFIED);
    }

    #[test]
    fn renewed_root_with_the_same_key_supersedes_an_expired_root() {
        let key = test_key();
        let anchors = [
            test_root(&key, 1, b"250101000000Z"),
            test_root(&key, 2, b"490101000000Z"),
        ];
        let evaluation = evaluate(
            &[valid_leaf(&key)],
            0,
            Usage::Any,
            [],
            Some(&anchors),
            false,
            None,
        );
        assert_eq!(evaluation.result, result::UNSPECIFIED);
        assert_eq!(evaluation.chain.last(), Some(&anchors[1]));
    }

    #[test]
    fn renewed_root_still_wins_over_an_expired_root_under_an_expiration_exception() {
        let key = test_key();
        let anchors = [
            test_root(&key, 1, b"250101000000Z"),
            test_root(&key, 2, b"490101000000Z"),
        ];
        let evaluation = evaluate(
            &[valid_leaf(&key)],
            ALLOW_EXPIRED_ROOT,
            Usage::Any,
            [],
            Some(&anchors),
            false,
            None,
        );
        assert_eq!(evaluation.result, result::UNSPECIFIED);
        assert_eq!(evaluation.chain.last(), Some(&anchors[1]));
    }

    #[test]
    fn a_future_root_is_rejected_even_under_an_expiration_exception() {
        let key = test_key();
        // notBefore 2040 is far ahead of now; the expiry exceptions only waive notAfter.
        let anchors = [test_root_with_validity(
            &key,
            1,
            b"400101000000Z",
            b"490101000000Z",
        )];
        let chain = [valid_leaf(&key)];
        for options in [ALLOW_EXPIRED_ROOT, ALLOW_EXPIRED] {
            let verdict =
                evaluate(&chain, options, Usage::Any, [], Some(&anchors), false, None).result;
            assert_eq!(verdict, result::RECOVERABLE, "options {options:#x}");
        }
    }

    /// A basic X.509 trust for `der`, pinned to `der` as its only anchor.
    fn pinned_basic_trust(der: &[u8]) -> CFTypeRef {
        let data = data(der);
        // SAFETY: objects this test made, plus writable out-parameters.
        unsafe {
            let certificate = SecCertificateCreateWithData(std::ptr::null(), data);
            assert!(!certificate.is_null(), "a DER certificate is accepted");
            let policy = SecPolicyCreateBasicX509();
            let mut trust = std::ptr::null();
            assert_eq!(
                SecTrustCreateWithCertificates(certificate, policy, &mut trust),
                SUCCESS
            );
            let anchors = certificate_array(&[der.to_vec()]);
            assert_eq!(SecTrustSetAnchorCertificates(trust, anchors), SUCCESS);
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, 1), SUCCESS);
            for object in [anchors, policy, certificate, data] {
                corefoundation::api::CFRelease(object);
            }
            trust
        }
    }

    /// A peer TLS trust for `der` and `server_name`, pinned the same way.
    fn pinned_peer_trust(der: &[u8], server_name: &str) -> CFTypeRef {
        let trust = for_server(vec![der.to_vec()], Some(server_name.to_owned()));
        assert!(!trust.is_null());
        let anchors = certificate_array(&[der.to_vec()]);
        // SAFETY: objects this test made.
        unsafe {
            assert_eq!(SecTrustSetAnchorCertificates(trust, anchors), SUCCESS);
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, 1), SUCCESS);
            corefoundation::api::CFRelease(anchors);
        }
        trust
    }

    fn verdict(trust: CFTypeRef) -> u32 {
        let mut verdict = 0;
        // SAFETY: an object this test made, and a writable out-parameter.
        unsafe { assert_eq!(SecTrustEvaluate(trust, &mut verdict), SUCCESS) };
        verdict
    }

    #[test]
    fn only_allow_expired_accepts_an_expired_leaf() {
        objc::bootstrap();
        let der = cert_with_eku_and_validity(
            "example.test",
            EKU_SERVER_AUTH,
            b"000101000000Z",
            b"010101000000Z",
        );
        let trust = pinned_basic_trust(&der);
        // SAFETY: an object this test made.
        unsafe {
            assert_eq!(SecTrustSetOptions(trust, ALLOW_EXPIRED_ROOT), SUCCESS);
            assert_eq!(verdict(trust), result::RECOVERABLE);
            assert_eq!(SecTrustSetOptions(trust, ALLOW_EXPIRED), SUCCESS);
            assert_eq!(verdict(trust), result::UNSPECIFIED);
            corefoundation::api::CFRelease(trust);
        }
    }

    #[test]
    fn a_pinned_self_signed_leaf_appears_once_in_the_chain() {
        objc::bootstrap();
        let der = cert_with_eku("example.test", EKU_SERVER_AUTH);
        let trust = pinned_basic_trust(&der);
        assert_eq!(verdict(trust), result::UNSPECIFIED);
        // SAFETY: objects this test made.
        unsafe {
            assert_eq!(SecTrustGetCertificateCount(trust), 1);
            let chain = SecTrustCopyCertificateChain(trust);
            assert_eq!(corefoundation::api::CFArrayGetCount(chain), 1);
            let leaf = corefoundation::api::CFArrayGetValueAtIndex(chain, 0);
            assert_eq!(der_of(leaf), Some(der.as_slice()));
            corefoundation::api::CFRelease(chain);
            corefoundation::api::CFRelease(trust);
        }
    }

    /// A client-only certificate is still a valid X.509 certificate, but it
    /// cannot serve TLS: peer trust has to require server authentication.
    #[test]
    fn peer_trust_requires_server_auth_eku() {
        objc::bootstrap();
        let der = cert_with_eku("example.test", EKU_CLIENT_AUTH);
        let basic = pinned_basic_trust(&der);
        let peer = pinned_peer_trust(&der, "example.test");
        assert_eq!(verdict(basic), result::UNSPECIFIED);
        assert_eq!(verdict(peer), result::RECOVERABLE);
        // SAFETY: objects this test made.
        unsafe {
            corefoundation::api::CFRelease(basic);
            corefoundation::api::CFRelease(peer);
        }
    }

    /// The same chain is trusted for the name the certificate was issued for,
    /// and refused for any other.
    #[test]
    fn peer_trust_checks_the_subject_name() {
        objc::bootstrap();
        let der = cert_with_eku("example.test", EKU_SERVER_AUTH);
        let matching = pinned_peer_trust(&der, "example.test");
        let wrong = pinned_peer_trust(&der, "wrong.test");
        assert_eq!(verdict(matching), result::UNSPECIFIED);
        assert_eq!(verdict(wrong), result::RECOVERABLE);
        // SAFETY: objects this test made.
        unsafe {
            corefoundation::api::CFRelease(matching);
            corefoundation::api::CFRelease(wrong);
        }
    }

    /// An expired root listed before a valid one must not hide the valid chain:
    /// WebPKI stops at whichever anchor it reaches, so root validity has to gate
    /// path selection. Root A is expired but also cross-signed by valid root B,
    /// so the leaf-to-intermediate chain can reach either; default options must
    /// select root B.
    #[test]
    fn alternate_valid_root_beats_an_expired_root_listed_first() {
        let root_a = test_key();
        let root_b = test_key();
        let inter = test_key();
        let expired_root = named_root("Root A", &root_a, 1, b"000101000000Z", b"250101000000Z");
        let valid_root = named_root("Root B", &root_b, 2, b"000101000000Z", b"490101000000Z");
        // Leaf -> intermediate -> (cross-signed) root A -> root B.
        let inter_cert = intermediate("Inter", &inter, "Root A", &root_a, 3);
        let cross_signed_root_a = intermediate("Root A", &root_a, "Root B", &root_b, 4);
        let leaf = signed_cert(
            ("example.test", &test_key()),
            ("Inter", &inter),
            5,
            b"240101000000Z",
            b"490101000000Z",
            &leaf_extensions("example.test", EKU_SERVER_AUTH),
        );
        // Expired root A is listed first; default options must still pick valid B.
        let anchors = [expired_root, valid_root.clone()];
        let chain = [leaf, inter_cert, cross_signed_root_a];
        let evaluation = evaluate(&chain, 0, Usage::Any, [], Some(&anchors), false, None);
        assert_eq!(evaluation.result, result::UNSPECIFIED);
        assert_eq!(evaluation.chain.last(), Some(&valid_root));
    }

    /// With the system's roots counted, an expired caller root that matches a
    /// root must still not hide a valid alternate: built-in roots whose copies
    /// cannot vouch for the path are filtered out, and root B is selected.
    #[test]
    fn system_anchors_do_not_pin_selection_to_an_expired_root() {
        let root_a = test_key();
        let root_b = test_key();
        let inter = test_key();
        let expired_root = named_root("Root A", &root_a, 1, b"000101000000Z", b"250101000000Z");
        let valid_root = named_root("Root B", &root_b, 2, b"000101000000Z", b"490101000000Z");
        let inter_cert = intermediate("Inter", &inter, "Root A", &root_a, 3);
        let cross_signed_root_a = intermediate("Root A", &root_a, "Root B", &root_b, 4);
        let leaf = signed_cert(
            ("example.test", &test_key()),
            ("Inter", &inter),
            5,
            b"240101000000Z",
            b"490101000000Z",
            &leaf_extensions("example.test", EKU_SERVER_AUTH),
        );
        let anchors = [expired_root, valid_root.clone()];
        let chain = [leaf, inter_cert, cross_signed_root_a];
        let evaluation = evaluate(&chain, 0, Usage::Any, [], Some(&anchors), true, None);
        assert_eq!(evaluation.result, result::UNSPECIFIED);
        assert_eq!(evaluation.chain.last(), Some(&valid_root));
    }

    /// A built-in root is kept only when no matching DER exists, or a matching
    /// DER is valid for the pass: no live internet roots are needed, since the
    /// synthetic DER reuses the real anchor's subject and SPKI.
    #[test]
    fn builtin_root_is_filtered_by_matching_der_validity() {
        let anchor = webpki_roots::TLS_SERVER_ROOTS
            .iter()
            .find(|anchor| anchor.name_constraints.is_none())
            .expect("a built-in root without name constraints");
        let now = UnixTime::now();
        // An expired DER carrying the built-in root's subject and SPKI matches it.
        let expired = cert_for_anchor(anchor, b"000101000000Z", b"250101000000Z");
        assert!(is_anchor(&expired, anchor));
        // Pass 1 drops the built-in root when only an expired copy matches...
        assert!(!builtin_root_allowed(
            anchor,
            std::slice::from_ref(&expired),
            now,
            false,
        ));
        // ...but keeps it when nothing matches, since only a DER carries dates.
        assert!(builtin_root_allowed(anchor, &[], now, false));
        // A currently valid copy keeps it in Pass 1; an expired one that has
        // started is enough for Pass 2's predicate.
        let valid = cert_for_anchor(anchor, b"000101000000Z", b"490101000000Z");
        assert!(is_anchor(&valid, anchor));
        assert!(builtin_root_allowed(
            anchor,
            std::slice::from_ref(&valid),
            now,
            false,
        ));
        assert!(builtin_root_allowed(
            anchor,
            std::slice::from_ref(&expired),
            now,
            true,
        ));
    }

    /// `is_anchor` must distinguish roots by nameConstraints, not merely by
    /// subject and key: two same-key roots otherwise alias to the first one.
    #[test]
    fn is_anchor_matches_name_constraints() {
        let key = test_key();
        let wrong = named_root_with_name_constraints("Test CA", &key, 1, "wrong.test");
        let right = named_root_with_name_constraints("Test CA", &key, 2, "example.test");
        let right_der = CertificateDer::from(right.as_slice());
        let right_anchor = webpki::anchor_from_trusted_cert(&right_der).unwrap();
        assert!(is_anchor(&right, &right_anchor));
        assert!(!is_anchor(&wrong, &right_anchor));
    }

    /// Two roots share a subject and key but constrain different DNS subtrees;
    /// the reported chain root must be the root whose name constraints admitted
    /// the leaf, not merely the first root with that subject and key.
    #[test]
    fn name_constraints_select_the_reported_root() {
        let key = test_key();
        let wrong = named_root_with_name_constraints("Test CA", &key, 1, "wrong.test");
        let right = named_root_with_name_constraints("Test CA", &key, 2, "example.test");
        let anchors = [wrong, right.clone()];
        let evaluation = evaluate(
            &[valid_leaf(&key)],
            0,
            Usage::Server,
            ["example.test"],
            Some(&anchors),
            false,
            None,
        );
        assert_eq!(evaluation.result, result::UNSPECIFIED);
        assert_eq!(evaluation.chain.last(), Some(&right));
    }

    /// A root borrowed from the evaluated path stays readable after the path is
    /// re-evaluated against a different root and the borrowed one disappears.
    #[test]
    fn a_borrowed_root_survives_its_removal_from_the_evaluated_path() {
        objc::bootstrap();
        let key = test_key();
        let root_a = test_root(&key, 1, b"490101000000Z");
        let root_b = test_root(&key, 2, b"490101000000Z");
        let leaf = valid_leaf(&key);
        let trust = create_trust_from_chain(vec![leaf], Usage::Any, Vec::new());
        assert!(!trust.is_null());
        // SAFETY: objects this test made.
        unsafe {
            let anchors_a = certificate_array(std::slice::from_ref(&root_a));
            assert_eq!(SecTrustSetAnchorCertificates(trust, anchors_a), SUCCESS);
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, 1), SUCCESS);
            corefoundation::api::CFRelease(anchors_a);

            // Against root A the evaluated path is leaf then root A.
            let count = SecTrustGetCertificateCount(trust);
            assert_eq!(count, 2);
            let borrowed = SecTrustGetCertificateAtIndex(trust, count - 1);
            assert!(!borrowed.is_null());
            assert_eq!(der_of(borrowed), Some(root_a.as_slice()));

            // Repin to root B so root A disappears from the evaluated path.
            let anchors_b = certificate_array(std::slice::from_ref(&root_b));
            assert_eq!(SecTrustSetAnchorCertificates(trust, anchors_b), SUCCESS);
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, 1), SUCCESS);
            corefoundation::api::CFRelease(anchors_b);
            let count = SecTrustGetCertificateCount(trust);
            assert_eq!(count, 2);
            assert_eq!(
                der_of(SecTrustGetCertificateAtIndex(trust, count - 1)),
                Some(root_b.as_slice())
            );

            // The previously borrowed root A handle still reads back root A.
            assert_eq!(der_of(borrowed), Some(root_a.as_slice()));
            let copy = SecCertificateCopyData(borrowed);
            assert!(!copy.is_null());
            let length = corefoundation::api::CFDataGetLength(copy) as usize;
            let base = corefoundation::api::CFDataGetBytePtr(copy);
            assert_eq!(std::slice::from_raw_parts(base, length), root_a.as_slice());
            corefoundation::api::CFRelease(copy);
            corefoundation::api::CFRelease(trust);
        }
    }

    /// `Get` reflects a fresh evaluation after the anchors change, while a
    /// certificate borrowed beforehand stays readable until the trust is freed.
    #[test]
    fn get_mirrors_a_fresh_evaluation_and_keeps_borrowed_handles_alive() {
        objc::bootstrap();
        let root_key = test_key();
        let root = test_root(&root_key, 1, b"490101000000Z");
        let leaf = valid_leaf(&root_key);
        let trust = create_trust_from_chain(vec![leaf.clone()], Usage::Any, Vec::new());
        assert!(!trust.is_null());
        // SAFETY: objects this test made.
        unsafe {
            // With no matching anchor, evaluation yields only the presented leaf.
            assert_eq!(SecTrustGetCertificateCount(trust), 1);
            let borrowed = SecTrustGetCertificateAtIndex(trust, 0);
            assert!(!borrowed.is_null());
            assert_eq!(der_of(borrowed), Some(leaf.as_slice()));

            // Pin the root: a fresh evaluation now builds leaf + root.
            let anchors = certificate_array(std::slice::from_ref(&root));
            assert_eq!(SecTrustSetAnchorCertificates(trust, anchors), SUCCESS);
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, 1), SUCCESS);
            assert_eq!(SecTrustGetCertificateCount(trust), 2);
            // The handle borrowed before the change is still the leaf and readable.
            assert_eq!(SecTrustGetCertificateAtIndex(trust, 0), borrowed);
            assert_eq!(der_of(borrowed), Some(leaf.as_slice()));
            assert_eq!(
                der_of(SecTrustGetCertificateAtIndex(trust, 1)),
                Some(root.as_slice())
            );

            // Copy agrees with Get on the same evaluated chain.
            let chain = SecTrustCopyCertificateChain(trust);
            assert_eq!(
                corefoundation::api::CFArrayGetCount(chain),
                SecTrustGetCertificateCount(trust)
            );
            corefoundation::api::CFRelease(chain);
            corefoundation::api::CFRelease(anchors);
            corefoundation::api::CFRelease(trust);
        }
    }

    /// `CSSM_DATA` is the two-word C layout `Netlib` reads: length at 0, the
    /// pointer at the next word.
    #[test]
    fn cssm_data_matches_the_c_layout() {
        assert_eq!(std::mem::size_of::<crate::cssm::Data>(), 16);
        assert_eq!(std::mem::offset_of!(crate::cssm::Data, length), 0);
        assert_eq!(std::mem::offset_of!(crate::cssm::Data, data), 8);
    }

    /// The leaf and every intermediate may be expired under `ALLOW_EXPIRED`:
    /// each rewind makes exactly one more certificate current, so a chain of
    /// three intermediates needs `len + 2` attempts, not a fixed four. The four
    /// non-anchor certificates here expire in turn (2025, 2024, 2023, 2022) over
    /// overlapping validity, so evaluation must rewind four times before it
    /// succeeds.
    #[test]
    fn allow_expired_rewinds_through_the_leaf_and_every_intermediate() {
        let root_key = test_key();
        let int1_key = test_key();
        let int2_key = test_key();
        let int3_key = test_key();
        let leaf_key = test_key();

        let root = named_root("Root CA", &root_key, 1, b"000101000000Z", b"490101000000Z");
        // int3 -> Root CA; int2 -> int3; int1 -> int2; leaf -> int1. Each expires
        // one year before the certificate above it, so a rewind to one notAfter
        // still leaves the next one expired.
        let int3 = signed_cert(
            ("Int3", &int3_key),
            ("Root CA", &root_key),
            2,
            b"000101000000Z",
            b"220101000000Z",
            &seq(&[&ca_constraints()]),
        );
        let int2 = signed_cert(
            ("Int2", &int2_key),
            ("Int3", &int3_key),
            3,
            b"000101000000Z",
            b"230101000000Z",
            &seq(&[&ca_constraints()]),
        );
        let int1 = signed_cert(
            ("Int1", &int1_key),
            ("Int2", &int2_key),
            4,
            b"000101000000Z",
            b"240101000000Z",
            &seq(&[&ca_constraints()]),
        );
        let leaf = signed_cert(
            ("example.test", &leaf_key),
            ("Int1", &int1_key),
            5,
            b"000101000000Z",
            b"250101000000Z",
            &leaf_extensions("example.test", EKU_SERVER_AUTH),
        );

        let chain = [leaf, int1, int2, int3];
        let anchors = [root];
        // Without the exception the expired chain is refused.
        assert_eq!(
            evaluate(&chain, 0, Usage::Any, [], Some(&anchors), false, None).result,
            result::RECOVERABLE
        );
        // With it, four rewinds plus the final attempt verify the whole path.
        let evaluation = evaluate(
            &chain,
            ALLOW_EXPIRED,
            Usage::Any,
            [],
            Some(&anchors),
            false,
            None,
        );
        assert_eq!(evaluation.result, result::UNSPECIFIED);
        assert_eq!(evaluation.chain.len(), 5);
    }

    /// A certificate, a trust object and a policy are three distinct
    /// CoreFoundation types, matching Apple's separate `SecCertificateGetTypeID`
    /// and `SecTrustGetTypeID` (and policy type ID). Wrong-variant readers still
    /// refuse their payload.
    #[test]
    fn certificate_and_trust_and_policy_have_distinct_type_ids() {
        objc::bootstrap();
        let der = self_signed();
        let data = data(&der);
        // SAFETY: objects this test made.
        unsafe {
            let certificate = SecCertificateCreateWithData(std::ptr::null(), data);
            assert!(!certificate.is_null(), "a DER certificate is accepted");
            let policy = SecPolicyCreateBasicX509();
            let trust = create_trust_from_chain(vec![der.clone()], Usage::Any, Vec::new());
            assert!(!trust.is_null());

            let cert_id = corefoundation::api::CFGetTypeID(certificate);
            let trust_id = corefoundation::api::CFGetTypeID(trust);
            let policy_id = corefoundation::api::CFGetTypeID(policy);

            assert_eq!(cert_id, SecCertificateGetTypeID());
            assert_eq!(trust_id, SecTrustGetTypeID());
            assert_eq!(policy_id, SecPolicyGetTypeID());

            assert_ne!(cert_id, SecTrustGetTypeID());
            assert_ne!(trust_id, SecCertificateGetTypeID());
            assert_ne!(cert_id, policy_id);
            assert_ne!(trust_id, policy_id);

            // Each handle reads back as its own variant, and never as another's.
            assert!(matches!(
                payload(certificate),
                Some(Payload::Certificate(_))
            ));
            assert!(matches!(payload(trust), Some(Payload::Trust(_))));
            assert!(matches!(payload(policy), Some(Payload::BasicX509)));
            assert_eq!(der_of(trust), None);
            assert_eq!(der_of(policy), None);
            assert!(lock_trust(certificate).is_none());
            assert!(lock_trust(policy).is_none());
            assert!(SecPolicyCopyProperties(certificate).is_null());
            assert!(SecPolicyCopyProperties(trust).is_null());

            for object in [certificate, policy, trust, data] {
                corefoundation::api::CFRelease(object);
            }
        }
    }

    #[test]
    fn ssl_policy_rejects_non_null_malformed_or_non_string_hostname() {
        objc::bootstrap();
        // SAFETY: valid byte buffer and CFTypeRef handles owned by this test.
        unsafe {
            let malformed = corefoundation::api::CFStringCreateWithBytes(
                std::ptr::null(),
                [0xffu8, 0xfe].as_ptr(),
                2,
                0x0800_0100, // kCFStringEncodingUTF8
                0,
            );
            assert!(!malformed.is_null());
            assert!(SecPolicyCreateSSL(1, malformed).is_null());

            let not_a_string = data(b"example.test");
            assert!(SecPolicyCreateSSL(1, not_a_string).is_null());

            // A null hostname explicitly opts out of hostname checking.
            let unchecked = SecPolicyCreateSSL(1, std::ptr::null());
            assert!(!unchecked.is_null());

            corefoundation::api::CFRelease(unchecked);
            corefoundation::api::CFRelease(not_a_string);
            corefoundation::api::CFRelease(malformed);
        }
    }
}
