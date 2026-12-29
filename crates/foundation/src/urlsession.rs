use corefoundation::runloop::{self, RunLoop, Source};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use corefoundation::base::CFTypeRef;
use std::io::Read;

use crate::block;
use crate::boxed::{Body, contents_ref, make, register};
use crate::define::{class_methods, methods};

/// How long a request waits when nothing said otherwise. Apple's default.
const DEFAULT_TIMEOUT_SECONDS: f64 = 60.0;

//

/// What a request carries, independent of any object holding it.
#[derive(Clone, Default)]
struct Request {
    url: String,
    method: String,
    /// In the order they were set, because a header may legitimately repeat.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    timeout: f64,
    cache_policy: usize,
    /// `NSURLRequestNetworkServiceType`, only read back: the host decides how
    /// traffic is classified.
    service_type: usize,
}

impl Request {
    fn new(url: String, timeout: f64) -> Request {
        Request {
            url,
            method: "GET".to_string(),
            headers: Vec::new(),
            body: Vec::new(),
            timeout,
            cache_policy: 0,
            service_type: 0,
        }
    }
}

/// What came back.
struct Response {
    url: String,
    status: u16,
    headers: Vec<(String, String)>,
}

//

fn request_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        // The mutable class descends from the immutable one, which is what a
        // guest's `isKindOfClass:` asks about either way.
        let base = register::<Mutex<Request>>(c"NSURLRequest", None);
        let mutable = register::<Mutex<Request>>(c"NSMutableURLRequest", Some(base));
        objc::class::ptr(mutable) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

fn immutable_request_class() -> &'static Class {
    request_class();
    objc::class::lookup(c"NSURLRequest").expect("registered above")
}

/// # Safety
///
/// `receiver` must be nil or held alive until the returned guard drops.
unsafe fn request_of<'a>(receiver: Id) -> Option<MutexGuard<'a, Request>> {
    let request = unsafe { contents_ref::<Mutex<Request>>(receiver, immutable_request_class()) }?;
    Some(request.lock().unwrap_or_else(|e| e.into_inner()))
}

// Do not hold the request lock across transport or delegate calls.
unsafe fn snapshot(receiver: Id) -> Option<Request> {
    Some(unsafe { request_of(receiver) }?.clone())
}

/// `+requestWithURL:`, and the two-and-three-argument forms.
///
/// Always a *mutable* request object, whichever class was asked: a guest that
/// asked `NSURLRequest` for one gets something it may not mutate by the type
/// system's account, and one that asked `NSMutableURLRequest` gets what it
/// needs. The distinction Apple enforces at runtime is not one this runtime has
/// a reason to reproduce, and getting it wrong the other way would refuse a
/// `-setHTTPMethod:` the guest is entitled to send.
unsafe extern "C" fn request_with_url(_class: Id, _sel: Sel, url: Id) -> Id {
    autoreleased_request(url, DEFAULT_TIMEOUT_SECONDS)
}

unsafe extern "C" fn request_with_url_policy_timeout(
    _class: Id,
    _sel: Sel,
    url: Id,
    _policy: usize,
    timeout: f64,
) -> Id {
    // The cache policy is ignored because nothing here caches: every request
    // goes to the network, which is what `NSURLRequestReloadIgnoringCacheData`
    // asks for and what the others get anyway.
    autoreleased_request(url, timeout)
}

fn autoreleased_request(url: Id, timeout: f64) -> Id {
    // SAFETY: an `NSURL`, or nil.
    let Some(text) = (unsafe { crate::url::text_of(url) }) else {
        return std::ptr::null_mut();
    };
    let timeout = match timeout > 0.0 {
        true => timeout,
        false => DEFAULT_TIMEOUT_SECONDS,
    };
    objc::arc::autorelease(make(
        request_class(),
        Mutex::new(Request::new(text, timeout)),
    ))
}

/// `-initWithURL:cachePolicy:timeoutInterval:`, for a request a guest
/// allocated itself; the shorter forms take Apple's defaults.
unsafe extern "C" fn init_with_url_policy_timeout(
    receiver: Id,
    _sel: Sel,
    url: Id,
    policy: usize,
    timeout: f64,
) -> Id {
    // SAFETY: an `NSURL`, or nil, which makes a request with no URL.
    let text = unsafe { crate::url::text_of(url) }.unwrap_or_default();
    let timeout = match timeout > 0.0 {
        true => timeout,
        false => DEFAULT_TIMEOUT_SECONDS,
    };
    let mut request = Request::new(text, timeout);
    request.cache_policy = policy;
    // SAFETY: an instance of a request class, allocated and still empty.
    unsafe { crate::boxed::fill(receiver, Mutex::new(request)) };
    receiver
}

unsafe extern "C" fn init_with_url(receiver: Id, sel: Sel, url: Id) -> Id {
    // SAFETY: the same receiver, with the default policy and timeout.
    unsafe { init_with_url_policy_timeout(receiver, sel, url, 0, DEFAULT_TIMEOUT_SECONDS) }
}

unsafe extern "C" fn init_request(receiver: Id, sel: Sel) -> Id {
    // SAFETY: as above, with no URL.
    unsafe { init_with_url(receiver, sel, std::ptr::null_mut()) }
}

/// A new autoreleased request for `url`, for a framework handing a guest the
/// request something else is making.
pub fn request_for(url: &str) -> Id {
    objc::arc::autorelease(make(
        request_class(),
        Mutex::new(Request::new(url.to_string(), DEFAULT_TIMEOUT_SECONDS)),
    ))
}

/// What a framework that performs a guest's request elsewhere needs of it.
pub struct RequestParts {
    pub url: String,
    pub method: String,
    pub headers: Vec<(String, String)>,
}

/// A request's URL, method and headers.
///
/// # Safety
///
/// `request` must be null or an object this runtime allocated.
pub unsafe fn request_parts(request: Id) -> Option<RequestParts> {
    let request = unsafe { request_of(request) }?;
    Some(RequestParts {
        url: request.url.clone(),
        method: request.method.clone(),
        headers: request.headers.clone(),
    })
}

/// A new autoreleased `NSHTTPURLResponse`, for a framework whose own loader
/// received it.
pub fn http_response(url: &str, status: u16, headers: Vec<(String, String)>) -> Id {
    objc::arc::autorelease(make(
        response_class(),
        Response {
            url: url.to_string(),
            status,
            headers,
        },
    ))
}

unsafe extern "C" fn set_url(receiver: Id, _sel: Sel, url: Id) {
    // SAFETY: an `NSURL`, or nil.
    let Some(text) = (unsafe { crate::url::text_of(url) }) else {
        return;
    };
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) } {
        request.url = text;
    }
}

unsafe extern "C" fn request_url(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a request this module made.
    let Some(request) = (unsafe { request_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a URL this call just made.
    unsafe { corefoundation::api::CFAutorelease(corefoundation::url::new(&request.url)) as Id }
}

unsafe extern "C" fn set_http_method(receiver: Id, _sel: Sel, method: Id) {
    // SAFETY: an `NSString`, or nil.
    let method = unsafe { text(method) };
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) } {
        request.method = method.to_ascii_uppercase();
    }
}

unsafe extern "C" fn http_method(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a request this module made.
    match unsafe { request_of(receiver) } {
        Some(request) => autoreleased_string(&request.method),
        None => std::ptr::null_mut(),
    }
}

/// `-setValue:forHTTPHeaderField:`, which *replaces* every value already set for
/// the field - unlike `-addValue:forHTTPHeaderField:`, which appends.
unsafe extern "C" fn set_value_for_header(receiver: Id, _sel: Sel, value: Id, field: Id) {
    // SAFETY: both are `NSString`s, or nil.
    let (value, field) = unsafe { (text(value), text(field)) };
    // SAFETY: the receiver is a request this module made.
    let Some(mut request) = (unsafe { request_of(receiver) }) else {
        return;
    };
    request
        .headers
        .retain(|(name, _)| !name.eq_ignore_ascii_case(&field));
    if !field.is_empty() {
        request.headers.push((field, value));
    }
}

unsafe extern "C" fn add_value_for_header(receiver: Id, _sel: Sel, value: Id, field: Id) {
    // SAFETY: both are `NSString`s, or nil.
    let (value, field) = unsafe { (text(value), text(field)) };
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) }
        && !field.is_empty()
    {
        request.headers.push((field, value));
    }
}

