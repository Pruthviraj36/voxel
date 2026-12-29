// SPDX-License-Identifier: GPL-3.0-or-later
//! The folder tree in the sidebar.
use crate::model::natural;
use crate::theme::*;
use crate::view::{accept_files, drop_action, drop_final, dropped_paths};
use crate::widgets::{background, canvas, size, Side};
use gtk::cairo::Context;
use gtk::gio::{self, prelude::*};
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

const GO: Propagation = Propagation::Proceed;
const STOP: Propagation = Propagation::Stop;
const HEAD: f64 = 30.0;
const ROW: f64 = 24.0;
/// A widget cannot be higher than about 32,000 pixels.
const MOST: usize = 1200;

/// A folder below another, and whether it has folders itself.
#[derive(Clone, Debug, PartialEq)]
pub struct Child { pub name: String, pub path: PathBuf, pub more: bool }

#[derive(Clone, Debug, PartialEq)]
pub struct Row { pub path: PathBuf, pub name: String, pub level: u32, pub more: bool, icon: &'static str }

/// The folders in a folder. Looking whether they have more inside is skipped on network folders.
pub fn children(folder: &Path, hidden: bool) -> Vec<Child> {
    let slow = folder.starts_with("/run/user");
    let is_dir = |i: &std::fs::DirEntry| i.file_type().is_ok_and(|t| t.is_dir());
    let shown = |i: &std::fs::DirEntry| hidden || !std::os::unix::ffi::OsStrExt::as_bytes(i.file_name().as_os_str()).starts_with(b".");
    let mut out: Vec<Child> = std::fs::read_dir(folder).into_iter().flatten().flatten().filter(|i| is_dir(i) && shown(i)).map(|i| {
        let path = i.path();
        let more = slow || std::fs::read_dir(&path).is_ok_and(|mut all| all.any(|i| i.is_ok_and(|i| is_dir(&i) && shown(&i))));
        Child { name: i.file_name().to_string_lossy().into_owned(), path, more }
    }).collect();
    out.sort_by(|a, b| natural(&a.name.to_lowercase(), &b.name.to_lowercase()));
    out
}

pub struct Tree {
    pub area: gtk::DrawingArea,
    pub rows: RefCell<Vec<Row>>,
    pub opened: Cell<bool>,
    known: RefCell<HashMap<PathBuf, Vec<Child>>>,
    open: RefCell<HashSet<PathBuf>>,
    watches: RefCell<HashMap<PathBuf, gio::FileMonitor>>,
    changed: RefCell<HashSet<PathBuf>>,
    current: RefCell<PathBuf>,
    hidden: Cell<bool>,
    /// The current folder has to be scrolled into view once its row exists.
    seek: Cell<bool>,
    over: Cell<Option<usize>>,
    held: RefCell<Option<(PathBuf, glib::SourceId)>>,
    /// Called with the top and height of a row that should become visible.
    show: Box<dyn Fn(f64, f64)>,
}

impl Tree {
    pub fn new(opened: bool, toggled: impl Fn(bool) + 'static, action: impl Fn(Side) + 'static, show: impl Fn(f64, f64) + 'static) -> Rc<Tree> {
        let t = Rc::new(Tree {
            area: canvas(30), rows: RefCell::default(), opened: Cell::new(opened), known: RefCell::default(),
            open: RefCell::new([glib::home_dir()].into()), watches: RefCell::default(), changed: RefCell::default(), current: RefCell::default(),
            hidden: Cell::new(false), seek: Cell::new(false), over: Cell::new(None), held: RefCell::default(), show: Box::new(show),
        });
        let action = Rc::new(action);
        t.area.set_has_tooltip(true);
        t.area.connect_query_tooltip(clone!(@weak t => @default-return false, move |_, x, y, _, tip| {
            let row = t.at((f64::from(x), f64::from(y)));
            tip.set_text(row.as_ref().map(|r| crate::ops::shown(&r.path)).as_deref());
            row.is_some()
        }));
        t.area.connect_draw(clone!(@weak t => @default-return GO, move |a, cr| { t.draw(cr, size(a)); GO }));
        t.area.connect_motion_notify_event(clone!(@weak t => @default-return GO, move |_, e| { t.hover(Some(e.position())); GO }));
        t.area.connect_leave_notify_event(clone!(@weak t => @default-return GO, move |_, _| { t.hover(None); GO }));
        t.area.connect_button_press_event(clone!(@weak t, @strong action => @default-return GO, move |_, e| {
            let at = e.position();
            if at.1 < HEAD {
                if e.event_type() != gtk::gdk::EventType::ButtonPress { return STOP }
                t.opened.set(!t.opened.get());
                toggled(t.opened.get());
                let now = t.current.borrow().clone();
                if t.opened.get() { t.follow(&now) } else { t.fit() }
            } else if let Some(row) = t.at(at) {
                let arrow = at.0 < 26.0 + 14.0 * f64::from(row.level);
                match (e.event_type(), e.button()) {
                    (gtk::gdk::EventType::ButtonPress, 1) if arrow && row.more => t.toggle(&row.path),
                    (gtk::gdk::EventType::ButtonPress, 1) => action(Side::Go(row.path)),
                    (gtk::gdk::EventType::DoubleButtonPress, 1) if !arrow && row.more => t.toggle(&row.path),
                    (gtk::gdk::EventType::ButtonPress, 2) => action(Side::Tab(row.path)),
                    (gtk::gdk::EventType::ButtonPress, 3) => action(Side::Menu(row.path)),
                    _ => {}
                }
            }
            STOP
        }));
        accept_files(&t.area);
        t.area.connect_drag_motion(clone!(@weak t => @default-return false, move |a, c, x, y, time| {
            let at = (f64::from(x), f64::from(y));
            t.hover(Some(at));
            let row = t.at(at);
            t.hold(row.as_ref().filter(|r| r.more && !t.open.borrow().contains(&r.path)).map(|r| r.path.as_path()));
            let Some(row) = row else { return false };
            c.drag_status(drop_action(c, a, &row.path), time);
            true
        }));
        t.area.connect_drag_leave(clone!(@weak t => move |_, _, _| { t.hover(None); t.hold(None) }));
        t.area.connect_drag_drop(|a, c, _, _, time| {
            a.drag_get_data(c, &gtk::gdk::Atom::intern("text/uri-list"), time);
            true
        });
        t.area.connect_drag_data_received(clone!(@weak t => move |a, c, x, y, data, _, time| {
            let (row, paths) = (t.at((f64::from(x), f64::from(y))), dropped_paths(data));
            c.drag_finish(row.is_some() && !paths.is_empty(), false, time);
            if let Some(row) = row {
                let how = drop_final(c, a, &row.path);
                action(Side::Drop(paths, row.path, how));
            }
        }));
        t.fit();
        t
    }

