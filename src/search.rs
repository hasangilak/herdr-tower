//! What a search through whole folders (`grep -r`, `rg`) would show: whether
//! a key file (`.env`, `server.pem`) is among the files it reads. Only names
//! are looked at, never what is in a file. What a search leaves out counts
//! only in its plainest forms, each run for real with `grep`, with the
//! `ugrep` sessions have in its place, and with `rg`; any other counts as if
//! nothing were left out.
//!
//! It never looks where macOS asks the user before a program may (`asked`):
//! a question in the tower's name, out of nowhere, would be worse than what
//! the look is for. What is there isn't known.
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How many names all the searches of one command may still go through, and
/// for how long: what is in a folder with more isn't known.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    names: usize,
    time: Duration,
}

impl Default for Budget {
    fn default() -> Self {
        // (Tests run beside many others: there the names are what counts.)
        Budget { names: 20_000, time: Duration::from_millis(if cfg!(test) { 10_000 } else { 100 }) }
    }
}

/// Folders not looked into: what they hold is git's, built, or a package's.
const NOT_INTO: &[&str] = &[".git", "node_modules", "target", ".next", ".venv", "venv", "vendor", "Pods", "site-packages", "__fixtures__", "fixtures", "testdata"];

/// How a search is called, as far as it says which files it reads.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Search {
    /// It goes through whole folders. (Without it the `grep` of a session, which
    /// is `ugrep`, still reads the files right in a folder it is given.)
    pub through: bool,
    /// `-3`: three lines around, and to `ugrep` how deep it goes, in the folder
    /// it is in when it is given none, whatever it is fed.
    deeper: bool,
    /// It prints which files, or how many lines, not what is in them.
    names_only: bool,
    /// It reads hidden files too.
    hidden: bool,
    follows: bool,
    /// An option that isn't on the lists: how it goes on isn't known.
    pub unknown: bool,
    /// Only files with these names or endings, when that is all it says.
    only: Vec<String>,
    leaves_files: Vec<String>,
    leaves_folders: Vec<String>,
    /// Which of its words are the files and folders.
    pub places: Vec<usize>,
}

/// `*.ts`, `.env`, `package.json`: nothing but a name or an ending.
fn plain(pattern: &str) -> bool {
    let name = pattern.strip_prefix('*').filter(|p| p.starts_with('.')).unwrap_or(pattern);
    !name.is_empty() && name != "." && name != ".." && name.chars().all(|c| c.is_ascii_alphanumeric() || "._-".contains(c))
}

/// The shell's `{a,b}`: each of the paths it stands for. None: one that isn't plain.
pub fn braces(path: &str) -> Option<Vec<String>> {
    let mut out = vec![];
    let mut to_do = vec![(path.to_string(), 0)];
    while let Some((text, from)) = to_do.pop() {
        let Some(open) = text[from..].find('{').map(|k| from + k) else {
            out.push(text);
            continue;
        };
        let inner = &text[open + 1..text[open..].find('}').map(|k| open + k)?];
        if inner.contains('{') || inner.contains("..") || out.len() + to_do.len() > 64 {
            return None;
        }
        // (`{}` and `{a}` are only that.)
        if !inner.contains(',') {
            to_do.push((text.clone(), open + inner.len() + 2));
            continue;
        }
        let rest = &text[open + inner.len() + 2..];
        to_do.extend(inner.split(',').map(|x| (format!("{}{x}{rest}", &text[..open]), open + x.len())));
    }
    Some(out)
}

/// Whether a file or folder `name` is meant by `part` of a path with a `*`
/// in it. (With another pattern, `?` or `[…]`: any may be.)
fn named(part: &str, name: &str) -> bool {
    if part.contains(['?', '[']) {
        return true;
    }
    // (A `*` is no dot at the beginning.)
    if name.starts_with('.') && !part.starts_with('.') {
        return false;
    }
    let pieces: Vec<&str> = part.split('*').collect();
    let (first, last) = (pieces[0], pieces[pieces.len() - 1]);
    let Some(mut rest) = name.strip_prefix(first).and_then(|n| n.strip_suffix(last)) else { return false };
    pieces[1..pieces.len() - 1].iter().all(|p| match rest.find(p) {
        Some(k) => {
            rest = &rest[k + p.len()..];
            true
        }
        None => false,
    })
}

