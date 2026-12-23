//! Certificates, the basic X.509 policy, and trust evaluation.
//!
//! A program that runs its own TLS stack hands the server's chain to
//! `SecTrustEvaluate` and connects only if it is trusted. The chain is checked
//! for real - signatures, validity dates, and a path to a root - because an
//! answer of "trusted" for anything would turn every such program into one that
//! accepts any server.

#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use corefoundation::base::CFTypeRef;
use objc::class::Class;
use objc::object::Id;
use rustls_pki_types::{CertificateDer, UnixTime};

type OSStatus = i32;
const SUCCESS: OSStatus = 0;
/// `errSecParam`.
const PARAM: OSStatus = -50;
/// `errSecUnimplemented`: a call this runtime knows by name and refuses.
const UNIMPLEMENTED: OSStatus = -4;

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
    ("_kSecPolicyAppleSSL", "1.2.840.113635.100.1.3"),
    ("_kSecPolicyClient", "SecPolicyClient"),
    ("_kSecOIDX509V1IssuerName", OID_X509_V1_ISSUER_NAME),
    ("_kSecOIDX509V1SubjectName", OID_X509_V1_SUBJECT_NAME),
    ("_kSecPropertyKeyValue", PROPERTY_KEY_VALUE),
];

/// `kSecTrustOptionAllowExpired`.
const ALLOW_EXPIRED: u32 = 0x1;
/// `kSecTrustOptionAllowExpiredRoot`.
const ALLOW_EXPIRED_ROOT: u32 = 0x8;

/// A verdict uses one configuration, even while another thread replaces the roots.
#[derive(Clone)]
struct TrustConfig {
    options: u32,
    server_name: Option<rustls_pki_types::ServerName<'static>>,
    /// Immutable DER shared with in-flight evaluations. Null restores the default roots.
    anchors: Option<Arc<[Vec<u8>]>>,
    anchors_only: bool,
    network_fetch_allowed: bool,
}

enum Payload {
    Certificate(Vec<u8>),
    /// `SecPolicyCreateBasicX509`: a chain to a trusted root, no name and no
    /// extended key usage required.
    BasicX509,
    Trust {
        chain: Vec<Vec<u8>>,
        config: Mutex<TrustConfig>,
        /// Certificate handles owned by this trust, one per `chain` entry,
        /// created once so `SecTrustGetCertificateAtIndex` can hand back a
        /// borrowed (+0) object the trust keeps alive.
        certificates: Vec<CFTypeRef>,
    },
}

impl Drop for Payload {
    fn drop(&mut self) {
        // A trust owns one handle per chain entry. Dropping the payload - from
        // `dealloc` or from `new` when allocation failed - is the single place
        // those handles are released.
        if let Self::Trust { certificates, .. } = self {
            for certificate in certificates {
                if !certificate.is_null() {
                    // SAFETY: a handle this runtime created and releases once.
                    unsafe { corefoundation::api::CFRelease(*certificate) };
                }
            }
        }
    }
}

#[repr(C)]
struct Body {
    isa: *const Class,
    payload: *mut Payload,
}

fn class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let pointer = *CLASS.get_or_init(|| {
        let class =
            corefoundation::base::register(c"__R3SecTrustObject", None, size_of::<Body>(), true);
        class.replace_method(
            objc::sel::get("dealloc"),
            dealloc as *const c_void,
            c"v16@0:8",
        );
        objc::class::ptr(class) as usize
    });
    // SAFETY: a class registered above and kept for the process.
    unsafe { objc::class::from_ptr(pointer as *const Class).expect("a trust object class") }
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
    // SAFETY: `Body` is the registered layout.
    let body = unsafe { corefoundation::base::allocate::<Body>(class()) };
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
    if object.is_null() || !unsafe { corefoundation::base::is_kind_of(object, class()) } {
        return None;
    }
    // SAFETY: a body of this class, whose payload lives as long as it does.
    Some(unsafe { &*(*(object as *const Body)).payload })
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

