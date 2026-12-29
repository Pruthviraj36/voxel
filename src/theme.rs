// SPDX-License-Identifier: GPL-3.0-or-later
//! Colours, text, icons and boxes. The colours come from Blender's default theme.
use gtk::cairo::{Context, Format, ImageSurface};
use gtk::{glib, pango};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::f64::consts::PI;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

/// Colours with a name are numbers above this one. They turn into a real colour when something is drawn.
const NAMED: u32 = 0x0100_0000;

macro_rules! colors {
    ($($name:ident $dark:literal $light:literal)*) => {
        #[allow(clippy::upper_case_acronyms, non_camel_case_types)]
        enum Number { $($name),* }
        $(pub const $name: u32 = NAMED + Number::$name as u32;)*
        /// Each colour in the dark and in the light theme.
        const COLORS: &[(u32, u32)] = &[$(($dark, $light)),*];
    };
}
colors! {
    BACK 0x282828 0xfbfbfb
    ROW_ALT 0x2b2b2b 0xf4f4f4
    HEADER 0x333333 0xe9e9e9
    LINE 0x1e1e1e 0xd2d2d2
    PANEL 0x3d3d3d 0xffffff
    EDGE 0x4a4a4a 0xd4d4d4
    BOX 0x2d2d2d 0xf0f0f0
    OUTLINE 0x3d3d3d 0xc8c8c8
    BUTTON 0x545454 0xbdbdbd
    FIELD 0x1d1d1d 0xe2e2e2
    LIGHT 0x71a8ff 0x3d78d8
    TEXT 0xe6e6e6 0x1f1f1f
    ITEM 0xcccccc 0x333333
    SOFT 0xa6a6a6 0x5f5f5f
    DIM 0x808080 0x8c8c8c
    FOLDER 0xccad63 0xd0a13a
    // Titles, a shine under the mouse, large file shapes, and the paper of the terminal.
    STRONG 0xffffff 0x141414
    SHINE 0xffffff 0x000000
    PAGE 0xcccccc 0xa8a8a8
    PAPER 0x1d1d1d 0xffffff
    HOT 0x4f7dc4 0x3c66a5
    GRIP 0x6a6a6a 0x8f8f8f
    ARROW 0xb4b4b4 0x606060
    GAP 0x0a0a0a 0xdadada
    RIDGE 0x464646 0xffffff
    TABS 0x181818 0xdcdcdc
    TAB 0x242424 0xe6e6e6
    STAR 0xe6c24a 0xc99a06
    GIT_CHANGED 0xe2a75c 0xa8620c
    GIT_ADDED 0x7fc472 0x2e7d32
    GIT_NEW 0x6cb6a5 0x00796b
    GIT_BAD 0xe86a62 0xc62828
}
pub const SELECT: u32 = 0x4772b3;
/// White in both themes, for things on the selection colour.
pub const WHITE: u32 = 0xffffff;

/// The colours of the style sheet, in the dark and in the light theme.
const STYLE: [(&str, &str, &str); 31] = [
    ("bg", "#303030", "#f0f0f0"), ("fg", "#e6e6e6", "#1f1f1f"), ("edge", "#4a4a4a", "#cdcdcd"), ("line", "#3d3d3d", "#c4c4c4"),
    ("card", "#3d3d3d", "#ffffff"), ("button", "#545454", "#e3e3e3"), ("button_hot", "#616161", "#d6d6d6"),
    ("field", "#1d1d1d", "#ffffff"), ("field_on", "#181818", "#ffffff"), ("menu", "#181818", "#fdfdfd"), ("menu_text", "#dddddd", "#222222"),
    ("menu_line", "#2c2c2c", "#d6d6d6"), ("soft", "#a6a6a6", "#5f5f5f"), ("dim", "#808080", "#7a7a7a"), ("accent", "#4772b3", "#4772b3"),
    ("accent_hot", "#5283c9", "#3c66a5"), ("ring", "#71a8ff", "#3d78d8"), ("ink", "#ffffff", "#000000"), ("tool", "#c8c8c8", "#444444"),
    ("off", "#5e5e5e", "#b4b4b4"), ("small", "#9a9a9a", "#707070"), ("chosen", "#9cc3ff", "#2a5caa"), ("chosen_hot", "#c3dbff", "#1d4a90"),
    ("track", "#1f1f1f", "#dadada"), ("row_hot", "#333333", "#ececec"), ("table_hot", "#2a2a2a", "#f0f0f0"), ("head", "#333333", "#e9e9e9"),
    ("gap", "#0d0d0d", "#d0d0d0"), ("item", "#cccccc", "#2a2a2a"), ("bad", "#ff8a80", "#b3261e"), ("slider", "#545454", "#b4b4b4"),
];

