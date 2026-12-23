//! CFNetwork's HTTP message and authentication surface, after Apple's
//! `<CFNetwork/CFHTTPMessage.h>`, `<CFNetwork/CFHTTPAuthentication.h>` and the
//! handful of `<CFNetwork/CFNetwork.h>` globals Microsoft Word reads.
//!
//! A `CFHTTPMessageRef` is an Objective-C object, as Apple's is, so `CFRetain`
//! and `CFRelease` (which the runtime forwards to `objc_retain`/`objc_release`)
//! balance it, and a request or response is a small Rust struct behind the
//! object. The message owns its method/URL/version, an ordered list of header
//! fields, and its body; the `Copy…` calls build a fresh CoreFoundation object
//! on demand and hand it back at +1, which is exactly what a `Copy` returns.
//!
//! `CFHTTPAuthenticationRef` is parsed out of a response's `WWW-Authenticate`
//! header: the scheme (`Basic`, `Digest`, `NTLM`, `Negotiate`) and, when one is
//! present, its realm. Only `Basic` credentials are actually applied - the
//! `Authorization` header is set from the supplied user name and password - and
//! the rest are described so a caller can tell what the server wants.
//!
//! Nothing here opens a socket. `CFNetworkCopyProxiesForAutoConfigurationScript`
//! answers "no proxies", which is what an unreachable PAC file leaves a client
//! with, and no work here needs the network.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::sync::OnceLock;

use corefoundation::api::Boolean;
use corefoundation::base::{CFIndex, CFTypeID, CFTypeRef};
use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

/// The object a `CFHTTPMessageRef` is.
#[repr(C)]
struct MessageBody {
    isa: *const c_void,
    /// From `Box::into_raw`, freed by `-dealloc`.
    message: *mut HttpMessage,
}

/// What a message says. A message is either a request or a response.
struct HttpMessage {
    request: Option<Request>,
    response: Option<Response>,
    /// Header fields, in the order they were set or parsed.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Whether the header block is complete. `CreateRequest` makes one that is;
    /// `CreateEmpty` makes one that only becomes so once the terminating blank
    /// line has been appended.
    complete: bool,
    /// Bytes appended before the header block was complete, for a message made
    /// by `CreateEmpty`.
    incoming: Vec<u8>,
}

struct Request {
    method: String,
    /// A retained `CFURLRef`, or null.
    url: CFTypeRef,
    /// Raw request target from `AppendBytes` or derived from `url`.
    target: Option<String>,
    version: String,
}

struct Response {
    status_code: i32,
    status_line: String,
    version: String,
}

/// The object a `CFHTTPAuthenticationRef` is.
#[repr(C)]
struct AuthenticationBody {
    isa: *const c_void,
    /// From `Box::into_raw`, freed by `-dealloc`.
    authentication: *mut Authentication,
}

struct Authentication {
    /// The scheme the server named, e.g. `Basic`, or empty when none could be
    /// parsed.
    scheme: String,
    /// The `realm` parameter, if the challenge carried one.
    realm: Option<String>,
}

fn is_instance(object: CFTypeRef, class: &'static Class) -> bool {
    // SAFETY: nil or a live object, which is what the entry points are handed.
    !object.is_null()
        && unsafe { objc::object::class_of(object as Id) }.is_some_and(|c| std::ptr::eq(c, class))
}

fn message_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let class =
            corefoundation::base::register(c"CFHTTPMessage", None, size_of::<MessageBody>(), true);
        class.add_method(
            objc::sel::get("dealloc"),
            message_dealloc as *const c_void,
            c"v16@0:8",
        );
        class
    })
}

fn authentication_class() -> &'static Class {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    CLASS.get_or_init(|| {
        let class = corefoundation::base::register(
            c"CFHTTPAuthentication",
            None,
            size_of::<AuthenticationBody>(),
            true,
        );
        class.add_method(
            objc::sel::get("dealloc"),
            authentication_dealloc as *const c_void,
            c"v16@0:8",
        );
        class
    })
}

/// The message behind a `CFHTTPMessageRef`, or `None` for anything else.
fn message_of<'a>(object: CFTypeRef) -> Option<&'a mut HttpMessage> {
    if !is_instance(object, message_class()) {
        return None;
    }
    // SAFETY: an instance of the message class, whose body `make_message` wrote.
    Some(unsafe { &mut *((*(object as *mut MessageBody)).message) })
}

/// The authentication behind a `CFHTTPAuthenticationRef`, or `None`.
fn authentication_of<'a>(object: CFTypeRef) -> Option<&'a Authentication> {
    if !is_instance(object, authentication_class()) {
        return None;
    }
    // SAFETY: an instance of the authentication class, whose body `make_authentication` wrote.
    Some(unsafe { &*(*(object as *mut AuthenticationBody)).authentication })
}

