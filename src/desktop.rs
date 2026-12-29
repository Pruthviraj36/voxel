// SPDX-License-Identifier: GPL-3.0-or-later
//! Apps, terminals, drives and the wallpaper, through the desktop's own services.
use crate::ops::{base, parent, problem};
use gtk::gio::{self, prelude::*};
use gtk::glib;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn mime(path: &Path) -> String {
    use std::io::Read;
    let mut start = Vec::new();
    // Only look into real files: opening a pipe could wait forever.
    if path.is_file() {
        if let Ok(file) = std::fs::File::open(path) {
            let _ = file.take(4096).read_to_end(&mut start);
        }
    } else if path.is_dir() {
        return "inode/directory".into();
    }
    gio::content_type_guess(Some(path), &start).0.to_string()
}

pub fn apps_for(mime: &str) -> (Option<gio::AppInfo>, Vec<gio::AppInfo>) {
    let default = gio::AppInfo::default_for_type(mime, false);
    let mut out: Vec<gio::AppInfo> = default.iter().cloned().collect();
    let mut rest = gio::AppInfo::all();
    rest.retain(|a| a.should_show());
    rest.sort_by_key(|a| a.name().to_lowercase());
    for app in gio::AppInfo::all_for_type(mime).into_iter().chain(rest) {
        if !out.iter().any(|a| a.id() == app.id()) {
            out.push(app);
        }
    }
    (default, out)
}

pub fn uri(path: &Path) -> String {
    glib::filename_to_uri(path, None).map(|u| u.to_string()).unwrap_or_default()
}

pub fn open(path: &Path) -> Result<(), glib::Error> {
    let kind = mime(path);
    match gio::AppInfo::default_for_type(&kind, false) {
        Some(app) => launch(&app, &[path.to_path_buf()]),
        None => gio::AppInfo::launch_default_for_uri(&uri(path), context().as_ref()),
    }
}

pub fn launch(app: &gio::AppInfo, paths: &[PathBuf]) -> Result<(), glib::Error> {
    let uris: Vec<String> = paths.iter().map(|p| uri(p)).collect();
    app.launch_uris(&uris.iter().map(String::as_str).collect::<Vec<_>>(), context().as_ref())
}

/// Lets the desktop give the focus to the app that is started.
fn context() -> Option<gio::AppLaunchContext> {
    use gtk::prelude::*;
    gtk::gdk::Display::default().and_then(|d| d.app_launch_context()).map(|c| c.upcast())
}

fn spawn(command: &mut Command) -> io::Result<()> {
    use std::os::unix::process::CommandExt;
    let mut child = command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).process_group(0).spawn()?;
    std::thread::spawn(move || child.wait()); // Collects its exit, so that no dead process stays.
    Ok(())
}

/// Makes a shell script from the command of a menu action: %f is a file, %F are all files, %n is the name,
/// %d is the folder and %% is a percent sign. File names never become part of the script, so they cannot act as commands.
pub fn action_script(command: &str) -> String {
    let (mut out, mut quote, mut chars) = (String::new(), ' ', command.chars());
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote != '\'' => { out.push(c); out.extend(chars.next()); }
            '\'' | '"' if quote == ' ' => { quote = c; out.push(c) }
            '\'' | '"' if quote == c => { quote = ' '; out.push(c) }
            '%' => {
                let word = match chars.next() {
                    Some('f') => "$1",
                    Some('F') => if quote == ' ' { "$@" } else { "$*" },
                    Some('n') => "${1##*/}",
                    Some('d') => "$PWD",
                    Some('%') => { out.push('%'); continue }
                    other => { out.push('%'); out.extend(other); continue }
                };
                match quote { ' ' => out += &format!("\"{word}\""), '"' => out += word, _ => out += &format!("'\"{word}\"'") }
            }
            _ => out.push(c),
        }
    }
    out
}

/// Runs a menu action. A command for single files runs once for each of them.
pub fn run_action(command: &str, terminal_too: bool, folder: &Path, chosen: &[PathBuf]) -> io::Result<()> {
    let script = action_script(command);
    let single = (command.contains("%f") || command.contains("%n")) && !command.contains("%F");
    let sets: Vec<&[PathBuf]> = if single && !chosen.is_empty() { chosen.chunks(1).collect() } else { vec![chosen] };
    for set in sets {
        if terminal_too {
            let script = format!("{script}\nprintf '\\nDone. Press Enter to close. '; read -r _");
            let mut all: Vec<&std::ffi::OsStr> = vec!["sh".as_ref(), "-c".as_ref(), script.as_ref(), "sh".as_ref()];
            all.extend(set.iter().map(|p| p.as_os_str()));
            terminal(folder, &all)?;
        } else {
            spawn(Command::new("sh").arg("-c").arg(&script).arg("sh").args(set).current_dir(folder))?;
        }
    }
    Ok(())
}