static BRIGHT: AtomicBool = AtomicBool::new(false);

/// Whether the light theme is on.
pub fn bright() -> bool {
    BRIGHT.load(Relaxed)
}

/// The colour to draw with.
pub fn real(rgb: u32) -> u32 {
    match COLORS.get(rgb.wrapping_sub(NAMED) as usize) {
        Some((_, light)) if bright() => *light,
        Some((dark, _)) => *dark,
        None => rgb,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect { pub x: f64, pub y: f64, pub w: f64, pub h: f64 }

pub fn rect(x: f64, y: f64, w: f64, h: f64) -> Rect {
    Rect { x, y, w, h }
}

impl Rect {
    pub fn has(&self, (x, y): (f64, f64)) -> bool {
        x >= self.x && x < self.right() && y >= self.y && y < self.bottom()
    }
    pub fn right(&self) -> f64 { self.x + self.w }
    pub fn bottom(&self) -> f64 { self.y + self.h }
    pub fn mid(&self) -> (f64, f64) { (self.x + self.w / 2.0, self.y + self.h / 2.0) }
    pub fn shrink(&self, by: f64) -> Rect { rect(self.x + by, self.y + by, self.w - 2.0 * by, self.h - 2.0 * by) }
    pub fn meets(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
    /// The rectangle between two corners.
    pub fn span(a: (f64, f64), b: (f64, f64)) -> Rect {
        rect(a.0.min(b.0), a.1.min(b.1), (a.0 - b.0).abs(), (a.1 - b.1).abs())
    }
}

pub fn color(cr: &Context, rgb: u32, alpha: f64) {
    let rgb = real(rgb);
    let part = |shift: u32| f64::from((rgb >> shift) & 255) / 255.0;
    cr.set_source_rgba(part(16), part(8), part(0), alpha);
}

pub fn fill(cr: &Context, r: Rect, rgb: u32, alpha: f64) {
    color(cr, rgb, alpha);
    cr.rectangle(r.x, r.y, r.w, r.h);
    let _ = cr.fill();
}

pub fn round(cr: &Context, r: Rect, radius: f64) {
    let k = radius.min(r.w / 2.0).min(r.h / 2.0).max(0.0);
    cr.new_sub_path();
    cr.arc(r.right() - k, r.y + k, k, -PI / 2.0, 0.0);
    cr.arc(r.right() - k, r.bottom() - k, k, 0.0, PI / 2.0);
    cr.arc(r.x + k, r.bottom() - k, k, PI / 2.0, PI);
    cr.arc(r.x + k, r.y + k, k, PI, 1.5 * PI);
    cr.close_path();
}

/// A rounded box with an optional outline.
pub fn boxed(cr: &Context, r: Rect, (rgb, alpha): (u32, f64), outline: Option<u32>, radius: f64) {
    let r = if outline.is_some() { r.shrink(0.5) } else { r };
    round(cr, r, radius);
    color(cr, rgb, alpha);
    if let Some(line) = outline {
        let _ = cr.fill_preserve();
        color(cr, line, 1.0);
        cr.set_line_width(1.0);
        let _ = cr.stroke();
    } else {
        let _ = cr.fill();
    }
}

pub fn chevron(cr: &Context, x: f64, y: f64, down: bool, rgb: u32, size: f64) {
    color(cr, rgb, 1.0);
    cr.set_line_width(1.2);
    let half = size / 2.0;
    if down {
        cr.move_to(x - size, y - half);
        cr.line_to(x, y + half);
        cr.line_to(x + size, y - half);
    } else {
        cr.move_to(x - half, y - size);
        cr.line_to(x + half, y);
        cr.line_to(x - half, y + size);
    }
    let _ = cr.stroke();
}

// --- Text -----------------------------------------------------------------

#[derive(Clone, Copy, PartialEq)]
pub enum Al { L, C, R }

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Font(pub i32, pub bool);
pub const SMALL: Font = Font(11, false);
pub const NORMAL: Font = Font(12, false);
pub const BOLD: Font = Font(12, true);
pub const TITLE: Font = Font(13, true);

thread_local! {
    static LAYOUT: pango::Layout = {
        use gtk::prelude::*;
        pango::Layout::new(&pangocairo::FontMap::default().create_context())
    };
    static FONTS: RefCell<HashMap<Font, pango::FontDescription>> = RefCell::default();
    static ICONS: RefCell<HashMap<(&'static str, i32), ImageSurface>> = RefCell::default();
    pub static SCALE: Cell<i32> = const { Cell::new(1) };
}

fn with_layout<T>(text: &str, font: Font, action: impl FnOnce(&pango::Layout) -> T) -> T {
    LAYOUT.with(|layout| {
        FONTS.with_borrow_mut(|fonts| {
            layout.set_font_description(Some(fonts.entry(font).or_insert_with(|| {
                let mut d = pango::FontDescription::new();
                d.set_family("Inter, sans-serif");
                d.set_absolute_size(f64::from(font.0 * pango::SCALE));
                d.set_weight(if font.1 { pango::Weight::Bold } else { pango::Weight::Normal });
                d
            })));
        });
        layout.set_width(-1);
        layout.set_single_paragraph_mode(true);
        layout.set_text(text);
        action(layout)
    })
}

pub fn width(text: &str, font: Font) -> f64 {
    with_layout(text, font, |l| f64::from(l.size().0) / f64::from(pango::SCALE))
}

/// Draws one line in a box, centred vertically and shortened in the middle to fit.
pub fn text(cr: &Context, text: &str, r: Rect, font: Font, rgb: u32, align: Al) {
    if r.w <= 4.0 || text.is_empty() {
        return;
    }
    with_layout(text, font, |l| {
        pangocairo::functions::update_layout(cr, l);
        let (mut w, h) = l.size();
        let room = (r.w * f64::from(pango::SCALE)) as i32;
        if w > room {
            l.set_ellipsize(pango::EllipsizeMode::Middle);
            l.set_width(room);
            w = l.size().0;
        }
        let spare = r.w - f64::from(w) / f64::from(pango::SCALE);
        let x = r.x + match align { Al::L => 0.0, Al::C => spare / 2.0, Al::R => spare };
        color(cr, rgb, 1.0);
        cr.move_to(x, r.y + (r.h - f64::from(h) / f64::from(pango::SCALE)) / 2.0);
        pangocairo::functions::show_layout(cr, l);
    });
}

// --- Icons ----------------------------------------------------------------

macro_rules! icons {
    ($($name:literal)*) => {
        fn svg(name: &str) -> Option<(&'static str, &'static [u8])> {
            match name {
                $($name => Some(($name, include_bytes!(concat!("../assets/icons/", $name, ".svg")).as_slice())),)*
                _ => None,
            }
        }
    };
}
icons! {
    "sortalpha" "sortbyext" "sorttime" "sortsize"
    "back" "forward" "file_parent" "file_refresh" "newfolder" "viewzoom" "longdisplay" "shortdisplay" 
   "imgdisplay" "filter_filled" "filter" "info" "collapsemenu" "split_vertical" "add" "x" "home" "desktop" 
   "documents" "import" "file_movie" "file_image" "file_sound" "trash" "disk_drive" "external_drive" 
   "network_drive" "file_folder" "folder_redirect" "file_blend" "file_backup" "file_script" "file_font" 
   "file_text" "file_volume" "file_3d" "file_archive" "file_blank" "file_large" "file_folder_large" "scene" 
   "preview_loading" "file_alias" "panel_close" "error" "tria_up_bar" "tria_up" "tria_down" "remove" "solo_on" 
   "linked" "unlinked" "copydown" "pastedown" "duplicate" "greasepencil" "package" "window" "play" "copy_id" 
   "loop_back" "loop_forwards" "console" "question" "preferences" "restrict_select_off" "fullscreen_enter" 
   "menu_panel" "options" "area_swap"
    // The top bar has its own icons: lines of one width, centred on 16 pixels.
    "bar_back" "bar_forward" "bar_up" "bar_refresh" "bar_newfolder" "bar_search" "bar_list" "bar_columns" "bar_grid" "bar_filter" "bar_split" "bar_details" "bar_menu" "bar_home"
}

pub fn known(name: &str) -> bool {
    svg(name).is_some()
}

/// The shape of an icon, `side` device pixels wide.
fn shape(name: &'static str, data: &[u8], side: i32) -> Option<ImageSurface> {
    use resvg::{tiny_skia, usvg};
    let tree = usvg::Tree::from_data(data, &usvg::Options::default()).ok()?;
    let mut pix = tiny_skia::Pixmap::new(side as u32, side as u32)?;
    // Blender's icons fill the width and start at the top, whatever their height.
    let k = side as f32 / tree.size().width();
    resvg::render(&tree, tiny_skia::Transform::from_scale(k, k), &mut pix.as_mut());
    let mut out = ImageSurface::create(Format::A8, side, side).ok()?;
    let stride = out.stride() as usize;
    {
        let mut to = out.data().ok()?;
        for (i, p) in pix.pixels().iter().enumerate() {
            to[i / side as usize * stride + i % side as usize] = p.alpha();
        }
    }
    let _ = name;
    Some(out)
}

/// Draws a tinted icon that is sharp on high-resolution screens.
pub fn icon(cr: &Context, x: f64, y: f64, name: &str, rgb: u32, size: f64, alpha: f64) {
    let Some((name, data)) = svg(name) else {
        debug_assert!(false, "no icon called {name}");
        return;
    };
    let scale = SCALE.get();
    let side = (size * f64::from(scale)).round().max(1.0) as i32;
    ICONS.with_borrow_mut(|icons| {
        if !icons.contains_key(&(name, side)) {
            let Some(made) = shape(name, data, side) else { return };
            icons.insert((name, side), made);
        }
        let _ = cr.save();
        // Whole pixels keep small icons crisp.
        cr.translate(x.round(), y.round());
        cr.scale(size / f64::from(side), size / f64::from(side));
        color(cr, rgb, alpha);
        let _ = cr.mask_surface(&icons[&(name, side)], 0.0, 0.0);
        let _ = cr.restore();
    });
}

/// An icon as a widget, for buttons and menus.
pub fn image(name: &str, rgb: u32, size: i32) -> gtk::Image {
    let scale = SCALE.get();
    let Ok(surface) = ImageSurface::create(Format::ARgb32, size * scale, size * scale) else {
        return gtk::Image::new();
    };
    surface.set_device_scale(f64::from(scale), f64::from(scale));
    if let Ok(cr) = Context::new(&surface) {
        icon(&cr, 0.0, 0.0, name, rgb, f64::from(size), 1.0);
    }
    gtk::Image::from_surface(Some(&surface))
}

/// An icon for places that only take plain pixels.
pub fn pixbuf(name: &str, rgb: u32, size: i32) -> Option<gtk::gdk_pixbuf::Pixbuf> {
    let surface = ImageSurface::create(Format::ARgb32, size, size).ok()?;
    icon(&Context::new(&surface).ok()?, 0.0, 0.0, name, rgb, f64::from(size), 1.0);
    gtk::gdk::pixbuf_get_from_surface(&surface, 0, 0, size, size)
}

/// How full a drive is. It turns red when nearly full.
pub fn usage(cr: &Context, r: Rect, share: f64, on: bool) {
    boxed(cr, r, (if on { 0x1d1d1d } else { FIELD }, 1.0), None, 2.0);
    let rgb = if share > 0.92 { 0xc8504a } else if on { WHITE } else { SELECT };
    boxed(cr, Rect { w: (r.w * share.min(1.0)).max(4.0), ..r }, (rgb, 1.0), None, 2.0);
}

// --- Start-up -------------------------------------------------------------

pub const CSS: &str = include_str!("style.css");

/// The folder with the font: installed, or in the source code while developing.
fn font_file() -> Option<std::path::PathBuf> {
    let installed = std::path::PathBuf::from("/usr/share/voxel/Inter.ttf");
    // Next to the program: usr/bin/voxel and usr/share/voxel, or target/release/voxel and assets.
    let near = std::env::current_exe().ok().into_iter()
        .flat_map(|exe| [(2, "share/voxel/Inter.ttf"), (3, "assets/Inter.ttf"), (4, "assets/Inter.ttf")]
            .map(|(up, file)| exe.ancestors().nth(up).map(|p| p.join(file)))).flatten();
    std::iter::once(installed).chain(near).find(|p| p.exists())
}

pub fn load() {
    if let Some(path) = font_file().and_then(|p| std::ffi::CString::new(p.to_str()?).ok()) {
        type Add = unsafe extern "C" fn(*mut std::ffi::c_void, *const std::ffi::c_char) -> i32;
        // SAFETY: GTK already uses fontconfig. A null configuration means the current one.
        unsafe {
            if let Ok(lib) = libloading::Library::new("libfontconfig.so.1") {
                if let Ok(add) = lib.get::<Add>(b"FcConfigAppFontAddFile\0") {
                    add(std::ptr::null_mut(), path.as_ptr());
                }
                std::mem::forget(lib);
            }
        }
    }
    if let Some(screen) = gtk::gdk::Screen::default() {
        STYLES.with(|css| gtk::StyleContext::add_provider_for_screen(&screen, css, gtk::STYLE_PROVIDER_PRIORITY_APPLICATION + 1));
    }
    dress(bright());
}

thread_local! {
    static STYLES: gtk::CssProvider = gtk::CssProvider::new();
    /// The settings of the desktop, once somebody wants the same theme as there.
    static DESKTOP: RefCell<Option<gtk::gio::Settings>> = const { RefCell::new(None) };
}

fn dress(light: bool) {
    use gtk::prelude::*;
    BRIGHT.store(light, Relaxed);
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_theme_name(Some("Adwaita")); // The style sheet expects this one.
        settings.set_gtk_application_prefer_dark_theme(!light);
    }
    let mut css = String::with_capacity(CSS.len() + 2000);
    for (name, dark, bright) in STYLE { css.push_str(&format!("@define-color {name} {};\n", if light { bright } else { dark })) }
    css.push_str(CSS);
    if let Err(err) = STYLES.with(|s| s.load_from_data(css.as_bytes())) {
        glib::g_warning!("voxel", "style: {err}");
    }
}

/// Whether the desktop itself is light. `changed` runs when that changes.
fn desktop_light(changed: fn()) -> bool {
    use gtk::prelude::*;
    let settings = DESKTOP.with_borrow_mut(|s| {
        if s.is_none() {
            // Asking for settings that do not exist would end the program.
            let there = gtk::gio::SettingsSchemaSource::default().and_then(|s| s.lookup("org.gnome.desktop.interface", true)).is_some_and(|s| s.has_key("color-scheme"));
            if there {
                let new = gtk::gio::Settings::new("org.gnome.desktop.interface");
                new.connect_changed(Some("color-scheme"), move |_, _| changed());
                *s = Some(new);
            }
        }
        s.clone()
    });
    settings.is_some_and(|s| s.string("color-scheme") != "prefer-dark")
}

/// Whether "dark", "light" or "system" means the light theme now.
pub fn wants_light(theme: &str, changed: fn()) -> bool {
    match theme { "light" => true, "system" => desktop_light(changed), _ => false }
}

/// Sets the theme before the first window opens.
pub fn start_with(light: bool) {
    BRIGHT.store(light, Relaxed);
}

/// Changes the theme. False if it is that one already.
pub fn set(light: bool) -> bool {
    if light == bright() { return false }
    dress(light);
    true
}
