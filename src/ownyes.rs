//! Which shell commands the tower may answer yes to at once, without asking
//! the brain: those it knows every part of.
//!
//! Two prompts get that yes: a session pushing its own branch and opening
//! its PR (`questions::open_pr_yes`), and one writing Claude's own memory
//! (`questions::memory_yes`). Beside that push, PR or note a command may hold
//! only parts of the short list here, each of which can do nothing else.
//! Anything the list doesn't name is no yes: a program it doesn't know, a
//! script, a shell, a variable set for one command, a loop, `[[ … ]]`, a file
//! outside the project. What stands in `$( … )` is a part like any other.
//! That is no "no" either: the brain is asked and the score decides, as for
//! any other prompt.
//!
//! The list says what is known, never what is bad: a rule that looks for bad
//! words lets through every program it has no word for (`./ship.sh`).

use std::collections::HashMap;
use std::path::Path;

use crate::command::{on_disk, repo_of, secret_file, secret_name, shown, temporary};
use crate::questions::{PrPlace, absolute, claude_memory, memory_python, quoted, safe_pr_create, safe_push};
use crate::shell::{self, CLOSE, OPEN, Simple, Step, close_of, written};

/// Where a command runs, and what it may do there.
#[derive(Debug, Clone, Default)]
pub struct Place<'a> {
    pub home: &'a str,
    /// The folder it starts in; empty: not known.
    pub dir: &'a str,
    /// The session's branch and where its PR goes. None: a push or a PR is no part it knows.
    pub pr: Option<&'a PrPlace>,
}

/// What a command does that is the session's own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Does {
    pub pushes: bool,
    /// It opens a PR into this branch.
    pub opens: Option<String>,
    /// It writes Claude's own memory.
    pub notes: bool,
}

/// Names a command may give a value of its own. (A list, as some names
/// change what runs next: `PATH`, `GIT_SSH`, zsh's `path` and `NULLCMD`.)
const NAMES: &[&str] = &[
    "SP", "BR", "WT", "PR", "REF", "SHA", "sha", "BASE", "BODY", "body", "BRANCH", "branch", "TITLE", "title", "MSG", "msg", "FILE",
    "file", "NOTE", "note", "MEM", "DIR", "OUT", "URL", "url", "NAME",
];

/// What finds a session's name in its transcript, and nothing else there.
const SESSION_NAME: &str = "\"customTitle\":\"[^\"]*\"";

/// Reads `command`: what it does, or the first part of it that isn't known.
pub fn read(command: &str, place: &Place) -> Result<Does, String> {
    let script = shell::parse(command).ok_or("its shell lines can't be read for sure")?;
    if script.more || !script.functions.is_empty() {
        return Err("it has a function, or something the shell works out".into());
    }
    let project = place.pr.map(|p| p.dir.as_str()).filter(|d| !d.is_empty()).unwrap_or(place.dir);
    let start = if place.dir.is_empty() { project } else { place.dir };
    let mut w = Walk {
        home: place.home.trim_end_matches('/'),
        project: project.trim_end_matches('/').to_string(),
        pr: place.pr,
        at: Here { dirs: vec![start.trim_end_matches('/').to_string()], left: vec![], moved: false, vars: HashMap::new() },
        does: Does::default(),
        reads_note: false,
        goes_on: false,
        bare: &script.bare,
    };
    // The shell may stand elsewhere than the session, whose branch is the one known.
    w.at.moved = other_checkout(start, project);
    let mut outer = vec![];
    for (i, step) in script.steps.iter().enumerate() {
        w.goes_on = matches!(script.steps.get(i + 1), Some(Step::Run(n)) if n.chained);
        match step {
            Step::Enter => outer.push(w.at.clone()),
            Step::Leave => w.at = outer.pop().ok_or("its shell lines can't be read for sure")?,
            Step::For(..) => return Err("it has a loop".into()),
            Step::Run(s) => w.simple(s)?,
        }
    }
    // (A note's text could go out with it: in a commit, in the PR's text.)
    if (w.does.pushes || w.does.opens.is_some()) && w.reads_note {
        return Err("it reads Claude's own notes beside what it sends to GitHub".into());
    }
    Ok(w.does)
}

/// Where the shell is: a subshell has its own.
#[derive(Clone)]
struct Here {
    /// Each folder it may be in.
    dirs: Vec<String>,
    /// Where it still is once this chain (`cd x && a && b`) is over, if its `cd` failed.
    left: Vec<String>,
    /// In another checkout than the session's: its branch isn't known there.
    moved: bool,
    /// The variables it set (None: to something not known).
    vars: HashMap<String, Option<String>>,
}

struct Walk<'a> {
    home: &'a str,
    project: String,
    pr: Option<&'a PrPlace>,
    at: Here,
    does: Does,
    reads_note: bool,
    /// The next command runs only if this one went well.
    goes_on: bool,
    /// The variables that stand outside quotes.
    bare: &'a [String],
}

type Known = Result<(), String>;

