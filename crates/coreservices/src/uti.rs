//! Uniform Type Identifiers: converting between a type identifier and the MIME
//! types, filename extensions, and four-character `OSType` codes that name the
//! same kind of data, plus the `kUT*` / `kLS*` `CFStringRef` constant cells
//! `CoreServices.framework` exports.
//!
//! Common types and the current application's Info.plist declarations are
//! available. Launch Services' database of other installed applications has no
//! counterpart here. An unknown tag gets a dynamic identifier that converts
//! back to the tag it came from.

use std::ffi::c_void;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use corefoundation::string::encoding;

pub(crate) use corefoundation::uti::{FILENAME_EXTENSION, MIME_TYPE, OS_TYPE};

fn tags<'declaration>(
    declaration: &'declaration corefoundation::plist::Value,
    tag_class: &str,
) -> impl Iterator<Item = &'declaration str> {
    use corefoundation::plist::Value;
    let value = declaration
        .get("UTTypeTagSpecification")
        .and_then(|tags| tags.get(tag_class));
    value.and_then(Value::as_str).into_iter().chain(
        value
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str),
    )
}

fn declared_identifier_for(
    info: &corefoundation::plist::Value,
    tag_class: &str,
    tag: &str,
) -> Option<String> {
    crate::uttype::declarations(info).find_map(|declaration| {
        let identifier = declaration.get("UTTypeIdentifier")?.as_str()?;
        crate::uttype::declaration_in(info, identifier)?;
        tags(declaration, tag_class)
            .any(|declared| {
                if tag_class == OS_TYPE {
                    declared == tag
                } else {
                    declared.eq_ignore_ascii_case(tag)
                }
            })
            .then(|| identifier.to_ascii_lowercase())
    })
}

fn register_extensions() {
    corefoundation::uti::register_extension_resolver(|extension| {
        declared_identifier_for(
            &foundation::bundle::main()?.info,
            FILENAME_EXTENSION,
            extension,
        )
    });
}

pub(crate) fn identifier_for(tag_class: &str, tag: &str) -> Option<String> {
    // Direct framework calls can precede symbol publication.
    if tag_class == FILENAME_EXTENSION {
        register_extensions();
        return corefoundation::uti::identifier_for(tag_class, tag);
    }
    let system = corefoundation::uti::identifier_for(tag_class, tag)?;
    if !system.starts_with(corefoundation::uti::DYNAMIC) {
        return Some(system);
    }
    foundation::bundle::main()
        .and_then(|bundle| declared_identifier_for(&bundle.info, tag_class, tag))
        .or(Some(system))
}

pub(crate) fn tag_for(identifier: &str, tag_class: &str) -> Option<String> {
    if identifier.starts_with(corefoundation::uti::DYNAMIC) {
        return corefoundation::uti::tag_for(identifier, tag_class);
    }
    corefoundation::uti::tag_for(&identifier.to_ascii_lowercase(), tag_class).or_else(|| {
        tags(crate::uttype::declaration(identifier)?, tag_class)
            .next()
            .map(str::to_string)
    })
}

const PASTEBOARD_TYPE: &str = "com.apple.nspasteboard-type";

