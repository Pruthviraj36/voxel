// SPDX-License-Identifier: GPL-3.0-or-later
//! Tags, a rating and a comment that are kept with a file itself, in the same way as Dolphin does it.
use std::ffi::{CStr, CString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::Path;

const TAGS: &CStr = c"user.xdg.tags";
const RATING: &CStr = c"user.baloo.rating";
const COMMENT: &CStr = c"user.xdg.comment";

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Notes {
    pub tags: Vec<String>,
    /// From 0 to 5 stars.
    pub rating: u8,
    pub comment: String,
}

fn get(path: &CStr, name: &CStr) -> Option<String> {
    let mut out = vec![0u8; 65536];
    // SAFETY: both names end in 0, and the buffer is as long as stated.
    let size = unsafe { libc::getxattr(path.as_ptr(), name.as_ptr(), out.as_mut_ptr().cast(), out.len()) };
    let size = usize::try_from(size).ok()?;
    Some(String::from_utf8_lossy(&out[..size]).into_owned())
}

fn set(path: &CStr, name: &CStr, value: &str) -> io::Result<()> {
    // SAFETY: as above.
    let done = unsafe {
        if value.is_empty() { libc::removexattr(path.as_ptr(), name.as_ptr()) } else { libc::setxattr(path.as_ptr(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0) }
    };
    if done == 0 { return Ok(()) }
    match io::Error::last_os_error() {
        err if value.is_empty() && matches!(err.raw_os_error(), Some(libc::ENODATA | libc::EOPNOTSUPP)) => Ok(()),
        err if err.raw_os_error() == Some(libc::EOPNOTSUPP) => Err(crate::ops::problem("This drive cannot store tags")),
        err => Err(err),
    }
}

/// Splits typed tags at commas, without empty and double ones.
pub fn split(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for tag in text.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if !out.iter().any(|o| o == tag) { out.push(tag.into()) }
    }
    out
}

impl Notes {
    pub fn read(path: &Path) -> Notes {
        let Ok(path) = CString::new(path.as_os_str().as_bytes()) else { return Notes::default() };
        Notes {
            tags: get(&path, TAGS).map_or(vec![], |t| split(&t)),
            rating: get(&path, RATING).and_then(|r| r.trim().parse::<u8>().ok()).map_or(0, |r| r.min(10).div_ceil(2)),
            comment: get(&path, COMMENT).unwrap_or_default(),
        }
    }

    pub fn write(&self, path: &Path) -> io::Result<()> {
        let path = CString::new(path.as_os_str().as_bytes())?;
        set(&path, TAGS, &self.tags.join(","))?;
        set(&path, RATING, &if self.rating == 0 { String::new() } else { (self.rating * 2).to_string() })?;
        set(&path, COMMENT, self.comment.trim())
    }

    pub fn stars(&self) -> String {
        (1..=5).map(|i| if i <= self.rating { '★' } else { '☆' }).collect()
    }
}
