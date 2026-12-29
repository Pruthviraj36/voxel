// SPDX-License-Identifier: GPL-3.0-or-later
//! An index of the names of all files in the home folder, for instant search.
//!
//! Only folders whose time changed are read again, so it is current within a moment. Hidden files are left out.
use crate::model::{Entry, Matcher};
use gtk::glib;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

const MAGIC: &[u8] = b"voxel-index 1\n";
/// How many threads look at folders at the same time.
const HANDS: usize = 6;

/// Tells whether a folder is still the one that was read.
type Stamp = (u64, i64, i64);

/// The names in a folder: a letter for the type (d or f), the name and a zero, for each item.
struct Dir { stamp: Stamp, names: Box<[u8]> }

pub struct Index {
    root: PathBuf,
    dirs: BTreeMap<PathBuf, Dir>,
    /// Folders on other drives. These are searched directly.
    pub other: BTreeSet<PathBuf>,
}

enum Look { Dir(Dir, Vec<PathBuf>), Other, Gone }

/// Runs `action` for all things on a few threads, and keeps their order.
fn spread<T: Sync, R: Send>(things: &[T], action: impl Fn(&T) -> R + Sync) -> Vec<R> {
    if things.len() < 64 { return things.iter().map(action).collect() }
    let next = AtomicUsize::new(0);
    let mut all: Vec<(usize, Vec<R>)> = std::thread::scope(|s| {
        let hands: Vec<_> = (0..HANDS).map(|_| s.spawn(|| {
            let mut out = vec![];
            loop {
                let from = next.fetch_add(64, Relaxed);
                if from >= things.len() { return out }
                out.push((from, things[from..(from + 64).min(things.len())].iter().map(&action).collect()));
            }
        })).collect();
        hands.into_iter().flat_map(|h| h.join().unwrap_or_default()).collect()
    });
    all.sort_by_key(|a| a.0);
    all.into_iter().flat_map(|a| a.1).collect()
}

fn names(dir: &Dir) -> impl Iterator<Item = (bool, &OsStr)> {
    dir.names.split(|&b| b == 0).filter(|n| n.len() > 1).map(|n| (n[0] == b'd', OsStr::from_bytes(&n[1..])))
}

fn read(path: &Path, drive: u64) -> Look {
    let Ok(info) = std::fs::symlink_metadata(path) else { return Look::Gone };
    if !info.is_dir() { return Look::Gone }
    if info.dev() != drive { return Look::Other }
    let (mut list, mut inside) = (vec![], vec![]);
    for item in std::fs::read_dir(path).into_iter().flatten().flatten() {
        let name = item.file_name();
        if name.as_bytes().starts_with(b".") { continue }
        let is_dir = item.file_type().is_ok_and(|t| t.is_dir());
        list.push(if is_dir { b'd' } else { b'f' });
        list.extend_from_slice(name.as_bytes());
        list.push(0);
        if is_dir { inside.push(item.path()) }
    }
    // A folder that changed just now could change again without getting another time.
    let fresh = crate::model::now() - info.mtime() < 3;
    Look::Dir(Dir { stamp: (info.ino(), info.mtime(), if fresh { -1 } else { info.mtime_nsec() }), names: list.into() }, inside)
}

impl Index {
    pub fn new(root: &Path) -> Index {
        Index { root: root.into(), dirs: BTreeMap::new(), other: BTreeSet::new() }
    }

    pub fn covers(&self, folder: &Path) -> bool {
        self.dirs.contains_key(folder)
    }

