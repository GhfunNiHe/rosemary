//! SecureTransport client contexts backed by rustls.
#![allow(non_snake_case)]

use std::ffi::{c_char, c_void};
use std::io::{self, Read, Write};
use std::sync::{Arc, Mutex};

use corefoundation::base::{self, CFTypeRef};
use objc::class::Class;
use objc::object::Id;
use rustls::SupportedProtocolVersion;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::{ClientConfig, ClientConnection, RootCertStore};
use rustls_pki_types::{CertificateDer, ServerName, UnixTime};

use crate::trust;

type OSStatus = i32;
pub type SSLContextRef = CFTypeRef;
pub type SSLConnectionRef = *mut c_void;
pub type SSLProtocolSide = i32;
pub type SSLConnectionType = i32;
pub type SSLProtocol = i32;
pub type SSLSessionOption = i32;
pub type SSLSessionState = i32;
pub type SSLCipherSuite = u32;
pub type SSLReadFunc = unsafe extern "C" fn(SSLConnectionRef, *mut u8, *mut usize) -> OSStatus;
pub type SSLWriteFunc = unsafe extern "C" fn(SSLConnectionRef, *const u8, *mut usize) -> OSStatus;

pub const K_SSL_SERVER_SIDE: SSLProtocolSide = 0;
pub const K_SSL_CLIENT_SIDE: SSLProtocolSide = 1;
pub const K_SSL_STREAM_TYPE: SSLConnectionType = 0;
pub const K_SSL_DATAGRAM_TYPE: SSLConnectionType = 1;
pub const K_SSL_PROTOCOL_UNKNOWN: SSLProtocol = 0;
pub const K_TLS_PROTOCOL_1: SSLProtocol = 4;
pub const K_TLS_PROTOCOL_11: SSLProtocol = 7;
pub const K_TLS_PROTOCOL_12: SSLProtocol = 8;
pub const K_TLS_PROTOCOL_13: SSLProtocol = 10;
pub const K_TLS_PROTOCOL_MAX_SUPPORTED: SSLProtocol = 9999;
pub const K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH: SSLSessionOption = 0;
pub const K_SSL_SESSION_OPTION_BREAK_ON_CERT_REQUESTED: SSLSessionOption = 1;
pub const K_SSL_SESSION_OPTION_BREAK_ON_CLIENT_AUTH: SSLSessionOption = 2;
pub const K_SSL_SESSION_OPTION_FALSE_START: SSLSessionOption = 3;
pub const K_SSL_SESSION_OPTION_SEND_ONE_BYTE_RECORD: SSLSessionOption = 4;

const NO_ERR: OSStatus = 0;
const ERR_SEC_UNIMPLEMENTED: OSStatus = -4;
const ERR_SEC_PARAM: OSStatus = -50;
const ERR_SSL_PROTOCOL: OSStatus = -9800;
const ERR_SSL_NEGOTIATION: OSStatus = -9801;
const ERR_SSL_WOULD_BLOCK: OSStatus = -9803;
const ERR_SSL_CLOSED_GRACEFUL: OSStatus = -9805;
const ERR_SSL_CLOSED_ABORT: OSStatus = -9806;
const ERR_SSL_X_CERT_CHAIN_INVALID: OSStatus = -9807;
// Apple's exact errSSLBadConfiguration (-9809 is errSSLCrypto).
const ERR_SSL_BAD_CONFIGURATION: OSStatus = -9848;
const ERR_SSL_INTERNAL: OSStatus = -9810;
const ERR_SSL_SERVER_AUTH_COMPLETED: OSStatus = -9841;
const ERR_SSL_HOST_NAME_MISMATCH: OSStatus = -9843;

const SESSION_STATE_IDLE: SSLSessionState = 0;
const SESSION_STATE_HANDSHAKE: SSLSessionState = 1;
const SESSION_STATE_OPEN: SSLSessionState = 2;
const SESSION_STATE_CLOSED: SSLSessionState = 3;
const SESSION_STATE_ABORTED: SSLSessionState = 4;

#[derive(Debug)]
struct CallbackError(OSStatus);
impl std::fmt::Display for CallbackError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SecureTransport callback status {}", self.0)
    }
}
impl std::error::Error for CallbackError {}

type PeerChain = Arc<Mutex<Vec<Vec<u8>>>>;

#[derive(Clone, Default)]
struct CallbackIo {
    read_func: Option<SSLReadFunc>,
    write_func: Option<SSLWriteFunc>,
    connection: SSLConnectionRef,
    pause_on_chain: Option<PeerChain>,
    read_blocked: bool,
    write_blocked: bool,
}

impl CallbackIo {
    fn auth_pending(&self) -> bool {
        self.pause_on_chain
            .as_ref()
            .is_some_and(|chain| !chain.lock().unwrap_or_else(|e| e.into_inner()).is_empty())
    }
}