/// `CoreServices.framework` string-constant globals (`CFStringRef` cells,
/// loaded through the GOT and then dereferenced).
pub const STRING_GLOBALS: &[(&str, &str)] = &[
    // Tag classes (UTCoreTypes.h).
    ("_kUTTagClassFilenameExtension", FILENAME_EXTENSION),
    ("_kUTTagClassMIMEType", MIME_TYPE),
    ("_kUTTagClassNSPasteboardType", PASTEBOARD_TYPE),
    ("_kUTTagClassOSType", OS_TYPE),
    // Type declaration dictionary keys (UTType.h).
    (
        "_kUTExportedTypeDeclarationsKey",
        "UTExportedTypeDeclarations",
    ),
    (
        "_kUTImportedTypeDeclarationsKey",
        "UTImportedTypeDeclarations",
    ),
    ("_kUTTypeIdentifierKey", "UTTypeIdentifier"),
    ("_kUTTypeTagSpecificationKey", "UTTypeTagSpecification"),
    ("_kUTTypeConformsToKey", "UTTypeConformsTo"),
    ("_kUTTypeDescriptionKey", "UTTypeDescription"),
    ("_kUTTypeIconFileKey", "UTTypeIconFile"),
    ("_kUTTypeReferenceURLKey", "UTTypeReferenceURL"),
    ("_kUTTypeVersionKey", "UTTypeVersion"),
    // Abstract base types (UTCoreTypes.h).
    ("_kUTTypeItem", "public.item"),
    ("_kUTTypeContent", "public.content"),
    ("_kUTTypeCompositeContent", "public.composite-content"),
    ("_kUTTypeData", "public.data"),
    ("_kUTTypeApplication", "com.apple.application"),
    ("_kUTTypeMessage", "public.message"),
    ("_kUTTypeContact", "public.contact"),
    ("_kUTTypeArchive", "public.archive"),
    ("_kUTTypeDiskImage", "public.disk-image"),
    // Concrete base / filesystem types.
    ("_kUTTypeDirectory", "public.directory"),
    ("_kUTTypeFolder", "public.folder"),
    ("_kUTTypeVolume", "public.volume"),
    ("_kUTTypePackage", "com.apple.package"),
    ("_kUTTypeBundle", "com.apple.bundle"),
    ("_kUTTypePluginBundle", "com.apple.plugin"),
    ("_kUTTypeSpotlightImporter", "com.apple.metadata-importer"),
    (
        "_kUTTypeQuickLookGenerator",
        "com.apple.quicklook-generator",
    ),
    ("_kUTTypeXPCService", "com.apple.xpc-service"),
    ("_kUTTypeFramework", "com.apple.framework"),
    ("_kUTTypeApplicationBundle", "com.apple.application-bundle"),
    ("_kUTTypeApplicationFile", "com.apple.application-file"),
    ("_kUTTypeUnixExecutable", "public.unix-executable"),
    (
        "_kUTTypeWindowsExecutable",
        "com.microsoft.windows-executable",
    ),
    ("_kUTTypeJavaClass", "com.sun.java-class"),
    ("_kUTTypeJavaArchive", "com.sun.java-archive"),
    (
        "_kUTTypeSystemPreferencesPane",
        "com.apple.systempreference.prefpane",
    ),
    ("_kUTTypeGNUZipArchive", "org.gnu.gnu-zip-archive"),
    ("_kUTTypeBzip2Archive", "public.bzip2-archive"),
    ("_kUTTypeZipArchive", "public.zip-archive"),
    ("_kUTTypeAliasFile", "com.apple.alias-file"),
    ("_kUTTypeAliasRecord", "com.apple.alias-record"),
    ("_kUTTypeSymLink", "public.symlink"),
    ("_kUTTypeResolvable", "com.apple.resolvable"),
    ("_kUTTypeMountPoint", "com.apple.mount-point"),
    ("_kUTTypeURL", "public.url"),
    ("_kUTTypeFileURL", "public.file-url"),
    // Text types.
    ("_kUTTypeText", "public.text"),
    ("_kUTTypePlainText", "public.plain-text"),
    ("_kUTTypeUTF8PlainText", "public.utf8-plain-text"),
    (
        "_kUTTypeUTF16ExternalPlainText",
        "public.utf16-external-plain-text",
    ),
    ("_kUTTypeUTF16PlainText", "public.utf16-plain-text"),
    ("_kUTTypeDelimitedText", "public.delimited-values-text"),
    (
        "_kUTTypeCommaSeparatedText",
        "public.comma-separated-values-text",
    ),
    (
        "_kUTTypeTabSeparatedText",
        "public.tab-separated-values-text",
    ),
    (
        "_kUTTypeUTF8TabSeparatedText",
        "public.utf8-tab-separated-values-text",
    ),
    ("_kUTTypeRTF", "public.rtf"),
    ("_kUTTypeHTML", "public.html"),
    ("_kUTTypeXML", "public.xml"),
    ("_kUTTypeJSON", "public.json"),
    ("_kUTTypePropertyList", "com.apple.property-list"),
    ("_kUTTypeXMLPropertyList", "com.apple.xml-property-list"),
    (
        "_kUTTypeBinaryPropertyList",
        "com.apple.binary-property-list",
    ),
    ("_kUTTypeSourceCode", "public.source-code"),
    ("_kUTTypeAssemblyLanguageSource", "public.assembly-source"),
    ("_kUTTypeCSource", "public.c-source"),
    ("_kUTTypeObjectiveCSource", "public.objective-c-source"),
    ("_kUTTypeSwiftSource", "public.swift-source"),
    ("_kUTTypeCPlusPlusSource", "public.c-plus-plus-source"),
    (
        "_kUTTypeObjectiveCPlusPlusSource",
        "public.objective-c-plus-plus-source",
    ),
    ("_kUTTypeCHeader", "public.c-header"),
    ("_kUTTypeCPlusPlusHeader", "public.c-plus-plus-header"),
    ("_kUTTypeJavaSource", "com.sun.java-source"),
    ("_kUTTypeScript", "public.script"),
    ("_kUTTypeAppleScript", "com.apple.applescript.text"),
    ("_kUTTypeOSAScript", "com.apple.applescript.script"),
    (
        "_kUTTypeOSAScriptBundle",
        "com.apple.applescript.script-bundle",
    ),
    ("_kUTTypeJavaScript", "com.netscape.javascript-source"),
    ("_kUTTypeShellScript", "public.shell-script"),
    ("_kUTTypePerlScript", "public.perl-script"),
    ("_kUTTypePythonScript", "public.python-script"),
    ("_kUTTypeRubyScript", "public.ruby-script"),
    ("_kUTTypePHPScript", "public.php-script"),
    // Composite content types.
    ("_kUTTypePDF", "com.adobe.pdf"),
    ("_kUTTypeRTFD", "com.apple.rtfd"),
    ("_kUTTypeFlatRTFD", "com.apple.flat-rtfd"),
    (
        "_kUTTypeTXNTextAndMultimediaData",
        "com.apple.txn.text-multimedia-data",
    ),
    ("_kUTTypeWebArchive", "com.apple.webarchive"),
    // Image types.
    ("_kUTTypeImage", "public.image"),
    ("_kUTTypeJPEG", "public.jpeg"),
    ("_kUTTypeJPEG2000", "public.jpeg-2000"),
    ("_kUTTypeTIFF", "public.tiff"),
    ("_kUTTypePICT", "com.apple.pict"),
    ("_kUTTypeGIF", "com.compuserve.gif"),
    ("_kUTTypePNG", "public.png"),
    ("_kUTTypeQuickTimeImage", "com.apple.quicktime-image"),
    ("_kUTTypeAppleICNS", "com.apple.icns"),
    ("_kUTTypeBMP", "com.microsoft.bmp"),
    ("_kUTTypeICO", "com.microsoft.ico"),
    ("_kUTTypeRawImage", "public.camera-raw-image"),
    ("_kUTTypeScalableVectorGraphics", "public.svg-image"),
    ("_kUTTypeLivePhoto", "com.apple.live-photo"),
    // Audiovisual types.
    ("_kUTTypeAudiovisualContent", "public.audiovisual-content"),
    ("_kUTTypeMovie", "public.movie"),
    ("_kUTTypeVideo", "public.video"),
    ("_kUTTypeAudio", "public.audio"),
    ("_kUTTypeQuickTimeMovie", "com.apple.quicktime-movie"),
    ("_kUTTypeMPEG", "public.mpeg"),
    ("_kUTTypeMPEG2Video", "public.mpeg-2-video"),
    (
        "_kUTTypeMPEG2TransportStream",
        "public.mpeg-2-transport-stream",
    ),
    ("_kUTTypeMP3", "public.mp3"),
    ("_kUTTypeMPEG4", "public.mpeg-4"),
    ("_kUTTypeMPEG4Audio", "public.mpeg-4-audio"),
    (
        "_kUTTypeAppleProtectedMPEG4Audio",
        "com.apple.protected-mpeg-4-audio",
    ),
    ("_kUTTypeAppleProtectedMPEG4Video", "com.apple.m4v-video"),
    ("_kUTTypeAVIMovie", "public.avi"),
    ("_kUTTypeAudioInterchangeFileFormat", "public.aiff-audio"),
    ("_kUTTypeWaveformAudio", "com.microsoft.waveform-audio"),
    ("_kUTTypeMIDIAudio", "public.midi-audio"),
    ("_kUTTypePlaylist", "public.playlist"),
    ("_kUTTypeM3UPlaylist", "public.m3u-playlist"),
    // Contact / calendar / misc types.
    ("_kUTTypeVCard", "public.vcard"),
    ("_kUTTypeToDoItem", "public.to-do-item"),
    ("_kUTTypeCalendarEvent", "public.calendar-event"),
    ("_kUTTypeEmailMessage", "public.email-message"),
    ("_kUTTypeInternetLocation", "com.apple.internet-location"),
    ("_kUTTypeInkText", "com.apple.ink.inktext"),
    ("_kUTTypeFont", "public.font"),
    ("_kUTTypeBookmark", "public.bookmark"),
    ("_kUTType3DContent", "public.3d-content"),
    ("_kUTTypePKCS12", "com.rsa.pkcs-12"),
    ("_kUTTypeX509Certificate", "public.x509-certificate"),
    ("_kUTTypeElectronicPublication", "org.idpf.epub-container"),
    ("_kUTTypeLog", "public.log"),
    // LaunchServices / LSSharedFileList keys re-exported by CoreServices.
    ("_kLSItemContentType", "LSItemContentType"),
    ("_kLSItemFileType", "LSItemFileType"),
    ("_kLSItemFileCreator", "LSItemFileCreator"),
    ("_kLSItemExtension", "LSItemExtension"),
    ("_kLSItemDisplayName", "LSItemDisplayName"),
    ("_kLSItemDisplayKind", "LSItemDisplayKind"),
    (
        "_kLSItemRoleHandlerDisplayName",
        "LSItemRoleHandlerDisplayName",
    ),
    ("_kLSItemIsInvisible", "LSItemIsInvisible"),
    ("_kLSItemExtensionIsHidden", "LSItemExtensionIsHidden"),
    ("_kLSItemQuarantineProperties", "LSItemQuarantineProperties"),
    (
        "_kLSSharedFileListSessionLoginItems",
        "com.apple.LSSharedFileList.SessionLoginItems",
    ),
    (
        "_kLSSharedFileListGlobalLoginItems",
        "com.apple.LSSharedFileList.GlobalLoginItems",
    ),
    (
        "_kLSSharedFileListRecentApplicationItems",
        "com.apple.LSSharedFileList.RecentApplications",
    ),
    (
        "_kLSSharedFileListRecentDocumentItems",
        "com.apple.LSSharedFileList.RecentDocuments",
    ),
    (
        "_kLSSharedFileListRecentServerItems",
        "com.apple.LSSharedFileList.RecentServers",
    ),
    (
        "_kLSSharedFileListFavoriteVolumes",
        "com.apple.LSSharedFileList.FavoriteVolumes",
    ),
    (
        "_kLSSharedFileListFavoriteItems",
        "com.apple.LSSharedFileList.FavoriteItems",
    ),
];

