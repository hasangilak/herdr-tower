//! A git worktree per space and repo, and a dev port per session.
//!
//! A session the tower opens for a space that isn't standing (`tower
//! launch`, `tower start --space …`, a dispatch into a space) doesn't work
//! in the repo's own checkout: it gets a worktree of it,
//! `<repo>/../.tower-worktrees/<space-folder>/<repo-name>`, on a branch
//! `<space-folder>/<repo-name>` made from the repo's HEAD (`folder`: the
//! space's slug, or for a very long name a short slug of its last part and
//! a hash, so the branch stays far under GitHub's 255-byte limit). Two spaces working
//! on one repo never edit the same files, and closing a space can take its
//! worktrees away again (`remove`: only a clean one; a branch is never
//! deleted). A worktree or branch that is there already is used as it is.
//!
//! A fresh worktree has none of the repo's untracked files, and a dev server
//! needs its `.env*`: the repo's untracked top-level `.env*` files are
//! copied over. Each session also gets a dev port of its own from `[spaces]
//! port_range`, not handed out twice among live sessions.
//!
//! What a session was given is kept on its terminal, as Herdr labels
//! (`tower.worktree`, `tower.branch`, `tower.repo`, `tower.port`): they live
//! and end with the terminal, whether or not the voice runs.
//!
//! A space the tower makes for sessions in worktrees starts with a tab of
//! its own (`home_of`): a shell in `.tower-worktrees/<space-slug>/`, beside
//! its worktrees. Herdr's sidebar places a space by its first terminal's
//! folder, and nests one whose folder is a worktree under the space that
//! holds the repo's own checkout; the home tab, in no checkout, keeps the
//! space a space of its own.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::hc;

/// The folder beside a repo that holds the tower's worktrees of it.
pub const DIR: &str = ".tower-worktrees";

pub const LABEL_WORKTREE: &str = "tower.worktree";
pub const LABEL_BRANCH: &str = "tower.branch";
pub const LABEL_REPO: &str = "tower.repo";
pub const LABEL_PORT: &str = "tower.port";

/// A space's name as a folder and a branch prefix: lower-case, `a-z 0-9 - _`,
/// every run of anything else one dash ("B2C support" is `b2c-support`).
pub fn slug(space: &str) -> String {
    let mut out = String::new();
    for c in space.trim().chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() || c == '_' {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let out = out.trim_matches('-').to_string();
    if !out.is_empty() {
        return out;
    }
    // A name with none of those letters: still its own folder.
    format!("space-{:04x}", fnv(space.trim()) & 0xffff)
}

/// FNV-1a: the same short hash of a name on every call and every build.
pub fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf29ce484222325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100000001b3))
}

/// Past this many characters a space's slug, or a repo's name, is too long
/// for a branch: each part of `<space-folder>/<repo-name>` is cut to it,
/// so a branch is at most about 130 characters (GitHub takes 255 bytes).
pub const MAX_PART: usize = 64;
/// The longest ref name GitHub takes, in bytes (`refs/heads/…` counted).
const GITHUB_REF_MAX: usize = 255;
/// The words kept of a long name's last part, before its hash.
const SHORT_WORDS: usize = 40;

/// `text` cut to at most `max` characters at a dash, then a dash and a
/// 6-digit hash of `whole` (what tells two such names apart).
fn shortened(text: &str, max: usize, whole: &str) -> String {
    let mut cut: String = text.chars().take(max).collect();
    if text.chars().count() > max {
        if let Some(i) = cut.rfind('-').filter(|i| *i >= max / 2) {
            cut.truncate(i);
        }
    }
    let cut = cut.trim_matches(|c| c == '-' || c == '.' || c == '_');
    let cut = cut.strip_suffix(".lock").unwrap_or(cut);
    format!("{}{}{:06x}", cut, if cut.is_empty() { "" } else { "-" }, fnv(whole.trim()) & 0xff_ffff)
}

/// A space's worktree folder and branch prefix: its slug, as it always
/// was, while that is at most `MAX_PART` long. A longer name (a bug space
/// found in a bug space found in another, "shop › bug-a › bug-b › …")
/// gives a short slug of its last part and a hash of the whole name
/// ("bug-b-3fa29c"): readable, its own, and a branch GitHub takes.
/// (`slug` stays the space's whole slug: its tower's name is made of it.)
pub fn folder(space: &str) -> String {
    let whole = slug(space);
    if whole.chars().count() <= MAX_PART {
        return whole;
    }
    let last = space.rsplit(crate::findings::FORK_MARK).find(|p| !p.trim().is_empty()).unwrap_or(space);
    // The hash of the slug: a name typed in other case or spacing is the same space.
    shortened(&slug(last), SHORT_WORDS, &whole)
}

/// The folders a space's worktrees may be in: `folder`'s, and the whole
/// slug's when that differs (worktrees made before names were cut).
pub fn folders(space: &str) -> Vec<String> {
    let (now, before) = (folder(space), slug(space));
    if now == before { vec![now] } else { vec![now, before] }
}

/// A repo's folder name as the last part of a branch name.
fn branch_part(name: &str) -> String {
    let s: String = name.chars().map(|c| if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') { c } else { '-' }).collect();
    let s = s.trim_matches(|c| c == '.' || c == '-').trim_end_matches(".lock").to_string();
    let s = if s.is_empty() { "repo".to_string() } else { s };
    if s.chars().count() <= MAX_PART { s } else { shortened(&s, SHORT_WORDS, name) }
}

/// A worktree the tower made (or would make) for a space.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Place {
    /// The repo's own checkout.
    pub repo: String,
    /// The worktree's folder.
    pub path: String,
    pub branch: String,
}

/// Where a space's worktree of `repo` (its top folder) is, and its branch.
pub fn place(repo: &Path, space: &str) -> Place {
    place_in(repo, &folder(space))
}

/// As `place`, in the space's folder `folder`.
fn place_in(repo: &Path, folder: &str) -> Place {
    let name = repo.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "repo".into());
    let path = repo.parent().unwrap_or(repo).join(DIR).join(folder).join(&name);
    Place { repo: repo.to_string_lossy().into_owned(), path: path.to_string_lossy().into_owned(), branch: format!("{folder}/{}", branch_part(&name)) }
}

/// The space's worktree of `repo` as it is to be used, and what a new
/// branch of it starts from (None: the repo's HEAD). One made before names
/// were cut (in the whole slug's folder) is kept where it is, on the branch
/// it is on. A branch of that time whose worktree is gone is used again
/// (it may have its PR open) while GitHub takes it; one too long for
/// GitHub stays as it is, and the new, short branch starts from it, so its
/// work goes on, pushable. Else `place`.
fn place_now(repo: &Path, space: &str) -> (Place, Option<String>) {
    let new = place(repo, space);
    let whole = slug(space);
    if whole == folder(space) {
        return (new, None);
    }
    let old = place_in(repo, &whole);
    let path = Path::new(&old.path);
    if path.exists() {
        let branch = current_branch(path).unwrap_or(old.branch.clone());
        return (Place { branch, ..old }, None);
    }
    if branch_exists(repo, &new.branch) || !branch_exists(repo, &old.branch) {
        return (new, None);
    }
    if format!("refs/heads/{}", old.branch).len() <= GITHUB_REF_MAX {
        return (Place { branch: old.branch, ..new }, None);
    }
    (new, Some(old.branch))
}

/// The home tab of a space the tower makes (see the module's notes): its
/// label, and the folder it opens in for a session in the worktree
/// `place` (`…/.tower-worktrees/<space-slug>/`). None: not one of the
/// tower's worktrees, or the folder isn't there.
pub const LABEL_HOME: &str = "tower.role=home";

pub fn home_of(worktree: &str) -> Option<String> {
    let (_, top) = repo_of(Path::new(worktree))?;
    let home = top.parent()?;
    home.is_dir().then(|| home.to_string_lossy().into_owned())
}

/// A folder inside one of the tower's worktrees: the repo it is a worktree
/// of, and the worktree's own top folder (`…/.tower-worktrees/<slug>/<name>`).
pub fn repo_of(folder: &Path) -> Option<(PathBuf, PathBuf)> {
    let parts: Vec<_> = folder.components().collect();
    let i = parts.iter().position(|c| c.as_os_str() == DIR)?;
    let name = parts.get(i + 2)?;
    let root: PathBuf = parts[..i].iter().collect();
    let top: PathBuf = parts[..=i + 2].iter().collect();
    Some((root.join(name), top))
}

fn git(dir: &Path, args: &[&str]) -> Result<hc::Output> {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(dir).args(args);
    hc::output_within(cmd, &format!("git {}", args.first().copied().unwrap_or("")), Duration::from_secs(120))
}

/// The top folder of the git checkout `folder` is in (None: not in one).
pub fn toplevel(folder: &Path) -> Option<PathBuf> {
    if !folder.is_dir() {
        return None;
    }
    let out = git(folder, &["rev-parse", "--show-toplevel"]).ok()?;
    let top = out.stdout.trim();
    (out.code == 0 && !top.is_empty()).then(|| PathBuf::from(top))
}

/// A session's place in a space's worktree.
#[derive(Debug, Clone, PartialEq)]
pub struct Made {
    pub place: Place,
    /// Made now (false: it was there already and is used as it is).
    pub fresh: bool,
    /// Its branch was made with it (not there before).
    pub branch_made: bool,
    /// The `.env*` files copied from the repo.
    pub copied: Vec<String>,
    /// The folder the session starts in: the worktree, or the same folder
    /// inside it when it was asked for one inside the repo.
    pub cwd: String,
}

