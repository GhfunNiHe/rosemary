//! Process Manager functions exported through ApplicationServices:
//! `GetProcessForPID` and `ProcessInformationCopyDictionary`.

use std::path::Path;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;

use crate::cf::{self, Retained};

type OSStatus = i32;
const NO_ERR: OSStatus = 0;
const PARAM_ERR: OSStatus = -50;
const PROC_NOT_FOUND: OSStatus = -600;

/// `ProcessSerialNumber { UInt32 highLongOfPSN; UInt32 lowLongOfPSN; }`.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct ProcessSerialNumber {
    pub high: u32,
    pub low: u32,
}

const K_CURRENT_PROCESS_PSN: ProcessSerialNumber = ProcessSerialNumber { high: 0, low: 2 };
const K_NO_PROCESS_PSN: ProcessSerialNumber = ProcessSerialNumber { high: 0, low: 0 };

struct BundleInfo {
    creator: String,
    file_type: String,
    name: String,
}

fn bundle_info_from_layout(layout: &foundation::bundle::Layout) -> BundleInfo {
    BundleInfo {
        creator: layout
            .info_string("CFBundleSignature")
            .unwrap_or("APPL")
            .to_owned(),
        file_type: layout
            .info_string("CFBundlePackageType")
            .unwrap_or("APPL")
            .to_owned(),
        name: layout
            .display_name()
            .unwrap_or("Rosemary Process")
            .to_owned(),
    }
}

fn current_bundle_info() -> BundleInfo {
    foundation::bundle::main().map_or_else(
        || BundleInfo {
            creator: "APPL".to_owned(),
            file_type: "APPL".to_owned(),
            name: "Rosemary Process".to_owned(),
        },
        bundle_info_from_layout,
    )
}

fn bundle_info_for_path(path: &str) -> BundleInfo {
    match foundation::bundle::Layout::enclosing(Path::new(path)) {
        Some(layout) => bundle_info_from_layout(&layout),
        None => {
            let name = Path::new(path)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("Process")
                .to_owned();
            BundleInfo {
                creator: "APPL".to_owned(),
                file_type: "APPL".to_owned(),
                name,
            }
        }
    }
}

fn cf_number(value: i64) -> Retained {
    corefoundation::bootstrap();
    Retained::new(corefoundation::collections::new_number(
        corefoundation::collections::Number::Integer(value),
    ))
}

struct DictionaryBuilder {
    entries: Vec<(CFTypeRef, CFTypeRef)>,
    owned_keys: Vec<Retained>,
    owned_values: Vec<Retained>,
}

impl DictionaryBuilder {
    fn new() -> Self {
        Self {
            entries: Vec::new(),
            owned_keys: Vec::new(),
            owned_values: Vec::new(),
        }
    }

    fn push_owned(&mut self, key: &str, value: Retained) {
        let key = cf::cf_string(key);
        self.entries.push((key.as_ptr(), value.as_ptr()));
        self.owned_keys.push(key);
        self.owned_values.push(value);
    }

    fn push_string(&mut self, key: &str, value: &str) {
        self.push_owned(key, cf::cf_string(value));
    }

    fn push_immortal(&mut self, key: &str, value: CFTypeRef) {
        let key = cf::cf_string(key);
        self.entries.push((key.as_ptr(), value));
        self.owned_keys.push(key);
    }

    fn finish(self) -> CFTypeRef {
        corefoundation::bootstrap();
        corefoundation::collections::new_dictionary(
            &self.entries,
            Policy::from_key_callbacks(),
            Policy::from_type_callbacks(),
            false,
        )
    }
}

fn build_dictionary(
    psn: ProcessSerialNumber,
    pid: i32,
    ppid: i32,
    path: &str,
    bundle: &BundleInfo,
) -> CFTypeRef {
    let mut dict = DictionaryBuilder::new();
    dict.push_string("FileCreator", &bundle.creator);
    dict.push_string("FileType", &bundle.file_type);
    dict.push_owned("ProcessID", cf_number(i64::from(pid)));
    dict.push_owned("ParentProcessID", cf_number(i64::from(ppid)));
    dict.push_string("ProcessName", &bundle.name);
    dict.push_string("ProcessPath", path);

    let mut psn_bytes = [0u8; 8];
    psn_bytes[..4].copy_from_slice(&psn.high.to_le_bytes());
    psn_bytes[4..].copy_from_slice(&psn.low.to_le_bytes());
    // SAFETY: `psn_bytes` is readable for its length, and CFDataCreate copies it.
    let psn_data = unsafe {
        corefoundation::api::CFDataCreate(
            std::ptr::null(),
            psn_bytes.as_ptr(),
            psn_bytes.len() as isize,
        )
    };
    if !psn_data.is_null() {
        dict.push_owned("PSN", Retained::new(psn_data));
    }

    dict.push_immortal(
        "IsApplication",
        corefoundation::collections::boolean(bundle.file_type == "APPL"),
    );
    dict.push_immortal(
        "IsBackgroundOnly",
        corefoundation::collections::boolean(false),
    );
    dict.push_immortal("IsClassic", corefoundation::collections::boolean(false));
    dict.push_immortal("IsNative", corefoundation::collections::boolean(true));
    dict.finish()
}

