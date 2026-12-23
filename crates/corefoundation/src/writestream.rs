//! `CFWriteStream` over a file, toll-free bridged with `NSOutputStream` as on
//! macOS: one object is both, so a stream made with either API can be handed to
//! the other. The write half of [`crate::stream`], built the same way.
//!
//! Only the synchronous half is here, for the reason the read half gives: a
//! stream that is never scheduled on a run loop writes synchronously on macOS
//! too, and `CFWriteStreamSetClient` and run-loop scheduling are not provided.
//!
//! `CFWriteStreamCreateWithFile` names a file that is created if it does not
//! exist and truncated if it does, as Apple's is, and nothing touches the disk
//! until `CFWriteStreamOpen`.

// The C spellings are the interface; renaming them would only hide it.
#![allow(non_snake_case)]

use std::ffi::c_void;
use std::io::Write;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use crate::api::{Boolean, CFAllocatorRef};
use crate::base::{CFIndex, CFTypeID, CFTypeRef};
use crate::stream::Status;

struct State {
    path: std::path::PathBuf,
    /// Whether opening adds to the file instead of replacing it:
    /// `+outputStreamWithFileAtPath:append:YES`.
    append: bool,
    status: Status,
    file: Option<std::fs::File>,
    errno: i32,
}

#[repr(C)]
struct Body {
    isa: *const Class,
    state: *mut State,
}

/// `__NSCFOutputStream`, the concrete class under `NSOutputStream`.
pub fn class() -> &'static Class {
    static CLASS: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let ptr = *CLASS.get_or_init(|| {
        let stream = crate::base::abstract_class(c"NSStream", None);
        let output = crate::base::abstract_class(c"NSOutputStream", Some(stream));
        crate::base::note_type_class(output);
        let class = crate::base::register(
            c"__NSCFOutputStream",
            Some(output),
            size_of::<Body>(),
            false,
        );
        install_methods(output, class);
        objc::class::ptr(class) as usize
    });
    // SAFETY: the cell holds a pointer to a class this function registered.
    unsafe { objc::class::from_ptr(ptr as *const Class).expect("a class") }
}

/// A new stream at +1 over `path`, not yet open.
fn new(path: std::path::PathBuf, append: bool) -> CFTypeRef {
    // SAFETY: `Body` begins with `isa` and is the layout `class` was registered
    // with.
    let body: *mut Body = unsafe { crate::base::allocate(class()) };
    if body.is_null() {
        return std::ptr::null();
    }
    // SAFETY: a live instance whose state word is ours to fill in.
    unsafe { set_path(body, path, append) };
    body as CFTypeRef
}

/// # Safety
///
/// `body` is a live `__NSCFOutputStream` with no state yet.
unsafe fn set_path(body: *mut Body, path: std::path::PathBuf, append: bool) {
    let state = Box::new(State {
        path,
        append,
        status: Status::NotOpen,
        file: None,
        errno: 0,
    });
    // SAFETY: the caller's.
    unsafe { (*body).state = Box::into_raw(state) };
}

/// The state of `stream`, if it is an initialized stream of this runtime.
///
/// # Safety
///
/// `stream` must be null or an object this runtime allocated, and no other
/// reference to its state may be live.
unsafe fn state<'a>(stream: CFTypeRef) -> Option<&'a mut State> {
    if !unsafe { crate::base::is_kind_of(stream, class()) } {
        return None;
    }
    // SAFETY: an instance of `class()` is a `Body`.
    unsafe { (*(stream as *mut Body)).state.as_mut() }
}

