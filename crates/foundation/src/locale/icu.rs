use std::ffi::{CStr, CString, c_char, c_void};
use std::sync::OnceLock;

const ULOC_FULLNAME_CAPACITY: usize = 157;
const ULOC_KEYWORD_AND_VALUES_CAPACITY: usize = 100;
const CAPACITY: usize = ULOC_FULLNAME_CAPACITY + ULOC_KEYWORD_AND_VALUES_CAPACITY;
const ICU_MAJORS: std::ops::RangeInclusive<u8> = 49..=99;

type Transform = unsafe extern "C" fn(*const c_char, *mut c_char, i32, *mut i32) -> i32;

struct Api {
    canonicalize: Transform,
    add_likely_subtags: Transform,
    get_lcid: unsafe extern "C" fn(*const c_char) -> u32,
    get_locale: unsafe extern "C" fn(u32, *mut c_char, i32, *mut i32) -> i32,
}

impl Api {
    fn open(library: &CStr) -> Option<Self> {
        let handle = unsafe { libc::dlopen(library.as_ptr(), libc::RTLD_LOCAL | libc::RTLD_LAZY) };
        if handle.is_null() {
            return None;
        }
        let api = Self::resolve(handle, "").or_else(|| {
            ICU_MAJORS
                .rev()
                .find_map(|major| Self::resolve(handle, &format!("_{major}")))
        });
        if api.is_none() {
            unsafe { libc::dlclose(handle) };
        }
        api
    }

    fn resolve(handle: *mut c_void, suffix: &str) -> Option<Self> {
        let symbol = |name: &str| {
            let name = CString::new(format!("uloc_{name}{suffix}")).ok()?;
            let entry = unsafe { libc::dlsym(handle, name.as_ptr()) };
            (!entry.is_null()).then_some(entry)
        };
        unsafe {
            Some(Self {
                canonicalize: std::mem::transmute(symbol("canonicalize")?),
                add_likely_subtags: std::mem::transmute(symbol("addLikelySubtags")?),
                get_lcid: std::mem::transmute(symbol("getLCID")?),
                get_locale: std::mem::transmute(symbol("getLocaleForLCID")?),
            })
        }
    }

    #[cfg(target_os = "macos")]
    fn load() -> Option<Self> {
        Self::open(c"/usr/lib/libicucore.A.dylib")
    }

    #[cfg(not(target_os = "macos"))]
    fn load() -> Option<Self> {
        Self::open(c"libicuuc.so").or_else(|| {
            ICU_MAJORS.rev().find_map(|major| {
                let name = CString::new(format!("libicuuc.so.{major}")).ok()?;
                Self::open(&name)
            })
        })
    }

    fn code(&self, name: &CStr) -> u32 {
        unsafe { (self.get_lcid)(name.as_ptr()) }
    }

    fn without_default_script(&self, name: &str) -> Option<(CString, CString)> {
        let script = script_subtag(name)?;
        let (language, rest) = name.split_once('_')?;
        let (_, region) = rest.split_once('_')?;
        let reduced = CString::new(format!("{language}_{region}")).ok()?;
        let expanded = locale_name(|buffer, capacity, status| unsafe {
            (self.add_likely_subtags)(reduced.as_ptr(), buffer, capacity, status)
        })?;
        let language = CString::new(language).ok()?;
        (script_subtag(expanded.to_str().ok()?)? == script).then_some((language, reduced))
    }
}

fn script_subtag(name: &str) -> Option<&str> {
    let base = name.split('@').next()?;
    let script = base.split('_').nth(1)?;
    (script.len() == 4 && script.bytes().all(|byte| byte.is_ascii_alphabetic())).then_some(script)
}

fn locale_name(write: impl FnOnce(*mut c_char, i32, *mut i32) -> i32) -> Option<CString> {
    let mut buffer = [0u8; CAPACITY];
    let mut status = 0;
    let length = write(buffer.as_mut_ptr().cast(), CAPACITY as i32, &mut status);
    if status > 0 || length <= 0 || length as usize >= CAPACITY {
        return None;
    }
    CString::new(&buffer[..length as usize]).ok()
}

// FIXME (ACCURACY): Without host ICU we can only report unmapped locales.
pub(super) struct WindowsLocales(Option<Api>);

pub(super) fn windows() -> &'static WindowsLocales {
    static WINDOWS: OnceLock<WindowsLocales> = OnceLock::new();
    WINDOWS.get_or_init(|| WindowsLocales(Api::load()))
}

impl WindowsLocales {
    #[cfg(test)]
    pub(super) fn available(&self) -> bool {
        self.0.is_some()
    }

    pub(super) fn code(&self, identifier: Vec<u8>) -> u32 {
        if identifier.is_empty() || !identifier.is_ascii() || identifier.len() >= CAPACITY {
            return 0;
        }
        let (Some(api), Ok(identifier)) = (&self.0, CString::new(identifier)) else {
            return 0;
        };
        let Some(name) = locale_name(|buffer, capacity, status| unsafe {
            (api.canonicalize)(identifier.as_ptr(), buffer, capacity, status)
        }) else {
            return 0;
        };
        let code = api.code(&name);
        if let Ok(text) = name.to_str()
            && let Some((language, reduced)) = api.without_default_script(text)
            && code == api.code(&language)
        {
            return api.code(&reduced);
        }
        code
    }

    pub(super) fn identifier(&self, code: u32) -> Option<String> {
        let api = self.0.as_ref()?;
        let name = locale_name(|buffer, capacity, status| unsafe {
            (api.get_locale)(code, buffer, capacity, status)
        })?;
        let text = name.to_str().ok()?;
        if let Some((_, reduced)) = api.without_default_script(text)
            && api.code(&reduced) == code
        {
            return reduced.into_string().ok();
        }
        if script_subtag(text).is_some() {
            return Some(text.replacen('_', "-", 1));
        }
        name.into_string().ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_icu_reports_unmapped_locales() {
        let locales = WindowsLocales(None);
        assert_eq!(locales.code(b"en_US".to_vec()), 0);
        assert_eq!(locales.identifier(0x0409), None);
    }
}