/// The worktree of `folder`'s repo for `space`, made unless it is there.
/// None: `folder` isn't in a git checkout, and is used as it is.
pub fn ensure(folder: &Path, space: &str) -> Result<Option<Made>> {
    let Some(top) = toplevel(folder) else { return Ok(None) };
    // Asked for a folder that is one of the tower's worktrees already: that one.
    if let Some((repo, wt)) = repo_of(&top) {
        let branch = current_branch(&wt).unwrap_or_default();
        let place = Place { repo: repo.to_string_lossy().into_owned(), path: wt.to_string_lossy().into_owned(), branch };
        return Ok(Some(Made { place, fresh: false, branch_made: false, copied: vec![], cwd: folder.to_string_lossy().into_owned() }));
    }
    let (place, from) = place_now(&top, space);
    let path = PathBuf::from(&place.path);
    let branch_made = !path.exists() && !branch_exists(&top, &place.branch);
    let fresh = if path.exists() {
        if toplevel(&path).as_deref().map(canon) != Some(canon(&path)) {
            bail!("{} is there already and isn't a git worktree", path.display());
        }
        false
    } else {
        add_from(&top, &place, from.as_deref())?;
        true
    };
    let copied = if fresh { copy_env(&top, &path) } else { vec![] };
    // The same folder inside the worktree as inside the repo.
    let sub = canon(folder).strip_prefix(canon(&top)).map(Path::to_path_buf).unwrap_or_default();
    let cwd = if sub.as_os_str().is_empty() || !path.join(&sub).is_dir() { path.clone() } else { path.join(sub) };
    Ok(Some(Made { place, fresh, branch_made, copied, cwd: cwd.to_string_lossy().into_owned() }))
}

fn canon(p: &Path) -> PathBuf {
    std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf())
}

fn current_branch(wt: &Path) -> Option<String> {
    let out = git(wt, &["rev-parse", "--abbrev-ref", "HEAD"]).ok()?;
    let b = out.stdout.trim();
    (out.code == 0 && !b.is_empty() && b != "HEAD").then(|| b.to_string())
}

fn branch_exists(repo: &Path, branch: &str) -> bool {
    git(repo, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_ok_and(|o| o.code == 0)
}

/// `git worktree add`: on the branch when it exists, else on a new one from
/// HEAD. (`tower dispatch` makes a task's own worktree with it too.)
pub fn add(repo: &Path, place: &Place) -> Result<()> {
    add_from(repo, place, None)
}

/// As `add`, a new branch starting from `from` (None: HEAD).
fn add_from(repo: &Path, place: &Place, from: Option<&str>) -> Result<()> {
    let path = Path::new(&place.path);
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        // The folder ignores itself, should the repo's parent be a checkout too.
        if let Some(root) = dir.parent().filter(|r| r.file_name().is_some_and(|n| n == DIR)) {
            let ignore = root.join(".gitignore");
            if !ignore.exists() {
                let _ = crate::save::whole(ignore, "*\n");
            }
        }
    }
    let run = || -> Result<hc::Output> {
        if branch_exists(repo, &place.branch) {
            git(repo, &["worktree", "add", &place.path, &place.branch])
        } else {
            let mut args = vec!["worktree", "add", "-b", &place.branch, &place.path];
            args.extend(from);
            git(repo, &args)
        }
    };
    let mut out = run()?;
    if out.code != 0 {
        // A worktree whose folder was deleted by hand is still on git's list.
        let _ = git(repo, &["worktree", "prune"]);
        out = run()?;
    }
    if out.code != 0 {
        bail!("git worktree add in {}: {}", repo.display(), out.stderr.trim());
    }
    Ok(())
}

// ---- a reviewer's checkout (`crate::reviews`) ----

/// The commit `rev` is in `repo` (its objects: a worktree's are its repo's).
fn has_commit(repo: &Path, rev: &str) -> bool {
    !rev.is_empty() && git(repo, &["cat-file", "-e", &format!("{rev}^{{commit}}")]).is_ok_and(|o| o.code == 0)
}

/// A remote of `repo` that is the GitHub repo `slug` (`owner/name`).
fn remote_for(repo: &Path, slug: &str) -> Option<String> {
    let out = git(repo, &["remote", "-v"]).ok()?;
    let want = slug.to_lowercase();
    out.stdout.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let (name, url) = (parts.next()?, parts.next()?.to_lowercase());
        let path = url.trim_end_matches('/').trim_end_matches(".git").to_string();
        (path.ends_with(&format!("/{want}")) || path.ends_with(&format!(":{want}"))).then(|| name.to_string())
    })
}

/// How deep under a root a clone is looked for (`clones_of`).
const CLONE_DEPTH: usize = 4;

/// The clones of the GitHub repo `slug` (`owner/name`) under `roots`, the
/// best to check out `sha` from first: one that has that commit, then one
/// whose `origin` it is, then by path. Known by their remotes, never by
/// their folder's name (a clone may be called anything, and another repo may
/// have the name). A clone inside another repo's folder counts; a worktree
/// (its `.git` is a file) is its repo's. It asks git about every clone there
/// (a second for fifty).
pub fn clones_of(slug: &str, sha: &str, roots: &[PathBuf]) -> Vec<PathBuf> {
    fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        if dir.join(".git").is_dir() {
            out.push(dir.to_path_buf());
        }
        if depth == 0 {
            return;
        }
        let Ok(rd) = std::fs::read_dir(dir) else { return };
        // Never through a link: a clone is found where it is.
        for e in rd.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())) {
            if !crate::impact::never_holds_repos(&e.file_name().to_string_lossy()) {
                walk(&e.path(), depth - 1, out);
            }
        }
    }
    let mut all = vec![];
    for r in roots {
        walk(r, CLONE_DEPTH, &mut all);
    }
    let mut found: Vec<(bool, bool, PathBuf)> =
        all.into_iter().filter_map(|p| remote_for(&p, slug).map(|name| (!has_commit(&p, sha), name != "origin", p))).collect();
    found.sort();
    found.dedup();
    found.into_iter().map(|(_, _, p)| p).collect()
}

/// The commit a reviewer's checkout is made at: the PR's head commit when
/// the repo has it (a session's worktree pushed it from here), else
/// fetched from the remote that is the PR's repo (its `pull/<n>/head`, then
/// its branch). Never from a remote that is another repo.
pub fn pr_commit(repo: &Path, slug: &str, number: u64, head: &str, sha: &str) -> Result<String> {
    if has_commit(repo, sha) {
        return Ok(sha.to_string());
    }
    let Some(remote) = remote_for(repo, slug) else {
        bail!("{} has no remote for {slug}, and not the PR's head commit {}", repo.display(), if sha.is_empty() { "(unknown)" } else { sha });
    };
    let mut tried = vec![format!("pull/{number}/head")];
    if !head.is_empty() {
        tried.push(head.to_string());
    }
    for r in &tried {
        if git(repo, &["fetch", "--quiet", &remote, r]).is_ok_and(|o| o.code == 0) {
            // The head GitHub named, when the fetch brought it: that commit, exactly.
            if has_commit(repo, sha) {
                return Ok(sha.to_string());
            }
            let out = git(repo, &["rev-parse", "FETCH_HEAD"])?;
            let got = out.stdout.trim();
            if out.code == 0 && !got.is_empty() {
                return Ok(got.to_string());
            }
        }
    }
    bail!("couldn't fetch PR #{number} from {remote}")
}

/// Brings `repo`'s `<remote>/<base>` up to GitHub's, so the diff against it
/// is the PR's own: a clone no session works in is as old as its last fetch,
/// and everything merged since then would show as the PR's changes. Only
/// that remote branch moves; best effort.
pub fn fetch_base(repo: &Path, slug: &str, base: &str) {
    if let Some(remote) = remote_for(repo, slug).filter(|_| !base.is_empty())
        && !git(repo, &["fetch", "--quiet", &remote, base]).is_ok_and(|o| o.code == 0)
    {
        eprintln!("[worktrees] couldn't fetch {base} from {remote} in {}", repo.display());
    }
}

/// A worktree of `repo` at `path`, detached at `rev` (no branch: nothing
/// it does lands on one); one that is there already moves to `rev`.
pub fn add_detached(repo: &Path, path: &Path, rev: &str) -> Result<()> {
    if path.exists() {
        if toplevel(path).as_deref().map(canon) != Some(canon(path)) {
            bail!("{} is there already and isn't a git worktree", path.display());
        }
        let out = git(path, &["checkout", "--quiet", "--detach", rev])?;
        if out.code != 0 {
            bail!("git checkout --detach {rev} in {}: {}", path.display(), out.stderr.trim());
        }
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
        if let Some(root) = dir.parent().filter(|r| r.file_name().is_some_and(|n| n == DIR)) {
            let ignore = root.join(".gitignore");
            if !ignore.exists() {
                let _ = crate::save::whole(ignore, "*\n");
            }
        }
    }
    let p = path.to_string_lossy();
    let mut out = git(repo, &["worktree", "add", "--detach", &p, rev])?;
    if out.code != 0 {
        let _ = git(repo, &["worktree", "prune"]);
        out = git(repo, &["worktree", "add", "--detach", &p, rev])?;
    }
    if out.code != 0 {
        bail!("git worktree add --detach in {}: {}", repo.display(), out.stderr.trim());
    }
    Ok(())
}

/// What a checkout needs to build and run its tests that git doesn't hold:
/// the repo's installed dependencies, linked into it, never copied
/// (`dependencies_for`), so a reviewer runs the PR's tests there without
/// making a link itself, or removing one (an `rm` in its command sent its
/// verdict to the user's queue: 13 Nov).
pub const DEPENDENCY_LINKS: &[&str] = &["node_modules"];

/// How a reviewer's checkout got the dependencies its tests run with
/// (`dependencies_for`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Deps {
    /// None: the repo has none installed.
    None,
    /// The repo's own, linked: the versions the checkout's lockfile asks for.
    Linked,
    /// The repo's own, linked: whether they are the versions the checkout's
    /// lockfile asks for, the tower can't read (it has no npm
    /// `package-lock.json`: yarn's, bun's, pnpm's, or none).
    Unchecked,
    /// Its own, installed from its lockfile (`npm ci`), as the repo's are
    /// other versions (`differ`: the first few; none when it had its own
    /// already).
    Installed { differ: Vec<String> },
    /// None: the repo's are other versions (`differ`), and installing its
    /// own failed (`why`).
    Failed { differ: Vec<String>, why: String },
}

/// How many differing packages a `Deps` names.
const DIFFER_SHOWN: usize = 5;