/// `CFDictionaryRef SecPolicyCopyProperties(SecPolicyRef)`: the policy's OID,
/// for the one policy there is.
///
/// # Safety
///
/// `policy` is null or an object.
pub unsafe extern "C" fn SecPolicyCopyProperties(policy: CFTypeRef) -> CFTypeRef {
    // SAFETY: as the caller states.
    if !matches!(unsafe { payload(policy) }, Some(Payload::BasicX509)) {
        return std::ptr::null();
    }
    let key = foundation::notification::name_object(POLICY_OID) as CFTypeRef;
    let oid = foundation::notification::name_object(POLICY_APPLE_X509_BASIC) as CFTypeRef;
    corefoundation::collections::new_dictionary(
        &[(key, oid)],
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    )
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
    data: *mut (usize, *const u8),
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(der) = (unsafe { der_of(certificate) }) else {
        return PARAM;
    };
    if data.is_null() {
        return PARAM;
    }
    // SAFETY: writable, per the caller.
    unsafe { data.write((der.len(), der.as_ptr())) };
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

/// `OSStatus SecTrustCreateWithCertificates(CFTypeRef certificates, CFTypeRef
/// policies, SecTrustRef *trust)`.
///
/// `certificates` is one certificate or an array, the leaf first. Only the
/// basic X.509 policy is known; any other is refused rather than evaluated as
/// if it were that one.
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
    // SAFETY: the caller's guarantee.
    for policy in unsafe { one_or_many(policies) } {
        // SAFETY: as above.
        if !matches!(unsafe { payload(policy) }, Some(Payload::BasicX509)) {
            eprintln!(
                "rosemary: security: SecTrustCreateWithCertificates: only the basic X.509 policy is supported"
            );
            return PARAM;
        }
    }
    if chain.is_empty() {
        return PARAM;
    }
    // SAFETY: writable, checked above.
    let object = create_trust_from_chain(chain, None);
    unsafe { trust.write(object) };
    if object.is_null() { PARAM } else { SUCCESS }
}

/// Build a trust object whose cached certificate handles match its DER chain.
pub(crate) fn create_trust_from_chain(
    chain: Vec<Vec<u8>>,
    server_name: Option<rustls_pki_types::ServerName<'static>>,
) -> CFTypeRef {
    if chain.is_empty() {
        return std::ptr::null();
    }
    let certificates: Vec<CFTypeRef> = chain
        .iter()
        .map(|der| new(Payload::Certificate(der.clone())))
        .collect();
    if certificates.iter().any(|certificate| certificate.is_null()) {
        for certificate in certificates {
            if !certificate.is_null() {
                unsafe { corefoundation::api::CFRelease(certificate) };
            }
        }
        return std::ptr::null();
    }
    new(Payload::Trust {
        chain,
        config: Mutex::new(TrustConfig {
            options: 0,
            server_name,
            anchors: None,
            anchors_only: false,
            network_fetch_allowed: true,
        }),
        certificates,
    })
}

/// `OSStatus SecTrustSetOptions(SecTrustRef, SecTrustOptionFlags)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetOptions(trust: CFTypeRef, flags: u32) -> OSStatus {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(trust) } {
        Some(Payload::Trust { config, .. }) => {
            config.lock().unwrap_or_else(|e| e.into_inner()).options = flags;
            SUCCESS
        }
        _ => PARAM,
    }
}

/// The basic policy's extended key usage check, which is none: a certificate
/// restricted to some purpose is still a valid X.509 certificate.
struct AnyUsage;

impl webpki::ExtendedKeyUsageValidator for AnyUsage {
    fn validate(&self, _iter: webpki::KeyPurposeIdIter<'_, '_>) -> Result<(), webpki::Error> {
        Ok(())
    }
}

/// The anchors a caller named, parsed against their own DER.
///
/// A certificate that will not parse as an anchor is dropped rather than
/// widened: a set with a hole in it verifies less than the caller asked for,
/// which is the direction a failure has to go.
fn caller_anchors(anchors: Option<&[Vec<u8>]>) -> Vec<rustls_pki_types::TrustAnchor<'static>> {
    anchors
        .unwrap_or_default()
        .iter()
        .filter_map(|der| {
            webpki::anchor_from_trusted_cert(&CertificateDer::from(der.as_slice()))
                .ok()
                .map(|anchor| anchor.to_owned())
        })
        .collect()
}

