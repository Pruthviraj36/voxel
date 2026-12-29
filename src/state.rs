// SPDX-License-Identifier: GPL-3.0-or-later
//! The saved settings.
use crate::model::KINDS;
use gtk::glib;
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// How a folder is shown.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Look { pub mode: String, pub sort: String, pub invert: bool, pub group: String }

/// A search that is kept in the sidebar.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Search { pub name: String, pub folder: String, pub query: String, pub inside: bool, pub days: i64, pub least: u64 }

/// A command that the user added to the menu.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(default)]
pub struct Action { pub name: String, pub command: String, pub patterns: String, pub files: bool, pub folders: bool, pub terminal: bool }

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct State {
    pub bookmarks: Vec<String>,
    pub recent: Vec<String>,
    pub closed: Vec<String>,
    pub servers: Vec<String>,
    pub tabs: Vec<String>,
    pub kinds: Vec<String>,
    pub mode: String,
    pub sort: String,
    pub invert: bool,
    /// Headings in the list: "", "name", "type", "time" or "size".
    pub group: String,
    pub searches: Vec<Search>,
    pub actions: Vec<Action>,
    /// File jobs wait for each other.
    pub queue: bool,
    pub thumb: i32,
    pub line: i32,
    pub date: bool,
    pub size: bool,
    #[serde(rename = "type")]
    pub kind: bool,
    pub hidden: bool,
    pub depth: u32,
    pub filter: bool,
    pub details: bool,
    pub sidebar: bool,
    pub left: i32,
    pub right: i32,
    pub window: (i32, i32),
    pub single: bool,
    pub folders_first: bool,
    pub confirm: bool,
    pub reopen: bool,
    pub classic: bool,
    /// More columns of the list: owner, group, mode, created and accessed.
    pub columns: Vec<String>,
    /// What the size column shows for folders: "", "items" or "size".
    pub folders: String,
    /// Folders can be expanded in the list.
    pub tree: bool,
    /// Typing starts a search, instead of using Blender's single letter shortcuts.
    pub typing: bool,
    /// Folders open when files are held over them.
    pub spring: bool,
    pub starred: Vec<String>,
    /// Paths and the number of their label.
    pub labels: std::collections::BTreeMap<String, u8>,
    /// Every folder remembers its own view, in `views`. The others use the view above.
    pub own_views: bool,
    pub views: std::collections::BTreeMap<String, Look>,
    /// Shows what Git says about files.
    pub git: bool,
    /// Whether the folder tree is open, and the height of the terminal panel.
    pub folder_tree: bool,
    pub terminal: i32,
    /// Compares every copy with its original.
    pub verify: bool,
    /// Keeps an index of the names in the home folder.
    pub indexed: bool,
    /// "dark", "light", or "system" for the same as the desktop.
    pub theme: String,
    /// Colours and icons of single folders.
    pub faces: std::collections::BTreeMap<String, crate::faces::Face>,
}

impl Default for State {
    fn default() -> Self {
        State {
            bookmarks: vec![], recent: vec![], closed: vec![], servers: vec![], tabs: vec![],
            kinds: KINDS.iter().map(|k| k.0.to_string()).collect(), mode: "list".into(), sort: "name".into(),
            invert: false, group: String::new(), searches: vec![], actions: vec![], queue: false, thumb: 96, line: 20, date: true, size: true, kind: false, hidden: false, depth: 0,
            filter: true, details: true, sidebar: true, left: 264, right: 290, window: (1180, 700),
            single: false, folders_first: true, confirm: true, reopen: false, classic: false,
            columns: vec![], folders: "items".into(), tree: false, typing: false, spring: true, starred: vec![], labels: Default::default(),
            own_views: true, views: Default::default(), git: true, folder_tree: false, terminal: 220,
            verify: false, indexed: true, theme: "dark".into(), faces: Default::default(),
        }
    }
}

pub fn file() -> PathBuf {
    glib::user_config_dir().join("voxel/state.json")
}

