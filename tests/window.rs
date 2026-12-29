// SPDX-License-Identifier: GPL-3.0-or-later
//! Drives the real window. Needs a display, such as `xvfb-run cargo test`.
//! With VOXEL_SHOTS=folder, it also saves pictures of the window there.
//!
//! Every test works in a new folder of its own below target/tmp. No test empties the trash or clears
//! a folder, because a mistake in this setup must never reach real files.
use gtk::gdk::{self, DragAction, ModifierType as Mods};
use gtk::glib::{self, translate::*};
use gtk::prelude::*;
use gtk::ResponseType::{Cancel, Other};
use std::cell::Cell;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, Instant};
use voxel::model::{NETWORK, RECENT, STARRED, TRASH};
use voxel::window::{state, windows, Window};

thread_local! { static COUNT: Cell<u32> = const { Cell::new(0) } }

struct T { d: PathBuf, w: Rc<Window> }

fn pump(ms: u64) {
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        if !glib::MainContext::default().iteration(false) { std::thread::sleep(Duration::from_millis(1)) }
    }
}

#[track_caller]
fn wait(what: &str, test: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(8);
    while !test() {
        assert!(Instant::now() < end, "waited too long for: {what}");
        if !glib::MainContext::default().iteration(false) { std::thread::sleep(Duration::from_millis(1)) }
    }
}

fn all<W: IsA<gtk::Widget>>(root: &impl IsA<gtk::Widget>) -> Vec<W> {
    let (mut out, mut todo) = (vec![], vec![root.clone().upcast::<gtk::Widget>()]);
    while let Some(at) = todo.pop() {
        if let Some(c) = at.downcast_ref::<gtk::Container>() { todo.extend(c.children().into_iter().rev()) }
        if let Ok(w) = at.downcast::<W>() { out.push(w) }
    }
    out
}

fn dialogs() -> Vec<gtk::Dialog> {
    gtk::Window::list_toplevels().into_iter().filter_map(|w| w.downcast::<gtk::Dialog>().ok()).filter(|d| d.is_visible()).collect()
}

/// Answers the next dialog that opens. Dialogs wait in their own loop, so this has to be set up before.
fn answer(action: impl FnOnce(&gtk::Dialog) + 'static) {
    let mut action = Some(action);
    let old: HashSet<usize> = dialogs().iter().map(|d| d.as_ptr() as usize).collect();
    let mut tries = 0;
    glib::timeout_add_local(Duration::from_millis(30), move || {
        tries += 1;
        if let Some(d) = dialogs().iter().find(|d| !old.contains(&(d.as_ptr() as usize))) {
            if let Some(action) = action.take() { action(d) }
            return glib::ControlFlow::Break;
        }
        if tries > 200 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
    });
}

fn press(d: &gtk::Dialog, text: &str) {
    all::<gtk::Button>(d).into_iter().find(|b| b.label().is_some_and(|l| l == text)).unwrap_or_else(|| panic!("no button {text}")).emit_clicked();
}

fn snap(window: &impl IsA<gtk::Widget>, name: &str) {
    let Some(folder) = std::env::var_os("VOXEL_SHOTS") else { return };
    pump(250);
    let Some(w) = window.window() else { return println!("    no picture of {name}") };
    let pix = w.pixbuf(0, 0, w.width(), w.height()).unwrap();
    pix.savev(Path::new(&folder).join(format!("{name}.png")), "png", &[]).unwrap();
}

/// Sends a mouse event to the file list.
fn mouse(area: &gtk::DrawingArea, kind: gdk::EventType, (x, y): (f64, f64), button: u32, state: Mods) {
    // SAFETY: the event is made for its type, owns its references, and is freed once.
    unsafe {
        let e = gdk::ffi::gdk_event_new(kind.into_glib());
        let window: *mut gdk::ffi::GdkWindow = area.window().unwrap().to_glib_full();
        let device = area.display().default_seat().unwrap().pointer().unwrap();
        gdk::ffi::gdk_event_set_device(e, device.to_glib_none().0);
        if kind == gdk::EventType::MotionNotify {
            let m = &mut (*e).motion;
            (m.window, m.x, m.y, m.state, m.send_event) = (window, x, y, state.bits(), 1);
        } else {
            let b = &mut (*e).button;
            (b.window, b.x, b.y, b.state, b.button, b.send_event) = (window, x, y, state.bits(), button, 1);
        }
        gtk::ffi::gtk_main_do_event(e);
        gdk::ffi::gdk_event_free(e);
    }
}

/// Turns the wheel once, or presses a key.
fn wheel_or_key(on: &impl IsA<gtk::Widget>, (x, y): (f64, f64), up: Option<bool>, key: u32, state: Mods) {
    // SAFETY: the event is made for its type, owns its references, and is freed once.
    unsafe {
        let e = gdk::ffi::gdk_event_new(if up.is_some() { gdk::EventType::Scroll } else { gdk::EventType::KeyPress }.into_glib());
        let window: *mut gdk::ffi::GdkWindow = on.window().unwrap().to_glib_full();
        let seat = on.display().default_seat().unwrap();
        let device = if up.is_some() { seat.pointer() } else { seat.keyboard() }.unwrap();
        gdk::ffi::gdk_event_set_device(e, device.to_glib_none().0);
        if let Some(up) = up {
            let s = &mut (*e).scroll;
            (s.window, s.x, s.y, s.state, s.send_event) = (window, x, y, state.bits(), 1);
            s.direction = if up { gdk::ScrollDirection::Up } else { gdk::ScrollDirection::Down }.into_glib();
        } else {
            let k = &mut (*e).key;
            (k.window, k.keyval, k.state, k.send_event) = (window, key, state.bits(), 1);
        }
        gtk::ffi::gtk_main_do_event(e);
        gdk::ffi::gdk_event_free(e);
    }
}

impl T {
    fn new() -> T {
        let n = COUNT.replace(COUNT.get() + 1);
        let d = glib::home_dir().join(format!("t{n}/work"));
        assert!(d.starts_with(env!("CARGO_TARGET_TMPDIR")), "tests must stay in their own folder");
        fs::create_dir_all(d.join("sub")).unwrap();
        fs::write(d.join("a.txt"), "hello").unwrap();
        fs::write(d.join("b.py"), "print(1)").unwrap();
        state(|s| *s = Default::default());
        let t = T { w: Window::open_new(Some(d.clone()), None), d };
        t.shows(&["sub", "a.txt", "b.py"]);
        t
    }
    fn p(&self, name: &str) -> PathBuf { self.d.join(name) }
    /// The shown names. In the trash, only those from these tests.
    fn names(&self) -> Vec<String> {
        let (pane, own) = (self.w.pane(), voxel::trash::home_trash());
        let trash = pane.folder() == Path::new(TRASH);
        let l = pane.view.list.borrow();
        l.entries.iter().filter(|e| !trash || e.path.starts_with(&own)).map(|e| e.name.clone()).collect()
    }
    #[track_caller]
    fn shows(&self, names: &[&str]) {
        let end = Instant::now() + Duration::from_secs(8);
        while self.names() != names {
            assert!(Instant::now() < end, "wanted {names:?}, got {:?}", self.names());
            pump(2);
        }
    }
    #[track_caller]
    fn idle(&self) { wait("jobs", || self.w.busy.get() == 0); pump(60) }
    fn pick(&self, names: &[&str]) { self.w.pane().view.select_paths(&names.iter().map(|n| self.p(n)).collect()) }
    fn at(&self, name: &str) -> (f64, f64) {
        let pane = self.w.pane();
        let l = pane.view.list.borrow();
        let r = l.rect_of(l.entries.iter().position(|e| e.name == name).unwrap());
        (r.x + 30.0, r.y + r.h / 2.0)
    }
    fn click(&self, name: &str, state: Mods) {
        let (at, area) = (self.at(name), self.w.pane().view.area.clone());
        mouse(&area, gdk::EventType::ButtonPress, at, 1, state);
        mouse(&area, gdk::EventType::ButtonRelease, at, 1, state | Mods::BUTTON1_MASK);
    }
    fn selected(&self) -> Vec<String> { self.w.pane().view.selection().iter().map(|e| e.name.clone()).collect() }
    fn read(&self, name: &str) -> String { fs::read_to_string(self.p(name)).unwrap_or_else(|e| panic!("{name}: {e}")) }
    fn go(&self, to: &Path) { self.w.go(&self.w.pane(), to) }
    /// Types a new name in the open rename field.
    fn type_name(&self, name: &str) {
        wait("rename field", || self.w.pane().view.editing());
        let e = self.w.pane().view.editor().unwrap();
        e.set_text(name);
        e.emit_activate();
    }
}

impl Drop for T {
    fn drop(&mut self) {
        for w in windows() { w.win.close() }
        pump(40);
    }
}

fn mouse_and_navigation() {
    let t = T::new();
    t.click("a.txt", Mods::empty());
    assert_eq!(t.selected(), ["a.txt"]);
    t.click("b.py", Mods::CONTROL_MASK);
    assert_eq!(t.selected(), ["a.txt", "b.py"]);
    t.click("sub", Mods::empty());
    t.click("b.py", Mods::SHIFT_MASK);
    assert_eq!(t.selected().len(), 3);
    t.click("sub", Mods::empty());
    mouse(&t.w.pane().view.area, gdk::EventType::DoubleButtonPress, t.at("sub"), 1, Mods::empty());
    assert_eq!(t.w.pane().folder(), t.p("sub"));
    t.shows(&[]);
    t.w.press("A-Left");
    t.shows(&["sub", "a.txt", "b.py"]);
    t.w.press("A-Right");
    t.shows(&[]);
    t.w.press("A-Up");
    t.shows(&["sub", "a.txt", "b.py"]);
    wait("folder that was left", || t.selected() == ["sub"]);
}

fn rubber_band() {
    let t = T::new();
    let area = t.w.pane().view.area.clone();
    let ((x, y), (_, end)) = (t.at("sub"), t.at("a.txt"));
    mouse(&area, gdk::EventType::ButtonPress, (x + 250.0, end + 1.0), 1, Mods::empty());
    mouse(&area, gdk::EventType::MotionNotify, (x + 100.0, y), 1, Mods::BUTTON1_MASK);
    assert_eq!(t.selected(), ["sub", "a.txt"]);
    mouse(&area, gdk::EventType::ButtonRelease, (x + 100.0, y), 1, Mods::BUTTON1_MASK);
    assert!(!t.w.pane().view.pressed_now());
}

