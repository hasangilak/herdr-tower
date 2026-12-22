//! Whether a line that has a changed function's or type's name can be a use
//! of it at all (`crate::impact`): the search is by name, and `left` is also
//! a word in a stylesheet, `new` also belongs to every other type.
//!
//! It can't be one:
//! - **in a file that can't call it**: a stylesheet, a page, a licence; a
//!   settings file that doesn't name the file it is in;
//! - **in another repo that can't get at it**: one that never names the PR's
//!   repo or a package of it (in a manifest, an import, a path);
//! - **in a comment or a sentence** (code in a string's `${…}` counts);
//! - **in the same repo, when it is another thing of that name**: a file that
//!   never loads the changed one (JS, Python), another package (Java, Kotlin,
//!   Go), another module's or type's (`describe::ask` for `fixes::ask`), a
//!   variable or a field with a function's name.
//!
//! What can't be told stays a use: a false alarm sends a PR to the user, a
//! missed one merges it. Routes, fields, columns, config keys and events are
//! never looked at here: they do cross languages and repos by their name.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use crate::impact::{is_ident_char, lang, uses_word, FileDiff, Repo, Thing};

/// The changed file of a thing: what it says today and said before.
struct Home {
    path: String,
    /// The file in the PR's own checkout, with the lines the PR takes out and puts in.
    text: String,
    /// The names it defines on the lines the PR takes out.
    changes: BTreeSet<String>,
}

/// What is known for one search: the PR's repo, and each file read once.
pub struct Reach {
    homes: Vec<Home>,
    /// What another repo would call the PR's repo by; None: it isn't here to ask.
    names: Option<BTreeSet<String>>,
    read: RefCell<HashMap<PathBuf, Option<Rc<Source>>>>,
    /// The PR's own checkouts and their files, and whether each other repo names it.
    at: Vec<PathBuf>,
    own: BTreeSet<String>,
    named: RefCell<HashMap<PathBuf, bool>>,
}

/// A file that has a name in it: as it is, and without comments and sentences.
struct Source {
    text: String,
    code: Vec<String>,
}

fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git").arg("-C").arg(repo).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    // (`git grep` that finds nothing ends with 1.)
    (out.status.success() || args[0] == "grep").then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Files that say what a repo is called, and what it takes in.
fn manifest(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path);
    matches!(
        base,
        "package.json" | "Cargo.toml" | "go.mod" | "go.work" | "pyproject.toml" | "setup.py" | "Package.swift" | "Podfile" | "Gemfile" | "composer.json" | "pubspec.yaml" | "pom.xml" | ".gitmodules"
    ) || base.contains(".gradle")
        || base.ends_with(".csproj")
        || (base.starts_with("requirements") && base.ends_with(".txt"))
}

/// Files that fetch or build with another repo: a workflow, a container, a script, a compiler's paths.
fn fetches(path: &str) -> bool {
    let base = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    path.starts_with(".github/")
        || [".sh", ".bash", ".zsh", ".mk"].iter().any(|e| base.ends_with(e))
        || base.contains("dockerfile")
        || base.contains("compose")
        || matches!(base.as_str(), "makefile" | "justfile" | "tsconfig.json" | "jsconfig.json" | "deno.json" | "import_map.json" | ".gitlab-ci.yml")
}

/// The names a manifest gives its own package.
fn package_names(path: &str, text: &str) -> Vec<String> {
    let base = path.rsplit('/').next().unwrap_or(path);
    if matches!(base, "package.json" | "composer.json") {
        // The package's own, not one inside `author` or `repository`.
        return serde_json::from_str::<serde_json::Value>(text).ok().and_then(|v| v["name"].as_str().map(String::from)).into_iter().collect();
    }
    let quoted = |l: &str| l.split(['"', '\'']).nth(1).map(String::from);
    let mut section = String::new();
    let mut out = vec![];
    for l in text.lines() {
        let t = l.trim();
        if t.starts_with('[') {
            section = t.trim_matches(['[', ']']).to_string();
        }
        match base {
            "Cargo.toml" | "pyproject.toml" if matches!(section.as_str(), "package" | "lib" | "project" | "tool.poetry") && t.split('=').next().is_some_and(|k| k.trim() == "name") => out.extend(quoted(t)),
            "go.mod" => out.extend(t.strip_prefix("module ").map(|m| m.trim().to_string())),
            "pubspec.yaml" => out.extend(l.strip_prefix("name:").map(|m| m.trim().to_string())),
            "setup.py" | "Package.swift" if t.contains("name") => out.extend(quoted(t)),
            b if b.starts_with("settings.gradle") && t.contains("rootProject.name") => out.extend(quoted(t)),
            b if b.contains(".gradle") && (t.starts_with("group") || t.starts_with("namespace")) => out.extend(quoted(t)),
            _ => {}
        }
    }
    out.retain(|n| n.len() >= 3);
    out
}

/// The names of every package a checkout holds.
fn packages(repo: &Path, files: &BTreeSet<String>) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for f in files.iter().filter(|f| manifest(f) && !f.contains("node_modules/")) {
        if let Ok(text) = std::fs::read_to_string(repo.join(f)) {
            out.extend(package_names(f, &text));
        }
    }
    out
}

fn files_of(repo: &Path) -> Option<BTreeSet<String>> {
    Some(git(repo, &["ls-files"])?.lines().map(String::from).collect())
}

/// Whether `text` has `name` as a whole one: `shop-cart` isn't in `my-shop-cart-2`.
fn has_name(text: &str, name: &str) -> bool {
    let inner = |c: char| is_ident_char(c) || c == '-';
    let mut from = 0;
    while let Some(i) = text[from..].find(name) {
        let at = from + i;
        let end = at + name.len();
        if !text[..at].chars().next_back().is_some_and(inner) && !text[end..].chars().next().is_some_and(inner) {
            return true;
        }
        from = end;
    }
    false
}

/// A line that takes something in from elsewhere.
fn takes_in(line: &str) -> bool {
    let t = line.trim_start();
    ["import ", "import(", "export ", "use ", "pub use ", "extern crate ", "from ", "} from ", "require ", "require_relative ", "@import "].iter().any(|p| t.starts_with(p))
        || ["require(", "import(", " from \"", " from '", "include_str!", "include!"].iter().any(|p| t.contains(p))
}

impl Reach {
    /// For the changes in `files` of `pr_repo` (`owner/name`), whose checkouts are `own`.
    pub fn new(files: &[FileDiff], pr_repo: &str, own: &[&Repo]) -> Self {
        let mut names: Option<BTreeSet<String>> = None;
        let mut tracked = BTreeSet::new();
        for r in own {
            let Some(f) = files_of(&r.path) else { continue };
            let n = names.get_or_insert_with(BTreeSet::new);
            let own = packages(&r.path, &f);
            // (With no name of its own it is imported by its folder's.)
            n.extend(if own.is_empty() { BTreeSet::from([r.name.clone()]) } else { own });
            n.insert(format!("../{}", r.name));
            tracked.extend(f);
        }
        if let Some(n) = names.as_mut().filter(|_| pr_repo.contains('/')) {
            n.insert(pr_repo.to_string());
        }
        let homes = files
            .iter()
            .map(|f| {
                let today = own.iter().find_map(|r| [Some(f.path.as_str()), f.was.as_deref()].into_iter().flatten().find_map(|p| std::fs::read_to_string(r.path.join(p)).ok()));
                let text = [today.unwrap_or_default(), f.removed.join("\n"), f.added.join("\n")].join("\n");
                let changes = f.removed.iter().filter_map(|l| crate::impact::definition(l).map(|(_, n)| n)).collect();
                Home { path: f.path.clone(), text, changes }
            })
            .collect();
        Self { homes, names, read: RefCell::default(), at: own.iter().map(|r| r.path.clone()).collect(), own: tracked, named: RefCell::default() }
    }

