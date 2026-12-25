//! What a shell command only writes or hands on as text, and so doesn't do:
//! the words of `echo` and `printf`, the text of a heredoc that goes through
//! `cat` or `tee` or into a git message. The 90/10 rule reads a command
//! without it (`questions::without_data`): a note that says "removed the old
//! rows" removes nothing.
//!
//! A text is left out only when it is known where it goes: to the screen, into
//! a file, through programs that only read (`READERS`), into a git message.
//! What the shell puts into it (`$( … )`, a backtick, `$x`) always stays: that
//! runs. In doubt the text stays, and its words count.

use crate::shell::{self, CLOSE, OPEN, Script, Simple, Step, is_name};

/// Programs that only read what a pipe gives them, and print some of it.
const READERS: &[&str] = &["cat", "tee", "head", "tail", "grep", "egrep", "fgrep", "wc", "cut", "tr", "sort", "uniq", "nl", "column", "fold", "rev", "jq", "base64", "shasum", "md5", "pbcopy"];

/// Where these programs are, when they are named by their path.
const BINS: &[&str] = &["/bin", "/usr/bin", "/usr/local/bin", "/opt/homebrew/bin"];

/// What gives a command's words back to the shell after it ran.
/// (`$[ … ]` calculates, as `$(( … ))` does.)
const RETOLD: &[&str] = &["$[", "BASH_COMMAND", "ZSH_DEBUG_CMD", "ZSH_EVAL_CONTEXT", "histchars", "HISTFILE"];

/// What makes another program of a name: `alias cat=sh`. (`commands[cat]=…`:
/// the reader of the shell's lines gives up there.)
const RENAMES: &[&str] = &["alias", "hash", "enable", "disable", "functions", "autoload"];

/// Programs (the shell's own among them) that may make another command of a
/// name, or run what they read.
const TAKES_OVER: &[&str] = &[
    "alias", "unalias", "hash", "rehash", "enable", "disable", "autoload", "functions", "unfunction", "eval", "source", ".", "trap", "exec", "set", "setopt", "unsetopt", "emulate", "zmodload", "bindkey", "zle", "fc", "history", "xargs", "parallel", "script", "expect", "builtin", "read",
];

/// Programs that run the one behind them.
const RUNS_NEXT: &[&str] = &["env", "nice", "nohup", "command", "sudo", "doas", "time", "timeout", "gtimeout", "caffeinate", "noglob", "nocorrect", "stdbuf", "-"];

/// Shells: they run what they are given, unless that is a script's file.
const SHELLS: &[&str] = &["sh", "bash", "zsh", "dash", "ksh", "fish", "csh", "tcsh", "osascript"];

/// How far a text is followed from one place to the next.
const FAR: usize = 8;

/// More than what is read here: characters, steps, pipes. To follow each
/// text takes the longer the more there are, and no session needs as many.
const LONGEST: (usize, usize, usize) = (100_000, 300, 100);

/// `command` is too long to be read here: the user's, whatever it does.
pub fn too_long(command: &str) -> bool {
    command.len() > LONGEST.0 || shell::parse(command).is_some_and(|s| s.steps.len() > LONGEST.1 || s.pipes.len() > LONGEST.2)
}

/// `command` without what it only writes or hands on. `code`: how the text of
/// a heredoc that stays is read (its command, the text, whether all it prints
/// goes to known places); None: as it is.
pub fn without(command: &str, code: Code) -> String {
    Text::read(command, None, "").map_or_else(|| command.to_string(), |t| t.kept(code))
}

/// `without`, for a yes nobody looks at after it: only when every text that
/// goes into a file goes into a note (`note`, by its whole path, or as it is
/// named when its folder isn't known). (That nothing beside it runs one is
/// looked at apart: `command::beside`.)
pub fn without_in_notes(command: &str, code: Code, note: &dyn Fn(&str) -> bool, home: &str) -> String {
    match Text::read(command, Some(note), home) {
        Some(t) if t.runs().all(|(i, s)| t.into_notes(i, s)) => t.kept(code),
        _ => command.to_string(),
    }
}

