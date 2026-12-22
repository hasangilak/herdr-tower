//! The reviews, in the daemon (see `crate::reviews`): a PR found in a space
//! with review on opens its reviewer (`tower start`, in a checkout of the
//! PR's head of its own), the reviewer's and the owner's `tower review`
//! commands move it, and every 20 seconds (and at once when a space's
//! review is turned off) each review not over is looked at: its PR merged
//! or closed, its space closed or its review off, its reviewer gone. What
//! ends a review ends its reviewer session (`hc kill`, `hc rm`) and takes
//! its checkout away; the record stays in `reviews.json`.
//!
//! The tower passes nothing between the two sessions: they talk directly
//! (`tower queue`). It keeps the record, sends the owner one short note per
//! round that found something critical, and puts a review stuck after
//! three rounds to the user, as one decision about both sessions.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::Duration;

use anyhow::{Result, bail};
use serde_json::{Value, json};

use super::sendq::Fresh;
use super::state::Shared;
use crate::prs::{Pr, Prs};
use crate::reviews::{self, Book, Review};

/// A reviewer that hasn't opened this long after its review began never will.
const OPEN_MS: u64 = 5 * 60_000;

/// A reviewer idle this long with its review open stopped without a word.
const SILENT_MS: u64 = 30 * 60_000;

/// A space as the reviews need it.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SpaceNow {
    /// Its PRs get a reviewer (`missions::reviews_in`).
    pub review: bool,
    /// It is closed or archived.
    pub closed: bool,
    pub goal: String,
    pub done_when: String,
}

/// What the reviews reach outside their store: Herdr, `tower start`, the
/// send queue, the decisions, the record (`Real` in the daemon).
pub trait Hands: Send + Sync {
    /// A terminal as `hc get` has it.
    fn terminal(&self, address: &str) -> Option<Value>;
    /// Whether that terminal is live (and, with `created_ms`, still the
    /// same one). None: Herdr couldn't say.
    fn alive(&self, address: &str, created_ms: Option<u64>) -> Option<bool>;
    /// The reviewer at `address` sits at its prompt: its turn is over, it
    /// asks nobody anything, and no message is on its way to it, or from it to `owner`.
    fn idle(&self, address: &str, owner: &str) -> bool;
    /// The live terminals' names here (None: Herdr couldn't be asked).
    fn names(&self) -> Option<Vec<(String, String)>>;
    fn space(&self, space: &str) -> SpaceNow;
    /// `tower start` with these arguments: what it printed.
    fn start(&self, args: &[String]) -> Result<Value>;
    /// Why one more Claude process in `space` waits now (the disk, or a bug
    /// space's room or memory, `findings::hold_for_space`); None: it may start.
    fn room(&self, _space: &str) -> Option<String> {
        None
    }
    /// The tower merges PRs into dev itself (`[prs] auto_merge`): their reviewer rules on what would hold one.
    fn auto_merge(&self) -> bool {
        false
    }
    fn label(&self, address: &str, labels: &[String]);
    /// Ends a terminal (`hc kill`, then `hc rm`).
    fn end(&self, address: &str);
    /// A quiet note to a session, through the send queue.
    fn note(&self, address: &str, text: &str) -> Result<()>;
    /// A quiet note that stands for one thing (`key`): a newer one takes
    /// the place of one still waiting (`SendQueue::add_keyed_note`).
    fn note_keyed(&self, address: &str, text: &str, key: &str) -> Result<()>;
    /// The decision for a stuck review, about both sessions: its id.
    fn raise(&self, r: &Review) -> Option<String>;
    fn decision_open(&self, id: &str) -> bool;
    /// The decision isn't needed any more (the review is over).
    fn settle(&self, id: &str);
    /// A line in the record (history kind `review`).
    fn record(&self, r: &Review, text: &str);
    /// Installs a reviewer's checkout's own dependencies from its lockfile
    /// (`worktrees::npm_ci`), when the repo's aren't the versions it asks for.
    fn install(&self, dir: &Path) -> Result<()>;
    /// The folders a PR's repo is looked for in, when its session works in
    /// another repo (`projects::roots`).
    fn roots(&self) -> Vec<PathBuf>;
}

#[derive(Clone)]
pub struct Reviews {
    book: Arc<Mutex<Book>>,
    path: PathBuf,
    /// Where a reviewer works when its PR's repo can't be checked out here.
    dir: PathBuf,
    prs: Prs,
    shared: Option<Shared>,
    hands: Arc<dyn Hands>,
    /// Reviews whose reviewer is being opened right now.
    opening: Arc<Mutex<HashSet<String>>>,
    /// Reviews whose reviewer has a push note on its way: the head it
    /// last knew of (where that note says the PR was), until it goes in.
    told: Arc<Mutex<std::collections::HashMap<String, String>>>,
    /// Reviews whose PR's session was seen gone, and since when: each waits
    /// `owner_grace_ms` for that conversation to go on in another terminal
    /// (`carry_over`) before it ends.
    owner_gone: Arc<Mutex<std::collections::HashMap<String, u64>>>,
    owner_grace_ms: u64,
    /// The reviewers that sit idle with their review open, by review: the
    /// address, and for how long (counted by the looks: not while the tower
    /// or the Mac was off).
    idle: Arc<Mutex<std::collections::HashMap<String, (String, super::Waited)>>>,
    /// The heavy parts (opening, ending) run on threads of their own; tests run them in place.
    background: bool,
}

static RUNNING: OnceLock<Reviews> = OnceLock::new();

/// The daemon's, once it runs.
pub fn running() -> Option<&'static Reviews> {
    RUNNING.get()
}

/// `address` is a reviewer's terminal (the daemon's store says so).
pub fn is_reviewer(address: &str) -> bool {
    running().is_some_and(|r| r.reviewer_at(address).is_some())
}

