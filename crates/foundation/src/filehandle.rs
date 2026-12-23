use std::collections::BTreeMap;
use std::ffi::{c_int, c_void};
use std::io::{Read, Seek, SeekFrom, Write};
use std::mem::ManuallyDrop;
use std::os::fd::{FromRawFd, IntoRawFd};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};

use crate::notification::WeakObserver;

use objc::class::Class;
use objc::object::Id;
use objc::sel::Sel;

use corefoundation::base::CFTypeRef;
use corefoundation::callbacks::Policy;
use corefoundation::collections::Number;

use crate::boxed::{contents, contents_ref, fill, make, register};
use crate::define::{class_methods, methods};

/// `NSFileHandleDataAvailableNotification`, published as data in
/// `crate::STRING_GLOBALS`.
pub const DATA_AVAILABLE_NOTIFICATION: &str = "NSFileHandleDataAvailableNotification";

/// `NSUbiquityIdentityDidChangeNotification`, published as data in
/// `crate::STRING_GLOBALS`.
pub const UBIQUITY_IDENTITY_DID_CHANGE_NOTIFICATION: &str =
    "NSUbiquityIdentityDidChangeNotification";

/// `NSFileHandleReadCompletionNotification`, posted once per
/// `-readInBackgroundAndNotify`.
pub const READ_COMPLETION_NOTIFICATION: &str = "NSFileHandleReadCompletionNotification";

/// `NSFileHandleReadToEndOfFileCompletionNotification`, posted once per
/// `-readToEndOfFileInBackgroundAndNotify`.
pub const READ_TO_END_NOTIFICATION: &str = "NSFileHandleReadToEndOfFileCompletionNotification";

/// `NSFileHandleNotificationDataItem`, the `NSData` in a read notification's
/// `userInfo`.
pub const NOTIFICATION_DATA_ITEM: &str = "NSFileHandleNotificationDataItem";

/// `NSFileHandleError`, the errno in a failed read notification's `userInfo`.
pub const NOTIFICATION_ERROR_KEY: &str = "NSFileHandleError";

/// A monitor wakes at least this often to re-check cancellation, in
/// milliseconds. The wake pipe ends the wait at once; this only bounds the
/// worst case when a byte was somehow missed.
const MONITOR_POLL_MS: c_int = 100;

/// Bytes a background monitor reads from its descriptor at a time.
const MONITOR_READ_CHUNK: usize = 64 * 1024;

/// State shared between a file handle and any background monitors it spawned.
///
/// `Arc`-shared so a monitor can outlive the `&mut Handle` it was started from:
/// only this interior-mutable state crosses to the polling thread, never the
/// boxed contents.
struct State {
    /// The live descriptor, or -1 once closed.
    fd: Mutex<c_int>,
    close_on_dealloc: bool,
    /// Set by `-closeFile` and `Drop`, so a pending monitor stops polling.
    cancelled: AtomicBool,
    /// Read and write ends of a wake pipe, made on demand, so cancellation
    /// reaches a monitor blocked in `poll` at once.
    wake: Mutex<Option<(c_int, c_int)>>,
    /// The one background delivery in flight on this handle, if any: the
    /// serialization point for overlapping reads and for cancellation.
    pending: Mutex<Option<Arc<PendingDelivery>>>,
    /// Serializes synchronous reads and individual monitor read attempts on
    /// this handle, without ever touching the shared descriptor's flags.
    read_lock: Mutex<()>,
}

impl Drop for State {
    fn drop(&mut self) {
        // A handle always clears this first; reclaim anything left so a source
        // can never outlive the state it reports into.
        if let Some(pending) = self
            .pending
            .get_mut()
            .unwrap_or_else(|e| e.into_inner())
            .take()
        {
            pending.source.invalidate();
            for mode in &pending.modes {
                pending.run_loop.remove_source(&pending.source, mode);
            }
            FILE_HANDLE_SOURCES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&pending.token);
        }
        if let Some((read, write)) = *self.wake.get_mut().unwrap_or_else(|e| e.into_inner()) {
            // SAFETY: descriptors this state owns.
            unsafe {
                libc::close(read);
                libc::close(write);
            }
        }
    }
}

impl State {
    /// The descriptor, or -1 once closed.
    fn fd(&self) -> c_int {
        *self.fd.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether the handle is closed and its monitors should stop.
    fn is_cancelled(&self) -> bool {
        self.cancelled.load(Ordering::Acquire)
    }

    /// Mark the handle closed and wake every monitor polling on it.
    fn cancel(&self) {
        self.cancelled.store(true, Ordering::Release);
        let wake = *self.wake.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((_, write)) = wake {
            let byte = 1u8;
            // SAFETY: the nonblocking write end of this state's own wake pipe.
            unsafe { libc::write(write, (&raw const byte).cast(), 1) };
        }
    }
}

/// A descriptor, and the state shared with its background monitors.
struct Handle {
    state: Arc<State>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.state.cancel();
        // Reclaim a delivery the run loop never got to fire, so dropping the
        // last reference never leaks its payload or source.
        drop(take_pending(&self.state));
        if self.state.close_on_dealloc {
            let mut fd = self.state.fd.lock().unwrap_or_else(|e| e.into_inner());
            if *fd >= 0 {
                // Release Darwin descriptor-associated state as well as the host FD.
                // SAFETY: a descriptor this handle owns.
                unsafe { darwin::net::descriptor::close(*fd) };
                *fd = -1;
            }
        }
    }
}

fn make_handle(fd: c_int, close_on_dealloc: bool) -> Handle {
    Handle {
        state: Arc::new(State {
            fd: Mutex::new(fd),
            close_on_dealloc,
            cancelled: AtomicBool::new(false),
            wake: Mutex::new(None),
            pending: Mutex::new(None),
            read_lock: Mutex::new(()),
        }),
    }
}

fn handle_class() -> &'static Class {
    register::<Handle>(c"NSFileHandle", None)
}

/// # Safety
///
/// `object` must be null or an object this runtime allocated.
unsafe fn handle_of<'a>(object: Id) -> Option<&'a Handle> {
    unsafe { contents_ref(object, handle_class()) }
}

/// The descriptor behind a file handle, or `None` for anything else.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
pub unsafe fn descriptor(object: Id) -> Option<c_int> {
    unsafe { handle_of(object) }
        .map(|handle| handle.state.fd())
        .filter(|fd| *fd >= 0)
}

/// Close a handle's descriptor, as `-closeFile` does.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
pub unsafe fn close(object: Id) {
    if let Some(handle) = unsafe { handle_of(object) } {
        handle.state.cancel();
        // Take and reclaim any pending delivery before closing the descriptor.
        drop(take_pending(&handle.state));
        let mut fd = handle.state.fd.lock().unwrap_or_else(|e| e.into_inner());
        if *fd >= 0 {
            // SAFETY: the handle's own descriptor, forgotten below.
            unsafe { darwin::net::descriptor::close(*fd) };
            *fd = -1;
        }
    }
}

fn autoreleased_handle(fd: c_int, close_on_dealloc: bool) -> Id {
    objc::arc::autorelease(make(handle_class(), make_handle(fd, close_on_dealloc)))
}

/// The descriptor as a `File` that never closes it, for std's retrying I/O.
fn file(fd: c_int) -> ManuallyDrop<std::fs::File> {
    // SAFETY: the caller's live descriptor; `ManuallyDrop` leaves it open.
    ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(fd) })
}

/// Apple raises `NSFileHandleOperationException` here. There is no way to
/// raise from this side, so the failure is named and the caller gets nothing.
fn refuse(what: &str, error: &dyn std::fmt::Display) {
    eprintln!("rosemary: foundation: NSFileHandle {what} failed: {error}");
}

fn autoreleased_data(bytes: Vec<u8>) -> Id {
    let data = corefoundation::collections::new_data(bytes);
    // SAFETY: a fresh object.
    unsafe { corefoundation::api::CFAutorelease(data) as Id }
}

//

