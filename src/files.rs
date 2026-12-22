#![allow(
    non_snake_case,
    non_camel_case_types,
    unpredictable_function_pointer_comparisons
)]
// Port of src/files.c from GNU nano.
// C original: Copyright (C) 1999-2011, 2013-2026 Free Software Foundation, Inc.
//             Copyright (C) 2015-2022, 2025 Benno Schulenberg

use crate::definitions::*;
use crate::global::{state, state_mut, with_state, with_state_mut};
#[allow(unused_imports)] // some of these are used only under feature gates
use crate::{ISSET, SET, TOGGLE, UNSET};
#[cfg(feature = "operatingdir")]
use std::cell::RefCell;
use std::fs::File;
#[cfg(not(unix))]
use std::fs::OpenOptions;
use std::io::{self, BufRead, Read, Write};
#[cfg(not(feature = "tiny"))]
use std::io::{Seek, SeekFrom};
use std::path::{Path, PathBuf};

// Re-export stubs for winio/text/search/nano functions referenced here.
// These will be replaced by real implementations when those modules are ported.

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

const LOCKSIZE: usize = 1024;

// The operating directory is a security boundary, not just a pathname
// predicate.  Keep the directory open and resolve every user-controlled path
// through that handle.  cap-std implements beneath/no-escape resolution on
// Linux, macOS, FreeBSD, and Windows, including safe fallback walking when the
// newest native primitive is unavailable.
#[cfg(feature = "operatingdir")]
struct OperatingRoot {
    display_path: PathBuf,
    dir: cap_std::fs::Dir,
}

#[cfg(feature = "operatingdir")]
thread_local! {
    static OPERATING_ROOT: RefCell<Option<OperatingRoot>> = const { RefCell::new(None) };
}

#[cfg(feature = "operatingdir")]
fn relative_to_root(root: &OperatingRoot, path: &Path) -> io::Result<PathBuf> {
    if path.is_absolute() {
        path.strip_prefix(&root.display_path)
            .map(|relative| {
                if relative.as_os_str().is_empty() {
                    PathBuf::from(".")
                } else {
                    relative.to_path_buf()
                }
            })
            .map_err(|_| {
                io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "path is outside the operating directory",
                )
            })
    } else {
        Ok(path.to_path_buf())
    }
}

#[cfg(feature = "operatingdir")]
fn with_operating_root<T>(
    path: &Path,
    operation: impl FnOnce(&OperatingRoot, &Path) -> io::Result<T>,
) -> Option<io::Result<T>> {
    OPERATING_ROOT.with(|slot| {
        let root = slot.borrow();
        root.as_ref().map(|root| {
            let relative = relative_to_root(root, path)?;
            operation(root, &relative)
        })
    })
}

fn operating_root_required_but_unavailable() -> bool {
    #[cfg(feature = "operatingdir")]
    {
        state().operating_dir.is_some() && OPERATING_ROOT.with(|slot| slot.borrow().is_none())
    }
    #[cfg(not(feature = "operatingdir"))]
    {
        false
    }
}

fn operating_root_is_active() -> bool {
    #[cfg(feature = "operatingdir")]
    {
        OPERATING_ROOT.with(|slot| slot.borrow().is_some())
    }
    #[cfg(not(feature = "operatingdir"))]
    {
        false
    }
}

#[derive(Clone, Copy, Default)]
struct PathOpenOptions {
    read: bool,
    write: bool,
    append: bool,
    truncate: bool,
    create: bool,
    create_new: bool,
    nofollow: bool,
    mode: u32,
}

fn open_path_with(path: &Path, options: PathOpenOptions) -> io::Result<File> {
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| {
        let mut cap_options = cap_std::fs::OpenOptions::new();
        cap_options
            .read(options.read)
            .write(options.write)
            .append(options.append)
            .truncate(options.truncate)
            .create(options.create)
            .create_new(options.create_new);
        #[cfg(unix)]
        {
            use cap_std::fs::OpenOptionsExt;
            cap_options.mode(options.mode);
            if options.nofollow {
                cap_options.custom_flags(libc::O_NOFOLLOW);
            }
        }
        root.dir
            .open_with(relative, &cap_options)
            .map(cap_std::fs::File::into_std)
    }) {
        return result;
    }

    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }

    #[cfg(unix)]
    return open_interruptibly(path, &options);
    #[cfg(not(unix))]
    OpenOptions::new()
        .read(options.read)
        .write(options.write)
        .append(options.append)
        .truncate(options.truncate)
        .create(options.create)
        .create_new(options.create_new)
        .open(path)
}

/// Open a file without std, which restarts an open() that a signal interrupts:
/// then ^C would not get nano out of waiting for the other end of a FIFO.
#[cfg(unix)]
fn open_interruptibly(path: &Path, options: &PathOpenOptions) -> io::Result<File> {
    use std::os::unix::ffi::OsStrExt;
    use std::os::unix::io::FromRawFd;

    let name = std::ffi::CString::new(path.as_os_str().as_bytes())?;
    let writing = options.write || options.append;
    let mut flags = libc::O_CLOEXEC;
    flags |= match (options.read, writing) {
        (true, true) => libc::O_RDWR,
        (false, true) => libc::O_WRONLY,
        _ => libc::O_RDONLY,
    };
    for (wanted, flag) in [
        (options.append, libc::O_APPEND),
        (options.truncate, libc::O_TRUNC),
        (options.create, libc::O_CREAT),
        (options.create_new, libc::O_CREAT | libc::O_EXCL),
        (options.nofollow, libc::O_NOFOLLOW),
    ] {
        if wanted {
            flags |= flag;
        }
    }

    loop {
        let descriptor = unsafe { libc::open(name.as_ptr(), flags, options.mode as libc::c_uint) };
        if descriptor >= 0 {
            return Ok(unsafe { File::from_raw_fd(descriptor) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted
            || crate::nano::CONTROL_C_WAS_PRESSED.load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(error);
        }
    }
}

fn open_path(path: &Path) -> io::Result<File> {
    open_path_with(
        path,
        PathOpenOptions {
            read: true,
            ..PathOpenOptions::default()
        },
    )
}

fn path_exists_nofollow(path: &Path) -> io::Result<bool> {
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| {
        match root.dir.symlink_metadata(relative) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }) {
        return result;
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

fn remove_path(path: &Path) -> io::Result<()> {
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| root.dir.remove_file(relative))
    {
        return result;
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    std::fs::remove_file(path)
}

fn rename_path(from: &Path, to: &Path, source: &File) -> io::Result<()> {
    let _ = source;
    #[cfg(feature = "operatingdir")]
    {
        let result = OPERATING_ROOT.with(|slot| {
            let root = slot.borrow();
            root.as_ref().map(|root| {
                let _from = relative_to_root(root, from)?;
                let to = relative_to_root(root, to)?;
                #[cfg(windows)]
                {
                    replace_capability_file_on_windows(root, source, &to)
                }
                #[cfg(not(windows))]
                {
                    let _ = source;
                    root.dir.rename(_from, &root.dir, to)
                }
            })
        });
        if let Some(result) = result {
            return result;
        }
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    std::fs::rename(from, to)
}

/// Atomically install an already-open staging file on Windows.
///
/// The destination's parent is opened beneath the capability root and the
/// staging file is renamed *by handle* into that directory handle, so no
/// pathname is walked after the capability check (see
/// `rename_into_directory_on_windows`).
#[cfg(all(windows, feature = "operatingdir"))]
fn replace_capability_file_on_windows(
    root: &OperatingRoot,
    source: &File,
    destination: &Path,
) -> io::Result<()> {
    let basename = destination.file_name().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "replacement destination has no file name",
        )
    })?;
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let parent = root.dir.open_dir(parent)?;
    rename_into_directory_on_windows(source, &parent, basename)
}

/// Rename the open file `source` to `basename` inside the open directory
/// `parent`, replacing an existing entry of that name.
///
/// `NtSetInformationFile(FileRenameInformation)` with `RootDirectory` set to
/// the parent handle resolves the bare new name relative to that handle, so
/// a junction planted in an ancestor after `parent` was opened cannot
/// redirect the install outside the operating directory, and the file moved
/// is the open staging file itself, whatever sits at its old name by now.
/// (`SetFileInformationByHandle(FileRenameInfo)` rejects a non-NULL
/// `RootDirectory` with ERROR_INVALID_PARAMETER, hence the native call.)
#[cfg(all(windows, feature = "operatingdir"))]
fn rename_into_directory_on_windows(
    source: &File,
    parent: &cap_std::fs::Dir,
    basename: &std::ffi::OsStr,
) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Wdk::Storage::FileSystem::{
        FILE_RENAME_INFORMATION, FileRenameInformation, NtSetInformationFile,
    };
    use windows::Win32::Foundation::{HANDLE, RtlNtStatusToDosError};
    use windows::Win32::System::IO::IO_STATUS_BLOCK;

    let name: Vec<u16> = basename.encode_wide().collect();
    if name.is_empty()
        || name
            .iter()
            .any(|&unit| unit == u16::from(b'\\') || unit == u16::from(b'/'))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "replacement name must be a single path component",
        ));
    }
    let name_bytes = std::mem::size_of_val(name.as_slice());
    let length = std::mem::offset_of!(FILE_RENAME_INFORMATION, FileName) + name_bytes;
    // u64 storage keeps the structure's HANDLE field aligned.
    let mut buffer = vec![0u64; length.div_ceil(std::mem::size_of::<u64>())];
    let info = buffer.as_mut_ptr().cast::<FILE_RENAME_INFORMATION>();
    unsafe {
        (*info).Anonymous.ReplaceIfExists = u8::from(true);
        (*info).RootDirectory = HANDLE(parent.as_raw_handle());
        (*info).FileNameLength = u32::try_from(name_bytes).map_err(io::Error::other)?;
        std::ptr::copy_nonoverlapping(
            name.as_ptr(),
            std::ptr::addr_of_mut!((*info).FileName).cast::<u16>(),
            name.len(),
        );
    }

    let mut status_block = IO_STATUS_BLOCK::default();
    let status = unsafe {
        NtSetInformationFile(
            HANDLE(source.as_raw_handle()),
            &mut status_block,
            buffer.as_ptr().cast(),
            u32::try_from(length).map_err(io::Error::other)?,
            FileRenameInformation,
        )
    };
    if status.0 >= 0 {
        Ok(())
    } else {
        let code = unsafe { RtlNtStatusToDosError(status) };
        Err(io::Error::from_raw_os_error(code as i32))
    }
}

/// Resolve an open handle to its final `\\?\`-prefixed pathname.
#[cfg(all(windows, feature = "operatingdir"))]
fn final_path_from_handle(file: &File) -> io::Result<PathBuf> {
    use std::os::windows::ffi::OsStringExt;
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{FILE_NAME_NORMALIZED, GetFinalPathNameByHandleW};

    let mut buffer = vec![0u16; 512];
    loop {
        let length = unsafe {
            GetFinalPathNameByHandleW(
                HANDLE(file.as_raw_handle()),
                &mut buffer,
                FILE_NAME_NORMALIZED,
            )
        } as usize;
        if length == 0 {
            return Err(io::Error::last_os_error());
        }
        if length <= buffer.len() {
            return Ok(PathBuf::from(std::ffi::OsString::from_wide(
                &buffer[..length],
            )));
        }
        buffer.resize(length, 0);
    }
}

fn sync_parent_of(path: &Path) -> io::Result<()> {
    let parent = usable_parent(path);
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(parent, |root, relative| {
        root.dir.open_dir(relative)?.into_std_file().sync_all()
    }) {
        return result;
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    File::open(parent)?.sync_all()
}

/// Return whether the actual resolved object is a directory without allowing
/// resolution to leave the retained operating-directory capability.
pub(crate) fn confined_is_dir(path: impl AsRef<Path>) -> io::Result<bool> {
    let path = path.as_ref();
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| {
        root.dir
            .metadata(relative)
            .map(|metadata| metadata.is_dir())
    }) {
        return result;
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    std::fs::metadata(path).map(|metadata| metadata.is_dir())
}

#[derive(Clone, Copy)]
struct PathInfo {
    is_dir: bool,
    is_special: bool,
    is_fifo: bool,
    mode: u32,
}

fn path_info(path: &Path) -> io::Result<PathInfo> {
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| {
        let metadata = root.dir.metadata(relative)?;
        #[cfg(unix)]
        {
            use cap_std::fs::{FileTypeExt as _, MetadataExt as _};
            let file_type = metadata.file_type();
            return Ok(PathInfo {
                is_dir: metadata.is_dir(),
                is_special: file_type.is_char_device() || file_type.is_block_device(),
                is_fifo: file_type.is_fifo(),
                mode: metadata.mode(),
            });
        }
        #[cfg(not(unix))]
        {
            return Ok(PathInfo {
                is_dir: metadata.is_dir(),
                is_special: false,
                is_fifo: false,
                mode: 0,
            });
        }
    }) {
        return result;
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }

    let metadata = std::fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::{FileTypeExt as _, PermissionsExt as _};
        let file_type = metadata.file_type();
        Ok(PathInfo {
            is_dir: metadata.is_dir(),
            is_special: file_type.is_char_device() || file_type.is_block_device(),
            is_fifo: file_type.is_fifo(),
            mode: metadata.permissions().mode(),
        })
    }
    #[cfg(not(unix))]
    {
        Ok(PathInfo {
            is_dir: metadata.is_dir(),
            is_special: false,
            is_fifo: false,
            mode: 0,
        })
    }
}

/// Read directory entry names through the retained capability.  Names alone
/// are returned so callers cannot accidentally regain an ambient path handle.
pub(crate) fn confined_read_dir(path: impl AsRef<Path>) -> io::Result<Vec<std::ffi::OsString>> {
    let path = path.as_ref();
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| {
        root.dir
            .read_dir(relative)?
            .map(|entry| entry.map(|entry| entry.file_name()))
            .collect()
    }) {
        return result;
    }
    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    std::fs::read_dir(path)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect()
}

// ---------------------------------------------------------------------------
// Stub calls to other modules (forward declarations)
// ---------------------------------------------------------------------------

// ---- Delegating wrappers: call the real implementations ----

#[inline]
fn statusline(level: MessageType, msg: &str) {
    crate::winio::statusline(level, msg);
}
#[inline]
fn statusbar(msg: &str) {
    crate::winio::statusbar(msg);
}
#[inline]
fn titlebar(extra: Option<&str>) {
    crate::winio::titlebar(extra);
}
fn blank_bottombars() {
    crate::winio::blank_bottombars();
}
fn wipe_statusbar() {
    crate::winio::wipe_statusbar();
}
/// C: beep() — ncurses; ring the terminal bell.
#[inline]
fn beep() {
    crate::winio::beep()
}
/// C: napms(ms) — ncurses; lets flash messages linger to be read.
#[inline]
fn napms(ms: i32) {
    crate::winio::napms(ms.max(0) as u64)
}

fn usable_parent(path: &Path) -> &Path {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    }
}

static STAGING_SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

struct CapabilityTempFile {
    relative_path: PathBuf,
    file: Option<File>,
    installed: bool,
}

impl CapabilityTempFile {
    fn as_file(&self) -> &File {
        self.file.as_ref().expect("capability temp file is open")
    }

    fn as_file_mut(&mut self) -> &mut File {
        self.file.as_mut().expect("capability temp file is open")
    }

    fn persist(mut self, destination: &Path) -> io::Result<File> {
        rename_path(&self.relative_path, destination, self.as_file())?;
        self.installed = true;
        Ok(self.file.take().expect("capability temp file is open"))
    }
}

impl Drop for CapabilityTempFile {
    fn drop(&mut self) {
        if self.installed {
            return;
        }
        #[cfg(feature = "operatingdir")]
        OPERATING_ROOT.with(|slot| {
            if let Some(root) = slot.borrow().as_ref() {
                let _ = root.dir.remove_file(&self.relative_path);
            }
        });
    }
}

enum StagingFile {
    Ambient(tempfile::NamedTempFile),
    Capability(CapabilityTempFile),
}

impl StagingFile {
    fn as_file(&self) -> &File {
        match self {
            Self::Ambient(file) => file.as_file(),
            Self::Capability(file) => file.as_file(),
        }
    }

    fn as_file_mut(&mut self) -> &mut File {
        match self {
            Self::Ambient(file) => file.as_file_mut(),
            Self::Capability(file) => file.as_file_mut(),
        }
    }

    fn persist(self, destination: &Path) -> io::Result<File> {
        match self {
            Self::Ambient(file) => file.persist(destination).map_err(|error| error.error),
            Self::Capability(file) => file.persist(destination),
        }
    }

    /// Replace the contents of the given file with those of the staging file.
    #[cfg(not(feature = "tiny"))]
    fn copy_into(&mut self, destination: &mut File) -> io::Result<()> {
        self.as_file_mut().seek(SeekFrom::Start(0))?;
        destination.set_len(0)?;
        destination.seek(SeekFrom::Start(0))?;
        io::copy(self.as_file_mut(), destination)?;
        destination.sync_all()
    }

    /// Do not remove the staging file, and tell where it is.
    #[cfg(not(feature = "tiny"))]
    fn keep(self) -> Option<PathBuf> {
        match self {
            Self::Ambient(file) => file.keep().ok().map(|(_, path)| path),
            Self::Capability(mut file) => {
                file.installed = true;
                Some(file.relative_path.clone())
            }
        }
    }
}

/// Create a file for composing the new contents of the given file: in the
/// directory for temporary files, or else next to it.
#[cfg(not(feature = "tiny"))]
fn create_composition_file(target: &Path) -> io::Result<StagingFile> {
    const PREFIX: &str = ".nano-prepend.";

    #[cfg(feature = "operatingdir")]
    let is_confined = with_state(|s| s.operating_dir.is_some());
    #[cfg(not(feature = "operatingdir"))]
    let is_confined = false;

    if !is_confined && let Ok(file) = tempfile::Builder::new().prefix(PREFIX).tempfile() {
        return Ok(StagingFile::Ambient(file));
    }
    create_staging_file(usable_parent(target), PREFIX)
}

fn create_staging_file(parent: &Path, prefix: &str) -> io::Result<StagingFile> {
    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(parent, |root, relative_parent| {
        use std::sync::atomic::Ordering;

        for _ in 0..128 {
            let sequence = STAGING_SEQUENCE.fetch_add(1, Ordering::Relaxed);
            let candidate = relative_parent.join(format!(
                "{}{}.{:016x}",
                prefix,
                std::process::id(),
                sequence,
            ));
            let mut options = cap_std::fs::OpenOptions::new();
            options.read(true).write(true).create_new(true);
            #[cfg(windows)]
            {
                use cap_std::fs::OpenOptionsExt;
                use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE};
                use windows::Win32::Storage::FileSystem::DELETE;

                options.access_mode(GENERIC_READ.0 | GENERIC_WRITE.0 | DELETE.0);
            }
            #[cfg(unix)]
            {
                use cap_std::fs::OpenOptionsExt;
                options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
            }
            match root.dir.open_with(&candidate, &options) {
                Ok(file) => {
                    return Ok(StagingFile::Capability(CapabilityTempFile {
                        relative_path: candidate,
                        file: Some(file.into_std()),
                        installed: false,
                    }));
                }
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "could not allocate a unique staging file",
        ))
    }) {
        return result;
    }

    if operating_root_required_but_unavailable() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating-directory capability is not initialized",
        ));
    }
    tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(parent)
        .map(StagingFile::Ambient)
}

fn last_path_separator(text: &str) -> Option<usize> {
    text.char_indices()
        .rev()
        .find(|(_, ch)| *ch == '/' || *ch == '\\')
        .map(|(idx, _)| idx)
}

fn path_join_display(base: &str, child: &str) -> String {
    Path::new(base).join(child).to_string_lossy().into_owned()
}

#[inline]
fn printable_path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

/// Expand a leading `~` without converting the path through UTF-8.  Only the
/// returned `PathBuf` is authoritative; callers may derive a lossy string for
/// UI text with `printable_path()`.
pub fn expand_leading_tilde_path(path: &Path) -> PathBuf {
    use std::path::Component;

    if path == Path::new("~") {
        return path.to_path_buf();
    }

    let mut components = path.components();
    let first = match components.next() {
        Some(Component::Normal(component)) => component,
        _ => return path.to_path_buf(),
    };

    #[cfg(unix)]
    let first_bytes = {
        use std::os::unix::ffi::OsStrExt;
        first.as_bytes()
    };
    #[cfg(not(unix))]
    let first_bytes = first.to_str().unwrap_or("").as_bytes();

    if first_bytes.first() != Some(&b'~') {
        return path.to_path_buf();
    }

    let home = if first_bytes.len() == 1 {
        crate::utils::get_homedir();
        state().homedir_raw.clone()
    } else {
        #[cfg(unix)]
        {
            let username = match std::ffi::CString::new(&first_bytes[1..]) {
                Ok(username) => username,
                Err(_) => return path.to_path_buf(),
            };
            let entry = unsafe { libc::getpwnam(username.as_ptr()) };
            if entry.is_null() {
                None
            } else {
                use std::os::unix::ffi::OsStrExt;
                let bytes = unsafe { std::ffi::CStr::from_ptr((*entry).pw_dir) }.to_bytes();
                Some(PathBuf::from(std::ffi::OsStr::from_bytes(bytes)))
            }
        }
        #[cfg(not(unix))]
        {
            None
        }
    };

    match home {
        Some(home) => home.join(components.as_path()),
        None => path.to_path_buf(),
    }
}

/// Find the file that a displayed or typed name stands for: expand a leading
/// tilde, and when a component with replacement characters does not exist, use
/// the one entry in its directory that gets displayed like that.
pub fn exact_path(name: impl AsRef<Path>) -> PathBuf {
    let path = expand_leading_tilde_path(name.as_ref());
    let is_inexact = |text: &str| text.contains(char::REPLACEMENT_CHARACTER);

    if !path.to_str().is_some_and(is_inexact) {
        return path;
    }

    let mut exact = PathBuf::new();
    for component in path.components() {
        let shown = component.as_os_str().to_string_lossy();
        if is_inexact(&shown) && !path_exists_nofollow(&exact.join(component)).unwrap_or(true) {
            let folder = if exact.as_os_str().is_empty() {
                Path::new(".")
            } else {
                exact.as_path()
            };
            let mut alikes = confined_read_dir(folder)
                .unwrap_or_default()
                .into_iter()
                .filter(|entry| entry.to_string_lossy() == shown);
            if let (Some(only), None) = (alikes.next(), alikes.next()) {
                exact.push(only);
                continue;
            }
        }
        exact.push(component);
    }
    exact
}

/// Set the name of the current buffer.
fn set_buffer_name(path: PathBuf) {
    let fullname = get_full_path_buf(&path);
    with_state_mut(|s| {
        if let Some(of) = s.openfile.as_mut() {
            of.filename = printable_path(&path);
            of.filename_path = path;
            of.fullname = fullname;
        }
    });
}

fn openfile_filename_path(openfile: &OpenFileStruct) -> Option<&Path> {
    if openfile.filename_path.as_os_str().is_empty() {
        None
    } else {
        Some(&openfile.filename_path)
    }
}

/// C: make_new_node(prev) — nano.c.
#[inline]
fn make_new_node(prev: Option<LinePtr>) -> LinePtr {
    crate::nano::make_new_node(prev.as_ref())
}

#[inline]
fn ingraft_buffer(topline: LinePtr) {
    crate::cut::ingraft_buffer(topline);
}
#[inline]
fn xplustabs() -> usize {
    crate::utils::xplustabs()
}

#[cfg(feature = "color")]
fn precalc_multicolorinfo() {
    crate::color::precalc_multicolorinfo();
}
#[cfg(not(feature = "color"))]
fn precalc_multicolorinfo() {}

#[cfg(feature = "color")]
fn find_and_prime_applicable_syntax() {
    crate::color::find_and_prime_applicable_syntax();
}
#[cfg(not(feature = "color"))]
fn find_and_prime_applicable_syntax() {}

// Signature adapter: call site passes isize, real fn takes usize.
fn less_than_a_screenful(was_lineno: isize, was_leftedge: usize) -> bool {
    crate::winio::less_than_a_screenful(was_lineno as usize, was_leftedge)
}

// Signature adapter: call site passes Option<&LinePtr>, real fn takes &str.
fn leftedge_for(xpt: usize, current: Option<&LinePtr>) -> usize {
    let data = current.map(|l| l.borrow().data.clone()).unwrap_or_default();
    crate::winio::leftedge_for(xpt, &data)
}

#[cfg(not(feature = "tiny"))]
fn ensure_firstcolumn_is_aligned() {
    crate::winio::ensure_firstcolumn_is_aligned();
}
#[cfg(feature = "tiny")]
fn ensure_firstcolumn_is_aligned() {}

#[inline]
fn warn_and_briefly_pause(msg: &str) {
    crate::winio::warn_and_briefly_pause(msg);
}
fn ask_user(yesno: bool, msg: &str) -> i32 {
    crate::prompt::ask_user(yesno, msg)
}
fn in_restricted_mode() -> bool {
    crate::ISSET!(crate::definitions::RESTRICTED)
}
fn breadth(s: &str) -> usize {
    crate::utils::breadth(s)
}
fn display_string(s: &str, from: usize, room: usize, isdata: bool, isprompt: bool) -> String {
    crate::winio::display_string(s, from, room, isdata, isprompt)
}
fn mbstrcasecmp(a: &str, b: &str) -> i32 {
    let a_lc = a.to_lowercase();
    let b_lc = b.to_lowercase();
    a_lc.cmp(&b_lc) as i32
}

/// C: reconnect_and_store_state() — nano.c; reattach the keyboard to stdin.
#[inline]
fn reconnect_and_store_state() {
    crate::nano::reconnect_and_store_state();
}
fn terminal_init() {
    crate::nano::terminal_init();
}
fn doupdate() {} // stub: no crate::winio::doupdate exists
fn isendwin() -> bool {
    false
} // stub: no crate::winio::isendwin exists

#[inline]
fn install_handler_for_Ctrl_C() {
    crate::nano::install_handler_for_Ctrl_C();
}
#[inline]
fn restore_handler_for_Ctrl_C() {
    crate::nano::restore_handler_for_Ctrl_C();
}
#[inline]
fn block_sigwinch(block: bool) {
    crate::nano::block_sigwinch(block);
}
fn enable_kb_interrupt() {
    crate::nano::enable_kb_interrupt();
}
fn close_and_go() {
    crate::nano::close_and_go()
}
fn finish() {
    crate::nano::finish()
}

// Undo record delegation
#[inline]
fn add_undo(utype: UndoType, msg: Option<&str>) {
    crate::text::add_undo(utype, msg);
}
#[inline]
fn update_undo(utype: UndoType) {
    crate::text::update_undo(utype);
}
fn discard_until(target: *mut crate::definitions::UndoStruct) {
    crate::text::discard_until(target as *const crate::definitions::UndoStruct)
}
/// C: get_region(&top, &top_x, &bot, &bot_x) — frame the marked region.
fn get_region(
    topline: &mut Option<LinePtr>,
    top_x: &mut usize,
    botline: &mut Option<LinePtr>,
    bot_x: &mut usize,
) {
    let (t_ln, t_x, b_ln, b_x) = crate::utils::get_region();
    *topline = crate::utils::line_from_number(t_ln as isize);
    *botline = crate::utils::line_from_number(b_ln as isize);
    *top_x = t_x;
    *bot_x = b_x;
}

// Signature adapter: call site passes LinePtr by value, real fn takes &LinePtr.
fn delete_node(node: LinePtr) {
    crate::nano::delete_node(&node);
}

/// C: add_or_remove_pipe_symbol_from_answer() — prompt.c.
fn add_or_remove_pipe_symbol_from_answer() {
    #[cfg(not(feature = "tiny"))]
    crate::prompt::add_or_remove_pipe_symbol_from_answer();
}

/// C: restore_cursor_position_if_any() — history.c.
fn restore_cursor_position_if_any() {
    #[cfg(feature = "histories")]
    crate::history::restore_cursor_position_if_any();
}

/// C: do_undo() — text.c.
fn do_undo() {
    #[cfg(not(feature = "tiny"))]
    crate::text::do_undo();
}

/// C: do_credits() — winio.c easter egg.
fn do_credits() {
    crate::winio::do_credits();
}
#[inline]
fn do_prompt(
    menu: u32,
    given: &str,
    history_kind: Option<crate::history::HistoryKind>,
    refresh: fn(),
    msg: &str,
) -> i32 {
    crate::prompt::do_prompt(menu, Some(given), history_kind, Some(refresh), msg)
}
#[inline]
fn edit_refresh() {
    crate::winio::edit_refresh();
}