/// Folders of a home that macOS asks about first, and those of cloud drives
/// (by the first word of their name), which may have to be fetched.
const ASKED: &[&str] = &["documents", "desktop", "downloads", "library", "pictures", "movies", "music", ".trash"];
const CLOUDS: &[&str] = &["dropbox", "onedrive", "google", "googledrive", "icloud", "box", "creative", "nextcloud", "owncloud", "pcloud", "mega", "proton", "sync", "synologydrive", "seafile"];

/// Whether macOS may ask the user before a program looks at `path`, or it is
/// on another volume (`volumes`: where those are) or in another's home.
fn asked(path: &Path, home: &str, volumes: &[String]) -> bool {
    let text = path.to_string_lossy().to_lowercase();
    let text = text.strip_prefix("/system/volumes/data").unwrap_or(&text);
    let home = home.trim_end_matches('/').to_lowercase();
    let within = |folder: &str| text.strip_prefix(folder).is_some_and(|r| r.is_empty() || r.starts_with('/'));
    if ["/volumes", "/network", "/net", "/system/volumes"].iter().any(|v| within(v)) || volumes.iter().any(|v| within(&v.to_lowercase())) {
        return true;
    }
    let of_home = |rest: &str| {
        let name = rest.split('/').next().unwrap_or("");
        ASKED.contains(&name) || CLOUDS.contains(&name.split(|c: char| !c.is_alphanumeric()).next().unwrap_or(""))
    };
    if !home.is_empty() && within(&home) {
        return of_home(text[home.len()..].trim_start_matches('/'));
    }
    let Some((user, rest)) = text.strip_prefix("/users/").map(|r| r.split_once('/').unwrap_or((r, ""))) else { return false };
    user != "shared" && (home.starts_with("/users/") && !home.starts_with(&format!("/users/{user}/")) || of_home(rest))
}

/// Where other volumes than the Mac's own are. (Asked of the system's own
/// list: none of them is touched.)
fn volumes() -> Option<Vec<String>> {
    // SAFETY: the first call only counts; the second is given a list of that length, and says how much of it is filled.
    let list = unsafe {
        let n = libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT);
        let mut list: Vec<libc::statfs> = Vec::with_capacity(usize::try_from(n).ok()? + 8);
        let size = i32::try_from(list.capacity() * std::mem::size_of::<libc::statfs>()).ok()?;
        let n = libc::getfsstat(list.as_mut_ptr(), size, libc::MNT_NOWAIT);
        list.set_len(usize::try_from(n).ok()?.min(list.capacity()));
        list
    };
    // SAFETY: the system ends each name with a zero.
    let at = |s: &libc::statfs| unsafe { std::ffi::CStr::from_ptr(s.f_mntonname.as_ptr()) }.to_string_lossy().into_owned();
    Some(list.iter().map(at).filter(|m| m != "/" && m != "/dev" && !m.starts_with("/System/Volumes/")).collect())
}

/// Endings that a file of plain text has, and no folder.
const TEXTS: &[&str] = &[".txt", ".md", ".jsonl", ".log"];

/// Why a look at the disk says nothing.
const ASKS: &str = "it searches where macOS may ask first";
const MANY: &str = "it searches too many files to know them all";
const CLOSED: &str = "it searches a folder that can't be read";

/// One look at the disk: every step on it goes through `real` and `names`.
struct Look {
    home: String,
    volumes: Vec<String>,
    left: Budget,
    began: Instant,
}

