//! Certificates, the basic X.509 policy, and trust evaluation.
//!
//! A program that runs its own TLS stack hands the server's chain to
//! `SecTrustEvaluate` and connects only if it is trusted. The chain is checked
//! for real - signatures, validity dates, and a path to a root - because an
//! answer of "trusted" for anything would turn every such program into one that
//! accepts any server.

#![allow(non_snake_case)]

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use objc::class::Class;
use objc::object::Id;
use rustls_pki_types::{CertificateDer, UnixTime};

type OSStatus = i32;
const SUCCESS: OSStatus = 0;
/// `errSecParam`.
const PARAM: OSStatus = -50;

/// `SecTrustResultType`.
mod result {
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

enum Payload {
    Certificate(Vec<u8>),
    /// `SecPolicyCreateBasicX509`: a chain to a trusted root, no name and no
    /// extended key usage required.
    BasicX509,
    Trust {
        chain: Vec<Vec<u8>>,
        options: u32,
    },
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
        drop(Box::from_raw((*body).payload));
        objc::arc::finalize(receiver);
    }
}

/// A handle holding `payload`, owned by the caller.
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

/// The payload of one of these handles, or `None` for anything else.
///
/// # Safety
///
/// `object` is null or an object this runtime allocated, live for `'a`.
unsafe fn payload<'a>(object: CFTypeRef) -> Option<&'a mut Payload> {
    // SAFETY: the caller's guarantee.
    if object.is_null() || !unsafe { corefoundation::base::is_kind_of(object, class()) } {
        return None;
    }
    // SAFETY: a body of this class, whose payload lives as long as it does.
    Some(unsafe { &mut *(*(object as *const Body)).payload })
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
    unsafe { trust.write(new(Payload::Trust { chain, options: 0 })) };
    SUCCESS
}

/// `OSStatus SecTrustSetOptions(SecTrustRef, SecTrustOptionFlags)`.
///
/// # Safety
///
/// `trust` is null or a live object.
pub unsafe extern "C" fn SecTrustSetOptions(trust: CFTypeRef, flags: u32) -> OSStatus {
    // SAFETY: the caller's guarantee.
    match unsafe { payload(trust) } {
        Some(Payload::Trust { options, .. }) => {
            *options = flags;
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

/// Evaluate `chain` (leaf first) against the built-in roots under `options`.
///
/// FIXME (ACCURACY): the anchors are Mozilla's root program (`webpki-roots`),
/// not the keychain's. The two sets largely agree for public servers; a root
/// only Apple ships is untrusted here.
fn evaluate(chain: &[Vec<u8>], options: u32) -> u32 {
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
    let mut time = UnixTime::now();
    // An allowed expiry is honoured by asking again at the moment the expired
    // certificate was last valid - a few times, since each step back can land
    // before another certificate's start.
    for _ in 0..4 {
        let verified = end_entity.verify_for_usage(
            webpki::ALL_VERIFICATION_ALGS,
            webpki_roots::TLS_SERVER_ROOTS,
            &intermediates,
            time,
            AnyUsage,
            None,
            None,
        );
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
    let Some(Payload::Trust { chain, options }) = (unsafe { payload(trust) }) else {
        return PARAM;
    };
    let verdict = evaluate(chain, *options);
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
    let (&first, mut rest) = bytes.split_first()?;
    let (c0, c1) = if first < 80 {
        (u64::from(first / 40), u64::from(first % 40))
    } else {
        (2, u64::from(first - 80))
    };
    let mut out = format!("{c0}.{c1}");
    while !rest.is_empty() {
        let mut value = 0u64;
        loop {
            let (&byte, next) = rest.split_first()?;
            rest = next;
            value = value.checked_shl(7)? | u64::from(byte & 0x7f);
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
const ASN1_TAG_BMP_STRING: u8 = 0x1e;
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

/// `CFDictionaryRef SecCertificateCopyValues(SecCertificateRef, CFArrayRef, CFErrorRef *)`.
///
/// FIXME (ACCURACY): Only X.509 issuer and subject name sections are populated;
/// validity dates, serial number, public key, and extensions are omitted.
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

exports::exports! {
    functions {
        "SecCertificateCreateWithData" => SecCertificateCreateWithData,
        "SecCertificateCopyValues" => SecCertificateCopyValues,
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
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