/// C: browse_in(path) — browser.c; pick a file via the file browser.
fn browse_in(path: &str) -> Option<String> {
    #[cfg(feature = "browser")]
    {
        crate::browser::browse_in(path)
    }
    #[cfg(not(feature = "browser"))]
    {
        let _ = path;
        None
    }
}

#[inline]
fn func_from_key(response: i32) -> Option<FuncPtr> {
    crate::global::func_from_key(response)
}

/// C: update_history(&execute_history, answer, PRUNE_DUPLICATE) — history.c.
/// The only call site updates the execute-command history.
fn update_history(_history: &mut Option<LinePtr>, s: &str, prune: bool) {
    #[cfg(feature = "histories")]
    crate::history::update_history(crate::history::HistoryKind::Execute, s, prune);
    #[cfg(not(feature = "histories"))]
    {
        let _ = (s, prune);
    }
}

// Stub display helper
fn COLS() -> usize {
    state().midwin.cols as usize
}
fn LINES() -> usize {
    state().midwin.rows as usize
}

// ---------------------------------------------------------------------------
// crop_to_fit — return the given file name cropped to fit within `room` cols
// C: char *crop_to_fit(const char *name, int room)
// ---------------------------------------------------------------------------
pub fn crop_to_fit(name: &str, room: isize) -> String {
    // room is signed (C uses `int room`) so an underflowed/negative budget falls
    // into the `room < 4` "_" case instead of wrapping to a huge usize.
    if (breadth(name) as isize) <= room {
        return display_string(name, 0, room.max(0) as usize, false, false);
    }

    if room < 4 {
        return "_".to_string();
    }

    let room = room as usize;
    let mut clipped = display_string(name, breadth(name) - room + 3, room, false, false);
    clipped.insert_str(0, "...");
    clipped
}

// ---------------------------------------------------------------------------
// LOCK FILE support (!NANO_TINY)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "tiny"))]
pub const LOCKING_PREFIX: &str = ".";
#[cfg(not(feature = "tiny"))]
pub const LOCKING_SUFFIX: &str = ".swp";

#[cfg(feature = "tiny")]
pub fn delete_lockfile(_lockfilename: impl AsRef<Path>, _lockfile: Option<&File>) -> bool {
    true
}

#[cfg(not(feature = "tiny"))]
fn open_lockfile_for_create(lockfilename: &Path) -> io::Result<File> {
    // O_EXCL is the ownership boundary: another editor (or a racing symlink)
    // must never be unlinked and silently replaced.
    open_path_with(
        lockfilename,
        PathOpenOptions {
            read: true,
            write: true,
            create_new: true,
            nofollow: true,
            mode: 0o666,
            ..PathOpenOptions::default()
        },
    )
}

fn open_and_check_lockfile(lockfilename: &Path, write_access: bool) -> io::Result<File> {
    let file = open_path_with(
        lockfilename,
        PathOpenOptions {
            read: true,
            write: write_access,
            nofollow: true,
            ..PathOpenOptions::default()
        },
    )?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "lock path is not a regular file",
        ));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.nlink() != 1 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "lock file has multiple hard links",
            ));
        }
    }
    Ok(file)
}

#[cfg(all(windows, not(feature = "tiny")))]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct WindowsFileIdentity {
    volume_serial_number: u32,
    file_index: u64,
    link_count: u32,
}

#[cfg(all(windows, not(feature = "tiny")))]
fn windows_file_identity(file: &File) -> io::Result<WindowsFileIdentity> {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::Foundation::HANDLE;
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };

    let mut information = BY_HANDLE_FILE_INFORMATION::default();
    unsafe {
        GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut information)
            .map_err(|_| io::Error::last_os_error())?;
    }
    Ok(WindowsFileIdentity {
        volume_serial_number: information.dwVolumeSerialNumber,
        file_index: (u64::from(information.nFileIndexHigh) << 32)
            | u64::from(information.nFileIndexLow),
        link_count: information.nNumberOfLinks,
    })
}

#[cfg(not(feature = "tiny"))]
fn lockfile_still_names(file: &File, lockfilename: &Path) -> bool {
    let held = match file.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    // Resolve the name through the same retained directory capability.  The
    // held descriptor is the only object ever mutated; this second descriptor
    // is solely an identity check, so a subsequent rename cannot redirect the
    // write to an attacker-selected object.
    let named_file = match open_path_with(
        lockfilename,
        PathOpenOptions {
            read: true,
            nofollow: true,
            ..PathOpenOptions::default()
        },
    ) {
        Ok(file) => file,
        Err(_) => return false,
    };
    let named = match named_file.metadata() {
        Ok(metadata) => metadata,
        Err(_) => return false,
    };
    if !held.is_file() || !named.file_type().is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        return held.dev() == named.dev() && held.ino() == named.ino() && held.nlink() == 1;
    }
    #[cfg(windows)]
    {
        let held = match windows_file_identity(file) {
            Ok(identity) => identity,
            Err(_) => return false,
        };
        let named = match windows_file_identity(&named_file) {
            Ok(identity) => identity,
            Err(_) => return false,
        };
        held == named && held.link_count == 1
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/* C: bool delete_lockfile(const char *lockfilename)
 * Delete the lock file only while the name still identifies the descriptor
 * retained by this editor.  Return TRUE on success, and FALSE otherwise. */
#[cfg(not(feature = "tiny"))]
pub fn delete_lockfile(lockfilename: impl AsRef<Path>, lockfile: Option<&File>) -> bool {
    let lockfilename = lockfilename.as_ref();
    let Some(lockfile) = lockfile else {
        statusline(
            MessageType::Mild,
            &format!(
                "Refusing to delete lock file without its handle: {}",
                lockfilename.display()
            ),
        );
        return false;
    };

    if !lockfile_still_names(lockfile, lockfilename) {
        // Preserve the historical success result when the lock name is
        // already gone, but never unlink a replacement object.
        if matches!(path_exists_nofollow(lockfilename), Ok(false)) {
            return true;
        }
        statusline(
            MessageType::Mild,
            &format!(
                "Refusing to delete changed lock file: {}",
                lockfilename.display()
            ),
        );
        return false;
    }

    match remove_path(lockfilename) {
        Ok(_) => true,
        Err(e) if e.kind() == io::ErrorKind::NotFound => true,
        Err(e) => {
            statusline(
                MessageType::Mild,
                &format!("Error deleting lock file {}: {}", lockfilename.display(), e),
            );
            false
        }
    }
}

#[cfg(not(feature = "tiny"))]
fn build_lockdata(filename: &Path, modified: bool) -> Option<Vec<u8>> {
    let pid = std::process::id();

    let username: String = {
        #[cfg(unix)]
        unsafe {
            let uid = libc::geteuid();
            let pw = libc::getpwuid(uid);
            if pw.is_null() {
                statusline(
                    MessageType::Mild,
                    "Couldn't determine my identity for lock file",
                );
                return None;
            }
            let name = std::ffi::CStr::from_ptr((*pw).pw_name);
            name.to_string_lossy().into_owned()
        }
        #[cfg(not(unix))]
        String::from("unknown")
    };

    #[cfg(unix)]
    let hostname: String = {
        let mut buf = [0u8; 32];
        let ret = unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, 31) };
        if ret < 0 {
            statusline(
                MessageType::Mild,
                &format!(
                    "Couldn't determine hostname: {}",
                    io::Error::last_os_error()
                ),
            );
            return None;
        }
        buf[31] = 0;
        let cstr = unsafe { std::ffi::CStr::from_ptr(buf.as_ptr() as *const libc::c_char) };
        cstr.to_string_lossy().into_owned()
    };

    #[cfg(not(unix))]
    let hostname: String =
        std::env::var("COMPUTERNAME").unwrap_or_else(|_| "localhost".to_string());

    let mut lockdata = vec![0u8; LOCKSIZE];
    lockdata[0] = 0x62;
    lockdata[1] = 0x30;

    let progname = format!("nano {}", GNU_NANO_VERSION);
    let progname_bytes = progname.as_bytes();
    let plen = progname_bytes.len().min(10);
    lockdata[2..2 + plen].copy_from_slice(&progname_bytes[..plen]);

    lockdata[24] = (pid % 256) as u8;
    lockdata[25] = ((pid / 256) % 256) as u8;
    lockdata[26] = ((pid / (256 * 256)) % 256) as u8;
    lockdata[27] = (pid / (256 * 256 * 256)) as u8;

    let uname_bytes = username.as_bytes();
    let ulen = uname_bytes.len().min(16);
    lockdata[28..28 + ulen].copy_from_slice(&uname_bytes[..ulen]);

    let hname_bytes = hostname.as_bytes();
    let hlen = hname_bytes.len().min(32);
    lockdata[68..68 + hlen].copy_from_slice(&hname_bytes[..hlen]);

    #[cfg(unix)]
    let fname_bytes = {
        use std::os::unix::ffi::OsStrExt;
        filename.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let fname_bytes = filename.to_string_lossy().as_bytes().to_vec();
    let flen = fname_bytes.len().min(768);
    lockdata[108..108 + flen].copy_from_slice(&fname_bytes[..flen]);
    lockdata[1007] = if modified { 0x55 } else { 0x00 };
    Some(lockdata)
}

/* Write lock contents through the descriptor acquired for this buffer. */
#[cfg(not(feature = "tiny"))]
pub fn write_lockfile(
    lockfile: &mut File,
    lockfilename: &Path,
    filename: &Path,
    modified: bool,
) -> bool {
    if !lockfile_still_names(lockfile, lockfilename) {
        statusline(
            MessageType::Mild,
            &format!("Lock file changed: {}", lockfilename.display()),
        );
        return false;
    }
    let lockdata = match build_lockdata(filename, modified) {
        Some(data) => data,
        None => return false,
    };
    let result = lockfile
        .seek(SeekFrom::Start(0))
        .and_then(|_| lockfile.set_len(0))
        .and_then(|_| lockfile.write_all(&lockdata));
    if let Err(error) = result {
        statusline(
            MessageType::Mild,
            &format!(
                "Error writing lock file {}: {}",
                lockfilename.display(),
                error
            ),
        );
        return false;
    }
    if !lockfile_still_names(lockfile, lockfilename) {
        statusline(
            MessageType::Mild,
            &format!("Lock file changed: {}", lockfilename.display()),
        );
        return false;
    }
    true
}

#[cfg(not(feature = "tiny"))]
fn create_lockfile(lockfilename: &Path, filename: &Path, modified: bool) -> Option<File> {
    let mut lockfile = match open_lockfile_for_create(lockfilename) {
        Ok(file) => file,
        Err(error) => {
            statusline(
                MessageType::Mild,
                &format!(
                    "Error writing lock file {}: {}",
                    lockfilename.display(),
                    error
                ),
            );
            return None;
        }
    };
    if write_lockfile(&mut lockfile, lockfilename, filename, modified) {
        Some(lockfile)
    } else {
        let _ = delete_lockfile(lockfilename, Some(&lockfile));
        drop(lockfile);
        None
    }
}

/// Sentinel indicating user chose not to open a locked file.
#[cfg(not(feature = "tiny"))]
pub const SKIPTHISFILE: i32 = -2;

/* C: char *do_lockfile(const char *filename, bool ask_the_user)
 * First check if a lock file already exists.  If so, and ask_the_user is TRUE,
 * ask whether to open the corresponding file anyway.  Return SKIPTHISFILE when
 * the user answers "No", return the lock filename on success, and return None on
 * failure.  Rust
 * retains the acquired descriptor alongside the pathname, and a special
 * Err(()) means SKIPTHISFILE. */
#[cfg(not(feature = "tiny"))]
pub fn do_lockfile(filename: &Path, ask_the_user: bool) -> Result<Option<(PathBuf, File)>, ()> {
    // Build lock filename: <dir>/.<basename>.swp — byte-preserving, so a
    // non-UTF-8 file name locks its exact sibling name.
    let dirname = usable_parent(filename);
    let mut lockname = std::ffi::OsString::from(LOCKING_PREFIX);
    lockname.push(filename.file_name().unwrap_or_default());
    lockname.push(LOCKING_SUFFIX);
    let lockfilename: PathBuf = dirname.join(&lockname);
    let lockfilename_str = printable_path(&lockfilename);

    // symlink_metadata also sees dangling symlinks.  Such a path must count as
    // occupied so create_new() can fail closed instead of following it.
    let lock_exists = match path_exists_nofollow(&lockfilename) {
        Ok(exists) => exists,
        Err(error) => {
            statusline(
                MessageType::Alert,
                &format!("Error checking lock file {}: {}", lockfilename_str, error),
            );
            return Ok(None);
        }
    };
    if lock_exists && !ask_the_user {
        // GNU nano warns here and then still tries to take the lock; an early
        // return used to leave this editor running with no lock at all while
        // the stale lock kept claiming the file.
        blank_bottombars();
        statusline(MessageType::Alert, "Someone else is also editing this file");
        napms(1200);
    } else if lock_exists {
        // Read and parse the lock file
        match open_and_check_lockfile(&lockfilename, false) {
            Err(e) => {
                statusline(
                    MessageType::Alert,
                    &format!("Error opening lock file {}: {}", lockfilename_str, e),
                );
                return Ok(None);
            }
            Ok(mut f) => {
                let mut lockbuf = Vec::with_capacity(LOCKSIZE);
                let readamt = match (&mut f)
                    .take((LOCKSIZE + 1) as u64)
                    .read_to_end(&mut lockbuf)
                {
                    Ok(amount) => amount,
                    Err(e) => {
                        statusline(
                            MessageType::Alert,
                            &format!("Error reading lock file {}: {}", lockfilename_str, e),
                        );
                        return Ok(None);
                    }
                };

                // Validate magic bytes and minimum size
                if readamt < 68 || lockbuf[0] != 0x62 || lockbuf[1] != 0x30 {
                    statusline(
                        MessageType::Alert,
                        &format!("Bad lock file is ignored: {}", lockfilename_str),
                    );
                    return Ok(None);
                }

                // Extract program name (bytes 2-11)
                let lockprog: String = {
                    let bytes = &lockbuf[2..12];
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(10);
                    String::from_utf8_lossy(&bytes[..end]).into_owned()
                };

                // Extract PID (bytes 24-27, little endian)
                let lockpid = ((lockbuf[27] as u32) * 256 * 256 * 256)
                    + ((lockbuf[26] as u32) * 256 * 256)
                    + ((lockbuf[25] as u32) * 256)
                    + (lockbuf[24] as u32);

                // Extract username (bytes 28-43)
                let lockuser: String = {
                    let bytes = &lockbuf[28..44];
                    let end = bytes.iter().position(|&b| b == 0).unwrap_or(16);
                    String::from_utf8_lossy(&bytes[..end]).into_owned()
                };

                let pidstring = format!("{}", lockpid);

                // Display newlines in filenames as ^J
                state_mut().as_an_at = false;

                let question = "File %s is being edited by %s (with %s, PID %s); open anyway?";
                let total_fixed = breadth(question)
                    + breadth(&lockuser)
                    + breadth(&lockprog)
                    + breadth(&pidstring);
                let room = COLS() as isize - total_fixed as isize + 7;
                let postedname = crop_to_fit(&printable_path(filename), room);
                let promptstr = question
                    .replacen("%s", &postedname, 1)
                    .replacen("%s", &lockuser, 1)
                    .replacen("%s", &lockprog, 1)
                    .replacen("%s", &pidstring, 1);

                let choice = ask_user(YESORNO, &promptstr);

                // When the user cancelled while we're still starting up, quit.
                let we_are_running = state().we_are_running;
                if choice == CANCEL && !we_are_running {
                    finish();
                }

                if choice != YES {
                    wipe_statusbar();
                    return Err(());
                }
            }
        }
    }

    // Remove the lock that is to be overridden.  Creating the new one fails
    // when something else has taken the name in the meantime.
    if lock_exists
        && let Err(error) = remove_path(&lockfilename)
        && error.kind() != io::ErrorKind::NotFound
    {
        statusline(
            MessageType::Mild,
            &format!("Error deleting lock file {}: {}", lockfilename_str, error),
        );
        return Ok(None);
    }

    Ok(create_lockfile(&lockfilename, filename, false).map(|lockfile| (lockfilename, lockfile)))
}

/// The FileStat of an already-open file (fstat), so that what is recorded or
/// compared describes that object rather than whatever its name resolves to.
#[cfg(not(feature = "tiny"))]
fn file_stat_of(file: &File) -> Option<FileStat> {
    file.metadata()
        .ok()
        .map(|meta| file_stat_from_metadata(&meta))
}

#[cfg(all(not(feature = "tiny"), not(unix)))]
fn file_stat_from_metadata(meta: &std::fs::Metadata) -> FileStat {
    FileStat {
        st_mtime: meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0),
        st_dev: 0,
        st_ino: 0,
    }
}

#[cfg(all(not(feature = "tiny"), unix))]
fn file_stat_from_metadata(meta: &std::fs::Metadata) -> FileStat {
    use std::os::unix::fs::MetadataExt;
    FileStat {
        st_mtime: meta.mtime(),
        st_dev: meta.dev(),
        st_ino: meta.ino(),
        st_uid: meta.uid(),
        st_gid: meta.gid(),
        st_mode: meta.mode(),
        st_atime: meta.atime(),
        st_atime_nsec: meta.atime_nsec() as i64,
        st_mtime_nsec: meta.mtime_nsec() as i64,
    }
}

/* C: void stat_with_alloc(const char *filename, struct stat **pstat)
 * Perform a stat call on the given filename.  On success, *pstat points to
 * the stat's result.  On failure, *pstat is freed and made NULL. */
#[cfg(not(feature = "tiny"))]
pub fn stat_with_alloc(filename: impl AsRef<Path>) -> Option<FileStat> {
    let filename = filename.as_ref();
    #[cfg(unix)]
    {
        #[cfg(feature = "operatingdir")]
        if let Some(result) =
            with_operating_root(filename, |root, relative| root.dir.metadata(relative))
        {
            use cap_std::fs::MetadataExt as _;
            return result.ok().map(|meta| FileStat {
                st_mtime: meta.mtime(),
                st_dev: meta.dev(),
                st_ino: meta.ino(),
                st_uid: meta.uid(),
                st_gid: meta.gid(),
                st_mode: meta.mode(),
                st_atime: meta.atime(),
                st_atime_nsec: meta.atime_nsec() as i64,
                st_mtime_nsec: meta.mtime_nsec() as i64,
            });
        }
        if operating_root_required_but_unavailable() {
            return None;
        }
        std::fs::metadata(filename)
            .ok()
            .map(|meta| file_stat_from_metadata(&meta))
    }
    #[cfg(not(unix))]
    {
        #[cfg(feature = "operatingdir")]
        if let Some(result) =
            with_operating_root(filename, |root, relative| root.dir.metadata(relative))
        {
            return result.ok().map(|meta| FileStat {
                st_mtime: meta
                    .modified()
                    .ok()
                    .and_then(|t| t.into_std().duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0),
                st_dev: 0,
                st_ino: 0,
            });
        }
        if operating_root_required_but_unavailable() {
            return None;
        }
        std::fs::metadata(filename)
            .ok()
            .map(|meta| file_stat_from_metadata(&meta))
    }
}

// ---------------------------------------------------------------------------
// has_valid_path — verify that the containing directory exists
// C: bool has_valid_path(const char *filename)
// ---------------------------------------------------------------------------
pub fn has_valid_path(filename: impl AsRef<Path>) -> bool {
    let path = filename.as_ref();
    let parentdir = usable_parent(path);
    let parentdir_str = parentdir.to_string_lossy();

    // Check if it's the current directory
    if parentdir_str == "." {
        let current = std::env::current_dir();
        let gone = current.is_err_and(|error| error.kind() == io::ErrorKind::NotFound);
        if gone {
            statusline(MessageType::Alert, "The working directory has disappeared");
            return false;
        }
    }

    match confined_is_dir(parentdir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            statusline(
                MessageType::Alert,
                &format!("Directory '{}' does not exist", parentdir_str),
            );
            false
        }
        Err(e) => {
            statusline(
                MessageType::Alert,
                &format!("Path '{}': {}", parentdir_str, e),
            );
            false
        }
        Ok(is_directory) => {
            if !is_directory {
                statusline(
                    MessageType::Alert,
                    &format!("Path '{}' is not a directory", parentdir_str),
                );
                return false;
            }

            // Opening the parent through the capability already checked
            // traversal permissions without a second ambient resolution.
            if operating_root_is_active() {
                return true;
            }

            // Check for execute access
            #[cfg(unix)]
            {
                use std::os::unix::ffi::OsStrExt;
                let cpath = match std::ffi::CString::new(parentdir.as_os_str().as_bytes()) {
                    Ok(path) => path,
                    Err(_) => return false,
                };
                let x_ok = unsafe { libc::access(cpath.as_ptr(), libc::X_OK) };
                if x_ok < 0 {
                    statusline(
                        MessageType::Alert,
                        &format!("Path '{}' is not accessible", parentdir_str),
                    );
                    return false;
                }
            }

            // Check for write access if locking is enabled
            #[cfg(not(feature = "tiny"))]
            {
                let locking = ISSET!(LOCKING);
                let view_mode = ISSET!(VIEW_MODE);
                if locking && !view_mode {
                    #[cfg(unix)]
                    {
                        use std::os::unix::ffi::OsStrExt;
                        let cpath = match std::ffi::CString::new(parentdir.as_os_str().as_bytes()) {
                            Ok(path) => path,
                            Err(_) => return false,
                        };
                        let w_ok = unsafe { libc::access(cpath.as_ptr(), libc::W_OK) };
                        if w_ok < 0 {
                            statusline(
                                MessageType::Mild,
                                &format!("Directory '{}' is not writable", parentdir_str),
                            );
                            return false;
                        }
                    }
                }
            }

            true
        }
    }
}

// ---------------------------------------------------------------------------
// make_new_buffer — add an item to the circular list of openfile structs
// C: void make_new_buffer(void)
// ---------------------------------------------------------------------------
pub fn make_new_buffer() {
    // Allocate before borrowing AppState mutably: LinePtr allocation itself
    // enters the state allocator, and RefCell correctly rejects re-entrancy.
    let filetop = make_new_node(None);
    filetop.borrow_mut().data = LineData::empty();
    filetop.borrow_mut().lineno = 1;

    with_state_mut(|s| {
        let mut newnode = Box::new(OpenFileStruct::default());

        #[cfg(feature = "multibuffer")]
        {
            newnode.seq = s.buffer_seq_counter;
            s.buffer_seq_counter += 1;

            // Link into the circular list: C inserts the new buffer after
            // the current one, so the old current becomes the new one's
            // predecessor (= the back of the ring).
            if let Some(old) = s.openfile.take() {
                s.buffer_ring.push_back(old);

                // More than one buffer: show "Close" in help lines
                if let Some(idx) = s.exitfunc {
                    s.allfuncs[idx].tag = s.close_tag;
                }
                let not_in_help = !s.inhelp;
                if not_in_help || s.more_than_one {
                    s.more_than_one = true;
                }
            }
        }
        #[cfg(not(feature = "multibuffer"))]
        {
            // Without multibuffer there is only ever one buffer.
            s.openfile = None;
        }

        // Initialize fields
        newnode.filename = String::new();

        let filetop_clone = filetop.clone();
        newnode.filetop = Some(filetop);
        newnode.filebot = Some(filetop_clone.clone());
        newnode.current = Some(filetop_clone.clone());
        newnode.current_x = 0;
        newnode.placewewant = 0;
        newnode.brink = 0;
        newnode.cursor_row = 0;
        newnode.edittop = Some(filetop_clone);
        newnode.firstcolumn = 0;
        newnode.totsize = 0;
        newnode.modified = false;

        #[cfg(feature = "wrapping")]
        {
            newnode.spillage_line = None;
        }

        #[cfg(not(feature = "tiny"))]
        {
            newnode.mark = None;
            newnode.softmark = false;
            newnode.fmt = FormatType::Unspecified;
            newnode.undotop = None;
            newnode.current_undo = std::ptr::null_mut();
            newnode.last_saved = std::ptr::null_mut();
            newnode.last_action = UndoType::Other;
            newnode.statinfo = None;
            newnode.lock_filename = None;
            newnode.lock_file = None;
        }

        #[cfg(feature = "multibuffer")]
        {
            newnode.errormessage = None;
        }

        #[cfg(feature = "color")]
        {
            newnode.syntax = None;
        }

        s.openfile = Some(newnode);
    });
}

// ---------------------------------------------------------------------------
// open_buffer — create or populate a buffer from a file
// C: bool open_buffer(const char *filename, bool new_one)
// ---------------------------------------------------------------------------
pub(crate) fn discard_transient_buffer() {
    #[cfg(not(feature = "tiny"))]
    {
        let (lock_filename, lock_path, lock_file) = with_state_mut(|s| match s.openfile.as_mut() {
            Some(buffer) => (
                buffer.lock_filename.take(),
                buffer.lock_path.take(),
                buffer.lock_file.take(),
            ),
            None => (None, None, None),
        });
        if let Some(lock_path) = lock_path {
            delete_lockfile(&lock_path, lock_file.as_ref());
        } else if let Some(lock_filename) = lock_filename {
            delete_lockfile(&lock_filename, lock_file.as_ref());
        }
        drop(lock_file);
    }

    #[cfg(feature = "multibuffer")]
    close_buffer_impl();
    #[cfg(not(feature = "multibuffer"))]
    {
        state_mut().openfile = None;
    }
}

pub fn open_buffer_impl(filename: impl AsRef<Path>, new_one: bool) -> bool {
    let filename = filename.as_ref();
    let filename_given = !filename.as_os_str().is_empty();

    // Display newlines in filenames as ^J
    state_mut().as_an_at = false;

    #[cfg(feature = "operatingdir")]
    {
        // Checking a path may look up the home directory and store it in STATE.
        let has_operating_dir = with_state(|s| s.operating_dir.is_some());
        let confined = has_operating_dir && outside_of_confinement_path(filename, false);
        if confined {
            let od = state().operating_dir.clone().unwrap_or_default();
            statusline(
                MessageType::Alert,
                &format!("Can't read file from outside of {}", od),
            );
            return false;
        }
    }

    // The authoritative path; convert to a string only for display.
    let realname = exact_path(filename);
    let realname_str = printable_path(&realname);

    // Don't try to open directories, character files, or block files.
    if filename_given {
        if let Ok(info) = path_info(&realname) {
            if info.is_dir {
                statusline(
                    MessageType::Alert,
                    &format!("'{}' is a directory", realname_str),
                );
                return false;
            }
            // Check for block/char device and FIFO (requires libc)
            if info.is_special {
                statusline(
                    MessageType::Alert,
                    &format!("'{}' is a device file", realname_str),
                );
                return false;
            }
            #[cfg(feature = "tiny")]
            if info.is_fifo {
                statusline(MessageType::Alert, &format!("'{}' is a FIFO", realname_str));
                return false;
            }
            #[cfg(all(not(feature = "tiny"), unix))]
            {
                let euid = unsafe { libc::geteuid() };
                if new_one && (info.mode & 0o222) == 0 && euid == ROOT_UID {
                    statusline(
                        MessageType::Alert,
                        &format!("'{}' is meant to be read-only", realname_str),
                    );
                }
            }
        } else if realname_str.ends_with(std::path::is_separator) {
            statusline(
                MessageType::Alert,
                &format!("'{}' is an invalid filename", realname_str),
            );
            return false;
        }
    }

    if new_one {
        make_new_buffer();

        if has_valid_path(&realname) {
            #[cfg(not(feature = "tiny"))]
            {
                let do_locking = ISSET!(LOCKING);
                let view_mode = ISSET!(VIEW_MODE);
                if do_locking && !view_mode && filename_given {
                    match do_lockfile(&realname, true) {
                        Err(()) => {
                            // SKIPTHISFILE
                            #[cfg(feature = "multibuffer")]
                            close_buffer_impl();
                            return false;
                        }
                        Ok(lock) => {
                            with_state_mut(|s| {
                                if let Some(ref mut of) = s.openfile {
                                    if let Some((lock_path, lock_file)) = lock {
                                        of.lock_filename = Some(printable_path(&lock_path));
                                        of.lock_path = Some(lock_path);
                                        of.lock_file = Some(lock_file);
                                    }
                                }
                            });
                        }
                    }
                }
            }
        }
    }

    // If we have a filename and are not in NOREAD mode, open the file.
    let noread = ISSET!(NOREAD_MODE);
    let mut descriptor: i32 = 0;
    let mut file_handle: Option<File> = None;

    if filename_given && !noread {
        descriptor = open_file_impl(&realname, new_one, &mut file_handle);
    }

    // If successfully opened an existing file, read it in.
    if descriptor > 0 {
        if let Some(f) = file_handle {
            install_handler_for_Ctrl_C();
            let read_succeeded = read_file_impl(f, true, &realname, !new_one);
            restore_handler_for_Ctrl_C();
            if !read_succeeded {
                if new_one {
                    discard_transient_buffer();
                }
                return false;
            }

            #[cfg(not(feature = "tiny"))]
            {
                let has_stat = with_state(|s| {
                    s.openfile
                        .as_ref()
                        .map(|of| of.statinfo.is_some())
                        .unwrap_or(false)
                });
                if !has_stat {
                    let st = stat_with_alloc(&realname);
                    with_state_mut(|s| {
                        if let Some(ref mut of) = s.openfile {
                            of.statinfo = st;
                        }
                    });
                }
            }
        }
    } else if descriptor < 0 {
        if new_one {
            discard_transient_buffer();
        }
        return false;
    }

    // For a new buffer, store filename and put cursor at start of buffer.
    if descriptor >= 0 && new_one {
        set_buffer_name(realname.clone());
        with_state_mut(|s| {
            if let Some(ref mut of) = s.openfile {
                let filetop = of.filetop.clone();
                of.current = filetop;
                of.current_x = 0;
                of.placewewant = 0;
            }
        });
    }

    #[cfg(feature = "color")]
    if new_one {
        find_and_prime_applicable_syntax();
    }

    true
}

