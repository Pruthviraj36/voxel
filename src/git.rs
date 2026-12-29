// SPDX-License-Identifier: GPL-3.0-or-later
//! What Git says about the files of a folder.
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Mutex;

#[derive(Debug, Default, PartialEq)]
pub struct Status {
    pub root: PathBuf,
    /// The branch, and how far it is from the one on the server.
    pub branch: String,
    /// M modified, A added, R renamed, D deleted, U conflict and ? new. Folders have the most important one inside.
    files: HashMap<PathBuf, char>,
    /// New folders, of which Git does not list the content.
    fresh: HashSet<PathBuf>,
}

fn rank(status: char) -> u8 {
    match status { 'U' => 4, 'M' | 'R' | 'D' => 3, 'A' => 2, _ => 1 }
}

pub fn word(status: char) -> &'static str {
    match status { 'M' => "Modified", 'A' => "Added", 'R' => "Renamed", 'D' => "Deleted", 'U' => "Conflict", _ => "Untracked" }
}

impl Status {
    pub fn get(&self, path: &Path) -> Option<char> {
        self.files.get(path).copied().or_else(|| (!self.fresh.is_empty() && path.ancestors().any(|p| self.fresh.contains(p))).then_some('?'))
    }

    /// Reads the output of `git status --porcelain=v1 -z --branch`.
    pub fn parse(root: &Path, text: &[u8]) -> Status {
        use std::os::unix::ffi::OsStrExt;
        let mut out = Status { root: root.into(), ..Status::default() };
        let mut parts = text.split(|b| *b == 0);
        while let Some(part) = parts.next() {
            if let Some(head) = part.strip_prefix(b"## ") {
                let head = String::from_utf8_lossy(head);
                let head = head.strip_prefix("No commits yet on ").unwrap_or(&head);
                let (names, far) = head.split_once(" [").unwrap_or((head, ""));
                out.branch = if names.starts_with("HEAD (") { "detached".into() } else { names.split("...").next().unwrap_or("").into() };
                for step in far.trim_end_matches(']').split(", ") {
                    if let Some(n) = step.strip_prefix("ahead ") { out.branch += &format!(" ↑{n}") }
                    if let Some(n) = step.strip_prefix("behind ") { out.branch += &format!(" ↓{n}") }
                }
                continue;
            }
            if part.len() < 4 { continue }
            let (x, y) = (part[0], part[1]);
            if x == b'R' || x == b'C' { parts.next(); } // The old name follows.
            let status = match (x, y) {
                (b'?', _) => '?',
                (b'!', _) => continue,
                (b'U', _) | (_, b'U') | (b'A', b'A') | (b'D', b'D') => 'U',
                (_, b'D') | (b'D', _) => 'D',
                (b'A', _) | (_, b'A') => 'A',
                (b'R', _) | (b'C', _) => 'R',
                _ => 'M',
            };
            let name = &part[3..];
            let path = root.join(std::ffi::OsStr::from_bytes(name.strip_suffix(b"/").unwrap_or(name)));
            if status == '?' && name.ends_with(b"/") { out.fresh.insert(path.clone()); }
            for up in path.ancestors().skip(1).take_while(|p| p.starts_with(root) && *p != root) {
                let inside = if rank(status) == 3 { 'M' } else { status };
                let old = out.files.entry(up.into()).or_insert(inside);
                if rank(inside) > rank(*old) { *old = inside }
            }
            out.files.insert(path, status);
        }
        out
    }
}

/// The top folder of the repository that a folder is in.
pub fn root(folder: &Path) -> Option<PathBuf> {
    // Network folders would make every step slow.
    if folder.starts_with("/run/user") || folder.iter().any(|p| p == ".git") { return None }
    folder.ancestors().find(|p| p.join(".git").symlink_metadata().is_ok()).map(Path::to_path_buf)
}

/// Settings that keep a repository from running programs, because just looking at a downloaded folder must be safe.
fn git(folder: &Path, extra: &[(String, String)]) -> Command {
    let mut c = Command::new("git");
    c.current_dir(folder).stdin(Stdio::null()).stderr(Stdio::null());
    for name in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE", "GIT_CONFIG_PARAMETERS"] { c.env_remove(name); }
    c.env("GIT_OPTIONAL_LOCKS", "0").env("GIT_NO_LAZY_FETCH", "1").env("GIT_TERMINAL_PROMPT", "0");
    let fixed = [("core.fsmonitor", "false"), ("core.hooksPath", "/dev/null"), ("safe.bareRepository", "explicit")];
    let all: Vec<(&str, &str)> = fixed.into_iter().chain(extra.iter().map(|(k, v)| (k.as_str(), v.as_str()))).collect();
    for (i, (key, value)) in all.iter().enumerate() {
        c.env(format!("GIT_CONFIG_KEY_{i}"), key).env(format!("GIT_CONFIG_VALUE_{i}"), value);
    }
    c.env("GIT_CONFIG_COUNT", all.len().to_string());
    c
}

/// Turns off filter programs that the repository itself brings. Those of the user, such as Git LFS, stay.
fn filters(folder: &Path) -> Option<Vec<(String, String)>> {
    let out = git(folder, &[]).args(["config", "--show-scope", "--includes", "--null", "--name-only", "--get-regexp", r"^filter\."]).output().ok()?;
    let text = String::from_utf8(out.stdout).ok()?;
    let mut parts = text.split('\0');
    let mut off = vec![];
    while let (Some(scope), Some(key)) = (parts.next(), parts.next()) {
        if scope == "local" || scope == "worktree" {
            off.push((key.to_string(), if key.ends_with(".required") { "false".into() } else { String::new() }));
        }
    }
    Some(off)
}

/// Asks Git about a folder. Only one question runs at a time, and outdated ones are skipped.
pub fn read(folder: &Path, outdated: impl Fn() -> bool) -> Option<Status> {
    static ONE: Mutex<()> = Mutex::new(());
    let root = root(folder)?;
    let _one = ONE.lock().unwrap_or_else(|e| e.into_inner());
    if outdated() { return None }
    let off = filters(folder)?;
    let out = git(folder, &off).args(["status", "--porcelain=v1", "-z", "--branch", "--ignore-submodules=dirty", "--", "."]).output().ok()?;
    out.status.success().then(|| Status::parse(&root, &out.stdout))
}