/// The address that shows an archive as a folder.
pub fn archive_address(path: &Path) -> String {
    let escape = |t: &str| glib::Uri::escape_string(t, None, false).to_string();
    format!("archive://{}", escape(&escape(&uri(path))))
}

/// Opens a terminal in a folder, optionally running a program in it.
pub fn terminal(folder: &Path, command: &[&std::ffi::OsStr]) -> io::Result<()> {
    let own = std::env::var("TERMINAL").unwrap_or_default();
    for name in [own.as_str(), "ptyxis", "kgx", "gnome-terminal", "konsole", "kitty", "alacritty", "foot",
                 "xfce4-terminal", "x-terminal-emulator", "xterm"] {
        if name.is_empty() || glib::find_program_in_path(name).is_none() {
            continue;
        }
        let mut c = Command::new(name);
        c.current_dir(folder);
        match name {
            "ptyxis" => { c.args(["--new-window", "-d"]).arg(folder); }
            "gnome-terminal" | "kgx" => {
                let mut arg = std::ffi::OsString::from("--working-directory=");
                arg.push(folder);
                c.arg(arg);
            }
            _ => {}
        }
        if !command.is_empty() {
            c.arg(match name {
                "xfce4-terminal" => "-x",
                "konsole" | "alacritty" | "xterm" | "x-terminal-emulator" => "-e",
                _ => "--",
            }).args(command);
        }
        return spawn(&mut c);
    }
    Err(problem("No terminal app was found"))
}

/// Starts a program or script that is marked as executable.
pub fn run(path: &Path) -> io::Result<()> {
    if std::fs::read(path)?.starts_with(b"#!") { // Its output would be lost without a terminal.
        let script = "\"$0\"; echo; echo \"Press Enter to close\"; read x";
        return terminal(parent(path), &["sh".as_ref(), "-c".as_ref(), script.as_ref(), path.as_os_str()]);
    }
    spawn(Command::new(path).current_dir(parent(path)))
}