// ---------------------------------------------------------------------------
// set_modified — mark the current buffer as modified
// C: void set_modified(void)
// ---------------------------------------------------------------------------
pub fn set_modified() {
    let already = with_state(|s| s.openfile.as_ref().map(|of| of.modified).unwrap_or(false));
    if already {
        return;
    }
    with_state_mut(|s| {
        if let Some(ref mut of) = s.openfile {
            of.modified = true;
        }
    });
    titlebar(None);

    #[cfg(not(feature = "tiny"))]
    {
        let (mut lock_file, lock_path, buf_path) = with_state_mut(|s| {
            if let Some(ref mut of) = s.openfile {
                let lock_path = of
                    .lock_path
                    .clone()
                    .or_else(|| of.lock_filename.as_deref().map(PathBuf::from));
                let buf_path = match openfile_filename_path(of) {
                    Some(path) => path.to_path_buf(),
                    None => PathBuf::from(&of.filename),
                };
                (of.lock_file.take(), lock_path, buf_path)
            } else {
                (None, None, PathBuf::new())
            }
        });
        let keep_lock = match (lock_file.as_mut(), lock_path.as_deref()) {
            (Some(file), Some(path)) => write_lockfile(file, path, &buf_path, true),
            (None, None) => true,
            _ => false,
        };
        if !keep_lock {
            lock_file = None;
        }
        with_state_mut(|s| {
            if let Some(ref mut of) = s.openfile {
                if keep_lock && of.lock_file.is_none() {
                    of.lock_file = lock_file;
                } else if !keep_lock {
                    of.lock_filename = None;
                    of.lock_path = None;
                }
            }
        });
    }
}

// ---------------------------------------------------------------------------
// prepare_for_display — update title bar and multiline cache
// C: void prepare_for_display(void)
// ---------------------------------------------------------------------------
pub fn prepare_for_display() {
    let inhelp = state().inhelp;
    if !inhelp {
        titlebar(None);
    }

    #[cfg(feature = "color")]
    {
        let needs_precalc = with_state(|s| {
            s.openfile
                .as_ref()
                .and_then(|of| of.filetop.as_ref())
                .map(|ft| ft.borrow().multidata.is_empty())
                .unwrap_or(false)
        });
        if needs_precalc {
            precalc_multicolorinfo();
        }
        state_mut().have_palette = false;
    }
    state_mut().refresh_needed = true;
}

// ---------------------------------------------------------------------------
// NEW_BUFFER functions
// ---------------------------------------------------------------------------

/* C: void mention_name_and_linecount(void)
 * Show name of current buffer and its number of lines on the status bar. */
#[cfg(feature = "multibuffer")]
pub fn mention_name_and_linecount() {
    let (count, filename) = with_state(|s| {
        if let Some(ref of) = s.openfile {
            let bot_lineno = of.filebot.as_ref().map(|b| b.borrow().lineno).unwrap_or(0);
            let bot_empty = of
                .filebot
                .as_ref()
                .map(|b| b.borrow().data.is_empty())
                .unwrap_or(true);
            let count = bot_lineno - (if bot_empty { 1 } else { 0 });
            (count as usize, of.filename.clone())
        } else {
            (0, String::new())
        }
    });

    #[cfg(not(feature = "tiny"))]
    {
        let minibar = ISSET!(MINIBAR);
        let zero = ISSET!(ZERO);
        if minibar {
            state_mut().report_size = true;
            return;
        }
        if zero {
            return;
        }
        let fmt = with_state(|s| {
            s.openfile
                .as_ref()
                .map(|of| of.fmt)
                .unwrap_or(FormatType::Unspecified)
        });
        if fmt == FormatType::DosFile {
            let name = if filename.is_empty() {
                "New Buffer"
            } else {
                // C shows only the last path component here.
                crate::utils::tail(&filename)
            };
            let msg = if count == 1 {
                format!("{} -- {} line (DOS)", name, count)
            } else {
                format!("{} -- {} lines (DOS)", name, count)
            };
            statusline(MessageType::Hush, &msg);
            return;
        }
    }

    let name = if filename.is_empty() {
        "New Buffer"
    } else {
        // C shows only the last path component here.
        crate::utils::tail(&filename)
    };
    let msg = if count == 1 {
        format!("{} -- {} line", name, count)
    } else {
        format!("{} -- {} lines", name, count)
    };
    statusline(MessageType::Hush, &msg);
}

/* C: void redecorate_after_switch(void)
 * Update title bar and such after switching to another buffer. */
#[cfg(feature = "multibuffer")]
pub fn redecorate_after_switch() {
    // If only one file buffer is open, there is nothing to update.
    if state().buffer_ring.is_empty() {
        statusline(MessageType::Ahem, "No more open file buffers");
        return;
    }

    // While in a different buffer, the width of the screen may have changed,
    // so make sure that the starting column for the first row is fitting.
    #[cfg(not(feature = "tiny"))]
    ensure_firstcolumn_is_aligned();

    prepare_for_display();

    with_state_mut(|s| {
        s.currmenu = MMOST;
        s.shift_held = true;
    });

    let (has_error, error_msg) = with_state(|s| {
        if let Some(ref of) = s.openfile {
            (of.errormessage.is_some(), of.errormessage.clone())
        } else {
            (false, None)
        }
    });

    if has_error {
        if let Some(msg) = error_msg {
            statusline(MessageType::Alert, &msg);
        }
        with_state_mut(|s| {
            if let Some(ref mut of) = s.openfile {
                of.errormessage = None;
            }
        });
    } else {
        mention_name_and_linecount();
    }
}

/* C: void switch_to_prev_buffer(void)
 * Switch to the previous entry in the circular list of buffers. */
#[cfg(feature = "multibuffer")]
pub fn switch_to_prev_buffer() {
    with_state_mut(|s| {
        if let Some(prev) = s.buffer_ring.pop_back() {
            if let Some(cur) = s.openfile.replace(prev) {
                s.buffer_ring.push_front(cur);
            }
        }
    });
    redecorate_after_switch();
}

/* C: void switch_to_next_buffer(void)
 * Switch to the next entry in the circular list of buffers. */
#[cfg(feature = "multibuffer")]
pub fn switch_to_next_buffer() {
    with_state_mut(|s| {
        if let Some(next) = s.buffer_ring.pop_front() {
            if let Some(cur) = s.openfile.replace(next) {
                s.buffer_ring.push_back(cur);
            }
        }
    });
    redecorate_after_switch();
}

/// Rotate the buffer ring (without redecorating) until the buffer with the
/// given absolute name is current.  Returns false (with the original buffer
/// restored as current) when no open buffer has that name.
/// C equivalent: the openfile->next walk in do_linter.
#[cfg(feature = "multibuffer")]
pub fn rotate_to_buffer_named(fullname: &Path) -> bool {
    let total = with_state(|s| s.buffer_ring.len() + usize::from(s.openfile.is_some()));
    for _ in 0..total {
        let matches = with_state(|s| {
            s.openfile
                .as_ref()
                .map(|f| f.fullname.as_deref() == Some(fullname))
                .unwrap_or(false)
        });
        if matches {
            return true;
        }
        with_state_mut(|s| {
            if let Some(next) = s.buffer_ring.pop_front() {
                if let Some(cur) = s.openfile.replace(next) {
                    s.buffer_ring.push_back(cur);
                }
            }
        });
    }
    false
}

/* C: void close_buffer(void)
 * Remove the current buffer from the circular list of buffers;
 * the preceding buffer becomes the current one (like C's
 * `openfile = orphan->prev`), or None when it was the last. */
#[cfg(feature = "multibuffer")]
pub fn close_buffer_impl() {
    with_state_mut(|s| {
        // Dropping the Box frees the lines, undo stack, and metadata.
        let _orphan = s.openfile.take();
        s.openfile = s.buffer_ring.pop_back();

        // When just one buffer remains open, show "Exit" in the help lines.
        if s.buffer_ring.is_empty() {
            if let Some(idx) = s.exitfunc {
                s.allfuncs[idx].tag = s.exit_tag;
            }
        }
    });
}

// ---------------------------------------------------------------------------
// encode_data — encode NUL bytes in a buffer as LF bytes
// C: char *encode_data(char *text, size_t length)
// ---------------------------------------------------------------------------
pub fn encode_data(buf: &[u8]) -> LineData {
    LineData::from_external(buf)
}

/// Detect the file's format from its first line separator, as GNU nano does:
/// a CR directly before the first LF is DOS, and a bare LF is Unix.  A stray
/// CR anywhere else is ordinary line data.  With conversion disabled, only LF
/// is structural and CR remains document data.
fn detect_format(content: &[u8], convert: bool) -> FormatType {
    if !convert {
        return FormatType::NixFile;
    }

    match content.iter().position(|&byte| byte == b'\n') {
        Some(at) if at > 0 && content[at - 1] == b'\r' => FormatType::DosFile,
        _ => FormatType::NixFile,
    }
}

/// Split external bytes into nano lines while preserving every non-separator
/// byte.  The returned count follows GNU nano: an empty final magic line is not
/// counted, while a non-terminated final line is.
fn decode_file_data(content: &[u8], convert: bool) -> (Vec<LineData>, FormatType, usize) {
    let format = detect_format(content, convert);

    let mut lines = Vec::new();
    let mut start = 0usize;
    let mut count = 0usize;

    while start < content.len() {
        // The standard library searches a slice much faster than a loop does.
        let length = (&content[start..]).skip_until(b'\n').unwrap_or(0);
        let next = start + length;
        if content[next - 1] != b'\n' {
            break;
        }

        let mut end = next - 1;
        if convert && end > start && content[end - 1] == b'\r' {
            // GNU nano strips a CR directly before every LF once conversion
            // is enabled; only the first separator determines the format
            // retained on save.
            end -= 1;
        }
        lines.push(encode_data(&content[start..end]));
        count += 1;
        start = next;
    }

    if start == content.len() {
        lines.push(LineData::empty());
    } else {
        lines.push(encode_data(&content[start..]));
        count += 1;
    }

    (lines, format, count)
}

#[inline]
fn separator_for_format(format: FormatType) -> &'static [u8] {
    match format {
        FormatType::DosFile => b"\r\n",
        _ => b"\n",
    }
}

fn read_until_cancelled<R: Read>(
    reader: &mut R,
    cancelled: &std::sync::atomic::AtomicBool,
) -> io::Result<(Vec<u8>, bool)> {
    let mut content = Vec::new();
    let mut chunk = [0u8; 16 * 1024];

    loop {
        if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok((content, true));
        }

        match reader.read(&mut chunk) {
            Ok(0) => return Ok((content, false)),
            Ok(amount) => content.extend_from_slice(&chunk[..amount]),
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                if cancelled.load(std::sync::atomic::Ordering::SeqCst) {
                    return Ok((content, true));
                }
                // EINTR without a cancellation request is transient.
            }
            Err(error) => return Err(error),
        }
    }
}

// ---------------------------------------------------------------------------
// read_file_impl — read an open file into the current buffer
// C: void read_file(FILE *f, int fd, const char *filename, bool undoable)
// ---------------------------------------------------------------------------
pub fn read_file_impl<R: Read>(
    mut f: R,
    had_real_fd: bool,
    filename: impl AsRef<Path>,
    undoable: bool,
) -> bool {
    let filename = filename.as_ref();
    let was_lineno = with_state(|s| {
        s.openfile
            .as_ref()
            .and_then(|of| of.current.as_ref())
            .map(|c| c.borrow().lineno)
            .unwrap_or(1)
    });

    let was_leftedge: usize;
    #[cfg(not(feature = "tiny"))]
    {
        was_leftedge = if ISSET!(SOFTWRAP) {
            let cur = with_state(|s| s.openfile.as_ref().and_then(|of| of.current.clone()));
            leftedge_for(xplustabs(), cur.as_ref())
        } else {
            0
        };
    }
    #[cfg(feature = "tiny")]
    {
        was_leftedge = 0;
    }

    let topline = make_new_node(None);
    topline.borrow_mut().lineno = 1;
    let mut bottomline = topline.clone();
    let num_lines: usize;

    let mut error_occurred = false;
    let mut error_msg = String::new();

    #[cfg(not(feature = "tiny"))]
    block_sigwinch(true);

    crate::nano::CONTROL_C_WAS_PRESSED.store(false, std::sync::atomic::Ordering::SeqCst);

    // Read in bounded chunks so a SIGINT interruption is observed between
    // reads.  The signal handler publishes only to the atomic flag.
    let (content, interrupted) =
        match read_until_cancelled(&mut f, &crate::nano::CONTROL_C_WAS_PRESSED) {
            Ok(result) => result,
            Err(error) => {
                error_occurred = true;
                error_msg = error.to_string();
                (Vec::new(), false)
            }
        };
    #[cfg(not(feature = "tiny"))]
    block_sigwinch(false);

    #[cfg(not(feature = "tiny"))]
    {
        if isendwin() {
            use std::io::IsTerminal;
            if !std::io::stdin().is_terminal() {
                reconnect_and_store_state();
            }
            terminal_init();
            doupdate();
        }
    }

    // Keep the legacy field synchronized for callers that inspect it, but never
    // mutate AppState from the asynchronous handler itself.
    state_mut().control_C_was_pressed = interrupted;
    if error_occurred {
        statusline(MessageType::Alert, &error_msg);
        return false;
    }
    if interrupted {
        statusline(MessageType::Alert, "Interrupted");
        // Do not ingraft a partially read file/FIFO.  The caller's pre-existing
        // buffer remains the only observable state.
        return false;
    }

    // Check writability
    let writable = if had_real_fd && !undoable && !ISSET!(VIEW_MODE) {
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            let cname = std::ffi::CString::new(filename.as_os_str().as_bytes()).unwrap_or_default();
            let access_ret = unsafe { libc::access(cname.as_ptr(), libc::W_OK) };
            access_ret == 0
        }
        #[cfg(not(unix))]
        {
            true
        }
    } else {
        true
    };

    // Pre-size the line arena from the file length so the slab Vec doesn't have to
    // grow-and-memcpy repeatedly while reading (avg line ~48 bytes incl. newline).
    state_mut().lines.reserve(content.len() / 48 + 8);

    #[cfg(not(feature = "tiny"))]
    let convert = !ISSET!(NO_CONVERT);
    #[cfg(feature = "tiny")]
    let convert = false;

    let (decoded_lines, format, decoded_count) = decode_file_data(&content, convert);
    num_lines = decoded_count;
    let line_count = decoded_lines.len();
    for (index, data) in decoded_lines.into_iter().enumerate() {
        bottomline.borrow_mut().data = data;
        if index + 1 < line_count {
            let newline = make_new_node(Some(bottomline.clone()));
            newline.borrow_mut().lineno = (index + 2) as isize;
            bottomline.borrow_mut().next = Some(newline.clone());
            bottomline = newline;
        }
    }

    // Capture the undo origin only after the complete input is available; a
    // failed or cancelled read must not leave a phantom undo entry.
    #[cfg(not(feature = "tiny"))]
    if undoable {
        add_undo(UndoType::Insert, None);
    }

    // Insert the read buffer into the current buffer
    ingraft_buffer(topline);

    // Set the desired x position at the end of what was inserted
    let xpt = xplustabs();
    with_state_mut(|s| {
        if let Some(ref mut of) = s.openfile {
            of.placewewant = xpt;
        }
    });

    if !writable {
        statusline(
            MessageType::Alert,
            &format!("File '{}' is unwritable", printable_path(filename)),
        );
    } else {
        let zero = ISSET!(ZERO);
        let minibar = ISSET!(MINIBAR);
        let we_are_running = state().we_are_running;
        if (zero || minibar) && !(we_are_running && undoable) {
            // No blurb for new buffers with --zero or --mini
        } else {
            #[cfg(not(feature = "tiny"))]
            if format == FormatType::DosFile {
                let msg = if num_lines == 1 {
                    format!("Read {} line (converted from DOS format)", num_lines)
                } else {
                    format!("Read {} lines (converted from DOS format)", num_lines)
                };
                statusline(MessageType::Remark, &msg);
            } else {
                let msg = if num_lines == 1 {
                    format!("Read {} line", num_lines)
                } else {
                    format!("Read {} lines", num_lines)
                };
                statusline(MessageType::Remark, &msg);
            }
            #[cfg(feature = "tiny")]
            {
                let msg = if num_lines == 1 {
                    format!("Read {} line", num_lines)
                } else {
                    format!("Read {} lines", num_lines)
                };
                statusline(MessageType::Remark, &msg);
            }
        }
    }

    state_mut().report_size = true;

    // If we inserted less than a screenful, don't center the cursor.
    if undoable && less_than_a_screenful(was_lineno, was_leftedge) {
        state_mut().focusing = false;
        #[cfg(feature = "color")]
        with_state_mut(|s| s.perturbed = true);
    } else if undoable {
        #[cfg(feature = "color")]
        with_state_mut(|s| s.recook = true);
    }

    #[cfg(not(feature = "tiny"))]
    {
        if undoable {
            update_undo(UndoType::Insert);
        }
        let make_it_unix = ISSET!(MAKE_IT_UNIX);
        with_state_mut(|s| {
            if let Some(ref mut of) = s.openfile {
                if make_it_unix {
                    of.fmt = FormatType::NixFile;
                } else if of.fmt == FormatType::Unspecified {
                    of.fmt = format;
                }
            }
        });
    }
    true
}

// ---------------------------------------------------------------------------
// open_file_impl — open the file with the given name
// C: int open_file(const char *filename, bool new_one, FILE **f)
// Returns 0=new file, -1=failure, or the file descriptor on success.
// ---------------------------------------------------------------------------
pub fn open_file_impl(filename: &Path, new_one: bool, out_file: &mut Option<File>) -> i32 {
    // Use the name as given when its absolute form is of no use, for example
    // because some directory above it may not be read.
    let resolved: PathBuf = get_full_path_buf(filename)
        .filter(|full| path_info(full).is_ok())
        .unwrap_or_else(|| filename.to_path_buf());

    // Check if it's a FIFO
    #[cfg(not(feature = "tiny"))]
    {
        if let Ok(info) = path_info(&resolved) {
            if info.is_fifo {
                statusbar("Reading from FIFO...");
            }
        }
        block_sigwinch(true);
        install_handler_for_Ctrl_C();
    }

    // Open the file
    // This is the authority-bearing read.  When operating-directory mode is
    // active it resolves and opens beneath the retained root in one operation;
    // the earlier display/metadata checks are never trusted for confinement.
    let open_result = open_path(&resolved);

    #[cfg(not(feature = "tiny"))]
    {
        restore_handler_for_Ctrl_C();
        block_sigwinch(false);
    }

    match open_result {
        Err(e) => {
            let err_kind = e.kind();
            if err_kind == io::ErrorKind::NotFound && new_one {
                statusline(MessageType::Remark, "New File");
                0
            } else if err_kind == io::ErrorKind::NotFound {
                statusline(
                    MessageType::Alert,
                    &format!("File '{}' not found", printable_path(filename)),
                );
                -1
            } else if err_kind == io::ErrorKind::Interrupted {
                statusline(MessageType::Alert, "Interrupted");
                -1
            } else {
                statusline(
                    MessageType::Alert,
                    &format!("Error reading {}: {}", printable_path(filename), e),
                );
                -1
            }
        }
        Ok(f) => {
            // Get the file descriptor
            #[cfg(unix)]
            {
                use std::os::unix::io::AsRawFd;
                let _fd = f.as_raw_fd();
            }

            let zero = ISSET!(ZERO);
            let we_are_running = state().we_are_running;
            if !zero || we_are_running {
                statusbar("Reading...");
            }

            // Store file handle; we use fd 1 to signal success (actual fd varies)
            *out_file = Some(f);
            1 // signal success; caller uses the file handle
        }
    }
}

// ---------------------------------------------------------------------------
// get_next_filename — return the first available extension of a filename
// C: char *get_next_filename(const char *name, const char *suffix)
// ---------------------------------------------------------------------------
pub fn get_next_filename_path(name: impl AsRef<Path>, suffix: &str) -> PathBuf {
    let mut base_name = name.as_ref().as_os_str().to_os_string();
    base_name.push(suffix);
    let base = PathBuf::from(base_name);

    match path_exists_nofollow(&base) {
        Ok(false) => return base,
        Ok(true) => {}
        Err(_) => return PathBuf::new(),
    }

    for i in 1u64..100_000 {
        let mut candidate_name = base.as_os_str().to_os_string();
        candidate_name.push(format!(".{i}"));
        let candidate = PathBuf::from(candidate_name);
        match path_exists_nofollow(&candidate) {
            Ok(false) => return candidate,
            Ok(true) => {}
            Err(_) => return PathBuf::new(),
        }
    }

    PathBuf::new()
}

// ---------------------------------------------------------------------------
// Process / fork / pipe support (!NANO_TINY)
// ---------------------------------------------------------------------------

#[cfg(not(feature = "tiny"))]
use std::sync::atomic::{AtomicI32, Ordering};

#[cfg(not(feature = "tiny"))]
static PID_OF_COMMAND: AtomicI32 = AtomicI32::new(-1);
#[cfg(not(feature = "tiny"))]
static PID_OF_SENDER: AtomicI32 = AtomicI32::new(-1);
#[cfg(not(feature = "tiny"))]
static SHOULD_PIPE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

#[cfg(all(not(feature = "tiny"), unix))]
struct CommandSession {
    old_sigint: libc::sigaction,
    old_termios: Option<libc::termios>,
    terminal_was_left: bool,
}

#[cfg(all(not(feature = "tiny"), unix))]
impl CommandSession {
    fn start(leave_terminal: bool) -> io::Result<Self> {
        let mut old_sigint: libc::sigaction = unsafe { std::mem::zeroed() };
        if unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut old_sigint) } != 0 {
            return Err(io::Error::last_os_error());
        }

        let mut termios: libc::termios = unsafe { std::mem::zeroed() };
        let old_termios = if unsafe { libc::tcgetattr(libc::STDIN_FILENO, &mut termios) } == 0 {
            Some(termios)
        } else {
            None
        };

        if leave_terminal {
            crate::nano::restore_terminal();
        }

        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = cancel_command_trampoline as *const () as libc::sighandler_t;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        action.sa_flags = 0;
        if unsafe { libc::sigaction(libc::SIGINT, &action, std::ptr::null_mut()) } != 0 {
            if leave_terminal {
                terminal_init();
            }
            return Err(io::Error::last_os_error());
        }

        enable_kb_interrupt();
        Ok(Self {
            old_sigint,
            old_termios,
            terminal_was_left: leave_terminal,
        })
    }

    fn resume_editor_terminal(&mut self) {
        if self.terminal_was_left {
            terminal_init();
            // The alternate screen starts out empty.
            crate::winio::titlebar(None);
            state_mut().refresh_needed = true;
            self.terminal_was_left = false;
        }
    }
}

#[cfg(all(not(feature = "tiny"), unix))]
impl Drop for CommandSession {
    fn drop(&mut self) {
        PID_OF_COMMAND.store(-1, Ordering::SeqCst);
        PID_OF_SENDER.store(-1, Ordering::SeqCst);
        SHOULD_PIPE.store(false, Ordering::SeqCst);

        unsafe {
            libc::sigaction(libc::SIGINT, &self.old_sigint, std::ptr::null_mut());
        }
        self.resume_editor_terminal();
        if let Some(settings) = self.old_termios.as_ref() {
            unsafe {
                libc::tcsetattr(libc::STDIN_FILENO, libc::TCSANOW, settings);
            }
        }
    }
}

/* C: void cancel_the_command(int signal)
 * Send an unconditional kill signal to the running external command. */
#[cfg(not(feature = "tiny"))]
pub fn cancel_the_command(_signal: i32) {
    #[cfg(unix)]
    {
        let pid_cmd = PID_OF_COMMAND.load(Ordering::SeqCst);
        let pid_snd = PID_OF_SENDER.load(Ordering::SeqCst);
        let piping = SHOULD_PIPE.load(Ordering::SeqCst);

        if pid_cmd > 0 {
            unsafe {
                // The command is its own process group, so descendants do not
                // survive a cancelled shell.  Fall back to the leader in case
                // setpgid lost a short spawn race.
                if libc::kill(-pid_cmd, libc::SIGKILL) != 0 {
                    libc::kill(pid_cmd, libc::SIGKILL);
                }
            }
        }
        if piping && pid_snd > 0 {
            unsafe {
                libc::kill(pid_snd, libc::SIGKILL);
            }
        }
    }
    #[cfg(not(unix))]
    {
        // No-op on non-Unix platforms
    }
}

#[cfg(all(not(feature = "tiny"), unix))]
extern "C" fn cancel_command_trampoline(signal: libc::c_int) {
    cancel_the_command(signal);
}

#[cfg(all(not(feature = "tiny"), unix))]
fn wait_for_command(pid: libc::pid_t) -> io::Result<i32> {
    let mut status = 0;
    loop {
        let result = unsafe { libc::waitpid(pid, &mut status, 0) };
        if result == pid {
            return Ok(status);
        }
        if result < 0 {
            let error = io::Error::last_os_error();
            if error.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(error);
        }
    }
}

/* C: void send_data(const linestruct *line, int fd)
 * Send the text that starts at the given line to file descriptor fd. */
#[cfg(not(feature = "tiny"))]
pub fn send_data(line: Option<LinePtr>, fd: i32) {
    #[cfg(unix)]
    {
        use std::os::unix::io::FromRawFd;
        let mut tube = unsafe { File::from_raw_fd(fd) };

        let mut current = line;
        while let Some(node) = current {
            let (data, has_next) = {
                let b = node.borrow();
                (b.data.clone(), b.next.is_some())
            };

            // Don't write a final empty line
            let next_node = node.borrow().next.clone();
            if next_node.is_none() && data.is_empty() {
                break;
            }

            // Recode LF as NUL before writing
            let recoded: Vec<u8> = data.external_bytes().collect();
            if tube.write_all(&recoded).is_err() {
                std::process::exit(5);
            }

            if has_next {
                if tube.write_all(b"\n").is_err() {
                    std::process::exit(6);
                }
            }

            current = node.borrow().next.clone();
        }
        // Don't close here — the fd will be closed by the OS when the process exits
        std::mem::forget(tube);
    }
    #[cfg(not(unix))]
    {
        // No-op on non-Unix platforms
    }
}

#[cfg(not(feature = "tiny"))]
fn append_pipe_text(output: &mut Vec<u8>, text: &[u8]) {
    output.extend(
        text.iter()
            .map(|&byte| if byte == b'\n' { 0 } else { byte }),
    );
}

/// What to put between the lines that a command gets to read.  Many programs on
/// Windows find the end of a line only when there is a CR, so there the text goes
/// out the way it would be saved.
#[cfg(not(feature = "tiny"))]
fn piped_line_separator(format: FormatType) -> &'static [u8] {
    if cfg!(windows) {
        separator_for_format(format)
    } else {
        b"\n"
    }
}

/// Append the region between (top, top_x) and (bottom, bottom_x) to the
/// piped input, recoding embedded newlines like the line walker does.
#[cfg(not(feature = "tiny"))]
fn append_marked_region(
    output: &mut Vec<u8>,
    top: &LinePtr,
    top_x: usize,
    bottom: &LinePtr,
    bottom_x: usize,
    separator: &[u8],
) {
    let mut line = Some(top.clone());
    while let Some(node) = line {
        let is_top = node == *top;
        let is_bottom = node == *bottom;
        let (data, next) = {
            let borrowed = node.borrow();
            (borrowed.data.clone(), borrowed.next.clone())
        };
        let start = if is_top { top_x } else { 0 };
        let end = if is_bottom { bottom_x } else { data.len() };
        if let Some(segment) = data.get(start..end) {
            append_pipe_text(output, segment);
        }
        if is_bottom {
            break;
        }
        output.extend_from_slice(separator);
        line = next;
    }
}

