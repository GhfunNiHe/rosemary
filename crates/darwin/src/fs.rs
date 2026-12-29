use libc::os::error::ErrorExt;
use libc::os::ffi::OsStrExt;
use std::ffi::{CStr, CString, c_char, c_int, c_void};
use std::path::Path;

use crate::stat::{DARWIN_PATH_MAX, guest_path, may_write, may_write_at, with_fallback};

/// The host path `path` names, or `None` for a null pointer.
fn host(path: *const c_char) -> Option<CString> {
    if path.is_null() {
        return None;
    }
    // SAFETY: non-null, and a `const char *` is NUL-terminated by contract.
    Some(prefix::ns::to_host(unsafe { CStr::from_ptr(path) }).into_owned())
}

/// Resolve an at-style path to one the Rust filesystem APIs can use.
fn host_at(dirfd: c_int, path: *const c_char) -> Option<CString> {
    if path.is_null() {
        return None;
    }
    // SAFETY: non-null, and an at-style path is NUL-terminated by contract.
    let guest = unsafe { CStr::from_ptr(path) };
    let path = prefix::ns::to_host_at(dirfd, guest).into_owned();
    if dirfd == libc::AT_FDCWD || path.as_bytes().first() == Some(&b'/') {
        return Some(path);
    }
    // Relative paths under a real descriptor need an absolute spelling for
    // `std::fs`, anchored to that descriptor.
    let dir = starnix::fd::path(dirfd)?;
    CString::new([dir.as_os_str().as_encoded_bytes(), b"/", path.as_bytes()].concat()).ok()
}

/// Run `ask` on the host spelling of both paths, folding `from` on `ENOENT`.
///
/// Only `from` is folded: `to` is a name the call is about to create, and a
/// case-insensitive reading of a name that does not exist yet would either find
/// nothing or find the wrong neighbour.
fn with_pair(
    from: *const c_char,
    to: *const c_char,
    mut ask: impl FnMut(*const c_char, *const c_char) -> c_int,
) -> c_int {
    let (Some(from_host), Some(to_host)) = (host(from), host(to)) else {
        crate::errno::set(libc::EFAULT);
        return -1;
    };
    let rc = ask(from_host.as_ptr(), to_host.as_ptr());
    if rc == 0 || crate::errno::get() != libc::ENOENT {
        return rc;
    }
    let Some(found) = prefix::ns::fold(&from_host) else {
        return rc;
    };
    ask(found.as_ptr(), to_host.as_ptr())
}

/// [`with_fallback`] for a path [`host`] or [`host_at`] already translated,
/// which translating again would root a second time.
fn with_host_fallback<T>(host: &CStr, mut ask: impl FnMut(*const c_char) -> (T, bool)) -> T {
    let (result, ok) = ask(host.as_ptr());
    if ok || crate::errno::get() != libc::ENOENT {
        return result;
    }
    let Some(found) = prefix::ns::fold(host) else {
        return result;
    };
    ask(found.as_ptr()).0
}

/// `int chdir(const char *)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn chdir(path: *const c_char) -> c_int {
    with_fallback(path, |path| {
        let rc = unsafe { libc::chdir(path) };
        (rc, rc == 0)
    })
}

/// `char *getcwd(char *, size_t)`
///
/// The working directory is a host directory - `chdir` put it there - and the
/// guest has to be told the name it used. A directory outside every mount has
/// no guest spelling; `ENOENT` is what a Darwin kernel answers about a path
/// that is not in its filesystem, and is better than handing over a host path
/// the guest will keep.
///
/// # Safety
///
/// `buffer` is null or writable for `size` bytes.
pub unsafe extern "C" fn getcwd(buffer: *mut c_char, size: libc::size_t) -> *mut c_char {
    // Into this crate's own buffer first: the host's name and the guest's are
    // not the same length, so the caller's `size` cannot be measured yet.
    let mut here = [0 as c_char; libc::PATH_MAX as usize];
    // SAFETY: `here` is a live local of the host's `PATH_MAX`.
    if unsafe { libc::getcwd(here.as_mut_ptr(), here.len()) }.is_null() {
        return std::ptr::null_mut();
    }
    // SAFETY: `getcwd` wrote a NUL-terminated path into `here`.
    let Some(spelled) = guest_path(unsafe { CStr::from_ptr(here.as_ptr()) }) else {
        crate::errno::set(libc::ENOENT);
        return std::ptr::null_mut();
    };
    let bytes = spelled.as_bytes_with_nul();
    // A null buffer means "allocate one", and the caller frees it - so it has
    // to come from the allocator the guest's `free` uses.
    let (out, room) = match buffer.is_null() {
        // SAFETY: a plain size; the block is the caller's to free.
        true => (
            unsafe { crate::heap::malloc(DARWIN_PATH_MAX) }.cast::<c_char>(),
            DARWIN_PATH_MAX,
        ),
        false => (buffer, size),
    };
    if out.is_null() {
        crate::errno::set(libc::ENOMEM);
        return std::ptr::null_mut();
    }
    if bytes.len() > room {
        if buffer.is_null() {
            // SAFETY: a block this function just allocated and nothing else
            // holds.
            unsafe { crate::heap::free(out.cast()) };
        }
        crate::errno::set(libc::ERANGE);
        return std::ptr::null_mut();
    }
    // SAFETY: `out` is writable for `room` bytes and `bytes` has just been
    // checked to fit; the two do not overlap.
    unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr().cast::<c_char>(), out, bytes.len()) };
    out
}

/// `int unlink(const char *)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn unlink(path: *const c_char) -> c_int {
    with_fallback(path, |path| {
        if !may_write(path) {
            return (-1, false);
        }
        let rc = unsafe { libc::unlink(path) };
        (unlinked_as_darwin(rc), rc == 0)
    })
}

/// Darwin refuses to unlink a directory with `EPERM`, where Linux says `EISDIR`.
fn unlinked_as_darwin(rc: c_int) -> c_int {
    if rc < 0 && crate::errno::get() == libc::EISDIR {
        crate::errno::set(libc::EPERM);
    }
    rc
}

/// `int rmdir(const char *)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn rmdir(path: *const c_char) -> c_int {
    with_fallback(path, |path| {
        if !may_write(path) {
            return (-1, false);
        }
        let rc = unsafe { libc::rmdir(path) };
        (rc, rc == 0)
    })
}

/// `int remove(const char *)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn remove(path: *const c_char) -> c_int {
    with_fallback(path, |path| {
        if !may_write(path) {
            return (-1, false);
        }
        let rc = unsafe { libc::remove(path) };
        (rc, rc == 0)
    })
}

/// Darwin's `<removefile.h>` flags (`removefile_flags_t`, a `uint32_t`).
const REMOVEFILE_RECURSIVE: u32 = 1 << 0;
const REMOVEFILE_KEEP_PARENT: u32 = 1 << 1;
const REMOVEFILE_SECURE_7_PASS: u32 = 1 << 2;
const REMOVEFILE_SECURE_35_PASS: u32 = 1 << 3;
const REMOVEFILE_SECURE_1_PASS: u32 = 1 << 4;
const REMOVEFILE_SECURE_3_PASS: u32 = 1 << 5;
const REMOVEFILE_SECURE_1_PASS_ZERO: u32 = 1 << 6;
const REMOVEFILE_CROSS_MOUNT: u32 = 1 << 7;
const REMOVEFILE_ALLOW_LONG_PATHS: u32 = 1 << 8;
const REMOVEFILE_UNSUPPORTED: u32 = REMOVEFILE_SECURE_7_PASS
    | REMOVEFILE_SECURE_35_PASS
    | REMOVEFILE_SECURE_1_PASS
    | REMOVEFILE_SECURE_3_PASS
    | REMOVEFILE_SECURE_1_PASS_ZERO
    | REMOVEFILE_CROSS_MOUNT
    | REMOVEFILE_ALLOW_LONG_PATHS;
const REMOVEFILE_KNOWN: u32 =
    REMOVEFILE_RECURSIVE | REMOVEFILE_KEEP_PARENT | REMOVEFILE_UNSUPPORTED;

/// `int removefile(const char *path, removefile_state_t state,
/// removefile_flags_t flags)`.
///
/// Removes a file, symlink, or (with `REMOVEFILE_RECURSIVE`) a directory tree
/// without ever following a final or nested symlink. `REMOVEFILE_KEEP_PARENT`
/// keeps a top-level directory while removing its contents.
///
/// # Safety
///
/// `path` is a NUL-terminated string; `state` is null or an opaque handle.
pub unsafe extern "C" fn removefile(path: *const c_char, state: *mut c_void, flags: u32) -> c_int {
    if path.is_null() {
        crate::errno::set(libc::EFAULT);
        return -1;
    }
    if flags & !REMOVEFILE_KNOWN != 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    // FIXME (ACCURACY): `removefile_state_t` callbacks, confirmation and
    // cancellation are not implemented; refuse before mutating anything.
    if !state.is_null() {
        crate::errno::set(libc::ENOTSUP);
        return -1;
    }
    // Known Darwin flags whose semantics (secure overwrite, cross-mount,
    // long-path bypass) cannot be honored here are refused explicitly.
    if flags & REMOVEFILE_UNSUPPORTED != 0 {
        crate::errno::set(libc::ENOTSUP);
        return -1;
    }
    // SAFETY: checked non-null above; caller promises a NUL-terminated string.
    let raw = unsafe { CStr::from_ptr(path) }.to_bytes();
    if raw.is_empty() {
        crate::errno::set(libc::ENOENT);
        return -1;
    }
    let trimmed = strip_trailing_slashes(raw);
    if trimmed.is_empty() {
        // Refusing to unlink the root directory directly.
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let Some((parent, leaf)) = remove_parent(trimmed) else {
        return -1;
    };
    let leaf = resolve_leaf_at(parent.0, leaf);
    let recursive = flags & REMOVEFILE_RECURSIVE != 0;
    let keep_parent = flags & REMOVEFILE_KEEP_PARENT != 0;
    remove_entry_at(parent.0, &leaf, recursive, keep_parent, None)
}

/// Pin even a bare name's parent: another thread can change cwd between calls.
fn remove_parent(trimmed: &[u8]) -> Option<(OwnedFd, CString)> {
    let (parent, leaf) = match trimmed.iter().rposition(|&b| b == b'/') {
        Some(0) => (&b"/"[..], &trimmed[1..]),
        Some(pos) => (&trimmed[..pos], &trimmed[pos + 1..]),
        None => (&b"."[..], trimmed),
    };
    if leaf == b"." || leaf == b".." {
        crate::errno::set(libc::EINVAL);
        return None;
    }
    let (Ok(parent), Ok(leaf)) = (CString::new(parent), CString::new(leaf)) else {
        crate::errno::set(libc::EINVAL);
        return None;
    };
    // Translate only the parent so the final symlink is never resolved.
    let fd = open_dir_with_fallback(&prefix::ns::to_host(&parent));
    if fd < 0 {
        return None;
    }
    Some((OwnedFd(fd), leaf))
}

/// Strip trailing `/` bytes from a guest path so a symlink named `link/` is
/// inspected and unlinked as the link itself rather than traversed.
fn strip_trailing_slashes(mut bytes: &[u8]) -> &[u8] {
    while let Some((&b'/', rest)) = bytes.split_last() {
        bytes = rest;
    }
    bytes
}

struct OwnedFd(c_int);

impl Drop for OwnedFd {
    fn drop(&mut self) {
        let _errno = starnix::errno::Held::now();
        // SAFETY: owned descriptor opened by this module.
        unsafe { libc::close(self.0) };
    }
}

struct OwnedDir(*mut libc::DIR);

impl Drop for OwnedDir {
    fn drop(&mut self) {
        let _errno = starnix::errno::Held::now();
        // SAFETY: directory stream opened by `fdopendir`.
        unsafe { libc::closedir(self.0) };
    }
}

impl OwnedDir {
    fn open_at(dirfd: c_int, name: &CStr) -> Option<Self> {
        // A racing symlink swap must fail rather than escape the tree.
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        // SAFETY: valid directory fd and NUL-terminated entry name.
        let fd = unsafe { libc::openat(dirfd, name.as_ptr(), flags) };
        if fd < 0 {
            return None;
        }
        // SAFETY: `fdopendir` takes ownership only on success.
        let dir = unsafe { libc::fdopendir(fd) };
        if dir.is_null() {
            drop(OwnedFd(fd));
            return None;
        }
        Some(Self(dir))
    }

    fn next_name(&mut self) -> Result<Option<&CStr>, ()> {
        loop {
            crate::errno::set(0);
            // SAFETY: the stream is live and exclusively borrowed.
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                return if crate::errno::get() == 0 {
                    Ok(None)
                } else {
                    Err(())
                };
            }
            // SAFETY: d_name lives until the next read from this stream.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name == c"." || name == c".." {
                continue;
            }
            if name.to_bytes().contains(&b'/') {
                crate::errno::set(libc::EIO);
                return Err(());
            }
            return Ok(Some(name));
        }
    }
}

