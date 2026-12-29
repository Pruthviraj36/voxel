// SPDX-License-Identifier: GPL-3.0-or-later
//! Pop-up dialogs. Each function waits for the answer.
use crate::desktop::Place;
use crate::faces::Face;
use crate::admin::{Answer, Op, P};
use crate::jobs::{reason, tree_size, Choice};
use crate::model::{self, commas, format_size, format_time, Entries, Entry};
use crate::ops::{base, check_name, is_tree, parent, shown};
use crate::theme::*;
use crate::thumbs;
use crate::view::View;
use crate::zoom::{Lens, STEP};
use crate::widgets::*;
use crate::window::Window;
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use gtk::{gdk, gio, ResponseType};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;

pub struct Dialog { pub window: gtk::Dialog, pub body: gtk::Box, error: gtk::Label, buttons: Vec<gtk::Button> }

impl Drop for Dialog {
    fn drop(&mut self) {
        // SAFETY: the dialog belongs to this struct, and nothing uses it afterwards.
        unsafe { self.window.destroy() }
    }
}

impl Dialog {
    /// The first action is the default. Escape and closing give no answer.
    pub fn new(over: &impl IsA<gtk::Window>, title: &str, actions: &[&str], width: i32) -> Dialog {
        let d = gtk::Dialog::new();
        d.set_transient_for(Some(over));
        d.set_modal(true);
        d.set_title(title);
        d.set_default_width(width);
        d.set_resizable(false);
        let bar = row(0);
        class(&bar, "title", true);
        let name = label(title, "bold");
        name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        name.set_max_width_chars(60);
        bar.add(&name);
        bar.show_all();
        d.set_titlebar(Some(&bar));
        let area = d.content_area();
        area.set_border_width(0);
        let (outer, body) = (column(10), column(6));
        outer.set_margin_start(16);
        outer.set_margin_end(16);
        outer.set_margin_bottom(14);
        outer.set_size_request(width - 32, -1);
        let error = label("", "error");
        error.set_line_wrap(true);
        error.set_max_width_chars(48);
        error.set_no_show_all(true);
        outer.pack_start(&body, true, true, 0);
        outer.add(&error);
        let line = row(8);
        line.set_homogeneous(true);
        let mut buttons = Vec::new();
        for (i, text) in actions.iter().enumerate() {
            let b = gtk::Button::with_label(text);
            class(&b, "primary", i == 0 && actions.len() > 1);
            b.set_can_default(true);
            b.connect_clicked(clone!(@weak d => move |_| d.response(ResponseType::Other(i as u16))));
            line.pack_start(&b, true, true, 0);
            buttons.push(b);
        }
        outer.add(&line);
        area.add(&outer);
        if let Some(first) = buttons.first() {
            d.set_default(Some(first));
        }
        Dialog { window: d, body, error, buttons }
    }

    pub fn note(&self, text: &str) {
        let l = label(text, "soft");
        l.set_line_wrap(true);
        l.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
        l.set_max_width_chars(52);
        self.body.add(&l);
    }

    pub fn field(&self, title: &str, text: &str) -> gtk::Entry {
        if !title.is_empty() { self.body.add(&label(title, "soft")) }
        let e = gtk::Entry::new();
        e.set_text(text);
        e.set_activates_default(true);
        self.body.add(&e);
        e
    }

    pub fn fail(&self, text: &str) {
        self.error.set_text(text);
        self.error.set_visible(!text.is_empty());
    }

    /// The number of the pressed action, once `check` finds no problem with the first one.
    pub fn run(&self, check: impl Fn() -> Option<String>) -> Option<usize> {
        self.window.show_all();
        loop {
            match self.window.run() {
                ResponseType::Other(0) => match check() {
                    Some(problem) => self.fail(&problem),
                    None => return Some(0),
                },
                ResponseType::Other(i) => return Some(i as usize),
                _ => return None,
            }
        }
    }

    fn yes(&self, check: impl Fn() -> Option<String>) -> bool {
        self.run(check) == Some(0)
    }
}

pub fn confirm(over: &gtk::Window, title: &str, detail: &str, action: &str, careful: bool) -> bool {
    let d = Dialog::new(over, title, &[action, "Cancel"], 360);
    d.note(detail);
    // Enter must not destroy anything by accident.
    d.buttons[usize::from(careful)].grab_focus();
    if careful { d.window.set_default(Some(&d.buttons[1])) }
    d.yes(|| None)
}

pub fn ask(over: &gtk::Window, title: &str, note: &str, action: &str, text: &str, secret: bool, known: &[String]) -> Option<String> {
    let d = Dialog::new(over, title, &[action, "Cancel"], 400);
    d.note(note);
    let field = d.field("", text);
    field.set_visibility(!secret);
    if !known.is_empty() {
        let list = Picks::new(110);
        for k in known { list.add("", 0, k, PathBuf::from(k)) }
        list.on_pick(clone!(@weak field => move |p| field.set_text(&shown(&p))));
        d.body.add(&list.scroll);
    }
    field.grab_focus();
    d.yes(|| None).then(|| field.text().into())
}

/// What to do with dropped files, if the user held Alt.
pub fn drop_choice(over: &gtk::Window, count: usize, folder: &Path) -> Option<gdk::DragAction> {
    let d = Dialog::new(over, &format!("Drop {}", model::plural(count)), &["Move", "Copy", "Link", "Cancel"], 400);
    d.note(&format!("To {}", shown(folder)));
    d.run(|| None).and_then(|i| [gdk::DragAction::MOVE, gdk::DragAction::COPY, gdk::DragAction::LINK].get(i).copied())
}

/// Asks for the full name of a new archive and a password.
pub fn compress(over: &gtk::Window, name: &str) -> Option<(String, String)> {
    let d = Dialog::new(over, "Compress", &["Create", "Cancel"], 400);
    let field = d.field("", name);
    let kind = Rc::new(Cell::new(crate::archives::FORMATS[0]));
    let formats: Vec<_> = crate::archives::FORMATS.iter().map(|f| (*f, *f, "")).collect();
    let holder = column(6);
    d.body.add(&holder);
    let secret = d.field("Password (optional, only for .zip)", "");
    secret.set_visibility(false);
    holder.add(&choices(&formats, &kind.get(), false, clone!(@strong kind, @weak secret => move |f| {
        kind.set(f);
        secret.set_sensitive(f == ".zip");
    })));
    field.grab_focus();
    let full = || format!("{}{}", field.text().trim(), kind.get());
    let check = || match field.text().trim() {
        "" => Some("Type a name".into()),
        _ => check_name(full().as_ref()).err().map(|e| e.to_string()),
    };
    d.yes(check).then(|| (full(), if kind.get() == ".zip" { secret.text().into() } else { String::new() }))
}

/// A list of things to pick from.
struct Picks { scroll: gtk::ScrolledWindow, list: gtk::ListBox, paths: Rc<RefCell<Vec<PathBuf>>> }

impl Picks {
    fn new(height: i32) -> Picks {
        let none = gtk::Adjustment::NONE;
        let (scroll, list) = (gtk::ScrolledWindow::new(none, none), gtk::ListBox::new());
        class(&scroll, "boxed", true);
        scroll.set_min_content_height(height);
        scroll.set_max_content_height(height);
        list.set_activate_on_single_click(false);
        scroll.add(&list);
        Picks { scroll, list, paths: Rc::default() }
    }

    fn add(&self, icon: &str, rgb: u32, text: &str, path: PathBuf) {
        let r = row(6);
        if !icon.is_empty() { r.add(&image(icon, rgb, 16)) }
        let l = label(text, "");
        l.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        l.set_hexpand(true);
        r.add(&l);
        self.list.add(&r);
        self.paths.borrow_mut().push(path);
    }

    fn clear(&self) {
        self.paths.borrow_mut().clear();
        for child in self.list.children() { self.list.remove(&child) }
    }

    fn on_pick(&self, action: impl Fn(PathBuf) + 'static) {
        let paths = self.paths.clone();
        self.list.connect_row_selected(move |_, r| {
            let path = r.and_then(|r| paths.borrow().get(r.index() as usize).cloned());
            if let Some(path) = path { action(path) }
        });
    }

    fn picked(&self) -> Option<PathBuf> {
        self.list.selected_row().and_then(|r| self.paths.borrow().get(r.index() as usize).cloned())
    }
}

type Go = Rc<dyn Fn(PathBuf)>;

