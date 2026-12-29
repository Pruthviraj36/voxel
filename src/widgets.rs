// SPDX-License-Identifier: GPL-3.0-or-later
//! Small building blocks: buttons, menus, the path bar, sidebar lists, cards, tabs and messages.
use crate::desktop::Place;
use crate::jobs::Progress;
use crate::model::{is_real, title, Entry};
use crate::theme::*;
use crate::thumbs::{self, Thumb};
use crate::view::{accept_files, big_icon, drop_action, drop_final, may_hold_folder, dropped_paths, picture};
use gtk::cairo::Context;
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use gtk::{gdk, gio};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::Ordering::Relaxed;
use std::sync::Arc;
use std::time::Duration;

const GO: Propagation = Propagation::Proceed;
const STOP: Propagation = Propagation::Stop;

pub fn class(widget: &impl IsA<gtk::Widget>, name: &str, on: bool) {
    let style = widget.style_context();
    if on { style.add_class(name) } else { style.remove_class(name) }
}

pub fn label(text: &str, kind: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    if !kind.is_empty() {
        class(&l, kind, true);
    }
    l
}

pub fn row(space: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Horizontal, space)
}

pub fn column(space: i32) -> gtk::Box {
    gtk::Box::new(gtk::Orientation::Vertical, space)
}

/// An icon button for the toolbar.
pub fn tool(name: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::new();
    class(&b, "tool", true);
    b.set_focus_on_click(false);
    b.set_tooltip_text(Some(tip));
    if let Some(a) = b.accessible() {
        a.set_name(tip.split(" (").next().unwrap_or(tip));
    }
    class(&b, "drop", name.is_empty());
    let (area, name) = (gtk::DrawingArea::new(), name.to_string());
    area.set_size_request(if name.is_empty() { 10 } else { 16 }, 16);
    area.connect_draw(move |a, cr| {
        // The style sheet decides the colour, also under the mouse and while the button is off.
        let c = a.style_context().color(a.state_flags());
        let rgb = [c.red(), c.green(), c.blue()].into_iter().fold(0, |sum, part| sum << 8 | (part * 255.0).round() as u32);
        let (w, h) = size(a);
        if name.is_empty() {
            chevron(cr, w / 2.0, h / 2.0, true, rgb, 3.0);
        } else {
            icon(cr, (w - 16.0) / 2.0, (h - 16.0) / 2.0, &name, rgb, 16.0, c.alpha());
        }
        GO
    });
    b.add(&area);
    b
}

/// Buttons that belong together. With `track`, one of them is chosen, like a switch.
pub fn tools(buttons: &[&gtk::Button], track: bool) -> gtk::Box {
    let r = row(if track { 1 } else { 2 });
    class(&r, "track", track);
    r.set_valign(gtk::Align::Center);
    for b in buttons {
        r.add(*b);
    }
    r
}

/// Joined buttons.
pub fn group(buttons: &[&gtk::Button]) -> gtk::Box {
    let r = row(0);
    class(&r, "linked", true);
    for b in buttons {
        r.add(*b);
    }
    r
}

/// Buttons where one is chosen, in a row or a column.
pub fn choices<T: PartialEq + Clone + 'static>(options: &[(T, &str, &str)], now: &T, down: bool,
                                               picked: impl Fn(T) + 'static) -> gtk::Box {
    let holder = if down { column(2) } else { group(&[]) };
    let (picked, all) = (Rc::new(picked), Rc::new(RefCell::new(Vec::<glib::WeakRef<gtk::Button>>::new())));
    for (value, text, icon) in options {
        let b = gtk::Button::new();
        let inner = row(6);
        if !icon.is_empty() {
            inner.add(&image(icon, TEXT, 16));
        }
        inner.add(&label(text, ""));
        if !down {
            inner.set_halign(gtk::Align::Center);
        }
        b.add(&inner);
        class(&b, "on", value == now);
        let (value, picked, group) = (value.clone(), picked.clone(), all.clone());
        b.connect_clicked(move |b| {
            for other in group.borrow().iter().filter_map(|o| o.upgrade()) {
                class(&other, "on", other == *b);
            }
            picked(value.clone());
        });
        all.borrow_mut().push(b.downgrade());
        holder.pack_start(&b, true, true, 0);
    }
    holder
}

pub fn check(text: &str, on: bool, action: impl Fn(bool) + 'static) -> gtk::CheckButton {
    let c = gtk::CheckButton::with_label(text);
    c.set_active(on);
    c.connect_toggled(move |c| action(c.is_active()));
    c
}

// --- Menus ----------------------------------------------------------------

pub struct Menu(pub gtk::Menu);

impl Default for Menu {
    fn default() -> Self {
        let m = gtk::Menu::new();
        m.set_reserve_toggle_size(false);
        Menu(m)
    }
}

impl Menu {
    pub fn add(&self, icon: &str, text: &str, keys: &str, on: bool, action: impl Fn() + 'static) {
        let item = self.item(icon, TEXT, text, keys);
        item.set_sensitive(on);
        item.connect_activate(move |_| action());
    }

    /// An item with a coloured icon.
    pub fn tinted(&self, icon: &str, rgb: u32, text: &str, action: impl Fn() + 'static) {
        self.item(icon, rgb, text, "").connect_activate(move |_| action());
    }

    fn item(&self, icon: &str, rgb: u32, text: &str, keys: &str) -> gtk::MenuItem {
        let (item, r) = (gtk::MenuItem::new(), row(8));
        r.add(&image(icon, rgb, 16));
        r.add(&label(text, ""));
        if !keys.is_empty() {
            r.pack_end(&label(keys, "keys"), false, false, 0);
        }
        item.add(&r);
        self.0.append(&item);
        item
    }

    pub fn sub(&self, icon: &str, text: &str) -> Menu {
        let menu = Menu::default();
        self.item(icon, TEXT, text, "").set_submenu(Some(&menu.0));
        menu
    }

    pub fn line(&self) {
        self.0.append(&gtk::SeparatorMenuItem::new());
    }

    /// Shows the menu, which lets go of its owner after use.
    fn ready(&self, near: &impl IsA<gtk::Widget>) {
        self.0.set_attach_widget(Some(near));
        self.0.show_all();
        self.0.connect_deactivate(|m| {
            let m = m.clone(); // The chosen item still has to run.
            glib::timeout_add_local_once(Duration::from_millis(300), move || {
                if m.attach_widget().is_some() { m.detach() }
            });
        });
    }