/// Open a guest path the way the three `+fileHandleFor...AtPath:` do: never
/// creating or truncating, and nil when there is nothing to open.
fn open_at(path: Id, read: bool, write: bool) -> Id {
    if path.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: an `NSString`.
    let guest = String::from_utf8_lossy(&unsafe { crate::string::bytes(path) }).into_owned();
    let opened = std::fs::OpenOptions::new()
        .read(read)
        .write(write)
        .open(prefix::ns::host_path(&guest));
    match opened {
        Ok(file) => autoreleased_handle(file.into_raw_fd(), true),
        Err(_) => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn for_reading_at_path(_class: Id, _sel: Sel, path: Id) -> Id {
    open_at(path, true, false)
}

unsafe extern "C" fn for_writing_at_path(_class: Id, _sel: Sel, path: Id) -> Id {
    open_at(path, false, true)
}

unsafe extern "C" fn for_updating_at_path(_class: Id, _sel: Sel, path: Id) -> Id {
    open_at(path, true, true)
}

unsafe extern "C" fn standard_input(_class: Id, _sel: Sel) -> Id {
    autoreleased_handle(0, false)
}

unsafe extern "C" fn standard_output(_class: Id, _sel: Sel) -> Id {
    autoreleased_handle(1, false)
}

unsafe extern "C" fn standard_error(_class: Id, _sel: Sel) -> Id {
    autoreleased_handle(2, false)
}

unsafe extern "C" fn null_device(_class: Id, _sel: Sel) -> Id {
    match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")
    {
        Ok(file) => autoreleased_handle(file.into_raw_fd(), true),
        Err(_) => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn init_with_descriptor(receiver: Id, _sel: Sel, fd: c_int) -> Id {
    // SAFETY: an instance of a class registered for `Handle`.
    unsafe { fill(receiver, make_handle(fd, false)) };
    receiver
}

unsafe extern "C" fn init_with_descriptor_closing(
    receiver: Id,
    _sel: Sel,
    fd: c_int,
    close_on_dealloc: i8,
) -> Id {
    // SAFETY: an instance of a class registered for `Handle`.
    unsafe { fill(receiver, make_handle(fd, close_on_dealloc != 0)) };
    receiver
}

unsafe extern "C" fn file_descriptor(receiver: Id, _sel: Sel) -> c_int {
    // SAFETY: a file handle.
    unsafe { handle_of(receiver) }.map_or(-1, |handle| handle.state.fd())
}

/// Run `f` on a private duplicate of the handle's descriptor, or answer `None`
/// if the handle is closed. The `fd` lock is held across `F_DUPFD_CLOEXEC`, so a
/// concurrent `-closeFile` can never close the descriptor and let the host reuse
/// its number between the snapshot and the duplicate. `OwnedFd` closes the
/// duplicate after the I/O, even on an early return.
fn with_dup_fd<R>(receiver: Id, f: impl FnOnce(c_int) -> R) -> Option<R> {
    // SAFETY: a file handle.
    let handle = unsafe { handle_of(receiver) }?;
    let dup = {
        let fd = handle.state.fd.lock().unwrap_or_else(|e| e.into_inner());
        if *fd < 0 {
            return None;
        }
        // SAFETY: a live descriptor whose lock this thread holds.
        unsafe { libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 0) }
    };
    if dup < 0 {
        return None;
    }
    // SAFETY: the descriptor just duplicated; `_owned` closes it on drop.
    let _owned = unsafe { std::os::fd::OwnedFd::from_raw_fd(dup) };
    Some(f(dup))
}

/// Like `with_dup_fd`, but holds `read_lock` from the duplicate until the read
/// completes, so a background monitor cannot read behind a synchronous read.
fn with_read_lock<R>(receiver: Id, f: impl FnOnce(c_int) -> R) -> Option<R> {
    // SAFETY: a file handle.
    let handle = unsafe { handle_of(receiver) }?;
    let _guard = handle
        .state
        .read_lock
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    with_dup_fd(receiver, f)
}

unsafe extern "C" fn read_to_end(receiver: Id, _sel: Sel) -> Id {
    let mut bytes = Vec::new();
    match with_read_lock(receiver, |fd| (&*file(fd)).read_to_end(&mut bytes)) {
        Some(Ok(_)) => {}
        Some(Err(error)) => refuse("-readDataToEndOfFile", &error),
        None => refuse("-readDataToEndOfFile", &"the handle is closed"),
    }
    autoreleased_data(bytes)
}

/// `-readDataOfLength:`: up to `length` bytes, fewer only at end of file.
unsafe extern "C" fn read_of_length(receiver: Id, _sel: Sel, length: usize) -> Id {
    let mut bytes = Vec::new();
    match with_read_lock(receiver, |fd| {
        (&*file(fd)).take(length as u64).read_to_end(&mut bytes)
    }) {
        Some(Ok(_)) => {}
        Some(Err(error)) => refuse("-readDataOfLength:", &error),
        None => refuse("-readDataOfLength:", &"the handle is closed"),
    }
    autoreleased_data(bytes)
}

/// `-availableData`: the rest of a regular file, or whatever one read of a
/// pipe or socket brings, which blocks until there is some or it closes.
unsafe extern "C" fn available_data(receiver: Id, _sel: Sel) -> Id {
    let mut bytes = Vec::new();
    let result = with_read_lock(receiver, |fd| {
        let handle = file(fd);
        let regular = handle.metadata().is_ok_and(|meta| meta.is_file());
        match regular {
            true => (&*handle).read_to_end(&mut bytes).map(drop),
            false => {
                bytes.resize(64 * 1024, 0);
                loop {
                    match (&*handle).read(&mut bytes) {
                        Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
                        Ok(read) => {
                            bytes.truncate(read);
                            break Ok(());
                        }
                        Err(error) => {
                            bytes.clear();
                            break Err(error);
                        }
                    }
                }
            }
        }
    });
    match result {
        Some(Ok(())) => {}
        Some(Err(error)) => refuse("-availableData", &error),
        None => refuse("-availableData", &"the handle is closed"),
    }
    autoreleased_data(bytes)
}

unsafe extern "C" fn write_data(receiver: Id, _sel: Sel, data: Id) {
    // SAFETY: an `NSData`, or nil.
    let Some(bytes) = (unsafe { corefoundation::collections::data(data as CFTypeRef) }) else {
        return;
    };
    match with_dup_fd(receiver, |fd| (&*file(fd)).write_all(bytes)) {
        Some(Ok(())) => {}
        Some(Err(error)) => refuse("-writeData:", &error),
        None => refuse("-writeData:", &"the handle is closed"),
    }
}

fn seek(receiver: Id, what: &str, to: SeekFrom) -> u64 {
    match with_dup_fd(receiver, |fd| (&*file(fd)).seek(to)) {
        Some(Ok(offset)) => offset,
        Some(Err(error)) => {
            refuse(what, &error);
            0
        }
        None => {
            refuse(what, &"the handle is closed");
            0
        }
    }
}

unsafe extern "C" fn seek_to_end(receiver: Id, _sel: Sel) -> u64 {
    seek(receiver, "-seekToEndOfFile", SeekFrom::End(0))
}

unsafe extern "C" fn seek_to_offset(receiver: Id, _sel: Sel, offset: u64) {
    seek(receiver, "-seekToFileOffset:", SeekFrom::Start(offset));
}

unsafe extern "C" fn offset_in_file(receiver: Id, _sel: Sel) -> u64 {
    seek(receiver, "-offsetInFile", SeekFrom::Current(0))
}

/// `-truncateFileAtOffset:`, which also leaves the file offset there.
unsafe extern "C" fn truncate_at(receiver: Id, _sel: Sel, offset: u64) {
    match with_dup_fd(receiver, |fd| file(fd).set_len(offset)) {
        Some(Ok(())) => {
            seek(receiver, "-truncateFileAtOffset:", SeekFrom::Start(offset));
        }
        Some(Err(error)) => refuse("-truncateFileAtOffset:", &error),
        None => refuse("-truncateFileAtOffset:", &"the handle is closed"),
    }
}

unsafe extern "C" fn synchronize(receiver: Id, _sel: Sel) {
    if let Some(Err(error)) = with_dup_fd(receiver, |fd| file(fd).sync_all()) {
        refuse("-synchronizeFile", &error);
    }
}

unsafe extern "C" fn close_file(receiver: Id, _sel: Sel) {
    // SAFETY: a file handle.
    unsafe { close(receiver) };
}

//

/// The two ends of a pipe, each a retained file handle.
struct Pipe {
    reading: Id,
    writing: Id,
}

impl Drop for Pipe {
    fn drop(&mut self) {
        objc::arc::release(self.reading);
        objc::arc::release(self.writing);
    }
}

fn pipe_class() -> &'static Class {
    register::<Pipe>(c"NSPipe", None)
}

/// The descriptor the child end of a pipe or file handle gives a spawned
/// process, and the handle the parent closes once it has: a pipe end left
/// open in the parent keeps its reader from ever seeing end of file.
///
/// `input` picks the pipe's reading end, as for a child's standard input.
///
/// # Safety
///
/// `object` must be null or an object this runtime allocated.
pub unsafe fn child_end(object: Id, input: bool) -> Option<(c_int, Option<Id>)> {
    if let Some(pipe) = unsafe { contents::<Pipe>(object, pipe_class()) } {
        let end = if input { pipe.reading } else { pipe.writing };
        return unsafe { descriptor(end) }.map(|fd| (fd, Some(end)));
    }
    unsafe { descriptor(object) }.map(|fd| (fd, None))
}

fn new_pipe() -> Option<Pipe> {
    let mut fds = [0; 2];
    // SAFETY: a writable pair.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    // Only a descriptor given to a child on purpose should reach it.
    for fd in fds {
        // SAFETY: descriptors just made.
        unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    let end = |fd| make(handle_class(), make_handle(fd, true));
    Some(Pipe {
        reading: end(fds[0]),
        writing: end(fds[1]),
    })
}

unsafe extern "C" fn pipe(_class: Id, _sel: Sel) -> Id {
    match new_pipe() {
        Some(pipe) => objc::arc::autorelease(make(pipe_class(), pipe)),
        None => std::ptr::null_mut(),
    }
}

unsafe extern "C" fn pipe_init(receiver: Id, _sel: Sel) -> Id {
    let Some(pipe) = new_pipe() else {
        objc::arc::release(receiver);
        return std::ptr::null_mut();
    };
    // SAFETY: an instance of a class registered for `Pipe`.
    unsafe { fill(receiver, pipe) };
    receiver
}

unsafe extern "C" fn for_reading(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a pipe.
    unsafe { contents::<Pipe>(receiver, pipe_class()) }
        .map_or(std::ptr::null_mut(), |pipe| pipe.reading)
}

unsafe extern "C" fn for_writing(receiver: Id, _sel: Sel) -> Id {
    // SAFETY: a pipe.
    unsafe { contents::<Pipe>(receiver, pipe_class()) }
        .map_or(std::ptr::null_mut(), |pipe| pipe.writing)
}

/// Which background operation a monitor performs when its descriptor is ready.
#[derive(Clone, Copy)]
enum Background {
    WaitForData,
    Read,
    ReadToEnd,
}

impl Background {
    /// The selector, for naming a refusal.
    fn method(self) -> &'static str {
        match self {
            Background::WaitForData => "-waitForDataInBackgroundAndNotify",
            Background::Read => "-readInBackgroundAndNotify",
            Background::ReadToEnd => "-readToEndOfFileInBackgroundAndNotify",
        }
    }
}

/// What a background monitor produced, taken exactly once by the run loop
/// callback or by cancellation.
struct DeliveryPayload {
    kind: Background,
    /// The bytes read, or the errno; `None` for `WaitForData`.
    result: Option<Result<Vec<u8>, c_int>>,
}

/// A pending background delivery: the private source that fires on the
/// caller's run loop, the payload in flight, and a zeroing weak handle.
struct PendingDelivery {
    /// Key into `FILE_HANDLE_SOURCES` so the source callback can reach the
    /// handle's `State` without a strong reference cycle.
    token: usize,
    source: Arc<corefoundation::runloop::Source>,
    run_loop: Arc<corefoundation::runloop::RunLoop>,
    modes: Vec<String>,
    /// A zeroing weak reference: a delivery is dropped, not posted, if the
    /// handle deallocated first, and holding it never keeps `Handle` alive.
    handle: WeakObserver,
    /// The payload, taken once so cancel and fire never double-drop it.
    payload: Mutex<Option<DeliveryPayload>>,
}

// SAFETY: the weak slot is only touched through the ObjC runtime's thread-safe
// weak operations, and is loaded by one callback at a time; everything else is
// `Arc`, `Mutex` or owned data.
unsafe impl Send for PendingDelivery {}
unsafe impl Sync for PendingDelivery {}

/// Tokens for private run loop sources that report back to a live `State`.
/// The source's `info` is the token, so it is never handed to C as a
/// `CFRunLoopSourceRef` and an unpumped loop leaks no `HANDLES`/`OPAQUE` entry.
static NEXT_SOURCE_TOKEN: AtomicUsize = AtomicUsize::new(1);
static FILE_HANDLE_SOURCES: Mutex<BTreeMap<usize, Weak<State>>> = Mutex::new(BTreeMap::new());

/// Take the pending delivery off `state`, detach its source, reclaim its
/// payload, and answer the reference so it can be dropped. Shared by
/// `-closeFile`, `Drop` and the spawn-failure path.
fn take_pending(state: &State) -> Option<Arc<PendingDelivery>> {
    let pending = state
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(pending) = &pending {
        pending.source.invalidate();
        for mode in &pending.modes {
            pending.run_loop.remove_source(&pending.source, mode);
        }
        // `remove_source` alone does not interrupt a loop already sleeping in
        // `-runMode:beforeDate:`, so wake every loop this delivery was on.
        pending.run_loop.wake();
        FILE_HANDLE_SOURCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&pending.token);
        let _ = pending
            .payload
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
    }
    pending
}

/// Post a delivery's notification, on the run loop thread. Call inside
/// `darwin::call_as_darwin!` and an autorelease pool.
fn deliver(kind: Background, result: Option<Result<Vec<u8>, c_int>>, handle: Id) {
    match kind {
        Background::WaitForData => {
            crate::notification::post(DATA_AVAILABLE_NOTIFICATION, handle, std::ptr::null_mut())
        }
        Background::Read => {
            let info = user_info(result);
            crate::notification::post(READ_COMPLETION_NOTIFICATION, handle, info);
            objc::arc::release(info);
        }
        Background::ReadToEnd => {
            let info = user_info(result);
            crate::notification::post(READ_TO_END_NOTIFICATION, handle, info);
            objc::arc::release(info);
        }
    }
}

/// Build the `userInfo` dictionary a read notification carries: the data, and
/// the errno under `NSFileHandleError` when the read failed.
fn user_info(result: Option<Result<Vec<u8>, c_int>>) -> Id {
    let (bytes, error) = match result {
        Some(Ok(bytes)) => (bytes, None),
        Some(Err(errno)) => (Vec::new(), Some(errno)),
        None => (Vec::new(), None),
    };
    let key = crate::string::from_str(NOTIFICATION_DATA_ITEM);
    let data = corefoundation::collections::new_data(bytes);
    let mut pairs: Vec<(CFTypeRef, CFTypeRef)> = vec![(key as CFTypeRef, data)];
    let mut error_key: Id = std::ptr::null_mut();
    let mut error_number: CFTypeRef = std::ptr::null_mut();
    if let Some(errno) = error {
        error_key = crate::string::from_str(NOTIFICATION_ERROR_KEY);
        error_number = corefoundation::collections::new_number(Number::Integer(i64::from(errno)));
        pairs.push((error_key as CFTypeRef, error_number));
    }
    let info = corefoundation::collections::new_dictionary(
        &pairs,
        Policy::from_type_callbacks(),
        Policy::from_type_callbacks(),
        false,
    );
    // The dictionary retained its members; drop this function's references.
    objc::arc::release(key);
    objc::arc::release(data as Id);
    if !error_key.is_null() {
        objc::arc::release(error_key);
    }
    if !error_number.is_null() {
        objc::arc::release(error_number as Id);
    }
    info as Id
}

/// The state's wake pipe, made on first use.
fn wake_pipe(state: &State) -> Option<(c_int, c_int)> {
    let mut slot = state.wake.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(fds) = *slot {
        return Some(fds);
    }
    let mut fds = [0; 2];
    // SAFETY: a writable pair.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return None;
    }
    for fd in fds {
        // SAFETY: descriptors just made.
        unsafe {
            libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            libc::fcntl(fd, libc::F_SETFL, libc::O_NONBLOCK);
        }
    }
    *slot = Some((fds[0], fds[1]));
    Some((fds[0], fds[1]))
}

