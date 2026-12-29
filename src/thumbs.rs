// SPDX-License-Identifier: GPL-3.0-or-later
//! Background previews for images, movies, album art, fonts, SVG, PDF and .blend files.
use crate::model::Entry;
use crate::theme;
use gtk::cairo::{Context, Format, ImageSurface};
use gtk::gdk_pixbuf::{self, Pixbuf};
use gtk::glib;
use gtk::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Condvar, Mutex};

pub const SIDE: i32 = 256;
const KEEP: usize = 600;

type Key = (PathBuf, &'static str, i64);

/// A finished picture in cairo's own format, which can cross threads.
pub struct Pixels { w: i32, h: i32, data: Vec<u8> }

#[derive(Clone)]
pub enum Thumb { None, Loading, Image(ImageSurface) }

#[derive(Default)]
struct Store {
    done: HashMap<Key, Option<ImageSurface>>,
    order: VecDeque<Key>,
    pending: HashSet<Key>,
    queue: Option<Arc<(Mutex<Vec<Key>>, Condvar)>>,
}

thread_local! {
    static STORE: RefCell<Store> = RefCell::default();
}

fn command(tool: &str) -> Command {
    let mut c = Command::new("timeout");
    c.args(["-k", "1", "10", tool]).stdin(Stdio::null()).stderr(Stdio::null());
    c
}

fn from_pixbuf(pix: &Pixbuf) -> Option<Pixels> {
    let (w, h, n) = (pix.width(), pix.height(), pix.n_channels() as usize);
    let bytes = pix.read_pixel_bytes();
    let mut data = vec![0; (w * h * 4) as usize];
    for (y, line) in data.chunks_exact_mut(w as usize * 4).enumerate() {
        let from = bytes.get(y * pix.rowstride() as usize..)?;
        for (to, p) in line.chunks_exact_mut(4).zip(from.chunks(n)) {
            let a = if n == 4 { u32::from(*p.get(3)?) } else { 255 };
            let mul = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
            to.copy_from_slice(&[mul(p[2]), mul(p[1]), mul(p[0]), a as u8]);
        }
    }
    Some(Pixels { w, h, data })
}

fn decode(data: &[u8]) -> Option<Pixels> {
    let loader = gdk_pixbuf::PixbufLoader::new();
    let fed = loader.write(data);
    let closed = loader.close();
    fed.ok()?;
    closed.ok()?;
    from_pixbuf(&loader.pixbuf()?)
}

/// The longer side of a picture in its file, in pixels.
pub fn long_side(path: &Path) -> Option<f64> {
    Pixbuf::file_info(path).map(|(_, w, h)| f64::from(w.max(h)))
}

fn image(path: &Path, side: i32) -> Option<Pixels> {
    let known = Pixbuf::file_info(path);
    let small = known.as_ref().is_some_and(|(_, w, h)| *w <= side && *h <= side);
    let pix = match known {
        Some(_) if small => Pixbuf::from_file(path),
        Some(_) => Pixbuf::from_file_at_scale(path, side, side, true),
        None => return movie(path, side, "0"), // Formats that only ffmpeg reads, such as AVIF.
    };
    let pix = pix.ok()?;
    from_pixbuf(&pix.apply_embedded_orientation().unwrap_or(pix))
}

fn movie(path: &Path, side: i32, start: &str) -> Option<Pixels> {
    let mut input = std::ffi::OsString::from("file:");
    input.push(path);
    let out = command("ffmpeg").args(["-v", "error", "-nostdin", "-threads", "1", "-ss", start, "-i"]).arg(input)
        .args(["-an", "-frames:v", "1", "-vf", &format!("scale='min({side},iw)':-2"),
               "-f", "image2pipe", "-c:v", "png", "-"]).output().ok()?;
    if out.stdout.is_empty() { None } else { decode(&out.stdout) }
}

pub fn pdf(path: &Path, side: i32) -> Option<Pixels> {
    let out = command("pdftoppm").args(["-png", "-f", "1", "-l", "1", "-scale-to", &side.to_string()])
        .arg(path).output().ok()?;
    if out.stdout.is_empty() { None } else { decode(&out.stdout) }
}

fn font(path: &Path, side: i32) -> Option<Pixels> {
    struct Pen<'a>(&'a Context, f64, f64, (f64, f64));
    impl Pen<'_> {
        fn at(&self, x: f32, y: f32) -> (f64, f64) { (self.1 + f64::from(x) * self.2, -f64::from(y) * self.2) }
    }
    impl ttf_parser::OutlineBuilder for Pen<'_> {
        fn move_to(&mut self, x: f32, y: f32) { self.3 = self.at(x, y); self.0.move_to(self.3.0, self.3.1); }
        fn line_to(&mut self, x: f32, y: f32) { self.3 = self.at(x, y); self.0.line_to(self.3.0, self.3.1); }
        fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
            let (from, c, to) = (self.3, self.at(x1, y1), self.at(x, y));
            let mix = |a: f64, b: f64| a + (b - a) * 2.0 / 3.0;
            self.0.curve_to(mix(from.0, c.0), mix(from.1, c.1), mix(to.0, c.0), mix(to.1, c.1), to.0, to.1);
            self.3 = to;
        }
        fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
            let (a, b, to) = (self.at(x1, y1), self.at(x2, y2), self.at(x, y));
            self.0.curve_to(a.0, a.1, b.0, b.1, to.0, to.1);
            self.3 = to;
        }
        fn close(&mut self) { self.0.close_path(); }
    }
    let data = std::fs::read(path).ok()?;
    let face = ttf_parser::Face::parse(&data, 0).ok()?;
    let mut surface = ImageSurface::create(Format::ARgb32, side, side).ok()?;
    {
        let cr = Context::new(&surface).ok()?;
        let k = f64::from(side) * 0.5 / f64::from(face.units_per_em());
        let mut x = 0.0;
        cr.translate(0.0, f64::from(side) / 2.0);
        for c in "Aa".chars() {
            let glyph = face.glyph_index(c)?;
            face.outline_glyph(glyph, &mut Pen(&cr, x, k, (0.0, 0.0)));
            x += f64::from(face.glyph_hor_advance(glyph)?) * k;
        }
        let path = cr.copy_path().ok()?;
        let (x1, y1, x2, y2) = cr.path_extents().ok()?;
        cr.new_path();
        cr.translate((f64::from(side) - x1 - x2) / 2.0, -(y1 + y2) / 2.0);
        cr.append_path(&path);
        theme::color(&cr, theme::TEXT, 1.0);
        cr.fill().ok()?;
    }
    let data = surface.data().ok()?.to_vec();
    Some(Pixels { w: side, h: side, data })
}