fn new_rename_undo_redo() {
    let t = T::new();
    t.w.new_folder();
    t.type_name("fresh");
    wait("rename", || t.p("fresh").is_dir());
    t.w.step_back(true);
    wait("undo", || t.p("New Folder").is_dir());
    t.idle();
    t.w.step_back(true);
    wait("undo", || !t.p("New Folder").exists());
    t.idle();
    t.w.step_back(false);
    wait("redo", || t.p("New Folder").is_dir());
    t.idle();
}

fn copy_cut_paste() {
    let t = T::new();
    t.pick(&["a.txt"]);
    t.w.copy(false);
    t.go(&t.p("sub"));
    t.shows(&[]);
    t.w.paste();
    t.shows(&["a.txt"]);
    t.idle();
    t.go(&t.d);
    t.shows(&["sub", "a.txt", "b.py"]);
    t.pick(&["b.py"]);
    t.w.copy(true);
    wait("faded file", || t.w.pane().view.list.borrow().cut.contains(&t.p("b.py")));
    t.go(&t.p("sub"));
    t.w.paste();
    t.shows(&["a.txt", "b.py"]);
    assert!(!t.p("b.py").exists());
    t.idle();
    voxel::widgets::clipboard().set_text("words");
    t.w.paste();
    t.type_name("typed.txt");
    wait("text file", || t.p("sub/typed.txt").exists());
    assert_eq!(t.read("sub/typed.txt"), "words");
    let pix = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 9, 7).unwrap();
    pix.fill(0x4772b3ff);
    voxel::widgets::clipboard().set_image(&pix);
    t.w.paste();
    wait("picture", || gtk::gdk_pixbuf::Pixbuf::file_info(t.p("sub/Pasted Image.png")).is_some_and(|i| i.1 == 9));
}

fn conflict_dialog() {
    let t = T::new();
    fs::write(t.p("sub/a.txt"), "old").unwrap();
    answer(|d| { snap(d, "d_conflict"); press(d, "Keep Both") });
    t.w.transfer(vec![t.p("a.txt")], &t.p("sub"), false);
    t.idle();
    assert_eq!((t.read("sub/a.txt").as_str(), t.read("sub/a_001.txt").as_str()), ("old", "hello"));
    answer(|d| press(d, "Replace"));
    t.w.transfer(vec![t.p("a.txt")], &t.p("sub"), false);
    t.idle();
    assert_eq!(t.read("sub/a.txt"), "hello");
    t.w.step_back(true);
    t.idle();
    assert_eq!(t.read("sub/a.txt"), "old");
    answer(|d| d.response(Cancel));
    t.w.transfer(vec![t.p("a.txt")], &t.p("sub"), true);
    t.idle();
    assert!(t.p("a.txt").exists());
}

fn trash_view() {
    let t = T::new();
    fs::write(t.p("trash me.txt"), "x").unwrap();
    t.shows(&["sub", "a.txt", "b.py", "trash me.txt"]);
    t.pick(&["trash me.txt"]);
    answer(|d| press(d, "Delete"));
    t.w.delete();
    t.shows(&["sub", "a.txt", "b.py"]);
    t.idle();
    t.go(Path::new(TRASH));
    wait("the item in the trash", || t.names().contains(&"trash me.txt".to_string()));
    let pane = t.w.pane();
    let mine = pane.view.list.borrow().entries.iter().find(|e| e.name == "trash me.txt").unwrap().clone();
    assert!((voxel::model::now() - mine.mtime).abs() < 60, "shows the date of deletion");
    let path = HashSet::from([mine.path.clone()]);
    pane.view.select_paths(&path);
    // Enter must pick Cancel in dialogs that destroy something.
    answer(|d| { d.activate_default(); });
    t.w.delete_forever();
    t.idle();
    assert!(mine.path.exists());
    pane.view.select_paths(&path);
    t.w.restore();
    wait("restore", || t.p("trash me.txt").exists());
    t.idle();
}

fn search() {
    let t = T::new();
    fs::create_dir_all(t.p("sub/deep")).unwrap();
    fs::write(t.p("sub/deep/apple.txt"), "the Needle here").unwrap();
    t.w.search.set_text("a.t");
    t.shows(&["a.txt"]);
    t.w.search.set_text("apple");
    t.shows(&[]);
    t.w.search_deep();
    t.shows(&["sub/deep/apple.txt"]);
    t.w.search.set_text("");
    t.shows(&["sub", "a.txt", "b.py"]);
    t.w.set_inside(true);
    t.w.search.set_text("needle");
    t.w.search_deep();
    t.shows(&["sub/deep/apple.txt"]);
    t.w.search.set_text("");
    t.shows(&["sub", "a.txt", "b.py"]);
    fs::write(t.p("big.bin"), vec![0; 2_000_000]).unwrap();
    t.shows(&["sub", "a.txt", "b.py", "big.bin"]); // The folder is watched for changes.
    pump(400);
    t.w.set_limits(0, 1_000_000);
    t.shows(&["big.bin"]);
    fs::File::open(t.p("a.txt")).unwrap().set_modified(std::time::UNIX_EPOCH).unwrap();
    t.w.set_limits(1, 0);
    t.w.press("F5");
    t.shows(&["sub", "b.py", "big.bin"]);
}

fn tabs() {
    let t = T::new();
    let p = t.w.pane();
    t.pick(&["b.py"]);
    t.w.new_tab(&p, &t.p("sub"));
    t.shows(&[]);
    t.w.pick_tab(&p, 0);
    t.shows(&["sub", "a.txt", "b.py"]);
    wait("kept selection", || t.selected() == ["b.py"]);
    t.w.close_tab(&p, 1);
    assert_eq!(p.tabs(), 1);
    t.w.press("C-S-t");
    t.shows(&[]);
    t.w.press("C-Tab");
    t.shows(&["sub", "a.txt", "b.py"]);
    t.w.press("C-S-ISO_Left_Tab");
    t.shows(&[]);
    t.w.press("C-w");
    t.shows(&["sub", "a.txt", "b.py"]);
    t.w.press("C-w"); // The last tab closes the window.
    wait("closed window", || windows().is_empty());
}

fn drop_on_folder() {
    let t = T::new();
    t.w.dropped(vec![t.p("a.txt")], &t.d, DragAction::MOVE); // Already there.
    assert_eq!(t.w.busy.get(), 0);
    t.w.dropped(vec![t.p("a.txt")], &t.p("sub"), DragAction::LINK);
    t.idle();
    assert_eq!(fs::read_link(t.p("sub/a.txt")).unwrap(), t.p("a.txt"));
    t.w.dropped(vec![t.p("b.py")], &t.p("sub"), DragAction::MOVE);
    t.shows(&["sub", "a.txt"]);
    t.idle();
    assert!(t.p("sub/b.py").exists());
    t.w.dropped(vec![t.p("a.txt")], Path::new(TRASH), DragAction::MOVE);
    t.shows(&["sub"]);
    t.idle();
}

fn batch_rename() {
    let t = T::new();
    t.pick(&["a.txt", "b.py"]);
    answer(|d| {
        let fields = all::<gtk::Entry>(d);
        fields[2].set_text("same{x");
        fields[2].set_text("file {n:02}");
        snap(d, "d_rename");
        d.response(Other(0));
    });
    t.w.start_rename();
    t.shows(&["sub", "file 01.txt", "file 02.py"]);
    t.w.step_back(true);
    t.shows(&["sub", "a.txt", "b.py"]);
    t.idle();
}

fn archive_round_trip() {
    let t = T::new();
    t.pick(&["sub", "a.txt"]);
    answer(|d| {
        snap(d, "d_compress");
        let fields = all::<gtk::Entry>(d);
        fields[0].set_text("pack");
        fields[1].set_text("key");
        d.response(Other(0));
    });
    t.w.compress();
    t.shows(&["sub", "a.txt", "b.py", "pack.zip"]);
    t.idle();
    t.pick(&["pack.zip"]);
    answer(|d| { all::<gtk::Entry>(d)[0].set_text("key"); d.response(Other(0)) });
    t.w.extract(None);
    wait("extract", || t.p("pack/a.txt").exists());
    t.idle();
    assert_eq!(t.read("pack/a.txt"), "hello");
    assert!(t.p("pack/sub").is_dir());
}

fn duplicate_gather_links() {
    let t = T::new();
    t.pick(&["a.txt"]);
    t.w.duplicate();
    t.shows(&["sub", "a.txt", "a_001.txt", "b.py"]);
    t.idle();
    t.pick(&["a_001.txt", "b.py"]);
    t.w.gather();
    t.type_name("both");
    wait("gather", || t.p("both/b.py").exists());
    t.idle();
    t.pick(&["a.txt"]);
    t.w.copy(false);
    t.go(&t.p("sub"));
    t.shows(&[]);
    t.w.paste_links();
    wait("link", || fs::read_link(t.p("sub/a.txt")).is_ok());
    t.idle();
}

fn path_bar() {
    let t = T::new();
    let typed = |text: &str| {
        t.w.path.edit();
        t.w.path.entry.set_text(text);
        t.w.path.entry.emit_activate();
    };
    typed("sub");
    t.shows(&[]);
    typed(&format!("~/{}/a.txt", t.d.strip_prefix(glib::home_dir()).unwrap().display()));
    wait("file", || t.selected() == ["a.txt"]);
    typed("trash:");
    assert_eq!(t.w.pane().folder(), Path::new(TRASH));
    answer(|d| d.response(Other(0)));
    typed(t.p("x/y").to_str().unwrap());
    assert!(t.p("x/y").is_dir());
    assert_eq!(t.w.pane().folder(), t.p("x/y"));
    answer(|d| d.response(Cancel));
    typed("nothing");
    assert!(!t.p("x/y/nothing").exists());
    assert_eq!(voxel::window::hide_password("smb://me:pw@host/x"), "smb://me@host/x");
    assert_eq!(voxel::window::hide_password("sftp://host:22/a:b@c"), "sftp://host:22/a:b@c");
}