unsafe extern "C" fn value_for_header(receiver: Id, _sel: Sel, field: Id) -> Id {
    // SAFETY: an `NSString`, or nil.
    let field = unsafe { text(field) };
    // SAFETY: the receiver is a request this module made.
    let Some(request) = (unsafe { request_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    match request
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(&field))
    {
        Some((_, value)) => autoreleased_string(value),
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn request_headers(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a request this module made.
    let Some(request) = (unsafe { request_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    headers_dictionary(&request.headers)
}

unsafe extern "C" fn set_http_body(receiver: Id, _sel: Sel, data: Id) {
    // SAFETY: an `NSData`, or nil.
    let bytes = unsafe { corefoundation::collections::data(data as CFTypeRef) }
        .map(|d| d.clone())
        .unwrap_or_default();
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) } {
        request.body = bytes;
    }
}

unsafe extern "C" fn http_body(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a request this module made.
    let Some(request) = (unsafe { request_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    if request.body.is_empty() {
        return std::ptr::null_mut();
    }
    let data = corefoundation::collections::new_data(request.body.clone());
    // SAFETY: a fresh object.
    unsafe { corefoundation::api::CFAutorelease(data) as Id }
}

unsafe extern "C" fn set_timeout_interval(receiver: Id, _sel: Sel, timeout: f64) {
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) }
        && timeout > 0.0
    {
        request.timeout = timeout;
    }
}

unsafe extern "C" fn set_cache_policy(receiver: Id, _sel: Sel, policy: usize) {
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) } {
        request.cache_policy = policy;
    }
}

unsafe extern "C" fn cache_policy(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: the receiver is a request this module made.
    unsafe { request_of(receiver) }.map_or(0, |request| request.cache_policy)
}

unsafe extern "C" fn set_network_service_type(receiver: Id, _sel: Sel, kind: usize) {
    // SAFETY: the receiver is a request this module made.
    if let Some(mut request) = unsafe { request_of(receiver) } {
        request.service_type = kind;
    }
}

unsafe extern "C" fn network_service_type(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: the receiver is a request this module made.
    unsafe { request_of(receiver) }.map_or(0, |request| request.service_type)
}

unsafe extern "C" fn timeout_interval(receiver: Id, _sel: Sel) -> f64 {
    // SAFETY: the receiver is a request this module made.
    unsafe { request_of(receiver) }.map_or(DEFAULT_TIMEOUT_SECONDS, |r| r.timeout)
}

//

fn response_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let base = register::<Response>(c"NSURLResponse", None);
        let http = corefoundation::base::register(
            c"NSHTTPURLResponse",
            Some(base),
            size_of::<Body<Response>>(),
            false,
        );
        objc::class::ptr(http) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// # Safety
///
/// `receiver` must be null or an object this runtime allocated.
unsafe fn response_of<'a>(receiver: Id) -> Option<&'a Response> {
    let base = objc::class::lookup(c"NSURLResponse").expect("registered by `response_class`");
    unsafe { contents_ref(receiver, base) }
}

unsafe extern "C" fn status_code(receiver: Id, _sel: Sel) -> i64 {
    // SAFETY: the receiver is a response this module made.
    unsafe { response_of(receiver) }.map_or(0, |r| r.status as i64)
}

/// `-allHeaderFields`, keyed by the header name as it arrived.
unsafe extern "C" fn all_header_fields(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a response this module made.
    let Some(response) = (unsafe { response_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    headers_dictionary(&response.headers)
}

fn headers_dictionary(headers: &[(String, String)]) -> Id {
    let pairs: Vec<(CFTypeRef, CFTypeRef)> = headers
        .iter()
        .map(|(name, value)| {
            (
                crate::string::from_str(name) as CFTypeRef,
                crate::string::from_str(value) as CFTypeRef,
            )
        })
        .collect();
    let dictionary = corefoundation::collections::new_dictionary(
        &pairs,
        corefoundation::callbacks::Policy::from_type_callbacks(),
        corefoundation::callbacks::Policy::from_type_callbacks(),
        false,
    );
    // SAFETY: the dictionary retained each; this call owns the ones it made.
    unsafe {
        for (name, value) in pairs {
            corefoundation::api::CFRelease(name);
            corefoundation::api::CFRelease(value);
        }
        corefoundation::api::CFAutorelease(dictionary) as Id
    }
}

unsafe extern "C" fn response_url(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a response this module made.
    let Some(response) = (unsafe { response_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a URL this call just made.
    unsafe { corefoundation::api::CFAutorelease(corefoundation::url::new(&response.url)) as Id }
}

/// The name a download of `url` should be saved under: the
/// `Content-Disposition` header's, the URL's last path component, its host,
/// or `Unknown`, in Apple's documented order.
///
/// FIXME (ACCURACY): Apple also adds the extension the MIME type implies to
/// a name with none; this does not.
fn suggested_filename(headers: &[(String, String)], url: &str) -> String {
    let disposition = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-disposition"))
        .map(|(_, value)| value.as_str());
    let from_header = disposition.and_then(|value| {
        value.split(';').map(str::trim).find_map(|part| {
            let (key, name) = part.split_once('=')?;
            let name = name.trim().trim_matches('"');
            match key.trim().to_ascii_lowercase().as_str() {
                // RFC 5987: `charset'language'percent-encoded`.
                "filename*" => name
                    .splitn(3, '\'')
                    .nth(2)
                    .map(|n| corefoundation::url::percent_decode(n, &[])),
                "filename" => Some(name.to_string()),
                _ => None,
            }
        })
    });
    // The last path component wins over the bare host; neither keeps a
    // directory a header might name.
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let without_query = after_scheme.split(['?', '#']).next().unwrap_or("");
    let (host, path) = without_query.split_once('/').unwrap_or((without_query, ""));
    let last = path.rsplit('/').find(|c| !c.is_empty());
    [
        from_header,
        last.map(|c| corefoundation::url::percent_decode(c, &[])),
        Some(host.to_string()),
    ]
    .into_iter()
    .flatten()
    .map(|name| name.rsplit(['/', '\\']).next().unwrap_or("").to_string())
    .find(|name| !name.is_empty())
    .unwrap_or_else(|| String::from("Unknown"))
}

unsafe extern "C" fn suggested_filename_of(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a response this module made.
    let Some(response) = (unsafe { response_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    autoreleased_string(&suggested_filename(&response.headers, &response.url))
}

unsafe extern "C" fn mime_type(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a response this module made.
    let Some(response) = (unsafe { response_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    let content_type = response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"));
    // The MIME type is the media type alone; the charset and any other
    // parameter belong to `-textEncodingName`, which this does not answer.
    match content_type {
        Some((_, value)) => autoreleased_string(value.split(';').next().unwrap_or("").trim()),
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn text_encoding_name(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a response this module made.
    let Some(response) = (unsafe { response_of(receiver) }) else {
        return std::ptr::null_mut();
    };
    response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-type"))
        .and_then(|(_, value)| {
            value.split(';').skip(1).find_map(|part| {
                let (name, value) = part.trim().split_once('=')?;
                name.trim()
                    .eq_ignore_ascii_case("charset")
                    .then(|| autoreleased_string(value.trim().trim_matches('"')))
            })
        })
        .unwrap_or(std::ptr::null_mut())
}

/// `-expectedContentLength`, or `NSURLResponseUnknownLength` when the response
/// did not say - which is every chunked one.
unsafe extern "C" fn expected_content_length(receiver: Id, _sel: Sel) -> i64 {
    // SAFETY: the receiver is a response this module made.
    let Some(response) = (unsafe { response_of(receiver) }) else {
        return -1;
    };
    response
        .headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.parse::<i64>().ok())
        .unwrap_or(-1)
}

//

/// The one shared session, and the connection pool behind it.
///
/// An `Agent` rather than a call per request, because it is what keeps
/// connections alive between them and holds the cookie jar - which is the
/// behaviour `+sharedSession` is documented to have.
fn agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| build_agent(ureq::config::IpFamily::Any))
}

/// As [`agent`], for a machine where IPv6 does not work: its own pool, holding
/// only IPv4 connections.
fn ipv4_agent() -> &'static ureq::Agent {
    static AGENT: OnceLock<ureq::Agent> = OnceLock::new();
    AGENT.get_or_init(|| build_agent(ureq::config::IpFamily::Ipv4Only))
}

fn build_agent(ip_family: ureq::config::IpFamily) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(concat!("rosemary/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .ip_family(ip_family)
        .build()
        .into()
}

/// Whether a connection over IPv6 has already failed to find a route.
///
/// Kept for the rest of the process, so that later requests go straight to
/// IPv4 instead of paying for the same failed attempt. Not kept for longer,
/// because a machine can gain a route while a program is running.
static IPV6_UNROUTED: AtomicBool = AtomicBool::new(false);

/// Why an attempt failed, as far as the choice of address family cares.
enum Failure {
    /// The network had no route to the address that was tried.
    Unreachable(String),
    /// Anything else.
    Other(String),
}

impl Failure {
    fn of(error: ureq::Error) -> Failure {
        match &error {
            ureq::Error::Io(e)
                if matches!(
                    e.kind(),
                    std::io::ErrorKind::NetworkUnreachable | std::io::ErrorKind::HostUnreachable
                ) =>
            {
                Failure::Unreachable(error.to_string())
            }
            _ => Failure::Other(error.to_string()),
        }
    }

    fn message(self) -> String {
        match self {
            Failure::Unreachable(message) | Failure::Other(message) => message,
        }
    }
}

#[derive(Default)]
struct TransportCancel {
    cancelled: Arc<AtomicBool>,
    active: Mutex<Option<ureq::Agent>>,
}

impl TransportCancel {
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let agent = self.active.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(agent) = agent {
            // Wake blocked reads and writes, including those inside TLS.
            agent.shutdown();
        }
    }

    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }
}

fn check_cancelled(cancelled: Option<&AtomicBool>) -> Result<(), Failure> {
    if cancelled.is_some_and(|flag| flag.load(Ordering::Acquire)) {
        return Err(Failure::Other("cancelled".into()));
    }
    Ok(())
}

fn perform(request: &Request) -> TransportResult {
    perform_request(request, None)
}

fn perform_request(request: &Request, control: Option<&TransportCancel>) -> TransportResult {
    let attempt = |base: &ureq::Agent| {
        let Some(control) = control else {
            return send(request, base, None);
        };
        // Shutdown must not affect another request using the shared pool.
        let private = base.config().new_agent();
        {
            let mut active = control.active.lock().unwrap_or_else(|e| e.into_inner());
            check_cancelled(Some(&control.cancelled))?;
            *active = Some(private.clone());
        }
        let result = send(request, &private, Some(&control.cancelled));
        control
            .active
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        check_cancelled(Some(&control.cancelled))?;
        result
    };
    let preferring_ipv4 = IPV6_UNROUTED.load(Ordering::Relaxed);
    let selected = if preferring_ipv4 {
        ipv4_agent()
    } else {
        agent()
    };
    match attempt(selected) {
        // An unreachable IPv6 address can mask a working IPv4 route.
        Err(Failure::Unreachable(_)) if !preferring_ipv4 => {
            let retried = attempt(ipv4_agent());
            if !matches!(retried, Err(Failure::Unreachable(_)))
                && !control.is_some_and(TransportCancel::is_cancelled)
            {
                IPV6_UNROUTED.store(true, Ordering::Relaxed);
            }
            retried.map_err(Failure::message)
        }
        result => result.map_err(Failure::message),
    }
}

fn send(
    request: &Request,
    agent: &ureq::Agent,
    cancelled: Option<&AtomicBool>,
) -> Result<(Response, Vec<u8>), Failure> {
    let mut builder = ureq::http::Request::builder()
        .method(request.method.as_str())
        .uri(request.url.as_str());
    for (name, value) in &request.headers {
        builder = builder.header(name.as_str(), value.as_str());
    }
    let timeout = std::time::Duration::try_from_secs_f64(request.timeout)
        .map_err(|e| Failure::Other(e.to_string()))?;
    let built = builder
        .body(())
        .map_err(|e| Failure::Other(format!("the request could not be built: {e}")))?;
    let (parts, ()) = built.into_parts();
    // A body is sent for every method that has one; `SendBody::none()` is what
    // makes a GET a GET rather than a POST with nothing in it.
    let body = match request.body.is_empty() {
        true => ureq::SendBody::none(),
        false => ureq::SendBody::from_owned_reader(std::io::Cursor::new(request.body.clone())),
    };
    let outgoing = agent
        .configure_request(ureq::http::Request::from_parts(parts, body))
        .timeout_global(Some(timeout))
        .build();
    check_cancelled(cancelled)?;
    let response = agent.run(outgoing).map_err(Failure::of)?;
    check_cancelled(cancelled)?;

    let status = response.status().as_u16();
    let headers = response
        .headers()
        .iter()
        .map(|(name, value)| {
            (
                name.as_str().to_string(),
                value.to_str().unwrap_or_default().to_string(),
            )
        })
        .collect();
    const READ_CHUNK: usize = 8 * 1024;
    let mut reader = response.into_body().into_reader();
    let mut bytes = Vec::new();
    let mut chunk = [0u8; READ_CHUNK];
    loop {
        check_cancelled(cancelled)?;
        let count = reader
            .read(&mut chunk)
            .map_err(|e| Failure::Other(format!("the response body could not be read: {e}")))?;
        // Shutdown of a close-delimited body can look like EOF.
        check_cancelled(cancelled)?;
        if count == 0 {
            break;
        }
        bytes.extend_from_slice(&chunk[..count]);
    }
    Ok((
        Response {
            url: request.url.clone(),
            status,
            headers,
        },
        bytes,
    ))
}

/// The three objects a completion handler is passed.
fn objects(result: Result<(Response, Vec<u8>), String>) -> (Id, Id, Id) {
    match result {
        Ok((response, bytes)) => {
            let data = corefoundation::collections::new_data(bytes);
            // SAFETY: two fresh objects, handed on autoreleased as Apple's are.
            let data = unsafe { corefoundation::api::CFAutorelease(data) as Id };
            let response = objc::arc::autorelease(make(response_class(), response));
            (data, response, std::ptr::null_mut())
        }
        Err(message) => (
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            crate::error::make(
                crate::error::NSURL_ERROR_DOMAIN,
                crate::error::NSURL_ERROR_UNKNOWN,
                &message,
            ),
        ),
    }
}

/// Call a `void (^)(NSData *, NSURLResponse *, NSError *)` block.
///
/// # Safety
///
/// `block` must be null or a block literal, whose `invoke` has that prototype.
unsafe fn call_completion(block: Id, data: Id, response: Id, error: Id) {
    if block.is_null() {
        return;
    }
    // SAFETY: a block literal, whose `invoke` is the
    // third word. Under the emulated backend the pointer found there is already
    // a thunk, because the method's `@?` encoding had `rosemary::shims::block`
    // rewrite it on the way in.
    unsafe {
        let invoke = *((block as *const u8).add(block::INVOKE_OFFSET) as *const usize);
        if invoke == 0 {
            return;
        }
        let f: unsafe extern "C" fn(Id, Id, Id, Id) = std::mem::transmute(invoke);
        darwin::call_as_darwin!(f(block, data, response, error));
    }
}

//

fn in_pool(work: impl FnOnce()) {
    darwin::call_as_darwin!({
        let pool = objc::arc::pool_push();
        work();
        objc::arc::pool_pop(pool);
    });
}

// A cancelled operation drops its closure without invoking it.
struct OwnedObject(usize);

impl OwnedObject {
    fn retain(object: Id) -> Self {
        Self(darwin::call_as_darwin!(objc::arc::retain(object)) as usize)
    }

    fn id(&self) -> Id {
        self.0 as Id
    }
}

impl Drop for OwnedObject {
    fn drop(&mut self) {
        if self.0 != 0 {
            in_pool(|| objc::arc::release(self.id()));
        }
    }
}

struct OwnedBlock(usize);

impl OwnedBlock {
    fn id(&self) -> Id {
        self.0 as Id
    }
}

impl Drop for OwnedBlock {
    fn drop(&mut self) {
        if self.0 != 0 {
            in_pool(|| objc::block::release(self.id()));
        }
    }
}

type TransportResult = Result<(Response, Vec<u8>), String>;

fn spawn_transport(
    name: &str,
    perform: impl FnOnce() -> TransportResult + Send + 'static,
    finish: impl FnOnce(TransportResult) + Send + 'static,
) {
    // Keep the completion available if the OS rejects the thread.
    let finish = Arc::new(Mutex::new(Some(finish)));
    let worker = Arc::clone(&finish);
    let spawned = std::thread::Builder::new()
        .name(name.into())
        .spawn(move || {
            let _darwin = darwin::tls::DarwinThread::enter();
            let finish = worker.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(finish) = finish {
                let result = perform();
                in_pool(|| finish(result));
            }
        });
    if let Err(error) = spawned {
        let finish = finish.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(finish) = finish {
            in_pool(|| finish(Err(error.to_string())));
        }
    }
}

/// A data task: the request it will make, and the handler it will call.
struct Task {
    request: Request,
    /// A heap copy, because `-resume` may be sent long after the block's own
    /// scope ended. Released once the handler has run.
    completion: usize,
    delegate: usize,
    session: usize,
    download: bool,
    description: Mutex<usize>,
    response: std::sync::atomic::AtomicUsize,
    /// Whether `-resume` has already been sent, so a second one does nothing -
    /// which is what Apple's does for a task that is no longer suspended.
    started: AtomicBool,
    canceled: AtomicBool,
}

impl Drop for Task {
    fn drop(&mut self) {
        drop(OwnedObject(
            *self
                .description
                .get_mut()
                .unwrap_or_else(|e| e.into_inner()),
        ));
        drop(OwnedObject(self.response.load(Ordering::Relaxed)));
        if !*self.started.get_mut() {
            drop(OwnedBlock(self.completion));
            drop(OwnedObject(self.delegate));
            drop(OwnedObject(self.session));
        }
    }
}

fn task_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let base = corefoundation::base::abstract_class(c"NSURLSessionTask", None);
        let task = register::<Task>(c"NSURLSessionDataTask", Some(base));
        objc::class::ptr(task) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

fn download_task_class() -> &'static Class {
    corefoundation::base::register(
        c"NSURLSessionDownloadTask",
        Some(task_class()),
        size_of::<Body<Task>>(),
        false,
    )
}

/// `-resume`: run the request on a thread of its own and call the handler there.
///
/// A thread rather than the caller's, because that is what a caller of an
/// asynchronous API is entitled to.
unsafe extern "C" fn resume(receiver: Id, _sel: Sel) {
    // SAFETY: the receiver is a task this module made.
    let Some(task) = (unsafe { contents_ref::<Task>(receiver, task_class()) }) else {
        return;
    };
    if task.canceled.load(Ordering::Acquire) || task.started.swap(true, Ordering::AcqRel) {
        return;
    }
    let request = task.request.clone();
    let completion_owner = OwnedBlock(task.completion);
    let delegate_owner = OwnedObject(task.delegate);
    let session_owner = OwnedObject(task.session);
    let download = task.download;
    let task_owner = OwnedObject::retain(receiver);
    spawn_transport(
        "NSURLSessionTask",
        move || perform(&request),
        move |result| {
            let task_id = task_owner.id() as usize;
            let completion = completion_owner.id() as usize;
            let delegate = delegate_owner.id() as usize;
            let session = session_owner.id() as usize;
            if download {
                let result = result.and_then(|(response, bytes)| {
                    // SAFETY: the task is retained for the duration of this worker.
                    if let Some(task) = unsafe { contents_ref::<Task>(task_id as Id, task_class()) }
                    {
                        let object = make(response_class(), response);
                        task.response
                            .store(object as usize, std::sync::atomic::Ordering::Release);
                    }
                    static NEXT: std::sync::atomic::AtomicU64 =
                        std::sync::atomic::AtomicU64::new(0);
                    let path = format!(
                        "/tmp/rosemary-download-{}-{}",
                        std::process::id(),
                        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
                    );
                    let host = prefix::ns::host_path(&path);
                    std::fs::write(host, bytes).map_err(|e| e.to_string())?;
                    Ok(path)
                });
                if completion != 0 {
                    // The handler form: no delegate callbacks. Apple removes the
                    // file once the handler returns, so the handler must move it.
                    let response = unsafe { contents_ref::<Task>(task_id as Id, task_class()) }
                        .map_or(0, |t| t.response.load(std::sync::atomic::Ordering::Acquire));
                    let (url, error) = match &result {
                        Ok(path) => (
                            objc::arc::autorelease(
                                corefoundation::url::new_file_url(path, false) as Id
                            ),
                            std::ptr::null_mut(),
                        ),
                        Err(message) => (
                            std::ptr::null_mut(),
                            crate::error::make(
                                crate::error::NSURL_ERROR_DOMAIN,
                                crate::error::NSURL_ERROR_UNKNOWN,
                                message,
                            ),
                        ),
                    };
                    // SAFETY: the block was retained when the task was made, and
                    // takes (NSURL *, NSURLResponse *, NSError *) like the data one.
                    unsafe { call_completion(completion as Id, url, response as Id, error) };
                    if let Ok(path) = &result {
                        let _ = std::fs::remove_file(prefix::ns::host_path(path));
                    }
                } else {
                    let error = match result {
                        Ok(path) => {
                            let url = corefoundation::url::new_file_url(&path, false) as Id;
                            // SAFETY: the delegate implements this optional method, and
                            // the task retains it until the callback returns.
                            unsafe {
                                let f: unsafe extern "C" fn(Id, Sel, Id, Id, Id) =
                                    std::mem::transmute(objc::msg::entry());
                                f(
                                    delegate as Id,
                                    objc::sel::get(
                                        "URLSession:downloadTask:didFinishDownloadingToURL:",
                                    ),
                                    session as Id,
                                    task_id as Id,
                                    url,
                                );
                                corefoundation::api::CFRelease(url as CFTypeRef);
                            }
                            std::ptr::null_mut()
                        }
                        Err(message) => crate::error::make(
                            crate::error::NSURL_ERROR_DOMAIN,
                            crate::error::NSURL_ERROR_UNKNOWN,
                            &message,
                        ),
                    };
                    // SAFETY: the delegate and session are retained by this task.
                    unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id, Id, Id) =
                            std::mem::transmute(objc::msg::entry());
                        f(
                            delegate as Id,
                            objc::sel::get("URLSession:task:didCompleteWithError:"),
                            session as Id,
                            task_id as Id,
                            error,
                        );
                    }
                }
            } else if completion == 0 && delegate != 0 {
                deliver(delegate as Id, session as Id, task_id as Id, result);
            } else {
                let (data, response, error) = objects(result);
                // SAFETY: the block was retained when the task was made.
                unsafe { call_completion(completion as Id, data, response, error) };
            }
        },
    );
}

/// `NSURLSessionResponseDisposition`.
const RESPONSE_CANCEL: isize = 0;
const RESPONSE_ALLOW: isize = 1;

/// `NSURLErrorCancelled`.
const NSURL_ERROR_CANCELLED: i64 = -999;

fn responds(object: Id, sel: &str) -> bool {
    // SAFETY: a live object or nil.
    !object.is_null()
        && unsafe { objc::object::class_of(object) }
            .is_some_and(|c| c.method(objc::sel::get(sel)).is_some())
}

/// A data task's delegate is told of the response, then of the data, then
/// that the task completed.
///
/// FIXME (ACCURACY): the body is read whole before the delegate hears of the
/// response, and arrives in one `-URLSession:dataTask:didReceiveData:`.
fn deliver(delegate: Id, session: Id, task: Id, result: Result<(Response, Vec<u8>), String>) {
    let error = match result {
        Err(message) => crate::error::make(
            crate::error::NSURL_ERROR_DOMAIN,
            crate::error::NSURL_ERROR_UNKNOWN,
            &message,
        ),
        Ok((response, bytes)) => {
            let response = make(response_class(), response);
            // SAFETY: the task is retained for the duration of this worker.
            if let Some(state) = unsafe { contents_ref::<Task>(task, task_class()) } {
                let old = state
                    .response
                    .swap(response as usize, std::sync::atomic::Ordering::AcqRel);
                objc::arc::release(old as Id);
            }
            match disposition(delegate, session, task, response) {
                RESPONSE_ALLOW => {
                    if !bytes.is_empty()
                        && responds(delegate, "URLSession:dataTask:didReceiveData:")
                    {
                        let data = corefoundation::collections::new_data(bytes);
                        // SAFETY: `void (id, SEL, NSURLSession *, NSURLSessionDataTask *, NSData *)`.
                        unsafe {
                            let f: unsafe extern "C" fn(Id, Sel, Id, Id, Id) =
                                std::mem::transmute(objc::msg::entry());
                            f(
                                delegate,
                                objc::sel::get("URLSession:dataTask:didReceiveData:"),
                                session,
                                task,
                                data as Id,
                            );
                            corefoundation::api::CFRelease(data);
                        }
                    }
                    std::ptr::null_mut()
                }
                RESPONSE_CANCEL => crate::error::make(
                    crate::error::NSURL_ERROR_DOMAIN,
                    NSURL_ERROR_CANCELLED,
                    "cancelled",
                ),
                other => objc::fail!(
                    "NSURLSession: the delegate turned a data task into disposition {other}, which is not implemented"
                ),
            }
        }
    };
    if responds(delegate, "URLSession:task:didCompleteWithError:") {
        // SAFETY: `void (id, SEL, NSURLSession *, NSURLSessionTask *, NSError *)`.
        unsafe {
            let f: unsafe extern "C" fn(Id, Sel, Id, Id, Id) =
                std::mem::transmute(objc::msg::entry());
            f(
                delegate,
                objc::sel::get("URLSession:task:didCompleteWithError:"),
                session,
                task,
                error,
            );
        }
    }
}

// NSURLSessionConfiguration.

/// Apple's defaults: a minute's wait for a request, a week for a resource.
const DEFAULT_RESOURCE_TIMEOUT_SECONDS: f64 = 7.0 * 24.0 * 60.0 * 60.0;

struct Configuration {
    /// Retained dictionary, or zero.
    additional_headers: usize,
    request_timeout: f64,
    resource_timeout: f64,
    /// Retained `NSHTTPCookieStorage`, or zero.
    cookie_storage: usize,
    should_set_cookies: bool,
    cache_policy: usize,
}

impl Configuration {
    fn new() -> Configuration {
        Configuration {
            additional_headers: 0,
            request_timeout: DEFAULT_TIMEOUT_SECONDS,
            resource_timeout: DEFAULT_RESOURCE_TIMEOUT_SECONDS,
            cookie_storage: 0,
            should_set_cookies: true,
            cache_policy: 0,
        }
    }
}

impl Clone for Configuration {
    fn clone(&self) -> Configuration {
        Configuration {
            additional_headers: objc::arc::retain(self.additional_headers as Id) as usize,
            cookie_storage: objc::arc::retain(self.cookie_storage as Id) as usize,
            ..*self
        }
    }
}

impl Drop for Configuration {
    fn drop(&mut self) {
        objc::arc::release(self.additional_headers as Id);
        objc::arc::release(self.cookie_storage as Id);
    }
}

fn configuration_class() -> &'static Class {
    register::<Mutex<Configuration>>(c"NSURLSessionConfiguration", None)
}

fn configuration_of<'a>(receiver: Id) -> Option<MutexGuard<'a, Configuration>> {
    // SAFETY: a live object held by the caller throughout the access.
    let configuration =
        unsafe { contents_ref::<Mutex<Configuration>>(receiver, configuration_class()) }?;
    Some(configuration.lock().unwrap_or_else(|e| e.into_inner()))
}

/// The configuration a session made without one has.
fn default_configuration() -> Id {
    objc::arc::autorelease(make(
        configuration_class(),
        Mutex::new(Configuration::new()),
    ))
}

/// `+defaultSessionConfiguration`, and `+ephemeralSessionConfiguration`.
///
/// FIXME (ACCURACY): nothing is cached or kept on disk here, so the two
/// differ in nothing this runtime does.
unsafe extern "C" fn new_configuration(_class: Id, _sel: Sel) -> Id {
    default_configuration()
}

unsafe extern "C" fn configuration_copy(
    receiver: Id,
    _sel: Sel,
    _zone: *mut std::ffi::c_void,
) -> Id {
    match configuration_of(receiver) {
        Some(configuration) => make(configuration_class(), Mutex::new(configuration.clone())),
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn additional_headers(receiver: Id, _sel: Sel) -> Id {
    let held = configuration_of(receiver).map_or(std::ptr::null_mut(), |c| {
        objc::arc::retain(c.additional_headers as Id)
    });
    objc::arc::autorelease(held)
}

unsafe extern "C" fn set_additional_headers(receiver: Id, _sel: Sel, headers: Id) {
    let mut copy = if headers.is_null() {
        0
    } else {
        send_copy(headers) as usize
    };
    if let Some(mut state) = configuration_of(receiver) {
        std::mem::swap(&mut state.additional_headers, &mut copy);
    }
    drop(OwnedObject(copy));
}

unsafe extern "C" fn request_timeout(receiver: Id, _sel: Sel) -> f64 {
    configuration_of(receiver).map_or(DEFAULT_TIMEOUT_SECONDS, |c| c.request_timeout)
}

unsafe extern "C" fn set_request_timeout(receiver: Id, _sel: Sel, seconds: f64) {
    if let Some(mut configuration) = configuration_of(receiver) {
        configuration.request_timeout = seconds;
    }
}

unsafe extern "C" fn resource_timeout(receiver: Id, _sel: Sel) -> f64 {
    configuration_of(receiver).map_or(DEFAULT_RESOURCE_TIMEOUT_SECONDS, |c| c.resource_timeout)
}

unsafe extern "C" fn set_resource_timeout(receiver: Id, _sel: Sel, seconds: f64) {
    if let Some(mut configuration) = configuration_of(receiver) {
        configuration.resource_timeout = seconds;
    }
}

unsafe extern "C" fn cookie_storage(receiver: Id, _sel: Sel) -> Id {
    let held = configuration_of(receiver).map_or(std::ptr::null_mut(), |c| {
        objc::arc::retain(c.cookie_storage as Id)
    });
    objc::arc::autorelease(held)
}

/// FIXME (ACCURACY): kept only: no cookie is sent from or saved to it.
unsafe extern "C" fn set_cookie_storage(receiver: Id, _sel: Sel, storage: Id) {
    let mut kept = objc::arc::retain(storage) as usize;
    if let Some(mut state) = configuration_of(receiver) {
        std::mem::swap(&mut state.cookie_storage, &mut kept);
    }
    drop(OwnedObject(kept));
}

unsafe extern "C" fn should_set_cookies(receiver: Id, _sel: Sel) -> u8 {
    configuration_of(receiver).is_none_or(|c| c.should_set_cookies) as u8
}

unsafe extern "C" fn set_should_set_cookies(receiver: Id, _sel: Sel, flag: u8) {
    if let Some(mut configuration) = configuration_of(receiver) {
        configuration.should_set_cookies = flag != 0;
    }
}

unsafe extern "C" fn configuration_cache_policy(receiver: Id, _sel: Sel) -> usize {
    configuration_of(receiver).map_or(0, |c| c.cache_policy)
}

/// FIXME (ACCURACY): kept only; nothing here caches.
unsafe extern "C" fn set_configuration_cache_policy(receiver: Id, _sel: Sel, policy: usize) {
    if let Some(mut configuration) = configuration_of(receiver) {
        configuration.cache_policy = policy;
    }
}

fn install_configuration() {
    let class = configuration_class();
    class_methods!(class, {
        "defaultSessionConfiguration" => new_configuration, c"@16@0:8";
        "ephemeralSessionConfiguration" => new_configuration, c"@16@0:8";
    });
    methods!(class, {
        "copyWithZone:" => configuration_copy, c"@24@0:8^v16";
        "HTTPAdditionalHeaders" => additional_headers, c"@16@0:8";
        "setHTTPAdditionalHeaders:" => set_additional_headers, c"v24@0:8@16";
        "timeoutIntervalForRequest" => request_timeout, c"d16@0:8";
        "setTimeoutIntervalForRequest:" => set_request_timeout, c"v24@0:8d16";
        "timeoutIntervalForResource" => resource_timeout, c"d16@0:8";
        "setTimeoutIntervalForResource:" => set_resource_timeout, c"v24@0:8d16";
        "HTTPCookieStorage" => cookie_storage, c"@16@0:8";
        "setHTTPCookieStorage:" => set_cookie_storage, c"v24@0:8@16";
        "HTTPShouldSetCookies" => should_set_cookies, c"c16@0:8";
        "setHTTPShouldSetCookies:" => set_should_set_cookies, c"v20@0:8c16";
        "requestCachePolicy" => configuration_cache_policy, c"Q16@0:8";
        "setRequestCachePolicy:" => set_configuration_cache_policy, c"v24@0:8Q16";
    });
}

/// The block `-URLSession:dataTask:didReceiveResponse:completionHandler:`
/// is handed, laid out as a block literal with the answer it waits for
/// after it.
///
/// Global, so copying and releasing it are nothing; it lives until the task
/// completes, which is as long as a delegate may hold on to it. Its `invoke`
/// is native code, which a native guest calls directly.
#[repr(C)]
struct DispositionBlock {
    isa: *const std::ffi::c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const DispositionBlock, isize),
    descriptor: &'static BlockDescriptor,
    answer: (std::sync::Mutex<Option<isize>>, std::sync::Condvar),
}

#[repr(C)]
struct BlockDescriptor {
    reserved: u64,
    size: u64,
    signature: *const std::ffi::c_char,
}

// SAFETY: immutable, and its one pointer is to a static string.
unsafe impl Sync for BlockDescriptor {}

/// `BLOCK_IS_GLOBAL | BLOCK_HAS_SIGNATURE`.
const GLOBAL_WITH_SIGNATURE: i32 = (1 << 28) | (1 << 30);

static DISPOSITION_DESCRIPTOR: BlockDescriptor = BlockDescriptor {
    reserved: 0,
    size: size_of::<DispositionBlock>() as u64,
    // `void (^)(NSURLSessionResponseDisposition)`.
    signature: c"v16@?0q8".as_ptr(),
};

unsafe extern "C" fn answer_disposition(block: *const DispositionBlock, disposition: isize) {
    // SAFETY: the block `disposition` made, alive until the task completes.
    let (answer, ready) = unsafe { &(*block).answer };
    *answer.lock().unwrap_or_else(|e| e.into_inner()) = Some(disposition);
    ready.notify_all();
}

/// What the delegate wants done with `response`: allowed, if it does not say.
/// The task waits for the answer, which a delegate may give later.
fn disposition(delegate: Id, session: Id, task: Id, response: Id) -> isize {
    const SELECTOR: &str = "URLSession:dataTask:didReceiveResponse:completionHandler:";
    if !responds(delegate, SELECTOR) {
        return RESPONSE_ALLOW;
    }
    let isa = objc::class::lookup(c"__NSGlobalBlock__")
        .map(|class| objc::class::ptr(class) as *const std::ffi::c_void)
        .expect("registered by objc::block");
    let block = Box::new(DispositionBlock {
        isa,
        flags: GLOBAL_WITH_SIGNATURE,
        reserved: 0,
        invoke: answer_disposition,
        descriptor: &DISPOSITION_DESCRIPTOR,
        answer: Default::default(),
    });
    // SAFETY: `void (id, SEL, NSURLSession *, NSURLSessionDataTask *,
    // NSURLResponse *, void (^)(NSURLSessionResponseDisposition))`.
    unsafe {
        let f: unsafe extern "C" fn(Id, Sel, Id, Id, Id, Id) =
            std::mem::transmute(objc::msg::entry());
        f(
            delegate,
            objc::sel::get(SELECTOR),
            session,
            task,
            response,
            &*block as *const DispositionBlock as Id,
        );
    }
    let (answer, ready) = &block.answer;
    let mut answer = answer.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        if let Some(disposition) = *answer {
            return disposition;
        }
        answer = ready.wait(answer).unwrap_or_else(|e| e.into_inner());
    }
}

/// `-cancel`, which cannot stop a request already in flight.
///
/// The task is marked canceled so a later `-resume` does nothing, and a request
/// already running is left to finish - its handler still runs, which is what a
/// caller waiting on one needs. Apple's calls the handler with
/// `NSURLErrorCancelled` instead; matching that would need the transport to be
/// interruptible, and claiming it without being able to is worse than saying so
/// here.
unsafe extern "C" fn cancel(receiver: Id, _sel: Sel) {
    // SAFETY: the receiver is a task this module made.
    if let Some(task) = unsafe { contents_ref::<Task>(receiver, task_class()) } {
        task.canceled.store(true, Ordering::Release);
    }
}

unsafe extern "C" fn set_task_description(receiver: Id, _sel: Sel, description: Id) {
    // SAFETY: the receiver is a task this module made.
    let Some(task) = (unsafe { contents_ref::<Task>(receiver, task_class()) }) else {
        return;
    };
    let held = objc::arc::retain(description) as usize;
    let old = std::mem::replace(
        &mut *task.description.lock().unwrap_or_else(|e| e.into_inner()),
        held,
    );
    drop(OwnedObject(old));
}

unsafe extern "C" fn task_description(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a task this module made.
    unsafe { contents_ref::<Task>(receiver, task_class()) }.map_or(std::ptr::null_mut(), |task| {
        let held =
            objc::arc::retain(*task.description.lock().unwrap_or_else(|e| e.into_inner()) as Id);
        objc::arc::autorelease(held)
    })
}

unsafe extern "C" fn task_current_request(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a task this module made.
    let Some(task) = (unsafe { contents_ref::<Task>(receiver, task_class()) }) else {
        return std::ptr::null_mut();
    };
    objc::arc::autorelease(make(
        immutable_request_class(),
        Mutex::new(task.request.clone()),
    ))
}

unsafe extern "C" fn task_response(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: the receiver is a task this module made.
    unsafe { contents_ref::<Task>(receiver, task_class()) }.map_or(std::ptr::null_mut(), |task| {
        task.response.load(std::sync::atomic::Ordering::Acquire) as Id
    })
}

//

fn session_class() -> &'static Class {
    register::<Session>(c"NSURLSession", None)
}

struct Session {
    delegate: usize,
    /// A retained copy of the configuration the session was made with, or
    /// zero for the shared session's defaults.
    configuration: usize,
}

impl Drop for Session {
    fn drop(&mut self) {
        objc::arc::release(self.configuration as Id);
        objc::arc::release(self.delegate as Id);
    }
}

/// `+sharedSession`, and `+sessionWithConfiguration:` - which is the same
/// session, because there is one connection pool and no configuration this
/// runtime reads.
unsafe extern "C" fn shared_session(_class: Id, _sel: Sel) -> Id {
    static SESSION: OnceLock<usize> = OnceLock::new();
    *SESSION.get_or_init(|| {
        let session = make(
            session_class(),
            Session {
                delegate: 0,
                configuration: 0,
            },
        );
        // Retained forever: a singleton a guest can release is one it can make
        // dangle by releasing what it never owned.
        objc::arc::make_immortal(session);
        session as usize
    }) as Id
}

unsafe extern "C" fn session_with_configuration(_class: Id, _sel: Sel, configuration: Id) -> Id {
    new_session(configuration, std::ptr::null_mut())
}

/// FIXME (ACCURACY): the delegate is called on the task's own thread rather
/// than on the delegate queue.
unsafe extern "C" fn session_with_configuration_delegate_queue(
    _class: Id,
    _sel: Sel,
    configuration: Id,
    delegate: Id,
    _queue: Id,
) -> Id {
    new_session(configuration, delegate)
}

fn new_session(configuration: Id, delegate: Id) -> Id {
    // The session keeps a copy: changing the configuration later changes
    // nothing about a session made from it.
    let configuration = match configuration.is_null() {
        true => 0,
        false => send_copy(configuration) as usize,
    };
    objc::arc::autorelease(make(
        session_class(),
        Session {
            delegate: objc::arc::retain(delegate) as usize,
            configuration,
        },
    ))
}

fn send_copy(object: Id) -> Id {
    // SAFETY: `id (id, SEL)`.
    unsafe { darwin::call_as_darwin!(objc::msg_send!(object, objc::sel::get("copy"); Id)) }
}

unsafe extern "C" fn session_configuration(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a session this module made.
    let Some(session) = (unsafe { contents_ref::<Session>(receiver, session_class()) }) else {
        return std::ptr::null_mut();
    };
    let configuration = match session.configuration {
        0 => default_configuration(),
        kept => kept as Id,
    };
    objc::arc::autorelease(send_copy(configuration))
}

unsafe extern "C" fn session_delegate(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a session this module made.
    unsafe { contents_ref::<Session>(receiver, session_class()) }
        .map_or(std::ptr::null_mut(), |s| s.delegate as Id)
}

/// `request` as the session sends it: the configuration's additional headers
/// where the request has none of that name, and its resource timeout.
fn prepared(session: Id, mut request: Request) -> Request {
    // SAFETY: a session this module made, or nil.
    let Some(session) = (unsafe { contents_ref::<Session>(session, session_class()) }) else {
        return request;
    };
    // SAFETY: a configuration this module made, or zero.
    let Some(configuration) = configuration_of(session.configuration as Id).map(|c| c.clone())
    else {
        return request;
    };
    for (name, value) in header_pairs(configuration.additional_headers as Id) {
        if !request
            .headers
            .iter()
            .any(|(have, _)| have.eq_ignore_ascii_case(&name))
        {
            request.headers.push((name, value));
        }
    }
    // FIXME (ACCURACY): both timeouts bound the whole transfer here; Apple's
    // request timeout is the longest wait for more data.
    request.timeout = request.timeout.min(configuration.resource_timeout);
    request
}

/// A dictionary's entries as text, each value by its description.
fn header_pairs(dictionary: Id) -> Vec<(String, String)> {
    if dictionary.is_null() {
        return Vec::new();
    }
    // SAFETY: `id (id, SEL)` and `id (id, SEL, id)`, a dictionary's.
    unsafe {
        let get: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
        let lookup: unsafe extern "C" fn(Id, Sel, Id) -> Id =
            std::mem::transmute(objc::msg::entry());
        let keys = get(dictionary, objc::sel::get("allKeys"));
        crate::elements_of(keys)
            .unwrap_or_default()
            .into_iter()
            .map(|key| {
                let value = lookup(dictionary, objc::sel::get("objectForKey:"), key as Id);
                let value = get(value, objc::sel::get("description"));
                (text(key as Id), text(value))
            })
            .collect()
    }
}

unsafe extern "C" fn invalidate_session(_receiver: Id, _sel: Sel) {}

unsafe extern "C" fn data_task_with_request(
    receiver: Id,
    _sel: Sel,
    request: Id,
    completion: Id,
) -> Id {
    // SAFETY: a request this module made, or nil.
    let Some(request) = (unsafe { snapshot(request) }) else {
        return std::ptr::null_mut();
    };
    data_task(receiver, request, completion)
}

unsafe extern "C" fn data_task_with_request_alone(receiver: Id, sel: Sel, request: Id) -> Id {
    // SAFETY: the same arguments, with no handler.
    unsafe { data_task_with_request(receiver, sel, request, std::ptr::null_mut()) }
}

unsafe extern "C" fn data_task_with_url(receiver: Id, _sel: Sel, url: Id, completion: Id) -> Id {
    // SAFETY: an `NSURL`, or nil.
    let Some(text) = (unsafe { crate::url::text_of(url) }) else {
        return std::ptr::null_mut();
    };
    data_task(
        receiver,
        Request::new(text, DEFAULT_TIMEOUT_SECONDS),
        completion,
    )
}

unsafe extern "C" fn data_task_with_url_alone(receiver: Id, sel: Sel, url: Id) -> Id {
    // SAFETY: the same arguments, with no handler.
    unsafe { data_task_with_url(receiver, sel, url, std::ptr::null_mut()) }
}

fn data_task(session: Id, request: Request, completion: Id) -> Id {
    // SAFETY: a session this module made, or nil.
    let delegate =
        unsafe { contents_ref::<Session>(session, session_class()) }.map_or(0, |s| s.delegate);
    let task = Task {
        request: prepared(session, request),
        // Copied here and released once the handler has run, because the block
        // a guest passes inline is stack-allocated and its scope ends the moment
        // this method returns.
        completion: objc::block::copy(completion) as usize,
        delegate: objc::arc::retain(delegate as Id) as usize,
        session: objc::arc::retain(session) as usize,
        download: false,
        description: Mutex::new(0),
        response: std::sync::atomic::AtomicUsize::new(0),
        started: AtomicBool::new(false),
        canceled: AtomicBool::new(false),
    };
    objc::arc::autorelease(make(task_class(), task))
}

unsafe extern "C" fn download_task_with_request(receiver: Id, _sel: Sel, request: Id) -> Id {
    download_task(receiver, request, std::ptr::null_mut())
}

unsafe extern "C" fn download_task_with_request_handler(
    receiver: Id,
    _sel: Sel,
    request: Id,
    completion: Id,
) -> Id {
    download_task(receiver, request, completion)
}

fn download_task(receiver: Id, request: Id, completion: Id) -> Id {
    // SAFETY: a request and a session this module made.
    let Some(request) = (unsafe { snapshot(request) }) else {
        return std::ptr::null_mut();
    };
    let Some(session) = (unsafe { contents_ref::<Session>(receiver, session_class()) }) else {
        return std::ptr::null_mut();
    };
    objc::arc::autorelease(make(
        download_task_class(),
        Task {
            request: prepared(receiver, request),
            completion: objc::block::copy(completion) as usize,
            delegate: objc::arc::retain(session.delegate as Id) as usize,
            session: objc::arc::retain(receiver) as usize,
            download: true,
            description: Mutex::new(0),
            response: std::sync::atomic::AtomicUsize::new(0),
            started: AtomicBool::new(false),
            canceled: AtomicBool::new(false),
        },
    ))
}

//

/// `+[NSURLConnection sendSynchronousRequest:returningResponse:error:]`, which
/// blocks until the request finishes.
unsafe extern "C" fn send_synchronous_request(
    _class: Id,
    _sel: Sel,
    request: Id,
    response_out: *mut Id,
    error_out: *mut Id,
) -> Id {
    // SAFETY: a request this module made, or nil.
    let Some(request) = (unsafe { snapshot(request) }) else {
        return std::ptr::null_mut();
    };
    let (data, response, error) = objects(perform(&request));
    // Both out-parameters are optional, which is why each is checked: a caller
    // that wants only the data passes NULL for the others.
    // SAFETY: each is null or a writable `NSURLResponse *` / `NSError *` the
    // caller owns.
    unsafe {
        if !response_out.is_null() {
            *response_out = response;
        }
        if !error_out.is_null() {
            *error_out = error;
        }
    }
    data
}

struct UrlConnection(Arc<ConnectionState>);

struct ConnectionState {
    request: Request,
    transport: TransportCancel,
    inner: Mutex<ConnectionInner>,
}

type Schedule = (Arc<RunLoop>, String);

struct ConnectionInner {
    delegate: Option<OwnedObject>,
    queue: Option<OwnedObject>,
    schedules: Vec<Schedule>,
    started: bool,
    registration: Option<Registration>,
    pending: Option<DeliveryPayload>,
}

struct DeliveryPayload {
    connection: OwnedObject,
    delegate: OwnedObject,
    result: TransportResult,
}

struct Registration {
    serial: usize,
    source: Arc<Source>,
    schedules: Vec<Schedule>,
}

// A loop can have copied the callback just before invalidation. Its info must
// never be a pointer into reclaimable storage.
static DELIVERIES: Mutex<BTreeMap<usize, Weak<ConnectionState>>> = Mutex::new(BTreeMap::new());

/// A delivery serial no other registration, live or retired, can be using.
fn next_delivery_serial() -> usize {
    use std::sync::atomic::AtomicUsize;
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

fn register_delivery(state: &Arc<ConnectionState>, serial: usize) {
    DELIVERIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(serial, Arc::downgrade(state));
}

impl Registration {
    fn new(state: &Arc<ConnectionState>, schedules: Vec<Schedule>) -> Self {
        let serial = next_delivery_serial();
        let source = runloop::new_private_source(Some(perform_connection_delivery), serial);
        register_delivery(state, serial);
        for (run_loop, mode) in &schedules {
            run_loop.add_source(&source, mode);
        }
        Self {
            serial,
            source,
            schedules,
        }
    }

    /// Swap in a fresh source and serial once the scheduled pairs changed.
    ///
    /// A loop snapshots its sources *before* firing its `BeforeSources`
    /// observers, so an observer that unschedules this connection and reschedules
    /// it onto another loop would otherwise leave a still-valid, still-signalled
    /// source in the old snapshot's hands - and the old loop would deliver the
    /// response that now belongs to the new one. Invalidate the old source and
    /// advance the serial so the stale snapshot cannot pass the delivery guard in
    /// [`perform_connection_delivery`].
    ///
    /// `previous` is every pair the old source was attached to; `self` keeps the
    /// pairs that remain, which the fresh source is attached to.
    fn rotate(&mut self, state: &Arc<ConnectionState>, previous: &[Schedule]) {
        self.source.invalidate();
        for (run_loop, mode) in previous {
            run_loop.remove_source(&self.source, mode);
            run_loop.wake();
        }
        DELIVERIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.serial);
        self.serial = next_delivery_serial();
        self.source = runloop::new_private_source(Some(perform_connection_delivery), self.serial);
        register_delivery(state, self.serial);
        for (run_loop, mode) in &self.schedules {
            run_loop.add_source(&self.source, mode);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        self.source.invalidate();
        DELIVERIES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.serial);
        for (run_loop, mode) in &self.schedules {
            run_loop.remove_source(&self.source, mode);
            run_loop.wake();
        }
    }
}

impl ConnectionInner {
    fn take_payload(&mut self) -> Option<DeliveryPayload> {
        self.registration = None;
        self.pending.take()
    }
}

fn connection_class() -> &'static Class {
    static CLASS: OnceLock<usize> = OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let class = register::<UrlConnection>(c"NSURLConnection", None);
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// Read `Arc<ConnectionState>` without constructing an aliasing `&mut` across
/// concurrent `-start`, `-cancel`, or worker threads.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn connection_state(object: Id) -> Option<std::sync::Arc<ConnectionState>> {
    // SAFETY: `object` is null or a live runtime object; `contents_ref` avoids
    // creating an aliasing `&mut` across concurrent callers and worker threads.
    unsafe { crate::boxed::contents_ref::<UrlConnection>(object, connection_class()) }
        .map(|connection| std::sync::Arc::clone(&connection.0))
}