/// A new message at +1.
fn make_message(message: HttpMessage) -> CFTypeRef {
    // SAFETY: `MessageBody` is the layout the class was registered with.
    let body: *mut MessageBody = unsafe { corefoundation::base::allocate(message_class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: freshly allocated.
    unsafe { (*body).message = Box::into_raw(Box::new(message)) };
    body as CFTypeRef
}

/// A new authentication at +1.
fn make_authentication(authentication: Authentication) -> CFTypeRef {
    // SAFETY: `AuthenticationBody` is the layout the class was registered with.
    let body: *mut AuthenticationBody =
        unsafe { corefoundation::base::allocate(authentication_class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: freshly allocated.
    unsafe { (*body).authentication = Box::into_raw(Box::new(authentication)) };
    body as CFTypeRef
}

/// A `CFStringRef` for `text` at +1.
fn string(text: &str) -> CFTypeRef {
    corefoundation::string::from_bytes(text.as_bytes(), false)
}

/// The text of a `CFStringRef`, or `None` if `value` is null or not a string.
fn text_of(value: CFTypeRef) -> Option<String> {
    // SAFETY: null or a live object; `as_string` refuses anything but a string.
    let string = unsafe { corefoundation::string::as_string(value) }?;
    Some(String::from_utf8_lossy(&string.utf8()).into_owned())
}

fn release(object: CFTypeRef) {
    if !object.is_null() {
        objc::arc::release(object as Id);
    }
}

/// The bytes of a `CFDataRef`, or `None` for anything else.
fn data_of(value: CFTypeRef) -> Option<Vec<u8>> {
    if value.is_null() {
        return None;
    }
    // SAFETY: null or a live object; the length and byte pointer of a non-data
    // object are harmless to ask for (they answer zero/null).
    let length = unsafe { corefoundation::api::CFDataGetLength(value) };
    if length < 0 {
        return None;
    }
    let bytes = unsafe { corefoundation::api::CFDataGetBytePtr(value) };
    if bytes.is_null() && length > 0 {
        return None;
    }
    // SAFETY: `bytes` covers `length` bytes of the data object.
    Some(unsafe { std::slice::from_raw_parts(bytes, length as usize) }.to_vec())
}

/// A lookup table keyed by header name, compared case-insensitively as HTTP
/// requires.
fn header<'a>(message: &'a HttpMessage, name: &str) -> Option<&'a str> {
    message
        .headers
        .iter()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn set_header(message: &mut HttpMessage, name: &str, value: &str) {
    if let Some(entry) = message
        .headers
        .iter_mut()
        .find(|(field, _)| field.eq_ignore_ascii_case(name))
    {
        entry.1 = value.to_string();
    } else {
        message.headers.push((name.to_string(), value.to_string()));
    }
}

fn remove_header(message: &mut HttpMessage, name: &str) {
    message
        .headers
        .retain(|(field, _)| !field.eq_ignore_ascii_case(name));
}

/// Strip any `#fragment` component from a request target or URL path.
fn strip_fragment(s: &str) -> &str {
    s.split('#').next().unwrap_or(s)
}

/// The request target to serialize for `url`: the path and query of an absolute
/// URL (with any `#fragment` removed), or `/` when there is none.
fn request_target(url: CFTypeRef) -> String {
    if url.is_null() {
        return "/".to_string();
    }
    // SAFETY: null or a live URL; a URL answers its own text.
    let text = unsafe { corefoundation::api::CFURLGetString(url) };
    let Some(full) = text_of(text) else {
        return "/".to_string();
    };
    let full = strip_fragment(&full);
    // Skip `scheme://authority`, then start the target at the earliest `/`
    // (the path) or `?` (a query with no path). A query before any slash still
    // needs the leading `/`, as in `https://h?q=/x` -> `/?q=/x`, not `/x`.
    let Some(scheme) = full.find("://") else {
        return if full.is_empty() {
            "/".to_string()
        } else {
            full.to_string()
        };
    };
    let after_authority = &full[scheme + 3..];
    let first_break = [after_authority.find('/'), after_authority.find('?')]
        .into_iter()
        .flatten()
        .min();
    match first_break {
        Some(at) if after_authority.as_bytes()[at] == b'?' => {
            format!("/{}", &after_authority[at..])
        }
        Some(at) => after_authority[at..].to_string(),
        None => "/".to_string(),
    }
}

/// Serialize `message` as it would go on the wire.
fn serialize(message: &HttpMessage) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(request) = &message.request {
        out.extend_from_slice(request.method.as_bytes());
        out.push(b' ');
        let target = match request.target.as_deref() {
            Some(t) if !t.is_empty() => strip_fragment(t).to_string(),
            _ => request_target(request.url),
        };
        out.extend_from_slice(target.as_bytes());
        out.push(b' ');
        out.extend_from_slice(request.version.as_bytes());
        out.extend_from_slice(b"\r\n");
    } else if let Some(response) = &message.response {
        out.extend_from_slice(response.status_line.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    for (field, value) in &message.headers {
        out.extend_from_slice(field.as_bytes());
        out.extend_from_slice(b": ");
        out.extend_from_slice(value.as_bytes());
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"\r\n");
    out.extend_from_slice(&message.body);
    out
}

/// Parse a header block (`bytes` ending at the blank line) into `message`.
///
/// Returns the number of bytes consumed, terminator included, or `None` while
/// the block is still incomplete.
fn parse_headers(message: &mut HttpMessage, bytes: &[u8]) -> Option<usize> {
    let (content_end, consumed) = header_end(bytes)?;
    let block = &bytes[..content_end];
    // The block is split on line endings; the first line is the start line, the
    // rest are fields.
    let mut lines = split_lines(block);
    let start = lines.next()?;
    if message.request.is_some() {
        let mut parts = start.splitn(3, ' ');
        let method = parts.next().unwrap_or("");
        let target = parts.next().unwrap_or("");
        let version = parts.next().unwrap_or("");
        let target_clean = strip_fragment(target);
        let request = message.request.as_mut()?;
        request.method = method.to_string();
        request.version = version.to_string();
        request.target = if target_clean.is_empty() {
            None
        } else {
            Some(target_clean.to_string())
        };
        if !request.url.is_null() {
            // SAFETY: release any previous URL owned by this request.
            unsafe { corefoundation::api::CFRelease(request.url) };
            request.url = std::ptr::null();
        }
        if !target_clean.is_empty() {
            let target_str = string(target_clean);
            // SAFETY: `target_str` is a valid CFStringRef we own.
            let url = unsafe {
                corefoundation::api::CFURLCreateWithString(
                    std::ptr::null(),
                    target_str,
                    std::ptr::null(),
                )
            };
            release(target_str);
            request.url = url;
        }
    } else if let Some(response) = message.response.as_mut() {
        let mut parts = start.splitn(3, ' ');
        let version = parts.next().unwrap_or("");
        let code = parts.next().unwrap_or("0");
        let reason = parts.next().unwrap_or("");
        response.version = version.to_string();
        response.status_code = code.trim().parse().unwrap_or(0);
        response.status_line = match reason.is_empty() {
            true => format!("{version} {code}"),
            false => format!("{version} {code} {reason}"),
        };
    }
    for line in lines {
        if let Some((field, value)) = line.split_once(':') {
            set_header(message, field.trim(), value.trim());
        }
    }
    Some(consumed)
}

/// The end of a header block: where its content stops, and how many bytes to
/// consume to skip the blank line that terminates it (either CRLF CRLF or LF
/// LF).
fn header_end(bytes: &[u8]) -> Option<(usize, usize)> {
    let mut at = 0;
    while at < bytes.len() {
        if at + 3 < bytes.len() && &bytes[at..at + 4] == b"\r\n\r\n" {
            return Some((at, at + 4));
        }
        if at + 1 < bytes.len() && bytes[at] == b'\n' && bytes[at + 1] == b'\n' {
            return Some((at, at + 2));
        }
        at += 1;
    }
    None
}

fn split_lines(block: &[u8]) -> impl Iterator<Item = &str> {
    block
        .split(|b| *b == b'\n')
        .map(|line| {
            std::str::from_utf8(line)
                .unwrap_or("")
                .trim_end_matches('\r')
        })
        .filter(|line| !line.is_empty())
}

/// `CFStringRef CFHTTPMessageCopyRequestMethod(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyRequestMethod(message: CFTypeRef) -> CFTypeRef {
    match message_of(message).and_then(|m| m.request.as_ref()) {
        Some(request) => string(&request.method),
        None => std::ptr::null(),
    }
}

/// `CFURLRef CFHTTPMessageCopyRequestURL(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyRequestURL(message: CFTypeRef) -> CFTypeRef {
    let Some(url) = message_of(message).and_then(|m| m.request.as_ref().map(|r| r.url)) else {
        return std::ptr::null();
    };
    if url.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a URL this message retains.
    unsafe { corefoundation::api::CFRetain(url) }
}

/// `CFStringRef CFHTTPMessageCopyVersion(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyVersion(message: CFTypeRef) -> CFTypeRef {
    let Some(message) = message_of(message) else {
        return std::ptr::null();
    };
    match (&message.request, &message.response) {
        (Some(request), _) => string(&request.version),
        (_, Some(response)) => string(&response.version),
        _ => std::ptr::null(),
    }
}

/// `CFStringRef CFHTTPMessageCopyResponseStatusLine(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyResponseStatusLine(message: CFTypeRef) -> CFTypeRef {
    match message_of(message).and_then(|m| m.response.as_ref()) {
        Some(response) => string(&response.status_line),
        None => std::ptr::null(),
    }
}

