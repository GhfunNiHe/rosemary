#![allow(non_snake_case)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use corefoundation::base::CFTypeRef;

/// `OSStatus`, in the values these calls answer with.
pub(crate) type OSStatus = i32;
pub(crate) const SUCCESS: OSStatus = 0;
/// `errSecIO`.
pub(crate) const IO: OSStatus = -36;
/// `errSecItemNotFound`.
pub(crate) const ITEM_NOT_FOUND: OSStatus = -25300;
/// `errSecDuplicateItem`.
pub(crate) const DUPLICATE_ITEM: OSStatus = -25299;
/// `errSecParam`.
pub(crate) const PARAM: OSStatus = -50;

/// The attribute names a query is built from, as their documented string
/// values.
///
/// The values matter and are not the symbol names: `kSecClass` is the string
/// `"class"`, and a caller that builds its query dictionary by hand - or reads
/// one back - uses the string. Published as data as well, because each is a
/// `CFStringRef` **variable**: unbound it binds to zero and the guest's
/// `CFDictionarySetValue` key is address zero.
pub const KEYS: &[(&str, &str)] = &[
    ("_kSecClass", "class"),
    ("_kSecClassGenericPassword", "genp"),
    ("_kSecClassInternetPassword", "inet"),
    ("_kSecAttrService", "svce"),
    ("_kSecAttrAccount", "acct"),
    ("_kSecAttrServer", "srvr"),
    ("_kSecAttrProtocol", "ptcl"),
    ("_kSecAttrProtocolFTPProxy", "ftpx"),
    ("_kSecAttrProtocolHTTPProxy", "htpx"),
    ("_kSecAttrProtocolHTTPSProxy", "htsx"),
    ("_kSecAttrLabel", "labl"),
    ("_kSecAttrAccessible", "pdmn"),
    ("_kSecAttrAccessibleAfterFirstUnlock", "ck"),
    ("_kSecAttrAccessibleWhenUnlocked", "ak"),
    ("_kSecValueData", "v_Data"),
    ("_kSecReturnData", "r_Data"),
    ("_kSecReturnAttributes", "r_Attributes"),
    ("_kSecMatchLimit", "m_Limit"),
    ("_kSecMatchLimitOne", "m_LimitOne"),
    ("_kSecMatchLimitAll", "m_LimitAll"),
    ("_kSecReturnRef", "r_Ref"),
    ("_kSecAttrComment", "icmt"),
    ("_kSecAttrDescription", "desc"),
    ("_kSecKeyAlgorithmRSAEncryptionRaw", "algid:encrypt:RSA:raw"),
    ("_kSecTransformInputAttributeName", "INPUT"),
    // Item, key and code-signing dictionary keys.
    ("_kSecAttrAccessControl", "accc"),
    ("_kSecAttrAccessGroup", "agrp"),
    ("_kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly", "cku"),
    ("_kSecAttrAccessibleWhenUnlockedThisDeviceOnly", "aku"),
    ("_kSecAttrApplicationLabel", "klbl"),
    ("_kSecAttrApplicationTag", "atag"),
    ("_kSecAttrCanSign", "sign"),
    ("_kSecAttrCreationDate", "cdat"),
    ("_kSecAttrIsPermanent", "perm"),
    ("_kSecAttrKeySizeInBits", "bsiz"),
    ("_kSecAttrKeyType", "type"),
    ("_kSecAttrKeyTypeECSECPrimeRandom", "73"),
    ("_kSecAttrModificationDate", "mdat"),
    ("_kSecAttrSynchronizable", "sync"),
    ("_kSecAttrTokenID", "tkid"),
    ("_kSecAttrTokenIDSecureEnclave", "com.apple.setoken"),
    ("_kSecAttrType", "type"),
    ("_kSecCFErrorResourceAltered", "SecCSResourceAltered"),
    ("_kSecCFErrorResourceMissing", "SecCSResourceMissing"),
    ("_kSecClassCertificate", "cert"),
    ("_kSecClassIdentity", "idnt"),
    ("_kSecClassKey", "keys"),
    ("_kSecCodeInfoCertificates", "certificates"),
    ("_kSecCodeInfoMainExecutable", "main-executable"),
    ("_kSecCodeInfoPList", "info-plist"),
    ("_kSecCodeInfoUnique", "unique"),
    ("_kSecCodeSignerEntitlements", "entitlements"),
    ("_kSecCodeSignerFlags", "flags"),
    ("_kSecCodeSignerIdentity", "signer"),
    ("_kSecGuestAttributeAudit", "audit"),
    ("_kSecGuestAttributeDynamicCode", "dynamicCode"),
    (
        "_kSecGuestAttributeDynamicCodeInfoPlist",
        "dynamicCodeInfoPlist",
    ),
    ("_kSecGuestAttributePid", "pid"),
    (
        "_kSecKeyAlgorithmECDSASignatureDigestX962SHA1",
        "algid:sign:ECDSA:digest-X962:SHA1",
    ),
    (
        "_kSecKeyAlgorithmECDSASignatureDigestX962SHA256",
        "algid:sign:ECDSA:digest-X962:SHA256",
    ),
    (
        "_kSecKeyAlgorithmECDSASignatureDigestX962SHA384",
        "algid:sign:ECDSA:digest-X962:SHA384",
    ),
    (
        "_kSecKeyAlgorithmECDSASignatureDigestX962SHA512",
        "algid:sign:ECDSA:digest-X962:SHA512",
    ),
    (
        "_kSecKeyAlgorithmECDSASignatureMessageX962SHA256",
        "algid:sign:ECDSA:message-X962:SHA256",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA1",
        "algid:sign:RSA:digest-PKCS1v15:SHA1",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA256",
        "algid:sign:RSA:digest-PKCS1v15:SHA256",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA384",
        "algid:sign:RSA:digest-PKCS1v15:SHA384",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA512",
        "algid:sign:RSA:digest-PKCS1v15:SHA512",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA256",
        "algid:sign:RSA:digest-PSS:SHA256:SHA256:32",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA384",
        "algid:sign:RSA:digest-PSS:SHA384:SHA384:48",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA512",
        "algid:sign:RSA:digest-PSS:SHA512:SHA512:64",
    ),
    ("_kSecKeyAlgorithmRSASignatureRaw", "algid:sign:RSA:raw"),
    ("_kSecPrivateKeyAttrs", "private"),
    ("_kSecReturnPersistentRef", "r_PersistentRef"),
    ("_kSecUseAuthenticationContext", "u_AuthCtx"),
    ("_kSecUseDataProtectionKeychain", "nleg"),
    ("_kSecValueRef", "v_Ref"),
];

