// SPDX-License-Identifier: GPL-3.0-or-later
//! The main window.
use crate::archives;
use crate::desktop::{self, Place};
use crate::admin::{self, wrap, Admin, Answer, Op, Task, P};
use crate::git;
use crate::notes::Notes;
use crate::dialogs;
use crate::jobs::{self, reason, Choice, Job, Step, Work};
use crate::measure;
use crate::model::{self, commas, format_size, format_time, is_real, plural, title, Entries, Entry, Filter, KINDS, LABEL, LABELS,
    NETWORK, RECENT, STARRED, TRASH};
use crate::ops::{self, base, exists, parent, shown};
use crate::post;
use crate::state::{Look, Search, State};
use crate::sums;
use crate::sync;
use crate::term::Term;
use crate::tree::Tree;
use crate::theme;
use crate::thumbs;
use crate::faces;
use crate::images;
use crate::index;
use crate::unfinished::{self, Left, Record};
use crate::trash::{self, Item};
use crate::view::{Event, Mode, View};
use crate::widgets::*;
use gtk::gdk::{self, DragAction, ModifierType as Mods};
use gtk::gio::{self, prelude::*};
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const CUT_FORMAT: &str = "x-special/gnome-copied-files";

thread_local! {
    static STATE: RefCell<State> = RefCell::default();
    /// Steps to undo, and steps to redo, each with whether an administrator took them. All windows share them.
    static HISTORY: RefCell<[Vec<(Vec<Step>, bool)>; 2]> = RefCell::default();
    pub static WINDOWS: RefCell<Vec<Rc<Window>>> = const { RefCell::new(vec![]) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
    /// How many file jobs run, and those that wait for them.
    static RUNNING: Cell<u32> = const { Cell::new(0) };
    static WAITING: RefCell<Vec<(Turn, gtk::Box)>> = const { RefCell::new(vec![]) };
}

/// A job that can be started once.
type Turn = Rc<RefCell<Option<Box<dyn FnOnce()>>>>;

fn start_turn(turn: &Turn) {
    let Some(run) = turn.take() else { return };
    RUNNING.set(RUNNING.get() + 1);
    run();
}

/// Starts the next waiting job when no other is running.
fn end_turn() {
    RUNNING.set(RUNNING.get().saturating_sub(1));
    while RUNNING.get() == 0 {
        let Some(next) = WAITING.with_borrow_mut(|w| (!w.is_empty()).then(|| w.remove(0))) else { return };
        start_turn(&next.0);
    }
}

/// Moves a waiting job before the one that is ahead of it.
fn earlier(row: &gtk::Box) {
    let other = WAITING.with_borrow_mut(|w| {
        let i = w.iter().position(|t| t.1 == *row).filter(|&i| i > 0)?;
        w.swap(i, i - 1);
        Some(w[i].1.clone())
    });
    let (Some(other), Some(parent)) = (other, row.parent().and_then(|p| p.downcast::<gtk::Box>().ok())) else { return };
    // Jobs of other windows have their rows there.
    if let Some(at) = parent.children().iter().position(|c| *c == other) { parent.reorder_child(row, at as i32) }
}

/// Reads or changes the settings. The action must not touch any widget.
pub fn state<T>(action: impl FnOnce(&mut State) -> T) -> T {
    STATE.with_borrow_mut(action)
}

pub fn windows() -> Vec<Rc<Window>> {
    WINDOWS.with_borrow(|w| w.clone())
}

fn find(id: u64) -> Option<Rc<Window>> {
    windows().into_iter().find(|w| w.id == id)
}

/// Draws all lists again, because a preview is ready.
pub fn redraw() {
    for w in windows() {
        w.preview.area.queue_draw();
        for p in w.panes() {
            p.view.area.queue_draw();
        }
    }
}

/// Changes a setting and shows the result in every window.
pub fn set_everywhere(change: impl FnOnce(&mut State)) {
    state(change);
    for w in windows() {
        w.save();
        w.apply_view();
        w.panes().iter().for_each(|p| w.refilter(p));
    }
}

/// Shows the theme that is set now, in every window.
pub fn theme_changed() {
    let theme = state(|s| s.theme.clone());
    if !theme::set(theme::wants_light(&theme, theme_changed)) { return }
    thumbs::repaint();
    for w in windows() {
        w.search.set_icon_from_pixbuf(gtk::EntryIconPosition::Primary, theme::pixbuf("bar_search", theme::SOFT, 16).as_ref());
        if let Some(t) = &*w.term.borrow() { t.paint() }
        w.win.queue_draw();
    }
}

pub fn set_theme(theme: &str) {
    state(|s| s.theme = theme.into());
    theme_changed();
    if let Some(w) = windows().first() { w.save() }
}

/// Offers to go on with copies that a crash or a power cut stopped.
pub fn offer_unfinished() {
    let Some(w) = windows().into_iter().find(|w| !w.is_admin()) else { return };
    for record in unfinished::find() { w.offer(record, None) }
}

/// Shows newly counted folder sizes. With `all`, no more are on the way.
pub fn measured(all: bool) {
    redraw();
    for w in windows() {
        for p in w.panes() {
            // A new list would close the rename field or break off a drag.
            let sorted = all && state(|s| s.folders == "size") && w.order(&p).0 == "size";
            if sorted && !p.view.editing() && !p.view.pressed_now() { w.refilter(&p) }
        }
    }
}

/// Answers another program that wants to show files.
pub fn requested(method: &str, mut paths: Vec<PathBuf>, token: &str) {
    let mut open: Vec<Rc<Window>> = vec![];
    if method == "ShowFolders" {
        paths.retain(|p| p.is_dir());
        open.extend(paths.into_iter().map(|p| Window::open_new(Some(p), None)));
    } else {
        paths.retain(|p| exists(p));
        while let Some(folder) = paths.first().map(|p| parent(p).to_path_buf()) {
            let (here, rest) = paths.into_iter().partition(|p| parent(p) == folder);
            paths = rest;
            let w = Window::open_new(Some(folder), None);
            w.pane().data.borrow_mut().select = Some(HashSet::from_iter(here));
            if method == "ShowItemProperties" {
                glib::timeout_add_local_once(Duration::from_millis(400), clone!(@weak w => move || w.properties()));
            }
            open.push(w);
        }
    }
    for w in open {
        if !token.is_empty() { w.win.set_startup_id(token) }
        w.win.present();
    }
}

/// What the user opened lately in any app, with the times.
fn recent_files() -> Vec<(PathBuf, i64)> {
    let mut all: Vec<_> = gtk::RecentManager::default().map(|m| m.items()).unwrap_or_default().into_iter()
        .filter_map(|i| Some((glib::filename_from_uri(&i.uri()?).ok()?.0, i.visited().max(i.modified())))).collect();
    all.sort_by_key(|i| -i.1);
    all.truncate(500);
    all
}

/// The items of a list that is not a folder, as paths and times. A time of 0 keeps the item's own.
fn listed(folder: &Path) -> Vec<(PathBuf, i64)> {
    if folder == Path::new(RECENT) { return recent_files() }
    if folder == Path::new(STARRED) { return state(|s| s.starred.iter().map(|p| (p.into(), 0)).collect()) }
    let name = title(folder);
    let number = LABELS.iter().position(|l| l.0 == name).map_or(0, |i| i as u8 + 1);
    state(|s| s.labels.iter().filter(|l| *l.1 == number).map(|l| (l.0.into(), 0)).collect())
}

fn is_trash(folder: &Path) -> bool {
    folder == Path::new(TRASH)
}

fn count(n: usize) -> String {
    commas(n as u64)
}

fn paths(entries: &Entries) -> Vec<PathBuf> {
    entries.iter().map(|e| e.path.clone()).collect()
}

#[derive(Default, Clone)]
struct Tab { folder: PathBuf, back: Vec<PathBuf>, ahead: Vec<PathBuf>, selected: HashSet<PathBuf>, offset: Option<f64> }

impl Tab {
    fn at(folder: &Path) -> Tab {
        Tab { folder: folder.into(), ..Tab::default() }
    }
}

#[derive(Default)]
struct Data {
    folder: PathBuf,
    all: Entries,
    back: Vec<PathBuf>,
    ahead: Vec<PathBuf>,
    select: Option<HashSet<PathBuf>>,
    edit: bool,
    offset: Option<f64>,
    tabs: Vec<Tab>,
    tab: usize,
    shut: Vec<Tab>,
    query: String,
    deep: bool,
    trashed: HashMap<PathBuf, Item>,
    watch: Option<gio::FileMonitor>,
    /// Folders that are open inside the list, and what watches them.
    expanded: HashSet<PathBuf>,
    watches: HashMap<PathBuf, gio::FileMonitor>,
    /// Shows files with the same content, instead of search results.
    twins: bool,
    /// The search field looks in the whole home folder while typing.
    live: bool,
    /// An order just for what is shown now.
    sort: Option<(String, bool)>,
    /// Watches the repository for commits and other changes that leave the files alone.
    repo: Option<(PathBuf, gio::FileMonitor)>,
}

/// One file list with its own tabs, folder and history. A split window has two.
pub struct Pane {
    pub view: Rc<View>,
    pub toast: Rc<Toast>,
    bar: Rc<Tabs>,
    holder: gtk::Box,
    /// The number of the latest listing. Older ones stop and are ignored.
    job: Arc<AtomicU64>,
    waiting: Cell<bool>,
    /// The number of the latest question to Git.
    asked: Arc<AtomicU64>,
    data: RefCell<Data>,
}

impl Pane {
    pub fn folder(&self) -> PathBuf {
        self.data.borrow().folder.clone()
    }

    fn look(&self) -> Look {
        let folder = self.folder();
        state(|s| s.look(&folder))
    }

    fn say(&self, text: &str) {
        self.toast.say(text, false, false, None);
    }

    pub fn bad(&self, text: &str) {
        self.toast.say(text, true, false, None);
    }

    pub fn tabs(&self) -> usize {
        self.data.borrow().tabs.len()
    }

    /// The trash and other lists are not folders to put things in.
    fn blocked(&self) -> bool {
        let folder = self.folder();
        if !is_real(&folder) {
            self.say(&format!("This cannot be done in “{}”", title(&folder)));
        }
        !is_real(&folder)
    }

    /// Whether the items here cannot be copied, moved or renamed.
    fn fixed(&self) -> bool {
        let folder = self.folder();
        (is_trash(&folder) || folder == Path::new(NETWORK)) && self.blocked()
    }
}

pub struct Window {
    id: u64,
    pub win: gtk::Window,
    /// Changes files with the rights of an administrator, if this window has them.
    admin: RefCell<Option<Arc<Admin>>>,
    panes: RefCell<Vec<Rc<Pane>>>,
    front: RefCell<Option<Rc<Pane>>>,
    paned: gtk::Paned,
    pub path: Rc<PathBar>,
    pub search: gtk::Entry,
    side: gtk::ScrolledWindow,
    side_grip: gtk::DrawingArea,
    lists: Vec<Rc<SidePanel>>,
    pub tree: Rc<Tree>,
    /// The lists above the terminal panel.
    low: gtk::Paned,
    term: RefCell<Option<Rc<Term>>>,
    details: gtk::ScrolledWindow,
    info_grip: gtk::DrawingArea,
    pub preview: Rc<Preview>,
    pub info: Rc<Section>,
    access: Rc<Section>,
    hidden: gtk::CheckButton,
    pub status: Rc<Status>,
    pub job_box: gtk::Box,
    classic: gtk::Box,
    name: gtk::Entry,
    open_b: gtk::Button,
    nav: [gtk::Button; 3],
    modes: [gtk::Button; 3],
    display_b: gtk::Button,
    filter_b: gtk::Button,
    limits_b: gtk::Button,
    split_b: gtk::Button,
    info_b: gtk::Button,
    menu_b: gtk::Button,
    pub busy: Cell<u32>,
    quiet: Cell<bool>,
    days: Cell<i64>,
    least: Cell<u64>,
    inside: Cell<bool>,
    details_back: Cell<bool>,
}

const MODES: [(&str, &str, &str); 3] = [("list", "bar_list", "Vertical list (Ctrl+1)"),
    ("columns", "bar_columns", "Horizontal list (Ctrl+2)"), ("thumbs", "bar_grid", "Thumbnails (Ctrl+3)")];

/// Makes a signal handler from a method, without keeping the window alive.
macro_rules! call {
    ($w:ident, $path:ident => $($body:tt)*) => {{
        let (weak, $path) = (Rc::downgrade(&$w.clone()), $path.clone());
        move || if let Some($w) = weak.upgrade() { $($body)*; }
    }};
    ($w:ident, $($body:tt)*) => {{
        let weak = Rc::downgrade(&$w.clone());
        move || if let Some($w) = weak.upgrade() { $($body)*; }
    }};
}

/// A round button for the title bar.
fn title_button(name: &'static str) -> gtk::Button {
    let (b, area) = (gtk::Button::new(), gtk::DrawingArea::new());
    b.set_focus_on_click(false);
    b.set_can_focus(false);
    b.set_valign(gtk::Align::Center);
    b.set_tooltip_text(Some(name));
    if let Some(a) = b.accessible() { a.set_name(name) }
    area.connect_draw(move |a, cr| {
        let (x, y) = ((f64::from(a.allocated_width()) / 2.0).floor(), (f64::from(a.allocated_height()) / 2.0).floor());
        theme::color(cr, theme::STRONG, 1.0);
        cr.set_line_width(if name == "Close" { 1.4 } else { 1.0 });
        match name {
            "Minimize" => { cr.move_to(x - 4.0, y + 3.5); cr.line_to(x + 4.0, y + 3.5) }
            "Maximize" => cr.rectangle(x - 3.5, y - 3.5, 7.0, 7.0),
            _ => for d in [1.0, -1.0] { cr.move_to(x - 3.5, y - 3.5 * d); cr.line_to(x + 3.5, y + 3.5 * d) },
        }
        let _ = cr.stroke();
        Propagation::Stop
    });
    b.add(&area);
    b
}

impl Window {
    /// Opens a window. Without a folder, it shows the home folder or the last tabs.
    pub fn open_new(folder: Option<PathBuf>, select: Option<PathBuf>) -> Rc<Window> {
        Window::open_rights(folder, select, None)
    }

    pub fn open_rights(folder: Option<PathBuf>, select: Option<PathBuf>, admin: Option<Arc<Admin>>) -> Rc<Window> {
        let id = NEXT.replace(NEXT.get() + 1);
        let win = gtk::Window::new(gtk::WindowType::Toplevel);
        win.set_title(if admin.is_some() { "Voxel (Administrator)" } else { "Voxel" });
        let s = state(|s| s.clone());
        let weak = move |action: fn(&Rc<Window>)| move |_: &gtk::Button| if let Some(w) = find(id) { action(&w) };
        let make = |icon: &str, tip: &str, action: fn(&Rc<Window>)| {
            let b = tool(icon, tip);
            b.connect_clicked(weak(action));
            b
        };

        let path = PathBar::new(move |went| if let Some(w) = find(id) { w.went(went) });
        let lists = vec![
            w_panel(id, "Bookmarks", &s, ("add", "Bookmark this folder (Ctrl+D)"), "Press + to keep a folder here", |w| w.add_bookmark(None)),
            w_panel(id, "System", &s, ("", ""), "", |_| {}),
            w_panel(id, "Volumes", &s, ("", ""), "", |_| {}),
            w_panel(id, "Recent", &s, ("x", "Clear recent folders"), "", |w| {
                state(|s| s.recent.clear());
                w.save();
                w.refresh_places(false);
            }),
            w_panel(id, "Labels", &s, ("", ""), "", |_| {}),
            w_panel(id, "Searches", &s, ("", ""), "", |_| {}),
        ];
        let none = gtk::Adjustment::NONE;
        let scroll = |inside: &gtk::Box, wide: i32| {
            let area = gtk::ScrolledWindow::new(none, none);
            area.set_policy(gtk::PolicyType::Never, gtk::PolicyType::External);
            area.set_size_request(wide, -1);
            area.add(inside);
            area
        };
        let places = column(6);
        for (edge, value) in [("start", 8), ("end", 3), ("top", 0), ("bottom", 8)] {
            places.set_property(&format!("margin-{edge}"), value);
        }
        let tree = Tree::new(s.folder_tree, |open| state(|s| s.folder_tree = open),
            move |event| if let Some(w) = find(id) { w.side("Folders", event) },
            move |y, h| if let Some(w) = find(id) { w.show_in_tree(y, h) });
        for (i, p) in lists.iter().enumerate() {
            places.add(&p.area);
            if i == 1 { places.add(&tree.area) }
        }
        let side = scroll(&places, s.left);
        let side_grip = divider(&side, 1.0, |w| state(|s| s.left = w));

        let (preview, info, access) = (Preview::new(), Section::new("Details", true), Section::new("Permissions", false));
        let hidden = check("Show Hidden", s.hidden, move |on| if let Some(w) = find(id).filter(|w| !w.quiet.get()) { w.set_hidden(on) });
        let cards = column(6);
        cards.set_margin_start(3);
        cards.set_margin_end(8);
        cards.add(&preview.area);
        cards.add(&info.area);
        cards.add(&access.area);
        hidden.set_margin_start(12);
        hidden.set_margin_bottom(6);
        cards.pack_end(&hidden, false, false, 0);
        let details = scroll(&cards, s.right);
        let info_grip = divider(&details, -1.0, |w| state(|s| s.right = w));

        let search = gtk::Entry::new();
        search.set_placeholder_text(Some("Search"));
        search.set_width_chars(14);
        search.set_tooltip_text(Some("Filter this folder. Press Enter to search subfolders too."));
        search.set_icon_from_pixbuf(gtk::EntryIconPosition::Primary, theme::pixbuf("bar_search", theme::SOFT, 16).as_ref());
        search.connect_changed(move |e| if let Some(w) = find(id).filter(|w| !w.quiet.get()) { w.search_edited(&e.text()) });
        search.connect_activate(move |_| if let Some(w) = find(id) { w.search_deep() });

        let w = Rc::new(Window {
            id, win, admin: RefCell::new(admin), panes: RefCell::default(), front: RefCell::default(), paned: gtk::Paned::new(gtk::Orientation::Horizontal),
            path, search, side, side_grip, lists, tree, low: gtk::Paned::new(gtk::Orientation::Vertical), term: RefCell::default(), details, info_grip, preview, info, access, hidden,
            status: Status::new(move |value| if let Some(w) = find(id) { w.set_size(value) }),
            job_box: column(0), classic: row(8), name: gtk::Entry::new(), open_b: gtk::Button::with_label("Open"),
            nav: [make("bar_back", "Back (Alt+Left)", |w| w.go_back()), make("bar_forward", "Forward (Alt+Right)", |w| w.go_forward()),
                  make("bar_up", "Parent folder (Backspace)", |w| w.go_up())],
            modes: [make(MODES[0].1, MODES[0].2, |w| w.set_mode("list")), make(MODES[1].1, MODES[1].2, |w| w.set_mode("columns")),
                    make(MODES[2].1, MODES[2].2, |w| w.set_mode("thumbs"))],
            display_b: make("", "Display settings", |w| w.display_popover()),
            filter_b: make("bar_filter", "Filter files", |w| w.set(|s| s.filter = !s.filter, false)),
            limits_b: make("", "Filter settings", |w| w.filter_popover()),
            split_b: make("bar_split", "Split view (F3)", |w| w.toggle_split()),
            info_b: make("bar_details", "Details (N)", |w| w.toggle_details()),
            menu_b: make("bar_menu", "Menu (F10)", |w| { w.app_menu(); }),
            busy: Cell::new(0), quiet: Cell::new(false), days: Cell::new(0), least: Cell::new(0), inside: Cell::new(false),
            details_back: Cell::new(false),
        });
        WINDOWS.with_borrow_mut(|all| all.push(w.clone()));

        // One bar for everything: it is the title bar too, so its gaps move the window.
        let bar = row(10);
        class(&bar, "bar", true);
        bar.add(&tools(&[&w.nav[0], &w.nav[1], &w.nav[2], &make("bar_refresh", "Refresh (F5)", |w| w.refresh())], false));
        bar.pack_start(&w.path.stack, true, true, 0);
        bar.add(&w.search);
        bar.add(&tools(&[&make("bar_newfolder", "New folder (Ctrl+Shift+N)", |w| w.new_folder())], false));
        let view = tools(&[&w.modes[0], &w.modes[1], &w.modes[2]], true);
        for pair in [(view.upcast_ref::<gtk::Widget>(), &w.display_b), (w.filter_b.upcast_ref(), &w.limits_b)] {
            let r = row(1);
            r.set_valign(gtk::Align::Center);
            r.add(pair.0);
            r.add(pair.1);
            bar.add(&r);
        }
        bar.add(&tools(&[&w.split_b, &w.info_b, &w.menu_b], false));

        w.classic.set_border_width(6);
        w.name.set_activates_default(false);
        w.name.connect_activate(move |_| if let Some(w) = find(id) { w.name_entered() });
        class(&w.open_b, "primary", true);
        w.open_b.connect_clicked(weak(|w| w.name_entered()));
        w.classic.pack_start(&w.name, true, true, 0);
        let cancel = gtk::Button::with_label("Cancel");
        cancel.connect_clicked(weak(|w| w.win.close()));
        for b in [&cancel, &w.open_b] {
            b.set_size_request(120, -1);
            w.classic.add(b);
        }

        w.new_pane();
        let (middle, right, main) = (row(0), column(0), row(0));
        middle.pack_start(&w.paned, true, true, 0);
        middle.add(&w.info_grip);
        middle.add(&w.details);
        w.low.pack1(&middle, true, false);
        right.pack_start(&w.low, true, true, 0);
        right.add(&w.job_box);
        right.add(&w.classic);
        right.add(&w.status.area);
        main.add(&w.side);
        main.add(&w.side_grip);
        main.pack_start(&right, true, true, 0);
        // The theme's own buttons load their pictures through helper programs, which takes 100 ms.
        let buttons = row(6);
        class(&buttons, "controls", true);
        let shapes: [(&str, fn(&Rc<Window>)); 3] = [("Minimize", |w| w.win.iconify()),
            ("Maximize", |w| if w.full_screen() { w.win.unfullscreen() } else if w.win.is_maximized() { w.win.unmaximize() } else { w.win.maximize() }), ("Close", |w| w.win.close())];
        for (name, action) in shapes {
            let b = title_button(name);
            b.connect_clicked(weak(action));
            buttons.add(&b);
        }
        bar.add(&buttons);
        let (title, top, body) = (row(0), row(0), column(0));
        title.pack_start(&bar, true, true, 0);
        body.add(&top);
        if w.is_admin() {
            let note = label("Administrator: changes in this window can affect the whole system. Close it when you are done.", "admin");
            note.set_ellipsize(gtk::pango::EllipsizeMode::End);
            body.add(&note);
        }
        body.pack_start(&main, true, true, 0);
        w.win.set_titlebar(Some(&title));
        w.win.add(&body);
        // A full screen window has no title bar, so the bar moves into the window.
        w.win.connect_window_state_event(move |_, e| {
            if e.changed_mask().contains(gdk::WindowState::FULLSCREEN) {
                let (from, to) = if e.new_window_state().contains(gdk::WindowState::FULLSCREEN) { (&title, &top) } else { (&top, &title) };
                if bar.parent().as_ref() == Some(from.upcast_ref()) {
                    from.remove(&bar);
                    to.pack_start(&bar, true, true, 0);
                }
            }
            Propagation::Proceed
        });
        w.win.set_default_size(s.window.0.max(760), s.window.1.max(420));
        w.refresh_places(false);
        body.show_all();
        if let Some(title) = w.win.titlebar() { title.show_all() }
        w.apply_view();

        w.win.connect_key_press_event(clone!(@weak w => @default-return Propagation::Proceed, move |_, e| w.key(e)));
        w.win.connect_delete_event(clone!(@weak w => @default-return Propagation::Proceed, move |_, _| {
            if w.closing() { Propagation::Proceed } else { Propagation::Stop }
        }));
        w.win.connect_is_active_notify(clone!(@weak w => move |win| if win.is_active() {
            w.refresh_places(true);
            w.panes().iter().for_each(|p| w.ask_git(p));
        }));
        clipboard().connect_local("owner-change", false, move |_| {
            if let Some(w) = find(id) { w.mark_cut() }
            None
        });

        let last: Vec<Tab> = s.tabs.iter().map(PathBuf::from).filter(|f| f.is_dir()).map(|f| Tab::at(&f)).collect();
        let pane = w.pane();
        if folder.is_none() && s.reopen && !last.is_empty() {
            let first = last[0].folder.clone();
            pane.data.borrow_mut().tabs = last;
            w.go(&pane, &first);
        } else {
            w.go(&pane, &folder.unwrap_or_else(glib::home_dir));
        }
        if let Some(select) = select {
            pane.data.borrow_mut().select = Some(HashSet::from([select]));
        }
        pane.view.area.grab_focus();
        w.win.show();
        w.mark_cut();
        // Asking the desktop for drives is slow the first time, so the window comes first.
        glib::timeout_add_local_once(Duration::from_millis(120), move || if let Some(w) = find(id) { w.refresh_places(true) });
        w
    }

    // --- Administrator access ---------------------------------------------

    pub fn rights(&self) -> Option<Arc<Admin>> {
        self.admin.borrow().clone()
    }

    pub fn is_admin(&self) -> bool {
        self.admin.borrow().is_some()
    }

    /// Does something quick, with the rights that this window has.
    pub fn ask(&self, op: Op) -> io::Result<Answer> {
        match self.rights() {
            Some(a) => a.run(op, &|| false),
            None => op.run(&AtomicBool::new(false)),
        }
    }

    /// Something quick that gives a path.
    fn make(&self, op: Op) -> io::Result<PathBuf> {
        match self.ask(op)? { Answer::Path(path) => Ok(path.0), _ => Err(ops::problem("No answer")) }
    }

    /// A long operation, with the rights that this window has.
    pub fn work(&self, task: Task) -> Work {
        match self.rights() { Some(a) => a.work(task), None => task.work() }
    }

    fn is_dir(&self, path: &Path) -> bool {
        path.is_dir() || (self.is_admin() && matches!(self.ask(Op::Info(P(path.into()))), Ok(Answer::Info(i)) if i.folder))
    }

    /// Asks for the password if that is needed, and goes on with administrator access.
    fn with_admin(self: &Rc<Self>, then: impl FnOnce(&Rc<Window>, Arc<Admin>) + 'static) {
        if let Some(a) = admin::current() { return then(self, a) }
        let id = self.id;
        self.pane().toast.say("Waiting for the password...", false, true, None);
        background(admin::start, move |r: Option<io::Result<Arc<Admin>>>| {
            let Some(w) = find(id) else { return };
            match r.unwrap_or_else(|| Err(ops::problem("The helper did not start"))) {
                Ok(a) => {
                    w.pane().toast.hide();
                    then(&w, a);
                }
                Err(err) => w.pane().bad(&reason(&err)),
            }
        });
    }

    fn open_as_admin(self: &Rc<Self>, folder: &Path) {
        let folder = folder.to_path_buf();
        self.with_admin(move |_, a| { Window::open_rights(Some(folder), None, Some(a)); });
    }

    fn edit_as_admin(self: &Rc<Self>, path: &Path) {
        let path = path.to_path_buf();
        self.with_admin(move |w, a| if let Err(err) = w.edit_text(a, &path) { w.pane().bad(&format!("Could not open it: {}", reason(&err))) });
    }

    /// Opens a text file in the editor. Gives an error if it is no text file.
    pub fn edit_text(self: &Rc<Self>, a: Arc<Admin>, path: &Path) -> io::Result<()> {
        let Answer::Text(text, stamp) = a.run(Op::Read(P(path.into())), &|| false)? else { return Err(ops::problem("No answer")) };
        if dialogs::editor(&self.win, &a, path, &text, stamp) { self.pane().say(&format!("Saved {}", base(path).to_string_lossy())) }
        self.reload(&self.pane());
        Ok(())
    }

    // --- Panes ------------------------------------------------------------

    pub fn pane(&self) -> Rc<Pane> {
        self.front.borrow().clone().expect("a window always has a pane")
    }

    pub fn panes(&self) -> Vec<Rc<Pane>> {
        self.panes.borrow().clone()
    }

    pub fn other(&self) -> Option<Rc<Pane>> {
        let front = self.pane();
        self.panes().into_iter().find(|p| !Rc::ptr_eq(p, &front))
    }

    fn is_front(&self, pane: &Rc<Pane>) -> bool {
        self.front.borrow().as_ref().is_some_and(|f| Rc::ptr_eq(f, pane))
    }

    fn new_pane(self: &Rc<Self>) -> Rc<Pane> {
        let (w, view) = (self, View::new());
        let slot: Rc<RefCell<std::rc::Weak<Pane>>> = Rc::default();
        let get = slot.clone();
        let bar = Tabs::new(clone!(@weak w => move |t| {
            let Some(p) = get.borrow().upgrade() else { return };
            w.focus_pane(&p);
            match t {
                Tabbed::Pick(i) => w.pick_tab(&p, i),
                Tabbed::Close(i) => w.close_tab(&p, i),
                Tabbed::New => w.new_tab(&p, &p.folder()),
                Tabbed::Menu(i) => { w.tab_menu(&p, i); }
                Tabbed::Drop(paths, folder, how) => w.dropped(paths, &folder, how),
                Tabbed::Open(paths) => for path in paths.iter().take(20) { w.new_tab(&p, path) },
                Tabbed::Move(from, to) => {
                    {
                        let mut d = p.data.borrow_mut();
                        let tab = d.tabs.remove(from);
                        d.tabs.insert(to, tab);
                        d.tab = to;
                    }
                    w.show_tabs(&p);
                }
            }
        }));
        let pane = Rc::new(Pane {
            toast: Toast::new(&view.overlay), view, bar, holder: column(0), job: Arc::default(), waiting: Cell::new(false), asked: Arc::default(),
            data: RefCell::new(Data { tabs: vec![Tab::default()], ..Data::default() }),
        });
        slot.replace(Rc::downgrade(&pane));
        pane.holder.add(&pane.bar.area);
        pane.holder.pack_start(&pane.view.overlay, true, true, 0);
        pane.holder.show_all();
        if self.paned.child1().is_none() { self.paned.pack1(&pane.holder, true, false) } else { self.paned.pack2(&pane.holder, true, false) }
        self.panes.borrow_mut().push(pane.clone());
        if self.front.borrow().is_none() {
            self.front.replace(Some(pane.clone()));
        }
        pane.view.on_event(Box::new(clone!(@weak w, @weak pane => move |e| w.view_event(&pane, e))));
        pane
    }

    fn view_event(self: &Rc<Self>, pane: &Rc<Pane>, event: Event) {
        if !matches!(event, Event::Selection) {
            self.focus_pane(pane);
        }
        match event {
            Event::Open => self.open(None),
            Event::Selection => self.selection(pane),
            Event::Sort(key) => {
                let own = pane.data.borrow().sort.clone();
                if let Some((old, invert)) = own {
                    pane.data.borrow_mut().sort = Some((key.into(), key == old && !invert));
                    return self.refilter(pane);
                }
                self.set_look(|l| {
                    l.invert = key == l.sort && !l.invert;
                    l.sort = key.into();
                });
            }
            Event::Expand(path) => self.expand(pane, &path),
            Event::Spring(path) => self.go(pane, &path),
            Event::Back => self.go_back(),
            Event::Forward => self.go_forward(),
            Event::Menu => { self.menu(false); }
            Event::Renamed(path, name) => {
                match self.make(Op::Rename(P(path.clone()), P(name.into()))) {
                    Ok(target) => {
                        self.remember(vec![Step::Move(path, target.clone())]);
                        pane.data.borrow_mut().select = Some(HashSet::from([target]));
                    }
                    Err(err) => pane.bad(&format!("Could not rename: {}", reason(&err))),
                }
                self.reload(pane);
            }
            Event::Size(step) => self.size_step(step),
            Event::Middle(i) => {
                let entry = pane.view.list.borrow().entries.get(i).cloned();
                match entry {
                    Some(e) if e.is_dir && is_real(&e.path) => self.new_tab(pane, &e.path),
                    Some(e) => self.open(Some(e)),
                    None => {}
                }
            }
            Event::Dropped(paths, folder, action) => self.dropped(paths, &folder, action),
            Event::Content(name, bytes, folder) => {
                if !is_real(&folder) { return pane.say(&format!("This cannot be put in “{}”", title(&folder))) }
                self.created(self.make(Op::New(P(folder), P(name.into()), content(bytes.to_vec()))), false);
            }
            Event::Touched => {}
        }
    }

    fn focus_pane(self: &Rc<Self>, pane: &Rc<Pane>) {
        if self.is_front(pane) || !self.panes().iter().any(|p| Rc::ptr_eq(p, pane)) {
            return;
        }
        self.front.replace(Some(pane.clone()));
        self.show_split();
        self.sync(pane);
        self.selection(pane);
        self.hint();
    }

    fn show_split(&self) {
        self.panes().iter().for_each(|p| self.show_tabs(p));
        class(&self.split_b, "on", self.panes().len() > 1);
    }

    /// Shows a second list beside the first, or closes the one without the focus.
    pub fn toggle_split(self: &Rc<Self>) {
        if let Some(other) = self.other() {
            return self.close_pane(&other);
        }
        let folder = self.pane().folder();
        let pane = self.new_pane();
        pane.data.borrow_mut().tabs = vec![Tab::at(&folder)];
        let wide = self.win.size().0;
        if wide < 1500 && state(|s| std::mem::replace(&mut s.details, false)) {
            self.details_back.set(true); // Makes room for both lists.
        } else if wide >= 1500 {
            self.details_back.set(false);
        }
        self.apply_view();
        self.focus_pane(&pane);
        self.go(&pane, &folder);
        self.refresh_places(false);
        self.mark_cut();
        pane.view.area.grab_focus();
        let side = if state(|s| s.sidebar) { self.side.allocated_width() } else { 0 };
        self.paned.set_position((wide - side - 8) / 2);
    }

    fn close_pane(self: &Rc<Self>, pane: &Rc<Pane>) {
        pane.job.fetch_add(1, Relaxed); // Its running listing must not report back.
        pane.data.borrow_mut().watch = None;
        self.panes.borrow_mut().retain(|p| !Rc::ptr_eq(p, pane));
        self.paned.remove(&pane.holder);
        let left = self.panes()[0].clone();
        self.front.replace(Some(left.clone()));
        if self.details_back.replace(false) {
            state(|s| s.details = true);
        }
        self.apply_view();
        self.show_split();
        self.sync(&left);
        self.selection(&left);
        left.view.area.grab_focus();
    }

    /// Copies or moves the selection to the folder on the other side.
    pub fn send_across(self: &Rc<Self>, moving: bool) {
        let (pane, Some(other)) = (self.pane(), self.other()) else { return };
        let (chosen, target) = (pane.view.selection(), other.folder());
        if chosen.is_empty() || pane.fixed() {
            return;
        }
        if !is_real(&target) || target == pane.folder() {
            pane.say("Open a different folder on the other side first");
        } else {
            self.transfer(paths(&chosen), &target, moving);
        }
    }

    // --- Navigation -------------------------------------------------------

    pub fn go(self: &Rc<Self>, pane: &Rc<Pane>, folder: &Path) {
        self.visit(pane, folder, true);
    }

    fn visit(self: &Rc<Self>, pane: &Rc<Pane>, folder: &Path, history: bool) {
        let folder = if is_real(folder) { model::absolute(Path::new("/"), folder) } else { folder.to_path_buf() };
        if is_real(&folder) && !self.is_dir(&folder) {
            return pane.bad(&format!("Folder not found: {}", shown(&folder)));
        }
        let before = pane.folder();
        if folder != before {
            let watch = if is_trash(&folder) { trash::home_trash().join("files") } else { folder.clone() };
            let watch = Some(watch).filter(|w| is_real(w)).and_then(|w| gio::File::for_path(w).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE).ok());
            if let Some(watch) = &watch {
                let w = self;
                watch.connect_changed(clone!(@weak w, @weak pane => move |_, _, _, _| w.changed_on_disk(&pane)));
            }
            {
                let mut d = pane.data.borrow_mut();
                if history && before != Path::new("") {
                    d.back.push(before);
                    d.ahead.clear();
                }
                d.watch = watch;
                d.folder = folder.clone();
                (d.deep, d.twins, d.live, d.query, d.all) = (false, false, false, String::new(), vec![]);
                d.sort = (folder == Path::new(RECENT)).then(|| ("time".into(), false)); // The newest first.
                d.expanded.clear();
                d.watches.clear();
                let mut l = pane.view.list.borrow_mut();
                l.folder = folder.clone();
                if l.git.as_ref().is_some_and(|g| !folder.starts_with(&g.root)) { l.git = None }
                l.can_drag = !is_trash(&folder) && folder != Path::new(NETWORK);
                l.date_title = if is_trash(&folder) { "Date Deleted" } else if folder == Path::new(RECENT) { "Last Used" } else { "Date Modified" };
            }
            self.dress(pane);
            if self.is_front(pane) { self.hint() }
            thumbs::cancel();
            measure::cancel();
            pane.view.set_entries(vec![], "", false);
        }
        {
            let mut d = pane.data.borrow_mut();
            let tab = d.tab;
            d.tabs[tab].folder = folder;
        }
        self.show_tabs(pane);
        self.sync(pane);
        self.reload(pane);
    }

    /// Shows the state of the pane with the focus in the shared parts of the window.
    fn sync(&self, pane: &Rc<Pane>) {
        if !self.is_front(pane) {
            return;
        }
        let (folder, query, back, ahead) = {
            let d = pane.data.borrow();
            (d.folder.clone(), d.query.clone(), !d.back.is_empty(), !d.ahead.is_empty())
        };
        if self.search.text() != query {
            self.quiet.set(true);
            self.search.set_text(&query);
            self.quiet.set(false);
        }
        self.path.show(&folder);
        self.nav[0].set_sensitive(back);
        self.nav[1].set_sensitive(ahead);
        self.nav[2].set_sensitive(is_real(&folder) && folder != Path::new("/"));
        self.open_b.set_label(if is_trash(&folder) { "Restore" } else { "Open" });
        self.lists.iter().for_each(|l| l.mark(&folder));
        self.tree.follow(&folder);
        self.show_look();
        if let Some(t) = self.term.borrow().as_ref().filter(|_| is_real(&folder)) { t.go(&folder) }
    }

    pub fn go_back(self: &Rc<Self>) {
        let pane = self.pane();
        let to = {
            let mut d = pane.data.borrow_mut();
            let (to, now) = (d.back.pop(), d.folder.clone());
            if to.is_some() { d.ahead.push(now) }
            to
        };
        if let Some(to) = to { self.visit(&pane, &to, false) }
    }

    pub fn go_forward(self: &Rc<Self>) {
        let pane = self.pane();
        let to = {
            let mut d = pane.data.borrow_mut();
            let (to, now) = (d.ahead.pop(), d.folder.clone());
            if to.is_some() { d.back.push(now) }
            to
        };
        if let Some(to) = to { self.visit(&pane, &to, false) }
    }

    pub fn go_up(self: &Rc<Self>) {
        let folder = self.pane().folder();
        if is_real(&folder) && folder != Path::new("/") {
            self.show_in_folder(&folder);
        }
    }

    fn show_in_folder(self: &Rc<Self>, path: &Path) {
        let pane = self.pane();
        pane.data.borrow_mut().select = Some(HashSet::from([path.to_path_buf()]));
        self.go(&pane, parent(path));
    }

    fn went(self: &Rc<Self>, went: Went) {
        let pane = self.pane();
        match went {
            Went::To(p) => self.go(&pane, &p),
            Went::Tab(p) => self.new_tab(&pane, &p),
            Went::Drop(from, to, how) => return self.dropped(from, &to, how),
            Went::Left => self.path.show(&pane.folder()),
            Went::Typed(text) => self.path_entered(&pane, text.trim()),
        }
        self.pane().view.area.grab_focus();
    }

    fn path_entered(self: &Rc<Self>, pane: &Rc<Pane>, typed: &str) {
        if typed.trim_end_matches('/') == "trash:" {
            return self.go(pane, Path::new(TRASH));
        }
        let local = glib::filename_from_uri(typed).ok().map(|p| p.0);
        if typed.contains("://") && local.is_none() {
            return self.connect(typed);
        }
        let folder = pane.folder();
        let to = model::absolute(&folder, &local.unwrap_or_else(|| model::expand(typed)));
        if to == folder || typed.is_empty() {
            self.path.show(&folder);
        } else if self.is_dir(&to) {
            self.go(pane, &to);
        } else if exists(&to) || (self.is_admin() && self.ask(Op::Info(P(to.clone()))).is_ok()) {
            self.show_in_folder(&to);
        } else if dialogs::confirm(&self.win, "Create new directory?", &shown(&to), "Create", false) {
            match self.ask(Op::NewFolders(P(to.clone()))) {
                Ok(_) => self.go(pane, &to),
                Err(err) => pane.bad(&format!("Could not create the folder: {}", reason(&err))),
            }
        } else {
            self.path.show(&folder);
        }
    }

    fn changed_on_disk(self: &Rc<Self>, pane: &Rc<Pane>) {
        // Restarting a running timer would put the refresh off for as long as changes keep coming.
        if pane.data.borrow().deep || pane.waiting.replace(true) {
            return;
        }
        let w = self;
        glib::timeout_add_local_once(Duration::from_millis(300), clone!(@weak w, @weak pane => move || {
            pane.waiting.set(false);
            // A refresh would close the rename field or break off a drag, so wait until that is done.
            if pane.view.editing() || pane.view.pressed_now() {
                w.changed_on_disk(&pane);
            } else if w.panes().iter().any(|p| Rc::ptr_eq(p, &pane)) && !pane.data.borrow().deep {
                w.reload(&pane);
            }
        }));
    }

    /// Lists the folder again, and measures its folders again.
    pub fn refresh(self: &Rc<Self>) {
        let pane = self.pane();
        measure::forget(&pane.folder());
        self.reload(&pane);
    }

    /// Opens or closes a folder inside the list.
    pub fn expand(self: &Rc<Self>, pane: &Rc<Pane>, path: &Path) {
        let (w, open) = (self, !pane.data.borrow().expanded.contains(path));
        let watch = open.then(|| gio::File::for_path(path).monitor_directory(gio::FileMonitorFlags::WATCH_MOVES, gio::Cancellable::NONE).ok()).flatten();
        if let Some(watch) = &watch {
            watch.connect_changed(clone!(@weak w, @weak pane => move |_, _, _, _| w.changed_on_disk(&pane)));
        }
        {
            let mut d = pane.data.borrow_mut();
            if open { d.expanded.insert(path.into()); } else { d.expanded.remove(path); }
            match watch { Some(watch) => { d.watches.insert(path.into(), watch); } None => { d.watches.remove(path); } }
        }
        self.reload(pane);
    }

    /// Lists files below the folder that have the same content.
    pub fn find_twins(self: &Rc<Self>) {
        let pane = self.pane();
        if pane.blocked() { return }
        {
            let mut d = pane.data.borrow_mut();
            (d.deep, d.twins, d.sort) = (true, true, Some(("found".into(), false)));
        }
        pane.view.set_entries(vec![], "Comparing files...", false);
        self.reload(&pane);
    }

    /// Selects all files of each set but the first, to delete them.
    pub fn select_twins(&self) {
        let pane = self.pane();
        let mut seen = HashSet::new();
        let extra = pane.view.list.borrow().entries.iter().filter(|e| e.twin > 0 && !seen.insert(e.twin)).map(|e| e.path.clone()).collect();
        pane.view.select_paths(&extra);
    }

    /// Removes files that are gone from a list of equal files, as comparing all again takes long.
    fn prune_twins(&self, pane: &Rc<Pane>) {
        {
            let mut d = pane.data.borrow_mut();
            d.all.retain(|e| exists(&e.path));
            let mut count: HashMap<u32, u32> = HashMap::new();
            for e in &d.all { *count.entry(e.twin).or_default() += 1 }
            d.all.retain(|e| count[&e.twin] > 1);
        }
        self.refilter(pane);
    }

    /// The order of a list, and whether it is reversed.
    fn order(&self, pane: &Rc<Pane>) -> (String, bool) {
        {
            let d = pane.data.borrow();
            // The best results come first, until a heading is clicked.
            if d.live && d.deep { return d.sort.clone().unwrap_or(("found".into(), false)) }
        }
        pane.data.borrow().sort.clone().unwrap_or_else(|| { let l = pane.look(); (l.sort, l.invert) })
    }

    pub fn reload(self: &Rc<Self>, pane: &Rc<Pane>) {
        let job = pane.job.fetch_add(1, Relaxed) + 1;
        let (now, id, admin) = (pane.job.clone(), self.id, self.rights());
        let (folder, deep, twins, query, expanded) = {
            let d = pane.data.borrow();
            (d.folder.clone(), d.deep, d.twins, d.query.clone(), d.expanded.clone())
        };
        let (depth, hidden, tree) = state(|s| (s.depth, s.hidden, s.tree));
        /// Runs an action on the pane that asked, if it still waits for this listing.
        fn deliver(id: u64, job: u64, now: Arc<AtomicU64>, action: impl FnOnce(&Rc<Window>, &Rc<Pane>) + Send + 'static) {
            post(move || {
                let Some(w) = find(id).filter(|_| now.load(Relaxed) == job) else { return };
                if let Some(p) = w.panes().iter().find(|p| Arc::ptr_eq(&p.job, &now)) { action(&w, p) }
            });
        }
        if twins {
            std::thread::spawn(move || {
                let found = model::twins(&folder, hidden, &|| now.load(Relaxed) != job);
                deliver(id, job, now.clone(), move |w, p| {
                    let sets = found.last().map_or(0, |e| e.twin);
                    let mut seen = HashSet::new();
                    let extra: u64 = found.iter().filter(|e| !seen.insert(e.twin)).map(|e| e.size).sum();
                    p.data.borrow_mut().all = found;
                    w.refilter(p);
                    if sets == 0 { return p.say("No files have the same content") }
                    let text = format!("{} {} of equal files. The extra copies take {}.", commas(u64::from(sets)), if sets == 1 { "set" } else { "sets" }, format_size(extra));
                    p.toast.say(&text, false, false, Some(("Select Copies", Box::new(move || if let Some(w) = find(id) { w.select_twins() }))));
                });
            });
        } else if deep {
            let (inside, indexed) = (self.inside.get(), state(|s| s.indexed));
            let live = pane.data.borrow().live;
            if !live { pane.data.borrow_mut().all.clear() }
            // The index knows the names of what is not hidden in the home folder.
            let fast = indexed && !inside && !hidden && admin.is_none() && model::Matcher::new(&query).by_name() && folder.starts_with(glib::home_dir());
            std::thread::spawn(move || {
                let stop = || now.load(Relaxed) != job;
                if fast && index::ready(false) && (index::covers(&folder) || (index::refresh() && index::covers(&folder))) {
                    let look = || {
                        let Some((found, full)) = index::search(&folder, &query, &stop).filter(|_| !stop()) else { return false };
                        deliver(id, job, now.clone(), move |w, p| {
                            p.data.borrow_mut().all = found;
                            w.refilter(p);
                            if !live { w.tell_found(p, full) }
                        });
                        true
                    };
                    // What is known comes at once, and what changed since then a moment later.
                    if look() {
                        if index::refresh() && !stop() { look(); }
                        return;
                    }
                }
                if live { deliver(id, job, now.clone(), |_, p| p.data.borrow_mut().all.clear()) }
                let full = if let Some(a) = admin {
                    let Ok(Answer::Rows(rows, full)) = a.run(Op::Find { folder: P(folder), search: query, hidden, inside }, &stop) else { return };
                    deliver(id, job, now.clone(), move |w, p| {
                        p.data.borrow_mut().all = admin::entries(rows);
                        w.refilter(p);
                    });
                    full
                } else { model::find(&folder, &query, hidden, inside, &stop, &|batch| {
                    deliver(id, job, now.clone(), move |w, p| {
                        p.data.borrow_mut().all.extend(batch);
                        w.refilter(p);
                    });
                }) };
                if fast && !stop() { index::prepare() }
                deliver(id, job, now.clone(), move |w, p| if !live { w.tell_found(p, full) });
            });
        } else {
            let items = if is_real(&folder) || is_trash(&folder) || folder == Path::new(NETWORK) { vec![] } else { listed(&folder) };
            std::thread::spawn(move || {
                let stop = || now.load(Relaxed) != job;
                let plain = |e: Entries| (e, HashMap::new());
                let found = if is_trash(&folder) {
                    let listed = |(all, items): (Entries, Vec<Item>)| (all, items.into_iter().map(|i| (i.path.clone(), i)).collect());
                    match admin.map(|a| a.run(Op::Trashed, &stop)) {
                        None => Ok(listed(trash::list())),
                        Some(Ok(Answer::Trashed(rows, items))) => {
                            let mut all = admin::entries(rows);
                            for e in all.iter_mut().filter_map(Arc::get_mut) { e.hidden = false }
                            Ok(listed((all, items)))
                        }
                        Some(Ok(_)) => Err(ops::problem("No answer")),
                        Some(Err(err)) => Err(err),
                    }
                } else if folder == Path::new(NETWORK) {
                    let near = desktop::network().map_err(ops::problem);
                    near.map(|n| plain(n.into_iter().map(|(name, address)| Arc::new(Entry::remote(address.into(), name))).collect()))
                } else if !is_real(&folder) {
                    Ok(plain(items.into_iter().filter_map(|(path, time)| {
                        let mut e = Entry::new(path.clone(), base(&path).to_string_lossy().into_owned()).ok()?;
                        if time > 0 { e.mtime = time }
                        Some(Arc::new(e))
                    }).collect()))
                } else if let Some(a) = admin {
                    let open = if tree { wrap(expanded) } else { vec![] };
                    match a.run(Op::Scan { folder: P(folder.clone()), depth, hidden, expanded: open }, &stop) {
                        Ok(Answer::Rows(rows, _)) => Ok(plain(admin::entries(rows))),
                        // Network folders are closed to other users, even to an administrator.
                        Err(err) => model::scan(&folder, depth, hidden, &stop).map(plain).map_err(|_| err),
                        Ok(_) => Err(ops::problem("No answer")),
                    }
                } else if tree && depth == 0 && !expanded.is_empty() {
                    model::scan_tree(&folder, hidden, &expanded, &stop).map(plain)
                } else {
                    model::scan(&folder, depth, hidden, &stop).map(plain)
                };
                deliver(id, job, now.clone(), move |w, p| w.show_scan(p, found));
            });
        }
    }

    fn tell_found(&self, pane: &Rc<Pane>, full: bool) {
        let (id, more, n) = (self.id, if full { " (stopped at the limit)" } else { "" }, pane.data.borrow().all.len());
        pane.toast.say(&format!("Found {}{more}", plural(n)), false, false, Some(("Save Search", Box::new(move || if let Some(w) = find(id) { w.save_search() }))));
    }

    /// Asks Git about the files of a pane, in the background.
    fn ask_git(self: &Rc<Self>, pane: &Rc<Pane>) {
        let job = pane.asked.fetch_add(1, Relaxed) + 1;
        let (folder, id, now) = (pane.folder(), self.id, pane.asked.clone());
        if !state(|s| s.git) || !is_real(&folder) {
            pane.data.borrow_mut().repo = None;
            pane.view.list.borrow_mut().git = None;
            return;
        }
        std::thread::spawn(move || {
            let found = git::read(&folder, || now.load(Relaxed) != job);
            post(move || {
                let Some(w) = find(id).filter(|_| now.load(Relaxed) == job) else { return };
                if let Some(p) = w.panes().iter().find(|p| Arc::ptr_eq(&p.asked, &now)) { w.show_git(p, found) }
            });
        });
    }

    fn show_git(self: &Rc<Self>, pane: &Rc<Pane>, found: Option<git::Status>) {
        let root = found.as_ref().map(|g| g.root.clone());
        if pane.data.borrow().repo.as_ref().map(|r| &r.0) != root.as_ref() {
            let w = self;
            let watch = root.and_then(|r| {
                let watch = gio::File::for_path(r.join(".git")).monitor_directory(gio::FileMonitorFlags::NONE, gio::Cancellable::NONE).ok()?;
                let waiting = Rc::new(Cell::new(false));
                watch.connect_changed(clone!(@weak w, @weak pane => move |_, _, _, _| if !waiting.replace(true) {
                    glib::timeout_add_local_once(Duration::from_millis(500), clone!(@weak w, @weak pane, @strong waiting => move || {
                        waiting.set(false);
                        w.ask_git(&pane);
                    }));
                }));
                Some((r, watch))
            });
            pane.data.borrow_mut().repo = watch;
        }
        let new = found.map(Rc::new);
        if pane.view.list.borrow().git == new { return }
        pane.view.list.borrow_mut().git = new;
        pane.view.area.queue_draw();
        self.selection(pane);
    }

    fn show_scan(self: &Rc<Self>, pane: &Rc<Pane>, found: io::Result<(Entries, HashMap<PathBuf, Item>)>) {
        match found {
            Ok((all, trashed)) => {
                measure::recheck(&all);
                let mut d = pane.data.borrow_mut();
                (d.all, d.trashed) = (all, trashed);
            }
            Err(err) => {
                let folder = pane.folder();
                let near = folder.ancestors().find(|p| p.is_dir()).unwrap_or(Path::new("/"));
                if near != folder && is_real(&folder) && !self.is_dir(&folder) {
                    self.go(pane, near);
                    return pane.bad("That folder no longer exists");
                }
                pane.data.borrow_mut().all.clear();
                pane.view.list.borrow_mut().message_icon = "error";
                return pane.view.set_entries(vec![], &format!("Cannot open this folder: {}", reason(&err)), true);
            }
        }
        self.refilter(pane);
        self.ask_git(pane);
        let (offset, select, edit) = {
            let mut d = pane.data.borrow_mut();
            (d.offset.take(), d.select.take(), std::mem::take(&mut d.edit))
        };
        if let Some(select) = select.filter(|s| !s.is_empty()) {
            pane.view.select_paths(&select);
            let active = pane.view.list.borrow().active;
            if let Some(i) = active.filter(|_| edit) { pane.view.edit(i) }
        }
        if let Some(offset) = offset {
            let mut l = pane.view.list.borrow_mut();
            l.offset = offset;
            l.clamp();
        }
    }

    pub fn refilter(&self, pane: &Rc<Pane>) {
        let (sort, invert) = self.order(pane);
        let Look { mode, group, .. } = pane.look();
        let (entries, message, icon) = {
            let d = pane.data.borrow();
            let s = state(|s| s.clone());
            let tree = s.tree && mode == "list" && group.is_empty() && s.depth == 0 && !d.deep && is_real(&d.folder);
            let kinds = (s.filter && s.kinds.len() < KINDS.len()).then(|| s.kinds.iter().cloned().collect());
            let search = if d.deep && !d.twins { String::new() } else { d.query.clone() };
            let mut out = model::filter(&d.all, &Filter { kinds, search, days: self.days.get(), least: self.least.get() });
            if !tree { out.retain(|e| e.level == 0) }
            if sort == "size" && s.folders == "size" {
                for e in out.iter().filter(|e| e.is_dir) { e.total.store(measure::get(e, true).unwrap_or(0), Relaxed) }
            }
            model::sort(&mut out, &sort, invert, s.folders_first);
            if tree { out = model::nest(out) }
            let mut groups: Vec<(usize, String)> = vec![];
            if !group.is_empty() && !d.twins && mode != "columns" {
                let (today, flip) = (model::today(), invert && sort == group);
                let mut keyed: Vec<_> = out.into_iter().map(|e| {
                    let (rank, title) = model::group(&e, &group, today);
                    (if flip && title != "Folders" { u32::MAX - rank } else { rank }, title, e)
                }).collect();
                keyed.sort_by_key(|k| k.0);
                out = keyed.into_iter().enumerate().map(|(i, (_, title, e))| {
                    if groups.last().is_none_or(|g| g.1 != title) { groups.push((i, title)) }
                    e
                }).collect();
            }
            pane.view.next_groups.replace(groups);
            {
                let mut l = pane.view.list.borrow_mut();
                (l.tree, l.sort, l.invert) = (tree, sort, invert);
                l.expanded = d.expanded.clone();
            }
            let (message, icon) = if !d.all.is_empty() {
                (if d.query.is_empty() { "No items match the filter settings" } else { "No results match the search filter" }, "filter")
            } else if d.deep {
                (if d.twins { "No files have the same content" } else { "Nothing found yet" }, "viewzoom")
            } else if d.folder == Path::new(RECENT) {
                ("Files that you open appear here", "sorttime")
            } else if d.folder == Path::new(STARRED) {
                ("Star files and folders to find them here (Ctrl+B)", "solo_on")
            } else if d.folder == Path::new(NETWORK) {
                ("No computers were found. Ctrl+K connects to an address.", "network_drive")
            } else if is_trash(&d.folder) {
                ("The trash is empty", "trash")
            } else {
                ("This folder is empty", "file_folder_large")
            };
            (out, message, icon)
        };
        pane.view.list.borrow_mut().message_icon = icon;
        pane.view.set_entries(entries, message, true);
    }

    fn search_edited(self: &Rc<Self>, text: &str) {
        let pane = self.pane();
        let deep = {
            let mut d = pane.data.borrow_mut();
            d.query = text.into();
            // Typing filters equal files instead of leaving them, as they take a while to find.
            if d.live && !text.trim().is_empty() {
                d.deep = true;
                true
            } else if d.twins { false } else { std::mem::take(&mut d.deep) }
        };
        if deep { self.reload(&pane) } else { self.refilter(&pane) }
    }

    /// Goes to the home folder, where the search field finds everything while typing.
    pub fn search_home(self: &Rc<Self>) {
        let pane = self.pane();
        let home = glib::home_dir();
        if pane.folder() != home { self.go(&pane, &home) }
        if state(|s| s.indexed) {
            index::prepare();
            pane.data.borrow_mut().live = true;
        }
        self.hint();
        self.search.grab_focus();
        if !self.search.text().trim().is_empty() { self.search_edited(&self.search.text()) }
    }

    /// Tells in the search field what it does.
    fn hint(&self) {
        let live = self.pane().data.borrow().live;
        self.search.set_placeholder_text(Some(if self.inside.get() { "Search inside files" } else if live { "Search home folder" } else { "Search" }));
    }

    /// Searches all subfolders for the text in the search field.
    pub fn search_deep(self: &Rc<Self>) {
        let pane = self.pane();
        {
            let mut d = pane.data.borrow_mut();
            if d.query.trim().is_empty() || !is_real(&d.folder) {
                return;
            }
            if d.twins { d.sort = None }
            (d.deep, d.twins) = (true, false);
        }
        pane.view.set_entries(vec![], "Searching...", false);
        self.reload(&pane);
    }

    /// Keeps the current search in the sidebar.
    pub fn save_search(self: &Rc<Self>) {
        let pane = self.pane();
        let (folder, query) = { let d = pane.data.borrow(); (d.folder.clone(), d.query.trim().to_string()) };
        let Some(place) = folder.to_str().filter(|_| is_real(&folder)) else { pane.blocked(); return };
        if query.is_empty() { return pane.say("Type something in the search field first") }
        let start = format!("{query} in {}", title(&folder));
        let Some(name) = dialogs::ask(&self.win, "Save Search", "The search appears in the sidebar, and looks again each time.", "Save", &start, false, &[]) else { return };
        let name = name.trim().to_string();
        if name.is_empty() { return }
        let new = Search { name: name.clone(), folder: place.into(), query, inside: self.inside.get(), days: self.days.get(), least: self.least.get() };
        state(|s| {
            s.searches.retain(|s| s.name != name);
            s.searches.push(new);
        });
        windows().iter().for_each(|w| w.refresh_places(false));
        self.save();
    }

    pub fn open_search(self: &Rc<Self>, name: &str) {
        let Some(s) = state(|s| s.searches.iter().find(|s| s.name == name).cloned()) else { return };
        let (pane, folder) = (self.pane(), PathBuf::from(&s.folder));
        if !folder.is_dir() { return pane.bad(&format!("Folder not found: {}", shown(&folder))) }
        self.go(&pane, &folder);
        pane.data.borrow_mut().query = s.query;
        (self.inside.set(s.inside), self.days.set(s.days), self.least.set(s.least));
        self.apply_view();
        self.sync(&pane);
        self.search_deep();
    }

    // --- Tabs and windows -------------------------------------------------

    fn show_tabs(&self, pane: &Rc<Pane>) {
        pane.bar.folders.replace(pane.data.borrow().tabs.iter().map(|t| t.folder.clone()).collect());
        let (names, now) = {
            let d = pane.data.borrow();
            (d.tabs.iter().map(|t| title(&t.folder)).collect(), d.tab)
        };
        pane.bar.set(names, now, self.panes.borrow().len() > 1, self.is_front(pane));
    }

    fn keep_tab(&self, pane: &Rc<Pane>) {
        let selected = pane.view.selection().iter().map(|e| e.path.clone()).collect();
        let offset = Some(pane.view.list.borrow().offset);
        let mut d = pane.data.borrow_mut();
        let tab = d.tab;
        d.tabs[tab] = Tab { folder: d.folder.clone(), back: d.back.clone(), ahead: d.ahead.clone(), selected, offset };
    }

    fn add_tab(self: &Rc<Self>, pane: &Rc<Pane>, tab: Tab) {
        self.keep_tab(pane);
        let at = {
            let mut d = pane.data.borrow_mut();
            let at = d.tab + 1;
            d.tabs.insert(at, tab);
            at
        };
        self.load_tab(pane, at);
    }

    pub fn new_tab(self: &Rc<Self>, pane: &Rc<Pane>, folder: &Path) {
        self.add_tab(pane, Tab::at(folder));
    }

    pub fn pick_tab(self: &Rc<Self>, pane: &Rc<Pane>, i: usize) {
        if i != pane.data.borrow().tab {
            self.keep_tab(pane);
            self.load_tab(pane, i);
        }
    }

    /// The menu of a tab.
    pub fn tab_menu(self: &Rc<Self>, pane: &Rc<Pane>, i: usize) -> gtk::Menu {
        let (w, m, pane) = (self, Menu::default(), Rc::new(pane.clone()));
        let folder = Rc::new(pane.data.borrow().tabs[i].folder.clone());
        let many = pane.tabs() > 1;
        m.add("add", "New Tab", "Ctrl T", true, call!(w, w.new_tab(&w.pane(), &w.pane().folder())));
        m.add("duplicate", "Duplicate Tab", "", true, call!(w, folder => w.new_tab(&w.pane(), &folder)));
        m.add("window", "Move to New Window", "", many, call!(w, pane => {
            Window::open_new(Some(pane.data.borrow().tabs[i].folder.clone()), None);
            w.close_tab(&pane, i)
        }));
        m.line();
        m.add("x", "Close Tab", "Ctrl W", true, call!(w, pane => w.close_tab(&pane, i)));
        m.add("panel_close", "Close Other Tabs", "", many, call!(w, pane => {
            w.pick_tab(&pane, i);
            for other in (0..pane.tabs()).rev().filter(|o| *o != i) { w.close_tab(&pane, other) }
        }));
        m.at_pointer(&pane.bar.area);
        m.0
    }

    fn step_tab(self: &Rc<Self>, step: usize) {
        let pane = self.pane();
        let (tab, n) = { let d = pane.data.borrow(); (d.tab, d.tabs.len()) };
        self.pick_tab(&pane, (tab + n + step - 1) % n);
    }

    fn load_tab(self: &Rc<Self>, pane: &Rc<Pane>, i: usize) {
        let tab = {
            let mut d = pane.data.borrow_mut();
            d.tab = i;
            let mut tab = d.tabs[i].clone();
            if is_real(&tab.folder) && !self.is_dir(&tab.folder) {
                tab.folder = glib::home_dir();
            }
            d.folder = PathBuf::new();
            (d.back, d.ahead) = (tab.back.clone(), tab.ahead.clone());
            tab
        };
        self.visit(pane, &tab.folder, false);
        let mut d = pane.data.borrow_mut();
        d.select = Some(tab.selected);
        d.offset = tab.offset;
    }

    pub fn close_tab(self: &Rc<Self>, pane: &Rc<Pane>, i: usize) {
        if pane.tabs() == 1 {
            return if self.panes().len() > 1 { self.close_pane(pane) } else { self.win.close() };
        }
        self.keep_tab(pane);
        let next = {
            let mut d = pane.data.borrow_mut();
            let shut = d.tabs.remove(i);
            d.shut.push(shut);
            if i == d.tab { Some(i.min(d.tabs.len() - 1)) } else {
                if i < d.tab { d.tab -= 1 }
                None
            }
        };
        match next {
            Some(next) => self.load_tab(pane, next),
            None => self.show_tabs(pane),
        }
    }

    pub fn reopen_tab(self: &Rc<Self>) {
        let pane = self.pane();
        let tab = pane.data.borrow_mut().shut.pop();
        if let Some(tab) = tab { self.add_tab(&pane, tab) }
    }

    /// Whether the window may close. Saves the settings.
    fn closing(self: &Rc<Self>) -> bool {
        if self.busy.get() > 0 {
            self.pane().bad("Files are still being changed. Cancel that or wait, then close.");
            return false;
        }
        let busy = self.term.borrow().as_ref().is_some_and(|t| t.busy());
        if busy && !dialogs::confirm(&self.win, "Close the window?", "A program is still running in the terminal. Closing the window ends it.", "Close", true) {
            return false;
        }
        for p in self.panes() {
            p.job.fetch_add(1, Relaxed);
        }
        thumbs::cancel();
        let first = self.panes()[0].clone();
        self.keep_tab(&first);
        let tabs = first.data.borrow().tabs.iter().filter(|t| is_real(&t.folder))
            .filter_map(|t| t.folder.to_str().map(String::from)).collect();
        let big = self.win.is_maximized() || self.full_screen();
        let size = self.win.size();
        let back = self.details_back.get();
        state(|s| {
            s.details |= back;
            if !big { s.window = size }
            if !self.is_admin() { s.tabs = tabs }
        });
        self.save();
        // The helper ends with the last window that uses it, even if something still knows this window.
        self.admin.take();
        WINDOWS.with_borrow_mut(|all| all.retain(|w| w.id != self.id));
        if windows().is_empty() && gtk::main_level() > 0 {
            clipboard().store();
            gtk::main_quit();
        }
        true
    }

    pub fn save(&self) {
        if let Err(err) = state(|s| s.save()) {
            self.pane().bad(&format!("Could not save settings: {}", reason(&err)));
        }
    }

    fn full_screen(&self) -> bool {
        self.win.window().is_some_and(|w| w.state().contains(gdk::WindowState::FULLSCREEN))
    }

    fn toggle_full_screen(&self) {
        if self.full_screen() { self.win.unfullscreen() } else { self.win.fullscreen() }
    }

    /// Scrolls the sidebar to a row of the folder tree.
    fn show_in_tree(self: &Rc<Self>, y: f64, h: f64) {
        let w = self;
        // The sidebar gets its new size first.
        glib::timeout_add_local_once(Duration::from_millis(60), clone!(@weak w => move || {
            let bar = w.side.vadjustment();
            let Some((_, top)) = w.side.child().and_then(|c| w.tree.area.translate_coordinates(&c, 0, 0)) else { return };
            // The viewport's own coordinates already include how far it is scrolled.
            let at = f64::from(top) + bar.value() + y;
            bar.clamp_page((at - 2.0 * h).max(bar.lower()), at + 3.0 * h);
        }));
    }

    pub fn term(&self) -> Option<Rc<Term>> {
        self.term.borrow().clone()
    }

    /// Opens the terminal panel, or goes back to the files.
    pub fn toggle_terminal(self: &Rc<Self>) {
        let pane = self.pane();
        if let Some(t) = self.term() {
            if !t.widget.has_focus() { return t.widget.grab_focus() }
            if t.busy() && !dialogs::confirm(&self.win, "Close the terminal?", "A program is still running in it.", "Close", true) { return }
            return self.close_terminal();
        }
        if pane.blocked() { return }
        let id = self.id;
        let made = Term::new(&pane.folder(), move |folder| if let Some(w) = find(id) { w.go(&w.pane(), &folder) },
            move || if let Some(w) = find(id) { w.close_terminal() });
        let Some(t) = made else {
            pane.say("The terminal panel needs the package libvte-2.91-0. A terminal window was opened instead.");
            return self.terminal();
        };
        let high = state(|s| s.terminal);
        self.low.pack2(&t.holder, false, false);
        t.holder.set_size_request(-1, 80);
        t.holder.show_all();
        let all = self.low.allocated_height();
        self.low.set_position((all - high).max(all / 4));
        t.widget.grab_focus();
        self.term.replace(Some(t));
    }

    fn close_terminal(&self) {
        let Some(t) = self.term.take() else { return };
        let high = t.holder.allocated_height();
        state(|s| s.terminal = high.clamp(80, 1200));
        self.low.remove(&t.holder);
        self.pane().view.area.grab_focus();
    }

    /// Compares the two sides of a split view, two selected folders, or this folder with another one.
    pub fn compare(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen: Vec<PathBuf> = pane.view.selection().iter().filter(|e| e.is_dir).map(|e| e.path.clone()).collect();
        let sides: Vec<PathBuf> = self.panes().iter().map(|p| p.folder()).collect();
        let (left, right) = if let [a, b] = chosen.as_slice() {
            (a.clone(), b.clone())
        } else if sides.len() == 2 && sides[0] != sides[1] {
            (sides[0].clone(), sides[1].clone())
        } else {
            let left = if let [one] = chosen.as_slice() { one.clone() } else { pane.folder() };
            if !is_real(&left) { pane.blocked(); return }
            let Some(right) = self.pick_folder(&format!("Compare “{}” with", title(&left)), "Compare") else { return };
            (left, right)
        };
        if !is_real(&left) || !is_real(&right) { return pane.say("Only folders can be compared") }
        if let Some(plan) = dialogs::compare(&self.win, &left, &right) {
            let count = plan.iter().filter(|p| p.1 != sync::Act::Skip).count();
            self.start_job("Synchronizing", sync::run(left, right, plan), &format!("Synchronized {}", plural(count)), true, None);
        }
    }

    /// Sets tags, a rating and a comment for the selected items.
    pub fn edit_notes(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = paths(&pane.view.selection());
        let Some(first) = chosen.first().filter(|_| !pane.fixed()) else { return };
        let old = Notes::read(first);
        let Some(new) = dialogs::notes(&self.win, chosen.len(), &old) else { return };
        // Only what was changed is set, so that the other items keep the rest of theirs.
        let set = |p: &PathBuf| {
            let mut own = Notes::read(p);
            if new.tags != old.tags { own.tags = new.tags.clone() }
            if new.rating != old.rating { own.rating = new.rating }
            if new.comment != old.comment.trim() { own.comment = new.comment.clone() }
            own.write(p).err()
        };
        if let Some(err) = chosen.iter().filter_map(set).next_back() { pane.bad(&format!("Could not save the tags: {}", reason(&err))) }
        self.selection(&pane);
    }

    fn compare_files(self: &Rc<Self>) {
        if let [a, b] = self.pane().view.selection().as_slice() { dialogs::compare_files(&self.win, &a.path, &b.path) }
    }

    /// Cuts the selected file into parts.
    fn split_file(self: &Rc<Self>) {
        let pane = self.pane();
        let Some(e) = pane.view.current().filter(|_| !pane.fixed()) else { return };
        if let Some(size) = dialogs::split(&self.win, &e.name, e.size) {
            self.start_job("Splitting", self.work(Task::Split(P(e.path.clone()), size)), &format!("Split {}", e.name), true, None);
        }
    }

    /// Shows what is in an archive, without unpacking it.
    pub fn open_archive(self: &Rc<Self>, path: &Path) {
        let id = self.id;
        self.pane().toast.say("Opening the archive...", false, true, None);
        desktop::connect(&self.win, &desktop::archive_address(path), Box::new(move |r| {
            let Some(w) = find(id) else { return };
            if let Some(folder) = w.ended(r) {
                w.refresh_places(true);
                w.go(&w.pane(), &folder);
            }
        }));
    }

    /// Adds the user's own commands that fit all selected items.
    fn actions_menu(self: &Rc<Self>, m: &Menu, chosen: &Entries) {
        let w = self;
        for a in state(|s| s.actions.clone()) {
            let patterns: Vec<_> = a.patterns.split([' ', ';', ',']).filter(|p| !p.is_empty()).map(model::Matcher::new).collect();
            let fits = |e: &Entry| (if e.is_dir { a.folders } else { a.files }) && (patterns.is_empty() || patterns.iter().any(|p| p.test(&e.name.to_lowercase())));
            if !chosen.iter().all(|e| fits(e)) { continue }
            let a = Rc::new(a);
            m.add("play", &a.name, "", true, call!(w, a => {
                let pane = w.pane();
                let chosen = paths(&pane.view.selection());
                let folder = Some(pane.folder()).filter(|f| is_real(f)).or_else(|| chosen.first().map(|p| parent(p).into())).unwrap_or_default();
                if let Err(err) = desktop::run_action(&a.command, a.terminal, &folder, &chosen) { pane.bad(&format!("Could not run it: {}", reason(&err))) }
            }));
        }
    }

    /// Checks the files that a list such as SHA256SUMS names.
    pub fn verify(self: &Rc<Self>, list: &Path) {
        match sums::read(list) {
            Ok(entries) => {
                let count = plural(entries.len());
                self.start_job("Checking", sums::verify(list, entries), &format!("Checked {count}\tChecked {count}. Everything matches."), false, None);
            }
            Err(err) => self.pane().bad(&format!("Could not check: {}", reason(&err))),
        }
    }

    fn terminal(&self) {
        let pane = self.pane();
        if !pane.blocked() {
            if let Err(err) = desktop::terminal(&pane.folder(), &[]) {
                pane.bad(&format!("Could not open a terminal: {}", reason(&err)));
            }
        }
    }

    // --- Opening ----------------------------------------------------------

    /// Opens an entry, or the selection.
    pub fn open(self: &Rc<Self>, entry: Option<Arc<Entry>>) {
        let pane = self.pane();
        let chosen = entry.map_or_else(|| pane.view.selection(), |e| vec![e]);
        if chosen.is_empty() {
            return;
        }
        if is_trash(&pane.folder()) {
            return self.restore();
        }
        if let [one] = chosen.as_slice() {
            if !is_real(&one.path) { return self.connect(&one.path.to_string_lossy()) }
            if one.is_dir { return self.go(&pane, &one.path) }
        }
        let files: Entries = chosen.into_iter().filter(|e| !e.is_dir).collect();
        // Other apps have no administrator rights, so text files open in an editor here.
        if let (Some(a), [one]) = (self.rights(), files.as_slice()) {
            match self.edit_text(a, &one.path) {
                Ok(()) => return,
                Err(err) if std::fs::File::open(&one.path).is_err() => return pane.bad(&format!("Could not open {}: {}", one.name, reason(&err))),
                Err(_) => {}
            }
        }
        if files.len() > 10 && !dialogs::confirm(&self.win, &format!("Open {} files?", files.len()), "Each one opens in its default app.", "Open", false) {
            return;
        }
        for e in &files {
            if let Some(folder) = parent(&e.path).to_str() {
                state(|s| {
                    s.recent.retain(|r| r != folder);
                    s.recent.insert(0, folder.into());
                    s.recent.truncate(10);
                });
            }
            match desktop::open(&e.path) {
                Ok(()) => { gtk::RecentManager::default().map(|m| m.add_item(&desktop::uri(&e.path))); }
                Err(err) => pane.bad(&format!("Could not open {}: {}", e.name, err.message())),
            }
        }
        self.refresh_places(false);
        self.save();
    }

    /// Opens the selected folders in new tabs or windows.
    fn open_apart(self: &Rc<Self>, window: bool) {
        let pane = self.pane();
        for e in pane.view.selection().iter().filter(|e| e.is_dir && is_real(&e.path)).take(20) {
            if window { Window::open_new(Some(e.path.clone()), None); } else { self.new_tab(&pane, &e.path) }
        }
    }

    // --- Stars and labels -------------------------------------------------

    /// Stars items, or removes the star if all have one.
    pub fn star(self: &Rc<Self>, paths: &[PathBuf]) {
        let names: Vec<String> = paths.iter().filter(|p| is_real(p)).filter_map(|p| p.to_str().map(String::from)).collect();
        if names.is_empty() { return }
        let on = state(|s| {
            let on = !names.iter().all(|n| s.starred.contains(n));
            s.starred.retain(|p| !names.contains(p));
            if on { s.starred.extend(names.iter().cloned()) }
            on
        });
        self.pane().say(&format!("{} {}", if on { "Starred" } else { "Removed the star of" }, plural(names.len())));
        self.marked();
    }

    /// Gives items a coloured label. 0 removes it.
    pub fn set_label(self: &Rc<Self>, paths: &[PathBuf], label: u8) {
        state(|s| for p in paths.iter().filter(|p| is_real(p)).filter_map(|p| p.to_str()) {
            if label == 0 { s.labels.remove(p); } else { s.labels.insert(p.into(), label); }
        });
        self.marked();
    }

    /// Asks for a colour and an icon for the selected folders.
    pub fn edit_face(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen: Vec<_> = pane.view.selection().into_iter().filter(|e| e.is_dir && is_real(&e.path)).collect();
        let Some(first) = chosen.first() else { return };
        let old = faces::of(&first.path).map(|f| (*f).clone()).unwrap_or_default();
        let Some(new) = dialogs::face(&self.win, first, chosen.len(), &old) else { return };
        state(|s| for p in chosen.iter().filter_map(|e| e.path.to_str()) {
            if new.is_plain() { s.faces.remove(p); } else { s.faces.insert(p.into(), new.clone()); }
        });
        self.marked();
    }

    /// Asks for a size and a format for the selected pictures.
    pub fn convert_images(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = paths(&pane.view.selection());
        if chosen.is_empty() || pane.blocked() { return }
        let Some((side, ending, replace)) = dialogs::convert(&self.win, chosen.len()) else { return };
        let verb = format!("Converted {}", plural(chosen.len()));
        self.start_job("Converting", images::change(chosen, side, ending, replace), &verb, true, None);
    }

    pub fn turn_images(self: &Rc<Self>, turn: images::Turn) {
        let pane = self.pane();
        let chosen = paths(&pane.view.selection());
        if chosen.is_empty() || pane.blocked() { return }
        let verb = format!("Turned {}", plural(chosen.len()));
        self.start_job("Turning", images::turn(chosen, turn), &verb, true, None);
    }

    /// Saves and shows changed stars and labels everywhere.
    fn marked(&self) {
        self.save();
        for w in windows() {
            w.show_marks();
            w.refresh_places(false);
            for p in w.panes() {
                let folder = p.folder();
                if folder == Path::new(STARRED) || folder.to_string_lossy().starts_with(LABEL) { w.reload(&p) }
            }
        }
    }

    fn show_marks(&self) {
        state(|s| faces::set_all(s.faces.iter()));
        let marks: Rc<HashMap<PathBuf, (u8, bool)>> = Rc::new(state(|s| {
            let mut out: HashMap<PathBuf, (u8, bool)> = s.labels.iter().map(|(p, l)| (p.into(), (*l, false))).collect();
            for p in &s.starred { out.entry(p.into()).or_default().1 = true }
            out
        }));
        for p in self.panes() {
            p.view.list.borrow_mut().marks = marks.clone();
            p.view.area.queue_draw();
        }
    }

    /// Keeps stars and labels on items that a job moved, and forgets old folder sizes.
    fn follow(&self, steps: &[Step]) {
        let mut any = false;
        for step in steps {
            match step {
                Step::Move(from, to) => {
                    any |= state(|s| s.moved(from, to));
                    measure::forget(from);
                    measure::forget(to);
                }
                Step::Create(path) => measure::forget(path),
                Step::Trash(item) => measure::forget(&item.original),
            }
        }
        if any { self.marked() }
        redraw(); // Counts of folders can have changed.
    }

    fn name_entered(self: &Rc<Self>) {
        let (pane, text) = (self.pane(), self.name.text());
        let chosen = pane.view.selection();
        if chosen.len() > 1 || chosen.first().is_some_and(|e| e.name == text.as_str()) {
            return self.open(None);
        }
        let folder = pane.folder();
        if text.trim().is_empty() || !is_real(&folder) {
            return;
        }
        let path = model::absolute(&folder, &model::expand(text.trim()));
        match Entry::new(path.clone(), base(&path).to_string_lossy().into_owned()) {
            Ok(e) => self.open(Some(Arc::new(e))),
            Err(_) => pane.bad(&format!("“{text}” is not in this folder")),
        }
    }

    // --- Changing files ---------------------------------------------------

    /// Finishes a quick operation that made one new item.
    fn created(self: &Rc<Self>, made: io::Result<PathBuf>, edit: bool) {
        let pane = self.pane();
        match made {
            Ok(made) => {
                self.remember(vec![Step::Create(made.clone())]);
                {
                    let mut d = pane.data.borrow_mut();
                    (d.select, d.edit) = (Some(HashSet::from([made])), edit);
                }
                pane.view.area.grab_focus();
                self.reload(&pane);
            }
            Err(err) => pane.bad(&format!("Could not create it: {}", reason(&err))),
        }
    }

    pub fn new_folder(self: &Rc<Self>) {
        let pane = self.pane();
        if !pane.blocked() { self.created(self.make(Op::NewFolder(P(pane.folder()), "New Folder".into())), true) }
    }

    fn new_file(self: &Rc<Self>, template: Option<&Path>) {
        let pane = self.pane();
        if pane.blocked() { return }
        let data = template.map_or(Ok(vec![]), std::fs::read);
        let name = template.map_or_else(|| "New File.txt".into(), base);
        self.created(data.and_then(|d| self.make(Op::New(P(pane.folder()), P(name.into()), content(d)))), true);
    }

    /// Puts the selected items in a new folder.
    pub fn gather(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = paths(&pane.view.selection());
        if !chosen.is_empty() && !pane.blocked() {
            pane.data.borrow_mut().edit = true;
            let verb = format!("Moved {} into a new folder", plural(chosen.len()));
            self.start_job("Moving", self.work(Task::Gather(wrap(chosen), P(pane.folder()))), &verb, true, None);
        }
    }

    pub fn select_matching(&self) {
        let pane = self.pane();
        let note = "Part of a name, or a pattern such as *.png";
        if let Some(text) = dialogs::ask(&self.win, "Select Matching", note, "Select", "", false, &[]).filter(|t| !t.trim().is_empty()) {
            pane.view.select_matching(&model::Matcher::new(&text));
            pane.say(&format!("Selected {}", plural(pane.view.selection().len())));
        }
    }

    fn pick_folder(&self, title: &str, action: &str) -> Option<PathBuf> {
        let places: Vec<Place> = [1, 0, 2].iter().flat_map(|&i| self.lists[i].places.borrow().clone())
            .filter(|p| p.path.starts_with("/")).collect();
        let folder = Some(self.pane().folder()).filter(|f| is_real(f)).unwrap_or_else(glib::home_dir);
        dialogs::pick_folder(&self.win, title, action, &folder, &places)
    }

    fn send_to(self: &Rc<Self>, moving: bool) {
        let pane = self.pane();
        let chosen = paths(&pane.view.selection());
        if !chosen.is_empty() && !pane.fixed() {
            let word = if moving { "Move" } else { "Copy" };
            if let Some(target) = self.pick_folder(&format!("{word} {} to", plural(chosen.len())), word) {
                self.transfer(chosen, &target, moving);
            }
        }
    }

    pub fn start_rename(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = pane.view.selection();
        if chosen.is_empty() || pane.fixed() {
            return;
        }
        if chosen.len() == 1 {
            let at = pane.view.list.borrow().selected.iter().position(|on| *on);
            if let Some(i) = at { pane.view.edit(i) }
            return;
        }
        let Some(pairs) = dialogs::batch_rename(&self.win, paths(&chosen)) else { return };
        let all = pairs.iter().map(|(p, n)| (P(p.clone()), P(n.into()))).collect();
        match self.ask(Op::RenameMany(all)) {
            Ok(moves) => {
                if let Answer::Moves(moves) = moves { self.remember(moves.into_iter().map(|(a, b)| Step::Move(a.0, b.0)).collect()) }
                pane.data.borrow_mut().select = Some(pairs.iter().map(|(p, n)| p.with_file_name(n)).collect());
                pane.say(&format!("Renamed {}", plural(pairs.len())));
            }
            Err(err) => pane.bad(&format!("Nothing was renamed: {}", reason(&err))),
        }
        self.reload(&pane);
    }

    /// Runs a job with a progress row. `verb` is used in the closing message. After a tab, it can have
    /// another text for when all went well. `after` is where the
    /// steps of an undo or redo go in the history.
    pub fn start_job(self: &Rc<Self>, title: &str, work: Work, verb: &str, undoable: bool, after: Option<(usize, bool)>) {
        self.start_carrying(title, work, verb, undoable, after, None);
    }

    fn start_carrying(self: &Rc<Self>, title: &str, work: Work, verb: &str, undoable: bool, after: Option<(usize, bool)>, record: Option<Record>) {
        let id = self.id;
        let mut job = Job::default();
        job.ask = Some(Box::new(move |source, target| {
            let (send, answer) = mpsc::channel();
            let (source, target) = (source.to_path_buf(), target.to_path_buf());
            post(move || if let Some(w) = find(id) {
                let _ = send.send(dialogs::conflict(&w.win, &source, &target));
            });
            answer.recv().unwrap_or((Choice::Cancel, true))
        }));
        let (verb, well) = verb.split_once('\t').unwrap_or((verb, verb));
        let (row, pane, verb, well, w) = (JobRow::new(title, job.progress.clone()), self.pane(), verb.to_string(), well.to_string(), self.clone());
        self.job_box.add(&row.row);
        self.busy.set(self.busy.get() + 1);
        let row = Rc::new(row);
        let shown = row.clone();
        let run = move || {
            let started = std::time::Instant::now();
            let record = record.map(Rc::new);
            if let Some(r) = record.as_ref().filter(|_| !w.is_admin()) {
                // Short copies are over before it is worth writing them down.
                let r = Rc::downgrade(r);
                glib::timeout_add_local_once(Duration::from_secs(2), move || if let Some(r) = r.upgrade() { let _ = r.write(); });
            }
            background(move || { job.run(work); job }, move |job| {
            w.busy.set(w.busy.get() - 1);
            row.done();
            end_turn();
            let Some(job) = job else { return pane.bad("Something went wrong inside the app. Please check the files.") };
            let has_steps = !job.steps.is_empty();
            if let Some(record) = record.and_then(Rc::into_inner) {
                if job.broken && !job.cancelled {
                    if !w.is_admin() { let _ = record.write(); }
                    w.offer(record, job.errors.first().cloned());
                } else {
                    record.done();
                }
            }
            if started.elapsed() > Duration::from_secs(5) && !job.cancelled && !windows().iter().any(|w| w.win.is_active()) {
                crate::bus::notify(&verb, job.errors.first().map_or("", |e| e));
            }
            if let Some(first) = job.errors.first() {
                let more = if job.errors.len() > 1 { format!(" (and {} more)", job.errors.len() - 1) } else { String::new() };
                pane.bad(&format!("{verb} with problems. {first}{more}"));
            } else if job.cancelled {
                pane.say("Cancelled");
            } else {
                let undo: Option<(&str, Box<dyn Fn()>)> = (undoable && has_steps)
                    .then(|| ("Undo", Box::new(move || if let Some(w) = find(id) { w.step_back(true) }) as Box<dyn Fn()>));
                pane.toast.say(&well, false, false, undo);
            }
            if has_steps {
                match after {
                    Some((list, admin)) => {
                        w.follow(&job.steps);
                        HISTORY.with_borrow_mut(|h| h[list].push((job.steps, admin)));
                    }
                    None if undoable => w.remember(job.steps),
                    None => w.follow(&job.steps),
                }
            }
            for p in w.panes() {
                let made: HashSet<_> = job.made.iter().filter(|m| parent(m) == p.folder()).cloned().collect();
                if !made.is_empty() { p.data.borrow_mut().select = Some(made) }
            }
            for w in windows() {
                w.panes().iter().for_each(|p| if p.data.borrow().twins { w.prune_twins(p) } else { w.reload(p) });
            }
            });
        };
        let turn: Turn = Rc::new(RefCell::new(Some(Box::new(run))));
        if state(|s| s.queue) && RUNNING.get() > 0 {
            let bar = shown.row.clone();
            shown.wait(clone!(@strong turn, @weak shown => move || {
                WAITING.with_borrow_mut(|w| w.retain(|t| t.1 != shown.row));
                shown.start();
                start_turn(&turn)
            }), clone!(@weak bar => move || earlier(&bar)));
            // Once it is its turn, the row shows the progress.
            let ready: Turn = Rc::new(RefCell::new(Some(Box::new(move || {
                RUNNING.set(RUNNING.get() - 1); // Counted when the job itself starts.
                shown.start();
                start_turn(&turn);
            }))));
            WAITING.with_borrow_mut(|w| w.push((ready, bar)));
        } else {
            start_turn(&turn);
        }
    }

    fn remember(&self, steps: Vec<Step>) {
        if steps.is_empty() { return }
        self.follow(&steps);
        HISTORY.with_borrow_mut(|h| {
            h[0].push((steps, self.is_admin()));
            if h[0].len() > 50 { h[0].remove(0); }
            h[1].clear();
        });
    }

    /// Undoes or redoes the last change.
    pub fn step_back(self: &Rc<Self>, undo: bool) {
        let (pane, from, word) = (self.pane(), usize::from(!undo), if undo { "undo" } else { "redo" });
        if windows().iter().any(|w| w.busy.get() > 0) {
            return pane.say("Wait for the running task to finish first");
        }
        match HISTORY.with_borrow_mut(|h| h[from].pop()) {
            None => pane.say(&format!("Nothing to {word}")),
            Some((steps, by_admin)) => {
                let work = match admin::current().filter(|_| by_admin) {
                    Some(a) => a.work(Task::Undo(steps)),
                    None if by_admin => {
                        HISTORY.with_borrow_mut(|h| h[from].push((steps, true)));
                        return pane.bad(&format!("An administrator made this change. Open a folder as administrator to {word} it."));
                    }
                    None => jobs::undo(steps),
                };
                let (title, verb) = if undo { ("Undo...", "Undone") } else { ("Redo...", "Redone") };
                self.start_job(title, work, verb, false, Some((1 - from, by_admin)));
            }
        }
    }

    fn what(chosen: &Entries) -> String {
        if let [one] = chosen.as_slice() { format!("“{}”", one.name) } else { plural(chosen.len()) }
    }

    pub fn delete(self: &Rc<Self>) {
        let pane = self.pane();
        if is_trash(&pane.folder()) {
            return self.delete_forever();
        }
        let chosen = pane.view.selection();
        let note = format!("{} will be moved to the trash.", Self::what(&chosen));
        if !chosen.is_empty() && (!state(|s| s.confirm) || dialogs::confirm(&self.win, "Delete selected files?", &note, "Delete", false)) {
            self.trash(paths(&chosen));
        }
    }

    fn trash(self: &Rc<Self>, paths: Vec<PathBuf>) {
        let verb = format!("Moved {} to the {}trash", plural(paths.len()), if self.is_admin() { "administrator's " } else { "" });
        self.start_job("Moving to the trash", self.work(Task::Trash(wrap(paths))), &verb, true, None);
    }

    pub fn delete_forever(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = pane.view.selection();
        let note = format!("{} will be gone for good. This cannot be undone.", Self::what(&chosen));
        if chosen.is_empty() || !dialogs::confirm(&self.win, "Delete permanently?", &note, "Delete Permanently", true) {
            return;
        }
        let work = self.work(if is_trash(&pane.folder()) { Task::DeleteItems(self.trashed(&chosen)) } else { Task::Delete(wrap(paths(&chosen))) });
        self.start_job("Deleting", work, &format!("Deleted {}", plural(chosen.len())), false, None);
    }

    fn trashed(&self, chosen: &Entries) -> Vec<Item> {
        let pane = self.pane();
        let d = pane.data.borrow();
        chosen.iter().filter_map(|e| d.trashed.get(&e.path).cloned()).collect()
    }

    pub fn restore(self: &Rc<Self>) {
        let items = self.trashed(&self.pane().view.selection());
        if !items.is_empty() {
            let verb = format!("Restored {}", plural(items.len()));
            self.start_job("Restoring", self.work(Task::Restore(items)), &verb, true, None);
        }
    }

    pub fn empty_trash(self: &Rc<Self>) {
        let items = if !self.is_admin() { trash::items() } else {
            match self.ask(Op::Trashed) { Ok(Answer::Trashed(_, items)) => items, _ => vec![] }
        };
        if items.is_empty() {
            return self.pane().say("The trash is already empty");
        }
        let note = format!("{} will be gone for good. This cannot be undone.", plural(items.len()));
        if dialogs::confirm(&self.win, "Empty the trash?", &note, "Empty Trash", true) {
            self.start_job("Emptying the trash", self.work(Task::DeleteItems(items)), "Emptied the trash", false, None);
        }
    }

    pub fn transfer(self: &Rc<Self>, paths: Vec<PathBuf>, folder: &Path, moving: bool) {
        let (title, verb) = if moving { ("Moving", "Moved") } else { ("Copying", "Copied") };
        let verb = format!("{verb} {}", plural(paths.len()));
        let left = Left { paths: wrap(paths), folder: P(folder.into()), moving };
        self.carry(title, &verb, Record::new(left), false);
    }

    /// Copies or moves, and keeps in mind what to do if that is cut off.
    fn carry(self: &Rc<Self>, title: &str, verb: &str, record: Record, resume: bool) {
        let Left { paths, folder, moving } = record.left.clone();
        let work = self.work(Task::Transfer(paths, folder, moving, state(|s| s.verify), resume));
        self.start_carrying(title, work, verb, true, None, Some(record));
    }

    /// Shows a copy that was cut off, to go on with it or to forget it.
    fn offer(self: &Rc<Self>, record: Record, why: Option<String>) {
        let id = self.id;
        let left = record.left.clone();
        let what = if let [one] = left.paths.as_slice() { base(&one.0).to_string_lossy().into_owned() } else { plural(left.paths.len()) };
        let title = format!("{} {what} to “{}” was cut off{}", if left.moving { "Moving" } else { "Copying" }, title(&left.folder.0), why.map_or(String::new(), |w| format!(". {w}")));
        let (record, holder) = (Rc::new(RefCell::new(Some(record))), Rc::new(RefCell::new(None::<gtk::Box>)));
        let gone = clone!(@strong holder => move || if let Some(row) = holder.take() {
            // SAFETY: the row belongs to this function, and nothing uses it afterwards.
            unsafe { row.destroy() }
        });
        let go_on = clone!(@strong record, @strong gone => move || {
            let Some(w) = find(id) else { return };
            let ready = record.borrow().as_ref().map(|r| (w.is_dir(&r.left.folder.0), w.is_admin() || r.left.moving || r.left.paths.iter().any(|p| exists(&p.0))));
            match ready {
                None => {}
                Some((false, _)) => w.pane().bad("The target folder is not there. Connect the drive or the server first."),
                Some((_, false)) => w.pane().bad("The original files are not there. Connect their drive first."),
                Some(_) => if let Some(r) = record.take() {
                    gone();
                    let verb = format!("{} {}", if r.left.moving { "Moved" } else { "Copied" }, plural(r.left.paths.len()));
                    w.carry("Resuming", &verb, r, true);
                }
            }
        });
        let forget = clone!(@strong gone => move || if let Some(r) = record.take() {
            gone();
            r.done();
            std::thread::spawn({
                let (paths, folder) = (admin::plain(r.left.paths.clone()), r.left.folder.0.clone());
                move || jobs::clean_parts(&paths, &folder)
            });
        });
        let row = JobRow::stopped(&title, go_on, forget);
        self.job_box.add(&row);
        holder.replace(Some(row));
    }

    pub fn duplicate(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = paths(&pane.view.selection());
        if !chosen.is_empty() && !pane.blocked() { self.transfer(chosen, &pane.folder(), false) }
    }

    fn links(self: &Rc<Self>, paths: Vec<PathBuf>, folder: &Path) {
        let verb = format!("Linked {}", plural(paths.len()));
        self.start_job("Linking", self.work(Task::Links(wrap(paths), P(folder.into()))), &verb, true, None);
    }

    pub fn dropped(self: &Rc<Self>, mut paths: Vec<PathBuf>, folder: &Path, action: DragAction) {
        if is_trash(folder) {
            if !paths.is_empty() { self.trash(paths) }
            return;
        }
        if folder == Path::new(STARRED) {
            let known = state(|s| s.starred.clone());
            paths.retain(|p| !known.iter().any(|k| Path::new(k) == p));
            return self.star(&paths);
        }
        if let Some(i) = folder.to_str().and_then(|f| f.strip_prefix(LABEL)).and_then(|f| LABELS.iter().position(|l| l.0 == f)) {
            return self.set_label(&paths, i as u8 + 1);
        }
        if action == DragAction::ASK {
            let (w, folder) = (self, folder.to_path_buf());
            // The drag has to end before a dialog can open.
            glib::idle_add_local_once(clone!(@weak w => move || {
                if let Some(how) = dialogs::drop_choice(&w.win, paths.len(), &folder) { w.dropped(paths, &folder, how) }
            }));
            return;
        }
        paths.retain(|p| p != folder && !(action == DragAction::MOVE && parent(p) == folder));
        if paths.is_empty() || !folder.starts_with("/") {
            return;
        }
        if action == DragAction::LINK { self.links(paths, folder) } else { self.transfer(paths, folder, action == DragAction::MOVE) }
    }

    pub fn compress(self: &Rc<Self>) {
        let pane = self.pane();
        let chosen = pane.view.selection();
        if chosen.is_empty() || pane.blocked() {
            return;
        }
        let name = if let [one] = chosen.as_slice() { ops::split_name(&base(&one.path)).0.to_string_lossy().into_owned() } else { "Archive".into() };
        if let Some((name, password)) = dialogs::compress(&self.win, &name) {
            let work = self.work(Task::Compress(wrap(paths(&chosen)), P(pane.folder().join(&name)), password));
            self.start_job("Compressing", work, &format!("Created {name}"), true, None);
        }
    }

    pub fn extract(self: &Rc<Self>, folder: Option<PathBuf>) {
        for e in self.pane().view.selection().iter().filter(|e| !e.is_dir && archives::can_extract(&e.path)) {
            let mut password = String::new();
            if archives::locked(&e.path) {
                match dialogs::ask(&self.win, "Password Needed", &format!("“{}” is locked.", e.name), "Extract", "", true, &[]) {
                    Some(text) => password = text,
                    None => continue,
                }
            }
            let to = folder.clone().unwrap_or_else(|| parent(&e.path).into());
            self.start_job("Extracting", self.work(Task::Extract(P(e.path.clone()), P(to), password)), &format!("Extracted {}", e.name), true, None);
        }
    }

    pub fn properties(self: &Rc<Self>) {
        let pane = self.pane();
        let (folder, mut chosen) = (pane.folder(), pane.view.selection());
        if chosen.is_empty() {
            match Entry::new(folder.clone(), base(&folder).to_string_lossy().into_owned()) {
                Ok(e) => chosen = vec![Arc::new(e)],
                Err(_) => return,
            }
        }
        let place = self.trashed(&chosen).first().map(|i| parent(&i.original).to_path_buf());
        dialogs::properties(self, chosen, place);
        self.reload(&pane);
    }

    pub fn quick_look(self: &Rc<Self>) {
        let pane = self.pane();
        if pane.view.current().is_none() { pane.view.key(gdk::keys::constants::Home, Mods::empty()); }
        if pane.view.current().is_some() && dialogs::quick_look(&self.win, &pane.view) { self.open(None) }
    }

    fn open_with(&self) {
        let pane = self.pane();
        let files: Entries = pane.view.selection().into_iter().filter(|e| !e.is_dir).collect();
        let Some(first) = files.first() else { return };
        let mime = desktop::mime(&first.path);
        if let Some((app, always)) = dialogs::open_with(&self.win, &first.name, &mime) {
            let saved = if always { app.set_as_default_for_type(&mime) } else { Ok(()) };
            if let Err(err) = saved.and_then(|()| desktop::launch(&app, &paths(&files))) {
                pane.bad(&format!("Could not open it: {}", err.message()));
            }
        }
    }

    // --- Clipboard --------------------------------------------------------

    pub fn copy(&self, cut: bool) {
        let pane = self.pane();
        let chosen = pane.view.selection();
        if chosen.is_empty() {
            return;
        }
        let uris: Vec<String> = chosen.iter().map(|e| desktop::uri(&e.path)).collect();
        let text = chosen.iter().map(|e| shown(&e.path)).collect::<Vec<_>>().join("\n");
        let none = gtk::TargetFlags::empty();
        let kinds = [(CUT_FORMAT, 0), ("text/uri-list", 1), ("UTF8_STRING", 2), ("text/plain;charset=utf-8", 2)]
            .map(|(name, i)| gtk::TargetEntry::new(name, none, i));
        let marked = format!("{}\n{}", if cut { "cut" } else { "copy" }, uris.join("\n"));
        clipboard().set_with_data(&kinds, move |_, data, kind| {
            match kind {
                0 => data.set(&data.target(), 8, marked.as_bytes()),
                1 => { data.set_uris(&uris.iter().map(String::as_str).collect::<Vec<_>>()); }
                _ => { data.set_text(&text); }
            };
        });
        // SAFETY: the clipboard is valid. No list means that everything on it can be kept after closing.
        unsafe { gtk::ffi::gtk_clipboard_set_can_store(clipboard().as_ptr(), std::ptr::null(), 0) };
        pane.say(&format!("{} {}", if cut { "Cut" } else { "Copied" }, plural(chosen.len())));
    }

    /// The copied files, and whether they were cut.
    fn copied(&self) -> (Vec<PathBuf>, bool) {
        if let Some(data) = clipboard().wait_for_contents(&gdk::Atom::intern(CUT_FORMAT)) {
            return read_copied(&data.data());
        }
        (clipboard().wait_for_uris().iter().filter_map(|u| glib::filename_from_uri(u).ok()).map(|p| p.0).collect(), false)
    }

    /// Fades files that were cut, also those cut in other apps.
    fn mark_cut(&self) {
        let id = self.id;
        clipboard().request_contents(&gdk::Atom::intern(CUT_FORMAT), move |_, data| {
            let (paths, cut) = read_copied(&data.data());
            let Some(w) = find(id) else { return };
            for p in w.panes() {
                p.view.list.borrow_mut().cut = if cut { paths.iter().cloned().collect() } else { HashSet::new() };
                p.view.area.queue_draw();
            }
        });
    }

    pub fn paste(self: &Rc<Self>) {
        let pane = self.pane();
        if pane.blocked() {
            return;
        }
        let (paths, cut) = self.copied();
        let folder = pane.folder();
        if !paths.is_empty() {
            self.transfer(paths, &folder, cut);
            if cut { clipboard().clear() }
        } else if let Some(image) = clipboard().wait_for_image() {
            let data = image.save_to_bufferv("png", &[]).map_err(|e| ops::problem(e.message()));
            self.created(data.and_then(|d| ops::save_new(&folder, "Pasted Image.png".as_ref(), &d)), true);
        } else if let Some(text) = clipboard().wait_for_text().filter(|t| !t.is_empty()) {
            self.created(ops::save_new(&folder, "Pasted Text.txt".as_ref(), text.as_bytes()), true);
        } else {
            pane.say("There is nothing to paste");
        }
    }

    pub fn paste_links(self: &Rc<Self>) {
        let (pane, paths) = (self.pane(), self.copied().0);
        if !paths.is_empty() && !pane.blocked() { self.links(paths, &pane.folder()) }
    }

    // --- Drives and network -----------------------------------------------

    /// Shows how a slow desktop action ended. An empty error was already handled there.
    fn ended<T>(&self, result: Result<T, String>) -> Option<T> {
        let pane = self.pane();
        match result {
            Ok(value) => { pane.toast.hide(); return Some(value) }
            Err(why) if why.is_empty() => pane.toast.hide(),
            Err(why) => pane.bad(&format!("That did not work: {why}")),
        }
        None
    }

    fn place(self: &Rc<Self>, path: &Path) {
        let (id, pane) = (self.id, self.pane());
        if path.to_string_lossy().starts_with("volume:") {
            pane.toast.say("Mounting...", false, true, None);
            desktop::mount(&self.win, path, Box::new(move |r| {
                let Some(w) = find(id) else { return };
                if let Some(folder) = w.ended(r) {
                    w.refresh_places(true);
                    w.go(&w.pane(), &folder);
                }
            }));
        } else {
            self.go(&pane, path);
            pane.view.area.grab_focus();
        }
    }

    fn connect(self: &Rc<Self>, address: &str) {
        let (id, address) = (self.id, hide_password(address));
        self.path.show(&self.pane().folder());
        self.pane().toast.say(&format!("Connecting to {address}..."), false, true, None);
        let kept = address.clone();
        desktop::connect(&self.win, &address, Box::new(move |r| {
            let Some(w) = find(id) else { return };
            if let Some(folder) = w.ended(r) {
                state(|s| {
                    s.servers.retain(|a| *a != kept);
                    s.servers.insert(0, kept);
                    s.servers.truncate(10);
                });
                w.save();
                w.refresh_places(true);
                w.go(&w.pane(), &folder);
            }
        }));
    }

    pub fn ask_server(self: &Rc<Self>) {
        let known = state(|s| s.servers.clone());
        let note = "Type an address, such as smb://server/share, sftp://user@server or dav://server/path";
        let first = known.first().cloned().unwrap_or_default();
        let Some(text) = dialogs::ask(&self.win, "Connect to Server", note, "Connect", &first, false, &known) else { return };
        match text.trim() {
            "" => {}
            text if text.contains("://") => self.connect(text),
            _ => self.pane().bad("The address must start with a type, such as smb:// or sftp://"),
        }
    }

    /// Unmounts a drive or network folder, and powers a drive off with `eject`.
    fn leave_drive(self: &Rc<Self>, path: &Path, eject: bool) {
        for w in windows() {
            for p in w.panes().iter().filter(|p| p.folder().starts_with(path)) {
                w.go(p, &glib::home_dir()); // An open folder would keep the drive busy.
            }
        }
        let (id, network) = (self.id, path.to_string_lossy().contains("/gvfs/"));
        let words = if network { ("Disconnecting...", "Disconnected") } else if eject { ("Ejecting...", "It is safe to remove the drive") } else { ("Unmounting...", "Unmounted") };
        self.pane().toast.say(words.0, false, true, None);
        desktop::unmount(&self.win, path, eject, Box::new(move |r| {
            let Some(w) = find(id) else { return };
            if w.ended(r).is_some() { w.pane().say(words.1) }
            w.refresh_places(true);
        }));
    }

    fn side(self: &Rc<Self>, list: &str, event: Side) {
        let pane = self.pane();
        let local = |p: &Path| !p.to_string_lossy().starts_with("volume:");
        if list == "Searches" {
            let (Side::Go(path) | Side::Tab(path) | Side::Menu(path)) = &event else { return };
            let name = Rc::new(path.to_string_lossy().trim_start_matches("search:").to_string());
            if let Side::Menu(_) = event {
                let (w, m) = (self, Menu::default());
                m.add("viewzoom", "Search", "", true, call!(w, name => w.open_search(&name)));
                m.add("remove", "Remove Search", "", true, call!(w, name => {
                    state(|s| s.searches.retain(|s| s.name != *name));
                    windows().iter().for_each(|w| w.refresh_places(false));
                    w.save()
                }));
                return m.at_pointer(&self.side);
            }
            if let Side::Tab(_) = event { self.new_tab(&pane, &pane.folder()) }
            return self.open_search(&name);
        }
        match event {
            Side::Go(p) => self.place(&p),
            Side::Tab(p) if local(&p) => self.new_tab(&pane, &p),
            Side::Tab(_) => {}
            Side::Eject(p) => self.leave_drive(&p, true),
            Side::Keep(folders, at) => {
                let names: Vec<String> = folders.iter().filter_map(|f| f.to_str().map(String::from)).collect();
                if names.is_empty() { return pane.say("Only folders can be bookmarked") }
                self.set_bookmarks(|b| {
                    let at = at.min(b.len());
                    let at = at - b[..at].iter().filter(|b| names.contains(b)).count();
                    b.retain(|b| !names.contains(b));
                    b.splice(at..at, names);
                });
            }
            Side::Move(from, to) => self.set_bookmarks(|b| {
                let find = |p: &Path| b.iter().position(|b| Path::new(b) == p);
                if let (Some(from), Some(to)) = (find(&from), find(&to)) {
                    let mark = b.remove(from);
                    b.insert(to, mark);
                }
            }),
            Side::Drop(from, to, how) => self.dropped(from, &to, how),
            Side::Menu(p) => {
                let (w, m) = (self, Menu::default());
                let path = Rc::new(p);
                if local(&path) {
                    m.add("file_folder", "Open", "", true, call!(w, path => w.place(&path)));
                    m.add("add", "Open in New Tab", "", true, call!(w, path => w.new_tab(&w.pane(), &path)));
                } else {
                    m.add("disk_drive", "Mount", "", true, call!(w, path => w.place(&path)));
                }
                let removable = self.lists[2].places.borrow().iter().any(|p| p.path == *path && p.removable);
                if list == "Bookmarks" {
                    let marks = state(|s| s.bookmarks.clone());
                    let (first, last) = (marks.first().map(Path::new) == Some(&path), marks.last().map(Path::new) == Some(&path));
                    m.line();
                    m.add("tria_up", "Move Up", "", !first, call!(w, path => w.move_bookmark(&path, -1)));
                    m.add("tria_down", "Move Down", "", !last, call!(w, path => w.move_bookmark(&path, 1)));
                    m.line();
                    m.add("remove", "Remove Bookmark", "", true, call!(w, path => w.set_bookmarks(|b| b.retain(|b| Path::new(b) != path.as_path()))));
                } else if *path == Path::new(RECENT) {
                    m.add("x", "Clear Recent Files...", "", true, call!(w, w.clear_recent()));
                } else if *path == Path::new(NETWORK) {
                    m.add("network_drive", "Connect to Server...", "Ctrl K", true, call!(w, w.ask_server()));
                } else if is_trash(&path) {
                    m.add("trash", "Empty Trash", "", !trash::is_empty(), call!(w, w.empty_trash()));
                } else if removable && path.to_string_lossy().contains("/gvfs/") {
                    m.line();
                    m.add("unlinked", "Disconnect", "", true, call!(w, path => w.leave_drive(&path, false)));
                } else if removable {
                    m.line();
                    m.add("unlinked", "Unmount", "", true, call!(w, path => w.leave_drive(&path, false)));
                    m.add("tria_up_bar", "Eject", "", true, call!(w, path => w.leave_drive(&path, true)));
                }
                if let Some(device) = desktop::device(&path).filter(|_| list == "Volumes" && desktop::has("gnome-disks")).map(Rc::new) {
                    m.add("options", "Format or Check...", "", true, call!(w, device => {
                        if let Err(err) = desktop::disks(&device) { w.pane().bad(&format!("Could not open Disks: {}", reason(&err))) }
                    }));
                }
                m.at_pointer(&self.side);
            }
        }
    }

    pub fn clear_recent(self: &Rc<Self>) {
        let note = "The list of recent files is emptied for all apps. The files themselves stay.";
        if dialogs::confirm(&self.win, "Clear recent files?", note, "Clear", true) {
            if let Some(m) = gtk::RecentManager::default() { let _ = m.purge_items(); }
            for p in self.panes() { self.reload(&p) }
        }
    }

    /// Fills the sidebar. `full` also asks the desktop for drives, which can be slow at first.
    pub fn refresh_places(&self, full: bool) {
        let folders = |paths: Vec<String>| -> Vec<Place> {
            paths.into_iter().map(|p| Place::folder(base(Path::new(&p)).to_string_lossy().into_owned(), "file_folder", p.into())).collect()
        };
        let (marks, recent) = state(|s| (s.bookmarks.clone(), s.recent.clone()));
        let system: Vec<Place> = model::system_folders().into_iter().map(|(n, i, p)| Place::folder(n, i, p)).collect();
        self.lists[3].area.set_visible(!recent.is_empty());
        self.lists[0].set(folders(marks));
        self.lists[1].set(system);
        // The quick list would drop what only the desktop knows, so it is just for the start.
        if full || self.lists[2].places.borrow().is_empty() {
            self.lists[2].set(desktop::drives(full));
        }
        self.lists[3].set(folders(recent));
        let used: HashSet<u8> = state(|s| s.labels.values().copied().collect());
        self.lists[4].set(LABELS.iter().enumerate().filter(|(i, _)| used.contains(&(*i as u8 + 1))).map(|(_, (name, rgb))| Place {
            tint: Some(*rgb), ..Place::folder((*name).into(), "file_folder", format!("{LABEL}{name}").into())
        }).collect());
        self.lists[4].area.set_visible(!used.is_empty());
        let searches = state(|s| s.searches.clone());
        self.lists[5].area.set_visible(!searches.is_empty());
        self.lists[5].set(searches.into_iter().map(|s| Place::folder(s.name.clone(), "viewzoom", format!("search:{}", s.name).into())).collect());
        let special: HashMap<PathBuf, &'static str> = [1, 2].iter().flat_map(|&i| self.lists[i].places.borrow().clone()).map(|p| (p.path, p.icon)).collect();
        for p in self.panes() {
            p.view.list.borrow_mut().special = special.clone();
        }
    }

    fn set_bookmarks(&self, change: impl FnOnce(&mut Vec<String>)) {
        state(|s| change(&mut s.bookmarks));
        windows().iter().for_each(|w| w.refresh_places(false));
        self.save();
    }

    /// Keeps a folder, or the open one, in the sidebar.
    pub fn add_bookmark(&self, path: Option<&Path>) {
        let path = path.map_or_else(|| self.pane().folder(), Path::to_path_buf);
        match path.to_str() {
            Some(text) if is_real(&path) => self.set_bookmarks(|b| if !b.iter().any(|b| b == text) { b.push(text.into()) }),
            _ => self.pane().say("This folder cannot be bookmarked"),
        }
    }

    pub fn move_bookmark(&self, path: &Path, step: isize) {
        self.set_bookmarks(|b| {
            if let Some(i) = b.iter().position(|b| Path::new(b) == path) {
                let mark = b.remove(i);
                b.insert(i.saturating_add_signed(step).min(b.len()), mark);
            }
        });
    }

    // --- View settings ----------------------------------------------------

    pub fn apply_view(&self) {
        let s = state(|s| s.clone());
        self.show_marks();
        self.tree.set_hidden(s.hidden);
        for p in self.panes() {
            p.view.close_editor();
            self.dress(&p);
            p.view.area.queue_draw();
        }
        class(&self.filter_b, "on", s.filter);
        class(&self.info_b, "on", s.details);
        class(&self.limits_b, "on", self.days.get() != 0 || self.least.get() != 0);
        self.details.set_visible(s.details);
        self.info_grip.set_visible(s.details);
        self.side.set_visible(s.sidebar);
        self.side_grip.set_visible(s.sidebar);
        self.classic.set_visible(s.classic);
        self.show_look();
    }

    /// Gives a list the view settings of its folder.
    fn dress(&self, p: &Rc<Pane>) {
        let (s, look, (sort, invert)) = (state(|s| s.clone()), p.look(), self.order(p));
        let mut l = p.view.list.borrow_mut();
        let mode = Mode::parse(&look.mode);
        if l.mode != mode { l.offset = 0.0 }
        (l.mode, l.thumb, l.line) = (mode, f64::from(s.thumb), f64::from(s.line));
        l.show = s.columns.clone();
        for (key, on) in [("type", s.kind), ("time", s.date), ("size", s.size)] { if on { l.show.push(key.into()) } }
        (l.sort, l.invert, l.single, l.spring, l.folders) = (sort, invert, s.single, s.spring, s.folders.clone());
        l.clamp();
    }

    /// Shows the view of the front list in the top bar and the slider.
    fn show_look(&self) {
        let (now, (thumb, line)) = (self.pane().look().mode, state(|s| (s.thumb, s.line)));
        for (b, mode) in self.modes.iter().zip(MODES) { class(b, "on", mode.0 == now) }
        if now == "thumbs" { self.status.slide("Size", 32, 256, 8, thumb) } else { self.status.slide("Rows", 18, 34, 2, line) }
    }

    pub fn set_look(&self, change: impl FnOnce(&mut Look)) {
        let folder = self.pane().folder();
        state(|s| s.set_look(&folder, change));
        self.apply_view();
        self.panes().iter().for_each(|p| self.refilter(p));
    }

    /// Changes a setting for this window's lists.
    pub fn set(self: &Rc<Self>, change: impl FnOnce(&mut State), reload: bool) {
        state(change);
        self.apply_view();
        for p in self.panes() {
            if reload { self.reload(&p) } else { self.refilter(&p) }
        }
    }

    pub fn set_mode(&self, mode: &str) {
        let folder = self.pane().folder();
        state(|s| s.set_look(&folder, |l| l.mode = mode.into()));
        self.apply_view();
        for p in self.panes() {
            if !p.data.borrow().expanded.is_empty() { self.refilter(&p) }
            let mut l = p.view.list.borrow_mut();
            if let Some(i) = l.active { l.reveal(i) }
        }
    }

    fn size_step(&self, step: i32) {
        let thumbs = self.pane().look().mode == "thumbs";
        let (thumb, line) = state(|s| (s.thumb, s.line));
        self.set_size(if thumbs { thumb + 16 * step } else { line + 2 * step });
    }

    fn set_size(&self, value: i32) {
        let thumbs = self.pane().look().mode == "thumbs";
        state(|s| if thumbs { s.thumb = value.clamp(32, 256) } else { s.line = value.clamp(18, 34) });
        self.apply_view();
    }

    pub fn set_hidden(self: &Rc<Self>, on: bool) {
        self.quiet.set(true);
        self.hidden.set_active(on);
        self.quiet.set(false);
        self.set(|s| s.hidden = on, true);
    }

    fn toggle_details(&self) {
        state(|s| s.details = !s.details);
        self.details_back.set(false);
        self.apply_view();
    }

    fn toggle_sidebar(&self) {
        state(|s| s.sidebar = !s.sidebar);
        self.apply_view();
    }

    pub fn display_popover(self: &Rc<Self>) {
        let (w, s, look) = (self, state(|s| s.clone()), self.pane().look());
        let (pop, body) = popover(&self.display_b, "Display Settings");
        if look.mode == "thumbs" {
            body.add(&label("Size", ""));
            body.add(&choices(&[(64, "Small", ""), (96, "Regular", ""), (128, "Medium", ""), (192, "Large", "")], &s.thumb, true,
                clone!(@weak w => move |v| w.set_size(v))));
        } else {
            type Set = fn(&mut State, bool);
            let options: [(&str, bool, Set); 3] = [("Size", s.size, |s, on| s.size = on), ("Date", s.date, |s, on| s.date = on), ("Type", s.kind, |s, on| s.kind = on)];
            let grid = gtk::Grid::new();
            grid.set_column_spacing(12);
            grid.set_row_spacing(2);
            for (i, (name, on, set)) in options.into_iter().enumerate() {
                grid.attach(&check(name, on, clone!(@weak w => move |on| w.set(|s| set(s, on), false))), 0, i as i32, 1, 1);
            }
            let more = [("created", "Created"), ("accessed", "Accessed"), ("owner", "Owner"), ("group", "Group"), ("mode", "Permissions")];
            for (i, (key, name)) in more.into_iter().enumerate() {
                let c = check(name, s.columns.iter().any(|c| c == key), clone!(@weak w => move |on| w.set(|s| {
                    s.columns.retain(|c| c != key);
                    if on { s.columns.push(key.into()) }
                }, false)));
                grid.attach(&c, i32::from(i < 4), i.min(3) as i32, 1, 1);
            }
            body.add(&grid);
            body.add(&label("Folders Show", ""));
            let now = ["items", "size"].into_iter().find(|f| *f == s.folders).unwrap_or("");
            body.add(&choices(&[("", "Nothing", ""), ("items", "Items", ""), ("size", "Size", "")], &now, false,
                clone!(@weak w => move |v| w.set(|s| s.folders = v.into(), false))));
            body.add(&check("Expandable Folders", s.tree, clone!(@weak w => move |on| w.set(|s| s.tree = on, true))));
        }
        body.add(&label("Recursions", ""));
        body.add(&choices(&[(0, "None", ""), (1, "One Level", ""), (2, "Two Levels", ""), (3, "Three Levels", "")], &s.depth, true,
            clone!(@weak w => move |v| w.set(|s| s.depth = v, true))));
        body.add(&label("Sort By", ""));
        body.add(&choices(&[("name", "Name", "sortalpha"), ("type", "Extension", "sortbyext"), ("time", "Modified Date", "sorttime"), ("size", "Size", "sortsize")],
            &["type", "time", "size"].into_iter().find(|k| *k == look.sort).unwrap_or("name"), true, clone!(@weak w => move |v| w.set_look(|l| l.sort = v.into()))));
        body.add(&check("Reverse Sorting", look.invert, clone!(@weak w => move |on| w.set_look(|l| l.invert = on))));
        if look.mode != "columns" {
            body.add(&label("Group By", ""));
            let now = ["name", "type", "time", "size"].into_iter().find(|g| *g == look.group).unwrap_or("");
            body.add(&choices(&[("", "None", ""), ("name", "Name", ""), ("type", "Type", ""), ("time", "Date", ""), ("size", "Size", "")], &now, false,
                clone!(@weak w => move |v| w.set_look(|l| l.group = v.into()))));
        }
        if s.own_views {
            let all = gtk::Button::with_label("Use This View for All Folders");
            all.set_tooltip_text(Some("Folders remember their own view and sorting. This makes them all look like this one."));
            all.connect_clicked(clone!(@weak w, @weak pop => move |_| {
                let look = w.pane().look();
                set_everywhere(|s| {
                    s.views.clear();
                    s.share_look(look);
                });
                pop.popdown();
                w.pane().say("All folders now use this view");
            }));
            body.add(&all);
        }
        body.show_all();
        pop.popup();
    }

    pub fn filter_popover(self: &Rc<Self>) {
        let (w, s) = (self, state(|s| s.clone()));
        let (pop, body) = popover(&self.limits_b, "Filter Settings");
        for (kind, icon, text, _) in KINDS {
            let c = gtk::CheckButton::new();
            let r = row(6);
            r.add(&theme::image(icon, theme::ITEM, 16));
            r.add(&label(text, ""));
            c.add(&r);
            c.set_active(s.kinds.iter().any(|k| k == kind));
            c.set_sensitive(s.filter);
            c.connect_toggled(clone!(@weak w => move |c| {
                let on = c.is_active();
                w.set(|s| {
                    s.kinds.retain(|k| k != kind);
                    if on { s.kinds.push(kind.into()) }
                }, false);
            }));
            body.add(&c);
        }
        body.add(&check("Show Hidden", s.hidden, clone!(@weak w => move |on| w.set_hidden(on))));
        let limit = |w: &Rc<Window>| {
            w.apply_view();
            w.panes().iter().for_each(|p| w.refilter(p));
        };
        body.add(&label("Modified", ""));
        body.add(&choices(&[(0, "Any", ""), (1, "Day", ""), (7, "Week", ""), (30, "Month", ""), (365, "Year", "")], &self.days.get(), false,
            clone!(@weak w => move |v| { w.days.set(v); limit(&w) })));
        body.add(&label("Larger Than", ""));
        body.add(&choices(&[(0, "Any", ""), (1_000_000, "1 MB", ""), (100_000_000, "100 MB", ""), (1_000_000_000, "1 GB", "")], &self.least.get(), false,
            clone!(@weak w => move |v| { w.least.set(v); limit(&w) })));
        let inside = check("Search Inside Files", self.inside.get(), clone!(@weak w => move |on| w.set_inside(on)));
        inside.set_tooltip_text(Some("Enter in the search field looks at the text in files instead of their names"));
        body.add(&inside);
        body.show_all();
        pop.popup();
    }

    pub fn set_inside(&self, on: bool) {
        self.inside.set(on);
        self.hint();
    }

    /// Limits the lists to files changed in the last days and larger than a size. 0 means any.
    pub fn set_limits(&self, days: i64, least: u64) {
        self.days.set(days);
        self.least.set(least);
        self.apply_view();
        self.panes().iter().for_each(|p| self.refilter(p));
    }

    // --- Selection details ------------------------------------------------

    fn selection(&self, pane: &Rc<Pane>) {
        if !self.is_front(pane) {
            return;
        }
        let (chosen, active) = (pane.view.selection(), pane.view.current());
        let list = pane.view.list.borrow();
        let d = pane.data.borrow();
        let trash = is_trash(&d.folder);
        let sum = |entries: &Entries| format_size(entries.iter().filter(|e| !e.is_dir).map(|e| e.size).sum());
        let mut left = if !chosen.is_empty() {
            format!("{} of {} selected, {}", count(chosen.len()), plural(list.entries.len()), sum(&chosen))
        } else if !list.entries.is_empty() {
            format!("{}, {}", plural(list.entries.len()), sum(&list.entries))
        } else {
            String::new()
        };
        if chosen.is_empty() && list.entries.len() < d.all.len() {
            let start = if left.is_empty() { "No items" } else { &left };
            left = format!("{start}   ({} hidden by filters)", count(d.all.len() - list.entries.len()));
        }
        if let Some(git) = list.git.as_ref().filter(|g| !g.branch.is_empty()) { left += &format!("     Git: {}", git.branch) }
        let disk = model::usage(&d.folder);
        self.status.say(left, disk.as_ref().map_or(String::new(), |u| format!("{} free", format_size(u.free))), disk.as_ref().map_or(0.0, |u| u.share));

        let main = active.filter(|a| chosen.iter().any(|e| Arc::ptr_eq(e, a))).or_else(|| chosen.first().cloned());
        if main.is_some() || !self.name.has_focus() { // Never wipe a name that is being typed.
            self.name.set_text(main.as_ref().map_or("", |e| &e.name));
        }
        self.access.area.set_visible(chosen.len() == 1);
        let Some(e) = main.filter(|_| chosen.len() == 1) else {
            let many = if chosen.is_empty() { &list.entries } else { &chosen };
            let files = many.iter().filter(|e| !e.is_dir).count();
            let folder = title(&d.folder);
            let (title, note) = if chosen.is_empty() { (folder, plural(many.len())) } else { (format!("{} items selected", count(many.len())), sum(many)) };
            self.preview.set(None, title, note, if trash && chosen.is_empty() { "trash" } else { "file_folder_large" });
            let mut rows = vec![("Folders", count(many.len() - files)), ("Files", count(files)), ("Size", sum(many))];
            if let Some(u) = disk.filter(|_| chosen.is_empty()) { rows.push(("Free", format!("{} of {}", format_size(u.free), format_size(u.total)))) }
            return self.info.set(rows);
        };
        let ext = e.ext().to_uppercase();
        let mut kind = if e.is_dir { "Folder".into() } else if ext.is_empty() { "File".into() } else { format!("{ext} File") };
        if e.is_link { kind = format!("Link to {kind}") }
        let note = if e.is_dir { kind.clone() } else { format!("{kind}, {}", format_size(e.size)) };
        self.preview.set(Some(e.clone()), base(Path::new(&e.name)).to_string_lossy().into_owned(), note, "");
        let mut rows = vec![("Type", kind)];
        if !e.is_dir { rows.push(("Size", format_size(e.size))) }
        if let Some(n) = measure::get(&e, false) { rows.push(("Contains", plural(n as usize))) }
        if let Some(s) = list.git.as_ref().and_then(|g| g.get(&e.path)) { rows.push(("Git", git::word(s).into())) }
        if let Some((x, y)) = dialogs::pixels(&e) { rows.push(("Pixels", format!("{x} × {y}"))) }
        let place = d.trashed.get(&e.path).map_or(&e.path, |i| &i.original);
        rows.push((if trash { "Deleted" } else { "Modified" }, format_time(e.mtime)));
        rows.push(("Location", shown(parent(place))));
        let notes = Notes::read(&e.path);
        if !notes.tags.is_empty() { rows.push(("Tags", notes.tags.join(", "))) }
        if notes.rating > 0 { rows.push(("Rating", notes.stars())) }
        if !notes.comment.is_empty() { rows.push(("Comment", notes.comment)) }
        if let Ok(goal) = std::fs::read_link(&e.path) { rows.push(("Target", shown(&goal))) }
        self.info.set(rows);
        self.access.set(match std::fs::metadata(&e.path) {
            Ok(info) => {
                let (user, group) = model::names(info.uid(), info.gid());
                vec![("Mode", model::mode_text(info.mode())), ("Owner", user), ("Group", group)]
            }
            Err(_) if e.mode != 0 => {
                let (user, group) = model::names(e.uid, e.gid);
                vec![("Mode", model::mode_text(e.mode)), ("Owner", user), ("Group", group)]
            }
            Err(_) => vec![("Mode", "Not available".into())],
        });
    }

    // --- Menus ------------------------------------------------------------

    pub fn app_menu(self: &Rc<Self>) -> gtk::Menu {
        let (w, m) = (self, Menu::default());
        let shut = !self.pane().data.borrow().shut.is_empty();
        let (undo, redo) = HISTORY.with_borrow(|h| (!h[0].is_empty(), !h[1].is_empty()));
        m.add("add", "New Tab", "Ctrl T", true, call!(w, w.new_tab(&w.pane(), &w.pane().folder())));
        m.add("window", "New Window", "Ctrl N", true, call!(w, Window::open_new(Some(w.pane().folder()), None)));
        m.add("loop_back", "Reopen Closed Tab", "Ctrl Shift T", shut, call!(w, w.reopen_tab()));
        m.line();
        m.add("loop_back", "Undo", "Ctrl Z", undo, call!(w, w.step_back(true)));
        m.add("loop_forwards", "Redo", "Ctrl Shift Z", redo, call!(w, w.step_back(false)));
        m.line();
        m.add("restrict_select_off", "Select Matching...", "Ctrl S", true, call!(w, w.select_matching()));
        m.add("viewzoom", "Search Home Folder", "Ctrl Shift F", true, call!(w, w.search_home()));
        m.add("viewzoom", "Save Search...", "", !self.search.text().trim().is_empty(), call!(w, w.save_search()));
        m.add("duplicate", "Find Duplicate Files", "", true, call!(w, w.find_twins()));
        m.add("area_swap", "Compare Folders...", "", true, call!(w, w.compare()));
        m.add("console", "Terminal Panel", "F4", true, call!(w, w.toggle_terminal()));
        m.add("console", "Open Terminal Window", "Shift F4", true, call!(w, w.terminal()));
        m.add("network_drive", "Connect to Server...", "Ctrl K", true, call!(w, w.ask_server()));
        m.line();
        m.add("split_vertical", "Split View", "F3", true, call!(w, w.toggle_split()));
        m.add("menu_panel", "Sidebar", "T", true, call!(w, w.toggle_sidebar()));
        m.add("fullscreen_enter", "Full Screen", "F11", true, call!(w, w.toggle_full_screen()));
        m.line();
        m.add("preferences", "Preferences...", "Ctrl ,", true, call!(w, dialogs::preferences(&w)));
        m.add("question", "Keyboard Shortcuts", "F1", true, call!(w, dialogs::shortcuts(&w.win)));
        m.under(&self.menu_b);
        m.0
    }

    /// The menu for the selection or the folder. `key` means that it was asked for by keyboard.
    pub fn menu(self: &Rc<Self>, key: bool) -> gtk::Menu {
        let (w, m, pane) = (self, Menu::default(), self.pane());
        let chosen = pane.view.selection();
        let (folder, deep) = { let d = pane.data.borrow(); (d.folder.clone(), d.deep || !is_real(&d.folder)) };
        if folder == Path::new(NETWORK) {
            m.add("file_folder", "Open", "Enter", !chosen.is_empty(), call!(w, w.open(None)));
            m.add("network_drive", "Connect to Server...", "Ctrl K", true, call!(w, w.ask_server()));
        } else if chosen.is_empty() && !is_real(&folder) && !is_trash(&folder) {
            m.add("file_refresh", "Refresh", "F5", true, call!(w, w.refresh()));
            if folder == Path::new(RECENT) { m.add("x", "Clear Recent Files...", "", true, call!(w, w.clear_recent())) }
        } else if is_trash(&folder) {
            if !chosen.is_empty() {
                m.add("loop_back", "Restore", "", true, call!(w, w.restore()));
                m.add("x", "Delete Permanently", "Shift Del", true, call!(w, w.delete_forever()));
                m.add("info", "Properties", "Alt Enter", true, call!(w, w.properties()));
                m.line();
            }
            m.add("trash", "Empty Trash", "", !trash::is_empty(), call!(w, w.empty_trash()));
        } else if chosen.is_empty() {
            self.folder_menu(&m);
        } else {
            self.file_menu(&m, &chosen, deep);
        }
        let list = pane.view.list.borrow();
        let spot = list.active.filter(|i| list.selected.get(*i) == Some(&true)).map_or(theme::rect(list.w / 2.0, list.h / 2.0, 1.0, 1.0), |i| list.rect_of(i));
        drop(list);
        if key { m.at(&pane.view.area, spot) } else { m.at_pointer(&pane.view.area) }
        m.0
    }

    fn file_menu(self: &Rc<Self>, m: &Menu, chosen: &Entries, deep: bool) {
        let w = self;
        let one = if let [one] = chosen.as_slice() { Some(Rc::new(one.path.clone())) } else { None };
        let first = &chosen[0];
        let files = chosen.iter().any(|e| !e.is_dir);
        m.add("file_folder", "Open", "Enter", true, call!(w, w.open(None)));
        if let Some(path) = one.clone().filter(|_| first.is_dir) {
            m.add("add", "Open in New Tab", "Ctrl Enter", true, call!(w, path => w.new_tab(&w.pane(), &path)));
            m.add("window", "Open in New Window", "Shift Enter", true, call!(w, path => {
                let _ = &w;
                Window::open_new(Some(path.to_path_buf()), None)
            }));
        } else if files {
            m.add("window", "Open With...", "", true, call!(w, w.open_with()));
        }
        if files {
            let send = m.sub("forward", "Send");
            let wanted = |w: &Rc<Window>| -> Vec<PathBuf> { w.pane().view.selection().iter().filter(|e| !e.is_dir).map(|e| e.path.clone()).collect() };
            send.add("network_drive", "By Bluetooth...", "", true, call!(w, {
                if let Err(err) = desktop::bluetooth(&wanted(&w)) { w.pane().bad(&format!("Could not send: {}", reason(&err))) }
            }));
            send.add("file_text", "By Email...", "", desktop::has("xdg-email"), call!(w, {
                if let Err(err) = desktop::mail(&wanted(&w)) { w.pane().bad(&format!("Could not start the mail app: {}", reason(&err))) }
            }));
        }
        if let Some(path) = &one {
            if !first.is_dir && std::fs::metadata(&**path).is_ok_and(|i| i.is_file() && i.permissions().mode() & 0o111 != 0) {
                m.add("play", "Run as Program", "", true, call!(w, path => {
                    if let Err(err) = desktop::run(&path) { w.pane().bad(&format!("Could not run it: {}", reason(&err))) }
                }));
            }
            if deep { m.add("viewzoom", "Show in Folder", "", true, call!(w, path => w.show_in_folder(&path))) }
        }
        m.line();
        m.add("x", "Cut", "Ctrl X", true, call!(w, w.copy(true)));
        m.add("copydown", "Copy", "Ctrl C", true, call!(w, w.copy(false)));
        if let Some(path) = one.clone().filter(|_| first.is_dir && !self.copied().0.is_empty()) {
            m.add("pastedown", "Paste Into Folder", "", true, call!(w, path => {
                let (from, cut) = w.copied();
                w.transfer(from, &path, cut);
                if cut { clipboard().clear() }
            }));
        }
        m.add("copydown", "Copy To...", "", true, call!(w, w.send_to(false)));
        m.add("forward", "Move To...", "", true, call!(w, w.send_to(true)));
        if self.other().is_some() {
            m.add("copydown", "Copy to Other Side", "Shift F5", true, call!(w, w.send_across(false)));
            m.add("area_swap", "Move to Other Side", "Shift F6", true, call!(w, w.send_across(true)));
        }
        m.add("duplicate", "Duplicate", "Shift D", true, call!(w, w.duplicate()));
        m.line();
        m.add("greasepencil", "Rename...", "F2", true, call!(w, w.start_rename()));
        m.add("trash", "Delete", "X", true, call!(w, w.delete()));
        m.line();
        m.add("package", "Compress...", "", true, call!(w, w.compress()));
        if chosen.iter().any(|e| !e.is_dir && archives::can_extract(&e.path)) {
            if let Some(path) = &one { m.add("file_archive", "Open as Folder", "", true, call!(w, path => w.open_archive(&path))) }
            m.add("file_archive", "Extract Here", "", true, call!(w, w.extract(None)));
            m.add("file_archive", "Extract To...", "", true, call!(w, {
                if let Some(to) = w.pick_folder("Extract to", "Extract") { w.extract(Some(to)) }
            }));
        }
        if !self.is_admin() && chosen.iter().all(|e| e.kind == "image" && !e.is_dir) {
            use images::Turn;
            let image = m.sub("file_image", "Image");
            for (icon, name, turn) in [("loop_back", "Rotate Left", Turn::Left), ("loop_forwards", "Rotate Right", Turn::Right), ("file_refresh", "Turn Upside Down", Turn::Over),
                                       ("area_swap", "Mirror Left to Right", Turn::Mirror), ("sortsize", "Mirror Top to Bottom", Turn::Upside)] {
                image.add(icon, name, "", true, call!(w, w.turn_images(turn)));
            }
            image.line();
            image.add("fullscreen_enter", "Resize or Convert...", "", true, call!(w, w.convert_images()));
        }
        self.scripts_menu(m);
        self.actions_menu(m, chosen);
        m.line();
        let starred = state(|s| chosen.iter().all(|e| s.starred.iter().any(|p| Path::new(p) == e.path)));
        m.add("solo_on", if starred { "Remove Star" } else { "Star" }, "Ctrl B", true, call!(w, w.star(&paths(&w.pane().view.selection()))));
        let labels = m.sub("file_folder", "Label");
        for (i, (name, rgb)) in LABELS.iter().enumerate() {
            labels.tinted("file_folder", *rgb, name, call!(w, w.set_label(&paths(&w.pane().view.selection()), i as u8 + 1)));
        }
        labels.add("x", "None", "", true, call!(w, w.set_label(&paths(&w.pane().view.selection()), 0)));
        if !files { m.add("file_folder", "Colour and Icon...", "", true, call!(w, w.edit_face())) }
        m.add("sortalpha", "Tags and Rating...", "", true, call!(w, w.edit_notes()));
        let more = m.sub("options", "More");
        if self.pane().folder() == Path::new(RECENT) {
            more.add("x", "Remove from Recent Files", "", true, call!(w, {
                if let Some(m) = gtk::RecentManager::default() {
                    for e in w.pane().view.selection() { let _ = m.remove_item(&desktop::uri(&e.path)); }
                }
                w.reload(&w.pane())
            }));
        }
        more.add("newfolder", "New Folder with Selection", "Ctrl G", true, call!(w, w.gather()));
        more.add("copy_id", "Copy Path", "", true, call!(w, {
            let text: Vec<String> = w.pane().view.selection().iter().map(|e| shown(&e.path)).collect();
            clipboard().set_text(&text.join("\n"));
        }));
        if chosen.len() == 2 && chosen.iter().all(|e| !e.is_dir) {
            more.add("area_swap", "Compare Contents", "", true, call!(w, w.compare_files()));
        }
        if chosen.len() <= 2 && chosen.iter().all(|e| e.is_dir) {
            more.add("area_swap", if one.is_some() { "Compare With..." } else { "Compare These Folders..." }, "", true, call!(w, w.compare()));
        }
        if let Some(path) = one {
            if !first.is_dir && first.name.ends_with(".001") {
                more.add("linked", "Join Parts", "", true, call!(w, path => w.start_job("Joining", w.work(Task::Join(P(path.to_path_buf()))), "Joined the parts", true, None)));
            } else if !first.is_dir && first.size > 1 {
                more.add("unlinked", "Split File...", "", true, call!(w, w.split_file()));
            }
            if !self.is_admin() && desktop::has("pkexec") {
                if first.is_dir {
                    more.add("preferences", "Open as Administrator", "", true, call!(w, path => w.open_as_admin(&path)));
                } else if matches!(first.kind, "text" | "script" | "") {
                    more.add("preferences", "Edit as Administrator", "", true, call!(w, path => w.edit_as_admin(&path)));
                }
            }
            if !first.is_dir && sums::is_list(&first.name) {
                more.add("restrict_select_off", "Check the Listed Files", "", true, call!(w, path => w.verify(&path)));
            }
            if first.kind == "image" {
                more.add("desktop", "Set as Wallpaper", "", true, call!(w, path => match desktop::set_wallpaper(&path) {
                    Ok(()) => w.pane().say("Wallpaper set"),
                    Err(why) => w.pane().bad(&why),
                }));
            }
            if first.is_dir { more.add("solo_on", "Add Bookmark", "", true, call!(w, path => w.add_bookmark(Some(&path)))) }
            more.add("linked", "Create Link", "", true, call!(w, path => w.links(vec![path.to_path_buf()], &w.pane().folder())));
        }
        m.line();
        m.add("info", "Properties", "Alt Enter", true, call!(w, w.properties()));
    }

    /// Adds the user's own scripts, if there are any.
    fn scripts_menu(self: &Rc<Self>, m: &Menu) {
        fn fill(w: &Rc<Window>, m: &Menu, items: Vec<PathBuf>, depth: u32) {
            for path in items {
                let name = base(&path).to_string_lossy().into_owned();
                if path.is_dir() {
                    let inside = desktop::scripts(&path);
                    if depth < 3 && !inside.is_empty() { fill(w, &m.sub("file_folder", &name), inside, depth + 1) }
                    continue;
                }
                let path = Rc::new(path);
                m.add("console", &name, "", true, call!(w, path => {
                    let pane = w.pane();
                    if let Err(err) = desktop::run_script(&path, &pane.folder(), &paths(&pane.view.selection())) {
                        pane.bad(&format!("Could not run the script: {}", reason(&err)));
                    }
                }));
            }
        }
        let items: Vec<PathBuf> = desktop::script_folders().iter().flat_map(|f| desktop::scripts(f)).collect();
        if !items.is_empty() { fill(self, &m.sub("console", "Scripts"), items, 0) }
    }

    fn folder_menu(self: &Rc<Self>, m: &Menu) {
        let w = self;
        let new = m.sub("add", "New");
        new.add("newfolder", "Folder", "I", true, call!(w, w.new_folder()));
        new.add("file_text", "Text File", "", true, call!(w, w.new_file(None)));
        for path in templates() {
            let path = Rc::new(path);
            new.add("file_blank", &base(&path).to_string_lossy(), "", true, call!(w, path => w.new_file(Some(&path))));
        }
        let have = !self.copied().0.is_empty();
        let (undo, redo) = HISTORY.with_borrow(|h| (!h[0].is_empty(), !h[1].is_empty()));
        m.line();
        m.add("pastedown", "Paste", "Ctrl V", have || clipboard().wait_is_text_available() || clipboard().wait_is_image_available(), call!(w, w.paste()));
        if have { m.add("linked", "Paste as Links", "Ctrl Shift V", true, call!(w, w.paste_links())) }
        m.line();
        m.add("loop_back", "Undo", "Ctrl Z", undo, call!(w, w.step_back(true)));
        m.add("loop_forwards", "Redo", "Ctrl Shift Z", redo, call!(w, w.step_back(false)));
        m.line();
        m.add("restrict_select_off", "Select Matching...", "Ctrl S", true, call!(w, w.select_matching()));
        m.add("console", "Open Terminal Here", "F4", true, call!(w, w.toggle_terminal()));
        m.add("area_swap", "Compare Folders...", "", true, call!(w, w.compare()));
        m.add("solo_on", "Add Bookmark", "Ctrl D", true, call!(w, w.add_bookmark(None)));
        m.add("copy_id", "Copy Path", "", true, call!(w, clipboard().set_text(&shown(&w.pane().folder()))));
        m.add("duplicate", "Find Duplicate Files", "", true, call!(w, w.find_twins()));
        self.scripts_menu(m);
        if !self.is_admin() && desktop::has("pkexec") { m.add("preferences", "Open as Administrator", "", true, call!(w, w.open_as_admin(&w.pane().folder()))) }
        m.add("file_refresh", "Refresh", "F5", true, call!(w, w.refresh()));
        m.line();
        m.add("info", "Properties", "Alt Enter", true, call!(w, w.properties()));
    }

    // --- Keyboard ---------------------------------------------------------

    fn key(self: &Rc<Self>, e: &gdk::EventKey) -> Propagation {
        let (key, mods) = (e.keyval(), e.state());
        let mut combo = String::new();
        for (flag, name) in [(Mods::CONTROL_MASK, "C-"), (Mods::MOD1_MASK, "A-"), (Mods::SHIFT_MASK, "S-")] {
            if mods.contains(flag) { combo += name }
        }
        combo += &key.to_lower().name().unwrap_or_default();
        // Keys such as Ctrl+C and Ctrl+D belong to the terminal while it has the focus.
        if let Some(t) = self.term().filter(|t| t.widget.has_focus()) {
            match combo.as_str() {
                "F4" => self.toggle_terminal(),
                "C-S-c" => t.copy(),
                "C-S-v" => t.paste(),
                "F11" => self.toggle_full_screen(),
                _ => return Propagation::Proceed,
            }
            return Propagation::Stop;
        }
        // Typing a name looks for it, if the user prefers that to one-letter shortcuts.
        let plain = !mods.intersects(Mods::CONTROL_MASK | Mods::MOD1_MASK | Mods::SUPER_MASK);
        if let Some(c) = key.to_unicode().filter(|c| plain && !c.is_control() && *c != ' ' && state(|s| s.typing) && self.pane().view.area.has_focus()) {
            self.search.grab_focus_without_selecting();
            self.search.set_text(&format!("{}{c}", self.search.text()));
            self.search.set_position(-1);
            return Propagation::Stop;
        }
        if self.press(&combo) || (self.pane().view.area.has_focus() && self.pane().view.key(key, mods)) { Propagation::Stop } else { Propagation::Proceed }
    }

    /// Runs the shortcut for keys such as "C-S-n". C is Ctrl, A is Alt and S is Shift.
    pub fn press(self: &Rc<Self>, combo: &str) -> bool {
        let pane = self.pane();
        match combo {
            "A-Left" => self.go_back(),
            "A-Right" => self.go_forward(),
            "A-Up" => self.go_up(),
            "A-Home" => self.go(&pane, &glib::home_dir()),
            "F5" | "C-r" => self.refresh(),
            "C-0" | "C-KP_0" => {
                let thumbs = pane.look().mode == "thumbs";
                state(|s| if thumbs { s.thumb = 96 } else { s.line = 20 });
                self.apply_view();
            }
            _ if combo.len() == 3 && combo.starts_with("A-") && matches!(combo.as_bytes()[2], b'1'..=b'9') => {
                let i = usize::from(combo.as_bytes()[2] - b'1');
                if i < pane.tabs() { self.pick_tab(&pane, i) }
            }
            "C-S-n" => self.new_folder(),
            "C-f" => self.search.grab_focus(),
            "C-S-f" => self.search_home(),
            "C-l" => self.path.edit(),
            "C-h" => self.set_hidden(!state(|s| s.hidden)),
            "C-d" => self.add_bookmark(None),
            "C-q" => self.win.close(),
            "C-w" => { let tab = pane.data.borrow().tab; self.close_tab(&pane, tab) }
            "C-t" => self.new_tab(&pane, &pane.folder()),
            "C-Tab" => self.step_tab(2),
            "C-S-ISO_Left_Tab" | "C-S-Tab" => self.step_tab(0),
            "C-S-t" => self.reopen_tab(),
            "C-n" => { Window::open_new(Some(pane.folder()), None); }
            "C-1" | "C-KP_1" => self.set_mode("list"),
            "C-2" | "C-KP_2" => self.set_mode("columns"),
            "C-3" | "C-KP_3" => self.set_mode("thumbs"),
            "C-plus" | "C-S-plus" | "C-equal" | "C-KP_Add" => self.size_step(1),
            "C-minus" | "C-KP_Subtract" => self.size_step(-1),
            "C-comma" => dialogs::preferences(self),
            "C-k" => self.ask_server(),
            "F1" => dialogs::shortcuts(&self.win),
            "F3" => self.toggle_split(),
            "F4" => self.toggle_terminal(),
            "S-F4" => self.terminal(),
            "F6" => if let Some(other) = self.other() { other.view.area.grab_focus(); self.focus_pane(&other) },
            "F9" => self.toggle_sidebar(),
            "F10" => { self.app_menu(); }
            "F11" => self.toggle_full_screen(),
            _ => return pane.view.area.has_focus() && self.press_in_list(combo, &pane),
        }
        true
    }

    /// These have a meaning inside text fields, so they only work in the file list.
    fn press_in_list(self: &Rc<Self>, combo: &str, pane: &Rc<Pane>) -> bool {
        // Servers are not files, so most actions make no sense for them.
        let allowed = ["Return", "KP_Enter", "slash", "KP_Divide", "t", "n", "a", "C-a", "Escape", "Menu", "S-F10"];
        if pane.folder() == Path::new(NETWORK) && !allowed.contains(&combo) { return false }
        match combo {
            "Return" | "KP_Enter" => self.open(None),
            "C-Return" | "C-KP_Enter" => self.open_apart(false),
            "S-Return" | "S-KP_Enter" => self.open_apart(true),
            "C-o" | "A-Down" => self.open(None),
            "C-b" => self.star(&paths(&pane.view.selection())),
            "space" => self.quick_look(),
            "BackSpace" => self.go_up(),
            "F2" => self.start_rename(),
            "Delete" | "KP_Delete" | "x" => self.delete(),
            "S-Delete" => self.delete_forever(),
            "i" => self.new_folder(),
            "n" => self.toggle_details(),
            "t" => self.toggle_sidebar(),
            "h" => self.set_hidden(!state(|s| s.hidden)),
            "slash" | "KP_Divide" => self.search.grab_focus(),
            "C-s" => self.select_matching(),
            "C-g" => self.gather(),
            "S-F5" => self.send_across(false),
            "S-F6" => self.send_across(true),
            "a" | "C-a" => pane.view.select_all(true),
            "A-a" | "Escape" => pane.view.select_all(false),
            "C-i" => pane.view.invert_selection(),
            "C-c" => self.copy(false),
            "C-x" => self.copy(true),
            "C-v" => self.paste(),
            "C-S-v" => self.paste_links(),
            "C-z" => self.step_back(true),
            "C-S-z" | "C-y" => self.step_back(false),
            "S-d" => self.duplicate(),
            "A-Return" | "A-KP_Enter" => self.properties(),
            "Menu" | "S-F10" => { self.menu(true); }
            _ => return false,
        }
        true
    }
}

