// SPDX-License-Identifier: GPL-3.0-or-later
//! Listing, typing, sorting and filtering files, using the rules in Blender's space_file.
use crate::ops::{base, parent, split_name};
use gtk::glib;
use std::cmp::Ordering;
use std::collections::{HashSet, VecDeque};
use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, Read};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::Arc;
use std::time::{Duration, Instant};

pub const TRASH: &str = "trash:///";
/// Places that are lists of items from elsewhere. Real folders start with a slash.
pub const RECENT: &str = "recent:///";
pub const STARRED: &str = "starred:///";
pub const NETWORK: &str = "network:///";
/// Followed by the name of a label.
pub const LABEL: &str = "label:";

/// Coloured labels. Number 1 is the first.
pub const LABELS: [(&str, u32); 7] = [("Red", 0xe0554f), ("Orange", 0xe08a3c), ("Yellow", 0xd9c04a), ("Green", 0x6fb04e),
    ("Blue", 0x5a96e0), ("Purple", 0xa673d6), ("Grey", 0x8f8f8f)];

/// Whether a path is a folder on a disk, and not one of the lists above.
pub fn is_real(folder: &Path) -> bool {
    folder.starts_with("/")
}

pub fn title(folder: &Path) -> String {
    match folder.to_str() {
        Some(TRASH) => "Trash".into(),
        Some(RECENT) => "Recent Files".into(),
        Some(STARRED) => "Starred".into(),
        Some(NETWORK) => "Network".into(),
        Some("/") => "File System".into(),
        Some(text) if text.starts_with(LABEL) => text[LABEL.len()..].into(),
        Some(text) if opened_archive(text) => {
            // The name of the folder is the address of the archive, escaped twice more.
            let plain = |t: &str| glib::Uri::unescape_string(t, None::<&str>).map(|t| t.to_string()).unwrap_or_default();
            plain(plain(&plain(text)).rsplit('/').next().unwrap_or("Archive"))
        }
        _ => base(folder).to_string_lossy().into_owned(),
    }
}

/// Whether a folder is the top of an archive that was opened as a folder.
pub fn opened_archive(folder: &str) -> bool {
    folder.rsplit('/').next().is_some_and(|n| n.starts_with("archive:host="))
}

/// (name, icon, filter label, extensions). The first match wins, in Blender's order.
pub const KINDS: [(&str, &str, &str, &str); 13] = [
    ("folder", "file_folder", "Folders", ""),
    ("blend", "file_blend", ".blend Files", "blend ble"),
    ("backup", "file_backup", "Backup .blend Files", ""),
    ("image", "file_image", "Image Files", "png tga bmp jpg jpeg sgi rgb rgba tif tiff tx webp avif jp2 j2c hdr \
      dds dpx cin exr psd pdd psb"),
    ("movie", "file_movie", "Movie Files", "avi flc mov movie mp4 m4v m2v m2t m2ts mts ts mv avs wmv ogv r3d dv \
      mpeg mpg mpg2 vob mkv flv divx xvid mxf webm gif"),
    ("script", "file_script", "Script Files", "py"),
    ("font", "file_font", "Font Files", "ttf pfb otf woff woff2"),
    ("sound", "file_sound", "Sound Files", "wav ogg oga mp3 mp2 ac3 aac flac wma eac3 aif aiff m4a mka opus"),
    ("text", "file_text", "Text Files", "txt glsl osl data pov ini mcr inc fountain toml"),
    ("volume", "file_volume", "Volume Files", "vdb"),
    ("object", "file_3d", "3D Files", "obj mtl 3ds fbx glb gltf svg pdf ply stl abc usd usda usdc usdz"),
    ("archive", "file_archive", "Archives", "zip 7z rar tar gz xz bz2 zst tgz"),
    ("other", "file_blank", "Other Files", ""),
];

pub fn kind_of(name: &str) -> &'static str {
    let low = name.to_lowercase();
    if low.ends_with(".blend.gz") {
        return "blend";
    }
    let ext = low.rsplit_once('.').map_or("", |(_, ext)| ext);
    if ext.strip_prefix("blend").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit())) {
        return "backup";
    }
    if ext.is_empty() {
        return "other";
    }
    KINDS.iter().find(|k| k.3.split_ascii_whitespace().any(|e| e == ext)).map_or("other", |k| k.0)
}

