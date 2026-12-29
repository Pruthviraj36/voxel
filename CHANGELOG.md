# Change log

All versions of Voxel, newest first.

## 2.7.0 (2026-12-29)

- Zoom in the preview for pictures, SVG, PDF, fonts and text: with the wheel, a pinch, keys or buttons, up to 1600%
- Drag to move around, and double-click to switch between the whole picture and its actual size
- Pinch on the touchpad to change the size of rows and thumbnails

## 2.6.1 (2026-12-29)

- The Blender logo and the Python logo were replaced with icons drawn for Voxel, because they are trademarks and not free to use
- The licences of all icons are explained in the README

## 2.6.0 (2026-12-29)

- Copies can be compared with their originals (Preferences)
- Copies that were cut off can be resumed, also after a crash
- Rotate, mirror, resize and convert pictures
- Own colours, icons and pictures for folders
- Light theme, or the same as the desktop
- Send by Bluetooth, next to email
- Instant search in the whole home folder (Ctrl+Shift+F)
- A full manual in the README

## 2.5.0 (2026-12-29)

- "Open as Administrator" now works in Voxel itself, without Nautilus. The window has a red bar, and a small helper without a window does the changes after the system asked for the password
- In that window: browse and search locked folders, copy, move, rename, delete with undo, change owner, group and permissions, and use the administrator's trash
- "Edit as Administrator" opens system text files in a built-in editor
- The rights end when the last administrator window is closed

## 2.4.0 (2026-12-29)

- Saved searches in the sidebar
- Headings that group files by name, type, date or size
- Tags, ratings and comments, stored like in Dolphin. Search with `tag:work` or `rating:3`
- Music and videos play in the quick preview
- Compare the contents of two files side by side
- Open archives like folders, for reading
- Split large files and join them again
- A queue for file jobs (turn it on in Preferences)
- Your own menu commands for certain file types (Preferences > Edit Menu Actions)
- Open a folder as administrator, in Nautilus

## 2.3.0 (2026-12-29)

- Every folder remembers its own view and sorting
- Terminal panel (F4) that follows the open folder, and the other way round
- Folder tree in the sidebar
- Compare two folders and synchronize them
- Git status of files and folders
- Regular expressions in batch rename
- Compare a file with a checksum, or check all files in a list such as SHA256SUMS

## 2.2.0 (2026-12-29)

**Drag and drop**

- Fixed: on Wayland, dragging with Ctrl moved files instead of copying them. Alt now asks there too.
- Drop files on tabs, and hold them over a tab to open it
- Drag folders onto Bookmarks to add them, and drag bookmarks to sort them
- Drag a selected item by any part of its row
- Lists keep scrolling while files are held at an edge
- Text and pictures dropped from other apps become files

## 2.1.0 (2026-12-29)

**New top bar:** one slim bar replaces the title strip and the toolbar, with centred line icons and flat buttons.

**New features**

- Recent files, stars, coloured labels and network browsing
- Folders that expand inside the list, more columns, and item counts or real sizes for folders
- A finder for files with the same content
- Your own scripts in the menu, including those made for Nautilus
- "Show in folder" from browsers, once Voxel is the default file manager
- Batch rename with dates, letter case, and words from music and photos
- Pause for copies, a tab menu, mouse back and forward buttons, and folders that open while files are held over them
- Details of photos, music and videos, group changes, and sending by email

## 2.0.0 (2026-12-29)

- Rewritten in Rust, with the new name Voxel and a `.deb` package