/// Wait until `fd` is readable, or the monitor is cancelled; `None` if
/// cancelled, else `Some(hup)` for the descriptor's poll hangup bit.
fn wait_readable(fd: c_int, state: &State, wake_read: c_int) -> Option<bool> {
    loop {
        if state.is_cancelled() {
            return None;
        }
        let mut fds = [
            libc::pollfd {
                fd,
                events: libc::POLLIN,
                revents: 0,
            },
            libc::pollfd {
                fd: wake_read,
                events: libc::POLLIN,
                revents: 0,
            },
        ];
        // SAFETY: two live pollfds and a bounded timeout.
        let ready = unsafe { libc::poll(fds.as_mut_ptr(), 2, MONITOR_POLL_MS) };
        if ready < 0 {
            if std::io::Error::last_os_error().kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return None;
        }
        if ready == 0 {
            continue;
        }
        if fds[1].revents != 0 {
            return None;
        }
        if fds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR) != 0 {
            return Some(fds[0].revents & libc::POLLHUP != 0);
        }
    }
}

/// Descriptor class that decides how a monitor performs a nonblocking read.
#[derive(Clone, Copy)]
enum FdKind {
    Regular,
    Socket,
    Pipe,
    Other,
}

fn fd_kind(fd: c_int) -> FdKind {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    if unsafe { libc::fstat(fd, &mut st) } != 0 {
        return FdKind::Other;
    }
    match st.st_mode & libc::S_IFMT {
        libc::S_IFREG => FdKind::Regular,
        libc::S_IFSOCK => FdKind::Socket,
        libc::S_IFIFO => FdKind::Pipe,
        _ => FdKind::Other,
    }
}