/// How the text of a heredoc that stays is read (`without`).
pub type Code<'a> = &'a dyn Fn(&Simple, &str, bool) -> Option<String>;

/// `command` as it is read here: off the screen, with its wrapped lines
/// joined where it can't be read, or a heredoc has no command, without that.
pub fn as_read(command: &str) -> String {
    Text::read(command, None, "").map_or_else(|| command.to_string(), |t| t.c.iter().collect())
}

/// `command` as the screen shows it, with the lines joined again that its
/// wrap plainly split (`questions::wrapped_into`); a heredoc's text as it is.
pub fn unwrapped(command: &str) -> String {
    let mut out: Vec<String> = vec![];
    let mut lines = command.lines().peekable();
    while let Some(line) = lines.next() {
        let mut line = line.to_string();
        while let Some(next) = lines.next_if(|n| !n.trim().is_empty() && crate::questions::wrapped_into(&line, n)) {
            line = format!("{line} {next}");
        }
        let mut tags = vec![];
        for (k, _) in line.match_indices("<<") {
            let rest = line[k + 2..].trim_start_matches('-').trim_start().trim_start_matches(['\'', '"']);
            let tag: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
            if !tag.is_empty() {
                tags.push(tag);
            }
        }
        out.push(line);
        for tag in tags {
            for l in lines.by_ref() {
                out.push(if l.trim() == tag { tag.clone() } else { l.to_string() });
                if l.trim() == tag {
                    break;
                }
            }
        }
    }
    out.join("\n")
}

/// A `printf`'s form that has its words printed as they are (`%s`), no number
/// made of them: the shell calculates one, and runs what stands in that.
pub fn only_prints(form: &str) -> bool {
    let kinds = form.replace("%%", "");
    !form.starts_with('-') && !form.contains(OPEN) && kinds.split('%').skip(1).all(|k| k.trim_start_matches(|c: char| c.is_ascii_digit() || "-.".contains(c)).starts_with(['s', 'b', 'q', 'c']))
}

/// `sort`, `uniq` and `base64` asked for nothing that starts another program
/// or writes a file by itself. (Any other one: it has no such way.)
pub fn plain_reader(name: &str, args: &[String]) -> bool {
    let asks = |k: &str| args.iter().any(|a| a.starts_with(k));
    // (`-uo file`, `-Do file`.)
    let out = args.iter().any(|a| a.starts_with('-') && !a.starts_with("--") && a.contains('o'));
    match name {
        "sort" => !(out || asks("--o") || asks("--c") || asks("--files")),
        "uniq" => args.iter().filter(|a| !a.starts_with('-') || *a == "-").count() < 2,
        "base64" => !(out || asks("--o")),
        _ => true,
    }
}

/// The place of the program among a step's words, behind what it sets (`A=1`).
fn program_at(words: &[String]) -> Option<usize> {
    words.iter().position(|w| w.split_once('=').is_none_or(|(n, _)| !is_name(n.trim_end_matches('+'))))
}

/// A command and what the parser read in it.
struct Text<'a> {
    c: Vec<char>,
    script: Script,
    /// Which files a text may go into (`without_in_notes`); None: any.
    note: Option<&'a dyn Fn(&str) -> bool>,
    home: &'a str,
    /// `retold` and `steered`, looked at once.
    told: bool,
    turned: bool,
}