fn split_view() {
    let t = T::new();
    t.w.press("F3");
    wait("second list", || t.w.panes().len() == 2 && !t.names().is_empty());
    t.go(&t.p("sub"));
    t.shows(&[]);
    let left = t.w.other().unwrap();
    assert_eq!(left.folder(), t.d);
    t.w.press("F6");
    assert!(Rc::ptr_eq(&t.w.pane(), &left));
    t.pick(&["a.txt"]);
    t.w.send_across(false);
    wait("copy across", || t.p("sub/a.txt").exists());
    t.idle();
    t.pick(&["b.py"]);
    t.w.send_across(true);
    t.shows(&["sub", "a.txt"]);
    t.idle();
    assert!(t.p("sub/b.py").exists());
    // Typing in the search field only filters the side with the focus.
    t.w.search.set_text("a.t");
    t.shows(&["a.txt"]);
    assert_eq!(t.w.other().unwrap().view.list.borrow().entries.len(), 2);
    snap(&t.w.win, "split");
    t.w.press("C-w");
    assert_eq!(t.w.panes().len(), 1);
    assert_eq!(t.w.pane().folder(), t.p("sub"));
}

fn bookmarks_and_settings() {
    let t = T::new();
    t.w.add_bookmark(None);
    t.w.add_bookmark(Some(&t.p("sub")));
    t.w.add_bookmark(None);
    assert_eq!(state(|s| s.bookmarks.len()), 2);
    t.w.move_bookmark(&t.p("sub"), -1);
    assert_eq!(state(|s| s.bookmarks[0].clone()), t.p("sub").to_str().unwrap());
    t.w.press("C-3");
    t.w.new_tab(&t.w.pane(), &t.p("sub"));
    t.shows(&[]);
    t.w.win.close();
    wait("closed window", || windows().is_empty());
    let saved = voxel::state::State::load();
    assert_eq!((saved.look(&t.d).mode.as_str(), saved.bookmarks.len(), saved.tabs.len()), ("thumbs", 2, 2));
    state(|s| s.reopen = true);
    let w = Window::open_new(None, None);
    assert_eq!((w.pane().tabs(), w.pane().folder()), (2, t.d.clone()));
}

fn single_click_and_missing_folder() {
    let t = T::new();
    voxel::window::set_everywhere(|s| s.single = true);
    t.click("sub", Mods::empty());
    t.shows(&[]);
    fs::remove_dir(t.p("sub")).unwrap();
    t.shows(&["a.txt", "b.py"]); // Falls back to the nearest folder.
    assert!(t.w.pane().toast.message().contains("no longer exists"));
}

fn undo_button() {
    let t = T::new();
    state(|s| s.confirm = false);
    t.pick(&["a.txt"]);
    t.w.delete();
    t.shows(&["sub", "b.py"]);
    t.idle();
    t.w.pane().toast.press();
    t.shows(&["sub", "a.txt", "b.py"]);
    t.idle();
}

fn hidden_files_and_keys() {
    let t = T::new();
    fs::write(t.p(".secret"), "").unwrap();
    t.w.press("C-h");
    t.shows(&["sub", ".secret", "a.txt", "b.py"]);
    t.w.press("C-h");
    t.shows(&["sub", "a.txt", "b.py"]);
    let v = t.w.pane().view.clone();
    use gdk::keys::constants as k;
    v.key(k::Down, Mods::empty());
    v.key(k::Down, Mods::empty());
    assert_eq!(t.selected(), ["a.txt"]);
    v.key(k::End, Mods::SHIFT_MASK);
    assert_eq!(t.selected(), ["a.txt", "b.py"]);
    v.invert_selection();
    assert_eq!(t.selected(), ["sub"]);
    // A shortcut for the list must not run while typing.
    t.w.press("C-f");
    pump(50);
    assert!(!t.w.press("x"));
}

fn dialogs_and_menus() {
    let t = T::new();
    t.pick(&["a.txt"]);
    answer(|d| {
        press(d, "Calculate SHA-256");
        let d = d.clone();
        glib::timeout_add_local_once(Duration::from_millis(400), move || {
            let sum = all::<gtk::Entry>(&d)[0].text();
            assert_eq!(sum, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824");
            all::<gtk::CheckButton>(&d).iter().find(|c| !c.is_active()).unwrap().set_active(true);
            snap(&d, "d_properties");
            d.response(Cancel);
        });
    });
    use std::os::unix::fs::PermissionsExt;
    let mode = || fs::metadata(t.p("a.txt")).unwrap().permissions().mode();
    let before = mode();
    t.w.properties();
    assert_ne!(mode(), before);
    answer(|d| { snap(d, "d_look"); d.response(Cancel) });
    t.w.quick_look();
    answer(|d| {
        snap(d, "d_prefs");
        all::<gtk::CheckButton>(d).iter().find(|c| c.label().is_some_and(|l| l.contains("Blender"))).unwrap().set_active(true);
        d.response(Cancel);
    });
    voxel::dialogs::preferences(&t.w);
    assert!(state(|s| s.classic));
    answer(|d| { snap(d, "d_keys"); d.response(Cancel) });
    voxel::dialogs::shortcuts(&t.w.win);
    answer(|d| { snap(d, "d_with"); d.response(Cancel) });
    assert!(voxel::dialogs::open_with(&t.w.win, "a.txt", "text/plain").is_none());
    let places: Vec<_> = voxel::model::system_folders().into_iter().map(|(n, i, p)| voxel::desktop::Place::folder(n, i, p)).collect();
    answer(|d| { snap(d, "d_pick"); d.response(Other(0)) });
    assert_eq!(voxel::dialogs::pick_folder(&t.w.win, "Copy 1 item to", "Copy", &t.d, &places), Some(t.d.clone()));
    answer(|d| { all::<gtk::Entry>(d)[0].set_text("*.p?"); d.response(Other(0)) });
    t.w.select_matching();
    assert_eq!(t.selected(), ["b.py"]);
    let shut = |m: gtk::Menu, name: &str| {
        pump(150);
        snap(&m, name);
        m.popdown();
        m.emit_by_name::<()>("deactivate", &[]);
        pump(350);
    };
    shut(t.w.menu(true), "m_file");
    t.w.pane().view.select_all(false);
    shut(t.w.menu(true), "m_folder");
    shut(t.w.app_menu(), "m_app");
    t.w.display_popover();
    snap(&t.w.win, "p_display");
    pump(50);
}

fn filters_and_popover() {
    let t = T::new();
    t.w.filter_popover();
    snap(&t.w.win, "p_filter");
    t.w.set(|s| s.kinds.retain(|k| k != "script"), false);
    t.shows(&["sub", "a.txt"]);
    t.w.set(|s| s.filter = false, false);
    t.shows(&["sub", "a.txt", "b.py"]);
    t.w.set(|s| s.depth = 1, true);
    fs::write(t.p("sub/in.txt"), "").unwrap();
    t.w.press("F5");
    t.shows(&["sub", "a.txt", "b.py", "sub/in.txt"]);
}

fn previews_and_pictures() {
    let t = T::new();
    for n in ["Documents", "Downloads", "Pictures", "Music"] { fs::create_dir_all(glib::home_dir().join(n)).unwrap() }
    let pix = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 640, 360).unwrap();
    for (n, rgb) in [("forest.png", 0x3b6e4aff_u32), ("sunset.jpg", 0xc8763dff)] {
        pix.fill(rgb);
        pix.savev(t.p(n), if n.ends_with("png") { "png" } else { "jpeg" }, &[]).unwrap();
    }
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join("assets");
    fs::copy(assets.join("Inter.ttf"), t.p("Inter.ttf")).unwrap();
    fs::copy(assets.join("app.svg"), t.p("logo.svg")).unwrap();
    fs::write(t.p("scene.blend"), blend()).unwrap();
    for n in ["final.zip", "theme.mp3", "credits.pdf", "a very long file name that needs two lines.csv"] { fs::write(t.p(n), "x").unwrap() }
    wait("files", || t.names().len() == 12);
    for (n, kind, wide) in [("forest.png", "image", 256), ("sunset.jpg", "image", 256), ("Inter.ttf", "font", 256), ("logo.svg", "object", 256), ("scene.blend", "blend", 2)] {
        let made = voxel::thumbs::make(&t.p(n), kind, 0, 256).and_then(voxel::thumbs::surface);
        assert_eq!(made.unwrap_or_else(|| panic!("no preview of {n}")).width(), wide, "{n}");
    }
    // Videos and PDF files need other programs, which the package only recommends.
    let made = std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", "testsrc=s=320x240:d=2", "-pix_fmt", "yuv420p"])
        .arg(t.p("sub/clip.mp4")).status();
    if made.is_ok_and(|s| s.success()) {
        let made = voxel::thumbs::make(&t.p("sub/clip.mp4"), "movie", 0, 256).and_then(voxel::thumbs::surface);
        assert_eq!(made.expect("no preview of a video").width(), 256);
    } else { println!("    SKIPPED video preview: no ffmpeg") }
    if std::process::Command::new("pdftoppm").arg("-v").output().is_ok() {
        let pdf = "%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
            3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 100]>>endobj\ntrailer<</Root 1 0 R>>";
        fs::write(t.p("sub/page.pdf"), pdf).unwrap();
        let made = voxel::thumbs::make(&t.p("sub/page.pdf"), "object", 0, 256).and_then(voxel::thumbs::surface);
        assert_eq!(made.expect("no preview of a PDF").width(), 256);
    } else { println!("    SKIPPED PDF preview: no pdftoppm") }
    t.w.add_bookmark(None);
    t.w.add_bookmark(Some(&t.p("sub")));
    pump(400);
    t.pick(&["forest.png"]);
    assert!(t.w.info.rows.borrow().iter().any(|r| r.1 == "640 × 360"));
    snap(&t.w.win, "list");
    t.w.set_mode("columns");
    snap(&t.w.win, "columns");
    t.w.set_mode("thumbs");
    pump(500);
    t.w.new_tab(&t.w.pane(), &t.p("sub"));
    t.w.pick_tab(&t.w.pane(), 0);
    t.w.pane().toast.say("Moved 2 items to the trash", false, false, Some(("Undo", Box::new(|| {}))));
    pump(300);
    snap(&t.w.win, "thumbs");
}

/// A tiny .blend file of the older kind, with a preview of 2 by 1 pixels.
fn blend() -> Vec<u8> {
    let mut out = b"BLENDER-v300TEST".to_vec();
    out.extend(16u32.to_le_bytes());
    out.extend([0; 16]);
    for n in [2u32, 1] { out.extend(n.to_le_bytes()) }
    out.extend([255, 0, 0, 255, 0, 255, 0, 255]);
    out
}

fn large_folder_is_fast() {
    let t = T::new();
    let many = t.p("many");
    fs::create_dir(&many).unwrap();
    for i in 0..20_000 { fs::write(many.join(format!("file {i}.txt")), "").unwrap() }
    let start = Instant::now();
    t.go(&many);
    wait("20,000 files", || t.w.pane().view.list.borrow().entries.len() == 20_000);
    let took = start.elapsed();
    println!("    20,000 files listed in {took:?}");
    assert!(took < Duration::from_secs(3));
    assert_eq!(t.names()[2], "file 2.txt");
}