/// Private nonblocking pipe used to move bytes out of a pipe without touching
/// the source descriptor's shared `O_NONBLOCK` status flag.
#[cfg(target_os = "linux")]
struct ScratchPipe {
    read: c_int,
    write: c_int,
}

#[cfg(target_os = "linux")]
impl ScratchPipe {
    fn new() -> Option<Self> {
        let mut fds = [0; 2];
        // SAFETY: a writable pair.
        if unsafe { libc::pipe2(fds.as_mut_ptr(), libc::O_NONBLOCK | libc::O_CLOEXEC) } != 0 {
            return None;
        }
        Some(Self {
            read: fds[0],
            write: fds[1],
        })
    }
}

#[cfg(target_os = "linux")]
impl Drop for ScratchPipe {
    fn drop(&mut self) {
        // SAFETY: descriptors this guard owns.
        unsafe {
            libc::close(self.read);
            libc::close(self.write);
        }
    }
}

/// One atomic nonblocking pipe read via a private scratch pipe. `None` means
/// readiness was drained before `splice` ran, so the caller returns to `poll`.
#[cfg(target_os = "linux")]
fn read_pipe_chunk(fd: c_int, buf: &mut [u8], _hup: bool) -> Option<Result<usize, c_int>> {
    let Some(scratch) = ScratchPipe::new() else {
        return Some(Err(std::io::Error::last_os_error()
            .raw_os_error()
            .unwrap_or(0)));
    };
    let n = loop {
        // SAFETY: two live descriptors and at most `buf.len()` bytes spliced.
        let n = unsafe {
            libc::splice(
                fd,
                std::ptr::null_mut(),
                scratch.write,
                std::ptr::null_mut(),
                buf.len(),
                libc::SPLICE_F_NONBLOCK,
            )
        };
        if n >= 0 {
            break n as usize;
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => return None,
            _ => return Some(Err(error.raw_os_error().unwrap_or(0))),
        }
    };
    if n == 0 {
        return Some(Ok(0));
    }
    let mut filled = 0;
    while filled < n {
        // SAFETY: `buf` has room for `n - filled` spliced bytes.
        let got = unsafe {
            libc::read(
                scratch.read,
                buf.as_mut_ptr().add(filled).cast(),
                n - filled,
            )
        };
        if got <= 0 {
            let error = std::io::Error::last_os_error();
            return Some(Err(error.raw_os_error().unwrap_or(0)));
        }
        filled += got as usize;
    }
    Some(Ok(n))
}

/// `FIONREAD`-based pipe read for platforms without `splice`.
#[cfg(not(target_os = "linux"))]
fn read_pipe_chunk(fd: c_int, buf: &mut [u8], hup: bool) -> Option<Result<usize, c_int>> {
    // FIXME (ACCURACY): without O_NONBLOCK on the shared descriptor, an
    // external alias draining the pipe after FIONREAD can still block `read`.
    let mut avail: c_int = 0;
    // SAFETY: `avail` is a writable c_int for FIONREAD.
    if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) } != 0 {
        let error = std::io::Error::last_os_error();
        return match error.kind() {
            std::io::ErrorKind::Interrupted => None,
            _ => Some(Err(error.raw_os_error().unwrap_or(0))),
        };
    }
    if avail <= 0 {
        return if hup { Some(Ok(0)) } else { None };
    }
    let want = (avail as usize).min(buf.len());
    loop {
        // SAFETY: `buf` has room for `want` bytes.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), want) };
        if n >= 0 {
            return Some(Ok(n as usize));
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => return None,
            _ => return Some(Err(error.raw_os_error().unwrap_or(0))),
        }
    }
}

/// One nonblocking chunk read after `poll` reported readiness. `None` means
/// the read would block (or a synchronous read holds `read_lock`): go back to
/// `poll` rather than blocking the monitor thread.
fn read_chunk(
    fd: c_int,
    state: &State,
    kind: FdKind,
    buf: &mut [u8],
    hup: bool,
) -> Option<Result<usize, c_int>> {
    let _guard = match state.read_lock.try_lock() {
        Ok(guard) => guard,
        Err(std::sync::TryLockError::Poisoned(error)) => error.into_inner(),
        Err(std::sync::TryLockError::WouldBlock) => {
            std::thread::yield_now();
            return None;
        }
    };
    if state.is_cancelled() {
        return None;
    }
    match kind {
        FdKind::Socket => loop {
            // SAFETY: `buf` is a buffer of the length passed.
            let n =
                unsafe { libc::recv(fd, buf.as_mut_ptr().cast(), buf.len(), libc::MSG_DONTWAIT) };
            if n >= 0 {
                return Some(Ok(n as usize));
            }
            let error = std::io::Error::last_os_error();
            match error.kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => return None,
                _ => return Some(Err(error.raw_os_error().unwrap_or(0))),
            }
        },
        FdKind::Pipe => read_pipe_chunk(fd, buf, hup),
        FdKind::Other => read_other_chunk(fd, buf, hup),
        FdKind::Regular => loop {
            // SAFETY: `buf` is a buffer of the length passed.
            let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n >= 0 {
                return Some(Ok(n as usize));
            }
            let error = std::io::Error::last_os_error();
            match error.kind() {
                std::io::ErrorKind::Interrupted => continue,
                std::io::ErrorKind::WouldBlock => return None,
                _ => return Some(Err(error.raw_os_error().unwrap_or(0))),
            }
        },
    }
}

/// One `FdKind::Other` chunk. `FIONREAD` runs first so a wake that finds no
/// bytes left goes back to `poll` instead of a `read` that may block; devices
/// that reject `FIONREAD` (`/dev/zero` answers `ENOTTY`) fall back to a single
/// bounded `libc::read`, which `poll` readiness makes safe in practice.
///
/// FIXME (ACCURACY): a `read` on a character device can still block in the
/// kernel when readiness is stale or the device has no meaningful readiness
/// semantics; the shared `O_NONBLOCK` status flag is never mutated to avoid
/// that, and cancellation is re-checked by `read_chunk` on every attempt.
fn read_other_chunk(fd: c_int, buf: &mut [u8], hup: bool) -> Option<Result<usize, c_int>> {
    let mut avail: c_int = 0;
    // SAFETY: `FIONREAD` writes one `c_int` into a live, aligned slot.
    if unsafe { libc::ioctl(fd, libc::FIONREAD, &mut avail) } == 0 {
        if avail <= 0 && !hup {
            return None;
        }
    } else {
        let error = std::io::Error::last_os_error();
        match error.raw_os_error().unwrap_or(0) {
            libc::ENOTTY | libc::EINVAL | libc::EOPNOTSUPP => {}
            _ => return Some(Err(error.raw_os_error().unwrap_or(0))),
        }
    }
    loop {
        // SAFETY: `buf` is a buffer of the length passed.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n >= 0 {
            return Some(Ok(n as usize));
        }
        let error = std::io::Error::last_os_error();
        match error.kind() {
            std::io::ErrorKind::Interrupted => continue,
            std::io::ErrorKind::WouldBlock => return None,
            _ => return Some(Err(error.raw_os_error().unwrap_or(0))),
        }
    }
}

/// Poll and read in bounded chunks until the requested amount is read, real
/// EOF, cancellation, or an error. `None` means cancelled.
fn monitor_read(
    state: &State,
    kind: Background,
    fd: c_int,
    wake_read: c_int,
) -> Option<Result<Vec<u8>, c_int>> {
    let fd_type = fd_kind(fd);
    // Only `ReadToEnd` loops until EOF. One-shot `Background::Read` must return
    // after a single chunk for every descriptor class, or a
    // `-readInBackgroundAndNotify` on `/dev/zero` never ends and on a TTY
    // blocks forever.
    let until_eof = matches!(kind, Background::ReadToEnd) || matches!(fd_type, FdKind::Regular);
    let mut out = Vec::new();
    let mut buf = vec![0u8; MONITOR_READ_CHUNK];
    loop {
        if state.is_cancelled() {
            return None;
        }
        let hup = wait_readable(fd, state, wake_read)?;
        match read_chunk(fd, state, fd_type, &mut buf, hup) {
            Some(Ok(0)) => return Some(Ok(out)),
            Some(Ok(n)) => {
                out.extend_from_slice(&buf[..n]);
                if !until_eof {
                    return Some(Ok(out));
                }
            }
            Some(Err(err)) => return Some(Err(err)),
            None => continue,
        }
    }
}