fn read(string: *const c_void) -> Option<String> {
    // SAFETY: a CoreFoundation string or null, by the callers' contracts.
    let s = unsafe { corefoundation::string::as_string(string as CFTypeRef) }?;
    Some(String::from_utf8_lossy(&s.utf8()).into_owned())
}

fn make(text: &str) -> *const c_void {
    corefoundation::string::from_bytes(text.as_bytes(), false)
}

/// `CFStringRef UTCreateStringForOSType(OSType inOSType)`
///
/// Decodes the four big-endian Mac OS Roman bytes of `inOSType` into a fresh
/// 4-character `CFStringRef` (`0` -> `"\0\0\0\0"`).
pub unsafe extern "C" fn UTCreateStringForOSType(os_type: u32) -> *const c_void {
    let units: [u16; 4] = os_type
        .to_be_bytes()
        .map(|b| corefoundation::eightbit::decode(b, encoding::MAC_ROMAN).unwrap_or(u16::from(b)));
    let text = String::from_utf16(&units).expect("every Mac Roman byte is a BMP scalar");
    make(&text)
}

/// `OSType UTGetOSTypeFromString(CFStringRef inString)`
///
/// Encodes up to four Mac OS Roman characters of `inString` into a big-endian
/// `OSType`, padding a shorter string on the right with `' '` (`0x20`) and
/// answering `0` when `inString` is null, empty, longer than four characters,
/// or holds a character outside Mac OS Roman.
pub unsafe extern "C" fn UTGetOSTypeFromString(string: *const c_void) -> u32 {
    // SAFETY: a CoreFoundation string or null, by the caller's contract.
    let Some(s) = (unsafe { corefoundation::string::as_string(string as CFTypeRef) }) else {
        return 0;
    };
    let units = s.utf16();
    if units.is_empty() || units.len() > 4 {
        return 0;
    }
    let mut bytes = [b' '; 4];
    for (slot, unit) in bytes.iter_mut().zip(units.iter().copied()) {
        let Some(encoded) = corefoundation::eightbit::encode(unit, encoding::MAC_ROMAN) else {
            return 0;
        };
        *slot = encoded;
    }
    u32::from_be_bytes(bytes)
}

