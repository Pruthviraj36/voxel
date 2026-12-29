// SPDX-License-Identifier: GPL-3.0-or-later
//! Remembers running copies on the drive, so that they can go on after a crash or a power cut.
use crate::admin::P;
use crate::ops::parent;
use gtk::glib;
use serde::{Deserialize, Serialize};
use std::cell::{Cell, RefCell};
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Left { pub paths: Vec<P>, pub folder: P, pub moving: bool }

/// A copy that is not finished. Its file is locked while a program takes care of it.
pub struct Record { pub left: Left, file: RefCell<Option<(PathBuf, File)>> }

fn folder() -> PathBuf {
    glib::user_data_dir().join("voxel/unfinished")
}

fn lock(file: &File) -> bool {
    // SAFETY: the file is open. The lock ends with the program, however that happens.
    unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

impl Record {
    pub fn new(left: Left) -> Record {
        Record { left, file: RefCell::default() }
    }

    /// Writes it down, unless that was done already.
    pub fn write(&self) -> io::Result<()> {
        thread_local! { static COUNT: Cell<u32> = const { Cell::new(0) } }
        if self.file.borrow().is_some() { return Ok(()) }
        let n = COUNT.replace(COUNT.get() + 1);
        let path = folder().join(format!("{}-{}-{n}.json", crate::model::now(), std::process::id()));
        std::fs::create_dir_all(parent(&path))?;
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)?;
        lock(&file);
        file.write_all(&serde_json::to_vec(&self.left)?)?;
        self.file.replace(Some((path, file)));
        Ok(())
    }

    /// Forgets it, because it is finished or not wanted any more.
    pub fn done(&self) {
        if let Some((path, _)) = self.file.take() { let _ = std::fs::remove_file(path); }
    }
}

/// The copies that nobody takes care of any more.
pub fn find() -> Vec<Record> {
    let mut out = vec![];
    for item in std::fs::read_dir(folder()).into_iter().flatten().flatten() {
        let Ok(mut file) = File::open(item.path()) else { continue };
        if !lock(&file) { continue }
        let mut text = String::new();
        let left = file.read_to_string(&mut text).ok().and_then(|_| serde_json::from_str(&text).ok());
        match left {
            Some(left) => out.push(Record { left, file: RefCell::new(Some((item.path(), file))) }),
            // Cut off while it was written, so there is nothing to learn from it.
            None => { let _ = std::fs::remove_file(item.path()); }
        }
    }
    out
}