#[derive(Debug)]
pub struct Entry {
    pub path: PathBuf,
    /// The shown name, relative to the listed folder when it includes subfolders.
    pub name: String,
    low: String,
    pub is_dir: bool,
    pub is_link: bool,
    pub hidden: bool,
    pub size: u64,
    pub mtime: i64,
    pub atime: i64,
    /// When it was created, or 0 where the drive does not record that.
    pub born: i64,
    pub mode: u32,
    pub uid: u32,
    pub gid: u32,
    pub kind: &'static str,
    /// How deep it is below the listed folder, for expanded folders.
    pub level: u16,
    /// The set of identical files it belongs to, from 1.
    pub twin: u32,
    /// The size of everything in a folder, once it is known.
    pub total: AtomicU64,
}

pub type Entries = Vec<Arc<Entry>>;

impl Entry {
    pub fn new(path: PathBuf, name: String) -> io::Result<Entry> {
        let info = fs::symlink_metadata(&path)?;
        Ok(Entry::from(path, name, info))
    }

    fn from(path: PathBuf, name: String, mut info: Metadata) -> Entry {
        let is_link = info.is_symlink();
        if is_link {
            if let Ok(goal) = fs::metadata(&path) {
                info = goal; // A broken link shows itself.
            }
        }
        let is_dir = info.is_dir();
        let last = name.rsplit('/').next().unwrap_or(&name);
        Entry {
            kind: if is_dir { "folder" } else { kind_of(last) }, hidden: last.starts_with('.'),
            low: name.to_lowercase(), is_dir, is_link, size: info.len(), mtime: info.mtime(), path, name,
            atime: info.atime(), mode: info.mode(), uid: info.uid(), gid: info.gid(), level: 0, twin: 0, total: AtomicU64::new(0),
            born: info.created().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_secs() as i64),
        }
    }

    /// Something that is not on this computer, such as a server.
    pub fn remote(address: PathBuf, name: String) -> Entry {
        Entry {
            low: name.to_lowercase(), path: address, name, is_dir: true, is_link: false, hidden: false, size: 0, mtime: 0, atime: 0,
            born: 0, mode: 0, uid: 0, gid: 0, kind: "folder", level: 0, twin: 0, total: AtomicU64::new(0),
        }
    }

    /// Fills in what follows from the name and type of an entry that another process listed.
    pub fn set_facts(&mut self, is_dir: bool, is_link: bool) {
        let last = self.name.rsplit('/').next().unwrap_or(&self.name);
        (self.kind, self.hidden) = (if is_dir { "folder" } else { kind_of(last) }, last.starts_with('.'));
        (self.is_dir, self.is_link) = (is_dir, is_link);
    }

    pub fn icon(&self) -> &'static str {
        if self.is_dir {
            return if self.is_link { "folder_redirect" } else { "file_folder" };
        }
        KINDS.iter().find(|k| k.0 == self.kind).map_or("file_blank", |k| k.1)
    }

    pub fn ext(&self) -> &str {
        let last = self.name.rsplit('/').next().unwrap_or("");
        last.trim_start_matches('.').rsplit_once('.').map_or("", |(_, ext)| ext)
    }

    pub fn type_name(&self) -> String {
        match self.ext() {
            _ if self.is_dir => "Folder".into(),
            ext if ext.is_empty() || ext.chars().count() > 9 => "File".into(),
            ext => ext.to_uppercase(),
        }
    }
}

/// Lists a folder, following `depth` levels of subfolders.
pub fn scan(folder: &Path, depth: u32, hidden: bool, cancelled: &dyn Fn() -> bool) -> io::Result<Entries> {
    let mut out = Vec::new();
    let mut todo = vec![(folder.to_path_buf(), String::new(), depth)];
    while let Some((here, prefix, left)) = todo.pop() {
        // Folders can name items to hide in a file called ".hidden".
        let list = if hidden { String::new() } else { fs::read_to_string(here.join(".hidden")).unwrap_or_default() };
        let unwanted: HashSet<&str> = list.lines().collect();
        let items = match fs::read_dir(&here) {
            Ok(items) => items,
            Err(err) if here == folder => return Err(err),
            Err(_) => continue,
        };
        for item in items.flatten() {
            if cancelled() {
                return Ok(out);
            }
            let raw = item.file_name();
            let name = raw.to_string_lossy();
            if !hidden && (name.starts_with('.') || unwanted.contains(&*name)) {
                continue;
            }
            let Ok(info) = item.metadata() else { continue }; // Vanished while listing.
            let entry = Entry::from(item.path(), format!("{prefix}{name}"), info);
            if left > 0 && entry.is_dir && !entry.is_link {
                todo.push((entry.path.clone(), format!("{}/", entry.name), left - 1));
            }
            out.push(Arc::new(entry));
        }
    }
    Ok(out)
}