impl State {
    fn open(&mut self) -> bool {
        if self.status != Status::NotOpen {
            return false;
        }
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true);
        match self.append {
            // Append as Apple's does: what the file already holds stays and the
            // first write lands after it.
            true => options.append(true),
            false => options.truncate(true),
        };
        match options.open(&self.path) {
            Ok(file) => {
                self.file = Some(file);
                self.status = Status::Open;
            }
            Err(e) => {
                self.errno = e.raw_os_error().unwrap_or(libc::EIO);
                self.status = Status::Error;
            }
        }
        self.status == Status::Open
    }

    /// `CFWriteStreamWrite`'s answer: bytes written, or -1 when the stream is
    /// not open or the write failed before any byte went out.
    fn write(&mut self, buffer: &[u8]) -> CFIndex {
        match self.status {
            Status::Open => {}
            _ => return -1,
        }
        let file = self.file.as_mut().expect("an open file stream has a file");
        let mut written = 0;
        while written < buffer.len() {
            match file.write(&buffer[written..]) {
                Ok(0) => break,
                Ok(n) => written += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.errno = e.raw_os_error().unwrap_or(libc::EIO);
                    self.status = Status::Error;
                    return match written {
                        0 => -1,
                        n => n as CFIndex,
                    };
                }
            }
        }
        written as CFIndex
    }

    fn close(&mut self) {
        self.file = None;
        if self.status != Status::NotOpen {
            self.status = Status::Closed;
        }
    }
}

/// The stream's error as a new `NSError` in `NSPOSIXErrorDomain`, or null.
fn copy_error(state: &State) -> CFTypeRef {
    if state.status != Status::Error {
        return std::ptr::null();
    }
    crate::stream::error_object(state.errno)
}

/// `CFTypeID CFWriteStreamGetTypeID(void)`
pub unsafe extern "C" fn CFWriteStreamGetTypeID() -> CFTypeID {
    crate::base::type_id_of(class())
}

/// `CFWriteStreamRef CFWriteStreamCreateWithFile(CFAllocatorRef, CFURLRef)`
///
/// Null unless `url` is a `file:` URL. The file is created and truncated by
/// `CFWriteStreamOpen`, so a missing directory is that call's error, as on
/// macOS.
///
/// # Safety
///
/// `url` is null or an object this runtime allocated.
pub unsafe extern "C" fn CFWriteStreamCreateWithFile(
    _allocator: CFAllocatorRef,
    url: CFTypeRef,
) -> CFTypeRef {
    // SAFETY: the caller's.
    let Some(path) = (unsafe { crate::url::as_url(url) }).and_then(|u| u.file_path()) else {
        return std::ptr::null();
    };
    new(prefix::ns::host_path(&path), false)
}

/// `Boolean CFWriteStreamOpen(CFWriteStreamRef)`
///
/// # Safety
///
/// `stream` is null or an object this runtime allocated.
pub unsafe extern "C" fn CFWriteStreamOpen(stream: CFTypeRef) -> Boolean {
    // SAFETY: the caller's.
    unsafe { state(stream) }.is_some_and(State::open) as Boolean
}

/// `void CFWriteStreamClose(CFWriteStreamRef)`
///
/// # Safety
///
/// `stream` is null or an object this runtime allocated.
pub unsafe extern "C" fn CFWriteStreamClose(stream: CFTypeRef) {
    // SAFETY: the caller's.
    if let Some(state) = unsafe { state(stream) } {
        state.close();
    }
}

/// `CFIndex CFWriteStreamWrite(CFWriteStreamRef, const UInt8 *buffer, CFIndex length)`
///
/// # Safety
///
/// `stream` is null or an object this runtime allocated; `buffer` is readable
/// for `length` bytes.
pub unsafe extern "C" fn CFWriteStreamWrite(
    stream: CFTypeRef,
    buffer: *const u8,
    length: CFIndex,
) -> CFIndex {
    // SAFETY: the caller's.
    let Some(state) = (unsafe { state(stream) }) else {
        return -1;
    };
    let Ok(length) = usize::try_from(length) else {
        return -1;
    };
    if length == 0 {
        return 0;
    }
    if buffer.is_null() {
        return -1;
    }
    // SAFETY: the caller's.
    state.write(unsafe { std::slice::from_raw_parts(buffer, length) })
}

/// `CFStreamStatus CFWriteStreamGetStatus(CFWriteStreamRef)`
///
/// # Safety
///
/// `stream` is null or an object this runtime allocated.
pub unsafe extern "C" fn CFWriteStreamGetStatus(stream: CFTypeRef) -> CFIndex {
    // SAFETY: the caller's.
    unsafe { state(stream) }.map_or(Status::Error, |s| s.status) as CFIndex
}