    pub fn at_pointer(&self, near: &impl IsA<gtk::Widget>) {
        if gtk::current_event().is_none() { return self.under(near) }
        self.ready(near);
        self.0.popup_at_pointer(None);
    }

    pub fn under(&self, near: &impl IsA<gtk::Widget>) {
        self.ready(near);
        self.0.popup_at_widget(near, gdk::Gravity::SouthEast, gdk::Gravity::NorthEast, None);
    }

    pub fn at(&self, near: &impl IsA<gtk::Widget>, r: Rect) {
        self.ready(near);
        if let Some(window) = near.window() {
            let r = gdk::Rectangle::new(r.x as i32, r.y as i32, r.w as i32, r.h as i32);
            self.0.popup_at_rect(&window, &r, gdk::Gravity::Center, gdk::Gravity::NorthWest, None);
        }
    }
}

/// A box that opens under a button.
pub fn popover(near: &impl IsA<gtk::Widget>, title: &str) -> (gtk::Popover, gtk::Box) {
    let (pop, body) = (gtk::Popover::new(Some(near)), column(5));
    body.add(&label(title, "bold"));
    pop.add(&body);
    pop.connect_closed(|p| {
        let p = p.clone();
        glib::idle_add_local_once(move || p.set_relative_to(gtk::Widget::NONE));
    });
    (pop, body)
}

pub fn canvas(height: i32) -> gtk::DrawingArea {
    let a = gtk::DrawingArea::new();
    a.set_size_request(-1, height);
    a.add_events(gdk::EventMask::BUTTON_PRESS_MASK | gdk::EventMask::BUTTON_RELEASE_MASK
        | gdk::EventMask::POINTER_MOTION_MASK | gdk::EventMask::LEAVE_NOTIFY_MASK);
    a.connect_draw(|a, _| { SCALE.set(a.scale_factor()); GO });
    a
}

pub fn size(a: &impl IsA<gtk::Widget>) -> (f64, f64) {
    (f64::from(a.allocated_width()), f64::from(a.allocated_height()))
}

pub fn cursor(widget: &impl IsA<gtk::Widget>, name: &str) {
    if let Some(w) = widget.window() {
        w.set_cursor(gdk::Cursor::from_name(&w.display(), name).as_ref());
    }
}

/// A thin strip that changes the width of `target` by dragging. `side` is 1 on its right, -1 on its left.
pub fn divider(target: &gtk::ScrolledWindow, side: f64, done: impl Fn(i32) + 'static) -> gtk::DrawingArea {
    let a = canvas(-1);
    a.set_size_request(4, -1);
    a.connect_realize(|a| cursor(a, "col-resize"));
    let start = Rc::new(Cell::new((0.0, 0)));
    a.connect_button_press_event(clone!(@strong start, @weak target => @default-return GO, move |_, e| {
        start.set((e.root().0, target.allocated_width()));
        STOP
    }));
    a.connect_motion_notify_event(clone!(@weak target => @default-return GO, move |_, e| {
        if e.state().contains(gdk::ModifierType::BUTTON1_MASK) {
            let (x, w) = start.get();
            let w = (w + ((e.root().0 - x) * side) as i32).clamp(210, 460);
            target.set_size_request(w, -1);
            done(w);
        }
        GO
    }));
    a
}

// --- Path bar -------------------------------------------------------------

pub enum Went { To(PathBuf), Tab(PathBuf), Typed(String), Drop(Vec<PathBuf>, PathBuf, gdk::DragAction), Left }

/// Clickable folder names that turn into a text field with suggestions.
pub struct PathBar {
    pub stack: gtk::Stack,
    pub entry: gtk::Entry,
    crumbs: gtk::DrawingArea,
    folder: RefCell<PathBuf>,
    hits: RefCell<Vec<(Rect, PathBuf)>>,
    over: Cell<Option<usize>>,
}

impl PathBar {
    pub fn new(action: impl Fn(Went) + 'static) -> Rc<PathBar> {
        let bar = Rc::new(PathBar {
            stack: gtk::Stack::new(), entry: gtk::Entry::new(), crumbs: canvas(26), folder: RefCell::default(),
            hits: RefCell::default(), over: Cell::new(None),
        });
        let action = Rc::new(action);
        bar.crumbs.show();
        bar.entry.show();
        bar.entry.set_width_chars(8);
        bar.stack.add_named(&bar.crumbs, "crumbs");
        bar.stack.add_named(&bar.entry, "entry");
        if let Some(a) = bar.entry.accessible() {
            a.set_name("Folder path");
        }
        bar.crumbs.connect_draw(clone!(@weak bar => @default-return GO, move |a, cr| { bar.draw(cr, size(a)); GO }));
        bar.crumbs.connect_motion_notify_event(clone!(@weak bar => @default-return GO, move |a, e| {
            let over = bar.at(e.position());
            if bar.over.replace(over) != over {
                cursor(a, if over.is_some() { "default" } else { "text" });
                a.queue_draw();
            }
            GO
        }));
        bar.crumbs.connect_leave_notify_event(clone!(@weak bar => @default-return GO, move |a, _| {
            bar.over.set(None);
            a.queue_draw();
            GO
        }));
        bar.crumbs.connect_button_press_event(clone!(@weak bar, @strong action => @default-return GO, move |_, e| {
            let hit = bar.at(e.position()).map(|i| bar.hits.borrow()[i].1.clone());
            match (hit, e.button()) {
                (Some(path), 1) => action(Went::To(path)),
                (Some(path), 2) => action(Went::Tab(path)),
                (None, 1) => bar.edit(),
                _ => {}
            }
            STOP
        }));
        accept_files(&bar.crumbs);
        bar.crumbs.connect_drag_motion(clone!(@weak bar => @default-return false, move |a, c, x, y, time| {
            let over = bar.at((f64::from(x), f64::from(y)));
            bar.over.set(over);
            a.queue_draw();
            let Some(i) = over else { return false };
            let to = bar.hits.borrow()[i].1.clone();
            c.drag_status(drop_action(c, a, &to), time);
            true
        }));
        bar.crumbs.connect_drag_drop(|a, c, _, _, time| {
            a.drag_get_data(c, &gdk::Atom::intern("text/uri-list"), time);
            true
        });
        bar.crumbs.connect_drag_data_received(clone!(@weak bar, @strong action => move |a, c, x, y, data, _, time| {
            let to = bar.at((f64::from(x), f64::from(y))).map(|i| bar.hits.borrow()[i].1.clone());
            let paths = dropped_paths(data);
            c.drag_finish(to.is_some() && !paths.is_empty(), false, time);
            if let Some(to) = to {
                let how = drop_final(c, a, &to);
                action(Went::Drop(paths, to, how));
            }
        }));
        // Suggestions while typing.
        let (store, completion) = (gtk::ListStore::new(&[glib::Type::STRING]), gtk::EntryCompletion::new());
        completion.set_model(Some(&store));
        completion.set_text_column(0);
        completion.set_minimum_key_length(1);
        completion.set_match_func(|_, _, _| true);
        bar.entry.set_completion(Some(&completion));
        bar.entry.connect_changed(clone!(@weak bar => move |e| {
            if !e.has_focus() { return }
            store.clear();
            let text = e.text();
            if !text.contains("://") {
                for s in crate::model::suggestions(&text, &bar.folder.borrow()) {
                    store.insert_with_values(None, &[(0, &s)]);
                }
            }
        }));
        bar.entry.connect_activate(clone!(@strong action => move |e| action(Went::Typed(e.text().into()))));
        bar.entry.connect_key_press_event(clone!(@strong action => move |_, e| {
            if e.keyval() == gdk::keys::constants::Escape { action(Went::Left); return STOP }
            GO
        }));
        bar.entry.connect_focus_out_event(clone!(@weak bar => @default-return GO, move |_, _| {
            bar.stack.set_visible_child_name("crumbs");
            GO
        }));
        bar
    }