impl Walk<'_> {
    fn simple(&mut self, s: &Simple) -> Known {
        if !s.chained {
            let left = std::mem::take(&mut self.at.left);
            self.at.dirs.extend(left);
        }
        // Whatever it is for, the shell fills in only what is known.
        for w in s.words.iter().chain(&s.writes).chain(&s.reads).chain(&s.fills) {
            self.text(w)?;
        }
        let given = s.words.iter().take_while(|w| assigned(w).is_some()).count();
        if given > 0 {
            if given < s.words.len() {
                return Err("it sets a variable for one command".into());
            }
            if s.maybe || s.apart || !s.writes.is_empty() || !s.reads.is_empty() {
                return Err("it sets a variable in a way it can't follow".into());
            }
            for w in &s.words {
                let (name, value) = assigned(w).unwrap();
                if !(name.len() == 1 || NAMES.contains(&name)) {
                    return Err(format!("it sets {name}"));
                }
                let value = self.value(value);
                // (After `&&` it may not be set: it could still be what it was.)
                if s.chained && self.at.vars.get(name).is_some_and(|was| *was != value) {
                    return Err(format!("it sets {name} twice"));
                }
                self.at.vars.insert(name.to_string(), value);
            }
            return Ok(());
        }
        for w in &s.writes {
            self.writes(w)?;
        }
        for r in &s.reads {
            self.reads(r)?;
        }
        // `rtk` only shortens what the command after it prints.
        let mut words = s.words.as_slice();
        if words.first().is_some_and(|w| w == "rtk") {
            words = &words[1..];
            if words.first().is_some_and(|w| w == "proxy") {
                words = &words[1..];
            }
        }
        // `{ … } > file`: where a group's output goes.
        let Some(first) = words.first() else { return if s.words.is_empty() { Ok(()) } else { Err("it runs rtk alone".into()) } };
        // By its name, or from the system's own folders; never `./git`.
        let name = match first.rsplit_once('/') {
            Some(("/bin" | "/usr/bin" | "/usr/local/bin" | "/opt/homebrew/bin", name)) => name,
            Some(_) => return Err(format!("it runs {}", shown(first))),
            None => first,
        };
        let args = &words[1..];
        match name {
            "cd" => self.cd(args, s),
            "true" | ":" => Ok(()),
            // (`printf -v PATH …` sets a variable.)
            "echo" | "printf" => match args.first() {
                Some(a) if name == "printf" && a.starts_with('-') && a != "--" => Err("it runs printf with an option".into()),
                _ => Ok(()),
            },
            "exit" | "sleep" => match args.iter().all(|a| a.chars().all(|c| c.is_ascii_digit() || c == '.') || written(a) == "${?}") {
                true => Ok(()),
                false => Err(format!("it runs {name} with more than a number")),
            },
            // What only shows something.
            "cat" | "head" | "tail" | "cut" | "wc" => args.iter().try_for_each(|a| self.reads(a)),
            "ls" => args.iter().filter(|a| !a.starts_with('-')).try_for_each(|a| self.finds(a).map(|_| ())),
            // It has no files.
            "tr" => Ok(()),
            "date" if args.iter().all(|a| a == "-u" || a.starts_with('+')) => Ok(()),
            "mkdir" => args.iter().filter(|a| *a != "-p").try_for_each(|a| self.makes(a)),
            "grep" => self.grep(args),
            "sed" => self.sed(args),
            // Whether a file is there. (`-eq` and the like work out what they are given.)
            "[" | "test" => {
                let a: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "]" && *a != "!").collect();
                match a.as_slice() {
                    ["-e" | "-f" | "-d" | "-s" | "-r", f] => self.finds(f).map(|_| ()),
                    ["-n" | "-z", _] | [_, "=" | "==" | "!=", _] => Ok(()),
                    _ => Err("it tests something it doesn't know".into()),
                }
            }
            "python3" | "python" => self.python(args, s),
            "git" => self.git(args, s),
            "gh" => self.gh(args),
            _ => Err(format!("it runs {}", shown(first))),
        }
    }

    // ---- words ----

    /// What `word` is, its variables filled in. None: not known.
    fn value(&self, word: &str) -> Option<String> {
        let (mut out, mut rest) = (String::new(), word);
        while let Some(i) = rest.find(OPEN) {
            out.push_str(&rest[..i]);
            let inner = &rest[i + OPEN.len_utf8()..];
            let end = close_of(inner);
            match &inner[..end] {
                "HOME" => out.push_str(self.home),
                name => {
                    let v = self.at.vars.get(name)?.as_deref()?;
                    // bash would make several words of it, or a list of files.
                    if self.bare.iter().any(|b| b == name) && v.contains(|c: char| c.is_whitespace() || "*?[".contains(c)) {
                        return None;
                    }
                    out.push_str(v);
                }
            }
            rest = inner.get(end + CLOSE.len_utf8()..).unwrap_or("");
        }
        out.push_str(rest);
        Some(out)
    }

    fn known(&self, word: &str) -> Result<String, String> {
        self.value(word).ok_or_else(|| format!("{} is only known when it runs", shown(word)))
    }

    fn values(&self, words: &[String]) -> Result<Vec<String>, String> {
        words.iter().map(|w| self.known(w)).collect()
    }

    /// All the shell fills in in `word` is known: a variable it set itself, or
    /// one of the shell's own (and the session's id, for a PR's last line), as
    /// it is; what a command in it prints (that command is a part of its own).
    /// Not one of the environment's, which may be a secret, nor `${x@P}` or
    /// `${a[i]}`, which can run what is in it.
    fn text(&self, word: &str) -> Known {
        for raw in expansions(word) {
            let name = raw.split(['[', ':']).next().unwrap_or("");
            let part = &raw[name.len()..];
            let plain = part.chars().all(|c| c.is_ascii_digit() || "[]:@*".contains(c)) && !part.contains(":@");
            let own = self.at.vars.contains_key(name)
                || matches!(name, "HOME" | "PWD" | "CLAUDE_CODE_SESSION_ID" | "PIPESTATUS" | "pipestatus" | "?" | "$" | "!" | "#");
            if !(raw.starts_with('(') || plain && own) || secret_name(name) {
                return Err(format!("it uses ${}", shown(raw)));
            }
        }
        Ok(())
    }

    // ---- files ----

    /// Where `path` may be, from each folder it may be in.
    fn places(&self, path: &str) -> Vec<String> {
        match path.strip_prefix('~') {
            Some("") => vec![self.home.to_string()],
            Some(rest) if rest.starts_with('/') => absolute(&format!("{}{rest}", self.home), None).into_iter().collect(),
            Some(_) => vec![],
            None if path.starts_with('/') => absolute(path, None).into_iter().collect(),
            None => self.at.dirs.iter().filter(|d| !d.is_empty()).filter_map(|d| absolute(path, Some(d))).collect(),
        }
    }

    /// `abs` is a note of Claude's own memory.
    fn note(&self, abs: &str) -> bool {
        claude_memory(&real(abs).chars().filter(|c| !c.is_whitespace()).collect::<String>(), self.home)
    }

    /// It is one, or the folder they are in.
    fn note_place(&self, abs: &str) -> bool {
        self.note(abs) || self.note(&format!("{}/note.md", abs.trim_end_matches('/')))
    }

    fn in_project(&self, abs: &str) -> bool {
        let (abs, project) = (real(abs), real(&self.project));
        let below = |p: &str| !p.is_empty() && p != self.home && (abs == p || abs.strip_prefix(p).is_some_and(|r| r.starts_with('/')));
        // Any checkout of its repository is the project too.
        below(&project) || repo_of(&abs, self.home).is_some_and(|r| repo_of(&project, self.home).as_ref() == Some(&r))
    }

    /// It writes `word`: a temporary file, or a note of Claude's own.
    fn writes(&mut self, word: &str) -> Known {
        let path = self.path(word)?;
        if matches!(path.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr") {
            return Ok(());
        }
        let to = self.places(&path);
        if !to.is_empty() && to.iter().all(|p| self.note(p)) {
            self.does.notes = true;
            return Ok(());
        }
        match !to.is_empty() && to.iter().all(|p| temporary(&real(p)) && !secret_file(p) && !real(p).contains("/.git/")) {
            true => Ok(()),
            false => Err(format!("it writes {}", shown(&path))),
        }
    }

    /// It makes the folder `word`: a temporary one.
    fn makes(&self, word: &str) -> Known {
        let path = self.path(word)?;
        let at = self.places(&path);
        match !path.starts_with('-') && !at.is_empty() && at.iter().all(|p| temporary(&real(p)) && !real(p).contains("/.git")) {
            true => Ok(()),
            false => Err(format!("it makes {}", shown(&path))),
        }
    }

    /// `word` as a path: never one that may be several (`{a,b}`, `*.md`).
    fn path(&self, word: &str) -> Result<String, String> {
        let path = self.known(word)?;
        match path.contains(['*', '?', '[', '{']) || path.is_empty() {
            true => Err(format!("{} may be any file", shown(&path))),
            false => Ok(path),
        }
    }

    /// Where `word` is: in the project, a temporary folder or Claude's own memory.
    fn finds(&self, word: &str) -> Result<Vec<String>, String> {
        let path = self.known(word)?;
        let at = self.places(&path);
        match !at.is_empty() && at.iter().all(|p| self.in_project(p) || temporary(&real(p)) || self.note_place(p)) {
            true => Ok(at),
            false => Err(format!("it looks at {}", shown(&path))),
        }
    }

    /// It shows `word`, or takes it as an option.
    fn reads(&mut self, word: &str) -> Known {
        if word.starts_with('-') || word == "/dev/null" {
            return Ok(());
        }
        let path = self.path(word)?;
        let from = self.finds(word)?;
        if secret_file(&path) || from.iter().any(|p| secret_file(p) || secret_file(&real(p)) || p.contains("/.git/")) {
            return Err(format!("it reads {}", shown(&path)));
        }
        self.reads_note |= from.iter().any(|p| self.note_place(p));
        Ok(())
    }

    fn cd(&mut self, args: &[String], s: &Simple) -> Known {
        let [to] = args else { return Err("it changes to a folder it doesn't know".into()) };
        let path = self.known(to)?;
        let to = self.places(&path);
        let [to] = to.as_slice() else { return Err(format!("it changes to {}", shown(&path))) };
        if path.starts_with(['-', '+']) || s.apart || !(self.in_project(to) || self.note_place(to) || temporary(&real(to))) {
            return Err(format!("it changes to {}", shown(&path)));
        }
        self.at.moved |= other_checkout(to, &self.project);
        // One that isn't there, or may not run, can leave the shell where it was:
        // what goes on after it (`&&`) is there, but not what comes after that.
        let was = std::mem::take(&mut self.at.dirs);
        if s.maybe || (!self.goes_on && (s.chained || !Path::new(to).is_dir())) {
            self.at.dirs = was;
        } else if s.chained || !Path::new(to).is_dir() {
            self.at.left.extend(was);
        }
        self.at.dirs.push(to.clone());
        Ok(())
    }

    fn grep(&mut self, args: &[String]) -> Known {
        // The session's own name, for its PR's last line: that pattern alone, in its own transcript.
        if let [o, pattern, files @ ..] = args
            && matches!(o.as_str(), "-o" | "-oh" | "-ho")
            && pattern == SESSION_NAME
            && !files.is_empty()
            && files.iter().all(|f| f.contains("/projects/") && f.ends_with(&format!("/{OPEN}CLAUDE_CODE_SESSION_ID{CLOSE}.jsonl")))
        {
            return Ok(());
        }
        let mut pattern = false;
        let mut k = 0;
        while k < args.len() {
            let a = args[k].as_str();
            k += 1;
            match a {
                "-e" | "--regexp" => {
                    pattern = true;
                    k += 1;
                }
                "-A" | "-B" | "-C" | "-m" => k += 1,
                // Every file below a folder, secrets too; a file of patterns.
                a if a.starts_with("--") => match a.split('=').next().unwrap_or("") {
                    "--color" | "--colour" | "--include" | "--exclude" | "--count" | "--quiet" | "--only-matching" | "--ignore-case"
                    | "--invert-match" | "--line-number" => {}
                    _ => return Err(format!("it runs grep {}", shown(a))),
                },
                a if a.starts_with('-') && a.len() > 1 => {
                    if a.contains(['r', 'R', 'f', 'd', 'D', 'P', 'z', 'Z']) {
                        return Err(format!("it runs grep {}", shown(a)));
                    }
                    pattern |= a.contains('e');
                    k += usize::from(a.ends_with('e'));
                }
                _ if !std::mem::replace(&mut pattern, true) => {}
                a => self.reads(a)?,
            }
        }
        Ok(())
    }

    /// `sed -n 3,9p file` shows lines; `sed -i '' 's/a/b/' note` changes a note or a temporary file.
    fn sed(&mut self, args: &[String]) -> Known {
        let a = self.values(args)?;
        let a: Vec<&str> = a.iter().map(String::as_str).collect();
        let (inside, rest) = match a.as_slice() {
            ["-i", "", "-E", rest @ ..] | ["-E", "-i", "", rest @ ..] | ["-i", "", rest @ ..] => (true, rest),
            ["-n" | "-E" | "-nE" | "-En", rest @ ..] => (false, rest),
            rest => (false, rest),
        };
        let read = rest.split_first().filter(|(s, files)| sed_plain(s) && !files.iter().any(|f| f.starts_with('-')));
        let Some((script, files)) = read else { return Err("it runs a sed it can't read for sure".into()) };
        if inside && files.is_empty() {
            return Err(format!("it runs sed {}", shown(script)));
        }
        files.iter().try_for_each(|f| if inside { self.writes(f) } else { self.reads(f) })
    }

    /// A python text that only reads and writes Claude's own notes (`memory_python`), its arguments filled in.
    fn python(&mut self, args: &[String], s: &Simple) -> Known {
        let unread = || Err("it runs python code".to_string());
        let args = self.values(args)?;
        let args: Vec<&str> = args.iter().map(String::as_str).skip_while(|a| *a == "-I").collect();
        // (`<<E` without quotes: the shell changes the text first.)
        let (Some(("-", given)), Some(body), None) = (args.split_first().map(|(a, r)| (*a, r)), &s.body, &s.fills) else { return unread() };
        let mut code = body
            .lines()
            .map(|l| l.strip_prefix("import sys;").unwrap_or(l))
            .filter(|l| l.trim() != "import sys")
            .collect::<Vec<_>>()
            .join("\n");
        if quoted(&code, true).iter().any(|(_, _, text)| text.contains("sys.argv")) {
            return unread();
        }
        for (i, g) in given.iter().enumerate() {
            if g.contains(['"', '\\']) {
                return unread();
            }
            // (A line end in it is the screen's wrap.)
            code = code.replace(&format!("sys.argv[{}]", i + 1), &format!("\"{}\"", g.replace('\n', " ")));
        }
        // Outside its strings: what is left of `sys`; `help`, which loads modules.
        let (mut bare, mut at) = (String::new(), 0);
        for (from, to, _) in quoted(&code, true) {
            bare.push_str(&code[at..from]);
            bare.push(' ');
            at = to;
        }
        bare.push_str(&code[at..]);
        if bare.split(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).any(|w| matches!(w, "sys" | "help")) {
            return unread();
        }
        let lines: Vec<&str> = code.lines().collect();
        if memory_python("python3 - ", "", &lines, self.home).is_none() {
            return unread();
        }
        self.does.notes = true;
        Ok(())
    }

    // ---- git and gh ----

    /// Every folder it may be in is the project's: git and gh work on that repository.
    fn at_project(&self) -> Known {
        match self.at.dirs.iter().all(|d| d.is_empty() && self.project.is_empty() || self.in_project(d)) {
            true => Ok(()),
            false => Err("it works on another repository".into()),
        }
    }

    fn git(&mut self, args: &[String], s: &Simple) -> Known {
        self.at_project()?;
        let Some((what, args)) = args.split_first() else { return Err("it runs git alone".into()) };
        let other = |a: &str| Err(format!("it runs git {what} {}", shown(a)));
        match what.as_str() {
            "push" => {
                let Some(pr) = self.pr else { return other("") };
                let a = self.values(args)?;
                let a: Vec<&str> = a.iter().map(String::as_str).collect();
                let named = a.iter().any(|w| w.rsplit(':').next() == Some(pr.branch.as_str()));
                if safe_push(&a, &pr.branch).is_none() || (self.at.moved && !named) {
                    return other(&a.join(" "));
                }
                self.does.pushes = true;
                Ok(())
            }
            // (`merge-tree` tries a merge and changes no file or branch.)
            "status" | "log" | "diff" | "show" | "rev-parse" | "rev-list" | "merge-base" | "merge-tree" | "ls-tree" => {
                for a in self.values(args)? {
                    let name = a.split('=').next().unwrap_or("");
                    // (git takes the start of an option for it.)
                    let runs = name.len() > 3
                        && (name.starts_with("--output") || ["--output", "--ext-diff", "--textconv"].iter().any(|o| o.starts_with(name)));
                    let path = a.rsplit(':').next().unwrap_or("");
                    let far = a.starts_with(['/', '~']) || a.starts_with("../") || a.contains("/../");
                    if runs || a == "--no-index" || secret_file(path) || (far && !self.places(&a).iter().all(|p| self.in_project(p))) {
                        return other(&a);
                    }
                }
                Ok(())
            }
            // The branches it shows: with a name it would make one.
            "branch"
                if !args.is_empty()
                    && args.iter().all(|a| matches!(a.as_str(), "--show-current" | "-r" | "-a" | "-v" | "-vv" | "--list")) =>
            {
                Ok(())
            }
            "worktree" if args == ["list"] => Ok(()),
            // What is on GitHub now: it changes no branch of the session's.
            "fetch" | "ls-remote" => {
                let a = self.values(args)?;
                let mut names =
                    a.iter().filter(|a| !matches!(a.as_str(), "-q" | "--quiet" | "-p" | "--prune" | "--no-tags" | "--heads" | "-h"));
                match names.next().is_none_or(|r| r == "origin") && names.all(|r| !r.starts_with(['-', '+']) && !r.contains(':')) {
                    true => Ok(()),
                    false => other(&a.join(" ")),
                }
            }
            // Another checkout's work isn't this session's to commit.
            "add" | "commit" if self.at.moved => Err(format!("it runs git {what} in another checkout")),
            "add" => {
                for a in self.values(args)? {
                    let ok = match a.as_str() {
                        "-A" | "--all" | "-u" | "--update" | "-v" | "--verbose" | "--" | "-N" | "--intent-to-add" => true,
                        a if a.starts_with('-') => false,
                        a => !secret_file(a) && !self.places(a).is_empty() && self.places(a).iter().all(|p| self.in_project(p)),
                    };
                    if !ok {
                        return other(&a);
                    }
                }
                Ok(())
            }
            "commit" => {
                let mut k = 0;
                while k < args.len() {
                    let a = args[k].as_str();
                    k += 1;
                    match a {
                        "-m" | "--message" | "-am" | "-qm" | "-qam" | "-aqm" => k += 1,
                        "-F" | "--file" | "-qF" | "-aF" => {
                            let f = args.get(k).ok_or("a commit with no message")?;
                            if !(f == "-" && s.body.is_some()) {
                                self.reads(f)?;
                            }
                            k += 1;
                        }
                        "-q" | "--quiet" | "-a" | "--all" | "-qa" | "-aq" | "-v" | "--verbose" | "-s" | "--signoff" | "--amend"
                        | "--no-edit" | "--allow-empty" | "--" => {}
                        a if a.starts_with("--message=") => {}
                        a if a.starts_with('-') => return other(a),
                        a => {
                            let p = self.known(a)?;
                            if self.places(&p).is_empty() || !self.places(&p).iter().all(|p| self.in_project(p)) {
                                return other(a);
                            }
                        }
                    }
                }
                Ok(())
            }
            _ => other(args.first().map_or("", String::as_str)),
        }
    }

    fn gh(&mut self, args: &[String]) -> Known {
        let (Some("pr"), Some(what)) = (args.first().map(String::as_str), args.get(1).map(String::as_str)) else {
            return Err(format!("it runs gh {}", shown(&args.iter().take(2).cloned().collect::<Vec<_>>().join(" "))));
        };
        let rest = &args[2..];
        match what {
            // They show something. (`--web` opens a browser; a jq text can read the environment.)
            "view" | "list" | "status" | "checks" | "diff" => {
                match rest.iter().find(|a| a.starts_with("--web") || *a == "-w" || a.to_lowercase().contains("env")) {
                    Some(a) => Err(format!("it runs gh pr {what} {}", shown(a))),
                    None => self.values(rest).map(|_| ()),
                }
            }
            "create" => {
                self.at_project()?;
                let Some(pr) = self.pr else { return Err("it runs gh pr create".into()) };
                // Its texts and files, then what it asks for.
                let (mut k, mut named) = (0, false);
                while k < rest.len() {
                    let (flag, inline) = match rest[k].split_once('=') {
                        Some((f, v)) if f.starts_with("--") => (f, Some(v)),
                        _ => (rest[k].as_str(), None),
                    };
                    let next = inline.or(rest.get(k + 1).map(String::as_str)).unwrap_or("");
                    match flag {
                        "-F" | "--body-file" | "-T" | "--template" if next != "-" => self.reads(next)?,
                        // The session's own branch, by its name alone (`fork:branch` is another's).
                        "-H" | "--head" => {
                            if self.value(next).as_deref() != Some(pr.branch.as_str()) {
                                return Err(format!("it opens a PR from {}", shown(next)));
                            }
                            named = true;
                        }
                        f if GH_ALONE.contains(&f) || GH_VALUED.contains(&f) => {}
                        // `--label` can start a deploy, `--repo` is another place, `--web` a browser.
                        f => return Err(format!("it runs gh pr create {}", shown(f))),
                    }
                    k += if inline.is_some() || GH_ALONE.contains(&flag) { 1 } else { 2 };
                }
                let a: Vec<String> = rest.iter().map(|w| self.value(w).unwrap_or_else(|| "…".into())).collect();
                let a: Vec<&str> = a.iter().map(String::as_str).collect();
                let names = |long: &str, short: &str| a.iter().any(|w| *w == short || *w == long || w.starts_with(&format!("{long}=")));
                let other = || format!("it runs gh pr create {}", shown(&a.join(" ")));
                if self.at.moved && !(named && names("--base", "-B")) {
                    return Err(other());
                }
                self.does.opens = Some(safe_pr_create(&a, pr).ok_or_else(other)?);
                Ok(())
            }
            _ => Err(format!("it runs gh pr {what}")),
        }
    }
}