    pub fn len(&self) -> usize {
        self.dirs.values().map(|d| names(d).count()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.dirs.is_empty()
    }

    /// The folders that have to be read again.
    fn changed(&self) -> io::Result<(u64, Vec<PathBuf>)> {
        let drive = std::fs::symlink_metadata(&self.root)?.dev();
        let known: Vec<_> = self.dirs.iter().collect();
        let old = spread(&known, |(path, dir)| {
            std::fs::symlink_metadata(path).map_or(true, |i| !i.is_dir() || i.dev() != drive || (i.ino(), i.mtime(), i.mtime_nsec()) != dir.stamp)
        });
        let mut out: Vec<PathBuf> = known.into_iter().zip(old).filter(|k| k.1).map(|k| k.0.0.clone()).collect();
        // Drives that are not there any more.
        out.extend(self.other.iter().filter(|p| std::fs::symlink_metadata(p).map_or(true, |i| i.dev() == drive)).cloned());
        if self.dirs.is_empty() { out.push(self.root.clone()) }
        Ok((drive, out))
    }

    /// Reads folders and everything new below them.
    fn read(&self, mut todo: Vec<PathBuf>, drive: u64) -> Vec<(PathBuf, Look)> {
        let mut out = vec![];
        let mut seen: BTreeSet<PathBuf> = todo.iter().cloned().collect();
        while !todo.is_empty() {
            let found = spread(&todo, |p| read(p, drive));
            let mut next = vec![];
            for (path, look) in todo.into_iter().zip(found) {
                if let Look::Dir(_, inside) = &look {
                    for p in inside {
                        if !self.dirs.contains_key(p) && !self.other.contains(p) && seen.insert(p.clone()) { next.push(p.clone()) }
                    }
                }
                out.push((path, look));
            }
            todo = next;
        }
        out
    }

    fn forget(&mut self, path: &Path) {
        let inside: Vec<PathBuf> = self.dirs.range(path.to_path_buf()..).take_while(|d| d.0.starts_with(path)).map(|d| d.0.clone()).collect();
        for p in inside { self.dirs.remove(&p); }
    }

    fn take_in(&mut self, news: Vec<(PathBuf, Look)>) {
        for (path, _) in news.iter().filter(|n| !matches!(n.1, Look::Dir(..))) { self.forget(path) }
        for (path, look) in news {
            self.other.remove(&path);
            match look {
                Look::Dir(dir, _) => { self.dirs.insert(path, dir); }
                Look::Other => { self.other.insert(path); }
                Look::Gone => {}
            }
        }
    }

    /// Brings the index up to date. The number of folders that were read.
    pub fn refresh(&mut self) -> io::Result<usize> {
        let (drive, todo) = self.changed()?;
        let news = self.read(todo, drive);
        let count = news.len();
        self.take_in(news);
        Ok(count)
    }

    /// The best matches below a folder, and whether there were more than `limit`.
    pub fn search(&self, folder: &Path, search: &str, limit: usize, stop: &(dyn Fn() -> bool + Sync)) -> (Vec<Arc<Entry>>, bool) {
        let (matcher, words) = (Matcher::new(search), search.trim().to_lowercase());
        let dirs: Vec<_> = self.dirs.range(folder.to_path_buf()..).take_while(|d| d.0.starts_with(folder)).collect();
        let found = spread(&dirs, |(path, dir)| {
            let mut out: Vec<(u8, usize, &Path, &OsStr)> = vec![];
            if stop() { return out }
            for (_, name) in names(dir) {
                let low = name.to_string_lossy().to_lowercase();
                if !matcher.test(&low) { continue }
                let at = low.find(&words);
                let rank = match at {
                    _ if low == words => 0,
                    Some(0) if low[words.len()..].starts_with('.') => 1,
                    Some(0) => 2,
                    Some(at) if !low[..at].ends_with(char::is_alphanumeric) => 3,
                    _ => 4,
                };
                out.push((rank, path.as_os_str().len(), path, name));
            }
            out
        });
        let mut all: Vec<_> = found.into_iter().flatten().collect();
        let full = all.len() > limit;
        if full {
            // Only the best ones need an order.
            all.select_nth_unstable(limit);
            all.truncate(limit);
        }
        all.sort_unstable();
        let entries = spread(&all, |(_, _, path, name)| {
            if stop() { return None }
            let path = path.join(name);
            let shown = path.strip_prefix(folder).unwrap_or(&path).to_string_lossy().into_owned();
            Entry::new(path, shown).ok().map(Arc::new) // It can be gone already.
        });
        (entries.into_iter().flatten().collect(), full)
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        use io::Write;
        std::fs::create_dir_all(crate::ops::parent(file))?;
        let temp = file.with_extension("new");
        let mut out = io::BufWriter::with_capacity(1 << 20, std::fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&temp)?);
        out.write_all(MAGIC)?;
        let mut put = |bytes: &[u8]| -> io::Result<()> {
            out.write_all(&(bytes.len() as u32).to_le_bytes())?;
            out.write_all(bytes)
        };
        put(self.root.as_os_str().as_bytes())?;
        for (path, d) in &self.dirs {
            put(path.as_os_str().as_bytes())?;
            let (a, b, c) = d.stamp;
            put(&[a.to_le_bytes(), b.to_le_bytes(), c.to_le_bytes()].concat())?;
            put(&d.names)?;
        }
        out.into_inner().map_err(|e| e.into_error())?;
        std::fs::rename(temp, file)
    }

    /// Reads a saved index. Nothing if it is damaged or belongs to another folder.
    pub fn load(file: &Path, root: &Path) -> Option<Index> {
        let data = std::fs::read(file).ok()?;
        let mut rest = data.strip_prefix(MAGIC)?;
        let mut take = || -> Option<Option<&[u8]>> {
            if rest.is_empty() { return Some(None) }
            let (size, after) = rest.split_first_chunk::<4>()?;
            let size = u32::from_le_bytes(*size) as usize;
            let part = after.get(..size)?;
            rest = &after[size..];
            Some(Some(part))
        };
        let path = |bytes: &[u8]| PathBuf::from(std::ffi::OsString::from_vec(bytes.to_vec()));
        if path(take()??) != root { return None }
        let mut dirs = vec![];
        while let Some(at) = take()? {
            let stamp: [u8; 24] = take()??.try_into().ok()?;
            let part = |i: usize| stamp[i * 8..][..8].try_into().map(u64::from_le_bytes).unwrap_or_default();
            dirs.push((path(at), Dir { stamp: (part(0), part(1) as i64, part(2) as i64), names: take()??.into() }));
        }
        Some(Index { root: root.into(), dirs: dirs.into_iter().collect(), other: BTreeSet::new() })
    }
}