    pub fn show(&self, folder: &Path) {
        self.folder.replace(folder.into());
        self.stack.set_visible_child_name("crumbs");
        self.crumbs.queue_draw();
    }

    pub fn edit(&self) {
        let text = crate::ops::shown(&self.folder.borrow());
        self.stack.set_visible_child_name("entry");
        self.entry.set_text(&if text.ends_with('/') { text } else { text + "/" });
        self.entry.grab_focus();
        self.entry.select_region(0, -1);
    }

    fn at(&self, at: (f64, f64)) -> Option<usize> {
        self.hits.borrow().iter().position(|(r, _)| r.has(at))
    }

    fn draw(&self, cr: &Context, (w, h): (f64, f64)) {
        boxed(cr, rect(0.0, 0.0, w, h), (FIELD, 1.0), Some(OUTLINE), 8.0);
        let folder = self.folder.borrow();
        let home = glib::home_dir();
        let mut parts: Vec<(String, &str, PathBuf)> = Vec::new();
        if !is_real(&folder) {
            parts.push((title(&folder), "", folder.clone()));
        } else {
            for path in folder.ancestors() {
                if path == home {
                    parts.push(("Home".into(), "bar_home", home.clone()));
                    break;
                }
                if path == Path::new("/") {
                    parts.push((String::new(), "disk_drive", path.into()));
                    break;
                }
                parts.push((title(path), "", path.into()));
                if crate::model::opened_archive(&path.to_string_lossy()) { break }
            }
        }
        // Keep the end of the path, which matters most, and leave out the start.
        let long = |p: &(String, &str, PathBuf)| {
            12.0 + width(&p.0, SMALL).min(220.0) + if p.1.is_empty() { 0.0 } else { 18.0 }
        };
        let mut room = w - 16.0;
        let mut keep = 0;
        for p in &parts {
            room -= long(p) + 14.0;
            if room < 0.0 && keep > 0 { break }
            keep += 1;
        }
        let mut hits = Vec::new();
        let mut x = 4.0;
        if keep < parts.len() {
            text(cr, "…", rect(x + 5.0, 0.0, 14.0, h), SMALL, SOFT, Al::L);
            x += 20.0;
        }
        parts.truncate(keep);
        parts.reverse();
        for (i, p) in parts.iter().enumerate() {
            let last = i + 1 == parts.len();
            let r = rect(x, 3.0, long(p).min(w - x - 4.0), h - 6.0);
            if self.over.get() == Some(i) {
                boxed(cr, r, (SHINE, 0.1), None, 5.0);
            }
            let mut left = r.x + 6.0;
            let rgb = if last { STRONG } else { SOFT };
            if !p.1.is_empty() {
                icon(cr, left - 2.0, (h - 16.0) / 2.0, p.1, rgb, 16.0, 1.0);
                left += 17.0;
            }
            text(cr, &p.0, rect(left, 0.0, r.right() - left - 4.0, h), SMALL, rgb, Al::L);
            hits.push((r, p.2.clone()));
            x = r.right() + 14.0;
            if !last {
                chevron(cr, x - 7.0, h / 2.0, false, DIM, 3.0);
            }
        }
        self.hits.replace(hits);
    }
}

// --- Sidebar --------------------------------------------------------------

pub enum Side { Go(PathBuf), Tab(PathBuf), Menu(PathBuf), Eject(PathBuf), Drop(Vec<PathBuf>, PathBuf, gdk::DragAction),
    /// Folders to bookmark, and where to put them.
    Keep(Vec<PathBuf>, usize),
    /// A bookmark that takes the place of another.
    Move(PathBuf, PathBuf) }

const ROW: f64 = 28.0;
const HEAD: f64 = 30.0;

/// A titled card with places in it.
pub struct SidePanel {
    pub area: gtk::DrawingArea,
    pub title: &'static str,
    pub places: RefCell<Vec<Place>>,
    pub opened: Cell<bool>,
    current: RefCell<PathBuf>,
    over: Cell<Option<usize>>,
    empty: &'static str,
    button: &'static str,
    /// Where dropped folders would go between the bookmarks.
    gap: Cell<Option<usize>>,
    held: Cell<Option<usize>>,
}