fn open_dir_with_fallback(host_path: &CStr) -> c_int {
    // Unlink needs write and search, not permission to list the parent.
    #[cfg(target_os = "linux")]
    const SEARCH: c_int = libc::O_PATH;
    // Darwin's <sys/fcntl.h> defines O_SEARCH as O_EXEC | O_DIRECTORY.
    #[cfg(target_os = "macos")]
    const SEARCH: c_int = crate::fcntl::oflag::O_EXEC;
    #[cfg(target_os = "freebsd")]
    const SEARCH: c_int = libc::O_EXEC;
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    const SEARCH: c_int = libc::O_RDONLY;
    let flags = SEARCH | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: NUL-terminated path.
    let fd = unsafe { libc::open(host_path.as_ptr(), flags) };
    if fd >= 0 || crate::errno::get() != libc::ENOENT {
        return fd;
    }
    let Some(folded) = prefix::ns::fold(host_path) else {
        return fd;
    };
    // SAFETY: NUL-terminated folded path.
    unsafe { libc::open(folded.as_ptr(), flags) }
}

fn resolve_leaf_at(parent_fd: c_int, leaf: CString) -> CString {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: valid descriptor, NUL-terminated leaf, writable stat.
    let rc = unsafe { libc::fstatat(parent_fd, leaf.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) };
    if rc == 0 || crate::errno::get() != libc::ENOENT {
        return leaf;
    }
    // An absolute fallback would silently bypass parent_fd in every *at call.
    let _errno = crate::errno::Held::now();
    sole_leaf_at(parent_fd, &leaf).unwrap_or(leaf)
}

fn sole_leaf_at(parent_fd: c_int, leaf: &CStr) -> Option<CString> {
    let mut dir = OwnedDir::open_at(parent_fd, c".")?;
    let mut found = None;
    while let Some(name) = dir.next_name().ok()? {
        if name.to_bytes().eq_ignore_ascii_case(leaf.to_bytes()) {
            if found.is_some() {
                return None;
            }
            found = Some(name.to_owned());
        }
    }
    found
}

/// Remove one entry under `dirfd` without following symlinks, verifying prefix
/// write permissions before touching it.
fn remove_entry_at(
    dirfd: c_int,
    name: &CStr,
    recursive: bool,
    keep_parent: bool,
    root_dev: Option<libc::dev_t>,
) -> c_int {
    let mut st: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: open directory fd, NUL-terminated entry name.
    if unsafe { libc::fstatat(dirfd, name.as_ptr(), &mut st, libc::AT_SYMLINK_NOFOLLOW) } != 0 {
        return -1;
    }
    if root_dev.is_some_and(|dev| st.st_dev != dev) {
        crate::errno::set(libc::EXDEV);
        return -1;
    }
    let is_dir = (st.st_mode & libc::S_IFMT) == libc::S_IFDIR;
    if !is_dir {
        if !may_write_at(dirfd, name.as_ptr()) {
            return -1;
        }
        // SAFETY: `name` is not a directory (may be a symlink, never followed).
        return unsafe { libc::unlinkat(dirfd, name.as_ptr(), 0) };
    }
    if !recursive {
        if keep_parent {
            return 0;
        }
        if !may_write_at(dirfd, name.as_ptr()) {
            return -1;
        }
        // SAFETY: removes only an empty directory.
        return unsafe { libc::unlinkat(dirfd, name.as_ptr(), libc::AT_REMOVEDIR) };
    }
    if !keep_parent && !may_write_at(dirfd, name.as_ptr()) {
        return -1;
    }
    let Some(mut dir) = OwnedDir::open_at(dirfd, name) else {
        return -1;
    };
    // Check the directory we actually opened, not the earlier path lookup.
    // SAFETY: dir owns the stream and its fd until after the child calls.
    let cur_fd = unsafe { libc::dirfd(dir.0) };
    if unsafe { libc::fstat(cur_fd, &mut st) } != 0 {
        return -1;
    }
    let root_dev = root_dev.unwrap_or(st.st_dev);
    if st.st_dev != root_dev {
        crate::errno::set(libc::EXDEV);
        return -1;
    }
    let mut children = Vec::new();
    loop {
        match dir.next_name() {
            Ok(Some(name)) => children.push(name.to_owned()),
            Ok(None) => break,
            Err(()) => return -1,
        }
    }
    for child in &children {
        if remove_entry_at(cur_fd, child, true, false, Some(root_dev)) != 0 {
            return -1;
        }
    }
    drop(dir);
    if keep_parent {
        return 0;
    }
    if !may_write_at(dirfd, name.as_ptr()) {
        return -1;
    }
    // SAFETY: children have been removed; remove the directory itself.
    unsafe { libc::unlinkat(dirfd, name.as_ptr(), libc::AT_REMOVEDIR) }
}

/// `int unlinkat(int, const char *, int)`
///
/// Darwin spells `AT_FDCWD` and `AT_REMOVEDIR` its own way. A dataless
/// directory is one whose contents live elsewhere, which no host directory
/// is, so `AT_REMOVEDIR_DATALESS` is plain `AT_REMOVEDIR`.
///
/// # Safety
///
/// `path` is a NUL-terminated string and `dirfd` a directory descriptor or
/// Darwin's `AT_FDCWD`.
pub unsafe extern "C" fn unlinkat(dirfd: c_int, path: *const c_char, flag: c_int) -> c_int {
    const DARWIN_AT_REMOVEDIR: c_int = 0x0080;
    const DARWIN_AT_REMOVEDIR_DATALESS: c_int = 0x0100;
    let removes_dir = DARWIN_AT_REMOVEDIR | DARWIN_AT_REMOVEDIR_DATALESS;
    let beneath = crate::stat::beneath::SUPPORTED;
    if flag & !(removes_dir | beneath) != 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let host_flag = match flag & removes_dir {
        0 => 0,
        _ => libc::AT_REMOVEDIR,
    };
    crate::stat::with_fallback_at(dirfd, path, |path| {
        if !crate::stat::may_write_at(dirfd, path) {
            return (-1, false);
        }
        let rc = match flag & beneath {
            // SAFETY: the caller's descriptor, and a translated path.
            0 => unsafe { libc::unlinkat(dirfd, path, host_flag) },
            _ => unsafe { crate::stat::beneath::unlinkat(dirfd, path, host_flag) },
        };
        (unlinked_as_darwin(rc), rc == 0)
    })
}

/// `int mkdir(const char *, mode_t)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn mkdir(path: *const c_char, mode: libc::mode_t) -> c_int {
    let Some(path) = host(path) else {
        crate::errno::set(libc::EFAULT);
        return -1;
    };
    make_dir(libc::AT_FDCWD, &path, mode)
}

/// `int mkdirat(int, const char *, mode_t)`
///
/// The path stays relative to `dirfd`, so the directory is made where the
/// descriptor now is even after it was renamed, as the host's `mkdirat` would.
///
/// # Safety
///
/// `path` is a NUL-terminated string and `dirfd` a directory descriptor or
/// Darwin's `AT_FDCWD`.
pub unsafe extern "C" fn mkdirat(dirfd: c_int, path: *const c_char, mode: libc::mode_t) -> c_int {
    if path.is_null() {
        crate::errno::set(libc::EFAULT);
        return -1;
    }
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    // SAFETY: non-null, and a `const char *` is NUL-terminated by contract.
    let path = prefix::ns::to_host_at(dirfd, unsafe { CStr::from_ptr(path) });
    make_dir(dirfd, &path, mode)
}

/// `int mkfifo(const char *, mode_t)`
///
/// # Safety
///
/// As [`mkdir`].
pub unsafe extern "C" fn mkfifo(path: *const c_char, mode: libc::mode_t) -> c_int {
    // SAFETY: the caller's.
    unsafe { mkfifoat(crate::stat::DARWIN_AT_FDCWD, path, mode) }
}

/// `int mkfifoat(int, const char *, mode_t)`
///
/// # Safety
///
/// As [`mkdirat`].
pub unsafe extern "C" fn mkfifoat(dirfd: c_int, path: *const c_char, mode: libc::mode_t) -> c_int {
    if path.is_null() {
        crate::errno::set(libc::EFAULT);
        return -1;
    }
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    // SAFETY: non-null, and a `const char *` is NUL-terminated by contract.
    let path = prefix::ns::to_host_at(dirfd, unsafe { CStr::from_ptr(path) });
    let kind = libc::S_IFIFO | (mode & !libc::S_IFMT);
    // SAFETY: a NUL-terminated path, and the caller's descriptor.
    let rc = unsafe { libc::mknodat(dirfd, path.as_ptr(), kind, 0) };
    if rc == 0 && crate::credentials::creates_as_another() {
        crate::credentials::created(dirfd, &path);
    }
    rc
}

/// `int mknod(const char *, mode_t, dev_t)`
///
/// # Safety
///
/// As [`mkdir`].
pub unsafe extern "C" fn mknod(path: *const c_char, mode: libc::mode_t, device: i32) -> c_int {
    // SAFETY: the caller's.
    unsafe { mknodat(crate::stat::DARWIN_AT_FDCWD, path, mode, device) }
}

/// `int mknodat(int, const char *, mode_t, dev_t)`
///
/// Darwin makes a FIFO for anybody and everything else for the superuser,
/// which the host does not take this process for.
///
/// # Safety
///
/// As [`mkdirat`].
pub unsafe extern "C" fn mknodat(
    dirfd: c_int,
    path: *const c_char,
    mode: libc::mode_t,
    _device: i32,
) -> c_int {
    if mode & libc::S_IFMT == libc::S_IFIFO {
        // SAFETY: the caller's.
        return unsafe { mkfifoat(dirfd, path, mode) };
    }
    crate::errno::set(libc::EPERM);
    -1
}

/// Make the directory at host path `path`, relative to `dirfd`, and record it
/// as the guest's when it is acting as another user.
///
/// No fold: the directory is one this call is about to create, and a
/// case-insensitive reading of a name that does not exist yet would answer
/// about a different directory. No `may_write` either: a name the prefix's
/// base owns already exists, and the host answers `EEXIST` for it.
fn make_dir(dirfd: c_int, path: &CStr, mode: libc::mode_t) -> c_int {
    // SAFETY: a NUL-terminated path, and the caller's descriptor.
    let rc = unsafe { libc::mkdirat(dirfd, path.as_ptr(), mode) };
    if rc == 0 && crate::credentials::creates_as_another() {
        crate::credentials::created(dirfd, path);
    }
    rc
}

/// `int chmod(const char *, mode_t)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn chmod(path: *const c_char, mode: libc::mode_t) -> c_int {
    with_fallback(path, |path| {
        if !may_write(path) {
            return (-1, false);
        }
        let rc = unsafe { libc::chmod(path, mode) };
        (rc, rc == 0)
    })
}

/// `int lchmod(const char *, mode_t)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn lchmod(path: *const c_char, mode: libc::mode_t) -> c_int {
    // SAFETY: the caller's.
    unsafe {
        fchmodat(
            crate::stat::DARWIN_AT_FDCWD,
            path,
            mode,
            DARWIN_AT_SYMLINK_NOFOLLOW,
        )
    }
}

/// `key_t ftok(const char *, int)`: made of the file's identity, so of the
/// guest's file and not the host's at the same path.
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn ftok(path: *const c_char, id: c_int) -> libc::key_t {
    with_fallback(path, |path| {
        // SAFETY: a NUL-terminated host path.
        let key = unsafe { libc::ftok(path, id) };
        (key, key != -1)
    })
}