/// What identifies an item: its class, its service and its account.
///
/// Not the whole attribute set. Apple's primary key for a generic password is
/// exactly these, and an item that matched on more would be one a caller could
/// never find again after storing it with a label it did not repeat.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct Identity {
    class: String,
    pub(crate) service: String,
    pub(crate) account: String,
}

impl Identity {
    pub(crate) fn generic(service: String, account: String) -> Self {
        Self {
            class: "genp".to_string(),
            service,
            account,
        }
    }
}

#[derive(Default)]
struct StoreState {
    loaded: bool,
    items: BTreeMap<Identity, Vec<u8>>,
}

impl StoreState {
    fn load(&mut self, path: &Path) -> Result<&mut BTreeMap<Identity, Vec<u8>>, OSStatus> {
        if !self.loaded {
            self.items = load_from(path)?;
            self.loaded = true;
        }
        Ok(&mut self.items)
    }
}

static ITEMS: Mutex<StoreState> = Mutex::new(StoreState {
    loaded: false,
    items: BTreeMap::new(),
});

fn items() -> std::sync::MutexGuard<'static, StoreState> {
    ITEMS.lock().unwrap_or_else(|e| e.into_inner())
}

/// The first generic password matching the names given; `None` matches any.
pub(crate) fn find_generic(
    service: Option<&str>,
    account: Option<&str>,
) -> Result<Option<(Identity, Vec<u8>)>, OSStatus> {
    let mut store = items();
    Ok(store
        .load(&store_path())?
        .iter()
        .find(|(identity, _)| {
            identity.class == "genp"
                && service.is_none_or(|service| identity.service == service)
                && account.is_none_or(|account| identity.account == account)
        })
        .map(|(identity, value)| (identity.clone(), value.clone())))
}