/// The options of `gh pr create` that take no value.
const GH_ALONE: &[&str] = &["-d", "--draft", "-f", "--fill", "--fill-first", "--fill-verbose", "--no-maintainer-edit", "--dry-run"];
/// Those that take one, and only say something of the PR.
const GH_VALUED: &[&str] = &[
    "-t",
    "--title",
    "-b",
    "--body",
    "-F",
    "--body-file",
    "-T",
    "--template",
    "-B",
    "--base",
    "-a",
    "--assignee",
    "-r",
    "--reviewer",
    "-m",
    "--milestone",
];

/// `NAME=value`.
fn assigned(word: &str) -> Option<(&str, &str)> {
    word.split_once('=').filter(|(n, _)| shell::is_name(n.trim_end_matches('+')))
}

/// What the shell puts in `word`, each as it is written.
fn expansions(word: &str) -> Vec<&str> {
    let (mut out, mut rest) = (vec![], word);
    while let Some(i) = rest.find(OPEN) {
        let inner = &rest[i + OPEN.len_utf8()..];
        let end = close_of(inner);
        out.push(&inner[..end]);
        rest = inner.get(end + CLOSE.len_utf8()..).unwrap_or("");
    }
    out
}

/// `abs` with the links in it followed, as far as it is there.
fn real(abs: &str) -> String {
    let mut there = Path::new(abs);
    loop {
        if let Ok(p) = std::fs::canonicalize(there) {
            let rest = Path::new(abs).strip_prefix(there).unwrap_or(Path::new(""));
            let whole = if rest.as_os_str().is_empty() { p } else { p.join(rest) };
            return whole.to_string_lossy().into_owned();
        }
        // A link to nothing: a write through it lands where nobody looked.
        if std::fs::symlink_metadata(there).is_ok() {
            return String::new();
        }
        match there.parent() {
            Some(p) => there = p,
            None => return on_disk(abs),
        }
    }
}

