# Voxel

A fast, standalone file manager for Linux that looks like Blender's file browser. It is written in Rust with GTK 3,
starts in a fraction of a second, and does everything with files that a desktop needs, from copying to Git status.

| Dark | Light |
|---|---|
| ![Thumbnails and folder icons in the dark theme](docs/dark.png) | ![Split view in the light theme](docs/light.png) |

## Contents

1. [Install](#1-install)
2. [First steps](#2-first-steps)
3. [The window](#3-the-window)
4. [Views, sorting and filters](#4-views-sorting-and-filters)
5. [Moving around](#5-moving-around)
6. [Working with files](#6-working-with-files)
7. [Safe copies: compare, resume, queue](#7-safe-copies-compare-resume-queue)
8. [Search](#8-search)
9. [Organize: stars, labels, tags, folder icons](#9-organize-stars-labels-tags-folder-icons)
10. [Previews and pictures](#10-previews-and-pictures)
11. [Archives, large files and checksums](#11-archives-large-files-and-checksums)
12. [Compare and synchronize](#12-compare-and-synchronize)
13. [Sending files](#13-sending-files)
14. [Drives and network](#14-drives-and-network)
15. [Terminal, Git, scripts and own commands](#15-terminal-git-scripts-and-own-commands)
16. [Administrator access](#16-administrator-access)
17. [Preferences](#17-preferences)
18. [Keyboard shortcuts](#18-keyboard-shortcuts)
19. [Where Voxel keeps its data](#19-where-voxel-keeps-its-data)
20. [Problems and answers](#20-problems-and-answers)
21. [Build from source](#21-build-from-source)
22. [Speed](#22-speed)
23. [Licence](#23-licence)

## 1. Install

You need a 64-bit PC (amd64) with Ubuntu 26.04, or another Debian-based system with glibc 2.43 or newer.

**Step 1.** Download `voxel_2.7.0_amd64.deb` from the
[latest release](https://github.com/Pruthviraj36/voxel/releases/latest). With the GitHub command line tool:

    gh release download v2.7.0 --repo Pruthviraj36/voxel --pattern '*.deb'

**Step 2.** Install it from the folder with the download. The `./` is important, because it tells `apt` that this is a file:

    sudo apt install ./voxel_2.7.0_amd64.deb

**Step 3.** Open **Voxel** from the app menu, or run:

    voxel                  # the home folder
    voxel ~/Pictures       # a certain folder
    voxel photo.jpg        # the folder of a file, with the file selected
    voxel trash:           # also recent:, starred: and network:

**Step 4 (optional).** Make it the default file manager with Menu > Preferences > **Make Voxel the default file manager**.
Folders then open in Voxel, and "Show in folder" in browsers and other apps does too. The same button turns it off again.

**Step 5 (optional).** `apt` normally installs the recommended extras. This is what they are for, and Voxel works without them:

| Package                                                                | What it adds                                                 |
| ---------------------------------------------------------------------- | ------------------------------------------------------------ |
| `ffmpeg`                                                               | Video previews, album art, details of music and videos       |
| `poppler-utils`                                                        | PDF previews                                                 |
| `gvfs`, `gvfs-backends`                                                | Network folders, phones, and archives that open like folders |
| `udisks2`                                                              | Mounting and ejecting drives                                 |
| `libvte-2.91-0`                                                        | The terminal panel                                           |
| `gstreamer1.0-gtk3`, `gstreamer1.0-plugins-good`, `gstreamer1.0-libav` | Playing music and videos                                     |
| `pkexec`                                                               | Administrator access                                         |
| `git`                                                                  | Git status                                                   |
| `gnome-bluetooth-sendto` or `blueman`                                  | Sending by Bluetooth                                         |

**Update:** install the newer `.deb` in the same way. Your settings stay. The [change log](CHANGELOG.md) lists what is new.
**Remove:** `sudo apt remove voxel`. Section 19 lists the settings that stay behind.

## 2. First steps

1. Double-click a folder to open it, and a file to open it in its usual app. Alt+Left goes back, and Backspace goes to the parent folder.
2. Click selects one item. Ctrl+click adds one, Shift+click selects a range, and dragging over empty space selects a group.
3. Right-click an item for everything you can do with it. Right-click empty space for the folder itself.
4. Ctrl+C, Ctrl+X and Ctrl+V copy, cut and paste. **Ctrl+Z takes back** almost any change.
5. Space shows a large preview. The arrow keys go on to other files.
6. Press F1 for all shortcuts, F10 for the menu, and Ctrl+, for the preferences.

Voxel uses some single letters as shortcuts, as Blender does: I makes a new folder, X moves to the trash, H shows hidden files,
N shows the details and T the sidebar. If you prefer that typing starts a search, turn on **Typing starts a search** in Preferences.

## 3. The window

- **Top bar:** back, forward, parent folder and refresh, then the path, the search field, new folder, the three views, the filter,
  split view, details and the menu. It is also the title bar, so its gaps move the window.
- **Path:** click a part to go there. Ctrl+L turns it into a text field that suggests folders while you type.
- **Sidebar (T):** bookmarks, system folders, a folder tree, drives with their free space, recent folders, labels and saved searches.
  Click a heading to fold a card, and drag the edge to change the width.
- **Details (N):** a preview, the facts about the selected file, and its permissions. For photos, music and videos also things
  such as the camera, the artist or the length.
- **Status line:** the number and size of the selected items, the Git branch, free space, and a slider for the row or thumbnail size.
- **Job rows** appear above the status line while files are copied, with progress, time left, **Pause** and cancel.

**Tabs:** Ctrl+T opens one, Ctrl+W or a middle click closes it, and Ctrl+Shift+T brings it back. Ctrl+Tab and Alt+1 to Alt+9
switch. Tabs can be sorted by dragging, and dropping a folder next to them opens it in a new tab.

**Split view (F3):** two folders side by side, each with its own tabs and history. F6 switches sides, Shift+F5 copies the
selection to the other side, and Shift+F6 moves it.

**Several windows:** Ctrl+N opens another one. F11 fills the screen.

## 4. Views, sorting and filters

**Three views:** the list (Ctrl+1), short columns (Ctrl+2) and thumbnails (Ctrl+3). Ctrl+Plus and Ctrl+Minus change the size,
and so do Ctrl with the mouse wheel and a pinch on the touchpad.

The small arrow beside the view buttons opens the **Display Settings**:

- **Columns:** size, date, type, created, accessed, owner, group and permissions. Click a heading in the list to sort by it,
  and again to reverse the order.
- **Folders Show:** nothing, the number of items, or the real size of everything inside. Voxel counts in the background, and
  sorting by size then uses the real size.
- **Expandable Folders:** folders open inside the list with an arrow, or with the Right and Left keys.
- **Recursions:** shows the content of subfolders in one flat list, up to three levels deep.
- **Sort By** name, extension, date or size, and **Reverse Sorting**.
- **Group By** name, type, date or size, with headings such as "Today" or "Over 1 GB".
- **Use This View for All Folders:** normally every folder remembers its own view and order. This makes them all the same.

The **filter** button turns the filter on and off. The arrow beside it sets it: kinds of files, the age, the size, hidden files,
and **Search Inside Files** (see [Search](#8-search)).

## 5. Moving around

- **Bookmarks:** Ctrl+D or the + on the card keeps the open folder. Drag a folder onto the card to add it, and drag bookmarks
  to sort them.
- **Recent Files, Starred, Network and Trash** are places in the sidebar.
- **Folder tree:** open the Folders card. It follows the folder that you look at.
- **Several tabs at the next start:** turn on **Reopen the last tabs when starting** in Preferences.
- **Open in:** a middle click or Ctrl+Enter opens a folder in a new tab, and Shift+Enter in a new window.

## 6. Working with files

**Copy and move.** Use the clipboard, **Copy To** and **Move To** in the menu, the split view, or dragging. Ctrl+Shift+V pastes
links instead of copies, and Shift+D makes a duplicate in the same folder. If a name exists already, Voxel shows both files and
asks: replace, keep both, skip or, for folders, merge. A replaced file goes to the trash.

**Drag and drop** works inside Voxel and with other apps. Hold **Ctrl** to copy, **Shift** to move and **Alt** to be asked. Drop
onto folders, tabs, parts of the path or the sidebar. Folders and tabs open while you hold files over them, and lists scroll at
their edges. Text or pictures from other apps become new files.

**New files and folders.** Ctrl+Shift+N makes a folder. Right-click empty space > New for a text file or one of your templates,
which are the files in your Templates folder. Ctrl+G puts the selected items into a new folder. Ctrl+V with text or a picture in the
clipboard saves it as a file.

**Rename.** F2 renames one item in place. With **several items selected**, F2 opens a dialog with a live preview of all new names:

| You type | It becomes |
|---|---|
| `{name}` | The old name, after Find and Replace |
| `{n}`, `{n:03}` | A number: 1, 2, 3 or 001, 002, 003 |
| `{date}`, `{folder}` | The date of the file, the name of its folder |
| `{artist}` `{title}` `{album}` `{track}` `{year}` | From music and videos |
| `{taken}` | The time that a photo was taken |

*Example:* `Holiday {n:03}` turns 40 photos into `Holiday 001.jpg` to `Holiday 040.jpg`. Find and Replace also accepts regular
expressions, where `$1` is the first group, and names can be changed to lower case, UPPER CASE or Title Case. The ending stays.

**Delete.** Delete or X moves items to the trash. Open Trash in the sidebar to restore them. Shift+Delete deletes for good,
after a question, and cannot be undone.

**Undo.** Ctrl+Z and Ctrl+Shift+Z work for copying, moving, renaming, new files, the trash, archives and picture tools.
They do not bring back what was deleted for good, and do not change permissions back.

**Open With** lists your apps and can remember one for the file type. **Run as Program** starts files that are marked as programs.

**Properties (Alt+Enter)** shows sizes, dates and checksums, and changes the permissions, also for everything inside a folder.

**Find Duplicate Files** in the menu looks for files with exactly the same content, below the open folder. It shows them in sets
and tells how much space the extra copies take. **Select Copies** selects all but one of each set, so that you can check them and
press Delete.

## 7. Safe copies: compare, resume, queue

**Compare copies with their originals.** Turn this on in Preferences. After each file, Voxel makes the drive write everything,
reads the copy back and compares it with the original, byte by byte. If they differ, the bad copy is deleted and you are told.
This is worth it for USB drives and backups. It takes longer, because everything is read again.

**Go on after a break.** If a USB drive is pulled out, the network fails, a drive fills up, or the computer loses power, the copy
is not lost:

1. A row appears above the status line: *Copying 12 items to "Backup" was cut off*. After a crash it appears at the next start.
2. Connect the drive or the server again, or make some room.
3. Press **Resume**. Files that arrived are left alone. A file of 32 MB or more continues where it stopped, and Voxel first checks
   that the part which is there really matches. A smaller file starts again, and Voxel may ask what to do with its first half.
   After a full drive, the file that did not fit starts again too.
4. Or press **Discard**. This forgets the job and deletes the half file.

Until a large file is complete, it has a hidden name such as `.voxel-….part`, so you never mistake half a file for a whole one.
Breaks are written down for copies that run longer than two seconds, and not for administrator windows. If you cancel a copy
yourself, its half file is removed at once.

**One after another.** Turn on **Run copy and move jobs one after another** in Preferences to give slow drives one job at a time.
Waiting jobs have the buttons **Earlier** and **Start Now**.

## 8. Search

**In the open folder:** press Ctrl+F or / and type. The list shows only matching names. `*` and `?` stand for any text and any
letter, as in `*.jpg`.

**In subfolders too:** press Enter.

**In the whole home folder, while typing:** press **Ctrl+Shift+F**. The best matches come first: exact names, then names that start
with your words, then the rest. Click a heading to sort them in another way.

This uses an **index** of all file names. Voxel makes it in the background when you first need it, which took 2.5 seconds for a
million files on the test computer, and then only reads folders that changed. The index leaves out hidden files, knows names and
not contents, and stays on your computer in a file that only you can read. While hidden files are shown, Voxel searches without it.
Turn it off in Preferences with **Remember the file names in the home folder**, which also deletes it.

**Inside files:** turn on Search Inside Files in the filter settings, type a word and press Enter. Text files that contain it appear.

**By tag or rating:** `tag:work` finds that tag, and `rating:3` finds files with three stars or more.

**Save a search:** press **Save Search** in the message after a search, or in the menu. It appears in the sidebar and looks again
each time you open it.

**Select by pattern:** Ctrl+S and for example `*.png` selects matching items without hiding the others.

## 9. Organize: stars, labels, tags, folder icons

- **Stars (Ctrl+B)** collect files from anywhere in the Starred list.
- **Labels** are seven colours in the right-click menu. Each colour has a list of its own in the sidebar.
- **Tags, rating and comment** are in the menu under **Tags and Rating**. They are saved with the file itself in the same way as in
  KDE's Dolphin, so both programs see them. Some USB drives and network folders cannot store them.
- **Folder colour and icon:** right-click one or more folders > **Colour and Icon**. Choose one of 12 colours or any other,
  one of 20 icons, or **Own Picture** for any image. Voxel keeps a small copy of the picture, so you can delete the original.
  **Reset** brings the normal folder back. Only Voxel shows these.

Stars, labels and folder icons stay on items that you move or rename in Voxel. If another program moves them, they are lost,
while tags stay.

## 10. Previews and pictures

Thumbnails and the details show pictures, videos, album art, fonts, SVG, PDF and `.blend` files.

**Quick preview (Space)** shows the file in a large window. Music and videos play there, with pause, position and mute.

**Zoom in the preview** works for pictures, SVG, PDF, fonts and text:

| To do this | Use |
|---|---|
| Zoom in and out | The mouse wheel, a pinch on the touchpad, the + and - keys, or the buttons below the picture |
| Move around | Drag the picture, use two fingers on the touchpad, or Shift and the arrow keys |
| See everything again | 0, or **Fit** |
| See the actual size | 1, or **Actual Size**: one pixel of the picture is one pixel of the screen |
| Switch between the two | Double-click the spot you want to see |

The wheel zooms around the mouse pointer. Voxel loads the picture again with more detail when you zoom in, and pictures go up to
1600% of their actual size. In text, hold Ctrl while you turn the wheel, because the wheel alone scrolls.

**Image tools:** right-click one or more pictures > **Image**:

- **Rotate Left, Rotate Right, Turn Upside Down, Mirror.** For JPEG photos, Voxel normally changes only the mark that says which
  way is up, so the picture loses no quality. Only photos whose camera data has no such mark are saved anew, in high quality.
- **Resize or Convert** makes pictures smaller, changes the format, or both. Type the longest side in pixels or pick a size, and
  choose from the formats that your system can write, such as JPEG, PNG, WebP, AVIF, TIFF and BMP. Pictures keep their proportions
  and never become larger. JPEG files keep their camera data when they stay JPEG.

The new pictures get names of their own, such as `photo_1280.jpg`. With **Replace the originals**, the old files go to the trash.
Ctrl+Z works for all of this. Animated GIFs are refused, because they would stop moving.

**Set as Wallpaper** is in the menu under More.

## 11. Archives, large files and checksums

**Pack:** select items > **Compress**, then choose `.zip`, `.7z`, `.tar.gz`, `.tar.xz`, `.tar.zst` or `.tar`. Zip files can have a password.

**Unpack:** **Extract Here** or **Extract To**. This also works for RAR, ISO, CAB, `.deb` and more.

**Look inside:** **Open as Folder** shows an archive like a folder, for reading, without unpacking it.

**Split and join:** More > **Split File** cuts a large file into parts of the size you choose, for example for a small USB
drive. The original stays. To put it together, select the part that ends in `.001` > More > **Join Parts**.

**Checksums** show whether a download is complete and unchanged. Open Properties and press **Calculate SHA-256**, or paste a
checksum into the field and press **Compare**. MD5, SHA-1, SHA-256, SHA-384 and SHA-512 are recognized. For a list such as
`SHA256SUMS`, More > **Check the Listed Files** checks them all.

## 12. Compare and synchronize

**Two folders:** select both, or show them side by side, and choose **Compare Folders** in the menu. With only one folder open,
Voxel asks for the other.

1. Voxel lists everything that differs, by date and size, or by content if you turn on **Compare contents**.
2. Choose a direction: **Update Both Sides** (the newer file wins), **Left to Right** or **Right to Left**.
3. Click the action of a line to change it. When both sides are updated, files of the same age are skipped until you decide.
4. In one direction, **Move extra items to the trash** makes the other side an exact copy.
5. Press **Synchronize**. Nothing changes before that.

**Two files:** select them > More > **Compare Contents** shows them side by side with the differences marked.

## 13. Sending files

Right-click one or more files > **Send**:

- **By Bluetooth** opens your desktop's Bluetooth window, where you choose the phone or computer. Turn on Bluetooth and make the
  other device visible first.
- **By Email** starts a new message in your mail app with the files attached.

Both send files and not folders. Compress a folder first.

## 14. Drives and network

**Drives** are on the Volumes card. A click mounts a drive, and the arrow beside it ejects it. Wait until it is gone from the
list before you pull it out.

**Network:** press Ctrl+K and type an address:

    smb://server/share        # Windows and Samba
    sftp://user@server/path   # SSH
    dav://server/path         # WebDAV

Voxel asks for the password if one is needed. **Network** in the sidebar lists computers that are found nearby.

## 15. Terminal, Git, scripts and own commands

**Terminal panel (F4):** a shell below the file list. It follows the folder you open, and Voxel follows it when you use `cd`. Drop
files on it to insert their paths. Shift+F4 opens a terminal window instead.

**Git:** in a repository, files show **M** modified, **A** added, **R** renamed, **D** deleted, **U** conflict or **?** new. The
status line shows the branch, and how many commits it is ahead ↑ or behind ↓.

**Scripts:** put any program into `~/.local/share/voxel/scripts` and make it executable. It appears under Scripts in the menu:

    mkdir -p ~/.local/share/voxel/scripts
    cat > ~/.local/share/voxel/scripts/"Count lines" <<'END'
    #!/bin/sh
    wc -l "$@" > line-counts.txt
    END
    chmod +x ~/.local/share/voxel/scripts/"Count lines"

The selected files are its arguments, and it runs in the open folder. Scripts made for Nautilus are found too.

**Own commands in the menu:** Preferences > **Edit Menu Actions** > Add. Give a name, a command, and the files it is for, such as `*.png`.

| In the command | Meaning |
|---|---|
| `%f` | The file. With several selected, the command runs once for each |
| `%F` | All selected files at once |
| `%n`, `%d` | The name, the folder |
| `%%` | A percent sign |

*Example:* `convert %f -negate %f.negative.png` for `*.png`, which needs ImageMagick. File names are passed safely, so odd names
cannot run as commands.

## 16. Administrator access

Right-click a folder > More > **Open as Administrator** to change system files. Your system asks for the password, and then a
window with a red bar opens. In it you can copy, rename, delete, change permissions and change the owner. **Edit as Administrator**
opens a single text file, such as one in `/etc`.

The windows themselves never run as administrator. A small helper without a window does the work, and it ends when the last such
window closes. **Be careful:** in these windows, Voxel can break your system. They have no image tools, and cannot synchronize
folders or find duplicates in locked folders.

## 17. Preferences

Open them with Ctrl+, or from the menu.

| Setting | What it does |
|---|---|
| Open items with a single click | One click opens instead of selecting |
| Show folders before files | Keeps folders together at the top |
| Ask before moving files to the trash | A question before each deletion |
| Reopen the last tabs when starting | Goes on where you stopped |
| Typing starts a search | Turns off the one-letter shortcuts |
| Open folders when files are held over them | While dragging |
| Remember the view and sorting of each folder | Off means one view for all |
| Run copy and move jobs one after another | The queue in section 7 |
| Compare copies with their originals | The check in section 7 |
| Show the Git status of files | The letters in section 15 |
| Show Blender's file name row | Blender's original bottom row with Open and Cancel |
| Remember the file names in the home folder | The index in section 8 |
| Theme | Dark, Light, or Same as the Desktop, which also follows later changes there |

## 18. Keyboard shortcuts

| Keys | Action |
|---|---|
| Enter, Ctrl+Enter, Shift+Enter | Open, in a new tab, in a new window |
| Space | Preview |
| +, -, 0, 1 in the preview | Zoom in, zoom out, fit, actual size |
| Backspace, Alt+Up | Parent folder |
| Alt+Left, Alt+Right, Alt+Home | Back, forward, home folder |
| Ctrl+L | Edit the path |
| Ctrl+F, / | Search (Enter searches subfolders) |
| Ctrl+Shift+F | Search the home folder while typing |
| Ctrl+C, Ctrl+X, Ctrl+V, Ctrl+Shift+V | Copy, cut, paste, paste as links |
| Ctrl+Z, Ctrl+Shift+Z | Undo, redo |
| Shift+D | Duplicate |
| F2 | Rename one or many |
| Delete or X, Shift+Delete | Move to the trash, delete for good |
| I, Ctrl+Shift+N | New folder |
| Ctrl+A, Alt+A, Ctrl+I | Select all, none, the others |
| Ctrl+S, Ctrl+G | Select by pattern, put the selection into a new folder |
| Alt+Enter | Properties |
| Ctrl+T, Ctrl+W, Ctrl+Shift+T | New tab, close it, reopen it |
| Ctrl+Tab, Alt+1 to Alt+9 | Next tab, a certain tab |
| Ctrl+N, F11 | New window, full screen |
| Ctrl+1, Ctrl+2, Ctrl+3 | List, columns, thumbnails |
| Ctrl+Plus, Ctrl+Minus, Ctrl+0 | Larger, smaller, normal size |
| H, Ctrl+H | Hidden files |
| Ctrl+D, Ctrl+B | Bookmark the folder, star the selection |
| Left, Right | Close or open a folder inside the list |
| F3, F6 | Split view, switch sides |
| Shift+F5, Shift+F6 | Copy or move to the other side |
| F4, Shift+F4 | Terminal panel, terminal window |
| N, T | Details, sidebar |
| Ctrl+K | Connect to a server |
| F5, F10, F1 | Refresh, menu, shortcuts |
| Ctrl+, | Preferences |

## 19. Where Voxel keeps its data

| Place | Content |
|---|---|
| `~/.config/voxel/state.json` | Settings, bookmarks, stars, labels, folder icons, saved searches |
| `~/.local/share/voxel/scripts/` | Your scripts |
| `~/.local/share/voxel/icons/` | Small copies of own folder pictures |
| `~/.local/share/voxel/unfinished/` | Copies that can be resumed |
| `~/.cache/voxel/names` | The index for the search |

Settings from the older Python version (`~/.config/blender-files`) are taken over at the first start. To start afresh, close Voxel
and rename `~/.config/voxel`. Voxel sends no data anywhere by itself. Only the network folders that you open use the network.

## 20. Problems and answers

- **`apt` says "Unable to locate package":** put `./` before the file name.
- **`apt` reports unmet dependencies for `libc6`:** the system is older than glibc 2.43. Build Voxel from source instead.
- **No previews for videos or PDF files:** `sudo apt install ffmpeg poppler-utils`
- **F4 opens no panel:** `sudo apt install libvte-2.91-0`
- **Sending by Bluetooth asks for a package:** `sudo apt install gnome-bluetooth-sendto`
- **A new file is not found by the home folder search:** hidden files are left out. For others, type again after two seconds, because
  Voxel looks for changes every other second at most.
- **Resume says that the target folder is not there:** connect the drive first. It must appear under the same path as before.
- **A letter key does something unexpected:** turn on **Typing starts a search** in Preferences.

**Not included:** support for screen readers in the file list, translations, printing, and secure deletion, which is not reliable on SSDs.

## 21. Build from source

**Step 1.** Install [Rust](https://rustup.rs) and the GTK files:

    sudo apt install build-essential libgtk-3-dev git

**Step 2.** Get the code:

    git clone https://github.com/Pruthviraj36/voxel.git
    cd voxel

**Step 3.** Start it, or make the package `target/voxel_VERSION_amd64.deb`:

    cargo run --release
    packaging/build-deb.sh

**Step 4.** Run the tests. They work in `target/tmp`, and partly in `/dev/shm`, and never touch your files. `xvfb` gives them a
display of their own:

    sudo apt install xvfb dbus-daemon
    xvfb-run -a dbus-run-session -- cargo test

| Folder | Content |
|---|---|
| `src/` | The program. `window.rs` is the main window, `jobs.rs` copies files, `index.rs` is the search index |
| `tests/files.rs` | Tests of the file operations |
| `tests/window.rs` | Tests that drive the real window |
| `assets/` | Icons and the font |
| `packaging/` | What goes into the `.deb` |
| `licenses/` | Licence texts |

## 22. Speed

Average of six starts of an earlier version on one computer (Ubuntu 26.04, X11 test display), opening `/usr`:

|          | Window visible | Memory |     |
| -------- | -------------- | ------ | --- |
| Voxel    | 173 ms         | 42 MB  |     |
| Nautilus | 329 ms         | 206 MB |     |

Search for one word in a home folder with 1.09 million files: 757 ms without the index, and 24 to 72 ms with it. The index then
uses some extra memory, which is given back a few minutes after the last search.

## 23. Licence

Voxel is free software under the **GNU General Public License, version 3 or later** (GPL-3.0-or-later). The full text is in
[LICENSE](LICENSE). In short: you may use, study, share and change it. If you pass it on, changed or not, you must pass on the
source code under the same licence. There is no warranty.

Some parts have licences of their own, with the texts in [licenses/](licenses):

| Part                                         | From                      | Licence                   |
| -------------------------------------------- | ------------------------- | ------------------------- |
| Icons in `assets/icons/`, except `bar_*.svg`, `scene.svg` and `file_script.svg` | Blender Authors           | GPL-2.0-or-later          |
| `bar_*.svg`, `scene.svg`, `file_script.svg` and all other code | Voxel authors             | GPL-3.0-or-later          |
| `assets/Inter.ttf`                           | The Inter Project Authors | SIL Open Font License 1.1 |

The licence of the included Rust library `kamadak-exif` is in `packaging/copyright`. Voxel is not affiliated with the Blender Foundation or endorsed by it.
"Blender" and the Blender logo are its trademarks. The logo is not free to use, so Voxel does not contain it: the icons for `.blend`
files were changed for that reason, and so was the script icon, which was the Python logo.
