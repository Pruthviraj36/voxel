// SPDX-License-Identifier: GPL-3.0-or-later
//! Colours and icons that the user gave to single folders.
use crate::ops::parent;
use crate::theme::{self, rect, Rect};
use gtk::cairo::{Context, Format, ImageSurface};
use gtk::gdk_pixbuf::{InterpType, Pixbuf};
use gtk::gdk::prelude::GdkContextExt;
use gtk::glib;
use serde::{Deserialize, Serialize};
use std::cell::RefCell;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// How a folder looks. No colour and no icon mean the usual ones.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(default)]
pub struct Face {
    pub color: Option<u32>,
    /// The name of an icon of the app, or the path of a picture.
    pub icon: String,
}

pub const COLORS: [(&str, u32); 12] = [("Red", 0xe0554f), ("Orange", 0xe08a3c), ("Yellow", 0xe0c23e), ("Lime", 0xa5c24a), ("Green", 0x5fae52), ("Teal", 0x3fae96),
    ("Sky", 0x4aaed9), ("Blue", 0x5a86e0), ("Purple", 0xa673d6), ("Pink", 0xdb6fae), ("Brown", 0xa47551), ("Grey", 0x8f8f8f)];

pub const ICONS: [&str; 20] = ["home", "desktop", "documents", "import", "file_image", "file_movie", "file_sound", "file_text", "file_script", "file_archive",
    "file_3d", "scene", "package", "console", "solo_on", "greasepencil", "play", "preferences", "linked", "network_drive"];

const SIDE: i32 = 256;

thread_local! {
    static FACES: RefCell<HashMap<PathBuf, Rc<Face>>> = RefCell::default();
    static PICTURES: RefCell<HashMap<String, Option<ImageSurface>>> = RefCell::default();
}

pub fn set_all<'a>(faces: impl Iterator<Item = (&'a String, &'a Face)>) {
    FACES.set(faces.map(|(p, f)| (p.into(), Rc::new(f.clone()))).collect());
}

pub fn of(path: &Path) -> Option<Rc<Face>> {
    FACES.with_borrow(|f| if f.is_empty() { None } else { f.get(path).cloned() })
}

impl Face {
    pub fn is_plain(&self) -> bool {
        self.color.is_none() && self.icon.is_empty()
    }

    /// The own picture, if there is one and it can be read.
    pub fn picture(&self) -> Option<ImageSurface> {
        if !self.icon.starts_with('/') { return None }
        PICTURES.with_borrow_mut(|all| all.entry(self.icon.clone()).or_insert_with(|| {
            let pix = Pixbuf::from_file(&self.icon).ok()?;
            let surface = ImageSurface::create(Format::ARgb32, pix.width(), pix.height()).ok()?;
            let cr = Context::new(&surface).ok()?;
            cr.set_source_pixbuf(&pix, 0.0, 0.0);
            cr.paint().ok()?;
            drop(cr);
            Some(surface)
        }).clone())
    }

    /// The icon of the app that was chosen.
    pub fn symbol(&self) -> Option<&str> {
        // Up to 2.6.0 there was a Blender logo, which is a trademark and not free to use.
        let name = if self.icon == "blender" { "scene" } else { self.icon.as_str() };
        Some(name).filter(|i| theme::known(i))
    }
}

/// Draws a picture inside a square, in its own proportions.
pub fn fit(cr: &Context, image: &ImageSurface, area: Rect, alpha: f64) {
    let (w, h) = (f64::from(image.width()), f64::from(image.height()));
    let k = (area.w / w).min(area.h / h);
    let (cx, cy) = area.mid();
    crate::view::picture(cr, image, rect(cx - w * k / 2.0, cy - h * k / 2.0, w * k, h * k), alpha);
}

/// The small icon of an item. `chosen` means that it stands on the selection colour, where only white shows well.
pub fn icon(cr: &Context, spot: (f64, f64), path: &Path, name: &str, rgb: u32, size: f64, alpha: f64, chosen: bool) {
    let Some(face) = of(path) else { return theme::icon(cr, spot.0, spot.1, name, rgb, size, alpha) };
    if let Some(image) = face.picture() { return fit(cr, &image, rect(spot.0, spot.1, size, size), alpha) }
    let rgb = if chosen { rgb } else { face.color.unwrap_or(rgb) };
    theme::icon(cr, spot.0, spot.1, face.symbol().unwrap_or(name), rgb, size, alpha);
}

/// Keeps a small copy of a picture, so that the icon stays when the original goes away.
pub fn keep(picture: &Path) -> io::Result<String> {
    let fail = |e: glib::Error| crate::ops::problem(e.message().to_string());
    let mut pix = Pixbuf::from_file(picture).map_err(fail)?;
    pix = pix.apply_embedded_orientation().unwrap_or(pix);
    let long = pix.width().max(pix.height());
    if long > SIDE {
        let size = |v: i32| (v * SIDE / long).max(1);
        pix = pix.scale_simple(size(pix.width()), size(pix.height()), InterpType::Hyper).unwrap_or(pix);
    }
    let data = pix.save_to_bufferv("png", &[]).map_err(fail)?;
    let sum = glib::compute_checksum_for_data(glib::ChecksumType::Sha256, &data).unwrap_or_default();
    let file = glib::user_data_dir().join(format!("voxel/icons/{}.png", &sum[..32.min(sum.len())]));
    std::fs::create_dir_all(parent(&file))?;
    std::fs::write(&file, data)?;
    file.into_os_string().into_string().map_err(|_| crate::ops::problem("The name of the data folder is not readable text"))
}