impl Read for CallbackIo {
    fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        if self.read_blocked || self.auth_pending() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let Some(func) = self.read_func else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                CallbackError(ERR_SEC_PARAM),
            ));
        };
        let mut len = data.len();
        let status =
            unsafe { darwin::call_as_darwin!(func(self.connection, data.as_mut_ptr(), &mut len)) };
        if len > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                CallbackError(ERR_SEC_PARAM),
            ));
        }
        // Deliver partial transfers, but do not retry a blocked callback in this call.
        self.read_blocked = status == ERR_SSL_WOULD_BLOCK;
        if len != 0 && matches!(status, NO_ERR | ERR_SSL_WOULD_BLOCK) {
            return Ok(len);
        }
        match status {
            // Transport EOF without close_notify is fatal, never a silent Ok(0).
            NO_ERR => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                CallbackError(ERR_SSL_CLOSED_ABORT),
            )),
            ERR_SSL_WOULD_BLOCK => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                CallbackError(status),
            )),
            ERR_SSL_CLOSED_GRACEFUL => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                CallbackError(status),
            )),
            other => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                CallbackError(other),
            )),
        }
    }
}
impl Write for CallbackIo {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        if data.is_empty() {
            return Ok(0);
        }
        // Do not send the client's Finished until the guest accepts the chain.
        if self.write_blocked || self.auth_pending() {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let Some(func) = self.write_func else {
            return Err(io::Error::new(
                io::ErrorKind::NotConnected,
                CallbackError(ERR_SEC_PARAM),
            ));
        };
        let mut len = data.len();
        let status =
            unsafe { darwin::call_as_darwin!(func(self.connection, data.as_ptr(), &mut len)) };
        if len > data.len() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                CallbackError(ERR_SEC_PARAM),
            ));
        }
        self.write_blocked = status == ERR_SSL_WOULD_BLOCK;
        if len != 0 && matches!(status, NO_ERR | ERR_SSL_WOULD_BLOCK) {
            return Ok(len);
        }
        match status {
            NO_ERR => Ok(0),
            ERR_SSL_WOULD_BLOCK => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                CallbackError(status),
            )),
            ERR_SSL_CLOSED_GRACEFUL => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                CallbackError(status),
            )),
            other => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                CallbackError(other),
            )),
        }
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[derive(Clone)]
struct CapturingVerifier {
    chain: PeerChain,
    inner: Option<Arc<rustls::client::WebPkiServerVerifier>>,
    algorithms: rustls::crypto::WebPkiSupportedAlgorithms,
}
impl std::fmt::Debug for CapturingVerifier {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CapturingVerifier").finish()
    }
}
impl ServerCertVerifier for CapturingVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        // Save the presented identity even when normal validation rejects it.
        {
            let mut chain = self.chain.lock().unwrap_or_else(|e| e.into_inner());
            chain.clear();
            chain.push(end_entity.as_ref().to_vec());
            chain.extend(intermediates.iter().map(|c| c.as_ref().to_vec()));
        }
        match &self.inner {
            Some(inner) => {
                inner.verify_server_cert(end_entity, intermediates, server_name, ocsp, now)
            }
            None => Ok(ServerCertVerified::assertion()),
        }
    }
    fn verify_tls12_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(msg, cert, sig, &self.algorithms)
    }
    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        cert: &CertificateDer<'_>,
        sig: &rustls::DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(msg, cert, sig, &self.algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::aws_lc_rs::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

struct FrozenConfig {
    server_name: ServerName<'static>,
    break_on_server_auth: bool,
    min_version: SSLProtocol,
    max_version: SSLProtocol,
    enabled_ciphers: Option<Vec<u16>>,
    // Test-only anchors for end-to-end normal-mode validation.
    #[cfg(test)]
    extra_roots: Vec<CertificateDer<'static>>,
}

enum ConnectionSlot {
    Idle,
    Ready(Box<ClientConnection>),
    InFlight,
    Closed,
    Aborted,
}

struct SSLState {
    io: CallbackIo,
    connection: ConnectionSlot,
    domain: Option<ServerName<'static>>,
    min_version: SSLProtocol,
    max_version: SSLProtocol,
    enabled_ciphers: Option<Vec<u16>>,
    break_on_server_auth: bool,
    frozen: Option<FrozenConfig>,
    break_reported: bool,
    close_sent: bool,
    state: SSLSessionState,
    peer_chain: PeerChain,
    negotiated_cipher: Option<SSLCipherSuite>,
    negotiated_protocol: Option<SSLProtocol>,
    buffered_plaintext: usize,
    #[cfg(test)]
    extra_roots: Vec<CertificateDer<'static>>,
}

struct RetainedContext(CFTypeRef);

impl Drop for RetainedContext {
    fn drop(&mut self) {
        unsafe { corefoundation::api::CFRelease(self.0) };
    }
}

fn valid_count<T>(count: usize) -> bool {
    count
        .checked_mul(size_of::<T>())
        .is_some_and(|n| n <= isize::MAX as usize)
}

unsafe fn configure(ctx: SSLContextRef, set: impl FnOnce(&mut SSLState) -> OSStatus) -> OSStatus {
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    let mut state = mutex.lock().unwrap_or_else(|e| e.into_inner());
    if state.state != SESSION_STATE_IDLE {
        return ERR_SSL_BAD_CONFIGURATION;
    }
    set(&mut state)
}
#[repr(C)]
struct Body {
    isa: *const Class,
    payload: *mut Mutex<SSLState>,
}
fn class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let p = *CLASS.get_or_init(|| {
        let c = base::register(c"__R3SSLContext", None, size_of::<Body>(), true);
        c.replace_method(
            objc::sel::get("dealloc"),
            dealloc as *const c_void,
            c"v16@0:8",
        );
        objc::class::ptr(c) as usize
    });
    unsafe { objc::class::from_ptr(p as *const Class).expect("SSL class") }
}
unsafe extern "C" fn dealloc(receiver: Id, _sel: objc::sel::Sel) {
    unsafe {
        drop(Box::from_raw((receiver as *mut Body).read().payload));
        objc::arc::finalize(receiver);
    }
}
unsafe fn state<'a>(ctx: SSLContextRef) -> Option<&'a Mutex<SSLState>> {
    if ctx.is_null() || !unsafe { base::is_kind_of(ctx, class()) } {
        return None;
    }
    Some(unsafe { &*(*(ctx as *const Body)).payload })
}
fn make_context(state: SSLState) -> SSLContextRef {
    let body = unsafe { base::allocate::<Body>(class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    unsafe {
        (*body).payload = Box::into_raw(Box::new(Mutex::new(state)));
    }
    body as CFTypeRef
}
fn protocol_versions(
    min: SSLProtocol,
    max: SSLProtocol,
) -> Option<Vec<&'static SupportedProtocolVersion>> {
    let min = match min {
        K_SSL_PROTOCOL_UNKNOWN | K_TLS_PROTOCOL_1 | K_TLS_PROTOCOL_11 | K_TLS_PROTOCOL_12 => {
            K_TLS_PROTOCOL_12
        }
        K_TLS_PROTOCOL_13 | K_TLS_PROTOCOL_MAX_SUPPORTED => K_TLS_PROTOCOL_13,
        _ => return None,
    };
    let max = match max {
        K_TLS_PROTOCOL_12 => K_TLS_PROTOCOL_12,
        K_TLS_PROTOCOL_13 | K_TLS_PROTOCOL_MAX_SUPPORTED => K_TLS_PROTOCOL_13,
        _ => return None,
    };
    let mut out = Vec::new();
    if min <= K_TLS_PROTOCOL_12 && max >= K_TLS_PROTOCOL_12 {
        out.push(&rustls::version::TLS12);
    }
    if min <= K_TLS_PROTOCOL_13 && max >= K_TLS_PROTOCOL_13 {
        out.push(&rustls::version::TLS13);
    }
    (!out.is_empty()).then_some(out)
}
fn callback_status(e: &io::Error) -> OSStatus {
    use rustls::CertificateError::{NotValidForName, NotValidForNameContext};
    if let Some(inner) = e.get_ref() {
        if let Some(cb) = inner.downcast_ref::<CallbackError>() {
            return cb.0;
        }
        if let Some(tls) = inner.downcast_ref::<rustls::Error>() {
            return match tls {
                rustls::Error::InvalidCertificate(
                    NotValidForName | NotValidForNameContext { .. },
                ) => ERR_SSL_HOST_NAME_MISMATCH,
                rustls::Error::InvalidCertificate(_) => ERR_SSL_X_CERT_CHAIN_INVALID,
                rustls::Error::PeerIncompatible(_) => ERR_SSL_NEGOTIATION,
                _ => ERR_SSL_PROTOCOL,
            };
        }
    }
    match e.kind() {
        io::ErrorKind::WouldBlock => ERR_SSL_WOULD_BLOCK,
        io::ErrorKind::UnexpectedEof => ERR_SSL_CLOSED_ABORT,
        _ => ERR_SSL_INTERNAL,
    }
}
fn copy_io(s: &SSLState) -> CallbackIo {
    let mut io = s.io.clone();
    io.read_blocked = false;
    io.write_blocked = false;
    io.pause_on_chain = (s
        .frozen
        .as_ref()
        .is_some_and(|cfg| cfg.break_on_server_auth)
        && !s.break_reported)
        .then(|| s.peer_chain.clone());
    io
}
fn update_negotiated(s: &mut SSLState, c: &mut ClientConnection) {
    s.buffered_plaintext = c
        .process_new_packets()
        .map(|io| io.plaintext_bytes_to_read())
        .unwrap_or(s.buffered_plaintext);
    s.negotiated_cipher = c
        .negotiated_cipher_suite()
        .map(|suite| u32::from(u16::from(suite.suite())));
    s.negotiated_protocol = match c.protocol_version() {
        Some(rustls::ProtocolVersion::TLSv1_2) => Some(K_TLS_PROTOCOL_12),
        Some(rustls::ProtocolVersion::TLSv1_3) => Some(K_TLS_PROTOCOL_13),
        _ => None,
    };
}
fn complete_connection(c: &mut ClientConnection, io: &mut CallbackIo) -> OSStatus {
    match c.complete_io(io) {
        Ok(_) => NO_ERR,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => ERR_SSL_WOULD_BLOCK,
        Err(e) => callback_status(&e),
    }
}

// A read that made no progress with no pending work means the peer vanished.
fn complete_read_io(c: &mut ClientConnection, io: &mut CallbackIo) -> OSStatus {
    match c.complete_io(io) {
        Ok((0, 0)) => ERR_SSL_CLOSED_ABORT,
        Ok(_) => NO_ERR,
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => ERR_SSL_WOULD_BLOCK,
        Err(e) => callback_status(&e),
    }
}
pub unsafe extern "C" fn SSLGetTypeID() -> usize {
    base::type_id(class())
}
pub unsafe extern "C" fn SSLCreateContext(
    _alloc: CFTypeRef,
    side: SSLProtocolSide,
    kind: SSLConnectionType,
) -> SSLContextRef {
    if side != K_SSL_CLIENT_SIDE || kind != K_SSL_STREAM_TYPE {
        return std::ptr::null();
    }
    let chain = Arc::new(Mutex::new(Vec::new()));
    make_context(SSLState {
        io: CallbackIo::default(),
        connection: ConnectionSlot::Idle,
        domain: None,
        min_version: K_TLS_PROTOCOL_12,
        max_version: K_TLS_PROTOCOL_MAX_SUPPORTED,
        break_on_server_auth: false,
        frozen: None,
        close_sent: false,
        break_reported: false,
        state: SESSION_STATE_IDLE,
        peer_chain: chain,
        negotiated_cipher: None,
        negotiated_protocol: None,
        enabled_ciphers: None,
        buffered_plaintext: 0,
        #[cfg(test)]
        extra_roots: Vec::new(),
    })
}
pub unsafe extern "C" fn SSLSetIOFuncs(
    ctx: SSLContextRef,
    read: Option<SSLReadFunc>,
    write: Option<SSLWriteFunc>,
) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            if read.is_none() || write.is_none() {
                return ERR_SEC_PARAM;
            }
            s.io.read_func = read;
            s.io.write_func = write;
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLSetConnection(
    ctx: SSLContextRef,
    connection: SSLConnectionRef,
) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            s.io.connection = connection;
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLSetPeerDomainName(
    ctx: SSLContextRef,
    name: *const c_char,
    len: usize,
) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            if name.is_null() || !valid_count::<u8>(len) {
                return ERR_SEC_PARAM;
            }
            let bytes = std::slice::from_raw_parts(name.cast::<u8>(), len);
            let Ok(domain) = std::str::from_utf8(bytes) else {
                return ERR_SEC_PARAM;
            };
            let Ok(name) = ServerName::try_from(domain) else {
                return ERR_SEC_PARAM;
            };
            s.domain = Some(name.to_owned());
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLSetPeerID(
    ctx: SSLContextRef,
    id: *const c_void,
    len: usize,
) -> OSStatus {
    unsafe {
        configure(ctx, |_| {
            if (len != 0 && id.is_null()) || !valid_count::<u8>(len) {
                return ERR_SEC_PARAM;
            }
            if len == 0 {
                // Clearing (or never setting) the peer ID is a no-op.
                return NO_ERR;
            }
            // FIXME (ACCURACY): session resumption by peer ID is not implemented,
            // so reject valid non-empty IDs instead of silently storing them.
            ERR_SEC_UNIMPLEMENTED
        })
    }
}
pub unsafe extern "C" fn SSLSetProtocolVersionMin(ctx: SSLContextRef, v: SSLProtocol) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            if protocol_versions(v, s.max_version).is_none() {
                return ERR_SSL_BAD_CONFIGURATION;
            }
            s.min_version = v;
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLSetProtocolVersionMax(ctx: SSLContextRef, v: SSLProtocol) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            if protocol_versions(s.min_version, v).is_none() {
                return ERR_SSL_BAD_CONFIGURATION;
            }
            s.max_version = v;
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLSetSessionOption(
    ctx: SSLContextRef,
    option: SSLSessionOption,
    value: u8,
) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            if option != K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH {
                return ERR_SEC_UNIMPLEMENTED;
            }
            s.break_on_server_auth = value != 0;
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLGetNumberSupportedCiphers(
    ctx: SSLContextRef,
    n: *mut usize,
) -> OSStatus {
    if n.is_null() || unsafe { state(ctx) }.is_none() {
        return ERR_SEC_PARAM;
    }
    unsafe { n.write(rustls::crypto::aws_lc_rs::ALL_CIPHER_SUITES.len()) };
    NO_ERR
}
pub unsafe extern "C" fn SSLGetSupportedCiphers(
    ctx: SSLContextRef,
    out: *mut SSLCipherSuite,
    n: *mut usize,
) -> OSStatus {
    if n.is_null() || unsafe { state(ctx) }.is_none() {
        return ERR_SEC_PARAM;
    }
    let capacity = unsafe { n.read() };
    let ciphers = rustls::crypto::aws_lc_rs::ALL_CIPHER_SUITES;
    if capacity < ciphers.len() {
        unsafe { n.write(ciphers.len()) };
        return ERR_SEC_PARAM;
    }
    if out.is_null() || !out.is_aligned() || !valid_count::<SSLCipherSuite>(capacity) {
        return ERR_SEC_PARAM;
    }
    for (i, c) in ciphers.iter().enumerate() {
        unsafe { out.add(i).write(u32::from(u16::from(c.suite()))) }
    }
    unsafe { n.write(ciphers.len()) };
    NO_ERR
}
pub unsafe extern "C" fn SSLSetEnabledCiphers(
    ctx: SSLContextRef,
    ciphers: *const SSLCipherSuite,
    count: usize,
) -> OSStatus {
    unsafe {
        configure(ctx, |s| {
            if count == 0
                || ciphers.is_null()
                || !ciphers.is_aligned()
                || !valid_count::<SSLCipherSuite>(count)
            {
                return ERR_SEC_PARAM;
            }
            let known = rustls::crypto::aws_lc_rs::ALL_CIPHER_SUITES;
            let mut ids = Vec::new();
            for &id in std::slice::from_raw_parts(ciphers, count) {
                let Ok(id) = u16::try_from(id) else {
                    return ERR_SEC_PARAM;
                };
                if !known.iter().any(|c| u16::from(c.suite()) == id) {
                    return ERR_SEC_PARAM;
                }
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
            s.enabled_ciphers = Some(ids);
            NO_ERR
        })
    }
}
pub unsafe extern "C" fn SSLSetCertificate(ctx: SSLContextRef, certs: CFTypeRef) -> OSStatus {
    unsafe {
        configure(ctx, |_| {
            if certs.is_null() {
                NO_ERR
            } else {
                ERR_SEC_UNIMPLEMENTED
            }
        })
    }
}
fn build_connection(s: &FrozenConfig, chain: PeerChain) -> Result<ClientConnection, OSStatus> {
    let versions =
        protocol_versions(s.min_version, s.max_version).ok_or(ERR_SSL_BAD_CONFIGURATION)?;
    let mut roots = RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for der in prefix::keychain::host_anchors() {
        let _ = roots.add(CertificateDer::from(der.as_slice()));
    }
    #[cfg(test)]
    for der in &s.extra_roots {
        let _ = roots.add(der.clone());
    }
    let mut provider = rustls::crypto::aws_lc_rs::default_provider();
    if let Some(enabled) = &s.enabled_ciphers {
        provider.cipher_suites = enabled
            .iter()
            .filter_map(|id| {
                rustls::crypto::aws_lc_rs::ALL_CIPHER_SUITES
                    .iter()
                    .find(|suite| u16::from(suite.suite()) == *id)
                    .copied()
            })
            .collect();
    }
    if provider.cipher_suites.is_empty() {
        return Err(ERR_SSL_BAD_CONFIGURATION);
    }
    let provider = Arc::new(provider);
    let verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots.clone()),
        provider.clone(),
    )
    .build()
    .map_err(|_| ERR_SSL_INTERNAL)?;
    let break_on_auth = s.break_on_server_auth;
    let algorithms = provider.signature_verification_algorithms;
    let mut cfg = ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&versions)
        .map_err(|_| ERR_SSL_BAD_CONFIGURATION)?
        .with_root_certificates(roots)
        .with_no_client_auth();
    cfg.dangerous()
        .set_certificate_verifier(Arc::new(CapturingVerifier {
            chain,
            inner: (!break_on_auth).then_some(verifier),
            algorithms,
        }));
    ClientConnection::new(Arc::new(cfg), s.server_name.clone()).map_err(|_| ERR_SSL_INTERNAL)
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Handshake,
    Read,
    Write,
    Close,
}

