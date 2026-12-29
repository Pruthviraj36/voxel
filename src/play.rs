// SPDX-License-Identifier: GPL-3.0-or-later
//! Plays music and videos in the preview. It uses GStreamer, which is loaded when it is first needed.
use gtk::glib::{self, translate::*};
use gtk::prelude::*;
use libloading::os::unix::{Library, Symbol, RTLD_NOW};
use std::ffi::{c_char, c_int, c_void};
use std::path::Path;

type Raw = *mut c_void;
const TIME: c_int = 3;

struct Gst {
    make: Symbol<unsafe extern "C" fn(*const c_char, *const c_char) -> Raw>,
    set_state: Symbol<unsafe extern "C" fn(Raw, c_int) -> c_int>,
    get_state: Symbol<unsafe extern "C" fn(Raw, *mut c_int, *mut c_int, u64) -> c_int>,
    position: Symbol<unsafe extern "C" fn(Raw, c_int, *mut i64) -> c_int>,
    duration: Symbol<unsafe extern "C" fn(Raw, c_int, *mut i64) -> c_int>,
    seek: Symbol<unsafe extern "C" fn(Raw, c_int, c_int, i64) -> c_int>,
    _library: Library,
}

impl Gst {
    fn load() -> Option<Gst> {
        // SAFETY: these are functions of GStreamer 1.0 with the types from its headers. The library is never closed.
        unsafe {
            let l = Library::open(Some("libgstreamer-1.0.so.0"), RTLD_NOW).ok()?;
            let start: Symbol<unsafe extern "C" fn(*mut c_int, *mut c_void, *mut c_void) -> c_int> = l.get(b"gst_init_check\0").ok()?;
            if start(std::ptr::null_mut(), std::ptr::null_mut(), std::ptr::null_mut()) == 0 { return None }
            Some(Gst {
                make: l.get(b"gst_element_factory_make\0").ok()?, set_state: l.get(b"gst_element_set_state\0").ok()?,
                get_state: l.get(b"gst_element_get_state\0").ok()?, position: l.get(b"gst_element_query_position\0").ok()?,
                duration: l.get(b"gst_element_query_duration\0").ok()?, seek: l.get(b"gst_element_seek_simple\0").ok()?, _library: l,
            })
        }
    }

    fn element(&self, name: &std::ffi::CStr) -> Option<glib::Object> {
        // SAFETY: a new element has a floating reference, which this takes.
        unsafe {
            let raw = (self.make)(name.as_ptr(), std::ptr::null());
            (!raw.is_null()).then(|| from_glib_none(raw.cast::<glib::gobject_ffi::GObject>()))
        }
    }
}

pub struct Player {
    bin: glib::Object,
    gst: &'static Gst,
    /// Shows the picture of a video.
    pub screen: Option<gtk::Widget>,
}

impl Player {
    /// Prepares a file. Nothing if a part of GStreamer is missing. The screen must be in a window
    /// before `play`, or GStreamer opens a window of its own.
    pub fn new(path: &Path, video: bool) -> Option<Player> {
        thread_local! { static GST: Option<&'static Gst> = Gst::load().map(|g| &*Box::leak(Box::new(g))); }
        let gst = GST.with(|g| *g)?;
        let bin = gst.element(c"playbin")?;
        let sink = gst.element(if video { c"gtksink" } else { c"fakesink" })?;
        let screen = if video { sink.property::<Option<gtk::Widget>>("widget") } else { None };
        bin.set_property("video-sink", &sink);
        bin.set_property("uri", crate::desktop::uri(path));
        Some(Player { bin, gst, screen })
    }

    fn raw(&self) -> Raw {
        self.bin.as_ptr().cast()
    }

    pub fn play(&self, on: bool) {
        // SAFETY: the element lives as long as this struct, here and below.
        unsafe { (self.gst.set_state)(self.raw(), if on { 4 } else { 3 }); }
    }

    /// Whether the file turned out to be unplayable.
    pub fn failed(&self) -> bool {
        unsafe { (self.gst.get_state)(self.raw(), std::ptr::null_mut(), std::ptr::null_mut(), 0) == 0 }
    }

    /// The position and the length in seconds, once they are known.
    pub fn times(&self) -> Option<(f64, f64)> {
        let (mut at, mut all) = (0, 0);
        let known = unsafe { (self.gst.position)(self.raw(), TIME, &mut at) != 0 && (self.gst.duration)(self.raw(), TIME, &mut all) != 0 };
        (known && all > 0).then(|| (at as f64 / 1e9, all as f64 / 1e9))
    }

    pub fn seek(&self, seconds: f64) {
        unsafe { (self.gst.seek)(self.raw(), TIME, 1 | 4, (seconds * 1e9) as i64); } // At once, to a full picture.
    }

    pub fn mute(&self, on: bool) {
        self.bin.set_property("mute", on);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        unsafe { (self.gst.set_state)(self.raw(), 1); }
    }
}
