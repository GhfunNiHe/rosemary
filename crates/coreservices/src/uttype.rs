//! `UTType`, the Objective-C face of Uniform Type Identifiers that
//! UniformTypeIdentifiers.framework added in macOS 11.
//!
//! One object per identifier, kept for the process, so identity is equality and
//! `NSObject`'s `-isEqual:` and `-hash` are already right. The types are the
//! ones [`crate::uti`] knows, the hierarchy below, and the current application's
//! Info.plist declarations. `+typeWithIdentifier:` answers nil for undeclared
//! identifiers.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use std::sync::Mutex;

use corefoundation::base::CFTypeRef;
use corefoundation::plist::Value;
use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

/// Each declared type and the types it directly conforms to.
pub(crate) const CONFORMS: &[(&str, &[&str])] = &[
    ("public.item", &[]),
    ("public.content", &[]),
    ("public.data", &["public.item"]),
    ("public.directory", &["public.item"]),
    ("public.folder", &["public.directory"]),
    ("public.volume", &["public.folder"]),
    ("public.symlink", &["public.item"]),
    ("com.apple.package", &["public.directory"]),
    ("com.apple.bundle", &["public.directory"]),
    ("com.apple.framework", &["com.apple.bundle"]),
    ("public.executable", &["public.item"]),
    (
        "public.unix-executable",
        &["public.data", "public.executable"],
    ),
    ("com.apple.application", &["public.executable"]),
    (
        "com.apple.application-bundle",
        &[
            "com.apple.application",
            "com.apple.bundle",
            "com.apple.package",
        ],
    ),
    ("public.url", &["public.data"]),
    ("public.file-url", &["public.url"]),
    ("public.text", &["public.data", "public.content"]),
    ("public.plain-text", &["public.text"]),
    ("public.utf8-plain-text", &["public.plain-text"]),
    ("public.utf16-plain-text", &["public.plain-text"]),
    ("public.utf16-external-plain-text", &["public.plain-text"]),
    ("public.html", &["public.text"]),
    ("public.rtf", &["public.text"]),
    ("public.json", &["public.text"]),
    ("public.contact", &["public.item"]),
    ("public.vcard", &["public.text", "public.contact"]),
    ("public.image", &["public.data", "public.content"]),
    ("public.png", &["public.image"]),
    ("public.jpeg", &["public.image"]),
    ("public.jpeg-2000", &["public.image"]),
    ("public.tiff", &["public.image"]),
    ("com.compuserve.gif", &["public.image"]),
    ("com.microsoft.bmp", &["public.image"]),
    ("com.microsoft.ico", &["public.image"]),
    ("com.apple.pict", &["public.image"]),
    ("public.composite-content", &["public.content"]),
    (
        "com.adobe.pdf",
        &["public.data", "public.composite-content"],
    ),
    (
        "com.apple.rtfd",
        &["com.apple.package", "public.composite-content"],
    ),
    (
        "com.apple.flat-rtfd",
        &["public.data", "public.composite-content"],
    ),
    (
        "com.apple.webarchive",
        &["public.data", "public.composite-content"],
    ),
    (
        "public.audiovisual-content",
        &["public.data", "public.content"],
    ),
    ("public.svg-image", &["public.image", "public.xml"]),
    ("com.apple.internet-location", &["public.data"]),
    ("com.microsoft.internet-shortcut", &["public.data"]),
    ("public.audio", &["public.audiovisual-content"]),
    ("public.mp3", &["public.audio"]),
    ("public.movie", &["public.audiovisual-content"]),
    ("public.mpeg-4", &["public.movie"]),
    ("com.apple.m4v-video", &["public.movie"]),
    ("com.apple.quicktime-movie", &["public.movie"]),
    ("public.archive", &["public.item"]),
    ("public.zip-archive", &["public.data", "public.archive"]),
];