/// Append the whole buffer (up to the final magic line) to the piped input.
#[cfg(not(feature = "tiny"))]
fn append_whole_buffer(output: &mut Vec<u8>, filetop: &LinePtr, separator: &[u8]) {
    let mut line = Some(filetop.clone());
    while let Some(node) = line {
        let (data, next) = {
            let borrowed = node.borrow();
            (borrowed.data.clone(), borrowed.next.clone())
        };
        if next.is_none() && data.is_empty() {
            break;
        }
        append_pipe_text(output, &data);
        if next.is_some() {
            output.extend_from_slice(separator);
        }
        line = next;
    }
}

/// Order two (line, x) positions: earlier line first, earlier column on a tie.
#[cfg(all(not(feature = "tiny"), feature = "multibuffer"))]
fn order_positions(a: (LinePtr, usize), b: (LinePtr, usize)) -> (LinePtr, usize, LinePtr, usize) {
    let a_lineno = a.0.borrow().lineno;
    let b_lineno = b.0.borrow().lineno;
    if a_lineno < b_lineno || (a_lineno == b_lineno && a.1 <= b.1) {
        (a.0, a.1, b.0, b.1)
    } else {
        (b.0, b.1, a.0, a.1)
    }
}

#[cfg(not(feature = "tiny"))]
fn command_input_snapshot() -> Vec<u8> {
    let mut output = Vec::new();

    // In multibuffer mode the current buffer is the fresh, blank output
    // target that was just opened; C pipes the input from openfile->prev
    // instead -- its marked region, or its whole text when unmarked
    // (C files.c:1045-1053).
    #[cfg(feature = "multibuffer")]
    let from_prev = ISSET!(NEW_BUFFER);
    #[cfg(not(feature = "multibuffer"))]
    let from_prev = false;

    #[cfg(feature = "multibuffer")]
    if from_prev {
        let source = with_state(|s| {
            let prev = s.buffer_ring.back()?;
            Some((
                prev.mark.clone(),
                prev.mark_x,
                prev.current.clone(),
                prev.current_x,
                prev.filetop.clone(),
                piped_line_separator(prev.fmt),
            ))
        });
        let Some((mark, mark_x, current, current_x, filetop, separator)) = source else {
            return output;
        };
        let Some(filetop) = filetop else {
            return output;
        };

        match mark {
            None => append_whole_buffer(&mut output, &filetop, separator),
            Some(mark_line) => {
                let Some(current) = current else {
                    return output;
                };
                let (top, top_x, bottom, bottom_x) =
                    order_positions((mark_line, mark_x), (current, current_x));
                append_marked_region(&mut output, &top, top_x, &bottom, bottom_x, separator);
            }
        }
        return output;
    }

    let (marked, format) = with_state(|s| {
        s.openfile
            .as_ref()
            .map_or((false, FormatType::Unspecified), |buffer| {
                (buffer.mark.is_some(), buffer.fmt)
            })
    });
    let separator = piped_line_separator(format);

    if marked {
        let mut top = None;
        let mut top_x = 0;
        let mut bottom = None;
        let mut bottom_x = 0;
        get_region(&mut top, &mut top_x, &mut bottom, &mut bottom_x);
        let (top, bottom) = match (top, bottom) {
            (Some(top), Some(bottom)) => (top, bottom),
            _ => return output,
        };
        append_marked_region(&mut output, &top, top_x, &bottom, bottom_x, separator);
        return output;
    }

    if let Some(filetop) = with_state(|s| {
        s.openfile
            .as_ref()
            .and_then(|buffer| buffer.filetop.clone())
    }) {
        append_whole_buffer(&mut output, &filetop, separator);
    }
    output
}

#[cfg(all(not(feature = "tiny"), unix))]
fn send_snapshot(data: &[u8], fd: i32) -> ! {
    use std::os::unix::io::FromRawFd;

    let mut pipe = unsafe { File::from_raw_fd(fd) };
    let status = if pipe.write_all(data).is_ok() { 0 } else { 5 };
    drop(pipe);
    unsafe { libc::_exit(status) }
}

/// How a command that nano ran for the user has ended.
#[cfg(not(feature = "tiny"))]
struct CommandOutcome {
    cancelled: bool,
    succeeded: bool,
    /// Whether the command accepted all the text that it was to be given.
    input_was_sent: bool,
    /// Whether its output is in the buffer, and has to go when something failed.
    output_was_ingrafted: bool,
    /// What a command that is not a filter said about its failure.
    complaint: String,
}

/// Where a filter leaves its output.  The document gets replaced only after the
/// filter has succeeded.
#[cfg(not(feature = "tiny"))]
struct FilterStaging {
    output: tempfile::NamedTempFile,
    diagnostics: tempfile::NamedTempFile,
}

#[cfg(not(feature = "tiny"))]
impl FilterStaging {
    fn set_up() -> Option<Self> {
        let create = |purpose: &str| {
            tempfile::NamedTempFile::new()
                .map_err(|error| {
                    statusline(
                        MessageType::Alert,
                        &format!("Could not create filter {}: {}", purpose, error),
                    );
                })
                .ok()
        };
        Some(Self {
            output: create("output")?,
            diagnostics: create("diagnostics")?,
        })
    }

    /// The first line of what the filter wrote to its standard error.
    fn complaint(&mut self) -> String {
        let mut bytes = Vec::new();
        let diagnostics = self.diagnostics.as_file_mut();
        let _ = diagnostics.seek(SeekFrom::Start(0));
        let _ = diagnostics.take(16 * 1024).read_to_end(&mut bytes);
        let text = String::from_utf8_lossy(&bytes);
        text.lines().next().unwrap_or("---").to_string()
    }
}

/// Try to extract an error message from the inserted output of a command.
#[cfg(all(not(feature = "tiny"), unix))]
fn complaint_in_buffer() -> String {
    with_state(|s| {
        s.openfile
            .as_ref()
            .and_then(|of| of.current.as_ref())
            .and_then(|c| {
                let b = c.borrow();
                b.prev.as_ref().and_then(|pw| pw.upgrade()).map(|prev| {
                    let pb = prev.borrow();
                    if let Some(pos) = pb
                        .data
                        .as_bytes()
                        .windows(2)
                        .position(|window| window == b": ")
                    {
                        String::from_utf8_lossy(&pb.data.as_bytes()[pos + 2..]).into_owned()
                    } else {
                        "---".to_string()
                    }
                })
            })
            .unwrap_or_else(|| "---".to_string())
    })
}

/// Run a command in the shell, and feed it the input, if there is any.  The
/// output goes to the staging files, or else into the buffer, or, when it is not
/// to be captured, to the terminal.  Returns None when the command did not run,
/// after having told why.
#[cfg(all(not(feature = "tiny"), unix))]
fn run_command(
    command: &str,
    input: Option<Vec<u8>>,
    staging: Option<&FilterStaging>,
    capture_output: bool,
) -> Option<CommandOutcome> {
    use std::os::unix::io::{AsRawFd, FromRawFd};

    let should_pipe = input.is_some();
    let filter_mode = staging.is_some();

    SHOULD_PIPE.store(should_pipe, Ordering::SeqCst);

    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".to_string());

    // Non-filter commands stream captured output directly into the editor.
    let (from_read_fd, from_write_fd) = if filter_mode {
        (-1, -1)
    } else {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            statusline(
                MessageType::Alert,
                &format!("Could not create pipe: {}", io::Error::last_os_error()),
            );
            return None;
        }
        (fds[0], fds[1])
    };

    // Create to_fd pipe (input to command) if piping
    let (to_read_fd, to_write_fd) = if should_pipe {
        let mut fds = [0i32; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } < 0 {
            statusline(
                MessageType::Alert,
                &format!("Could not create pipe: {}", io::Error::last_os_error()),
            );
            if !filter_mode {
                unsafe {
                    libc::close(from_read_fd);
                    libc::close(from_write_fd);
                }
            }
            return None;
        }
        (fds[0], fds[1])
    } else {
        (-1, -1)
    };

    statusbar("Executing...");
    let mut session = match CommandSession::start(!capture_output) {
        Ok(session) => session,
        Err(error) => {
            statusline(
                MessageType::Alert,
                &format!("Could not prepare command session: {}", error),
            );
            unsafe {
                if !filter_mode {
                    libc::close(from_read_fd);
                    libc::close(from_write_fd);
                }
                if should_pipe {
                    libc::close(to_read_fd);
                    libc::close(to_write_fd);
                }
            }
            return None;
        }
    };

    // Fork the child process
    let pid = unsafe { libc::fork() };
    if pid == 0 {
        // Child process
        unsafe {
            libc::setpgid(0, 0);
            libc::signal(libc::SIGINT, libc::SIG_DFL);
            libc::signal(libc::SIGQUIT, libc::SIG_DFL);
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
            if filter_mode {
                libc::dup2(
                    staging.unwrap().output.as_file().as_raw_fd(),
                    libc::STDOUT_FILENO,
                );
                libc::dup2(
                    staging.unwrap().diagnostics.as_file().as_raw_fd(),
                    libc::STDERR_FILENO,
                );
            } else {
                libc::close(from_read_fd);
                if capture_output {
                    libc::dup2(from_write_fd, libc::STDOUT_FILENO);
                }
                libc::dup2(from_write_fd, libc::STDERR_FILENO);
                libc::close(from_write_fd);
            }

            if should_pipe {
                libc::dup2(to_read_fd, libc::STDIN_FILENO);
                libc::close(to_read_fd);
                libc::close(to_write_fd);
            }

            let shell_cstr = std::ffi::CString::new(shell.as_str()).unwrap();
            let shell_tail = std::ffi::CString::new(crate::utils::tail(&shell)).unwrap();
            let minus_c = std::ffi::CString::new("-c").unwrap();
            let cmd_cstr = std::ffi::CString::new(command).unwrap();

            libc::execl(
                shell_cstr.as_ptr(),
                shell_tail.as_ptr(),
                minus_c.as_ptr(),
                cmd_cstr.as_ptr(),
                std::ptr::null::<libc::c_char>(),
            );
            libc::_exit(6);
        }
    }

    // Parent
    if !filter_mode {
        unsafe {
            libc::close(from_write_fd);
        }
    }

    if pid < 0 {
        statusline(
            MessageType::Alert,
            &format!("Could not fork: {}", io::Error::last_os_error()),
        );
        if !filter_mode {
            unsafe {
                libc::close(from_read_fd);
            }
        }
        if should_pipe {
            unsafe {
                libc::close(to_read_fd);
                libc::close(to_write_fd);
            }
        }
        return None;
    }

    PID_OF_COMMAND.store(pid, Ordering::SeqCst);
    unsafe {
        // Also set the group from the parent to close the child-side race.
        libc::setpgid(pid, pid);
    }

    // If the command starts with "|", pipe buffer or region to the command.
    let pid_sender;
    if should_pipe {
        pid_sender = unsafe { libc::fork() };
        if pid_sender == 0 {
            // Child sender process
            unsafe {
                libc::signal(libc::SIGINT, libc::SIG_DFL);
                libc::signal(libc::SIGQUIT, libc::SIG_DFL);
                libc::close(to_read_fd);
            }
            send_snapshot(input.as_deref().unwrap_or_default(), to_write_fd);
        }

        if pid_sender < 0 {
            statusline(
                MessageType::Alert,
                &format!("Could not fork: {}", io::Error::last_os_error()),
            );
        }

        if pid_sender > 0 {
            PID_OF_SENDER.store(pid_sender, Ordering::SeqCst);
        }
        unsafe {
            libc::close(to_read_fd);
            libc::close(to_write_fd);
        }
    } else {
        pid_sender = -1;
    }

    // Ordinary execute commands insert their output.  Filters keep stdout
    // staged until the child and input-sender have both succeeded.
    let mut output_was_ingrafted = false;
    let mut held_back = Vec::new();
    if !filter_mode {
        let mut stream = unsafe { File::from_raw_fd(from_read_fd) };
        if capture_output {
            output_was_ingrafted = read_file_impl(stream, false, "pipe", true);
        } else {
            // The screen belongs to the command now, so report on this later.
            let _ = stream.read_to_end(&mut held_back);
        }
    }

    // Wait for processes
    let (command_status, command_waited) = match wait_for_command(pid) {
        Ok(status) => (status, true),
        Err(error) => {
            statusline(
                MessageType::Alert,
                &format!("Could not wait for command: {}", error),
            );
            (0, false)
        }
    };

    let mut sender_status: i32 = 0;
    let mut sender_waited = !should_pipe;
    if should_pipe && pid_sender > 0 {
        match wait_for_command(pid_sender) {
            Ok(status) => {
                sender_status = status;
                sender_waited = true;
            }
            Err(error) => statusline(
                MessageType::Alert,
                &format!("Could not wait for pipe sender: {}", error),
            ),
        }
    }

    session.resume_editor_terminal();
    drop(session);
    if !capture_output {
        output_was_ingrafted = read_file_impl(io::Cursor::new(held_back), false, "pipe", true);
    }

    // Check exit status
    let cmd_ok =
        command_waited && libc::WIFEXITED(command_status) && libc::WEXITSTATUS(command_status) == 0;
    let cmd_signaled = libc::WIFSIGNALED(command_status);
    let sender_ok = !should_pipe
        || (pid_sender > 0
            && sender_waited
            && libc::WIFEXITED(sender_status)
            && libc::WEXITSTATUS(sender_status) == 0);

    Some(CommandOutcome {
        cancelled: cmd_signaled,
        succeeded: cmd_ok,
        input_was_sent: sender_ok,
        output_was_ingrafted,
        complaint: if cmd_ok || filter_mode {
            String::new()
        } else {
            complaint_in_buffer()
        },
    })
}

/// Pick the most telling line from the output of a command that failed: the last
/// one.  But when cmd.exe does not know a command, it says so in two lines, and
/// the second makes no sense on its own.
#[cfg(all(not(feature = "tiny"), any(windows, test)))]
fn complaint_in_output(output: &[u8]) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let Some(last) = lines.last() else {
        return "---".to_string();
    };
    match last.split_once(": ") {
        Some((_, message)) => message.to_string(),
        None if lines.len() == 2 => lines[0].to_string(),
        None => last.to_string(),
    }
}

/// The counterpart of the above for Windows, where there is no fork().  A thread
/// feeds the command, and output goes into the buffer only when all went well.
#[cfg(all(not(feature = "tiny"), windows))]
fn run_command(
    command: &str,
    input: Option<Vec<u8>>,
    staging: Option<&FilterStaging>,
    capture_output: bool,
) -> Option<CommandOutcome> {
    use crate::winproc::{ConsoleSession, shell_command, spawn_in_job};

    statusbar("Executing...");
    let session = ConsoleSession::start(!capture_output);

    let result = (|| {
        let mut shell = shell_command(command)?;
        let mut from_command = None;
        if let Some(staging) = staging {
            shell.stdout(staging.output.as_file().try_clone()?);
            shell.stderr(staging.diagnostics.as_file().try_clone()?);
        } else {
            let (reader, writer) = io::pipe()?;
            if capture_output {
                shell.stdout(writer.try_clone()?);
            }
            shell.stderr(writer);
            from_command = Some(reader);
        }

        let mut to_command = None;
        if input.is_some() {
            let (reader, writer) = io::pipe()?;
            shell.stdin(reader);
            to_command = Some(writer);
        } else {
            // The command must not take the keys that are meant for the editor.
            shell.stdin(std::process::Stdio::null());
        }

        let mut child = spawn_in_job(&mut shell)?;
        // Close our copies of the pipe ends that the command is using.
        drop(shell);

        let sender = input
            .zip(to_command)
            .map(|(text, mut tube)| std::thread::spawn(move || tube.write_all(&text).is_ok()));
        let mut output = Vec::new();
        if let Some(mut reader) = from_command {
            reader.read_to_end(&mut output)?;
        }
        let succeeded = child.wait()?.success();
        let input_was_sent = sender.is_none_or(|thread| thread.join().unwrap_or(false));
        Ok::<_, io::Error>((succeeded, input_was_sent, output))
    })();

    let cancelled = session.was_cancelled();
    drop(session);

    let (succeeded, input_was_sent, output) = match result {
        Ok(result) => result,
        Err(error) => {
            statusline(
                MessageType::Alert,
                &format!("Could not run command: {}", error),
            );
            return None;
        }
    };
    let all_went_well = succeeded && input_was_sent && !cancelled;
    Some(CommandOutcome {
        cancelled,
        succeeded,
        input_was_sent,
        output_was_ingrafted: staging.is_none()
            && all_went_well
            && read_file_impl(io::Cursor::new(&output), false, "pipe", true),
        complaint: complaint_in_output(&output),
    })
}

#[cfg(all(not(feature = "tiny"), not(any(unix, windows))))]
fn run_command(
    _command: &str,
    _input: Option<Vec<u8>>,
    _staging: Option<&FilterStaging>,
    _capture_output: bool,
) -> Option<CommandOutcome> {
    statusline(
        MessageType::Alert,
        "Command execution not supported on this platform",
    );
    None
}

/* C: void execute_command(const char *command)
 * Execute the given command in a shell. */
#[cfg(not(feature = "tiny"))]
pub fn execute_command(command: &str) {
    // One leading pipe symbol means: replace the text with what the command
    // makes of it.  Two mean: let the output go to the terminal.
    let (should_pipe, capture_output, command) = if let Some(rest) = command.strip_prefix("||") {
        (true, false, rest)
    } else if let Some(rest) = command.strip_prefix('|') {
        (true, true, rest)
    } else {
        (false, true, command)
    };
    let filter_mode = should_pipe && capture_output;

    let was_lineno = with_state(|s| {
        s.openfile
            .as_ref()
            .filter(|buffer| buffer.mark.is_none())
            .and_then(|buffer| buffer.current.as_ref())
            .map(|line| line.borrow().lineno)
    });
    let input_was_marked = should_pipe
        && with_state(|s| {
            s.openfile
                .as_ref()
                .and_then(|buffer| buffer.mark.as_ref())
                .is_some()
        });
    let input = should_pipe.then(command_input_snapshot);

    let mut staging = None;
    if filter_mode {
        staging = FilterStaging::set_up();
        if staging.is_none() {
            return;
        }
    }

    let Some(outcome) = run_command(command, input, staging.as_ref(), capture_output) else {
        return;
    };

    if outcome.cancelled {
        statusline(MessageType::Alert, "Cancelled");
    } else if !outcome.succeeded {
        let complaint = match staging.as_mut() {
            Some(staging) => staging.complaint(),
            None => outcome.complaint,
        };
        statusline(MessageType::Alert, &format!("Error: {}", complaint));
    } else if !outcome.input_was_sent {
        statusline(MessageType::Alert, "Piping failed");
    } else if let Some(staging) = staging.as_ref() {
        let output_path = staging.output.path().to_string_lossy().into_owned();
        let action = if input_was_marked {
            UndoType::Cut
        } else {
            UndoType::CutToEof
        };
        if crate::text::replace_buffer(&output_path, action, "filtering") {
            if let Some(lineno) = was_lineno {
                crate::search::goto_line_posx(lineno, 0);
            }
            update_undo(UndoType::CoupleEnd);
        } else {
            statusline(MessageType::Alert, "Could not apply filter output");
        }
    }

    // If there was an error, undo and discard what the command did.
    let last_msg = state().lastmessage;
    if outcome.output_was_ingrafted && last_msg == MessageType::Alert {
        do_undo();
        let current_undo = with_state(|s| {
            s.openfile
                .as_ref()
                .map(|of| of.current_undo)
                .unwrap_or(std::ptr::null_mut())
        });
        discard_until(current_undo);
    }
}

// ---------------------------------------------------------------------------
// insert_a_file_or — insert a file or execute a command
// C: void insert_a_file_or(bool execute)
// ---------------------------------------------------------------------------
pub fn insert_a_file_or(execute: bool) {
    let mut execute = execute;
    let mut response: i32;
    let mut given = String::new();

    #[cfg(feature = "multibuffer")]
    let was_multibuffer = ISSET!(NEW_BUFFER);

    state_mut().as_an_at = false;
    state_mut().ran_a_tool = false;

    #[cfg(not(feature = "tiny"))]
    {
        if execute {
            let foretext = state().foretext.clone().unwrap_or_default();
            if !foretext.is_empty() {
                given = foretext;
            }
        }
    }

    loop {
        let msg: &str;

        #[cfg(not(feature = "tiny"))]
        if execute {
            #[cfg(feature = "multibuffer")]
            if ISSET!(NEW_BUFFER) {
                msg = "Command to execute in new buffer";
            } else {
                msg = "Command to execute";
            }
            #[cfg(not(feature = "multibuffer"))]
            {
                msg = "Command to execute";
            }
        } else {
            #[cfg(feature = "multibuffer")]
            if ISSET!(NEW_BUFFER) {
                #[cfg(not(feature = "tiny"))]
                if ISSET!(NO_CONVERT) {
                    msg = "File to read unconverted into new buffer [from %s]";
                } else {
                    msg = "File to read into new buffer [from %s]";
                }
                #[cfg(feature = "tiny")]
                {
                    msg = "File to read into new buffer [from %s]";
                }
            } else {
                #[cfg(not(feature = "tiny"))]
                if ISSET!(NO_CONVERT) {
                    msg = "File to insert unconverted [from %s]";
                } else {
                    msg = "File to insert [from %s]";
                }
                #[cfg(feature = "tiny")]
                {
                    msg = "File to insert [from %s]";
                }
            }
            #[cfg(not(feature = "multibuffer"))]
            {
                #[cfg(not(feature = "tiny"))]
                if ISSET!(NO_CONVERT) {
                    msg = "File to insert unconverted [from %s]";
                } else {
                    msg = "File to insert [from %s]";
                }
                #[cfg(feature = "tiny")]
                {
                    msg = "File to insert [from %s]";
                }
            }
        }
        #[cfg(feature = "tiny")]
        {
            msg = "File to insert [from %s]";
        }

        state_mut().present_path = Some("./".to_string());

        let menu = if execute { MEXECUTE } else { MINSERTFILE };
        let operating_dir_str = with_state(|s| {
            #[cfg(feature = "operatingdir")]
            {
                s.operating_dir.clone()
            }
            #[cfg(not(feature = "operatingdir"))]
            {
                None::<String>
            }
        });

        let prompt_default = operating_dir_str.as_deref().unwrap_or("./");
        response = do_prompt(
            menu,
            &given,
            if execute {
                Some(crate::history::HistoryKind::Execute)
            } else {
                None
            },
            edit_refresh,
            &msg.replace("%s", prompt_default),
        );

        let ran = state().ran_a_tool;
        let multibuf = ISSET!(NEW_BUFFER);

        if response == -1 || (response == -2 && !multibuf) {
            statusbar("Cancelled");
            break;
        }

        let was_lineno = with_state(|s| {
            s.openfile
                .as_ref()
                .and_then(|of| of.current.as_ref())
                .map(|c| c.borrow().lineno)
                .unwrap_or(0)
        });
        let was_x = with_state(|s| s.openfile.as_ref().map(|of| of.current_x).unwrap_or(0));

        let answer = state().answer.clone();
        given = answer.clone();

        if ran {
            break;
        }

        let function = func_from_key(response);

        // Handle function keys
        #[cfg(feature = "multibuffer")]
        if function == Some(crate::global::flip_newbuffer as FuncPtr) {
            if !ISSET!(VIEW_MODE) {
                TOGGLE!(NEW_BUFFER);
            } else {
                beep();
            }
            continue;
        }

        #[cfg(not(feature = "tiny"))]
        {
            if function == Some(crate::global::flip_convert as FuncPtr) {
                TOGGLE!(NO_CONVERT);
                continue;
            }
            if function == Some(crate::global::flip_execute as FuncPtr) {
                execute = !execute;
                continue;
            }
            if function == Some(crate::global::flip_pipe as FuncPtr) {
                add_or_remove_pipe_symbol_from_answer();
                let new_answer = state().answer.clone();
                given = new_answer;
                continue;
            }
        }

        #[cfg(feature = "browser")]
        {
            if function == Some(crate::global::to_files as FuncPtr) {
                if let Some(chosen) = browse_in(&answer) {
                    state_mut().answer = chosen.clone();
                    response = 0;
                } else {
                    continue;
                }
            }
        }

        // If we don't have a file yet, go back to the prompt.
        let multibuf2 = ISSET!(NEW_BUFFER);
        if response != 0 && (!multibuf2 || response != -2) {
            continue;
        }

        let final_answer = state().answer.clone();

        #[cfg(not(feature = "tiny"))]
        if execute {
            #[cfg(feature = "multibuffer")]
            if ISSET!(NEW_BUFFER) {
                open_buffer_impl("", true);
            }

            if !final_answer.is_empty() {
                execute_command(&final_answer);
                #[cfg(feature = "histories")]
                {
                    let mut exec_hist_local = state().execute_history.clone();
                    update_history(&mut exec_hist_local, &final_answer, PRUNE_DUPLICATE);
                    state_mut().execute_history = exec_hist_local;
                }
            }

            #[cfg(feature = "multibuffer")]
            if ISSET!(NEW_BUFFER) {
                with_state_mut(|s| {
                    if let Some(ref mut of) = s.openfile {
                        let filetop = of.filetop.clone();
                        of.current = filetop;
                        of.current_x = 0;
                        of.placewewant = 0;
                    }
                });
                set_modified();
            }
        } else {
            open_buffer_impl(&final_answer, ISSET!(NEW_BUFFER));
        }

        #[cfg(feature = "multibuffer")]
        if ISSET!(NEW_BUFFER) {
            #[cfg(feature = "histories")]
            if ISSET!(POSITIONLOG) {
                #[cfg(not(feature = "tiny"))]
                if !execute {
                    restore_cursor_position_if_any();
                }
                #[cfg(feature = "tiny")]
                restore_cursor_position_if_any();
            }
            prepare_for_display();
        } else {
            let cur_lineno = with_state(|s| {
                s.openfile
                    .as_ref()
                    .and_then(|of| of.current.as_ref())
                    .map(|c| c.borrow().lineno)
                    .unwrap_or(0)
            });
            let cur_x = with_state(|s| s.openfile.as_ref().map(|of| of.current_x).unwrap_or(0));
            if cur_lineno != was_lineno || cur_x != was_x {
                set_modified();
            }
            state_mut().refresh_needed = true;
        }

        break;
    }

    #[cfg(feature = "multibuffer")]
    if was_multibuffer {
        SET!(NEW_BUFFER);
    } else {
        UNSET!(NEW_BUFFER);
    }
}

/* C: void do_insertfile(void)
 * If the current mode of operation allows it, go insert a file. */
pub fn do_insertfile() {
    if !in_restricted_mode() {
        insert_a_file_or(false);
    }
}

/* C: void do_execute(void)
 * If the current mode of operation allows it, go prompt for a command. */
#[cfg(not(feature = "tiny"))]
pub fn do_execute() {
    if !in_restricted_mode() {
        insert_a_file_or(true);
    }
}

// ---------------------------------------------------------------------------
// get_full_path — return the canonical absolute path
// C: char *get_full_path(const char *origpath)
// ---------------------------------------------------------------------------
pub fn get_full_path_buf(origpath: &Path) -> Option<PathBuf> {
    if origpath.as_os_str().is_empty() {
        return None;
    }

    let untilded = expand_leading_tilde_path(origpath);
    let path = untilded.as_path();

    #[cfg(feature = "operatingdir")]
    if let Some(result) = with_operating_root(path, |root, relative| {
        let resolved = match root.dir.canonicalize(relative) {
            Ok(resolved) => resolved,
            Err(_) => {
                let filename = relative.file_name().ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "path has no final component")
                })?;
                let parent = root.dir.canonicalize(usable_parent(relative))?;
                parent.join(filename)
            }
        };
        Ok(root.display_path.join(resolved))
    }) {
        return result.ok();
    }

    if operating_root_required_but_unavailable() {
        return None;
    }

    // Try canonicalize
    match std::fs::canonicalize(path) {
        Ok(canonical) => Some(canonical),
        Err(_) => {
            // Try without the last component (file may not exist yet)
            let parent = usable_parent(path);
            let filename = path.file_name()?;

            if filename.is_empty() {
                return None;
            }

            match std::fs::canonicalize(parent) {
                Ok(canonical_parent) => Some(canonical_parent.join(filename)),
                Err(_) => None,
            }
        }
    }
}

pub fn get_full_path(origpath: &str) -> Option<String> {
    let full = get_full_path_buf(Path::new(origpath))?;
    Some(full_path_display(&full))
}

