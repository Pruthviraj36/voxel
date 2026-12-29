// SPDX-License-Identifier: GPL-3.0-or-later
//! Making and unpacking archives, through the system's libarchive.
use crate::jobs::{tree_size, Job, Res, Step, Work};
use crate::ops::{base, exists, free_name, is_tree, parent, problem, split_name};
use libloading::os::unix::{Library, Symbol, RTLD_NOW};
use std::ffi::{c_char, c_int, c_long, c_uint, c_void, CStr, CString, OsStr};
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;
use std::sync::OnceLock;
use std::time::{Duration, UNIX_EPOCH};

pub const FORMATS: [&str; 6] = [".zip", ".7z", ".tar.gz", ".tar.xz", ".tar.zst", ".tar"];
const READABLE: &str = ".zip .7z .rar .tar .tar.gz .tgz .tar.xz .txz .tar.bz2 .tbz2 .tbz .tar.zst .tzst .iso .cab \
                        .deb .cpio .xar .lha";
const REGULAR: c_uint = libc::S_IFREG;
const FOLDER: c_uint = libc::S_IFDIR;
const LINK: c_uint = libc::S_IFLNK;
const CHUNK: usize = 1 << 20;

type Ptr = *mut c_void;

macro_rules! library {
    ($($name:ident($($arg:ty),*) $(-> $out:ty)?;)*) => {
        #[allow(non_snake_case)]
        struct Lib { $($name: Symbol<unsafe extern "C" fn($($arg),*) $(-> $out)?>,)* _lib: Library }
        impl Lib {
            fn load() -> Option<Lib> {
                // SAFETY: libarchive has no harmful start code, and the types match its header.
                unsafe {
                    let lib = Library::open(Some("libarchive.so.13"), RTLD_NOW).ok()?;
                    Some(Lib { $($name: lib.get(concat!("archive_", stringify!($name), "\0").as_bytes()).ok()?,)* _lib: lib })
                }
            }
        }
    };
}
library! {
    error_string(Ptr) -> *const c_char;
    filter_bytes(Ptr, c_int) -> i64;
    read_new() -> Ptr;
    read_free(Ptr) -> c_int;
    read_support_filter_all(Ptr) -> c_int;
    read_support_format_all(Ptr) -> c_int;
    read_support_format_raw(Ptr) -> c_int;
    read_add_passphrase(Ptr, *const c_char) -> c_int;
    read_open_filename(Ptr, *const c_char, usize) -> c_int;
    read_next_header(Ptr, *mut Ptr) -> c_int;
    read_data(Ptr, *mut c_void, usize) -> isize;
    write_new() -> Ptr;
    write_free(Ptr) -> c_int;
    write_close(Ptr) -> c_int;
    write_set_format_zip(Ptr) -> c_int;
    write_set_format_7zip(Ptr) -> c_int;
    write_set_format_pax_restricted(Ptr) -> c_int;
    write_add_filter_gzip(Ptr) -> c_int;
    write_add_filter_xz(Ptr) -> c_int;
    write_add_filter_zstd(Ptr) -> c_int;
    write_set_options(Ptr, *const c_char) -> c_int;
    write_set_passphrase(Ptr, *const c_char) -> c_int;
    write_open_filename(Ptr, *const c_char) -> c_int;
    write_header(Ptr, Ptr) -> c_int;
    write_data(Ptr, *const c_void, usize) -> isize;
    entry_new() -> Ptr;
    entry_free(Ptr);
    entry_pathname(Ptr) -> *const c_char;
    entry_pathname_utf8(Ptr) -> *const c_char;
    entry_symlink_utf8(Ptr) -> *const c_char;
    entry_hardlink_utf8(Ptr) -> *const c_char;
    entry_filetype(Ptr) -> c_uint;
    entry_perm(Ptr) -> c_uint;
    entry_mtime(Ptr) -> i64;
    entry_is_encrypted(Ptr) -> c_int;
    entry_copy_pathname(Ptr, *const c_char);
    entry_copy_symlink(Ptr, *const c_char);
    entry_set_filetype(Ptr, c_uint);
    entry_set_perm(Ptr, c_uint);
    entry_set_size(Ptr, i64);
    entry_set_mtime(Ptr, i64, c_long);
}

