// SPDX-License-Identifier: GPL-3.0-or-later
//! Shows how two files differ.
use std::fs::File;
use std::io::{self, BufReader, Read};
use std::path::Path;
use std::time::{Duration, Instant};

/// A line with its number, on each side that has it.
#[derive(Debug, PartialEq)]
pub struct Line { pub left: Option<(usize, String)>, pub right: Option<(usize, String)>, pub same: bool }

#[derive(Debug, PartialEq)]
pub enum Found {
    Same,
    /// The place of the first byte that is not the same, for files that are not text.
    Bytes(u64),
    Lines(Vec<Line>),
}

/// The largest text files that are shown line by line.
const LIMIT: u64 = 8 << 20;

fn first_difference(a: &Path, b: &Path) -> io::Result<Option<u64>> {
    let (mut a, mut b) = (BufReader::with_capacity(1 << 20, File::open(a)?).bytes(), BufReader::with_capacity(1 << 20, File::open(b)?).bytes());
    let mut at = 0;
    loop {
        match (a.next().transpose()?, b.next().transpose()?) {
            (None, None) => return Ok(None),
            (x, y) if x != y => return Ok(Some(at)),
            _ => at += 1,
        }
    }
}

fn text(path: &Path) -> io::Result<Option<String>> {
    if std::fs::metadata(path)?.len() > LIMIT { return Ok(None) }
    let data = std::fs::read(path)?;
    Ok((!data.contains(&0)).then(|| String::from_utf8_lossy(&data).into_owned()))
}

pub fn compare(a: &Path, b: &Path) -> io::Result<Found> {
    if !a.is_file() || !b.is_file() { return Err(crate::ops::problem("Only files can be compared")) }
    let Some(at) = first_difference(a, b)? else { return Ok(Found::Same) };
    let (Some(a), Some(b)) = (text(a)?, text(b)?) else { return Ok(Found::Bytes(at)) };
    Ok(Found::Lines(lines(&a, &b)))
}

/// Puts lines that belong together side by side.
pub fn lines(a: &str, b: &str) -> Vec<Line> {
    let (a, b): (Vec<&str>, Vec<&str>) = (a.lines().collect(), b.lines().collect());
    // Very different files would take long, so the result is less exact after two seconds.
    let end = Instant::now() + Duration::from_secs(2);
    let mut out = vec![];
    for op in similar::capture_diff_slices_deadline(similar::Algorithm::Myers, &a, &b, Some(end)) {
        let (l, r) = (op.old_range(), op.new_range());
        let get = |all: &[&str], range: &std::ops::Range<usize>, i: usize| range.clone().nth(i).map(|n| (n + 1, all[n].trim_end_matches('\r').to_string()));
        for i in 0..l.len().max(r.len()) {
            out.push(Line { left: get(&a, &l, i), right: get(&b, &r, i), same: op.tag() == similar::DiffTag::Equal });
        }
    }
    out
}