impl SidePanel {
    /// `button` is the icon of an extra button with a tip, or empty.
    pub fn new(title: &'static str, opened: bool, (button, tip): (&'static str, &'static str), empty: &'static str,
               pressed: impl Fn() + 'static, toggled: impl Fn(bool) + 'static, action: impl Fn(Side) + 'static) -> Rc<SidePanel> {
        let p = Rc::new(SidePanel {
            area: canvas(30), title, places: RefCell::default(), opened: Cell::new(opened), current: RefCell::default(),
            over: Cell::new(None), empty, button, gap: Cell::new(None), held: Cell::new(None),
        });
        let action = Rc::new(action);
        p.area.set_has_tooltip(true);
        p.area.connect_query_tooltip(clone!(@weak p => @default-return false, move |a, x, y, _, t| {
            let at = (f64::from(x), f64::from(y));
            if at.1 < HEAD {
                t.set_text(Some(tip));
                return !tip.is_empty() && at.0 > size(a).0 - 32.0;
            }
            let Some(place) = p.at(at) else { return false };
            t.set_text(Some(&if place.path.starts_with("/") { crate::ops::shown(&place.path) } else { place.name }));
            true
        }));
        p.area.connect_draw(clone!(@weak p => @default-return GO, move |a, cr| { p.draw(cr, size(a)); GO }));
        p.area.connect_motion_notify_event(clone!(@weak p, @strong action => @default-return GO, move |a, e| {
            p.hover(a, Some(e.position()));
            // Dragging a bookmark up or down sorts the list.
            let held = p.held.get().filter(|_| e.state().contains(gdk::ModifierType::BUTTON1_MASK));
            if let (Some(from), Some(to)) = (held, p.index(e.position())) {
                let paths = { let all = p.places.borrow(); all.get(from).zip(all.get(to)).map(|(a, b)| (a.path.clone(), b.path.clone())) };
                if let Some((a, b)) = paths.filter(|_| from != to) {
                    p.held.set(Some(to));
                    action(Side::Move(a, b));
                }
            }
            GO
        }));
        p.area.connect_button_release_event(clone!(@weak p => @default-return GO, move |_, _| { p.held.set(None); GO }));
        p.area.connect_leave_notify_event(clone!(@weak p => @default-return GO, move |a, _| { p.hover(a, None); GO }));
        p.area.connect_button_press_event(clone!(@weak p, @strong action => @default-return GO, move |a, e| {
            let at = e.position();
            if e.event_type() != gdk::EventType::ButtonPress { return GO }
            if at.1 < HEAD {
                if !button.is_empty() && at.0 > size(a).0 - 32.0 {
                    pressed();
                } else {
                    p.opened.set(!p.opened.get());
                    p.fit();
                    toggled(p.opened.get());
                }
            } else if let Some(place) = p.at(at) {
                let path = place.path.clone();
                p.held.set(p.index(at).filter(|_| p.sorts() && e.button() == 1));
                match e.button() {
                    1 if place.removable && at.0 > size(a).0 - 34.0 => action(Side::Eject(path)),
                    1 => action(Side::Go(path)),
                    2 => action(Side::Tab(path)),
                    3 => action(Side::Menu(path)),
                    _ => {}
                }
            }
            STOP
        }));
        accept_files(&p.area);
        p.area.connect_drag_motion(clone!(@weak p => @default-return false, move |a, c, x, y, time| {
            let at = (f64::from(x), f64::from(y));
            let gap = p.gap_at(at).filter(|_| may_hold_folder());
            if p.gap.replace(gap) != gap { a.queue_draw() }
            p.hover(a, Some(at).filter(|_| gap.is_none()));
            if gap.is_some() {
                let link = c.actions().contains(gdk::DragAction::LINK);
                c.drag_status(if link { gdk::DragAction::LINK } else { c.suggested_action() }, time);
                return true;
            }
            let Some(place) = p.at(at).filter(|p| !p.path.starts_with("volume:") && !p.path.to_string_lossy().starts_with("search:")) else { return false };
            let list = !is_real(&place.path);
            c.drag_status(if list && c.actions().contains(gdk::DragAction::MOVE) { gdk::DragAction::MOVE } else { drop_action(c, a, &place.path) }, time);
            true
        }));
        p.area.connect_drag_leave(clone!(@weak p => move |a, _, _| {
            if p.gap.take().is_some() { a.queue_draw() }
            p.hover(a, None)
        }));
        p.area.connect_drag_drop(|a, c, _, _, time| {
            a.drag_get_data(c, &gdk::Atom::intern("text/uri-list"), time);
            true
        });
        p.area.connect_drag_data_received(clone!(@weak p => move |a, c, x, y, data, _, time| {
            let at = (f64::from(x), f64::from(y));
            let (place, mut paths) = (p.at(at), dropped_paths(data));
            if let Some(gap) = p.gap_at(at).filter(|_| may_hold_folder()) {
                paths.retain(|p| p.is_dir());
                c.drag_finish(!paths.is_empty(), false, time);
                return action(Side::Keep(paths, gap));
            }
            c.drag_finish(place.is_some() && !paths.is_empty(), false, time);
            if let Some(place) = place {
                let how = drop_final(c, a, &place.path);
                action(Side::Drop(paths, place.path, how));
            }
        }));
        p.fit();
        p
    }

    fn index(&self, at: (f64, f64)) -> Option<usize> {
        let i = ((at.1 - HEAD) / ROW).floor();
        (self.opened.get() && i >= 0.0 && (i as usize) < self.places.borrow().len()).then_some(i as usize)
    }

    fn sorts(&self) -> bool {
        self.title == "Bookmarks"
    }

    /// The gap between two bookmarks at a point. The middle of a bookmark is the folder itself.
    pub fn gap_at(&self, at: (f64, f64)) -> Option<usize> {
        if !self.sorts() { return None }
        let count = self.places.borrow().len();
        if at.1 < HEAD || !self.opened.get() || count == 0 { return Some(if at.1 < HEAD && self.opened.get() { 0 } else { count }) }
        let row = (at.1 - HEAD) / ROW;
        if row >= count as f64 { return Some(count) }
        match row.fract() { f if f < 0.22 => Some(row as usize), f if f > 0.78 => Some(row as usize + 1), _ => None }
    }

    fn at(&self, at: (f64, f64)) -> Option<Place> {
        self.index(at).and_then(|i| self.places.borrow().get(i).cloned())
    }

    fn hover(&self, a: &gtk::DrawingArea, at: Option<(f64, f64)>) {
        let over = at.and_then(|at| self.index(at));
        if self.over.replace(over) != over {
            a.queue_draw();
        }
    }

    fn fit(&self) {
        let n = self.places.borrow().len() as f64;
        let body = if !self.opened.get() { 0.0 } else if n > 0.0 { n * ROW + 6.0 } else { 26.0 };
        self.area.set_size_request(-1, (HEAD + body) as i32);
        self.area.queue_draw();
    }

    pub fn set(&self, places: Vec<Place>) {
        if *self.places.borrow() != places {
            self.places.replace(places);
            self.fit();
        }
    }

    pub fn mark(&self, folder: &Path) {
        self.current.replace(folder.into());
        self.area.queue_draw();
    }