fn lib() -> io::Result<&'static Lib> {
    static LIB: OnceLock<Option<Lib>> = OnceLock::new();
    LIB.get_or_init(Lib::load).as_ref().ok_or_else(|| problem("The libarchive library is not installed"))
}

fn text(raw: *const c_char) -> Option<Vec<u8>> {
    // SAFETY: libarchive returns null or a C string that lives until its next call.
    (!raw.is_null()).then(|| unsafe { CStr::from_ptr(raw) }.to_bytes().to_vec())
}

fn c(bytes: &[u8]) -> io::Result<CString> {
    CString::new(bytes).map_err(|_| problem("Not a valid name"))
}

/// An open archive, closed when dropped.
struct Handle {
    lib: &'static Lib,
    raw: Ptr,
    free: unsafe extern "C" fn(Ptr) -> c_int,
}

impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: `raw` came from the matching "new" call and is freed once.
        unsafe { (self.free)(self.raw) };
    }
}

impl Handle {
    fn check(&self, code: c_int) -> io::Result<c_int> {
        if code >= -20 {
            return Ok(code);
        }
        // SAFETY: the handle is open.
        let why = text(unsafe { (self.lib.error_string)(self.raw) });
        Err(problem(why.map_or("The archive cannot be used".into(), |w| String::from_utf8_lossy(&w).into_owned())))
    }

    fn read(path: &Path, password: &str, plain: bool) -> io::Result<Handle> {
        let lib = lib()?;
        // SAFETY: the calls follow the order in libarchive's manual, with valid C strings.
        unsafe {
            let new = Handle { lib, raw: (lib.read_new)(), free: *lib.read_free };
            (lib.read_support_filter_all)(new.raw);
            if plain { (lib.read_support_format_raw)(new.raw) } else { (lib.read_support_format_all)(new.raw) };
            if !password.is_empty() {
                (lib.read_add_passphrase)(new.raw, c(password.as_bytes())?.as_ptr());
            }
            let name = c(path.as_os_str().as_bytes())?;
            new.check((lib.read_open_filename)(new.raw, name.as_ptr(), 256 * 1024))?;
            Ok(new)
        }
    }

    fn next(&self) -> io::Result<Option<Ptr>> {
        let mut entry = std::ptr::null_mut();
        // SAFETY: the handle is open for reading.
        let code = self.check(unsafe { (self.lib.read_next_header)(self.raw, &mut entry) })?;
        Ok((code != 1).then_some(entry))
    }

    fn data(&self, buffer: &mut [u8]) -> io::Result<usize> {
        // SAFETY: the buffer is as long as stated.
        let count = unsafe { (self.lib.read_data)(self.raw, buffer.as_mut_ptr().cast(), buffer.len()) };
        if count < 0 {
            self.check(-30)?;
        }
        Ok(count as usize)
    }
}

pub fn can_extract(path: &Path) -> bool {
    let name = base(path).to_string_lossy().to_lowercase();
    READABLE.split_ascii_whitespace().any(|ext| name.ends_with(ext))
}

/// Whether the archive needs a password.
pub fn locked(path: &Path) -> bool {
    let run = || -> io::Result<bool> {
        let file = Handle::read(path, "", false)?;
        while let Some(entry) = file.next()? {
            // SAFETY: the entry is valid until the next header is read.
            if unsafe { (file.lib.entry_is_encrypted)(entry) } != 0 {
                return Ok(true);
            }
        }
        Ok(false)
    };
    run().unwrap_or_else(|err| {
        let why = err.to_string().to_lowercase();
        why.contains("encrypt") || why.contains("passphrase")
    })
}

/// The start of a file, unpacked if it is compressed with gzip or zstd.
pub fn unpacked_start(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    let file = Handle::read(path, "", true)?;
    let mut out = Vec::new();
    if file.next()?.is_some() {
        let mut buffer = vec![0; 65536];
        while out.len() < limit {
            match file.data(&mut buffer)? {
                0 => break,
                count => out.extend_from_slice(&buffer[..count]),
            }
        }
    }
    Ok(out)
}