/// Lists a folder and what is in those of its subfolders that are expanded.
pub fn scan_tree(folder: &Path, hidden: bool, expanded: &HashSet<PathBuf>, cancelled: &dyn Fn() -> bool) -> io::Result<Entries> {
    let mut out = scan(folder, 0, hidden, cancelled)?;
    let mut at = 0;
    while at < out.len() {
        let (path, level) = (out[at].path.clone(), out[at].level);
        // A link could lead back to a folder above it, so those stay closed.
        if out[at].is_dir && !out[at].is_link && expanded.contains(&path) {
            for mut entry in scan(&path, 0, hidden, cancelled).unwrap_or_default() {
                if let Some(entry) = Arc::get_mut(&mut entry) { entry.level = level + 1 }
                out.push(entry);
            }
        }
        at += 1;
    }
    Ok(out)
}

/// Puts the contents of expanded folders below them, keeping the order otherwise.
pub fn nest(entries: Entries) -> Entries {
    if entries.iter().all(|e| e.level == 0) {
        return entries;
    }
    let mut inside: std::collections::HashMap<PathBuf, Entries> = std::collections::HashMap::new();
    let (mut out, mut todo) = (Vec::with_capacity(entries.len()), Vec::new());
    for e in entries.into_iter().rev() {
        if e.level == 0 { todo.push(e) } else { inside.entry(parent(&e.path).into()).or_default().push(e) }
    }
    while let Some(e) = todo.pop() {
        if e.is_dir {
            if let Some(more) = inside.remove(&e.path) { todo.extend(more) }
        }
        out.push(e);
    }
    out
}

/// Finds files with the same content. Sets of them follow each other, the largest files first.
pub fn twins(folder: &Path, hidden: bool, cancelled: &dyn Fn() -> bool) -> Entries {
    let mut sizes: std::collections::HashMap<u64, Entries> = std::collections::HashMap::new();
    let mut seen = HashSet::new();
    let mut todo = vec![(folder.to_path_buf(), String::new())];
    while let Some((here, prefix)) = todo.pop() {
        for item in fs::read_dir(&here).into_iter().flatten().flatten() {
            if cancelled() { return vec![] }
            let raw = item.file_name();
            let name = raw.to_string_lossy();
            if !hidden && name.starts_with('.') { continue }
            let Ok(info) = item.metadata() else { continue };
            if info.is_dir() {
                todo.push((item.path(), format!("{prefix}{name}/")));
            } else if info.is_file() && info.len() > 0 && (info.nlink() == 1 || seen.insert((info.dev(), info.ino()))) {
                // Two names of one file take no extra room, so only the first counts.
                sizes.entry(info.len()).or_default().push(Arc::new(Entry::from(item.path(), format!("{prefix}{name}"), info)));
            }
        }
    }
    let mut groups: Vec<Entries> = sizes.into_values().filter(|g| g.len() > 1).collect();
    groups.sort_by_key(|g| std::cmp::Reverse(g[0].size));
    let (mut out, mut number) = (Vec::new(), 0);
    for group in groups {
        // The start tells most files apart, without reading all of them.
        let starts = split(group, Some(1 << 16), cancelled);
        for group in starts.into_iter().flat_map(|g| if g[0].size > 1 << 16 { split(g, None, cancelled) } else { vec![g] }) {
            number += 1;
            for mut e in group {
                if let Some(e) = Arc::get_mut(&mut e) { e.twin = number }
                out.push(e);
            }
        }
        if cancelled() { return vec![] }
    }
    out
}

/// Splits files into sets with the same content, or the same start. Leaves out those without a match.
fn split(files: Entries, limit: Option<u64>, cancelled: &dyn Fn() -> bool) -> Vec<Entries> {
    let mut sets: std::collections::BTreeMap<String, Entries> = std::collections::BTreeMap::new();
    for e in files {
        if let Some(sum) = checksum(&e.path, limit, cancelled) { sets.entry(sum).or_default().push(e) }
    }
    let mut sets: Vec<Entries> = sets.into_values().filter(|s| s.len() > 1).collect();
    for s in &mut sets { s.sort_by(|a, b| natural(&a.low, &b.low)) }
    sets.sort_by(|a, b| natural(&a[0].low, &b[0].low));
    sets
}

