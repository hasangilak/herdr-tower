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
    let (stem, ext) = parts(path);
    let mut at = crate::history::now_ms();
    let to = loop {
        let to = folder.join(format!("{stem}.bad-{at}.{ext}"));
        // (A name that is taken holds something: never moved onto.)
        if std::fs::symlink_metadata(&to).is_err() {
            break to;
        }
        at += 1;
    };
    std::fs::rename(path, &to)?;
    Ok(to)
}

/// "prs.json" as "prs" and "json".
fn parts(path: &Path) -> (String, String) {
    let part = |p: Option<&std::ffi::OsStr>| p.map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    (part(path.file_stem()), part(path.extension()))
}

/// The last one that was put aside in `folder` where no other was written at `path` since (there was no room for it, or
/// nothing to write): what it held is as unknown as before, and not "nothing was kept yet".
fn still_aside(path: &Path, folder: &Path) -> Option<PathBuf> {
    if std::fs::symlink_metadata(path).is_ok() {
        return None;
    }
    let (stem, ext) = parts(path);
    let (first, last) = (format!("{stem}.bad-"), format!(".{ext}"));
    let names = std::fs::read_dir(folder).ok()?.flatten().map(|f| f.file_name().to_string_lossy().into_owned());
    names.filter(|n| n.starts_with(&first) && n.ends_with(&last)).max().map(|n| folder.join(n))
}

/// Files that `or_aside` couldn't move (no room even for that): whole in their place, and never written over.
static STAYS: Mutex<Vec<PathBuf>> = Mutex::new(vec![]);

