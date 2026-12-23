//! The `kSec*` globals the framework's headers declare.
//!
//! Each of these is a `CFStringRef` **variable**, not an object: a guest loads
//! the symbol's address out of its GOT and then loads the string out of *that*.
//! A symbol nothing defines binds to zero, so the guest's second load reads
//! address zero and faults inside its own code, naming no symbol at all - the
//! way Word died at `Netlib+0xcac` on `_kSecDigestSHA1`. See
//! [`corefoundation::base::global_cell`] for the other half of this.
//!
//! The *text* matters as much as the binding. A caller builds a query
//! dictionary keyed by these strings and this framework's own code reads it back
//! by the same strings (`keychain` looks up `"acct"`, `"svce"`, `"class"`), so a
//! table of symbol names would bind every caller and still answer nothing.
//!
//! Only the constants whose users have no module of their own live here.
//! `keychain` and `trust` keep the ones their code reads, next to the code that
//! reads them; this is the rest of what the Office frameworks import.
//!
//! FIXME (ACCURACY): the values are Apple's documented strings as recorded in
//! this table, not read back out of a running framework. The short attribute
//! codes and the digest names are observable and exact - `SecDigestTransform`
//! compares a caller's `kSecDigestTypeAttribute` against its own - while the
//! authentication types, the accessibility codes and the X.509 field OIDs are
//! best effort. None of those is read back by this runtime's own code, so a
//! wrong one is a caller's comparison failing to match, not a wrong answer.

#![allow(non_snake_case)]