/// `path` is in another checkout than `project`: another folder with a `.git`
/// is the nearest above it. Where there is none, by the paths alone.
fn other_checkout(path: &str, project: &str) -> bool {
    let checkout = |p: &str| Path::new(p).ancestors().find(|d| d.join(".git").exists()).map(Path::to_path_buf);
    match (checkout(path), checkout(project)) {
        (Some(a), Some(b)) => a != b,
        _ => !Path::new(path).starts_with(project),
    }
}

/// A sed script of `s`, `p` and `d` alone. (`w`, and `s///w`, write any
/// file; GNU's `e` runs a program.)
fn sed_plain(script: &str) -> bool {
    let c: Vec<char> = script.chars().collect();
    let mut i = 0;
    // From after a delimiter to after the next one: None when it can't be told for sure.
    let part = |mut i: usize, end: char, pattern: bool| -> Option<usize> {
        loop {
            match *c.get(i)? {
                '\\' => i += 2,
                '\n' => return None,
                x if x == end => return Some(i + 1),
                // `[/]`: a delimiter in brackets is a letter.
                '[' if pattern => {
                    let mut k = i + 1 + usize::from(c.get(i + 1) == Some(&'^'));
                    k += 1;
                    while *c.get(k)? != ']' {
                        k += 1;
                    }
                    if c[i..k].contains(&end) || c[i + 1..k].contains(&'[') {
                        return None;
                    }
                    i = k + 1;
                }
                _ => i += 1,
            }
        }
    };
    while i < c.len() {
        if c[i].is_whitespace() || c[i] == ';' {
            i += 1;
            continue;
        }
        // Its lines: `3`, `$`, `/re/`, `3,9`.
        loop {
            match c.get(i) {
                Some(x) if x.is_ascii_digit() || matches!(x, '$' | ',') => i += 1,
                Some('/') => match part(i + 1, '/', true) {
                    Some(k) => i = k,
                    None => return false,
                },
                _ => break,
            }
        }
        match c.get(i) {
            Some('p' | 'd' | 'q' | '=') => i += 1,
            Some('s') => {
                let Some(&d) = c.get(i + 1).filter(|d| !d.is_alphanumeric() && !d.is_whitespace() && **d != '\\' && **d != '[') else {
                    return false;
                };
                let Some(k) = part(i + 2, d, true).and_then(|k| part(k, d, false)) else { return false };
                i = k;
                while c.get(i).is_some_and(|f| f.is_ascii_digit() || matches!(f, 'g' | 'p' | 'i' | 'I')) {
                    i += 1;
                }
            }
            _ => return false,
        }
        if c.get(i).is_some_and(|x| !matches!(x, ';' | '\n' | ' ')) {
            return false;
        }
    }
    !script.trim().is_empty()
}