impl<'a> Text<'a> {
    fn read(command: &str, note: Option<&'a dyn Fn(&str) -> bool>, home: &'a str) -> Option<Text<'a>> {
        if too_long(command) {
            return None;
        }
        let read = |c: &str| {
            let mut t = Text { c: c.chars().collect(), script: shell::parse(c)?, note, home, told: false, turned: false };
            t.turned = t.steered();
            t.told = t.retold();
            Some(t)
        };
        // (A heredoc with no command of its own: a wrap may stand between them, `cat⏎>> "$M" <<'E'`.)
        let bare = |t: &Text| t.runs().any(|(_, s)| s.words.is_empty() && !s.texts.is_empty());
        match read(command) {
            Some(t) if bare(&t) => read(&unwrapped(command)).or(Some(t)),
            Some(t) => Some(t),
            None => read(&unwrapped(command)),
        }
    }

    fn slice(&self, (from, to): (usize, usize)) -> String {
        self.c[from..to].iter().collect()
    }

    fn run(&self, i: usize) -> Option<&Simple> {
        match self.script.steps.get(i) {
            Some(Step::Run(s)) => Some(s),
            _ => None,
        }
    }

    fn runs(&self) -> impl Iterator<Item = (usize, &Simple)> {
        self.script.steps.iter().enumerate().filter_map(|(i, s)| if let Step::Run(s) = s { Some((i, s)) } else { None })
    }

    fn kept(&self, code: Code) -> String {
        // (From, to, what stands there instead.)
        let mut cuts: Vec<(usize, usize, String)> = vec![];
        for (i, s) in self.runs() {
            let known = !self.told && self.ways(i, 0);
            for j in if known { self.words_of(i) } else { vec![] } {
                cuts.extend(s.at.get(j).into_iter().flat_map(|at| self.between_fills(*at)).map(|(from, to)| (from, to, "\"\"".into())));
            }
            let data = known && self.writes_its_text(s);
            for (from, to, fills) in &s.texts {
                match data {
                    true if *fills => cuts.extend(self.between_fills((*from, *to)).into_iter().map(|(from, to)| (from, to, "\n".into()))),
                    true => cuts.push((*from, *to, String::new())),
                    false => cuts.extend(code(s, &self.slice((*from, *to)), known).map(|t| (*from, *to, format!("{t}\n")))),
                }
            }
        }
        cuts.sort_by_key(|c| (c.0, usize::MAX - c.1));
        let (mut out, mut at) = (String::new(), 0);
        for (from, to, instead) in cuts {
            // (One in another: it is gone with the outer one.)
            if from < at {
                continue;
            }
            out.push_str(&self.slice((at, from)));
            out.push_str(&instead);
            at = to;
        }
        out.push_str(&self.slice((at, self.c.len())));
        out
    }

    /// That part of the command without what the shell puts into it.
    fn between_fills(&self, (from, to): (usize, usize)) -> Vec<(usize, usize)> {
        let mut inside: Vec<(usize, usize)> = self.script.fills.iter().copied().filter(|f| from <= f.0 && f.1 <= to).collect();
        inside.sort_by_key(|f| (f.0, usize::MAX - f.1));
        let (mut at, mut out) = (from, vec![]);
        for f in inside {
            // (One in another belongs to the outer one.)
            if f.0 >= at {
                out.push((at, f.0));
                at = f.1;
            }
        }
        out.push((at, to));
        out
    }

    /// The shell may get a command's words again after it ran (`$_`), all that
    /// is printed goes into a program (`exec > >(sh)`), `cat` or `echo` may be
    /// another program, or what a function prints goes on where it is called.
    fn retold(&self) -> bool {
        let renames = |s: &Simple| program_at(&s.words).is_some_and(|p| RENAMES.contains(&s.words[p].as_str()));
        let calls = |s: &Simple| program_at(&s.words).is_some_and(|p| s.words[p].contains(OPEN) || self.script.functions.contains(&s.words[p]));
        // (`$A cat=sh`: one of the shell's own, or not written out.)
        let own = |v: &str| v.is_empty() || v.contains(OPEN) || RENAMES.contains(&v) || TAKES_OVER.contains(&v) || shell::GIVES.contains(&v);
        let unnamed = |s: &Simple| {
            let Some(name) = program_at(&s.words).and_then(|p| s.words[p].strip_prefix(OPEN)).and_then(|w| w.split_once(CLOSE)).filter(|(_, rest)| !rest.contains('/')).map(|(n, _)| n) else { return false };
            let given = self.given(name);
            given.is_empty() || given.iter().any(|(_, v)| own(v))
        };
        // (Where programs are looked for: `cat` may be another file there.)
        // (In front of a program, or given by one of the shell's own: not `gh … -f path=a`.)
        let given = |s: &Simple| program_at(&s.words).map_or(s.words.len(), |p| if s.words[p].contains(OPEN) || s.words[p..].iter().any(|w| shell::GIVES.contains(&w.as_str())) { s.words.len() } else { p });
        let finds = |s: &Simple| s.words[..given(s)].iter().filter(|w| w.split(['=', '[', '+']).next().is_some_and(|n| matches!(n, "PATH" | "path"))).any(|w| w.contains('=') && !self.has_none(w));
        let all: String = self.c.iter().collect();
        RETOLD.iter().any(|w| all.contains(w))
            || self.script.fills.iter().any(|f| matches!(self.slice(*f).as_str().trim_start_matches(['$', '{']).split(|c: char| !(c.is_alphanumeric() || c == '_')).next(), Some("_")))
            || self.runs().any(|(_, s)| renames(s) || unnamed(s) || finds(s) || s.writes.iter().any(|w| w.contains(OPEN) && w.contains('(')))
            // (A function may be called in what `eval`, a trap or `sh -c` runs, too.)
            || (!self.script.functions.is_empty() && (self.turned || self.runs().any(|(k, s)| calls(s) && !self.ways(k, 0))))
    }

    /// `PATH=…` with folders that are written out and have none of the programs
    /// known here, now or by anything else this command does.
    fn has_none(&self, word: &str) -> bool {
        let all: String = self.c.iter().collect();
        word.strip_prefix("PATH=").is_some_and(|v| {
            shell::written(v).split(':').all(|part| {
                let folder = part.strip_prefix("${HOME}").or_else(|| part.strip_prefix('~')).map_or_else(|| part.to_string(), |rest| format!("{}{rest}", crate::config::home().display()));
                let last = part.rsplit("${HOME}").next().unwrap_or(part);
                let told_once = last.len() > 2 && all.matches(last).count() == 1;
                matches!(part, "${PATH}") || BINS.contains(&part) || (folder.starts_with('/') && !folder.contains("${") && told_once && !READERS.iter().chain(&["echo", "printf", "git"]).any(|p| std::path::Path::new(&folder).join(p).exists()))
            })
        })
    }

    /// The program a step runs, by its place among the words and its name;
    /// none for one that isn't written out, or that the command defines itself.
    fn program<'s>(&self, s: &'s Simple) -> Option<(usize, &'s str)> {
        let p = program_at(&s.words)?;
        let word = s.words[p].as_str();
        let name = match word.rsplit_once('/') {
            Some((dir, name)) if BINS.contains(&dir) => name,
            Some(_) => return None,
            None => word,
        };
        (!word.contains(OPEN) && !self.script.functions.iter().any(|f| f == name)).then_some((p, name))
    }

    /// The words of step `i` that are only text: all of an `echo`'s. (Not a
    /// `printf`'s that gives them to a name, `-v`, or that calculates, `%d`.)
    fn words_of(&self, i: usize) -> Vec<usize> {
        match self.run(i).and_then(|s| Some((s, self.program(s)?))) {
            Some((s, (p, "echo"))) => (p + 1..s.words.len()).collect(),
            Some((s, (p, "printf"))) if s.words.get(p + 1).is_some_and(|f| only_prints(f)) => (p + 1..s.words.len()).collect(),
            _ => vec![],
        }
    }

    /// Something in the command may make another program of a name, or run
    /// what it reads.
    fn steered(&self) -> bool {
        self.runs().any(|(_, s)| {
            let Some(p) = program_at(&s.words) else { return false };
            let is = |list: &[&str], w: &String| list.contains(&w.rsplit('/').next().unwrap_or_default());
            let next = if is(RUNS_NEXT, &s.words[p]) { s.words.len() } else { p + 1 };
            // (A shell with a script's file is as any other program.)
            let file = |w: &String| !w.starts_with('-') && (!w.starts_with(OPEN) || w.contains('/'));
            (p..next).any(|j| is(TAKES_OVER, &s.words[j]) || (is(SHELLS, &s.words[j]) && !s.words.get(j + 1).is_some_and(file)))
        })
    }

    /// The text of its heredoc is only written: `cat`, `tee`, a git message
    /// read from it. (Nothing written in front of it: a loop or a group may read it.)
    fn writes_its_text(&self, s: &Simple) -> bool {
        let Some((p, name)) = self.program(s) else { return false };
        let mut words: Vec<&str> = s.words[p + 1..].iter().map(String::as_str).collect();
        if let ["-C", _, ..] = words.as_slice() {
            words.drain(..2);
        }
        match name {
            "cat" | "tee" => self.only_reads(s),
            // (Its own command first: a `-c alias.x=…` before it may make it any other.)
            "git" => {
                matches!(words.first(), Some(&"commit" | &"tag" | &"notes"))
                    && (words.windows(2).any(|p| matches!(p, ["-F" | "--file", "-"])) || words.iter().any(|w| matches!(*w, "-F-" | "--file=-")))
            }
            _ => false,
        }
    }

    /// Whether it is known where all goes that step `i` prints or is given to
    /// write.
    fn ways(&self, i: usize, far: usize) -> bool {
        let Some(s) = self.run(i) else { return false };
        if far > FAR {
            return false;
        }
        // Through every pipe it goes into, and the ones behind that.
        let mut goes = vec![(i, i + 1)];
        let mut n = 0;
        while let Some(part) = goes.get(n).copied() {
            n += 1;
            for (from, to) in &self.script.pipes {
                if from.0 >= part.1 || part.0 >= from.1 || goes.contains(to) {
                    continue;
                }
                let reads = |k: usize| match &self.script.steps[k] {
                    Step::Run(r) => self.only_reads(r),
                    _ => false,
                };
                if !(to.0..to.1).all(reads) || to.0 == to.1 {
                    return false;
                }
                goes.push(*to);
            }
        }
        // Printed in a `$( … )`: into the word that has it.
        let Some(at) = s.at.first().map(|a| a.0).or_else(|| s.texts.first().map(|t| t.0)) else { return false };
        match self.script.fills.iter().filter(|f| f.0 <= at && at < f.1).min_by_key(|f| f.1 - f.0) {
            Some(f) => self.holder(*f).is_some_and(|(k, j)| self.apart(*f, self.run(k).map(|s| s.at[j])) && self.takes_text(k, j, far + 1)),
            None => true,
        }
    }

    /// Every file step `i` writes to is one a text may go into (`note`).
    fn into_notes(&self, i: usize, s: &Simple) -> bool {
        self.note.is_none_or(|note| self.targets(i, s).iter().all(|t| t.as_deref().is_some_and(note)))
    }

    /// The files step `i` writes to by the shell or as `tee`, by their whole
    /// paths; None for one that isn't written out.
    fn targets(&self, i: usize, s: &Simple) -> Vec<Option<String>> {
        let tee = match self.program(s) {
            Some((p, "tee")) => &s.words[p + 1..],
            _ => &[],
        };
        s.writes.iter().chain(tee.iter().filter(|w| !w.starts_with('-'))).filter(|w| !matches!(w.as_str(), "/dev/null" | "/dev/stdout" | "/dev/stderr" | "/dev/tty")).map(|w| self.path(i, w, 0)).collect()
    }

    /// The whole path a word stands for: `~`, `$HOME` and a name the command
    /// gives one written-out value filled in, from the one folder it goes to.
    fn path(&self, i: usize, word: &str, far: usize) -> Option<String> {
        if far > FAR || word.contains(['*', '?', '[', '{']) {
            return None;
        }
        if let Some(rest) = word.strip_prefix(OPEN) {
            let (name, rest) = rest.split_once(CLOSE)?;
            let start = if name == "HOME" && self.given("HOME").is_empty() { self.home.to_string() } else { self.path(i, self.value(name, i)?, far + 1)? };
            return (!rest.contains([OPEN, CLOSE])).then(|| format!("{start}{rest}"));
        }
        if word.contains([OPEN, CLOSE]) {
            return None;
        }
        if let Some(rest) = word.strip_prefix("~/") {
            return Some(format!("{}/{rest}", self.home));
        }
        if word.starts_with('/') {
            return Some(word.to_string());
        }
        // From the folder it went to before: one `cd`, for certain, into a folder that is there.
        let mut cds = self.runs().filter(|(_, s)| s.words.iter().any(|w| matches!(w.as_str(), "cd" | "pushd" | "popd" | "chdir")));
        let folder = match (cds.next(), cds.next()) {
            (Some((at, cd)), None) if self.surely_before(at, i) => match cd.words.as_slice() {
                [cd, folder] if cd == "cd" && folder.starts_with(['/', '~', OPEN]) => self.path(at, folder, far + 1).filter(|f| std::path::Path::new(f).is_dir()),
                _ => None,
            },
            _ => None,
        };
        Some(folder.map_or_else(|| word.to_string(), |f| format!("{}/{}", f.trim_end_matches('/'), word.trim_start_matches("./"))))
    }

    /// Step `at` runs, once and in the same shell, before step `i`.
    fn surely_before(&self, at: usize, i: usize) -> bool {
        let inside = self.script.steps[..at].iter().map(|s| i32::from(*s == Step::Enter) - i32::from(*s == Step::Leave)).sum::<i32>();
        at < i && inside == 0 && self.run(at).is_some_and(|s| !s.maybe && s.scope.is_empty())
    }

    /// Every value the command gives `name`, and where.
    fn given(&self, name: &str) -> Vec<(usize, &str)> {
        let mut out = vec![];
        for (k, step) in self.script.steps.iter().enumerate() {
            match step {
                Step::Run(s) => out.extend(s.words.iter().filter_map(|w| w.split_once('=')).filter(|(n, _)| n.trim_end_matches('+') == name).map(|(n, v)| (k, if n.ends_with('+') { "" } else { v }))),
                Step::For(n, ..) if n == name => out.push((k, "")),
                _ => {}
            }
        }
        out
    }

    /// The one value it gives `name`, by a step of its own before step `i`.
    fn value(&self, name: &str, i: usize) -> Option<&str> {
        let given = self.given(name);
        let [(at, value)] = given.as_slice() else { return None };
        let own = self.run(*at).is_some_and(|s| program_at(&s.words).is_none_or(|p| s.words[p] == "export"));
        (own && !value.is_empty() && self.surely_before(*at, i)).then_some(*value)
    }

    /// One of `READERS`, asked for nothing that starts another program or
    /// writes a file by itself.
    fn only_reads(&self, s: &Simple) -> bool {
        self.program(s).is_some_and(|(p, name)| READERS.contains(&name) && plain_reader(name, &s.words[p + 1..]))
    }

    /// The word that has that part of the command in it: its step, and which one.
    fn holder(&self, (from, to): (usize, usize)) -> Option<(usize, usize)> {
        self.runs().flat_map(|(k, s)| s.at.iter().enumerate().map(move |(j, a)| (k, j, *a))).filter(|(_, _, a)| a.0 <= from && to <= a.1).min_by_key(|(_, _, a)| a.1 - a.0).map(|(k, j, _)| (k, j))
    }

    /// What the shell puts in at `fill` goes into the word (or the text) that
    /// stands at `place` as it is: not into another name first
    /// (`${Z:=$( … )}`), nor into something it calculates (`$(( $x ))`).
    fn apart(&self, fill: (usize, usize), place: Option<(usize, usize)>) -> bool {
        place.is_some_and(|p| !self.script.fills.iter().any(|g| *g != fill && p.0 <= g.0 && g.0 <= fill.0 && fill.1 <= g.1 && g.1 <= p.1))
    }

    /// Word `j` of step `k` is only text there: an `echo`'s, a git message's,
    /// or the value of a name that is used for nothing else.
    fn takes_text(&self, k: usize, j: usize, far: usize) -> bool {
        let Some(s) = self.run(k) else { return false };
        if self.words_of(k).contains(&j) {
            return self.ways(k, far);
        }
        let word = s.words[j].as_str();
        if let Some((name, _)) = word.split_once('=').filter(|(n, _)| is_name(n)) {
            return s.words.len() == 1 && self.only_text(name, far);
        }
        let Some((p, program)) = self.program(s) else { return false };
        let says = |w: &str| matches!(w, "-m" | "-am" | "--message" | "-b" | "--body" | "-t" | "--title");
        let about = match (program, s.words.get(p + 1).map(String::as_str)) {
            ("git", Some("commit" | "tag" | "notes" | "merge")) => true,
            ("gh", Some("pr" | "issue")) => true,
            _ => false,
        };
        about && j > p + 1 && (says(&s.words[j - 1]) || word.split_once('=').is_some_and(|(flag, _)| says(flag)))
    }

    /// The shell puts something else in at that place.
    fn filled(&self, i: usize) -> bool {
        self.script.fills.iter().any(|f| f.0 <= i && i < f.1)
    }

    /// Every place that names `name` gives it a value, or has it as text.
    fn only_text(&self, name: &str, far: usize) -> bool {
        // (A file that is sourced, or a program after `set -a`, has it too.)
        if far > FAR || self.turned {
            return false;
        }
        let n: Vec<char> = name.chars().collect();
        let part = |c: Option<&char>| c.is_some_and(|c| c.is_ascii_alphanumeric() || *c == '_');
        (0..self.c.len().saturating_sub(n.len() - 1)).filter(|i| self.c[*i..].starts_with(&n) && !(*i > 0 && part(self.c.get(*i - 1))) && !part(self.c.get(*i + n.len()))).all(|i| {
            // As `$x` or `${x}`, nothing done to it.
            let plain = |place: (usize, usize)| {
                let fill = self.script.fills.iter().copied().filter(|f| f.0 <= i && i < f.1 && place.0 <= f.0).min_by_key(|f| f.1 - f.0);
                fill.is_some_and(|f| [format!("${name}"), format!("${{{name}}}")].contains(&self.slice(f)) && self.apart(f, Some(place)))
            };
            if let Some((k, s, t)) = self.runs().find_map(|(k, s)| s.texts.iter().find(|t| t.0 <= i && i < t.1).map(|t| (k, s, t))) {
                // (In a text that isn't filled in the name is a word like any.)
                return self.writes_its_text(s) && (!t.2 || !self.filled(i) || (plain((t.0, t.1)) && self.ways(k, far + 1)));
            }
            let Some((k, j)) = self.holder((i, i + n.len())) else { return false };
            let Some(s) = self.run(k) else { return false };
            (s.at[j].0 == i && self.c.get(i + n.len()) == Some(&'=')) || ((!self.filled(i) || plain(s.at[j])) && self.takes_text(k, j, far + 1))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A note named from the folder the command went to is that folder's: only
    /// one that is there, and that it surely is in by then.
    #[test]
    fn a_note_is_known_by_the_folder_the_command_is_in() {
        let root = env!("CARGO_MANIFEST_DIR");
        let left = |c: &str| {
            let c = c.replace("ROOT", root).replace("NOTE", "note.md <<'E'\nthe boats\nE\n");
            !without_in_notes(&c, &|_, _, _| None, &|f| f == format!("{root}/src/note.md"), "/Users/me").contains("boats")
        };
        for c in ["cat >> ROOT/src/NOTE", "cd ROOT/src && cat >> NOTE", "D=ROOT/src; cd \"$D\"; cat >> ./NOTE"] {
            assert!(left(c), "{c}");
        }
        for c in ["cat >> NOTE", "cd ROOT/src; cd /; cat >> NOTE", "cd ROOT; cd src; cat >> NOTE", "cd ROOT/none; cat >> NOTE", "(cd ROOT/src); cat >> NOTE", "false && cd ROOT/src; cat >> NOTE", "cat >> NOTEcd ROOT/src", "cd src; cat >> NOTE", "cd ROOT/src; cat >> ../NOTE",
            "D=ROOT/src true; cat >> $D/NOTE", "D=ROOT/src; D+=/..; cat >> $D/NOTE", "D+=ROOT/src; cat >> $D/NOTE", "D=ROOT; D+=/src; cat >> $D/NOTE", "for D in ROOT/src; do cat >> $D/NOTEdone"] {
            assert!(!left(c), "{c}");
        }
    }

    /// A name for the home folder counts as that only when the command gives it no other,
    /// and one with a pattern in it for no file.
    #[test]
    fn a_note_is_one_file_that_is_known() {
        let left = |c: &str| !without_in_notes(&format!("{c} <<'E'\nthe boats\nE\n"), &|_, _, _| None, &|f| f.starts_with("/home/me/notes/"), "/home/me").contains("boats");
        for (c, ok) in [("cat >> ~/notes/a.md", true), ("cat >> $HOME/notes/a.md", true), ("HOME=/tmp; cat >> $HOME/notes/a.md", false), ("cat >> ~/notes/*.md", false), ("cat >> ~/notes/{a.md,../b}", false)] {
            assert_eq!(left(c), ok, "{c}");
        }
    }

    /// What `printf` makes a number of, and a name that something is done to,
    /// isn't only text.
    #[test]
    fn a_text_that_is_used_for_more_stays() {
        for (c, stays) in [
            ("printf '%s %q' 'boats' a", false),
            ("printf '%d' 'boats'", true),
            ("printf \"$F\" 'boats'", true),
            ("X=$(echo 'boats'); echo \"$X ${X}\"", false),
            ("X=$(echo 'boats'); echo \"${X:0:3}\"", true),
        ] {
            assert_eq!(without(c, &|_, _, _| None).contains("boats"), stays, "{c}");
        }
    }

    /// `cat` may be another program where the command says where to look for it.
    #[test]
    fn a_program_may_be_another_one_where_it_is_looked_for() {
        for (c, stays) in [
            ("PATH=/opt/homebrew/bin:$PATH; echo 'boats' | cat", false),
            ("export PATH=\"$HOME/.none-there/bin:$PATH\"; echo 'boats' | cat", false),
            ("mkdir -p /tmp/none-there; cp a /tmp/none-there/cat; PATH=/tmp/none-there:$PATH; echo 'boats' | cat", true),
            ("PATH=a:$PATH; echo 'boats' | cat", true),
            ("PATH=$X:$PATH; echo 'boats' | cat", true),
            ("PATH=tools:$PATH; echo 'boats' | cat", true),
            // A function of that name, or what one prints, goes on where it is called.
            ("cat() { a; }; echo 'boats' | cat", true),
            ("f() { echo 'boats'; }; f | a", true),
            ("f() { echo 'boats'; }; f", false),
            // Into a name first, or into a text that goes on.
            ("echo \"${Z:=$(echo 'boats')}\"; a $Z", true),
            ("X=$(echo 'boats'); echo \"${Z:=$X}\"; a $Z", true),
            ("X=$(echo 'boats'); a <<E\n$X\nE", true),
            ("X=$(echo 'boats'); cat <<E | a\n$X\nE", true),
            ("X=$(echo 'boats'); cat <<E\n$X\nE", false),
            ("PATH=/bin/../bin:$PATH; echo 'boats' | cat", true),
            ("path=(/tmp/a); echo 'boats' | cat", true),
            ("path+=(/tmp/a); echo 'boats' | cat", true),
            ("PATH+=:/tmp/a; echo 'boats' | cat", true),
            ("export PATH=a:$PATH; echo 'boats' | cat", true),
            ("gh api a -f path=src/a; echo 'boats' | cat", false),
            // What runs isn't written out, or one of the shell's own.
            ("$X a; echo 'boats' | cat", true),
            ("X=set; $X -A a b; echo 'boats' | cat", true),
            ("X=ls; $X a; echo 'boats' | cat", false),
            ("$X/ls a; echo 'boats' | cat", false),
        ] {
            assert_eq!(without(c, &|_, _, _| None).contains("boats"), stays, "{c}");
        }
    }
}