/// Chooses a folder to copy, move or extract into.
pub fn pick_folder(over: &gtk::Window, title: &str, action: &str, folder: &Path, places: &[Place]) -> Option<PathBuf> {
    let d = Rc::new(Dialog::new(over, title, &[action, "Cancel"], 520));
    let (up, new) = (tool("bar_up", "Parent folder"), tool("bar_newfolder", "New folder"));
    let (side, list) = (Picks::new(260), Rc::new(Picks::new(260)));
    side.scroll.set_size_request(150, -1);
    side.scroll.set_hexpand(false);
    for p in places { side.add(p.icon, ITEM, &p.name, p.path.clone()) }
    let here = Rc::new(RefCell::new(PathBuf::from("/")));
    let slot: Rc<RefCell<Option<Go>>> = Rc::default();
    let call = clone!(@strong slot => move |path: PathBuf| {
        let go = slot.borrow().clone();
        if let Some(go) = go { go(path) }
    });
    let path = PathBar::new(clone!(@strong call, @strong here => move |w| {
        let now = here.borrow().clone();
        match w {
            Went::To(p) => call(p),
            Went::Typed(t) => call(model::absolute(&now, &model::expand(t.trim()))),
            Went::Left => call(now),
            _ => {}
        }
    }));
    let go: Go = Rc::new(clone!(@weak d, @weak list, @weak path, @strong here => move |folder: PathBuf| {
        match model::scan(&folder, 0, false, &|| false) {
            Ok(mut found) => {
                found.retain(|e| e.is_dir);
                model::sort(&mut found, "name", false, true);
                d.fail("");
                path.show(&folder);
                here.replace(folder);
                list.clear();
                for e in &found { list.add("file_folder", FOLDER, &e.name, e.path.clone()) }
                list.list.show_all();
            }
            Err(err) => d.fail(&format!("Cannot open this folder: {}", reason(&err))),
        }
    }));
    slot.replace(Some(go));
    up.connect_clicked(clone!(@strong call, @strong here => move |_| {
        let up = parent(&here.borrow()).to_path_buf();
        call(up);
    }));
    new.connect_clicked(clone!(@strong call, @strong here, @weak d => move |_| {
        if let Some(name) = ask(d.window.upcast_ref(), "New Folder", "Name", "Create", "New Folder", false, &[]) {
            let to = here.borrow().join(&name);
            match check_name(name.as_ref()).and_then(|()| std::fs::create_dir(&to)) {
                Ok(()) => call(to),
                Err(err) => d.fail(&format!("Could not create it: {}", reason(&err))),
            }
        }
    }));
    side.on_pick(call.clone());
    list.list.connect_row_activated(clone!(@strong call, @strong list.paths as paths => move |_, r| {
        let to = paths.borrow().get(r.index() as usize).cloned();
        if let Some(to) = to { call(to) }
    }));
    let top = row(6);
    top.add(&group(&[&up, &new]));
    top.pack_start(&path.stack, true, true, 0);
    d.body.add(&top);
    let middle = row(8);
    middle.add(&side.scroll);
    middle.pack_start(&list.scroll, true, true, 0);
    d.body.add(&middle);
    d.window.show_all();
    list.list.grab_focus();
    call(folder.to_path_buf());
    // The folder that is open, or the one selected inside it.
    let answer = d.yes(|| None).then(|| list.picked().unwrap_or_else(|| here.borrow().clone()));
    slot.take(); // Breaks the loop of references.
    answer
}

pub fn preferences(w: &Rc<Window>) {
    let d = Dialog::new(&w.win, "Preferences", &["Close"], 400);
    let s = crate::window::state(|s| s.clone());
    type Set = fn(&mut crate::state::State, bool);
    let options: [(&str, bool, Set); 11] = [
        ("Open items with a single click", s.single, |s, on| s.single = on),
        ("Show folders before files", s.folders_first, |s, on| s.folders_first = on),
        ("Ask before moving files to the trash", s.confirm, |s, on| s.confirm = on),
        ("Reopen the last tabs when starting", s.reopen, |s, on| s.reopen = on),
        ("Typing starts a search (turns off one-letter shortcuts)", s.typing, |s, on| s.typing = on),
        ("Open folders when files are held over them", s.spring, |s, on| s.spring = on),
        ("Remember the view and sorting of each folder", s.own_views, |s, on| s.own_views = on),
        ("Run copy and move jobs one after another", s.queue, |s, on| s.queue = on),
        ("Compare copies with their originals (safer, but slower)", s.verify, |s, on| s.verify = on),
        ("Show the Git status of files", s.git, |s, on| s.git = on),
        ("Show Blender's file name row with Open and Cancel", s.classic, |s, on| s.classic = on),
    ];
    for (text, on, set) in options {
        d.body.add(&check(text, on, move |on| crate::window::set_everywhere(|s| set(s, on))));
    }
    d.body.add(&check("Remember the file names in the home folder, for instant search", s.indexed, |on| {
        crate::window::set_everywhere(|s| s.indexed = on);
        if !on { std::thread::spawn(crate::index::clear); }
    }));
    let looks = row(10);
    looks.set_margin_top(6);
    looks.add(&label("Theme", ""));
    let themes = choices(&[("dark".to_string(), "Dark", ""), ("light".into(), "Light", ""), ("system".into(), "Same as the Desktop", "")], &s.theme, false,
        |t| crate::window::set_theme(&t));
    themes.set_hexpand(true);
    looks.add(&themes);
    d.body.add(&looks);
    let edit = gtk::Button::with_label("Edit Menu Actions...");
    edit.set_margin_top(8);
    edit.connect_clicked(clone!(@weak d.window as over => move |_| edit_actions(over.upcast_ref())));
    d.body.add(&edit);
    let main = gtk::Button::new();
    let show = |b: &gtk::Button, on: bool| {
        b.set_label(if on { "Stop using Voxel as the default file manager" } else { "Make Voxel the default file manager" });
    };
    show(&main, crate::desktop::is_default());
    let error = d.error.clone();
    main.connect_clicked(move |b| match crate::desktop::make_default(!crate::desktop::is_default()) {
        Ok(()) => show(b, crate::desktop::is_default()),
        Err(why) => {
            error.set_text(&why);
            error.show();
        }
    });
    d.body.add(&main);
    d.run(|| None);
}

pub fn conflict(over: &gtk::Window, source: &Path, target: &Path) -> (Choice, bool) {
    let trees = is_tree(source) && is_tree(target);
    let name = base(target).to_string_lossy().into_owned();
    let first = if trees { "Merge" } else { "Replace" };
    let d = Dialog::new(over, &format!("“{name}” already exists"), &[first, "Keep Both", "Skip", "Cancel"], 440);
    for (title, path) in [("Existing", target), ("New", source)] {
        if let Ok(info) = std::fs::symlink_metadata(path) {
            let size = if info.is_dir() { String::new() } else { format!("{}, ", format_size(info.len())) };
            d.note(&format!("{title}:  {size}{}", format_time(info.mtime())));
        }
    }
    d.note(if trees { "Folders are combined." } else { "A replaced file goes to the trash." });
    let all = gtk::CheckButton::with_label("Do this for all");
    d.body.add(&all);
    let choice = match d.run(|| None) {
        Some(0) if trees => Choice::Merge,
        Some(0) => Choice::Replace,
        Some(1) => Choice::Keep,
        Some(2) => Choice::Skip,
        _ => Choice::Cancel,
    };
    (choice, all.is_active())
}

pub fn open_with(over: &gtk::Window, name: &str, mime: &str) -> Option<(gio::AppInfo, bool)> {
    let d = Dialog::new(over, "Open With", &["Open", "Cancel"], 400);
    d.note(&format!("{name}  ({mime})"));
    let search = d.field("", "");
    search.set_placeholder_text(Some("Search apps"));
    let (default, apps) = crate::desktop::apps_for(mime);
    let list = Picks::new(240);
    let names: Vec<String> = apps.iter().map(|a| a.name().to_string()).collect();
    for (app, name) in apps.iter().zip(&names) {
        let main = default.as_ref().is_some_and(|d| d.id() == app.id());
        list.add("", 0, &format!("{name}{}", if main { "  (default)" } else { "" }), PathBuf::new());
    }
    let low: Vec<String> = names.iter().map(|n| n.to_lowercase()).collect();
    list.list.select_row(list.list.row_at_index(0).as_ref());
    search.connect_changed(clone!(@weak list.list as list => move |e| {
        let find = e.text().to_lowercase();
        let hits: Vec<bool> = low.iter().map(|n| n.contains(&find)).collect();
        let first = hits.iter().position(|h| *h);
        list.set_filter_func(Some(Box::new(move |r| hits.get(r.index() as usize).copied().unwrap_or(false))));
        list.select_row(first.and_then(|i| list.row_at_index(i as i32)).as_ref());
    }));
    list.list.connect_row_activated(clone!(@weak d.window as window => move |_, _| window.response(ResponseType::Other(0))));
    d.body.add(&list.scroll);
    let always = gtk::CheckButton::with_label("Always use this app for this file type");
    d.body.add(&always);
    search.grab_focus();
    let app = || list.list.selected_row().and_then(|r| apps.get(r.index() as usize).cloned());
    let done = d.yes(|| app().is_none().then(|| "Choose an app".into()));
    app().filter(|_| done).map(|a| (a, always.is_active()))
}