// A callback can release the last external reference. Keep the payload alive until
// after the final lock guard drops, including on early returns.
unsafe fn with_connection(
    ctx: SSLContextRef,
    op: Operation,
    run: impl FnOnce(&mut ClientConnection, &mut CallbackIo, &Mutex<SSLState>) -> OSStatus,
) -> OSStatus {
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    let _retain = RetainedContext(unsafe { corefoundation::api::CFRetain(ctx) });
    let (mut connection, mut io) = {
        let mut s = mutex.lock().unwrap_or_else(|e| e.into_inner());
        match s.connection {
            ConnectionSlot::InFlight => return ERR_SSL_INTERNAL,
            ConnectionSlot::Closed => {
                return if op == Operation::Close {
                    NO_ERR
                } else {
                    ERR_SSL_CLOSED_GRACEFUL
                };
            }
            ConnectionSlot::Aborted => return ERR_SSL_CLOSED_ABORT,
            ConnectionSlot::Idle if op == Operation::Handshake => {
                let Some(server_name) = s.domain.clone() else {
                    return ERR_SEC_PARAM;
                };
                if s.io.read_func.is_none() || s.io.write_func.is_none() {
                    return ERR_SEC_PARAM;
                }
                let cfg = FrozenConfig {
                    server_name,
                    break_on_server_auth: s.break_on_server_auth,
                    min_version: s.min_version,
                    max_version: s.max_version,
                    enabled_ciphers: s.enabled_ciphers.clone(),
                    #[cfg(test)]
                    extra_roots: s.extra_roots.clone(),
                };
                let connection = match build_connection(&cfg, s.peer_chain.clone()) {
                    Ok(c) => c,
                    Err(status) => return status,
                };
                s.frozen = Some(cfg);
                s.connection = ConnectionSlot::Ready(Box::new(connection));
                s.state = SESSION_STATE_HANDSHAKE;
            }
            ConnectionSlot::Idle | ConnectionSlot::Ready(_)
                if op == Operation::Close && s.state != SESSION_STATE_OPEN =>
            {
                // Do not flush a pending Finished if the guest rejected the chain.
                s.connection = ConnectionSlot::Closed;
                s.state = SESSION_STATE_CLOSED;
                return NO_ERR;
            }
            ConnectionSlot::Idle => return ERR_SEC_PARAM,
            ConnectionSlot::Ready(_) if s.close_sent && op != Operation::Close => {
                return ERR_SSL_BAD_CONFIGURATION;
            }
            ConnectionSlot::Ready(_)
                if op == Operation::Handshake && s.state == SESSION_STATE_OPEN =>
            {
                return NO_ERR;
            }
            ConnectionSlot::Ready(_)
                if op != Operation::Handshake && s.state != SESSION_STATE_OPEN =>
            {
                return ERR_SEC_PARAM;
            }
            ConnectionSlot::Ready(_) => {}
        }
        let ConnectionSlot::Ready(mut connection) =
            std::mem::replace(&mut s.connection, ConnectionSlot::InFlight)
        else {
            unreachable!()
        };
        if op == Operation::Close && !s.close_sent {
            connection.send_close_notify();
            s.close_sent = true;
        }
        (connection, copy_io(&s))
    };
    let mut status = run(&mut connection, &mut io, mutex);
    let mut s = mutex.lock().unwrap_or_else(|e| e.into_inner());
    update_negotiated(&mut s, &mut connection);
    if status == ERR_SSL_CLOSED_GRACEFUL || (op == Operation::Close && status == NO_ERR) {
        s.connection = ConnectionSlot::Closed;
        s.state = SESSION_STATE_CLOSED;
        s.buffered_plaintext = 0;
    } else if !matches!(status, NO_ERR | ERR_SSL_WOULD_BLOCK) {
        s.connection = ConnectionSlot::Aborted;
        s.state = SESSION_STATE_ABORTED;
        s.buffered_plaintext = 0;
    } else {
        if op == Operation::Handshake {
            if io.auth_pending() {
                s.break_reported = true;
                status = ERR_SSL_SERVER_AUTH_COMPLETED;
            } else if connection.is_handshaking() || connection.wants_write() {
                status = ERR_SSL_WOULD_BLOCK;
            } else {
                s.state = SESSION_STATE_OPEN;
                status = NO_ERR;
            }
        }
        s.connection = ConnectionSlot::Ready(connection);
    }
    status
}

