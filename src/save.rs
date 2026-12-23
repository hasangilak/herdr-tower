//! What the tower keeps in files is written whole or not at all. A plain
//! `fs::write` empties the file first: on a full disk that leaves it empty or
//! cut off, and an empty config.toml reads as "everything at its default".
//!
//! - **A file** (`whole`): written beside, then swapped in. When it can't be
//!   written, the old one stays as it was, and nothing is left beside it.
//! - **A line at the end of one** (`line`): a record can't be swapped. A line
//!   the disk had no room for is cut off; the next one starts on a line of
//!   its own, so only the cut one is lost (the readers skip it).

use std::io::{Error, ErrorKind, Result, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// `path`'s new content, whole or not at all. A link is followed, a file
/// that was there keeps its mode, and one that is closed to writing is refused.
pub fn whole(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<()> {
    with_mode(path.as_ref(), bytes.as_ref(), None)
}

/// `whole`, for a secret: only the user reads it, from its first byte on.
pub fn secret(path: impl AsRef<Path>, bytes: impl AsRef<[u8]>) -> Result<()> {
    with_mode(path.as_ref(), bytes.as_ref(), Some(0o600))
}

fn with_mode(path: &Path, bytes: &[u8], mode: Option<u32>) -> Result<()> {
    // (A config.toml that is a link into a folder of the user's stays one.)
    // (One to a file that isn't there yet too: that file is made.)
    let path = std::fs::canonicalize(path)
        .or_else(|_| std::fs::read_link(path).map(|to| path.parent().unwrap_or(Path::new("")).join(to)))
        .unwrap_or_else(|_| path.to_path_buf());
    // One the user has closed (`chmod a-w`) stays as it is: swapping would get past that.
    if path.exists() {
        std::fs::OpenOptions::new().write(true).open(&path)?;
    }
    let was = std::fs::metadata(&path).ok().map(|m| m.mode() & 0o7777);
    let tmp = beside(&path)?;
    let done = (|| {
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).mode(mode.or(was).unwrap_or(0o666)).open(&tmp)?;
        put(&mut f, bytes)?;
        if let Some(m) = mode.or(was) {
            f.set_permissions(std::fs::Permissions::from_mode(m))?;
        }
        drop(f);
        std::fs::rename(&tmp, &path)
    })();
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// `whole`, written at `side` first: for a file in a folder that is watched
/// (written beside that folder, its watcher wakes once). A write that fails
/// is made again, so nothing of it stays at `side` either.
pub fn by(side: &Path, path: &Path, bytes: &[u8]) -> Result<()> {
    let done = std::fs::File::create(side).and_then(|mut f| put(&mut f, bytes)).and_then(|()| std::fs::rename(side, path));
    if done.is_err() {
        let _ = std::fs::remove_file(side);
    }
    done
}

/// A name beside `path` that no other writer has, in this program or another.
fn beside(path: &Path) -> Result<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path.file_name().ok_or_else(|| Error::new(ErrorKind::InvalidInput, format!("{} names no file", path.display())))?;
    Ok(path.with_file_name(format!(".{}.{}-{}.tmp", name.to_string_lossy(), std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed))))
}

/// `line` (without its end) as the last line of the record at `path`.
pub fn line(path: impl AsRef<Path>, line: &str) -> Result<()> {
    use std::os::unix::fs::FileExt;
    let mut f = std::fs::OpenOptions::new().create(true).read(true).append(true).open(path)?;
    // A line the disk had no room for was cut off: this one doesn't go on where it stopped.
    let len = f.metadata()?.len();
    let mut last = [b'\n'];
    let cut = len > 0 && f.read_at(&mut last, len - 1).is_ok() && last != [b'\n'];
    // One write, in append mode: writers in several programs don't interleave.
    put(&mut f, format!("{}{line}\n", if cut { "\n" } else { "" }).as_bytes())
}