/// `Boolean CFWriteStreamCanAcceptBytes(CFWriteStreamRef)`
///
/// An open file stream can always accept bytes without blocking, as on macOS:
/// the write itself says whether the disk took them.
///
/// # Safety
///
/// `stream` is null or an object this runtime allocated.
pub unsafe extern "C" fn CFWriteStreamCanAcceptBytes(stream: CFTypeRef) -> Boolean {
    // SAFETY: the caller's.
    unsafe { state(stream) }.is_some_and(|s| s.status == Status::Open) as Boolean
}

/// `CFErrorRef CFWriteStreamCopyError(CFWriteStreamRef)`
///
/// # Safety
///
/// `stream` is null or an object this runtime allocated.
pub unsafe extern "C" fn CFWriteStreamCopyError(stream: CFTypeRef) -> CFTypeRef {
    // SAFETY: the caller's.
    unsafe { state(stream) }.map_or(std::ptr::null(), |s| copy_error(s))
}

// `NSOutputStream`, which is the same object.

/// `+[NSOutputStream allocWithZone:]`: the class cluster's concrete class, as
/// for `alloc`; a guest's own subclass allocates itself.
unsafe extern "C" fn alloc_with_zone(receiver: Id, _sel: Sel, _zone: *mut c_void) -> Id {
    let output = objc::class::lookup(c"NSOutputStream").expect("registered with the stream class");
    if receiver != objc::class::ptr(output) as Id {
        // SAFETY: `receiver` is a class: this is a class method.
        let class = unsafe { objc::class::from_ptr(receiver as *const Class) }.expect("a class");
        return objc::object::create_instance(class, 0);
    }
    objc::object::create_instance(class(), 0)
}

unsafe extern "C" fn alloc(receiver: Id, sel: Sel) -> Id {
    // SAFETY: as `allocWithZone:`, which ignores the zone.
    unsafe { alloc_with_zone(receiver, sel, std::ptr::null_mut()) }
}

/// Initialize `receiver` with `path` and an open policy, or release it and
/// answer nil if it is not an uninitialized stream of this runtime.
///
/// # Safety
///
/// `receiver` is null or an object this runtime allocated, at +1.
unsafe fn init_with(receiver: Id, path: Option<std::path::PathBuf>, append: bool) -> Id {
    let fresh = unsafe { crate::base::is_kind_of(receiver as CFTypeRef, class()) }
        // SAFETY: an instance of `class()` is a `Body`.
        && unsafe { (*(receiver as *mut Body)).state.is_null() };
    match (fresh, path) {
        (true, Some(path)) => {
            // SAFETY: checked just above.
            unsafe { set_path(receiver as *mut Body, path, append) };
            receiver
        }
        _ => {
            objc::arc::release(receiver);
            std::ptr::null_mut()
        }
    }
}

/// The host path of an `NSString` guest path.
///
/// # Safety
///
/// `path` is null or an object this runtime allocated.
unsafe fn host_path_of(path: Id) -> Option<std::path::PathBuf> {
    // SAFETY: the caller's.
    let text = unsafe { crate::string::as_string(path as CFTypeRef) }?.utf8();
    let text = String::from_utf8(text).ok()?;
    Some(prefix::ns::host_path(&text))
}

unsafe extern "C" fn init_with_file_at_path(receiver: Id, _sel: Sel, path: Id) -> Id {
    // SAFETY: a message's receiver and argument are null or live objects.
    unsafe { init_with(receiver, host_path_of(path), false) }
}

unsafe extern "C" fn init_with_file_at_path_append(
    receiver: Id,
    _sel: Sel,
    path: Id,
    append: i8,
) -> Id {
    // SAFETY: as above; the flag is `BOOL`, which is never wider than a byte.
    unsafe { init_with(receiver, host_path_of(path), append != 0) }
}

unsafe extern "C" fn init_with_url(receiver: Id, _sel: Sel, url: Id) -> Id {
    // SAFETY: as above.
    let path = unsafe { crate::url::as_url(url as CFTypeRef) }.and_then(|u| u.file_path());
    // SAFETY: as above.
    unsafe { init_with(receiver, path.map(|p| prefix::ns::host_path(&p)), false) }
}

