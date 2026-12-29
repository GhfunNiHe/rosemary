//! LaunchServices item-info, extension, bundle-lookup, and `FSRef` entry points
//! exported by `CoreServices.framework`.

use std::ffi::c_void;
use std::path::Path;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;

type OSStatus = i32;

const NO_ERR: OSStatus = 0;
const PARAM_ERR: OSStatus = -50;
const FNF_ERR: OSStatus = -43;
/// `kLSUnknownErr` and `kLSApplicationNotFoundErr`.
const LS_UNKNOWN_ERR: OSStatus = -10810;
const LS_APPLICATION_NOT_FOUND_ERR: OSStatus = -10814;

/// `LSRequestedInfo` bits.
const REQUEST_EXTENSION: u32 = 0x0000_0001;
const REQUEST_TYPE_CREATOR: u32 = 0x0000_0002;
const REQUEST_BASIC_FLAGS_ONLY: u32 = 0x0000_0004;
const REQUEST_APP_TYPE_FLAGS: u32 = 0x0000_0008;
const REQUEST_ALL_FLAGS: u32 = 0x0000_0010;

/// `LSItemInfoFlags` bits.
const FLAG_IS_PLAIN_FILE: u32 = 0x0000_0001;
const FLAG_IS_PACKAGE: u32 = 0x0000_0002;
const FLAG_IS_APPLICATION: u32 = 0x0000_0004;
const FLAG_IS_CONTAINER: u32 = 0x0000_0008;
const FLAG_IS_SYMLINK: u32 = 0x0000_0020;
const FLAG_IS_INVISIBLE: u32 = 0x0000_0040;
const FLAG_IS_NATIVE_APP: u32 = 0x0000_0080;

/// `kLSInvalidExtensionIndex`.
const INVALID_EXTENSION_INDEX: usize = usize::MAX;

/// `LSItemInfoRecord` (24 bytes on 64-bit Darwin: `LSItemInfoFlags flags`,
/// `OSType filetype`, `OSType creator`, 4 bytes padding, `CFStringRef
/// extension`).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct LSItemInfoRecord {
    pub flags: u32,
    pub filetype: u32,
    pub creator: u32,
    pub extension: CFTypeRef,
}

const _: () = assert!(size_of::<LSItemInfoRecord>() == 24);

fn read_string(s: CFTypeRef) -> Option<String> {
    // SAFETY: a `CFStringRef` or null, per caller contract.
    let s = unsafe { corefoundation::string::as_string(s) }?;
    Some(String::from_utf8_lossy(&s.utf8()).into_owned())
}

fn fill_item_info(host: &Path, which: u32) -> Result<LSItemInfoRecord, OSStatus> {
    let meta = std::fs::symlink_metadata(host).map_err(|_| FNF_ERR)?;
    let is_symlink = meta.file_type().is_symlink();
    let target_meta = if is_symlink {
        std::fs::metadata(host).unwrap_or(meta)
    } else {
        meta
    };
    let is_dir = target_meta.is_dir();

    let name = host
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = Path::new(&name)
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| !e.is_empty());

    let is_app = is_dir && ext.is_some_and(|e| e.eq_ignore_ascii_case("app"));
    let is_package = is_app
        || (is_dir
            && ext.is_some_and(|e| {
                ["bundle", "framework", "plugin", "rtfd", "kext", "prefpane"]
                    .iter()
                    .any(|pkg| e.eq_ignore_ascii_case(pkg))
            }));

    let mut flags = 0_u32;
    if which
        & (REQUEST_BASIC_FLAGS_ONLY
            | REQUEST_APP_TYPE_FLAGS
            | REQUEST_ALL_FLAGS
            | REQUEST_TYPE_CREATOR)
        != 0
        || which == 0
    {
        if is_symlink {
            flags |= FLAG_IS_SYMLINK;
        }
        if name.starts_with('.') {
            flags |= FLAG_IS_INVISIBLE;
        }
        if is_app {
            flags |= FLAG_IS_PACKAGE | FLAG_IS_APPLICATION | FLAG_IS_NATIVE_APP;
        } else if is_package {
            flags |= FLAG_IS_PACKAGE;
        } else if is_dir {
            flags |= FLAG_IS_CONTAINER;
        } else {
            flags |= FLAG_IS_PLAIN_FILE;
        }
    }

    let (filetype, creator) = if which & REQUEST_TYPE_CREATOR != 0 {
        let code = if is_app {
            u32::from_be_bytes(*b"APPL")
        } else {
            ext.and_then(|e| {
                corefoundation::uti::identifier_for(corefoundation::uti::FILENAME_EXTENSION, e)
            })
            .and_then(|uti| corefoundation::uti::tag_for(&uti, corefoundation::uti::OS_TYPE))
            .map(|tag| {
                let mut bytes = [b' '; 4];
                for (slot, b) in bytes.iter_mut().zip(tag.bytes()) {
                    *slot = b;
                }
                u32::from_be_bytes(bytes)
            })
            .unwrap_or(0)
        };
        (code, 0)
    } else {
        (0, 0)
    };

    let extension = if which & REQUEST_EXTENSION != 0 {
        match ext {
            Some(e) => corefoundation::string::from_bytes(e.as_bytes(), false),
            None => std::ptr::null(),
        }
    } else {
        std::ptr::null()
    };

    Ok(LSItemInfoRecord {
        flags,
        filetype,
        creator,
        extension,
    })
}