/// Evaluate `chain` (leaf first) against the roots under `options`.
///
/// `anchors` is the set `SecTrustSetAnchorCertificates` was handed, and
/// `anchors_only` says whether it replaces the built-in roots or joins them.
///
/// FIXME (ACCURACY): the built-in anchors are Mozilla's root program
/// (`webpki-roots`), not the keychain's. The two sets largely agree for public
/// servers; a root only Apple ships is untrusted here.
fn evaluate(
    chain: &[Vec<u8>],
    options: u32,
    anchors: Option<&[Vec<u8>]>,
    anchors_only: bool,
    server_name: Option<&rustls_pki_types::ServerName<'_>>,
) -> u32 {
    let Some((leaf, rest)) = chain.split_first() else {
        return result::FATAL;
    };
    let leaf = CertificateDer::from(leaf.as_slice());
    let Ok(end_entity) = webpki::EndEntityCert::try_from(&leaf) else {
        return result::FATAL;
    };
    let intermediates: Vec<_> = rest
        .iter()
        .map(|der| CertificateDer::from(der.as_slice()))
        .collect();
    // The built-in roots are part of the answer unless the caller replaced them
    // with its own set, which is what `SecTrustSetAnchorCertificatesOnly(true)`
    // asks for.
    let mut roots: Vec<rustls_pki_types::TrustAnchor<'static>> = Vec::new();
    if !anchors_only {
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().map(|a| a.to_owned()));
    }
    roots.extend(caller_anchors(anchors));
    if let Some(name) = server_name {
        if end_entity.verify_is_valid_for_subject_name(name).is_err() {
            return result::RECOVERABLE;
        }
        if !anchors_only {
            roots.extend(caller_anchors(Some(host_anchors())));
        }
    }
    let mut time = UnixTime::now();
    // An allowed expiry is honoured by asking again at the moment the expired
    // certificate was last valid - a few times, since each step back can land
    // before another certificate's start.
    for _ in 0..4 {
        let verified = if server_name.is_some() {
            // A peer's TLS trust needs a certificate that can serve TLS, not
            // just one that chains to a root.
            end_entity.verify_for_usage(
                webpki::ALL_VERIFICATION_ALGS,
                &roots,
                &intermediates,
                time,
                webpki::KeyUsage::server_auth(),
                None,
                None,
            )
        } else {
            end_entity.verify_for_usage(
                webpki::ALL_VERIFICATION_ALGS,
                &roots,
                &intermediates,
                time,
                AnyUsage,
                None,
                None,
            )
        };
        match verified {
            Ok(_) => return result::UNSPECIFIED,
            Err(webpki::Error::CertExpired { not_after, .. })
                if options & (ALLOW_EXPIRED | ALLOW_EXPIRED_ROOT) != 0 =>
            {
                time = not_after;
            }
            Err(_) => return result::RECOVERABLE,
        }
    }
    result::RECOVERABLE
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
/// One class for every handle this module makes - a certificate, a policy and a
/// trust object are one object with different payloads - so one type ID, and the
/// one `CFGetTypeID` reports for any of them. Distinct IDs here would fail a
/// caller's own type check on an object it made itself.
pub extern "C" fn SecCertificateGetTypeID() -> usize {
    corefoundation::base::type_id(class())
}

/// `CFTypeID SecTrustGetTypeID(void)`, for the reason above.
pub extern "C" fn SecTrustGetTypeID() -> usize {
    corefoundation::base::type_id(class())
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
/// Apple's answer is the subject's common name when it has one, and null when it
/// has none - which is what a caller's fallback to the certificate's hash
/// exists for.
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
    match subject.iter().find(|(oid, _)| oid == OID_COMMON_NAME) {
        Some((_, value)) => cf_string(value),
        None => std::ptr::null(),
    }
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

/// `CFIndex SecTrustGetCertificateCount(SecTrustRef)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustGetCertificateCount(trust: CFTypeRef) -> isize {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(trust) } {
        Some(Payload::Trust { chain, .. }) => chain.len() as isize,
        _ => 0,
    }
}

/// `SecCertificateRef SecTrustGetCertificateAtIndex(SecTrustRef, CFIndex)`.
///
/// Follows the "Get" rule: the returned certificate is owned by the trust and
/// handed back borrowed (+0), so the caller must neither release it nor keep it
/// past the trust's life. The trust caches one handle per chain entry and keeps
/// them alive until it is deallocated, so nothing is leaked or double-freed.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustGetCertificateAtIndex(
    trust: CFTypeRef,
    index: isize,
) -> CFTypeRef {
    if index < 0 {
        return std::ptr::null();
    }
    // SAFETY: the caller's guarantee.
    let Some(Payload::Trust { certificates, .. }) = (unsafe { payload(trust) }) else {
        return std::ptr::null();
    };
    certificates
        .get(index as usize)
        .copied()
        .filter(|certificate| !certificate.is_null())
        .unwrap_or(std::ptr::null())
}