pub fn batch_rename(over: &gtk::Window, paths: Vec<PathBuf>) -> Option<Vec<(PathBuf, OsString)>> {
    let d = Dialog::new(over, &format!("Rename {} items", paths.len()), &["Rename", "Cancel"], 480);
    let (find, swap) = (d.field("Find", ""), d.field("Replace with", ""));
    let regex = check("Regular expression  ($1 is the first group)", false, |_| {});
    d.body.add(&regex);
    let pattern = d.field("Name pattern:  {name} the old name,  {n} or {n:03} a number,  {date},  {folder}", "{name}");
    let kinds: Vec<_> = paths.iter().map(|p| (p.clone(), model::kind_of(&base(p).to_string_lossy()))).collect();
    let has = |k: &str| kinds.iter().any(|p| p.1 == k);
    if has("sound") || has("movie") { d.note("From music and videos:  {artist}  {title}  {album}  {track}  {year}") }
    if has("image") { d.note("From photos:  {taken}, the time it was taken") }
    let case = Rc::new(Cell::new(""));
    let holder = column(0);
    d.body.add(&holder);
    let tags: Rc<RefCell<HashMap<PathBuf, Vec<(&'static str, String)>>>> = Rc::default();
    let list = Rc::new(Picks::new(180));
    list.list.set_selection_mode(gtk::SelectionMode::None);
    d.body.add(&list.scroll);
    let pairs = Rc::new(clone!(@weak find, @weak swap, @weak regex, @weak pattern, @strong case, @strong tags => @default-return vec![], move || {
        model::batch_names(&paths, &model::Renaming {
            regex: regex_lite::Regex::new(&find.text()).ok().filter(|_| regex.is_active() && !find.text().is_empty()),
            find: if regex.is_active() { String::new() } else { find.text().into() }, replace: swap.text().into(), pattern: pattern.text().into(), case: case.get(), tags: tags.borrow().clone(),
        })
    }));
    let show = Rc::new(clone!(@strong pairs, @weak list => move || {
        list.clear();
        for (old, new) in pairs().iter().take(200) {
            list.add("", 0, &format!("{}   →   {}", base(old).to_string_lossy(), new.to_string_lossy()), PathBuf::new());
        }
        list.list.show_all();
    }));
    show();
    holder.add(&choices(&[("", "Keep Case", ""), ("low", "lower", ""), ("up", "UPPER", ""), ("title", "Title Case", "")], &"", false,
        clone!(@strong show => move |c| { case.set(c); show() })));
    // Looking into many files takes a while, so the names are updated afterwards.
    background(move || kinds.into_iter().map(|(p, k)| { let t = crate::media::tags(&p, k); (p, t) }).filter(|t| !t.1.is_empty()).collect::<HashMap<_, _>>(),
        clone!(@weak find, @strong show, @strong tags => move |found| { // The field is gone once the dialog is closed.
            tags.replace(found.unwrap_or_default());
            if WidgetExt::is_visible(&find) { show() }
        }));
    for e in [&find, &swap, &pattern] { e.connect_changed(clone!(@strong show => move |_| show())); }
    regex.connect_toggled(clone!(@strong show => move |_| show()));
    find.grab_focus();
    let check = || {
        if regex.is_active() && regex_lite::Regex::new(&find.text()).is_err() { return Some("The regular expression is not valid".into()) }
        let all = pairs();
        if let Some(err) = all.iter().find_map(|(_, n)| check_name(n).err()) { return Some(err.to_string()) }
        let names: std::collections::HashSet<_> = all.iter().map(|(p, n)| p.with_file_name(n)).collect();
        (names.len() != all.len()).then(|| "Two items would get the same name. Add {n} to number them.".into())
    };
    d.yes(check).then(|| pairs())
}

struct Grid(gtk::Grid, Cell<i32>);

impl Grid {
    fn put(&self, name: &str, widget: &impl IsA<gtk::Widget>) {
        let l = label(name, "soft");
        l.set_xalign(1.0);
        l.set_yalign(0.0);
        let n = self.1.replace(self.1.get() + 1);
        self.0.attach(&l, 0, n, 1, 1);
        self.0.attach(widget, 1, n, 1, 1);
    }

    fn text(&self, name: &str, text: &str) -> gtk::Label {
        let l = label(text, "");
        l.set_line_wrap(true);
        l.set_line_wrap_mode(gtk::pango::WrapMode::WordChar);
        l.set_max_width_chars(42);
        l.set_selectable(true);
        l.set_can_focus(false);
        self.put(name, &l);
        l
    }
}

/// `place` replaces the shown location, for items in the trash.
pub fn properties(w: &Rc<Window>, entries: Entries, place: Option<PathBuf>) {
    let title = match entries.as_slice() {
        [one] => base(Path::new(&one.name)).to_string_lossy().into_owned(),
        many => model::plural(many.len()),
    };
    let d = Rc::new(Dialog::new(&w.win, &title, &["Close"], 440));
    let grid = Grid(gtk::Grid::new(), Cell::new(0));
    grid.0.set_column_spacing(14);
    grid.0.set_row_spacing(5);
    d.body.add(&grid.0);
    let size = grid.text("Size", "Calculating...");
    if let [one] = entries.as_slice() { single(w, &d, &grid, one, place) }
    let stop = Arc::new(AtomicBool::new(false));
    let paths: Vec<_> = entries.iter().map(|e| e.path.clone()).collect();
    let dirs = entries.iter().any(|e| e.is_dir);
    let (flag, admin) = (stop.clone(), w.rights());
    background(move || {
        if let Some(Ok(Answer::Size(a, b, c))) = admin.map(|a| a.run(Op::Size(crate::admin::wrap(paths.clone())), &|| flag.load(Relaxed))) { return (a, b, c) }
        paths.iter().map(|p| tree_size(p, &flag)).fold((0, 0, 0), |a, b| (a.0 + b.0, a.1 + b.1, a.2 + b.2))
    }, clone!(@weak size => move |r| if let Some((bytes, files, folders)) = r {
        let more = if dirs { format!("\n{} files, {} folders", commas(files), commas(folders)) } else { String::new() };
        size.set_text(&format!("{} ({} bytes){more}", format_size(bytes), commas(bytes)));
    }));
    d.run(|| None);
    stop.store(true, Relaxed);
}

fn single(w: &Rc<Window>, d: &Rc<Dialog>, grid: &Grid, e: &Arc<Entry>, place: Option<PathBuf>) {
    let look = |w: &Window, path: &Path| match w.ask(Op::Info(P(path.into()))) {
        Ok(Answer::Info(info)) => Ok(info),
        Ok(_) => Err("No answer".into()),
        Err(err) => Err(reason(&err)),
    };
    let info = match look(w, &e.path) {
        Ok(info) => info,
        Err(err) => {
            grid.text("Problem", &err);
            return;
        }
    };
    let mime = if info.folder { "inode/directory".into() } else { crate::desktop::mime(&e.path) };
    grid.text("Type", &format!("{} ({mime})", gio::content_type_get_description(&mime)));
    grid.text("Location", &shown(&place.unwrap_or_else(|| parent(&e.path).into())));
    if let Ok(goal) = std::fs::read_link(&e.path) { grid.text("Link to", &shown(&goal)); }
    grid.text("Modified", &format_time(info.mtime));
    if e.born > 0 { grid.text("Created", &format_time(e.born)); }
    grid.text("Accessed", &format_time(info.atime));
    if let Some((x, y)) = pixels(e) { grid.text("Dimensions", &format!("{x} × {y} pixels")); }
    if let Some(disk) = model::usage(&e.path).filter(|_| e.is_dir) {
        grid.text("Drive", &format!("{} free of {}", format_size(disk.free), format_size(disk.total)));
    }
    // SAFETY: geteuid cannot fail.
    let mine = w.is_admin() || info.uid == unsafe { libc::geteuid() };
    let owner = |w: &Window, path: &Path, d: &Dialog, user: Option<u32>, group: Option<u32>| {
        if let Err(err) = w.ask(Op::Owner(P(path.into()), user, group)) { d.fail(&format!("Could not change it: {}", reason(&err))) }
    };
    if w.is_admin() {
        let mut users = model::all_ids("/etc/passwd");
        if !users.contains(&info.uid) { users.insert(0, info.uid) }
        let pick = gtk::ComboBoxText::new();
        for u in &users { pick.append_text(&model::names(*u, info.gid).0) }
        pick.set_active(users.iter().position(|u| *u == info.uid).map(|i| i as u32));
        let path = e.path.clone();
        pick.connect_changed(clone!(@weak d, @weak w => move |c| if let Some(uid) = c.active().and_then(|i| users.get(i as usize)) { owner(&w, &path, &d, Some(*uid), None) }));
        grid.put("Owner", &pick);
    } else {
        grid.text("Owner", &model::names(info.uid, info.gid).0);
    }
    let mut groups = if w.is_admin() { model::all_ids("/etc/group") } else if mine { model::my_groups() } else { vec![] };
    if !groups.contains(&info.gid) { groups.insert(0, info.gid) }
    let pick = gtk::ComboBoxText::new();
    for g in &groups { pick.append_text(&model::names(info.uid, *g).1) }
    pick.set_active(groups.iter().position(|g| *g == info.gid).map(|i| i as u32));
    pick.set_sensitive(mine && groups.len() > 1);
    let path = e.path.clone();
    pick.connect_changed(clone!(@weak d, @weak w => move |c| if let Some(gid) = c.active().and_then(|i| groups.get(i as usize)) { owner(&w, &path, &d, None, Some(*gid)) }));
    grid.put("Group", &pick);
    let facts = gtk::Grid::new();
    facts.set_column_spacing(14);
    facts.set_row_spacing(5);
    d.body.add(&facts);
    let (path, kind) = (e.path.clone(), e.kind);
    if info.file {
        background(move || crate::media::details(&path, kind), clone!(@weak facts => move |rows| {
            let grid = Grid(facts, Cell::new(0));
            let rows: Vec<(&'static str, String)> = rows.unwrap_or_default();
            for (name, text) in rows { grid.text(name, &text); }
            grid.0.show_all();
        }));
    }
    if info.file {
        let holder = column(4);
        let (field, b) = (gtk::Entry::new(), gtk::Button::with_label("Calculate SHA-256"));
        field.set_placeholder_text(Some("Paste a checksum to compare"));
        field.set_tooltip_text(Some("MD5, SHA-1, SHA-256, SHA-384 or SHA-512"));
        let result = label("", "soft");
        result.set_no_show_all(true);
        holder.add(&field);
        holder.add(&b);
        holder.add(&result);
        let wanted = |field: &gtk::Entry| field.text().trim().to_lowercase();
        field.connect_changed(clone!(@weak b, @weak result => move |f| {
            result.hide();
            b.set_label(if wanted(f).is_empty() { "Calculate SHA-256" } else { "Compare" });
        }));
        field.connect_activate(clone!(@weak b => move |_| b.emit_clicked()));
        let path = e.path.clone();
        b.connect_clicked(clone!(@weak field, @weak result => move |b| {
            let want = wanted(&field);
            let kind = if want.is_empty() { Some(glib::ChecksumType::Sha256) } else { crate::sums::kind(&want) };
            let Some(kind) = kind else {
                result.set_text("This is not a checksum");
                return result.show();
            };
            b.set_sensitive(false);
            let path = path.clone();
            background(move || crate::sums::hash(&path, kind, |_| Ok::<(), std::io::Error>(())), clone!(@weak field, @weak result, @weak b => move |sum: Option<std::io::Result<String>>| {
                b.set_sensitive(true);
                let text: String = match sum {
                    Some(Ok(sum)) if want.is_empty() => {
                        field.set_text(&sum);
                        "This is the SHA-256 checksum of the file".into()
                    }
                    Some(Ok(sum)) => if sum == want { "✓  The checksum matches".into() } else { "✗  The checksum does not match".into() },
                    Some(Err(err)) => reason(&err),
                    None => "It failed".into(),
                };
                result.set_text(&text);
                result.show();
            }));
        }));
        grid.put("Checksum", &holder);
    }
    let access = gtk::Grid::new();
    access.set_column_spacing(18);
    access.set_row_spacing(3);
    for (i, name) in ["Read", "Write", if e.is_dir { "Enter" } else { "Run" }].iter().enumerate() {
        access.attach(&label(name, "soft"), i as i32 + 1, 0, 1, 1);
    }
    let busy = Rc::new(Cell::new(false));
    for (r, who) in ["Owner", "Group", "Others"].iter().enumerate() {
        access.attach(&label(who, "soft"), 0, r as i32 + 1, 1, 1);
        for col in 0..3 {
            let bit = 0o400 >> (r * 3 + col);
            let c = gtk::CheckButton::new();
            c.set_active(info.mode & bit != 0);
            c.set_sensitive(mine);
            if let Some(a) = c.accessible() { a.set_name(&format!("{who} {}", ["read", "write", "run"][col])) }
            let path = e.path.clone();
            c.connect_toggled(clone!(@weak d, @weak w, @strong busy => move |c| {
                if busy.get() { return }
                let on = c.is_active();
                let done = look(&w, &path).and_then(|i| {
                    let next = if on { i.mode | bit } else { i.mode & !bit };
                    w.ask(Op::Mode(P(path.clone()), next)).map_err(|err| reason(&err))
                });
                if let Err(err) = done {
                    busy.set(true);
                    c.set_active(!on);
                    busy.set(false);
                    d.fail(&format!("Could not change the permissions: {err}"));
                }
            }));
            access.attach(&c, col as i32 + 1, r as i32 + 1, 1, 1);
        }
    }
    let title = label("Permissions", "bold");
    title.set_margin_top(6);
    d.body.add(&title);
    d.body.add(&access);
    if e.is_dir && mine && !e.is_link {
        let b = gtk::Button::with_label("Apply to everything inside");
        let path = e.path.clone();
        b.connect_clicked(clone!(@weak w, @weak d => move |_| {
            let Ok(info) = look(&w, &path) else { return };
            let folders = info.mode & 0o7777;
            let files = folders & 0o666; // Files must not become programs because folders can be entered.
            let show = |m: u32| model::mode_text(m)[1..].to_string();
            let note = format!("Folders get {} and files get {}. This cannot be undone.", show(folders), show(files));
            if confirm(d.window.upcast_ref(), "Change everything inside?", &note, "Change", true) {
                let work = w.work(crate::admin::Task::Access(P(path.clone()), files, folders));
                w.start_job("Changing permissions", work, "Changed the permissions", false, None);
            }
        }));
        d.body.add(&b);
    }
}

pub fn pixels(e: &Entry) -> Option<(i32, i32)> {
    (e.kind == "image").then(|| gtk::gdk_pixbuf::Pixbuf::file_info(&e.path)).flatten().map(|(_, w, h)| (w, h))
}

/// The start of a text file, or nothing for other files.
fn read_text(e: &Entry) -> Option<String> {
    use std::io::Read;
    if e.is_dir || e.kind == "archive" || thumbs::has_preview(e) || !e.path.is_file() { return None }
    let mut data = Vec::new();
    std::fs::File::open(&e.path).ok()?.take(200_000).read_to_end(&mut data).ok()?;
    (!data.contains(&0)).then(|| String::from_utf8_lossy(&data).into_owned())
}

/// A large preview. The arrow keys move to the next file. True if the file should be opened.
pub fn quick_look(over: &gtk::Window, view: &Rc<View>) -> bool {
    const W: i32 = 760;
    const H: i32 = 480;
    let d = Dialog::new(over, "Preview", &[], W + 32);
    let none = gtk::Adjustment::NONE;
    let (stack, area) = (gtk::Stack::new(), gtk::DrawingArea::new());
    let (scroll, page) = (gtk::ScrolledWindow::new(none, none), gtk::TextView::new());
    page.set_editable(false);
    page.set_cursor_visible(false);
    page.set_can_focus(false);
    page.set_left_margin(8);
    page.set_top_margin(6);
    class(&scroll, "boxed", true);
    scroll.add(&page);
    area.set_size_request(W, H);
    let name = label("", "bold");
    name.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
    d.body.add(&name);
    stack.add_named(&area, "picture");
    stack.add_named(&scroll, "text");
    let screen = row(0);
    screen.set_size_request(W, H);
    stack.add_named(&screen, "movie");
    d.body.add(&stack);
    // The zoom buttons for pictures and text.
    let zoom_bar = row(6);
    zoom_bar.set_halign(gtk::Align::Center);
    zoom_bar.set_no_show_all(true);
    let percent = label("", "soft");
    percent.set_width_chars(6);
    percent.set_xalign(0.5);
    let zoom_button = |text: &str, tip: &str| {
        let b = gtk::Button::with_label(text);
        b.set_can_focus(false);
        b.set_tooltip_text(Some(tip));
        b.set_size_request(34, -1);
        b
    };
    let (less, more) = (zoom_button("−", "Zoom out (-)"), zoom_button("+", "Zoom in (+)"));
    let (fit, full) = (zoom_button("Fit", "Show everything (0)"), zoom_button("Actual Size", "One pixel of the picture is one pixel of the screen (1)"));
    for w in [less.upcast_ref::<gtk::Widget>(), percent.upcast_ref(), more.upcast_ref(), fit.upcast_ref(), full.upcast_ref()] {
        w.show();
        zoom_bar.add(w);
    }
    d.body.add(&zoom_bar);
    // The controls for music and videos.
    let (controls, pause, bar, clock, mute) = (row(8), gtk::Button::with_label("Pause"), gtk::Scale::with_range(gtk::Orientation::Horizontal, 0.0, 1.0, 0.01), label("", "soft"), gtk::ToggleButton::with_label("Mute"));
    bar.set_draw_value(false);
    bar.set_hexpand(true);
    pause.set_size_request(70, -1);
    for w in [pause.upcast_ref::<gtk::Widget>(), bar.upcast_ref(), clock.upcast_ref(), mute.upcast_ref()] {
        w.set_can_focus(false);
        w.show();
        controls.add(w);
    }
    controls.set_no_show_all(true);
    d.body.add(&controls);
    let player: Rc<RefCell<Option<crate::play::Player>>> = Rc::default();
    let playing = Rc::new(Cell::new(false));
    pause.connect_clicked(clone!(@strong player, @strong playing => move |b| if let Some(p) = &*player.borrow() {
        // After the end, it starts again.
        if !playing.get() && p.times().is_some_and(|(at, all)| at >= all - 0.2) { p.seek(0.0) }
        playing.set(!playing.get());
        p.play(playing.get());
        b.set_label(if playing.get() { "Pause" } else { "Play" });
    }));
    bar.connect_change_value(clone!(@strong player => move |_, _, value| {
        if let Some(p) = &*player.borrow() { p.seek(value.max(0.0)) }
        Propagation::Proceed
    }));
    mute.connect_toggled(clone!(@strong player => move |b| if let Some(p) = &*player.borrow() { p.mute(b.is_active()) }));
    let timer = glib::timeout_add_local(std::time::Duration::from_millis(200), clone!(@strong player, @strong playing, @weak pause, @weak bar, @weak clock, @weak controls, @weak stack => @default-return glib::ControlFlow::Continue, move || {
        let (failed, times) = player.borrow().as_ref().map_or((false, None), |p| (p.failed(), p.times()));
        if failed {
            player.take();
            controls.hide();
            stack.set_visible_child_name("picture");
        }
        if let Some((at, all)) = times {
            bar.set_range(0.0, all);
            bar.set_value(at);
            clock.set_text(&format!("{} / {}", crate::media::clock(at), crate::media::clock(all)));
            if at >= all - 0.05 && playing.replace(false) { pause.set_label("Play") }
        }
        glib::ControlFlow::Continue
    }));
    type Now = (Option<Arc<Entry>>, Option<gtk::cairo::ImageSurface>);
    let now: Rc<RefCell<Now>> = Rc::default();
    let lens: Rc<Cell<Option<Lens>>> = Rc::default();
    let sharp = Rc::new(Cell::new(false)); // Whether the large version was asked for.
    let letters = Rc::new(Cell::new(1.0f64));
    // Shows the current zoom, on the picture or on the text.
    let refresh = Rc::new(clone!(@weak area, @weak page, @weak stack, @weak percent, @weak zoom_bar, @weak full, @strong lens, @strong letters => move || {
        let text = stack.visible_child_name().is_some_and(|n| n == "text");
        let seen = lens.get().filter(|_| stack.visible_child_name().is_some_and(|n| n == "picture"));
        zoom_bar.set_visible(text || seen.is_some());
        full.set_visible(seen.is_some_and(|l| l.full.is_some()));
        if let Some(l) = seen { percent.set_text(&l.percent()) }
        if text {
            percent.set_text(&format!("{:.0}%", letters.get() * 100.0));
            if let Some(b) = page.buffer() {
                let Some(table) = b.tag_table() else { return };
                let tag = table.lookup("zoom").unwrap_or_else(|| {
                    let tag = gtk::TextTag::new(Some("zoom"));
                    table.add(&tag);
                    tag
                });
                tag.set_scale(letters.get());
                b.apply_tag(&tag, &b.start_iter(), &b.end_iter());
            }
        }
        if let Some(w) = area.window() {
            let hand = seen.is_some_and(|l| l.zoomed());
            w.set_cursor(gdk::Cursor::from_name(&w.display(), if hand { "grab" } else { "default" }).as_ref());
        }
        area.queue_draw();
    }));
    // Loads the picture again with all its details, once somebody looks closer.
    let sharpen = Rc::new(clone!(@weak area, @strong now, @strong lens, @strong sharp => move || {
        let Some(e) = now.borrow().0.clone() else { return };
        if sharp.get() || !lens.get().is_some_and(|l| l.zoomed()) || !matches!(e.kind, "image" | "object" | "font") { return }
        sharp.set(true);
        let file = e.clone();
        let side = if e.kind == "image" { 6000 } else { 4000 };
        background(move || thumbs::make(&file.path, file.kind, file.mtime, side), clone!(@weak area, @strong now => move |made| {
            let mut now = now.borrow_mut();
            let Some(image) = made.flatten().and_then(thumbs::surface) else { return };
            if now.0.as_ref().is_some_and(|n| Arc::ptr_eq(n, &e)) {
                now.1 = Some(image);
                area.queue_draw();
            }
        }));
    }));
    // The one way to zoom: by a factor, around a point.
    let zoom = Rc::new(clone!(@weak stack, @strong lens, @strong letters, @strong refresh, @strong sharpen => move |by: f64, spot: Option<(f64, f64)>| {
        if stack.visible_child_name().is_some_and(|n| n == "text") {
            letters.set((letters.get() * by).clamp(0.5, 6.0));
        } else if let Some(mut l) = lens.get() {
            l.zoom(by, spot);
            lens.set(Some(l));
            sharpen();
        }
        refresh();
    }));
    // The whole picture, or its real size.
    let zoom_to = Rc::new(clone!(@strong lens, @strong letters, @strong zoom => move |real: bool, spot: Option<(f64, f64)>| {
        let now = lens.get().map_or(1.0, |l| l.scale);
        letters.set(1.0);
        zoom(if real { lens.get().and_then(|l| l.full).unwrap_or(1.0) } else { 1.0 } / now, spot);
    }));
    less.connect_clicked(clone!(@strong zoom => move |_| zoom(1.0 / STEP, None)));
    more.connect_clicked(clone!(@strong zoom => move |_| zoom(STEP, None)));
    fit.connect_clicked(clone!(@strong zoom_to => move |_| zoom_to(false, None)));
    full.connect_clicked(clone!(@strong zoom_to => move |_| zoom_to(true, None)));
    crate::zoom::on_pinch(&area, clone!(@strong zoom => move |by, spot| zoom(by, spot)));
    crate::zoom::on_pinch(&page, clone!(@strong zoom => move |by, _| zoom(by, None)));
    area.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK | gdk::EventMask::BUTTON_PRESS_MASK
        | gdk::EventMask::BUTTON_RELEASE_MASK | gdk::EventMask::BUTTON1_MOTION_MASK);
    let pan = Rc::new(clone!(@weak area, @strong lens => move |x: f64, y: f64| if let Some(mut l) = lens.get() {
        l.pan(x, y);
        lens.set(Some(l));
        area.queue_draw();
    }));
    let wheel = |e: &gdk::EventScroll| match e.direction() {
        gdk::ScrollDirection::Up => (0.0, -1.0),
        gdk::ScrollDirection::Down => (0.0, 1.0),
        gdk::ScrollDirection::Left => (-1.0, 0.0),
        gdk::ScrollDirection::Right => (1.0, 0.0),
        _ => e.delta(),
    };
    area.connect_scroll_event(clone!(@strong zoom, @strong pan => move |_, e| {
        let (dx, dy) = wheel(e);
        let touch = e.device().is_some_and(|d| matches!(d.source(), gdk::InputSource::Touchpad | gdk::InputSource::Touchscreen));
        // Two fingers move the picture, as they do in lists. A wheel zooms.
        if touch && !e.state().contains(gdk::ModifierType::CONTROL_MASK) { pan(-dx * 28.0, -dy * 28.0) } else { zoom(STEP.powf(-dy), Some(e.position())) }
        Propagation::Stop
    }));
    page.add_events(gdk::EventMask::SCROLL_MASK | gdk::EventMask::SMOOTH_SCROLL_MASK);
    page.connect_scroll_event(clone!(@strong zoom => move |_, e| {
        if !e.state().contains(gdk::ModifierType::CONTROL_MASK) { return Propagation::Proceed }
        zoom(STEP.powf(-wheel(e).1), None);
        Propagation::Stop
    }));
    let held: Rc<Cell<Option<(f64, f64)>>> = Rc::default();
    area.connect_button_press_event(clone!(@strong held, @strong lens, @strong zoom, @strong zoom_to => move |_, e| {
        if e.button() != 1 { return Propagation::Proceed }
        if e.event_type() == gdk::EventType::DoubleButtonPress {
            held.set(None);
            // Drawings and small pictures have no larger real size, so they become three times as large.
            if let Some(l) = lens.get() {
                if l.zoomed() { zoom_to(false, None) } else if l.full.is_some_and(|f| f > 1.05) { zoom_to(true, Some(e.position())) } else { zoom(3.0, Some(e.position())) }
            }
        } else {
            held.set(Some(e.position()));
        }
        Propagation::Stop
    }));
    area.connect_motion_notify_event(clone!(@strong held, @strong pan => move |_, e| {
        let (x, y) = e.position();
        if let Some(from) = held.get() {
            held.set(Some((x, y)));
            pan(x - from.0, y - from.1);
        }
        Propagation::Stop
    }));
    area.connect_button_release_event(clone!(@strong held => move |_, _| { held.set(None); Propagation::Stop }));
    area.connect_draw(clone!(@strong now, @strong lens => move |a, cr| {
        let all = rect(0.0, 0.0, f64::from(a.allocated_width()), f64::from(a.allocated_height()));
        let (cx, cy) = all.mid();
        match &*now.borrow() {
            (_, Some(image)) => {
                let Some(to) = lens.get().map(|l| l.place()) else { return Propagation::Proceed };
                let k = to.w / f64::from(image.width());
                cr.translate(to.x, to.y);
                cr.scale(k, to.h / f64::from(image.height()));
                let _ = cr.set_source_surface(image, 0.0, 0.0);
                // From far in, single pixels should be clear squares.
                if k * f64::from(a.scale_factor()) >= 3.0 { cr.source().set_filter(gtk::cairo::Filter::Nearest) }
                let _ = cr.paint();
            }
            (Some(e), _) => crate::view::big_icon(cr, e, rect(cx - 80.0, cy - 80.0, 160.0, 160.0), if e.is_dir { FOLDER } else { ITEM }, 1.0, None),
            _ => {}
        }
        Propagation::Proceed
    }));
    let show = Rc::new(clone!(@weak view, @weak area, @strong now, @strong player, @strong lens, @strong refresh => move || {
        let Some(e) = view.current() else { return };
        player.take();
        controls.hide();
        screen.foreach(|w| screen.remove(w));
        name.set_text(&if e.is_dir { e.name.clone() } else { format!("{}   {}", e.name, format_size(e.size)) });
        now.replace((Some(e.clone()), None));
        lens.set(None);
        sharp.set(false);
        area.queue_draw();
        let text = read_text(&e);
        stack.set_visible_child_name(if text.is_some() { "text" } else { "picture" });
        if matches!(e.kind, "movie" | "sound") && e.path.is_file() {
            if let Some(p) = crate::play::Player::new(&e.path, e.kind == "movie") {
                if let Some(w) = &p.screen {
                    screen.pack_start(w, true, true, 0);
                    w.show();
                    screen.show();
                    stack.set_visible_child_name("movie");
                }
                p.mute(mute.is_active());
                p.play(true);
                (clock.set_text(""), pause.set_label("Pause"), playing.set(true));
                controls.show();
                player.replace(Some(p));
            }
        }
        if let Some(text) = text {
            if let Some(b) = page.buffer() { b.set_text(&text) }
        } else if thumbs::has_preview(&e) {
            let side = W * area.scale_factor();
            let file = e.clone();
            let work = move || {
                let long = if file.kind == "image" { thumbs::long_side(&file.path) } else { None };
                (thumbs::make(&file.path, file.kind, file.mtime, side), long)
            };
            background(work, clone!(@weak area, @strong now, @strong lens, @strong refresh => move |made| {
                if !now.borrow().0.as_ref().is_some_and(|n| Arc::ptr_eq(n, &e)) { return }
                let Some((made, long)) = made else { return };
                let image = made.and_then(thumbs::surface);
                lens.set(image.as_ref().map(|i| Lens::new((f64::from(i.width()), f64::from(i.height())), long, (f64::from(W), f64::from(H)), f64::from(area.scale_factor()))));
                now.borrow_mut().1 = image;
                refresh();
            }));
        }
        refresh();
    }));
    d.window.show_all();
    show();
    d.window.connect_key_press_event(clone!(@weak view, @strong show => @default-return Propagation::Proceed, move |w, e| {
        use gdk::keys::constants as k;
        let far = e.state().contains(gdk::ModifierType::SHIFT_MASK) && lens.get().is_some_and(|l| l.zoomed());
        match e.keyval() {
            k::plus | k::equal | k::KP_Add => zoom(STEP, None),
            k::minus | k::KP_Subtract => zoom(1.0 / STEP, None),
            k::_0 | k::KP_0 => zoom_to(false, None),
            k::_1 | k::KP_1 => zoom_to(true, None),
            k::Left if far => pan(80.0, 0.0),
            k::Right if far => pan(-80.0, 0.0),
            k::Up if far => pan(0.0, 80.0),
            k::Down if far => pan(0.0, -80.0),
            k::space => w.response(ResponseType::Cancel),
            k::Return | k::KP_Enter => w.response(ResponseType::Other(0)),
            key => if view.key(key, gdk::ModifierType::empty()) { show() } else { return Propagation::Proceed },
        }
        Propagation::Stop
    }));
    let open = d.run(|| None).is_some();
    timer.remove();
    player.take();
    open
}

const SHORTCUTS: &str = "Enter\tOpen
Space\tPreview (+ and - zoom, 0 fits, 1 is the actual size)
Backspace, Alt+Up\tParent folder
Alt+Left, Alt+Right\tBack, forward
Alt+Home\tHome folder
Ctrl+Enter, Shift+Enter\tOpen in a new tab, window
Ctrl+L\tEdit the path
Ctrl+F, /\tSearch (Enter searches subfolders)
Ctrl+Shift+F\tSearch the home folder while typing
tag:work, rating:3\tSearch for a tag, or for 3 stars or more
Ctrl+C, Ctrl+X, Ctrl+V\tCopy, cut, paste
Ctrl+Shift+V\tPaste as links
Ctrl+Z, Ctrl+Shift+Z\tUndo, redo
Shift+D\tDuplicate
F2\tRename (one or many)
Delete, X\tMove to the trash
Shift+Delete\tDelete permanently
I, Ctrl+Shift+N\tNew folder
Ctrl+A, Alt+A, Ctrl+I\tSelect all, none, invert
Ctrl+S\tSelect by pattern
Ctrl+G\tPut the selection in a new folder
Alt+Enter\tProperties
Ctrl+T, Ctrl+W\tNew tab, close tab
Ctrl+Tab, Alt+1 to Alt+9\tNext tab, a certain tab
Ctrl+Shift+T\tReopen the closed tab
Ctrl+N\tNew window
Ctrl+1, Ctrl+2, Ctrl+3\tList, columns, thumbnails
Ctrl+Plus, Ctrl+Minus, Ctrl+0\tItem size, normal size (or Ctrl and the wheel)
H, Ctrl+H\tShow hidden files
Ctrl+D\tBookmark this folder
Ctrl+B\tStar or unstar
Left, Right\tClose or open a folder in the list
F4, Shift+F4\tTerminal panel, terminal window
N, T\tDetails, sidebar
F3, F6\tSplit view, switch sides
Shift+F5, Shift+F6\tCopy or move to the other side
F11\tFull screen
Ctrl+,\tPreferences";

pub fn shortcuts(over: &gtk::Window) {
    let d = Dialog::new(over, "Keyboard Shortcuts", &["Close"], 420);
    let grid = gtk::Grid::new();
    grid.set_column_spacing(20);
    grid.set_row_spacing(2);
    for (i, line) in SHORTCUTS.lines().enumerate() {
        let (keys, what) = line.split_once('\t').unwrap_or((line, ""));
        grid.attach(&label(keys, "soft"), 0, i as i32, 1, 1);
        grid.attach(&label(what, ""), 1, i as i32, 1, 1);
    }
    d.body.add(&grid);
    d.run(|| None);
}

/// Shows how two folders differ, and what to copy where. Gives the plan if the user agrees to it.
pub fn compare(over: &gtk::Window, left: &Path, right: &Path) -> Option<Vec<(crate::sync::Diff, crate::sync::Act)>> {
    use crate::sync::{compare, Act, Diff, Way};
    use std::sync::atomic::AtomicU64;
    let d = Dialog::new(over, "Compare Folders", &["Synchronize", "Close"], 780);
    let start = d.buttons[0].clone();
    d.window.set_default(Some(&d.buttons[1]));
    let sides = row(16);
    sides.set_homogeneous(true);
    for (name, path) in [("Left", left), ("Right", right)] {
        let l = label(&format!("{name}:  {}", shown(path)), "bold");
        l.set_ellipsize(gtk::pango::EllipsizeMode::Start);
        sides.add(&l);
    }
    d.body.add(&sides);
    let (way, busy) = (Rc::new(Cell::new(Way::Both)), Rc::new(Cell::new(true)));
    let (ways, options) = (column(0), row(16));
    let remove = gtk::CheckButton::with_label("Move extra items to the trash");
    remove.set_sensitive(false);
    let (content, hidden) = (gtk::CheckButton::with_label("Compare contents"), gtk::CheckButton::with_label("Hidden files"));
    hidden.set_active(true);
    for c in [&content, &hidden, &remove] { options.add(c) }
    d.body.add(&ways);
    d.body.add(&options);
    let model = gtk::ListStore::new(&[glib::Type::STRING; 4]);
    let table = gtk::TreeView::with_model(&model);
    for (i, (title, wide)) in [("Name", 300), ("Left", 170), ("Action", 80), ("Right", 170)].into_iter().enumerate() {
        let (c, cell) = (gtk::TreeViewColumn::new(), gtk::CellRendererText::new());
        c.set_title(title);
        c.set_sizing(gtk::TreeViewColumnSizing::Fixed);
        c.set_fixed_width(wide);
        cell.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        if i == 2 { cell.set_xalign(0.5) }
        c.set_expand(i == 0);
        TreeViewColumnExt::pack_start(&c, &cell, true);
        TreeViewColumnExt::add_attribute(&c, &cell, "text", i as i32);
        table.append_column(&c);
    }
    table.set_fixed_height_mode(true);
    table.set_enable_search(false);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_min_content_height(320);
    class(&scroll, "boxed", true);
    scroll.add(&table);
    d.body.add(&scroll);
    let sum = label("", "soft");
    d.body.add(&sum);

    let plan: Rc<RefCell<Vec<(Diff, Act)>>> = Rc::default();
    let sign = |act: Act| match act { Act::ToRight => "→", Act::ToLeft => "←", Act::DropLeft => "Trash left", Act::DropRight => "Trash right", Act::Skip => "–" };
    let total = Rc::new(clone!(@weak sum, @weak start, @strong plan, @strong busy => move || {
        let plan = plan.borrow();
        let count = |test: fn(Act) -> bool| plan.iter().filter(|(_, a)| test(*a)).count();
        let (copy, gone, skip) = (count(|a| matches!(a, Act::ToLeft | Act::ToRight)), count(|a| matches!(a, Act::DropLeft | Act::DropRight)), count(|a| a == Act::Skip));
        start.set_sensitive(!busy.get() && copy + gone > 0);
        if busy.get() { return sum.set_text("Comparing...") }
        sum.set_text(&if plan.is_empty() { "Both folders are the same".into() } else {
            format!("{} to copy, {} to the trash, {} skipped.  Double-click an item to change its action. Replaced files go to the trash.",
                model::commas(copy as u64), model::commas(gone as u64), model::commas(skip as u64))
        });
    }));
    let fill = Rc::new(clone!(@weak table, @weak model, @weak remove, @strong plan, @strong way, @strong total => move || {
        table.set_model(None::<&gtk::ListStore>); // Much faster for long lists.
        model.clear();
        for (diff, act) in plan.borrow_mut().iter_mut() {
            *act = diff.act(way.get(), remove.is_active());
            let info = |s: &Option<crate::sync::Seen>| s.map_or("".into(), |s| if s.is_dir { "Folder".into() } else { format!("{}   {}", model::format_time(s.time), model::format_size(s.size)) });
            model.insert_with_values(None, &[(0, &shown(&diff.name)), (1, &info(&diff.left)), (2, &sign(*act)), (3, &info(&diff.right))]);
        }
        table.set_model(Some(&model));
        total();
    }));
    table.connect_row_activated(clone!(@weak model, @strong plan, @strong total => move |_, path, _| {
        let Some(i) = path.indices().first().map(|i| *i as usize) else { return };
        {
            let mut plan = plan.borrow_mut();
            let Some((diff, act)) = plan.get_mut(i) else { return };
            let all = diff.choices();
            *act = all[(all.iter().position(|a| a == act).unwrap_or(0) + 1) % all.len()];
            if let Some(at) = model.iter(path) { model.set_value(&at, 2, &sign(*act).to_value()) }
        }
        total();
    }));
    // Each comparison has a number, and stops when a newer one starts or the dialog is closed.
    let now = Arc::new(AtomicU64::new(0));
    let (left, right) = (left.to_path_buf(), right.to_path_buf());
    let scan = Rc::new(clone!(@weak content, @weak hidden, @strong plan, @strong busy, @strong fill, @strong now, @weak sum => move || {
        let job = now.fetch_add(1, Relaxed) + 1;
        busy.set(true);
        plan.borrow_mut().clear();
        fill();
        let (l, r, how, stop) = (left.to_path_buf(), right.to_path_buf(), (hidden.is_active(), content.is_active()), now.clone());
        background(move || compare(&l, &r, how.0, how.1, &|| stop.load(Relaxed) != job), clone!(@strong plan, @strong busy, @strong fill, @strong now, @weak sum => move |found: Option<std::io::Result<Vec<Diff>>>| {
            if now.load(Relaxed) != job { return }
            busy.set(false);
            let problem = match found {
                Some(Ok(all)) => { plan.replace(all.into_iter().map(|d| (d, Act::Skip)).collect()); None }
                Some(Err(err)) => Some(reason(&err)),
                None => Some("It failed".into()),
            };
            fill();
            if let Some(problem) = problem { sum.set_text(&format!("Could not compare: {problem}")) }
        }));
    }));
    ways.add(&choices(&[(Way::Both, "Update Both Sides", ""), (Way::ToRight, "Left to Right  →", ""), (Way::ToLeft, "←  Right to Left", "")], &Way::Both, false,
        clone!(@weak remove, @strong fill, @strong way => move |v| {
            way.set(v);
            remove.set_sensitive(v != Way::Both);
            fill();
        })));
    remove.connect_toggled(clone!(@strong fill => move |_| fill()));
    for c in [&content, &hidden] { c.connect_toggled(clone!(@strong scan => move |_| scan())); }
    scan();
    let yes = d.yes(|| None);
    now.fetch_add(1, Relaxed);
    yes.then(|| plan.take())
}

/// Lets the user add, change and remove own commands for the menu.
pub fn edit_actions(over: &gtk::Window) {
    use crate::window::{set_everywhere, state};
    loop {
        let d = Dialog::new(over, "Menu Actions", &["Add...", "Edit...", "Remove", "Close"], 440);
        d.note("Your own commands for files and folders. They appear in the menu of the items they fit.");
        let list = Picks::new(160);
        for (i, a) in state(|s| s.actions.clone()).iter().enumerate() {
            list.add("console", TEXT, &if a.patterns.is_empty() { a.name.clone() } else { format!("{}   ({})", a.name, a.patterns) }, PathBuf::from(i.to_string()));
        }
        d.body.add(&list.scroll);
        for b in &d.buttons[1..3] { b.set_sensitive(false) }
        let some = [d.buttons[1].clone(), d.buttons[2].clone()];
        list.on_pick(move |_| some.iter().for_each(|b| b.set_sensitive(true)));
        let picked = |list: &Picks| list.picked().and_then(|p| p.to_str()?.parse::<usize>().ok());
        match d.run(|| None) {
            Some(0) => if let Some(new) = edit_action(d.window.upcast_ref(), crate::state::Action { files: true, ..Default::default() }) {
                set_everywhere(|s| s.actions.push(new));
            },
            Some(1) => if let Some(i) = picked(&list) {
                if let Some(new) = edit_action(d.window.upcast_ref(), state(|s| s.actions[i].clone())) { set_everywhere(|s| s.actions[i] = new) }
            },
            Some(2) => if let Some(i) = picked(&list) { set_everywhere(|s| { s.actions.remove(i); }) },
            _ => return,
        }
    }
}

fn edit_action(over: &gtk::Window, old: crate::state::Action) -> Option<crate::state::Action> {
    let d = Dialog::new(over, "Menu Action", &["Save", "Cancel"], 440);
    let name = d.field("Name", &old.name);
    let command = d.field("Command", &old.command);
    d.note("%f is the file, %F are all selected files, %n is the name and %d is the folder. Example:  convert %f %f.png");
    let patterns = d.field("Only for names like  (empty for all)", &old.patterns);
    patterns.set_placeholder_text(Some("*.png *.jpg"));
    let boxes = [("For files", old.files), ("For folders", old.folders), ("Run in a terminal", old.terminal)].map(|(text, on)| check(text, on, |_| {}));
    for b in &boxes { d.body.add(b) }
    name.grab_focus();
    let text = |e: &gtk::Entry| e.text().trim().to_string();
    d.yes(|| {
        if text(&name).is_empty() || text(&command).is_empty() { return Some("Type a name and a command".into()) }
        (!boxes[0].is_active() && !boxes[1].is_active()).then(|| "Choose files, folders or both".into())
    }).then(|| crate::state::Action {
        name: text(&name), command: text(&command), patterns: text(&patterns),
        files: boxes[0].is_active(), folders: boxes[1].is_active(), terminal: boxes[2].is_active(),
    })
}

/// Asks for tags, a rating and a comment.
pub fn notes(over: &gtk::Window, count: usize, old: &crate::notes::Notes) -> Option<crate::notes::Notes> {
    let d = Dialog::new(over, "Tags and Rating", &["Save", "Cancel"], 420);
    if count > 1 { d.note(&format!("What you change here is set for the {count} selected items.")) }
    let tags = d.field("Tags, separated by commas", &old.tags.join(", "));
    d.body.add(&label("Rating", "soft"));
    let rating = Rc::new(Cell::new(old.rating));
    d.body.add(&choices(&[(0, "None", ""), (1, "★", ""), (2, "★★", ""), (3, "★★★", ""), (4, "★★★★", ""), (5, "★★★★★", "")], &old.rating, false,
        clone!(@strong rating => move |r| rating.set(r))));
    let comment = d.field("Comment", &old.comment);
    d.note("To find items, type tag:name or rating:3 in the search field.");
    tags.grab_focus();
    d.yes(|| None).then(|| crate::notes::Notes { tags: crate::notes::split(&tags.text()), rating: rating.get(), comment: comment.text().trim().into() })
}

/// The colour and the icon of a folder. A plain face means the usual ones.
pub fn face(over: &gtk::Window, e: &Entry, count: usize, old: &Face) -> Option<Face> {
    let d = Dialog::new(over, "Folder Colour and Icon", &["Save", "Reset", "Cancel"], 420);
    d.note(&if count > 1 { format!("For the {count} selected folders") } else { e.name.clone() });
    let now = Rc::new(RefCell::new(old.clone()));
    let shown = gtk::DrawingArea::new();
    shown.set_size_request(-1, 112);
    shown.connect_draw(clone!(@strong now => move |a, cr| {
        let (face, w) = (now.borrow(), f64::from(a.allocated_width()));
        let rgb = face.color.unwrap_or(FOLDER);
        let big = rect(w / 2.0 - 80.0, 4.0, 104.0, 104.0);
        if let Some(image) = face.picture() {
            crate::faces::fit(cr, &image, big.shrink(6.0), 1.0);
            crate::faces::fit(cr, &image, rect(w / 2.0 + 50.0, 48.0, 16.0, 16.0), 1.0);
        } else {
            icon(cr, big.x, big.y, "file_folder_large", rgb, 104.0, 1.0);
            if let Some(name) = face.symbol() { icon(cr, big.mid().0 - 19.5, big.mid().1 - 15.9, name, 0, 39.0, 0.4) }
            icon(cr, w / 2.0 + 50.0, 48.0, face.symbol().unwrap_or("file_folder"), rgb, 16.0, 1.0);
        }
        Propagation::Stop
    }));
    d.body.add(&shown);
    let change = Rc::new(clone!(@strong now, @weak shown => move |change: &dyn Fn(&mut Face)| {
        change(&mut now.borrow_mut());
        shown.queue_draw();
    }));
    let swatch = |name: &str, side: i32, draw: Box<dyn Fn(&gtk::cairo::Context)>| {
        let (b, area) = (gtk::Button::new(), gtk::DrawingArea::new());
        class(&b, "tool", true);
        b.set_tooltip_text(Some(name));
        if let Some(a) = b.accessible() { a.set_name(name) }
        area.set_size_request(side, side);
        area.set_halign(gtk::Align::Center);
        area.set_valign(gtk::Align::Center);
        area.connect_draw(move |_, cr| { draw(cr); Propagation::Stop });
        b.add(&area);
        b
    };
    let grid = |across: i32| { let g = gtk::Grid::new(); g.set_column_homogeneous(true); g.set_row_spacing(2); (g, across) };
    let place = |(g, across): &(gtk::Grid, i32), i: usize, b: &gtk::Button| { b.set_hexpand(true); g.attach(b, i as i32 % across, i as i32 / across, 1, 1) };
    d.body.add(&label("Colour", "soft"));
    let colors = grid(12);
    for (i, (name, rgb)) in crate::faces::COLORS.into_iter().enumerate() {
        let b = swatch(name, 18, Box::new(move |cr| boxed(cr, rect(0.0, 0.0, 18.0, 18.0), (rgb, 1.0), None, 9.0)));
        b.connect_clicked(clone!(@strong change => move |_| change(&|f| f.color = Some(rgb))));
        place(&colors, i, &b);
    }
    d.body.add(&colors.0);
    let own = gtk::ColorButton::new();
    own.set_title("Folder Colour");
    let part = |c: u32, by: u32| f64::from(real(c) >> by & 255) / 255.0;
    let start = old.color.unwrap_or(FOLDER);
    own.set_rgba(&gdk::RGBA::new(part(start, 16), part(start, 8), part(start, 0), 1.0));
    own.connect_color_set(clone!(@strong change => move |b| {
        let c = b.rgba();
        let rgb = [c.red(), c.green(), c.blue()].into_iter().fold(0, |sum, part| sum << 8 | (part * 255.0).round() as u32);
        change(&|f| f.color = Some(rgb));
    }));
    let line = row(8);
    line.add(&label("Another colour", ""));
    line.add(&own);
    d.body.add(&line);
    d.body.add(&label("Icon", "soft"));
    let icons = grid(10);
    for (i, name) in crate::faces::ICONS.into_iter().enumerate() {
        let b = swatch(&name.replace("file_", "").replace('_', " "), 18, Box::new(move |cr| icon(cr, 0.0, 0.0, name, TEXT, 18.0, 1.0)));
        b.connect_clicked(clone!(@strong change => move |_| change(&|f| f.icon = name.into())));
        place(&icons, i, &b);
    }
    d.body.add(&icons.0);
    let line = row(8);
    line.set_homogeneous(true);
    let (pick, none) = (gtk::Button::with_label("Own Picture..."), gtk::Button::with_label("No Icon"));
    let (win, error) = (d.window.clone(), d.error.clone());
    pick.connect_clicked(clone!(@strong change => move |_| {
        let Some(file) = pick_picture(win.upcast_ref()) else { return };
        match crate::faces::keep(&file) {
            Ok(kept) => { error.hide(); change(&|f| f.icon = kept.clone()) }
            Err(err) => { error.set_text(&format!("Could not use the picture: {}", reason(&err))); error.show() }
        }
    }));
    none.connect_clicked(clone!(@strong change => move |_| change(&|f| f.icon.clear())));
    line.pack_start(&pick, true, true, 0);
    line.pack_start(&none, true, true, 0);
    d.body.add(&line);
    match d.run(|| None) { Some(0) => Some(now.borrow().clone()), Some(1) => Some(Face::default()), _ => None }
}

fn pick_picture(over: &gtk::Window) -> Option<PathBuf> {
    let d = gtk::FileChooserDialog::with_buttons(Some("Choose a Picture"), Some(over), gtk::FileChooserAction::Open, &[("Cancel", ResponseType::Cancel), ("Choose", ResponseType::Accept)]);
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Pictures"));
    filter.add_pixbuf_formats();
    d.add_filter(filter);
    d.set_default_response(ResponseType::Accept);
    let picked = (d.run() == ResponseType::Accept).then(|| d.filename()).flatten();
    // SAFETY: the dialog belongs to this function, and nothing uses it afterwards.
    unsafe { d.destroy() }
    picked
}

/// How to change pictures: the longest side, the new ending, and whether to replace the originals.
pub fn convert(over: &gtk::Window, count: usize) -> Option<(Option<i32>, Option<String>, bool)> {
    let d = Dialog::new(over, "Resize or Convert", &["Convert", "Cancel"], 560);
    d.note(&format!("{}. Pictures keep their proportions and are never made larger.", model::plural(count)));
    let side = d.field("Longest side in pixels (empty keeps the size)", "");
    d.body.add(&choices(&[("", "Keep", ""), ("640", "640", ""), ("1280", "1280", ""), ("1920", "1920", ""), ("2560", "2560", ""), ("3840", "3840", "")], &"", false,
        clone!(@weak side => move |s| side.set_text(s))));
    d.body.add(&label("Format", "soft"));
    let ending = Rc::new(Cell::new(""));
    let formats: Vec<_> = std::iter::once(("", "Keep", "")).chain(crate::images::formats().into_iter().map(|(e, n)| (e, n, ""))).collect();
    d.body.add(&choices(&formats, &"", false, clone!(@strong ending => move |e| ending.set(e))));
    let replace = gtk::CheckButton::with_label("Replace the originals (they go to the trash)");
    d.body.add(&replace);
    side.grab_focus();
    let size = || match side.text().trim() { "" => Some(None), t => t.parse::<i32>().ok().filter(|v| (1..=30_000).contains(v)).map(Some) };
    let check = || match size() {
        None => Some("Type a number of pixels, up to 30000".into()),
        Some(None) if ending.get().is_empty() => Some("Choose a size, a format, or both".into()),
        _ => None,
    };
    d.yes(check).then(|| (size().flatten(), Some(ending.get()).filter(|e| !e.is_empty()).map(String::from), replace.is_active()))
}

/// The size of the parts that a file is cut into.
pub fn split(over: &gtk::Window, name: &str, size: u64) -> Option<u64> {
    let d = Dialog::new(over, "Split File", &["Split", "Cancel"], 400);
    d.note(&format!("“{name}” has {}. The file itself stays. The part with .001 at its end can be joined again.", format_size(size)));
    let field = d.field("Size of the parts in MB", "100");
    let bytes = |field: &gtk::Entry| field.text().trim().replace(',', ".").parse::<f64>().ok().filter(|v| *v > 0.0 && *v < 1e9).map(|v| ((v * 1e6) as u64).max(1));
    field.grab_focus();
    d.yes(|| match bytes(&field) {
        None => Some("Type a number".into()),
        Some(b) if b >= size => Some("The file is not larger than one part".into()),
        Some(b) => (size.div_ceil(b) > 999).then(|| "That would make more than 999 parts".into()),
    }).then(|| bytes(&field))?
}

/// Shows two files side by side, with their differences marked.
pub fn compare_files(over: &gtk::Window, a: &Path, b: &Path) {
    use crate::differ::{compare, Found};
    let d = Dialog::new(over, "Compare Files", &["Close"], 1000);
    let model = gtk::ListStore::new(&[glib::Type::STRING, glib::Type::STRING, glib::Type::STRING, glib::Type::STRING, glib::Type::STRING, glib::Type::STRING]);
    let table = gtk::TreeView::with_model(&model);
    for (i, title) in [String::new(), base(a).to_string_lossy().into_owned(), String::new(), base(b).to_string_lossy().into_owned()].iter().enumerate() {
        let (c, cell) = (gtk::TreeViewColumn::new(), gtk::CellRendererText::new());
        c.set_title(title);
        c.set_sizing(gtk::TreeViewColumnSizing::Fixed);
        c.set_fixed_width(if i % 2 == 0 { 50 } else { 420 });
        c.set_expand(i % 2 == 1);
        c.set_resizable(i % 2 == 1);
        cell.set_property("family", "monospace");
        if i % 2 == 0 { cell.set_xalign(1.0); cell.set_property("foreground", if bright() { "#707070" } else { "#808080" }) } else { cell.set_ellipsize(gtk::pango::EllipsizeMode::End) }
        TreeViewColumnExt::pack_start(&c, &cell, true);
        TreeViewColumnExt::add_attribute(&c, &cell, "text", i as i32);
        TreeViewColumnExt::add_attribute(&c, &cell, "cell-background", if i < 2 { 4 } else { 5 });
        table.append_column(&c);
    }
    table.set_fixed_height_mode(true);
    table.set_enable_search(false);
    let scroll = gtk::ScrolledWindow::new(gtk::Adjustment::NONE, gtk::Adjustment::NONE);
    scroll.set_min_content_height(460);
    class(&scroll, "boxed", true);
    scroll.add(&table);
    let (line, sum, next) = (row(8), label("Comparing...", "soft"), gtk::Button::with_label("Next Difference"));
    sum.set_hexpand(true);
    next.set_sensitive(false);
    line.add(&sum);
    line.add(&next);
    d.body.add(&line);
    d.body.add(&scroll);
    // The first line of every difference.
    let marks: Rc<RefCell<Vec<usize>>> = Rc::default();
    let at = Rc::new(Cell::new(usize::MAX));
    next.connect_clicked(clone!(@weak table, @strong marks, @strong at => move |_| {
        let marks = marks.borrow().clone();
        if marks.is_empty() { return }
        at.set(at.get().wrapping_add(1) % marks.len());
        let path = gtk::TreePath::from_indicesv(&[marks[at.get()] as i32]);
        table.scroll_to_cell(Some(&path), None::<&gtk::TreeViewColumn>, true, 0.3, 0.0);
        table.selection().select_path(&path);
    }));
    let (x, y) = (a.to_path_buf(), b.to_path_buf());
    background(move || compare(&x, &y), clone!(@weak table, @weak sum, @weak next, @strong marks => move |found: Option<std::io::Result<Found>>| {
        let text = match found {
            Some(Ok(Found::Same)) => "✓  Both files are the same".into(),
            Some(Ok(Found::Bytes(at))) => format!("These files are not text. They are different from byte {} on.", crate::model::commas(at + 1)),
            Some(Ok(Found::Lines(lines))) => {
                table.set_model(None::<&gtk::ListStore>);
                let mut before = true;
                for (i, l) in lines.iter().enumerate() {
                    if !l.same && before { marks.borrow_mut().push(i) }
                    before = l.same;
                    let part = |p: &Option<(usize, String)>| p.as_ref().map_or((String::new(), String::new()), |(n, t)| (n.to_string(), t.chars().take(2000).collect::<String>().replace('\0', " ")));
                    let ((n, left), (m, right)) = (part(&l.left), part(&l.right));
                    // Red for what the left has, green for the right, and grey for a gap.
                    let (none, old, new) = if bright() { ("#ededed", "#fbdad8", "#d5efd8") } else { ("#262626", "#4a2526", "#234029") };
                    let shade = |has: bool, rgb: &str| (!l.same).then(|| if has { rgb.to_string() } else { none.to_string() });
                    model.insert_with_values(None, &[(0, &n), (1, &left), (2, &m), (3, &right), (4, &shade(l.left.is_some(), old)), (5, &shade(l.right.is_some(), new))]);
                }
                table.set_model(Some(&model));
                next.set_sensitive(!marks.borrow().is_empty());
                match marks.borrow().len() { 0 => "Only the ends of lines are different".into(), 1 => "1 difference".into(), n => format!("{} differences", crate::model::commas(n as u64)) }
            }
            Some(Err(err)) => format!("Could not compare: {}", reason(&err)),
            None => "It failed".into(),
        };
        sum.set_text(&text);
        if next.is_sensitive() { next.emit_clicked() }
    }));
    d.run(|| None);
}

/// A simple editor for text files that need administrator rights. True if the file was saved.
pub fn editor(over: &gtk::Window, admin: &Arc<crate::admin::Admin>, path: &Path, text: &str, stamp: crate::admin::Stamp) -> bool {
    let d = Dialog::new(over, &format!("{} (Administrator)", base(path).to_string_lossy()), &["Save", "Cancel"], 820);
    d.window.set_resizable(true);
    d.note(&shown(path));
    let none = gtk::Adjustment::NONE;
    let (scroll, page) = (gtk::ScrolledWindow::new(none, none), gtk::TextView::new());
    scroll.set_min_content_height(460);
    class(&scroll, "boxed", true);
    page.set_monospace(true);
    page.set_left_margin(8);
    page.set_top_margin(6);
    scroll.add(&page);
    d.body.pack_start(&scroll, true, true, 0);
    let Some(buffer) = page.buffer() else { return false };
    buffer.set_text(text);
    buffer.set_modified(false);
    buffer.place_cursor(&buffer.start_iter());
    page.grab_focus();
    let save = || {
        let (a, b) = buffer.bounds();
        let text = buffer.text(&a, &b, true).unwrap_or_default().to_string();
        admin.run(Op::Save(P(path.into()), text, stamp.clone()), &|| false).err().map(|err| format!("Could not save: {}", reason(&err)))
    };
    loop {
        if d.yes(save) { return true }
        if !buffer.is_modified() || confirm(d.window.upcast_ref(), "Discard your changes?", "What you typed is not saved yet.", "Discard", true) { return false }
    }
}