pub unsafe extern "C" fn SSLHandshake(ctx: SSLContextRef) -> OSStatus {
    unsafe {
        with_connection(ctx, Operation::Handshake, |c, io, _| {
            complete_connection(c, io)
        })
    }
}
pub unsafe extern "C" fn SSLRead(
    ctx: SSLContextRef,
    data: *mut c_void,
    len: usize,
    processed: *mut usize,
) -> OSStatus {
    if processed.is_null() {
        return ERR_SEC_PARAM;
    }
    unsafe { processed.write(0) };
    if (data.is_null() && len != 0) || !valid_count::<u8>(len) {
        return ERR_SEC_PARAM;
    }
    let mut actual = 0;
    let status = unsafe {
        with_connection(ctx, Operation::Read, |connection, io, mutex| {
            const TLS_RECORD_SIZE: usize = 16 * 1024;
            let mut scratch = [0u8; TLS_RECORD_SIZE];
            while actual < len {
                let chunk = (len - actual).min(scratch.len());
                match connection.reader().read(&mut scratch[..chunk]) {
                    Ok(0) => return ERR_SSL_CLOSED_GRACEFUL,
                    Ok(n) => {
                        std::ptr::copy_nonoverlapping(
                            scratch.as_ptr(),
                            data.cast::<u8>().add(actual),
                            n,
                        );
                        actual += n;
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        // The reader drained the cache before the next guest callback.
                        mutex
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .buffered_plaintext = 0;
                        let status = complete_read_io(connection, io);
                        if status != NO_ERR {
                            return status;
                        }
                    }
                    Err(e) => return callback_status(&e),
                }
            }
            NO_ERR
        })
    };
    unsafe { processed.write(actual) };
    status
}
pub unsafe extern "C" fn SSLWrite(
    ctx: SSLContextRef,
    data: *const c_void,
    len: usize,
    processed: *mut usize,
) -> OSStatus {
    if processed.is_null() {
        return ERR_SEC_PARAM;
    }
    unsafe { processed.write(0) };
    if (data.is_null() && len != 0) || !valid_count::<u8>(len) {
        return ERR_SEC_PARAM;
    }
    let mut written = 0;
    let status = unsafe {
        with_connection(ctx, Operation::Write, |connection, io, _| {
            loop {
                let status = flush_pending(connection, io);
                if status != NO_ERR || written == len {
                    return status;
                }
                // Borrow the input only while rustls copies it, never during a callback.
                let bytes =
                    std::slice::from_raw_parts(data.cast::<u8>().add(written), len - written);
                match connection.writer().write(bytes) {
                    Ok(0) => return ERR_SSL_WOULD_BLOCK,
                    Ok(n) => written += n,
                    Err(e) => return callback_status(&e),
                }
            }
        })
    };
    unsafe { processed.write(written) };
    status
}

fn flush_pending(connection: &mut ClientConnection, io: &mut CallbackIo) -> OSStatus {
    // A blocked write must not turn into a blocking read on the guest transport.
    io.read_blocked = true;
    while connection.wants_write() {
        if io.write_blocked {
            return ERR_SSL_WOULD_BLOCK;
        }
        match connection.complete_io(io) {
            Ok((_, 0)) if connection.wants_write() => return ERR_SSL_WOULD_BLOCK,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::WouldBlock && !connection.wants_write() => break,
            Err(e) => return callback_status(&e),
        }
    }
    NO_ERR
}

pub unsafe extern "C" fn SSLClose(ctx: SSLContextRef) -> OSStatus {
    unsafe { with_connection(ctx, Operation::Close, |c, io, _| flush_pending(c, io)) }
}

pub unsafe extern "C" fn SSLGetSessionState(
    ctx: SSLContextRef,
    out_state: *mut SSLSessionState,
) -> OSStatus {
    if out_state.is_null() {
        return ERR_SEC_PARAM;
    }
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    unsafe { out_state.write(mutex.lock().unwrap_or_else(|e| e.into_inner()).state) };
    NO_ERR
}

pub unsafe extern "C" fn SSLGetBufferedReadSize(
    ctx: SSLContextRef,
    out_size: *mut usize,
) -> OSStatus {
    if out_size.is_null() {
        return ERR_SEC_PARAM;
    }
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    let state = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let size = state.buffered_plaintext;
    unsafe { out_size.write(size) };
    NO_ERR
}

pub unsafe extern "C" fn SSLGetNegotiatedCipher(
    ctx: SSLContextRef,
    out_cipher: *mut SSLCipherSuite,
) -> OSStatus {
    if out_cipher.is_null() {
        return ERR_SEC_PARAM;
    }
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    let state = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let Some(cipher) = state.negotiated_cipher else {
        return ERR_SEC_PARAM;
    };
    unsafe { out_cipher.write(cipher) };
    NO_ERR
}

pub unsafe extern "C" fn SSLGetNegotiatedProtocolVersion(
    ctx: SSLContextRef,
    out_protocol: *mut SSLProtocol,
) -> OSStatus {
    if out_protocol.is_null() {
        return ERR_SEC_PARAM;
    }
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    let state = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let Some(protocol) = state.negotiated_protocol else {
        return ERR_SEC_PARAM;
    };
    unsafe { out_protocol.write(protocol) };
    NO_ERR
}