fn is_http_or_https(url: &str) -> bool {
    let prefix = url.as_bytes();
    (prefix.len() >= 7 && prefix[..7].eq_ignore_ascii_case(b"http://"))
        || (prefix.len() >= 8 && prefix[..8].eq_ignore_ascii_case(b"https://"))
}

unsafe extern "C" fn can_handle_request(_class: Id, _sel: Sel, request: Id) -> u8 {
    // SAFETY: a request this module made, or nil.
    let Some(request) = (unsafe { snapshot(request) }) else {
        return 0;
    };
    is_http_or_https(&request.url) as u8
}

unsafe extern "C" fn connection_with_request_delegate(
    _class: Id,
    _sel: Sel,
    request: Id,
    delegate: Id,
) -> Id {
    // SAFETY: allocating an instance of `connection_class()`.
    let object: Id = unsafe { corefoundation::base::allocate(connection_class()) };
    if object.is_null() {
        return std::ptr::null_mut();
    }
    let initialized = unsafe {
        init_connection_with_request_delegate_start(
            object,
            objc::sel::get("initWithRequest:delegate:startImmediately:"),
            request,
            delegate,
            1,
        )
    };
    if initialized.is_null() {
        std::ptr::null_mut()
    } else {
        objc::arc::autorelease(initialized)
    }
}

