// SPDX-License-Identifier: GPL-3.0-or-later
//! File operations. Everything happens in temporary folders with their own trash.
use voxel::{archives, jobs::*, model, ops, state::State, trash};
use std::cell::RefCell;
use std::ffi::OsString;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering::Relaxed};
use std::sync::Once;

struct Dir(PathBuf);
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// a/one.txt, a/sub/two.txt and b/one.txt in a new folder.
fn setup() -> Dir {
    static START: Once = Once::new();
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let base = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    START.call_once(|| {
        // SAFETY: runs once, before any test reads the environment or the locale.
        unsafe {
            std::env::set_var("XDG_DATA_HOME", base.join(format!("data-{}", std::process::id())));
            libc::setlocale(libc::LC_ALL, c"C.UTF-8".as_ptr());
        }
    });
    let dir = Dir(base.join(format!("t{}-{}", std::process::id(), COUNT.fetch_add(1, Relaxed))));
    dir.write("a/one.txt", "1");
    dir.write("a/sub/two.txt", "2");
    dir.write("b/one.txt", "other");
    dir
}

impl Dir {
    fn p(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
    fn write(&self, name: &str, text: &str) {
        fs::create_dir_all(self.p(name).parent().unwrap()).unwrap();
        fs::write(self.p(name), text).unwrap();
    }
    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.p(name)).unwrap()
    }
    fn tree(&self, name: &str) -> Vec<String> {
        fn walk(at: &Path, root: &Path, out: &mut Vec<String>) {
            for item in fs::read_dir(at).unwrap().flatten() {
                out.push(item.path().strip_prefix(root).unwrap().to_string_lossy().into_owned());
                if ops::is_tree(&item.path()) {
                    walk(&item.path(), root, out);
                }
            }
        }
        let mut out = vec![];
        walk(&self.p(name), &self.p(name), &mut out);
        out.sort();
        out
    }
}

fn run(work: Work, answer: Option<Choice>) -> Job {
    let mut job = Job { ask: answer.map(|a| Box::new(move |_: &Path, _: &Path| (a, true)) as Ask), ..Job::default() };
    job.run(work);
    job
}

#[test]
fn copy_tree_and_undo_redo() {
    let d = setup();
    let before = d.tree("");
    let job = run(transfer(vec![d.p("a")], d.p("b"), false), None);
    assert_eq!(d.read("b/a/sub/two.txt"), "2");
    assert_eq!(job.progress.done.load(Relaxed), job.progress.total.load(Relaxed));
    let after = d.tree("");
    let back = run(undo(job.steps), None);
    assert_eq!(d.tree(""), before);
    run(undo(back.steps), None);
    assert_eq!(d.tree(""), after);
}

#[test]
fn copy_keeps_times_links_and_access() {
    let d = setup();
    std::os::unix::fs::symlink("one.txt", d.p("a/link")).unwrap();
    fs::set_permissions(d.p("a/one.txt"), fs::Permissions::from_mode(0o750)).unwrap();
    let old = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_000_000_000);
    fs::File::open(d.p("a/one.txt")).unwrap().set_modified(old).unwrap();
    run(transfer(vec![d.p("a")], d.p("b"), false), None);
    let info = fs::metadata(d.p("b/a/one.txt")).unwrap();
    assert_eq!((info.modified().unwrap(), info.permissions().mode() & 0o777), (old, 0o750));
    assert_eq!(fs::read_link(d.p("b/a/link")).unwrap(), Path::new("one.txt"));
}

#[test]
fn conflicts() {
    for (choice, one, extra) in [(Choice::Skip, "other", false), (Choice::Replace, "1", false), (Choice::Keep, "other", true)] {
        let d = setup();
        let job = run(transfer(vec![d.p("a/one.txt")], d.p("b"), false), Some(choice));
        assert_eq!(d.read("b/one.txt"), one);
        assert_eq!(d.p("b/one_001.txt").exists(), extra);
        run(undo(job.steps), None);
        assert_eq!((d.read("b/one.txt").as_str(), d.tree("b").len()), ("other", 1));
    }
    let d = setup();
    let job = run(transfer(vec![d.p("a/one.txt")], d.p("b"), true), Some(Choice::Cancel));
    assert!(job.cancelled && d.p("a/one.txt").exists());
}

#[test]
fn merge_folders_and_undo() {
    let d = setup();
    d.write("b/a/one.txt", "old");
    d.write("b/a/three.txt", "3");
    let before = d.tree("");
    let mut job = Job { ask: Some(Box::new(|s: &Path, _: &Path| (if s.is_dir() { Choice::Merge } else { Choice::Replace }, false))), ..Job::default() };
    job.run(transfer(vec![d.p("a")], d.p("b"), true));
    assert_eq!(d.tree("b/a"), ["one.txt", "sub", "sub/two.txt", "three.txt"]);
    assert_eq!(d.read("b/a/one.txt"), "1");
    assert!(!d.p("a").exists());
    run(undo(job.steps), None);
    assert_eq!(d.tree(""), before);
    assert_eq!(d.read("b/a/one.txt"), "old");
}

#[test]
fn never_into_itself() {
    let d = setup();
    std::os::unix::fs::symlink(d.p("a"), d.p("alias")).unwrap();
    for target in ["a", "a/sub", "alias/sub"] {
        for moving in [false, true] {
            let before = d.tree("");
            assert_eq!(run(transfer(vec![d.p("a")], d.p(target), moving), None).errors.len(), 1);
            assert_eq!(d.tree(""), before);
        }
    }
}

#[test]
fn one_bad_file_does_not_stop_the_rest() {
    let d = setup();
    fs::set_permissions(d.p("a/one.txt"), fs::Permissions::from_mode(0o0)).unwrap();
    let job = run(transfer(vec![d.p("a"), d.p("missing")], d.p("b"), false), None);
    assert_eq!(job.errors.len(), 2);
    assert_eq!(d.tree("b/a"), ["sub", "sub/two.txt"]);
}

#[test]
fn cancelling_a_copy_leaves_nothing() {
    let d = setup();
    fs::write(d.p("a/big"), vec![1; 90 << 20]).unwrap();
    let job = Job::default();
    let progress = job.progress.clone();
    let (from, to) = (d.p("a"), d.p("b"));
    let run = std::thread::spawn(move || {
        let mut job = job;
        job.run(transfer(vec![from], to, true));
        job
    });
    while progress.done.load(Relaxed) == 0 && !run.is_finished() {
        std::hint::spin_loop();
    }
    progress.stop.store(true, Relaxed);
    let job = run.join().unwrap();
    // A move on one drive is instant, so either it finished or nothing changed.
    assert!(job.steps.len() == 1 || d.tree("b") == ["one.txt"]);

    let d = setup();
    fs::write(d.p("a/big"), vec![1; 90 << 20]).unwrap();
    let mut job = Job::default();
    job.progress.stop.store(true, Relaxed);
    job.run(transfer(vec![d.p("a")], d.p("b"), false));
    assert!(job.cancelled);
    assert_eq!(d.tree("b"), ["one.txt"]);
}