/// Gives a reviewer's checkout at `path` the dependencies its tests run
/// with: the repo's installed `node_modules`, linked, when they are the
/// versions the checkout's lockfile asks for (or when that can't be read);
/// else its own, installed from that lockfile by `install` (`npm_ci`). 7
/// Dec: the repo's own checkout had next 16.2.4 installed while its lockfile,
/// and the PR's, asked for 16.4.6 (pulled, never installed); linked, the old
/// lint plugin lacked rules the code names, and lint failed in files the PR
/// never touched. A link left at `path` is judged again; the repo's own
/// folder is never touched.
pub fn dependencies_for(repo: &Path, path: &Path, install: &dyn Fn(&Path) -> Result<()>) -> Deps {
    let n = "node_modules";
    let (from, to) = (repo.join(n), path.join(n));
    let meta = std::fs::symlink_metadata(&to).ok();
    if meta.as_ref().is_some_and(|m| m.file_type().is_symlink()) {
        let _ = std::fs::remove_file(&to);
    } else if meta.is_some() {
        // Its own already (the tower installed it for an earlier head here).
        return match npm_differs(&to, path) {
            None => Deps::Unchecked,
            Some(d) if d.is_empty() => Deps::Installed { differ: vec![] },
            Some(d) => install_own(path, d, install),
        };
    }
    if !from.is_dir() {
        return Deps::None;
    }
    match npm_differs(&from, path) {
        Some(d) if !d.is_empty() => install_own(path, d, install),
        how => match std::os::unix::fs::symlink(&from, &to) {
            Ok(()) if how.is_some() => Deps::Linked,
            Ok(()) => Deps::Unchecked,
            Err(_) => Deps::None,
        },
    }
}

/// Installs the checkout's own dependencies (`install`), as the repo's are
/// other versions (`differ`), and checks it got what its lockfile asks for.
/// A failed install leaves none: half a folder would fail as the old ones did.
fn install_own(path: &Path, differ: Vec<String>, install: &dyn Fn(&Path) -> Result<()>) -> Deps {
    let to = path.join("node_modules");
    let why = match install(path) {
        Ok(()) => match npm_differs(&to, path) {
            Some(d) if d.is_empty() => return Deps::Installed { differ },
            Some(d) => format!("after it, still other versions: {}", d.join("; ")),
            None => "its lockfile couldn't be read after it".to_string(),
        },
        Err(e) => format!("{e:#}"),
    };
    if std::fs::symlink_metadata(&to).is_ok_and(|m| m.is_dir()) {
        let _ = std::fs::remove_dir_all(&to);
    }
    Deps::Failed { differ, why }
}

/// The packages installed in `installed` (a `node_modules` folder) that
/// aren't the versions the npm lockfile at `checkout` asks for, each as
/// "<name> <installed>, not <wanted>" ("<name> <wanted> isn't installed"):
/// the checkout's own (its package.json's) first, then the other top-level
/// ones, at most `DIFFER_SHOWN` and a count of the rest.
/// Empty: they all are. None: `checkout` has no npm lockfile the tower reads
/// (v2 or v3, with `packages`). An optional package that isn't installed
/// (another platform's binary) is no difference, nor is a workspace link.
pub fn npm_differs(installed: &Path, checkout: &Path) -> Option<Vec<String>> {
    let lock: Value = serde_json::from_slice(&std::fs::read(checkout.join("package-lock.json")).ok()?).ok()?;
    let packages = lock["packages"].as_object()?;
    let root = &packages.get("").cloned().unwrap_or_default();
    let direct = |name: &str| ["dependencies", "devDependencies", "optionalDependencies"].iter().any(|k| root[k].get(name).is_some());
    let mut differ: Vec<(u8, String)> = vec![];
    for (key, e) in packages {
        let (Some(rel), Some(want)) = (key.strip_prefix("node_modules/"), e["version"].as_str()) else { continue };
        if e["link"] == true {
            continue;
        }
        let name = rel.rsplit("/node_modules/").next().unwrap_or(rel);
        let rank = if rel.contains("/node_modules/") { 2 } else if direct(name) { 0 } else { 1 };
        let has = std::fs::read(installed.join(rel).join("package.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        match has.as_ref().map(|p| p["version"].as_str().unwrap_or("")) {
            Some(v) if v == want => {}
            Some(v) => differ.push((rank, format!("{name} {v}, not {want}"))),
            None if e["optional"] == true || e["devOptional"] == true => {}
            None => differ.push((rank, format!("{name} {want} isn't installed"))),
        }
    }
    differ.sort_by_key(|(rank, _)| *rank);
    let more = differ.len().saturating_sub(DIFFER_SHOWN);
    let mut out: Vec<String> = differ.into_iter().take(DIFFER_SHOWN).map(|(_, d)| d).collect();
    if more > 0 {
        out.push(format!("{more} more"));
    }
    Some(out)
}

/// How long installing a checkout's dependencies may take.
const INSTALL_LIMIT: Duration = Duration::from_secs(15 * 60);

/// `npm ci` in `dir`: its dependencies, exactly as its lockfile has them.
/// Run in the user's login shell, which has their npm (nvm's) on its PATH.
pub fn npm_ci(dir: &Path) -> Result<()> {
    if cfg!(test) {
        bail!("tests never run npm");
    }
    let argv = crate::accounts::in_login_shell(&crate::accounts::login_shell(), ["npm", "ci", "--no-audit", "--no-fund"].map(String::from).to_vec());
    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..]).current_dir(dir).env("npm_config_update_notifier", "false");
    let out = hc::output_within(cmd, "npm ci", INSTALL_LIMIT)?;
    if out.code != 0 {
        let said: Vec<&str> = out.stderr.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
        bail!("npm ci exited {}: {}", out.code, said[said.len().saturating_sub(3)..].join(" "));
    }
    Ok(())
}

/// Takes away the links `dependencies_for` made: only links, so a folder
/// the checkout has of its own stays, and the repo's own is never touched.
pub fn unlink_dependencies(path: &Path) {
    for n in DEPENDENCY_LINKS {
        let p = path.join(n);
        if std::fs::symlink_metadata(&p).is_ok_and(|m| m.file_type().is_symlink()) {
            let _ = std::fs::remove_file(&p);
        }
    }
}

/// Takes a reviewer's checkout away, whatever is in it: it is a copy of a
/// PR's head to read, and nothing in it is anyone's work.
pub fn remove_detached(repo: &Path, path: &Path) -> Result<()> {
    if !path.exists() {
        let _ = git(repo, &["worktree", "prune"]);
        return Ok(());
    }
    // The links to the repo's dependencies go first: removing the checkout never reaches into them.
    unlink_dependencies(path);
    let out = git(repo, &["worktree", "remove", "--force", &path.to_string_lossy()])?;
    if out.code != 0 {
        bail!("git worktree remove in {}: {}", repo.display(), out.stderr.trim());
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::remove_dir(dir);
    }
    Ok(())
}

/// The repo's untracked top-level `.env*` files.
fn env_files(repo: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(repo) else { return vec![] };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n.starts_with(".env"))
        .filter(|n| !git(repo, &["ls-files", "--error-unmatch", "--", n]).is_ok_and(|o| o.code == 0))
        .collect();
    names.sort();
    names
}

/// Copies the repo's untracked top-level `.env*` files into a worktree that
/// has none of them. Returns the names copied.
pub fn copy_env(repo: &Path, worktree: &Path) -> Vec<String> {
    env_files(repo).into_iter().filter(|n| !worktree.join(n).exists() && std::fs::copy(repo.join(n), worktree.join(n)).is_ok()).collect()
}

/// The copies `copy_env` left in a worktree that are still what the repo
/// has, and still nobody's (one a session committed there is its branch's).
fn env_copies(repo: &Path, worktree: &Path) -> Vec<String> {
    env_files(repo)
        .into_iter()
        .filter(|n| match (std::fs::read(repo.join(n)), std::fs::read(worktree.join(n))) {
            (Ok(a), Ok(b)) => a == b,
            _ => false,
        })
        .filter(|n| !git(worktree, &["ls-files", "--error-unmatch", "--", n]).is_ok_and(|o| o.code == 0))
        .collect()
}

/// A worktree's own top-level `.env*` files: not in git there, and not
/// what the repo has under that name (a copy the session changed, or one it
/// made). Nobody else has them, and git says nothing of one it ignores.
fn env_own(repo: &Path, worktree: &Path) -> Vec<String> {
    let Ok(rd) = std::fs::read_dir(worktree) else { return vec![] };
    let mut names: Vec<String> = rd
        .flatten()
        .filter(|e| e.path().is_file())
        .filter_map(|e| e.file_name().to_str().map(String::from))
        .filter(|n| n.starts_with(".env"))
        .filter(|n| !matches!((std::fs::read(repo.join(n)), std::fs::read(worktree.join(n))), (Ok(a), Ok(b)) if a == b))
        .filter(|n| !git(worktree, &["ls-files", "--error-unmatch", "--", n]).is_ok_and(|o| o.code == 0))
        .collect();
    names.sort();
    names
}

/// Why a worktree can't be taken away without losing something: changes
/// that aren't committed (an `.env*` of its own among them, ignored or
/// not), or commits on its branch that are nowhere else (not pushed, not on
/// another branch). None: it is clean.
pub fn dirty(place: &Place) -> Result<Option<String>> {
    let (repo, wt) = (Path::new(&place.repo), Path::new(&place.path));
    // New files count whatever the user's git is set to show (`status.showUntrackedFiles`).
    let out = git(wt, &["status", "--porcelain", "--untracked-files=normal"])?;
    if out.code != 0 {
        bail!("git status in {}: {}", wt.display(), out.stderr.trim());
    }
    let copies = env_copies(repo, wt);
    let mut changed: Vec<String> = out
        .stdout
        .lines()
        .filter(|l| !l.trim().is_empty())
        .filter(|l| !l.strip_prefix("?? ").is_some_and(|f| copies.iter().any(|c| c == f.trim_matches('"'))))
        .map(|l| l.get(3..).unwrap_or(l).trim().to_string())
        .collect();
    for n in env_own(repo, wt) {
        if !changed.iter().any(|c| c.trim_matches('"') == n) {
            changed.push(n);
        }
    }
    if !changed.is_empty() {
        let names: Vec<&str> = changed.iter().take(3).map(String::as_str).collect();
        let more = if changed.len() > names.len() { format!(" and {} more", changed.len() - names.len()) } else { String::new() };
        return Ok(Some(format!("{} uncommitted change{} ({}{more})", changed.len(), if changed.len() == 1 { "" } else { "s" }, names.join(", "))));
    }
    // Commits that are only here: on no remote and on no other branch.
    let branch = current_branch(wt);
    let mut args: Vec<String> = ["rev-list", "--count", "HEAD", "--not", "--remotes"].map(String::from).to_vec();
    if let Some(b) = &branch {
        args.push(format!("--exclude={b}"));
    }
    args.push("--branches".into());
    let refs: Vec<&str> = args.iter().map(String::as_str).collect();
    let out = git(wt, &refs)?;
    let only_here: u64 = out.stdout.trim().parse().unwrap_or(0);
    if out.code == 0 && only_here > 0 {
        let on = branch.map(|b| format!("on {b}")).unwrap_or_else(|| "on no branch".into());
        return Ok(Some(format!("{only_here} commit{} {on} not pushed or merged", if only_here == 1 { "" } else { "s" })));
    }
    Ok(None)
}

