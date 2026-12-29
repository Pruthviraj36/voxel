// SPDX-License-Identifier: GPL-3.0-or-later
//! How many items folders have, or how large they are, counted in the background.
use crate::model::Entry;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::{Arc, Condvar, Mutex};

/// A folder, and whether its size is wanted rather than its number of items.
type Key = (PathBuf, bool);

#[derive(Default)]
struct Queue { todo: Mutex<Vec<(Key, i64)>>, more: Condvar, stop: AtomicBool }

#[derive(Default)]
struct Store {
    /// The time of the folder's last change, and the result. No result means that it cannot be read.
    done: HashMap<Key, (i64, Option<u64>)>,
    pending: HashSet<Key>,
    queue: Option<Arc<Queue>>,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::default();
}

/// The number of items or bytes in a folder, or nothing while that is not known.
pub fn get(e: &Entry, size: bool) -> Option<u64> {
    // Counting over a network is slow, and links would count things twice.
    if !e.is_dir || !e.path.starts_with("/") || (size && e.is_link) || e.path.to_string_lossy().contains("/gvfs/") {
        return None;
    }
    let key = (e.path.clone(), size);
    STORE.with_borrow_mut(|s| {
        let old = s.done.get(&key).copied();
        if old.is_none_or(|(time, _)| time < e.mtime) && s.pending.insert(key.clone()) {
            let queue = s.queue.get_or_insert_with(start).clone();
            if let Ok(mut todo) = queue.todo.lock() { todo.push((key, e.mtime)) }
            queue.more.notify_one();
        }
        old.and_then(|o| o.1)
    })
}

fn start() -> Arc<Queue> {
    let queue: Arc<Queue> = Arc::default();
    for _ in 0..2 {
        let q = queue.clone();
        std::thread::spawn(move || loop {
            let (key, time) = {
                let Ok(mut todo) = q.todo.lock() else { return };
                loop {
                    if let Some(key) = todo.pop() { break key }
                    todo = match q.more.wait(todo) { Ok(todo) => todo, Err(_) => return };
                }
            };
            q.stop.store(false, Relaxed);
            let value = if key.1 {
                Some(crate::jobs::tree_size(&key.0, &q.stop).0)
            } else {
                std::fs::read_dir(&key.0).ok().map(|items| items.count() as u64)
            };
            let whole = !q.stop.load(Relaxed);
            crate::post(move || {
                let last = STORE.with_borrow_mut(|s| {
                    s.pending.remove(&key);
                    if whole { s.done.insert(key.clone(), (time, value)); }
                    s.pending.is_empty()
                });
                crate::window::measured(key.1 && last);
            });
        });
    }
    queue
}

/// Drops waiting work, for example when leaving a folder.
pub fn cancel() {
    STORE.with_borrow_mut(|s| {
        let Some(queue) = &s.queue else { return };
        queue.stop.store(true, Relaxed);
        if let Ok(mut todo) = queue.todo.lock() {
            for (key, _) in todo.drain(..) { s.pending.remove(&key); }
        }
    });
}

/// Forgets the sizes of folders around a changed path. A folder's own time does not show changes deeper down.
pub fn forget(changed: &Path) {
    STORE.with_borrow_mut(|s| s.done.retain(|(path, size), old| {
        // Old numbers of items stay visible until they are counted again.
        if !*size && changed.parent() == Some(path.as_path()) { old.0 = i64::MIN }
        !*size || !(changed.starts_with(path) || path.starts_with(changed))
    }));
}

/// Counts folders again that changed just now, as times are only known to the second.
pub fn recheck(entries: &[std::sync::Arc<Entry>]) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
    STORE.with_borrow_mut(|s| for e in entries.iter().filter(|e| e.is_dir && now - e.mtime < 5) {
        if let Some(old) = s.done.get_mut(&(e.path.clone(), false)) { old.0 = i64::MIN }
    });
}