/// `char *getwd(char *)`
///
/// # Safety
///
/// `buffer` is writable for `MAXPATHLEN` bytes.
pub unsafe extern "C" fn getwd(buffer: *mut c_char) -> *mut c_char {
    // SAFETY: the caller's.
    unsafe { getcwd(buffer, DARWIN_PATH_MAX as libc::size_t) }
}

/// `nl_catd catopen(const char *, int)`
///
/// FIXME (ACCURACY): a name without a slash is looked for along `NLSPATH` and
/// in the system's message catalogs, which a prefix has none of.
///
/// # Safety
///
/// `name` is a NUL-terminated string.
#[cfg(target_os = "macos")]
pub unsafe extern "C" fn catopen(name: *const c_char, flag: c_int) -> *mut c_void {
    unsafe extern "C" {
        fn catopen(name: *const c_char, flag: c_int) -> *mut c_void;
    }
    const FAILED: *mut c_void = usize::MAX as *mut c_void;
    // SAFETY: the caller's string.
    if name.is_null() || !unsafe { CStr::from_ptr(name) }.to_bytes().contains(&b'/') {
        crate::errno::set(libc::ENOENT);
        return FAILED;
    }
    with_fallback(name, |path| {
        // SAFETY: a NUL-terminated host path.
        let catalog = unsafe { catopen(path, flag) };
        (catalog, catalog != FAILED)
    })
}

const DARWIN_AT_SYMLINK_NOFOLLOW: c_int = 0x20;

/// `int fchmodat(int fd, const char *path, mode_t mode, int flag)`
///
/// Darwin spells `AT_FDCWD` and `AT_SYMLINK_NOFOLLOW` its own way; any other
/// flag is refused.
///
/// # Safety
///
/// `path` is a NUL-terminated string and `dirfd` a directory descriptor or
/// Darwin's `AT_FDCWD`.
pub unsafe extern "C" fn fchmodat(
    dirfd: c_int,
    path: *const c_char,
    mode: libc::mode_t,
    flag: c_int,
) -> c_int {
    if flag & !DARWIN_AT_SYMLINK_NOFOLLOW != 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let host_flag = if flag & DARWIN_AT_SYMLINK_NOFOLLOW != 0 {
        libc::AT_SYMLINK_NOFOLLOW
    } else {
        0
    };
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    crate::stat::with_fallback_at(dirfd, path, |path| {
        if !crate::stat::may_write_at(dirfd, path) {
            return (-1, false);
        }
        let rc = unsafe { libc::fchmodat(dirfd, path, mode, host_flag) };
        (rc, rc == 0)
    })
}

/// `chown` as the guest's ids have it, on the file at `found`.
///
/// On the prefix's drive the host is not asked at all: who may give a file to
/// whom is decided by the guest's ids, by Darwin's rule - root may give
/// anything to anybody, an owner may change the group to one they are in - and
/// the new owner is recorded on the file, where `stat` finds it (see
/// `prefix::ownership`). That is `fakeroot`'s `chown`.
///
/// Off the drive the host's `chown` stands, except that a guest that is root
/// is told a refusal worked: there is nowhere to record it, and a program that
/// is root does not expect `chown` to fail.
///
/// # Safety
///
/// `found` names a file by a NUL-terminated path, or a descriptor.
unsafe fn chown_as_guest(
    found: crate::stat::Found<'_>,
    uid: libc::uid_t,
    gid: libc::gid_t,
    host_chown: impl FnOnce() -> c_int,
) -> c_int {
    use crate::stat::Found;
    let mut host: libc::stat = unsafe { std::mem::zeroed() };
    let rc = unsafe {
        match found {
            Found::Fd(fd) => libc::fstat(fd, &mut host),
            Found::Path(path, true) => libc::stat(path.as_ptr(), &mut host),
            Found::Path(path, false) => libc::lstat(path.as_ptr(), &mut host),
            Found::At(dirfd, path, follow) => libc::fstatat(
                dirfd,
                path.as_ptr(),
                &mut host,
                if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW },
            ),
        }
    };
    if rc != 0 {
        return -1;
    }
    let me = crate::credentials::current();
    if !prefix::ownership::inside(found, host.st_dev as u64) {
        let rc = host_chown();
        if rc != 0 && crate::errno::get() == libc::EPERM && me.is_root() {
            return 0;
        }
        return rc;
    }
    let seen = crate::stat::as_seen(&host, found);
    let uid = if uid == u32::MAX { seen.uid } else { uid };
    let gid = if gid == u32::MAX { seen.gid } else { gid };
    let allowed = me.is_root() || (me.euid == seen.uid && uid == seen.uid && me.in_group(gid));
    if !allowed {
        crate::errno::set(libc::EPERM);
        return -1;
    }
    // FIXME (ACCURACY): a filesystem that keeps no user attributes, and a
    // symlink on Linux, which may not carry one, cannot hold the record; the
    // change is reported as made and the old owner stays.
    let _ = prefix::ownership::record(found, host.st_dev as u64, Some((uid, gid)));
    0
}

/// `int chown(const char *, uid_t, gid_t)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn chown(path: *const c_char, uid: libc::uid_t, gid: libc::gid_t) -> c_int {
    with_fallback(path, |path| {
        // SAFETY: a NUL-terminated host path.
        let found = crate::stat::Found::Path(unsafe { CStr::from_ptr(path) }, true);
        let rc = unsafe { chown_as_guest(found, uid, gid, || libc::chown(path, uid, gid)) };
        (rc, rc == 0)
    })
}

/// `int fchown(int, uid_t, gid_t)`
pub extern "C" fn fchown(fd: c_int, uid: libc::uid_t, gid: libc::gid_t) -> c_int {
    // SAFETY: the caller's descriptor.
    unsafe {
        chown_as_guest(crate::stat::Found::Fd(fd), uid, gid, || {
            libc::fchown(fd, uid, gid)
        })
    }
}

/// `int fchownat(int fd, const char *path, uid_t, gid_t, int flag)`
///
/// Darwin spells `AT_FDCWD` and `AT_SYMLINK_NOFOLLOW` its own way; any other
/// flag has no meaning here and is refused.
///
/// # Safety
///
/// `path` is a NUL-terminated string and `dirfd` a directory descriptor or
/// Darwin's `AT_FDCWD`.
pub unsafe extern "C" fn fchownat(
    dirfd: c_int,
    path: *const c_char,
    uid: libc::uid_t,
    gid: libc::gid_t,
    flag: c_int,
) -> c_int {
    const DARWIN_AT_SYMLINK_NOFOLLOW: c_int = 0x20;
    if flag & !DARWIN_AT_SYMLINK_NOFOLLOW != 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let follow = flag & DARWIN_AT_SYMLINK_NOFOLLOW == 0;
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let host_flag = if follow { 0 } else { libc::AT_SYMLINK_NOFOLLOW };
    crate::stat::with_fallback_at(dirfd, path, |path| {
        // SAFETY: a NUL-terminated host path.
        let found = crate::stat::Found::At(dirfd, unsafe { CStr::from_ptr(path) }, follow);
        let rc = unsafe {
            chown_as_guest(found, uid, gid, || {
                libc::fchownat(dirfd, path, uid, gid, host_flag)
            })
        };
        (rc, rc == 0)
    })
}

/// `int lchown(const char *, uid_t, gid_t)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn lchown(path: *const c_char, uid: libc::uid_t, gid: libc::gid_t) -> c_int {
    with_fallback(path, |path| {
        // SAFETY: a NUL-terminated host path.
        let found = crate::stat::Found::Path(unsafe { CStr::from_ptr(path) }, false);
        let rc = unsafe { chown_as_guest(found, uid, gid, || libc::lchown(path, uid, gid)) };
        (rc, rc == 0)
    })
}

/// `int lchflags(const char *, uint32_t)`
///
/// The host has no equivalent operation for symlink flags. Still resolve the
/// guest path and report ordinary lookup errors before returning unsupported.
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn lchflags(path: *const c_char, _flags: u32) -> c_int {
    with_fallback(path, |path| {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `path` is a NUL-terminated path and `stat` is writable.
        let rc = unsafe { libc::lstat(path, stat.as_mut_ptr()) };
        if rc != 0 {
            return (rc, false);
        }
        crate::errno::set(libc::ENOTSUP);
        (-1, false)
    })
}

/// `int chflags(const char *, uint32_t)`
///
/// FIXME (ACCURACY): refused off macOS, which has no file flags to set.
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn chflags(path: *const c_char, flags: u32) -> c_int {
    #[cfg(target_os = "macos")]
    return with_fallback(path, |path| {
        if !may_write(path) {
            return (-1, false);
        }
        // SAFETY: a NUL-terminated host path.
        let rc = unsafe { libc::chflags(path, flags) };
        (rc, rc == 0)
    });
    #[cfg(not(target_os = "macos"))]
    // SAFETY: the caller's obligation, unchanged.
    unsafe {
        lchflags(path, flags)
    }
}

/// `int fchflags(int, uint32_t)`, refused as [`lchflags`] is once the
/// descriptor is known to be open.
pub extern "C" fn fchflags(fd: c_int, _flags: u32) -> c_int {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: a `stat` to fill, for the descriptor check alone.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return -1;
    }
    crate::errno::set(libc::ENOTSUP);
    -1
}

/// `int undelete(const char *)`
///
/// Recovery is not supported, but validate the path as an existing object so
/// missing paths retain the usual filesystem error. This never changes files.
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn undelete(path: *const c_char) -> c_int {
    with_fallback(path, |path| {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: `path` is a NUL-terminated path and `stat` is writable.
        let rc = unsafe { libc::lstat(path, stat.as_mut_ptr()) };
        if rc != 0 {
            return (rc, false);
        }
        crate::errno::set(libc::ENOTSUP);
        (-1, false)
    })
}

/// `int truncate(const char *, off_t)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn truncate(path: *const c_char, length: libc::off_t) -> c_int {
    with_fallback(path, |path| {
        if !may_write(path) {
            return (-1, false);
        }
        let rc = unsafe { libc::truncate(path, length) };
        (rc, rc == 0)
    })
}

/// Darwin's `lseek` whence values. The first three are POSIX's everywhere, but
/// Linux and FreeBSD number `SEEK_DATA` and `SEEK_HOLE` the other way round.
mod whence {
    pub const SEEK_SET: i32 = 0;
    pub const SEEK_CUR: i32 = 1;
    pub const SEEK_END: i32 = 2;
    pub const SEEK_HOLE: i32 = 3;
    pub const SEEK_DATA: i32 = 4;
}

/// `off_t lseek(int fd, off_t offset, int whence)`
pub extern "C" fn lseek(fd: c_int, offset: libc::off_t, whence: c_int) -> libc::off_t {
    let host = match whence {
        whence::SEEK_SET => libc::SEEK_SET,
        whence::SEEK_CUR => libc::SEEK_CUR,
        whence::SEEK_END => libc::SEEK_END,
        whence::SEEK_HOLE => libc::SEEK_HOLE,
        whence::SEEK_DATA => libc::SEEK_DATA,
        _ => {
            crate::errno::set(libc::EINVAL);
            return -1;
        }
    };
    // SAFETY: `lseek` reads no memory of the caller's.
    unsafe { libc::lseek(fd, offset, host) }
}

/// `int link(const char *, const char *)`
///
/// # Safety
///
/// Both arguments are NUL-terminated strings.
pub unsafe extern "C" fn link(from: *const c_char, to: *const c_char) -> c_int {
    with_pair(from, to, |from, to| {
        if !may_write(to) {
            return -1;
        }
        unsafe { libc::link(from, to) }
    })
}

