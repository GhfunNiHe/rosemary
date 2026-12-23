//! Uniform Type Identifiers by tag: the common types' MIME types and filename
//! extensions. CoreServices' UTType API answers from this table, and so do
//! URL type identifiers here, so the two cannot disagree.
//!
//! CoreServices can supply the main bundle's extensions without a dependency
//! cycle. Tags with no declaration get reversible dynamic identifiers.

use crate::string::encoding;

/// Called only for extensions not in the system table.
pub type ExtensionResolver = fn(&str) -> Option<String>;
static EXTENSION_RESOLVER: std::sync::OnceLock<ExtensionResolver> = std::sync::OnceLock::new();

/// Install the process-wide resolver, not a snapshot of the main bundle.
pub fn register_extension_resolver(resolver: ExtensionResolver) {
    EXTENSION_RESOLVER.get_or_init(|| resolver);
}

/// `kUTTagClassMIMEType`, `kUTTagClassFilenameExtension` and `kUTTagClassOSType`
/// - the same characters published by the framework string globals, which is
/// what is compared.
pub const MIME_TYPE: &str = "public.mime-type";
pub const FILENAME_EXTENSION: &str = "public.filename-extension";
pub const OS_TYPE: &str = "com.apple.ostype";

/// Identifier, preferred MIME type, preferred extension.
pub type Row = (&'static str, &'static str, &'static str);

pub const TYPES: &[Row] = &[
    // `.txt` is plain text on a Mac, so that row comes first: the first row
    // with a tag is the type the tag names.
    ("public.plain-text", "text/plain", "txt"),
    ("public.utf8-plain-text", "text/plain;charset=utf-8", "txt"),
    (
        "public.utf16-plain-text",
        "text/plain;charset=utf-16",
        "txt",
    ),
    (
        "public.utf16-external-plain-text",
        "text/plain;charset=utf-16",
        "txt",
    ),
    ("public.html", "text/html", "html"),
    ("public.rtf", "text/rtf", "rtf"),
    ("com.apple.rtfd", "", "rtfd"),
    ("com.apple.flat-rtfd", "application/x-rtfd", "rtfd"),
    (
        "com.apple.webarchive",
        "application/x-webarchive",
        "webarchive",
    ),
    ("public.url", "text/uri-list", "url"),
    ("public.png", "image/png", "png"),
    ("public.jpeg", "image/jpeg", "jpeg"),
    ("public.jpeg-2000", "image/jp2", "jp2"),
    ("com.compuserve.gif", "image/gif", "gif"),
    ("public.tiff", "image/tiff", "tiff"),
    ("com.microsoft.bmp", "image/bmp", "bmp"),
    ("com.microsoft.ico", "image/vnd.microsoft.icon", "ico"),
    ("com.apple.pict", "image/pict", "pict"),
    ("com.apple.quicktime-movie", "video/quicktime", "mov"),
    ("public.json", "application/json", "json"),
    ("com.adobe.pdf", "application/pdf", "pdf"),
    ("public.zip-archive", "application/zip", "zip"),
    ("public.vcard", "text/vcard", "vcf"),
];

/// Common four-character `OSType` file-type codes, matched case-sensitively
/// because `'TEXT'` and `'text'` are distinct `OSType` integers.
const OS_TYPES: &[(&str, &str)] = &[
    ("public.plain-text", "TEXT"),
    ("public.utf16-plain-text", "utxt"),
    ("public.html", "HTML"),
    ("public.rtf", "RTF "),
    ("com.adobe.pdf", "PDF "),
    ("public.png", "PNGf"),
    ("public.jpeg", "JPEG"),
    ("public.jpeg-2000", "jp2 "),
    ("com.compuserve.gif", "GIFf"),
    ("public.tiff", "TIFF"),
    ("com.microsoft.bmp", "BMP "),
    ("com.apple.pict", "PICT"),
    ("com.apple.quicktime-movie", "MooV"),
];

/// The prefix of an identifier made up for a tag the table lacks.
pub const DYNAMIC: &str = "dyn.rosemary.";
const DYNAMIC_OSTYPE: &str = "dyn.rosemary.ostype.";

// UTI comparison folds ASCII case, but OSType bytes are case-sensitive.
fn dynamic_ostype(tag: &str) -> Option<String> {
    let mut units = tag.encode_utf16();
    let mut bytes = [0; size_of::<u32>()];
    for byte in &mut bytes {
        *byte = crate::eightbit::encode(units.next()?, encoding::MAC_ROMAN)?;
    }
    if units.next().is_some() {
        return None;
    }
    Some(format!("{DYNAMIC_OSTYPE}{:08x}", u32::from_be_bytes(bytes)))
}

pub fn column(tag_class: &str) -> Option<fn(&Row) -> &'static str> {
    match tag_class {
        MIME_TYPE => Some(|t| t.1),
        FILENAME_EXTENSION => Some(|t| t.2),
        _ => None,
    }
}