/// `CFArrayRef SecTrustCopyCertificateChain(SecTrustRef)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustCopyCertificateChain(trust: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(trust) } {
        Some(Payload::Trust { chain, .. }) => certificate_array(chain),
        _ => std::ptr::null(),
    }
}

/// The verdict for `trust`, as [`SecTrustEvaluate`] would compute it.
///
/// # Safety
///
/// `trust` is null or a live object.
unsafe fn verdict_of(trust: CFTypeRef) -> Option<u32> {
    // SAFETY: the caller's guarantee.
    let Payload::Trust { chain, config, .. } = (unsafe { payload(trust) })? else {
        return None;
    };
    let snapshot = config.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Some(evaluate(
        chain,
        snapshot.options,
        snapshot.anchors.as_deref(),
        snapshot.anchors_only,
        snapshot.server_name.as_ref(),
    ))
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
    let Some(verdict) = (unsafe { verdict_of(trust) }) else {
        return PARAM;
    };
    if !result.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { result.write(verdict) };
    }
    if !chain.is_null() {
        // SAFETY: writable, per the caller.
        match unsafe { payload(trust) } {
            Some(Payload::Trust { chain: der, .. }) => unsafe {
                chain.write(certificate_array(der))
            },
            _ => unsafe { chain.write(std::ptr::null()) },
        }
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
pub unsafe extern "C" fn SecTrustEvaluateWithError(
    trust: CFTypeRef,
    error: *mut CFTypeRef,
) -> bool {
    if !error.is_null() {
        // SAFETY: writable, per the caller.
        unsafe { error.write(std::ptr::null()) };
    }
    match unsafe { verdict_of(trust) } {
        Some(verdict) => verdict == result::PROCEED || verdict == result::UNSPECIFIED,
        None => false,
    }
}

/// `OSStatus SecTrustSetAnchorCertificates(SecTrustRef, CFArrayRef)`.
///
/// Stored, and used: an anchor a caller names is an anchor this runtime verifies
/// against, which is what makes a pinning caller's pin mean something. Null
/// restores the built-in roots, as Apple documents.
///
/// # Safety
///
/// `trust` is null or a live object; `certificates` is null or an array of
/// certificates.
pub unsafe extern "C" fn SecTrustSetAnchorCertificates(
    trust: CFTypeRef,
    certificates: CFTypeRef,
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    let Some(Payload::Trust { config, .. }) = (unsafe { payload(trust) }) else {
        return PARAM;
    };
    let mut ders = Vec::new();
    // SAFETY: the caller's guarantee, and each element of a live array.
    for certificate in unsafe { one_or_many(certificates) } {
        match unsafe { der_of(certificate) } {
            Some(der) => ders.push(der.to_vec()),
            // An object that is not a certificate would be an anchor this
            // runtime cannot check anything against.
            None => return PARAM,
        }
    }
    let anchors = (!certificates.is_null()).then(|| Arc::from(ders));
    config.lock().unwrap_or_else(|e| e.into_inner()).anchors = anchors;
    SUCCESS
}

/// `OSStatus SecTrustSetAnchorCertificatesOnly(SecTrustRef, Boolean)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetAnchorCertificatesOnly(
    trust: CFTypeRef,
    only: bool,
) -> OSStatus {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(trust) } {
        Some(Payload::Trust { config, .. }) => {
            config
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .anchors_only = only;
            SUCCESS
        }
        _ => PARAM,
    }
}

