// SPDX-License-Identifier: GPL-3.0-or-later
//! Facts from inside photos, music, videos and PDF files.
use exif::{In, Tag};
use std::path::Path;
use std::process::{Command, Stdio};

fn output(tool: &str, args: &[&str], path: &Path) -> Option<String> {
    let out = Command::new("timeout").args(["-k", "1", "10", tool]).args(args).arg(path)
        .stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

fn probe(path: &Path) -> Option<serde_json::Value> {
    serde_json::from_str(&output("ffprobe", &["-v", "error", "-show_format", "-show_streams", "-of", "json"], path)?).ok()
}

fn photo(path: &Path) -> Option<exif::Exif> {
    let file = std::fs::File::open(path).ok()?;
    exif::Reader::new().read_from_container(&mut std::io::BufReader::new(file)).ok()
}

pub fn clock(seconds: f64) -> String {
    let s = seconds.round() as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s % 3600 / 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

/// Rows for the properties dialog. Runs other programs, so not for the main thread.
pub fn details(path: &Path, kind: &str) -> Vec<(&'static str, String)> {
    let mut out = Vec::new();
    match kind {
        "image" => {
            let Some(exif) = photo(path) else { return out };
            let get = |tag| exif.get_field(tag, In::PRIMARY).map(|f| f.display_value().with_unit(&exif).to_string().replace('"', ""));
            let camera: Vec<String> = [Tag::Make, Tag::Model].into_iter().filter_map(get).collect();
            if !camera.is_empty() { out.push(("Camera", camera.join(" "))) }
            if let Some(lens) = get(Tag::LensModel) { out.push(("Lens", lens)) }
            let settings: Vec<String> = [Tag::ExposureTime, Tag::FNumber, Tag::FocalLength].into_iter().filter_map(get)
                .chain(get(Tag::PhotographicSensitivity).map(|i| format!("ISO {i}"))).collect();
            if !settings.is_empty() { out.push(("Exposure", settings.join(",  "))) }
            if let Some(time) = get(Tag::DateTimeOriginal) { out.push(("Taken", time)) }
            if let (Some(a), Some(b)) = (get(Tag::GPSLatitude), get(Tag::GPSLongitude)) { out.push(("Position", format!("{a}, {b}"))) }
        }
        "movie" | "sound" => {
            let Some(all) = probe(path) else { return out };
            let number = |v: &serde_json::Value| v.as_f64().or_else(|| v.as_str()?.parse().ok());
            if let Some(length) = number(&all["format"]["duration"]) { out.push(("Length", clock(length))) }
            for s in all["streams"].as_array().into_iter().flatten() {
                let codec = s["codec_name"].as_str().unwrap_or("unknown").to_uppercase();
                match s["codec_type"].as_str() {
                    Some("video") if s["disposition"]["attached_pic"] != 1 => {
                        let rate = s["avg_frame_rate"].as_str().and_then(|r| r.split_once('/'))
                            .and_then(|(a, b)| Some(a.parse::<f64>().ok()? / b.parse::<f64>().ok()?)).filter(|r| r.is_finite());
                        let rate = rate.map_or(String::new(), |r| format!(",  {} fps", (r * 100.0).round() / 100.0));
                        out.push(("Video", format!("{} × {},  {codec}{rate}", s["width"], s["height"])));
                    }
                    Some("audio") => {
                        let rate = number(&s["sample_rate"]).map_or(String::new(), |r| format!(",  {} kHz", r / 1000.0));
                        let channels = match s["channels"].as_u64() { Some(1) => ",  mono".into(), Some(2) => ",  stereo".into(), Some(n) => format!(",  {n} channels"), None => String::new() };
                        out.push(("Audio", format!("{codec}{rate}{channels}")));
                    }
                    _ => {}
                }
            }
            if let Some(rate) = number(&all["format"]["bit_rate"]) { out.push(("Bit rate", format!("{:.0} kbit/s", rate / 1000.0))) }
            for (name, title) in [("title", "Title"), ("artist", "Artist"), ("album", "Album"), ("year", "Year")] {
                if let Some(t) = words(&all).into_iter().find(|t| t.0 == name) { out.push((title, t.1)) }
            }
        }
        _ if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("pdf")) => {
            let text = output("pdfinfo", &[], path).unwrap_or_default();
            for name in ["Title", "Author", "Pages", "Page size"] {
                let value = text.lines().find_map(|l| l.strip_prefix(name)?.strip_prefix(':')).map(str::trim).unwrap_or("");
                if !value.is_empty() { out.push((name, value.into())) }
            }
        }
        _ => {}
    }
    out
}

fn words(all: &serde_json::Value) -> Vec<(&'static str, String)> {
    // Some formats keep the tags with the sound and not with the file.
    let places: Vec<&serde_json::Value> = std::iter::once(&all["format"]["tags"])
        .chain(all["streams"].as_array().into_iter().flatten().map(|s| &s["tags"])).collect();
    let get = |name: &str| places.iter().filter_map(|t| t.as_object()).flatten()
        .find(|(k, _)| k.eq_ignore_ascii_case(name)).and_then(|(_, v)| v.as_str()).filter(|v| !v.is_empty());
    let mut out: Vec<(&'static str, String)> = ["title", "artist", "album"].into_iter().filter_map(|n| Some((n, get(n)?.into()))).collect();
    if let Some(n) = get("track") { // Often "3/12".
        let n = n.split('/').next().unwrap_or(n);
        out.push(("track", format!("{n:0>2}")));
    }
    if let Some(y) = get("date").or_else(|| get("year")) { out.push(("year", y.chars().take(4).collect())) }
    out
}

/// Words for batch renaming: title, artist, album, track, year and taken.
pub fn tags(path: &Path, kind: &str) -> Vec<(&'static str, String)> {
    match kind {
        "movie" | "sound" => probe(path).map(|all| words(&all)).unwrap_or_default(),
        "image" => photo(path).and_then(|e| {
            let time = e.get_field(Tag::DateTimeOriginal, In::PRIMARY)?.display_value().to_string();
            Some(vec![("taken", time.replace(':', "-"))])
        }).unwrap_or_default(),
        _ => vec![],
    }
}
