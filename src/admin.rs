// SPDX-License-Identifier: GPL-3.0-or-later
//! Changes files with the rights of an administrator, without giving those rights to the window.
//!
//! `pkexec voxel --admin` asks for the password and starts a helper without a window. It takes requests as lines of
//! JSON from its input and ends when that closes. It never starts programs.
use crate::jobs::{self, Choice, Fail, Job, Progress, Step, Work};
use crate::model::{self, Entry};
use crate::ops::{self, problem};
use crate::trash::{self, Item};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::ffi::{CString, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, Weak};
use std::time::Duration;

/// Bytes as text with one character for each, because names of files need not be valid text.
pub mod raw {
    use super::*;
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(it: &(impl AsRef<std::ffi::OsStr> + ?Sized), s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&it.as_ref().as_bytes().iter().map(|&b| char::from(b)).collect::<String>())
    }

    pub fn deserialize<'d, T: From<OsString>, D: Deserializer<'d>>(d: D) -> Result<T, D::Error> {
        let bytes: Result<Vec<u8>, _> = String::deserialize(d)?.chars().map(|c| u8::try_from(u32::from(c))).collect();
        Ok(OsString::from_vec(bytes.map_err(serde::de::Error::custom)?).into())
    }
}

/// A path that can be sent.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct P(#[serde(with = "raw")] pub PathBuf);

pub fn wrap(paths: impl IntoIterator<Item = PathBuf>) -> Vec<P> {
    paths.into_iter().map(P).collect()
}

pub fn plain(paths: Vec<P>) -> Vec<PathBuf> {
    paths.into_iter().map(|p| p.0).collect()
}

/// A long file operation.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Task {
    /// What, where to, whether to move, to compare the copies, and to go on after a break.
    Transfer(Vec<P>, P, bool, bool, bool),
    Gather(Vec<P>, P),
    Links(Vec<P>, P),
    Trash(Vec<P>),
    Delete(Vec<P>),
    Restore(Vec<Item>),
    DeleteItems(Vec<Item>),
    Undo(Vec<Step>),
    Access(P, u32, u32),
    Split(P, u64),
    Join(P),
    Extract(P, P, String),
    Compress(Vec<P>, P, String),
}

impl Task {
    pub fn work(self) -> Work {
        match self {
            Task::Transfer(paths, to, moving, verify, resume) => jobs::transfer_with(plain(paths), to.0, moving, verify, resume),
            Task::Gather(paths, to) => jobs::gather(plain(paths), to.0),
            Task::Links(paths, to) => jobs::links(plain(paths), to.0),
            Task::Trash(paths) => jobs::to_trash(plain(paths)),
            Task::Delete(paths) => jobs::delete_forever(plain(paths)),
            Task::Restore(items) => jobs::restore(items),
            Task::DeleteItems(items) => jobs::delete_items(items),
            Task::Undo(steps) => jobs::undo(steps),
            Task::Access(path, files, folders) => jobs::set_access(path.0, files, folders),
            Task::Split(path, size) => jobs::split(path.0, size),
            Task::Join(path) => jobs::join(path.0),
            Task::Extract(path, to, password) => crate::archives::extract(path.0, to.0, password),
            Task::Compress(paths, to, password) => crate::archives::compress(plain(paths), to.0, password),
        }
    }
}

/// What a file was like when it was read, to notice changes by others.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Stamp(u64, u64, i64, i64);