fn checksum(path: &Path, limit: Option<u64>, cancelled: &dyn Fn() -> bool) -> Option<String> {
    let mut file = File::open(path).ok()?.take(limit.unwrap_or(u64::MAX));
    let mut sum = glib::Checksum::new(glib::ChecksumType::Sha256)?;
    let mut buffer = vec![0; 1 << 18];
    loop {
        match file.read(&mut buffer).ok()? {
            _ if cancelled() => return None,
            0 => return sum.string(),
            n => sum.update(&buffer[..n]),
        }
    }
}

/// Compares names so that "file 2" comes before "file 10". Dots come first, as in Blender.
pub fn natural(a: &str, b: &str) -> Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    let (mut i, mut j) = (0, 0);
    let rank = |c: u8| match c {
        b'.' => 0u16,
        b'0'..=b'9' => 97,
        c => u16::from(c) * 2,
    };
    while i < x.len() && j < y.len() {
        if x[i].is_ascii_digit() && y[j].is_ascii_digit() {
            let run = |s: &[u8], from: usize| {
                let end = from + s[from..].iter().take_while(|c| c.is_ascii_digit()).count();
                (from + s[from..end].iter().take_while(|&&c| c == b'0').count(), end)
            };
            let ((si, ei), (sj, ej)) = (run(x, i), run(y, j));
            let order = (ei - si).cmp(&(ej - sj)).then_with(|| x[si..ei].cmp(&y[sj..ej]));
            if order != Ordering::Equal {
                return order;
            }
            (i, j) = (ei, ej);
        } else {
            let order = rank(x[i]).cmp(&rank(y[j]));
            if order != Ordering::Equal {
                return order;
            }
            i += 1;
            j += 1;
        }
    }
    (x.len() - i).cmp(&(y.len() - j))
}

pub fn sort(entries: &mut Entries, method: &str, invert: bool, folders_first: bool) {
    let name = |a: &Arc<Entry>, b: &Arc<Entry>| natural(&a.low, &b.low).then_with(|| a.name.cmp(&b.name));
    let flip = |order: Ordering, on: bool| if on { order.reverse() } else { order };
    let size = |e: &Entry| if e.is_dir { e.total.load(Relaxed) } else { e.size };
    if method == "found" {
        return; // Search results that already have a useful order.
    }
    entries.sort_by(|a, b| {
        let groups = if folders_first { b.is_dir.cmp(&a.is_dir) } else { Ordering::Equal };
        groups.then_with(|| match method {
            "type" => flip(a.ext().to_lowercase().cmp(&b.ext().to_lowercase()), invert).then_with(|| name(a, b)),
            // Newest and largest come first.
            "time" => flip(b.mtime.cmp(&a.mtime), invert).then_with(|| name(a, b)),
            "created" => flip(b.born.cmp(&a.born), invert).then_with(|| name(a, b)),
            "accessed" => flip(b.atime.cmp(&a.atime), invert).then_with(|| name(a, b)),
            "owner" => flip(a.uid.cmp(&b.uid), invert).then_with(|| name(a, b)),
            "group" => flip(a.gid.cmp(&b.gid), invert).then_with(|| name(a, b)),
            "mode" => flip((b.mode & 0o7777).cmp(&(a.mode & 0o7777)), invert).then_with(|| name(a, b)),
            "size" => flip(size(b).cmp(&size(a)), invert).then_with(|| name(a, b)),
            _ => flip(name(a, b), invert),
        })
    });
}

