// SPDX-License-Identifier: GPL-3.0-or-later
//! Checksums, and lists of them such as SHA256SUMS or image.iso.sha256.
use crate::jobs::Work;
use crate::ops::{base, parent, problem};
use gtk::glib::{Checksum, ChecksumType};
use std::io::{self, Read};
use std::path::Path;

/// The kind of a checksum, told by its length.
pub fn kind(sum: &str) -> Option<ChecksumType> {
    if !sum.bytes().all(|b| b.is_ascii_hexdigit()) { return None }
    match sum.len() {
        32 => Some(ChecksumType::Md5),
        40 => Some(ChecksumType::Sha1),
        64 => Some(ChecksumType::Sha256),
        96 => Some(ChecksumType::Sha384),
        128 => Some(ChecksumType::Sha512),
        _ => None,
    }
}

/// `step` hears how many bytes were read, and can stop it with an error.
pub fn hash<E: From<io::Error>>(path: &Path, kind: ChecksumType, step: impl Fn(u64) -> Result<(), E>) -> Result<String, E> {
    let missing = || problem("Not available");
    let mut sum = Checksum::new(kind).ok_or_else(missing)?;
    let (mut file, mut buffer) = (std::fs::File::open(path)?, vec![0; 1 << 20]);
    loop {
        match file.read(&mut buffer) {
            Err(err) if err.kind() == io::ErrorKind::Interrupted => {}
            Err(err) => return Err(err.into()),
            Ok(0) => return Ok(sum.string().ok_or_else(missing)?.to_lowercase()),
            Ok(n) => {
                sum.update(&buffer[..n]);
                step(n as u64)?;
            }
        }
    }
}

/// Whether a file name is one that lists of checksums have.
pub fn is_list(name: &str) -> bool {
    let low = name.to_lowercase();
    ["md5", "sha1", "sha256", "sha384", "sha512"].iter().any(|k| {
        [format!(".{k}"), format!("{k}sums"), format!("{k}sum"), format!("{k}sums.txt"), format!("{k}sum.txt")].iter().any(|end| low.ends_with(end.as_str()))
    })
}

/// The checksums and file names in a list. `own` is used for a line that has no name.
pub fn parse(text: &str, own: &str) -> Vec<(String, String)> {
    text.lines().filter_map(|line| {
        let line = line.trim_end_matches('\r');
        // "SHA256 (name) = sum"
        if let Some((head, sum)) = line.rsplit_once(") = ") {
            if let (Some(_), Some((_, name))) = (kind(sum.trim()), head.split_once(" (")) { return Some((sum.trim().to_lowercase(), name.into())) }
        }
        // "sum  name", "sum *name", or just "sum". A backslash in front means that the name has escaped letters.
        let (line, escaped) = line.strip_prefix('\\').map_or((line, false), |l| (l, true));
        let (sum, rest) = line.trim_start().split_once([' ', '\t']).unwrap_or((line.trim(), ""));
        kind(sum)?;
        let name = rest.strip_prefix([' ', '*']).unwrap_or(rest);
        let name = if escaped { name.replace("\\\\", "\0").replace("\\n", "\n").replace('\0', "\\") } else { name.to_string() };
        Some((sum.to_lowercase(), if name.trim().is_empty() { own.to_string() } else { name }))
    }).filter(|(_, name)| !name.is_empty()).collect()
}

/// The entries of a list file.
pub fn read(list: &Path) -> io::Result<Vec<(String, String)>> {
    let mut text = String::new();
    std::fs::File::open(list)?.take(16 << 20).read_to_string(&mut text)?;
    let name = base(list).to_string_lossy().into_owned();
    let own = name.rsplit_once('.').map_or("", |n| n.0);
    let found = parse(&text, own);
    if found.is_empty() { Err(problem("There are no checksums in this file")) } else { Ok(found) }
}

/// Compares files with a list. Each file that is missing or different is noted as a problem.
pub fn verify(list: &Path, entries: Vec<(String, String)>) -> Work {
    let folder = parent(list).to_path_buf();
    Box::new(move |job| {
        job.total(entries.iter().filter_map(|(_, name)| std::fs::metadata(folder.join(name)).ok()).map(|i| i.len()).sum());
        for (sum, name) in &entries {
            let path = folder.join(name);
            job.now(&path);
            let result = match kind(sum) {
                Some(kind) => hash(&path, kind, |n| job.add(n)),
                None => continue,
            };
            let result = result.and_then(|got| if got == *sum { Ok(()) } else { Err(problem("Does not match its checksum").into()) });
            job.note(&path, result)?;
        }
        Ok(())
    })
}