/// The polling thread: wait on the duplicated descriptor, then store the result
/// and signal the run loop source, or stop quietly if cancelled.
fn run_monitor(
    pending: &Arc<PendingDelivery>,
    state: &Arc<State>,
    kind: Background,
    fd: c_int,
    wake_read: c_int,
) {
    let result: Option<Option<Result<Vec<u8>, c_int>>> = match kind {
        Background::WaitForData => wait_readable(fd, state, wake_read).map(|_| None),
        Background::Read | Background::ReadToEnd => {
            monitor_read(state, kind, fd, wake_read).map(Some)
        }
    };
    // SAFETY: the duplicated descriptor this monitor owns.
    unsafe { libc::close(fd) };
    let Some(result) = result else {
        // Cancelled: no callback will fire, so nothing is handed off.
        return;
    };
    *pending.payload.lock().unwrap_or_else(|e| e.into_inner()) =
        Some(DeliveryPayload { kind, result });
    pending.source.deliver();
}

/// The run loop modes a `...ForModes:` argument names, or the default mode.
fn resolve_modes(modes: Id) -> Vec<String> {
    let mut out = Vec::new();
    if !modes.is_null() {
        // SAFETY: null or an NSArray of NSStrings.
        if let Some(view) = unsafe { corefoundation::collections::array_view(modes as CFTypeRef) } {
            for &value in view.values {
                if value.is_null() {
                    continue;
                }
                // SAFETY: an NSString.
                let text = String::from_utf8_lossy(&unsafe { crate::string::bytes(value as Id) })
                    .into_owned();
                if !text.is_empty() {
                    out.push(text);
                }
            }
        }
    }
    if out.is_empty() {
        out.push(corefoundation::runloop::DEFAULT_MODE.to_string());
    }
    out
}

/// The source callback: run the entire delivery inside a Darwin context, so
/// autorelease pool push and drain never happen outside it.
unsafe extern "C" fn delivery_perform(info: *mut c_void) {
    darwin::call_as_darwin!(unsafe { perform_delivery(info) });
}

/// Take the payload, detach the source, and post the notification on the run
/// loop thread inside an autorelease pool.
unsafe fn perform_delivery(info: *mut c_void) {
    let token = info as usize;
    let state = FILE_HANDLE_SOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(&token)
        .cloned()
        .and_then(|weak| weak.upgrade());
    let Some(state) = state else {
        // The handle and its state are gone; nothing to report.
        FILE_HANDLE_SOURCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        return;
    };
    // Take the pending delivery; a concurrent `-closeFile` may have beaten us.
    let pending = state
        .pending
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let Some(pending) = pending else {
        FILE_HANDLE_SOURCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        return;
    };
    // This source has fired; take it out of the loop for good.
    pending.source.invalidate();
    for mode in &pending.modes {
        pending.run_loop.remove_source(&pending.source, mode);
    }
    FILE_HANDLE_SOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&token);
    let payload = pending
        .payload
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let pool = objc::arc::pool_push();
    if !state.is_cancelled()
        && let Some(DeliveryPayload { kind, result }) = payload
    {
        let handle = pending.handle.load();
        if !handle.is_null() {
            deliver(kind, result, handle);
            objc::arc::release(handle);
        }
    }
    // Tear the weak handle down on this callback thread before the pool drains.
    drop(pending);
    drop(state);
    objc::arc::pool_pop(pool);
}

/// Start a background monitor of `receiver`'s descriptor in `modes` (null for
/// the default mode). Refuses a second one while this handle already has one.
fn spawn_background(receiver: Id, modes: Id, kind: Background) {
    // SAFETY: a file handle.
    let Some(handle) = (unsafe { handle_of(receiver) }) else {
        return;
    };
    let state = Arc::clone(&handle.state);
    // Serialize with `-closeFile`/`Drop` and other starts on this handle.
    let mut slot = state.pending.lock().unwrap_or_else(|e| e.into_inner());
    if slot.is_some() {
        drop(slot);
        refuse(
            kind.method(),
            &"a background read is already active on this handle",
        );
        return;
    }
    if state.cancelled.load(Ordering::Acquire) {
        drop(slot);
        refuse(kind.method(), &"the handle is closed");
        return;
    }
    // Duplicate under the fd lock, so a concurrent close can never close and let
    // the host reuse the number before we duplicate it.
    let dup = {
        let fd = state.fd.lock().unwrap_or_else(|e| e.into_inner());
        if *fd < 0 {
            -1
        } else {
            // SAFETY: a live descriptor whose lock this thread holds.
            unsafe { libc::fcntl(*fd, libc::F_DUPFD_CLOEXEC, 0) }
        }
    };
    if dup < 0 {
        drop(slot);
        refuse(kind.method(), &"the handle is closed");
        return;
    }
    let Some((wake_read, _)) = wake_pipe(&state) else {
        // SAFETY: the duplicate this call owns.
        unsafe { libc::close(dup) };
        drop(slot);
        return;
    };
    let token = NEXT_SOURCE_TOKEN.fetch_add(1, Ordering::Relaxed);
    let source = corefoundation::runloop::new_private_source(Some(delivery_perform), token);
    let pending = Arc::new(PendingDelivery {
        token,
        source: Arc::clone(&source),
        // The caller's own run loop, not the main one: a worker that starts a
        // background read gets its delivery on the loop it pumps itself.
        run_loop: corefoundation::runloop::current(),
        modes: resolve_modes(modes),
        handle: WeakObserver::new(receiver),
        payload: Mutex::new(None),
    });
    FILE_HANDLE_SOURCES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(token, Arc::downgrade(&state));
    for mode in &pending.modes {
        pending.run_loop.add_source(&source, mode);
    }
    *slot = Some(Arc::clone(&pending));
    let thread_pending = Arc::clone(&pending);
    let thread_state = Arc::clone(&state);
    let spawned = std::thread::Builder::new()
        .name("NSFileHandle".into())
        .spawn(move || {
            // A cancelled worker may drop the last handle reference here, so run
            // it - and its weak teardown - in a Darwin context and pool.
            darwin::call_as_darwin!({
                let pool = objc::arc::pool_push();
                run_monitor(&thread_pending, &thread_state, kind, dup, wake_read);
                drop(thread_pending);
                drop(thread_state);
                objc::arc::pool_pop(pool);
            })
        });
    if spawned.is_err() {
        // No thread is polling; undo the registration and drop the duplicate.
        // SAFETY: the duplicate this call owns.
        unsafe { libc::close(dup) };
        pending.source.invalidate();
        for mode in &pending.modes {
            pending.run_loop.remove_source(&pending.source, mode);
        }
        FILE_HANDLE_SOURCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&token);
        *slot = None;
    }
}

unsafe extern "C" fn wait_for_data_in_background(receiver: Id, _sel: Sel) {
    spawn_background(receiver, std::ptr::null_mut(), Background::WaitForData);
}

unsafe extern "C" fn wait_for_data_in_background_modes(receiver: Id, _sel: Sel, modes: Id) {
    spawn_background(receiver, modes, Background::WaitForData);
}

unsafe extern "C" fn read_in_background(receiver: Id, _sel: Sel) {
    spawn_background(receiver, std::ptr::null_mut(), Background::Read);
}

unsafe extern "C" fn read_in_background_modes(receiver: Id, _sel: Sel, modes: Id) {
    spawn_background(receiver, modes, Background::Read);
}

unsafe extern "C" fn read_to_end_in_background(receiver: Id, _sel: Sel) {
    spawn_background(receiver, std::ptr::null_mut(), Background::ReadToEnd);
}

unsafe extern "C" fn read_to_end_in_background_modes(receiver: Id, _sel: Sel, modes: Id) {
    spawn_background(receiver, modes, Background::ReadToEnd);
}

