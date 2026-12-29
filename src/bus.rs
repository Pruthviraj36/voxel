// SPDX-License-Identifier: GPL-3.0-or-later
//! Talks to other programs: "Show in folder" requests that come in, and notifications that go out.
use gtk::gio;
use gtk::glib::{self, ToVariant};
use std::cell::Cell;
use std::path::PathBuf;

const NAME: &str = "org.freedesktop.FileManager1";
const PATH: &str = "/org/freedesktop/FileManager1";
const XML: &str = "<node><interface name='org.freedesktop.FileManager1'>
<method name='ShowFolders'><arg type='as' direction='in'/><arg type='s' direction='in'/></method>
<method name='ShowItems'><arg type='as' direction='in'/><arg type='s' direction='in'/></method>
<method name='ShowItemProperties'><arg type='as' direction='in'/><arg type='s' direction='in'/></method>
</interface></node>";

thread_local! { static ON: Cell<bool> = const { Cell::new(false) } }

/// Answers when browsers and other apps want to show a file in its folder.
pub fn serve() {
    if ON.replace(true) { return }
    gio::bus_own_name(gio::BusType::Session, NAME, gio::BusNameOwnerFlags::NONE, |bus, _| {
        let Some(info) = gio::DBusNodeInfo::for_xml(XML).ok().and_then(|n| n.lookup_interface(NAME)) else { return };
        let done = bus.register_object(PATH, &info, |_, _, _, _, method, args, call| {
            if let Some((uris, token)) = args.get::<(Vec<String>, String)>() {
                let paths: Vec<PathBuf> = uris.iter().filter_map(|u| glib::filename_from_uri(u).ok()).map(|p| p.0).collect();
                let method = method.to_string();
                crate::post(move || crate::window::requested(&method, paths, &token));
            }
            call.return_value(None);
        }, |_, _, _, _, _| ().to_variant(), |_, _, _, _, _, _| false);
        if let Err(err) = done { glib::g_warning!("voxel", "{NAME}: {err}") }
    }, |_, _| {}, |_, _| {});
}

fn call(name: &'static str, path: &'static str, interface: &'static str, method: &'static str, args: Option<glib::Variant>) {
    gio::bus_get(gio::BusType::Session, gio::Cancellable::NONE, move |bus| {
        let Ok(bus) = bus else { return };
        bus.call(Some(name), path, interface, method, args.as_ref(), None, gio::DBusCallFlags::NONE, 3000, gio::Cancellable::NONE, |_| {});
    });
}

pub fn notify(title: &str, text: &str) {
    let hints = std::collections::HashMap::from([("desktop-entry".to_string(), "voxel".to_variant())]);
    let args = ("Voxel", 0u32, "voxel", title, text, Vec::<String>::new(), hints, -1i32).to_variant();
    call("org.freedesktop.Notifications", "/org/freedesktop/Notifications", "org.freedesktop.Notifications", "Notify", Some(args));
}

/// Lets the session notice new or removed service files.
pub fn refresh() {
    call("org.freedesktop.DBus", "/org/freedesktop/DBus", "org.freedesktop.DBus", "ReloadConfig", None);
}
