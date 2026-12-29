// SPDX-License-Identifier: GPL-3.0-or-later
//! Turns, resizes and converts pictures. The old version of a changed picture goes to the trash.
use crate::jobs::{Fail, Job, Res, Step, Work};
use crate::ops::{base, exists, free_name, move_free, parent, problem, split_name};
use gtk::gdk_pixbuf::prelude::*;
use gtk::gdk_pixbuf::{Colorspace, InterpType, Pixbuf, PixbufAnimation, PixbufRotation};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering::Relaxed;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Turn { Left, Right, Over, Mirror, Upside }

/// (ending, name for the library, shown name)
const FORMATS: [(&str, &str, &str); 7] = [("jpg", "jpeg", "JPEG"), ("png", "png", "PNG"), ("webp", "webp", "WebP"), ("avif", "avif", "AVIF"),
    ("jxl", "jxl", "JPEG XL"), ("tiff", "tiff", "TIFF"), ("bmp", "bmp", "BMP")];

/// The formats that this computer can write, as (ending, shown name).
pub fn formats() -> Vec<(&'static str, &'static str)> {
    // Some builds of the library list formats that they cannot write, so each one has to prove itself.
    let Some(tiny) = Pixbuf::new(Colorspace::Rgb, false, 8, 16, 16) else { return vec![] };
    tiny.fill(0xffff_ffff);
    FORMATS.iter().filter(|f| tiny.save_to_bufferv(f.1, &[]).is_ok_and(|d| !d.is_empty())).map(|f| (f.0, f.2)).collect()
}

fn format_of(path: &Path) -> Option<&'static str> {
    let ext = path.extension()?.to_string_lossy().to_lowercase();
    let ext = match ext.as_str() { "jpeg" | "jpe" => "jpg", "tif" => "tiff", other => other };
    FORMATS.iter().find(|f| f.0 == ext).map(|f| f.1)
}

/// The place of the orientation in the data of a JPEG file, and whether its numbers start with the high byte.
/// `Err(true)` means that there is a block of camera data without it, and `Err(false)` that there is none.
fn orientation(data: &[u8]) -> Result<(usize, bool), bool> {
    let mut at = 2;
    while data.len() > at + 4 && data[at] == 0xff && data[at + 1] != 0xda {
        let size = usize::from(data[at + 2]) << 8 | usize::from(data[at + 3]);
        if data[at + 1] == 0xe1 && data.get(at + 4..at + 10) == Some(b"Exif\0\0") {
            let start = at + 10;
            let find = || -> Option<(usize, bool)> {
                let tiff = data.get(start..(at + 2 + size).min(data.len()))?;
                let big = match tiff.get(..2)? { b"MM" => true, b"II" => false, _ => return None };
                let short = |i: usize| tiff.get(i..i + 2).map(|b| if big { u16::from_be_bytes([b[0], b[1]]) } else { u16::from_le_bytes([b[0], b[1]]) });
                let long = |i: usize| tiff.get(i..i + 4).map(|b| { let b = [b[0], b[1], b[2], b[3]]; if big { u32::from_be_bytes(b) } else { u32::from_le_bytes(b) } });
                let table = long(4)? as usize;
                for i in 0..usize::from(short(table)?) {
                    let entry = table + 2 + i * 12;
                    if short(entry)? == 0x112 && short(entry + 2)? == 3 { return Some((start + entry + 8, big)) }
                }
                None
            };
            return find().ok_or(true);
        }
        at += 2 + size;
    }
    Err(false)
}

/// The orientation number after another turn. The numbers stand for "mirror, then turn right a few times".
fn turned(old: u16, turn: Turn) -> u16 {
    const ALL: [[u16; 4]; 2] = [[1, 6, 3, 8], [2, 7, 4, 5]];
    let (mut mirror, mut quarter) = (0, 0);
    for (m, line) in ALL.iter().enumerate() {
        if let Some(q) = line.iter().position(|n| *n == old) { (mirror, quarter) = (m, q) }
    }
    match turn {
        Turn::Right => quarter += 1,
        Turn::Over => quarter += 2,
        Turn::Left => quarter += 3,
        Turn::Mirror => (mirror, quarter) = (1 - mirror, 4 - quarter),
        Turn::Upside => (mirror, quarter) = (1 - mirror, 6 - quarter),
    }
    ALL[mirror][quarter % 4]
}