fn stars_labels_and_lists() {
    let t = T::new();
    t.w.star(&[t.p("a.txt"), t.p("sub")]);
    t.w.set_label(&[t.p("sub")], 4);
    t.w.set_label(&[t.p("b.py")], 1);
    snap(&t.w.win, "w_labels");
    t.go(Path::new(STARRED));
    t.shows(&["sub", "a.txt"]);
    snap(&t.w.win, "w_starred");
    // Nothing can be put in the list, but its items can be renamed, and keep their stars.
    t.w.press("C-S-n");
    assert_eq!(t.w.busy.get(), 0);
    t.pick(&["a.txt"]);
    t.w.start_rename();
    t.type_name("new.txt");
    t.shows(&["sub", "new.txt"]);
    t.idle();
    assert!(t.p("new.txt").exists());
    t.w.dropped(vec![t.p("b.py")], Path::new(STARRED), DragAction::MOVE);
    t.shows(&["sub", "b.py", "new.txt"]);
    assert!(t.p("b.py").exists());
    t.pick(&["b.py", "new.txt"]);
    t.w.press("C-b");
    t.shows(&["sub"]);
    t.go(Path::new("label:Red"));
    t.shows(&["b.py"]);
    t.w.set_label(&[t.p("b.py")], 0);
    t.shows(&[]);
}

fn recent_files() {
    let t = T::new();
    let m = gtk::RecentManager::default().unwrap();
    m.add_item(&glib::filename_to_uri(t.p("a.txt"), None).unwrap());
    pump(300);
    t.go(Path::new(RECENT));
    wait("recent file", || t.names().contains(&"a.txt".to_string()));
    snap(&t.w.win, "w_recent");
    t.pick(&["a.txt"]);
    t.w.press("C-c");
    t.go(&t.p("sub"));
    t.shows(&[]);
    t.w.press("C-v");
    t.shows(&["a.txt"]);
    t.idle();
    t.go(Path::new(NETWORK));
    pump(600);
    assert_eq!(t.w.pane().folder(), Path::new(NETWORK));
    t.w.press("Delete");
    assert_eq!(t.w.busy.get(), 0);
}

fn expandable_folders() {
    let t = T::new();
    fs::write(t.p("sub/in.txt"), "x").unwrap();
    state(|s| s.tree = true);
    t.w.apply_view();
    t.w.reload(&t.w.pane());
    pump(200);
    let area = t.w.pane().view.area.clone();
    let y = t.at("sub").1;
    let x = t.w.pane().view.list.borrow().rect_of(0).x + 8.0;
    mouse(&area, gdk::EventType::ButtonPress, (x, y), 1, Mods::empty());
    mouse(&area, gdk::EventType::ButtonRelease, (x, y), 1, Mods::BUTTON1_MASK);
    t.shows(&["sub", "in.txt", "a.txt", "b.py"]);
    snap(&t.w.win, "w_tree");
    // The open folder is watched too.
    fs::write(t.p("sub/later.txt"), "x").unwrap();
    t.shows(&["sub", "in.txt", "later.txt", "a.txt", "b.py"]);
    t.pick(&["sub/in.txt"]);
    t.w.start_rename();
    t.type_name("out.txt");
    t.shows(&["sub", "later.txt", "out.txt", "a.txt", "b.py"]);
    t.idle();
    t.w.set_mode("thumbs");
    t.shows(&["sub", "a.txt", "b.py"]);
    t.w.set_mode("list");
    t.shows(&["sub", "later.txt", "out.txt", "a.txt", "b.py"]);
    let pane = t.w.pane();
    t.w.expand(&pane, &t.p("sub"));
    t.shows(&["sub", "a.txt", "b.py"]);
}

fn columns_and_folder_sizes() {
    let t = T::new();
    fs::create_dir(t.p("large")).unwrap();
    fs::write(t.p("large/data"), vec![1; 300_000]).unwrap();
    fs::write(t.p("sub/data"), vec![1; 3000]).unwrap();
    state(|s| {
        (s.sort, s.folders) = ("size".into(), "size".into());
        s.columns = ["owner", "group", "mode", "created"].map(String::from).into();
    });
    t.w.apply_view();
    t.w.refresh();
    t.shows(&["large", "sub", "b.py", "a.txt"]);
    snap(&t.w.win, "w_columns");
    state(|s| s.folders = "items".into());
    t.w.apply_view();
    pump(300);
    snap(&t.w.win, "w_items");
    let pane = t.w.pane();
    let e = pane.view.list.borrow().entries[0].clone();
    assert_eq!(voxel::measure::get(&e, false), Some(1));
}

fn equal_files() {
    let t = T::new();
    fs::write(t.p("sub/copy.txt"), "hello").unwrap();
    t.w.find_twins();
    t.shows(&["a.txt", "sub/copy.txt"]);
    snap(&t.w.win, "w_twins");
    t.w.select_twins();
    assert_eq!(t.selected(), ["sub/copy.txt"]);
    // Once a copy is gone, the other file is not listed any more.
    fs::write(t.p("a2.txt"), "hello").unwrap();
    t.w.find_twins();
    t.shows(&["a.txt", "a2.txt", "sub/copy.txt"]);
    t.w.dropped(vec![t.p("a2.txt")], Path::new(TRASH), DragAction::MOVE);
    t.shows(&["a.txt", "sub/copy.txt"]);
    t.idle();
    t.w.dropped(vec![t.p("a.txt")], Path::new(TRASH), DragAction::MOVE);
    t.shows(&[]);
    t.idle();
    t.w.press("Escape");
    t.go(&t.p("sub"));
    t.shows(&["copy.txt"]);
}

fn tab_menu_and_keys() {
    let t = T::new();
    t.pick(&["sub"]);
    t.w.press("C-Return");
    let pane = t.w.pane();
    assert_eq!(pane.tabs(), 2);
    t.w.press("A-1");
    t.shows(&["sub", "a.txt", "b.py"]);
    let m = t.w.tab_menu(&pane, 1);
    pump(150);
    snap(&m, "m_tab");
    m.popdown();
    m.emit_by_name::<()>("deactivate", &[]);
    pump(300);
    t.w.close_tab(&pane, 1);
    assert_eq!(pane.tabs(), 1);
    // The extra mouse buttons go back and forward.
    t.go(&t.p("sub"));
    t.shows(&[]);
    mouse(&pane.view.area, gdk::EventType::ButtonPress, (200.0, 200.0), 8, Mods::empty());
    t.shows(&["sub", "a.txt", "b.py"]);
    mouse(&pane.view.area, gdk::EventType::ButtonPress, (200.0, 200.0), 9, Mods::empty());
    t.shows(&[]);
    let before = windows().len();
    t.go(&t.d);
    t.shows(&["sub", "a.txt", "b.py"]);
    t.pick(&["sub"]);
    t.w.press("S-Return");
    assert_eq!(windows().len(), before + 1);
}

fn default_app() {
    let _t = T::new();
    let data = glib::user_data_dir();
    assert!(data.starts_with(env!("CARGO_TARGET_TMPDIR")) && glib::user_config_dir().starts_with(env!("CARGO_TARGET_TMPDIR")));
    fs::create_dir_all(data.join("applications")).unwrap();
    fs::write(data.join("applications/voxel.desktop"), "[Desktop Entry]\nType=Application\nName=Voxel\nExec=true %U\nMimeType=inode/directory;\n").unwrap();
    let service = data.join("dbus-1/services/org.freedesktop.FileManager1.service");
    wait("the app list", || gtk::gio::DesktopAppInfo::new("voxel.desktop").is_some());
    voxel::desktop::make_default(true).unwrap();
    assert!(voxel::desktop::is_default());
    assert!(fs::read_to_string(&service).unwrap().contains("--service"));
    voxel::desktop::make_default(false).unwrap();
    assert!(!service.exists());
    // A file that is not from Voxel stays.
    fs::write(&service, "[D-BUS Service]\nExec=other\n").unwrap();
    voxel::desktop::make_default(true).unwrap();
    voxel::desktop::make_default(false).unwrap();
    assert!(fs::read_to_string(&service).unwrap().contains("other"));
    fs::remove_file(&service).unwrap();
}

fn dropping_text_and_dragging_rows() {
    let t = T::new();
    // Part of a selected row, but not its name, drags too. It must not start a new selection.
    t.click("a.txt", Mods::empty());
    let (_, y) = t.at("a.txt");
    let x = t.w.pane().view.list.borrow().w - 40.0;
    let area = t.w.pane().view.area.clone();
    mouse(&area, gdk::EventType::ButtonPress, (x, y), 1, Mods::empty());
    assert_eq!(t.selected(), ["a.txt"]);
    mouse(&area, gdk::EventType::ButtonRelease, (x, y), 1, Mods::BUTTON1_MASK);
    // The gaps around bookmarks take folders, and their middle is the folder itself.
    let p = voxel::widgets::SidePanel::new("Bookmarks", true, ("", ""), "", || {}, |_| {}, |_| {});
    assert_eq!(p.gap_at((50.0, 40.0)), Some(0));
    p.set(["a", "b"].map(|n| voxel::desktop::Place::folder(n.into(), "file_folder", t.p(n))).into());
    assert_eq!([10.0, 32.0, 44.0, 58.0, 72.0, 90.0].map(|y| p.gap_at((50.0, y))), [Some(0), Some(0), None, Some(1), None, Some(2)]);
}

fn views_per_folder() {
    let t = T::new();
    let mode = || t.w.pane().view.list.borrow().mode;
    use voxel::view::Mode;
    t.w.set_mode("thumbs");
    assert_eq!(mode(), Mode::Thumbs);
    t.go(&t.p("sub"));
    t.shows(&[]);
    assert_eq!(mode(), Mode::List);
    t.go(&t.d);
    t.shows(&["sub", "a.txt", "b.py"]);
    assert_eq!(mode(), Mode::Thumbs);
    // Both sides of a split view can look different.
    t.w.toggle_split();
    t.go(&t.p("sub"));
    pump(100);
    let modes: Vec<Mode> = t.w.panes().iter().map(|p| p.view.list.borrow().mode).collect();
    assert_eq!(modes, [Mode::Thumbs, Mode::List]);
    snap(&t.w.win, "w_views");
    voxel::window::set_everywhere(|s| s.own_views = false);
    assert_eq!(t.w.panes()[0].view.list.borrow().mode, Mode::List);
}