pub unsafe extern "C" fn SSLCopyPeerTrust(
    ctx: SSLContextRef,
    out_trust: *mut CFTypeRef,
) -> OSStatus {
    if out_trust.is_null() {
        return ERR_SEC_PARAM;
    }
    unsafe { out_trust.write(std::ptr::null()) };
    let Some(mutex) = (unsafe { state(ctx) }) else {
        return ERR_SEC_PARAM;
    };
    let state = mutex.lock().unwrap_or_else(|e| e.into_inner());
    let chain = state
        .peer_chain
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let Some(config) = &state.frozen else {
        return ERR_SEC_PARAM;
    };
    let server_name = config.server_name.clone();
    drop(state);
    if chain.is_empty() {
        return ERR_SEC_PARAM;
    }
    let trust = trust::create_trust_from_chain(chain, Some(server_name));
    if trust.is_null() {
        return ERR_SSL_INTERNAL;
    }
    unsafe { out_trust.write(trust) };
    NO_ERR
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::ffi::CString;

    use aws_lc_rs::rand::SystemRandom;
    use aws_lc_rs::signature::{ECDSA_P256_SHA256_ASN1_SIGNING, EcdsaKeyPair, KeyPair};
    use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer};

    use super::*;

    struct Loopback {
        c2s: VecDeque<u8>,
        s2c: VecDeque<u8>,
        max_chunk: usize,
    }

    impl Loopback {
        fn new(max_chunk: usize) -> Self {
            Self {
                c2s: VecDeque::new(),
                s2c: VecDeque::new(),
                max_chunk,
            }
        }
    }

    unsafe extern "C" fn test_read(
        conn: SSLConnectionRef,
        data: *mut u8,
        len: *mut usize,
    ) -> OSStatus {
        let lb = unsafe { &mut *conn.cast::<Loopback>() };
        let requested = unsafe { *len };
        let available = lb.s2c.len().min(lb.max_chunk).min(requested);
        if available == 0 {
            unsafe { *len = 0 };
            return ERR_SSL_WOULD_BLOCK;
        }
        let out = unsafe { std::slice::from_raw_parts_mut(data, available) };
        for byte in out {
            *byte = lb.s2c.pop_front().unwrap();
        }
        unsafe { *len = available };
        if available < requested {
            ERR_SSL_WOULD_BLOCK
        } else {
            NO_ERR
        }
    }

    unsafe extern "C" fn test_write(
        conn: SSLConnectionRef,
        data: *const u8,
        len: *mut usize,
    ) -> OSStatus {
        let lb = unsafe { &mut *conn.cast::<Loopback>() };
        let requested = unsafe { *len };
        let count = requested.min(lb.max_chunk);
        let src = unsafe { std::slice::from_raw_parts(data, count) };
        lb.c2s.extend(src);
        unsafe { *len = count };
        if count < requested {
            ERR_SSL_WOULD_BLOCK
        } else {
            NO_ERR
        }
    }

    fn der_len(len: usize, out: &mut Vec<u8>) {
        if len < 128 {
            out.push(len as u8);
        } else if len < 256 {
            out.push(0x81);
            out.push(len as u8);
        } else {
            out.push(0x82);
            out.push((len >> 8) as u8);
            out.push((len & 0xff) as u8);
        }
    }

    fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(4 + body.len());
        out.push(tag);
        der_len(body.len(), &mut out);
        out.extend_from_slice(body);
        out
    }

    fn der_seq(parts: &[&[u8]]) -> Vec<u8> {
        let mut body = Vec::new();
        for part in parts {
            body.extend_from_slice(part);
        }
        der_tlv(0x30, &body)
    }

    fn ephemeral_self_signed_cert(
        dns_name: &str,
    ) -> (CertificateDer<'static>, PrivateKeyDer<'static>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let key_pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap();

        let version = der_tlv(0xa0, &[0x02, 0x01, 0x02]);
        let serial = [0x02u8, 0x01, 0x01];
        // OID 1.2.840.10045.4.3.2 (ecdsa-with-SHA256)
        let sig_alg = der_seq(&[&[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]]);
        // OID 2.5.4.3 (commonName)
        let cn_val = der_tlv(0x0c, dns_name.as_bytes());
        let cn_atv = der_seq(&[&[0x06, 0x03, 0x55, 0x04, 0x03], &cn_val]);
        let cn_rdn = der_tlv(0x31, &cn_atv);
        let name = der_seq(&[&cn_rdn]);

        let not_before = der_tlv(0x17, b"240101000000Z");
        let not_after = der_tlv(0x17, b"350101000000Z");
        let validity = der_seq(&[&not_before, &not_after]);

        // OID 1.2.840.10045.2.1 (ecPublicKey) + OID 1.2.840.10045.3.1.7 (prime256v1)
        let ec_alg = der_seq(&[
            &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01],
            &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        ]);
        let mut pub_bits = Vec::with_capacity(1 + key_pair.public_key().as_ref().len());
        pub_bits.push(0x00);
        pub_bits.extend_from_slice(key_pair.public_key().as_ref());
        let spki = der_seq(&[&ec_alg, &der_tlv(0x03, &pub_bits)]);

        // OID 2.5.29.17 (subjectAltName) with [2] IMPLICIT dNSName
        let san_name = der_tlv(0x82, dns_name.as_bytes());
        let san_seq = der_seq(&[&san_name]);
        let san_octet = der_tlv(0x04, &san_seq);
        let san_ext = der_seq(&[&[0x06, 0x03, 0x55, 0x1d, 0x11], &san_octet]);
        let exts = der_tlv(0xa3, &der_seq(&[&san_ext]));

        let tbs = der_seq(&[
            &version, &serial, &sig_alg, &name, &validity, &name, &spki, &exts,
        ]);
        let sig = key_pair.sign(&rng, &tbs).unwrap();
        let mut sig_bits = Vec::with_capacity(1 + sig.as_ref().len());
        sig_bits.push(0x00);
        sig_bits.extend_from_slice(sig.as_ref());
        let cert_der = der_seq(&[&tbs, &sig_alg, &der_tlv(0x03, &sig_bits)]);

        (
            CertificateDer::from(cert_der),
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8.as_ref().to_vec())),
        )
    }

    fn make_server(dns_name: &str) -> rustls::ServerConnection {
        let (cert, key) = ephemeral_self_signed_cert(dns_name);
        let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .unwrap();
        rustls::ServerConnection::new(Arc::new(cfg)).unwrap()
    }

    fn pump_server(server: &mut rustls::ServerConnection, lb: &mut Loopback) {
        if !lb.c2s.is_empty() {
            let buf: Vec<u8> = lb.c2s.drain(..).collect();
            let mut cursor = io::Cursor::new(&buf);
            while server.wants_read() && (cursor.position() as usize) < buf.len() {
                let _ = server.read_tls(&mut cursor).unwrap();
                let _ = server.process_new_packets();
            }
            if (cursor.position() as usize) < buf.len() {
                lb.c2s.extend(&buf[cursor.position() as usize..]);
            }
        }
        let _ = server.process_new_packets();
        while server.wants_write() {
            let mut out = Vec::new();
            let _ = server.write_tls(&mut out).unwrap();
            lb.s2c.extend(out);
        }
    }

    unsafe fn setup_client(lb: &mut Loopback, domain: &str, break_on_auth: bool) -> SSLContextRef {
        let ctx =
            unsafe { SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE) };
        assert!(!ctx.is_null());
        assert_eq!(
            unsafe { SSLSetIOFuncs(ctx, Some(test_read), Some(test_write)) },
            NO_ERR
        );
        assert_eq!(
            unsafe { SSLSetConnection(ctx, (lb as *mut Loopback).cast()) },
            NO_ERR
        );
        let domain_c = CString::new(domain).unwrap();
        assert_eq!(
            unsafe { SSLSetPeerDomainName(ctx, domain_c.as_ptr(), domain.len()) },
            NO_ERR
        );
        assert_eq!(
            unsafe {
                SSLSetSessionOption(
                    ctx,
                    K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH,
                    u8::from(break_on_auth),
                )
            },
            NO_ERR
        );
        ctx
    }

    #[test]
    fn cf_context_supports_client_stream_and_releases_state() {
        objc::bootstrap();
        unsafe {
            let context = SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE);
            assert!(!context.is_null());
            assert_eq!(corefoundation::api::CFGetTypeID(context), SSLGetTypeID());
            let mut state = SESSION_STATE_CLOSED;
            assert_eq!(SSLGetSessionState(context, &mut state), NO_ERR);
            assert_eq!(state, SESSION_STATE_IDLE);
            assert_eq!(
                SSLCreateContext(std::ptr::null(), K_SSL_SERVER_SIDE, K_SSL_STREAM_TYPE),
                std::ptr::null()
            );
            assert_eq!(
                SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_DATAGRAM_TYPE),
                std::ptr::null()
            );
            corefoundation::api::CFRelease(context);
        }
    }

    fn ecdsa_pair() -> (EcdsaKeyPair, Vec<u8>) {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng).unwrap();
        let pair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, pkcs8.as_ref()).unwrap();
        (pair, pkcs8.as_ref().to_vec())
    }

    fn der_name(common_name: &str) -> Vec<u8> {
        // OID 2.5.4.3 (commonName)
        let cn = der_tlv(0x0c, common_name.as_bytes());
        let atv = der_seq(&[&[0x06, 0x03, 0x55, 0x04, 0x03], &cn]);
        der_seq(&[&der_tlv(0x31, &atv)])
    }

    fn der_sig_alg() -> Vec<u8> {
        // ecdsa-with-SHA256
        der_seq(&[&[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02]])
    }

    fn der_spki(pair: &EcdsaKeyPair) -> Vec<u8> {
        let ec_alg = der_seq(&[
            &[0x06, 0x07, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01],
            &[0x06, 0x08, 0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07],
        ]);
        let mut bits = vec![0x00u8];
        bits.extend_from_slice(pair.public_key().as_ref());
        der_seq(&[&ec_alg, &der_tlv(0x03, &bits)])
    }

    fn leaf_extensions(dns_name: &str) -> Vec<u8> {
        // OID 2.5.29.17 (subjectAltName) with [2] IMPLICIT dNSName
        let san = der_seq(&[&der_tlv(0x82, dns_name.as_bytes())]);
        let san_ext = der_seq(&[&[0x06, 0x03, 0x55, 0x1d, 0x11], &der_tlv(0x04, &san)]);
        // OID 2.5.29.37 (extKeyUsage): id-kp-serverAuth
        let eku = der_seq(&[&[0x06, 0x08, 0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01]]);
        let eku_ext = der_seq(&[&[0x06, 0x03, 0x55, 0x1d, 0x25], &der_tlv(0x04, &eku)]);
        der_tlv(0xa3, &der_seq(&[&san_ext, &eku_ext]))
    }

    fn ca_extensions() -> Vec<u8> {
        // OID 2.5.29.19 (basicConstraints), critical: CA=TRUE
        let bc = der_seq(&[&[0x01, 0x01, 0xff]]);
        let bc_ext = der_seq(&[
            &[0x06, 0x03, 0x55, 0x1d, 0x13],
            &[0x01, 0x01, 0xff],
            &der_tlv(0x04, &bc),
        ]);
        // OID 2.5.29.15 (keyUsage), critical: keyCertSign only
        let ku = der_tlv(0x03, &[0x01, 0x06]);
        let ku_ext = der_seq(&[
            &[0x06, 0x03, 0x55, 0x1d, 0x0f],
            &[0x01, 0x01, 0xff],
            &der_tlv(0x04, &ku),
        ]);
        der_tlv(0xa3, &der_seq(&[&bc_ext, &ku_ext]))
    }

    fn build_cert(
        subject: &str,
        pair: &EcdsaKeyPair,
        issuer: &str,
        signer: &EcdsaKeyPair,
        extensions: &[u8],
    ) -> CertificateDer<'static> {
        let rng = SystemRandom::new();
        let sig_alg = der_sig_alg();
        let validity = der_seq(&[
            &der_tlv(0x17, b"240101000000Z"),
            &der_tlv(0x17, b"350101000000Z"),
        ]);
        let tbs = der_seq(&[
            &der_tlv(0xa0, &[0x02, 0x01, 0x02]),
            &[0x02, 0x01, 0x01],
            &sig_alg,
            &der_name(issuer),
            &validity,
            &der_name(subject),
            &der_spki(pair),
            extensions,
        ]);
        let sig = signer.sign(&rng, &tbs).unwrap();
        let mut bits = vec![0x00u8];
        bits.extend_from_slice(sig.as_ref());
        CertificateDer::from(der_seq(&[&tbs, &sig_alg, &der_tlv(0x03, &bits)]))
    }

    #[test]
    fn cipher_suite_32bit_stride_and_validation() {
        objc::bootstrap();
        unsafe {
            let ctx = SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE);
            assert!(!ctx.is_null());

            let mut count = 0;
            assert_eq!(SSLGetNumberSupportedCiphers(ctx, &mut count), NO_ERR);
            assert!(count >= 2);

            // An undersized capacity reports the requirement and fails.
            let mut one = [0u32; 1];
            let mut capacity = one.len();
            assert_eq!(
                SSLGetSupportedCiphers(ctx, one.as_mut_ptr(), &mut capacity),
                ERR_SEC_PARAM
            );
            assert_eq!(capacity, count);

            let mut full = vec![0u32; count];
            let mut capacity = full.len();
            assert_eq!(
                SSLGetSupportedCiphers(ctx, full.as_mut_ptr(), &mut capacity),
                NO_ERR
            );
            assert_eq!(capacity, count);
            // Slots are 32-bit cipher values, two or more, distinct across the stride.
            let ids = &full[..capacity];
            assert_ne!(ids[0], ids[1]);
            assert!(ids.iter().all(|id| *id != 0));

            let enabled = [ids[0], ids[1]];
            assert_eq!(
                SSLSetEnabledCiphers(ctx, enabled.as_ptr(), enabled.len()),
                NO_ERR
            );
            assert_eq!(
                SSLSetEnabledCiphers(ctx, enabled.as_ptr(), 0),
                ERR_SEC_PARAM
            );
            let unknown = [0x00ffu32];
            assert_eq!(
                SSLSetEnabledCiphers(ctx, unknown.as_ptr(), unknown.len()),
                ERR_SEC_PARAM
            );
            let too_wide = [u32::from(u16::MAX) + 1];
            assert_eq!(
                SSLSetEnabledCiphers(ctx, too_wide.as_ptr(), too_wide.len()),
                ERR_SEC_PARAM
            );
            corefoundation::api::CFRelease(ctx);
        }
    }

    fn server_with_leaf(leaf: &CertificateDer<'static>, key: &[u8]) -> rustls::ServerConnection {
        let cfg = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::aws_lc_rs::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![leaf.clone()],
            PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key.to_vec())),
        )
        .unwrap();
        rustls::ServerConnection::new(Arc::new(cfg)).unwrap()
    }

    #[test]
    fn normal_mode_trusted_ca_succeeds_and_rejects_hostname_mismatch() {
        objc::bootstrap();
        let (ca_pair, _) = ecdsa_pair();
        let (leaf_pair, leaf_key) = ecdsa_pair();
        let ca_cert = build_cert("Test CA", &ca_pair, "Test CA", &ca_pair, &ca_extensions());
        let leaf_cert = build_cert(
            "example.test",
            &leaf_pair,
            "Test CA",
            &ca_pair,
            &leaf_extensions("example.test"),
        );

        let run = |domain: &str| unsafe {
            let mut server = server_with_leaf(&leaf_cert, &leaf_key);
            let mut lb = Loopback::new(64);
            let ctx = setup_client(&mut lb, domain, false);
            state(ctx)
                .unwrap()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .extra_roots
                .push(ca_cert.clone());
            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut lb);
                if status != ERR_SSL_WOULD_BLOCK {
                    break;
                }
            }
            let mut session_state = SESSION_STATE_IDLE;
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            corefoundation::api::CFRelease(ctx);
            (status, session_state)
        };

        let (status, session_state) = run("example.test");
        assert_eq!(status, NO_ERR);
        assert_eq!(session_state, SESSION_STATE_OPEN);

        let (status, session_state) = run("wrong.test");
        assert_eq!(status, ERR_SSL_HOST_NAME_MISMATCH);
        assert_eq!(status, -9843);
        assert_eq!(session_state, SESSION_STATE_ABORTED);
    }

    struct Reentrant {
        lb: Loopback,
        ctx: SSLContextRef,
        refused: Vec<OSStatus>,
        state_status: OSStatus,
        release_ctx: bool,
        released: bool,
    }

    impl Reentrant {
        // Every nested SSL* call must be refused; only state queries stay legal.
        fn probe(&mut self) {
            unsafe {
                let mut buf = [0u8; 8];
                let mut processed = 0usize;
                self.refused.push(SSLHandshake(self.ctx));
                self.refused.push(SSLRead(
                    self.ctx,
                    buf.as_mut_ptr().cast(),
                    buf.len(),
                    &mut processed,
                ));
                self.refused
                    .push(SSLWrite(self.ctx, std::ptr::null(), 0, &mut processed));
                self.refused.push(SSLClose(self.ctx));
                let mut session_state = SESSION_STATE_IDLE;
                self.state_status = SSLGetSessionState(self.ctx, &mut session_state);
                if self.release_ctx && !self.released {
                    self.released = true;
                    // The in-flight retain keeps the payload alive past this call.
                    corefoundation::api::CFRelease(self.ctx);
                }
            }
        }
    }

    unsafe extern "C" fn reentrant_read(
        conn: SSLConnectionRef,
        data: *mut u8,
        len: *mut usize,
    ) -> OSStatus {
        let io = unsafe { &mut *conn.cast::<Reentrant>() };
        let status = unsafe { test_read((&mut io.lb as *mut Loopback).cast(), data, len) };
        io.probe();
        status
    }

    unsafe extern "C" fn reentrant_write(
        conn: SSLConnectionRef,
        data: *const u8,
        len: *mut usize,
    ) -> OSStatus {
        let io = unsafe { &mut *conn.cast::<Reentrant>() };
        let status = unsafe { test_write((&mut io.lb as *mut Loopback).cast(), data, len) };
        io.probe();
        status
    }

    unsafe fn setup_reentrant(probe: &mut Reentrant, domain: &str, release_ctx: bool) {
        let ctx =
            unsafe { SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE) };
        assert!(!ctx.is_null());
        probe.ctx = ctx;
        probe.release_ctx = release_ctx;
        assert_eq!(
            unsafe { SSLSetIOFuncs(ctx, Some(reentrant_read), Some(reentrant_write)) },
            NO_ERR
        );
        assert_eq!(
            unsafe { SSLSetConnection(ctx, (probe as *mut Reentrant).cast()) },
            NO_ERR
        );
        let domain_c = CString::new(domain).unwrap();
        assert_eq!(
            unsafe { SSLSetPeerDomainName(ctx, domain_c.as_ptr(), domain.len()) },
            NO_ERR
        );
        assert_eq!(
            unsafe { SSLSetSessionOption(ctx, K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH, 1,) },
            NO_ERR
        );
    }

    #[test]
    fn callback_reentrancy_refused_and_cfrelease_in_callback_is_safe() {
        objc::bootstrap();
        let mut probe = Reentrant {
            lb: Loopback::new(64),
            ctx: std::ptr::null(),
            refused: Vec::new(),
            state_status: -1,
            release_ctx: false,
            released: false,
        };
        unsafe {
            setup_reentrant(&mut probe, "example.test", false);
            let ctx = probe.ctx;
            let mut server = make_server("example.test");
            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut probe.lb);
                if status == ERR_SSL_WOULD_BLOCK {
                    continue;
                }
                if status == ERR_SSL_SERVER_AUTH_COMPLETED {
                    continue;
                }
                break;
            }
            assert_eq!(status, NO_ERR);
            assert!(probe.refused.len() >= 4);
            assert!(probe.refused.iter().all(|s| *s == ERR_SSL_INTERNAL));
            assert_eq!(probe.state_status, NO_ERR);

            let msg = b"reentrant-payload";
            server.writer().write_all(msg).unwrap();
            pump_server(&mut server, &mut probe.lb);
            let mut rx = [0u8; 9];
            let mut got = 0;
            let mut read_before = probe.refused.len();
            for _ in 0..200 {
                let mut n = 0;
                status = SSLRead(ctx, rx[got..].as_mut_ptr().cast(), rx.len() - got, &mut n);
                got += n;
                probe.refused.drain(read_before..).for_each(|s| {
                    assert_eq!(s, ERR_SSL_INTERNAL);
                });
                read_before = probe.refused.len();
                if got == rx.len() || status != ERR_SSL_WOULD_BLOCK {
                    break;
                }
            }
            assert_eq!(status, NO_ERR);
            assert_eq!(&rx, b"reentrant");
            corefoundation::api::CFRelease(ctx);
        }

        // Releasing the caller's last reference inside a callback must not crash.
        let mut releasing = Reentrant {
            lb: Loopback::new(64),
            ctx: std::ptr::null(),
            refused: Vec::new(),
            state_status: -1,
            release_ctx: true,
            released: false,
        };
        unsafe {
            setup_reentrant(&mut releasing, "example.test", true);
            let mut server = make_server("example.test");
            let status = SSLHandshake(releasing.ctx);
            assert!(
                matches!(status, ERR_SSL_WOULD_BLOCK | ERR_SSL_SERVER_AUTH_COMPLETED),
                "unexpected status {status}"
            );
            pump_server(&mut server, &mut releasing.lb);
        }
        assert!(releasing.released);
    }

    struct BlockedIo {
        lb: Loopback,
        block_writes: bool,
    }

    unsafe extern "C" fn blocked_read(
        conn: SSLConnectionRef,
        data: *mut u8,
        len: *mut usize,
    ) -> OSStatus {
        let io = unsafe { &mut *conn.cast::<BlockedIo>() };
        unsafe { test_read((&mut io.lb as *mut Loopback).cast(), data, len) }
    }

    unsafe extern "C" fn blocked_write(
        conn: SSLConnectionRef,
        data: *const u8,
        len: *mut usize,
    ) -> OSStatus {
        let io = unsafe { &mut *conn.cast::<BlockedIo>() };
        if io.block_writes {
            unsafe { *len = 0 };
            return ERR_SSL_WOULD_BLOCK;
        }
        unsafe { test_write((&mut io.lb as *mut Loopback).cast(), data, len) }
    }

    #[test]
    fn blocked_ssl_close_retries_until_flushed() {
        objc::bootstrap();
        let mut server = make_server("example.test");
        let mut transport = BlockedIo {
            lb: Loopback::new(64),
            block_writes: false,
        };
        unsafe {
            let ctx = SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE);
            assert!(!ctx.is_null());
            assert_eq!(
                SSLSetIOFuncs(ctx, Some(blocked_read), Some(blocked_write)),
                NO_ERR
            );
            assert_eq!(
                SSLSetConnection(ctx, (&mut transport as *mut BlockedIo).cast()),
                NO_ERR
            );
            let domain = CString::new("example.test").unwrap();
            assert_eq!(
                SSLSetPeerDomainName(ctx, domain.as_ptr(), domain.to_bytes().len()),
                NO_ERR
            );
            assert_eq!(
                SSLSetSessionOption(ctx, K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH, 1),
                NO_ERR
            );

            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut transport.lb);
                if matches!(status, ERR_SSL_WOULD_BLOCK | ERR_SSL_SERVER_AUTH_COMPLETED) {
                    continue;
                }
                break;
            }
            assert_eq!(status, NO_ERR);
            let mut session_state = SESSION_STATE_IDLE;
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_OPEN);

            // A blocked transport cannot flush close_notify; the state stays open.
            transport.block_writes = true;
            assert_eq!(SSLClose(ctx), ERR_SSL_WOULD_BLOCK);
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_OPEN);

            // Retrying flushes the already-sent close_notify and closes the session.
            transport.block_writes = false;
            assert_eq!(SSLClose(ctx), NO_ERR);
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_CLOSED);
            assert_eq!(SSLClose(ctx), NO_ERR);
            corefoundation::api::CFRelease(ctx);
        }
    }

    struct EofIo {
        lb: Loopback,
        eof: bool,
    }

    unsafe extern "C" fn eof_read(
        conn: SSLConnectionRef,
        data: *mut u8,
        len: *mut usize,
    ) -> OSStatus {
        let io = unsafe { &mut *conn.cast::<EofIo>() };
        // Transport EOF: success with no bytes and no close_notify.
        if io.eof && io.lb.s2c.is_empty() {
            unsafe { *len = 0 };
            return NO_ERR;
        }
        unsafe { test_read((&mut io.lb as *mut Loopback).cast(), data, len) }
    }

    unsafe extern "C" fn eof_write(
        conn: SSLConnectionRef,
        data: *const u8,
        len: *mut usize,
    ) -> OSStatus {
        let io = unsafe { &mut *conn.cast::<EofIo>() };
        unsafe { test_write((&mut io.lb as *mut Loopback).cast(), data, len) }
    }

    #[test]
    fn multi_record_ssl_read_and_transport_eof_abort() {
        objc::bootstrap();
        let mut server = make_server("example.test");
        let mut transport = EofIo {
            lb: Loopback::new(4096),
            eof: false,
        };
        unsafe {
            let ctx = SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE);
            assert!(!ctx.is_null());
            assert_eq!(SSLSetIOFuncs(ctx, Some(eof_read), Some(eof_write)), NO_ERR);
            assert_eq!(
                SSLSetConnection(ctx, (&mut transport as *mut EofIo).cast()),
                NO_ERR
            );
            let domain = CString::new("example.test").unwrap();
            assert_eq!(
                SSLSetPeerDomainName(ctx, domain.as_ptr(), domain.to_bytes().len()),
                NO_ERR
            );
            assert_eq!(
                SSLSetSessionOption(ctx, K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH, 1),
                NO_ERR
            );

            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut transport.lb);
                if matches!(status, ERR_SSL_WOULD_BLOCK | ERR_SSL_SERVER_AUTH_COMPLETED) {
                    continue;
                }
                break;
            }
            assert_eq!(status, NO_ERR);

            // Two separate records must be consumed by one SSLRead.
            let first = b"record-one-";
            let second = b"record-two";
            server.writer().write_all(first).unwrap();
            pump_server(&mut server, &mut transport.lb);
            server.writer().write_all(second).unwrap();
            pump_server(&mut server, &mut transport.lb);

            let total = first.len() + second.len();
            let mut combined = vec![0u8; total];
            let mut processed = 0usize;
            status = SSLRead(ctx, combined.as_mut_ptr().cast(), total, &mut processed);
            assert_eq!(status, NO_ERR);
            assert_eq!(processed, total);
            assert_eq!(&combined, b"record-one-record-two");

            // EOF without close_notify aborts instead of spinning.
            transport.eof = true;
            let mut extra = [0u8; 4];
            let mut processed = 0usize;
            status = SSLRead(ctx, extra.as_mut_ptr().cast(), extra.len(), &mut processed);
            assert_eq!(status, ERR_SSL_CLOSED_ABORT);
            assert_eq!(status, -9806);
            assert_eq!(processed, 0);
            let mut session_state = SESSION_STATE_OPEN;
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_ABORTED);
            corefoundation::api::CFRelease(ctx);
        }
    }

    #[test]
    fn late_setters_and_strict_validation_rejected() {
        // Apple's SSLProtocol values for the DTLS versions this stream cannot carry.
        const K_DTLS_PROTOCOL_1: SSLProtocol = 9;
        const K_DTLS_PROTOCOL_12: SSLProtocol = 11;

        objc::bootstrap();
        let unsupported_options = [
            K_SSL_SESSION_OPTION_BREAK_ON_CERT_REQUESTED,
            K_SSL_SESSION_OPTION_BREAK_ON_CLIENT_AUTH,
            K_SSL_SESSION_OPTION_FALSE_START,
            K_SSL_SESSION_OPTION_SEND_ONE_BYTE_RECORD,
        ];
        unsafe {
            let ctx = SSLCreateContext(std::ptr::null(), K_SSL_CLIENT_SIDE, K_SSL_STREAM_TYPE);
            assert!(!ctx.is_null());
            assert_eq!(
                SSLSetProtocolVersionMin(ctx, K_DTLS_PROTOCOL_1),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(SSLSetProtocolVersionMin(ctx, K_DTLS_PROTOCOL_1), -9848);
            assert_eq!(
                SSLSetProtocolVersionMax(ctx, K_DTLS_PROTOCOL_12),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(SSLSetProtocolVersionMax(ctx, K_DTLS_PROTOCOL_12), -9848);
            assert_eq!(SSLSetIOFuncs(ctx, None, Some(test_write)), ERR_SEC_PARAM);
            assert_eq!(SSLSetIOFuncs(ctx, Some(test_read), None), ERR_SEC_PARAM);
            for option in unsupported_options {
                assert_eq!(SSLSetSessionOption(ctx, option, 1), ERR_SEC_UNIMPLEMENTED);
            }
            // Peer ID resumption is not implemented: valid non-empty IDs are rejected.
            let idle_peer_id = b"peers";
            assert_eq!(
                SSLSetPeerID(ctx, idle_peer_id.as_ptr().cast(), idle_peer_id.len()),
                ERR_SEC_UNIMPLEMENTED
            );
            assert_eq!(
                SSLSetPeerID(ctx, idle_peer_id.as_ptr().cast(), idle_peer_id.len()),
                -4
            );
            assert_eq!(SSLSetPeerID(ctx, idle_peer_id.as_ptr().cast(), 0), NO_ERR);
            assert_eq!(SSLSetPeerID(ctx, std::ptr::null(), 1), ERR_SEC_PARAM);
            assert_eq!(SSLSetPeerID(ctx, std::ptr::null(), 1), -50);
            let mut count = 0;
            assert_eq!(
                SSLGetNumberSupportedCiphers(std::ptr::null(), &mut count),
                ERR_SEC_PARAM
            );
            let mut slot = 0u32;
            let mut capacity = 1;
            assert_eq!(
                SSLGetSupportedCiphers(std::ptr::null(), &mut slot, &mut capacity),
                ERR_SEC_PARAM
            );
            assert_eq!(
                SSLSetCertificate(std::ptr::null(), std::ptr::null()),
                ERR_SEC_PARAM
            );
            corefoundation::api::CFRelease(ctx);
        }

        // Once the handshake has started every setter is a late configuration change.
        let mut server = make_server("example.test");
        let mut lb = Loopback::new(64);
        unsafe {
            let ctx = setup_client(&mut lb, "example.test", true);
            assert_eq!(SSLHandshake(ctx), ERR_SSL_WOULD_BLOCK);
            let domain = CString::new("late.test").unwrap();
            assert_eq!(
                SSLSetPeerDomainName(ctx, domain.as_ptr(), domain.to_bytes().len()),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(
                SSLSetPeerDomainName(ctx, domain.as_ptr(), domain.to_bytes().len()),
                -9848
            );
            assert_eq!(
                SSLSetProtocolVersionMin(ctx, K_TLS_PROTOCOL_12),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(
                SSLSetProtocolVersionMax(ctx, K_TLS_PROTOCOL_12),
                ERR_SSL_BAD_CONFIGURATION
            );
            let ciphers = [0xc02bu32];
            assert_eq!(
                SSLSetEnabledCiphers(ctx, ciphers.as_ptr(), ciphers.len()),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(
                SSLSetSessionOption(ctx, K_SSL_SESSION_OPTION_BREAK_ON_SERVER_AUTH, 0),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(
                SSLSetIOFuncs(ctx, Some(test_read), Some(test_write)),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(
                SSLSetConnection(ctx, (&mut lb as *mut Loopback).cast()),
                ERR_SSL_BAD_CONFIGURATION
            );
            let peer_id = b"peers";
            assert_eq!(
                SSLSetPeerID(ctx, peer_id.as_ptr().cast(), peer_id.len()),
                ERR_SSL_BAD_CONFIGURATION
            );
            assert_eq!(
                SSLSetPeerID(ctx, peer_id.as_ptr().cast(), peer_id.len()),
                -9848
            );
            assert_eq!(
                SSLSetCertificate(ctx, std::ptr::null()),
                ERR_SSL_BAD_CONFIGURATION
            );
            // The in-flight session is untouched by the rejected setters.
            let mut session_state = SESSION_STATE_IDLE;
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_HANDSHAKE);
            pump_server(&mut server, &mut lb);
            corefoundation::api::CFRelease(ctx);
        }
    }

    #[test]
    fn loopback_handshake_break_on_server_auth_copy_trust_read_write_close() {
        objc::bootstrap();
        let mut server = make_server("example.test");
        let mut lb = Loopback::new(32);
        unsafe {
            let ctx = setup_client(&mut lb, "example.test", true);
            let mut saw_would_block = false;
            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut lb);
                if status == ERR_SSL_WOULD_BLOCK {
                    saw_would_block = true;
                    continue;
                }
                break;
            }
            assert!(saw_would_block);
            assert_eq!(status, ERR_SSL_SERVER_AUTH_COMPLETED);

            let mut peer_trust: CFTypeRef = std::ptr::null();
            assert_eq!(SSLCopyPeerTrust(ctx, &mut peer_trust), NO_ERR);
            assert!(!peer_trust.is_null());
            assert_eq!(trust::SecTrustGetCertificateCount(peer_trust), 1);
            corefoundation::api::CFRelease(peer_trust);

            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut lb);
                if status == ERR_SSL_WOULD_BLOCK {
                    continue;
                }
                break;
            }
            assert_eq!(status, NO_ERR);

            let mut session_state = SESSION_STATE_IDLE;
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_OPEN);
            let mut protocol = 0;
            assert_eq!(SSLGetNegotiatedProtocolVersion(ctx, &mut protocol), NO_ERR);
            assert!(matches!(protocol, K_TLS_PROTOCOL_12 | K_TLS_PROTOCOL_13));
            let mut cipher = 0;
            assert_eq!(SSLGetNegotiatedCipher(ctx, &mut cipher), NO_ERR);
            assert_ne!(cipher, 0);

            let client_msg = b"ping-from-client";
            let mut written = 0;
            status = SSLWrite(
                ctx,
                client_msg.as_ptr().cast(),
                client_msg.len(),
                &mut written,
            );
            assert_eq!(written, client_msg.len());
            for _ in 0..200 {
                pump_server(&mut server, &mut lb);
                if status != ERR_SSL_WOULD_BLOCK {
                    break;
                }
                let mut flushed = 0;
                status = SSLWrite(ctx, std::ptr::null(), 0, &mut flushed);
            }
            assert_eq!(status, NO_ERR);
            let mut server_rx = vec![0u8; client_msg.len()];
            assert_eq!(
                server.reader().read(&mut server_rx).unwrap(),
                client_msg.len()
            );
            assert_eq!(&server_rx, client_msg);

            let server_msg = b"pong-from-server";
            server.writer().write_all(server_msg).unwrap();
            pump_server(&mut server, &mut lb);

            let mut first = [0u8; 4];
            let mut got = 0;
            for _ in 0..200 {
                let mut n = 0;
                status = SSLRead(
                    ctx,
                    first[got..].as_mut_ptr().cast(),
                    first.len() - got,
                    &mut n,
                );
                got += n;
                if got == first.len() || status != ERR_SSL_WOULD_BLOCK {
                    break;
                }
            }
            assert_eq!(got, 4);
            assert_eq!(&first, b"pong");
            assert_eq!(status, NO_ERR);

            let mut buffered = 0;
            assert_eq!(SSLGetBufferedReadSize(ctx, &mut buffered), NO_ERR);
            assert_eq!(buffered, 12);

            let mut rest = [0u8; 12];
            let mut n = 0;
            status = SSLRead(ctx, rest.as_mut_ptr().cast(), rest.len(), &mut n);
            assert_eq!(status, NO_ERR);
            assert_eq!(n, 12);
            assert_eq!(&rest, b"-from-server");

            assert_eq!(SSLClose(ctx), NO_ERR);
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_CLOSED);
            corefoundation::api::CFRelease(ctx);
        }
    }

    #[test]
    fn enabled_ciphers_and_protocol_version_selection() {
        objc::bootstrap();
        let mut server = make_server("example.test");
        let mut lb = Loopback::new(64);
        unsafe {
            let ctx = setup_client(&mut lb, "example.test", true);
            assert_eq!(SSLSetProtocolVersionMin(ctx, K_TLS_PROTOCOL_12), NO_ERR);
            assert_eq!(SSLSetProtocolVersionMax(ctx, K_TLS_PROTOCOL_12), NO_ERR);
            let cipher_list = [0xc02bu32]; // TLS_ECDHE_ECDSA_WITH_AES_128_GCM_SHA256
            assert_eq!(
                SSLSetEnabledCiphers(ctx, cipher_list.as_ptr(), cipher_list.len()),
                NO_ERR
            );

            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut lb);
                if status == ERR_SSL_WOULD_BLOCK {
                    continue;
                }
                break;
            }
            assert_eq!(status, ERR_SSL_SERVER_AUTH_COMPLETED);
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut lb);
                if status == ERR_SSL_WOULD_BLOCK {
                    continue;
                }
                break;
            }
            assert_eq!(status, NO_ERR);

            let mut protocol = 0;
            assert_eq!(SSLGetNegotiatedProtocolVersion(ctx, &mut protocol), NO_ERR);
            assert_eq!(protocol, K_TLS_PROTOCOL_12);
            let mut cipher = 0;
            assert_eq!(SSLGetNegotiatedCipher(ctx, &mut cipher), NO_ERR);
            assert_eq!(cipher, 0xc02b);
            corefoundation::api::CFRelease(ctx);
        }
    }

    #[test]
    fn normal_mode_verifies_server_cert_and_rejects_untrusted() {
        objc::bootstrap();
        let mut server = make_server("example.test");
        let mut lb = Loopback::new(64);
        unsafe {
            let ctx = setup_client(&mut lb, "example.test", false);
            let mut status = ERR_SSL_WOULD_BLOCK;
            for _ in 0..200 {
                status = SSLHandshake(ctx);
                pump_server(&mut server, &mut lb);
                if status == ERR_SSL_WOULD_BLOCK {
                    continue;
                }
                break;
            }
            assert_eq!(status, ERR_SSL_X_CERT_CHAIN_INVALID);
            assert_eq!(status, -9807);

            let mut session_state = SESSION_STATE_OPEN;
            assert_eq!(SSLGetSessionState(ctx, &mut session_state), NO_ERR);
            assert_eq!(session_state, SESSION_STATE_ABORTED);

            let mut peer_trust: CFTypeRef = std::ptr::null();
            assert_eq!(SSLCopyPeerTrust(ctx, &mut peer_trust), NO_ERR);
            assert!(!peer_trust.is_null());
            assert_eq!(trust::SecTrustGetCertificateCount(peer_trust), 1);
            corefoundation::api::CFRelease(peer_trust);
            corefoundation::api::CFRelease(ctx);
        }
    }
}

