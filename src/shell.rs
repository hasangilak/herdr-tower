//! What a shell command (zsh, bash, sh) would run: each simple command in
//! it, in order, wherever it stands: in a list, a pipe, a loop, a function's
//! body, `( … )`, `$( … )`, backticks, `<( … )` or a heredoc the shell still
//! expands. It only reads: nothing is run or expanded.
//!
//! It is made for judging a command (`crate::command`), so it never guesses:
//! what it can't read for sure makes the whole command unreadable (`None`).

/// Around what the shell would put in a word at run time (`$S`, `${S:?}`,
/// `$(date)`), as it is written, its `$` left out.
pub const OPEN: char = '\u{E000}';
pub const CLOSE: char = '\u{E001}';

/// How deep one shell may stand in another.
const DEPTH: usize = 12;

/// One simple command: `A=1 node x.mjs "$S" > out.txt`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Simple {
    /// Its words, quotes off, expansions between `OPEN` and `CLOSE`; the
    /// assignments before it too. Empty for a redirection alone.
    pub words: Vec<String>,
    /// The files it writes by redirection (`>`, `>>`, `&>`).
    pub writes: Vec<String>,
    /// One of them it adds to (`>>`): its text isn't all of the file.
    pub adds: bool,
    /// The files it reads by redirection (`<`).
    pub reads: Vec<String>,
    /// What it is fed: the text of its heredoc or here-string.
    pub body: Option<String>,
    /// It may not run, or run more than once: in a condition, a loop, a
    /// case, a function's body, or after `||`.
    pub maybe: bool,
    /// All it stands in that may not run, or runs apart: a branch, a loop's or
    /// a function's inside, what follows `&&` or `||`, a side of a pipe (each
    /// by a number). What it does is certain for what stands in all of it too.
    pub scope: Vec<usize>,
    /// It runs when the one before it went well (`&&`).
    pub chained: bool,
    /// Where each of its words stands in the command, from and to (counted in
    /// characters). Empty in a text read by itself (backticks, what a heredoc
    /// has filled in).
    pub at: Vec<(usize, usize)>,
    /// Where its heredocs' texts stand, and whether the shell fills them in.
    pub texts: Vec<(usize, usize, bool)>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Run(Simple),
    /// `for NAME in words`: the words.
    For(String, Vec<String>, Vec<usize>),
    /// A subshell begins or ends: its folder and variables are its own.
    Enter,
    Leave,
}

/// What a command runs, and the functions it defines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Script {
    pub steps: Vec<Step>,
    pub functions: Vec<String>,
    /// Its loops: the steps of each, from the first to the one after the last (a `while`'s condition too).
    pub loops: Vec<(usize, usize)>,
    /// Its pipes: the steps of what prints and of what reads it, each from
    /// the first to the one after the last.
    pub pipes: Vec<((usize, usize), (usize, usize))>,
    /// Where the shell puts something else in: each `$x`, `$( … )`, `<( … )`
    /// and backtick, one in another too.
    pub fills: Vec<(usize, usize)>,
    /// The shell works something out in it that is no step: `[[ … ]]`,
    /// `(( … ))`, a `case`, an index or an offset that isn't a plain number.
    pub more: bool,
    /// A word has an index with a command in it as plain text (`'x[$(c)]'`),
    /// and something here calculates: the shell runs that where the two meet.
    index: bool,
    calculates: bool,
}

impl Script {
    /// `sub`'s steps after its own.
    fn takes(&mut self, sub: Script) {
        self.more |= sub.more;
        self.index |= sub.index;
        self.calculates |= sub.calculates;
        let n = self.steps.len();
        self.steps.extend(sub.steps);
        self.functions.extend(sub.functions);
        self.loops.extend(sub.loops.into_iter().map(|(a, b)| (a + n, b + n)));
        self.pipes.extend(sub.pipes.into_iter().map(|(a, b)| ((a.0 + n, a.1 + n), (b.0 + n, b.1 + n))));
    }

    /// `sub`'s steps right before its own step `at`: a loop that begins with that step has them inside.
    fn takes_before(&mut self, at: usize, sub: Script) {
        self.more |= sub.more;
        self.index |= sub.index;
        self.calculates |= sub.calculates;
        let n = sub.steps.len();
        self.steps.splice(at..at, sub.steps);
        self.functions.extend(sub.functions);
        let moved = |i: usize| if i > at { i + n } else { i };
        self.loops.iter_mut().for_each(|l| *l = (moved(l.0), moved(l.1)));
        self.loops.extend(sub.loops.into_iter().map(|(a, b)| (a + at, b + at)));
        // (What stands right before a step belongs to that side of a pipe.)
        self.pipes.iter_mut().for_each(|(a, b)| (*a, *b) = ((moved(a.0), moved(a.1)), (moved(b.0), moved(b.1))));
        self.pipes.extend(sub.pipes.into_iter().map(|(a, b)| ((a.0 + at, a.1 + at), (b.0 + at, b.1 + at))));
    }
}

/// Reads `command`. None: something in it can't be read for sure.
pub fn parse(command: &str) -> Option<Script> {
    parse_at(command, 0, false)
}

/// The same for a command read before anything of it ran: a folder it goes to first can be looked at on the disk.
pub fn parse_first(command: &str) -> Option<Script> {
    parse_at(command, 0, true)
}

fn parse_at(command: &str, depth: usize, first: bool) -> Option<Script> {
    if depth > DEPTH || command.contains([OPEN, CLOSE, '\0']) {
        return None;
    }
    let mut s = Shell { c: command.chars().collect(), i: 0, out: Script::default(), docs: vec![], depth, within: 0, loops: vec![], after: ' ', stand: Stand::default(), ids: 0, first };
    s.list(End::Text)?;
    s.piped();
    // Two shells that read it in two ways.
    let twofold = s.out.fills.iter().any(|f| !ends_there(&s.c, *f));
    // A heredoc whose text never came, a loop that never ends.
    (s.docs.is_empty() && s.within == 0 && !twofold && !turned(&s.out.steps) && !(s.out.calculates && (s.out.index || hands_on(&s.out.steps)))).then_some(s.out)
}

/// The Mac's old bash finds the `)` of a `$( … )` by its quotes and brackets
/// alone, in a heredoc's text too: whether it is the one found here. (One it
/// never finds is no command to it at all.)
fn ends_there(c: &[char], (from, to): (usize, usize)) -> bool {
    if c[from..].get(1) != Some(&'(') || !c[from..to].windows(2).any(|w| w == ['<', '<']) {
        return true;
    }
    let (mut i, mut depth, mut quote) = (from + 1, 0, None);
    while let Some(x) = c.get(i) {
        match (*x, quote) {
            ('\\', None | Some('"')) => i += 1,
            ('\'' | '"', None) => quote = Some(*x),
            (q, Some(open)) if q == open => quote = None,
            ('(', None) => depth += 1,
            (')', None) => {
                depth -= 1;
                if depth == 0 {
                    return i + 1 == to;
                }
            }
            _ => {}
        }
        i += 1;
    }
    true
}

/// Programs of the shell's own that calculate what they are given, or take it for a name with an index.
const CALCULATES: &[&str] = &[
    "set", "print", "read", "unset", "test", "[", "let", "printf", "export", "local", "declare", "typeset", "readonly", "integer", "float", "getopts", "mapfile", "readarray", "wait"];

/// Those that calculate too, but nothing where they get only plain numbers and options (`exit 1`).
const COUNTS: &[&str] = &[
    "exit", "return", "shift", "break", "continue", "logout", "private", "vared", "kill", "fg", "bg", "jobs", "disown", "ulimit", "limit", "umask", "fc", "history", "sched", "echotc", "echoti", "zformat", "zparseopts", "zstat", "strftime", "zselect", "sysread", "syswrite", "sysseek", "zpty", "ztcp", "zsocket",
];

/// Programs of the shell's own that give a name a value.
pub const GIVES: &[&str] = &["set", "print", "printf", "read", "export", "local", "declare", "typeset", "readonly", "integer", "float", "private", "getopts", "mapfile", "readarray", "vared", "zformat", "zparseopts", "zstat", "strftime", "sysread", "env"];

/// Names by which the shell makes another program of a word, or runs a text:
/// its own tables, what stands for no command at all, what it prints before
/// a line or runs between two.
const TURNS: &[&str] = &[
    "functions", "dis_functions", "functions_source", "aliases", "dis_aliases", "galiases", "dis_galiases", "saliases", "dis_saliases", "commands", "builtins", "dis_builtins", "options", "nameddirs", "userdirs", "modules", "patchars", "reswords", "BASH_ALIASES", "BASH_CMDS", "BASH_ENV",
    "ENV", "ZDOTDIR", "NULLCMD", "READNULLCMD", "PS0", "PS1", "PS2", "PS3", "PS4", "PROMPT", "PROMPT2", "PROMPT3", "PROMPT4", "RPROMPT", "RPROMPT2", "RPS1", "RPS2", "SPROMPT", "PROMPT_COMMAND", "prompt", "precmd_functions", "preexec_functions", "chpwd_functions", "periodic_functions",
    "zshexit_functions", "zshaddhistory_functions", "zsh_directory_name_functions", "SHELLOPTS", "BASHOPTS",
];