impl Stamp {
    fn of(info: &fs::Metadata) -> Stamp {
        Stamp(info.ino(), info.len(), info.mtime(), info.mtime_nsec())
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Info { pub mode: u32, pub uid: u32, pub gid: u32, pub mtime: i64, pub atime: i64, pub folder: bool, pub file: bool }

/// An entry of a list, as it is sent.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub struct Row(P, String, bool, bool, u64, [i64; 3], [u32; 3], u16);

impl Row {
    fn new(e: &Entry) -> Row {
        Row(P(e.path.clone()), e.name.clone(), e.is_dir, e.is_link, e.size, [e.mtime, e.atime, e.born], [e.mode, e.uid, e.gid], e.level)
    }

    fn entry(self) -> Arc<Entry> {
        let Row(path, name, is_dir, is_link, size, [mtime, atime, born], [mode, uid, gid], level) = self;
        let mut e = Entry::remote(path.0, name);
        e.set_facts(is_dir, is_link);
        (e.size, e.mtime, e.atime, e.born, e.mode, e.uid, e.gid, e.level) = (size, mtime, atime, born, mode, uid, gid, level);
        Arc::new(e)
    }
}

pub fn entries(rows: Vec<Row>) -> model::Entries {
    rows.into_iter().map(Row::entry).collect()
}

/// Something that takes no long time.
#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Op {
    Scan { folder: P, depth: u32, hidden: bool, expanded: Vec<P> },
    Find { folder: P, search: String, hidden: bool, inside: bool },
    Trashed,
    Info(P),
    Size(Vec<P>),
    NewFolder(P, String),
    NewFolders(P),
    /// A new file in a folder, with a name and content.
    New(P, P, P),
    Rename(P, P),
    RenameMany(Vec<(P, P)>),
    Mode(P, u32),
    Owner(P, Option<u32>, Option<u32>),
    Read(P),
    /// New content for a file that was read before.
    Save(P, String, Stamp),
}

#[derive(Serialize, Deserialize, Clone, Debug)]
pub enum Answer {
    Done,
    Rows(Vec<Row>, bool),
    Trashed(Vec<Row>, Vec<Item>),
    Info(Info),
    Size(u64, u64, u64),
    Path(P),
    Moves(Vec<(P, P)>),
    Text(String, Stamp),
    Problem(String),
    Progress(u64, u64, String),
    Ask(P, P),
    Finished { steps: Vec<Step>, made: Vec<P>, errors: Vec<String>, cancelled: bool, broken: bool },
}

/// The largest text file that the editor opens.
const LIMIT: u64 = 4 << 20;

fn read(path: &Path) -> io::Result<Answer> {
    let info = fs::metadata(path)?;
    if !info.is_file() { return Err(problem("This is not a regular file")) }
    if info.len() > LIMIT { return Err(problem("This file is too large for the text editor")) }
    let mut data = vec![];
    File::open(path)?.take(LIMIT + 1).read_to_end(&mut data)?;
    if data.contains(&0) { return Err(problem("This is not a text file")) }
    let text = String::from_utf8(data).map_err(|_| problem("This is not a text file"))?;
    Ok(Answer::Text(text, Stamp::of(&info)))
}

/// Writes a changed file so that a crash leaves the old or the new content, but nothing in between.
fn save(path: &Path, text: &str, stamp: &Stamp) -> io::Result<Answer> {
    let path = fs::canonicalize(path)?;
    let info = fs::metadata(&path)?;
    if Stamp::of(&info) != *stamp { return Err(problem("Another program changed this file in the meantime. Nothing was saved.")) }
    let name = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: both are valid C strings, and no buffer is given.
    let rules = unsafe { libc::getxattr(name.as_ptr(), c"system.posix_acl_access".as_ptr(), std::ptr::null_mut(), 0) } > 0;
    if info.nlink() > 1 || rules {
        // A new file would lose the other names of this one, or its special access rules.
        let mut file = OpenOptions::new().write(true).truncate(true).open(&path)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
    } else {
        let temp = ops::free_name(ops::parent(&path), format!(".saving-{}", std::process::id()).as_ref());
        let mut file = OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temp)?;
        let mut fill = || -> io::Result<()> {
            file.write_all(text.as_bytes())?;
            jobs::copy_attributes(&File::open(&path)?, &file);
            std::os::unix::fs::fchown(&file, Some(info.uid()), Some(info.gid()))?;
            file.set_permissions(info.permissions())?;
            file.sync_all()?;
            fs::rename(&temp, &path)
        };
        if let Err(err) = fill() {
            let _ = fs::remove_file(&temp);
            return Err(err);
        }
    }
    Ok(Answer::Text(String::new(), Stamp::of(&fs::metadata(&path)?)))
}