    fn draw(&self, cr: &Context, (w, h): (f64, f64)) {
        boxed(cr, rect(0.0, 0.0, w, h), (PANEL, 1.0), Some(EDGE), 6.0);
        chevron(cr, 16.0, HEAD / 2.0 + 0.5, self.opened.get(), SOFT, 4.5);
        text(cr, self.title, rect(28.0, 0.0, w - 60.0, HEAD), BOLD, TEXT, Al::L);
        if self.button.is_empty() {
            for i in 0..8 { // Blender's handle.
                fill(cr, rect(w - 22.0 + f64::from(i % 4) * 3.0, 14.0 + f64::from(i / 4) * 3.0, 1.0, 1.0), DIM, 1.0);
            }
        } else {
            icon(cr, w - 26.0, 7.0, self.button, TEXT, 16.0, 1.0);
        }
        if self.gap.get().is_some() && (!self.opened.get() || self.places.borrow().is_empty()) {
            boxed(cr, rect(0.0, 0.0, w, h), (SELECT, 0.25), Some(SELECT), 6.0);
        }
        if !self.opened.get() { return }
        let places = self.places.borrow();
        if places.is_empty() {
            text(cr, self.empty, rect(12.0, HEAD - 3.0, w - 20.0, 20.0), SMALL, SOFT, Al::L);
        }
        for (i, p) in places.iter().enumerate() {
            let r = rect(6.0, HEAD + 1.0 + i as f64 * ROW, w - 12.0, ROW - 2.0);
            let on = p.path == *self.current.borrow();
            if on {
                boxed(cr, r, (SELECT, 1.0), None, 4.0);
            } else if self.over.get() == Some(i) {
                boxed(cr, r, (SHINE, 0.08), None, 4.0);
            }
            let tint = if let Some(rgb) = p.tint { rgb } else if on { WHITE } else if p.icon == "file_folder" { FOLDER } else { ITEM };
            let faint = if p.path.starts_with("volume:") { 0.5 } else { 1.0 };
            crate::faces::icon(cr, (r.x + 10.0, r.y + 4.0), &p.path, p.icon, tint, 18.0, faint, on);
            let mut right = r.right() - 10.0;
            if p.removable {
                icon(cr, right - 14.0, r.y + 5.0, "tria_up_bar", if on { WHITE } else { SOFT }, 16.0, 1.0);
                right -= 24.0;
            }
            if let Some(share) = p.share {
                usage(cr, rect(right - 48.0, r.mid().1 - 2.5, 48.0, 5.0), share, on);
                right -= 56.0;
            }
            text(cr, &p.name, rect(r.x + 38.0, r.y, right - r.x - 40.0, r.h), NORMAL, if on { WHITE } else { ITEM }, Al::L);
        }
        if let Some(gap) = self.gap.get().filter(|_| !places.is_empty()) {
            fill(cr, rect(10.0, HEAD - 1.0 + gap as f64 * ROW, w - 20.0, 2.0), LIGHT, 1.0);
        }
    }
}

// --- Details --------------------------------------------------------------

/// A card of name and value rows.
pub struct Section {
    pub area: gtk::DrawingArea,
    pub rows: RefCell<Vec<(&'static str, String)>>,
    opened: Cell<bool>,
}

impl Section {
    pub fn new(title: &'static str, opened: bool) -> Rc<Section> {
        let s = Rc::new(Section { area: canvas(32), rows: RefCell::default(), opened: Cell::new(opened) });
        s.area.set_has_tooltip(true);
        s.area.connect_query_tooltip(clone!(@weak s => @default-return false, move |_, _, y, _, t| {
            let rows = s.rows.borrow();
            let row = if y >= 32 { rows.get((y as usize - 32) / 24) } else { None };
            t.set_text(row.map(|r| r.1.as_str()));
            row.is_some()
        }));
        s.area.connect_button_press_event(clone!(@weak s => @default-return GO, move |_, e| {
            if e.position().1 < 32.0 {
                s.opened.set(!s.opened.get());
                s.fit();
            }
            STOP
        }));
        s.area.connect_draw(clone!(@weak s => @default-return GO, move |a, cr| {
            let (w, h) = size(a);
            boxed(cr, rect(0.0, 0.0, w, h), (PANEL, 1.0), Some(EDGE), 6.0);
            chevron(cr, 16.0, 16.5, s.opened.get(), SOFT, 4.5);
            text(cr, title, rect(28.0, 0.0, w - 36.0, 32.0), BOLD, TEXT, Al::L);
            for (i, (name, value)) in s.rows.borrow().iter().enumerate().filter(|_| s.opened.get()) {
                let y = 32.0 + 24.0 * i as f64;
                if i > 0 { fill(cr, rect(12.0, y, w - 24.0, 1.0), EDGE, 1.0) }
                text(cr, name, rect(12.0, y, 76.0, 24.0), NORMAL, SOFT, Al::L);
                text(cr, value, rect(92.0, y, w - 104.0, 24.0), NORMAL, TEXT, Al::R);
            }
            GO
        }));
        s
    }

    pub fn set(&self, rows: Vec<(&'static str, String)>) {
        self.rows.replace(rows);
        self.fit();
    }

    fn fit(&self) {
        let n = self.rows.borrow().len() as i32;
        self.area.set_size_request(-1, 32 + if self.opened.get() && n > 0 { 8 + 24 * n } else { 0 });
        self.area.queue_draw();
    }
}

#[derive(Default)]
struct Shown { entry: Option<Arc<Entry>>, title: String, note: String, icon: &'static str }

/// The card with a picture, name and short description of what is selected.
pub struct Preview { pub area: gtk::DrawingArea, shown: RefCell<Shown> }

impl Preview {
    pub fn new() -> Rc<Preview> {
        let p = Rc::new(Preview { area: canvas(244), shown: RefCell::default() });
        p.area.connect_draw(clone!(@weak p => @default-return GO, move |a, cr| {
            let (s, w) = (p.shown.borrow(), size(a).0);
            boxed(cr, rect(0.0, 0.0, w, 244.0), (PANEL, 1.0), Some(EDGE), 6.0);
            let area = rect(10.0, 10.0, w - 20.0, 172.0);
            boxed(cr, area, (BOX, 1.0), None, 5.0);
            let room = area.shrink(8.0);
            let (cx, cy) = room.mid();
            let spot = rect(cx - 56.0, cy - 56.0, 112.0, 112.0);
            match s.entry.as_deref().map(|e| (e, thumbs::get(e))) {
                Some((_, Thumb::Image(image))) => {
                    let (iw, ih) = (f64::from(image.width()), f64::from(image.height()));
                    let k = (room.w / iw).min(room.h / ih);
                    picture(cr, &image, rect(cx - iw * k / 2.0, cy - ih * k / 2.0, iw * k, ih * k), 1.0);
                }
                Some((e, _)) => big_icon(cr, e, spot, if e.is_dir { FOLDER } else { ITEM }, 1.0, None),
                None if s.icon.is_empty() => {}
                None => icon(cr, spot.x, spot.y, s.icon, if s.icon == "file_folder_large" { FOLDER } else { ITEM }, 112.0, 1.0),
            }
            text(cr, &s.title, rect(14.0, 190.0, w - 28.0, 22.0), TITLE, STRONG, Al::C);
            text(cr, &s.note, rect(14.0, 212.0, w - 28.0, 20.0), NORMAL, SOFT, Al::C);
            GO
        }));
        p
    }