/// The preview stored in the TEST block near the start of a .blend file.
fn blend(path: &Path) -> Option<Pixels> {
    const LIMIT: usize = 6 << 20;
    let mut data = Vec::new();
    std::fs::File::open(path).ok()?.take(LIMIT as u64).read_to_end(&mut data).ok()?;
    if data.starts_with(&[0x1f, 0x8b]) || data.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]) {
        data = crate::archives::unpacked_start(path, LIMIT).ok()?;
    }
    if !data.starts_with(b"BLENDER") {
        return None;
    }
    let number = |at: usize, big: bool| -> Option<usize> {
        let raw: [u8; 4] = data.get(at..at + 4)?.try_into().ok()?;
        Some(if big { u32::from_be_bytes(raw) } else { u32::from_le_bytes(raw) } as usize)
    };
    // (start of the blocks, size of a block heading, where its length is, big endian)
    let (mut at, head, length, big) = match data[7] {
        b'_' => (12, 20, 4, data[8] == b'V'),
        b'-' => (12, 24, 4, data[8] == b'V'),
        // Blender 5: "BLENDER17-01v0500", with 64-bit block lengths.
        _ => (std::str::from_utf8(&data[7..9]).ok()?.parse().ok()?, 32, 16, false),
    };
    for _ in 0..8 {
        let code = data.get(at..at + 4)?;
        let size = number(at + length, big)?;
        if code == b"TEST" {
            let (w, h) = (number(at + head, big)?, number(at + head + 4, big)?);
            if !(1..=1024).contains(&w) || !(1..=1024).contains(&h) {
                return None;
            }
            let from = data.get(at + head + 8..at + head + 8 + w * h * 4)?;
            let mut out = Vec::with_capacity(from.len());
            for line in from.chunks_exact(w * 4).rev() {
                for p in line.chunks_exact(4) {
                    let mul = |c: u8| (u32::from(c) * u32::from(p[3]) / 255) as u8;
                    out.extend_from_slice(&[mul(p[2]), mul(p[1]), mul(p[0]), p[3]]);
                }
            }
            return Some(Pixels { w: w as i32, h: h as i32, data: out });
        }
        if code != b"REND" && code != b"GLOB" {
            return None;
        }
        at += head + size;
    }
    None
}