/// Before another is moved to `path`: one that is still to be put aside is, now. An error: it can't be yet, and
/// nothing may be written there.
pub fn make_way(path: &Path) -> std::io::Result<()> {
    let mut stays = STAYS.lock().unwrap_or_else(|e| e.into_inner());
    if stays.iter().any(|p| p == path) {
        match aside(path, path.parent().unwrap_or(Path::new("."))) {
            Ok(to) => eprintln!("[tower] {} is kept as {}", path.display(), to.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
        stays.retain(|p| p != path);
    }
    Ok(())
}

/// What the user is still to hear of files put aside at this start (`or_aside`).
static ASIDE: Mutex<Vec<String>> = Mutex::new(vec![]);

/// For a file that is read once, as the tower starts, and written over from
/// then on: it is tried for a moment, and one that isn't known even then is
/// put aside whole, beside itself, before anything begins without it. The
/// user hears of it (`put_aside`), at each start until another one is written.
/// `held`: what was in it, in their words. Whether it was so.
pub fn or_aside<T: DeserializeOwned + Default>(path: &Path, held: &str) -> bool {
    let folder = path.parent().unwrap_or(Path::new("."));
    let whole = |to: &Path| format!("Nothing of it is deleted: it is kept as {}.", to.display());
    let line = match read_patiently::<T>(path) {
        Err(why) => {
            let kept = aside(path, folder).map_or_else(
                |e| {
                    STAYS.lock().unwrap_or_else(|e| e.into_inner()).push(path.to_path_buf());
                    format!("It can't be put aside yet ({}), and until it is nothing is written in its place: {}.", said(&e), path.display())
                },
                |to| whole(&to),
            );
            format!("The tower couldn't read {held} as it started ({why}), so it goes on without them. {kept}")
        }
        Ok(_) => match still_aside(path, folder) {
            Some(to) => format!("The tower couldn't read {held} at an earlier start, so it goes on without them. {}", whole(&to)),
            None => return false,
        },
    };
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

    /// For whoever reads the file at `path` once, at its start, by `open`: one that is cut off is whole beside its place,
    /// alone, over two starts, and with a new one in its place the second start says no more of it.
    pub(crate) fn put_aside_once<T: DeserializeOwned + Default>(path: &Path, open: impl Fn(PathBuf)) {
        let was = "{\"open\": [{\"id\": \"o1";
        std::fs::write(path, was).unwrap();
        for start in 1..=2 {
            open(path.to_path_buf());
            let (stem, _) = parts(path);
            let kept: Vec<PathBuf> = std::fs::read_dir(path.parent().unwrap()).unwrap().map(|f| f.unwrap().path()).filter(|f| f.to_string_lossy().contains(&format!("/{stem}.bad-"))).collect();
            assert_eq!(kept.len(), 1, "start {start}: {kept:?}");
            assert_eq!(std::fs::read_to_string(&kept[0]).unwrap(), was, "start {start}");
            assert!(read::<T>(path).is_ok() && path.exists(), "start {start}");
            let lines = ASIDE.lock().unwrap().iter().filter(|l| l.contains(&*kept[0].to_string_lossy())).count();
            assert_eq!(lines, 1, "start {start}");
        }
    }

    /// For whoever writes the file at `path` by `write`: one that couldn't be put aside at the start isn't written over.
    /// It is put aside once that can be done, whole, and only then another one stands there.
    pub(crate) fn stays_until_put_aside<T: DeserializeOwned + Default>(path: &Path, write: impl Fn(&Path) -> anyhow::Result<()>) {
        let (was, dir) = ("{\"open\": [{\"id\": \"o1", path.parent().unwrap());
        let mode = |m| std::fs::set_permissions(dir, std::fs::Permissions::from_mode(m)).unwrap();
        std::fs::write(path, was).unwrap();
        // (What is written goes beside it first: that has room here, and only the way in is closed.)
        write(&dir.join("other.json")).unwrap();
        mode(0o555);
        assert!(or_aside::<T>(path, "the words"));
        assert!(write(path).is_err() && make_way(path).is_err());
        mode(0o755);
        assert_eq!(std::fs::read_to_string(path).unwrap(), was);
        for _ in 0..2 {
            write(path).unwrap();
            let kept: Vec<PathBuf> = std::fs::read_dir(dir).unwrap().map(|f| f.unwrap().path()).filter(|f| f.to_string_lossy().contains(".bad-")).collect();
            assert_eq!(kept.iter().map(|f| std::fs::read_to_string(f).unwrap()).collect::<Vec<_>>(), [was]);
            assert!(read::<T>(path).is_ok());
        }
        // One that somebody took away meanwhile is in nobody's way.
        let gone = dir.join("gone.json");
        STAYS.lock().unwrap().push(gone.clone());
        write(&gone).unwrap();
        assert!(read::<T>(&gone).is_ok());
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

    /// A file that is read once, at the start: whatever is wrong with it, it is whole beside its place, and the user hears
    /// of it. So they do at the next start, until another one is written there: never "none was kept yet". One that
    /// reads, or was never there, is left alone, whatever else lies beside it.
    #[test]
    fn a_file_that_is_read_at_the_start_only_is_put_aside_and_told() {
        for how in WAYS {
            let d = folder(&format!("start-{}", how.replace(' ', "-")));
            let p = d.join("book.json");
            for other in ["books.bad-1.json", "book.bad-1.txt"] {
                std::fs::write(d.join(other), "another's").unwrap();
            }
            assert!(!or_aside::<Book>(&p, "the words"), "{how}");
            std::fs::write(&p, r#"{"words": ["wait"]}"#).unwrap();
            assert!(!or_aside::<Book>(&p, "the words"), "{how}");
            assert!(p.exists() && std::fs::read_dir(&d).unwrap().count() == 3, "{how}");
            let was = spoil(&p, how);
            let told = |n: usize, begins: &str| {
                let kept: Vec<PathBuf> = std::fs::read_dir(&d).unwrap().map(|f| f.unwrap().path()).filter(|f| f.to_string_lossy().contains("/book.bad-") && f.extension().unwrap() == "json").collect();
                assert_eq!(kept.len(), 1, "{how}: {kept:?}");
                assert_eq!(held(&kept[0]), was, "{how}");
                let lines: Vec<String> = ASIDE.lock().unwrap().iter().filter(|l| l.contains(&*d.to_string_lossy())).cloned().collect();
                assert_eq!(lines.len(), n, "{how}: {lines:?}");
                assert!(lines[n - 1].starts_with(begins) && lines[n - 1].ends_with(&format!("it is kept as {}.", kept[0].display())), "{lines:?}");
            };
            assert!(or_aside::<Book>(&p, "the words") && !p.exists(), "{how}");
            told(1, "The tower couldn't read the words as it started (");
            assert!(or_aside::<Book>(&p, "the words") && !p.exists(), "{how}: nothing was written there since");
            told(2, "The tower couldn't read the words at an earlier start, so it goes on without them. ");
            std::fs::write(&p, r#"{"words": ["go"]}"#).unwrap();
            assert!(!or_aside::<Book>(&p, "the words"), "{how}");
            told(2, "The tower couldn't read the words at an earlier start");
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