    pub fn set(&self, entry: Option<Arc<Entry>>, title: String, note: String, icon: &'static str) {
        self.area.set_tooltip_text(Some(&title));
        self.shown.replace(Shown { entry, title, note, icon });
        self.area.queue_draw();
    }

    pub fn title(&self) -> String {
        self.shown.borrow().title.clone()
    }
}

// --- Bottom ---------------------------------------------------------------

/// The line at the bottom: counts, free space and a size slider.
pub struct Status {
    pub area: gtk::DrawingArea,
    pub left: RefCell<String>,
    right: RefCell<(String, f64)>,
    slider: Cell<(&'static str, i32, i32, i32, i32)>,
}

const SLIDER: f64 = 120.0;

impl Status {
    pub fn new(changed: impl Fn(i32) + 'static) -> Rc<Status> {
        let s = Rc::new(Status {
            area: canvas(26), left: RefCell::default(), right: RefCell::default(), slider: Cell::new(("", 0, 1, 1, 0)),
        });
        s.area.connect_draw(clone!(@weak s => @default-return GO, move |a, cr| {
            let (w, h) = size(a);
            let track = rect(w - SLIDER - 10.0, 4.0, SLIDER, h - 8.0);
            let (name, low, high, _, value) = s.slider.get();
            let share = f64::from(value - low) / f64::from(high - low);
            boxed(cr, track, (BUTTON, 1.0), None, 4.0);
            let _ = cr.save();
            round(cr, track, 4.0);
            cr.clip();
            fill(cr, Rect { w: 6.0 + (track.w - 6.0) * share, ..track }, SELECT, 1.0);
            let _ = cr.restore();
            text(cr, name, rect(track.x + 8.0, track.y, 60.0, track.h), SMALL, STRONG, Al::L);
            text(cr, &value.to_string(), rect(track.x, track.y, track.w - 8.0, track.h), SMALL, STRONG, Al::R);
            let (free, used) = &*s.right.borrow();
            let mut x = track.x - 18.0;
            if !free.is_empty() {
                x -= width(free, SMALL);
                text(cr, free, rect(x, 0.0, 200.0, h), SMALL, SOFT, Al::L);
                x -= 78.0;
                usage(cr, rect(x, h / 2.0 - 2.0, 70.0, 4.0), *used, false);
            }
            text(cr, &s.left.borrow(), rect(10.0, 0.0, x - 20.0, h), SMALL, TEXT, Al::L);
            GO
        }));
        let slide = Rc::new(clone!(@weak s => move |x: f64| {
            let (_, low, high, step, value) = s.slider.get();
            let share = ((x - (size(&s.area).0 - SLIDER - 10.0)) / SLIDER).clamp(0.0, 1.0);
            let next = low + ((f64::from(high - low) * share) / f64::from(step)).round() as i32 * step;
            if next != value { changed(next) }
        }));
        s.area.connect_button_press_event(clone!(@strong slide => move |a, e| {
            if e.position().0 > size(a).0 - SLIDER - 10.0 { slide(e.position().0) }
            STOP
        }));
        s.area.connect_motion_notify_event(move |a, e| {
            let near = e.position().0 > size(a).0 - SLIDER - 40.0;
            if near && e.state().contains(gdk::ModifierType::BUTTON1_MASK) { slide(e.position().0) }
            GO
        });
        s
    }

    pub fn say(&self, left: String, free: String, used: f64) {
        self.left.replace(left);
        self.right.replace((free, used));
        self.area.queue_draw();
    }

    pub fn slide(&self, name: &'static str, low: i32, high: i32, step: i32, value: i32) {
        self.slider.set((name, low, high, step, value));
        self.area.queue_draw();
    }
}

/// Shows a running job. It appears after a moment, so that quick jobs do not flash.
pub struct JobRow {
    pub row: gtk::Box,
    timer: Cell<Option<glib::SourceId>>,
    /// When it started, or 0 while it waits for other jobs.
    started: Rc<Cell<i64>>,
    hold: gtk::Button,
    early: gtk::Button,
    stop: gtk::Button,
    up: gtk::Button,
}

impl JobRow {
    pub fn new(title: &str, progress: Arc<Progress>) -> JobRow {
        let (r, bar) = (row(8), canvas(20));
        r.set_border_width(4);
        r.set_no_show_all(true);
        bar.set_hexpand(true);
        let (title, p) = (title.to_string(), progress.clone());
        let started = Rc::new(Cell::new(glib::monotonic_time()));
        let since = started.clone();
        bar.connect_draw(move |a, cr| {
            let (w, h) = size(a);
            let (done, total) = (p.done.load(Relaxed), p.total.load(Relaxed));
            let share = if total > 0 { (done as f64 / total as f64).min(1.0) } else { 0.0 };
            boxed(cr, rect(0.0, 0.0, w, h), (FIELD, 1.0), Some(OUTLINE), 4.0);
            if share > 0.0 {
                boxed(cr, rect(1.0, 1.0, ((w - 2.0) * share).max(6.0), h - 2.0), (SELECT, 1.0), None, 3.0);
            }
            let name = p.current.lock().map(|c| c.clone()).unwrap_or_default();
            if since.get() == 0 {
                text(cr, &format!("{title}  (waiting)"), rect(8.0, 0.0, w - 16.0, h), SMALL, SOFT, Al::L);
                return GO;
            }
            text(cr, &format!("{title}  {name}"), rect(8.0, 0.0, w - 180.0, h), SMALL, STRONG, Al::L);
            let passed = (glib::monotonic_time() - since.get()) as f64 / 1e6;
            let left = if share > 0.02 && passed > 2.0 {
                format!("{} left   ", time_text(passed * (1.0 - share) / share))
            } else {
                String::new()
            };
            if total > 0 {
                text(cr, &format!("{left}{:.0}%", share * 100.0), rect(0.0, 0.0, w - 8.0, h), SMALL, STRONG, Al::R);
            }
            GO
        });
        let hold = gtk::Button::with_label("Pause");
        let p = progress.clone();
        hold.connect_clicked(move |b| {
            let on = !p.pause.load(Relaxed);
            p.pause.store(on, Relaxed);
            b.set_label(if on { "Resume" } else { "Pause" });
        });
        let stop = tool("x", "Cancel");
        stop.connect_clicked(move |_| progress.stop.store(true, Relaxed));
        let early = gtk::Button::with_label("Start Now");
        early.set_no_show_all(true);
        let up = gtk::Button::with_label("Earlier");
        up.set_tooltip_text(Some("Move this job up in the queue"));
        up.set_no_show_all(true);
        r.add(&bar);
        r.add(&up);
        r.add(&early);
        r.add(&hold);
        r.add(&stop);
        hold.show();
        bar.show();
        stop.show_all();
        let every = Duration::from_millis(100);
        let since = started.clone();
        let timer = glib::timeout_add_local(every, clone!(@weak r => @default-return glib::ControlFlow::Continue, move || {
            if glib::monotonic_time() - since.get() > 400_000 { r.show() }
            bar.queue_draw();
            glib::ControlFlow::Continue
        }));
        JobRow { row: r, timer: Cell::new(Some(timer)), started, hold, early, stop, up }
    }