#[test]
fn trash_round_trip() {
    let d = setup();
    let odd = d.p("a").join("we ird %é\n.txt");
    fs::write(&odd, "x").unwrap();
    let item = trash::put(&odd).unwrap();
    assert!(!odd.exists());
    let listed = trash::items().into_iter().find(|i| i.path == item.path).unwrap();
    assert_eq!((&listed.original, listed.deleted), (&odd, item.deleted));
    fs::write(&odd, "new").unwrap();
    let back = trash::restore(&listed).unwrap();
    assert_ne!(back, odd); // The old name is taken, so nothing is replaced.
    assert_eq!((fs::read_to_string(&odd).unwrap().as_str(), fs::read_to_string(back).unwrap().as_str()), ("new", "x"));
    let item = trash::put(&odd).unwrap();
    trash::delete(&item).unwrap();
    assert!(!trash::items().iter().any(|i| i.path == item.path));
    assert!(trash::put(&trash::home_trash()).is_err());
}

#[test]
fn removing_a_link_keeps_its_goal() {
    let d = setup();
    std::os::unix::fs::symlink(d.p("a"), d.p("link")).unwrap();
    run(delete_forever(vec![d.p("link")]), None);
    assert!(!d.p("link").exists() && d.p("a/one.txt").exists());
}

#[test]
fn renaming() {
    let d = setup();
    d.write("b/two.txt", "2");
    assert!(ops::rename(&d.p("b/one.txt"), "two.txt".as_ref()).is_err());
    for bad in ["", ".", "..", "x/y"] {
        assert!(ops::rename(&d.p("b/one.txt"), bad.as_ref()).is_err());
    }
    let swap = [(d.p("b/one.txt"), OsString::from("two.txt")), (d.p("b/two.txt"), "one.txt".into())];
    let moves = ops::rename_many(&swap).unwrap();
    assert_eq!((d.read("b/one.txt").as_str(), d.read("b/two.txt").as_str()), ("2", "other"));
    run(undo(moves.into_iter().map(|(a, b)| Step::Move(a, b)).collect()), None);
    assert_eq!(d.read("b/two.txt"), "2");
    let same = [(d.p("b/one.txt"), OsString::from("x")), (d.p("b/two.txt"), "x".into())];
    assert!(ops::rename_many(&same).is_err());
    assert_eq!(d.tree("b"), ["one.txt", "two.txt"]);
    let names = |p: &str| model::batch_names(&[d.p("b/one.txt"), d.p("a")],
        &model::Renaming { find: "o".into(), replace: "0".into(), pattern: p.into(), ..Default::default() }).into_iter().map(|x| x.1).collect::<Vec<_>>();
    assert_eq!(names("{n:03} {name}{x}"), ["001 0ne{x}.txt", "002 a{x}"]);
}

#[test]
fn names() {
    let split = |n: &str| { let (a, b) = ops::split_name(n.as_ref()); (a.into_string().unwrap(), b.into_string().unwrap()) };
    for (name, stem, ext) in [("a.tar.gz", "a", ".tar.gz"), ("x.txt", "x", ".txt"), (".hidden", ".hidden", ""), ("none", "none", "")] {
        assert_eq!(split(name), (stem.into(), ext.into()));
    }
    let mut list = vec!["file 10", "file 2", "_x", "a", ".z", "File 1", "1"];
    list.sort_by(|a, b| model::natural(&a.to_lowercase(), &b.to_lowercase()));
    assert_eq!(list, [".z", "1", "_x", "a", "File 1", "file 2", "file 10"]);
    for (name, kind) in [("a.blend", "blend"), ("a.blend12", "backup"), ("a.PNG", "image"), ("a.blend.gz", "blend"), ("png", "other"), ("a.zip", "archive")] {
        assert_eq!(model::kind_of(name), kind);
    }
    for (size, text) in [(0, "0 B"), (999, "999 B"), (999_999, "1.0 MB"), (1500, "2 KB"), (81_000_000, "81.0 MB"), (7_950_000_000, "7.95 GB")] {
        assert_eq!(model::format_size(size), text);
    }
    assert_eq!(model::commas(1234567), "1,234,567");
}

#[test]
fn searching() {
    let d = setup();
    d.write("a/big.txt", &("x".repeat((1 << 18) - 3) + "Needle")); // Across two reads.
    d.write("a/binary", "\0needle");
    let pipe = std::ffi::CString::new(d.p("a/pipe").to_str().unwrap()).unwrap();
    // SAFETY: the name is a valid C string. Opening this pipe would wait forever.
    unsafe { libc::mkfifo(pipe.as_ptr(), 0o600) };
    let search = |text: &str, inside: bool| {
        let found = RefCell::new(vec![]);
        model::find(&d.0, text, false, inside, &|| false, &|batch| found.borrow_mut().extend(batch.iter().map(|e| e.name.clone())));
        let mut out = found.into_inner();
        out.sort();
        out
    };
    assert_eq!(search("needle", true), ["a/big.txt"]);
    assert_eq!(search("o*.txt", false), ["a/one.txt", "b/one.txt"]);
    assert_eq!(model::suggestions("a/s", &d.0), ["a/sub/"]);
    assert_eq!(model::suggestions(&format!("{}/A", d.0.display()), Path::new("/")), [format!("{}/a/", d.0.display())]);
    let all = model::scan(&d.0, 3, false, &|| false).unwrap();
    let big = model::filter(&all, &model::Filter { least: 1000, ..Default::default() });
    assert_eq!(big.len(), 1);
}

#[test]
fn archives_round_trip() {
    let d = setup();
    d.write("a/ünï.bin", &"x".repeat(3_000_000));
    std::os::unix::fs::symlink("one.txt", d.p("a/link")).unwrap();
    fs::set_permissions(d.p("a/one.txt"), fs::Permissions::from_mode(0o755)).unwrap();
    let before = d.tree("a");
    for (i, (ext, password)) in archives::FORMATS.iter().map(|f| (*f, "")).chain([(".zip", "kéy")]).enumerate() {
        let (name, out) = (format!("s{i}{ext}"), format!("out{i}"));
        let job = run(archives::compress(vec![d.p("a")], d.p(&name), password.into()), None);
        assert_eq!(job.errors, Vec::<String>::new(), "{name}");
        assert_eq!(archives::locked(&d.p(&name)), !password.is_empty(), "{name}");
        fs::create_dir(d.p(&out)).unwrap();
        if !password.is_empty() {
            assert_eq!(run(archives::extract(d.p(&name), d.p(&out), "bad".into()), None).errors.len(), 1);
            assert!(d.tree(&out).is_empty()); // Nothing is left behind.
        }
        let job = run(archives::extract(d.p(&name), d.p(&out), password.into()), None);
        assert_eq!(job.errors, Vec::<String>::new(), "{name}");
        assert_eq!(d.tree(&format!("{out}/a")), before, "{name}");
        assert_eq!(d.read(&format!("{out}/a/ünï.bin")).len(), 3_000_000);
        assert_eq!(fs::read_link(d.p(&format!("{out}/a/link"))).unwrap(), Path::new("one.txt"));
        assert_eq!(fs::metadata(d.p(&format!("{out}/a/one.txt"))).unwrap().permissions().mode() & 0o777, 0o755);
    }
}

#[test]
fn archives_cannot_escape() {
    let d = setup();
    let script = "import tarfile,sys,io\nt=tarfile.open(sys.argv[1],'w')\n\
        def f(n,**k):\n i=tarfile.TarInfo(n)\n for a,b in k.items(): setattr(i,a,b)\n i.size=0 if 'type' in k else 1\n t.addfile(i,io.BytesIO(b'x'))\n\
        f('../../evil');f('/abs');f('d',type=tarfile.SYMTYPE,linkname='/etc');f('up',type=tarfile.SYMTYPE,linkname='../../b');t.close()";
    let made = std::process::Command::new("python3").args(["-c", script]).arg(d.p("bad.tar")).status().unwrap();
    assert!(made.success());
    fs::create_dir(d.p("x")).unwrap();
    assert_eq!(run(archives::extract(d.p("bad.tar"), d.p("x"), String::new()), None).errors, Vec::<String>::new());
    assert_eq!(d.tree("x"), ["bad", "bad/abs", "bad/evil"]);
}