fn terminal_panel() {
    let t = T::new();
    fs::create_dir(t.p("it's here")).unwrap();
    t.w.toggle_terminal();
    let Some(term) = t.w.term() else { return println!("SKIPPED: the terminal panel needs VTE") };
    wait("shell", || term.idle() && term.place().as_ref() == Some(&t.d));
    pump(400);
    t.go(&t.p("it's here"));
    wait("the shell follows", || term.place() == Some(t.p("it's here")));
    pump(500);
    assert_eq!(t.w.pane().folder(), t.p("it's here"));
    term.feed(b"cd ../sub\r");
    wait("the list follows", || t.w.pane().folder() == t.p("sub"));
    // A running program is left alone.
    term.feed(b"echo made > file; sleep 30\r");
    t.shows(&["file"]);
    wait("program", || term.busy());
    t.go(&t.d);
    pump(300);
    assert_eq!(term.place(), Some(t.p("sub")));
    snap(&t.w.win, "w_terminal");
    term.feed(b"\x03");
    wait("shell", || term.idle());
    term.feed(b"exit\r");
    wait("panel closes", || t.w.term().is_none());
}

fn folder_tree() {
    let t = T::new();
    fs::create_dir_all(t.p("sub/deep/deeper")).unwrap();
    state(|s| s.folder_tree = true);
    t.w.win.close();
    pump(50);
    let w = Window::open_new(Some(t.p("sub/deep")), None);
    let has = |p: &Path| w.tree.rows.borrow().iter().any(|r| r.path == p);
    wait("the way to the folder", || has(&t.p("sub/deep")));
    assert!(!has(&t.p("sub/deep/deeper")));
    w.tree.toggle(&t.p("sub/deep"));
    wait("open folder", || has(&t.p("sub/deep/deeper")));
    fs::create_dir(t.p("sub/another")).unwrap();
    wait("new folder", || has(&t.p("sub/another")));
    snap(&w.win, "w_folders");
    w.tree.toggle(&t.p("sub"));
    assert!(!has(&t.p("sub/deep")));
}

fn git_marks() {
    let t = T::new();
    let run = |args: &[&str]| std::process::Command::new("git").current_dir(&t.d).args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]).args(args).output().is_ok_and(|o| o.status.success());
    if !run(&["init", "-q", "-b", "main"]) { return println!("SKIPPED: this test needs git") }
    assert!(run(&["add", "."]) && run(&["commit", "-qm", "first"]));
    fs::write(t.p("a.txt"), "changed").unwrap();
    fs::write(t.p("new.txt"), "").unwrap();
    let of = |n: &str| t.w.pane().view.list.borrow().git.as_ref().and_then(|g| g.get(&t.p(n)));
    wait("marks", || of("a.txt") == Some('M') && of("new.txt") == Some('?'));
    t.click("a.txt", Mods::empty());
    snap(&t.w.win, "w_git");
    assert!(t.w.status.left.borrow().contains("Git: main"));
    // A commit changes no file, but the marks go away.
    assert!(run(&["add", "."]) && run(&["commit", "-qm", "second"]));
    wait("no marks", || of("a.txt").is_none() && of("new.txt").is_none());
}

fn compare_folders() {
    let t = T::new();
    for (n, text) in [("left/one", "1"), ("left/both", "same"), ("right/both", "same"), ("right/two/x", "2")] {
        fs::create_dir_all(t.p(n).parent().unwrap()).unwrap();
        fs::write(t.p(n), text).unwrap();
    }
    t.shows(&["left", "right", "sub", "a.txt", "b.py"]);
    t.pick(&["left", "right"]);
    answer(|d| {
        let d = d.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let start = all::<gtk::Button>(&d).into_iter().find(|b| b.label().is_some_and(|l| l == "Synchronize")).unwrap();
            if !start.is_sensitive() { return glib::ControlFlow::Continue }
            snap(&d, "d_compare");
            d.response(Other(0));
            glib::ControlFlow::Break
        });
    });
    t.w.compare();
    t.idle();
    assert_eq!((t.read("right/one"), t.read("left/two/x")), ("1".into(), "2".into()));
    t.w.press("C-z");
    t.idle();
    assert!(!t.p("right/one").exists() && !t.p("left/two").exists());
    fs::write(t.p("SHA256SUMS"), "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b  left/one\n").unwrap();
    t.w.verify(&t.p("SHA256SUMS"));
    t.idle();
    assert!(t.w.pane().toast.message().contains("Everything matches"), "{}", t.w.pane().toast.message());
}

fn grouped_list() {
    let t = T::new();
    for i in 0..5 { fs::write(t.p(&format!("c{i}.png")), "").unwrap() }
    t.shows(&["sub", "a.txt", "b.py", "c0.png", "c1.png", "c2.png", "c3.png", "c4.png"]);
    let titles = || t.w.pane().view.list.borrow().groups.iter().map(|g| g.1.clone()).collect::<Vec<_>>();
    for mode in ["list", "thumbs"] {
        t.w.set_look(|l| (l.mode, l.group) = (mode.into(), "type".into()));
        wait("headings", || titles().len() == 4);
        assert_eq!(titles()[0], "Folders");
        let names = t.names();
        // Every place leads back to its entry, and no two overlap.
        let pane = t.w.pane();
        {
            let l = pane.view.list.borrow();
            let r: Vec<_> = (0..names.len()).map(|i| l.rect_of(i)).collect();
            for i in 0..r.len() {
                assert_eq!(l.index_at(r[i].mid()), Some(i), "{mode} {i}");
                assert!((0..i).all(|j| !r[i].meets(&r[j])), "{mode} {i}");
            }
        }
        t.click(&names[0], Mods::empty());
        for _ in 0..names.len() { t.w.press("Down"); }
        assert_eq!(t.selected().len(), 1);
        for _ in 0..names.len() { t.w.press("Up"); }
        assert_eq!(t.selected(), [names[0].clone()]);
        snap(&t.w.win, &format!("g_{mode}"));
    }
    t.w.set_look(|l| l.group = String::new());
    wait("no headings", || titles().is_empty());
}

fn saved_searches() {
    let t = T::new();
    fs::write(t.p("sub/deep.txt"), "").unwrap();
    t.w.search.set_text("*.txt");
    wait("filter", || t.names() == ["a.txt"]);
    answer(|d| { all::<gtk::Entry>(d)[0].set_text("Texts"); snap(d, "d_search"); press(d, "Save") });
    t.w.save_search();
    assert_eq!(state(|s| s.searches.clone())[0].query, "*.txt");
    t.w.search.set_text("");
    t.go(&glib::home_dir());
    pump(100);
    t.w.open_search("Texts");
    wait("results", || t.names().iter().any(|n| n.ends_with("deep.txt")) && t.names().iter().any(|n| n == "a.txt"));
    snap(&t.w.win, "g_search");
}

fn notes_and_actions() {
    let t = T::new();
    let own = voxel::notes::Notes { comment: "my own".into(), ..Default::default() };
    if own.write(&t.p("b.py")).is_err() { return println!("    SKIPPED: no tags on this drive") }
    t.pick(&["a.txt", "b.py"]);
    answer(|d| { all::<gtk::Entry>(d)[0].set_text("red, blue"); snap(d, "d_notes"); press(d, "Save") });
    t.w.edit_notes();
    let now = voxel::notes::Notes::read(&t.p("b.py"));
    assert_eq!((now.tags, now.comment), (vec!["red".into(), "blue".into()], "my own".into()));
    t.w.search.set_text("tag:blue");
    t.shows(&["a.txt", "b.py"]);
    t.w.search.set_text("");
    t.shows(&["sub", "a.txt", "b.py"]);
    use voxel::state::Action;
    let one = |name: &str, patterns: &str, folders| Action { name: name.into(), command: "cp %f %f.done".into(), patterns: patterns.into(), files: true, folders, terminal: false };
    state(|s| s.actions = vec![one("Only Python", "*.py", false), one("Only Text", "*.txt", false), one("Anything", "", true)]);
    let shown = |pick: &[&str], name: &str| {
        t.pick(pick);
        let m = t.w.menu(true);
        pump(150);
        snap(&m, name);
        let all: Vec<_> = all::<gtk::Label>(&m).iter().map(|l| l.text().to_string()).collect();
        m.popdown();
        m.emit_by_name::<()>("deactivate", &[]);
        pump(350);
        ["Only Python", "Only Text", "Anything"].map(|n| all.iter().any(|a| a == n))
    };
    assert_eq!(shown(&["b.py"], "m_action"), [true, false, true]);
    assert_eq!(shown(&["a.txt", "b.py"], "m_action2"), [false, false, true]);
    assert_eq!(shown(&["sub"], "m_action3"), [false, false, true]);
    answer(|d| { snap(d, "d_actions"); d.response(Cancel) });
    voxel::dialogs::edit_actions(t.w.win.upcast_ref());
    assert_eq!(state(|s| s.actions.len()), 3);
}

fn compare_two_files() {
    let t = T::new();
    fs::write(t.p("a.txt"), "one\ntwo\nthree\nfour\n").unwrap();
    fs::write(t.p("b.py"), "one\n2\nthree\nfour\nfive\n").unwrap();
    let said = Rc::new(std::cell::RefCell::new(false));
    let seen = said.clone();
    answer(move |d| {
        let d = d.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if !all::<gtk::Label>(&d).iter().any(|l| l.text() == "2 differences") { return glib::ControlFlow::Continue }
            snap(&d, "d_files");
            seen.replace(true);
            d.response(Cancel);
            glib::ControlFlow::Break
        });
    });
    voxel::dialogs::compare_files(t.w.win.upcast_ref(), &t.p("a.txt"), &t.p("b.py"));
    assert!(*said.borrow());
}