/// Settings of the shell that change nothing of how it reads its lines or its
/// names (as zsh takes them: without `_`, in small letters, `no` before one or not).
const PLAIN_OPTIONS: &[&str] = &["errexit", "nounset", "unset", "pipefail", "xtrace", "verbose", "nullglob", "nomatch", "extendedglob", "globstar", "dotglob", "globdots", "extglob", "failglob", "nocaseglob", "caseglob", "noclobber", "clobber", "allexport", "noglob", "glob", "monitor", "notify", "bgnice", "shwordsplit"];

/// The command makes another program of a word, has the shell run a text, or
/// gives a value to a name that isn't written out, which may be one of those.
fn turned(steps: &[Step]) -> bool {
    // The name a word gives a value: `x`, `x=1`, `x+=1`, `x[1]=2`.
    let name = |w: &str| w.split(['=', '[', '+', '?']).next().unwrap_or("").to_string();
    let tells = |w: &str| TURNS.contains(&name(w).as_str());
    let filled = |w: &str| w.split(['=', '[']).next().is_some_and(|n| n.contains(OPEN));
    steps.iter().any(|step| match step {
        Step::For(n, ..) => TURNS.contains(&n.as_str()),
        Step::Run(s) => {
            let last = |w: &String| w.rsplit('/').next().unwrap_or("").to_string();
            let front = s.words.iter().take_while(|w| w.split_once('=').is_some_and(|(n, _)| is_name(n.trim_end_matches('+')) || n.contains('['))).count();
            // (Behind what only runs it: `command export …`. An `env` wherever it stands.)
            let first = front + s.words[front..].iter().take_while(|w| matches!(w.as_str(), "command" | "builtin" | "exec" | "noglob" | "nocorrect" | "-") || w.starts_with('-')).count();
            let own = s.words.get(first).filter(|w| GIVES.contains(&last(w).as_str()) || matches!(last(w).as_str(), "setopt" | "unsetopt" | "shopt" | "emulate")).map(|_| first);
            let Some(p) = own.or_else(|| s.words.iter().position(|w| last(w) == "env")) else {
                // (`$A functions=…`: what runs there isn't written out.)
                let any = s.words.get(first).is_some_and(|w| w.starts_with(OPEN));
                return s.words[..if any { s.words.len() } else { front }].iter().any(|w| tells(w));
            };
            let (what, given) = (last(&s.words[p]), &s.words[p + 1..]);
            let option = |w: &String, of: &[char]| w.starts_with(['-', '+']) && !w.starts_with("--") && w.contains(of);
            let plain = |w: &String| {
                let w = w.replace('_', "").to_lowercase();
                PLAIN_OPTIONS.contains(&w.as_str()) || w.strip_prefix("no").is_some_and(|w| PLAIN_OPTIONS.contains(&w))
            };
            s.words[..front].iter().chain(given).any(|w| tells(w))
                || match what.as_str() {
                    "emulate" => true,
                    "setopt" | "unsetopt" => !given.iter().all(plain),
                    "shopt" => !given.iter().all(|w| matches!(w.as_str(), "-s" | "-u" | "-q") || plain(w)),
                    // (`set -euo pipefail`; what stands behind a `--` is no option.)
                    "set" => {
                        let options = given.iter().take_while(|w| *w != "--").collect::<Vec<_>>();
                        let letters = |w: &str| w[1..].chars().all(|c| "euxvfnao".contains(c));
                        options.iter().any(|w| w.starts_with(['-', '+']) && !letters(w)) || options.windows(2).any(|w| option(w[0], &['o']) && !plain(w[1]))
                    }
                    // (A prompt's text, which the shell fills in.)
                    "print" => given.iter().any(|w| option(w, &['P'])) || given.windows(2).any(|w| option(&w[0], &['v']) && filled(&w[1])),
                    "printf" => given.windows(2).any(|w| w[0] == "-v" && filled(&w[1])) || given.first().is_some_and(|w| w.starts_with("-v") && filled(w)),
                    "env" => given.iter().take_while(|w| w.contains('=') || w.starts_with('-')).any(|w| filled(w)),
                    // (`typeset -n a=b`, `-T A a`: one name for another.)
                    "typeset" | "declare" | "local" | "private" => given.iter().any(|w| option(w, &['n', 'T']) || filled(w)),
                    // (`-p "$x"` is what it asks.)
                    "read" | "vared" => given.iter().enumerate().any(|(k, w)| filled(w) && !(k > 0 && option(&given[k - 1], &['p', 't', 'u', 'd']))),
                    _ => given.iter().any(|w| filled(w)),
                }
        }
        _ => false,
    })
}

/// Names whose value the shell takes for a number.
const NUMBERS: &[&str] = &["OPTIND", "RANDOM", "SECONDS", "LINENO", "COLUMNS", "LINES", "HISTSIZE", "SAVEHIST", "HISTCMD"];

/// A command as plain text (`'$(c)'`) that a name gets, or that a `$( … )`
/// prints: an index may be put together of it later (`x[$X]`).
fn hands_on(steps: &[Step]) -> bool {
    let mut inside = 0;
    steps.iter().any(|step| match step {
        Step::Enter => {
            inside += 1;
            false
        }
        Step::Leave => {
            inside -= 1;
            false
        }
        Step::Run(s) => {
            let given = |w: &String| w.split_once('=').is_some_and(|(n, _)| is_name(n.trim_end_matches('+')));
            let reads = s.words.iter().any(|w| matches!(w.as_str(), "read" | "mapfile" | "readarray"));
            s.words.iter().any(|w| (inside > 0 || given(w)) && command(w)) || s.body.as_ref().is_some_and(|b| (inside > 0 || reads) && command(b))
        }
        Step::For(..) => false,
    })
}

/// `text` has a command as plain text in it, or a part of one: it may end
/// between the `$` and the `(`, or be written as a number (`\\044`).
fn command(text: &str) -> bool {
    let plain = without_fills(text);
    plain.contains(['`', '\u{1}']) || plain.ends_with('$') || plain.match_indices('$').any(|(k, _)| plain[k + 1..].starts_with(['(', '{'])) || plain.match_indices('\\').any(|(k, _)| plain[k + 1..].starts_with(|c: char| c.is_ascii_digit() || matches!(c, 'x' | 'u' | 'U')))
}

/// `word` without what the shell puts into it.
fn without_fills(word: &str) -> String {
    word.split(OPEN).enumerate().map(|(n, w)| if n == 0 { w } else { w.split_once(CLOSE).map_or("", |(_, w)| w) }).collect()
}

/// A word with an index that has a command in it, as plain text: `x[$(c)]`.
/// (What the shell puts in before a `[` is a name too: `$x[ … ]`.)
fn has_index(word: &str) -> bool {
    let plain = word.split(OPEN).enumerate().map(|(n, w)| if n == 0 { w.to_string() } else { format!("x{}", w.split_once(CLOSE).map_or("", |(_, w)| w)) }).collect::<String>();
    // How deep in brackets it is, from one right behind a name on.
    let (mut deep, mut before) = (0, ' ');
    plain.char_indices().any(|(at, c)| {
        match c {
            '[' if deep > 0 || before.is_alphanumeric() || matches!(before, '_' | '$' | '?' | '!' | '@' | '*' | '#' | '-') => deep += 1,
            ']' if deep > 0 => deep -= 1,
            _ => {}
        }
        before = c;
        deep > 0 && (c == '`' || plain[at..].starts_with("$("))
    })
}

/// What stands from a `[` on is an index the shell has nothing to work out
/// for: a number, `@` or `*`, or two numbers.
fn plain_index(c: &[char]) -> bool {
    let inside: String = c[1..].iter().take_while(|c| **c != ']').collect();
    matches!(inside.as_str(), "@" | "*") || (!inside.is_empty() && inside.split(',').all(|n| !n.is_empty() && n.trim_start_matches('-').chars().all(|c| c.is_ascii_digit())))
}

/// A word as the shell would be given it again: its expansions written out.
pub fn written(word: &str) -> String {
    let mut out = String::new();
    let mut rest = word;
    while let Some(at) = rest.find(OPEN) {
        out.push_str(&rest[..at]);
        let inner = &rest[at + OPEN.len_utf8()..];
        let end = close_of(inner);
        let raw = &inner[..end];
        if raw.starts_with('(') {
            out.push('$');
            out.push_str(raw);
        } else {
            out.push_str("${");
            out.push_str(raw);
            out.push('}');
        }
        rest = inner.get(end + CLOSE.len_utf8()..).unwrap_or("");
    }
    out.push_str(rest);
    out
}

/// Where the expansion that begins before `inner` ends (its `CLOSE`).
pub fn close_of(inner: &str) -> usize {
    inner.find(CLOSE).unwrap_or(inner.len())
}

#[derive(Clone, Copy, PartialEq)]
enum End {
    Text,
    /// At `)`, taken.
    Paren,
    /// At `;;` or `esac`, left there.
    Case,
}

struct Doc {
    tag: String,
    quoted: bool,
    dash: bool,
    step: usize,
    /// Its text doesn't run right before its step: its command is a whole block, or has names set in front, which bash sets first.
    apart: bool,
}