/// The `UTType*` constants a program binds, as (Mach-O name, identifier).
const CONSTANTS: &[(&str, &str)] = &[
    ("_UTTypeItem", "public.item"),
    ("_UTTypeContent", "public.content"),
    ("_UTTypeCompositeContent", "public.composite-content"),
    ("_UTTypeData", "public.data"),
    ("_UTTypeDirectory", "public.directory"),
    ("_UTTypeFolder", "public.folder"),
    ("_UTTypeVolume", "public.volume"),
    ("_UTTypeSymbolicLink", "public.symlink"),
    ("_UTTypePackage", "com.apple.package"),
    ("_UTTypeBundle", "com.apple.bundle"),
    ("_UTTypeFramework", "com.apple.framework"),
    ("_UTTypeExecutable", "public.executable"),
    ("_UTTypeUnixExecutable", "public.unix-executable"),
    ("_UTTypeApplication", "com.apple.application"),
    ("_UTTypeApplicationBundle", "com.apple.application-bundle"),
    ("_UTTypeURL", "public.url"),
    ("_UTTypeFileURL", "public.file-url"),
    ("_UTTypeText", "public.text"),
    ("_UTTypePlainText", "public.plain-text"),
    ("_UTTypeUTF8PlainText", "public.utf8-plain-text"),
    ("_UTTypeUTF16PlainText", "public.utf16-plain-text"),
    (
        "_UTTypeUTF16ExternalPlainText",
        "public.utf16-external-plain-text",
    ),
    ("_UTTypeHTML", "public.html"),
    ("_UTTypeRTF", "public.rtf"),
    ("_UTTypeRTFD", "com.apple.rtfd"),
    ("_UTTypeFlatRTFD", "com.apple.flat-rtfd"),
    ("_UTTypeWebArchive", "com.apple.webarchive"),
    ("_UTTypeJSON", "public.json"),
    ("_UTTypeVCard", "public.vcard"),
    ("_UTTypeImage", "public.image"),
    ("_UTTypePNG", "public.png"),
    ("_UTTypeJPEG", "public.jpeg"),
    ("_UTTypeTIFF", "public.tiff"),
    ("_UTTypeGIF", "com.compuserve.gif"),
    ("_UTTypeBMP", "com.microsoft.bmp"),
    ("_UTTypeICO", "com.microsoft.ico"),
    ("_UTTypePDF", "com.adobe.pdf"),
    ("_UTTypeAudiovisualContent", "public.audiovisual-content"),
    ("_UTTypeAudio", "public.audio"),
    ("_UTTypeMP3", "public.mp3"),
    ("_UTTypeMovie", "public.movie"),
    ("_UTTypeMPEG4Movie", "public.mpeg-4"),
    ("_UTTypeAppleProtectedMPEG4Video", "com.apple.m4v-video"),
    ("_UTTypeQuickTimeMovie", "com.apple.quicktime-movie"),
    ("_UTTypeArchive", "public.archive"),
    ("_UTTypeZIP", "public.zip-archive"),
    ("_UTTypeSVG", "public.svg-image"),
    ("_UTTypeInternetLocation", "com.apple.internet-location"),
    ("_UTTypeInternetShortcut", "com.microsoft.internet-shortcut"),
];

/// Tag-class string globals `UniformTypeIdentifiers.framework` exports.
const TAG_CLASSES: &[(&str, &str)] = &[
    (
        "_UTTagClassFilenameExtension",
        corefoundation::uti::FILENAME_EXTENSION,
    ),
    ("_UTTagClassMIMEType", corefoundation::uti::MIME_TYPE),
];

#[repr(C)]
struct Body {
    isa: *const Class,
    identifier: CFTypeRef,
}

fn class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let pointer = *CLASS.get_or_init(|| {
        let class = corefoundation::base::register(c"UTType", None, size_of::<Body>(), false);
        install(class);
        objc::class::ptr(class) as usize
    });
    // SAFETY: a class registered above and kept for the process.
    unsafe { objc::class::from_ptr(pointer as *const Class).expect("the UTType class") }
}

pub(crate) fn is_declared(identifier: &str) -> bool {
    CONFORMS
        .iter()
        .any(|(id, _)| id.eq_ignore_ascii_case(identifier))
        || corefoundation::uti::TYPES
            .iter()
            .any(|row| row.0.eq_ignore_ascii_case(identifier))
        || declaration(identifier).is_some()
}

pub(crate) fn declarations(info: &Value) -> impl Iterator<Item = &Value> {
    ["UTExportedTypeDeclarations", "UTImportedTypeDeclarations"]
        .into_iter()
        .filter_map(|key| info.get(key).and_then(Value::as_array))
        .flatten()
}

pub(crate) fn declaration_in<'info>(info: &'info Value, identifier: &str) -> Option<&'info Value> {
    declarations(info).find(|declaration| {
        declaration
            .get("UTTypeIdentifier")
            .and_then(Value::as_str)
            .is_some_and(|declared| {
                valid_identifier(declared) && declared.eq_ignore_ascii_case(identifier)
            })
    })
}