/// A target below `root`, whatever the archive says.
fn safe(root: &Path, name: &[u8]) -> Option<PathBuf> {
    let parts: Vec<_> = name.split(|&b| b == b'/').filter(|p| !matches!(*p, b"" | b"." | b"..")).collect();
    (!parts.is_empty()).then(|| parts.iter().fold(root.to_path_buf(), |path, p| path.join(OsStr::from_bytes(p))))
}

fn unpack(job: &mut Job, path: &Path, root: &Path, password: &str) -> Res {
    job.total(fs::metadata(path)?.len());
    let file = Handle::read(path, password, false)?;
    let lib = file.lib;
    let (mut links, mut buffer) = (Vec::new(), vec![0; CHUNK]);
    while let Some(entry) = file.next()? {
        job.check()?;
        // SAFETY: the entry is valid until the next header is read, and all text is copied.
        let (name, kind, mode, stamp, hard, goal) = unsafe {
            (text((lib.entry_pathname_utf8)(entry)).or_else(|| text((lib.entry_pathname)(entry))).unwrap_or_default(),
             (lib.entry_filetype)(entry), (lib.entry_perm)(entry), (lib.entry_mtime)(entry),
             text((lib.entry_hardlink_utf8)(entry)), text((lib.entry_symlink_utf8)(entry)))
        };
        let Some(target) = safe(root, &name) else { continue };
        job.now(&target);
        if kind == FOLDER {
            fs::create_dir_all(&target)?;
            continue;
        }
        fs::create_dir_all(parent(&target))?;
        if let Some(hard) = hard {
            if let Some(from) = safe(root, &hard).filter(|f| f.is_file()) {
                fs::copy(from, &target)?;
            }
        } else if kind == LINK {
            links.push((target, PathBuf::from(OsStr::from_bytes(&goal.unwrap_or_default()))));
        } else if kind == REGULAR || kind == 0 {
            let mut out = OpenOptions::new().write(true).create_new(true).open(&target)?;
            loop {
                let count = file.data(&mut buffer)?;
                if count == 0 {
                    break;
                }
                out.write_all(&buffer[..count])?;
                // SAFETY: the handle is open.
                job.progress.done.store(unsafe { (lib.filter_bytes)(file.raw, -1) }.max(0) as u64, Relaxed);
                job.check()?;
            }
            if mode & 0o777 != 0 {
                out.set_permissions(fs::Permissions::from_mode((mode & 0o777) | 0o600))?;
            }
            if stamp > 0 {
                let _ = out.set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(stamp as u64)));
            }
        }
    }
    for (target, goal) in links { // Last, so that nothing can be written through a link.
        let real = crate::model::absolute(parent(&target), &goal);
        if goal.is_relative() && !goal.as_os_str().is_empty() && real.starts_with(root) && !exists(&target) {
            std::os::unix::fs::symlink(goal, target)?;
        }
    }
    Ok(())
}

/// Unpacks into `folder`: a single item stays as it is, several get their own folder.
pub fn extract(path: PathBuf, folder: PathBuf, password: String) -> Work {
    Box::new(move |job| {
        let temp = free_name(&folder, format!(".extracting-{}", std::process::id()).as_ref());
        fs::create_dir(&temp)?;
        let mut run = || -> Res {
            unpack(job, &path, &fs::canonicalize(&temp)?, &password)?;
            let names: Vec<_> = fs::read_dir(&temp)?.collect::<Result<_, _>>()?;
            let last = if let [only] = names.as_slice() {
                let last = free_name(&folder, &only.file_name());
                crate::ops::move_free(&only.path(), &last)?;
                last
            } else {
                let last = free_name(&folder, &split_name(&base(&path)).0);
                crate::ops::move_free(&temp, &last)?;
                last
            };
            job.made.push(last.clone());
            job.steps.push(Step::Create(last));
            Ok(())
        };
        let result = run();
        let _ = fs::remove_dir_all(&temp);
        result
    })
}