fn administrator_window() {
    use std::os::unix::fs::PermissionsExt;
    let t = T::new();
    // With VOXEL_ROOT set to a command that gives more rights in a sandbox, the folder is really locked.
    let locked = std::env::var("VOXEL_ROOT").ok();
    let mut words: Vec<String> = locked.iter().flat_map(|l| l.split(' ').map(String::from)).collect();
    words.extend([env!("CARGO_BIN_EXE_voxel").into(), "--admin".into()]);
    let mut command = std::process::Command::new(&words[0]);
    command.args(&words[1..]);
    let a = voxel::admin::start_with(command).unwrap();
    let d = t.p("locked");
    fs::create_dir_all(d.join("inner/deep")).unwrap();
    fs::write(d.join("inner/find me.txt"), "").unwrap();
    fs::write(d.join("system.conf"), "old = 1\n").unwrap();
    let lock = |on: bool| if locked.is_some() { fs::set_permissions(&d, fs::Permissions::from_mode(if on { 0 } else { 0o755 })).unwrap() };
    lock(true);
    if locked.is_some() { assert!(fs::read_dir(&d).is_err()) } else { println!("    SKIPPED: the part with a locked folder needs VOXEL_ROOT") }
    let own = |name: &str| { lock(false); let there = d.join(name).exists(); lock(true); there };

    let w = T { w: Window::open_rights(Some(d.clone()), None, Some(a)), d: d.clone() };
    w.shows(&["inner", "system.conf"]);
    snap(&w.w.win, "a_window");
    w.w.new_folder();
    w.type_name("made");
    w.shows(&["inner", "made", "system.conf"]);
    assert!(own("made"));
    w.pick(&["made"]);
    answer(|d| { snap(d, "a_properties"); d.response(Cancel) });
    w.w.properties();
    pump(100);
    w.go(&d.join("inner"));
    w.shows(&["deep", "find me.txt"]);
    w.w.go_back();
    w.shows(&["inner", "made", "system.conf"]);
    w.w.search.set_text("find*");
    w.w.search_deep();
    w.shows(&["inner/find me.txt"]);
    w.w.search.set_text("");
    w.w.refresh();
    w.shows(&["inner", "made", "system.conf"]);

    // The editor.
    w.pick(&["system.conf"]);
    answer(|d| {
        let page = all::<gtk::TextView>(d).remove(0);
        page.buffer().unwrap().insert_at_cursor("new = 2\n");
        snap(d, "a_editor");
        press(d, "Save");
    });
    w.w.open(None);
    lock(false);
    assert_eq!(fs::read_to_string(d.join("system.conf")).unwrap(), "new = 2\nold = 1\n");
    lock(true);

    // Copying from a normal place, deleting, and undoing both.
    w.w.transfer(vec![t.p("a.txt")], &d, false);
    w.idle();
    assert!(own("a.txt"));
    state(|s| s.confirm = false);
    w.shows(&["inner", "made", "a.txt", "system.conf"]);
    w.pick(&["system.conf"]);
    w.w.delete();
    w.idle();
    assert!(!own("system.conf"));
    w.w.step_back(true);
    w.idle();
    assert!(own("system.conf"));
    w.w.step_back(true);
    w.idle();
    assert!(!own("a.txt") && t.p("a.txt").exists());
    // Without the window, the rights are gone, and normal windows never had them.
    w.w.win.close();
    pump(200);
    assert!(voxel::admin::current().is_none());
    t.w.step_back(true);
    assert!(t.w.pane().toast.message().contains("administrator"), "{}", t.w.pane().toast.message());
    t.w.transfer(vec![t.p("a.txt")], &d, false);
    t.idle();
    if locked.is_some() { assert!(!own("a.txt")) }
    lock(false);
    std::mem::forget(w); // Its window is closed already.
}

fn job_queue() {
    let t = T::new();
    state(|s| s.queue = true);
    let order: std::sync::Arc<std::sync::Mutex<Vec<u32>>> = Default::default();
    let (go, gate) = std::sync::mpsc::channel::<()>();
    let gate = std::sync::Mutex::new(gate);
    let o = order.clone();
    t.w.start_job("First", Box::new(move |_| { let _ = gate.lock().unwrap().recv_timeout(Duration::from_secs(8)); o.lock().unwrap().push(1); Ok(()) }), "First", false, None);
    for i in 2..=5 {
        let o = order.clone();
        t.w.start_job(&format!("Job {i}"), Box::new(move |_| { o.lock().unwrap().push(i); Ok(()) }), "Done", false, None);
    }
    pump(600);
    assert!(order.lock().unwrap().is_empty());
    snap(&t.w.win, "g_queue");
    let buttons = |text: &str| all::<gtk::Button>(&t.w.win).into_iter().filter(|b| b.is_visible() && b.label().is_some_and(|l| l == text)).collect::<Vec<_>>();
    assert_eq!((buttons("Start Now").len(), buttons("Earlier").len()), (4, 4));
    buttons("Earlier")[3].emit_clicked(); // 2 3 5 4
    buttons("Earlier")[2].emit_clicked(); // 2 5 3 4
    buttons("Start Now")[0].emit_clicked();
    wait("job 2", || *order.lock().unwrap() == [2]);
    pump(100);
    assert_eq!(*order.lock().unwrap(), [2], "the others still wait");
    go.send(()).unwrap();
    t.idle();
    assert_eq!(*order.lock().unwrap(), [2, 1, 5, 3, 4]);
    // A new job starts at once when nothing else runs.
    let o = order.clone();
    t.w.start_job("Last", Box::new(move |_| { o.lock().unwrap().push(6); Ok(()) }), "Done", false, None);
    t.idle();
    assert_eq!(order.lock().unwrap().last(), Some(&6));
}

fn movies_in_the_preview() {
    let t = T::new();
    let make = |args: &[&str], to: &str| std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i"]).args(args).arg(t.p(to)).status().is_ok_and(|s| s.success());
    if !make(&["testsrc=duration=4:size=320x240:rate=20", "-pix_fmt", "yuv420p"], "film.webm") || !make(&["anullsrc", "-t", "3"], "tone.wav") { return println!("    SKIPPED: no ffmpeg") }
    fs::write(t.p("broken.mp4"), "not a film").unwrap();
    wait("files", || t.names().len() == 6);
    let seen = Rc::new(std::cell::RefCell::new(vec![]));
    for name in ["film.webm", "tone.wav", "broken.mp4"] {
        t.pick(&[name]);
        t.w.pane().view.select_paths(&[t.p(name)].into());
        let seen = seen.clone();
        answer(move |d| {
            let (d, start) = (d.clone(), Instant::now());
            glib::timeout_add_local(Duration::from_millis(100), move || {
                if start.elapsed() < Duration::from_millis(1800) { return glib::ControlFlow::Continue }
                snap(&d, &format!("d_play_{name}"));
                let open = gtk::Window::list_toplevels().into_iter().filter(|w| w.is_visible()).count();
                assert_eq!(open, 2, "only the main window and the preview");
                let bar = all::<gtk::Scale>(&d).remove(0);
                seen.borrow_mut().push((bar.is_visible() && bar.parent().unwrap().is_visible(), bar.value() > 0.3));
                d.response(Cancel);
                glib::ControlFlow::Break
            });
        });
        voxel::dialogs::quick_look(t.w.win.upcast_ref(), &t.w.pane().view);
    }
    println!("    played: {:?}", seen.borrow());
    assert_eq!(seen.borrow()[0], (true, true), "film");
    assert!(!seen.borrow()[2].0, "a broken film has no controls");
}