    fn source(&self, repo: &Repo, file: &str) -> Option<Rc<Source>> {
        let path = repo.path.join(file);
        self.read
            .borrow_mut()
            .entry(path.clone())
            .or_insert_with(|| {
                let text = std::fs::read_to_string(&path).ok()?;
                let code = code_lines(lang(file), &text);
                Some(Rc::new(Source { text, code }))
            })
            .clone()
    }

    /// Whether another repo can get at the PR's: it names it, or a package of
    /// it that isn't one of its own too (a fork has the same names).
    fn can_get_at(&self, repo: &Repo) -> bool {
        let Some(names) = &self.names else { return true };
        if let Some(known) = self.named.borrow().get(&repo.path) {
            return *known;
        }
        let known = (|| {
            let files = files_of(&repo.path)?;
            let theirs = packages(&repo.path, &files);
            // (`../shop` is a folder of its own where it has one.)
            let folder = |n: &str| n.strip_prefix("../").is_some_and(|d| files.iter().any(|f| f.starts_with(&format!("{d}/")) || f.contains(&format!("/{d}/"))));
            let names: Vec<&String> = names.iter().filter(|n| !theirs.contains(*n) && !folder(n)).collect();
            // (Rust imports `shop-cart` as `shop_cart`.)
            let all: Vec<String> = names.iter().flat_map(|n| [n.to_string(), n.replace('-', "_")]).collect::<BTreeSet<_>>().into_iter().collect();
            if all.is_empty() {
                return Some(false);
            }
            let mut args = vec!["grep", "-n", "-I", "-F"];
            args.extend(all.iter().flat_map(|n| ["-e", n.as_str()]));
            let hits = git(&repo.path, &args)?;
            Some(hits.lines().filter_map(|l| {
                let (file, rest) = l.split_once(':')?;
                Some((file, rest.split_once(':')?.1))
            }).any(|(file, text)| {
                if !all.iter().any(|n| has_name(text, n)) || (crate::impact::ignored(file) && !manifest(file)) {
                    return false;
                }
                // In code where something is taken in, or as a path; else in what builds or fetches it. Not in a sentence.
                let by_path = all.iter().any(|n| n.starts_with("../") && has_name(text, n));
                // (A manifest's description is a sentence too.)
                !comment_line(text) && !text.trim_start().trim_start_matches('"').starts_with("description") && (manifest(file) || by_path || if lang(file).is_some() { takes_in(text) } else { fetches(file) })
            }))
        })()
        .unwrap_or(true);
        self.named.borrow_mut().insert(repo.path.clone(), known);
        known
    }

    /// Why the name of `t` on line `line` of `file` can't be a use of it. None: it can.
    pub fn why_not(&self, t: &Thing, repo: &Repo, own: bool, file: &str, line: u32, text: &str) -> Option<&'static str> {
        if !matches!(t.kind.as_str(), "function" | "type") {
            return None;
        }
        // One name, changed in more than one file: it may be any of them.
        let homes: Vec<&Home> = self.homes.iter().filter(|h| h.path == t.file || h.changes.contains(&t.name)).collect();
        let mut why = None;
        for h in homes {
            why = Some(self.why_not_of(h, t, repo, own, file, line, text)?);
        }
        why
    }

    #[allow(clippy::too_many_arguments)]
    fn why_not_of(&self, home: &Home, t: &Thing, repo: &Repo, own: bool, file: &str, line: u32, text: &str) -> Option<&'static str> {
        let of = lang(&home.path)?;
        let name = t.name.as_str();
        let here = lang(file);
        if here.is_none() {
            if is_plain(file) {
                return Some("no code");
            }
            if !own && !self.can_get_at(repo) {
                return Some("another repo");
            }
            return match (of, data_file(file)) {
                (_, false) => None,
                // By the path of its file (`handler: src/cart.total`, `<script src="cart.js">`).
                ("js" | "python" | "ruby" | "php", _) => {
                    let Some(s) = self.source(repo, file) else { return None };
                    (!names_file(&s.text, &home.path, name, &[])).then_some("no code")
                }
                // By its whole name (`dev.shop.Cart`, `.CartActivity`), or in a page's template.
                ("jvm" | "csharp" | "go", _) => (!text.contains(&format!(".{name}"))).then_some("no code"),
                ("apple", _) => (!file.ends_with(".plist") && !file.ends_with(".xib") && !file.ends_with(".storyboard")).then_some("no code"),
                _ => Some("no code"),
            };
        }
        let global = of == "js" && ["window.", "globalThis."].iter().any(|g| text.contains(&format!("{g}{name}")));
        if !own && !global && !self.can_get_at(repo) {
            return Some("another repo");
        }
        let s = self.source(repo, file)?;
        // (The checkout moved on since the search: nothing to go by.)
        let code = s.code.get((line as usize).checked_sub(1)?)?;
        if s.text.lines().nth(line as usize - 1).map(str::trim) != Some(text.trim()) {
            return None;
        }
        if !uses_word(code, name) {
            return Some("only words");
        }
        if !own || global {
            return None;
        }
        let another = match of {
            "js" => !self.js_loads(&s, file, home, name),
            "python" => !imports_module(&s.text, &home.path),
            "rust" => !rust_can(&s, file, code, home, name, t.kind == "function"),
            "jvm" => !jvm_can(&s, code, home, name, t.kind == "function"),
            "go" => !go_can(&s, file, code, home, name),
            _ => false,
        };
        another.then_some("another of that name")
    }

    /// Whether a JS or TS file loads the changed one, for this name.
    fn js_loads(&self, s: &Source, file: &str, home: &Home, name: &str) -> bool {
        let dir = file.rsplit_once('/').map_or("", |(d, _)| d);
        let all = loads(&s.text);
        let by_import = all.iter().any(|l| {
            // Taken whole (`* as cart`, `require("./cart")`), or this name of it.
            if !l.names.as_deref().is_none_or(|n| n.contains('*') || uses_word(n, name)) {
                return false;
            }
            match self.js_file(dir, &l.from) {
                Some(f) => bare(&f) == bare(&home.path) || self.hands_on(&f, home, name, 0),
                // Not found: a folder's alias may be any file, a package only one of this repo's own.
                None if l.from.starts_with('.') || self.package_here(&l.from) => true,
                None => l.from.starts_with(['@', '~', '#', '$']) && ends_like(&l.from, &home.path),
            }
        });
        // By its path in a string (a test's stand-in, a file read as text), or whole folders at once.
        by_import || names_file(&s.text, &home.path, name, &all) || ["import.meta.glob", "require.context"].iter().any(|g| s.text.contains(g))
    }

    /// The file of the PR's repo that an import in `dir` means.
    fn js_file(&self, dir: &str, from: &str) -> Option<String> {
        let mut bases = vec![];
        if from.starts_with('.') {
            bases.push(join(dir, from)?);
        } else {
            // `@/cart`: from the `src` or the root of the app it is in, the nearest first.
            let rest = from.strip_prefix("@/").or_else(|| from.strip_prefix("~/")).or_else(|| from.starts_with("src/").then_some(from))?;
            let mut up = Some(dir);
            while let Some(d) = up {
                bases.extend([format!("{d}/src/{rest}"), format!("{d}/{rest}")].map(|p| p.trim_start_matches('/').to_string()));
                up = if d.is_empty() { None } else { Some(d.rsplit_once('/').map_or("", |(p, _)| p)) };
            }
        }
        bases.iter().find_map(|b| {
            // (TypeScript imports `cart.ts` as `cart.js`.)
            let short = [".js", ".mjs", ".cjs", ".jsx"].iter().find_map(|e| b.strip_suffix(e)).unwrap_or(b);
            [b.as_str(), short]
                .iter()
                .flat_map(|b| ["", ".ts", ".tsx", ".js", ".jsx", ".mjs", ".cjs", ".mts", ".cts", ".vue", ".svelte", "/index.ts", "/index.tsx", "/index.js", "/index.jsx", "/index.mjs"].map(|e| format!("{b}{e}")))
                .find(|p| self.own.contains(p))
        })
    }

    /// Whether a file hands on this name of the changed one, itself or through others.
    fn hands_on(&self, file: &str, home: &Home, name: &str, depth: u8) -> bool {
        let Some(text) = self.at.iter().find_map(|r| std::fs::read_to_string(r.join(file)).ok()) else { return true };
        let dir = file.rsplit_once('/').map_or("", |(d, _)| d);
        // `export { total } from`, or taken in and given out (`export { total }`, `module.exports = { total }`).
        let given = text.split("export").skip(1).any(|e| {
            let e = e.trim_start_matches("s").trim_start_matches([' ', '=']);
            let e = e.strip_prefix("default").unwrap_or(e).trim_start();
            uses_word(e.strip_prefix('{').map_or_else(|| e.split([';', '\n']).next().unwrap_or(""), |g| g.split('}').next().unwrap_or("")), name)
        });
        loads(&text)
            .iter()
            .filter(|l| l.names.as_deref().is_none_or(|n| (n.contains('*') && l.export) || (uses_word(n, name) && (l.export || given))))
            .filter_map(|l| self.js_file(dir, &l.from))
            .any(|f| bare(&f) == bare(&home.path) || (depth < 3 && f != file && self.hands_on(&f, home, name, depth + 1)))
    }

    fn package_here(&self, from: &str) -> bool {
        self.names.iter().flatten().any(|n| from == n || from.strip_prefix(n.as_str()).is_some_and(|r| r.starts_with('/')))
    }
}

