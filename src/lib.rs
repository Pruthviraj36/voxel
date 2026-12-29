// SPDX-License-Identifier: GPL-3.0-or-later
//! Voxel, a fast file manager with the look of a 3D app.
pub mod admin;
pub mod archives;
pub mod bus;
pub mod desktop;
pub mod dialogs;
pub mod differ;
pub mod faces;
pub mod git;
pub mod images;
pub mod index;
pub mod jobs;
pub mod measure;
pub mod media;
pub mod model;
pub mod notes;
pub mod ops;
pub mod play;
pub mod state;
pub mod sums;
pub mod sync;
pub mod term;
pub mod theme;
pub mod thumbs;
pub mod trash;
pub mod tree;
pub mod unfinished;
pub mod view;
pub mod widgets;
pub mod window;
pub mod zoom;

use gtk::glib;

/// Runs an action on the main thread, from any thread.
pub fn post(action: impl FnOnce() + Send + 'static) {
    let mut action = Some(action);
    glib::source::idle_source_new(None, glib::Priority::DEFAULT, move || {
        if let Some(action) = action.take() {
            action();
        }
        glib::ControlFlow::Break
    }).attach(Some(&glib::MainContext::default()));
}