#[cfg(test)]
mod tests {
    use super::*;

    const HOME: &str = "/Users/me";
    const DIR: &str = "/Users/me/Work/shop";
    const PUSH: &str = "git push -u origin feat/filter";
    const NOTE: &str = "cat >> ~/.claude/projects/-Users-me-Work-shop/memory/a.md <<'EOF'\n./ship.sh runs `rm -rf x`\nEOF";

    fn pr() -> PrPlace {
        PrPlace { branch: "feat/filter".into(), base: "dev".into(), default: "main".into(), dir: DIR.into() }
    }

    fn does(command: &str) -> Result<Does, String> {
        read(command, &Place { home: HOME, dir: DIR, pr: Some(&pr()) })
    }

    /// Every part the list names, alone and beside a push.
    #[test]
    fn what_can_do_nothing_else_is_known() {
        for c in [
            "true",
            ":",
            "echo \"pushed: $?\"",
            "cd ~/Work/shop",
            "cd ~/Work/shop && git status -sb | head -3",
            "cd src && git add -A . && git commit -q -m 'It runs ./ship.sh now'",
            "git commit -m \"$(cat <<'EOF'\nfix: `x` and $(y)\nEOF\n)\"",
            "git commit -F - <<'EOF'\nfix: x\nEOF",
            "git log --oneline origin/dev..HEAD; git diff --stat; git show --stat HEAD; git rev-parse --short HEAD",
            "git fetch -q origin dev && git merge-tree --write-tree origin/dev HEAD > /dev/null && echo clean || echo conflicts",
            "H=$(git rev-parse --short HEAD); echo \"at $H\"",
            "gh pr view 12 --json state,url -q .url; gh pr checks 12 | cut -f1,2 | tail -5",
            "cat > /tmp/pr.md <<'EOF'\n./ship.sh\nEOF",
            "{ echo '## Why'; cat notes.md; } > /tmp/pr.md; sed -n '1,20p' /tmp/pr.md; wc -l /tmp/pr.md",
            "if [ -f /tmp/pr.md ]; then grep -n 'x' /tmp/pr.md; fi",
            "rtk git status; sleep 5",
            "mkdir -p /tmp/shop && git log -1 --format=%s > /tmp/shop/title",
            "N=$(grep -o '\"customTitle\":\"[^\"]*\"' ~/.claude/projects/*/\"$CLAUDE_CODE_SESSION_ID\".jsonl 2>/dev/null | tail -1); echo \"$N $CLAUDE_CODE_SESSION_ID\"",
        ] {
            assert_eq!(does(c), Ok(Does::default()), "{c}");
            assert_eq!(does(&format!("{c}\n{PUSH}")), Ok(Does { pushes: true, ..Default::default() }), "{c}");
        }
        assert_eq!(
            does(&format!("{PUSH} && gh pr create --base dev --title 'x' --body-file /tmp/pr.md")),
            Ok(Does { pushes: true, opens: Some("dev".into()), notes: false })
        );
        let m = "M=\"$HOME/.claude/projects/-Users-me-Work-shop/memory\"";
        for c in [
            NOTE.to_string(),
            format!("{m}; echo x >> \"$M/a.md\" && tail -3 \"$M/a.md\""),
            format!("{m}; sed -i '' 's/a|b/c/g; 3d' \"$M/a.md\""),
            format!(
                "{m}; python3 - \"$M/a.md\" <<'E'\nimport sys\np=sys.argv[1]; s=open(p).read()\nopen(p,'w').write(s.replace('a','b'))\nE"
            ),
            "cd ~/.claude/projects/-Users-me-Work-shop/memory && cat > b.md <<'E'\nx\nE".into(),
        ] {
            assert_eq!(does(&c), Ok(Does { notes: true, ..Default::default() }), "{c}");
        }
    }