/// `int linkat(int, const char *, int, const char *, int flag)`
///
/// Darwin spells `AT_FDCWD` and `AT_SYMLINK_FOLLOW` its own way; any other
/// flag is refused.
///
/// # Safety
///
/// Both paths are NUL-terminated strings.
pub unsafe extern "C" fn linkat(
    from_dirfd: c_int,
    from: *const c_char,
    to_dirfd: c_int,
    to: *const c_char,
    flag: c_int,
) -> c_int {
    const DARWIN_AT_SYMLINK_FOLLOW: c_int = 0x40;
    if flag & !DARWIN_AT_SYMLINK_FOLLOW != 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let host_flag = if flag & DARWIN_AT_SYMLINK_FOLLOW != 0 {
        libc::AT_SYMLINK_FOLLOW
    } else {
        0
    };
    let dirfd = |fd| match fd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let (Some(from), Some(to)) = (
        host_at(dirfd(from_dirfd), from),
        host_at(dirfd(to_dirfd), to),
    ) else {
        crate::errno::set(libc::EFAULT);
        return -1;
    };
    if !may_write(to.as_ptr()) {
        return -1;
    }
    // SAFETY: two NUL-terminated host paths.
    unsafe {
        libc::linkat(
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            host_flag,
        )
    }
}

/// `int clonefileat(int, const char *, int, const char *, int)`
///
/// This host does not expose Darwin's copy-on-write operation, so files and
/// directories are copied independently. `CLONE_NOFOLLOW` preserves a source
/// link.
///
/// # Safety
///
/// Both paths are NUL-terminated and both descriptors are valid or Darwin's
/// `AT_FDCWD`.
pub unsafe extern "C" fn clonefileat(
    from_dirfd: c_int,
    from: *const c_char,
    to_dirfd: c_int,
    to: *const c_char,
    flags: c_int,
) -> c_int {
    const CLONE_NOFOLLOW: c_int = 1;
    const CLONE_NOOWNERCOPY: c_int = 2;
    const CLONE_ACL: c_int = 4;
    if flags & !(CLONE_NOFOLLOW | CLONE_NOOWNERCOPY | CLONE_ACL) != 0 {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    if flags & CLONE_ACL != 0 {
        crate::errno::set(libc::ENOTSUP);
        return -1;
    }
    if from.is_null() || to.is_null() {
        crate::errno::set(libc::EFAULT);
        return -1;
    }
    let from_dirfd = match from_dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let to_dirfd = match to_dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let (Some(from), Some(to)) = (host_at(from_dirfd, from), host_at(to_dirfd, to)) else {
        crate::errno::set(libc::EINVAL);
        return -1;
    };
    let mut from_resolved = from.clone();
    let from_path = with_host_fallback(&from, |path| {
        from_resolved = unsafe { CStr::from_ptr(path) }.to_owned();
        let source = unsafe { CStr::from_ptr(path) };
        let source = Path::new(std::ffi::OsStr::from_bytes(source.to_bytes()));
        let result = match flags & CLONE_NOFOLLOW != 0 {
            true => libc::os::fs::symlink_metadata(source),
            false => libc::os::fs::metadata(source),
        };
        match result {
            Ok(_) => (true, true),
            Err(error) => {
                crate::errno::set(error.errno().unwrap_or(libc::EIO));
                (false, false)
            }
        }
    });
    if !from_path {
        return -1;
    }
    let from_path = Path::new(std::ffi::OsStr::from_bytes(from_resolved.to_bytes()));
    with_host_fallback(&to, |destination| {
        if !may_write(destination) {
            return (-1, true);
        }
        let destination = Path::new(std::ffi::OsStr::from_bytes(
            unsafe { CStr::from_ptr(destination) }.to_bytes(),
        ));
        match crate::clonecopy::clonefile(from_path, destination, flags & CLONE_NOFOLLOW != 0) {
            Ok(()) => (0, true),
            Err(error) => {
                crate::errno::set(error.errno().unwrap_or(libc::EIO));
                (-1, true)
            }
        }
    })
}

/// `int clonefile(const char *, const char *, uint32_t)`
///
/// # Safety
///
/// Both paths are NUL-terminated strings.
pub unsafe extern "C" fn clonefile(from: *const c_char, to: *const c_char, flags: c_int) -> c_int {
    let here = crate::stat::DARWIN_AT_FDCWD;
    unsafe { clonefileat(here, from, here, to, flags) }
}

/// `int renamex_np(const char *, const char *, unsigned int)`
///
/// # Safety
///
/// Both paths are NUL-terminated strings.
pub unsafe extern "C" fn renamex_np(from: *const c_char, to: *const c_char, flags: u32) -> c_int {
    let here = crate::stat::DARWIN_AT_FDCWD;
    // SAFETY: the caller's.
    unsafe { renameatx_np(here, from, here, to, flags) }
}

/// `int renameatx_np(int, const char *, int, const char *, unsigned int)`
///
/// `RENAME_SWAP` and `RENAME_EXCL` are Linux's `RENAME_EXCHANGE` and
/// `RENAME_NOREPLACE`, and FreeBSD's `RENAME_NOREPLACE` too; a host without
/// the flag refuses it rather than rename without the guarantee asked for.
///
/// # Safety
///
/// Both paths are NUL-terminated strings.
pub unsafe extern "C" fn renameatx_np(
    from_dirfd: c_int,
    from: *const c_char,
    to_dirfd: c_int,
    to: *const c_char,
    flags: u32,
) -> c_int {
    const RENAME_SWAP: u32 = 2;
    const RENAME_EXCL: u32 = 4;
    if flags & !(RENAME_SWAP | RENAME_EXCL) != 0 || flags == RENAME_SWAP | RENAME_EXCL {
        crate::errno::set(libc::EINVAL);
        return -1;
    }
    let dirfd = |fd| match fd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let (Some(from), Some(to)) = (
        host_at(dirfd(from_dirfd), from),
        host_at(dirfd(to_dirfd), to),
    ) else {
        crate::errno::set(libc::EFAULT);
        return -1;
    };
    // Both ends, as `rename`: a system file renamed away is as gone as one deleted.
    if !may_write(from.as_ptr()) || !may_write(to.as_ptr()) {
        return -1;
    }
    #[cfg(any(target_os = "linux", windows))]
    {
        let mut linux = 0;
        if flags & RENAME_SWAP != 0 {
            linux |= libc::RENAME_EXCHANGE;
        }
        if flags & RENAME_EXCL != 0 {
            linux |= libc::RENAME_NOREPLACE;
        }
        // SAFETY: two NUL-terminated host paths.
        unsafe {
            libc::renameat2(
                libc::AT_FDCWD,
                from.as_ptr(),
                libc::AT_FDCWD,
                to.as_ptr(),
                linux,
            )
        }
    }
    #[cfg(target_os = "freebsd")]
    {
        // FreeBSD has `RENAME_NOREPLACE` but nothing that swaps.
        if flags & RENAME_SWAP != 0 {
            crate::errno::set(libc::ENOTSUP);
            return -1;
        }
        if flags & RENAME_EXCL != 0 {
            let Some(renameat2) = freebsd_renameat2() else {
                crate::errno::set(libc::ENOTSUP);
                return -1;
            };
            // SAFETY: two NUL-terminated host paths.
            return unsafe {
                renameat2(
                    libc::AT_FDCWD,
                    from.as_ptr(),
                    libc::AT_FDCWD,
                    to.as_ptr(),
                    libc::RENAME_NOREPLACE,
                )
            };
        }
        // SAFETY: two NUL-terminated host paths.
        unsafe { libc::rename(from.as_ptr(), to.as_ptr()) }
    }
    #[cfg(target_os = "macos")]
    // SAFETY: two NUL-terminated host paths, and the flags checked above.
    unsafe {
        libc::renamex_np(from.as_ptr(), to.as_ptr(), flags)
    }
    #[cfg(not(any(
        target_os = "linux",
        windows,
        target_os = "freebsd",
        target_os = "macos"
    )))]
    {
        if flags != 0 {
            crate::errno::set(libc::ENOTSUP);
            return -1;
        }
        // SAFETY: two NUL-terminated host paths.
        unsafe { libc::rename(from.as_ptr(), to.as_ptr()) }
    }
}

/// The host's `renameat2`, which FreeBSD's libc has from 15.0 on.
///
/// Looked up rather than linked, so that a build made on 14 - the oldest
/// release a binary is meant to run on - still loads there and refuses only
/// the exclusive rename.
#[cfg(target_os = "freebsd")]
fn freebsd_renameat2()
-> Option<unsafe extern "C" fn(c_int, *const c_char, c_int, *const c_char, u32) -> c_int> {
    static FOUND: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    let found = *FOUND.get_or_init(|| {
        // SAFETY: a NUL-terminated name looked up in the global scope.
        unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"renameat2".as_ptr()) as usize }
    });
    // SAFETY: a non-null `renameat2` from FreeBSD's libc has this signature.
    (found != 0).then(|| unsafe { std::mem::transmute::<usize, _>(found) })
}

/// `int renameat(int, const char *, int, const char *)`
///
/// # Safety
///
/// Both paths are NUL-terminated strings.
pub unsafe extern "C" fn renameat(
    from_dirfd: c_int,
    from: *const c_char,
    to_dirfd: c_int,
    to: *const c_char,
) -> c_int {
    unsafe { renameatx_np(from_dirfd, from, to_dirfd, to, 0) }
}

/// `int rename(const char *, const char *)`
///
/// # Safety
///
/// Both arguments are NUL-terminated strings.
pub unsafe extern "C" fn rename(from: *const c_char, to: *const c_char) -> c_int {
    with_pair(from, to, |from, to| {
        // Both ends: a system file renamed away is as gone as one deleted.
        if !may_write(from) || !may_write(to) {
            return -1;
        }
        unsafe { libc::rename(from, to) }
    })
}

/// `int symlink(const char *target, const char *link)`
///
/// The *target* is translated too, and deliberately: it is stored in the link
/// verbatim, and an absolute one is read back by [`crate::stat::readlink`],
/// which spells a host target the guest's way. Storing the host spelling is
/// what makes those two agree, and it is also what lets a host tool follow a
/// link a guest made.
///
/// # Safety
///
/// Both arguments are NUL-terminated strings.
pub unsafe extern "C" fn symlink(target: *const c_char, link: *const c_char) -> c_int {
    let (Some(target), Some(link)) = (host(target), host(link)) else {
        crate::errno::set(libc::EFAULT);
        return -1;
    };
    if !may_write(link.as_ptr()) {
        return -1;
    }
    // SAFETY: two NUL-terminated paths.
    unsafe { libc::symlink(target.as_ptr(), link.as_ptr()) }
}

/// `int symlinkat(const char *target, int fd, const char *link)`
///
/// The target is translated as [`symlink`]'s is.
///
/// # Safety
///
/// Both paths are NUL-terminated strings.
pub unsafe extern "C" fn symlinkat(
    target: *const c_char,
    dirfd: c_int,
    link: *const c_char,
) -> c_int {
    let dirfd = match dirfd {
        crate::stat::DARWIN_AT_FDCWD => libc::AT_FDCWD,
        fd => fd,
    };
    let (Some(target), Some(link)) = (host(target), host_at(dirfd, link)) else {
        crate::errno::set(libc::EFAULT);
        return -1;
    };
    if !may_write(link.as_ptr()) {
        return -1;
    }
    // SAFETY: two NUL-terminated paths.
    unsafe { libc::symlink(target.as_ptr(), link.as_ptr()) }
}

/// `int mkstemp(char *template)`
///
/// # Safety
///
/// `template` is a NUL-terminated string ending in `X`s, writable for its own
/// length.
pub unsafe extern "C" fn mkstemp(template: *mut c_char) -> c_int {
    // SAFETY: the caller's obligations, passed on.
    unsafe { mkstemps(template, 0) }
}

/// `int mkstemps(char *template, int suffixlen)`: [`mkstemp`] with the last
/// `suffixlen` characters kept after the `X`s.
///
/// # Safety
///
/// `template` is a NUL-terminated string, writable for its own length.
pub unsafe extern "C" fn mkstemps(template: *mut c_char, suffixlen: c_int) -> c_int {
    let Some(mut made) = (unsafe { Template::new(template, suffixlen) }) else {
        return -1;
    };
    // SAFETY: a writable NUL-terminated template, with `suffix` bytes after
    // its `X`s.
    let fd = unsafe {
        libc::mkstemps(
            made.host.as_mut_ptr().cast::<c_char>(),
            made.suffix as c_int,
        )
    };
    if fd < 0 {
        return fd;
    }
    made.finish();
    fd
}