unsafe extern "C" fn init_with_url_append(receiver: Id, _sel: Sel, url: Id, append: i8) -> Id {
    // SAFETY: as above.
    let path = unsafe { crate::url::as_url(url as CFTypeRef) }.and_then(|u| u.file_path());
    // SAFETY: as above.
    unsafe {
        init_with(
            receiver,
            path.map(|p| prefix::ns::host_path(&p)),
            append != 0,
        )
    }
}

/// `+outputStreamWith...:`: `-initWith...:` on a new instance, autoreleased.
fn convenience(receiver: Id, init: unsafe extern "C" fn(Id, Sel, Id) -> Id, arg: Id) -> Id {
    // SAFETY: `receiver` is the class the message went to.
    let object = unsafe { alloc(receiver, objc::sel::get("alloc")) };
    // SAFETY: a fresh instance at +1, and the argument the caller passed.
    let object = unsafe { init(object, objc::sel::get("init"), arg) };
    objc::arc::autorelease(object)
}

/// The `...:append:` form, whose initializer takes one more argument.
fn convenience_append(
    receiver: Id,
    init: unsafe extern "C" fn(Id, Sel, Id, i8) -> Id,
    arg: Id,
    append: i8,
) -> Id {
    // SAFETY: `receiver` is the class the message went to.
    let object = unsafe { alloc(receiver, objc::sel::get("alloc")) };
    // SAFETY: a fresh instance at +1, and the arguments the caller passed.
    let object = unsafe { init(object, objc::sel::get("init"), arg, append) };
    objc::arc::autorelease(object)
}

unsafe extern "C" fn stream_with_file_at_path(receiver: Id, _sel: Sel, path: Id) -> Id {
    convenience(receiver, init_with_file_at_path, path)
}

unsafe extern "C" fn stream_with_file_at_path_append(
    receiver: Id,
    _sel: Sel,
    path: Id,
    append: i8,
) -> Id {
    convenience_append(receiver, init_with_file_at_path_append, path, append)
}

unsafe extern "C" fn stream_with_url(receiver: Id, _sel: Sel, url: Id) -> Id {
    convenience(receiver, init_with_url, url)
}

unsafe extern "C" fn stream_with_url_append(receiver: Id, _sel: Sel, url: Id, append: i8) -> Id {
    convenience_append(receiver, init_with_url_append, url, append)
}

unsafe extern "C" fn open(receiver: Id, _sel: Sel) {
    // SAFETY: the receiver of a message to this class.
    unsafe { CFWriteStreamOpen(receiver as CFTypeRef) };
}

unsafe extern "C" fn close(receiver: Id, _sel: Sel) {
    // SAFETY: as above.
    unsafe { CFWriteStreamClose(receiver as CFTypeRef) };
}

unsafe extern "C" fn write(receiver: Id, _sel: Sel, buffer: *const u8, length: usize) -> isize {
    // SAFETY: as above; `-write:maxLength:`'s buffer contract is
    // `CFWriteStreamWrite`'s.
    unsafe { CFWriteStreamWrite(receiver as CFTypeRef, buffer, length as CFIndex) }
}

unsafe extern "C" fn has_space_available(receiver: Id, _sel: Sel) -> bool {
    // SAFETY: as above.
    unsafe { CFWriteStreamCanAcceptBytes(receiver as CFTypeRef) != 0 }
}

unsafe extern "C" fn stream_status(receiver: Id, _sel: Sel) -> usize {
    // SAFETY: as above.
    unsafe { CFWriteStreamGetStatus(receiver as CFTypeRef) as usize }
}

unsafe extern "C" fn stream_error(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: as above.
    objc::arc::autorelease(unsafe { CFWriteStreamCopyError(receiver as CFTypeRef) } as Id)
}

unsafe extern "C" fn dealloc(receiver: Id, _sel: Sel) {
    // SAFETY: `-dealloc` is reached with the last reference gone, and the
    // receiver is a `Body` whose state, if any, came from `Box::into_raw`.
    unsafe {
        let body = receiver as *mut Body;
        if !(*body).state.is_null() {
            drop(Box::from_raw((*body).state));
            (*body).state = std::ptr::null_mut();
        }
        objc::arc::finalize(receiver);
    }
}