pub fn set_wallpaper(path: &Path) -> Result<(), String> {
    let name = "org.gnome.desktop.background";
    let known = gio::SettingsSchemaSource::default().and_then(|s| s.lookup(name, true));
    if known.is_none() {
        return Err("This desktop has no wallpaper setting that Voxel knows".into());
    }
    let settings = gio::Settings::new(name);
    for key in ["picture-uri", "picture-uri-dark"] {
        settings.set_string(key, &uri(path)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

pub fn is_default() -> bool {
    gio::AppInfo::default_for_type("inode/directory", false).and_then(|a| a.id()).is_some_and(|id| id == "voxel.desktop")
}

/// Makes Voxel the file manager that other apps use, or goes back to the one the system came with.
pub fn make_default(on: bool) -> Result<(), String> {
    let service = glib::user_data_dir().join("dbus-1/services/org.freedesktop.FileManager1.service");
    let ours = |text: &str| text.starts_with("# Made by Voxel");
    let old = std::fs::read_to_string(&service).ok();
    if on {
        gio::DesktopAppInfo::new("voxel.desktop").ok_or("Voxel is not installed yet")?
            .set_as_default_for_type("inode/directory").map_err(|e| e.to_string())?;
        // Lets "Show in folder" in other apps start Voxel. Someone else's file stays as it is.
        if old.as_deref().is_none_or(ours) {
            let exe = std::env::current_exe().map_err(|e| e.to_string())?;
            let text = format!("# Made by Voxel\n[D-BUS Service]\nName=org.freedesktop.FileManager1\nExec=\"{}\" --service\n", exe.display());
            std::fs::create_dir_all(parent(&service)).and_then(|()| std::fs::write(&service, text)).map_err(|e| e.to_string())?;
        }
        crate::bus::serve();
    } else {
        gio::AppInfo::reset_type_associations("inode/directory");
        if old.as_deref().is_some_and(ours) {
            std::fs::remove_file(&service).map_err(|e| e.to_string())?;
        }
    }
    crate::bus::refresh();
    Ok(())
}

// --- Scripts, mail and disks ----------------------------------------------

/// Folders with the user's own programs for the menu. Those for Nautilus work as well.
pub fn script_folders() -> [PathBuf; 2] {
    [glib::user_data_dir().join("voxel/scripts"), glib::user_data_dir().join("nautilus/scripts")]
}

/// Programs and folders in a script folder, in order.
pub fn scripts(folder: &Path) -> Vec<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut out: Vec<PathBuf> = std::fs::read_dir(folder).into_iter().flatten().flatten().map(|i| i.path()).filter(|p| {
        !base(p).to_string_lossy().starts_with('.') && std::fs::metadata(p).is_ok_and(|m| m.is_dir() || m.permissions().mode() & 0o111 != 0)
    }).collect();
    out.sort_by_key(|p| base(p).to_string_lossy().to_lowercase());
    out
}

/// Runs a script on files, in the way that Nautilus does it.
pub fn run_script(script: &Path, folder: &Path, chosen: &[PathBuf]) -> io::Result<()> {
    let real = folder.starts_with("/");
    let here = if real { folder.to_path_buf() } else { glib::home_dir() };
    let lines = |out: &mut std::ffi::OsString, text: &std::ffi::OsStr| { out.push(text); out.push("\n") };
    let (mut paths, mut uris) = (std::ffi::OsString::new(), std::ffi::OsString::new());
    for p in chosen {
        lines(&mut paths, p.as_os_str());
        lines(&mut uris, uri(p).as_ref());
    }
    let place = if real { uri(folder) } else { folder.to_string_lossy().into_owned() };
    spawn(Command::new(script).args(chosen.iter().map(|p| p.strip_prefix(&here).unwrap_or(p))).current_dir(&here)
        .env("NAUTILUS_SCRIPT_SELECTED_FILE_PATHS", paths).env("NAUTILUS_SCRIPT_SELECTED_URIS", uris)
        .env("NAUTILUS_SCRIPT_CURRENT_URI", place))
}

pub fn has(program: &str) -> bool {
    glib::find_program_in_path(program).is_some()
}

/// Starts a new message with files attached, in the user's mail app.
pub fn mail(paths: &[PathBuf]) -> io::Result<()> {
    let mut c = Command::new("xdg-email");
    for p in paths { c.arg("--attach").arg(p); }
    spawn(&mut c)
}

/// Opens the desktop's window that sends files by Bluetooth and asks for the device.
pub fn bluetooth(paths: &[PathBuf]) -> io::Result<()> {
    let tool = ["bluetooth-sendto", "blueman-sendto"].into_iter().find(|t| has(t))
        .ok_or_else(|| crate::ops::problem("Please install gnome-bluetooth-sendto or blueman first"))?;
    spawn(Command::new(tool).args(paths))
}

/// The device of a mounted or known drive, such as /dev/sdb1.
pub fn device(place: &Path) -> Option<String> {
    let name = place.to_string_lossy().trim_start_matches("volume:").to_string();
    MONITOR.with(|m| m.volumes().into_iter().find(|v| {
        v.name() == name || v.get_mount().and_then(|m| m.root().path()).as_deref() == Some(place)
    })).and_then(|v| v.identifier("unix-device")).map(|d| d.to_string())
}

/// Opens the desktop's program for formatting and checking drives.
pub fn disks(device: &str) -> io::Result<()> {
    spawn(Command::new("gnome-disks").args(["--block-device", device]))
}

/// Computers and shares in the network, as (name, address). Slow, so not for the main thread.
pub fn network() -> Result<Vec<(String, String)>, String> {
    let list = gio::File::for_uri(crate::model::NETWORK)
        .enumerate_children("standard::name,standard::display-name,standard::target-uri", gio::FileQueryInfoFlags::NONE, gio::Cancellable::NONE)
        .map_err(|e| e.message().to_string())?;
    Ok(list.clone().flatten().map(|info| {
        let target = info.attribute_string("standard::target-uri").map(|t| t.to_string());
        (info.display_name().to_string(), target.unwrap_or_else(|| list.child(&info).uri().to_string()))
    }).collect())
}

// --- Drives ---------------------------------------------------------------

#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub name: String,
    pub icon: &'static str,
    /// A folder, the trash, or "volume:NAME" for a drive that is not mounted.
    pub path: PathBuf,
    pub share: Option<f64>,
    pub removable: bool,
    /// The colour of the icon, if it is a special one.
    pub tint: Option<u32>,
}

impl Place {
    pub fn folder(name: String, icon: &'static str, path: PathBuf) -> Place {
        Place { name, icon, path, share: None, removable: false, tint: None }
    }
}

thread_local! {
    static MONITOR: gio::VolumeMonitor = gio::VolumeMonitor::get();
}

/// Calls `action` whenever a drive comes or goes.
pub fn watch_drives(action: impl Fn() + Clone + 'static) {
    MONITOR.with(|m| {
        let (a, b, c, d) = (action.clone(), action.clone(), action.clone(), action);
        m.connect_mount_added(move |_, _| a());
        m.connect_mount_removed(move |_, _| b());
        m.connect_volume_added(move |_, _| c());
        m.connect_volume_removed(move |_, _| d());
    });
}

/// Mounted drives and network folders, then drives that could be mounted.
/// `full` also asks the desktop, which takes a moment the first time.
pub fn drives(full: bool) -> Vec<Place> {
    let mut out: Vec<Place> = Vec::new();
    for path in crate::trash::mounts() {
        if path.starts_with("/boot") || path.starts_with("/efi") || out.iter().any(|p| p.path == path) {
            continue;
        }
        let name = if path == Path::new("/") { "File System".into() } else { base(&path).to_string_lossy().into_owned() };
        out.push(Place { share: crate::model::usage(&path).map(|u| u.share), ..Place::folder(name, "disk_drive", path) });
    }
    if out.is_empty() {
        out.push(Place::folder("File System".into(), "disk_drive", "/".into()));
    }
    out.sort_by(|a, b| a.path.cmp(&b.path));
    if !full {
        return out;
    }
    MONITOR.with(|monitor| {
        for mount in monitor.mounts() {
            let Some(path) = mount.root().path() else { continue };
            let network = !mount.root().is_native();
            match out.iter_mut().find(|p| p.path == path) {
                Some(place) => {
                    place.name = mount.name().to_string();
                    place.icon = "external_drive";
                    place.removable = mount.can_unmount();
                }
                None => out.push(Place {
                    removable: mount.can_unmount(),
                    ..Place::folder(mount.name().to_string(), if network { "network_drive" } else { "external_drive" }, path)
                }),
            }
        }
        for volume in monitor.volumes() {
            if volume.get_mount().is_none() && volume.can_mount() {
                out.push(Place::folder(volume.name().to_string(), "external_drive", format!("volume:{}", volume.name()).into()));
            }
        }
    });
    out
}

type Done<T> = Box<dyn FnOnce(Result<T, String>)>;

/// Hides errors that the user has already seen or caused.
fn plain(err: glib::Error) -> String {
    if err.matches(gio::IOErrorEnum::FailedHandled) || err.matches(gio::IOErrorEnum::Cancelled) {
        String::new()
    } else {
        err.message().to_string()
    }
}

pub fn mount(window: &impl IsA<gtk::Window>, place: &Path, done: Done<PathBuf>) {
    let name = place.to_string_lossy().trim_start_matches("volume:").to_string();
    let volume = MONITOR.with(|m| m.volumes().into_iter().find(|v| v.name() == name));
    let Some(volume) = volume else { return done(Err("The drive is gone".into())) };
    let after = volume.clone();
    volume.mount(gio::MountMountFlags::NONE, Some(&gtk::MountOperation::new(Some(window))), gio::Cancellable::NONE, move |r| {
        done(r.map_err(plain).and_then(|()| {
            after.get_mount().and_then(|m| m.root().path()).ok_or_else(|| "The drive has no folder".into())
        }));
    });
}

/// Unmounts a drive or network folder, and ejects the drive if asked and possible.
pub fn unmount(window: &impl IsA<gtk::Window>, path: &Path, eject: bool, done: Done<()>) {
    let mount = MONITOR.with(|m| m.mounts().into_iter().find(|m| m.root().path().as_deref() == Some(path)));
    let Some(mount) = mount else { return done(Err("The drive is not mounted".into())) };
    let ask = gtk::MountOperation::new(Some(window));
    let end = move |r: Result<(), glib::Error>| done(r.map_err(plain));
    if eject && mount.can_eject() {
        mount.eject_with_operation(gio::MountUnmountFlags::NONE, Some(&ask), gio::Cancellable::NONE, end);
    } else {
        mount.unmount_with_operation(gio::MountUnmountFlags::NONE, Some(&ask), gio::Cancellable::NONE, end);
    }
}

/// Connects to a network address. The desktop asks for a login if it needs one.
pub fn connect(window: &impl IsA<gtk::Window>, address: &str, done: Done<PathBuf>) {
    let file = gio::File::for_uri(address);
    let after = file.clone();
    file.mount_enclosing_volume(gio::MountMountFlags::NONE, Some(&gtk::MountOperation::new(Some(window))),
                                gio::Cancellable::NONE, move |r| {
        match r {
            Err(err) if !err.matches(gio::IOErrorEnum::AlreadyMounted) => done(Err(plain(err))),
            _ => folder_of(after, 20, done),
        }
    });
}

/// The local folder can appear a moment after the connection, so try a few times.
fn folder_of(file: gio::File, tries: u32, done: Done<PathBuf>) {
    match file.path() {
        Some(path) if path.is_dir() => done(Ok(path)),
        _ if tries == 0 => done(Err("Connected, but it has no local folder".into())),
        _ => {
            glib::timeout_add_local_once(std::time::Duration::from_millis(150), move || folder_of(file, tries - 1, done));
        }
    }
}

/// Starts watching for drives once the first window is on the screen.
pub fn watch_drives_later() {
    glib::timeout_add_local_once(std::time::Duration::from_millis(200), || {
        if is_default() { crate::bus::serve() }
        watch_drives(|| crate::window::windows().iter().for_each(|w| w.refresh_places(true)));
    });
}