/// Store `value`, or return `DUPLICATE_ITEM` / `IO` without mutating state.
pub(crate) fn add(identity: Identity, value: Vec<u8>) -> Result<(), OSStatus> {
    let mut store = items();
    add_at(&store_path(), &mut store, identity, value)
}

/// Delete the item, or return `ITEM_NOT_FOUND` / `IO` without mutating state.
pub(crate) fn remove(identity: &Identity) -> Result<(), OSStatus> {
    let mut store = items();
    remove_at(&store_path(), &mut store, identity)
}

/// Update an existing item, or return `ITEM_NOT_FOUND` / `IO` without mutating state.
pub(crate) fn update(identity: Identity, value: Vec<u8>) -> Result<(), OSStatus> {
    let mut store = items();
    update_at(&store_path(), &mut store, identity, value)
}

fn add_at(
    path: &Path,
    store: &mut StoreState,
    identity: Identity,
    value: Vec<u8>,
) -> Result<(), OSStatus> {
    let items = store.load(path)?;
    if items.contains_key(&identity) {
        return Err(DUPLICATE_ITEM);
    }
    items.insert(identity.clone(), value);
    if let Err(status) = save_to(path, items) {
        items.remove(&identity);
        return Err(status);
    }
    Ok(())
}

fn remove_at(path: &Path, store: &mut StoreState, identity: &Identity) -> Result<(), OSStatus> {
    let items = store.load(path)?;
    let Some(previous) = items.remove(identity) else {
        return Err(ITEM_NOT_FOUND);
    };
    if let Err(status) = save_to(path, items) {
        items.insert(identity.clone(), previous);
        return Err(status);
    }
    Ok(())
}

fn update_at(
    path: &Path,
    store: &mut StoreState,
    identity: Identity,
    value: Vec<u8>,
) -> Result<(), OSStatus> {
    let items = store.load(path)?;
    let Some(slot) = items.get_mut(&identity) else {
        return Err(ITEM_NOT_FOUND);
    };
    let previous = std::mem::replace(slot, value);
    if let Err(status) = save_to(path, items) {
        items.insert(identity, previous);
        return Err(status);
    }
    Ok(())
}

fn store_path() -> PathBuf {
    foundation::host_home_directory().join("Library/Keychains/rosemary-items.tsv")
}

/// Tab-separated, with the value hex-encoded.
///
/// Hex rather than raw bytes because the value is a `CFData` and may hold
/// anything, including a tab, a newline or a zero - and the three fields around
/// it are the identity, which must stay readable for the file to be debuggable.
fn load_from(path: &Path) -> Result<BTreeMap<Identity, Vec<u8>>, OSStatus> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(_) => return Err(IO),
    };
    Ok(text
        .lines()
        .filter_map(|line| {
            let mut f = line.split('\t');
            let identity = Identity {
                class: f.next()?.to_string(),
                service: f.next()?.to_string(),
                account: f.next()?.to_string(),
            };
            Some((identity, from_hex(f.next()?)?))
        })
        .collect())
}