fn put(f: &mut std::fs::File, bytes: &[u8]) -> Result<()> {
    #[cfg(test)]
    if let Some(room) = tests::ROOM.get() {
        f.write_all(&bytes[..bytes.len().min(room)])?;
        if bytes.len() > room {
            return Err(Error::from_raw_os_error(libc::ENOSPC));
        }
        return Ok(());
    }
    f.write_all(bytes)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::cell::Cell;

    thread_local! {
        /// A stand-in for a full disk: how many bytes a write of this thread still gets (None: all).
        pub static ROOM: Cell<Option<usize>> = const { Cell::new(None) };
    }

    /// `f`, on a disk with room for `bytes` more.
    pub fn with_room<T>(bytes: usize, f: impl FnOnce() -> T) -> T {
        ROOM.set(Some(bytes));
        let r = f();
        ROOM.set(None);
        r
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("herder-tower-save-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn names(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        v.sort();
        v
    }

    #[test]
    fn a_full_disk_leaves_the_old_file_whole_and_nothing_beside_it() {
        let d = folder("whole");
        let p = d.join("config.toml");
        whole(&p, "voice = \"on\"\n").unwrap();
        for room in [0, 1, 7] {
            let e = with_room(room, || whole(&p, "voice = \"off\"\n")).unwrap_err();
            assert_eq!(e.raw_os_error(), Some(libc::ENOSPC));
            assert_eq!((std::fs::read_to_string(&p).unwrap().as_str(), names(&d)), ("voice = \"on\"\n", vec!["config.toml".to_string()]), "room for {room}");
        }
        // One that wasn't there isn't there after it either, not even empty.
        assert!(with_room(3, || whole(d.join("new.json"), "{\"a\": 1}")).is_err());
        assert_eq!(names(&d), ["config.toml"]);
        whole(&p, "voice = \"off\"\n").unwrap();
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "voice = \"off\"\n");
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_link_stays_a_link_and_a_mode_stays_a_mode() {
        let d = folder("mode");
        std::fs::create_dir_all(d.join("dotfiles")).unwrap();
        let (real, link) = (d.join("dotfiles/tower.toml"), d.join("config.toml"));
        std::fs::write(&real, "a = 1\n").unwrap();
        std::fs::set_permissions(&real, std::fs::Permissions::from_mode(0o640)).unwrap();
        std::os::unix::fs::symlink(&real, &link).unwrap();
        whole(&link, "a = 2\n").unwrap();
        assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
        assert_eq!((std::fs::read_to_string(&real).unwrap().as_str(), std::fs::metadata(&real).unwrap().mode() & 0o777), ("a = 2\n", 0o640));
        let key = d.join("key.pem");
        secret(&key, "k").unwrap();
        assert_eq!(std::fs::metadata(&key).unwrap().mode() & 0o777, 0o600);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_closed_to_writing_stays_as_it_is_and_a_link_to_none_yet_stays_a_link() {
        let d = folder("closed");
        let p = d.join("config.toml");
        whole(&p, "a = 1\n").unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o444)).unwrap();
        for wrote in [whole(&p, "a = 2\n"), secret(&p, "a = 2\n")] {
            assert_eq!(wrote.unwrap_err().kind(), ErrorKind::PermissionDenied);
        }
        assert_eq!((std::fs::read_to_string(&p).unwrap().as_str(), std::fs::metadata(&p).unwrap().mode() & 0o777), ("a = 1\n", 0o444));
        // Opened again: written.
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        whole(&p, "a = 2\n").unwrap();
        // A link whose file isn't there yet, by a path of its own folder's and by a whole one.
        std::fs::create_dir_all(d.join("dotfiles")).unwrap();
        for (name, to) in [("near.toml", PathBuf::from("dotfiles/near.toml")), ("far.toml", d.join("dotfiles/far.toml"))] {
            std::os::unix::fs::symlink(&to, d.join(name)).unwrap();
            whole(d.join(name), "b = 1\n").unwrap();
            assert!(std::fs::symlink_metadata(d.join(name)).unwrap().file_type().is_symlink());
            assert_eq!(std::fs::read_to_string(d.join("dotfiles").join(name)).unwrap(), "b = 1\n");
        }
        assert_eq!(names(&d), ["config.toml", "dotfiles", "far.toml", "near.toml"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_write_that_fails_leaves_nothing_at_its_side_name() {
        let d = folder("by");
        let (p, side) = (d.join("kept.json"), d.join(".kept.json.1"));
        by(&side, &p, b"{}").unwrap();
        for room in [0, 3] {
            let e = with_room(room, || by(&side, &p, b"{\"a\": 1}")).unwrap_err();
            assert_eq!(e.raw_os_error(), Some(libc::ENOSPC));
            assert_eq!((names(&d), std::fs::read_to_string(&p).unwrap()), (vec!["kept.json".to_string()], "{}".into()));
        }
        // (Moving it in may fail as well.)
        assert!(by(&side, &d.join("no-folder/kept.json"), b"{}").is_err());
        assert_eq!(names(&d), ["kept.json"]);
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_line_cut_off_by_a_full_disk_takes_no_other_with_it() {
        let d = folder("line");
        let p = d.join("history.jsonl");
        line(&p, r#"{"n":1}"#).unwrap();
        assert!(with_room(4, || line(&p, r#"{"n":2}"#)).is_err());
        line(&p, r#"{"n":3}"#).unwrap();
        line(&p, r#"{"n":4}"#).unwrap();
        let read: Vec<u64> = std::fs::read_to_string(&p).unwrap().lines().filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok()).filter_map(|v| v["n"].as_u64()).collect();
        assert_eq!(read, [1, 3, 4]);
        let _ = std::fs::remove_dir_all(&d);
    }

    /// Tests the look below doesn't know for one: a file of its own, and one
    /// in a module whose tests aren't indented (a file, a piece of the line).
    const TESTS: [(&str, &str); 2] = [("orb/panel/clicks.rs", ""), ("spaces.rs", "path_in(&ui), old")];

    /// Every file is written with `whole` (or beside and swapped, as many
    /// were before it). A new `fs::write` outside the tests fails here.
    #[test]
    fn no_file_the_tower_keeps_is_written_straight_over() {
        fn sources(d: &Path, out: &mut Vec<PathBuf>) {
            for e in std::fs::read_dir(d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    sources(&p, out);
                } else if p.extension().is_some_and(|x| x == "rs") {
                    out.push(p);
                }
            }
        }
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let (mut files, mut found) = (vec![], vec![]);
        sources(&root, &mut files);
        for file in files {
            let name = file.strip_prefix(&root).unwrap().display().to_string();
            let text = std::fs::read_to_string(&file).unwrap();
            let lines: Vec<&str> = text.lines().collect();
            let mut i = 0;
            while i < lines.len() {
                let l = lines[i];
                // What only the tests have: to its closing brace, at the indent it began with. (In a
                // module, one with more right after it closes a text in a test.)
                if l.trim() == "#[cfg(test)]" {
                    let close = format!("{}}}", &l[..l.len() - l.trim_start().len()]);
                    let opens = lines[i + 1..].iter().position(|x| !x.trim_start().starts_with("#[")).map_or(i, |n| i + 1 + n);
                    if lines.get(opens).is_some_and(|x| x.trim_end().ends_with('{')) {
                        let module = lines[opens].trim_start().trim_start_matches("pub ").starts_with("mod ");
                        i = (opens..lines.len()).find(|&n| lines[n] == close && (!module || lines.get(n + 1).is_none_or(|x| x.trim().is_empty()))).unwrap_or(lines.len());
                    }
                } else if !l.trim_start().starts_with("//") && ["fs::write(", "File::create(", ".truncate(true)"].iter().any(|w| l.contains(w)) {
                    let swapped = lines[i..lines.len().min(i + 9)].iter().any(|x| x.contains("rename("));
                    if !swapped && !TESTS.iter().any(|(f, piece)| *f == name && l.contains(piece)) {
                        found.push(format!("{name}:{}: {}", i + 1, l.trim()));
                    }
                }
                i += 1;
            }
        }
        assert!(found.is_empty(), "written straight over: a full disk leaves them cut off or empty. Use `crate::save::whole`:\n{}", found.join("\n"));
    }
}