impl Op {
    pub fn run(self, stop: &AtomicBool) -> io::Result<Answer> {
        let stopped = || stop.load(Relaxed);
        let rows = |e: &model::Entries| e.iter().map(|e| Row::new(e)).collect::<Vec<_>>();
        Ok(match self {
            Op::Scan { folder, depth, hidden, expanded } => {
                let open: HashSet<_> = plain(expanded).into_iter().collect();
                let all = if depth == 0 && !open.is_empty() { model::scan_tree(&folder.0, hidden, &open, &stopped)? } else { model::scan(&folder.0, depth, hidden, &stopped)? };
                Answer::Rows(rows(&all), false)
            }
            Op::Find { folder, search, hidden, inside } => {
                let all = std::cell::RefCell::new(vec![]);
                let full = model::find(&folder.0, &search, hidden, inside, &stopped, &|batch| all.borrow_mut().extend(batch));
                Answer::Rows(rows(&all.into_inner()), full)
            }
            Op::Trashed => {
                let (all, items) = trash::list();
                Answer::Trashed(rows(&all), items)
            }
            Op::Info(path) => {
                let i = fs::metadata(&path.0).or_else(|_| fs::symlink_metadata(&path.0))?;
                Answer::Info(Info { mode: i.mode(), uid: i.uid(), gid: i.gid(), mtime: i.mtime(), atime: i.atime(), folder: i.is_dir(), file: i.is_file() })
            }
            Op::Size(paths) => {
                let (a, b, c) = plain(paths).iter().map(|p| jobs::tree_size(p, stop)).fold((0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2));
                Answer::Size(a, b, c)
            }
            Op::NewFolder(folder, name) => Answer::Path(P(ops::new_folder(&folder.0, &name)?)),
            Op::NewFolders(path) => { fs::create_dir_all(&path.0)?; Answer::Path(path) }
            Op::New(folder, name, data) => Answer::Path(P(ops::save_new(&folder.0, name.0.as_os_str(), data.0.as_os_str().as_bytes())?)),
            Op::Rename(path, name) => Answer::Path(P(ops::rename(&path.0, name.0.as_os_str())?)),
            Op::RenameMany(pairs) => {
                let pairs: Vec<_> = pairs.into_iter().map(|(p, n)| (p.0, n.0.into_os_string())).collect();
                Answer::Moves(ops::rename_many(&pairs)?.into_iter().map(|(a, b)| (P(a), P(b))).collect())
            }
            Op::Mode(path, mode) => { fs::set_permissions(&path.0, fs::Permissions::from_mode(mode & 0o7777))?; Answer::Done }
            Op::Owner(path, user, group) => { std::os::unix::fs::chown(&path.0, user, group)?; Answer::Done }
            Op::Read(path) => read(&path.0)?,
            Op::Save(path, text, stamp) => save(&path.0, &text, &stamp)?,
        })
    }
}

#[derive(Serialize, Deserialize, Debug)]
enum Ask {
    Op(Op),
    Task(Task),
    Choice(Choice, bool),
    /// Whether to stop, and whether to pause.
    Control(bool, bool),
}

fn hold<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// --- The helper -----------------------------------------------------------

fn hello() -> String {
    format!("voxel-admin {}", env!("CARGO_PKG_VERSION"))
}

fn reply(id: u64, answer: &Answer) {
    let Ok(mut line) = serde_json::to_vec(&(id, answer)) else { return };
    line.push(b'\n');
    let mut out = io::stdout().lock();
    let _ = out.write_all(&line).and_then(|()| out.flush());
}

type Running = Mutex<HashMap<u64, (Arc<Progress>, mpsc::Sender<(Choice, bool)>)>>;