    fn at(&self, at: (f64, f64)) -> Option<Row> {
        self.index(at).and_then(|i| self.rows.borrow().get(i).cloned())
    }

    fn index(&self, at: (f64, f64)) -> Option<usize> {
        let i = ((at.1 - HEAD) / ROW).floor();
        (self.opened.get() && i >= 0.0 && (i as usize) < self.rows.borrow().len()).then_some(i as usize)
    }

    fn hover(&self, at: Option<(f64, f64)>) {
        let over = at.and_then(|at| self.index(at));
        if self.over.replace(over) != over { self.area.queue_draw() }
    }

    /// Opens a folder after files were held over it for a moment.
    fn hold(self: &Rc<Self>, on: Option<&Path>) {
        if self.held.borrow().as_ref().map(|h| h.0.as_path()) == on { return }
        if let Some((_, timer)) = self.held.take() { timer.remove() }
        let Some(path) = on.map(Path::to_path_buf) else { return };
        let (t, to) = (self, path.clone());
        let timer = glib::timeout_add_local_once(Duration::from_millis(700), clone!(@weak t => move || {
            t.held.take();
            t.toggle(&to);
        }));
        self.held.replace(Some((path, timer)));
    }

    /// Opens or closes a folder.
    pub fn toggle(self: &Rc<Self>, path: &Path) {
        if self.open.borrow_mut().remove(path) {
            self.watches.borrow_mut().remove(path);
            self.fill();
        } else {
            self.open.borrow_mut().insert(path.into());
            self.load(path);
        }
    }

    /// Marks the folder of the list, and opens the folders above it.
    pub fn follow(self: &Rc<Self>, folder: &Path) {
        self.current.replace(folder.into());
        if !self.opened.get() || !folder.starts_with("/") { return self.area.queue_draw() }
        self.seek.set(true);
        let home = glib::home_dir();
        let root = if folder.starts_with(&home) { home } else { "/".into() };
        for up in folder.ancestors().skip(1).take_while(|p| p.starts_with(&root)) { self.open.borrow_mut().insert(up.into()); }
        let missing: Vec<PathBuf> = self.open.borrow().iter().filter(|p| !self.known.borrow().contains_key(*p)).cloned().collect();
        missing.iter().for_each(|p| self.load(p));
        self.fill();
    }

    pub fn set_hidden(self: &Rc<Self>, on: bool) {
        if self.hidden.replace(on) == on || !self.opened.get() { return }
        let open: Vec<PathBuf> = self.open.borrow().iter().cloned().collect();
        open.iter().for_each(|p| self.load(p));
    }