#[test]
fn access_of_everything_inside() {
    let d = setup();
    std::os::unix::fs::symlink(d.p("b/one.txt"), d.p("a/link")).unwrap();
    fs::set_permissions(d.p("b/one.txt"), fs::Permissions::from_mode(0o644)).unwrap();
    run(set_access(d.p("a"), 0o600, 0o700), None);
    let mode = |n: &str| fs::metadata(d.p(n)).unwrap().permissions().mode() & 0o777;
    assert_eq!([mode("a"), mode("a/sub"), mode("a/sub/two.txt"), mode("b/one.txt")], [0o700, 0o700, 0o600, 0o644]);
}

#[test]
fn settings_survive_bad_values() {
    let s = State::parse(r#"{"mode": 5, "bookmarks": ["/x"], "thumb": 9999, "unknown": 1, "window": [900, 500]}"#);
    assert_eq!((s.mode.as_str(), s.bookmarks.len(), s.thumb, s.window), ("list", 1, 256, (900, 500)));
    assert_eq!(State::parse("nonsense"), State::default());
}

#[test]
fn hidden_list() {
    let d = setup();
    d.write("a/.hidden", "one.txt\nother\n");
    let names = |hidden| { let mut n: Vec<_> = model::scan(&d.p("a"), 0, hidden, &|| false).unwrap().iter().map(|e| e.name.clone()).collect(); n.sort(); n };
    assert_eq!(names(false), ["sub"]);
    assert_eq!(names(true), [".hidden", "one.txt", "sub"]);
}

#[test]
fn expanded_folders() {
    let d = setup();
    d.write("a/sub/deep/x.txt", "x");
    std::os::unix::fs::symlink(d.p("a"), d.p("a/sub/loop")).unwrap();
    let open = [d.p("a"), d.p("a/sub"), d.p("a/sub/loop")].into_iter().collect();
    let list = |invert| {
        let mut all = model::scan_tree(&d.0, false, &open, &|| false).unwrap();
        model::sort(&mut all, "name", invert, true);
        model::nest(all).iter().map(|e| format!("{}{}", e.level, e.name)).collect::<Vec<_>>()
    };
    assert_eq!(list(false), ["0a", "1sub", "2deep", "2loop", "2two.txt", "1one.txt", "0b"]);
    assert_eq!(list(true), ["0b", "0a", "1sub", "2loop", "2deep", "2two.txt", "1one.txt"]);
}

#[test]
fn equal_files() {
    let d = setup();
    let mut big = vec![7u8; 200_000];
    fs::write(d.p("a/big1"), &big).unwrap();
    fs::write(d.p("b/big2"), &big).unwrap();
    big[150_000] = 8; // Differs only after the part that is compared first.
    fs::write(d.p("b/big3"), &big).unwrap();
    d.write("b/copy.txt", "1");
    d.write("b/empty1", "");
    d.write("b/empty2", "");
    fs::hard_link(d.p("b/big3"), d.p("b/same-file")).unwrap();
    let found: Vec<_> = model::twins(&d.0, false, &|| false).iter().map(|e| (e.twin, e.name.clone())).collect();
    assert_eq!(found, [(1, "a/big1".into()), (1, "b/big2".into()), (2, "a/one.txt".into()), (2, "b/copy.txt".into())]);
    assert!(model::twins(&d.0, false, &|| true).is_empty());
}

#[test]
fn more_rename_words() {
    let d = setup();
    let path = d.p("a/one.txt");
    let day = gtk::glib::DateTime::from_unix_local(fs::metadata(&path).unwrap().modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64)
        .unwrap().format("%Y-%m-%d").unwrap();
    let name = |pattern: &str, case| {
        let tags = [(path.clone(), vec![("artist", "AC/DC".to_string()), ("track", "03".into())])].into();
        let how = model::Renaming { pattern: pattern.into(), case, tags, ..Default::default() };
        model::batch_names(&[path.clone()], &how)[0].1.to_str().unwrap().to_string()
    };
    assert_eq!(name("{folder} {date} {name}", ""), format!("a {day} one.txt"));
    assert_eq!(name("{track} {artist}{album}", ""), "03 AC-DC.txt");
    assert_eq!(name("it's a {name}", "title"), "It's A One.txt");
    assert_eq!(name("{name}", "up"), "ONE.txt");
}

#[test]
fn stars_and_labels_follow() {
    let mut s = State { starred: vec!["/x/a".into(), "/x/ab".into()], labels: [("/x/a/deep".to_string(), 3)].into(), ..Default::default() };
    assert!(s.moved(Path::new("/x/a"), Path::new("/y/b")));
    assert_eq!(s.starred, ["/y/b", "/x/ab"]);
    assert_eq!(s.labels, [("/y/b/deep".to_string(), 3)].into());
    assert!(!s.moved(Path::new("/x/a"), Path::new("/z")));
}

#[test]
fn pausing() {
    let d = setup();
    let job = Job::default();
    let progress = job.progress.clone();
    progress.pause.store(true, Relaxed);
    let work = transfer(vec![d.p("a")], d.p("b"), false);
    let run = std::thread::spawn(move || { let mut job = job; job.run(work); job });
    std::thread::sleep(std::time::Duration::from_millis(250));
    assert!(!run.is_finished() && !d.p("b/a/one.txt").exists());
    progress.pause.store(false, Relaxed);
    assert!(run.join().unwrap().errors.is_empty());
    assert_eq!(d.read("b/a/sub/two.txt"), "2");
}

#[test]
fn scripts_and_media() {
    let d = setup();
    d.write("s/Show it", "#!/bin/sh\nprintf '%s|' \"$PWD\" \"$1\" \"$NAUTILUS_SCRIPT_SELECTED_FILE_PATHS\" \"$NAUTILUS_SCRIPT_CURRENT_URI\" > out.tmp && mv out.tmp out\n");
    d.write("s/not a program", "");
    let script = d.p("s/Show it");
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(voxel::desktop::scripts(&d.p("s")), [script.clone()]);
    voxel::desktop::run_script(&script, &d.p("a"), &[d.p("a/one.txt")]).unwrap();
    for _ in 0..100 { if d.p("a/out").exists() { break } std::thread::sleep(std::time::Duration::from_millis(30)) }
    let a = d.p("a").display().to_string();
    assert_eq!(d.read("a/out"), format!("{a}|one.txt|{a}/one.txt\n|file://{a}|"));

    let song = d.p("song.mp3");
    let made = std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "lavfi", "-i", "sine=duration=2", "-metadata", "artist=Someone", "-metadata", "track=3/9"]).arg(&song).status();
    if !made.is_ok_and(|s| s.success()) { return println!("SKIPPED: media details need ffmpeg") }
    let rows = voxel::media::details(&song, "sound");
    assert!(rows.contains(&("Length", "0:02".into())) && rows.contains(&("Artist", "Someone".into())), "{rows:?}");
    assert!(voxel::media::tags(&song, "sound").contains(&("track", "03".into())));
}