/// `CFStringRef UTTypeCreatePreferredIdentifierForTag(CFStringRef inTagClass,
/// CFStringRef inTag, CFStringRef inConformingToUTI)`
///
/// The conformance hint is not consulted: each tag in the table names one type.
pub unsafe extern "C" fn UTTypeCreatePreferredIdentifierForTag(
    tag_class: *const c_void,
    tag: *const c_void,
    _conforming_to: *const c_void,
) -> *const c_void {
    let (Some(class), Some(tag)) = (read(tag_class), read(tag)) else {
        return std::ptr::null();
    };
    match identifier_for(&class, &tag) {
        Some(id) => make(&id),
        None => std::ptr::null(),
    }
}

/// `CFStringRef UTTypeCopyPreferredTagWithClass(CFStringRef inUTI, CFStringRef
/// inTagClass)`, null for a type without a tag of that class.
pub unsafe extern "C" fn UTTypeCopyPreferredTagWithClass(
    identifier: *const c_void,
    tag_class: *const c_void,
) -> *const c_void {
    let (Some(id), Some(class)) = (read(identifier), read(tag_class)) else {
        return std::ptr::null();
    };
    match tag_for(&id, &class) {
        Some(tag) => make(&tag),
        None => std::ptr::null(),
    }
}

/// `Boolean UTTypeEqual(CFStringRef inUTI1, CFStringRef inUTI2)`
///
/// UTIs compare case-insensitively (`"public.RTF"` and `"public.rtf"` name the
/// same type); dynamic identifiers compare equal when they represent the same
/// `(tag_class, tag)` pair.
pub unsafe extern "C" fn UTTypeEqual(first: *const c_void, second: *const c_void) -> u8 {
    match (read(first), read(second)) {
        (Some(a), Some(b)) => u8::from(a.eq_ignore_ascii_case(&b)),
        _ => 0,
    }
}

