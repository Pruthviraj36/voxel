// SPDX-License-Identifier: GPL-3.0-or-later
//! Zoom for the preview, and pinching with two fingers.
use crate::theme::{rect, Rect};
use gtk::prelude::*;
use std::cell::Cell;
use std::rc::Rc;

/// One press of a zoom key, or one notch of the wheel.
pub const STEP: f64 = 1.25;

/// What part of a picture is visible, and how large.
#[derive(Clone, Copy, Debug)]
pub struct Lens {
    /// 1 is the whole picture.
    pub scale: f64,
    /// The point of the picture in the middle of the window, from 0 to 1.
    pub at: (f64, f64),
    /// The size of the whole picture at scale 1.
    pub fit: (f64, f64),
    room: (f64, f64),
    /// The scale at which one pixel of the file is one pixel of the screen, if the file has pixels.
    pub full: Option<f64>,
}

impl Lens {
    /// Shows a whole picture. `size` is what was loaded, `long` the longer side in the file, and `dense` the screen pixels per unit.
    pub fn new(size: (f64, f64), long: Option<f64>, room: (f64, f64), dense: f64) -> Lens {
        // Small pictures are not enlarged.
        let k = (room.0 / size.0).min(room.1 / size.1).min(1.0 / dense);
        let fit = (size.0 * k, size.1 * k);
        Lens { scale: 1.0, at: (0.5, 0.5), fit, room, full: long.map(|l| l / dense / fit.0.max(fit.1)) }
    }

    pub fn most(&self) -> f64 {
        self.full.map_or(8.0, |f| (f * 16.0).max(8.0))
    }

    pub fn zoomed(&self) -> bool { self.scale > 1.001 }

    fn shown(&self) -> (f64, f64) { (self.fit.0 * self.scale, self.fit.1 * self.scale) }

    /// Where the picture is drawn.
    pub fn place(&self) -> Rect {
        let (w, h) = self.shown();
        rect(self.room.0 / 2.0 - self.at.0 * w, self.room.1 / 2.0 - self.at.1 * h, w, h)
    }

    /// Changes the scale, and keeps what is under `spot` there.
    pub fn zoom(&mut self, by: f64, spot: Option<(f64, f64)>) {
        let from = self.shown();
        self.scale = (self.scale * by).clamp(1.0, self.most());
        if !self.zoomed() { self.scale = 1.0 }
        let to = self.shown();
        let spot = spot.unwrap_or((self.room.0 / 2.0, self.room.1 / 2.0));
        let (x, y) = (spot.0 - self.room.0 / 2.0, spot.1 - self.room.1 / 2.0);
        self.at = (self.at.0 + x / from.0 - x / to.0, self.at.1 + y / from.1 - y / to.1);
        self.clamp();
    }

    /// Moves the picture along with the hand.
    pub fn pan(&mut self, x: f64, y: f64) {
        let (w, h) = self.shown();
        self.at = (self.at.0 - x / w, self.at.1 - y / h);
        self.clamp();
    }

    /// No empty border while the picture is larger than the window.
    fn clamp(&mut self) {
        let (w, h) = self.shown();
        let keep = |at: f64, room: f64, side: f64| if side <= room { 0.5 } else { at.clamp(room / 2.0 / side, 1.0 - room / 2.0 / side) };
        self.at = (keep(self.at.0, self.room.0, w), keep(self.at.1, self.room.1, h));
    }

    /// Such as "50%". Pictures count their own pixels, and drawings the size that fits.
    pub fn percent(&self) -> String {
        format!("{:.0}%", self.scale / self.full.unwrap_or(1.0) * 100.0)
    }
}

/// Calls `action` with the change since the last call, and the middle of the fingers.
pub fn on_pinch(on: &impl IsA<gtk::Widget>, action: impl Fn(f64, Option<(f64, f64)>) + 'static) {
    on.add_events(gtk::gdk::EventMask::TOUCHPAD_GESTURE_MASK | gtk::gdk::EventMask::TOUCH_MASK);
    let pinch = gtk::GestureZoom::new(on);
    let last = Rc::new(Cell::new(1.0));
    let l = last.clone();
    pinch.connect_begin(move |_, _| l.set(1.0));
    pinch.connect_scale_changed(move |g, scale| {
        if scale > 0.0 { action(scale / last.replace(scale), g.bounding_box_center()) }
    });
    // The widget does not keep its gestures alive. They have to go before the widget does, or GTK ends the program.
    let pinch = Cell::new(Some(pinch));
    on.connect_destroy(move |_| drop(pinch.take()));
}