/// Turns a JPEG picture by changing its orientation mark. The picture itself stays exactly the same.
fn turn_mark(mut data: Vec<u8>, turn: Turn) -> Option<Vec<u8>> {
    if !data.starts_with(&[0xff, 0xd8, 0xff]) { return None }
    match orientation(&data) {
        Ok((at, big)) => {
            let old = if big { u16::from_be_bytes([data[at], data[at + 1]]) } else { u16::from_le_bytes([data[at], data[at + 1]]) };
            let new = turned(old, turn);
            data[at..at + 2].copy_from_slice(&if big { new.to_be_bytes() } else { new.to_le_bytes() });
        }
        Err(true) => return None,
        Err(false) => {
            let mut block = b"\xff\xe1\x00\x22Exif\0\0MM\0\x2a\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01".to_vec();
            block.extend([0, turned(1, turn) as u8, 0, 0, 0, 0, 0, 0]);
            // The first block of most files has to stay the first.
            let at = if data[3] == 0xe0 { 4 + (usize::from(data[4]) << 8 | usize::from(data[5])) } else { 2 };
            if at > data.len() { return None }
            data.splice(at..at, block);
        }
    }
    Some(data)
}

/// Takes the camera data of a JPEG file along to a new version of it, which stands upright already.
fn with_camera_data(old: &[u8], mut new: Vec<u8>) -> Vec<u8> {
    let mut at = 2;
    while old.starts_with(&[0xff, 0xd8]) && old.len() > at + 10 && old[at] == 0xff && old[at + 1] != 0xda {
        let end = at + 2 + (usize::from(old[at + 2]) << 8 | usize::from(old[at + 3]));
        if old[at + 1] == 0xe1 && &old[at + 4..at + 10] == b"Exif\0\0" && end <= old.len() {
            let mut block = old[at..end].to_vec();
            if let Ok((mark, big)) = orientation(old) {
                block[mark - at..mark - at + 2].copy_from_slice(if big { &[0, 1] } else { &[1, 0] });
            }
            let to = if new[3] == 0xe0 { 4 + (usize::from(new[4]) << 8 | usize::from(new[5])) } else { 2 };
            if to <= new.len() { new.splice(to..to, block); }
            break;
        }
        at = end;
    }
    new
}

fn open(path: &Path) -> io::Result<Pixbuf> {
    let fail = |e: gtk::glib::Error| problem(e.message().to_string());
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("gif")) && PixbufAnimation::from_file(path).is_ok_and(|a| !a.is_static_image()) {
        return Err(problem("Moving pictures would stand still, so they are not changed"));
    }
    let pix = Pixbuf::from_file(path).map_err(fail)?;
    Ok(pix.apply_embedded_orientation().unwrap_or(pix))
}

fn encode(pix: &Pixbuf, format: &str) -> io::Result<Vec<u8>> {
    let mut flat = None;
    if pix.has_alpha() && matches!(format, "jpeg" | "bmp") {
        // These formats have no transparency, so white goes behind the picture.
        let (w, h) = (pix.width(), pix.height());
        let new = Pixbuf::new(Colorspace::Rgb, false, 8, w, h).ok_or_else(|| problem("Not enough memory"))?;
        new.fill(0xffff_ffff);
        pix.composite(&new, 0, 0, w, h, 0.0, 0.0, 1.0, 1.0, InterpType::Nearest, 255);
        flat = Some(new);
    }
    let how: &[(&str, &str)] = if matches!(format, "jpeg" | "webp" | "avif") { &[("quality", "92")] } else { &[] };
    flat.as_ref().unwrap_or(pix).save_to_bufferv(format, how).map_err(|e| problem(e.message().to_string()))
}