pub(crate) fn install() {
    let handle = handle_class();
    class_methods!(handle, {
        "fileHandleForReadingAtPath:" => for_reading_at_path, c"@24@0:8@16";
        "fileHandleForWritingAtPath:" => for_writing_at_path, c"@24@0:8@16";
        "fileHandleForUpdatingAtPath:" => for_updating_at_path, c"@24@0:8@16";
        "fileHandleWithStandardInput" => standard_input, c"@16@0:8";
        "fileHandleWithStandardOutput" => standard_output, c"@16@0:8";
        "fileHandleWithStandardError" => standard_error, c"@16@0:8";
        "fileHandleWithNullDevice" => null_device, c"@16@0:8";
    });
    methods!(handle, {
        "initWithFileDescriptor:" => init_with_descriptor, c"@20@0:8i16";
        "initWithFileDescriptor:closeOnDealloc:" => init_with_descriptor_closing, c"@24@0:8i16c20";
        "fileDescriptor" => file_descriptor, c"i16@0:8";
        "readDataToEndOfFile" => read_to_end, c"@16@0:8";
        "readDataOfLength:" => read_of_length, c"@24@0:8Q16";
        "availableData" => available_data, c"@16@0:8";
        "writeData:" => write_data, c"v24@0:8@16";
        "seekToEndOfFile" => seek_to_end, c"Q16@0:8";
        "seekToFileOffset:" => seek_to_offset, c"v24@0:8Q16";
        "offsetInFile" => offset_in_file, c"Q16@0:8";
        "truncateFileAtOffset:" => truncate_at, c"v24@0:8Q16";
        "synchronizeFile" => synchronize, c"v16@0:8";
        "closeFile" => close_file, c"v16@0:8";
        "waitForDataInBackgroundAndNotify" => wait_for_data_in_background, c"v16@0:8";
        "waitForDataInBackgroundAndNotifyForModes:" => wait_for_data_in_background_modes, c"v24@0:8@16";
        "readInBackgroundAndNotify" => read_in_background, c"v16@0:8";
        "readInBackgroundAndNotifyForModes:" => read_in_background_modes, c"v24@0:8@16";
        "readToEndOfFileInBackgroundAndNotify" => read_to_end_in_background, c"v16@0:8";
        "readToEndOfFileInBackgroundAndNotifyForModes:" => read_to_end_in_background_modes, c"v24@0:8@16";
    });

    let pipes = pipe_class();
    class_methods!(pipes, {
        "pipe" => pipe, c"@16@0:8";
    });
    methods!(pipes, {
        "init" => pipe_init, c"@16@0:8";
        "fileHandleForReading" => for_reading, c"@16@0:8";
        "fileHandleForWriting" => for_writing, c"@16@0:8";
    });
}

/// A new autoreleased `NSPipe`, for other modules' tests.
#[cfg(test)]
pub(crate) fn tests_pipe() -> Id {
    // SAFETY: `+pipe` takes no arguments.
    unsafe { pipe(std::ptr::null_mut(), objc::sel::get("pipe")) }
}

/// A pipe's writing and reading ends.
#[cfg(test)]
pub(crate) fn tests_ends(pipe: Id) -> (Id, Id) {
    // SAFETY: the accessors take no arguments.
    unsafe {
        (
            for_writing(pipe, objc::sel::get("fileHandleForWriting")),
            for_reading(pipe, objc::sel::get("fileHandleForReading")),
        )
    }
}

/// Everything left to read from a handle.
#[cfg(test)]
pub(crate) fn tests_read_all(handle: Id) -> Vec<u8> {
    // SAFETY: `-readDataToEndOfFile` takes no arguments, and answers `NSData`.
    unsafe {
        let data = read_to_end(handle, objc::sel::get("readDataToEndOfFile"));
        corefoundation::collections::data(data as CFTypeRef)
            .expect("data")
            .clone()
    }
}

/// Whether a handle still has a background delivery registered.
#[cfg(test)]
pub(crate) fn tests_has_pending(handle: Id) -> bool {
    // SAFETY: a file handle.
    unsafe { handle_of(handle) }.is_some_and(|handle| {
        handle
            .state
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
    })
}