/// `OSStatus LSCopyItemInfoForURL(CFURLRef inURL, LSRequestedInfo inWhichInfo,
/// LSItemInfoRecord *outItemInfo)`
pub unsafe extern "C" fn LSCopyItemInfoForURL(
    url: CFTypeRef,
    which_info: u32,
    out_info: *mut LSItemInfoRecord,
) -> OSStatus {
    if out_info.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: `out_info` checked non-null above; zeroed first so callers reading
    // uninitialized stack slots on error see 0 / null.
    unsafe {
        out_info.write(LSItemInfoRecord {
            flags: 0,
            filetype: 0,
            creator: 0,
            extension: std::ptr::null(),
        });
    }
    // SAFETY: a `CFURLRef` or null.
    let Some(guest) = (unsafe { corefoundation::url::as_url(url) }).and_then(|u| u.file_path())
    else {
        return PARAM_ERR;
    };
    let host = prefix::ns::existing_host_path(&guest);
    match fill_item_info(&host, which_info) {
        Ok(record) => {
            // SAFETY: `out_info` checked non-null above.
            unsafe { out_info.write(record) };
            NO_ERR
        }
        Err(status) => status,
    }
}

/// `OSStatus LSCopyItemInfoForRef(const FSRef *inItemRef, LSRequestedInfo
/// inWhichInfo, LSItemInfoRecord *outItemInfo)`
pub unsafe extern "C" fn LSCopyItemInfoForRef(
    item_ref: *const c_void,
    which_info: u32,
    out_info: *mut LSItemInfoRecord,
) -> OSStatus {
    if out_info.is_null() {
        return PARAM_ERR;
    }
    // SAFETY: checked non-null above.
    unsafe {
        out_info.write(LSItemInfoRecord {
            flags: 0,
            filetype: 0,
            creator: 0,
            extension: std::ptr::null(),
        });
    }
    // SAFETY: `item_ref` is null or an 80-byte `FSRef`.
    let Some(host) = (unsafe { crate::files::load_path(item_ref) }) else {
        return PARAM_ERR;
    };
    match fill_item_info(&host, which_info) {
        Ok(record) => {
            // SAFETY: checked non-null above.
            unsafe { out_info.write(record) };
            NO_ERR
        }
        Err(status) => status,
    }
}

