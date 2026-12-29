// SPDX-License-Identifier: GPL-3.0-or-later
//! Starts the app, or asks the copy that is already running for another window.
use gtk::glib;
use gtk::prelude::*;
use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;
use voxel::model::{is_real, NETWORK, RECENT, STARRED, TRASH};
use voxel::window::{state, Window};

/// One running copy per screen, or nothing where there is no private place for its socket.
fn address() -> Option<PathBuf> {
    let folder = std::env::var_os("XDG_RUNTIME_DIR").filter(|f| !f.is_empty())?;
    let screen = std::env::var_os("WAYLAND_DISPLAY").or_else(|| std::env::var_os("DISPLAY")).unwrap_or_default();
    let mut name = OsString::from("voxel-");
    name.push(Path::new(&screen).file_name().unwrap_or_default());
    name.push(".sock");
    Some(Path::new(&folder).join(name))
}

/// True if a running copy took the request: a token for the focus, then the path.
fn hand_over(address: &Path, target: Option<&Path>) -> bool {
    let run = || -> std::io::Result<bool> {
        let mut s = UnixStream::connect(address)?;
        s.set_read_timeout(Some(Duration::from_secs(2)))?;
        let token = std::env::var_os("XDG_ACTIVATION_TOKEN").or_else(|| std::env::var_os("DESKTOP_STARTUP_ID")).unwrap_or_default();
        s.write_all(token.as_bytes())?;
        s.write_all(b"\0")?;
        s.write_all(target.map_or(&[][..], |t| t.as_os_str().as_bytes()))?;
        s.shutdown(std::net::Shutdown::Write)?;
        let mut answer = [0; 2];
        s.read_exact(&mut answer)?;
        Ok(&answer == b"ok")
    };
    run().unwrap_or(false)
}

fn listen(address: &Path) {
    let _ = std::fs::remove_file(address); // Left over: nothing answered on it.
    let Ok(server) = UnixListener::bind(address) else { return };
    std::thread::spawn(move || {
        for mut s in server.incoming().flatten() {
            let _ = s.set_read_timeout(Some(Duration::from_millis(500)));
            let mut data = Vec::new();
            if s.read_to_end(&mut data).is_err() || s.write_all(b"ok").is_err() {
                continue;
            }
            let Some(at) = data.iter().position(|&b| b == 0) else { continue }; // Only a test for a running copy.
            let target = OsString::from_vec(data.split_off((at + 1).min(data.len())));
            let token = String::from_utf8_lossy(&data[..at]).into_owned();
            voxel::post(move || {
                let w = show(Some(PathBuf::from(target)).filter(|t| !t.as_os_str().is_empty()));
                if !token.is_empty() {
                    w.win.set_startup_id(&token);
                }
                w.win.present();
            });
        }
    });
}

/// Opens a window on a folder, or on the folder of a file.
fn show(target: Option<PathBuf>) -> std::rc::Rc<Window> {
    match target {
        Some(t) if is_real(&t) && !t.is_dir() => Window::open_new(Some(voxel::ops::parent(&t).into()), Some(t)),
        folder => Window::open_new(folder, None),
    }
}

fn main() {
    let first = std::env::args_os().nth(1);
    match first.as_ref().and_then(|a| a.to_str()) {
        Some("--version") => return println!("Voxel {}", env!("CARGO_PKG_VERSION")),
        // The helper for administrator access. It has no window and talks to the one that started it.
        Some("--admin") => return voxel::admin::serve(),
        Some("--help" | "-h") => return println!("Usage: voxel [folder or file]\nAlso: recent:, starred:, network: and trash:"),
        _ => {}
    }
    // Started by another program that wants to show a file. Its request comes in over the session bus.
    let service = first.as_ref().is_some_and(|a| a == "--service");
    let target = first.filter(|_| !service).map(|a| {
        let text = a.to_string_lossy();
        if let Some(list) = [TRASH, RECENT, STARRED, NETWORK].into_iter().find(|l| l.trim_end_matches('/') == text.trim_end_matches('/')) {
            return PathBuf::from(list);
        }
        let path = glib::filename_from_uri(&text).map_or_else(|_| PathBuf::from(&a), |p| p.0);
        voxel::model::absolute(&std::env::current_dir().unwrap_or_default(), &path)
    });
    let address = address();
    if !service && address.as_ref().is_some_and(|a| hand_over(a, target.as_deref())) {
        return;
    }
    glib::set_prgname(Some("voxel")); // Links the window to voxel.desktop.
    glib::set_application_name("Voxel");
    if gtk::init().is_err() {
        eprintln!("Voxel needs a graphical desktop.");
        std::process::exit(1);
    }
    state(|s| *s = voxel::state::State::load());
    voxel::theme::start_with(voxel::theme::wants_light(&state(|s| s.theme.clone()), voxel::window::theme_changed));
    voxel::theme::load();
    let address = address.filter(|a| !service || UnixStream::connect(a).is_err());
    if let Some(address) = &address {
        listen(address);
    }
    if service {
        voxel::bus::serve();
        glib::timeout_add_local_once(Duration::from_secs(10), || if voxel::window::windows().is_empty() { gtk::main_quit() });
    } else {
        show(target);
    }
    voxel::desktop::watch_drives_later();
    glib::timeout_add_local_once(Duration::from_millis(1500), voxel::window::offer_unfinished);
    gtk::main();
    if let Some(address) = address {
        let _ = std::fs::remove_file(address);
    }
}