// ---- files ----

/// Files no code is in, whatever they say.
fn is_plain(path: &str) -> bool {
    let p = path.to_lowercase();
    let base = p.rsplit('/').next().unwrap_or(&p);
    [".css", ".scss", ".sass", ".less", ".styl", ".sql", ".rst", ".adoc", ".po", ".strings", ".svg", ".metal", ".glsl", ".wgsl", ".hlsl", ".frag", ".vert"].iter().any(|e| base.ends_with(e))
        || ["license", "licence", "copying", "notice", "readme", "authors", "codeowners"].iter().any(|n| base == *n || base.starts_with(&format!("{n}.")))
        || matches!(base, ".gitignore" | ".gitattributes" | ".dockerignore" | ".editorconfig" | ".prettierignore" | ".eslintignore" | ".npmignore")
}

/// Settings, scripts and pages: they can name code, by its file or its whole name.
fn data_file(path: &str) -> bool {
    let p = path.to_lowercase();
    let base = p.rsplit('/').next().unwrap_or(&p);
    [
        ".json", ".jsonc", ".json5", ".jsonl", ".ndjson", ".sse", ".yml", ".yaml", ".toml", ".ini", ".cfg", ".conf", ".properties", ".xml", ".plist", ".xib", ".storyboard", ".pbxproj", ".entitlements", ".html", ".htm",
        ".tmpl", ".sh", ".bash", ".zsh", ".fish", ".ps1", ".bat", ".pro", ".mk",
    ]
    .iter()
    .any(|e| base.ends_with(e))
        || matches!(base, "makefile" | "justfile" | "procfile" | "gradlew")
        || base.contains("dockerfile")
        || base.starts_with(".env")
}

/// A path without what an import leaves out: its ending, and `index` or `__init__` in its folder.
fn bare(path: &str) -> &str {
    // (`cart.fixtures` has none: only what `lang` knows is one.)
    let whole = path.strip_suffix(".d.ts").or_else(|| path.rsplit_once('.').filter(|(p, _)| lang(path).is_some() && !p.is_empty() && !p.ends_with('/')).map(|(p, _)| p)).unwrap_or(path);
    match whole.rsplit_once('/') {
        Some((dir, "index" | "__init__" | "mod")) => dir,
        _ => whole,
    }
}

/// `./cart` seen from `src/shop`: `src/shop/cart`. None: above the root.
fn join(dir: &str, rel: &str) -> Option<String> {
    let mut at: Vec<&str> = dir.split('/').filter(|d| !d.is_empty()).collect();
    for p in rel.split('/') {
        match p {
            "" | "." => {}
            ".." => {
                at.pop()?;
            }
            p => at.push(p),
        }
    }
    Some(at.join("/"))
}

/// Whether what a string names can be the file at `path`: the same file name,
/// and the same folders as far as it says them (`dist/cart.js` is `src/cart.ts`).
fn ends_like(said: &str, path: &str) -> bool {
    let parts = |p: &str| -> Vec<String> {
        let mut v: Vec<String> = p.split('/').filter(|d| !d.is_empty() && !d.starts_with(['.', '@', '~', '#', '$'])).map(String::from).collect();
        while v.len() > 1 && matches!(v[0].as_str(), "src" | "dist" | "build" | "out" | "lib") {
            v.remove(0);
        }
        v
    };
    let (a, b) = (parts(bare(said)), parts(bare(path)));
    !a.is_empty() && !b.is_empty() && a.iter().rev().zip(b.iter().rev()).all(|(x, y)| x == y)
}

/// Whether `text` names the file at `path` somewhere else than in its imports:
/// `src/cart.ts`, `./cart.js`, or with the name (`src/cart.total`).
fn names_file(text: &str, path: &str, name: &str, imports: &[Load]) -> bool {
    let stem = bare(path).rsplit('/').next().unwrap_or_default();
    if stem.is_empty() || !text.contains(stem) {
        return false;
    }
    let mut at = 0;
    text.split(|c: char| !(is_ident_char(c) || matches!(c, '/' | '.' | '-' | '@' | '~' | '[' | ']'))).any(|w| {
        // (`split` gives slices of `text`: where one starts says whether an import has it.)
        at = w.as_ptr() as usize - text.as_ptr() as usize;
        let said = w.strip_suffix(&format!(".{name}")).unwrap_or(w);
        w.contains(['/', '.']) && w.contains(stem) && ends_like(said, path) && !imports.iter().any(|l| l.at == at)
    })
}

/// Whether a Python file imports the module at `path`.
fn imports_module(text: &str, path: &str) -> bool {
    let stem = bare(path).rsplit('/').next().unwrap_or_default();
    let mut open = false;
    text.lines().any(|l| {
        let t = l.trim_start();
        let starts = t.starts_with("import ") || t.starts_with("from ") || t.contains("import_module(") || t.contains("patch(");
        let here = starts || open;
        open = here && (t.contains('(') || open) && !t.contains(')');
        here && uses_word(t, stem)
    }) || names_file(text, path, "", &[])
}

/// Something a JS or TS file loads: which names of it (None: all of it), from where, and where that stands.
struct Load {
    names: Option<String>,
    from: String,
    /// `export … from`: handed on.
    export: bool,
    at: usize,
}

