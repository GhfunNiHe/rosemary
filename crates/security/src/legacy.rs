//! The legacy `Sec*` API: the calls this runtime knows by name and refuses.
//!
//! A guest that imports one of these expects it to resolve; unbound, its slot is
//! zero and the guest jumps to null with no symbol named in the report, far from
//! the code that asked. Declared here, each answers `errSecUnimplemented` - what
//! macOS answers for a service this host has none of, and what a caller can
//! branch on - and clears every out-parameter first, so a caller that ignores
//! the status reads null rather than whatever its stack held.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use corefoundation::base::CFTypeRef;

type OSStatus = i32;
/// `errSecUnimplemented`: the framework has no implementation of this call.
const UNIMPLEMENTED: OSStatus = -4;

/// Zero an out-parameter before refusing, so the caller cannot read uninitialised
/// stack if it ignores the status.
///
/// # Safety
///
/// `out` is null or points to a writable `T` for which zero bytes are a valid
/// value - which holds for every out-parameter below: pointers and `UInt32`s.
unsafe fn clear<T>(out: *mut T) {
    if !out.is_null() {
        // SAFETY: as the caller states, and zero bytes are valid for `T`.
        unsafe { out.write_bytes(0, 1) };
    }
}

/// The type ID of the class registered as `name`, registered on first use.
///
/// One `OnceLock` per class rather than a table: `register` is already
/// idempotent by name, and each ID is asked for on its own.
fn cached_type_id(name: &'static std::ffi::CStr, cell: &'static OnceLock<usize>) -> usize {
    *cell.get_or_init(|| {
        let class = corefoundation::base::register(name, None, size_of::<usize>(), true);
        corefoundation::base::type_id(class)
    })
}

//
// SecKeychain: the file-based keychain, its items and its searches. Refused
// wholesale - this host has no keychain file, no CSP behind one, and no default
// keychain for a search list to name.