/// The identifier for `tag`, matched case-insensitively for MIME types and
/// extensions, and exact for `OSType`. A MIME type's parameters only narrow it.
pub fn identifier_for(tag_class: &str, tag: &str) -> Option<String> {
    if tag_class == OS_TYPE {
        let found = OS_TYPES
            .iter()
            .find(|(_, code)| *code == tag)
            .map(|(id, _)| (*id).to_string());
        return found.or_else(|| dynamic_ostype(tag));
    }
    let of = column(tag_class)?;
    let tag = tag.to_ascii_lowercase();
    if tag.is_empty() {
        return Some(format!("{DYNAMIC}{tag_class}."));
    }
    let found = TYPES
        .iter()
        .find(|t| !of(t).is_empty() && of(t) == tag)
        .or_else(|| {
            if tag_class != MIME_TYPE {
                return None;
            }
            let bare = tag.split(';').next().unwrap_or_default().trim();
            TYPES.iter().find(|t| !of(t).is_empty() && of(t) == bare)
        })
        .map(|t| t.0.to_string())
        .or_else(|| {
            if tag_class != FILENAME_EXTENSION {
                return None;
            }
            EXTENSION_RESOLVER.get()?(&tag)
        });
    Some(found.unwrap_or_else(|| format!("{DYNAMIC}{tag_class}.{tag}")))
}

pub fn tag_for(identifier: &str, tag_class: &str) -> Option<String> {
    if tag_class == OS_TYPE {
        if let Some((_, code)) = OS_TYPES
            .iter()
            .find(|(id, _)| id.eq_ignore_ascii_case(identifier))
        {
            return Some((*code).to_string());
        }
        let identifier = identifier.to_ascii_lowercase();
        let hex = identifier.strip_prefix(DYNAMIC_OSTYPE)?;
        const HEX_DIGITS: usize = size_of::<u32>() * 2;
        if hex.len() != HEX_DIGITS || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let bytes = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
        let units = crate::eightbit::decode_all(&bytes, encoding::MAC_ROMAN)?;
        return String::from_utf16(&units).ok();
    }
    let of = column(tag_class)?;
    if let Some(t) = TYPES
        .iter()
        .find(|t| t.0 == identifier && !of(t).is_empty())
    {
        return Some(of(t).to_string());
    }
    identifier
        .strip_prefix(DYNAMIC)?
        .strip_prefix(tag_class)?
        .strip_prefix('.')
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_known_mime_types_both_ways() {
        assert_eq!(
            identifier_for(MIME_TYPE, "image/PNG").as_deref(),
            Some("public.png")
        );
        assert_eq!(
            identifier_for(MIME_TYPE, "text/plain;charset=utf-8").as_deref(),
            Some("public.utf8-plain-text")
        );
        assert_eq!(
            tag_for("public.png", MIME_TYPE).as_deref(),
            Some("image/png")
        );
        assert_eq!(
            tag_for("public.png", FILENAME_EXTENSION).as_deref(),
            Some("png")
        );
    }

    #[test]
    fn dynamic_ostypes_preserve_mac_roman_bytes_under_uti_case_folding() {
        for (tag, hex) in [
            ("XyZa", "58795a61"),
            ("xyza", "78797a61"),
            ("MS\u{2122}\u{2026}", "4d53aac9"),
            ("\0\0\0\0", "00000000"),
        ] {
            let id = identifier_for(OS_TYPE, tag).unwrap();
            assert_eq!(id, format!("dyn.rosemary.ostype.{hex}"));
            assert_eq!(
                tag_for(&id.to_ascii_uppercase(), OS_TYPE).as_deref(),
                Some(tag)
            );
        }
        for malformed in ["123", "123456789", "+1234567", "nothexzz"] {
            assert_eq!(
                tag_for(&format!("{DYNAMIC_OSTYPE}{malformed}"), OS_TYPE),
                None
            );
        }
        assert_eq!(identifier_for(OS_TYPE, "ABC"), None);
        assert_eq!(identifier_for(OS_TYPE, "ABCDE"), None);
    }

    #[test]
    fn an_unknown_tag_round_trips_through_a_dynamic_identifier() {
        let id = identifier_for(MIME_TYPE, "application/x-terraria").unwrap();
        assert!(id.starts_with("dyn."));
        assert_eq!(
            tag_for(&id, MIME_TYPE).as_deref(),
            Some("application/x-terraria")
        );
        assert_eq!(tag_for(&id, FILENAME_EXTENSION), None);
        assert_eq!(identifier_for("public.bogus", "x"), None);
    }
}