impl State {
    /// Reads settings one by one, so that a single bad value does not reset the rest.
    pub fn parse(text: &str) -> State {
        let mut good = serde_json::to_value(State::default()).unwrap_or_default();
        if let Ok(serde_json::Value::Object(saved)) = serde_json::from_str(text) {
            for (key, value) in saved {
                let mut next = good.clone();
                next[&key] = value;
                if serde_json::from_value::<State>(next.clone()).is_ok() {
                    good = next;
                }
            }
        }
        let mut s: State = serde_json::from_value(good).unwrap_or_default();
        if !["list", "columns", "thumbs"].contains(&s.mode.as_str()) {
            s.mode = "list".into();
        }
        s.views.retain(|_, l| ["list", "columns", "thumbs"].contains(&l.mode.as_str()));
        s.thumb = s.thumb.clamp(32, 256);
        s.line = s.line.clamp(18, 34);
        s.depth = s.depth.min(3);
        s.left = s.left.clamp(210, 460);
        s.right = s.right.clamp(210, 460);
        s.terminal = s.terminal.clamp(80, 1200);
        s
    }

    pub fn load() -> State {
        // The settings of the Python version, from before the app was renamed, are a good start.
        let old = glib::user_config_dir().join("blender-files/state.json");
        State::parse(&fs::read_to_string(file()).or_else(|_| fs::read_to_string(old)).unwrap_or_default())
    }

    pub fn look(&self, folder: &std::path::Path) -> Look {
        let own = if self.own_views { self.views.get(&*folder.to_string_lossy()) } else { None };
        own.cloned().unwrap_or_else(|| Look { mode: self.mode.clone(), sort: self.sort.clone(), invert: self.invert, group: self.group.clone() })
    }

    /// Makes this the view of all folders that have none of their own.
    pub fn share_look(&mut self, look: Look) {
        (self.mode, self.sort, self.invert, self.group) = (look.mode, look.sort, look.invert, look.group);
    }

    /// Changes how a folder is shown, or all of them if they share one view.
    pub fn set_look(&mut self, folder: &std::path::Path, change: impl FnOnce(&mut Look)) {
        let mut look = self.look(folder);
        change(&mut look);
        if !self.own_views {
            self.share_look(look);
        } else if look == (Look { mode: self.mode.clone(), sort: self.sort.clone(), invert: self.invert, group: self.group.clone() }) {
            self.views.remove(&*folder.to_string_lossy());
        } else {
            self.views.insert(folder.to_string_lossy().into_owned(), look);
        }
    }

    /// Keeps stars, labels and views on items that got another path.
    pub fn moved(&mut self, from: &std::path::Path, to: &std::path::Path) -> bool {
        let follow = |old: &str| -> Option<String> {
            let rest = std::path::Path::new(old).strip_prefix(from).ok()?;
            let new = if rest.as_os_str().is_empty() { to.to_path_buf() } else { to.join(rest) };
            new.into_os_string().into_string().ok()
        };
        let mut any = false;
        for star in &mut self.starred {
            if let Some(new) = follow(star) { (*star, any) = (new, true) }
        }
        let labels: Vec<_> = self.labels.keys().filter_map(|k| follow(k).map(|new| (k.clone(), new))).collect();
        for (old, new) in labels {
            if let Some(label) = self.labels.remove(&old) { self.labels.insert(new, label); }
            any = true;
        }
        let views: Vec<_> = self.views.keys().filter_map(|k| follow(k).map(|new| (k.clone(), new))).collect();
        for (old, new) in views {
            if let Some(look) = self.views.remove(&old) { self.views.insert(new, look); }
            any = true;
        }
        let faces: Vec<_> = self.faces.keys().filter_map(|k| follow(k).map(|new| (k.clone(), new))).collect();
        for (old, new) in faces {
            if let Some(face) = self.faces.remove(&old) { self.faces.insert(new, face); }
            any = true;
        }
        any
    }

    pub fn save(&self) -> std::io::Result<()> {
        let (path, temp) = (file(), file().with_extension("new"));
        fs::create_dir_all(crate::ops::parent(&path))?;
        fs::write(&temp, serde_json::to_vec_pretty(self)?)?;
        fs::rename(temp, path)
    }
}