fn loads(text: &str) -> Vec<Load> {
    let mut out = vec![];
    for (i, q) in text.char_indices().filter(|(_, c)| matches!(c, '"' | '\'')) {
        let before = text[..i].trim_end();
        let Some(len) = text[i + 1..].find([q, '\n']).filter(|e| text[i + 1 + e..].starts_with(q)) else { continue };
        let from = text[i + 1..i + 1 + len].to_string();
        let word = |w: &str| before.ends_with(w) && !before[..before.len() - w.len()].chars().next_back().is_some_and(|c| is_ident_char(c) || c == '.');
        let mut export = false;
        let names = if word("from") {
            let head = &before[..before.len() - 4];
            let start = [head.rfind("import"), head.rfind("export")].into_iter().flatten().max();
            match start {
                Some(s) => {
                    export = head[s..].starts_with("export");
                    Some(head[s + 6..].to_string())
                }
                None => continue,
            }
        } else if word("import(") || word("require(") {
            // `const { total } = await import("./cart")`: these names; else all of it.
            let head = before.rsplit(['\n', ';']).next().unwrap_or("");
            match (head.rfind('{'), head.rfind('}'), head.rfind('=')) {
                (Some(a), Some(b), Some(e)) if a < b && b < e => Some(head[a..=b].to_string()),
                _ => None,
            }
        } else if word("import") {
            None
        } else {
            continue;
        };
        out.push(Load { names, from, export, at: i + 1 });
    }
    out
}

// ---- each language ----

/// Where `name` stands in a line as a whole word: what is before it, what is after.
fn places<'a>(line: &'a str, name: &str) -> Vec<(&'a str, &'a str)> {
    let mut out = vec![];
    let mut from = 0;
    while let Some(i) = line[from..].find(name) {
        let (a, b) = (from + i, from + i + name.len());
        if !line[..a].chars().next_back().is_some_and(is_ident_char) && !line[b..].chars().next().is_some_and(is_ident_char) {
            out.push((line[..a].trim_end(), line[b..].trim_start()));
        }
        from = b;
    }
    out
}

/// The word at the end of `s`.
fn last_word(s: &str) -> &str {
    let start = s.char_indices().rev().take_while(|(_, c)| is_ident_char(*c)).last().map_or(s.len(), |(i, _)| i);
    &s[start..]
}

/// Whether `text` has `name` after one of these words (`struct Cart`, `fun total`).
fn declares(text: &str, words: &[&str], name: &str) -> bool {
    text.lines().any(|l| places(l, name).iter().any(|(b, _)| words.contains(&last_word(b)) || (words.contains(&"fun") && b.ends_with('.') && b.contains("fun "))))
}

