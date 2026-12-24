//! One way to read the files the tower keeps the user's word in (a hold, a
//! stop, a goal). There are three answers, never two:
//!
//! - **No file**: nothing was kept yet. That is the only "empty".
//! - **What it holds.**
//! - **Not known**: it is there and can't be read, or what it holds isn't
//!   what this tower reads (cut off, or written by a later one). Whatever it
//!   may hold counts as said: what depends on it waits, and it is never
//!   written over. It is tried again; the user may go on without it, and
//!   then it is put aside (`aside`), never deleted.

use serde::Serialize;
use serde::de::DeserializeOwned;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

/// Why a file isn't known, in words for a person: "permission denied".
pub type Unread = String;

/// What `path` holds; no file: nothing yet. (An empty file isn't nothing: something was in it.)
pub fn read<T: DeserializeOwned + Default>(path: &Path) -> Result<T, Unread> {
    match std::fs::read_to_string(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(said(&e)),
        Ok(t) if t.trim().is_empty() => Err("it is empty".into()),
        Ok(t) => serde_json::from_str(&t).map_err(|e| format!("its content isn't what this tower reads: {e}")),
    }
}

/// `read`, tried again for half a second: a program out of file handles, or
/// a disk that answers late, is over by then. For what is done once (a
/// change, a start), not for what looks every few seconds anyway.
pub fn read_patiently<T: DeserializeOwned + Default>(path: &Path) -> Result<T, Unread> {
    let mut last = read(path);
    for wait in [100, 200, 200] {
        if last.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_millis(wait));
        last = read(path);
    }
    last
}

/// What a file is written with. What can't be told in JSON is an error, never an empty file.
pub fn bytes<T: Serialize>(what: &T) -> std::io::Result<Vec<u8>> {
    serde_json::to_vec_pretty(what).map_err(std::io::Error::other)
}

/// Puts the file at `path` aside, whole, under a name of its own in `folder`:
/// "prs.bad-1798000000000.json". Where it is now. It can't be read, so it is
/// moved, not copied; when it can't be moved, it stays.
pub fn aside(path: &Path, folder: &Path) -> std::io::Result<PathBuf> {
    let to = free_name(path, folder);
    std::fs::rename(path, &to)?;
    Ok(to)
}

/// `aside`, and it stays where it is too until another one is moved into its place (never written into it: that would be
/// in both). With no room for that one, the next start finds it as this one did, and not "no file: nothing was kept yet".
fn aside_until_written(path: &Path, folder: &Path) -> std::io::Result<PathBuf> {
    let to = free_name(path, folder);
    match std::fs::hard_link(path, &to) {
        Ok(()) => Ok(to),
        // (A folder in its place, or a disk without such names.)
        Err(_) => aside(path, folder),
    }
}

/// A name for the file at `path` in `folder` that nothing has yet.
fn free_name(path: &Path, folder: &Path) -> PathBuf {
    let part = |p: Option<&std::ffi::OsStr>| p.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let (stem, ext) = (part(path.file_stem()), part(path.extension()));
    let mut at = crate::history::now_ms();
    loop {
        let to = folder.join(format!("{stem}.bad-{at}.{ext}"));
        // (A name that is taken holds something: never moved onto.)
        if std::fs::symlink_metadata(&to).is_err() {
            break to;
        }
        at += 1;
    }
}

/// What the user is still to hear of files put aside at this start (`or_aside`).
static ASIDE: Mutex<Vec<String>> = Mutex::new(vec![]);

/// For a file that is read once, as the tower starts, and written over from
/// then on: it is tried for a moment, and one that isn't known even then is
/// put aside whole, beside itself, before anything begins without it. The
/// user hears of it (`put_aside`). `held`: what was in it, in their words.
/// Whether it was so.
pub fn or_aside<T: DeserializeOwned + Default>(path: &Path, held: &str) -> bool {
    let Err(why) = read_patiently::<T>(path) else { return false };
    let kept = match aside_until_written(path, path.parent().unwrap_or(Path::new("."))) {
        Ok(to) => format!("Nothing of it is deleted: it is kept as {}.", to.display()),
        Err(e) => format!("It couldn't be put aside either ({}): {}.", said(&e), path.display()),
    };
    let line = format!("The tower couldn't read {held} as it started ({why}), so it goes on without them. {kept}");
    eprintln!("[tower] {line}");
    ASIDE.lock().unwrap_or_else(|e| e.into_inner()).push(line);
    true
}

/// The lines of `or_aside` nobody has said yet, once.
pub fn put_aside() -> Vec<String> {
    std::mem::take(&mut *ASIDE.lock().unwrap_or_else(|e| e.into_inner()))
}