#[test]
fn checksums() {
    use voxel::sums;
    let d = setup();
    let ok = "6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b"; // Of "1".
    let list = sums::parse(&format!("{ok}  one.txt\n{ok} *sub/two.txt\nSHA256 (it's (1)) = {ok}\n# note\n\\{ok}  a\\nb\n{ok}\n"), "own");
    assert_eq!(list.iter().map(|l| l.1.as_str()).collect::<Vec<_>>(), ["one.txt", "sub/two.txt", "it's (1)", "a\nb", "own"]);
    for (name, is) in [("x.iso.sha256", true), ("SHA256SUMS", true), ("sha512sum.txt", true), ("a.MD5", true), ("notes.txt", false)] {
        assert_eq!(sums::is_list(name), is, "{name}");
    }
    d.write("a/SUMS", &format!("{ok}  one.txt\n{ok}  sub/two.txt\n{ok}  gone\n"));
    let mut job = Job::default();
    job.run(sums::verify(&d.p("a/SUMS"), sums::read(&d.p("a/SUMS")).unwrap()));
    assert_eq!(job.errors.len(), 2, "{:?}", job.errors);
    assert!(job.errors[0].contains("two.txt: Does not match") && job.errors[1].starts_with("gone"));
    let sum = |kind| sums::hash(&d.p("a/one.txt"), kind, |_| Ok::<(), std::io::Error>(())).unwrap();
    assert_eq!(sum(gtk::glib::ChecksumType::Md5), "c4ca4238a0b923820dcc509a6f75849b");
    assert!(sums::kind(&sum(gtk::glib::ChecksumType::Sha512)) == Some(gtk::glib::ChecksumType::Sha512) && sums::kind("xyz").is_none());
}

#[test]
fn rename_with_regex() {
    let d = setup();
    for n in ["IMG_0012.jpg", "IMG_0013.jpg"] { d.write(n, "") }
    let how = model::Renaming { regex: regex_lite::Regex::new(r"IMG_0*(\d+)").ok(), replace: "Photo $1".into(), pattern: "{name}".into(), ..Default::default() };
    let names: Vec<_> = model::batch_names(&[d.p("IMG_0012.jpg"), d.p("IMG_0013.jpg")], &how).into_iter().map(|n| n.1).collect();
    assert_eq!(names, ["Photo 12.jpg", "Photo 13.jpg"]);
}

#[test]
fn views_of_folders() {
    let mut s = State::default();
    s.set_look(Path::new("/x/a"), |l| l.mode = "thumbs".into());
    assert_eq!((s.look(Path::new("/x/a")).mode.as_str(), s.look(Path::new("/x")).mode.as_str()), ("thumbs", "list"));
    assert!(s.moved(Path::new("/x/a"), Path::new("/x/b")));
    assert_eq!(s.look(Path::new("/x/b")).mode, "thumbs");
    s = State::parse(&serde_json::to_string(&s).unwrap());
    assert_eq!(s.look(Path::new("/x/b")).mode, "thumbs");
    s.set_look(Path::new("/x/b"), |l| l.mode = "list".into());
    assert!(s.views.is_empty());
    s.own_views = false;
    s.set_look(Path::new("/x/b"), |l| l.sort = "size".into());
    assert_eq!(s.look(Path::new("/y")).sort, "size");
}