/// `CFIndex CFHTTPMessageGetResponseStatusCode(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageGetResponseStatusCode(message: CFTypeRef) -> CFIndex {
    message_of(message)
        .and_then(|m| m.response.as_ref())
        .map_or(0, |response| response.status_code as CFIndex)
}

/// `Boolean CFHTTPMessageIsHeaderComplete(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageIsHeaderComplete(message: CFTypeRef) -> Boolean {
    message_of(message).is_some_and(|m| m.complete) as Boolean
}

/// `CFStringRef CFHTTPMessageCopyHeaderFieldValue(CFHTTPMessageRef, CFStringRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyHeaderFieldValue(
    message: CFTypeRef,
    field: CFTypeRef,
) -> CFTypeRef {
    let Some(message) = message_of(message) else {
        return std::ptr::null();
    };
    let Some(name) = text_of(field) else {
        return std::ptr::null();
    };
    match header(message, &name) {
        Some(value) => string(value),
        None => std::ptr::null(),
    }
}

/// `CFDictionaryRef CFHTTPMessageCopyAllHeaderFields(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyAllHeaderFields(message: CFTypeRef) -> CFTypeRef {
    let Some(message) = message_of(message) else {
        return std::ptr::null();
    };
    // Build (key, value) pairs of fresh strings; the dictionary retains them, so
    // each temporary is released once it is in.
    let mut pairs: Vec<(CFTypeRef, CFTypeRef)> = Vec::with_capacity(message.headers.len());
    let mut temporaries: Vec<CFTypeRef> = Vec::with_capacity(message.headers.len() * 2);
    for (field, value) in &message.headers {
        let key = string(field);
        let value = string(value);
        temporaries.push(key);
        temporaries.push(value);
        pairs.push((key, value));
    }
    let dictionary = corefoundation::collections::new_dictionary(
        &pairs,
        corefoundation::callbacks::Policy::from_key_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    for temporary in temporaries {
        release(temporary);
    }
    dictionary
}

/// `CFDataRef CFHTTPMessageCopyBody(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopyBody(message: CFTypeRef) -> CFTypeRef {
    let Some(message) = message_of(message) else {
        return std::ptr::null();
    };
    create_data(&message.body)
}

/// A `CFDataRef` for `bytes` at +1.
fn create_data(bytes: &[u8]) -> CFTypeRef {
    // SAFETY: `bytes` is a live slice for the duration of the call.
    unsafe {
        corefoundation::api::CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as CFIndex)
    }
}

/// `CFDataRef CFHTTPMessageCopySerializedMessage(CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPMessageCopySerializedMessage(message: CFTypeRef) -> CFTypeRef {
    let Some(message) = message_of(message) else {
        return std::ptr::null();
    };
    create_data(&serialize(message))
}

/// `void CFHTTPMessageSetHeaderFieldValue(CFHTTPMessageRef, CFStringRef, CFStringRef)`
///
/// A null `value` removes the field, as Apple's does.
pub unsafe extern "C" fn CFHTTPMessageSetHeaderFieldValue(
    message: CFTypeRef,
    field: CFTypeRef,
    value: CFTypeRef,
) {
    let Some(message) = message_of(message) else {
        return;
    };
    let Some(name) = text_of(field) else {
        return;
    };
    match text_of(value) {
        Some(value) => set_header(message, &name, &value),
        None => remove_header(message, &name),
    }
}

/// `void CFHTTPMessageSetBody(CFHTTPMessageRef, CFDataRef)`
pub unsafe extern "C" fn CFHTTPMessageSetBody(message: CFTypeRef, body: CFTypeRef) {
    let Some(message) = message_of(message) else {
        return;
    };
    message.body = data_of(body).unwrap_or_default();
}

/// `Boolean CFHTTPMessageAppendBytes(CFHTTPMessageRef, const UInt8 *, CFIndex)`
///
/// Only a message made by `CFHTTPMessageCreateEmpty` accumulates; a complete one
/// answers false, as Apple's does.
pub unsafe extern "C" fn CFHTTPMessageAppendBytes(
    message: CFTypeRef,
    bytes: *const u8,
    length: CFIndex,
) -> Boolean {
    let Some(message) = message_of(message) else {
        return 0;
    };
    if message.complete || length < 0 || (bytes.is_null() && length > 0) {
        return 0;
    }
    // SAFETY: the caller says `bytes` covers `length` bytes.
    let appended = match length {
        0 => &[][..],
        _ => unsafe { std::slice::from_raw_parts(bytes, length as usize) },
    };
    message.incoming.extend_from_slice(appended);
    let incoming = std::mem::take(&mut message.incoming);
    match parse_headers(message, &incoming) {
        Some(consumed) => {
            message.complete = true;
            // Whatever trails the header block is the start of the body.
            if consumed < incoming.len() {
                message.body = incoming[consumed..].to_vec();
            }
            1
        }
        None => {
            message.incoming = incoming;
            1
        }
    }
}

/// `CFHTTPMessageRef CFHTTPMessageCreateRequest(CFAllocatorRef, CFStringRef method, CFURLRef url, CFStringRef version)`
pub unsafe extern "C" fn CFHTTPMessageCreateRequest(
    _allocator: CFTypeRef,
    method: CFTypeRef,
    url: CFTypeRef,
    version: CFTypeRef,
) -> CFTypeRef {
    // SAFETY: a URL this message takes a reference on.
    let retained = match url.is_null() {
        true => std::ptr::null(),
        false => unsafe { corefoundation::api::CFRetain(url) },
    };
    make_message(HttpMessage {
        request: Some(Request {
            method: text_of(method).unwrap_or_default(),
            url: retained,
            target: None,
            version: text_of(version).unwrap_or_else(|| "HTTP/1.1".to_string()),
        }),
        response: None,
        headers: Vec::new(),
        body: Vec::new(),
        complete: true,
        incoming: Vec::new(),
    })
}