fn install_methods(output: &'static Class, concrete: &'static Class) {
    let meta = output.metaclass();
    for (sel, imp, types) in [
        ("alloc", alloc as *const c_void, c"@16@0:8"),
        (
            "allocWithZone:",
            alloc_with_zone as *const c_void,
            c"@24@0:8^v16",
        ),
        (
            "outputStreamWithFileAtPath:",
            stream_with_file_at_path as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "outputStreamWithFileAtPath:append:",
            stream_with_file_at_path_append as *const c_void,
            c"@28@0:8@16c24",
        ),
        (
            "outputStreamWithURL:",
            stream_with_url as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "outputStreamWithURL:append:",
            stream_with_url_append as *const c_void,
            c"@28@0:8@16c24",
        ),
    ] {
        meta.replace_method(objc::sel::get(sel), imp, types);
    }
    for (sel, imp, types) in [
        (
            "initWithFileAtPath:",
            init_with_file_at_path as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "initToFileAtPath:append:",
            init_with_file_at_path_append as *const c_void,
            c"@28@0:8@16c24",
        ),
        (
            "initWithURL:",
            init_with_url as *const c_void,
            c"@24@0:8@16",
        ),
        (
            "initWithURL:append:",
            init_with_url_append as *const c_void,
            c"@28@0:8@16c24",
        ),
        ("open", open as *const c_void, c"v16@0:8"),
        ("close", close as *const c_void, c"v16@0:8"),
        ("write:maxLength:", write as *const c_void, c"q32@0:8*16Q24"),
        (
            "hasSpaceAvailable",
            has_space_available as *const c_void,
            c"B16@0:8",
        ),
        ("streamStatus", stream_status as *const c_void, c"Q16@0:8"),
        ("streamError", stream_error as *const c_void, c"@16@0:8"),
        ("dealloc", dealloc as *const c_void, c"v16@0:8"),
    ] {
        concrete.replace_method(objc::sel::get(sel), imp, types);
    }
}

