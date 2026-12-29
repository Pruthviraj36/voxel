// SPDX-License-Identifier: GPL-3.0-or-later
//! The file list: vertical list, horizontal list and thumbnails.
use crate::measure;
use crate::model::{commas, format_size, format_time, mode_text, names, Entries, Entry, LABELS};
use crate::faces;
use crate::theme::*;
use crate::thumbs::{self, Thumb};
use gtk::cairo::Context;
use gtk::glib::{self, clone, Propagation};
use gtk::prelude::*;
use gtk::{gdk, gdk::ModifierType as Mods};
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Mode { List, Columns, Thumbs }

impl Mode {
    pub fn parse(name: &str) -> Mode {
        match name { "columns" => Mode::Columns, "thumbs" => Mode::Thumbs, _ => Mode::List }
    }
}

pub enum Event {
    /// Opens the selection.
    Open,
    Selection,
    Sort(&'static str),
    Menu,
    Renamed(PathBuf, String),
    Size(i32),
    Middle(usize),
    /// Opens or closes a folder inside the list.
    Expand(PathBuf),
    /// Files were held over a folder for a while.
    Spring(PathBuf),
    Back,
    Forward,
    /// Text or a picture from another app, with a name for the new file.
    Content(&'static str, Vec<u8>, PathBuf),
    Dropped(Vec<PathBuf>, PathBuf, gdk::DragAction),
    Touched,
}

struct Press { at: (f64, f64), item: Option<usize>, on_name: bool, grab: bool, wait: bool, before: Option<Vec<bool>> }

struct Glide { from: f64, to: f64, start: i64, length: f64 }

/// Everything about the list except its widget, so that the geometry can be tested on its own.
pub struct List {
    pub entries: Entries,
    pub selected: Vec<bool>,
    pub active: Option<usize>,
    anchor: Option<usize>,
    hover: Option<usize>,
    pub mode: Mode,
    pub thumb: f64,
    pub line: f64,
    /// Keys of the shown columns, besides the name.
    pub show: Vec<String>,
    /// What to show as the size of folders: "", "items" or "size".
    pub folders: String,
    /// Where each group starts, and its heading.
    pub groups: Vec<(usize, String)>,
    /// Folders have an arrow that opens them inside the list.
    pub tree: bool,
    pub expanded: HashSet<PathBuf>,
    /// The label, or 0, and the star of items that have one.
    pub marks: Rc<HashMap<PathBuf, (u8, bool)>>,
    pub git: Option<Rc<crate::git::Status>>,
    pub spring: bool,
    pub date_title: &'static str,
    pub sort: String,
    pub invert: bool,
    pub single: bool,
    pub message: String,
    pub message_icon: &'static str,
    pub cut: HashSet<PathBuf>,
    pub special: HashMap<PathBuf, &'static str>,
    pub folder: PathBuf,
    pub can_drag: bool,
    pub offset: f64,
    pub w: f64,
    pub h: f64,
    press: Option<Press>,
    band: Option<(f64, f64)>,
    bar_drag: Option<((f64, f64), f64)>,
    near_bar: bool,
    drop_on: Option<Option<usize>>,
}

const PAD: f64 = 10.0;
/// The height of a heading above a group.
const HEADING: f64 = 30.0;

/// A group in the list: its first entry, their number, and the place of its heading.
#[derive(Clone, Copy)]
struct Block { start: usize, len: usize, y: f64 }

/// (sort key, title, width) of the columns that can follow the name.
pub const COLUMNS: [(&str, &str, f64); 8] = [("type", "Type", 86.0), ("owner", "Owner", 84.0), ("group", "Group", 84.0),
    ("mode", "Permissions", 92.0), ("created", "Date Created", 132.0), ("accessed", "Date Accessed", 132.0), ("time", "", 132.0), ("size", "Size", 76.0)];

impl Default for List {
    fn default() -> Self {
        List {
            entries: vec![], selected: vec![], active: None, anchor: None, hover: None, mode: Mode::List, thumb: 96.0,
            line: 20.0, show: vec!["time".into(), "size".into()], folders: String::new(), groups: vec![], tree: false,
            expanded: HashSet::new(), marks: Rc::default(), git: None, spring: true, date_title: "Date Modified", sort: "name".into(), invert: false,
            single: false, message: String::new(), message_icon: "file_folder_large", cut: HashSet::new(),
            special: HashMap::new(), folder: PathBuf::new(), can_drag: true, offset: 0.0, w: 600.0, h: 400.0,
            press: None, band: None, bar_drag: None, near_bar: false, drop_on: None,
        }
    }
}

impl List {
    fn top(&self) -> f64 {
        if self.mode == Mode::List { 24.0 } else { 0.0 }
    }

    /// Tile width and height, and the space beside and above it.
    fn tile(&self) -> (f64, f64, f64, f64) {
        match self.mode {
            Mode::List => (self.w - 17.0, self.line, 8.0, 1.0),
            Mode::Columns => (192.0, self.line, 8.0, 1.0),
            Mode::Thumbs => {
                let w = self.thumb + 12.0;
                let cols = ((self.w - 12.0) / (w + 12.0)).floor().max(1.0);
                // Share out the spare width, so that the right side has no gap.
                let spare = if self.entries.len() as f64 >= cols { ((self.w - 12.0 - cols * (w + 12.0)) / (2.0 * cols)).floor().max(0.0) } else { 0.0 };
                (w, w + 26.0, 6.0 + spare, 6.0)
            }
        }
    }

    /// Columns and rows. The horizontal list fills columns first.
    pub fn grid(&self) -> (usize, usize) {
        let (w, h, bx, by) = self.tile();
        let n = self.entries.len();
        match self.mode {
            Mode::List => (1, n),
            Mode::Columns => {
                let rows = (((self.h - 14.0) / (h + 2.0 * by)) as usize).max(1);
                (n.div_ceil(rows), rows)
            }
            Mode::Thumbs => {
                let cols = (((self.w - 12.0) / (w + 2.0 * bx)) as usize).max(1);
                (cols, n.div_ceil(cols))
            }
        }
    }

    /// The groups with their places. Without headings, everything is one group.
    fn blocks(&self) -> Vec<Block> {
        let n = self.entries.len();
        if self.groups.is_empty() || self.mode == Mode::Columns { return vec![Block { start: 0, len: n, y: 0.0 }] }
        let ((_, h, _, by), cols, mut y) = (self.tile(), self.grid().0, 0.0);
        self.groups.iter().enumerate().map(|(g, (start, _))| {
            let b = Block { start: *start, len: self.groups.get(g + 1).map_or(n, |next| next.0) - start, y };
            y += HEADING + b.len.div_ceil(cols) as f64 * (h + 2.0 * by);
            b
        }).collect()
    }

    /// The room for a heading, if there are any.
    fn heading(&self) -> f64 {
        if self.groups.is_empty() || self.mode == Mode::Columns { 0.0 } else { HEADING }
    }

    pub fn rect_of(&self, i: usize) -> Rect {
        let blocks = self.blocks();
        self.rect_in(&blocks[blocks.partition_point(|b| b.start <= i).saturating_sub(1)], i)
    }

    fn rect_in(&self, block: &Block, i: usize) -> Rect {
        let (w, h, bx, by) = self.tile();
        let (cols, rows) = self.grid();
        let i = i - block.start;
        let (col, row) = if self.mode == Mode::Columns { (i / rows, i % rows) } else { (i % cols, i / cols) };
        let pad = if self.mode == Mode::Thumbs { 0.0 } else { 1.0 };
        let x = bx + col as f64 * (w + 2.0 * bx) + if self.mode == Mode::List { 1.0 } else { 0.0 };
        let y = self.top() + block.y + self.heading() + pad + by + row as f64 * (h + 2.0 * by);
        if self.mode == Mode::Columns { rect(x - self.offset, y, w, h) } else { rect(x, y - self.offset, w, h) }
    }

    /// The length of the content, and how much of it fits.
    fn extent(&self) -> (f64, f64) {
        let (w, h, bx, by) = self.tile();
        let cols = self.grid().0;
        if self.mode == Mode::Columns { return (cols as f64 * (w + 2.0 * bx), self.w) }
        let end = self.blocks().last().map_or(0.0, |b| b.y + self.heading() + b.len.div_ceil(cols) as f64 * (h + 2.0 * by));
        (end + 4.0, self.h - self.top())
    }

    /// Indexes of the entries that touch `area`, without looking at all of them.
    pub fn inside(&self, area: Rect) -> Vec<usize> {
        let (w, h, bx, by) = self.tile();
        let (cols, rows) = self.grid();
        let cells = |from: f64, long: f64, step: f64, count: usize| -> Range<usize> {
            ((from - 2.0) / step).floor().max(0.0) as usize..(((from + long) / step).floor().max(-1.0) + 1.0).min(count as f64) as usize
        };
        let mut out = Vec::new();
        for block in self.blocks() {
            let rows = if self.mode == Mode::Columns { rows } else { block.len.div_ceil(cols) };
            let (mut x, mut y) = (area.x, area.y - self.top() - block.y - self.heading());
            if self.mode == Mode::Columns { x += self.offset } else { y += self.offset }
            for a in if self.mode == Mode::Columns { cells(x, area.w, w + 2.0 * bx, cols) } else { cells(y, area.h, h + 2.0 * by, rows) } {
                for b in if self.mode == Mode::Columns { cells(y, area.h, h + 2.0 * by, rows) } else { cells(x, area.w, w + 2.0 * bx, cols) } {
                    let i = if self.mode == Mode::Columns { a * rows + b } else { a * cols + b };
                    if i < block.len && self.rect_in(&block, block.start + i).meets(&area) {
                        out.push(block.start + i);
                    }
                }
            }
        }
        out
    }

    /// The entry some rows below or above another one, across groups.
    fn below(&self, mut i: usize, rows: i64) -> usize {
        let (cols, blocks) = (self.grid().0, self.blocks());
        let mut g = blocks.partition_point(|b| b.start <= i).saturating_sub(1);
        for _ in 0..rows.abs() {
            let (b, at) = (blocks[g], i - blocks[g].start);
            if rows > 0 && at / cols < (b.len - 1) / cols {
                i = (i + cols).min(b.start + b.len - 1);
            } else if rows > 0 && g + 1 < blocks.len() {
                g += 1;
                i = blocks[g].start + (at % cols).min(blocks[g].len - 1);
            } else if rows < 0 && at >= cols {
                i -= cols;
            } else if rows < 0 && g > 0 {
                g -= 1;
                i = blocks[g].start + ((blocks[g].len - 1) / cols * cols + at % cols).min(blocks[g].len - 1);
            } else { break }
        }
        i
    }

    pub fn index_at(&self, at: (f64, f64)) -> Option<usize> {
        if at.1 < self.top() {
            return None;
        }
        let near = self.inside(rect(at.0 - 1.0, at.1 - 1.0, 3.0, 3.0));
        near.iter().copied().find(|&i| self.rect_of(i).has(at)).or(near.first().copied())
    }

    /// Whether a point is on the icon or name, rather than the empty part of a row.
    fn on_name(&self, i: usize, at: (f64, f64)) -> bool {
        let r = self.rect_of(i);
        let room = match self.mode {
            Mode::Thumbs => return r.has(at),
            Mode::List => self.columns()[0].2,
            Mode::Columns => r.w,
        };
        at.0 < r.x + (28.0 + self.indent(i) + width(&self.entries[i].name, SMALL)).min(room)
    }

    /// Whether a point is in the name column, which is where a folder takes files.
    fn in_name(&self, i: usize, at: (f64, f64)) -> bool {
        self.on_name(i, at) || (self.mode == Mode::List && at.0 < self.rect_of(i).x + self.columns()[0].2)
    }

    /// The room left of an icon, for the arrow of a folder and the level it is on.
    fn indent(&self, i: usize) -> f64 {
        if self.tree { 14.0 + 16.0 * f64::from(self.entries[i].level) } else { 0.0 }
    }

    fn on_arrow(&self, i: usize, at: (f64, f64)) -> bool {
        let end = self.rect_of(i).x + self.indent(i);
        self.tree && self.entries[i].is_dir && !self.entries[i].is_link && at.0 >= end - 14.0 && at.0 < end + 2.0
    }

    /// (sort key, title, width) of the shown columns. A narrow list keeps room for the names.
    fn columns(&self) -> Vec<(&'static str, &'static str, f64)> {
        let mut out: Vec<_> = COLUMNS.into_iter().filter(|c| self.show.iter().any(|s| s == c.0))
            .map(|c| if c.0 == "time" { (c.0, self.date_title, c.2) } else { c }).collect();
        let total = self.tile().0;
        while !out.is_empty() && total - out.iter().map(|c| c.2).sum::<f64>() < 130.0 {
            out.remove(0);
        }
        let rest: f64 = out.iter().map(|c| c.2).sum();
        out.insert(0, ("name", "Name", (total - rest).max(80.0)));
        out
    }

    pub fn clamp(&mut self) {
        let (total, view) = self.extent();
        self.offset = self.offset.min(total - view).max(0.0).round();
    }

    pub fn reveal(&mut self, i: usize) {
        let r = self.rect_of(i);
        let (low, high) = if self.mode == Mode::Columns {
            (r.x - 8.0, r.right() + 8.0 - self.w)
        } else {
            (r.y - 2.0 - self.top(), r.bottom() + 6.0 - self.h)
        };
        if low < 0.0 { self.offset += low } else if high > 0.0 { self.offset += high }
        self.clamp();
    }

    fn click(&mut self, i: usize, mods: Mods) {
        let (ctrl, shift) = (mods.contains(Mods::CONTROL_MASK), mods.contains(Mods::SHIFT_MASK));
        match self.anchor.filter(|a| shift && *a < self.entries.len()) {
            Some(anchor) => {
                if !ctrl {
                    self.selected.fill(false);
                }
                self.selected[anchor.min(i)..=anchor.max(i)].fill(true);
            }
            None => {
                if ctrl {
                    self.selected[i] = !self.selected[i];
                } else {
                    self.selected.fill(false);
                    self.selected[i] = true;
                }
                self.anchor = Some(i);
            }
        }
        self.active = Some(i);
        self.reveal(i);
    }

    pub fn selection(&self) -> Entries {
        self.entries.iter().zip(&self.selected).filter(|(_, on)| **on).map(|(e, _)| e.clone()).collect()
    }

    fn bar(&self) -> Rect {
        let (total, view) = self.extent();
        let track = view - 4.0;
        let long = (track * (view / total.max(1.0)).min(1.0)).max(24.0).min(track.max(1.0));
        let start = if total > view { (track - long) * self.offset / (total - view) } else { 0.0 };
        if self.mode == Mode::Columns { rect(2.0 + start, self.h - 7.0, long, 4.0) } else { rect(self.w - 6.0, self.top() + 2.0 + start, 4.0, long) }
    }

    // --- Drawing ----------------------------------------------------------

    pub fn draw(&self, cr: &Context, focused: bool) {
        let all = rect(0.0, 0.0, self.w, self.h);
        fill(cr, all, BACK, 1.0);
        if self.mode != Mode::Thumbs {
            let step = self.line + 2.0;
            let mut y = self.top() + 1.0 + step - if self.mode == Mode::List { self.offset % (2.0 * step) } else { 0.0 };
            while y < self.h {
                fill(cr, rect(0.0, y, self.w, step), ROW_ALT, 1.0);
                y += 2.0 * step;
            }
        }
        if self.mode == Mode::Columns {
            let mut x = 208.0 - self.offset % 208.0;
            while x < self.w {
                fill(cr, rect(x - 1.0, 0.0, 1.0, self.h), GAP, 1.0);
                fill(cr, rect(x, 0.0, 1.0, self.h), RIDGE, 1.0);
                x += 208.0;
            }
        }
        if self.heading() > 0.0 {
            for (b, (_, title)) in self.blocks().iter().zip(&self.groups) {
                let r = rect(0.0, self.top() + b.y - self.offset, self.w, HEADING);
                if r.bottom() < self.top() || r.y > self.h { continue }
                fill(cr, r, BACK, 1.0);
                text(cr, title, rect(PAD, r.y + 4.0, self.w - 100.0, HEADING - 6.0), BOLD, TEXT, Al::L);
                let x = PAD + width(title, BOLD) + 10.0;
                text(cr, &commas(b.len as u64), rect(x, r.y + 4.0, 80.0, HEADING - 6.0), SMALL, SOFT, Al::L);
                fill(cr, rect(PAD, r.bottom() - 2.0, self.w - 2.0 * PAD, 1.0), EDGE, 1.0);
            }
        }
        for i in self.inside(rect(0.0, self.top(), self.w, self.h - self.top())) {
            self.draw_entry(cr, i, focused);
        }
        if self.entries.is_empty() && !self.message.is_empty() {
            let (x, y) = all.mid();
            icon(cr, x - 32.0, y - 58.0, self.message_icon, DIM, 64.0, 0.5);
            text(cr, &self.message, rect(12.0, y + 14.0, self.w - 24.0, 20.0), NORMAL, SOFT, Al::C);
        }
        if self.mode == Mode::List {
            self.draw_header(cr);
        }
        let (total, view) = self.extent();
        if total > view {
            let bar = self.bar();
            let wide = self.near_bar || self.bar_drag.is_some();
            boxed(cr, if wide { if self.mode == Mode::Columns { rect(bar.x, bar.y - 3.0, bar.w, 7.0) } else { rect(bar.x - 3.0, bar.y, 7.0, bar.h) } } else { bar },
                  (if wide { GRIP } else { BUTTON }, 1.0), None, 3.0);
        }
        if let Some(on) = self.drop_on {
            let r = on.filter(|i| *i < self.entries.len()).map_or(rect(1.0, self.top() + 1.0, self.w - 3.0, self.h - self.top() - 2.0), |i| self.rect_of(i));
            boxed(cr, r, (SELECT, 0.2), Some(LIGHT), 4.0);
        }
        if let (Some(end), Some(press)) = (self.band, &self.press) {
            boxed(cr, Rect::span(press.at, end), (LIGHT, 0.15), Some(LIGHT), 2.0);
        }
    }

    fn draw_header(&self, cr: &Context) {
        fill(cr, rect(0.0, 0.0, self.w, 24.0), HEADER, 1.0);
        fill(cr, rect(0.0, 0.0, self.w, 1.0), LINE, 1.0);
        fill(cr, rect(0.0, 23.0, self.w, 1.0), LINE, 1.0);
        let mut x = 0.0;
        for (key, title, wide) in self.columns() {
            if key != "name" {
                fill(cr, rect(x + 1.0, 5.0, 1.0, 15.0), LINE, 1.0);
            }
            text(cr, title, rect(x + PAD, 0.0, wide - PAD - 16.0, 24.0), SMALL, TEXT, Al::L);
            if key == self.sort {
                let (cx, d) = (x + wide - 11.0, if self.invert { -1.0 } else { 1.0 });
                color(cr, ARROW, 1.0);
                cr.move_to(cx - 4.0, 12.0 - 3.5 * d);
                cr.line_to(cx + 4.0, 12.0 - 3.5 * d);
                cr.line_to(cx, 12.0 + 3.5 * d);
                let _ = cr.fill();
            }
            x += wide;
        }
    }

    fn draw_entry(&self, cr: &Context, i: usize, focused: bool) {
        let (e, r) = (&*self.entries[i], self.rect_of(i));
        let on = self.selected[i];
        if on {
            boxed(cr, r, (if self.hover == Some(i) { HOT } else { SELECT }, 1.0), None, 4.0);
        } else if self.hover == Some(i) {
            boxed(cr, r, (SHINE, 0.09), None, 4.0);
        }
        if self.active == Some(i) && focused && !on {
            boxed(cr, r, (0, 0.0), Some(SELECT), 4.0);
        }
        let rgb = if on { WHITE } else { ITEM };
        let dim = if e.hidden || self.cut.contains(&e.path) { 0.4 } else { 1.0 };
        if self.mode == Mode::Thumbs {
            return self.draw_thumb(cr, e, r, rgb, dim, on);
        }
        let (label, star) = self.marks.get(&e.path).copied().unwrap_or_default();
        let left = r.x + self.indent(i);
        if self.tree && e.is_dir && !e.is_link {
            chevron(cr, left - 6.0, r.mid().1, self.expanded.contains(&e.path), if on { WHITE } else { SOFT }, 3.5);
        }
        let spot = (left + 3.0, r.y + (r.h - 16.0) / 2.0);
        if e.is_dir {
            // An own colour could be the one of the selection.
            let own = on && faces::of(&e.path).is_some_and(|f| f.color.is_some());
            faces::icon(cr, spot, &e.path, e.icon(), if own { WHITE } else { label_color(label).unwrap_or(FOLDER) }, 16.0, dim, own);
        } else {
            icon(cr, spot.0, spot.1, e.icon(), rgb, 16.0, dim);
        }
        let columns = if self.mode == Mode::List { self.columns() } else { vec![] };
        let room = columns.first().map_or(r.w, |c| c.2 - 8.0);
        let mut end = r.x + room - 6.0;
        if e.twin > 0 {
            let set = format!("Set {}", e.twin);
            end -= width(&set, SMALL) + 8.0;
            text(cr, &set, rect(end + 8.0, r.y, 80.0, r.h), SMALL, if on { WHITE } else { LABELS[e.twin as usize % 6].1 }, Al::L);
        }
        if let Some(status) = self.git.as_ref().and_then(|g| g.get(&e.path)) {
            end -= 14.0;
            text(cr, &status.to_string(), rect(end, r.y, 12.0, r.h), SMALL, if on { WHITE } else { git_color(status) }, Al::C);
        }
        if star {
            end -= 16.0;
            icon(cr, end + 2.0, r.y + (r.h - 14.0) / 2.0, "solo_on", if on { WHITE } else { STAR }, 14.0, 1.0);
        }
        if let Some(rgb) = label_color(label).filter(|_| !e.is_dir) {
            end -= 14.0;
            boxed(cr, rect(end + 3.0, r.mid().1 - 4.0, 8.0, 8.0), (rgb, 1.0), None, 4.0);
        }
        text(cr, &e.name, rect(left + 24.0, r.y, (end - left - 24.0).max(10.0), r.h), SMALL, if dim < 1.0 && !on { DIM } else { rgb }, Al::L);
        let mut x = columns.first().map_or(0.0, |c| c.2);
        let soft = if on { WHITE } else { SOFT };
        for (key, _, wide) in columns.iter().skip(1) {
            let cell = rect(x + PAD, r.y, wide - PAD, r.h);
            match *key {
                "size" if e.is_dir => {
                    let value = match self.folders.as_str() {
                        "items" => measure::get(e, false).map(|n| if n == 1 { "1 item".into() } else { format!("{} items", commas(n)) }),
                        "size" => measure::get(e, true).map(format_size),
                        _ => None,
                    };
                    text(cr, &value.unwrap_or_default(), rect(x, r.y, wide - PAD, r.h), SMALL, soft, Al::R);
                }
                "owner" => text(cr, &names(e.uid, e.gid).0, cell, SMALL, soft, Al::L),
                "group" => text(cr, &names(e.uid, e.gid).1, cell, SMALL, soft, Al::L),
                "mode" => text(cr, &mode_text(e.mode), cell, SMALL, soft, Al::L),
                "created" => text(cr, &format_time(e.born), cell, SMALL, soft, Al::L),
                "accessed" => text(cr, &format_time(e.atime), cell, SMALL, soft, Al::L),
                "size" => text(cr, &format_size(e.size), rect(x, r.y, wide - PAD, r.h), SMALL, soft, Al::R),
                "time" => text(cr, &format_time(e.mtime), cell, SMALL, soft, Al::L),
                _ => text(cr, &e.type_name(), cell, SMALL, soft, Al::L),
            }
            x += wide;
        }
    }

    fn draw_thumb(&self, cr: &Context, e: &Entry, r: Rect, rgb: u32, dim: f64, on: bool) {
        let side = self.thumb;
        let area = rect(r.x + 6.0, r.y + 6.0, side, side);
        let (cx, cy) = area.mid();
        let (label, star) = self.marks.get(&e.path).copied().unwrap_or_default();
        let thumb = thumbs::get(e);
        match &thumb {
            Thumb::Image(image) => {
                let (w, h) = (f64::from(image.width()), f64::from(image.height()));
                let k = (side / w).min(side / h).min(1.0);
                let to = rect((cx - w * k / 2.0).round(), (cy - h * k / 2.0).round(), w * k, h * k);
                if matches!(e.kind, "image" | "object") {
                    checkers(cr, to);
                }
                picture(cr, image, to, dim);
            }
            Thumb::Loading => icon(cr, cx - side / 8.0, cy - side / 8.0, "preview_loading", TEXT, side / 4.0, 1.0),
            Thumb::None => {
                let special = self.special.get(&e.path).copied().filter(|i| *i != "file_folder");
                big_icon(cr, e, area, if e.is_dir { label_color(label).unwrap_or(FOLDER) } else { rgb }, dim, special);
            }
        }
        if e.is_link {
            icon(cr, r.x + 4.0, area.bottom() - 16.0, "file_alias", TEXT, 16.0, 0.8);
        } else if matches!(thumb, Thumb::Image(_)) && e.kind != "font" && side > 48.0 {
            icon(cr, r.x + 4.0, area.bottom() - 14.0, e.icon(), 0, 16.0, 0.7);
            icon(cr, r.x + 3.0, area.bottom() - 15.0, e.icon(), if on { WHITE } else { 0xcccccc }, 16.0, 1.0);
        }
        if let Some(status) = self.git.as_ref().and_then(|g| g.get(&e.path)) {
            boxed(cr, rect(area.x, area.y, 15.0, 15.0), (FIELD, 0.85), None, 4.0);
            text(cr, &status.to_string(), rect(area.x, area.y, 15.0, 15.0), SMALL, git_color(status), Al::C);
        }
        if star { icon(cr, area.right() - 14.0, area.y, "solo_on", STAR, 16.0, 1.0) }
        if let Some(rgb) = label_color(label).filter(|_| !e.is_dir) {
            boxed(cr, rect(area.right() - 11.0, area.bottom() - 11.0, 11.0, 11.0), (rgb, 1.0), Some(BACK), 5.5);
        }
        // The name takes up to two lines.
        let room = r.w - 4.0;
        let mut cut = e.name.len();
        if width(&e.name, SMALL) > room {
            let marks: Vec<usize> = e.name.char_indices().map(|c| c.0).skip(1).collect();
            cut = marks[marks.partition_point(|&at| width(&e.name[..at], SMALL) <= room).saturating_sub(1)];
        }
        let _ = on;
        let name = if dim < 1.0 && !on { DIM } else { rgb };
        text(cr, &e.name[..cut], rect(r.x + 2.0, area.bottom() + 4.0, room, 14.0), SMALL, name, Al::C);
        text(cr, &e.name[cut..], rect(r.x + 2.0, area.bottom() + 17.0, room, 14.0), SMALL, name, Al::C);
    }
}


fn git_color(status: char) -> u32 {
    match status { 'M' | 'R' => GIT_CHANGED, 'A' => GIT_ADDED, 'U' | 'D' => GIT_BAD, _ => GIT_NEW }
}

fn label_color(label: u8) -> Option<u32> {
    LABELS.get(usize::from(label).checked_sub(1)?).map(|l| l.1)
}

/// The grey squares that show through see-through pictures.
fn checkers(cr: &Context, r: Rect) {
    let _ = cr.save();
    cr.rectangle(r.x, r.y, r.w, r.h);
    cr.clip();
    fill(cr, r, 0x333333, 1.0);
    let (mut y, mut odd) = (0.0, 0.0);
    while y < r.h {
        let mut x = odd;
        while x < r.w {
            fill(cr, rect(r.x + x, r.y + y, 8.0, 8.0), 0x262626, 1.0);
            x += 16.0;
        }
        odd = 8.0 - odd;
        y += 8.0;
    }
    let _ = cr.restore();
}

pub fn picture(cr: &Context, image: &gtk::cairo::ImageSurface, to: Rect, alpha: f64) {
    let _ = cr.save();
    cr.translate(to.x, to.y);
    cr.scale(to.w / f64::from(image.width()), to.h / f64::from(image.height()));
    let _ = cr.set_source_surface(image, 0.0, 0.0);
    let _ = cr.paint_with_alpha(alpha);
    let _ = cr.restore();
}

/// The large file or folder shape with a small icon in it.
pub fn big_icon(cr: &Context, e: &Entry, area: Rect, rgb: u32, alpha: f64, special: Option<&'static str>) {
    let side = area.w;
    let (cx, cy) = area.mid();
    let face = if e.is_dir { faces::of(&e.path) } else { None };
    if let Some(image) = face.as_ref().and_then(|f| f.picture()) { return faces::fit(cr, &image, area.shrink(side * 0.06), alpha) }
    let rgb = face.as_ref().and_then(|f| f.color).unwrap_or(if rgb == ITEM { PAGE } else { rgb });
    let special = face.as_ref().and_then(|f| f.symbol()).or(special);
    icon(cr, area.x, area.y, if e.is_dir { "file_folder_large" } else { "file_large" }, rgb, side, alpha);
    let inner = match e.kind { "folder" => special, "blend" => Some("scene"), "other" => None, _ => Some(e.icon()) };
    if let Some(inner) = inner {
        let (k, down) = if e.is_dir { (0.375, 0.035) } else { (0.5, 0.135) };
        icon(cr, cx - side * k / 2.0, cy - side * k / 2.0 + down * side, inner, 0, side * k, 0.4 * alpha);
    }
}

// --- The widget -----------------------------------------------------------

type Handler = Box<dyn Fn(Event)>;

pub struct View {
    /// The headings for the next entries that are set.
    pub next_groups: RefCell<Vec<(usize, String)>>,
    pub area: gtk::DrawingArea,
    pub overlay: gtk::Overlay,
    pub list: RefCell<List>,
    handler: RefCell<Option<Rc<dyn Fn(Event)>>>,
    editor: RefCell<Option<gtk::Entry>>,
    glide: RefCell<Option<Glide>>,
    ticking: Cell<bool>,
    fling: Cell<(u32, f64)>,
    /// Parts of a zoom step that are not a whole one yet.
    steps: Cell<f64>,
    /// The folder that files are held over, and the clock that opens it.
    held: RefCell<Option<(usize, glib::SourceId)>>,
    /// How fast to scroll while files are held at an edge.
    edge: Cell<f64>,
}

fn file_targets() -> [gtk::TargetEntry; 1] {
    [gtk::TargetEntry::new("text/uri-list", gtk::TargetFlags::empty(), 0)]
}

pub fn accept_files(widget: &impl IsA<gtk::Widget>) {
    let a = gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK;
    widget.drag_dest_set(gtk::DestDefaults::empty(), &file_targets(), a);
}

/// Also accepts pictures and text, which become new files.
fn accept_all(widget: &impl IsA<gtk::Widget>) {
    let all: Vec<gtk::TargetEntry> = [("text/uri-list", 0), ("image/png", 1), ("text/plain;charset=utf-8", 2), ("UTF8_STRING", 2), ("text/plain", 2)]
        .into_iter().map(|(name, number)| gtk::TargetEntry::new(name, gtk::TargetFlags::empty(), number)).collect();
    widget.drag_dest_set(gtk::DestDefaults::empty(), &all, gdk::DragAction::COPY | gdk::DragAction::MOVE | gdk::DragAction::LINK);
}

/// Whether a folder of this app is being dragged. Unknown content of other apps counts as well.
pub fn may_hold_folder() -> bool {
    DRAGGED.with_borrow(Option::is_none) || LOAD.with_borrow(|l| l.iter().any(|u| glib::filename_from_uri(u).is_ok_and(|p| p.0.is_dir())))
}

pub fn dropped_paths(data: &gtk::SelectionData) -> Vec<PathBuf> {
    // Files on servers have a local path as well while they are connected.
    data.uris().iter().filter_map(|u| glib::filename_from_uri(u).ok().map(|p| p.0).or_else(|| gtk::gio::File::for_uri(u).path())).collect()
}

/// Ctrl copies, Shift moves, both link. Otherwise the source app's wish counts, except that files
/// are moved within a drive and copied between drives.
pub fn drop_action(context: &gdk::DragContext, widget: &impl IsA<gtk::Widget>, folder: &Path) -> gdk::DragAction {
    use gdk::DragAction as A;
    use std::os::unix::fs::MetadataExt;
    let keys = widget.window().zip(widget.display().default_seat().and_then(|s| s.pointer()))
        .map_or(Mods::empty(), |(w, p)| w.device_position(&p).3);
    let want = match (keys.contains(Mods::CONTROL_MASK), keys.contains(Mods::SHIFT_MASK)) {
        (true, true) => A::LINK,
        (true, false) => A::COPY,
        (false, true) => A::MOVE,
        _ => {
            let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
            let same = DRAGGED.with_borrow(|d| d.as_ref().is_some_and(|d| dev(d) == dev(folder)));
            if same { A::MOVE } else { context.suggested_action() }
        }
    };
    if context.actions().contains(want) { want } else { A::COPY }
}

thread_local! {
    /// The folder that a drag from this app started in.
    pub static DRAGGED: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    /// What is dragged. The list can show another folder before the files are dropped.
    static LOAD: RefCell<Vec<String>> = const { RefCell::new(vec![]) };
}

/// What to do with files that were dropped just now.
pub fn drop_final(context: &gdk::DragContext, widget: &impl IsA<gtk::Widget>, folder: &Path) -> gdk::DragAction {
    use gdk::DragAction as A;
    // Wayland hides the keys during a drag. The desktop looks at them, and tells which action it chose.
    if widget.display().type_().name().contains("Wayland") {
        let chosen = context.selected_action();
        if [A::COPY, A::MOVE, A::ASK].contains(&chosen) { return chosen }
    }
    if asks(widget) { A::ASK } else { drop_action(context, widget, folder) }
}

/// Whether Alt is held, which asks what to do with dropped files.
fn asks(widget: &impl IsA<gtk::Widget>) -> bool {
    widget.window().zip(widget.display().default_seat().and_then(|s| s.pointer()))
        .is_some_and(|(w, p)| w.device_position(&p).3.contains(Mods::MOD1_MASK))
}

impl View {
    pub fn new() -> Rc<View> {
        let area = gtk::DrawingArea::new();
        area.set_can_focus(true);
        area.set_has_tooltip(true);
        area.set_hexpand(true);
        area.set_vexpand(true);
        area.set_size_request(160, 120);
        area.add_events(gdk::EventMask::ALL_EVENTS_MASK & !gdk::EventMask::POINTER_MOTION_HINT_MASK);
        let overlay = gtk::Overlay::new();
        overlay.add(&area);
        let view = Rc::new(View { next_groups: RefCell::default(), steps: Cell::default(),
            area, overlay, list: RefCell::default(), handler: RefCell::default(), editor: RefCell::default(),
            glide: RefCell::default(), ticking: Cell::new(false), fling: Cell::default(), held: RefCell::default(), edge: Cell::new(0.0),
        });
        view.connect();
        view
    }

    pub fn on_event(&self, handler: Handler) {
        self.handler.replace(Some(Rc::from(handler)));
    }

    /// Reports to the window. The list must not be borrowed here.
    fn emit(&self, event: Event) {
        let handler = self.handler.borrow().clone();
        if let Some(handler) = handler {
            handler(event);
        }
    }

    fn connect(self: &Rc<Self>) {
        let (v, area) = (self, &self.area);
        const GO: Propagation = Propagation::Proceed;
        area.connect_size_allocate(clone!(@weak v => move |_, a| {
            let mut l = v.list.borrow_mut();
            (l.w, l.h) = (f64::from(a.width()), f64::from(a.height()));
            l.clamp();
        }));
        area.connect_draw(clone!(@weak v => @default-return GO, move |a, cr| {
            SCALE.set(a.scale_factor());
            v.list.borrow().draw(cr, a.has_focus());
            GO
        }));
        area.connect_button_press_event(clone!(@weak v => @default-return GO, move |_, e| { v.pressed(e); Propagation::Stop }));
        area.connect_motion_notify_event(clone!(@weak v => @default-return GO, move |_, e| { v.moved(e); GO }));
        area.connect_button_release_event(clone!(@weak v => @default-return GO, move |_, e| { v.released(e); GO }));
        area.connect_scroll_event(clone!(@weak v => @default-return GO, move |_, e| { v.scrolled(e); Propagation::Stop }));
        crate::zoom::on_pinch(area, clone!(@weak v => move |by, _| v.grow(by.ln() / 0.12)));
        area.connect_leave_notify_event(clone!(@weak v => @default-return GO, move |a, _| {
            let mut l = v.list.borrow_mut();
            (l.hover, l.near_bar) = (None, false);
            a.queue_draw();
            GO
        }));
        area.connect_focus_in_event(clone!(@weak v => @default-return GO, move |a, _| { v.emit(Event::Touched); a.queue_draw(); GO }));
        area.connect_focus_out_event(|a, _| { a.queue_draw(); GO });
        area.connect_query_tooltip(clone!(@weak v => @default-return false, move |_, x, y, _, tip| {
            let l = v.list.borrow();
            let Some(e) = l.index_at((f64::from(x), f64::from(y))).map(|i| l.entries[i].clone()) else { return false };
            let size = if e.is_dir { String::new() } else { format!("\nSize: {}", format_size(e.size)) };
            tip.set_text(Some(&format!("{}\nModified: {}{size}", e.name, format_time(e.mtime))));
            true
        }));
        // Dragging out.
        area.connect_drag_data_get(|_, _, data, _, _| {
            LOAD.with_borrow(|uris| data.set_uris(&uris.iter().map(String::as_str).collect::<Vec<_>>()));
        });
        area.connect_drag_end(|_, _| { DRAGGED.take(); });
        // Dropping in. The side that receives does the work, so the source has nothing to delete.
        accept_all(area);
        area.connect_drag_motion(clone!(@weak v => @default-return false, move |a, context, x, y, time| {
            if !v.list.borrow().can_drag { return false }
            let at = (f64::from(x), f64::from(y));
            let (folder, on) = v.drop_folder(at);
            context.drag_status(drop_action(context, a, &folder), time);
            v.hold(on);
            let mut l = v.list.borrow_mut();
            l.drop_on = Some(on);
            let (near, far) = if l.mode == Mode::Columns { (at.0, l.w - at.0) } else { (at.1 - l.top(), l.h - at.1) };
            drop(l);
            v.scroll_at_edge(if near < 28.0 { near - 28.0 } else if far < 28.0 { 28.0 - far } else { 0.0 });
            a.queue_draw();
            true
        }));
        area.connect_drag_leave(clone!(@weak v => move |a, _, _| { v.hold(None); v.edge.set(0.0); v.list.borrow_mut().drop_on = None; a.queue_draw(); }));
        area.connect_drag_drop(|a, context, _, _, time| {
            let Some(kind) = a.drag_dest_find_target(context, None) else { return false };
            a.drag_get_data(context, &kind, time);
            true
        });
        area.connect_drag_data_received(clone!(@weak v => move |a, context, x, y, data, number, time| {
            let (folder, _) = v.drop_folder((f64::from(x), f64::from(y)));
            let paths = if number == 0 { dropped_paths(data) } else { vec![] };
            if paths.is_empty() {
                // A web address is not a file. Then a picture or text is the next best thing.
                let offered = context.list_targets();
                let next = ["image/png", "text/plain;charset=utf-8", "UTF8_STRING", "text/plain"].into_iter()
                    .map(gdk::Atom::intern).find(|kind| offered.contains(kind));
                if let Some(kind) = next.filter(|_| number == 0) { return a.drag_get_data(context, &kind, time) }
                let bytes = if number == 1 { data.data() } else { data.text().map(|t| t.as_bytes().to_vec()).unwrap_or_default() };
                context.drag_finish(!bytes.is_empty(), false, time);
                if !bytes.is_empty() {
                    v.emit(Event::Content(if number == 1 { "Dropped Image.png" } else { "Dropped Text.txt" }, bytes, folder));
                }
                return;
            }
            let action = drop_final(context, a, &folder);
            context.drag_finish(!paths.is_empty(), false, time);
            v.list.borrow_mut().drop_on = None;
            a.queue_draw();
            if !paths.is_empty() {
                v.emit(Event::Dropped(paths, folder, action));
            }
        }));
    }

    /// Keeps scrolling while files are held at an edge, also when the pointer rests.
    fn scroll_at_edge(self: &Rc<Self>, speed: f64) {
        let (v, idle) = (self, self.edge.replace(speed) == 0.0);
        if speed == 0.0 || !idle { return }
        glib::timeout_add_local(std::time::Duration::from_millis(16), clone!(@weak v => @default-return glib::ControlFlow::Break, move || {
            let speed = v.edge.get();
            if speed == 0.0 { return glib::ControlFlow::Break }
            let mut l = v.list.borrow_mut();
            l.offset += speed * 0.8;
            l.clamp();
            drop(l);
            v.area.queue_draw();
            glib::ControlFlow::Continue
        }));
    }

    /// Starts the clock for opening a folder that files are held over.
    fn hold(self: &Rc<Self>, on: Option<usize>) {
        let on = on.filter(|_| self.list.borrow().spring);
        if self.held.borrow().as_ref().map(|h| h.0) == on { return }
        if let Some((_, timer)) = self.held.take() { timer.remove() }
        let Some(i) = on else { return };
        let v = self;
        let timer = glib::timeout_add_local_once(std::time::Duration::from_millis(1000), clone!(@weak v => move || {
            v.held.take();
            let path = v.list.borrow().entries.get(i).map(|e| e.path.clone());
            if let Some(path) = path { v.emit(Event::Spring(path)) }
        }));
        self.held.replace(Some((i, timer)));
    }

    fn drop_folder(&self, at: (f64, f64)) -> (PathBuf, Option<usize>) {
        let l = self.list.borrow();
        match l.index_at(at).filter(|&i| l.entries[i].is_dir && l.in_name(i, at)) {
            Some(i) => (l.entries[i].path.clone(), Some(i)),
            None => (l.folder.clone(), None),
        }
    }

    // --- Contents ---------------------------------------------------------

    pub fn set_entries(&self, entries: Entries, message: &str, keep: bool) {
        self.close_editor();
        {
            let mut l = self.list.borrow_mut();
            let chosen: HashSet<PathBuf> = if keep { l.selection().iter().map(|e| e.path.clone()).collect() } else { HashSet::new() };
            let find = |at: Option<usize>| -> Option<usize> {
                let path = &l.entries.get(at?)?.path;
                keep.then(|| entries.iter().position(|e| e.path == *path)).flatten()
            };
            let (active, anchor) = (find(l.active), find(l.anchor));
            l.selected = if chosen.is_empty() { vec![false; entries.len()] } else { entries.iter().map(|e| chosen.contains(&e.path)).collect() };
            (l.active, l.anchor, l.hover) = (active, anchor, None);
            (l.press, l.band) = (None, None);
            l.entries = entries;
            l.groups = self.next_groups.take();
            l.message = message.into();
            if !keep {
                l.offset = 0.0;
                self.glide.take();
            }
            l.clamp();
        }
        self.area.queue_draw();
        self.emit(Event::Selection);
    }

    fn select(&self, test: impl Fn(usize, &Entry) -> bool, move_there: bool) {
        {
            let mut l = self.list.borrow_mut();
            l.selected = l.entries.iter().enumerate().map(|(i, e)| test(i, e)).collect();
            if move_there {
                l.active = l.selected.iter().position(|on| *on);
                l.anchor = l.active;
                if let Some(i) = l.active {
                    self.glide.take();
                    l.reveal(i);
                }
            }
        }
        self.area.queue_draw();
        self.emit(Event::Selection);
    }

    pub fn select_paths(&self, paths: &HashSet<PathBuf>) {
        self.select(|_, e| paths.contains(&e.path), true);
    }

    pub fn select_matching(&self, matcher: &crate::model::Matcher) {
        self.select(|_, e| matcher.entry(e), true);
    }

    pub fn select_all(&self, on: bool) {
        self.select(|_, _| on, false);
    }

    pub fn invert_selection(&self) {
        let before = self.list.borrow().selected.clone();
        self.select(|i, _| !before[i], false);
    }

    pub fn selection(&self) -> Entries {
        self.list.borrow().selection()
    }

    /// The entry with the keyboard focus.
    pub fn current(&self) -> Option<std::sync::Arc<Entry>> {
        let l = self.list.borrow();
        l.active.and_then(|i| l.entries.get(i).cloned())
    }

    // --- Mouse ------------------------------------------------------------

    fn pressed(&self, e: &gdk::EventButton) {
        self.close_editor();
        self.area.grab_focus();
        self.emit(Event::Touched);
        let (at, mods, button) = (e.position(), e.state(), e.button());
        let pick = |i: usize, mods| {
            self.list.borrow_mut().click(i, mods);
            self.emit(Event::Selection);
        };
        let l = self.list.borrow();
        let (total, view) = l.extent();
        if e.event_type() == gdk::EventType::DoubleButtonPress {
            let (hit, single) = (l.index_at(at), l.single);
            drop(l);
            let arrow = hit.is_some_and(|i| self.list.borrow().on_arrow(i, at));
            if button == 1 && hit.is_some() && !arrow && !single && !mods.intersects(Mods::CONTROL_MASK | Mods::SHIFT_MASK) {
                self.list.borrow_mut().press = None;
                self.emit(Event::Open);
            }
            return;
        }
        if e.event_type() != gdk::EventType::ButtonPress {
            return;
        }
        let bar = l.bar();
        if button == 1 && total > view && rect(bar.x - 6.0, bar.y - 6.0, bar.w + 12.0, bar.h + 12.0).has(at) {
            let offset = l.offset;
            drop(l);
            self.glide.take();
            self.list.borrow_mut().bar_drag = Some((at, offset));
            return;
        }
        if at.1 < l.top() {
            let mut x = 0.0;
            let hit = l.columns().into_iter().find(|c| { x += c.2; at.0 < x });
            drop(l);
            if let Some((key, ..)) = hit.filter(|_| button == 1) {
                self.emit(Event::Sort(key));
            }
            return;
        }
        let hit = l.index_at(at);
        if let Some(i) = hit.filter(|&i| button == 1 && l.on_arrow(i, at)) {
            let path = l.entries[i].path.clone();
            drop(l);
            return self.emit(Event::Expand(path));
        }
        let was_on = hit.is_some_and(|i| l.selected[i]);
        let on_name = hit.is_some_and(|i| l.on_name(i, at));
        drop(l);
        match button {
            3 => {
                match hit {
                    None => self.select_all(false),
                    Some(i) if !was_on => pick(i, Mods::empty()),
                    _ => {}
                }
                self.area.queue_draw();
                self.emit(Event::Menu);
            }
            2 => if let Some(i) = hit { self.emit(Event::Middle(i)) },
            8 => self.emit(Event::Back),
            9 => self.emit(Event::Forward),
            1 => {
                let more = mods.intersects(Mods::CONTROL_MASK | Mods::SHIFT_MASK);
                // Pressing on part of a selection must not break it up: it may be the start of a drag.
                let wait = was_on && !more;
                let before = more.then(|| self.list.borrow().selected.clone());
                self.list.borrow_mut().press = Some(Press { at, item: hit, on_name, grab: on_name || wait, wait, before });
                match hit {
                    Some(i) if !wait => pick(i, mods),
                    None if !more => self.select_all(false),
                    _ => {}
                }
                self.area.queue_draw();
            }
            _ => {}
        }
    }

    fn moved(&self, e: &gdk::EventMotion) {
        let at = e.position();
        let mut l = self.list.borrow_mut();
        if let Some((start, offset)) = l.bar_drag {
            let (total, view) = l.extent();
            let by = if l.mode == Mode::Columns { at.0 - start.0 } else { at.1 - start.1 };
            l.offset = offset + by * total / view.max(1.0);
            l.clamp();
        } else if let Some(press) = l.press.take().filter(|_| e.state().contains(Mods::BUTTON1_MASK)) {
            let start = press.at;
            if l.band.is_none() && (at.0 - start.0).abs() + (at.1 - start.1).abs() < 8.0 {
                l.press = Some(press);
                return;
            }
            if press.grab && l.band.is_none() {
                let folder = l.folder.clone();
                if l.can_drag && l.selected.contains(&true) {
                    drop(l);
                    DRAGGED.replace(Some(folder));
                    self.start_drag(e, start);
                }
                return;
            }
            let area = Rect::span(start, at);
            let mut next = press.before.clone().unwrap_or_else(|| vec![false; l.entries.len()]);
            for i in l.inside(area) {
                next[i] = true;
            }
            l.selected = next;
            l.band = Some(at);
            l.press = Some(press);
            drop(l);
            self.emit(Event::Selection);
        } else {
            let hover = l.index_at(at);
            let near = if l.mode == Mode::Columns { at.1 > l.h - 14.0 } else { at.0 > l.w - 14.0 && at.1 > l.top() };
            if (hover, near) == (l.hover, l.near_bar) {
                return;
            }
            (l.hover, l.near_bar) = (hover, near);
        }
        self.area.queue_draw();
    }

    fn start_drag(&self, e: &gdk::EventMotion, at: (f64, f64)) {
        let Some(targets) = Some(gtk::TargetList::new(&file_targets())) else { return };
        use gdk::DragAction as A;
        let event: &gdk::Event = e;
        let context = self.area.drag_begin_with_coordinates(&targets, A::COPY | A::MOVE | A::LINK | A::ASK, 1, Some(event), at.0 as i32, at.1 as i32);
        let chosen = self.selection();
        LOAD.replace(chosen.iter().map(|e| crate::desktop::uri(&e.path)).collect());
        if let (Some(context), Some(first)) = (context, chosen.first()) {
            let label = if chosen.len() == 1 { first.name.clone() } else { crate::model::plural(chosen.len()) };
            let wide = width(&label, NORMAL).min(220.0) + 42.0;
            if let Ok(s) = gtk::cairo::ImageSurface::create(gtk::cairo::Format::ARgb32, wide as i32, 30) {
                if let Ok(cr) = Context::new(&s) {
                    boxed(&cr, rect(0.0, 0.0, wide.floor(), 30.0), (SELECT, 0.95), Some(LIGHT), 5.0);
                    faces::icon(&cr, (8.0, 7.0), &first.path, first.icon(), if first.is_dir { FOLDER } else { WHITE }, 16.0, 1.0, false);
                    text(&cr, &label, rect(30.0, 0.0, wide - 36.0, 30.0), NORMAL, WHITE, Al::L);
                }
                s.set_device_offset(14.0, 8.0); // Beside the pointer, to keep the goal visible.
                context.drag_set_icon_surface(&s);
            }
        }
    }

    fn released(&self, e: &gdk::EventButton) {
        let (press, band, single) = {
            let mut l = self.list.borrow_mut();
            l.bar_drag = None;
            (l.press.take(), l.band.take(), l.single)
        };
        self.area.queue_draw();
        let Some(Press { item: Some(i), on_name, wait, .. }) = press.filter(|_| band.is_none() && e.button() == 1) else { return };
        if wait {
            self.list.borrow_mut().click(i, Mods::empty());
            self.emit(Event::Selection);
        }
        if single && on_name && !e.state().intersects(Mods::CONTROL_MASK | Mods::SHIFT_MASK) {
            self.emit(Event::Open);
        }
    }

    // --- Scrolling --------------------------------------------------------

    /// Collects parts of zoom steps, and does the whole ones.
    fn grow(&self, by: f64) {
        let sum = if self.steps.get() * by < 0.0 { by } else { self.steps.get() + by };
        self.steps.set(sum.fract());
        if sum.abs() >= 1.0 { self.emit(Event::Size(sum.trunc() as i32)) }
    }

    fn scrolled(self: &Rc<Self>, e: &gdk::EventScroll) {
        let (dx, dy) = e.delta();
        let by = match e.direction() {
            gdk::ScrollDirection::Up | gdk::ScrollDirection::Left => -1.0,
            gdk::ScrollDirection::Down | gdk::ScrollDirection::Right => 1.0,
            _ => if dy.abs() >= dx.abs() { dy } else { dx },
        };
        if e.state().contains(Mods::CONTROL_MASK) {
            // Touchpads send many small parts of a step.
            return self.grow(-by);
        }
        self.close_editor();
        let touch = e.device().is_some_and(|d| matches!(d.source(), gdk::InputSource::Touchpad | gdk::InputSource::Touchscreen));
        if !touch {
            // A mouse wheel moves in big steps, so glide between them.
            let from = self.glide.borrow().as_ref().map_or(self.list.borrow().offset, |g| g.to);
            return self.glide_to(from + by * 70.0, 130.0);
        }
        let (time, speed) = self.fling.get();
        if e.is_stop() {
            // Lifting the fingers while moving lets the list roll out.
            if e.time().wrapping_sub(time) < 60 && speed.abs() > 0.2 {
                let from = self.list.borrow().offset;
                self.glide_to(from + speed * 320.0, 650.0);
            }
            self.fling.set((0, 0.0));
            return;
        }
        self.glide.take();
        let pixels = by * 28.0;
        let passed = f64::from(e.time().wrapping_sub(time).clamp(1, 1000));
        self.fling.set((e.time(), if passed > 100.0 { 0.0 } else { speed * 0.6 + pixels / passed * 0.4 }));
        let mut l = self.list.borrow_mut();
        l.offset += pixels;
        l.clamp();
        self.area.queue_draw();
    }

    fn glide_to(self: &Rc<Self>, to: f64, length: f64) {
        let l = self.list.borrow();
        let (total, view) = l.extent();
        self.glide.replace(Some(Glide { from: l.offset, to: to.min(total - view).max(0.0), start: glib::monotonic_time(), length }));
        if !self.ticking.replace(true) {
            let v = self;
            self.area.add_tick_callback(clone!(@weak v => @default-return glib::ControlFlow::Break, move |area, _| {
                let mut glide = v.glide.borrow_mut();
                let Some(g) = glide.as_ref() else {
                    v.ticking.set(false);
                    return glib::ControlFlow::Break;
                };
                let t = ((glib::monotonic_time() - g.start) as f64 / 1000.0 / g.length).min(1.0);
                let mut l = v.list.borrow_mut();
                l.offset = g.from + (g.to - g.from) * (1.0 - (1.0 - t).powi(3));
                l.clamp();
                area.queue_draw();
                if t >= 1.0 {
                    glide.take();
                    v.ticking.set(false);
                    return glib::ControlFlow::Break;
                }
                glib::ControlFlow::Continue
            }));
        }
    }

    // --- Keyboard ---------------------------------------------------------

    pub fn key(&self, key: gdk::keys::Key, mods: Mods) -> bool {
        use gdk::keys::constants as k;
        let side = {
            let l = self.list.borrow();
            let e = l.active.and_then(|i| l.entries.get(i)).filter(|e| l.tree && e.is_dir && !e.is_link);
            e.filter(|e| (key == k::Right && !l.expanded.contains(&e.path)) || (key == k::Left && l.expanded.contains(&e.path))).map(|e| e.path.clone())
        };
        if let Some(path) = side {
            self.emit(Event::Expand(path));
            return true;
        }
        {
            let mut l = self.list.borrow_mut();
            let (cols, rows) = l.grid();
            let (_, h, _, by) = l.tile();
            let page = (((l.h - l.top()) / (h + 2.0 * by)) as i64).max(1);
            let (across, down) = if l.mode == Mode::Columns { (rows as i64, 1) } else { (1, cols as i64) };
            let step = match key {
                k::Up | k::KP_Up => -down,
                k::Down | k::KP_Down => down,
                k::Page_Up => -page * down,
                k::Page_Down => page * down,
                k::Home => -(1 << 40),
                k::End => 1 << 40,
                k::Left if l.mode != Mode::List => -across,
                k::Right if l.mode != Mode::List => across,
                _ => return false,
            };
            if l.entries.is_empty() || mods.contains(Mods::MOD1_MASK) {
                return false;
            }
            self.glide.take();
            let next = match l.active {
                Some(i) if l.heading() > 0.0 && cols > 1 && step % down == 0 && step.abs() < 1 << 40 => l.below(i, step / down),
                at => at.map_or(0, |i| i as i64 + step).clamp(0, l.entries.len() as i64 - 1) as usize,
            };
            l.click(next, mods & Mods::SHIFT_MASK);
        }
        self.area.queue_draw();
        self.emit(Event::Selection);
        true
    }

    // --- Renaming ---------------------------------------------------------

    pub fn editing(&self) -> bool {
        self.editor.borrow().is_some()
    }

    pub fn edit(self: &Rc<Self>, i: usize) {
        self.close_editor();
        let (path, r, list, is_dir) = {
            let mut l = self.list.borrow_mut();
            if i >= l.entries.len() { return }
            l.reveal(i);
            (l.entries[i].path.clone(), Rect { x: l.rect_of(i).x + l.indent(i), ..l.rect_of(i) }, (l.mode, l.columns()[0].2 - l.indent(i)), l.entries[i].is_dir)
        };
        // A name that is not valid text cannot be shown in the field, so start from an empty one.
        let name = crate::ops::base(&path).into_string().unwrap_or_default();
        let entry = gtk::Entry::new();
        entry.style_context().add_class("rename");
        entry.set_text(&name);
        entry.set_halign(gtk::Align::Start);
        entry.set_valign(gtk::Align::Start);
        entry.set_width_chars(1);
        let (x, y, w) = match list.0 {
            Mode::Thumbs => (r.x, r.bottom() - 27.0, r.w),
            Mode::List => (r.x + 20.0, r.y - 1.0, list.1 - 32.0),
            Mode::Columns => (r.x + 20.0, r.y - 1.0, r.w - 20.0),
        };
        entry.set_margin_start(x.max(0.0) as i32);
        entry.set_margin_top(y.max(0.0) as i32);
        entry.set_size_request(w.max(60.0) as i32, 20);
        self.overlay.add_overlay(&entry);
        entry.show();
        let v = self;
        let old = name.clone();
        entry.connect_activate(clone!(@weak v => move |e| {
            let text = e.text().to_string();
            v.close_editor();
            v.area.grab_focus();
            if !text.is_empty() && text != old {
                v.emit(Event::Renamed(path.clone(), text));
            }
        }));
        entry.connect_key_press_event(clone!(@weak v => @default-return Propagation::Proceed, move |_, e| {
            if e.keyval() == gdk::keys::constants::Escape {
                v.close_editor();
                v.area.grab_focus();
                return Propagation::Stop;
            }
            Propagation::Proceed
        }));
        entry.connect_focus_out_event(clone!(@weak v => @default-return Propagation::Proceed, move |e, _| {
            // Clicking elsewhere keeps the new name, like other file managers do.
            if v.editing() {
                e.emit_activate();
            }
            Propagation::Proceed
        }));
        self.editor.replace(Some(entry.clone()));
        entry.grab_focus();
        let stem = if is_dir { name.clone() } else { crate::ops::split_name(name.as_ref()).0.to_string_lossy().into_owned() };
        entry.select_region(0, stem.chars().count() as i32);
    }

    /// Whether a mouse button is held on the list.
    pub fn pressed_now(&self) -> bool {
        self.list.borrow().press.is_some()
    }

    pub fn close_editor(&self) {
        let editor = self.editor.take();
        if let Some(editor) = editor {
            self.overlay.remove(&editor);
        }
    }

    pub fn editor(&self) -> Option<gtk::Entry> {
        self.editor.borrow().clone()
    }
}