    fn load(self: &Rc<Self>, path: &Path) {
        let (t, hidden, from, to) = (self, self.hidden.get(), path.to_path_buf(), path.to_path_buf());
        if !self.watches.borrow().contains_key(path) {
            if let Ok(watch) = gio::File::for_path(path).monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE) {
                watch.connect_changed(clone!(@weak t, @strong to => move |_, _, _, event| {
                    use gio::FileMonitorEvent as E;
                    if matches!(event, E::Created | E::Deleted | E::MovedIn | E::MovedOut | E::Renamed) { t.later(&to) }
                }));
                self.watches.borrow_mut().insert(path.into(), watch);
            }
        }
        background(move || children(&from, hidden), clone!(@weak t => move |found| {
            if hidden != t.hidden.get() { return }
            t.known.borrow_mut().insert(to, found.unwrap_or_default());
            t.fill();
        }));
    }

    /// Reads changed folders again, but only once for many changes.
    fn later(self: &Rc<Self>, path: &Path) {
        let first = { let mut c = self.changed.borrow_mut(); c.insert(path.into()); c.len() == 1 };
        let t = self;
        if first {
            glib::timeout_add_local_once(Duration::from_millis(400), clone!(@weak t => move || {
                for path in t.changed.take() {
                    if t.open.borrow().contains(&path) { t.load(&path) } else { t.known.borrow_mut().remove(&path); }
                }
            }));
        }
    }

    fn fill(&self) {
        fn add(t: &Tree, out: &mut Vec<Row>, path: &Path, level: u32) {
            let (known, open) = (t.known.borrow(), t.open.borrow());
            for c in known.get(path).into_iter().flatten().filter(|_| open.contains(path)) {
                if out.len() >= MOST { return }
                out.push(Row { path: c.path.clone(), name: c.name.clone(), level, more: c.more, icon: "file_folder" });
                add(t, out, &c.path, level + 1);
            }
        }
        let mut out = vec![];
        for (name, icon, path) in [("Home", "home", glib::home_dir()), ("File System", "disk_drive", PathBuf::from("/"))] {
            out.push(Row { path: path.clone(), name: name.into(), level: 0, more: true, icon });
            add(self, &mut out, &path, 1);
        }
        self.rows.replace(out);
        self.fit();
        let at = { let now = self.current.borrow(); self.rows.borrow().iter().position(|r| r.path == *now) };
        // Until all folders above are read, the row is missing.
        if let Some(i) = at.filter(|_| self.seek.replace(false)) { (self.show)(HEAD + i as f64 * ROW, ROW) }
    }

    fn fit(&self) {
        let body = if self.opened.get() { self.rows.borrow().len() as f64 * ROW + 6.0 } else { 0.0 };
        self.area.set_size_request(-1, (HEAD + body) as i32);
        self.area.queue_draw();
    }

    fn draw(&self, cr: &Context, (w, h): (f64, f64)) {
        boxed(cr, rect(0.0, 0.0, w, h), (PANEL, 1.0), Some(EDGE), 6.0);
        chevron(cr, 16.0, HEAD / 2.0 + 0.5, self.opened.get(), SOFT, 4.5);
        text(cr, "Folders", rect(28.0, 0.0, w - 60.0, HEAD), BOLD, TEXT, Al::L);
        if !self.opened.get() { return }
        let (_, top, _, bottom) = cr.clip_extents().unwrap_or((0.0, 0.0, w, h));
        let (rows, open, now) = (self.rows.borrow(), self.open.borrow(), self.current.borrow());
        let first = ((top - HEAD) / ROW).floor().max(0.0) as usize;
        for (i, row) in rows.iter().enumerate().skip(first).take_while(|(i, _)| HEAD + *i as f64 * ROW < bottom) {
            let r = rect(6.0, HEAD + 1.0 + i as f64 * ROW, w - 12.0, ROW - 2.0);
            let on = row.path == *now;
            if on { boxed(cr, r, (SELECT, 1.0), None, 4.0) } else if self.over.get() == Some(i) { boxed(cr, r, (SHINE, 0.08), None, 4.0) }
            let x = r.x + 14.0 * f64::from(row.level);
            if row.more { chevron(cr, x + 10.0, r.mid().1, open.contains(&row.path), if on { WHITE } else { SOFT }, 3.5) }
            crate::faces::icon(cr, (x + 20.0, r.y + 3.0), &row.path, row.icon, if on { WHITE } else if row.icon == "file_folder" { FOLDER } else { ITEM }, 16.0, 1.0, on);
            text(cr, &row.name, rect(x + 42.0, r.y, r.right() - x - 48.0, r.h), NORMAL, if on { WHITE } else { ITEM }, Al::L);
        }
    }
}