/// What stands between the first `(` of `s` and its `)`, by its commas. None:
/// it doesn't end here, or has commas of another kind (`|a, b|`, `::<A, B>`).
fn arguments(s: &str) -> Option<Vec<&str>> {
    let open = s.find('(')?;
    let (mut depth, mut start, mut out) = (0i32, open + 1, vec![]);
    for (i, c) in s.char_indices().skip_while(|(i, _)| *i < open) {
        match c {
            '(' | '[' | '{' => depth += 1,
            '<' if !s[i..].starts_with("<=") && !s[i..].starts_with("< ") => depth += 1,
            '>' if !s[..i].ends_with(['-', '=', ' ']) => depth -= 1,
            ')' | ']' | '}' => {
                depth -= 1;
                if depth == 0 {
                    out.push(&s[start..i]);
                    // (A comma after the last one.)
                    out.retain(|a: &&str| !a.trim().is_empty());
                    return Some(out);
                }
            }
            '|' => return None,
            ',' if depth == 1 => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    None
}

/// Whether the name is this Rust module's or type's own: `Q` in `Q::name`.
fn rust_is(q: &str, s: &Source, home: &Home, name: &str) -> bool {
    match q {
        "" | "crate" | "super" | "self" => return true,
        "Self" => return !declares(&s.text, &["fn", "const"], name),
        _ => {}
    }
    let parts: Vec<&str> = bare(&home.path).split('/').collect();
    if parts.contains(&q) || (matches!(parts.last(), Some(&"lib" | &"main")) && q.starts_with(|c: char| c.is_lowercase())) {
        return true;
    }
    // `use crate::cart as c`: Cart's by another name.
    if let Some(u) = rust_uses(&s.code).into_iter().find(|u| u.called.as_deref() == Some(q)) {
        return u.path.last().is_none_or(|p| p == q || rust_is(p, s, home, name));
    }
    // A type parameter's: any type that has the trait.
    if q.len() == 1 && home.text.contains("trait ") {
        return true;
    }
    declares(&home.text, &["struct", "enum", "trait", "union", "type", "mod"], q)
        || home.text.lines().map(str::trim_start).filter(|l| l.starts_with("impl")).any(|l| {
            // `impl<T> Shop for Cart<T> {`: Shop's and Cart's, not what stands in the brackets.
            let mut depth = 0i32;
            let plain: String = l.replace("->", "").chars().filter(|c| { depth += (*c == '<') as i32; let out = depth == 0; depth -= (*c == '>') as i32; out }).collect();
            uses_word(&plain, q)
        })
}

/// One path of a Rust file's `use` lines (`a::{b, c::d as e}` has a::b and a::c::d).
struct Use {
    path: Vec<String>,
    /// `as e`.
    called: Option<String>,
    /// Inside a block: a file's inner module, a function.
    inner: bool,
}

fn rust_uses(code: &[String]) -> Vec<Use> {
    fn flat(prefix: &[String], tree: &str, inner: bool, out: &mut Vec<Use>) {
        let (mut depth, mut start) = (0, 0);
        let mut parts = vec![];
        for (i, c) in tree.char_indices() {
            match c {
                '{' => depth += 1,
                '}' => depth -= 1,
                ',' if depth == 0 => {
                    parts.push(&tree[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
        parts.push(&tree[start..]);
        for p in parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()) {
            let group = p.find('{').map(|a| (a, p.rfind('}').unwrap_or(p.len())));
            let (head, called) = p[..group.map_or(p.len(), |(a, _)| a)].split_once(" as ").map_or_else(|| (&p[..group.map_or(p.len(), |(a, _)| a)], None), |(h, n)| (h, Some(n.trim().to_string())));
            let mut path = prefix.to_vec();
            path.extend(head.split("::").map(str::trim).filter(|s| !s.is_empty()).map(String::from));
            match group {
                Some((a, b)) if a < b => flat(&path, &p[a + 1..b], inner, out),
                _ => out.push(Use { path, called, inner }),
            }
        }
    }
    let mut out = vec![];
    let mut open: Option<(String, bool)> = None;
    for l in code {
        let t = l.trim();
        if open.is_none() {
            let bare = if t.starts_with("pub") { t.split_once(' ').map_or("", |(_, r)| r) } else { t };
            let Some(r) = bare.strip_prefix("use ") else { continue };
            open = Some((r.to_string(), l.starts_with([' ', '\t'])));
        } else if let Some((o, _)) = &mut open {
            o.push(' ');
            o.push_str(t);
        }
        if let Some((o, inner)) = open.take_if(|(o, _)| o.contains(';')) {
            flat(&[], o.split(';').next().unwrap_or(""), inner, &mut out);
        }
    }
    out
}

fn rust_can(s: &Source, file: &str, code: &str, home: &Home, name: &str, function: bool) -> bool {
    let module = |p: &str| -> Vec<String> {
        let p = p.rsplit_once("src/").map_or(p, |(_, r)| r);
        bare(p).split('/').filter(|m| !matches!(*m, "main" | "lib" | "")).map(String::from).collect()
    };
    let imported = || {
        rust_uses(&s.code).iter().any(|u| match u.path.as_slice() {
            [.., q, last] if last == name => rust_is(q, s, home, name),
            [supers @ .., last] if last == "*" && !supers.is_empty() && supers.iter().all(|p| p == "super") => {
                // Of a file's inner module `super` is the file itself.
                let up = supers.len() - u.inner as usize;
                let at = module(file);
                up > 0 && module(&home.path).starts_with(&at[..at.len().saturating_sub(up)])
            }
            [.., q, last] if last == "*" => rust_is(q, s, home, name),
            _ => false,
        })
    };
    // What each `fn name(…)` of the changed file takes, before and after. None of them found: it may be anything.
    let heads: Vec<Vec<&str>> = home.text.split("fn ").skip(1).filter_map(|h| h.strip_prefix(name)).filter(|r| !r.starts_with(is_ident_char)).filter_map(|r| arguments(r)).collect();
    // A method takes `self`, and exactly what it says: Rust has no optional ones.
    let method = |a: &str| heads.is_empty() || heads.iter().filter(|h| h.first().is_some_and(|f| uses_word(f, "self"))).any(|h| arguments(a).is_none_or(|given| given.len() + 1 == h.len()));
    places(code, name).into_iter().any(|(b, a)| {
        if a.starts_with('!') && !a.starts_with("!=") {
            return false;
        }
        if let Some(q) = b.strip_suffix("::") {
            // `Vec::<u8>::new`: Vec's.
            let q = if q.ends_with('>') { q.rfind("::<").map_or("", |i| &q[..i]) } else { q };
            return rust_is(last_word(q), s, home, name);
        }
        if b.ends_with('.') && !b.ends_with("..") {
            let own = last_word(&b[..b.len() - 1]) == "self" && declares(&s.text, &["fn"], name);
            return function && (a.starts_with('(') || a.starts_with("::<")) && !own && method(a);
        }
        imported()
    })
}

fn package_of(text: &str) -> Option<&str> {
    text.lines().find_map(|l| l.trim().strip_prefix("package ")).map(|p| p.trim().trim_end_matches(';'))
}

fn jvm_can(s: &Source, code: &str, home: &Home, name: &str, function: bool) -> bool {
    let (Some(theirs), Some(ours)) = (package_of(&home.text), package_of(&s.text)) else { return true };
    let imports: Vec<&str> = s.code.iter().filter_map(|l| l.trim().strip_prefix("import ")).map(|i| i.trim_start_matches("static ").split(" as ").next().unwrap_or("").trim().trim_end_matches(';')).collect();
    let of_theirs = |i: &str| i.strip_prefix(theirs).is_some_and(|r| r.starts_with('.'));
    let by_name = |i: &&str| i.rsplit('.').next() == Some(name);
    if let Some(i) = code.trim().strip_prefix("import ") {
        return of_theirs(i.trim_start_matches("static "));
    }
    let direct = imports.iter().any(|i| by_name(i) && of_theirs(i));
    let other = imports.iter().any(|i| by_name(i) && !of_theirs(i));
    if ours != theirs && !imports.iter().any(|i| of_theirs(i)) && !s.text.contains(&format!("{theirs}.")) {
        return false;
    }
    let own = declares(&s.text, &["fun", "class", "interface", "object", "record", "enum", "typealias"], name);
    let defined: Vec<&str> = home.text.lines().filter(|l| crate::impact::definition(l).is_some_and(|(_, n)| n == name)).collect();
    let top = !defined.is_empty() && defined.iter().all(|l| !l.starts_with([' ', '\t']));
    let extends = defined.iter().any(|l| l.contains(&format!(".{name}")) || l.contains("infix "));
    places(code, name).into_iter().any(|(b, a)| {
        let dotted = b.strip_suffix('.').map(|b| last_word(b.trim_end_matches(['?', '!'])));
        // `Json.parse`: another's, unless the changed file has a Json.
        let others = |q: &str| q.starts_with(|c: char| c.is_uppercase()) && !declares(&home.text, &["class", "interface", "object", "record", "enum"], q);
        if function {
            let called = a.starts_with(['(', '<', '{']) || b.ends_with("::") || defined.iter().any(|l| l.contains("infix "));
            return called && match dotted {
                Some(q) => (!top || extends) && !others(q),
                None => !own && (direct || !other) && last_word(b) != "fun",
            };
        }
        match dotted {
            Some(q) if q.starts_with(|c: char| c.is_uppercase()) => !others(q),
            Some(_) => b.contains(theirs),
            // One inside another type isn't seen by its name alone.
            None => !own && (direct || (!other && top)),
        }
    })
}

fn go_can(s: &Source, file: &str, code: &str, home: &Home, name: &str) -> bool {
    let dir = |p: &str| p.rsplit_once('/').map_or(String::new(), |(d, _)| d.to_string());
    let theirs = dir(&home.path);
    let method = home.text.lines().any(|l| l.starts_with("func (") && uses_word(l, name));
    let same = dir(file) == theirs;
    let imports = same || s.text.lines().any(|l| l.trim_end().ends_with(&format!("/{theirs}\"")) || (theirs.is_empty() && l.contains("import")));
    places(code, name).into_iter().any(|(b, a)| if b.ends_with('.') { (method && a.starts_with('(')) || (imports && !same) } else { same })
}

// ---- words and code ----

/// A line that only says something.
fn comment_line(line: &str) -> bool {
    let t = line.trim_start();
    ["//", "#", "*", "/*", "<!--", "--"].iter().any(|c| t.starts_with(c))
}

/// Each line of a file without its comments and without the words of its
/// sentences: a string with a space in it, but not the code in it
/// (`${total(cart)}`, `total(…)`). What doesn't add up at the end of the file
/// (a comment that never ends) is given back as it is.
fn code_lines(lang: Option<&'static str>, text: &str) -> Vec<String> {
    let whole = || text.lines().map(String::from).collect::<Vec<_>>();
    let Some(lang) = lang else { return whole() };
    let mut l = Lexer { src: text.chars().collect(), at: 0, out: String::with_capacity(text.len()), lang, odd: false };
    l.run(None);
    let lines: Vec<String> = l.out.lines().map(String::from).collect();
    if l.odd || lines.len() != text.lines().count() {
        return whole();
    }
    lines
}

struct Lexer {
    src: Vec<char>,
    at: usize,
    out: String,
    lang: &'static str,
    /// It ended inside something: not to be trusted.
    odd: bool,
}

impl Lexer {
    fn is(&self, s: &str) -> bool {
        s.chars().enumerate().all(|(i, c)| self.src.get(self.at + i) == Some(&c))
    }

    /// Takes `n` characters, as they are or blank (lines stay lines).
    fn take(&mut self, n: usize, keep: bool) {
        for _ in 0..n {
            let Some(&c) = self.src.get(self.at) else { return };
            self.out.push(if keep || c == '\n' { c } else { ' ' });
            self.at += 1;
        }
    }

    /// Code, up to the `end` that closes it (of a `${…}`) or the end of the file.
    fn run(&mut self, end: Option<char>) {
        let hash = matches!(self.lang, "python" | "ruby");
        let slash = !hash;
        let mut depth = 0;
        while let Some(&c) = self.src.get(self.at) {
            let last = self.out.trim_end_matches([' ', '\t']).chars().next_back();
            if let Some(e) = end {
                let open = if e == '}' { '{' } else { '(' };
                if c == open {
                    depth += 1;
                } else if c == e {
                    if depth == 0 {
                        return;
                    }
                    depth -= 1;
                }
            }
            // (`https://…` in a page's own text isn't a comment.)
            if (slash && self.is("//") && last != Some(':')) || (hash && c == '#') || (self.lang == "php" && c == '#' && !self.is("#[")) {
                let n = self.src[self.at..].iter().take_while(|c| **c != '\n').count();
                self.take(n, false);
            } else if slash && self.is("/*") {
                let nests = matches!(self.lang, "rust" | "jvm" | "apple");
                let mut open = 0;
                loop {
                    if self.at >= self.src.len() {
                        self.odd = true;
                        return;
                    }
                    if self.is("*/") {
                        open -= 1;
                        self.take(2, false);
                        if open <= 0 || !nests {
                            break;
                        }
                    } else if self.is("/*") {
                        open += 1;
                        self.take(2, false);
                    } else {
                        self.take(1, false);
                    }
                }
            } else if self.lang == "js" && c == '/' && last.is_none_or(|l| "(,=:[!&|?{};\n".contains(l)) {
                // A pattern: its quotes are none.
                let (mut n, mut set, mut escaped) = (0, false, false);
                while let Some(&c) = self.src.get(self.at + 1 + n).filter(|c| **c != '\n') {
                    if c == '/' && !set && !escaped {
                        break;
                    }
                    set = if escaped { set } else { (set || c == '[') && c != ']' };
                    escaped = c == '\\' && !escaped;
                    n += 1;
                }
                self.take(n + 1, true);
            } else if self.lang == "rust" && c == 'r' && !last.is_some_and(is_ident_char) && self.src[self.at + 1..].iter().find(|c| **c != '#') == Some(&'"') {
                let hashes = self.src[self.at + 1..].iter().take_while(|c| **c == '#').count();
                self.take(1 + hashes, true);
                self.string("\"", &format!("\"{}", "#".repeat(hashes)), false, true);
            } else if matches!(c, '"' | '\'' | '`') {
                self.quote(c);
            } else {
                self.take(1, true);
            }
        }
        self.odd |= end.is_some();
    }

    fn quote(&mut self, c: char) {
        let triple: String = std::iter::repeat_n(c, 3).collect();
        if c != '`' && matches!(self.lang, "python" | "jvm" | "apple" | "dart" | "csharp") && self.is(&triple) {
            return self.string(&triple, &triple, self.lang != "jvm", true);
        }
        // One letter (`'"'`), or a lifetime (`'a`).
        if c == '\'' && matches!(self.lang, "rust" | "jvm" | "go" | "csharp") {
            let n = if self.src.get(self.at + 1) == Some(&'\\') { self.src[self.at + 2..].iter().take(10).position(|c| *c == '\'').map(|i| i.max(1) + 3) } else { (self.src.get(self.at + 2) == Some(&'\'')).then_some(3) };
            return self.take(n.unwrap_or(1), n.is_none());
        }
        if c == '`' && !matches!(self.lang, "js" | "go") {
            return self.take(1, true);
        }
        let lines = c == '`' || self.lang == "rust" || (self.lang == "php");
        self.string(&c.to_string(), &c.to_string(), !(c == '`' && self.lang == "go"), lines);
    }

    /// A string from `open` to `close`. One that isn't closed (on its line, unless it may have `lines`) is none: an apostrophe.
    fn string(&mut self, open: &str, close: &str, escapes: bool, lines: bool) {
        let start = self.at + open.chars().count();
        let shut: Vec<char> = close.chars().collect();
        let mut i = start;
        let mut inner = vec![];
        let template = self.lang == "js" && open == "`";
        loop {
            match self.src.get(i) {
                None => return self.take(1, true),
                Some('\n') if !lines => return self.take(1, true),
                Some('\\') if escapes && !(self.lang == "apple" && self.src.get(i + 1) == Some(&'(')) => i += 2,
                // The code in it, whatever quotes that has.
                Some('$') if (template || matches!(self.lang, "jvm" | "dart")) && self.src.get(i + 1) == Some(&'{') => {
                    let mut l = Lexer { src: self.src[i + 2..].to_vec(), at: 0, out: String::new(), lang: self.lang, odd: false };
                    l.run(Some('}'));
                    if l.odd {
                        return self.take(1, true);
                    }
                    inner.push((i + 2, l.at, l.out));
                    i += 2 + inner.last().map_or(0, |x| x.1);
                }
                Some(_) if self.src[i..].starts_with(&shut) => break,
                Some(_) => i += 1,
            }
        }
        let said: String = self.src[start..i].iter().collect();
        let word = !said.contains(char::is_whitespace);
        let line: String = self.out.rsplit('\n').next().unwrap_or("").into();
        let keep = word && match self.lang {
            "js" | "python" | "ruby" | "php" | "dart" | "apple" => true,
            // `#[serde(default = "crate::cart::total")]`.
            "rust" => said.contains("::") || line.contains("#[") || line.trim_start().starts_with("default"),
            "jvm" | "csharp" => said.contains('.'),
            _ => false,
        };
        self.take(start - self.at, true);
        while self.at < i {
            if let Some((_, n, code)) = inner.iter().find(|x| x.0 == self.at) {
                self.out.push_str(code);
                self.at += n;
                continue;
            }
            if keep {
                self.take(1, true);
                continue;
            }
            // In a sentence: `{total}` and `\(total)` where the language has them, `$total`, and a call.
            let c = self.src[self.at];
            let rest = &self.src[self.at..i];
            let to = |e: char| rest.iter().position(|c| *c == e).map(|n| n + 1);
            let part = match c {
                '{' if matches!(self.lang, "python" | "ruby" | "php" | "csharp" | "js") => to('}'),
                '\\' if self.lang == "apple" && rest.get(1) == Some(&'(') => to(')'),
                '$' if matches!(self.lang, "jvm" | "php" | "dart") => Some(1 + rest[1..].iter().take_while(|c| is_ident_char(**c)).count()),
                c if is_ident_char(c) => {
                    let n = rest.iter().take_while(|c| is_ident_char(**c)).count();
                    if rest.get(n) == Some(&'(') && !matches!(self.lang, "rust" | "go") {
                        Some(n)
                    } else {
                        self.take(n, false);
                        continue;
                    }
                }
                _ => None,
            };
            match part {
                Some(n) => self.take(n, true),
                None => self.take(1, false),
            }
        }
        self.take(shut.len(), true);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::impact::tests::repo;
    use crate::impact::{parse_diff, scan};

    fn root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!("tower-reach-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        root
    }

    /// A diff that takes these lines out of files, and puts others in.
    fn diff(files: &[(&str, &[&str], &[&str])]) -> String {
        files
            .iter()
            .map(|(f, out, new)| {
                let lines = |sign: &str, l: &[&str]| l.iter().map(|l| format!("{sign}{l}\n")).collect::<String>();
                format!("diff --git a/{f} b/{f}\n--- a/{f}\n+++ b/{f}\n@@ -1 +1 @@\n{}{}", lines("-", out), lines("+", new))
            })
            .collect()
    }

    /// Who uses what the diff changes, as "name repo file:line".
    fn uses(root: &Path, pr: &str, diff: &str) -> Vec<String> {
        scan(&parse_diff(diff), pr, &[root.to_path_buf()]).dependents.iter().map(|d| format!("{} {} {}:{}", d.uses, d.repo, d.file, d.line)).collect()
    }

    /// 22 Dec: a round's merge card said "removes left, used by … index.css:15 and 7 more". A program
    /// that exports nothing, whose removed names are also words of a stylesheet, a sentence, a comment.
    #[test]
    fn a_program_that_exports_nothing_breaks_no_stylesheet_and_no_sentence() {
        let r = root("words");
        repo(
            &r,
            "till",
            &[
                ("Cargo.toml", "[package]\nname = \"till\"\n"),
                ("src/main.rs", "mod cards;\nmod queue;\n"),
                ("src/cards.rs", "pub fn left(id: &str, by: &str) {}\npub fn typed(id: &str) {}\n"),
                ("src/queue.rs", "/// What is left of the queue.\nfn wait(typed_in: usize) {\n    let typed = || h.sent.lock().unwrap().clone();\n    assert_eq!(typed().len(), 1, \"one card left: {:?}\", typed());\n    let left = 4;\n    row.left(px(2.0));\n}\n"),
                ("docs/till.html", "<p>What is left over goes to the next day.</p>\n"),
            ],
        );
        repo(&r, "shop-web", &[("package.json", "{\"name\": \"shop-web\"}"), ("src/index.css", ".cart {\n  left: 16px;\n}\n"), ("src/copy/en.json", "{\"stock\": \"Only two left\"}\n"), (".gitignore", "# what is left over\n"), ("src/pos.ts", "export const pos = { left: left(4) };\n")]);
        let gone = diff(&[("src/cards.rs", &["pub fn left(id: &str, by: &str) {", "pub fn typed(id: &str) {"], &["pub fn typed(id: &str, now: u64) {"])]);
        assert_eq!(uses(&r, "acme/till", &gone), Vec::<String>::new());
    }

    #[test]
    fn another_repo_uses_it_only_when_it_can_get_at_it() {
        let r = root("repos");
        repo(&r, "money", &[("package.json", "{\"name\": \"@shop/money\", \"author\": {\"name\": \"shop-team\"}}"), ("src/total.ts", "export function formatTotal(cents: number) {}\n")]);
        // It has the package; it names the repo in a workflow; it builds from the folder beside it.
        repo(&r, "web", &[("package.json", "{\"dependencies\": {\"@shop/money\": \"^2\"}}"), ("src/cart.ts", "import { formatTotal } from '@shop/money';\nformatTotal(3);\n")]);
        repo(&r, "tools", &[(".github/workflows/ci.yml", "steps:\n  - uses: acme/money@v2\n"), ("run.mjs", "await formatTotal(3);\n")]);
        repo(&r, "copy", &[("build.mjs", "cp('../money/src/total.ts');\n"), ("use.mjs", "formatTotal(1);\n")]);
        // It has a function of that name, and no way to the other's; it only talks about the repo, or has a folder of that name; it is a fork, with the same package.
        repo(&r, "blog", &[("package.json", "{\n  \"name\": \"blog\",\n  \"description\": \"like @shop/money, with posts\"\n}\n"), ("a.ts", "// The totals look like acme/money's.\nimport { formatTotal } from '../money/total';\nformatTotal(1);\n"), ("money/total.ts", "export const x = 1;\n")]);
        repo(&r, "fork", &[("package.json", "{\"name\": \"@shop/money\"}"), ("src/a.ts", "import { formatTotal } from '@shop/money';\n")]);
        let gone = diff(&[("src/total.ts", &["export function formatTotal(cents: number) {"], &[])]);
        assert_eq!(uses(&r, "acme/money", &gone), ["formatTotal copy use.mjs:1", "formatTotal tools run.mjs:1", "formatTotal web src/cart.ts:1", "formatTotal web src/cart.ts:2"]);
        // The PR's repo isn't here: nobody knows what it is called, and every use stays.
        std::fs::remove_dir_all(r.join("money")).unwrap();
        assert!(uses(&r, "acme/money", &gone).iter().any(|u| u.starts_with("formatTotal blog")));
        // A page's global is there for any repo that loads the page.
        let r = root("global");
        repo(&r, "widget", &[("package.json", "{\"name\": \"widget\"}"), ("src/w.ts", "export function openChat() {}\n")]);
        repo(&r, "site", &[("a.js", "window.openChat();\nopenChat();\n")]);
        assert_eq!(uses(&r, "acme/widget", &diff(&[("src/w.ts", &["export function openChat() {"], &[])])), ["openChat site a.js:1"]);
    }

    #[test]
    fn in_its_own_repo_a_script_uses_it_when_it_loads_the_file_it_is_in() {
        let r = root("js");
        repo(
            &r,
            "shop",
            &[
                ("package.json", "{\"name\": \"shop\"}"),
                ("src/cart/sums.ts", "export function total(cart: Cart) {}\n"),
                ("src/other/sums.ts", "export function total(day: Day) {}\n"),
                ("src/cart/index.ts", "export * from './sums';\n"),
                ("src/lib/all.ts", "import { total } from '../cart/sums';\nexport { total };\n"),
                // Uses.
                ("src/a.ts", "import {\n  other,\n  total as sum,\n} from './cart/sums.js';\n"),
                ("src/b.tsx", "import { total } from '@/cart';\nexport const B = () => <b>Don't {total(cart)} it's</b>;\n"),
                ("src/c.ts", "import * as cart from './cart/sums';\ncart.total(x); // total\n"),
                ("src/d.ts", "import { total } from './lib/all';\n"),
                ("test/e.test.mjs", "mock({ '@/cart/sums': { total: () => 1 } });\n"),
                ("test/f.test.mjs", "const { total } = await import('../src/cart/sums.ts');\nit('counts', () => `the total is ${total(cart)}`);\n"),
                ("serverless.yml", "functions:\n  sum:\n    handler: dist/cart/sums.total\n"),
                // None: another's, its own, a word, a key.
                ("src/g.ts", "import { total } from './other/sums';\ntotal(day);\n"),
                ("src/h.ts", "const total = 3;\nshow({ total });\n"),
                ("src/i.ts", "import { total } from 'lodash';\n"),
                ("src/j.ts", "import { other } from './cart/sums';\n/* total\n total */\nsay('the total is');\n"),
                ("src/en.json", "{\"total\": \"Total\"}\n"),
                ("other.yml", "handler: dist/other/day.total\n"),
            ],
        );
        let gone = diff(&[("src/cart/sums.ts", &["export function total(cart: Cart) {"], &[])]);
        assert_eq!(
            uses(&r, "acme/shop", &gone),
            ["serverless.yml:3", "src/a.ts:3", "src/b.tsx:1", "src/b.tsx:2", "src/c.ts:2", "src/d.ts:1", "src/lib/all.ts:1", "src/lib/all.ts:2"].map(|u| format!("total shop {u}")),
            "(the first eight)"
        );
        // The tests that stand in for it, or load it: past the eight a card has.
        for f in ["src/a.ts", "src/b.tsx", "src/c.ts", "src/d.ts", "src/lib/all.ts", "serverless.yml"] {
            std::fs::write(r.join("shop").join(f), "").unwrap();
        }
        assert_eq!(uses(&r, "acme/shop", &gone), ["test/e.test.mjs:1", "test/f.test.mjs:1", "test/f.test.mjs:2"].map(|u| format!("total shop {u}")));
    }

    #[test]
    fn in_rust_a_path_an_import_and_the_arguments_say_whose_it_is() {
        let r = root("rust");
        repo(
            &r,
            "till",
            &[
                ("Cargo.toml", "[package]\nname = \"till\"\n"),
                ("src/fixes.rs", "pub struct Fix;\nimpl Fix {\n    pub fn new(a: u8) -> Fix { Fix }\n    pub fn wait(&mut self, hold: Hold, now: u64) {}\n}\npub fn ask(pr: &Pr) -> String { String::new() }\npub enum Win { A }\n"),
                ("src/describe.rs", "pub fn ask(pr: &Pr) -> String {}\nfn b() { ask(&pr); }\n"),
                ("src/mac.rs", "pub struct Win;\n"),
                // Uses.
                ("src/a.rs", "fn a() {\n    crate::fixes::ask(&pr);\n    let f = Fix::new(3);\n    f.wait(hold, now());\n    f.wait(\n        hold, 3);\n}\n"),
                ("src/b.rs", "use crate::{\n    describe,\n    fixes::{self, ask, Win as W},\n};\nfn b() {\n    prs.map(ask);\n    #[serde(default = \"crate::fixes::ask\")]\n}\n"),
                ("src/c.rs", "use crate::fixes as repairs;\nfn c() { repairs::ask(&pr) }\n"),
                // None.
                ("src/d.rs", "use crate::mac::Win;\nfn d(w: Win) {\n    describe::ask(&pr);\n    let v = Vec::<u8>::new();\n    Box::new(4) as Box<dyn Read>;\n    child.wait();\n    j.wait = 3;\n    let ask = 'a';\n    say(\"ask ask() {ask}\");\n}\n"),
            ],
        );
        let change = diff(&[(
            "src/fixes.rs",
            &["    pub fn new(a: u8) -> Fix { Fix }", "    pub fn wait(&mut self, hold: Hold, now: u64) {}", "pub fn ask(pr: &Pr) -> String { String::new() }", "pub enum Win { A }"],
            &["    pub fn new(a: u8, b: u8) -> Fix { Fix }", "    pub fn wait(&mut self, mut hold: Hold, now: u64) {}", "pub fn ask(pr: &Pr, me: &str) -> String { String::new() }"],
        )]);
        assert_eq!(
            uses(&r, "acme/till", &change),
            ["ask till src/a.rs:2", "new till src/a.rs:3", "wait till src/a.rs:4", "wait till src/a.rs:5", "ask till src/b.rs:3", "Win till src/b.rs:3", "ask till src/b.rs:6", "ask till src/b.rs:7", "ask till src/c.rs:2"]
        );
    }

    #[test]
    fn in_kotlin_python_and_go_a_package_and_an_import_say_whose_it_is() {
        let r = root("others");
        repo(
            &r,
            "phone",
            &[
                ("app/ui/Card.kt", "package dev.shop.ui\n\nobject CardModel {\n    fun line(c: Card): String = \"\"\n}\nfun still(m: Modifier) {}\n"),
                ("app/ui/Plan.kt", "package dev.shop.ui\n\nobject PlanModel {\n    fun line(p: Plan): String = \"\"\n}\n"),
                // Uses.
                ("app/ui/A.kt", "package dev.shop.ui\n\nval a = CardModel.line(card)\nval b = still(m)\nval c = \"now: ${still(m)}\"\n"),
                ("app/data/B.kt", "package dev.shop.data\n\nimport dev.shop.ui.CardModel\nimport dev.shop.ui.still\n\nval b = CardModel.line(card)\n"),
                ("res/layout.xml", "<dev.shop.ui.still/>\n"),
                // None.
                ("app/ui/C.kt", "package dev.shop.ui\n\nval c = PlanModel.line(plan)\nval line = 3\n/** Its line, still open. */\nval d = text(\"it is still open\", line = 4)\n"),
                ("app/data/D.kt", "package dev.shop.data\n\nval d = still(m)\n"),
                ("res/words.xml", "<string>still open</string>\n"),
            ],
        );
        let change = diff(&[("app/ui/Card.kt", &["    fun line(c: Card): String = \"\"", "fun still(m: Modifier) {}"], &["    fun line(c: Card, now: Long): String = \"\"", "fun still(m: Modifier, on: Boolean) {}"])]);
        assert_eq!(
            uses(&r, "acme/phone", &change),
            ["still phone app/data/B.kt:4", "line phone app/data/B.kt:6", "line phone app/ui/A.kt:3", "still phone app/ui/A.kt:4", "still phone app/ui/A.kt:5", "still phone res/layout.xml:1"]
        );
        let r = root("py-go");
        repo(&r, "jobs", &[("shop/totals.py", "def total(cart):\n    pass\n"), ("a.py", "from shop.totals import (\n    total,\n)\nprint(f\"it is {total(cart)}\")\n"), ("b.py", "total = 3  # total\n\"\"\"\ntotal\n\"\"\"\n")]);
        assert_eq!(uses(&r, "acme/jobs", &diff(&[("shop/totals.py", &["def total(cart):"], &[])])), ["total jobs a.py:2", "total jobs a.py:4"]);
        let r = root("go");
        repo(
            &r,
            "api",
            &[
                ("go.mod", "module example.com/api\n"),
                ("cart/total.go", "package cart\n\nfunc Total(c Cart) int { return 0 }\n"),
                ("cart/more.go", "package cart\n\nvar t = Total(c)\n"),
                ("web/a.go", "package web\n\nimport \"example.com/api/cart\"\n\nvar t = cart.Total(c)\n"),
                ("day/b.go", "package day\n\nfunc b() { x.Total = 3; Total(1) }\n"),
            ],
        );
        assert_eq!(uses(&r, "acme/api", &diff(&[("cart/total.go", &["func Total(c Cart) int { return 0 }"], &[])])), ["Total api cart/more.go:3", "Total api web/a.go:5"]);
    }

    /// One name changed in two files: a use of either is one.
    #[test]
    fn a_name_changed_in_two_files_is_used_where_either_is() {
        let r = root("two");
        repo(&r, "phone", &[("a/Client.kt", "package a\nclass Client {\n    fun merge(x: Int) {}\n}\n"), ("b/Session.kt", "package b\nobject Session {\n    fun merge(x: Int) {}\n}\n"), ("b/T.kt", "package b\nval t = Session.merge(3)\n")]);
        let line = "    fun merge(x: Int) {}";
        let new = "    fun merge(x: Int, y: Int) {}";
        assert_eq!(uses(&r, "acme/phone", &diff(&[("a/Client.kt", &[line], &[new]), ("b/Session.kt", &[line], &[new])])), ["merge phone b/T.kt:2"]);
        // Each `new` against its own file's, not the diff's first.
        let new = |f: &str, a: &str| (f.to_string(), a.to_string());
        let (a, b) = (new("src/a.rs", "pub fn new(a: u8) -> A {"), new("src/b.rs", "pub fn new(b: u8, c: u8) -> B {"));
        let d = diff(&[(&a.0, &[&a.1], &[&a.1]), (&b.0, &[&b.1], &[&b.1])]);
        assert!(crate::impact::things(&parse_diff(&d)).is_empty());
        // What is added to a type isn't the type.
        assert_eq!(crate::impact::definition("fun Modifier.still(on: Boolean) = this"), Some(("function", "still".into())));
    }

    #[test]
    fn code_is_kept_and_words_are_not() {
        let has = |lang: &'static str, text: &str, line: usize| uses_word(&code_lines(Some(lang), text)[line], "total");
        // Code, whatever stands around it.
        for (lang, text, line) in [
            ("js", "const a = `sum: ${b ? `x ${total(c)}` : \"y\"}`;", 0),
            ("js", "<p>Don't {total(c)} it's</p>", 0),
            ("js", "a.replace(/[\"'/]/g, ''); total(c); // x", 0),
            ("js", "a.replace(/\\/*/, ''); total(c)", 0),
            ("js", "<a href={x}>http://shop.test {total}</a>", 0),
            ("js", "el.innerHTML = '<b onclick=\"total(3)\">go now</b>'", 0),
            ("js", "/* open\nconst a = total(3)", 1),
            ("js", "mock['total']", 0),
            ("rust", "fn a<'a>(x: &'a str) { total('\"', b'\\'') }", 0),
            ("rust", "let a = r#\"it \"is\"\"#; total(3)", 0),
            ("rust", "let a = \"two\nlines\"; total(3)", 1),
            ("rust", "/* a /* b */ c */ total(3)", 0),
            ("jvm", "val a = \"it is ${total(c)} now\"", 0),
            ("python", "a = f\"it is {total} now\"", 0),
            ("apple", "let a = \"it is \\(total(c)) now\"", 0),
            ("go", "a := `x \" y`; total(3)", 0),
        ] {
            assert!(has(lang, text, line), "{lang}: {text}");
        }
        // Words.
        for (lang, text, line) in [
            ("js", "a(); // total(3)", 0),
            ("js", "/* a\n total\n*/ b()", 1),
            ("js", "say(\"the total is\", 'a total')", 0),
            ("js", "say(`the\n total\n is ${x}`)", 1),
            ("rust", "say(\"total\")", 0),
            ("rust", "//! total", 0),
            ("jvm", "/** the [total] */", 0),
            ("jvm", "say(\"\"\"the\ntotal\n\"\"\")", 1),
            ("python", "a = 1  # total", 0),
            ("go", "say(\"total\")", 0),
        ] {
            assert!(!has(lang, text, line), "{lang}: {text}");
        }
    }
}