#[test]
fn compare_and_synchronize() {
    use voxel::sync::{self, Act, Way};
    let d = setup();
    let old = std::time::SystemTime::now() - std::time::Duration::from_secs(1000);
    let age = |n: &str| fs::File::options().write(true).open(d.p(n)).unwrap().set_modified(old).unwrap();
    d.write("b/only/deep.txt", "deep");
    d.write("a/same", "s");
    d.write("b/same", "s");
    d.write("a/x", "new x");
    d.write("b/x", "old x");
    age("b/x");
    // The same size and age, but other content.
    d.write("a/sly", "1");
    d.write("b/sly", "2");
    let list = |content| sync::compare(&d.p("a"), &d.p("b"), true, content, &|| false).unwrap();
    let names = |all: &[sync::Diff]| all.iter().map(|d| d.name.to_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(names(&list(false)), ["one.txt", "only", "sub", "x"]);
    assert_eq!(names(&list(true)), ["one.txt", "only", "sly", "sub", "x"]);
    let all = list(false);
    let acts = |way, remove| all.iter().map(|d| d.act(way, remove)).collect::<Vec<_>>();
    assert_eq!(acts(Way::Both, false), [Act::Skip, Act::ToLeft, Act::ToRight, Act::ToRight]); // one.txt has the same age.
    assert_eq!(acts(Way::ToRight, true), [Act::ToRight, Act::DropRight, Act::ToRight, Act::ToRight]);
    assert_eq!(acts(Way::ToLeft, false), [Act::ToLeft, Act::ToLeft, Act::Skip, Act::ToLeft]);

    let plan = |way, remove| list(false).into_iter().map(|d| { let act = d.act(way, remove); (d, act) }).collect::<Vec<_>>();
    let before = (d.tree("a"), d.tree("b"));
    let mut job = Job::default();
    job.run(sync::run(d.p("a"), d.p("b"), plan(Way::ToRight, true)));
    assert!(job.errors.is_empty(), "{:?}", job.errors);
    assert_eq!((d.tree("a"), d.read("b/x"), d.read("b/one.txt")), (d.tree("b"), "new x".into(), "1".into()));
    assert!(list(false).is_empty());
    // Undo brings back what was replaced and removed.
    let mut back = Job::default();
    back.run(undo(std::mem::take(&mut job.steps)));
    assert!(back.errors.is_empty(), "{:?}", back.errors);
    assert_eq!((d.tree("a"), d.tree("b")), before);
    assert_eq!((d.read("b/x"), d.read("b/only/deep.txt")), ("old x".into(), "deep".into()));

    // A file that changed in the meantime is not touched.
    let late = plan(Way::ToRight, false);
    d.write("b/x", "changed just now");
    let mut job = Job::default();
    job.run(sync::run(d.p("a"), d.p("b"), late));
    assert_eq!((job.errors.len(), d.read("b/x")), (1, "changed just now".into()));
    assert!(sync::compare(&d.p("a"), &d.p("a/sub"), true, false, &|| false).is_err());
    // A folder that cannot be read must not look empty.
    fs::set_permissions(d.p("b/sub"), fs::Permissions::from_mode(0)).unwrap();
    let failed = sync::compare(&d.p("a"), &d.p("b"), true, false, &|| false).is_err();
    fs::set_permissions(d.p("b/sub"), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(failed);
}

#[test]
fn git_status() {
    use voxel::git;
    let d = setup();
    let run = |args: &[&str]| std::process::Command::new("git").current_dir(d.p("a")).args(["-c", "user.name=T", "-c", "user.email=t@example.invalid"]).args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null").output().is_ok_and(|o| o.status.success());
    if !run(&["init", "-q", "-b", "main"]) { return println!("SKIPPED: this test needs git") }
    d.write("a/old name.txt", "a longer text that stays the same");
    assert!(run(&["add", "."]) && run(&["commit", "-qm", "first"]));
    let state = |folder: &str| git::read(&d.p(folder), || false).unwrap();
    assert_eq!((state("a").branch.as_str(), state("a").get(&d.p("a/one.txt"))), ("main", None));
    d.write("a/sub/two.txt", "changed");
    d.write("a/fresh/in/file", "");
    d.write("a/added", "");
    assert!(run(&["add", "added"]) && run(&["mv", "old name.txt", "new näme.txt"]));
    let s = state("a");
    let of = |n: &str| s.get(&d.p(n));
    assert_eq!([of("a/sub"), of("a/sub/two.txt"), of("a/fresh"), of("a/fresh/in/file"), of("a/added"), of("a/new näme.txt"), of("a/one.txt"), of("a")],
        [Some('M'), Some('M'), Some('?'), Some('?'), Some('A'), Some('R'), None, None]);
    assert_eq!(state("a/fresh/in").get(&d.p("a/fresh/in/file")), Some('?'));
    assert!(git::read(&d.p("b"), || false).is_none_or(|s| s.root != d.p("a")));
    assert_eq!(git::root(&d.p("a/.git/hooks")), None);

    // A repository must not be able to run programs.
    let trap = format!("touch '{}'; cat", d.p("trapped").display());
    d.write("a/.gitattributes", "*.txt filter=evil\n");
    for (k, v) in [("filter.evil.clean", trap.as_str()), ("filter.evil.process", &trap), ("filter.evil.required", "true"), ("core.fsmonitor", &trap)] { assert!(run(&["config", k, v])) }
    d.write("a/one.txt", "2");
    assert_eq!(state("a").get(&d.p("a/one.txt")), Some('M'));
    assert!(!d.p("trapped").exists());

    let far = git::Status::parse(Path::new("/r"), b"## dev...origin/dev [ahead 2, behind 1]\0UU a/b\0 M a/c\0");
    assert_eq!((far.branch.as_str(), far.get(Path::new("/r/a"))), ("dev ↑2 ↓1", Some('U')));
}

#[test]
fn folder_tree_children() {
    let d = setup();
    d.write("a/.hide/x", "");
    let all = |hidden| voxel::tree::children(&d.0, hidden).into_iter().map(|c| (c.name, c.more)).collect::<Vec<_>>();
    assert_eq!(all(false), [("a".into(), true), ("b".into(), false)]);
    assert_eq!(voxel::tree::children(&d.p("a"), true).len(), 2);
    assert!(voxel::term::quoted(Path::new("/x/it's")).is_some() && voxel::term::quoted(Path::new("/x/\u{15}evil\r")).is_none());
}

#[test]
fn tags_and_ratings() {
    use voxel::notes::{split, Notes};
    let d = setup();
    let f = d.p("a/one.txt");
    assert_eq!(Notes::read(&f), Notes::default());
    let n = Notes { tags: split(" Holiday, work ,, Holiday"), rating: 4, comment: "Zoë, 1".into() };
    assert_eq!(n.tags, ["Holiday", "work"]);
    if n.write(&f).is_err() { return println!("SKIPPED: this drive cannot store tags") }
    assert_eq!(Notes::read(&f), n);
    // Copies keep them.
    let mut job = Job::default();
    fs::create_dir(d.p("b/new")).unwrap();
    job.run(transfer(vec![f.clone()], d.p("b/new"), false));
    assert_eq!(Notes::read(&d.p("b/new/one.txt")), n);
    let all = model::scan(&d.p("a"), 0, false, &|| false).unwrap();
    let hits = |search: &str| model::filter(&all, &model::Filter { search: search.into(), ..Default::default() }).len();
    assert_eq!([hits("tag:holiday"), hits("tag:"), hits("tag:holi"), hits("rating:4"), hits("rating:5")], [1, 1, 0, 1, 0]);
    let count = std::cell::Cell::new(0);
    model::find(&d.0, "tag:work", false, false, &|| false, &|e| count.set(count.get() + e.len()));
    assert_eq!(count.get(), 2);
    Notes::default().write(&f).unwrap();
    assert_eq!(Notes::read(&f), Notes::default());
}

#[test]
fn split_and_join() {
    let d = setup();
    let data: Vec<u8> = (0..2_500_000u32).map(|i| (i * 7 % 251) as u8).collect();
    fs::write(d.p("a/big.bin"), &data).unwrap();
    let run = |work: Work| { let mut j = Job::default(); j.run(work); j };
    let j = run(split(d.p("a/big.bin"), 1_000_000));
    assert!(j.errors.is_empty(), "{:?}", j.errors);
    let size = |n: &str| fs::metadata(d.p(n)).unwrap().len();
    assert_eq!([size("a/big.bin.001"), size("a/big.bin.002"), size("a/big.bin.003")], [1_000_000, 1_000_000, 500_000]);
    assert!(!run(split(d.p("a/big.bin"), 1_000_000)).errors.is_empty(), "old parts are not replaced");
    assert_eq!(size("a/big.bin.003"), 500_000);
    let j = run(join(d.p("a/big.bin.001")));
    assert_eq!(j.made.len(), 1, "{:?}", j.errors);
    assert_ne!(j.made[0], d.p("a/big.bin"), "the old file stays");
    assert!(fs::read(&j.made[0]).unwrap() == data);
    fs::remove_file(d.p("a/big.bin.002")).unwrap();
    let before = d.tree("a");
    assert!(run(join(d.p("a/big.bin.001"))).errors[0].contains("missing"));
    assert!(!run(split(d.p("a/big.bin"), 10)).errors.is_empty());
    assert_eq!(d.tree("a"), before);
}

#[test]
fn menu_action_commands() {
    use voxel::desktop::{action_script, run_action};
    let d = setup();
    let evil = "x'; touch trapped; echo \"$(touch trapped)\" `touch trapped`.txt";
    d.write(&format!("a/{evil}"), "");
    let out = |command: &str| {
        let o = std::process::Command::new("sh").arg("-c").arg(action_script(command)).arg("sh").arg(d.p("a").join(evil)).arg("/two words").current_dir(d.p("b")).output().unwrap();
        String::from_utf8(o.stdout).unwrap()
    };
    let full = d.p("a").join(evil).display().to_string();
    assert_eq!(out("printf '%%s|' %f"), format!("{full}|"));
    assert_eq!(out("printf '%%s|' %F"), format!("{full}|/two words|"));
    assert_eq!(out("printf '%%s|' \"<%n>\" '<%n>' %f.png %d"), format!("<{evil}>|<{evil}>|{full}.png|{}|", d.p("b").display()));
    assert!(!d.p("b/trapped").exists() && !d.p("a/trapped").exists());
    run_action("cp %f %f.copy", false, &d.p("a"), &[d.p("a/one.txt"), d.p("a/sub/two.txt")]).unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !(d.p("a/one.txt.copy").exists() && d.p("a/sub/two.txt.copy").exists()) {
        assert!(std::time::Instant::now() < end);
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}

#[test]
fn file_contents_compared() {
    use voxel::differ::{compare, Found};
    let d = setup();
    d.write("l", "a\nb\nc\nd\n");
    d.write("r", "a\nX\nY\nc\nd\ne\n");
    let Found::Lines(lines) = compare(&d.p("l"), &d.p("r")).unwrap() else { panic!() };
    let shown: Vec<_> = lines.iter().map(|l| (l.left.as_ref().map(|x| x.1.as_str()), l.right.as_ref().map(|x| (x.0, x.1.as_str())), l.same)).collect();
    assert_eq!(shown, [(Some("a"), Some((1, "a")), true), (Some("b"), Some((2, "X")), false), (None, Some((3, "Y")), false),
        (Some("c"), Some((4, "c")), true), (Some("d"), Some((5, "d")), true), (None, Some((6, "e")), false)]);
    assert_eq!(compare(&d.p("l"), &d.p("l")).unwrap(), Found::Same);
    d.write("x", "ab\0c");
    d.write("y", "ab\0d");
    assert_eq!(compare(&d.p("x"), &d.p("y")).unwrap(), Found::Bytes(3));
    assert!(compare(&d.p("x"), &d.p("a")).is_err());
}

#[test]
fn headings() {
    let d = setup();
    d.write("a/9.png", "");
    d.write("a/_x", "");
    let all = model::scan(&d.p("a"), 0, false, &|| false).unwrap();
    let of = |name: &str, by: &str, today: i64| model::group(all.iter().find(|e| e.name == name).unwrap(), by, today).1;
    assert_eq!([of("one.txt", "name", 0), of("9.png", "name", 0), of("_x", "name", 0)], ["O", "0 – 9", "Symbols"]);
    assert_eq!([of("sub", "type", 0), of("9.png", "type", 0), of("9.png", "size", 0), of("one.txt", "size", 0)], ["Folders", "Image Files", "Empty", "Up to 100 KB"]);
    let t = all.iter().find(|e| e.name == "one.txt").unwrap().mtime;
    let day = 86400;
    assert_eq!([0, 1, 2, 8, 31, 400].map(|n| of("one.txt", "time", t + n * day)), ["Today", "Yesterday", "Last 7 Days", "Last 30 Days", "Last Year", "Older"]);
    let now = model::now();
    assert!(model::today() <= now && now - model::today() < 90_000);
}

fn helper() -> std::sync::Arc<voxel::admin::Admin> {
    let mut c = std::process::Command::new(env!("CARGO_BIN_EXE_voxel"));
    c.arg("--admin");
    voxel::admin::start_with(c).unwrap()
}

#[test]
fn administrator_helper() {
    use std::os::unix::ffi::OsStringExt;
    use voxel::admin::{entries, wrap, Answer, Op, Task, P};
    let d = setup();
    let odd = d.p("a").join(OsString::from_vec(vec![b'x', 0xff, b'\n', b'"']));
    fs::write(&odd, "odd").unwrap();
    let a = helper();
    let now = |op: Op| a.run(op, &|| false);
    let Answer::Rows(rows, _) = now(Op::Scan { folder: P(d.p("a")), depth: 0, hidden: true, expanded: wrap([d.p("a/sub")]) }).unwrap() else { panic!() };
    let there = |e: model::Entries| { let mut v: Vec<_> = e.iter().map(|e| (e.path.clone(), e.name.clone(), e.kind, e.size, e.mtime, e.mode, e.level, e.is_dir, e.hidden)).collect(); v.sort(); v };
    let here = model::scan_tree(&d.p("a"), true, &[d.p("a/sub")].into(), &|| false).unwrap();
    assert_eq!(there(entries(rows)), there(here));
    assert!(now(Op::Scan { folder: P(d.p("none")), depth: 0, hidden: true, expanded: vec![] }).unwrap_err().to_string().contains("No such file"));

    // A question goes to the window, and its answer comes back.
    let mut job = run(a.work(Task::Transfer(wrap([d.p("a/one.txt"), odd.clone()]), P(d.p("b")), false, true, false)), Some(Choice::Replace));
    assert!(job.errors.is_empty(), "{:?}", job.errors);
    assert_eq!((d.read("b/one.txt").as_str(), job.made.len(), job.steps.len()), ("1", 2, 3));
    assert_eq!(fs::read(d.p("b").join(odd.file_name().unwrap())).unwrap(), b"odd");
    job = run(a.work(Task::Undo(job.steps)), None);
    assert!(job.errors.is_empty(), "{:?}", job.errors);
    assert_eq!((d.read("b/one.txt").as_str(), d.tree("b").len()), ("other", 1));

    // Text files keep their rights, and changes by others are never lost.
    fs::set_permissions(d.p("a/one.txt"), fs::Permissions::from_mode(0o640)).unwrap();
    let read = || match now(Op::Read(P(d.p("a/one.txt")))).unwrap() { Answer::Text(t, s) => (t, s), other => panic!("{other:?}") };
    let (text, stamp) = read();
    assert_eq!(text, "1");
    now(Op::Save(P(d.p("a/one.txt")), "new\r\nTäxt".into(), stamp.clone())).unwrap();
    assert_eq!((d.read("a/one.txt").as_str(), fs::metadata(d.p("a/one.txt")).unwrap().permissions().mode() & 0o777), ("new\r\nTäxt", 0o640));
    assert!(now(Op::Save(P(d.p("a/one.txt")), "late".into(), stamp)).is_err());
    fs::hard_link(d.p("a/one.txt"), d.p("a/twin")).unwrap();
    std::os::unix::fs::symlink("one.txt", d.p("a/link")).unwrap();
    let stamp = read().1;
    now(Op::Save(P(d.p("a/link")), "by link".into(), stamp)).unwrap();
    assert_eq!((d.read("a/twin").as_str(), ops::is_tree(&d.p("a/link")), fs::read_link(d.p("a/link")).is_ok()), ("by link", false, true));
    fs::write(d.p("a/bin"), [1, 0, 2]).unwrap();
    assert!(now(Op::Read(P(d.p("a/bin")))).is_err());
    assert!(!d.tree("a").iter().any(|n| n.contains("saving")));

    // Cancelling, and the end of the helper.
    let mut job = Job::default();
    job.progress.stop.store(true, Relaxed);
    job.run(a.work(Task::Trash(wrap([d.p("a")]))));
    assert!(job.cancelled && d.p("a").exists());
    assert!(voxel::admin::current().is_some());
    drop(a);
    assert!(voxel::admin::current().is_none());
    let mut no = std::process::Command::new("sh");
    no.args(["-c", "exit 126"]);
    assert!(voxel::admin::start_with(no).err().unwrap().to_string().contains("password"));
}

/// Bytes that repeat nowhere, so that a wrong place shows.
fn noise(size: usize) -> Vec<u8> {
    let mut x = 0x9e37_79b9_7f4a_7c15u64;
    (0..size / 8).flat_map(|_| { x ^= x << 13; x ^= x >> 7; x ^= x << 17; x.to_le_bytes() }).collect()
}

#[test]
fn copies_go_on_after_a_break() {
    use std::os::unix::fs::MetadataExt;
    let d = setup();
    let data = noise(40 << 20);
    fs::write(d.p("a/big"), &data).unwrap();
    let info = fs::metadata(d.p("a/big")).unwrap();
    fs::create_dir(d.p("b/a")).unwrap();
    let part = part_of(&d.p("a/big"), &info, &d.p("b/a"));
    fs::write(&part, &data[..25 << 20]).unwrap();
    let half = fs::metadata(&part).unwrap().ino();
    fs::copy(d.p("a/one.txt"), d.p("b/a/one.txt")).unwrap();
    fs::File::open(d.p("b/a/one.txt")).unwrap().set_modified(fs::metadata(d.p("a/one.txt")).unwrap().modified().unwrap()).unwrap();
    // Nobody is asked about what arrived before.
    let job = run(transfer_with(vec![d.p("a")], d.p("b"), false, true, true), Some(Choice::Cancel));
    assert!(job.errors.is_empty() && !job.cancelled, "{:?}", job.errors);
    assert!(fs::read(d.p("b/a/big")).unwrap() == data);
    let new = fs::metadata(d.p("b/a/big")).unwrap();
    assert_eq!((new.ino(), new.mtime(), new.mode()), (half, info.mtime(), info.mode()), "the half copy was not used");
    assert_eq!((d.tree("b/a"), d.read("b/a/sub/two.txt").as_str()), (d.tree("a"), "2"));

    // A damaged half is not trusted.
    fs::create_dir(d.p("c")).unwrap();
    let mut wrong = data[..20 << 20].to_vec();
    wrong[5] ^= 1;
    fs::write(part_of(&d.p("a/big"), &info, &d.p("c")), wrong).unwrap();
    let job = run(transfer(vec![d.p("a/big")], d.p("c"), false), None);
    assert!(job.errors.is_empty() && fs::read(d.p("c/big")).unwrap() == data);
    assert_eq!(d.tree("c"), ["big"]);

    // Moving again: what was moved is no error, but what was lost is one.
    let job = run(transfer_with(vec![d.p("x/big"), d.p("a/one.txt")], d.p("c"), true, false, true), None);
    assert!(job.errors.is_empty(), "{:?}", job.errors);
    assert_eq!(run(transfer_with(vec![d.p("x/none")], d.p("c"), true, false, true), None).errors.len(), 1);

    fs::write(part_of(&d.p("a/big"), &info, &d.p("c")), "half").unwrap();
    clean_parts(&[d.p("a/big")], &d.p("c"));
    assert_eq!(d.tree("c"), ["big", "one.txt"]);
}

/// Copies until it is killed. Only the next test starts it, in a process of its own.
#[test]
#[ignore]
fn copy_to_kill() {
    let Some(from) = std::env::var_os("VOXEL_FROM") else { return };
    run(transfer(vec![from.into()], std::env::var_os("VOXEL_TO").unwrap().into(), false), None);
}

#[test]
fn copies_go_on_after_a_kill() {
    use std::os::unix::fs::MetadataExt;
    let d = setup();
    let other = Dir(PathBuf::from(format!("/dev/shm/voxel-test-{}", std::process::id())));
    if fs::create_dir(&other.0).is_err() || fs::metadata(&other.0).unwrap().dev() == fs::metadata(&d.0).unwrap().dev() { return println!("SKIPPED: no second drive") }
    let data = noise(300 << 20);
    fs::write(d.p("a/big"), &data).unwrap();
    let part = part_of(&d.p("a/big"), &fs::metadata(d.p("a/big")).unwrap(), &other.0);
    let mut child = std::process::Command::new(std::env::current_exe().unwrap()).args(["--exact", "copy_to_kill", "--ignored"])
        .env("VOXEL_FROM", d.p("a/big")).env("VOXEL_TO", &other.0).stdout(std::process::Stdio::null()).spawn().unwrap();
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while fs::metadata(&part).map_or(0, |i| i.len()) < 20 << 20 && std::time::Instant::now() < end { std::thread::sleep(std::time::Duration::from_micros(200)) }
    child.kill().unwrap();
    child.wait().unwrap();
    let half = fs::metadata(&part).expect("the kill came too late").len();
    assert!(half < 300 << 20, "nothing was left to do");
    let job = run(transfer_with(vec![d.p("a/big")], other.0.clone(), false, true, true), None);
    assert!(job.errors.is_empty(), "{:?}", job.errors);
    assert!(fs::read(other.p("big")).unwrap() == data);
    assert_eq!(other.tree(""), ["big"]);
    // All bytes count twice: copied and compared.
    assert_eq!(job.progress.done.load(Relaxed), 600 << 20);
}

#[test]
fn copies_are_compared() {
    let d = setup();
    let job = Job::default();
    assert!(check_copy(&job, &d.p("a/one.txt"), &d.p("a/one.txt")).is_ok());
    d.write("b/two", "2");
    for wrong in ["b/one.txt", "b/two"] { // Another length, and another letter.
        assert!(check_copy(&job, &d.p("a/one.txt"), &d.p(wrong)).is_err(), "{wrong}");
    }
    let job = run(transfer_with(vec![d.p("a")], d.p("b"), false, true, false), None);
    assert!(job.errors.is_empty() && !job.broken);
    assert_eq!((job.progress.done.load(Relaxed), job.progress.total.load(Relaxed)), (4, 4));
    assert_eq!(d.read("b/a/sub/two.txt"), "2");
}

/// Needs a folder on a small drive: VOXEL_SMALL.
#[test]
fn full_drive() {
    let Some(small) = std::env::var_os("VOXEL_SMALL").map(PathBuf::from) else { return println!("SKIPPED: no small drive") };
    let d = setup();
    fs::write(d.p("a/big"), noise(60 << 20)).unwrap();
    let job = run(transfer(vec![d.p("a")], small.clone(), false), None);
    assert!(job.broken && !job.errors.is_empty(), "{:?}", job.errors);
    let left: Vec<_> = fs::read_dir(small.join("a")).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
    assert!(!left.iter().any(|n| n == "big" || n.contains("part")), "{left:?}");
}

#[test]
fn pictures() {
    use gtk::gdk_pixbuf::{Colorspace, Pixbuf, PixbufRotation};
    use voxel::images::{change, formats, turn, Turn};
    let d = setup();
    // Four colours in the corners show every kind of turn.
    let pix = Pixbuf::new(Colorspace::Rgb, false, 8, 64, 32).unwrap();
    for (x, y, c) in [(0, 0, 0xff0000ff_u32), (32, 0, 0x00ff00ff), (0, 16, 0x0000ffff), (32, 16, 0xffffffff)] { pix.new_subpixbuf(x, y, 32, 16).fill(c) }
    let corners = |p: &Pixbuf| {
        let (w, h, n, row, data) = (p.width(), p.height(), p.n_channels(), p.rowstride(), p.read_pixel_bytes());
        let at = |x: i32, y: i32| { let i = (y * row + x * n) as usize; data[i..i + 3].iter().map(|b| if *b > 127 { '1' } else { '0' }).collect::<String>() };
        (w, h, [at(4, 4), at(w - 5, 4), at(4, h - 5), at(w - 5, h - 5)])
    };
    let open = |name: &str| { let p = Pixbuf::from_file(d.p(name)).unwrap(); p.apply_embedded_orientation().unwrap_or(p) };
    pix.savev(d.p("a/p.png"), "png", &[]).unwrap();
    pix.savev(d.p("a/p.jpg"), "jpeg", &[("quality", "95")]).unwrap();
    let first = fs::read(d.p("a/p.jpg")).unwrap();
    let mut wanted = pix.clone();
    let mut steps = vec![];
    for how in [Turn::Right, Turn::Mirror, Turn::Left, Turn::Upside, Turn::Over, Turn::Right, Turn::Mirror, Turn::Right, Turn::Upside, Turn::Left, Turn::Left] {
        wanted = match how {
            Turn::Left => wanted.rotate_simple(PixbufRotation::Counterclockwise),
            Turn::Right => wanted.rotate_simple(PixbufRotation::Clockwise),
            Turn::Over => wanted.rotate_simple(PixbufRotation::Upsidedown),
            Turn::Mirror => wanted.flip(true),
            Turn::Upside => wanted.flip(false),
        }.unwrap();
        let mut job = run(turn(vec![d.p("a/p.png"), d.p("a/p.jpg")], how), None);
        assert!(job.errors.is_empty(), "{:?}", job.errors);
        for name in ["a/p.png", "a/p.jpg"] { assert_eq!(corners(&open(name)), corners(&wanted), "{name} {how:?}") }
        steps.push(std::mem::take(&mut job.steps));
    }
    // The picture inside the JPEG file never changed, only the mark did.
    let last = fs::read(d.p("a/p.jpg")).unwrap();
    assert!(last.ends_with(&first[20..]) && last.len() == first.len() + 36, "{} {}", last.len(), first.len());
    for s in steps.into_iter().rev() { assert!(run(undo(s), None).errors.is_empty()) }
    assert!(fs::read(d.p("a/p.jpg")).unwrap() == first);

    let job = run(change(vec![d.p("a/p.png"), d.p("a/one.txt")], Some(16), None, false), None);
    assert_eq!((job.errors.len(), corners(&open("a/p_16.png")).0, open("a/p_16.png").height()), (1, 16, 8));
    assert_eq!(run(change(vec![d.p("a/p.png")], Some(500), None, false), None).errors.len(), 1, "never larger");
    for (ending, _) in formats() {
        let job = run(change(vec![d.p("a/p.png")], None, Some(ending.into()), false), None);
        assert!(ending == "png" || job.errors.is_empty(), "{ending}: {:?}", job.errors);
        assert_eq!(corners(&open(&format!("a/p.{ending}"))), corners(&pix), "{ending}");
    }
    // A turned JPEG file keeps its camera data, and stands upright without the mark.
    run(turn(vec![d.p("a/p.jpg")], Turn::Right), None);
    let job = run(change(vec![d.p("a/p.jpg")], Some(32), None, true), None);
    assert!(job.errors.is_empty(), "{:?}", job.errors);
    let small = open("a/p.jpg");
    assert_eq!((small.width(), small.height(), Pixbuf::from_file(d.p("a/p.jpg")).unwrap().width()), (16, 32, 16));
    assert!(fs::read(d.p("a/p.jpg")).unwrap().windows(4).any(|w| w == b"Exif"));
    // Transparent parts get white behind them where the format has no transparency.
    let clear = Pixbuf::new(Colorspace::Rgb, true, 8, 8, 8).unwrap();
    clear.fill(0);
    clear.savev(d.p("a/clear.png"), "png", &[]).unwrap();
    assert!(run(change(vec![d.p("a/clear.png")], None, Some("jpg".into()), true), None).errors.is_empty());
    assert_eq!((open("a/clear.jpg").read_pixel_bytes()[0], d.p("a/clear.png").exists()), (255, false));
}

#[test]
fn index_of_names() {
    use voxel::index::Index;
    let d = setup();
    for i in 0..200 { d.write(&format!("many/{}/Report {i}.txt", i % 80), "") }
    d.write("a/.secret/report.txt", "");
    d.write("a/report", "");
    let mut index = Index::new(&d.0);
    index.refresh().unwrap();
    let names = |i: &Index, folder: &str, words: &str| -> Vec<String> { i.search(&d.p(folder), words, 1000, &|| false).0.iter().map(|e| e.name.clone()).collect() };
    for words in ["report", "*.TXT", "one", "SUB", "report 1", "nothing"] {
        let slow = RefCell::new(vec![]);
        model::find(&d.0, words, false, false, &|| false, &|batch| slow.borrow_mut().extend(batch.iter().map(|e| e.name.clone())));
        let (mut slow, mut fast) = (slow.into_inner(), names(&index, "", words));
        slow.sort();
        fast.sort();
        assert_eq!(slow, fast, "{words}");
    }
    assert_eq!(names(&index, "", "report")[0], "a/report", "the best comes first");
    assert_eq!(names(&index, "many/3", "report").len(), 3);
    let (some, full) = index.search(&d.0, "report", 10, &|| false);
    assert!(some.len() == 10 && full);

    index.save(&d.p("names")).unwrap();
    assert_eq!(fs::metadata(d.p("names")).unwrap().permissions().mode() & 0o777, 0o600);
    let mut index = Index::load(&d.p("names"), &d.0).unwrap();
    assert!(Index::load(&d.p("names"), &d.p("a")).is_none());
    // New, moved and deleted things are noticed, also deep inside.
    d.write("a/sub/new folder/deep/fresh.txt", "");
    fs::rename(d.p("many/3"), d.p("b/three")).unwrap();
    fs::remove_file(d.p("a/report")).unwrap();
    index.refresh().unwrap();
    assert_eq!(names(&index, "", "fresh"), ["a/sub/new folder/deep/fresh.txt"]);
    assert_eq!((names(&index, "b", "report").len(), index.covers(&d.p("many/3")), names(&index, "a", "report").len()), (3, false, 0));
    // A damaged file is not read, and never ends the program.
    let data = fs::read(d.p("names")).unwrap();
    for cut in [0, 5, 14, 20, 100, data.len() - 1] {
        fs::write(d.p("names"), &data[..cut]).unwrap();
        assert!(Index::load(&d.p("names"), &d.0).is_none_or(|i| i.len() < 1000), "{cut}");
    }
}

#[test]
fn faces_follow_their_folders() {
    let mut s = State::default();
    s.faces.insert("/x/a".into(), voxel::faces::Face { color: Some(0xff0000), icon: "home".into() });
    assert!(s.moved(Path::new("/x"), Path::new("/y")));
    assert_eq!(State::parse(&serde_json::to_string(&s).unwrap()).faces["/y/a"].icon, "home");
}

#[test]
fn zoom_keeps_the_spot() {
    use voxel::zoom::Lens;
    // A photo of 3000 x 2000 in a window of 760 x 480: the height decides, so it is 720 wide.
    let new = || Lens::new((760.0, 506.7), Some(3000.0), (760.0, 480.0), 1.0);
    let mut l = new();
    assert_eq!((l.scale, l.zoomed(), l.percent().as_str()), (1.0, false, "24%"));
    // What is under the mouse stays there.
    let spot = (500.0, 300.0);
    let under = |l: &Lens| { let p = l.place(); ((spot.0 - p.x) / p.w, (spot.1 - p.y) / p.h) };
    let before = under(&l);
    l.zoom(4.0, Some(spot));
    let after = under(&l);
    assert!((before.0 - after.0).abs() < 1e-9 && (before.1 - after.1).abs() < 1e-9, "{before:?} {after:?}");
    // No border shows, however far it is moved.
    for (x, y) in [(9e9, 9e9), (-9e9, -9e9)] {
        l.pan(x, y);
        let p = l.place();
        assert!(p.x <= 1e-6 && p.y <= 1e-6 && p.right() >= 760.0 - 1e-6 && p.bottom() >= 480.0 - 1e-6, "{p:?}");
    }
    // The real size, the limits, and the way back.
    l.zoom(l.full.unwrap() / l.scale, None);
    assert_eq!((l.percent().as_str(), l.place().w.round()), ("100%", 3000.0));
    l.zoom(1e9, None);
    assert_eq!(l.percent(), "1600%");
    l.zoom(1e-9, Some(spot));
    let (p, q) = (l.place(), new().place());
    assert!(!l.zoomed() && (p.x - q.x).abs() < 1e-9 && (p.y - q.y).abs() < 1e-9);
    // Small pictures start at their real size, also on dense screens. Drawings have no real size.
    let small = Lens::new((100.0, 50.0), Some(100.0), (760.0, 480.0), 2.0);
    assert_eq!((small.percent().as_str(), small.place().w), ("100%", 50.0));
    assert_eq!(Lens::new((760.0, 760.0), None, (760.0, 480.0), 1.0).percent(), "100%");
}