unsafe extern "C" fn send_asynchronous_request(
    _class: Id,
    _sel: Sel,
    request: Id,
    queue: Id,
    completion: Id,
) {
    // SAFETY: a request this module made, or nil.
    let Some(request) = (unsafe { snapshot(request) }) else {
        return;
    };
    let completion = OwnedBlock(darwin::call_as_darwin!(objc::block::copy(completion)) as usize);
    let queue = OwnedObject::retain(queue);
    spawn_transport(
        "NSURLConnection.async",
        move || perform(&request),
        move |result| {
            let invoke = move || {
                in_pool(|| {
                    let (data, response, error) = objects(result);
                    // NSURLConnection passes the response first, unlike NSURLSession.
                    unsafe { call_completion(completion.id(), response, data, error) };
                })
            };
            if queue.id().is_null() {
                invoke();
            } else {
                enqueue_delivery(queue, invoke);
            }
        },
    );
}

fn enqueue_delivery(queue: OwnedObject, work: impl FnOnce() + Send + 'static) {
    let operation = OwnedObject(crate::operation::with_work(work) as usize);
    crate::operation::add_to_queue(queue.id(), operation.id());
}

unsafe extern "C" fn init_connection_with_request_delegate(
    receiver: Id,
    sel: Sel,
    request: Id,
    delegate: Id,
) -> Id {
    unsafe { init_connection_with_request_delegate_start(receiver, sel, request, delegate, 1) }
}