pub(crate) fn declaration(identifier: &str) -> Option<&'static Value> {
    declaration_in(&foundation::bundle::main()?.info, identifier)
}

fn valid_identifier(identifier: &str) -> bool {
    !identifier.is_empty()
        && identifier.chars().all(|character| {
            !character.is_ascii()
                || character.is_ascii_alphanumeric()
                || matches!(character, '.' | '-')
        })
}

/// The one object for `identifier`, made on first use and never freed.
fn intern(identifier: &str) -> Id {
    static TYPES: Mutex<Option<HashMap<String, usize>>> = Mutex::new(None);
    let mut types = TYPES.lock().unwrap_or_else(|e| e.into_inner());
    let types = types.get_or_insert_with(HashMap::new);
    if let Some(&object) = types.get(identifier) {
        return object as Id;
    }
    // SAFETY: `Body` is the registered layout.
    let body = unsafe { corefoundation::base::allocate::<Body>(class()) };
    // SAFETY: a freshly allocated body; the string is owned by it for good.
    unsafe {
        (*body).identifier = corefoundation::string::from_bytes(identifier.as_bytes(), false)
    };
    types.insert(identifier.to_string(), body as usize);
    body as Id
}

/// The type for `identifier`, or nil for one that is neither declared nor
/// dynamic.
fn lookup(identifier: &str) -> Id {
    if identifier.starts_with(corefoundation::uti::DYNAMIC) {
        return intern(identifier);
    }
    if !valid_identifier(identifier) {
        return std::ptr::null_mut();
    }
    let identifier = identifier.to_ascii_lowercase();
    match is_declared(&identifier) {
        true => intern(&identifier),
        false => std::ptr::null_mut(),
    }
}

/// # Safety
///
/// `object` is one of this module's types.
unsafe fn identifier_of(object: Id) -> String {
    // SAFETY: this class's layout, as the caller states.
    let text = unsafe { (*(object as *const Body)).identifier };
    // SAFETY: the identifier is a string this module made.
    unsafe { String::from_utf8_lossy(&foundation::string::bytes(text as Id)).into_owned() }
}

/// # Safety
///
/// `text` is an `NSString` or nil.
unsafe fn text(text: Id) -> Option<String> {
    if text.is_null() {
        return None;
    }
    // SAFETY: as the caller states.
    String::from_utf8(unsafe { foundation::string::bytes(text) }).ok()
}

/// Whether `identifier` is `other` (matched ASCII-case-insensitively, as UTIs
/// are) or reaches it through [`CONFORMS`].
pub(crate) fn conforms(identifier: &str, other: &str) -> bool {
    conforms_in(
        foundation::bundle::main().map(|bundle| &bundle.info),
        identifier,
        other,
    )
}

fn conforms_in(info: Option<&Value>, identifier: &str, other: &str) -> bool {
    let mut pending = vec![identifier.to_ascii_lowercase()];
    let mut visited = HashSet::new();
    while let Some(identifier) = pending.pop() {
        if identifier.eq_ignore_ascii_case(other) {
            return true;
        }
        if !visited.insert(identifier.clone()) {
            continue;
        }
        if let Some((_, parents)) = CONFORMS.iter().find(|(id, _)| *id == identifier) {
            pending.extend(parents.iter().map(|parent| parent.to_ascii_lowercase()));
        }
        if let Some(parents) = info
            .and_then(|info| declaration_in(info, &identifier))
            .and_then(|declaration| declaration.get("UTTypeConformsTo"))
        {
            match parents {
                Value::String(parent) => pending.push(parent.to_ascii_lowercase()),
                Value::Array(parents) => pending.extend(
                    parents
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_ascii_lowercase),
                ),
                _ => {}
            }
        }
    }
    false
}

/// The `UTType` for `identifier`, or nil for one that is neither declared nor
/// dynamic, as `+typeWithIdentifier:` answers.
pub fn with_identifier(identifier: &str) -> Id {
    lookup(identifier)
}