/// Reuses a thumbnail that the desktop already made.
fn cached(path: &Path, mtime: i64) -> Option<Pixels> {
    let uri = glib::filename_to_uri(path, None).ok()?;
    let mut name = glib::Checksum::new(glib::ChecksumType::Md5)?;
    name.update(uri.as_bytes());
    let name = name.string()?;
    for size in ["large", "x-large", "normal"] {
        let file = glib::user_cache_dir().join(format!("thumbnails/{size}/{name}.png"));
        if let Some(pix) = file.exists().then(|| Pixbuf::from_file(&file).ok()).flatten() {
            let stamp = pix.option("tEXt::Thumb::MTime");
            if stamp.is_some_and(|s| s.split('.').next() == Some(&mtime.to_string())) {
                return from_pixbuf(&pix);
            }
        }
    }
    None
}

pub fn make(path: &Path, kind: &str, mtime: i64, side: i32) -> Option<Pixels> {
    if side <= SIDE {
        if let Some(ready) = cached(path, mtime) {
            return Some(ready);
        }
    }
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    match kind {
        "image" => image(path, side),
        "movie" if ext == "gif" => image(path, side),
        "movie" => movie(path, side, "1").or_else(|| movie(path, side, "0")),
        "sound" => movie(path, side, "0"),
        "font" => font(path, side),
        "blend" | "backup" => blend(path),
        _ if ext == "svg" => from_pixbuf(&Pixbuf::from_file_at_scale(path, side, side, true).ok()?),
        _ if ext == "pdf" => pdf(path, side),
        _ => None,
    }
}

pub fn surface(p: Pixels) -> Option<ImageSurface> {
    ImageSurface::create_for_data(p.data, Format::ARgb32, p.w, p.h, p.w * 4).ok()
}

pub fn has_preview(entry: &Entry) -> bool {
    match entry.kind {
        "image" | "movie" | "sound" | "font" | "blend" | "backup" => true,
        "object" => ["svg", "pdf"].contains(&entry.ext().to_lowercase().as_str()),
        _ => false,
    }
}

/// The preview, or `Loading` while it is made. The views are redrawn when it is ready.
pub fn get(entry: &Entry) -> Thumb {
    if !has_preview(entry) {
        return Thumb::None;
    }
    let key = (entry.path.clone(), entry.kind, entry.mtime);
    STORE.with_borrow_mut(|s| {
        if let Some(done) = s.done.get(&key) {
            return done.clone().map_or(Thumb::None, Thumb::Image);
        }
        if s.pending.insert(key.clone()) {
            let queue = s.queue.get_or_insert_with(start).clone();
            if let Ok(mut todo) = queue.0.lock() {
                todo.push(key);
            }
            queue.1.notify_one();
        }
        Thumb::Loading
    })
}

fn start() -> Arc<(Mutex<Vec<Key>>, Condvar)> {
    let queue: Arc<(Mutex<Vec<Key>>, Condvar)> = Arc::default();
    for _ in 0..3 {
        let queue = queue.clone();
        std::thread::spawn(move || loop {
            let key = {
                let Ok(mut todo) = queue.0.lock() else { return };
                loop {
                    // The newest request is the one on the screen.
                    if let Some(key) = todo.pop() {
                        break key;
                    }
                    todo = match queue.1.wait(todo) { Ok(todo) => todo, Err(_) => return };
                }
            };
            // A damaged file must only cost its own preview.
            let made = std::panic::catch_unwind(|| make(&key.0, key.1, key.2, SIDE)).ok().flatten();
            crate::post(move || store(key, made));
        });
    }
    queue
}

fn store(key: Key, made: Option<Pixels>) {
    STORE.with_borrow_mut(|s| {
        s.pending.remove(&key);
        s.done.insert(key.clone(), made.and_then(surface));
        s.order.push_back(key);
        if s.order.len() > KEEP {
            if let Some(old) = s.order.pop_front() {
                s.done.remove(&old);
            }
        }
    });
    crate::window::redraw();
}

/// Forgets the previews that show the colours of the theme.
pub fn repaint() {
    STORE.with_borrow_mut(|s| {
        s.done.retain(|k, _| k.1 != "font");
        s.order.retain(|k| k.1 != "font");
    });
}

/// Forgets queued work, for example when leaving a folder.
pub fn cancel() {
    STORE.with_borrow_mut(|s| {
        if let Some(Ok(mut todo)) = s.queue.as_ref().map(|q| q.0.lock()) {
            for key in todo.drain(..) {
                s.pending.remove(&key);
            }
        }
    });
}