pub(crate) fn full_path_display(full: &Path) -> String {
    let mut display = printable_path(full);
    if full.is_dir() && full.parent().is_some() && !display.ends_with(std::path::MAIN_SEPARATOR) {
        display.push(std::path::MAIN_SEPARATOR);
    }
    display
}

// ---------------------------------------------------------------------------
// check_writable_directory — verify path is a writable directory
// C: char *check_writable_directory(const char *path)
// ---------------------------------------------------------------------------
pub fn check_writable_directory(path: &str) -> Option<String> {
    let full_path = get_full_path(path)?;

    if !full_path.ends_with('/') {
        return None;
    }

    let cpath = std::ffi::CString::new(full_path.as_str()).ok()?;
    #[cfg(unix)]
    {
        let ret = unsafe { libc::access(cpath.as_ptr(), libc::W_OK) };
        if ret != 0 {
            return None;
        }
    }

    Some(full_path)
}

// ---------------------------------------------------------------------------
// safe_tempfile — create a temporary file
// C: char *safe_tempfile(FILE **stream)
// Returns (path, File) on success, None on failure.
// ---------------------------------------------------------------------------
fn temporary_suffix(filename: &str) -> String {
    Path::new(filename)
        .extension()
        .filter(|extension| !extension.is_empty())
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default()
}

pub fn safe_tempfile() -> Option<(String, File)> {
    // std::env::temp_dir() honors the platform-native temp location (including
    // the Windows APIs/environment contract) instead of hard-coding /tmp.
    let tempdir = std::env::temp_dir();

    let extension = with_state(|s| {
        s.openfile
            .as_ref()
            .map(|of| temporary_suffix(&of.filename))
            .unwrap_or_default()
    });

    // Use tempfile crate (cross-platform)
    let temp_builder = tempfile::Builder::new()
        .prefix("nano.")
        .suffix(&extension)
        .tempfile_in(&tempdir);

    match temp_builder {
        Ok(temp_file) => {
            let (file, path) = temp_file.keep().ok()?;
            let tempfile_name = path.to_string_lossy().into_owned();
            Some((tempfile_name, file))
        }
        Err(_) => None,
    }
}

// ---------------------------------------------------------------------------
// init_operating_dir — change to the operating directory
// C: void init_operating_dir(void)
// ---------------------------------------------------------------------------
#[cfg(feature = "operatingdir")]
pub fn init_operating_dir() {
    let od = state().operating_dir.clone().unwrap_or_default();

    // Canonicalize once, open that canonical name as the capability without
    // letting any component be a link, and only then make the opened
    // directory the CWD -- by handle, not by name -- so the retained root is
    // always the directory that `display_path` names (#83).
    let opened = canonical_operating_dir(&od).and_then(|canonical| {
        let root = OperatingRoot {
            display_path: PathBuf::from(full_path_display(&canonical)),
            dir: open_canonical_dir(&canonical)?,
        };
        enter_operating_root(&root, &canonical)?;
        Ok(root)
    });

    match opened {
        Err(_) => {
            eprintln!("Invalid operating directory: {}", od);
            std::process::exit(1);
        }
        Ok(root) => {
            let display = root.display_path.to_string_lossy().into_owned();
            OPERATING_ROOT.with(|slot| {
                *slot.borrow_mut() = Some(root);
            });
            state_mut().operating_dir = Some(display);
        }
    }
}

/// The canonical absolute form of the requested operating directory.
///
/// Not `get_full_path_buf()`: that refuses to resolve anything while an
/// operating directory is configured but its capability is not open yet --
/// precisely the state during `init_operating_dir()`, which therefore
/// rejected every directory.
#[cfg(feature = "operatingdir")]
fn canonical_operating_dir(requested: &str) -> io::Result<PathBuf> {
    if requested.is_empty() {
        return Err(io::Error::from(io::ErrorKind::NotFound));
    }
    std::fs::canonicalize(expand_leading_tilde_path(Path::new(requested)))
}

/// Open `canonical` -- an absolute path that contained no symbolic links
/// when it was canonicalized -- as the operating-directory capability.
///
/// The directory is reached one component at a time from `/` with
/// O_NOFOLLOW, so a component that was swapped for a symlink after
/// canonicalization makes the open fail instead of binding the capability to
/// wherever the link points while nano keeps showing the intended path.
/// Intermediate components are opened with O_PATH where available, so, as
/// for an ordinary lookup, search permission on them suffices.
#[cfg(all(feature = "operatingdir", unix))]
fn open_canonical_dir(canonical: &Path) -> io::Result<cap_std::fs::Dir> {
    use std::ffi::{CStr, CString};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::ffi::OsStrExt;
    use std::path::Component;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    const TRAVERSE: libc::c_int = libc::O_PATH;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    const TRAVERSE: libc::c_int = libc::O_RDONLY;

    fn open_at(dirfd: libc::c_int, name: &CStr, access: libc::c_int) -> io::Result<OwnedFd> {
        let flags = access | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let fd = unsafe { libc::openat(dirfd, name.as_ptr(), flags) };
        if fd < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { OwnedFd::from_raw_fd(fd) })
        }
    }

    let not_canonical = || {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "operating directory is not a canonical absolute path",
        )
    };
    if !canonical.is_absolute() {
        return Err(not_canonical());
    }
    let mut names = Vec::new();
    for component in canonical.components() {
        match component {
            Component::RootDir => {}
            Component::Normal(name) => names.push(CString::new(name.as_bytes())?),
            _ => return Err(not_canonical()),
        }
    }

    let access_for = |index: usize| {
        if index == names.len() {
            libc::O_RDONLY
        } else {
            TRAVERSE
        }
    };
    let mut current = open_at(libc::AT_FDCWD, c"/", access_for(0))?;
    for (index, name) in names.iter().enumerate() {
        current = open_at(current.as_raw_fd(), name, access_for(index + 1))?;
    }
    Ok(cap_std::fs::Dir::from_std_file(File::from(current)))
}

/// Windows has no O_NOFOLLOW walk, but `canonical` came from
/// `GetFinalPathNameByHandleW` (via `std::fs::canonicalize`): if a junction
/// was swapped in since, the opened handle's final path no longer matches.
#[cfg(all(feature = "operatingdir", windows))]
fn open_canonical_dir(canonical: &Path) -> io::Result<cap_std::fs::Dir> {
    let directory = cap_std::fs::Dir::open_ambient_dir(canonical, cap_std::ambient_authority())?;
    let file = directory.into_std_file();
    if final_path_from_handle(&file)? != canonical {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating directory changed while it was being opened",
        ));
    }
    Ok(cap_std::fs::Dir::from_std_file(file))
}

/// Make the retained capability the process's current directory.
#[cfg(all(feature = "operatingdir", unix))]
fn enter_operating_root(root: &OperatingRoot, _canonical: &Path) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    if unsafe { libc::fchdir(root.dir.as_raw_fd()) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Windows can only change directory by name, so confirm afterwards that the
/// new CWD is the retained directory.
#[cfg(all(feature = "operatingdir", windows))]
fn enter_operating_root(root: &OperatingRoot, canonical: &Path) -> io::Result<()> {
    std::env::set_current_dir(canonical)?;
    let cwd = cap_std::fs::Dir::open_ambient_dir(".", cap_std::ambient_authority())?;
    let held = root.dir.try_clone()?;
    if final_path_from_handle(&cwd.into_std_file())?
        != final_path_from_handle(&held.into_std_file())?
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "operating directory changed while it was being entered",
        ));
    }
    Ok(())
}

/* C: bool outside_of_confinement(const char *somepath, bool tabbing)
 * Check whether the given path is outside of the operating directory. */
#[cfg(feature = "operatingdir")]
pub fn outside_of_confinement_path(somepath: &Path, tabbing: bool) -> bool {
    let expanded = expand_leading_tilde_path(somepath);
    let path = expanded.as_path();
    if let Some(result) = with_operating_root(path, |root, relative| {
        // Canonicalization in cap-std is rooted at the retained handle and
        // rejects symlinks or `..` components that leave it.  A missing final
        // component is allowed when its actual parent is still beneath root.
        if root.dir.canonicalize(relative).is_ok() {
            return Ok(true);
        }
        let parent = usable_parent(relative);
        Ok(root.dir.canonicalize(parent).is_ok())
    }) {
        return !result.unwrap_or(false);
    }

    if tabbing {
        let operating_dir = state().operating_dir_raw.clone().unwrap_or_default();
        return !operating_dir.starts_with(path);
    }
    true
}

#[cfg(feature = "operatingdir")]
pub fn outside_of_confinement(somepath: &str, tabbing: bool) -> bool {
    outside_of_confinement_path(Path::new(somepath), tabbing)
}

#[cfg(not(feature = "operatingdir"))]
pub fn outside_of_confinement(_somepath: &str, _tabbing: bool) -> bool {
    false
}

#[cfg(not(feature = "operatingdir"))]
pub fn outside_of_confinement_path(_somepath: &Path, _tabbing: bool) -> bool {
    false
}

// ---------------------------------------------------------------------------
// init_backup_dir (!NANO_TINY)
// C: void init_backup_dir(void)
// ---------------------------------------------------------------------------
#[cfg(not(feature = "tiny"))]
pub fn init_backup_dir() {
    let bd = state().backup_dir.clone().unwrap_or_default();
    let target = get_full_path(&bd);

    match target {
        None => {
            eprintln!("Invalid backup directory: {}", bd);
            std::process::exit(1);
        }
        Some(t) => {
            if !t.ends_with('/') {
                eprintln!("Invalid backup directory: {}", bd);
                std::process::exit(1);
            }
            state_mut().backup_dir = Some(t);
        }
    }
}

// ---------------------------------------------------------------------------
// copy_file — copy all data from `inn` to `out`
// C: int copy_file(FILE *inn, FILE *out, bool close_out)
// Returns 0 on success, negative on read error, positive on write error.
// ---------------------------------------------------------------------------
pub fn copy_file(mut inn: File, mut out: File, close_out: bool) -> i32 {
    let mut buf = [0u8; 8192];
    let mut retval = 0i32;

    loop {
        let n = match inn.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(_) => {
                retval = -1;
                break;
            }
        };
        match out.write_all(&buf[..n]) {
            Ok(_) => {}
            Err(_) => {
                retval = 2;
                break;
            }
        }
    }

    // Always close inn
    drop(inn);

    if retval != 0 {
        if !close_out {
            let _ = out.flush();
        }
        drop(out);
        return retval;
    }

    if close_out {
        if out.flush().is_err() {
            retval = 4;
        }
        drop(out);
    } else {
        if out.flush().is_err() {
            retval = 4;
        }
    }

    retval
}

// ---------------------------------------------------------------------------
// make_backup_of (!NANO_TINY) — create a backup copy of the file
// C: bool make_backup_of(char *realname, struct stat fileinfo)
// ---------------------------------------------------------------------------
/// The name that a file gets in the backup directory: its full path with every
/// separator replaced by an exclamation mark, like GNU nano does it.  When that
/// is too long for a file name, only the end of it is used, after a hash that
/// tells such names apart.
#[cfg(not(feature = "tiny"))]
fn flattened_path(path: &Path) -> std::ffi::OsString {
    // Leave room for a "~.99999".
    const LONGEST: usize = 255 - 7;

    #[cfg(unix)]
    let mut name = {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    };
    #[cfg(not(unix))]
    let mut name = path.to_string_lossy().into_owned().into_bytes();

    let digest = {
        use sha2::Digest;
        sha2::Sha256::digest(&name)
    };
    for byte in &mut name {
        if *byte == b'/' || (cfg!(windows) && br#"\:?*"<>|"#.contains(byte)) {
            *byte = b'!';
        }
    }

    if name.len() > LONGEST {
        let mut shortened: String = digest[..8].iter().map(|b| format!("{b:02x}")).collect();
        shortened.push('!');
        let mut start = name.len() - (LONGEST - shortened.len());
        // Do not begin halfway a character.
        while start < name.len() && name[start] & 0xC0 == 0x80 {
            start += 1;
        }
        let mut whole = shortened.into_bytes();
        whole.extend_from_slice(&name[start..]);
        name = whole;
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStringExt;
        std::ffi::OsString::from_vec(name)
    }
    #[cfg(not(unix))]
    String::from_utf8_lossy(&name).into_owned().into()
}

#[cfg(not(feature = "tiny"))]
pub fn make_backup_of(realname: &Path, fileinfo: &FileStat) -> bool {
    make_backup_from(realname, fileinfo, None)
}

/// As make_backup_of(), reading the original from `source` when given -- the
/// descriptor write_file() already bound to the checked file -- instead of
/// opening `realname` again.
#[cfg(not(feature = "tiny"))]
fn make_backup_from(realname: &Path, fileinfo: &FileStat, source: Option<&File>) -> bool {
    statusbar("Making backup...");

    let backup_dir = state().backup_dir.clone();

    // C tries the backup beside the original once; when that fails it
    // retries inside the home directory before giving up (files.c:1653-1676).
    crate::utils::get_homedir();
    let homedir = state().homedir_raw.clone();
    let mut second_attempt = false;
    let mut failure: Option<(String, Option<io::Error>)> = None;

    let retry_in_home = || {
        warn_and_briefly_pause("Cannot make regular backup");
        warn_and_briefly_pause("Trying again in your home directory");
        state_mut().currmenu = MMOST;
    };

    'attempt: loop {
        let backupname: PathBuf = if second_attempt {
            // mkstemp-style "<home>/<tail>~" (plus .N when taken), like C.
            let home = match homedir.as_ref() {
                Some(home) => home.clone(),
                None => break,
            };
            get_next_filename_path(home.join(realname.file_name().unwrap_or_default()), "~")
        } else if backup_dir.is_none() {
            // Byte-preserving "<name>~" so a non-UTF-8 file backs up beside itself.
            let mut name = realname.as_os_str().to_os_string();
            name.push("~");
            PathBuf::from(name)
        } else {
            let bd = backup_dir.as_ref().unwrap();
            let source_path = get_full_path_buf(realname).unwrap_or_else(|| realname.to_path_buf());
            let next =
                get_next_filename_path(Path::new(bd).join(flattened_path(&source_path)), "~");
            if next.as_os_str().is_empty() {
                failure = Some(("Too many existing backup files".to_string(), None));
                break;
            }
            next
        };

        macro_rules! bail {
            ($reason:expr) => {{
                if !second_attempt && homedir.is_some() {
                    retry_in_home();
                    second_attempt = true;
                    continue 'attempt;
                }
                failure = Some(($reason.to_string(), None));
                break 'attempt;
            }};
            ($reason:expr, $error:expr) => {{
                if !second_attempt && homedir.is_some() {
                    retry_in_home();
                    second_attempt = true;
                    continue 'attempt;
                }
                failure = Some(($reason.to_string(), Some($error)));
                break 'attempt;
            }};
        }

        let original = match source {
            Some(file) => file
                .try_clone()
                .and_then(|mut file| file.seek(SeekFrom::Start(0)).map(|_| file)),
            None => open_path(realname),
        };
        let mut original = match original {
            Ok(file) => file,
            Err(error) => {
                failure = Some((format!("Cannot read original file: {}", error), Some(error)));
                break;
            }
        };

        // Stage beside the destination so the final rename is atomic.  tempfile
        // creates this path exclusively with mode 0600, and its Drop removes any
        // incomplete candidate without disturbing an older complete backup.
        let parent = usable_parent(&backupname);
        let mut staging = match create_staging_file(parent, ".nano-backup.") {
            Ok(file) => file,
            Err(error) => bail!(format!("Cannot create staging file: {}", error), error),
        };

        if let Err(error) = io::copy(&mut original, staging.as_file_mut()) {
            bail!(format!("Cannot copy original file: {}", error), error);
        }

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            use std::os::unix::io::AsRawFd;
            let fd = staging.as_file().as_raw_fd();
            // Ignore permission errors: a normal user cannot change the owner,
            // and the backup was created with just access for the user.
            let is_fatal = |error: &io::Error| error.raw_os_error() != Some(libc::EPERM);
            if unsafe { libc::fchown(fd, fileinfo.st_uid, fileinfo.st_gid) } != 0 {
                let error = io::Error::last_os_error();
                if is_fatal(&error) {
                    bail!("Cannot preserve backup ownership".to_string(), error);
                }
            }
            let permissions = std::fs::Permissions::from_mode(fileinfo.st_mode & 0o7777);
            if let Err(error) = staging.as_file().set_permissions(permissions)
                && is_fatal(&error)
            {
                bail!("Cannot preserve backup permissions".to_string(), error);
            }

            // Failing to set the timestamps is unimportant.
            let times = [
                libc::timespec {
                    tv_sec: fileinfo.st_atime,
                    tv_nsec: fileinfo.st_atime_nsec,
                },
                libc::timespec {
                    tv_sec: fileinfo.st_mtime,
                    tv_nsec: fileinfo.st_mtime_nsec,
                },
            ];
            let _ = unsafe { libc::futimens(fd, times.as_ptr()) };
        }

        if let Err(error) = staging.as_file_mut().flush() {
            bail!(format!("Cannot flush backup: {}", error), error);
        }
        if let Err(error) = staging.as_file().sync_all() {
            bail!(format!("Cannot sync backup: {}", error), error);
        }

        match staging.persist(&backupname) {
            Ok(persisted) => drop(persisted),
            Err(error) => bail!(format!("Cannot install backup: {}", error), error),
        }

        // Not every file system can sync a directory.
        #[cfg(unix)]
        let _ = sync_parent_of(&backupname);

        return true;
    }

    // Both attempts failed (or no home fallback was possible): report and,
    // unless the disk is full -- where continuing cannot help but the save
    // itself may still work -- ask whether to go on without a backup
    // (C files.c:1678-1691).
    let (reason, error) = failure.unwrap_or(("Unknown failure".to_string(), None));
    let enospc = error.as_ref().map(|e| is_enospc_error(e)).unwrap_or(false);

    warn_and_briefly_pause("Cannot make backup");
    warn_and_briefly_pause(&reason);
    state_mut().currmenu = MMOST;

    if !enospc
        && ask_user(
            YESORNO,
            "Cannot make backup; continue and save actual file? ",
        ) == YES
    {
        return true;
    }

    statusline(
        MessageType::Hush,
        &format!("Cannot make backup: {}", reason),
    );
    false
}

// ---------------------------------------------------------------------------
// write_file — write the current buffer to disk
// C: bool write_file(const char *name, FILE *thefile, bool normal,
//                    kind_of_writing_type method, bool annotate)
// ---------------------------------------------------------------------------

/// What `write_it_out()` saw at the destination when the user confirmed the
/// save -- and what its "File exists; OVERWRITE?" and "File was modified
/// since you opened it" checks were about.  `write_file()` binds its open to
/// this, so a name swapped for a symlink or another file in the meantime
/// cannot redirect the truncate or append (#79).
#[cfg(not(feature = "tiny"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CheckedTarget {
    /// The name did not exist: create it exclusively.
    Absent,
    /// The name resolved (following symlinks, as the save itself does) to
    /// this file.
    Existing { dev: u64, ino: u64 },
}

#[cfg(not(feature = "tiny"))]
thread_local! {
    static CHECKED_TARGET: std::cell::RefCell<Option<(PathBuf, CheckedTarget)>> =
        const { std::cell::RefCell::new(None) };
}

/// Snapshot the destination.  A dangling symlink gives `None`, which keeps
/// upstream's plain create-through-the-link behavior.
#[cfg(not(feature = "tiny"))]
fn checked_target_of(path: &Path) -> Option<CheckedTarget> {
    match path_exists_nofollow(path) {
        Ok(false) => Some(CheckedTarget::Absent),
        Ok(true) => stat_with_alloc(path).map(|st| CheckedTarget::Existing {
            dev: st.st_dev,
            ino: st.st_ino,
        }),
        Err(_) => None,
    }
}

#[cfg(not(feature = "tiny"))]
fn remember_checked_target(path: &Path, checked: Option<CheckedTarget>) {
    let entry = checked.map(|checked| (expand_leading_tilde_path(path), checked));
    CHECKED_TARGET.with(|slot| *slot.borrow_mut() = entry);
}

#[cfg(not(feature = "tiny"))]
fn take_checked_target(realname: &Path) -> Option<CheckedTarget> {
    CHECKED_TARGET
        .with(|slot| slot.borrow_mut().take())
        .and_then(|(path, checked)| (path == realname).then_some(checked))
}

/// Open the destination of a normal overwrite or append as the object that
/// was checked: create it exclusively if it was absent, otherwise open it
/// without truncating and require its (dev, ino) to match before anything is
/// written.  The caller truncates through the returned descriptor.
#[cfg(not(feature = "tiny"))]
fn open_checked_target(
    path: &Path,
    checked: CheckedTarget,
    method: KindOfWritingType,
    readable: bool,
) -> io::Result<File> {
    match checked {
        CheckedTarget::Absent => open_path_with(
            path,
            PathOpenOptions {
                write: true,
                create_new: true,
                mode: 0o666,
                ..PathOpenOptions::default()
            },
        )
        .map_err(|error| {
            if error.kind() == io::ErrorKind::AlreadyExists {
                io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "file appeared after it was checked; not overwritten",
                )
            } else {
                error
            }
        }),
        CheckedTarget::Existing { dev, ino } => {
            let file = open_path_with(
                path,
                PathOpenOptions {
                    read: readable,
                    write: true,
                    append: method == KindOfWritingType::Append,
                    ..PathOpenOptions::default()
                },
            )?;
            let opened = file_stat_of(&file)
                .ok_or_else(|| io::Error::other("cannot stat the opened file"))?;
            // Windows FileStat carries no file identity (both are 0).
            if (opened.st_dev, opened.st_ino) != (dev, ino) {
                return Err(io::Error::other(
                    "file was replaced after it was checked; not saved",
                ));
            }
            Ok(file)
        }
    }
}

/// Whether this error is the disk being full (C compares errno == ENOSPC).
#[cfg(not(feature = "tiny"))]
fn is_enospc_error(error: &io::Error) -> bool {
    if error.kind() == io::ErrorKind::StorageFull {
        return true;
    }
    #[cfg(unix)]
    {
        if error.raw_os_error() == Some(libc::ENOSPC) {
            return true;
        }
    }
    false
}

/// After an ENOSPC failure on a normal write, warn loudly that the file on
/// disk may now hold only part of the buffer, and refresh the stat info so a
/// later save notices the changed size (C files.c, after the write loop).
#[cfg(not(feature = "tiny"))]
fn warn_disk_full_and_refresh_statinfo(realname: &Path) {
    napms(3200);
    state_mut().lastmessage = MessageType::Vacuum;
    statusline(MessageType::Alert, "File on disk has been truncated!");
    napms(3200);
    state_mut().lastmessage = MessageType::Vacuum;
    statusline(
        MessageType::Alert,
        "Maybe ^T^Z, make room on disk, resume, then ^S^X",
    );
    let st = stat_with_alloc(realname);
    with_state_mut(|s| {
        if let Some(ref mut of) = s.openfile {
            of.statinfo = st;
        }
    });
}