/// A sidebar panel that reports to its window.
fn w_panel(id: u64, title: &'static str, s: &State, button: (&'static str, &'static str), empty: &'static str, pressed: fn(&Rc<Window>)) -> Rc<SidePanel> {
    SidePanel::new(title, !s.closed.iter().any(|c| c == title), button, empty,
        move || if let Some(w) = find(id) { pressed(&w) },
        move |open| state(|s| {
            s.closed.retain(|c| c != title);
            if !open { s.closed.push(title.into()) }
        }),
        move |event| if let Some(w) = find(id) { w.side(title, event) })
}

fn templates() -> Vec<PathBuf> {
    let home = glib::home_dir();
    let folder = glib::user_special_dir(glib::UserDirectory::Templates).unwrap_or_else(|| home.join("Templates"));
    if folder == home { return vec![] }
    let mut out: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|i| i.path())
        .filter(|p| p.is_file() && !shown(p).contains("/.")).collect();
    out.sort();
    out.truncate(12);
    out
}

/// The content of a new file, in the form in which it can be sent.
fn content(data: Vec<u8>) -> P {
    P(PathBuf::from(<std::ffi::OsString as std::os::unix::ffi::OsStringExt>::from_vec(data)))
}

/// Reads the clipboard format that file managers share: "cut" or "copy", then one address per line.
fn read_copied(data: &[u8]) -> (Vec<PathBuf>, bool) {
    let text = String::from_utf8_lossy(data);
    let mut lines = text.trim_end_matches('\0').lines();
    let cut = lines.next() == Some("cut");
    (lines.filter_map(|u| glib::filename_from_uri(u).ok()).map(|p| p.0).collect(), cut)
}

/// Removes a typed password from an address, so that it is never kept or shown.
pub fn hide_password(address: &str) -> String {
    if let Some((kind, rest)) = address.split_once("://") {
        let end = rest.find('/').unwrap_or(rest.len());
        if let Some(at) = rest[..end].rfind('@') {
            if let Some(colon) = rest[..at].find(':') {
                return format!("{kind}://{}{}", &rest[..colon], &rest[at..]);
            }
        }
    }
    address.into()
}