/// `CFHTTPMessageRef CFHTTPMessageCreateEmpty(CFAllocatorRef, Boolean isRequest)`
pub unsafe extern "C" fn CFHTTPMessageCreateEmpty(
    _allocator: CFTypeRef,
    is_request: Boolean,
) -> CFTypeRef {
    let (request, response) = match is_request != 0 {
        true => (
            Some(Request {
                method: String::new(),
                url: std::ptr::null(),
                target: None,
                version: String::new(),
            }),
            None,
        ),
        false => (
            None,
            Some(Response {
                status_code: 0,
                status_line: String::new(),
                version: String::new(),
            }),
        ),
    };
    make_message(HttpMessage {
        request,
        response,
        headers: Vec::new(),
        body: Vec::new(),
        complete: false,
        incoming: Vec::new(),
    })
}

/// `CFTypeID CFHTTPMessageGetTypeID(void)`
pub unsafe extern "C" fn CFHTTPMessageGetTypeID() -> CFTypeID {
    corefoundation::base::type_id_of(message_class())
}

/// `Boolean CFHTTPMessageApplyCredentialDictionary(CFHTTPMessageRef, CFHTTPAuthenticationRef, CFDictionaryRef, CFStreamError *)`
///
/// Applies a `Basic` credential by setting the `Authorization` header. Any other
/// scheme answers false, as does a dictionary missing the user name or password.
pub unsafe extern "C" fn CFHTTPMessageApplyCredentialDictionary(
    message: CFTypeRef,
    authentication: CFTypeRef,
    credentials: CFTypeRef,
    _error: CFTypeRef,
) -> Boolean {
    let Some(message) = message_of(message) else {
        return 0;
    };
    let scheme = authentication_of(authentication).map(|a| a.scheme.clone());
    if !scheme.is_some_and(|scheme| scheme.eq_ignore_ascii_case("Basic")) {
        return 0;
    }
    let user = dictionary_string(credentials, "kCFHTTPAuthenticationUsername");
    let password = dictionary_string(credentials, "kCFHTTPAuthenticationPassword");
    let (Some(user), Some(password)) = (user, password) else {
        return 0;
    };
    let encoded = base64(format!("{user}:{password}").as_bytes());
    set_header(message, "Authorization", &format!("Basic {encoded}"));
    1
}

/// The string value `credentials` holds under `key`, or `None`.
fn dictionary_string(dictionary: CFTypeRef, key: &str) -> Option<String> {
    if dictionary.is_null() {
        return None;
    }
    let lookup = string(key);
    // SAFETY: a live dictionary and a string this runtime made.
    let value = unsafe { corefoundation::api::CFDictionaryGetValue(dictionary, lookup) };
    let found = text_of(value);
    release(lookup);
    found
}

/// `CFHTTPAuthenticationRef CFHTTPAuthenticationCreateFromResponse(CFAllocatorRef, CFHTTPMessageRef)`
pub unsafe extern "C" fn CFHTTPAuthenticationCreateFromResponse(
    _allocator: CFTypeRef,
    response: CFTypeRef,
) -> CFTypeRef {
    let challenge = message_of(response).and_then(|m| header(m, "WWW-Authenticate"));
    let (scheme, realm) = match challenge {
        Some(value) => parse_challenge(value),
        None => (String::new(), None),
    };
    make_authentication(Authentication { scheme, realm })
}

/// Split a `WWW-Authenticate: Scheme param=value, …` header into its scheme and
/// its `realm`, if one is present.
fn parse_challenge(value: &str) -> (String, Option<String>) {
    let mut parts = value.trim().splitn(2, char::is_whitespace);
    let scheme = parts.next().unwrap_or("").to_string();
    let mut realm = None;
    if let Some(parameters) = parts.next() {
        for parameter in parameters.split(',') {
            let parameter = parameter.trim();
            if let Some((name, value)) = parameter.split_once('=')
                && name.trim().eq_ignore_ascii_case("realm")
            {
                realm = Some(value.trim().trim_matches('"').to_string());
            }
        }
    }
    (scheme, realm)
}

/// `CFStringRef CFHTTPAuthenticationCopyMethod(CFHTTPAuthenticationRef)`
pub unsafe extern "C" fn CFHTTPAuthenticationCopyMethod(authentication: CFTypeRef) -> CFTypeRef {
    match authentication_of(authentication) {
        Some(authentication) => string(&authentication.scheme),
        None => std::ptr::null(),
    }
}

/// `CFStringRef CFHTTPAuthenticationCopyRealm(CFHTTPAuthenticationRef)`
pub unsafe extern "C" fn CFHTTPAuthenticationCopyRealm(authentication: CFTypeRef) -> CFTypeRef {
    match authentication_of(authentication).and_then(|a| a.realm.as_deref()) {
        Some(realm) => string(realm),
        None => std::ptr::null(),
    }
}

/// `Boolean CFHTTPAuthenticationIsValid(CFHTTPAuthenticationRef, CFStreamError *)`
pub unsafe extern "C" fn CFHTTPAuthenticationIsValid(
    authentication: CFTypeRef,
    _error: CFTypeRef,
) -> Boolean {
    authentication_of(authentication).is_some_and(|a| !a.scheme.is_empty()) as Boolean
}

/// `Boolean CFHTTPAuthenticationRequiresUserNameAndPassword(CFHTTPAuthenticationRef)`
pub unsafe extern "C" fn CFHTTPAuthenticationRequiresUserNameAndPassword(
    authentication: CFTypeRef,
) -> Boolean {
    authentication_of(authentication).is_some_and(|a| !a.scheme.is_empty()) as Boolean
}

/// `Boolean CFHTTPAuthenticationRequiresAccountDomain(CFHTTPAuthenticationRef)`
pub unsafe extern "C" fn CFHTTPAuthenticationRequiresAccountDomain(
    authentication: CFTypeRef,
) -> Boolean {
    authentication_of(authentication).is_some_and(|a| a.scheme.eq_ignore_ascii_case("NTLM"))
        as Boolean
}

/// `CFTypeID CFHTTPAuthenticationGetTypeID(void)`
pub unsafe extern "C" fn CFHTTPAuthenticationGetTypeID() -> CFTypeID {
    corefoundation::base::type_id_of(authentication_class())
}