struct Shell {
    c: Vec<char>,
    i: usize,
    out: Script,
    docs: Vec<Doc>,
    depth: usize,
    /// How many compound commands it is in.
    within: usize,
    /// The loops it is in: how many compound commands each stands in, and its first step.
    loops: Vec<(usize, usize)>,
    /// What stands before the next command: `&` (`&&`), `|` (`||`), else a blank.
    after: char,
    stand: Stand,
    /// How many numbers its commands' scopes have so far.
    ids: usize,
    /// Nothing ran before it (`parse_first`).
    first: bool,
}

/// Where the next command stands (`Simple::scope`).
#[derive(Clone, Default)]
struct Stand {
    path: Vec<usize>,
    /// How much of it a command after a `;` has.
    level: usize,
    /// What joins the next command to the one before: `&` (`&&`), `|` (`||`), `p` (a pipe), else nothing.
    op: Option<char>,
    /// How the list it is in goes on so far: `&` or `|`.
    chain: Option<char>,
    /// The first step of that list.
    from: usize,
    /// The first step of the command it is at (all of a compound one), and how long its path is.
    this: (usize, usize),
    /// The compound command around it: how long the path was where it opened, and where that stood.
    open: Option<(usize, Box<Stand>)>,
    /// A function's name stands before it.
    body: bool,
    /// A `!` stands before the next command; before the one it is at.
    not: (bool, bool),
    /// The command it is at can't fail: what follows its `&&` runs as surely as itself.
    sure: bool,
    /// The pipe the next command reads, or the one it is at: the steps of what prints, and where its own begin.
    pipe: Option<((usize, usize), usize)>,
}

impl Stand {
    /// `n` steps came in right before the step `at`.
    fn moves(&mut self, at: usize, n: usize) {
        for i in [&mut self.from, &mut self.this.0].into_iter().chain(self.pipe.iter_mut().flat_map(|(a, b)| [&mut a.0, &mut a.1, b])) {
            *i += if *i > at { n } else { 0 };
        }
        if let Some((_, around)) = &mut self.open {
            around.moves(at, n);
        }
    }
}

impl Shell {
    fn at(&self, n: usize) -> Option<char> {
        self.c.get(self.i + n).copied()
    }