fn said(e: &std::io::Error) -> String {
    match e.kind() {
        ErrorKind::PermissionDenied => "permission denied".into(),
        ErrorKind::InvalidData => "it isn't text".into(),
        _ => e.to_string(),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// The ways the file at `path` stops being known: closed to the tower,
    /// cut off, another shape, empty.
    pub(crate) const WAYS: [&str; 4] = ["closed", "cut off", "another shape", "empty"];

    /// Makes `path` unknown in that way; what is in it then (`mend` gives `good` back).
    pub(crate) fn spoil(path: &Path, how: &str) -> Vec<u8> {
        let good = std::fs::read(path).unwrap();
        match how {
            "closed" => std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o000)).unwrap(),
            "cut off" => std::fs::write(path, &good[..good.len() / 2]).unwrap(),
            "another shape" => std::fs::write(path, "[7]").unwrap(),
            _ => std::fs::write(path, "").unwrap(),
        }
        held(path)
    }

    /// What is in `path`, closed or not (and closed again after).
    pub(crate) fn held(path: &Path) -> Vec<u8> {
        let was = std::fs::metadata(path).unwrap().permissions();
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        let b = std::fs::read(path).unwrap();
        std::fs::set_permissions(path, was).unwrap();
        b
    }

    pub(crate) fn mend(path: &Path, good: &[u8]) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o644)).unwrap();
        std::fs::write(path, good).unwrap();
    }

    #[derive(Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
    #[serde(default)]
    struct Book {
        words: Vec<String>,
    }

    fn folder(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("herder-tower-kept-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn only_a_missing_file_is_empty() {
        let d = folder("read");
        let p = d.join("book.json");
        assert_eq!(read::<Book>(&p), Ok(Book::default()));
        std::fs::write(&p, r#"{"words": ["wait"]}"#).unwrap();
        assert_eq!(read::<Book>(&p), Ok(Book { words: vec!["wait".into()] }));
        // Closed, cut off, of another shape, no text, or empty: not known, and it says why.
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
        assert_eq!(read::<Book>(&p), Err("permission denied".into()));
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
        for (bytes, why) in [(&b"{\"words\": [\"wa"[..], "its content isn't what this tower reads"), (b"{\"words\": 7}", "its content isn't what this tower reads"), (b"\xff\xfe", "it isn't text"), (b" \n", "it is empty"), (b"", "it is empty")] {
            std::fs::write(&p, bytes).unwrap();
            let e = read::<Book>(&p).unwrap_err();
            assert!(e.starts_with(why), "{e}");
        }
        let _ = std::fs::remove_dir_all(&d);
    }

    /// A file that is read once, at the start: whatever is wrong with it, it is whole beside its place, also once another
    /// is written there, and the user hears of it. Until that is written it is found again, never "none was kept yet".
    /// One that reads, or isn't there, is left alone.
    #[test]
    fn a_file_that_is_read_at_the_start_only_is_put_aside_and_told() {
        for how in WAYS {
            let d = folder(&format!("start-{}", how.replace(' ', "-")));
            let p = d.join("book.json");
            or_aside::<Book>(&p, "the words");
            std::fs::write(&p, r#"{"words": ["wait"]}"#).unwrap();
            or_aside::<Book>(&p, "the words");
            assert!(p.exists() && std::fs::read_dir(&d).unwrap().count() == 1, "{how}");
            let was = spoil(&p, how);
            or_aside::<Book>(&p, "the words");
            assert!(read::<Book>(&p).is_err(), "{how}: still there");
            std::fs::write(d.join("new"), r#"{"words": ["go"]}"#).unwrap();
            std::fs::rename(d.join("new"), &p).unwrap();
            let kept = std::fs::read_dir(&d).unwrap().map(|f| f.unwrap().path()).find(|f| *f != p).unwrap();
            assert_eq!((held(&kept), read::<Book>(&p)), (was, Ok(Book { words: vec!["go".into()] })), "{how}");
            let told: Vec<String> = ASIDE.lock().unwrap().iter().filter(|l| l.contains(&*d.to_string_lossy())).cloned().collect();
            assert_eq!(told.len(), 1, "{how}: {told:?}");
            assert!(told[0].starts_with("The tower couldn't read the words as it started (") && told[0].ends_with(&format!("it is kept as {}.", kept.display())), "{told:?}");
            let _ = std::fs::remove_dir_all(&d);
        }
    }

    #[test]
    fn a_file_that_reads_again_in_a_moment_is_waited_for() {
        let d = folder("patient");
        let p = d.join("book.json");
        std::fs::write(&p, "{").unwrap();
        assert!(read_patiently::<Book>(&p).is_err());
        let later = p.clone();
        let t = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(150));
            let tmp = later.with_extension("new");
            std::fs::write(&tmp, r#"{"words": ["wait"]}"#).unwrap();
            std::fs::rename(&tmp, &later).unwrap();
        });
        assert_eq!(read_patiently::<Book>(&p), Ok(Book { words: vec!["wait".into()] }));
        t.join().unwrap();
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn a_file_put_aside_is_whole_and_never_lands_on_another() {
        let d = folder("aside");
        let p = d.join("ui/book.json");
        std::fs::create_dir_all(d.join("ui")).unwrap();
        let mut there = vec![];
        for n in 0..3 {
            std::fs::write(&p, format!("cut off {n}")).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o000)).unwrap();
            there.push(aside(&p, &d).unwrap());
            assert!(!p.exists());
        }
        for (n, to) in there.iter().enumerate() {
            let name = to.file_name().unwrap().to_string_lossy().into_owned();
            assert!(name.starts_with("book.bad-") && name.ends_with(".json"), "{name}");
            std::fs::set_permissions(to, std::fs::Permissions::from_mode(0o644)).unwrap();
            assert_eq!(std::fs::read_to_string(to).unwrap(), format!("cut off {n}"));
        }
        assert!(aside(&p, &d).is_err(), "nothing there: nothing is moved, and it says so");
        let _ = std::fs::remove_dir_all(&d);
    }
}
