// SPDX-License-Identifier: GPL-3.0-or-later
//! The FreeDesktop trash: put, list, restore and delete.
use crate::ops::{base, exists, free_name, move_free, parent, problem};
use gtk::glib;
use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub struct Item {
    /// Where the file is now, inside the trash.
    #[serde(with = "crate::admin::raw")]
    pub path: PathBuf,
    #[serde(with = "crate::admin::raw")]
    pub original: PathBuf,
    pub deleted: i64,
}

impl Item {
    fn info(&self) -> PathBuf {
        let mut name = base(&self.path);
        name.push(".trashinfo");
        parent(parent(&self.path)).join("info").join(name)
    }
}

pub fn home_trash() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME").filter(|d| !d.is_empty()).map(PathBuf::from)
        .unwrap_or_else(|| glib::home_dir().join(".local/share")).join("Trash")
}

fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(path)
}

fn uid() -> u32 {
    // SAFETY: getuid cannot fail and has no preconditions.
    unsafe { libc::getuid() }
}

/// The trash on the same drive as `path`, and the folder that its entries are relative to.
fn trash_for(path: &Path) -> io::Result<(PathBuf, Option<PathBuf>)> {
    let home = home_trash();
    private_dir(&home)?;
    let dev = fs::symlink_metadata(path)?.dev();
    if dev == fs::metadata(&home)?.dev() {
        return Ok((home, None));
    }
    let mut top = fs::canonicalize(parent(path))?;
    while let Some(up) = top.parent() {
        if fs::metadata(up)?.dev() != dev {
            break;
        }
        top = up.to_path_buf();
    }
    let shared = top.join(".Trash");
    let sticky = fs::symlink_metadata(&shared).is_ok_and(|m| m.is_dir() && m.mode() & 0o1000 != 0);
    let root = if sticky { shared.join(uid().to_string()) } else { top.join(format!(".Trash-{}", uid())) };
    Ok((root, Some(top)))
}

fn quote(path: &Path) -> String {
    path.as_os_str().as_bytes().iter().map(|&b| match b {
        b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'/' | b'-' | b'_' | b'.' | b'~' => (b as char).to_string(),
        _ => format!("%{b:02X}"),
    }).collect()
}