/// `CFArrayRef CFNetworkCopyProxiesForAutoConfigurationScript(CFStringRef, CFURLRef, CFErrorRef *)`
///
/// No proxy configuration script can be run off Darwin, so this is the same "no
/// proxies" answer a client gets from an unreachable one: an empty array.
pub unsafe extern "C" fn CFNetworkCopyProxiesForAutoConfigurationScript(
    _script: CFTypeRef,
    _target: CFTypeRef,
    _error: CFTypeRef,
) -> CFTypeRef {
    corefoundation::collections::new_array(
        &[],
        corefoundation::callbacks::Policy::from_type_callbacks(),
        true,
    )
}

/// `CFReadStreamRef CFReadStreamCreateForHTTPRequest(CFAllocatorRef, CFHTTPMessageRef)`
///
/// No HTTP read stream transport is backed by a socket here; answers null so
/// callers fall back or handle the refusal cleanly.
pub unsafe extern "C" fn CFReadStreamCreateForHTTPRequest(
    _allocator: CFTypeRef,
    _request: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// `CFReadStreamRef CFReadStreamCreateForStreamedHTTPRequest(CFAllocatorRef, CFHTTPMessageRef, CFReadStreamRef)`
///
/// No HTTP read stream transport is backed by a socket here; answers null so
/// callers fall back or handle the refusal cleanly.
pub unsafe extern "C" fn CFReadStreamCreateForStreamedHTTPRequest(
    _allocator: CFTypeRef,
    _request_headers: CFTypeRef,
    _request_body: CFTypeRef,
) -> CFTypeRef {
    std::ptr::null()
}

/// Base64-encode `input`, as `Authorization: Basic` needs.
fn base64(input: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        out.push(ALPHABET[(first >> 2) as usize] as char);
        out.push(ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        out.push(match chunk.len() > 1 {
            true => ALPHABET[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char,
            false => '=',
        });
        out.push(match chunk.len() > 2 {
            true => ALPHABET[(third & 0x3f) as usize] as char,
            false => '=',
        });
    }
    out
}

/// A `CFStringRef` global: a `CFStringRef` variable holding `text`.
fn cf_string_cell(name: &str, text: &str) -> u64 {
    corefoundation::base::global_cell(name, corefoundation::base::interned_name(text))
}

/// An integer global: an integer variable holding `value`.
fn integer_cell(name: &str, value: u64) -> u64 {
    corefoundation::base::global_cell(name, value)
}

unsafe extern "C" fn message_dealloc(receiver: Id, _sel: Sel) {
    let body = receiver as *mut MessageBody;
    // SAFETY: `-dealloc` of a `MessageBody` whose `message` came from
    // `Box::into_raw`, taken back once.
    let message = unsafe { Box::from_raw((*body).message) };
    if let Some(url) = message.request.as_ref().map(|request| request.url)
        && !url.is_null()
    {
        // SAFETY: the reference `CFHTTPMessageCreateRequest` took.
        unsafe { corefoundation::api::CFRelease(url) };
    }
    objc::arc::finalize(receiver);
}

unsafe extern "C" fn authentication_dealloc(receiver: Id, _sel: Sel) {
    let body = receiver as *mut AuthenticationBody;
    // SAFETY: `-dealloc` of an `AuthenticationBody` whose `authentication` came
    // from `Box::into_raw`, taken back once.
    drop(unsafe { Box::from_raw((*body).authentication) });
    objc::arc::finalize(receiver);
}

exports::exports! {
    functions {
        "CFHTTPMessageCreateRequest" => CFHTTPMessageCreateRequest,
        "CFHTTPMessageCreateEmpty" => CFHTTPMessageCreateEmpty,
        "CFHTTPMessageGetTypeID" => CFHTTPMessageGetTypeID,
        "CFHTTPMessageSetHeaderFieldValue" => CFHTTPMessageSetHeaderFieldValue,
        "CFHTTPMessageCopyHeaderFieldValue" => CFHTTPMessageCopyHeaderFieldValue,
        "CFHTTPMessageCopyAllHeaderFields" => CFHTTPMessageCopyAllHeaderFields,
        "CFHTTPMessageCopyRequestMethod" => CFHTTPMessageCopyRequestMethod,
        "CFHTTPMessageCopyRequestURL" => CFHTTPMessageCopyRequestURL,
        "CFHTTPMessageCopyVersion" => CFHTTPMessageCopyVersion,
        "CFHTTPMessageCopyResponseStatusLine" => CFHTTPMessageCopyResponseStatusLine,
        "CFHTTPMessageGetResponseStatusCode" => CFHTTPMessageGetResponseStatusCode,
        "CFHTTPMessageIsHeaderComplete" => CFHTTPMessageIsHeaderComplete,
        "CFHTTPMessageAppendBytes" => CFHTTPMessageAppendBytes,
        "CFHTTPMessageSetBody" => CFHTTPMessageSetBody,
        "CFHTTPMessageCopyBody" => CFHTTPMessageCopyBody,
        "CFHTTPMessageCopySerializedMessage" => CFHTTPMessageCopySerializedMessage,
        "CFHTTPMessageApplyCredentialDictionary" => CFHTTPMessageApplyCredentialDictionary,
        "CFHTTPAuthenticationCreateFromResponse" => CFHTTPAuthenticationCreateFromResponse,
        "CFHTTPAuthenticationGetTypeID" => CFHTTPAuthenticationGetTypeID,
        "CFHTTPAuthenticationCopyMethod" => CFHTTPAuthenticationCopyMethod,
        "CFHTTPAuthenticationCopyRealm" => CFHTTPAuthenticationCopyRealm,
        "CFHTTPAuthenticationIsValid" => CFHTTPAuthenticationIsValid,
        "CFHTTPAuthenticationRequiresUserNameAndPassword" => CFHTTPAuthenticationRequiresUserNameAndPassword,
        "CFHTTPAuthenticationRequiresAccountDomain" => CFHTTPAuthenticationRequiresAccountDomain,
        "CFNetworkCopyProxiesForAutoConfigurationScript" => CFNetworkCopyProxiesForAutoConfigurationScript,
        "CFReadStreamCreateForHTTPRequest" => CFReadStreamCreateForHTTPRequest,
        "CFReadStreamCreateForStreamedHTTPRequest" => CFReadStreamCreateForStreamedHTTPRequest,
    }
    constants {
        "kCFHTTPVersion1_1" => cf_string_cell("kCFHTTPVersion1_1", "HTTP/1.1"),
        "kCFErrorDomainCFNetwork" => cf_string_cell("kCFErrorDomainCFNetwork", "kCFErrorDomainCFNetwork"),
        "kCFStreamErrorDomainHTTP" => integer_cell("kCFStreamErrorDomainHTTP", 3),
        "kCFGetAddrInfoFailureKey" => cf_string_cell("kCFGetAddrInfoFailureKey", "kCFGetAddrInfoFailureKey"),
        "kCFHTTPAuthenticationSchemeBasic" => cf_string_cell("kCFHTTPAuthenticationSchemeBasic", "Basic"),
        "kCFHTTPAuthenticationSchemeDigest" => cf_string_cell("kCFHTTPAuthenticationSchemeDigest", "Digest"),
        "kCFHTTPAuthenticationSchemeNegotiate" => cf_string_cell("kCFHTTPAuthenticationSchemeNegotiate", "Negotiate"),
        "kCFHTTPAuthenticationSchemeNTLM" => cf_string_cell("kCFHTTPAuthenticationSchemeNTLM", "NTLM"),
        "kCFHTTPAuthenticationUsername" => cf_string_cell("kCFHTTPAuthenticationUsername", "kCFHTTPAuthenticationUsername"),
        "kCFHTTPAuthenticationPassword" => cf_string_cell("kCFHTTPAuthenticationPassword", "kCFHTTPAuthenticationPassword"),
        "kCFHTTPAuthenticationAccountDomain" => cf_string_cell("kCFHTTPAuthenticationAccountDomain", "kCFHTTPAuthenticationAccountDomain"),
        "kCFStreamPropertySSLContext" => cf_string_cell("kCFStreamPropertySSLContext", "kCFStreamPropertySSLContext"),
        "kCFStreamPropertySSLPeerTrust" => cf_string_cell("kCFStreamPropertySSLPeerTrust", "kCFStreamPropertySSLPeerTrust"),
        "kCFStreamPropertySSLSettings" => cf_string_cell("kCFStreamPropertySSLSettings", "kCFStreamPropertySSLSettings"),
        "kCFStreamSSLCertificates" => cf_string_cell("kCFStreamSSLCertificates", "kCFStreamSSLCertificates"),
        "kCFStreamSSLPeerName" => cf_string_cell("kCFStreamSSLPeerName", "kCFStreamSSLPeerName"),
        "kCFStreamSSLValidatesCertificateChain" => cf_string_cell("kCFStreamSSLValidatesCertificateChain", "kCFStreamSSLValidatesCertificateChain"),
        "kCFStreamPropertyHTTPAttemptPersistentConnection" => cf_string_cell("kCFStreamPropertyHTTPAttemptPersistentConnection", "kCFStreamPropertyHTTPAttemptPersistentConnection"),
        "kCFStreamPropertyHTTPProxy" => cf_string_cell("kCFStreamPropertyHTTPProxy", "kCFStreamPropertyHTTPProxy"),
        "kCFStreamPropertyHTTPResponseHeader" => cf_string_cell("kCFStreamPropertyHTTPResponseHeader", "kCFStreamPropertyHTTPResponseHeader"),
        "kCFStreamPropertyHTTPShouldAutoredirect" => cf_string_cell("kCFStreamPropertyHTTPShouldAutoredirect", "kCFStreamPropertyHTTPShouldAutoredirect"),
        "kCFNetworkProxiesHTTPSEnable" => cf_string_cell("kCFNetworkProxiesHTTPSEnable", "HTTPSEnable"),
        "kCFNetworkProxiesHTTPSPort" => cf_string_cell("kCFNetworkProxiesHTTPSPort", "HTTPSPort"),
        "kCFNetworkProxiesHTTPSProxy" => cf_string_cell("kCFNetworkProxiesHTTPSProxy", "HTTPSProxy"),
        "kCFProxyAutoConfigurationJavaScriptKey" => cf_string_cell("kCFProxyAutoConfigurationJavaScriptKey", "kCFProxyAutoConfigurationJavaScriptKey"),
        "kCFProxyAutoConfigurationURLKey" => cf_string_cell("kCFProxyAutoConfigurationURLKey", "kCFProxyAutoConfigurationURLKey"),
        "kCFProxyTypeAutoConfigurationJavaScript" => cf_string_cell("kCFProxyTypeAutoConfigurationJavaScript", "kCFProxyTypeAutoConfigurationJavaScript"),
        "kCFProxyTypeAutoConfigurationURL" => cf_string_cell("kCFProxyTypeAutoConfigurationURL", "kCFProxyTypeAutoConfigurationURL"),
        "kCFProxyTypeHTTP" => cf_string_cell("kCFProxyTypeHTTP", "kCFProxyTypeHTTP"),
        "kCFProxyTypeHTTPS" => cf_string_cell("kCFProxyTypeHTTPS", "kCFProxyTypeHTTPS"),
        "kCFProxyTypeSOCKS" => cf_string_cell("kCFProxyTypeSOCKS", "kCFProxyTypeSOCKS"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn url(text: &str) -> CFTypeRef {
        let s = string(text);
        // SAFETY: a string this runtime made and a null base URL.
        let url = unsafe {
            corefoundation::api::CFURLCreateWithString(std::ptr::null(), s, std::ptr::null())
        };
        release(s);
        url
    }

    fn copy_string(value: CFTypeRef) -> Option<String> {
        let text = text_of(value);
        release(value);
        text
    }

    fn with_request(build: impl FnOnce(CFTypeRef)) {
        objc::bootstrap();
        let method = string("GET");
        let location = url("http://example.com/path?q=1");
        let version = string("HTTP/1.1");
        // SAFETY: the entry point, called as a guest would.
        let message =
            unsafe { CFHTTPMessageCreateRequest(std::ptr::null(), method, location, version) };
        release(method);
        release(location);
        release(version);
        assert!(!message.is_null());
        build(message);
        release(message);
    }

    #[test]
    fn a_request_answers_its_start_line_and_fields() {
        with_request(|message| {
            // SAFETY: a live message.
            unsafe {
                let field = string("Accept");
                let value = string("text/html");
                CFHTTPMessageSetHeaderFieldValue(message, field, value);
                release(field);
                release(value);

                assert_eq!(
                    copy_string(CFHTTPMessageCopyRequestMethod(message)).as_deref(),
                    Some("GET")
                );
                assert_eq!(
                    copy_string(CFHTTPMessageCopyVersion(message)).as_deref(),
                    Some("HTTP/1.1")
                );

                let field = string("Accept");
                assert_eq!(
                    copy_string(CFHTTPMessageCopyHeaderFieldValue(message, field)).as_deref(),
                    Some("text/html")
                );
                release(field);

                assert_eq!(CFHTTPMessageIsHeaderComplete(message), 1);
                assert_eq!(CFHTTPMessageGetResponseStatusCode(message), 0);

                // The URL survives independently of the caller's reference.
                let copied = CFHTTPMessageCopyRequestURL(message);
                assert!(!copied.is_null());
                release(copied);
            }
        });
    }

    #[test]
    fn a_request_serializes_to_the_wire_form() {
        with_request(|message| {
            // SAFETY: a live message.
            unsafe {
                let field = string("Host");
                let value = string("example.com");
                CFHTTPMessageSetHeaderFieldValue(message, field, value);
                release(field);
                release(value);

                let serialized = CFHTTPMessageCopySerializedMessage(message);
                let bytes = data_of(serialized).expect("a data");
                release(serialized);
                assert_eq!(
                    String::from_utf8(bytes).unwrap(),
                    "GET /path?q=1 HTTP/1.1\r\nHost: example.com\r\n\r\n"
                );
            }
        });
    }

    #[test]
    fn a_response_parses_from_appended_bytes() {
        objc::bootstrap();
        // SAFETY: the entry point, called as a guest would.
        unsafe {
            let message = CFHTTPMessageCreateEmpty(std::ptr::null(), 0);
            assert!(!message.is_null());
            assert_eq!(CFHTTPMessageIsHeaderComplete(message), 0);
            let wire = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nhi";
            assert_eq!(
                CFHTTPMessageAppendBytes(message, wire.as_ptr(), wire.len() as CFIndex),
                1
            );
            assert_eq!(CFHTTPMessageIsHeaderComplete(message), 1);
            assert_eq!(CFHTTPMessageGetResponseStatusCode(message), 200);
            assert_eq!(
                copy_string(CFHTTPMessageCopyResponseStatusLine(message)).as_deref(),
                Some("HTTP/1.1 200 OK")
            );
            let field = string("Content-Length");
            assert_eq!(
                copy_string(CFHTTPMessageCopyHeaderFieldValue(message, field)).as_deref(),
                Some("2")
            );
            release(field);
            let body = CFHTTPMessageCopyBody(message);
            assert_eq!(data_of(body).as_deref(), Some(&b"hi"[..]));
            release(body);
            release(message);
        }
    }

    #[test]
    fn a_request_parses_from_appended_bytes() {
        objc::bootstrap();
        // SAFETY: the entry point, called as a guest would.
        unsafe {
            let message = CFHTTPMessageCreateEmpty(std::ptr::null(), 1);
            let wire = b"POST /submit HTTP/1.1\r\nHost: a.example\r\n\r\n";
            assert_eq!(
                CFHTTPMessageAppendBytes(message, wire.as_ptr(), wire.len() as CFIndex),
                1
            );
            assert_eq!(CFHTTPMessageIsHeaderComplete(message), 1);
            assert_eq!(
                copy_string(CFHTTPMessageCopyRequestMethod(message)).as_deref(),
                Some("POST")
            );
            assert_eq!(
                copy_string(CFHTTPMessageCopyVersion(message)).as_deref(),
                Some("HTTP/1.1")
            );
            let field = string("Host");
            assert_eq!(
                copy_string(CFHTTPMessageCopyHeaderFieldValue(message, field)).as_deref(),
                Some("a.example")
            );
            release(field);
            let copied_url = CFHTTPMessageCopyRequestURL(message);
            assert!(!copied_url.is_null());
            let url_text = text_of(corefoundation::api::CFURLGetString(copied_url));
            assert_eq!(url_text.as_deref(), Some("/submit"));
            release(copied_url);
            release(message);
        }
    }

    #[test]
    fn request_round_trip_preserves_query_and_strips_fragment() {
        objc::bootstrap();
        unsafe {
            let message = CFHTTPMessageCreateEmpty(std::ptr::null(), 1);
            let wire = b"GET /a?q=1#frag HTTP/1.1\r\nHost: example.com\r\n\r\n";
            assert_eq!(
                CFHTTPMessageAppendBytes(message, wire.as_ptr(), wire.len() as CFIndex),
                1
            );
            let copied_url = CFHTTPMessageCopyRequestURL(message);
            assert!(!copied_url.is_null());
            assert_eq!(
                text_of(corefoundation::api::CFURLGetString(copied_url)).as_deref(),
                Some("/a?q=1")
            );
            release(copied_url);
            let serialized = CFHTTPMessageCopySerializedMessage(message);
            let bytes = data_of(serialized).expect("a data");
            release(serialized);
            assert_eq!(
                String::from_utf8(bytes).unwrap(),
                "GET /a?q=1 HTTP/1.1\r\nHost: example.com\r\n\r\n"
            );
            release(message);

            let method = string("GET");
            let location = url("https://example.com?q=1#frag");
            let version = string("HTTP/1.1");
            let req = CFHTTPMessageCreateRequest(std::ptr::null(), method, location, version);
            release(method);
            release(location);
            release(version);
            let serialized = CFHTTPMessageCopySerializedMessage(req);
            let bytes = data_of(serialized).expect("a data");
            release(serialized);
            assert_eq!(
                String::from_utf8(bytes).unwrap(),
                "GET /?q=1 HTTP/1.1\r\n\r\n"
            );
            release(req);
        }
    }

    #[test]
    fn a_query_before_any_path_keeps_the_leading_slash() {
        objc::bootstrap();
        // SAFETY: the entry point, called as a guest would; objects released.
        unsafe {
            let method = string("GET");
            // The query value itself contains a slash, which must not be taken
            // for the start of the path.
            let location = url("https://h?q=/x#frag");
            let version = string("HTTP/1.1");
            let req = CFHTTPMessageCreateRequest(std::ptr::null(), method, location, version);
            release(method);
            release(location);
            release(version);
            let serialized = CFHTTPMessageCopySerializedMessage(req);
            let bytes = data_of(serialized).expect("a data");
            release(serialized);
            assert_eq!(
                String::from_utf8(bytes).unwrap(),
                "GET /?q=/x HTTP/1.1\r\n\r\n"
            );
            release(req);
        }
    }

    #[test]
    fn all_header_fields_are_a_dictionary() {
        with_request(|message| {
            // SAFETY: a live message and dictionary.
            unsafe {
                let field = string("X-Test");
                let value = string("one");
                CFHTTPMessageSetHeaderFieldValue(message, field, value);
                release(field);
                release(value);

                let dictionary = CFHTTPMessageCopyAllHeaderFields(message);
                assert!(!dictionary.is_null());
                assert_eq!(corefoundation::api::CFDictionaryGetCount(dictionary), 1);
                let key = string("X-Test");
                let found = corefoundation::api::CFDictionaryGetValue(dictionary, key);
                assert_eq!(text_of(found).as_deref(), Some("one"));
                release(key);
                release(dictionary);
            }
        });
    }

    #[test]
    fn setting_a_null_value_removes_the_field() {
        with_request(|message| {
            // SAFETY: a live message.
            unsafe {
                let field = string("Accept");
                let value = string("text/html");
                CFHTTPMessageSetHeaderFieldValue(message, field, value);
                release(value);
                // Null value removes it.
                CFHTTPMessageSetHeaderFieldValue(message, field, std::ptr::null());
                assert!(CFHTTPMessageCopyHeaderFieldValue(message, field).is_null());
                release(field);
            }
        });
    }

    #[test]
    fn basic_credentials_become_an_authorization_header() {
        objc::bootstrap();
        // SAFETY: the entry points, called as a guest would.
        unsafe {
            let message = CFHTTPMessageCreateEmpty(std::ptr::null(), 0);
            let challenge =
                b"HTTP/1.1 401 Unauthorized\r\nWWW-Authenticate: Basic realm=\"secret\"\r\n\r\n";
            CFHTTPMessageAppendBytes(message, challenge.as_ptr(), challenge.len() as CFIndex);

            let authentication = CFHTTPAuthenticationCreateFromResponse(std::ptr::null(), message);
            assert!(!authentication.is_null());
            assert_eq!(
                CFHTTPAuthenticationIsValid(authentication, std::ptr::null()),
                1
            );
            assert_eq!(
                copy_string(CFHTTPAuthenticationCopyMethod(authentication)).as_deref(),
                Some("Basic")
            );
            assert_eq!(
                CFHTTPAuthenticationRequiresUserNameAndPassword(authentication),
                1
            );
            assert_eq!(CFHTTPAuthenticationRequiresAccountDomain(authentication), 0);

            // A request to apply the credential to.
            let request = CFHTTPMessageCreateRequest(
                std::ptr::null(),
                string("GET"),
                std::ptr::null(),
                string("HTTP/1.1"),
            );
            let credentials = corefoundation::collections::new_dictionary(
                &[
                    (string("kCFHTTPAuthenticationUsername"), string("user")),
                    (string("kCFHTTPAuthenticationPassword"), string("pass")),
                ],
                corefoundation::callbacks::Policy::from_key_callbacks(),
                corefoundation::callbacks::Policy::from_type_callbacks(),
                false,
            );
            assert_eq!(
                CFHTTPMessageApplyCredentialDictionary(
                    request,
                    authentication,
                    credentials,
                    std::ptr::null()
                ),
                1
            );
            let field = string("Authorization");
            assert_eq!(
                copy_string(CFHTTPMessageCopyHeaderFieldValue(request, field)).as_deref(),
                Some("Basic dXNlcjpwYXNz")
            );
            release(field);
            release(credentials);
            release(request);
            release(authentication);
            release(message);
        }
    }

    #[test]
    fn a_proxy_script_answers_no_proxies() {
        // SAFETY: the entry point, called as a guest would.
        unsafe {
            let proxies = CFNetworkCopyProxiesForAutoConfigurationScript(
                std::ptr::null(),
                std::ptr::null(),
                std::ptr::null(),
            );
            assert!(!proxies.is_null());
            assert_eq!(corefoundation::api::CFArrayGetCount(proxies), 0);
            release(proxies);
        }
    }

    #[test]
    fn http_read_streams_return_null() {
        with_request(|message| {
            // SAFETY: the entry points, called as a guest would.
            unsafe {
                assert!(CFReadStreamCreateForHTTPRequest(std::ptr::null(), message).is_null());
                assert!(
                    CFReadStreamCreateForStreamedHTTPRequest(
                        std::ptr::null(),
                        message,
                        std::ptr::null()
                    )
                    .is_null()
                );
            }
        });
    }

    #[test]
    fn ssl_and_proxy_constants_load_then_deref() {
        objc::bootstrap();
        let cases = [
            ("kCFStreamPropertySSLContext", "kCFStreamPropertySSLContext"),
            (
                "kCFStreamPropertySSLPeerTrust",
                "kCFStreamPropertySSLPeerTrust",
            ),
            (
                "kCFStreamPropertySSLSettings",
                "kCFStreamPropertySSLSettings",
            ),
            ("kCFStreamSSLCertificates", "kCFStreamSSLCertificates"),
            ("kCFStreamSSLPeerName", "kCFStreamSSLPeerName"),
            (
                "kCFStreamSSLValidatesCertificateChain",
                "kCFStreamSSLValidatesCertificateChain",
            ),
            (
                "kCFStreamPropertyHTTPAttemptPersistentConnection",
                "kCFStreamPropertyHTTPAttemptPersistentConnection",
            ),
            ("kCFStreamPropertyHTTPProxy", "kCFStreamPropertyHTTPProxy"),
            (
                "kCFStreamPropertyHTTPResponseHeader",
                "kCFStreamPropertyHTTPResponseHeader",
            ),
            (
                "kCFStreamPropertyHTTPShouldAutoredirect",
                "kCFStreamPropertyHTTPShouldAutoredirect",
            ),
            ("kCFNetworkProxiesHTTPSEnable", "HTTPSEnable"),
            ("kCFNetworkProxiesHTTPSPort", "HTTPSPort"),
            ("kCFNetworkProxiesHTTPSProxy", "HTTPSProxy"),
            (
                "kCFProxyAutoConfigurationJavaScriptKey",
                "kCFProxyAutoConfigurationJavaScriptKey",
            ),
            (
                "kCFProxyAutoConfigurationURLKey",
                "kCFProxyAutoConfigurationURLKey",
            ),
            (
                "kCFProxyTypeAutoConfigurationJavaScript",
                "kCFProxyTypeAutoConfigurationJavaScript",
            ),
            (
                "kCFProxyTypeAutoConfigurationURL",
                "kCFProxyTypeAutoConfigurationURL",
            ),
            ("kCFProxyTypeHTTP", "kCFProxyTypeHTTP"),
            ("kCFProxyTypeHTTPS", "kCFProxyTypeHTTPS"),
            ("kCFProxyTypeSOCKS", "kCFProxyTypeSOCKS"),
        ];
        for (sym, expected) in cases {
            let cell = symbol(sym).expect("constant symbol exported");
            assert_ne!(cell, 0, "{sym} cell must be non-null");
            // SAFETY: `cell` points to a leaked `u64` holding an immortal `CFStringRef`.
            let cf_str = unsafe { *(cell as *const CFTypeRef) };
            assert!(!cf_str.is_null(), "{sym} deref must be non-null");
            assert_eq!(text_of(cf_str).as_deref(), Some(expected), "{sym}");
        }
    }
}