fn preview_zoom() {
    use gdk::keys::constants as k;
    let t = T::new();
    // Thin lines and a red square in the middle, to see how sharp it is.
    let pix = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 3000, 2000).unwrap();
    pix.fill(0xffffffff);
    for x in (0..3000).step_by(4) { pix.new_subpixbuf(x, 0, 2, 2000).fill(0x000000ff) }
    pix.new_subpixbuf(1490, 990, 20, 20).fill(0xff0000ff);
    pix.savev(t.p("big.png"), "png", &[]).unwrap();
    pix.scale_simple(16, 16, gtk::gdk_pixbuf::InterpType::Nearest).unwrap().savev(t.p("tiny.png"), "png", &[]).unwrap();
    fs::write(t.p("draw.svg"), "<svg xmlns='http://www.w3.org/2000/svg' width='40' height='40'><circle cx='20' cy='20' r='18' fill='#e04040'/></svg>").unwrap();
    t.shows(&["sub", "a.txt", "b.py", "big.png", "draw.svg", "tiny.png"]);
    let done = Rc::new(std::cell::Cell::new(0));
    let look = |name: &str, action: Box<dyn Fn(&gtk::Dialog, &dyn Fn() -> String, &dyn Fn(gdk::keys::Key, Mods))>| {
        t.pick(&[name]);
        let done = done.clone();
        answer(move |d| {
            pump(500);
            let value = || all::<gtk::Label>(d).iter().filter(|l| l.is_mapped()).map(|l| l.text().to_string()).find(|l| l.ends_with('%')).unwrap_or_default();
            let key = |key: gdk::keys::Key, state: Mods| { wheel_or_key(d, (0.0, 0.0), None, *key, state); pump(30) };
            action(d, &value, &key);
            done.set(done.get() + 1);
            d.response(Cancel);
        });
        voxel::dialogs::quick_look(t.w.win.upcast_ref(), &t.w.pane().view);
    };
    look("big.png", Box::new(|d, value, key| {
        assert_eq!(value(), "24%");
        snap(d, "z_fit");
        key(k::plus, Mods::empty());
        assert_eq!(value(), "30%");
        key(k::minus, Mods::empty());
        assert_eq!(value(), "24%");
        press(d, "Actual Size");
        assert_eq!(value(), "100%");
        pump(900);
        snap(d, "z_full");
        let area = all::<gtk::DrawingArea>(d).into_iter().find(|a| a.is_mapped() && a.allocated_width() > 700).unwrap();
        // At the real size, all lines are there: two black pixels, two white ones.
        let shot = || { pump(60); let w = area.window().unwrap(); w.pixbuf(0, 0, w.width(), w.height()).unwrap() };
        let dark = |p: &gtk::gdk_pixbuf::Pixbuf, y: i32| (100..140).filter(|x| p.read_pixel_bytes()[(y * p.rowstride() + x * p.n_channels()) as usize] < 60).count();
        assert_eq!(dark(&shot(), 20), 20, "it is not sharp");
        let red = |p: &gtk::gdk_pixbuf::Pixbuf| (0..p.width()).find(|x| { let b = p.read_pixel_bytes(); let i = (240 * p.rowstride() + x * p.n_channels()) as usize; b[i] > 200 && b[i + 1] < 60 });
        let before = red(&shot()).expect("the red square in the middle");
        mouse(&area, gdk::EventType::ButtonPress, (400.0, 100.0), 1, Mods::empty());
        mouse(&area, gdk::EventType::MotionNotify, (300.0, 100.0), 1, Mods::BUTTON1_MASK);
        mouse(&area, gdk::EventType::ButtonRelease, (300.0, 100.0), 1, Mods::BUTTON1_MASK);
        assert_eq!(red(&shot()), Some(before - 100), "it follows the hand");
        key(k::Right, Mods::SHIFT_MASK);
        assert_eq!(red(&shot()), Some(before - 180));
        wheel_or_key(&area, (200.0, 100.0), Some(true), 0, Mods::empty());
        assert_eq!(value(), "125%");
        key(k::_0, Mods::empty());
        assert_eq!(value(), "24%");
        mouse(&area, gdk::EventType::DoubleButtonPress, (380.0, 240.0), 1, Mods::empty());
        assert_eq!(value(), "100%");
        // The next file, a drawing, starts whole again.
        key(k::Down, Mods::empty());
        pump(400);
        assert!(all::<gtk::Label>(d).iter().any(|l| l.text().starts_with("draw.svg")));
        assert!(all::<gtk::Button>(d).iter().all(|b| !b.is_mapped() || b.label().is_none_or(|l| l != "Actual Size")));
    }));
    look("tiny.png", Box::new(|d, value, key| {
        assert_eq!(value(), "100%");
        for _ in 0..30 { key(k::plus, Mods::empty()) }
        assert_eq!(value(), "1600%");
        snap(d, "z_tiny");
    }));
    look("draw.svg", Box::new(|d, value, key| {
        assert_eq!(value(), "100%");
        for _ in 0..7 { key(k::KP_Add, Mods::empty()) }
        pump(500);
        snap(d, "z_svg");
        assert!(all::<gtk::Button>(d).iter().all(|b| !b.is_mapped() || b.label().is_none_or(|l| l != "Actual Size")));
    }));
    // A page with small text. Without pdftoppm there is only an icon, and nothing to zoom.
    let text = "BT /F 8 Tf 60 800 Td (Small text in a page) Tj ET 60 780 100 1 re f";
    fs::write(t.p("page.pdf"), format!("%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n\
        3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 595 842]/Contents 4 0 R/Resources<</Font<</F<</Type/Font/Subtype/Type1/BaseFont/Helvetica>>>>>>>>endobj\n\
        4 0 obj<</Length {}>>stream\n{text}\nendstream endobj\ntrailer<</Root 1 0 R>>\n", text.len())).unwrap();
    wait("page", || t.names().len() == 7);
    look("page.pdf", Box::new(|d, value, key| {
        if std::process::Command::new("pdftoppm").arg("-v").output().is_err() { return assert_eq!(value(), "") }
        assert_eq!(value(), "100%");
        for _ in 0..6 { key(k::plus, Mods::empty()) }
        for _ in 0..9 { key(k::Up, Mods::SHIFT_MASK) }
        for _ in 0..4 { key(k::Left, Mods::SHIFT_MASK) }
        pump(1200);
        snap(d, "z_pdf");
        assert_eq!(value(), "381%");
    }));
    look("a.txt", Box::new(|d, value, key| {
        let page = all::<gtk::TextView>(d).remove(0);
        let high = || page.iter_location(&page.buffer().unwrap().start_iter()).height();
        let before = high();
        for _ in 0..4 { key(k::plus, Mods::empty()) }
        assert_eq!(value(), "244%");
        assert!(high() > before * 2, "{before} {}", high());
        snap(d, "z_text");
        wheel_or_key(&page, (10.0, 10.0), Some(false), 0, Mods::CONTROL_MASK);
        assert_eq!(value(), "195%");
        key(k::_0, Mods::empty());
        assert_eq!((value().as_str(), high()), ("100%", before));
    }));
    look("sub", Box::new(|_, value, key| {
        key(k::plus, Mods::empty());
        assert_eq!(value(), "", "a folder has nothing to zoom");
    }));
    assert_eq!(done.get(), 6);
    // In the list, Ctrl and the wheel change the size of the rows by one step.
    let line = state(|s| s.line);
    let area = t.w.pane().view.area.clone();
    wheel_or_key(&area, (50.0, 50.0), Some(true), 0, Mods::CONTROL_MASK);
    assert_eq!(state(|s| s.line), line + 2);
    wheel_or_key(&area, (50.0, 50.0), Some(false), 0, Mods::CONTROL_MASK);
    assert_eq!(state(|s| s.line), line);
}

fn archive_as_folder() {
    let t = T::new();
    let ok = std::process::Command::new("tar").current_dir(&t.d).args(["czf", "my pack.tar.gz", "a.txt", "sub"]).status().is_ok_and(|s| s.success());
    assert!(ok);
    t.w.open_archive(&t.p("my pack.tar.gz"));
    let end = Instant::now() + Duration::from_secs(6);
    while t.w.pane().folder() == t.d && Instant::now() < end { pump(20) }
    if t.w.pane().folder() == t.d { return println!("    SKIPPED: archives cannot be mounted here: {}", t.w.pane().toast.message()) }
    t.shows(&["sub", "a.txt"]);
    assert_eq!(voxel::model::title(&t.w.pane().folder()), "my pack.tar.gz");
    snap(&t.w.win, "g_archive");
}

fn top_bar() {
    let t = T::new();
    // There is no window manager here, so the test sends the message that one would send.
    let full = |on: bool| {
        // SAFETY: the event is made for its type, owns its window, and is freed once.
        unsafe {
            let e = gdk::ffi::gdk_event_new(gdk::EventType::WindowState.into_glib());
            let s = &mut (*e).window_state;
            s.window = t.w.win.window().unwrap().to_glib_full();
            s.changed_mask = gdk::WindowState::FULLSCREEN.bits();
            s.new_window_state = if on { s.changed_mask } else { 0 };
            gtk::ffi::gtk_main_do_event(e);
            gdk::ffi::gdk_event_free(e);
        }
        pump(200);
    };
    let inside = || {
        let button = all::<gtk::Button>(&t.w.win.titlebar().unwrap()).len();
        (button > 10, t.w.search.is_mapped())
    };
    assert_eq!(inside(), (true, true));
    full(true);
    assert_eq!(inside(), (false, true), "the bar stays visible in full screen");
    snap(&t.w.win, "b_full");
    full(false);
    assert_eq!(inside(), (true, true));
    // All buttons of the bar are centred on one line.
    let bar = t.w.win.titlebar().unwrap();
    let mut middles: Vec<i32> = all::<gtk::Button>(&bar).iter().map(|b| b.translate_coordinates(&bar, 0, b.allocated_height() / 2).unwrap().1).collect();
    middles.dedup();
    assert_eq!(middles.len(), 1, "{middles:?}");
    t.w.win.resize(1, 1);
    snap(&t.w.win, "b_small");
    println!("    smallest window: {:?}", t.w.win.size());
}

fn dropping_with_alt() {
    let t = T::new();
    answer(|d| { snap(d, "d_drop"); press(d, "Copy") });
    t.w.dropped(vec![t.p("a.txt")], &t.p("sub"), DragAction::ASK);
    wait("copy", || t.p("sub/a.txt").exists());
    t.idle();
    assert!(t.p("a.txt").exists());
}

fn requests_from_other_apps() {
    let t = T::new();
    voxel::window::requested("ShowItems", vec![t.p("a.txt"), t.p("b.py"), t.p("missing")], "");
    let w = windows().into_iter().find(|w| !Rc::ptr_eq(w, &t.w)).expect("a new window");
    wait("selected files", || w.pane().view.selection().len() == 2);
    assert_eq!(w.pane().folder(), t.d);
    voxel::window::requested("ShowFolders", vec![t.p("sub"), t.p("a.txt")], "");
    assert_eq!(windows().len(), 3);
}

fn new_menus() {
    let t = T::new();
    let folder = &voxel::desktop::script_folders()[0];
    assert!(folder.starts_with(env!("CARGO_TARGET_TMPDIR")));
    fs::create_dir_all(folder).unwrap();
    fs::write(folder.join("My Script"), "#!/bin/sh\n").unwrap();
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(folder.join("My Script"), fs::Permissions::from_mode(0o755)).unwrap();
    let has = |m: &gtk::Menu, text: &str| all::<gtk::Label>(m).iter().any(|l| l.text() == text);
    for (pick, name, wanted) in [(&["a.txt"][..], "m_file2", &["Scripts", "Star", "Label"][..]), (&["sub"], "m_folder2", &["Open in New Window", "Label"]),
        (&[], "m_empty2", &["Find Duplicate Files", "Copy Path", "Scripts"])] {
        t.pick(pick);
        let m = t.w.menu(true);
        pump(150);
        snap(&m, name);
        for text in wanted { assert!(has(&m, text), "{name}: {text}") }
        m.popdown();
        m.emit_by_name::<()>("deactivate", &[]);
        pump(350);
    }
}

fn light_theme() {
    let t = T::new();
    t.pick(&["a.txt"]);
    snap(&t.w.win, "l_dark");
    voxel::window::set_theme("light");
    assert!(voxel::theme::bright());
    snap(&t.w.win, "l_list");
    for (keys, name) in [("C-3", "l_thumbs"), ("C-2", "l_columns"), ("F3", "l_split")] { assert!(t.w.press(keys)); snap(&t.w.win, name) }
    let m = t.w.menu(true);
    snap(&m, "l_menu");
    m.popdown();
    m.emit_by_name::<()>("deactivate", &[]);
    pump(350);
    answer(|d| {
        snap(d, "l_prefs");
        press(d, "Close");
    });
    voxel::dialogs::preferences(&t.w);
    t.w.pane().bad("Something went wrong with a file");
    snap(&t.w.win, "l_bad");
    assert_eq!(voxel::state::State::load().theme, "light");
    voxel::window::set_theme("dark");
    assert!(!voxel::theme::bright());
    voxel::window::set_theme("system");
    voxel::window::set_theme("dark");
}