unsafe extern "C" fn init_connection_with_request_delegate_start(
    receiver: Id,
    _sel: Sel,
    request: Id,
    delegate: Id,
    start_immediately: i8,
) -> Id {
    // SAFETY: a request this module made, or nil.
    let Some(request) = (unsafe { snapshot(request) }) else {
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    };
    let state = Arc::new(ConnectionState {
        request,
        transport: TransportCancel::default(),
        inner: Mutex::new(ConnectionInner {
            delegate: Some(OwnedObject::retain(delegate)),
            queue: None,
            schedules: Vec::new(),
            started: false,
            registration: None,
            pending: None,
        }),
    });
    // SAFETY: `receiver` is an uninitialized instance of `connection_class()`.
    unsafe { crate::boxed::fill(receiver, UrlConnection(state)) };
    if start_immediately != 0 {
        start_connection(receiver);
    }
    receiver
}

unsafe extern "C" fn perform_connection_delivery(info: *mut std::ffi::c_void) {
    let serial = info as usize;
    let state = DELIVERIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&serial)
        .and_then(Weak::upgrade);
    let Some(state) = state else { return };
    let payload = {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        // An invalidated source may already have been copied by another loop.
        if inner.pending.is_none()
            || inner
                .registration
                .as_ref()
                .is_none_or(|r| r.serial != serial)
        {
            return;
        }
        inner.take_payload()
    };
    if let Some(payload) = payload {
        in_pool(|| deliver_connection_result(&state, payload));
    }
}

struct QueuedDelivery(Arc<ConnectionState>);

impl QueuedDelivery {
    fn take(&self) -> Option<DeliveryPayload> {
        self.0
            .inner
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take_payload()
    }

    fn run(self) {
        if let Some(payload) = self.take() {
            in_pool(|| deliver_connection_result(&self.0, payload));
        }
    }
}

impl Drop for QueuedDelivery {
    fn drop(&mut self) {
        // A cancelled operation never calls run().
        drop(self.take());
    }
}

fn deliver_connection_result(state: &ConnectionState, payload: DeliveryPayload) {
    let connection = payload.connection.id();
    let delegate = payload.delegate.id();
    if !state.transport.is_cancelled() && !delegate.is_null() {
        match payload.result {
            Ok((response, bytes)) => {
                if !state.transport.is_cancelled()
                    && responds(delegate, "connection:didReceiveResponse:")
                {
                    let response_obj = objc::arc::autorelease(make(response_class(), response));
                    // SAFETY: `void (id, SEL, NSURLConnection *, NSURLResponse *)`.
                    unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id, Id) =
                            std::mem::transmute(objc::msg::entry());
                        darwin::call_as_darwin!(f(
                            delegate,
                            objc::sel::get("connection:didReceiveResponse:"),
                            connection,
                            response_obj,
                        ));
                    }
                }
                if !state.transport.is_cancelled()
                    && !bytes.is_empty()
                    && responds(delegate, "connection:didReceiveData:")
                {
                    let data = corefoundation::collections::new_data(bytes);
                    // SAFETY: fresh CFData autoreleased into the delivery pool.
                    let data = unsafe { corefoundation::api::CFAutorelease(data) as Id };
                    // SAFETY: `void (id, SEL, NSURLConnection *, NSData *)`.
                    unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id, Id) =
                            std::mem::transmute(objc::msg::entry());
                        darwin::call_as_darwin!(f(
                            delegate,
                            objc::sel::get("connection:didReceiveData:"),
                            connection,
                            data,
                        ));
                    }
                }
                if !state.transport.is_cancelled()
                    && responds(delegate, "connectionDidFinishLoading:")
                {
                    // SAFETY: `void (id, SEL, NSURLConnection *)`.
                    unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id) =
                            std::mem::transmute(objc::msg::entry());
                        darwin::call_as_darwin!(f(
                            delegate,
                            objc::sel::get("connectionDidFinishLoading:"),
                            connection,
                        ));
                    }
                }
            }
            Err(message) => {
                if !state.transport.is_cancelled()
                    && responds(delegate, "connection:didFailWithError:")
                {
                    let error = crate::error::make(
                        crate::error::NSURL_ERROR_DOMAIN,
                        crate::error::NSURL_ERROR_UNKNOWN,
                        &message,
                    );
                    // SAFETY: `void (id, SEL, NSURLConnection *, NSError *)`.
                    unsafe {
                        let f: unsafe extern "C" fn(Id, Sel, Id, Id) =
                            std::mem::transmute(objc::msg::entry());
                        darwin::call_as_darwin!(f(
                            delegate,
                            objc::sel::get("connection:didFailWithError:"),
                            connection,
                            error,
                        ));
                    }
                }
            }
        }
    }
}

fn start_connection(receiver: Id) {
    // SAFETY: a connection this module made, or nil.
    let Some(state) = (unsafe { connection_state(receiver) }) else {
        return;
    };
    {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.started || state.transport.is_cancelled() {
            return;
        }
        inner.started = true;
        if inner.queue.is_none() {
            let mut schedules = std::mem::take(&mut inner.schedules);
            if schedules.is_empty() {
                schedules.push((runloop::current(), runloop::DEFAULT_MODE.to_string()));
            }
            // An empty mode would finish before the worker could signal it.
            inner.registration = Some(Registration::new(&state, schedules));
        } else {
            inner.schedules.clear();
        }
    }
    let connection = OwnedObject::retain(receiver);
    let worker = Arc::clone(&state);
    spawn_transport(
        "NSURLConnection",
        move || perform_request(&worker.request, Some(&worker.transport)),
        move |result| {
            let queue = {
                let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
                if state.transport.is_cancelled() {
                    return;
                }
                let Some(delegate) = inner.delegate.take() else {
                    return;
                };
                inner.pending = Some(DeliveryPayload {
                    connection,
                    delegate,
                    result,
                });
                if let Some(registration) = &inner.registration {
                    registration.source.deliver();
                    return;
                }
                inner.queue.take().expect("started with a delegate queue")
            };
            if !state.transport.is_cancelled() {
                let delivery = QueuedDelivery(state);
                enqueue_delivery(queue, move || delivery.run());
            }
        },
    );
}

unsafe extern "C" fn start_url_connection(receiver: Id, _sel: Sel) {
    start_connection(receiver);
}

unsafe extern "C" fn cancel_url_connection(receiver: Id, _sel: Sel) {
    // SAFETY: a connection this module made, or nil.
    let Some(state) = (unsafe { connection_state(receiver) }) else {
        return;
    };
    state.transport.cancel();
    let discarded = {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.schedules.clear();
        (
            inner.take_payload(),
            inner.delegate.take(),
            inner.queue.take(),
        )
    };
    // Dealloc can reenter the connection.
    in_pool(|| drop(discarded));
}

unsafe extern "C" fn schedule_in_run_loop(receiver: Id, _sel: Sel, loop_object: Id, mode: Id) {
    update_schedule(receiver, loop_object, mode, true);
}

unsafe extern "C" fn unschedule_from_run_loop(receiver: Id, _sel: Sel, loop_object: Id, mode: Id) {
    update_schedule(receiver, loop_object, mode, false);
}