/// What a build or an install makes again: it goes with a worktree and nobody misses it.
const MADE_AGAIN: [&str; 24] = [
    "node_modules", "target", "dist", "build", "out", "coverage", ".next", ".nuxt", ".output", ".svelte-kit", ".turbo", ".cache", ".parcel-cache", ".vite",
    ".gradle", ".kotlin", ".build", "DerivedData", "__pycache__", ".venv", "venv", ".pytest_cache", ".DS_Store", "next-env.d.ts",
];

/// What a worktree has that only git's ignore rules hide, and no build makes
/// again: `dirty` doesn't see it, and it goes with the worktree (a folder
/// with nothing else in it by its own name: `local/`). The copies of the
/// repo's `.env*` files aren't among them.
pub fn ignored(place: &Place) -> Vec<String> {
    let (repo, wt) = (Path::new(&place.repo), Path::new(&place.path));
    let Ok(out) = git(wt, &["-c", "core.quotepath=off", "status", "--porcelain", "--ignored=matching", "--untracked-files=normal"]) else { return vec![] };
    let copies = env_copies(repo, wt);
    out.stdout
        .lines()
        .filter_map(|l| l.strip_prefix("!! "))
        .map(|f| f.trim_matches('"').to_string())
        .filter(|f| !copies.contains(f) && !f.ends_with(".tsbuildinfo") && !f.split('/').any(|part| MADE_AGAIN.contains(&part)))
        .collect()
}

/// What came of taking a worktree away.
#[derive(Debug, Clone, PartialEq)]
pub enum Removal {
    Removed,
    /// Left as it is, and why.
    Kept(String),
    /// Its folder was gone already.
    Gone,
}

/// Takes a worktree away when nothing would be lost (`dirty`). Its branch
/// stays in the repo.
pub fn remove(place: &Place) -> Removal {
    let (repo, wt) = (Path::new(&place.repo), Path::new(&place.path));
    if !wt.exists() {
        let _ = git(repo, &["worktree", "prune"]);
        return Removal::Gone;
    }
    match dirty(place) {
        Ok(None) => {}
        Ok(Some(why)) => return Removal::Kept(why),
        Err(e) => return Removal::Kept(format!("{e:#}")),
    }
    // The copied `.env*` files would hold git back: they are the repo's own.
    let copies = env_copies(repo, wt);
    for n in &copies {
        let _ = std::fs::remove_file(wt.join(n));
    }
    match git(repo, &["worktree", "remove", &place.path]) {
        Ok(o) if o.code == 0 => {
            // The space's folder, once it is empty.
            if let Some(dir) = wt.parent() {
                let _ = std::fs::remove_dir(dir);
            }
            Removal::Removed
        }
        other => {
            for n in &copies {
                let _ = std::fs::copy(repo.join(n), wt.join(n));
            }
            Removal::Kept(match other {
                Ok(o) => o.stderr.trim().to_string(),
                Err(e) => format!("{e:#}"),
            })
        }
    }
}

/// Takes back a worktree made for a session that never opened: away when
/// nothing would be lost (`remove`), and with it its branch when
/// `branch_too` (made with it): `dirty` found no commit only there.
pub fn take_back(place: &Place, branch_too: bool) -> Removal {
    match hc::wholes() {
        Ok(all) => take_back_among(place, branch_too, &all),
        Err(_) => Removal::Kept(NOBODY_SAYS.into()),
    }
}

/// Why a worktree stays while Herdr doesn't answer.
pub const NOBODY_SAYS: &str = "Herdr didn't say whether a session works in it";

/// `take_back`, `terminals` being the live ones (`hc::wholes`): one working in
/// it keeps it (Herdr made its session after all, late).
pub fn take_back_among(place: &Place, branch_too: bool, terminals: &[serde_json::Value]) -> Removal {
    if let Some(who) = used_by(place, terminals) {
        return Removal::Kept(format!("{who} works in it"));
    }
    let r = remove(place);
    if r == Removal::Removed && branch_too && !place.branch.is_empty() {
        let _ = git(Path::new(&place.repo), &["branch", "-D", &place.branch]);
    }
    r
}

/// The live terminal among `terminals` (each as `hc get` or `hc ls` has it)
/// that works in a worktree: it runs in that folder or under it, or was
/// given it by the tower (its label).
pub fn who_is_in<'a>(place: &Place, terminals: &'a [Value]) -> Option<&'a Value> {
    let inside = |cwd: &str| cwd == place.path || cwd.strip_prefix(place.path.as_str()).is_some_and(|rest| rest.starts_with('/'));
    terminals.iter().filter(|t| t["state"].as_str().is_none_or(|s| s == "live")).find(|t| {
        given(t).worktree.as_deref() == Some(place.path.as_str()) || [t["foreground"]["cwd"].as_str(), t["cwd"].as_str()].into_iter().flatten().any(inside)
    })
}

/// `who_is_in`, by its name, else its address.
pub fn used_by(place: &Place, terminals: &[Value]) -> Option<String> {
    who_is_in(place, terminals).map(|t| hc::name(t).or_else(|| t["address"].as_str()).unwrap_or("a session").to_string())
}

// ---- dev ports ----

/// `"3000-3050"` as its two ends (a range that doesn't read: 3000 to 3050).
pub fn parse_range(s: &str) -> (u16, u16) {
    let mut ends = s.split('-').map(|p| p.trim().parse::<u16>());
    match (ends.next(), ends.next(), ends.next()) {
        (Some(Ok(a)), Some(Ok(b)), None) if a > 0 && a <= b => (a, b),
        (Some(Ok(a)), None, None) if a > 0 => (a, a),
        _ => (3000, 3050),
    }
}

/// The first port of the range nobody has.
pub fn free_port(range: (u16, u16), taken: &BTreeSet<u16>) -> Option<u16> {
    (range.0..=range.1).find(|p| !taken.contains(p))
}

/// Something on this Mac listens on the port now.
fn listening(port: u16) -> bool {
    let reach = |addr: std::net::SocketAddr| std::net::TcpStream::connect_timeout(&addr, Duration::from_millis(150)).is_ok();
    reach(([127, 0, 0, 1], port).into()) || reach((std::net::Ipv6Addr::LOCALHOST, port).into())
}

/// A dev port for a new session: not one a live session was given, and
/// rather not one something listens on already.
pub fn pick_port(range: &str, handed: &BTreeSet<u16>) -> Option<u16> {
    let range = parse_range(range);
    let mut busy = handed.clone();
    while let Some(p) = free_port(range, &busy) {
        if !listening(p) {
            return Some(p);
        }
        busy.insert(p);
    }
    free_port(range, handed)
}

// ---- kept on the terminal ----

/// What a terminal's labels say it was given: its worktree, branch, repo and port.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Given {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
}

/// What a terminal (as `hc get` has it) was given.
pub fn given(t: &Value) -> Given {
    let label = |k: &str| t["labels"][k].as_str().filter(|v| !v.is_empty()).map(String::from);
    Given { worktree: label(LABEL_WORKTREE), branch: label(LABEL_BRANCH), repo: label(LABEL_REPO), port: label(LABEL_PORT).and_then(|p| p.parse().ok()) }
}

/// Keeps what a session was given on its terminal.
pub fn label(address: &str, place: Option<&Place>, port: Option<u16>) {
    let mut labels: Vec<String> = vec![];
    if let Some(p) = place {
        labels.push(format!("{LABEL_WORKTREE}={}", p.path));
        labels.push(format!("{LABEL_BRANCH}={}", p.branch));
        labels.push(format!("{LABEL_REPO}={}", p.repo));
    }
    if let Some(p) = port {
        labels.push(format!("{LABEL_PORT}={p}"));
    }
    if labels.is_empty() {
        return;
    }
    let mut args = vec!["label", address];
    args.extend(labels.iter().map(String::as_str));
    let _ = hc::run(&args);
}

/// The dev ports the live sessions here were given.
pub fn handed_ports() -> BTreeSet<u16> {
    hc::list_on(None)
        .unwrap_or_default()
        .iter()
        .filter(|t| t["state"].as_str().is_none_or(|s| s == "live"))
        .filter_map(|t| t["address"].as_str())
        .filter_map(hc::get)
        .filter_map(|t| given(&t).port)
        .collect()
}