/// `OSStatus SecKeychainAddGenericPassword(SecKeychainRef, UInt32, const char *, UInt32, const char *, UInt32, const void *, SecKeychainItemRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `item_ref` is null or
/// writable.
pub unsafe extern "C" fn SecKeychainAddGenericPassword(
    _sec_keychain: CFTypeRef,
    _service_name_length: u32,
    _service_name: *const u8,
    _account_name_length: u32,
    _account_name: *const u8,
    _password_length: u32,
    _password_data: *const c_void,
    item_ref: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `item_ref` is null or writable, as the caller states.
    unsafe { clear(item_ref) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainAddInternetPassword(SecKeychainRef, UInt32, const char *, UInt32, const char *, UInt32, const char *, UInt32, const char *, UInt16, SecProtocolType, SecAuthenticationType, SecKeychainItemRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `item_ref` is null or
/// writable.
pub unsafe extern "C" fn SecKeychainAddInternetPassword(
    _sec_keychain: CFTypeRef,
    _server_name_length: u32,
    _server_name: *const u8,
    _security_domain_length: u32,
    _security_domain: *const u8,
    _account_name_length: u32,
    _account_name: *const u8,
    _path_length: u32,
    _path: *const u8,
    _port: u16,
    _protocol: u32,
    _authentication_type: u32,
    item_ref: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `item_ref` is null or writable, as the caller states.
    unsafe { clear(item_ref) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainCopyDefault(SecKeychainRef *)`.
///
/// # Safety
///
/// `keychain` is null or writable.
pub unsafe extern "C" fn SecKeychainCopyDefault(keychain: *mut CFTypeRef) -> OSStatus {
    // SAFETY: `keychain` is null or writable, as the caller states.
    unsafe { clear(keychain) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainCopySearchList(CFArrayRef *)`.
///
/// # Safety
///
/// `search_list` is null or writable.
pub unsafe extern "C" fn SecKeychainCopySearchList(search_list: *mut CFTypeRef) -> OSStatus {
    // SAFETY: `search_list` is null or writable, as the caller states.
    unsafe { clear(search_list) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainCreate(const char *, UInt32, const void *, Boolean, SecAccessRef, SecKeychainRef *)`.
///
/// # Safety
///
/// `path_name` and `password` are null or as the Darwin API documents;
/// `keychain` is null or writable.
pub unsafe extern "C" fn SecKeychainCreate(
    _path_name: *const u8,
    _password_length: u32,
    _password: *const c_void,
    _prompt_user: bool,
    _initial_access: CFTypeRef,
    keychain: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `keychain` is null or writable, as the caller states.
    unsafe { clear(keychain) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainDelete(CFTypeRef keychainOrArray)`.
///
/// # Safety
///
/// `keychain_or_array` is null or an object this runtime allocated.
pub unsafe extern "C" fn SecKeychainDelete(_keychain_or_array: CFTypeRef) -> OSStatus {
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainFindGenericPassword(CFTypeRef, UInt32, const char *, UInt32, const char *, UInt32 *, void **, SecKeychainItemRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; the three
/// out-parameters are null or writable.
pub unsafe extern "C" fn SecKeychainFindGenericPassword(
    _sec_keychain: CFTypeRef,
    _service_name_length: u32,
    _service_name: *const u8,
    _account_name_length: u32,
    _account_name: *const u8,
    password_length: *mut u32,
    password_data: *mut *mut c_void,
    item_ref: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: each out-parameter is null or writable, as the caller states.
    unsafe {
        clear(password_length);
        clear(password_data);
        clear(item_ref);
    }
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainFindInternetPassword(CFTypeRef, UInt32, const char *, UInt32, const char *, UInt32, const char *, UInt32, const char *, UInt16, SecProtocolType, SecAuthenticationType, UInt32 *, void **, SecKeychainItemRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; the three
/// out-parameters are null or writable.
pub unsafe extern "C" fn SecKeychainFindInternetPassword(
    _sec_keychain: CFTypeRef,
    _server_name_length: u32,
    _server_name: *const u8,
    _security_domain_length: u32,
    _security_domain: *const u8,
    _account_name_length: u32,
    _account_name: *const u8,
    _path_length: u32,
    _path: *const u8,
    _port: u16,
    _protocol: u32,
    _authentication_type: u32,
    password_length: *mut u32,
    password_data: *mut *mut c_void,
    item_ref: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: each out-parameter is null or writable, as the caller states.
    unsafe {
        clear(password_length);
        clear(password_data);
        clear(item_ref);
    }
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainGetCSPHandle(SecKeychainRef, CSSM_CSP_HANDLE *)`.
///
/// # Safety
///
/// `sec_keychain` is null or an object this runtime allocated; `csp_handle` is
/// null or writable.
pub unsafe extern "C" fn SecKeychainGetCSPHandle(
    _sec_keychain: CFTypeRef,
    csp_handle: *mut u32,
) -> OSStatus {
    // SAFETY: `csp_handle` is null or writable, as the caller states.
    unsafe { clear(csp_handle) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainGetStatus(SecKeychainRef, SecKeychainStatus *)`.
///
/// # Safety
///
/// `sec_keychain` is null or an object this runtime allocated;
/// `keychain_status` is null or writable.
pub unsafe extern "C" fn SecKeychainGetStatus(
    _sec_keychain: CFTypeRef,
    keychain_status: *mut u32,
) -> OSStatus {
    // SAFETY: `keychain_status` is null or writable, as the caller states.
    unsafe { clear(keychain_status) };
    UNIMPLEMENTED
}

/// `CFTypeID SecKeychainGetTypeID(void)`.
///
/// Answered for real: the class is registered as a CoreFoundation type, so
/// `CFGetTypeID` of a `SecKeychainRef` this runtime hands out agrees with it.
///
/// # Safety
///
/// Takes no arguments.
pub unsafe extern "C" fn SecKeychainGetTypeID() -> usize {
    static CLASS: OnceLock<usize> = OnceLock::new();
    cached_type_id(c"__R3SecLegacyKeychain", &CLASS)
}

/// `OSStatus SecKeychainItemCopyAttributesAndData(SecKeychainItemRef, SecKeychainAttributeInfo *, SecItemClass *, SecKeychainAttributeList **, UInt32 *, void **)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; the five
/// out-parameters are null or writable.
pub unsafe extern "C" fn SecKeychainItemCopyAttributesAndData(
    _item: CFTypeRef,
    _info: CFTypeRef,
    item_class: *mut u32,
    attr_list: *mut CFTypeRef,
    data_length: *mut u32,
    out_data: *mut *mut c_void,
) -> OSStatus {
    // SAFETY: each out-parameter is null or writable, as the caller states.
    unsafe {
        clear(item_class);
        clear(attr_list);
        clear(data_length);
        clear(out_data);
    }
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainItemCopyKeychain(SecKeychainItemRef, SecKeychainRef *)`.
///
/// # Safety
///
/// `item` is null or an object this runtime allocated; `keychain` is null or
/// writable.
pub unsafe extern "C" fn SecKeychainItemCopyKeychain(
    _item: CFTypeRef,
    keychain: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `keychain` is null or writable, as the caller states.
    unsafe { clear(keychain) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainItemDelete(SecKeychainItemRef)`.
///
/// # Safety
///
/// `item` is null or an object this runtime allocated.
pub unsafe extern "C" fn SecKeychainItemDelete(_item: CFTypeRef) -> OSStatus {
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainItemFreeAttributesAndData(SecKeychainAttributeList *, void *)`.
///
/// Refused rather than accepted: nothing here allocated either argument, so
/// there is nothing to free and claiming otherwise would hide a caller's bug.
///
/// # Safety
///
/// Both are null or were returned by `SecKeychainItemCopyAttributesAndData`.
pub unsafe extern "C" fn SecKeychainItemFreeAttributesAndData(
    _attr_list: CFTypeRef,
    _data: *mut c_void,
) -> OSStatus {
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainOpen(const char *, SecKeychainRef *)`.
///
/// # Safety
///
/// `path_name` is null or a NUL-terminated string; `keychain` is null or
/// writable.
pub unsafe extern "C" fn SecKeychainOpen(
    _path_name: *const u8,
    keychain: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `keychain` is null or writable, as the caller states.
    unsafe { clear(keychain) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainSearchCopyNext(SecKeychainSearchRef, SecKeychainItemRef *)`.
///
/// # Safety
///
/// `search` is null or an object this runtime allocated; `item` is null or
/// writable.
pub unsafe extern "C" fn SecKeychainSearchCopyNext(
    _search: CFTypeRef,
    item: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `item` is null or writable, as the caller states.
    unsafe { clear(item) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeychainSearchCreateFromAttributes(CFTypeRef, SecItemClass, const SecKeychainAttributeList *, SecKeychainSearchRef *)`.
///
/// # Safety
///
/// `sec_keychain` and `attr_list` are null or as the Darwin API documents;
/// `search` is null or writable.
pub unsafe extern "C" fn SecKeychainSearchCreateFromAttributes(
    _sec_keychain: CFTypeRef,
    _item_class: u32,
    _attr_list: CFTypeRef,
    search: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `search` is null or writable, as the caller states.
    unsafe { clear(search) };
    UNIMPLEMENTED
}

//
// SecKey: keys and the operations on them. There is no CSP to hold a key and no
// algorithm to run, so every one of these refuses; the three whose answer is not
// a status answer it without touching their argument.

/// `CFDictionaryRef SecKeyCopyAttributes(SecKeyRef)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated.
pub unsafe extern "C" fn SecKeyCopyAttributes(_key: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `CFDataRef SecKeyCopyExternalRepresentation(SecKeyRef, CFErrorRef *)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyCopyExternalRepresentation(
    _key: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecKeyRef SecKeyCopyPublicKey(SecKeyRef)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated.
pub unsafe extern "C" fn SecKeyCopyPublicKey(_key: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `CFDataRef SecKeyCreateDecryptedData(SecKeyRef, SecKeyAlgorithm, CFDataRef, CFErrorRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyCreateDecryptedData(
    _key: CFTypeRef,
    _algorithm: CFTypeRef,
    _ciphertext: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `CFDataRef SecKeyCreateEncryptedData(SecKeyRef, SecKeyAlgorithm, CFDataRef, CFErrorRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyCreateEncryptedData(
    _key: CFTypeRef,
    _algorithm: CFTypeRef,
    _plaintext: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecKeyRef SecKeyCreateFromData(CFDictionaryRef, CFDataRef, CFErrorRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyCreateFromData(
    _parameters: CFTypeRef,
    _key_data: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecKeyRef SecKeyCreateRandomKey(CFDictionaryRef, CFErrorRef *)`.
///
/// # Safety
///
/// `parameters` is null or a `CFDictionary`; `error` is null or writable.
pub unsafe extern "C" fn SecKeyCreateRandomKey(
    _parameters: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `CFDataRef SecKeyCreateSignature(SecKeyRef, SecKeyAlgorithm, CFDataRef, CFErrorRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyCreateSignature(
    _key: CFTypeRef,
    _algorithm: CFTypeRef,
    _data_to_sign: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecKeyRef SecKeyCreateWithData(CFDataRef, CFDictionaryRef, CFErrorRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyCreateWithData(
    _key_data: CFTypeRef,
    _attributes: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `OSStatus SecKeyGeneratePair(CFDictionaryRef, SecKeyRef *, SecKeyRef *)`.
///
/// # Safety
///
/// `parameters` is null or a `CFDictionary`; both out-parameters are null or
/// writable.
pub unsafe extern "C" fn SecKeyGeneratePair(
    _parameters: CFTypeRef,
    public_key: *mut CFTypeRef,
    private_key: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: each out-parameter is null or writable, as the caller states.
    unsafe {
        clear(public_key);
        clear(private_key);
    }
    UNIMPLEMENTED
}

/// `OSStatus SecKeyGenerateSymmetric(CFDictionaryRef, SecKeyRef *)`.
///
/// # Safety
///
/// `parameters` is null or a `CFDictionary`; `key` is null or writable.
pub unsafe extern "C" fn SecKeyGenerateSymmetric(
    _parameters: CFTypeRef,
    key: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `key` is null or writable, as the caller states.
    unsafe { clear(key) };
    UNIMPLEMENTED
}

/// `size_t SecKeyGetBlockSize(SecKeyRef)`.
///
/// Zero rather than a plausible block size: a caller that encrypts with an
/// invented size would hand its own buffer the wrong length.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated.
pub unsafe extern "C" fn SecKeyGetBlockSize(_key: CFTypeRef) -> usize {
    0
}

/// `OSStatus SecKeyGetCredentials(SecKeyRef, CSSM_ACL_AUTHORIZATION_TAG, SecCredentialType, const CSSM_ACCESS_CREDENTIALS **)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated; `out_credentials` is null
/// or writable.
pub unsafe extern "C" fn SecKeyGetCredentials(
    _key: CFTypeRef,
    _operation: u32,
    _credential_type: u32,
    out_credentials: *mut *const c_void,
) -> OSStatus {
    // SAFETY: `out_credentials` is null or writable, as the caller states.
    unsafe { clear(out_credentials) };
    UNIMPLEMENTED
}

/// `OSStatus SecKeyGetCSSMKey(SecKeyRef, const CSSM_KEY **)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated; `cssm_key` is null or
/// writable.
pub unsafe extern "C" fn SecKeyGetCSSMKey(
    _key: CFTypeRef,
    cssm_key: *mut *const c_void,
) -> OSStatus {
    // SAFETY: `cssm_key` is null or writable, as the caller states.
    unsafe { clear(cssm_key) };
    UNIMPLEMENTED
}

/// `Boolean SecKeyIsAlgorithmSupported(SecKeyRef, SecKeyOperationType, SecKeyAlgorithm)`.
///
/// False: no algorithm is supported, and a caller told otherwise would go on to
/// a call that refuses and lose the reason it did.
///
/// # Safety
///
/// `key` and `algorithm` are null or as the Darwin API documents.
pub unsafe extern "C" fn SecKeyIsAlgorithmSupported(
    _key: CFTypeRef,
    _operation: i32,
    _algorithm: CFTypeRef,
) -> bool {
    false
}

/// `Boolean SecKeyVerifySignature(SecKeyRef, SecKeyAlgorithm, CFDataRef, CFDataRef, CFErrorRef *)`.
///
/// False, and no argument is released: a caller that keeps the error object
/// owns it, exactly as for a real answer.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecKeyVerifySignature(
    _key: CFTypeRef,
    _algorithm: CFTypeRef,
    _signed_data: CFTypeRef,
    _signature: CFTypeRef,
    error: *mut CFTypeRef,
) -> bool {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    false
}

//
// SecIdentity: a certificate and its private key. There is no keychain to find
// either in.

/// `OSStatus SecIdentityCopyCertificate(SecIdentityRef, SecCertificateRef *)`.
///
/// # Safety
///
/// `identity` is null or an object this runtime allocated; `certificate` is null
/// or writable.
pub unsafe extern "C" fn SecIdentityCopyCertificate(
    _identity: CFTypeRef,
    certificate: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `certificate` is null or writable, as the caller states.
    unsafe { clear(certificate) };
    UNIMPLEMENTED
}

/// `SecIdentityRef SecIdentityCopyPreferred(CFStringRef, CFArrayRef, CFArrayRef, SecIdentityRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `identity` is null or
/// writable.
pub unsafe extern "C" fn SecIdentityCopyPreferred(
    _name: CFTypeRef,
    _key_usage_purpose: CFTypeRef,
    _keychain_list: CFTypeRef,
    identity: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `identity` is null or writable, as the caller states.
    unsafe { clear(identity) };
    std::ptr::null()
}

/// `OSStatus SecIdentityCopyPrivateKey(SecIdentityRef, SecKeyRef *)`.
///
/// # Safety
///
/// `identity` is null or an object this runtime allocated; `private_key` is null
/// or writable.
pub unsafe extern "C" fn SecIdentityCopyPrivateKey(
    _identity: CFTypeRef,
    private_key: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `private_key` is null or writable, as the caller states.
    unsafe { clear(private_key) };
    UNIMPLEMENTED
}

/// `OSStatus SecIdentityCreateWithCertificate(CFTypeRef, SecCertificateRef, SecIdentityRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `identity` is null or
/// writable.
pub unsafe extern "C" fn SecIdentityCreateWithCertificate(
    _keychain_or_array: CFTypeRef,
    _certificate: CFTypeRef,
    identity: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `identity` is null or writable, as the caller states.
    unsafe { clear(identity) };
    UNIMPLEMENTED
}

/// `CFTypeID SecIdentityGetTypeID(void)`.
///
/// Answered for real, as [`SecKeychainGetTypeID`] is.
///
/// # Safety
///
/// Takes no arguments.
pub unsafe extern "C" fn SecIdentityGetTypeID() -> usize {
    static CLASS: OnceLock<usize> = OnceLock::new();
    cached_type_id(c"__R3SecLegacyIdentity", &CLASS)
}

/// `OSStatus SecIdentitySetPreferred(SecIdentityRef, CFStringRef, CFArrayRef)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents.
pub unsafe extern "C" fn SecIdentitySetPreferred(
    _identity: CFTypeRef,
    _name: CFTypeRef,
    _key_usage_purpose: CFTypeRef,
) -> OSStatus {
    UNIMPLEMENTED
}

//
// SecAccess and SecACL: what a keychain item's access is described by. They only
// ever describe items that a keychain holds, and none is held here.

/// `CFArrayRef SecAccessCopyMatchingACLList(SecAccessRef, CFTypeRef)`.
///
/// # Safety
///
/// Both are null or as the Darwin API documents.
pub unsafe extern "C" fn SecAccessCopyMatchingACLList(
    _access: CFTypeRef,
    _authorization: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// `OSStatus SecAccessCreate(CFStringRef, CFArrayRef, SecAccessRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `access` is null or
/// writable.
pub unsafe extern "C" fn SecAccessCreate(
    _descriptor: CFTypeRef,
    _trusted_list: CFTypeRef,
    access: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `access` is null or writable, as the caller states.
    unsafe { clear(access) };
    UNIMPLEMENTED
}

/// `OSStatus SecACLCopyContents(SecACLRef, CFStringRef *, CFStringRef *)`.
///
/// # Safety
///
/// `acl` is null or an object this runtime allocated; both out-parameters are
/// null or writable.
pub unsafe extern "C" fn SecACLCopyContents(
    _acl: CFTypeRef,
    description: *mut CFTypeRef,
    prompt_selector: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: each out-parameter is null or writable, as the caller states.
    unsafe {
        clear(description);
        clear(prompt_selector);
    }
    UNIMPLEMENTED
}

/// `OSStatus SecACLSetContents(SecACLRef, CFStringRef, CFStringRef, SecKeychainPromptSelector)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents.
pub unsafe extern "C" fn SecACLSetContents(
    _acl: CFTypeRef,
    _description: CFTypeRef,
    _prompt_selector: CFTypeRef,
    _prompt_flags: u32,
) -> OSStatus {
    UNIMPLEMENTED
}

//
// SecAsn1: DER encoding and decoding. Refused as a group: the callers of it in
// this tree decode with the certificate reader in `trust`, and a second decoder
// that answered differently would be the one a signature check disagreed with.

/// `OSStatus SecAsn1CoderCreate(SecAsn1CoderRef *)`.
///
/// # Safety
///
/// `coder` is null or writable.
pub unsafe extern "C" fn SecAsn1CoderCreate(coder: *mut *mut c_void) -> OSStatus {
    // SAFETY: `coder` is null or writable, as the caller states.
    unsafe { clear(coder) };
    UNIMPLEMENTED
}

/// `OSStatus SecAsn1CoderRelease(SecAsn1CoderRef)`.
///
/// # Safety
///
/// `coder` is null or was returned by `SecAsn1CoderCreate`.
pub unsafe extern "C" fn SecAsn1CoderRelease(_coder: *mut c_void) -> OSStatus {
    UNIMPLEMENTED
}

/// `OSStatus SecAsn1Decode(SecAsn1CoderRef, const void *, size_t, const SecAsn1Template *, void *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents.
pub unsafe extern "C" fn SecAsn1Decode(
    _coder: *mut c_void,
    _src: *const u8,
    _len: u32,
    _templates: *const c_void,
    _dest: *mut c_void,
) -> OSStatus {
    UNIMPLEMENTED
}

/// `OSStatus SecAsn1EncodeItem(SecAsn1CoderRef, const void *, const SecAsn1Template *, SecAsn1Item *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents.
pub unsafe extern "C" fn SecAsn1EncodeItem(
    _coder: *mut c_void,
    _src: *const c_void,
    _templates: *const c_void,
    _dest: *mut c_void,
) -> OSStatus {
    UNIMPLEMENTED
}

//
// SecTransform: a chain of crypto steps executed together. Every entry point
// takes a transform or a key from one, neither of which is ever produced here,
// so the creation calls are what a caller reaches first and what refuses.

/// `SecTransformRef SecDecryptTransformCreate(SecKeyRef, CFErrorRef *)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated; `error` is null or
/// writable.
pub unsafe extern "C" fn SecDecryptTransformCreate(
    _key: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecTransformRef SecDigestTransformCreate(CFTypeRef, CFIndex, CFErrorRef *)`.
///
/// # Safety
///
/// `digest_type` is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecDigestTransformCreate(
    _digest_type: CFTypeRef,
    _digest_length: isize,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecTransformRef SecEncryptTransformCreate(SecKeyRef, CFErrorRef *)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated; `error` is null or
/// writable.
pub unsafe extern "C" fn SecEncryptTransformCreate(
    _key: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecTransformRef SecSignTransformCreate(SecKeyRef, CFErrorRef *)`.
///
/// # Safety
///
/// `key` is null or an object this runtime allocated; `error` is null or
/// writable.
pub unsafe extern "C" fn SecSignTransformCreate(
    _key: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `SecTransformRef SecVerifyTransformCreate(SecKeyRef, CFDataRef, CFErrorRef *)`.
///
/// # Safety
///
/// `key` and `signature` are null or as the Darwin API documents; `error` is
/// null or writable.
pub unsafe extern "C" fn SecVerifyTransformCreate(
    _key: CFTypeRef,
    _signature: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `CFTypeRef SecTransformExecute(SecTransformRef, CFErrorRef *)`.
///
/// # Safety
///
/// `transform` is null or an object this runtime allocated; `error` is null or
/// writable.
pub unsafe extern "C" fn SecTransformExecute(
    _transform: CFTypeRef,
    error: *mut CFTypeRef,
) -> CFTypeRef {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    std::ptr::null()
}

/// `Boolean SecTransformSetAttribute(SecTransformRef, CFStringRef, CFTypeRef, CFErrorRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `error` is null or
/// writable.
pub unsafe extern "C" fn SecTransformSetAttribute(
    _transform: CFTypeRef,
    _key: CFTypeRef,
    _value: CFTypeRef,
    error: *mut CFTypeRef,
) -> bool {
    // SAFETY: `error` is null or writable, as the caller states.
    unsafe { clear(error) };
    false
}

//
// Import and export: the wire formats a key or certificate is written in. No
// item here carries a key, and the certificate side is `codesign`'s and
// `trust`'s.

/// `OSStatus SecItemExport(CFTypeRef, SecExternalFormat, SecItemImportExportFlags, CFTypeRef, CFDataRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `exported_data` is null
/// or writable.
pub unsafe extern "C" fn SecItemExport(
    _item: CFTypeRef,
    _output_format: u32,
    _flags: u32,
    _key_params: CFTypeRef,
    exported_data: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `exported_data` is null or writable, as the caller states.
    unsafe { clear(exported_data) };
    UNIMPLEMENTED
}

/// `OSStatus SecItemImport(CFDataRef, CFStringRef, SecExternalFormat *, SecExternalItemType *, SecItemImportExportFlags, const SecItemImportExportKeyParameters *, CFArrayRef *)`.
///
/// # Safety
///
/// Every pointer is null or as the Darwin API documents; `input_format`,
/// `item_type` and `out_items` are null or writable.
pub unsafe extern "C" fn SecItemImport(
    _imported_data: CFTypeRef,
    _file_name_or_extension: CFTypeRef,
    input_format: *mut u32,
    item_type: *mut u32,
    _flags: u32,
    _key_params: CFTypeRef,
    out_items: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: each out-parameter is null or writable, as the caller states.
    unsafe {
        clear(input_format);
        clear(item_type);
        clear(out_items);
    }
    UNIMPLEMENTED
}

/// `OSStatus SecPKCS12Import(CFDataRef, CFDictionaryRef, CFArrayRef *)`.
///
/// # Safety
///
/// Both are null or as the Darwin API documents; `items` is null or writable.
pub unsafe extern "C" fn SecPKCS12Import(
    _pkcs12_data: CFTypeRef,
    _options: CFTypeRef,
    items: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `items` is null or writable, as the caller states.
    unsafe { clear(items) };
    UNIMPLEMENTED
}

//
// SecTrustedApplication: the programme an access control list names. Nothing
// here can be named as trusted, because nothing here holds a keychain entry to
// be trusted for.

/// `OSStatus SecTrustedApplicationCreateFromPath(const char *, SecTrustedApplicationRef *)`.
///
/// # Safety
///
/// `path` is null or a NUL-terminated string; `app` is null or writable.
pub unsafe extern "C" fn SecTrustedApplicationCreateFromPath(
    _path: *const u8,
    app: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `app` is null or writable, as the caller states.
    unsafe { clear(app) };
    UNIMPLEMENTED
}

/// `OSStatus SecTrustedApplicationCreateFromRequirement(const char *, SecRequirementRef, SecTrustedApplicationRef *)`.
///
/// # Safety
///
/// `description` is null or a C string; `requirement` is null or a
/// `SecRequirementRef`; `app` is null or writable.
pub unsafe extern "C" fn SecTrustedApplicationCreateFromRequirement(
    _description: *const std::ffi::c_char,
    _requirement: CFTypeRef,
    app: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `app` is null or writable, as the caller states.
    unsafe { clear(app) };
    UNIMPLEMENTED
}

//
// Codesign: the signing information of a code object.

/// `OSStatus SecCodeCopySigningInformation(SecStaticCodeRef, SecCSFlags, CFDictionaryRef *)`.
///
/// Refused even though `codesign` reads signatures: that reads a file's embedded
/// blob, and this asks a *running* code object, which this host cannot justify.
///
/// # Safety
///
/// `code` is null or an object this runtime allocated; `information` is null or
/// writable.
pub unsafe extern "C" fn SecCodeCopySigningInformation(
    _code: CFTypeRef,
    _flags: u32,
    information: *mut CFTypeRef,
) -> OSStatus {
    // SAFETY: `information` is null or writable, as the caller states.
    unsafe { clear(information) };
    UNIMPLEMENTED
}

//
// Policy: what a certificate is evaluated against. `trust` builds the basic
// X.509 policy; SSL has no evaluation behind it here, so neither of these
// produces a policy `SecTrustCreateWithCertificates` would accept.

/// `SecPolicyRef SecPolicyCreateSSL(Boolean, CFStringRef)`.
///
/// # Safety
///
/// `hostname` is null or a `CFString`.
pub unsafe extern "C" fn SecPolicyCreateSSL(_server: bool, _hostname: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `SecPolicyRef SecPolicyCreateWithProperties(CFTypeRef, CFDictionaryRef)`.
///
/// # Safety
///
/// Both are null or as the Darwin API documents.
pub unsafe extern "C" fn SecPolicyCreateWithProperties(
    _policy_identifier: CFTypeRef,
    _properties: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

exports::exports! {
    functions {
        "SecAccessCopyMatchingACLList" => SecAccessCopyMatchingACLList,
        "SecAccessCreate" => SecAccessCreate,
        "SecACLCopyContents" => SecACLCopyContents,
        "SecACLSetContents" => SecACLSetContents,
        "SecAsn1CoderCreate" => SecAsn1CoderCreate,
        "SecAsn1CoderRelease" => SecAsn1CoderRelease,
        "SecAsn1Decode" => SecAsn1Decode,
        "SecAsn1EncodeItem" => SecAsn1EncodeItem,
        "SecCodeCopySigningInformation" => SecCodeCopySigningInformation,
        "SecDecryptTransformCreate" => SecDecryptTransformCreate,
        "SecDigestTransformCreate" => SecDigestTransformCreate,
        "SecEncryptTransformCreate" => SecEncryptTransformCreate,
        "SecIdentityCopyCertificate" => SecIdentityCopyCertificate,
        "SecIdentityCopyPreferred" => SecIdentityCopyPreferred,
        "SecIdentityCopyPrivateKey" => SecIdentityCopyPrivateKey,
        "SecIdentityCreateWithCertificate" => SecIdentityCreateWithCertificate,
        "SecIdentityGetTypeID" => SecIdentityGetTypeID,
        "SecIdentitySetPreferred" => SecIdentitySetPreferred,
        "SecItemExport" => SecItemExport,
        "SecItemImport" => SecItemImport,
        "SecKeychainAddGenericPassword" => SecKeychainAddGenericPassword,
        "SecKeychainAddInternetPassword" => SecKeychainAddInternetPassword,
        "SecKeychainCopyDefault" => SecKeychainCopyDefault,
        "SecKeychainCopySearchList" => SecKeychainCopySearchList,
        "SecKeychainCreate" => SecKeychainCreate,
        "SecKeychainDelete" => SecKeychainDelete,
        "SecKeychainFindGenericPassword" => SecKeychainFindGenericPassword,
        "SecKeychainFindInternetPassword" => SecKeychainFindInternetPassword,
        "SecKeychainGetCSPHandle" => SecKeychainGetCSPHandle,
        "SecKeychainGetStatus" => SecKeychainGetStatus,
        "SecKeychainGetTypeID" => SecKeychainGetTypeID,
        "SecKeychainItemCopyAttributesAndData" => SecKeychainItemCopyAttributesAndData,
        "SecKeychainItemCopyKeychain" => SecKeychainItemCopyKeychain,
        "SecKeychainItemDelete" => SecKeychainItemDelete,
        "SecKeychainItemFreeAttributesAndData" => SecKeychainItemFreeAttributesAndData,
        "SecKeychainOpen" => SecKeychainOpen,
        "SecKeychainSearchCopyNext" => SecKeychainSearchCopyNext,
        "SecKeychainSearchCreateFromAttributes" => SecKeychainSearchCreateFromAttributes,
        "SecKeyCopyAttributes" => SecKeyCopyAttributes,
        "SecKeyCopyExternalRepresentation" => SecKeyCopyExternalRepresentation,
        "SecKeyCopyPublicKey" => SecKeyCopyPublicKey,
        "SecKeyCreateDecryptedData" => SecKeyCreateDecryptedData,
        "SecKeyCreateEncryptedData" => SecKeyCreateEncryptedData,
        "SecKeyCreateFromData" => SecKeyCreateFromData,
        "SecKeyCreateRandomKey" => SecKeyCreateRandomKey,
        "SecKeyCreateSignature" => SecKeyCreateSignature,
        "SecKeyCreateWithData" => SecKeyCreateWithData,
        "SecKeyGeneratePair" => SecKeyGeneratePair,
        "SecKeyGenerateSymmetric" => SecKeyGenerateSymmetric,
        "SecKeyGetBlockSize" => SecKeyGetBlockSize,
        "SecKeyGetCredentials" => SecKeyGetCredentials,
        "SecKeyGetCSSMKey" => SecKeyGetCSSMKey,
        "SecKeyIsAlgorithmSupported" => SecKeyIsAlgorithmSupported,
        "SecKeyVerifySignature" => SecKeyVerifySignature,
        "SecPKCS12Import" => SecPKCS12Import,
        "SecPolicyCreateSSL" => SecPolicyCreateSSL,
        "SecPolicyCreateWithProperties" => SecPolicyCreateWithProperties,
        "SecSignTransformCreate" => SecSignTransformCreate,
        "SecTransformExecute" => SecTransformExecute,
        "SecTransformSetAttribute" => SecTransformSetAttribute,
        "SecTrustedApplicationCreateFromPath" => SecTrustedApplicationCreateFromPath,
        "SecTrustedApplicationCreateFromRequirement" => SecTrustedApplicationCreateFromRequirement,
        "SecVerifyTransformCreate" => SecVerifyTransformCreate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_clears_every_out_parameter() {
        let mut keychain: CFTypeRef = 1 as CFTypeRef;
        let mut length = 7u32;
        let mut data: *mut c_void = std::ptr::dangling_mut::<c_void>();
        let mut item: CFTypeRef = 1 as CFTypeRef;
        // SAFETY: every out-parameter points at a live, initialised variable.
        let status = unsafe {
            SecKeychainFindGenericPassword(
                std::ptr::null(),
                0,
                std::ptr::null(),
                0,
                std::ptr::null(),
                &mut length,
                &mut data,
                &mut item,
            )
        };
        assert_eq!(status, UNIMPLEMENTED);
        assert_eq!(length, 0);
        assert!(data.is_null());
        assert!(item.is_null());

        // SAFETY: `keychain` is allocated and writable.
        assert_eq!(
            unsafe { SecKeychainCopyDefault(&mut keychain) },
            UNIMPLEMENTED
        );
        assert!(keychain.is_null());

        // `SecTrustedApplicationCreateFromRequirement` takes 3 args:
        // `(description, requirement, *mut app)` - must leave `requirement`
        // untouched and clear only `app`.
        let mut requirement_backing = 0x1234_usize;
        let mut app: CFTypeRef = 1 as CFTypeRef;
        // SAFETY: `requirement_backing` and `app` are live stack slots.
        assert_eq!(
            unsafe {
                SecTrustedApplicationCreateFromRequirement(
                    std::ptr::null(),
                    std::ptr::from_mut(&mut requirement_backing).cast(),
                    &mut app,
                )
            },
            UNIMPLEMENTED
        );
        assert_eq!(requirement_backing, 0x1234_usize);
        assert!(app.is_null());
    }

    /// A caller that passes no out-parameter at all is still refused, not
    /// dereferenced.
    #[test]
    fn a_null_out_parameter_is_not_written() {
        // SAFETY: the argument is null, which the contract allows.
        let status = unsafe { SecKeychainCopyDefault(std::ptr::null_mut()) };
        assert_eq!(status, UNIMPLEMENTED);
    }

    #[test]
    fn an_answered_type_id_is_the_registered_class() {
        // SAFETY: no arguments.
        let keychain = unsafe { SecKeychainGetTypeID() };
        assert_ne!(keychain, 0);
        // SAFETY: as above; the class is registered by the first call.
        assert_eq!(keychain, unsafe { SecKeychainGetTypeID() });

        // SAFETY: no arguments.
        let identity = unsafe { SecIdentityGetTypeID() };
        assert_ne!(identity, 0);
        assert_ne!(identity, keychain);

        let class = corefoundation::base::register(
            c"__R3SecLegacyKeychain",
            None,
            size_of::<usize>(),
            true,
        );
        // SAFETY: an instance of that class, laid out as its registration says.
        let object = unsafe { corefoundation::base::allocate::<usize>(class) };
        // SAFETY: an object of a registered type.
        assert_eq!(
            unsafe { corefoundation::api::CFGetTypeID(object as CFTypeRef) },
            keychain
        );
    }
}
