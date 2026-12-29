// SPDX-License-Identifier: GPL-3.0-or-later
//! The terminal panel. It uses the VTE library, which is loaded when the panel is first opened.
use crate::theme;
use crate::widgets::class;
use gtk::glib::{self, clone, translate::*};
use gtk::prelude::*;
use libloading::os::unix::{Library, Symbol, RTLD_NOW};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_int, c_long, c_void, CString, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::time::Duration;

type Raw = *mut gtk::ffi::GtkWidget;
type Spawned = unsafe extern "C" fn(Raw, c_int, *mut glib::ffi::GError, *mut c_void);

struct Vte {
    new: Symbol<unsafe extern "C" fn() -> Raw>,
    #[allow(clippy::type_complexity)]
    spawn: Symbol<unsafe extern "C" fn(Raw, c_int, *const c_char, *const *const c_char, *const *const c_char, c_int, *const c_void, *const c_void,
        *const c_void, c_int, *const c_void, Spawned, *mut c_void)>,
    colors: Symbol<unsafe extern "C" fn(Raw, *const gtk::gdk::ffi::GdkRGBA, *const gtk::gdk::ffi::GdkRGBA, *const c_void, usize)>,
    scrollback: Symbol<unsafe extern "C" fn(Raw, c_long)>,
    font: Symbol<unsafe extern "C" fn(Raw, *const gtk::pango::ffi::PangoFontDescription)>,
    feed: Symbol<unsafe extern "C" fn(Raw, *const c_char, isize)>,
    copy: Symbol<unsafe extern "C" fn(Raw, c_int)>,
    paste: Symbol<unsafe extern "C" fn(Raw)>,
    pty: Symbol<unsafe extern "C" fn(Raw) -> *mut c_void>,
    fd: Symbol<unsafe extern "C" fn(*mut c_void) -> c_int>,
    _library: Library,
}

impl Vte {
    fn load() -> Option<Vte> {
        // SAFETY: these are functions of VTE 2.91 with the types from its headers. The library is never closed.
        unsafe {
            let l = Library::open(Some("libvte-2.91.so.0"), RTLD_NOW).ok()?;
            Some(Vte {
                new: l.get(b"vte_terminal_new\0").ok()?, spawn: l.get(b"vte_terminal_spawn_async\0").ok()?,
                colors: l.get(b"vte_terminal_set_colors\0").ok()?, scrollback: l.get(b"vte_terminal_set_scrollback_lines\0").ok()?,
                font: l.get(b"vte_terminal_set_font\0").ok()?, feed: l.get(b"vte_terminal_feed_child\0").ok()?,
                copy: l.get(b"vte_terminal_copy_clipboard_format\0").ok()?, paste: l.get(b"vte_terminal_paste_clipboard\0").ok()?,
                pty: l.get(b"vte_terminal_get_pty\0").ok()?, fd: l.get(b"vte_pty_get_fd\0").ok()?, _library: l,
            })
        }
    }
}

fn vte() -> Option<&'static Vte> {
    thread_local! { static VTE: Option<&'static Vte> = Vte::load().map(|v| &*Box::leak(Box::new(v))); }
    VTE.with(|v| *v)
}

pub struct Term {
    pub holder: gtk::Box,
    pub widget: gtk::Widget,
    pid: Cell<i32>,
    /// The folder that the shell was sent to but has not reached yet.
    sent: RefCell<Option<PathBuf>>,
    folder: RefCell<PathBuf>,
    waiting: Cell<bool>,
    moved: Box<dyn Fn(PathBuf)>,
}

/// Quotes a path for a shell. A name with control characters could act like pressed keys, so it is refused.
pub fn quoted(path: &Path) -> Option<Vec<u8>> {
    let bytes = path.as_os_str().as_bytes();
    if bytes.iter().any(|b| *b < 0x20 || *b == 0x7f) || std::str::from_utf8(bytes).is_ok_and(|t| t.chars().any(char::is_control)) { return None }
    Some(glib::shell_quote(path).as_bytes().to_vec())
}

impl Term {
    /// Sets the colours of the current theme.
    pub fn paint(&self) {
        let Some(v) = vte() else { return };
        let rgba = |c: u32| {
            let c = theme::real(c);
            gtk::gdk::RGBA::new(f64::from(c >> 16 & 255) / 255.0, f64::from(c >> 8 & 255) / 255.0, f64::from(c & 255) / 255.0, 1.0)
        };
        // SAFETY: the widget is alive, and the colours live through the call.
        unsafe { (v.colors)(self.widget.as_ptr(), rgba(theme::TEXT).to_glib_none().0, rgba(theme::PAPER).to_glib_none().0, std::ptr::null(), 0) }
    }