    /// A row for a copy that was cut off, with buttons to go on or to forget it.
    pub fn stopped(title: &str, go_on: impl Fn() + 'static, forget: impl Fn() + 'static) -> gtk::Box {
        let r = row(8);
        r.set_border_width(4);
        let text = label(title, "");
        text.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        text.set_hexpand(true);
        text.set_margin_start(6);
        let (again, drop) = (gtk::Button::with_label("Resume"), gtk::Button::with_label("Discard"));
        class(&again, "primary", true);
        drop.set_tooltip_text(Some("Forget this job and delete the half of a file that it left"));
        again.connect_clicked(move |_| go_on());
        drop.connect_clicked(move |_| forget());
        r.add(&text);
        r.add(&again);
        r.add(&drop);
        r.show_all();
        r
    }

    /// Shows that the job waits for others, with a button that starts it at once.
    pub fn wait(&self, start: impl Fn() + 'static, earlier: impl Fn() + 'static) {
        self.started.set(0);
        self.hold.hide();
        self.early.show();
        self.up.show();
        self.up.connect_clicked(move |_| earlier());
        let start = Rc::new(start);
        // A cancelled job starts too, and then ends at once.
        for b in [&self.early, &self.stop] { b.connect_clicked(clone!(@strong start => move |_| start())); }
    }

    pub fn start(&self) {
        self.started.set(glib::monotonic_time());
        self.early.hide();
        self.up.hide();
        self.hold.show();
    }

    pub fn done(&self) {
        if let Some(timer) = self.timer.take() { timer.remove() }
        if let Some(parent) = self.row.parent().and_then(|p| p.downcast::<gtk::Container>().ok()) {
            parent.remove(&self.row);
        }
    }
}

fn time_text(seconds: f64) -> String {
    match seconds as u64 {
        s if s >= 3600 => format!("{} h {} min", s / 3600, s % 3600 / 60),
        s if s >= 60 => format!("{} min", s / 60 + 1),
        s => format!("{} s", s + 1),
    }
}

/// A short message over the file list, sometimes with a button.
pub struct Toast {
    holder: gtk::Box,
    text: gtk::Label,
    button: gtk::Button,
    timer: Cell<Option<glib::SourceId>>,
    action: RefCell<Option<Box<dyn Fn()>>>,
}

impl Toast {
    pub fn new(over: &gtk::Overlay) -> Rc<Toast> {
        let t = Rc::new(Toast {
            holder: row(8), text: label("", ""), button: gtk::Button::with_label(""), timer: Cell::new(None),
            action: RefCell::default(),
        });
        class(&t.holder, "toast", true);
        t.holder.set_halign(gtk::Align::Center);
        t.holder.set_valign(gtk::Align::End);
        t.holder.set_margin_bottom(14);
        t.text.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
        t.text.set_size_request(-1, 24);
        t.holder.add(&t.text);
        t.holder.add(&t.button);
        t.holder.set_no_show_all(true);
        t.text.show();
        over.add_overlay(&t.holder);
        t.button.connect_clicked(clone!(@weak t => move |_| {
            t.hide();
            let action = t.action.take();
            if let Some(action) = action { action() }
        }));
        t
    }

    pub fn say(self: &Rc<Self>, text: &str, bad: bool, stay: bool, action: Option<(&str, Box<dyn Fn()>)>) {
        if let Some(timer) = self.timer.take() { timer.remove() }
        class(&self.holder, "bad", bad);
        self.text.set_text(&text.replace('\n', " "));
        // An ellipsized label asks for no width of its own.
        self.text.set_width_chars((text.chars().count() as i32).min(70));
        self.button.set_visible(action.is_some());
        let slow = bad || action.is_some();
        if let Some((name, _)) = &action { self.button.set_label(name) }
        self.action.replace(action.map(|a| a.1));
        self.holder.show();
        if !stay {
            let t = self;
            let wait = Duration::from_millis(if slow { 7000 } else { 3000 });
            self.timer.set(Some(glib::timeout_add_local_once(wait, clone!(@weak t => move || {
                t.timer.take();
                t.holder.hide();
            }))));
        }
    }

    pub fn hide(&self) {
        if let Some(timer) = self.timer.take() { timer.remove() }
        self.holder.hide();
    }

    pub fn message(&self) -> String {
        if self.holder.is_visible() { self.text.text().into() } else { String::new() }
    }