fn pack(job: &mut Job, paths: &[PathBuf], target: &Path, password: &str) -> Res {
    let lib = lib()?;
    let name = target.to_string_lossy().to_lowercase();
    // SAFETY: the calls follow the order in libarchive's manual, with valid C strings and lengths.
    unsafe {
        let file = Handle { lib, raw: (lib.write_new)(), free: *lib.write_free };
        let raw = file.raw;
        if name.ends_with(".zip") || name.ends_with(".7z") {
            file.check(if name.ends_with(".zip") { (lib.write_set_format_zip)(raw) } else { (lib.write_set_format_7zip)(raw) })?;
        } else {
            file.check((lib.write_set_format_pax_restricted)(raw))?;
            file.check(match name.rsplit('.').next() {
                Some("gz") => (lib.write_add_filter_gzip)(raw),
                Some("xz") => (lib.write_add_filter_xz)(raw),
                Some("zst") => (lib.write_add_filter_zstd)(raw),
                _ => 0,
            })?;
        }
        if name.ends_with(".zip") {
            // Without this, names that are not plain English get lost.
            (lib.write_set_options)(raw, c"zip:hdrcharset=UTF-8".as_ptr());
        }
        if !password.is_empty() {
            if file.check((lib.write_set_options)(raw, c"zip:encryption=aes256".as_ptr()))? != 0 {
                return Err(problem("This system cannot encrypt archives").into());
            }
            file.check((lib.write_set_passphrase)(raw, c(password.as_bytes())?.as_ptr()))?;
        }
        file.check((lib.write_open_filename)(raw, c(target.as_os_str().as_bytes())?.as_ptr()))?;
        let mut todo: Vec<(PathBuf, PathBuf)> = paths.iter().rev().map(|p| (p.clone(), base(p).into())).collect();
        let mut buffer = vec![0; CHUNK];
        while let Some((path, inside)) = todo.pop() {
            job.check()?;
            job.now(&path);
            let info = fs::symlink_metadata(&path)?;
            let kind = info.mode() & libc::S_IFMT;
            if !matches!(kind, REGULAR | FOLDER | LINK) {
                continue;
            }
            if is_tree(&path) {
                let mut items: Vec<_> = fs::read_dir(&path)?.collect::<Result<_, _>>()?;
                items.sort_by_key(|i| std::cmp::Reverse(i.file_name()));
                todo.extend(items.iter().map(|i| (i.path(), inside.join(i.file_name()))));
            }
            let entry = (lib.entry_new)();
            (lib.entry_copy_pathname)(entry, c(inside.as_os_str().as_bytes())?.as_ptr());
            (lib.entry_set_filetype)(entry, kind);
            (lib.entry_set_perm)(entry, info.mode() & 0o7777);
            (lib.entry_set_mtime)(entry, info.mtime(), 0);
            (lib.entry_set_size)(entry, if kind == REGULAR { info.len() as i64 } else { 0 });
            if kind == LINK {
                (lib.entry_copy_symlink)(entry, c(fs::read_link(&path)?.as_os_str().as_bytes())?.as_ptr());
            }
            let written = file.check((lib.write_header)(raw, entry));
            (lib.entry_free)(entry);
            written?;
            if kind != REGULAR {
                continue;
            }
            let (mut src, mut left) = (File::open(&path)?, info.len());
            while left > 0 {
                let room = buffer.len().min(left as usize);
                let count = src.read(&mut buffer[..room])?;
                if count == 0 {
                    return Err(problem("A file changed while it was read").into());
                }
                let mut sent = 0;
                while sent < count {
                    let part = (lib.write_data)(raw, buffer[sent..count].as_ptr().cast(), count - sent);
                    if part <= 0 {
                        file.check(-30)?;
                    }
                    sent += part as usize;
                }
                left -= count as u64;
                job.add(count as u64)?;
            }
        }
        file.check((lib.write_close)(raw))?;
    }
    Ok(())
}

/// Packs items into an archive. The ending of `target` picks the format. Only zip can have a password.
pub fn compress(paths: Vec<PathBuf>, target: PathBuf, password: String) -> Work {
    Box::new(move |job| {
        job.total(paths.iter().map(|p| tree_size(p, &job.progress.stop).0).sum());
        let mut hidden = std::ffi::OsString::from(".archive-");
        hidden.push(std::process::id().to_string());
        hidden.push(split_name(&base(&target)).1);
        let temp = free_name(parent(&target), &hidden);
        let result = pack(job, &paths, &temp, &password).and_then(|()| {
            let last = free_name(parent(&target), &base(&target));
            crate::ops::move_free(&temp, &last)?;
            job.made.push(last.clone());
            job.steps.push(Step::Create(last));
            Ok(())
        });
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    })
}