/// Every constant this module publishes, as `(Mach-O symbol, string value)`.
///
/// Grouped by the header it comes from, because the groups are what a reader
/// checks against a header and the order within one is not interesting.
pub const KEYS: &[(&str, &str)] = &[
    // SecItem attributes. Apple's four-character codes, which are also the
    // names the on-disk keychain format uses; `keychain` matches on them.
    ("_kSecAttrAccess", "acl "),
    ("_kSecAttrAccessGroup", "agrp"),
    ("_kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly", "cku"),
    ("_kSecAttrAccessibleAlways", "dk"),
    ("_kSecAttrApplicationLabel", "alis"),
    ("_kSecAttrApplicationTag", "atag"),
    ("_kSecAttrAuthenticationType", "atyp"),
    ("_kSecAttrAuthenticationTypeDefault", "dflt"),
    ("_kSecAttrAuthenticationTypeHTMLForm", "http"),
    ("_kSecAttrAuthenticationTypeHTTPBasic", "http"),
    ("_kSecAttrAuthenticationTypeHTTPDigest", "httd"),
    ("_kSecAttrAuthenticationTypeMSN", "msna"),
    ("_kSecAttrAuthenticationTypeNTLM", "ntlm"),
    ("_kSecAttrCanDecrypt", "decr"),
    ("_kSecAttrCanDerive", "deri"),
    ("_kSecAttrCanEncrypt", "encr"),
    ("_kSecAttrCanSign", "sign"),
    ("_kSecAttrCanUnwrap", "unwr"),
    ("_kSecAttrCanVerify", "vrfy"),
    ("_kSecAttrCanWrap", "wrap"),
    ("_kSecAttrCreationDate", "cdat"),
    ("_kSecAttrCreator", "crtr"),
    ("_kSecAttrEffectiveKeySize", "esk "),
    ("_kSecAttrGeneric", "gena"),
    ("_kSecAttrIsExtractable", "extr"),
    ("_kSecAttrIsInvisible", "invi"),
    ("_kSecAttrIsNegative", "nega"),
    ("_kSecAttrIsPermanent", "perm"),
    ("_kSecAttrIsSensitive", "sens"),
    ("_kSecAttrIssuer", "issu"),
    ("_kSecAttrKeyClass", "kcls"),
    ("_kSecAttrKeyClassPrivate", "priv"),
    ("_kSecAttrKeyClassPublic", "publ"),
    ("_kSecAttrKeyClassSymmetric", "sym "),
    ("_kSecAttrKeySizeInBits", "bsiz"),
    ("_kSecAttrKeyType", "type"),
    ("_kSecAttrKeyType3DES", "3des"),
    ("_kSecAttrKeyTypeAES", "aes"),
    ("_kSecAttrKeyTypeDES", "des"),
    ("_kSecAttrKeyTypeECSECPrimeRandom", "ecdsa"),
    ("_kSecAttrKeyTypeRC2", "rc2"),
    ("_kSecAttrKeyTypeRC4", "rc4"),
    ("_kSecAttrKeyTypeRSA", "rsa"),
    ("_kSecAttrModificationDate", "mdat"),
    ("_kSecAttrPath", "path"),
    ("_kSecAttrPort", "port"),
    ("_kSecAttrProtocolHTTP", "http"),
    ("_kSecAttrProtocolHTTPS", "htps"),
    ("_kSecAttrPublicKeyHash", "hpky"),
    ("_kSecAttrRounds", "round"),
    ("_kSecAttrSecurityDomain", "sdmn"),
    ("_kSecAttrSynchronizable", "sync"),
    ("_kSecAttrTokenID", "tkid"),
    ("_kSecAttrTokenIDSecureEnclave", "tkid"),
    ("_kSecAttrType", "type"),
    // Item classes.
    ("_kSecClassCertificate", "cert"),
    ("_kSecClassIdentity", "idnt"),
    ("_kSecClassKey", "keys"),
    // Every key of a query that is not about the item's identity.
    ("_kSecMatchEmailAddressIfPresent", "m_EmailAddress"),
    ("_kSecMatchIssuers", "m_Issuers"),
    ("_kSecMatchPolicy", "m_Policy"),
    ("_kSecMatchSearchList", "m_SearchList"),
    ("_kSecMatchSubjectContains", "m_Subject"),
    ("_kSecMatchValidOnDate", "m_ValidOnDate"),
    ("_kSecPrivateKeyAttrs", "private"),
    ("_kSecUseAuthenticationUI", "u_AuthUI"),
    ("_kSecUseAuthenticationUISkip", "u_AuthUISkip"),
    ("_kSecUseDataProtectionKeychain", "nleg"),
    ("_kSecValueRef", "v_Ref"),
    // Import and export.
    ("_kSecImportExportPassphrase", "passphrase"),
    ("_kSecImportItemIdentity", "identity"),
    // A digest transform's attributes and the digests it names. Netlib builds a
    // descriptor table out of these at load time, which is why a null
    // `kSecDigestSHA1` was the first thing it faulted on.
    ("_kSecDigestTypeAttribute", "type"),
    ("_kSecDigestLengthAttribute", "digest-length"),
    ("_kSecDigestHMACKeyAttribute", "HMACKey"),
    ("_kSecDigestMD2", "MD2"),
    ("_kSecDigestMD4", "MD4"),
    ("_kSecDigestMD5", "MD5"),
    ("_kSecDigestSHA1", "SHA1"),
    ("_kSecDigestSHA2", "SHA2"),
    ("_kSecDigestHMACMD5", "HMAC-MD5"),
    ("_kSecInputIsAttributeName", "inputIs"),
    ("_kSecInputIsDigest", "digest"),
    // The cipher attributes a transform or a CSSM context is built from.
    ("_kSecModeCBCKey", "modeCBC"),
    ("_kSecModeECBKey", "modeECB"),
    ("_kSecPaddingKey", "padding"),
    ("_kSecPaddingOAEPKey", "OAEP"),
    ("_kSecPaddingPKCS1Key", "PKCS1"),
    // `SecKey` algorithms. Apple spells each as its symbol without the
    // `kSecKeyAlgorithm` prefix, and a caller passes the constant, never the
    // string, so the two only have to agree with each other.
    (
        "_kSecKeyAlgorithmECDSASignatureDigestX962SHA256",
        "ecdsaSignatureDigestX962SHA256",
    ),
    (
        "_kSecKeyAlgorithmECDSASignatureMessageX962SHA256",
        "ecdsaSignatureMessageX962SHA256",
    ),
    (
        "_kSecKeyAlgorithmRSAEncryptionOAEPSHA1",
        "rsaEncryptionOAEPSHA1",
    ),
    (
        "_kSecKeyAlgorithmRSAEncryptionOAEPSHA1AESGCM",
        "rsaEncryptionOAEPSHA1AESGCM",
    ),
    (
        "_kSecKeyAlgorithmRSAEncryptionOAEPSHA256",
        "rsaEncryptionOAEPSHA256",
    ),
    (
        "_kSecKeyAlgorithmRSAEncryptionOAEPSHA256AESGCM",
        "rsaEncryptionOAEPSHA256AESGCM",
    ),
    ("_kSecKeyAlgorithmRSAEncryptionPKCS1", "rsaEncryptionPKCS1"),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA1",
        "rsaSignatureDigestPKCS1v15SHA1",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA224",
        "rsaSignatureDigestPKCS1v15SHA224",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA256",
        "rsaSignatureDigestPKCS1v15SHA256",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA384",
        "rsaSignatureDigestPKCS1v15SHA384",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPKCS1v15SHA512",
        "rsaSignatureDigestPKCS1v15SHA512",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA1",
        "rsaSignatureDigestPSSSHA1",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA256",
        "rsaSignatureDigestPSSSHA256",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA384",
        "rsaSignatureDigestPSSSHA384",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureDigestPSSSHA512",
        "rsaSignatureDigestPSSSHA512",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA1",
        "rsaSignatureMessagePKCS1v15SHA1",
    ),
    (
        "_kSecKeyAlgorithmRSASignatureMessagePKCS1v15SHA256",
        "rsaSignatureMessagePKCS1v15SHA256",
    ),
    // Policies, as an OID string where Apple's constant names one.
    ("_kSecPolicyAppleSMIME", "1.2.840.113635.100.1.8"),
    ("_kSecPolicyName", "SecPolicyName"),
    // The X.509 fields `SecCertificateCopyValues` reports beyond the two
    // `trust` already publishes.
    (
        "_kSecOIDX509V1ValidityNotBefore",
        "2.16.840.1.113741.2.1.1.1.13",
    ),
    (
        "_kSecOIDX509V1ValidityNotAfter",
        "2.16.840.1.113741.2.1.1.1.14",
    ),
    // `SecCodeCopySigningInformation`'s keys.
    ("_kSecCodeInfoIdentifier", "identifier"),
    ("_kSecCodeInfoCertificates", "certificates"),
    ("_kSecCodeInfoEntitlementsDict", "entitlements-dict"),
    ("_kSecCodeInfoPList", "info.plist"),
    ("_kSecCodeInfoTeamIdentifier", "teamid"),
    // The one ACL authorization this tree's callers name.
    ("_kSecACLAuthorizationDecrypt", "decrypt"),
];