exports::exports! {
    functions {
        "CFWriteStreamGetTypeID" => CFWriteStreamGetTypeID,
        "CFWriteStreamCreateWithFile" => CFWriteStreamCreateWithFile,
        "CFWriteStreamOpen" => CFWriteStreamOpen,
        "CFWriteStreamClose" => CFWriteStreamClose,
        "CFWriteStreamWrite" => CFWriteStreamWrite,
        "CFWriteStreamGetStatus" => CFWriteStreamGetStatus,
        "CFWriteStreamCanAcceptBytes" => CFWriteStreamCanAcceptBytes,
        "CFWriteStreamCopyError" => CFWriteStreamCopyError,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("rosemary-writestream-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("a scratch directory");
        dir.join(name)
    }

    #[test]
    fn a_file_stream_writes_its_bytes_and_closes() {
        crate::bootstrap();
        let file = scratch("round-trip");
        let url = crate::url::new_file_url(file.to_str().expect("a UTF-8 path"), false);
        // SAFETY: a file URL this test made.
        let stream = unsafe { CFWriteStreamCreateWithFile(std::ptr::null(), url) };
        assert!(!stream.is_null());
        let bytes = b"twelve bytes";
        // SAFETY: a stream this test made, and a readable buffer.
        unsafe {
            assert_eq!(CFWriteStreamGetStatus(stream), Status::NotOpen as CFIndex);
            assert_eq!(CFWriteStreamCanAcceptBytes(stream), 0);
            assert_eq!(
                CFWriteStreamWrite(stream, bytes.as_ptr(), bytes.len() as CFIndex),
                -1
            );
            assert_eq!(CFWriteStreamOpen(stream), 1);
            assert_eq!(CFWriteStreamGetStatus(stream), Status::Open as CFIndex);
            assert_eq!(CFWriteStreamCanAcceptBytes(stream), 1);
            assert_eq!(
                CFWriteStreamWrite(stream, bytes.as_ptr(), bytes.len() as CFIndex),
                bytes.len() as CFIndex
            );
            assert_eq!(CFWriteStreamGetStatus(stream), Status::Open as CFIndex);
            assert!(CFWriteStreamCopyError(stream).is_null());
            CFWriteStreamClose(stream);
            assert_eq!(CFWriteStreamGetStatus(stream), Status::Closed as CFIndex);
            assert_eq!(CFWriteStreamCanAcceptBytes(stream), 0);
            crate::api::CFRelease(stream);
            crate::api::CFRelease(url);
        }
        assert_eq!(std::fs::read(&file).expect("the file written"), bytes);
        let _ = std::fs::remove_file(&file);
    }

    /// The second writer to a path truncates what the first left, as Apple's
    /// `initWithFileAtPath:` does.
    #[test]
    fn opening_an_existing_file_truncates_it() {
        crate::bootstrap();
        let file = scratch("truncate");
        std::fs::write(&file, b"a much longer old content").expect("an existing file");
        let url = crate::url::new_file_url(file.to_str().expect("a UTF-8 path"), false);
        // SAFETY: a file URL this test made.
        let stream = unsafe { CFWriteStreamCreateWithFile(std::ptr::null(), url) };
        // SAFETY: a stream this test made.
        unsafe {
            assert_eq!(CFWriteStreamOpen(stream), 1);
            assert_eq!(CFWriteStreamWrite(stream, b"new".as_ptr(), 3), 3);
            CFWriteStreamClose(stream);
            crate::api::CFRelease(stream);
            crate::api::CFRelease(url);
        }
        assert_eq!(std::fs::read(&file).expect("the file written"), b"new");
        let _ = std::fs::remove_file(&file);
    }

    /// A path whose directory does not exist opens nothing, and leaves the
    /// stream in the error state with the errno that stopped it.
    #[test]
    fn a_missing_directory_fails_to_open_with_its_errno() {
        crate::bootstrap();
        let url = crate::url::new_file_url("/nonexistent/rosemary-writestream/file", false);
        // SAFETY: a file URL this test made, and the stream made from it.
        unsafe {
            let stream = CFWriteStreamCreateWithFile(std::ptr::null(), url);
            assert!(!stream.is_null(), "the file is only looked for at open");
            assert_eq!(CFWriteStreamOpen(stream), 0);
            assert_eq!(CFWriteStreamGetStatus(stream), Status::Error as CFIndex);
            assert_eq!(CFWriteStreamCanAcceptBytes(stream), 0);
            let state = state(stream).expect("a stream");
            assert_eq!(state.errno, libc::ENOENT);
            assert_eq!(CFWriteStreamWrite(stream, b"x".as_ptr(), 1), -1);
            crate::api::CFRelease(stream);
            crate::api::CFRelease(url);
        }
    }

    /// A stream made by Foundation's `NSOutputStream` initializer is the same
    /// object, and writes the same way.
    #[test]
    fn an_output_stream_writes_through_its_objc_interface() {
        crate::bootstrap();
        let file = scratch("objc-interface");
        let path =
            crate::string::from_bytes(file.to_str().expect("a UTF-8 path").as_bytes(), false);
        let output = objc::class::lookup(c"NSOutputStream").expect("registered");
        let sel = objc::sel::get("outputStreamWithFileAtPath:");
        // SAFETY: `+outputStreamWithFileAtPath:` is `id (Class, SEL, id)`.
        let object = unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Id) -> Id =
                std::mem::transmute(objc::msg::entry());
            send(objc::class::ptr(output) as Id, sel, path as Id)
        };
        assert!(!object.is_null());
        // SAFETY: a live object this test made, and a readable buffer.
        unsafe {
            assert_eq!(CFWriteStreamOpen(object as CFTypeRef), 1);
            let sel = objc::sel::get("write:maxLength:");
            let send: unsafe extern "C" fn(Id, Sel, *const u8, usize) -> isize =
                std::mem::transmute(objc::msg::entry());
            let bytes = b"objc bytes";
            assert_eq!(
                send(object, sel, bytes.as_ptr(), bytes.len()),
                bytes.len() as isize
            );
            let sel = objc::sel::get("hasSpaceAvailable");
            let ask: unsafe extern "C" fn(Id, Sel) -> bool =
                std::mem::transmute(objc::msg::entry());
            assert!(ask(object, sel));
            CFWriteStreamClose(object as CFTypeRef);
            crate::api::CFRelease(object as CFTypeRef);
            crate::api::CFRelease(path);
        }
        assert_eq!(
            std::fs::read(&file).expect("the file written"),
            b"objc bytes"
        );
        let _ = std::fs::remove_file(&file);
    }

    #[test]
    fn init_to_file_at_path_uses_the_sdk_selector() {
        crate::bootstrap();
        let file = scratch("sdk-init");
        std::fs::write(&file, b"old").expect("an existing file");
        let path = crate::string::from_bytes(file.to_str().unwrap().as_bytes(), false) as Id;
        let output = objc::class::lookup(c"NSOutputStream").expect("registered");
        let object = unsafe {
            let send: unsafe extern "C" fn(Id, Sel) -> Id = std::mem::transmute(objc::msg::entry());
            send(objc::class::ptr(output) as Id, objc::sel::get("alloc"))
        };
        let stream = unsafe {
            let send: unsafe extern "C" fn(Id, Sel, Id, i8) -> Id =
                std::mem::transmute(objc::msg::entry());
            send(object, objc::sel::get("initToFileAtPath:append:"), path, 1)
        };
        assert!(!stream.is_null());
        unsafe {
            assert_eq!(CFWriteStreamOpen(stream as CFTypeRef), 1);
            assert_eq!(
                CFWriteStreamWrite(stream as CFTypeRef, b"+new".as_ptr(), 4),
                4
            );
            CFWriteStreamClose(stream as CFTypeRef);
            crate::api::CFRelease(stream as CFTypeRef);
        }
        objc::arc::release(path);
        assert_eq!(std::fs::read(&file).unwrap(), b"old+new");
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn non_file_urls_make_no_stream() {
        crate::bootstrap();
        let url = crate::url::new("https://example.com/file");
        // SAFETY: a URL this test made.
        unsafe {
            assert!(CFWriteStreamCreateWithFile(std::ptr::null(), url).is_null());
            assert!(CFWriteStreamCreateWithFile(std::ptr::null(), std::ptr::null()).is_null());
            crate::api::CFRelease(url);
        }
    }

    #[test]
    fn a_stream_is_an_output_stream() {
        crate::bootstrap();
        let output = objc::class::lookup(c"NSOutputStream").expect("registered");
        assert!(class().chain().any(|k| std::ptr::eq(k, output)));
        // SAFETY: no-arguments class function.
        assert_eq!(
            unsafe { CFWriteStreamGetTypeID() },
            crate::base::type_id(output)
        );
    }

    /// `+outputStreamWithFileAtPath:append:` is the whole point of the flag:
    /// `YES` keeps what the file holds, `NO` replaces it.
    #[test]
    fn the_append_flag_decides_whether_old_bytes_survive() {
        crate::bootstrap();
        let output = objc::class::lookup(c"NSOutputStream").expect("registered");
        for (name, append, expected) in [
            ("append-yes", true, &b"old+new"[..]),
            ("append-no", false, &b"+new"[..]),
        ] {
            let file = scratch(name);
            std::fs::write(&file, b"old").expect("an existing file");
            let path =
                crate::string::from_bytes(file.to_str().expect("a UTF-8 path").as_bytes(), false);
            let class = objc::class::ptr(output) as Id;
            // SAFETY: `+outputStreamWithFileAtPath:append:` is
            // `id (Class, SEL, id, BOOL)`.
            let object = unsafe {
                let send: unsafe extern "C" fn(Id, Sel, Id, i8) -> Id =
                    std::mem::transmute(objc::msg::entry());
                send(
                    class,
                    objc::sel::get("outputStreamWithFileAtPath:append:"),
                    path as Id,
                    append as i8,
                )
            };
            assert!(!object.is_null());
            // SAFETY: a live object this test made, and a readable buffer.
            unsafe {
                assert_eq!(CFWriteStreamOpen(object as CFTypeRef), 1);
                assert_eq!(
                    CFWriteStreamWrite(object as CFTypeRef, b"+new".as_ptr(), 4),
                    4
                );
                CFWriteStreamClose(object as CFTypeRef);
                crate::api::CFRelease(object as CFTypeRef);
                crate::api::CFRelease(path);
            }
            assert_eq!(
                std::fs::read(&file).expect("the file written"),
                expected,
                "{name}"
            );
            let _ = std::fs::remove_file(&file);
        }
    }
}