/// `OSStatus SecTrustSetNetworkFetchAllowed(SecTrustRef, Boolean)`.
///
/// Permission to fetch is not a requirement to fetch. Evaluation is local.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetNetworkFetchAllowed(trust: CFTypeRef, allow: bool) -> OSStatus {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(trust) } {
        Some(Payload::Trust { config, .. }) => {
            let mut config = config.lock().unwrap_or_else(|e| e.into_inner());
            config.network_fetch_allowed = allow;
            SUCCESS
        }
        _ => PARAM,
    }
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
    let Some(verdict) = (unsafe { verdict_of(trust) }) else {
        return std::ptr::null();
    };
    // SAFETY: the caller's guarantee.
    let Some(Payload::Trust { chain, .. }) = (unsafe { payload(trust) }) else {
        return std::ptr::null();
    };
    let key_result = cf_string(TRUST_RESULT_VALUE);
    let value_result = corefoundation::collections::new_number(
        corefoundation::collections::Number::Integer(i64::from(verdict)),
    );
    let key_chain = cf_string(TRUST_CERTIFICATE_CHAIN);
    let value_chain = certificate_array(chain);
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
        "SecPolicyCreateBasicX509" => SecPolicyCreateBasicX509,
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
        "SecTrustSetNetworkFetchAllowed" => SecTrustSetNetworkFetchAllowed,
        "SecTrustCopyExceptions" => SecTrustCopyExceptions,
        "SecTrustSetExceptions" => SecTrustSetExceptions,
        "SecTrustCopyResult" => SecTrustCopyResult,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let mut cssm = (0usize, std::ptr::null::<u8>());
        assert_eq!(unsafe { SecCertificateGetData(first, &mut cssm) }, SUCCESS);
        assert_eq!(cssm.0, length);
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

    #[test]
    fn peer_trust_caches_a_describable_leaf_but_has_no_key_object() {
        objc::bootstrap();
        let trust = create_trust_from_chain(vec![self_signed()], None);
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
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, true), SUCCESS);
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

    /// A self-signed P-256 certificate for `dns_name`, valid for the rest of
    /// this century, carrying one extended key usage.
    fn cert_with_eku(dns_name: &str, eku: &[u8]) -> Vec<u8> {
        use aws_lc_rs::rand::SystemRandom;
        use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};

        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let key =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap();
        // OID 1.2.840.10045.4.3.2 (ecdsa-with-SHA256).
        let sig_alg = seq(&[&[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]]);
        // OID 2.5.4.3 (commonName), as a one-entry RDN.
        let cn = tlv(0x0c, dns_name.as_bytes());
        let atv = seq(&[&[0x06, 0x03, 0x55, 0x04, 0x03], &cn]);
        let name = seq(&[&tlv(0x31, &atv)]);
        let validity = seq(&[&tlv(0x17, b"240101000000Z"), &tlv(0x17, b"490101000000Z")]);
        // OID 1.2.840.10045.2.1 (ecPublicKey) over 1.2.840.10045.3.1.7.
        let ec_alg = seq(&[
            &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01],
            &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        ]);
        let mut point = vec![0x00];
        point.extend_from_slice(key.public_key().as_ref());
        let spki = seq(&[&ec_alg, &tlv(0x03, &point)]);
        // OID 2.5.29.37 (extKeyUsage) and 2.5.29.17
        // (subjectAltName), with the name as a [2] IMPLICIT dNSName.
        let eku_body = seq(&[eku]);
        let eku_ext = extension(&[0x06, 0x03, 0x55, 0x1d, 0x25], &eku_body);
        let san_name = tlv(0x82, dns_name.as_bytes());
        let san_body = seq(&[&san_name]);
        let san_ext = extension(&[0x06, 0x03, 0x55, 0x1d, 0x11], &san_body);
        let exts = tlv(0xa3, &seq(&[&eku_ext, &san_ext]));

        let tbs = seq(&[
            &tlv(0xa0, &[0x02, 0x01, 0x02]),
            &[0x02, 0x01, 0x01],
            &sig_alg,
            &name,
            &validity,
            &name,
            &spki,
            &exts,
        ]);
        let mut signature = vec![0x00];
        signature.extend_from_slice(key.sign(&rng, &tbs).unwrap().as_ref());
        seq(&[&tbs, &sig_alg, &tlv(0x03, &signature)])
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
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, true), SUCCESS);
            for object in [anchors, policy, certificate, data] {
                corefoundation::api::CFRelease(object);
            }
            trust
        }
    }

    /// A peer TLS trust for `der` and `server_name`, pinned the same way.
    fn pinned_peer_trust(der: &[u8], server_name: &str) -> CFTypeRef {
        let name =
            rustls_pki_types::ServerName::try_from(server_name.to_owned()).expect("a DNS name");
        let trust = create_trust_from_chain(vec![der.to_vec()], Some(name));
        assert!(!trust.is_null());
        let anchors = certificate_array(&[der.to_vec()]);
        // SAFETY: objects this test made.
        unsafe {
            assert_eq!(SecTrustSetAnchorCertificates(trust, anchors), SUCCESS);
            assert_eq!(SecTrustSetAnchorCertificatesOnly(trust, true), SUCCESS);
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
}