exports::exports! {
    functions {
        "SSLGetTypeID" => SSLGetTypeID,
        "SSLCreateContext" => SSLCreateContext,
        "SSLSetIOFuncs" => SSLSetIOFuncs,
        "SSLSetConnection" => SSLSetConnection,
        "SSLSetPeerDomainName" => SSLSetPeerDomainName,
        "SSLSetPeerID" => SSLSetPeerID,
        "SSLSetProtocolVersionMin" => SSLSetProtocolVersionMin,
        "SSLSetProtocolVersionMax" => SSLSetProtocolVersionMax,
        "SSLSetSessionOption" => SSLSetSessionOption,
        "SSLGetNumberSupportedCiphers" => SSLGetNumberSupportedCiphers,
        "SSLGetSupportedCiphers" => SSLGetSupportedCiphers,
        "SSLSetEnabledCiphers" => SSLSetEnabledCiphers,
        "SSLSetCertificate" => SSLSetCertificate,
        "SSLHandshake" => SSLHandshake,
        "SSLRead" => SSLRead,
        "SSLWrite" => SSLWrite,
        "SSLClose" => SSLClose,
        "SSLGetSessionState" => SSLGetSessionState,
        "SSLGetBufferedReadSize" => SSLGetBufferedReadSize,
        "SSLGetNegotiatedCipher" => SSLGetNegotiatedCipher,
        "SSLGetNegotiatedProtocolVersion" => SSLGetNegotiatedProtocolVersion,
        "SSLCopyPeerTrust" => SSLCopyPeerTrust,
    }
}