/// `OSStatus LSGetExtensionInfo(UniCharCount inNameLen, const UniChar
/// inNameBuffer[], UniCharCount *outExtStartIndex)`
///
/// Writes the UTF-16 index strictly after the last `.` (provided it is neither
/// the leading character of a dotfile nor trailing), or
/// `kLSInvalidExtensionIndex` (`usize::MAX`) when there is no extension.
pub unsafe extern "C" fn LSGetExtensionInfo(
    name_len: usize,
    name_buffer: *const u16,
    out_ext_start: *mut usize,
) -> OSStatus {
    if out_ext_start.is_null() || (name_len > 0 && name_buffer.is_null()) {
        return PARAM_ERR;
    }
    if name_len == 0 {
        // SAFETY: checked non-null above.
        unsafe { *out_ext_start = INVALID_EXTENSION_INDEX };
        return NO_ERR;
    }
    // SAFETY: checked non-null above for `name_len > 0`.
    let units = unsafe { std::slice::from_raw_parts(name_buffer, name_len) };
    let dot = u16::from(b'.');
    let slash = u16::from(b'/');
    let colon = u16::from(b':');
    let leaf_start = units
        .iter()
        .rposition(|&u| u == slash || u == colon)
        .map_or(0, |idx| idx + 1);
    let index = units[leaf_start..]
        .iter()
        .rposition(|&u| u == dot)
        .map(|rel| leaf_start + rel)
        .filter(|&dot_at| dot_at > leaf_start && dot_at + 1 < name_len)
        .map_or(INVALID_EXTENSION_INDEX, |dot_at| dot_at + 1);
    // SAFETY: checked non-null above.
    unsafe { *out_ext_start = index };
    NO_ERR
}

/// File URL of the running application's bundle, if any.
fn main_bundle_url() -> Option<CFTypeRef> {
    let layout = foundation::bundle::main()?;
    let guest = prefix::ns::to_guest(&layout.root)?;
    Some(corefoundation::url::new_file_url(
        &guest.to_string_lossy(),
        true,
    ))
}

fn main_claims_scheme(scheme: &str) -> bool {
    let Some(layout) = foundation::bundle::main() else {
        return false;
    };
    layout
        .info
        .get("CFBundleURLTypes")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter_map(|e| e.get("CFBundleURLSchemes")?.as_array())
        .flatten()
        .filter_map(|s| s.as_str())
        .any(|claimed| claimed.eq_ignore_ascii_case(scheme))
}

fn main_claims_content_type(content_type: &str, roles: u32) -> bool {
    const ROLES: &[(u32, &str)] = &[
        (0x1, "None"),
        (0x2, "Viewer"),
        (0x4, "Editor"),
        (0x8, "Shell"),
    ];
    let Some(layout) = foundation::bundle::main() else {
        return false;
    };
    layout
        .info
        .get("CFBundleDocumentTypes")
        .and_then(|v| v.as_array())
        .into_iter()
        .flatten()
        .filter(|entry| {
            let role = entry
                .get("CFBundleTypeRole")
                .and_then(|r| r.as_str())
                .unwrap_or("Editor");
            ROLES
                .iter()
                .any(|(bit, name)| roles & bit != 0 && role.eq_ignore_ascii_case(name))
        })
        .filter_map(|e| e.get("LSItemContentTypes")?.as_array())
        .flatten()
        .filter_map(|t| t.as_str())
        .any(|claimed| claimed.eq_ignore_ascii_case(content_type))
}

/// `CFArrayRef LSCopyApplicationURLsForBundleIdentifier(CFStringRef
/// inBundleIdentifier, CFErrorRef *outError)`
pub unsafe extern "C" fn LSCopyApplicationURLsForBundleIdentifier(
    bundle_identifier: CFTypeRef,
    out_error: *mut CFTypeRef,
) -> CFTypeRef {
    let set_err = |code: i64| {
        if !out_error.is_null() {
            foundation::bootstrap();
            let err = foundation::error::create("NSOSStatusErrorDomain", code, "", &[]);
            // SAFETY: `out_error` checked non-null above; CF outError follows +1 rule.
            unsafe { *out_error = err as CFTypeRef };
        }
    };
    let Some(wanted) = read_string(bundle_identifier) else {
        set_err(i64::from(PARAM_ERR));
        return std::ptr::null();
    };
    let is_main = foundation::bundle::main()
        .and_then(|b| b.identifier())
        .is_some_and(|id| id.eq_ignore_ascii_case(&wanted));
    let Some(url) = is_main.then(main_bundle_url).flatten() else {
        set_err(i64::from(LS_APPLICATION_NOT_FOUND_ERR));
        return std::ptr::null();
    };
    if !out_error.is_null() {
        // SAFETY: writable out-parameter.
        unsafe { *out_error = std::ptr::null() };
    }
    let array =
        corefoundation::collections::new_array(&[url], Policy::from_type_callbacks(), false);
    // SAFETY: `url` is now retained by `array`.
    unsafe { corefoundation::api::CFRelease(url) };
    array
}