/// `OSErr GetProcessForPID(pid_t pid, ProcessSerialNumber *psn)`
pub(crate) unsafe extern "C" fn GetProcessForPID(
    pid: i32,
    psn_out: *mut ProcessSerialNumber,
) -> i16 {
    if psn_out.is_null() {
        return PARAM_ERR as i16;
    }
    if pid <= 0 {
        return PROC_NOT_FOUND as i16;
    }
    if pid == darwin::process::getpid() {
        // SAFETY: the caller supplied a writable ProcessSerialNumber.
        unsafe { *psn_out = K_CURRENT_PROCESS_PSN };
        return NO_ERR as i16;
    }
    if darwin::process::describe(pid).is_some() {
        // SAFETY: the caller supplied a writable ProcessSerialNumber.
        unsafe {
            *psn_out = ProcessSerialNumber {
                high: 0,
                low: pid as u32,
            };
        }
        return NO_ERR as i16;
    }
    PROC_NOT_FOUND as i16
}

/// `CFDictionaryRef ProcessInformationCopyDictionary(const ProcessSerialNumber *psn, UInt32 infoMode)`
pub(crate) unsafe extern "C" fn ProcessInformationCopyDictionary(
    psn: *const ProcessSerialNumber,
    _info_mode: u32,
) -> CFTypeRef {
    let requested = if psn.is_null() {
        K_CURRENT_PROCESS_PSN
    } else {
        // SAFETY: the caller passes a readable ProcessSerialNumber when non-null.
        unsafe { *psn }
    };
    if requested == K_NO_PROCESS_PSN {
        return std::ptr::null();
    }

    let current_pid: i32 = darwin::process::getpid();
    let is_current = requested == K_CURRENT_PROCESS_PSN
        || (requested.high == 0 && requested.low == current_pid as u32);
    let (pid, normalized_psn) = if is_current {
        (current_pid, K_CURRENT_PROCESS_PSN)
    } else if requested.high == 0 && requested.low != 0 && requested.low <= i32::MAX as u32 {
        let pid = requested.low as i32;
        if pid == current_pid || darwin::process::describe(pid).is_some() {
            (pid, requested)
        } else {
            return std::ptr::null();
        }
    } else {
        return std::ptr::null();
    };

    let process = if pid == current_pid {
        darwin::process::me()
    } else {
        darwin::process::describe(pid)
    };
    let path = process
        .as_ref()
        .map(|process| process.path.clone())
        .unwrap_or_default();
    let ppid = process.as_ref().map_or(1, |process| process.ppid);
    let bundle = if pid == current_pid {
        current_bundle_info()
    } else {
        bundle_info_for_path(&path)
    };
    build_dictionary(normalized_psn, pid, ppid, &path, &bundle)
}