/// `Boolean UTTypeConformsTo(CFStringRef inUTI, CFStringRef inConformsToUTI)`
///
/// Includes the current application's declared conformance hierarchy.
pub unsafe extern "C" fn UTTypeConformsTo(identifier: *const c_void, other: *const c_void) -> u8 {
    match (read(identifier), read(other)) {
        (Some(identifier), Some(other)) => u8::from(crate::uttype::conforms(&identifier, &other)),
        _ => 0,
    }
}

/// What `UTTypeCopyDescription` says of each declared type, as macOS spells it.
const DESCRIPTIONS: &[(&str, &str)] = &[
    ("com.adobe.pdf", "PDF document"),
    ("com.apple.application", "application"),
    ("com.apple.application-bundle", "application"),
    ("com.apple.bundle", "bundle"),
    ("com.apple.flat-rtfd", "rich text with attachments (RTFD)"),
    ("com.apple.framework", "framework"),
    ("com.apple.m4v-video", "Apple MPEG-4 movie"),
    ("com.apple.package", "Package"),
    ("com.apple.pict", "QuickDraw picture"),
    ("com.apple.quicktime-movie", "QuickTime movie"),
    ("com.apple.rtfd", "rich text with attachments (RTFD)"),
    ("com.apple.webarchive", "web archive"),
    ("com.compuserve.gif", "GIF image"),
    ("com.microsoft.bmp", "Windows BMP image"),
    ("com.microsoft.ico", "Windows icon image"),
    ("public.archive", "file archive"),
    ("public.audio", "Audio"),
    ("public.audiovisual-content", "Audiovisual Content"),
    ("public.composite-content", "content"),
    ("public.contact", "contact information"),
    ("public.content", "content"),
    ("public.data", "data"),
    ("public.directory", "directory"),
    ("public.executable", "executable"),
    ("public.file-url", "file URL"),
    ("public.folder", "folder"),
    ("public.html", "HTML text"),
    ("public.image", "image"),
    ("public.item", "item"),
    ("public.jpeg", "JPEG image"),
    ("public.jpeg-2000", "JPEG 2000 image"),
    ("public.json", "JSON"),
    ("public.movie", "movie"),
    ("public.mp3", "MP3 audio"),
    ("public.mpeg-4", "MPEG-4 movie"),
    ("public.plain-text", "text"),
    ("public.png", "PNG image"),
    ("public.rtf", "rich text (RTF)"),
    ("public.symlink", "symbolic link"),
    ("public.text", "text"),
    ("public.tiff", "TIFF image"),
    ("public.unix-executable", "Unix executable"),
    ("public.url", "URL"),
    ("public.utf16-external-plain-text", "text"),
    ("public.utf16-plain-text", "text"),
    ("public.utf8-plain-text", "text"),
    ("public.vcard", "electronic business card"),
    ("public.volume", "volume"),
    ("public.zip-archive", "Zip archive"),
];