pub fn write_file(
    name: impl AsRef<Path>,
    thefile: Option<File>,
    normal: bool,
    method: KindOfWritingType,
    annotate: bool,
) -> bool {
    // The authoritative path; `realname_str` exists only for messages.
    let realname: PathBuf = expand_leading_tilde_path(name.as_ref());
    let realname_str = printable_path(&realname);

    #[cfg(feature = "operatingdir")]
    if normal {
        // Checking a path may look up the home directory and store it in STATE.
        let has_operating_dir = with_state(|s| s.operating_dir.is_some());
        let confined = has_operating_dir && outside_of_confinement_path(&realname, false);
        if confined {
            let od = state().operating_dir.clone().unwrap_or_default();
            statusline(
                MessageType::Alert,
                &format!("Can't write outside of {}", od),
            );
            return false;
        }
    }

    #[cfg(not(feature = "tiny"))]
    let mut prepend_staging: Option<StagingFile> = None;
    #[cfg(not(feature = "tiny"))]
    let mut prepend_source: Option<File> = None;
    let mut lineswritten: usize = 0;

    #[cfg(not(feature = "tiny"))]
    let is_existing_file = { normal && path_info(&realname).is_ok() };

    // A normal overwrite or append of what write_it_out() checked is opened
    // here, before the backup, and bound to that object; the backup is then
    // read from the same descriptor.
    #[cfg(not(feature = "tiny"))]
    let checked = take_checked_target(&realname).filter(|checked| {
        normal
            && thefile.is_none()
            && match method {
                KindOfWritingType::Overwrite | KindOfWritingType::Append => true,
                // Prepending to a file that does not exist must fail, not create it.
                KindOfWritingType::Prepend => matches!(checked, CheckedTarget::Existing { .. }),
                _ => false,
            }
    });
    #[cfg(not(feature = "tiny"))]
    let mut bound_file: Option<File> = None;
    #[cfg(not(feature = "tiny"))]
    if let Some(checked) = checked {
        block_sigwinch(true);
        install_handler_for_Ctrl_C();
        // Read access only serves the backup and prepending, neither of which
        // is done with a FIFO; O_RDWR would also stop the open from waiting
        // for the FIFO's reader.
        let readable = (ISSET!(MAKE_BACKUP) || method == KindOfWritingType::Prepend)
            && !path_info(&realname)
                .map(|info| info.is_fifo)
                .unwrap_or(false);
        let opened = open_checked_target(&realname, checked, method, readable);
        restore_handler_for_Ctrl_C();
        block_sigwinch(false);
        match opened {
            Ok(file) => bound_file = Some(file),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {
                statusline(MessageType::Alert, "Interrupted");
                return false;
            }
            Err(e) => {
                statusline(
                    MessageType::Alert,
                    &format!("Error writing {}: {}", realname_str, e),
                );
                return false;
            }
        }
    }
    // Truncate only what O_TRUNC would: a regular file.  The kernel ignores
    // O_TRUNC on a FIFO or device, but ftruncate() fails there with EINVAL,
    // which would refuse a save to a FIFO that upstream performs.
    #[cfg(not(feature = "tiny"))]
    let truncate_bound = method == KindOfWritingType::Overwrite
        && matches!(checked, Some(CheckedTarget::Existing { .. }))
        && bound_file
            .as_ref()
            .and_then(|file| file.metadata().ok())
            .is_none_or(|meta| meta.is_file());

    // Make backup if needed
    #[cfg(not(feature = "tiny"))]
    if ISSET!(MAKE_BACKUP) && is_existing_file {
        // Check it's not a FIFO
        let is_fifo = path_info(&realname)
            .map(|info| info.is_fifo)
            .unwrap_or(false);
        if !is_fifo {
            let fileinfo = match bound_file.as_ref() {
                Some(file) => file_stat_of(file),
                None => stat_with_alloc(&realname),
            };
            if let Some(st) = fileinfo {
                if !make_backup_from(&realname, &st, bound_file.as_ref()) {
                    return false;
                }
            }
        }
    }

    // When prepending, first compose the result in a temporary file.  The
    // destination is written only when that result is complete.
    #[cfg(not(feature = "tiny"))]
    if method == KindOfWritingType::Prepend {
        let is_fifo = path_info(&realname)
            .map(|info| info.is_fifo)
            .unwrap_or(false);
        if is_fifo {
            statusline(
                MessageType::Alert,
                &format!("Error writing {}: FIFO", realname_str),
            );
            return false;
        }

        let source = match open_path(&realname) {
            Err(e) => {
                statusline(
                    MessageType::Alert,
                    &format!("Error reading {}: {}", realname_str, e),
                );
                return false;
            }
            Ok(f) => f,
        };
        prepend_staging = match create_composition_file(&realname) {
            Ok(file) => Some(file),
            Err(error) => {
                statusline(
                    MessageType::Alert,
                    &format!("Error writing temp file: {}", error),
                );
                return false;
            }
        };
        prepend_source = Some(source);
    }

    #[cfg(not(feature = "tiny"))]
    {
        let is_fifo = path_info(&realname)
            .map(|info| info.is_fifo)
            .unwrap_or(false);
        if is_existing_file && is_fifo {
            statusbar("Writing to FIFO...");
        }
    }

    // Open / create the file when not writing to a temp file
    #[cfg(not(feature = "tiny"))]
    let staged_output = match prepend_staging.as_ref() {
        Some(staging) => match staging.as_file().try_clone() {
            Ok(file) => Some(file),
            Err(error) => {
                statusline(
                    MessageType::Alert,
                    &format!("Error opening prepend staging file: {}", error),
                );
                return false;
            }
        },
        None => None,
    };
    #[cfg(feature = "tiny")]
    let staged_output: Option<File> = None;
    #[cfg(not(feature = "tiny"))]
    let prepend_target = (method == KindOfWritingType::Prepend)
        .then(|| bound_file.take())
        .flatten();
    #[cfg(not(feature = "tiny"))]
    let staged_output = staged_output.or(bound_file);

    let mut the_file: File = match staged_output.or(thefile) {
        Some(f) => f,
        None => {
            let permissions: u32 = if normal { 0o666 } else { 0o600 };

            #[cfg(not(feature = "tiny"))]
            block_sigwinch(true);
            #[cfg(not(feature = "tiny"))]
            if normal {
                install_handler_for_Ctrl_C();
            }

            let open_result = match method {
                KindOfWritingType::Append => open_path_with(
                    &realname,
                    PathOpenOptions {
                        write: true,
                        create: true,
                        append: true,
                        mode: permissions,
                        ..PathOpenOptions::default()
                    },
                ),
                KindOfWritingType::Emergency => open_path_with(
                    &realname,
                    PathOpenOptions {
                        write: true,
                        create_new: true,
                        mode: permissions,
                        ..PathOpenOptions::default()
                    },
                ),
                _ => open_path_with(
                    &realname,
                    PathOpenOptions {
                        write: true,
                        create: true,
                        truncate: true,
                        mode: permissions,
                        ..PathOpenOptions::default()
                    },
                ),
            };

            #[cfg(not(feature = "tiny"))]
            if normal {
                restore_handler_for_Ctrl_C();
            }
            #[cfg(not(feature = "tiny"))]
            block_sigwinch(false);

            match open_result {
                Err(e) => {
                    let kind = e.kind();
                    if kind == io::ErrorKind::Interrupted {
                        statusline(MessageType::Alert, "Interrupted");
                    } else {
                        statusline(
                            MessageType::Alert,
                            &format!("Error writing {}: {}", realname_str, e),
                        );
                    }
                    return false;
                }
                Ok(f) => f,
            }
        }
    };

    // The checked file was opened without O_TRUNC; empty it only now that
    // the descriptor is known to be that file (and the backup is taken).
    #[cfg(not(feature = "tiny"))]
    if truncate_bound {
        if let Err(e) = the_file
            .set_len(0)
            .and_then(|_| the_file.seek(SeekFrom::Start(0)).map(|_| ()))
        {
            statusline(
                MessageType::Alert,
                &format!("Error writing {}: {}", realname_str, e),
            );
            return false;
        }
    }

    if normal {
        statusbar("Writing...");
    }

    // Buffer the output. A raw File issues a syscall per write_all (2-3 per line),
    // which dominates write time on large files; BufWriter coalesces them into
    // ~8KB flushes, mirroring C's fdopen+fwrite buffered stdio (files.c:1818).
    // It borrows `the_file`; the borrow is released (drop(writer)) before the
    // sync_all below, and write-error paths just `return false` (the File closes
    // at scope end, matching C's fclose-then-discard).
    let mut writer = std::io::BufWriter::new(&the_file);

    // The line ending (DOS vs Unix) is loop-invariant — fetch it once.
    #[cfg(not(feature = "tiny"))]
    let fmt = with_state(|s| {
        s.openfile
            .as_ref()
            .map(|of| of.fmt)
            .unwrap_or(FormatType::Unspecified)
    });

    // Write the buffer line by line
    let filetop = with_state(|s| s.openfile.as_ref().and_then(|of| of.filetop.clone()));
    let mut line = filetop;

    loop {
        // Write this line's data inside the node borrow (no clone), then capture
        // what's needed to advance. Recode LF->NUL only when the line actually
        // contains an embedded LF (i.e. it held a NUL on read) — the overwhelming
        // majority of lines take the borrow-and-write-direct fast path, mirroring
        // the read-side no-NUL fast path in encode_data (files.rs:1077).
        let (data_res, has_next, data_empty, next) = {
            let node = match &line {
                None => break,
                Some(n) => n,
            };
            let nb = node.borrow();
            let bytes = nb.data.as_bytes();
            let res = if bytes.contains(&b'\n') {
                let recoded: Vec<u8> = bytes
                    .iter()
                    .map(|&b| if b == b'\n' { 0 } else { b })
                    .collect();
                writer.write_all(&recoded)
            } else {
                writer.write_all(bytes)
            };
            (res, nb.next.is_some(), nb.data.is_empty(), nb.next.clone())
        };

        if let Err(e) = data_res {
            statusline(
                MessageType::Alert,
                &format!("Error writing {}: {}", realname_str, e),
            );
            #[cfg(not(feature = "tiny"))]
            if normal && is_enospc_error(&e) {
                warn_disk_full_and_refresh_statinfo(&realname);
            }
            return false;
        }

        // If we've reached the last line, don't write a trailing newline.
        if !has_next {
            if !data_empty {
                lineswritten += 1;
            }
            break;
        }

        #[cfg(not(feature = "tiny"))]
        let separator = separator_for_format(fmt);
        #[cfg(feature = "tiny")]
        let separator = b"\n".as_slice();

        if let Err(e) = writer.write_all(separator) {
            statusline(
                MessageType::Alert,
                &format!("Error writing {}: {}", realname_str, e),
            );
            #[cfg(not(feature = "tiny"))]
            if normal && is_enospc_error(&e) {
                warn_disk_full_and_refresh_statinfo(&realname);
            }
            return false;
        }

        lineswritten += 1;
        line = next;
    }

    // When prepending, append the still-untouched original to the staged new
    // content.  Any failure drops the staging file and preserves the target.
    #[cfg(not(feature = "tiny"))]
    if method == KindOfWritingType::Prepend {
        if let Some(mut source) = prepend_source.take() {
            let mut buf = [0u8; 8192];
            loop {
                let n = match source.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(e) => {
                        statusline(
                            MessageType::Alert,
                            &format!("Error reading {}: {}", realname_str, e),
                        );
                        return false;
                    }
                };
                if let Err(e) = writer.write_all(&buf[..n]) {
                    statusline(
                        MessageType::Alert,
                        &format!("Error writing {}: {}", realname_str, e),
                    );
                    #[cfg(not(feature = "tiny"))]
                    if normal && is_enospc_error(&e) {
                        warn_disk_full_and_refresh_statinfo(&realname);
                    }
                    return false;
                }
            }
        }
    }

    // Flush the buffered writer and release its borrow on `the_file` before the
    // durability sync below (sync_all is a File method, not on the BufWriter).
    // A full disk typically surfaces here: the 8 KB buffer's first spill to
    // the file happens at this flush (issue #59).
    if let Err(e) = writer.flush() {
        statusline(
            MessageType::Alert,
            &format!("Error writing {}: {}", realname_str, e),
        );
        #[cfg(not(feature = "tiny"))]
        if normal && is_enospc_error(&e) {
            warn_disk_full_and_refresh_statinfo(&realname);
        }
        return false;
    }
    drop(writer);

    // Flush and sync (not for FIFOs)
    #[cfg(not(feature = "tiny"))]
    {
        let is_fifo = path_info(&realname)
            .map(|info| info.is_fifo)
            .unwrap_or(false);
        if !is_fifo {
            if let Err(e) = the_file.flush().and_then(|_| the_file.sync_all()) {
                statusline(
                    MessageType::Alert,
                    &format!("Error writing {}: {}", realname_str, e),
                );
                #[cfg(not(feature = "tiny"))]
                if normal && is_enospc_error(&e) {
                    warn_disk_full_and_refresh_statinfo(&realname);
                }
                drop(the_file);
                return false;
            }
        }
    }

    // Close the file
    if let Err(e) = the_file.flush() {
        statusline(
            MessageType::Alert,
            &format!("Error writing {}: {}", realname_str, e),
        );

        // Check for ENOSPC (shared with every fallible write above, issue #59)
        #[cfg(not(feature = "tiny"))]
        if normal && is_enospc_error(&e) {
            warn_disk_full_and_refresh_statinfo(&realname);
        }

        return false;
    }
    #[cfg(not(feature = "tiny"))]
    #[allow(unused_mut)]
    let mut written_stat = file_stat_of(&the_file);
    drop(the_file);

    #[cfg(not(feature = "tiny"))]
    if method == KindOfWritingType::Prepend {
        let mut staging = match prepend_staging.take() {
            Some(file) => file,
            None => {
                statusline(MessageType::Alert, "Missing prepend staging file");
                return false;
            }
        };

        // Write to the file itself, instead of replacing it, so that symbolic
        // and hard links, the owner and other attributes stay as they are.
        let outcome = match prepend_target {
            Some(target) => Ok(target),
            None => open_path_with(
                &realname,
                PathOpenOptions {
                    write: true,
                    ..PathOpenOptions::default()
                },
            ),
        }
        .and_then(|mut target| staging.copy_into(&mut target).map(|_| target));

        match outcome {
            Ok(target) => written_stat = file_stat_of(&target),
            Err(error) => {
                let refuge = staging.keep().unwrap_or_default();
                statusline(
                    MessageType::Alert,
                    &format!("{}; the full text is in {}", error, refuge.display()),
                );
                return false;
            }
        }
    }

    // When having written an entire buffer, update administrivia.
    if annotate && method == KindOfWritingType::Overwrite {
        // Compare against the authoritative path; fall back to the display
        // string only for buffers that never had a real path recorded.
        let name_changed = with_state(|s| {
            s.openfile
                .as_ref()
                .map(|of| match openfile_filename_path(of) {
                    Some(old_path) => old_path != realname,
                    None => of.filename != realname_str,
                })
                .unwrap_or(true)
        });

        if name_changed {
            #[cfg(not(feature = "tiny"))]
            {
                let (lock_file, lock_fname, lock_path) = with_state_mut(|s| {
                    if let Some(ref mut of) = s.openfile {
                        (
                            of.lock_file.take(),
                            of.lock_filename.take(),
                            of.lock_path.take(),
                        )
                    } else {
                        (None, None, None)
                    }
                });
                if let Some(lp) = lock_path {
                    delete_lockfile(&lp, lock_file.as_ref());
                } else if let Some(lf) = lock_fname {
                    delete_lockfile(&lf, lock_file.as_ref());
                }
                drop(lock_file);
                if ISSET!(LOCKING) {
                    let lock_result = do_lockfile(&realname, false);
                    with_state_mut(|s| {
                        if let Some(ref mut of) = s.openfile {
                            if let Some((lock_path, lock_file)) = lock_result.ok().flatten() {
                                of.lock_filename = Some(printable_path(&lock_path));
                                of.lock_path = Some(lock_path);
                                of.lock_file = Some(lock_file);
                            }
                        }
                    });
                }
            }

            set_buffer_name(realname.clone());

            #[cfg(feature = "color")]
            {
                let was_syntax = with_state(|s| {
                    s.openfile
                        .as_ref()
                        .and_then(|of| of.syntax)
                        .map(|p| p as usize)
                });
                find_and_prime_applicable_syntax();
                let new_syntax = with_state(|s| {
                    s.openfile
                        .as_ref()
                        .and_then(|of| of.syntax)
                        .map(|p| p as usize)
                });
                if was_syntax != new_syntax {
                    // Clear multidata and recompute
                    with_state_mut(|s| {
                        if let Some(ref mut of) = s.openfile {
                            let mut ln = of.filetop.clone();
                            while let Some(node) = ln {
                                node.borrow_mut().multidata.clear();
                                let next = node.borrow().next.clone();
                                ln = next;
                            }
                        }
                        s.have_palette = false;
                        s.refresh_needed = true;
                    });
                    precalc_multicolorinfo();
                }
            }
        }

        // Record the file that was written, not whatever the name means now.
        #[cfg(not(feature = "tiny"))]
        {
            let st = written_stat.or_else(|| stat_with_alloc(&realname));
            with_state_mut(|s| {
                if let Some(ref mut of) = s.openfile {
                    of.statinfo = st;
                    of.last_saved = of.current_undo;
                    of.last_action = UndoType::Other;
                }
            });
        }

        with_state_mut(|s| {
            if let Some(ref mut of) = s.openfile {
                of.modified = false;
            }
        });
        titlebar(None);
    }

    // Report the number of lines written
    #[cfg(not(feature = "tiny"))]
    {
        let minibar = ISSET!(MINIBAR);
        let zero = ISSET!(ZERO);
        let lines = LINES();
        if minibar && !zero && lines > 1 && annotate {
            state_mut().report_size = true;
            return true;
        }
    }

    if normal {
        let msg = if lineswritten == 1 {
            format!("Wrote {} line", lineswritten)
        } else {
            format!("Wrote {} lines", lineswritten)
        };
        statusline(MessageType::Remark, &msg);
    }

    true
}

// ---------------------------------------------------------------------------
// write_region_to_file (!NANO_TINY)
// C: bool write_region_to_file(const char *name, FILE *stream, bool normal,
//                               kind_of_writing_type method)
// ---------------------------------------------------------------------------
#[cfg(not(feature = "tiny"))]
pub fn write_region_to_file(
    name: impl AsRef<Path>,
    stream: Option<File>,
    normal: bool,
    method: KindOfWritingType,
) -> bool {
    let mut topline: Option<LinePtr> = None;
    let mut botline: Option<LinePtr> = None;
    let mut top_x: usize = 0;
    let mut bot_x: usize = 0;

    get_region(&mut topline, &mut top_x, &mut botline, &mut bot_x);

    // When needed, prepare a magic end line
    let stopper: Option<LinePtr> = if normal && bot_x > 0 && !ISSET!(NO_NEWLINES) {
        let new_node = make_new_node(botline.clone());
        new_node.borrow_mut().data = LineData::empty();
        Some(new_node)
    } else {
        None
    };

    // Make the marked area look like a separate buffer.  As in copy_marked_region
    // this must be NON-destructive: C writes a single '\0' at bot_x and bumps the
    // topline data pointer past top_x, then restores the exact original strings.
    // These are LIVE document nodes, so save their full data before mutating.
    let birthline = with_state(|s| s.openfile.as_ref().and_then(|of| of.filetop.clone()));
    let after_line = botline.as_ref().and_then(|b| b.borrow().next.clone());

    let saved_top_data = topline.as_ref().map(|t| t.borrow().data.clone());
    let saved_bot_data = botline.as_ref().map(|b| b.borrow().data.clone());

    // Logically truncate botline at bot_x and attach the magic stopper (if any).
    if let Some(ref bot) = botline {
        let mut b = bot.borrow_mut();
        if bot_x <= b.data.len() {
            b.data.truncate(bot_x);
        }
        b.next = stopper.clone();
    }

    // Drop topline's prefix before top_x.  When topline == botline this runs after
    // the truncate above, yielding data[top_x..bot_x] — exactly C's behaviour.
    if let Some(ref top) = topline {
        let mut t = top.borrow_mut();
        if top_x <= t.data.len() {
            let moved = t.data.as_bytes()[top_x..].to_vec();
            t.data = LineData::from_internal(moved);
        }
    }

    // Set filetop to topline for the duration of the write.
    with_state_mut(|s| {
        if let Some(ref mut of) = s.openfile {
            of.filetop = topline.clone();
        }
    });

    let retval = write_file(name, stream, normal, method, NONOTES);

    // Restore the proper state of the buffer.
    with_state_mut(|s| {
        if let Some(ref mut of) = s.openfile {
            of.filetop = birthline;
        }
    });

    if let Some(ref top) = topline {
        if let Some(data) = saved_top_data {
            top.borrow_mut().data = data;
        }
    }
    if let Some(ref bot) = botline {
        let mut b = bot.borrow_mut();
        if let Some(data) = saved_bot_data {
            b.data = data;
        }
        b.next = after_line;
    }

    if let Some(stopper_node) = stopper {
        delete_node(stopper_node);
    }

    retval
}