/// The filename extensions of `identifier` and of the declared types that
/// conform to it, or `None` for a type with no extension of its own, whose
/// files cannot be told by name.
pub fn filename_extensions(identifier: &str) -> Option<Vec<String>> {
    let own = crate::uti::tag_for(identifier, crate::uti::FILENAME_EXTENSION)?;
    let mut extensions = vec![own];
    for row in corefoundation::uti::TYPES {
        let extension = row.2.to_string();
        if conforms(row.0, identifier) && !extensions.contains(&extension) {
            extensions.push(extension);
        }
    }
    Some(extensions)
}

unsafe extern "C" fn type_with_identifier(_class: Id, _sel: Sel, identifier: Id) -> Id {
    // SAFETY: an `NSString` or nil.
    unsafe { text(identifier) }.map_or(std::ptr::null_mut(), |id| lookup(&id))
}

unsafe fn declared_type(identifier: Id, parent: Option<Id>, imported: bool) -> Id {
    let Some(mut identifier) = (unsafe { text(identifier) }) else {
        return std::ptr::null_mut();
    };
    // FIXME (ACCURACY): Declarations from other installed applications are not registered.
    if !is_declared(&identifier) {
        return std::ptr::null_mut();
    }
    let found = lookup(&identifier);
    if found.is_null() {
        return found;
    }
    let expected = match parent {
        Some(parent) => {
            if parent.is_null()
                || !unsafe { corefoundation::base::is_kind_of(parent as CFTypeRef, class()) }
            {
                return std::ptr::null_mut();
            }
            Some(unsafe { identifier_of(parent) })
        }
        None => None,
    };
    let allowed = |identifier: &str| match &expected {
        Some(parent) => conforms(identifier, parent),
        None => conforms(identifier, "public.data") || conforms(identifier, "com.apple.package"),
    };
    if !allowed(&identifier) {
        return std::ptr::null_mut();
    }
    if imported
        && let Some(extension) = crate::uti::tag_for(&identifier, crate::uti::FILENAME_EXTENSION)
        && let Some(preferred) =
            crate::uti::identifier_for(crate::uti::FILENAME_EXTENSION, &extension)
        && is_declared(&preferred)
        && allowed(&preferred)
    {
        identifier = preferred;
    }
    lookup(&identifier)
}

unsafe extern "C" fn imported_type(_class: Id, _sel: Sel, identifier: Id) -> Id {
    unsafe { declared_type(identifier, None, true) }
}

unsafe extern "C" fn exported_type(_class: Id, _sel: Sel, identifier: Id) -> Id {
    unsafe { declared_type(identifier, None, false) }
}

unsafe extern "C" fn imported_conforming_type(
    _class: Id,
    _sel: Sel,
    identifier: Id,
    parent: Id,
) -> Id {
    unsafe { declared_type(identifier, Some(parent), true) }
}

unsafe extern "C" fn exported_conforming_type(
    _class: Id,
    _sel: Sel,
    identifier: Id,
    parent: Id,
) -> Id {
    unsafe { declared_type(identifier, Some(parent), false) }
}

unsafe extern "C" fn type_with_extension(_class: Id, _sel: Sel, extension: Id) -> Id {
    // SAFETY: an `NSString` or nil.
    unsafe { text(extension) }
        .and_then(|tag| crate::uti::identifier_for(crate::uti::FILENAME_EXTENSION, &tag))
        .map_or(std::ptr::null_mut(), |id| lookup(&id))
}

unsafe extern "C" fn type_with_mime_type(_class: Id, _sel: Sel, mime: Id) -> Id {
    // SAFETY: an `NSString` or nil.
    unsafe { text(mime) }
        .and_then(|tag| crate::uti::identifier_for(crate::uti::MIME_TYPE, &tag))
        .map_or(std::ptr::null_mut(), |id| lookup(&id))
}

unsafe extern "C" fn identifier(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: one of this module's types; the string lives as long as it does.
    unsafe { (*(receiver as *const Body)).identifier as Id }
}

/// The preferred tag of `tag_class`, autoreleased, or nil.
///
/// # Safety
///
/// `receiver` is one of this module's types.
unsafe fn preferred_tag(receiver: Id, tag_class: &str) -> Id {
    // SAFETY: as the caller states.
    let identifier = unsafe { identifier_of(receiver) };
    crate::uti::tag_for(&identifier, tag_class).map_or(std::ptr::null_mut(), |tag| {
        objc::arc::autorelease(foundation::string::from_str(&tag))
    })
}

unsafe extern "C" fn preferred_extension(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: one of this module's types.
    unsafe { preferred_tag(receiver, crate::uti::FILENAME_EXTENSION) }
}