    /// Starts a shell. `moved` hears about its new folder, and `ended` when it is over. Nothing without VTE.
    pub fn new(folder: &Path, moved: impl Fn(PathBuf) + 'static, ended: impl Fn() + 'static) -> Option<Rc<Term>> {
        let v = vte()?;
        // SAFETY: VTE makes a normal floating widget, and all pointers live through each call.
        let widget: gtk::Widget = unsafe { from_glib_none((v.new)()) };
        let raw = widget.as_ptr();
        let font = gtk::pango::FontDescription::from_string("monospace 10");
        unsafe {
            (v.scrollback)(raw, 10_000);
            (v.font)(raw, font.to_glib_none().0);
        }
        let holder = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        class(&holder, "terminal", true);
        let bar = gtk::Scrollbar::new(gtk::Orientation::Vertical, widget.property::<Option<gtk::Adjustment>>("vadjustment").as_ref());
        holder.pack_start(&widget, true, true, 0);
        holder.add(&bar);
        let t = Rc::new(Term {
            holder, widget, pid: Cell::new(0), sent: RefCell::default(), folder: RefCell::new(folder.into()), waiting: Cell::new(false), moved: Box::new(moved),
        });
        t.paint();
        t.widget.connect_local("child-exited", false, move |_| { ended(); None });
        t.widget.connect_local("contents-changed", false, clone!(@weak t => @default-return None, move |_| {
            if !t.waiting.replace(true) {
                glib::timeout_add_local_once(Duration::from_millis(250), clone!(@weak t => move || { t.waiting.set(false); t.look() }));
            }
            None
        }));
        crate::view::accept_files(&t.widget);
        t.widget.connect_drag_data_received(clone!(@weak t => move |w, _, _, _, data, _, _| {
            for path in crate::view::dropped_paths(data) {
                if let Some(mut text) = quoted(&path) { text.push(b' '); t.feed(&text) }
            }
            w.grab_focus();
        }));
        t.widget.connect_button_press_event(clone!(@weak t => @default-return glib::Propagation::Proceed, move |_, e| {
            if e.button() != 3 { return glib::Propagation::Proceed }
            let m = crate::widgets::Menu::default();
            m.add("copydown", "Copy", "Ctrl Shift C", true, clone!(@weak t => move || t.copy()));
            m.add("pastedown", "Paste", "Ctrl Shift V", true, clone!(@weak t => move || t.paste()));
            m.at_pointer(&t.widget);
            glib::Propagation::Stop
        }));
        t.start(v, folder);
        Some(t)
    }

    fn start(self: &Rc<Self>, v: &Vte, folder: &Path) {
        unsafe extern "C" fn ready(_: Raw, pid: c_int, _: *mut glib::ffi::GError, data: *mut c_void) {
            // SAFETY: this is the box from below. VTE calls this function exactly once.
            let term = unsafe { Box::from_raw(data.cast::<Weak<Term>>()) };
            if let Some(t) = term.upgrade() { t.pid.set(pid) }
        }
        let shell = std::env::var_os("SHELL").filter(|s| Path::new(s).is_absolute()).unwrap_or_else(|| "/bin/sh".into());
        let text = |s: &OsStr| CString::new(s.as_bytes()).unwrap_or_default();
        let (shell, folder) = (text(&shell), text(folder.as_os_str()));
        let args = [shell.as_ptr(), std::ptr::null()];
        let data = Box::into_raw(Box::new(Rc::downgrade(self)));
        let none = std::ptr::null();
        // SAFETY: VTE copies the strings before it returns.
        unsafe {
            (v.spawn)(self.widget.as_ptr(), 0, folder.as_ptr(), args.as_ptr(), std::ptr::null(), 0, none, none, none, -1, none, ready, data.cast());
        }
    }

    pub fn feed(&self, text: &[u8]) {
        // SAFETY: the pointer and length are of a live slice.
        if let Some(v) = vte() { unsafe { (v.feed)(self.widget.as_ptr(), text.as_ptr().cast(), text.len() as isize) } }
    }

    pub fn copy(&self) {
        if let Some(v) = vte() { unsafe { (v.copy)(self.widget.as_ptr(), 1) } }
    }

    pub fn paste(&self) {
        if let Some(v) = vte() { unsafe { (v.paste)(self.widget.as_ptr()) } }
    }

    /// Whether the shell waits for a command, so that it can be sent elsewhere.
    pub fn idle(&self) -> bool {
        let (Some(v), pid) = (vte(), self.pid.get()) else { return false };
        // SAFETY: the pty belongs to the living widget.
        let front = unsafe {
            let pty = (v.pty)(self.widget.as_ptr());
            if pty.is_null() { return false }
            libc::tcgetpgrp((v.fd)(pty))
        };
        pid > 0 && front == pid
    }

    /// Whether a program would be stopped by closing the panel.
    pub fn busy(&self) -> bool {
        self.pid.get() > 0 && !self.idle()
    }

    pub fn place(&self) -> Option<PathBuf> {
        std::fs::read_link(format!("/proc/{}/cwd", self.pid.get())).ok()
    }

    /// Sends the shell to a folder, unless a program is running in it.
    pub fn go(self: &Rc<Self>, folder: &Path) {
        if *self.folder.borrow() == folder { return }
        self.folder.replace(folder.into());
        let real = std::fs::canonicalize(folder).unwrap_or_else(|_| folder.into());
        if self.sent.borrow().is_none() && self.place().as_ref() == Some(&real) { return }
        let Some(name) = quoted(folder).filter(|_| self.idle()) else { return };
        self.sent.replace(Some(real.clone()));
        // Ctrl+E and Ctrl+U first remove what was typed. The space keeps the line out of the history of most shells.
        self.feed(&[b"\x05\x15 cd ", name.as_slice(), b"\r"].concat());
        let t = self;
        glib::timeout_add_local_once(Duration::from_millis(1500), clone!(@weak t => move || {
            if *t.sent.borrow() == Some(real) { t.sent.take(); }
        }));
    }

    /// Follows a `cd` that was typed in the shell.
    fn look(&self) {
        let Some(place) = self.place() else { return };
        let sent = self.sent.borrow().clone();
        if let Some(goal) = sent {
            if goal == place { self.sent.take(); }
            return;
        }
        let known = std::fs::canonicalize(&*self.folder.borrow()).ok();
        if known.as_ref() != Some(&place) && self.idle() && place.is_dir() {
            self.folder.replace(place.clone());
            (self.moved)(place);
        }
    }
}