fn save_to(path: &Path, items: &BTreeMap<Identity, Vec<u8>>) -> Result<(), OSStatus> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    let mut text = String::new();
    for (identity, value) in items {
        text.push_str(&format!(
            "{}\t{}\t{}\t{}\n",
            identity.class,
            identity.service,
            identity.account,
            to_hex(value)
        ));
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|_| IO)?;
    }
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("rosemary-items.tsv");
    let temp = path.with_file_name(format!(".{name}.{}.{seq}.tmp", std::process::id()));
    if std::fs::write(&temp, &text).is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err(IO);
    }
    if std::fs::rename(&temp, path).is_err() {
        let _ = std::fs::remove_file(&temp);
        return Err(IO);
    }
    Ok(())
}

fn to_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn from_hex(text: &str) -> Option<Vec<u8>> {
    if !text.len().is_multiple_of(2) {
        return None;
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).ok())
        .collect()
}

/// The value at `key` in `query`, as text.
///
/// # Safety
///
/// `query` must be null or a `CFDictionary`.
unsafe fn attribute(query: CFTypeRef, key: &str) -> Option<String> {
    let name = foundation::string::from_str(key);
    // SAFETY: the caller's obligation for `query`; `name` is a live string.
    let value = unsafe { corefoundation::api::CFDictionaryGetValue(query, name as CFTypeRef) };
    // SAFETY: a fresh string this call owns.
    unsafe { corefoundation::api::CFRelease(name as CFTypeRef) };
    if value.is_null() {
        return None;
    }
    // SAFETY: whatever the caller stored, read as a string.
    let bytes = unsafe { foundation::string::bytes(value as objc::object::Id) };
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// # Safety
///
/// `query` must be null or a `CFDictionary`.
unsafe fn identity_of(query: CFTypeRef) -> Identity {
    Identity {
        class: unsafe { attribute(query, "class") }.unwrap_or_else(|| "genp".to_string()),
        service: unsafe { attribute(query, "svce") }.unwrap_or_default(),
        account: unsafe { attribute(query, "acct") }.unwrap_or_default(),
    }
}

/// The bytes of the `kSecValueData` in `query`, if it has one.
///
/// # Safety
///
/// `query` must be null or a `CFDictionary`.
unsafe fn value_data(query: CFTypeRef) -> Option<Vec<u8>> {
    let name = foundation::string::from_str("v_Data");
    let value = unsafe { corefoundation::api::CFDictionaryGetValue(query, name as CFTypeRef) };
    // SAFETY: a fresh string this call owns.
    unsafe { corefoundation::api::CFRelease(name as CFTypeRef) };
    if value.is_null() {
        return None;
    }
    // A `CFData` or a string, and **type-checked** rather than read as bytes on
    // the strength of the key it was under. `CFDataGetLength` on an object that
    // is not a `CFData` reads a length out of another type's field, and the
    // first thing done with a length is to allocate it: the failure is
    // `memory allocation of 140733193388032 bytes failed`, in this runtime,
    // nowhere near the call that passed the wrong object.
    //
    // SAFETY: the caller's obligation; both accessors answer `None` for an
    // object of the wrong class.
    if let Some(data) = unsafe { corefoundation::collections::data(value) } {
        return Some(data.clone());
    }
    // SAFETY: as above - answers empty for anything that is not a string.
    let text = unsafe { foundation::string::bytes(value as objc::object::Id) };
    (!text.is_empty()).then_some(text)
}

/// `OSStatus SecItemAdd(CFDictionaryRef attributes, CFTypeRef *result)`.
///
/// `errSecDuplicateItem` for an identity already stored, which is Apple's
/// answer and the one a caller branches on to decide between `SecItemAdd` and
/// `SecItemUpdate`.
///
/// # Safety
///
/// `attributes` is null or a `CFDictionary`; `result` is null or writable.
pub unsafe extern "C" fn SecItemAdd(attributes: CFTypeRef, result: *mut CFTypeRef) -> OSStatus {
    if !result.is_null() {
        // Nothing is returned: `kSecReturnData` on an *add* asks for the item
        // back, and this store has nothing to say about it that the caller did
        // not just provide.
        unsafe { result.write(std::ptr::null_mut()) };
    }
    if attributes.is_null() {
        return PARAM;
    }
    let identity = unsafe { identity_of(attributes) };
    let Some(data) = (unsafe { value_data(attributes) }) else {
        return PARAM;
    };
    match add(identity, data) {
        Ok(()) => SUCCESS,
        Err(status) => status,
    }
}

/// `OSStatus SecItemCopyMatching(CFDictionaryRef query, CFTypeRef *result)`.
///
/// Answers the item's data when `kSecReturnData` asked for it. A caller that
/// asked for attributes instead gets `errSecItemNotFound` rather than a
/// fabricated dictionary: the attributes this store keeps are the three it was
/// given, and handing those back as though they were the item's would tell a
/// caller its creation date and accessibility were things it could rely on.
///
/// # Safety
///
/// As [`SecItemAdd`].
pub unsafe extern "C" fn SecItemCopyMatching(query: CFTypeRef, result: *mut CFTypeRef) -> OSStatus {
    if !result.is_null() {
        unsafe { result.write(std::ptr::null_mut()) };
    }
    if query.is_null() {
        return PARAM;
    }
    let identity = unsafe { identity_of(query) };
    let data = {
        let mut store = items();
        let items = match store.load(&store_path()) {
            Ok(items) => items,
            Err(status) => return status,
        };
        items.get(&identity).cloned()
    };
    let Some(data) = data else {
        return ITEM_NOT_FOUND;
    };
    if result.is_null() {
        // A query with no out parameter is asking only whether the item is
        // there, which it is.
        return SUCCESS;
    }
    let object = corefoundation::collections::new_data(data);
    // SAFETY: a `Copy`, so the caller owns what it is handed.
    unsafe { result.write(object) };
    SUCCESS
}

/// `OSStatus SecItemDelete(CFDictionaryRef query)`.
///
/// # Safety
///
/// `query` is null or a `CFDictionary`.
pub unsafe extern "C" fn SecItemDelete(query: CFTypeRef) -> OSStatus {
    if query.is_null() {
        return PARAM;
    }
    let identity = unsafe { identity_of(query) };
    match remove(&identity) {
        Ok(()) => SUCCESS,
        Err(status) => status,
    }
}

/// `OSStatus SecItemUpdate(CFDictionaryRef query, CFDictionaryRef changes)`.
///
/// Only the value changes. An update that renamed the account would move the
/// item to an identity the caller did not ask about, and no caller in this tree
/// sends one.
///
/// # Safety
///
/// Both are null or `CFDictionary`s.
pub unsafe extern "C" fn SecItemUpdate(query: CFTypeRef, changes: CFTypeRef) -> OSStatus {
    if query.is_null() || changes.is_null() {
        return PARAM;
    }
    let identity = unsafe { identity_of(query) };
    let Some(data) = (unsafe { value_data(changes) }) else {
        return PARAM;
    };
    match update(identity, data) {
        Ok(()) => SUCCESS,
        Err(status) => status,
    }
}

exports::exports! {
    functions {
        "SecItemAdd" => SecItemAdd,
        "SecItemCopyMatching" => SecItemCopyMatching,
        "SecItemDelete" => SecItemDelete,
        "SecItemUpdate" => SecItemUpdate,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_round_trips_every_byte() {
        let bytes: Vec<u8> = (0..=255u8).collect();
        assert_eq!(from_hex(&to_hex(&bytes)), Some(bytes));
    }

    /// An odd-length line is a truncated file, not an item with half a byte.
    #[test]
    fn a_malformed_value_is_refused_rather_than_half_read() {
        assert_eq!(from_hex("abc"), None);
        assert_eq!(from_hex("zz"), None);
    }

    #[test]
    fn persistence_failure_returns_io_without_mutating_memory() {
        let blocker =
            std::env::temp_dir().join(format!("rosemary-keychain-blocker-{}", std::process::id()));
        std::fs::write(&blocker, b"not-a-directory").unwrap();
        let bad_path = blocker.join("items.tsv");

        let mut map = BTreeMap::new();
        let existing = Identity::generic("svc".to_string(), "existing".to_string());
        let added = Identity::generic("svc".to_string(), "added".to_string());
        map.insert(existing.clone(), b"before".to_vec());
        let mut store = StoreState {
            loaded: true,
            items: map,
        };

        assert_eq!(
            add_at(&bad_path, &mut store, added.clone(), b"new".to_vec()),
            Err(IO)
        );
        assert!(!store.items.contains_key(&added));

        assert_eq!(
            update_at(&bad_path, &mut store, existing.clone(), b"after".to_vec()),
            Err(IO)
        );
        assert_eq!(
            store.items.get(&existing).map(Vec::as_slice),
            Some(b"before".as_slice())
        );

        assert_eq!(remove_at(&bad_path, &mut store, &existing), Err(IO));
        assert_eq!(
            store.items.get(&existing).map(Vec::as_slice),
            Some(b"before".as_slice())
        );

        let _ = std::fs::remove_file(&blocker);
    }

    #[test]
    fn failed_initial_load_refuses_mutations_and_retries() {
        let dir = std::env::temp_dir().join(format!(
            "rosemary-keychain-load-retry-{}",
            std::process::id()
        ));
        let path = dir.join("items.tsv");
        let existing = Identity::generic("svc".to_string(), "existing".to_string());
        let added = Identity::generic("svc".to_string(), "added".to_string());
        let mut persisted = BTreeMap::new();
        persisted.insert(existing.clone(), b"before".to_vec());
        save_to(&path, &persisted).unwrap();
        let before = std::fs::read(&path).unwrap();
        let mut store = StoreState::default();

        assert_eq!(load_from(&dir), Err(IO));
        assert_eq!(store.load(&dir), Err(IO));
        assert!(!store.loaded);
        assert_eq!(
            add_at(&dir, &mut store, added.clone(), b"new".to_vec()),
            Err(IO)
        );
        assert!(!store.loaded);
        assert_eq!(
            update_at(&dir, &mut store, existing.clone(), b"after".to_vec()),
            Err(IO)
        );
        assert!(!store.loaded);
        assert_eq!(remove_at(&dir, &mut store, &existing), Err(IO));
        assert!(!store.loaded);
        assert!(store.items.is_empty());
        assert!(dir.is_dir());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        assert_eq!(
            add_at(&path, &mut store, added.clone(), b"new".to_vec()),
            Ok(())
        );
        assert!(store.loaded);
        persisted.insert(added, b"new".to_vec());
        assert_eq!(store.items, persisted);
        assert_eq!(load_from(&path), Ok(persisted));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn atomic_store_round_trips_add_update_and_remove() {
        let dir = std::env::temp_dir().join(format!(
            "rosemary-keychain-roundtrip-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("items.tsv");
        let id = Identity::generic("svc".to_string(), "acct".to_string());
        let mut store = StoreState::default();

        assert_eq!(load_from(&path), Ok(BTreeMap::new()));
        assert_eq!(
            add_at(&path, &mut store, id.clone(), b"one".to_vec()),
            Ok(())
        );
        assert_eq!(
            load_from(&path).unwrap().get(&id).map(Vec::as_slice),
            Some(b"one".as_slice())
        );

        assert_eq!(
            update_at(&path, &mut store, id.clone(), b"two".to_vec()),
            Ok(())
        );
        assert_eq!(
            load_from(&path).unwrap().get(&id).map(Vec::as_slice),
            Some(b"two".as_slice())
        );

        assert_eq!(remove_at(&path, &mut store, &id), Ok(()));
        assert!(load_from(&path).unwrap().is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
