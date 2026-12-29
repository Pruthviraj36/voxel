// SPDX-License-Identifier: GPL-3.0-or-later
//! Quick changes to files that finish at once. Nothing here overwrites a file.
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

const DOUBLE: [&str; 4] = [".tar.gz", ".tar.xz", ".tar.bz2", ".tar.zst"];

pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// A real folder, not a link to one.
pub fn is_tree(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

pub fn base(path: &Path) -> OsString {
    path.file_name().map(OsStr::to_os_string).unwrap_or_else(|| "/".into())
}

pub fn parent(path: &Path) -> &Path {
    path.parent().unwrap_or(Path::new("/"))
}

/// Text that can be shown, even for names that are not valid UTF-8.
pub fn shown(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn problem(text: impl Into<String>) -> io::Error {
    io::Error::other(text.into())
}

/// Splits off the extension, keeping double ones such as .tar.gz together.
pub fn split_name(name: &OsStr) -> (OsString, OsString) {
    let raw = name.as_bytes();
    let cut = |at: usize| (OsString::from_vec(raw[..at].to_vec()), OsString::from_vec(raw[at..].to_vec()));
    let low = raw.to_ascii_lowercase();
    for ext in DOUBLE {
        if low.ends_with(ext.as_bytes()) && raw.len() > ext.len() {
            return cut(raw.len() - ext.len());
        }
    }
    let start = raw.iter().position(|&c| c != b'.').unwrap_or(raw.len());
    match raw[start..].iter().rposition(|&c| c == b'.') {
        Some(dot) => cut(start + dot),
        None => cut(raw.len()),
    }
}

pub fn check_name(name: &OsStr) -> io::Result<()> {
    let raw = name.as_bytes();
    if raw.is_empty() || raw == b"." || raw == b".." || raw.contains(&b'/') || raw.contains(&0) {
        return Err(problem(format!("“{}” is not a valid name", name.to_string_lossy())));
    }
    if raw.len() > 255 {
        return Err(problem("That name is too long"));
    }
    Ok(())
}

fn taken(name: &OsStr) -> io::Error {
    io::Error::new(ErrorKind::AlreadyExists, format!("“{}” already exists", name.to_string_lossy()))
}

/// Renames without ever replacing a file, even one that appears at the last moment.
pub fn move_free(from: &Path, to: &Path) -> io::Result<()> {
    let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).map_err(|_| problem("Not a valid name"));
    let (a, b) = (c(from)?, c(to)?);
    // SAFETY: both are valid C strings for the length of the call.
    let done = unsafe {
        libc::renameat2(libc::AT_FDCWD, a.as_ptr(), libc::AT_FDCWD, b.as_ptr(), libc::RENAME_NOREPLACE)
    };
    if done == 0 {
        return Ok(());
    }
    let err = io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP) => {
            if exists(to) {
                return Err(taken(&base(to)));
            }
            fs::rename(from, to)
        }
        Some(libc::EEXIST) => Err(taken(&base(to))),
        _ => Err(err),
    }
}

pub fn rename(path: &Path, name: &OsStr) -> io::Result<PathBuf> {
    check_name(name)?;
    let target = path.with_file_name(name);
    if target == path {
        return Ok(target);
    }
    if let (Ok(a), Ok(b)) = (fs::symlink_metadata(path), fs::symlink_metadata(&target)) {
        // On drives that ignore case, only the case of the name may change.
        let same = a.ino() == b.ino() && a.dev() == b.dev()
            && shown(path).to_lowercase() == shown(&target).to_lowercase()
            && !fs::read_dir(parent(path))?.flatten().any(|e| e.file_name() == *name);
        if !same {
            return Err(taken(name));
        }
        fs::rename(path, &target)?;
    } else {
        move_free(path, &target)?;
    }
    Ok(target)
}

/// `name`, or a numbered variant that is not taken in `folder`.
pub fn free_name(folder: &Path, name: &OsStr) -> PathBuf {
    let mut target = folder.join(name);
    let (stem, ext) = split_name(name);
    let mut number = 0;
    while exists(&target) {
        number += 1;
        let mut next = stem.clone();
        next.push(format!("_{number:03}"));
        next.push(&ext);
        target = folder.join(next);
    }
    target
}

/// Tries `make` with free names until none was taken in the meantime.
fn fresh(folder: &Path, name: &OsStr, make: impl Fn(&Path) -> io::Result<()>) -> io::Result<PathBuf> {
    loop {
        let target = free_name(folder, name);
        match make(&target) {
            Ok(()) => return Ok(target),
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
}

pub fn new_folder(folder: &Path, name: &str) -> io::Result<PathBuf> {
    fresh(folder, name.as_ref(), |t| fs::create_dir(t))
}

/// Writes data to a new file under a free name.
pub fn save_new(folder: &Path, name: &OsStr, data: &[u8]) -> io::Result<PathBuf> {
    fresh(folder, name, |t| OpenOptions::new().write(true).create_new(true).open(t)?.write_all(data))
}

pub fn link(source: &Path, folder: &Path) -> io::Result<PathBuf> {
    fresh(folder, &base(source), |t| std::os::unix::fs::symlink(source, t))
}

/// Renames (path, new name) pairs all or nothing, even when names swap. Returns (old, new) moves.
pub fn rename_many(pairs: &[(PathBuf, OsString)]) -> io::Result<Vec<(PathBuf, PathBuf)>> {
    let mut plan = Vec::new();
    let mut ends = std::collections::HashSet::new();
    for (path, name) in pairs {
        check_name(name)?;
        let target = path.with_file_name(name);
        if target != *path && exists(&target) && !pairs.iter().any(|(p, _)| *p == target) {
            return Err(taken(name));
        }
        if !ends.insert(target.clone()) {
            return Err(problem("Two items would get the same name"));
        }
        if target != *path {
            plan.push((path.clone(), target));
        }
    }
    let mut done: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut run = || -> io::Result<()> {
        let mut middle = Vec::new();
        for (i, (path, target)) in plan.iter().enumerate() {
            let temp = free_name(parent(path), format!(".renaming-{}-{i}", std::process::id()).as_ref());
            move_free(path, &temp)?;
            done.push((path.clone(), temp.clone()));
            middle.push((temp, target.clone()));
        }
        for (temp, target) in middle {
            move_free(&temp, &target)?;
            done.push((temp, target));
        }
        Ok(())
    };
    if let Err(err) = run() {
        for (old, new) in done.iter().rev() {
            let _ = move_free(new, old);
        }
        return Err(err);
    }
    Ok(done)
}