fn unquote(text: &str) -> PathBuf {
    let raw = text.as_bytes();
    let (mut out, mut i) = (Vec::with_capacity(raw.len()), 0);
    while i < raw.len() {
        let code = (raw[i] == b'%').then(|| text.get(i + 1..i + 3)).flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        out.push(code.unwrap_or(raw[i]));
        i += if code.is_some() { 3 } else { 1 };
    }
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

pub fn put(path: &Path) -> io::Result<Item> {
    let (root, top) = trash_for(path)?;
    let real = fs::canonicalize(parent(path))?.join(base(path));
    if path == Path::new("/") || fs::canonicalize(&root).unwrap_or(root.clone()).starts_with(&real) {
        return Err(problem("This folder contains the trash itself"));
    }
    private_dir(&root.join("files"))?;
    private_dir(&root.join("info"))?;
    let noted = match &top {
        Some(top) => real.strip_prefix(top).unwrap_or(&real).to_path_buf(),
        None => path.to_path_buf(),
    };
    let now = glib::DateTime::now_local().map_err(|_| problem("The clock cannot be read"))?;
    let text = format!("[Trash Info]\nPath={}\nDeletionDate={}\n", quote(&noted),
                       now.format("%Y-%m-%dT%H:%M:%S").map_err(|_| problem("The clock cannot be read"))?);
    let name = base(path);
    let (stem, ext) = (Path::new(&name).file_stem().unwrap_or(&name), Path::new(&name).extension());
    for number in 1.. {
        let mut next = stem.to_os_string();
        if number > 1 {
            next.push(format!(".{number}"));
        }
        if let Some(ext) = ext {
            next.push(".");
            next.push(ext);
        }
        let item = Item { path: root.join("files").join(&next), original: path.into(), deleted: now.to_unix() };
        let mut note = match OpenOptions::new().write(true).create_new(true).mode(0o600).open(item.info()) {
            Err(err) if err.kind() == ErrorKind::AlreadyExists => continue,
            other => other?,
        };
        let moved = note.write_all(text.as_bytes()).and_then(|()| move_free(path, &item.path));
        match moved {
            Ok(()) => return Ok(item),
            Err(err) => {
                let _ = fs::remove_file(item.info());
                if err.kind() != ErrorKind::AlreadyExists {
                    return Err(err);
                }
            }
        }
    }
    unreachable!()
}

/// Mount points of real drives, from the kernel's own list.
pub fn mounts() -> Vec<PathBuf> {
    let Ok(text) = fs::read("/proc/self/mounts") else { return vec![] };
    text.split(|&b| b == b'\n').filter(|l| l.starts_with(b"/dev/") && !l.starts_with(b"/dev/loop"))
        .filter_map(|l| l.split(|&b| b == b' ').nth(1)).map(|raw| {
            let (mut out, mut i) = (Vec::new(), 0);
            while i < raw.len() {
                let code = (raw[i] == b'\\').then(|| raw.get(i + 1..i + 4)).flatten()
                    .and_then(|o| u8::from_str_radix(std::str::from_utf8(o).ok()?, 8).ok());
                out.push(code.unwrap_or(raw[i]));
                i += if code.is_some() { 4 } else { 1 };
            }
            PathBuf::from(std::ffi::OsString::from_vec(out))
        }).collect()
}

pub fn items() -> Vec<Item> {
    let mut roots = vec![(home_trash(), None)];
    for top in mounts() {
        roots.push((top.join(format!(".Trash-{}", uid())), Some(top.clone())));
        roots.push((top.join(".Trash").join(uid().to_string()), Some(top)));
    }
    let mut out: Vec<Item> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for (root, top) in roots {
        // The same drive can be mounted in more than one place.
        let Ok(meta) = fs::metadata(root.join("files")) else { continue };
        if !seen.insert((meta.dev(), meta.ino())) {
            continue;
        }
        for file in fs::read_dir(root.join("files")).into_iter().flatten().flatten() {
            let mut item = Item { path: file.path(), original: PathBuf::new(), deleted: 0 };
            let note = fs::read(item.info()).unwrap_or_default();
            for line in String::from_utf8_lossy(&note).lines() {
                if let Some(path) = line.strip_prefix("Path=").filter(|_| item.original == Path::new("")) {
                    item.original = top.as_ref().map_or_else(|| unquote(path), |t| t.join(unquote(path)));
                } else if let Some(date) = line.strip_prefix("DeletionDate=") {
                    item.deleted = glib::DateTime::from_iso8601(date, Some(&glib::TimeZone::local()))
                        .map_or(0, |d| d.to_unix());
                }
            }
            out.push(item);
        }
    }
    out
}

/// Puts an item back, under a new name if its old place is taken. Returns the new path.
pub fn restore(item: &Item) -> io::Result<PathBuf> {
    if item.original.as_os_str().is_empty() {
        return Err(problem("The original location is not known"));
    }
    let folder = parent(&item.original);
    fs::create_dir_all(folder)?;
    let target = free_name(folder, &base(&item.original));
    move_free(&item.path, &target)?;
    let _ = fs::remove_file(item.info());
    Ok(target)
}

/// Permanently deletes one trash entry.
pub fn delete(item: &Item) -> io::Result<()> {
    remove(&item.path)?;
    let _ = fs::remove_file(item.info());
    Ok(())
}

/// Permanently deletes a file, link or folder tree. Links are never followed.
pub fn remove(path: &Path) -> io::Result<()> {
    if crate::ops::is_tree(path) { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

pub fn is_empty() -> bool {
    !exists(&home_trash()) || items().is_empty()
}

/// The items of the trash as entries of a list, and the items themselves.
pub fn list() -> (crate::model::Entries, Vec<Item>) {
    let (mut out, mut known) = (vec![], vec![]);
    for item in items() {
        let from = if item.original.as_os_str().is_empty() { &item.path } else { &item.original };
        let Ok(mut e) = crate::model::Entry::new(item.path.clone(), base(from).to_string_lossy().into_owned()) else { continue };
        e.hidden = false;
        if item.deleted > 0 { e.mtime = item.deleted } // Here, the date that matters is when it was deleted.
        known.push(item);
        out.push(std::sync::Arc::new(e));
    }
    (out, known)
}
