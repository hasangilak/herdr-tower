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
    /// It runs when the one before it went well (`&&`).
    pub chained: bool,
    /// It is a side of a pipe, or left running (`&`): in a shell of its own.
    pub apart: bool,
    /// What it is fed is still the shell's to fill in (`<<EOF`, `<<< "$x"`):
    /// the expansions in it, as in `words`.
    pub fills: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Step {
    Run(Simple),
    /// `for NAME in words`: the words.
    For(String, Vec<String>),
    /// A subshell begins or ends: its folder and variables are its own.
    Enter,
    Leave,
}

/// What a command runs, and the functions it defines.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Script {
    pub steps: Vec<Step>,
    pub functions: Vec<String>,
    /// The shell works something out in it that is no step: `[[ … ]]`,
    /// `(( … ))`, a `case`. (bash runs what a variable holds in `[[ $x -eq 1 ]]`.)
    pub more: bool,
    /// The variables that stand outside quotes: bash makes several words of
    /// one with a blank in it.
    pub bare: Vec<String>,
}

/// Reads `command`. None: something in it can't be read for sure.
pub fn parse(command: &str) -> Option<Script> {
    parse_at(command, 0)
}

fn parse_at(command: &str, depth: usize) -> Option<Script> {
    if depth > DEPTH || command.contains([OPEN, CLOSE, '\0']) {
        return None;
    }
    let mut s = Shell { c: command.chars().collect(), i: 0, out: Script::default(), docs: vec![], depth, within: 0, after: ' ', pipe: false };
    s.list(End::Text)?;
    // A heredoc whose text never came, a loop that never ends.
    (s.docs.is_empty() && s.within == 0).then_some(s.out)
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
}

