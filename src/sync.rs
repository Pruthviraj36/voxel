// SPDX-License-Identifier: GPL-3.0-or-later
//! Compares two folders and makes them the same.
use crate::jobs::{copy_tree, tree_size, Fail, Job, Res, Step, Work};
use crate::ops::{base, exists, free_name, move_free, parent, problem};
use crate::trash;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs::{self, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

/// What an item was like when it was compared.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Seen { pub size: u64, pub time: i64, nanos: i64, pub is_dir: bool, is_link: bool }

impl Seen {
    fn new(i: &Metadata) -> Seen {
        Seen { size: i.len(), time: i.mtime(), nanos: i.mtime_nsec(), is_dir: i.is_dir(), is_link: i.is_symlink() }
    }

    fn at(path: &Path) -> Option<Seen> {
        fs::symlink_metadata(path).ok().map(|i| Seen::new(&i))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act { ToRight, ToLeft, DropLeft, DropRight, Skip }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Way { Both, ToRight, ToLeft }

/// An item that is not the same on both sides. A folder that only one side has is a single item.
#[derive(Clone, Debug, PartialEq)]
pub struct Diff { pub name: PathBuf, pub left: Option<Seen>, pub right: Option<Seen> }

impl Diff {
    /// What to do with it. Going both ways, the newer file wins, and nothing is removed.
    pub fn act(&self, way: Way, remove: bool) -> Act {
        match (way, &self.left, &self.right) {
            (_, None, None) => Act::Skip,
            (Way::Both, Some(_), None) | (Way::ToRight, Some(_), _) => Act::ToRight,
            (Way::Both, None, Some(_)) | (Way::ToLeft, _, Some(_)) => Act::ToLeft,
            (Way::ToRight, None, _) => if remove { Act::DropRight } else { Act::Skip },
            (Way::ToLeft, _, None) => if remove { Act::DropLeft } else { Act::Skip },
            (Way::Both, Some(l), Some(r)) => {
                // A folder against a file, or two files of the same age, need a person to decide.
                if l.is_dir || r.is_dir || (l.time - r.time).abs() <= 2 { Act::Skip } else if l.time > r.time { Act::ToRight } else { Act::ToLeft }
            }
        }
    }

    /// The actions that make sense for it, for clicking through them.
    pub fn choices(&self) -> Vec<Act> {
        match (&self.left, &self.right) {
            (Some(_), Some(_)) => vec![Act::Skip, Act::ToRight, Act::ToLeft],
            (Some(_), None) => vec![Act::Skip, Act::ToRight, Act::DropLeft],
            _ => vec![Act::Skip, Act::ToLeft, Act::DropRight],
        }
    }
}

fn list(folder: &Path, hidden: bool) -> io::Result<BTreeMap<OsString, Metadata>> {
    let mut out = BTreeMap::new();
    for item in fs::read_dir(folder)? {
        let item = item?;
        if hidden || !item.file_name().to_string_lossy().starts_with('.') { out.insert(item.file_name(), item.metadata()?); }
    }
    Ok(out)
}

fn same_content(a: &Path, b: &Path, stop: &dyn Fn() -> bool) -> io::Result<bool> {
    let (mut a, mut b) = (fs::File::open(a)?, fs::File::open(b)?);
    let (mut x, mut y) = (vec![0; 1 << 18], vec![0; 1 << 18]);
    loop {
        if stop() { return Err(problem("Cancelled")) }
        let n = a.read(&mut x)?;
        if n == 0 { return Ok(b.read(&mut y[..1])? == 0) }
        match b.read_exact(&mut y[..n]) {
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            other => other?,
        }
        if x[..n] != y[..n] { return Ok(false) }
    }
}

/// All differences below two folders. Without `content`, files with the same size and time count as the same.
/// It fails when any folder cannot be read, because what is missing there would look removed.
pub fn compare(left: &Path, right: &Path, hidden: bool, content: bool, stop: &dyn Fn() -> bool) -> io::Result<Vec<Diff>> {
    fn walk(roots: (&Path, &Path), below: &Path, how: (bool, bool), stop: &dyn Fn() -> bool, out: &mut Vec<Diff>) -> io::Result<()> {
        if stop() { return Err(problem("Cancelled")) }
        let (at_left, at_right) = (roots.0.join(below), roots.1.join(below));
        let read = |p: &Path| list(p, how.0).map_err(|e| problem(format!("{}: {}", crate::ops::shown(p), crate::jobs::reason(&e))));
        let (l, mut r) = (read(&at_left)?, read(&at_right)?);
        for (name, a) in l {
            let path = below.join(&name);
            let Some(b) = r.remove(&name) else {
                out.push(Diff { name: path, left: Some(Seen::new(&a)), right: None });
                continue;
            };
            let same = if a.is_dir() && b.is_dir() {
                walk(roots, &path, how, stop, out)?;
                true
            } else if a.file_type() != b.file_type() {
                false
            } else if a.is_symlink() {
                fs::read_link(at_left.join(&name))? == fs::read_link(at_right.join(&name))?
            } else if !a.is_file() || (a.dev(), a.ino()) == (b.dev(), b.ino()) {
                true
            } else {
                // Some drives only store every second second.
                a.len() == b.len() && if how.1 { same_content(&at_left.join(&name), &at_right.join(&name), stop)? } else { (a.mtime() - b.mtime()).abs() <= 2 }
            };
            if !same { out.push(Diff { name: path, left: Some(Seen::new(&a)), right: Some(Seen::new(&b)) }) }
        }
        out.extend(r.into_iter().map(|(name, b)| Diff { name: below.join(name), left: None, right: Some(Seen::new(&b)) }));
        Ok(())
    }
    let (a, b) = (fs::canonicalize(left)?, fs::canonicalize(right)?);
    if a.starts_with(&b) || b.starts_with(&a) { return Err(problem("One folder is inside the other")) }
    let mut out = vec![];
    walk((left, right), Path::new(""), (hidden, content), stop, &mut out)?;
    out.sort_by(|a, b| crate::model::natural(&a.name.to_string_lossy().to_lowercase(), &b.name.to_string_lossy().to_lowercase()));
    Ok(out)
}

/// Copies an item over another. The old one goes to the trash once the copy is complete.
fn replace(job: &mut Job, from: &Path, to: &Path) -> Res {
    let mut name = OsString::from(".voxel-");
    name.push(base(to));
    let temp = free_name(parent(to), &name);
    let copied = match copy_tree(job, from, &temp) {
        Ok(true) => Ok(()),
        Ok(false) => Err(Fail::from(problem("Not everything could be copied, so the old one was kept"))),
        Err(err) => Err(err),
    };
    let done = copied.and_then(|()| {
        if exists(to) { job.steps.push(Step::Trash(trash::put(to)?)) }
        Ok(move_free(&temp, to)?)
    });
    if done.is_err() && exists(&temp) { let _ = trash::remove(&temp); }
    done?;
    job.steps.push(Step::Create(to.into()));
    job.made.push(to.into());
    Ok(())
}

/// Does what was chosen for each difference. Anything that changed since the comparison is left alone.
pub fn run(left: PathBuf, right: PathBuf, plan: Vec<(Diff, Act)>) -> Work {
    Box::new(move |job| {
        let plan: Vec<_> = plan.into_iter().filter(|(_, act)| *act != Act::Skip).collect();
        let sizes = plan.iter().map(|(d, act)| match act {
            Act::ToRight => tree_size(&left.join(&d.name), &job.progress.stop).0,
            Act::ToLeft => tree_size(&right.join(&d.name), &job.progress.stop).0,
            _ => 0,
        });
        let total = sizes.sum();
        job.total(total);
        for (d, act) in plan {
            job.check()?;
            let (l, r) = (left.join(&d.name), right.join(&d.name));
            job.now(&l);
            let result = if Seen::at(&l) != d.left || Seen::at(&r) != d.right {
                Err(problem("Changed after the comparison, so it was skipped").into())
            } else {
                match act {
                    Act::ToRight => replace(job, &l, &r),
                    Act::ToLeft => replace(job, &r, &l),
                    _ => trash::put(if act == Act::DropLeft { &l } else { &r }).map(|item| job.steps.push(Step::Trash(item))).map_err(Fail::from),
                }
            };
            job.note(&l, result)?;
        }
        Ok(())
    })
}