    pub fn press(&self) {
        self.button.emit_clicked();
    }
}

// --- Tabs -----------------------------------------------------------------

pub enum Tabbed { Pick(usize), Close(usize), New, Move(usize, usize), Menu(usize),
    Drop(Vec<PathBuf>, PathBuf, gdk::DragAction),
    /// Folders that were dropped next to the tabs.
    Open(Vec<PathBuf>) }

/// The strip of tabs. It is hidden while there is only one, unless the window is split.
pub struct Tabs {
    pub area: gtk::DrawingArea,
    names: RefCell<(Vec<String>, usize)>,
    /// The folders of the tabs.
    pub folders: RefCell<Vec<PathBuf>>,
    over: Cell<(f64, f64)>,
    front: Cell<bool>,
    held: Cell<bool>,
    /// The tab that files are held over, and the clock that shows it.
    waiting: RefCell<Option<(usize, glib::SourceId)>>,
}

impl Tabs {
    pub fn new(action: impl Fn(Tabbed) + 'static) -> Rc<Tabs> {
        let t = Rc::new(Tabs {
            area: canvas(28), names: RefCell::default(), over: Cell::new((-1.0, -1.0)), front: Cell::new(true),
            held: Cell::new(false), folders: RefCell::default(), waiting: RefCell::default(),
        });
        t.area.set_no_show_all(true);
        t.area.connect_draw(clone!(@weak t => @default-return GO, move |a, cr| { t.draw(cr, size(a)); GO }));
        t.area.connect_leave_notify_event(clone!(@weak t => @default-return GO, move |a, _| {
            t.over.set((-1.0, -1.0));
            a.queue_draw();
            GO
        }));
        let action = Rc::new(action);
        t.area.connect_motion_notify_event(clone!(@weak t, @strong action => @default-return GO, move |a, e| {
            t.over.set(e.position());
            a.queue_draw();
            let (now, count) = { let n = t.names.borrow(); (n.1, n.0.len()) };
            if t.held.get() && e.state().contains(gdk::ModifierType::BUTTON1_MASK) {
                let to = (e.position().0 / t.wide()).max(0.0) as usize;
                if to != now && to < count { action(Tabbed::Move(now, to)) }
            }
            GO
        }));
        t.area.connect_button_release_event(clone!(@weak t => @default-return GO, move |_, _| { t.held.set(false); GO }));
        accept_files(&t.area);
        t.area.connect_drag_motion(clone!(@weak t, @strong action => @default-return false, move |a, c, x, y, time| {
            t.over.set((f64::from(x), f64::from(y)));
            a.queue_draw();
            let i = (f64::from(x) / t.wide()) as usize;
            let folder = t.folders.borrow().get(i).cloned();
            t.wait(folder.is_some().then_some(i), &action);
            match folder {
                Some(folder) => c.drag_status(drop_action(c, a, &folder), time),
                None if may_hold_folder() => c.drag_status(c.suggested_action(), time),
                None => return false,
            }
            true
        }));
        t.area.connect_drag_leave(clone!(@weak t, @strong action => move |a, _, _| {
            t.wait(None, &action);
            t.over.set((-1.0, -1.0));
            a.queue_draw();
        }));
        t.area.connect_drag_drop(|a, c, _, _, time| {
            a.drag_get_data(c, &gdk::Atom::intern("text/uri-list"), time);
            true
        });
        t.area.connect_drag_data_received(clone!(@weak t, @strong action => move |a, c, x, _, data, _, time| {
            let mut paths = dropped_paths(data);
            let folder = t.folders.borrow().get((f64::from(x) / t.wide()) as usize).cloned();
            if folder.is_none() { paths.retain(|p| p.is_dir()) }
            c.drag_finish(!paths.is_empty(), false, time);
            match folder {
                Some(folder) => {
                    let how = drop_final(c, a, &folder);
                    action(Tabbed::Drop(paths, folder, how));
                }
                None => action(Tabbed::Open(paths)),
            }
        }));
        t.area.connect_button_press_event(clone!(@weak t => @default-return GO, move |_, e| {
            let (x, wide) = (e.position().0, t.wide());
            let (i, n) = ((x / wide) as usize, t.names.borrow().0.len());
            let first = e.event_type() == gdk::EventType::ButtonPress;
            if i >= n {
                let plus = x < wide * n as f64 + 28.0;
                if plus == first { action(Tabbed::New) } // One click on the plus, or two on the empty part.
            } else if !first {
            } else if e.button() == 2 || (e.button() == 1 && x > (i + 1) as f64 * wide - 22.0) {
                action(Tabbed::Close(i));
            } else if e.button() == 3 {
                action(Tabbed::Menu(i));
            } else if e.button() == 1 {
                t.held.set(true);
                action(Tabbed::Pick(i));
            }
            STOP
        }));
        t
    }

    /// Shows a tab after files were held over it for a moment.
    fn wait(self: &Rc<Self>, on: Option<usize>, action: &Rc<impl Fn(Tabbed) + 'static>) {
        if self.waiting.borrow().as_ref().map(|w| w.0) == on { return }
        if let Some((_, timer)) = self.waiting.take() { timer.remove() }
        let Some(i) = on.filter(|i| *i != self.names.borrow().1) else { return };
        let t = self;
        let timer = glib::timeout_add_local_once(Duration::from_millis(600), clone!(@weak t, @strong action => move || {
            t.waiting.take();
            action(Tabbed::Pick(i));
        }));
        self.waiting.replace(Some((i, timer)));
    }

    fn wide(&self) -> f64 {
        ((size(&self.area).0 - 28.0) / self.names.borrow().0.len().max(1) as f64).clamp(40.0, 180.0)
    }

    pub fn set(&self, names: Vec<String>, now: usize, always: bool, front: bool) {
        self.area.set_visible(always || names.len() > 1);
        self.names.replace((names, now));
        self.front.set(front);
        self.area.queue_draw();
    }

    fn draw(&self, cr: &Context, (w, h): (f64, f64)) {
        fill(cr, rect(0.0, 0.0, w, h), TABS, 1.0);
        let (wide, (names, now)) = (self.wide(), &*self.names.borrow());
        for (i, name) in names.iter().enumerate() {
            let r = rect(i as f64 * wide + 1.0, 3.0, wide - 2.0, h - 3.0);
            let (on, over) = (i == *now, r.has(self.over.get()));
            let _ = cr.save();
            cr.rectangle(r.x, 0.0, r.w, h);
            cr.clip();
            if on || over {
                boxed(cr, Rect { h: r.h + 6.0, ..r }, (if on { HEADER } else { TAB }, 1.0), None, 5.0);
            }
            if on && self.front.get() { fill(cr, rect(r.x + 6.0, r.y, r.w - 12.0, 2.0), SELECT, 1.0) }
            let _ = cr.restore();
            text(cr, name, rect(r.x + 9.0, r.y, r.w - 32.0, r.h), SMALL, if on { STRONG } else { SOFT }, Al::L);
            if on || over { icon(cr, r.right() - 20.0, r.y + 5.0, "x", SOFT, 15.0, 1.0) }
        }
        icon(cr, names.len() as f64 * wide + 6.0, 7.0, "add", SOFT, 16.0, 1.0);
    }
}

pub fn clipboard() -> gtk::Clipboard {
    gtk::Clipboard::get(&gdk::SELECTION_CLIPBOARD)
}

/// Runs slow work on another thread, then `done` with its result back here.
pub fn background<T: Send + 'static>(work: impl FnOnce() -> T + Send + 'static, done: impl FnOnce(Option<T>) + 'static) {
    glib::MainContext::default().spawn_local(async move { done(gio::spawn_blocking(work).await.ok()) });
}