// --- The index of the home folder -----------------------------------------

struct Shared { index: Option<Index>, used: Instant, checked: Option<Instant>, saved: Option<Instant> }

static SHARED: RwLock<Option<Shared>> = RwLock::new(None);
/// Held by whoever builds or refreshes the index.
static WORK: Mutex<()> = Mutex::new(());
static BUILDING: AtomicBool = AtomicBool::new(false);
/// Turned off in Preferences.
static OFF: AtomicBool = AtomicBool::new(false);

pub fn file() -> PathBuf {
    glib::user_cache_dir().join("voxel/names")
}

fn with<T>(action: impl FnOnce(&Index) -> T) -> Option<T> {
    SHARED.read().ok()?.as_ref()?.index.as_ref().map(action)
}

fn change<T>(action: impl FnOnce(&mut Shared) -> T) -> Option<T> {
    let mut s = SHARED.write().ok()?;
    Some(action(s.get_or_insert_with(|| Shared { index: None, used: Instant::now(), checked: None, saved: None })))
}

/// Loads the index if it was saved before. With `build`, it is made otherwise, which can take some seconds.
pub fn ready(build: bool) -> bool {
    change(|s| s.used = Instant::now());
    if with(|_| ()).is_some() { return true }
    if !build && BUILDING.load(Relaxed) { return false }
    let Ok(_work) = WORK.lock() else { return false };
    if with(|_| ()).is_some() { return true }
    let root = glib::home_dir();
    let mut index = Index::load(&file(), &root);
    let made = index.is_none();
    if made {
        if !build { return false }
        let mut new = Index::new(&root);
        if new.refresh().is_err() { return false }
        if OFF.load(Relaxed) { return false }
        let _ = new.save(&file());
        index = Some(new);
    }
    change(|s| {
        (s.index, s.used) = (index, Instant::now());
        s.checked = made.then(Instant::now);
        s.saved = made.then(Instant::now);
    });
    std::thread::spawn(tidy);
    true
}

/// Gives the memory back when nobody has searched for a while.
fn tidy() {
    loop {
        std::thread::sleep(Duration::from_secs(30));
        let done = change(|s| {
            let old = s.used.elapsed() > Duration::from_secs(150);
            if old { *s = Shared { index: None, used: Instant::now(), checked: None, saved: None } }
            old || s.index.is_none()
        });
        if done != Some(false) { break }
    }
    // SAFETY: only returns unused memory to the system.
    unsafe { libc::malloc_trim(0) };
}

/// Makes the index in the background, or brings it up to date, for the next search.
pub fn prepare() {
    OFF.store(false, Relaxed);
    if BUILDING.swap(true, Relaxed) { return }
    std::thread::spawn(|| {
        if ready(true) { refresh(); }
        BUILDING.store(false, Relaxed);
    });
}

pub fn covers(folder: &Path) -> bool {
    with(|i| i.covers(folder)).unwrap_or(false)
}

/// Looks for changes, unless that happened a moment ago. True if there were any.
pub fn refresh() -> bool {
    let Ok(_work) = WORK.lock() else { return false };
    if change(|s| s.checked.is_some_and(|c| c.elapsed() < Duration::from_secs(2))) != Some(false) { return false }
    // Others can go on searching while the folders are read.
    let Some(Some(news)) = with(|i| i.changed().ok().map(|(drive, todo)| i.read(todo, drive))) else { return false };
    let any = !news.is_empty();
    let late = change(|s| {
        if let Some(i) = &mut s.index { i.take_in(news) }
        s.checked = Some(Instant::now());
        let late = any && s.saved.is_none_or(|t| t.elapsed() > Duration::from_secs(300));
        if late { s.saved = s.checked }
        late
    });
    if late == Some(true) { with(|i| i.save(&file())); }
    any
}

/// The best matches, and whether there were too many of them.
pub fn search(folder: &Path, words: &str, stop: &(dyn Fn() -> bool + Sync)) -> Option<(Vec<Arc<Entry>>, bool)> {
    const LIMIT: usize = 20_000;
    let (mut all, mut full) = with(|i| i.search(folder, words, LIMIT, stop))?;
    let other: Vec<PathBuf> = with(|i| i.other.iter().filter(|o| o.starts_with(folder)).cloned().collect()).unwrap_or_default();
    for place in other {
        let more = std::cell::RefCell::new(vec![]);
        full |= crate::model::find(&place, words, false, false, stop, &|batch| more.borrow_mut().extend(batch));
        for mut e in more.into_inner() {
            if let Some(e) = Arc::get_mut(&mut e) { e.name = e.path.strip_prefix(folder).unwrap_or(&e.path).to_string_lossy().into_owned() }
            all.push(e);
        }
    }
    Some((all, full))
}

/// Deletes the index, after it was turned off.
pub fn clear() {
    OFF.store(true, Relaxed);
    change(|s| s.index = None);
    let _ = std::fs::remove_file(file());
}
