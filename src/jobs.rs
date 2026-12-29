// SPDX-License-Identifier: GPL-3.0-or-later
//! Long file operations: progress, cancelling, name conflicts and undo.
//!
//! Every job records the steps it took. Undoing them in reverse gives the steps to redo them.
use crate::ops::{base, exists, free_name, is_tree, move_free, new_folder, parent, problem};
use crate::trash::{self, Item};
use std::collections::HashMap;
use std::fs::{self, File, FileTimes, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{Arc, Mutex};

#[derive(serde::Serialize, serde::Deserialize, Clone, Debug, PartialEq)]
pub enum Step {
    /// Something new now exists here.
    Create(#[serde(with = "crate::admin::raw")] PathBuf),
    Trash(Item),
    /// The first path is now the second.
    Move(#[serde(with = "crate::admin::raw")] PathBuf, #[serde(with = "crate::admin::raw")] PathBuf),
}

#[derive(serde::Serialize, serde::Deserialize, Clone, Copy, Debug, PartialEq)]
pub enum Choice { Skip, Replace, Merge, Keep, Cancel }

#[derive(Debug)]
pub enum Fail {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for Fail {
    fn from(err: io::Error) -> Self {
        Fail::Io(err)
    }
}

pub type Res<T = ()> = Result<T, Fail>;
pub type Ask = Box<dyn Fn(&Path, &Path) -> (Choice, bool) + Send>;
pub type Work = Box<dyn FnOnce(&mut Job) -> Res + Send>;

/// The part of a job that the window reads while it runs.
#[derive(Default)]
pub struct Progress {
    pub total: AtomicU64,
    pub done: AtomicU64,
    pub stop: AtomicBool,
    pub pause: AtomicBool,
    pub current: Mutex<String>,
}

#[derive(Default)]
pub struct Job {
    pub progress: Arc<Progress>,
    pub steps: Vec<Step>,
    pub made: Vec<PathBuf>,
    pub errors: Vec<String>,
    pub cancelled: bool,
    pub ask: Option<Ask>,
    pub always: HashMap<bool, Choice>,
    /// Compares every copy with its original.
    pub verify: bool,
    /// Goes on with a copy that was cut off: what is there already is left alone.
    pub resume: bool,
    /// A drive or the network failed, so that trying again later can help.
    pub broken: bool,
}

/// What went wrong, without the error number that Rust adds.
pub fn reason(err: &io::Error) -> String {
    let text = err.to_string();
    text.split(" (os error").next().unwrap_or(&text).to_string()
}

/// Whether an error comes from a drive or connection that went away or is full.
fn is_break(err: &io::Error) -> bool {
    err.raw_os_error().is_some_and(|e| [libc::EIO, libc::ENODEV, libc::ENXIO, libc::ENOTCONN, libc::ETIMEDOUT, libc::EHOSTDOWN, libc::EHOSTUNREACH, libc::ENETDOWN,
        libc::ENETUNREACH, libc::ECONNRESET, libc::ECONNABORTED, libc::ECONNREFUSED, libc::EPIPE, libc::ESTALE, libc::ENOSPC, libc::EDQUOT, libc::EROFS, libc::ENOMEDIUM, libc::ESHUTDOWN].contains(&e))
}

impl Job {
    pub fn run(&mut self, work: Work) {
        match self.check().and_then(|()| work(self)) {
            Ok(()) => {}
            Err(Fail::Cancelled) => self.cancelled = true,
            Err(Fail::Io(err)) => {
                self.broken |= is_break(&err);
                self.errors.push(reason(&err));
            }
        }
    }

    /// Fails if the job was cancelled, and waits here while it is paused.
    pub fn check(&self) -> Res {
        while self.progress.pause.load(Relaxed) && !self.progress.stop.load(Relaxed) {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if self.progress.stop.load(Relaxed) { Err(Fail::Cancelled) } else { Ok(()) }
    }

    pub fn add(&self, amount: u64) -> Res {
        self.progress.done.fetch_add(amount, Relaxed);
        self.check()
    }

    pub fn total(&self, total: u64) {
        self.progress.total.store(total, Relaxed);
    }

    pub fn now(&self, path: &Path) {
        if let Ok(mut current) = self.progress.current.lock() {
            *current = base(path).to_string_lossy().into_owned();
        }
    }

    /// Notes a failure and goes on, unless the job was cancelled.
    pub fn note(&mut self, path: &Path, result: Res) -> Res<bool> {
        match result {
            Ok(()) => Ok(true),
            Err(Fail::Cancelled) => Err(Fail::Cancelled),
            Err(Fail::Io(err)) => {
                self.broken |= is_break(&err);
                self.errors.push(format!("{}: {}", base(path).to_string_lossy(), reason(&err)));
                Ok(false)
            }
        }
    }

    fn conflict(&mut self, source: &Path, target: &Path) -> Res<Choice> {
        let both = is_tree(source) && is_tree(target);
        if let Some(choice) = self.always.get(&both) {
            return Ok(*choice);
        }
        let Some(ask) = &self.ask else { return Ok(Choice::Keep) };
        let (choice, for_all) = ask(source, target);
        if choice == Choice::Cancel {
            self.progress.stop.store(true, Relaxed);
            return Err(Fail::Cancelled);
        }
        if for_all {
            self.always.insert(both, choice);
        }
        Ok(choice)
    }
}

/// (bytes, files, folders) below and including `path`, without following links.
pub fn tree_size(path: &Path, stop: &AtomicBool) -> (u64, u64, u64) {
    let (mut size, mut files, mut folders) = (0, 0, 0);
    let mut todo = vec![path.to_path_buf()];
    while let Some(here) = todo.pop() {
        if stop.load(Relaxed) {
            break;
        }
        match fs::symlink_metadata(&here) {
            Ok(info) if info.is_dir() => {
                folders += 1;
                for item in fs::read_dir(&here).into_iter().flatten().flatten() {
                    match item.metadata() {
                        Ok(info) if info.is_dir() => todo.push(item.path()),
                        Ok(info) => {
                            size += info.len();
                            files += 1;
                        }
                        Err(_) => {}
                    }
                }
            }
            Ok(info) => {
                size += info.len();
                files += 1;
            }
            Err(_) => {}
        }
    }
    (size, files, folders)
}

/// Copies extra attributes such as tags. Failing here never fails the copy.
pub fn copy_attributes(from: &File, to: &File) {
    let mut names = vec![0u8; 16384];
    // SAFETY: the buffers are as long as stated, and the names come from the kernel, ending in 0.
    unsafe {
        let count = libc::flistxattr(from.as_raw_fd(), names.as_mut_ptr().cast(), names.len());
        if count <= 0 {
            return;
        }
        for name in names[..count as usize].split_inclusive(|&b| b == 0).filter(|n| n.starts_with(b"user.")) {
            let mut value = vec![0u8; 65536];
            let size = libc::fgetxattr(from.as_raw_fd(), name.as_ptr().cast(), value.as_mut_ptr().cast(), value.len());
            if size >= 0 {
                libc::fsetxattr(to.as_raw_fd(), name.as_ptr().cast(), value.as_ptr().cast(), size as usize, 0);
            }
        }
    }
}

/// After this much, a copy to another drive is really written there.
const STAGE: u64 = 128 << 20;

/// Copies the rest of one file to another. With `stages`, the drive has to keep up, so that a break only harms the end.
fn pump(job: &Job, src: &mut File, dst: &mut File, stages: bool) -> Res {
    let mut waiting = 0;
    let mut stage = |dst: &File, count: u64| -> Res {
        waiting += count;
        if stages && waiting >= STAGE {
            dst.sync_data()?;
            waiting = 0;
        }
        job.add(count)
    };
    loop {
        // SAFETY: both files stay open. The kernel copies, or shares the data where it can.
        let count = unsafe {
            libc::copy_file_range(src.as_raw_fd(), std::ptr::null_mut(), dst.as_raw_fd(),
                                  std::ptr::null_mut(), 32 << 20, 0)
        };
        if count > 0 {
            stage(dst, count as u64)?;
            continue;
        }
        if count < 0 {
            let err = io::Error::last_os_error();
            if !matches!(err.raw_os_error(), Some(libc::EXDEV | libc::EINVAL | libc::ENOSYS | libc::EPERM
                | libc::EOPNOTSUPP | libc::EBADF | libc::ETXTBSY)) {
                return Err(err.into());
            }
        }
        break;
    }
    // Whatever is left, for example between drives or for files that hide their size.
    let mut buffer = vec![0; 1 << 20];
    loop {
        let count = match src.read(&mut buffer) {
            Ok(0) => break,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            other => other?,
        };
        dst.write_all(&buffer[..count])?;
        stage(dst, count as u64)?;
    }
    Ok(())
}

/// Reads until the buffer is full or the file ends.
fn read_full(file: &mut File, buffer: &mut [u8]) -> io::Result<usize> {
    let mut have = 0;
    while have < buffer.len() {
        match file.read(&mut buffer[have..]) {
            Ok(0) => break,
            Ok(n) => have += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err),
        }
    }
    Ok(have)
}

/// Whether the next `size` bytes of two files are the same.
fn same(a: &mut File, b: &mut File, size: u64, step: &mut dyn FnMut(u64) -> Res) -> Res<bool> {
    let (mut x, mut y) = (vec![0; 1 << 20], vec![0; 1 << 20]);
    let mut left = size;
    while left > 0 {
        let want = left.min(1 << 20) as usize;
        let (n, m) = (read_full(a, &mut x[..want])?, read_full(b, &mut y[..want])?);
        if n != m || n != want || x[..n] != y[..m] { return Ok(false) }
        left -= n as u64;
        step(n as u64)?;
    }
    Ok(true)
}

fn same_files(a: &Path, b: &Path, step: &mut dyn FnMut(u64) -> Res) -> Res<bool> {
    let (mut a, mut b) = (File::open(a)?, File::open(b)?);
    let size = a.metadata()?.len();
    if size != b.metadata()?.len() { return Ok(false) }
    same(&mut a, &mut b, size, step)
}

/// Compares a finished copy with its original, as it is on the drive and not in the memory.
pub fn check_copy(job: &Job, source: &Path, target: &Path) -> Res {
    let file = File::open(target)?;
    file.sync_all()?;
    // SAFETY: the file is open. This only asks the kernel to forget what it remembers of it.
    unsafe { libc::posix_fadvise(file.as_raw_fd(), 0, 0, libc::POSIX_FADV_DONTNEED) };
    if same_files(source, target, &mut |n| job.add(n))? { return Ok(()) }
    Err(problem("The copy is not the same as the original, so it was deleted. The drive may be damaged.").into())
}

/// Files from this size on can be resumed after a break.
const LARGE: u64 = 32 << 20;

/// The unfinished copy of a file. The name follows from the original, so that a later copy of the same file finds it.
pub fn part_of(source: &Path, info: &fs::Metadata, folder: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let mut sum = gtk::glib::Checksum::new(gtk::glib::ChecksumType::Sha256).expect("SHA-256 always exists");
    sum.update(source.as_os_str().as_bytes());
    sum.update(format!("\0{} {} {}", info.len(), info.mtime(), info.mtime_nsec()).as_bytes());
    folder.join(format!(".voxel-{}.part", &sum.string().unwrap_or_default()[..24]))
}

/// Copies a large file under a name of its own first. A break leaves that, and the next try goes on from there.
/// False if another job copies the same file to the same folder at this moment.
fn copy_large(job: &Job, src: &mut File, info: &fs::Metadata, source: &Path, target: &Path) -> Res<bool> {
    use std::io::{Seek, SeekFrom};
    use std::os::unix::fs::OpenOptionsExt;
    let part = part_of(source, info, parent(target));
    let mut dst = OpenOptions::new().read(true).write(true).create(true).truncate(false).mode(0o600).custom_flags(libc::O_NOFOLLOW).open(&part)?;
    // SAFETY: the file is open. The lock ends with it.
    if unsafe { libc::flock(dst.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 && io::Error::last_os_error().raw_os_error() == Some(libc::EWOULDBLOCK) {
        return Ok(false);
    }
    let there = dst.metadata()?;
    if !there.is_file() { return Ok(false) }
    let mut have = there.len();
    // Everything that may not have reached the drive must match before the copy goes on.
    let stages = there.dev() != info.dev();
    let back = if stages { have.min(2 * STAGE) } else { have };
    let mut good = have <= info.len();
    if good && have > 0 {
        src.seek(SeekFrom::Start(have - back))?;
        dst.seek(SeekFrom::Start(have - back))?;
        good = same(src, &mut dst, back, &mut |_| job.check())?;
    }
    if !good { have = 0 }
    dst.set_len(have)?;
    src.seek(SeekFrom::Start(have))?;
    dst.seek(SeekFrom::Start(have))?;
    let result = job.add(have).and_then(|()| pump(job, src, &mut dst, stages)).and_then(|()| {
        finish_copy(src, &dst, info)?;
        if job.verify { check_copy(job, source, &part) } else { Ok(()) }
    });
    let whole = dst.metadata().is_ok_and(|i| i.len() >= info.len());
    match result {
        Ok(()) => { move_free(&part, target)?; Ok(true) }
        Err(err) => {
            let full = matches!(&err, Fail::Io(e) if matches!(e.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT)));
            if whole || full || matches!(err, Fail::Cancelled) { let _ = fs::remove_file(&part); }
            Err(err)
        }
    }
}

fn finish_copy(src: &File, dst: &File, info: &fs::Metadata) -> Res {
    copy_attributes(src, dst);
    let _ = dst.set_permissions(info.permissions());
    let _ = dst.set_times(FileTimes::new().set_accessed(info.accessed()?).set_modified(info.modified()?));
    Ok(())
}

fn copy_data(job: &Job, source: &Path, target: &Path) -> Res {
    let info = fs::metadata(source)?;
    if !info.is_file() {
        return Err(problem("Not a regular file").into()); // Opening a pipe could wait forever.
    }
    let mut src = File::open(source)?;
    if info.len() >= LARGE && copy_large(job, &mut src, &info, source, target)? { return Ok(()) }
    let mut dst = OpenOptions::new().write(true).create_new(true).open(target)?;
    let result = pump(job, &mut src, &mut dst, false).and_then(|()| {
        finish_copy(&src, &dst, &info)?;
        if job.verify { check_copy(job, source, target) } else { Ok(()) }
    });
    if result.is_err() { let _ = fs::remove_file(target); }
    result
}

/// Deletes what a copy that was cut off has left behind.
pub fn clean_parts(paths: &[PathBuf], folder: &Path) {
    fn clean(source: &Path, folder: &Path) {
        let Ok(info) = fs::symlink_metadata(source) else { return };
        if info.is_dir() {
            for item in fs::read_dir(source).into_iter().flatten().flatten() { clean(&item.path(), &folder.join(base(source))) }
        } else if info.is_file() && info.len() >= LARGE {
            let _ = fs::remove_file(part_of(source, &info, folder));
        }
    }
    for path in paths { clean(path, folder) }
}

/// Copies anything to a free `target`. False means that some part of it failed.
pub fn copy_tree(job: &mut Job, source: &Path, target: &Path) -> Res<bool> {
    job.check()?;
    job.now(source);
    let info = fs::symlink_metadata(source)?;
    if info.is_symlink() {
        std::os::unix::fs::symlink(fs::read_link(source)?, target)?;
        return Ok(true);
    }
    if !info.is_dir() {
        copy_data(job, source, target)?;
        return Ok(true);
    }
    let names: Vec<_> = fs::read_dir(source)?.collect::<Result<_, _>>()?;
    fs::create_dir(target)?;
    let mut complete = true;
    for item in names {
        let result = copy_tree(job, &item.path(), &target.join(item.file_name()));
        let ok = matches!(result, Ok(true));
        job.note(&item.path(), result.map(|_| ()))?;
        complete &= ok;
    }
    if let Ok(folder) = File::open(target) {
        if let Ok(from) = File::open(source) {
            copy_attributes(&from, &folder);
        }
        let _ = folder.set_times(FileTimes::new().set_modified(info.modified()?));
    }
    let _ = fs::set_permissions(target, info.permissions());
    Ok(complete)
}

/// Copies or moves one item into `folder`, settling name conflicts.
fn place(job: &mut Job, source: &Path, folder: &Path, moving: bool) -> Res {
    job.check()?;
    let name = base(source);
    let mut target = folder.join(&name);
    if let Ok(there) = fs::symlink_metadata(&target) {
        let here = fs::symlink_metadata(source)?;
        if (here.dev(), here.ino()) == (there.dev(), there.ino()) {
            if moving {
                return Ok(());
            }
            target = free_name(folder, &name); // Copying in place makes a duplicate.
        } else if job.resume && here.is_file() && there.is_file() && here.len() == there.len() && (here.mtime() - there.mtime()).abs() <= 2
            && (!moving || same_files(source, &target, &mut |_| job.check())?) {
            // This one arrived before the break.
            if moving {
                trash::remove(source)?;
                job.steps.push(Step::Move(source.into(), target));
            }
            return job.add(here.len());
        } else {
            let known = job.resume && here.is_dir() && there.is_dir();
            match if known { Choice::Merge } else { job.conflict(source, &target)? } {
                Choice::Skip | Choice::Cancel => return Ok(()),
                Choice::Merge if is_tree(source) && is_tree(&target) => {
                    for item in fs::read_dir(source)?.flatten() {
                        let result = place(job, &item.path(), &target, moving);
                        job.note(&item.path(), result)?;
                    }
                    if moving && fs::read_dir(source)?.next().is_none() {
                        let item = trash::put(source)?;
                        job.steps.push(Step::Trash(item));
                    }
                    job.made.push(target);
                    return Ok(());
                }
                Choice::Replace | Choice::Merge => {
                    let item = trash::put(&target)?;
                    job.steps.push(Step::Trash(item));
                }
                Choice::Keep => target = free_name(folder, &name),
            }
        }
    }
    if moving {
        match move_free(source, &target) {
            Ok(()) => {
                job.steps.push(Step::Move(source.into(), target.clone()));
                job.made.push(target);
                return Ok(());
            }
            Err(err) if err.raw_os_error() == Some(libc::EXDEV) => {}
            Err(err) => return Err(err.into()),
        }
    }
    let fresh = !exists(&target);
    let complete = match copy_tree(job, source, &target) {
        Ok(complete) => complete,
        Err(err) => {
            // A cancelled copy removes what it made. The original has not been touched yet.
            if fresh && exists(&target) {
                let _ = trash::remove(&target);
            }
            return Err(err);
        }
    };
    job.made.push(target.clone());
    if moving && complete {
        trash::remove(source)?;
        job.steps.push(Step::Move(source.into(), target));
    } else {
        job.steps.push(Step::Create(target));
    }
    Ok(())
}

fn move_all(job: &mut Job, paths: &[PathBuf], folder: &Path, moving: bool) -> Res {
    let dest = fs::canonicalize(folder)?;
    let dev = fs::metadata(&dest)?.dev();
    let mut good = Vec::new();
    let mut total = 0;
    for path in paths {
        let problem = match fs::symlink_metadata(path) {
            // It was moved before the break.
            Err(_) if job.resume && moving && exists(&folder.join(base(path))) => continue,
            Err(_) => Some("No longer exists"),
            Ok(info) if info.is_dir() && fs::canonicalize(path).is_ok_and(|p| dest.starts_with(p)) =>
                Some("Cannot be put inside itself"),
            Ok(info) => {
                if !(moving && info.dev() == dev) {
                    total += tree_size(path, &job.progress.stop).0;
                }
                None
            }
        };
        match problem {
            Some(text) => { job.note(path, Err(crate::ops::problem(text).into()))?; }
            None => good.push(path),
        }
    }
    job.total(if job.verify { total * 2 } else { total });
    for path in good {
        let result = place(job, path, folder, moving);
        job.note(path, result)?;
    }
    Ok(())
}

pub fn transfer(paths: Vec<PathBuf>, folder: PathBuf, moving: bool) -> Work {
    Box::new(move |job| move_all(job, &paths, &folder, moving))
}

/// The same with more care: `verify` compares the copies, and `resume` goes on after a break.
pub fn transfer_with(paths: Vec<PathBuf>, folder: PathBuf, moving: bool, verify: bool, resume: bool) -> Work {
    Box::new(move |job| {
        (job.verify, job.resume) = (verify, resume);
        move_all(job, &paths, &folder, moving)
    })
}

/// Moves items into a new folder inside `folder`.
pub fn gather(paths: Vec<PathBuf>, folder: PathBuf) -> Work {
    Box::new(move |job| {
        let target = new_folder(&folder, "New Folder")?;
        job.steps.push(Step::Create(target.clone()));
        let result = move_all(job, &paths, &target, true);
        job.made = vec![target];
        result
    })
}

pub fn links(paths: Vec<PathBuf>, folder: PathBuf) -> Work {
    Box::new(move |job| {
        for path in &paths {
            let made = crate::ops::link(path, &folder)?;
            job.steps.push(Step::Create(made.clone()));
            job.made.push(made);
        }
        Ok(())
    })
}

/// Runs `action` for each thing, counting them as progress.
fn each<T: Send + 'static>(things: Vec<T>, path: fn(&T) -> &Path,
                           action: impl Fn(&mut Job, &T) -> io::Result<()> + Send + 'static) -> Work {
    Box::new(move |job| {
        job.total(things.len() as u64);
        for thing in &things {
            job.check()?;
            job.now(path(thing));
            let result = action(job, thing);
            job.note(path(thing), result.map_err(Fail::Io))?;
            job.progress.done.fetch_add(1, Relaxed);
        }
        Ok(())
    })
}

pub fn to_trash(paths: Vec<PathBuf>) -> Work {
    each(paths, |p| p, |job, path| {
        job.steps.push(Step::Trash(trash::put(path)?));
        Ok(())
    })
}

pub fn restore(items: Vec<Item>) -> Work {
    each(items, |i| &i.original, |job, item| {
        let path = trash::restore(item)?;
        job.steps.push(Step::Create(path.clone()));
        job.made.push(path);
        Ok(())
    })
}

pub fn delete_forever(paths: Vec<PathBuf>) -> Work {
    each(paths, |p| p, |_, path| trash::remove(path))
}

pub fn delete_items(items: Vec<Item>) -> Work {
    each(items, |i| &i.path, |_, item| trash::delete(item))
}

/// Sets the permission bits of everything below a folder. Links are not followed.
pub fn set_access(path: PathBuf, files: u32, folders: u32) -> Work {
    fn walk(job: &mut Job, path: &Path, files: u32, folders: u32) -> Res {
        job.check()?;
        let info = fs::symlink_metadata(path)?;
        if info.is_symlink() {
            return Ok(());
        }
        if info.is_dir() {
            for item in fs::read_dir(path)?.flatten() {
                let result = walk(job, &item.path(), files, folders);
                job.note(&item.path(), result)?;
            }
        }
        fs::set_permissions(path, fs::Permissions::from_mode(if info.is_dir() { folders } else { files }))?;
        job.progress.done.fetch_add(1, Relaxed);
        Ok(())
    }
    Box::new(move |job| {
        let (_, count, more) = tree_size(&path, &job.progress.stop);
        job.total(count + more);
        walk(job, &path, files, folders)
    })
}

/// Reverses recorded steps. The new job's steps are what it takes to redo them.
pub fn undo(mut steps: Vec<Step>) -> Work {
    steps.reverse();
    fn path(step: &Step) -> &Path {
        match step {
            Step::Create(path) | Step::Move(_, path) => path,
            Step::Trash(item) => &item.original,
        }
    }
    each(steps, path, |job, step| {
        match step {
            Step::Create(path) => job.steps.push(Step::Trash(trash::put(path)?)),
            Step::Trash(item) => {
                let path = trash::restore(item)?;
                job.steps.push(Step::Create(path.clone()));
                job.made.push(path);
            }
            Step::Move(old, new) => {
                if exists(old) {
                    return Err(problem("The old name is taken again"));
                }
                fs::create_dir_all(parent(old))?;
                if let Err(err) = move_free(new, old) {
                    if err.raw_os_error() != Some(libc::EXDEV) {
                        return Err(err);
                    }
                    match copy_tree(job, new, old) {
                        Ok(true) => trash::remove(new)?,
                        Ok(false) => return Err(problem("Some files could not be moved back")),
                        Err(Fail::Io(err)) => return Err(err),
                        Err(Fail::Cancelled) => {
                            let _ = trash::remove(old);
                            return Err(problem("Cancelled"));
                        }
                    }
                }
                job.steps.push(Step::Move(new.clone(), old.clone()));
                job.made.push(old.clone());
            }
        }
        Ok(())
    })
}

/// Cuts a file into parts of `size` bytes: name.001, name.002 and so on.
pub fn split(path: PathBuf, size: u64) -> Work {
    Box::new(move |job| {
        let size = size.max(1);
        let mut from = File::open(&path)?;
        let total = from.metadata()?.len();
        job.total(total);
        let count = total.div_ceil(size).max(1);
        if count > 999 { return Err(crate::ops::problem("That would make more than 999 parts").into()) }
        let part = |i: u64| { let mut n = path.clone().into_os_string(); n.push(format!(".{i:03}")); PathBuf::from(n) };
        if let Some(old) = (1..=count).map(part).find(|p| exists(p)) {
            return Err(crate::ops::problem(format!("“{}” already exists", base(&old).to_string_lossy())).into());
        }
        let mut made = vec![];
        let mut buffer = vec![0; 1 << 20];
        let mut run = |job: &mut Job| -> Res {
            for i in 1..=count {
                let mut to = File::options().write(true).create_new(true).open(part(i))?;
                made.push(part(i));
                job.now(&part(i));
                let mut left = size.min(total - (i - 1) * size);
                while left > 0 {
                    let room = buffer.len().min(left as usize);
                    let n = from.read(&mut buffer[..room])?;
                    if n == 0 { return Err(crate::ops::problem("The file changed while it was read").into()) }
                    to.write_all(&buffer[..n])?;
                    left -= n as u64;
                    job.add(n as u64)?;
                }
            }
            Ok(())
        };
        if let Err(err) = run(job) {
            for path in made { let _ = fs::remove_file(path); }
            return Err(err);
        }
        job.steps.extend(made.iter().cloned().map(Step::Create));
        job.made = made;
        Ok(())
    })
}

/// Puts the parts of a file together again, from its first part.
pub fn join(first: PathBuf) -> Work {
    Box::new(move |job| {
        let folder = crate::ops::parent(&first).to_path_buf();
        let name = base(&first).to_string_lossy().into_owned();
        let Some(whole) = name.strip_suffix(".001").filter(|n| !n.is_empty()) else { return Err(crate::ops::problem("This is not the first part of a file").into()) };
        let parts: Vec<PathBuf> = (1..=999).map(|i| folder.join(format!("{whole}.{i:03}"))).take_while(|p| p.is_file()).collect();
        // A part that is missing in the middle would make a broken file.
        if let Some(next) = (parts.len() + 2..=(parts.len() + 20).min(999)).map(|i| folder.join(format!("{whole}.{i:03}"))).find(|p| exists(p)) {
            return Err(crate::ops::problem(format!("A part before “{}” is missing", base(&next).to_string_lossy())).into());
        }
        job.total(parts.iter().filter_map(|p| p.metadata().ok()).map(|i| i.len()).sum());
        let temp = free_name(&folder, format!(".joining-{}", std::process::id()).as_ref());
        let run = |job: &mut Job| -> Res<PathBuf> {
            let mut to = File::options().write(true).create_new(true).open(&temp)?;
            let mut buffer = vec![0; 1 << 20];
            for part in &parts {
                job.now(part);
                let mut from = File::open(part)?;
                loop {
                    let n = from.read(&mut buffer)?;
                    if n == 0 { break }
                    to.write_all(&buffer[..n])?;
                    job.add(n as u64)?;
                }
            }
            let target = free_name(&folder, whole.as_ref());
            move_free(&temp, &target)?;
            Ok(target)
        };
        match run(job) {
            Ok(target) => {
                job.steps.push(Step::Create(target.clone()));
                job.made.push(target);
                Ok(())
            }
            Err(err) => {
                let _ = fs::remove_file(&temp);
                Err(err)
            }
        }
    })
}