unsafe extern "C" fn preferred_mime_type(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: one of this module's types.
    unsafe { preferred_tag(receiver, crate::uti::MIME_TYPE) }
}

unsafe extern "C" fn conforms_to_type(receiver: Id, _sel: Sel, other: Id) -> u8 {
    // SAFETY: null or an object; checked to be one of this module's types.
    if other.is_null() || !unsafe { corefoundation::base::is_kind_of(other as CFTypeRef, class()) }
    {
        return 0;
    }
    // SAFETY: both are this module's types.
    let (identifier, other) = unsafe { (identifier_of(receiver), identifier_of(other)) };
    u8::from(conforms(&identifier, &other))
}

unsafe extern "C" fn is_subtype_of_type(receiver: Id, sel: Sel, other: Id) -> u8 {
    // SAFETY: as `conforms_to_type`; a type is not its own subtype.
    u8::from(receiver != other && unsafe { conforms_to_type(receiver, sel, other) } != 0)
}

unsafe extern "C" fn is_supertype_of_type(receiver: Id, sel: Sel, other: Id) -> u8 {
    // SAFETY: null or an object; checked by `conforms_to_type`.
    if other.is_null() || !unsafe { corefoundation::base::is_kind_of(other as CFTypeRef, class()) }
    {
        return 0;
    }
    // SAFETY: as above, with the roles swapped.
    unsafe { is_subtype_of_type(other, sel, receiver) }
}

unsafe extern "C" fn is_dynamic(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: one of this module's types.
    u8::from(unsafe { identifier_of(receiver) }.starts_with(corefoundation::uti::DYNAMIC))
}

unsafe extern "C" fn is_declared_type(receiver: Id, _sel: Sel) -> u8 {
    // SAFETY: one of this module's types.
    u8::from(is_declared(&unsafe { identifier_of(receiver) }))
}

fn install(class: &'static Class) {
    let meta = class.metaclass();
    for (name, imp, types) in [
        (
            "importedTypeWithIdentifier:",
            imported_type as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "exportedTypeWithIdentifier:",
            exported_type as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "importedTypeWithIdentifier:conformingToType:",
            imported_conforming_type as *const c_void,
            c"@32@0:8@16@24",
        ),
        (
            "exportedTypeWithIdentifier:conformingToType:",
            exported_conforming_type as *const c_void,
            c"@32@0:8@16@24",
        ),
        (
            "typeWithIdentifier:",
            type_with_identifier as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "typeWithFilenameExtension:",
            type_with_extension as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "typeWithMIMEType:",
            type_with_mime_type as *const c_void,
            c"@24@0:8@16",
        ),
    ] {
        meta.replace_method(objc::sel::get(name), imp, types);
    }
    for (name, imp, types) in [
        ("identifier", identifier as *const c_void, c"@16@0:8"),
        ("description", identifier as *const c_void, c"@16@0:8"),
        (
            "preferredFilenameExtension",
            preferred_extension as *const c_void,
            c"@16@0:8",
        ),
        (
            "preferredMIMEType",
            preferred_mime_type as *const c_void,
            c"@16@0:8",
        ),
        (
            "conformsToType:",
            conforms_to_type as *const c_void,
            c"c24@0:8@16",
        ),
        (
            "isSubtypeOfType:",
            is_subtype_of_type as *const c_void,
            c"c24@0:8@16",
        ),
        (
            "isSupertypeOfType:",
            is_supertype_of_type as *const c_void,
            c"c24@0:8@16",
        ),
        ("isDynamic", is_dynamic as *const c_void, c"c16@0:8"),
        ("isDeclared", is_declared_type as *const c_void, c"c16@0:8"),
    ] {
        class.replace_method(objc::sel::get(name), imp, types);
    }
}