/// Writes a picture next to the old one, or in its place.
fn put(job: &mut Job, old: &Path, target: &Path, data: &[u8]) -> io::Result<()> {
    let info = fs::metadata(old)?;
    let temp = free_name(parent(target), format!(".picture-{}", std::process::id()).as_ref());
    let write = || -> io::Result<()> {
        let mut file = fs::OpenOptions::new().write(true).create_new(true).open(&temp)?;
        file.write_all(data)?;
        file.set_permissions(fs::Permissions::from_mode(info.permissions().mode() & 0o777))?;
        // Previews are kept by time, so a new version needs a later one.
        let later = info.modified()? + std::time::Duration::from_secs(1);
        file.set_modified(later.max(std::time::SystemTime::now()))
    };
    let mut trashed = None;
    let result = write().and_then(|()| {
        if exists(target) && target == old { trashed = Some(crate::trash::put(old)?) }
        move_free(&temp, target)
    });
    if let Err(err) = result {
        let _ = fs::remove_file(&temp);
        if let Some(item) = trashed { let _ = crate::trash::restore(&item); }
        return Err(err);
    }
    job.steps.extend(trashed.map(Step::Trash));
    job.steps.push(Step::Create(target.into()));
    job.made.push(target.into());
    Ok(())
}

fn each(paths: Vec<PathBuf>, action: impl Fn(&mut Job, &Path) -> io::Result<()> + Send + 'static) -> Work {
    Box::new(move |job| -> Res {
        job.total(paths.len() as u64);
        for path in &paths {
            job.check()?;
            job.now(path);
            let result = action(job, path).map_err(Fail::Io);
            job.note(path, result)?;
            job.progress.done.fetch_add(1, Relaxed);
        }
        Ok(())
    })
}

pub fn turn(paths: Vec<PathBuf>, turn: Turn) -> Work {
    each(paths, move |job, path| {
        let format = format_of(path).ok_or_else(|| problem("This format cannot be written. Convert the picture first."))?;
        let old = if format == "jpeg" { fs::read(path)? } else { vec![] };
        if let Some(data) = turn_mark(old.clone(), turn) { return put(job, path, path, &data) }
        let pix = open(path)?;
        let new = match turn {
            Turn::Left => pix.rotate_simple(PixbufRotation::Counterclockwise),
            Turn::Right => pix.rotate_simple(PixbufRotation::Clockwise),
            Turn::Over => pix.rotate_simple(PixbufRotation::Upsidedown),
            Turn::Mirror => pix.flip(true),
            Turn::Upside => pix.flip(false),
        }.ok_or_else(|| problem("Not enough memory"))?;
        let data = encode(&new, format)?;
        put(job, path, path, &if format == "jpeg" { with_camera_data(&old, data) } else { data })
    })
}

/// Makes pictures smaller, so that no side is longer than `side`, or gives them another format, or both.
pub fn change(paths: Vec<PathBuf>, side: Option<i32>, ending: Option<String>, replace: bool) -> Work {
    each(paths, move |job, path| {
        let ending = ending.clone().or_else(|| path.extension().map(|e| e.to_string_lossy().into_owned())).unwrap_or_default();
        let (stem, _) = split_name(&base(path));
        let wanted = parent(path).join(format!("x.{ending}"));
        let format = format_of(&wanted).ok_or_else(|| problem("This format cannot be written. Choose another one."))?;
        let mut pix = open(path)?;
        let long = pix.width().max(pix.height());
        let small = side.filter(|s| *s < long);
        if let Some(side) = small {
            let k = f64::from(side) / f64::from(long);
            let size = |v: i32| ((f64::from(v) * k).round() as i32).max(1);
            pix = pix.scale_simple(size(pix.width()), size(pix.height()), InterpType::Hyper).ok_or_else(|| problem("Not enough memory"))?;
        }
        if small.is_none() && format_of(path) == Some(format) { return Err(problem("It is not larger than that")) }
        let mut data = encode(&pix, format)?;
        if (format, format_of(path)) == ("jpeg", Some("jpeg")) { data = with_camera_data(&fs::read(path)?, data) }
        let mut name = stem;
        if !replace { if let Some(side) = small { name.push(format!("_{side}")) } }
        name.push(format!(".{ending}"));
        let target = parent(path).join(&name);
        if replace && target == path { return put(job, path, path, &data) }
        put(job, path, &free_name(parent(path), &name), &data)?;
        if replace {
            let item = crate::trash::put(path)?;
            job.steps.push(Step::Trash(item));
        }
        Ok(())
    })
}