/// The description of a declared type.
pub(crate) fn description_of(identifier: &str) -> Option<&'static str> {
    DESCRIPTIONS
        .iter()
        .find(|(id, _)| id.eq_ignore_ascii_case(identifier))
        .map(|(_, text)| *text)
}

/// `CFStringRef UTTypeCopyDescription(CFStringRef inUTI)`, null for a type
/// with no declaration here, as for one Launch Services has none for.
pub unsafe extern "C" fn UTTypeCopyDescription(identifier: *const c_void) -> *const c_void {
    let Some(identifier) = read(identifier) else {
        return std::ptr::null();
    };
    match description_of(&identifier) {
        Some(text) => make(text),
        None => crate::uttype::declaration(&identifier)
            .and_then(|declaration| declaration.get("UTTypeDescription"))
            .and_then(corefoundation::plist::Value::as_str)
            .map_or(std::ptr::null(), make),
    }
}

/// Build a fresh `CFDictionaryRef` and release the temporary `entries`' keys
/// and values once the dictionary has retained them.
unsafe fn dictionary(entries: &[(CFTypeRef, CFTypeRef)]) -> CFTypeRef {
    let dict = corefoundation::collections::new_dictionary(
        entries,
        Policy::from_key_callbacks(),
        Policy::from_type_callbacks(),
        false,
    );
    for (k, v) in entries {
        // SAFETY: each entry was created at +1 by the caller for this dictionary.
        unsafe {
            corefoundation::api::CFRelease(*k);
            corefoundation::api::CFRelease(*v);
        }
    }
    dict
}

/// `CFDictionaryRef UTTypeCopyDeclaration(CFStringRef inUTI)`
///
/// Builds the declaration dictionary (`UTTypeIdentifier`, `UTTypeConformsTo`,
/// `UTTypeDescription`, `UTTypeTagSpecification`) for a declared type, or
/// answers null for an undeclared or dynamic one, as Launch Services does.
pub unsafe extern "C" fn UTTypeCopyDeclaration(identifier: *const c_void) -> *const c_void {
    let Some(requested) = read(identifier) else {
        return std::ptr::null();
    };
    let canonical = crate::uttype::CONFORMS
        .iter()
        .map(|(id, _)| *id)
        .chain(corefoundation::uti::TYPES.iter().map(|row| row.0))
        .find(|id| id.eq_ignore_ascii_case(&requested));
    let Some(canonical) = canonical else {
        return crate::uttype::declaration(&requested).map_or(std::ptr::null(), |declaration| {
            let object = foundation::objectify::object(declaration, "UTType declaration");
            unsafe { corefoundation::api::CFRetain(object as CFTypeRef) }
        });
    };

    let mut top: Vec<(CFTypeRef, CFTypeRef)> = vec![(make("UTTypeIdentifier"), make(canonical))];

    if let Some((_, parents)) = crate::uttype::CONFORMS
        .iter()
        .find(|(id, _)| *id == canonical)
        && !parents.is_empty()
    {
        let items: Vec<CFTypeRef> = parents.iter().map(|p| make(p)).collect();
        let array =
            corefoundation::collections::new_array(&items, Policy::from_type_callbacks(), false);
        for item in items {
            // SAFETY: fresh string now retained by `array`.
            unsafe { corefoundation::api::CFRelease(item) };
        }
        top.push((make("UTTypeConformsTo"), array));
    }

    if let Some((_, desc)) = DESCRIPTIONS.iter().find(|(id, _)| *id == canonical) {
        top.push((make("UTTypeDescription"), make(desc)));
    }

    let mut specs: Vec<(CFTypeRef, CFTypeRef)> = Vec::new();
    for class in [FILENAME_EXTENSION, MIME_TYPE, OS_TYPE] {
        if let Some(tag) = tag_for(canonical, class) {
            specs.push((make(class), make(&tag)));
        }
    }
    if !specs.is_empty() {
        // SAFETY: all keys and values in `specs` are +1 CFStrings.
        let spec_dict = unsafe { dictionary(&specs) };
        top.push((make("UTTypeTagSpecification"), spec_dict));
    }

    // SAFETY: all keys and values in `top` are +1 CF objects.
    unsafe { dictionary(&top) }
}