#[cfg(test)]
mod tests {
    use super::*;

    /// Two symbols with one spelling is the failure that cannot be allowed:
    /// `global_cell` would intern them to one cell, and the loader would bind
    /// whichever `provide` ran last.
    #[test]
    fn no_symbol_is_declared_twice() {
        let mut seen = std::collections::BTreeSet::new();
        for (symbol, _) in KEYS {
            assert!(seen.insert(*symbol), "{symbol} is declared twice");
        }
    }

    #[test]
    fn sec_item_query_keys_have_unique_bindings() {
        for (symbol, expected) in [
            ("_kSecMatchPolicy", "m_Policy"),
            ("_kSecUseAuthenticationUI", "u_AuthUI"),
            ("_kSecUseAuthenticationUISkip", "u_AuthUISkip"),
        ] {
            let mut matches = KEYS
                .iter()
                .chain(crate::keychain::KEYS)
                .chain(crate::trust::KEYS)
                .filter(|(name, _)| *name == symbol);
            assert_eq!(matches.next(), Some(&(symbol, expected)));
            assert_eq!(matches.next(), None);
        }
    }

    /// The two that a caller compares against its own copies have to be what
    /// Apple says, because the comparison is on the text and not on the object.
    #[test]
    fn the_digest_names_are_what_a_transform_compares() {
        let value = |symbol: &str| {
            KEYS.iter()
                .find(|(name, _)| *name == symbol)
                .map(|(_, text)| *text)
                .expect("a declared constant")
        };
        assert_eq!(value("_kSecDigestSHA1"), "SHA1");
        assert_eq!(value("_kSecDigestSHA2"), "SHA2");
        assert_eq!(value("_kSecDigestTypeAttribute"), "type");
        // `keychain` reads its queries back by these three, so the attribute
        // table and that module have to agree.
        assert_eq!(value("_kSecAttrAccess"), "acl ");
    }

    /// The cell a guest loads through is not the object, and the dereference
    /// after the load is the exact sequence that faulted at `Netlib+0xcac`:
    /// `movq _kSecDigestSHA1(%rip), %rax; movq (%rax), %rax`. A table entry that
    /// exists but publishes a null cell would fault the same way.
    #[test]
    fn every_constant_is_a_cell_holding_a_string() {
        objc::bootstrap();
        let symbols = crate::data_symbols();
        let cell = |name: &str| {
            symbols
                .iter()
                .find(|(declared, _)| declared == name)
                .map(|(_, address)| *address)
                .unwrap_or_else(|| panic!("{name} is not published"))
        };
        for name in [
            "_kSecDigestSHA1",
            "_kSecDigestSHA2",
            "_kSecDigestMD5",
            "_kSecAttrKeyTypeAES",
            "_kSecMatchLimitAll",
        ] {
            let cell = cell(name);
            assert_ne!(cell, 0, "{name} has no cell");
            // SAFETY: a cell this crate published, which holds a pointer - the
            // guest's own load, done here so the test can read the result.
            let object = unsafe { *(cell as *const u64) } as corefoundation::base::CFTypeRef;
            assert!(!object.is_null(), "{name} is null once loaded");
            // SAFETY: a string this runtime interned for the constant.
            assert!(
                unsafe { corefoundation::string::as_string(object) }.is_some(),
                "{name} holds something that is not a string"
            );
        }
    }

    /// The three a caller compares against its own copies, read the way a guest
    /// reads them: the published cell, dereferenced, then the text.
    #[test]
    fn sec_item_query_keys_load_as_their_text() {
        objc::bootstrap();
        let symbols = crate::data_symbols();
        for (name, expected) in [
            ("_kSecMatchPolicy", "m_Policy"),
            ("_kSecUseAuthenticationUI", "u_AuthUI"),
            ("_kSecUseAuthenticationUISkip", "u_AuthUISkip"),
        ] {
            let (_, address) = symbols
                .iter()
                .find(|(declared, _)| declared == name)
                .unwrap_or_else(|| panic!("{name} is not published"));
            // SAFETY: a cell this crate published, which holds a pointer.
            let object = unsafe { *(*address as *const u64) } as corefoundation::base::CFTypeRef;
            // SAFETY: a string this runtime interned for the constant.
            let text = unsafe { corefoundation::string::as_string(object) }
                .unwrap_or_else(|| panic!("{name} is not a string"));
            assert_eq!(text.utf8(), expected.as_bytes(), "{name}");
        }
    }
}