fn update_schedule(receiver: Id, loop_object: Id, mode: Id, add: bool) {
    // SAFETY: live method arguments, or nil.
    let Some(state) = (unsafe { connection_state(receiver) }) else {
        return;
    };
    let mode = unsafe { text(mode) };
    if mode.is_empty() {
        return;
    }
    let run_loop = if loop_object.is_null() {
        runloop::current()
    } else {
        // SAFETY: -getCFRunLoop returns a borrowed loop held by loop_object.
        let handle = unsafe {
            darwin::call_as_darwin!(
                objc::msg_send!(loop_object, objc::sel::get("getCFRunLoop"); CFTypeRef)
            )
        };
        let Some(run_loop) = (unsafe { runloop::from_handle(handle) }) else {
            return;
        };
        run_loop
    };
    let mut guard = state.inner.lock().unwrap_or_else(|e| e.into_inner());
    if state.transport.is_cancelled() {
        return;
    }
    let inner = &mut *guard;
    // A response that arrived while unscheduled must be signalled to whichever
    // loop next picks the connection up, or it is never delivered.
    let pending = inner.pending.is_some();
    if !inner.started {
        let index = inner
            .schedules
            .iter()
            .position(|(existing, name)| Arc::ptr_eq(existing, &run_loop) && *name == mode);
        match (index, add) {
            (None, true) => inner.schedules.push((run_loop, mode)),
            (Some(index), false) => {
                inner.schedules.remove(index);
            }
            _ => {}
        }
        return;
    }
    let Some(registration) = inner.registration.as_mut() else {
        return;
    };
    let index = registration
        .schedules
        .iter()
        .position(|(existing, name)| Arc::ptr_eq(existing, &run_loop) && *name == mode);
    match (index, add) {
        (None, true) => {
            run_loop.add_source(&registration.source, &mode);
            registration.schedules.push((run_loop, mode));
            if pending {
                registration.source.deliver();
            }
        }
        (Some(index), false) => {
            // Rotate rather than reuse the source: a loop that snapshotted it
            // before this ran must not be able to deliver the pending response.
            let previous: Vec<Schedule> = registration.schedules.clone();
            registration.schedules.remove(index);
            registration.rotate(&state, &previous);
            if pending {
                registration.source.deliver();
            }
        }
        _ => {}
    }
}

unsafe extern "C" fn set_delegate_queue(receiver: Id, _sel: Sel, queue: Id) {
    // SAFETY: a connection this module made, or nil.
    let Some(state) = (unsafe { connection_state(receiver) }) else {
        return;
    };
    let new_queue = (!queue.is_null()).then(|| OwnedObject::retain(queue));
    let old_queue = {
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.started || state.transport.is_cancelled() {
            return;
        }
        std::mem::replace(&mut inner.queue, new_queue)
    };
    drop(old_queue);
}

unsafe extern "C" fn connection_request(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a connection this module made, or nil.
    let Some(state) = (unsafe { connection_state(receiver) }) else {
        return std::ptr::null_mut();
    };
    objc::arc::autorelease(make(
        immutable_request_class(),
        Mutex::new(state.request.clone()),
    ))
}

//

/// # Safety
///
/// `string` must be null or a string object.
unsafe fn text(string: Id) -> String {
    if string.is_null() {
        return String::new();
    }
    String::from_utf8_lossy(&unsafe { crate::string::bytes(string) }).into_owned()
}

fn autoreleased_string(text: &str) -> Id {
    let string = crate::string::from_str(text);
    // SAFETY: a string this call just created.
    unsafe { corefoundation::api::CFAutorelease(string as CFTypeRef) as Id }
}

/// Every class this module answers for.
pub const CLASSES: &[&str] = &[
    "NSURLRequest",
    "NSMutableURLRequest",
    "NSURLResponse",
    "NSHTTPURLResponse",
    "NSURLSession",
    "NSURLSessionConfiguration",
    "NSURLSessionTask",
    "NSURLSessionDataTask",
    "NSURLSessionDownloadTask",
    "NSURLConnection",
    "NSError",
];