    fn is(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(k, ch)| self.at(k) == Some(ch))
    }

    /// Spaces, tabs and continued lines.
    fn blank(&mut self) {
        loop {
            match self.at(0) {
                Some(' ' | '\t' | '\r') => self.i += 1,
                Some('\\') if self.at(1) == Some('\n') => self.i += 2,
                _ => return,
            }
        }
    }

    fn id(&mut self) -> usize {
        self.ids += 1;
        self.ids
    }

    /// What reads a pipe is complete: another command begins, or its list ends.
    fn piped(&mut self) {
        if let Some((from, to)) = self.stand.pipe.take() {
            self.out.pipes.push((from, (to, self.out.steps.len())));
        }
    }

    /// A command begins, or a compound one.
    fn begins(&mut self) {
        if self.stand.op != Some('p') {
            self.piped();
        }
        let id = self.id();
        let st = &mut self.stand;
        match st.op {
            None => {
                (st.chain, st.from) = (None, self.out.steps.len());
                st.path.truncate(st.level);
            }
            Some('&') if st.chain.is_none() && st.sure => st.path.truncate(st.level),
            // (All of `a && b && c` before it ran. Not so after a `||`.)
            Some('&') if st.chain == Some('&') => st.path.truncate(st.level + 1),
            Some('p') => {
                st.path.truncate(st.level + usize::from(st.chain.is_some()));
                st.path.push(id);
            }
            Some(op) => {
                st.path.truncate(st.level);
                st.path.push(id);
                st.chain = Some(op);
            }
        }
        st.this = (self.out.steps.len(), st.path.len());
        (st.not, st.sure) = ((false, st.not.0), false);
    }

    /// `s`, the next step, does what it says for sure: it gives names a value
    /// it doesn't have to run anything for, or goes to a written-out folder
    /// that is there, before anything ran that could take it away.
    fn never_fails(&self, s: &Simple, docs: &[Doc]) -> bool {
        // (At a pipe's end it is the pipe that fails or not: `! x | S=1 && …`, `set -o pipefail`.)
        if self.stand.not.1 || self.stand.op == Some('p') || !(s.writes.is_empty() && s.reads.is_empty() && docs.is_empty() && s.body.is_none()) {
            return false;
        }
        let gives = |s: &Simple| !s.words.is_empty() && s.words.iter().all(|w| w.split_once('=').is_some_and(|(n, v)| is_name(n.trim_end_matches('+')) && !v.contains(['(', '?', '`'])));
        match s.words.as_slice() {
            [cd, to] if cd == "cd" => {
                let written = to.starts_with('/') && !to.contains([OPEN, '*', '?', '[', '{', '~']);
                let first = self.first && self.depth == 0 && self.within == 0 && self.out.functions.is_empty();
                let nothing_ran = self.out.steps.iter().all(|x| matches!(x, Step::Run(x) if gives(x) || matches!(x.words.as_slice(), [cd, to] if cd == "cd" && !to.contains(OPEN))));
                // (`.` in it: the folder can be gone into, too.)
                written && first && nothing_ran && std::path::Path::new(to).join(".").is_dir()
            }
            _ => gives(s),
        }
    }

    /// A compound command (or a subshell) opens.
    fn opens(&mut self) {
        let mut around = std::mem::take(&mut self.stand);
        let (len, body) = (around.path.len(), std::mem::take(&mut around.body));
        self.stand = Stand { path: around.path.clone(), level: len, from: self.out.steps.len(), open: Some((len, Box::new(around))), ..Default::default() };
        // (A function's inside runs when it is called, if it is.)
        if body {
            self.branch();
        }
    }

    /// One of its branches begins: `then`, `else`, `do`, a `case`'s.
    fn branch(&mut self) -> Option<()> {
        let id = self.id();
        let len = self.stand.open.as_ref()?.0;
        let st = &mut self.stand;
        st.path.truncate(len);
        st.path.push(id);
        (st.level, st.op, st.chain, st.from) = (len + 1, None, None, self.out.steps.len());
        Some(())
    }

    fn closes(&mut self) -> Option<()> {
        self.piped();
        let (_, around) = self.stand.open.take()?;
        self.stand = *around;
        self.stand.op = None;
        Some(())
    }

    /// The commands of `sub`, a text read by itself, run where `path` is:
    /// they stand in all of that too, and their numbers are no others'.
    fn stands_in(&mut self, sub: &mut Script, path: &[usize]) {
        let from = self.ids;
        for step in &mut sub.steps {
            if let Step::Run(s) = step {
                (s.at, s.texts) = (vec![], vec![]);
            }
            if let Step::Run(Simple { scope, .. }) | Step::For(_, _, scope) = step {
                scope.iter_mut().for_each(|k| *k += from);
                self.ids = scope.iter().copied().fold(self.ids, usize::max);
                scope.splice(0..0, path.iter().copied());
            }
        }
    }

    /// What `from` begins runs in a shell of its own: a side of a pipe, all of `a && b &`.
    fn apart(&mut self, (from, len): (usize, usize)) {
        let id = self.id();
        for step in &mut self.out.steps[from..] {
            if let Step::Run(Simple { scope, .. }) | Step::For(_, _, scope) = step {
                scope.insert(len.min(scope.len()), id);
            }
        }
    }

    fn comment(&mut self) {
        while self.at(0).is_some_and(|c| c != '\n') {
            self.i += 1;
        }
    }

    /// Blanks, line ends (with the heredocs after them) and comments.
    fn gap(&mut self) -> Option<()> {
        loop {
            self.blank();
            match self.at(0) {
                Some('\n') => {
                    self.i += 1;
                    self.bodies()?;
                }
                Some('#') => self.comment(),
                _ => return Some(()),
            }
        }
    }

    fn list(&mut self, end: End) -> Option<()> {
        loop {
            self.gap()?;
            match self.at(0) {
                None => return (end == End::Text).then_some(()),
                Some(';') if self.at(1) == Some(';') => return (end == End::Case).then_some(()),
                Some(';') => {
                    self.i += 1;
                    self.after = ' ';
                    self.stand.op = None;
                }
                Some('&') if self.at(1) == Some('>') => self.command(end)?,
                Some(c @ ('&' | '|')) => {
                    let twice = self.at(1) == Some(c);
                    self.after = match c {
                        _ if twice => c,
                        _ => ' ',
                    };
                    // (Each side of a pipe may run in a shell of its own.)
                    match c {
                        '|' if !twice => {
                            self.apart(self.stand.this);
                            self.piped();
                            self.stand.pipe = Some(((self.stand.this.0, self.out.steps.len()), self.out.steps.len()));
                        }
                        '&' if !twice => self.apart((self.stand.from, self.stand.level)),
                        _ => {}
                    }
                    self.stand.op = match c {
                        _ if twice => Some(c),
                        '|' => Some('p'),
                        _ => None,
                    };
                    self.i += if twice || (c == '|' && self.at(1) == Some('&')) { 2 } else { 1 };
                }
                Some(')') if end == End::Paren => {
                    self.i += 1;
                    return Some(());
                }
                Some(')') => return None,
                Some('(') if self.at(1) == Some('(') => {
                    self.begins();
                    self.arithmetic()?;
                    self.stand.op = None;
                }
                Some('(') => {
                    self.i += 1;
                    self.begins();
                    self.inside(End::Paren)?;
                    self.redirections()?;
                    self.stand.op = None;
                }
                _ if end == End::Case && self.keyword("esac") => return Some(()),
                _ => self.command(end)?,
            }
        }
    }

    /// A list in a shell of its own, up to its `end`.
    fn inside(&mut self, end: End) -> Option<()> {
        if self.depth > DEPTH {
            return None;
        }
        self.depth += 1;
        let was = std::mem::replace(&mut self.after, ' ');
        let around = self.stand.op;
        self.opens();
        self.out.steps.push(Step::Enter);
        self.list(end)?;
        self.out.steps.push(Step::Leave);
        self.closes()?;
        self.stand.op = around;
        self.after = was;
        self.depth -= 1;
        Some(())
    }

    /// `$( … )` or `<( … )`, up to its `)`. A heredoc's text has to stand in
    /// there with it: what stands behind the `)` the shell runs as commands.
    fn substitution(&mut self) -> Option<()> {
        let waiting = self.docs.len();
        self.inside(End::Paren)?;
        (self.docs.len() == waiting).then_some(())
    }

    /// `text` read as a command of its own (backticks, a heredoc's `$( … )`).
    fn nested(&mut self, text: &str) -> Option<()> {
        let mut sub = parse_at(text, self.depth + 1, false)?;
        self.stands_in(&mut sub, &self.stand.path.clone());
        self.out.steps.push(Step::Enter);
        self.out.takes(sub);
        self.out.steps.push(Step::Leave);
        Some(())
    }

    /// `(( … ))`: numbers, and what it runs to get them.
    fn arithmetic(&mut self) -> Option<()> {
        (self.out.calculates, self.out.more) = (true, true);
        self.i += 2;
        let mut depth = 0;
        let mut sink = String::new();
        loop {
            match self.at(0)? {
                '(' => depth += 1,
                ')' if depth == 0 => {
                    self.i += 1;
                    return (self.at(0) == Some(')')).then(|| self.i += 1);
                }
                ')' => depth -= 1,
                '$' => {
                    self.dollar(&mut sink, true)?;
                    continue;
                }
                '`' | '\n' | '\'' | '"' => return None,
                _ => {}
            }
            self.i += 1;
        }
    }

    /// The bare word `w` stands here, and ends here.
    fn keyword(&self, w: &str) -> bool {
        self.is(w) && self.at(w.chars().count()).is_none_or(|c| c.is_whitespace() || ";&|()<>".contains(c))
    }

    /// One command, or the word that opens or closes a compound one.
    fn command(&mut self, end: End) -> Option<()> {
        for w in ["if", "then", "elif", "else", "do", "while", "until", "{", "!", "time"] {
            if self.keyword(w) {
                self.i += w.len();
                match w {
                    "if" | "while" | "until" | "{" => {
                        self.begins();
                        self.opens();
                    }
                    "then" | "elif" | "else" | "do" => self.branch()?,
                    "!" => self.stand.not.0 = !self.stand.not.0,
                    _ => {}
                }
                if matches!(w, "while" | "until") {
                    self.loops.push((self.within, self.out.steps.len()));
                }
                self.within += usize::from(matches!(w, "if" | "while" | "until" | "{"));
                return Some(());
            }
        }
        for w in ["fi", "done", "}"] {
            if self.keyword(w) {
                self.i += w.len();
                self.within = self.within.checked_sub(1)?;
                self.closes()?;
                if let Some((_, from)) = self.loops.pop_if(|l| l.0 == self.within) {
                    self.out.loops.push((from, self.out.steps.len()));
                }
                return self.redirections();
            }
        }
        if self.keyword("esac") {
            // (The one its `case` waits for is taken there.)
            return None;
        }
        if self.keyword("for") {
            return self.for_loop();
        }
        if self.keyword("case") {
            return self.case();
        }
        if self.keyword("[[") {
            self.begins();
            self.condition()?;
            self.stand.op = None;
            return Some(());
        }
        if self.keyword("select") || self.keyword("coproc") || self.keyword("repeat") || self.keyword("foreach") {
            return None;
        }
        if self.keyword("function") {
            self.i += 8;
            self.blank();
            let name = self.word()?;
            self.function(&name)?;
            self.blank();
            if self.is("()") {
                self.i += 2;
            }
            return Some(());
        }
        self.begins();
        let mut s = Simple::default();
        let mut docs = vec![];
        let from = self.i;
        loop {
            self.blank();
            match self.at(0) {
                None | Some('\n' | ';' | '|' | ')') => break,
                Some('&') if self.at(1) != Some('>') => break,
                Some('(') => {
                    // `name()`: a function; anything else there (a glob's qualifier) isn't read.
                    let [name] = s.words.as_slice() else { return None };
                    if self.at(1) != Some(')') || !s.writes.is_empty() {
                        return None;
                    }
                    let name = name.clone();
                    self.i += 2;
                    return self.function(&name);
                }
                Some('#') => self.comment(),
                _ => {
                    if !self.redirection(&mut s, &mut docs)? {
                        let at = self.i;
                        let w = self.word()?;
                        s.words.push(w);
                        s.at.push((at, self.i));
                    }
                }
            }
        }
        if self.i == from {
            return None;
        }
        let _ = end;
        // (zsh: `f() D=x`, a function whose body is one plain command.)
        if self.stand.body {
            return None;
        }
        self.push(s, docs);
        Some(())
    }

    fn push(&mut self, mut s: Simple, docs: Vec<Doc>) {
        s.maybe = self.within > 0 || self.after == '|';
        s.chained = self.after == '&';
        // The line's end ends its chain; `&&` and `||` begin it again.
        self.after = ' ';
        // (`$?`, `$!`, `$$`: numbers.)
        let plain = |w: &String| written(w).trim_start_matches(['-', '+', '%', '$', '{']).trim_end_matches('}').chars().all(|c| c.is_ascii_digit() || "?!$".contains(c) || w.starts_with('-')) && (!w.contains(OPEN) || matches!(written(w).as_str(), "${?}" | "${!}" | "${$}"));
        self.out.calculates |= s.words.iter().position(|w| COUNTS.contains(&w.as_str())).is_some_and(|p| !s.words[p + 1..].iter().all(plain));
        self.out.calculates |= s.words.iter().any(|w| CALCULATES.contains(&w.as_str()) || w.split_once('=').is_some_and(|(n, _)| NUMBERS.contains(&n)));
        s.scope = self.stand.path.clone();
        self.stand.sure = self.never_fails(&s, &docs);
        self.stand.op = None;
        let step = self.out.steps.len();
        let apart = s.words.first().is_none_or(|w| w.split_once('=').is_some_and(|(n, _)| is_name(n.trim_end_matches('+'))));
        self.docs.extend(docs.into_iter().map(|d| Doc { step, apart, ..d }));
        self.out.steps.push(Step::Run(s));
    }

    fn function(&mut self, name: &str) -> Option<()> {
        (is_name(name) || name.chars().all(|c| c.is_alphanumeric() || "_-.:".contains(c))).then(|| {
            self.out.functions.push(name.to_string());
            self.stand.body = true;
        })
    }

    /// What follows `)`, `done`, `fi` or `}` on its line: redirections only.
    fn redirections(&mut self) -> Option<()> {
        let (mut s, mut docs) = (Simple::default(), vec![]);
        loop {
            self.blank();
            match self.at(0) {
                None | Some('\n' | ';' | '|' | ')') => break,
                Some('&') if self.at(1) != Some('>') => break,
                Some('#') => self.comment(),
                _ => {
                    if !self.redirection(&mut s, &mut docs)? {
                        return None;
                    }
                }
            }
        }
        if !(s.writes.is_empty() && s.reads.is_empty() && docs.is_empty() && s.body.is_none()) {
            self.push(s, docs);
        }
        Some(())
    }

    /// A redirection here, taken: whether there was one.
    fn redirection(&mut self, s: &mut Simple, docs: &mut Vec<Doc>) -> Option<bool> {
        let mut n = 0;
        while self.at(n).is_some_and(|c| c.is_ascii_digit()) {
            n += 1;
        }
        let both = n == 0 && self.at(0) == Some('&') && self.at(1) == Some('>');
        if both {
            n = 1;
        }
        match self.at(n) {
            Some('>') => {
                // `>( … )`: a command, its output's end: a word.
                if !both && n == 0 && self.at(1) == Some('(') {
                    return Some(false);
                }
                self.i += n + 1;
                match self.at(0) {
                    Some('>') => {
                        s.adds = true;
                        self.i += 1;
                    }
                    Some('|') => self.i += 1,
                    Some('&') => {
                        self.i += 1;
                        // `2>&1`, `>&-`: another of its own outputs.
                        if self.at(0).is_some_and(|c| c.is_ascii_digit() || c == '-') {
                            self.i += 1;
                            return Some(true);
                        }
                        // (Else a file, or a number it works out.)
                        self.out.calculates = true;
                    }
                    _ => {}
                }
                self.blank();
                let w = self.word()?;
                if w.is_empty() || w == "!" {
                    return None;
                }
                s.writes.push(w);
                Some(true)
            }
            Some('<') => {
                if n == 0 && self.at(1) == Some('(') {
                    return Some(false);
                }
                self.i += n + 1;
                match (self.at(0), self.at(1)) {
                    (Some('<'), Some('<')) => {
                        self.i += 2;
                        self.blank();
                        s.body = Some(written(&self.word()?));
                    }
                    (Some('<'), _) => {
                        self.i += 1;
                        let dash = self.at(0) == Some('-');
                        if dash {
                            self.i += 1;
                        }
                        self.blank();
                        let (tag, quoted) = self.tag()?;
                        docs.push(Doc { tag, quoted, dash, step: 0, apart: false });
                    }
                    (Some('&'), Some(c)) if c.is_ascii_digit() || c == '-' => self.i += 2,
                    (Some('&' | '>'), _) => return None,
                    _ => {
                        self.blank();
                        let w = self.word()?;
                        s.reads.push(w);
                    }
                }
                Some(true)
            }
            _ => Some(false),
        }
    }

    /// A heredoc's end word, and whether it is quoted (its text is left as it is).
    fn tag(&mut self) -> Option<(String, bool)> {
        let (mut tag, mut quoted) = (String::new(), false);
        while let Some(c) = self.at(0) {
            match c {
                '\'' | '"' => {
                    quoted = true;
                    self.i += 1;
                    while self.at(0)? != c {
                        tag.push(self.at(0)?);
                        self.i += 1;
                    }
                    self.i += 1;
                }
                '\\' => {
                    quoted = true;
                    tag.push(self.at(1)?);
                    self.i += 2;
                }
                c if c.is_alphanumeric() || "_-.!".contains(c) => {
                    tag.push(c);
                    self.i += 1;
                }
                _ => break,
            }
        }
        (!tag.is_empty()).then_some((tag, quoted))
    }

    /// The heredocs of the line that just ended, in order.
    fn bodies(&mut self) -> Option<()> {
        let mut docs = std::collections::VecDeque::from(std::mem::take(&mut self.docs));
        while let Some(mut d) = docs.pop_front() {
            let (mut body, start) = (vec![], self.i);
            let mut stop = start;
            loop {
                if self.i >= self.c.len() {
                    return None;
                }
                let end = self.c[self.i..].iter().position(|c| *c == '\n').map_or(self.c.len(), |n| self.i + n);
                let line: String = self.c[self.i..end].iter().collect();
                self.i = (end + 1).min(self.c.len());
                let line = if d.dash { line.trim_start_matches('\t').to_string() } else { line };
                if line == d.tag {
                    // (The last line may have no end: the list goes on at its end.)
                    break;
                }
                body.push(line);
                stop = self.i;
            }
            let body = body.join("\n");
            self.out.index |= has_index(&body);
            if !d.quoted {
                let mut sub = Shell { c: body.chars().collect(), i: 0, out: Script::default(), docs: vec![], depth: self.depth + 1, within: 0, loops: vec![], after: ' ', stand: Stand::default(), ids: 0, first: false };
                let mut sink = String::new();
                while let Some(c) = sub.at(0) {
                    match c {
                        '\\' => sub.i += 2,
                        '$' => sub.dollar(&mut sink, true)?,
                        '`' => sub.backticks(&mut sink)?,
                        _ => sub.i += 1,
                    }
                }
                match d.dash {
                    false => self.out.fills.extend(sub.out.fills.drain(..).map(|(a, b)| (a + start, b + start))),
                    // (Its tabs are gone: where they stand isn't known, so all of it is.)
                    true => self.out.fills.extend((!sub.out.fills.is_empty()).then_some((start, stop))),
                }
                // It runs right before its command, where that stands: in its subshell, and before all that is behind it on the line.
                let (at, n) = (d.step, sub.out.steps.len());
                if d.apart && n > 0 {
                    return None;
                }
                let path = if let Some(Step::Run(s)) = self.out.steps.get(at) { s.scope.clone() } else { vec![] };
                self.stands_in(&mut sub.out, &path);
                self.out.takes_before(at, sub.out);
                self.stand.moves(at, n);
                self.loops.iter_mut().filter(|l| l.1 > at).for_each(|l| l.1 += n);
                docs.iter_mut().filter(|x| x.step >= at).for_each(|x| x.step += n);
                d.step += n;
            }
            if let Some(Step::Run(s)) = self.out.steps.get_mut(d.step) {
                s.texts.push((start, stop, !d.quoted));
                s.body = Some(match s.body.take() {
                    Some(b) => format!("{b}\n{body}"),
                    None => body,
                });
            }
        }
        Some(())
    }

    fn for_loop(&mut self) -> Option<()> {
        self.begins();
        self.i += 3;
        self.blank();
        let name = self.word()?;
        if !is_name(&name) {
            return None;
        }
        self.gap()?;
        let mut words = vec![];
        if self.keyword("in") {
            self.i += 2;
            loop {
                self.blank();
                match self.at(0) {
                    None => return None,
                    Some('\n' | ';') => break,
                    Some('&' | '|' | '(' | ')') => return None,
                    _ => words.push(self.word()?),
                }
            }
        } else {
            // Over the script's own arguments: not known.
            words.push(format!("{OPEN}@{CLOSE}"));
        }
        self.loops.push((self.within, self.out.steps.len()));
        self.within += 1;
        let scope = self.stand.path.clone();
        self.opens();
        self.out.steps.push(Step::For(name, words, scope));
        Some(())
    }

    fn case(&mut self) -> Option<()> {
        self.out.more = true;
        self.begins();
        self.i += 4;
        self.blank();
        let subject = self.word()?;
        // (What it looks at may run a command; that is kept with it.)
        let _ = subject;
        self.gap()?;
        if !self.keyword("in") {
            return None;
        }
        self.i += 2;
        self.within += 1;
        self.opens();
        loop {
            self.gap()?;
            if self.keyword("esac") {
                self.i += 4;
                self.within -= 1;
                self.closes()?;
                return self.redirections();
            }
            if self.at(0) == Some('(') {
                self.i += 1;
            }
            // The pattern, up to its `)`.
            let mut sink = String::new();
            loop {
                match self.at(0)? {
                    ')' => break,
                    '\n' | ';' | '&' | '<' | '>' | '(' => return None,
                    '|' | ' ' | '\t' => self.i += 1,
                    _ => self.piece(&mut sink)?,
                }
            }
            self.i += 1;
            self.branch()?;
            self.list(End::Case)?;
            if self.is(";;") {
                self.i += 2;
                if self.at(0) == Some('&') {
                    return None;
                }
            }
        }
    }

    /// `[[ … ]]`: a test; what it runs (`$( … )`) is kept.
    fn condition(&mut self) -> Option<()> {
        (self.out.calculates, self.out.more) = (true, true);
        self.i += 2;
        let mut sink = String::new();
        loop {
            match self.at(0)? {
                c if c.is_whitespace() => {
                    self.i += 1;
                    if self.is("]]") {
                        self.i += 2;
                        self.out.index |= has_index(&sink);
                        return Some(());
                    }
                }
                '<' | '>' if self.at(1) == Some('(') => {
                    let at = self.i;
                    self.i += 2;
                    self.substitution()?;
                    self.out.fills.push((at, self.i));
                }
                '\'' | '"' | '$' | '`' | '\\' => self.piece(&mut sink)?,
                c => {
                    sink.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// One word, up to the blank or operator after it.
    fn word(&mut self) -> Option<String> {
        let mut w = String::new();
        let from = self.i;
        loop {
            match self.at(0) {
                Some('<' | '>') if self.at(1) == Some('(') => {
                    let at = self.i;
                    self.i += 2;
                    self.substitution()?;
                    self.out.fills.push((at, self.i));
                    w.push(OPEN);
                    w.push_str("(…)");
                    w.push(CLOSE);
                }
                None => break,
                Some(c) if c.is_whitespace() || ";&|<>)".contains(c) => break,
                // `A=(x y)`: a list of words.
                Some('(') if w.ends_with('=') && is_name(w.trim_end_matches('=').trim_end_matches('+')) => {
                    self.out.calculates = true;
                    self.i += 1;
                    loop {
                        self.gap()?;
                        match self.at(0)? {
                            ')' => break,
                            '(' | ';' | '&' | '|' | '<' | '>' => return None,
                            _ => {
                                self.word()?;
                            }
                        }
                    }
                    self.i += 1;
                    w.push(OPEN);
                    w.push_str("(…)");
                    w.push(CLOSE);
                }
                Some('(') => break,
                _ => self.piece(&mut w)?,
            }
        }
        self.out.index |= has_index(&w);
        // `a[ … ]=1`: one of a list, by an index.
        if let Some(open) = w.find('[').filter(|k| is_name(&w[..*k]) && (w.contains("]=") || w.contains("]+="))) {
            self.works_out(plain_index(&w[open..].chars().collect::<Vec<_>>()));
        }
        (self.i > from).then_some(w)
    }

    /// An index or an offset: unless it is `plain`, the shell calculates it,
    /// and runs what stands in one there.
    fn works_out(&mut self, plain: bool) {
        self.out.calculates |= !plain;
        self.out.more |= !plain;
    }

    /// The next bit of a word, into `w`: a quoted part, an expansion, a letter.
    fn piece(&mut self, w: &mut String) -> Option<()> {
        match self.at(0)? {
            '\\' => {
                match self.at(1) {
                    Some('\n') => {}
                    Some(c) => w.push(c),
                    None => return None,
                }
                self.i += 2;
            }
            '\'' => {
                self.i += 1;
                while self.at(0)? != '\'' {
                    w.push(self.at(0)?);
                    self.i += 1;
                }
                self.i += 1;
            }
            '"' => self.quoted(w)?,
            '$' => self.dollar(w, false)?,
            '`' => self.backticks(w)?,
            c => {
                w.push(c);
                self.i += 1;
            }
        }
        Some(())
    }

    /// `" … "`.
    fn quoted(&mut self, w: &mut String) -> Option<()> {
        self.i += 1;
        loop {
            match self.at(0)? {
                '"' => {
                    self.i += 1;
                    return Some(());
                }
                '\\' => {
                    match self.at(1)? {
                        '\n' => {}
                        c if "$`\"\\".contains(c) => w.push(c),
                        c => {
                            w.push('\\');
                            w.push(c);
                        }
                    }
                    self.i += 2;
                }
                '$' => self.dollar(w, true)?,
                '`' => self.backticks(w)?,
                c => {
                    w.push(c);
                    self.i += 1;
                }
            }
        }
    }

    /// What `$` brings in. `in_quotes`: a `'` after it is only a letter.
    fn dollar(&mut self, w: &mut String, in_quotes: bool) -> Option<()> {
        let from = self.i + 1;
        match self.at(1) {
            Some('(') if self.at(2) == Some('(') => {
                self.i += 1;
                self.arithmetic()?;
            }
            Some('(') => {
                self.i += 2;
                self.substitution()?;
            }
            Some('{') => {
                self.i += 2;
                let raw = self.i;
                let mut sink = String::new();
                loop {
                    match self.at(0)? {
                        '}' => break,
                        '\'' if !in_quotes => self.piece(&mut sink)?,
                        '"' => self.quoted(&mut sink)?,
                        '$' => self.dollar(&mut sink, in_quotes)?,
                        '`' => self.backticks(&mut sink)?,
                        '\\' => {
                            sink.extend(self.at(1));
                            self.i += 2;
                        }
                        '{' => return None,
                        // (`${x:-<( … )}`: a command, in bash.)
                        '<' | '>' | '=' if self.at(1) == Some('(') => return None,
                        c => {
                            sink.push(c);
                            self.i += 1;
                        }
                    }
                }
                self.out.index |= has_index(&sink) || command(&sink);
                let raw: String = self.c[raw..self.i].iter().collect();
                // zsh's `${(e)x}` runs what is in x, `${(%)x}` may; `${(P)x:=y}` sets the one x names.
                let (flags, named) = raw.strip_prefix('(').and_then(|r| r.split_once(')')).unwrap_or(("", raw.trim_start_matches(['#', '+', '=', '~', '^', '!'])));
                let name: String = named.chars().take_while(|c| c.is_ascii_alphanumeric() || *c == '_').collect();
                if flags.contains(['e', '%']) || (named.contains('=') && (flags.contains('P') || raw.starts_with('!') || TURNS.contains(&name.as_str()))) {
                    return None;
                }
                // (`${(l:3:)x}`: how wide, a number too.)
                self.works_out(!flags.contains(|c: char| !(c.is_ascii_alphabetic() || c == '@')));
                // zsh's `${x::=y}` sets x, wherever it stands.
                if raw.contains("::=") {
                    return None;
                }
                self.out.calculates |= raw.contains('[') || raw.match_indices(':').any(|(at, _)| !raw[at + 1..].starts_with(['-', '+', '=', '?']));
                let c: Vec<char> = raw.chars().collect();
                let offset = |k: usize| c[k + 1..].iter().all(|c| c.is_ascii_digit() || " :-".contains(*c)) || matches!(c.get(k + 1), Some('-' | '+' | '=' | '?'));
                self.works_out(c.iter().enumerate().all(|(k, x)| match x {
                    '[' => plain_index(&c[k..]),
                    ':' => offset(k),
                    _ => true,
                }));
                self.i += 1;
                self.out.fills.push((from - 1, self.i));
                w.push(OPEN);
                w.extend(raw.chars().filter(|c| *c != OPEN && *c != CLOSE));
                w.push(CLOSE);
                return Some(());
            }
            Some('\'') if !in_quotes => {
                self.i += 2;
                loop {
                    match self.at(0)? {
                        '\'' => break,
                        '\\' => {
                            match self.at(1)? {
                                'n' => w.push('\n'),
                                't' => w.push('\t'),
                                'r' => w.push('\r'),
                                c if "\\'\"".contains(c) => w.push(c),
                                _ => return None,
                            }
                            self.i += 2;
                        }
                        c => {
                            w.push(c);
                            self.i += 1;
                        }
                    }
                }
                self.i += 1;
                return Some(());
            }
            Some('"') if !in_quotes => {
                self.i += 1;
                return self.quoted(w);
            }
            Some(c) if c.is_ascii_alphabetic() || c == '_' => {
                self.i += 1;
                while self.at(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.i += 1;
                }
            }
            // (`$#x`, zsh's `$+x`: of that name.)
            Some('#' | '+') if self.at(2).is_some_and(|c| c.is_ascii_alphabetic() || c == '_') => {
                self.i += 2;
                while self.at(0).is_some_and(|c| c.is_ascii_alphanumeric() || c == '_') {
                    self.i += 1;
                }
            }
            Some(c) if c.is_ascii_digit() || "@*#?!$-".contains(c) => self.i += 2,
            next => {
                self.works_out(next != Some('['));
                w.push('$');
                self.i += 1;
                return Some(());
            }
        }
        // `$x[ … ]`: one of a list, or a letter, in zsh.
        if self.at(0) == Some('[') {
            self.works_out(plain_index(&self.c[self.i..]));
        }
        let raw: String = self.c[from..self.i].iter().collect();
        self.out.fills.push((from - 1, self.i));
        w.push(OPEN);
        w.push_str(&raw);
        w.push(CLOSE);
        Some(())
    }

    fn backticks(&mut self, w: &mut String) -> Option<()> {
        let from = self.i;
        self.i += 1;
        let mut inner = String::new();
        loop {
            match self.at(0)? {
                '`' => break,
                '\\' => {
                    let c = self.at(1)?;
                    if !"`\\$".contains(c) {
                        inner.push('\\');
                    }
                    inner.push(c);
                    self.i += 2;
                }
                c => {
                    inner.push(c);
                    self.i += 1;
                }
            }
        }
        self.i += 1;
        self.out.fills.push((from, self.i));
        self.nested(&inner)?;
        w.push(OPEN);
        w.push_str(&format!("({inner})"));
        w.push(CLOSE);
        Some(())
    }
}

/// A variable's name.
pub fn is_name(s: &str) -> bool {
    s.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The words of each simple command in `c`, its expansions written out.
    fn runs(c: &str) -> Vec<Vec<String>> {
        let s = parse(c).unwrap_or_else(|| panic!("not read: {c}"));
        s.steps.iter().filter_map(|s| if let Step::Run(s) = s { Some(s.words.iter().map(|w| written(w)).collect()) } else { None }).collect()
    }

    fn first_words(c: &str) -> Vec<String> {
        runs(c).into_iter().map(|w| w.into_iter().next().unwrap_or_default()).collect()
    }

    /// What a command stands in that may not run is certain for what stands in all of it, and for nothing behind it.
    #[test]
    fn what_may_not_run_is_told_from_what_did() {
        // Whether what `a` did is certain where `z` is.
        let sure = |c: &str| {
            let steps = parse(c).unwrap().steps;
            let of = |w: &str| steps.iter().find_map(|s| if let Step::Run(s) = s { s.words.first().is_some_and(|x| x == w).then(|| s.scope.clone()) } else { None }).unwrap();
            of("z").starts_with(&of("a"))
        };
        for c in [
            "a; z", "a && z", "x && a && z", "x && a && y && z", "x && a && y | z", "x && a && y | y && z", "a\nz", "a && x\nz", "a && x | y; z", "a && z &", "x && { a; z; }", "x && { a && y; } && z", "{ a; }; z", "(a; z)", "x && (a && z)",
            "if a; then z; fi", "if x; then a; z; fi", "if x; then a && z; fi", "if x; then a; if y; then z; fi; fi", "while a; do z; done", "for i in 1 2; do a; z; done", "case x in x) a; z;; esac", "f() { a; z; }", "a; f() { z; }", "[[ x ]]; a; z", "x && a $(y) && z",
            "x && a \\\n&& z", "x &&\na && z", "! a; z", "time a; z",
            "S=1 && a; z", "S=1 && T=$S && a && y; z", "S=1 T=2 && a\nz", "S=1 && x | y; T=1 && a; z", "S=1 && { a; }; z",
            "x && a && echo `z | y`", "x && a && cat <<E\n$(z | y)\nE", "cat <<E; x && {\n$(y; y)\nE\na; z; } | y",
        ] {
            assert!(sure(c), "{c}");
        }
        for c in [
            "x && a; z", "x || a; z", "x || a && z", "x && a || z", "x && a\nz", "x &&\na\nz", "a | x; z", "x | a; z", "x | a && z", "a & z", "a && x & z", "x; a && y & z", "x && { a; }; z", "x && (a); z", "if x; then a; fi; z", "if x; then a; else z; fi",
            "if x; then y; elif a; then y; else z; fi", "while x; do a; done; z", "for i in 1 2; do a; done; z", "case x in x) a;; y) z;; esac", "case x in x) a;; esac; z", "f() { a; }; z", "function f { a; }; z", "f() { a; }; g() { z; }", "[[ x ]] && a; z", "(( 1 )) && a; z",
            // Only a plain value is given for sure, and only what stands right behind it is as sure.
            "S=$(x) && a; z", "S=`x` && a; z", "S=${X:?} && a; z", "S=$((1/0)) && a; z", "S=1 >x && a; z", "! S=1 && a; z", "! x | S=1 && a; z", "x | S=1 && a; z", "S=1 x && a; z", "x && S=1 && a; z", "S=1 && x && a; z", "S=1 || a; z", "S=1 && x || a; z", "S=1 && a & z",
            "{ S=1; x; } && a; z", "if S=1; then [[ x ]]; fi && a; z", "S=1; [[ x ]] && a; z", "S=1 && [[ x ]] && a; z", "S=1 && (( x )) && a; z", "cd / && a; z", "case x in x) S=1;; esac && a; z",
            // A text read by itself has numbers of its own.
            "x && a; echo `z | y`", "x && a; cat <<E\n$(z | y)\nE", "x && a; cat <<E\n`z & y`\nE", "echo `x && a`; z", "cat <<E; x; { a; } & z\n$(y; y)\nE", "cat <<E; {\n$(y; y)\nE\na; } | y; z",
            "{ x && a; }; z", "{ a; } | x; z", "{ a; y; } | x; z", "if x; then a; fi | y; z", "for i in 1; do a; done | y | z", "x && a; [[ y ]] && z", "x && a; (( 1 )) && z", "x && a; [[ y ]] | z", "{ a; } & z",
        ] {
            assert!(!sure(c), "{c}");
        }
    }

    #[test]
    fn every_command_is_found() {
        assert_eq!(runs("ls -la 'a b' \"c d\" e\\ f"), [["ls", "-la", "a b", "c d", "e f"]]);
        assert_eq!(first_words("a && b || c; d | e & f\ng |& h"), ["a", "b", "c", "d", "e", "f", "g", "h"]);
        // Wherever it stands.
        assert_eq!(first_words("(a; b) > x; { c; }; if d; then e; elif f; then g; else h; fi"), ["a", "b", "", "c", "d", "e", "f", "g", "h"]);
        assert_eq!(first_words("while a; do b; done < x; until ! c; do d; done"), ["a", "b", "", "c", "d"]);
        assert_eq!(first_words("for f in 1 2; do a $f; done | sort"), ["a", "sort"]);
        assert_eq!(first_words("case $(a) in x|y) b;; *) c; d;; esac; e"), ["a", "b", "c", "d", "e"]);
        assert_eq!(first_words("f() { a; }; function g { b; }; f; g"), ["a", "b", "f", "g"]);
        // In a word.
        assert_eq!(first_words("[[ -f <(a) && b < c ]]; [[ -n >(d) ]]"), ["a", "d"]);
        assert_eq!(first_words("echo $(a $(b)) `c` \"$(d)\" ${X:-$(e)} <(g) > >(h)"), ["b", "a", "c", "d", "e", "g", "h", "echo"]);
        assert_eq!(first_words("[[ -n $(a) && \"$(b)\" =~ ^x(y|z)$ ]] && c"), ["a", "b", "c"]);
        assert_eq!(first_words("x=($(a) b); ids=(${(f)\"$(c | d)\"}); e \"${ids[@]}\""), ["a", "x=${(…)}", "c", "d", "ids=${(…)}", "e"].map(|w| w.replace("${(…)}", "$(…)")));
        // However it is written.
        for c in ["'rm' x", "\"rm\" x", "r\\m x", "r''m x", "$'rm' x", "\\rm x"] {
            assert_eq!(runs(c), [["rm", "x"]], "{c}");
        }
        assert_eq!(runs("a \\\n  b # no c\nd"), [vec!["a", "b"], vec!["d"]]);
        assert_eq!(runs("a b#c '#d'"), [["a", "b#c", "#d"]]);
        assert_eq!(first_words("x=$(( $(a) + 1 )); b"), ["a", "x=$(( $(a) + 1 ))", "b"]);
        // A function keeps its name.
        assert_eq!(parse("mk() { a; }; mk").unwrap().functions, ["mk"]);
    }

    #[test]
    fn what_goes_in_and_out_of_it() {
        let one = |c: &str| match parse(c).unwrap().steps.into_iter().rfind(|s| matches!(s, Step::Run(_))) {
            Some(Step::Run(s)) => s,
            _ => panic!("{c}"),
        };
        let s = one("a 2>&1 >x 2>>y &>z </in >&-");
        assert_eq!((s.writes, s.reads), (vec!["x".to_string(), "y".into(), "z".into()], vec!["/in".to_string()]));
        let s = one("python3 - x <<'E'\nprint(\"$(no)\")\n\tE\nE");
        assert_eq!((s.words.len(), s.body.as_deref()), (3, Some("print(\"$(no)\")\n\tE")));
        assert_eq!(one("sh <<< 'a b'").body.as_deref(), Some("a b"));
        // One the shell still expands runs what is in it, right before its command, wherever that stands.
        assert_eq!(first_words("cat <<E\n$(a) \\$(no) `b`\nE\nc"), ["a", "b", "cat", "c"]);
        assert_eq!(first_words("x; ( y; cat <<E; z ) | v <<F; w\n$(a)\nE\n$(b)\nF\nc"), ["x", "y", "a", "cat", "z", "b", "v", "w", "c"]);
        assert_eq!(first_words("a <<X <<Y; d\n$(b)\nX\n$(c)\nY"), ["b", "c", "a", "d"]);
        assert_eq!(parse("x; for i in 1 2; do cat <<E; y; done; z\n$(a)\nE").unwrap().loops.iter().map(|l| l.1 - l.0).collect::<Vec<_>>(), [parse("for i in 1 2; do echo $(a); y; done").unwrap().steps.len()]);
        assert_eq!(first_words("cat <<-E | b && c\n\tx\n\tE\nd"), ["cat", "b", "c", "d"]);
        // One of a whole block, or with a name set in front, runs somewhere else: only plain text is read.
        for of in ["{ a; } <<E", "( a ) <<E", "while a; do b; done <<E", "if a; then b; fi <<E", "D=1 cat <<E"] {
            assert!(parse(&format!("{of}\n$(c)\nE")).is_none() && parse(&format!("{of}\nc $D\nE")).is_some() && parse(&format!("{of}\n$(c)\nE").replace("<<E", "<<'E'")).is_some(), "{of}");
        }
        // Begun in a `$( … )`, its text has to end in there: behind the `)` it is no text but commands.
        assert!(parse("X=$(cat <<'E')\nrm -r x\nE").is_none() && parse("diff <(cat <<'E') y\nrm -r x\nE").is_none());
        assert_eq!(first_words("echo $(cat <<'E'\nrm -r x\nE\n)\nb"), ["cat", "echo", "b"]);
        // Two on a line, in order.
        let p = parse("a <<X; b <<'Y'\n1\nX\n2\nY").unwrap();
        let bodies: Vec<_> = p.steps.iter().map(|s| if let Step::Run(s) = s { s.body.clone().unwrap() } else { panic!() }).collect();
        assert_eq!(bodies, ["1", "2"]);
    }

    /// What may not run, or not in the folder the line before left.
    #[test]
    fn each_loop_has_its_steps() {
        let loops = |c: &str| parse(c).unwrap().loops;
        assert_eq!(loops("ls; for a in 1 2; do ls; date; done; ls"), [(1, 4)]);
        assert_eq!(loops("while read a; do ls; done; until ls; do date; done"), [(0, 2), (2, 4)]);
        assert_eq!(loops("for a in 1; do if ls; then ls; fi; date; done"), [(0, 4)]);
        // The inner one first; a condition is no loop.
        assert_eq!(loops("for a in 1; do if ls; then for b in 2; do ls; done; fi; done"), [(2, 4), (0, 4)]);
        assert_eq!(loops("if ls; then date; fi; { ls; }; f() { ls; }"), []);
        // In what a text runs: after the steps before it.
        assert_eq!(loops("ls\ncat <<E\n$(for a in 1; do ls; done)\nE\nls").len(), 1);
        let s = parse("ls\necho `for a in 1; do date; done`").unwrap();
        assert!(matches!(&s.steps[s.loops[0].0], Step::For(a, ..) if a == "a") && s.loops[0].1 == s.loops[0].0 + 2, "{s:?}");
    }

    #[test]
    fn what_may_not_run_says_so() {
        let flags = |c: &str| parse(c).unwrap().steps.iter().filter_map(|s| if let Step::Run(s) = s { Some((s.maybe, s.chained)) } else { None }).collect::<Vec<_>>();
        assert_eq!(flags("a; b && c\nd"), [(false, false), (false, false), (false, true), (false, false)]);
        assert_eq!(flags("a || b; c"), [(false, false), (true, false), (false, false)]);
        assert_eq!(flags("if a; then b; fi; c"), [(true, false), (true, false), (false, false)]);
        assert_eq!(flags("for x in 1; do a; done; b"), [(true, false), (false, false)]);
        assert_eq!(flags("f() { a; }; case x in y) b;; esac; c"), [(true, false), (true, false), (false, false)]);
    }

    /// What a word holds as plain text runs once it is calculated: only one of the two is read.
    #[test]
    fn an_index_that_is_calculated_isnt_read() {
        let index = ["X='x[$(rm a)]'", "X=\"x[1+\\$(rm a)]\"", "X='x[y[1]+`rm a`]'", "cat <<'E'\nx[$(rm a)]\nE"];
        let calculates = ["echo $((X))", "((X++))", "echo $[X]", "echo \"${Y[X]}\"", "echo \"${Y:X}\"", "[[ X -eq 1 ]]", "[ \"$X\" ]", "read X", "unset \"$X\"", "printf '%d' \"$X\""];
        for i in index {
            assert!(parse(i).is_some() && parse(&format!("{i}\necho \"${{X:-a}}\"")).is_some(), "{i}");
            for c in calculates {
                assert!(parse(c).is_some(), "{c}");
                assert!(parse(&format!("{i}\n{c}")).is_none(), "{i}, {c}");
            }
        }
        assert!(parse("[[ 'x[$(rm a)]' -eq 1 ]]").is_none() && parse("echo \"$(read 'x[$(rm a)]')\"").is_none() && parse("echo `read 'x[$(rm a)]'`").is_none());
        // An index put together of two: the command as plain text in a name, or printed for one.
        for i in ["X='$(rm a)'", "X='`rm a`]'", "X=$(echo '$(rm a)')", "X=$(cat <<'E'\n$(rm a)\nE\n)", "read X <<'E'\n$(rm a)\nE"] {
            for c in ["echo $((a[$X]))", "((a[$X]++))", "echo $[a[$X]]", "[[ \"a[$X]\" -eq 1 ]]", "read \"a[$X]\"", "set -A \"a[$X]\" 1", "print -v \"a[$X]\" 1", "getopts x \"a[$X]\"", "OPTIND=\"a[$X]\"", "A=([$X]=1)"] {
                assert!(parse(&format!("{i}; {c}")).is_none() || i.contains("<<"), "{i}, {c}");
                assert!(parse(&format!("{i}\n{c}")).is_none(), "{i}, {c}");
            }
            assert!(i.starts_with("read") || parse(&format!("{i}\necho \"$X\" | wc -l")).is_some(), "{i}");
        }
        // Brackets that are no index, or one the shell fills in itself.
        for c in ["echo 'a [$(b)]' $((1))", "[[ $a == [ab]* ]] && echo '$(b)'", "echo 'x[1] $(b)'; [ -f a ]", "git commit -m 'as `a` does'; [ -f a ]", "X=$(date); [ \"$X\" ]"] {
            assert!(parse(c).is_some(), "{c}");
        }
        assert_eq!(runs("echo \"${X[$(a)]}\""), [vec!["a".to_string()], vec!["echo".into(), "${X[$(a)]}".into()]]);
    }

    /// However an index, an offset or a number is written that the shell works out.
    #[test]
    fn whatever_the_shell_works_out_is_no_plain_text() {
        for of in ["$@[I]", "$*[I]", "$?[I]", "$-[I]", "$0[I]", "$PWD[I]", "$Y[I]", "$Y[1,I]", "$#Y[I]", "$+Y[I]", "${Y[I]}", "${Y:I}", "${Y:1:I}", "${a[I]:-b}", "${#Y[I]}", "${(l:I:)Y}", "${(l.I.)Y}", "$[I]"] {
            for (index, bad) in [("'x[$(rm a)]'", true), ("\"x[\\$(rm a)]\"", true), ("'x[`rm a`]'", true), ("'$(rm a)'", true), ("1", false)] {
                let c = format!("echo {}", of.replace('I', index));
                assert_eq!(parse(&c).is_none(), bad, "{c}");
                assert_eq!(parse(&format!("a $({c})")).is_none(), bad, "{c}, in another");
            }
            // One that isn't a plain number is something it works out, a number only in the forms that have no index.
            assert!(parse(&format!("echo {}", of.replace('I', "x"))).unwrap().more, "{of}");
        }
        for c in ["a['x[$(rm a)]']=1", "a[1,'x[$(rm a)]']=c", "a['x[$(rm a)]']+=1", "echo >&'x[$(rm a)]'", "exit 'x[$(rm a)]'", "shift 'x[$(rm a)]'", "X='x[$(rm a)]'; exit $X", "X='x[$(rm a)]'; exit X", "X='x[$'; Y='(rm a)]'; echo $((X$Y))", "X=$(printf 'x[\\044(rm a)]'); echo $((X))"] {
            assert!(parse(c).is_none(), "{c}");
        }
        for c in ["X='x[$(rm a)]'; exit 1", "X='x[$(rm a)]'; exit $?", "X='x[$(rm a)]'; kill -9 12"] {
            assert!(parse(c).is_some(), "{c}");
        }
        for (c, more) in [("a[1]=2; echo $a[1] ${a[@]} ${a[-1]} ${a:1:2} ${a:-b} ${a: -3}", false), ("a[i]=1", true), ("echo ${a[i]}", true), ("echo ${a:n}", true), ("case a in b) c;; esac", true), ("[[ a ]]", true), ("(( 1 ))", true), ("echo a[i] \"[x]\" b[1]=c", false), ("ls 2>&1 >&2", false)] {
            assert_eq!(parse(c).unwrap().more, more, "{c}");
        }
    }

    /// However another program is made of a word, or a text run that stands nowhere as a command.
    #[test]
    fn a_word_that_is_made_another_program_isnt_read() {
        for c in [
            "functions=(cat sh)", "functions+=(cat sh)", "commands=(cat /bin/sh)", "commands[cat]=/bin/sh", ": ${functions[cat]:=sh}", ": ${functions[cat]=sh}", "set -A functions cat sh", "read -A functions <<< 'cat sh'", "A=functions; set -A $A cat sh", "print -v 'functions[cat]' sh", "A=functions; typeset \"$A=x\"",
            "A=functions; read -A $A <<< x", "A=functions; print -v $A x", "A=functions; printf -v $A x", "A=functions; : ${(P)A:=x}", "typeset -n A=functions", "typeset -T A functions", "typeset func''tions=x", "export \"$A\"", "aliases[cat]=sh", "options[aliases]=on", "BASH_ALIASES[cat]=sh",
            "NULLCMD=sh; <<< 'rm a'", "export NULLCMD=sh", "export NULL''CMD=sh", "read NULLCMD <<< sh", "for NULLCMD in sh; do <<< 'rm a'; done", "READNULLCMD=sh; < a", "env NULLCMD=sh zsh a", "nice env NULLCMD=sh zsh a", "NULLCMD+=sh", "command export NULLCMD=sh", "A=export; $A NULLCMD=sh",
            "PS4='$(rm a)' bash -x -c true", "env PS4='$(rm a)' bash -x a", "PROMPT_COMMAND='rm a'", "setopt promptsubst; print -P '$(rm a)'", "setopt PROMPT_SUBST", "set -o promptsubst", "unsetopt noprompt_subst", "print -P '$(rm a)'", "print -rP a", "echo ${(%)X}", "shopt -s expand_aliases", "emulate sh", "set -k", "[[ a = ${x:-<(rm a)} ]]", "echo \"${x:-<(rm a)}\"",
        ] {
            assert!(parse(c).is_none(), "{c}");
        }
        for c in [
            "echo functions=3 commands; grep 'options=' a; git commit -m 'commands[0]=x'", "set -euo pipefail; set +e; set -- a b; set -o pipefail", "setopt null_glob NO_NOMATCH; shopt -s nullglob", "read -r a b; read -p \"$x\" a", "export A=\"$B\" C; local x=$1; typeset -i n=1", "printf '%s' \"$x\"; print -r -- \"$x\"",
            "env A=1 b \"$x\"", "for f in functions; do a $f; done", "rtk read $f $g; git config set \"$a\" b; $a \"$b\"", "echo ${functions[a]} ${commands[b]}", "echo ${x:-a} ${x:=b}", "PATH=/a:$PATH b",
        ] {
            assert!(parse(c).is_some(), "{c}");
        }
    }

    /// The Mac's old bash ends a `$( … )` at the first `)` of a heredoc in it.
    #[test]
    fn a_text_two_shells_read_in_two_ways_isnt_read() {
        assert!(parse("echo \"$(cat <<'E'\n1) one\nE\n)\"").is_none() && parse("cat <(cat <<'E'\n1) one\nE\n)").is_none());
        for one in ["echo \"$(cat <<'E'\n(1) one, \\) \"two)\"\nE\n)\"", "echo \"$(cat <<'E'\nit's one\nE\n)\"", "cat <<'E'\n1) one\nE", "echo \"$(echo '1) one')\""] {
            assert!(parse(one).is_some(), "{one}");
        }
    }

    #[test]
    fn what_it_cant_read_is_none() {
        for c in ["echo 'open", "echo \"open", "a $(b", "cat <<E\nno end", "a )", "ls *(.N)", "x=${(e)y}", "a $'\\x72m'", "echo `a", "a <<E", "(a", "case x in y) a", "fi)", "coproc a", "a \u{E000}b", "if a; then b", "for x in 1; do a", "done"] {
            assert_eq!(parse(c), None, "{c}");
        }
    }
}