struct Shell {
    c: Vec<char>,
    i: usize,
    out: Script,
    docs: Vec<Doc>,
    depth: usize,
    /// How many compound commands it is in.
    within: usize,
    /// What stands before the next command: `&` (`&&`), `|` (`||`), else a blank.
    after: char,
    /// A pipe stands before it.
    pipe: bool,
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
                }
                Some('&') if self.at(1) == Some('>') => self.command(end)?,
                Some(c @ ('&' | '|')) => {
                    let twice = self.at(1) == Some(c);
                    self.after = match c {
                        _ if twice => c,
                        _ => ' ',
                    };
                    if !twice {
                        self.pipe = c == '|';
                        if let Some(Step::Run(s)) = self.out.steps.last_mut() {
                            s.apart = true;
                        }
                    }
                    self.i += if twice || (c == '|' && self.at(1) == Some('&')) { 2 } else { 1 };
                }
                Some(')') if end == End::Paren => {
                    self.i += 1;
                    return Some(());
                }
                Some(')') => return None,
                Some('(') if self.at(1) == Some('(') => self.arithmetic()?,
                Some('(') => {
                    self.i += 1;
                    self.inside(End::Paren)?;
                    self.redirections()?;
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
        self.out.steps.push(Step::Enter);
        self.list(end)?;
        self.out.steps.push(Step::Leave);
        self.after = was;
        self.depth -= 1;
        Some(())
    }

    /// `text` read as a command of its own (backticks, a heredoc's `$( … )`).
    fn nested(&mut self, text: &str) -> Option<()> {
        let sub = parse_at(text, self.depth + 1)?;
        self.out.steps.push(Step::Enter);
        self.out.steps.extend(sub.steps);
        self.out.steps.push(Step::Leave);
        self.out.functions.extend(sub.functions);
        self.out.more |= sub.more;
        self.out.bare.extend(sub.bare);
        Some(())
    }

    /// `(( … ))`: numbers, and what it runs to get them.
    fn arithmetic(&mut self) -> Option<()> {
        self.out.more = true;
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
                self.within += usize::from(matches!(w, "if" | "while" | "until" | "{"));
                return Some(());
            }
        }
        for w in ["fi", "done", "}"] {
            if self.keyword(w) {
                self.i += w.len();
                self.within = self.within.checked_sub(1)?;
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
            return self.condition();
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
                        let w = self.word()?;
                        s.words.push(w);
                    }
                }
            }
        }
        if self.i == from {
            return None;
        }
        let _ = end;
        self.push(s, docs);
        Some(())
    }

    fn push(&mut self, mut s: Simple, docs: Vec<Doc>) {
        s.maybe = self.within > 0 || self.after == '|';
        s.chained = self.after == '&';
        s.apart = std::mem::take(&mut self.pipe);
        // The line's end ends its chain; `&&` and `||` begin it again.
        self.after = ' ';
        let step = self.out.steps.len();
        self.docs.extend(docs.into_iter().map(|d| Doc { step, ..d }));
        self.out.steps.push(Step::Run(s));
    }

    fn function(&mut self, name: &str) -> Option<()> {
        (is_name(name) || name.chars().all(|c| c.is_alphanumeric() || "_-.:".contains(c))).then(|| self.out.functions.push(name.to_string()))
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
                        let w = self.word()?;
                        s.body = Some(written(&w));
                        s.fills = Some(w);
                    }
                    (Some('<'), _) => {
                        self.i += 1;
                        let dash = self.at(0) == Some('-');
                        if dash {
                            self.i += 1;
                        }
                        self.blank();
                        let (tag, quoted) = self.tag()?;
                        docs.push(Doc { tag, quoted, dash, step: 0 });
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
        for d in std::mem::take(&mut self.docs) {
            let mut body = vec![];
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
            }
            let body = body.join("\n");
            if !d.quoted {
                let mut sub = Shell { c: body.chars().collect(), i: 0, out: Script::default(), docs: vec![], depth: self.depth + 1, within: 0, after: ' ', pipe: false };
                let mut sink = String::new();
                while let Some(c) = sub.at(0) {
                    match c {
                        '\\' => sub.i += 2,
                        '$' => sub.dollar(&mut sink, true)?,
                        '`' => sub.backticks(&mut sink)?,
                        _ => sub.i += 1,
                    }
                }
                self.out.steps.extend(sub.out.steps);
                self.out.functions.extend(sub.out.functions);
                self.out.more |= sub.out.more;
                self.out.bare.extend(sub.out.bare);
                if let Some(Step::Run(s)) = self.out.steps.get_mut(d.step) {
                    s.fills.get_or_insert_default().push_str(&sink);
                }
            }
            if let Some(Step::Run(s)) = self.out.steps.get_mut(d.step) {
                s.body = Some(match s.body.take() {
                    Some(b) => format!("{b}\n{body}"),
                    None => body,
                });
            }
        }
        Some(())
    }

    fn for_loop(&mut self) -> Option<()> {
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
        self.within += 1;
        self.out.steps.push(Step::For(name, words));
        Some(())
    }

    fn case(&mut self) -> Option<()> {
        self.out.more = true;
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
        loop {
            self.gap()?;
            if self.keyword("esac") {
                self.i += 4;
                self.within -= 1;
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
        self.out.more = true;
        self.i += 2;
        let mut sink = String::new();
        loop {
            match self.at(0)? {
                c if c.is_whitespace() => {
                    self.i += 1;
                    if self.is("]]") {
                        self.i += 2;
                        return Some(());
                    }
                }
                '\'' | '"' | '$' | '`' | '\\' => self.piece(&mut sink)?,
                _ => self.i += 1,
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
                    self.i += 2;
                    self.inside(End::Paren)?;
                    w.push(OPEN);
                    w.push_str("(…)");
                    w.push(CLOSE);
                }
                None => break,
                Some(c) if c.is_whitespace() || ";&|<>)".contains(c) => break,
                // `A=(x y)`: a list of words.
                Some('(') if w.ends_with('=') && is_name(w.trim_end_matches('=').trim_end_matches('+')) => {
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
        (self.i > from).then_some(w)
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
        // (`A=$B` stays one word.)
        if !in_quotes && !w.split_once('=').is_some_and(|(n, _)| is_name(n)) {
            let name = self.c[from..].iter().skip_while(|c| **c == '{').take_while(|c| c.is_ascii_alphanumeric() || **c == '_').collect::<String>();
            if is_name(&name) {
                self.out.bare.push(name);
            }
        }
        match self.at(1) {
            Some('(') if self.at(2) == Some('(') => {
                self.i += 1;
                self.arithmetic()?;
            }
            Some('(') => {
                self.i += 2;
                self.inside(End::Paren)?;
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
                        '\\' => self.i += 2,
                        '{' => return None,
                        _ => self.i += 1,
                    }
                }
                let raw: String = self.c[raw..self.i].iter().collect();
                // zsh's `${(e)x}` runs what is in x.
                if let Some(flags) = raw.strip_prefix('(')
                    && flags.split(')').next().unwrap_or("").contains('e')
                {
                    return None;
                }
                self.i += 1;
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
            Some(c) if c.is_ascii_digit() || "@*#?!$-".contains(c) => self.i += 2,
            _ => {
                w.push('$');
                self.i += 1;
                return Some(());
            }
        }
        let raw: String = self.c[from..self.i].iter().collect();
        w.push(OPEN);
        w.push_str(&raw);
        w.push(CLOSE);
        Some(())
    }

    fn backticks(&mut self, w: &mut String) -> Option<()> {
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
        // One the shell still expands runs what is in it.
        assert_eq!(first_words("cat <<E\n$(a) \\$(no) `b`\nE\nc"), ["cat", "a", "b", "c"]);
        assert_eq!(first_words("cat <<-E | b && c\n\tx\n\tE\nd"), ["cat", "b", "c", "d"]);
        // Two on a line, in order.
        let p = parse("a <<X; b <<'Y'\n1\nX\n2\nY").unwrap();
        let bodies: Vec<_> = p.steps.iter().map(|s| if let Step::Run(s) = s { s.body.clone().unwrap() } else { panic!() }).collect();
        assert_eq!(bodies, ["1", "2"]);
    }

    /// What no step shows, for a judge that must know all of it.
    #[test]
    fn what_the_shell_works_out_is_marked() {
        for (c, more) in [("[[ $x -eq 1 ]]", true), ("(( x ))", true), ("echo $((x))", true), ("case $x in a) b;; esac", true), ("cat <<E\n$((x))\nE", true), ("[ -f x ] && a \"$x\"", false)] {
            assert_eq!(parse(c).unwrap().more, more, "{c}");
        }
        let last = |c: &str| match parse(c).unwrap().steps.pop() {
            Some(Step::Run(s)) => s,
            _ => panic!("{c}"),
        };
        let fills = |c: &str| last(c).fills.map(|w| written(&w));
        assert_eq!(fills("cat <<'E'\n$x\nE"), None);
        assert_eq!(fills("cat <<E\n$x and ${y:=1}\nE").as_deref(), Some("${x}${y:=1}"));
        assert_eq!(fills("cat <<< \"a $x\"").as_deref(), Some("a ${x}"));
        assert_eq!(parse("A=$a b \"$c\" $d ${e}/f '$g'").unwrap().bare, ["d", "e"]);
        let apart = |c: &str| parse(c).unwrap().steps.iter().filter_map(|s| if let Step::Run(s) = s { Some(s.apart) } else { None }).collect::<Vec<_>>();
        assert_eq!(apart("a | b; c && d || e & f"), [true, true, false, false, true, false]);
    }

    /// What may not run, or not in the folder the line before left.
    #[test]
    fn what_may_not_run_says_so() {
        let flags = |c: &str| parse(c).unwrap().steps.iter().filter_map(|s| if let Step::Run(s) = s { Some((s.maybe, s.chained)) } else { None }).collect::<Vec<_>>();
        assert_eq!(flags("a; b && c\nd"), [(false, false), (false, false), (false, true), (false, false)]);
        assert_eq!(flags("a || b; c"), [(false, false), (true, false), (false, false)]);
        assert_eq!(flags("if a; then b; fi; c"), [(true, false), (true, false), (false, false)]);
        assert_eq!(flags("for x in 1; do a; done; b"), [(true, false), (false, false)]);
        assert_eq!(flags("f() { a; }; case x in y) b;; esac; c"), [(true, false), (true, false), (false, false)]);
    }

    #[test]
    fn what_it_cant_read_is_none() {
        for c in ["echo 'open", "echo \"open", "a $(b", "cat <<E\nno end", "a )", "ls *(.N)", "x=${(e)y}", "a $'\\x72m'", "echo `a", "a <<E", "(a", "case x in y) a", "fi)", "coproc a", "a \u{E000}b", "if a; then b", "for x in 1; do a", "done"] {
            assert_eq!(parse(c), None, "{c}");
        }
    }
}