/// The heading that an item belongs below, with its place among the headings.
pub fn group(e: &Entry, by: &str, today: i64) -> (u32, String) {
    match by {
        "type" | "size" if e.is_dir => (0, "Folders".into()),
        "type" => KINDS.iter().position(|k| k.0 == e.kind).map_or((99, "Other Files".into()), |i| (i as u32 + 1, KINDS[i].2.into())),
        "size" => match e.size {
            0 => (6, "Empty".into()),
            1..100_000 => (5, "Up to 100 KB".into()),
            100_000..10_000_000 => (4, "100 KB to 10 MB".into()),
            10_000_000..1_000_000_000 => (3, "10 MB to 1 GB".into()),
            _ => (2, "Over 1 GB".into()),
        },
        "time" => match (e.mtime - today).div_euclid(86400) {
            0.. => (0, "Today".into()),
            -1 => (1, "Yesterday".into()),
            -7..=-2 => (2, "Last 7 Days".into()),
            -30..=-8 => (3, "Last 30 Days".into()),
            -365..=-31 => (4, "Last Year".into()),
            _ => (5, "Older".into()),
        },
        _ => match e.name.chars().next().unwrap_or(' ') {
            c if c.is_alphabetic() => { let c = c.to_uppercase().next().unwrap_or(c); (c as u32 + 1, c.into()) }
            c if c.is_numeric() => (1, "0 – 9".into()),
            _ => (0, "Symbols".into()),
        },
    }
}

/// When today started.
pub fn today() -> i64 {
    let now = glib::DateTime::now_local().ok();
    now.map_or(0, |n| n.to_unix() - i64::from(n.hour() * 3600 + n.minute() * 60) - n.seconds() as i64)
}