/// What a session is told about where it works, after its task.
pub fn briefing(made: &Made, port: Option<u16>) -> String {
    let p = &made.place;
    let repo = Path::new(&p.repo).file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| p.repo.clone());
    let mut s = if made.fresh {
        format!("You work in a fresh worktree of {repo} at {} on branch {}; dependencies may need installing", p.path, p.branch)
    } else {
        format!("You work in this space's worktree of {repo} at {} on branch {}, which was there already", p.path, p.branch)
    };
    if !made.copied.is_empty() {
        s += &format!(" ({} copied from the repo)", made.copied.join(", "));
    }
    match port {
        Some(port) => s += &format!("; use port {port} for a dev server."),
        None => s.push('.'),
    }
    s
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use serde_json::json;

    /// git, for a throwaway repo: nobody's own settings, nothing signed.
    pub(crate) fn sh(dir: &Path, args: &[&str]) -> String {
        let out = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(["-c", "user.name=tower", "-c", "user.email=tower@example.invalid", "-c", "commit.gpgsign=false", "-c", "init.defaultBranch=main"])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    /// A repo with one commit, an ignored `.env.local` and a tracked `.env.example`.
    pub(crate) fn repo(base: &Path, name: &str) -> PathBuf {
        let dir = base.join(name);
        std::fs::create_dir_all(dir.join("src")).unwrap();
        sh(&dir, &["init", "-q"]);
        std::fs::write(dir.join("README.md"), "hello\n").unwrap();
        std::fs::write(dir.join("src/main.txt"), "code\n").unwrap();
        std::fs::write(dir.join(".gitignore"), ".env.local\nnode_modules/\n").unwrap();
        std::fs::write(dir.join(".env.example"), "KEY=\n").unwrap();
        sh(&dir, &["add", "."]);
        sh(&dir, &["commit", "-q", "-m", "first"]);
        std::fs::write(dir.join(".env.local"), "KEY=secret\n").unwrap();
        std::fs::write(dir.join(".env"), "PORT=3000\n").unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    pub(crate) fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("tower-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::canonicalize(&dir).unwrap()
    }

    /// A space nested twelve deep, as bug spaces were named before: the
    /// branch its whole name gives is one GitHub refuses.
    fn twelve_deep() -> String {
        [
            "shop-checkout-redesign",
            "bug-cart-total-skips",
            "bug-coupon-negative",
            "bug-refunds-twice",
            "bug-refund-mail-date",
            "bug-date-picker-sunday",
            "bug-week-view-drops-day",
            "bug-export-zones",
            "bug-zone-list-offsets",
            "bug-offset-parser-plus",
            "bug-search-plus-query",
            "bug-cache-warmup",
        ]
        .join(" \u{203a} ")
    }

    /// Its worktree's branch, cut: under 100 characters, it pushes to a
    /// remote that refuses ref names over 255 bytes, as GitHub does, which
    /// refuses the branch its whole name made.
    #[test]
    fn a_space_nested_twelve_deep_gets_a_short_branch_that_pushes() {
        let base = temp("deep");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let r = repo(&base, "shop-api");
        let remote = base.join("remote.git");
        sh(&base, &["init", "-q", "--bare", remote.to_str().unwrap()]);
        let hook = remote.join("hooks/pre-receive");
        std::fs::write(&hook, "#!/bin/sh\nwhile read old new ref; do\n  if [ ${#ref} -gt 255 ]; then echo \"ref name over 255 bytes: $ref\" >&2; exit 1; fi\ndone\n").unwrap();
        std::fs::set_permissions(&hook, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
        let push = |dir: &Path, branch: &str| {
            Command::new("git").arg("-C").arg(dir).args(["push", "-q", remote.to_str().unwrap(), branch]).env("GIT_CONFIG_GLOBAL", "/dev/null").output().unwrap()
        };
        let chain = twelve_deep();
        // What it was: one folder name short of the file system's 255, a ref over GitHub's.
        let whole = format!("{}/shop-api", slug(&chain));
        assert!(slug(&chain).len() < 255 && format!("refs/heads/{whole}").len() > 255, "{}", whole.len());
        // What it is: the last part's words and a hash of the whole name.
        let made = ensure(&r, &chain).unwrap().unwrap();
        assert!(made.fresh && made.branch_made);
        assert_eq!(made.place.branch, format!("{}/shop-api", folder(&chain)));
        assert!(made.place.branch.starts_with("bug-cache-warmup-") && made.place.branch.len() < 100, "{}", made.place.branch);
        assert!(made.place.path.ends_with(&format!("/.tower-worktrees/{}/shop-api", folder(&chain))), "{}", made.place.path);
        // Work there pushes.
        let wt = PathBuf::from(&made.place.path);
        std::fs::write(wt.join("fix.txt"), "fixed\n").unwrap();
        sh(&wt, &["add", "fix.txt"]);
        sh(&wt, &["commit", "-q", "-m", "fix"]);
        let out = push(&wt, &made.place.branch);
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(sh(&remote, &["rev-parse", &made.place.branch]), sh(&wt, &["rev-parse", "HEAD"]));
        // The branch the whole name made is refused, as GitHub refused it.
        sh(&r, &["branch", &whole]);
        let out = push(&r, &whole);
        assert!(!out.status.success() && String::from_utf8_lossy(&out.stderr).contains("over 255 bytes"), "{}", String::from_utf8_lossy(&out.stderr));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A worktree made before names were cut stays where it is, on its
    /// branch; a branch of that time whose worktree is gone stays as it is,
    /// and the new short branch starts from it. Short names are as before.
    #[test]
    fn worktrees_and_branches_made_before_names_were_cut_are_kept() {
        let base = temp("kept-long");
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        let chain = twelve_deep();
        assert_eq!(folders(&chain), vec![folder(&chain), slug(&chain)]);
        // Its worktree, made then in the whole name's folder: used as it is.
        let web = repo(&base, "web");
        let old = place_in(&web, &slug(&chain));
        add(&web, &old).unwrap();
        let made = ensure(&web, &chain).unwrap().unwrap();
        assert_eq!((made.place.path.as_str(), made.place.branch.as_str(), made.fresh), (old.path.as_str(), old.branch.as_str(), false));
        // A branch of then with work on it, its worktree gone.
        let api = repo(&base, "api");
        let then = place_in(&api, &slug(&chain));
        sh(&api, &["checkout", "-q", "-b", &then.branch]);
        std::fs::write(api.join("work.txt"), "half done\n").unwrap();
        sh(&api, &["add", "work.txt"]);
        sh(&api, &["commit", "-q", "-m", "half done"]);
        sh(&api, &["checkout", "-q", "main"]);
        let tip = sh(&api, &["rev-parse", &then.branch]);
        let made = ensure(&api, &chain).unwrap().unwrap();
        assert_eq!(made.place.branch, format!("{}/api", folder(&chain)));
        assert_eq!(sh(&api, &["rev-parse", &made.place.branch]), tip, "the new branch starts where the old one is");
        assert_eq!(sh(&api, &["rev-parse", &then.branch]), tip, "the old branch is as it was");
        // A branch of then that GitHub takes (three deep, say) is used again as
        // it is: its PR may be open. In the short folder, on that branch.
        let three = "shop-checkout-redesign \u{203a} bug-cart-total-skips \u{203a} bug-coupon-negative-totals";
        assert!(slug(three).len() > MAX_PART && slug(three).len() < 200);
        let app = repo(&base, "app");
        let then3 = place_in(&app, &slug(three));
        sh(&app, &["branch", &then3.branch]);
        let tip3 = sh(&app, &["rev-parse", &then3.branch]);
        let made = ensure(&app, three).unwrap().unwrap();
        assert_eq!((made.place.branch.as_str(), made.branch_made), (then3.branch.as_str(), false));
        assert!(made.place.path.ends_with(&format!("/{}/app", folder(three))), "{}", made.place.path);
        assert_eq!(sh(&PathBuf::from(&made.place.path), &["rev-parse", "HEAD"]), tip3);
        // The same name gives the same folder every time, typed in any case; two chains ending alike, two.
        assert_eq!(folder(&chain), folder(&chain.clone()));
        assert_eq!(folder(&chain), folder(&chain.to_uppercase().replace(" \u{203a} ", "  \u{203a}  ")));
        assert_ne!(folder(&chain), folder(&chain.replace("shop-checkout-redesign", "shop-mobile-app")));
        // A name of today's lengths: as it always was.
        assert_eq!(folder("Fix login"), "fix-login");
        assert_eq!(folders("Fix login"), vec!["fix-login".to_string()]);
        assert_eq!(folder("shop \u{203a} bug-cart-total"), "shop-bug-cart-total");
        // A repo's name too long for a branch is cut the same way.
        assert!(place(Path::new(&format!("/w/{}", "a".repeat(90))), "Shop").branch.len() < 60);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_space_and_a_repo_name_the_worktree_and_its_branch() {
        assert_eq!(slug("B2C support"), "b2c-support");
        assert_eq!(slug("  Fix: the login!! "), "fix-the-login");
        assert_eq!(slug("m5_pro"), "m5_pro");
        assert!(slug("!!!").starts_with("space-") && slug("!!!") != slug("???"), "a name with no letters still has its own");
        let p = place(Path::new("/w/eyz/eyzflow"), "Fix login");
        assert_eq!(p, Place { repo: "/w/eyz/eyzflow".into(), path: "/w/eyz/.tower-worktrees/fix-login/eyzflow".into(), branch: "fix-login/eyzflow".into() });
        // A repo's name with odd characters still makes a branch git takes.
        assert_eq!(place(Path::new("/w/my app.v2"), "Shop").branch, "shop/my-app.v2");
        // A folder in one of the tower's worktrees says which repo it is of.
        assert_eq!(
            repo_of(Path::new("/w/eyz/.tower-worktrees/fix-login/eyzflow/src")),
            Some((PathBuf::from("/w/eyz/eyzflow"), PathBuf::from("/w/eyz/.tower-worktrees/fix-login/eyzflow")))
        );
        assert_eq!(repo_of(Path::new("/w/eyz/eyzflow")), None);
        assert_eq!(repo_of(Path::new("/w/eyz/.tower-worktrees/fix-login")), None);
        // A space's home tab opens beside its worktrees, when that folder is there.
        let base = std::env::temp_dir().join(format!("tower-home-{}", std::process::id()));
        std::fs::create_dir_all(base.join(".tower-worktrees/fix-login/eyzflow/src")).unwrap();
        let home = base.join(".tower-worktrees/fix-login").to_string_lossy().into_owned();
        assert_eq!(home_of(&base.join(".tower-worktrees/fix-login/eyzflow/src").to_string_lossy()), Some(home));
        assert_eq!(home_of("/w/eyz/.tower-worktrees/fix-login/eyzflow"), None, "not there");
        assert_eq!(home_of(&base.to_string_lossy()), None, "no worktree of the tower's");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A worktree made for a session that never opened leaves nothing: its
    /// folder and the branch made with it go; one with work on it stays.
    #[test]
    fn a_worktree_made_for_a_session_that_never_opened_is_taken_back() {
        let base = temp("worktree-take-back");
        let repo = repo(&base, "shop");
        let made = ensure(&repo, "Bug totals").unwrap().unwrap();
        assert!(made.fresh && made.branch_made);
        // A session working in it after all (Herdr made it late): kept.
        let late = [serde_json::json!({ "address": "t9", "name": "bug-totals-shop", "cwd": made.place.path })];
        assert_eq!(take_back_among(&made.place, true, &late), Removal::Kept("bug-totals-shop works in it".into()));
        assert_eq!(take_back_among(&made.place, made.branch_made, &[]), Removal::Removed);
        assert!(!Path::new(&made.place.path).exists(), "its folder is gone");
        assert!(!branch_exists(&repo, &made.place.branch), "and the branch made with it");
        assert!(!base.join(".tower-worktrees/bug-totals").exists(), "and the space's folder, empty");
        // A branch that was there before stays, though its worktree goes.
        sh(&repo, &["branch", "bug-coupons/shop"]);
        let made = ensure(&repo, "Bug coupons").unwrap().unwrap();
        assert!(made.fresh && !made.branch_made);
        assert_eq!(take_back_among(&made.place, made.branch_made, &[]), Removal::Removed);
        assert!(branch_exists(&repo, "bug-coupons/shop"));
        // Work on it: kept, branch and all.
        let made = ensure(&repo, "Bug refunds").unwrap().unwrap();
        std::fs::write(Path::new(&made.place.path).join("fix.txt"), "fix\n").unwrap();
        sh(Path::new(&made.place.path), &["add", "."]);
        sh(Path::new(&made.place.path), &["commit", "-q", "-m", "fix"]);
        assert!(matches!(take_back_among(&made.place, true, &[]), Removal::Kept(_)));
        assert!(Path::new(&made.place.path).exists() && branch_exists(&repo, &made.place.branch));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_worktree_is_made_once_with_the_repos_env_files_and_used_again() {
        let base = temp("worktree-make");
        let repo = repo(&base, "eyzflow");
        let made = ensure(&repo, "Fix login").unwrap().expect("a git repo");
        let wt = base.join(".tower-worktrees/fix-login/eyzflow");
        assert_eq!((made.place.path.as_str(), made.place.branch.as_str(), made.fresh), (wt.to_str().unwrap(), "fix-login/eyzflow", true));
        assert_eq!(made.cwd, made.place.path);
        assert_eq!(sh(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]), "fix-login/eyzflow");
        assert_eq!(sh(&wt, &["rev-parse", "HEAD"]), sh(&repo, &["rev-parse", "HEAD"]), "from the repo's HEAD");
        // The untracked `.env*` files came along; the tracked one is the checkout's own.
        assert_eq!(made.copied, [".env", ".env.local"]);
        assert_eq!(std::fs::read_to_string(wt.join(".env.local")).unwrap(), "KEY=secret\n");
        assert!(wt.join(".env.example").exists());
        assert_eq!(std::fs::read_to_string(base.join(".tower-worktrees/.gitignore")).unwrap(), "*\n");
        // Asked again (another session of the space): the same worktree, untouched.
        std::fs::write(wt.join(".env.local"), "KEY=changed\n").unwrap();
        let again = ensure(&repo, "fix LOGIN").unwrap().unwrap();
        assert_eq!((again.place.clone(), again.fresh, again.copied.len()), (made.place.clone(), false, 0));
        assert_eq!(std::fs::read_to_string(wt.join(".env.local")).unwrap(), "KEY=changed\n");
        // A folder inside the repo: the same folder inside the worktree.
        assert_eq!(ensure(&repo.join("src"), "Fix login").unwrap().unwrap().cwd, wt.join("src").to_str().unwrap());
        // Asked for the worktree itself: it is used as it is, not nested.
        let inside = ensure(&wt, "Other space").unwrap().unwrap();
        assert_eq!((inside.place.path.as_str(), inside.place.repo.as_str(), inside.fresh), (wt.to_str().unwrap(), repo.to_str().unwrap(), false));
        // Another space gets its own.
        let other = ensure(&repo, "Docs").unwrap().unwrap();
        assert_eq!((other.place.branch.as_str(), other.fresh), ("docs/eyzflow", true));
        // Not a git repo: used as it is.
        let plain = base.join("notes");
        std::fs::create_dir_all(&plain).unwrap();
        assert_eq!(ensure(&plain, "Fix login").unwrap(), None);
        assert_eq!(ensure(&base.join("nowhere"), "Fix login").unwrap(), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_branch_that_is_there_is_used_again() {
        let base = temp("worktree-branch");
        let repo = repo(&base, "api");
        sh(&repo, &["branch", "shop/api"]);
        std::fs::write(repo.join("later.txt"), "x\n").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-q", "-m", "second"]);
        let made = ensure(&repo, "Shop").unwrap().unwrap();
        assert!(made.fresh);
        let wt = PathBuf::from(&made.place.path);
        assert_eq!(sh(&wt, &["rev-parse", "--abbrev-ref", "HEAD"]), "shop/api");
        assert!(!wt.join("later.txt").exists(), "the branch as it was, not a new one from HEAD");
        // Its folder deleted by hand: made again on the same branch.
        std::fs::remove_dir_all(&wt).unwrap();
        let back = ensure(&repo, "Shop").unwrap().unwrap();
        assert!(back.fresh && wt.join("README.md").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Installs a checkout's dependencies as `npm ci` would: the folder made
    /// anew, each package of its lockfile at its version, but the optional
    /// ones (another platform's binaries).
    pub(crate) fn fake_npm_ci(dir: &Path) -> Result<()> {
        let lock: Value = serde_json::from_slice(&std::fs::read(dir.join("package-lock.json"))?)?;
        let _ = std::fs::remove_dir_all(dir.join("node_modules"));
        for (key, e) in lock["packages"].as_object().into_iter().flatten() {
            if key.starts_with("node_modules/") && e["optional"] != true && e["link"] != true {
                std::fs::create_dir_all(dir.join(key))?;
                std::fs::write(dir.join(key).join("package.json"), serde_json::to_vec(&json!({ "version": e["version"] }))?)?;
            }
        }
        Ok(())
    }

    /// An npm lockfile (v3) of these packages (path under node_modules, version).
    fn npm_lock(packages: &[(&str, &str)]) -> String {
        let mut p = serde_json::Map::new();
        // The checkout's own: what its package.json names (the rest come with them).
        let own: serde_json::Map<String, Value> = packages.iter().filter(|(p, _)| ["next", "@next/eslint-plugin-next", "z"].contains(p)).map(|(p, v)| (p.to_string(), json!(v))).collect();
        p.insert(String::new(), json!({ "name": "shop", "devDependencies": own }));
        for (path, v) in packages {
            p.insert(format!("node_modules/{path}"), json!({ "version": v }));
        }
        // Another platform's binary, never installed here; a workspace's link.
        p.insert("node_modules/@next/swc-linux-x64-gnu".into(), json!({ "version": "16.4.6", "optional": true }));
        p.insert("node_modules/@shop/ui".into(), json!({ "resolved": "packages/ui", "link": true }));
        serde_json::to_string_pretty(&json!({ "name": "shop", "lockfileVersion": 3, "packages": p })).unwrap()
    }

    /// Writes `packages` (path under node_modules, version) installed at `dir`.
    fn installed(dir: &Path, packages: &[(&str, &str)]) {
        for (path, v) in packages {
            std::fs::create_dir_all(dir.join("node_modules").join(path)).unwrap();
            std::fs::write(dir.join("node_modules").join(path).join("package.json"), json!({ "version": v }).to_string()).unwrap();
        }
    }

    fn commit_lock(repo: &Path, packages: &[(&str, &str)], msg: &str) -> String {
        std::fs::write(repo.join("package-lock.json"), npm_lock(packages)).unwrap();
        sh(repo, &["add", "package-lock.json"]);
        sh(repo, &["commit", "-q", "-m", msg]);
        sh(repo, &["rev-parse", "HEAD"])
    }

    fn is_link(p: &Path) -> bool {
        std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
    }

    /// A reviewer's checkout gets the repo's dependencies as a link the tower
    /// made, when they are the versions its lockfile asks for (or it has no
    /// npm lockfile to say), and taking the checkout away takes only the
    /// link: the repo's own folder and what is in it stay.
    #[test]
    fn a_review_checkout_links_the_repos_dependencies_and_leaves_them_when_it_goes() {
        let base = temp("review-deps");
        let repo = repo(&base, "shop");
        let never = |_: &Path| -> Result<()> { panic!("nothing to install") };
        std::fs::create_dir_all(repo.join("node_modules/left-pad")).unwrap();
        std::fs::write(repo.join("node_modules/left-pad/index.js"), "module.exports = 1\n").unwrap();
        let place = base.join(".tower-worktrees/fix/review-shop-12");
        let head = sh(&repo, &["rev-parse", "HEAD"]);
        add_detached(&repo, &place, &head).unwrap();
        // No npm lockfile (yarn's, bun's, or none): linked, the tower can't tell more.
        assert_eq!(dependencies_for(&repo, &place, &never), Deps::Unchecked);
        let link = place.join("node_modules");
        assert!(is_link(&link));
        assert!(link.join("left-pad/index.js").exists(), "the tests run with them");
        assert_eq!(dependencies_for(&repo, &place, &never), Deps::Unchecked, "a link there is judged again, and made again");
        assert!(is_link(&link));
        remove_detached(&repo, &place).unwrap();
        assert!(!place.exists());
        assert!(repo.join("node_modules/left-pad/index.js").exists(), "the repo's own dependencies stay");
        // An npm lockfile whose versions are installed: linked, and said so.
        let head = commit_lock(&repo, &[("left-pad", "1.3.0"), ("next", "16.4.6"), ("eslint-config-next/node_modules/semver", "7.6.0")], "lock");
        installed(&repo, &[("left-pad", "1.3.0"), ("next", "16.4.6"), ("eslint-config-next/node_modules/semver", "7.6.0")]);
        add_detached(&repo, &place, &head).unwrap();
        assert_eq!(dependencies_for(&repo, &place, &never), Deps::Linked, "the optional binary of another platform and a workspace link are no difference");
        assert!(is_link(&link));
        remove_detached(&repo, &place).unwrap();
        // A checkout with a folder of its own keeps it: only a link is taken away.
        let other = base.join(".tower-worktrees/fix/review-shop-13");
        add_detached(&repo, &other, &head).unwrap();
        installed(&other, &[("left-pad", "1.3.0"), ("next", "16.4.6"), ("eslint-config-next/node_modules/semver", "7.6.0")]);
        assert_eq!(dependencies_for(&repo, &other, &never), Deps::Installed { differ: vec![] });
        unlink_dependencies(&other);
        assert!(other.join("node_modules/next").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    /// 7 Dec: a review checkout linked the repo's node_modules, where next
    /// and its lint plugin were 16.2.4 while the lockfile (the repo's own,
    /// pulled and never installed, and the PR's) asked for 16.4.6: lint
    /// failed on rules the old plugin didn't have, in files the PR never
    /// touched. Installed versions other than the checkout's lockfile's get
    /// it its own install instead, whether the repo's install lags its own
    /// lockfile or the PR's lockfile is newer; the repo's folder is never
    /// touched, and the install goes with the checkout.
    #[test]
    fn a_review_checkout_whose_lockfile_the_repos_dependencies_arent_gets_its_own_install() {
        let base = temp("review-deps-stale");
        let repo = repo(&base, "shop");
        let calls = std::sync::Mutex::new(Vec::<PathBuf>::new());
        let install = |dir: &Path| {
            calls.lock().unwrap().push(dir.to_path_buf());
            fake_npm_ci(dir)
        };
        let new = [("next", "16.4.6"), ("@next/eslint-plugin-next", "16.4.6"), ("left-pad", "1.3.0")];
        let old = [("next", "16.2.4"), ("@next/eslint-plugin-next", "16.2.4"), ("left-pad", "1.3.0")];
        // The repo's install lags its own lockfile (pulled, not installed); the PR's lockfile is the same.
        let head = commit_lock(&repo, &new, "next 16.4.6");
        installed(&repo, &old);
        let place = base.join(".tower-worktrees/fix/review-shop-12");
        add_detached(&repo, &place, &head).unwrap();
        let deps = dependencies_for(&repo, &place, &install);
        assert_eq!(deps, Deps::Installed { differ: vec!["next 16.2.4, not 16.4.6".into(), "@next/eslint-plugin-next 16.2.4, not 16.4.6".into()] });
        assert_eq!(*calls.lock().unwrap(), std::slice::from_ref(&place), "installed in the checkout");
        let own = place.join("node_modules");
        assert!(!is_link(&own) && own.join("@next/eslint-plugin-next/package.json").exists());
        assert_eq!(npm_differs(&own, &place), Some(vec![]), "the lockfile's versions");
        assert_eq!(npm_differs(&repo.join("node_modules"), &repo), Some(vec!["next 16.2.4, not 16.4.6".into(), "@next/eslint-plugin-next 16.2.4, not 16.4.6".into()]), "the repo's own are as they were");
        remove_detached(&repo, &place).unwrap();
        assert!(!place.exists(), "its own install goes with it");
        assert!(repo.join("node_modules/next/package.json").exists());
        // The repo's install is its lockfile's; the PR's lockfile is newer.
        sh(&repo, &["checkout", "-q", "-b", "older", "HEAD~1"]);
        let at_old = commit_lock(&repo, &old, "next 16.2.4");
        let pr = {
            sh(&repo, &["checkout", "-q", "-b", "pr"]);
            commit_lock(&repo, &new, "the PR: next 16.4.6")
        };
        sh(&repo, &["checkout", "-q", "older"]);
        assert_eq!(npm_differs(&repo.join("node_modules"), &repo), Some(vec![]), "the repo's install is its own lockfile's");
        add_detached(&repo, &place, &pr).unwrap();
        assert!(matches!(dependencies_for(&repo, &place, &install), Deps::Installed { differ } if differ.len() == 2));
        assert!(!is_link(&place.join("node_modules")));
        // A link left from an earlier head here is judged again: the head moved to a newer lockfile.
        remove_detached(&repo, &place).unwrap();
        add_detached(&repo, &place, &at_old).unwrap();
        let never = |_: &Path| -> Result<()> { panic!("nothing to install") };
        assert_eq!(dependencies_for(&repo, &place, &never), Deps::Linked);
        add_detached(&repo, &place, &pr).unwrap();
        assert!(matches!(dependencies_for(&repo, &place, &install), Deps::Installed { .. }));
        assert!(!is_link(&place.join("node_modules")), "the stale link is gone");
        remove_detached(&repo, &place).unwrap();
        // The install fails: none, not half a folder, and not the old ones linked.
        add_detached(&repo, &place, &pr).unwrap();
        let fails = |dir: &Path| -> Result<()> {
            std::fs::create_dir_all(dir.join("node_modules/next")).unwrap();
            bail!("npm ci exited 1: ERESOLVE could not resolve")
        };
        let Deps::Failed { differ, why } = dependencies_for(&repo, &place, &fails) else { panic!("failed") };
        assert_eq!((differ.len(), why.as_str()), (2, "npm ci exited 1: ERESOLVE could not resolve"));
        assert!(std::fs::symlink_metadata(place.join("node_modules")).is_err(), "no dependencies at all");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn npm_differs_names_the_top_level_packages_first_and_counts_the_rest() {
        let base = temp("npm-differs");
        let lock: Vec<(String, String)> = (0..8).map(|i| (format!("a/node_modules/p{i}"), "2.0.0".to_string())).chain(["b", "z"].map(|n| (n.to_string(), "2.0.0".to_string()))).collect();
        let lock: Vec<(&str, &str)> = lock.iter().map(|(p, v)| (p.as_str(), v.as_str())).collect();
        std::fs::write(base.join("package-lock.json"), npm_lock(&lock)).unwrap();
        installed(&base, &[("b", "1.0.0"), ("z", "1.0.0")]);
        let d = npm_differs(&base.join("node_modules"), &base).unwrap();
        assert_eq!(d[..3], ["z 1.0.0, not 2.0.0", "b 1.0.0, not 2.0.0", "p0 2.0.0 isn't installed"], "its package.json's own (z), the other top-level ones (b), then nested");
        assert_eq!((d.len(), d.last().unwrap().as_str()), (DIFFER_SHOWN + 1, "5 more"));
        // A lockfile of npm 6 (no `packages`), or none: the tower can't tell.
        std::fs::write(base.join("package-lock.json"), r#"{"lockfileVersion":1,"dependencies":{}}"#).unwrap();
        assert_eq!(npm_differs(&base.join("node_modules"), &base), None);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn only_a_clean_worktree_is_taken_away() {
        let base = temp("worktree-remove");
        let repo = repo(&base, "web");
        let made = ensure(&repo, "Shop").unwrap().unwrap();
        let wt = PathBuf::from(&made.place.path);
        // Fresh, with only the copied env files and an ignored folder: clean.
        std::fs::create_dir_all(wt.join("node_modules/x")).unwrap();
        assert_eq!(dirty(&made.place).unwrap(), None);
        // An edit that isn't committed keeps it.
        std::fs::write(wt.join("README.md"), "changed\n").unwrap();
        let why = dirty(&made.place).unwrap().unwrap();
        assert!(why.contains("1 uncommitted change") && why.contains("README.md"), "{why}");
        assert!(matches!(remove(&made.place), Removal::Kept(_)) && wt.exists());
        // Committed, but nowhere else: still kept.
        sh(&wt, &["commit", "-q", "-am", "work"]);
        let why = dirty(&made.place).unwrap().unwrap();
        assert_eq!(why, "1 commit on shop/web not pushed or merged");
        assert!(matches!(remove(&made.place), Removal::Kept(_)) && wt.join(".env.local").exists());
        // Merged into the repo's branch: nothing would be lost, so it goes; its branch stays.
        sh(&repo, &["merge", "-q", "shop/web"]);
        assert_eq!(dirty(&made.place).unwrap(), None);
        assert_eq!(remove(&made.place), Removal::Removed);
        assert!(!wt.exists() && !base.join(".tower-worktrees/shop").exists());
        assert!(sh(&repo, &["branch", "--list", "shop/web"]).contains("shop/web"));
        assert!(!sh(&repo, &["worktree", "list"]).contains(".tower-worktrees"));
        assert_eq!(remove(&made.place), Removal::Gone);
        // A new file nobody added, or an env file the session changed: kept.
        let made = ensure(&repo, "Docs").unwrap().unwrap();
        let wt = PathBuf::from(&made.place.path);
        std::fs::write(wt.join("notes.txt"), "x\n").unwrap();
        assert!(dirty(&made.place).unwrap().unwrap().contains("notes.txt"));
        std::fs::remove_file(wt.join("notes.txt")).unwrap();
        std::fs::write(wt.join(".env"), "PORT=3009\n").unwrap();
        assert!(dirty(&made.place).unwrap().unwrap().contains(".env"), "an untracked env file that isn't the repo's copy");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// `dirty` says nothing of what git ignores: whoever takes the worktree away can name it.
    #[test]
    fn what_git_ignores_is_named_but_not_what_a_build_makes() {
        let base = temp("ignored");
        let repo = repo(&base, "web");
        std::fs::write(repo.join(".gitignore"), "local/\n*.txt\nnode_modules\ntarget\n.env*\n").unwrap();
        git(&repo, &["add", "-A"]).unwrap();
        git(&repo, &["-c", "user.name=t", "-c", "user.email=t@t", "commit", "-qm", "ignore"]).unwrap();
        std::fs::write(repo.join(".env"), "A=1").unwrap();
        let made = ensure(&repo, "shop").unwrap().unwrap();
        let wt = Path::new(&made.place.path);
        copy_env(&repo, wt);
        assert_eq!(ignored(&made.place), Vec::<String>::new(), "a copy of the repo's .env is no loss");
        for (dir, file) in [("local", "local/plan.md"), ("node_modules/x", "node_modules/x/i.js"), ("packages/a/target", "packages/a/target/o"), ("", "Größen.txt")] {
            std::fs::create_dir_all(wt.join(dir)).unwrap();
            std::fs::write(wt.join(file), "x").unwrap();
        }
        assert_eq!(dirty(&made.place).unwrap(), None, "git shows none of it");
        let mut names = ignored(&made.place);
        names.sort();
        assert_eq!(names, ["Größen.txt", "local/"]);
        // Herdr doesn't answer (tests have none): nobody can say who is in it, so it stays.
        assert_eq!(take_back(&made.place, true), Removal::Kept(NOBODY_SAYS.into()));
        assert!(wt.join("local/plan.md").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_new_file_or_an_env_file_of_its_own_keeps_a_worktree_whatever_git_shows() {
        let base = temp("worktree-unseen");
        let repo = repo(&base, "api");
        // The repo ignores its env files, as most do; the fixture's `.env.local` and `.env` are copied in.
        std::fs::write(repo.join(".gitignore"), "node_modules\n.env*\n").unwrap();
        sh(&repo, &["commit", "-q", "-am", "ignore env files"]);
        let made = ensure(&repo, "Shop").unwrap().unwrap();
        let wt = PathBuf::from(&made.place.path);
        assert_eq!(made.copied, [".env", ".env.local"]);
        assert_eq!(dirty(&made.place).unwrap(), None, "the copies are the repo's own");
        // A key added to the copy during the work is nowhere else, though git ignores the file.
        std::fs::write(wt.join(".env.local"), "KEY=secret\nSTRIPE=sk_live\n").unwrap();
        let why = dirty(&made.place).unwrap().unwrap();
        assert_eq!(why, "1 uncommitted change (.env.local)");
        assert!(matches!(remove(&made.place), Removal::Kept(_)) && wt.join(".env.local").exists());
        // One the session made there, which the repo never had: the same.
        std::fs::write(wt.join(".env.local"), "KEY=secret\n").unwrap();
        std::fs::write(wt.join(".env.test"), "DB=test\n").unwrap();
        assert!(dirty(&made.place).unwrap().unwrap().contains(".env.test"));
        std::fs::remove_file(wt.join(".env.test")).unwrap();
        assert_eq!(dirty(&made.place).unwrap(), None);
        // A git set to show no untracked files (`status.showUntrackedFiles = no`): a new file is still a change.
        sh(&repo, &["config", "status.showUntrackedFiles", "no"]);
        std::fs::write(wt.join("notes.txt"), "x\n").unwrap();
        assert!(dirty(&made.place).unwrap().unwrap().contains("notes.txt"));
        assert!(matches!(remove(&made.place), Removal::Kept(_)) && wt.join("notes.txt").exists());
        std::fs::remove_file(wt.join("notes.txt")).unwrap();
        assert_eq!(remove(&made.place), Removal::Removed);
        let _ = std::fs::remove_dir_all(&base);
    }

    /// A repo's clones, found by their remotes: two of the three a reviewer
    /// had no checkout of (17 Dec) were a clone with another folder name
    /// and one inside another repo's folder.
    #[test]
    fn a_repos_clones_are_found_by_their_remotes_wherever_they_are() {
        let base = temp("clones-of");
        let clone = |at: &str, name: &str, url: &str| {
            let d = repo(&base, at);
            std::fs::write(d.join("which.txt"), at).unwrap();
            sh(&d, &["add", "."]);
            sh(&d, &["commit", "-q", "-m", at]);
            sh(&d, &["remote", "add", name, url]);
            d
        };
        let outer = clone("group/outer", "origin", "https://github.com/o/outer.git");
        let inner = clone("group/outer/inner", "origin", "git@github.com:O/App.git");
        let renamed = clone("stuff/site-redesign", "origin", "https://github.com/o/app");
        let fork = clone("a-fork", "upstream", "https://github.com/o/app.git");
        // Not it: another repo of that name, one whose name only ends alike, a hidden one, an installed one, one out of the roots.
        clone("app", "origin", "https://github.com/else/app.git");
        clone("my-app", "origin", "https://github.com/o/my-app.git");
        clone(".cache/app", "origin", "https://github.com/o/app.git");
        clone("group/node_modules/app", "origin", "https://github.com/o/app.git");
        // Its worktree is the clone's, and a link to it the clone again.
        sh(&renamed, &["worktree", "add", "-q", "--detach", base.join("wt-app").to_str().unwrap()]);
        std::os::unix::fs::symlink(&renamed, base.join("linked")).unwrap();
        let roots = [base.clone()];
        // `origin` before another remote's name, then by path.
        assert_eq!(clones_of("o/app", "", &roots), [inner.clone(), renamed.clone(), fork.clone()]);
        // The one that has the PR's commit before all others.
        let head = sh(&fork, &["rev-parse", "HEAD"]);
        assert_eq!(clones_of("O/App", &head, &roots), [fork, inner, renamed]);
        assert_eq!(clones_of("o/outer", "", &roots), [outer]);
        assert!(clones_of("o/none", "", &roots).is_empty() && clones_of("o/app", "", &[base.join("nowhere")]).is_empty());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_pushed_branch_is_clean() {
        let base = temp("worktree-pushed");
        let repo = repo(&base, "svc");
        let remote = base.join("remote.git");
        sh(&base, &["init", "-q", "--bare", remote.to_str().unwrap()]);
        sh(&repo, &["remote", "add", "origin", remote.to_str().unwrap()]);
        let made = ensure(&repo, "Shop").unwrap().unwrap();
        let wt = PathBuf::from(&made.place.path);
        std::fs::write(wt.join("a.txt"), "a\n").unwrap();
        sh(&wt, &["add", "."]);
        sh(&wt, &["commit", "-q", "-m", "work"]);
        assert!(dirty(&made.place).unwrap().is_some());
        sh(&wt, &["push", "-q", "origin", "shop/svc"]);
        assert_eq!(dirty(&made.place).unwrap(), None, "its commits are on the remote");
        assert_eq!(remove(&made.place), Removal::Removed);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_worktree_someone_works_in_is_known_by_its_folder_or_its_label() {
        use serde_json::json;
        let p = Place { repo: "/w/app".into(), path: "/w/.tower-worktrees/shop/app".into(), branch: "shop/app".into() };
        // Given it by the tower; running in it; running in a folder under it.
        let given = json!({ "address": "t3", "state": "live", "name": "shop-app", "cwd": "/w", "labels": { "tower.worktree": "/w/.tower-worktrees/shop/app" } });
        let inside = json!({ "address": "t4", "state": "live", "cwd": "/w/.tower-worktrees/shop/app" });
        let under = json!({ "address": "t5", "foreground": { "cwd": "/w/.tower-worktrees/shop/app/web" }, "cwd": "/w" });
        assert_eq!(used_by(&p, std::slice::from_ref(&given)).as_deref(), Some("shop-app"));
        assert_eq!(used_by(&p, std::slice::from_ref(&inside)).as_deref(), Some("t4"));
        assert_eq!(used_by(&p, std::slice::from_ref(&under)).as_deref(), Some("t5"));
        // Not one that has ended, one elsewhere, or one in a folder that only begins alike.
        let ended = json!({ "address": "t6", "state": "exited", "cwd": "/w/.tower-worktrees/shop/app" });
        let elsewhere = json!({ "address": "t7", "state": "live", "cwd": "/w/app" });
        let alike = json!({ "address": "t8", "state": "live", "cwd": "/w/.tower-worktrees/shop/app-2" });
        assert_eq!(used_by(&p, &[ended, elsewhere, alike]), None);
        assert_eq!(used_by(&p, &[]), None);
    }

    #[test]
    fn each_session_gets_a_port_nobody_has() {
        assert_eq!(parse_range("3000-3050"), (3000, 3050));
        assert_eq!(parse_range(" 4000 - 4002 "), (4000, 4002));
        assert_eq!(parse_range("5173"), (5173, 5173));
        for bad in ["", "x", "3050-3000", "0-10", "1-2-3"] {
            assert_eq!(parse_range(bad), (3000, 3050), "{bad}");
        }
        let mut taken = BTreeSet::new();
        assert_eq!(free_port((3000, 3002), &taken), Some(3000));
        taken.extend([3000, 3001]);
        assert_eq!(free_port((3000, 3002), &taken), Some(3002));
        taken.insert(3002);
        assert_eq!(free_port((3000, 3002), &taken), None, "all handed out");
        // A port something listens on is passed over while another is free.
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let busy = l.local_addr().unwrap().port();
        if busy < u16::MAX && !listening(busy + 1) {
            let got = pick_port(&format!("{busy}-{}", busy + 1), &BTreeSet::new());
            assert_eq!(got, Some(busy + 1));
        }
        assert_eq!(pick_port(&format!("{busy}"), &BTreeSet::new()), Some(busy), "the only one of the range, in use or not");
        assert_eq!(pick_port(&format!("{busy}"), &BTreeSet::from([busy])), None);
    }

    #[test]
    fn what_a_session_was_given_is_read_from_its_labels_and_said() {
        let t = serde_json::json!({ "labels": { "tower.worktree": "/w/.tower-worktrees/shop/api", "tower.branch": "shop/api", "tower.repo": "/w/api", "tower.port": "3004", "where": "Shop / api" } });
        let g = given(&t);
        assert_eq!((g.worktree.as_deref(), g.branch.as_deref(), g.repo.as_deref(), g.port), (Some("/w/.tower-worktrees/shop/api"), Some("shop/api"), Some("/w/api"), Some(3004)));
        assert_eq!(given(&serde_json::json!({ "labels": { "where": "Shop / api" } })), Given::default());
        let made = Made {
            place: Place { repo: "/w/api".into(), path: "/w/.tower-worktrees/shop/api".into(), branch: "shop/api".into() },
            fresh: true,
            branch_made: true,
            copied: vec![],
            cwd: "/w/.tower-worktrees/shop/api".into(),
        };
        assert_eq!(
            briefing(&made, Some(3004)),
            "You work in a fresh worktree of api at /w/.tower-worktrees/shop/api on branch shop/api; dependencies may need installing; use port 3004 for a dev server."
        );
        let again = Made { fresh: false, copied: vec![], ..made.clone() };
        assert_eq!(briefing(&again, None), "You work in this space's worktree of api at /w/.tower-worktrees/shop/api on branch shop/api, which was there already.");
        assert!(briefing(&Made { copied: vec![".env.local".into()], ..made }, Some(3001)).contains("(.env.local copied from the repo); use port 3001"));
    }
}