pub(crate) fn install() {
    let mutable = request_class();
    let immutable = immutable_request_class();
    // The accessors go on the immutable class, which the mutable one inherits;
    // the setters would too, and are on it only because that is where a reader
    // looks for them.
    class_methods!(immutable, {
        "requestWithURL:" => request_with_url, c"@24@0:8@16";
        "requestWithURL:cachePolicy:timeoutInterval:" => request_with_url_policy_timeout, c"@40@0:8@16Q24d32";
    });
    class_methods!(mutable, {
        "requestWithURL:" => request_with_url, c"@24@0:8@16";
        "requestWithURL:cachePolicy:timeoutInterval:" => request_with_url_policy_timeout, c"@40@0:8@16Q24d32";
    });
    methods!(immutable, {
        "init" => init_request, c"@16@0:8";
        "initWithURL:" => init_with_url, c"@24@0:8@16";
        "initWithURL:cachePolicy:timeoutInterval:" => init_with_url_policy_timeout, c"@40@0:8@16Q24d32";
        "URL" => request_url, c"@16@0:8";
        "HTTPMethod" => http_method, c"@16@0:8";
        "HTTPBody" => http_body, c"@16@0:8";
        "valueForHTTPHeaderField:" => value_for_header, c"@24@0:8@16";
        "allHTTPHeaderFields" => request_headers, c"@16@0:8";
        "timeoutInterval" => timeout_interval, c"d16@0:8";
        "cachePolicy" => cache_policy, c"Q16@0:8";
        "setURL:" => set_url, c"v24@0:8@16";
        "setHTTPMethod:" => set_http_method, c"v24@0:8@16";
        "setHTTPBody:" => set_http_body, c"v24@0:8@16";
        "setValue:forHTTPHeaderField:" => set_value_for_header, c"v32@0:8@16@24";
        "addValue:forHTTPHeaderField:" => add_value_for_header, c"v32@0:8@16@24";
        "setTimeoutInterval:" => set_timeout_interval, c"v24@0:8d16";
        "setCachePolicy:" => set_cache_policy, c"v24@0:8Q16";
        "networkServiceType" => network_service_type, c"Q16@0:8";
        "setNetworkServiceType:" => set_network_service_type, c"v24@0:8Q16";
    });

    let response = response_class();
    let base = objc::class::lookup(c"NSURLResponse").expect("registered by `response_class`");
    methods!(base, {
        "URL" => response_url, c"@16@0:8";
        "MIMEType" => mime_type, c"@16@0:8";
        "suggestedFilename" => suggested_filename_of, c"@16@0:8";
        "textEncodingName" => text_encoding_name, c"@16@0:8";
        "expectedContentLength" => expected_content_length, c"q16@0:8";
    });
    methods!(response, {
        "statusCode" => status_code, c"q16@0:8";
        "allHeaderFields" => all_header_fields, c"@16@0:8";
    });

    let task = task_class();
    download_task_class();
    methods!(task, {
        "resume" => resume, c"v16@0:8";
        "cancel" => cancel, c"v16@0:8";
        "setTaskDescription:" => set_task_description, c"v24@0:8@16";
        "taskDescription" => task_description, c"@16@0:8";
        "currentRequest" => task_current_request, c"@16@0:8";
        "originalRequest" => task_current_request, c"@16@0:8";
        "response" => task_response, c"@16@0:8";
    });

    let session = session_class();
    class_methods!(session, {
        "sharedSession" => shared_session, c"@16@0:8";
        "sessionWithConfiguration:" => session_with_configuration, c"@24@0:8@16";
        "sessionWithConfiguration:delegate:delegateQueue:"
            => session_with_configuration_delegate_queue, c"@40@0:8@16@24@32";
    });
    install_configuration();
    // `@?` for the handler, which is what tells the emulated backend's argument
    // conversion that the parameter is a block whose `invoke` needs a thunk.
    methods!(session, {
        "dataTaskWithRequest:completionHandler:" => data_task_with_request, c"@32@0:8@16@?24";
        "dataTaskWithURL:completionHandler:" => data_task_with_url, c"@32@0:8@16@?24";
        "dataTaskWithRequest:" => data_task_with_request_alone, c"@24@0:8@16";
        "dataTaskWithURL:" => data_task_with_url_alone, c"@24@0:8@16";
        "configuration" => session_configuration, c"@16@0:8";
        "delegate" => session_delegate, c"@16@0:8";
        "downloadTaskWithRequest:" => download_task_with_request, c"@24@0:8@16";
        "downloadTaskWithRequest:completionHandler:"
            => download_task_with_request_handler, c"@32@0:8@16@?24";
        "invalidateAndCancel" => invalidate_session, c"v16@0:8";
        "finishTasksAndInvalidate" => invalidate_session, c"v16@0:8";
    });

    let connection = connection_class();
    class_methods!(connection, {
        "sendSynchronousRequest:returningResponse:error:" => send_synchronous_request, c"@40@0:8@16^@24^@32";
        "connectionWithRequest:delegate:" => connection_with_request_delegate, c"@32@0:8@16@24";
        "sendAsynchronousRequest:queue:completionHandler:" => send_asynchronous_request, c"v40@0:8@16@24@?32";
        "canHandleRequest:" => can_handle_request, c"c24@0:8@16";
    });
    methods!(connection, {
        "initWithRequest:delegate:" => init_connection_with_request_delegate, c"@32@0:8@16@24";
        "initWithRequest:delegate:startImmediately:" => init_connection_with_request_delegate_start, c"@36@0:8@16@24c32";
        "start" => start_url_connection, c"v16@0:8";
        "cancel" => cancel_url_connection, c"v16@0:8";
        "scheduleInRunLoop:forMode:" => schedule_in_run_loop, c"v32@0:8@16@24";
        "unscheduleFromRunLoop:forMode:" => unschedule_from_run_loop, c"v32@0:8@16@24";
        "setDelegateQueue:" => set_delegate_queue, c"v24@0:8@16";
        "originalRequest" => connection_request, c"@16@0:8";
        "currentRequest" => connection_request, c"@16@0:8";
    });

    crate::error::install();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_suggested_filename_prefers_the_disposition_then_the_path() {
        let header = |value: &str| vec![("Content-Disposition".to_string(), value.to_string())];
        assert_eq!(
            suggested_filename(
                &header("attachment; filename=\"setup.exe\""),
                "https://a.b/x/dl"
            ),
            "setup.exe"
        );
        assert_eq!(
            suggested_filename(
                &header("attachment; filename*=UTF-8''a%20b.zip"),
                "https://a.b/"
            ),
            "a b.zip"
        );
        assert_eq!(
            suggested_filename(&[], "https://a.b/x/file%201.tgz?q=1"),
            "file 1.tgz"
        );
        assert_eq!(
            suggested_filename(&[], "https://host.example/"),
            "host.example"
        );
    }

    /// A request built the way a guest builds one, run the way
    /// `+sendSynchronousRequest:` runs it. Against a real server, because what
    /// is being asserted is that this tree's TLS stack completes a handshake -
    /// which is the whole reason the transport is here.
    #[test]
    fn a_https_request_comes_back_with_a_status_and_a_body() {
        crate::bootstrap();
        let request = Request::new("https://example.com/".to_string(), 30.0);
        let (response, body) = match perform(&request) {
            Ok(pair) => pair,
            // A machine with no network is not a failing build. The refusal is
            // still reported, because a silent skip here would let a broken
            // transport look like an offline laptop.
            Err(e) => {
                eprintln!("skipping: no network ({e})");
                return;
            }
        };
        assert_eq!(response.status, 200);
        assert!(!body.is_empty(), "a body came back");
        assert!(
            response
                .headers
                .iter()
                .any(|(name, _)| name.eq_ignore_ascii_case("content-type")),
            "the headers survived"
        );
    }

    /// The method and the headers a caller set are the ones that go out, which
    /// is what a server echoing them back proves.
    #[test]
    fn a_post_sends_its_method_body_and_headers() {
        crate::bootstrap();
        let mut request = Request::new("https://postman-echo.com/post".to_string(), 30.0);
        request.method = "POST".to_string();
        request
            .headers
            .push(("x-rosemary".to_string(), "1".to_string()));
        request.body = b"a body".to_vec();
        let (response, body) = match perform(&request) {
            Ok(pair) => pair,
            Err(e) => {
                eprintln!("skipping: no network ({e})");
                return;
            }
        };
        assert_eq!(response.status, 200);
        let echoed = String::from_utf8_lossy(&body);
        assert!(echoed.contains("a body"), "the body was sent: {echoed}");
        assert!(echoed.contains("x-rosemary"), "the header was sent");
    }

    /// A URL nothing serves is an error rather than a response, and the message
    /// reaches the `NSError` a completion handler is given.
    #[test]
    fn a_failure_becomes_an_error_with_a_message() {
        crate::bootstrap();
        let request = Request::new("https://invalid.invalid/".to_string(), 10.0);
        let Err(message) = perform(&request) else {
            panic!("a name that cannot resolve is not a response");
        };
        assert!(!message.is_empty(), "the failure says something");

        let (data, response, error) = objects(Err(message));
        assert!(data.is_null() && response.is_null());
        assert!(!error.is_null(), "the handler gets an NSError");
        // SAFETY: `-code` is `NSInteger (id, SEL)` on the error just made.
        let sel = objc::sel::get("code");
        let method = unsafe { objc::object::class_of(error) }
            .and_then(|c| c.method(sel))
            .expect("NSError answers -code");
        let code: i64 = unsafe {
            let f: unsafe extern "C" fn(Id, Sel) -> i64 =
                std::mem::transmute(method.implementation());
            f(error, sel)
        };
        assert_eq!(code, crate::error::NSURL_ERROR_UNKNOWN);
    }

    /// A machine with no IPv6 route is the reason the attempt is made again
    /// over IPv4, so that is the one failure that has to be recognised. Every
    /// other one is a message for the caller, not a reason to try again.
    #[test]
    fn only_an_unroutable_address_asks_for_the_other_family() {
        for kind in [
            std::io::ErrorKind::NetworkUnreachable,
            std::io::ErrorKind::HostUnreachable,
        ] {
            let failure = Failure::of(ureq::Error::Io(std::io::Error::from(kind)));
            assert!(
                matches!(failure, Failure::Unreachable(_)),
                "{kind:?} is a route problem"
            );
        }
        let failure = Failure::of(ureq::Error::Io(std::io::Error::from(
            std::io::ErrorKind::ConnectionRefused,
        )));
        assert!(
            matches!(failure, Failure::Other(_)),
            "a refusal is ureq's own business to retry"
        );
    }

    #[derive(Default)]
    struct DelegateLog {
        events: Vec<&'static str>,
        status: i64,
        data: Vec<u8>,
        failed: bool,
        cancel_on_response: bool,
        thread: Option<std::thread::ThreadId>,
    }

    struct TestDelegate(std::sync::Arc<std::sync::Mutex<DelegateLog>>);

    fn test_delegate_class() -> &'static Class {
        static CLASS: OnceLock<usize> = OnceLock::new();
        let ptr = *CLASS.get_or_init(|| {
            let class = register::<TestDelegate>(c"RosemaryTestURLConnectionDelegate", None);
            methods!(class, {
                "connection:didReceiveResponse:" => test_did_receive_response, c"v32@0:8@16@24";
                "connection:didReceiveData:" => test_did_receive_data, c"v32@0:8@16@24";
                "connectionDidFinishLoading:" => test_did_finish_loading, c"v24@0:8@16";
                "connection:didFailWithError:" => test_did_fail_with_error, c"v32@0:8@16@24";
            });
            objc::class::ptr(class) as usize
        });
        // SAFETY: the cell holds a class this function registered.
        unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
    }

    unsafe extern "C" fn test_did_receive_response(
        receiver: Id,
        _sel: Sel,
        connection: Id,
        response: Id,
    ) {
        let Some(delegate) =
            (unsafe { contents_ref::<TestDelegate>(receiver, test_delegate_class()) })
        else {
            return;
        };
        let code = unsafe { status_code(response, objc::sel::get("statusCode")) };
        let mut log = delegate.0.lock().unwrap_or_else(|e| e.into_inner());
        log.events.push("response");
        log.status = code;
        log.thread = Some(std::thread::current().id());
        if log.cancel_on_response {
            drop(log);
            unsafe { cancel_url_connection(connection, objc::sel::get("cancel")) };
        }
    }

    unsafe extern "C" fn test_did_receive_data(receiver: Id, _sel: Sel, _connection: Id, data: Id) {
        let Some(delegate) =
            (unsafe { contents_ref::<TestDelegate>(receiver, test_delegate_class()) })
        else {
            return;
        };
        let bytes = unsafe { corefoundation::collections::data(data as CFTypeRef) }
            .cloned()
            .unwrap_or_default();
        let mut log = delegate.0.lock().unwrap_or_else(|e| e.into_inner());
        log.events.push("data");
        log.data.extend_from_slice(&bytes);
    }

    unsafe extern "C" fn test_did_finish_loading(receiver: Id, _sel: Sel, _connection: Id) {
        let Some(delegate) =
            (unsafe { contents_ref::<TestDelegate>(receiver, test_delegate_class()) })
        else {
            return;
        };
        let mut log = delegate.0.lock().unwrap_or_else(|e| e.into_inner());
        log.events.push("finish");
    }

    unsafe extern "C" fn test_did_fail_with_error(
        receiver: Id,
        _sel: Sel,
        _connection: Id,
        _error: Id,
    ) {
        let Some(delegate) =
            (unsafe { contents_ref::<TestDelegate>(receiver, test_delegate_class()) })
        else {
            return;
        };
        let mut log = delegate.0.lock().unwrap_or_else(|e| e.into_inner());
        log.events.push("error");
        log.failed = true;
    }

    fn spawn_hello_server() -> (String, std::thread::JoinHandle<()>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind localhost");
        let addr = listener.local_addr().expect("local addr");
        let handle = std::thread::Builder::new()
            .name("hello-server".into())
            .spawn(move || {
                if let Ok((mut stream, _)) = listener.accept() {
                    let mut buf = [0u8; 1024];
                    let _ = std::io::Read::read(&mut stream, &mut buf);
                    let _ = std::io::Write::write_all(
                        &mut stream,
                        b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\nhello",
                    );
                }
            })
            .expect("start localhost server");
        (format!("http://{addr}/hello"), handle)
    }

    #[test]
    fn url_connection_can_handle_http_and_https_only() {
        crate::bootstrap();
        let sel = objc::sel::get("canHandleRequest:");
        assert_eq!(
            unsafe { can_handle_request(std::ptr::null_mut(), sel, std::ptr::null_mut()) },
            0
        );
        for (url, expected) in [
            ("http://example.com/a", 1),
            ("HTTPS://example.com/b", 1),
            ("ftp://example.com/c", 0),
            ("file:///tmp/x", 0),
            ("", 0),
        ] {
            let req = make(
                request_class(),
                Mutex::new(Request::new(url.to_string(), DEFAULT_TIMEOUT_SECONDS)),
            );
            let actual = unsafe { can_handle_request(std::ptr::null_mut(), sel, req) };
            objc::arc::release(req);
            assert_eq!(actual, expected, "url={url}");
        }
    }

    #[test]
    fn url_connection_async_delivers_response_data_and_finish_on_run_loop() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let (url, server) = spawn_hello_server();
        let req = make(request_class(), Mutex::new(Request::new(url, 5.0)));
        let log = std::sync::Arc::new(std::sync::Mutex::new(DelegateLog::default()));
        let delegate = make(
            test_delegate_class(),
            TestDelegate(std::sync::Arc::clone(&log)),
        );
        let conn: Id = unsafe { corefoundation::base::allocate(connection_class()) };
        let conn = unsafe {
            init_connection_with_request_delegate_start(
                conn,
                objc::sel::get("initWithRequest:delegate:startImmediately:"),
                req,
                delegate,
                1,
            )
        };
        assert!(!conn.is_null());
        let main_loop = runloop::current();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while std::time::Instant::now() < deadline {
            main_loop.run_in_mode(corefoundation::runloop::DEFAULT_MODE, 0.05, true);
            let guard = log.lock().unwrap_or_else(|e| e.into_inner());
            if guard.events.contains(&"finish") || guard.failed {
                break;
            }
        }
        let _ = server.join();
        let guard = log.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(guard.events, ["response", "data", "finish"]);
        assert_eq!(guard.status, 200);
        assert_eq!(guard.data, b"hello");
        drop(guard);
        objc::arc::release(conn);
        objc::arc::release(delegate);
        objc::arc::release(req);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn url_connection_cancel_before_start_prevents_callbacks() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let req = make(
            request_class(),
            Mutex::new(Request::new("http://127.0.0.1:1/never".to_string(), 1.0)),
        );
        let log = std::sync::Arc::new(std::sync::Mutex::new(DelegateLog::default()));
        let delegate = make(
            test_delegate_class(),
            TestDelegate(std::sync::Arc::clone(&log)),
        );
        let conn: Id = unsafe { corefoundation::base::allocate(connection_class()) };
        let conn = unsafe {
            init_connection_with_request_delegate_start(
                conn,
                objc::sel::get("initWithRequest:delegate:startImmediately:"),
                req,
                delegate,
                0,
            )
        };
        assert!(!conn.is_null());
        unsafe {
            cancel_url_connection(conn, objc::sel::get("cancel"));
            start_url_connection(conn, objc::sel::get("start"));
        }
        let main_loop = runloop::current();
        main_loop.run_in_mode(corefoundation::runloop::DEFAULT_MODE, 0.05, true);
        let guard = log.lock().unwrap_or_else(|e| e.into_inner());
        assert!(guard.events.is_empty(), "got events: {:?}", guard.events);
        drop(guard);
        objc::arc::release(conn);
        objc::arc::release(delegate);
        objc::arc::release(req);
        objc::arc::pool_pop(pool);
    }

    fn test_connection(url: String) -> (OwnedObject, Arc<Mutex<DelegateLog>>) {
        let request =
            OwnedObject(make(request_class(), Mutex::new(Request::new(url, 5.0))) as usize);
        let log = Arc::new(Mutex::new(DelegateLog::default()));
        let delegate =
            OwnedObject(make(test_delegate_class(), TestDelegate(Arc::clone(&log))) as usize);
        let object = unsafe { corefoundation::base::allocate(connection_class()) };
        let connection = unsafe {
            init_connection_with_request_delegate_start(
                object,
                objc::sel::get("initWithRequest:delegate:startImmediately:"),
                request.id(),
                delegate.id(),
                0,
            )
        };
        assert!(!connection.is_null());
        (OwnedObject(connection as usize), log)
    }

    fn wait_for(mut ready: impl FnMut() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for delivery state"
            );
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
    }

    fn pending_source(connection: Id) -> Arc<Source> {
        let state = unsafe { connection_state(connection) }.unwrap();
        let source = || {
            let inner = state.inner.lock().unwrap();
            inner.pending.as_ref()?;
            inner.registration.as_ref().map(|r| Arc::clone(&r.source))
        };
        wait_for(|| source().is_some());
        source().unwrap()
    }

    #[test]
    fn url_connection_cancel_after_start_prevents_callbacks() {
        crate::bootstrap();
        let (connection, log) = test_connection("http://127.0.0.1:1/cancel".into());
        start_connection(connection.id());
        unsafe { cancel_url_connection(connection.id(), objc::sel::get("cancel")) };
        wait_for(|| objc::arc::retain_count(connection.id()) == 1);
        runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.01, true);
        assert!(log.lock().unwrap().events.is_empty());
        assert_eq!(Arc::strong_count(&log), 1);
    }

    #[test]
    fn url_connection_cancel_interrupts_a_stalled_body() {
        use std::io::{BufRead, BufReader, Write};
        use std::time::{Duration, Instant};

        const CANCEL_LIMIT: Duration = Duration::from_secs(1);
        const REQUEST_LIMIT: Duration = Duration::from_secs(5);
        crate::bootstrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/stall", listener.local_addr().unwrap());
        let (ready, receive) = std::sync::mpsc::channel();
        let server = std::thread::spawn(move || {
            let (mut peer, _) = listener.accept().unwrap();
            peer.set_read_timeout(Some(REQUEST_LIMIT)).unwrap();
            for line in BufReader::new(&peer).lines() {
                if line.unwrap().is_empty() {
                    break;
                }
            }
            peer.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100000\r\n\r\nx")
                .unwrap();
            // Keep the socket open in the test until the worker has exited.
            ready.send(peer).unwrap();
        });
        let (connection, log) = test_connection(url);
        let state = unsafe { connection_state(connection.id()) }.unwrap();
        start_connection(connection.id());
        let mut peer = receive.recv_timeout(REQUEST_LIMIT).unwrap();
        server.join().unwrap();
        let source = {
            let inner = state.inner.lock().unwrap();
            assert!(inner.pending.is_none());
            Arc::clone(&inner.registration.as_ref().unwrap().source)
        };
        assert_eq!(objc::arc::retain_count(connection.id()), 2);
        let start = Instant::now();
        // SAFETY: a live NSURLConnection and its zero-argument cancel method.
        unsafe {
            darwin::call_as_darwin!(objc::msg_send!(connection.id(), objc::sel::get("cancel"); ()));
        }
        // Only the test and the connection should still own the state.
        while Arc::strong_count(&state) != 2 || objc::arc::retain_count(connection.id()) != 1 {
            assert!(start.elapsed() < CANCEL_LIMIT, "transport did not stop");
            std::thread::sleep(Duration::from_millis(1));
        }
        peer.set_read_timeout(Some(CANCEL_LIMIT)).unwrap();
        assert_eq!(peer.read(&mut [0]).unwrap(), 0);
        assert!(start.elapsed() < CANCEL_LIMIT);
        assert!(!source.is_valid());
        assert!(!runloop::current().contains_source(&source, runloop::DEFAULT_MODE));
        assert_eq!(Arc::strong_count(&log), 1);
        assert!(log.lock().unwrap().events.is_empty());
    }

    #[test]
    fn url_connection_cancel_inside_delegate_stops_subsequent_callbacks() {
        crate::bootstrap();
        let (url, server) = spawn_hello_server();
        let (connection, log) = test_connection(url);
        log.lock().unwrap().cancel_on_response = true;
        start_connection(connection.id());
        let source = pending_source(connection.id());
        server.join().unwrap();
        runloop::current().run_in_mode(runloop::DEFAULT_MODE, 0.1, true);
        assert!(!source.is_valid());
        assert_eq!(log.lock().unwrap().events, ["response"]);
        assert_eq!(Arc::strong_count(&log), 1);
    }

    #[test]
    fn url_connection_unpumped_mode_cancel_reclaims_payload_and_suppresses_delivery() {
        crate::bootstrap();
        let (url, server) = spawn_hello_server();
        let (connection, log) = test_connection(url);
        let name = "RosemaryUnpumpedConnectionMode";
        let mode = OwnedObject(crate::string::from_str(name) as usize);
        unsafe {
            schedule_in_run_loop(
                connection.id(),
                objc::sel::get("scheduleInRunLoop:forMode:"),
                std::ptr::null_mut(),
                mode.id(),
            )
        };
        start_connection(connection.id());
        let source = pending_source(connection.id());
        server.join().unwrap();
        let run_loop = runloop::current();
        assert!(run_loop.contains_source(&source, name));
        assert_eq!(objc::arc::retain_count(connection.id()), 2);
        unsafe { cancel_url_connection(connection.id(), objc::sel::get("cancel")) };
        assert!(!source.is_valid());
        assert!(!run_loop.contains_source(&source, name));
        assert_eq!(objc::arc::retain_count(connection.id()), 1);
        assert_eq!(Arc::strong_count(&log), 1);
        run_loop.run_in_mode(name, 0.01, true);
        assert!(log.lock().unwrap().events.is_empty());
    }

    #[test]
    fn url_connection_cancelled_operation_queue_releases_retained_objects_without_running() {
        crate::bootstrap();
        let (url, server) = spawn_hello_server();
        let (connection, log) = test_connection(url);
        let class = objc::class::lookup(c"NSOperationQueue").unwrap();
        let queue = OwnedObject(unsafe {
            darwin::call_as_darwin!(
                objc::msg_send!(objc::class::ptr(class) as Id, objc::sel::get("new"); Id)
            )
        } as usize);
        let suspend = objc::sel::get("setSuspended:");
        unsafe {
            darwin::call_as_darwin!(objc::msg_send!(queue.id(), suspend, 1 => u8; ()));
            set_delegate_queue(
                connection.id(),
                objc::sel::get("setDelegateQueue:"),
                queue.id(),
            );
        }
        start_connection(connection.id());
        wait_for(|| unsafe {
            darwin::call_as_darwin!(
                objc::msg_send!(queue.id(), objc::sel::get("operationCount"); usize)
            ) == 1
        });
        server.join().unwrap();
        assert_eq!(objc::arc::retain_count(connection.id()), 2);
        unsafe {
            darwin::call_as_darwin!(
                objc::msg_send!(queue.id(), objc::sel::get("cancelAllOperations"); ())
            );
        }
        assert_eq!(objc::arc::retain_count(connection.id()), 1);
        assert_eq!(Arc::strong_count(&log), 1);
        unsafe {
            darwin::call_as_darwin!(objc::msg_send!(queue.id(), suspend, 0 => u8; ()));
            darwin::call_as_darwin!(
                objc::msg_send!(queue.id(), objc::sel::get("waitUntilAllOperationsAreFinished"); ())
            );
        }
        assert!(log.lock().unwrap().events.is_empty());
    }

    #[test]
    fn url_connection_delivers_on_worker_thread_run_loop() {
        crate::bootstrap();
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/hello", listener.local_addr().unwrap());
        let main = runloop::main();
        std::thread::spawn(move || {
            let _darwin = darwin::tls::DarwinThread::enter();
            let pool = objc::arc::pool_push();
            let current = runloop::current();
            assert!(!Arc::ptr_eq(&current, &main));
            let target = Arc::clone(&current);
            let server = std::thread::spawn(move || {
                let (mut client, _) = listener.accept().unwrap();
                let mut request = [0; 1024];
                assert!(client.read(&mut request).unwrap() > 0);
                // No response until the caller is sleeping inside runMode:.
                wait_for(|| target.is_waiting());
                client.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nhello").unwrap();
            });
            let (connection, log) = test_connection(url);
            let ns_loop = objc::class::ptr(objc::class::lookup(c"NSRunLoop").unwrap()) as Id;
            let date = objc::class::ptr(objc::class::lookup(c"NSDate").unwrap()) as Id;
            let mode_name = "RosemaryWorkerConnectionMode";
            let mode = OwnedObject(crate::string::from_str(mode_name) as usize);
            let schedule = objc::sel::get("scheduleInRunLoop:forMode:");
            let unschedule = objc::sel::get("unscheduleFromRunLoop:forMode:");
            let get_loop = objc::sel::get("getCFRunLoop");
            let get_current = objc::sel::get("currentRunLoop");
            // SAFETY: installed Foundation methods with their declared signatures.
            unsafe {
                let worker = darwin::call_as_darwin!(objc::msg_send!(ns_loop, get_current; Id));
                let global = darwin::call_as_darwin!(objc::msg_send!(ns_loop, objc::sel::get("mainRunLoop"); Id));
                assert_ne!(worker, global);
                assert_eq!(worker, darwin::call_as_darwin!(objc::msg_send!(ns_loop, get_current; Id)));
                assert_eq!(darwin::call_as_darwin!(objc::msg_send!(worker, get_loop; Id)), Arc::as_ptr(&current) as Id);
                assert_eq!(darwin::call_as_darwin!(objc::msg_send!(global, get_loop; Id)), Arc::as_ptr(&main) as Id);
                darwin::call_as_darwin!(objc::msg_send!(connection.id(), schedule, global => Id, mode.id() => Id; ()));
                darwin::call_as_darwin!(objc::msg_send!(connection.id(), objc::sel::get("start"); ()));
                assert!(!main.is_empty(mode_name));
                darwin::call_as_darwin!(objc::msg_send!(connection.id(), unschedule, global => Id, mode.id() => Id; ()));
                assert!(main.is_empty(mode_name));
                darwin::call_as_darwin!(objc::msg_send!(connection.id(), schedule, worker => Id, mode.id() => Id; ()));
                let deadline = darwin::call_as_darwin!(objc::msg_send!(date, objc::sel::get("dateWithTimeIntervalSinceNow:"), 5.0 => f64; Id));
                let ran = darwin::call_as_darwin!(objc::msg_send!(worker, objc::sel::get("runMode:beforeDate:"), mode.id() => Id, deadline => Id; u8));
                assert_ne!(ran, 0);
            }
            server.join().unwrap();
            assert!(current.is_empty(mode_name));
            assert_eq!(objc::arc::retain_count(connection.id()), 1);
            assert_eq!(Arc::strong_count(&log), 1);
            let guard = log.lock().unwrap();
            assert_eq!(guard.thread, Some(std::thread::current().id()));
            assert_eq!(guard.events, ["response", "data", "finish"]);
            drop(guard);
            objc::arc::pool_pop(pool);
        }).join().unwrap();
    }

    /// A `BeforeSources` observer that unschedules the connection from its current
    /// loop and reschedules it onto another once the response is pending. The loop
    /// that snapshotted the source before the observer ran must not fire it: the
    /// response now belongs to the loop it was moved onto.
    struct RescheduleContext {
        connection: Id,
        loop_b: Id,
        mode: Id,
        done: AtomicBool,
    }

    unsafe extern "C" fn reschedule_on_before_sources(
        _observer: CFTypeRef,
        _activity: u32,
        info: *mut std::ffi::c_void,
    ) {
        // SAFETY: the observer's info is the `RescheduleContext` the test keeps.
        let ctx = unsafe { &*(info as *const RescheduleContext) };
        // SAFETY: a connection this test made.
        let Some(state) = (unsafe { connection_state(ctx.connection) }) else {
            return;
        };
        let pending = {
            let inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
            inner.pending.is_some()
        };
        // Move only once, and only after the response arrived but before any loop
        // has fired the source that carries it.
        if !pending || ctx.done.swap(true, Ordering::AcqRel) {
            return;
        }
        // SAFETY: live method arguments; a null loop means the running one (A).
        unsafe {
            unschedule_from_run_loop(
                ctx.connection,
                objc::sel::get("unscheduleFromRunLoop:forMode:"),
                std::ptr::null_mut(),
                ctx.mode,
            );
            schedule_in_run_loop(
                ctx.connection,
                objc::sel::get("scheduleInRunLoop:forMode:"),
                ctx.loop_b,
                ctx.mode,
            );
        }
    }

    #[test]
    fn url_connection_reschedule_from_before_sources_delivers_only_on_new_loop() {
        use std::time::{Duration, Instant};

        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let (url, server) = spawn_hello_server();
        let (connection, log) = test_connection(url);

        let mode_name = "RosemaryRescheduleConnectionMode";
        let mode = OwnedObject(crate::string::from_str(mode_name) as usize);

        // A loop distinct from the one the connection starts on, reached through an
        // `NSRunLoop` object so `-scheduleInRunLoop:forMode:` can resolve it.
        let loop_b = {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::spawn(move || {
                let _darwin = darwin::tls::DarwinThread::enter();
                let pool = objc::arc::pool_push();
                tx.send(runloop::current()).unwrap();
                objc::arc::pool_pop(pool);
            });
            rx.recv().unwrap()
        };
        let ns_run_loop = objc::class::lookup(c"NSRunLoop").unwrap();
        let loop_b_object =
            OwnedObject(crate::boxed::make(ns_run_loop, Arc::clone(&loop_b)) as usize);
        assert!(!loop_b_object.id().is_null());

        // Start the connection on this thread's loop (A), in `mode`.
        let loop_a = runloop::current();
        unsafe {
            schedule_in_run_loop(
                connection.id(),
                objc::sel::get("scheduleInRunLoop:forMode:"),
                std::ptr::null_mut(),
                mode.id(),
            );
        }

        let ctx = Box::new(RescheduleContext {
            connection: connection.id(),
            loop_b: loop_b_object.id(),
            mode: mode.id(),
            done: AtomicBool::new(false),
        });
        let observer = corefoundation::runloop::new_observer(
            corefoundation::runloop::activity::BEFORE_SOURCES,
            true,
            0,
            Some(reschedule_on_before_sources),
            ctx.as_ref() as *const RescheduleContext as usize,
        );
        loop_a.add_observer(&observer, mode_name);

        start_connection(connection.id());
        // The response arrives (pending) but no loop has fired the source yet.
        let old_source = pending_source(connection.id());
        server.join().unwrap();

        // Pumping A must not deliver: the observer moved the connection to B, so
        // the source A snapshotted is stale and can only be inert.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ctx.done.load(Ordering::Acquire) {
            assert!(Instant::now() < deadline, "the observer never rescheduled");
            loop_a.run_in_mode(mode_name, 0.01, true);
        }
        {
            let guard = log.lock().unwrap_or_else(|e| e.into_inner());
            assert!(
                guard.events.is_empty(),
                "loop A delivered: {:?}",
                guard.events
            );
        }
        assert!(!old_source.is_valid(), "the old source was not invalidated");
        assert!(
            !loop_a.contains_source(&old_source, mode_name),
            "the old source was not detached from A"
        );

        // B holds the fresh source, already signalled with the pending response,
        // so pumping it delivers everything there.
        let deadline_b = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline_b {
            loop_b.run_in_mode(mode_name, 0.05, true);
            let guard = log.lock().unwrap_or_else(|e| e.into_inner());
            if guard.events.contains(&"finish") || guard.failed {
                break;
            }
        }
        loop_a.remove_observer(&observer, mode_name);
        observer.invalidate();

        let guard = log.lock().unwrap_or_else(|e| e.into_inner());
        assert_eq!(guard.events, ["response", "data", "finish"]);
        assert_eq!(guard.status, 200);
        assert_eq!(guard.data, b"hello");
        drop(guard);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn url_connection_send_asynchronous_request_passes_response_data_error_order() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let (url, server) = spawn_hello_server();
        let req = make(request_class(), Mutex::new(Request::new(url, 5.0)));

        #[derive(Default)]
        struct AsyncOutcome {
            done: bool,
            disposed: bool,
            is_response: bool,
            status: i64,
            bytes: Vec<u8>,
            error_is_null: bool,
        }

        #[repr(C)]
        struct TestAsyncBlock {
            isa: *const std::ffi::c_void,
            flags: i32,
            reserved: i32,
            invoke: unsafe extern "C" fn(*const TestAsyncBlock, Id, Id, Id),
            descriptor: &'static TestDescriptor,
            outcome: *const Outcome,
        }

        type Outcome = (Mutex<AsyncOutcome>, std::sync::Condvar);

        #[repr(C)]
        struct TestDescriptor {
            reserved: usize,
            size: usize,
            copy: unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_void),
            dispose: unsafe extern "C" fn(*mut std::ffi::c_void),
        }

        unsafe extern "C" fn copy_outcome(_: *mut std::ffi::c_void, src: *const std::ffi::c_void) {
            // The heap copy owns its capture independently of the test frame.
            unsafe { Arc::increment_strong_count((*src.cast::<TestAsyncBlock>()).outcome) };
        }

        unsafe extern "C" fn dispose_outcome(ptr: *mut std::ffi::c_void) {
            let shared = unsafe { Arc::from_raw((*ptr.cast::<TestAsyncBlock>()).outcome) };
            let (lock, ready) = &*shared;
            lock.lock().unwrap_or_else(|e| e.into_inner()).disposed = true;
            ready.notify_all();
        }

        static ASYNC_DESCRIPTOR: TestDescriptor = TestDescriptor {
            reserved: 0,
            size: size_of::<TestAsyncBlock>(),
            copy: copy_outcome,
            dispose: dispose_outcome,
        };

        unsafe extern "C" fn record_outcome(
            block: *const TestAsyncBlock,
            response: Id,
            data: Id,
            error: Id,
        ) {
            let response_base = objc::class::lookup(c"NSURLResponse").expect("NSURLResponse");
            let is_response =
                unsafe { corefoundation::base::is_kind_of(response as CFTypeRef, response_base) };
            let status = if is_response {
                unsafe { status_code(response, objc::sel::get("statusCode")) }
            } else {
                0
            };
            let bytes = unsafe { corefoundation::collections::data(data as CFTypeRef) }
                .cloned()
                .unwrap_or_default();
            let (lock, ready) = unsafe { &*(*block).outcome };
            let mut outcome = lock.lock().unwrap_or_else(|e| e.into_inner());
            outcome.done = true;
            outcome.is_response = is_response;
            outcome.status = status;
            outcome.bytes = bytes;
            outcome.error_is_null = error.is_null();
            ready.notify_all();
        }

        let isa = objc::class::lookup(c"__NSStackBlock__")
            .map(|class| objc::class::ptr(class) as *const std::ffi::c_void)
            .expect("registered by objc::block");
        const HAS_COPY_DISPOSE: i32 = 1 << 25;
        let shared = Arc::new(Outcome::default());
        let block = TestAsyncBlock {
            isa,
            flags: HAS_COPY_DISPOSE,
            reserved: 0,
            invoke: record_outcome,
            descriptor: &ASYNC_DESCRIPTOR,
            outcome: Arc::into_raw(Arc::clone(&shared)),
        };

        unsafe {
            send_asynchronous_request(
                std::ptr::null_mut(),
                objc::sel::get("sendAsynchronousRequest:queue:completionHandler:"),
                req,
                std::ptr::null_mut(),
                &block as *const TestAsyncBlock as Id,
            );
            // The stack capture is no longer needed after synchronous _Block_copy.
            drop(Arc::from_raw(block.outcome));
        }

        let (lock, ready) = &*shared;
        let mut outcome = lock.lock().unwrap_or_else(|e| e.into_inner());
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !outcome.done || !outcome.disposed {
            let remaining = deadline.saturating_duration_since(std::time::Instant::now());
            assert!(
                !remaining.is_zero(),
                "timed out waiting for async completion"
            );
            let (next, _) = ready
                .wait_timeout(outcome, remaining)
                .unwrap_or_else(|e| e.into_inner());
            outcome = next;
        }
        assert!(outcome.is_response, "first argument must be NSURLResponse");
        assert_eq!(outcome.status, 200);
        assert_eq!(outcome.bytes, b"hello");
        assert!(outcome.error_is_null, "expected nil error");
        drop(outcome);
        let _ = server.join();
        objc::arc::release(req);
        objc::arc::pool_pop(pool);
    }
}