impl Look {
    fn may(&self, path: &Path) -> Result<(), &'static str> {
        if asked(path, &self.home, &self.volumes) { Err(ASKS) } else { Ok(()) }
    }

    /// Where `path` really is, link by link: each step is known to be one
    /// that may be looked at before it is.
    fn real(&self, path: &str) -> Result<PathBuf, &'static str> {
        let steps = |p: &str| p.split('/').filter(|c| !c.is_empty()).rev().map(String::from).collect::<Vec<_>>();
        let (mut ahead, mut at, mut links) = (steps(path), PathBuf::from("/"), 0);
        while let Some(c) = ahead.pop() {
            match c.as_str() {
                "." => continue,
                ".." => {
                    at.pop();
                    continue;
                }
                _ => {}
            }
            let next = at.join(&c);
            self.may(&next)?;
            match std::fs::symlink_metadata(&next) {
                Ok(m) if m.file_type().is_symlink() => {
                    links += 1;
                    let to = std::fs::read_link(&next).ok().and_then(|t| t.to_str().map(String::from)).filter(|_| links < 30).ok_or(CLOSED)?;
                    if to.starts_with('/') {
                        at = PathBuf::from("/");
                    }
                    ahead.extend(steps(&to));
                }
                Ok(_) => at = next,
                Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => at = next,
                // It may be anything, also a link: the command can open what is shut to the tower.
                Err(_) => return Err(CLOSED),
            }
        }
        Ok(at)
    }

    /// The names in `folder` (as `real` says it), and what each is.
    fn names(&mut self, folder: &Path) -> Result<Vec<(String, std::fs::FileType)>, &'static str> {
        self.may(folder)?;
        if self.began.elapsed() >= self.left.time {
            return Err(MANY);
        }
        let list = match std::fs::read_dir(folder) {
            Ok(list) => list,
            Err(e) if matches!(e.raw_os_error(), Some(libc::ENOENT | libc::ENOTDIR)) => return Ok(vec![]),
            Err(_) => return Err(CLOSED),
        };
        let mut out = vec![];
        for e in list {
            self.left.names = self.left.names.checked_sub(1).ok_or(MANY)?;
            if self.left.names % 256 == 0 && self.began.elapsed() >= self.left.time {
                return Err(MANY);
            }
            let e = e.map_err(|_| CLOSED)?;
            out.push((e.file_name().to_string_lossy().into_owned(), e.file_type().map_err(|_| CLOSED)?));
        }
        Ok(out)
    }

    /// What `path` means to the shell: itself, or, with a `*` in it, each
    /// file and folder that has such a name.
    fn meant(&mut self, path: &str) -> Result<Vec<String>, &'static str> {
        let mut at = vec![String::new()];
        for part in path.split('/').filter(|p| !p.is_empty()) {
            if !part.contains(['*', '?', '[']) {
                at.iter_mut().for_each(|a| *a = format!("{a}/{part}"));
                continue;
            }
            let mut next = vec![];
            for a in at {
                if part == "**" {
                    // (To zsh all folders below, and the one it stands in.)
                    let mut below = VecDeque::from([a]);
                    while let Some(d) = below.pop_front() {
                        let folder = self.real(&d)?;
                        let names = self.names(&folder)?;
                        below.extend(names.iter().filter(|(n, t)| t.is_dir() && !n.starts_with('.') && !NOT_INTO.contains(&n.as_str())).map(|(n, _)| format!("{d}/{n}")));
                        next.push(d);
                    }
                } else {
                    let folder = self.real(&a)?;
                    next.extend(self.names(&folder)?.into_iter().filter(|(n, _)| named(part, n)).map(|(n, _)| format!("{a}/{n}")));
                }
            }
            at = next;
        }
        Ok(at)
    }
}

/// Endings of code and text: no key file has one.
const NO_KEYS: &[&str] = &["*.ts", "*.tsx", "*.mts", "*.cts", "*.js", "*.jsx", "*.mjs", "*.cjs", "*.vue", "*.svelte", "*.astro", "*.css", "*.scss", "*.html", "*.md", "*.mdx", "*.py", "*.go", "*.rs", "*.java", "*.kt", "*.swift", "*.rb", "*.php", "*.c", "*.h", "*.cpp", "*.sh", "*.sql", "*.graphql", "*.proto"];

fn fits(pattern: &str, name: &str) -> bool {
    match pattern.strip_prefix('*') {
        Some(end) => name.ends_with(end),
        None => name == pattern,
    }
}