/// What a reviewer is on, for the introductions: "reviewing PR #12 …".
pub fn task_of(address: &str) -> Option<String> {
    let r = running()?.reviewer_at(address)?;
    Some(format!("reviewing {} for critical issues only: {}", r.short(), r.url))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The repo a session works in: the one the tower gave it a worktree of,
/// else the checkout its folder is in (a worktree's own repo).
pub fn repo_of_terminal(t: &Value) -> Option<PathBuf> {
    if let Some(repo) = crate::worktrees::given(t).repo {
        return Some(PathBuf::from(repo));
    }
    let cwd = t["foreground"]["cwd"].as_str().or_else(|| t["cwd"].as_str())?;
    let top = crate::worktrees::toplevel(Path::new(cwd))?;
    Some(crate::worktrees::repo_of(&top).map(|(r, _)| r).unwrap_or(top))
}

/// The Claude account a session runs on: its process's (`accounts`), else
/// the one its command line names (`cca <account> …`, as `tower start` runs it).
pub fn account_of_terminal(t: &Value) -> Option<String> {
    crate::accounts::of_terminal(t).or_else(|| {
        let argv: Vec<&str> = t["argv"].as_array()?.iter().filter_map(Value::as_str).collect();
        let at = argv.iter().position(|a| a.rsplit('/').next() == Some("cca"))?;
        argv.get(at + 1).filter(|a| !a.starts_with('-')).map(|a| a.to_string())
    })
}

/// Each PR's review as the reviews kept at `path` have it. At the start,
/// before the first look at the merge cards: an agreement kept by an older
/// tower doesn't say which branch it is for, and would be a card until then.
pub fn bring(prs: &Prs, path: &std::path::Path) {
    for r in &Book::load_from(path).reviews {
        prs.set_review(&r.key, Some(r.brief()));
    }
}

/// A reviewer's terminal, by its label.
pub fn labelled_reviewer(t: &Value) -> bool {
    t["labels"][reviews::LABEL_ROLE].as_str() == Some("reviewer")
}

impl Reviews {
    pub fn open(prs: Prs, shared: Shared, hands: Arc<dyn Hands>) -> Reviews {
        let mut r = Reviews::at(reviews::path(), reviews::folders_dir(), prs, Some(shared), hands);
        r.background = true;
        r
    }

    pub fn at(path: PathBuf, dir: PathBuf, prs: Prs, shared: Option<Shared>, hands: Arc<dyn Hands>) -> Reviews {
        Reviews {
            book: Arc::new(Mutex::new(Book::load_from(&path))),
            path,
            dir,
            prs,
            shared,
            hands,
            opening: Arc::default(),
            told: Arc::default(),
            owner_gone: Arc::default(),
            owner_grace_ms: crate::reopen::GRACE_MS,
            idle: Arc::default(),
            background: false,
        }
    }

    /// From now on: the state carries the reviews, each PR its review's
    /// word, and every 20 seconds each review not over is looked at.
    pub fn start(&self) {
        let _ = RUNNING.set(self.clone());
        let keys: Vec<String> = lock(&self.book).reviews.iter().map(|r| r.key.clone()).collect();
        for k in &keys {
            self.publish(k);
        }
        let me = self.clone();
        thread::Builder::new()
            .name("reviews".into())
            .spawn(move || {
                // The radar's first look settles first.
                thread::sleep(Duration::from_secs(10));
                loop {
                    let ended = me.sweep();
                    if !ended.is_empty() {
                        eprintln!("[reviews] ended: {}", ended.join(", "));
                    }
                    thread::sleep(Duration::from_secs(20));
                }
            })
            .ok();
    }

    fn save(&self, b: &Book) {
        if let Err(e) = b.save_to(&self.path) {
            eprintln!("[reviews] saving {}: {e:#}", self.path.display());
        }
    }

    /// The PR's chip and the state say where `key`'s review stands.
    fn publish(&self, key: &str) {
        let now = crate::history::now_ms();
        let over = {
            let mut b = lock(&self.book);
            let over = b.touched(key);
            if over.is_some() {
                self.save(&b);
            }
            over
        };
        if let Some(id) = over.filter(|id| self.hands.decision_open(id)) {
            self.hands.settle(&id);
        }
        let (brief, views) = {
            let b = lock(&self.book);
            (b.get(key).map(Review::brief), b.views(now))
        };
        if brief.is_some() {
            self.prs.set_review(key, brief);
        }
        if let Some(s) = &self.shared {
            s.update(|st| st.reviews = views);
        }
    }

    /// The review whose reviewer is at `address` now (not over).
    pub fn reviewer_at(&self, address: &str) -> Option<Review> {
        lock(&self.book).active().find(|r| r.reviewer == address).cloned()
    }

    pub fn get(&self, key: &str) -> Option<Review> {
        lock(&self.book).get(key).cloned()
    }

    fn run(&self, f: impl FnOnce() + Send + 'static) {
        if self.background {
            thread::spawn(f);
        } else {
            f();
        }
    }

    /// A PR changed (`prs::OnChange`): one found now may get its reviewer;
    /// one that closed ends its review.
    pub fn pr_changed(&self, op: &str, pr: &Pr) {
        match op {
            "open" => {
                if let Some(r) = self.found(pr) {
                    let me = self.clone();
                    self.run(move || me.open_reviewer(&r.key));
                }
            }
            "closed" => {
                let why = if pr.state == "merged" { "the PR was merged" } else { "the PR was closed" };
                let (me, key) = (self.clone(), pr.key());
                self.run(move || drop(me.end_review(&key, why)));
            }
            "update" => {
                if let Some((was, r)) = self.reopen(pr) {
                    let me = self.clone();
                    self.run(move || me.review_again(&was, &r.key));
                } else {
                    self.follow(pr);
                }
            }
            _ => {}
        }
    }

    /// Commits pushed to an agreed PR: its review begins again (the old
    /// agreement counts for nothing more), when its space still reviews.
    /// What it was, and what it is now.
    pub fn reopen(&self, pr: &Pr) -> Option<(Review, Review)> {
        if !pr.open() || pr.head_sha.is_empty() {
            return None;
        }
        // Cheap first: most updates are of PRs not agreed, or not moved.
        if !lock(&self.book).get(&pr.key()).is_some_and(|r| r.moved_past(&pr.head_sha)) {
            self.back_at_agreed(pr);
            return None;
        }
        let space = pr.space.clone().filter(|s| !s.trim().is_empty()).or_else(|| self.get(&pr.key()).map(|r| r.space))?;
        let sp = self.hands.space(&space);
        if sp.closed || !sp.review {
            // Nobody reads what was pushed: the user decides on it, not a reviewer who never comes.
            let why = if sp.closed { "new commits since the agreement, and its space is closed" } else { "new commits since the agreement, and reviews are off in its space" };
            let mut b = lock(&self.book);
            let lapsed = b.unread(&pr.key(), why);
            self.save(&b);
            drop(b);
            if let Some(r) = lapsed {
                self.hands.record(&r, &format!("The agreement on {} no longer counts: {why}", r.short()));
                self.publish(&r.key);
            }
            return None;
        }
        let (was, r) = {
            let mut b = lock(&self.book);
            let out = b.reopen(pr, crate::history::now_ms())?;
            lock(&self.opening).insert(pr.key());
            self.save(&b);
            out
        };
        eprintln!("[reviews] {}: {}", r.key, r.line);
        self.hands.record(&r, &format!("{} got commits after its review agreed ({}): it is reviewed again", r.short(), r.line));
        self.publish(&r.key);
        Some((was, r))
    }

    /// Its branch is back at the commit its review agreed on, after commits
    /// nobody read: the agreement counts again.
    fn back_at_agreed(&self, pr: &Pr) {
        let mut b = lock(&self.book);
        if !b.get(&pr.key()).is_some_and(|r| !r.unread.is_empty() && r.agreed_on() == pr.head_sha) {
            return;
        }
        let Some(r) = b.unread(&pr.key(), "") else { return };
        self.save(&b);
        drop(b);
        self.hands.record(&r, &format!("The agreement on {} counts again: its branch is back at that commit", r.short()));
        self.publish(&r.key);
    }

    /// Commits pushed to a PR still under review (a fix, a rebase, a
    /// force-push): its review's head follows GitHub's, and a reviewer
    /// still on its first look is told to review the new head (in a fix
    /// round the owner tells it, and it checks out the PR again).
    pub fn follow(&self, pr: &Pr) -> Option<Review> {
        if pr.head_sha.is_empty() {
            return None;
        }
        let (was, r) = {
            let mut b = lock(&self.book);
            let out = b.follow(pr, crate::history::now_ms())?;
            self.save(&b);
            out
        };
        eprintln!("[reviews] {}: {}", r.key, r.steps.last().map(|s| s.text.as_str()).unwrap_or(""));
        if r.status == reviews::Status::Reviewing && !r.reviewer.is_empty() && !was.is_empty() {
            // One note however many pushes come before it goes in: the newest
            // head, from the head the reviewer knew before the first of them.
            let from = lock(&self.told).entry(r.key.clone()).or_insert(was).clone();
            let text = reviews::pushed_note(&r, &from);
            if let Err(e) = self.hands.note_keyed(&r.reviewer, &text, &reviews::push_key(&r.key)) {
                eprintln!("[reviews] {}: couldn't tell its reviewer {}: {e:#}", r.key, r.reviewer);
            }
        }
        self.publish(&r.key);
        Some(r)
    }

    /// A push note (`reviews::push_key`) as it goes in to `session`: the
    /// PR's head read from GitHub now (the review follows it), and nothing
    /// at all when the review isn't under way with that reviewer any more,
    /// or its checkout is at that head already (it fetched it itself).
    pub fn fresh_push(&self, key: &str, session: &str) -> Fresh {
        let Some(pr_key) = key.strip_prefix(reviews::PUSH_KEY) else { return Fresh::Keep };
        let Some(r) = self.get(pr_key) else { return Fresh::Drop(format!("no review of {pr_key} any more")) };
        if r.status != reviews::Status::Reviewing {
            lock(&self.told).remove(pr_key);
            return Fresh::Drop(format!("the review of {} is {} now", r.short(), r.status.word()));
        }
        if r.reviewer != session {
            return Fresh::Drop(format!("{session} isn't the reviewer of {} any more", r.short()));
        }
        // GitHub's head now (as it was last seen, when GitHub can't be asked).
        let head = crate::prs::fetch(self.prs.gh(), &r.repo, r.number)
            .ok()
            .and_then(|v| v["headRefOid"].as_str().map(String::from))
            .filter(|h| !h.is_empty())
            .unwrap_or_else(|| r.head_sha.clone());
        let r = match self.prs.get(pr_key) {
            Some(mut pr) if !reviews::same_commit(&r.head_sha, &head) => {
                pr.head_sha = head.clone();
                let mut b = lock(&self.book);
                let out = b.follow(&pr, crate::history::now_ms());
                self.save(&b);
                drop(b);
                self.publish(pr_key);
                out.map(|(_, r)| r).unwrap_or(r)
            }
            _ => r,
        };
        let checkout = Some(r.folder.as_str()).filter(|f| !f.is_empty()).and_then(checkout_head);
        let from = lock(&self.told).remove(pr_key);
        if checkout.as_deref().is_some_and(|c| reviews::same_commit(c, &r.head_sha)) {
            return Fresh::Drop(format!("{}'s checkout is at {} already", r.reviewer, &r.head_sha[..r.head_sha.len().min(7)]));
        }
        match checkout.or(from) {
            Some(was) => Fresh::Text(reviews::pushed_note(&r, &was)),
            None => Fresh::Keep,
        }
    }

    /// The agreed reviewer's leftovers go (its session, if it still runs, and its
    /// checkout: the new one is made in the same place), then a new reviewer opens.
    fn review_again(&self, was: &Review, key: &str) {
        self.retire(was);
        self.open_reviewer(key);
    }

    /// A PR found now: its review begins, when it is to have one (kept
    /// before its reviewer opens: never two for one PR).
    pub fn found(&self, pr: &Pr) -> Option<Review> {
        let space = pr.space.clone().unwrap_or_default();
        let on = !space.trim().is_empty() && self.hands.space(&space).review;
        let owner = self.hands.terminal(&pr.session);
        let by_reviewer = owner.as_ref().is_some_and(labelled_reviewer);
        // The PRs open now: their agreed reviews are kept when the store is pruned.
        let open: HashSet<String> = self.prs.list().into_iter().filter(Pr::open).map(|p| p.key()).collect();
        let mut b = lock(&self.book);
        let by_reviewer = by_reviewer || b.is_reviewer(&pr.session, owner.as_ref().and_then(crate::hc::created_ms));
        if let Err(why) = b.wants_reviewer(pr, on, by_reviewer) {
            eprintln!("[reviews] {}: no reviewer ({why})", pr.key());
            return None;
        }
        // Its session's account, unless that one is out of usage (then the default `tower start` picks).
        let account = owner.as_ref().and_then(account_of_terminal).filter(|a| crate::failover::usable(a));
        let r = b.begin(pr, account, owner.as_ref().and_then(crate::hc::created_ms), crate::history::now_ms());
        b.prune(&|k| open.contains(k));
        lock(&self.opening).insert(r.key.clone());
        self.save(&b);
        drop(b);
        eprintln!("[reviews] {}: a reviewer opens for {} ({}) in {space}", r.key, pr.name, pr.session);
        self.publish(&r.key);
        Some(r)
    }

    /// Opens the reviewer of `key`: its checkout, its name, `tower start`.
    /// In a bug space without room (or with memory tight) it waits instead,
    /// under review, and the sweep opens it once there is room.
    pub fn open_reviewer(&self, key: &str) {
        if let Some(space) = self.get(key).map(|r| r.space)
            && let Some(why) = self.hands.room(&space)
        {
            lock(&self.opening).remove(key);
            let first = {
                let mut b = lock(&self.book);
                let was = b.get(key).map(|r| r.waits.is_empty()).unwrap_or(true);
                b.waits(key, &why, crate::history::now_ms());
                self.save(&b);
                was
            };
            if first {
                eprintln!("[reviews] {key}: its reviewer waits to open ({why})");
            }
            self.publish(key);
            return;
        }
        let res = self.try_open(key);
        lock(&self.opening).remove(key);
        if let Err(e) = res {
            let why = format!("its reviewer didn't open: {e:#}");
            eprintln!("[reviews] {key}: {why}");
            if self.end_review(key, &why).is_some() {
                self.to_the_user(key);
            }
        }
    }

    /// Its review is over without agreement and nobody goes on with it: the
    /// PR, if still open, is the user's now, with why. Its session's turn
    /// may never be seen to end, and with neither it would show nowhere.
    fn to_the_user(&self, key: &str) {
        self.prs.wait_for_user(key);
    }

    fn try_open(&self, key: &str) -> Result<()> {
        // GitHub's head now, not the store's last look (up to a poll old): the reviewer
        // starts at the commit the PR is at, and the review says so.
        self.prs.poll(key);
        if let Some(pr) = self.prs.get(key).filter(|p| !p.head_sha.is_empty()) {
            self.follow(&pr);
        }
        let Some(r) = self.get(key) else { bail!("no review of {key}") };
        let owner = self.hands.terminal(&r.owner);
        let taken: Vec<String> = self.hands.names().unwrap_or_default().into_iter().map(|(_, n)| n).collect();
        let name = reviews::reviewer_name(&r.space, &r.repo, r.number, &taken);
        // Its own checkout of the PR's head, beside the space's worktrees; else a folder of its own.
        let made = self.checkout(&r, owner.as_ref().and_then(repo_of_terminal)).map(|(place, repo)| {
            // Its dependencies, to run the tests with: the repo's linked when they are what its
            // lockfile asks for, else its own installed; taken away with the checkout.
            let deps = crate::worktrees::dependencies_for(&repo, &place, &|dir| self.hands.install(dir));
            match &deps {
                crate::worktrees::Deps::Installed { differ } if !differ.is_empty() => {
                    eprintln!("[reviews] {key}: the repo's dependencies aren't its lockfile's ({}): its own installed", differ.join("; "))
                }
                crate::worktrees::Deps::Failed { differ, why } => {
                    eprintln!("[reviews] {key}: the repo's dependencies aren't its lockfile's ({}), and installing its own failed: {why}", differ.join("; "))
                }
                _ => {}
            }
            (place, repo, deps)
        });
        let (folder, of, deps) = match made {
            Ok((place, repo, deps)) => (place, repo.to_string_lossy().into_owned(), Some(deps)),
            Err(e) => {
                eprintln!("[reviews] {key}: no checkout of the PR ({e:#}); it reads the PR with gh");
                let dir = self.dir.join(&name);
                std::fs::create_dir_all(&dir)?;
                (dir, String::new(), None)
            }
        };
        // What it may do there: read and comment; never push, merge or edit.
        let settings = folder.join(".claude/settings.local.json");
        if !settings.exists() {
            std::fs::create_dir_all(folder.join(".claude"))?;
            crate::save::whole(&settings, serde_json::to_vec_pretty(&reviews::reviewer_settings())?)?;
        }
        let folder_s = folder.to_string_lossy().into_owned();
        let r = {
            let mut b = lock(&self.book);
            let r = b.placed(key, &name, &folder_s, &of);
            self.save(&b);
            r
        };
        let Some(r) = r else { bail!("its review is gone") };
        // Over while its checkout was made (its PR closed, its space's review turned off).
        if r.status.over() {
            self.take_checkout(&r);
            return Ok(());
        }
        let sp = self.hands.space(&r.space);
        let mut task = reviews::instructions(&r, &sp.goal, &sp.done_when, deps.as_ref());
        if self.hands.auto_merge()
            && let Some(pr) = self.prs.get(key).filter(|p| crate::prscore::is_dev(&p.base))
        {
            task += &reviews::into_dev_lines(&pr);
        }
        let mut args: Vec<String> = ["start", "--no-act", "--no-watch", "--no-track", "--no-worktree", "--name", &name, "--cwd", &folder_s, "--space", &r.space].map(String::from).to_vec();
        // Its room was asked before its checkout was made (`open_reviewer`): `tower start`
        // doesn't ask again, so a change in those seconds never ends the review.
        args.push("--force".into());
        if let Some(a) = &r.account {
            args.extend(["--account".into(), a.clone()]);
        }
        args.push(task);
        let v = match self.hands.start(&args) {
            Ok(v) => v,
            Err(e) => {
                self.take_checkout(&r);
                return Err(e);
            }
        };
        let Some(address) = v["address"].as_str().filter(|a| !a.is_empty()).map(String::from) else {
            self.take_checkout(&r);
            bail!("tower start printed no address ({v})");
        };
        let created = v["created_ms"].as_u64().or_else(|| self.hands.terminal(&address).as_ref().and_then(crate::hc::created_ms));
        self.hands.label(&address, &[format!("{}=reviewer", reviews::LABEL_ROLE), format!("{}={key}", reviews::LABEL_REVIEW)]);
        let r = {
            let mut b = lock(&self.book);
            let r = b.started(key, &address, created, crate::history::now_ms());
            self.save(&b);
            r
        };
        // It may have ended meanwhile (the PR closed while it opened).
        if let Some(r) = r {
            eprintln!("[reviews] {key}: {name} ({address}) reviews it in {folder_s}");
            self.hands.record(&r, &format!("{name} ({address}) reviews {} for critical issues, for {} ({})", r.short(), r.owner_name, r.owner));
            if r.status.over() {
                self.retire(&r);
            }
        }
        self.publish(key);
        Ok(())
    }

    /// The checkout of `r`'s PR at its head, and the clone it is made from:
    /// the repo its session works in (`own`) when the PR is that repo's,
    /// else a clone of the PR's repo on this Mac. Until 17 Dec a session that
    /// worked in one repo and opened its PR in another got its reviewer no
    /// checkout (the seven reviews without one then were all that): it read
    /// the PR with gh, or cloned the repo itself.
    fn checkout(&self, r: &Review, own: Option<PathBuf>) -> Result<(PathBuf, PathBuf)> {
        let from = |repo: &Path| {
            let place = reviews::checkout_place(repo, &r.space, r.number);
            let rev = crate::worktrees::pr_commit(repo, &r.repo, r.number, &r.head, &r.head_sha)?;
            crate::worktrees::add_detached(repo, &place, &rev).map(|_| place)
        };
        let mut why = match &own {
            Some(repo) => match from(repo) {
                Ok(place) => return Ok((place, repo.clone())),
                Err(e) => format!("{e:#}"),
            },
            None => "its session works in no repo".into(),
        };
        let clones = crate::worktrees::clones_of(&r.repo, &r.head_sha, &self.hands.roots());
        if clones.is_empty() {
            why += &format!("; no clone of {} in the projects folders", r.repo);
        }
        for repo in clones.into_iter().filter(|c| own.as_ref() != Some(c)) {
            match from(&repo) {
                Ok(place) => {
                    crate::worktrees::fetch_base(&repo, &r.repo, &r.base);
                    eprintln!("[reviews] {}: its checkout is made from {} ({why})", r.key, repo.display());
                    return Ok((place, repo));
                }
                Err(e) => why += &format!("; {}: {e:#}", repo.display()),
            }
        }
        bail!(why)
    }

    /// Ends `key`'s review without agreement (`why`), its reviewer and its checkout.
    pub fn end_review(&self, key: &str, why: &str) -> Option<Review> {
        let r = {
            let mut b = lock(&self.book);
            let r = b.end(key, why, crate::history::now_ms())?;
            self.save(&b);
            r
        };
        eprintln!("[reviews] {key}: ended ({why})");
        self.hands.record(&r, &format!("The review of {} ended: {why}", r.short()));
        self.publish(key);
        if !lock(&self.opening).contains(key) {
            self.retire(&r);
        }
        Some(r)
    }

    /// The reviewer session ends, its checkout goes, and a decision about it is settled.
    fn retire(&self, r: &Review) {
        if let Some(id) = r.decision.as_deref().filter(|id| self.hands.decision_open(id)) {
            self.hands.settle(id);
        }
        if !r.reviewer.is_empty() && self.hands.alive(&r.reviewer, r.reviewer_created_ms) == Some(true) {
            self.hands.end(&r.reviewer);
        }
        self.take_checkout(r);
    }

    /// A reviewer's checkout (or its own folder) is taken away.
    fn take_checkout(&self, r: &Review) {
        let folder = Path::new(&r.folder);
        if r.folder.is_empty() || !folder.exists() {
            return;
        }
        if !r.checkout_of.is_empty() {
            if let Err(e) = crate::worktrees::remove_detached(Path::new(&r.checkout_of), folder) {
                eprintln!("[reviews] {}: its checkout stays: {e:#}", r.key);
            }
        } else if folder.starts_with(&self.dir) {
            let _ = std::fs::remove_dir_all(folder);
        }
    }

    /// Every review not over, looked at: its PR closed, its space closed or
    /// its review off, its reviewer gone (or never opened, or silent). The keys ended.
    pub fn sweep(&self) -> Vec<String> {
        self.sweep_at(crate::history::now_ms())
    }

    fn sweep_at(&self, now: u64) -> Vec<String> {
        // Agreed ones whose PR was pushed to since (a push the tower didn't hear while it was down).
        let agreed: Vec<String> = lock(&self.book).reviews.iter().filter(|r| r.status == reviews::Status::Agreed).map(|r| r.key.clone()).collect();
        for key in agreed {
            if let Some(pr) = self.prs.get(&key)
                && let Some((was, r)) = self.reopen(&pr)
            {
                self.review_again(&was, &r.key);
            }
        }
        // Under review, and pushed to since (a fix, a rebase or force-push the tower didn't hear).
        let under: Vec<String> = lock(&self.book).active().map(|r| r.key.clone()).collect();
        for key in under {
            if let Some(pr) = self.prs.get(&key).filter(Pr::open) {
                self.follow(&pr);
            }
        }
        // Reviewers waiting for their bug space's room: opened once there is room (one per sweep).
        let waiting: Vec<Review> = lock(&self.book).active().filter(|r| r.waiting()).cloned().collect();
        if let Some(r) = waiting.into_iter().find(|r| self.hands.room(&r.space).is_none()) {
            lock(&self.opening).insert(r.key.clone());
            eprintln!("[reviews] {}: room now, its reviewer opens", r.key);
            let me = self.clone();
            self.run(move || me.open_reviewer(&r.key));
        }
        let active: Vec<Review> = lock(&self.book).active().cloned().collect();
        lock(&self.idle).retain(|k, _| active.iter().any(|r| r.key == *k));
        let opening = lock(&self.opening).clone();
        let mut ended = vec![];
        for r in active {
            let sp = self.hands.space(&r.space);
            let pr = self.prs.get(&r.key);
            let why = match () {
                _ if pr.as_ref().is_some_and(|p| p.state == "merged") => Some("the PR was merged".to_string()),
                _ if pr.as_ref().is_some_and(|p| p.state == "closed") => Some("the PR was closed".to_string()),
                _ if sp.closed => Some(format!("the space {} was closed", r.space)),
                _ if !sp.review => Some(format!("review was turned off for {}", r.space)),
                _ if opening.contains(&r.key) => None,
                // Nobody is left to fix what it finds (the PR stays the user's to merge),
                // once it has been gone a while: its conversation may go on in another terminal.
                _ if self.hands.alive(&r.owner, r.owner_created_ms) == Some(false) => {
                    let since = *lock(&self.owner_gone).entry(r.key.clone()).or_insert(now);
                    (now.saturating_sub(since) >= self.owner_grace_ms).then(|| "the PR's own session ended".to_string())
                }
                // Waiting for room: under review all the while (its PR's merge waits for it too).
                _ if r.waiting() => None,
                _ if r.reviewer.is_empty() => self.unopened(&r, now),
                _ => match self.hands.alive(&r.reviewer, r.reviewer_created_ms) {
                    Some(false) => Some("its reviewer session ended".to_string()),
                    Some(true) if self.silent(&r, now) => match self.replace(&r, now) {
                        true => None,
                        false => Some("its reviewer stopped without a word, and so did the one before it".to_string()),
                    },
                    _ => None,
                },
            };
            if let Some(why) = why {
                if self.end_review(&r.key, &why).is_some() {
                    if sp.review && !sp.closed {
                        self.to_the_user(&r.key);
                    }
                    ended.push(r.key.clone());
                }
            } else if r.left_alone(now) && pr.as_ref().is_some_and(|p| p.open() && p.held.is_none()) && self.hands.idle(&r.owner, &r.owner) {
                // (Its PR on hold is with the user already; its session at work may be on it now.)
                self.left_alone(&r, now);
            }
        }
        ended
    }

    /// What its reviewer found has lain untouched for a day: the user is asked, on one card.
    fn left_alone(&self, r: &Review, now: u64) {
        let id = self.hands.raise(r).unwrap_or_default();
        let mut b = lock(&self.book);
        b.left(&r.key, &id, now);
        self.save(&b);
        drop(b);
        self.hands.record(r, &format!("Nobody has fixed what {} found in {} for a day: the user is asked", r.reviewer_name, r.short()));
        self.publish(&r.key);
    }

    /// Its reviewer has been idle for `SILENT_MS` with its review open (while
    /// the PR's session fixes what it found, it rightly waits).
    fn silent(&self, r: &Review, now: u64) -> bool {
        let mut idle = lock(&self.idle);
        if r.status != reviews::Status::Reviewing || !self.hands.idle(&r.reviewer, &r.owner) {
            idle.remove(&r.key);
            return false;
        }
        let e = idle.entry(r.key.clone()).or_insert_with(|| (r.reviewer.clone(), super::Waited::from(now)));
        if e.0 != r.reviewer {
            *e = (r.reviewer.clone(), super::Waited::from(now));
        }
        e.1.look(now) >= SILENT_MS
    }

    /// Another reviewer in the place of the silent one, once a review. False: it had one already.
    fn replace(&self, r: &Review, now: u64) -> bool {
        let line = format!("{} ({}) stopped without a word: another reviewer takes over", r.reviewer_name, r.reviewer);
        let taken = {
            let mut b = lock(&self.book);
            let out = b.replace(&r.key, &r.reviewer, &line, now);
            if out.is_some() {
                lock(&self.opening).insert(r.key.clone());
                self.save(&b);
            }
            out
        };
        let Some((was, r)) = taken else {
            // It said something this very moment: looked at again next time.
            return self.get(&r.key).is_none_or(|x| x.status != reviews::Status::Reviewing || x.reviewer != r.reviewer);
        };
        lock(&self.idle).remove(&r.key);
        eprintln!("[reviews] {}: {line}", r.key);
        self.hands.record(&r, &format!("{line} ({})", r.short()));
        self.publish(&r.key);
        let me = self.clone();
        self.run(move || me.review_again(&was, &r.key));
        true
    }

    /// The conversation of the PR session at `from` goes on at `to` (made at
    /// `created_ms`): the reviews it owns are `to`'s, and none ends for
    /// `from` having gone. Their keys.
    pub fn carry_over(&self, from: &str, to: &str, created_ms: Option<u64>) -> Vec<String> {
        let mut b = lock(&self.book);
        let moved = b.carry_over(from, to, created_ms, crate::history::now_ms());
        if moved.is_empty() {
            return moved;
        }
        self.save(&b);
        drop(b);
        for k in &moved {
            lock(&self.owner_gone).remove(k);
            eprintln!("[reviews] {k}: its owner's conversation went on in {to} (it was {from})");
            self.publish(k);
        }
        moved
    }

    /// A review with no reviewer and none opening (the tower restarted while
    /// it opened): one that did open under its name is taken; else, a while
    /// on, it never will.
    fn unopened(&self, r: &Review, now: u64) -> Option<String> {
        if !r.reviewer_name.is_empty()
            && let Some((address, _)) = self.hands.names().unwrap_or_default().into_iter().find(|(_, n)| *n == r.reviewer_name)
        {
            let created = self.hands.terminal(&address).as_ref().and_then(crate::hc::created_ms);
            let mut b = lock(&self.book);
            b.started(&r.key, &address, created, now);
            self.save(&b);
            drop(b);
            self.publish(&r.key);
            return None;
        }
        (now.saturating_sub(r.created_ms) >= OPEN_MS).then(|| "its reviewer didn't open".to_string())
    }

    /// `tower review …`: `list`, `show`, `report`, `agree`, `fixed`, `sweep`.
    pub fn request(&self, action: &str, pr: &str, critical: Option<u32>, text: &str, from: Option<&str>) -> Result<Value> {
        let now = crate::history::now_ms();
        let by = from.map(str::trim).filter(|f| !f.is_empty()).unwrap_or("");
        let find = |b: &Book| -> Result<String> { Ok(b.find(pr, Some(by).filter(|b| !b.is_empty()))?.key.clone()) };
        match action {
            "" | "list" => {
                let b = lock(&self.book);
                let mut list: Vec<&Review> = b.reviews.iter().collect();
                list.sort_by_key(|r| (r.status.over(), std::cmp::Reverse(r.updated_ms)));
                Ok(json!({ "reviews": list.iter().map(|r| r.view()).collect::<Vec<_>>() }))
            }
            "show" => {
                let b = lock(&self.book);
                let key = find(&b)?;
                let view = b.get(&key).map(Review::view);
                drop(b);
                // What it still has to rule on, and what was left for dev.
                let pr = self.prs.get(&key);
                let to_rule: Vec<Value> = pr
                    .iter()
                    .flat_map(crate::into_dev::to_rule)
                    .map(|(kind, what)| json!({ "how": crate::into_dev::rule_how(&key, &kind, "tower"), "kind": kind, "what": what }))
                    .collect();
                let on_dev: Vec<Value> = pr.iter().flat_map(crate::into_dev::owed).map(|c| json!({ "check": c.id, "what": c.what, "how": c.how, "why": c.proof })).collect();
                Ok(json!({ "review": view, "to_rule": to_rule, "on_dev": on_dev }))
            }
            // Its reviewer's ruling on what a word or a path flagged, or on a check left for dev (`crate::into_dev`).
            "flag" | "holds" => {
                let (key, reviewer) = {
                    let b = lock(&self.book);
                    let key = find(&b)?;
                    let reviewer = b.get(&key).map(|r| r.reviewer.clone()).unwrap_or_default();
                    (key, reviewer)
                };
                // The user's own word counts as well, from a shell of theirs in Herdr. A tower's
                // doesn't (the user decides the merge on its card), nor that of a caller it can't name.
                let theirs = by != reviewer && crate::peers::who_is(Some(by), &|t| self.hands.terminal(t)) == crate::peers::Caller::User;
                if !theirs && (by.is_empty() || by != reviewer) {
                    bail!(
                        "only the reviewer of {key} rules on it{}{}",
                        if reviewer.is_empty() { String::new() } else { format!(" ({reviewer})") },
                        if by.is_empty() { ", and the tower can't tell who is calling" } else { "" }
                    );
                }
                let who = if theirs { "user" } else { by };
                let pr = if action == "flag" {
                    self.prs.rule(&key, text, who)?
                } else {
                    // The command line joins its words, and a check a session named itself has several: the
                    // longest name of one left for dev that it begins with, else its first word.
                    let said = text.trim();
                    let left: Vec<String> = self.prs.get(&key).iter().flat_map(crate::into_dev::owed).map(|c| c.id.clone()).collect();
                    let named = |id: &str| said.get(..id.len()).is_some_and(|s| s.eq_ignore_ascii_case(id)) && said[id.len()..].starts_with(char::is_whitespace);
                    let (check, why) = match left.iter().filter(|id| !id.is_empty() && named(id)).max_by_key(|id| id.len()) {
                        Some(id) => said.split_at(id.len()),
                        None => said.split_once(char::is_whitespace).unwrap_or((said, "")),
                    };
                    if check.is_empty() || why.trim().is_empty() {
                        bail!("tower review holds {key} <check> \"<how it can run before the merge>\"");
                    }
                    let pr = self.prs.holds_after_all(&key, check, why, who)?;
                    let note = format!("[tower] Your PR's reviewer says {check} of {key} can run before the merge, so it holds it: {}. Run it now and report it: tower validate {key} {check} passed|failed --evidence \"<what shows it>\"", why.trim());
                    if let Err(e) = self.hands.note(&pr.session, &note) {
                        eprintln!("[reviews] {key}: couldn't tell its session {} about {check}: {e:#}", pr.session);
                    }
                    pr
                };
                if let Some(r) = self.get(&key) {
                    self.hands.record(&r, &format!("{} ruled on {}: {}", if r.reviewer_name.is_empty() { "Its reviewer" } else { &r.reviewer_name }, r.short(), text.trim()));
                }
                Ok(json!({ "pr": key, "to_rule": crate::into_dev::to_rule(&pr).into_iter().map(|(k, _)| k).collect::<Vec<_>>(), "rulings": pr.rulings, "line": pr.score.map(|s| s.line) }))
            }
            "sweep" => Ok(json!({ "ended": self.sweep() })),
            "report" => {
                let Some(n) = critical else { bail!("tower review report <pr> --critical <n> \"<one line>\"") };
                let (rep, key) = {
                    let mut b = lock(&self.book);
                    let key = find(&b)?;
                    let open = b.get(&key).and_then(|r| r.decision.clone()).is_some_and(|id| self.hands.decision_open(&id));
                    let rep = b.report(&key, n, text, by, open, now)?;
                    self.save(&b);
                    (rep, key)
                };
                let r = &rep.review;
                self.hands.record(r, &format!("{} found {n} critical issue{} in {} (round {}): {}", r.reviewer_name, if n == 1 { "" } else { "s" }, r.short(), r.rounds, r.line));
                let mut noted = false;
                if rep.note_owner {
                    match self.hands.note(&r.owner, &reviews::owner_note(r)) {
                        Ok(()) => noted = true,
                        Err(e) => eprintln!("[reviews] {key}: couldn't note its owner {}: {e:#}", r.owner),
                    }
                }
                let mut decision = r.decision.clone();
                if rep.raise
                    && let Some(id) = self.hands.raise(r)
                {
                    let mut b = lock(&self.book);
                    b.decided(&key, &id);
                    self.save(&b);
                    decision = Some(id);
                }
                self.publish(&key);
                let r = self.get(&key).unwrap_or(rep.review.clone());
                Ok(json!({ "review": r.view(), "noted_owner": noted, "decision": decision }))
            }
            "fixed" => {
                let r = {
                    let mut b = lock(&self.book);
                    let key = find(&b)?;
                    let r = b.fixed(&key, text, by, now)?;
                    self.save(&b);
                    r
                };
                self.hands.record(&r, &format!("{} says the critical issues in {} are fixed: {}", r.owner_name, r.short(), r.fixed));
                self.publish(&r.key);
                Ok(json!({ "review": r.view() }))
            }
            "agree" => {
                let key = find(&lock(&self.book))?;
                self.may_agree(&key, by)?;
                let before = self.get(&key).map(|r| r.again_from);
                // The commit it agrees on: the PR's head on GitHub now (into the store too, so
                // the store's next word never takes the review back to an older head), else as last seen.
                self.prs.poll(&key);
                // (A push seen just now began the review again: whoever agreed before isn't its reviewer any more.)
                if self.get(&key).map(|r| r.again_from) != before {
                    bail!("not agreed: commits were pushed to {key} since, and its review began again");
                }
                let (sha, into) = self.prs.get(&key).map(|p| (p.head_sha, p.base)).unwrap_or_default();
                {
                    let mut b = lock(&self.book);
                    let same = b.agree_base(&key, &into);
                    self.save(&b);
                    same?;
                }
                // Merged by the tower once it agrees: what only a word or a path says of it is ruled on
                // first, at this commit (after it, its reviewer is gone and it would be the user's).
                if let Some(p) = self.prs.get(&key).filter(|p| p.open() && self.hands.auto_merge()) {
                    self.rulings_due(&p)?;
                }
                // What its reviewer reviewed: its checkout's commit (where it checked the PR out), else the review's head.
                let reviewed = self.get(&key).map(|r| r.folder).filter(|f| !f.is_empty()).and_then(|f| checkout_head(&f)).unwrap_or_default();
                let r = {
                    let mut b = lock(&self.book);
                    let r = b.agree_at(&key, text, by, &reviewed, &sha, now);
                    // Refused or not, its head as GitHub has it now is kept.
                    self.save(&b);
                    r?
                };
                self.hands.record(&r, &format!("{} and {} agree on {}: {}", r.reviewer_name, r.owner_name, r.short(), r.line));
                self.publish(&r.key);
                // Its reviewer's work is done: it ends (after this answer reached it).
                let (me, done) = (self.clone(), r.clone());
                self.run(move || {
                    if me.background {
                        thread::sleep(Duration::from_secs(3));
                    }
                    // Unless commits came meanwhile and a new review took its place (that retired it).
                    if me.get(&done.key).is_some_and(|r| r.status == reviews::Status::Agreed) {
                        me.retire(&done);
                    }
                });
                Ok(json!({ "review": r.view(), "ends": r.reviewer }))
            }
            other => bail!("tower review {other}: use list, show <pr>, report <pr> --critical <n> \"<line>\", agree <pr> [\"<line>\"], flag <pr> <kind> real|clear \"<why>\", holds <pr> <check> \"<how>\" or fixed <pr> \"<line>\""),
        }
    }

    /// Refused while its reviewer has flags of `pr` to rule on, with how: what
    /// it does is read at its head first, should it have been pushed to.
    fn rulings_due(&self, pr: &crate::prs::Pr) -> Result<()> {
        let mut pr = pr.clone();
        if crate::prscore::is_dev(&pr.base) && pr.score.as_ref().is_some_and(|s| s.sha != pr.head_sha) {
            // (Tests never search the user's checkouts.)
            let roots = if cfg!(test) { vec![] } else { crate::impact::roots() };
            let _ = super::automerge::read_again(&self.prs, &pr, &roots);
            pr = self.prs.get(&pr.key()).unwrap_or(pr);
        }
        let due = crate::into_dev::rule_lines(&pr, "tower");
        if due.is_empty() {
            return Ok(());
        }
        bail!("not agreed yet. {due}Then agree again.")
    }

    /// The tower merges on an agreement (`daemon::automerge`), so only the
    /// PR's reviewer gives one: not the PR's own session, not another, and
    /// not a caller that can't be named. The user, who needs none, merges it.
    fn may_agree(&self, key: &str, by: &str) -> Result<()> {
        let Some(r) = self.get(key) else { bail!("no review of {key}") };
        if !by.is_empty() && by == r.reviewer {
            return Ok(());
        }
        let who = match (r.reviewer.is_empty(), r.reviewer_name.is_empty()) {
            (true, _) => "none is open yet".to_string(),
            (_, true) => r.reviewer.clone(),
            _ => format!("{}, {}", r.reviewer_name, r.reviewer),
        };
        let you = match by {
            "" => "the tower can't tell who is calling: run it in the reviewer's own session".to_string(),
            _ if by == r.owner => format!("you are {by}, the session of the PR itself"),
            _ => format!("you are {by}"),
        };
        bail!("not agreed: only its reviewer agrees on {} ({who}); {you}.", r.short())
    }
}

/// The commit a checkout is at (`git rev-parse HEAD`); None when the
/// folder isn't a checkout of its own (a reviewer's plain folder inside
/// some other repo isn't).
fn checkout_head(folder: &str) -> Option<String> {
    let o = std::process::Command::new("git").args(["-C", folder, "rev-parse", "--show-toplevel", "HEAD"]).output().ok()?;
    if !o.status.success() {
        return None;
    }
    let out = String::from_utf8_lossy(&o.stdout).to_string();
    let mut lines = out.lines();
    let (top, sha) = (lines.next()?.trim(), lines.next()?.trim());
    let canon = |p: &str| std::fs::canonicalize(p).ok();
    (canon(top).is_some() && canon(top) == canon(folder) && sha.len() >= 7).then(|| sha.to_string())
}

/// The daemon's hands: Herdr, this program's `tower start`, the send queue,
/// the decisions and the radar's alerts, the history.
/// Why no reviewer may open in `space` now: the disk's room, in every space; a bug space's own.
fn room_now(space: &str) -> Option<String> {
    crate::disk::hold().or_else(|| crate::findings::hold_for_space(space))
}

pub struct Real {
    pub sendq: super::sendq::SendQueue,
    pub decisions: super::decisions::Decisions,
    pub watches: super::watch::Watches,
}

fn card_of(r: &Review) -> (String, String, Vec<crate::decisions::Opt>) {
    if r.status == reviews::Status::Stuck { reviews::stuck_decision(r) } else { reviews::untouched_decision(r) }
}

/// A review's one card for the user. Stuck: its session and its reviewer are
/// both on it, so the answer goes to both. What the reviewer found untouched
/// for a day: its session's alone, which is to fix it.
fn raise_review(decisions: &super::decisions::Decisions, r: &Review, who: impl Fn(&str, &str) -> Option<crate::decisions::Who>) -> (crate::decisions::Raised, crate::decisions::Decision, bool) {
    let stuck = r.status == reviews::Status::Stuck;
    let (text, detail, options) = card_of(r);
    let reviewer = who(&r.reviewer, &r.reviewer_name).filter(|_| stuck);
    let raise = crate::decisions::Raise { space: Some(r.space.clone()), who: None, why: "review".into(), text, detail, options, by_tower: true };
    decisions.raise_for(raise, who(&r.owner, &r.owner_name).into_iter().chain(reviewer).collect())
}

impl Hands for Real {
    fn terminal(&self, address: &str) -> Option<Value> {
        crate::hc::get(address)
    }

    fn room(&self, space: &str) -> Option<String> {
        room_now(space)
    }

    fn auto_merge(&self) -> bool {
        crate::config::Config::live().prs.auto_merge
    }

    fn alive(&self, address: &str, created_ms: Option<u64>) -> Option<bool> {
        match crate::hc::lookup(address) {
            crate::hc::Lookup::Found(t) => Some(t["state"] == "live" && created_ms.is_none_or(|c| crate::hc::created_ms(&t).is_none_or(|x| x == c))),
            crate::hc::Lookup::Gone => Some(false),
            crate::hc::Lookup::Unreachable(_) => None,
        }
    }

    fn idle(&self, address: &str, owner: &str) -> bool {
        let Some(t) = crate::hc::get(address) else { return false };
        let stopped = matches!(crate::hc::status_live(&t), crate::hc::SessionStatus::Idle | crate::hc::SessionStatus::Done | crate::hc::SessionStatus::Error);
        // (At its account's limit it waits for one: the failover's to bring on.)
        stopped && !super::failover::at_limit(address) && !self.sendq.items().iter().any(|i| i.parked.is_none() && (i.session == address || i.session == owner && i.from.as_ref().is_some_and(|f| f.address == address)))
    }

    fn names(&self) -> Option<Vec<(String, String)>> {
        let list = crate::hc::list_on(None).ok()?;
        Some(list.iter().filter_map(|t| Some((t["address"].as_str()?.to_string(), crate::hc::name(t)?.to_string()))).collect())
    }

    fn space(&self, space: &str) -> SpaceNow {
        let s = crate::spaces::load();
        let m = crate::missions::of(&s, space).map(|(_, m)| m.clone());
        let goal = s.agendas.iter().find(|(k, _)| k.eq_ignore_ascii_case(space.trim())).map(|(_, g)| g.trim().to_string()).unwrap_or_default();
        SpaceNow {
            review: crate::missions::reviews_in(&s, space),
            closed: m.as_ref().is_some_and(|m| m.state == crate::missions::State::Closed || m.archived_ms.is_some()),
            goal,
            done_when: m.map(|m| m.done_when).unwrap_or_default(),
        }
    }

    fn start(&self, args: &[String]) -> Result<Value> {
        let mut cmd = std::process::Command::new(crate::config::tower_bin());
        cmd.args(args);
        let out = crate::hc::output_within(cmd, "tower start", Duration::from_secs(180))?;
        if out.code != 0 {
            bail!("{}{}", out.stderr.trim().trim_start_matches("tower: "), out.stdout.trim());
        }
        serde_json::from_str(out.stdout.trim()).map_err(|_| anyhow::anyhow!("tower start printed {}", out.stdout.trim()))
    }

    fn label(&self, address: &str, labels: &[String]) {
        let mut args = vec!["label", address];
        args.extend(labels.iter().map(String::as_str));
        let _ = crate::hc::run(&args);
    }

    fn end(&self, address: &str) {
        let _ = crate::hc::run(&["kill", address]);
        let _ = crate::hc::run(&["rm", address]);
        eprintln!("[reviews] ended the reviewer {address}");
    }

    fn note(&self, address: &str, text: &str) -> Result<()> {
        self.sendq.add_note(address, text).map(|_| ())
    }

    fn note_keyed(&self, address: &str, text: &str, key: &str) -> Result<()> {
        self.sendq.add_keyed_note(address, text, key).map(|_| ())
    }

    fn raise(&self, r: &Review) -> Option<String> {
        let who = |address: &str, name: &str| -> Option<crate::decisions::Who> {
            let t = crate::hc::get(address).filter(|t| t["state"] == "live")?;
            let name = if name.is_empty() { crate::hc::spoken_name(&t) } else { name.to_string() };
            Some(crate::decisions::Who::new(address, &name))
        };
        let (raised, _, told) = raise_review(&self.decisions, r, who);
        let title = card_of(r).0;
        let entry = crate::history::Entry {
            kind: "raised".into(),
            id: Some(raised.id.clone()),
            session: Some(r.owner.clone()),
            name: Some(r.owner_name.clone()).filter(|n| !n.is_empty()),
            space: Some(r.space.clone()),
            why: Some("review".into()),
            text: title.clone(),
            record: !raised.fresh,
            ..Default::default()
        };
        crate::history::later(move || crate::history::append(entry));
        if told && raised.fresh {
            self.watches.raise(&r.owner, &crate::decisions::said(&r.owner_name, &title, None));
        }
        let why = if r.status == reviews::Status::Stuck { format!("stuck after {} rounds", r.rounds) } else { "untouched for a day".into() };
        eprintln!("[reviews] {}: {why}: {} for the user", r.key, raised.id);
        Some(raised.id)
    }

    fn decision_open(&self, id: &str) -> bool {
        self.decisions.get(id).is_some_and(|d| d.closed_ms.is_none())
    }

    fn settle(&self, id: &str) {
        let _ = self.decisions.dismiss(id);
    }

    fn record(&self, r: &Review, text: &str) {
        let entry = crate::history::Entry {
            kind: "review".into(),
            id: Some(r.key.clone()),
            session: Some(if r.reviewer.is_empty() { r.owner.clone() } else { r.reviewer.clone() }),
            name: Some(if r.reviewer_name.is_empty() { r.owner_name.clone() } else { r.reviewer_name.clone() }).filter(|n| !n.is_empty()),
            space: Some(r.space.clone()),
            status: Some(r.status.word().into()),
            text: text.to_string(),
            record: true,
            ..Default::default()
        };
        crate::history::later(move || crate::history::append(entry));
    }

    fn install(&self, dir: &Path) -> Result<()> {
        crate::worktrees::npm_ci(dir)
    }

    fn roots(&self) -> Vec<PathBuf> {
        crate::projects::roots()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::prs::tests::{fake_gh, serve};

    /// Hands that open nothing: what was asked is written down.
    #[derive(Default)]
    struct Fake {
        calls: Mutex<Vec<String>>,
        started: Mutex<Vec<Vec<String>>>,
        notes: Mutex<Vec<(String, String)>>,
        off: Mutex<HashSet<String>>,
        closed: Mutex<HashSet<String>>,
        gone: Mutex<HashSet<String>>,
        owner: Mutex<Value>,
        open_decisions: Mutex<HashSet<String>>,
        /// The tower merges PRs into dev itself.
        auto: std::sync::atomic::AtomicBool,
        /// Why a new process in a bug space waits now (None: room).
        room: Mutex<Option<String>>,
        /// Run once while a checkout's dependencies install (what happens meanwhile).
        during_install: Mutex<Option<Box<dyn FnOnce() + Send>>>,
        /// Where a PR's repo is looked for when its session works in another.
        roots: Mutex<Vec<PathBuf>>,
        /// The reviewers that sit at their prompt.
        idle: Mutex<HashSet<String>>,
        /// The address the next reviewer opens at (none: t9).
        next: Mutex<Option<String>>,
    }

    impl Hands for Fake {
        fn auto_merge(&self) -> bool {
            self.auto.load(std::sync::atomic::Ordering::SeqCst)
        }
        fn room(&self, _space: &str) -> Option<String> {
            lock(&self.room).clone()
        }
        fn terminal(&self, address: &str) -> Option<Value> {
            match address {
                "t9" => Some(json!({ "address": "t9", "created_ms": 900, "labels": { "tower.role": "reviewer" } })),
                "t40" => Some(json!({ "address": "t40", "name": "tower-shop", "status": { "app": "claude" } })),
                _ => Some(lock(&self.owner).clone()),
            }
        }
        fn alive(&self, address: &str, _: Option<u64>) -> Option<bool> {
            Some(!lock(&self.gone).contains(address))
        }
        fn idle(&self, address: &str, _: &str) -> bool {
            lock(&self.idle).contains(address)
        }
        fn names(&self) -> Option<Vec<(String, String)>> {
            Some(vec![("t3".into(), "fix-login-shop".into())])
        }
        fn space(&self, space: &str) -> SpaceNow {
            SpaceNow { review: !lock(&self.off).contains(space), closed: lock(&self.closed).contains(space), goal: "Fix the login redirect".into(), done_when: String::new() }
        }
        fn start(&self, args: &[String]) -> Result<Value> {
            lock(&self.started).push(args.to_vec());
            let at = lock(&self.next).clone().unwrap_or_else(|| "t9".into());
            Ok(json!({ "address": at, "created_ms": 900 }))
        }
        fn label(&self, address: &str, labels: &[String]) {
            lock(&self.calls).push(format!("label {address} {}", labels.join(" ")));
        }
        fn end(&self, address: &str) {
            lock(&self.calls).push(format!("end {address}"));
        }
        fn note(&self, address: &str, text: &str) -> Result<()> {
            lock(&self.notes).push((address.into(), text.into()));
            Ok(())
        }
        fn note_keyed(&self, address: &str, text: &str, _key: &str) -> Result<()> {
            lock(&self.notes).push((address.into(), text.into()));
            Ok(())
        }
        fn raise(&self, r: &Review) -> Option<String> {
            lock(&self.calls).push(format!("raise {} {} {}", r.key, r.owner, r.reviewer));
            lock(&self.open_decisions).insert("d000000000001".into());
            Some("d000000000001".into())
        }
        fn decision_open(&self, id: &str) -> bool {
            lock(&self.open_decisions).contains(id)
        }
        fn settle(&self, id: &str) {
            lock(&self.calls).push(format!("settle {id}"));
            lock(&self.open_decisions).remove(id);
        }
        fn record(&self, _: &Review, text: &str) {
            lock(&self.calls).push(format!("record {text}"));
        }
        fn install(&self, dir: &Path) -> Result<()> {
            lock(&self.calls).push(format!("install {}", dir.display()));
            let meanwhile = lock(&self.during_install).take();
            if let Some(f) = meanwhile {
                f();
            }
            crate::worktrees::tests::fake_npm_ci(dir)
        }
        fn roots(&self) -> Vec<PathBuf> {
            lock(&self.roots).clone()
        }
    }

    fn setup(name: &str) -> (Reviews, Arc<Fake>, Prs, PathBuf) {
        let base = crate::worktrees::tests::temp(&format!("reviews-{name}"));
        let repo = crate::worktrees::tests::repo(&base, "shop");
        let sha = crate::worktrees::tests::sh(&repo, &["rev-parse", "HEAD"]);
        let gh = fake_gh(&format!("reviews-{name}"));
        serve(&gh, 12, "OPEN", json!([]), &sha);
        let prs = Prs::at(base.join("prs.json"), gh.clone());
        let hands = Arc::new(Fake::default());
        *lock(&hands.owner) = json!({ "address": "t3", "created_ms": 300, "cwd": repo.to_string_lossy(), "argv": ["/bin/zsh", "-lic", "x", "/usr/local/bin/cca", "orca", "-n", "fix-login-shop", "Fix it"] });
        let reviews = Reviews::at(base.join("reviews.json"), base.join("own"), prs.clone(), None, hands.clone());
        (reviews, hands, prs, base)
    }

    /// The PR a session's turn printed: found, and told to the reviews.
    fn found(prs: &Prs, reviews: &Reviews, session: &str, space: &str) {
        let r2 = reviews.clone();
        prs.on_change(Box::new(move |op, pr| r2.pr_changed(op, pr)));
        prs.found(&[("o/app".into(), 12)], session, "shop", Some(space), true);
    }

    /// 27 Nov (a support space's PR): three pushes while its reviewer
    /// worked queued three "its head is now …" notes, each stale by the time
    /// it went in, the last after the reviewer had fetched that head itself.
    /// One note stands for them all (keyed, from the head the reviewer knew
    /// before the first), and as it goes in it says GitHub's head then, or
    /// nothing when the reviewer's checkout is there already.
    #[test]
    fn pushes_under_review_make_one_note_that_says_githubs_head_as_it_goes_in() {
        let (reviews, hands, prs, base) = setup("one-push-note");
        let repo = base.join("shop");
        let sh = |dir: &std::path::Path, args: &[&str]| crate::worktrees::tests::sh(dir, args);
        let gh = prs.gh().to_path_buf();
        found(&prs, &reviews, "t3", "fix-login");
        let place = base.join(".tower-worktrees/fix-login/review-shop-12");
        let began = sh(&place, &["rev-parse", "HEAD"]);
        let key = reviews::push_key("o/app#12");
        let commit = |what: &str| {
            std::fs::write(repo.join("src/nav.txt"), what).unwrap();
            sh(&repo, &["add", "."]);
            sh(&repo, &["commit", "-m", what]);
            sh(&repo, &["rev-parse", "HEAD"])
        };
        // Three pushes, each seen: every note says where the reviewer was before the first.
        let mut heads = vec![];
        for what in ["relay rule", "fallback note", "reply-to order"] {
            let head = commit(what);
            crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &head);
            prs.poll("o/app#12");
            heads.push(head);
        }
        let notes = lock(&hands.notes).clone();
        assert_eq!(notes.len(), 3, "(the queue keeps one of them: sendq's test)");
        for (n, head) in notes.iter().zip(&heads) {
            assert!(n.1.contains(&format!("its head is now {}, not {}", &head[..7], &began[..7])), "{}", n.1);
        }
        assert_eq!(reviews.get("o/app#12").unwrap().head_sha, heads[2]);

        // A fourth push GitHub has, not yet seen by the tower: as the note goes in, it says that one.
        let newest = commit("one more");
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &newest);
        let Fresh::Text(text) = reviews.fresh_push(&key, "t9") else { panic!("a note to send") };
        println!("the one note: {text}");
        assert!(text.contains(&format!("its head is now {}, not {}", &newest[..7], &began[..7])), "{text}");
        assert!(text.contains(&format!("git diff {}..{}", &began[..7], &newest[..7])), "the range to look at: {text}");
        assert_eq!(reviews.get("o/app#12").unwrap().head_sha, newest, "the review follows GitHub's head");

        // The reviewer fetched the head itself: the note would say nothing new.
        sh(&place, &["checkout", "--detach", &newest]);
        assert!(matches!(reviews.fresh_push(&key, "t9"), Fresh::Drop(why) if why.contains("checkout is at")));
        // Another session, or a review that is over: nothing either.
        assert!(matches!(reviews.fresh_push(&key, "t7"), Fresh::Drop(_)));
        reviews.request("agree", "#12", None, "fine", Some("t9")).unwrap();
        assert!(matches!(reviews.fresh_push(&key, "t9"), Fresh::Drop(why) if why.contains("agreed")));
        // The chip names the commit it is agreed on, as the tower has it.
        assert_eq!(prs.get("o/app#12").unwrap().review.unwrap().line, format!("Review: agreed at {}", &newest[..7]));
        // Not a push note: as it was.
        assert_eq!(reviews.fresh_push("other:x", "t9"), Fresh::Keep);
    }

    /// eyzflow#1066 (2026-11-26): a review began again at the head the
    /// tower had last seen, while GitHub's was newer; and a refused agreement
    /// moved the review to GitHub's head but not the store, whose next word
    /// could take it back. The reviewer starts at GitHub's head, fetched into
    /// its checkout, reviews from the agreed commit to it, and the review
    /// never goes back to an older head.
    #[test]
    fn a_review_begun_again_starts_at_githubs_head_and_never_goes_back() {
        let (reviews, hands, prs, base) = setup("fresh-head");
        let repo = base.join("shop");
        let sh = |dir: &std::path::Path, args: &[&str]| crate::worktrees::tests::sh(dir, args);
        let gh = prs.gh().to_path_buf();
        found(&prs, &reviews, "t3", "fix-login");
        let agreed = sh(&repo, &["rev-parse", "HEAD"]);
        reviews.request("agree", "#12", None, "approved", Some("t9")).unwrap();
        let commit = |text: &str| {
            std::fs::write(repo.join("src/nav.txt"), text).unwrap();
            sh(&repo, &["add", "."]);
            sh(&repo, &["commit", "-m", text]);
            sh(&repo, &["rev-parse", "HEAD"])
        };
        // Begun again at B (what the tower saw); by the time its reviewer opens, GitHub is at C.
        let b = commit("pills keep one line");
        let c = commit("a re-fitted menu stays at its end");
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &c);
        {
            let mut book = lock(&reviews.book);
            let seen = crate::prs::Pr { head_sha: b.clone(), ..prs.get("o/app#12").unwrap() };
            book.reopen(&seen, 1).unwrap();
        }
        reviews.open_reviewer("o/app#12");
        let place = base.join(".tower-worktrees/fix-login/review-shop-12");
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((sh(&place, &["rev-parse", "HEAD"]), r.head_sha.clone(), r.again_from.clone()), (c.clone(), c.clone(), agreed.clone()), "its checkout and its review at GitHub's head");
        assert_eq!(prs.get("o/app#12").unwrap().head_sha, c, "the store has GitHub's head too");
        let task = lock(&hands.started).last().unwrap().last().unwrap().clone();
        assert!(task.contains(&format!("git diff {agreed}..HEAD ({c} as this begins")), "from the agreed commit to its checkout's head: {task}");

        // D is pushed; the tower hasn't looked yet. Its reviewer agrees from C: refused, and the
        // review and the store are both at D, so the store's next word keeps it there.
        let d = commit("the note folds to one line");
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &d);
        let addr = r.reviewer.clone();
        assert!(reviews.request("agree", "#12", None, "fine", Some(&addr)).is_err());
        assert_eq!((reviews.get("o/app#12").unwrap().head_sha, prs.get("o/app#12").unwrap().head_sha), (d.clone(), d.clone()));
        reviews.publish("o/app#12");
        prs.poll("o/app#12");
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!(r.head_sha, d, "never back to an older head");
        let moves: Vec<&str> = r.steps.iter().filter(|s| s.what == "pushed").map(|s| s.text.as_str()).collect();
        let to = |from: &str, now: &str| format!("pushed to during the review: {} is now {}", &from[..7], &now[..7]);
        assert_eq!(moves, [to(&b, &c), to(&c, &d)], "forward only: B to C as its reviewer opened, C to D at the refused agreement");
        // At D, its agreement counts.
        sh(&place, &["checkout", "--quiet", "--detach", &d]);
        let v = reviews.request("agree", "#12", None, "fine", Some(&addr)).unwrap();
        assert_eq!(v["review"]["status"], "agreed");
        assert!(prs.get("o/app#12").unwrap().review.unwrap().agreed_at(&d));
    }

    /// A reviewer that stopped without a word, its session still open, keeps
    /// its PR from the user no longer than this: half an hour idle and another
    /// takes over, once; then the PR is the user's, with why.
    #[test]
    fn a_silent_reviewer_is_replaced_once_and_then_the_pr_is_the_users() {
        const MIN: u64 = 60_000;
        let (reviews, hands, prs, base) = setup("silent");
        let r2 = reviews.clone();
        prs.on_change(Box::new(move |op, pr| r2.pr_changed(op, pr)));
        // Its session is kept at work: its turn on the PR is never seen to end.
        prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), false);
        let k = "o/app#12";
        let ended = |c: &str| lock(&hands.calls).iter().filter(|x| *x == c).count();
        let mut at = crate::history::now_ms();
        let mut looks = |minutes: u64| {
            let mut out = vec![];
            for _ in 0..minutes / 2 {
                at += 2 * MIN;
                out.extend(reviews.sweep_at(at));
            }
            out
        };
        // At work for hours: nobody hurries it.
        assert!(looks(180).is_empty());
        // Idle, but at work again before the half hour is over: from the start.
        lock(&hands.idle).insert("t9".into());
        looks(28);
        lock(&hands.idle).clear();
        looks(2);
        lock(&hands.idle).insert("t9".into());
        looks(28);
        // While the PR's session fixes what it found, it rightly waits.
        reviews.request("report", k, Some(1), "The redirect loops", Some("t9")).unwrap();
        looks(120);
        reviews.request("fixed", k, None, "no loop any more", Some("t3")).unwrap();
        looks(28);
        assert_eq!((lock(&hands.started).len(), ended("end t9")), (1, 0));
        // Half an hour of nothing: it ends, and another opens in its place, told where it stood.
        *lock(&hands.next) = Some("t10".into());
        assert!(looks(6).is_empty(), "the review goes on");
        let r = reviews.get(k).unwrap();
        assert_eq!((r.status.word(), r.reviewer.as_str(), r.rounds, r.replaced), ("reviewing", "t10", 1, true));
        assert_eq!((lock(&hands.started).len(), ended("end t9")), (2, 1));
        assert!(base.join(".tower-worktrees/fix-login/review-shop-12").exists(), "its own checkout");
        let task = lock(&hands.started)[1].last().unwrap().clone();
        assert!(task.contains("its first reviewer stopped without a word. It had reported: \"The redirect loops\"; the owner since: \"no loop any more\"."), "{task}");
        assert!(!prs.get(k).unwrap().waiting, "nobody's to merge yet");
        // The one that was replaced has no say any more.
        assert!(reviews.request("agree", k, None, "fine", Some("t9")).is_err());
        // The second one stops as well: over, and the user's, though the session's turn never ended.
        lock(&hands.idle).insert("t10".into());
        assert_eq!(looks(34), [k]);
        assert_eq!((lock(&hands.started).len(), ended("end t10")), (2, 1), "no third one");
        let pr = prs.get(k).unwrap();
        let why = "its reviewer stopped without a word, and so did the one before it";
        assert!(pr.waiting && pr.ready_for_user());
        assert!(crate::prs::gate(&pr).warnings.contains(&format!("Its review ended without agreement: {why}.")), "{:?}", crate::prs::gate(&pr).warnings);
        let dev = Pr { base: "dev".into(), score: Some(Default::default()), impact: Some(Default::default()), ..pr.clone() };
        assert_eq!(crate::prscore::auto_path(&dev, true), crate::prscore::Path::Yours(format!("its review ended without agreement: {why}")));
        let mut b = crate::decisions::Book::default();
        assert_eq!(b.sync_merges(&crate::prscore::for_the_user(&prs.list(), true), 1).fresh.len(), 1, "a merge card");
    }

    /// A review that ends because somebody is gone (its reviewer, or the PR's
    /// own session) leaves the PR to the user, also when no turn's end was
    /// ever seen on it. One the user ended themselves (its space closed, its
    /// review off) brings no card.
    #[test]
    fn a_pr_whose_review_nobody_goes_on_with_is_the_users() {
        for (gone, why) in [("t9", "its reviewer session ended"), ("t3", "the PR's own session ended"), ("", "review was turned off for fix-login")] {
            let (mut reviews, hands, prs, _) = setup(&format!("nobody-{gone}"));
            reviews.owner_grace_ms = 0;
            prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), false);
            let pr = prs.get("o/app#12").unwrap();
            reviews.pr_changed("open", &pr);
            assert!(!prs.get("o/app#12").unwrap().waiting);
            match gone {
                "" => lock(&hands.off).insert("fix-login".into()),
                a => lock(&hands.gone).insert(a.into()),
            };
            assert_eq!(reviews.sweep(), ["o/app#12"], "{why}");
            let pr = prs.get("o/app#12").unwrap();
            assert_eq!((pr.review.as_ref().unwrap().why.as_str(), pr.waiting), (why, !gone.is_empty()));
            let mut b = crate::decisions::Book::default();
            assert_eq!(b.sync_merges(&crate::prscore::for_the_user(&prs.list(), true), 1).fresh.len(), usize::from(!gone.is_empty()), "{why}");
        }
    }

    /// One replaced for one commit has its reviewer replaced again for the next.
    #[test]
    fn a_review_begun_again_may_have_its_reviewer_replaced_again() {
        let mut b = Book::default();
        let pr = Pr { repo: "o/app".into(), number: 12, state: "open".into(), head_sha: "aaaaaaa1".into(), session: "t3".into(), ..Default::default() };
        b.begin(&pr, None, None, 1);
        b.started("o/app#12", "t9", None, 2);
        assert!(b.replace("o/app#12", "t8", "x", 3).is_none(), "not the one on it");
        assert!(b.replace("o/app#12", "t9", "x", 3).is_some());
        b.started("o/app#12", "t10", None, 4);
        assert!(b.replace("o/app#12", "t10", "x", 5).is_none(), "once");
        b.agree("o/app#12", "fine", "t10", "aaaaaaa1", 6).unwrap();
        b.reopen(&Pr { head_sha: "bbbbbbb2".into(), ..pr }, 7).unwrap();
        b.started("o/app#12", "t11", None, 8);
        assert!(b.replace("o/app#12", "t11", "x", 9).is_some());
    }

    #[test]
    fn a_pr_found_opens_one_reviewer_in_a_checkout_of_its_head() {
        let (reviews, hands, prs, base) = setup("open");
        found(&prs, &reviews, "t3", "fix-login");
        let started = lock(&hands.started).clone();
        assert_eq!(started.len(), 1, "one reviewer");
        let args = &started[0];
        let place = base.join(".tower-worktrees/fix-login/review-shop-12");
        let want: Vec<String> = ["start", "--no-act", "--no-watch", "--no-track", "--no-worktree", "--name", "fix-login-review-app-12", "--cwd", &place.to_string_lossy(), "--space", "fix-login"]
            .map(String::from)
            .to_vec();
        assert_eq!(&args[..want.len()], &want[..], "{args:?}");
        // It names no model: `tower start` gives it the sessions' (`[sessions] model`).
        assert!(!args.iter().any(|a| a == "--model" || a == "--effort"), "{args:?}");
        let task = args.last().unwrap();
        assert!(task.contains("You are the reviewer of PR #12 in o/app") && task.contains("CRITICAL issues only") && task.contains("tower queue t3"), "{task}");
        assert!(task.contains("The space's goal: \"Fix the login redirect\""));
        // A checkout detached at the PR's head, that may not push or edit.
        let head = crate::worktrees::tests::sh(&place, &["rev-parse", "HEAD"]);
        assert_eq!(head, crate::worktrees::tests::sh(&base.join("shop"), &["rev-parse", "HEAD"]));
        assert_eq!(crate::worktrees::tests::sh(&place, &["rev-parse", "--abbrev-ref", "HEAD"]), "HEAD", "detached: on no branch");
        let s: Value = serde_json::from_str(&std::fs::read_to_string(place.join(".claude/settings.local.json")).unwrap()).unwrap();
        assert!(s["permissions"]["deny"].as_array().unwrap().iter().any(|d| d == "Bash(git push:*)"));
        // Labelled as a reviewer, kept, and on the PR's chip.
        assert!(lock(&hands.calls).iter().any(|c| c == "label t9 tower.role=reviewer tower.review=o/app#12"));
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.reviewer.as_str(), r.reviewer_name.as_str(), r.owner.as_str(), r.checkout_of.is_empty()), ("t9", "fix-login-review-app-12", "t3", false));
        // On the owner's account.
        assert_eq!(r.account.as_deref(), Some("orca"));
        let at = args.iter().position(|a| a == "--account").expect("--account");
        assert_eq!(args[at + 1], "orca");
        assert_eq!(prs.get("o/app#12").unwrap().review.unwrap().line, "Reviewing…");
        assert!(reviews.reviewer_at("t9").is_some() && reviews.reviewer_at("t3").is_none());
        // Found again (its turn ends on it once more): no second reviewer.
        prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), true);
        assert!(reviews.found(&prs.get("o/app#12").unwrap()).is_none());
        assert_eq!(lock(&hands.started).len(), 1);
        let _ = std::fs::remove_dir_all(base);
    }

    /// A PR of `o/app` whose session works in another repo (`shop`, with
    /// no remote): its head is on GitHub (`o/app.git`) as `pull/12/head`,
    /// and no clone here has it. Returns that head.
    fn pr_elsewhere(base: &Path) -> String {
        use crate::worktrees::tests::{repo, sh};
        let github = base.join("github/o/app.git");
        std::fs::create_dir_all(&github).unwrap();
        sh(&github, &["init", "-q", "--bare"]);
        let first = repo(base, "first");
        std::fs::write(first.join("app.txt"), "the app\n").unwrap();
        sh(&first, &["add", "."]);
        sh(&first, &["commit", "-q", "-m", "the app"]);
        sh(&first, &["push", "-q", github.to_str().unwrap(), "HEAD:refs/heads/main"]);
        std::fs::write(first.join("fix.txt"), "the fix\n").unwrap();
        sh(&first, &["add", "."]);
        sh(&first, &["commit", "-q", "-m", "the fix"]);
        sh(&first, &["push", "-q", github.to_str().unwrap(), "HEAD:refs/pull/12/head"]);
        let head = sh(&first, &["rev-parse", "HEAD"]);
        std::fs::remove_dir_all(&first).unwrap();
        head
    }

    /// 17 Dec: a session worked in one repo and opened its PR in another,
    /// cloned here too. Its reviewer got no checkout ("… has no remote for
    /// …"), and read the PR with gh from an empty folder. Now the checkout
    /// is made from that repo's clone, found by its remote: here under
    /// another name and inside another repo's folder, and without the PR's
    /// head yet or the newest of its base branch. The clone stays as it was
    /// (its `origin/main` is brought up to date), and the checkout goes with
    /// the review.
    #[test]
    fn a_pr_in_another_repo_than_its_sessions_gets_its_checkout_from_that_repos_clone() {
        use crate::worktrees::tests::{repo, sh};
        let (reviews, hands, prs, base) = setup("elsewhere");
        let head = pr_elsewhere(&base);
        let work = base.join("work");
        // A folder with the repo's name that is another repo: never taken.
        let named = repo(&work, "app");
        sh(&named, &["remote", "add", "origin", "https://github.com/o/other.git"]);
        let outer = repo(&work, "outer");
        sh(&outer, &["clone", "-q", base.join("github/o/app.git").to_str().unwrap(), "old-name"]);
        let clone = outer.join("old-name");
        // Since the clone was last fetched, its base branch moved on and the PR was rebased onto it.
        let head = {
            sh(&base, &["clone", "-q", base.join("github/o/app.git").to_str().unwrap(), "on"]);
            let on = base.join("on");
            std::fs::write(on.join("merged-since.txt"), "someone else's\n").unwrap();
            sh(&on, &["add", "."]);
            sh(&on, &["commit", "-q", "-m", "merged since"]);
            sh(&on, &["push", "-q", "origin", "HEAD:refs/heads/main"]);
            sh(&on, &["fetch", "-q", "origin", "pull/12/head"]);
            sh(&on, &["cherry-pick", &head]);
            sh(&on, &["push", "-q", "-f", "origin", "HEAD:refs/pull/12/head"]);
            sh(&on, &["rev-parse", "HEAD"])
        };
        *lock(&hands.roots) = vec![work.clone()];
        serve(prs.gh(), 12, "OPEN", json!([]), &head);
        let state = |r: &Path| [sh(r, &["status", "--porcelain"]), sh(r, &["rev-parse", "HEAD"]), sh(r, &["branch", "-a"])];
        let (was, outer_was, shop_was) = (state(&clone), state(&outer), state(&base.join("shop")));

        found(&prs, &reviews, "t3", "fix-login");
        let place = outer.join(".tower-worktrees/fix-login/review-old-name-12");
        let started = lock(&hands.started).clone();
        assert_eq!(started.len(), 1, "one reviewer");
        let cwd = started[0].iter().position(|a| a == "--cwd").unwrap();
        assert_eq!(started[0][cwd + 1], place.to_string_lossy());
        assert!(started[0].last().unwrap().contains("You work in a checkout of the PR's head"), "{}", started[0].last().unwrap());
        assert_eq!(sh(&place, &["rev-parse", "HEAD"]), head, "at the PR's head, fetched");
        assert!(place.join("fix.txt").exists() && place.join(".claude/settings.local.json").exists());
        assert_eq!(sh(&place, &["diff", "--name-only", "origin/main...HEAD"]), "fix.txt", "the PR's own changes, not what was merged since the clone's last fetch");
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.folder.as_str(), r.checkout_of.as_str()), (&*place.to_string_lossy(), &*clone.to_string_lossy()));
        // Nobody's own folder changed: not the clone, the repo around it, or the session's.
        assert_eq!((state(&clone), state(&outer), state(&base.join("shop"))), (was, outer_was, shop_was));

        // The review over, its checkout goes, and the clone knows of none.
        reviews.end_review("o/app#12", "the PR was merged");
        assert!(!place.exists());
        assert_eq!(sh(&clone, &["worktree", "list"]).lines().count(), 1);
        let _ = std::fs::remove_dir_all(base);
    }

    /// No clone of the PR's repo here, or none that can fetch its head: the
    /// reviewer opens all the same, in a folder of its own, and reads the PR
    /// with gh.
    #[test]
    fn a_pr_whose_repo_isnt_cloned_here_is_still_reviewed() {
        use crate::worktrees::tests::{repo, sh};
        for broken in [false, true] {
            let (reviews, hands, prs, base) = setup(&format!("nowhere-{broken}"));
            let head = pr_elsewhere(&base);
            let work = base.join("work");
            let other = repo(&work, "app");
            let gone = base.join(if broken { "gone/o/app.git" } else { "gone/o/other.git" });
            sh(&other, &["remote", "add", "origin", gone.to_str().unwrap()]);
            *lock(&hands.roots) = vec![work];
            serve(prs.gh(), 12, "OPEN", json!([]), &head);
            found(&prs, &reviews, "t3", "fix-login");
            let r = reviews.get("o/app#12").unwrap();
            assert_eq!((r.reviewer.as_str(), r.checkout_of.as_str()), ("t9", ""));
            assert_eq!(r.folder, base.join("own/fix-login-review-app-12").to_string_lossy());
            assert!(lock(&hands.started)[0].last().unwrap().contains("a folder of your own: read the PR with gh pr diff 12"));
            assert_eq!(sh(&other, &["worktree", "list"]).lines().count(), 1);
            let _ = std::fs::remove_dir_all(base);
        }
    }

    /// 7 Dec: the reviewer's checkout had the repo's node_modules linked,
    /// older than the PR's lockfile asked for, and lint failed for that, in
    /// files the PR never touched. Now the checkout gets its own install from
    /// its lockfile, the reviewer is told so, and the repo's stay as they are.
    #[test]
    fn a_reviewer_whose_repo_has_other_dependency_versions_than_the_prs_lockfile_gets_its_own() {
        let (reviews, hands, prs, base) = setup("stale-deps");
        let repo = base.join("shop");
        let sh = |args: &[&str]| crate::worktrees::tests::sh(&repo, args);
        let npm_lock = json!({ "lockfileVersion": 3, "packages": { "": {}, "node_modules/next": { "version": "16.4.6" } } });
        std::fs::write(repo.join("package-lock.json"), npm_lock.to_string()).unwrap();
        sh(&["add", "package-lock.json"]);
        sh(&["commit", "-q", "-m", "next 16.4.6"]);
        let head = sh(&["rev-parse", "HEAD"]);
        serve(prs.gh(), 12, "OPEN", json!([]), &head);
        // Pulled, never installed: the repo's own are older than its lockfile.
        std::fs::create_dir_all(repo.join("node_modules/next")).unwrap();
        std::fs::write(repo.join("node_modules/next/package.json"), r#"{"version":"16.2.4"}"#).unwrap();
        found(&prs, &reviews, "t3", "fix-login");
        let place = base.join(".tower-worktrees/fix-login/review-shop-12");
        assert!(lock(&hands.calls).contains(&format!("install {}", place.display())), "{:?}", lock(&hands.calls));
        let own = place.join("node_modules");
        assert!(!std::fs::symlink_metadata(&own).unwrap().file_type().is_symlink(), "its own, not the repo's linked");
        assert!(std::fs::read_to_string(own.join("next/package.json")).unwrap().contains("16.4.6"));
        let task = lock(&hands.started)[0].last().unwrap().clone();
        assert!(task.contains("aren't the versions the PR's lockfile asks for (next 16.2.4, not 16.4.6), so the tower installed your checkout's own from it (npm ci"), "{task}");
        assert!(task.contains("is the dependencies', not the PR's: not critical"), "{task}");
        // Its review over: the checkout goes with its install; the repo's own stay.
        reviews.end_review("o/app#12", "test over");
        assert!(!place.exists());
        assert!(std::fs::read_to_string(repo.join("node_modules/next/package.json")).unwrap().contains("16.2.4"));
        let _ = std::fs::remove_dir_all(base);
    }

    /// A review begun again (commits after its agreement) opens a new
    /// reviewer, whose checkout may take minutes to install its dependencies:
    /// a sweep meanwhile doesn't end it as a reviewer that never opened (it
    /// is `opening` from `reopen` on).
    #[test]
    fn a_sweep_while_a_reviewer_begun_again_installs_its_dependencies_leaves_it_opening() {
        let (reviews, hands, prs, base) = setup("again-installs");
        let repo = base.join("shop");
        let sh = |args: &[&str]| crate::worktrees::tests::sh(&repo, args);
        let npm_lock = json!({ "lockfileVersion": 3, "packages": { "": {}, "node_modules/next": { "version": "16.4.6" } } });
        std::fs::write(repo.join("package-lock.json"), npm_lock.to_string()).unwrap();
        sh(&["add", "package-lock.json"]);
        sh(&["commit", "-q", "-m", "next 16.4.6"]);
        serve(prs.gh(), 12, "OPEN", json!([]), &sh(&["rev-parse", "HEAD"]));
        std::fs::create_dir_all(repo.join("node_modules/next")).unwrap();
        std::fs::write(repo.join("node_modules/next/package.json"), r#"{"version":"16.2.4"}"#).unwrap();
        found(&prs, &reviews, "t3", "fix-login");
        reviews.request("agree", "#12", None, "approved", Some("t9")).unwrap();
        // Begun long ago: a reviewer not open by now would count as never opening.
        for r in lock(&reviews.book).reviews.iter_mut() {
            r.created_ms = 0;
        }
        let (me, ended) = (reviews.clone(), Arc::new(Mutex::new(vec![])));
        let seen = ended.clone();
        *lock(&hands.during_install) = Some(Box::new(move || *lock(&seen) = me.sweep()));
        std::fs::write(repo.join("src/demo.txt"), "a demo").unwrap();
        sh(&["add", "."]);
        sh(&["commit", "-q", "-m", "a demo"]);
        serve(prs.gh(), 12, "OPEN", json!([]), &sh(&["rev-parse", "HEAD"]));
        prs.poll("o/app#12");
        assert!(lock(&hands.during_install).is_none(), "the sweep ran while it installed");
        assert!(lock(&ended).is_empty(), "nothing ended: {:?}", lock(&ended));
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.status, r.reviewer.as_str()), (reviews::Status::Reviewing, "t9"));
        assert_eq!(lock(&hands.started).len(), 2, "the new reviewer opened");
        let _ = std::fs::remove_dir_all(base);
    }

    /// A bug space with no room (or memory tight): its PR's reviewer waits,
    /// under review all the while (never ended for not having opened, its
    /// chip says why), and opens once there is room.
    #[test]
    fn a_reviewer_waits_for_its_bug_spaces_room_and_opens_once_there_is_some() {
        let (reviews, hands, prs, base) = setup("waits");
        *lock(&hands.room) = Some("memory is tight: macOS reports memory pressure warning".into());
        found(&prs, &reviews, "t3", "fix-login");
        assert!(lock(&hands.started).is_empty(), "no reviewer while there is no room");
        let r = reviews.get("o/app#12").unwrap();
        assert!(r.waiting() && r.status == reviews::Status::Reviewing && r.reviewer.is_empty(), "{r:?}");
        assert_eq!(prs.get("o/app#12").unwrap().review.unwrap().line, "Review waits to open: memory is tight: macOS reports memory pressure warning");
        // Long past the time a reviewer has to open: still under review, nothing ended.
        for r in lock(&reviews.book).reviews.iter_mut() {
            r.created_ms = 0;
        }
        assert!(reviews.sweep().is_empty());
        assert!(reviews.get("o/app#12").unwrap().waiting());
        // Room again: the sweep opens it (its start doesn't ask for room a second time).
        *lock(&hands.room) = None;
        reviews.sweep();
        assert_eq!(lock(&hands.started).len(), 1);
        assert!(lock(&hands.started)[0].iter().any(|a| a == "--force"));
        let r = reviews.get("o/app#12").unwrap();
        assert!(!r.waiting() && r.waits.is_empty() && r.reviewer == "t9", "{r:?}");
        assert_eq!(prs.get("o/app#12").unwrap().review.unwrap().line, "Reviewing…");
        assert!(r.steps.iter().any(|s| s.what == "waits"));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn no_reviewer_where_review_is_off_nor_for_a_reviewers_own_pr() {
        let (reviews, hands, prs, base) = setup("off");
        lock(&hands.off).insert("fix-login".into());
        found(&prs, &reviews, "t3", "fix-login");
        assert!(lock(&hands.started).is_empty() && reviews.get("o/app#12").is_none());
        assert!(prs.get("o/app#12").unwrap().review.is_none(), "no review on its chip");
        let (reviews, hands, prs, base2) = setup("own");
        // t9 is labelled a reviewer: a PR it opens gets none.
        found(&prs, &reviews, "t9", "fix-login");
        assert!(lock(&hands.started).is_empty() && reviews.get("o/app#12").is_none());
        let _ = std::fs::remove_dir_all(base);
        let _ = std::fs::remove_dir_all(base2);
    }

    #[test]
    fn reports_note_the_owner_raise_once_when_stuck_and_agreement_ends_the_reviewer() {
        let (reviews, hands, prs, base) = setup("rounds");
        found(&prs, &reviews, "t3", "fix-login");
        let v = reviews.request("report", "o/app#12", Some(2), "a crash on empty carts; SQL injection", Some("t9")).unwrap();
        assert_eq!((v["noted_owner"].as_bool(), v["review"]["status"].as_str(), v["review"]["chip"].as_str()), (Some(true), Some("changes"), Some("Review: 2 critical, round 1")));
        let notes = lock(&hands.notes).clone();
        assert_eq!(notes.len(), 1);
        assert_eq!(notes[0].0, "t3");
        assert!(notes[0].1.contains("left 2 critical comments on PR #12 (o/app, branch ") && !notes[0].1.contains("SQL"), "{}", notes[0].1);
        assert_eq!(prs.get("o/app#12").unwrap().review.unwrap().line, "Review: 2 critical, round 1");
        assert!(crate::prs::gate(&prs.get("o/app#12").unwrap()).warnings.iter().any(|w| w.starts_with("The review isn't agreed")), "the merge card says so");
        reviews.request("fixed", "#12", None, "fixed both", Some("t3")).unwrap();
        reviews.request("report", "#12", Some(1), "still one", Some("t9")).unwrap();
        let v = reviews.request("report", "#12", Some(1), "still one", Some("t9")).unwrap();
        assert_eq!((v["review"]["status"].as_str(), v["decision"].as_str()), (Some("stuck"), Some("d000000000001")));
        assert_eq!(lock(&hands.notes).len(), 2, "round 3 isn't noted: the user decides");
        assert_eq!(lock(&hands.calls).iter().filter(|c| c.starts_with("raise ")).count(), 1);
        assert!(lock(&hands.calls).iter().any(|c| c == "raise o/app#12 t3 t9"));
        // Another round while the decision waits: nothing.
        reviews.request("report", "#12", Some(1), "still one", Some("t9")).unwrap();
        assert_eq!((lock(&hands.notes).len(), lock(&hands.calls).iter().filter(|c| c.starts_with("raise ")).count()), (2, 1));
        // Agreed: the reviewer ends, its checkout goes, the decision is settled; the record stays.
        let v = reviews.request("agree", "#12", None, "approved", Some("t9")).unwrap();
        assert_eq!(v["review"]["status"], "agreed");
        let calls = lock(&hands.calls).clone();
        assert!(calls.contains(&"end t9".to_string()) && calls.contains(&"settle d000000000001".to_string()), "{calls:?}");
        assert!(!base.join(".tower-worktrees/fix-login/review-shop-12").exists());
        assert!(prs.get("o/app#12").unwrap().review.unwrap().line.starts_with("Review: agreed at "), "the chip names the commit it is agreed on");
        assert!(crate::prs::gate(&prs.get("o/app#12").unwrap()).warnings.iter().all(|w| !w.contains("review")));
        assert!(reviews.request("report", "#12", Some(1), "x", Some("t9")).is_err());
        let list = reviews.request("list", "", None, "", None).unwrap();
        assert_eq!(list["reviews"][0]["status"], "agreed");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_push_to_an_agreed_pr_reopens_its_review_for_a_new_reviewer() {
        let (reviews, hands, prs, base) = setup("again");
        let repo = base.join("shop");
        let first = crate::worktrees::tests::sh(&repo, &["rev-parse", "HEAD"]);
        let gh = prs.gh().to_path_buf();
        found(&prs, &reviews, "t3", "fix-login");
        // Agreed at the head GitHub has now: the merge card and auto-merge count it.
        let v = reviews.request("agree", "#12", None, "approved", Some("t9")).unwrap();
        assert_eq!((v["review"]["status"].as_str(), v["review"]["agreed_sha"].as_str()), (Some("agreed"), Some(first.as_str())));
        let pr = prs.get("o/app#12").unwrap();
        let brief = pr.review.clone().unwrap();
        assert_eq!((brief.status.as_str(), brief.sha.as_str()), ("agreed", first.as_str()));
        assert!(brief.agreed_at(&pr.head_sha) && crate::prs::gate(&pr).warnings.iter().all(|w| !w.contains("review")));
        assert_eq!(lock(&hands.started).len(), 1);
        assert!(lock(&hands.calls).contains(&"end t9".to_string()), "the agreed reviewer ended");
        // Seen again at the same head: nothing reopens.
        prs.poll("o/app#12");
        assert_eq!(reviews.get("o/app#12").unwrap().status, reviews::Status::Agreed);

        // The owner pushes a new commit after the agreement.
        std::fs::write(repo.join("src/demo.txt"), "a screenshot demo").unwrap();
        crate::worktrees::tests::sh(&repo, &["add", "."]);
        crate::worktrees::tests::sh(&repo, &["commit", "-m", "Show a real screenshot demo"]);
        let second = crate::worktrees::tests::sh(&repo, &["rev-parse", "HEAD"]);
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &second);
        lock(&hands.calls).clear();
        prs.poll("o/app#12");

        // Its review reset: reviewing again from round 0, the old agreement kept only as where it began again.
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.status, r.rounds, r.critical), (reviews::Status::Reviewing, 0, 0));
        assert_eq!((r.head_sha.as_str(), r.again_from.as_str(), r.agreed_sha.as_str()), (second.as_str(), first.as_str(), ""));
        assert_eq!(r.steps.iter().filter(|s| s.what == "reopened").count(), 1);
        assert!(r.line.starts_with(&format!("new commits since the agreement on {}", &first[..7])), "{}", r.line);
        // The old agreement no longer counts: the chip, the merge card, its readiness, auto-merge.
        let pr = prs.get("o/app#12").unwrap();
        let brief = pr.review.clone().unwrap();
        assert_eq!((brief.status.as_str(), brief.line.as_str(), brief.sha.as_str()), ("reviewing", "Reviewing…", ""));
        assert!(crate::prs::gate(&pr).warnings.iter().any(|w| w.starts_with("The review isn't done")), "{:?}", crate::prs::gate(&pr).warnings);
        assert!(!pr.ready_for_user(), "no merge card while its new commits are reviewed");
        // A new reviewer, in a checkout of the new head, told what changed since the agreement.
        let started = lock(&hands.started).clone();
        assert_eq!(started.len(), 2, "a fresh reviewer");
        let task = started[1].last().unwrap();
        assert!(task.contains(&format!("An earlier review agreed on it at {first}")) && task.contains(&format!("git diff {first}..HEAD ({second} as this begins")), "{task}");
        let place = base.join(".tower-worktrees/fix-login/review-shop-12");
        assert_eq!(crate::worktrees::tests::sh(&place, &["rev-parse", "HEAD"]), second, "its checkout is of the new head");
        assert_eq!((r.reviewer.as_str(), r.checkout_of.is_empty()), ("t9", false));
        assert!(lock(&hands.calls).iter().any(|c| c.starts_with("record PR #12 (o/app) got commits after its review agreed")), "{:?}", lock(&hands.calls));
        // Seen again: still one reopening, one new reviewer.
        prs.poll("o/app#12");
        assert_eq!((reviews.get("o/app#12").unwrap().steps.iter().filter(|s| s.what == "reopened").count(), lock(&hands.started).len()), (1, 2));
        // The new reviewer agrees at the new head: it counts again.
        reviews.request("agree", "#12", None, "the demo is fine", Some("t9")).unwrap();
        let pr = prs.get("o/app#12").unwrap();
        assert!(pr.review.as_ref().unwrap().agreed_at(&pr.head_sha) && pr.ready_for_user());
        let _ = std::fs::remove_dir_all(base);
    }

    /// eyzhub/sooner-app-web#157 (2026-11-25): agreed, pushed to, reopened
    /// at 0144fed; then rebased onto #156 (head 7ebff09, 0144fed on no
    /// branch) while its new reviewer reviewed. The review stayed at 0144fed,
    /// and an agreement would have been stamped with GitHub's head.
    #[test]
    fn a_pr_force_pushed_under_review_is_reviewed_and_agreed_only_at_its_new_head() {
        let (reviews, hands, prs, base) = setup("force");
        let repo = base.join("shop");
        let sh = |dir: &std::path::Path, args: &[&str]| crate::worktrees::tests::sh(dir, args);
        let gh = prs.gh().to_path_buf();
        found(&prs, &reviews, "t3", "fix-login");
        reviews.request("agree", "#12", None, "approved", Some("t9")).unwrap();
        // A push after the agreement: reopened, a new reviewer at the new head (0144fed).
        std::fs::write(repo.join("src/nav.txt"), "nav labels").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "-m", "Name the nav landmarks"]);
        let pushed = sh(&repo, &["rev-parse", "HEAD"]);
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &pushed);
        prs.poll("o/app#12");
        let place = base.join(".tower-worktrees/fix-login/review-shop-12");
        assert_eq!((reviews.get("o/app#12").unwrap().head_sha, sh(&place, &["rev-parse", "HEAD"])), (pushed.clone(), pushed.clone()));

        // Rebased and force-pushed while the new reviewer reviews (7ebff09): the old head is on no branch.
        std::fs::write(repo.join("src/nav.txt"), "nav labels, on top of the logo fix").unwrap();
        sh(&repo, &["add", "."]);
        sh(&repo, &["commit", "--amend", "-m", "Name the nav landmarks (stacked)"]);
        let rebased = sh(&repo, &["rev-parse", "HEAD"]);
        assert!(sh(&repo, &["branch", "--contains", &pushed]).is_empty(), "the old head is on no branch");
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &rebased);
        lock(&hands.notes).clear();
        prs.poll("o/app#12");

        // The review follows GitHub's head, still under review, and its reviewer is told.
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.status, r.head_sha.as_str()), (reviews::Status::Reviewing, rebased.as_str()));
        let step = r.steps.last().unwrap();
        assert_eq!((step.what.as_str(), step.text.clone()), ("pushed", format!("pushed to during the review: {} is now {}", &pushed[..7], &rebased[..7])));
        let notes = lock(&hands.notes).clone();
        assert_eq!(notes.len(), 1, "{notes:?}");
        assert_eq!(notes[0].0, "t9");
        assert!(notes[0].1.contains(&format!("its head is now {}, not {}", &rebased[..7], &pushed[..7])) && notes[0].1.contains("gh pr checkout 12 --repo o/app --detach"), "{}", notes[0].1);
        assert_eq!(lock(&hands.started).len(), 2, "the same reviewer goes on: no third");
        // Seen again: nothing more.
        prs.poll("o/app#12");
        assert_eq!((reviews.get("o/app#12").unwrap().steps.iter().filter(|s| s.what == "pushed").count(), lock(&hands.notes).len()), (1, 1));

        // Its reviewer agrees from its checkout of the old head: refused, nothing counts.
        lock(&hands.calls).clear();
        let err = reviews.request("agree", "#12", None, "fine", Some("t9")).unwrap_err().to_string();
        assert!(err.contains(&format!("you reviewed {}", &pushed[..7])) && err.contains(&format!("head on GitHub is now {}", &rebased[..7])), "{err}");
        let pr = prs.get("o/app#12").unwrap();
        assert_eq!(reviews.get("o/app#12").unwrap().status, reviews::Status::Reviewing);
        assert!(!pr.review.as_ref().unwrap().agreed_at(&pr.head_sha) && !pr.ready_for_user(), "no agreement, no merge card");
        assert!(!lock(&hands.calls).iter().any(|c| c == "end t9"), "the reviewer goes on");

        // It checks out the PR's head and agrees: on that commit, and it counts.
        sh(&place, &["checkout", "--detach", &rebased]);
        let v = reviews.request("agree", "#12", None, "fine at the new head", Some("t9")).unwrap();
        assert_eq!((v["review"]["status"].as_str(), v["review"]["agreed_sha"].as_str()), (Some("agreed"), Some(rebased.as_str())));
        let pr = prs.get("o/app#12").unwrap();
        assert!(pr.review.as_ref().unwrap().agreed_at(&pr.head_sha) && pr.ready_for_user());
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_push_the_tower_missed_under_review_is_followed_by_the_sweep() {
        let (reviews, hands, prs, base) = setup("missed");
        let repo = base.join("shop");
        let gh = prs.gh().to_path_buf();
        // Found, its reviewer opened, but the reviews don't hear the store's changes (the tower was down).
        prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), true);
        let r = reviews.found(&prs.get("o/app#12").unwrap()).unwrap();
        reviews.open_reviewer(&r.key);
        let first = reviews.get("o/app#12").unwrap().head_sha;
        assert_eq!(reviews.get("o/app#12").unwrap().reviewer, "t9");
        crate::worktrees::tests::sh(&repo, &["commit", "--allow-empty", "--amend", "-m", "rebased"]);
        let rebased = crate::worktrees::tests::sh(&repo, &["rev-parse", "HEAD"]);
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), &rebased);
        prs.poll("o/app#12");
        assert_eq!((reviews.get("o/app#12").unwrap().head_sha, prs.get("o/app#12").unwrap().head_sha), (first, rebased.clone()));
        reviews.sweep();
        assert_eq!(reviews.get("o/app#12").unwrap().head_sha, rebased);
        assert_eq!(lock(&hands.notes).len(), 1, "its reviewer is told");
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn an_agreed_review_reopens_only_where_its_space_still_reviews_and_its_pr_is_open() {
        let (reviews, hands, prs, base) = setup("again-not");
        let gh = prs.gh().to_path_buf();
        found(&prs, &reviews, "t3", "fix-login");
        reviews.request("agree", "#12", None, "approved", Some("t9")).unwrap();
        // Review turned off for the space: a push reopens nothing.
        lock(&hands.off).insert("fix-login".into());
        crate::prs::tests::serve(&gh, 12, "OPEN", json!([]), "f00d");
        prs.poll("o/app#12");
        assert_eq!((reviews.get("o/app#12").unwrap().status, lock(&hands.started).len()), (reviews::Status::Agreed, 1));
        // Back on: the 20-second sweep catches the push it missed.
        lock(&hands.off).remove("fix-login");
        reviews.sweep();
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.status, r.head_sha.as_str(), lock(&hands.started).len()), (reviews::Status::Reviewing, "f00d", 2));
        let _ = std::fs::remove_dir_all(base);
    }

    #[test]
    fn a_review_ends_when_its_pr_closes_its_space_closes_or_its_review_is_turned_off() {
        let (reviews, hands, prs, base) = setup("ends");
        found(&prs, &reviews, "t3", "fix-login");
        // Review turned off: the sweep ends it and its reviewer.
        lock(&hands.off).insert("fix-login".into());
        assert_eq!(reviews.sweep(), ["o/app#12"]);
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.status, r.line.as_str()), (reviews::Status::Ended, "review was turned off for fix-login"));
        assert!(lock(&hands.calls).contains(&"end t9".to_string()));
        assert!(reviews.sweep().is_empty(), "once");
        // The PR closes on GitHub: its review ends with it.
        let (reviews, _hands, prs, base2) = setup("closed");
        found(&prs, &reviews, "t3", "fix-login");
        serve(prs.gh(), 12, "MERGED", json!([]), "x");
        prs.poll("o/app#12");
        assert_eq!(reviews.get("o/app#12").unwrap().line, "the PR was merged");
        // The space closes; or the reviewer's session ends by itself.
        let (reviews, hands, prs, base3) = setup("space");
        found(&prs, &reviews, "t3", "fix-login");
        lock(&hands.closed).insert("fix-login".into());
        reviews.sweep();
        assert_eq!(reviews.get("o/app#12").unwrap().line, "the space fix-login was closed");
        let (reviews, hands, prs, base4) = setup("gone");
        found(&prs, &reviews, "t3", "fix-login");
        lock(&hands.gone).insert("t9".into());
        reviews.sweep();
        assert_eq!(reviews.get("o/app#12").unwrap().line, "its reviewer session ended");
        // The PR's own session ends: nobody is left to fix it, and its reviewer ends,
        // once it has been gone a while (its conversation may go on in another terminal).
        let (mut reviews, hands, prs, base5) = setup("owner");
        found(&prs, &reviews, "t3", "fix-login");
        lock(&hands.gone).insert("t3".into());
        assert!(reviews.sweep().is_empty(), "not at once");
        assert!(!reviews.get("o/app#12").unwrap().status.over());
        reviews.owner_grace_ms = 0;
        assert_eq!(reviews.sweep(), ["o/app#12"]);
        assert_eq!(reviews.get("o/app#12").unwrap().line, "the PR's own session ended");
        assert!(lock(&hands.calls).contains(&"end t9".to_string()));
        // Moved: the same conversation goes on in t12 (another space's tab). Its review goes on, t12's.
        let (mut reviews, hands, prs, base6) = setup("moved");
        found(&prs, &reviews, "t3", "fix-login");
        lock(&hands.gone).insert("t3".into());
        reviews.owner_grace_ms = 0;
        assert_eq!(reviews.carry_over("t3", "t12", Some(900)), ["o/app#12"]);
        assert!(reviews.sweep().is_empty(), "t12 runs: the review goes on");
        let r = reviews.get("o/app#12").unwrap();
        assert_eq!((r.owner.as_str(), r.owner_created_ms, r.status.over()), ("t12", Some(900), false));
        assert!(!lock(&hands.calls).contains(&"end t9".to_string()), "its reviewer keeps going");
        assert!(reviews.carry_over("t3", "t12", Some(900)).is_empty(), "once");
        for b in [base, base2, base3, base4, base5, base6] {
            let _ = std::fs::remove_dir_all(b);
        }
    }

    /// The PR `setup` serves, into dev instead of main.
    fn into_dev(prs: &Prs) {
        github_says(prs, |v| v["baseRefName"] = json!("dev"));
    }

    /// While the tower merges into dev itself, nobody looks after the
    /// reviewer: it rules on what only a word or a path flagged before it agrees.
    #[test]
    fn a_reviewer_rules_on_what_a_path_flagged_before_it_agrees() {
        let (reviews, hands, prs, _) = setup("rulings");
        into_dev(&prs);
        lock(&hands.owner)["status"] = json!({ "app": "claude" });
        hands.auto.store(true, std::sync::atomic::Ordering::SeqCst);
        prs.on_score(Box::new(|pr| {
            let s = crate::prscore::combine(None, &crate::prscore::real_score("Keep the token", &["scripts/harness/auth/store.ts".to_string()]), &pr.head_sha);
            crate::prscore::Scored { score: Some(s), validation: None, impact: Some(crate::impact::Impact { sha: pr.head_sha.clone(), ..Default::default() }) }
        }));
        found(&prs, &reviews, "t3", "shop");
        let k = "o/app#12";
        let reviewer = reviews.get(k).unwrap().reviewer;
        // Its task says so, with the command.
        let task = lock(&hands.started)[0].last().unwrap().clone();
        assert!(task.contains("tower review flag o/app#12 auth real|clear") && task.contains("nobody looks at it after you"), "{task}");
        let e = reviews.request("agree", k, None, "fine", Some(&reviewer)).unwrap_err().to_string();
        assert!(e.contains("not agreed yet") && e.contains("tower review flag o/app#12 auth real|clear"), "{e}");
        assert_eq!(reviews.request("show", k, None, "", Some(&reviewer)).unwrap()["to_rule"][0]["kind"], "auth");
        // Only its reviewer rules on it.
        for by in [Some("t3"), Some("t40"), None, Some("")] {
            assert!(reviews.request("flag", k, None, "auth clear Only the test harness reads it.", by).is_err(), "{by:?}: its own session, a tower, or nobody the tower can name");
            assert!(reviews.request("holds", k, None, "Totals \"run it on a copy\"", by).is_err(), "{by:?}");
        }
        assert!(prs.get(k).unwrap().rulings.is_empty());
        // Told that it may add what the tower didn't find.
        assert!(task.contains("tower review flag o/app#12 <") && task.contains("When the diff does one it didn't find"), "{task}");
        let v = reviews.request("flag", k, None, "auth clear Only the test harness reads it.", Some(&reviewer)).unwrap();
        assert_eq!(v["to_rule"], json!([]));
        assert_eq!(prs.get(k).unwrap().rulings[0].by, reviewer);
        // A check its session left for dev, taken back: its session is told, and it holds the merge.
        prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t3").unwrap();
        assert_eq!(reviews.request("show", k, None, "", Some(&reviewer)).unwrap()["on_dev"][0]["check"], "Totals on dev");
        assert!(reviews.request("holds", k, None, "Totals", Some(&reviewer)).is_err(), "say how");
        reviews.request("agree", k, None, "fine", Some(&reviewer)).unwrap();
        assert_eq!(reviews.get(k).unwrap().status, reviews::Status::Agreed);

        // Auto-merge off: every merge is the user's, and nothing is asked of the reviewer.
        let (reviews, hands, prs, _) = setup("rulings-off");
        into_dev(&prs);
        prs.on_score(Box::new(|pr| crate::prscore::Scored {
            score: Some(crate::prscore::combine(None, &crate::prscore::real_score("Keep the token", &["src/auth/store.ts".to_string()]), &pr.head_sha)),
            validation: None,
            impact: None,
        }));
        found(&prs, &reviews, "t3", "shop");
        assert!(!lock(&hands.started)[0].last().unwrap().contains("tower review flag"));
        let reviewer = reviews.get(k).unwrap().reviewer;
        reviews.request("agree", k, None, "fine", Some(&reviewer)).unwrap();
    }

    /// PR 12 as GitHub has it from now on, with `change` made to it.
    fn github_says(prs: &Prs, change: impl Fn(&mut Value)) {
        let f = prs.gh().with_file_name("pr-12.json");
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&f).unwrap()).unwrap();
        change(&mut v);
        std::fs::write(&f, v.to_string()).unwrap();
    }

    /// The tower merges on an agreement, so only its reviewer's counts: not
    /// the PR's own session's, not another's, not that of a caller it can't
    /// name. (All 57 agreements on record by 2026-12-22 were the reviewer's.)
    #[test]
    fn only_its_reviewer_agrees() {
        let (reviews, _hands, prs, base) = setup("who-agrees");
        github_says(&prs, |v| {
            v["title"] = json!("Show the total");
            v["baseRefName"] = json!("dev");
            v["files"] = json!([{ "path": "src/Cart.tsx", "additions": 1, "deletions": 0 }]);
            v["statusCheckRollup"] = json!([{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}]);
        });
        prs.on_score(Box::new(|pr| crate::prscore::Scored {
            score: Some(crate::prscore::combine(None, &crate::prscore::real_score("Show the total", &["src/Cart.tsx".to_string()]), &pr.head_sha)),
            validation: None,
            impact: Some(crate::impact::Impact { sha: pr.head_sha.clone(), ..Default::default() }),
        }));
        found(&prs, &reviews, "t3", "fix-login");
        let k = "o/app#12";
        assert_eq!(reviews.get(k).unwrap().reviewer, "t9");
        prs.report_check(k, "Cart tests", "passed", "12 passed", "t3").unwrap();
        prs.reported_ago(k, 60_000);
        let merges = || super::super::automerge::AutoMerger::new(prs.clone(), || true).tick();
        for from in [Some("t3"), Some("t7"), Some(""), None] {
            let e = reviews.request("agree", k, None, "fixed, all good", from).map(|_| ()).unwrap_err().to_string();
            assert!(e.contains("only its reviewer") && e.contains("t9"), "{from:?}: {e}");
            assert_eq!((reviews.get(k).unwrap().status, merges()), (reviews::Status::Reviewing, vec![]), "{from:?}");
        }
        reviews.request("agree", k, None, "fine", Some("t9")).unwrap();
        assert_eq!(merges(), [k]);
        let _ = std::fs::remove_dir_all(base);
    }

    /// Its base changed on GitHub while it was reviewed: what its reviewer
    /// looked at isn't what would be merged. Told, and agreed on for the new
    /// branch once it has looked.
    #[test]
    fn a_pr_moved_to_another_branch_under_review_is_looked_at_again() {
        let (reviews, _hands, prs, base) = setup("base-moved");
        found(&prs, &reviews, "t3", "fix-login");
        let k = "o/app#12";
        let was = reviews.get(k).unwrap().base;
        assert_eq!(was, "main");
        github_says(&prs, |v| v["baseRefName"] = json!("dev"));
        let e = reviews.request("agree", k, None, "fine", Some("t9")).unwrap_err().to_string();
        assert!(e.contains("for merging into main") && e.contains("into dev now"), "{e}");
        assert_eq!(reviews.get(k).unwrap().status, reviews::Status::Reviewing);
        reviews.request("agree", k, None, "fine there too", Some("t9")).unwrap();
        assert_eq!(prs.get(k).unwrap().review.unwrap().base, "dev");
        // Kept by an older tower, without its branch: there again from the start.
        let old = crate::reviews::Brief { base: String::new(), ..prs.get(k).unwrap().review.unwrap() };
        prs.set_review(k, Some(old));
        bring(&prs, &reviews.path);
        assert_eq!(prs.get(k).unwrap().review.unwrap().base, "dev");
        let _ = std::fs::remove_dir_all(base);
    }

    /// The user's answer on a stuck review reaches its session and its
    /// reviewer: one card, put for them both. One of them gone, it is the
    /// other's; and raised again, it is that card.
    #[test]
    fn a_stuck_reviews_answer_reaches_both_its_session_and_its_reviewer() {
        let r = Review { key: "acme/shop#12".into(), repo: "acme/shop".into(), number: 12, space: "Shop".into(), owner: "t1".into(), reviewer: "t2".into(), status: reviews::Status::Stuck, rounds: 3, critical: 1, line: "totals lose cents".into(), ..Default::default() };
        for (alive, hear) in [(vec!["t1", "t2"], vec!["t1", "t2"]), (vec!["t2"], vec!["t2"]), (vec!["t1"], vec!["t1"])] {
            let decisions = super::super::decisions::Decisions::new(crate::daemon::state::Shared::new(crate::daemon::state::State::new("ptt", "test", "test")));
            let put = || raise_review(&decisions, &r, |a, n| alive.contains(&a).then(|| crate::decisions::Who::new(a, n)));
            let (raised, d, _) = put();
            assert!(raised.fresh && !put().0.fresh);
            match crate::decisions::act(&d, &serde_json::json!({ "choice": 1 }), true).unwrap() {
                crate::decisions::Act::Send { to, text, .. } => {
                    assert_eq!(to.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), hear);
                    assert!(text.contains("the user sides with the reviewer"), "{text}");
                }
                other => panic!("{other:?}"),
            }
        }
    }

    /// The answer on what nobody fixed for a day is for the PR's session: its
    /// reviewer has said its word. The session gone, the card is its space's.
    #[test]
    fn the_answer_on_an_untouched_finding_reaches_its_session_alone() {
        let r = Review { key: "acme/shop#12".into(), repo: "acme/shop".into(), number: 12, space: "Shop".into(), owner: "t1".into(), reviewer: "t2".into(), status: reviews::Status::Changes, critical: 1, line: "totals lose cents".into(), ..Default::default() };
        for (alive, hear) in [(vec!["t1", "t2"], vec!["t1"]), (vec!["t2"], vec![])] {
            let decisions = super::super::decisions::Decisions::new(crate::daemon::state::Shared::new(crate::daemon::state::State::new("ptt", "test", "test")));
            let (raised, d, _) = raise_review(&decisions, &r, |a, n| alive.contains(&a).then(|| crate::decisions::Who::new(a, n)));
            assert!(raised.fresh && d.title.starts_with("For a day nobody has fixed what the reviewer found in PR #12"), "{}", d.title);
            assert_eq!((d.sessions.iter().map(|w| w.address.as_str()).collect::<Vec<_>>(), d.space.as_deref()), (hear, Some("Shop")));
        }
    }

    #[test]
    fn a_reviewer_waits_for_room_on_the_disk_in_any_space() {
        assert_eq!(room_now("Shop"), None);
        crate::disk::tests::LEFT.set(Some(7.0));
        assert_eq!(room_now("Shop").as_deref(), Some("the disk has 7.0 GB left, under 10"));
        crate::disk::tests::LEFT.set(None);
    }

    /// A check a session named itself has its whole sentence as its name.
    #[test]
    fn r47b_its_reviewer_takes_back_a_check_named_in_several_words() {
        let (reviews, _h, prs, _) = setup("r47b-holds");
        into_dev(&prs);
        found(&prs, &reviews, "t3", "shop");
        let k = "o/app#12";
        let reviewer = reviews.get(k).unwrap().reviewer;
        prs.report_check(k, "Totals on dev", "after-merge", "only dev has the orders", "t3").unwrap();
        let shown = reviews.request("show", k, None, "", Some(&reviewer)).unwrap()["on_dev"][0]["check"].as_str().unwrap().to_string();
        // As the command line joins them (`text.join(" ")`).
        let r = reviews.request("holds", k, None, &[shown.as_str(), "seed the orders and run it here"].join(" "), Some(&reviewer));
        assert!(r.is_ok(), "{r:?}");
    }

    /// Agreed, then a push the tower hasn't seen, then the same reviewer agrees again.
    #[test]
    fn r47b_agreeing_again_after_a_push_doesnt_cover_it() {
        let (reviews, _h, prs, _) = setup("r47b-again");
        into_dev(&prs);
        found(&prs, &reviews, "t3", "shop");
        let k = "o/app#12";
        let reviewer = reviews.get(k).unwrap().reviewer;
        reviews.request("agree", k, None, "fine", Some(&reviewer)).unwrap();
        github_says(&prs, |v| v["headRefOid"] = json!("fffffff1"));
        let r = reviews.request("agree", k, None, "still fine", Some(&reviewer));
        let now = reviews.get(k).unwrap();
        assert!(r.is_err() || !matches!(now.status, reviews::Status::Agreed) , "{r:?} {:?} {}", now.status, now.agreed_sha);
        assert_ne!(now.agreed_sha, "fffffff1");
    }

    /// Its reviewer found something, its session's turns end, and no fix ever
    /// comes: after a day the user hears of it, once, on a card of its own
    /// (a merge card would offer to merge what the reviewer found).
    #[test]
    fn r67_a_pr_whose_session_never_fixes_what_was_found_reaches_the_user() {
        let (reviews, hands, prs, base) = setup("r67-never-fixed");
        found(&prs, &reviews, "t3", "fix-login");
        let k = "o/app#12";
        reviews.request("report", k, Some(1), "The redirect loops", Some("t9")).unwrap();
        lock(&hands.idle).extend(["t3".to_string(), "t9".to_string()]);
        const HOUR: u64 = 60 * 60_000;
        let start = crate::history::now_ms();
        let hours = |from: u64, to: u64| {
            for h in from * 6..to * 6 {
                reviews.sweep_at(start + h * HOUR / 6);
                if h % 12 == 0 {
                    prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), true); // its turn ended again
                }
            }
        };
        let cards = || lock(&hands.calls).iter().filter(|c| c.starts_with("raise ")).count();
        let settled = || lock(&hands.calls).iter().filter(|c| c.starts_with("settle ")).count();
        hours(1, 24);
        assert_eq!(cards(), 0, "a day, not less");
        // At work when the day is over: it may be on it.
        lock(&hands.idle).remove("t3");
        hours(24, 26);
        assert_eq!(cards(), 0);
        lock(&hands.idle).insert("t3".into());
        // On hold, it is with the user already.
        prs.set_held(k, Some(crate::into_dev::Held { words: "after the demo".into(), by: "mac".into(), at_ms: 1, card: true }));
        hours(26, 28);
        assert_eq!(cards(), 0);
        prs.set_held(k, None);
        hours(28, 90);
        assert_eq!((cards(), settled()), (1, 0), "once, and it stays");
        let merge = crate::decisions::Book::default().sync_merges(&crate::prscore::for_the_user(&prs.list(), true), 1).fresh;
        assert!(merge.is_empty(), "one card, not a second one to merge it");
        let r = reviews.get(k).unwrap();
        assert_eq!(r.status, reviews::Status::Changes, "a fix still goes to its reviewer");
        let (title, detail, options) = reviews::untouched_decision(&r);
        assert!(title.ends_with("found in PR #12 (o/app): The redirect loops") && detail.contains("shop (t3)"), "{title} / {detail}");
        assert!(options[0].pick && options[0].text.contains("tower review fixed o/app#12"), "{options:?}");
        // Its session says it is fixed: the card is over, and nothing it left behind keeps the next one away.
        reviews.request("fixed", k, None, "no loop any more", Some("t3")).unwrap();
        assert_eq!((settled(), reviews.get(k).unwrap().untouched), (1, None));
        let told = || lock(&hands.notes).iter().filter(|(to, _)| to == "t3").count();
        let before = told();
        reviews.request("report", k, Some(1), "It still loops on Safari", Some("t9")).unwrap();
        assert_eq!(told(), before + 1, "its session is told as ever");
        let r = reviews.get(k).unwrap();
        assert!(!r.left_alone(r.updated_ms + 24 * HOUR - 1) && r.left_alone(r.updated_ms + 24 * HOUR));
        let _ = std::fs::remove_dir_all(base);
    }

    /// Agreed; then its space is closed, or its review switched off; then a
    /// commit comes (GitHub's "Update branch" is one): no reviewer is asked
    /// again, and it waits for one, shown nowhere.
    #[test]
    fn r67c_a_push_nobody_reviews_any_more_doesnt_hide_the_pr() {
        let mut hidden = vec![];
        for closed in [true, false] {
            let (reviews, hands, prs, base) = setup(&format!("r67c-push-{closed}"));
            found(&prs, &reviews, "t3", "fix-login");
            let k = "o/app#12";
            reviews.request("agree", k, None, "fine", Some("t9")).unwrap();
            lock(if closed { &hands.closed } else { &hands.off }).insert("fix-login".into());
            let head = "f".repeat(40);
            serve(prs.gh(), 12, "OPEN", json!([{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}]), &head);
            prs.poll(k);
            let start = crate::history::now_ms();
            for h in 0..72 {
                reviews.sweep_at(start + h * 60 * 60_000);
                prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), true);
            }
            let p = prs.get(k).unwrap();
            let dev = Pr {
                base: "dev".into(),
                score: Some(crate::prscore::Score { sha: head.clone(), ..Default::default() }),
                impact: Some(crate::impact::Impact { sha: head.clone(), ..Default::default() }),
                asked_validation: true,
                validation_wait_ms: 0,
                ..p
            };
            let path = crate::prscore::auto_path(&dev, true);
            let mut b = crate::decisions::Book::default();
            let cards = b.sync_merges(&crate::prscore::for_the_user(&[dev], true), 1).fresh.len();
            println!("R67C push, closed {closed}: after three days {cards} cards; {path:?}; reviewers opened {}", lock(&hands.started).len());
            hidden.extend((cards != 1).then_some(if closed { "its space closed" } else { "its review switched off" }));
            let _ = std::fs::remove_dir_all(base);
        }
        assert!(hidden.is_empty(), "hidden for three days: {hidden:?}");
    }

    /// Agreed, pushed to in a space that doesn't review; then `back`: the branch is
    /// at the agreed commit again, or the space reviews again (no new commit).
    #[test]
    fn the_way_back_after_a_push_nobody_reviewed() {
        let mut wrong = vec![];
        for back in ["the agreed commit", "the space reviews"] {
            let (reviews, hands, prs, base) = setup(&format!("way-back-{}", back.len()));
            found(&prs, &reviews, "t3", "fix-login");
            let k = "o/app#12";
            let first = prs.get(k).unwrap().head_sha;
            reviews.request("agree", k, None, "fine", Some("t9")).unwrap();
            lock(&hands.off).insert("fix-login".into());
            let ok = || json!([{"__typename":"CheckRun","name":"test","status":"COMPLETED","conclusion":"SUCCESS"}]);
            serve(prs.gh(), 12, "OPEN", ok(), &"f".repeat(40));
            prs.poll(k);
            let mid = prs.get(k).unwrap().review.map(|r| (r.status, r.why));
            assert!(mid.as_ref().is_some_and(|m| m.0 == "ended"), "{mid:?}");
            if back == "the agreed commit" {
                serve(prs.gh(), 12, "OPEN", ok(), &first);
            } else {
                lock(&hands.off).clear();
            }
            let n = lock(&hands.started).len();
            let start = crate::history::now_ms();
            for h in 0..5 {
                prs.poll(k);
                reviews.sweep_at(start + h * 60 * 60_000);
                prs.found(&[("o/app".into(), 12)], "t3", "shop", Some("fix-login"), true);
            }
            let end = prs.get(k).unwrap().review.map(|r| (r.status, r.sha, r.why));
            let more = lock(&hands.started).len() - n;
            let fine = match back {
                "the agreed commit" => more == 0 && end.as_ref().is_some_and(|e| e.0 == "agreed"),
                _ => more == 1 || end.as_ref().is_some_and(|e| e.0 != "ended"),
            };
            wrong.extend((!fine).then_some(back));
            let _ = std::fs::remove_dir_all(base);
        }
        assert!(wrong.is_empty(), "{wrong:?}");
    }

    /// A reviewer whose account is at its limit isn't silent: the real check
    /// (`Real::idle`) with a stand-in for Herdr. In a process of its own,
    /// for the stand-in is named by the environment and the failover is one for all.
    #[test]
    fn r67c_a_reviewer_at_its_accounts_limit_isnt_silent() {
        let dir = std::env::temp_dir().join(format!("tower-at-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let hc = dir.join("hc");
        std::fs::write(&hc, "#!/bin/sh\nD=\"${0%/*}\"\necho \"$*\" >> \"$D/calls\"\ncase \"$1\" in get) cat \"$D/t9.json\" ;; read) cat \"$D/screen\" ;; *) exit 1 ;; esac\n").unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
        let me = "daemon::reviews::tests::r67c_in_its_own_process";
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", me, "--ignored", "--nocapture", "--test-threads=1"])
            .env("HERDER_TOWER_HC", &hc)
            .env("HERDER_TOWER_HOME", dir.join("home"))
            .env("HERDER_TOWER_STATE", dir.join("state"))
            .env("HERDER_TOWER_DATA", dir.join("data"))
            .env("TOWER_AT_LIMIT_DIR", &dir)
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr);
        println!("{}", said.lines().filter(|l| l.contains("R67C")).collect::<Vec<_>>().join("\n"));
        assert!(out.status.success() && said.contains("1 passed"), "{said}");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    #[ignore = "run by r67c_a_reviewer_at_its_accounts_limit_isnt_silent, in a process of its own"]
    fn r67c_in_its_own_process() {
        let Some(dir) = std::env::var_os("TOWER_AT_LIMIT_DIR").map(PathBuf::from) else { return };
        let write = |name: &str, text: &str| std::fs::write(dir.join(name), text).unwrap();
        let t9 = |state: &str| json!({ "address": "t9", "state": "live", "name": "review-shop-12", "status": { "state": state, "app": "claude-code" } }).to_string();
        let (asked, limit) = ("❯ \n", "⎿  You've hit your weekly limit · resets Dec 24 at 3pm (Europe/Berlin)\n❯ \n");
        write("t9.json", &t9("idle"));
        write("screen", limit);
        let shared = super::super::state::Shared::new(super::super::state::State::new("ptt", "test", "test"));
        let decisions = super::super::decisions::Decisions::at(shared, dir.join("decisions.json"));
        let sendq = super::super::sendq::SendQueue::at(dir.join("queue.json"));
        // (The failover runs, as in the daemon.)
        let failover = super::super::failover::Failover::open(decisions.clone(), sendq.clone());
        failover.r67c_runs();
        let watches = super::super::watch::Watches::default();
        let hands = Arc::new(Real { sendq, decisions, watches });
        let prs = Prs::at(dir.join("prs.json"), dir.join("no-gh"));
        let reviews = Reviews::at(dir.join("reviews.json"), dir.join("own"), prs, None, hands);
        let pr = Pr { repo: "o/app".into(), number: 12, state: "open".into(), head_sha: "aaaaaaa1".into(), session: "t3".into(), ..Default::default() };
        lock(&reviews.book).begin(&pr, None, None, 1);
        lock(&reviews.book).started("o/app#12", "t9", None, 2);
        let r = reviews.get("o/app#12").unwrap();
        let start = crate::history::now_ms();
        // `silent` only: replacing one would start a session.
        let mut at = 0;
        let mut silent_within = |minutes: u64| {
            (0..minutes / 2).find_map(|i| {
                at += 2;
                reviews.silent(&r, start + at * 60_000).then_some(i * 2)
            })
        };
        assert_eq!(silent_within(180), None, "at its limit for three hours: its screen says so");
        // The failover keeps it until an account is back; its screen says nothing of it.
        write("screen", asked);
        failover.r67c_waits("t9", true);
        assert_eq!(silent_within(180), None, "held by the failover for three hours");
        failover.r67c_waits("t9", false);
        let after = silent_within(60);
        println!("R67C at its limit: never silent in 180 minutes by its screen, nor in 180 held by the failover; its account back, silent after {after:?}");
        assert!(after.is_some_and(|m| (28..=34).contains(&m)), "the half hour counts from when its account is back: {after:?}");
        write("t9.json", &t9("working"));
        assert_eq!(silent_within(60), None, "at work");
    }
}