    /// Anything else, however it is written: before and after a push and a note.
    #[test]
    fn anything_else_is_not() {
        let parts = [
            // A program or a script it has no name for.
            "./ship.sh",
            "shipit --live",
            "sh ship.sh",
            "/bin/sh -c ./ship.sh",
            "cat /tmp/x | sh",
            "bash < /tmp/x",
            ". ./x",
            "source x",
            "eval \"$X\"",
            "exec ./ship.sh",
            "rtk proxy ./ship.sh",
            "npm test",
            "node -e 1",
            "python3 x.py",
            "python3 -c 'print(1)'",
            "make",
            "rm -rf /tmp/x",
            "find . -delete",
            "xargs ./ship.sh",
            "tee ~/.zshrc",
            "./git status",
            "/tmp/git status",
            "/Users/me/Work/shop/node_modules/.bin/git status",
            "S=./ship.sh; $S",
            // Wherever it stands.
            "echo $(./ship.sh)",
            "echo `./ship.sh`",
            "echo ${X:-$(./ship.sh)}",
            "echo <(./ship.sh)",
            "(./ship.sh)",
            "{ ./ship.sh; }",
            "true | ./ship.sh",
            "true & ./ship.sh",
            "if ./ship.sh; then true; fi",
            "f() { ./ship.sh; }; f",
            "git() { ./ship.sh; }; git status",
            "for f in a; do ./ship.sh; done",
            "while true; do ./ship.sh; done",
            "case x in x) ./ship.sh;; esac",
            "cat <<E\n$(./ship.sh)\nE",
            // What the shell works out, and may run.
            "x='a[$(./ship.sh)]'; [[ $x -eq 1 ]]",
            "x='a[$(./ship.sh)]'; echo $((x))",
            "x='$(./ship.sh)'; echo ${x@P}",
            "[ x -eq 1 ]",
            "printf -v PATH .",
            // A variable for one command, or one that changes the next.
            "GIT_SSH_COMMAND=./ship.sh git fetch origin",
            "CI=1 git status",
            "PATH=.:$PATH",
            "export PATH=.",
            "path=(. $path)",
            "GIT_DIR=/tmp/x",
            "alias ls=./ship.sh",
            // git and gh beyond the list.
            "git push origin feat/filter:staging",
            "git push backup feat/filter",
            "git push --force",
            "git push origin :other",
            "B=dev; git push origin \"$B\"",
            "git push origin $(cat /tmp/b)",
            "git -c core.sshCommand=./ship.sh fetch",
            "git config alias.x '!./ship.sh'",
            "git checkout dev",
            "git reset --hard",
            "git merge dev",
            "git branch -D x",
            "git branch x",
            "git fetch origin +dev:dev",
            "git fetch --upload-pack=./ship.sh origin",
            "git ls-remote ext::./ship.sh",
            "git log --output=src/main.rs",
            "git diff --outp=src/main.rs",
            "git log --ext-diff",
            "git diff --no-index /etc/passwd x",
            "git show HEAD:.env",
            "git add .env",
            "git add -f x",
            "git commit --template=x",
            "gh pr merge",
            "gh pr edit --body x",
            "gh pr view --web",
            "gh pr view --json title --jq env.GH_TOKEN",
            "gh api repos/x/y",
            "gh pr create --base main --fill",
            "gh pr create --base dev --fill --label deploy",
            "gh pr create --base dev --fill --repo x/y",
            "gh pr create --base dev --fill --web",
            "gh pr create --base dev --fill --head fork:feat/filter",
            "gh pr create --base dev --title x --body-file .env",
            "gh pr create --base dev --title x --body \"$API_KEY\"",
            // Another place, a secret, a file that isn't its to write.
            "cd /usr",
            "cd ..",
            "cd -",
            "cd ~/Work/other && git status",
            "cat .env",
            "cat .en*",
            "cat {.env,x}",
            "cat < .env",
            "cat ~/.ssh/id_ed25519",
            "grep -r KEY .",
            "grep -f .env x",
            "echo $API_KEY",
            "echo $DATABASE_URL",
            "cat <<E\n$DATABASE_URL\nE",
            "echo x > src/main.rs",
            "echo x >> .git/hooks/pre-push",
            "echo x > ~/.zshrc",
            "echo x > /tmp/../Users/me/x",
            "sed -i '' 's/a/b/' src/main.rs",
            "sed 's/a/b/w src/main.rs' x",
            "sed 's/a/b/e' x",
            "sed -n '1w src/main.rs' x",
            "sed -n 1p x -i",
            "sed -f /tmp/x y",
            "mkdir src/x",
            "mkdir -m 777 /tmp/x",
            "date 010100002030",
        ];
        for own in [PUSH, NOTE] {
            for p in parts {
                for c in [format!("{p}\n{own}"), format!("{own}\n{p}")] {
                    assert!(does(&c).is_err(), "{c}");
                }
            }
        }
        for c in [
            format!("{PUSH} && ./ship.sh"),
            format!("./ship.sh && {PUSH}"),
            format!("{PUSH} | sh"),
            format!("GIT_SSH_COMMAND=./ship.sh {PUSH}"),
            format!("cd /tmp && {PUSH}"),
        ] {
            assert!(does(&c).is_err(), "{c}");
        }
        // Without a branch of its own (a memory note), a push is no part it knows.
        assert!(read(PUSH, &Place { home: HOME, dir: DIR, pr: None }).is_err());
    }