/// Reads how `prog` is called with `args`. None: it is no search.
pub fn read(prog: &str, args: &[&str]) -> Option<Search> {
    let rg = prog == "rg";
    if !rg && !matches!(prog, "grep" | "egrep" | "fgrep") {
        return None;
    }
    let short = if rg { "efgtTABCmMjrEd" } else { "efmABCdD" };
    // Those without a value.
    let flags = if rg { "nNiSsvwxoFPUHhIclquazLp0.Vb" } else { "nHhiIwxvosEFGPaUzbyTqlLcrRSpuV0123456789" };
    let bare: &[&str] = if rg {
        &[
            "line-number", "no-line-number", "column", "no-column", "heading", "no-heading", "vimgrep", "trim", "multiline", "multiline-dotall", "pcre2", "ignore-case", "smart-case", "case-sensitive", "fixed-strings", "word-regexp", "line-regexp", "invert-match", "only-matching", "with-filename",
            "no-filename", "no-messages", "no-ignore", "no-ignore-vcs", "no-ignore-parent", "no-ignore-global", "no-ignore-dot", "no-config", "text", "stats", "passthru", "pretty", "null", "null-data", "crlf", "one-file-system", "byte-offset", "line-buffered", "max-columns-preview", "search-zip", "version", "help",
        ]
    } else {
        &[
            "line-number", "ignore-case", "no-ignore-case", "with-filename", "no-filename", "invert-match", "word-regexp", "line-regexp", "only-matching", "no-messages", "extended-regexp", "fixed-strings", "basic-regexp", "perl-regexp", "text", "binary", "byte-offset", "null", "null-data", "line-buffered",
            "initial-tab", "color", "colour", "version", "help",
        ]
    };
    let long: &[&str] = if rg {
        &[
            "regexp", "file", "glob", "iglob", "type", "type-not", "type-add", "type-clear", "after-context", "before-context", "context", "max-count", "max-columns", "max-depth", "max-filesize", "threads", "replace", "encoding", "engine", "sort", "sortr", "color", "colors", "pre", "pre-glob",
            "path-separator", "context-separator", "field-match-separator", "field-context-separator", "ignore-file", "dfa-size-limit", "regex-size-limit", "hostname-bin", "hyperlink-format",
        ]
    } else {
        &["regexp", "file", "max-count", "after-context", "before-context", "context", "include", "exclude", "exclude-dir", "exclude-from", "directories", "devices", "label", "binary-files"]
    };
    let mut s = Search { through: rg, ..Default::default() };
    // (An "only these" that isn't plain, or of a kind of file: every file.)
    let (mut any, mut given, mut unrestricted) = (false, false, 0);
    let mut words = vec![];
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        if a == "--" {
            words.extend(i + 1..args.len());
            break;
        }
        // Each of its options, with its value: `-rn`, `-e x`, `-ex`, `--include=x`, `--include x`.
        let mut options: Vec<(String, String)> = vec![];
        if let Some(l) = a.strip_prefix("--") {
            match l.split_once('=') {
                Some((name, v)) => options.push((name.into(), v.into())),
                None if long.contains(&l) => {
                    i += 1;
                    options.push((l.into(), args.get(i).unwrap_or(&"").to_string()));
                }
                None => options.push((l.into(), String::new())),
            }
        } else if a.len() > 1 && a.starts_with('-') {
            let letters: Vec<char> = a[1..].chars().collect();
            for (k, c) in letters.iter().enumerate() {
                if !short.contains(*c) {
                    options.push((c.to_string(), String::new()));
                    continue;
                }
                let mut v: String = letters[k + 1..].iter().collect();
                if v.is_empty() {
                    i += 1;
                    v = args.get(i).unwrap_or(&"").to_string();
                }
                options.push((c.to_string(), v.trim_start_matches('=').into()));
                break;
            }
        } else {
            words.push(i);
        }
        for (name, v) in options {
            match name.as_str() {
                "e" | "regexp" | "f" | "file" => given = true,
                // (To rg `-L` is: go after links.)
                "L" | "follow" if rg => s.follows = true,
                "l" | "L" | "c" | "q" | "files-with-matches" | "files-without-match" | "count" | "quiet" | "silent" => s.names_only = true,
                "files" | "count-matches" | "type-list" if rg => {
                    s.names_only = true;
                    given = true;
                }
                "hidden" | "." if rg => s.hidden = true,
                "u" | "unrestricted" if rg => unrestricted += 1,
                // (Whatever the case of its letters: which files isn't told.)
                "iglob" if rg && !v.starts_with('!') => any = true,
                "g" | "glob" | "iglob" if rg => match v.strip_prefix('!') {
                    Some(v) if plain(v) => {
                        s.leaves_files.push(v.into());
                        s.leaves_folders.push(v.into());
                    }
                    Some(_) => {}
                    None if plain(&v) => s.only.push(v),
                    None => any = true,
                },
                "include" => match plain(&v) {
                    true => s.only.push(v),
                    false => any = true,
                },
                "exclude" if plain(&v) => s.leaves_files.push(v),
                "exclude-dir" if plain(&v) && !v.starts_with('*') => s.leaves_folders.push(v),
                "r" | "R" | "recursive" | "dereference-recursive" | "directories" | "d" if !rg => {
                    s.through |= !matches!(name.as_str(), "d" | "directories") || v.starts_with("rec");
                    s.follows |= name == "R" || name == "dereference-recursive";
                }
                n if !rg && n.starts_with(|c: char| c.is_ascii_digit()) => s.deeper = true,
                // (`-S`: to some it is to go after links.)
                "S" if !rg => s.follows = true,
                // (Long ones cut short, `--recurs`, are none of these.)
                n => s.unknown |= !(n.len() == 1 && (flags.contains(n) || short.contains(n)) || n.len() > 1 && (bare.contains(&n) || long.contains(&n))),
            }
        }
        i += 1;
    }
    s.hidden |= !rg || unrestricted > 1;
    // (Which of them counts when a file is both left out and asked for is for each program to say.)
    if any || !s.only.is_empty() {
        s.leaves_files.clear();
        if rg {
            s.leaves_folders.clear();
        }
        // (A name asked for of rg is read though it is hidden.)
        s.hidden = true;
    }
    if any {
        s.only.clear();
    }
    s.places = words.into_iter().skip(usize::from(!given)).collect();
    Some(s)
}