/// Whether that delivery has produced its payload (the source was signalled).
#[cfg(test)]
pub(crate) fn tests_pending_ready(handle: Id) -> bool {
    // SAFETY: a file handle.
    unsafe { handle_of(handle) }.is_some_and(|handle| {
        let pending = handle
            .state
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        pending.as_ref().is_some_and(|delivery| {
            delivery
                .payload
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One notification the test observer heard. `object` is stored as an
    /// address: the observer may run on whichever thread pumped the loop.
    struct Seen {
        object: usize,
        has_data: bool,
        data: Vec<u8>,
        /// Which thread posted it, so a test can tie delivery to a run loop.
        thread: std::thread::ThreadId,
    }

    /// Every notification heard, across whichever thread pumped the loop.
    static SEEN: std::sync::Mutex<Vec<Seen>> = std::sync::Mutex::new(Vec::new());

    /// The three background tests drive the one main run loop, so they must not
    /// pump it at the same time.
    static RUN_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A selector observer of the default center: records every notification it
    /// hears, with the sender and the data item, into this thread's [`SEEN`].
    unsafe extern "C" fn heard(_receiver: Id, _sel: Sel, note: Id) {
        // SAFETY: a posted `NSNotification`; `-object`/`-userInfo` take nothing.
        let object = unsafe { objc::send::send::<(), Id>(note, objc::sel::get("object"), ()) };
        let user_info = unsafe { objc::send::send::<(), Id>(note, objc::sel::get("userInfo"), ()) };
        let mut data = Vec::new();
        let mut has_data = false;
        if !user_info.is_null() {
            let key = crate::string::from_str(NOTIFICATION_DATA_ITEM);
            // SAFETY: the notification's userInfo is a dictionary.
            if let Some(view) =
                unsafe { corefoundation::collections::dictionary_view(user_info as CFTypeRef) }
                && let Some(value) = view.get(key as CFTypeRef)
            {
                // SAFETY: the value under the data-item key is an NSData.
                if let Some(bytes) = unsafe { corefoundation::collections::data(value) } {
                    data = bytes.clone();
                    has_data = true;
                }
            }
            objc::arc::release(key);
        }
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).push(Seen {
            object: object as usize,
            has_data,
            data,
            thread: std::thread::current().id(),
        });
    }

    /// Register a fresh observer of `name` on the default center.
    fn observe(name: &str) -> Id {
        static CLASS: std::sync::OnceLock<&'static Class> = std::sync::OnceLock::new();
        crate::bootstrap();
        let class = *CLASS.get_or_init(|| {
            let class = corefoundation::base::register(
                c"RosemaryTestFileHandleObserver",
                None,
                2 * size_of::<usize>(),
                false,
            );
            let encoding: &std::ffi::CStr = c"v24@0:8@16";
            class.replace_method(
                objc::sel::get("heard:"),
                heard as *const std::ffi::c_void,
                encoding,
            );
            class
        });
        let who = objc::object::create_instance(class, 0);
        let name_object = crate::string::from_str(name);
        // SAFETY: `-addObserver:selector:name:object:` is `void (id, SEL, id, SEL, id, id)`.
        unsafe {
            objc::send::send::<(Id, Sel, Id, Id), ()>(
                crate::notification::default_center_object(),
                objc::sel::get("addObserver:selector:name:object:"),
                (
                    who,
                    objc::sel::get("heard:"),
                    name_object,
                    std::ptr::null_mut(),
                ),
            )
        };
        objc::arc::release(name_object);
        who
    }

    fn reset_seen() {
        SEEN.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    fn heard_count(object: Id) -> usize {
        let key = object as usize;
        SEEN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|seen| seen.object == key)
            .count()
    }

    fn heard_data(object: Id) -> Option<Vec<u8>> {
        let key = object as usize;
        SEEN.lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|seen| seen.object == key && seen.has_data)
            .map(|seen| seen.data.clone())
    }

    /// Pump this thread's run loop until `done` or a generous deadline.
    fn pump_until(done: impl Fn() -> bool) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !done() && std::time::Instant::now() < deadline {
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.02,
                false,
            );
        }
    }

    /// Wait for a cancelled monitor thread to drop its state reference.
    fn wait_monitor_exit(handle: Id) -> bool {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while std::time::Instant::now() < deadline {
            // SAFETY: a file handle.
            if let Some(state) = unsafe { handle_of(handle) }
                && Arc::strong_count(&state.state) == 1
            {
                return true;
            }
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        false
    }

    fn a_pipe() -> (Id, Id, Id) {
        // SAFETY: `+pipe` takes no arguments.
        let pipe = unsafe { pipe(std::ptr::null_mut(), objc::sel::get("pipe")) };
        // SAFETY: the accessors take no arguments.
        let ends = unsafe {
            (
                for_writing(pipe, objc::sel::get("fileHandleForWriting")),
                for_reading(pipe, objc::sel::get("fileHandleForReading")),
            )
        };
        (pipe, ends.1, ends.0)
    }

    #[test]
    fn wait_for_data_in_background_posts_once_when_pipe_becomes_readable() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, writer) = a_pipe();
        let observer = observe(DATA_AVAILABLE_NOTIFICATION);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            wait_for_data_in_background(reader, objc::sel::get("waitForDataInBackgroundAndNotify"))
        };
        let message = data(b"hello");
        // SAFETY: `-writeData:` and `-closeFile` are on handles this module made.
        unsafe {
            write_data(writer, objc::sel::get("writeData:"), message);
            close_file(writer, objc::sel::get("closeFile"));
        }
        objc::arc::release(message);
        pump_until(|| heard_count(reader) > 0);
        assert_eq!(heard_count(reader), 1, "one notification per wait call");
        // The bytes are still there for the reader; the wait did not consume them.
        assert_eq!(tests_read_all(reader), b"hello");
        // One-shot: more turns of the loop must not post again.
        for _ in 0..5 {
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(heard_count(reader), 1, "the monitor is one-shot");
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn closing_handle_cancels_pending_background_wait() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, _writer) = a_pipe();
        let observer = observe(DATA_AVAILABLE_NOTIFICATION);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            wait_for_data_in_background(reader, objc::sel::get("waitForDataInBackgroundAndNotify"))
        };
        // Closing the handle must cancel the pending monitor without writing.
        // SAFETY: `-closeFile` is `void (id, SEL)`.
        unsafe { close_file(reader, objc::sel::get("closeFile")) };
        for _ in 0..25 {
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(heard_count(reader), 0, "a closed handle must not notify");
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn close_file_wakes_a_thread_sleeping_in_run_mode() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, _writer) = a_pipe();
        let reader_addr = reader as usize;
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let (loop_tx, loop_rx) = std::sync::mpsc::channel();
        // `_pipe` and `reader` keep the handle alive until the worker joins.
        let worker = std::thread::Builder::new()
            .name("filehandle-wake".into())
            .spawn(move || {
                let handle = reader_addr as Id;
                let worker_pool = objc::arc::pool_push();
                // SAFETY: the handle stays alive on the test thread until join.
                unsafe {
                    wait_for_data_in_background(
                        handle,
                        objc::sel::get("waitForDataInBackgroundAndNotify"),
                    )
                };
                let run_loop = corefoundation::runloop::current();
                loop_tx.send(run_loop.clone()).expect("send run loop");
                ready_tx.send(()).expect("signal start");
                let start = std::time::Instant::now();
                // The monitor is the loop's sole source; a five second deadline
                // is what a close that forgot to wake would have to wait out.
                run_loop.run_in_mode(corefoundation::runloop::DEFAULT_MODE, 5.0, false);
                let elapsed = start.elapsed();
                objc::arc::pool_pop(worker_pool);
                elapsed
            })
            .expect("spawn worker");
        let worker_loop = loop_rx.recv().expect("worker run loop");
        ready_rx.recv().expect("worker ready");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        while !worker_loop.is_waiting() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        assert!(
            worker_loop.is_waiting(),
            "the worker must be asleep in runMode:beforeDate:"
        );
        // SAFETY: `-closeFile` cancels the pending monitor from this thread.
        unsafe { close_file(reader, objc::sel::get("closeFile")) };
        let elapsed = worker.join().expect("join worker");
        assert!(
            elapsed < std::time::Duration::from_secs(1),
            "closing must wake the sleeping run loop, took {elapsed:?}"
        );
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn read_in_background_delivers_data_in_user_info() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, writer) = a_pipe();
        let observer = observe(READ_COMPLETION_NOTIFICATION);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe { read_in_background(reader, objc::sel::get("readInBackgroundAndNotify")) };
        let message = data(b"payload");
        // SAFETY: `-writeData:` is `void (id, SEL, id)`.
        unsafe { write_data(writer, objc::sel::get("writeData:"), message) };
        objc::arc::release(message);
        pump_until(|| heard_count(reader) > 0);
        assert_eq!(heard_data(reader).as_deref(), Some(b"payload".as_slice()));
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[cfg(unix)]
    #[test]
    fn read_in_background_on_dev_zero_delivers_one_bounded_chunk() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        // `/dev/zero` never reaches EOF, so a one-shot
        // `-readInBackgroundAndNotify` must still deliver exactly one bounded
        // chunk instead of looping forever.
        let file = std::fs::OpenOptions::new()
            .read(true)
            .open("/dev/zero")
            .expect("open /dev/zero");
        let reader = autoreleased_handle(file.into_raw_fd(), true);
        let observer = observe(READ_COMPLETION_NOTIFICATION);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe { read_in_background(reader, objc::sel::get("readInBackgroundAndNotify")) };
        pump_until(|| heard_count(reader) > 0);
        assert_eq!(heard_count(reader), 1, "the read must be one-shot");
        let bytes = heard_data(reader).expect("a data item");
        assert!(!bytes.is_empty(), "a ready device yields some bytes");
        assert!(
            bytes.len() <= MONITOR_READ_CHUNK,
            "one bounded chunk, got {} bytes",
            bytes.len()
        );
        assert!(bytes.iter().all(|&b| b == 0), "/dev/zero yields zeroes");
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn unpumped_close_cancels_and_reclaims_pending_delivery() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, writer) = a_pipe();
        let observer = observe(DATA_AVAILABLE_NOTIFICATION);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            wait_for_data_in_background(reader, objc::sel::get("waitForDataInBackgroundAndNotify"))
        };
        let message = data(b"hello");
        // SAFETY: `-writeData:`/`-closeFile` on handles this module made.
        unsafe {
            write_data(writer, objc::sel::get("writeData:"), message);
            close_file(writer, objc::sel::get("closeFile"));
        }
        objc::arc::release(message);
        // Let the monitor produce its payload and signal the source, but never
        // pump the run loop.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !tests_pending_ready(reader) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert!(
            tests_pending_ready(reader),
            "the monitor must signal its source"
        );
        // Close before the source can fire: the pending delivery is reclaimed.
        // SAFETY: `-closeFile` is `void (id, SEL)`.
        unsafe { close_file(reader, objc::sel::get("closeFile")) };
        assert!(
            !tests_has_pending(reader),
            "closeFile must reclaim the pending delivery synchronously"
        );
        // Pumping now must neither post the reclaimed delivery nor double-free.
        for _ in 0..10 {
            corefoundation::runloop::current().run_in_mode(
                corefoundation::runloop::DEFAULT_MODE,
                0.01,
                false,
            );
        }
        assert_eq!(heard_count(reader), 0, "a reclaimed delivery must not post");
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn wait_for_data_notifies_on_eof() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, writer) = a_pipe();
        let observer = observe(DATA_AVAILABLE_NOTIFICATION);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            wait_for_data_in_background(reader, objc::sel::get("waitForDataInBackgroundAndNotify"))
        };
        // Close the writer without writing: end of file is a readable event.
        // SAFETY: `-closeFile` is `void (id, SEL)`.
        unsafe { close_file(writer, objc::sel::get("closeFile")) };
        pump_until(|| heard_count(reader) > 0);
        assert_eq!(heard_count(reader), 1, "end of file wakes the wait");
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn background_wait_delivers_on_worker_thread_run_loop() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, writer) = a_pipe();
        let observer = observe(DATA_AVAILABLE_NOTIFICATION);
        let reader_addr = reader as usize;
        // The worker starts the wait and pumps its own run loop; `_pipe` and
        // `reader` keep the handle alive until it joins.
        let worker = std::thread::Builder::new()
            .name("filehandle-worker".into())
            .spawn(move || {
                let handle = reader_addr as Id;
                // SAFETY: the handle stays alive on the test thread until join.
                unsafe {
                    wait_for_data_in_background(
                        handle,
                        objc::sel::get("waitForDataInBackgroundAndNotify"),
                    )
                };
                let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
                while heard_count(handle) == 0 && std::time::Instant::now() < deadline {
                    corefoundation::runloop::current().run_in_mode(
                        corefoundation::runloop::DEFAULT_MODE,
                        0.02,
                        false,
                    );
                }
                std::thread::current().id()
            })
            .expect("spawn worker");
        let message = data(b"ping");
        // SAFETY: `-writeData:`/`-closeFile` on handles this module made.
        unsafe {
            write_data(writer, objc::sel::get("writeData:"), message);
            close_file(writer, objc::sel::get("closeFile"));
        }
        objc::arc::release(message);
        let worker_id = worker.join().expect("join worker");
        let key = reader as usize;
        let heard_thread = SEEN
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|seen| seen.object == key)
            .map(|seen| seen.thread);
        assert_eq!(
            heard_thread,
            Some(worker_id),
            "delivered on the worker's own loop"
        );
        assert_eq!(heard_count(reader), 1);
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn overlapping_background_reads_are_refused() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        reset_seen();
        let (_pipe, reader, writer) = a_pipe();
        let observer = observe(DATA_AVAILABLE_NOTIFICATION);
        // SAFETY: the declared prototypes, on a handle this module made.
        unsafe {
            wait_for_data_in_background(reader, objc::sel::get("waitForDataInBackgroundAndNotify"));
            // A second monitor on the same handle must be refused.
            read_in_background(reader, objc::sel::get("readInBackgroundAndNotify"));
        }
        let message = data(b"hello");
        // SAFETY: `-writeData:`/`-closeFile` on handles this module made.
        unsafe {
            write_data(writer, objc::sel::get("writeData:"), message);
            close_file(writer, objc::sel::get("closeFile"));
        }
        objc::arc::release(message);
        pump_until(|| heard_count(reader) > 0);
        assert_eq!(
            heard_count(reader),
            1,
            "only the first background read delivers"
        );
        objc::arc::release(observer);
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn read_completion_notification_is_published() {
        crate::bootstrap();
        assert!(crate::NOTIFICATION_NAMES.contains(&READ_COMPLETION_NOTIFICATION));
        assert!(
            crate::data_symbols()
                .iter()
                .any(|(symbol, _)| symbol == "_NSFileHandleReadCompletionNotification")
        );
    }

    fn data(bytes: &[u8]) -> Id {
        corefoundation::collections::new_data(bytes.to_vec()) as Id
    }

    fn bytes_of(data: Id) -> Vec<u8> {
        // SAFETY: an `NSData` this module made.
        unsafe { corefoundation::collections::data(data as CFTypeRef) }
            .expect("data")
            .clone()
    }

    #[test]
    fn a_pipe_carries_what_is_written_until_the_writer_closes() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        // SAFETY: each is the declared prototype, on objects this module made.
        unsafe {
            let pipe = pipe(std::ptr::null_mut(), objc::sel::get("pipe"));
            let writer = for_writing(pipe, objc::sel::get("fileHandleForWriting"));
            let reader = for_reading(pipe, objc::sel::get("fileHandleForReading"));
            let message = data(b"hello");
            write_data(writer, objc::sel::get("writeData:"), message);
            close_file(writer, objc::sel::get("closeFile"));
            let read = read_to_end(reader, objc::sel::get("readDataToEndOfFile"));
            assert_eq!(bytes_of(read), b"hello");
            objc::arc::release(message);
        }
        objc::arc::pool_pop(pool);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn closing_filehandle_clears_darwin_socket_state() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        type SetSockOpt = unsafe extern "C" fn(i32, i32, i32, *const libc::c_void, u32) -> i32;
        let shim: SetSockOpt = unsafe {
            std::mem::transmute(darwin::symbol("_setsockopt").expect("Darwin setsockopt"))
        };
        let enabled = 1i32;
        assert_eq!(
            unsafe { shim(fds[0], 0xffff, 0x1022, (&raw const enabled).cast(), 4) },
            0
        );
        assert!(darwin::net::sockopt::suppresses_sigpipe(fds[0]));
        let file = autoreleased_handle(fds[0], true);
        unsafe { close_file(file, objc::sel::get("closeFile")) };
        assert_eq!(unsafe { libc::fcntl(fds[0], libc::F_GETFD) }, -1);
        assert!(!darwin::net::sockopt::suppresses_sigpipe(fds[0]));
        assert_eq!(unsafe { libc::close(fds[1]) }, 0);
        objc::arc::pool_pop(pool);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn filehandle_deallocation_clears_darwin_socket_state() {
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let mut fds = [-1; 2];
        assert_eq!(
            unsafe { libc::socketpair(libc::AF_UNIX, libc::SOCK_STREAM, 0, fds.as_mut_ptr()) },
            0
        );
        type SetSockOpt = unsafe extern "C" fn(i32, i32, i32, *const libc::c_void, u32) -> i32;
        let shim: SetSockOpt = unsafe {
            std::mem::transmute(darwin::symbol("_setsockopt").expect("Darwin setsockopt"))
        };
        let enabled = 1i32;
        assert_eq!(
            unsafe { shim(fds[0], 0xffff, 0x1022, (&raw const enabled).cast(), 4) },
            0
        );
        assert!(darwin::net::sockopt::suppresses_sigpipe(fds[0]));
        let file = autoreleased_handle(fds[0], true);
        assert!(!file.is_null());
        // The last reference is released by the autorelease pool; the
        // destructor must follow the same descriptor lifecycle as -closeFile.
        objc::arc::pool_pop(pool);
        assert_eq!(unsafe { libc::fcntl(fds[0], libc::F_GETFD) }, -1);
        assert!(!darwin::net::sockopt::suppresses_sigpipe(fds[0]));
        assert_eq!(unsafe { libc::close(fds[1]) }, 0);
    }

    #[test]
    fn a_handle_for_a_missing_path_is_nil() {
        crate::bootstrap();
        let path = crate::string::from_str("/rosemary-no-such-directory/file");
        // SAFETY: `+fileHandleForReadingAtPath:` is `id (Class, SEL, id)`.
        let handle = unsafe {
            for_reading_at_path(
                std::ptr::null_mut(),
                objc::sel::get("fileHandleForReadingAtPath:"),
                path,
            )
        };
        assert!(handle.is_null());
        objc::arc::release(path);
    }

    #[test]
    fn alias_draining_pipe_cancels_background_monitor_without_changing_flags() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let (_pipe, reader, writer) = a_pipe();
        let reader_fd = unsafe { descriptor(reader) }.expect("reader fd");
        let alias = unsafe { libc::dup(reader_fd) };
        assert!(alias >= 0);
        let flags_before = unsafe { libc::fcntl(reader_fd, libc::F_GETFL) };
        assert!(flags_before >= 0);
        let state = Arc::clone(&unsafe { handle_of(reader) }.expect("handle").state);
        // Hold read_lock so the monitor sees readiness but cannot read yet.
        let guard = state.read_lock.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            read_to_end_in_background(
                reader,
                objc::sel::get("readToEndOfFileInBackgroundAndNotify"),
            )
        };
        let message = data(b"stolen");
        // SAFETY: `-writeData:` on a handle this module made.
        unsafe { write_data(writer, objc::sel::get("writeData:"), message) };
        objc::arc::release(message);
        std::thread::sleep(std::time::Duration::from_millis(20));
        let mut buf = [0u8; b"stolen".len()];
        // SAFETY: the alias owns a valid descriptor and `buf` has room.
        let stolen = unsafe { libc::read(alias, buf.as_mut_ptr().cast(), buf.len()) };
        assert_eq!(&buf[..stolen as usize], b"stolen");
        drop(guard);
        drop(state);
        let flags_after = unsafe { libc::fcntl(reader_fd, libc::F_GETFL) };
        assert_eq!(
            flags_after & libc::O_NONBLOCK,
            flags_before & libc::O_NONBLOCK,
            "background monitoring must not change the shared O_NONBLOCK flag"
        );
        // The writer stays open; -closeFile must still wake poll and stop the monitor.
        let start = std::time::Instant::now();
        // SAFETY: `-closeFile` on a handle this module made.
        unsafe { close_file(reader, objc::sel::get("closeFile")) };
        assert!(
            wait_monitor_exit(reader),
            "monitor must exit after closeFile"
        );
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        // SAFETY: the alias this test made.
        unsafe { libc::close(alias) };
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn read_to_end_background_cancels_on_multi_chunk_regular_file() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let path = std::env::temp_dir().join(format!(
            "rosemary-filehandle-{}-{}.bin",
            std::process::id(),
            NEXT_SOURCE_TOKEN.load(Ordering::Relaxed)
        ));
        let mut file = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)
            .expect("create temp file");
        file.write_all(&vec![0xAB; 8 * MONITOR_READ_CHUNK])
            .expect("write temp file");
        // Writing left the offset at EOF; rewind so the monitor really reads.
        file.seek(std::io::SeekFrom::Start(0))
            .expect("seek temp file to start");
        let fd = file.into_raw_fd();
        let flags_before = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        let reader = autoreleased_handle(fd, true);
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            read_to_end_in_background(
                reader,
                objc::sel::get("readToEndOfFileInBackgroundAndNotify"),
            )
        };
        std::thread::sleep(std::time::Duration::from_millis(10));
        let flags_during = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_eq!(
            flags_during & libc::O_NONBLOCK,
            flags_before & libc::O_NONBLOCK,
            "regular-file monitoring must not change O_NONBLOCK"
        );
        let start = std::time::Instant::now();
        // SAFETY: `-closeFile` on a handle this module made.
        unsafe { close_file(reader, objc::sel::get("closeFile")) };
        assert!(wait_monitor_exit(reader), "monitor must exit promptly");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        std::fs::remove_file(&path).expect("remove temp file");
        objc::arc::pool_pop(pool);
    }

    #[test]
    fn read_to_end_background_cancels_on_multi_chunk_pipe() {
        let _guard = RUN_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        crate::bootstrap();
        let pool = objc::arc::pool_push();
        let (_pipe, reader, writer) = a_pipe();
        // SAFETY: the declared prototype, on a handle this module made.
        unsafe {
            read_to_end_in_background(
                reader,
                objc::sel::get("readToEndOfFileInBackgroundAndNotify"),
            )
        };
        let message = data(&vec![0xCD; 3 * MONITOR_READ_CHUNK]);
        // SAFETY: `-writeData:` on a handle this module made.
        unsafe { write_data(writer, objc::sel::get("writeData:"), message) };
        objc::arc::release(message);
        let start = std::time::Instant::now();
        // SAFETY: `-closeFile` on a handle this module made.
        unsafe { close_file(reader, objc::sel::get("closeFile")) };
        assert!(wait_monitor_exit(reader), "monitor must exit promptly");
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
        objc::arc::pool_pop(pool);
    }
}