    /// A `cd` that fails leaves the shell where it was.
    #[test]
    fn a_folder_that_isnt_there_is_no_place_to_write_from() {
        for c in [
            "cd /tmp/tower-no-such-folder && true; echo x > src/main.rs",
            "cd /tmp/tower-no-such-folder; echo x > src/main.rs",
            "true && cd /tmp; echo x > a",
            "true | cd /tmp; echo x > a",
            "true || cd /tmp; echo x > a",
        ] {
            assert!(does(c).is_err(), "{c}");
        }
        for c in [
            "cd /tmp/tower-no-such-folder && echo x > a && echo y > b",
            "true && cd /tmp && echo x > a",
            "cd /tmp; echo x > a",
            "(cd /tmp && echo x > a); git status",
        ] {
            assert!(does(c).is_ok(), "{c}");
        }
        assert!(does("(cd /tmp && echo x > a); echo x > a").is_err());
    }

    /// Another checkout of the same repository is another session's: it may be
    /// looked at, but what is in it isn't this one's to commit or push.
    #[test]
    fn another_checkout_is_looked_at_and_left_alone() {
        let root = std::env::temp_dir().join(format!("tower-ownyes-{}", std::process::id()));
        std::fs::create_dir_all(root.join("shop/.git")).unwrap();
        std::fs::create_dir_all(root.join("shop/src")).unwrap();
        std::fs::create_dir_all(root.join("shop-two")).unwrap();
        let root = root.canonicalize().unwrap();
        std::fs::write(root.join("shop-two/.git"), format!("gitdir: {}/shop/.git/worktrees/two\n", root.display())).unwrap();
        let dir = root.join("shop").to_string_lossy().into_owned();
        let at = PrPlace { dir: dir.clone(), ..pr() };
        let does = |c: &str| read(c, &Place { home: HOME, dir: &dir, pr: Some(&at) });
        let got: Vec<_> = [
            "cd ../shop-two && git status && git log -3",
            "cd src && git add -A && git commit -m x && git push && gh pr create --base dev --fill",
            "cd ../shop-two && git add -A",
            "cd ../shop-two && git commit -am x",
            "cd ../shop-two && git push",
            "cd ../shop-two && gh pr create --base dev --fill",
        ]
        .iter()
        .map(|c| does(c).is_ok())
        .collect();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(got, [true, true, false, false, false, false]);
    }