/// The class objects and the `UTType*` constants, each a cell holding its type.
pub fn data_symbols() -> Vec<(String, u64)> {
    foundation::bootstrap();
    let class = class();
    let mut symbols: Vec<_> = CONSTANTS
        .iter()
        .map(|(symbol, identifier)| {
            (
                (*symbol).to_string(),
                corefoundation::base::global_cell(symbol, intern(identifier) as u64),
            )
        })
        .collect();
    symbols.extend(corefoundation::base::string_globals(TAG_CLASSES));
    symbols.push((
        "_OBJC_CLASS_$_UTType".to_string(),
        objc::class::ptr(class) as usize as u64,
    ));
    symbols.push((
        "_OBJC_METACLASS_$_UTType".to_string(),
        objc::class::ptr(class.metaclass()) as usize as u64,
    ));
    symbols
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_constant_names_a_declared_type() {
        for (symbol, identifier) in CONSTANTS {
            assert!(is_declared(identifier), "{symbol}");
        }
    }

    #[test]
    fn conformance_follows_the_hierarchy() {
        assert!(conforms("com.apple.application-bundle", "com.apple.bundle"));
        assert!(conforms("com.apple.application-bundle", "public.directory"));
        assert!(conforms("public.file-url", "public.data"));
        assert!(!conforms("public.directory", "public.data"));
        assert!(!conforms("public.bundle", "com.apple.application-bundle"));
    }

    #[test]
    fn a_type_is_one_object_per_identifier() {
        foundation::bootstrap();
        assert_eq!(lookup("public.vcard"), lookup("public.vcard"));
        assert!(lookup("org.example.undeclared").is_null());
        assert_eq!(lookup("PUBLIC.VCARD"), lookup("public.vcard"));
    }

    #[test]
    fn local_type_constructors_preserve_exported_and_resolve_imported_types() {
        foundation::bootstrap();
        let identifier = foundation::string::from_str("public.utf8-plain-text");
        unsafe {
            assert_eq!(
                exported_type(std::ptr::null_mut(), std::ptr::null(), identifier),
                lookup("public.utf8-plain-text")
            );
            assert_eq!(
                imported_type(std::ptr::null_mut(), std::ptr::null(), identifier),
                lookup("public.plain-text")
            );
            assert!(
                imported_conforming_type(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    identifier,
                    lookup("public.image")
                )
                .is_null()
            );
            assert_eq!(
                exported_conforming_type(
                    std::ptr::null_mut(),
                    std::ptr::null(),
                    identifier,
                    lookup("public.text")
                ),
                lookup("public.utf8-plain-text")
            );
            assert!(
                exported_type(std::ptr::null_mut(), std::ptr::null(), std::ptr::null_mut())
                    .is_null()
            );
        }
        objc::arc::release(identifier);
        for invalid in [
            "",
            "org.example.bad/type",
            "org.example.bad type",
            "org.example.unknown",
            "dyn.example",
        ] {
            let identifier = foundation::string::from_str(invalid);
            unsafe {
                assert!(
                    imported_type(std::ptr::null_mut(), std::ptr::null(), identifier).is_null()
                );
            }
            objc::arc::release(identifier);
        }
    }

    #[test]
    fn bundle_declaration_conformance_terminates_cycles_and_honors_imports() {
        let info = corefoundation::plist::parse(br#"<?xml version="1.0"?><plist version="1.0"><dict>
            <key>UTExportedTypeDeclarations</key><array>
                <dict><key>UTTypeIdentifier</key><string>org.example.document</string>
                    <key>UTTypeConformsTo</key><string>org.example.parent</string></dict>
                <dict><key>UTTypeIdentifier</key><string>org.example.cycle</string>
                    <key>UTTypeConformsTo</key><array><string>org.example.document</string></array></dict>
            </array>
            <key>UTImportedTypeDeclarations</key><array>
                <dict><key>UTTypeIdentifier</key><string>org.example.parent</string>
                    <key>UTTypeConformsTo</key><array><string>org.example.cycle</string><string>public.text</string></array></dict>
                <dict><key>UTTypeIdentifier</key><string>org.example.document</string>
                    <key>UTTypeConformsTo</key><string>public.image</string></dict>
            </array>
        </dict></plist>"#).unwrap();
        assert!(conforms_in(
            Some(&info),
            "ORG.EXAMPLE.DOCUMENT",
            "public.data"
        ));
        assert!(!conforms_in(
            Some(&info),
            "org.example.document",
            "public.image"
        ));
        assert!(!conforms_in(
            Some(&info),
            "org.example.document",
            "org.example.unknown"
        ));
    }

    #[test]
    fn extensions_cover_a_type_and_its_subtypes() {
        assert_eq!(
            filename_extensions("public.plain-text"),
            Some(vec!["txt".to_string()])
        );
        assert_eq!(
            filename_extensions("dyn.rosemary.public.filename-extension.fbx"),
            Some(vec!["fbx".to_string()])
        );
        assert_eq!(filename_extensions("public.image"), None);
    }
}