/// `CFURLRef LSCopyDefaultApplicationURLForURL(CFURLRef inURL, LSRolesMask
/// inRoleMask, CFErrorRef *outError)`
pub unsafe extern "C" fn LSCopyDefaultApplicationURLForURL(
    url: CFTypeRef,
    roles: u32,
    out_error: *mut CFTypeRef,
) -> CFTypeRef {
    let fail = |code: i64| -> CFTypeRef {
        if !out_error.is_null() {
            foundation::bootstrap();
            let err = foundation::error::create("NSOSStatusErrorDomain", code, "", &[]);
            // SAFETY: `out_error` checked non-null above; CF outError follows +1 rule.
            unsafe { *out_error = err as CFTypeRef };
        }
        std::ptr::null()
    };
    // SAFETY: `url` is a `CFURLRef` or null.
    let Some(contents) = (unsafe { corefoundation::url::as_url(url) }) else {
        return fail(i64::from(PARAM_ERR));
    };
    let claimed = match contents.file_path() {
        Some(path) => Path::new(&path)
            .extension()
            .and_then(|e| e.to_str())
            .and_then(|e| {
                corefoundation::uti::identifier_for(corefoundation::uti::FILENAME_EXTENSION, e)
            })
            .is_some_and(|uti| main_claims_content_type(&uti, roles)),
        None => main_claims_scheme(&contents.scheme()),
    };
    let Some(app_url) = claimed.then(main_bundle_url).flatten() else {
        return fail(i64::from(LS_APPLICATION_NOT_FOUND_ERR));
    };
    if !out_error.is_null() {
        // SAFETY: writable out-parameter.
        unsafe { *out_error = std::ptr::null() };
    }
    app_url
}

/// `OSStatus LSOpenFSRef(const FSRef *inRef, FSRef *outLaunchedRef)`
///
/// Resolves `inRef` and delegates to `LSOpenCFURLRef` when AppKit's
/// LaunchServices bridge is registered, otherwise reports `kLSUnknownErr`.
pub unsafe extern "C" fn LSOpenFSRef(
    in_ref: *const c_void,
    out_launched_ref: *mut c_void,
) -> OSStatus {
    let _ = out_launched_ref;
    // SAFETY: `in_ref` is null or an 80-byte `FSRef`.
    let Some(host) = (unsafe { crate::files::load_path(in_ref) }) else {
        return PARAM_ERR;
    };
    let is_dir = host.is_dir();
    let guest = prefix::ns::to_guest(&host).unwrap_or(host);
    let url = corefoundation::url::new_file_url(&guest.to_string_lossy(), is_dir);
    let status = match darwin::symbol("LSOpenCFURLRef") {
        Some(addr) => {
            // SAFETY: `LSOpenCFURLRef` has signature `(CFURLRef, CFURLRef *) -> OSStatus`.
            let open_url: unsafe extern "C" fn(CFTypeRef, *mut CFTypeRef) -> OSStatus =
                unsafe { std::mem::transmute(addr as usize) };
            unsafe { open_url(url, std::ptr::null_mut()) }
        }
        None => LS_UNKNOWN_ERR,
    };
    // SAFETY: `url` was created above at +1.
    unsafe { corefoundation::api::CFRelease(url) };
    status
}

/// `void _CSCheckFixDisable()`: turns off checks this library never made.
extern "C" fn _CSCheckFixDisable() {}

/// `OSStatus _LSSetApplicationLaunchServicesServerConnectionStatus(uint64_t
/// flags, bool (^)(CFDictionaryRef))`: whether to connect to `launchservicesd`,
/// which there is no such thing as here.
extern "C" fn set_connection_status(_flags: u64, _allow: *const c_void) -> i32 {
    0
}

/// `MDItemRef MDItemCreate(CFAllocatorRef, CFStringRef path)`: null, as for a
/// file Spotlight has not indexed, and it indexes none here.
extern "C" fn MDItemCreate(_allocator: CFTypeRef, _path: CFTypeRef) -> CFTypeRef {
    std::ptr::null()
}