// ---------------------------------------------------------------------------
// write_it_out — write current buffer (or marked region) to disk
// C: int write_it_out(bool exiting, bool withprompt)
// Returns 0 on error, 1 on success, 2 when buffer is to be discarded.
// ---------------------------------------------------------------------------
pub fn write_it_out(exiting: bool, withprompt: bool) -> i32 {
    let given = {
        #[cfg(not(feature = "tiny"))]
        {
            let mark_on = with_state(|s| {
                s.openfile
                    .as_ref()
                    .and_then(|of| of.mark.as_ref())
                    .is_some()
            });
            if mark_on && !exiting {
                String::new()
            } else {
                with_state(|s| {
                    s.openfile
                        .as_ref()
                        .map(|of| of.filename.clone())
                        .unwrap_or_default()
                })
            }
        }
        #[cfg(feature = "tiny")]
        {
            with_state(|s| {
                s.openfile
                    .as_ref()
                    .map(|of| of.filename.clone())
                    .unwrap_or_default()
            })
        }
    };

    let mut given = given;
    let maychange_initial = with_state(|s| {
        s.openfile
            .as_ref()
            .map(|of| of.filename.is_empty())
            .unwrap_or(true)
    });
    let mut maychange = maychange_initial;
    let mut method = KindOfWritingType::Overwrite;

    state_mut().as_an_at = false;

    #[cfg(feature = "extra")]
    let mut did_credits = false;
    #[cfg(not(feature = "tiny"))]
    let mut checked: Option<CheckedTarget>;

    loop {
        let response: i32;
        let choice;

        #[cfg(not(feature = "tiny"))]
        let formatstr = {
            let fmt = with_state(|s| {
                s.openfile
                    .as_ref()
                    .map(|of| of.fmt)
                    .unwrap_or(FormatType::Unspecified)
            });
            match fmt {
                FormatType::DosFile => " [DOS Format]",
                _ => "",
            }
        };
        #[cfg(feature = "tiny")]
        let formatstr = "";

        #[cfg(not(feature = "tiny"))]
        let backupstr = if ISSET!(MAKE_BACKUP) { " [Backup]" } else { "" };
        #[cfg(feature = "tiny")]
        let backupstr = "";

        let msg = {
            #[cfg(not(feature = "tiny"))]
            {
                let mark_on = with_state(|s| {
                    s.openfile
                        .as_ref()
                        .and_then(|of| of.mark.as_ref())
                        .is_some()
                });
                let restricted = ISSET!(RESTRICTED);
                if mark_on && !exiting && !restricted {
                    match method {
                        KindOfWritingType::Prepend => "Prepend Selection to File",
                        KindOfWritingType::Append => "Append Selection to File",
                        _ => "Write Selection to File",
                    }
                } else if method != KindOfWritingType::Overwrite {
                    match method {
                        KindOfWritingType::Prepend => "Prepend to File",
                        _ => "Append to File",
                    }
                } else {
                    "Write to File"
                }
            }
            #[cfg(feature = "tiny")]
            "Write to File"
        };

        state_mut().present_path = Some("./".to_string());

        let save_on_exit = ISSET!(SAVE_ON_EXIT);
        let has_filename = with_state(|s| {
            s.openfile
                .as_ref()
                .map(|of| !of.filename.is_empty())
                .unwrap_or(false)
        });

        let skip_prompt = (!withprompt || (save_on_exit && exiting)) && has_filename;

        if skip_prompt {
            let fname = with_state(|s| {
                s.openfile
                    .as_ref()
                    .map(|of| of.filename.clone())
                    .unwrap_or_default()
            });
            state_mut().answer = fname;
            response = 0;
        } else {
            let prompt_str = format!("{}{}{}", msg, formatstr, backupstr);
            response = do_prompt(MWRITEFILE, &given, None, edit_refresh, &prompt_str);
        }

        if response < 0 {
            statusbar("Cancelled");
            return 0;
        }

        let function = func_from_key(response);

        // Handle discard
        if function == Some(crate::global::discard_buffer as FuncPtr) {
            state_mut().final_status = 2;
            return 2;
        }

        let answer = state().answer.clone();
        given = answer.clone();

        #[cfg(feature = "browser")]
        {
            let restricted = ISSET!(RESTRICTED);
            if function == Some(crate::global::to_files as FuncPtr) && !restricted {
                if let Some(chosen) = browse_in(&answer) {
                    state_mut().answer = chosen;
                } else {
                    continue;
                }
            }
        }

        let answer2 = state().answer.clone();

        #[cfg(not(feature = "tiny"))]
        {
            if function == Some(crate::global::dos_format as FuncPtr) {
                with_state_mut(|s| {
                    if let Some(ref mut of) = s.openfile {
                        of.fmt = if of.fmt == FormatType::DosFile {
                            FormatType::NixFile
                        } else {
                            FormatType::DosFile
                        };
                    }
                });
                continue;
            }
            let restricted = ISSET!(RESTRICTED);
            if function == Some(crate::global::back_it_up as FuncPtr) && !restricted {
                TOGGLE!(MAKE_BACKUP);
                continue;
            }
            if (function == Some(crate::global::prepend_it as FuncPtr)
                || function == Some(crate::global::append_it as FuncPtr))
                && !restricted
            {
                if function == Some(crate::global::prepend_it as FuncPtr) {
                    method = if method == KindOfWritingType::Prepend {
                        KindOfWritingType::Overwrite
                    } else {
                        KindOfWritingType::Prepend
                    };
                } else {
                    method = if method == KindOfWritingType::Append {
                        KindOfWritingType::Overwrite
                    } else {
                        KindOfWritingType::Append
                    };
                }
                let of_fname = with_state(|s| {
                    s.openfile
                        .as_ref()
                        .map(|of| of.filename.clone())
                        .unwrap_or_default()
                });
                if answer2 == of_fname {
                    given.clear();
                }
                continue;
            }
        }

        if function == Some(crate::global::do_help as FuncPtr) {
            continue;
        }

        // Easter egg
        #[cfg(feature = "extra")]
        {
            let of_fname = with_state(|s| {
                s.openfile
                    .as_ref()
                    .map(|of| of.filename.clone())
                    .unwrap_or_default()
            });
            if exiting
                && !ISSET!(SAVE_ON_EXIT)
                && of_fname.is_empty()
                && answer2 == "zzy"
                && !did_credits
            {
                let lines = LINES();
                let cols = COLS();
                if lines > 5 && cols > 31 {
                    do_credits();
                    // C parity: guards a repeat showing; our port returns
                    // right after, so the value is never read again.
                    #[allow(unused_assignments)]
                    {
                        did_credits = true;
                    }
                } else {
                    statusline(MessageType::Ahem, "Too tiny");
                }
                return 0;
            }
        }

        // What the destination is right now, before any of the questions
        // below are asked about it; write_file() refuses to write anything
        // else (#79).
        #[cfg(not(feature = "tiny"))]
        {
            checked = checked_target_of(&answer_target_path(&answer2));
        }

        if method == KindOfWritingType::Overwrite {
            // The file that will be written.
            let target = answer_target_path(&answer2);
            let full_answer = get_full_path_buf(&target);
            let name_exists = path_exists_nofollow(&target).unwrap_or(false);
            let do_warning = with_state(|s| {
                let of = s.openfile.as_ref().expect("an open buffer");
                match (&full_answer, &of.fullname) {
                    _ if of.filename.is_empty() => name_exists,
                    (Some(full_answer), Some(fullname)) => full_answer != fullname,
                    _ => answer2 != of.filename,
                }
            });

            if do_warning {
                let restricted = ISSET!(RESTRICTED);
                if restricted {
                    warn_and_briefly_pause("File exists -- cannot overwrite");
                    continue;
                }

                if !maychange {
                    #[cfg(not(feature = "tiny"))]
                    {
                        let mark_on = with_state(|s| {
                            s.openfile
                                .as_ref()
                                .and_then(|of| of.mark.as_ref())
                                .is_some()
                        });
                        if exiting || !mark_on {
                            if ask_user(YESORNO, "Save file under DIFFERENT NAME? ") != YES {
                                continue;
                            }
                            maychange = true;
                        }
                    }
                    #[cfg(feature = "tiny")]
                    {
                        if ask_user(YESORNO, "Save file under DIFFERENT NAME? ") != YES {
                            continue;
                        }
                        maychange = true;
                    }
                }

                if name_exists {
                    let question = "File '%s' exists; OVERWRITE? ";
                    let room = COLS() as isize - breadth(question) as isize + 1;
                    let name = crop_to_fit(&answer2, room);
                    let message = format!("File '{}' exists; OVERWRITE? ", name);
                    choice = ask_user(YESORNO, &message);
                    if choice != YES {
                        continue;
                    }
                }
            } else {
                #[cfg(not(feature = "tiny"))]
                {
                    if name_exists {
                        let (stat_changed, stat_mtime, stat_dev, stat_ino) = with_state(|s| {
                            if let Some(ref of) = s.openfile {
                                if let Some(ref si) = of.statinfo {
                                    (true, si.st_mtime, si.st_dev, si.st_ino)
                                } else {
                                    (false, 0, 0, 0)
                                }
                            } else {
                                (false, 0, 0, 0)
                            }
                        });

                        if stat_changed {
                            let new_st = stat_with_alloc(&target);
                            let changed = new_st
                                .as_ref()
                                .map(|ns| {
                                    ns.st_mtime > stat_mtime
                                        || ns.st_dev != stat_dev
                                        || ns.st_ino != stat_ino
                                })
                                .unwrap_or(false);

                            if changed {
                                warn_and_briefly_pause("File on disk has changed");
                                choice = ask_user(
                                    YESORNO,
                                    "File was modified since you opened it; continue saving? ",
                                );
                                wipe_statusbar();

                                if ISSET!(SAVE_ON_EXIT) && withprompt {
                                    // Saving to the buffer's own file: use the
                                    // authoritative path when one is recorded.
                                    let fname = with_state(|s| {
                                        s.openfile
                                            .as_ref()
                                            .map(|of| match openfile_filename_path(of) {
                                                Some(path) => path.to_path_buf(),
                                                None => PathBuf::from(&of.filename),
                                            })
                                            .unwrap_or_default()
                                    });
                                    if choice == YES {
                                        remember_checked_target(&fname, checked);
                                        return write_file(
                                            &fname,
                                            None,
                                            NORMAL,
                                            KindOfWritingType::Overwrite,
                                            NONOTES,
                                        ) as i32;
                                    } else if choice == NO {
                                        return 2; // Discard
                                    } else {
                                        return 0;
                                    }
                                } else if choice == CANCEL && exiting {
                                    continue;
                                } else if choice != YES {
                                    return 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        break;
    }

    // Write the file.  The prompt answer is a (possibly lossy) display string;
    // when it names the buffer's own file, substitute the authoritative path so
    // a non-UTF-8 filename round-trips to the exact original byte sequence.
    let final_answer = state().answer.clone();
    let target = answer_target_path(&final_answer);
    #[cfg(not(feature = "tiny"))]
    remember_checked_target(&target, checked);

    #[cfg(not(feature = "tiny"))]
    {
        let mark_on = with_state(|s| {
            s.openfile
                .as_ref()
                .and_then(|of| of.mark.as_ref())
                .is_some()
        });
        if mark_on && withprompt && !exiting && !ISSET!(RESTRICTED) {
            return write_region_to_file(&target, None, NORMAL, method) as i32;
        }
    }

    write_file(&target, None, NORMAL, method, !exiting) as i32
}

/// The path a save to `answer` writes: the buffer's own authoritative path
/// when the answer names it (so a non-UTF-8 name round-trips), else the
/// answer itself.
fn answer_target_path(answer: &str) -> PathBuf {
    with_state(|s| {
        s.openfile.as_ref().and_then(|of| {
            let path = openfile_filename_path(of)?;
            if of.filename == answer {
                Some(path.to_path_buf())
            } else {
                None
            }
        })
    })
    .unwrap_or_else(|| exact_path(answer))
}

/* C: void do_writeout(void)
 * Write the current buffer to disk, or discard it. */
pub fn do_writeout() {
    if write_it_out(false, true) == 2 {
        close_and_go();
    }
}

/* C: void do_savefile(void)
 * Write the current buffer to disk without prompting (if it has a name). */
pub fn do_savefile() {
    if write_it_out(false, false) == 2 {
        close_and_go();
    }
}

// ---------------------------------------------------------------------------
// expand_leading_tilde — expand ~ in paths
// C: char *expand_leading_tilde(const char *path)
// ---------------------------------------------------------------------------
pub fn expand_leading_tilde(path: &str) -> String {
    if !path.starts_with('~') || path.len() == 1 {
        return path.to_string();
    }

    // Find the end of the username part (~user or ~/)
    let slash_pos = path[1..].find('/').map(|p| p + 1).unwrap_or(path.len());
    let username_part = &path[1..slash_pos];
    let rest = &path[slash_pos..];

    let tilded: String = if username_part.is_empty() {
        // Just ~, use $HOME
        crate::utils::get_homedir();
        state().homedir.clone().unwrap_or_default()
    } else {
        // ~user — look up in passwd
        #[cfg(unix)]
        {
            let cname = match std::ffi::CString::new(username_part) {
                Ok(s) => s,
                Err(_) => return path.to_string(),
            };
            let pw = unsafe { libc::getpwnam(cname.as_ptr()) };
            if pw.is_null() {
                String::new()
            } else {
                unsafe {
                    std::ffi::CStr::from_ptr((*pw).pw_dir)
                        .to_string_lossy()
                        .into_owned()
                }
            }
        }
        #[cfg(not(unix))]
        String::new()
    };

    if tilded.is_empty() {
        path.to_string()
    } else {
        format!("{}{}", tilded, rest)
    }
}

// ---------------------------------------------------------------------------
// diralphasort — sort file listings alphabetically with dirs first
// C: int diralphasort(const void *va, const void *vb)
// ---------------------------------------------------------------------------
#[cfg(any(feature = "tabcomp", feature = "browser"))]
pub fn diralphasort(names: &mut Vec<String>) {
    // Look at each name just once, not for every comparison.
    let mut entries: Vec<(bool, String)> = std::mem::take(names)
        .into_iter()
        .map(|name| (!confined_is_dir(&name).unwrap_or(false), name))
        .collect();

    entries.sort_by(|(a_is_file, a), (b_is_file, b)| {
        a_is_file
            .cmp(b_is_file)
            .then_with(|| mbstrcasecmp(a, b).cmp(&0))
            .then_with(|| a.cmp(b))
    });

    names.extend(entries.into_iter().map(|(_, name)| name));
}

// ---------------------------------------------------------------------------
// is_dir — return TRUE when the given path is a directory
// C: bool is_dir(const char *path)
// ---------------------------------------------------------------------------
#[cfg(feature = "tabcomp")]
pub fn is_dir(path: &str) -> bool {
    confined_is_dir(exact_path(path)).unwrap_or(false)
}

// ---------------------------------------------------------------------------
// username_completion — complete a username fragment
// C: char **username_completion(const char *morsel, size_t length, size_t *num_matches)
// ---------------------------------------------------------------------------
#[cfg(feature = "tabcomp")]
pub fn username_completion(morsel: &str, length: usize) -> Vec<String> {
    let mut matches: Vec<String> = Vec::new();

    #[cfg(unix)]
    unsafe {
        libc::setpwent();
        loop {
            let pw = libc::getpwent();
            if pw.is_null() {
                break;
            }
            let name = std::ffi::CStr::from_ptr((*pw).pw_name)
                .to_string_lossy()
                .into_owned();
            // morsel starts with ~, so morsel[1..length-1] is the fragment
            let _fragment = if morsel.len() >= 1 {
                &morsel[1..length.saturating_sub(0)]
            } else {
                ""
            };
            // Actually compare against morsel+1 .. length-1
            let frag = if morsel.len() > 1 { &morsel[1..] } else { "" };
            if name.starts_with(frag) {
                #[cfg(feature = "operatingdir")]
                {
                    let dir = std::ffi::CStr::from_ptr((*pw).pw_dir)
                        .to_string_lossy()
                        .into_owned();
                    let od = state().operating_dir.clone();
                    if let Some(_od_str) = od {
                        if outside_of_confinement(&dir, true) {
                            continue;
                        }
                    }
                }
                matches.push(format!("~{}", name));
            }
        }
        libc::endpwent();
    }

    matches
}

// ---------------------------------------------------------------------------
// filename_completion — complete a filename fragment
// C: char **filename_completion(const char *morsel, size_t *num_matches)
// ---------------------------------------------------------------------------
#[cfg(feature = "tabcomp")]
pub fn filename_completion(morsel: &str) -> Vec<String> {
    let mut matches: Vec<String> = Vec::new();

    let present_path = with_state(|s| s.present_path.clone().unwrap_or_else(|| "./".to_string()));

    // Split morsel into dirname and filename parts
    let (dirname, filename) = if let Some(slash_pos) = last_path_separator(morsel) {
        let dir_part = &morsel[..=slash_pos];
        let file_part = &morsel[slash_pos + 1..];
        let expanded = expand_leading_tilde(dir_part);
        let full_dir = if Path::new(&expanded).is_absolute() {
            expanded
        } else {
            path_join_display(&present_path, dir_part)
        };
        (full_dir, file_part.to_string())
    } else {
        (present_path.clone(), morsel.to_string())
    };

    let dir = match confined_read_dir(exact_path(&dirname)) {
        Err(_) => {
            beep();
            return matches;
        }
        Ok(d) => d,
    };

    let _filenamelen = filename.len();

    for entry in dir {
        let entry_name = entry.to_string_lossy().into_owned();

        if entry_name == "." || entry_name == ".." {
            continue;
        }

        if entry_name.starts_with(&filename) {
            let fullname = path_join_display(&dirname, &entry_name);

            #[cfg(feature = "operatingdir")]
            {
                if state().operating_dir.is_some() {
                    if outside_of_confinement(&fullname, true) {
                        continue;
                    }
                }
            }

            let currmenu = state().currmenu;
            if currmenu == MGOTODIR && !is_dir(&fullname) {
                continue;
            }

            matches.push(entry_name);
        }
    }

    matches
}

// ---------------------------------------------------------------------------
// input_tab — do tab completion
// C: char *input_tab(char *morsel, size_t *place, void (*refresh_func)(void), bool *listed)
// ---------------------------------------------------------------------------
#[cfg(feature = "tabcomp")]
pub fn input_tab(morsel: &str, place: &mut usize, refresh_func: fn(), listed: &mut bool) -> String {
    // If the cursor is not at the end of the fragment, do nothing.
    if *place < morsel.len() {
        beep();
        return morsel.to_string();
    }

    let mut matches: Vec<String>;

    // Try username completion if starts with ~ and no slash
    if morsel.starts_with('~') && last_path_separator(morsel).is_none() {
        matches = username_completion(morsel, *place);
    } else {
        matches = Vec::new();
    }

    // If no matches yet, try filename completion
    if matches.is_empty() {
        matches = filename_completion(morsel);
    }

    // If completions were listed before but none will be listed now...
    if *listed && matches.len() < 2 {
        refresh_func();
        *listed = false;
    }

    if matches.is_empty() {
        beep();
        return morsel.to_string();
    }

    // Find last slash in morsel
    let length_of_path = last_path_separator(morsel).map(|p| p + 1).unwrap_or(0);

    // Determine common prefix length
    let mut common_len = 0;
    if !matches.is_empty() {
        let first = &matches[0];
        'outer: loop {
            if common_len >= first.len() {
                break;
            }
            // Get next char boundary
            let ch1 = &first[common_len..];
            let ch1_char = ch1.chars().next();
            let ch1_len = match ch1_char {
                Some(c) => c.len_utf8(),
                None => break,
            };

            for m in &matches[1..] {
                if common_len + ch1_len > m.len() {
                    break 'outer;
                }
                // Compare at the byte level (like C's strncmp); slicing m as a &str
                // could land on a non-char boundary and panic for multibyte names.
                if first.as_bytes()[common_len..common_len + ch1_len]
                    != m.as_bytes()[common_len..common_len + ch1_len]
                {
                    break 'outer;
                }
            }
            common_len += ch1_len;
        }
    }

    // Build shared prefix: path_prefix + common portion of matches
    let mut shared = format!("{}{}", &morsel[..length_of_path], &matches[0][..common_len]);
    // Append slash if single match that is a directory
    let present_path = with_state(|s| s.present_path.clone().unwrap_or_else(|| "./".to_string()));
    let glued = path_join_display(&present_path, &shared);

    let is_single_dir = matches.len() == 1 && (is_dir(&shared) || is_dir(&glued));
    if is_single_dir {
        shared.push(std::path::MAIN_SEPARATOR);
    }

    // Compare after adding a directory separator.  Comparing the old common
    // prefix length dropped the separator when the user had already typed an
    // exact directory name (for example, `src` + Tab).
    let new_morsel = if shared.len() != *place {
        *place = shared.len();
        shared.clone()
    } else {
        if matches.len() == 1 {
            beep();
        }
        morsel.to_string()
    };

    // Show list if more than one possible completion
    if matches.len() > 1 {
        // Sort matches
        diralphasort(&mut matches);

        if !*listed {
            beep();
        }

        crate::winio::show_completion_candidates(&matches);
        *listed = true;
    }

    new_morsel
}

#[cfg(test)]
mod tests {
    use crate::definitions::{FormatType, LineData};
    use proptest::prelude::*;

    #[cfg(all(not(feature = "tiny"), any(unix, windows)))]
    use super::{create_lockfile, delete_lockfile, open_lockfile_for_create, write_lockfile};
    use super::{
        decode_file_data, encode_data, read_until_cancelled, separator_for_format,
        temporary_suffix, usable_parent,
    };
    use std::io::{self, Cursor, Read};
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    #[cfg(feature = "tabcomp")]
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[cfg(feature = "tabcomp")]
    static COMPLETION_REFRESHES: AtomicUsize = AtomicUsize::new(0);

    #[cfg(feature = "tabcomp")]
    fn count_completion_refresh() {
        COMPLETION_REFRESHES.fetch_add(1, Ordering::SeqCst);
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    static COMMAND_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[cfg(feature = "operatingdir")]
    struct TestOperatingRoot {
        previous_path: Option<String>,
        previous_root: Option<super::OperatingRoot>,
    }

    #[cfg(feature = "operatingdir")]
    impl TestOperatingRoot {
        fn install(path: &Path) -> Self {
            let display_path = std::fs::canonicalize(path).unwrap();
            let directory =
                cap_std::fs::Dir::open_ambient_dir(&display_path, cap_std::ambient_authority())
                    .unwrap();
            let previous_root = super::OPERATING_ROOT.with(|slot| {
                slot.borrow_mut().replace(super::OperatingRoot {
                    display_path: display_path.clone(),
                    dir: directory,
                })
            });
            let previous_path = crate::global::state().operating_dir.clone();
            crate::global::state_mut().operating_dir =
                Some(display_path.to_string_lossy().into_owned());
            Self {
                previous_path,
                previous_root,
            }
        }
    }

    #[cfg(feature = "operatingdir")]
    impl Drop for TestOperatingRoot {
        fn drop(&mut self) {
            super::OPERATING_ROOT.with(|slot| {
                *slot.borrow_mut() = self.previous_root.take();
            });
            crate::global::state_mut().operating_dir = self.previous_path.take();
        }
    }

    #[cfg(not(feature = "tiny"))]
    fn install_test_buffer(lines: &[&str]) -> Vec<crate::definitions::LinePtr> {
        use super::{make_new_buffer, make_new_node};
        use crate::global::{state, with_state_mut};

        assert!(!lines.is_empty());
        make_new_buffer();
        let first = {
            let editor = state();
            editor.openfile.as_ref().unwrap().filetop.clone().unwrap()
        };
        first.borrow_mut().data = lines[0].into();
        let mut nodes = vec![first.clone()];
        let mut previous = first;
        for (index, data) in lines.iter().enumerate().skip(1) {
            let node = make_new_node(Some(previous.clone()));
            node.borrow_mut().data = (*data).into();
            node.borrow_mut().lineno = (index + 1) as isize;
            previous.borrow_mut().next = Some(node.clone());
            nodes.push(node.clone());
            previous = node;
        }
        with_state_mut(|editor| {
            let buffer = editor.openfile.as_mut().unwrap();
            buffer.filebot = Some(previous);
            buffer.current = Some(nodes[0].clone());
            buffer.current_x = 0;
            buffer.mark = None;
        });
        nodes
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    fn current_buffer_lines() -> Vec<String> {
        use crate::global::state;

        let mut line = {
            let editor = state();
            editor
                .openfile
                .as_ref()
                .and_then(|buffer| buffer.filetop.clone())
        };
        let mut lines = Vec::new();
        while let Some(node) = line {
            let borrowed = node.borrow();
            lines.push(String::from_utf8_lossy(borrowed.data.as_bytes()).into_owned());
            line = borrowed.next.clone();
        }
        lines
    }

    #[test]
    fn encode_data_preserves_arbitrary_bytes_and_recodes_nul() {
        let valid = encode_data(b"hello");
        assert_eq!(valid.as_bytes(), b"hello");

        let invalid = encode_data(&[b'a', 0xff, 0, b'b']);
        assert_eq!(invalid.as_bytes(), &[b'a', 0xff, b'\n', b'b']);
        assert_eq!(
            invalid.external_bytes().collect::<Vec<_>>(),
            &[b'a', 0xff, 0, b'b']
        );
    }

    fn serialize_decoded(lines: &[LineData], format: FormatType) -> Vec<u8> {
        let mut output = Vec::new();
        for (index, line) in lines.iter().enumerate() {
            output.extend(line.external_bytes());
            if index + 1 < lines.len() {
                output.extend_from_slice(separator_for_format(format));
            }
        }
        output
    }

    fn physical_line_byte() -> impl Strategy<Value = u8> {
        any::<u8>().prop_filter("CR and LF are physical separators", |byte| {
            !matches!(*byte, b'\r' | b'\n')
        })
    }

    fn property_config() -> ProptestConfig {
        let mut config = ProptestConfig::with_cases(if cfg!(miri) { 4 } else { 128 });
        if cfg!(miri) {
            config.failure_persistence = None;
        }
        config
    }

    proptest! {
        #![proptest_config(property_config())]

        #[test]
        fn arbitrary_file_bytes_round_trip_without_conversion(
            input in prop::collection::vec(
                any::<u8>(),
                0..if cfg!(miri) { 256 } else { 32768 },
            ),
        ) {
            let (lines, format, _) = decode_file_data(&input, false);
            prop_assert_eq!(format, FormatType::NixFile);
            prop_assert_eq!(serialize_decoded(&lines, format), input);
        }

        #[test]
        fn arbitrary_content_round_trips_in_each_line_ending_format(
            lines in prop::collection::vec(
                prop::collection::vec(
                    physical_line_byte(),
                    0..if cfg!(miri) { 32 } else { 256 },
                ),
                2..if cfg!(miri) { 8 } else { 32 },
            ),
            format_index in 0u8..2,
        ) {
            let format = match format_index {
                0 => FormatType::NixFile,
                _ => FormatType::DosFile,
            };
            let separator = separator_for_format(format);
            let mut input = Vec::new();
            for (index, line) in lines.iter().enumerate() {
                input.extend_from_slice(line);
                if index + 1 < lines.len() {
                    input.extend_from_slice(separator);
                }
            }

            let (decoded, detected, _) = decode_file_data(&input, true);
            prop_assert_eq!(detected, format);
            prop_assert_eq!(serialize_decoded(&decoded, detected), input);
        }
    }

    #[test]
    fn no_convert_no_magic_round_trips_every_byte() {
        let input: Vec<u8> = (0..=255).collect();
        let (lines, format, _) = decode_file_data(&input, false);
        assert_eq!(format, FormatType::NixFile);
        assert_eq!(serialize_decoded(&lines, format), input);
    }

    #[test]
    fn first_separator_normalizes_mixed_line_endings_like_gnu() {
        let cases: &[(&[u8], &[u8], FormatType)] = &[
            // A stray CR before the first LF is data.
            (b"a\rb\nc", b"a\rb\nc", FormatType::NixFile),
            (b"a\nb\rc", b"a\nb\rc", FormatType::NixFile),
            (b"a\r\nb\nc", b"a\r\nb\r\nc", FormatType::DosFile),
            (b"a\nb\r\nc", b"a\nb\nc", FormatType::NixFile),
        ];
        for (input, expected, expected_format) in cases {
            let (lines, format, _) = decode_file_data(input, true);
            assert_eq!(format, *expected_format, "input={input:?}");
            assert_eq!(
                serialize_decoded(&lines, format),
                *expected,
                "input={input:?}"
            );
        }
    }

    #[test]
    #[cfg(feature = "tabcomp")]
    fn listings_have_directories_first_and_ignore_case() {
        let root = tempfile::tempdir().unwrap();
        for directory in ["zoo", "Bar"] {
            std::fs::create_dir(root.path().join(directory)).unwrap();
        }
        for file in ["b", "C", "a", "A"] {
            std::fs::write(root.path().join(file), "").unwrap();
        }
        let path = |name| root.path().join(name).to_str().unwrap().to_string();
        let mut names = ["b", "zoo", "C", "a", "Bar", "A"].map(path).to_vec();
        super::diralphasort(&mut names);
        assert_eq!(names, ["Bar", "zoo", "A", "a", "b", "C"].map(path));
    }

    #[test]
    fn decode_file_data_uses_first_separator_and_preserves_mixed_input() {
        use crate::definitions::FormatType;

        let (lines, format, count) = decode_file_data(b"one\r\ntwo\nthree\r\nfour", true);
        assert_eq!(format, FormatType::DosFile);
        assert_eq!(count, 4);
        assert_eq!(
            lines.iter().map(|line| line.as_bytes()).collect::<Vec<_>>(),
            [b"one".as_slice(), b"two", b"three", b"four"]
        );

        let (lines, format, count) = decode_file_data(b"one\ntwo\r\nthree", true);
        assert_eq!(format, FormatType::NixFile);
        assert_eq!(count, 3);
        assert_eq!(
            lines.iter().map(|line| line.as_bytes()).collect::<Vec<_>>(),
            [b"one".as_slice(), b"two", b"three"]
        );
    }

    #[test]
    fn stray_cr_stays_data_and_file_round_trips_byte_identically() {
        use crate::definitions::FormatType;

        // Issue #56: a lone CR must not turn the file into one with CR line endings
        // (which split at every CR/LF and rewrote all endings on save).
        let input: &[u8] = b"one\rtwo\nthree\n";
        let (lines, format, count) = decode_file_data(input, true);
        assert_eq!(format, FormatType::NixFile);
        assert_eq!(count, 2);
        assert_eq!(
            lines.iter().map(|line| line.as_bytes()).collect::<Vec<_>>(),
            [b"one\rtwo".as_slice(), b"three", b""]
        );
        assert_eq!(serialize_decoded(&lines, format), input);

        // A trailing standalone CR at EOF is data too, not a line ending.
        let (lines, format, count) = decode_file_data(b"one\rtwo\r", true);
        assert_eq!(format, FormatType::NixFile);
        assert_eq!(count, 1);
        assert_eq!(
            lines.iter().map(|line| line.as_bytes()).collect::<Vec<_>>(),
            [b"one\rtwo\r".as_slice()]
        );

        // With conversion disabled every byte survives untouched.
        let (lines, format, count) = decode_file_data(b"one\rtwo\r\n", false);
        assert_eq!(format, FormatType::NixFile);
        assert_eq!(count, 1);
        assert_eq!(
            lines.iter().map(|line| line.as_bytes()).collect::<Vec<_>>(),
            [b"one\rtwo\r".as_slice(), b""]
        );
    }

    #[test]
    fn separators_match_each_retained_format() {
        use crate::definitions::FormatType;

        assert_eq!(separator_for_format(FormatType::NixFile), b"\n");
        assert_eq!(separator_for_format(FormatType::DosFile), b"\r\n");
        assert_eq!(separator_for_format(FormatType::Unspecified), b"\n");
    }

    #[cfg(not(feature = "tiny"))]
    #[test]
    fn enospc_is_recognized_from_any_write_site() {
        // Issue #59: every fallible write now funnels through this check
        // before deciding whether the disk-full warning applies.
        let kind_only = std::io::Error::from(std::io::ErrorKind::StorageFull);
        assert!(super::is_enospc_error(&kind_only));
        #[cfg(unix)]
        {
            let enospc = std::io::Error::from_raw_os_error(libc::ENOSPC);
            assert!(super::is_enospc_error(&enospc));
        }
        assert!(!super::is_enospc_error(&std::io::Error::other("nope")));
    }

    #[test]
    fn bare_filename_parent_is_current_directory() {
        assert_eq!(usable_parent(Path::new("nano.txt")), Path::new("."));
        assert_eq!(usable_parent(Path::new("./nano.txt")), Path::new("."));
    }

    #[test]
    fn temporary_suffix_uses_only_the_final_path_component() {
        assert_eq!(temporary_suffix("dir.with.dot/file"), "");
        assert_eq!(temporary_suffix("archive.tar.gz"), ".gz");
        assert_eq!(temporary_suffix(".nanorc"), "");
    }

    #[cfg(feature = "tabcomp")]
    #[test]
    fn filename_completion_covers_zero_one_many_hidden_and_unicode_matches() {
        use super::filename_completion;

        let directory = tempfile::tempdir().unwrap();
        for name in ["alpha", "alpine", "solo", ".secret", "猫一", "猫二"] {
            std::fs::write(directory.path().join(name), b"").unwrap();
        }
        crate::global::state_mut().present_path =
            Some(directory.path().to_string_lossy().into_owned());

        assert!(filename_completion("missing").is_empty());
        assert_eq!(filename_completion("sol"), ["solo"]);

        let mut many = filename_completion("al");
        many.sort();
        assert_eq!(many, ["alpha", "alpine"]);

        assert_eq!(filename_completion("."), [".secret"]);

        let mut unicode = filename_completion("猫");
        unicode.sort();
        assert_eq!(unicode, ["猫一", "猫二"]);
    }

    #[cfg(feature = "tabcomp")]
    #[test]
    fn input_tab_appends_exact_directory_with_the_native_separator() {
        use super::input_tab;

        let directory = tempfile::tempdir().unwrap();
        let nested = directory.path().join("nested");
        std::fs::create_dir_all(nested.join("folder")).unwrap();
        crate::global::state_mut().present_path =
            Some(directory.path().to_string_lossy().into_owned());

        let separator = std::path::MAIN_SEPARATOR;
        let morsel = format!("nested{separator}folder");
        let mut place = morsel.len();
        let mut listed = false;
        let completed = input_tab(&morsel, &mut place, count_completion_refresh, &mut listed);

        assert_eq!(completed, format!("nested{separator}folder{separator}"));
        assert_eq!(place, completed.len());
        assert!(!listed);
    }

    #[cfg(feature = "tabcomp")]
    #[test]
    fn input_tab_lists_many_and_refreshes_a_stale_list_for_zero_or_one() {
        use super::input_tab;

        let directory = tempfile::tempdir().unwrap();
        for name in ["alpha", "alpine", "solo"] {
            std::fs::write(directory.path().join(name), b"").unwrap();
        }
        crate::global::with_state_mut(|state| {
            state.present_path = Some(directory.path().to_string_lossy().into_owned());
            // A zero-height synthetic edit view keeps this behavior test from
            // painting escape sequences; winio's pure tests verify geometry.
            state.editwinrows = 0;
            state.midwin.rows = 0;
            state.midwin.cols = 20;
        });

        COMPLETION_REFRESHES.store(0, Ordering::SeqCst);
        let mut place = 2;
        let mut listed = false;
        let common = input_tab("al", &mut place, count_completion_refresh, &mut listed);
        assert_eq!(common, "alp");
        assert_eq!(place, 3);
        assert!(listed);
        assert_eq!(COMPLETION_REFRESHES.load(Ordering::SeqCst), 0);

        place = "missing".len();
        let unchanged = input_tab("missing", &mut place, count_completion_refresh, &mut listed);
        assert_eq!(unchanged, "missing");
        assert!(!listed);
        assert_eq!(COMPLETION_REFRESHES.load(Ordering::SeqCst), 1);

        // A single completion also removes a previously displayed list.
        listed = true;
        place = 3;
        let single = input_tab("sol", &mut place, count_completion_refresh, &mut listed);
        assert_eq!(single, "solo");
        assert!(!listed);
        assert_eq!(COMPLETION_REFRESHES.load(Ordering::SeqCst), 2);
    }

    #[cfg(not(feature = "tiny"))]
    #[test]
    fn backup_names_look_like_those_of_gnu_nano_and_always_fit() {
        use super::flattened_path;

        assert_eq!(
            flattened_path(Path::new("/home/me/notes.txt")),
            "!home!me!notes.txt"
        );

        let deep = format!("/{}/notes", "directory é/".repeat(40));
        let deeper = format!("/x{deep}");
        let name = flattened_path(Path::new(&deep));
        assert!(name.len() <= 255 - "~.99999".len());
        let name = name.to_str().unwrap();
        assert!(name.ends_with("!directory é!!notes"));
        assert!(!name.contains('/'));
        assert_ne!(name, flattened_path(Path::new(&deeper)).to_str().unwrap());
    }

    struct InterruptedOnce {
        interrupted: bool,
        bytes: Cursor<Vec<u8>>,
    }

    impl Read for InterruptedOnce {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            if !self.interrupted {
                self.interrupted = true;
                return Err(io::Error::from(io::ErrorKind::Interrupted));
            }
            self.bytes.read(buffer)
        }
    }

    #[test]
    fn chunked_reader_retries_eintr_and_stops_on_cancel() {
        let cancelled = AtomicBool::new(false);
        let mut reader = InterruptedOnce {
            interrupted: false,
            bytes: Cursor::new(b"complete".to_vec()),
        };
        let (bytes, was_cancelled) = read_until_cancelled(&mut reader, &cancelled).unwrap();
        assert_eq!(bytes, b"complete");
        assert!(!was_cancelled);

        cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
        let mut unread = Cursor::new(b"must not be read".to_vec());
        let (bytes, was_cancelled) = read_until_cancelled(&mut unread, &cancelled).unwrap();
        assert!(bytes.is_empty());
        assert!(was_cancelled);
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn cancelled_read_does_not_ingraft_its_partial_chunk() {
        // This reader sets the process-wide cancellation flag used by file I/O.
        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        struct CancelAfterOneChunk(bool);

        impl Read for CancelAfterOneChunk {
            fn read(&mut self, destination: &mut [u8]) -> io::Result<usize> {
                if self.0 {
                    return Ok(0);
                }
                self.0 = true;
                let partial = b"partial\ncontent";
                destination[..partial.len()].copy_from_slice(partial);
                crate::nano::CONTROL_C_WAS_PRESSED.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(partial.len())
            }
        }

        install_test_buffer(&["original", ""]);
        assert!(!super::read_file_impl(
            CancelAfterOneChunk(false),
            false,
            "cancelled input",
            true,
        ));
        assert_eq!(current_buffer_lines(), ["original", ""]);
    }

    #[cfg(all(unix, feature = "operatingdir"))]
    #[test]
    fn retained_root_rejects_parent_and_leaf_symlink_swaps_but_follows_inner_links() {
        use super::{open_path, outside_of_confinement};
        use std::io::Read as _;
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let inside = root.path().join("inside");
        std::fs::create_dir(&inside).unwrap();
        std::fs::write(inside.join("document"), b"inside").unwrap();
        std::fs::write(outside.path().join("document"), b"outside").unwrap();
        let _guard = TestOperatingRoot::install(root.path());

        let parent_link = root.path().join("parent");
        symlink("inside", &parent_link).unwrap();
        let through_parent = parent_link.join("document");
        assert!(!outside_of_confinement(
            through_parent.to_str().unwrap(),
            false,
        ));

        // A normal relative symlink whose target remains beneath the root is
        // supported and resolves to the intended object.
        let mut file = open_path(&through_parent).unwrap();
        let mut contents = String::new();
        file.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "inside");

        // Replacing an already-approved parent with an outside symlink cannot
        // redirect the subsequent authority-bearing open.
        std::fs::remove_file(&parent_link).unwrap();
        symlink(outside.path(), &parent_link).unwrap();
        assert!(open_path(&through_parent).is_err());
        assert_eq!(
            std::fs::read(outside.path().join("document")).unwrap(),
            b"outside"
        );

        let leaf_link = root.path().join("leaf");
        symlink("inside/document", &leaf_link).unwrap();
        assert!(!outside_of_confinement(leaf_link.to_str().unwrap(), false));
        std::fs::remove_file(&leaf_link).unwrap();
        symlink(outside.path().join("document"), &leaf_link).unwrap();
        assert!(open_path(&leaf_link).is_err());
        assert_eq!(
            std::fs::read(outside.path().join("document")).unwrap(),
            b"outside"
        );
    }

    #[cfg(all(unix, feature = "operatingdir", not(feature = "tiny")))]
    #[test]
    fn writes_locks_directory_reads_and_staged_installs_cannot_cross_swapped_parent() {
        use super::{
            PathOpenOptions, confined_read_dir, create_staging_file, open_lockfile_for_create,
            open_path_with, outside_of_confinement,
        };
        use std::io::Write as _;
        use std::os::unix::fs::symlink;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let inside = root.path().join("inside");
        std::fs::create_dir(&inside).unwrap();
        std::fs::write(outside.path().join("victim"), b"untouched").unwrap();
        let _guard = TestOperatingRoot::install(root.path());

        let parent_link = root.path().join("parent");
        symlink("inside", &parent_link).unwrap();
        let target = parent_link.join("victim");
        assert!(!outside_of_confinement(target.to_str().unwrap(), false));

        // Create staging while the parent is legitimate, then exchange the
        // parent before both the direct write and the final atomic rename.
        let mut staging = create_staging_file(&parent_link, ".nano-test.").unwrap();
        staging.as_file_mut().write_all(b"candidate").unwrap();
        std::fs::remove_file(&parent_link).unwrap();
        symlink(outside.path(), &parent_link).unwrap();

        assert!(
            open_path_with(
                &target,
                PathOpenOptions {
                    write: true,
                    create: true,
                    truncate: true,
                    mode: 0o666,
                    ..PathOpenOptions::default()
                }
            )
            .is_err()
        );
        assert!(open_lockfile_for_create(&parent_link.join(".victim.swp")).is_err());
        assert!(confined_read_dir(parent_link.to_str().unwrap()).is_err());
        assert!(staging.persist(&target).is_err());

        assert_eq!(
            std::fs::read(outside.path().join("victim")).unwrap(),
            b"untouched"
        );
        assert!(!outside.path().join(".victim.swp").exists());
    }

    #[cfg(all(windows, feature = "operatingdir"))]
    #[test]
    fn capability_staging_replaces_an_existing_windows_file() {
        use super::create_staging_file;
        use std::io::Write as _;

        let root = tempfile::tempdir().unwrap();
        let root_path = std::fs::canonicalize(root.path()).unwrap();
        let nested = root_path.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let target = nested.join("document");
        std::fs::write(&target, b"old contents").unwrap();
        let _guard = TestOperatingRoot::install(&root_path);

        let mut staging = create_staging_file(&nested, ".nano-test.").unwrap();
        staging.as_file_mut().write_all(b"new contents").unwrap();
        staging.as_file().sync_all().unwrap();
        staging.persist(&target).unwrap();

        assert_eq!(std::fs::read(&target).unwrap(), b"new contents");
    }

    #[cfg(all(unix, feature = "operatingdir"))]
    #[test]
    fn operating_dir_init_refuses_components_swapped_after_canonicalization() {
        use std::os::unix::fs::symlink;

        let holder = tempfile::tempdir().unwrap();
        let parent = holder.path().join("parent");
        let elsewhere = holder.path().join("elsewhere");
        std::fs::create_dir_all(parent.join("root")).unwrap();
        std::fs::create_dir_all(elsewhere.join("root")).unwrap();
        std::fs::write(parent.join("root").join("marker"), b"intended").unwrap();
        std::fs::write(elsewhere.join("root").join("marker"), b"substitute").unwrap();

        // Issue #83: canonicalize, then a parent component is exchanged for a
        // symlink before the directory is opened.  The name now leads to the
        // substitute -- which is what chdir(name) + open(".") used to bind.
        let canonical =
            super::canonical_operating_dir(parent.join("root").to_str().unwrap()).unwrap();
        let parked = holder.path().join("parked");
        std::fs::rename(&parent, &parked).unwrap();
        symlink(&elsewhere, &parent).unwrap();
        let by_name =
            cap_std::fs::Dir::open_ambient_dir(&canonical, cap_std::ambient_authority()).unwrap();
        assert_eq!(by_name.read("marker").unwrap(), b"substitute");
        assert!(super::open_canonical_dir(&canonical).is_err());

        // The same for the final component.
        std::fs::remove_file(&parent).unwrap();
        std::fs::rename(&parked, &parent).unwrap();
        std::fs::rename(parent.join("root"), parent.join("old-root")).unwrap();
        symlink(elsewhere.join("root"), parent.join("root")).unwrap();
        assert!(super::open_canonical_dir(&canonical).is_err());

        // Undisturbed, the handle is the directory the canonical name shows.
        std::fs::remove_file(parent.join("root")).unwrap();
        std::fs::rename(parent.join("old-root"), parent.join("root")).unwrap();
        let held = super::open_canonical_dir(&canonical).unwrap();
        assert_eq!(held.read("marker").unwrap(), b"intended");
        assert!(super::open_canonical_dir(Path::new("/")).is_ok());
        assert!(super::open_canonical_dir(Path::new("relative/root")).is_err());
    }

    #[cfg(feature = "operatingdir")]
    #[test]
    fn operating_dir_resolves_while_its_capability_is_still_unopened() {
        let directory = tempfile::tempdir().unwrap();
        let requested = directory.path().to_string_lossy().into_owned();
        let previous = crate::global::state().operating_dir.clone();
        // The state during init_operating_dir: configured, not yet opened.
        crate::global::state_mut().operating_dir = Some(requested.clone());

        assert!(super::get_full_path_buf(directory.path()).is_none());
        let canonical = super::canonical_operating_dir(&requested).unwrap();
        assert!(super::open_canonical_dir(&canonical).is_ok());
        assert!(super::canonical_operating_dir("").is_err());

        crate::global::state_mut().operating_dir = previous;
    }

    #[cfg(all(windows, feature = "operatingdir"))]
    #[test]
    fn capability_rename_lands_in_the_held_parent_even_after_a_junction_swap() {
        use super::{create_staging_file, rename_into_directory_on_windows};
        use std::io::Write as _;

        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let root_path = std::fs::canonicalize(root.path()).unwrap();
        let nested = root_path.join("nested");
        std::fs::create_dir(&nested).unwrap();
        let _guard = TestOperatingRoot::install(&root_path);

        let mut staging = create_staging_file(&root_path, ".nano-test.").unwrap();
        staging.as_file_mut().write_all(b"candidate").unwrap();
        // cap-std opens directories without FILE_SHARE_DELETE, so while
        // nano holds the parent nobody can rename it (ERROR_SHARING_VIOLATION).
        // To stage the swap at all, hold this parent with delete sharing --
        // the most permissive handle the rename could be given.
        let held_parent = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows::Win32::Storage::FileSystem::{
                FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
            };
            let directory = std::fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_BACKUP_SEMANTICS.0)
                .share_mode((FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE).0)
                .open(&nested)
                .unwrap();
            cap_std::fs::Dir::from_std_file(directory)
        };

        // Issue #84: after the parent was resolved, its name is redirected
        // through a junction to a directory outside the operating root.
        std::fs::rename(&nested, root_path.join("displaced")).unwrap();
        let junction = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&nested)
            .arg(outside.path())
            .output()
            .unwrap();
        assert!(junction.status.success(), "{junction:?}");

        rename_into_directory_on_windows(
            staging.as_file(),
            &held_parent,
            std::ffi::OsStr::new("document"),
        )
        .unwrap();
        assert_eq!(
            std::fs::read(root_path.join("displaced").join("document")).unwrap(),
            b"candidate"
        );
        assert!(!outside.path().join("document").exists());
        std::fs::remove_dir(&nested).unwrap();
    }

    #[cfg(all(unix, feature = "operatingdir"))]
    #[test]
    fn replacing_the_operating_directory_name_does_not_replace_its_capability() {
        use super::open_path;
        use std::io::Read as _;

        let holder = tempfile::tempdir().unwrap();
        let named_root = holder.path().join("root");
        let displaced_root = holder.path().join("displaced");
        std::fs::create_dir(&named_root).unwrap();
        std::fs::write(named_root.join("document"), b"original root").unwrap();
        let _guard = TestOperatingRoot::install(&named_root);

        std::fs::rename(&named_root, &displaced_root).unwrap();
        std::fs::create_dir(&named_root).unwrap();
        std::fs::write(named_root.join("document"), b"replacement root").unwrap();

        let mut file = open_path(&named_root.join("document")).unwrap();
        let mut contents = String::new();
        file.read_to_string(&mut contents).unwrap();
        assert_eq!(contents, "original root");
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn lock_creation_is_exclusive_and_never_follows_symlinks() {
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let existing = directory.path().join("existing.swp");
        std::fs::write(&existing, b"owned by someone else").unwrap();
        assert!(open_lockfile_for_create(&existing).is_err());
        assert_eq!(std::fs::read(&existing).unwrap(), b"owned by someone else");

        let victim = directory.path().join("victim");
        let link = directory.path().join("link.swp");
        std::fs::write(&victim, b"do not truncate").unwrap();
        symlink(&victim, &link).unwrap();
        assert!(open_lockfile_for_create(&link).is_err());
        assert!(super::open_and_check_lockfile(&link, false).is_err());
        assert_eq!(std::fs::read(&victim).unwrap(), b"do not truncate");
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn an_existing_lock_is_replaced_by_our_own() {
        let directory = tempfile::tempdir().unwrap();
        let document = directory.path().join("document");
        let lock_path = directory.path().join(".document.swp");
        std::fs::write(&lock_path, b"a stale lock of another editor").unwrap();

        let (path, file) = super::do_lockfile(&document, false).unwrap().unwrap();
        assert_eq!(path, lock_path);
        let contents = std::fs::read(&lock_path).unwrap();
        assert_eq!(contents[..2], [0x62, 0x30]);
        assert!(super::delete_lockfile(&lock_path, Some(&file)));
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn concurrent_lock_acquisition_has_one_winner() {
        use std::sync::{Arc, Barrier};

        let directory = tempfile::tempdir().unwrap();
        let path = Arc::new(directory.path().join("contended.swp"));
        let barrier = Arc::new(Barrier::new(8));
        let workers: Vec<_> = (0..8)
            .map(|_| {
                let path = Arc::clone(&path);
                let barrier = Arc::clone(&barrier);
                std::thread::spawn(move || {
                    barrier.wait();
                    open_lockfile_for_create(&path).is_ok()
                })
            })
            .collect();
        let winners = workers
            .into_iter()
            .map(|worker| worker.join().unwrap())
            .filter(|won| *won)
            .count();
        assert_eq!(winners, 1);
    }

    #[cfg(all(not(feature = "tiny"), any(unix, windows)))]
    #[test]
    fn retained_lock_descriptor_rejects_writes_and_unlinks_after_path_replacement() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owned.swp");
        let displaced = directory.path().join("displaced.swp");
        let mut held = create_lockfile(&path, Path::new("document"), false).unwrap();
        std::fs::rename(&path, &displaced).unwrap();
        std::fs::write(&path, b"racing editor").unwrap();

        assert!(!write_lockfile(
            &mut held,
            &path,
            Path::new("document"),
            true,
        ));
        assert!(!delete_lockfile(path.to_str().unwrap(), Some(&held)));
        assert_eq!(std::fs::read(&path).unwrap(), b"racing editor");
    }

    #[cfg(all(not(feature = "tiny"), any(unix, windows)))]
    #[test]
    fn retained_lock_descriptor_allows_its_own_name_to_be_unlinked() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("owned.swp");
        let held = create_lockfile(&path, Path::new("document"), false).unwrap();

        assert!(delete_lockfile(path.to_str().unwrap(), Some(&held)));
        assert!(!path.exists());
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn backup_replacement_is_complete_and_does_not_follow_destination_symlink() {
        use super::{make_backup_of, stat_with_alloc};
        use crate::global::state_mut;
        use std::os::unix::fs::symlink;

        let directory = tempfile::tempdir().unwrap();
        let original = directory.path().join("document");
        let backup = directory.path().join("document~");
        let victim = directory.path().join("unrelated");
        std::fs::write(&original, b"complete new backup").unwrap();
        std::fs::write(&victim, b"must survive").unwrap();
        symlink(&victim, &backup).unwrap();
        state_mut().backup_dir = None;

        let info = stat_with_alloc(original.to_str().unwrap()).unwrap();
        assert!(make_backup_of(&original, &info));
        assert_eq!(std::fs::read(&backup).unwrap(), b"complete new backup");
        assert_eq!(std::fs::read(&victim).unwrap(), b"must survive");
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn arbitrary_document_bytes_round_trip_through_open_and_save() {
        use crate::global::state_mut;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("all-bytes.bin");

        // CR and LF are physical line-ending bytes in converted mode.  Every
        // other byte, including NUL and all malformed UTF-8, is line content.
        let line: Vec<u8> = (0..=255)
            .filter(|byte| !matches!(*byte, b'\r' | b'\n'))
            .collect();
        let mut document = line.clone();
        document.push(b'\n');
        document.extend(line.iter().rev());
        document.push(b'\n');
        std::fs::write(&target, &document).unwrap();

        state_mut().flags = [0; 4];
        state_mut().backup_dir = None;
        assert!(super::open_buffer_impl(&target, true));
        state_mut().openfile.as_mut().unwrap().modified = true;
        assert_eq!(super::write_it_out(false, false), 1);
        assert_eq!(std::fs::read(&target).unwrap(), document);

        state_mut().openfile = None;
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn non_utf8_filename_round_trips_through_open_edit_save_and_backup() {
        use crate::global::{state, state_mut, with_state};
        use std::os::unix::ffi::OsStrExt;

        // open_buffer_impl swaps the SIGINT handler around the read; keep the
        // command tests (which raise SIGINT) from overlapping with that window.
        let _serial = COMMAND_TEST_LOCK.lock().unwrap();

        let directory = tempfile::tempdir().unwrap();
        let weird = std::ffi::OsStr::from_bytes(b"weird-\xFF-name");
        let target = directory.path().join(weird);
        std::fs::write(&target, b"first line\n").unwrap();

        state_mut().flags = [0; 4];
        state_mut().backup_dir = None;
        assert!(super::open_buffer_impl(&target, true));

        // The authoritative path keeps the exact bytes; the display string is
        // the lossy rendering used only for the UI.
        let (stored_path, stored_display) = with_state(|editor| {
            let buffer = editor.openfile.as_ref().unwrap();
            (buffer.filename_path.clone(), buffer.filename.clone())
        });
        assert_eq!(
            stored_path.file_name().unwrap().as_bytes(),
            b"weird-\xFF-name"
        );
        assert!(stored_display.contains('\u{fffd}'));
        assert_eq!(current_buffer_lines(), ["first line", ""]);

        // Edit the buffer, then save through the unprompted write_it_out path
        // (the do_savefile flow), with backups enabled.
        let first = state().openfile.as_ref().unwrap().filetop.clone().unwrap();
        first.borrow_mut().data = "second version".into();
        crate::SET!(crate::definitions::MAKE_BACKUP);
        assert_eq!(super::write_it_out(false, false), 1);

        // The save landed at the exact original byte-name, and the backup at
        // its byte-preserved sibling "<name>~" ...
        assert_eq!(std::fs::read(&target).unwrap(), b"second version\n");
        let mut backup_name = weird.to_os_string();
        backup_name.push("~");
        let backup = directory.path().join(&backup_name);
        assert_eq!(std::fs::read(&backup).unwrap(), b"first line\n");

        // ... and NOT at any lossily-converted name.
        assert!(!directory.path().join("weird-\u{fffd}-name").exists());
        assert!(!directory.path().join("weird-\u{fffd}-name~").exists());
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn lockfile_for_non_utf8_filename_uses_byte_preserved_sibling_name() {
        use std::os::unix::ffi::OsStrExt;

        let directory = tempfile::tempdir().unwrap();
        let target = directory
            .path()
            .join(std::ffi::OsStr::from_bytes(b"weird-\xFF-name"));
        std::fs::write(&target, b"content\n").unwrap();

        let (lock_path, lock_file) = super::do_lockfile(&target, false)
            .unwrap()
            .expect("lock creation should succeed");

        // The lock is the byte-preserved sibling ".<name>.swp" ...
        assert_eq!(
            lock_path.file_name().unwrap().as_bytes(),
            b".weird-\xFF-name.swp"
        );
        let lockdata = std::fs::read(&lock_path).unwrap();
        assert_eq!(lockdata.len(), super::LOCKSIZE);
        // ... and it records the locked file's exact bytes, not a lossy form.
        let recorded = &lockdata[108..108 + target.as_os_str().as_bytes().len()];
        assert_eq!(recorded, target.as_os_str().as_bytes());
        assert!(!directory.path().join(".weird-\u{fffd}-name.swp").exists());

        // Deletion also goes through the byte-preserved name.
        assert!(super::delete_lockfile(&lock_path, Some(&lock_file)));
        assert!(!lock_path.exists());
    }

    #[cfg(not(feature = "tiny"))]
    #[test]
    fn prepend_installs_only_the_complete_staged_result() {
        use super::{make_new_buffer, make_new_node, write_file};
        use crate::definitions::KindOfWritingType;
        use crate::global::{state, state_mut, with_state_mut};

        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("document");
        std::fs::write(&target, b"old contents\n").unwrap();

        state_mut().flags = [0; 4];
        make_new_buffer();
        let first = state().openfile.as_ref().unwrap().filetop.clone().unwrap();
        first.borrow_mut().data = "new contents".into();
        let end = make_new_node(Some(first.clone()));
        end.borrow_mut().lineno = 2;
        first.borrow_mut().next = Some(end.clone());
        with_state_mut(|editor| {
            let buffer = editor.openfile.as_mut().unwrap();
            buffer.filebot = Some(end);
        });

        assert!(write_file(
            target.to_str().unwrap(),
            None,
            true,
            KindOfWritingType::Prepend,
            false,
        ));
        assert_eq!(
            std::fs::read(&target).unwrap(),
            b"new contents\nold contents\n"
        );
        assert!(std::fs::read_dir(directory.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .starts_with(".nano-prepend.")
        }));
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    fn install_new_contents_buffer() {
        use super::{make_new_buffer, make_new_node};
        use crate::global::{state, state_mut, with_state_mut};

        state_mut().flags = [0; 4];
        make_new_buffer();
        let first = state().openfile.as_ref().unwrap().filetop.clone().unwrap();
        first.borrow_mut().data = "new contents".into();
        let end = make_new_node(Some(first.clone()));
        end.borrow_mut().lineno = 2;
        first.borrow_mut().next = Some(end.clone());
        with_state_mut(|editor| editor.openfile.as_mut().unwrap().filebot = Some(end));
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn checked_overwrite_and_append_refuse_a_destination_swapped_for_a_symlink() {
        use super::{checked_target_of, remember_checked_target, write_file};
        use crate::definitions::KindOfWritingType;
        use std::os::unix::fs::symlink;

        // write_file swaps the SIGINT handler around the open; keep the
        // command tests (which raise SIGINT) from overlapping with that.
        let _serial = COMMAND_TEST_LOCK.lock().unwrap();

        // Issue #79: the prompts check the name, then the save re-opens it.
        // A swap in between must not truncate or append to another file.
        for method in [KindOfWritingType::Overwrite, KindOfWritingType::Append] {
            let directory = tempfile::tempdir().unwrap();
            let target = directory.path().join("document");
            let victim = directory.path().join("victim");
            std::fs::write(&target, b"old contents\n").unwrap();
            std::fs::write(&victim, b"not yours\n").unwrap();
            install_new_contents_buffer();

            remember_checked_target(&target, checked_target_of(&target));
            std::fs::rename(&target, directory.path().join("moved")).unwrap();
            symlink(&victim, &target).unwrap();

            assert!(!write_file(&target, None, true, method, false));
            assert_eq!(std::fs::read(&victim).unwrap(), b"not yours\n");
        }
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn checked_save_to_a_new_name_does_not_follow_a_planted_symlink() {
        use super::{checked_target_of, remember_checked_target, write_file};
        use crate::definitions::KindOfWritingType;
        use std::os::unix::fs::symlink;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();

        let directory = tempfile::tempdir().unwrap();
        let target = directory.path().join("new-document");
        let victim = directory.path().join("victim");
        std::fs::write(&victim, b"not yours\n").unwrap();
        install_new_contents_buffer();

        remember_checked_target(&target, checked_target_of(&target));
        symlink(&victim, &target).unwrap();

        assert!(!write_file(
            &target,
            None,
            true,
            KindOfWritingType::Overwrite,
            false
        ));
        assert_eq!(std::fs::read(&victim).unwrap(), b"not yours\n");
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn checked_overwrite_still_writes_to_a_fifo() {
        use super::{checked_target_of, remember_checked_target, write_file};
        use crate::definitions::KindOfWritingType;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();

        // Writing a buffer into a named pipe works upstream (O_TRUNC is
        // ignored there); binding the save must not turn it into EINVAL from
        // truncating a non-regular file.
        let directory = tempfile::tempdir().unwrap();
        let fifo = directory.path().join("pipe");
        let name = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(name.as_ptr(), 0o600) }, 0);
        install_new_contents_buffer();

        let reader_path = fifo.clone();
        let reader = std::thread::spawn(move || std::fs::read(reader_path).unwrap());
        remember_checked_target(&fifo, checked_target_of(&fifo));
        let saved = write_file(&fifo, None, true, KindOfWritingType::Overwrite, false);
        if !saved {
            // Give the blocked reader its writer so the test reports, not hangs.
            drop(std::fs::OpenOptions::new().write(true).open(&fifo));
        }
        let received = reader.join().unwrap();

        assert!(saved);
        assert_eq!(received, b"new contents\n");
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn checked_overwrite_writes_through_an_opened_symlink_and_backs_up_from_it() {
        use super::{checked_target_of, remember_checked_target, write_file};
        use crate::definitions::{KindOfWritingType, MAKE_BACKUP};
        use crate::global::{flag_index, flag_mask, state, state_mut};
        use std::os::unix::fs::MetadataExt;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();

        // A deliberately edited symlink (dotfiles) keeps saving through the
        // link: the check compares the identity after resolution.
        let directory = tempfile::tempdir().unwrap();
        let real = directory.path().join("real");
        let link = directory.path().join("link");
        std::fs::write(&real, b"old contents\n").unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        install_new_contents_buffer();
        state_mut().flags[flag_index(MAKE_BACKUP)] |= flag_mask(MAKE_BACKUP);
        state_mut().backup_dir = None;

        remember_checked_target(&link, checked_target_of(&link));
        assert!(write_file(
            &link,
            None,
            true,
            KindOfWritingType::Overwrite,
            true
        ));
        state_mut().flags = [0; 4];

        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(std::fs::read(&real).unwrap(), b"new contents\n");
        assert_eq!(
            std::fs::read(directory.path().join("link~")).unwrap(),
            b"old contents\n"
        );
        // statinfo describes the file that was written.
        let recorded = state().openfile.as_ref().unwrap().statinfo.clone().unwrap();
        assert_eq!(recorded.st_ino, std::fs::metadata(&real).unwrap().ino());
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn command_session_restores_signal_termios_tracking_state() {
        use super::{
            CommandSession, PID_OF_COMMAND, PID_OF_SENDER, SHOULD_PIPE, cancel_command_trampoline,
        };
        use std::sync::atomic::Ordering;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        let mut before: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut before) },
            0
        );

        let session = CommandSession::start(false).unwrap();
        let mut during: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut during) },
            0
        );
        assert_eq!(
            during.sa_sigaction,
            cancel_command_trampoline as *const () as libc::sighandler_t
        );
        PID_OF_COMMAND.store(41, Ordering::SeqCst);
        PID_OF_SENDER.store(42, Ordering::SeqCst);
        SHOULD_PIPE.store(true, Ordering::SeqCst);
        drop(session);

        let mut after: libc::sigaction = unsafe { std::mem::zeroed() };
        assert_eq!(
            unsafe { libc::sigaction(libc::SIGINT, std::ptr::null(), &mut after) },
            0
        );
        assert_eq!(after.sa_sigaction, before.sa_sigaction);
        assert_eq!(PID_OF_COMMAND.load(Ordering::SeqCst), -1);
        assert_eq!(PID_OF_SENDER.load(Ordering::SeqCst), -1);
        assert!(!SHOULD_PIPE.load(Ordering::SeqCst));
    }

    #[cfg(not(feature = "tiny"))]
    #[test]
    fn the_most_telling_line_of_a_failed_command_is_shown() {
        use super::complaint_in_output;

        for (output, expected) in [
            ("", "---"),
            ("\r\n", "---"),
            ("File Not Found\r\n", "File Not Found"),
            (
                "'foo' is not recognized as an internal or external command,\r\n\
                 operable program or batch file.\r\n",
                "'foo' is not recognized as an internal or external command,",
            ),
            ("one\ntwo\nthe last one\n\n", "the last one"),
            ("output\nfoo: No such file\n", "No such file"),
        ] {
            assert_eq!(complaint_in_output(output.as_bytes()), expected);
        }
    }

    #[cfg(not(feature = "tiny"))]
    #[test]
    fn only_on_windows_a_command_gets_the_line_endings_of_the_file() {
        use super::{FormatType, command_input_snapshot};
        use crate::global::with_state_mut;

        let nodes = install_test_buffer(&["alpha", "beta", ""]);
        with_state_mut(|editor| {
            editor.openfile.as_mut().unwrap().fmt = FormatType::DosFile;
        });
        let expected = if cfg!(windows) {
            "alpha\r\nbeta\r\n"
        } else {
            "alpha\nbeta\n"
        };
        assert_eq!(command_input_snapshot(), expected.as_bytes());

        with_state_mut(|editor| {
            let buffer = editor.openfile.as_mut().unwrap();
            buffer.mark = Some(nodes[0].clone());
            buffer.mark_x = 2;
            buffer.current = Some(nodes[1].clone());
            buffer.current_x = 2;
        });
        let expected = if cfg!(windows) {
            "pha\r\nbe"
        } else {
            "pha\nbe"
        };
        assert_eq!(command_input_snapshot(), expected.as_bytes());
    }

    #[cfg(not(feature = "tiny"))]
    #[test]
    fn command_snapshot_uses_marked_region_or_full_buffer() {
        use super::command_input_snapshot;
        use crate::global::with_state_mut;

        let nodes = install_test_buffer(&["alpha", "beta", ""]);
        assert_eq!(command_input_snapshot(), b"alpha\nbeta\n");

        with_state_mut(|editor| {
            let buffer = editor.openfile.as_mut().unwrap();
            buffer.mark = Some(nodes[0].clone());
            buffer.mark_x = 2;
            buffer.current = Some(nodes[1].clone());
            buffer.current_x = 2;
        });
        assert_eq!(command_input_snapshot(), b"pha\nbe");
    }

    #[cfg(all(not(feature = "tiny"), feature = "multibuffer"))]
    #[test]
    fn multibuffer_pipe_takes_input_from_the_previous_buffer() {
        use super::{command_input_snapshot, make_new_buffer};
        use crate::global::with_state_mut;

        // Issue #58: under NEW_BUFFER the current buffer is the blank
        // output target; the piped input must come from openfile->prev.
        let nodes = install_test_buffer(&["original", ""]);
        make_new_buffer();
        crate::SET!(crate::definitions::NEW_BUFFER);

        // Unmarked predecessor: its whole text is piped.
        assert_eq!(command_input_snapshot(), b"original\n");

        // A marked region in the predecessor is what gets piped.
        with_state_mut(|s| {
            let prev = s.buffer_ring.back_mut().unwrap();
            prev.mark = Some(nodes[0].clone());
            prev.mark_x = 2;
            prev.current = Some(nodes[1].clone());
            prev.current_x = 0;
        });
        // "original"[2..] is "iginal".
        assert_eq!(command_input_snapshot(), b"iginal\n");

        crate::UNSET!(crate::definitions::NEW_BUFFER);
        with_state_mut(|s| {
            s.buffer_ring.pop_back();
        });
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn successful_filter_replaces_once_and_undo_restores_source() {
        use super::execute_command;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        install_test_buffer(&["hello", ""]);
        execute_command("|tr a-z A-Z");
        assert_eq!(current_buffer_lines(), ["HELLO", ""]);

        crate::text::do_undo();
        assert_eq!(current_buffer_lines(), ["hello", ""]);
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn failed_filter_leaves_source_unchanged() {
        use super::execute_command;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        install_test_buffer(&["original", ""]);
        execute_command("|sh -c 'printf changed; printf failure >&2; exit 7'");
        assert_eq!(current_buffer_lines(), ["original", ""]);
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn ctrl_c_cancels_command_and_restores_tracking() {
        use super::{PID_OF_COMMAND, PID_OF_SENDER, execute_command};
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        install_test_buffer(&["unchanged", ""]);
        let interrupter = std::thread::spawn(|| {
            for _ in 0..200 {
                if PID_OF_COMMAND.load(Ordering::SeqCst) > 0 {
                    unsafe { libc::kill(libc::getpid(), libc::SIGINT) };
                    return;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            panic!("command PID was never published");
        });

        let started = Instant::now();
        execute_command("|sleep 10");
        interrupter.join().unwrap();
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_eq!(current_buffer_lines(), ["unchanged", ""]);
        assert_eq!(PID_OF_COMMAND.load(Ordering::SeqCst), -1);
        assert_eq!(PID_OF_SENDER.load(Ordering::SeqCst), -1);
    }

    #[cfg(all(unix, not(feature = "tiny")))]
    #[test]
    fn filter_replaces_only_the_marked_region() {
        use super::execute_command;
        use crate::global::with_state_mut;

        let _serial = COMMAND_TEST_LOCK.lock().unwrap();
        let nodes = install_test_buffer(&["hello world", ""]);
        with_state_mut(|editor| {
            let buffer = editor.openfile.as_mut().unwrap();
            buffer.mark = Some(nodes[0].clone());
            buffer.mark_x = 6;
            buffer.current = Some(nodes[0].clone());
            buffer.current_x = 11;
        });
        execute_command("|tr a-z A-Z");
        assert_eq!(current_buffer_lines(), ["hello WORLD", ""]);
    }
}