mod symbols {
    exports::exports! {
        functions {
            "UTCreateStringForOSType" => super::UTCreateStringForOSType,
            "UTGetOSTypeFromString" => super::UTGetOSTypeFromString,
            "UTTypeConformsTo" => super::UTTypeConformsTo,
            "UTTypeCopyDeclaration" => super::UTTypeCopyDeclaration,
            "UTTypeCopyDescription" => super::UTTypeCopyDescription,
            "UTTypeCopyPreferredTagWithClass" => super::UTTypeCopyPreferredTagWithClass,
            "UTTypeCreatePreferredIdentifierForTag" => super::UTTypeCreatePreferredIdentifierForTag,
            "UTTypeEqual" => super::UTTypeEqual,
        }
    }
}

pub use symbols::{MEMBERS, library, names, null_data, symbol};

// Register before the guest can query a URL, even if it never calls UTType.
pub fn provide(out: &mut dyn exports::Exports) {
    register_extensions();
    symbols::provide(out);
}

pub const MODULE: exports::Module = exports::Module {
    path: module_path!(),
    provide,
    ..symbols::MODULE
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundle_tags_accept_strings_and_arrays_with_exported_precedence() {
        let info = corefoundation::plist::parse(br#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>UTExportedTypeDeclarations</key><array>
                <dict><key>UTTypeIdentifier</key><string>org.example.document</string>
                    <key>UTTypeTagSpecification</key><dict>
                        <key>public.filename-extension</key><array><string>example</string><string>exm</string></array>
                        <key>public.mime-type</key><string>application/x-example</string>
                        <key>com.apple.ostype</key><string>ExMP</string>
                    </dict></dict>
            </array>
            <key>UTImportedTypeDeclarations</key><array>
                <dict><key>UTTypeIdentifier</key><string>org.example.competitor</string>
                    <key>UTTypeTagSpecification</key><dict><key>public.filename-extension</key><string>example</string></dict></dict>
            </array>
        </dict></plist>"#).unwrap();
        for (class, tag) in [
            (FILENAME_EXTENSION, "EXM"),
            (MIME_TYPE, "application/x-example"),
            (OS_TYPE, "ExMP"),
        ] {
            assert_eq!(
                declared_identifier_for(&info, class, tag).as_deref(),
                Some("org.example.document")
            );
        }
        assert_eq!(
            declared_identifier_for(&info, FILENAME_EXTENSION, "example").as_deref(),
            Some("org.example.document")
        );
        assert_eq!(declared_identifier_for(&info, OS_TYPE, "exmp"), None);
        assert_eq!(
            declared_identifier_for(&info, FILENAME_EXTENSION, "missing"),
            None
        );
    }

    #[test]
    fn url_type_matches_preferred_identifier_for_a_bundle_extension() {
        // set_main is process-wide and has no reset operation.
        const CHILD: &str = "ROSEMARY_TEST_UTI_BUNDLE_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let status = std::process::Command::new(std::env::current_exe().unwrap())
                .arg("--exact")
                .arg(std::thread::current().name().unwrap())
                .env(CHILD, "1")
                .status()
                .unwrap();
            assert!(status.success());
            return;
        }
        foundation::bootstrap();
        crate::provide(&mut exports::Recording::default());
        let app = std::env::temp_dir().join(format!("rosemary-uti-{}.app", std::process::id()));
        let contents = app.join("Contents");
        std::fs::create_dir_all(contents.join("MacOS")).unwrap();
        std::fs::write(
            contents.join("Info.plist"),
            br#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>UTExportedTypeDeclarations</key><array><dict>
                <key>UTTypeIdentifier</key><string>org.example.bundle-document</string>
                <key>UTTypeTagSpecification</key><dict>
                    <key>public.filename-extension</key><string>bundleDoc</string>
                </dict>
            </dict></array></dict></plist>"#,
        )
        .unwrap();
        assert!(foundation::bundle::set_main(
            &contents.join("MacOS/Example")
        ));
        let file = app.join("sample.BUNDLEDOC");
        std::fs::write(&file, b"data").unwrap();
        let url_type =
            corefoundation::urlresource::property(file.to_str().unwrap(), "NSURLTypeIdentifierKey")
                .unwrap();
        assert_eq!(
            read(url_type).as_deref(),
            Some("org.example.bundle-document")
        );
        // SAFETY: these CF objects are owned until the end of this test.
        unsafe {
            let class = make(FILENAME_EXTENSION);
            let ext = make("bundledoc");
            let preferred = UTTypeCreatePreferredIdentifierForTag(class, ext, std::ptr::null());
            assert_eq!(read(preferred), read(url_type));
            for object in [class, ext, preferred, url_type] {
                corefoundation::api::CFRelease(object);
            }
        }
        std::fs::remove_dir_all(app).unwrap();
    }

    #[test]
    fn dynamic_ostypes_with_distinct_case_are_unequal_and_reversible() {
        // SAFETY: fresh CFStrings created and released within this test.
        unsafe {
            let class = make(OS_TYPE);
            let mixed = make("XyZa");
            let lower = make("xyza");
            let first = UTTypeCreatePreferredIdentifierForTag(class, mixed, std::ptr::null());
            let second = UTTypeCreatePreferredIdentifierForTag(class, lower, std::ptr::null());
            assert_eq!(UTTypeEqual(first, second), 0);
            for (id, original) in [(first, mixed), (second, lower)] {
                let tag = UTTypeCopyPreferredTagWithClass(id, class);
                assert_eq!(read(tag), read(original));
                for object in [id, original, tag] {
                    corefoundation::api::CFRelease(object);
                }
            }
            corefoundation::api::CFRelease(class);
        }
    }

    #[test]
    fn ostype_strings_round_trip_ascii_padding_and_mac_roman() {
        // SAFETY: fresh CFStrings created and released within the test.
        unsafe {
            for (code, expected) in [
                (u32::from_be_bytes(*b"RTF "), "RTF "),
                (u32::from_be_bytes(*b"W8BN"), "W8BN"),
                (u32::from_be_bytes(*b"TEXT"), "TEXT"),
                (0, "\0\0\0\0"),
            ] {
                let s = UTCreateStringForOSType(code);
                assert!(!s.is_null());
                assert_eq!(read(s).as_deref(), Some(expected));
                assert_eq!(UTGetOSTypeFromString(s), code);
                corefoundation::api::CFRelease(s);
            }

            // Shorter strings right-pad with spaces (0x20), matching Apple.
            let short = make("PDF");
            assert_eq!(UTGetOSTypeFromString(short), u32::from_be_bytes(*b"PDF "));
            corefoundation::api::CFRelease(short);

            // Mac OS Roman upper-half bytes (0xAA = U+2122 TM, 0xC9 = U+2026 ellipsis)
            // decode and re-encode losslessly.
            let roman_code = u32::from_be_bytes([b'M', b'S', 0xAA, 0xC9]);
            let roman_str = UTCreateStringForOSType(roman_code);
            assert_eq!(read(roman_str).as_deref(), Some("MS\u{2122}\u{2026}"));
            assert_eq!(UTGetOSTypeFromString(roman_str), roman_code);
            corefoundation::api::CFRelease(roman_str);

            // Null, empty, > 4 characters, or unencodable Unicode return 0.
            assert_eq!(UTGetOSTypeFromString(std::ptr::null()), 0);
            for bad in ["", "ABCDE", "A\u{4E2D}"] {
                let s = make(bad);
                assert_eq!(UTGetOSTypeFromString(s), 0, "{bad:?}");
                corefoundation::api::CFRelease(s);
            }
        }
    }

    #[test]
    fn ut_type_equal_and_declaration_answer_rtf_tags() {
        // SAFETY: fresh CF objects created and released within the test.
        unsafe {
            let rtf = make("public.rtf");
            let rtf_upper = make("PUBLIC.RTF");
            let html = make("public.html");
            assert_eq!(UTTypeEqual(rtf, rtf_upper), 1);
            assert_eq!(UTTypeEqual(rtf, html), 0);
            assert_eq!(UTTypeEqual(rtf, std::ptr::null()), 0);

            let decl = UTTypeCopyDeclaration(rtf);
            assert!(!decl.is_null());
            let spec_key = make("UTTypeTagSpecification");
            let spec = corefoundation::api::CFDictionaryGetValue(decl, spec_key);
            assert!(!spec.is_null());
            let ext_key = make(FILENAME_EXTENSION);
            let ext = corefoundation::api::CFDictionaryGetValue(spec, ext_key);
            assert_eq!(read(ext).as_deref(), Some("rtf"));
            let os_key = make(OS_TYPE);
            let os_val = corefoundation::api::CFDictionaryGetValue(spec, os_key);
            assert_eq!(read(os_val).as_deref(), Some("RTF "));

            let missing = make("org.example.not-declared");
            assert!(UTTypeCopyDeclaration(missing).is_null());

            for obj in [
                rtf, rtf_upper, html, decl, spec_key, ext_key, os_key, missing,
            ] {
                corefoundation::api::CFRelease(obj);
            }
        }
    }
}