/// `Boolean MDItemSetAttribute(MDItemRef, CFStringRef, CFTypeRef)`
extern "C" fn MDItemSetAttribute(_item: CFTypeRef, _name: CFTypeRef, _value: CFTypeRef) -> u8 {
    0
}

exports::exports! {
    functions {
        "LSCopyApplicationURLsForBundleIdentifier" => LSCopyApplicationURLsForBundleIdentifier,
        "LSCopyDefaultApplicationURLForURL" => LSCopyDefaultApplicationURLForURL,
        "LSCopyItemInfoForRef" => LSCopyItemInfoForRef,
        "LSCopyItemInfoForURL" => LSCopyItemInfoForURL,
        "LSGetExtensionInfo" => LSGetExtensionInfo,
        "LSOpenFSRef" => LSOpenFSRef,
        "_CSCheckFixDisable" => _CSCheckFixDisable,
        "_LSSetApplicationLaunchServicesServerConnectionStatus" => set_connection_status,
        "MDItemCreate" => MDItemCreate,
        "MDItemSetAttribute" => MDItemSetAttribute,
    }
}

pub fn data_symbols() -> Vec<(String, u64)> {
    corefoundation::base::string_globals(&[
        (
            "__kLSOpenOptionBackgroundLaunchKey",
            "_kLSOpenOptionBackgroundLaunchKey",
        ),
        ("_kLSQuarantineDataURLKey", "LSQuarantineDataURL"),
        ("_kLSQuarantineOriginURLKey", "LSQuarantineOriginURL"),
        ("_kLSQuarantineTypeKey", "LSQuarantineType"),
        (
            "_kLSQuarantineTypeOtherDownload",
            "LSQuarantineTypeOtherDownload",
        ),
        (
            "_kLSQuarantineTypeWebDownload",
            "LSQuarantineTypeWebDownload",
        ),
        (
            "_kLSSharedFileListLoginItemHidden",
            "com.apple.loginitem.HideOnLaunch",
        ),
        ("_kMDItemWhereFroms", "kMDItemWhereFroms"),
        ("_kUTTypeApplication", "com.apple.application"),
        ("_kUTTypeBundle", "com.apple.bundle"),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extension_info_finds_extension_start_and_ignores_dotfiles() {
        for (input, expected) in [
            ("Report.docx", 7),
            ("archive.tar.gz", 12),
            (".DS_Store", INVALID_EXTENSION_INDEX),
            ("trailing.", INVALID_EXTENSION_INDEX),
            ("plain", INVALID_EXTENSION_INDEX),
            ("", INVALID_EXTENSION_INDEX),
        ] {
            let units: Vec<u16> = input.encode_utf16().collect();
            let mut start = 0;
            // SAFETY: `units` owns `units.len()` UTF-16 code units and `start` is writable.
            let status = unsafe { LSGetExtensionInfo(units.len(), units.as_ptr(), &mut start) };
            assert_eq!(status, NO_ERR, "{input}");
            assert_eq!(start, expected, "{input}");
        }
    }

    #[test]
    fn item_info_populates_flags_filetype_and_extension_for_rtf_file() {
        let dir = std::env::temp_dir().join(format!("rosemary-lsinfo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("note.rtf");
        std::fs::write(&file, b"{\\rtf1}").unwrap();

        let url = corefoundation::url::new_file_url(&file.to_string_lossy(), false);
        let mut record = LSItemInfoRecord {
            flags: 0,
            filetype: 0,
            creator: 0,
            extension: std::ptr::null(),
        };
        // SAFETY: `url` is a live `CFURLRef` and `record` is writable.
        unsafe {
            let status = LSCopyItemInfoForURL(
                url,
                REQUEST_EXTENSION | REQUEST_TYPE_CREATOR | REQUEST_BASIC_FLAGS_ONLY,
                &mut record,
            );
            assert_eq!(status, NO_ERR);
            assert_ne!(record.flags & FLAG_IS_PLAIN_FILE, 0);
            assert_eq!(record.filetype, u32::from_be_bytes(*b"RTF "));
            assert_eq!(read_string(record.extension).as_deref(), Some("rtf"));
            corefoundation::api::CFRelease(record.extension);
            corefoundation::api::CFRelease(url);
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