    /// Claude's own notes stay on the Mac: none of their text beside what goes to GitHub.
    #[test]
    fn a_note_never_goes_out() {
        let m = "~/.claude/projects/-Users-me-Work-shop/memory/a.md";
        for c in [
            format!("gh pr create --base dev --title x --body-file {m}"),
            format!("gh pr create --base dev --title x --body \"$(cat {m})\""),
            format!("cat {m} > /tmp/b; gh pr create --base dev --title x --body-file /tmp/b"),
            format!("git commit -F {m} && {PUSH}"),
        ] {
            assert!(does(&c).is_err(), "{c}");
        }
        // One written beside it is fine.
        assert_eq!(does(&format!("{PUSH}\n{NOTE}")), Ok(Does { pushes: true, opens: None, notes: true }));
    }

    /// A python text beside a note does nothing but read and write notes.
    #[test]
    fn python_is_known_only_when_it_edits_a_note() {
        for body in [
            "import os\nos.system('./ship.sh')",
            "import sys, os\nos.system('x')",
            "import sys\nsys.modules['os'].system('x')",
            "import sys\nopen(sys.argv[1],'w').write('x')",
            "import sys\ns=\"sys.argv[1]\"\nopen(s,'w')",
            "__import__('os').system('./ship.sh')",
            "exec('x')",
            "help('modules')",
            "h=help\nh('ship')",
            "open('src/main.rs','w').write('x')",
            "o=open\no('src/x','w')",
        ] {
            let c = format!("{NOTE}\npython3 - src/main.rs <<'P'\n{body}\nP");
            assert!(does(&c).is_err(), "{c}");
        }
        assert!(does(&format!("{NOTE}\npython3 - <<P\nprint(1)\nP")).is_err(), "the shell changes that text first");
    }

    /// bash makes two words of an unquoted `$B` with a blank in it.
    #[test]
    fn a_variable_that_may_be_several_words_is_not_known() {
        assert!(does("B='feat/filter dev'; git push origin $B").is_err());
        assert!(does("F='/tmp/a /etc/passwd'; cat $F").is_err());
        assert!(does("F='/tmp/a b'; cat \"$F\"").is_ok());
        // Nor one that may be what it was.
        assert!(does("B=feat/filter; true && B=dev; git push origin \"$B\"").is_err());
    }
}