fn serve_task(id: u64, task: Task, progress: Arc<Progress>, choice: mpsc::Receiver<(Choice, bool)>) -> Answer {
    let mut job = Job { progress: progress.clone(), ..Default::default() };
    job.ask = Some(Box::new(move |a, b| {
        reply(id, &Answer::Ask(P(a.into()), P(b.into())));
        choice.recv().unwrap_or((Choice::Cancel, true))
    }));
    let over = AtomicBool::new(false);
    std::thread::scope(|s| {
        let ticker = s.spawn(|| while !over.load(Relaxed) {
            let now = hold(&progress.current).clone();
            reply(id, &Answer::Progress(progress.done.load(Relaxed), progress.total.load(Relaxed), now));
            std::thread::park_timeout(Duration::from_millis(100));
        });
        job.run(task.work());
        over.store(true, Relaxed);
        ticker.thread().unpark();
    });
    let Job { steps, made, errors, cancelled, broken, .. } = job;
    Answer::Finished { steps, made: wrap(made), errors, cancelled, broken }
}

/// Serves requests until the window that asked goes away.
pub fn serve() {
    // SAFETY: only changes which rights new files get.
    unsafe { libc::umask(0o022) };
    println!("{}", hello());
    let running: Running = Mutex::default();
    std::thread::scope(|s| {
        let running = &running;
        for line in io::stdin().lock().lines() {
            let Some((id, ask)) = line.ok().and_then(|l| serde_json::from_str::<(u64, Ask)>(&l).ok()) else { break };
            match ask {
                Ask::Control(stop, pause) => if let Some((p, _)) = hold(running).get(&id) {
                    p.stop.store(stop, Relaxed);
                    p.pause.store(pause, Relaxed);
                },
                Ask::Choice(what, all) => if let Some((_, to)) = hold(running).get(&id) { let _ = to.send((what, all)); },
                ask => {
                    let progress = Arc::new(Progress::default());
                    let (choose, choice) = mpsc::channel();
                    hold(running).insert(id, (progress.clone(), choose));
                    s.spawn(move || {
                        let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match ask {
                            Ask::Op(op) => op.run(&progress.stop).unwrap_or_else(|err| Answer::Problem(jobs::reason(&err))),
                            Ask::Task(task) => serve_task(id, task, progress, choice),
                            _ => Answer::Done,
                        }));
                        hold(running).remove(&id);
                        reply(id, &answer.unwrap_or_else(|_| Answer::Problem("Something went wrong in the helper".into())));
                    });
                }
            }
        }
        // The window is gone, so nothing may go on without it. Jobs clean up what they had begun.
        for (_, (p, _)) in hold(running).drain() { p.stop.store(true, Relaxed) }
    });
}

// --- The window's side ----------------------------------------------------

type Waiting = Arc<Mutex<Option<HashMap<u64, mpsc::Sender<Answer>>>>>;

/// The connection to the helper, which ends when nothing uses this any more.
pub struct Admin { out: Mutex<ChildStdin>, waiting: Waiting, next: AtomicU64 }

static NOW: Mutex<Weak<Admin>> = Mutex::new(Weak::new());

/// The helper that runs already, if any.
pub fn current() -> Option<Arc<Admin>> {
    let now = hold(&NOW).upgrade();
    now.filter(|a| hold(&a.waiting).is_some())
}

/// Asks for the password and starts the helper. This waits for the user, so it must not run in the main thread.
pub fn start() -> io::Result<Arc<Admin>> {
    let mut command = Command::new("pkexec");
    command.arg("--disable-internal-agent").arg(std::env::current_exe()?).arg("--admin");
    start_with(command)
}

pub fn start_with(mut command: Command) -> io::Result<Arc<Admin>> {
    let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().map_err(|err| match err.kind() {
        io::ErrorKind::NotFound => problem("The program “pkexec” is not installed"),
        _ => err,
    })?;
    let (Some(out), Some(input)) = (child.stdin.take(), child.stdout.take()) else { return Err(problem("The helper did not start")) };
    let mut input = BufReader::new(input);
    let mut line = String::new();
    input.read_line(&mut line)?;
    if line.trim_end() != hello() {
        drop(out);
        return Err(problem(match child.wait()?.code() {
            Some(126) => "The password was not given",
            Some(127) => "The system did not allow it",
            _ => "The helper did not start",
        }));
    }
    let waiting: Waiting = Arc::new(Mutex::new(Some(HashMap::new())));
    let known = waiting.clone();
    std::thread::spawn(move || {
        for line in input.lines() {
            let Some((id, answer)) = line.ok().and_then(|l| serde_json::from_str::<(u64, Answer)>(&l).ok()) else { break };
            if let Some(to) = hold(&known).as_ref().and_then(|w| w.get(&id)) { let _ = to.send(answer); }
        }
        hold(&known).take(); // Everybody who still waits gets an error.
        let _ = child.wait();
    });
    let admin = Arc::new(Admin { out: Mutex::new(out), waiting, next: AtomicU64::new(1) });
    *hold(&NOW) = Arc::downgrade(&admin);
    Ok(admin)
}