exports::exports! {
    functions {
        "GetProcessForPID" => GetProcessForPID,
        "ProcessInformationCopyDictionary" => ProcessInformationCopyDictionary,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dictionary_string(dict: CFTypeRef, key: &str) -> String {
        let cf_key = cf::cf_string(key);
        // SAFETY: live dictionary and CFString key.
        let value = unsafe { corefoundation::api::CFDictionaryGetValue(dict, cf_key.as_ptr()) };
        assert!(!value.is_null(), "missing dictionary key {key}");
        cf::string_utf8(value).unwrap_or_else(|| panic!("{key} is not a CFString"))
    }

    #[test]
    fn get_process_for_pid_reports_current_process_and_errors() {
        assert_eq!(std::mem::size_of::<ProcessSerialNumber>(), 8);
        assert_eq!(std::mem::offset_of!(ProcessSerialNumber, high), 0);
        assert_eq!(std::mem::offset_of!(ProcessSerialNumber, low), 4);
        let current = darwin::process::getpid();
        let mut psn = K_NO_PROCESS_PSN;
        // SAFETY: valid writable output pointer.
        assert_eq!(unsafe { GetProcessForPID(current, &mut psn) }, 0);
        assert_eq!(psn, K_CURRENT_PROCESS_PSN);
        assert_eq!(
            unsafe { GetProcessForPID(0, &mut psn) },
            PROC_NOT_FOUND as i16
        );
        assert_eq!(
            unsafe { GetProcessForPID(-1, &mut psn) },
            PROC_NOT_FOUND as i16
        );
        assert_eq!(
            unsafe { GetProcessForPID(current, std::ptr::null_mut()) },
            PARAM_ERR as i16
        );
    }

    #[test]
    fn process_dictionary_exposes_identity_and_creator() {
        let current = darwin::process::getpid();
        let mut psn = K_NO_PROCESS_PSN;
        assert_eq!(unsafe { GetProcessForPID(current, &mut psn) }, 0);
        // SAFETY: live ProcessSerialNumber and valid mode mask.
        let dict = unsafe { ProcessInformationCopyDictionary(&psn, 0xffff_ffff) };
        assert!(!dict.is_null());

        let creator = dictionary_string(dict, "FileCreator");
        assert_eq!(creator.len(), 4);
        assert_eq!(dictionary_string(dict, "FileType").len(), 4);

        let pid_key = cf::cf_string("ProcessID");
        // SAFETY: live dictionary and key.
        let pid_value =
            unsafe { corefoundation::api::CFDictionaryGetValue(dict, pid_key.as_ptr()) };
        // SAFETY: live CFNumber value.
        let got_pid = unsafe { corefoundation::collections::number(pid_value) }
            .expect("ProcessID is a number")
            .as_i64();
        assert_eq!(got_pid, i64::from(current));

        let native_key = cf::cf_string("IsNative");
        // SAFETY: live dictionary and key.
        let native_value =
            unsafe { corefoundation::api::CFDictionaryGetValue(dict, native_key.as_ptr()) };
        // SAFETY: live CFBoolean value.
        assert_eq!(
            unsafe { corefoundation::api::CFBooleanGetValue(native_value) },
            1
        );

        let psn_key = cf::cf_string("PSN");
        // SAFETY: live dictionary and key.
        let psn_value =
            unsafe { corefoundation::api::CFDictionaryGetValue(dict, psn_key.as_ptr()) };
        assert_eq!(cf::data_bytes(psn_value).map(|bytes| bytes.len()), Some(8));

        // SAFETY: +1 dictionary from ProcessInformationCopyDictionary.
        unsafe { corefoundation::api::CFRelease(dict) };
    }

    #[test]
    fn process_dictionary_matches_word_file_creator_lookup() {
        let bundle = BundleInfo {
            creator: "MSWD".to_owned(),
            file_type: "APPL".to_owned(),
            name: "Word".to_owned(),
        };
        let path = "/Applications/Microsoft Word.app/Contents/MacOS/Microsoft Word";
        let dict = build_dictionary(K_CURRENT_PROCESS_PSN, 101, 1, path, &bundle);
        assert!(!dict.is_null());
        assert_eq!(dictionary_string(dict, "FileCreator"), "MSWD");
        assert_eq!(dictionary_string(dict, "FileType"), "APPL");
        assert_eq!(dictionary_string(dict, "ProcessName"), "Word");
        assert_eq!(dictionary_string(dict, "ProcessPath"), path);

        // UTGetOSTypeFromString interprets the four characters as a big-endian OSType.
        let creator = dictionary_string(dict, "FileCreator");
        let ostype = u32::from_be_bytes(creator.as_bytes().try_into().expect("four bytes"));
        assert_eq!(ostype, u32::from_be_bytes(*b"MSWD"));

        let app_key = cf::cf_string("IsApplication");
        // SAFETY: live dictionary and key.
        let app_value =
            unsafe { corefoundation::api::CFDictionaryGetValue(dict, app_key.as_ptr()) };
        // SAFETY: live CFBoolean value.
        assert_eq!(
            unsafe { corefoundation::api::CFBooleanGetValue(app_value) },
            1
        );

        let psn_key = cf::cf_string("PSN");
        // SAFETY: live dictionary and key.
        let psn_value =
            unsafe { corefoundation::api::CFDictionaryGetValue(dict, psn_key.as_ptr()) };
        assert_eq!(
            cf::data_bytes(psn_value),
            Some(vec![0, 0, 0, 0, 2, 0, 0, 0])
        );

        // SAFETY: +1 dictionary from build_dictionary.
        unsafe { corefoundation::api::CFRelease(dict) };
    }

    #[test]
    fn process_dictionary_rejects_invalid_serial_numbers() {
        let no_process = K_NO_PROCESS_PSN;
        // SAFETY: live ProcessSerialNumber input.
        assert!(unsafe { ProcessInformationCopyDictionary(&no_process, 0) }.is_null());
        let foreign = ProcessSerialNumber { high: 1, low: 2 };
        // SAFETY: live ProcessSerialNumber input.
        assert!(unsafe { ProcessInformationCopyDictionary(&foreign, 0) }.is_null());
    }
}