/// `char *mkdtemp(char *template)`
///
/// # Safety
///
/// As [`mkstemp`].
pub unsafe extern "C" fn mkdtemp(template: *mut c_char) -> *mut c_char {
    let Some(mut made) = (unsafe { Template::new(template, 0) }) else {
        return std::ptr::null_mut();
    };
    // SAFETY: a writable NUL-terminated template.
    if unsafe { libc::mkdtemp(made.host.as_mut_ptr().cast::<c_char>()) }.is_null() {
        return std::ptr::null_mut();
    }
    made.finish();
    // Darwin answers with the caller's own buffer.
    template
}

/// `char *mkdtempat_np(int dfd, char *path)`: [`mkdtemp`] with a template
/// relative to a directory descriptor.
///
/// The host has no such call, so the name is made here: each trailing `X` is
/// replaced from the host's random source and `mkdirat` tried, until a name is
/// free. The template is changed in place, as `mkdtemp` changes it.
///
/// # Safety
///
/// `path` is a writable NUL-terminated template.
pub unsafe extern "C" fn mkdtempat_np(dfd: c_int, path: *mut c_char) -> *mut c_char {
    if path.is_null() {
        crate::errno::set(libc::EFAULT);
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's string.
    let relative = unsafe { *path } as u8 != b'/';
    if dfd == crate::stat::DARWIN_AT_FDCWD || !relative {
        // SAFETY: the caller's template.
        return unsafe { mkdtemp(path) };
    }
    // SAFETY: the caller's NUL-terminated, writable template.
    let template = unsafe { std::slice::from_raw_parts_mut(path.cast::<u8>(), libc::strlen(path)) };
    let xs = template.iter().rev().take_while(|b| **b == b'X').count();
    if xs == 0 {
        crate::errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    }
    const ALPHABET: &[u8] = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let start = template.len() - xs;
    for _ in 0..1000 {
        let mut random = vec![0u8; xs];
        if getrandom::fill(&mut random).is_err() {
            crate::errno::set(libc::EIO);
            return std::ptr::null_mut();
        }
        for (slot, byte) in template[start..].iter_mut().zip(random) {
            *slot = ALPHABET[byte as usize % ALPHABET.len()];
        }
        // SAFETY: the template, rewritten in place and still NUL-terminated.
        if make_dir(dfd, unsafe { CStr::from_ptr(path) }, 0o700) == 0 {
            return path;
        }
        if crate::errno::get() != libc::EEXIST {
            return std::ptr::null_mut();
        }
    }
    crate::errno::set(libc::EEXIST);
    std::ptr::null_mut()
}

/// Darwin's temporary-name alphabet, in its order: a collision advances a
/// character to the next one here.
const TEMP_PADCHAR: &[u8] = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

/// `char *_mktemp(char *path)`, which Darwin's `mktemp` is.
///
/// Darwin's `_gettemp` without a descriptor: the trailing `X`s are randomised,
/// then the name is stepped through the alphabet until `lstat` finds nothing.
/// Only the guest's buffer is rewritten; each candidate is looked up by its
/// guest spelling, case-folded as every other lookup is.
///
/// # Safety
///
/// `path` is a writable NUL-terminated template.
pub unsafe extern "C" fn _mktemp(path: *mut c_char) -> *mut c_char {
    if path.is_null() {
        crate::errno::set(libc::EFAULT);
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's NUL-terminated string.
    let len = unsafe { libc::strlen(path) };
    if len >= DARWIN_PATH_MAX {
        crate::errno::set(libc::ENAMETOOLONG);
        return std::ptr::null_mut();
    }
    if len == 0 {
        crate::errno::set(libc::EINVAL);
        return std::ptr::null_mut();
    }
    // SAFETY: the caller's template, writable for its own length.
    let template = unsafe { std::slice::from_raw_parts_mut(path.cast::<u8>(), len) };
    let start = len - template.iter().rev().take_while(|b| **b == b'X').count();
    let mut random = vec![0u8; (len - start) * size_of::<u32>()];
    if getrandom::fill(&mut random).is_err() {
        crate::errno::set(libc::EIO);
        return std::ptr::null_mut();
    }
    for (slot, word) in template[start..]
        .iter_mut()
        .zip(random.chunks_exact(size_of::<u32>()))
    {
        let word = u32::from_ne_bytes(word.try_into().unwrap());
        *slot = TEMP_PADCHAR[word as usize % TEMP_PADCHAR.len()];
    }
    let first = template[start..].to_vec();
    loop {
        // SAFETY: the template, rewritten in place and still NUL-terminated;
        // a null `struct stat` asks only whether the name exists.
        if unsafe { crate::stat::lstat(template.as_ptr().cast(), std::ptr::null_mut()) } != 0 {
            return match crate::errno::get() {
                libc::ENOENT => path,
                _ => std::ptr::null_mut(),
            };
        }
        // Count through every name the `X`s can spell, as an odometer started
        // at the first random draw, so each is tried once.
        let mut at = start;
        loop {
            if at == len {
                crate::errno::set(libc::EEXIST);
                return std::ptr::null_mut();
            }
            let next = TEMP_PADCHAR
                .iter()
                .position(|c| *c == template[at])
                .map_or(0, |i| (i + 1) % TEMP_PADCHAR.len());
            template[at] = TEMP_PADCHAR[next];
            if template[at] != first[at - start] {
                break;
            }
            at += 1;
        }
    }
}

/// A `mkstemp`-family template, in the caller's buffer and as the host
/// spells it.
///
/// The host call rewrites only the `X`s before the suffix, and the suffix and
/// those `X`s end both spellings alike, so they are what goes back: the rest of
/// the host spelling may be longer or shorter than the guest's, as for
/// `/tmp//x_XXXXXX`.
struct Template {
    guest: *mut c_char,
    /// NUL-terminated.
    host: Vec<u8>,
    suffix: usize,
    /// The `X`s the call replaces.
    xs: usize,
}

impl Template {
    /// # Safety
    ///
    /// `template` is null or NUL-terminated.
    unsafe fn new(template: *mut c_char, suffixlen: c_int) -> Option<Template> {
        if template.is_null() {
            crate::errno::set(libc::EFAULT);
            return None;
        }
        // SAFETY: the caller's NUL-terminated template.
        let guest = unsafe { CStr::from_ptr(template) };
        let bytes = guest.to_bytes();
        let Some(suffix) = usize::try_from(suffixlen)
            .ok()
            .filter(|n| *n <= bytes.len())
        else {
            crate::errno::set(libc::EINVAL);
            return None;
        };
        let stem = &bytes[..bytes.len() - suffix];
        let xs = stem.iter().rev().take_while(|b| **b == b'X').count();
        let host = prefix::ns::to_host(guest)
            .into_owned()
            .into_bytes_with_nul();
        Some(Template {
            guest: template,
            host,
            suffix,
            xs,
        })
    }

    /// The name the host call made, written back into the caller's buffer and
    /// recorded as this process's file.
    fn finish(&mut self) {
        if crate::credentials::creates_as_another()
            && let Ok(made) = CStr::from_bytes_until_nul(&self.host)
        {
            crate::credentials::created(libc::AT_FDCWD, made);
        }
        let host_end = self.host.len() - 1 - self.suffix;
        let replaced = &self.host[host_end - self.xs..host_end];
        // SAFETY: the caller's NUL-terminated template, unchanged in length.
        let guest_end = unsafe { libc::strlen(self.guest) } - self.suffix;
        // SAFETY: `xs` bytes before the suffix, within the caller's buffer.
        unsafe {
            std::ptr::copy_nonoverlapping(
                replaced.as_ptr().cast::<c_char>(),
                self.guest.add(guest_end - self.xs),
                self.xs,
            )
        };
    }
}

/// `int mkpath_np(const char *path, mode_t omode)`
///
/// # Safety
///
/// `path` is a NUL-terminated string.
pub unsafe extern "C" fn mkpath_np(path: *const c_char, omode: libc::mode_t) -> c_int {
    // SAFETY: the caller's.
    unsafe { mkpathat_np(crate::stat::DARWIN_AT_FDCWD, path, omode) }
}

/// `int mkpathat_np(int dfd, const char *path, mode_t omode)`
///
/// `mkdir -p`: the answer is a Darwin errno, not -1, and `errno` is left as
/// it was.
///
/// # Safety
///
/// `path` is a NUL-terminated string and `dfd` a directory descriptor or
/// Darwin's `AT_FDCWD`.
pub unsafe extern "C" fn mkpathat_np(
    dfd: c_int,
    path: *const c_char,
    omode: libc::mode_t,
) -> c_int {
    if path.is_null() {
        return crate::errno::from_host(libc::EFAULT);
    }
    let saved = crate::errno::get();
    // SAFETY: non-null, and NUL-terminated by contract.
    let path = unsafe { CStr::from_ptr(path) }.to_bytes();
    let rc = match make_path(dfd, path, omode) {
        Ok(()) => 0,
        Err(host) => crate::errno::from_host(host),
    };
    crate::errno::set(saved);
    rc
}

/// Apple's `_mkpath`: create the missing ancestors of `path` with `0777`
/// (widened to `u+wx` when the umask denies them, as POSIX's `mkdir -p` does),
/// then `path` itself with `omode`. Failures are host errnos.
fn make_path(dfd: c_int, path: &[u8], omode: libc::mode_t) -> Result<(), c_int> {
    const ANCESTOR_MODE: libc::mode_t = libc::S_IRWXU | libc::S_IRWXG | libc::S_IRWXO;
    const USER_WX: libc::mode_t = libc::S_IWUSR | libc::S_IXUSR;

    let mkdir = |path: &[u8], mode| {
        let path = CString::new(path).expect("a prefix of a C string");
        // SAFETY: a NUL-terminated path and the caller's descriptor.
        match unsafe { mkdirat(dfd, path.as_ptr(), mode) } {
            0 => Ok(()),
            _ => Err(crate::errno::get()),
        }
    };
    let mode_of = |path: &[u8]| {
        let path = CString::new(path).expect("a prefix of a C string");
        let mut st = crate::stat::Stat::default();
        // SAFETY: a NUL-terminated path, the caller's descriptor, a local stat.
        let rc = unsafe { crate::stat::fstatat(dfd, path.as_ptr(), &mut st, 0) };
        (rc == 0).then_some(libc::mode_t::from(st.mode))
    };
    let is_dir = |path: &[u8]| mode_of(path).map(|m| m & libc::S_IFMT == libc::S_IFDIR);
    let chmod = |path: &[u8], mode| {
        let path = CString::new(path).expect("a prefix of a C string");
        // SAFETY: a NUL-terminated path and the caller's descriptor.
        unsafe { fchmodat(dfd, path.as_ptr(), mode, 0) == 0 }
    };

    match mkdir(path, omode) {
        Ok(()) => return Ok(()),
        Err(libc::ENOENT) => {}
        Err(libc::EEXIST) => {
            return Err(match is_dir(path) {
                Some(true) => libc::EEXIST,
                Some(false) => libc::ENOTDIR,
                None => libc::EIO,
            });
        }
        Err(libc::EISDIR) => return Err(libc::EEXIST),
        Err(e) => return Err(e),
    }

    // Trailing "/." and "/" name the same directory but would make the walk
    // below try to create it twice.
    let mut end = path.len();
    loop {
        let before = end;
        if end > 2 && path[end - 1] == b'.' && path[end - 2] == b'/' {
            end -= 2;
        }
        if end > 1 && path[end - 1] == b'/' {
            end -= 1;
        }
        if end == before {
            break;
        }
    }
    let path = &path[..end];
    if mkdir(path, omode).is_ok() {
        return Ok(());
    }

    // Walk up to the deepest ancestor that exists or can be made...
    let mut cuts = Vec::new();
    let mut chmod_mode = None;
    loop {
        let here = cuts.last().map_or(path, |&cut| &path[..cut]);
        let Some(cut) = here.iter().rposition(|&b| b == b'/') else {
            return Err(libc::ENOENT);
        };
        cuts.push(cut);
        let here = &path[..cut];
        match mkdir(here, ANCESTOR_MODE) {
            Ok(()) => {
                let mode = mode_of(here).ok_or(libc::ENOENT)?;
                if mode & USER_WX != USER_WX {
                    let widened = mode | USER_WX;
                    if !chmod(here, widened) {
                        return Err(libc::ENOENT);
                    }
                    chmod_mode = Some(widened);
                }
                break;
            }
            // Another process made it first.
            Err(libc::EEXIST) if is_dir(here) == Some(true) => break,
            Err(libc::EEXIST) => return Err(libc::ENOTDIR),
            Err(libc::ENOENT) => {}
            Err(e) => return Err(e),
        }
    }
    // ...then back down, making each one below it.
    cuts.pop();
    for &cut in cuts.iter().rev() {
        let here = &path[..cut];
        match mkdir(here, ANCESTOR_MODE) {
            Ok(()) => {}
            // A "." or ".." component.
            Err(libc::EEXIST) => continue,
            Err(e) => return Err(e),
        }
        if let Some(mode) = chmod_mode
            && !chmod(here, mode)
        {
            return Err(libc::ENOENT);
        }
    }
    match mkdir(path, omode) {
        Err(libc::EEXIST) if is_dir(path) == Some(false) => Err(libc::ENOTDIR),
        result => result,
    }
}

/// `FSIOC_SYNC_VOLUME`, `_IOW('A', 1, uint32_t)`.
const FSIOC_SYNC_VOLUME: u64 = 0x8004_4101;
/// `FSOPT_NOFOLLOW`.
const FSOPT_NOFOLLOW: u32 = 0x1;

/// `int fsctl(const char *path, unsigned long request, void *data,
/// unsigned int options)`
///
/// An `ioctl` on the volume holding `path`. Only the volume-independent
/// request, syncing it, is answered; the rest are each file system's own
/// (APFS snapshots, HFS allocation hints), and a host file system has none of
/// them, so they fail as a Darwin file system without the request fails.
///
/// # Safety
///
/// `path` is a NUL-terminated string, and `data` is what `request` says.
pub unsafe extern "C" fn fsctl(
    path: *const c_char,
    request: u64,
    data: *mut c_void,
    options: u32,
) -> c_int {
    if path.is_null() {
        crate::errno::set(libc::EFAULT);
        return -1;
    }
    let found = with_fallback(path, |path| {
        let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: a host path and a `stat` to fill.
        let rc = unsafe {
            match options & FSOPT_NOFOLLOW {
                0 => libc::stat(path, st.as_mut_ptr()),
                _ => libc::lstat(path, st.as_mut_ptr()),
            }
        };
        (rc, rc == 0)
    });
    if found != 0 {
        return -1;
    }
    // SAFETY: the caller's.
    unsafe { volume_request(request, data) }
}

/// `int ffsctl(int fd, unsigned long request, void *data, unsigned int options)`
///
/// [`fsctl`] on the volume holding an open descriptor.
///
/// # Safety
///
/// `data` is what `request` says.
pub unsafe extern "C" fn ffsctl(
    fd: c_int,
    request: u64,
    data: *mut c_void,
    _options: u32,
) -> c_int {
    let mut st = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: a `stat` to fill, for the descriptor check alone.
    if unsafe { libc::fstat(fd, st.as_mut_ptr()) } != 0 {
        return -1;
    }
    // SAFETY: the caller's.
    unsafe { volume_request(request, data) }
}

/// Answer an `fsctl` request on a volume that exists.
///
/// # Safety
///
/// `data` is what `request` says.
unsafe fn volume_request(request: u64, data: *mut c_void) -> c_int {
    match request {
        FSIOC_SYNC_VOLUME => {
            // The argument is `FSCTL_SYNC_WAIT` and `FSCTL_SYNC_FULLSYNC`
            // flags, which Darwin copies in before looking at.
            if data.is_null() {
                crate::errno::set(libc::EFAULT);
                return -1;
            }
            // Every volume rather than the one: no portable call syncs a
            // single file system.
            // SAFETY: `sync` has no preconditions.
            unsafe { libc::sync() };
            0
        }
        _ => {
            crate::errno::set(libc::ENOTTY);
            -1
        }
    }
}

exports::exports! {
    functions in crate::library::SYSTEM_KERNEL {
        "chdir" => chdir,
        "fsctl" => fsctl,
        "ffsctl" => ffsctl,
        "unlink" => unlink,
        "unlinkat" => unlinkat,
        "rmdir" => rmdir,
        "mkdir" => mkdir,
        "mkdirat" => mkdirat,
        "mkfifo" => mkfifo,
        "mkfifoat" => mkfifoat,
        "mknod" => mknod,
        "mknodat" => mknodat,
        "chmod" => chmod,
        "fchmodat" => fchmodat,
        "chown" => chown,
        "lchown" => lchown,
        "fchown" => fchown,
        "fchownat" => fchownat,
        "fchflags" => fchflags,
        "undelete" => undelete,
        "truncate" => truncate,
        "lseek" => lseek,
        "link" => link,
        "linkat" => linkat,
        "clonefileat" => clonefileat,
        "clonefile" => clonefile,
        "renameatx_np" => renameatx_np,
        "renamex_np" => renamex_np,
        "rename" => rename,
        "renameat" => renameat,
        "symlink" => symlink,
        "symlinkat" => symlinkat,
    }
    functions in crate::library::SYSTEM_C {
        "getcwd" => getcwd,
        "remove" => remove,
        "chflags" => chflags,
        "removefile" => removefile,
        "lchflags" => lchflags,
        "mkstemp" => mkstemp,
        "mkstemps" => mkstemps,
        "lchmod" => lchmod,
        #[cfg(target_os = "macos")]
        "catopen" => catopen,
        "ftok" => ftok,
        "getwd" => getwd,
        "mkdtemp" => mkdtemp,
        "mkdtempat_np" => mkdtempat_np,
        "mkpath_np" => mkpath_np,
        "mkpathat_np" => mkpathat_np,
        "_mktemp" => _mktemp,
        "mktemp" => _mktemp,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use libc::os::fd::AsRawFd;
    use libc::os::fs::PermissionsExt;

    fn scratch(name: &str) -> std::path::PathBuf {
        let path =
            std::env::temp_dir().join(format!("rosemary-removefile-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        path
    }

    fn c_path(path: &std::path::Path) -> std::ffi::CString {
        std::ffi::CString::new(path.as_os_str().as_encoded_bytes()).unwrap()
    }

    #[test]
    fn removefile_folds_only_a_basename_under_the_pinned_parent() {
        let root = Scratch::new("remove-fold");
        std::fs::create_dir(root.0.join("before")).unwrap();
        std::fs::write(root.0.join("before/Mixed"), b"original").unwrap();
        let (parent, leaf) = remove_parent(root.c_path("before/mixed").as_bytes()).unwrap();
        let leaf = resolve_leaf_at(parent.0, leaf);
        assert!(!leaf.as_bytes().contains(&b'/'));
        std::fs::rename(root.0.join("before"), root.0.join("after")).unwrap();
        std::fs::create_dir(root.0.join("before")).unwrap();
        std::fs::write(root.0.join("before/Mixed"), b"replacement").unwrap();
        assert_eq!(remove_entry_at(parent.0, &leaf, false, false, None), 0);
        assert!(!root.0.join("after/Mixed").exists());
        assert!(root.0.join("before/Mixed").exists());
    }

    #[test]
    fn removefile_does_not_guess_between_case_variants() {
        let root = Scratch::new("remove-ambiguous");
        std::fs::write(root.0.join("Mixed"), b"one").unwrap();
        if root.0.join("MIXED").exists() {
            return; // Case-insensitive volume.
        }
        std::fs::write(root.0.join("MIXED"), b"two").unwrap();
        let path = root.c_path("mixed");
        // SAFETY: NUL-terminated path and null state.
        assert_eq!(
            unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOENT);
        assert!(root.0.join("Mixed").exists() && root.0.join("MIXED").exists());
    }

    #[test]
    fn removefile_exact_match_needs_no_parent_read_permission() {
        let root = Scratch::new("remove-search");
        let path = root.c_path("file");
        std::fs::write(root.0.join("file"), b"x").unwrap();
        let permissions = |mode| std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(&root.0, permissions(0o300)).unwrap();
        // SAFETY: NUL-terminated path and null state.
        let rc = unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), 0) };
        std::fs::set_permissions(&root.0, permissions(0o700)).unwrap();
        assert_eq!(rc, 0);
        assert!(!root.0.join("file").exists());
    }

    #[test]
    fn removefile_bare_name_stays_pinned_across_chdir() {
        // Isolate the process-wide cwd change from parallel tests.
        const CHILD: &str = "ROSEMARY_REMOVEFILE_CWD_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", std::thread::current().name().unwrap()])
                .env(CHILD, "1")
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            return;
        }
        let root = Scratch::new("remove-cwd");
        let saved = std::env::current_dir().unwrap();
        std::fs::create_dir(root.0.join("other")).unwrap();
        std::fs::write(root.0.join("file"), b"old").unwrap();
        std::fs::write(root.0.join("other/file"), b"new").unwrap();
        std::env::set_current_dir(&root.0).unwrap();
        let (parent, leaf) = remove_parent(b"file").unwrap();
        std::env::set_current_dir("other").unwrap();
        let rc = remove_entry_at(parent.0, &leaf, false, false, None);
        std::env::set_current_dir(saved).unwrap();
        assert_eq!(rc, 0);
        assert!(!root.0.join("file").exists());
        assert!(root.0.join("other/file").exists());
    }

    #[test]
    fn removefile_refuses_a_directory_on_another_device_before_descent() {
        use std::os::unix::fs::MetadataExt;
        let root = Scratch::new("remove-device");
        std::fs::create_dir(root.0.join("child")).unwrap();
        std::fs::write(root.0.join("child/keep"), b"x").unwrap();
        let parent = root.open(".");
        // Model a different root volume without requiring mount privileges.
        let other = !(parent.metadata().unwrap().dev() as libc::dev_t);
        let rc = remove_entry_at(parent.as_raw_fd(), c"child", true, false, Some(other));
        assert_eq!(rc, -1);
        assert_eq!(crate::errno::get(), libc::EXDEV);
        assert!(root.0.join("child/keep").exists());
    }

    #[test]
    fn removefile_recursively_deletes_a_tree() {
        let root = scratch("tree");
        std::fs::create_dir_all(root.join("a/b")).unwrap();
        std::fs::write(root.join("a/one"), b"1").unwrap();
        std::fs::write(root.join("a/b/two"), b"2").unwrap();
        std::fs::write(root.join("top"), b"3").unwrap();
        let path = c_path(&root);
        // SAFETY: a NUL-terminated host path and a null state.
        let rc = unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), REMOVEFILE_RECURSIVE) };
        assert_eq!(rc, 0);
        assert!(!root.exists());
    }

    #[test]
    fn removefile_keep_parent_empties_the_directory() {
        let root = scratch("keep");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("child/file"), b"x").unwrap();
        let path = c_path(&root);
        let flags = REMOVEFILE_RECURSIVE | REMOVEFILE_KEEP_PARENT;
        // SAFETY: a NUL-terminated host path and a null state.
        assert_eq!(
            unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), flags) },
            0
        );
        assert!(root.is_dir());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 0);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn removefile_without_recursive_refuses_a_full_directory() {
        let root = scratch("full");
        std::fs::create_dir_all(root.join("child")).unwrap();
        std::fs::write(root.join("child/file"), b"x").unwrap();
        let path = c_path(&root);
        // SAFETY: a NUL-terminated host path and a null state.
        assert_eq!(
            unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOTEMPTY);
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn removefile_rejects_a_null_path() {
        // SAFETY: a null path, which is rejected before it is read.
        assert_eq!(
            unsafe { removefile(std::ptr::null(), std::ptr::null_mut(), 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EFAULT);
    }

    #[test]
    fn removefile_rejects_non_null_state_and_unsupported_or_unknown_flags() {
        let root = scratch("flags");
        std::fs::create_dir_all(&root).unwrap();
        let file = root.join("keep");
        std::fs::write(&file, b"ok").unwrap();
        let path = c_path(&file);
        let mut dummy = 0u8;
        // Non-null state must be refused with ENOTSUP without touching the file.
        assert_eq!(
            unsafe { removefile(path.as_ptr(), (&raw mut dummy).cast(), 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOTSUP);
        assert!(file.exists());
        // Known unsupported flags (e.g. 1-pass secure = 1<<4, cross-mount = 1<<7).
        for unsupported in [1u32 << 2, 1 << 3, 1 << 4, 1 << 5, 1 << 6, 1 << 7, 1 << 8] {
            assert_eq!(
                unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), unsupported) },
                -1
            );
            assert_eq!(crate::errno::get(), libc::ENOTSUP);
            assert!(file.exists());
        }
        // Unknown flag bits are rejected with EINVAL.
        assert_eq!(
            unsafe { removefile(path.as_ptr(), std::ptr::null_mut(), 1u32 << 31) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert!(file.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn removefile_unlinks_a_directory_symlink_without_touching_its_target() {
        let root = scratch("symlink");
        let target = root.join("target");
        let link = root.join("link");
        let nested_dir = root.join("tree");
        let nested_link = nested_dir.join("sublink");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("precious"), b"keep").unwrap();
        std::fs::create_dir_all(&nested_dir).unwrap();
        std::os::unix::fs::symlink(&target, &link).unwrap();
        std::os::unix::fs::symlink(&target, &nested_link).unwrap();

        // Even with a trailing slash and REMOVEFILE_RECURSIVE, only the link goes.
        let link_with_slash = CString::new(format!("{}/", link.display())).unwrap();
        assert_eq!(
            unsafe {
                removefile(
                    link_with_slash.as_ptr(),
                    std::ptr::null_mut(),
                    REMOVEFILE_RECURSIVE,
                )
            },
            0
        );
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert!(target.join("precious").exists());

        // Recursive deletion of a parent containing a directory symlink also spares target.
        let tree_path = c_path(&nested_dir);
        assert_eq!(
            unsafe {
                removefile(
                    tree_path.as_ptr(),
                    std::ptr::null_mut(),
                    REMOVEFILE_RECURSIVE,
                )
            },
            0
        );
        assert!(!nested_dir.exists());
        assert!(target.join("precious").exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    /// A file with no holes has its data at the start and its only hole, the
    /// implicit one, at the end - whichever way the host numbers the two.
    #[test]
    fn lseek_finds_holes_and_data_by_darwins_numbering() {
        let at = libc::os::fs::temp_dir().join(format!("rosemary-lseek-{}", std::process::id()));
        std::fs::write(&at, vec![1u8; 4096]).unwrap();
        let file = std::fs::File::open(&at).unwrap();
        let _ = std::fs::remove_file(&at);
        let fd = file.as_raw_fd();
        assert_eq!(lseek(fd, 0, whence::SEEK_HOLE), 4096);
        assert_eq!(lseek(fd, 0, whence::SEEK_DATA), 0);
        assert_eq!(lseek(fd, 0, 5), -1);
        assert_eq!(crate::errno::get(), libc::EINVAL);
    }

    #[test]
    fn fsctl_syncs_a_volume_and_refuses_what_the_file_system_would() {
        let mut flags = 0u32;
        let data = (&raw mut flags).cast();
        let tmp = c"/tmp";
        assert_eq!(
            unsafe { fsctl(tmp.as_ptr(), FSIOC_SYNC_VOLUME, data, 0) },
            0
        );

        assert_eq!(unsafe { fsctl(tmp.as_ptr(), 0xc008_6801, data, 0) }, -1);
        assert_eq!(crate::errno::get(), libc::ENOTTY);

        let missing = c"/nonexistent-rosemary-fsctl";
        assert_eq!(
            unsafe { fsctl(missing.as_ptr(), FSIOC_SYNC_VOLUME, data, 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOENT);
    }

    #[test]
    fn fchflags_refuses_an_open_file_and_a_closed_descriptor() {
        let file = libc::os::fs::open_directory("/").unwrap();
        assert_eq!(fchflags(file.as_raw_fd(), 0), -1);
        assert_eq!(crate::errno::get(), libc::ENOTSUP);
        assert_eq!(fchflags(-1, 0), -1);
        assert_eq!(crate::errno::get(), libc::EBADF);
    }

    #[test]
    fn ffsctl_refuses_a_file_system_request_and_a_closed_descriptor() {
        let file = libc::os::fs::open_directory("/").unwrap();
        let mut flags = 0u32;
        let data = (&raw mut flags).cast();
        assert_eq!(
            unsafe { ffsctl(file.as_raw_fd(), 0xc008_6801, data, 0) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOTTY);
        assert_eq!(unsafe { ffsctl(-1, FSIOC_SYNC_VOLUME, data, 0) }, -1);
        assert_eq!(crate::errno::get(), libc::EBADF);
    }

    /// A directory under the host's temporary directory, removed on drop so
    /// a failed assertion does not leave it for the next run.
    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(test: &str) -> Self {
            let dir =
                libc::os::fs::temp_dir().join(format!("rosemary-fs-{test}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("a temporary directory");
            Self(dir)
        }

        fn c_path(&self, name: &str) -> CString {
            let path = self.0.join(name);
            CString::new(libc::os::fs::slashed(path.to_str().expect("UTF-8"))).expect("no NUL")
        }

        /// A read-only descriptor for `name`, closed on drop.
        fn open(&self, name: &str) -> std::fs::File {
            let path = self.0.join(name);
            match path.is_dir() {
                true => libc::os::fs::open_directory(path),
                false => std::fs::File::open(path),
            }
            .expect("an openable path")
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    #[cfg_attr(windows, ignore = "files keep one permission bit")]
    fn mkpath_np_makes_every_missing_ancestor() {
        let scratch = Scratch::new("mkpath-ancestors");
        let path = scratch.c_path("a/b/c/./");
        assert_eq!(unsafe { mkpath_np(path.as_ptr(), 0o700) }, 0);
        let made = scratch.0.join("a/b/c");
        assert!(made.is_dir());
        assert_eq!(
            libc::os::fs::metadata(&made).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    #[test]
    fn mkpath_np_answers_errno_and_leaves_errno_alone() {
        let scratch = Scratch::new("mkpath-errors");
        std::fs::write(scratch.0.join("file"), b"").unwrap();
        crate::errno::set(libc::EINTR);
        let dir = scratch.c_path("");
        assert_eq!(
            unsafe { mkpath_np(dir.as_ptr(), 0o755) },
            crate::errno::from_host(libc::EEXIST)
        );
        let file = scratch.c_path("file");
        assert_eq!(
            unsafe { mkpath_np(file.as_ptr(), 0o755) },
            crate::errno::from_host(libc::ENOTDIR)
        );
        let under = scratch.c_path("file/x/y");
        assert_eq!(
            unsafe { mkpath_np(under.as_ptr(), 0o755) },
            crate::errno::from_host(libc::ENOTDIR)
        );
        assert_eq!(crate::errno::get(), libc::EINTR);
    }

    #[test]
    fn mkdirat_translates_darwin_at_fdcwd() {
        let scratch = Scratch::new("mkdirat-cwd");
        let path = scratch.c_path("made");
        // SAFETY: a NUL-terminated path and Darwin's AT_FDCWD.
        let rc = unsafe { mkdirat(crate::stat::DARWIN_AT_FDCWD, path.as_ptr(), 0o755) };
        assert_eq!(rc, 0, "mkdirat: {}", std::io::Error::last_os_error());
        assert!(scratch.0.join("made").is_dir());
    }

    #[test]
    fn renameat_moves_a_file_named_against_darwin_at_fdcwd() {
        let scratch = Scratch::new("renameat-cwd");
        std::fs::write(scratch.0.join("from"), b"x").expect("a file");
        let (from, to) = (scratch.c_path("from"), scratch.c_path("to"));
        let here = crate::stat::DARWIN_AT_FDCWD;
        // SAFETY: two NUL-terminated paths and Darwin's AT_FDCWD.
        let rc = unsafe { renameat(here, from.as_ptr(), here, to.as_ptr()) };
        assert_eq!(rc, 0, "renameat: {}", std::io::Error::last_os_error());
        assert_eq!(std::fs::read(scratch.0.join("to")).unwrap(), b"x");
    }

    #[test]
    fn renameatx_np_excl_keeps_an_existing_target() {
        let scratch = Scratch::new("renameatx-excl");
        std::fs::write(scratch.0.join("from"), b"new").expect("a file");
        std::fs::write(scratch.0.join("to"), b"old").expect("a file");
        let (from, to) = (scratch.c_path("from"), scratch.c_path("to"));
        let here = crate::stat::DARWIN_AT_FDCWD;
        const RENAME_EXCL: u32 = 4;
        // SAFETY: two NUL-terminated paths and Darwin's AT_FDCWD.
        let rc = unsafe { renameatx_np(here, from.as_ptr(), here, to.as_ptr(), RENAME_EXCL) };
        if rc != 0 && crate::errno::get() == libc::ENOTSUP {
            // A host without an exclusive rename refuses it outright.
            return;
        }
        assert_eq!(rc, -1);
        assert_eq!(crate::errno::get(), libc::EEXIST);
        assert_eq!(std::fs::read(scratch.0.join("to")).unwrap(), b"old");
        std::fs::remove_file(scratch.0.join("to")).unwrap();
        // SAFETY: as above.
        let rc = unsafe { renameatx_np(here, from.as_ptr(), here, to.as_ptr(), RENAME_EXCL) };
        assert_eq!(rc, 0, "renameatx_np: {}", std::io::Error::last_os_error());
        assert_eq!(std::fs::read(scratch.0.join("to")).unwrap(), b"new");
    }

    #[test]
    fn renamex_np_is_renameatx_against_the_current_directory() {
        let scratch = Scratch::new("renamex-np");
        std::fs::write(scratch.0.join("from"), b"payload").expect("a file");
        let (from, to) = (scratch.c_path("from"), scratch.c_path("to"));
        // SAFETY: two NUL-terminated paths and no flags.
        let rc = unsafe { renamex_np(from.as_ptr(), to.as_ptr(), 0) };
        assert_eq!(rc, 0, "renamex_np: {}", std::io::Error::last_os_error());
        assert_eq!(std::fs::read(scratch.0.join("to")).unwrap(), b"payload");
        // An unknown flag is refused rather than ignored.
        let rc = unsafe { renamex_np(to.as_ptr(), from.as_ptr(), 1) };
        assert_eq!(rc, -1);
        assert_eq!(crate::errno::get(), libc::EINVAL);
    }

    #[test]
    fn linkat_follows_a_symlink_only_when_asked() {
        const DARWIN_AT_SYMLINK_FOLLOW: c_int = 0x40;
        let scratch = Scratch::new("linkat-follow");
        std::fs::write(scratch.0.join("file"), b"x").expect("a file");
        libc::os::fs::symlink("file", scratch.0.join("link")).expect("a symlink");
        let dir = scratch.open(".");
        let fd = dir.as_raw_fd();
        // SAFETY: a live directory descriptor and NUL-terminated relative paths.
        unsafe {
            assert_eq!(linkat(fd, c"link".as_ptr(), fd, c"same".as_ptr(), 0), 0);
            let flag = DARWIN_AT_SYMLINK_FOLLOW;
            assert_eq!(linkat(fd, c"link".as_ptr(), fd, c"hard".as_ptr(), flag), 0);
            assert_eq!(linkat(fd, c"link".as_ptr(), fd, c"bad".as_ptr(), 0x100), -1);
        }
        assert_eq!(crate::errno::get(), libc::EINVAL);
        let kind = |name| libc::os::fs::symlink_metadata(scratch.0.join(name)).unwrap();
        assert!(kind("same").file_type().is_symlink());
        assert!(kind("hard").file_type().is_file());
    }

    #[test]
    fn symlinkat_and_readlinkat_resolve_against_their_descriptor() {
        let scratch = Scratch::new("symlinkat");
        let dir = scratch.open(".");
        let mut target = [0 as c_char; 16];
        // SAFETY: a live directory descriptor, NUL-terminated paths and a
        // buffer of the stated size.
        let read = unsafe {
            assert_eq!(
                symlinkat(c"there".as_ptr(), dir.as_raw_fd(), c"link".as_ptr()),
                0
            );
            crate::stat::readlinkat(
                dir.as_raw_fd(),
                c"link".as_ptr(),
                target.as_mut_ptr(),
                target.len(),
            )
        };
        assert_eq!(read, 5);
        assert_eq!(
            libc::os::fs::read_link(scratch.0.join("link")).unwrap(),
            Path::new("there")
        );
    }

    #[test]
    #[cfg_attr(windows, ignore = "files keep one permission bit")]
    fn fchmodat_translates_darwin_at_fdcwd_and_refuses_unknown_flags() {
        let scratch = Scratch::new("fchmodat");
        std::fs::write(scratch.0.join("file"), b"x").expect("a file");
        let path = scratch.c_path("file");
        let here = crate::stat::DARWIN_AT_FDCWD;
        // SAFETY: a NUL-terminated path and Darwin's AT_FDCWD.
        unsafe {
            assert_eq!(fchmodat(here, path.as_ptr(), 0o600, 0), 0);
            assert_eq!(fchmodat(here, path.as_ptr(), 0o644, 0x100), -1);
        }
        assert_eq!(crate::errno::get(), libc::EINVAL);
        let mode = libc::os::fs::metadata(scratch.0.join("file"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn mkdirat_resolves_a_relative_path_against_its_descriptor() {
        // SAFETY: takes no argument and cannot fail.
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("skipped: root searches a locked directory anyway");
            return;
        }
        let scratch = Scratch::new("mkdirat-relative");
        std::fs::create_dir_all(scratch.0.join("locked/inner")).expect("a directory");
        let dir = scratch.open("locked/inner");
        let locked = scratch.0.join("locked");
        // No search permission above `inner`: only a lookup that starts from
        // the descriptor, rather than from an absolute spelling of it, works.
        libc::os::fs::set_mode(&locked, 0o000).expect("a chmod");
        // SAFETY: a live directory descriptor and a NUL-terminated relative path.
        let rc = unsafe { mkdirat(dir.as_raw_fd(), c"child".as_ptr(), 0o755) };
        let error = std::io::Error::last_os_error();
        libc::os::fs::set_mode(&locked, 0o755).expect("a chmod");
        assert_eq!(rc, 0, "mkdirat: {error}");
        assert!(scratch.0.join("locked/inner/child").is_dir());
    }

    #[test]
    fn mkdirat_reports_a_bad_descriptor_as_the_host_does() {
        let scratch = Scratch::new("mkdirat-badfd");
        std::fs::write(scratch.0.join("file"), b"x").expect("a file");
        let file = scratch.open("file");
        crate::errno::set(0);
        // SAFETY: a NUL-terminated relative path; -5 is never a descriptor.
        assert_eq!(unsafe { mkdirat(-5, c"child".as_ptr(), 0o755) }, -1);
        assert_eq!(crate::errno::get(), libc::EBADF);
        // SAFETY: a live, non-directory descriptor and a NUL-terminated path.
        assert_eq!(
            unsafe { mkdirat(file.as_raw_fd(), c"child".as_ptr(), 0o755) },
            -1
        );
        assert_eq!(crate::errno::get(), libc::ENOTDIR);
        crate::errno::set(0);
    }

    const DARWIN_AT_REMOVEDIR: c_int = 0x0080;
    const DARWIN_AT_REMOVEDIR_DATALESS: c_int = 0x0100;

    #[test]
    fn unlinkat_translates_darwin_at_fdcwd_and_removedir() {
        let scratch = Scratch::new("unlinkat-cwd");
        std::fs::create_dir(scratch.0.join("dir")).expect("a directory");
        let path = scratch.c_path("dir");
        crate::errno::set(0);
        // SAFETY: a NUL-terminated path and Darwin's AT_FDCWD.
        unsafe {
            assert_eq!(unlinkat(crate::stat::DARWIN_AT_FDCWD, path.as_ptr(), 0), -1);
            assert_eq!(
                crate::errno::get(),
                libc::EPERM,
                "Darwin's answer for a directory"
            );
            let flag = DARWIN_AT_REMOVEDIR;
            assert_eq!(
                unlinkat(crate::stat::DARWIN_AT_FDCWD, path.as_ptr(), flag),
                0
            );
        }
        assert!(!scratch.0.join("dir").exists());
        crate::errno::set(0);
    }

    #[test]
    fn unlinkat_removes_relative_to_its_descriptor() {
        let scratch = Scratch::new("unlinkat-relative");
        std::fs::create_dir(scratch.0.join("dir")).expect("a directory");
        std::fs::write(scratch.0.join("file"), b"x").expect("a file");
        let dir = scratch.open(".");
        let fd = dir.as_raw_fd();
        // SAFETY: a live directory descriptor and NUL-terminated relative paths.
        unsafe {
            assert_eq!(unlinkat(fd, c"file".as_ptr(), 0), 0);
            assert_eq!(
                unlinkat(fd, c"dir".as_ptr(), DARWIN_AT_REMOVEDIR_DATALESS),
                0
            );
        }
        assert!(!scratch.0.join("file").exists());
        assert!(!scratch.0.join("dir").exists());
    }

    #[test]
    fn unlinkat_refuses_a_flag_it_cannot_honour() {
        let scratch = Scratch::new("unlinkat-flags");
        std::fs::write(scratch.0.join("file"), b"x").expect("a file");
        let dir = scratch.open(".");
        // Darwin's AT_SYMLINK_NOFOLLOW_ANY, which has no host equivalent.
        const DARWIN_AT_SYMLINK_NOFOLLOW_ANY: c_int = 0x0800;
        crate::errno::set(0);
        // SAFETY: a live directory descriptor and a NUL-terminated relative path.
        let rc = unsafe {
            unlinkat(
                dir.as_raw_fd(),
                c"file".as_ptr(),
                DARWIN_AT_SYMLINK_NOFOLLOW_ANY,
            )
        };
        assert_eq!(rc, -1);
        assert_eq!(crate::errno::get(), libc::EINVAL);
        assert!(scratch.0.join("file").exists());
        crate::errno::set(0);
    }

    /// The host error an escape from `RESOLVE_BENEATH` fails with.
    #[cfg(target_os = "linux")]
    const ESCAPED: c_int = libc::EXDEV;
    #[cfg(target_os = "freebsd")]
    const ESCAPED: c_int = libc::ENOTCAPABLE;

    #[test]
    #[cfg(any(target_os = "linux", target_os = "freebsd"))]
    fn unlinkat_resolve_beneath_removes_inside_and_refuses_an_escape() {
        let flag = crate::stat::beneath::SUPPORTED;
        let scratch = Scratch::new("unlinkat-beneath");
        std::fs::create_dir_all(scratch.0.join("root/sub/dir")).expect("a directory");
        std::fs::write(scratch.0.join("root/sub/file"), b"x").expect("a file");
        std::fs::write(scratch.0.join("outside"), b"x").expect("a file");
        libc::os::fs::symlink("..", scratch.0.join("root/up")).expect("a symlink");
        let root = scratch.open("root");
        let fd = root.as_raw_fd();
        // SAFETY: a live directory descriptor and NUL-terminated relative paths.
        unsafe {
            assert_eq!(unlinkat(fd, c"sub/file".as_ptr(), flag), 0);
            assert_eq!(
                unlinkat(fd, c"sub/dir/".as_ptr(), flag | DARWIN_AT_REMOVEDIR),
                0
            );
            for escape in [c"../outside", c"up/outside", c"sub/../..", c"/tmp/x"] {
                crate::errno::set(0);
                assert_eq!(unlinkat(fd, escape.as_ptr(), flag), -1, "{escape:?}");
                assert_eq!(crate::errno::get(), ESCAPED, "{escape:?}");
            }
            // The symlink itself is inside, and removing it does not follow it.
            assert_eq!(unlinkat(fd, c"up".as_ptr(), flag), 0);
        }
        assert!(!scratch.0.join("root/sub/file").exists());
        assert!(!scratch.0.join("root/sub/dir").exists());
        assert!(scratch.0.join("outside").exists());
        assert!(!scratch.0.join("root/up").exists());
        crate::errno::set(0);
    }

    #[test]
    fn mktemp_names_a_free_file_without_creating_it() {
        let scratch = Scratch::new("mktemp-free");
        let template = scratch.c_path("name.XXXXXX");
        let mut buffer = template.into_bytes_with_nul();
        let path = buffer.as_mut_ptr().cast::<c_char>();
        // SAFETY: a writable NUL-terminated template.
        assert_eq!(unsafe { _mktemp(path) }, path);
        // SAFETY: rewritten in place, still NUL-terminated.
        let made = unsafe { CStr::from_ptr(path) }.to_str().unwrap();
        let name = made.rsplit('/').next().unwrap();
        assert_eq!(name.len(), "name.XXXXXX".len());
        assert!(name[5..].bytes().all(|b| TEMP_PADCHAR.contains(&b)));
        assert!(!Path::new(made).exists());
    }

    #[test]
    fn mkstemp_keeps_the_callers_spelling_of_the_directory() {
        let scratch = Scratch::new("mkstemp-spelling");
        // A doubled slash, which the host spelling does not keep.
        let template = CString::new(format!("{}//name_XXXXXX", scratch.0.display())).unwrap();
        let spelled = template.to_str().unwrap().to_owned();
        let mut buffer = template.into_bytes_with_nul();
        let path = buffer.as_mut_ptr().cast::<c_char>();
        // SAFETY: a writable NUL-terminated template.
        let fd = unsafe { mkstemp(path) };
        assert!(fd >= 0, "errno {}", crate::errno::get());
        // SAFETY: a descriptor just opened.
        unsafe { libc::close(fd) };
        // SAFETY: rewritten in place, still NUL-terminated.
        let made = unsafe { CStr::from_ptr(path) }.to_str().unwrap();
        assert_eq!(made.len(), spelled.len());
        assert!(made.starts_with(&spelled[..spelled.len() - 6]));
        assert!(!made.ends_with("XXXXXX"));
        assert!(Path::new(made).exists());
    }

    #[test]
    fn mkstemps_keeps_the_suffix() {
        let scratch = Scratch::new("mkstemps-suffix");
        let mut buffer = scratch.c_path("name_XXXXXX.tcl").into_bytes_with_nul();
        let path = buffer.as_mut_ptr().cast::<c_char>();
        // SAFETY: a writable NUL-terminated template.
        let fd = unsafe { mkstemps(path, 4) };
        assert!(fd >= 0, "errno {}", crate::errno::get());
        // SAFETY: a descriptor just opened.
        unsafe { libc::close(fd) };
        // SAFETY: rewritten in place, still NUL-terminated.
        let made = unsafe { CStr::from_ptr(path) }.to_str().unwrap();
        let name = made.rsplit('/').next().unwrap();
        assert!(
            name.starts_with("name_") && name.ends_with(".tcl"),
            "{name}"
        );
        assert!(!name.contains("XXXXXX"));
        assert!(Path::new(made).exists());
        // SAFETY: as above.
        assert_eq!(unsafe { mkstemps(path, 100) }, -1);
        assert_eq!(crate::errno::get(), libc::EINVAL);
        crate::errno::set(0);
    }

    #[test]
    fn mktemp_steps_past_taken_names_and_reports_exhaustion() {
        let scratch = Scratch::new("mktemp-taken");
        // One `X` spells 62 names; with all but one taken, the free one is found.
        for &c in &TEMP_PADCHAR[1..] {
            std::fs::write(scratch.0.join(format!("f{}", c as char)), b"").unwrap();
        }
        let mut buffer = scratch.c_path("fX").into_bytes_with_nul();
        let path = buffer.as_mut_ptr().cast::<c_char>();
        // SAFETY: a writable NUL-terminated template.
        assert_eq!(unsafe { _mktemp(path) }, path);
        // SAFETY: rewritten in place, still NUL-terminated.
        assert!(unsafe { CStr::from_ptr(path) }.to_bytes().ends_with(b"/f0"));

        std::fs::write(scratch.0.join("f0"), b"").unwrap();
        let mut buffer = scratch.c_path("fX").into_bytes_with_nul();
        // SAFETY: as above.
        assert!(unsafe { _mktemp(buffer.as_mut_ptr().cast()) }.is_null());
        assert_eq!(crate::errno::get(), libc::EEXIST);
        crate::errno::set(0);
    }
}