/// Matches with * and ? wildcards.
fn glob(pattern: &[char], text: &[char]) -> bool {
    let (mut p, mut t, mut star) = (0, 0, None);
    while t < text.len() {
        if p < pattern.len() && pattern[p] == '*' {
            star = Some((p, t));
            p += 1;
        } else if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if let Some((sp, st)) = star {
            star = Some((sp, st + 1));
            p = sp + 1;
            t = st + 1;
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&c| c == '*')
}

/// Tests names against a search text: part of a name, or a pattern.
pub struct Matcher(String, Option<Vec<char>>, Option<Mark>);

/// Something to look for in the notes of a file: "tag:holiday", or "rating:3" for 3 stars or more.
enum Mark { Tag(String), Rating(u8) }

impl Matcher {
    pub fn new(search: &str) -> Matcher {
        let low = search.trim().to_lowercase();
        let pattern = low.contains(['*', '?']).then(|| low.chars().collect());
        let mark = low.strip_prefix("tag:").map(|t| Mark::Tag(t.trim().into()))
            .or_else(|| low.strip_prefix("rating:").and_then(|r| r.trim().parse().ok()).map(Mark::Rating));
        Matcher(low, pattern, mark)
    }

    /// Whether only the name counts.
    pub fn by_name(&self) -> bool {
        self.2.is_none() && !self.0.is_empty()
    }

    /// Whether an item with this lower case name fits.
    pub fn item(&self, path: &Path, low: &str) -> bool {
        match &self.2 {
            None => self.test(low),
            Some(Mark::Tag(tag)) => crate::notes::Notes::read(path).tags.iter().any(|t| if tag.is_empty() { true } else { t.to_lowercase() == *tag }),
            Some(Mark::Rating(least)) => crate::notes::Notes::read(path).rating >= (*least).max(1),
        }
    }

    pub fn test(&self, low: &str) -> bool {
        match &self.1 {
            Some(pattern) => glob(pattern, &low.chars().collect::<Vec<_>>()),
            None => low.contains(&self.0),
        }
    }

    pub fn entry(&self, entry: &Entry) -> bool {
        self.item(&entry.path, &entry.low)
    }
}

/// What the filter settings let through. An age of 0 days or size of 0 means no limit.
#[derive(Default, Clone)]
pub struct Filter {
    pub kinds: Option<HashSet<String>>,
    pub search: String,
    pub days: i64,
    pub least: u64,
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn filter(entries: &Entries, limits: &Filter) -> Entries {
    let matcher = Matcher::new(&limits.search);
    let since = now() - limits.days * 86400;
    entries.iter().filter(|e| {
        limits.kinds.as_ref().is_none_or(|k| k.contains(e.kind))
            && (limits.days == 0 || e.mtime >= since)
            && (limits.least == 0 || (!e.is_dir && e.size >= limits.least))
            && matcher.entry(e)
    }).cloned().collect()
}

/// Whether a text file has `words` (lower case) in it. Skips binary and huge files.
fn contains(path: &Path, words: &[u8], cancelled: &dyn Fn() -> bool) -> bool {
    let Ok(mut file) = File::open(path) else { return false };
    if words.is_empty() || !file.metadata().is_ok_and(|m| m.is_file() && m.len() <= 50_000_000) {
        return false;
    }
    let mut buffer = vec![0; 1 << 18];
    let mut kept = 0;
    loop {
        let count = match file.read(&mut buffer[kept..]) {
            Ok(0) | Err(_) => return false,
            Ok(count) => count,
        };
        let end = kept + count;
        if cancelled() || buffer[kept..end.min(kept + 4096)].contains(&0) {
            return false;
        }
        buffer[kept..end].make_ascii_lowercase();
        let first = words[0];
        if buffer[..end].windows(words.len()).any(|w| w[0] == first && w == words) {
            return true;
        }
        let keep = (words.len() - 1).min(end); // A match can cross two reads.
        buffer.copy_within(end - keep..end, 0);
        kept = keep;
    }
}

/// Searches all subfolders, calling `found` with growing batches. True if the limit was reached.
pub fn find(folder: &Path, search: &str, hidden: bool, inside: bool, cancelled: &dyn Fn() -> bool,
            found: &dyn Fn(Entries)) -> bool {
    const LIMIT: usize = 20_000;
    let matcher = Matcher::new(search);
    let words = search.trim().to_ascii_lowercase().into_bytes();
    let (mut batch, mut count) = (Vec::new(), 0);
    let mut wait = Duration::from_millis(100);
    let mut due = Instant::now() + wait;
    let mut todo = VecDeque::from([(folder.to_path_buf(), String::new())]);
    while let Some((here, prefix)) = todo.pop_front() {
        for item in fs::read_dir(&here).into_iter().flatten().flatten() {
            if cancelled() {
                return false;
            }
            let raw = item.file_name();
            let name = raw.to_string_lossy();
            if !hidden && name.starts_with('.') {
                continue;
            }
            let Ok(kind) = item.file_type() else { continue };
            let hit = if inside {
                kind.is_file() && contains(&item.path(), &words, cancelled)
            } else {
                matcher.item(&item.path(), &name.to_lowercase())
            };
            if hit {
                if let Ok(info) = item.metadata() {
                    batch.push(Arc::new(Entry::from(item.path(), format!("{prefix}{name}"), info)));
                    count += 1;
                }
            }
            if kind.is_dir() {
                todo.push_back((item.path(), format!("{prefix}{name}/")));
            }
            if count >= LIMIT {
                found(batch);
                return true;
            }
            if !batch.is_empty() && Instant::now() > due {
                found(std::mem::take(&mut batch));
                wait *= 2;
                due = Instant::now() + wait;
            }
        }
    }
    found(batch);
    false
}

pub fn format_size(size: u64) -> String {
    const UNITS: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let (mut value, mut order) = (size as f64, 0usize);
    loop {
        let digits = order.saturating_sub(1);
        let text = format!("{value:.digits$}");
        if order == 5 || text.parse::<f64>().unwrap_or(0.0) < 1000.0 {
            return format!("{text} {}", UNITS[order]);
        }
        value /= 1000.0;
        order += 1;
    }
}

/// 1234567 as 1,234,567.
pub fn commas(number: u64) -> String {
    let digits = number.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out
}

pub fn plural(count: usize) -> String {
    format!("{} item{}", commas(count as u64), if count == 1 { "" } else { "s" })
}

pub fn format_time(stamp: i64) -> String {
    if stamp == 0 {
        return String::new();
    }
    let (Ok(when), Ok(today)) = (glib::DateTime::from_unix_local(stamp), glib::DateTime::now_local()) else {
        return String::new();
    };
    let yesterday = today.add_days(-1).unwrap_or_else(|_| today.clone());
    let style = if when.ymd() == today.ymd() {
        "Today %H:%M"
    } else if when.ymd() == yesterday.ymd() {
        "Yesterday %H:%M"
    } else {
        "%d %b %Y %H:%M"
    };
    when.format(style).map(|s| s.to_string()).unwrap_or_default()
}

/// Home and the user's own folders, as (name, icon, path).
pub fn system_folders() -> Vec<(String, &'static str, PathBuf)> {
    use glib::UserDirectory as D;
    let home = glib::home_dir();
    let mut out = vec![("Home".to_string(), "home", home.clone())];
    for (dir, name, icon) in [(D::Desktop, "Desktop", "desktop"), (D::Documents, "Documents", "documents"),
                              (D::Downloads, "Downloads", "import"), (D::Videos, "Videos", "file_movie"),
                              (D::Pictures, "Pictures", "file_image"), (D::Music, "Music", "file_sound")] {
        let path = glib::user_special_dir(dir).unwrap_or_else(|| home.join(name));
        if path != home && path.is_dir() {
            out.push((name.into(), icon, path));
        }
    }
    out.push(("Recent Files".into(), "sorttime", RECENT.into()));
    out.push(("Starred".into(), "solo_on", STARRED.into()));
    out.push(("Network".into(), "network_drive", NETWORK.into()));
    out.push(("Trash".into(), "trash", TRASH.into()));
    out
}

pub struct Usage {
    pub share: f64,
    pub free: u64,
    pub total: u64,
}

/// How full the drive that holds `folder` is.
pub fn usage(folder: &Path) -> Option<Usage> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(folder.as_os_str().as_bytes()).ok()?;
    // SAFETY: `disk` is plain data that the call fills in, and `path` is a valid C string.
    let disk = unsafe {
        let mut disk: libc::statvfs = std::mem::zeroed();
        (libc::statvfs(path.as_ptr(), &mut disk) == 0).then_some(disk)?
    };
    if disk.f_blocks == 0 {
        return None;
    }
    let room = (disk.f_blocks - disk.f_bfree + disk.f_bavail).max(1);
    Some(Usage {
        share: 1.0 - disk.f_bavail as f64 / room as f64, free: disk.f_bavail * disk.f_frsize,
        total: disk.f_blocks * disk.f_frsize,
    })
}

pub fn expand(text: &str) -> PathBuf {
    match text.strip_prefix('~') {
        Some("") => glib::home_dir(),
        Some(rest) if rest.starts_with('/') => glib::home_dir().join(rest.trim_start_matches('/')),
        _ => PathBuf::from(text),
    }
}

/// Makes a path absolute and removes "." and "..", without following links.
pub fn absolute(folder: &Path, path: &Path) -> PathBuf {
    use std::path::Component as C;
    let mut out = PathBuf::from("/");
    for part in folder.join(path).components() {
        match part {
            C::ParentDir => { out.pop(); }
            C::Normal(name) => out.push(name),
            _ => {}
        }
    }
    out
}

/// Folders that complete a typed path, for suggestions.
pub fn suggestions(text: &str, folder: &Path) -> Vec<String> {
    let full = folder.join(expand(text));
    let (here, start) = if text.ends_with('/') || text.is_empty() {
        (full.as_path(), String::new())
    } else {
        (parent(&full), base(&full).to_string_lossy().to_lowercase())
    };
    let shown = text.rfind('/').map_or("", |at| &text[..=at]);
    let mut names: Vec<String> = fs::read_dir(here).into_iter().flatten().flatten()
        .filter_map(|i| i.file_name().into_string().ok().filter(|_| i.path().is_dir()))
        .filter(|n| n.to_lowercase().starts_with(&start) && (start.starts_with('.') || !n.starts_with('.')))
        .collect();
    names.sort_by(|a, b| natural(&a.to_lowercase(), &b.to_lowercase()));
    names.truncate(50);
    names.into_iter().map(|n| format!("{shown}{n}/")).collect()
}

/// How a batch rename makes new names. The pattern can use {name}, {n}, {n:03}, {date}, {folder} and `tags`.
#[derive(Default)]
pub struct Renaming {
    pub find: String,
    /// Finds this instead of plain text. The replacement can use $1 for the first group.
    pub regex: Option<regex_lite::Regex>,
    pub replace: String,
    pub pattern: String,
    /// "" keeps letters, "low", "up" and "title" change them.
    pub case: &'static str,
    /// Words from inside files, such as artist and title.
    pub tags: std::collections::HashMap<PathBuf, Vec<(&'static str, String)>>,
}

fn recase(text: &str, case: &str) -> String {
    match case {
        "low" => text.to_lowercase(),
        "up" => text.to_uppercase(),
        "title" => {
            let mut start = true;
            text.chars().flat_map(|c| {
                let out: Vec<char> = if start { c.to_uppercase().collect() } else { c.to_lowercase().collect() };
                start = !c.is_alphanumeric() && c != '\'';
                out
            }).collect()
        }
        _ => text.into(),
    }
}

pub fn batch_names(paths: &[PathBuf], how: &Renaming) -> Vec<(PathBuf, std::ffi::OsString)> {
    let (find, replace, pattern) = (how.find.as_str(), how.replace.as_str(), how.pattern.as_str());
    paths.iter().enumerate().map(|(i, path)| {
        let name = base(path);
        let (stem, ext) = if crate::ops::is_tree(path) { (name.clone(), Default::default()) } else { split_name(&name) };
        let mut stem = stem.to_string_lossy().into_owned();
        if let Some(regex) = &how.regex {
            stem = regex.replace_all(&stem, replace).into_owned();
        } else if !find.is_empty() {
            stem = stem.replace(find, replace);
        }
        let mut out = String::new();
        let mut rest = pattern;
        while let Some(at) = rest.find('{') {
            out.push_str(&rest[..at]);
            rest = &rest[at..];
            let end = rest.find('}').unwrap_or(0);
            let word = rest.get(1..end).unwrap_or("");
            let width = word.strip_prefix("n:").and_then(|w| w.parse::<usize>().ok());
            if word == "name" {
                out.push_str(&stem);
            } else if word == "folder" {
                out.push_str(&base(parent(path)).to_string_lossy());
            } else if word == "date" {
                let time = fs::metadata(path).map_or(0, |m| m.mtime());
                let day = glib::DateTime::from_unix_local(time).and_then(|t| t.format("%Y-%m-%d"));
                out.push_str(&day.unwrap_or_default());
            } else if ["artist", "title", "album", "track", "year", "taken"].contains(&word) {
                let tag = how.tags.get(path).and_then(|t| t.iter().find(|t| t.0 == word));
                out.push_str(&tag.map_or(String::new(), |t| t.1.replace('/', "-")));
            } else if word == "n" || width.is_some() {
                out.push_str(&format!("{:01$}", i + 1, width.unwrap_or(0).min(20)));
            } else {
                out.push('{');
                rest = &rest[1..];
                continue;
            }
            rest = &rest[end + 1..];
        }
        out.push_str(rest);
        let mut full = std::ffi::OsString::from(recase(&out, how.case));
        full.push(OsStr::new(&ext));
        (path.clone(), full)
    }).collect()
}

/// The names of a user and a group, or their numbers. Only for the main thread.
pub fn names(uid: u32, gid: u32) -> (String, String) {
    thread_local! {
        static KNOWN: std::cell::RefCell<std::collections::HashMap<(u32, u32), (String, String)>> = std::cell::RefCell::default();
    }
    KNOWN.with_borrow_mut(|k| k.entry((uid, gid)).or_insert_with(|| look_up(uid, gid)).clone())
}

/// The groups that this user may give files to.
pub fn my_groups() -> Vec<u32> {
    let mut out = vec![0; 256];
    // SAFETY: the list has as much room as the call is told.
    let n = unsafe { libc::getgroups(out.len() as i32, out.as_mut_ptr()) };
    out.truncate(n.max(0) as usize);
    // SAFETY: getegid cannot fail.
    out.push(unsafe { libc::getegid() });
    out.sort_unstable();
    out.dedup();
    out
}

fn look_up(uid: u32, gid: u32) -> (String, String) {
    // SAFETY: the results are read at once, before another call could replace them.
    unsafe {
        let name = |raw: *const libc::c_char| std::ffi::CStr::from_ptr(raw).to_string_lossy().into_owned();
        let user = libc::getpwuid(uid);
        let user = if user.is_null() { uid.to_string() } else { name((*user).pw_name) };
        let group = libc::getgrgid(gid);
        (user, if group.is_null() { gid.to_string() } else { name((*group).gr_name) })
    }
}

/// Permission bits in the style of ls, such as drwxr-xr-x.
pub fn mode_text(mode: u32) -> String {
    let first = match mode & libc::S_IFMT {
        libc::S_IFDIR => 'd', libc::S_IFLNK => 'l', libc::S_IFIFO => 'p', libc::S_IFSOCK => 's',
        libc::S_IFBLK => 'b', libc::S_IFCHR => 'c', _ => '-',
    };
    let bits = (0..9).map(|i| if mode & (0o400 >> i) != 0 { ['r', 'w', 'x'][i % 3] } else { '-' });
    std::iter::once(first).chain(bits).collect()
}

/// The numbers of all users in /etc/passwd or groups in /etc/group.
pub fn all_ids(file: &str) -> Vec<u32> {
    let text = fs::read_to_string(file).unwrap_or_default();
    text.lines().filter_map(|l| l.split(':').nth(2)?.parse().ok()).collect()
}