fn gone() -> io::Error {
    problem("The administrator access has ended. Open the folder as administrator again.")
}

impl Admin {
    fn send(&self, id: u64, ask: &Ask) -> io::Result<()> {
        let mut line = serde_json::to_vec(&(id, ask))?;
        line.push(b'\n');
        let mut out = hold(&self.out);
        out.write_all(&line).and_then(|()| out.flush()).map_err(|_| gone())
    }

    fn begin(&self, ask: &Ask) -> io::Result<(u64, mpsc::Receiver<Answer>)> {
        let id = self.next.fetch_add(1, Relaxed);
        let (to, from) = mpsc::channel();
        hold(&self.waiting).as_mut().ok_or_else(gone)?.insert(id, to);
        self.send(id, ask)?;
        Ok((id, from))
    }

    fn end(&self, id: u64) {
        if let Some(w) = hold(&self.waiting).as_mut() { w.remove(&id); }
    }

    /// Runs something short, and gives up when `stop` says so.
    pub fn run(&self, op: Op, stop: &dyn Fn() -> bool) -> io::Result<Answer> {
        let (id, from) = self.begin(&Ask::Op(op))?;
        let answer = loop {
            match from.recv_timeout(Duration::from_millis(50)) {
                Ok(Answer::Problem(text)) => break Err(problem(text)),
                Ok(answer) => break Ok(answer),
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err(gone()),
                Err(_) if stop() => {
                    let _ = self.send(id, &Ask::Control(true, false));
                    break Err(problem("Cancelled"));
                }
                Err(_) => {}
            }
        };
        self.end(id);
        answer
    }

    /// Work that the helper does, while the job here shows its progress and asks its questions.
    pub fn work(self: &Arc<Self>, task: Task) -> Work {
        let me = self.clone();
        Box::new(move |job| {
            let (id, from) = me.begin(&Ask::Task(task))?;
            let mut told = (false, false);
            let result = loop {
                let now = (job.progress.stop.load(Relaxed), job.progress.pause.load(Relaxed));
                if now != told {
                    told = now;
                    if let Err(err) = me.send(id, &Ask::Control(now.0, now.1)) { break Err(err.into()) }
                }
                match from.recv_timeout(Duration::from_millis(50)) {
                    Ok(Answer::Progress(done, total, name)) => {
                        job.progress.done.store(done, Relaxed);
                        job.progress.total.store(total, Relaxed);
                        *hold(&job.progress.current) = name;
                    }
                    Ok(Answer::Ask(a, b)) => {
                        let (choice, all) = job.ask.as_ref().map_or((Choice::Keep, false), |ask| ask(&a.0, &b.0));
                        if let Err(err) = me.send(id, &Ask::Choice(choice, all)) { break Err(err.into()) }
                    }
                    Ok(Answer::Finished { steps, made, errors, cancelled, broken }) => {
                        job.broken |= broken;
                        job.steps.extend(steps);
                        job.made = plain(made);
                        job.errors.extend(errors);
                        break if cancelled { Err(Fail::Cancelled) } else { Ok(()) };
                    }
                    Ok(Answer::Problem(text)) => break Err(problem(text).into()),
                    Ok(_) | Err(mpsc::RecvTimeoutError::Timeout) => {}
                    Err(mpsc::RecvTimeoutError::Disconnected) => break Err(gone().into()),
                }
            };
            me.end(id);
            result
        })
    }
}