fn folder_colours_and_icons() {
    let t = T::new();
    for n in ["blue", "own", "plain"] { fs::create_dir(t.p(n)).unwrap() }
    t.shows(&["blue", "own", "plain", "sub", "a.txt", "b.py"]);
    let click = |d: &gtk::Dialog, name: &str| all::<gtk::Button>(d).into_iter().find(|b| b.tooltip_text().is_some_and(|l| l == name)).unwrap().emit_clicked();
    t.pick(&["blue", "sub"]);
    answer(move |d| { click(d, "Blue"); click(d, "home"); snap(d, "d_face"); press(d, "Save") });
    t.w.edit_face();
    let face = |n: &str| state(|s| s.faces.get(t.p(n).to_str().unwrap()).cloned());
    let blue = face("blue").unwrap();
    assert_eq!((blue.color, blue.icon.as_str(), face("sub")), (Some(0x5a86e0), "home", Some(blue.clone())));
    let pix = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 600, 400).unwrap();
    pix.fill(0x30c060ff);
    pix.savev(t.p("pic.png"), "png", &[]).unwrap();
    let kept = voxel::faces::keep(&t.p("pic.png")).unwrap();
    assert!(Path::new(&kept).starts_with(env!("CARGO_TARGET_TMPDIR")));
    state(|s| s.faces.insert(t.p("own").to_str().unwrap().into(), voxel::faces::Face { color: None, icon: kept }));
    t.w.add_bookmark(Some(&t.p("blue")));
    t.w.set_label(&[], 0);
    snap(&t.w.win, "f_list");
    assert!(t.w.press("C-3"));
    snap(&t.w.win, "f_thumbs");
    // A renamed folder keeps its look, and Reset takes it away.
    t.pick(&["blue"]);
    t.w.start_rename();
    t.type_name("sky");
    wait("rename", || t.p("sky").exists());
    t.idle();
    assert_eq!((face("sky"), face("blue")), (Some(blue), None));
    t.pick(&["sky"]);
    answer(|d| press(d, "Reset"));
    t.w.edit_face();
    assert_eq!(face("sky"), None);
}

fn picture_tools() {
    use voxel::images::Turn;
    let t = T::new();
    let pix = gtk::gdk_pixbuf::Pixbuf::new(gtk::gdk_pixbuf::Colorspace::Rgb, false, 8, 60, 40).unwrap();
    pix.fill(0x3060c0ff);
    pix.savev(t.p("p.png"), "png", &[]).unwrap();
    t.shows(&["sub", "a.txt", "b.py", "p.png"]);
    let size = |n: &str| gtk::gdk_pixbuf::Pixbuf::from_file(t.p(n)).map(|p| (p.width(), p.height())).unwrap_or_default(); // For a moment, the old file is gone and the new one is not there yet.
    t.pick(&["p.png"]);
    let m = t.w.menu(true);
    pump(150);
    snap(&m, "m_image");
    let texts: Vec<_> = all::<gtk::Label>(&m).iter().map(|l| l.text().to_string()).collect();
    assert!(texts.iter().any(|x| x == "Image") && texts.iter().any(|x| x == "Send"));
    m.popdown();
    m.emit_by_name::<()>("deactivate", &[]);
    pump(350);
    t.w.turn_images(Turn::Right);
    wait("turn", || t.p("p.png").exists() && size("p.png") == (40, 60));
    t.idle();
    t.w.step_back(true);
    wait("undo", || t.p("p.png").exists() && size("p.png") == (60, 40));
    t.idle();
    t.pick(&["p.png"]);
    answer(|d| {
        press(d, "Convert"); // Nothing is chosen yet, so the dialog stays.
        let d = d.clone();
        glib::timeout_add_local_once(Duration::from_millis(50), move || {
            all::<gtk::Entry>(&d)[0].set_text("30");
            let named = |b: &gtk::Button, name: &str| all::<gtk::Label>(b).iter().any(|l| l.text() == name);
            all::<gtk::Button>(&d).iter().find(|b| named(b, "JPEG")).unwrap().emit_clicked();
            snap(&d, "d_convert");
            press(&d, "Convert");
        });
    });
    t.w.convert_images();
    wait("convert", || t.p("p_30.jpg").exists());
    t.idle();
    assert_eq!(size("p_30.jpg"), (30, 20));
}

fn sending() {
    use std::os::unix::fs::PermissionsExt;
    let t = T::new();
    // A stand-in for the desktop's Bluetooth window, so that nothing is really sent.
    let (bin, out) = (t.p("sub"), t.d.parent().unwrap().join("sent"));
    fs::write(bin.join("bluetooth-sendto"), format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{0}.new'\nmv '{0}.new' '{0}'\n", out.display())).unwrap();
    fs::set_permissions(bin.join("bluetooth-sendto"), fs::Permissions::from_mode(0o755)).unwrap();
    let old = std::env::var("PATH").unwrap();
    // SAFETY: nothing else reads the environment now.
    unsafe { std::env::set_var("PATH", format!("{}:{old}", bin.display())) }
    let done = voxel::desktop::bluetooth(&[t.p("a.txt"), t.p("b.py")]);
    wait("sending", || out.exists());
    unsafe { std::env::set_var("PATH", old) }
    done.unwrap();
    assert_eq!(fs::read_to_string(out).unwrap(), format!("{}\n{}\n", t.p("a.txt").display(), t.p("b.py").display()));
}

fn unfinished_copies() {
    use voxel::admin::{wrap, P};
    use voxel::unfinished::{find, Left, Record};
    let t = T::new();
    fs::create_dir(t.p("to")).unwrap();
    let left = |to: &str| Left { paths: wrap([t.p("a.txt"), t.p("b.py")]), folder: P(t.p(to)), moving: false };
    let one = Record::new(left("to"));
    one.write().unwrap();
    assert!(find().is_empty(), "a running copy is not offered");
    drop(one); // Like the end of the program.
    fs::copy(t.p("a.txt"), t.p("to/a.txt")).unwrap();
    fs::File::open(t.p("to/a.txt")).unwrap().set_modified(fs::metadata(t.p("a.txt")).unwrap().modified().unwrap()).unwrap();
    voxel::window::offer_unfinished();
    let rows = || t.w.job_box.children().len();
    assert_eq!(rows(), 1);
    snap(&t.w.win, "u_offer");
    let click = |name: &str| all::<gtk::Button>(&t.w.job_box).into_iter().find(|b| b.label().is_some_and(|l| l == name)).unwrap().emit_clicked();
    click("Resume");
    wait("the rest", || t.p("to/b.py").exists());
    t.idle();
    assert_eq!((t.read("to/b.py").as_str(), fs::read_dir(t.p("to")).unwrap().count(), find().len()), ("print(1)", 2, 0));
    // Without its drive, the job waits, also for the next start.
    let two = Record::new(left("gone"));
    two.write().unwrap();
    drop(two);
    voxel::window::offer_unfinished();
    click("Resume");
    assert!(t.w.pane().toast.message().contains("target folder"));
    click("Discard");
    pump(50);
    assert_eq!((rows(), find().len()), (0, 0));
}

fn search_everywhere() {
    let t = T::new();
    fs::create_dir_all(t.p("sub/deeper")).unwrap();
    fs::write(t.p("sub/deeper/Needle one.txt"), "").unwrap();
    fs::write(t.p("sub/my needle.txt"), "").unwrap();
    assert!(t.w.press("C-S-f"));
    assert_eq!(t.w.pane().folder(), glib::home_dir());
    wait("index", || voxel::index::covers(&t.p("sub/deeper")));
    let found = |n: usize| t.names().iter().filter(|n| n.to_lowercase().contains("needle")).count() == n;
    let start = Instant::now();
    t.w.search.set_text("needl");
    wait("results while typing", || found(2) && t.names().len() == 2);
    println!("    results after {} ms", start.elapsed().as_millis());
    assert!(t.names()[0].ends_with("Needle one.txt"), "{:?}", t.names());
    snap(&t.w.win, "s_home");
    fs::write(t.p("needle new.txt"), "").unwrap();
    pump(2100); // It looks for changes every other second at most.
    t.w.search.set_text("needle");
    wait("a new file", || found(3));
    t.w.search.set_text("");
    wait("the folder again", || t.names().iter().any(|n| n.starts_with('t')) && found(0));
    // Leaving the folder ends it, and Enter uses the index too.
    t.go(&t.d);
    t.shows(&["sub", "a.txt", "b.py", "needle new.txt"]);
    t.w.search.set_text("needle");
    t.shows(&["needle new.txt"]);
    t.w.search_deep();
    wait("all of them", || t.names().len() == 3);
    pump(100);
    assert!(t.w.pane().toast.message().starts_with("Found 3"), "{}", t.w.pane().toast.message());
    voxel::index::clear();
    assert!(!voxel::index::file().exists());
}

fn main() {
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("window-{}", std::process::id()));
    let home = base.join("home");
    fs::create_dir_all(&home).unwrap();
    // SAFETY: no other thread exists yet.
    unsafe {
        std::env::set_var("HOME", &home);
        for name in ["CONFIG", "DATA", "CACHE"] { std::env::set_var(format!("XDG_{name}_HOME"), base.join(name.to_lowercase())) }
        std::env::set_var("GDK_BACKEND", "x11");
    }
    assert_eq!(glib::home_dir(), home, "tests must not use the real home folder");
    if gtk::init().is_err() {
        return println!("SKIPPED: the window tests need a display. Run them with: xvfb-run cargo test");
    }
    voxel::theme::load();
    let only = std::env::args().skip(1).find(|a| !a.starts_with('-'));
    // "part=1/3" runs every third test, so that parts can run at the same time.
    let part = only.as_ref().and_then(|o| o.strip_prefix("part=")?.split_once('/')).map(|(a, b)| (a.parse::<usize>().unwrap(), b.parse::<usize>().unwrap()));
    let mut number = 0;
    let mut failed = vec![];
    macro_rules! run {
        ($($name:ident)*) => {$(
            number += 1;
            if part.map_or_else(|| only.as_ref().is_none_or(|o| stringify!($name).contains(o.as_str())), |(a, b)| number % b == a % b) {
                let ok = std::panic::catch_unwind($name).is_ok();
                println!("test {} ... {}", stringify!($name), if ok { "ok" } else { "FAILED" });
                if !ok { failed.push(stringify!($name)) }
            }
        )*};
    }
    run!(mouse_and_navigation rubber_band new_rename_undo_redo copy_cut_paste conflict_dialog trash_view search tabs
         drop_on_folder batch_rename archive_round_trip duplicate_gather_links path_bar split_view bookmarks_and_settings
         single_click_and_missing_folder undo_button hidden_files_and_keys dialogs_and_menus filters_and_popover
         previews_and_pictures large_folder_is_fast stars_labels_and_lists recent_files expandable_folders
         columns_and_folder_sizes equal_files tab_menu_and_keys dropping_with_alt requests_from_other_apps new_menus default_app top_bar dropping_text_and_dragging_rows
         views_per_folder terminal_panel folder_tree git_marks compare_folders
         grouped_list saved_searches notes_and_actions compare_two_files job_queue movies_in_the_preview preview_zoom archive_as_folder administrator_window
         light_theme folder_colours_and_icons picture_tools sending unfinished_copies search_everywhere);
    // The test files stay in target/tmp, which `cargo clean` removes.
    assert!(failed.is_empty(), "failed: {failed:?}");
}