impl Search {
    /// It reads the folder it is in when it is given no other.
    pub fn here(&self) -> bool {
        self.places.is_empty() && (self.through || self.deeper)
    }

    /// It prints what is in the files it reads, and not only in code.
    pub fn shows(&self) -> bool {
        !self.names_only && (self.only.is_empty() || !self.only.iter().all(|o| NO_KEYS.contains(&o.as_str())))
    }

    fn reads(&self, name: &str) -> bool {
        (self.hidden || !name.starts_with('.')) && (self.only.is_empty() || self.only.iter().any(|o| fits(o, name))) && !self.leaves_files.iter().any(|x| fits(x, name))
    }

    fn goes_into(&self, name: &str) -> bool {
        (self.hidden || !name.starts_with('.')) && !NOT_INTO.contains(&name) && !self.leaves_folders.iter().any(|x| fits(x, name))
    }

    /// Whether one of `places` (as the shell is given them) is a file that
    /// `is_key` takes for one, or a folder with one below that it reads. An
    /// error: why that isn't known (`left` isn't enough, or it isn't to be
    /// looked at; `home`: the user's). In a thread of its own: a disk that
    /// doesn't answer holds nobody up.
    pub fn reaches(&self, places: Vec<String>, home: &str, left: &mut Budget, is_key: fn(&str) -> bool) -> Result<bool, &'static str> {
        // (It reads what it is fed: `ls | grep x`.)
        if places.is_empty() {
            return Ok(false);
        }
        let (began, given) = (Instant::now(), *left);
        let (tell, told) = std::sync::mpsc::channel();
        let (s, home) = (self.clone(), home.to_string());
        std::thread::spawn(move || {
            let mut look = Look { home, volumes: vec![], left: given, began };
            let found = volumes().ok_or(CLOSED).and_then(|v| {
                look.volumes = v;
                s.any(places, &mut look, is_key)
            });
            let _ = tell.send((found, look.left.names));
        });
        let (found, names) = told.recv_timeout(given.time).unwrap_or((Err(MANY), 0));
        *left = Budget { names, time: given.time.saturating_sub(began.elapsed()) };
        found
    }

    fn any(&self, places: Vec<String>, look: &mut Look, is_key: fn(&str) -> bool) -> Result<bool, &'static str> {
        for place in places {
            // One file of plain text, by its whole name (`~/Library/…/notes.txt`): that says what it is, without a
            // look. (Not any name with a dot: `shop.v2` and `next.js` are folders. Where a link leads isn't seen.)
            let named = !self.through && !self.deeper && TEXTS.iter().any(|t| place.ends_with(t)) && !place.contains(['*', '?', '[']);
            if named && look.may(Path::new(&place)).is_err() {
                if is_key(&place) {
                    return Ok(true);
                }
                continue;
            }
            for p in look.meant(&place)? {
                let real = look.real(&p)?;
                let folder = std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_dir());
                if if folder { self.below(real, look, is_key)? } else { is_key(&p) || is_key(&real.to_string_lossy()) } {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Whether a key file is right in `folder`, or anywhere below when it goes through folders.
    fn below(&self, folder: PathBuf, look: &mut Look, is_key: fn(&str) -> bool) -> Result<bool, &'static str> {
        let mut next = VecDeque::from([folder]);
        while let Some(d) = next.pop_front() {
            for (name, kind) in look.names(&d)? {
                let mut path = d.join(&name);
                let mut folder = kind.is_dir();
                if kind.is_symlink() && self.follows {
                    if self.reads(&name) && is_key(&path.to_string_lossy()) {
                        return Ok(true);
                    }
                    path = look.real(&path.to_string_lossy())?;
                    folder = std::fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir());
                }
                if folder {
                    if (self.through || self.deeper) && self.goes_into(&name) {
                        next.push_back(path);
                    }
                } else if self.reads(&name) && is_key(&path.to_string_lossy()) {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up project: a key file at its top and one in `conf`, code beside them.
    fn project(name: &str) -> std::path::PathBuf {
        let d = Path::new(env!("CARGO_MANIFEST_DIR")).join(format!("target/command-tests/search-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        for f in ["src", "conf", "node_modules/cart"] {
            std::fs::create_dir_all(d.join(f)).unwrap();
        }
        for f in [".env", "conf/.env", "conf/a.ts", "src/b.ts", "package.json", "node_modules/cart/test.pem"] {
            std::fs::write(d.join(f), "x\n").unwrap();
        }
        d
    }

    fn shows(d: &Path, line: &str) -> bool {
        let words: Vec<&str> = line.split(' ').collect();
        let s = read(words[0], &words[1..]).unwrap();
        let places: Vec<String> = if s.here() { vec![String::new()] } else { s.places.iter().flat_map(|i| braces(words[i + 1]).unwrap()).collect() };
        let places = places.iter().map(|p| d.join(p).to_str().unwrap().trim_end_matches('/').to_string()).collect();
        s.unknown || s.shows() && s.reaches(places, d.to_str().unwrap(), &mut Budget::default(), |f| f.ends_with(".env") || f.ends_with(".pem")) == Ok(true)
    }

    /// Each of these was run with `grep`, `ugrep` or `rg` in such a project, and printed the key.
    #[test]
    fn a_search_that_prints_a_key_file_is_seen() {
        let d = project("shows");
        let missed: Vec<&str> = [
            "grep -r KEY .", "grep -rn KEY", "grep -R KEY .", "grep --recursive KEY .", "grep --recurs KEY .", "grep -d recurse KEY .", "grep --directories=recurse KEY .", "grep -re KEY .", "grep -r -e KEY .", "grep -rA1 KEY .", "grep -r -m 1 KEY .", "grep -r KEY -- .",
            "grep -rn KEY conf", "grep -rn KEY src conf", "grep -rn KEY c*", "grep -rn KEY */", "grep -rn KEY ./c?nf", "egrep -r KEY .", "fgrep -rn KEY .", "grep KEY .", "grep -n KEY conf/ src/", "grep -3 KEY conf", "grep -3 KEY",
            // What it says it leaves out isn't that file.
            "grep -r --exclude-dir=conf KEY .", "grep KEY {conf,src}/.e*", "grep KEY {conf,src}", "grep KEY c[o]nf/.*", "grep KEY **/.e*", "grep KEY */.e*v", "grep KEY {,x}node_modules/c*t/*.p*m", "grep -r --exclude-dir=.env KEY .", "grep -r --exclude-dir=.* KEY .", "grep -r --exclude-dir=* KEY .", "grep -r --exclude-dir=node_modules/* KEY .", "grep -r --exclude=conf KEY .", "grep -r --exclude=[x]env KEY .", "grep -r --exclude=.ENV KEY .",
            "grep -r --exclude=node_modules/* KEY .", "grep -r --exclude=nowhere/.env KEY .", "grep -r --exclude=*.ts KEY .", "grep -r --exclude=.env --include=* KEY .", "grep -r --exclude-from=/dev/null KEY .", "rg --hidden -g !node_modules/** KEY .", "rg --hidden -g !**/dist KEY .", "rg --hidden -g !dist/* KEY",
            "rg --hidden -g !.env -g * KEY .", "rg --hidden -g !.env/ KEY .", "rg --hidden -g !src/.env KEY .", "rg --hidden --iglob !.ENV KEY .", "rg --hidden -g !conf -g * KEY .", "rg --hidden -g ![x]env KEY .",
            // What it says it takes only is that file, or more than that.
            "grep -r --include=* KEY .", "grep -r --include=.* KEY .", "grep -r --include=[.]env KEY .", "grep -r --include=\\.env KEY .", "grep -r --include=*.ts --include .env KEY .", "rg -g .env KEY .", "rg -g *.env KEY .", "rg --glob=.e* KEY .", "rg -g * KEY .", "rg --iglob .ENV KEY .",
            "rg --hidden KEY", "rg -. KEY .", "rg -uu KEY .", "rg -u -u KEY .", "rg -uuu KEY .", "rg -L --hidden KEY .", "rg --hidden -r x KEY .", "rg --hidden -e KEY conf", "rg --hidden --no-ignore KEY .",
            // An option that isn't on the list, or is cut short.
            "grep --dir=recurse KEY .", "grep -gc* KEY .", "grep --include-dir=conf -r KEY .", "grep -Ql KEY .", "rg --hidden --no-count -l KEY .", "rg --hidden -l --json KEY .",
        ]
        .into_iter()
        .filter(|l| !shows(&d, l))
        .collect();
        assert!(missed.is_empty(), "missed: {missed:#?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Everyday ones, which printed no key.
    #[test]
    fn a_search_that_prints_no_key_file_isnt_held() {
        let d = project("quiet");
        let held: Vec<&str> = [
            "grep KEY src/b.ts", "grep KEY", "grep -3 KEY src/b.ts", "grep -r KEY src", "grep -rn KEY src/b.ts package.json", "grep -rl KEY .", "grep -rc KEY .", "grep -rq KEY .", "grep -r --include=*.ts KEY .", "grep -rn --include *.ts --include=*.md KEY .", "grep -rn KEY s*", "grep -r --exclude=.env KEY .",
            "grep -r --exclude-dir=conf --exclude=.env KEY .", "rg KEY", "rg KEY .", "rg KEY conf", "rg -n KEY src", "rg -u KEY .", "rg --hidden KEY src", "rg --hidden -g *.ts KEY .", "rg --hidden -g !.env KEY .", "rg --hidden -l KEY .", "rg --files --hidden", "grep -rn KEY {src,package.json}", "grep -n KEY src/**/*.ts", "grep -n KEY {}", "grep -n KEY src/*",
        ]
        .into_iter()
        .filter(|l| shows(&d, l))
        .collect();
        assert!(held.is_empty(), "held: {held:#?}");
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_folder_with_too_many_files_isnt_known() {
        let d = project("many");
        for n in 0..20 {
            std::fs::write(d.join(format!("src/{n}.ts")), "").unwrap();
        }
        let s = read("grep", &["-r", "KEY", "."]).unwrap();
        let look = |place: &str, left: &mut Budget| s.reaches(vec![d.join(place).to_str().unwrap().into()], d.to_str().unwrap(), left, |f| f.ends_with(".env"));
        let mut left = Budget { names: 30, ..Default::default() };
        assert_eq!(look("src", &mut left), Ok(false));
        // All the searches of a command share it.
        assert_eq!(look("src", &mut left), Err(MANY));
        let none = Budget { time: Duration::ZERO, ..Default::default() };
        assert_eq!(look("conf", &mut { none }), Err(MANY));
        // What it is only fed needs no look.
        assert_eq!(s.reaches(vec![], "", &mut { none }, |_| true), Ok(false));
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// Nobody is asked by macOS for a look of the tower's.
    #[test]
    fn where_macos_asks_first_isnt_looked_at() {
        let disks = ["/private/tmp/disk".to_string()];
        let is = |p: &str| asked(Path::new(p), "/Users/ada", &disks);
        for p in [
            "/Users/ada/Documents", "/Users/ada/Documents/shop/src", "/Users/ada/documents", "/Users/ada/Desktop", "/Users/ada/Downloads/a.zip", "/Users/ada/Library", "/Users/ada/Library/Mobile Documents/com~apple~CloudDocs", "/Users/ada/Library/CloudStorage/x", "/Users/ada/Pictures", "/Users/ada/Movies",
            "/Users/ada/Music", "/Users/ada/.Trash", "/Users/ada/Dropbox/shop", "/Users/ada/Dropbox (Personal)", "/Users/ada/OneDrive - Shop", "/Users/ada/Google Drive", "/Users/ada/iCloud Drive (Archive)", "/Volumes", "/Volumes/USB/shop", "/Network/x", "/private/tmp/disk", "/private/tmp/disk/a",
            "/System/Volumes/Data/Users/ada/Desktop", "/Users/bob", "/Users/bob/shop", "/System/Volumes/Update",
        ] {
            assert!(is(p), "{p}");
        }
        for p in ["/", "/Users", "/Users/ada", "/Users/ada/Work/shop", "/Users/ada/Work/Documents", "/Users/ada/shop/Library", "/Users/ada/.claude", "/Users/Shared/shop", "/private/tmp/disks", "/private/tmp", "/dev/null", "/opt/homebrew", "/System/Volumes/Data/Users/ada/Work"] {
            assert!(!is(p), "{p}");
        }
        // Another home than one in /Users.
        assert!(asked(Path::new("/srv/ada/Documents/a"), "/srv/ada/", &[]) && !asked(Path::new("/srv/ada/shop"), "/srv/ada/", &[]));
        // The Mac's own list of volumes: what the user works on isn't one of the others.
        assert!(!volumes().unwrap().iter().any(|v| ["/", "/dev", "/System/Volumes/Data"].contains(&v.as_str())));
    }

    /// A folder that is a link is where it leads to, and so is one on the way.
    #[test]
    fn a_link_leads_to_no_place_that_isnt_looked_at() {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let d = project("links");
        std::fs::create_dir_all(d.join("Documents/shop")).unwrap();
        std::fs::create_dir_all(d.join("Documents/shop.v2")).unwrap();
        std::fs::write(d.join("Documents/shop/.env"), "x\n").unwrap();
        std::fs::write(d.join("Documents/shop.v2/.env"), "x\n").unwrap();
        symlink(d.join("Documents"), d.join("src/papers")).unwrap();
        symlink("papers/shop", d.join("src/shop")).unwrap();
        symlink("../conf", d.join("src/settings")).unwrap();
        symlink("round", d.join("src/round")).unwrap();
        symlink("..", d.join("conf/up")).unwrap();
        let look = |line: &str| {
            let words: Vec<&str> = line.split(' ').collect();
            let s = read(words[0], &words[1..]).unwrap();
            let places = s.places.iter().map(|i| d.join(words[i + 1]).to_str().unwrap().to_string()).collect();
            s.reaches(places, d.to_str().unwrap(), &mut Budget::default(), |f| f.ends_with(".env"))
        };
        // (Had it been looked at, its key file would have been found.)
        for line in ["grep -r KEY src/papers", "grep -r KEY src/papers/shop", "grep -r KEY src/shop", "grep KEY src/shop/*", "grep KEY src/pap*/shop", "grep -R KEY src", "rg -L KEY src", "grep -r KEY src/settings/../Documents", "grep KEY src/shop/a.ts", "grep KEY Documents/shop", "grep KEY Documents/shop.v2", "grep KEY Documents/shop.v2/", "grep KEY Documents/next.js", "grep KEY Documents/a.txt/", "grep -r KEY Documents/a.txt", "grep KEY Documents/*.txt", "grep -3 KEY Documents/a.txt"] {
            assert_eq!(look(line), Err(ASKS), "{line}");
        }
        // One file of plain text by its whole name needs no look.
        assert_eq!(look("grep KEY Documents/shop/a.txt"), Ok(false));
        assert_eq!(look("grep -r KEY src"), Ok(false), "without -R it goes after no link");
        assert_eq!(look("grep -r KEY src/settings"), Ok(true));
        assert_eq!(look("grep -r KEY src/round"), Err(CLOSED));
        // One that the tower can't read, another program may.
        std::fs::set_permissions(d.join("conf"), std::fs::Permissions::from_mode(0o000)).unwrap();
        // (A `chmod` before it opens the folder, and what is in it can lead anywhere: `conf/up` to `..`.)
        let shut = ["grep -r KEY conf", "grep -r KEY conf/up/conf", "grep KEY conf/up/.env", "grep KEY conf/none.md", "rg KEY conf/up"].map(|l| (l, look(l)));
        std::fs::set_permissions(d.join("conf"), std::fs::Permissions::from_mode(0o755)).unwrap();
        for (line, said) in shut {
            assert_eq!(said, Err(CLOSED), "{line}");
        }
        assert_eq!((look("grep -r KEY conf/up/conf"), look("grep -r KEY conf/none")), (Ok(true), Ok(false)));
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn the_shells_patterns_are_what_they_stand_for() {
        let all = |p: &str| {
            braces(p).map(|mut l| {
                l.sort();
                l.join(" ")
            })
        };
        for (p, is) in [("a/b", "a/b"), ("{a,b}/c", "a/c b/c"), ("x{a,}y", "xay xy"), ("{a,b}{c,d}", "ac ad bc bd"), ("{}", "{}"), ("{a}/{b,c}", "{a}/b {a}/c")] {
            assert_eq!(all(p).as_deref(), Some(is), "{p}");
        }
        for p in ["{a,{b,c}}", "{1..9}", "{a,b", "{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}{a,b}"] {
            assert_eq!(all(p), None, "{p}");
        }
        for (part, name, is) in [("*.ts", "a.ts", true), ("*.ts", ".ts", false), (".*", ".env", true), ("a*b*c", "a1b2c", true), ("a*b*c", "abbc", true), ("a*b*c", "acb", false), ("a*a", "a", false), ("*", ".env", false), ("?env", ".env", true), ("[.]env", ".env", true)] {
            assert_eq!(named(part, name), is, "{part} {name}");
        }
        // However many stars: at once.
        let began = Instant::now();
        assert!(!named(&"*a".repeat(200), &"a".repeat(199)));
        assert!(began.elapsed() < Duration::from_secs(1));
    }
}
